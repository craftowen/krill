// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! Versioned IPC RPC request/response protocol for Krill Bots (Phases 1-3).
//!
//! Negotiated with [`crate::ipc::FEAT_BOTS`] (`1 << 40`).
//! Supports both dedicated client-channel frames (`BOT_REQ = 0x48`, `BOT_REPLY = 0x68`)
//! and control-channel multiplexing (`control::Request::Bot` / `control::Reply::Bot`).
//! Append new enum variants only at the end to preserve postcard wire compatibility.

use std::cell::Cell;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::SessionId;
use crate::control::bounded;
use crate::screen::Msg;

use super::package::BotPackageExportOptions;
use super::types::{
    BotAccessRequest, BotAvatarData, BotChatStateSnapshot, BotChatTranscript, BotConfig,
    BotConnectorConfig, BotConnectorStatus, BotConnectorTestResult, BotDelegation, BotEngineMode,
    BotEventRuleConfig, BotFolder, BotGroupChat, BotGroupMessage, BotGroupReplyAudience,
    BotGroupReplyMode, BotGroupRoomView, BotGroupSummary, BotGroupView, BotId, BotItem,
    BotItemDecision, BotItemFollowUpResult, BotItemLink, BotItemRerouteMode, BotItemRerouteResult,
    BotItemStatus, BotItemWorkerStopped, BotItemWorkroom, BotItemsPage, BotItemsStale,
    BotLookAroundConfig, BotMcpOAuthState, BotMcpToolConfig, BotMember, BotMemoryHistoryEntry,
    BotMemoryTidyConfig, BotMemoryTidyStatus, BotMemoryTopicInfo, BotNotifications, BotOffer,
    BotParallelTurn, BotQueuedPromptPromoted, BotRecentChat, BotScheduleConfig, BotSessionKind,
    BotSessionLifecycle, BotSessionSummary, BotSettingsExtras, BotSlug, BotSuggestion,
    BotToolRelayStatus, BotToolServerStatus, BotWorkroomDetails, ComposioConnectionInfo,
    DefaultTrackerBots, ExternalBotCandidate, ExternalBotSourceApp, ExternalSource,
    LookAroundEvery, TidyEvery,
};

/// Dedicated client-to-daemon frame kind for Krill Bots RPC.
pub const BOT_REQ: u8 = 0x48;
/// Dedicated daemon-to-client frame kind for Krill Bots RPC.
pub const BOT_REPLY: u8 = 0x68;

/// Maximum `.zip` payload transferred inside a single IPC frame (below `ipc::MAX_FRAME` = 1 MiB).
pub const MAX_RPC_ZIP_BYTES: usize = 768 * 1024;
/// Maximum PNG avatar payload transferred inside a single IPC frame (512 KiB, leaving headroom
/// for Store-mode ZIP export within `MAX_RPC_ZIP_BYTES` and Mobile base64 within `ipc::MAX_FRAME`).
pub const MAX_RPC_AVATAR_PNG_BYTES: usize = super::MAX_AVATAR_PNG_BYTES;
/// Maximum number of client capability tokens allowed on [`BotRpcRequest::WithCapabilities`].
pub const MAX_BOT_CAPABILITIES: usize = 64;
/// Maximum UTF-8 byte length of a single client capability token.
pub const MAX_BOT_CAPABILITY_LEN: usize = 128;

/// Parameters for creating a new bot.
///
/// On binary postcard wire formats, `can_orchestrate_bots` is omitted from the frozen 11-field
/// layout and carried as an optional trailing wire field by [`BotRpcRequest::encode_wire_body`] /
/// [`BotRpcRequest::decode_wire_body`] to preserve N-1 compatibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateBotParams {
    pub name: String,
    pub agent_id: String,
    pub description: String,
    pub emoji: Option<String>,
    pub avatar: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: Option<crate::agent::Permission>,
    pub workspace: Option<String>,
    pub template_id: Option<String>,
    pub initial_soul: Option<String>,
    pub can_orchestrate_bots: Option<bool>,
}

impl Serialize for CreateBotParams {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct WireV044<'a> {
            name: &'a str,
            agent_id: &'a str,
            description: &'a str,
            emoji: &'a Option<String>,
            avatar: &'a Option<String>,
            model: &'a Option<String>,
            effort: &'a Option<String>,
            permission_mode: Option<crate::agent::Permission>,
            workspace: &'a Option<String>,
            template_id: &'a Option<String>,
            initial_soul: &'a Option<String>,
        }
        #[derive(Serialize)]
        struct Human<'a> {
            name: &'a str,
            agent_id: &'a str,
            #[serde(default)]
            description: &'a str,
            #[serde(default)]
            emoji: &'a Option<String>,
            #[serde(default)]
            avatar: &'a Option<String>,
            #[serde(default)]
            model: &'a Option<String>,
            #[serde(default)]
            effort: &'a Option<String>,
            #[serde(default)]
            permission_mode: Option<crate::agent::Permission>,
            #[serde(default)]
            workspace: &'a Option<String>,
            #[serde(default)]
            template_id: &'a Option<String>,
            #[serde(default)]
            initial_soul: &'a Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            can_orchestrate_bots: Option<bool>,
        }
        if serializer.is_human_readable() {
            Human {
                name: &self.name,
                agent_id: &self.agent_id,
                description: &self.description,
                emoji: &self.emoji,
                avatar: &self.avatar,
                model: &self.model,
                effort: &self.effort,
                permission_mode: self.permission_mode,
                workspace: &self.workspace,
                template_id: &self.template_id,
                initial_soul: &self.initial_soul,
                can_orchestrate_bots: self.can_orchestrate_bots,
            }
            .serialize(serializer)
        } else {
            WireV044 {
                name: &self.name,
                agent_id: &self.agent_id,
                description: &self.description,
                emoji: &self.emoji,
                avatar: &self.avatar,
                model: &self.model,
                effort: &self.effort,
                permission_mode: self.permission_mode,
                workspace: &self.workspace,
                template_id: &self.template_id,
                initial_soul: &self.initial_soul,
            }
            .serialize(serializer)
        }
    }
}

impl<'de> Deserialize<'de> for CreateBotParams {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct WireV044 {
            name: String,
            agent_id: String,
            description: String,
            emoji: Option<String>,
            avatar: Option<String>,
            model: Option<String>,
            effort: Option<String>,
            permission_mode: Option<crate::agent::Permission>,
            workspace: Option<String>,
            template_id: Option<String>,
            initial_soul: Option<String>,
        }
        #[derive(Deserialize)]
        struct Human {
            name: String,
            agent_id: String,
            #[serde(default)]
            description: String,
            #[serde(default)]
            emoji: Option<String>,
            #[serde(default)]
            avatar: Option<String>,
            #[serde(default)]
            model: Option<String>,
            #[serde(default)]
            effort: Option<String>,
            #[serde(default)]
            permission_mode: Option<crate::agent::Permission>,
            #[serde(default)]
            workspace: Option<String>,
            #[serde(default)]
            template_id: Option<String>,
            #[serde(default)]
            initial_soul: Option<String>,
            #[serde(default)]
            can_orchestrate_bots: Option<bool>,
        }
        if deserializer.is_human_readable() {
            let h = Human::deserialize(deserializer)?;
            Ok(Self {
                name: h.name,
                agent_id: h.agent_id,
                description: h.description,
                emoji: h.emoji,
                avatar: h.avatar,
                model: h.model,
                effort: h.effort,
                permission_mode: h.permission_mode,
                workspace: h.workspace,
                template_id: h.template_id,
                initial_soul: h.initial_soul,
                can_orchestrate_bots: h.can_orchestrate_bots,
            })
        } else {
            let w = WireV044::deserialize(deserializer)?;
            Ok(Self {
                name: w.name,
                agent_id: w.agent_id,
                description: w.description,
                emoji: w.emoji,
                avatar: w.avatar,
                model: w.model,
                effort: w.effort,
                permission_mode: w.permission_mode,
                workspace: w.workspace,
                template_id: w.template_id,
                initial_soul: w.initial_soul,
                can_orchestrate_bots: None,
            })
        }
    }
}

/// Extended parameters for creating a bot (`CreateBotV2`) with explicit slug, color, skills, and events.
///
/// On binary postcard wire formats, `can_orchestrate_bots` (both on `base` and here) is omitted
/// from the frozen 5-field layout and carried as an optional trailing wire tuple by
/// [`BotRpcRequest::encode_wire_body`] / [`BotRpcRequest::decode_wire_body`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateBotV2Params {
    pub base: CreateBotParams,
    pub slug: Option<BotSlug>,
    pub avatar_color: Option<String>,
    pub skills: Vec<String>,
    pub events: Vec<BotEventRuleConfig>,
    pub can_orchestrate_bots: Option<bool>,
}

impl Serialize for CreateBotV2Params {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct WireV044<'a> {
            base: &'a CreateBotParams,
            slug: &'a Option<BotSlug>,
            avatar_color: &'a Option<String>,
            skills: &'a [String],
            events: &'a [BotEventRuleConfig],
        }
        #[derive(Serialize)]
        struct Human<'a> {
            base: &'a CreateBotParams,
            #[serde(default)]
            slug: &'a Option<BotSlug>,
            #[serde(default)]
            avatar_color: &'a Option<String>,
            #[serde(default)]
            skills: &'a [String],
            #[serde(default)]
            events: &'a [BotEventRuleConfig],
            #[serde(default, skip_serializing_if = "Option::is_none")]
            can_orchestrate_bots: Option<bool>,
        }
        if serializer.is_human_readable() {
            Human {
                base: &self.base,
                slug: &self.slug,
                avatar_color: &self.avatar_color,
                skills: &self.skills,
                events: &self.events,
                can_orchestrate_bots: self.can_orchestrate_bots,
            }
            .serialize(serializer)
        } else {
            WireV044 {
                base: &self.base,
                slug: &self.slug,
                avatar_color: &self.avatar_color,
                skills: &self.skills,
                events: &self.events,
            }
            .serialize(serializer)
        }
    }
}

impl<'de> Deserialize<'de> for CreateBotV2Params {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct WireV044 {
            base: CreateBotParams,
            slug: Option<BotSlug>,
            avatar_color: Option<String>,
            skills: Vec<String>,
            events: Vec<BotEventRuleConfig>,
        }
        #[derive(Deserialize)]
        struct Human {
            base: CreateBotParams,
            #[serde(default)]
            slug: Option<BotSlug>,
            #[serde(default)]
            avatar_color: Option<String>,
            #[serde(default)]
            skills: Vec<String>,
            #[serde(default)]
            events: Vec<BotEventRuleConfig>,
            #[serde(default)]
            can_orchestrate_bots: Option<bool>,
        }
        if deserializer.is_human_readable() {
            let h = Human::deserialize(deserializer)?;
            Ok(Self {
                base: h.base,
                slug: h.slug,
                avatar_color: h.avatar_color,
                skills: h.skills,
                events: h.events,
                can_orchestrate_bots: h.can_orchestrate_bots,
            })
        } else {
            let w = WireV044::deserialize(deserializer)?;
            Ok(Self {
                base: w.base,
                slug: w.slug,
                avatar_color: w.avatar_color,
                skills: w.skills,
                events: w.events,
                can_orchestrate_bots: None,
            })
        }
    }
}

impl From<CreateBotParams> for CreateBotV2Params {
    fn from(base: CreateBotParams) -> Self {
        let can_orchestrate_bots = base.can_orchestrate_bots;
        Self {
            base,
            slug: None,
            avatar_color: None,
            skills: Vec::new(),
            events: Vec::new(),
            can_orchestrate_bots,
        }
    }
}

/// Partial update parameters (`UpdateBotExtras`) for avatar color, skills, and event rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateBotExtrasParams {
    pub bot_id: BotId,
    #[serde(default)]
    pub avatar_color: FieldPatch<String>,
    #[serde(default)]
    pub skills: Option<Vec<String>>,
    #[serde(default)]
    pub events: Option<Vec<BotEventRuleConfig>>,
}

/// Three-state patch for nullable fields in update RPC payloads.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldPatch<T> {
    #[default]
    Unchanged,
    Set(T),
    Clear,
}

impl<T> FieldPatch<T> {
    #[must_use]
    pub const fn is_unchanged(&self) -> bool {
        matches!(self, Self::Unchanged)
    }

    /// Applies this patch to an existing `Option<T>` field.
    pub fn apply(self, target: &mut Option<T>) {
        match self {
            Self::Unchanged => {}
            Self::Set(value) => *target = Some(value),
            Self::Clear => *target = None,
        }
    }
}

/// Partial update parameters for an existing bot.
///
/// On binary postcard wire formats, `can_orchestrate_bots` is omitted from the frozen 17-field
/// layout and carried as an optional trailing wire field after `ScheduleV0514Meta` by
/// [`BotRpcRequest::encode_wire_body`] / [`BotRpcRequest::decode_wire_body`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateBotParams {
    pub bot_id: BotId,
    pub name: Option<String>,
    pub description: Option<String>,
    pub emoji: FieldPatch<String>,
    pub avatar: FieldPatch<String>,
    pub agent_id: Option<String>,
    pub model: FieldPatch<String>,
    pub effort: FieldPatch<String>,
    pub permission_mode: Option<crate::agent::Permission>,
    pub workspace: FieldPatch<String>,
    pub paused: Option<bool>,
    pub first_run_completed: Option<bool>,
    pub notifications: Option<BotNotifications>,
    pub schedules: Option<Vec<BotScheduleConfig>>,
    pub look_around: Option<BotLookAroundConfig>,
    pub memory_tidy: Option<BotMemoryTidyConfig>,
    pub mcp_tools: Option<Vec<BotMcpToolConfig>>,
    pub can_orchestrate_bots: Option<bool>,
}

impl Serialize for UpdateBotParams {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct WireV044<'a> {
            bot_id: &'a BotId,
            name: &'a Option<String>,
            description: &'a Option<String>,
            emoji: &'a FieldPatch<String>,
            avatar: &'a FieldPatch<String>,
            agent_id: &'a Option<String>,
            model: &'a FieldPatch<String>,
            effort: &'a FieldPatch<String>,
            permission_mode: Option<crate::agent::Permission>,
            workspace: &'a FieldPatch<String>,
            paused: Option<bool>,
            first_run_completed: Option<bool>,
            notifications: &'a Option<BotNotifications>,
            schedules: &'a Option<Vec<BotScheduleConfig>>,
            look_around: &'a Option<BotLookAroundConfig>,
            memory_tidy: &'a Option<BotMemoryTidyConfig>,
            mcp_tools: &'a Option<Vec<BotMcpToolConfig>>,
        }
        #[derive(Serialize)]
        struct Human<'a> {
            bot_id: &'a BotId,
            #[serde(default)]
            name: &'a Option<String>,
            #[serde(default)]
            description: &'a Option<String>,
            #[serde(default)]
            emoji: &'a FieldPatch<String>,
            #[serde(default)]
            avatar: &'a FieldPatch<String>,
            #[serde(default)]
            agent_id: &'a Option<String>,
            #[serde(default)]
            model: &'a FieldPatch<String>,
            #[serde(default)]
            effort: &'a FieldPatch<String>,
            #[serde(default)]
            permission_mode: Option<crate::agent::Permission>,
            #[serde(default)]
            workspace: &'a FieldPatch<String>,
            #[serde(default)]
            paused: Option<bool>,
            #[serde(default)]
            first_run_completed: Option<bool>,
            #[serde(default)]
            notifications: &'a Option<BotNotifications>,
            #[serde(default)]
            schedules: &'a Option<Vec<BotScheduleConfig>>,
            #[serde(default)]
            look_around: &'a Option<BotLookAroundConfig>,
            #[serde(default)]
            memory_tidy: &'a Option<BotMemoryTidyConfig>,
            #[serde(default)]
            mcp_tools: &'a Option<Vec<BotMcpToolConfig>>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            can_orchestrate_bots: Option<bool>,
        }
        if serializer.is_human_readable() {
            Human {
                bot_id: &self.bot_id,
                name: &self.name,
                description: &self.description,
                emoji: &self.emoji,
                avatar: &self.avatar,
                agent_id: &self.agent_id,
                model: &self.model,
                effort: &self.effort,
                permission_mode: self.permission_mode,
                workspace: &self.workspace,
                paused: self.paused,
                first_run_completed: self.first_run_completed,
                notifications: &self.notifications,
                schedules: &self.schedules,
                look_around: &self.look_around,
                memory_tidy: &self.memory_tidy,
                mcp_tools: &self.mcp_tools,
                can_orchestrate_bots: self.can_orchestrate_bots,
            }
            .serialize(serializer)
        } else {
            WireV044 {
                bot_id: &self.bot_id,
                name: &self.name,
                description: &self.description,
                emoji: &self.emoji,
                avatar: &self.avatar,
                agent_id: &self.agent_id,
                model: &self.model,
                effort: &self.effort,
                permission_mode: self.permission_mode,
                workspace: &self.workspace,
                paused: self.paused,
                first_run_completed: self.first_run_completed,
                notifications: &self.notifications,
                schedules: &self.schedules,
                look_around: &self.look_around,
                memory_tidy: &self.memory_tidy,
                mcp_tools: &self.mcp_tools,
            }
            .serialize(serializer)
        }
    }
}

impl<'de> Deserialize<'de> for UpdateBotParams {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct WireV044 {
            bot_id: BotId,
            name: Option<String>,
            description: Option<String>,
            emoji: FieldPatch<String>,
            avatar: FieldPatch<String>,
            agent_id: Option<String>,
            model: FieldPatch<String>,
            effort: FieldPatch<String>,
            permission_mode: Option<crate::agent::Permission>,
            workspace: FieldPatch<String>,
            paused: Option<bool>,
            first_run_completed: Option<bool>,
            notifications: Option<BotNotifications>,
            schedules: Option<Vec<BotScheduleConfig>>,
            look_around: Option<BotLookAroundConfig>,
            memory_tidy: Option<BotMemoryTidyConfig>,
            mcp_tools: Option<Vec<BotMcpToolConfig>>,
        }
        #[derive(Deserialize)]
        struct Human {
            bot_id: BotId,
            #[serde(default)]
            name: Option<String>,
            #[serde(default)]
            description: Option<String>,
            #[serde(default)]
            emoji: FieldPatch<String>,
            #[serde(default)]
            avatar: FieldPatch<String>,
            #[serde(default)]
            agent_id: Option<String>,
            #[serde(default)]
            model: FieldPatch<String>,
            #[serde(default)]
            effort: FieldPatch<String>,
            #[serde(default)]
            permission_mode: Option<crate::agent::Permission>,
            #[serde(default)]
            workspace: FieldPatch<String>,
            #[serde(default)]
            paused: Option<bool>,
            #[serde(default)]
            first_run_completed: Option<bool>,
            #[serde(default)]
            notifications: Option<BotNotifications>,
            #[serde(default)]
            schedules: Option<Vec<BotScheduleConfig>>,
            #[serde(default)]
            look_around: Option<BotLookAroundConfig>,
            #[serde(default)]
            memory_tidy: Option<BotMemoryTidyConfig>,
            #[serde(default)]
            mcp_tools: Option<Vec<BotMcpToolConfig>>,
            #[serde(default)]
            can_orchestrate_bots: Option<bool>,
        }
        if deserializer.is_human_readable() {
            let h = Human::deserialize(deserializer)?;
            Ok(Self {
                bot_id: h.bot_id,
                name: h.name,
                description: h.description,
                emoji: h.emoji,
                avatar: h.avatar,
                agent_id: h.agent_id,
                model: h.model,
                effort: h.effort,
                permission_mode: h.permission_mode,
                workspace: h.workspace,
                paused: h.paused,
                first_run_completed: h.first_run_completed,
                notifications: h.notifications,
                schedules: h.schedules,
                look_around: h.look_around,
                memory_tidy: h.memory_tidy,
                mcp_tools: h.mcp_tools,
                can_orchestrate_bots: h.can_orchestrate_bots,
            })
        } else {
            let w = WireV044::deserialize(deserializer)?;
            Ok(Self {
                bot_id: w.bot_id,
                name: w.name,
                description: w.description,
                emoji: w.emoji,
                avatar: w.avatar,
                agent_id: w.agent_id,
                model: w.model,
                effort: w.effort,
                permission_mode: w.permission_mode,
                workspace: w.workspace,
                paused: w.paused,
                first_run_completed: w.first_run_completed,
                notifications: w.notifications,
                schedules: w.schedules,
                look_around: w.look_around,
                memory_tidy: w.memory_tidy,
                mcp_tools: w.mcp_tools,
                can_orchestrate_bots: None,
            })
        }
    }
}

/// Parameters for creating a tracked bot item.
///
/// On binary postcard wire formats, `waiting_reason` is omitted from the frozen 6-field
/// layout and carried as an optional trailing wire field by [`BotRpcRequest::encode_wire_body`]
/// / [`BotRpcRequest::decode_wire_body`] to preserve N-1 compatibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateBotItemParams {
    pub bot_id: BotId,
    pub title: String,
    pub description: Option<String>,
    pub done_means: Option<String>,
    pub status: Option<BotItemStatus>,
    pub links: Vec<BotItemLink>,
    pub waiting_reason: Option<String>,
}

impl Serialize for CreateBotItemParams {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct WireV0317<'a> {
            bot_id: &'a BotId,
            title: &'a str,
            description: &'a Option<String>,
            done_means: &'a Option<String>,
            status: Option<BotItemStatus>,
            links: &'a [BotItemLink],
        }
        #[derive(Serialize)]
        struct Human<'a> {
            bot_id: &'a BotId,
            title: &'a str,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            description: &'a Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            done_means: &'a Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            status: Option<BotItemStatus>,
            #[serde(default, skip_serializing_if = "Vec::is_empty")]
            links: &'a Vec<BotItemLink>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            waiting_reason: &'a Option<String>,
        }
        if serializer.is_human_readable() {
            Human {
                bot_id: &self.bot_id,
                title: &self.title,
                description: &self.description,
                done_means: &self.done_means,
                status: self.status,
                links: &self.links,
                waiting_reason: &self.waiting_reason,
            }
            .serialize(serializer)
        } else {
            WireV0317 {
                bot_id: &self.bot_id,
                title: &self.title,
                description: &self.description,
                done_means: &self.done_means,
                status: self.status,
                links: &self.links,
            }
            .serialize(serializer)
        }
    }
}

impl<'de> Deserialize<'de> for CreateBotItemParams {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct WireV0317 {
            bot_id: BotId,
            title: String,
            #[serde(default)]
            description: Option<String>,
            #[serde(default)]
            done_means: Option<String>,
            #[serde(default)]
            status: Option<BotItemStatus>,
            #[serde(default)]
            links: Vec<BotItemLink>,
        }
        #[derive(Deserialize)]
        struct Human {
            bot_id: BotId,
            title: String,
            #[serde(default)]
            description: Option<String>,
            #[serde(default)]
            done_means: Option<String>,
            #[serde(default)]
            status: Option<BotItemStatus>,
            #[serde(default)]
            links: Vec<BotItemLink>,
            #[serde(default)]
            waiting_reason: Option<String>,
        }
        if deserializer.is_human_readable() {
            let h = Human::deserialize(deserializer)?;
            Ok(Self {
                bot_id: h.bot_id,
                title: h.title,
                description: h.description,
                done_means: h.done_means,
                status: h.status,
                links: h.links,
                waiting_reason: h.waiting_reason,
            })
        } else {
            let w = WireV0317::deserialize(deserializer)?;
            Ok(Self {
                bot_id: w.bot_id,
                title: w.title,
                description: w.description,
                done_means: w.done_means,
                status: w.status,
                links: w.links,
                waiting_reason: None,
            })
        }
    }
}

/// Parameters for updating a tracked bot item.
///
/// On binary postcard wire formats, `waiting_reason` is omitted from the frozen 9-field
/// layout and carried as an optional trailing wire field by [`BotRpcRequest::encode_wire_body`]
/// / [`BotRpcRequest::decode_wire_body`] to preserve N-1 compatibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateBotItemParams {
    pub item_id: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub done_means: Option<String>,
    pub status: Option<BotItemStatus>,
    pub comment: Option<String>,
    pub decisions: Vec<BotItemDecision>,
    pub close_note: Option<String>,
    pub snoozed_until_ms: FieldPatch<u64>,
    pub waiting_reason: Option<String>,
}

impl Serialize for UpdateBotItemParams {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct WireV0317<'a> {
            item_id: &'a str,
            title: &'a Option<String>,
            description: &'a Option<String>,
            done_means: &'a Option<String>,
            status: Option<BotItemStatus>,
            comment: &'a Option<String>,
            decisions: &'a [BotItemDecision],
            close_note: &'a Option<String>,
            snoozed_until_ms: &'a FieldPatch<u64>,
        }
        #[derive(Serialize)]
        struct Human<'a> {
            item_id: &'a str,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            title: &'a Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            description: &'a Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            done_means: &'a Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            status: Option<BotItemStatus>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            comment: &'a Option<String>,
            #[serde(default, skip_serializing_if = "Vec::is_empty")]
            decisions: &'a Vec<BotItemDecision>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            close_note: &'a Option<String>,
            #[serde(default)]
            snoozed_until_ms: &'a FieldPatch<u64>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            waiting_reason: &'a Option<String>,
        }
        if serializer.is_human_readable() {
            Human {
                item_id: &self.item_id,
                title: &self.title,
                description: &self.description,
                done_means: &self.done_means,
                status: self.status,
                comment: &self.comment,
                decisions: &self.decisions,
                close_note: &self.close_note,
                snoozed_until_ms: &self.snoozed_until_ms,
                waiting_reason: &self.waiting_reason,
            }
            .serialize(serializer)
        } else {
            WireV0317 {
                item_id: &self.item_id,
                title: &self.title,
                description: &self.description,
                done_means: &self.done_means,
                status: self.status,
                comment: &self.comment,
                decisions: &self.decisions,
                close_note: &self.close_note,
                snoozed_until_ms: &self.snoozed_until_ms,
            }
            .serialize(serializer)
        }
    }
}

impl<'de> Deserialize<'de> for UpdateBotItemParams {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct WireV0317 {
            item_id: String,
            #[serde(default)]
            title: Option<String>,
            #[serde(default)]
            description: Option<String>,
            #[serde(default)]
            done_means: Option<String>,
            #[serde(default)]
            status: Option<BotItemStatus>,
            #[serde(default)]
            comment: Option<String>,
            #[serde(default)]
            decisions: Vec<BotItemDecision>,
            #[serde(default)]
            close_note: Option<String>,
            #[serde(default)]
            snoozed_until_ms: FieldPatch<u64>,
        }
        #[derive(Deserialize)]
        struct Human {
            item_id: String,
            #[serde(default)]
            title: Option<String>,
            #[serde(default)]
            description: Option<String>,
            #[serde(default)]
            done_means: Option<String>,
            #[serde(default)]
            status: Option<BotItemStatus>,
            #[serde(default)]
            comment: Option<String>,
            #[serde(default)]
            decisions: Vec<BotItemDecision>,
            #[serde(default)]
            close_note: Option<String>,
            #[serde(default)]
            snoozed_until_ms: FieldPatch<u64>,
            #[serde(default)]
            waiting_reason: Option<String>,
        }
        if deserializer.is_human_readable() {
            let h = Human::deserialize(deserializer)?;
            Ok(Self {
                item_id: h.item_id,
                title: h.title,
                description: h.description,
                done_means: h.done_means,
                status: h.status,
                comment: h.comment,
                decisions: h.decisions,
                close_note: h.close_note,
                snoozed_until_ms: h.snoozed_until_ms,
                waiting_reason: h.waiting_reason,
            })
        } else {
            let w = WireV0317::deserialize(deserializer)?;
            Ok(Self {
                item_id: w.item_id,
                title: w.title,
                description: w.description,
                done_means: w.done_means,
                status: w.status,
                comment: w.comment,
                decisions: w.decisions,
                close_note: w.close_note,
                snoozed_until_ms: w.snoozed_until_ms,
                waiting_reason: None,
            })
        }
    }
}

/// Versioned extensible RPC request enum covering all Phase 1-3 Krill Bot operations.
/// Variants must only be appended at the end for postcard compatibility.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BotRpcRequest {
    ListBots,
    GetBot {
        bot_id: BotId,
    },
    CreateBot(Box<CreateBotParams>),
    UpdateBot(Box<UpdateBotParams>),
    DeleteBot {
        bot_id: BotId,
        delete_home: bool,
    },
    StartBotSession {
        bot_id: BotId,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        prompt: Option<String>,
    },
    GetSoul {
        bot_id: BotId,
    },
    SetSoul {
        bot_id: BotId,
        content: String,
    },
    GetMemory {
        bot_id: BotId,
    },
    UpdateMemory {
        bot_id: BotId,
        content: String,
        allow_deletions: bool,
    },
    ForgetMemoryFact {
        bot_id: BotId,
        fact: String,
    },
    RunMemoryTidy {
        bot_id: BotId,
    },
    RunLookAround {
        bot_id: BotId,
    },
    ListItems {
        #[serde(default)]
        bot_id: Option<BotId>,
        include_closed: bool,
    },
    CreateItem(Box<CreateBotItemParams>),
    UpdateItem(Box<UpdateBotItemParams>),
    AddItemComment {
        item_id: String,
        author: String,
        text: String,
    },
    AddItemLink {
        item_id: String,
        link: BotItemLink,
    },
    ListGroups,
    CreateGroup {
        name: String,
        bot_ids: Vec<BotId>,
        description: String,
    },
    SendBotMail {
        from: String,
        to_bot: String,
        subject: String,
        body: String,
        #[serde(default)]
        thread_id: Option<String>,
    },
    PostBotReply {
        bot_id: BotId,
        #[serde(default)]
        link_id: Option<String>,
        text: String,
        #[serde(default)]
        files: Vec<String>,
        #[serde(default)]
        reaction: Option<String>,
    },
    SetConnectorConfig {
        bot_id: BotId,
        connectors: Box<BotConnectorConfig>,
    },
    SetSecret {
        secret_ref: String,
        value: String,
    },
    DeleteSecret {
        secret_ref: String,
    },
    ConnectorStatus {
        #[serde(default)]
        bot_id: Option<BotId>,
    },
    ReloadConnectors {
        #[serde(default)]
        bot_id: Option<BotId>,
    },
    ListAccessRequests {
        #[serde(default)]
        bot_id: Option<BotId>,
    },
    DecideAccessRequest {
        token: String,
        approve: bool,
    },
    StartGoogleOAuth {
        bot_id: BotId,
    },
    TriggerSyncNow {
        bot_id: BotId,
        #[serde(default)]
        source: Option<ExternalSource>,
    },
    ToolRelayStatus,
    ExportBotZip {
        bot_id: BotId,
        options: BotPackageExportOptions,
    },
    ImportBotZip {
        #[serde(deserialize_with = "rpc_zip_bytes")]
        zip_bytes: Vec<u8>,
        #[serde(default)]
        name_override: Option<String>,
        #[serde(default)]
        agent_override: Option<String>,
    },
    ImportExternalBots {
        #[serde(default)]
        source: Option<ExternalBotSourceApp>,
        #[serde(default)]
        path: Option<String>,
        dry_run: bool,
    },
    CreateBotV2(Box<CreateBotV2Params>),
    UpdateBotExtras(Box<UpdateBotExtrasParams>),
    ImportBotZipV2 {
        #[serde(deserialize_with = "rpc_zip_bytes")]
        zip_bytes: Vec<u8>,
        #[serde(default)]
        name_override: Option<String>,
        #[serde(default)]
        slug_override: Option<BotSlug>,
        #[serde(default)]
        agent_override: Option<String>,
    },
    UploadBotAvatar {
        bot_id: BotId,
        #[serde(deserialize_with = "rpc_avatar_bytes")]
        png_bytes: Vec<u8>,
    },
    GetBotAvatar {
        bot_id: BotId,
    },
    ListItemsPage {
        #[serde(default)]
        bot_id: Option<BotId>,
        include_closed: bool,
        include_snoozed: bool,
        #[serde(default)]
        limit: Option<u32>,
        #[serde(default)]
        cursor: Option<String>,
    },
    GetBotItem {
        item_id: String,
    },
    AnswerBotItem {
        item_id: String,
        #[serde(default)]
        answer_text: Option<String>,
        #[serde(default)]
        option_index: Option<u32>,
        #[serde(default)]
        decision_id: Option<String>,
        #[serde(default)]
        request_id: Option<String>,
    },
    MarkBotItemsOpened {
        bot_id: BotId,
        #[serde(default)]
        up_to_event_id: Option<String>,
    },
    GetMemoryHistory {
        bot_id: BotId,
        #[serde(default)]
        limit: Option<u32>,
    },
    EditMemoryFact {
        bot_id: BotId,
        old_fact: String,
        new_fact: String,
    },
    UndoMemoryChange {
        bot_id: BotId,
        entry_id: String,
    },
    GetMemoryTidyStatus {
        bot_id: BotId,
    },
    UndoMemoryTidy {
        bot_id: BotId,
        #[serde(default)]
        tidy_id: Option<String>,
    },
    ListMemoryTopics {
        bot_id: BotId,
    },
    GetMemoryTopic {
        bot_id: BotId,
        topic: String,
    },
    SetMemoryTopic {
        bot_id: BotId,
        topic: String,
        content: String,
    },
    ListSuggestions {
        #[serde(default)]
        bot_id: Option<BotId>,
        include_dismissed: bool,
    },
    DismissSuggestion {
        bot_id: BotId,
        suggestion_id: String,
    },
    StartSuggestion {
        bot_id: BotId,
        suggestion_id: String,
    },
    MarkUpNextSeen {
        #[serde(default)]
        bot_id: Option<BotId>,
    },
    ListBotSessions {
        #[serde(default)]
        bot_id: Option<BotId>,
    },
    ResetBotChat {
        bot_id: BotId,
        #[serde(default)]
        session_id: Option<SessionId>,
    },
    StopBotSession {
        bot_id: BotId,
        session_id: SessionId,
    },
    RetryBotKickoff {
        bot_id: BotId,
    },
    TakeOverWorkspace {
        bot_id: BotId,
        session_id: SessionId,
    },
    SendBotRunAgain {
        bot_id: BotId,
        session_id: SessionId,
    },
    UpdateGroup {
        group_id: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        bot_ids: Option<Vec<BotId>>,
    },
    DeleteGroup {
        group_id: String,
    },
    ReorderGroups {
        group_ids: Vec<String>,
    },
    NewGroupThread {
        group_id: String,
        #[serde(default)]
        title: Option<String>,
    },
    ReadGroup {
        group_id: String,
        #[serde(default)]
        thread_id: Option<String>,
        #[serde(default)]
        limit: Option<u32>,
    },
    SendGroupMessage {
        group_id: String,
        #[serde(default)]
        thread_id: Option<String>,
        sender: String,
        text: String,
        #[serde(default)]
        reply_mode: Option<BotGroupReplyMode>,
    },
    StopGroup {
        group_id: String,
        #[serde(default)]
        thread_id: Option<String>,
    },
    TestConnector {
        bot_id: BotId,
        source: ExternalSource,
    },
    RedeemPairingCode {
        code: String,
    },
    StartMcpOAuth {
        bot_id: BotId,
        tool_id: String,
    },
    McpOAuthStatus {
        bot_id: BotId,
        tool_id: String,
    },
    CancelMcpOAuth {
        bot_id: BotId,
        tool_id: String,
    },
    ListComposioConnections {
        bot_id: BotId,
    },
    StartComposioConnect {
        bot_id: BotId,
        app_id: String,
    },
    DisconnectComposioAccount {
        bot_id: BotId,
        connection_id: String,
    },
    SetDefaultTrackerBot {
        source: ExternalSource,
        #[serde(default)]
        bot_id: Option<BotId>,
    },
    GetDefaultTrackerBots,
    /// Models a new bot on this computer can launch `agent_id` with, from the same source the
    /// chat composer's model picker uses.
    ListAgentModels {
        agent_id: String,
    },
    /// When the bot's automations ran last and run next, for its Home (Orca's Automations card
    /// and the header's "Idle · next 8:00 PM · Look around").
    GetBotUpcoming {
        bot_id: BotId,
    },
    /// Runs one of the bot's schedules now, as its cron would.
    RunScheduleNow {
        bot_id: BotId,
        schedule_id: String,
    },
    /// Settings › Items, Look around and Memory upkeep presets (Orca's `itemsStale`, `every`).
    GetBotSettingsExtras {
        bot_id: BotId,
    },
    /// Changes only the fields that are `Some`; answers with the bot's extras after it.
    UpdateBotSettingsExtras {
        bot_id: BotId,
        #[serde(default)]
        items_stale: Option<BotItemsStale>,
        #[serde(default)]
        look_around_every: Option<LookAroundEvery>,
        #[serde(default)]
        tidy_every: Option<TidyEvery>,
    },
    /// Settings › Who can ask: takes one person off the bot; people join only by an approved
    /// access request. Answers with the bot.
    RemoveBotMember {
        bot_id: BotId,
        member: BotMember,
    },
    /// A bot proposes a new bot (Orca `bots.createOffer`): its chat shows a card, and nothing is
    /// created until the owner presses Create bot.
    OfferBot {
        bot_id: BotId,
        name: String,
        purpose: String,
    },
    /// The bot's proposals, newest last (its chat's create offer cards).
    ListBotOffers {
        bot_id: BotId,
    },
    /// The owner answered a proposal: `created` names the bot made from it, `None` is Not now.
    ResolveBotOffer {
        offer_id: String,
        #[serde(default)]
        created: Option<BotId>,
    },
    /// Lists external bot source paths already imported into active Krill bots.
    ListImportedSources,
    /// Imports a single discovered external candidate even if an earlier bot came from the same
    /// folder, applying the owner's chosen name, mascot/color, and agent settings.
    ImportExternalBotCopy {
        source: Option<ExternalBotSourceApp>,
        path: String,
        params: Box<CreateBotV2Params>,
    },
    /// Lists multi-bot groups with reply audience, threads, latest message, and active turns.
    ListGroupSummaries,
    /// Reads a paginated multi-bot group room page with active turns and persisted reply audience.
    ReadGroupRoom {
        group_id: String,
        #[serde(default)]
        thread_id: Option<String>,
        #[serde(default)]
        before_message_id: Option<String>,
        #[serde(default)]
        limit: Option<u32>,
    },
    /// Updates the default reply audience for a group chat room.
    SetGroupReplyAudience {
        group_id: String,
        audience: BotGroupReplyAudience,
    },
    /// Posts a message to a group room using an explicit [`BotGroupReplyAudience`].
    SendGroupMessageWithAudience {
        group_id: String,
        #[serde(default)]
        thread_id: Option<String>,
        sender: String,
        text: String,
        audience: BotGroupReplyAudience,
    },
    /// Stops either one member bot or all active bots in a group thread.
    StopGroupMember {
        group_id: String,
        #[serde(default)]
        thread_id: Option<String>,
        #[serde(default)]
        bot_id: Option<BotId>,
    },
    /// Wraps a bot RPC request with client capability strings (e.g. `bots.item-waiting.v1`)
    /// so the daemon can preserve or downgrade newer item states cleanly.
    /// Maximum nesting depth is 1; nested `WithCapabilities` wrappers are rejected on decode.
    WithCapabilities {
        #[serde(default, deserialize_with = "rpc_capabilities")]
        capabilities: Vec<String>,
        #[serde(deserialize_with = "rpc_inner_request")]
        request: Box<BotRpcRequest>,
    },
    /// Clears the active (or specified) group chat thread by starting a fresh thread and
    /// recycling member sessions bound to the cleared thread (`/clear` in Group Chat).
    ClearGroupThread {
        group_id: String,
        #[serde(default)]
        thread_id: Option<String>,
    },
    /// Answers a bot item with extended options (`skip_remaining: true` for `"Send anyway"`
    /// on multi-question items so remaining questions are skipped, status transitions to
    /// `Working`, and the bot wakes immediately). Appended at end for N-1 postcard safety.
    AnswerBotItemWithOptions {
        item_id: String,
        #[serde(default)]
        answer_text: Option<String>,
        #[serde(default)]
        option_index: Option<u32>,
        #[serde(default)]
        decision_id: Option<String>,
        #[serde(default)]
        request_id: Option<String>,
        #[serde(default)]
        skip_remaining: bool,
    },
    /// Delivers an owner chat prompt to a bot session through the serialized
    /// readiness-gated bot delivery pipeline (`DAEMON-2`), awaiting startup readiness,
    /// checking startup failures, and recording owner turn state + chat fallback history.
    /// Appended at end for N-1 postcard safety.
    SendBotChatPrompt {
        bot_id: BotId,
        session_id: SessionId,
        prompt: String,
    },
    /// Renames a non-home bot chat session (`label_source = User`).
    /// Appended at end for N-1 postcard safety.
    RenameBotChat {
        bot_id: BotId,
        session_id: SessionId,
        title: String,
    },
    /// Regenerates a non-home bot chat's title from its first user prompt.
    /// Appended at end for N-1 postcard safety.
    RegenerateBotChatTitle {
        bot_id: BotId,
        session_id: SessionId,
    },
    /// Lists a bot's recent chats active in the last 48 hours (newest first, max 10),
    /// optionally excluding the caller's own session. Appended at end for N-1 postcard safety.
    ListBotRecentChats {
        bot_id: BotId,
        #[serde(default)]
        exclude_session_id: Option<SessionId>,
    },
    /// Persists a proactive Up Next suggestion created by a bot (`FLOW-7`).
    /// Appended at end for N-1 postcard safety.
    CreateSuggestion {
        bot_id: BotId,
        title: String,
        why: String,
        ask: String,
        #[serde(default)]
        link: Option<String>,
    },
    /// Deprecated/removed in Orca parity: kept solely to preserve N-1 postcard enum tags (tag 103).
    SendBotParallelTurn {
        bot_id: BotId,
        home_session_id: SessionId,
        prompt: String,
    },
    /// Deprecated/removed in Orca parity: kept solely to preserve N-1 postcard enum tags (tag 104).
    ListBotParallelTurns {
        bot_id: BotId,
        #[serde(default)]
        home_session_id: Option<SessionId>,
        #[serde(default)]
        include_finished: bool,
    },
    /// Deprecated/removed in Orca parity: kept solely to preserve N-1 postcard enum tags (tag 105).
    CancelBotParallelTurn {
        bot_id: BotId,
        turn_id: String,
    },
    /// Deprecated/removed in Orca parity: kept solely to preserve N-1 postcard enum tags (tag 106).
    SendBotParallelTurnFollowUp {
        bot_id: BotId,
        turn_id: String,
        prompt: String,
    },
    /// Deprecated/removed in Orca parity: kept solely to preserve N-1 postcard enum tags (tag 107).
    UpdateBotWorkerConfig {
        bot_id: BotId,
        #[serde(default)]
        worker_model: Option<String>,
        #[serde(default)]
        clear_worker_model: bool,
        #[serde(default)]
        worker_effort: Option<String>,
        #[serde(default)]
        clear_worker_effort: bool,
        #[serde(default)]
        parallel_turns_enabled: Option<bool>,
    },
    /// Lists event-triggered automation rules configured in `<bot>/events.json` (tag 108).
    GetBotEvents {
        bot_id: BotId,
    },
    /// Lists sidebar bot folders in persisted order (tag 109).
    ListBotFolders,
    /// Creates a new sidebar bot folder (tag 110, owner-only).
    CreateBotFolder {
        name: String,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        bot_ids: Vec<BotId>,
        #[serde(default)]
        group_ids: Vec<String>,
    },
    /// Updates an existing sidebar bot folder (tag 111, owner-only).
    UpdateBotFolder {
        folder_id: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        color: FieldPatch<String>,
        #[serde(default)]
        collapsed: Option<bool>,
        #[serde(default)]
        bot_ids: Option<Vec<BotId>>,
        #[serde(default)]
        group_ids: Option<Vec<String>>,
    },
    /// Deletes a sidebar bot folder without deleting its bots or groups (tag 112, owner-only).
    DeleteBotFolder {
        folder_id: String,
    },
    /// Reorders sidebar bot folders according to `folder_ids` (tag 113, owner-only).
    ReorderBotFolders {
        folder_ids: Vec<String>,
    },
    /// Gracefully restarts a bot session (or Home session when `session_id` is `None`),
    /// preserving conversation history via `--resume` and applying the bot's latest config
    /// (tag 114, owner-only).
    RestartBotSession {
        bot_id: BotId,
        #[serde(default)]
        session_id: Option<SessionId>,
    },
    /// Switches the agent/provider (and optional model/effort/permission) of a bot session in
    /// place, staging the switch while a turn is running (tag 115, owner-only).
    SwitchBotSessionAgent {
        bot_id: BotId,
        session_id: SessionId,
        target_agent_id: String,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        effort: Option<String>,
        #[serde(default)]
        permission_mode: Option<crate::agent::Permission>,
    },
    /// Inserts a `/clear` context boundary divider into a bot chat session without deleting
    /// visible history and parks the session at rest (tag 116, owner-only).
    ClearBotChat {
        bot_id: BotId,
        session_id: SessionId,
    },
    /// Transitions a structured/at-rest bot session into a live `krill-holder` PTY under the
    /// exact same `SessionId` (tag 117, owner-only).
    TakeoverBotTerminal {
        bot_id: BotId,
        session_id: SessionId,
        #[serde(default)]
        force: bool,
    },
    /// Reads the live runtime/streaming/staged-switch/pending-prompt state of a bot chat session
    /// (tag 118, read-only).
    GetBotChatState {
        bot_id: BotId,
        session_id: SessionId,
    },
    /// Responds to an active structured permission or question prompt request on a bot session
    /// (tag 119, owner-only).
    RespondBotStructuredPrompt {
        bot_id: BotId,
        session_id: SessionId,
        request_id: String,
        approved: bool,
        #[serde(default)]
        answer_text: Option<String>,
        #[serde(default)]
        selected_options: Vec<String>,
    },
    /// Interrupts an in-flight structured turn on a bot session (tag 120, owner-only).
    InterruptBotTurn {
        bot_id: BotId,
        session_id: SessionId,
    },
    /// Inspects the workroom attached to a bot item: linked worker dispatch and merge-base
    /// numstat changes (tag 121, read-only).
    GetBotItemWorkroom {
        item_id: String,
    },
    /// Persists an owner follow-up comment on an item (refusing paused bots beforehand) and
    /// routes it via single `MessageType::Status` orchestration mail or bot Home
    /// (tag 122, owner-only).
    FollowUpBotItem {
        item_id: String,
        text: String,
        #[serde(default)]
        request_id: Option<String>,
    },
    /// Safely stops the active orchestration worker linked to a bot item following CLI
    /// `stop_dispatch` rules (refuses borrowed sessions, archives output, closes owned session
    /// before mutating dispatch state) (tag 123, owner-only).
    StopBotItemWorker {
        item_id: String,
        #[serde(default)]
        request_id: Option<String>,
    },
    /// Corrects where the turn router placed a message: folds a parallel task into another task
    /// or splits a message off into its own parallel task (tag 124, owner-only).
    RerouteBotItem {
        item_id: String,
        mode: BotItemRerouteMode,
        /// Merge target; the bot Home chat when omitted.
        #[serde(default)]
        target_item_id: Option<String>,
        #[serde(default)]
        request_id: Option<String>,
    },
    /// Cancels a single queued follow-up prompt waiting behind the active turn on a bot session
    /// (tag 125, owner-only). Matches `prompt.trim()` and removes at most one queued entry.
    CancelQueuedBotPrompt {
        bot_id: BotId,
        session_id: SessionId,
        prompt: String,
    },
    /// Promotes a single queued follow-up prompt waiting behind the active turn on a bot session
    /// into its own parallel work immediately, bypassing same-folder write serialization
    /// (tag 126, owner-only). Matches `prompt.trim()` and removes at most one queued entry.
    PromoteQueuedBotPrompt {
        bot_id: BotId,
        session_id: SessionId,
        prompt: String,
    },
    /// Delegates a task to another bot through its parallel placement router when structured
    /// (tag 127, orchestrator bot or owner).
    DelegateBotTask {
        #[serde(default)]
        from_bot_id: Option<BotId>,
        #[serde(default)]
        from_session_id: Option<SessionId>,
        to_bot: String,
        #[serde(default)]
        title: Option<String>,
        prompt: String,
    },
    /// Lists persisted bot-to-bot delegations (tag 128, read-only for orchestrator bot or owner).
    ListBotDelegations {
        #[serde(default)]
        bot_id: Option<BotId>,
        #[serde(default)]
        active_only: bool,
        #[serde(default)]
        limit: Option<u32>,
    },
    /// Fetches a single bot-to-bot delegation by ID (tag 129, read-only for orchestrator bot or owner).
    GetBotDelegation {
        delegation_id: String,
    },
    /// Reads bounded recent messages from a bot chat session (tag 130, read-only for orchestrator bot or owner).
    ReadBotChat {
        bot_id: BotId,
        #[serde(default)]
        session_id: Option<SessionId>,
        #[serde(default)]
        limit: Option<u32>,
    },
}

impl BotRpcRequest {
    /// Returns `true` for read-only requests safe for `Role::Observer` clients.
    #[must_use]
    pub fn is_read_only(&self) -> bool {
        let mut current = self;
        while let Self::WithCapabilities { request, .. } = current {
            current = request;
        }
        matches!(
            current,
            Self::ListBots
                | Self::GetBot { .. }
                | Self::GetSoul { .. }
                | Self::GetMemory { .. }
                | Self::ListItems { .. }
                | Self::ListGroups
                | Self::ConnectorStatus { .. }
                | Self::ToolRelayStatus
                | Self::ImportExternalBots { dry_run: true, .. }
                | Self::GetBotAvatar { .. }
                | Self::ListItemsPage { .. }
                | Self::GetBotItem { .. }
                | Self::GetMemoryHistory { .. }
                | Self::GetMemoryTidyStatus { .. }
                | Self::ListMemoryTopics { .. }
                | Self::GetMemoryTopic { .. }
                | Self::ListSuggestions { .. }
                | Self::ListBotSessions { .. }
                | Self::ReadGroup { .. }
                | Self::McpOAuthStatus { .. }
                | Self::ListComposioConnections { .. }
                | Self::GetDefaultTrackerBots
                | Self::ListAgentModels { .. }
                | Self::GetBotUpcoming { .. }
                | Self::GetBotSettingsExtras { .. }
                | Self::ListBotOffers { .. }
                | Self::ListImportedSources
                | Self::ListGroupSummaries
                | Self::ReadGroupRoom { .. }
                | Self::ListBotRecentChats { .. }
                | Self::ListBotParallelTurns { .. }
                | Self::GetBotEvents { .. }
                | Self::ListBotFolders
                | Self::GetBotChatState { .. }
                | Self::GetBotItemWorkroom { .. }
                | Self::ListBotDelegations { .. }
                | Self::GetBotDelegation { .. }
                | Self::ReadBotChat { .. }
        )
    }
}

impl fmt::Debug for BotRpcRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ListBots => f.write_str("ListBots"),
            Self::GetBot { bot_id } => f.debug_struct("GetBot").field("bot_id", bot_id).finish(),
            Self::CreateBot(p) => f.debug_tuple("CreateBot").field(p).finish(),
            Self::UpdateBot(p) => f.debug_tuple("UpdateBot").field(p).finish(),
            Self::DeleteBot {
                bot_id,
                delete_home,
            } => f
                .debug_struct("DeleteBot")
                .field("bot_id", bot_id)
                .field("delete_home", delete_home)
                .finish(),
            Self::StartBotSession { bot_id, cwd, .. } => f
                .debug_struct("StartBotSession")
                .field("bot_id", bot_id)
                .field("cwd", cwd)
                .finish_non_exhaustive(),
            Self::GetSoul { bot_id } => f.debug_struct("GetSoul").field("bot_id", bot_id).finish(),
            Self::SetSoul { bot_id, content } => f
                .debug_struct("SetSoul")
                .field("bot_id", bot_id)
                .field("bytes", &content.len())
                .finish(),
            Self::GetMemory { bot_id } => {
                f.debug_struct("GetMemory").field("bot_id", bot_id).finish()
            }
            Self::UpdateMemory {
                bot_id,
                content,
                allow_deletions,
            } => f
                .debug_struct("UpdateMemory")
                .field("bot_id", bot_id)
                .field("bytes", &content.len())
                .field("allow_deletions", allow_deletions)
                .finish(),
            Self::ForgetMemoryFact { bot_id, .. } => f
                .debug_struct("ForgetMemoryFact")
                .field("bot_id", bot_id)
                .finish_non_exhaustive(),
            Self::RunMemoryTidy { bot_id } => f
                .debug_struct("RunMemoryTidy")
                .field("bot_id", bot_id)
                .finish(),
            Self::RunLookAround { bot_id } => f
                .debug_struct("RunLookAround")
                .field("bot_id", bot_id)
                .finish(),
            Self::ListItems {
                bot_id,
                include_closed,
            } => f
                .debug_struct("ListItems")
                .field("bot_id", bot_id)
                .field("include_closed", include_closed)
                .finish(),
            Self::CreateItem(p) => f.debug_tuple("CreateItem").field(p).finish(),
            Self::UpdateItem(p) => f.debug_tuple("UpdateItem").field(p).finish(),
            Self::AddItemComment {
                item_id, author, ..
            } => f
                .debug_struct("AddItemComment")
                .field("item_id", item_id)
                .field("author", author)
                .finish_non_exhaustive(),
            Self::AddItemLink { item_id, link } => f
                .debug_struct("AddItemLink")
                .field("item_id", item_id)
                .field("link", link)
                .finish(),
            Self::ListGroups => f.write_str("ListGroups"),
            Self::CreateGroup { name, bot_ids, .. } => f
                .debug_struct("CreateGroup")
                .field("name", name)
                .field("bot_ids", bot_ids)
                .finish_non_exhaustive(),
            Self::SendBotMail {
                from,
                to_bot,
                subject,
                ..
            } => f
                .debug_struct("SendBotMail")
                .field("from", from)
                .field("to_bot", to_bot)
                .field("subject", subject)
                .finish_non_exhaustive(),
            Self::PostBotReply {
                bot_id,
                link_id,
                files,
                reaction,
                ..
            } => f
                .debug_struct("PostBotReply")
                .field("bot_id", bot_id)
                .field("link_id", link_id)
                .field("files", &files.len())
                .field("reaction", reaction)
                .finish_non_exhaustive(),
            Self::SetConnectorConfig { bot_id, connectors } => f
                .debug_struct("SetConnectorConfig")
                .field("bot_id", bot_id)
                .field("connectors", connectors)
                .finish(),
            // Never print secret values in Debug logs.
            Self::SetSecret { secret_ref, .. } => f
                .debug_struct("SetSecret")
                .field("secret_ref", secret_ref)
                .field("value", &"<redacted>")
                .finish(),
            Self::DeleteSecret { secret_ref } => f
                .debug_struct("DeleteSecret")
                .field("secret_ref", secret_ref)
                .finish(),
            Self::ConnectorStatus { bot_id } => f
                .debug_struct("ConnectorStatus")
                .field("bot_id", bot_id)
                .finish(),
            Self::ReloadConnectors { bot_id } => f
                .debug_struct("ReloadConnectors")
                .field("bot_id", bot_id)
                .finish(),
            Self::ListAccessRequests { bot_id } => f
                .debug_struct("ListAccessRequests")
                .field("bot_id", bot_id)
                .finish(),
            Self::DecideAccessRequest { approve, .. } => f
                .debug_struct("DecideAccessRequest")
                .field("token", &"<redacted>")
                .field("approve", approve)
                .finish(),
            Self::StartGoogleOAuth { bot_id } => f
                .debug_struct("StartGoogleOAuth")
                .field("bot_id", bot_id)
                .finish(),
            Self::TriggerSyncNow { bot_id, source } => f
                .debug_struct("TriggerSyncNow")
                .field("bot_id", bot_id)
                .field("source", source)
                .finish(),
            Self::ToolRelayStatus => f.write_str("ToolRelayStatus"),
            Self::ExportBotZip { bot_id, options } => f
                .debug_struct("ExportBotZip")
                .field("bot_id", bot_id)
                .field("options", options)
                .finish(),
            Self::ImportBotZip {
                zip_bytes,
                name_override,
                agent_override,
            } => f
                .debug_struct("ImportBotZip")
                .field("zip_bytes", &zip_bytes.len())
                .field("name_override", name_override)
                .field("agent_override", agent_override)
                .finish(),
            Self::ImportExternalBots {
                source,
                path,
                dry_run,
            } => f
                .debug_struct("ImportExternalBots")
                .field("source", source)
                .field("path", path)
                .field("dry_run", dry_run)
                .finish(),
            Self::CreateBotV2(p) => f.debug_tuple("CreateBotV2").field(p).finish(),
            Self::UpdateBotExtras(p) => f.debug_tuple("UpdateBotExtras").field(p).finish(),
            Self::ImportBotZipV2 {
                zip_bytes,
                name_override,
                slug_override,
                agent_override,
            } => f
                .debug_struct("ImportBotZipV2")
                .field("zip_bytes", &zip_bytes.len())
                .field("name_override", name_override)
                .field("slug_override", slug_override)
                .field("agent_override", agent_override)
                .finish(),
            Self::UploadBotAvatar { bot_id, png_bytes } => f
                .debug_struct("UploadBotAvatar")
                .field("bot_id", bot_id)
                .field("bytes", &png_bytes.len())
                .finish(),
            Self::GetBotAvatar { bot_id } => f
                .debug_struct("GetBotAvatar")
                .field("bot_id", bot_id)
                .finish(),
            Self::ListItemsPage {
                bot_id,
                include_closed,
                include_snoozed,
                limit,
                cursor,
            } => f
                .debug_struct("ListItemsPage")
                .field("bot_id", bot_id)
                .field("include_closed", include_closed)
                .field("include_snoozed", include_snoozed)
                .field("limit", limit)
                .field("cursor", cursor)
                .finish(),
            Self::GetBotItem { item_id } => f
                .debug_struct("GetBotItem")
                .field("item_id", item_id)
                .finish(),
            Self::AnswerBotItem {
                item_id,
                option_index,
                decision_id,
                request_id,
                ..
            } => f
                .debug_struct("AnswerBotItem")
                .field("item_id", item_id)
                .field("option_index", option_index)
                .field("decision_id", decision_id)
                .field("request_id", request_id)
                .finish_non_exhaustive(),
            Self::MarkBotItemsOpened {
                bot_id,
                up_to_event_id,
            } => f
                .debug_struct("MarkBotItemsOpened")
                .field("bot_id", bot_id)
                .field("up_to_event_id", up_to_event_id)
                .finish(),
            Self::GetMemoryHistory { bot_id, limit } => f
                .debug_struct("GetMemoryHistory")
                .field("bot_id", bot_id)
                .field("limit", limit)
                .finish(),
            Self::EditMemoryFact { bot_id, .. } => f
                .debug_struct("EditMemoryFact")
                .field("bot_id", bot_id)
                .finish_non_exhaustive(),
            Self::UndoMemoryChange { bot_id, entry_id } => f
                .debug_struct("UndoMemoryChange")
                .field("bot_id", bot_id)
                .field("entry_id", entry_id)
                .finish(),
            Self::GetMemoryTidyStatus { bot_id } => f
                .debug_struct("GetMemoryTidyStatus")
                .field("bot_id", bot_id)
                .finish(),
            Self::UndoMemoryTidy { bot_id, tidy_id } => f
                .debug_struct("UndoMemoryTidy")
                .field("bot_id", bot_id)
                .field("tidy_id", tidy_id)
                .finish(),
            Self::ListMemoryTopics { bot_id } => f
                .debug_struct("ListMemoryTopics")
                .field("bot_id", bot_id)
                .finish(),
            Self::GetMemoryTopic { bot_id, topic } => f
                .debug_struct("GetMemoryTopic")
                .field("bot_id", bot_id)
                .field("topic", topic)
                .finish(),
            Self::SetMemoryTopic {
                bot_id,
                topic,
                content,
            } => f
                .debug_struct("SetMemoryTopic")
                .field("bot_id", bot_id)
                .field("topic", topic)
                .field("bytes", &content.len())
                .finish(),
            Self::ListSuggestions {
                bot_id,
                include_dismissed,
            } => f
                .debug_struct("ListSuggestions")
                .field("bot_id", bot_id)
                .field("include_dismissed", include_dismissed)
                .finish(),
            Self::DismissSuggestion {
                bot_id,
                suggestion_id,
            } => f
                .debug_struct("DismissSuggestion")
                .field("bot_id", bot_id)
                .field("suggestion_id", suggestion_id)
                .finish(),
            Self::StartSuggestion {
                bot_id,
                suggestion_id,
            } => f
                .debug_struct("StartSuggestion")
                .field("bot_id", bot_id)
                .field("suggestion_id", suggestion_id)
                .finish(),
            Self::MarkUpNextSeen { bot_id } => f
                .debug_struct("MarkUpNextSeen")
                .field("bot_id", bot_id)
                .finish(),
            Self::ListBotSessions { bot_id } => f
                .debug_struct("ListBotSessions")
                .field("bot_id", bot_id)
                .finish(),
            Self::ResetBotChat { bot_id, session_id } => f
                .debug_struct("ResetBotChat")
                .field("bot_id", bot_id)
                .field("session_id", session_id)
                .finish(),
            Self::StopBotSession { bot_id, session_id } => f
                .debug_struct("StopBotSession")
                .field("bot_id", bot_id)
                .field("session_id", session_id)
                .finish(),
            Self::RetryBotKickoff { bot_id } => f
                .debug_struct("RetryBotKickoff")
                .field("bot_id", bot_id)
                .finish(),
            Self::TakeOverWorkspace { bot_id, session_id } => f
                .debug_struct("TakeOverWorkspace")
                .field("bot_id", bot_id)
                .field("session_id", session_id)
                .finish(),
            Self::SendBotRunAgain { bot_id, session_id } => f
                .debug_struct("SendBotRunAgain")
                .field("bot_id", bot_id)
                .field("session_id", session_id)
                .finish(),
            Self::UpdateGroup {
                group_id,
                name,
                bot_ids,
                ..
            } => f
                .debug_struct("UpdateGroup")
                .field("group_id", group_id)
                .field("name", name)
                .field("bot_ids", bot_ids)
                .finish_non_exhaustive(),
            Self::DeleteGroup { group_id } => f
                .debug_struct("DeleteGroup")
                .field("group_id", group_id)
                .finish(),
            Self::ReorderGroups { group_ids } => f
                .debug_struct("ReorderGroups")
                .field("group_ids", group_ids)
                .finish(),
            Self::NewGroupThread { group_id, title } => f
                .debug_struct("NewGroupThread")
                .field("group_id", group_id)
                .field("title", title)
                .finish(),
            Self::ReadGroup {
                group_id,
                thread_id,
                limit,
            } => f
                .debug_struct("ReadGroup")
                .field("group_id", group_id)
                .field("thread_id", thread_id)
                .field("limit", limit)
                .finish(),
            Self::SendGroupMessage {
                group_id,
                thread_id,
                sender,
                reply_mode,
                ..
            } => f
                .debug_struct("SendGroupMessage")
                .field("group_id", group_id)
                .field("thread_id", thread_id)
                .field("sender", sender)
                .field("reply_mode", reply_mode)
                .finish_non_exhaustive(),
            Self::StopGroup {
                group_id,
                thread_id,
            } => f
                .debug_struct("StopGroup")
                .field("group_id", group_id)
                .field("thread_id", thread_id)
                .finish(),
            Self::TestConnector { bot_id, source } => f
                .debug_struct("TestConnector")
                .field("bot_id", bot_id)
                .field("source", source)
                .finish(),
            // Never print secret pairing codes in Debug logs.
            Self::RedeemPairingCode { .. } => f
                .debug_struct("RedeemPairingCode")
                .field("code", &"<redacted>")
                .finish(),
            Self::StartMcpOAuth { bot_id, tool_id } => f
                .debug_struct("StartMcpOAuth")
                .field("bot_id", bot_id)
                .field("tool_id", tool_id)
                .finish(),
            Self::McpOAuthStatus { bot_id, tool_id } => f
                .debug_struct("McpOAuthStatus")
                .field("bot_id", bot_id)
                .field("tool_id", tool_id)
                .finish(),
            Self::CancelMcpOAuth { bot_id, tool_id } => f
                .debug_struct("CancelMcpOAuth")
                .field("bot_id", bot_id)
                .field("tool_id", tool_id)
                .finish(),
            Self::ListComposioConnections { bot_id } => f
                .debug_struct("ListComposioConnections")
                .field("bot_id", bot_id)
                .finish(),
            Self::StartComposioConnect { bot_id, app_id } => f
                .debug_struct("StartComposioConnect")
                .field("bot_id", bot_id)
                .field("app_id", app_id)
                .finish(),
            Self::DisconnectComposioAccount {
                bot_id,
                connection_id,
            } => f
                .debug_struct("DisconnectComposioAccount")
                .field("bot_id", bot_id)
                .field("connection_id", connection_id)
                .finish(),
            Self::SetDefaultTrackerBot { source, bot_id } => f
                .debug_struct("SetDefaultTrackerBot")
                .field("source", source)
                .field("bot_id", bot_id)
                .finish(),
            Self::GetDefaultTrackerBots => f.write_str("GetDefaultTrackerBots"),
            Self::ListAgentModels { agent_id } => f
                .debug_struct("ListAgentModels")
                .field("agent_id", agent_id)
                .finish(),
            Self::GetBotUpcoming { bot_id } => f
                .debug_struct("GetBotUpcoming")
                .field("bot_id", bot_id)
                .finish(),
            Self::RunScheduleNow {
                bot_id,
                schedule_id,
            } => f
                .debug_struct("RunScheduleNow")
                .field("bot_id", bot_id)
                .field("schedule_id", schedule_id)
                .finish(),
            Self::GetBotSettingsExtras { bot_id } => f
                .debug_struct("GetBotSettingsExtras")
                .field("bot_id", bot_id)
                .finish(),
            Self::UpdateBotSettingsExtras {
                bot_id,
                items_stale,
                look_around_every,
                tidy_every,
            } => f
                .debug_struct("UpdateBotSettingsExtras")
                .field("bot_id", bot_id)
                .field("items_stale", items_stale)
                .field("look_around_every", look_around_every)
                .field("tidy_every", tidy_every)
                .finish(),
            Self::RemoveBotMember { bot_id, member } => f
                .debug_struct("RemoveBotMember")
                .field("bot_id", bot_id)
                .field("member", &member.id)
                .finish(),
            Self::OfferBot {
                bot_id,
                name,
                purpose,
            } => f
                .debug_struct("OfferBot")
                .field("bot_id", bot_id)
                .field("name", name)
                .field("purpose_bytes", &purpose.len())
                .finish(),
            Self::ListBotOffers { bot_id } => f
                .debug_struct("ListBotOffers")
                .field("bot_id", bot_id)
                .finish(),
            Self::ResolveBotOffer { offer_id, created } => f
                .debug_struct("ResolveBotOffer")
                .field("offer_id", offer_id)
                .field("created", created)
                .finish(),
            Self::ListImportedSources => f.write_str("ListImportedSources"),
            Self::ImportExternalBotCopy {
                source,
                path,
                params,
            } => f
                .debug_struct("ImportExternalBotCopy")
                .field("source", source)
                .field("path", path)
                .field("name", &params.base.name)
                .finish(),
            Self::ListGroupSummaries => f.write_str("ListGroupSummaries"),
            Self::ReadGroupRoom {
                group_id,
                thread_id,
                before_message_id,
                limit,
            } => f
                .debug_struct("ReadGroupRoom")
                .field("group_id", group_id)
                .field("thread_id", thread_id)
                .field("before_message_id", before_message_id)
                .field("limit", limit)
                .finish(),
            Self::SetGroupReplyAudience { group_id, audience } => f
                .debug_struct("SetGroupReplyAudience")
                .field("group_id", group_id)
                .field("audience", audience)
                .finish(),
            Self::SendGroupMessageWithAudience {
                group_id,
                thread_id,
                sender,
                audience,
                ..
            } => f
                .debug_struct("SendGroupMessageWithAudience")
                .field("group_id", group_id)
                .field("thread_id", thread_id)
                .field("sender", sender)
                .field("audience", audience)
                .finish_non_exhaustive(),
            Self::StopGroupMember {
                group_id,
                thread_id,
                bot_id,
            } => f
                .debug_struct("StopGroupMember")
                .field("group_id", group_id)
                .field("thread_id", thread_id)
                .field("bot_id", bot_id)
                .finish(),
            Self::WithCapabilities {
                capabilities,
                request,
            } => f
                .debug_struct("WithCapabilities")
                .field("capabilities", capabilities)
                .field("request", request)
                .finish(),
            Self::ClearGroupThread {
                group_id,
                thread_id,
            } => f
                .debug_struct("ClearGroupThread")
                .field("group_id", group_id)
                .field("thread_id", thread_id)
                .finish(),
            Self::AnswerBotItemWithOptions {
                item_id,
                option_index,
                decision_id,
                request_id,
                skip_remaining,
                ..
            } => f
                .debug_struct("AnswerBotItemWithOptions")
                .field("item_id", item_id)
                .field("option_index", option_index)
                .field("decision_id", decision_id)
                .field("request_id", request_id)
                .field("skip_remaining", skip_remaining)
                .finish_non_exhaustive(),
            Self::SendBotChatPrompt {
                bot_id,
                session_id,
                prompt,
            } => f
                .debug_struct("SendBotChatPrompt")
                .field("bot_id", bot_id)
                .field("session_id", session_id)
                .field("prompt_bytes", &prompt.len())
                .finish(),
            Self::RenameBotChat {
                bot_id,
                session_id,
                title,
            } => f
                .debug_struct("RenameBotChat")
                .field("bot_id", bot_id)
                .field("session_id", session_id)
                .field("title_bytes", &title.len())
                .finish(),
            Self::RegenerateBotChatTitle { bot_id, session_id } => f
                .debug_struct("RegenerateBotChatTitle")
                .field("bot_id", bot_id)
                .field("session_id", session_id)
                .finish(),
            Self::ListBotRecentChats {
                bot_id,
                exclude_session_id,
            } => f
                .debug_struct("ListBotRecentChats")
                .field("bot_id", bot_id)
                .field("exclude_session_id", exclude_session_id)
                .finish(),
            Self::CreateSuggestion {
                bot_id,
                title,
                why,
                ask,
                link,
            } => f
                .debug_struct("CreateSuggestion")
                .field("bot_id", bot_id)
                .field("title", title)
                .field("why", why)
                .field("ask", ask)
                .field("link", link)
                .finish(),
            Self::SendBotParallelTurn {
                bot_id,
                home_session_id,
                prompt,
            } => f
                .debug_struct("SendBotParallelTurn")
                .field("bot_id", bot_id)
                .field("home_session_id", home_session_id)
                .field("prompt_bytes", &prompt.len())
                .finish(),
            Self::ListBotParallelTurns {
                bot_id,
                home_session_id,
                include_finished,
            } => f
                .debug_struct("ListBotParallelTurns")
                .field("bot_id", bot_id)
                .field("home_session_id", home_session_id)
                .field("include_finished", include_finished)
                .finish(),
            Self::CancelBotParallelTurn { bot_id, turn_id } => f
                .debug_struct("CancelBotParallelTurn")
                .field("bot_id", bot_id)
                .field("turn_id", turn_id)
                .finish(),
            Self::SendBotParallelTurnFollowUp {
                bot_id,
                turn_id,
                prompt,
            } => f
                .debug_struct("SendBotParallelTurnFollowUp")
                .field("bot_id", bot_id)
                .field("turn_id", turn_id)
                .field("prompt_bytes", &prompt.len())
                .finish(),
            Self::UpdateBotWorkerConfig {
                bot_id,
                worker_model,
                clear_worker_model,
                worker_effort,
                clear_worker_effort,
                parallel_turns_enabled,
            } => f
                .debug_struct("UpdateBotWorkerConfig")
                .field("bot_id", bot_id)
                .field("worker_model", worker_model)
                .field("clear_worker_model", clear_worker_model)
                .field("worker_effort", worker_effort)
                .field("clear_worker_effort", clear_worker_effort)
                .field("parallel_turns_enabled", parallel_turns_enabled)
                .finish(),
            Self::GetBotEvents { bot_id } => f
                .debug_struct("GetBotEvents")
                .field("bot_id", bot_id)
                .finish(),
            Self::ListBotFolders => f.write_str("ListBotFolders"),
            Self::CreateBotFolder {
                name,
                color,
                bot_ids,
                group_ids,
            } => f
                .debug_struct("CreateBotFolder")
                .field("name", name)
                .field("color", color)
                .field("bot_ids", bot_ids)
                .field("group_ids", group_ids)
                .finish(),
            Self::UpdateBotFolder {
                folder_id,
                name,
                color,
                collapsed,
                bot_ids,
                group_ids,
            } => f
                .debug_struct("UpdateBotFolder")
                .field("folder_id", folder_id)
                .field("name", name)
                .field("color", color)
                .field("collapsed", collapsed)
                .field("bot_ids", bot_ids)
                .field("group_ids", group_ids)
                .finish(),
            Self::DeleteBotFolder { folder_id } => f
                .debug_struct("DeleteBotFolder")
                .field("folder_id", folder_id)
                .finish(),
            Self::ReorderBotFolders { folder_ids } => f
                .debug_struct("ReorderBotFolders")
                .field("folder_ids", folder_ids)
                .finish(),
            Self::RestartBotSession { bot_id, session_id } => f
                .debug_struct("RestartBotSession")
                .field("bot_id", bot_id)
                .field("session_id", session_id)
                .finish(),
            Self::SwitchBotSessionAgent {
                bot_id,
                session_id,
                target_agent_id,
                model,
                effort,
                permission_mode,
            } => f
                .debug_struct("SwitchBotSessionAgent")
                .field("bot_id", bot_id)
                .field("session_id", session_id)
                .field("target_agent_id", target_agent_id)
                .field("model", model)
                .field("effort", effort)
                .field("permission_mode", permission_mode)
                .finish(),
            Self::ClearBotChat { bot_id, session_id } => f
                .debug_struct("ClearBotChat")
                .field("bot_id", bot_id)
                .field("session_id", session_id)
                .finish(),
            Self::TakeoverBotTerminal {
                bot_id,
                session_id,
                force,
            } => f
                .debug_struct("TakeoverBotTerminal")
                .field("bot_id", bot_id)
                .field("session_id", session_id)
                .field("force", force)
                .finish(),
            Self::GetBotChatState { bot_id, session_id } => f
                .debug_struct("GetBotChatState")
                .field("bot_id", bot_id)
                .field("session_id", session_id)
                .finish(),
            // Never print user-supplied answer text in Debug logs.
            Self::RespondBotStructuredPrompt {
                bot_id,
                session_id,
                request_id,
                approved,
                selected_options,
                ..
            } => f
                .debug_struct("RespondBotStructuredPrompt")
                .field("bot_id", bot_id)
                .field("session_id", session_id)
                .field("request_id", request_id)
                .field("approved", approved)
                .field("selected_options", &selected_options.len())
                .finish_non_exhaustive(),
            Self::InterruptBotTurn { bot_id, session_id } => f
                .debug_struct("InterruptBotTurn")
                .field("bot_id", bot_id)
                .field("session_id", session_id)
                .finish(),
            Self::GetBotItemWorkroom { item_id } => f
                .debug_struct("GetBotItemWorkroom")
                .field("item_id", item_id)
                .finish(),
            // Never print user-supplied follow-up text in Debug logs.
            Self::FollowUpBotItem {
                item_id,
                request_id,
                ..
            } => f
                .debug_struct("FollowUpBotItem")
                .field("item_id", item_id)
                .field("request_id", request_id)
                .finish_non_exhaustive(),
            Self::StopBotItemWorker {
                item_id,
                request_id,
            } => f
                .debug_struct("StopBotItemWorker")
                .field("item_id", item_id)
                .field("request_id", request_id)
                .finish(),
            Self::RerouteBotItem {
                item_id,
                mode,
                target_item_id,
                request_id,
            } => f
                .debug_struct("RerouteBotItem")
                .field("item_id", item_id)
                .field("mode", mode)
                .field("target_item_id", target_item_id)
                .field("request_id", request_id)
                .finish(),
            Self::CancelQueuedBotPrompt {
                bot_id,
                session_id,
                prompt,
            } => f
                .debug_struct("CancelQueuedBotPrompt")
                .field("bot_id", bot_id)
                .field("session_id", session_id)
                .field("prompt_bytes", &prompt.len())
                .finish(),
            Self::PromoteQueuedBotPrompt {
                bot_id,
                session_id,
                prompt,
            } => f
                .debug_struct("PromoteQueuedBotPrompt")
                .field("bot_id", bot_id)
                .field("session_id", session_id)
                .field("prompt_bytes", &prompt.len())
                .finish(),
            Self::DelegateBotTask {
                from_bot_id,
                from_session_id,
                to_bot,
                title,
                prompt,
            } => f
                .debug_struct("DelegateBotTask")
                .field("from_bot_id", from_bot_id)
                .field("from_session_id", from_session_id)
                .field("to_bot", to_bot)
                .field("has_title", &title.is_some())
                .field("prompt_bytes", &prompt.len())
                .finish(),
            Self::ListBotDelegations {
                bot_id,
                active_only,
                limit,
            } => f
                .debug_struct("ListBotDelegations")
                .field("bot_id", bot_id)
                .field("active_only", active_only)
                .field("limit", limit)
                .finish(),
            Self::GetBotDelegation { delegation_id } => f
                .debug_struct("GetBotDelegation")
                .field("delegation_id", delegation_id)
                .finish(),
            Self::ReadBotChat {
                bot_id,
                session_id,
                limit,
            } => f
                .debug_struct("ReadBotChat")
                .field("bot_id", bot_id)
                .field("session_id", session_id)
                .field("limit", limit)
                .finish(),
        }
    }
}

/// One model a bot can launch with: `id` is what the agent CLI's `--model` accepts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotAgentModel {
    pub id: String,
    pub label: String,
}

/// Reply to [`BotRpcRequest::ListAgentModels`]. An empty `models` means "nothing discovered":
/// the client keeps its built-in list, and `reason` says why when the agent reported one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotAgentModels {
    pub models: Vec<BotAgentModel>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// Reply to [`BotRpcRequest::GetBotUpcoming`]: each automation's last and next run (Unix ms).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotUpcoming {
    #[serde(default)]
    pub look_around_last_ms: Option<u64>,
    /// Ahead of now; `None` before its first look (it runs once the bot is used).
    #[serde(default)]
    pub look_around_next_ms: Option<u64>,
    #[serde(default)]
    pub tidy_last_ms: Option<u64>,
    #[serde(default)]
    pub tidy_next_ms: Option<u64>,
    #[serde(default)]
    pub schedules: Vec<BotScheduleUpcoming>,
    /// Suggestions made after this were not seen yet (Suggestions' "N new").
    #[serde(default)]
    pub up_next_seen_ms: u64,
    /// Item events after this were not seen yet (a row's dot, Closed's "N new").
    #[serde(default)]
    pub items_seen_event_id: u64,
}

/// One schedule's runs in [`BotUpcoming`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotScheduleUpcoming {
    pub id: String,
    #[serde(default)]
    pub next_ms: Option<u64>,
    #[serde(default)]
    pub last_ms: Option<u64>,
    /// Its conversation is on a turn right now.
    #[serde(default)]
    pub running: bool,
    /// Last start/run error sentence, if the most recent attempt could not start or failed.
    #[serde(default)]
    pub last_error: Option<String>,
    /// Structured refusal for the most recent failed attempt so each reader can word it locally.
    #[serde(default)]
    pub last_refusal: Option<super::BotSessionRefusal>,
}

/// Versioned extensible RPC response enum paired with [`BotRpcRequest`].
/// Variants must only be appended at the end for postcard compatibility.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BotRpcResponse {
    Ok,
    Error(String),
    Bots(Vec<BotConfig>),
    Bot(Box<BotConfig>),
    Deleted {
        bot_id: BotId,
    },
    SessionStarted {
        bot_id: BotId,
        session_id: SessionId,
        pid: u32,
    },
    Text(String),
    MemoryUpdated {
        content: String,
        #[serde(default)]
        restored_facts: Vec<String>,
        removed_count: usize,
    },
    MemoryTidyResult {
        bot_id: BotId,
        summary: String,
        changes: u32,
    },
    LookAroundResult {
        bot_id: BotId,
        suggestions: Vec<BotSuggestion>,
    },
    Items(Vec<BotItem>),
    Item(Box<BotItem>),
    Groups(Vec<BotGroupChat>),
    Group(BotGroupChat),
    MailSent {
        message_id: String,
    },
    ReplyPosted {
        #[serde(default)]
        external_ref: Option<String>,
    },
    ConnectorStatuses(Vec<BotConnectorStatus>),
    AccessRequests(Vec<BotAccessRequest>),
    AccessRequestDecided(BotAccessRequest),
    GoogleOAuthStarted {
        auth_url: String,
        state: String,
    },
    SyncTriggered {
        bot_id: BotId,
        sources_synced: Vec<ExternalSource>,
    },
    ToolRelayStatus(BotToolRelayStatus),
    ExportedZip {
        filename: String,
        #[serde(deserialize_with = "rpc_zip_bytes")]
        zip_bytes: Vec<u8>,
    },
    ImportedExternalBots {
        candidates: Vec<ExternalBotCandidate>,
        imported: Vec<BotConfig>,
    },
    BotAvatar(BotAvatarData),
    ItemsPage(BotItemsPage),
    MemoryHistory(Vec<BotMemoryHistoryEntry>),
    MemoryTidyStatus(BotMemoryTidyStatus),
    MemoryTopics(Vec<BotMemoryTopicInfo>),
    Suggestions(Vec<BotSuggestion>),
    BotSessions(Vec<BotSessionSummary>),
    GroupView(BotGroupView),
    GroupMessagePosted {
        message: BotGroupMessage,
        dispatched_bots: Vec<BotId>,
    },
    ConnectorTest(BotConnectorTestResult),
    McpOAuth(BotMcpOAuthState),
    ComposioConnections(Vec<ComposioConnectionInfo>),
    ComposioConnectStarted {
        connection_id: String,
        redirect_url: String,
    },
    DefaultTrackerBots(DefaultTrackerBots),
    AgentModels(BotAgentModels),
    Upcoming(BotUpcoming),
    BotSettingsExtras(BotSettingsExtras),
    BotOffers(Vec<BotOffer>),
    ImportedSources(Vec<(String, BotId)>),
    GroupSummaries(Vec<BotGroupSummary>),
    GroupRoom(BotGroupRoomView),
    GroupReplyAudienceUpdated {
        group_id: String,
        audience: BotGroupReplyAudience,
    },
    /// Structured refusal when a bot chat or schedule run could not start (`b10792b6`).
    SessionRefused(Box<super::BotSessionRefusal>),
    /// Reply to [`BotRpcRequest::ListBotRecentChats`]. Appended at end for N-1 postcard safety.
    BotRecentChats(Vec<BotRecentChat>),
    /// Single parallel turn returned by send/cancel/follow-up RPCs (tag 48).
    /// Deprecated/removed in Orca parity: kept solely to preserve N-1 postcard enum tags (tag 48).
    ParallelTurn(Box<BotParallelTurn>),
    /// Deprecated/removed in Orca parity: kept solely to preserve N-1 postcard enum tags (tag 49).
    ParallelTurns(Vec<BotParallelTurn>),
    /// Event trigger rules returned by [`BotRpcRequest::GetBotEvents`] (tag 50).
    BotEvents(Vec<BotEventRuleConfig>),
    /// Sidebar bot folders returned by list/delete/reorder RPCs (tag 51).
    BotFolders(Vec<BotFolder>),
    /// Single sidebar bot folder returned by create/update RPCs (tag 52).
    BotFolder(BotFolder),
    /// Live runtime/streaming/staged-switch state snapshot returned by
    /// [`BotRpcRequest::GetBotChatState`] (tag 53).
    BotChatState(Box<BotChatStateSnapshot>),
    /// Workroom details returned by [`BotRpcRequest::GetBotItemWorkroom`] (tag 54).
    BotItemWorkroom(Box<BotItemWorkroom>),
    /// Follow-up routing outcome returned by [`BotRpcRequest::FollowUpBotItem`] (tag 55).
    BotItemFollowUp(Box<BotItemFollowUpResult>),
    /// Worker stop outcome returned by [`BotRpcRequest::StopBotItemWorker`] (tag 56).
    BotItemWorkerStopped(Box<BotItemWorkerStopped>),
    /// Reroute outcome returned by [`BotRpcRequest::RerouteBotItem`] (tag 57).
    BotItemRerouted(Box<BotItemRerouteResult>),
    /// Promotion outcome returned by [`BotRpcRequest::PromoteQueuedBotPrompt`] (tag 58).
    BotQueuedPromptPromoted(BotQueuedPromptPromoted),
    /// Single delegation returned by delegate/get RPCs (tag 59).
    BotDelegation(Box<BotDelegation>),
    /// List of delegations returned by [`BotRpcRequest::ListBotDelegations`] (tag 60).
    BotDelegations(Vec<BotDelegation>),
    /// Bounded chat transcript returned by [`BotRpcRequest::ReadBotChat`] (tag 61).
    BotChatTranscript(Box<BotChatTranscript>),
}

impl fmt::Debug for BotRpcResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ok => f.write_str("Ok"),
            Self::Error(msg) => f.debug_tuple("Error").field(msg).finish(),
            Self::Bots(bots) => f.debug_tuple("Bots").field(&bots.len()).finish(),
            Self::Bot(bot) => f.debug_tuple("Bot").field(&bot.id).finish(),
            Self::Deleted { bot_id } => f.debug_struct("Deleted").field("bot_id", bot_id).finish(),
            Self::SessionStarted {
                bot_id,
                session_id,
                pid,
            } => f
                .debug_struct("SessionStarted")
                .field("bot_id", bot_id)
                .field("session_id", session_id)
                .field("pid", pid)
                .finish(),
            Self::Text(t) => f.debug_struct("Text").field("bytes", &t.len()).finish(),
            Self::MemoryUpdated {
                restored_facts,
                removed_count,
                ..
            } => f
                .debug_struct("MemoryUpdated")
                .field("restored_facts", &restored_facts.len())
                .field("removed_count", removed_count)
                .finish_non_exhaustive(),
            Self::MemoryTidyResult {
                bot_id, changes, ..
            } => f
                .debug_struct("MemoryTidyResult")
                .field("bot_id", bot_id)
                .field("changes", changes)
                .finish_non_exhaustive(),
            Self::LookAroundResult {
                bot_id,
                suggestions,
            } => f
                .debug_struct("LookAroundResult")
                .field("bot_id", bot_id)
                .field("suggestions", &suggestions.len())
                .finish(),
            Self::Items(items) => f.debug_tuple("Items").field(&items.len()).finish(),
            Self::Item(item) => f.debug_tuple("Item").field(&item.uid).finish(),
            Self::Groups(groups) => f.debug_tuple("Groups").field(&groups.len()).finish(),
            Self::Group(group) => f.debug_tuple("Group").field(&group.id).finish(),
            Self::MailSent { message_id } => f
                .debug_struct("MailSent")
                .field("message_id", message_id)
                .finish(),
            Self::ReplyPosted { external_ref } => f
                .debug_struct("ReplyPosted")
                .field("external_ref", external_ref)
                .finish(),
            Self::ConnectorStatuses(list) => f
                .debug_tuple("ConnectorStatuses")
                .field(&list.len())
                .finish(),
            Self::AccessRequests(list) => {
                f.debug_tuple("AccessRequests").field(&list.len()).finish()
            }
            Self::AccessRequestDecided(req) => f
                .debug_struct("AccessRequestDecided")
                .field("bot_id", &req.bot_id)
                .field("status", &req.status)
                .finish(),
            Self::GoogleOAuthStarted { .. } => f
                .debug_struct("GoogleOAuthStarted")
                .field("auth_url", &"<redacted>")
                .field("state", &"<redacted>")
                .finish(),
            Self::SyncTriggered {
                bot_id,
                sources_synced,
            } => f
                .debug_struct("SyncTriggered")
                .field("bot_id", bot_id)
                .field("sources_synced", sources_synced)
                .finish(),
            Self::ToolRelayStatus(status) => {
                f.debug_tuple("ToolRelayStatus").field(status).finish()
            }
            Self::ExportedZip {
                filename,
                zip_bytes,
            } => f
                .debug_struct("ExportedZip")
                .field("filename", filename)
                .field("bytes", &zip_bytes.len())
                .finish(),
            Self::ImportedExternalBots {
                candidates,
                imported,
            } => f
                .debug_struct("ImportedExternalBots")
                .field("candidates", &candidates.len())
                .field("imported", &imported.len())
                .finish(),
            Self::BotAvatar(data) => f.debug_tuple("BotAvatar").field(data).finish(),
            Self::ItemsPage(page) => f
                .debug_struct("ItemsPage")
                .field("items", &page.items.len())
                .field("next_cursor", &page.next_cursor)
                .field("total_count", &page.total_count)
                .field("unseen_count", &page.unseen_count)
                .finish(),
            Self::MemoryHistory(entries) => f
                .debug_tuple("MemoryHistory")
                .field(&entries.len())
                .finish(),
            Self::MemoryTidyStatus(status) => {
                f.debug_tuple("MemoryTidyStatus").field(status).finish()
            }
            Self::MemoryTopics(topics) => {
                f.debug_tuple("MemoryTopics").field(&topics.len()).finish()
            }
            Self::Suggestions(suggestions) => f
                .debug_tuple("Suggestions")
                .field(&suggestions.len())
                .finish(),
            Self::BotSessions(sessions) => {
                f.debug_tuple("BotSessions").field(&sessions.len()).finish()
            }
            Self::GroupView(view) => f
                .debug_struct("GroupView")
                .field("group_id", &view.group.id)
                .field("threads", &view.threads.len())
                .field("messages", &view.messages.len())
                .field("active_run", &view.active_run)
                .finish(),
            Self::GroupMessagePosted {
                message,
                dispatched_bots,
            } => f
                .debug_struct("GroupMessagePosted")
                .field("message_id", &message.message_id)
                .field("group_id", &message.group_id)
                .field("thread_id", &message.thread_id)
                .field("dispatched_bots", dispatched_bots)
                .finish(),
            Self::ConnectorTest(res) => f.debug_tuple("ConnectorTest").field(res).finish(),
            Self::McpOAuth(state) => f.debug_tuple("McpOAuth").field(state).finish(),
            Self::ComposioConnections(conns) => f
                .debug_tuple("ComposioConnections")
                .field(&conns.len())
                .finish(),
            // Never print OAuth/connect redirect URLs in Debug logs.
            Self::ComposioConnectStarted { connection_id, .. } => f
                .debug_struct("ComposioConnectStarted")
                .field("connection_id", connection_id)
                .field("redirect_url", &"<redacted>")
                .finish(),
            Self::DefaultTrackerBots(defaults) => {
                f.debug_tuple("DefaultTrackerBots").field(defaults).finish()
            }
            Self::AgentModels(models) => f.debug_tuple("AgentModels").field(models).finish(),
            Self::Upcoming(up) => f.debug_tuple("Upcoming").field(up).finish(),
            Self::BotSettingsExtras(extras) => {
                f.debug_tuple("BotSettingsExtras").field(extras).finish()
            }
            Self::BotOffers(offers) => f.debug_tuple("BotOffers").field(offers).finish(),
            Self::ImportedSources(sources) => f
                .debug_tuple("ImportedSources")
                .field(&sources.len())
                .finish(),
            Self::GroupSummaries(groups) => f
                .debug_tuple("GroupSummaries")
                .field(&groups.len())
                .finish(),
            Self::GroupRoom(room) => f
                .debug_struct("GroupRoom")
                .field("group_id", &room.group.id)
                .field("active_thread_id", &room.active_thread_id)
                .field("messages", &room.messages.len())
                .field("has_earlier", &room.has_earlier)
                .finish(),
            Self::GroupReplyAudienceUpdated { group_id, audience } => f
                .debug_struct("GroupReplyAudienceUpdated")
                .field("group_id", group_id)
                .field("audience", audience)
                .finish(),
            Self::SessionRefused(refusal) => {
                f.debug_tuple("SessionRefused").field(refusal).finish()
            }
            Self::BotRecentChats(chats) => {
                f.debug_tuple("BotRecentChats").field(&chats.len()).finish()
            }
            Self::ParallelTurn(turn) => f
                .debug_struct("ParallelTurn")
                .field("turn_id", &turn.turn_id)
                .field("status", &turn.status)
                .finish(),
            Self::ParallelTurns(turns) => {
                f.debug_tuple("ParallelTurns").field(&turns.len()).finish()
            }
            Self::BotEvents(events) => f.debug_tuple("BotEvents").field(&events.len()).finish(),
            Self::BotFolders(folders) => f.debug_tuple("BotFolders").field(&folders.len()).finish(),
            Self::BotFolder(folder) => f.debug_tuple("BotFolder").field(&folder.id).finish(),
            Self::BotChatState(state) => f
                .debug_struct("BotChatState")
                .field("bot_id", &state.bot_id)
                .field("session_id", &state.session_id)
                .field("engine_mode", &state.engine_mode)
                .field("lifecycle", &state.lifecycle)
                .field("active_agent_id", &state.active_agent_id)
                .field("working", &state.working)
                .field("has_staged_switch", &state.staged_switch.is_some())
                .field("has_pending_prompt", &state.pending_prompt.is_some())
                .field("streaming_text_bytes", &state.streaming_text.len())
                .field(
                    "streaming_reasoning_bytes",
                    &state.streaming_reasoning.len(),
                )
                .field(
                    "streaming_reasoning_translated_bytes",
                    &state
                        .streaming_reasoning_translated
                        .as_deref()
                        .map_or(0, str::len),
                )
                .field("runtime_fence", &state.runtime_fence)
                .finish(),
            Self::BotItemWorkroom(w) => f
                .debug_struct("BotItemWorkroom")
                .field("item_uid", &w.item.uid)
                .field("dispatch_id", &w.workroom.dispatch_id)
                .field("worker_state", &w.workroom.worker_state)
                .field("changed_files", &w.workroom.changed_files.len())
                .field("total_added", &w.workroom.total_added)
                .field("total_removed", &w.workroom.total_removed)
                .field("can_stop", &w.workroom.can_stop)
                .field("can_followup", &w.workroom.can_followup)
                .field("paused", &w.workroom.paused)
                .finish(),
            Self::BotItemFollowUp(res) => f
                .debug_struct("BotItemFollowUp")
                .field("item_uid", &res.item.uid)
                .field("delivery", &res.delivery)
                .field("routed_to", &res.routed_to)
                .field("dispatch_id", &res.dispatch_id)
                .field("reason", &res.reason)
                .finish(),
            Self::BotItemWorkerStopped(res) => f
                .debug_struct("BotItemWorkerStopped")
                .field("item_uid", &res.item.uid)
                .field("stopped", &res.stopped)
                .field("dispatch_id", &res.dispatch_id)
                .field("reason", &res.reason)
                .finish(),
            Self::BotItemRerouted(res) => f
                .debug_struct("BotItemRerouted")
                .field("item_uid", &res.item.uid)
                .field("rerouted", &res.rerouted)
                .field("target_item_id", &res.target_item_id)
                .field("reason", &res.reason)
                .finish(),
            Self::BotQueuedPromptPromoted(res) => f
                .debug_struct("BotQueuedPromptPromoted")
                .field("promoted", &res.promoted)
                .field("already_started", &res.already_started)
                .field("item_id", &res.item_id)
                .finish(),
            Self::BotDelegation(d) => f
                .debug_struct("BotDelegation")
                .field("delegation_id", &d.delegation_id)
                .field("to_bot_id", &d.to_bot_id)
                .field("status", &d.status)
                .field("depth", &d.depth)
                .finish(),
            Self::BotDelegations(list) => {
                f.debug_tuple("BotDelegations").field(&list.len()).finish()
            }
            Self::BotChatTranscript(t) => f
                .debug_struct("BotChatTranscript")
                .field("bot_id", &t.bot_id)
                .field("session_id", &t.session_id)
                .field("messages", &t.messages.len())
                .field("truncated", &t.truncated)
                .finish(),
        }
    }
}

/// Postcard variant discriminant for [`BotRpcResponse::Bots`] (0-indexed variant 2).
pub(crate) const BOTS_RESPONSE_TAG: u8 = 2;
/// Postcard variant discriminant for [`BotRpcResponse::Bot`] (0-indexed variant 3).
pub(crate) const BOT_RESPONSE_TAG: u8 = 3;
/// Postcard variant discriminant for [`BotRpcResponse::Items`] (0-indexed variant 10).
pub(crate) const ITEMS_RESPONSE_TAG: u8 = 10;
/// Postcard variant discriminant for [`BotRpcResponse::Item`] (0-indexed variant 11).
pub(crate) const ITEM_RESPONSE_TAG: u8 = 11;
/// Postcard variant discriminant for [`BotRpcResponse::ToolRelayStatus`] (0-indexed variant 21).
pub(crate) const TOOL_RELAY_STATUS_RESPONSE_TAG: u8 = 21;
/// Postcard variant discriminant for [`BotRpcResponse::ImportedExternalBots`] (0-indexed variant 23).
pub(crate) const IMPORTED_EXTERNAL_BOTS_RESPONSE_TAG: u8 = 23;
/// Postcard variant discriminant for [`BotRpcResponse::ItemsPage`] (0-indexed variant 25).
pub(crate) const ITEMS_PAGE_RESPONSE_TAG: u8 = 25;
/// Postcard variant discriminant for [`BotRpcResponse::BotSessions`] (0-indexed variant 30).
pub(crate) const BOT_SESSIONS_RESPONSE_TAG: u8 = 30;
/// Postcard variant discriminant for [`BotRpcResponse::BotChatState`] (0-indexed variant 53).
pub(crate) const BOT_CHAT_STATE_RESPONSE_TAG: u8 = 53;
/// Postcard variant discriminant for [`BotRpcResponse::BotItemWorkroom`] (0-indexed variant 54).
pub(crate) const BOT_ITEM_WORKROOM_RESPONSE_TAG: u8 = 54;
/// Postcard variant discriminant for [`BotRpcResponse::BotItemFollowUp`] (0-indexed variant 55).
pub(crate) const BOT_ITEM_FOLLOWUP_RESPONSE_TAG: u8 = 55;
/// Postcard variant discriminant for [`BotRpcResponse::BotItemWorkerStopped`] (0-indexed variant 56).
pub(crate) const BOT_ITEM_WORKER_STOPPED_RESPONSE_TAG: u8 = 56;
/// Postcard variant discriminant for [`BotRpcResponse::BotItemRerouted`] (0-indexed variant 57).
pub(crate) const BOT_ITEM_REROUTED_RESPONSE_TAG: u8 = 57;

fn item_has_waiting_meta(item: &BotItem) -> bool {
    item.waiting_reason.is_some() || item.waiting_since_ms.is_some()
}

/// Per-item multi-select decision flags carried as a second trailing extension after the
/// waiting meta: `(event_id, indices of decisions with multi == true)` (`ITEM-7`).
///
/// [`BotItemDecision`]'s frozen v0.3.17 postcard layout drops `multi`, so the binary wire
/// restores it from this trailer. N-1 decoders ignore bytes after the waiting meta.
type ItemMultiMeta = Vec<(u64, Vec<u32>)>;

fn item_multi_meta(item: &BotItem) -> ItemMultiMeta {
    item.events
        .iter()
        .filter_map(|ev| {
            let idx: Vec<u32> = ev
                .decisions
                .iter()
                .enumerate()
                .filter(|(_, d)| d.multi)
                .filter_map(|(i, _)| u32::try_from(i).ok())
                .collect();
            (!idx.is_empty()).then_some((ev.id, idx))
        })
        .collect()
}

fn item_has_multi_meta(item: &BotItem) -> bool {
    item.events
        .iter()
        .any(|ev| ev.decisions.iter().any(|d| d.multi))
}

fn append_multi_meta(body: &mut Vec<u8>, item: &BotItem) -> Result<(), crate::ipc::Error> {
    body.extend(postcard::to_stdvec(&item_multi_meta(item)).map_err(crate::ipc::Error::Codec)?);
    Ok(())
}

fn decode_multi_meta<'a>(
    tail: &'a [u8],
    item: &mut BotItem,
) -> Result<&'a [u8], crate::ipc::Error> {
    let (meta, next) =
        postcard::take_from_bytes::<ItemMultiMeta>(tail).map_err(crate::ipc::Error::Codec)?;
    for (event_id, indices) in meta {
        if let Some(ev) = item.events.iter_mut().find(|ev| ev.id == event_id) {
            for idx in indices {
                if let Some(d) = usize::try_from(idx)
                    .ok()
                    .and_then(|i| ev.decisions.get_mut(i))
                {
                    d.multi = true;
                }
            }
        }
    }
    Ok(next)
}

/// [`BotWorkroomDetails`] fields added after v0.6.0, carried after the waiting and multi metas.
/// N-1 decoders ignore bytes after the multi meta.
type WorkroomLiveMeta<S> = (
    Option<S>,
    Option<crate::SessionId>,
    Option<S>,
    Option<S>,
    Option<u64>,
    Option<u64>,
);

fn workroom_live_meta(w: &BotWorkroomDetails) -> WorkroomLiveMeta<&str> {
    (
        w.worker_summary.as_deref(),
        w.session_id,
        w.live_status.as_deref(),
        w.live_status_title.as_deref(),
        w.started_at_ms,
        w.ended_at_ms,
    )
}

fn workroom_has_live_meta(w: &BotWorkroomDetails) -> bool {
    workroom_live_meta(w) != WorkroomLiveMeta::default()
}

fn decode_workroom_live_meta(
    tail: &[u8],
    w: &mut BotWorkroomDetails,
) -> Result<(), crate::ipc::Error> {
    let (meta, _rest) = postcard::take_from_bytes::<WorkroomLiveMeta<String>>(tail)
        .map_err(crate::ipc::Error::Codec)?;
    (
        w.worker_summary,
        w.session_id,
        w.live_status,
        w.live_status_title,
        w.started_at_ms,
        w.ended_at_ms,
    ) = meta;
    Ok(())
}

/// Indices of `decisions` whose `multi` flag must ride the `UpdateItem` request trailer.
fn decision_multi_indices(decisions: &[BotItemDecision]) -> Vec<u32> {
    decisions
        .iter()
        .enumerate()
        .filter(|(_, d)| d.multi)
        .filter_map(|(i, _)| u32::try_from(i).ok())
        .collect()
}

fn append_waiting_meta(body: &mut Vec<u8>, item: &BotItem) -> Result<(), crate::ipc::Error> {
    body.extend(
        postcard::to_stdvec(&(&item.waiting_reason, item.waiting_since_ms))
            .map_err(crate::ipc::Error::Codec)?,
    );
    Ok(())
}

fn decode_waiting_meta<'a>(
    tail: &'a [u8],
    item: &mut BotItem,
) -> Result<&'a [u8], crate::ipc::Error> {
    let ((reason, since), next) = postcard::take_from_bytes::<(Option<String>, Option<u64>)>(tail)
        .map_err(crate::ipc::Error::Codec)?;
    item.waiting_reason = reason;
    item.waiting_since_ms = since;
    Ok(next)
}

fn session_default_kind(session: &BotSessionSummary) -> BotSessionKind {
    if session.link_id.is_some() {
        BotSessionKind::External
    } else {
        BotSessionKind::Home
    }
}

fn session_has_v045_meta(session: &BotSessionSummary) -> bool {
    session.kind != session_default_kind(session) || session.last_error.is_some()
}

fn session_has_v058_meta(session: &BotSessionSummary) -> bool {
    session.last_message.is_some() || session.last_activity_at_ms > 0
}

fn session_has_v0520_meta(session: &BotSessionSummary) -> bool {
    session.engine_mode != BotEngineMode::Pty
        || session.lifecycle != BotSessionLifecycle::Live
        || session.active_agent_id.is_some()
        || session.staged_agent_id.is_some()
}

fn append_session_v045_meta(
    body: &mut Vec<u8>,
    session: &BotSessionSummary,
) -> Result<(), crate::ipc::Error> {
    body.extend(
        postcard::to_stdvec(&(session.kind, &session.last_error))
            .map_err(crate::ipc::Error::Codec)?,
    );
    Ok(())
}

fn decode_session_v045_meta<'a>(
    tail: &'a [u8],
    session: &mut BotSessionSummary,
) -> Result<&'a [u8], crate::ipc::Error> {
    let ((kind, last_error), next) =
        postcard::take_from_bytes::<(BotSessionKind, Option<String>)>(tail)
            .map_err(crate::ipc::Error::Codec)?;
    session.kind = kind;
    session.last_error = last_error;
    Ok(next)
}

fn append_session_v058_meta(
    body: &mut Vec<u8>,
    session: &BotSessionSummary,
) -> Result<(), crate::ipc::Error> {
    body.extend(
        postcard::to_stdvec(&(&session.last_message, session.last_activity_at_ms))
            .map_err(crate::ipc::Error::Codec)?,
    );
    Ok(())
}

fn decode_session_v058_meta<'a>(
    tail: &'a [u8],
    session: &mut BotSessionSummary,
) -> Result<&'a [u8], crate::ipc::Error> {
    let ((last_message, last_activity_at_ms), next) =
        postcard::take_from_bytes::<(Option<String>, u64)>(tail)
            .map_err(crate::ipc::Error::Codec)?;
    session.last_message = last_message;
    session.last_activity_at_ms = last_activity_at_ms;
    Ok(next)
}

fn append_session_v0520_meta(
    body: &mut Vec<u8>,
    session: &BotSessionSummary,
) -> Result<(), crate::ipc::Error> {
    body.extend(
        postcard::to_stdvec(&(
            session.engine_mode,
            session.lifecycle,
            &session.active_agent_id,
            &session.staged_agent_id,
        ))
        .map_err(crate::ipc::Error::Codec)?,
    );
    Ok(())
}

fn decode_session_v0520_meta<'a>(
    tail: &'a [u8],
    session: &mut BotSessionSummary,
) -> Result<&'a [u8], crate::ipc::Error> {
    let ((engine_mode, lifecycle, active_agent_id, staged_agent_id), next) =
        postcard::take_from_bytes::<(
            BotEngineMode,
            BotSessionLifecycle,
            Option<String>,
            Option<String>,
        )>(tail)
        .map_err(crate::ipc::Error::Codec)?;
    session.engine_mode = engine_mode;
    session.lifecycle = lifecycle;
    session.active_agent_id = active_agent_id;
    session.staged_agent_id = staged_agent_id;
    Ok(next)
}

fn tool_server_has_v045_meta(tool: &BotToolServerStatus) -> bool {
    tool.bot_id.is_some() || tool.tool_id.is_some()
}

fn append_tool_server_v045_meta(
    body: &mut Vec<u8>,
    tool: &BotToolServerStatus,
) -> Result<(), crate::ipc::Error> {
    body.extend(
        postcard::to_stdvec(&(&tool.bot_id, &tool.tool_id)).map_err(crate::ipc::Error::Codec)?,
    );
    Ok(())
}

fn decode_tool_server_v045_meta<'a>(
    tail: &'a [u8],
    tool: &mut BotToolServerStatus,
) -> Result<&'a [u8], crate::ipc::Error> {
    let ((bot_id, tool_id), next) =
        postcard::take_from_bytes::<(Option<BotId>, Option<String>)>(tail)
            .map_err(crate::ipc::Error::Codec)?;
    tool.bot_id = bot_id;
    tool.tool_id = tool_id;
    Ok(next)
}

fn schedule_has_v0514_meta(sched: &BotScheduleConfig) -> bool {
    sched.once || sched.run_at_ms.is_some() || sched.last_fired_ms.is_some()
}

fn bot_has_v0514_schedule_meta(bot: &BotConfig) -> bool {
    bot.schedules.iter().any(schedule_has_v0514_meta)
}

type ScheduleV0514Meta = Vec<(bool, Option<u64>, Option<u64>)>;

fn collect_schedule_v0514_meta(schedules: &[BotScheduleConfig]) -> ScheduleV0514Meta {
    schedules
        .iter()
        .map(|s| (s.once, s.run_at_ms, s.last_fired_ms))
        .collect()
}

fn apply_schedule_v0514_meta(schedules: &mut [BotScheduleConfig], meta: ScheduleV0514Meta) {
    for (sched, (once, run_at_ms, last_fired_ms)) in schedules.iter_mut().zip(meta) {
        sched.once = once;
        sched.run_at_ms = run_at_ms;
        sched.last_fired_ms = last_fired_ms;
    }
}

fn append_bot_v0514_schedule_meta(
    body: &mut Vec<u8>,
    bot: &BotConfig,
) -> Result<(), crate::ipc::Error> {
    let meta = collect_schedule_v0514_meta(&bot.schedules);
    body.extend(postcard::to_stdvec(&meta).map_err(crate::ipc::Error::Codec)?);
    Ok(())
}

fn decode_bot_v0514_schedule_meta<'a>(
    tail: &'a [u8],
    bot: &mut BotConfig,
) -> Result<&'a [u8], crate::ipc::Error> {
    let (meta, next) =
        postcard::take_from_bytes::<ScheduleV0514Meta>(tail).map_err(crate::ipc::Error::Codec)?;
    apply_schedule_v0514_meta(&mut bot.schedules, meta);
    Ok(next)
}

/// Preserves the N-1 v0.5.10 3-tuple trailer slot immediately before v0.5.14 schedule metadata.
fn append_bot_v0510_compat_slot(body: &mut Vec<u8>) -> Result<(), crate::ipc::Error> {
    body.extend(
        postcard::to_stdvec(&(None::<String>, None::<String>, false))
            .map_err(crate::ipc::Error::Codec)?,
    );
    Ok(())
}

/// Skips the deprecated v0.5.10 3-tuple trailer slot so v0.5.14 schedule metadata stays aligned.
fn skip_bot_v0510_compat_slot(tail: &[u8]) -> Result<&[u8], crate::ipc::Error> {
    let (_ignored, next) =
        postcard::take_from_bytes::<(Option<String>, Option<String>, bool)>(tail)
            .map_err(crate::ipc::Error::Codec)?;
    Ok(next)
}

impl BotRpcResponse {
    /// Encodes this response into postcard body bytes, preserving frozen N-1 layouts while
    /// appending trailing extensions (`waiting_reason`/`waiting_since_ms` on
    /// `Item`/`Items`/`ItemsPage`, `kind`/`last_error` on `BotSessions`, and `bot_id`/`tool_id`
    /// on `ToolRelayStatus`) only when non-default values are present.
    pub(crate) fn encode_wire_body(&self) -> Result<Vec<u8>, crate::ipc::Error> {
        let mut body = postcard::to_stdvec(self).map_err(crate::ipc::Error::Codec)?;
        match self {
            Self::Bot(bot) if bot_has_v0514_schedule_meta(bot) || bot.can_orchestrate_bots => {
                append_bot_v0510_compat_slot(&mut body)?;
                append_bot_v0514_schedule_meta(&mut body, bot)?;
                if bot.can_orchestrate_bots {
                    body.extend(
                        postcard::to_stdvec(&bot.can_orchestrate_bots)
                            .map_err(crate::ipc::Error::Codec)?,
                    );
                }
            }
            Self::Bots(bots)
                if bots
                    .iter()
                    .any(|b| bot_has_v0514_schedule_meta(b) || b.can_orchestrate_bots) =>
            {
                for _ in bots {
                    append_bot_v0510_compat_slot(&mut body)?;
                }
                for bot in bots {
                    append_bot_v0514_schedule_meta(&mut body, bot)?;
                }
                if bots.iter().any(|b| b.can_orchestrate_bots) {
                    for bot in bots {
                        body.extend(
                            postcard::to_stdvec(&bot.can_orchestrate_bots)
                                .map_err(crate::ipc::Error::Codec)?,
                        );
                    }
                }
            }
            Self::ImportedExternalBots { imported, .. }
                if imported
                    .iter()
                    .any(|b| bot_has_v0514_schedule_meta(b) || b.can_orchestrate_bots) =>
            {
                for _ in imported {
                    append_bot_v0510_compat_slot(&mut body)?;
                }
                for bot in imported {
                    append_bot_v0514_schedule_meta(&mut body, bot)?;
                }
                if imported.iter().any(|b| b.can_orchestrate_bots) {
                    for bot in imported {
                        body.extend(
                            postcard::to_stdvec(&bot.can_orchestrate_bots)
                                .map_err(crate::ipc::Error::Codec)?,
                        );
                    }
                }
            }
            Self::Item(item) if item_has_waiting_meta(item) || item_has_multi_meta(item) => {
                append_waiting_meta(&mut body, item)?;
                if item_has_multi_meta(item) {
                    append_multi_meta(&mut body, item)?;
                }
            }
            Self::Items(items)
                if items
                    .iter()
                    .any(|i| item_has_waiting_meta(i) || item_has_multi_meta(i)) =>
            {
                for item in items {
                    append_waiting_meta(&mut body, item)?;
                }
                if items.iter().any(item_has_multi_meta) {
                    for item in items {
                        append_multi_meta(&mut body, item)?;
                    }
                }
            }
            Self::ItemsPage(page)
                if page
                    .items
                    .iter()
                    .any(|i| item_has_waiting_meta(i) || item_has_multi_meta(i)) =>
            {
                for item in &page.items {
                    append_waiting_meta(&mut body, item)?;
                }
                if page.items.iter().any(item_has_multi_meta) {
                    for item in &page.items {
                        append_multi_meta(&mut body, item)?;
                    }
                }
            }
            Self::BotSessions(sessions)
                if sessions.iter().any(|s| {
                    session_has_v045_meta(s)
                        || session_has_v058_meta(s)
                        || session_has_v0520_meta(s)
                }) =>
            {
                for session in sessions {
                    append_session_v045_meta(&mut body, session)?;
                }
                let has_v0520 = sessions.iter().any(session_has_v0520_meta);
                if has_v0520 || sessions.iter().any(session_has_v058_meta) {
                    for session in sessions {
                        append_session_v058_meta(&mut body, session)?;
                    }
                }
                if has_v0520 {
                    for session in sessions {
                        append_session_v0520_meta(&mut body, session)?;
                    }
                }
            }
            Self::ToolRelayStatus(status)
                if status.connected_tools.iter().any(tool_server_has_v045_meta) =>
            {
                for tool in &status.connected_tools {
                    append_tool_server_v045_meta(&mut body, tool)?;
                }
            }
            Self::BotChatState(state) if state.streaming_reasoning_translated.is_some() => {
                body.extend(
                    postcard::to_stdvec(&state.streaming_reasoning_translated)
                        .map_err(crate::ipc::Error::Codec)?,
                );
            }
            Self::BotItemWorkroom(w)
                if item_has_waiting_meta(&w.item)
                    || item_has_multi_meta(&w.item)
                    || workroom_has_live_meta(&w.workroom) =>
            {
                let live = workroom_has_live_meta(&w.workroom);
                append_waiting_meta(&mut body, &w.item)?;
                if live || item_has_multi_meta(&w.item) {
                    append_multi_meta(&mut body, &w.item)?;
                }
                if live {
                    body.extend(
                        postcard::to_stdvec(&workroom_live_meta(&w.workroom))
                            .map_err(crate::ipc::Error::Codec)?,
                    );
                }
            }
            Self::BotItemFollowUp(r)
                if item_has_waiting_meta(&r.item) || item_has_multi_meta(&r.item) =>
            {
                append_waiting_meta(&mut body, &r.item)?;
                if item_has_multi_meta(&r.item) {
                    append_multi_meta(&mut body, &r.item)?;
                }
            }
            Self::BotItemWorkerStopped(s)
                if item_has_waiting_meta(&s.item) || item_has_multi_meta(&s.item) =>
            {
                append_waiting_meta(&mut body, &s.item)?;
                if item_has_multi_meta(&s.item) {
                    append_multi_meta(&mut body, &s.item)?;
                }
            }
            Self::BotItemRerouted(r)
                if item_has_waiting_meta(&r.item) || item_has_multi_meta(&r.item) =>
            {
                append_waiting_meta(&mut body, &r.item)?;
                if item_has_multi_meta(&r.item) {
                    append_multi_meta(&mut body, &r.item)?;
                }
            }
            _ => {}
        }
        Ok(body)
    }

    /// Decodes postcard body bytes produced by either this build or N-1 releases.
    pub(crate) fn decode_wire_body(body: &[u8]) -> Result<Self, crate::ipc::Error> {
        if matches!(
            body.first().copied(),
            Some(
                BOTS_RESPONSE_TAG
                    | BOT_RESPONSE_TAG
                    | ITEMS_RESPONSE_TAG
                    | ITEM_RESPONSE_TAG
                    | TOOL_RELAY_STATUS_RESPONSE_TAG
                    | IMPORTED_EXTERNAL_BOTS_RESPONSE_TAG
                    | ITEMS_PAGE_RESPONSE_TAG
                    | BOT_SESSIONS_RESPONSE_TAG
                    | BOT_CHAT_STATE_RESPONSE_TAG
                    | BOT_ITEM_WORKROOM_RESPONSE_TAG
                    | BOT_ITEM_FOLLOWUP_RESPONSE_TAG
                    | BOT_ITEM_WORKER_STOPPED_RESPONSE_TAG
                    | BOT_ITEM_REROUTED_RESPONSE_TAG
            )
        ) {
            let (mut resp, mut tail) =
                postcard::take_from_bytes::<Self>(body).map_err(crate::ipc::Error::Codec)?;
            if !tail.is_empty() {
                match &mut resp {
                    Self::Bot(bot) => {
                        let rest = skip_bot_v0510_compat_slot(tail)?;
                        if !rest.is_empty() {
                            let rest = decode_bot_v0514_schedule_meta(rest, bot)?;
                            if !rest.is_empty() {
                                let (can_orch, _after) = postcard::take_from_bytes::<bool>(rest)
                                    .map_err(crate::ipc::Error::Codec)?;
                                bot.can_orchestrate_bots = can_orch;
                            }
                        }
                    }
                    Self::Bots(bots) => {
                        for _ in bots.iter() {
                            tail = skip_bot_v0510_compat_slot(tail)?;
                        }
                        if !tail.is_empty() {
                            for bot in bots.iter_mut() {
                                tail = decode_bot_v0514_schedule_meta(tail, bot)?;
                            }
                        }
                        if !tail.is_empty() {
                            for bot in bots.iter_mut() {
                                let (can_orch, next) = postcard::take_from_bytes::<bool>(tail)
                                    .map_err(crate::ipc::Error::Codec)?;
                                bot.can_orchestrate_bots = can_orch;
                                tail = next;
                            }
                        }
                    }
                    Self::ImportedExternalBots { imported, .. } => {
                        for _ in imported.iter() {
                            tail = skip_bot_v0510_compat_slot(tail)?;
                        }
                        if !tail.is_empty() {
                            for bot in imported.iter_mut() {
                                tail = decode_bot_v0514_schedule_meta(tail, bot)?;
                            }
                        }
                        if !tail.is_empty() {
                            for bot in imported.iter_mut() {
                                let (can_orch, next) = postcard::take_from_bytes::<bool>(tail)
                                    .map_err(crate::ipc::Error::Codec)?;
                                bot.can_orchestrate_bots = can_orch;
                                tail = next;
                            }
                        }
                    }
                    Self::Item(item) => {
                        let rest = decode_waiting_meta(tail, item)?;
                        if !rest.is_empty() {
                            let _ = decode_multi_meta(rest, item)?;
                        }
                    }
                    Self::Items(items) => {
                        for item in items.iter_mut() {
                            tail = decode_waiting_meta(tail, item)?;
                        }
                        if !tail.is_empty() {
                            for item in items.iter_mut() {
                                tail = decode_multi_meta(tail, item)?;
                            }
                        }
                    }
                    Self::ItemsPage(page) => {
                        for item in &mut page.items {
                            tail = decode_waiting_meta(tail, item)?;
                        }
                        if !tail.is_empty() {
                            for item in &mut page.items {
                                tail = decode_multi_meta(tail, item)?;
                            }
                        }
                    }
                    Self::BotSessions(sessions) => {
                        for session in sessions.iter_mut() {
                            tail = decode_session_v045_meta(tail, session)?;
                        }
                        if !tail.is_empty() {
                            for session in sessions.iter_mut() {
                                tail = decode_session_v058_meta(tail, session)?;
                            }
                        }
                        if !tail.is_empty() {
                            for session in sessions.iter_mut() {
                                tail = decode_session_v0520_meta(tail, session)?;
                            }
                        }
                    }
                    Self::ToolRelayStatus(status) => {
                        for tool in &mut status.connected_tools {
                            tail = decode_tool_server_v045_meta(tail, tool)?;
                        }
                    }
                    Self::BotChatState(state) => {
                        let (translated, _rest) = postcard::take_from_bytes::<Option<String>>(tail)
                            .map_err(crate::ipc::Error::Codec)?;
                        if translated
                            .as_ref()
                            .is_some_and(|s| s.len() > crate::ipc::MAX_FRAME)
                        {
                            return Err(crate::ipc::Error::Codec(
                                postcard::Error::DeserializeBadEncoding,
                            ));
                        }
                        state.streaming_reasoning_translated = translated;
                    }
                    Self::BotItemWorkroom(w) => {
                        let mut rest = decode_waiting_meta(tail, &mut w.item)?;
                        if !rest.is_empty() {
                            rest = decode_multi_meta(rest, &mut w.item)?;
                        }
                        if !rest.is_empty() {
                            decode_workroom_live_meta(rest, &mut w.workroom)?;
                        }
                    }
                    Self::BotItemFollowUp(r) => {
                        let rest = decode_waiting_meta(tail, &mut r.item)?;
                        if !rest.is_empty() {
                            let _ = decode_multi_meta(rest, &mut r.item)?;
                        }
                    }
                    Self::BotItemWorkerStopped(s) => {
                        let rest = decode_waiting_meta(tail, &mut s.item)?;
                        if !rest.is_empty() {
                            let _ = decode_multi_meta(rest, &mut s.item)?;
                        }
                    }
                    Self::BotItemRerouted(r) => {
                        let rest = decode_waiting_meta(tail, &mut r.item)?;
                        if !rest.is_empty() {
                            let _ = decode_multi_meta(rest, &mut r.item)?;
                        }
                    }
                    _ => {}
                }
            }
            return Ok(resp);
        }
        postcard::from_bytes(body).map_err(crate::ipc::Error::Codec)
    }
}

/// Postcard variant discriminant for [`BotRpcRequest::CreateBot`] (0-indexed variant 2).
pub(crate) const CREATE_BOT_REQUEST_TAG: u8 = 2;
/// Postcard variant discriminant for [`BotRpcRequest::UpdateBot`] (0-indexed variant 3).
pub(crate) const UPDATE_BOT_REQUEST_TAG: u8 = 3;
/// Postcard variant discriminant for [`BotRpcRequest::CreateItem`] (0-indexed variant 14).
pub(crate) const CREATE_ITEM_REQUEST_TAG: u8 = 14;
/// Postcard variant discriminant for [`BotRpcRequest::UpdateItem`] (0-indexed variant 15).
pub(crate) const UPDATE_ITEM_REQUEST_TAG: u8 = 15;
/// Postcard variant discriminant for [`BotRpcRequest::CreateBotV2`] (0-indexed variant 35).
pub(crate) const CREATE_BOT_V2_REQUEST_TAG: u8 = 35;
/// Postcard variant discriminant for [`BotRpcRequest::ImportExternalBotCopy`] (0-indexed variant 89).
pub(crate) const IMPORT_EXTERNAL_BOT_COPY_REQUEST_TAG: u8 = 89;
/// Postcard variant discriminant for [`BotRpcRequest::WithCapabilities`] (0-indexed variant 95).
pub(crate) const WITH_CAPABILITIES_REQUEST_TAG: u8 = 95;

#[derive(Deserialize)]
struct BoundedCapabilities(#[serde(deserialize_with = "rpc_capabilities")] Vec<String>);

impl BotRpcRequest {
    /// Encodes this request into postcard body bytes, preserving frozen N-1 layouts for
    /// `CreateItem` / `UpdateItem` and appending `waiting_reason` as an optional trailing field
    /// only when set.
    pub(crate) fn encode_wire_body(&self) -> Result<Vec<u8>, crate::ipc::Error> {
        let inner = match self {
            Self::WithCapabilities {
                capabilities,
                request,
            } => {
                if matches!(request.as_ref(), Self::WithCapabilities { .. })
                    || capabilities.len() > MAX_BOT_CAPABILITIES
                    || capabilities
                        .iter()
                        .any(|c| c.len() > MAX_BOT_CAPABILITY_LEN)
                {
                    return Err(crate::ipc::Error::Codec(
                        postcard::Error::DeserializeBadEncoding,
                    ));
                }
                request.as_ref()
            }
            other => other,
        };
        let mut body = postcard::to_stdvec(self).map_err(crate::ipc::Error::Codec)?;
        match inner {
            Self::CreateBot(params) if params.can_orchestrate_bots.is_some() => {
                body.extend(
                    postcard::to_stdvec(&params.can_orchestrate_bots)
                        .map_err(crate::ipc::Error::Codec)?,
                );
            }
            Self::CreateBotV2(params) | Self::ImportExternalBotCopy { params, .. }
                if params.base.can_orchestrate_bots.is_some()
                    || params.can_orchestrate_bots.is_some() =>
            {
                body.extend(
                    postcard::to_stdvec(&(
                        params.base.can_orchestrate_bots,
                        params.can_orchestrate_bots,
                    ))
                    .map_err(crate::ipc::Error::Codec)?,
                );
            }
            Self::UpdateBot(params)
                if params
                    .schedules
                    .as_ref()
                    .is_some_and(|list| list.iter().any(schedule_has_v0514_meta))
                    || params.can_orchestrate_bots.is_some() =>
            {
                let meta = params
                    .schedules
                    .as_deref()
                    .map_or_else(Vec::new, collect_schedule_v0514_meta);
                body.extend(postcard::to_stdvec(&meta).map_err(crate::ipc::Error::Codec)?);
                if params.can_orchestrate_bots.is_some() {
                    body.extend(
                        postcard::to_stdvec(&params.can_orchestrate_bots)
                            .map_err(crate::ipc::Error::Codec)?,
                    );
                }
            }
            Self::CreateItem(params) if params.waiting_reason.is_some() => {
                body.extend(
                    postcard::to_stdvec(&params.waiting_reason)
                        .map_err(crate::ipc::Error::Codec)?,
                );
            }
            Self::UpdateItem(params)
                if params.waiting_reason.is_some() || params.decisions.iter().any(|d| d.multi) =>
            {
                body.extend(
                    postcard::to_stdvec(&params.waiting_reason)
                        .map_err(crate::ipc::Error::Codec)?,
                );
                let multi = decision_multi_indices(&params.decisions);
                if !multi.is_empty() {
                    body.extend(postcard::to_stdvec(&multi).map_err(crate::ipc::Error::Codec)?);
                }
            }
            _ => {}
        }
        Ok(body)
    }

    /// Decodes postcard body bytes produced by either this build or N-1 releases,
    /// enforcing a maximum `WithCapabilities` nesting depth of 1 without recursion.
    pub(crate) fn decode_wire_body(body: &[u8]) -> Result<Self, crate::ipc::Error> {
        if body.first() == Some(&WITH_CAPABILITIES_REQUEST_TAG) {
            let (_, rest) =
                postcard::take_from_bytes::<u8>(body).map_err(crate::ipc::Error::Codec)?;
            let (BoundedCapabilities(capabilities), inner_bytes) =
                postcard::take_from_bytes::<BoundedCapabilities>(rest)
                    .map_err(crate::ipc::Error::Codec)?;
            if inner_bytes.first() == Some(&WITH_CAPABILITIES_REQUEST_TAG) {
                return Err(crate::ipc::Error::Codec(
                    postcard::Error::DeserializeBadEncoding,
                ));
            }
            let inner = Self::decode_unwrapped_wire_body(inner_bytes)?;
            return Ok(Self::WithCapabilities {
                capabilities,
                request: Box::new(inner),
            });
        }
        Self::decode_unwrapped_wire_body(body)
    }

    fn decode_unwrapped_wire_body(body: &[u8]) -> Result<Self, crate::ipc::Error> {
        if body.first() == Some(&WITH_CAPABILITIES_REQUEST_TAG) {
            return Err(crate::ipc::Error::Codec(
                postcard::Error::DeserializeBadEncoding,
            ));
        }
        if body.first() == Some(&CREATE_BOT_REQUEST_TAG) {
            let (mut req, tail) =
                postcard::take_from_bytes::<Self>(body).map_err(crate::ipc::Error::Codec)?;
            if !tail.is_empty() {
                let (can_orch, rest) = postcard::take_from_bytes::<Option<bool>>(tail)
                    .map_err(crate::ipc::Error::Codec)?;
                if !rest.is_empty() {
                    return Err(crate::ipc::Error::Codec(
                        postcard::Error::DeserializeBadEncoding,
                    ));
                }
                if let Self::CreateBot(params) = &mut req {
                    params.can_orchestrate_bots = can_orch;
                }
            }
            return Ok(req);
        }
        if matches!(
            body.first().copied(),
            Some(CREATE_BOT_V2_REQUEST_TAG | IMPORT_EXTERNAL_BOT_COPY_REQUEST_TAG)
        ) {
            let (mut req, tail) =
                postcard::take_from_bytes::<Self>(body).map_err(crate::ipc::Error::Codec)?;
            if !tail.is_empty() {
                let ((base_orch, v2_orch), rest) =
                    postcard::take_from_bytes::<(Option<bool>, Option<bool>)>(tail)
                        .map_err(crate::ipc::Error::Codec)?;
                if !rest.is_empty() {
                    return Err(crate::ipc::Error::Codec(
                        postcard::Error::DeserializeBadEncoding,
                    ));
                }
                match &mut req {
                    Self::CreateBotV2(params) | Self::ImportExternalBotCopy { params, .. } => {
                        params.base.can_orchestrate_bots = base_orch;
                        params.can_orchestrate_bots = v2_orch;
                    }
                    _ => {}
                }
            }
            return Ok(req);
        }
        if body.first() == Some(&UPDATE_BOT_REQUEST_TAG) {
            let (mut req, tail) =
                postcard::take_from_bytes::<Self>(body).map_err(crate::ipc::Error::Codec)?;
            if !tail.is_empty() {
                let (meta, rest) = postcard::take_from_bytes::<ScheduleV0514Meta>(tail)
                    .map_err(crate::ipc::Error::Codec)?;
                let (can_orch, after) = if rest.is_empty() {
                    (None, rest)
                } else {
                    postcard::take_from_bytes::<Option<bool>>(rest)
                        .map_err(crate::ipc::Error::Codec)?
                };
                if !after.is_empty() {
                    return Err(crate::ipc::Error::Codec(
                        postcard::Error::DeserializeBadEncoding,
                    ));
                }
                if let Self::UpdateBot(params) = &mut req {
                    if let Some(ref mut schedules) = params.schedules {
                        apply_schedule_v0514_meta(schedules, meta);
                    }
                    if can_orch.is_some() {
                        params.can_orchestrate_bots = can_orch;
                    }
                }
            }
            return Ok(req);
        }
        if matches!(
            body.first().copied(),
            Some(CREATE_ITEM_REQUEST_TAG | UPDATE_ITEM_REQUEST_TAG)
        ) {
            let (mut req, tail) =
                postcard::take_from_bytes::<Self>(body).map_err(crate::ipc::Error::Codec)?;
            if !tail.is_empty() {
                let (waiting_reason, mut rest) = postcard::take_from_bytes::<Option<String>>(tail)
                    .map_err(crate::ipc::Error::Codec)?;
                let mut multi: Vec<u32> = Vec::new();
                if !rest.is_empty() && matches!(req, Self::UpdateItem(_)) {
                    let (indices, after) = postcard::take_from_bytes::<Vec<u32>>(rest)
                        .map_err(crate::ipc::Error::Codec)?;
                    multi = indices;
                    rest = after;
                }
                if !rest.is_empty() {
                    return Err(crate::ipc::Error::Codec(
                        postcard::Error::DeserializeBadEncoding,
                    ));
                }
                match &mut req {
                    Self::CreateItem(params) => params.waiting_reason = waiting_reason,
                    Self::UpdateItem(params) => {
                        params.waiting_reason = waiting_reason;
                        for idx in multi {
                            if let Some(d) = usize::try_from(idx)
                                .ok()
                                .and_then(|i| params.decisions.get_mut(i))
                            {
                                d.multi = true;
                            }
                        }
                    }
                    _ => {}
                }
            }
            return Ok(req);
        }
        postcard::from_bytes(body).map_err(crate::ipc::Error::Codec)
    }
}

impl Msg for BotRpcRequest {
    const KIND: u8 = BOT_REQ;

    fn encode(&self) -> Result<Vec<u8>, crate::ipc::Error> {
        let body = self.encode_wire_body()?;
        crate::ipc::encode_frame(Self::KIND, &body)
    }

    fn decode(kind: u8, body: &[u8]) -> Result<Self, crate::ipc::Error> {
        if kind != Self::KIND {
            return Err(crate::ipc::Error::UnexpectedKind {
                want: Self::KIND,
                got: kind,
            });
        }
        Self::decode_wire_body(body)
    }
}

impl Msg for BotRpcResponse {
    const KIND: u8 = BOT_REPLY;

    fn encode(&self) -> Result<Vec<u8>, crate::ipc::Error> {
        let body = self.encode_wire_body()?;
        crate::ipc::encode_frame(Self::KIND, &body)
    }

    fn decode(kind: u8, body: &[u8]) -> Result<Self, crate::ipc::Error> {
        if kind != Self::KIND {
            return Err(crate::ipc::Error::UnexpectedKind {
                want: Self::KIND,
                got: kind,
            });
        }
        Self::decode_wire_body(body)
    }
}

thread_local! {
    static IN_WITH_CAPABILITIES: Cell<bool> = const { Cell::new(false) };
}

fn rpc_capabilities<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    struct CapsVisitor;
    impl<'de> serde::de::Visitor<'de> for CapsVisitor {
        type Value = Vec<String>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("bounded list of bot capability strings")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> Result<Self::Value, A::Error> {
            use serde::de::Error as _;
            if seq.size_hint().is_some_and(|n| n > MAX_BOT_CAPABILITIES) {
                return Err(A::Error::custom("bot capabilities list exceeds limit"));
            }
            let mut out = Vec::new();
            while let Some(cap) = seq.next_element::<String>()? {
                if out.len() >= MAX_BOT_CAPABILITIES {
                    return Err(A::Error::custom("bot capabilities list exceeds limit"));
                }
                if cap.len() > MAX_BOT_CAPABILITY_LEN {
                    return Err(A::Error::custom("bot capability string exceeds byte limit"));
                }
                out.push(cap);
            }
            Ok(out)
        }
    }
    d.deserialize_seq(CapsVisitor)
}

fn rpc_inner_request<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Box<BotRpcRequest>, D::Error> {
    use serde::de::Error as _;
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            IN_WITH_CAPABILITIES.with(|flag| flag.set(false));
        }
    }
    let already_inside = IN_WITH_CAPABILITIES.with(|flag| flag.replace(true));
    if already_inside {
        return Err(D::Error::custom(
            "nested WithCapabilities request is not allowed",
        ));
    }
    let _guard = Guard;
    let inner = Box::<BotRpcRequest>::deserialize(d)?;
    if matches!(inner.as_ref(), BotRpcRequest::WithCapabilities { .. }) {
        return Err(D::Error::custom(
            "nested WithCapabilities request is not allowed",
        ));
    }
    Ok(inner)
}

fn rpc_zip_bytes<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
    bounded::<D, u8, MAX_RPC_ZIP_BYTES>(d)
}

pub(crate) fn rpc_avatar_bytes<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<u8>, D::Error> {
    bounded::<D, u8, MAX_RPC_AVATAR_PNG_BYTES>(d)
}
