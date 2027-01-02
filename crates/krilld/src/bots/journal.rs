// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! Lazily opened SQLite conversation journal (`<state_dir>/bots/bot-chats.db`) for Krill Bots.
//!
//! Models [`crate::bots::items::BotItemsStore`]: zero SQLite connections or file descriptors are
//! opened until the first bot chat operation. When opened, uses WAL, `busy_timeout = 5000`,
//! `cache_size = -1000` (~1 MiB), `foreign_keys = ON`, symlink-guarded paths, `0600` file
//! permissions on Unix, and `PRAGMA wal_checkpoint(TRUNCATE)` on [`BotChatJournal::shutdown`].

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use krill_proto::SessionId;
use krill_proto::agent::Permission;
use krill_proto::agent_history::{
    ChatItem, ChatItemKind, ChatPollSnapshot, ChatQuestionOption, ContextUsageSnapshot,
    MAX_CHAT_ITEMS, MAX_CHAT_TEXT, MAX_QUESTION_OPTIONS, MAX_TEXT,
};
use krill_proto::bots::{
    BotEngineMode, BotId, BotSessionKind, BotSessionLifecycle, BotSessionSummary, FieldPatch,
    StagedBotSwitch,
};
use krill_proto::os::fs::DirBuilderExt as _;
use rusqlite::{Connection, OptionalExtension as _, params};
use serde::{Deserialize, Serialize};

use crate::bots::items::clamp_utf8_bytes;
use crate::bots::secrets::ensure_no_symlink_path;
use crate::session::lock;

/// Current SQLite schema version stored in `PRAGMA user_version` and `bot_chat_meta`.
pub const CURRENT_DB_VERSION: i64 = 2;

/// Prefix for synthetic `ChatPollSnapshot.session_id` values backed by `bot-chats.db`.
pub const BOT_CHAT_JOURNAL_SESSION_PREFIX: &str = "krill-bot-journal-";

/// `ChatItem.tool_name` prefix identifying synthetic divider/notice cards encoded from the journal.
pub const DIVIDER_TOOL_PREFIX: &str = "krill:divider:";
/// `ChatItem.tool_name` encoding a `/clear` context boundary divider.
pub const DIVIDER_CONTEXT_CLEAR: &str = "krill:divider:context_clear";
/// `ChatItem.tool_name` encoding an automatic context rollover epoch boundary divider.
pub const DIVIDER_CONTEXT_ROLLOVER: &str = "krill:divider:context_rollover";
/// `ChatItem.tool_name` encoding an in-place agent/harness switch divider.
pub const DIVIDER_HARNESS_SWITCH: &str = "krill:divider:harness_switch";
/// `ChatItem.tool_name` encoding a journal notice card.
pub const DIVIDER_NOTICE: &str = "krill:divider:notice";

/// Prefix for `bot_chat_sessions.context_boundary_id` created by automatic session rollover.
pub const ROLLOVER_BOUNDARY_PREFIX: &str = "rollover:";

/// Cumulative wire byte budget per `poll_items` page (512 KiB, well under `ipc::MAX_FRAME`).
pub const MAX_CHAT_RESPONSE_BYTES: usize = 512 * 1024;
/// Default byte budget for [`BotChatJournal::continuation_context`] (128 KiB).
pub const DEFAULT_CONTINUATION_MAX_BYTES: usize = 128 * 1024;
/// Default row budget for [`BotChatJournal::continuation_context`] (256 rows).
pub const DEFAULT_CONTINUATION_MAX_ROWS: usize = 256;
/// Maximum byte length stored for single-line `first_prompt` / `last_message` previews.
const MAX_PREVIEW_BYTES: usize = 240;

/// Alias for [`StagedBotSwitch`] stored in `bot_chat_sessions.staged_switch_json`.
pub type StagedTargetSelection = StagedBotSwitch;

/// Native provider session/thread handle persisted per session for seamless `--resume` /
/// `thread/resume` and zero-loss switch-back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderHandle {
    pub provider: String,
    pub native_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leaf_uuid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_home: Option<String>,
    pub updated_at_ms: u64,
}

/// `item_key` prefix of rows copied from a legacy PTY session's native transcript.
pub(crate) const NATIVE_ITEM_KEY_PREFIX: &str = "native:";

/// Cross-provider handoff metadata persisted in `bot_chat_sessions.provider_handoff_json`.
///
/// Preserves the earliest non-empty handle chain across chained switches (`A -> B -> C`) so an
/// immediate switch-back (`C -> A`) with zero handles created since leaving `A`, no intervening
/// `/clear`, and matching `account_home` restores `A`'s native session with zero handoff prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderSwitchHandoff {
    pub origin_provider: String,
    pub from_provider: String,
    pub to_provider: String,
    #[serde(default)]
    pub previous_handles: Vec<ProviderHandle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_account_home: Option<String>,
    #[serde(default)]
    pub previous_context_boundary_id: String,
    #[serde(default)]
    pub previous_context_boundary_seq: u64,
    #[serde(default)]
    pub context_required: bool,
    pub switched_at_ms: u64,
}

/// Kind of a row stored in `bot_chat_items`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JournalItemKind {
    User,
    Assistant,
    Reasoning,
    ToolCall,
    ToolResult,
    Question,
    Permission,
    ContextClear,
    ContextRollover,
    HarnessSwitch,
    Notice,
}

impl JournalItemKind {
    /// Canonical storage string for `bot_chat_items.kind`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Reasoning => "reasoning",
            Self::ToolCall => "tool_call",
            Self::ToolResult => "tool_result",
            Self::Question => "question",
            Self::Permission => "permission",
            Self::ContextClear => "context_clear",
            Self::ContextRollover => "context_rollover",
            Self::HarnessSwitch => "harness_switch",
            Self::Notice => "notice",
        }
    }

    /// Parses a stored `bot_chat_items.kind` string.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "user" => Some(Self::User),
            "assistant" => Some(Self::Assistant),
            "reasoning" => Some(Self::Reasoning),
            "tool_call" => Some(Self::ToolCall),
            "tool_result" => Some(Self::ToolResult),
            "question" => Some(Self::Question),
            "permission" => Some(Self::Permission),
            "context_clear" => Some(Self::ContextClear),
            "context_rollover" => Some(Self::ContextRollover),
            "harness_switch" => Some(Self::HarnessSwitch),
            "notice" => Some(Self::Notice),
            _ => None,
        }
    }

    /// Returns `true` for synthetic divider/notice kinds excluded from transcript handoff.
    #[must_use]
    pub const fn is_divider(self) -> bool {
        matches!(
            self,
            Self::ContextClear | Self::ContextRollover | Self::HarnessSwitch | Self::Notice
        )
    }

    /// Maps this journal kind to the frozen wire [`ChatItemKind`].
    #[must_use]
    pub const fn to_chat_item_kind(self) -> ChatItemKind {
        match self {
            Self::User => ChatItemKind::User,
            Self::Assistant
            | Self::ContextClear
            | Self::ContextRollover
            | Self::HarnessSwitch
            | Self::Notice => ChatItemKind::Assistant,
            Self::Reasoning => ChatItemKind::Reasoning,
            Self::ToolCall => ChatItemKind::ToolCall,
            Self::ToolResult => ChatItemKind::ToolResult,
            Self::Question => ChatItemKind::Question,
            Self::Permission => ChatItemKind::Permission,
        }
    }
}

impl From<ChatItemKind> for JournalItemKind {
    fn from(kind: ChatItemKind) -> Self {
        match kind {
            ChatItemKind::User => Self::User,
            ChatItemKind::Assistant => Self::Assistant,
            ChatItemKind::Reasoning => Self::Reasoning,
            ChatItemKind::ToolCall => Self::ToolCall,
            ChatItemKind::ToolResult => Self::ToolResult,
            ChatItemKind::Question => Self::Question,
            ChatItemKind::Permission => Self::Permission,
        }
    }
}

/// Dispatch lifecycle state for a row in `bot_chat_submissions`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubmissionState {
    Queued,
    Dispatching,
    EchoObserved,
    Completed,
    Failed,
    Cancelled,
}

impl SubmissionState {
    /// Canonical storage string for `bot_chat_submissions.dispatch_state`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Dispatching => "dispatching",
            Self::EchoObserved => "echo_observed",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Parses a stored `dispatch_state` string.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "queued" => Some(Self::Queued),
            "dispatching" => Some(Self::Dispatching),
            "echo_observed" => Some(Self::EchoObserved),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "cancelled" | "canceled" => Some(Self::Cancelled),
            _ => None,
        }
    }

    /// Returns `true` while the submission is not yet in a terminal state.
    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Dispatching | Self::EchoObserved)
    }
}

/// Persisted session metadata row from `bot_chat_sessions`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalSessionRecord {
    pub session_id: SessionId,
    pub bot_id: BotId,
    pub kind: BotSessionKind,
    pub link_id: Option<String>,
    pub cwd: String,
    pub engine_mode: BotEngineMode,
    pub lifecycle: BotSessionLifecycle,
    pub provider: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: Option<Permission>,
    pub account_home: Option<String>,
    pub runtime_fence: u64,
    pub context_boundary_id: String,
    pub context_boundary_seq: u64,
    pub provider_handles: Vec<ProviderHandle>,
    pub provider_handoff: Option<ProviderSwitchHandoff>,
    pub staged_switch: Option<StagedTargetSelection>,
    pub label: String,
    pub label_source: String,
    pub first_prompt: Option<String>,
    pub last_message: Option<String>,
    pub last_error: Option<String>,
    pub context_usage: Option<ContextUsageSnapshot>,
    pub created_at_ms: u64,
    pub last_activity_at_ms: u64,
    pub last_owner_message_at_ms: u64,
    pub updated_at_ms: u64,
}

impl JournalSessionRecord {
    /// Projects this persisted journal row into a wire [`BotSessionSummary`].
    #[must_use]
    pub fn to_session_summary(&self, pid: u32, working: bool) -> BotSessionSummary {
        BotSessionSummary {
            session_id: self.session_id,
            bot_id: self.bot_id.clone(),
            link_id: self.link_id.clone(),
            pid,
            live: matches!(
                self.lifecycle,
                BotSessionLifecycle::Live | BotSessionLifecycle::PtyTakeover
            ),
            working,
            label: self.label.clone(),
            created_at_ms: self.created_at_ms,
            kind: self.kind,
            last_error: self.last_error.clone(),
            last_message: self.last_message.clone(),
            last_activity_at_ms: self.last_activity_at_ms,
            engine_mode: self.engine_mode,
            lifecycle: self.lifecycle,
            active_agent_id: (!self.provider.is_empty()).then(|| self.provider.clone()),
            staged_agent_id: self.staged_switch.as_ref().map(|s| s.agent_id.clone()),
        }
    }

    /// Returns `true` if switching to `target_provider` under `target_account_home` can
    /// zero-loss restore the previously preserved provider handle chain.
    #[must_use]
    pub fn can_restore_previous_provider_handle_chain(
        &self,
        target_provider: &str,
        target_account_home: Option<&str>,
    ) -> bool {
        can_restore_previous_provider_handle_chain(self, target_provider, target_account_home)
    }
}

/// Parameters for [`BotChatJournal::upsert_at_rest_session`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpsertAtRestSessionParams {
    pub session_id: SessionId,
    pub bot_id: BotId,
    pub kind: BotSessionKind,
    pub link_id: Option<String>,
    pub cwd: String,
    pub engine_mode: BotEngineMode,
    pub provider: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: Option<Permission>,
    pub account_home: Option<String>,
    pub label: String,
    pub label_source: String,
}

/// Input payload for [`BotChatJournal::append_item`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalItemInput {
    pub item_key: String,
    pub turn_id: String,
    pub fence: u64,
    pub kind: JournalItemKind,
    pub text: String,
    pub title: String,
    pub tool_name: String,
    pub tool_id: String,
    pub file_path: String,
    pub is_error: bool,
    pub multi_select: bool,
    pub options: Vec<ChatQuestionOption>,
    pub meta_json: String,
}

impl JournalItemInput {
    /// Builds a [`JournalItemInput`] from a normalized wire [`ChatItem`].
    #[must_use]
    pub fn from_chat_item(
        item_key: impl Into<String>,
        turn_id: impl Into<String>,
        fence: u64,
        item: &ChatItem,
    ) -> Self {
        Self {
            item_key: item_key.into(),
            turn_id: turn_id.into(),
            fence,
            kind: JournalItemKind::from(item.kind),
            text: item.text.clone(),
            title: item.title.clone(),
            tool_name: item.tool_name.clone(),
            tool_id: item.tool_id.clone(),
            file_path: item.file_path.clone(),
            is_error: item.is_error,
            multi_select: item.multi_select,
            options: item.options.clone(),
            meta_json: "{}".to_owned(),
        }
    }
}

/// Persisted item row read from `bot_chat_items`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalItemRecord {
    pub seq: u64,
    pub session_id: SessionId,
    pub item_key: String,
    pub turn_id: String,
    pub fence: u64,
    pub kind: JournalItemKind,
    pub text: String,
    pub title: String,
    pub tool_name: String,
    pub tool_id: String,
    pub file_path: String,
    pub is_error: bool,
    pub multi_select: bool,
    pub options: Vec<ChatQuestionOption>,
    pub meta_json: String,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

impl JournalItemRecord {
    /// Encodes this journal row into the wire [`ChatItem`] schema without altering frozen
    /// postcard layouts. Divider kinds encode via `tool_name = "krill:divider:*"`.
    #[must_use]
    pub fn to_chat_item(&self) -> ChatItem {
        let tool_name = match self.kind {
            JournalItemKind::ContextClear => DIVIDER_CONTEXT_CLEAR.to_owned(),
            JournalItemKind::ContextRollover => DIVIDER_CONTEXT_ROLLOVER.to_owned(),
            JournalItemKind::HarnessSwitch => DIVIDER_HARNESS_SWITCH.to_owned(),
            JournalItemKind::Notice => {
                if self.tool_name.starts_with(DIVIDER_TOOL_PREFIX)
                    || self
                        .tool_name
                        .starts_with(krill_proto::bots::CHAT_DELEGATION_ROW_PREFIX)
                {
                    clamp_utf8_bytes(&self.tool_name, MAX_TEXT).to_owned()
                } else {
                    DIVIDER_NOTICE.to_owned()
                }
            }
            _ => clamp_utf8_bytes(&self.tool_name, MAX_TEXT).to_owned(),
        };
        let options = self
            .options
            .iter()
            .take(MAX_QUESTION_OPTIONS)
            .map(|opt| ChatQuestionOption {
                label: clamp_utf8_bytes(&opt.label, MAX_TEXT).to_owned(),
                description: clamp_utf8_bytes(&opt.description, MAX_TEXT).to_owned(),
            })
            .collect();
        ChatItem {
            kind: self.kind.to_chat_item_kind(),
            text: clamp_utf8_bytes(&self.text, MAX_CHAT_TEXT).to_owned(),
            title: clamp_utf8_bytes(&self.title, MAX_TEXT).to_owned(),
            tool_name,
            tool_id: clamp_utf8_bytes(&self.tool_id, MAX_TEXT).to_owned(),
            file_path: clamp_utf8_bytes(&self.file_path, MAX_TEXT).to_owned(),
            is_error: self.is_error,
            multi_select: self.multi_select,
            options,
            at: if self.created_at_ms > 0 {
                self.created_at_ms.to_string()
            } else {
                String::new()
            },
            translated_text: None,
        }
    }
}

/// Persisted prompt submission row from `bot_chat_submissions`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotChatSubmission {
    pub submission_id: String,
    pub session_id: SessionId,
    pub fence: u64,
    pub prompt_text: String,
    pub dispatch_state: SubmissionState,
    pub echo_observed: bool,
    pub error_text: Option<String>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

/// Outcome of [`BotChatJournal::clear_chat`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClearChatOutcome {
    pub session: JournalSessionRecord,
    pub divider_seq: u64,
    pub context_boundary_id: String,
    pub runtime_fence: u64,
}

/// Reason an execution epoch ended and rolled over into a new epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EpisodeTriggerReason {
    ContextLimit,
    IdleGap,
    ManualClear,
}

impl EpisodeTriggerReason {
    /// Canonical storage string for `bot_episodes.trigger_reason`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ContextLimit => "context_limit",
            Self::IdleGap => "idle_gap",
            Self::ManualClear => "manual_clear",
        }
    }

    /// Parses a stored `bot_episodes.trigger_reason` string.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "context_limit" => Some(Self::ContextLimit),
            "idle_gap" => Some(Self::IdleGap),
            "manual_clear" => Some(Self::ManualClear),
            _ => None,
        }
    }
}

/// Persisted execution epoch summary row from `bot_episodes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalEpisodeRecord {
    pub id: i64,
    pub bot_id: BotId,
    pub session_id: SessionId,
    pub epoch_seq: u64,
    pub started_at_ms: u64,
    pub ended_at_ms: u64,
    pub trigger_reason: EpisodeTriggerReason,
    pub summary_text: String,
    pub item_seq_start: u64,
    pub item_seq_end: u64,
    pub context_usage_pct: Option<u8>,
}

/// Parameters for [`BotChatJournal::commit_rollover`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitRolloverParams {
    pub session_id: SessionId,
    /// Expected `bot_chat_sessions.runtime_fence` checked with CAS (`WHERE runtime_fence = ?`)
    /// so concurrent attempts cannot trigger duplicate rollovers.
    pub expected_runtime_fence: u64,
    /// Optional lower-bound sequence number (`seq >= exclude_from_seq`) excluded from the closing
    /// episode range (e.g. an incoming owner user message persisted safely before rollover).
    pub exclude_from_seq: Option<u64>,
    pub trigger_reason: EpisodeTriggerReason,
    pub summary_text: String,
    pub divider_title: String,
    pub context_usage_pct: Option<u8>,
}

/// Outcome of [`BotChatJournal::commit_rollover`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RolloverOutcome {
    pub session: JournalSessionRecord,
    pub episode: JournalEpisodeRecord,
    pub divider_seq: u64,
    pub context_boundary_id: String,
    pub runtime_fence: u64,
}

/// Parameters for [`BotChatJournal::commit_provider_switch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitProviderSwitchParams {
    pub session_id: SessionId,
    pub target_provider: String,
    pub target_engine_mode: BotEngineMode,
    pub model: FieldPatch<String>,
    pub effort: FieldPatch<String>,
    pub permission_mode: Option<Permission>,
    pub account_home: FieldPatch<String>,
    pub from_label: Option<String>,
    pub to_label: Option<String>,
}

/// Outcome of [`BotChatJournal::commit_provider_switch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchCommitOutcome {
    pub session: JournalSessionRecord,
    pub divider_seq: Option<u64>,
    pub restored_previous_handles: bool,
    pub switched_provider: bool,
}

/// High-bit tag identifying a `bot-chats.db` journal `seq` cursor (`1 << 50`),
/// strictly below `DB_PARTIAL` (`1 << 51`), `OPENCODE_END` (`1 << 52`), and JS
/// `Number.MAX_SAFE_INTEGER` (`2^53 - 1`), and disjoint from native file byte offsets.
pub(crate) const JOURNAL_CURSOR_TAG: u64 = 1_u64 << 50;
const JOURNAL_CURSOR_MASK: u64 = JOURNAL_CURSOR_TAG - 1;

/// Returns `true` if `cursor` carries [`JOURNAL_CURSOR_TAG`] (and not `OpenCode`'s higher tags).
#[must_use]
pub(crate) const fn is_journal_cursor(cursor: u64) -> bool {
    (cursor & JOURNAL_CURSOR_TAG) != 0 && cursor < (1_u64 << 51)
}

/// Encodes a journal `seq` into the tagged journal cursor namespace (`0` stays `0`).
#[must_use]
pub(crate) const fn encode_journal_cursor(seq: u64) -> u64 {
    if seq == 0 {
        0
    } else {
        JOURNAL_CURSOR_TAG | (seq & JOURNAL_CURSOR_MASK)
    }
}

/// Decodes a tagged (or legacy untagged) journal cursor back to its raw SQLite `seq`.
#[must_use]
pub(crate) const fn decode_journal_cursor(cursor: u64) -> u64 {
    if is_journal_cursor(cursor) {
        cursor & JOURNAL_CURSOR_MASK
    } else {
        cursor
    }
}

/// Formats the synthetic `ChatPollSnapshot.session_id` for a journal-backed bot session.
#[must_use]
pub fn synthetic_journal_session_id(session_id: SessionId) -> String {
    format!("{BOT_CHAT_JOURNAL_SESSION_PREFIX}{}", session_id.0)
}

/// Returns `true` if `session_id` identifies a journal-backed [`ChatPollSnapshot`].
#[must_use]
pub fn is_bot_chat_journal_session_id(session_id: &str) -> bool {
    session_id.starts_with(BOT_CHAT_JOURNAL_SESSION_PREFIX)
}

/// Returns `true` when switching `session` back to `target_provider` under `target_account_home`
/// can restore the previously preserved handle chain with zero transcript handoff:
/// 1. Zero handles were created on the current provider since leaving `origin_provider`.
/// 2. A non-empty `previous_handles` chain exists in `provider_handoff` for `target_provider`.
/// 3. No `/clear` intervened (`handoff.previous_context_boundary_seq == session.context_boundary_seq`).
/// 4. `target_account_home` matches `handoff.previous_account_home` and every restored handle.
#[must_use]
pub fn can_restore_previous_provider_handle_chain(
    session: &JournalSessionRecord,
    target_provider: &str,
    target_account_home: Option<&str>,
) -> bool {
    if !session.provider_handles.is_empty() {
        return false;
    }
    let Some(handoff) = session.provider_handoff.as_ref() else {
        return false;
    };
    if handoff.previous_handles.is_empty() {
        return false;
    }
    if normalize_provider(&handoff.origin_provider) != normalize_provider(target_provider) {
        return false;
    }
    if handoff.previous_context_boundary_seq != session.context_boundary_seq {
        return false;
    }
    let target_acct = normalize_opt_str(target_account_home);
    let prev_acct = normalize_opt_str(handoff.previous_account_home.as_deref());
    if prev_acct != target_acct {
        return false;
    }
    handoff
        .previous_handles
        .iter()
        .all(|h| normalize_opt_str(h.account_home.as_deref()) == target_acct)
}

/// Lazily opened SQLite journal backing bot sessions, unified chat items, dividers, and
/// crash-safe prompt submissions (`<state_dir>/bots/bot-chats.db`).
pub struct BotChatJournal {
    db_path: PathBuf,
    conn: Mutex<Option<Connection>>,
}

impl fmt::Debug for BotChatJournal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let open = self.conn.lock().is_ok_and(|g| g.is_some());
        f.debug_struct("BotChatJournal")
            .field("open", &open)
            .finish_non_exhaustive()
    }
}

impl BotChatJournal {
    /// Creates a lazy handle pointing at `db_path`. Opens zero connections until first query.
    #[must_use]
    pub fn new(db_path: PathBuf) -> Self {
        Self {
            db_path,
            conn: Mutex::new(None),
        }
    }

    /// Returns the filesystem path of the SQLite database file (`bot-chats.db`).
    #[must_use]
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Returns `true` if a SQLite connection is currently open.
    #[must_use]
    pub fn is_open(&self) -> bool {
        lock(&self.conn).is_some()
    }

    /// Returns `(db_path, total_changes)` for O(1) cache invalidation without opening SQLite.
    #[must_use]
    pub fn cache_stamp(&self) -> (&Path, u64) {
        let changes = lock(&self.conn)
            .as_ref()
            .map_or(0, Connection::total_changes);
        (&self.db_path, changes)
    }

    /// Checkpoints and truncates the WAL and closes the SQLite connection on planned shutdown.
    pub fn shutdown(&self) {
        let mut guard = lock(&self.conn);
        if let Some(conn) = guard.take() {
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
            drop(conn);
        }
    }

    // ---------- Session CRUD ----------

    /// Inserts a new `AtRest` session row, or updates an existing session's launch metadata and
    /// parks it `AtRest` while preserving its conversation items, boundary, and provider handles.
    pub fn upsert_at_rest_session(
        &self,
        params_in: &UpsertAtRestSessionParams,
        now_ms: u64,
    ) -> io::Result<JournalSessionRecord> {
        let provider = params_in.provider.trim();
        if provider.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "journal session provider must not be empty",
            ));
        }
        let sid_i64 = u64_to_i64(params_in.session_id.0);
        let ts_i64 = u64_to_i64(now_ms);
        let perm_str = params_in.permission_mode.map(permission_to_str);
        let label_source = if params_in.label_source.trim().is_empty() {
            "default"
        } else {
            params_in.label_source.trim()
        };

        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(sql_err)?;
            tx.execute(
                "INSERT INTO bot_chat_sessions (\
                    session_id, bot_id, kind, link_id, cwd, engine_mode, lifecycle, provider, \
                    model, effort, permission_mode, account_home, runtime_fence, \
                    context_boundary_id, context_boundary_seq, provider_handles_json, \
                    provider_handoff_json, staged_switch_json, label, label_source, \
                    first_prompt, last_message, last_error, context_usage_json, \
                    created_at_ms, last_activity_at_ms, updated_at_ms\
                 ) VALUES (\
                    ?1, ?2, ?3, ?4, ?5, ?6, 'at_rest', ?7, \
                    ?8, ?9, ?10, ?11, 1, \
                    '', 0, '[]', \
                    NULL, NULL, ?12, ?13, \
                    NULL, NULL, NULL, NULL, \
                    ?14, ?14, ?14\
                 ) \
                 ON CONFLICT(session_id) DO UPDATE SET \
                    bot_id = excluded.bot_id, \
                    kind = excluded.kind, \
                    link_id = excluded.link_id, \
                    cwd = excluded.cwd, \
                    engine_mode = excluded.engine_mode, \
                    lifecycle = 'at_rest', \
                    provider = excluded.provider, \
                    model = excluded.model, \
                    effort = excluded.effort, \
                    permission_mode = excluded.permission_mode, \
                    account_home = excluded.account_home, \
                    label = CASE WHEN excluded.label != '' THEN excluded.label ELSE bot_chat_sessions.label END, \
                    label_source = CASE WHEN excluded.label != '' THEN excluded.label_source ELSE bot_chat_sessions.label_source END, \
                    updated_at_ms = excluded.updated_at_ms",
                params![
                    sid_i64,
                    params_in.bot_id.as_str(),
                    params_in.kind.as_str(),
                    params_in.link_id.as_deref(),
                    params_in.cwd.as_str(),
                    params_in.engine_mode.as_str(),
                    provider,
                    params_in.model.as_deref(),
                    params_in.effort.as_deref(),
                    perm_str,
                    params_in.account_home.as_deref(),
                    params_in.label.as_str(),
                    label_source,
                    ts_i64,
                ],
            )
            .map_err(sql_err)?;
            let record = load_session_by_id(&tx, params_in.session_id)?
                .ok_or_else(|| io::Error::other("upserted bot chat session vanished"))?;
            tx.commit().map_err(sql_err)?;
            Ok(record)
        })
    }

    /// Loads a single session row by `session_id`, without opening SQLite if the DB does not exist.
    pub fn get_session(&self, session_id: SessionId) -> io::Result<Option<JournalSessionRecord>> {
        if !self.is_open() && !self.db_path.exists() {
            return Ok(None);
        }
        self.with_conn(|conn| load_session_by_id(conn, session_id))
    }

    /// Lists journal sessions, optionally filtered by `bot_id` and whether closed sessions are included.
    pub fn list_bot_sessions(
        &self,
        bot_id: Option<&BotId>,
        include_closed: bool,
    ) -> io::Result<Vec<JournalSessionRecord>> {
        if !self.is_open() && !self.db_path.exists() {
            return Ok(Vec::new());
        }
        self.with_conn(|conn| {
            let mut out = Vec::new();
            match (bot_id, include_closed) {
                (Some(bid), true) => {
                    let mut stmt = conn
                        .prepare(SQL_LIST_SESSIONS_BY_BOT_ALL)
                        .map_err(sql_err)?;
                    let rows = stmt
                        .query_map(params![bid.as_str()], row_to_session)
                        .map_err(sql_err)?;
                    for row in rows {
                        out.push(row.map_err(sql_err)?);
                    }
                }
                (Some(bid), false) => {
                    let mut stmt = conn
                        .prepare(SQL_LIST_SESSIONS_BY_BOT_OPEN)
                        .map_err(sql_err)?;
                    let rows = stmt
                        .query_map(params![bid.as_str()], row_to_session)
                        .map_err(sql_err)?;
                    for row in rows {
                        out.push(row.map_err(sql_err)?);
                    }
                }
                (None, true) => {
                    let mut stmt = conn.prepare(SQL_LIST_SESSIONS_ALL).map_err(sql_err)?;
                    let rows = stmt.query_map([], row_to_session).map_err(sql_err)?;
                    for row in rows {
                        out.push(row.map_err(sql_err)?);
                    }
                }
                (None, false) => {
                    let mut stmt = conn.prepare(SQL_LIST_SESSIONS_OPEN).map_err(sql_err)?;
                    let rows = stmt.query_map([], row_to_session).map_err(sql_err)?;
                    for row in rows {
                        out.push(row.map_err(sql_err)?);
                    }
                }
            }
            Ok(out)
        })
    }

    /// Finds the most recently active non-closed session for `(bot_id, link_id)`.
    pub fn find_session_by_link(
        &self,
        bot_id: &BotId,
        link_id: &str,
    ) -> io::Result<Option<JournalSessionRecord>> {
        if !self.is_open() && !self.db_path.exists() {
            return Ok(None);
        }
        let trimmed = link_id.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(SQL_FIND_SESSION_BY_LINK).map_err(sql_err)?;
            stmt.query_row(params![bot_id.as_str(), trimmed], row_to_session)
                .optional()
                .map_err(sql_err)
        })
    }

    /// Updates a session's lifecycle state, optional engine mode, and optional `last_error` patch.
    pub fn update_session_lifecycle(
        &self,
        session_id: SessionId,
        engine_mode: Option<BotEngineMode>,
        lifecycle: BotSessionLifecycle,
        last_error: FieldPatch<String>,
        now_ms: u64,
    ) -> io::Result<Option<JournalSessionRecord>> {
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(sql_err)?;
            let Some(mut session) = load_session_by_id(&tx, session_id)? else {
                return Ok(None);
            };
            if let Some(mode) = engine_mode {
                session.engine_mode = mode;
            }
            session.lifecycle = lifecycle;
            last_error.apply(&mut session.last_error);
            session.updated_at_ms = now_ms;
            tx.execute(
                "UPDATE bot_chat_sessions \
                 SET engine_mode = ?1, lifecycle = ?2, last_error = ?3, updated_at_ms = ?4 \
                 WHERE session_id = ?5",
                params![
                    session.engine_mode.as_str(),
                    session.lifecycle.as_str(),
                    session.last_error.as_deref(),
                    u64_to_i64(now_ms),
                    u64_to_i64(session_id.0),
                ],
            )
            .map_err(sql_err)?;
            tx.commit().map_err(sql_err)?;
            Ok(Some(session))
        })
    }

    /// Updates a session's display label and `label_source` (e.g. `"default"`, `"auto"`, `"user"`).
    pub fn update_session_label(
        &self,
        session_id: SessionId,
        label: &str,
        label_source: &str,
        now_ms: u64,
    ) -> io::Result<bool> {
        self.with_conn(|conn| {
            let updated = conn
                .execute(
                    "UPDATE bot_chat_sessions \
                     SET label = ?1, label_source = ?2, updated_at_ms = ?3 \
                     WHERE session_id = ?4",
                    params![
                        label,
                        label_source,
                        u64_to_i64(now_ms),
                        u64_to_i64(session_id.0),
                    ],
                )
                .map_err(sql_err)?;
            Ok(updated > 0)
        })
    }

    /// Patches a single session's `model`, `effort`, `permission_mode`, and `account_home`.
    pub fn update_session_options(
        &self,
        session_id: SessionId,
        model: FieldPatch<String>,
        effort: FieldPatch<String>,
        permission_mode: Option<Permission>,
        account_home: FieldPatch<String>,
        now_ms: u64,
    ) -> io::Result<Option<JournalSessionRecord>> {
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(sql_err)?;
            let Some(mut session) = load_session_by_id(&tx, session_id)? else {
                return Ok(None);
            };
            model.apply(&mut session.model);
            effort.apply(&mut session.effort);
            if let Some(perm) = permission_mode {
                session.permission_mode = Some(perm);
            }
            account_home.apply(&mut session.account_home);
            session.updated_at_ms = now_ms;
            tx.execute(
                "UPDATE bot_chat_sessions \
                 SET model = ?1, effort = ?2, permission_mode = ?3, account_home = ?4, \
                     updated_at_ms = ?5 \
                 WHERE session_id = ?6",
                params![
                    session.model.as_deref(),
                    session.effort.as_deref(),
                    session.permission_mode.map(permission_to_str),
                    session.account_home.as_deref(),
                    u64_to_i64(now_ms),
                    u64_to_i64(session_id.0),
                ],
            )
            .map_err(sql_err)?;
            tx.commit().map_err(sql_err)?;
            Ok(Some(session))
        })
    }

    /// Atomically updates all `AtRest` sessions belonging to `bot_id` (optionally scoped to
    /// `provider_filter`) in a single SQLite transaction.
    ///
    /// When `model` changes on a session and `effort` is [`FieldPatch::Unchanged`], dependent
    /// `effort` is automatically cleared to `None`.
    pub fn bulk_update_at_rest_options(
        &self,
        bot_id: &BotId,
        provider_filter: Option<&str>,
        model: &FieldPatch<String>,
        effort: &FieldPatch<String>,
        permission_mode: Option<Permission>,
        now_ms: u64,
    ) -> io::Result<usize> {
        if !self.is_open() && !self.db_path.exists() {
            return Ok(0);
        }
        let provider_norm = provider_filter.map(normalize_provider);
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(sql_err)?;
            let sql = format!(
                "SELECT {SESSION_SELECT_COLS} FROM bot_chat_sessions \
                 WHERE bot_id = ?1 AND lifecycle = 'at_rest'"
            );
            let mut stmt = tx.prepare(&sql).map_err(sql_err)?;
            let rows = stmt
                .query_map(params![bot_id.as_str()], row_to_session)
                .map_err(sql_err)?;
            let mut targets = Vec::new();
            for row in rows {
                let rec = row.map_err(sql_err)?;
                if let Some(ref want_provider) = provider_norm
                    && normalize_provider(&rec.provider) != *want_provider
                {
                    continue;
                }
                targets.push(rec);
            }
            drop(stmt);

            let mut updated = 0_usize;
            for mut rec in targets {
                let old_model = rec.model.clone();
                model.clone().apply(&mut rec.model);
                let model_changed = rec.model != old_model;
                if effort.is_unchanged() {
                    if model_changed {
                        rec.effort = None;
                    }
                } else {
                    effort.clone().apply(&mut rec.effort);
                }
                if let Some(perm) = permission_mode {
                    rec.permission_mode = Some(perm);
                }
                tx.execute(
                    "UPDATE bot_chat_sessions \
                     SET model = ?1, effort = ?2, permission_mode = ?3, updated_at_ms = ?4 \
                     WHERE session_id = ?5",
                    params![
                        rec.model.as_deref(),
                        rec.effort.as_deref(),
                        rec.permission_mode.map(permission_to_str),
                        u64_to_i64(now_ms),
                        u64_to_i64(rec.session_id.0),
                    ],
                )
                .map_err(sql_err)?;
                updated = updated.saturating_add(1);
            }
            tx.commit().map_err(sql_err)?;
            Ok(updated)
        })
    }

    /// Persists or clears a deferred provider/model/effort switch staged mid-turn.
    pub fn set_staged_switch(
        &self,
        session_id: SessionId,
        staged: Option<&StagedTargetSelection>,
        now_ms: u64,
    ) -> io::Result<bool> {
        let json = staged
            .map(serde_json::to_string)
            .transpose()
            .map_err(io::Error::other)?;
        self.with_conn(|conn| {
            let updated = conn
                .execute(
                    "UPDATE bot_chat_sessions \
                     SET staged_switch_json = ?1, updated_at_ms = ?2 \
                     WHERE session_id = ?3",
                    params![json, u64_to_i64(now_ms), u64_to_i64(session_id.0)],
                )
                .map_err(sql_err)?;
            Ok(updated > 0)
        })
    }

    /// Persists or clears the latest observed [`ContextUsageSnapshot`] for `session_id`.
    pub fn set_context_usage(
        &self,
        session_id: SessionId,
        usage: Option<&ContextUsageSnapshot>,
        now_ms: u64,
    ) -> io::Result<bool> {
        let json = usage
            .map(serde_json::to_string)
            .transpose()
            .map_err(io::Error::other)?;
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "UPDATE bot_chat_sessions \
                     SET context_usage_json = ?1, updated_at_ms = ?2 \
                     WHERE session_id = ?3",
                )
                .map_err(sql_err)?;
            let updated = stmt
                .execute(params![json, u64_to_i64(now_ms), u64_to_i64(session_id.0)])
                .map_err(sql_err)?;
            Ok(updated > 0)
        })
    }

    /// Records the timestamp of an explicit owner message without mutating `last_activity_at_ms`
    /// or touching any automated/tool/worker-mail counters.
    pub fn set_last_owner_message_at_ms(
        &self,
        session_id: SessionId,
        ts_ms: u64,
    ) -> io::Result<bool> {
        let ts_i64 = u64_to_i64(ts_ms);
        self.with_conn(|conn| {
            let updated = conn
                .execute(
                    "UPDATE bot_chat_sessions \
                     SET last_owner_message_at_ms = MAX(last_owner_message_at_ms, ?1), \
                         updated_at_ms = MAX(updated_at_ms, ?1) \
                     WHERE session_id = ?2",
                    params![ts_i64, u64_to_i64(session_id.0)],
                )
                .map_err(sql_err)?;
            Ok(updated > 0)
        })
    }

    /// Replaces the `provider_handles_json` list for `session_id`.
    pub fn set_provider_handles(
        &self,
        session_id: SessionId,
        handles: &[ProviderHandle],
        now_ms: u64,
    ) -> io::Result<bool> {
        let json = serde_json::to_string(handles).map_err(io::Error::other)?;
        self.with_conn(|conn| {
            let updated = conn
                .execute(
                    "UPDATE bot_chat_sessions \
                     SET provider_handles_json = ?1, updated_at_ms = ?2 \
                     WHERE session_id = ?3",
                    params![json, u64_to_i64(now_ms), u64_to_i64(session_id.0)],
                )
                .map_err(sql_err)?;
            Ok(updated > 0)
        })
    }

    /// Inserts or updates a single [`ProviderHandle`] (matching `(provider, native_id)`) in
    /// `session_id`'s handle chain and returns the updated list.
    pub fn upsert_provider_handle(
        &self,
        session_id: SessionId,
        handle: ProviderHandle,
        now_ms: u64,
    ) -> io::Result<Vec<ProviderHandle>> {
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(sql_err)?;
            let mut session = load_session_by_id(&tx, session_id)?.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("bot chat session not found: {}", session_id.0),
                )
            })?;
            let norm_prov = normalize_provider(&handle.provider);
            if let Some(existing) = session.provider_handles.iter_mut().find(|h| {
                normalize_provider(&h.provider) == norm_prov && h.native_id == handle.native_id
            }) {
                *existing = handle;
            } else {
                session.provider_handles.push(handle);
            }
            let json =
                serde_json::to_string(&session.provider_handles).map_err(io::Error::other)?;
            tx.execute(
                "UPDATE bot_chat_sessions \
                 SET provider_handles_json = ?1, updated_at_ms = ?2 \
                 WHERE session_id = ?3",
                params![json, u64_to_i64(now_ms), u64_to_i64(session_id.0)],
            )
            .map_err(sql_err)?;
            tx.commit().map_err(sql_err)?;
            Ok(session.provider_handles)
        })
    }

    /// Marks `session_id` as `Closed` and clears any staged switch.
    pub fn mark_closed(&self, session_id: SessionId, now_ms: u64) -> io::Result<bool> {
        self.with_conn(|conn| {
            let updated = conn
                .execute(
                    "UPDATE bot_chat_sessions \
                     SET lifecycle = 'closed', staged_switch_json = NULL, updated_at_ms = ?1 \
                     WHERE session_id = ?2",
                    params![u64_to_i64(now_ms), u64_to_i64(session_id.0)],
                )
                .map_err(sql_err)?;
            Ok(updated > 0)
        })
    }

    /// Deletes all sessions (and cascaded items/submissions) belonging to `bot_id`.
    pub fn delete_bot_sessions(&self, bot_id: &BotId) -> io::Result<usize> {
        if !self.is_open() && !self.db_path.exists() {
            return Ok(0);
        }
        self.with_conn(|conn| {
            let deleted = conn
                .execute(
                    "DELETE FROM bot_chat_sessions WHERE bot_id = ?1",
                    params![bot_id.as_str()],
                )
                .map_err(sql_err)?;
            Ok(deleted)
        })
    }

    // ---------- Items Append & Incremental Polling ----------

    /// Appends or idempotently updates a journal item deduplicated by `(session_id, item_key)`,
    /// returning its monotonic `seq`.
    pub fn append_item(
        &self,
        session_id: SessionId,
        item: &JournalItemInput,
        now_ms: u64,
    ) -> io::Result<u64> {
        let key = item.item_key.trim();
        if key.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "journal item_key must not be empty",
            ));
        }
        let text = clamp_utf8_bytes(&item.text, MAX_CHAT_TEXT);
        let title = clamp_utf8_bytes(&item.title, MAX_TEXT);
        let tool_name = clamp_utf8_bytes(&item.tool_name, MAX_TEXT);
        let tool_id = clamp_utf8_bytes(&item.tool_id, MAX_TEXT);
        let file_path = clamp_utf8_bytes(&item.file_path, MAX_TEXT);
        let options_json: std::borrow::Cow<'static, str> = if item.options.is_empty() {
            std::borrow::Cow::Borrowed("[]")
        } else {
            let bounded_opts: Vec<ChatQuestionOption> = item
                .options
                .iter()
                .take(MAX_QUESTION_OPTIONS)
                .map(|o| ChatQuestionOption {
                    label: clamp_utf8_bytes(&o.label, MAX_TEXT).to_owned(),
                    description: clamp_utf8_bytes(&o.description, MAX_TEXT).to_owned(),
                })
                .collect();
            std::borrow::Cow::Owned(serde_json::to_string(&bounded_opts).map_err(io::Error::other)?)
        };
        let meta_json = if item.meta_json.trim().is_empty() {
            "{}"
        } else {
            item.meta_json.as_str()
        };
        let sid_i64 = u64_to_i64(session_id.0);
        let ts_i64 = u64_to_i64(now_ms);

        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(sql_err)?;
            let seq_i64: i64 = {
                let mut stmt = tx.prepare(SQL_UPSERT_ITEM).map_err(sql_err)?;
                stmt.query_row(
                    params![
                        sid_i64,
                        key,
                        item.turn_id.as_str(),
                        u64_to_i64(item.fence),
                        item.kind.as_str(),
                        text,
                        title,
                        tool_name,
                        tool_id,
                        file_path,
                        i64::from(item.is_error),
                        i64::from(item.multi_select),
                        options_json.as_ref(),
                        meta_json,
                        ts_i64,
                    ],
                    |row| row.get(0),
                )
                .map_err(sql_err)?
            };

            let preview = (!text.trim_start().starts_with("[Krill orchestration]"))
                .then(|| single_line_preview(text))
                .flatten();
            let is_user_or_assistant = matches!(
                item.kind,
                JournalItemKind::User | JournalItemKind::Assistant
            );
            let first_prompt_cand = (item.kind == JournalItemKind::User)
                .then_some(preview.as_deref())
                .flatten();
            let last_msg_cand = is_user_or_assistant.then_some(preview.as_deref()).flatten();

            {
                let mut stmt = tx.prepare(SQL_TOUCH_SESSION_ON_ITEM).map_err(sql_err)?;
                stmt.execute(params![first_prompt_cand, last_msg_cand, ts_i64, sid_i64])
                    .map_err(sql_err)?;
            }

            tx.commit().map_err(sql_err)?;
            Ok(i64_to_u64(seq_i64))
        })
    }

    /// Incrementally polls committed journal items strictly after `after_seq` for `session_id`,
    /// bounded by [`MAX_CHAT_ITEMS`] (128) and [`MAX_CHAT_RESPONSE_BYTES`] (512 KiB).
    ///
    /// Returns `Ok(None)` when `session_id` has no row in `bot_chat_sessions`.
    pub fn poll_items(
        &self,
        session_id: SessionId,
        after_seq: u64,
    ) -> io::Result<Option<ChatPollSnapshot>> {
        self.poll_items_bounded(session_id, after_seq, None)
    }

    /// Same as [`Self::poll_items`], with an optional inclusive upper bound `end_seq` for exact
    /// page replay (e.g. Mobile PWA pagination).
    pub fn poll_items_bounded(
        &self,
        session_id: SessionId,
        after_seq: u64,
        end_seq: Option<u64>,
    ) -> io::Result<Option<ChatPollSnapshot>> {
        let after_seq = decode_journal_cursor(after_seq);
        let end_seq = end_seq.map(decode_journal_cursor);
        if !self.is_open() && !self.db_path.exists() {
            return Ok(None);
        }
        let db_path_str = clamp_utf8_bytes(&self.db_path.to_string_lossy(), MAX_TEXT).to_owned();
        let synth_sid =
            clamp_utf8_bytes(&synthetic_journal_session_id(session_id), MAX_TEXT).to_owned();

        self.with_conn(|conn| {
            let Some(session) = load_session_by_id(conn, session_id)? else {
                return Ok(None);
            };
            poll_items_for_session_conn(conn, &session, after_seq, end_seq, db_path_str, synth_sid)
                .map(Some)
        })
    }

    /// Same as [`Self::poll_items_bounded`], reusing an already-loaded [`JournalSessionRecord`]
    /// to avoid duplicate `bot_chat_sessions` lookups.
    pub fn poll_items_bounded_for_session(
        &self,
        session: &JournalSessionRecord,
        after_seq: u64,
        end_seq: Option<u64>,
    ) -> io::Result<ChatPollSnapshot> {
        self.poll_items_bounded_for_session_with_origins(session, after_seq, end_seq)
            .map(|(snap, _)| snap)
    }

    /// Like [`Self::poll_items_bounded_for_session`], also returning per-item immutable
    /// [`crate::agent_history::chat::ChatItemOrigin`]s (`id = seq`, `start_offset = encode_journal_cursor(seq - 1)`).
    pub(crate) fn poll_items_bounded_for_session_with_origins(
        &self,
        session: &JournalSessionRecord,
        after_seq: u64,
        end_seq: Option<u64>,
    ) -> io::Result<(
        ChatPollSnapshot,
        Vec<crate::agent_history::chat::ChatItemOrigin>,
    )> {
        let after_seq = decode_journal_cursor(after_seq);
        let end_seq = end_seq.map(decode_journal_cursor);
        let db_path_str = clamp_utf8_bytes(&self.db_path.to_string_lossy(), MAX_TEXT).to_owned();
        let synth_sid =
            clamp_utf8_bytes(&synthetic_journal_session_id(session.session_id), MAX_TEXT)
                .to_owned();
        self.with_conn(|conn| {
            poll_items_for_session_conn_with_origins(
                conn,
                session,
                after_seq,
                end_seq,
                db_path_str,
                synth_sid,
            )
        })
    }

    /// Reads a bounded tail page backwards from `before_seq` (or latest when `None`), returning
    /// `(snapshot, start_cursor)` where `start_cursor == 0` indicates the start of history and
    /// `poll_items_bounded(session_id, start_cursor, Some(snapshot.next_offset))` replays the
    /// exact page.
    pub fn latest_items_page(
        &self,
        session_id: SessionId,
        before_seq: Option<u64>,
    ) -> io::Result<Option<(ChatPollSnapshot, u64)>> {
        let before_seq = before_seq.map(decode_journal_cursor);
        if !self.is_open() && !self.db_path.exists() {
            return Ok(None);
        }
        let db_path_str = clamp_utf8_bytes(&self.db_path.to_string_lossy(), MAX_TEXT).to_owned();
        let synth_sid =
            clamp_utf8_bytes(&synthetic_journal_session_id(session_id), MAX_TEXT).to_owned();

        self.with_conn(|conn| {
            let Some(session) = load_session_by_id(conn, session_id)? else {
                return Ok(None);
            };
            latest_items_page_for_session_conn(conn, &session, before_seq, db_path_str, synth_sid)
                .map(Some)
        })
    }

    /// Same as [`Self::latest_items_page`], reusing an already-loaded [`JournalSessionRecord`]
    /// to avoid duplicate `bot_chat_sessions` lookups.
    pub fn latest_items_page_for_session(
        &self,
        session: &JournalSessionRecord,
        before_seq: Option<u64>,
    ) -> io::Result<(ChatPollSnapshot, u64)> {
        let (snap, start, _) =
            self.latest_items_page_for_session_with_origins(session, before_seq)?;
        Ok((snap, start))
    }

    /// Like [`Self::latest_items_page_for_session`], also returning per-item immutable
    /// [`crate::agent_history::chat::ChatItemOrigin`]s (`id = seq`, `start_offset = encode_journal_cursor(seq - 1)`).
    pub(crate) fn latest_items_page_for_session_with_origins(
        &self,
        session: &JournalSessionRecord,
        before_seq: Option<u64>,
    ) -> io::Result<(
        ChatPollSnapshot,
        u64,
        Vec<crate::agent_history::chat::ChatItemOrigin>,
    )> {
        let before_seq = before_seq.map(decode_journal_cursor);
        let db_path_str = clamp_utf8_bytes(&self.db_path.to_string_lossy(), MAX_TEXT).to_owned();
        let synth_sid =
            clamp_utf8_bytes(&synthetic_journal_session_id(session.session_id), MAX_TEXT)
                .to_owned();
        self.with_conn(|conn| {
            latest_items_page_for_session_conn_with_origins(
                conn,
                session,
                before_seq,
                db_path_str,
                synth_sid,
            )
        })
    }

    // ---------- /clear & In-Place Provider Switching ----------

    /// Advances `runtime_fence`, appends a visible `context_clear` divider row without deleting
    /// history, advances `context_boundary_seq` to the divider, clears provider handles/handoff,
    /// and parks the session `AtRest`.
    pub fn clear_chat(
        &self,
        session_id: SessionId,
        title: Option<&str>,
        now_ms: u64,
    ) -> io::Result<ClearChatOutcome> {
        let divider_title = title
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Context cleared");
        let sid_i64 = u64_to_i64(session_id.0);
        let ts_i64 = u64_to_i64(now_ms);

        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(sql_err)?;
            let session = load_session_by_id(&tx, session_id)?.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("bot chat session not found: {}", session_id.0),
                )
            })?;
            let new_fence = session.runtime_fence.saturating_add(1);
            record_epoch_episode_if_nonempty(
                &tx,
                &session,
                EpisodeTriggerReason::ManualClear,
                "",
                None,
                None,
                now_ms,
            )?;
            let boundary_id = format!("clear:{now_ms}:{new_fence}");
            let item_key = format!("divider:clear:{new_fence}:{now_ms}");
            let meta_json = serde_json::json!({
                "boundary_id": boundary_id,
                "fence": new_fence,
            })
            .to_string();

            let divider_seq_i64: i64 = tx
                .query_row(
                    "INSERT INTO bot_chat_items (\
                        session_id, item_key, turn_id, fence, kind, text, title, \
                        tool_name, tool_id, file_path, is_error, multi_select, \
                        options_json, meta_json, created_at_ms, updated_at_ms\
                     ) VALUES (\
                        ?1, ?2, '', ?3, 'context_clear', ?4, ?4, \
                        ?5, '', '', 0, 0, \
                        '[]', ?6, ?7, ?7\
                     ) RETURNING seq",
                    params![
                        sid_i64,
                        item_key,
                        u64_to_i64(new_fence),
                        clamp_utf8_bytes(divider_title, MAX_TEXT),
                        DIVIDER_CONTEXT_CLEAR,
                        meta_json,
                        ts_i64,
                    ],
                    |row| row.get(0),
                )
                .map_err(sql_err)?;
            let divider_seq = i64_to_u64(divider_seq_i64);

            tx.execute(
                "UPDATE bot_chat_sessions \
                 SET lifecycle = 'at_rest', \
                     runtime_fence = ?1, \
                     context_boundary_id = ?2, \
                     context_boundary_seq = ?3, \
                     provider_handles_json = '[]', \
                     provider_handoff_json = NULL, \
                     staged_switch_json = NULL, \
                     context_usage_json = NULL, \
                     last_error = NULL, \
                     last_activity_at_ms = MAX(last_activity_at_ms, ?4), \
                     updated_at_ms = ?4 \
                 WHERE session_id = ?5",
                params![
                    u64_to_i64(new_fence),
                    boundary_id.as_str(),
                    divider_seq_i64,
                    ts_i64,
                    sid_i64,
                ],
            )
            .map_err(sql_err)?;

            let updated = load_session_by_id(&tx, session_id)?
                .ok_or_else(|| io::Error::other("cleared bot chat session vanished"))?;
            tx.commit().map_err(sql_err)?;

            Ok(ClearChatOutcome {
                session: updated,
                divider_seq,
                context_boundary_id: boundary_id,
                runtime_fence: new_fence,
            })
        })
    }

    /// Commits an in-place provider switch on `session_id`, performing zero-loss switch-back
    /// restoration when [`can_restore_previous_provider_handle_chain`] holds, or a forward switch
    /// preserving the earliest handle chain and appending a `harness_switch` divider.
    pub fn commit_provider_switch(
        &self,
        params_in: &CommitProviderSwitchParams,
        now_ms: u64,
    ) -> io::Result<SwitchCommitOutcome> {
        let target_provider = params_in.target_provider.trim();
        if target_provider.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "target_provider must not be empty",
            ));
        }
        let sid_i64 = u64_to_i64(params_in.session_id.0);
        let ts_i64 = u64_to_i64(now_ms);

        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(sql_err)?;
            let session = load_session_by_id(&tx, params_in.session_id)?.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("bot chat session not found: {}", params_in.session_id.0),
                )
            })?;

            let mut next_account_home = session.account_home.clone();
            params_in.account_home.clone().apply(&mut next_account_home);

            let same_provider =
                normalize_provider(&session.provider) == normalize_provider(target_provider);
            let same_account = normalize_opt_str(session.account_home.as_deref())
                == normalize_opt_str(next_account_home.as_deref());

            let mut next_model = if same_provider {
                session.model.clone()
            } else {
                None
            };
            params_in.model.clone().apply(&mut next_model);

            let mut next_effort = if same_provider {
                session.effort.clone()
            } else {
                None
            };
            params_in.effort.clone().apply(&mut next_effort);

            let next_permission = params_in.permission_mode.or(session.permission_mode);

            if same_provider && same_account {
                tx.execute(
                    "UPDATE bot_chat_sessions \
                     SET engine_mode = ?1, model = ?2, effort = ?3, permission_mode = ?4, \
                         staged_switch_json = NULL, updated_at_ms = ?5 \
                     WHERE session_id = ?6",
                    params![
                        params_in.target_engine_mode.as_str(),
                        next_model.as_deref(),
                        next_effort.as_deref(),
                        next_permission.map(permission_to_str),
                        ts_i64,
                        sid_i64,
                    ],
                )
                .map_err(sql_err)?;
                let updated = load_session_by_id(&tx, params_in.session_id)?
                    .ok_or_else(|| io::Error::other("updated bot chat session vanished"))?;
                tx.commit().map_err(sql_err)?;
                return Ok(SwitchCommitOutcome {
                    session: updated,
                    divider_seq: None,
                    restored_previous_handles: false,
                    switched_provider: false,
                });
            }

            let new_fence = session.runtime_fence.saturating_add(1);
            let from_label = params_in
                .from_label
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&session.provider);
            let to_label = params_in
                .to_label
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(target_provider);

            let restored = can_restore_previous_provider_handle_chain(
                &session,
                target_provider,
                next_account_home.as_deref(),
            );

            let (
                next_boundary_id,
                next_boundary_seq,
                next_handles,
                next_handoff,
                divider_title,
                meta_json,
            ) = if restored {
                let prev = session
                    .provider_handoff
                    .as_ref()
                    .ok_or_else(|| io::Error::other("missing handoff during restore"))?;
                let title = format!("Switched back to {to_label}");
                let meta = serde_json::json!({
                    "from": session.provider,
                    "to": target_provider,
                    "restored": true,
                    "fence": new_fence,
                })
                .to_string();
                (
                    prev.previous_context_boundary_id.clone(),
                    prev.previous_context_boundary_seq,
                    prev.previous_handles.clone(),
                    None,
                    title,
                    meta,
                )
            } else {
                let (
                    origin_provider,
                    previous_handles,
                    previous_account_home,
                    previous_context_boundary_id,
                    previous_context_boundary_seq,
                ) = if !session.provider_handles.is_empty() {
                    (
                        session.provider.clone(),
                        session.provider_handles.clone(),
                        session.account_home.clone(),
                        session.context_boundary_id.clone(),
                        session.context_boundary_seq,
                    )
                } else if let Some(prev) = session.provider_handoff.as_ref()
                    && !prev.previous_handles.is_empty()
                    && prev.previous_context_boundary_seq == session.context_boundary_seq
                {
                    (
                        prev.origin_provider.clone(),
                        prev.previous_handles.clone(),
                        prev.previous_account_home.clone(),
                        prev.previous_context_boundary_id.clone(),
                        prev.previous_context_boundary_seq,
                    )
                } else {
                    (
                        session.provider.clone(),
                        Vec::new(),
                        session.account_home.clone(),
                        session.context_boundary_id.clone(),
                        session.context_boundary_seq,
                    )
                };

                let new_boundary_id = format!("switch:{now_ms}:{new_fence}:{target_provider}");
                let handoff = ProviderSwitchHandoff {
                    origin_provider,
                    from_provider: session.provider.clone(),
                    to_provider: target_provider.to_owned(),
                    previous_handles,
                    previous_account_home,
                    previous_context_boundary_id,
                    previous_context_boundary_seq,
                    context_required: true,
                    switched_at_ms: now_ms,
                };
                let title = format!("Switched from {from_label} to {to_label}");
                let meta = serde_json::json!({
                    "from": session.provider,
                    "to": target_provider,
                    "restored": false,
                    "fence": new_fence,
                    "boundary_id": new_boundary_id,
                })
                .to_string();
                (
                    new_boundary_id,
                    session.context_boundary_seq,
                    Vec::new(),
                    Some(handoff),
                    title,
                    meta,
                )
            };

            let item_key = format!("divider:switch:{new_fence}:{now_ms}");
            let divider_seq_i64: i64 = tx
                .query_row(
                    "INSERT INTO bot_chat_items (\
                        session_id, item_key, turn_id, fence, kind, text, title, \
                        tool_name, tool_id, file_path, is_error, multi_select, \
                        options_json, meta_json, created_at_ms, updated_at_ms\
                     ) VALUES (\
                        ?1, ?2, '', ?3, 'harness_switch', ?4, ?4, \
                        ?5, '', '', 0, 0, \
                        '[]', ?6, ?7, ?7\
                     ) RETURNING seq",
                    params![
                        sid_i64,
                        item_key,
                        u64_to_i64(new_fence),
                        clamp_utf8_bytes(&divider_title, MAX_TEXT),
                        DIVIDER_HARNESS_SWITCH,
                        meta_json,
                        ts_i64,
                    ],
                    |row| row.get(0),
                )
                .map_err(sql_err)?;
            let divider_seq = i64_to_u64(divider_seq_i64);

            let handles_json = serde_json::to_string(&next_handles).map_err(io::Error::other)?;
            let handoff_json = next_handoff
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(io::Error::other)?;

            tx.execute(
                "UPDATE bot_chat_sessions \
                 SET provider = ?1, \
                     engine_mode = ?2, \
                     lifecycle = 'at_rest', \
                     model = ?3, \
                     effort = ?4, \
                     permission_mode = ?5, \
                     account_home = ?6, \
                     runtime_fence = ?7, \
                     context_boundary_id = ?8, \
                     context_boundary_seq = ?9, \
                     provider_handles_json = ?10, \
                     provider_handoff_json = ?11, \
                     staged_switch_json = NULL, \
                     context_usage_json = NULL, \
                     last_error = NULL, \
                     last_activity_at_ms = MAX(last_activity_at_ms, ?12), \
                     updated_at_ms = ?12 \
                 WHERE session_id = ?13",
                params![
                    target_provider,
                    params_in.target_engine_mode.as_str(),
                    next_model.as_deref(),
                    next_effort.as_deref(),
                    next_permission.map(permission_to_str),
                    next_account_home.as_deref(),
                    u64_to_i64(new_fence),
                    next_boundary_id.as_str(),
                    u64_to_i64(next_boundary_seq),
                    handles_json,
                    handoff_json,
                    ts_i64,
                    sid_i64,
                ],
            )
            .map_err(sql_err)?;

            let updated = load_session_by_id(&tx, params_in.session_id)?
                .ok_or_else(|| io::Error::other("switched bot chat session vanished"))?;
            tx.commit().map_err(sql_err)?;

            Ok(SwitchCommitOutcome {
                session: updated,
                divider_seq: Some(divider_seq),
                restored_previous_handles: restored,
                switched_provider: true,
            })
        })
    }

    /// Atomically closes the current execution epoch by verifying `expected_runtime_fence` (CAS),
    /// recording a `bot_episodes` row, appending a `krill:divider:context_rollover` divider,
    /// advancing `runtime_fence` and `context_boundary_seq`, clearing provider handles and
    /// `context_usage`, and parking the session `AtRest` under the **same `session_id`**.
    ///
    /// Returns [`io::ErrorKind::AlreadyExists`] without writing any episode or divider row when
    /// the stored `runtime_fence` no longer matches `params_in.expected_runtime_fence`.
    pub fn commit_rollover(
        &self,
        params_in: &CommitRolloverParams,
        now_ms: u64,
    ) -> io::Result<RolloverOutcome> {
        let sid_i64 = u64_to_i64(params_in.session_id.0);
        let ts_i64 = u64_to_i64(now_ms);
        let expected_fence_i64 = u64_to_i64(params_in.expected_runtime_fence);
        let divider_title = if params_in.divider_title.trim().is_empty() {
            "Context rolled over"
        } else {
            params_in.divider_title.trim()
        };

        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(sql_err)?;
            let session = load_session_by_id(&tx, params_in.session_id)?.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("bot chat session not found: {}", params_in.session_id.0),
                )
            })?;
            if session.runtime_fence != params_in.expected_runtime_fence {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!(
                        "stale runtime_fence for session {}: expected {}, actual {}",
                        params_in.session_id.0,
                        params_in.expected_runtime_fence,
                        session.runtime_fence
                    ),
                ));
            }

            let episode = insert_episode_row(
                &tx,
                &session,
                params_in.trigger_reason,
                &params_in.summary_text,
                params_in.context_usage_pct,
                params_in.exclude_from_seq,
                now_ms,
            )?;

            let new_fence = session.runtime_fence.saturating_add(1);
            let reason = params_in.trigger_reason.as_str();
            let boundary_id = format!("{ROLLOVER_BOUNDARY_PREFIX}{now_ms}:{new_fence}:{reason}");
            let item_key = format!("divider:rollover:{new_fence}:{now_ms}");
            let meta_json = serde_json::json!({
                "boundary_id": boundary_id,
                "fence": new_fence,
                "reason": reason,
                "epoch_seq": episode.epoch_seq,
                "episode_id": episode.id,
                "context_usage_pct": params_in.context_usage_pct,
            })
            .to_string();

            let divider_seq_i64: i64 = tx
                .query_row(
                    "INSERT INTO bot_chat_items (\
                        session_id, item_key, turn_id, fence, kind, text, title, \
                        tool_name, tool_id, file_path, is_error, multi_select, \
                        options_json, meta_json, created_at_ms, updated_at_ms\
                     ) VALUES (\
                        ?1, ?2, '', ?3, 'context_rollover', ?4, ?4, \
                        ?5, '', '', 0, 0, \
                        '[]', ?6, ?7, ?7\
                     ) RETURNING seq",
                    params![
                        sid_i64,
                        item_key,
                        u64_to_i64(new_fence),
                        clamp_utf8_bytes(divider_title, MAX_TEXT),
                        DIVIDER_CONTEXT_ROLLOVER,
                        meta_json,
                        ts_i64,
                    ],
                    |row| row.get(0),
                )
                .map_err(sql_err)?;
            let divider_seq = i64_to_u64(divider_seq_i64);

            let updated_rows = tx
                .execute(
                    "UPDATE bot_chat_sessions \
                     SET lifecycle = 'at_rest', \
                         runtime_fence = ?1, \
                         context_boundary_id = ?2, \
                         context_boundary_seq = ?3, \
                         provider_handles_json = '[]', \
                         provider_handoff_json = NULL, \
                         staged_switch_json = NULL, \
                         context_usage_json = NULL, \
                         last_error = NULL, \
                         last_activity_at_ms = MAX(last_activity_at_ms, ?4), \
                         updated_at_ms = ?4 \
                     WHERE session_id = ?5 AND runtime_fence = ?6",
                    params![
                        u64_to_i64(new_fence),
                        boundary_id.as_str(),
                        divider_seq_i64,
                        ts_i64,
                        sid_i64,
                        expected_fence_i64,
                    ],
                )
                .map_err(sql_err)?;
            if updated_rows == 0 {
                // Dropping `tx` without commit rolls back the episode and divider inserts cleanly.
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!(
                        "runtime_fence changed during rollover for session {}",
                        params_in.session_id.0
                    ),
                ));
            }

            let updated = load_session_by_id(&tx, params_in.session_id)?
                .ok_or_else(|| io::Error::other("rolled-over bot chat session vanished"))?;
            tx.commit().map_err(sql_err)?;

            Ok(RolloverOutcome {
                session: updated,
                episode,
                divider_seq,
                context_boundary_id: boundary_id,
                runtime_fence: new_fence,
            })
        })
    }

    /// Inserts an execution epoch summary row into `bot_episodes` for `session_id`.
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors explicit bot_episodes row columns"
    )]
    pub fn record_episode(
        &self,
        session_id: SessionId,
        trigger_reason: EpisodeTriggerReason,
        summary_text: &str,
        started_at_ms: u64,
        ended_at_ms: u64,
        item_seq_start: u64,
        item_seq_end: u64,
        context_usage_pct: Option<u8>,
    ) -> io::Result<JournalEpisodeRecord> {
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(sql_err)?;
            let session = load_session_by_id(&tx, session_id)?.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("bot chat session not found: {}", session_id.0),
                )
            })?;
            let next_epoch_i64: i64 = tx
                .query_row(
                    "SELECT COALESCE(MAX(epoch_seq), 0) + 1 FROM bot_episodes WHERE session_id = ?1",
                    params![u64_to_i64(session_id.0)],
                    |row| row.get(0),
                )
                .map_err(sql_err)?;
            let pct_i64 = context_usage_pct.map(i64::from);
            let id: i64 = tx
                .query_row(
                    "INSERT INTO bot_episodes (\
                        bot_id, session_id, epoch_seq, started_at_ms, ended_at_ms, \
                        trigger_reason, summary_text, item_seq_start, item_seq_end, \
                        context_usage_pct\
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) \
                     RETURNING id",
                    params![
                        session.bot_id.as_str(),
                        u64_to_i64(session_id.0),
                        next_epoch_i64,
                        u64_to_i64(started_at_ms),
                        u64_to_i64(ended_at_ms),
                        trigger_reason.as_str(),
                        summary_text,
                        u64_to_i64(item_seq_start),
                        u64_to_i64(item_seq_end),
                        pct_i64,
                    ],
                    |row| row.get(0),
                )
                .map_err(sql_err)?;
            tx.commit().map_err(sql_err)?;
            Ok(JournalEpisodeRecord {
                id,
                bot_id: session.bot_id,
                session_id,
                epoch_seq: i64_to_u64(next_epoch_i64),
                started_at_ms,
                ended_at_ms,
                trigger_reason,
                summary_text: summary_text.to_owned(),
                item_seq_start,
                item_seq_end,
                context_usage_pct,
            })
        })
    }

    /// Returns the most recent persisted episode for `session_id`, if any.
    pub fn latest_episode(
        &self,
        session_id: SessionId,
    ) -> io::Result<Option<JournalEpisodeRecord>> {
        if !self.is_open() && !self.db_path.exists() {
            return Ok(None);
        }
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {EPISODE_SELECT_COLS} FROM bot_episodes \
                     WHERE session_id = ?1 \
                     ORDER BY epoch_seq DESC, id DESC LIMIT 1"
                ))
                .map_err(sql_err)?;
            stmt.query_row(params![u64_to_i64(session_id.0)], row_to_episode)
                .optional()
                .map_err(sql_err)
        })
    }

    /// Returns `true` when at least one non-divider conversation message (`user` or `assistant`)
    /// exists strictly after `after_seq`.
    pub fn has_conversation_items_after(
        &self,
        session_id: SessionId,
        after_seq: u64,
    ) -> io::Result<bool> {
        if !self.is_open() && !self.db_path.exists() {
            return Ok(false);
        }
        self.with_conn(|conn| {
            let found: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM bot_chat_items \
                     WHERE session_id = ?1 \
                       AND seq > ?2 \
                       AND kind IN ('user', 'assistant') \
                     LIMIT 1",
                    params![u64_to_i64(session_id.0), u64_to_i64(after_seq)],
                    |row| row.get(0),
                )
                .optional()
                .map_err(sql_err)?;
            Ok(found.is_some())
        })
    }

    /// Returns up to `limit` recent `user`/`assistant` rows in `(after_seq, up_to_seq]` ordered
    /// chronologically (`seq ASC`), excluding all synthetic dividers.
    pub fn recent_conversation_excerpt(
        &self,
        session_id: SessionId,
        after_seq: u64,
        up_to_seq: Option<u64>,
        limit: usize,
    ) -> io::Result<Vec<JournalItemRecord>> {
        if (!self.is_open() && !self.db_path.exists()) || limit == 0 {
            return Ok(Vec::new());
        }
        let sid_i64 = u64_to_i64(session_id.0);
        let after_i64 = u64_to_i64(after_seq);
        let upper_i64 = up_to_seq.map_or(i64::MAX, u64_to_i64);
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);

        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {ITEM_SELECT_COLS} FROM bot_chat_items \
                     WHERE session_id = ?1 \
                       AND seq > ?2 \
                       AND seq <= ?3 \
                       AND kind IN ('user', 'assistant') \
                     ORDER BY seq DESC LIMIT ?4"
                ))
                .map_err(sql_err)?;
            let rows = stmt
                .query_map(
                    params![sid_i64, after_i64, upper_i64, limit_i64],
                    row_to_item,
                )
                .map_err(sql_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(sql_err)?);
            }
            out.reverse();
            Ok(out)
        })
    }

    #[cfg(test)]
    pub fn item_meta_json_for_test(&self, session_id: SessionId, item_key: &str) -> Option<String> {
        let sid_i64 = u64_to_i64(session_id.0);
        self.with_conn(|conn| {
            let meta = conn
                .query_row(
                    "SELECT meta_json FROM bot_chat_items WHERE session_id = ?1 AND item_key = ?2",
                    params![sid_i64, item_key],
                    |row| row.get::<_, String>(0),
                )
                .ok();
            Ok(meta)
        })
        .ok()
        .flatten()
    }

    /// Reads an O(1)-bounded tail window of non-divider journal rows strictly after
    /// `boundary_seq`, enforcing both `max_rows` (default 256) and `max_bytes` (default 128 KiB),
    /// and returns them in chronological (`seq ASC`) order for cross-provider transcript handoff.
    pub fn continuation_context(
        &self,
        session_id: SessionId,
        boundary_seq: u64,
        max_bytes: usize,
        max_rows: usize,
    ) -> io::Result<Vec<JournalItemRecord>> {
        if (!self.is_open() && !self.db_path.exists()) || max_bytes == 0 || max_rows == 0 {
            return Ok(Vec::new());
        }
        let sid_i64 = u64_to_i64(session_id.0);
        let boundary_i64 = u64_to_i64(boundary_seq);
        let limit_i64 = i64::try_from(max_rows).unwrap_or(i64::MAX);

        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {ITEM_SELECT_COLS} FROM bot_chat_items \
                     WHERE session_id = ?1 \
                       AND seq > ?2 \
                       AND kind NOT IN ('context_clear', 'context_rollover', 'harness_switch', 'notice') \
                     ORDER BY seq DESC LIMIT ?3"
                ))
                .map_err(sql_err)?;
            let rows = stmt
                .query_map(params![sid_i64, boundary_i64, limit_i64], row_to_item)
                .map_err(sql_err)?;

            let mut out = Vec::new();
            let mut used_bytes = 0_usize;

            for row in rows {
                let mut rec = row.map_err(sql_err)?;
                let rec_bytes = continuation_record_bytes(&rec);
                if used_bytes.saturating_add(rec_bytes) > max_bytes {
                    if out.is_empty() {
                        let fixed_overhead = rec_bytes.saturating_sub(rec.text.len());
                        let text_budget = max_bytes.saturating_sub(fixed_overhead);
                        let clamped_len = clamp_utf8_bytes(&rec.text, text_budget).len();
                        rec.text.truncate(clamped_len);
                        if continuation_record_bytes(&rec) <= max_bytes {
                            out.push(rec);
                        }
                    }
                    break;
                }
                used_bytes = used_bytes.saturating_add(rec_bytes);
                out.push(rec);
                if out.len() >= max_rows {
                    break;
                }
            }
            out.reverse();
            Ok(out)
        })
    }

    /// Marks `provider_handoff.context_required = false` once the first prompt after a provider
    /// switch has been accepted by the target driver.
    pub fn clear_handoff_required(&self, session_id: SessionId, now_ms: u64) -> io::Result<bool> {
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(sql_err)?;
            let Some(session) = load_session_by_id(&tx, session_id)? else {
                return Ok(false);
            };
            let Some(mut handoff) = session.provider_handoff else {
                return Ok(false);
            };
            if !handoff.context_required {
                return Ok(false);
            }
            handoff.context_required = false;
            let json = serde_json::to_string(&handoff).map_err(io::Error::other)?;
            tx.execute(
                "UPDATE bot_chat_sessions \
                 SET provider_handoff_json = ?1, updated_at_ms = ?2 \
                 WHERE session_id = ?3",
                params![json, u64_to_i64(now_ms), u64_to_i64(session_id.0)],
            )
            .map_err(sql_err)?;
            tx.commit().map_err(sql_err)?;
            Ok(true)
        })
    }

    /// Returns `true` when `session_id` holds conversation rows newer than `boundary_seq` that a
    /// structured driver wrote, i.e. rows other than dividers and imported native history.
    pub(crate) fn has_structured_items_since(
        &self,
        session_id: SessionId,
        boundary_seq: u64,
    ) -> io::Result<bool> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM bot_chat_items \
                 WHERE session_id = ?1 AND seq > ?2 \
                   AND kind NOT IN ('context_clear', 'harness_switch', 'notice') \
                   AND substr(item_key, 1, length(?3)) != ?3)",
                params![
                    u64_to_i64(session_id.0),
                    u64_to_i64(boundary_seq),
                    NATIVE_ITEM_KEY_PREFIX
                ],
                |row| row.get(0),
            )
            .map_err(sql_err)
        })
    }

    /// Makes the next prompt carry the journal tail because the provider could not resume its own
    /// conversation, keeping any handle chain an earlier provider switch preserved.
    pub(crate) fn require_context_handoff(
        &self,
        session_id: SessionId,
        from_provider: &str,
        now_ms: u64,
    ) -> io::Result<()> {
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(sql_err)?;
            let Some(session) = load_session_by_id(&tx, session_id)? else {
                return Ok(());
            };
            let mut handoff = session.provider_handoff.unwrap_or(ProviderSwitchHandoff {
                origin_provider: from_provider.to_owned(),
                from_provider: String::new(),
                to_provider: String::new(),
                previous_handles: Vec::new(),
                previous_account_home: None,
                previous_context_boundary_id: session.context_boundary_id,
                previous_context_boundary_seq: session.context_boundary_seq,
                context_required: true,
                switched_at_ms: now_ms,
            });
            from_provider.clone_into(&mut handoff.from_provider);
            handoff.to_provider = session.provider;
            handoff.context_required = true;
            let json = serde_json::to_string(&handoff).map_err(io::Error::other)?;
            tx.execute(
                "UPDATE bot_chat_sessions \
                 SET provider_handoff_json = ?1, updated_at_ms = ?2 \
                 WHERE session_id = ?3",
                params![json, u64_to_i64(now_ms), u64_to_i64(session_id.0)],
            )
            .map_err(sql_err)?;
            tx.commit().map_err(sql_err)
        })
    }

    // ---------- Submission State Machine ----------

    /// Commits a new prompt submission in `queued` state BEFORE writing to a child's stdin.
    pub fn create_submission(
        &self,
        submission_id: &str,
        session_id: SessionId,
        fence: u64,
        prompt_text: &str,
        now_ms: u64,
    ) -> io::Result<BotChatSubmission> {
        let sub_id = submission_id.trim();
        if sub_id.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "submission_id must not be empty",
            ));
        }
        let ts_i64 = u64_to_i64(now_ms);
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO bot_chat_submissions (\
                    submission_id, session_id, fence, prompt_text, dispatch_state, \
                    echo_observed, error_text, created_at_ms, updated_at_ms\
                 ) VALUES (?1, ?2, ?3, ?4, 'queued', 0, NULL, ?5, ?5)",
                params![
                    sub_id,
                    u64_to_i64(session_id.0),
                    u64_to_i64(fence),
                    prompt_text,
                    ts_i64,
                ],
            )
            .map_err(sql_err)?;
            load_submission_by_id(conn, sub_id)?
                .ok_or_else(|| io::Error::other("created bot chat submission vanished"))
        })
    }

    /// Loads a single submission by `submission_id`.
    pub fn get_submission(&self, submission_id: &str) -> io::Result<Option<BotChatSubmission>> {
        if !self.is_open() && !self.db_path.exists() {
            return Ok(None);
        }
        self.with_conn(|conn| load_submission_by_id(conn, submission_id))
    }

    /// Lists all active (`queued`, `dispatching`, `echo_observed`) submissions for `session_id`
    /// in FIFO order.
    pub fn list_pending_submissions(
        &self,
        session_id: SessionId,
    ) -> io::Result<Vec<BotChatSubmission>> {
        if !self.is_open() && !self.db_path.exists() {
            return Ok(Vec::new());
        }
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(SQL_LIST_PENDING_SUBMISSIONS)
                .map_err(sql_err)?;
            let rows = stmt
                .query_map(params![u64_to_i64(session_id.0)], row_to_submission)
                .map_err(sql_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(sql_err)?);
            }
            Ok(out)
        })
    }

    /// Returns `true` if `session_id` has any active (`queued` | `dispatching` | `echo_observed`)
    /// submissions (used to guard idle eviction).
    pub fn has_active_submissions(&self, session_id: SessionId) -> io::Result<bool> {
        if !self.is_open() && !self.db_path.exists() {
            return Ok(false);
        }
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT EXISTS(\
                        SELECT 1 FROM bot_chat_submissions \
                        WHERE session_id = ?1 \
                          AND dispatch_state IN ('queued', 'dispatching', 'echo_observed')\
                     )",
                )
                .map_err(sql_err)?;
            let exists: i64 = stmt
                .query_row(params![u64_to_i64(session_id.0)], |row| row.get(0))
                .map_err(sql_err)?;
            Ok(exists != 0)
        })
    }

    /// Transitions a `queued` submission to `dispatching` immediately before writing to stdin.
    pub fn mark_dispatching(&self, submission_id: &str, now_ms: u64) -> io::Result<bool> {
        self.with_conn(|conn| {
            let updated = conn
                .execute(
                    "UPDATE bot_chat_submissions \
                     SET dispatch_state = 'dispatching', updated_at_ms = ?1 \
                     WHERE submission_id = ?2 AND dispatch_state = 'queued'",
                    params![u64_to_i64(now_ms), submission_id],
                )
                .map_err(sql_err)?;
            Ok(updated > 0)
        })
    }

    /// Marks that the provider echoed receipt of `submission_id` (`echo_observed = 1`).
    pub fn mark_echo_observed(&self, submission_id: &str, now_ms: u64) -> io::Result<bool> {
        self.with_conn(|conn| {
            let updated = conn
                .execute(
                    "UPDATE bot_chat_submissions \
                     SET dispatch_state = 'echo_observed', echo_observed = 1, updated_at_ms = ?1 \
                     WHERE submission_id = ?2 \
                       AND dispatch_state IN ('queued', 'dispatching', 'echo_observed')",
                    params![u64_to_i64(now_ms), submission_id],
                )
                .map_err(sql_err)?;
            Ok(updated > 0)
        })
    }

    /// Transitions an active submission to terminal `completed`.
    pub fn mark_completed(&self, submission_id: &str, now_ms: u64) -> io::Result<bool> {
        self.with_conn(|conn| {
            let updated = conn
                .execute(
                    "UPDATE bot_chat_submissions \
                     SET dispatch_state = 'completed', updated_at_ms = ?1 \
                     WHERE submission_id = ?2 \
                       AND dispatch_state IN ('queued', 'dispatching', 'echo_observed')",
                    params![u64_to_i64(now_ms), submission_id],
                )
                .map_err(sql_err)?;
            Ok(updated > 0)
        })
    }

    /// Transitions an active submission to terminal `failed` with `error_text`.
    pub fn mark_failed(
        &self,
        submission_id: &str,
        error_text: &str,
        now_ms: u64,
    ) -> io::Result<bool> {
        self.with_conn(|conn| {
            let updated = conn
                .execute(
                    "UPDATE bot_chat_submissions \
                     SET dispatch_state = 'failed', error_text = ?1, updated_at_ms = ?2 \
                     WHERE submission_id = ?3 \
                       AND dispatch_state IN ('queued', 'dispatching', 'echo_observed')",
                    params![error_text, u64_to_i64(now_ms), submission_id],
                )
                .map_err(sql_err)?;
            Ok(updated > 0)
        })
    }

    /// Transitions an active or transiently-completed submission to `failed` when a trailing error
    /// `result` frame arrives after `session_state_changed: idle`.
    pub fn mark_late_turn_error(
        &self,
        submission_id: &str,
        error_text: &str,
        now_ms: u64,
    ) -> io::Result<bool> {
        if submission_id.trim().is_empty() || (!self.is_open() && !self.db_path.exists()) {
            return Ok(false);
        }
        self.with_conn(|conn| {
            let updated = conn
                .execute(
                    "UPDATE bot_chat_submissions \
                     SET dispatch_state = 'failed', error_text = ?1, updated_at_ms = ?2 \
                     WHERE submission_id = ?3 \
                       AND dispatch_state IN ('queued', 'dispatching', 'echo_observed', 'completed')",
                    params![error_text, u64_to_i64(now_ms), submission_id],
                )
                .map_err(sql_err)?;
            Ok(updated > 0)
        })
    }

    /// Transitions an active submission to terminal `cancelled` with an optional `reason`.
    pub fn mark_cancelled(
        &self,
        submission_id: &str,
        reason: Option<&str>,
        now_ms: u64,
    ) -> io::Result<bool> {
        self.with_conn(|conn| {
            let updated = conn
                .execute(
                    "UPDATE bot_chat_submissions \
                     SET dispatch_state = 'cancelled', error_text = ?1, updated_at_ms = ?2 \
                     WHERE submission_id = ?3 \
                       AND dispatch_state IN ('queued', 'dispatching', 'echo_observed')",
                    params![reason, u64_to_i64(now_ms), submission_id],
                )
                .map_err(sql_err)?;
            Ok(updated > 0)
        })
    }

    /// Crash-recovery sweep run on daemon boot: marks every ambiguous `dispatching` submission
    /// (stdin write started, provider echo never confirmed) as `failed` so it is NEVER blindly
    /// double-sent, while leaving provably-unwritten `queued` submissions intact for retry.
    pub fn fail_ambiguous_dispatching_on_boot(
        &self,
        reason: &str,
        now_ms: u64,
    ) -> io::Result<Vec<BotChatSubmission>> {
        if !self.is_open() && !self.db_path.exists() {
            return Ok(Vec::new());
        }
        let ts_i64 = u64_to_i64(now_ms);
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(sql_err)?;
            let mut stmt = tx
                .prepare(&format!(
                    "SELECT {SUBMISSION_SELECT_COLS} FROM bot_chat_submissions \
                     WHERE dispatch_state = 'dispatching' \
                     ORDER BY created_at_ms ASC, submission_id ASC"
                ))
                .map_err(sql_err)?;
            let rows = stmt.query_map([], row_to_submission).map_err(sql_err)?;
            let mut affected = Vec::new();
            for row in rows {
                let mut sub = row.map_err(sql_err)?;
                sub.dispatch_state = SubmissionState::Failed;
                sub.error_text = Some(reason.to_owned());
                sub.updated_at_ms = now_ms;
                affected.push(sub);
            }
            drop(stmt);

            if !affected.is_empty() {
                tx.execute(
                    "UPDATE bot_chat_submissions \
                     SET dispatch_state = 'failed', error_text = ?1, updated_at_ms = ?2 \
                     WHERE dispatch_state = 'dispatching'",
                    params![reason, ts_i64],
                )
                .map_err(sql_err)?;
            }
            tx.commit().map_err(sql_err)?;
            Ok(affected)
        })
    }

    /// Boot-recovery reconciliation for orphaned `'queued'` rows left behind by a crash between
    /// `create_submission` and `mark_dispatching`, so `has_active_submissions` never wedges idle
    /// eviction permanently.
    pub fn fail_orphaned_queued_on_boot(
        &self,
        reason: &str,
        now_ms: u64,
    ) -> io::Result<Vec<BotChatSubmission>> {
        if !self.is_open() && !self.db_path.exists() {
            return Ok(Vec::new());
        }
        let ts_i64 = u64_to_i64(now_ms);
        self.with_conn(|conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(sql_err)?;
            let mut stmt = tx
                .prepare(&format!(
                    "SELECT {SUBMISSION_SELECT_COLS} FROM bot_chat_submissions \
                     WHERE dispatch_state = 'queued' \
                     ORDER BY created_at_ms ASC, submission_id ASC"
                ))
                .map_err(sql_err)?;
            let rows = stmt.query_map([], row_to_submission).map_err(sql_err)?;
            let mut affected = Vec::new();
            for row in rows {
                let mut sub = row.map_err(sql_err)?;
                sub.dispatch_state = SubmissionState::Failed;
                sub.error_text = Some(reason.to_owned());
                sub.updated_at_ms = now_ms;
                affected.push(sub);
            }
            drop(stmt);

            if !affected.is_empty() {
                tx.execute(
                    "UPDATE bot_chat_submissions \
                     SET dispatch_state = 'failed', error_text = ?1, updated_at_ms = ?2 \
                     WHERE dispatch_state = 'queued'",
                    params![reason, ts_i64],
                )
                .map_err(sql_err)?;
            }
            tx.commit().map_err(sql_err)?;
            Ok(affected)
        })
    }

    /// Marks in-flight (`dispatching` or `echo_observed`) submissions for `session_id` (optionally
    /// matching `fence`) as `failed` after an unexpected child exit, leaving `queued` intact.
    pub fn fail_in_flight_for_session(
        &self,
        session_id: SessionId,
        fence: Option<u64>,
        reason: &str,
        now_ms: u64,
    ) -> io::Result<usize> {
        if !self.is_open() && !self.db_path.exists() {
            return Ok(0);
        }
        self.with_conn(|conn| {
            let updated = if let Some(f) = fence {
                conn.execute(
                    "UPDATE bot_chat_submissions \
                     SET dispatch_state = 'failed', error_text = ?1, updated_at_ms = ?2 \
                     WHERE session_id = ?3 AND fence = ?4 \
                       AND dispatch_state IN ('dispatching', 'echo_observed')",
                    params![
                        reason,
                        u64_to_i64(now_ms),
                        u64_to_i64(session_id.0),
                        u64_to_i64(f),
                    ],
                )
                .map_err(sql_err)?
            } else {
                conn.execute(
                    "UPDATE bot_chat_submissions \
                     SET dispatch_state = 'failed', error_text = ?1, updated_at_ms = ?2 \
                     WHERE session_id = ?3 \
                       AND dispatch_state IN ('dispatching', 'echo_observed')",
                    params![reason, u64_to_i64(now_ms), u64_to_i64(session_id.0)],
                )
                .map_err(sql_err)?
            };
            Ok(updated)
        })
    }

    /// Marks ALL active (`queued`, `dispatching`, `echo_observed`) submissions for `session_id`
    /// (optionally matching `fence`) as `failed` on session exit, restart, or `/clear`.
    pub fn fail_all_active_for_session(
        &self,
        session_id: SessionId,
        fence: Option<u64>,
        reason: &str,
        now_ms: u64,
    ) -> io::Result<usize> {
        if !self.is_open() && !self.db_path.exists() {
            return Ok(0);
        }
        self.with_conn(|conn| {
            let updated = if let Some(f) = fence {
                conn.execute(
                    "UPDATE bot_chat_submissions \
                     SET dispatch_state = 'failed', error_text = ?1, updated_at_ms = ?2 \
                     WHERE session_id = ?3 AND fence = ?4 \
                       AND dispatch_state IN ('queued', 'dispatching', 'echo_observed')",
                    params![
                        reason,
                        u64_to_i64(now_ms),
                        u64_to_i64(session_id.0),
                        u64_to_i64(f),
                    ],
                )
                .map_err(sql_err)?
            } else {
                conn.execute(
                    "UPDATE bot_chat_submissions \
                     SET dispatch_state = 'failed', error_text = ?1, updated_at_ms = ?2 \
                     WHERE session_id = ?3 \
                       AND dispatch_state IN ('queued', 'dispatching', 'echo_observed')",
                    params![reason, u64_to_i64(now_ms), u64_to_i64(session_id.0)],
                )
                .map_err(sql_err)?
            };
            Ok(updated)
        })
    }

    fn with_conn<T>(&self, f: impl FnOnce(&mut Connection) -> io::Result<T>) -> io::Result<T> {
        let mut guard = lock(&self.conn);
        if guard.is_none() {
            *guard = Some(open_and_migrate(&self.db_path)?);
        }
        let conn = guard
            .as_mut()
            .ok_or_else(|| io::Error::other("bot chat journal SQLite connection missing"))?;
        f(conn)
    }
}

const SESSION_SELECT_COLS: &str = "\
    session_id, bot_id, kind, link_id, cwd, engine_mode, lifecycle, provider, \
    model, effort, permission_mode, account_home, runtime_fence, \
    context_boundary_id, context_boundary_seq, provider_handles_json, \
    provider_handoff_json, staged_switch_json, label, label_source, \
    first_prompt, last_message, last_error, context_usage_json, \
    created_at_ms, last_activity_at_ms, last_owner_message_at_ms, updated_at_ms";

const ITEM_SELECT_COLS: &str = "\
    seq, session_id, item_key, turn_id, fence, kind, text, title, \
    tool_name, tool_id, file_path, is_error, multi_select, \
    options_json, meta_json, created_at_ms, updated_at_ms";

const EPISODE_SELECT_COLS: &str = "\
    id, bot_id, session_id, epoch_seq, started_at_ms, ended_at_ms, \
    trigger_reason, summary_text, item_seq_start, item_seq_end, context_usage_pct";

const SUBMISSION_SELECT_COLS: &str = "\
    submission_id, session_id, fence, prompt_text, dispatch_state, \
    echo_observed, error_text, created_at_ms, updated_at_ms";

const SQL_SELECT_SESSION_BY_ID: &str = "\
    SELECT session_id, bot_id, kind, link_id, cwd, engine_mode, lifecycle, provider, \
    model, effort, permission_mode, account_home, runtime_fence, \
    context_boundary_id, context_boundary_seq, provider_handles_json, \
    provider_handoff_json, staged_switch_json, label, label_source, \
    first_prompt, last_message, last_error, context_usage_json, \
    created_at_ms, last_activity_at_ms, last_owner_message_at_ms, updated_at_ms \
    FROM bot_chat_sessions WHERE session_id = ?1";

const SQL_LIST_SESSIONS_BY_BOT_ALL: &str = "\
    SELECT session_id, bot_id, kind, link_id, cwd, engine_mode, lifecycle, provider, \
    model, effort, permission_mode, account_home, runtime_fence, \
    context_boundary_id, context_boundary_seq, provider_handles_json, \
    provider_handoff_json, staged_switch_json, label, label_source, \
    first_prompt, last_message, last_error, context_usage_json, \
    created_at_ms, last_activity_at_ms, last_owner_message_at_ms, updated_at_ms \
    FROM bot_chat_sessions WHERE bot_id = ?1 \
    ORDER BY last_activity_at_ms DESC, session_id DESC";

const SQL_LIST_SESSIONS_BY_BOT_OPEN: &str = "\
    SELECT session_id, bot_id, kind, link_id, cwd, engine_mode, lifecycle, provider, \
    model, effort, permission_mode, account_home, runtime_fence, \
    context_boundary_id, context_boundary_seq, provider_handles_json, \
    provider_handoff_json, staged_switch_json, label, label_source, \
    first_prompt, last_message, last_error, context_usage_json, \
    created_at_ms, last_activity_at_ms, last_owner_message_at_ms, updated_at_ms \
    FROM bot_chat_sessions WHERE bot_id = ?1 AND lifecycle != 'closed' \
    ORDER BY last_activity_at_ms DESC, session_id DESC";

const SQL_LIST_SESSIONS_ALL: &str = "\
    SELECT session_id, bot_id, kind, link_id, cwd, engine_mode, lifecycle, provider, \
    model, effort, permission_mode, account_home, runtime_fence, \
    context_boundary_id, context_boundary_seq, provider_handles_json, \
    provider_handoff_json, staged_switch_json, label, label_source, \
    first_prompt, last_message, last_error, context_usage_json, \
    created_at_ms, last_activity_at_ms, last_owner_message_at_ms, updated_at_ms \
    FROM bot_chat_sessions \
    ORDER BY last_activity_at_ms DESC, session_id DESC";

const SQL_LIST_SESSIONS_OPEN: &str = "\
    SELECT session_id, bot_id, kind, link_id, cwd, engine_mode, lifecycle, provider, \
    model, effort, permission_mode, account_home, runtime_fence, \
    context_boundary_id, context_boundary_seq, provider_handles_json, \
    provider_handoff_json, staged_switch_json, label, label_source, \
    first_prompt, last_message, last_error, context_usage_json, \
    created_at_ms, last_activity_at_ms, last_owner_message_at_ms, updated_at_ms \
    FROM bot_chat_sessions WHERE lifecycle != 'closed' \
    ORDER BY last_activity_at_ms DESC, session_id DESC";

const SQL_FIND_SESSION_BY_LINK: &str = "\
    SELECT session_id, bot_id, kind, link_id, cwd, engine_mode, lifecycle, provider, \
    model, effort, permission_mode, account_home, runtime_fence, \
    context_boundary_id, context_boundary_seq, provider_handles_json, \
    provider_handoff_json, staged_switch_json, label, label_source, \
    first_prompt, last_message, last_error, context_usage_json, \
    created_at_ms, last_activity_at_ms, last_owner_message_at_ms, updated_at_ms \
    FROM bot_chat_sessions \
    WHERE bot_id = ?1 AND link_id = ?2 AND lifecycle != 'closed' \
    ORDER BY last_activity_at_ms DESC, session_id DESC LIMIT 1";

const SQL_MAX_ITEM_SEQ: &str =
    "SELECT COALESCE(MAX(seq), 0) FROM bot_chat_items WHERE session_id = ?1";

const SQL_POLL_ITEMS: &str = "\
    SELECT seq, session_id, item_key, turn_id, fence, kind, text, title, \
    tool_name, tool_id, file_path, is_error, multi_select, \
    options_json, meta_json, created_at_ms, updated_at_ms \
    FROM bot_chat_items \
    WHERE session_id = ?1 AND seq > ?2 AND seq <= ?3 \
    ORDER BY seq ASC LIMIT ?4";

const SQL_LATEST_ITEMS_BEFORE: &str = "\
    SELECT seq, session_id, item_key, turn_id, fence, kind, text, title, \
    tool_name, tool_id, file_path, is_error, multi_select, \
    options_json, meta_json, created_at_ms, updated_at_ms \
    FROM bot_chat_items \
    WHERE session_id = ?1 AND seq <= ?2 \
    ORDER BY seq DESC LIMIT ?3";

const SQL_LATEST_ITEMS: &str = "\
    SELECT seq, session_id, item_key, turn_id, fence, kind, text, title, \
    tool_name, tool_id, file_path, is_error, multi_select, \
    options_json, meta_json, created_at_ms, updated_at_ms \
    FROM bot_chat_items \
    WHERE session_id = ?1 \
    ORDER BY seq DESC LIMIT ?2";

const SQL_UPSERT_ITEM: &str = "\
    INSERT INTO bot_chat_items (\
        session_id, item_key, turn_id, fence, kind, text, title, \
        tool_name, tool_id, file_path, is_error, multi_select, \
        options_json, meta_json, created_at_ms, updated_at_ms\
    ) VALUES (\
        ?1, ?2, ?3, ?4, ?5, ?6, ?7, \
        ?8, ?9, ?10, ?11, ?12, \
        ?13, ?14, ?15, ?15\
    ) \
    ON CONFLICT(session_id, item_key) DO UPDATE SET \
        turn_id = excluded.turn_id, \
        fence = excluded.fence, \
        kind = excluded.kind, \
        text = excluded.text, \
        title = excluded.title, \
        tool_name = excluded.tool_name, \
        tool_id = excluded.tool_id, \
        file_path = excluded.file_path, \
        is_error = excluded.is_error, \
        multi_select = excluded.multi_select, \
        options_json = excluded.options_json, \
        meta_json = excluded.meta_json, \
        updated_at_ms = excluded.updated_at_ms \
    RETURNING seq";

const SQL_TOUCH_SESSION_ON_ITEM: &str = "\
    UPDATE bot_chat_sessions \
    SET first_prompt = COALESCE(first_prompt, ?1), \
        last_message = COALESCE(?2, last_message), \
        last_activity_at_ms = MAX(last_activity_at_ms, ?3), \
        updated_at_ms = ?3 \
    WHERE session_id = ?4";

const SQL_SELECT_SUBMISSION_BY_ID: &str = "\
    SELECT submission_id, session_id, fence, prompt_text, dispatch_state, \
    echo_observed, error_text, created_at_ms, updated_at_ms \
    FROM bot_chat_submissions WHERE submission_id = ?1";

const SQL_LIST_PENDING_SUBMISSIONS: &str = "\
    SELECT submission_id, session_id, fence, prompt_text, dispatch_state, \
    echo_observed, error_text, created_at_ms, updated_at_ms \
    FROM bot_chat_submissions \
    WHERE session_id = ?1 \
      AND dispatch_state IN ('queued', 'dispatching', 'echo_observed') \
    ORDER BY created_at_ms ASC, submission_id ASC";

fn poll_items_for_session_conn(
    conn: &Connection,
    session: &JournalSessionRecord,
    after_seq: u64,
    end_seq: Option<u64>,
    db_path_str: String,
    synth_sid: String,
) -> io::Result<ChatPollSnapshot> {
    poll_items_for_session_conn_with_origins(
        conn,
        session,
        after_seq,
        end_seq,
        db_path_str,
        synth_sid,
    )
    .map(|(snap, _)| snap)
}

fn poll_items_for_session_conn_with_origins(
    conn: &Connection,
    session: &JournalSessionRecord,
    after_seq: u64,
    end_seq: Option<u64>,
    db_path_str: String,
    synth_sid: String,
) -> io::Result<(
    ChatPollSnapshot,
    Vec<crate::agent_history::chat::ChatItemOrigin>,
)> {
    let agent = clamp_utf8_bytes(&session.provider, MAX_TEXT).to_owned();
    let sid_i64 = u64_to_i64(session.session_id.0);

    let max_seq_i64: i64 = {
        let mut stmt = conn.prepare(SQL_MAX_ITEM_SEQ).map_err(sql_err)?;
        stmt.query_row(params![sid_i64], |row| row.get(0))
            .map_err(sql_err)?
    };
    let max_seq = i64_to_u64(max_seq_i64);
    let effective_end = end_seq.map_or(max_seq, |end| end.min(max_seq));

    if after_seq > effective_end {
        return Ok((
            ChatPollSnapshot {
                agent,
                session_id: synth_sid,
                transcript_path: db_path_str,
                next_offset: 0,
                reset: true,
                bound: true,
                items: Vec::new(),
                context_usage: session.context_usage.clone(),
            },
            Vec::new(),
        ));
    }

    if after_seq == effective_end {
        return Ok((
            ChatPollSnapshot {
                agent,
                session_id: synth_sid,
                transcript_path: db_path_str,
                next_offset: encode_journal_cursor(after_seq),
                reset: false,
                bound: true,
                items: Vec::new(),
                context_usage: session.context_usage.clone(),
            },
            Vec::new(),
        ));
    }

    let limit_i64 = i64::try_from(MAX_CHAT_ITEMS).unwrap_or(128);
    let mut stmt = conn.prepare(SQL_POLL_ITEMS).map_err(sql_err)?;
    let rows = stmt
        .query_map(
            params![
                sid_i64,
                u64_to_i64(after_seq),
                u64_to_i64(effective_end),
                limit_i64,
            ],
            row_to_item,
        )
        .map_err(sql_err)?;

    let mut items = Vec::new();
    let mut origins = Vec::new();
    let mut used_bytes = 0_usize;
    let mut next_offset = after_seq;

    for row in rows {
        let rec = row.map_err(sql_err)?;
        let chat_item = rec.to_chat_item();
        let est = crate::agent_history::chat::estimated_chat_item_wire_bytes(&chat_item);
        if !items.is_empty() && used_bytes.saturating_add(est) > MAX_CHAT_RESPONSE_BYTES {
            break;
        }
        used_bytes = used_bytes.saturating_add(est);
        next_offset = rec.seq;
        items.push(chat_item);
        origins.push(crate::agent_history::chat::ChatItemOrigin {
            id: rec.seq.to_string(),
            start_offset: encode_journal_cursor(rec.seq.saturating_sub(1)),
        });
        if items.len() >= MAX_CHAT_ITEMS || used_bytes >= MAX_CHAT_RESPONSE_BYTES {
            break;
        }
    }

    Ok((
        ChatPollSnapshot {
            agent,
            session_id: synth_sid,
            transcript_path: db_path_str,
            next_offset: encode_journal_cursor(next_offset),
            reset: false,
            bound: true,
            items,
            context_usage: session.context_usage.clone(),
        },
        origins,
    ))
}

fn latest_items_page_for_session_conn(
    conn: &Connection,
    session: &JournalSessionRecord,
    before_seq: Option<u64>,
    db_path_str: String,
    synth_sid: String,
) -> io::Result<(ChatPollSnapshot, u64)> {
    let (snap, start, _) = latest_items_page_for_session_conn_with_origins(
        conn,
        session,
        before_seq,
        db_path_str,
        synth_sid,
    )?;
    Ok((snap, start))
}

fn latest_items_page_for_session_conn_with_origins(
    conn: &Connection,
    session: &JournalSessionRecord,
    before_seq: Option<u64>,
    db_path_str: String,
    synth_sid: String,
) -> io::Result<(
    ChatPollSnapshot,
    u64,
    Vec<crate::agent_history::chat::ChatItemOrigin>,
)> {
    let agent = clamp_utf8_bytes(&session.provider, MAX_TEXT).to_owned();
    let sid_i64 = u64_to_i64(session.session_id.0);
    let limit_plus_one = i64::try_from(MAX_CHAT_ITEMS.saturating_add(1)).unwrap_or(129);

    let mut accepted: Vec<(u64, ChatItem)> = Vec::new();
    let mut used_bytes = 0_usize;
    let mut has_earlier = false;

    let mut consume_rows = |mut rows: rusqlite::Rows<'_>| -> io::Result<()> {
        while let Some(row) = rows.next().map_err(sql_err)? {
            if !accepted.is_empty()
                && (accepted.len() >= MAX_CHAT_ITEMS || used_bytes >= MAX_CHAT_RESPONSE_BYTES)
            {
                has_earlier = true;
                break;
            }
            let rec = row_to_item(row).map_err(sql_err)?;
            let chat_item = rec.to_chat_item();
            let est = crate::agent_history::chat::estimated_chat_item_wire_bytes(&chat_item);
            if !accepted.is_empty() && used_bytes.saturating_add(est) > MAX_CHAT_RESPONSE_BYTES {
                has_earlier = true;
                break;
            }
            used_bytes = used_bytes.saturating_add(est);
            accepted.push((rec.seq, chat_item));
        }
        Ok(())
    };

    if let Some(before) = before_seq {
        let mut stmt = conn.prepare(SQL_LATEST_ITEMS_BEFORE).map_err(sql_err)?;
        let rows = stmt
            .query(params![sid_i64, u64_to_i64(before), limit_plus_one])
            .map_err(sql_err)?;
        consume_rows(rows)?;
    } else {
        let mut stmt = conn.prepare(SQL_LATEST_ITEMS).map_err(sql_err)?;
        let rows = stmt
            .query(params![sid_i64, limit_plus_one])
            .map_err(sql_err)?;
        consume_rows(rows)?;
    }

    accepted.reverse();

    let next_offset = accepted
        .last()
        .map_or_else(|| before_seq.unwrap_or(0), |(seq, _)| *seq);
    let start_cursor = if has_earlier && let Some((oldest_seq, _)) = accepted.first() {
        oldest_seq.saturating_sub(1)
    } else {
        0
    };

    let mut items = Vec::with_capacity(accepted.len());
    let mut origins = Vec::with_capacity(accepted.len());
    for (seq, item) in accepted {
        items.push(item);
        origins.push(crate::agent_history::chat::ChatItemOrigin {
            id: seq.to_string(),
            start_offset: encode_journal_cursor(seq.saturating_sub(1)),
        });
    }
    Ok((
        ChatPollSnapshot {
            agent,
            session_id: synth_sid,
            transcript_path: db_path_str,
            next_offset: encode_journal_cursor(next_offset),
            reset: false,
            bound: true,
            items,
            context_usage: session.context_usage.clone(),
        },
        encode_journal_cursor(start_cursor),
        origins,
    ))
}

fn sidecar_path(base: &Path, suffix: &str) -> PathBuf {
    let mut os = OsString::from(base.as_os_str());
    os.push(suffix);
    PathBuf::from(os)
}

fn open_and_migrate(path: &Path) -> io::Result<Connection> {
    if let Some(parent) = path.parent() {
        ensure_no_symlink_path(parent)?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
    }
    ensure_no_symlink_path(path)?;
    if let Ok(meta) = fs::symlink_metadata(path)
        && !meta.file_type().is_file()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "bot chat journal path must be a regular file",
        ));
    }
    let wal_path = sidecar_path(path, "-wal");
    let shm_path = sidecar_path(path, "-shm");
    ensure_no_symlink_path(&wal_path)?;
    ensure_no_symlink_path(&shm_path)?;

    let conn = Connection::open(path).map_err(sql_err)?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;\n\
         PRAGMA journal_size_limit = 524288;\n\
         PRAGMA busy_timeout = 5000;\n\
         PRAGMA cache_size = -1000;\n\
         PRAGMA temp_store = MEMORY;\n\
         PRAGMA foreign_keys = ON;\n\
         PRAGMA synchronous = NORMAL;\n\
         CREATE TABLE IF NOT EXISTS bot_chat_meta (\n\
             key TEXT PRIMARY KEY,\n\
             value TEXT NOT NULL\n\
         );\n\
         CREATE TABLE IF NOT EXISTS bot_chat_sessions (\n\
             session_id INTEGER PRIMARY KEY,\n\
             bot_id TEXT NOT NULL,\n\
             kind TEXT NOT NULL,\n\
             link_id TEXT,\n\
             cwd TEXT NOT NULL,\n\
             engine_mode TEXT NOT NULL,\n\
             lifecycle TEXT NOT NULL,\n\
             provider TEXT NOT NULL,\n\
             model TEXT,\n\
             effort TEXT,\n\
             permission_mode TEXT,\n\
             account_home TEXT,\n\
             runtime_fence INTEGER NOT NULL DEFAULT 1,\n\
             context_boundary_id TEXT NOT NULL DEFAULT '',\n\
             context_boundary_seq INTEGER NOT NULL DEFAULT 0,\n\
             provider_handles_json TEXT NOT NULL DEFAULT '[]',\n\
             provider_handoff_json TEXT,\n\
             staged_switch_json TEXT,\n\
             label TEXT NOT NULL DEFAULT '',\n\
             label_source TEXT NOT NULL DEFAULT 'default',\n\
             first_prompt TEXT,\n\
             last_message TEXT,\n\
             last_error TEXT,\n\
             context_usage_json TEXT,\n\
             created_at_ms INTEGER NOT NULL,\n\
             last_activity_at_ms INTEGER NOT NULL,\n\
             updated_at_ms INTEGER NOT NULL\n\
         );\n\
         CREATE INDEX IF NOT EXISTS idx_bot_chat_sessions_bot \n\
             ON bot_chat_sessions(bot_id, kind, last_activity_at_ms DESC);\n\
         CREATE INDEX IF NOT EXISTS idx_bot_chat_sessions_bot_activity \n\
             ON bot_chat_sessions(bot_id, last_activity_at_ms DESC, session_id DESC);\n\
         CREATE INDEX IF NOT EXISTS idx_bot_chat_sessions_activity \n\
             ON bot_chat_sessions(last_activity_at_ms DESC, session_id DESC);\n\
         CREATE INDEX IF NOT EXISTS idx_bot_chat_sessions_link \n\
             ON bot_chat_sessions(bot_id, link_id);\n\
         CREATE TABLE IF NOT EXISTS bot_chat_items (\n\
             seq INTEGER PRIMARY KEY AUTOINCREMENT,\n\
             session_id INTEGER NOT NULL REFERENCES bot_chat_sessions(session_id) ON DELETE CASCADE,\n\
             item_key TEXT NOT NULL,\n\
             turn_id TEXT NOT NULL DEFAULT '',\n\
             fence INTEGER NOT NULL DEFAULT 1,\n\
             kind TEXT NOT NULL,\n\
             text TEXT NOT NULL,\n\
             title TEXT NOT NULL,\n\
             tool_name TEXT NOT NULL,\n\
             tool_id TEXT NOT NULL,\n\
             file_path TEXT NOT NULL,\n\
             is_error INTEGER NOT NULL DEFAULT 0,\n\
             multi_select INTEGER NOT NULL DEFAULT 0,\n\
             options_json TEXT NOT NULL DEFAULT '[]',\n\
             meta_json TEXT NOT NULL DEFAULT '{}',\n\
             created_at_ms INTEGER NOT NULL,\n\
             updated_at_ms INTEGER NOT NULL,\n\
             UNIQUE(session_id, item_key)\n\
         );\n\
         CREATE INDEX IF NOT EXISTS idx_bot_chat_items_sess_seq \n\
             ON bot_chat_items(session_id, seq);\n\
         CREATE TABLE IF NOT EXISTS bot_chat_submissions (\n\
             submission_id TEXT PRIMARY KEY,\n\
             session_id INTEGER NOT NULL REFERENCES bot_chat_sessions(session_id) ON DELETE CASCADE,\n\
             fence INTEGER NOT NULL,\n\
             prompt_text TEXT NOT NULL,\n\
             dispatch_state TEXT NOT NULL,\n\
             echo_observed INTEGER NOT NULL DEFAULT 0,\n\
             error_text TEXT,\n\
             created_at_ms INTEGER NOT NULL,\n\
             updated_at_ms INTEGER NOT NULL\n\
         );\n\
         CREATE INDEX IF NOT EXISTS idx_bot_chat_submissions_session_state \n\
             ON bot_chat_submissions(session_id, dispatch_state, created_at_ms);",
    )
    .map_err(sql_err)?;

    let mut user_version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(sql_err)?;
    if user_version < 1 {
        set_schema_version(&conn, 1)?;
        user_version = 1;
    }
    if user_version < 2 {
        migrate_v1_to_v2(&conn)?;
        set_schema_version(&conn, 2)?;
        user_version = 2;
    }
    // Defensive guard for dev databases that reached `user_version = 2` before
    // `last_owner_message_at_ms` was added to the v2 schema. Future FTS5 (v3) plugs in
    // directly as `if user_version < 3 { ... }`.
    if !table_has_column(&conn, "bot_chat_sessions", "last_owner_message_at_ms")? {
        conn.execute(
            "ALTER TABLE bot_chat_sessions \
             ADD COLUMN last_owner_message_at_ms INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(sql_err)?;
    }
    let _ = user_version;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode_600 = fs::Permissions::from_mode(0o600);
        fs::set_permissions(path, mode_600.clone()).ok();
        if wal_path.exists() {
            fs::set_permissions(&wal_path, mode_600.clone()).ok();
        }
        if shm_path.exists() {
            fs::set_permissions(&shm_path, mode_600).ok();
        }
    }

    Ok(conn)
}

fn table_has_column(conn: &Connection, table: &str, column: &str) -> io::Result<bool> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(sql_err)?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(sql_err)?;
    for row in rows {
        if row.map_err(sql_err)? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

fn set_schema_version(conn: &Connection, version: i64) -> io::Result<()> {
    let ver_str = version.to_string();
    conn.execute(
        "INSERT OR REPLACE INTO bot_chat_meta (key, value) VALUES ('schema_version', ?1)",
        params![ver_str],
    )
    .map_err(sql_err)?;
    conn.execute_batch(&format!("PRAGMA user_version = {version};"))
        .map_err(sql_err)?;
    Ok(())
}

fn migrate_v1_to_v2(conn: &Connection) -> io::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS bot_episodes (\n\
             id INTEGER PRIMARY KEY AUTOINCREMENT,\n\
             bot_id TEXT NOT NULL,\n\
             session_id INTEGER NOT NULL REFERENCES bot_chat_sessions(session_id) ON DELETE CASCADE,\n\
             epoch_seq INTEGER NOT NULL,\n\
             started_at_ms INTEGER NOT NULL,\n\
             ended_at_ms INTEGER NOT NULL,\n\
             trigger_reason TEXT NOT NULL,\n\
             summary_text TEXT NOT NULL DEFAULT '',\n\
             item_seq_start INTEGER NOT NULL DEFAULT 0,\n\
             item_seq_end INTEGER NOT NULL DEFAULT 0,\n\
             context_usage_pct INTEGER,\n\
             UNIQUE(session_id, epoch_seq)\n\
         );\n\
         CREATE INDEX IF NOT EXISTS idx_bot_episodes_session_epoch \n\
             ON bot_episodes(session_id, epoch_seq DESC);\n\
         CREATE INDEX IF NOT EXISTS idx_bot_episodes_bot_ended \n\
             ON bot_episodes(bot_id, ended_at_ms DESC);",
    )
    .map_err(sql_err)?;
    if !table_has_column(conn, "bot_chat_sessions", "last_owner_message_at_ms")? {
        conn.execute(
            "ALTER TABLE bot_chat_sessions \
             ADD COLUMN last_owner_message_at_ms INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(sql_err)?;
    }
    Ok(())
}

fn load_session_by_id(
    conn: &Connection,
    session_id: SessionId,
) -> io::Result<Option<JournalSessionRecord>> {
    let mut stmt = conn.prepare(SQL_SELECT_SESSION_BY_ID).map_err(sql_err)?;
    stmt.query_row(params![u64_to_i64(session_id.0)], row_to_session)
        .optional()
        .map_err(sql_err)
}

fn record_epoch_episode_if_nonempty(
    tx: &rusqlite::Transaction<'_>,
    session: &JournalSessionRecord,
    trigger_reason: EpisodeTriggerReason,
    summary_text: &str,
    context_usage_pct: Option<u8>,
    exclude_from_seq: Option<u64>,
    ended_at_ms: u64,
) -> io::Result<Option<JournalEpisodeRecord>> {
    let has_msg: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM bot_chat_items \
             WHERE session_id = ?1 \
               AND seq > ?2 \
               AND kind IN ('user', 'assistant') \
             LIMIT 1",
            params![
                u64_to_i64(session.session_id.0),
                u64_to_i64(session.context_boundary_seq),
            ],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_err)?;
    if has_msg.is_none() {
        return Ok(None);
    }
    insert_episode_row(
        tx,
        session,
        trigger_reason,
        summary_text,
        context_usage_pct,
        exclude_from_seq,
        ended_at_ms,
    )
    .map(Some)
}

fn insert_episode_row(
    tx: &rusqlite::Transaction<'_>,
    session: &JournalSessionRecord,
    trigger_reason: EpisodeTriggerReason,
    summary_text: &str,
    context_usage_pct: Option<u8>,
    exclude_from_seq: Option<u64>,
    ended_at_ms: u64,
) -> io::Result<JournalEpisodeRecord> {
    let sid_i64 = u64_to_i64(session.session_id.0);
    let boundary_i64 = u64_to_i64(session.context_boundary_seq);
    let upper_excl_i64 = exclude_from_seq.map_or(i64::MAX, u64_to_i64);

    let (min_seq_opt, max_seq_opt, min_ts_opt): (Option<i64>, Option<i64>, Option<i64>) = tx
        .query_row(
            "SELECT MIN(seq), MAX(seq), MIN(created_at_ms) \
             FROM bot_chat_items \
             WHERE session_id = ?1 \
               AND seq > ?2 \
               AND seq < ?3 \
               AND kind IN ('user', 'assistant')",
            params![sid_i64, boundary_i64, upper_excl_i64],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(sql_err)?;
    let item_seq_start = min_seq_opt.map_or(session.context_boundary_seq, i64_to_u64);
    let item_seq_end = max_seq_opt.map_or(session.context_boundary_seq, i64_to_u64);
    let started_at_ms = min_ts_opt.map_or(session.created_at_ms, i64_to_u64);

    let next_epoch_i64: i64 = tx
        .query_row(
            "SELECT COALESCE(MAX(epoch_seq), 0) + 1 FROM bot_episodes WHERE session_id = ?1",
            params![sid_i64],
            |row| row.get(0),
        )
        .map_err(sql_err)?;
    let pct_i64 = context_usage_pct.map(i64::from);
    let id: i64 = tx
        .query_row(
            "INSERT INTO bot_episodes (\
                bot_id, session_id, epoch_seq, started_at_ms, ended_at_ms, \
                trigger_reason, summary_text, item_seq_start, item_seq_end, \
                context_usage_pct\
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) \
             RETURNING id",
            params![
                session.bot_id.as_str(),
                sid_i64,
                next_epoch_i64,
                u64_to_i64(started_at_ms),
                u64_to_i64(ended_at_ms),
                trigger_reason.as_str(),
                summary_text,
                u64_to_i64(item_seq_start),
                u64_to_i64(item_seq_end),
                pct_i64,
            ],
            |row| row.get(0),
        )
        .map_err(sql_err)?;
    Ok(JournalEpisodeRecord {
        id,
        bot_id: session.bot_id.clone(),
        session_id: session.session_id,
        epoch_seq: i64_to_u64(next_epoch_i64),
        started_at_ms,
        ended_at_ms,
        trigger_reason,
        summary_text: summary_text.to_owned(),
        item_seq_start,
        item_seq_end,
        context_usage_pct,
    })
}

fn row_to_episode(row: &rusqlite::Row<'_>) -> rusqlite::Result<JournalEpisodeRecord> {
    let id: i64 = row.get(0)?;
    let bot_id_raw: String = row.get(1)?;
    let sid: i64 = row.get(2)?;
    let epoch_seq: i64 = row.get(3)?;
    let started_at_ms: i64 = row.get(4)?;
    let ended_at_ms: i64 = row.get(5)?;
    let reason_raw: String = row.get(6)?;
    let summary_text: String = row.get(7)?;
    let item_seq_start: i64 = row.get(8)?;
    let item_seq_end: i64 = row.get(9)?;
    let pct_opt: Option<i64> = row.get(10)?;

    let bot_id = BotId::new(&bot_id_raw).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(err))
    })?;
    let trigger_reason =
        EpisodeTriggerReason::parse(&reason_raw).unwrap_or(EpisodeTriggerReason::IdleGap);
    let context_usage_pct = pct_opt
        .filter(|&v| v >= 0)
        .and_then(|v| u8::try_from(v.min(100)).ok());

    Ok(JournalEpisodeRecord {
        id,
        bot_id,
        session_id: SessionId(i64_to_u64(sid)),
        epoch_seq: i64_to_u64(epoch_seq),
        started_at_ms: i64_to_u64(started_at_ms),
        ended_at_ms: i64_to_u64(ended_at_ms),
        trigger_reason,
        summary_text,
        item_seq_start: i64_to_u64(item_seq_start),
        item_seq_end: i64_to_u64(item_seq_end),
        context_usage_pct,
    })
}

fn load_submission_by_id(
    conn: &Connection,
    submission_id: &str,
) -> io::Result<Option<BotChatSubmission>> {
    let mut stmt = conn.prepare(SQL_SELECT_SUBMISSION_BY_ID).map_err(sql_err)?;
    stmt.query_row(params![submission_id], row_to_submission)
        .optional()
        .map_err(sql_err)
}

fn row_to_session(row: &rusqlite::Row<'_>) -> rusqlite::Result<JournalSessionRecord> {
    let sid: i64 = row.get(0)?;
    let bot_id_raw: String = row.get(1)?;
    let kind_raw: String = row.get(2)?;
    let link_id: Option<String> = row.get(3)?;
    let cwd: String = row.get(4)?;
    let engine_raw: String = row.get(5)?;
    let lifecycle_raw: String = row.get(6)?;
    let provider: String = row.get(7)?;
    let model: Option<String> = row.get(8)?;
    let effort: Option<String> = row.get(9)?;
    let perm_raw: Option<String> = row.get(10)?;
    let account_home: Option<String> = row.get(11)?;
    let runtime_fence: i64 = row.get(12)?;
    let context_boundary_id: String = row.get(13)?;
    let context_boundary_seq: i64 = row.get(14)?;
    let handles_json: String = row.get(15)?;
    let handoff_json: Option<String> = row.get(16)?;
    let staged_json: Option<String> = row.get(17)?;
    let label: String = row.get(18)?;
    let label_source: String = row.get(19)?;
    let first_prompt: Option<String> = row.get(20)?;
    let last_message: Option<String> = row.get(21)?;
    let last_error: Option<String> = row.get(22)?;
    let usage_json: Option<String> = row.get(23)?;
    let created_at_ms: i64 = row.get(24)?;
    let last_activity_at_ms: i64 = row.get(25)?;
    let last_owner_message_at_ms: i64 = row.get(26)?;
    let updated_at_ms: i64 = row.get(27)?;

    let bot_id = BotId::new(&bot_id_raw).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(err))
    })?;
    let kind = BotSessionKind::parse(&kind_raw).unwrap_or_else(|| {
        if link_id.is_some() {
            BotSessionKind::External
        } else {
            BotSessionKind::Home
        }
    });
    let engine_mode = BotEngineMode::parse(&engine_raw).unwrap_or(BotEngineMode::Pty);
    let lifecycle =
        BotSessionLifecycle::parse(&lifecycle_raw).unwrap_or(BotSessionLifecycle::AtRest);
    let permission_mode = perm_raw.as_deref().and_then(parse_permission);
    let provider_handles: Vec<ProviderHandle> = if handles_json.is_empty() || handles_json == "[]" {
        Vec::new()
    } else {
        serde_json::from_str(&handles_json).unwrap_or_default()
    };
    let provider_handoff: Option<ProviderSwitchHandoff> = handoff_json
        .as_deref()
        .filter(|s| !s.is_empty() && *s != "null")
        .and_then(|s| serde_json::from_str(s).ok());
    let staged_switch: Option<StagedTargetSelection> = staged_json
        .as_deref()
        .filter(|s| !s.is_empty() && *s != "null")
        .and_then(|s| serde_json::from_str(s).ok());
    let context_usage: Option<ContextUsageSnapshot> = usage_json
        .as_deref()
        .filter(|s| !s.is_empty() && *s != "null")
        .and_then(|s| serde_json::from_str(s).ok());

    Ok(JournalSessionRecord {
        session_id: SessionId(i64_to_u64(sid)),
        bot_id,
        kind,
        link_id,
        cwd,
        engine_mode,
        lifecycle,
        provider,
        model,
        effort,
        permission_mode,
        account_home,
        runtime_fence: i64_to_u64(runtime_fence).max(1),
        context_boundary_id,
        context_boundary_seq: i64_to_u64(context_boundary_seq),
        provider_handles,
        provider_handoff,
        staged_switch,
        label,
        label_source,
        first_prompt,
        last_message,
        last_error,
        context_usage,
        created_at_ms: i64_to_u64(created_at_ms),
        last_activity_at_ms: i64_to_u64(last_activity_at_ms),
        last_owner_message_at_ms: i64_to_u64(last_owner_message_at_ms),
        updated_at_ms: i64_to_u64(updated_at_ms),
    })
}

fn row_to_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<JournalItemRecord> {
    let seq: i64 = row.get(0)?;
    let sid: i64 = row.get(1)?;
    let item_key: String = row.get(2)?;
    let turn_id: String = row.get(3)?;
    let fence: i64 = row.get(4)?;
    let kind_raw: String = row.get(5)?;
    let text: String = row.get(6)?;
    let title: String = row.get(7)?;
    let tool_name: String = row.get(8)?;
    let tool_id: String = row.get(9)?;
    let file_path: String = row.get(10)?;
    let is_error: i64 = row.get(11)?;
    let multi_select: i64 = row.get(12)?;
    let options_json: String = row.get(13)?;
    let meta_json: String = row.get(14)?;
    let created_at_ms: i64 = row.get(15)?;
    let updated_at_ms: i64 = row.get(16)?;

    let kind = JournalItemKind::parse(&kind_raw).unwrap_or(JournalItemKind::Assistant);
    let options: Vec<ChatQuestionOption> = if options_json.is_empty() || options_json == "[]" {
        Vec::new()
    } else {
        serde_json::from_str(&options_json).unwrap_or_default()
    };

    Ok(JournalItemRecord {
        seq: i64_to_u64(seq),
        session_id: SessionId(i64_to_u64(sid)),
        item_key,
        turn_id,
        fence: i64_to_u64(fence),
        kind,
        text,
        title,
        tool_name,
        tool_id,
        file_path,
        is_error: is_error != 0,
        multi_select: multi_select != 0,
        options,
        meta_json,
        created_at_ms: i64_to_u64(created_at_ms),
        updated_at_ms: i64_to_u64(updated_at_ms),
    })
}

fn row_to_submission(row: &rusqlite::Row<'_>) -> rusqlite::Result<BotChatSubmission> {
    let submission_id: String = row.get(0)?;
    let sid: i64 = row.get(1)?;
    let fence: i64 = row.get(2)?;
    let prompt_text: String = row.get(3)?;
    let state_raw: String = row.get(4)?;
    let echo_observed: i64 = row.get(5)?;
    let error_text: Option<String> = row.get(6)?;
    let created_at_ms: i64 = row.get(7)?;
    let updated_at_ms: i64 = row.get(8)?;

    let dispatch_state = SubmissionState::parse(&state_raw).unwrap_or(SubmissionState::Failed);

    Ok(BotChatSubmission {
        submission_id,
        session_id: SessionId(i64_to_u64(sid)),
        fence: i64_to_u64(fence),
        prompt_text,
        dispatch_state,
        echo_observed: echo_observed != 0,
        error_text,
        created_at_ms: i64_to_u64(created_at_ms),
        updated_at_ms: i64_to_u64(updated_at_ms),
    })
}

fn continuation_record_bytes(rec: &JournalItemRecord) -> usize {
    rec.text
        .len()
        .saturating_add(rec.title.len())
        .saturating_add(rec.tool_name.len())
        .saturating_add(rec.tool_id.len())
        .saturating_add(rec.file_path.len())
}

fn single_line_preview(raw: &str) -> Option<String> {
    let line = raw.lines().map(str::trim).find(|line| !line.is_empty())?;
    let clamped = clamp_utf8_bytes(line, MAX_PREVIEW_BYTES).trim_end();
    (!clamped.is_empty()).then(|| clamped.to_owned())
}

fn normalize_provider(raw: &str) -> String {
    krill_proto::agent::canonical_id(raw)
        .trim()
        .to_ascii_lowercase()
}

fn normalize_opt_str(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

const fn permission_to_str(p: Permission) -> &'static str {
    match p {
        Permission::Manual => "manual",
        Permission::Yolo => "yolo",
    }
}

fn parse_permission(raw: &str) -> Option<Permission> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "manual" => Some(Permission::Manual),
        "yolo" => Some(Permission::Yolo),
        _ => None,
    }
}

fn u64_to_i64(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

fn i64_to_u64(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

fn sql_err(err: rusqlite::Error) -> io::Error {
    io::Error::other(err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_db(label: &str) -> (PathBuf, PathBuf) {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "krilld-bot-journal-{label}-{}-{n}",
            std::process::id()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let db = dir.join("bot-chats.db");
        (dir, db)
    }

    fn base_session_params(
        sid: u64,
        bot_id: &BotId,
        provider: &str,
        account_home: Option<&str>,
    ) -> UpsertAtRestSessionParams {
        UpsertAtRestSessionParams {
            session_id: SessionId(sid),
            bot_id: bot_id.clone(),
            kind: BotSessionKind::Home,
            link_id: None,
            cwd: "/tmp/bot-home".to_owned(),
            engine_mode: BotEngineMode::Structured,
            provider: provider.to_owned(),
            model: Some("claude-opus-4-6".to_owned()),
            effort: Some("high".to_owned()),
            permission_mode: Some(Permission::Yolo),
            account_home: account_home.map(str::to_owned),
            label: "Home".to_owned(),
            label_source: "default".to_owned(),
        }
    }

    fn text_item(key: &str, kind: JournalItemKind, text: &str) -> JournalItemInput {
        JournalItemInput {
            item_key: key.to_owned(),
            turn_id: "turn-1".to_owned(),
            fence: 1,
            kind,
            text: text.to_owned(),
            title: String::new(),
            tool_name: String::new(),
            tool_id: String::new(),
            file_path: String::new(),
            is_error: false,
            multi_select: false,
            options: Vec::new(),
            meta_json: "{}".to_owned(),
        }
    }

    #[test]
    fn journal_lazy_open_schema_v1_pragmas_0600_and_symlink_guard() {
        let (dir, db_path) = temp_db("lazy-init");
        let journal = BotChatJournal::new(db_path.clone());

        // Zero FDs / zero file creation on read-only queries before first write.
        assert!(!journal.is_open());
        assert!(!db_path.exists());
        assert_eq!(journal.get_session(SessionId(1)).unwrap(), None);
        assert!(journal.list_bot_sessions(None, true).unwrap().is_empty());
        assert_eq!(journal.poll_items(SessionId(1), 0).unwrap(), None);
        assert!(
            journal
                .continuation_context(SessionId(1), 0, DEFAULT_CONTINUATION_MAX_BYTES, 256)
                .unwrap()
                .is_empty()
        );
        assert!(
            journal
                .fail_ambiguous_dispatching_on_boot("boot", 100)
                .unwrap()
                .is_empty()
        );
        assert!(!journal.is_open());
        assert!(!db_path.exists());

        // First write opens SQLite, initializes schema v1, and sets WAL + pragmas.
        let bot_id = BotId::new("bot-journal-init").unwrap();
        let rec = journal
            .upsert_at_rest_session(&base_session_params(10, &bot_id, "claude", None), 1_000)
            .unwrap();
        assert!(journal.is_open());
        assert!(db_path.exists());
        assert_eq!(rec.lifecycle, BotSessionLifecycle::AtRest);
        assert_eq!(rec.runtime_fence, 1);

        // Verify schema_version metadata, user_version, WAL mode, foreign_keys, and 4 tables.
        journal
            .with_conn(|conn| {
                let schema_ver: String = conn
                    .query_row(
                        "SELECT value FROM bot_chat_meta WHERE key = 'schema_version'",
                        [],
                        |r| r.get(0),
                    )
                    .map_err(sql_err)?;
                assert_eq!(schema_ver, "2");

                let user_ver: i64 = conn
                    .query_row("PRAGMA user_version", [], |r| r.get(0))
                    .map_err(sql_err)?;
                assert_eq!(user_ver, CURRENT_DB_VERSION);

                let mode: String = conn
                    .query_row("PRAGMA journal_mode", [], |r| r.get(0))
                    .map_err(sql_err)?;
                assert_eq!(mode.to_ascii_lowercase(), "wal");

                let fk: i64 = conn
                    .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
                    .map_err(sql_err)?;
                assert_eq!(fk, 1);

                for table in [
                    "bot_chat_meta",
                    "bot_chat_sessions",
                    "bot_chat_items",
                    "bot_chat_submissions",
                    "bot_episodes",
                ] {
                    let count: i64 = conn
                        .query_row(
                            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                            params![table],
                            |r| r.get(0),
                        )
                        .map_err(sql_err)?;
                    assert_eq!(count, 1, "missing table {table}");
                }
                Ok(())
            })
            .unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "bot-chats.db must be mode 0600");

            // Symlink guard rejects opening a symlinked DB file.
            let target = dir.join("real.db");
            fs::write(&target, b"").unwrap();
            let symlink_db = dir.join("link.db");
            std::os::unix::fs::symlink(&target, &symlink_db).unwrap();
            let bad = BotChatJournal::new(symlink_db);
            let err = bad
                .upsert_at_rest_session(&base_session_params(11, &bot_id, "claude", None), 1_000)
                .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        }

        // Shutdown checkpoints WAL and closes connection cleanly.
        journal.shutdown();
        assert!(!journal.is_open());

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn journal_session_crud_bulk_at_rest_option_sync_and_cascade_delete() {
        let (dir, db_path) = temp_db("crud-bulk");
        let journal = BotChatJournal::new(db_path);
        let bot_id = BotId::new("bot-crud").unwrap();

        // Create 2 AtRest claude sessions, 1 Live claude session, and 1 AtRest codex session.
        let mut s1_p = base_session_params(1, &bot_id, "claude", None);
        s1_p.link_id = Some("slack:C1:T1".to_owned());
        s1_p.kind = BotSessionKind::External;
        journal.upsert_at_rest_session(&s1_p, 100).unwrap();

        journal
            .upsert_at_rest_session(&base_session_params(2, &bot_id, "claude", None), 200)
            .unwrap();

        journal
            .upsert_at_rest_session(&base_session_params(3, &bot_id, "claude", None), 300)
            .unwrap();
        journal
            .update_session_lifecycle(
                SessionId(3),
                None,
                BotSessionLifecycle::Live,
                FieldPatch::Unchanged,
                310,
            )
            .unwrap();

        let mut s4_p = base_session_params(4, &bot_id, "codex", None);
        s4_p.model = Some("gpt-5.4".to_owned());
        s4_p.effort = Some("medium".to_owned());
        journal.upsert_at_rest_session(&s4_p, 400).unwrap();

        // Find by link returns session 1.
        let by_link = journal
            .find_session_by_link(&bot_id, "slack:C1:T1")
            .unwrap()
            .unwrap();
        assert_eq!(by_link.session_id, SessionId(1));

        // Bulk update model on AtRest claude sessions: updates s1 & s2, auto-clears dependent effort,
        // leaves Live s3 and codex s4 untouched.
        let changed = journal
            .bulk_update_at_rest_options(
                &bot_id,
                Some("claude"),
                &FieldPatch::Set("claude-sonnet-4-6".to_owned()),
                &FieldPatch::Unchanged,
                Some(Permission::Manual),
                500,
            )
            .unwrap();
        assert_eq!(changed, 2);

        for sid in [SessionId(1), SessionId(2)] {
            let s = journal.get_session(sid).unwrap().unwrap();
            assert_eq!(s.model.as_deref(), Some("claude-sonnet-4-6"));
            assert_eq!(
                s.effort, None,
                "dependent effort must clear when model changes"
            );
            assert_eq!(s.permission_mode, Some(Permission::Manual));
        }
        let s3 = journal.get_session(SessionId(3)).unwrap().unwrap();
        assert_eq!(s3.model.as_deref(), Some("claude-opus-4-6"));
        assert_eq!(s3.effort.as_deref(), Some("high"));

        let s4 = journal.get_session(SessionId(4)).unwrap().unwrap();
        assert_eq!(s4.model.as_deref(), Some("gpt-5.4"));
        assert_eq!(s4.effort.as_deref(), Some("medium"));

        // Staged switch, context usage, provider handles, summary projection, and close.
        let staged = StagedTargetSelection {
            agent_id: "codex".to_owned(),
            model: Some("gpt-5.4".to_owned()),
            effort: Some("high".to_owned()),
            permission_mode: Some(Permission::Yolo),
            model_label: Some("GPT-5.4".to_owned()),
        };
        assert!(
            journal
                .set_staged_switch(SessionId(3), Some(&staged), 600)
                .unwrap()
        );
        let usage = ContextUsageSnapshot {
            input_tokens: 1_500,
            cache_creation_input_tokens: 200,
            cache_read_input_tokens: 300,
            output_tokens: 400,
            context_window_tokens: 200_000,
            model: "claude-opus-4-6".to_owned(),
            captured_at_ms: 610,
        };
        assert!(
            journal
                .set_context_usage(SessionId(3), Some(&usage), 610)
                .unwrap()
        );
        let handle = ProviderHandle {
            provider: "claude".to_owned(),
            native_id: "uuid-1".to_owned(),
            leaf_uuid: Some("leaf-1".to_owned()),
            account_home: None,
            updated_at_ms: 620,
        };
        assert!(
            journal
                .set_provider_handles(SessionId(3), std::slice::from_ref(&handle), 620)
                .unwrap()
        );

        let s3_full = journal.get_session(SessionId(3)).unwrap().unwrap();
        assert_eq!(s3_full.staged_switch.as_ref(), Some(&staged));
        assert_eq!(s3_full.context_usage.as_ref(), Some(&usage));
        assert_eq!(s3_full.provider_handles, vec![handle]);
        let summary = s3_full.to_session_summary(4242, true);
        assert!(summary.live);
        assert_eq!(summary.pid, 4242);
        assert_eq!(summary.engine_mode, BotEngineMode::Structured);
        assert_eq!(summary.lifecycle, BotSessionLifecycle::Live);
        assert_eq!(summary.active_agent_id.as_deref(), Some("claude"));
        assert_eq!(summary.staged_agent_id.as_deref(), Some("codex"));

        // Mark session 4 closed; list without include_closed omits it.
        assert!(journal.mark_closed(SessionId(4), 700).unwrap());
        assert_eq!(
            journal
                .list_bot_sessions(Some(&bot_id), false)
                .unwrap()
                .len(),
            3
        );
        assert_eq!(
            journal
                .list_bot_sessions(Some(&bot_id), true)
                .unwrap()
                .len(),
            4
        );

        // Append item + submission on session 2, then delete_bot_sessions -> cascades cleanly.
        journal
            .append_item(
                SessionId(2),
                &text_item("u1", JournalItemKind::User, "hi"),
                710,
            )
            .unwrap();
        journal
            .create_submission("sub-cascade", SessionId(2), 1, "hi", 710)
            .unwrap();
        assert_eq!(journal.delete_bot_sessions(&bot_id).unwrap(), 4);
        assert!(
            journal
                .list_bot_sessions(Some(&bot_id), true)
                .unwrap()
                .is_empty()
        );
        assert_eq!(journal.get_submission("sub-cascade").unwrap(), None);

        journal.shutdown();
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn journal_poll_items_dedup_pagination_byte_budget_and_latest_page() {
        let (dir, db_path) = temp_db("poll-pagination");
        let journal = BotChatJournal::new(db_path);
        let bot_id = BotId::new("bot-poll").unwrap();
        let sid = SessionId(20);
        journal
            .upsert_at_rest_session(&base_session_params(20, &bot_id, "claude", None), 100)
            .unwrap();

        // Deduplication on (session_id, item_key) returns identical seq and updates content.
        let seq1 = journal
            .append_item(
                sid,
                &text_item("k0", JournalItemKind::User, "first draft"),
                110,
            )
            .unwrap();
        let seq1_dup = journal
            .append_item(
                sid,
                &text_item("k0", JournalItemKind::User, "final text"),
                120,
            )
            .unwrap();
        assert_eq!(seq1, seq1_dup);

        // Insert 149 more items (total 150) to verify MAX_CHAT_ITEMS = 128 pagination.
        for i in 1..150_usize {
            let kind = if i % 2 == 0 {
                JournalItemKind::User
            } else {
                JournalItemKind::Assistant
            };
            let seq = journal
                .append_item(
                    sid,
                    &text_item(&format!("k{i}"), kind, &format!("msg-{i:03}")),
                    120 + u64::try_from(i).unwrap_or(0),
                )
                .unwrap();
            assert!(seq > seq1);
        }

        let page1 = journal.poll_items(sid, 0).unwrap().unwrap();
        assert!(page1.bound && !page1.reset);
        assert!(is_bot_chat_journal_session_id(&page1.session_id));
        assert_eq!(page1.items.len(), MAX_CHAT_ITEMS);
        assert_eq!(
            page1.items.first().map(|i| i.text.as_str()),
            Some("final text")
        );
        assert_eq!(page1.items.last().map(|i| i.text.as_str()), Some("msg-127"));

        let page2 = journal.poll_items(sid, page1.next_offset).unwrap().unwrap();
        assert!(page2.bound && !page2.reset);
        assert_eq!(page2.items.len(), 22);
        assert_eq!(
            page2.items.first().map(|i| i.text.as_str()),
            Some("msg-128")
        );
        assert_eq!(page2.items.last().map(|i| i.text.as_str()), Some("msg-149"));

        let page3 = journal.poll_items(sid, page2.next_offset).unwrap().unwrap();
        assert!(page3.items.is_empty());
        assert_eq!(page3.next_offset, page2.next_offset);

        // Stale offset beyond max_seq resets cleanly.
        let reset_snap = journal
            .poll_items(sid, page2.next_offset.saturating_add(999))
            .unwrap()
            .unwrap();
        assert!(reset_snap.reset);
        assert_eq!(reset_snap.next_offset, 0);
        assert!(reset_snap.items.is_empty());

        // latest_items_page backwards pagination + exact bounded replay parity.
        let (tail, start1) = journal.latest_items_page(sid, None).unwrap().unwrap();
        assert_eq!(tail.items.len(), MAX_CHAT_ITEMS);
        assert_eq!(tail.items.first().map(|i| i.text.as_str()), Some("msg-022"));
        assert_eq!(tail.items.last().map(|i| i.text.as_str()), Some("msg-149"));
        assert!(start1 > 0);
        let replayed = journal
            .poll_items_bounded(sid, start1, Some(tail.next_offset))
            .unwrap()
            .unwrap();
        assert_eq!(replayed.items, tail.items);

        let (earlier, start2) = journal
            .latest_items_page(sid, Some(start1))
            .unwrap()
            .unwrap();
        assert_eq!(start2, 0);
        assert_eq!(earlier.items.len(), 22);
        assert_eq!(
            earlier.items.first().map(|i| i.text.as_str()),
            Some("final text")
        );

        // Byte budget test (512 KiB): 60 items x ~12 KiB (~720 KiB) must paginate across >= 2 pages.
        let sid_big = SessionId(21);
        journal
            .upsert_at_rest_session(&base_session_params(21, &bot_id, "codex", None), 500)
            .unwrap();
        let big_body = "x".repeat(12 * 1024);
        for i in 0..60_usize {
            journal
                .append_item(
                    sid_big,
                    &text_item(&format!("big-{i}"), JournalItemKind::Assistant, &big_body),
                    500 + u64::try_from(i).unwrap_or(0),
                )
                .unwrap();
        }
        let mut cursor = 0_u64;
        let mut total = 0_usize;
        let mut pages = 0_usize;
        loop {
            let snap = journal.poll_items(sid_big, cursor).unwrap().unwrap();
            if snap.items.is_empty() {
                break;
            }
            let est_page_bytes: usize = snap
                .items
                .iter()
                .map(crate::agent_history::chat::estimated_chat_item_wire_bytes)
                .sum();
            assert!(
                est_page_bytes <= MAX_CHAT_RESPONSE_BYTES,
                "page bytes {est_page_bytes} exceeded budget"
            );
            assert!(snap.next_offset > cursor);
            total += snap.items.len();
            cursor = snap.next_offset;
            pages += 1;
        }
        assert_eq!(total, 60);
        assert!(pages >= 2, "720 KiB payload should span at least 2 pages");

        journal.shutdown();
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn journal_clear_chat_divider_and_continuation_context_limits() {
        let (dir, db_path) = temp_db("clear-continuation");
        let journal = BotChatJournal::new(db_path);
        let bot_id = BotId::new("bot-clear").unwrap();
        let sid = SessionId(30);
        journal
            .upsert_at_rest_session(&base_session_params(30, &bot_id, "claude", None), 100)
            .unwrap();

        journal
            .append_item(
                sid,
                &text_item("pre-1", JournalItemKind::User, "old question"),
                110,
            )
            .unwrap();
        journal
            .append_item(
                sid,
                &text_item("pre-2", JournalItemKind::Assistant, "old answer"),
                120,
            )
            .unwrap();

        // /clear keeps visible history above the divider and advances boundary_seq past it.
        let cleared = journal.clear_chat(sid, None, 200).unwrap();
        assert_eq!(cleared.runtime_fence, 2);
        assert!(cleared.context_boundary_id.starts_with("clear:200:2"));
        assert_eq!(cleared.session.context_boundary_seq, cleared.divider_seq);
        assert_eq!(cleared.session.lifecycle, BotSessionLifecycle::AtRest);
        assert!(cleared.session.provider_handles.is_empty());
        assert!(cleared.session.provider_handoff.is_none());

        // Visible poll_items includes pre-clear items + encoded divider card.
        let polled = journal.poll_items(sid, 0).unwrap().unwrap();
        assert_eq!(polled.items.len(), 3);
        let div = polled.items.get(2).unwrap();
        assert_eq!(div.kind, ChatItemKind::Assistant);
        assert_eq!(div.tool_name, DIVIDER_CONTEXT_CLEAR);
        assert_eq!(div.title, "Context cleared");

        // Continuation context right after /clear is empty.
        assert!(
            journal
                .continuation_context(
                    sid,
                    cleared.session.context_boundary_seq,
                    DEFAULT_CONTINUATION_MAX_BYTES,
                    DEFAULT_CONTINUATION_MAX_ROWS,
                )
                .unwrap()
                .is_empty()
        );

        // Append 280 post-clear messages + 2 notice dividers -> row cap keeps latest 256 non-dividers
        // in chronological order and excludes dividers.
        for i in 0..280_usize {
            let kind = if i % 2 == 0 {
                JournalItemKind::User
            } else {
                JournalItemKind::Assistant
            };
            journal
                .append_item(
                    sid,
                    &text_item(&format!("post-{i}"), kind, &format!("post-msg-{i:03}")),
                    300 + u64::try_from(i).unwrap_or(0),
                )
                .unwrap();
            if i == 100 || i == 250 {
                journal
                    .append_item(
                        sid,
                        &text_item(&format!("notice-{i}"), JournalItemKind::Notice, "divider"),
                        300 + u64::try_from(i).unwrap_or(0),
                    )
                    .unwrap();
            }
        }
        let ctx_rows = journal
            .continuation_context(
                sid,
                cleared.session.context_boundary_seq,
                DEFAULT_CONTINUATION_MAX_BYTES,
                DEFAULT_CONTINUATION_MAX_ROWS,
            )
            .unwrap();
        assert_eq!(ctx_rows.len(), DEFAULT_CONTINUATION_MAX_ROWS);
        assert!(ctx_rows.iter().all(|r| !r.kind.is_divider()));
        assert_eq!(
            ctx_rows.first().map(|r| r.text.as_str()),
            Some("post-msg-024")
        );
        assert_eq!(
            ctx_rows.last().map(|r| r.text.as_str()),
            Some("post-msg-279")
        );

        // Byte cap (128 KiB) stops at the newest tail that fits cleanly.
        let sid_bytes = SessionId(31);
        journal
            .upsert_at_rest_session(&base_session_params(31, &bot_id, "claude", None), 100)
            .unwrap();
        let chunk = "한".repeat(4_000); // 12,000 UTF-8 bytes each
        for i in 0..20_usize {
            journal
                .append_item(
                    sid_bytes,
                    &text_item(&format!("ko-{i}"), JournalItemKind::Assistant, &chunk),
                    200 + u64::try_from(i).unwrap_or(0),
                )
                .unwrap();
        }
        let ctx_bytes = journal
            .continuation_context(
                sid_bytes,
                0,
                DEFAULT_CONTINUATION_MAX_BYTES,
                DEFAULT_CONTINUATION_MAX_ROWS,
            )
            .unwrap();
        // 10 * 12,000 = 120,000 <= 131,072; 11 * 12,000 = 132,000 > 131,072.
        assert_eq!(ctx_bytes.len(), 10);
        let total_bytes: usize = ctx_bytes.iter().map(continuation_record_bytes).sum();
        assert!(total_bytes <= DEFAULT_CONTINUATION_MAX_BYTES);
        assert_eq!(
            ctx_bytes.first().map(|r| r.item_key.as_str()),
            Some("ko-10")
        );
        assert_eq!(ctx_bytes.last().map(|r| r.item_key.as_str()), Some("ko-19"));

        // Tiny byte budget on multibyte Korean single item truncates safely on UTF-8 char boundary.
        let tiny = journal.continuation_context(sid_bytes, 0, 10, 256).unwrap();
        assert_eq!(tiny.len(), 1);
        assert!(tiny.first().unwrap().text.len() <= 10);
        assert_eq!(tiny.first().unwrap().text, "한한한");

        journal.shutdown();
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn journal_provider_switch_zero_loss_chain_restore_and_negative_guards() {
        let (dir, db_path) = temp_db("switch-chain");
        let journal = BotChatJournal::new(db_path);
        let bot_id = BotId::new("bot-switch").unwrap();
        let sid = SessionId(40);

        journal
            .upsert_at_rest_session(
                &base_session_params(40, &bot_id, "claude", Some("/acct/primary")),
                100,
            )
            .unwrap();
        let claude_handle = ProviderHandle {
            provider: "claude".to_owned(),
            native_id: "claude-uuid-orig".to_owned(),
            leaf_uuid: Some("leaf-orig".to_owned()),
            account_home: Some("/acct/primary".to_owned()),
            updated_at_ms: 110,
        };
        journal
            .upsert_provider_handle(sid, claude_handle.clone(), 110)
            .unwrap();
        journal
            .append_item(sid, &text_item("m1", JournalItemKind::User, "hello"), 120)
            .unwrap();

        // A (claude) -> B (codex): forward switch captures A's handle chain.
        let ab = journal
            .commit_provider_switch(
                &CommitProviderSwitchParams {
                    session_id: sid,
                    target_provider: "codex".to_owned(),
                    target_engine_mode: BotEngineMode::Structured,
                    model: FieldPatch::Set("gpt-5.4".to_owned()),
                    effort: FieldPatch::Unchanged,
                    permission_mode: None,
                    account_home: FieldPatch::Set("/acct/codex".to_owned()),
                    from_label: Some("Claude".to_owned()),
                    to_label: Some("Codex".to_owned()),
                },
                200,
            )
            .unwrap();
        assert!(ab.switched_provider);
        assert!(!ab.restored_previous_handles);
        assert!(ab.divider_seq.is_some());
        assert_eq!(ab.session.provider, "codex");
        assert!(ab.session.provider_handles.is_empty());
        assert_eq!(ab.session.context_boundary_seq, 0);
        let handoff_ab = ab.session.provider_handoff.as_ref().unwrap();
        assert_eq!(handoff_ab.origin_provider, "claude");
        assert_eq!(handoff_ab.previous_handles, vec![claude_handle.clone()]);
        assert!(handoff_ab.context_required);

        // B (codex) -> C (agy) with 0 handles created on B: preserves A's earliest chain!
        let bc = journal
            .commit_provider_switch(
                &CommitProviderSwitchParams {
                    session_id: sid,
                    target_provider: "agy".to_owned(),
                    target_engine_mode: BotEngineMode::Pty,
                    model: FieldPatch::Unchanged,
                    effort: FieldPatch::Unchanged,
                    permission_mode: None,
                    account_home: FieldPatch::Clear,
                    from_label: Some("Codex".to_owned()),
                    to_label: Some("Antigravity".to_owned()),
                },
                300,
            )
            .unwrap();
        assert!(bc.switched_provider && !bc.restored_previous_handles);
        assert_eq!(bc.session.engine_mode, BotEngineMode::Pty);
        let handoff_bc = bc.session.provider_handoff.as_ref().unwrap();
        assert_eq!(handoff_bc.origin_provider, "claude");
        assert_eq!(handoff_bc.previous_handles, vec![claude_handle.clone()]);

        // Negative guard: wrong account_home blocks zero-loss restore.
        assert!(!can_restore_previous_provider_handle_chain(
            &bc.session,
            "claude",
            Some("/acct/other")
        ));
        assert!(can_restore_previous_provider_handle_chain(
            &bc.session,
            "claude",
            Some("/acct/primary")
        ));

        // C (agy) -> A (claude) with matching account_home & 0 handles created: ZERO-LOSS RESTORE!
        let ca = journal
            .commit_provider_switch(
                &CommitProviderSwitchParams {
                    session_id: sid,
                    target_provider: "claude".to_owned(),
                    target_engine_mode: BotEngineMode::Structured,
                    model: FieldPatch::Set("claude-opus-4-6".to_owned()),
                    effort: FieldPatch::Set("high".to_owned()),
                    permission_mode: None,
                    account_home: FieldPatch::Set("/acct/primary".to_owned()),
                    from_label: Some("Antigravity".to_owned()),
                    to_label: Some("Claude".to_owned()),
                },
                400,
            )
            .unwrap();
        assert!(ca.switched_provider);
        assert!(ca.restored_previous_handles);
        assert_eq!(ca.session.provider_handles, vec![claude_handle.clone()]);
        assert_eq!(ca.session.context_boundary_id, "");
        assert_eq!(ca.session.provider_handoff, None);

        // Poll items shows all 3 harness_switch dividers with proper tool_name & titles.
        let polled = journal.poll_items(sid, 0).unwrap().unwrap();
        let dividers: Vec<_> = polled
            .items
            .iter()
            .filter(|i| i.tool_name == DIVIDER_HARNESS_SWITCH)
            .map(|i| i.title.as_str())
            .collect();
        assert_eq!(
            dividers,
            vec![
                "Switched from Claude to Codex",
                "Switched from Codex to Antigravity",
                "Switched back to Claude",
            ]
        );

        // Switch claude -> codex, record a codex handle + clear_handoff_required ->
        // switching back codex -> claude must NOT restore old claude handle!
        journal
            .commit_provider_switch(
                &CommitProviderSwitchParams {
                    session_id: sid,
                    target_provider: "codex".to_owned(),
                    target_engine_mode: BotEngineMode::Structured,
                    model: FieldPatch::Unchanged,
                    effort: FieldPatch::Unchanged,
                    permission_mode: None,
                    account_home: FieldPatch::Set("/acct/codex".to_owned()),
                    from_label: None,
                    to_label: None,
                },
                500,
            )
            .unwrap();
        assert!(journal.clear_handoff_required(sid, 510).unwrap());
        assert!(!journal.clear_handoff_required(sid, 515).unwrap());
        let after_clear = journal.get_session(sid).unwrap().unwrap();
        assert!(
            !after_clear
                .provider_handoff
                .as_ref()
                .unwrap()
                .context_required
        );

        journal
            .upsert_provider_handle(
                sid,
                ProviderHandle {
                    provider: "codex".to_owned(),
                    native_id: "thread-codex-1".to_owned(),
                    leaf_uuid: None,
                    account_home: Some("/acct/codex".to_owned()),
                    updated_at_ms: 520,
                },
                520,
            )
            .unwrap();
        let back_after_work = journal
            .commit_provider_switch(
                &CommitProviderSwitchParams {
                    session_id: sid,
                    target_provider: "claude".to_owned(),
                    target_engine_mode: BotEngineMode::Structured,
                    model: FieldPatch::Unchanged,
                    effort: FieldPatch::Unchanged,
                    permission_mode: None,
                    account_home: FieldPatch::Set("/acct/primary".to_owned()),
                    from_label: None,
                    to_label: None,
                },
                600,
            )
            .unwrap();
        assert!(!back_after_work.restored_previous_handles);
        assert!(back_after_work.session.provider_handles.is_empty());
        assert_eq!(
            back_after_work
                .session
                .provider_handoff
                .as_ref()
                .map(|h| (h.origin_provider.as_str(), h.context_required)),
            Some(("codex", true))
        );

        // Negative guard: /clear prevents switch-back restoration.
        journal.clear_chat(sid, None, 700).unwrap();
        let after_clear_sess = journal.get_session(sid).unwrap().unwrap();
        assert!(!can_restore_previous_provider_handle_chain(
            &after_clear_sess,
            "codex",
            Some("/acct/codex")
        ));

        journal.shutdown();
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn journal_submission_state_machine_and_boot_crash_recovery() {
        let (dir, db_path) = temp_db("submissions");
        let journal = BotChatJournal::new(db_path);
        let bot_id = BotId::new("bot-sub").unwrap();
        let sid = SessionId(50);
        journal
            .upsert_at_rest_session(&base_session_params(50, &bot_id, "claude", None), 100)
            .unwrap();

        // Full happy-path transition: queued -> dispatching -> echo_observed -> completed.
        let s_done = journal
            .create_submission("sub-done", sid, 1, "complete me", 110)
            .unwrap();
        assert_eq!(s_done.dispatch_state, SubmissionState::Queued);
        assert!(!s_done.echo_observed);
        assert!(journal.has_active_submissions(sid).unwrap());

        assert!(journal.mark_dispatching("sub-done", 120).unwrap());
        assert!(!journal.mark_dispatching("sub-done", 121).unwrap()); // already dispatching
        assert!(journal.mark_echo_observed("sub-done", 130).unwrap());
        let mid = journal.get_submission("sub-done").unwrap().unwrap();
        assert_eq!(mid.dispatch_state, SubmissionState::EchoObserved);
        assert!(mid.echo_observed);
        assert!(journal.mark_completed("sub-done", 140).unwrap());
        assert!(!journal.mark_failed("sub-done", "late error", 150).unwrap()); // terminal
        assert!(!journal.has_active_submissions(sid).unwrap());

        // Set up crash-recovery snapshot with queued, dispatching, echo_observed, cancelled.
        journal
            .create_submission("sub-queued", sid, 1, "still queued", 200)
            .unwrap();
        journal
            .create_submission("sub-ambig", sid, 1, "mid stdin write", 210)
            .unwrap();
        journal.mark_dispatching("sub-ambig", 211).unwrap();
        journal
            .create_submission("sub-echoed", sid, 1, "provider received", 220)
            .unwrap();
        journal.mark_dispatching("sub-echoed", 221).unwrap();
        journal.mark_echo_observed("sub-echoed", 222).unwrap();
        journal
            .create_submission("sub-cancel", sid, 1, "cancel me", 230)
            .unwrap();
        assert!(
            journal
                .mark_cancelled("sub-cancel", Some("user cancelled"), 231)
                .unwrap()
        );

        // Boot sweep fails ONLY ambiguous `dispatching` rows and leaves `queued` retryable.
        let failed_on_boot = journal
            .fail_ambiguous_dispatching_on_boot("daemon restarted during dispatch", 300)
            .unwrap();
        assert_eq!(failed_on_boot.len(), 1);
        assert_eq!(
            failed_on_boot.first().map(|s| s.submission_id.as_str()),
            Some("sub-ambig")
        );
        assert_eq!(
            failed_on_boot.first().map(|s| s.dispatch_state),
            Some(SubmissionState::Failed)
        );

        assert_eq!(
            journal
                .get_submission("sub-queued")
                .unwrap()
                .unwrap()
                .dispatch_state,
            SubmissionState::Queued
        );
        assert_eq!(
            journal
                .get_submission("sub-ambig")
                .unwrap()
                .unwrap()
                .dispatch_state,
            SubmissionState::Failed
        );
        assert_eq!(
            journal
                .get_submission("sub-ambig")
                .unwrap()
                .unwrap()
                .error_text
                .as_deref(),
            Some("daemon restarted during dispatch")
        );
        assert_eq!(
            journal
                .get_submission("sub-echoed")
                .unwrap()
                .unwrap()
                .dispatch_state,
            SubmissionState::EchoObserved
        );
        assert_eq!(
            journal
                .get_submission("sub-cancel")
                .unwrap()
                .unwrap()
                .dispatch_state,
            SubmissionState::Cancelled
        );

        // Session exit helper fails remaining in-flight `echo_observed` without touching `queued`.
        let failed_in_flight = journal
            .fail_in_flight_for_session(sid, Some(1), "child exited unexpectedly", 400)
            .unwrap();
        assert_eq!(failed_in_flight, 1);
        let remaining = journal.list_pending_submissions(sid).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(
            remaining.first().map(|s| s.submission_id.as_str()),
            Some("sub-queued")
        );

        journal.shutdown();
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn explain_query_plan_list_sessions_avoids_temp_btree() {
        let (dir, db_path) = temp_db("eqp-sessions");
        let journal = BotChatJournal::new(db_path);
        let bot_id = BotId::new("bot-eqp").unwrap();
        let sid = SessionId(7701);
        journal
            .upsert_at_rest_session(&base_session_params(sid.0, &bot_id, "claude", None), 1_000)
            .unwrap();
        let item = ChatItem {
            kind: ChatItemKind::Assistant,
            text: "hello".to_owned(),
            title: String::new(),
            tool_name: String::new(),
            tool_id: String::new(),
            file_path: String::new(),
            is_error: false,
            multi_select: false,
            options: Vec::new(),
            at: String::new(),
            translated_text: None,
        };
        let seq1 = journal
            .append_item(
                sid,
                &JournalItemInput::from_chat_item("k1", "t1", 1, &item),
                1_010,
            )
            .unwrap();
        let seq2 = journal
            .append_item(
                sid,
                &JournalItemInput::from_chat_item("k2", "t1", 1, &item),
                1_020,
            )
            .unwrap();

        // Verify EXPLAIN QUERY PLAN for all four session listing queries has zero TEMP B-TREE.
        journal
            .with_conn(|conn| {
                for (name, sql, bind_bot) in [
                    ("by_bot_all", SQL_LIST_SESSIONS_BY_BOT_ALL, true),
                    ("by_bot_open", SQL_LIST_SESSIONS_BY_BOT_OPEN, true),
                    ("all", SQL_LIST_SESSIONS_ALL, false),
                    ("open", SQL_LIST_SESSIONS_OPEN, false),
                ] {
                    let explain = format!("EXPLAIN QUERY PLAN {sql}");
                    let mut stmt = conn.prepare(&explain).map_err(sql_err)?;
                    let details: Vec<String> = if bind_bot {
                        stmt.query_map(params![bot_id.as_str()], |row| row.get::<_, String>(3))
                            .map_err(sql_err)?
                            .collect::<Result<_, _>>()
                            .map_err(sql_err)?
                    } else {
                        stmt.query_map([], |row| row.get::<_, String>(3))
                            .map_err(sql_err)?
                            .collect::<Result<_, _>>()
                            .map_err(sql_err)?
                    };
                    let joined = details.join(" | ");
                    assert!(
                        !joined.to_ascii_uppercase().contains("TEMP B-TREE"),
                        "{name} unexpectedly used TEMP B-TREE: {joined}"
                    );
                }
                Ok(())
            })
            .unwrap();

        // Idle short-circuit when after_seq == max_seq returns empty page at exact next_offset.
        let idle = journal
            .poll_items_bounded(sid, encode_journal_cursor(seq2), None)
            .unwrap()
            .unwrap();
        assert!(idle.items.is_empty());
        assert_eq!(idle.next_offset, encode_journal_cursor(seq2));

        // Latest page with end_offset == Some(seq1) returns exact 1-item window starting at 0.
        let (page, start) = journal.latest_items_page(sid, Some(seq1)).unwrap().unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(start, 0);
        let (full_page, full_start) = journal.latest_items_page(sid, None).unwrap().unwrap();
        assert_eq!(full_page.items.len(), 2);
        assert_eq!(full_start, 0);

        journal.shutdown();
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn journal_migrates_v1_to_v2_preserving_data_and_is_idempotent() {
        let (dir, db_path) = temp_db("migrate-v1-v2");
        let bot_id = BotId::new("bot-migrate").unwrap();
        let sid = SessionId(77);

        // Create a genuine v1 database without `bot_episodes` and populate all v1 tables.
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA foreign_keys = ON;
                 CREATE TABLE bot_chat_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 INSERT INTO bot_chat_meta (key, value) VALUES ('schema_version', '1');
                 CREATE TABLE bot_chat_sessions (
                     session_id INTEGER PRIMARY KEY,
                     bot_id TEXT NOT NULL,
                     kind TEXT NOT NULL,
                     link_id TEXT,
                     cwd TEXT NOT NULL,
                     engine_mode TEXT NOT NULL,
                     lifecycle TEXT NOT NULL,
                     provider TEXT NOT NULL,
                     model TEXT,
                     effort TEXT,
                     permission_mode TEXT,
                     account_home TEXT,
                     runtime_fence INTEGER NOT NULL DEFAULT 1,
                     context_boundary_id TEXT NOT NULL DEFAULT '',
                     context_boundary_seq INTEGER NOT NULL DEFAULT 0,
                     provider_handles_json TEXT NOT NULL DEFAULT '[]',
                     provider_handoff_json TEXT,
                     staged_switch_json TEXT,
                     label TEXT NOT NULL DEFAULT '',
                     label_source TEXT NOT NULL DEFAULT 'default',
                     first_prompt TEXT,
                     last_message TEXT,
                     last_error TEXT,
                     context_usage_json TEXT,
                     created_at_ms INTEGER NOT NULL,
                     last_activity_at_ms INTEGER NOT NULL,
                     updated_at_ms INTEGER NOT NULL
                 );
                 CREATE TABLE bot_chat_items (
                     seq INTEGER PRIMARY KEY AUTOINCREMENT,
                     session_id INTEGER NOT NULL REFERENCES bot_chat_sessions(session_id) ON DELETE CASCADE,
                     item_key TEXT NOT NULL,
                     turn_id TEXT NOT NULL DEFAULT '',
                     fence INTEGER NOT NULL DEFAULT 1,
                     kind TEXT NOT NULL,
                     text TEXT NOT NULL,
                     title TEXT NOT NULL,
                     tool_name TEXT NOT NULL,
                     tool_id TEXT NOT NULL,
                     file_path TEXT NOT NULL,
                     is_error INTEGER NOT NULL DEFAULT 0,
                     multi_select INTEGER NOT NULL DEFAULT 0,
                     options_json TEXT NOT NULL DEFAULT '[]',
                     meta_json TEXT NOT NULL DEFAULT '{}',
                     created_at_ms INTEGER NOT NULL,
                     updated_at_ms INTEGER NOT NULL,
                     UNIQUE(session_id, item_key)
                 );
                 CREATE TABLE bot_chat_submissions (
                     submission_id TEXT PRIMARY KEY,
                     session_id INTEGER NOT NULL REFERENCES bot_chat_sessions(session_id) ON DELETE CASCADE,
                     fence INTEGER NOT NULL,
                     prompt_text TEXT NOT NULL,
                     dispatch_state TEXT NOT NULL,
                     echo_observed INTEGER NOT NULL DEFAULT 0,
                     error_text TEXT,
                     created_at_ms INTEGER NOT NULL,
                     updated_at_ms INTEGER NOT NULL
                 );
                 INSERT INTO bot_chat_sessions (
                     session_id, bot_id, kind, cwd, engine_mode, lifecycle, provider,
                     first_prompt, last_message, created_at_ms, last_activity_at_ms, updated_at_ms
                 ) VALUES (
                     77, 'bot-migrate', 'home', '/tmp', 'structured', 'at_rest', 'claude',
                     'v1 question', 'v1 answer', 1000, 2000, 2000
                 );
                 INSERT INTO bot_chat_items (
                     session_id, item_key, kind, text, title, tool_name, tool_id, file_path,
                     created_at_ms, updated_at_ms
                 ) VALUES
                     (77, 'u1', 'user', 'v1 question', '', '', '', '', 1000, 1000),
                     (77, 'a1', 'assistant', 'v1 answer', '', '', '', '', 2000, 2000);
                 INSERT INTO bot_chat_submissions (
                     submission_id, session_id, fence, prompt_text, dispatch_state,
                     created_at_ms, updated_at_ms
                 ) VALUES ('sub-v1', 77, 1, 'v1 question', 'completed', 1000, 2000);
                 PRAGMA user_version = 1;",
            )
            .unwrap();
        }

        // Open twice to confirm migration preserves data and is fully idempotent.
        for pass in 0..2 {
            let journal = BotChatJournal::new(db_path.clone());
            let rec = journal
                .get_session(sid)
                .unwrap()
                .expect("v1 session must survive migration");
            assert_eq!(rec.bot_id, bot_id);
            assert_eq!(rec.first_prompt.as_deref(), Some("v1 question"));
            assert_eq!(rec.last_message.as_deref(), Some("v1 answer"));

            let poll = journal.poll_items(sid, 0).unwrap().unwrap();
            assert_eq!(poll.items.len(), 2, "pass {pass} lost v1 items");
            assert_eq!(poll.items[0].text, "v1 question");
            assert_eq!(poll.items[1].text, "v1 answer");

            journal
                .with_conn(|conn| {
                    let user_ver: i64 = conn
                        .query_row("PRAGMA user_version", [], |r| r.get(0))
                        .map_err(sql_err)?;
                    assert_eq!(user_ver, CURRENT_DB_VERSION);
                    let meta_ver: String = conn
                        .query_row(
                            "SELECT value FROM bot_chat_meta WHERE key = 'schema_version'",
                            [],
                            |r| r.get(0),
                        )
                        .map_err(sql_err)?;
                    assert_eq!(meta_ver, "2");
                    let sub_count: i64 = conn
                        .query_row("SELECT COUNT(*) FROM bot_chat_submissions", [], |r| {
                            r.get(0)
                        })
                        .map_err(sql_err)?;
                    assert_eq!(sub_count, 1);
                    let ep_table: i64 = conn
                        .query_row(
                            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'bot_episodes'",
                            [],
                            |r| r.get(0),
                        )
                        .map_err(sql_err)?;
                    assert_eq!(ep_table, 1);
                    Ok(())
                })
                .unwrap();

            journal.shutdown();
        }

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn journal_rollover_records_episode_divider_and_excerpt_helpers() {
        let (dir, db_path) = temp_db("rollover");
        let journal = BotChatJournal::new(db_path);
        let bot_id = BotId::new("bot-roll").unwrap();
        let sid = SessionId(88);

        journal
            .upsert_at_rest_session(&base_session_params(88, &bot_id, "claude", None), 1_000)
            .unwrap();
        journal
            .upsert_provider_handle(
                sid,
                ProviderHandle {
                    provider: "claude".to_owned(),
                    native_id: "claude-old-uuid".to_owned(),
                    leaf_uuid: None,
                    account_home: None,
                    updated_at_ms: 1_100,
                },
                1_100,
            )
            .unwrap();
        let usage = ContextUsageSnapshot {
            input_tokens: 50_000,
            cache_creation_input_tokens: 15_000,
            cache_read_input_tokens: 10_000,
            output_tokens: 1_000,
            context_window_tokens: 100_000,
            model: "claude-sonnet-4-6".to_owned(),
            captured_at_ms: 1_200,
        };
        journal.set_context_usage(sid, Some(&usage), 1_200).unwrap();

        assert!(!journal.has_conversation_items_after(sid, 0).unwrap());
        let s1 = journal
            .append_item(sid, &text_item("u1", JournalItemKind::User, "first"), 1_000)
            .unwrap();
        let _s2 = journal
            .append_item(
                sid,
                &text_item("n1", JournalItemKind::Notice, "ignored divider"),
                1_100,
            )
            .unwrap();
        let s3 = journal
            .append_item(
                sid,
                &text_item("a1", JournalItemKind::Assistant, "second"),
                1_200,
            )
            .unwrap();
        assert!(journal.has_conversation_items_after(sid, 0).unwrap());

        let outcome = journal
            .commit_rollover(
                &CommitRolloverParams {
                    session_id: sid,
                    expected_runtime_fence: 1,
                    exclude_from_seq: None,
                    trigger_reason: EpisodeTriggerReason::ContextLimit,
                    summary_text: "Decisions: keep single timeline.".to_owned(),
                    divider_title: "Context auto-rolled over (75% context used)".to_owned(),
                    context_usage_pct: Some(75),
                },
                2_000,
            )
            .unwrap();

        assert_eq!(outcome.session.session_id, sid);
        assert_eq!(outcome.runtime_fence, 2);

        // Stale runtime_fence CAS must reject duplicate rollover without inserting a second row.
        let stale_err = journal
            .commit_rollover(
                &CommitRolloverParams {
                    session_id: sid,
                    expected_runtime_fence: 1,
                    exclude_from_seq: None,
                    trigger_reason: EpisodeTriggerReason::IdleGap,
                    summary_text: "duplicate".to_owned(),
                    divider_title: "duplicate".to_owned(),
                    context_usage_pct: None,
                },
                2_010,
            )
            .expect_err("stale runtime_fence must reject duplicate rollover");
        assert_eq!(stale_err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(journal.latest_episode(sid).unwrap().unwrap().epoch_seq, 1);

        // `set_last_owner_message_at_ms` updates independently of `last_activity_at_ms`.
        assert_eq!(outcome.session.last_owner_message_at_ms, 0);
        journal.set_last_owner_message_at_ms(sid, 1_500).unwrap();
        let after_owner_ts = journal.get_session(sid).unwrap().unwrap();
        assert_eq!(after_owner_ts.last_owner_message_at_ms, 1_500);
        assert_eq!(after_owner_ts.last_activity_at_ms, 2_000);
        assert!(
            outcome
                .context_boundary_id
                .starts_with(ROLLOVER_BOUNDARY_PREFIX)
        );
        assert!(outcome.session.provider_handles.is_empty());
        assert!(outcome.session.context_usage.is_none());
        assert_eq!(outcome.session.lifecycle, BotSessionLifecycle::AtRest);
        assert_eq!(outcome.episode.epoch_seq, 1);
        assert_eq!(
            outcome.episode.trigger_reason,
            EpisodeTriggerReason::ContextLimit
        );
        assert_eq!(outcome.episode.context_usage_pct, Some(75));
        assert_eq!(outcome.episode.item_seq_start, s1);
        assert_eq!(outcome.episode.item_seq_end, s3);

        // Immediately after rollover, new epoch has 0 messages (prevents duplicate idle rollover).
        assert!(
            !journal
                .has_conversation_items_after(sid, outcome.divider_seq)
                .unwrap()
        );

        let latest = journal.latest_episode(sid).unwrap().unwrap();
        assert_eq!(latest.id, outcome.episode.id);
        assert_eq!(latest.summary_text, "Decisions: keep single timeline.");

        let excerpt = journal
            .recent_conversation_excerpt(sid, 0, Some(latest.item_seq_end), 10)
            .unwrap();
        assert_eq!(excerpt.len(), 2);
        assert_eq!(excerpt[0].text, "first");
        assert_eq!(excerpt[1].text, "second");

        // Divider item is exposed with exact tool_name constant for Phase 1 UI.
        let poll = journal.poll_items(sid, 0).unwrap().unwrap();
        let div = poll
            .items
            .iter()
            .find(|i| i.tool_name == DIVIDER_CONTEXT_ROLLOVER)
            .expect("DIVIDER_CONTEXT_ROLLOVER must appear in poll_items");
        assert_eq!(div.text, "Context auto-rolled over (75% context used)");

        // Continuation context excludes `context_rollover` dividers.
        let cont = journal
            .continuation_context(sid, 0, DEFAULT_CONTINUATION_MAX_BYTES, 100)
            .unwrap();
        assert!(
            cont.iter()
                .all(|r| r.kind != JournalItemKind::ContextRollover)
        );

        // Manual clear on empty epoch skips creating an episode; non-empty epoch records manual_clear.
        let _empty_clear = journal.clear_chat(sid, Some("Empty clear"), 2_100).unwrap();
        assert_eq!(journal.latest_episode(sid).unwrap().unwrap().epoch_seq, 1);

        journal
            .append_item(
                sid,
                &text_item("u2", JournalItemKind::User, "epoch 2 msg"),
                2_200,
            )
            .unwrap();
        let _clear2 = journal
            .clear_chat(sid, Some("Manual clear"), 2_300)
            .unwrap();
        let ep2 = journal.latest_episode(sid).unwrap().unwrap();
        assert_eq!(ep2.epoch_seq, 2);
        assert_eq!(ep2.trigger_reason, EpisodeTriggerReason::ManualClear);

        // `exclude_from_seq` excludes a pre-persisted incoming owner message from the closing
        // episode range while preserving it in `bot_chat_items`.
        let e3_u = journal
            .append_item(
                sid,
                &text_item("u3", JournalItemKind::User, "epoch 3 old"),
                2_400,
            )
            .unwrap();
        let incoming_owner_seq = journal
            .append_item(
                sid,
                &text_item("u4", JournalItemKind::User, "epoch 4 trigger"),
                2_500,
            )
            .unwrap();
        let ep3_out = journal
            .commit_rollover(
                &CommitRolloverParams {
                    session_id: sid,
                    expected_runtime_fence: ep2_fence(&journal, sid),
                    exclude_from_seq: Some(incoming_owner_seq),
                    trigger_reason: EpisodeTriggerReason::ContextLimit,
                    summary_text: "epoch 3 summary".to_owned(),
                    divider_title: "Context auto-rolled over (80% context used)".to_owned(),
                    context_usage_pct: Some(80),
                },
                2_600,
            )
            .unwrap();
        assert_eq!(ep3_out.episode.item_seq_start, e3_u);
        assert_eq!(ep3_out.episode.item_seq_end, e3_u);
        assert_eq!(ep3_out.session.last_owner_message_at_ms, 1_500);

        journal.shutdown();
        fs::remove_dir_all(&dir).ok();
    }

    fn ep2_fence(journal: &BotChatJournal, sid: SessionId) -> u64 {
        journal.get_session(sid).unwrap().unwrap().runtime_fence
    }
}
