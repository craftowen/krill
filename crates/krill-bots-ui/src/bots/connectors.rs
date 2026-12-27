// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! Tab 3 — Connectors & Access: setup, connectivity testing, secret rollback/clear,
//! `ActsFor::Member`, Google OAuth `.json` picker, default GitHub/Linear bot routing,
//! Composio account connections, cross-bot access requests, and pairing code redemption.

use gpui::{
    App, ClipboardItem, Context, Entity, FontWeight, SharedString, Subscription, Window, div,
    prelude::*, px,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{Disableable as _, Icon, Sizable as _};
use gpui_kit_assets::IconName;
use krill_proto::bots::{
    ActsFor, BotAccessRequest, BotAccessRequestStatus, BotConfig, BotConnectorConfig,
    BotConnectorStatus, BotErrorCategory, BotId, BotRpcRequest, BotRpcResponse,
    COMPOSIO_CURATED_APPS, ComposioConnectionInfo, ConnectorHealthState,
    DEFAULT_CONNECTOR_POLL_INTERVAL_SECS, DefaultTrackerBots, ExternalSource,
    generate_slack_socket_mode_manifest,
};

use crate::i18n::catalog::{bot_home as hm, bot_misc_ux as misc_text, bots as text};
use crate::ui;

use super::rpc::{
    call_checked, connector_secret_ref, expect_ok, format_csv_i64s, format_csv_strings,
    parse_csv_i64s, parse_csv_strings, unexpected_response_error,
};
use super::{View, clear_input_on_window, opt_input_composing};

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent connector UI filter, sync, and busy flags"
)]
#[derive(Default)]
pub(super) struct ConnectorsState {
    /// The bot page's Connectors tab: the connector whose page shows in the list's place.
    pub(super) page: Option<ExternalSource>,
    /// The bot page's Connectors tab: "Add to {bot}" is open.
    pub(super) adding: Option<()>,
    /// "Add to {bot}": the rail's pick (0 all apps, 1 the bot's own, then a category) and search.
    pub(super) add_rail: u8,
    pub(super) add_search: Option<Entity<InputState>>,
    pub(super) bot_statuses: Vec<BotConnectorStatus>,
    pub(super) bot_access_requests: Vec<BotAccessRequest>,
    /// Per-bot cached connector statuses for instant SWR paint on bot switch.
    pub(super) statuses_cache: std::collections::BTreeMap<BotId, Vec<BotConnectorStatus>>,
    /// Per-bot cached access requests for instant SWR paint on bot switch.
    pub(super) access_requests_cache: std::collections::BTreeMap<BotId, Vec<BotAccessRequest>>,
    pub(super) show_all_access_requests: bool,
    pub(super) default_tracker_bots: DefaultTrackerBots,
    pub(super) composio_connections: Vec<ComposioConnectionInfo>,
    pub(super) synced_bot_id: Option<BotId>,
    /// Last synced connector config snapshot for dirty detection so reloads never clobber edits.
    pub(super) loaded_connectors: Option<BotConnectorConfig>,
    /// Sources currently editing an unsaved `ActsFor::Member` target (`"tg"`, `"slack"`, `"discord"`).
    pub(super) acts_for_member_draft: std::collections::BTreeSet<&'static str>,
    pub(super) needs_sync_from_bot: bool,
    pub(super) force_sync_from_bot: bool,
    pub(super) busy: bool,
    // Telegram
    pub(super) tg_token: Option<Entity<InputState>>,
    pub(super) tg_chats: Option<Entity<InputState>>,
    pub(super) tg_users: Option<Entity<InputState>>,
    pub(super) tg_member: Option<Entity<InputState>>,
    // Slack
    pub(super) slack_app_token: Option<Entity<InputState>>,
    pub(super) slack_bot_token: Option<Entity<InputState>>,
    pub(super) slack_channels: Option<Entity<InputState>>,
    pub(super) slack_users: Option<Entity<InputState>>,
    pub(super) slack_member: Option<Entity<InputState>>,
    // Discord
    pub(super) discord_token: Option<Entity<InputState>>,
    pub(super) discord_guilds: Option<Entity<InputState>>,
    pub(super) discord_channels: Option<Entity<InputState>>,
    pub(super) discord_users: Option<Entity<InputState>>,
    pub(super) discord_member: Option<Entity<InputState>>,
    // Google
    pub(super) google_oauth_json: Option<Entity<InputState>>,
    pub(super) google_poll: Option<Entity<InputState>>,
    // GitHub
    pub(super) github_token: Option<Entity<InputState>>,
    pub(super) github_repos: Option<Entity<InputState>>,
    pub(super) github_poll: Option<Entity<InputState>>,
    // Linear
    pub(super) linear_api_key: Option<Entity<InputState>>,
    pub(super) linear_teams: Option<Entity<InputState>>,
    pub(super) linear_poll: Option<Entity<InputState>>,
    // Composio
    pub(super) composio_api_key: Option<Entity<InputState>>,
    // Pairing code
    pub(super) pairing_code_input: Option<Entity<InputState>>,
    pub(super) pairing_sub: Option<Subscription>,
}

impl ConnectorsState {
    pub(super) fn input_is_composing(&self, window: &mut Window, app: &mut App) -> bool {
        [
            &self.add_search,
            &self.tg_token,
            &self.tg_chats,
            &self.tg_users,
            &self.tg_member,
            &self.slack_app_token,
            &self.slack_bot_token,
            &self.slack_channels,
            &self.slack_users,
            &self.slack_member,
            &self.discord_token,
            &self.discord_guilds,
            &self.discord_channels,
            &self.discord_users,
            &self.discord_member,
            &self.google_oauth_json,
            &self.google_poll,
            &self.github_token,
            &self.github_repos,
            &self.github_poll,
            &self.linear_api_key,
            &self.linear_teams,
            &self.linear_poll,
            &self.composio_api_key,
            &self.pairing_code_input,
        ]
        .into_iter()
        .any(|slot| opt_input_composing(slot.as_ref(), window, app))
    }

    pub(super) fn refresh_placeholders(&self, window: &mut Window, cx: &mut Context<View>) {
        let secret_ph = text::SECRET_PLACEHOLDER.get();
        let member_ph = text::ACTS_FOR_MEMBER_PLACEHOLDER.get();
        let channels_ph = text::ALLOWED_CHANNELS_LABEL.get();
        let users_ph = text::ALLOWED_USERS_LABEL.get();
        let poll_ph = text::POLL_INTERVAL_LABEL.get();
        let updates = [
            (
                &self.add_search,
                crate::i18n::catalog::bot_home::SEARCH_APPS.get(),
            ),
            (&self.tg_token, secret_ph),
            (&self.tg_chats, text::TELEGRAM_CHATS_PLACEHOLDER.get()),
            (&self.tg_users, text::TELEGRAM_USERS_PLACEHOLDER.get()),
            (&self.tg_member, member_ph),
            (&self.slack_app_token, secret_ph),
            (&self.slack_bot_token, secret_ph),
            (&self.slack_channels, channels_ph),
            (&self.slack_users, users_ph),
            (&self.slack_member, member_ph),
            (&self.discord_token, secret_ph),
            (&self.discord_guilds, text::DISCORD_GUILDS_PLACEHOLDER.get()),
            (&self.discord_channels, channels_ph),
            (&self.discord_users, users_ph),
            (&self.discord_member, member_ph),
            (&self.google_oauth_json, secret_ph),
            (&self.google_poll, poll_ph),
            (&self.github_token, secret_ph),
            (&self.github_repos, text::GITHUB_REPOS_PLACEHOLDER.get()),
            (&self.github_poll, poll_ph),
            (&self.linear_api_key, secret_ph),
            (&self.linear_teams, text::LINEAR_TEAMS_PLACEHOLDER.get()),
            (&self.linear_poll, poll_ph),
            (&self.composio_api_key, secret_ph),
            (
                &self.pairing_code_input,
                text::PAIRING_CODE_PLACEHOLDER.get(),
            ),
        ];
        for (slot, placeholder) in updates {
            if let Some(input) = slot {
                input.update(cx, |s, cx| s.set_placeholder(placeholder, window, cx));
            }
        }
    }

    /// Returns whether any editable connector input diverges from the last synced snapshot.
    pub(super) fn has_dirty_inputs(&self, app: &App) -> bool {
        fn member_val(acts: &ActsFor) -> &str {
            match acts {
                ActsFor::Member(id) => id.as_str(),
                _ => "",
            }
        }
        if [
            &self.tg_token,
            &self.slack_app_token,
            &self.slack_bot_token,
            &self.discord_token,
            &self.google_oauth_json,
            &self.github_token,
            &self.linear_api_key,
            &self.composio_api_key,
        ]
        .into_iter()
        .flatten()
        .any(|i| !i.read(app).value().trim().is_empty())
        {
            return true;
        }
        if !self.acts_for_member_draft.is_empty() {
            return true;
        }
        let Some(c) = self.loaded_connectors.as_ref() else {
            return false;
        };
        let differs = |slot: &Option<Entity<InputState>>, expected: String| {
            slot.as_ref()
                .is_some_and(|i| i.read(app).value().as_str() != expected.as_str())
        };
        differs(
            &self.tg_chats,
            format_csv_i64s(&c.telegram.allowed_chat_ids),
        ) || differs(
            &self.tg_users,
            format_csv_i64s(&c.telegram.allowed_user_ids),
        ) || differs(&self.tg_member, member_val(&c.telegram.acts_for).to_owned())
            || differs(
                &self.slack_channels,
                format_csv_strings(&c.slack.allowed_channel_ids),
            )
            || differs(
                &self.slack_users,
                format_csv_strings(&c.slack.allowed_user_ids),
            )
            || differs(&self.slack_member, member_val(&c.slack.acts_for).to_owned())
            || differs(
                &self.discord_guilds,
                format_csv_strings(&c.discord.allowed_guild_ids),
            )
            || differs(
                &self.discord_channels,
                format_csv_strings(&c.discord.allowed_channel_ids),
            )
            || differs(
                &self.discord_users,
                format_csv_strings(&c.discord.allowed_user_ids),
            )
            || differs(
                &self.discord_member,
                member_val(&c.discord.acts_for).to_owned(),
            )
            || differs(&self.google_poll, c.google.poll_interval_secs.to_string())
            || differs(&self.github_repos, format_csv_strings(&c.github.repos))
            || differs(&self.github_poll, c.github.poll_interval_secs.to_string())
            || differs(&self.linear_teams, format_csv_strings(&c.linear.team_keys))
            || differs(&self.linear_poll, c.linear.poll_interval_secs.to_string())
    }

    /// Validates user-entered numeric IDs or poll intervals for `source` before saving.
    pub(super) fn validate_connector_inputs(
        &self,
        source: ExternalSource,
        app: &App,
    ) -> Result<(), String> {
        self.validate_connector_number_inputs(source, app)?;
        let check_member = |prefix: &str,
                            acts_for: Option<&ActsFor>,
                            slot: &Option<Entity<InputState>>|
         -> Result<(), String> {
            let member_selected = self.acts_for_member_draft.contains(prefix)
                || acts_for.is_some_and(|a| matches!(a, ActsFor::Member(_)));
            if member_selected {
                let empty = slot
                    .as_ref()
                    .is_none_or(|i| i.read(app).value().trim().is_empty());
                if empty {
                    return Err(text::ERR_EMPTY_FIELD.get().to_owned());
                }
            }
            Ok(())
        };
        match source {
            ExternalSource::Telegram => check_member(
                "tg",
                self.loaded_connectors
                    .as_ref()
                    .map(|c| &c.telegram.acts_for),
                &self.tg_member,
            )?,
            ExternalSource::Slack => check_member(
                "slack",
                self.loaded_connectors.as_ref().map(|c| &c.slack.acts_for),
                &self.slack_member,
            )?,
            ExternalSource::Discord => check_member(
                "discord",
                self.loaded_connectors.as_ref().map(|c| &c.discord.acts_for),
                &self.discord_member,
            )?,
            ExternalSource::Google
            | ExternalSource::GitHub
            | ExternalSource::Linear
            | ExternalSource::Composio => {}
        }
        Ok(())
    }

    /// Validates only the fields `collect_connector_inputs_for` would otherwise silently drop or
    /// reset (numeric Telegram IDs, poll intervals). Every connector mutation (Enable, a Google
    /// service pill, Save/Clear secret, Acts for, Default tracker) runs this first (DESK-20).
    pub(super) fn validate_connector_number_inputs(
        &self,
        source: ExternalSource,
        app: &App,
    ) -> Result<(), String> {
        let check_i64_csv = |slot: &Option<Entity<InputState>>| -> Result<(), String> {
            let Some(i) = slot else {
                return Ok(());
            };
            for tok in i.read(app).value().split([',', '\n']) {
                let t = tok.trim();
                if !t.is_empty() && t.parse::<i64>().is_err() {
                    return Err(text::ERR_INVALID_NUMERIC_IDS.get().to_owned());
                }
            }
            Ok(())
        };
        let check_poll = |slot: &Option<Entity<InputState>>| -> Result<(), String> {
            let Some(i) = slot else {
                return Ok(());
            };
            let raw = i.read(app).value();
            let trimmed = raw.trim();
            if !trimmed.is_empty() && trimmed.parse::<u64>().ok().is_none_or(|v| v == 0) {
                return Err(text::ERR_INVALID_POLL_SECS.get().to_owned());
            }
            Ok(())
        };
        match source {
            ExternalSource::Telegram => {
                check_i64_csv(&self.tg_chats)?;
                check_i64_csv(&self.tg_users)?;
            }
            ExternalSource::Google => check_poll(&self.google_poll)?,
            ExternalSource::GitHub => check_poll(&self.github_poll)?,
            ExternalSource::Linear => check_poll(&self.linear_poll)?,
            ExternalSource::Slack | ExternalSource::Discord | ExternalSource::Composio => {}
        }
        Ok(())
    }

    /// Snapshots editable non-secret inputs for a single connector `source` onto `base`,
    /// avoiding leaking unvalidated/half-edited drafts from other connector cards.
    pub(super) fn collect_connector_inputs_for(
        &self,
        base: &BotConnectorConfig,
        source: ExternalSource,
        cx: &App,
    ) -> BotConnectorConfig {
        let mut next = base.clone();
        match source {
            ExternalSource::Telegram => {
                if let Some(i) = &self.tg_chats {
                    next.telegram.allowed_chat_ids = parse_csv_i64s(&i.read(cx).value());
                }
                if let Some(i) = &self.tg_users {
                    next.telegram.allowed_user_ids = parse_csv_i64s(&i.read(cx).value());
                }
                if (matches!(next.telegram.acts_for, ActsFor::Member(_))
                    || self.acts_for_member_draft.contains("tg"))
                    && let Some(i) = &self.tg_member
                {
                    let m = i.read(cx).value().trim().to_owned();
                    if !m.is_empty() {
                        next.telegram.acts_for = ActsFor::Member(m);
                    }
                }
            }
            ExternalSource::Slack => {
                if let Some(i) = &self.slack_channels {
                    next.slack.allowed_channel_ids = parse_csv_strings(&i.read(cx).value());
                }
                if let Some(i) = &self.slack_users {
                    next.slack.allowed_user_ids = parse_csv_strings(&i.read(cx).value());
                }
                if (matches!(next.slack.acts_for, ActsFor::Member(_))
                    || self.acts_for_member_draft.contains("slack"))
                    && let Some(i) = &self.slack_member
                {
                    let m = i.read(cx).value().trim().to_owned();
                    if !m.is_empty() {
                        next.slack.acts_for = ActsFor::Member(m);
                    }
                }
            }
            ExternalSource::Discord => {
                if let Some(i) = &self.discord_guilds {
                    next.discord.allowed_guild_ids = parse_csv_strings(&i.read(cx).value());
                }
                if let Some(i) = &self.discord_channels {
                    next.discord.allowed_channel_ids = parse_csv_strings(&i.read(cx).value());
                }
                if let Some(i) = &self.discord_users {
                    next.discord.allowed_user_ids = parse_csv_strings(&i.read(cx).value());
                }
                if (matches!(next.discord.acts_for, ActsFor::Member(_))
                    || self.acts_for_member_draft.contains("discord"))
                    && let Some(i) = &self.discord_member
                {
                    let m = i.read(cx).value().trim().to_owned();
                    if !m.is_empty() {
                        next.discord.acts_for = ActsFor::Member(m);
                    }
                }
            }
            ExternalSource::Google => {
                if let Some(i) = &self.google_poll {
                    next.google.poll_interval_secs = parse_poll_secs(&i.read(cx).value());
                }
            }
            ExternalSource::GitHub => {
                if let Some(i) = &self.github_repos {
                    next.github.repos = parse_csv_strings(&i.read(cx).value());
                }
                if let Some(i) = &self.github_poll {
                    next.github.poll_interval_secs = parse_poll_secs(&i.read(cx).value());
                }
            }
            ExternalSource::Linear => {
                if let Some(i) = &self.linear_teams {
                    next.linear.team_keys = parse_csv_strings(&i.read(cx).value());
                }
                if let Some(i) = &self.linear_poll {
                    next.linear.poll_interval_secs = parse_poll_secs(&i.read(cx).value());
                }
            }
            ExternalSource::Composio => {}
        }
        next
    }

    /// Snapshots all editable non-secret connector inputs onto `base` so toggles preserve unsaved edits.
    #[cfg(test)]
    pub(super) fn collect_connector_inputs(
        &self,
        base: &BotConnectorConfig,
        cx: &App,
    ) -> BotConnectorConfig {
        let mut next = base.clone();
        if let Some(i) = &self.tg_chats {
            next.telegram.allowed_chat_ids = parse_csv_i64s(&i.read(cx).value());
        }
        if let Some(i) = &self.tg_users {
            next.telegram.allowed_user_ids = parse_csv_i64s(&i.read(cx).value());
        }
        if (matches!(next.telegram.acts_for, ActsFor::Member(_))
            || self.acts_for_member_draft.contains("tg"))
            && let Some(i) = &self.tg_member
        {
            let m = i.read(cx).value().trim().to_owned();
            if !m.is_empty() {
                next.telegram.acts_for = ActsFor::Member(m);
            }
        }
        if let Some(i) = &self.slack_channels {
            next.slack.allowed_channel_ids = parse_csv_strings(&i.read(cx).value());
        }
        if let Some(i) = &self.slack_users {
            next.slack.allowed_user_ids = parse_csv_strings(&i.read(cx).value());
        }
        if (matches!(next.slack.acts_for, ActsFor::Member(_))
            || self.acts_for_member_draft.contains("slack"))
            && let Some(i) = &self.slack_member
        {
            let m = i.read(cx).value().trim().to_owned();
            if !m.is_empty() {
                next.slack.acts_for = ActsFor::Member(m);
            }
        }
        if let Some(i) = &self.discord_guilds {
            next.discord.allowed_guild_ids = parse_csv_strings(&i.read(cx).value());
        }
        if let Some(i) = &self.discord_channels {
            next.discord.allowed_channel_ids = parse_csv_strings(&i.read(cx).value());
        }
        if let Some(i) = &self.discord_users {
            next.discord.allowed_user_ids = parse_csv_strings(&i.read(cx).value());
        }
        if (matches!(next.discord.acts_for, ActsFor::Member(_))
            || self.acts_for_member_draft.contains("discord"))
            && let Some(i) = &self.discord_member
        {
            let m = i.read(cx).value().trim().to_owned();
            if !m.is_empty() {
                next.discord.acts_for = ActsFor::Member(m);
            }
        }
        if let Some(i) = &self.google_poll {
            next.google.poll_interval_secs = parse_poll_secs(&i.read(cx).value());
        }
        if let Some(i) = &self.github_repos {
            next.github.repos = parse_csv_strings(&i.read(cx).value());
        }
        if let Some(i) = &self.github_poll {
            next.github.poll_interval_secs = parse_poll_secs(&i.read(cx).value());
        }
        if let Some(i) = &self.linear_teams {
            next.linear.team_keys = parse_csv_strings(&i.read(cx).value());
        }
        if let Some(i) = &self.linear_poll {
            next.linear.poll_interval_secs = parse_poll_secs(&i.read(cx).value());
        }
        next
    }
}

fn connector_has_secret_ref(c: &BotConnectorConfig, secret_ref: &str) -> bool {
    [
        c.telegram.secret_ref.as_deref(),
        c.slack.app_token_secret_ref.as_deref(),
        c.slack.bot_token_secret_ref.as_deref(),
        c.discord.bot_token_secret_ref.as_deref(),
        c.google.oauth_client_secret_ref.as_deref(),
        c.google.token_secret_ref.as_deref(),
        c.github.token_secret_ref.as_deref(),
        c.linear.api_key_secret_ref.as_deref(),
        c.composio.api_key_secret_ref.as_deref(),
    ]
    .into_iter()
    .flatten()
    .any(|r| r == secret_ref)
}

const MAX_GOOGLE_OAUTH_JSON_BYTES: usize = 1024 * 1024;

fn read_google_oauth_json_bounded(path: &std::path::Path) -> Result<String, String> {
    use std::io::Read as _;

    let max_u64 = u64::try_from(MAX_GOOGLE_OAUTH_JSON_BYTES).unwrap_or(u64::MAX);
    let too_large = || text::ERR_OAUTH_JSON_TOO_LARGE.get().to_owned();
    let len = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if len > max_u64 {
        return Err(too_large());
    }
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.take(max_u64.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > MAX_GOOGLE_OAUTH_JSON_BYTES {
        return Err(too_large());
    }
    String::from_utf8(bytes).map_err(|e| e.to_string())
}

fn parse_poll_secs(raw: &str) -> u64 {
    raw.trim()
        .parse::<u64>()
        .ok()
        .filter(|&v| v > 0)
        .unwrap_or(DEFAULT_CONNECTOR_POLL_INTERVAL_SECS)
}

fn health_badge_spec(state: ConnectorHealthState) -> (ui::BadgeTone, &'static str) {
    match state {
        ConnectorHealthState::Disabled => (ui::BadgeTone::Muted, text::HEALTH_DISABLED.get()),
        ConnectorHealthState::Disconnected => {
            (ui::BadgeTone::Neutral, text::HEALTH_DISCONNECTED.get())
        }
        ConnectorHealthState::Connecting => (ui::BadgeTone::Warning, text::HEALTH_CONNECTING.get()),
        ConnectorHealthState::Connected => (ui::BadgeTone::Success, text::HEALTH_CONNECTED.get()),
        ConnectorHealthState::Error => (ui::BadgeTone::Destructive, text::HEALTH_ERROR.get()),
    }
}

/// The GitHub/Linear "Default tracker bot" button says what a click does: assign this bot, or
/// unset it when it already is the default (the click passes `None`, DESK-20).
fn default_tracker_button_label(is_default: bool) -> &'static str {
    if is_default {
        misc_text::DEFAULT_TRACKER_UNSET.get()
    } else {
        text::DEFAULT_TRACKER_LABEL.get()
    }
}

/// `bot_id`'s access requests: the per-bot fetch first, then the cross-bot cache, deduped by
/// token, so the card is not empty while the per-bot fetch is still in flight (DESK-20).
pub(super) fn access_requests_for_bot(
    per_bot: &[BotAccessRequest],
    all: &[BotAccessRequest],
    bot_id: &BotId,
) -> Vec<BotAccessRequest> {
    let mut seen = std::collections::BTreeSet::new();
    per_bot
        .iter()
        .chain(all.iter())
        .filter(|r| &r.bot_id == bot_id)
        .filter(|r| seen.insert(r.token.clone()))
        .cloned()
        .collect()
}

#[derive(Clone, Copy)]
struct SecretRowSpec {
    id_prefix: &'static str,
    label: &'static str,
    configured: bool,
}

type ClearSecretCallback = Box<dyn Fn(&mut View, &mut Context<View>) + 'static>;

impl View {
    pub(super) fn clear_connector_inputs_on_bot_switch(&mut self, cx: &mut Context<Self>) {
        self.connectors.acts_for_member_draft.clear();
        self.connectors.loaded_connectors = None;
        let handle = self.window_handle;
        for slot in [
            &mut self.connectors.tg_token,
            &mut self.connectors.tg_chats,
            &mut self.connectors.tg_users,
            &mut self.connectors.tg_member,
            &mut self.connectors.slack_app_token,
            &mut self.connectors.slack_bot_token,
            &mut self.connectors.slack_channels,
            &mut self.connectors.slack_users,
            &mut self.connectors.slack_member,
            &mut self.connectors.discord_token,
            &mut self.connectors.discord_guilds,
            &mut self.connectors.discord_channels,
            &mut self.connectors.discord_users,
            &mut self.connectors.discord_member,
            &mut self.connectors.google_oauth_json,
            &mut self.connectors.google_poll,
            &mut self.connectors.github_token,
            &mut self.connectors.github_repos,
            &mut self.connectors.github_poll,
            &mut self.connectors.linear_api_key,
            &mut self.connectors.linear_teams,
            &mut self.connectors.linear_poll,
            &mut self.connectors.composio_api_key,
            &mut self.connectors.pairing_code_input,
        ] {
            clear_input_on_window(slot, handle, cx);
        }
        if self.connectors.pairing_code_input.is_none() {
            self.connectors.pairing_sub = None;
        }
    }

    pub(super) fn ensure_connector_inputs(
        &mut self,
        bot: &BotConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !cx.has_global::<gpui_component::Theme>() {
            return;
        }
        let mk_secret = |window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(text::SECRET_PLACEHOLDER.get())
                    .masked(true)
            })
        };
        let mk_plain = |ph: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(ph))
        };

        if self.connectors.tg_token.is_none() {
            self.connectors.tg_token = Some(mk_secret(window, cx));
            self.connectors.tg_chats =
                Some(mk_plain(text::TELEGRAM_CHATS_PLACEHOLDER.get(), window, cx));
            self.connectors.tg_users =
                Some(mk_plain(text::TELEGRAM_USERS_PLACEHOLDER.get(), window, cx));
            self.connectors.tg_member = Some(mk_plain(
                text::ACTS_FOR_MEMBER_PLACEHOLDER.get(),
                window,
                cx,
            ));
            self.connectors.slack_app_token = Some(mk_secret(window, cx));
            self.connectors.slack_bot_token = Some(mk_secret(window, cx));
            self.connectors.slack_channels =
                Some(mk_plain(text::ALLOWED_CHANNELS_LABEL.get(), window, cx));
            self.connectors.slack_users =
                Some(mk_plain(text::ALLOWED_USERS_LABEL.get(), window, cx));
            self.connectors.slack_member = Some(mk_plain(
                text::ACTS_FOR_MEMBER_PLACEHOLDER.get(),
                window,
                cx,
            ));
            self.connectors.discord_token = Some(mk_secret(window, cx));
            self.connectors.discord_guilds =
                Some(mk_plain(text::DISCORD_GUILDS_PLACEHOLDER.get(), window, cx));
            self.connectors.discord_channels =
                Some(mk_plain(text::ALLOWED_CHANNELS_LABEL.get(), window, cx));
            self.connectors.discord_users =
                Some(mk_plain(text::ALLOWED_USERS_LABEL.get(), window, cx));
            self.connectors.discord_member = Some(mk_plain(
                text::ACTS_FOR_MEMBER_PLACEHOLDER.get(),
                window,
                cx,
            ));
            self.connectors.google_oauth_json = Some(mk_secret(window, cx));
            self.connectors.google_poll =
                Some(mk_plain(text::POLL_INTERVAL_LABEL.get(), window, cx));
            self.connectors.github_token = Some(mk_secret(window, cx));
            self.connectors.github_repos =
                Some(mk_plain(text::GITHUB_REPOS_PLACEHOLDER.get(), window, cx));
            self.connectors.github_poll =
                Some(mk_plain(text::POLL_INTERVAL_LABEL.get(), window, cx));
            self.connectors.linear_api_key = Some(mk_secret(window, cx));
            self.connectors.linear_teams =
                Some(mk_plain(text::LINEAR_TEAMS_PLACEHOLDER.get(), window, cx));
            self.connectors.linear_poll =
                Some(mk_plain(text::POLL_INTERVAL_LABEL.get(), window, cx));
            self.connectors.composio_api_key = Some(mk_secret(window, cx));
            let pairing = mk_plain(text::PAIRING_CODE_PLACEHOLDER.get(), window, cx);
            self.connectors.pairing_sub = Some(cx.subscribe_in(
                &pairing,
                window,
                |this, inp, ev: &InputEvent, window, cx| {
                    if matches!(
                        ev,
                        InputEvent::PressEnter {
                            secondary: false,
                            shift: false,
                        }
                    ) && !crate::jump::entity_input_is_composing(inp, window, cx)
                    {
                        let code = inp.read(cx).value().to_string();
                        this.redeem_pairing_code(&code, Some(inp.clone()), cx);
                    }
                },
            ));
            self.connectors.pairing_code_input = Some(pairing);
            self.connectors.needs_sync_from_bot = true;
        }

        let switched_bot = self.connectors.synced_bot_id.as_ref() != Some(&bot.id);
        if switched_bot {
            for i in [
                &self.connectors.tg_token,
                &self.connectors.slack_app_token,
                &self.connectors.slack_bot_token,
                &self.connectors.discord_token,
                &self.connectors.google_oauth_json,
                &self.connectors.github_token,
                &self.connectors.linear_api_key,
                &self.connectors.composio_api_key,
                &self.connectors.pairing_code_input,
            ]
            .into_iter()
            .flatten()
            {
                i.update(cx, |s, cx| s.set_value(String::new(), window, cx));
            }
            self.connectors.synced_bot_id = Some(bot.id.clone());
            self.connectors.loaded_connectors = None;
            self.connectors.acts_for_member_draft.clear();
            self.connectors.needs_sync_from_bot = true;
        }

        if self.connectors.needs_sync_from_bot {
            self.connectors.needs_sync_from_bot = false;
            let force = std::mem::take(&mut self.connectors.force_sync_from_bot);
            if !switched_bot && !force && self.connectors.has_dirty_inputs(cx) {
                return;
            }
            let c = &bot.connectors;
            let set = |slot: &Option<Entity<InputState>>,
                       val: String,
                       window: &mut Window,
                       cx: &mut Context<Self>| {
                if let Some(i) = slot {
                    i.update(cx, |s, cx| s.set_value(val, window, cx));
                }
            };
            let member_val = |acts: &ActsFor| match acts {
                ActsFor::Member(id) => id.clone(),
                _ => String::new(),
            };
            set(
                &self.connectors.tg_chats,
                format_csv_i64s(&c.telegram.allowed_chat_ids),
                window,
                cx,
            );
            set(
                &self.connectors.tg_users,
                format_csv_i64s(&c.telegram.allowed_user_ids),
                window,
                cx,
            );
            set(
                &self.connectors.tg_member,
                member_val(&c.telegram.acts_for),
                window,
                cx,
            );
            set(
                &self.connectors.slack_channels,
                format_csv_strings(&c.slack.allowed_channel_ids),
                window,
                cx,
            );
            set(
                &self.connectors.slack_users,
                format_csv_strings(&c.slack.allowed_user_ids),
                window,
                cx,
            );
            set(
                &self.connectors.slack_member,
                member_val(&c.slack.acts_for),
                window,
                cx,
            );
            set(
                &self.connectors.discord_guilds,
                format_csv_strings(&c.discord.allowed_guild_ids),
                window,
                cx,
            );
            set(
                &self.connectors.discord_channels,
                format_csv_strings(&c.discord.allowed_channel_ids),
                window,
                cx,
            );
            set(
                &self.connectors.discord_users,
                format_csv_strings(&c.discord.allowed_user_ids),
                window,
                cx,
            );
            set(
                &self.connectors.discord_member,
                member_val(&c.discord.acts_for),
                window,
                cx,
            );
            set(
                &self.connectors.google_poll,
                c.google.poll_interval_secs.to_string(),
                window,
                cx,
            );
            set(
                &self.connectors.github_repos,
                format_csv_strings(&c.github.repos),
                window,
                cx,
            );
            set(
                &self.connectors.github_poll,
                c.github.poll_interval_secs.to_string(),
                window,
                cx,
            );
            set(
                &self.connectors.linear_teams,
                format_csv_strings(&c.linear.team_keys),
                window,
                cx,
            );
            set(
                &self.connectors.linear_poll,
                c.linear.poll_interval_secs.to_string(),
                window,
                cx,
            );
            self.connectors.loaded_connectors = Some(c.clone());
        }
    }

    fn collect_live_connector_inputs(
        &self,
        bot_id: &BotId,
        fallback: &BotConnectorConfig,
        source: ExternalSource,
        cx: &App,
    ) -> BotConnectorConfig {
        let base = self
            .bots
            .iter()
            .find(|b| &b.id == bot_id)
            .map_or(fallback, |b| &b.connectors);
        self.connectors
            .collect_connector_inputs_for(base, source, cx)
    }

    /// [`Self::collect_live_connector_inputs`] after checking the fields it would otherwise
    /// strip or reset; on invalid input it shows the error and returns `None` so the caller saves
    /// nothing (DESK-20).
    fn collect_valid_connector_inputs(
        &mut self,
        bot_id: &BotId,
        fallback: &BotConnectorConfig,
        source: ExternalSource,
        cx: &mut Context<Self>,
    ) -> Option<BotConnectorConfig> {
        if let Err(err) = self.connectors.validate_connector_number_inputs(source, cx) {
            self.error = Some(SharedString::from(err));
            self.notice = None;
            cx.notify();
            return None;
        }
        Some(self.collect_live_connector_inputs(bot_id, fallback, source, cx))
    }

    pub fn save_connectors_config(
        &mut self,
        bot_id: BotId,
        connectors: BotConnectorConfig,
        cx: &mut Context<Self>,
    ) {
        if self.connectors.busy {
            return;
        }
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        let composio_enabled = connectors.composio.enabled;
        self.connectors.busy = true;
        self.error = None;
        self.notice = None;
        self.connector_task = Some(cx.spawn(async move |this, cx| {
            let bot_id_bg = bot_id.clone();
            let res = cx
                .background_executor()
                .spawn(async move {
                    let resp = call_checked(
                        &rpc,
                        &BotRpcRequest::SetConnectorConfig {
                            bot_id: bot_id_bg.clone(),
                            connectors: Box::new(connectors),
                        },
                    )?;
                    let statuses = match call_checked(
                        &rpc,
                        &BotRpcRequest::ConnectorStatus {
                            bot_id: Some(bot_id_bg.clone()),
                        },
                    ) {
                        Ok(BotRpcResponse::ConnectorStatuses(s)) => Some(s),
                        _ => None,
                    };
                    let composio_conns = if composio_enabled {
                        match call_checked(
                            &rpc,
                            &BotRpcRequest::ListComposioConnections { bot_id: bot_id_bg },
                        ) {
                            Ok(BotRpcResponse::ComposioConnections(c)) => Some(c),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    Ok::<_, String>((resp, statuses, composio_conns))
                })
                .await;
            this.update(cx, |this, cx| {
                if this.host_gen != origin_host_gen || this.host != req_host {
                    return;
                }
                let same_bot = this.selected_bot_id.as_ref() == Some(&bot_id);
                if same_bot {
                    this.connectors.busy = false;
                }
                match res {
                    Ok((BotRpcResponse::Bot(updated), statuses, composio_conns)) => {
                        let saved_connectors = updated.connectors.clone();
                        if same_bot {
                            this.connectors.loaded_connectors = Some(saved_connectors);
                            this.connectors.needs_sync_from_bot = true;
                            this.connectors.acts_for_member_draft.clear();
                            if let Some(c) = composio_conns {
                                this.connectors.composio_connections = c;
                            } else if !updated.connectors.composio.enabled {
                                this.connectors.composio_connections.clear();
                            }
                            this.notice = Some(SharedString::from(text::CONNECTOR_SAVED.get()));
                        }
                        this.upsert_bot_config(*updated);
                        if let Some(st) = statuses {
                            this.sync_bot_connector_statuses(&bot_id, st);
                        }
                        this.emit_badge(cx);
                    }
                    Ok((_, statuses, composio_conns)) => {
                        if let Some(st) = statuses {
                            this.sync_bot_connector_statuses(&bot_id, st);
                        }
                        if same_bot {
                            if let Some(c) = composio_conns {
                                this.connectors.composio_connections = c;
                            }
                            this.notice = Some(SharedString::from(text::CONNECTOR_SAVED.get()));
                        }
                        this.emit_badge(cx);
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

    fn sync_bot_connector_statuses(&mut self, bot_id: &BotId, statuses: Vec<BotConnectorStatus>) {
        self.connectors
            .statuses_cache
            .insert(bot_id.clone(), statuses.clone());
        self.all_connector_statuses.retain(|s| &s.bot_id != bot_id);
        self.all_connector_statuses.extend(statuses.iter().cloned());
        if self.selected_bot_id.as_ref().is_none_or(|id| id == bot_id) {
            self.connectors.bot_statuses = statuses;
        }
    }

    pub fn save_connector_secret(
        &mut self,
        bot_id: BotId,
        secret_ref: String,
        value: &str,
        updated_connectors: BotConnectorConfig,
        clear_input: Option<Entity<InputState>>,
        cx: &mut Context<Self>,
    ) {
        if self.connectors.busy {
            return;
        }
        let trimmed = value.trim().to_owned();
        if trimmed.is_empty() {
            self.error = Some(SharedString::from(text::ERR_EMPTY_FIELD.get()));
            self.notice = None;
            cx.notify();
            return;
        }
        // Only roll back DeleteSecret if this ref did NOT already exist on the bot, so failed
        // rotation never destroys a pre-existing working secret (`BOTS-12`).
        let secret_existed = self
            .bots
            .iter()
            .find(|b| b.id == bot_id)
            .is_some_and(|b| connector_has_secret_ref(&b.connectors, &secret_ref));
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        self.connectors.busy = true;
        self.error = None;
        self.notice = None;
        self.connector_task = Some(cx.spawn(async move |this, cx| {
            let bot_id_bg = bot_id.clone();
            let res = cx
                .background_executor()
                .spawn(async move {
                    call_checked(
                        &rpc,
                        &BotRpcRequest::SetSecret {
                            secret_ref: secret_ref.clone(),
                            value: trimmed,
                        },
                    )?;
                    let resp = match call_checked(
                        &rpc,
                        &BotRpcRequest::SetConnectorConfig {
                            bot_id: bot_id_bg.clone(),
                            connectors: Box::new(updated_connectors),
                        },
                    ) {
                        Ok(resp) => resp,
                        Err(err) => {
                            if !secret_existed {
                                drop(rpc(&BotRpcRequest::DeleteSecret { secret_ref }));
                                return Err(text::ROLLBACK_NOTICE.format(&[("err", &err)]));
                            }
                            return Err(err);
                        }
                    };
                    let statuses = match call_checked(
                        &rpc,
                        &BotRpcRequest::ConnectorStatus {
                            bot_id: Some(bot_id_bg),
                        },
                    ) {
                        Ok(BotRpcResponse::ConnectorStatuses(s)) => Some(s),
                        _ => None,
                    };
                    Ok::<_, String>((resp, statuses))
                })
                .await;
            this.update(cx, |this, cx| {
                if this.host_gen != origin_host_gen || this.host != req_host {
                    return;
                }
                let same_bot = this.selected_bot_id.as_ref() == Some(&bot_id);
                if same_bot {
                    this.connectors.busy = false;
                }
                match res {
                    Ok((BotRpcResponse::Bot(updated), statuses)) => {
                        let saved_connectors = updated.connectors.clone();
                        this.upsert_bot_config(*updated);
                        if let Some(st) = statuses {
                            this.sync_bot_connector_statuses(&bot_id, st);
                        }
                        if same_bot {
                            this.connectors.loaded_connectors = Some(saved_connectors);
                            this.connectors.needs_sync_from_bot = true;
                            if let Some(inp) = clear_input {
                                let mut slot = Some(inp);
                                clear_input_on_window(&mut slot, this.window_handle, cx);
                            }
                            this.notice = Some(SharedString::from(text::SECRET_SAVED.get()));
                        }
                        this.emit_badge(cx);
                    }
                    Ok((_, statuses)) => {
                        if let Some(st) = statuses {
                            this.sync_bot_connector_statuses(&bot_id, st);
                        }
                        if same_bot {
                            if let Some(inp) = clear_input {
                                let mut slot = Some(inp);
                                clear_input_on_window(&mut slot, this.window_handle, cx);
                            }
                            this.notice = Some(SharedString::from(text::SECRET_SAVED.get()));
                        }
                        this.emit_badge(cx);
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

    pub fn delete_connector_secret(
        &mut self,
        bot_id: BotId,
        secret_ref: String,
        updated_connectors: BotConnectorConfig,
        cx: &mut Context<Self>,
    ) {
        if self.connectors.busy {
            return;
        }
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        self.connectors.busy = true;
        self.error = None;
        self.notice = None;
        self.connector_task = Some(cx.spawn(async move |this, cx| {
            let bot_id_bg = bot_id.clone();
            let res = cx
                .background_executor()
                .spawn(async move {
                    // Clear the secret reference from bot config FIRST so a failed config write
                    // never leaves a dangling secret_ref pointing to a deleted secret (`BOTS-12`).
                    let resp = call_checked(
                        &rpc,
                        &BotRpcRequest::SetConnectorConfig {
                            bot_id: bot_id_bg.clone(),
                            connectors: Box::new(updated_connectors),
                        },
                    )?;
                    drop(rpc(&BotRpcRequest::DeleteSecret { secret_ref }));
                    let statuses = match call_checked(
                        &rpc,
                        &BotRpcRequest::ConnectorStatus {
                            bot_id: Some(bot_id_bg),
                        },
                    ) {
                        Ok(BotRpcResponse::ConnectorStatuses(s)) => Some(s),
                        _ => None,
                    };
                    Ok::<_, String>((resp, statuses))
                })
                .await;
            this.update(cx, |this, cx| {
                if this.host_gen != origin_host_gen || this.host != req_host {
                    return;
                }
                let same_bot = this.selected_bot_id.as_ref() == Some(&bot_id);
                if same_bot {
                    this.connectors.busy = false;
                }
                match res {
                    Ok((BotRpcResponse::Bot(updated), statuses)) => {
                        let saved_connectors = updated.connectors.clone();
                        this.upsert_bot_config(*updated);
                        if let Some(st) = statuses {
                            this.sync_bot_connector_statuses(&bot_id, st);
                        }
                        if same_bot {
                            this.connectors.loaded_connectors = Some(saved_connectors);
                            this.connectors.needs_sync_from_bot = true;
                            this.notice = Some(SharedString::from(text::SECRET_DELETED.get()));
                        }
                        this.emit_badge(cx);
                    }
                    Ok((_, statuses)) => {
                        if let Some(st) = statuses {
                            this.sync_bot_connector_statuses(&bot_id, st);
                        }
                        if same_bot {
                            this.notice = Some(SharedString::from(text::SECRET_DELETED.get()));
                        }
                        this.emit_badge(cx);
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

    pub fn reload_connectors(&mut self, bot_id: BotId, cx: &mut Context<Self>) {
        if self.connectors.busy {
            return;
        }
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        self.connectors.busy = true;
        self.error = None;
        self.notice = None;
        self.connector_task = Some(cx.spawn(async move |this, cx| {
            let bot_id_bg = bot_id.clone();
            let res = cx
                .background_executor()
                .spawn(async move {
                    call_checked(
                        &rpc,
                        &BotRpcRequest::ReloadConnectors {
                            bot_id: Some(bot_id_bg.clone()),
                        },
                    )?;
                    call_checked(
                        &rpc,
                        &BotRpcRequest::ConnectorStatus {
                            bot_id: Some(bot_id_bg),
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
                    this.connectors.busy = false;
                }
                match res {
                    Ok(BotRpcResponse::ConnectorStatuses(list)) => {
                        this.sync_bot_connector_statuses(&bot_id, list);
                        this.emit_badge(cx);
                        if same_bot {
                            this.notice = Some(SharedString::from(text::CONNECTOR_RELOADED.get()));
                        }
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

    pub fn trigger_sync_now(
        &mut self,
        bot_id: BotId,
        source: Option<ExternalSource>,
        cx: &mut Context<Self>,
    ) {
        if self.connectors.busy {
            return;
        }
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        let req_bot = bot_id.clone();
        self.connectors.busy = true;
        self.error = None;
        self.notice = None;
        self.connector_task = Some(cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    call_checked(&rpc, &BotRpcRequest::TriggerSyncNow { bot_id, source })
                })
                .await;
            this.update(cx, |this, cx| {
                if this.host_gen != origin_host_gen || this.host != req_host {
                    return;
                }
                let same_bot = this.selected_bot_id.as_ref() == Some(&req_bot);
                if same_bot {
                    this.connectors.busy = false;
                    match res {
                        Ok(_) => {
                            this.notice = Some(SharedString::from(text::SYNC_TRIGGERED.get()));
                        }
                        Err(err) => {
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

    pub fn test_connector(
        &mut self,
        bot_id: BotId,
        source: ExternalSource,
        cx: &mut Context<Self>,
    ) {
        if self.connectors.busy {
            return;
        }
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        let req_bot = bot_id.clone();
        self.connectors.busy = true;
        self.error = None;
        self.notice = None;
        self.connector_task = Some(cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    call_checked(&rpc, &BotRpcRequest::TestConnector { bot_id, source })
                })
                .await;
            this.update(cx, |this, cx| {
                if this.host_gen != origin_host_gen || this.host != req_host {
                    return;
                }
                let same_bot = this.selected_bot_id.as_ref() == Some(&req_bot);
                if same_bot {
                    this.connectors.busy = false;
                    match res {
                        Ok(BotRpcResponse::ConnectorTest(result)) => {
                            let detail = match result.account_label {
                                Some(acct) if !acct.is_empty() => {
                                    format!("{acct} ({})", result.detail)
                                }
                                _ => result.detail,
                            };
                            if result.ok {
                                this.notice = Some(SharedString::from(
                                    text::TEST_CONNECTOR_OK.format(&[("detail", &detail)]),
                                ));
                            } else {
                                this.error = Some(SharedString::from(
                                    text::TEST_CONNECTOR_FAIL.format(&[("detail", &detail)]),
                                ));
                            }
                        }
                        Ok(_) => {
                            this.error = Some(SharedString::from(unexpected_response_error()));
                        }
                        Err(err) => {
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

    pub fn start_google_oauth(&mut self, bot_id: BotId, cx: &mut Context<Self>) {
        if self.connectors.busy {
            return;
        }
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        let req_bot = bot_id.clone();
        self.connectors.busy = true;
        self.error = None;
        self.connector_task = Some(cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(
                    async move { call_checked(&rpc, &BotRpcRequest::StartGoogleOAuth { bot_id }) },
                )
                .await;
            this.update(cx, |this, cx| {
                if this.host_gen != origin_host_gen || this.host != req_host {
                    return;
                }
                let same_bot = this.selected_bot_id.as_ref() == Some(&req_bot);
                if same_bot {
                    this.connectors.busy = false;
                    match res {
                        Ok(BotRpcResponse::GoogleOAuthStarted { auth_url, .. }) => {
                            if let Some(clean) = super::sanitize_http_url(&auth_url) {
                                cx.open_url(&clean);
                                this.notice =
                                    Some(SharedString::from(text::GOOGLE_OAUTH_OPENED.get()));
                            } else {
                                this.error =
                                    Some(SharedString::from(text::ERR_INVALID_OAUTH_URL.get()));
                            }
                        }
                        Ok(_) => {
                            this.error = Some(SharedString::from(unexpected_response_error()));
                        }
                        Err(err) => {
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

    fn pick_google_oauth_json(
        &mut self,
        bot_id: BotId,
        fallback_c: BotConnectorConfig,
        cx: &mut Context<Self>,
    ) {
        if self.connectors.busy {
            return;
        }
        let chosen = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(text::GOOGLE_OAUTH_JSON_LABEL.get().into()),
        });
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        self.connectors.busy = true;
        self.error = None;
        self.notice = None;
        self.oauth_file_task = Some(cx.spawn(async move |this, cx| {
            let picked_path = match chosen.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            let Some(path) = picked_path else {
                this.update(cx, |this, cx| {
                    if this.host_gen == origin_host_gen
                        && this.host == req_host
                        && this.selected_bot_id.as_ref() == Some(&bot_id)
                    {
                        this.connectors.busy = false;
                        cx.notify();
                    }
                })
                .ok();
                return;
            };
            // Re-read LIVE bot config after file picker closes so concurrent edits aren't clobbered.
            let prepared = this
                .update(cx, |this, cx| {
                    if this.host_gen != origin_host_gen
                        || this.host != req_host
                        || this.selected_bot_id.as_ref() != Some(&bot_id)
                    {
                        return None;
                    }
                    let live_base = this
                        .bots
                        .iter()
                        .find(|b| b.id == bot_id)
                        .map_or(fallback_c, |b| b.connectors.clone());
                    let mut next_c = this.connectors.collect_connector_inputs_for(
                        &live_base,
                        ExternalSource::Google,
                        cx,
                    );
                    let secret_existed = next_c.google.oauth_client_secret_ref.is_some();
                    let sref = next_c
                        .google
                        .oauth_client_secret_ref
                        .clone()
                        .unwrap_or_else(|| connector_secret_ref(bot_id.as_str(), "google-oauth"));
                    next_c.google.oauth_client_secret_ref = Some(sref.clone());
                    Some((next_c, sref, secret_existed))
                })
                .ok()
                .flatten();
            let Some((next_c, sref, secret_existed)) = prepared else {
                return;
            };
            let bot_id_bg = bot_id.clone();
            let res = cx
                .background_executor()
                .spawn(async move {
                    let content = read_google_oauth_json_bounded(&path)?;
                    call_checked(
                        &rpc,
                        &BotRpcRequest::SetSecret {
                            secret_ref: sref.clone(),
                            value: content,
                        },
                    )?;
                    let resp = match call_checked(
                        &rpc,
                        &BotRpcRequest::SetConnectorConfig {
                            bot_id: bot_id_bg.clone(),
                            connectors: Box::new(next_c),
                        },
                    ) {
                        Ok(r) => r,
                        Err(err) => {
                            if !secret_existed {
                                drop(rpc(&BotRpcRequest::DeleteSecret { secret_ref: sref }));
                                return Err(text::ROLLBACK_NOTICE.format(&[("err", &err)]));
                            }
                            return Err(err);
                        }
                    };
                    let statuses = match call_checked(
                        &rpc,
                        &BotRpcRequest::ConnectorStatus {
                            bot_id: Some(bot_id_bg),
                        },
                    ) {
                        Ok(BotRpcResponse::ConnectorStatuses(s)) => Some(s),
                        _ => None,
                    };
                    Ok::<_, String>((resp, statuses))
                })
                .await;
            this.update(cx, |this, cx| {
                if this.host_gen != origin_host_gen || this.host != req_host {
                    return;
                }
                let same_bot = this.selected_bot_id.as_ref() == Some(&bot_id);
                if same_bot {
                    this.connectors.busy = false;
                }
                match res {
                    Ok((BotRpcResponse::Bot(updated), statuses)) => {
                        let saved_connectors = updated.connectors.clone();
                        this.upsert_bot_config(*updated);
                        if let Some(st) = statuses {
                            this.sync_bot_connector_statuses(&bot_id, st);
                        }
                        if same_bot {
                            this.connectors.loaded_connectors = Some(saved_connectors);
                            this.connectors.needs_sync_from_bot = true;
                            this.notice = Some(SharedString::from(text::SECRET_SAVED.get()));
                        }
                        this.emit_badge(cx);
                    }
                    Ok((_, statuses)) => {
                        if let Some(st) = statuses {
                            this.sync_bot_connector_statuses(&bot_id, st);
                        }
                        if same_bot {
                            this.notice = Some(SharedString::from(text::SECRET_SAVED.get()));
                        }
                        this.emit_badge(cx);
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

    pub fn set_default_tracker_bot(
        &mut self,
        source: ExternalSource,
        bot_id: Option<BotId>,
        cx: &mut Context<Self>,
    ) {
        if self.connectors.busy {
            return;
        }
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        self.connectors.busy = true;
        self.error = None;
        self.notice = None;
        self.connector_task = Some(cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    call_checked(
                        &rpc,
                        &BotRpcRequest::SetDefaultTrackerBot { source, bot_id },
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                if this.host_gen != origin_host_gen || this.host != req_host {
                    return;
                }
                this.connectors.busy = false;
                match res {
                    Ok(BotRpcResponse::DefaultTrackerBots(defaults)) => {
                        this.connectors.default_tracker_bots = defaults;
                        this.notice = Some(SharedString::from(text::SAVED.get()));
                    }
                    Ok(_) => {
                        this.notice = Some(SharedString::from(text::SAVED.get()));
                    }
                    Err(err) => this.error = Some(SharedString::from(err)),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    pub fn refresh_composio_connections(&mut self, bot_id: BotId, cx: &mut Context<Self>) {
        if self.connectors.busy {
            return;
        }
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        let req_bot = bot_id.clone();
        self.connectors.busy = true;
        self.error = None;
        self.notice = None;
        self.connector_task = Some(cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    call_checked(&rpc, &BotRpcRequest::ListComposioConnections { bot_id })
                })
                .await;
            this.update(cx, |this, cx| {
                if this.host_gen != origin_host_gen || this.host != req_host {
                    return;
                }
                let same_bot = this.selected_bot_id.as_ref() == Some(&req_bot);
                if same_bot {
                    this.connectors.busy = false;
                    match res {
                        Ok(BotRpcResponse::ComposioConnections(list)) => {
                            this.connectors.composio_connections = list;
                        }
                        Ok(_) => {
                            this.error = Some(SharedString::from(unexpected_response_error()));
                        }
                        Err(err) => this.error = Some(SharedString::from(err)),
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    pub fn start_composio_connect(
        &mut self,
        bot_id: BotId,
        app_id: String,
        cx: &mut Context<Self>,
    ) {
        if self.connectors.busy {
            return;
        }
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        let req_bot = bot_id.clone();
        self.connectors.busy = true;
        self.error = None;
        self.notice = None;
        self.connector_task = Some(cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    call_checked(
                        &rpc,
                        &BotRpcRequest::StartComposioConnect { bot_id, app_id },
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                if this.host_gen != origin_host_gen || this.host != req_host {
                    return;
                }
                let same_bot = this.selected_bot_id.as_ref() == Some(&req_bot);
                if same_bot {
                    this.connectors.busy = false;
                    match res {
                        Ok(BotRpcResponse::ComposioConnectStarted { redirect_url, .. }) => {
                            if let Some(clean) = super::sanitize_http_url(&redirect_url) {
                                cx.open_url(&clean);
                                this.notice =
                                    Some(SharedString::from(text::COMPOSIO_OAUTH_OPENED.get()));
                            } else {
                                this.error =
                                    Some(SharedString::from(text::ERR_INVALID_OAUTH_URL.get()));
                            }
                        }
                        Ok(_) => {
                            this.error = Some(SharedString::from(unexpected_response_error()));
                        }
                        Err(err) => this.error = Some(SharedString::from(err)),
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    pub fn disconnect_composio_account(
        &mut self,
        bot_id: BotId,
        connection_id: String,
        cx: &mut Context<Self>,
    ) {
        if self.connectors.busy {
            return;
        }
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        let req_bot = bot_id.clone();
        self.connectors.busy = true;
        self.error = None;
        self.notice = None;
        self.connector_task = Some(cx.spawn(async move |this, cx| {
            let cid = connection_id.clone();
            let res = cx
                .background_executor()
                .spawn(async move {
                    expect_ok(
                        &rpc,
                        &BotRpcRequest::DisconnectComposioAccount {
                            bot_id,
                            connection_id: cid,
                        },
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                if this.host_gen != origin_host_gen || this.host != req_host {
                    return;
                }
                let same_bot = this.selected_bot_id.as_ref() == Some(&req_bot);
                if same_bot {
                    this.connectors.busy = false;
                    match res {
                        Ok(()) => {
                            this.connectors
                                .composio_connections
                                .retain(|c| c.id != connection_id);
                            this.notice = Some(SharedString::from(text::SAVED.get()));
                        }
                        Err(err) => this.error = Some(SharedString::from(err)),
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }
}

fn is_bot_not_found_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("bot not found") || lower.contains("unknown bot")
}

enum GetBotRefresh {
    Found(Box<BotConfig>),
    NotFound(BotId),
    Unavailable,
}

impl View {
    fn evict_deleted_bot(&mut self, missing_id: &BotId) {
        self.bots.retain(|b| &b.id != missing_id);
        self.connectors.access_requests_cache.remove(missing_id);
        self.all_access_requests.retain(|r| &r.bot_id != missing_id);
        if self.selected_bot_id.as_ref() == Some(missing_id) {
            self.selected_bot_id = self.bots.first().map(|b| b.id.clone());
            self.connectors.bot_access_requests.clear();
            self.connectors.loaded_connectors = None;
            self.connectors.needs_sync_from_bot = true;
        }
    }

    pub fn copy_slack_manifest(&mut self, bot_name: &str, cx: &mut Context<Self>) {
        let yaml = generate_slack_socket_mode_manifest(bot_name);
        cx.write_to_clipboard(ClipboardItem::new_string(yaml));
        self.notice = Some(SharedString::from(text::SLACK_MANIFEST_COPIED.get()));
        cx.notify();
    }

    pub fn decide_access_request(&mut self, token: String, approve: bool, cx: &mut Context<Self>) {
        if self.connectors.busy {
            return;
        }
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        self.connectors.busy = true;
        self.error = None;
        self.notice = None;
        self.connector_task = Some(cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let resp =
                        call_checked(&rpc, &BotRpcRequest::DecideAccessRequest { token, approve })?;
                    let updated_bot = if approve
                        && let BotRpcResponse::AccessRequestDecided(ref decided) = resp
                    {
                        match call_checked(
                            &rpc,
                            &BotRpcRequest::GetBot {
                                bot_id: decided.bot_id.clone(),
                            },
                        ) {
                            Ok(BotRpcResponse::Bot(bot)) => GetBotRefresh::Found(bot),
                            Err(err) if is_bot_not_found_error(&err) => {
                                GetBotRefresh::NotFound(decided.bot_id.clone())
                            }
                            _ => GetBotRefresh::Unavailable,
                        }
                    } else {
                        GetBotRefresh::Unavailable
                    };
                    Ok::<_, String>((resp, updated_bot))
                })
                .await;
            this.update(cx, |this, cx| {
                if this.host_gen != origin_host_gen || this.host != req_host {
                    return;
                }
                this.connectors.busy = false;
                match res {
                    Ok((BotRpcResponse::AccessRequestDecided(decided), updated_bot)) => {
                        for list in [
                            &mut this.connectors.bot_access_requests,
                            &mut this.all_access_requests,
                        ] {
                            if let Some(slot) = list.iter_mut().find(|r| r.token == decided.token) {
                                *slot = decided.clone();
                            }
                        }
                        if let Some(cached) = this
                            .connectors
                            .access_requests_cache
                            .get_mut(&decided.bot_id)
                            && let Some(slot) = cached.iter_mut().find(|r| r.token == decided.token)
                        {
                            *slot = decided.clone();
                        }
                        match updated_bot {
                            GetBotRefresh::Found(updated) => {
                                if this.selected_bot_id.as_ref() == Some(&updated.id) {
                                    let was_clean = !this.connectors.has_dirty_inputs(cx);
                                    this.connectors.loaded_connectors =
                                        Some(updated.connectors.clone());
                                    if was_clean {
                                        this.connectors.force_sync_from_bot = true;
                                    }
                                    this.connectors.needs_sync_from_bot = true;
                                }
                                this.upsert_bot_config(*updated);
                            }
                            GetBotRefresh::NotFound(missing_id) => {
                                this.evict_deleted_bot(&missing_id);
                            }
                            GetBotRefresh::Unavailable => {}
                        }
                        this.emit_badge(cx);
                    }
                    Ok(_) => {
                        this.error = Some(SharedString::from(unexpected_response_error()));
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

    pub fn redeem_pairing_code(
        &mut self,
        code: &str,
        clear_input: Option<Entity<InputState>>,
        cx: &mut Context<Self>,
    ) {
        if self.connectors.busy {
            return;
        }
        let trimmed = code.trim().to_owned();
        if trimmed.is_empty() {
            self.error = Some(SharedString::from(text::ERR_EMPTY_FIELD.get()));
            self.notice = None;
            cx.notify();
            return;
        }
        let rpc = self.rpc.clone();
        let req_host = self.host.clone();
        let origin_host_gen = self.host_gen;
        let fallback_bot_id = self.selected_bot_id.clone();
        self.connectors.busy = true;
        self.error = None;
        self.notice = None;
        self.connector_task = Some(cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let resp =
                        call_checked(&rpc, &BotRpcRequest::RedeemPairingCode { code: trimmed })?;
                    let target_bot_id = match &resp {
                        BotRpcResponse::AccessRequestDecided(decided) => {
                            Some(decided.bot_id.clone())
                        }
                        _ => fallback_bot_id,
                    };
                    let updated_bot = match target_bot_id {
                        Some(bot_id) => match call_checked(
                            &rpc,
                            &BotRpcRequest::GetBot {
                                bot_id: bot_id.clone(),
                            },
                        ) {
                            Ok(BotRpcResponse::Bot(bot)) => GetBotRefresh::Found(bot),
                            Err(err) if is_bot_not_found_error(&err) => {
                                GetBotRefresh::NotFound(bot_id)
                            }
                            _ => GetBotRefresh::Unavailable,
                        },
                        None => GetBotRefresh::Unavailable,
                    };
                    let all_req = match call_checked(
                        &rpc,
                        &BotRpcRequest::ListAccessRequests { bot_id: None },
                    ) {
                        Ok(BotRpcResponse::AccessRequests(list)) => Some(list),
                        _ => None,
                    };
                    Ok::<_, String>((resp, updated_bot, all_req))
                })
                .await;
            this.update(cx, |this, cx| {
                if this.host_gen != origin_host_gen || this.host != req_host {
                    return;
                }
                this.connectors.busy = false;
                match res {
                    Ok((BotRpcResponse::AccessRequestDecided(decided), updated_bot, all_req)) => {
                        if let Some(inp) = clear_input {
                            let mut slot = Some(inp);
                            clear_input_on_window(&mut slot, this.window_handle, cx);
                        }
                        if let Some(slot) = this
                            .all_access_requests
                            .iter_mut()
                            .find(|r| r.token == decided.token)
                        {
                            *slot = decided.clone();
                        } else {
                            this.all_access_requests.push(decided.clone());
                        }
                        if let Some(cached) = this
                            .connectors
                            .access_requests_cache
                            .get_mut(&decided.bot_id)
                        {
                            if let Some(slot) = cached.iter_mut().find(|r| r.token == decided.token)
                            {
                                *slot = decided.clone();
                            } else {
                                cached.push(decided.clone());
                            }
                        }
                        if this.selected_bot_id.as_ref() == Some(&decided.bot_id) {
                            if let Some(slot) = this
                                .connectors
                                .bot_access_requests
                                .iter_mut()
                                .find(|r| r.token == decided.token)
                            {
                                *slot = decided;
                            } else {
                                this.connectors.bot_access_requests.push(decided);
                            }
                        }
                        if let Some(all) = all_req {
                            this.all_access_requests.clone_from(&all);
                            // Write through per-bot access_requests_cache for every cached bot.
                            let cached_bots: Vec<BotId> = this
                                .connectors
                                .access_requests_cache
                                .keys()
                                .cloned()
                                .collect();
                            for bid in cached_bots {
                                let filtered: Vec<_> =
                                    all.iter().filter(|r| r.bot_id == bid).cloned().collect();
                                this.connectors.access_requests_cache.insert(bid, filtered);
                            }
                            if let Some(bid) = &this.selected_bot_id {
                                let filtered: Vec<_> =
                                    all.into_iter().filter(|r| &r.bot_id == bid).collect();
                                this.connectors
                                    .access_requests_cache
                                    .insert(bid.clone(), filtered.clone());
                                this.connectors.bot_access_requests = filtered;
                            }
                        }
                        match updated_bot {
                            GetBotRefresh::Found(updated) => {
                                if this.selected_bot_id.as_ref() == Some(&updated.id) {
                                    let was_clean = !this.connectors.has_dirty_inputs(cx);
                                    this.connectors.loaded_connectors =
                                        Some(updated.connectors.clone());
                                    if was_clean {
                                        this.connectors.force_sync_from_bot = true;
                                    }
                                    this.connectors.needs_sync_from_bot = true;
                                }
                                this.upsert_bot_config(*updated);
                            }
                            GetBotRefresh::NotFound(missing_id) => {
                                this.evict_deleted_bot(&missing_id);
                            }
                            GetBotRefresh::Unavailable => {}
                        }
                        this.emit_badge(cx);
                        this.notice = Some(SharedString::from(text::SAVED.get()));
                    }
                    Ok((_, _, _)) => {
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

    fn status_for(
        &self,
        source: ExternalSource,
        enabled: bool,
    ) -> (ConnectorHealthState, Option<&BotConnectorStatus>) {
        if let Some(st) = self.connectors.bot_statuses.iter().find(|s| {
            s.source == source
                && self
                    .selected_bot_id
                    .as_ref()
                    .is_none_or(|id| &s.bot_id == id)
        }) {
            (st.state, Some(st))
        } else if enabled {
            (ConnectorHealthState::Disconnected, None)
        } else {
            (ConnectorHealthState::Disabled, None)
        }
    }

    fn render_connector_status_meta(
        status: Option<&BotConnectorStatus>,
        p: &ui::Palette,
    ) -> Option<gpui::Div> {
        let st = status?;
        let mut lines = div().flex().flex_col().gap_1();
        let mut has_any = false;
        let mut meta_row = div().flex().flex_wrap().items_center().gap_1p5();
        if let Some(acct) = &st.account_label
            && !acct.trim().is_empty()
        {
            has_any = true;
            meta_row = meta_row.child(ui::badge(
                p,
                ui::BadgeTone::Neutral,
                text::CONNECTOR_ACCOUNT_LABEL.format(&[("name", acct)]),
            ));
        }
        if let Some(ms) = st.last_sync_ms
            && ms > 0
        {
            has_any = true;
            let secs = i64::try_from(ms / 1000).unwrap_or(i64::MAX);
            let ts = crate::local_time::format_timestamp(secs).unwrap_or_else(|| secs.to_string());
            meta_row = meta_row.child(ui::badge(
                p,
                ui::BadgeTone::Muted,
                text::LAST_SYNC_LABEL.format(&[("ts", &ts)]),
            ));
        }
        if has_any {
            lines = lines.child(meta_row);
        }
        if let Some(err) = &st.last_error {
            has_any = true;
            let localized = crate::i18n::cached_notice(err);
            let formatted = match st.error_category {
                Some(BotErrorCategory::SignedOut) => {
                    format!("{} — {localized}", hm::CONN_RECONNECT_HINT.get())
                }
                Some(cat) => format!("[{}] {localized}", cat.as_str()),
                None => localized,
            };
            lines = lines.child(ui::error_banner(p, formatted));
        } else if st.error_category == Some(BotErrorCategory::SignedOut) {
            has_any = true;
            lines = lines.child(ui::error_banner(p, hm::CONN_RECONNECT_HINT.get()));
        }
        has_any.then_some(lines)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "shared ActsFor segmented control + draft member editor across Telegram, Slack, and Discord cards"
    )]
    fn render_acts_for_control(
        p: &ui::Palette,
        prefix: &'static str,
        current: &ActsFor,
        member_draft: bool,
        member_input: Option<&Entity<InputState>>,
        busy: bool,
        on_pick: impl Fn(&mut View, ActsFor, &mut Context<View>) + Clone + 'static,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let is_member = matches!(current, ActsFor::Member(_)) || member_draft;
        let choices = [
            (
                "owner",
                text::ACTS_FOR_OWNER.get(),
                ActsFor::Owner,
                !is_member && matches!(current, ActsFor::Owner),
            ),
            (
                "anyone",
                text::ACTS_FOR_ANYONE.get(),
                ActsFor::Anyone,
                !is_member && matches!(current, ActsFor::Anyone),
            ),
        ];
        let member_btn_cb = on_pick.clone();
        let member_in_clone = member_input.cloned();
        let member_in_apply = member_input.cloned();
        div()
            .flex()
            .flex_col()
            .gap_1p5()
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
                            .text_color(p.muted_foreground)
                            .child(text::ACTS_FOR_LABEL.get()),
                    )
                    .child({
                        let entity_choice = cx.entity();
                        let entity_member = cx.entity();
                        ui::segmented_control(
                            p,
                            choices
                                .into_iter()
                                .map(move |(suffix, label, val, active)| {
                                    let cb = on_pick.clone();
                                    let ent = entity_choice.clone();
                                    let id = format!("bots-{prefix}-acts-{suffix}");
                                    let sel = id.clone();
                                    ui::segment(p, SharedString::from(id), label, active)
                                        .debug_selector(move || sel.clone())
                                        .disabled(busy)
                                        .on_click(move |_, _, cx| {
                                            ent.update(cx, |this, cx| {
                                                this.connectors
                                                    .acts_for_member_draft
                                                    .remove(prefix);
                                                cb(this, val.clone(), cx);
                                            });
                                        })
                                })
                                .chain(std::iter::once({
                                    let id = format!("bots-{prefix}-acts-member");
                                    let sel = id.clone();
                                    ui::segment(
                                        p,
                                        SharedString::from(id),
                                        text::ACTS_FOR_MEMBER.get(),
                                        is_member,
                                    )
                                    .debug_selector(move || sel.clone())
                                    .disabled(busy)
                                    .on_click(
                                        move |_, window, cx| {
                                            // Selecting Member opens the member ID input in draft
                                            // mode instead of immediately persisting a placeholder
                                            // `ActsFor::Member("member")` (`BOTS-13`).
                                            entity_member.update(cx, |this, cx| {
                                                if !is_member {
                                                    this.connectors
                                                        .acts_for_member_draft
                                                        .insert(prefix);
                                                }
                                                if let Some(inp) = &member_in_clone {
                                                    inp.update(cx, |s, cx| s.focus(window, cx));
                                                }
                                                cx.notify();
                                            });
                                        },
                                    )
                                })),
                        )
                    }),
            )
            .when_some(member_in_apply.filter(|_| is_member), |d, inp| {
                let inp_read = inp.clone();
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(div().flex_1().min_w_0().child(Input::new(&inp).small()))
                        .child(
                            ui::secondary(
                                SharedString::from(format!("bots-{prefix}-acts-member-apply")),
                                text::SAVE.get(),
                            )
                            .disabled(busy)
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    let m_id = inp_read.read(cx).value().trim().to_owned();
                                    if m_id.is_empty() {
                                        this.error =
                                            Some(SharedString::from(text::ERR_EMPTY_FIELD.get()));
                                        this.notice = None;
                                        cx.notify();
                                        return;
                                    }
                                    this.connectors.acts_for_member_draft.remove(prefix);
                                    member_btn_cb(this, ActsFor::Member(m_id), cx);
                                },
                            )),
                        ),
                )
            })
    }

    fn render_secret_row(
        p: &ui::Palette,
        spec: SecretRowSpec,
        input: Option<&Entity<InputState>>,
        busy: bool,
        on_save: impl Fn(&mut View, &str, Option<Entity<InputState>>, &mut Context<View>) + 'static,
        on_clear: Option<ClearSecretCallback>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let input_clone = input.cloned();
        let btn_id = format!("bots-secret-save-{}", spec.id_prefix);
        let btn_sel = btn_id.clone();
        let clear_id = format!("bots-secret-clear-{}", spec.id_prefix);
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(ui::field_label(spec.label, None, p))
                    .child(ui::badge(
                        p,
                        if spec.configured {
                            ui::BadgeTone::Success
                        } else {
                            ui::BadgeTone::Muted
                        },
                        if spec.configured {
                            text::SECRET_CONFIGURED.get()
                        } else {
                            text::SECRET_NOT_SET.get()
                        },
                    )),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1p5()
                    .children(
                        input.map(|i| div().flex_1().min_w(px(140.)).child(Input::new(i).small())),
                    )
                    .child(
                        ui::secondary(SharedString::from(btn_id), text::SAVE_SECRET_BTN.get())
                            .debug_selector(move || btn_sel.clone())
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let value = input_clone
                                    .as_ref()
                                    .map(|i| i.read(cx).value().to_string())
                                    .unwrap_or_default();
                                on_save(this, &value, input_clone.clone(), cx);
                            })),
                    )
                    .when(spec.configured, |d| {
                        d.when_some(on_clear, |dd, cb| {
                            dd.child(
                                ui::ghost(
                                    SharedString::from(clear_id),
                                    text::CLEAR_SECRET_BTN.get(),
                                )
                                .disabled(busy)
                                .on_click(cx.listener(move |this, _, _, cx| cb(this, cx))),
                            )
                        })
                    }),
            )
    }

    pub(super) fn render_connectors_tab(
        &mut self,
        bot: &BotConfig,
        p: &ui::Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        if self.mode == super::Mode::Panel {
            return self.render_connectors_panel(bot, p, window, cx);
        }
        self.ensure_connector_inputs(bot, window, cx);
        let c = bot.connectors.clone();
        let bot_id = bot.id.clone();
        let bot_name = bot.name.clone();
        let busy = self.connectors.busy;

        let bot_reload = bot_id.clone();
        let bot_sync = bot_id.clone();
        let toolbar = div()
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .text_size(ui::TEXT_SM)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.foreground)
                    .child(text::CONNECTORS_HEADING.get()),
            )
            .child(
                ui::controls()
                    .child(
                        ui::secondary("bots-connectors-reload", text::RELOAD_CONNECTORS_BTN.get())
                            .debug_selector(|| "bots-connectors-reload".into())
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.reload_connectors(bot_reload.clone(), cx);
                            })),
                    )
                    .child(
                        ui::secondary("bots-connectors-sync-all", text::SYNC_NOW_BTN.get())
                            .debug_selector(|| "bots-connectors-sync-all".into())
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.trigger_sync_now(bot_sync.clone(), None, cx);
                            })),
                    ),
            );

        let tg_card = self.render_telegram_card(bot, &c, p, cx);
        let slack_card = self.render_slack_card(bot, &c, &bot_name, p, cx);
        let discord_card = self.render_discord_card(bot, &c, p, cx);
        let google_card = self.render_google_card(bot, &c, p, cx);
        let github_card = self.render_github_card(bot, &c, p, cx);
        let linear_card = self.render_linear_card(bot, &c, p, cx);
        let composio_card = self.render_composio_card(bot, &c, p, cx);
        let access_card = self.render_access_requests_card(&bot_id, p, cx);

        div()
            .id("bots-tab-connectors-body")
            .debug_selector(|| "bots-tab-connectors-body".into())
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_5()
            .py_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(toolbar)
            .child(access_card)
            .child(tg_card)
            .child(slack_card)
            .child(discord_card)
            .child(google_card)
            .child(github_card)
            .child(linear_card)
            .child(composio_card)
    }

    pub(super) fn render_telegram_card(
        &self,
        bot: &BotConfig,
        c: &BotConnectorConfig,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let (tg_state, tg_status) = self.status_for(ExternalSource::Telegram, c.telegram.enabled);
        let (tg_tone, tg_label) = health_badge_spec(tg_state);
        let busy = self.connectors.busy;
        let entity = cx.entity();
        let bot_toggle = bot.id.clone();
        let bot_secret = bot.id.clone();
        let bot_clear = bot.id.clone();
        let bot_acts = bot.id.clone();
        let bot_save = bot.id.clone();
        let bot_test = bot.id.clone();
        let c_toggle = c.clone();
        let c_secret = c.clone();
        let c_clear = c.clone();
        let c_acts = c.clone();
        let c_save = c.clone();

        ui::card(p)
            .id("bots-conn-telegram")
            .debug_selector(|| "bots-conn-telegram".into())
            .flex()
            .flex_col()
            .gap_2p5()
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
                        text::CONN_TELEGRAM.get(),
                        Some(text::CONN_TELEGRAM_DESC.get()),
                    ))
                    .child(
                        ui::controls().child(ui::badge(p, tg_tone, tg_label)).child(
                            ui::switch(
                                p,
                                "bots-tg-enable",
                                c.telegram.enabled,
                                busy,
                                move |next, _, cx| {
                                    let bid = bot_toggle.clone();
                                    let base = c_toggle.clone();
                                    entity.update(cx, |this, cx| {
                                        let Some(mut next_c) = this.collect_valid_connector_inputs(
                                            &bid,
                                            &base,
                                            ExternalSource::Telegram,
                                            cx,
                                        ) else {
                                            return;
                                        };
                                        next_c.telegram.enabled = next;
                                        this.save_connectors_config(bid, next_c, cx);
                                    });
                                },
                            )
                            .aria_label(format!(
                                "{} {}",
                                text::CONN_TELEGRAM.get(),
                                text::ENABLE_LABEL.get()
                            )),
                        ),
                    ),
            )
            .children(Self::render_connector_status_meta(tg_status, p))
            .child(Self::render_secret_row(
                p,
                SecretRowSpec {
                    id_prefix: "telegram-token",
                    label: text::TELEGRAM_TOKEN_LABEL.get(),
                    configured: c.telegram.secret_ref.is_some(),
                },
                self.connectors.tg_token.as_ref(),
                busy,
                move |this, val, inp, cx| {
                    let Some(mut next_c) = this.collect_valid_connector_inputs(
                        &bot_secret,
                        &c_secret,
                        ExternalSource::Telegram,
                        cx,
                    ) else {
                        return;
                    };
                    let sref =
                        next_c.telegram.secret_ref.clone().unwrap_or_else(|| {
                            connector_secret_ref(bot_secret.as_str(), "telegram")
                        });
                    next_c.telegram.secret_ref = Some(sref.clone());
                    this.save_connector_secret(bot_secret.clone(), sref, val, next_c, inp, cx);
                },
                c.telegram.secret_ref.clone().map(|sref| {
                    Box::new(move |this: &mut View, cx: &mut Context<View>| {
                        let Some(mut next_c) = this.collect_valid_connector_inputs(
                            &bot_clear,
                            &c_clear,
                            ExternalSource::Telegram,
                            cx,
                        ) else {
                            return;
                        };
                        next_c.telegram.secret_ref = None;
                        this.delete_connector_secret(bot_clear.clone(), sref.clone(), next_c, cx);
                    }) as Box<dyn Fn(&mut View, &mut Context<View>)>
                }),
                cx,
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(200.))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(ui::field_label(text::ALLOWED_CHATS_LABEL.get(), None, p))
                            .children(
                                self.connectors
                                    .tg_chats
                                    .as_ref()
                                    .map(|i| Input::new(i).small()),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(200.))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(ui::field_label(text::ALLOWED_USERS_LABEL.get(), None, p))
                            .children(
                                self.connectors
                                    .tg_users
                                    .as_ref()
                                    .map(|i| Input::new(i).small()),
                            ),
                    ),
            )
            .child(Self::render_acts_for_control(
                p,
                "tg",
                &c.telegram.acts_for,
                self.connectors.acts_for_member_draft.contains("tg"),
                self.connectors.tg_member.as_ref(),
                busy,
                move |this, val, cx| {
                    let Some(mut next_c) = this.collect_valid_connector_inputs(
                        &bot_acts,
                        &c_acts,
                        ExternalSource::Telegram,
                        cx,
                    ) else {
                        return;
                    };
                    next_c.telegram.acts_for = val;
                    this.save_connectors_config(bot_acts.clone(), next_c, cx);
                },
                cx,
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .child(
                        ui::ghost("bots-tg-test", text::TEST_CONNECTOR_BTN.get())
                            .debug_selector(|| "bots-tg-test".into())
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.test_connector(bot_test.clone(), ExternalSource::Telegram, cx);
                            })),
                    )
                    .child(
                        ui::secondary("bots-tg-save", text::SAVE_CONNECTOR_BTN.get())
                            .debug_selector(|| "bots-tg-save".into())
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Err(err) = this
                                    .connectors
                                    .validate_connector_inputs(ExternalSource::Telegram, cx)
                                {
                                    this.error = Some(SharedString::from(err));
                                    this.notice = None;
                                    cx.notify();
                                    return;
                                }
                                let next_c = this.collect_live_connector_inputs(
                                    &bot_save,
                                    &c_save,
                                    ExternalSource::Telegram,
                                    cx,
                                );
                                this.save_connectors_config(bot_save.clone(), next_c, cx);
                            })),
                    ),
            )
    }

    pub(super) fn render_slack_card(
        &self,
        bot: &BotConfig,
        c: &BotConnectorConfig,
        bot_name: &str,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let (sl_state, sl_status) = self.status_for(ExternalSource::Slack, c.slack.enabled);
        let (sl_tone, sl_label) = health_badge_spec(sl_state);
        let busy = self.connectors.busy;
        let entity = cx.entity();
        let entity_mirror = cx.entity();
        let bot_toggle = bot.id.clone();
        let bot_mirror = bot.id.clone();
        let bot_app = bot.id.clone();
        let bot_app_clear = bot.id.clone();
        let bot_token = bot.id.clone();
        let bot_token_clear = bot.id.clone();
        let bot_acts = bot.id.clone();
        let bot_save = bot.id.clone();
        let bot_test = bot.id.clone();
        let c_toggle = c.clone();
        let c_mirror = c.clone();
        let c_app = c.clone();
        let c_app_clear = c.clone();
        let c_bot = c.clone();
        let c_bot_clear = c.clone();
        let c_acts = c.clone();
        let c_save = c.clone();
        let bname = bot_name.to_owned();

        ui::card(p)
            .id("bots-conn-slack")
            .debug_selector(|| "bots-conn-slack".into())
            .flex()
            .flex_col()
            .gap_2p5()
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
                        text::CONN_SLACK.get(),
                        Some(text::CONN_SLACK_DESC.get()),
                    ))
                    .child(
                        ui::controls().child(ui::badge(p, sl_tone, sl_label)).child(
                            ui::switch(
                                p,
                                "bots-slack-enable",
                                c.slack.enabled,
                                busy,
                                move |next, _, cx| {
                                    let bid = bot_toggle.clone();
                                    let base = c_toggle.clone();
                                    entity.update(cx, |this, cx| {
                                        let Some(mut next_c) = this.collect_valid_connector_inputs(
                                            &bid,
                                            &base,
                                            ExternalSource::Slack,
                                            cx,
                                        ) else {
                                            return;
                                        };
                                        next_c.slack.enabled = next;
                                        this.save_connectors_config(bid, next_c, cx);
                                    });
                                },
                            )
                            .aria_label(format!(
                                "{} {}",
                                text::CONN_SLACK.get(),
                                text::ENABLE_LABEL.get()
                            )),
                        ),
                    ),
            )
            .children(Self::render_connector_status_meta(sl_status, p))
            .child(Self::render_secret_row(
                p,
                SecretRowSpec {
                    id_prefix: "slack-app-token",
                    label: text::SLACK_APP_TOKEN_LABEL.get(),
                    configured: c.slack.app_token_secret_ref.is_some(),
                },
                self.connectors.slack_app_token.as_ref(),
                busy,
                move |this, val, inp, cx| {
                    let Some(mut next_c) = this.collect_valid_connector_inputs(
                        &bot_app,
                        &c_app,
                        ExternalSource::Slack,
                        cx,
                    ) else {
                        return;
                    };
                    let sref = next_c
                        .slack
                        .app_token_secret_ref
                        .clone()
                        .unwrap_or_else(|| connector_secret_ref(bot_app.as_str(), "slack-app"));
                    next_c.slack.app_token_secret_ref = Some(sref.clone());
                    this.save_connector_secret(bot_app.clone(), sref, val, next_c, inp, cx);
                },
                c.slack.app_token_secret_ref.clone().map(|sref| {
                    Box::new(move |this: &mut View, cx: &mut Context<View>| {
                        let Some(mut next_c) = this.collect_valid_connector_inputs(
                            &bot_app_clear,
                            &c_app_clear,
                            ExternalSource::Slack,
                            cx,
                        ) else {
                            return;
                        };
                        next_c.slack.app_token_secret_ref = None;
                        this.delete_connector_secret(
                            bot_app_clear.clone(),
                            sref.clone(),
                            next_c,
                            cx,
                        );
                    }) as Box<dyn Fn(&mut View, &mut Context<View>)>
                }),
                cx,
            ))
            .child(Self::render_secret_row(
                p,
                SecretRowSpec {
                    id_prefix: "slack-bot-token",
                    label: text::SLACK_BOT_TOKEN_LABEL.get(),
                    configured: c.slack.bot_token_secret_ref.is_some(),
                },
                self.connectors.slack_bot_token.as_ref(),
                busy,
                move |this, val, inp, cx| {
                    let Some(mut next_c) = this.collect_valid_connector_inputs(
                        &bot_token,
                        &c_bot,
                        ExternalSource::Slack,
                        cx,
                    ) else {
                        return;
                    };
                    let sref = next_c
                        .slack
                        .bot_token_secret_ref
                        .clone()
                        .unwrap_or_else(|| connector_secret_ref(bot_token.as_str(), "slack-bot"));
                    next_c.slack.bot_token_secret_ref = Some(sref.clone());
                    this.save_connector_secret(bot_token.clone(), sref, val, next_c, inp, cx);
                },
                c.slack.bot_token_secret_ref.clone().map(|sref| {
                    Box::new(move |this: &mut View, cx: &mut Context<View>| {
                        let Some(mut next_c) = this.collect_valid_connector_inputs(
                            &bot_token_clear,
                            &c_bot_clear,
                            ExternalSource::Slack,
                            cx,
                        ) else {
                            return;
                        };
                        next_c.slack.bot_token_secret_ref = None;
                        this.delete_connector_secret(
                            bot_token_clear.clone(),
                            sref.clone(),
                            next_c,
                            cx,
                        );
                    }) as Box<dyn Fn(&mut View, &mut Context<View>)>
                }),
                cx,
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(200.))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(ui::field_label(text::ALLOWED_CHANNELS_LABEL.get(), None, p))
                            .children(
                                self.connectors
                                    .slack_channels
                                    .as_ref()
                                    .map(|i| Input::new(i).small()),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(200.))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(ui::field_label(text::ALLOWED_USERS_LABEL.get(), None, p))
                            .children(
                                self.connectors
                                    .slack_users
                                    .as_ref()
                                    .map(|i| Input::new(i).small()),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(ui::field_label(text::SLACK_MIRROR_LABEL.get(), None, p))
                    .child(
                        ui::switch(
                            p,
                            "bots-slack-mirror",
                            c.slack.mirror_desktop,
                            busy,
                            move |next, _, cx| {
                                let bid = bot_mirror.clone();
                                let base = c_mirror.clone();
                                entity_mirror.update(cx, |this, cx| {
                                    let Some(mut next_c) = this.collect_valid_connector_inputs(
                                        &bid,
                                        &base,
                                        ExternalSource::Slack,
                                        cx,
                                    ) else {
                                        return;
                                    };
                                    next_c.slack.mirror_desktop = next;
                                    this.save_connectors_config(bid, next_c, cx);
                                });
                            },
                        )
                        .aria_label(text::SLACK_MIRROR_LABEL.get()),
                    ),
            )
            .child(Self::render_acts_for_control(
                p,
                "slack",
                &c.slack.acts_for,
                self.connectors.acts_for_member_draft.contains("slack"),
                self.connectors.slack_member.as_ref(),
                busy,
                move |this, val, cx| {
                    let Some(mut next_c) = this.collect_valid_connector_inputs(
                        &bot_acts,
                        &c_acts,
                        ExternalSource::Slack,
                        cx,
                    ) else {
                        return;
                    };
                    next_c.slack.acts_for = val;
                    this.save_connectors_config(bot_acts.clone(), next_c, cx);
                },
                cx,
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        ui::ghost(
                            "bots-slack-copy-manifest",
                            text::SLACK_COPY_MANIFEST_BTN.get(),
                        )
                        .debug_selector(|| "bots-slack-copy-manifest".into())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.copy_slack_manifest(&bname, cx);
                        })),
                    )
                    .child(
                        ui::controls()
                            .child(
                                ui::ghost("bots-slack-test", text::TEST_CONNECTOR_BTN.get())
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.test_connector(
                                            bot_test.clone(),
                                            ExternalSource::Slack,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                ui::secondary("bots-slack-save", text::SAVE_CONNECTOR_BTN.get())
                                    .debug_selector(|| "bots-slack-save".into())
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Err(err) = this
                                            .connectors
                                            .validate_connector_inputs(ExternalSource::Slack, cx)
                                        {
                                            this.error = Some(SharedString::from(err));
                                            this.notice = None;
                                            cx.notify();
                                            return;
                                        }
                                        let next_c = this.collect_live_connector_inputs(
                                            &bot_save,
                                            &c_save,
                                            ExternalSource::Slack,
                                            cx,
                                        );
                                        this.save_connectors_config(bot_save.clone(), next_c, cx);
                                    })),
                            ),
                    ),
            )
    }

    pub(super) fn render_discord_card(
        &self,
        bot: &BotConfig,
        c: &BotConnectorConfig,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let (dc_state, dc_status) = self.status_for(ExternalSource::Discord, c.discord.enabled);
        let (dc_tone, dc_label) = health_badge_spec(dc_state);
        let busy = self.connectors.busy;
        let entity = cx.entity();
        let bot_toggle = bot.id.clone();
        let bot_secret = bot.id.clone();
        let bot_clear = bot.id.clone();
        let bot_acts = bot.id.clone();
        let bot_save = bot.id.clone();
        let bot_test = bot.id.clone();
        let c_toggle = c.clone();
        let c_secret = c.clone();
        let c_clear = c.clone();
        let c_acts = c.clone();
        let c_save = c.clone();

        ui::card(p)
            .id("bots-conn-discord")
            .debug_selector(|| "bots-conn-discord".into())
            .flex()
            .flex_col()
            .gap_2p5()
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
                        text::CONN_DISCORD.get(),
                        Some(text::CONN_DISCORD_DESC.get()),
                    ))
                    .child(
                        ui::controls().child(ui::badge(p, dc_tone, dc_label)).child(
                            ui::switch(
                                p,
                                "bots-discord-enable",
                                c.discord.enabled,
                                busy,
                                move |next, _, cx| {
                                    let bid = bot_toggle.clone();
                                    let base = c_toggle.clone();
                                    entity.update(cx, |this, cx| {
                                        let Some(mut next_c) = this.collect_valid_connector_inputs(
                                            &bid,
                                            &base,
                                            ExternalSource::Discord,
                                            cx,
                                        ) else {
                                            return;
                                        };
                                        next_c.discord.enabled = next;
                                        this.save_connectors_config(bid, next_c, cx);
                                    });
                                },
                            )
                            .aria_label(format!(
                                "{} {}",
                                text::CONN_DISCORD.get(),
                                text::ENABLE_LABEL.get()
                            )),
                        ),
                    ),
            )
            .children(Self::render_connector_status_meta(dc_status, p))
            .child(Self::render_secret_row(
                p,
                SecretRowSpec {
                    id_prefix: "discord-token",
                    label: text::DISCORD_TOKEN_LABEL.get(),
                    configured: c.discord.bot_token_secret_ref.is_some(),
                },
                self.connectors.discord_token.as_ref(),
                busy,
                move |this, val, inp, cx| {
                    let Some(mut next_c) = this.collect_valid_connector_inputs(
                        &bot_secret,
                        &c_secret,
                        ExternalSource::Discord,
                        cx,
                    ) else {
                        return;
                    };
                    let sref = next_c
                        .discord
                        .bot_token_secret_ref
                        .clone()
                        .unwrap_or_else(|| connector_secret_ref(bot_secret.as_str(), "discord"));
                    next_c.discord.bot_token_secret_ref = Some(sref.clone());
                    this.save_connector_secret(bot_secret.clone(), sref, val, next_c, inp, cx);
                },
                c.discord.bot_token_secret_ref.clone().map(|sref| {
                    Box::new(move |this: &mut View, cx: &mut Context<View>| {
                        let Some(mut next_c) = this.collect_valid_connector_inputs(
                            &bot_clear,
                            &c_clear,
                            ExternalSource::Discord,
                            cx,
                        ) else {
                            return;
                        };
                        next_c.discord.bot_token_secret_ref = None;
                        this.delete_connector_secret(bot_clear.clone(), sref.clone(), next_c, cx);
                    }) as Box<dyn Fn(&mut View, &mut Context<View>)>
                }),
                cx,
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(170.))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(ui::field_label(text::ALLOWED_GUILDS_LABEL.get(), None, p))
                            .children(
                                self.connectors
                                    .discord_guilds
                                    .as_ref()
                                    .map(|i| Input::new(i).small()),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(170.))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(ui::field_label(text::ALLOWED_CHANNELS_LABEL.get(), None, p))
                            .children(
                                self.connectors
                                    .discord_channels
                                    .as_ref()
                                    .map(|i| Input::new(i).small()),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(170.))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(ui::field_label(text::ALLOWED_USERS_LABEL.get(), None, p))
                            .children(
                                self.connectors
                                    .discord_users
                                    .as_ref()
                                    .map(|i| Input::new(i).small()),
                            ),
                    ),
            )
            .child(Self::render_acts_for_control(
                p,
                "discord",
                &c.discord.acts_for,
                self.connectors.acts_for_member_draft.contains("discord"),
                self.connectors.discord_member.as_ref(),
                busy,
                move |this, val, cx| {
                    let Some(mut next_c) = this.collect_valid_connector_inputs(
                        &bot_acts,
                        &c_acts,
                        ExternalSource::Discord,
                        cx,
                    ) else {
                        return;
                    };
                    next_c.discord.acts_for = val;
                    this.save_connectors_config(bot_acts.clone(), next_c, cx);
                },
                cx,
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .child(
                        ui::ghost("bots-discord-test", text::TEST_CONNECTOR_BTN.get())
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.test_connector(bot_test.clone(), ExternalSource::Discord, cx);
                            })),
                    )
                    .child(
                        ui::secondary("bots-discord-save", text::SAVE_CONNECTOR_BTN.get())
                            .debug_selector(|| "bots-discord-save".into())
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Err(err) = this
                                    .connectors
                                    .validate_connector_inputs(ExternalSource::Discord, cx)
                                {
                                    this.error = Some(SharedString::from(err));
                                    this.notice = None;
                                    cx.notify();
                                    return;
                                }
                                let next_c = this.collect_live_connector_inputs(
                                    &bot_save,
                                    &c_save,
                                    ExternalSource::Discord,
                                    cx,
                                );
                                this.save_connectors_config(bot_save.clone(), next_c, cx);
                            })),
                    ),
            )
    }

    pub(super) fn render_google_card(
        &self,
        bot: &BotConfig,
        c: &BotConnectorConfig,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let (gg_state, gg_status) = self.status_for(ExternalSource::Google, c.google.enabled);
        let (gg_tone, gg_label) = health_badge_spec(gg_state);
        let busy = self.connectors.busy;
        let entity = cx.entity();
        let bot_toggle = bot.id.clone();
        let bot_secret = bot.id.clone();
        let bot_clear = bot.id.clone();
        let bot_pick = bot.id.clone();
        let bot_oauth = bot.id.clone();
        let bot_save = bot.id.clone();
        let bot_test = bot.id.clone();
        let c_toggle = c.clone();
        let c_secret = c.clone();
        let c_clear = c.clone();
        let c_pick = c.clone();
        let c_save = c.clone();

        let services = [
            (
                "gmail",
                text::GOOGLE_SVC_GMAIL.get(),
                c.google.services.gmail,
            ),
            (
                "calendar",
                text::GOOGLE_SVC_CALENDAR.get(),
                c.google.services.calendar,
            ),
            (
                "drive",
                text::GOOGLE_SVC_DRIVE.get(),
                c.google.services.drive,
            ),
            ("docs", text::GOOGLE_SVC_DOCS.get(), c.google.services.docs),
            (
                "sheets",
                text::GOOGLE_SVC_SHEETS.get(),
                c.google.services.sheets,
            ),
            (
                "contacts",
                text::GOOGLE_SVC_CONTACTS.get(),
                c.google.services.contacts,
            ),
        ];
        let mut svc_pills = div().flex().flex_wrap().items_center().gap_1();
        for (key, label, active) in services {
            let bid = bot.id.clone();
            let base = c.clone();
            let sid = format!("bots-google-svc-{key}");
            let ssel = sid.clone();
            svc_pills = svc_pills.child(
                ui::segment(p, SharedString::from(sid), label, active)
                    .debug_selector(move || ssel.clone())
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let Some(mut next_c) = this.collect_valid_connector_inputs(
                            &bid,
                            &base,
                            ExternalSource::Google,
                            cx,
                        ) else {
                            return;
                        };
                        match key {
                            "gmail" => next_c.google.services.gmail = !next_c.google.services.gmail,
                            "calendar" => {
                                next_c.google.services.calendar = !next_c.google.services.calendar;
                            }
                            "drive" => next_c.google.services.drive = !next_c.google.services.drive,
                            "docs" => next_c.google.services.docs = !next_c.google.services.docs,
                            "sheets" => {
                                next_c.google.services.sheets = !next_c.google.services.sheets;
                            }
                            "contacts" => {
                                next_c.google.services.contacts = !next_c.google.services.contacts;
                            }
                            _ => {}
                        }
                        this.save_connectors_config(bid.clone(), next_c, cx);
                    })),
            );
        }

        ui::card(p)
            .id("bots-conn-google")
            .debug_selector(|| "bots-conn-google".into())
            .flex()
            .flex_col()
            .gap_2p5()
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
                        text::CONN_GOOGLE.get(),
                        Some(text::CONN_GOOGLE_DESC.get()),
                    ))
                    .child(
                        ui::controls()
                            .when(c.google.token_secret_ref.is_some(), |d| {
                                d.child(ui::badge(
                                    p,
                                    ui::BadgeTone::Success,
                                    text::GOOGLE_CONNECTED_BADGE.get(),
                                ))
                            })
                            .child(ui::badge(p, gg_tone, gg_label))
                            .child(
                                ui::switch(
                                    p,
                                    "bots-google-enable",
                                    c.google.enabled,
                                    busy,
                                    move |next, _, cx| {
                                        let bid = bot_toggle.clone();
                                        let base = c_toggle.clone();
                                        entity.update(cx, |this, cx| {
                                            let Some(mut next_c) = this
                                                .collect_valid_connector_inputs(
                                                    &bid,
                                                    &base,
                                                    ExternalSource::Google,
                                                    cx,
                                                )
                                            else {
                                                return;
                                            };
                                            next_c.google.enabled = next;
                                            this.save_connectors_config(bid, next_c, cx);
                                        });
                                    },
                                )
                                .aria_label(format!(
                                    "{} {}",
                                    text::CONN_GOOGLE.get(),
                                    text::ENABLE_LABEL.get()
                                )),
                            ),
                    ),
            )
            .children(Self::render_connector_status_meta(gg_status, p))
            .child(
                div()
                    .text_size(ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .child(hm::CONN_GOOGLE_NEW_APP_HINT.get()),
            )
            .child(Self::render_secret_row(
                p,
                SecretRowSpec {
                    id_prefix: "google-oauth-json",
                    label: text::GOOGLE_OAUTH_JSON_LABEL.get(),
                    configured: c.google.oauth_client_secret_ref.is_some(),
                },
                self.connectors.google_oauth_json.as_ref(),
                busy,
                move |this, val, inp, cx| {
                    let Some(mut next_c) = this.collect_valid_connector_inputs(
                        &bot_secret,
                        &c_secret,
                        ExternalSource::Google,
                        cx,
                    ) else {
                        return;
                    };
                    let sref = next_c
                        .google
                        .oauth_client_secret_ref
                        .clone()
                        .unwrap_or_else(|| {
                            connector_secret_ref(bot_secret.as_str(), "google-oauth")
                        });
                    next_c.google.oauth_client_secret_ref = Some(sref.clone());
                    this.save_connector_secret(bot_secret.clone(), sref, val, next_c, inp, cx);
                },
                c.google.oauth_client_secret_ref.clone().map(|sref| {
                    Box::new(move |this: &mut View, cx: &mut Context<View>| {
                        let Some(mut next_c) = this.collect_valid_connector_inputs(
                            &bot_clear,
                            &c_clear,
                            ExternalSource::Google,
                            cx,
                        ) else {
                            return;
                        };
                        next_c.google.oauth_client_secret_ref = None;
                        this.delete_connector_secret(bot_clear.clone(), sref.clone(), next_c, cx);
                    }) as Box<dyn Fn(&mut View, &mut Context<View>)>
                }),
                cx,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(ui::field_label(text::GOOGLE_SERVICES_LABEL.get(), None, p))
                    .child(svc_pills),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .w(px(140.))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(ui::field_label(text::POLL_INTERVAL_LABEL.get(), None, p))
                            .children(
                                self.connectors
                                    .google_poll
                                    .as_ref()
                                    .map(|i| Input::new(i).small()),
                            ),
                    )
                    .child(
                        ui::controls()
                            .child(
                                ui::secondary(
                                    "bots-google-pick-json",
                                    text::GOOGLE_PICK_JSON_BTN.get(),
                                )
                                .disabled(busy)
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        let Some(next_c) = this.collect_valid_connector_inputs(
                                            &bot_pick,
                                            &c_pick,
                                            ExternalSource::Google,
                                            cx,
                                        ) else {
                                            return;
                                        };
                                        this.pick_google_oauth_json(bot_pick.clone(), next_c, cx);
                                    },
                                )),
                            )
                            .child(
                                ui::secondary(
                                    "bots-google-start-oauth",
                                    text::GOOGLE_START_OAUTH_BTN.get(),
                                )
                                .debug_selector(|| "bots-google-start-oauth".into())
                                .disabled(busy)
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.start_google_oauth(bot_oauth.clone(), cx);
                                    },
                                )),
                            )
                            .child(
                                ui::ghost("bots-google-test", text::TEST_CONNECTOR_BTN.get())
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.test_connector(
                                            bot_test.clone(),
                                            ExternalSource::Google,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                ui::secondary("bots-google-save", text::SAVE_CONNECTOR_BTN.get())
                                    .debug_selector(|| "bots-google-save".into())
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Err(err) = this
                                            .connectors
                                            .validate_connector_inputs(ExternalSource::Google, cx)
                                        {
                                            this.error = Some(SharedString::from(err));
                                            this.notice = None;
                                            cx.notify();
                                            return;
                                        }
                                        let next_c = this.collect_live_connector_inputs(
                                            &bot_save,
                                            &c_save,
                                            ExternalSource::Google,
                                            cx,
                                        );
                                        this.save_connectors_config(bot_save.clone(), next_c, cx);
                                    })),
                            ),
                    ),
            )
    }

    pub(super) fn render_github_card(
        &self,
        bot: &BotConfig,
        c: &BotConnectorConfig,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let (gh_state, gh_status) = self.status_for(ExternalSource::GitHub, c.github.enabled);
        let (gh_tone, gh_label) = health_badge_spec(gh_state);
        let is_default = self.connectors.default_tracker_bots.github.as_ref() == Some(&bot.id);
        let busy = self.connectors.busy;
        let entity = cx.entity();
        let entity_cli = cx.entity();
        let bot_toggle = bot.id.clone();
        let bot_cli = bot.id.clone();
        let bot_secret = bot.id.clone();
        let bot_clear = bot.id.clone();
        let bot_sync = bot.id.clone();
        let bot_refresh = bot.id.clone();
        let bot_save = bot.id.clone();
        let bot_default = bot.id.clone();
        let bot_test = bot.id.clone();
        let c_toggle = c.clone();
        let c_cli = c.clone();
        let c_secret = c.clone();
        let c_clear = c.clone();
        let c_save = c.clone();

        ui::card(p)
            .id("bots-conn-github")
            .debug_selector(|| "bots-conn-github".into())
            .flex()
            .flex_col()
            .gap_2p5()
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
                        text::CONN_GITHUB.get(),
                        Some(text::CONN_GITHUB_DESC.get()),
                    ))
                    .child(
                        ui::controls()
                            .when(is_default, |d| {
                                d.child(ui::badge(
                                    p,
                                    ui::BadgeTone::Success,
                                    text::DEFAULT_TRACKER_ACTIVE.get(),
                                ))
                            })
                            .child(ui::badge(p, gh_tone, gh_label))
                            .child(
                                ui::switch(
                                    p,
                                    "bots-github-enable",
                                    c.github.enabled,
                                    busy,
                                    move |next, _, cx| {
                                        let bid = bot_toggle.clone();
                                        let base = c_toggle.clone();
                                        entity.update(cx, |this, cx| {
                                            let Some(mut next_c) = this
                                                .collect_valid_connector_inputs(
                                                    &bid,
                                                    &base,
                                                    ExternalSource::GitHub,
                                                    cx,
                                                )
                                            else {
                                                return;
                                            };
                                            next_c.github.enabled = next;
                                            this.save_connectors_config(bid, next_c, cx);
                                        });
                                    },
                                )
                                .aria_label(format!(
                                    "{} {}",
                                    text::CONN_GITHUB.get(),
                                    text::ENABLE_LABEL.get()
                                )),
                            ),
                    ),
            )
            .children(Self::render_connector_status_meta(gh_status, p))
            .child(Self::render_secret_row(
                p,
                SecretRowSpec {
                    id_prefix: "github-token",
                    label: text::GITHUB_TOKEN_LABEL.get(),
                    configured: c.github.token_secret_ref.is_some(),
                },
                self.connectors.github_token.as_ref(),
                busy,
                move |this, val, inp, cx| {
                    let Some(mut next_c) = this.collect_valid_connector_inputs(
                        &bot_secret,
                        &c_secret,
                        ExternalSource::GitHub,
                        cx,
                    ) else {
                        return;
                    };
                    let sref = next_c
                        .github
                        .token_secret_ref
                        .clone()
                        .unwrap_or_else(|| connector_secret_ref(bot_secret.as_str(), "github"));
                    next_c.github.token_secret_ref = Some(sref.clone());
                    this.save_connector_secret(bot_secret.clone(), sref, val, next_c, inp, cx);
                },
                c.github.token_secret_ref.clone().map(|sref| {
                    Box::new(move |this: &mut View, cx: &mut Context<View>| {
                        let Some(mut next_c) = this.collect_valid_connector_inputs(
                            &bot_clear,
                            &c_clear,
                            ExternalSource::GitHub,
                            cx,
                        ) else {
                            return;
                        };
                        next_c.github.token_secret_ref = None;
                        this.delete_connector_secret(bot_clear.clone(), sref.clone(), next_c, cx);
                    }) as Box<dyn Fn(&mut View, &mut Context<View>)>
                }),
                cx,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(ui::field_label(
                        text::GITHUB_USE_GH_CLI_LABEL.get(),
                        None,
                        p,
                    ))
                    .child(
                        ui::switch(
                            p,
                            "bots-github-gh-cli",
                            c.github.use_gh_cli,
                            busy,
                            move |next, _, cx| {
                                let bid = bot_cli.clone();
                                let base = c_cli.clone();
                                entity_cli.update(cx, |this, cx| {
                                    let Some(mut next_c) = this.collect_valid_connector_inputs(
                                        &bid,
                                        &base,
                                        ExternalSource::GitHub,
                                        cx,
                                    ) else {
                                        return;
                                    };
                                    next_c.github.use_gh_cli = next;
                                    this.save_connectors_config(bid, next_c, cx);
                                });
                            },
                        )
                        .aria_label(text::GITHUB_USE_GH_CLI_LABEL.get()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(220.))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(ui::field_label(text::GITHUB_REPOS_LABEL.get(), None, p))
                            .children(
                                self.connectors
                                    .github_repos
                                    .as_ref()
                                    .map(|i| Input::new(i).small()),
                            ),
                    )
                    .child(
                        div()
                            .w(px(140.))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(ui::field_label(text::POLL_INTERVAL_LABEL.get(), None, p))
                            .children(
                                self.connectors
                                    .github_poll
                                    .as_ref()
                                    .map(|i| Input::new(i).small()),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(
                        ui::ghost(
                            "bots-github-default",
                            default_tracker_button_label(is_default),
                        )
                        .debug_selector(|| "bots-github-default".into())
                        .disabled(busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let target = if is_default {
                                None
                            } else {
                                Some(bot_default.clone())
                            };
                            this.set_default_tracker_bot(ExternalSource::GitHub, target, cx);
                        })),
                    )
                    .child(
                        ui::controls()
                            .child(
                                ui::ghost("bots-github-test", text::TEST_CONNECTOR_BTN.get())
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.test_connector(
                                            bot_test.clone(),
                                            ExternalSource::GitHub,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                ui::ghost("bots-github-refresh", hm::CONN_GITHUB_REFRESH.get())
                                    .debug_selector(|| "bots-github-refresh".into())
                                    .icon(Icon::new(IconName::RefreshCw).size(px(12.)))
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.reload_connectors(bot_refresh.clone(), cx);
                                    })),
                            )
                            .child(
                                ui::ghost("bots-github-sync", text::SYNC_NOW_BTN.get())
                                    .debug_selector(|| "bots-github-sync".into())
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.trigger_sync_now(
                                            bot_sync.clone(),
                                            Some(ExternalSource::GitHub),
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                ui::secondary("bots-github-save", text::SAVE_CONNECTOR_BTN.get())
                                    .debug_selector(|| "bots-github-save".into())
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Err(err) = this
                                            .connectors
                                            .validate_connector_inputs(ExternalSource::GitHub, cx)
                                        {
                                            this.error = Some(SharedString::from(err));
                                            this.notice = None;
                                            cx.notify();
                                            return;
                                        }
                                        let next_c = this.collect_live_connector_inputs(
                                            &bot_save,
                                            &c_save,
                                            ExternalSource::GitHub,
                                            cx,
                                        );
                                        this.save_connectors_config(bot_save.clone(), next_c, cx);
                                    })),
                            ),
                    ),
            )
    }

    pub(super) fn render_linear_card(
        &self,
        bot: &BotConfig,
        c: &BotConnectorConfig,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let (ln_state, ln_status) = self.status_for(ExternalSource::Linear, c.linear.enabled);
        let (ln_tone, ln_label) = health_badge_spec(ln_state);
        let is_default = self.connectors.default_tracker_bots.linear.as_ref() == Some(&bot.id);
        let busy = self.connectors.busy;
        let entity = cx.entity();
        let bot_toggle = bot.id.clone();
        let bot_secret = bot.id.clone();
        let bot_clear = bot.id.clone();
        let bot_sync = bot.id.clone();
        let bot_refresh = bot.id.clone();
        let bot_save = bot.id.clone();
        let bot_default = bot.id.clone();
        let bot_test = bot.id.clone();
        let c_toggle = c.clone();
        let c_secret = c.clone();
        let c_clear = c.clone();
        let c_save = c.clone();

        ui::card(p)
            .id("bots-conn-linear")
            .debug_selector(|| "bots-conn-linear".into())
            .flex()
            .flex_col()
            .gap_2p5()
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
                        text::CONN_LINEAR.get(),
                        Some(text::CONN_LINEAR_DESC.get()),
                    ))
                    .child(
                        ui::controls()
                            .when(is_default, |d| {
                                d.child(ui::badge(
                                    p,
                                    ui::BadgeTone::Success,
                                    text::DEFAULT_TRACKER_ACTIVE.get(),
                                ))
                            })
                            .child(ui::badge(p, ln_tone, ln_label))
                            .child(
                                ui::switch(
                                    p,
                                    "bots-linear-enable",
                                    c.linear.enabled,
                                    busy,
                                    move |next, _, cx| {
                                        let bid = bot_toggle.clone();
                                        let base = c_toggle.clone();
                                        entity.update(cx, |this, cx| {
                                            let Some(mut next_c) = this
                                                .collect_valid_connector_inputs(
                                                    &bid,
                                                    &base,
                                                    ExternalSource::Linear,
                                                    cx,
                                                )
                                            else {
                                                return;
                                            };
                                            next_c.linear.enabled = next;
                                            this.save_connectors_config(bid, next_c, cx);
                                        });
                                    },
                                )
                                .aria_label(format!(
                                    "{} {}",
                                    text::CONN_LINEAR.get(),
                                    text::ENABLE_LABEL.get()
                                )),
                            ),
                    ),
            )
            .children(Self::render_connector_status_meta(ln_status, p))
            .child(Self::render_secret_row(
                p,
                SecretRowSpec {
                    id_prefix: "linear-api-key",
                    label: text::LINEAR_API_KEY_LABEL.get(),
                    configured: c.linear.api_key_secret_ref.is_some(),
                },
                self.connectors.linear_api_key.as_ref(),
                busy,
                move |this, val, inp, cx| {
                    let Some(mut next_c) = this.collect_valid_connector_inputs(
                        &bot_secret,
                        &c_secret,
                        ExternalSource::Linear,
                        cx,
                    ) else {
                        return;
                    };
                    let sref = next_c
                        .linear
                        .api_key_secret_ref
                        .clone()
                        .unwrap_or_else(|| connector_secret_ref(bot_secret.as_str(), "linear"));
                    next_c.linear.api_key_secret_ref = Some(sref.clone());
                    this.save_connector_secret(bot_secret.clone(), sref, val, next_c, inp, cx);
                },
                c.linear.api_key_secret_ref.clone().map(|sref| {
                    Box::new(move |this: &mut View, cx: &mut Context<View>| {
                        let Some(mut next_c) = this.collect_valid_connector_inputs(
                            &bot_clear,
                            &c_clear,
                            ExternalSource::Linear,
                            cx,
                        ) else {
                            return;
                        };
                        next_c.linear.api_key_secret_ref = None;
                        this.delete_connector_secret(bot_clear.clone(), sref.clone(), next_c, cx);
                    }) as Box<dyn Fn(&mut View, &mut Context<View>)>
                }),
                cx,
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(220.))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(ui::field_label(text::LINEAR_TEAMS_LABEL.get(), None, p))
                            .children(
                                self.connectors
                                    .linear_teams
                                    .as_ref()
                                    .map(|i| Input::new(i).small()),
                            ),
                    )
                    .child(
                        div()
                            .w(px(140.))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(ui::field_label(text::POLL_INTERVAL_LABEL.get(), None, p))
                            .children(
                                self.connectors
                                    .linear_poll
                                    .as_ref()
                                    .map(|i| Input::new(i).small()),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(
                        ui::ghost(
                            "bots-linear-default",
                            default_tracker_button_label(is_default),
                        )
                        .debug_selector(|| "bots-linear-default".into())
                        .disabled(busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let target = if is_default {
                                None
                            } else {
                                Some(bot_default.clone())
                            };
                            this.set_default_tracker_bot(ExternalSource::Linear, target, cx);
                        })),
                    )
                    .child(
                        ui::controls()
                            .child(
                                ui::ghost("bots-linear-test", text::TEST_CONNECTOR_BTN.get())
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.test_connector(
                                            bot_test.clone(),
                                            ExternalSource::Linear,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                ui::ghost("bots-linear-refresh", hm::CONN_GITHUB_REFRESH.get())
                                    .debug_selector(|| "bots-linear-refresh".into())
                                    .icon(Icon::new(IconName::RefreshCw).size(px(12.)))
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.reload_connectors(bot_refresh.clone(), cx);
                                    })),
                            )
                            .child(
                                ui::ghost("bots-linear-sync", text::SYNC_NOW_BTN.get())
                                    .debug_selector(|| "bots-linear-sync".into())
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.trigger_sync_now(
                                            bot_sync.clone(),
                                            Some(ExternalSource::Linear),
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                ui::secondary("bots-linear-save", text::SAVE_CONNECTOR_BTN.get())
                                    .debug_selector(|| "bots-linear-save".into())
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Err(err) = this
                                            .connectors
                                            .validate_connector_inputs(ExternalSource::Linear, cx)
                                        {
                                            this.error = Some(SharedString::from(err));
                                            this.notice = None;
                                            cx.notify();
                                            return;
                                        }
                                        let next_c = this.collect_live_connector_inputs(
                                            &bot_save,
                                            &c_save,
                                            ExternalSource::Linear,
                                            cx,
                                        );
                                        this.save_connectors_config(bot_save.clone(), next_c, cx);
                                    })),
                            ),
                    ),
            )
    }

    pub(super) fn render_composio_card(
        &self,
        bot: &BotConfig,
        c: &BotConnectorConfig,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let (cp_state, cp_status) = self.status_for(ExternalSource::Composio, c.composio.enabled);
        let (cp_tone, cp_label) = health_badge_spec(cp_state);
        let busy = self.connectors.busy;
        let entity = cx.entity();
        let bot_toggle = bot.id.clone();
        let bot_secret = bot.id.clone();
        let bot_clear = bot.id.clone();
        let bot_refresh = bot.id.clone();
        let bot_test = bot.id.clone();
        let c_toggle = c.clone();
        let c_secret = c.clone();
        let c_clear = c.clone();

        let apps_heading = text::COMPOSIO_APPS_LABEL.format(&[
            ("selected", &c.composio.enabled_apps.len().to_string()),
            ("total", &COMPOSIO_CURATED_APPS.len().to_string()),
        ]);
        let mut apps_grid = div()
            .id("bots-composio-apps-grid")
            .debug_selector(|| "bots-composio-apps-grid".into())
            .flex()
            .flex_wrap()
            .gap_1p5();
        for app in COMPOSIO_CURATED_APPS {
            let selected = c.composio.enabled_apps.iter().any(|s| s == app.slug);
            let bot_app = bot.id.clone();
            let bot_connect = bot.id.clone();
            let c_app = c.clone();
            let slug = app.slug;
            let aid = format!("bots-composio-app-{slug}");
            let asel = aid.clone();
            apps_grid = apps_grid.child(
                div()
                    .flex()
                    .items_center()
                    .gap_0p5()
                    .child(
                        ui::segment(p, SharedString::from(aid), app.name, selected)
                            .debug_selector(move || asel.clone())
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let Some(mut next_c) = this.collect_valid_connector_inputs(
                                    &bot_app,
                                    &c_app,
                                    ExternalSource::Composio,
                                    cx,
                                ) else {
                                    return;
                                };
                                if next_c.composio.enabled_apps.iter().any(|s| s == slug) {
                                    next_c.composio.enabled_apps.retain(|s| s != slug);
                                } else {
                                    next_c.composio.enabled_apps.push(slug.to_owned());
                                }
                                this.save_connectors_config(bot_app.clone(), next_c, cx);
                            })),
                    )
                    .when(selected && c.composio.api_key_secret_ref.is_some(), |d| {
                        d.child(
                            ui::ghost(
                                SharedString::from(format!("bots-composio-connect-{slug}")),
                                text::COMPOSIO_CONNECT_BTN.get(),
                            )
                            .disabled(busy)
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.start_composio_connect(
                                        bot_connect.clone(),
                                        slug.to_owned(),
                                        cx,
                                    );
                                },
                            )),
                        )
                    }),
            );
        }

        let mut conns_box = div().flex().flex_col().gap_1();
        if !self.connectors.composio_connections.is_empty() {
            let heading = text::COMPOSIO_CONNECTIONS_HEADING
                .format(&[("n", &self.connectors.composio_connections.len().to_string())]);
            conns_box = conns_box.child(
                div()
                    .text_size(ui::TEXT_XS)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.muted_foreground)
                    .child(heading),
            );
            for (cidx, conn) in self.connectors.composio_connections.iter().enumerate() {
                let bot_disc = bot.id.clone();
                let cid = conn.id.clone();
                let acct = conn.account_label.as_deref().unwrap_or(&conn.app_id);
                conns_box = conns_box.child(
                    div()
                        .w_full()
                        .px_2p5()
                        .py_1()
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
                                .truncate()
                                .text_size(ui::TEXT_XS)
                                .text_color(p.foreground)
                                .child(format!("{} — {} ({})", conn.app_id, acct, conn.status)),
                        )
                        .child(
                            ui::ghost(
                                SharedString::from(format!("bots-composio-disconnect-{cidx}")),
                                text::COMPOSIO_DISCONNECT_BTN.get(),
                            )
                            .disabled(busy)
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.disconnect_composio_account(
                                        bot_disc.clone(),
                                        cid.clone(),
                                        cx,
                                    );
                                },
                            )),
                        ),
                );
            }
        }

        ui::card(p)
            .id("bots-conn-composio")
            .debug_selector(|| "bots-conn-composio".into())
            .flex()
            .flex_col()
            .gap_2p5()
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
                        text::CONN_COMPOSIO.get(),
                        Some(text::CONN_COMPOSIO_DESC.get()),
                    ))
                    .child(
                        ui::controls().child(ui::badge(p, cp_tone, cp_label)).child(
                            ui::switch(
                                p,
                                "bots-composio-enable",
                                c.composio.enabled,
                                busy,
                                move |next, _, cx| {
                                    let bid = bot_toggle.clone();
                                    let base = c_toggle.clone();
                                    entity.update(cx, |this, cx| {
                                        let Some(mut next_c) = this.collect_valid_connector_inputs(
                                            &bid,
                                            &base,
                                            ExternalSource::Composio,
                                            cx,
                                        ) else {
                                            return;
                                        };
                                        next_c.composio.enabled = next;
                                        this.save_connectors_config(bid, next_c, cx);
                                    });
                                },
                            )
                            .aria_label(format!(
                                "{} {}",
                                text::CONN_COMPOSIO.get(),
                                text::ENABLE_LABEL.get()
                            )),
                        ),
                    ),
            )
            .children(Self::render_connector_status_meta(cp_status, p))
            .child(Self::render_secret_row(
                p,
                SecretRowSpec {
                    id_prefix: "composio-api-key",
                    label: text::COMPOSIO_API_KEY_LABEL.get(),
                    configured: c.composio.api_key_secret_ref.is_some(),
                },
                self.connectors.composio_api_key.as_ref(),
                busy,
                move |this, val, inp, cx| {
                    let Some(mut next_c) = this.collect_valid_connector_inputs(
                        &bot_secret,
                        &c_secret,
                        ExternalSource::Composio,
                        cx,
                    ) else {
                        return;
                    };
                    let sref = next_c
                        .composio
                        .api_key_secret_ref
                        .clone()
                        .unwrap_or_else(|| connector_secret_ref(bot_secret.as_str(), "composio"));
                    next_c.composio.api_key_secret_ref = Some(sref.clone());
                    this.save_connector_secret(bot_secret.clone(), sref, val, next_c, inp, cx);
                },
                c.composio.api_key_secret_ref.clone().map(|sref| {
                    Box::new(move |this: &mut View, cx: &mut Context<View>| {
                        let Some(mut next_c) = this.collect_valid_connector_inputs(
                            &bot_clear,
                            &c_clear,
                            ExternalSource::Composio,
                            cx,
                        ) else {
                            return;
                        };
                        next_c.composio.api_key_secret_ref = None;
                        this.delete_connector_secret(bot_clear.clone(), sref.clone(), next_c, cx);
                    }) as Box<dyn Fn(&mut View, &mut Context<View>)>
                }),
                cx,
            ))
            .child(
                div()
                    .text_size(ui::TEXT_XS)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.muted_foreground)
                    .child(apps_heading),
            )
            .child(apps_grid)
            .child(conns_box)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .child(
                        ui::ghost("bots-composio-refresh", hm::CONN_GITHUB_REFRESH.get())
                            .debug_selector(|| "bots-composio-refresh".into())
                            .icon(Icon::new(IconName::RefreshCw).size(px(12.)))
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.refresh_composio_connections(bot_refresh.clone(), cx);
                            })),
                    )
                    .child(
                        ui::ghost("bots-composio-test", text::TEST_CONNECTOR_BTN.get())
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.test_connector(bot_test.clone(), ExternalSource::Composio, cx);
                            })),
                    ),
            )
    }

    pub(super) fn render_access_requests_card(
        &self,
        bot_id: &BotId,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let busy = self.connectors.busy;
        let show_all = self.connectors.show_all_access_requests;
        let source_list: Vec<BotAccessRequest> = if show_all {
            self.all_access_requests.clone()
        } else {
            access_requests_for_bot(
                &self.connectors.bot_access_requests,
                &self.all_access_requests,
                bot_id,
            )
        };
        let pending_count = source_list
            .iter()
            .filter(|r| r.status == BotAccessRequestStatus::Pending)
            .count();
        let access_heading =
            text::ACCESS_REQUESTS_HEADING.format(&[("n", &pending_count.to_string())]);

        let scope_pills = ui::segmented_control(
            p,
            [
                (false, "bots-access-scope-bot", text::ACCESS_SCOPE_BOT.get()),
                (true, "bots-access-scope-all", text::ACCESS_SCOPE_ALL.get()),
            ]
            .into_iter()
            .map(|(all_val, id, label)| {
                ui::segment(p, id, label, show_all == all_val).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.connectors.show_all_access_requests = all_val;
                        cx.notify();
                    },
                ))
            }),
        );

        let pairing_row = div()
            .flex()
            .items_center()
            .gap_1p5()
            .children(
                self.connectors
                    .pairing_code_input
                    .as_ref()
                    .map(|i| div().flex_1().min_w_0().child(Input::new(i).small())),
            )
            .child(
                ui::secondary("bots-access-redeem", text::REDEEM_PAIRING_BTN.get())
                    .debug_selector(|| "bots-access-redeem".into())
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let inp = this.connectors.pairing_code_input.clone();
                        let code = inp
                            .as_ref()
                            .map(|i| i.read(cx).value().to_string())
                            .unwrap_or_default();
                        this.redeem_pairing_code(&code, inp, cx);
                    })),
            );

        let mut access_card = ui::card(p)
            .id("bots-access-requests")
            .debug_selector(|| "bots-access-requests".into())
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
                            .text_size(ui::TEXT_SM)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.foreground)
                            .child(access_heading),
                    )
                    .child(scope_pills),
            )
            .child(pairing_row);

        if source_list.is_empty() {
            access_card = access_card.child(
                div()
                    .text_size(ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .child(text::ACCESS_REQUESTS_EMPTY.get()),
            );
        } else {
            for (ridx, req) in source_list.iter().enumerate() {
                let token_approve = req.token.clone();
                let token_decline = req.token.clone();
                let (st_tone, st_label) = match req.status {
                    BotAccessRequestStatus::Pending => {
                        (ui::BadgeTone::Warning, text::ACCESS_PENDING.get())
                    }
                    BotAccessRequestStatus::Approved => {
                        (ui::BadgeTone::Success, text::ACCESS_APPROVED.get())
                    }
                    BotAccessRequestStatus::Declined => {
                        (ui::BadgeTone::Muted, text::ACCESS_DECLINED.get())
                    }
                };
                access_card = access_card.child(
                    div()
                        .id(SharedString::from(format!("bots-access-req-{ridx}")))
                        .debug_selector(move || format!("bots-access-req-{ridx}"))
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
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .flex_wrap()
                                .gap_1p5()
                                .when(show_all, |d| {
                                    d.child(ui::badge(
                                        p,
                                        ui::BadgeTone::Muted,
                                        req.bot_id.as_str().to_owned(),
                                    ))
                                })
                                .child(ui::badge(
                                    p,
                                    ui::BadgeTone::Neutral,
                                    Self::source_label(req.source),
                                ))
                                .child(ui::badge(p, st_tone, st_label))
                                .child(
                                    div()
                                        .min_w_0()
                                        .max_w_full()
                                        .truncate()
                                        .text_size(ui::TEXT_XS)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.foreground)
                                        .child(format!("{} ({})", req.sender_name, req.channel_id)),
                                ),
                        )
                        .when(req.status == BotAccessRequestStatus::Pending, |d| {
                            d.child(
                                ui::controls()
                                    .child(
                                        ui::primary(
                                            SharedString::from(format!(
                                                "bots-access-approve-{ridx}"
                                            )),
                                            text::ACCESS_APPROVE_BTN.get(),
                                        )
                                        .debug_selector(move || {
                                            format!("bots-access-approve-{ridx}")
                                        })
                                        .disabled(busy)
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                this.decide_access_request(
                                                    token_approve.clone(),
                                                    true,
                                                    cx,
                                                );
                                            }),
                                        ),
                                    )
                                    .child(
                                        ui::ghost(
                                            SharedString::from(format!(
                                                "bots-access-decline-{ridx}"
                                            )),
                                            text::ACCESS_DECLINE_BTN.get(),
                                        )
                                        .debug_selector(move || {
                                            format!("bots-access-decline-{ridx}")
                                        })
                                        .disabled(busy)
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                this.decide_access_request(
                                                    token_decline.clone(),
                                                    false,
                                                    cx,
                                                );
                                            }),
                                        ),
                                    ),
                            )
                        }),
                );
            }
        }
        access_card
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use krill_proto::bots::BotMember;

    use super::*;

    #[test]
    fn read_google_oauth_json_bounded_rejects_oversized_file() {
        let base = std::env::temp_dir().join(format!("krill-oauth-cap-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let ok_path = base.join("oauth.json");
        std::fs::write(&ok_path, r#"{"installed":{}}"#).unwrap();
        assert_eq!(
            read_google_oauth_json_bounded(&ok_path).unwrap(),
            r#"{"installed":{}}"#
        );

        let big_path = base.join("huge.json");
        let file = std::fs::File::create(&big_path).unwrap();
        file.set_len(u64::try_from(MAX_GOOGLE_OAUTH_JSON_BYTES).unwrap() + 1)
            .unwrap();
        drop(file);
        assert!(
            read_google_oauth_json_bounded(&big_path).is_err(),
            "oversized OAuth JSON must be rejected before reading"
        );

        std::fs::remove_file(&ok_path).ok();
        std::fs::remove_file(&big_path).ok();
        std::fs::remove_dir(&base).ok();
    }

    #[gpui::test]
    fn decide_access_and_redeem_pairing_refresh_bot_members_and_bot_switch_clears_secrets(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let bot_id = BotId::new("bot-1").unwrap();
        let bot = BotConfig::new(bot_id.clone(), "Ops", "claude", 1_700_000_000_000).unwrap();
        let bot_state = Arc::new(Mutex::new(bot));
        let req_state = Arc::new(Mutex::new(vec![BotAccessRequest {
            token: "tok-1".to_owned(),
            bot_id: bot_id.clone(),
            source: ExternalSource::Telegram,
            sender_id: "u-1".to_owned(),
            sender_name: "Alice".to_owned(),
            channel_id: "c-1".to_owned(),
            status: BotAccessRequestStatus::Pending,
            created_at: 1_700_000_000_000,
            decided_at: None,
        }]));
        let bs = bot_state.clone();
        let rs = req_state.clone();
        let rpc: super::super::BotRpcCall = Arc::new(move |req| match req {
            BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(vec![bs.lock().unwrap().clone()])),
            BotRpcRequest::GetBot { .. } => {
                Ok(BotRpcResponse::Bot(Box::new(bs.lock().unwrap().clone())))
            }
            BotRpcRequest::ListAccessRequests { .. } => {
                Ok(BotRpcResponse::AccessRequests(rs.lock().unwrap().clone()))
            }
            BotRpcRequest::DecideAccessRequest { token, approve } => {
                let mut reqs = rs.lock().unwrap();
                let r = reqs.iter_mut().find(|r| r.token == *token).unwrap();
                r.status = if *approve {
                    BotAccessRequestStatus::Approved
                } else {
                    BotAccessRequestStatus::Declined
                };
                if *approve {
                    bs.lock().unwrap().members.push(BotMember {
                        source: ExternalSource::Telegram,
                        id: "u-1".to_owned(),
                        name: "Alice".to_owned(),
                        workspace_id: None,
                    });
                }
                Ok(BotRpcResponse::AccessRequestDecided(r.clone()))
            }
            BotRpcRequest::RedeemPairingCode { .. } => {
                bs.lock().unwrap().members.push(BotMember {
                    source: ExternalSource::Slack,
                    id: "u-2".to_owned(),
                    name: "Bob".to_owned(),
                    workspace_id: Some("T1".to_owned()),
                });
                Ok(BotRpcResponse::AccessRequestDecided(BotAccessRequest {
                    token: "tok-pair".to_owned(),
                    bot_id: BotId::new("bot-1").unwrap(),
                    source: ExternalSource::Slack,
                    sender_id: "u-2".to_owned(),
                    sender_name: "Bob".to_owned(),
                    channel_id: "D1".to_owned(),
                    status: BotAccessRequestStatus::Approved,
                    created_at: 1_700_000_000_002,
                    decided_at: Some(1_700_000_000_002),
                }))
            }
            _ => Ok(BotRpcResponse::Ok),
        });

        let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx));
        vcx.run_until_parked();

        // Approve access request -> must re-fetch GetBot and refresh bot.members.
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.decide_access_request("tok-1".to_owned(), true, cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let members = &view.read(cx).selected_bot().unwrap().members;
            assert_eq!(members.len(), 1);
            assert_eq!(members[0].id, "u-1");
        });

        // Redeem pairing code -> must re-fetch GetBot and refresh bot.members.
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.redeem_pairing_code("PAIR-99", None, cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|_, cx| {
            let members = &view.read(cx).selected_bot().unwrap().members;
            assert_eq!(members.len(), 2);
            assert_eq!(members[1].id, "u-2");
        });

        // Fill all 8 connector secrets + pairing_code_input, then clear on bot switch.
        let sample = bot_state.lock().unwrap().clone();
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.ensure_connector_inputs(&sample, window, cx);
                for slot in [
                    &v.connectors.tg_token,
                    &v.connectors.slack_app_token,
                    &v.connectors.slack_bot_token,
                    &v.connectors.discord_token,
                    &v.connectors.google_oauth_json,
                    &v.connectors.github_token,
                    &v.connectors.linear_api_key,
                    &v.connectors.composio_api_key,
                    &v.connectors.pairing_code_input,
                ] {
                    slot.as_ref()
                        .unwrap()
                        .update(cx, |s, cx| s.set_value("secret-val", window, cx));
                }
            });
        });
        cx.update(|cx| {
            view.update(cx, View::clear_connector_inputs_on_bot_switch);
            let v = view.read(cx);
            for slot in [
                &v.connectors.tg_token,
                &v.connectors.slack_app_token,
                &v.connectors.slack_bot_token,
                &v.connectors.discord_token,
                &v.connectors.google_oauth_json,
                &v.connectors.github_token,
                &v.connectors.linear_api_key,
                &v.connectors.composio_api_key,
                &v.connectors.pairing_code_input,
            ] {
                assert!(
                    slot.as_ref().is_none_or(|i| i.read(cx).value().is_empty()),
                    "secret/pairing input must be cleared on bot switch"
                );
            }
        });
    }

    #[gpui::test]
    fn connector_dirty_guard_member_draft_validation_and_secret_rotation_rollback(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let bot_id = BotId::new("bot-1").unwrap();
        let mut bot = BotConfig::new(bot_id.clone(), "Ops", "claude", 1_700_000_000_000).unwrap();
        let existing_ref = connector_secret_ref(bot_id.as_str(), "telegram");
        bot.connectors.telegram.secret_ref = Some(existing_ref.clone());
        let bot_state = Arc::new(Mutex::new(bot));
        let fail_cfg = Arc::new(Mutex::new(true));
        let log: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));

        let bs = bot_state.clone();
        let fc = fail_cfg.clone();
        let lg = log.clone();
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
            BotRpcRequest::SetConnectorConfig { connectors, .. } => {
                lg.lock().unwrap().push("SetConnectorConfig");
                if *fc.lock().unwrap() {
                    Err("simulated config error".to_owned())
                } else {
                    let mut b = bs.lock().unwrap();
                    b.connectors = *connectors.clone();
                    Ok(BotRpcResponse::Bot(Box::new(b.clone())))
                }
            }
            _ => Ok(BotRpcResponse::Ok),
        });

        let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx));
        vcx.run_until_parked();

        // 1. Dirty guard & ActsFor::Member draft collection + numeric/poll validation (BOTS-7/13/25).
        let sample = bot_state.lock().unwrap().clone();
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.ensure_connector_inputs(&sample, window, cx);
                assert!(!v.connectors.has_dirty_inputs(cx));
                v.connectors.acts_for_member_draft.insert("tg");
                v.connectors
                    .tg_member
                    .as_ref()
                    .unwrap()
                    .update(cx, |s, cx| s.set_value("alice-42", window, cx));
                v.connectors
                    .tg_chats
                    .as_ref()
                    .unwrap()
                    .update(cx, |s, cx| s.set_value("not-a-number", window, cx));
                v.connectors
                    .google_poll
                    .as_ref()
                    .unwrap()
                    .update(cx, |s, cx| s.set_value("0", window, cx));

                assert!(v.connectors.has_dirty_inputs(cx));
                // Background reload marking needs_sync_from_bot must NOT overwrite dirty edits.
                v.connectors.needs_sync_from_bot = true;
                v.ensure_connector_inputs(&sample, window, cx);
                assert_eq!(
                    v.connectors.tg_member.as_ref().unwrap().read(cx).value(),
                    "alice-42"
                );
                assert!(
                    v.connectors
                        .validate_connector_inputs(ExternalSource::Telegram, cx)
                        .is_err()
                );
                assert!(
                    v.connectors
                        .validate_connector_inputs(ExternalSource::Google, cx)
                        .is_err()
                );

                let collected = v
                    .connectors
                    .collect_connector_inputs(&sample.connectors, cx);
                assert_eq!(
                    collected.telegram.acts_for,
                    ActsFor::Member("alice-42".to_owned()),
                    "collect_connector_inputs must preserve draft ActsFor::Member (BOTS-13)"
                );
            });
        });

        // 2. Rotating an existing secret when SetConnectorConfig fails must NOT delete it (BOTS-12).
        let base_c = bot_state.lock().unwrap().connectors.clone();
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.save_connector_secret(
                    bot_id.clone(),
                    existing_ref.clone(),
                    "rotated-tok",
                    base_c.clone(),
                    None,
                    cx,
                );
            });
        });
        vcx.run_until_parked();
        assert_eq!(
            *log.lock().unwrap(),
            vec!["SetSecret", "SetConnectorConfig"],
            "failed rotation of existing secret must not call DeleteSecret (BOTS-12)"
        );
        vcx.update(|_, cx| {
            assert_eq!(
                view.read(cx).error.as_deref(),
                Some("simulated config error"),
                "skipped rollback must report raw error without false ROLLBACK_NOTICE (BOTS-12)"
            );
        });

        // 3. delete_connector_secret clears config BEFORE DeleteSecret (BOTS-12).
        *fail_cfg.lock().unwrap() = false;
        log.lock().unwrap().clear();
        let mut cleared_c = bot_state.lock().unwrap().connectors.clone();
        cleared_c.telegram.secret_ref = None;
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.delete_connector_secret(bot_id.clone(), existing_ref, cleared_c, cx);
            });
        });
        vcx.run_until_parked();
        assert_eq!(
            *log.lock().unwrap(),
            vec!["SetConnectorConfig", "DeleteSecret"],
            "delete_connector_secret must clear config before DeleteSecret (BOTS-12)"
        );
    }

    #[test]
    fn access_requests_for_bot_chains_cache_dedupes_by_token_and_filters_bot() {
        let bot = BotId::new("bot-a").unwrap();
        let other = BotId::new("bot-b").unwrap();
        let req = |token: &str, bot_id: &BotId, status| BotAccessRequest {
            token: token.to_owned(),
            bot_id: bot_id.clone(),
            source: ExternalSource::Telegram,
            sender_id: "1".to_owned(),
            sender_name: "Ann".to_owned(),
            channel_id: "42".to_owned(),
            status,
            created_at: 1,
            decided_at: None,
        };
        // The per-bot fetch has not landed yet: the cross-bot cache still fills the card.
        let all = vec![
            req("t1", &bot, BotAccessRequestStatus::Pending),
            req("t2", &other, BotAccessRequestStatus::Pending),
        ];
        let got = access_requests_for_bot(&[], &all, &bot);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].token, "t1");

        // Both sources: per-bot entries win and tokens are not doubled.
        let per_bot = vec![
            req("t1", &bot, BotAccessRequestStatus::Approved),
            req("t3", &bot, BotAccessRequestStatus::Pending),
        ];
        let got = access_requests_for_bot(&per_bot, &all, &bot);
        let tokens: Vec<&str> = got.iter().map(|r| r.token.as_str()).collect();
        assert_eq!(tokens, vec!["t1", "t3"]);
        assert_eq!(got[0].status, BotAccessRequestStatus::Approved);
    }

    #[test]
    fn default_tracker_button_says_unset_when_already_default() {
        assert_eq!(
            default_tracker_button_label(false),
            text::DEFAULT_TRACKER_LABEL.get()
        );
        assert_eq!(
            default_tracker_button_label(true),
            misc_text::DEFAULT_TRACKER_UNSET.get()
        );
        assert_ne!(
            default_tracker_button_label(true),
            default_tracker_button_label(false)
        );
    }

    /// DESK-20: Enable, service pills, secret Save/Clear and other non-Save mutations validate
    /// numeric IDs and poll intervals first instead of silently dropping them.
    #[gpui::test]
    fn non_save_connector_mutations_reject_invalid_numbers_without_saving(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let bot_id = BotId::new("bot-v").unwrap();
        let bot = BotConfig::new(bot_id.clone(), "Ops", "claude", 1_700_000_000_000).unwrap();
        let saves = Arc::new(Mutex::new(0usize));
        let saves_rpc = saves.clone();
        let bot_rpc = bot.clone();
        let rpc: super::super::BotRpcCall = Arc::new(move |req| match req {
            BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(vec![bot_rpc.clone()])),
            BotRpcRequest::SetConnectorConfig { .. } => {
                *saves_rpc.lock().unwrap() += 1;
                Ok(BotRpcResponse::Bot(Box::new(bot_rpc.clone())))
            }
            _ => Ok(BotRpcResponse::Ok),
        });
        let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx));
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.ensure_connector_inputs(&bot, window, cx);
                v.connectors
                    .tg_chats
                    .as_ref()
                    .unwrap()
                    .update(cx, |s, cx| s.set_value("not-a-number", window, cx));
                v.connectors
                    .github_poll
                    .as_ref()
                    .unwrap()
                    .update(cx, |s, cx| s.set_value("0", window, cx));
                // A Member draft with no ID is the member row's own concern, not a blocker here.
                v.connectors.acts_for_member_draft.insert("slack");

                let tg = v.collect_valid_connector_inputs(
                    &bot_id,
                    &bot.connectors,
                    ExternalSource::Telegram,
                    cx,
                );
                assert!(tg.is_none(), "invalid Telegram IDs must block the mutation");
                assert_eq!(
                    v.error.as_deref(),
                    Some(text::ERR_INVALID_NUMERIC_IDS.get())
                );

                v.error = None;
                let gh = v.collect_valid_connector_inputs(
                    &bot_id,
                    &bot.connectors,
                    ExternalSource::GitHub,
                    cx,
                );
                assert!(gh.is_none(), "poll interval 0 must block the mutation");
                assert_eq!(v.error.as_deref(), Some(text::ERR_INVALID_POLL_SECS.get()));

                v.error = None;
                let slack = v.collect_valid_connector_inputs(
                    &bot_id,
                    &bot.connectors,
                    ExternalSource::Slack,
                    cx,
                );
                assert!(
                    slack.is_some(),
                    "other connectors' bad drafts do not block Slack"
                );
                assert!(v.error.is_none());
            });
        });
        vcx.run_until_parked();
        assert_eq!(*saves.lock().unwrap(), 0);
    }
}
