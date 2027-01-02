// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! Core domain types and validation for Krill Bots.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Maximum UTF-8 byte length for a bot display name.
pub const BOT_NAME_MAX_BYTES: usize = 64;
/// Maximum ASCII byte length for a bot ID.
pub const BOT_ID_MAX_BYTES: usize = 64;
/// Maximum ASCII byte length for a bot filesystem slug.
pub const BOT_SLUG_MAX_BYTES: usize = 64;
/// Default derived slug length limit (matches Orca's folder limit).
pub const BOT_DERIVED_SLUG_MAX_BYTES: usize = 40;
/// Grace window for minor system clock adjustments when verifying that a bot session belongs
/// to a specific bot instance (`session.created_at_ms + grace >= bot.created_at_ms`).
pub const BOT_SESSION_CLOCK_SKEW_GRACE_MS: u64 = 60_000;

/// Returns `true` if a session created at `session_created_at_ms` can plausibly belong to a bot
/// instance created at `bot_created_at_ms`. Rejects stale sessions left behind by a previously
/// deleted bot whose ID was reused before unique bot IDs were enforced.
#[must_use]
pub const fn session_belongs_to_bot(bot_created_at_ms: u64, session_created_at_ms: u64) -> bool {
    if bot_created_at_ms == 0 || session_created_at_ms == 0 {
        return true;
    }
    session_created_at_ms.saturating_add(BOT_SESSION_CLOCK_SKEW_GRACE_MS) >= bot_created_at_ms
}
/// Maximum description UTF-8 byte length.
pub const BOT_DESCRIPTION_MAX_BYTES: usize = 1024;
/// Maximum look-around focus UTF-8 byte length.
pub const BOT_LOOK_AROUND_FOCUS_MAX_BYTES: usize = 500;
/// Default look-around interval (4 hours in seconds).
pub const DEFAULT_LOOK_AROUND_INTERVAL_SECS: u64 = 4 * 60 * 60;
/// Default maximum suggestions produced per look-around run.
pub const DEFAULT_LOOK_AROUND_MAX_SUGGESTIONS: u32 = 5;
/// Default nightly memory tidy interval (24 hours in seconds).
pub const DEFAULT_MEMORY_TIDY_INTERVAL_SECS: u64 = 24 * 60 * 60;
/// Default connector poll interval (60 seconds).
pub const DEFAULT_CONNECTOR_POLL_INTERVAL_SECS: u64 = 60;
/// Maximum bot item title length.
pub const BOT_ITEM_TITLE_MAX_BYTES: usize = 200;
/// Maximum bot item description length.
pub const BOT_ITEM_DESCRIPTION_MAX_BYTES: usize = 20_000;
/// Maximum bot item comment length.
pub const BOT_ITEM_COMMENT_MAX_BYTES: usize = 8_000;
/// Maximum character length for a single-line `Waiting` reason.
pub const BOT_ITEM_WAITING_REASON_MAX_CHARS: usize = 200;
/// Client capability advertising support for [`BotItemStatus::Waiting`] and `waiting_reason`.
pub const BOTS_ITEM_WAITING_CAPABILITY: &str = "bots.item-waiting.v1";
/// Client capability advertising support for structured-first bot sessions (`v0.5.20`).
pub const BOTS_STRUCTURED_CAPABILITY: &str = "bots.structured.v1";
/// Default bot capabilities advertised by Krill Desktop and CLI clients.
pub const DESKTOP_BOT_CAPABILITIES: &[&str] = &[BOTS_ITEM_WAITING_CAPABILITY];

/// Validates and trims a single-line wait reason (non-empty, no line breaks, at most
/// [`BOT_ITEM_WAITING_REASON_MAX_CHARS`] characters).
pub fn validate_waiting_reason(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("waiting reason must not be empty");
    }
    if trimmed.contains(['\n', '\r']) {
        return Err("waiting reason must be a single line");
    }
    if trimmed.chars().count() > BOT_ITEM_WAITING_REASON_MAX_CHARS {
        return Err("waiting reason exceeds 200 characters");
    }
    Ok(trimmed.to_owned())
}

/// Returns `true` when `capabilities` advertises [`BOTS_ITEM_WAITING_CAPABILITY`].
#[must_use]
pub fn client_supports_item_waiting(capabilities: &[String]) -> bool {
    capabilities
        .iter()
        .any(|cap| cap == BOTS_ITEM_WAITING_CAPABILITY)
}

/// Returns `true` when `capabilities` advertises [`BOTS_STRUCTURED_CAPABILITY`].
#[must_use]
pub fn client_supports_structured_bots(capabilities: &[String]) -> bool {
    capabilities
        .iter()
        .any(|cap| cap == BOTS_STRUCTURED_CAPABILITY)
}

/// Downgrades a `Waiting` item to `Working` and strips waiting metadata so older clients
/// that do not advertise [`BOTS_ITEM_WAITING_CAPABILITY`] decode and display it cleanly.
pub fn downgrade_item_for_legacy_client(item: &mut BotItem) {
    if item.status == BotItemStatus::Waiting {
        item.status = BotItemStatus::Working;
    }
    item.waiting_reason = None;
    item.waiting_since_ms = None;
}

/// Downgrades a slice of items for legacy clients without [`BOTS_ITEM_WAITING_CAPABILITY`].
pub fn downgrade_items_for_legacy_client(items: &mut [BotItem]) {
    for item in items {
        downgrade_item_for_legacy_client(item);
    }
}

/// Downgrades item payloads inside a [`super::BotRpcResponse`] for legacy clients.
pub fn downgrade_response_for_legacy_client(resp: &mut super::BotRpcResponse) {
    match resp {
        super::BotRpcResponse::Item(item) => downgrade_item_for_legacy_client(item),
        super::BotRpcResponse::Items(items) => downgrade_items_for_legacy_client(items),
        super::BotRpcResponse::ItemsPage(page) => {
            downgrade_items_for_legacy_client(&mut page.items);
        }
        super::BotRpcResponse::BotItemWorkroom(w) => downgrade_item_for_legacy_client(&mut w.item),
        super::BotRpcResponse::BotItemFollowUp(r) => downgrade_item_for_legacy_client(&mut r.item),
        super::BotRpcResponse::BotItemWorkerStopped(s) => {
            downgrade_item_for_legacy_client(&mut s.item);
        }
        super::BotRpcResponse::BotItemRerouted(r) => downgrade_item_for_legacy_client(&mut r.item),
        _ => {}
    }
}

/// Validation error for bot identifiers, slugs, names, and configs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotValidationError {
    EmptyId,
    IdTooLong(usize),
    InvalidIdChars,
    EmptySlug,
    SlugTooLong(usize),
    InvalidSlugChars,
    ReservedSlug(String),
    EmptyName,
    NameTooLong(usize),
    InvalidNameChars,
    EmptyAgentId,
    InvalidAgentId,
    DescriptionTooLong(usize),
    InvalidField { field: &'static str, reason: String },
}

impl fmt::Display for BotValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyId => f.write_str("bot id must not be empty"),
            Self::IdTooLong(n) => {
                write!(f, "bot id exceeds {BOT_ID_MAX_BYTES} bytes ({n} bytes)")
            }
            Self::InvalidIdChars => {
                f.write_str("bot id must use ASCII letters, digits, '-' or '_'")
            }
            Self::EmptySlug => f.write_str("bot slug must not be empty"),
            Self::SlugTooLong(n) => {
                write!(f, "bot slug exceeds {BOT_SLUG_MAX_BYTES} bytes ({n} bytes)")
            }
            Self::InvalidSlugChars => f.write_str(
                "bot slug must be lowercase ASCII alphanumeric segments separated by single '-'",
            ),
            Self::ReservedSlug(slug) => {
                write!(f, "bot slug '{slug}' is reserved on Windows filesystems")
            }
            Self::EmptyName => f.write_str("bot name must not be empty"),
            Self::NameTooLong(n) => {
                write!(f, "bot name exceeds {BOT_NAME_MAX_BYTES} bytes ({n} bytes)")
            }
            Self::InvalidNameChars => f.write_str("bot name must not contain control characters"),
            Self::EmptyAgentId => f.write_str("bot agent_id must not be empty"),
            Self::InvalidAgentId => {
                f.write_str("bot agent_id must not contain whitespace or control characters")
            }
            Self::DescriptionTooLong(n) => write!(
                f,
                "bot description exceeds {BOT_DESCRIPTION_MAX_BYTES} bytes ({n} bytes)"
            ),
            Self::InvalidField { field, reason } => write!(f, "invalid {field}: {reason}"),
        }
    }
}

impl std::error::Error for BotValidationError {}

/// Returns `true` if `slug` is a reserved Windows device filename.
#[must_use]
pub fn is_windows_reserved_slug(slug: &str) -> bool {
    if matches!(slug, "con" | "prn" | "aux" | "nul") {
        return true;
    }
    for prefix in ["com", "lpt"] {
        if let Some(rest) = slug.strip_prefix(prefix)
            && rest.len() == 1
            && rest.bytes().all(|b| b.is_ascii_digit())
        {
            return true;
        }
    }
    false
}

/// Validates a bot identifier (`1..=64` ASCII alphanumeric, `-`, `_`, starting with alphanumeric).
pub fn validate_bot_id(raw: &str) -> Result<String, BotValidationError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BotValidationError::EmptyId);
    }
    if trimmed.len() > BOT_ID_MAX_BYTES {
        return Err(BotValidationError::IdTooLong(trimmed.len()));
    }
    let valid_start = trimmed
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphanumeric());
    let valid_all = trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    if !valid_start || !valid_all {
        return Err(BotValidationError::InvalidIdChars);
    }
    Ok(trimmed.to_owned())
}

/// Validates a filesystem-safe bot slug: lowercase ASCII `[a-z0-9]` segments separated by single `-`.
/// Rejects path traversal (`..`, `/`, `\`), control bytes, and Windows reserved device names.
pub fn validate_bot_slug(raw: &str) -> Result<String, BotValidationError> {
    if raw.is_empty() {
        return Err(BotValidationError::EmptySlug);
    }
    if raw.len() > BOT_SLUG_MAX_BYTES {
        return Err(BotValidationError::SlugTooLong(raw.len()));
    }
    let mut prev_dash = true;
    for b in raw.bytes() {
        if b.is_ascii_lowercase() || b.is_ascii_digit() {
            prev_dash = false;
        } else if b == b'-' && !prev_dash {
            prev_dash = true;
        } else {
            return Err(BotValidationError::InvalidSlugChars);
        }
    }
    if prev_dash {
        return Err(BotValidationError::InvalidSlugChars);
    }
    if is_windows_reserved_slug(raw) {
        return Err(BotValidationError::ReservedSlug(raw.to_owned()));
    }
    Ok(raw.to_owned())
}

/// Derives a filesystem-safe [`BotSlug`] from an arbitrary human bot name.
#[must_use]
pub fn bot_slug_from_name(name: &str) -> BotSlug {
    let mut out = String::new();
    let mut last_dash = true;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.len() > BOT_DERIVED_SLUG_MAX_BYTES {
        let mut truncated = out
            .get(..BOT_DERIVED_SLUG_MAX_BYTES)
            .unwrap_or_default()
            .to_owned();
        while truncated.ends_with('-') {
            truncated.pop();
        }
        out = truncated;
    }
    if out.is_empty() {
        return BotSlug("bot".to_owned());
    }
    if is_windows_reserved_slug(&out) {
        out.push_str("-bot");
    }
    BotSlug(out)
}

/// Validates a bot display name (`1..=64` bytes, no control characters).
pub fn validate_bot_name(raw: &str) -> Result<String, BotValidationError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BotValidationError::EmptyName);
    }
    if trimmed.len() > BOT_NAME_MAX_BYTES {
        return Err(BotValidationError::NameTooLong(trimmed.len()));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(BotValidationError::InvalidNameChars);
    }
    Ok(trimmed.to_owned())
}

/// Validated unique identifier for a bot.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct BotId(String);

impl BotId {
    pub fn new(raw: impl AsRef<str>) -> Result<Self, BotValidationError> {
        validate_bot_id(raw.as_ref()).map(Self)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for BotId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::new(&raw).map_err(serde::de::Error::custom)
    }
}

impl FromStr for BotId {
    type Err = BotValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl fmt::Display for BotId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for BotId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// Validated filesystem-safe folder slug for a bot home (`<bots_root>/<slug>/`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct BotSlug(String);

impl BotSlug {
    pub fn new(raw: impl AsRef<str>) -> Result<Self, BotValidationError> {
        validate_bot_slug(raw.as_ref()).map(Self)
    }

    #[must_use]
    pub fn from_name(name: &str) -> Self {
        bot_slug_from_name(name)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for BotSlug {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::new(&raw).map_err(serde::de::Error::custom)
    }
}

impl FromStr for BotSlug {
    type Err = BotValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl fmt::Display for BotSlug {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for BotSlug {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// Notification switches for a bot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotNotifications {
    #[serde(default = "default_true")]
    pub needs_permission: bool,
    #[serde(default = "default_true")]
    pub task_complete: bool,
    #[serde(default = "default_true")]
    pub could_not_finish: bool,
}

impl Default for BotNotifications {
    fn default() -> Self {
        Self {
            needs_permission: true,
            task_complete: true,
            could_not_finish: true,
        }
    }
}

/// A recurring cron or native one-shot schedule attached to a bot.
///
/// On binary postcard wire formats, `once`, `run_at_ms`, and `last_fired_ms` are omitted from
/// the frozen 6-field layout and carried as optional trailing wire metadata by
/// [`super::BotRpcRequest::encode_wire_body`] / [`super::BotRpcResponse::encode_wire_body`]
/// to preserve N-1 compatibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotScheduleConfig {
    pub id: String,
    pub name: String,
    pub cron: String,
    pub prompt: String,
    pub enabled: bool,
    pub timezone: Option<String>,
    /// When true, this schedule runs once and auto-disables after successful delivery/spawn.
    pub once: bool,
    /// Optional exact Unix timestamp (ms) when a one-shot schedule should fire.
    pub run_at_ms: Option<u64>,
    /// Unix timestamp (ms) of the last successful run.
    pub last_fired_ms: Option<u64>,
}

impl Serialize for BotScheduleConfig {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct WireV044<'a> {
            id: &'a str,
            name: &'a str,
            cron: &'a str,
            prompt: &'a str,
            enabled: bool,
            timezone: &'a Option<String>,
        }
        #[derive(Serialize)]
        struct Human<'a> {
            id: &'a str,
            name: &'a str,
            cron: &'a str,
            prompt: &'a str,
            #[serde(default)]
            enabled: bool,
            #[serde(default)]
            timezone: &'a Option<String>,
            #[serde(default, skip_serializing_if = "std::ops::Not::not")]
            once: bool,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            run_at_ms: Option<u64>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            last_fired_ms: Option<u64>,
        }
        if serializer.is_human_readable() {
            Human {
                id: &self.id,
                name: &self.name,
                cron: &self.cron,
                prompt: &self.prompt,
                enabled: self.enabled,
                timezone: &self.timezone,
                once: self.once,
                run_at_ms: self.run_at_ms,
                last_fired_ms: self.last_fired_ms,
            }
            .serialize(serializer)
        } else {
            WireV044 {
                id: &self.id,
                name: &self.name,
                cron: &self.cron,
                prompt: &self.prompt,
                enabled: self.enabled,
                timezone: &self.timezone,
            }
            .serialize(serializer)
        }
    }
}

impl<'de> Deserialize<'de> for BotScheduleConfig {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct WireV044 {
            id: String,
            name: String,
            cron: String,
            prompt: String,
            #[serde(default)]
            enabled: bool,
            #[serde(default)]
            timezone: Option<String>,
        }
        #[derive(Deserialize)]
        struct Human {
            id: String,
            name: String,
            cron: String,
            prompt: String,
            #[serde(default)]
            enabled: bool,
            #[serde(default)]
            timezone: Option<String>,
            #[serde(default)]
            once: bool,
            #[serde(default)]
            run_at_ms: Option<u64>,
            #[serde(default)]
            last_fired_ms: Option<u64>,
        }
        if deserializer.is_human_readable() {
            let h = Human::deserialize(deserializer)?;
            Ok(Self {
                id: h.id,
                name: h.name,
                cron: h.cron,
                prompt: h.prompt,
                enabled: h.enabled,
                timezone: h.timezone,
                once: h.once,
                run_at_ms: h.run_at_ms,
                last_fired_ms: h.last_fired_ms,
            })
        } else {
            let w = WireV044::deserialize(deserializer)?;
            Ok(Self {
                id: w.id,
                name: w.name,
                cron: w.cron,
                prompt: w.prompt,
                enabled: w.enabled,
                timezone: w.timezone,
                once: false,
                run_at_ms: None,
                last_fired_ms: None,
            })
        }
    }
}

/// Periodic proactive "Look around" configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotLookAroundConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_look_around_interval")]
    pub interval_secs: u64,
    #[serde(default = "default_look_around_max_suggestions")]
    pub max_suggestions: u32,
    #[serde(default = "default_true")]
    pub weekdays_only: bool,
    #[serde(default)]
    pub focus: String,
}

/// Orca's Look around presets: local hours a look runs at; nothing runs at night.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LookAroundEvery {
    #[default]
    #[serde(rename = "every-4h")]
    Every4h,
    #[serde(rename = "every-2h")]
    Every2h,
    #[serde(rename = "twice-daily")]
    TwiceDaily,
    #[serde(rename = "mornings")]
    Mornings,
}

impl LookAroundEvery {
    /// Settings' order.
    pub const ALL: [Self; 4] = [
        Self::Every4h,
        Self::Every2h,
        Self::TwiceDaily,
        Self::Mornings,
    ];

    /// Local hours each preset looks at.
    #[must_use]
    pub const fn hours(self) -> &'static [u32] {
        match self {
            Self::Every4h => &[8, 12, 16, 20],
            Self::Every2h => &[8, 10, 12, 14, 16, 18, 20],
            Self::TwiceDaily => &[8, 13],
            Self::Mornings => &[8],
        }
    }
}

/// Orca's Memory upkeep presets: each night or once a week, after 3 AM local time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TidyEvery {
    #[default]
    Night,
    Week,
}

/// Orca's "Mark items stale after": days an untouched item waits before Home moves it to Stale.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum BotItemsStale {
    #[serde(rename = "3")]
    Days3,
    #[default]
    #[serde(rename = "5")]
    Days5,
    #[serde(rename = "7")]
    Days7,
    #[serde(rename = "14")]
    Days14,
    #[serde(rename = "never")]
    Never,
}

impl BotItemsStale {
    /// Settings' order.
    pub const ALL: [Self; 5] = [
        Self::Days3,
        Self::Days5,
        Self::Days7,
        Self::Days14,
        Self::Never,
    ];

    /// The days, or `None` for Never.
    #[must_use]
    pub const fn days(self) -> Option<u64> {
        match self {
            Self::Days3 => Some(3),
            Self::Days5 => Some(5),
            Self::Days7 => Some(7),
            Self::Days14 => Some(14),
            Self::Never => None,
        }
    }
}

/// Settings Orca keeps on the bot that Krill's postcard `BotConfig` can't grow without breaking
/// N-1 peers: they travel on their own RPC (`GetBotSettingsExtras`) and live in their own file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotSettingsExtras {
    #[serde(default)]
    pub items_stale: BotItemsStale,
    #[serde(default)]
    pub look_around_every: LookAroundEvery,
    #[serde(default)]
    pub tidy_every: TidyEvery,
}

impl Default for BotLookAroundConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_secs: DEFAULT_LOOK_AROUND_INTERVAL_SECS,
            max_suggestions: DEFAULT_LOOK_AROUND_MAX_SUGGESTIONS,
            weekdays_only: true,
            focus: String::new(),
        }
    }
}

/// Periodic memory consolidation ("Tidy up") configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotMemoryTidyConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_memory_tidy_interval")]
    pub interval_secs: u64,
}

impl Default for BotMemoryTidyConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_secs: DEFAULT_MEMORY_TIDY_INTERVAL_SECS,
        }
    }
}

/// Authentication method for a curated or user-configured MCP tool server.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotMcpAuthKind {
    /// Server responds with OAuth browser sign-in challenge (401 + `WWW-Authenticate`).
    BrowserOAuth,
    /// Static API key / bearer token passed via an HTTP header stored in keychain.
    BearerHeader,
    /// Public / unauthenticated server.
    #[default]
    None,
}

/// An MCP server configured on a bot. Secret header values live only in OS keychain (`secret_ref`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotMcpToolConfig {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub endpoint_url: Option<String>,
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default)]
    pub auth_kind: BotMcpAuthKind,
    #[serde(default)]
    pub header_names: Vec<String>,
    #[serde(default)]
    pub secret_ref: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// Who a connector or conversation is acting on behalf of.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActsFor {
    #[default]
    Owner,
    Anyone,
    Member(String),
}

/// External connector / integration sources supported by Krill Bots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalSource {
    Telegram,
    Slack,
    Discord,
    Google,
    GitHub,
    Linear,
    Composio,
}

impl ExternalSource {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Telegram => "telegram",
            Self::Slack => "slack",
            Self::Discord => "discord",
            Self::Google => "google",
            Self::GitHub => "github",
            Self::Linear => "linear",
            Self::Composio => "composio",
        }
    }
}

impl fmt::Display for ExternalSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A person allowed to interact with a bot on an external platform.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotMember {
    pub id: String,
    pub name: String,
    pub source: ExternalSource,
    #[serde(default)]
    pub workspace_id: Option<String>,
}

/// Telegram Bot API long-polling connector configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelegramConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub secret_ref: Option<String>,
    #[serde(default)]
    pub allowed_chat_ids: Vec<i64>,
    #[serde(default)]
    pub allowed_user_ids: Vec<i64>,
    #[serde(default)]
    pub acts_for: ActsFor,
}

/// Local Slack Socket Mode connector configuration (zero cloud server required).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlackConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub app_token_secret_ref: Option<String>,
    #[serde(default)]
    pub bot_token_secret_ref: Option<String>,
    #[serde(default)]
    pub allowed_channel_ids: Vec<String>,
    #[serde(default)]
    pub allowed_user_ids: Vec<String>,
    #[serde(default = "default_true")]
    pub mirror_desktop: bool,
    #[serde(default)]
    pub acts_for: ActsFor,
}

/// Discord Gateway WebSocket connector configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscordConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub bot_token_secret_ref: Option<String>,
    #[serde(default)]
    pub allowed_guild_ids: Vec<String>,
    #[serde(default)]
    pub allowed_channel_ids: Vec<String>,
    #[serde(default)]
    pub allowed_user_ids: Vec<String>,
    #[serde(default)]
    pub acts_for: ActsFor,
}

/// Per-service switches for Google Workspace integration.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each Google Workspace service toggles independently"
)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoogleServicesConfig {
    #[serde(default)]
    pub gmail: bool,
    #[serde(default)]
    pub calendar: bool,
    #[serde(default)]
    pub drive: bool,
    #[serde(default)]
    pub docs: bool,
    #[serde(default)]
    pub sheets: bool,
    #[serde(default)]
    pub contacts: bool,
}

/// Local loopback OAuth Google Workspace connector configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoogleConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub oauth_client_secret_ref: Option<String>,
    #[serde(default)]
    pub token_secret_ref: Option<String>,
    #[serde(default = "default_poll_interval")]
    pub poll_interval_secs: u64,
    #[serde(default)]
    pub services: GoogleServicesConfig,
}

impl Default for GoogleConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            oauth_client_secret_ref: None,
            token_secret_ref: None,
            poll_interval_secs: DEFAULT_CONNECTOR_POLL_INTERVAL_SECS,
            services: GoogleServicesConfig::default(),
        }
    }
}

/// GitHub issue/PR/CI tracker polling connector configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubTrackerConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub token_secret_ref: Option<String>,
    #[serde(default = "default_true")]
    pub use_gh_cli: bool,
    #[serde(default)]
    pub repos: Vec<String>,
    #[serde(default = "default_poll_interval")]
    pub poll_interval_secs: u64,
}

impl Default for GitHubTrackerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            token_secret_ref: None,
            use_gh_cli: true,
            repos: Vec::new(),
            poll_interval_secs: DEFAULT_CONNECTOR_POLL_INTERVAL_SECS,
        }
    }
}

/// Linear GraphQL issue tracker polling connector configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinearTrackerConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub api_key_secret_ref: Option<String>,
    #[serde(default)]
    pub team_keys: Vec<String>,
    #[serde(default = "default_poll_interval")]
    pub poll_interval_secs: u64,
}

impl Default for LinearTrackerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            api_key_secret_ref: None,
            team_keys: Vec::new(),
            poll_interval_secs: DEFAULT_CONNECTOR_POLL_INTERVAL_SECS,
        }
    }
}

/// Composio third-party app bridge configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposioConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub api_key_secret_ref: Option<String>,
    #[serde(default)]
    pub enabled_apps: Vec<String>,
}

/// All connector configurations owned by a bot (non-secret references only).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotConnectorConfig {
    #[serde(default)]
    pub telegram: TelegramConfig,
    #[serde(default)]
    pub slack: SlackConfig,
    #[serde(default)]
    pub discord: DiscordConfig,
    #[serde(default)]
    pub google: GoogleConfig,
    #[serde(default)]
    pub github: GitHubTrackerConfig,
    #[serde(default)]
    pub linear: LinearTrackerConfig,
    #[serde(default)]
    pub composio: ComposioConfig,
}

impl BotConnectorConfig {
    /// Returns the list of external sources currently enabled on this bot.
    #[must_use]
    pub fn enabled_sources(&self) -> Vec<ExternalSource> {
        let mut out = Vec::new();
        if self.telegram.enabled {
            out.push(ExternalSource::Telegram);
        }
        if self.slack.enabled {
            out.push(ExternalSource::Slack);
        }
        if self.discord.enabled {
            out.push(ExternalSource::Discord);
        }
        if self.google.enabled {
            out.push(ExternalSource::Google);
        }
        if self.github.enabled {
            out.push(ExternalSource::GitHub);
        }
        if self.linear.enabled {
            out.push(ExternalSource::Linear);
        }
        if self.composio.enabled {
            out.push(ExternalSource::Composio);
        }
        out
    }
}

/// Persistent bot configuration stored in `<bots_root>/<slug>/bot.json` and daemon registry.
///
/// Binary postcard frames keep the frozen v0.4.4 26-field layout (and `BotRpcResponse` keeps the
/// optional v0.5.10 3-tuple slot immediately before v0.5.14 schedule metadata) for N-1 compat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotConfig {
    pub id: BotId,
    pub slug: BotSlug,
    pub name: String,
    pub description: String,
    pub emoji: Option<String>,
    pub avatar: Option<String>,
    pub avatar_color: Option<String>,
    pub agent_id: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: crate::agent::Permission,
    /// Home folder name under `<bots_root>` (typically matches `slug`) or custom workspace path.
    pub folder: String,
    pub workspace: Option<String>,
    pub template_id: Option<String>,
    pub paused: bool,
    pub first_run_completed: bool,
    pub notifications: BotNotifications,
    pub schedules: Vec<BotScheduleConfig>,
    pub look_around: BotLookAroundConfig,
    pub memory_tidy: BotMemoryTidyConfig,
    pub mcp_tools: Vec<BotMcpToolConfig>,
    pub connectors: BotConnectorConfig,
    pub skills: Vec<String>,
    pub members: Vec<BotMember>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    /// When `true`, this bot's owner-private sessions may read other bots' recent chats/transcripts
    /// and delegate tasks to other bots. Kept out of the frozen v0.4.4 postcard layout and carried
    /// as an optional trailing wire byte on `BotRpcResponse` for N-1 compatibility.
    pub can_orchestrate_bots: bool,
}

impl Serialize for BotConfig {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct WireV044<'a> {
            id: &'a BotId,
            slug: &'a BotSlug,
            name: &'a str,
            description: &'a str,
            emoji: &'a Option<String>,
            avatar: &'a Option<String>,
            avatar_color: &'a Option<String>,
            agent_id: &'a str,
            model: &'a Option<String>,
            effort: &'a Option<String>,
            permission_mode: crate::agent::Permission,
            folder: &'a str,
            workspace: &'a Option<String>,
            template_id: &'a Option<String>,
            paused: bool,
            first_run_completed: bool,
            notifications: &'a BotNotifications,
            schedules: &'a [BotScheduleConfig],
            look_around: &'a BotLookAroundConfig,
            memory_tidy: &'a BotMemoryTidyConfig,
            mcp_tools: &'a [BotMcpToolConfig],
            connectors: &'a BotConnectorConfig,
            skills: &'a [String],
            members: &'a [BotMember],
            created_at_ms: u64,
            updated_at_ms: u64,
        }
        #[derive(Serialize)]
        struct Human<'a> {
            id: &'a BotId,
            slug: &'a BotSlug,
            name: &'a str,
            description: &'a str,
            emoji: &'a Option<String>,
            avatar: &'a Option<String>,
            avatar_color: &'a Option<String>,
            agent_id: &'a str,
            model: &'a Option<String>,
            effort: &'a Option<String>,
            permission_mode: crate::agent::Permission,
            folder: &'a str,
            workspace: &'a Option<String>,
            template_id: &'a Option<String>,
            paused: bool,
            first_run_completed: bool,
            notifications: &'a BotNotifications,
            schedules: &'a [BotScheduleConfig],
            look_around: &'a BotLookAroundConfig,
            memory_tidy: &'a BotMemoryTidyConfig,
            mcp_tools: &'a [BotMcpToolConfig],
            connectors: &'a BotConnectorConfig,
            skills: &'a [String],
            members: &'a [BotMember],
            created_at_ms: u64,
            updated_at_ms: u64,
            #[serde(default, skip_serializing_if = "std::ops::Not::not")]
            can_orchestrate_bots: bool,
        }
        if serializer.is_human_readable() {
            Human {
                id: &self.id,
                slug: &self.slug,
                name: &self.name,
                description: &self.description,
                emoji: &self.emoji,
                avatar: &self.avatar,
                avatar_color: &self.avatar_color,
                agent_id: &self.agent_id,
                model: &self.model,
                effort: &self.effort,
                permission_mode: self.permission_mode,
                folder: &self.folder,
                workspace: &self.workspace,
                template_id: &self.template_id,
                paused: self.paused,
                first_run_completed: self.first_run_completed,
                notifications: &self.notifications,
                schedules: &self.schedules,
                look_around: &self.look_around,
                memory_tidy: &self.memory_tidy,
                mcp_tools: &self.mcp_tools,
                connectors: &self.connectors,
                skills: &self.skills,
                members: &self.members,
                created_at_ms: self.created_at_ms,
                updated_at_ms: self.updated_at_ms,
                can_orchestrate_bots: self.can_orchestrate_bots,
            }
            .serialize(serializer)
        } else {
            WireV044 {
                id: &self.id,
                slug: &self.slug,
                name: &self.name,
                description: &self.description,
                emoji: &self.emoji,
                avatar: &self.avatar,
                avatar_color: &self.avatar_color,
                agent_id: &self.agent_id,
                model: &self.model,
                effort: &self.effort,
                permission_mode: self.permission_mode,
                folder: &self.folder,
                workspace: &self.workspace,
                template_id: &self.template_id,
                paused: self.paused,
                first_run_completed: self.first_run_completed,
                notifications: &self.notifications,
                schedules: &self.schedules,
                look_around: &self.look_around,
                memory_tidy: &self.memory_tidy,
                mcp_tools: &self.mcp_tools,
                connectors: &self.connectors,
                skills: &self.skills,
                members: &self.members,
                created_at_ms: self.created_at_ms,
                updated_at_ms: self.updated_at_ms,
            }
            .serialize(serializer)
        }
    }
}

impl<'de> Deserialize<'de> for BotConfig {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct WireV044 {
            id: BotId,
            slug: BotSlug,
            name: String,
            #[serde(default)]
            description: String,
            #[serde(default)]
            emoji: Option<String>,
            #[serde(default)]
            avatar: Option<String>,
            #[serde(default)]
            avatar_color: Option<String>,
            agent_id: String,
            #[serde(default)]
            model: Option<String>,
            #[serde(default)]
            effort: Option<String>,
            #[serde(default)]
            permission_mode: crate::agent::Permission,
            folder: String,
            #[serde(default)]
            workspace: Option<String>,
            #[serde(default)]
            template_id: Option<String>,
            #[serde(default)]
            paused: bool,
            #[serde(default)]
            first_run_completed: bool,
            #[serde(default)]
            notifications: BotNotifications,
            #[serde(default)]
            schedules: Vec<BotScheduleConfig>,
            #[serde(default)]
            look_around: BotLookAroundConfig,
            #[serde(default)]
            memory_tidy: BotMemoryTidyConfig,
            #[serde(default)]
            mcp_tools: Vec<BotMcpToolConfig>,
            #[serde(default)]
            connectors: BotConnectorConfig,
            #[serde(default)]
            skills: Vec<String>,
            #[serde(default)]
            members: Vec<BotMember>,
            #[serde(default)]
            created_at_ms: u64,
            #[serde(default)]
            updated_at_ms: u64,
        }
        #[derive(Deserialize)]
        struct Human {
            id: BotId,
            slug: BotSlug,
            name: String,
            #[serde(default)]
            description: String,
            #[serde(default)]
            emoji: Option<String>,
            #[serde(default)]
            avatar: Option<String>,
            #[serde(default)]
            avatar_color: Option<String>,
            agent_id: String,
            #[serde(default)]
            model: Option<String>,
            #[serde(default)]
            effort: Option<String>,
            #[serde(default)]
            permission_mode: crate::agent::Permission,
            folder: String,
            #[serde(default)]
            workspace: Option<String>,
            #[serde(default)]
            template_id: Option<String>,
            #[serde(default)]
            paused: bool,
            #[serde(default)]
            first_run_completed: bool,
            #[serde(default)]
            notifications: BotNotifications,
            #[serde(default)]
            schedules: Vec<BotScheduleConfig>,
            #[serde(default)]
            look_around: BotLookAroundConfig,
            #[serde(default)]
            memory_tidy: BotMemoryTidyConfig,
            #[serde(default)]
            mcp_tools: Vec<BotMcpToolConfig>,
            #[serde(default)]
            connectors: BotConnectorConfig,
            #[serde(default)]
            skills: Vec<String>,
            #[serde(default)]
            members: Vec<BotMember>,
            #[serde(default)]
            created_at_ms: u64,
            #[serde(default)]
            updated_at_ms: u64,
            #[serde(default)]
            can_orchestrate_bots: bool,
        }
        if deserializer.is_human_readable() {
            let h = Human::deserialize(deserializer)?;
            Ok(Self {
                id: h.id,
                slug: h.slug,
                name: h.name,
                description: h.description,
                emoji: h.emoji,
                avatar: h.avatar,
                avatar_color: h.avatar_color,
                agent_id: h.agent_id,
                model: h.model,
                effort: h.effort,
                permission_mode: h.permission_mode,
                folder: h.folder,
                workspace: h.workspace,
                template_id: h.template_id,
                paused: h.paused,
                first_run_completed: h.first_run_completed,
                notifications: h.notifications,
                schedules: h.schedules,
                look_around: h.look_around,
                memory_tidy: h.memory_tidy,
                mcp_tools: h.mcp_tools,
                connectors: h.connectors,
                skills: h.skills,
                members: h.members,
                created_at_ms: h.created_at_ms,
                updated_at_ms: h.updated_at_ms,
                can_orchestrate_bots: h.can_orchestrate_bots,
            })
        } else {
            let w = WireV044::deserialize(deserializer)?;
            Ok(Self {
                id: w.id,
                slug: w.slug,
                name: w.name,
                description: w.description,
                emoji: w.emoji,
                avatar: w.avatar,
                avatar_color: w.avatar_color,
                agent_id: w.agent_id,
                model: w.model,
                effort: w.effort,
                permission_mode: w.permission_mode,
                folder: w.folder,
                workspace: w.workspace,
                template_id: w.template_id,
                paused: w.paused,
                first_run_completed: w.first_run_completed,
                notifications: w.notifications,
                schedules: w.schedules,
                look_around: w.look_around,
                memory_tidy: w.memory_tidy,
                mcp_tools: w.mcp_tools,
                connectors: w.connectors,
                skills: w.skills,
                members: w.members,
                created_at_ms: w.created_at_ms,
                updated_at_ms: w.updated_at_ms,
                can_orchestrate_bots: false,
            })
        }
    }
}

impl BotConfig {
    /// Creates a validated default configuration for a new bot.
    pub fn new(
        id: BotId,
        name: impl AsRef<str>,
        agent_id: impl AsRef<str>,
        now_ms: u64,
    ) -> Result<Self, BotValidationError> {
        let name = validate_bot_name(name.as_ref())?;
        let slug = BotSlug::from_name(&name);
        let folder = slug.as_str().to_owned();
        let cfg = Self {
            id,
            slug,
            name,
            description: String::new(),
            emoji: None,
            avatar: None,
            avatar_color: None,
            agent_id: agent_id.as_ref().trim().to_owned(),
            model: None,
            effort: None,
            permission_mode: crate::agent::Permission::default(),
            folder,
            workspace: None,
            template_id: None,
            paused: false,
            first_run_completed: false,
            notifications: BotNotifications::default(),
            schedules: Vec::new(),
            look_around: BotLookAroundConfig::default(),
            memory_tidy: BotMemoryTidyConfig::default(),
            mcp_tools: Vec::new(),
            connectors: BotConnectorConfig::default(),
            skills: Vec::new(),
            members: Vec::new(),
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            can_orchestrate_bots: false,
        };
        cfg.validate()?;
        Ok(cfg)
    }

    /// Validates all invariant fields of this bot configuration.
    pub fn validate(&self) -> Result<(), BotValidationError> {
        validate_bot_id(self.id.as_str())?;
        validate_bot_slug(self.slug.as_str())?;
        validate_bot_name(&self.name)?;
        if self.description.len() > BOT_DESCRIPTION_MAX_BYTES {
            return Err(BotValidationError::DescriptionTooLong(
                self.description.len(),
            ));
        }
        if self.agent_id.trim().is_empty() {
            return Err(BotValidationError::EmptyAgentId);
        }
        if self
            .agent_id
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(BotValidationError::InvalidAgentId);
        }
        if self.look_around.focus.len() > BOT_LOOK_AROUND_FOCUS_MAX_BYTES {
            return Err(BotValidationError::InvalidField {
                field: "look_around.focus",
                reason: format!("exceeds {BOT_LOOK_AROUND_FOCUS_MAX_BYTES} bytes"),
            });
        }
        for sched in &self.schedules {
            if sched.run_at_ms == Some(0) {
                return Err(BotValidationError::InvalidField {
                    field: "schedules.run_at_ms",
                    reason: format!("{}: must be greater than 0", sched.id),
                });
            }
            if sched.once && sched.run_at_ms.is_some() && sched.cron.trim().is_empty() {
                continue;
            }
            crate::schedule::Cron::parse(&sched.cron).map_err(|err| {
                BotValidationError::InvalidField {
                    field: "schedules.cron",
                    reason: format!("{}: {err}", sched.id),
                }
            })?;
        }
        Ok(())
    }
}

/// Maps an external platform thread/channel to a local Krill bot session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalConversationLink {
    pub id: String,
    pub bot_id: BotId,
    pub source: ExternalSource,
    #[serde(default)]
    pub workspace_id: Option<String>,
    pub channel_id: String,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub session_id: Option<crate::SessionId>,
    #[serde(default)]
    pub acts_for: ActsFor,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

/// Decision state for an external sender requesting access to a bot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotAccessRequestStatus {
    #[default]
    Pending,
    Approved,
    Declined,
}

/// Pending or decided access request from an external sender.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotAccessRequest {
    pub token: String,
    pub bot_id: BotId,
    pub source: ExternalSource,
    pub sender_id: String,
    pub sender_name: String,
    pub channel_id: String,
    pub status: BotAccessRequestStatus,
    pub created_at: u64,
    #[serde(default)]
    pub decided_at: Option<u64>,
}

/// Typed failure taxonomy adapted from Orca's connector-contract.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotErrorCategory {
    SignedOut,
    UsageLimit,
    NotSetUp,
    FolderMissing,
    #[default]
    AgentError,
}

impl BotErrorCategory {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SignedOut => "signed_out",
            Self::UsageLimit => "usage_limit",
            Self::NotSetUp => "not_set_up",
            Self::FolderMissing => "folder_missing",
            Self::AgentError => "agent_error",
        }
    }

    #[must_use]
    pub fn from_wire_str(raw: &str) -> Self {
        match raw.trim() {
            "signed_out" => Self::SignedOut,
            "usage_limit" => Self::UsageLimit,
            "not_set_up" => Self::NotSetUp,
            "folder_missing" => Self::FolderMissing,
            _ => Self::AgentError,
        }
    }
}

/// Structured failure detail attached to bot notifications or connector statuses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotErrorDetail {
    pub category: BotErrorCategory,
    #[serde(default)]
    pub agent_name: Option<String>,
    pub message: String,
    #[serde(default)]
    pub resets_at_ms: Option<u64>,
}

/// Lifecycle state of a tracked bot deliverable or decision item.
///
/// `Waiting` is appended at the end of the enum so postcard discriminants for
/// `Planned..=Canceled` (`0..=4`) stay frozen for N-1 wire compatibility. Logical ordering
/// ([`Self::ALL`], [`Self::order_rank`], `Ord`) places `Waiting` between `Working` and `NeedsYou`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotItemStatus {
    #[default]
    Planned,
    Working,
    NeedsYou,
    Done,
    Canceled,
    Waiting,
}

impl BotItemStatus {
    /// Canonical logical display order with `Waiting` between `Working` and `NeedsYou`.
    pub const ALL: [Self; 6] = [
        Self::Planned,
        Self::Working,
        Self::Waiting,
        Self::NeedsYou,
        Self::Done,
        Self::Canceled,
    ];

    /// Logical ordering rank (`Planned=0 < Working=1 < Waiting=2 < NeedsYou=3 < Done=4 < Canceled=5`).
    #[must_use]
    pub const fn order_rank(self) -> u8 {
        match self {
            Self::Planned => 0,
            Self::Working => 1,
            Self::Waiting => 2,
            Self::NeedsYou => 3,
            Self::Done => 4,
            Self::Canceled => 5,
        }
    }

    #[must_use]
    pub const fn is_open(self) -> bool {
        matches!(
            self,
            Self::Planned | Self::Working | Self::Waiting | Self::NeedsYou
        )
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Planned => "planned",
            Self::Working => "working",
            Self::Waiting => "waiting",
            Self::NeedsYou => "needs_you",
            Self::Done => "done",
            Self::Canceled => "canceled",
        }
    }
}

impl PartialOrd for BotItemStatus {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for BotItemStatus {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.order_rank().cmp(&other.order_rank())
    }
}

/// A typed reference attached to a [`BotItem`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotItemLink {
    Dispatch(String),
    Pr(String),
    Url(String),
    File(String),
}

/// Event kinds recorded in a [`BotItem`] audit trail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotItemEventKind {
    Made,
    Edited,
    Status,
    Commented,
    Linked,
    Snoozed,
    Unsnoozed,
}

/// Actor that created a [`BotItemEvent`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotItemActor {
    Owner {
        #[serde(default)]
        device: Option<String>,
    },
    Bot {
        bot_id: BotId,
        #[serde(default)]
        session_id: Option<crate::SessionId>,
    },
    System {
        reason: String,
    },
}

/// Structured quick-reply decision embedded in a `NeedsYou` item ask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotItemDecision {
    pub question: String,
    pub options: Vec<String>,
    pub recommended: Option<usize>,
    /// Multi-select flag serialized on human-readable (JSON/SQLite/PWA) formats while preserving
    /// v0.3.17 binary postcard wire compatibility.
    pub multi: bool,
}

impl Serialize for BotItemDecision {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct WireV0317<'a> {
            question: &'a str,
            options: &'a [String],
            recommended: Option<usize>,
        }
        #[derive(Serialize)]
        struct Human<'a> {
            question: &'a str,
            options: &'a [String],
            recommended: Option<usize>,
            #[serde(skip_serializing_if = "std::ops::Not::not")]
            multi: bool,
        }
        if serializer.is_human_readable() {
            Human {
                question: &self.question,
                options: &self.options,
                recommended: self.recommended,
                multi: self.multi,
            }
            .serialize(serializer)
        } else {
            WireV0317 {
                question: &self.question,
                options: &self.options,
                recommended: self.recommended,
            }
            .serialize(serializer)
        }
    }
}

impl<'de> Deserialize<'de> for BotItemDecision {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct WireV0317 {
            question: String,
            #[serde(default)]
            options: Vec<String>,
            #[serde(default)]
            recommended: Option<usize>,
        }
        #[derive(Deserialize)]
        struct Human {
            question: String,
            #[serde(default)]
            options: Vec<String>,
            #[serde(default)]
            recommended: Option<usize>,
            #[serde(default)]
            multi: bool,
        }
        if deserializer.is_human_readable() {
            let h = Human::deserialize(deserializer)?;
            Ok(Self {
                question: h.question,
                options: h.options,
                recommended: h.recommended,
                multi: h.multi,
            })
        } else {
            let w = WireV0317::deserialize(deserializer)?;
            Ok(Self {
                question: w.question,
                options: w.options,
                recommended: w.recommended,
                multi: false,
            })
        }
    }
}

/// A single immutable event in a [`BotItem`]'s timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotItemEvent {
    pub id: u64,
    pub item_uid: String,
    pub kind: BotItemEventKind,
    pub actor: BotItemActor,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub decisions: Vec<BotItemDecision>,
    pub created_at_ms: u64,
}

/// A deliverable or decision tracked by a bot for its owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotItem {
    pub uid: String,
    pub number: u64,
    pub owner_bot_id: BotId,
    pub title: String,
    pub description: Option<String>,
    pub done_means: Option<String>,
    pub status: BotItemStatus,
    pub close_note: Option<String>,
    pub links: Vec<BotItemLink>,
    pub events: Vec<BotItemEvent>,
    pub snoozed_until_ms: Option<u64>,
    pub version: u64,
    pub last_activity_at_ms: u64,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    pub closed_at_ms: Option<u64>,
    /// Single-line description of the external wait while `status == BotItemStatus::Waiting`.
    /// Serialized on JSON/human-readable formats and via [`super::BotRpcResponse`] trailing wire
    /// extensions so the frozen v0.3.17 16-field postcard layout stays bit-for-bit identical.
    pub waiting_reason: Option<String>,
    /// Unix timestamp (ms) when the item entered its current wait, for the "Waiting on" card.
    pub waiting_since_ms: Option<u64>,
}

impl Serialize for BotItem {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct WireV0317<'a> {
            uid: &'a str,
            number: u64,
            owner_bot_id: &'a BotId,
            title: &'a str,
            description: &'a Option<String>,
            done_means: &'a Option<String>,
            status: BotItemStatus,
            close_note: &'a Option<String>,
            links: &'a [BotItemLink],
            events: &'a [BotItemEvent],
            snoozed_until_ms: Option<u64>,
            version: u64,
            last_activity_at_ms: u64,
            created_at_ms: u64,
            updated_at_ms: u64,
            closed_at_ms: Option<u64>,
        }
        #[derive(Serialize)]
        struct Human<'a> {
            uid: &'a str,
            number: u64,
            owner_bot_id: &'a BotId,
            title: &'a str,
            description: &'a Option<String>,
            done_means: &'a Option<String>,
            status: BotItemStatus,
            close_note: &'a Option<String>,
            links: &'a [BotItemLink],
            events: &'a [BotItemEvent],
            snoozed_until_ms: Option<u64>,
            version: u64,
            last_activity_at_ms: u64,
            created_at_ms: u64,
            updated_at_ms: u64,
            closed_at_ms: Option<u64>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            waiting_reason: &'a Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            waiting_since_ms: Option<u64>,
        }
        if serializer.is_human_readable() {
            Human {
                uid: &self.uid,
                number: self.number,
                owner_bot_id: &self.owner_bot_id,
                title: &self.title,
                description: &self.description,
                done_means: &self.done_means,
                status: self.status,
                close_note: &self.close_note,
                links: &self.links,
                events: &self.events,
                snoozed_until_ms: self.snoozed_until_ms,
                version: self.version,
                last_activity_at_ms: self.last_activity_at_ms,
                created_at_ms: self.created_at_ms,
                updated_at_ms: self.updated_at_ms,
                closed_at_ms: self.closed_at_ms,
                waiting_reason: &self.waiting_reason,
                waiting_since_ms: self.waiting_since_ms,
            }
            .serialize(serializer)
        } else {
            WireV0317 {
                uid: &self.uid,
                number: self.number,
                owner_bot_id: &self.owner_bot_id,
                title: &self.title,
                description: &self.description,
                done_means: &self.done_means,
                status: self.status,
                close_note: &self.close_note,
                links: &self.links,
                events: &self.events,
                snoozed_until_ms: self.snoozed_until_ms,
                version: self.version,
                last_activity_at_ms: self.last_activity_at_ms,
                created_at_ms: self.created_at_ms,
                updated_at_ms: self.updated_at_ms,
                closed_at_ms: self.closed_at_ms,
            }
            .serialize(serializer)
        }
    }
}

impl<'de> Deserialize<'de> for BotItem {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct WireV0317 {
            uid: String,
            number: u64,
            owner_bot_id: BotId,
            title: String,
            #[serde(default)]
            description: Option<String>,
            #[serde(default)]
            done_means: Option<String>,
            status: BotItemStatus,
            #[serde(default)]
            close_note: Option<String>,
            #[serde(default)]
            links: Vec<BotItemLink>,
            #[serde(default)]
            events: Vec<BotItemEvent>,
            #[serde(default)]
            snoozed_until_ms: Option<u64>,
            version: u64,
            last_activity_at_ms: u64,
            created_at_ms: u64,
            updated_at_ms: u64,
            #[serde(default)]
            closed_at_ms: Option<u64>,
        }
        #[derive(Deserialize)]
        struct Human {
            uid: String,
            number: u64,
            owner_bot_id: BotId,
            title: String,
            #[serde(default)]
            description: Option<String>,
            #[serde(default)]
            done_means: Option<String>,
            status: BotItemStatus,
            #[serde(default)]
            close_note: Option<String>,
            #[serde(default)]
            links: Vec<BotItemLink>,
            #[serde(default)]
            events: Vec<BotItemEvent>,
            #[serde(default)]
            snoozed_until_ms: Option<u64>,
            version: u64,
            last_activity_at_ms: u64,
            created_at_ms: u64,
            updated_at_ms: u64,
            #[serde(default)]
            closed_at_ms: Option<u64>,
            #[serde(default)]
            waiting_reason: Option<String>,
            #[serde(default)]
            waiting_since_ms: Option<u64>,
        }
        if deserializer.is_human_readable() {
            let h = Human::deserialize(deserializer)?;
            Ok(Self {
                uid: h.uid,
                number: h.number,
                owner_bot_id: h.owner_bot_id,
                title: h.title,
                description: h.description,
                done_means: h.done_means,
                status: h.status,
                close_note: h.close_note,
                links: h.links,
                events: h.events,
                snoozed_until_ms: h.snoozed_until_ms,
                version: h.version,
                last_activity_at_ms: h.last_activity_at_ms,
                created_at_ms: h.created_at_ms,
                updated_at_ms: h.updated_at_ms,
                closed_at_ms: h.closed_at_ms,
                waiting_reason: h.waiting_reason,
                waiting_since_ms: h.waiting_since_ms,
            })
        } else {
            let w = WireV0317::deserialize(deserializer)?;
            Ok(Self {
                uid: w.uid,
                number: w.number,
                owner_bot_id: w.owner_bot_id,
                title: w.title,
                description: w.description,
                done_means: w.done_means,
                status: w.status,
                close_note: w.close_note,
                links: w.links,
                events: w.events,
                snoozed_until_ms: w.snoozed_until_ms,
                version: w.version,
                last_activity_at_ms: w.last_activity_at_ms,
                created_at_ms: w.created_at_ms,
                updated_at_ms: w.updated_at_ms,
                closed_at_ms: w.closed_at_ms,
                waiting_reason: None,
                waiting_since_ms: None,
            })
        }
    }
}

/// Maximum number of persistent sidebar folders organizing bots and groups.
pub const MAX_BOT_FOLDERS: usize = 64;

/// A persistent sidebar folder organizing bots and group chats.
/// Each bot or group belongs to at most one folder at a time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotFolder {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub collapsed: bool,
    #[serde(default)]
    pub bot_ids: Vec<BotId>,
    #[serde(default)]
    pub group_ids: Vec<String>,
    #[serde(default)]
    pub created_at_ms: u64,
    #[serde(default)]
    pub updated_at_ms: u64,
}

/// A named multi-bot group chat room.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotGroupChat {
    pub id: String,
    pub name: String,
    pub bot_ids: Vec<BotId>,
    #[serde(default)]
    pub description: String,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

/// A proactive next-step suggestion generated by a bot's Look Around run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotSuggestion {
    pub id: String,
    pub bot_id: BotId,
    pub title: String,
    pub why: String,
    pub ask: String,
    #[serde(default)]
    pub link: Option<String>,
    #[serde(default)]
    pub source: Option<ExternalSource>,
    #[serde(default)]
    pub dismissed: bool,
    pub created_at_ms: u64,
}

/// Live connection state of a bot's external connector.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorHealthState {
    #[default]
    Disabled,
    Disconnected,
    Connecting,
    Connected,
    Error,
}

/// Live status snapshot of a single connector for a bot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotConnectorStatus {
    pub bot_id: BotId,
    pub source: ExternalSource,
    pub enabled: bool,
    pub connected: bool,
    pub state: ConnectorHealthState,
    #[serde(default)]
    pub account_label: Option<String>,
    #[serde(default)]
    pub last_sync_ms: Option<u64>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub error_category: Option<BotErrorCategory>,
}

/// Status of an upstream MCP server attached to the local bot tool relay.
///
/// On binary postcard wire formats, `bot_id` and `tool_id` are omitted from the frozen
/// v0.4.4 6-field layout and carried as optional trailing wire metadata by
/// [`super::BotRpcResponse::encode_wire_body`] / [`super::BotRpcResponse::decode_wire_body`]
/// to preserve N-1 compatibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotToolServerStatus {
    pub id: String,
    pub name: String,
    pub endpoint_url: String,
    pub connected: bool,
    pub tool_count: u32,
    pub last_error: Option<String>,
    /// Owning bot identifier for this MCP server route (`None` for shared built-in relay).
    pub bot_id: Option<BotId>,
    /// Bot-local MCP tool identifier (`BotMcpToolConfig::id`) for UI correlation (`BOTS-10`).
    pub tool_id: Option<String>,
}

impl Serialize for BotToolServerStatus {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct WireV044<'a> {
            id: &'a str,
            name: &'a str,
            endpoint_url: &'a str,
            connected: bool,
            tool_count: u32,
            last_error: &'a Option<String>,
        }
        #[derive(Serialize)]
        struct Human<'a> {
            id: &'a str,
            name: &'a str,
            endpoint_url: &'a str,
            connected: bool,
            tool_count: u32,
            #[serde(default)]
            last_error: &'a Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            bot_id: &'a Option<BotId>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            tool_id: &'a Option<String>,
        }
        if serializer.is_human_readable() {
            Human {
                id: &self.id,
                name: &self.name,
                endpoint_url: &self.endpoint_url,
                connected: self.connected,
                tool_count: self.tool_count,
                last_error: &self.last_error,
                bot_id: &self.bot_id,
                tool_id: &self.tool_id,
            }
            .serialize(serializer)
        } else {
            WireV044 {
                id: &self.id,
                name: &self.name,
                endpoint_url: &self.endpoint_url,
                connected: self.connected,
                tool_count: self.tool_count,
                last_error: &self.last_error,
            }
            .serialize(serializer)
        }
    }
}

impl<'de> Deserialize<'de> for BotToolServerStatus {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct WireV044 {
            id: String,
            name: String,
            endpoint_url: String,
            connected: bool,
            tool_count: u32,
            #[serde(default)]
            last_error: Option<String>,
        }
        #[derive(Deserialize)]
        struct Human {
            id: String,
            name: String,
            endpoint_url: String,
            connected: bool,
            tool_count: u32,
            #[serde(default)]
            last_error: Option<String>,
            #[serde(default)]
            bot_id: Option<BotId>,
            #[serde(default)]
            tool_id: Option<String>,
        }
        if deserializer.is_human_readable() {
            let h = Human::deserialize(deserializer)?;
            Ok(Self {
                id: h.id,
                name: h.name,
                endpoint_url: h.endpoint_url,
                connected: h.connected,
                tool_count: h.tool_count,
                last_error: h.last_error,
                bot_id: h.bot_id,
                tool_id: h.tool_id,
            })
        } else {
            let w = WireV044::deserialize(deserializer)?;
            Ok(Self {
                id: w.id,
                name: w.name,
                endpoint_url: w.endpoint_url,
                connected: w.connected,
                tool_count: w.tool_count,
                last_error: w.last_error,
                bot_id: None,
                tool_id: None,
            })
        }
    }
}

/// Status of Krill's local loopback MCP tool relay server.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotToolRelayStatus {
    pub running: bool,
    #[serde(default)]
    pub listen_addr: Option<String>,
    #[serde(default)]
    pub endpoint_url: Option<String>,
    #[serde(default)]
    pub connected_tools: Vec<BotToolServerStatus>,
    #[serde(default)]
    pub last_error: Option<String>,
}

/// External desktop apps from which Krill can discover and import bots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalBotSourceApp {
    OpenClaw,
    Hermes,
    OpenBot,
    Orca,
}

/// A discovered external bot candidate on this machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalBotCandidate {
    pub app: ExternalBotSourceApp,
    pub agent: String,
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub soul_preview: Option<String>,
}

/// Event-triggered automation rule attached to a bot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotEventRuleConfig {
    pub id: String,
    pub source: String,
    pub event: String,
    pub prompt: String,
    #[serde(default)]
    pub enabled: bool,
}

/// Sanitized PNG avatar payload returned by `GetBotAvatar`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotAvatarData {
    pub bot_id: BotId,
    pub mime: String,
    #[serde(deserialize_with = "super::rpc::rpc_avatar_bytes")]
    pub png_bytes: Vec<u8>,
}

impl fmt::Debug for BotAvatarData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BotAvatarData")
            .field("bot_id", &self.bot_id)
            .field("mime", &self.mime)
            .field("bytes", &self.png_bytes.len())
            .finish()
    }
}

/// Paginated item list returned by `ListItemsPage`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotItemsPage {
    #[serde(default)]
    pub items: Vec<BotItem>,
    #[serde(default)]
    pub next_cursor: Option<String>,
    #[serde(default)]
    pub total_count: usize,
    #[serde(default)]
    pub unseen_count: usize,
}

/// A new bot one bot proposed in its chat (Orca's create offer card).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotOffer {
    pub offer_id: String,
    /// The bot that proposed it.
    pub bot_id: BotId,
    /// The chat it was proposed in.
    #[serde(default)]
    pub session_id: Option<u64>,
    pub name: String,
    pub purpose: String,
    pub offered_at_ms: u64,
    /// Set once the owner answered: the bot made from it, or dismissed.
    #[serde(default)]
    pub created: Option<BotId>,
    #[serde(default)]
    pub dismissed: bool,
}

/// Single audit diff entry in a bot's `MEMORY.md` change history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotMemoryHistoryEntry {
    pub entry_id: String,
    pub bot_id: BotId,
    pub timestamp_ms: u64,
    pub actor: String,
    pub action: String,
    #[serde(default)]
    pub added: Vec<String>,
    #[serde(default)]
    pub removed: Vec<String>,
    #[serde(default)]
    pub before_content: String,
    #[serde(default)]
    pub after_content: String,
    #[serde(default)]
    pub undoable: bool,
    #[serde(default)]
    pub undone: bool,
}

impl BotMemoryHistoryEntry {
    /// The chat whose turn made this edit itself (krilld writes its id into the entry id as
    /// `turn-s<session>-…`, which keeps the wire struct unchanged); `None` for other edits.
    #[must_use]
    pub fn turn_session(&self) -> Option<u64> {
        let rest = self.entry_id.strip_prefix("turn-s")?;
        rest.split('-').next()?.parse().ok()
    }
}

/// Runtime status of automatic and manual `MEMORY.md` tidy-up.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotMemoryTidyStatus {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub interval_secs: u64,
    #[serde(default)]
    pub last_run_ms: Option<u64>,
    #[serde(default)]
    pub last_tidy_id: Option<String>,
    #[serde(default)]
    pub consecutive_failures: u32,
    #[serde(default)]
    pub auto_disabled: bool,
    #[serde(default)]
    pub undoable: bool,
}

/// Metadata for a topic markdown file stored under `memory/<topic>.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotMemoryTopicInfo {
    pub topic: String,
    pub bytes: u64,
    pub updated_at_ms: u64,
}

/// Purpose category of a PTY session associated with a bot (`DAEMON-6`).
///
/// Prevents Group, Schedule, Suggestion, External, or secondary Chat sessions from
/// hijacking the bot's primary `Home` direct chat across UI reloads and daemon restarts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotSessionKind {
    #[default]
    Home,
    Chat,
    Group,
    Schedule,
    Suggestion,
    External,
}

impl BotSessionKind {
    /// Canonical lowercase wire/storage string for this session kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::Chat => "chat",
            Self::Group => "group",
            Self::Schedule => "schedule",
            Self::Suggestion => "suggestion",
            Self::External => "external",
        }
    }

    /// Parses a stored session kind string.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "home" => Some(Self::Home),
            "chat" => Some(Self::Chat),
            "group" => Some(Self::Group),
            "schedule" => Some(Self::Schedule),
            "suggestion" => Some(Self::Suggestion),
            "external" => Some(Self::External),
            _ => None,
        }
    }
}

/// Execution engine backing a bot session (`Pty` via `krill-holder` or `Structured` stdio/JSON-RPC).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotEngineMode {
    #[default]
    Pty,
    Structured,
}

impl BotEngineMode {
    /// Canonical lowercase wire/storage string for this engine mode.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pty => "pty",
            Self::Structured => "structured",
        }
    }

    /// Parses a stored engine mode string (`"pty"` or `"structured"`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pty" => Some(Self::Pty),
            "structured" => Some(Self::Structured),
            _ => None,
        }
    }
}

impl fmt::Display for BotEngineMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Runtime lifecycle state of a durable bot chat session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotSessionLifecycle {
    AtRest,
    #[default]
    Live,
    PtyTakeover,
    Closed,
}

impl BotSessionLifecycle {
    /// Canonical lowercase wire/storage string for this lifecycle state.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AtRest => "at_rest",
            Self::Live => "live",
            Self::PtyTakeover => "pty_takeover",
            Self::Closed => "closed",
        }
    }

    /// Parses a stored lifecycle state string.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "at_rest" | "at-rest" => Some(Self::AtRest),
            "live" => Some(Self::Live),
            "pty_takeover" | "pty-takeover" => Some(Self::PtyTakeover),
            "closed" => Some(Self::Closed),
            _ => None,
        }
    }
}

impl fmt::Display for BotSessionLifecycle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Deferred provider/model/effort switch queued while a bot turn is actively running.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedBotSwitch {
    pub agent_id: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub permission_mode: Option<crate::agent::Permission>,
    #[serde(default)]
    pub model_label: Option<String>,
}

/// Active structured permission or question prompt awaiting owner response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotPendingPromptRequest {
    pub request_id: String,
    pub kind: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub tool_name: String,
    #[serde(default)]
    pub options: Vec<crate::agent_history::ChatQuestionOption>,
    #[serde(default)]
    pub multi_select: bool,
}

/// Live runtime, staged-switch, and streaming state snapshot for a bot chat session.
///
/// On binary postcard wire formats, `streaming_reasoning_translated` (Item #59) is omitted from
/// the frozen v0.5.20 14-field layout and carried as an optional trailing wire field by
/// [`super::BotRpcResponse::encode_wire_body`] / [`super::BotRpcResponse::decode_wire_body`]
/// to preserve N-1 compatibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotChatStateSnapshot {
    pub bot_id: BotId,
    pub session_id: crate::SessionId,
    pub engine_mode: BotEngineMode,
    pub lifecycle: BotSessionLifecycle,
    pub active_agent_id: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: crate::agent::Permission,
    pub working: bool,
    pub staged_switch: Option<StagedBotSwitch>,
    pub pending_prompt: Option<BotPendingPromptRequest>,
    pub streaming_text: String,
    pub streaming_reasoning: String,
    pub streaming_reasoning_translated: Option<String>,
    pub runtime_fence: u64,
}

impl Serialize for BotChatStateSnapshot {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct WireV0520<'a> {
            bot_id: &'a BotId,
            session_id: crate::SessionId,
            engine_mode: BotEngineMode,
            lifecycle: BotSessionLifecycle,
            active_agent_id: &'a str,
            model: &'a Option<String>,
            effort: &'a Option<String>,
            permission_mode: crate::agent::Permission,
            working: bool,
            staged_switch: &'a Option<StagedBotSwitch>,
            pending_prompt: &'a Option<BotPendingPromptRequest>,
            streaming_text: &'a str,
            streaming_reasoning: &'a str,
            runtime_fence: u64,
        }
        #[derive(Serialize)]
        struct Human<'a> {
            bot_id: &'a BotId,
            session_id: crate::SessionId,
            engine_mode: BotEngineMode,
            lifecycle: BotSessionLifecycle,
            active_agent_id: &'a str,
            model: &'a Option<String>,
            effort: &'a Option<String>,
            permission_mode: crate::agent::Permission,
            working: bool,
            staged_switch: &'a Option<StagedBotSwitch>,
            pending_prompt: &'a Option<BotPendingPromptRequest>,
            streaming_text: &'a str,
            streaming_reasoning: &'a str,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            streaming_reasoning_translated: &'a Option<String>,
            runtime_fence: u64,
        }
        if serializer.is_human_readable() {
            Human {
                bot_id: &self.bot_id,
                session_id: self.session_id,
                engine_mode: self.engine_mode,
                lifecycle: self.lifecycle,
                active_agent_id: &self.active_agent_id,
                model: &self.model,
                effort: &self.effort,
                permission_mode: self.permission_mode,
                working: self.working,
                staged_switch: &self.staged_switch,
                pending_prompt: &self.pending_prompt,
                streaming_text: &self.streaming_text,
                streaming_reasoning: &self.streaming_reasoning,
                streaming_reasoning_translated: &self.streaming_reasoning_translated,
                runtime_fence: self.runtime_fence,
            }
            .serialize(serializer)
        } else {
            WireV0520 {
                bot_id: &self.bot_id,
                session_id: self.session_id,
                engine_mode: self.engine_mode,
                lifecycle: self.lifecycle,
                active_agent_id: &self.active_agent_id,
                model: &self.model,
                effort: &self.effort,
                permission_mode: self.permission_mode,
                working: self.working,
                staged_switch: &self.staged_switch,
                pending_prompt: &self.pending_prompt,
                streaming_text: &self.streaming_text,
                streaming_reasoning: &self.streaming_reasoning,
                runtime_fence: self.runtime_fence,
            }
            .serialize(serializer)
        }
    }
}

impl<'de> Deserialize<'de> for BotChatStateSnapshot {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct WireV0520 {
            bot_id: BotId,
            session_id: crate::SessionId,
            #[serde(default)]
            engine_mode: BotEngineMode,
            #[serde(default)]
            lifecycle: BotSessionLifecycle,
            #[serde(default)]
            active_agent_id: String,
            #[serde(default)]
            model: Option<String>,
            #[serde(default)]
            effort: Option<String>,
            #[serde(default)]
            permission_mode: crate::agent::Permission,
            #[serde(default)]
            working: bool,
            #[serde(default)]
            staged_switch: Option<StagedBotSwitch>,
            #[serde(default)]
            pending_prompt: Option<BotPendingPromptRequest>,
            #[serde(default)]
            streaming_text: String,
            #[serde(default)]
            streaming_reasoning: String,
            #[serde(default)]
            runtime_fence: u64,
        }
        #[derive(Deserialize)]
        struct Human {
            bot_id: BotId,
            session_id: crate::SessionId,
            #[serde(default)]
            engine_mode: BotEngineMode,
            #[serde(default)]
            lifecycle: BotSessionLifecycle,
            #[serde(default)]
            active_agent_id: String,
            #[serde(default)]
            model: Option<String>,
            #[serde(default)]
            effort: Option<String>,
            #[serde(default)]
            permission_mode: crate::agent::Permission,
            #[serde(default)]
            working: bool,
            #[serde(default)]
            staged_switch: Option<StagedBotSwitch>,
            #[serde(default)]
            pending_prompt: Option<BotPendingPromptRequest>,
            #[serde(default)]
            streaming_text: String,
            #[serde(default)]
            streaming_reasoning: String,
            #[serde(default)]
            streaming_reasoning_translated: Option<String>,
            #[serde(default)]
            runtime_fence: u64,
        }
        if deserializer.is_human_readable() {
            let h = Human::deserialize(deserializer)?;
            Ok(Self {
                bot_id: h.bot_id,
                session_id: h.session_id,
                engine_mode: h.engine_mode,
                lifecycle: h.lifecycle,
                active_agent_id: h.active_agent_id,
                model: h.model,
                effort: h.effort,
                permission_mode: h.permission_mode,
                working: h.working,
                staged_switch: h.staged_switch,
                pending_prompt: h.pending_prompt,
                streaming_text: h.streaming_text,
                streaming_reasoning: h.streaming_reasoning,
                streaming_reasoning_translated: h.streaming_reasoning_translated,
                runtime_fence: h.runtime_fence,
            })
        } else {
            let w = WireV0520::deserialize(deserializer)?;
            Ok(Self {
                bot_id: w.bot_id,
                session_id: w.session_id,
                engine_mode: w.engine_mode,
                lifecycle: w.lifecycle,
                active_agent_id: w.active_agent_id,
                model: w.model,
                effort: w.effort,
                permission_mode: w.permission_mode,
                working: w.working,
                staged_switch: w.staged_switch,
                pending_prompt: w.pending_prompt,
                streaming_text: w.streaming_text,
                streaming_reasoning: w.streaming_reasoning,
                streaming_reasoning_translated: None,
                runtime_fence: w.runtime_fence,
            })
        }
    }
}

/// Live or recently tracked session associated with a bot.
///
/// On binary postcard wire formats, fields added after v0.4.4 (`kind`/`last_error`,
/// `last_message`/`last_activity_at_ms`, and `engine_mode`/`lifecycle`/`active_agent_id`/
/// `staged_agent_id`) are omitted from the frozen v0.4.4 8-field layout and carried as
/// sequential optional trailing wire metadata by [`super::BotRpcResponse::encode_wire_body`]
/// / [`super::BotRpcResponse::decode_wire_body`] to preserve N-1 compatibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotSessionSummary {
    pub session_id: crate::SessionId,
    pub bot_id: BotId,
    pub link_id: Option<String>,
    pub pid: u32,
    pub live: bool,
    pub working: bool,
    pub label: String,
    pub created_at_ms: u64,
    /// Purpose category of this bot session (`Home`, `Chat`, `Group`, `Schedule`, `Suggestion`, `External`).
    pub kind: BotSessionKind,
    /// Most recent startup or turn failure reason for this session (`DAEMON-2`), if any.
    pub last_error: Option<String>,
    /// Single-line preview of the most recent visible chat message (assistant reply or user message).
    pub last_message: Option<String>,
    /// Epoch milliseconds of the most recent message or turn activity in this session (0 if unknown).
    pub last_activity_at_ms: u64,
    /// Execution engine backing this session (`Pty` or `Structured`).
    pub engine_mode: BotEngineMode,
    /// Runtime lifecycle state (`AtRest`, `Live`, `PtyTakeover`, or `Closed`).
    pub lifecycle: BotSessionLifecycle,
    /// Active provider/agent ID running or configured on this session, when known.
    pub active_agent_id: Option<String>,
    /// Queued target agent ID when an in-place provider switch is staged mid-turn.
    pub staged_agent_id: Option<String>,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if requires a reference argument"
)]
const fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

impl Serialize for BotSessionSummary {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct WireV044<'a> {
            session_id: crate::SessionId,
            bot_id: &'a BotId,
            link_id: &'a Option<String>,
            pid: u32,
            live: bool,
            working: bool,
            label: &'a str,
            created_at_ms: u64,
        }
        #[derive(Serialize)]
        struct Human<'a> {
            session_id: crate::SessionId,
            bot_id: &'a BotId,
            #[serde(default)]
            link_id: &'a Option<String>,
            pid: u32,
            #[serde(default)]
            live: bool,
            #[serde(default)]
            working: bool,
            #[serde(default)]
            label: &'a str,
            #[serde(default)]
            created_at_ms: u64,
            #[serde(default)]
            kind: BotSessionKind,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            last_error: &'a Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            last_message: &'a Option<String>,
            #[serde(default, skip_serializing_if = "is_zero_u64")]
            last_activity_at_ms: u64,
            #[serde(default)]
            engine_mode: BotEngineMode,
            #[serde(default)]
            lifecycle: BotSessionLifecycle,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            active_agent_id: &'a Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            staged_agent_id: &'a Option<String>,
        }
        if serializer.is_human_readable() {
            Human {
                session_id: self.session_id,
                bot_id: &self.bot_id,
                link_id: &self.link_id,
                pid: self.pid,
                live: self.live,
                working: self.working,
                label: &self.label,
                created_at_ms: self.created_at_ms,
                kind: self.kind,
                last_error: &self.last_error,
                last_message: &self.last_message,
                last_activity_at_ms: self.last_activity_at_ms,
                engine_mode: self.engine_mode,
                lifecycle: self.lifecycle,
                active_agent_id: &self.active_agent_id,
                staged_agent_id: &self.staged_agent_id,
            }
            .serialize(serializer)
        } else {
            WireV044 {
                session_id: self.session_id,
                bot_id: &self.bot_id,
                link_id: &self.link_id,
                pid: self.pid,
                live: self.live,
                working: self.working,
                label: &self.label,
                created_at_ms: self.created_at_ms,
            }
            .serialize(serializer)
        }
    }
}

impl<'de> Deserialize<'de> for BotSessionSummary {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct WireV044 {
            session_id: crate::SessionId,
            bot_id: BotId,
            #[serde(default)]
            link_id: Option<String>,
            pid: u32,
            #[serde(default)]
            live: bool,
            #[serde(default)]
            working: bool,
            #[serde(default)]
            label: String,
            #[serde(default)]
            created_at_ms: u64,
        }
        #[derive(Deserialize)]
        struct Human {
            session_id: crate::SessionId,
            bot_id: BotId,
            #[serde(default)]
            link_id: Option<String>,
            pid: u32,
            #[serde(default)]
            live: bool,
            #[serde(default)]
            working: bool,
            #[serde(default)]
            label: String,
            #[serde(default)]
            created_at_ms: u64,
            #[serde(default)]
            kind: Option<BotSessionKind>,
            #[serde(default)]
            last_error: Option<String>,
            #[serde(default)]
            last_message: Option<String>,
            #[serde(default)]
            last_activity_at_ms: u64,
            #[serde(default)]
            engine_mode: BotEngineMode,
            #[serde(default)]
            lifecycle: BotSessionLifecycle,
            #[serde(default)]
            active_agent_id: Option<String>,
            #[serde(default)]
            staged_agent_id: Option<String>,
        }
        if deserializer.is_human_readable() {
            let h = Human::deserialize(deserializer)?;
            let kind = h.kind.unwrap_or_else(|| {
                if h.link_id.is_some() {
                    BotSessionKind::External
                } else {
                    BotSessionKind::Home
                }
            });
            Ok(Self {
                session_id: h.session_id,
                bot_id: h.bot_id,
                link_id: h.link_id,
                pid: h.pid,
                live: h.live,
                working: h.working,
                label: h.label,
                created_at_ms: h.created_at_ms,
                kind,
                last_error: h.last_error,
                last_message: h.last_message,
                last_activity_at_ms: h.last_activity_at_ms,
                engine_mode: h.engine_mode,
                lifecycle: h.lifecycle,
                active_agent_id: h.active_agent_id,
                staged_agent_id: h.staged_agent_id,
            })
        } else {
            let w = WireV044::deserialize(deserializer)?;
            let kind = if w.link_id.is_some() {
                BotSessionKind::External
            } else {
                BotSessionKind::Home
            };
            Ok(Self {
                session_id: w.session_id,
                bot_id: w.bot_id,
                link_id: w.link_id,
                pid: w.pid,
                live: w.live,
                working: w.working,
                label: w.label,
                created_at_ms: w.created_at_ms,
                kind,
                last_error: None,
                last_message: None,
                last_activity_at_ms: 0,
                engine_mode: BotEngineMode::Pty,
                lifecycle: BotSessionLifecycle::Live,
                active_agent_id: None,
                staged_agent_id: None,
            })
        }
    }
}

/// Summary of one recent chat belonging to a bot (active within the last 48 h, newest first).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotRecentChat {
    pub session_id: crate::SessionId,
    #[serde(default)]
    pub title: String,
    pub last_activity_at_ms: u64,
    #[serde(default)]
    pub last_said: Option<String>,
    #[serde(default)]
    pub running_workers: Vec<String>,
    #[serde(default)]
    pub kind: BotSessionKind,
    #[serde(default)]
    pub live: bool,
}

/// Lifecycle state of an inline parallel turn launched while a bot's `Home` chat is busy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotParallelTurnStatus {
    #[default]
    Starting,
    Running,
    Done,
    Failed,
    Canceled,
}

impl BotParallelTurnStatus {
    /// Returns true while the parallel turn is still actively executing.
    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Starting | Self::Running)
    }
}

/// One inline parallel turn executed on a dedicated worker session while a bot's primary `Home`
/// session is busy, rendered directly in the unified chat stream with `reply_to` attribution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotParallelTurn {
    pub turn_id: String,
    pub bot_id: BotId,
    pub home_session_id: crate::SessionId,
    /// Underlying PTY session executing this parallel turn (hidden from sidebar & recent-chats).
    #[serde(default)]
    pub worker_session_id: Option<crate::SessionId>,
    /// Original user request that spawned this parallel turn.
    pub prompt: String,
    /// Short one-line summary of the user prompt used as the `reply_to` badge.
    #[serde(default)]
    pub reply_to_preview: String,
    #[serde(default)]
    pub status: BotParallelTurnStatus,
    /// Live streaming preview while running, or final assistant reply once finished.
    #[serde(default)]
    pub reply_text: Option<String>,
    /// Error summary when `status == BotParallelTurnStatus::Failed`.
    #[serde(default)]
    pub error: Option<String>,
    /// Effective model used by this parallel worker (e.g. `worker_model` or `model`), if configured.
    #[serde(default)]
    pub model: Option<String>,
    /// Whether the worker came from the warm standby pool (sub-second startup).
    #[serde(default)]
    pub warm_start: bool,
    /// Whether this finished turn's summary has been bridged back into the `Home` session's context.
    #[serde(default)]
    pub synced_to_home: bool,
    pub started_at_ms: u64,
    #[serde(default)]
    pub updated_at_ms: u64,
    #[serde(default)]
    pub finished_at_ms: Option<u64>,
}

/// Reply target selection mode when sending a message in a bot group chat.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotGroupReplyMode {
    #[default]
    Mentions,
    All,
    Selected,
}

/// Conversation thread inside a [`BotGroupChat`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotGroupThread {
    pub thread_id: String,
    pub group_id: String,
    #[serde(default)]
    pub title: String,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

/// Message posted inside a [`BotGroupThread`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotGroupMessage {
    pub message_id: String,
    pub group_id: String,
    pub thread_id: String,
    pub sender_id: String,
    pub sender_name: String,
    pub body: String,
    #[serde(default)]
    pub mentions: Vec<BotId>,
    pub created_at_ms: u64,
    #[serde(default)]
    pub in_progress: bool,
}

/// Hydrated view of a bot group chat, its threads, and messages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotGroupView {
    pub group: BotGroupChat,
    #[serde(default)]
    pub threads: Vec<BotGroupThread>,
    #[serde(default)]
    pub messages: Vec<BotGroupMessage>,
    #[serde(default)]
    pub active_run: bool,
}

/// Persisted default reply audience for a multi-bot group chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BotGroupReplyAudience {
    Bot {
        bot_id: BotId,
    },
    All,
    #[default]
    Mentions,
}

/// Active dispatch turn for one member bot inside a group thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotGroupTurnInfo {
    pub group_id: String,
    pub thread_id: String,
    pub bot_id: BotId,
    pub session_id: crate::SessionId,
    pub message_id: String,
    pub started_at_ms: u64,
}

/// Sidebar/panel summary of a multi-bot group chat room without full history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotGroupSummary {
    pub group: BotGroupChat,
    #[serde(default)]
    pub reply_audience: BotGroupReplyAudience,
    #[serde(default)]
    pub threads: Vec<BotGroupThread>,
    #[serde(default)]
    pub latest_message: Option<BotGroupMessage>,
    #[serde(default)]
    pub active_turns: Vec<BotGroupTurnInfo>,
}

/// Paginated room view for a full group chat workspace page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotGroupRoomView {
    pub group: BotGroupChat,
    #[serde(default)]
    pub reply_audience: BotGroupReplyAudience,
    #[serde(default)]
    pub threads: Vec<BotGroupThread>,
    #[serde(default)]
    pub active_thread_id: Option<String>,
    #[serde(default)]
    pub messages: Vec<BotGroupMessage>,
    #[serde(default)]
    pub has_earlier: bool,
    #[serde(default)]
    pub active_turns: Vec<BotGroupTurnInfo>,
}

/// OAuth sign-in state for a `BrowserOAuth` MCP tool attached to a bot.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotMcpOAuthState {
    pub bot_id: BotId,
    pub tool_id: String,
    pub status: String,
    #[serde(default)]
    pub auth_url: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub updated_at_ms: u64,
}

impl fmt::Debug for BotMcpOAuthState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BotMcpOAuthState")
            .field("bot_id", &self.bot_id)
            .field("tool_id", &self.tool_id)
            .field("status", &self.status)
            .field("auth_url", &self.auth_url.as_ref().map(|_| "<redacted>"))
            .field("error", &self.error)
            .field("updated_at_ms", &self.updated_at_ms)
            .finish()
    }
}

/// Connected third-party app account reported by Composio.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposioConnectionInfo {
    pub id: String,
    pub app_id: String,
    pub status: String,
    #[serde(default)]
    pub account_label: Option<String>,
    #[serde(default)]
    pub created_at_ms: Option<u64>,
}

/// Default bot assignments for GitHub and Linear tracker routing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefaultTrackerBots {
    #[serde(default)]
    pub github: Option<BotId>,
    #[serde(default)]
    pub linear: Option<BotId>,
}

/// Result of a live connector connectivity test.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotConnectorTestResult {
    pub source: ExternalSource,
    pub ok: bool,
    #[serde(default)]
    pub account_label: Option<String>,
    #[serde(default)]
    pub detail: String,
}

const fn default_true() -> bool {
    true
}

const fn default_look_around_interval() -> u64 {
    DEFAULT_LOOK_AROUND_INTERVAL_SECS
}

const fn default_look_around_max_suggestions() -> u32 {
    DEFAULT_LOOK_AROUND_MAX_SUGGESTIONS
}

const fn default_memory_tidy_interval() -> u64 {
    DEFAULT_MEMORY_TIDY_INTERVAL_SECS
}

const fn default_poll_interval() -> u64 {
    DEFAULT_CONNECTOR_POLL_INTERVAL_SECS
}

fn is_mention_token_char(c: char) -> bool {
    c.is_alphanumeric() || c == '-' || c == '_'
}

fn chars_match_prefix_ascii_ci(slice: &[char], prefix: &[char]) -> bool {
    slice.len() >= prefix.len()
        && slice
            .iter()
            .zip(prefix.iter())
            .all(|(a, b)| a.eq_ignore_ascii_case(b))
}

/// Korean honorifics / plural markers that may directly follow a bot name before a particle
/// (encoded as Unicode scalar values to keep `krill-proto` free of non-English string literals).
const KOREAN_HONORIFICS: &[&[u32]] = &[
    &[0xB2D8, 0xB4E4], // 님들
    &[0xB2D8],         // 님
    &[0xC528],         // 씨
    &[0xB4E4],         // 들
];

/// Common Korean postpositions/particles (조사) and vocative suffixes attached directly to a
/// mentioned name without whitespace, ordered longest-first for greedy matching.
const KOREAN_PARTICLES: &[&[u32]] = &[
    &[0xC5D0, 0xAC8C, 0xC11C, 0xB294], // 에게서는
    &[0xD55C, 0xD14C, 0xC11C, 0xB294], // 한테서는
    &[0xC5D0, 0xAC8C, 0xC11C, 0xB3C4], // 에게서도
    &[0xD55C, 0xD14C, 0xC11C, 0xB3C4], // 한테서도
    &[0xAED8, 0xC11C, 0xB294],         // 께서는
    &[0xAED8, 0xC11C, 0xB3C4],         // 께서도
    &[0xC5D0, 0xAC8C, 0xC11C],         // 에게서
    &[0xD55C, 0xD14C, 0xC11C],         // 한테서
    &[0xC5D0, 0xAC8C, 0xB294],         // 에게는
    &[0xD55C, 0xD14C, 0xB294],         // 한테는
    &[0xC5D0, 0xAC8C, 0xB3C4],         // 에게도
    &[0xD55C, 0xD14C, 0xB3C4],         // 한테도
    &[0xC5D0, 0xC11C, 0xB294],         // 에서는
    &[0xC5D0, 0xC11C, 0xB3C4],         // 에서도
    &[0xC73C, 0xB85C, 0xB294],         // 으로는
    &[0xC73C, 0xB85C, 0xB3C4],         // 으로도
    &[0xC774, 0xB77C, 0xB3C4],         // 이라도
    &[0xC774, 0xB77C, 0xACE0],         // 이라고
    &[0xC774, 0xB77C, 0xC11C],         // 이라서
    &[0xC774, 0xC9C0, 0xB9CC],         // 이지만
    &[0xC774, 0xC2DC, 0xC5EC],         // 이시여
    &[0xAED8, 0xC11C],                 // 께서
    &[0xAED8, 0xB294],                 // 께는
    &[0xAED8, 0xB3C4],                 // 께도
    &[0xC5D0, 0xAC8C],                 // 에게
    &[0xD55C, 0xD14C],                 // 한테
    &[0xC5D0, 0xC11C],                 // 에서
    &[0xC73C, 0xB85C],                 // 으로
    &[0xC774, 0xB791],                 // 이랑
    &[0xC774, 0xB098],                 // 이나
    &[0xC774, 0xC57C],                 // 이야
    &[0xC774, 0xC5EC],                 // 이여
    &[0xD558, 0xACE0],                 // 하고
    &[0xCC98, 0xB7FC],                 // 처럼
    &[0xAC19, 0xC774],                 // 같이
    &[0xBCF4, 0xB2E4],                 // 보다
    &[0xAE4C, 0xC9C0],                 // 까지
    &[0xBD80, 0xD130],                 // 부터
    &[0xB9C8, 0xC800],                 // 마저
    &[0xC870, 0xCC28],                 // 조차
    &[0xBC16, 0xC5D0],                 // 밖에
    &[0xB77C, 0xACE0],                 // 라고
    &[0xB77C, 0xB3C4],                 // 라도
    &[0xB77C, 0xC11C],                 // 라서
    &[0xB9CC, 0xD07C],                 // 만큼
    &[0xB300, 0xB85C],                 // 대로
    &[0xC740],                         // 은
    &[0xB294],                         // 는
    &[0xC774],                         // 이
    &[0xAC00],                         // 가
    &[0xC744],                         // 을
    &[0xB97C],                         // 를
    &[0xC758],                         // 의
    &[0xC5D0],                         // 에
    &[0xAED8],                         // 께
    &[0xB3C4],                         // 도
    &[0xB9CC],                         // 만
    &[0xACFC],                         // 과
    &[0xC640],                         // 와
    &[0xB85C],                         // 로
    &[0xC544],                         // 아
    &[0xC57C],                         // 야
    &[0xC5EC],                         // 여
    &[0xB791],                         // 랑
    &[0xB098],                         // 나
    &[0xBFD0],                         // 뿐
];

fn starts_with_codepoints(slice: &[char], pat: &[u32]) -> Option<usize> {
    if slice.len() < pat.len() {
        return None;
    }
    for (&ch, &expected) in slice.iter().zip(pat.iter()) {
        if u32::from(ch) != expected {
            return None;
        }
    }
    Some(pat.len())
}

/// Checks whether `end` is a valid mention boundary, allowing either a non-token delimiter
/// (whitespace/punctuation/EOF) or an attached Korean honorific/particle followed by a delimiter.
/// Returns the character index immediately after the boundary-consuming suffix, if valid.
fn mention_boundary_end(chars: &[char], end: usize) -> Option<usize> {
    if chars.get(end).is_none_or(|c| !is_mention_token_char(*c)) {
        return Some(end);
    }
    let tail = chars.get(end..)?;
    // Optional honorific (`님`, `님들`, `씨`, `들`), optionally followed by a particle.
    for hon in KOREAN_HONORIFICS {
        if let Some(hon_len) = starts_with_codepoints(tail, hon) {
            let after_hon = end.saturating_add(hon_len);
            if chars
                .get(after_hon)
                .is_none_or(|c| !is_mention_token_char(*c))
            {
                return Some(after_hon);
            }
            if let Some(rest) = chars.get(after_hon..) {
                for part in KOREAN_PARTICLES {
                    if let Some(part_len) = starts_with_codepoints(rest, part) {
                        let after_part = after_hon.saturating_add(part_len);
                        if chars
                            .get(after_part)
                            .is_none_or(|c| !is_mention_token_char(*c))
                        {
                            return Some(after_part);
                        }
                    }
                }
            }
        }
    }
    // Standalone Korean particle directly after the bot name (`@개발봇아`, `@Claude가`, `@Node.js한테`).
    for part in KOREAN_PARTICLES {
        if let Some(part_len) = starts_with_codepoints(tail, part) {
            let after_part = end.saturating_add(part_len);
            if chars
                .get(after_part)
                .is_none_or(|c| !is_mention_token_char(*c))
            {
                return Some(after_part);
            }
        }
    }
    None
}

/// Extracts mentioned group member IDs from message or draft text (`@everyone`, `@id`, `@slug`,
/// `@name`, `@Full Name`, `@Hyphenated-Name`, non-spaced names containing punctuation like
/// `@Dr.Kim`/`@Node.js`/`@C++`, and Korean particle-suffixed forms like `@개발봇아`/`@Claude가`),
/// preferring the longest match at each `@` and preserving first-seen order without duplicates.
#[must_use]
pub fn extract_group_mention_ids(text: &str, members: &[(&BotId, &str, &str)]) -> Vec<BotId> {
    let mut mentioned = Vec::new();
    let mut seen = BTreeSet::new();
    let chars: Vec<char> = text.chars().collect();
    let everyone_chars: Vec<char> = "everyone".chars().collect();

    // Build all non-empty candidate aliases per member so longest-first matching covers
    // multi-word names, punctuation-containing names (`Dr.Kim`, `Node.js`, `QA/Dev`, `C++`),
    // slugs, IDs, and hyphenated forms uniformly.
    let mut member_aliases: Vec<(&BotId, Vec<Vec<char>>)> = Vec::with_capacity(members.len());
    for (id, slug, name) in members {
        let mut aliases: Vec<Vec<char>> = Vec::new();
        let hyphen = name.replace(' ', "-");
        for raw in [id.as_str(), *slug, *name, hyphen.as_str()] {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let alias_chars: Vec<char> = trimmed.chars().collect();
            if !aliases.iter().any(|existing| {
                existing.len() == alias_chars.len()
                    && chars_match_prefix_ascii_ci(existing, &alias_chars)
            }) {
                aliases.push(alias_chars);
            }
        }
        member_aliases.push((*id, aliases));
    }

    let mut i = 0;
    while i < chars.len() {
        if chars.get(i).copied() == Some('@') {
            let prev_ok = i == 0
                || chars
                    .get(i.saturating_sub(1))
                    .is_some_and(|c| !c.is_alphanumeric() && *c != '_');
            if prev_ok {
                let start = i.saturating_add(1);
                let tail = chars.get(start..).unwrap_or_default();

                // Find the longest matching alias across all members.
                let mut best_len = 0usize;
                let mut best_advance = start;
                for (_, aliases) in &member_aliases {
                    for alias in aliases {
                        if alias.len() >= best_len
                            && chars_match_prefix_ascii_ci(tail, alias)
                            && let Some(after) =
                                mention_boundary_end(&chars, start.saturating_add(alias.len()))
                            && alias.len() > best_len
                        {
                            best_len = alias.len();
                            best_advance = after;
                        }
                    }
                }

                // Check `@everyone` — wins unless a strictly longer member alias matched.
                let everyone_match = (everyone_chars.len() >= best_len)
                    .then(|| {
                        chars_match_prefix_ascii_ci(tail, &everyone_chars).then(|| {
                            mention_boundary_end(&chars, start.saturating_add(everyone_chars.len()))
                        })
                    })
                    .flatten()
                    .flatten();

                if let Some(after) = everyone_match {
                    for (id, _, _) in members {
                        if seen.insert((*id).clone()) {
                            mentioned.push((*id).clone());
                        }
                    }
                    i = after;
                    continue;
                }

                if best_len > 0 {
                    for (id, aliases) in &member_aliases {
                        let matched_best = aliases.iter().any(|alias| {
                            alias.len() == best_len
                                && chars_match_prefix_ascii_ci(tail, alias)
                                && mention_boundary_end(&chars, start.saturating_add(alias.len()))
                                    .is_some()
                        });
                        if matched_best && seen.insert((*id).clone()) {
                            mentioned.push((*id).clone());
                        }
                    }
                    i = best_advance;
                    continue;
                }
            }
        }
        i = i.saturating_add(1);
    }
    mentioned
}

/// Single changed file entry inside [`BotWorkroomDetails`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotWorkroomFileChange {
    pub path: String,
    pub status: String,
    pub added: u64,
    pub removed: u64,
}

/// Serde adapter for fields added after a struct's postcard layout was frozen: JSON carries the
/// value, binary formats write zero bytes and read the default back.
mod json_only {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub(super) fn serialize<T, S>(value: &T, serializer: S) -> Result<S::Ok, S::Error>
    where
        T: Serialize,
        S: Serializer,
    {
        if serializer.is_human_readable() {
            value.serialize(serializer)
        } else {
            serializer.serialize_unit()
        }
    }

    pub(super) fn deserialize<'de, T, D>(deserializer: D) -> Result<T, D::Error>
    where
        T: Deserialize<'de> + Default,
        D: Deserializer<'de>,
    {
        if deserializer.is_human_readable() {
            T::deserialize(deserializer)
        } else {
            <()>::deserialize(deserializer).map(|()| T::default())
        }
    }
}

/// Worktree and worker summary attached to a [`BotItemWorkroom`].
///
/// `dispatch_id..=paused` is the frozen v0.6.0 postcard layout. Fields after it are [`json_only`]
/// and cross the binary wire in a trailing extension (`rpc.rs`), because an N-1 decoder would
/// otherwise read their bytes as the item's waiting meta.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotWorkroomDetails {
    #[serde(default)]
    pub dispatch_id: Option<String>,
    #[serde(default)]
    pub worker_name: Option<String>,
    /// Worker state (`active`, `succeeded`, `failed`, `stopped`, `retained`, `released`, `abandoned`).
    #[serde(default)]
    pub worker_state: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub changed_files: Vec<BotWorkroomFileChange>,
    #[serde(default)]
    pub total_added: u64,
    #[serde(default)]
    pub total_removed: u64,
    #[serde(default)]
    pub can_stop: bool,
    #[serde(default)]
    pub can_followup: bool,
    #[serde(default)]
    pub paused: bool,
    /// Final report of the linked worker, bounded by the daemon.
    #[serde(default, with = "json_only")]
    pub worker_summary: Option<String>,
    /// Session that still runs the linked worker, so clients can open it or follow its live card.
    #[serde(default, with = "json_only")]
    pub session_id: Option<crate::SessionId>,
    /// Agent state of that session while the worker is active (`working`, `waiting`, `blocked`,
    /// `done`).
    #[serde(default, with = "json_only")]
    pub live_status: Option<String>,
    /// Terminal title of that session while the worker is active (its current step).
    #[serde(default, with = "json_only")]
    pub live_status_title: Option<String>,
    #[serde(default, with = "json_only")]
    pub started_at_ms: Option<u64>,
    #[serde(default, with = "json_only")]
    pub ended_at_ms: Option<u64>,
}

/// Live workroom view returned by [`super::BotRpcRequest::GetBotItemWorkroom`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotItemWorkroom {
    pub item: BotItem,
    pub workroom: BotWorkroomDetails,
}

/// Delivery outcome for [`super::BotRpcRequest::FollowUpBotItem`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotItemFollowUpDelivery {
    Delivered,
    Queued,
    Rejected,
}

impl BotItemFollowUpDelivery {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Delivered => "delivered",
            Self::Queued => "queued",
            Self::Rejected => "rejected",
        }
    }
}

/// Result returned by [`super::BotRpcRequest::FollowUpBotItem`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotItemFollowUpResult {
    pub item: BotItem,
    pub delivery: BotItemFollowUpDelivery,
    /// Target that received the follow-up (`"worker_session"` or `"bot_home"`).
    pub routed_to: String,
    #[serde(default)]
    pub dispatch_id: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// Result returned by [`super::BotRpcRequest::StopBotItemWorker`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotItemWorkerStopped {
    pub item: BotItem,
    pub stopped: bool,
    #[serde(default)]
    pub dispatch_id: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// One-tap correction for a message the turn router placed on the wrong task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotItemRerouteMode {
    /// Folds a parallel task into another task, or into the bot Home chat without a target.
    MergeInto,
    /// Moves the message last routed to a task (or a task without its own session) into a new
    /// parallel session.
    SplitParallel,
}

/// Result returned by [`super::BotRpcRequest::RerouteBotItem`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotItemRerouteResult {
    /// The item named by the request, after the change.
    pub item: BotItem,
    pub rerouted: bool,
    /// Item that now carries the work; `None` when it went to the bot Home chat.
    #[serde(default)]
    pub target_item_id: Option<String>,
    /// Why nothing changed when `rerouted` is `false`.
    #[serde(default)]
    pub reason: Option<String>,
}

/// Result returned by [`super::BotRpcRequest::PromoteQueuedBotPrompt`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotQueuedPromptPromoted {
    pub promoted: bool,
    pub already_started: bool,
    #[serde(default)]
    pub item_id: Option<String>,
}

/// `ChatItem.tool_name` prefix of Home chat rows that belong to a bot item. The suffix names the
/// route (`parallel`, `steer`, `queue`) of an owner message, or `result` for a task's answer;
/// `ChatItem.tool_id` carries the item uid.
pub const CHAT_ITEM_ROW_PREFIX: &str = "krill:item:";

/// `ChatItem.tool_name` prefix of orchestrator chat rows tracking bot-to-bot delegations.
/// The suffix names the event (`created`, `needs_you`, `completed`, `failed`, `canceled`);
/// `ChatItem.tool_id` carries `delegation_id`.
pub const CHAT_DELEGATION_ROW_PREFIX: &str = "krill:delegation:";

/// Maximum bot-to-bot delegation nesting depth (orchestrator fan-out delegates all run at depth 1).
pub const MAX_BOT_DELEGATION_DEPTH: u32 = 4;

/// Default number of messages returned by [`super::BotRpcRequest::ReadBotChat`].
pub const DEFAULT_BOT_CHAT_READ_LIMIT: u32 = 20;

/// Maximum number of messages returned by [`super::BotRpcRequest::ReadBotChat`].
pub const MAX_BOT_CHAT_READ_LIMIT: u32 = 100;

/// Maximum UTF-8 byte length preserved for a single message in [`BotChatTranscript`].
pub const MAX_BOT_CHAT_READ_MESSAGE_BYTES: usize = 16 * 1024;

/// Maximum aggregate UTF-8 text byte budget for [`BotChatTranscript`] (well below IPC 1 MiB limit).
pub const MAX_BOT_CHAT_READ_TOTAL_BYTES: usize = 512 * 1024;

/// Lifecycle state of a bot-to-bot delegated task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotDelegationStatus {
    Running,
    NeedsYou,
    Completed,
    Failed,
    Canceled,
}

impl BotDelegationStatus {
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Canceled)
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::NeedsYou => "needs_you",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Canceled => "canceled",
        }
    }
}

/// Persisted record representing a delegated task from an owner or orchestrator bot to another bot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotDelegation {
    pub delegation_id: String,
    #[serde(default)]
    pub from_bot_id: Option<BotId>,
    #[serde(default)]
    pub from_session_id: Option<crate::SessionId>,
    pub to_bot_id: BotId,
    #[serde(default)]
    pub target_session_id: Option<crate::SessionId>,
    #[serde(default)]
    pub target_item_uid: Option<String>,
    #[serde(default)]
    pub target_item_number: Option<u32>,
    #[serde(default)]
    pub title: Option<String>,
    pub prompt: String,
    #[serde(default)]
    pub depth: u32,
    #[serde(default)]
    pub chain: Vec<BotId>,
    pub status: BotDelegationStatus,
    #[serde(default)]
    pub result_summary: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    #[serde(default)]
    pub completed_at_ms: Option<u64>,
}

/// A single message returned by [`super::BotRpcRequest::ReadBotChat`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotChatReadMessage {
    pub seq: u64,
    pub role: String,
    pub text: String,
    #[serde(default)]
    pub created_at_ms: u64,
    #[serde(default)]
    pub truncated: bool,
}

/// Bounded chat transcript snapshot returned by [`super::BotRpcRequest::ReadBotChat`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotChatTranscript {
    pub bot_id: BotId,
    pub session_id: crate::SessionId,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub kind: Option<BotSessionKind>,
    #[serde(default)]
    pub messages: Vec<BotChatReadMessage>,
    #[serde(default)]
    pub truncated: bool,
}
