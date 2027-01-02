// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! Bot Settings tab: identity, PNG avatar upload, accent color, runtime/model/effort/permission,
//! workspace picker, notification toggles, and recurring cron schedules CRUD.

use std::collections::BTreeMap;
use std::sync::Arc;

use gpui::{App, Context, Entity, FontWeight, SharedString, Window, div, prelude::*, px};
use gpui_component::button::ButtonVariants as _;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{Disableable as _, Sizable as _};
use krill_proto::agent::Permission;
use krill_proto::bots::{
    BotConfig, BotId, BotNotifications, BotRpcRequest, BotRpcResponse, BotScheduleConfig,
    FieldPatch, UpdateBotExtrasParams, UpdateBotParams,
};

use crate::i18n::catalog::{bot_home as hm, bot_settings_ux as ux, bots as text};
use crate::ui;

pub(super) fn schedule_tz_placeholder() -> &'static str {
    super::i18n::SCHEDULE_TZ_PLACEHOLDER.get()
}

pub(super) fn schedule_tz_local_label() -> &'static str {
    super::i18n::SCHEDULE_TZ_LOCAL.get()
}

pub(super) fn schedule_edit_heading() -> &'static str {
    super::i18n::SCHEDULE_EDIT_HEADING.get()
}

/// Non-blocking notice shown in Bot Settings after runtime/model/workspace changes (`D-05`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RuntimeChangeNotice {
    /// Model or effort changed on a structured or at-rest bot and applied immediately without restart.
    LiveUpdated,
    /// Agent runtime changed in place without losing existing chat history.
    AgentSwitchedInPlace,
    /// Agent, model, or effort change was staged for the next turn because a turn is currently running.
    SwitchStaged,
    /// Model or effort changed and the idle legacy PTY Home session was restarted with `--resume`.
    SessionRestarted,
    /// Linked project changed, resetting the active bot session.
    SessionReset,
}

use super::avatar;
use super::rpc::{
    BOT_RUNTIMES, call_checked, decode_png_avatar, effort_label, effort_options_for_model,
    expect_variant, unexpected_response_error,
};
use super::{View, clear_input_on_window, now_unix_ms, opt_input_composing};

/// Whether a runtime shows among the agent choices: the bot's current one always, the others
/// only when installed (an empty list means the host could not tell, so all show).
pub(super) fn runtime_listed(id: &str, is_current: bool, enabled: &[&str]) -> bool {
    is_current || enabled.is_empty() || enabled.contains(&id)
}

/// Two-click confirm: `true` when `key` was already armed (act now, and disarm), otherwise
/// arms `key` and returns `false`.
pub(super) fn arm_or_confirm(slot: &mut Option<String>, key: &str) -> bool {
    if slot.as_deref() == Some(key) {
        *slot = None;
        true
    } else {
        *slot = Some(key.to_owned());
        false
    }
}

#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent UI flags of one settings view"
)]
pub(super) struct SettingsState {
    pub(super) synced_bot_id: Option<BotId>,
    /// Last synced bot snapshot for dirty detection so background reloads never clobber edits.
    pub(super) loaded_bot: Option<BotConfig>,
    pub(super) needs_sync_from_bot: bool,
    /// `sync_from_bot` asked for this sync, so it overwrites the fields even if they differ.
    /// A bare `needs_sync_from_bot` (tab switch, reload) leaves unsaved edits alone.
    pub(super) force_sync: bool,
    pub(super) name_input: Option<Entity<InputState>>,
    pub(super) desc_input: Option<Entity<InputState>>,
    pub(super) emoji_input: Option<Entity<InputState>>,
    pub(super) model_input: Option<Entity<InputState>>,
    pub(super) workspace_input: Option<Entity<InputState>>,
    /// Selected linked project / workspace path in the Modal Settings tab (`D-03`).
    pub(super) workspace: Option<String>,
    pub(super) agent_id: String,
    pub(super) effort: String,
    pub(super) permission_mode: Permission,
    /// Mascot background (`None` = Orca's default Sky). Any stored `#rrggbb` is kept as is.
    pub(super) avatar_color: Option<u32>,
    /// What the bot had when the tab loaded, so saving other fields leaves the colour alone.
    pub(super) avatar_color_loaded: Option<u32>,
    pub(super) notifications: BotNotifications,
    pub(super) schedules: Vec<BotScheduleConfig>,
    pub(super) sched_name_input: Option<Entity<InputState>>,
    pub(super) sched_cron_input: Option<Entity<InputState>>,
    pub(super) sched_prompt_input: Option<Entity<InputState>>,
    /// Optional IANA timezone input for adding or editing a schedule (`D-01`).
    pub(super) sched_tz_input: Option<Entity<InputState>>,
    /// Schedule ID currently loaded into the form for inline editing (`D-01`).
    pub(super) sched_editing_id: Option<String>,
    pub(super) avatar_cache: BTreeMap<BotId, Arc<gpui::Image>>,
    /// `BotConfig::updated_at_ms` when `avatar_cache` was populated so unchanged uploads skip `GetBotAvatar`.
    pub(super) avatar_stamp_cache: BTreeMap<BotId, u64>,
    pub(super) saving: bool,
    /// Monotonic token for the active settings save task so `saving` clears unconditionally when
    /// the owning save settles (`D-02`).
    pub(super) save_seq: u64,
    pub(super) active_save_seq: Option<u64>,
    /// Non-blocking feedback banner after runtime/model/workspace changes (`D-05`).
    pub(super) runtime_change_notice: Option<(BotId, RuntimeChangeNotice)>,
    /// The panel's settings list or one of its pages (Orca's settings view).
    pub(super) page: super::settings_root::SettingsPage,
    /// Memory opens on History (from a tidy-up's review) instead of What it knows.
    pub(super) memory_history_tab: bool,
    /// The last tidy-up's review is open over Memory upkeep.
    pub(super) tidy_review: bool,
    /// The bot agent's own models (Agent and model), by agent.
    pub(super) agent_models: Option<(String, krill_proto::bots::BotAgentModels)>,
    /// Timestamp (unix ms) when `agent_models` was last fetched (15-minute TTL).
    pub(super) agent_models_fetched_at: Option<u64>,
    pub(super) models_loading_for: Option<String>,
    /// Last `ListAgentModels` RPC failure reason by canonical agent id (cleared on success/retry).
    pub(super) models_error: Option<(String, String)>,
    /// Backoff timestamp (unix ms) after transient `ListAgentModels` failures.
    pub(super) models_retry_after: BTreeMap<String, u64>,
    pub(super) models_task: Option<gpui::Task<()>>,
    pub(super) look_focus_input: Option<Entity<InputState>>,
    pub(super) look_focus_sub: Option<gpui::Subscription>,
    pub(super) look_focus_synced: Option<String>,
    /// Soul's Read or Edit; `None` reads a soul with words and edits an empty one.
    pub(super) soul_editing: Option<bool>,
    pub(super) memory_add_input: Option<Entity<InputState>>,
    pub(super) memory_add_sub: Option<gpui::Subscription>,
    /// The History row opened to its lines.
    pub(super) history_open: Option<String>,
    /// Tools › Add a tool is open (Krill's catalog and custom server form).
    pub(super) tools_adding: bool,
    /// The topic file opened under Memory.
    pub(super) topic_open: Option<String>,
    /// Each bot's Items, Look around and Memory upkeep presets, as krilld last answered.
    pub(super) extras: BTreeMap<BotId, krill_proto::bots::BotSettingsExtras>,
    /// Backoff timestamp (unix ms) after transient `GetBotSettingsExtras` failures.
    pub(super) extras_retry_after: BTreeMap<BotId, u64>,
    /// Serialized queue of `UpdateBotSettingsExtras` mutations so rapid clicks never clobber.
    pub(super) extras_queue:
        std::collections::VecDeque<(crate::hosts::HostId, BotId, super::settings_root::Extras)>,
    pub(super) extras_task: Option<gpui::Task<()>>,
    pub(super) extras_task_is_write: bool,
    /// Inline bot rename input inside Settings root top card (`BotNameInlineEdit`).
    pub(super) inline_name_editing: bool,
    pub(super) inline_name_bot_id: Option<BotId>,
    pub(super) inline_name_input: Option<Entity<InputState>>,
    pub(super) inline_name_sub: Option<gpui::Subscription>,
    /// Serialized queue of settings patches / member removals so rapid clicks never drop updates.
    pub(super) patch_queue: std::collections::VecDeque<super::settings_root::PendingPatch>,
    /// Redraws the Modal effort pills while the model is typed (DESK-17).
    pub(super) model_input_sub: Option<gpui::Subscription>,
    /// The schedule whose Remove was clicked once and waits for the confirming click.
    pub(super) sched_delete_armed: Option<String>,
    /// The topic row clicked once over unsaved topic edits; a second click discards them.
    pub(super) topic_discard_armed: Option<String>,
}

impl SettingsState {
    /// Back to the list, dropping the pages' per-bot fields.
    pub(super) fn reset_pages(&mut self) {
        self.page = super::settings_root::SettingsPage::Root;
        self.memory_history_tab = false;
        self.tidy_review = false;
        self.look_focus_input = None;
        self.look_focus_sub = None;
        self.look_focus_synced = None;
        self.soul_editing = None;
        self.memory_add_input = None;
        self.memory_add_sub = None;
        self.history_open = None;
        self.topic_open = None;
        self.tools_adding = false;
        self.inline_name_editing = false;
        self.inline_name_bot_id = None;
        self.inline_name_input = None;
        self.inline_name_sub = None;
        self.sched_delete_armed = None;
        self.sched_editing_id = None;
        self.topic_discard_armed = None;
    }

    pub(super) fn begin_save(&mut self) -> u64 {
        self.save_seq = self.save_seq.wrapping_add(1).max(1);
        let tok = self.save_seq;
        self.saving = true;
        self.active_save_seq = Some(tok);
        tok
    }

    pub(super) fn finish_save(&mut self, tok: u64) {
        if self.active_save_seq == Some(tok) || self.active_save_seq.is_none() {
            self.saving = false;
            self.active_save_seq = None;
        }
    }

    pub(super) fn clear_saving(&mut self) {
        self.saving = false;
        self.active_save_seq = None;
    }

    pub(super) fn has_dirty_edits(&self, app: &App) -> bool {
        let Some(base) = self.loaded_bot.as_ref() else {
            return false;
        };
        if self
            .name_input
            .as_ref()
            .is_some_and(|i| i.read(app).value().as_str() != base.name.as_str())
        {
            return true;
        }
        if self
            .desc_input
            .as_ref()
            .is_some_and(|i| i.read(app).value().as_str() != base.description.as_str())
        {
            return true;
        }
        if self
            .emoji_input
            .as_ref()
            .is_some_and(|i| i.read(app).value().as_str() != base.emoji.as_deref().unwrap_or(""))
        {
            return true;
        }
        if self
            .model_input
            .as_ref()
            .is_some_and(|i| i.read(app).value().as_str() != base.model.as_deref().unwrap_or(""))
        {
            return true;
        }
        if self.workspace_input.as_ref().is_some_and(|i| {
            i.read(app).value().as_str() != base.workspace.as_deref().unwrap_or("")
        }) || self
            .workspace
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            != base
                .workspace
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            return true;
        }
        self.agent_id != krill_proto::agent::canonical_id(&base.agent_id)
            || self.effort != base.effort.as_deref().unwrap_or("")
            || self.permission_mode != base.permission_mode
            || self.avatar_color != self.avatar_color_loaded
            || self.notifications != base.notifications
    }

    pub(super) fn sync_from_bot_if_clean(&mut self, bot: &BotConfig, app: &App) {
        if self.synced_bot_id.as_ref() == Some(&bot.id) && self.has_dirty_edits(app) {
            self.schedules.clone_from(&bot.schedules);
            return;
        }
        self.sync_from_bot(bot);
    }

    pub(super) fn sync_from_bot(&mut self, bot: &BotConfig) {
        let switched = self.synced_bot_id.as_ref() != Some(&bot.id);
        self.synced_bot_id = Some(bot.id.clone());
        self.loaded_bot = Some(bot.clone());
        krill_proto::agent::canonical_id(&bot.agent_id).clone_into(&mut self.agent_id);
        self.effort = bot.effort.clone().unwrap_or_default();
        self.permission_mode = bot.permission_mode;
        self.workspace = bot
            .workspace
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        self.avatar_color = bot
            .avatar_color
            .as_deref()
            .and_then(avatar::parse_color)
            .filter(|c| *c != avatar::DEFAULT_BACKGROUND);
        self.avatar_color_loaded = self.avatar_color;
        self.notifications = bot.notifications;
        self.schedules.clone_from(&bot.schedules);
        if switched {
            self.sched_editing_id = None;
        }
        self.needs_sync_from_bot = true;
        self.force_sync = true;
    }

    pub(super) fn input_is_composing(&self, window: &mut Window, app: &mut App) -> bool {
        opt_input_composing(self.name_input.as_ref(), window, app)
            || opt_input_composing(self.desc_input.as_ref(), window, app)
            || opt_input_composing(self.emoji_input.as_ref(), window, app)
            || opt_input_composing(self.model_input.as_ref(), window, app)
            || opt_input_composing(self.workspace_input.as_ref(), window, app)
            || opt_input_composing(self.sched_name_input.as_ref(), window, app)
            || opt_input_composing(self.sched_cron_input.as_ref(), window, app)
            || opt_input_composing(self.sched_prompt_input.as_ref(), window, app)
            || opt_input_composing(self.sched_tz_input.as_ref(), window, app)
            || opt_input_composing(self.look_focus_input.as_ref(), window, app)
            || opt_input_composing(self.memory_add_input.as_ref(), window, app)
            || opt_input_composing(self.inline_name_input.as_ref(), window, app)
    }

    pub(super) fn refresh_placeholders(&self, window: &mut Window, cx: &mut Context<View>) {
        let updates = [
            (&self.name_input, text::FIELD_NAME_PLACEHOLDER.get()),
            (&self.desc_input, text::FIELD_DESCRIPTION_PLACEHOLDER.get()),
            (&self.emoji_input, text::FIELD_EMOJI_PLACEHOLDER.get()),
            (&self.model_input, text::FIELD_MODEL_PLACEHOLDER.get()),
            (
                &self.workspace_input,
                text::FIELD_WORKSPACE_PLACEHOLDER.get(),
            ),
            (
                &self.sched_name_input,
                text::SCHEDULE_NAME_PLACEHOLDER.get(),
            ),
            (
                &self.sched_cron_input,
                text::SCHEDULE_CRON_PLACEHOLDER.get(),
            ),
            (
                &self.sched_prompt_input,
                text::SCHEDULE_PROMPT_PLACEHOLDER.get(),
            ),
            (&self.sched_tz_input, schedule_tz_placeholder()),
        ];
        for (slot, placeholder) in updates {
            if let Some(input) = slot {
                input.update(cx, |s, cx| s.set_placeholder(placeholder, window, cx));
            }
        }
    }
}

impl View {
    pub(super) fn ensure_settings_inputs(
        &mut self,
        bot: &BotConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !cx.has_global::<gpui_component::Theme>() {
            return;
        }
        let fresh = self.settings.name_input.is_none();
        if self.settings.name_input.is_none() {
            self.settings.name_input = Some(cx.new(|cx| {
                InputState::new(window, cx).placeholder(text::FIELD_NAME_PLACEHOLDER.get())
            }));
        }
        if self.settings.desc_input.is_none() {
            self.settings.desc_input = Some(cx.new(|cx| {
                InputState::new(window, cx).placeholder(text::FIELD_DESCRIPTION_PLACEHOLDER.get())
            }));
        }
        if self.settings.emoji_input.is_none() {
            self.settings.emoji_input = Some(cx.new(|cx| {
                InputState::new(window, cx).placeholder(text::FIELD_EMOJI_PLACEHOLDER.get())
            }));
        }
        if self.settings.model_input.is_none() {
            let input = cx.new(|cx| {
                InputState::new(window, cx).placeholder(text::FIELD_MODEL_PLACEHOLDER.get())
            });
            // Typing a model changes which efforts it supports: redraw the pills as it changes.
            self.settings.model_input_sub =
                Some(
                    cx.subscribe_in(&input, window, |_, _, ev: &InputEvent, _, cx| {
                        if matches!(ev, InputEvent::Change) {
                            cx.notify();
                        }
                    }),
                );
            self.settings.model_input = Some(input);
        }
        if self.settings.workspace_input.is_none() {
            self.settings.workspace_input = Some(cx.new(|cx| {
                InputState::new(window, cx).placeholder(text::FIELD_WORKSPACE_PLACEHOLDER.get())
            }));
        }
        if self.settings.sched_name_input.is_none() {
            self.settings.sched_name_input = Some(cx.new(|cx| {
                InputState::new(window, cx).placeholder(text::SCHEDULE_NAME_PLACEHOLDER.get())
            }));
        }
        if self.settings.sched_cron_input.is_none() {
            self.settings.sched_cron_input = Some(cx.new(|cx| {
                InputState::new(window, cx).placeholder(text::SCHEDULE_CRON_PLACEHOLDER.get())
            }));
        }
        if self.settings.sched_prompt_input.is_none() {
            self.settings.sched_prompt_input = Some(cx.new(|cx| {
                InputState::new(window, cx).placeholder(text::SCHEDULE_PROMPT_PLACEHOLDER.get())
            }));
        }
        if self.settings.sched_tz_input.is_none() {
            self.settings.sched_tz_input = Some(
                cx.new(|cx| InputState::new(window, cx).placeholder(schedule_tz_placeholder())),
            );
        }
        if self.settings.synced_bot_id.as_ref() != Some(&bot.id) {
            self.settings.sync_from_bot(bot);
        }
        if self.settings.needs_sync_from_bot {
            // Retry on a later frame instead of wiping an active IME preedit.
            if self.settings.input_is_composing(window, cx) {
                return;
            }
            self.settings.needs_sync_from_bot = false;
            let force = std::mem::take(&mut self.settings.force_sync) || fresh;
            if !force && self.settings.has_dirty_edits(cx) {
                return;
            }
            if let Some(i) = &self.settings.name_input {
                let v = bot.name.clone();
                i.update(cx, |s, cx| s.set_value(v, window, cx));
            }
            if let Some(i) = &self.settings.desc_input {
                let v = bot.description.clone();
                i.update(cx, |s, cx| s.set_value(v, window, cx));
            }
            if let Some(i) = &self.settings.emoji_input {
                let v = bot.emoji.clone().unwrap_or_default();
                i.update(cx, |s, cx| s.set_value(v, window, cx));
            }
            if let Some(i) = &self.settings.model_input {
                let v = bot.model.clone().unwrap_or_default();
                i.update(cx, |s, cx| s.set_value(v, window, cx));
            }
            if let Some(i) = &self.settings.workspace_input {
                let v = bot.workspace.clone().unwrap_or_default();
                i.update(cx, |s, cx| s.set_value(v, window, cx));
            }
        }
    }

    pub(super) fn pick_and_upload_avatar(
        &mut self,
        bot_id: BotId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let chosen = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(text::SETTINGS_AVATAR_LABEL.get().into()),
        });
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        self.error = None;
        self.notice = None;
        self.avatar_task = Some(cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let bot_id_bg = bot_id.clone();
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    let refused = |e: avatar::PictureError| e.message().to_owned();
                    let len = std::fs::metadata(&path).map_err(|e| e.to_string())?.len();
                    if usize::try_from(len).map_or(true, |n| n > avatar::PICTURE_MAX_BYTES) {
                        return Err(refused(avatar::PictureError::TooBig));
                    }
                    let picked = std::fs::read(&path).map_err(|e| e.to_string())?;
                    let bytes = avatar::prepare_picture(&picked).map_err(refused)?;
                    let image = decode_png_avatar(&bytes)?;
                    // krilld answers with the stored picture, not the bot.
                    expect_variant(
                        &rpc,
                        &BotRpcRequest::UploadBotAvatar {
                            bot_id: bot_id_bg.clone(),
                            png_bytes: bytes,
                        },
                        |r| matches!(r, BotRpcResponse::BotAvatar(_)).then_some(()),
                        "BotAvatar",
                    )?;
                    let updated = expect_variant(
                        &rpc,
                        &BotRpcRequest::GetBot { bot_id: bot_id_bg },
                        |r| match r {
                            BotRpcResponse::Bot(b) => Some(*b),
                            _ => None,
                        },
                        "Bot",
                    )?;
                    Ok::<_, String>((updated, image))
                })
                .await;
            this.update(cx, |this, cx| {
                if this.host != req_host {
                    return;
                }
                let same_bot = this.selected_bot_id.as_ref() == Some(&bot_id);
                match outcome {
                    Ok((updated, image)) => {
                        this.settings
                            .avatar_stamp_cache
                            .insert(updated.id.clone(), updated.updated_at_ms);
                        this.settings.avatar_cache.insert(updated.id.clone(), image);
                        this.upsert_bot_config(updated);
                        // Orca #47278: drop cached avatars for bots no longer in the list.
                        let live: std::collections::HashSet<&BotId> =
                            this.bots.iter().map(|b| &b.id).collect();
                        this.settings.avatar_cache.retain(|id, _| live.contains(id));
                        this.settings
                            .avatar_stamp_cache
                            .retain(|id, _| live.contains(id));
                        this.emit_badge(cx);
                        if same_bot {
                            this.notice = Some(SharedString::from(text::SAVED.get()));
                        }
                    }
                    Err(err) if same_bot => {
                        this.error = Some(SharedString::from(err));
                    }
                    Err(_) => {}
                }
                cx.notify();
            })
            .ok();
        }));
        let _ = window;
    }

    pub fn clear_bot_avatar(&mut self, bot_id: BotId, cx: &mut Context<Self>) {
        if self.settings.saving {
            return;
        }
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        let save_tok = self.settings.begin_save();
        self.error = None;
        self.notice = None;
        self.settings_save_task = Some(cx.spawn(async move |this, cx| {
            let bot_id_bg = bot_id.clone();
            let res = cx
                .background_executor()
                .spawn(async move {
                    call_checked(
                        &rpc,
                        &BotRpcRequest::UpdateBot(Box::new(UpdateBotParams {
                            bot_id: bot_id_bg,
                            name: None,
                            description: None,
                            emoji: FieldPatch::Unchanged,
                            avatar: FieldPatch::Clear,
                            agent_id: None,
                            model: FieldPatch::Unchanged,
                            effort: FieldPatch::Unchanged,
                            permission_mode: None,
                            workspace: FieldPatch::Unchanged,
                            paused: None,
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
                this.settings.finish_save(save_tok);
                if this.host_gen != origin_host_gen || this.host != req_host {
                    cx.notify();
                    return;
                }
                let same_bot = this.selected_bot_id.as_ref() == Some(&bot_id);
                match res {
                    Ok(BotRpcResponse::Bot(updated)) => {
                        this.settings.avatar_cache.remove(&bot_id);
                        this.settings.avatar_stamp_cache.remove(&bot_id);
                        this.upsert_bot_config(*updated);
                        this.emit_badge(cx);
                        if same_bot {
                            this.notice = Some(SharedString::from(text::SAVED.get()));
                        }
                    }
                    Ok(_) => {
                        this.settings.avatar_cache.remove(&bot_id);
                        this.settings.avatar_stamp_cache.remove(&bot_id);
                        this.emit_badge(cx);
                    }
                    Err(err) if same_bot => this.error = Some(SharedString::from(err)),
                    Err(_) => {}
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    pub fn save_bot_settings(&mut self, bot_id: BotId, cx: &mut Context<Self>) {
        if self.settings.saving {
            return;
        }
        let name = self
            .settings
            .name_input
            .as_ref()
            .map(|i| i.read(cx).value().trim().to_owned())
            .unwrap_or_default();
        if name.is_empty() {
            self.error = Some(SharedString::from(text::ERR_EMPTY_NAME.get()));
            cx.notify();
            return;
        }
        if let Err(err) = krill_proto::bots::validate_bot_name(&name) {
            self.error = Some(SharedString::from(err.to_string()));
            cx.notify();
            return;
        }
        let description = self
            .settings
            .desc_input
            .as_ref()
            .map(|i| i.read(cx).value().trim().to_owned())
            .unwrap_or_default();
        let emoji = match self
            .settings
            .emoji_input
            .as_ref()
            .map(|i| i.read(cx).value().trim().to_owned())
        {
            Some(v) if !v.is_empty() => FieldPatch::Set(v),
            Some(_) => FieldPatch::Clear,
            None => FieldPatch::Unchanged,
        };
        let model_val = self
            .settings
            .model_input
            .as_ref()
            .map(|i| i.read(cx).value().trim().to_owned());
        let model = match model_val.as_deref() {
            Some(v) if !v.is_empty() => FieldPatch::Set(v.to_owned()),
            Some(_) => FieldPatch::Clear,
            None => FieldPatch::Unchanged,
        };
        let workspace = match self
            .settings
            .workspace_input
            .as_ref()
            .map(|i| i.read(cx).value().trim().to_owned())
            .or_else(|| {
                self.settings
                    .workspace
                    .as_deref()
                    .map(|s| s.trim().to_owned())
            }) {
            Some(v) if !v.is_empty() => FieldPatch::Set(v),
            Some(_) | None => FieldPatch::Clear,
        };
        let valid_efforts = effort_options_for_model(
            &self.settings.agent_id,
            model_val.as_deref().filter(|s| !s.is_empty()),
        );
        let eff_trimmed = self.settings.effort.trim();
        let effort = if eff_trimmed.is_empty() || !valid_efforts.contains(&eff_trimmed) {
            FieldPatch::Clear
        } else {
            FieldPatch::Set(eff_trimmed.to_owned())
        };
        let avatar_color_patch = match self.settings.avatar_color {
            c if c == self.settings.avatar_color_loaded => FieldPatch::Unchanged,
            Some(color) => FieldPatch::Set(avatar::format_color(color)),
            None => FieldPatch::Clear,
        };
        let params = UpdateBotParams {
            bot_id: bot_id.clone(),
            name: Some(name),
            description: Some(description),
            emoji,
            avatar: FieldPatch::Unchanged,
            agent_id: (!self.settings.agent_id.is_empty()).then(|| self.settings.agent_id.clone()),
            model,
            effort,
            permission_mode: Some(self.settings.permission_mode),
            workspace,
            paused: None,
            first_run_completed: None,
            notifications: Some(self.settings.notifications),
            schedules: Some(self.settings.schedules.clone()),
            look_around: None,
            memory_tidy: None,
            mcp_tools: None,
            can_orchestrate_bots: None,
        };
        let has_extras_change = avatar_color_patch != FieldPatch::Unchanged;
        let extras = UpdateBotExtrasParams {
            bot_id,
            avatar_color: avatar_color_patch,
            skills: None,
            events: None,
        };

        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        let bot_id_check = params.bot_id.clone();
        let prev_bot = self.bots.iter().find(|b| b.id == params.bot_id);
        let prev_agent = prev_bot.map(|b| krill_proto::agent::canonical_id(&b.agent_id).to_owned());
        let prev_workspace = prev_bot
            .and_then(|b| b.workspace.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let switching_provider = params.agent_id.as_deref().is_some_and(|next| {
            let next_canon = krill_proto::agent::canonical_id(next);
            prev_agent.as_deref().is_some_and(|prev| prev != next_canon)
        });
        if switching_provider {
            cx.emit(super::BotProviderSwitching {
                host: req_host.clone(),
                bot_id: bot_id_check.clone(),
            });
        }
        let save_tok = self.settings.begin_save();
        self.error = None;
        self.notice = None;
        self.settings_save_task = Some(cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let first = call_checked(&rpc, &BotRpcRequest::UpdateBot(Box::new(params)))?;
                    let first_bot = match first {
                        BotRpcResponse::Bot(b) => *b,
                        _ => return Err(unexpected_response_error()),
                    };
                    if !has_extras_change {
                        return Ok::<_, String>((first_bot, None));
                    }
                    match call_checked(&rpc, &BotRpcRequest::UpdateBotExtras(Box::new(extras))) {
                        Ok(BotRpcResponse::Bot(b)) => Ok((*b, None)),
                        Ok(_) => Ok((first_bot, Some(unexpected_response_error()))),
                        Err(extras_err) => Ok((first_bot, Some(extras_err))),
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                this.settings.finish_save(save_tok);
                if this.host_gen != origin_host_gen || this.host != req_host {
                    cx.notify();
                    return;
                }
                let same_bot = this.selected_bot_id.as_ref() == Some(&bot_id_check);
                match res {
                    Ok((updated, extras_err)) => {
                        let provider_changed = prev_agent.as_deref().is_some_and(|prev| {
                            prev != krill_proto::agent::canonical_id(&updated.agent_id)
                        });
                        let next_workspace = updated
                            .workspace
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        let workspace_changed = prev_workspace.as_deref() != next_workspace;
                        if same_bot {
                            this.settings.sync_from_bot(&updated);
                        }
                        if provider_changed && same_bot {
                            this.settings.agent_models = None;
                            this.settings.models_error = None;
                            this.settings.models_loading_for = None;
                            this.settings.models_task = None;
                        }
                        if workspace_changed {
                            this.bot_sessions.retain(|s| s.bot_id != updated.id);
                        } else if provider_changed {
                            let next_agent =
                                krill_proto::agent::canonical_id(&updated.agent_id).to_owned();
                            let structured =
                                super::rpc::supports_structured_engine_for_agent(&next_agent);
                            for sess in &mut this.bot_sessions {
                                if sess.bot_id == updated.id {
                                    if sess.working {
                                        sess.staged_agent_id = Some(next_agent.clone());
                                    } else {
                                        sess.active_agent_id = Some(next_agent.clone());
                                        sess.staged_agent_id = None;
                                        if structured
                                            && sess.lifecycle
                                                != krill_proto::bots::BotSessionLifecycle::Closed
                                        {
                                            sess.engine_mode =
                                                krill_proto::bots::BotEngineMode::Structured;
                                            sess.lifecycle =
                                                krill_proto::bots::BotSessionLifecycle::AtRest;
                                            sess.pid = 0;
                                        }
                                    }
                                }
                            }
                        }
                        this.upsert_bot_config(updated);
                        this.emit_badge(cx);
                        this.emit_sessions_changed(cx);
                        if same_bot {
                            if let Some(err) = extras_err {
                                this.error = Some(SharedString::from(err));
                            } else {
                                this.notice = Some(SharedString::from(text::SAVED.get()));
                            }
                        }
                    }
                    Err(err) if same_bot => {
                        this.error = Some(SharedString::from(err));
                    }
                    Err(_) => {}
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Loads an existing schedule into the Add/Edit form for inline editing (`D-01`).
    pub fn start_edit_schedule(
        &mut self,
        sched: &BotScheduleConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings.sched_editing_id = Some(sched.id.clone());
        self.settings.sched_delete_armed = None;
        if let Some(i) = &self.settings.sched_name_input {
            let v = sched.name.clone();
            i.update(cx, |s, cx| s.set_value(v, window, cx));
        }
        if let Some(i) = &self.settings.sched_cron_input {
            let v = sched.cron.clone();
            i.update(cx, |s, cx| s.set_value(v, window, cx));
        }
        if let Some(i) = &self.settings.sched_prompt_input {
            let v = sched.prompt.clone();
            i.update(cx, |s, cx| s.set_value(v, window, cx));
        }
        if let Some(i) = &self.settings.sched_tz_input {
            let v = sched.timezone.clone().unwrap_or_default();
            i.update(cx, |s, cx| s.set_value(v, window, cx));
        }
        self.error = None;
        cx.notify();
    }

    /// Cancels an in-progress schedule edit and clears the form inputs (`D-01`).
    pub fn cancel_edit_schedule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.sched_editing_id = None;
        for i in [
            &self.settings.sched_name_input,
            &self.settings.sched_cron_input,
            &self.settings.sched_prompt_input,
            &self.settings.sched_tz_input,
        ]
        .into_iter()
        .flatten()
        {
            i.update(cx, |s, cx| s.set_value(String::new(), window, cx));
        }
        self.error = None;
        cx.notify();
    }

    /// Triggers an immediate run of `schedule_id` via `BotRpcRequest::RunScheduleNow` (`D-01`).
    pub fn run_schedule_now(&mut self, bot_id: BotId, schedule_id: String, cx: &mut Context<Self>) {
        self.home_rpc(
            BotRpcRequest::RunScheduleNow {
                bot_id,
                schedule_id,
            },
            Some(hm::RUN_QUEUED.get()),
            cx,
        );
    }

    pub fn add_schedule(&mut self, bot_id: BotId, cx: &mut Context<Self>) {
        if self.settings.saving {
            return;
        }
        let name = self
            .settings
            .sched_name_input
            .as_ref()
            .map(|i| i.read(cx).value().trim().to_owned())
            .unwrap_or_default();
        let cron = self
            .settings
            .sched_cron_input
            .as_ref()
            .map(|i| i.read(cx).value().trim().to_owned())
            .unwrap_or_default();
        let prompt = self
            .settings
            .sched_prompt_input
            .as_ref()
            .map(|i| i.read(cx).value().trim().to_owned())
            .unwrap_or_default();
        let timezone = self
            .settings
            .sched_tz_input
            .as_ref()
            .map(|i| i.read(cx).value().trim().to_owned())
            .filter(|s| !s.is_empty());
        if name.is_empty() || cron.is_empty() || prompt.is_empty() {
            self.error = Some(SharedString::from(text::ERR_EMPTY_SCHEDULE.get()));
            cx.notify();
            return;
        }
        let mut next = self.settings.schedules.clone();
        if let Some(edit_id) = self.settings.sched_editing_id.as_deref()
            && let Some(slot) = next.iter_mut().find(|s| s.id == edit_id)
        {
            slot.name = name;
            slot.cron = cron;
            slot.prompt = prompt;
            slot.timezone = timezone;
        } else {
            next.push(BotScheduleConfig {
                id: format!("sched-{}", now_unix_ms()),
                name,
                cron,
                prompt,
                enabled: true,
                timezone,
                once: false,
                run_at_ms: None,
                last_fired_ms: None,
            });
        }
        self.persist_schedules(bot_id, next, true, cx);
    }

    pub fn toggle_schedule_enabled(
        &mut self,
        bot_id: BotId,
        schedule_id: &str,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let mut next = self.settings.schedules.clone();
        if let Some(slot) = next.iter_mut().find(|s| s.id == schedule_id) {
            slot.enabled = enabled;
        }
        self.persist_schedules(bot_id, next, false, cx);
    }

    /// Remove with a confirming second click: the first click arms this schedule's button.
    pub(super) fn remove_schedule_confirmed(
        &mut self,
        bot_id: BotId,
        schedule_id: &str,
        cx: &mut Context<Self>,
    ) {
        if arm_or_confirm(&mut self.settings.sched_delete_armed, schedule_id) {
            self.remove_schedule(bot_id, schedule_id, cx);
        } else {
            cx.notify();
        }
    }

    pub fn remove_schedule(&mut self, bot_id: BotId, schedule_id: &str, cx: &mut Context<Self>) {
        if self.settings.sched_editing_id.as_deref() == Some(schedule_id) {
            self.settings.sched_editing_id = None;
        }
        let mut next = self.settings.schedules.clone();
        next.retain(|s| s.id != schedule_id);
        self.persist_schedules(bot_id, next, false, cx);
    }

    pub(super) fn persist_schedules(
        &mut self,
        bot_id: BotId,
        schedules: Vec<BotScheduleConfig>,
        clear_inputs: bool,
        cx: &mut Context<Self>,
    ) {
        if self.settings.saving {
            return;
        }
        let params = UpdateBotParams {
            bot_id,
            name: None,
            description: None,
            emoji: FieldPatch::Unchanged,
            avatar: FieldPatch::Unchanged,
            agent_id: None,
            model: FieldPatch::Unchanged,
            effort: FieldPatch::Unchanged,
            permission_mode: None,
            workspace: FieldPatch::Unchanged,
            paused: None,
            first_run_completed: None,
            notifications: None,
            schedules: Some(schedules),
            look_around: None,
            memory_tidy: None,
            mcp_tools: None,
            can_orchestrate_bots: None,
        };
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        let bot_id_check = params.bot_id.clone();
        let save_tok = self.settings.begin_save();
        self.error = None;
        self.notice = None;
        let up_bot = bot_id_check.clone();
        self.settings_save_task = Some(cx.spawn(async move |this, cx| {
            let (res, upcoming) = cx
                .background_executor()
                .spawn(async move {
                    let res = call_checked(&rpc, &BotRpcRequest::UpdateBot(Box::new(params)));
                    let upcoming = if matches!(res, Ok(BotRpcResponse::Bot(_))) {
                        match call_checked(&rpc, &BotRpcRequest::GetBotUpcoming { bot_id: up_bot })
                        {
                            Ok(BotRpcResponse::Upcoming(up)) => Some(up),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    (res, upcoming)
                })
                .await;
            this.update(cx, |this, cx| {
                this.settings.finish_save(save_tok);
                if this.host_gen != origin_host_gen || this.host != req_host {
                    cx.notify();
                    return;
                }
                let same_bot = this.selected_bot_id.as_ref() == Some(&bot_id_check);
                match res {
                    Ok(BotRpcResponse::Bot(updated)) => {
                        if same_bot {
                            this.settings.schedules.clone_from(&updated.schedules);
                            if clear_inputs {
                                this.settings.sched_editing_id = None;
                                let handle = this.window_handle;
                                clear_input_on_window(
                                    &mut this.settings.sched_name_input,
                                    handle,
                                    cx,
                                );
                                clear_input_on_window(
                                    &mut this.settings.sched_cron_input,
                                    handle,
                                    cx,
                                );
                                clear_input_on_window(
                                    &mut this.settings.sched_prompt_input,
                                    handle,
                                    cx,
                                );
                                clear_input_on_window(
                                    &mut this.settings.sched_tz_input,
                                    handle,
                                    cx,
                                );
                            }
                            this.notice = Some(SharedString::from(text::SAVED.get()));
                        }
                        if let Some(up) = upcoming {
                            this.items
                                .upcoming_cache
                                .insert(bot_id_check.clone(), up.clone());
                            if same_bot {
                                this.items.upcoming = Some(up);
                            }
                        }
                        this.upsert_bot_config(*updated);
                        this.emit_badge(cx);
                    }
                    Ok(_) => {
                        if same_bot {
                            this.error = Some(SharedString::from(unexpected_response_error()));
                        }
                    }
                    Err(err) => {
                        if same_bot {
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

    pub(super) fn render_settings_tab(
        &mut self,
        bot: &BotConfig,
        p: &ui::Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        if self.mode == super::Mode::Panel {
            if self.settings.page == super::settings_root::SettingsPage::Schedules {
                self.ensure_settings_inputs(bot, window, cx);
            }
            return self.render_settings_subpage(bot, p, window, cx);
        }
        self.ensure_settings_inputs(bot, window, cx);
        let bot_id_save = bot.id.clone();
        let bot_id_avatar = bot.id.clone();
        let bot_id_clear_avatar = bot.id.clone();
        let bot_id_sched_add = bot.id.clone();

        // Orca #47382, as the panel's Agent page: only enabled/installed agents (and the
        // bot's current one), inside one segmented track (DESK-20).
        let active_runtime = krill_proto::agent::canonical_id(&self.settings.agent_id).to_owned();
        let enabled_runtimes = super::pickers::available_runtimes(self.host.is_local(), cx);
        let mut runtime_items = Vec::new();
        for rt in BOT_RUNTIMES {
            let is_active = active_runtime == rt.id;
            if !runtime_listed(rt.id, is_active, &enabled_runtimes) {
                continue;
            }
            runtime_items.push(
                ui::segment(
                    p,
                    format!("bots-settings-rt-{}", rt.id),
                    rt.label(),
                    is_active,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    if krill_proto::agent::canonical_id(&this.settings.agent_id) != rt.id {
                        rt.id.clone_into(&mut this.settings.agent_id);
                        this.settings.effort.clear();
                        this.settings.agent_models = None;
                        this.settings.models_error = None;
                        this.settings.models_loading_for = None;
                        this.settings.models_task = None;
                        if let Some(input) = &this.settings.model_input {
                            input.update(cx, |s, cx| s.set_value(String::new(), window, cx));
                        }
                        cx.notify();
                    }
                })),
            );
        }
        let runtime_pills = ui::segmented_control(p, runtime_items);

        let current_model = self
            .settings
            .model_input
            .as_ref()
            .map(|i| i.read(cx).value().trim().to_owned())
            .filter(|s| !s.is_empty());
        let effort_options =
            effort_options_for_model(&self.settings.agent_id, current_model.as_deref());
        let supports_effort = effort_options.len() > 1;
        let effort_pills = ui::segmented_control(
            p,
            effort_options.iter().copied().map(|eff| {
                let id = format!(
                    "bots-settings-effort-{}",
                    if eff.is_empty() { "default" } else { eff }
                );
                ui::segment(
                    p,
                    SharedString::from(id),
                    effort_label(eff),
                    self.settings.effort == eff,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    eff.clone_into(&mut this.settings.effort);
                    cx.notify();
                }))
            }),
        );

        let perm_pills = ui::segmented_control(
            p,
            [
                (Permission::Manual, "manual", text::PERMISSION_MANUAL.get()),
                (Permission::Yolo, "yolo", text::PERMISSION_YOLO.get()),
            ]
            .into_iter()
            .map(|(perm, suffix, label)| {
                ui::segment(
                    p,
                    format!("bots-settings-perm-{suffix}"),
                    label,
                    self.settings.permission_mode == perm,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.settings.permission_mode = perm;
                    cx.notify();
                }))
            }),
        );

        // Orca's background swatches; a stored colour outside them shows as one more swatch.
        let current = self
            .settings
            .avatar_color
            .unwrap_or(avatar::DEFAULT_BACKGROUND);
        let mut swatches: Vec<u32> = ui::BOT_AVATAR_BACKGROUNDS.iter().map(|(c, _)| *c).collect();
        if !swatches.contains(&current) {
            swatches.push(current);
        }
        let mut color_swatches = div().flex().flex_wrap().items_center().gap_1();
        for rgb in swatches {
            let active = rgb == current;
            let name = avatar::background_label(rgb)
                .map_or_else(|| avatar::format_color(rgb), str::to_owned);
            color_swatches = color_swatches.child(
                div()
                    .id(SharedString::from(format!("bots-settings-color-{rgb:06x}")))
                    .role(gpui::Role::Button)
                    .tab_index(0)
                    .aria_label(name)
                    .size(px(20.))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_2()
                    .border_color(if active {
                        p.foreground
                    } else {
                        ui::transparent()
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.settings.avatar_color =
                            (rgb != avatar::DEFAULT_BACKGROUND).then_some(rgb);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .size(px(14.))
                            .rounded_full()
                            .bg(ui::bot_avatar_background(rgb))
                            .border_1()
                            .border_color(p.border),
                    ),
            );
        }

        let avatar_preview = self.settings.avatar_cache.get(&bot.id).cloned();
        let identity_card = ui::card(p)
            .debug_selector(|| "bots-settings-identity-card".into())
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_size(ui::TEXT_SM)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.foreground)
                    .child(text::SETTINGS_IDENTITY_HEADING.get()),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    // Orca's settings card: the bot's face at 40 px, previewing the picked colour.
                    .child(avatar::render(
                        &avatar::Avatar::from_fields(
                            bot.avatar.as_deref(),
                            Some(&avatar::format_color(current)),
                            bot.emoji.as_deref(),
                            &bot.name,
                        ),
                        avatar_preview,
                        &bot.name,
                        px(40.),
                        ui::RADIUS_LG,
                        p,
                    ))
                    .child(ui::field_label(text::SETTINGS_AVATAR_LABEL.get(), None, p))
                    .child(
                        ui::secondary(
                            "bots-settings-upload-avatar",
                            text::SETTINGS_UPLOAD_AVATAR_BTN.get(),
                        )
                        .debug_selector(|| "bots-settings-upload-avatar".into())
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.pick_and_upload_avatar(bot_id_avatar.clone(), window, cx);
                            },
                        )),
                    )
                    .when(bot.avatar.is_some(), |d| {
                        d.child(
                            ui::ghost(
                                "bots-settings-clear-avatar",
                                text::SETTINGS_CLEAR_AVATAR_BTN.get(),
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.clear_bot_avatar(bot_id_clear_avatar.clone(), cx);
                                },
                            )),
                        )
                    }),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(200.))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(ui::field_label(text::FIELD_NAME.get(), None, p))
                            .children(
                                self.settings
                                    .name_input
                                    .as_ref()
                                    .map(|i| Input::new(i).small()),
                            ),
                    )
                    .child(
                        div()
                            .w(px(110.))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(ui::field_label(text::FIELD_EMOJI.get(), None, p))
                            .children(
                                self.settings
                                    .emoji_input
                                    .as_ref()
                                    .map(|i| Input::new(i).small()),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(ui::field_label(text::FIELD_DESCRIPTION.get(), None, p))
                    .children(
                        self.settings
                            .desc_input
                            .as_ref()
                            .map(|i| Input::new(i).small()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(ui::field_label(
                        text::SETTINGS_AVATAR_COLOR_LABEL.get(),
                        None,
                        p,
                    ))
                    .child(color_swatches),
            );

        let runtime_card = ui::card(p)
            .debug_selector(|| "bots-settings-runtime-card".into())
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_size(ui::TEXT_SM)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.foreground)
                    .child(text::SETTINGS_RUNTIME_HEADING.get()),
            )
            .child(runtime_pills)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .when(supports_effort, |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(ui::field_label(text::FIELD_EFFORT.get(), None, p))
                                .child(effort_pills),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(ui::field_label(text::FIELD_PERMISSION.get(), None, p))
                            .child(perm_pills),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(200.))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(ui::field_label(text::FIELD_MODEL.get(), None, p))
                            .children(
                                self.settings
                                    .model_input
                                    .as_ref()
                                    .map(|i| Input::new(i).small()),
                            ),
                    )
                    .child({
                        let current_ws = self
                            .settings
                            .workspace_input
                            .as_ref()
                            .map(|i| i.read(cx).value().trim().to_owned())
                            .filter(|s| !s.is_empty())
                            .or_else(|| self.settings.workspace.clone());
                        let (current_idx, choices) = super::settings_root::linked_project_choices(
                            &self.available_projects,
                            current_ws.as_deref(),
                            text::SV_NONE.get(),
                        );
                        let menu_choices: Vec<(usize, SharedString)> = choices
                            .iter()
                            .enumerate()
                            .map(|(i, (_, label))| (i, label.clone()))
                            .collect();
                        let paths: Vec<Option<String>> =
                            choices.into_iter().map(|(p, _)| p).collect();
                        let ent = cx.entity();
                        div()
                            .flex_1()
                            .min_w(px(240.))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(ui::field_label(text::SV_LINKED_PROJECT.get(), None, p))
                            .child(super::settings_root::row_select(
                                "bots-settings-linked-project-select",
                                text::SV_LINKED_PROJECT.get(),
                                current_idx,
                                menu_choices,
                                |b| {
                                    b.small().w_full().debug_selector(|| {
                                        "bots-settings-linked-project-select".into()
                                    })
                                },
                                move |idx, window, cx| {
                                    let Some(next_path) = paths.get(idx).cloned() else {
                                        return;
                                    };
                                    ent.update(cx, |this, cx| {
                                        this.settings.workspace.clone_from(&next_path);
                                        if let Some(input) = &this.settings.workspace_input {
                                            let val = next_path.unwrap_or_default();
                                            input.update(cx, |s, cx| s.set_value(val, window, cx));
                                        }
                                        cx.notify();
                                    });
                                },
                            ))
                            .child(
                                div()
                                    .text_size(ui::TEXT_2XS)
                                    .text_color(p.muted_foreground)
                                    .child(text::SV_LINKED_PROJECT_DESC.get()),
                            )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .pt_2()
                    .border_t_1()
                    .border_color(p.border)
                    .child(
                        div()
                            .text_size(ui::TEXT_XS)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.foreground)
                            .child(text::SETTINGS_NOTIFICATIONS_HEADING.get()),
                    )
                    .child({
                        let ent = cx.entity();
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(ui::label(p, text::NOTIFY_NEEDS_PERMISSION.get(), None))
                            .child(
                                ui::switch(
                                    p,
                                    "bots-notify-permission",
                                    self.settings.notifications.needs_permission,
                                    false,
                                    move |checked, _, cx| {
                                        ent.update(cx, |this, cx| {
                                            this.settings.notifications.needs_permission = checked;
                                            cx.notify();
                                        });
                                    },
                                )
                                .aria_label(text::NOTIFY_NEEDS_PERMISSION.get()),
                            )
                    })
                    .child({
                        let ent = cx.entity();
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(ui::label(p, text::NOTIFY_TASK_COMPLETE.get(), None))
                            .child(
                                ui::switch(
                                    p,
                                    "bots-notify-complete",
                                    self.settings.notifications.task_complete,
                                    false,
                                    move |checked, _, cx| {
                                        ent.update(cx, |this, cx| {
                                            this.settings.notifications.task_complete = checked;
                                            cx.notify();
                                        });
                                    },
                                )
                                .aria_label(text::NOTIFY_TASK_COMPLETE.get()),
                            )
                    })
                    .child({
                        let ent = cx.entity();
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(ui::label(p, text::NOTIFY_COULD_NOT_FINISH.get(), None))
                            .child(
                                ui::switch(
                                    p,
                                    "bots-notify-fail",
                                    self.settings.notifications.could_not_finish,
                                    false,
                                    move |checked, _, cx| {
                                        ent.update(cx, |this, cx| {
                                            this.settings.notifications.could_not_finish = checked;
                                            cx.notify();
                                        });
                                    },
                                )
                                .aria_label(text::NOTIFY_COULD_NOT_FINISH.get()),
                            )
                    }),
            )
            .child(
                div().flex().justify_end().child(
                    ui::button_with_reserved_label(
                        "bots-settings-save",
                        text::SETTINGS_SAVE_BTN.get(),
                        text::SV_SAVING.get(),
                        self.settings.saving,
                    )
                    .primary()
                    .small()
                    .debug_selector(|| "bots-settings-save".into())
                    .disabled(self.settings.saving)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.save_bot_settings(bot_id_save.clone(), cx);
                    })),
                ),
            );

        let sched_heading = text::SETTINGS_SCHEDULES_HEADING
            .format(&[("n", &self.settings.schedules.len().to_string())]);
        let mut sched_list = div().flex().flex_col().gap_2();
        if self.settings.schedules.is_empty() {
            sched_list = sched_list.child(
                div()
                    .text_size(ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .child(text::SCHEDULE_EMPTY.get()),
            );
        } else {
            for (idx, sched) in self.settings.schedules.iter().enumerate() {
                let sid_toggle = sched.id.clone();
                let sid_del = sched.id.clone();
                let sid_run = sched.id.clone();
                let sched_for_edit = sched.clone();
                let bid_toggle = bot.id.clone();
                let bid_del = bot.id.clone();
                let bid_run = bot.id.clone();
                let aria_lbl = format!("{} ({})", sched.name, text::ENABLE_LABEL.get());
                let armed_del = self.settings.sched_delete_armed.as_deref() == Some(&sched.id);
                let tz_label = sched
                    .timezone
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map_or_else(|| schedule_tz_local_label().to_owned(), ToOwned::to_owned);
                sched_list = sched_list.child(
                    div()
                        .w_full()
                        .px_3()
                        .py_2()
                        .rounded(ui::RADIUS_SM)
                        .border_1()
                        .border_color(p.border)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .text_size(ui::TEXT_XS)
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(p.foreground)
                                                .child(sched.name.clone()),
                                        )
                                        .child(ui::badge(
                                            p,
                                            ui::BadgeTone::Muted,
                                            sched.cron.clone(),
                                        ))
                                        .child(ui::badge(p, ui::BadgeTone::Muted, tz_label)),
                                )
                                .child(
                                    div()
                                        .text_size(ui::TEXT_2XS)
                                        .text_color(p.muted_foreground)
                                        .child(sched.prompt.clone()),
                                ),
                        )
                        .child(
                            ui::controls()
                                .child(
                                    ui::ghost(
                                        SharedString::from(format!("bots-sched-run-{idx}")),
                                        hm::RUN_NOW.get(),
                                    )
                                    .debug_selector(move || format!("bots-sched-run-{idx}"))
                                    .disabled(self.settings.saving || bot.paused)
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.run_schedule_now(
                                                bid_run.clone(),
                                                sid_run.clone(),
                                                cx,
                                            );
                                        },
                                    )),
                                )
                                .child(
                                    ui::ghost(
                                        SharedString::from(format!("bots-sched-edit-{idx}")),
                                        text::SV_EDIT.get(),
                                    )
                                    .debug_selector(move || format!("bots-sched-edit-{idx}"))
                                    .disabled(self.settings.saving)
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.start_edit_schedule(&sched_for_edit, window, cx);
                                        },
                                    )),
                                )
                                .child({
                                    let ent = cx.entity();
                                    ui::switch(
                                        p,
                                        SharedString::from(format!("bots-sched-toggle-{idx}")),
                                        sched.enabled,
                                        self.settings.saving,
                                        move |checked, _, cx| {
                                            let bid = bid_toggle.clone();
                                            let sid = sid_toggle.clone();
                                            ent.update(cx, |this, cx| {
                                                this.toggle_schedule_enabled(
                                                    bid, &sid, checked, cx,
                                                );
                                            });
                                        },
                                    )
                                    .aria_label(aria_lbl)
                                })
                                .child(
                                    ui::danger_confirm(
                                        format!("bots-sched-del-{idx}"),
                                        text::CUSTOM_MCP_REMOVE_BTN.get(),
                                        ux::SCHEDULE_REMOVE_CONFIRM.get(),
                                        armed_del,
                                    )
                                    .disabled(self.settings.saving)
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.remove_schedule_confirmed(
                                                bid_del.clone(),
                                                &sid_del,
                                                cx,
                                            );
                                        },
                                    )),
                                ),
                        ),
                );
            }
        }

        let is_editing_sched = self.settings.sched_editing_id.is_some();
        let schedules_card = ui::card(p)
            .debug_selector(|| "bots-settings-schedules-card".into())
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_size(ui::TEXT_SM)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.foreground)
                    .child(sched_heading),
            )
            .child(sched_list)
            .child(
                div()
                    .pt_2()
                    .border_t_1()
                    .border_color(p.border)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .children(self.settings.sched_name_input.as_ref().map(|i| {
                                div().flex_1().min_w(px(160.)).child(Input::new(i).small())
                            }))
                            .children(self.settings.sched_cron_input.as_ref().map(|i| {
                                div()
                                    .flex_1()
                                    .min_w(px(120.))
                                    .max_w_full()
                                    .child(Input::new(i).small())
                            }))
                            .children(self.settings.sched_tz_input.as_ref().map(|i| {
                                div()
                                    .flex_1()
                                    .min_w(px(150.))
                                    .max_w_full()
                                    .child(Input::new(i).small())
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .children(
                                self.settings
                                    .sched_prompt_input
                                    .as_ref()
                                    .map(|i| div().flex_1().min_w_0().child(Input::new(i).small())),
                            )
                            .when(is_editing_sched, |d| {
                                d.child(
                                    ui::ghost("bots-sched-cancel-edit", text::CANCEL.get())
                                        .debug_selector(|| "bots-sched-cancel-edit".into())
                                        .disabled(self.settings.saving)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.cancel_edit_schedule(window, cx);
                                        })),
                                )
                            })
                            .child(
                                ui::secondary(
                                    "bots-sched-add",
                                    if is_editing_sched {
                                        text::SAVE.get()
                                    } else {
                                        text::SCHEDULE_ADD_BTN.get()
                                    },
                                )
                                .debug_selector(|| "bots-sched-add".into())
                                .disabled(self.settings.saving)
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.add_schedule(bot_id_sched_add.clone(), cx);
                                    },
                                )),
                            ),
                    ),
            );

        div()
            .id("bots-tab-settings-body")
            .debug_selector(|| "bots-tab-settings-body".into())
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_5()
            .py_4()
            .flex()
            .flex_col()
            .gap_4()
            .child(identity_card)
            .child(runtime_card)
            .child(schedules_card)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[gpui::test]
    fn stale_save_and_schedule_completions_do_not_clobber_switched_bot_or_host(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let bot_a_id = BotId::new("bot-a").unwrap();
        let bot_b_id = BotId::new("bot-b").unwrap();
        let bot_a = BotConfig::new(bot_a_id.clone(), "Alpha", "claude", 1_700_000_000_000).unwrap();
        let bot_b = BotConfig::new(bot_b_id.clone(), "Beta", "claude", 1_700_000_000_001).unwrap();
        let bots_state = Arc::new(Mutex::new(vec![bot_a, bot_b.clone()]));
        let bs = bots_state.clone();
        let rpc: super::super::BotRpcCall = Arc::new(move |req| match req {
            BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(bs.lock().unwrap().clone())),
            BotRpcRequest::UpdateBot(params) => {
                let mut list = bs.lock().unwrap();
                let target = list.iter_mut().find(|b| b.id == params.bot_id).unwrap();
                if let Some(name) = &params.name {
                    target.name.clone_from(name);
                }
                if let Some(schedules) = &params.schedules {
                    target.schedules.clone_from(schedules);
                }
                Ok(BotRpcResponse::Bot(Box::new(target.clone())))
            }
            _ => Ok(BotRpcResponse::Ok),
        });

        let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx));
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.confirm_select_bot(bot_a_id.clone(), cx);
                v.set_detail_tab(super::super::DetailTab::Settings, cx);
                let bot = v.selected_bot().unwrap().clone();
                v.ensure_settings_inputs(&bot, window, cx);
                if let Some(input) = &v.settings.name_input {
                    input.update(cx, |s, cx| {
                        s.set_value("Alpha Renamed".to_owned(), window, cx);
                    });
                }
                v.save_bot_settings(bot_a_id.clone(), cx);
                // Simulate switching selection to Bot B before Bot A's save task completes.
                v.selected_bot_id = Some(bot_b_id.clone());
                v.settings.sync_from_bot(&bot_b);
                v.settings.saving = false;
            });
        });
        vcx.run_until_parked();

        vcx.update(|_, cx| {
            let v = view.read(cx);
            let alpha = v.bots.iter().find(|b| b.id == bot_a_id).unwrap();
            assert_eq!(alpha.name, "Alpha Renamed");
            assert_eq!(v.settings.synced_bot_id.as_ref(), Some(&bot_b_id));
            assert!(
                v.notice.is_none(),
                "stale Bot A save must not flash Saved notice on Bot B"
            );
        });

        // Stale schedule save for Bot A must not overwrite Bot B's settings.schedules.
        let sched = BotScheduleConfig {
            id: "sched-1".to_owned(),
            name: "Daily".to_owned(),
            cron: "0 9 * * *".to_owned(),
            prompt: "check".to_owned(),
            enabled: true,
            timezone: None,
            once: false,
            run_at_ms: None,
            last_fired_ms: None,
        };
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.selected_bot_id = Some(bot_a_id.clone());
                v.persist_schedules(bot_a_id.clone(), vec![sched], false, cx);
                v.selected_bot_id = Some(bot_b_id.clone());
                v.settings.sync_from_bot(&bot_b);
                v.settings.saving = false;
            });
        });
        vcx.run_until_parked();

        vcx.update(|_, cx| {
            let v = view.read(cx);
            let alpha = v.bots.iter().find(|b| b.id == bot_a_id).unwrap();
            assert_eq!(alpha.schedules.len(), 1);
            assert!(
                v.settings.schedules.is_empty(),
                "Bot B schedules must stay untouched"
            );
            assert!(v.notice.is_none());
        });

        // Host switch ignores late completion entirely.
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.selected_bot_id = Some(bot_a_id.clone());
                v.persist_schedules(bot_a_id.clone(), Vec::new(), false, cx);
                v.host = crate::hosts::HostId::Remote("iroh:other".into());
            });
        });
        vcx.run_until_parked();

        vcx.update(|_, cx| {
            let v = view.read(cx);
            let alpha = v.bots.iter().find(|b| b.id == bot_a_id).unwrap();
            assert_eq!(
                alpha.schedules.len(),
                1,
                "stale completion from previous host must not mutate current host bots"
            );
            assert!(
                !v.settings.saving,
                "D-02: settings.saving must clear unconditionally when save task settles"
            );
        });
    }

    #[gpui::test]
    fn d01_schedule_edit_preserves_id_and_timezone_and_d03_workspace_change_retires_sessions(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let bot_id = BotId::new("sched-ws-bot").unwrap();
        let mut bot = BotConfig::new(bot_id.clone(), "Alpha", "claude", 1_700_000_000_000).unwrap();
        bot.workspace = Some("/work/repo-a".to_owned());
        bot.schedules = vec![BotScheduleConfig {
            id: "sched-existing".to_owned(),
            name: "Morning".to_owned(),
            cron: "0 9 * * *".to_owned(),
            prompt: "Summarize".to_owned(),
            enabled: false,
            timezone: Some("Asia/Seoul".to_owned()),
            once: false,
            run_at_ms: None,
            last_fired_ms: None,
        }];
        let bots_state = Arc::new(Mutex::new(vec![bot]));
        let bs = bots_state.clone();
        let rpc: super::super::BotRpcCall = Arc::new(move |req| match req {
            BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(bs.lock().unwrap().clone())),
            BotRpcRequest::UpdateBot(params) => {
                let mut list = bs.lock().unwrap();
                let target = list.iter_mut().find(|b| b.id == params.bot_id).unwrap();
                if let Some(schedules) = &params.schedules {
                    target.schedules.clone_from(schedules);
                }
                match &params.workspace {
                    FieldPatch::Set(w) => target.workspace = Some(w.clone()),
                    FieldPatch::Clear => target.workspace = None,
                    FieldPatch::Unchanged => {}
                }
                Ok(BotRpcResponse::Bot(Box::new(target.clone())))
            }
            _ => Ok(BotRpcResponse::Ok),
        });

        let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx));
        vcx.run_until_parked();

        // D-01: load existing schedule into edit form, update name & timezone, preserve ID & enabled=false.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.confirm_select_bot(bot_id.clone(), cx);
                let cur = v.selected_bot().unwrap().clone();
                v.ensure_settings_inputs(&cur, window, cx);
                let existing = cur.schedules[0].clone();
                v.start_edit_schedule(&existing, window, cx);
                assert_eq!(
                    v.settings.sched_editing_id.as_deref(),
                    Some("sched-existing")
                );
                assert_eq!(
                    v.settings
                        .sched_tz_input
                        .as_ref()
                        .map(|i| i.read(cx).value().to_string()),
                    Some("Asia/Seoul".to_owned())
                );
                if let Some(i) = &v.settings.sched_name_input {
                    i.update(cx, |s, cx| s.set_value("Evening".to_owned(), window, cx));
                }
                if let Some(i) = &v.settings.sched_tz_input {
                    i.update(cx, |s, cx| s.set_value("UTC".to_owned(), window, cx));
                }
                v.add_schedule(bot_id.clone(), cx);
            });
        });
        vcx.run_until_parked();

        view.read_with(vcx, |v, _| {
            assert!(v.settings.sched_editing_id.is_none());
            assert_eq!(v.settings.schedules.len(), 1);
            let s = &v.settings.schedules[0];
            assert_eq!(s.id, "sched-existing");
            assert_eq!(s.name, "Evening");
            assert_eq!(s.timezone.as_deref(), Some("UTC"));
            assert!(!s.enabled, "editing must preserve existing enabled flag");
        });

        // D-03: changing workspace via Modal save_bot_settings must retire cached bot_sessions.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.bot_sessions.push(krill_proto::bots::BotSessionSummary {
                    session_id: krill_proto::SessionId(99),
                    bot_id: bot_id.clone(),
                    link_id: None,
                    pid: 123,
                    live: true,
                    working: false,
                    label: "Alpha".to_owned(),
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
                v.settings.workspace = Some("/work/repo-b".to_owned());
                if let Some(i) = &v.settings.workspace_input {
                    i.update(cx, |s, cx| {
                        s.set_value("/work/repo-b".to_owned(), window, cx);
                    });
                }
                v.save_bot_settings(bot_id.clone(), cx);
            });
        });
        vcx.run_until_parked();

        view.read_with(vcx, |v, _| {
            assert!(
                v.bot_sessions.iter().all(|s| s.bot_id != bot_id),
                "D-03: workspace change in Modal settings must retire cached bot_sessions"
            );
        });
    }
}

#[cfg(test)]
mod settings_ux_tests {
    use super::super::settings_pages::ran_last_night;
    use super::super::settings_root::remote_host_name;
    use super::super::soul_memory::SoulMemoryState;
    use super::{arm_or_confirm, runtime_listed};
    use crate::hosts::HostId;

    #[test]
    fn second_click_confirms_and_a_different_target_rearms() {
        let mut slot = None;
        assert!(!arm_or_confirm(&mut slot, "a"));
        assert_eq!(slot.as_deref(), Some("a"));
        assert!(
            !arm_or_confirm(&mut slot, "b"),
            "another row arms, not confirms"
        );
        assert!(arm_or_confirm(&mut slot, "b"));
        assert!(slot.is_none());
    }

    #[test]
    fn runtime_list_hides_uninstalled_but_keeps_current_and_unknown() {
        assert!(runtime_listed("codex", false, &["claude", "codex"]));
        assert!(!runtime_listed("grok", false, &["claude", "codex"]));
        assert!(runtime_listed("grok", true, &["claude"]));
        assert!(runtime_listed("grok", false, &[]));
    }

    #[test]
    fn last_night_title_only_for_this_mornings_early_run() {
        assert!(ran_last_night("2026-12-08", 3, "2026-12-08"));
        assert!(!ran_last_night("2026-12-01", 3, "2026-12-08"));
        assert!(!ran_last_night("2026-12-08", 14, "2026-12-08"));
        assert!(!ran_last_night("", 3, ""));
    }

    #[test]
    fn remote_host_falls_back_to_its_id() {
        let host = HostId::Remote("srv-1".to_owned());
        let named = vec![(host.clone(), "Studio".to_owned(), ())];
        assert_eq!(remote_host_name(&named, &host), "Studio");
        let blank = vec![(host.clone(), " ".to_owned(), ())];
        assert_eq!(remote_host_name(&blank, &host), "srv-1");
        assert_eq!(remote_host_name::<()>(&[], &host), "srv-1");
    }

    #[test]
    fn topic_save_blocked_while_the_named_topic_never_loaded() {
        let mut s = SoulMemoryState {
            selected_topic: Some("people".to_owned()),
            ..SoulMemoryState::default()
        };
        assert!(
            s.topic_save_blocked("people"),
            "failed load must not overwrite"
        );
        assert!(
            !s.topic_save_blocked("new-topic"),
            "a new name saves a new file"
        );
        s.topic_loaded_name = Some("people".to_owned());
        assert!(!s.topic_save_blocked(" people "));
        s.topic_loading = true;
        assert!(s.topic_save_blocked("new-topic"));
    }
}
