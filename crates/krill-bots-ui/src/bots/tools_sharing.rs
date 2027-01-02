// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! Tab 4 — Tools & Sharing (13 curated MCP apps with BrowserOAuth/Bearer flow,
//! HTTP & stdio custom MCP endpoints, `BotToolRelay` per-tool health/counts, sanitized .zip
//! export/import with v2 overrides) + dedicated Import screen with path picker & checkboxes.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use gpui::{App, Context, Entity, FontWeight, SharedString, Window, div, prelude::*, px};
use gpui_component::input::{Input, InputState};
use gpui_component::{Disableable as _, Sizable as _};
use krill_proto::bots::{
    BOT_MCP_APPS, BotConfig, BotId, BotMcpAuthKind, BotMcpOAuthState, BotMcpToolConfig,
    BotPackageExportOptions, BotRpcRequest, BotRpcResponse, BotSlug, BotToolRelayStatus,
    BotToolServerStatus, ExternalBotCandidate, ExternalBotSourceApp, FieldPatch, MAX_RPC_ZIP_BYTES,
    UpdateBotParams, bot_slug_from_name, validate_bot_slug,
};

use crate::i18n::catalog::bots as text;
use crate::ui;

use super::rpc::{call_checked, mcp_secret_ref};
use super::{DetailTab, View, clear_input_on_window, opt_input_composing};

/// The Tools and sharing tab's cards.
pub(super) struct ToolsCards {
    pub(super) relay: gpui::AnyElement,
    pub(super) curated: gpui::AnyElement,
    pub(super) custom: gpui::AnyElement,
    pub(super) sharing: gpui::AnyElement,
}

#[derive(Default)]
pub(super) struct ToolsState {
    pub(super) relay_status: Option<BotToolRelayStatus>,
    pub(super) app_secret_inputs: BTreeMap<String, Entity<InputState>>,
    pub(super) mcp_oauth_states: BTreeMap<(BotId, String), BotMcpOAuthState>,
    pub(super) custom_name: Option<Entity<InputState>>,
    pub(super) custom_url: Option<Entity<InputState>>,
    pub(super) custom_cmd: Option<Entity<InputState>>,
    pub(super) custom_header: Option<Entity<InputState>>,
    pub(super) custom_secret: Option<Entity<InputState>>,
    pub(super) custom_is_stdio: bool,
    pub(super) export_include_memory: bool,
    pub(super) busy: bool,
}

impl ToolsState {
    pub(super) fn input_is_composing(&self, window: &mut Window, app: &mut App) -> bool {
        opt_input_composing(self.custom_name.as_ref(), window, app)
            || opt_input_composing(self.custom_url.as_ref(), window, app)
            || opt_input_composing(self.custom_cmd.as_ref(), window, app)
            || opt_input_composing(self.custom_header.as_ref(), window, app)
            || opt_input_composing(self.custom_secret.as_ref(), window, app)
            || self
                .app_secret_inputs
                .values()
                .any(|i| crate::jump::entity_input_is_composing(i, window, app))
    }

    pub(super) fn refresh_placeholders(&self, window: &mut Window, cx: &mut Context<View>) {
        if let Some(i) = &self.custom_name {
            i.update(cx, |s, cx| {
                s.set_placeholder(text::CUSTOM_MCP_NAME_PLACEHOLDER.get(), window, cx);
            });
        }
        if let Some(i) = &self.custom_url {
            i.update(cx, |s, cx| {
                s.set_placeholder(text::CUSTOM_MCP_URL_PLACEHOLDER.get(), window, cx);
            });
        }
        if let Some(i) = &self.custom_cmd {
            i.update(cx, |s, cx| {
                s.set_placeholder(text::CUSTOM_MCP_CMD_PLACEHOLDER.get(), window, cx);
            });
        }
        if let Some(i) = &self.custom_header {
            i.update(cx, |s, cx| {
                s.set_placeholder(text::CUSTOM_MCP_HEADER_PLACEHOLDER.get(), window, cx);
            });
        }
        if let Some(i) = &self.custom_secret {
            i.update(cx, |s, cx| {
                s.set_placeholder(text::MCP_SECRET_PLACEHOLDER.get(), window, cx);
            });
        }
        for i in self.app_secret_inputs.values() {
            i.update(cx, |s, cx| {
                s.set_placeholder(text::MCP_SECRET_PLACEHOLDER.get(), window, cx);
            });
        }
    }
}

#[derive(Default)]
pub(super) struct ImportState {
    pub(super) source_filter: Option<ExternalBotSourceApp>,
    pub(super) candidates: Vec<ExternalBotCandidate>,
    pub(super) selected_paths: BTreeSet<String>,
    pub(super) custom_path_input: Option<Entity<InputState>>,
    pub(super) name_override_input: Option<Entity<InputState>>,
    pub(super) slug_override_input: Option<Entity<InputState>>,
    pub(super) agent_override_input: Option<Entity<InputState>>,
    pub(super) scanning: bool,
}

impl ImportState {
    pub(super) fn input_is_composing(&self, window: &mut Window, app: &mut App) -> bool {
        opt_input_composing(self.custom_path_input.as_ref(), window, app)
            || opt_input_composing(self.name_override_input.as_ref(), window, app)
            || opt_input_composing(self.slug_override_input.as_ref(), window, app)
            || opt_input_composing(self.agent_override_input.as_ref(), window, app)
    }

    pub(super) fn refresh_placeholders(&self, window: &mut Window, cx: &mut Context<View>) {
        let updates = [
            (&self.custom_path_input, text::IMPORT_PATH_PLACEHOLDER.get()),
            (
                &self.name_override_input,
                text::IMPORT_NAME_OVERRIDE_PLACEHOLDER.get(),
            ),
            (
                &self.slug_override_input,
                text::IMPORT_SLUG_OVERRIDE_PLACEHOLDER.get(),
            ),
            (
                &self.agent_override_input,
                text::IMPORT_AGENT_OVERRIDE_PLACEHOLDER.get(),
            ),
        ];
        for (slot, ph) in updates {
            if let Some(i) = slot {
                i.update(cx, |s, cx| s.set_placeholder(ph, window, cx));
            }
        }
    }
}

fn auth_kind_label(kind: BotMcpAuthKind) -> &'static str {
    match kind {
        BotMcpAuthKind::BrowserOAuth => text::MCP_AUTH_OAUTH.get(),
        BotMcpAuthKind::BearerHeader => text::MCP_AUTH_BEARER.get(),
        BotMcpAuthKind::None => text::MCP_AUTH_NONE.get(),
    }
}

fn localized_mcp_app_desc(id: &str, fallback: &'static str) -> &'static str {
    if crate::i18n::language() == crate::i18n::Language::Ko {
        crate::i18n::bot_mcp_app_desc_ko(id).unwrap_or(fallback)
    } else {
        fallback
    }
}

fn localized_oauth_status(status: &str) -> &str {
    match status {
        "connected" | "authorized" => text::OAUTH_STATUS_CONNECTED.get(),
        "pending" | "authorizing" | "started" => text::OAUTH_STATUS_PENDING.get(),
        "expired" => text::OAUTH_STATUS_EXPIRED.get(),
        "failed" | "error" => text::OAUTH_STATUS_ERROR.get(),
        "cancelled" | "canceled" | "not_connected" | "disconnected" | "" => {
            text::OAUTH_STATUS_DISCONNECTED.get()
        }
        other => other,
    }
}

/// Sanitizes a bot or tool ID segment using the same character rules as daemon `make_cred_id`.
fn sanitize_cred_segment(raw: &str) -> String {
    raw.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

fn is_12_lowercase_hex(s: &str) -> bool {
    s.len() == 12 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Matches a daemon [`BotToolServerStatus`] against `(bot_id, tool_id)` (`BOTS-10`).
///
/// Prefers the typed `bot_id` / `tool_id` fields populated by the daemon, and falls back to
/// matching legacy `"{sanitized_bot}-{sanitized_tool}-{12hex}"` route IDs or bare `tool_id`
/// test fixtures when talking to older daemons.
pub(super) fn matches_tool_status(
    status: &BotToolServerStatus,
    bot_id: &BotId,
    tool_id: &str,
) -> bool {
    if status.bot_id.is_some() || status.tool_id.is_some() {
        return status.bot_id.as_ref() == Some(bot_id)
            && status.tool_id.as_deref() == Some(tool_id);
    }
    if status.id == tool_id {
        return true;
    }
    let prefix = format!(
        "{}-{}-",
        sanitize_cred_segment(bot_id.as_str()),
        sanitize_cred_segment(tool_id)
    );
    status
        .id
        .strip_prefix(&prefix)
        .is_some_and(is_12_lowercase_hex)
}

/// Returns whether a relay [`BotToolServerStatus`] belongs to `bot` (`BOTS-10`).
pub(super) fn tool_status_belongs_to_bot(status: &BotToolServerStatus, bot: &BotConfig) -> bool {
    if let Some(owner) = status.bot_id.as_ref() {
        return owner == &bot.id;
    }
    bot.mcp_tools
        .iter()
        .any(|t| matches_tool_status(status, &bot.id, &t.id))
        || (bot.connectors.composio.enabled && matches_tool_status(status, &bot.id, "composio"))
}

/// Generates a unique custom MCP tool ID that never collides with existing tools on the bot
/// or any curated [`BOT_MCP_APPS`] catalog entry.
fn unique_custom_mcp_tool_id(name: &str, existing: &[BotMcpToolConfig]) -> String {
    let base = bot_slug_from_name(name).as_str().to_owned();
    let is_taken = |candidate: &str| {
        BOT_MCP_APPS.iter().any(|app| app.id == candidate)
            || existing.iter().any(|tool| tool.id == candidate)
    };
    if !is_taken(&base) {
        return base;
    }
    let mut suffix = 2u32;
    loop {
        let candidate = format!("{base}-{suffix}");
        if !is_taken(&candidate) {
            return candidate;
        }
        suffix = suffix.saturating_add(1);
    }
}

fn read_bot_zip_bounded(path: &std::path::Path) -> Result<Vec<u8>, String> {
    use std::io::Read as _;

    let max_u64 = u64::try_from(MAX_RPC_ZIP_BYTES).unwrap_or(u64::MAX);
    let too_large =
        || text::IMPORT_ZIP_TOO_LARGE.format(&[("max", &(MAX_RPC_ZIP_BYTES / 1024).to_string())]);
    let len = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if len > max_u64 {
        return Err(too_large());
    }
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.take(max_u64.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > MAX_RPC_ZIP_BYTES {
        return Err(too_large());
    }
    Ok(bytes)
}

impl View {
    fn ensure_tools_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !cx.has_global::<gpui_component::Theme>() {
            return;
        }
        if self.tools.custom_name.is_none() {
            self.tools.custom_name = Some(cx.new(|cx| {
                InputState::new(window, cx).placeholder(text::CUSTOM_MCP_NAME_PLACEHOLDER.get())
            }));
        }
        if self.tools.custom_url.is_none() {
            self.tools.custom_url = Some(cx.new(|cx| {
                InputState::new(window, cx).placeholder(text::CUSTOM_MCP_URL_PLACEHOLDER.get())
            }));
        }
        if self.tools.custom_cmd.is_none() {
            self.tools.custom_cmd = Some(cx.new(|cx| {
                InputState::new(window, cx).placeholder(text::CUSTOM_MCP_CMD_PLACEHOLDER.get())
            }));
        }
        if self.tools.custom_header.is_none() {
            self.tools.custom_header = Some(cx.new(|cx| {
                InputState::new(window, cx).placeholder(text::CUSTOM_MCP_HEADER_PLACEHOLDER.get())
            }));
        }
        if self.tools.custom_secret.is_none() {
            self.tools.custom_secret = Some(cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(text::MCP_SECRET_PLACEHOLDER.get())
                    .masked(true)
            }));
        }
    }

    fn ensure_mcp_secret_input(
        &mut self,
        app_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<InputState>> {
        if !cx.has_global::<gpui_component::Theme>() {
            return None;
        }
        if let Some(existing) = self.tools.app_secret_inputs.get(app_id) {
            return Some(existing.clone());
        }
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(text::MCP_SECRET_PLACEHOLDER.get())
                .masked(true)
        });
        self.tools
            .app_secret_inputs
            .insert(app_id.to_owned(), input.clone());
        Some(input)
    }

    pub(super) fn clear_tool_inputs_on_bot_switch(&mut self, cx: &mut Context<Self>) {
        let handle = self.window_handle;
        for slot in [
            &mut self.tools.custom_name,
            &mut self.tools.custom_url,
            &mut self.tools.custom_cmd,
            &mut self.tools.custom_header,
            &mut self.tools.custom_secret,
        ] {
            clear_input_on_window(slot, handle, cx);
        }
        let mut stale_keys = Vec::new();
        for (key, input) in &self.tools.app_secret_inputs {
            let mut slot = Some(input.clone());
            clear_input_on_window(&mut slot, handle, cx);
            if slot.is_none() {
                stale_keys.push(key.clone());
            }
        }
        for key in stale_keys {
            self.tools.app_secret_inputs.remove(&key);
        }
    }

    pub(super) fn resume_pending_mcp_oauth_polls(&mut self, cx: &mut Context<Self>) {
        let Some(selected) = self.selected_bot_id.clone() else {
            return;
        };
        let pending: Vec<String> = self
            .tools
            .mcp_oauth_states
            .iter()
            .filter(|((bid, tid), st)| {
                bid == &selected
                    && oauth_status_pending(&st.status)
                    && !self
                        .oauth_poll_tasks
                        .contains_key(&(bid.clone(), tid.clone()))
            })
            .map(|((_, tid), _)| tid.clone())
            .collect();
        for tool_id in pending {
            self.poll_mcp_oauth(selected.clone(), tool_id, cx);
        }
    }

    pub fn refresh_tool_relay_status(&mut self, cx: &mut Context<Self>) {
        self.resume_pending_mcp_oauth_polls(cx);
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        self.tools_status_task = Some(cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { call_checked(&rpc, &BotRpcRequest::ToolRelayStatus) })
                .await;
            this.update(cx, |this, cx| {
                if this.host_gen != origin_host_gen || this.host != req_host {
                    return;
                }
                match res {
                    Ok(BotRpcResponse::ToolRelayStatus(st)) => {
                        this.tools.relay_status = Some(st);
                    }
                    Ok(BotRpcResponse::Ok) => {}
                    Ok(_) => {
                        this.error =
                            Some(SharedString::from(super::rpc::unexpected_response_error()));
                    }
                    Err(err) => {
                        this.error = Some(SharedString::from(err));
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    pub fn save_mcp_tools(
        &mut self,
        bot_id: BotId,
        tools: Vec<BotMcpToolConfig>,
        secret_to_store: Option<(String, String)>,
        clear_inputs: Vec<Option<Entity<InputState>>>,
        cx: &mut Context<Self>,
    ) {
        self.save_mcp_tools_inner(bot_id, tools, secret_to_store, None, clear_inputs, cx);
    }

    pub fn remove_custom_mcp_tool(&mut self, bot_id: BotId, tool_id: &str, cx: &mut Context<Self>) {
        if self.tools.busy {
            return;
        }
        let Some(bot) = self.bots.iter().find(|b| b.id == bot_id) else {
            return;
        };
        let mut next = bot.mcp_tools.clone();
        let orphan_secret = next
            .iter()
            .find(|t| t.id == tool_id)
            .and_then(|t| t.secret_ref.clone());
        next.retain(|t| t.id != tool_id);
        self.save_mcp_tools_inner(bot_id, next, None, orphan_secret, Vec::new(), cx);
    }

    /// Turns one configured tool on or off from Settings › Tools (DESK-14).
    pub(super) fn set_mcp_tool_enabled(
        &mut self,
        bot_id: BotId,
        tool_id: &str,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if self.tools.busy {
            return;
        }
        let Some(mut tools) = self
            .bots
            .iter()
            .find(|b| b.id == bot_id)
            .map(|b| b.mcp_tools.clone())
        else {
            return;
        };
        let Some(slot) = tools.iter_mut().find(|t| t.id == tool_id) else {
            return;
        };
        if slot.enabled == enabled {
            return;
        }
        slot.enabled = enabled;
        if !enabled {
            self.oauth_poll_tasks
                .remove(&(bot_id.clone(), tool_id.to_owned()));
        }
        self.save_mcp_tools(bot_id, tools, None, Vec::new(), cx);
    }

    fn save_mcp_tools_inner(
        &mut self,
        bot_id: BotId,
        tools: Vec<BotMcpToolConfig>,
        secret_to_store: Option<(String, String)>,
        secret_to_delete_after: Option<String>,
        clear_inputs: Vec<Option<Entity<InputState>>>,
        cx: &mut Context<Self>,
    ) {
        if self.tools.busy {
            return;
        }
        // Only roll back DeleteSecret if the secret_ref did NOT already exist on the bot, so failed
        // rotation never wipes a working credential (`BOTS-12`).
        let secret_existed = secret_to_store.as_ref().is_some_and(|(sref, _)| {
            self.bots.iter().find(|b| b.id == bot_id).is_some_and(|b| {
                b.mcp_tools
                    .iter()
                    .any(|t| t.secret_ref.as_deref() == Some(sref.as_str()))
            })
        });
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        let bid_bg = bot_id.clone();
        self.tools.busy = true;
        self.error = None;
        self.notice = None;
        self.tools_task = Some(cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    if let Some((secret_ref, value)) = secret_to_store {
                        call_checked(
                            &rpc,
                            &BotRpcRequest::SetSecret {
                                secret_ref: secret_ref.clone(),
                                value,
                            },
                        )?;
                        let update = call_checked(
                            &rpc,
                            &BotRpcRequest::UpdateBot(Box::new(UpdateBotParams {
                                bot_id: bid_bg,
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
                                schedules: None,
                                look_around: None,
                                memory_tidy: None,
                                mcp_tools: Some(tools),
                                can_orchestrate_bots: None,
                            })),
                        );
                        if let Err(err) = update {
                            if !secret_existed {
                                drop(rpc(&BotRpcRequest::DeleteSecret { secret_ref }));
                                return Err(text::ROLLBACK_NOTICE.format(&[("err", &err)]));
                            }
                            return Err(err);
                        }
                        update
                    } else {
                        let resp = call_checked(
                            &rpc,
                            &BotRpcRequest::UpdateBot(Box::new(UpdateBotParams {
                                bot_id: bid_bg,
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
                                schedules: None,
                                look_around: None,
                                memory_tidy: None,
                                mcp_tools: Some(tools),
                                can_orchestrate_bots: None,
                            })),
                        )?;
                        if let Some(secret_ref) = secret_to_delete_after {
                            drop(rpc(&BotRpcRequest::DeleteSecret { secret_ref }));
                        }
                        Ok(resp)
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                if this.host_gen != origin_host_gen || this.host != req_host {
                    return;
                }
                let same_bot = this.selected_bot_id.as_ref() == Some(&bot_id);
                if same_bot {
                    this.tools.busy = false;
                }
                match res {
                    Ok(BotRpcResponse::Bot(updated)) => {
                        this.upsert_bot_config(*updated);
                        if same_bot {
                            for slot in clear_inputs.into_iter().flatten() {
                                let mut s = Some(slot);
                                clear_input_on_window(&mut s, this.window_handle, cx);
                            }
                            this.notice = Some(SharedString::from(text::SAVED.get()));
                        }
                        this.refresh_tool_relay_status(cx);
                    }
                    Ok(BotRpcResponse::Ok) => {
                        if same_bot {
                            for slot in clear_inputs.into_iter().flatten() {
                                let mut s = Some(slot);
                                clear_input_on_window(&mut s, this.window_handle, cx);
                            }
                            this.notice = Some(SharedString::from(text::SAVED.get()));
                        }
                        this.refresh_tool_relay_status(cx);
                    }
                    Ok(_) => {
                        if same_bot {
                            this.error =
                                Some(SharedString::from(super::rpc::unexpected_response_error()));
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

    pub fn delete_mcp_secret(
        &mut self,
        bot_id: BotId,
        tool_id: &str,
        mut tools: Vec<BotMcpToolConfig>,
        secret_ref: String,
        cx: &mut Context<Self>,
    ) {
        if self.tools.busy {
            return;
        }
        if let Some(slot) = tools.iter_mut().find(|t| t.id == tool_id) {
            slot.secret_ref = None;
        }
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        let bid_bg = bot_id.clone();
        self.tools.busy = true;
        self.error = None;
        self.notice = None;
        self.tools_task = Some(cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    // Clear `secret_ref` from bot config BEFORE deleting the secret so a failed
                    // `UpdateBot` never leaves a dangling reference pointing at a deleted secret
                    // (`BOTS-12`).
                    let resp = call_checked(
                        &rpc,
                        &BotRpcRequest::UpdateBot(Box::new(UpdateBotParams {
                            bot_id: bid_bg,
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
                            schedules: None,
                            look_around: None,
                            memory_tidy: None,
                            mcp_tools: Some(tools),
                            can_orchestrate_bots: None,
                        })),
                    )?;
                    drop(rpc(&BotRpcRequest::DeleteSecret { secret_ref }));
                    Ok::<_, String>(resp)
                })
                .await;
            this.update(cx, |this, cx| {
                if this.host_gen != origin_host_gen || this.host != req_host {
                    return;
                }
                let same_bot = this.selected_bot_id.as_ref() == Some(&bot_id);
                if same_bot {
                    this.tools.busy = false;
                }
                match res {
                    Ok(BotRpcResponse::Bot(updated)) => {
                        this.upsert_bot_config(*updated);
                        if same_bot {
                            this.notice = Some(SharedString::from(text::SECRET_DELETED.get()));
                        }
                        this.refresh_tool_relay_status(cx);
                    }
                    Ok(BotRpcResponse::Ok) => {
                        if same_bot {
                            this.notice = Some(SharedString::from(text::SECRET_DELETED.get()));
                        }
                        this.refresh_tool_relay_status(cx);
                    }
                    Ok(_) => {
                        if same_bot {
                            this.error =
                                Some(SharedString::from(super::rpc::unexpected_response_error()));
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

    pub fn start_mcp_oauth(&mut self, bot_id: BotId, tool_id: String, cx: &mut Context<Self>) {
        if self.tools.busy {
            return;
        }
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        self.tools.busy = true;
        self.error = None;
        let bid_bg = bot_id.clone();
        let tid_bg = tool_id.clone();
        self.tools_task = Some(cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    call_checked(
                        &rpc,
                        &BotRpcRequest::StartMcpOAuth {
                            bot_id: bid_bg,
                            tool_id: tid_bg,
                        },
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                if this.host_gen != origin_host_gen || this.host != req_host {
                    return;
                }
                let same_bot = this.selected_bot_id.as_ref() == Some(&bot_id);
                if same_bot {
                    this.tools.busy = false;
                }
                match res {
                    Ok(BotRpcResponse::McpOAuth(st)) => {
                        if let Some(raw_url) = st.auth_url.as_deref() {
                            if let Some(clean) = super::sanitize_http_url(raw_url) {
                                cx.open_url(&clean);
                            } else if same_bot {
                                this.error =
                                    Some(SharedString::from(text::ERR_INVALID_OAUTH_URL.get()));
                            }
                        }
                        let should_poll = oauth_status_pending(&st.status);
                        this.tools
                            .mcp_oauth_states
                            .insert((bot_id.clone(), tool_id.clone()), st);
                        if should_poll && same_bot {
                            this.poll_mcp_oauth(bot_id, tool_id, cx);
                        }
                    }
                    Ok(_) => {
                        if same_bot {
                            this.error =
                                Some(SharedString::from(super::rpc::unexpected_response_error()));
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

    pub fn check_mcp_oauth_status(
        &mut self,
        bot_id: BotId,
        tool_id: String,
        cx: &mut Context<Self>,
    ) {
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        let bid_bg = bot_id.clone();
        let tid_bg = tool_id.clone();
        let key = (bot_id.clone(), tool_id.clone());
        let task = cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    call_checked(
                        &rpc,
                        &BotRpcRequest::McpOAuthStatus {
                            bot_id: bid_bg,
                            tool_id: tid_bg,
                        },
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                if this.host_gen != origin_host_gen || this.host != req_host {
                    return;
                }
                let same_bot = this.selected_bot_id.as_ref() == Some(&bot_id);
                match res {
                    Ok(BotRpcResponse::McpOAuth(st)) => {
                        this.tools.mcp_oauth_states.insert((bot_id, tool_id), st);
                        this.refresh_tool_relay_status(cx);
                    }
                    Ok(_) => {
                        if same_bot {
                            this.error =
                                Some(SharedString::from(super::rpc::unexpected_response_error()));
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
        });
        self.oauth_check_tasks.insert(key, task);
    }

    pub fn cancel_mcp_oauth(&mut self, bot_id: BotId, tool_id: String, cx: &mut Context<Self>) {
        let key = (bot_id.clone(), tool_id.clone());
        self.oauth_poll_tasks.remove(&key);
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        let bid_bg = bot_id.clone();
        let tid_bg = tool_id.clone();
        let task = cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    call_checked(
                        &rpc,
                        &BotRpcRequest::CancelMcpOAuth {
                            bot_id: bid_bg,
                            tool_id: tid_bg,
                        },
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                if this.host_gen != origin_host_gen || this.host != req_host {
                    return;
                }
                let same_bot = this.selected_bot_id.as_ref() == Some(&bot_id);
                match res {
                    Ok(BotRpcResponse::McpOAuth(st)) => {
                        this.tools.mcp_oauth_states.insert((bot_id, tool_id), st);
                    }
                    Ok(_) => {
                        this.tools.mcp_oauth_states.remove(&(bot_id, tool_id));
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
        });
        self.oauth_cancel_tasks.insert(key, task);
    }

    fn poll_mcp_oauth(&mut self, bot_id: BotId, tool_id: String, cx: &mut Context<Self>) {
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        let bid_bg = bot_id.clone();
        let tid_bg = tool_id.clone();
        let key = (bot_id.clone(), tool_id.clone());
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let res = cx
                .background_executor()
                .spawn(async move {
                    call_checked(
                        &rpc,
                        &BotRpcRequest::McpOAuthStatus {
                            bot_id: bid_bg,
                            tool_id: tid_bg,
                        },
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                if this.host_gen != origin_host_gen || this.host != req_host {
                    return;
                }
                let same_bot = this.selected_bot_id.as_ref() == Some(&bot_id);
                match res {
                    Ok(BotRpcResponse::McpOAuth(st)) => {
                        let keep_polling = oauth_status_pending(&st.status);
                        if same_bot && let Some(err) = &st.error {
                            this.error = Some(SharedString::from(err.clone()));
                        }
                        this.tools
                            .mcp_oauth_states
                            .insert((bot_id.clone(), tool_id.clone()), st);
                        if keep_polling && same_bot {
                            this.poll_mcp_oauth(bot_id, tool_id, cx);
                        } else if !keep_polling {
                            this.oauth_poll_tasks.remove(&(bot_id, tool_id));
                            this.refresh_tool_relay_status(cx);
                        } else {
                            this.oauth_poll_tasks.remove(&(bot_id, tool_id));
                        }
                    }
                    Ok(_) => {
                        // A dead entry would make `resume_pending_mcp_oauth_polls` skip this
                        // tool forever; let the next visit or Check status poll again (DESK-14).
                        this.oauth_poll_tasks.remove(&(bot_id, tool_id));
                        if same_bot {
                            this.error =
                                Some(SharedString::from(super::rpc::unexpected_response_error()));
                        }
                    }
                    Err(err) => {
                        this.oauth_poll_tasks.remove(&(bot_id, tool_id));
                        if same_bot {
                            this.error = Some(SharedString::from(err));
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        });
        self.oauth_poll_tasks.insert(key, task);
    }

    pub fn export_bot_zip(&mut self, bot_id: BotId, cx: &mut Context<Self>) {
        let include_memory = self.tools.export_include_memory;
        self.export_bot_zip_with_options(bot_id, include_memory, cx);
    }

    pub(super) fn export_bot_zip_with_options(
        &mut self,
        bot_id: BotId,
        include_memory: bool,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let default_name = self
            .bots
            .iter()
            .find(|b| b.id == bot_id)
            .map_or_else(|| "bot.zip".to_owned(), |b| format!("{}.zip", b.slug));
        let start_dir = self
            .default_cwd
            .clone()
            .or_else(|| {
                std::env::var_os("HOME")
                    .or_else(|| std::env::var_os("USERPROFILE"))
                    .map(std::path::PathBuf::from)
            })
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let save_dialog = cx.prompt_for_new_path(&start_dir, Some(&default_name));
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        self.busy = true;
        self.error = None;
        self.notice = None;
        self.export_task = Some(cx.spawn(async move |this, cx| {
            let chosen = save_dialog.await;
            let Ok(Ok(Some(dest_path))) = chosen else {
                this.update(cx, |this, cx| {
                    if this.host_gen != origin_host_gen || this.host != req_host {
                        return;
                    }
                    this.busy = false;
                    cx.notify();
                })
                .ok();
                return;
            };
            let res = cx
                .background_executor()
                .spawn(async move {
                    let resp = call_checked(
                        &rpc,
                        &BotRpcRequest::ExportBotZip {
                            bot_id,
                            options: BotPackageExportOptions {
                                include_memory,
                                include_avatar: true,
                            },
                        },
                    )?;
                    match resp {
                        BotRpcResponse::ExportedZip { zip_bytes, .. } => {
                            std::fs::write(&dest_path, &zip_bytes).map_err(|e| e.to_string())?;
                            Ok(dest_path.display().to_string())
                        }
                        _ => Err(super::rpc::unexpected_response_error()),
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                if this.host_gen != origin_host_gen || this.host != req_host {
                    return;
                }
                this.busy = false;
                match res {
                    Ok(path) => {
                        this.notice = Some(SharedString::from(
                            text::EXPORT_SUCCESS.format(&[("path", &path)]),
                        ));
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

    pub fn import_bot_zip_from_dialog(&mut self, cx: &mut Context<Self>) {
        self.import_bot_zip_from_dialog_with_overrides(true, cx);
    }

    pub(super) fn import_bot_zip_from_dialog_with_overrides(
        &mut self,
        use_overrides: bool,
        cx: &mut Context<Self>,
    ) {
        if self.import_state.scanning {
            return;
        }
        let (name_override, slug_override, agent_override) = if use_overrides {
            let name_override = self
                .import_state
                .name_override_input
                .as_ref()
                .map(|i| i.read(cx).value().trim().to_owned())
                .filter(|s| !s.is_empty());
            let raw_slug = self
                .import_state
                .slug_override_input
                .as_ref()
                .map(|i| i.read(cx).value().trim().to_owned())
                .filter(|s| !s.is_empty());
            let slug_override = if let Some(raw) = raw_slug {
                if validate_bot_slug(&raw).is_err() {
                    self.error = Some(SharedString::from(text::ERR_INVALID_SLUG.get()));
                    cx.notify();
                    return;
                }
                Some(BotSlug::from_name(&raw))
            } else {
                None
            };
            let agent_override = self
                .import_state
                .agent_override_input
                .as_ref()
                .map(|i| i.read(cx).value().trim().to_owned())
                .filter(|s| !s.is_empty());
            (name_override, slug_override, agent_override)
        } else {
            (None, None, None)
        };

        let open_dialog = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(text::IMPORT_ZIP_BTN.get().into()),
        });
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        self.import_state.scanning = true;
        self.error = None;
        self.notice = None;
        self.import_task = Some(cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = open_dialog.await else {
                this.update(cx, |this, cx| {
                    if this.host_gen != origin_host_gen || this.host != req_host {
                        return;
                    }
                    this.import_state.scanning = false;
                    cx.notify();
                })
                .ok();
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                this.update(cx, |this, cx| {
                    if this.host_gen != origin_host_gen || this.host != req_host {
                        return;
                    }
                    this.import_state.scanning = false;
                    cx.notify();
                })
                .ok();
                return;
            };
            let res = cx
                .background_executor()
                .spawn(async move {
                    let bytes = read_bot_zip_bounded(&path)?;
                    call_checked(
                        &rpc,
                        &BotRpcRequest::ImportBotZipV2 {
                            zip_bytes: bytes,
                            name_override,
                            slug_override,
                            agent_override,
                        },
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                if this.host_gen != origin_host_gen || this.host != req_host {
                    return;
                }
                this.import_state.scanning = false;
                match res {
                    Ok(BotRpcResponse::Bot(imported)) => {
                        let id = imported.id.clone();
                        if use_overrides {
                            let handle = this.window_handle;
                            clear_input_on_window(
                                &mut this.import_state.name_override_input,
                                handle,
                                cx,
                            );
                            clear_input_on_window(
                                &mut this.import_state.slug_override_input,
                                handle,
                                cx,
                            );
                            clear_input_on_window(
                                &mut this.import_state.agent_override_input,
                                handle,
                                cx,
                            );
                        }
                        let imported_box = imported.clone();
                        this.upsert_bot_config(*imported);
                        this.emit_badge(cx);
                        if this.mode == super::Mode::Panel {
                            cx.emit(super::OpenBotHome {
                                bot_id: id,
                                kickoff: None,
                                host: req_host.clone(),
                                warning: None,
                                bot: Some(imported_box),
                                as_draft: false,
                            });
                        } else {
                            this.detail_tab = DetailTab::Items;
                            this.confirm_select_bot(id, cx);
                            this.notice = Some(SharedString::from(
                                text::IMPORT_SUCCESS.format(&[("n", "1")]),
                            ));
                        }
                    }
                    Ok(_) => {
                        this.error =
                            Some(SharedString::from(super::rpc::unexpected_response_error()));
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

    pub fn run_external_import(&mut self, dry_run: bool, cx: &mut Context<Self>) {
        if self.import_state.scanning {
            return;
        }
        let source = self.import_state.source_filter;
        let custom_path = self
            .import_state
            .custom_path_input
            .as_ref()
            .map(|i| i.read(cx).value().trim().to_owned())
            .filter(|s| !s.is_empty());
        let selected_subset: Vec<ExternalBotCandidate> = if dry_run {
            Vec::new()
        } else {
            self.import_state
                .candidates
                .iter()
                .filter(|c| self.import_state.selected_paths.contains(&c.path))
                .cloned()
                .collect()
        };
        let import_all_at_once = dry_run
            || self.import_state.candidates.is_empty()
            || selected_subset.len() == self.import_state.candidates.len();

        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        self.import_state.scanning = true;
        self.error = None;
        self.notice = None;
        self.import_task = Some(cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    if import_all_at_once {
                        call_checked(
                            &rpc,
                            &BotRpcRequest::ImportExternalBots {
                                source,
                                path: custom_path,
                                dry_run,
                            },
                        )
                        .map(|resp| (resp, Vec::<String>::new()))
                    } else {
                        let mut all_imported = Vec::new();
                        let mut partial_errors = Vec::new();
                        for cand in selected_subset {
                            match call_checked(
                                &rpc,
                                &BotRpcRequest::ImportExternalBots {
                                    source: Some(cand.app),
                                    path: Some(cand.path),
                                    dry_run: false,
                                },
                            ) {
                                Ok(BotRpcResponse::ImportedExternalBots { imported, .. }) => {
                                    all_imported.extend(imported);
                                }
                                Ok(_) => {
                                    partial_errors.push(super::rpc::unexpected_response_error());
                                }
                                Err(err) => {
                                    partial_errors.push(err);
                                }
                            }
                        }
                        if all_imported.is_empty() && !partial_errors.is_empty() {
                            Err(super::join_errors(&partial_errors))
                        } else {
                            Ok((
                                BotRpcResponse::ImportedExternalBots {
                                    candidates: Vec::new(),
                                    imported: all_imported,
                                },
                                partial_errors,
                            ))
                        }
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                if this.host_gen != origin_host_gen || this.host != req_host {
                    return;
                }
                this.import_state.scanning = false;
                match res {
                    Ok((
                        BotRpcResponse::ImportedExternalBots {
                            candidates,
                            imported,
                        },
                        partial_errors,
                    )) => {
                        if dry_run {
                            this.import_state.selected_paths =
                                candidates.iter().map(|c| c.path.clone()).collect();
                            this.import_state.candidates = candidates;
                            let msg = text::IMPORT_SCAN_FOUND
                                .format(&[("n", &this.import_state.candidates.len().to_string())]);
                            this.notice = Some(SharedString::from(msg));
                        } else {
                            let count = imported.len();
                            let first_bot = imported.first().cloned();
                            let first_id = first_bot.as_ref().map(|b| b.id.clone());
                            for b in imported {
                                this.upsert_bot_config(b);
                            }
                            this.emit_badge(cx);
                            let msg = text::IMPORT_SUCCESS.format(&[("n", &count.to_string())]);
                            if let Some(id) = first_id {
                                if this.mode == super::Mode::Panel {
                                    cx.emit(super::OpenBotHome {
                                        bot_id: id,
                                        kickoff: None,
                                        host: req_host.clone(),
                                        warning: (!partial_errors.is_empty())
                                            .then(|| super::join_errors(&partial_errors)),
                                        bot: first_bot.map(Box::new),
                                        as_draft: false,
                                    });
                                } else {
                                    this.confirm_select_bot(id, cx);
                                    this.notice = Some(SharedString::from(msg));
                                    if !partial_errors.is_empty() {
                                        this.error = Some(SharedString::from(super::join_errors(
                                            &partial_errors,
                                        )));
                                    }
                                }
                            } else {
                                this.notice = Some(SharedString::from(msg));
                                if !partial_errors.is_empty() {
                                    this.error = Some(SharedString::from(super::join_errors(
                                        &partial_errors,
                                    )));
                                }
                            }
                        }
                    }
                    Ok(_) => {
                        this.error =
                            Some(SharedString::from(super::rpc::unexpected_response_error()));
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

    pub(super) fn render_tools_sharing_tab(
        &mut self,
        bot: &BotConfig,
        p: &ui::Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let cards = self.tools_cards(bot, p, window, cx);
        div()
            .id("bots-tab-tools-body")
            .debug_selector(|| "bots-tab-tools-body".into())
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_5()
            .py_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(cards.relay)
            .child(cards.curated)
            .child(cards.custom)
            .child(cards.sharing)
    }

    /// The tab's cards, also shown one page each in the panel's Settings › Tools and Sharing.
    pub(super) fn tools_cards(
        &mut self,
        bot: &BotConfig,
        p: &ui::Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ToolsCards {
        self.ensure_tools_inputs(window, cx);
        let bot_id = bot.id.clone();
        let busy = self.tools.busy;
        let relay = self.tools.relay_status.clone().unwrap_or_default();

        let bot_tool_count = relay
            .connected_tools
            .iter()
            .filter(|s| tool_status_belongs_to_bot(s, bot))
            .count();

        let relay_card = ui::card(p)
            .id("bots-tool-relay-card")
            .debug_selector(|| "bots-tool-relay-card".into())
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(ui::label(
                        p,
                        text::TOOL_RELAY_HEADING.get(),
                        Some(text::TOOL_RELAY_DESC.get()),
                    ))
                    .child(
                        ui::controls()
                            .child(ui::badge(
                                p,
                                if relay.running {
                                    ui::BadgeTone::Success
                                } else {
                                    ui::BadgeTone::Muted
                                },
                                if relay.running {
                                    text::TOOL_RELAY_RUNNING.get()
                                } else {
                                    text::TOOL_RELAY_STOPPED.get()
                                },
                            ))
                            .child(
                                ui::secondary(
                                    "bots-relay-refresh",
                                    text::TOOL_RELAY_REFRESH_BTN.get(),
                                )
                                .debug_selector(|| "bots-relay-refresh".into())
                                .disabled(busy)
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.refresh_tool_relay_status(cx);
                                    },
                                )),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .text_size(ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .child(
                        text::TOOL_RELAY_TOOLS_COUNT.format(&[("n", &bot_tool_count.to_string())]),
                    )
                    .when_some(relay.endpoint_url.clone(), |d, url| {
                        d.child(
                            ui::badge(p, ui::BadgeTone::Neutral, url)
                                .flex_shrink(1.)
                                .min_w_0()
                                .max_w_full()
                                .truncate(),
                        )
                    }),
            )
            .when_some(relay.last_error.clone(), |d, err| {
                d.child(ui::error_banner(p, crate::i18n::cached_notice(&err)))
            });

        // 2. 13 Curated MCP Apps
        let enabled_curated = BOT_MCP_APPS
            .iter()
            .filter(|app| bot.mcp_tools.iter().any(|t| t.id == app.id && t.enabled))
            .count();
        let curated_heading = text::CURATED_MCP_HEADING.format(&[
            ("enabled", &enabled_curated.to_string()),
            ("total", &BOT_MCP_APPS.len().to_string()),
        ]);
        let mut curated_list = div()
            .id("bots-curated-mcp-list")
            .debug_selector(|| "bots-curated-mcp-list".into())
            .flex()
            .flex_col()
            .gap_2()
            .child(ui::label(
                p,
                curated_heading,
                Some(text::CURATED_MCP_DESC.get()),
            ));

        for app in BOT_MCP_APPS {
            let configured = bot.mcp_tools.iter().find(|t| t.id == app.id);
            let is_enabled = configured.is_some_and(|t| t.enabled);
            let has_secret = configured.is_some_and(|t| t.secret_ref.is_some());
            let srv_status = relay
                .connected_tools
                .iter()
                .find(|s| matches_tool_status(s, &bot_id, app.id))
                .cloned();
            let oauth_state = self
                .tools
                .mcp_oauth_states
                .get(&(bot_id.clone(), app.id.to_owned()))
                .cloned();
            let secret_input = (app.auth_kind == BotMcpAuthKind::BearerHeader)
                .then(|| self.ensure_mcp_secret_input(app.id, window, cx))
                .flatten();

            let entity = cx.entity();
            let app_id = app.id;
            let app_name = app.name;
            let app_url = app.endpoint_url;
            let app_auth = app.auth_kind;
            let app_header = app.header_name;
            let docs_url = app.docs_url;
            let bot_toggle = bot_id.clone();
            let bot_secret = bot_id.clone();
            let bot_clear_sec = bot_id.clone();
            let bot_oauth_start = bot_id.clone();
            let bot_oauth_check = bot_id.clone();
            let bot_oauth_cancel = bot_id.clone();
            let current_tools = bot.mcp_tools.clone();
            let tools_secret = bot.mcp_tools.clone();
            let tools_clear = bot.mcp_tools.clone();
            let secret_in_clone = secret_input.clone();
            let clear_secret_ref = configured.and_then(|t| t.secret_ref.clone());

            curated_list = curated_list.child(
                div()
                    .id(SharedString::from(format!("bots-mcp-app-{app_id}")))
                    .debug_selector(move || format!("bots-mcp-app-{app_id}"))
                    .w_full()
                    .min_w_0()
                    .p_2()
                    .rounded(ui::RADIUS_SM)
                    .bg(p.muted.opacity(0.35))
                    .border_1()
                    .border_color(p.border)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(ui::label(
                                p,
                                app.name,
                                Some(localized_mcp_app_desc(app.id, app.description)),
                            ))
                            .child(
                                ui::controls()
                                    .child(ui::badge(
                                        p,
                                        ui::BadgeTone::Muted,
                                        auth_kind_label(app.auth_kind),
                                    ))
                                    .when_some(srv_status.as_ref(), |d, st| {
                                        d.child(ui::badge(
                                            p,
                                            if st.connected {
                                                ui::BadgeTone::Success
                                            } else {
                                                ui::BadgeTone::Warning
                                            },
                                            text::MCP_TOOL_CONNECTED
                                                .format(&[("n", &st.tool_count.to_string())]),
                                        ))
                                    })
                                    .when(has_secret, |d| {
                                        d.child(ui::badge(
                                            p,
                                            ui::BadgeTone::Success,
                                            text::SECRET_CONFIGURED.get(),
                                        ))
                                    })
                                    .child(
                                        ui::ghost(
                                            SharedString::from(format!("bots-mcp-docs-{app_id}")),
                                            text::MCP_DOCS_BTN.get(),
                                        )
                                        .on_click(
                                            move |_, _, cx| {
                                                if let Some(clean) =
                                                    super::sanitize_http_url(docs_url)
                                                {
                                                    cx.open_url(&clean);
                                                }
                                            },
                                        ),
                                    )
                                    .child(
                                        ui::switch(
                                            p,
                                            format!("bots-mcp-toggle-{app_id}"),
                                            is_enabled,
                                            busy,
                                            move |next, _, cx| {
                                                let bid = bot_toggle.clone();
                                                let fallback_tools = current_tools.clone();
                                                entity.update(cx, |this, cx| {
                                                    let mut tools = this
                                                        .bots
                                                        .iter()
                                                        .find(|b| b.id == bid)
                                                        .map_or_else(
                                                            || fallback_tools.clone(),
                                                            |b| b.mcp_tools.clone(),
                                                        );
                                                    if let Some(slot) =
                                                        tools.iter_mut().find(|t| t.id == app_id)
                                                    {
                                                        slot.enabled = next;
                                                    } else if next {
                                                        tools.push(BotMcpToolConfig {
                                                            id: app_id.to_owned(),
                                                            name: app_name.to_owned(),
                                                            endpoint_url: Some(app_url.to_owned()),
                                                            command: Vec::new(),
                                                            auth_kind: app_auth,
                                                            header_names: app_header
                                                                .into_iter()
                                                                .map(ToOwned::to_owned)
                                                                .collect(),
                                                            secret_ref: None,
                                                            enabled: true,
                                                        });
                                                    }
                                                    if !next
                                                        && app_auth == BotMcpAuthKind::BrowserOAuth
                                                    {
                                                        this.oauth_poll_tasks.remove(&(
                                                            bid.clone(),
                                                            app_id.to_owned(),
                                                        ));
                                                    }
                                                    this.save_mcp_tools(
                                                        bid,
                                                        tools,
                                                        None,
                                                        Vec::new(),
                                                        cx,
                                                    );
                                                });
                                            },
                                        )
                                        .aria_label(
                                            format!("{} {}", app.name, text::ENABLE_LABEL.get()),
                                        ),
                                    ),
                            ),
                    )
                    .when_some(
                        srv_status.as_ref().and_then(|s| s.last_error.clone()),
                        |d, err| d.child(ui::error_banner(p, crate::i18n::cached_notice(&err))),
                    )
                    .when(
                        is_enabled && app.auth_kind == BotMcpAuthKind::BrowserOAuth,
                        |d| {
                            let status_text = oauth_state.as_ref().map_or_else(
                                || {
                                    text::MCP_OAUTH_STATUS.format(&[(
                                        "status",
                                        text::OAUTH_STATUS_DISCONNECTED.get(),
                                    )])
                                },
                                |st| {
                                    text::MCP_OAUTH_STATUS
                                        .format(&[("status", localized_oauth_status(&st.status))])
                                },
                            );
                            let oauth_err = oauth_state.as_ref().and_then(|s| s.error.clone());
                            let oauth_pending = oauth_state
                                .as_ref()
                                .is_some_and(|s| oauth_status_pending(&s.status));
                            d.child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(ui::badge(p, ui::BadgeTone::Neutral, status_text))
                                    .child(
                                        ui::controls()
                                            .child(
                                                ui::secondary(
                                                    SharedString::from(format!(
                                                        "bots-mcp-oauth-start-{app_id}"
                                                    )),
                                                    text::MCP_OAUTH_START_BTN.get(),
                                                )
                                                .debug_selector(move || {
                                                    format!("bots-mcp-oauth-start-{app_id}")
                                                })
                                                .disabled(busy)
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.start_mcp_oauth(
                                                        bot_oauth_start.clone(),
                                                        app_id.to_owned(),
                                                        cx,
                                                    );
                                                })),
                                            )
                                            .child(
                                                ui::ghost(
                                                    SharedString::from(format!(
                                                        "bots-mcp-oauth-check-{app_id}"
                                                    )),
                                                    text::MCP_OAUTH_CHECK_BTN.get(),
                                                )
                                                .disabled(busy)
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.check_mcp_oauth_status(
                                                        bot_oauth_check.clone(),
                                                        app_id.to_owned(),
                                                        cx,
                                                    );
                                                })),
                                            )
                                            .child(
                                                ui::ghost(
                                                    SharedString::from(format!(
                                                        "bots-mcp-oauth-cancel-{app_id}"
                                                    )),
                                                    text::MCP_OAUTH_CANCEL_BTN.get(),
                                                )
                                                // Nothing to cancel unless a sign-in is under way.
                                                .disabled(busy || !oauth_pending)
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.cancel_mcp_oauth(
                                                        bot_oauth_cancel.clone(),
                                                        app_id.to_owned(),
                                                        cx,
                                                    );
                                                })),
                                            ),
                                    ),
                            )
                            .when_some(oauth_err, |dd, err| {
                                dd.child(ui::error_banner(p, crate::i18n::cached_notice(&err)))
                            })
                        },
                    )
                    .when(
                        is_enabled && app.auth_kind == BotMcpAuthKind::BearerHeader,
                        |d| {
                            d.child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1p5()
                                    .children(secret_input.as_ref().map(|i| {
                                        div()
                                            .flex_1()
                                            .min_w(px(120.))
                                            .max_w_full()
                                            .child(Input::new(i).small())
                                    }))
                                    .child(
                                        ui::secondary(
                                            SharedString::from(format!(
                                                "bots-mcp-secret-save-{app_id}"
                                            )),
                                            text::SAVE_SECRET_BTN.get(),
                                        )
                                        .disabled(busy)
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                let val = secret_in_clone
                                                    .as_ref()
                                                    .map(|i| i.read(cx).value().to_string())
                                                    .unwrap_or_default();
                                                let trimmed = val.trim().to_owned();
                                                if trimmed.is_empty() {
                                                    this.error = Some(SharedString::from(
                                                        text::ERR_EMPTY_FIELD.get(),
                                                    ));
                                                    cx.notify();
                                                    return;
                                                }
                                                let mut tools = this
                                                    .bots
                                                    .iter()
                                                    .find(|b| b.id == bot_secret)
                                                    .map_or_else(
                                                        || tools_secret.clone(),
                                                        |b| b.mcp_tools.clone(),
                                                    );
                                                let sref =
                                                    mcp_secret_ref(bot_secret.as_str(), app_id);
                                                if let Some(slot) =
                                                    tools.iter_mut().find(|t| t.id == app_id)
                                                {
                                                    slot.secret_ref = Some(sref.clone());
                                                }
                                                this.save_mcp_tools(
                                                    bot_secret.clone(),
                                                    tools,
                                                    Some((sref, trimmed)),
                                                    vec![secret_in_clone.clone()],
                                                    cx,
                                                );
                                            }),
                                        ),
                                    )
                                    .when_some(clear_secret_ref.clone(), |dd, sref| {
                                        let tc = tools_clear.clone();
                                        let bc = bot_clear_sec.clone();
                                        dd.child(
                                            ui::ghost(
                                                SharedString::from(format!(
                                                    "bots-mcp-secret-clear-{app_id}"
                                                )),
                                                text::CLEAR_SECRET_BTN.get(),
                                            )
                                            .disabled(busy)
                                            .on_click(
                                                cx.listener(move |this, _, _, cx| {
                                                    let live_tools = this
                                                        .bots
                                                        .iter()
                                                        .find(|b| b.id == bc)
                                                        .map_or_else(
                                                            || tc.clone(),
                                                            |b| b.mcp_tools.clone(),
                                                        );
                                                    this.delete_mcp_secret(
                                                        bc.clone(),
                                                        app_id,
                                                        live_tools,
                                                        sref.clone(),
                                                        cx,
                                                    );
                                                }),
                                            ),
                                        )
                                    }),
                            )
                        },
                    ),
            );
        }

        // 3. Custom MCP Endpoints (HTTP URL vs Stdio Command + toggle/status)
        let custom_tools: Vec<BotMcpToolConfig> = bot
            .mcp_tools
            .iter()
            .filter(|t| !BOT_MCP_APPS.iter().any(|curated| curated.id == t.id))
            .cloned()
            .collect();
        let mut custom_card = ui::card(p)
            .id("bots-custom-mcp-card")
            .debug_selector(|| "bots-custom-mcp-card".into())
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_size(ui::TEXT_SM)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.foreground)
                    .child(text::CUSTOM_MCP_HEADING.get()),
            );

        if custom_tools.is_empty() {
            custom_card = custom_card.child(
                div()
                    .text_size(ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .child(text::CUSTOM_MCP_EMPTY.get()),
            );
        } else {
            for ct in &custom_tools {
                let remove_id = ct.id.clone();
                let toggle_id = ct.id.clone();
                let bot_rem = bot_id.clone();
                let bot_tog = bot_id.clone();
                let tools_tog = bot.mcp_tools.clone();
                let entity_tog = cx.entity();
                let desc = ct
                    .endpoint_url
                    .clone()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| ct.command.join(" "));
                let srv = relay
                    .connected_tools
                    .iter()
                    .find(|s| matches_tool_status(s, &bot_id, &ct.id))
                    .cloned();
                let btn_id = format!("bots-custom-mcp-rm-{}", ct.id);
                let btn_sel = btn_id.clone();
                custom_card =
                    custom_card.child(
                        div()
                            .w_full()
                            .p_2()
                            .rounded(ui::RADIUS_SM)
                            .bg(p.muted.opacity(0.35))
                            .border_1()
                            .border_color(p.border)
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(ui::label(p, ct.name.clone(), desc))
                            .child(
                                ui::controls()
                                    .when_some(srv, |d, st| {
                                        d.child(ui::badge(
                                            p,
                                            if st.connected {
                                                ui::BadgeTone::Success
                                            } else {
                                                ui::BadgeTone::Warning
                                            },
                                            text::MCP_TOOL_CONNECTED
                                                .format(&[("n", &st.tool_count.to_string())]),
                                        ))
                                    })
                                    .child(
                                        ui::switch(
                                            p,
                                            format!("bots-custom-mcp-toggle-{}", ct.id),
                                            ct.enabled,
                                            busy,
                                            move |next, _, cx| {
                                                let bid = bot_tog.clone();
                                                let tid = toggle_id.clone();
                                                let fallback_tools = tools_tog.clone();
                                                entity_tog.update(cx, |this, cx| {
                                                    let mut tools = this
                                                        .bots
                                                        .iter()
                                                        .find(|b| b.id == bid)
                                                        .map_or_else(
                                                            || fallback_tools.clone(),
                                                            |b| b.mcp_tools.clone(),
                                                        );
                                                    if let Some(slot) =
                                                        tools.iter_mut().find(|t| t.id == tid)
                                                    {
                                                        slot.enabled = next;
                                                    }
                                                    if !next {
                                                        this.oauth_poll_tasks
                                                            .remove(&(bid.clone(), tid));
                                                    }
                                                    this.save_mcp_tools(
                                                        bid,
                                                        tools,
                                                        None,
                                                        Vec::new(),
                                                        cx,
                                                    );
                                                });
                                            },
                                        )
                                        .aria_label(
                                            format!("{} {}", ct.name, text::ENABLE_LABEL.get()),
                                        ),
                                    )
                                    .child(
                                        ui::ghost(
                                            SharedString::from(btn_id),
                                            text::CUSTOM_MCP_REMOVE_BTN.get(),
                                        )
                                        .debug_selector(move || btn_sel.clone())
                                        .disabled(busy)
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                this.remove_custom_mcp_tool(
                                                    bot_rem.clone(),
                                                    &remove_id,
                                                    cx,
                                                );
                                            }),
                                        ),
                                    ),
                            ),
                    );
            }
        }

        let bot_add_custom = bot_id.clone();
        let tools_add_custom = bot.mcp_tools.clone();
        let kind_pills = ui::segmented_control(
            p,
            [
                (
                    false,
                    "bots-custom-mcp-kind-http",
                    text::CUSTOM_MCP_KIND_HTTP.get(),
                ),
                (
                    true,
                    "bots-custom-mcp-kind-stdio",
                    text::CUSTOM_MCP_KIND_STDIO.get(),
                ),
            ]
            .into_iter()
            .map(|(is_stdio, id, label)| {
                ui::segment(p, id, label, self.tools.custom_is_stdio == is_stdio).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.tools.custom_is_stdio = is_stdio;
                        cx.notify();
                    }),
                )
            }),
        );

        custom_card = custom_card.child(
            div()
                .w_full()
                .pt_2()
                .border_t_1()
                .border_color(p.border)
                .flex()
                .flex_col()
                .gap_1p5()
                .child(div().flex().items_center().child(kind_pills))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .gap_1p5()
                        .children(self.tools.custom_name.as_ref().map(|i| {
                            div()
                                .flex_1()
                                .min_w(px(120.))
                                .max_w_full()
                                .child(Input::new(i).small())
                        }))
                        .when(!self.tools.custom_is_stdio, |d| {
                            d.children(self.tools.custom_url.as_ref().map(|i| {
                                div()
                                    .flex_1()
                                    .min_w(px(120.))
                                    .max_w_full()
                                    .child(Input::new(i).small())
                            }))
                        })
                        .when(self.tools.custom_is_stdio, |d| {
                            d.children(self.tools.custom_cmd.as_ref().map(|i| {
                                div()
                                    .flex_1()
                                    .min_w(px(120.))
                                    .max_w_full()
                                    .child(Input::new(i).small())
                            }))
                        }),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1p5()
                        // A stdio server takes no HTTP header or bearer secret (DESK-14).
                        .when(!self.tools.custom_is_stdio, |d| {
                            d.children(self.tools.custom_header.as_ref().map(|i| {
                                div()
                                    .flex_1()
                                    .min_w(px(120.))
                                    .max_w_full()
                                    .child(Input::new(i).small())
                            }))
                            .children(
                                self.tools.custom_secret.as_ref().map(|i| {
                                    div()
                                        .flex_1()
                                        .min_w(px(120.))
                                        .max_w_full()
                                        .child(Input::new(i).small())
                                }),
                            )
                        })
                        .child(
                            ui::secondary("bots-custom-mcp-add", text::CUSTOM_MCP_ADD_BTN.get())
                                .debug_selector(|| "bots-custom-mcp-add".into())
                                .disabled(busy)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let name = this
                                        .tools
                                        .custom_name
                                        .as_ref()
                                        .map(|i| i.read(cx).value().trim().to_owned())
                                        .unwrap_or_default();
                                    let is_stdio = this.tools.custom_is_stdio;
                                    let url = this
                                        .tools
                                        .custom_url
                                        .as_ref()
                                        .map(|i| i.read(cx).value().trim().to_owned())
                                        .unwrap_or_default();
                                    let cmd_str = this
                                        .tools
                                        .custom_cmd
                                        .as_ref()
                                        .map(|i| i.read(cx).value().trim().to_owned())
                                        .unwrap_or_default();
                                    let target_ok = if is_stdio {
                                        !cmd_str.is_empty()
                                    } else {
                                        !url.is_empty()
                                    };
                                    if name.is_empty() || !target_ok {
                                        this.error =
                                            Some(SharedString::from(text::ERR_EMPTY_FIELD.get()));
                                        cx.notify();
                                        return;
                                    }
                                    let header = this
                                        .tools
                                        .custom_header
                                        .as_ref()
                                        .map(|i| i.read(cx).value().trim().to_owned())
                                        .filter(|s| !s.is_empty() && !is_stdio);
                                    let secret = this
                                        .tools
                                        .custom_secret
                                        .as_ref()
                                        .map(|i| i.read(cx).value().trim().to_owned())
                                        .filter(|s| !s.is_empty() && !is_stdio);

                                    let mut next = this
                                        .bots
                                        .iter()
                                        .find(|b| b.id == bot_add_custom)
                                        .map_or_else(
                                            || tools_add_custom.clone(),
                                            |b| b.mcp_tools.clone(),
                                        );
                                    let id = unique_custom_mcp_tool_id(&name, &next);
                                    let sref = secret
                                        .as_ref()
                                        .map(|_| mcp_secret_ref(bot_add_custom.as_str(), &id));
                                    next.push(BotMcpToolConfig {
                                        id,
                                        name,
                                        endpoint_url: (!is_stdio).then_some(url),
                                        command: if is_stdio {
                                            split_command_line(&cmd_str)
                                        } else {
                                            Vec::new()
                                        },
                                        auth_kind: if sref.is_some() {
                                            BotMcpAuthKind::BearerHeader
                                        } else {
                                            BotMcpAuthKind::None
                                        },
                                        header_names: header.into_iter().collect(),
                                        secret_ref: sref.clone(),
                                        enabled: true,
                                    });
                                    let to_store = sref.zip(secret);
                                    let clears = vec![
                                        this.tools.custom_name.clone(),
                                        this.tools.custom_url.clone(),
                                        this.tools.custom_cmd.clone(),
                                        this.tools.custom_header.clone(),
                                        this.tools.custom_secret.clone(),
                                    ];
                                    this.save_mcp_tools(
                                        bot_add_custom.clone(),
                                        next,
                                        to_store,
                                        clears,
                                        cx,
                                    );
                                })),
                        ),
                ),
        );

        // 4. Sharing & Migration (.zip export/import)
        let bot_export = bot_id;
        let entity_mem = cx.entity();
        let sharing_card = ui::card(p)
            .id("bots-sharing-card")
            .debug_selector(|| "bots-sharing-card".into())
            .flex()
            .flex_col()
            .gap_2p5()
            .child(ui::label(
                p,
                text::SHARING_HEADING.get(),
                Some(text::SHARING_DESC.get()),
            ))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                ui::switch(
                                    p,
                                    "bots-export-include-memory",
                                    self.tools.export_include_memory,
                                    self.busy,
                                    move |next, _, cx| {
                                        entity_mem.update(cx, |this, cx| {
                                            this.tools.export_include_memory = next;
                                            cx.notify();
                                        });
                                    },
                                )
                                .aria_label(text::EXPORT_INCLUDE_MEMORY.get()),
                            )
                            .child(
                                div()
                                    .text_size(ui::TEXT_XS)
                                    .text_color(p.foreground)
                                    .child(text::EXPORT_INCLUDE_MEMORY.get()),
                            ),
                    )
                    .child(
                        ui::controls()
                            .child(
                                ui::secondary("bots-sharing-export", text::EXPORT_BOT_BTN.get())
                                    .debug_selector(|| "bots-sharing-export".into())
                                    .disabled(self.busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.export_bot_zip(bot_export.clone(), cx);
                                    })),
                            )
                            .child(
                                ui::secondary(
                                    "bots-sharing-import-zip",
                                    text::IMPORT_ZIP_BTN.get(),
                                )
                                .debug_selector(|| "bots-sharing-import-zip".into())
                                .disabled(self.import_state.scanning)
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.import_bot_zip_from_dialog(cx);
                                    },
                                )),
                            )
                            .child(
                                ui::secondary(
                                    "bots-sharing-import-external",
                                    text::IMPORT_EXTERNAL_TITLE.get(),
                                )
                                .debug_selector(|| "bots-sharing-import-external".into())
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.open_import(cx);
                                    },
                                )),
                            ),
                    ),
            );

        ToolsCards {
            relay: relay_card.into_any_element(),
            // One card per section: the apps sit on muted rows, not cards nested in a card.
            curated: ui::card(p).child(curated_list).into_any_element(),
            custom: custom_card.into_any_element(),
            sharing: sharing_card.into_any_element(),
        }
    }
}

/// An OAuth sign-in krilld is still waiting on (polling continues and Cancel applies).
pub(super) fn oauth_status_pending(status: &str) -> bool {
    matches!(status, "pending" | "authorizing" | "started")
}

/// Splits a stdio server's command line like a POSIX shell's words: single quotes keep
/// everything literal, double quotes keep spaces (a backslash escapes `"`, `\` and `$`), and a
/// bare backslash escapes the next character. An unclosed quote runs to the end.
pub(super) fn split_command_line(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                for q in chars.by_ref() {
                    if q == '\'' {
                        break;
                    }
                    word.push(q);
                }
            }
            '"' => {
                in_word = true;
                while let Some(q) = chars.next() {
                    match q {
                        '"' => break,
                        '\\' if matches!(chars.peek(), Some('"' | '\\' | '$')) => {
                            if let Some(escaped) = chars.next() {
                                word.push(escaped);
                            }
                        }
                        _ => word.push(q),
                    }
                }
            }
            '\\' => {
                in_word = true;
                if let Some(escaped) = chars.next() {
                    word.push(escaped);
                }
            }
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    words
}

#[cfg(test)]
mod command_line_tests {
    use super::{oauth_status_pending, split_command_line};

    #[test]
    fn split_command_line_keeps_quoted_paths_with_spaces_together() {
        assert_eq!(
            split_command_line(r#"npx -y "@scope/server" --root "/Users/me/My Docs" 'a b'"#),
            vec![
                "npx",
                "-y",
                "@scope/server",
                "--root",
                "/Users/me/My Docs",
                "a b"
            ]
        );
        assert_eq!(
            split_command_line(r"node /tmp/my\ server.js  --flag"),
            vec!["node", "/tmp/my server.js", "--flag"]
        );
        assert_eq!(
            split_command_line(r#"echo "say \"hi\"""#),
            vec!["echo", r#"say "hi""#]
        );
        assert_eq!(split_command_line(r#"run "" x"#), vec!["run", "", "x"]);
        assert_eq!(split_command_line("   "), Vec::<String>::new());
        assert_eq!(
            split_command_line("cmd 'unclosed arg"),
            vec!["cmd", "unclosed arg"]
        );
    }

    #[test]
    fn oauth_cancel_applies_only_while_sign_in_is_pending() {
        for pending in ["pending", "authorizing", "started"] {
            assert!(oauth_status_pending(pending), "{pending}");
        }
        for done in ["connected", "failed", "cancelled", "disconnected", ""] {
            assert!(!oauth_status_pending(done), "{done}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_tool(id: &str, name: &str) -> BotMcpToolConfig {
        BotMcpToolConfig {
            id: id.to_owned(),
            name: name.to_owned(),
            endpoint_url: Some("https://example.test/mcp".to_owned()),
            command: Vec::new(),
            auth_kind: BotMcpAuthKind::None,
            header_names: Vec::new(),
            secret_ref: None,
            enabled: true,
        }
    }

    #[test]
    fn custom_mcp_tool_ids_avoid_cjk_and_curated_collisions() {
        let mut existing = Vec::new();
        let first_cjk = unique_custom_mcp_tool_id("사내 문서", &existing);
        assert_eq!(first_cjk, "bot");
        existing.push(dummy_tool(&first_cjk, "사내 문서"));

        let second_cjk = unique_custom_mcp_tool_id("고객 위키", &existing);
        assert_eq!(second_cjk, "bot-2");
        existing.push(dummy_tool(&second_cjk, "고객 위키"));

        let third_cjk = unique_custom_mcp_tool_id("배포 도구", &existing);
        assert_eq!(third_cjk, "bot-3");

        // Curated catalog IDs (e.g. "sentry", "notion") must never be overwritten even when not yet on the bot.
        let sentry_custom = unique_custom_mcp_tool_id("Sentry", &existing);
        assert_eq!(sentry_custom, "sentry-2");
        assert!(BOT_MCP_APPS.iter().all(|app| app.id != sentry_custom));

        existing.push(dummy_tool("sentry-2", "Sentry"));
        assert_eq!(unique_custom_mcp_tool_id("Sentry", &existing), "sentry-3");
    }

    #[test]
    fn read_bot_zip_bounded_rejects_oversized_file_before_full_read() {
        let base = std::env::temp_dir().join(format!("krill-zip-cap-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let ok_path = base.join("small.zip");
        std::fs::write(&ok_path, b"PK\x03\x04").unwrap();
        assert_eq!(read_bot_zip_bounded(&ok_path).unwrap(), b"PK\x03\x04");

        let big_path = base.join("huge.zip");
        let file = std::fs::File::create(&big_path).unwrap();
        file.set_len(u64::try_from(MAX_RPC_ZIP_BYTES).unwrap() + 1)
            .unwrap();
        drop(file);
        assert!(
            read_bot_zip_bounded(&big_path).is_err(),
            "oversized zip must fail via metadata length check"
        );

        std::fs::remove_file(&ok_path).ok();
        std::fs::remove_file(&big_path).ok();
        std::fs::remove_dir(&base).ok();
    }

    #[gpui::test]
    fn clear_tool_inputs_on_bot_switch_clears_all_secrets_and_custom_fields(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::sync::Arc;

        cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let rpc: super::super::BotRpcCall = Arc::new(|_| Ok(BotRpcResponse::Ok));
        let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx));
        vcx.run_until_parked();

        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.ensure_tools_inputs(window, cx);
                let app_inp = v.ensure_mcp_secret_input("datadog", window, cx).unwrap();
                app_inp.update(cx, |s, cx| s.set_value("dd-secret", window, cx));
                for slot in [
                    &v.tools.custom_name,
                    &v.tools.custom_url,
                    &v.tools.custom_cmd,
                    &v.tools.custom_header,
                    &v.tools.custom_secret,
                ] {
                    slot.as_ref()
                        .unwrap()
                        .update(cx, |s, cx| s.set_value("filled", window, cx));
                }
            });
        });

        cx.update(|cx| {
            view.update(cx, View::clear_tool_inputs_on_bot_switch);
            let v = view.read(cx);
            assert!(
                v.tools
                    .app_secret_inputs
                    .get("datadog")
                    .is_none_or(|i| i.read(cx).value().is_empty())
            );
            for slot in [
                &v.tools.custom_name,
                &v.tools.custom_url,
                &v.tools.custom_cmd,
                &v.tools.custom_header,
                &v.tools.custom_secret,
            ] {
                assert!(slot.as_ref().is_none_or(|i| i.read(cx).value().is_empty()));
            }
        });
    }

    #[test]
    fn matches_tool_status_and_belongs_to_bot_handle_daemon_cred_ids() {
        let mk_status =
            |id: &str, bot_id: Option<BotId>, tool_id: Option<&str>| BotToolServerStatus {
                id: id.to_owned(),
                name: id.to_owned(),
                endpoint_url: "https://example.test/mcp".to_owned(),
                connected: true,
                tool_count: 3,
                last_error: None,
                bot_id,
                tool_id: tool_id.map(str::to_owned),
            };
        let bot1_id = BotId::new("bot-1").unwrap();
        let bot2_id = BotId::new("bot-2").unwrap();
        let mut bot1 = BotConfig::new(bot1_id.clone(), "Ops", "claude", 1_000).unwrap();
        bot1.mcp_tools.push(dummy_tool("sentry", "Sentry"));
        bot1.connectors.composio.enabled = true;

        // Typed bot_id/tool_id fields from daemon (PR #303 / BOTS-10).
        let typed_b1 = mk_status(
            "bot-1-sentry-0123456789ab",
            Some(bot1_id.clone()),
            Some("sentry"),
        );
        let typed_b2 = mk_status(
            "bot-2-sentry-0123456789ab",
            Some(bot2_id.clone()),
            Some("sentry"),
        );
        assert!(matches_tool_status(&typed_b1, &bot1_id, "sentry"));
        assert!(!matches_tool_status(&typed_b2, &bot1_id, "sentry"));
        assert!(tool_status_belongs_to_bot(&typed_b1, &bot1));
        assert!(!tool_status_belongs_to_bot(&typed_b2, &bot1));

        // Legacy N-1 daemon route IDs and bare fixture IDs.
        let legacy_b1 = mk_status("bot-1-sentry-0123456789ab", None, None);
        let legacy_b2 = mk_status("bot-2-sentry-0123456789ab", None, None);
        let bad_hex = mk_status("bot-1-sentry-notvalidhex!", None, None);
        let bare_sentry = mk_status("sentry", None, None);
        let bare_notion = mk_status("notion", None, None);
        let composio_b1 = mk_status("bot-1-composio-fedcba987654", None, None);

        assert!(matches_tool_status(&legacy_b1, &bot1_id, "sentry"));
        assert!(!matches_tool_status(&legacy_b2, &bot1_id, "sentry"));
        assert!(!matches_tool_status(&bad_hex, &bot1_id, "sentry"));
        assert!(matches_tool_status(&bare_sentry, &bot1_id, "sentry"));

        assert!(tool_status_belongs_to_bot(&legacy_b1, &bot1));
        assert!(tool_status_belongs_to_bot(&composio_b1, &bot1));
        assert!(!tool_status_belongs_to_bot(&legacy_b2, &bot1));
        assert!(
            !tool_status_belongs_to_bot(&bare_notion, &bot1),
            "unconfigured curated app ID must not count toward another bot's tool count (BOTS-10)"
        );
        assert!(!matches_tool_status(&legacy_b1, &bot2_id, "sentry"));
    }

    #[gpui::test]
    fn save_mcp_tools_rotation_failure_preserves_existing_secret_and_delete_updates_before_delete(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::sync::{Arc, Mutex};

        cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let bot_id = BotId::new("bot-1").unwrap();
        let mut bot = BotConfig::new(bot_id.clone(), "Ops", "claude", 1_000).unwrap();
        let existing_ref = mcp_secret_ref(bot_id.as_str(), "datadog");
        let mut existing_tool = dummy_tool("datadog", "Datadog");
        existing_tool.secret_ref = Some(existing_ref.clone());
        let mut custom_tool = dummy_tool("my-custom", "My Custom");
        let custom_ref = mcp_secret_ref(bot_id.as_str(), "my-custom");
        custom_tool.secret_ref = Some(custom_ref.clone());
        bot.mcp_tools = vec![existing_tool, custom_tool];

        let fail_update = Arc::new(Mutex::new(true));
        let log: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
        let bot_state = Arc::new(Mutex::new(bot));

        let fu = fail_update.clone();
        let lg = log.clone();
        let bs = bot_state.clone();
        let rpc: super::super::BotRpcCall = Arc::new(move |req| match req {
            BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(vec![bs.lock().unwrap().clone()])),
            BotRpcRequest::SetSecret { .. } => {
                lg.lock().unwrap().push("SetSecret");
                Ok(BotRpcResponse::Ok)
            }
            BotRpcRequest::DeleteSecret { .. } => {
                lg.lock().unwrap().push("DeleteSecret");
                Ok(BotRpcResponse::Ok)
            }
            BotRpcRequest::UpdateBot(p) => {
                lg.lock().unwrap().push("UpdateBot");
                if *fu.lock().unwrap() {
                    Err("simulated update failure".to_owned())
                } else {
                    let mut b = bs.lock().unwrap();
                    if let Some(tools) = &p.mcp_tools {
                        b.mcp_tools.clone_from(tools);
                    }
                    Ok(BotRpcResponse::Bot(Box::new(b.clone())))
                }
            }
            _ => Ok(BotRpcResponse::Ok),
        });

        let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx));
        vcx.run_until_parked();

        // 1. Rotating an EXISTING secret_ref when UpdateBot fails must NOT delete the secret.
        let tools_snap = bot_state.lock().unwrap().mcp_tools.clone();
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.save_mcp_tools(
                    bot_id.clone(),
                    tools_snap,
                    Some((existing_ref.clone(), "new-key".to_owned())),
                    Vec::new(),
                    cx,
                );
            });
        });
        vcx.run_until_parked();
        assert_eq!(
            *log.lock().unwrap(),
            vec!["SetSecret", "UpdateBot"],
            "rotation failure must not DeleteSecret an already-configured secret (BOTS-12)"
        );

        // 2. Saving a BRAND-NEW secret_ref when UpdateBot fails DOES roll back via DeleteSecret.
        log.lock().unwrap().clear();
        let new_ref = mcp_secret_ref(bot_id.as_str(), "linear");
        let tools_snap = bot_state.lock().unwrap().mcp_tools.clone();
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.save_mcp_tools(
                    bot_id.clone(),
                    tools_snap,
                    Some((new_ref.clone(), "fresh-key".to_owned())),
                    Vec::new(),
                    cx,
                );
            });
        });
        vcx.run_until_parked();
        assert_eq!(
            *log.lock().unwrap(),
            vec!["SetSecret", "UpdateBot", "DeleteSecret"],
            "newly created secret_ref must roll back on UpdateBot failure (BOTS-12)"
        );

        // 3. delete_mcp_secret must UpdateBot FIRST, then DeleteSecret.
        *fail_update.lock().unwrap() = false;
        log.lock().unwrap().clear();
        let tools_snap = bot_state.lock().unwrap().mcp_tools.clone();
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.delete_mcp_secret(bot_id.clone(), "datadog", tools_snap, existing_ref, cx);
            });
        });
        vcx.run_until_parked();
        assert_eq!(
            *log.lock().unwrap(),
            vec!["UpdateBot", "DeleteSecret"],
            "delete_mcp_secret must clear config before DeleteSecret (BOTS-12)"
        );

        // 4. remove_custom_mcp_tool must UpdateBot FIRST, then DeleteSecret for its orphan secret.
        log.lock().unwrap().clear();
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.remove_custom_mcp_tool(bot_id.clone(), "my-custom", cx);
            });
        });
        vcx.run_until_parked();
        assert_eq!(
            *log.lock().unwrap(),
            vec!["UpdateBot", "DeleteSecret"],
            "remove_custom_mcp_tool must clean up orphaned secret_ref after UpdateBot (BOTS-12)"
        );
    }
}
