// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! 100% local Slack Socket Mode (`wss://`) + Web API connector.
//!
//! Opens an outbound WebSocket via `POST /apps.connections.open` using the app-level token
//! (`xapp-`), immediately ACKs every Socket Mode envelope (`{"envelope_id": ...}`), suppresses
//! bot self-echoes, routes `events_api` (`app_mention`, `message` DMs/threads) and `interactive`
//! (`block_actions` gate approvals), and sends outbound Web API calls (`chat.postMessage`,
//! `chat.update`, `reactions.add`) with the bot token (`xoxb-`).

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use krill_proto::bots::{
    BotConfig, BotConnectorStatus, BotConnectorTestResult, BotErrorCategory, BotId,
    ConnectorHealthState, ExternalSource,
};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::bots::connectors::policy_for_api_base;
use crate::bots::connectors::router::{
    ConversationRouter, DeliveryTarget, ItemAnswerCallbackOutcome, PlatformSender,
    ResumeCallbackOutcome, SLACK_RESUME_ACTION_ID, classify_error, encode_item_answer_callback,
    now_ms, sanitize_error_for_status,
};

/// Action ID prefix used on Slack Block Kit buttons for answering `NeedsYou` bot items.
pub const SLACK_ITEM_ANSWER_ACTION_PREFIX: &str = "krill_item_answer_";
const SLACK_MAX_BUTTON_LABEL_CHARS: usize = 75;
const SLACK_MAX_ACTIONS_PER_BLOCK: usize = 5;
use crate::bots::connectors::ws_client::{WsClient, WsEvent};
use crate::bots::connectors::{
    ConnectorBridge, INBOUND_DISPATCH_DRAIN_TIMEOUT, InboundDispatcher, InboundExternalMessage,
    StopFlag, WorkerDoneGuard, WorkerDoneSignal,
};
use crate::bots::http_client::{self, HttpRequest, SsrfPolicy};
use crate::session::lock;

/// Production Slack Web API base URL.
pub const DEFAULT_SLACK_API_BASE: &str = "https://slack.com/api";
/// Safe single-message length for Slack `chat.postMessage` / `chat.update`.
pub const SLACK_MAX_MESSAGE_CHARS: usize = 3_900;
const WORKER_STACK_SIZE: usize = 128 * 1024;
const API_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const WS_POLL_TIMEOUT: Duration = Duration::from_millis(100);
const DEDUP_RING_CAPACITY: usize = 256;
const MAX_SLACK_USER_CACHE: usize = 256;
const SLACK_USER_NEG_CACHE_TTL: Duration = Duration::from_secs(300);
const MAX_SLACK_RATE_RETRIES: usize = 2;
const AUTH_TEST_RETRY_COOLDOWN: Duration = Duration::from_secs(30);
const MAX_OUTBOUND_SLACK_FILE_BYTES: usize = 25 * 1024 * 1024;

#[derive(Clone)]
enum CachedSlackUser {
    Found(String),
    Failed(Instant),
}

/// Slack Web API HTTP client & [`PlatformSender`] implementation.
pub struct SlackSender {
    api_base: String,
    bot_token: Zeroizing<String>,
    ssrf_policy: SsrfPolicy,
    user_cache: Mutex<(VecDeque<String>, BTreeMap<String, CachedSlackUser>)>,
    stop: Option<Arc<StopFlag>>,
}

impl std::fmt::Debug for SlackSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlackSender")
            .field("api_base", &self.api_base)
            .finish_non_exhaustive()
    }
}

fn parse_slack_retry_after(resp: &http_client::HttpResponse) -> Duration {
    if let Some(raw_hdr) = resp.header("retry-after")
        && let Ok(secs) = raw_hdr.trim().parse::<f64>()
        && secs.is_finite()
    {
        return Duration::from_secs_f64(secs.clamp(0.05, 30.0));
    }
    Duration::from_secs(1)
}

impl SlackSender {
    #[must_use]
    pub fn new(api_base: &str, bot_token: Zeroizing<String>) -> Self {
        let base = api_base.trim_end_matches('/').to_owned();
        let ssrf_policy = policy_for_api_base(&base);
        Self {
            api_base: base,
            bot_token,
            ssrf_policy,
            user_cache: Mutex::new((VecDeque::new(), BTreeMap::new())),
            stop: None,
        }
    }

    pub(crate) fn with_stop(mut self, stop: Arc<StopFlag>) -> Self {
        self.stop = Some(stop);
        self
    }

    fn send_http(&self, req: &HttpRequest) -> io::Result<http_client::HttpResponse> {
        if let Some(ref stop) = self.stop {
            let slot = stop.register_socket_slot();
            http_client::send_interruptible(req, Some(stop.cancel_flag()), Some(slot.slot()))
        } else {
            http_client::send(req)
        }
    }

    fn wait_retry(&self, wait: Duration) -> io::Result<()> {
        if let Some(ref stop) = self.stop {
            if stop.wait(wait) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Slack request cancelled during retry wait",
                ));
            }
        } else {
            thread::sleep(wait);
        }
        Ok(())
    }

    fn send_with_rate_limit<F>(
        &self,
        mut make_req: F,
        transport_label: &str,
    ) -> io::Result<http_client::HttpResponse>
    where
        F: FnMut() -> io::Result<HttpRequest>,
    {
        for attempt in 0..=MAX_SLACK_RATE_RETRIES {
            let req = make_req()?;
            let resp = self
                .send_http(&req)
                .map_err(|err| io::Error::new(err.kind(), transport_label.to_owned()))?;
            if resp.status == 429 && attempt < MAX_SLACK_RATE_RETRIES {
                let wait = parse_slack_retry_after(&resp);
                self.wait_retry(wait)?;
                continue;
            }
            return Ok(resp);
        }
        Err(io::Error::other("Slack API retry limit reached"))
    }

    fn post_api(&self, method: &str, token: &str, payload: &Value) -> io::Result<Value> {
        let body = serde_json::to_vec(payload).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "failed to encode Slack API payload",
            )
        })?;
        let url = format!("{}/{method}", self.api_base);
        let label = format!("Slack {method} transport error");
        let resp = self.send_with_rate_limit(
            || {
                Ok(HttpRequest::post_json(url.clone(), body.clone())
                    .with_header("Authorization", format!("Bearer {token}"))
                    .with_timeout(API_REQUEST_TIMEOUT)
                    .with_ssrf_policy(self.ssrf_policy))
            },
            &label,
        )?;
        let parsed: Value = resp
            .json()
            .unwrap_or_else(|_| json!({"ok": false, "error": format!("HTTP {}", resp.status)}));
        if resp.is_success() && parsed.get("ok").and_then(Value::as_bool) == Some(true) {
            Ok(parsed)
        } else {
            let err_code = parsed
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("slack_api_error");
            let status = resp.status;
            Err(io::Error::other(format!(
                "HTTP {status}: {}",
                sanitize_error_for_status(err_code)
            )))
        }
    }

    fn get_api(&self, method_and_query: &str, token: &str) -> io::Result<Value> {
        let url = format!("{}/{method_and_query}", self.api_base);
        let resp = self.send_with_rate_limit(
            || {
                Ok(HttpRequest::get(url.clone())
                    .with_header("Authorization", format!("Bearer {token}"))
                    .with_timeout(API_REQUEST_TIMEOUT)
                    .with_ssrf_policy(self.ssrf_policy))
            },
            "Slack API transport error",
        )?;
        let parsed: Value = resp
            .json()
            .unwrap_or_else(|_| json!({"ok": false, "error": format!("HTTP {}", resp.status)}));
        if resp.is_success() && parsed.get("ok").and_then(Value::as_bool) == Some(true) {
            Ok(parsed)
        } else {
            let err_code = parsed
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("slack_api_error");
            Err(io::Error::other(format!(
                "HTTP {}: {}",
                resp.status,
                sanitize_error_for_status(err_code)
            )))
        }
    }

    fn insert_user_cache(&self, user_id: &str, entry: CachedSlackUser) {
        let mut cache = lock(&self.user_cache);
        if !cache.1.contains_key(user_id) && cache.0.len() >= MAX_SLACK_USER_CACHE {
            if let Some(evicted) = cache.0.pop_front() {
                cache.1.remove(&evicted);
            }
        } else {
            cache.0.retain(|u| u != user_id);
        }
        cache.0.push_back(user_id.to_owned());
        cache.1.insert(user_id.to_owned(), entry);
    }

    /// Resolves a human-readable Slack sender display name via bounded LRU cache over `users.info`
    /// with TTL negative caching so missing `users:read` scope never stalls every message.
    #[must_use]
    pub fn resolve_sender_name(&self, user_id: &str) -> String {
        {
            let mut cache = lock(&self.user_cache);
            if let Some(cached) = cache.1.get(user_id).cloned() {
                match cached {
                    CachedSlackUser::Found(name) => {
                        cache.0.retain(|u| u != user_id);
                        cache.0.push_back(user_id.to_owned());
                        return name;
                    }
                    CachedSlackUser::Failed(failed_at)
                        if failed_at.elapsed() < SLACK_USER_NEG_CACHE_TTL =>
                    {
                        return user_id.to_owned();
                    }
                    CachedSlackUser::Failed(_) => {
                        cache.1.remove(user_id);
                        cache.0.retain(|u| u != user_id);
                    }
                }
            }
        }
        let query = format!("users.info?user={}", http_client::percent_encode(user_id));
        let resolved = self
            .get_api(&query, self.bot_token.as_str())
            .ok()
            .and_then(|v| {
                let u = v.get("user")?;
                let display = u
                    .get("profile")
                    .and_then(|p| p.get("display_name"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let real = u
                    .get("real_name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let name = u
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                display.or(real).or(name).map(ToOwned::to_owned)
            });
        if let Some(name) = resolved {
            self.insert_user_cache(user_id, CachedSlackUser::Found(name.clone()));
            return name;
        }
        self.insert_user_cache(user_id, CachedSlackUser::Failed(Instant::now()));
        user_id.to_owned()
    }

    /// Calls `POST /apps.connections.open` using the app-level `xapp-` token to obtain a Socket Mode URL.
    pub fn open_socket_mode_url(&self, app_token: &str) -> io::Result<String> {
        let parsed = self.post_api("apps.connections.open", app_token, &json!({}))?;
        parsed
            .get("url")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(ToOwned::to_owned)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Slack apps.connections.open omitted websocket url",
                )
            })
    }

    /// Calls `POST /auth.test` with the bot token to discover our own `user_id` and team label.
    pub fn auth_test(&self) -> io::Result<(Option<String>, Option<String>)> {
        let parsed = self.post_api("auth.test", self.bot_token.as_str(), &json!({}))?;
        let bot_user_id = parsed
            .get("user_id")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let team = parsed
            .get("team")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        Ok((bot_user_id, team))
    }

    /// Runs an on-demand connectivity check for `TestConnector` validating both bot (`xoxb-`) and
    /// Socket Mode app (`xapp-`) tokens.
    #[must_use]
    pub fn test_connection_with_app_token(&self, app_token: &str) -> BotConnectorTestResult {
        let team = match self.auth_test() {
            Ok((_uid, team)) => team,
            Err(err) => {
                return BotConnectorTestResult {
                    source: ExternalSource::Slack,
                    ok: false,
                    account_label: None,
                    detail: sanitize_error_for_status(&err.to_string()),
                };
            }
        };
        if let Err(err) = self.open_socket_mode_url(app_token) {
            return BotConnectorTestResult {
                source: ExternalSource::Slack,
                ok: false,
                account_label: None,
                detail: format!(
                    "Slack Socket Mode app token (xapp-) check failed: {}",
                    sanitize_error_for_status(&err.to_string())
                ),
            };
        }
        BotConnectorTestResult {
            source: ExternalSource::Slack,
            ok: true,
            account_label: team.clone(),
            detail: format!(
                "Connected to Slack ({})",
                team.unwrap_or_else(|| "auth.test ok".to_owned())
            ),
        }
    }

    /// Runs an on-demand connectivity check for `TestConnector` (bot token only).
    #[must_use]
    pub fn test_connection(&self) -> BotConnectorTestResult {
        match self.auth_test() {
            Ok((_uid, team)) => BotConnectorTestResult {
                source: ExternalSource::Slack,
                ok: true,
                account_label: team.clone(),
                detail: format!(
                    "Connected to Slack ({})",
                    team.unwrap_or_else(|| "auth.test ok".to_owned())
                ),
            },
            Err(err) => BotConnectorTestResult {
                source: ExternalSource::Slack,
                ok: false,
                account_label: None,
                detail: sanitize_error_for_status(&err.to_string()),
            },
        }
    }
    /// Builds Slack Block Kit blocks attaching an interactive `Resume` button to a failed or
    /// interrupted status message (Orca #47233, #47898).
    #[must_use]
    pub fn build_failure_blocks(text: &str, resume_action_value: &str) -> Value {
        json!([
            {
                "type": "section",
                "text": {
                    "type": "mrkdwn",
                    "text": text
                }
            },
            {
                "type": "actions",
                "elements": [
                    {
                        "type": "button",
                        "text": {
                            "type": "plain_text",
                            "text": "Resume"
                        },
                        "action_id": SLACK_RESUME_ACTION_ID,
                        "value": resume_action_value
                    }
                ]
            }
        ])
    }

    /// Updates an existing Slack message in place and clears any interactive Block Kit buttons.
    pub fn edit_message_clearing_blocks(
        &self,
        target: &DeliveryTarget,
        message_id: &str,
        text: &str,
    ) -> io::Result<()> {
        let payload = json!({
            "channel": target.channel_id,
            "ts": message_id,
            "text": text,
            "blocks": [],
        });
        self.post_api("chat.update", self.bot_token.as_str(), &payload)?;
        Ok(())
    }

    /// Truncates a Slack Block Kit button label safely to 75 Unicode scalar values.
    #[must_use]
    pub fn truncate_button_label(raw: &str) -> String {
        let trimmed = raw.trim();
        if trimmed.chars().count() <= SLACK_MAX_BUTTON_LABEL_CHARS {
            return trimmed.to_owned();
        }
        let mut out: String = trimmed
            .chars()
            .take(SLACK_MAX_BUTTON_LABEL_CHARS.saturating_sub(1))
            .collect();
        out.push('\u{2026}');
        out
    }

    /// Builds Slack Block Kit blocks for a `NeedsYou` [`krill_proto::bots::BotItem`] question card.
    /// - Chunks options into groups of at most 5 buttons per `actions` block.
    /// - Truncates button labels to 75 characters.
    /// - Marks the recommended option with `"style": "primary"`.
    /// - Renders answered/settled items as checkmark context text with no interactive buttons.
    #[must_use]
    pub fn build_item_question_blocks(item: &krill_proto::bots::BotItem) -> Value {
        let mut blocks: Vec<Value> = Vec::new();
        blocks.push(json!({
            "type": "section",
            "text": {
                "type": "mrkdwn",
                "text": format!("*#{} — {}*", item.number, item.title)
            }
        }));

        let ask_event = item.events.iter().rev().find(|ev| !ev.decisions.is_empty());

        if item.status != krill_proto::bots::BotItemStatus::NeedsYou {
            let answer_summary = item
                .events
                .iter()
                .rev()
                .find(|ev| {
                    matches!(ev.actor, krill_proto::bots::BotItemActor::Owner { .. })
                        && !ev.text.trim().is_empty()
                })
                .map_or("Answered", |ev| ev.text.trim());
            blocks.push(json!({
                "type": "context",
                "elements": [
                    {
                        "type": "mrkdwn",
                        "text": format!(":white_check_mark: {answer_summary}")
                    }
                ]
            }));
            return json!(blocks);
        }

        let Some(ask_ev) = ask_event else {
            return json!(blocks);
        };
        if !ask_ev.text.trim().is_empty()
            && ask_ev
                .decisions
                .first()
                .is_none_or(|d| d.question.trim() != ask_ev.text.trim())
        {
            blocks.push(json!({
                "type": "context",
                "elements": [
                    {
                        "type": "mrkdwn",
                        "text": ask_ev.text.trim()
                    }
                ]
            }));
        }

        for (d_idx, decision) in ask_ev.decisions.iter().enumerate() {
            let answered_text = item.events.iter().find_map(|ev| {
                if ev.id <= ask_ev.id
                    || !matches!(ev.actor, krill_proto::bots::BotItemActor::Owner { .. })
                {
                    return None;
                }
                let q_prefix = format!("[d{d_idx}]");
                if ev.text.contains(&q_prefix) || ev.text.contains(decision.question.trim()) {
                    Some(ev.text.trim().to_owned())
                } else {
                    None
                }
            });
            if let Some(ans) = answered_text {
                blocks.push(json!({
                    "type": "context",
                    "elements": [
                        {
                            "type": "mrkdwn",
                            "text": format!(":white_check_mark: *{}* — {ans}", decision.question.trim())
                        }
                    ]
                }));
                continue;
            }
            blocks.push(json!({
                "type": "section",
                "text": {
                    "type": "mrkdwn",
                    "text": decision.question.trim()
                }
            }));
            let mut buttons: Vec<Value> = Vec::with_capacity(decision.options.len());
            for (o_idx, opt) in decision.options.iter().enumerate() {
                let label = Self::truncate_button_label(opt);
                let mut btn = json!({
                    "type": "button",
                    "text": {
                        "type": "plain_text",
                        "text": label
                    },
                    "action_id": format!("{SLACK_ITEM_ANSWER_ACTION_PREFIX}{d_idx}_{o_idx}"),
                    "value": encode_item_answer_callback(&item.uid, d_idx, o_idx)
                });
                if decision.recommended == Some(o_idx)
                    && let Some(obj) = btn.as_object_mut()
                {
                    obj.insert("style".to_owned(), json!("primary"));
                }
                buttons.push(btn);
            }
            for chunk in buttons.chunks(SLACK_MAX_ACTIONS_PER_BLOCK) {
                blocks.push(json!({
                    "type": "actions",
                    "elements": chunk
                }));
            }
        }
        json!(blocks)
    }
}

impl PlatformSender for SlackSender {
    fn source(&self) -> ExternalSource {
        ExternalSource::Slack
    }

    fn max_chunk_chars(&self) -> usize {
        SLACK_MAX_MESSAGE_CHARS
    }

    fn send_message(&self, target: &DeliveryTarget, text: &str) -> io::Result<String> {
        let mut payload = json!({
            "channel": target.channel_id,
            "text": text,
        });
        if let Some(ref ts) = target.thread_id
            && !ts.trim().is_empty()
            && let Some(obj) = payload.as_object_mut()
        {
            obj.insert("thread_ts".to_owned(), json!(ts));
        }
        let parsed = self.post_api("chat.postMessage", self.bot_token.as_str(), &payload)?;
        let ts = parsed
            .get("ts")
            .and_then(Value::as_str)
            .unwrap_or("0")
            .to_owned();
        Ok(ts)
    }

    fn edit_message(
        &self,
        target: &DeliveryTarget,
        message_id: &str,
        text: &str,
    ) -> io::Result<()> {
        let payload = json!({
            "channel": target.channel_id,
            "ts": message_id,
            "text": text,
        });
        self.post_api("chat.update", self.bot_token.as_str(), &payload)?;
        Ok(())
    }

    fn send_blocks(
        &self,
        target: &DeliveryTarget,
        text: &str,
        blocks: &Value,
    ) -> io::Result<String> {
        let mut payload = json!({
            "channel": target.channel_id,
            "text": text,
            "blocks": blocks,
        });
        if let Some(ref ts) = target.thread_id
            && !ts.trim().is_empty()
            && let Some(obj) = payload.as_object_mut()
        {
            obj.insert("thread_ts".to_owned(), json!(ts));
        }
        let parsed = self.post_api("chat.postMessage", self.bot_token.as_str(), &payload)?;
        let ts = parsed
            .get("ts")
            .and_then(Value::as_str)
            .unwrap_or("0")
            .to_owned();
        Ok(ts)
    }

    fn edit_blocks(
        &self,
        target: &DeliveryTarget,
        message_id: &str,
        text: &str,
        blocks: &Value,
    ) -> io::Result<()> {
        let payload = json!({
            "channel": target.channel_id,
            "ts": message_id,
            "text": text,
            "blocks": blocks,
        });
        self.post_api("chat.update", self.bot_token.as_str(), &payload)?;
        Ok(())
    }

    fn send_failure_message(
        &self,
        target: &DeliveryTarget,
        text: &str,
        resume_action_value: Option<&str>,
    ) -> io::Result<String> {
        let mut payload = json!({
            "channel": target.channel_id,
            "text": text,
        });
        if let Some(ref ts) = target.thread_id
            && !ts.trim().is_empty()
            && let Some(obj) = payload.as_object_mut()
        {
            obj.insert("thread_ts".to_owned(), json!(ts));
        }
        if let Some(resume_val) = resume_action_value.filter(|s| !s.trim().is_empty())
            && let Some(obj) = payload.as_object_mut()
        {
            obj.insert(
                "blocks".to_owned(),
                Self::build_failure_blocks(text, resume_val),
            );
        }
        let parsed = self.post_api("chat.postMessage", self.bot_token.as_str(), &payload)?;
        let ts = parsed
            .get("ts")
            .and_then(Value::as_str)
            .unwrap_or("0")
            .to_owned();
        Ok(ts)
    }

    fn edit_failure_message(
        &self,
        target: &DeliveryTarget,
        message_id: &str,
        text: &str,
        resume_action_value: Option<&str>,
    ) -> io::Result<()> {
        let mut payload = json!({
            "channel": target.channel_id,
            "ts": message_id,
            "text": text,
        });
        if let Some(resume_val) = resume_action_value.filter(|s| !s.trim().is_empty())
            && let Some(obj) = payload.as_object_mut()
        {
            obj.insert(
                "blocks".to_owned(),
                Self::build_failure_blocks(text, resume_val),
            );
        }
        self.post_api("chat.update", self.bot_token.as_str(), &payload)?;
        Ok(())
    }

    fn add_reaction(
        &self,
        target: &DeliveryTarget,
        message_id: &str,
        reaction: &str,
    ) -> io::Result<()> {
        let clean = reaction.trim().trim_matches(':');
        if clean.is_empty() {
            return Ok(());
        }
        let payload = json!({
            "channel": target.channel_id,
            "timestamp": message_id,
            "name": clean,
        });
        match self.post_api("reactions.add", self.bot_token.as_str(), &payload) {
            Ok(_) => Ok(()),
            Err(err) if err.to_string().contains("already_reacted") => Ok(()),
            Err(err) => Err(err),
        }
    }

    fn send_files(
        &self,
        target: &DeliveryTarget,
        files: &[String],
        caption: Option<&str>,
    ) -> io::Result<Option<String>> {
        let mut uploaded: Vec<Value> = Vec::with_capacity(files.len());
        for raw_path in files {
            let path = Path::new(raw_path);
            let meta = fs::symlink_metadata(path)?;
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("refusing non-regular attachment: {raw_path}"),
                ));
            }
            if usize::try_from(meta.len()).unwrap_or(usize::MAX) > MAX_OUTBOUND_SLACK_FILE_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "attachment exceeds 25 MiB Slack limit",
                ));
            }
            let bytes = fs::read(path)?;
            let filename = path.file_name().map_or_else(
                || "attachment.bin".to_owned(),
                |n| n.to_string_lossy().into_owned(),
            );
            let len_str = bytes.len().to_string();
            let get_url_endpoint = format!("{}/files.getUploadURLExternal", self.api_base);
            let url_resp = self.send_with_rate_limit(
                || {
                    Ok(HttpRequest::post_form(
                        get_url_endpoint.clone(),
                        &[
                            ("filename", filename.as_str()),
                            ("length", len_str.as_str()),
                        ],
                    )
                    .with_header(
                        "Authorization",
                        format!("Bearer {}", self.bot_token.as_str()),
                    )
                    .with_timeout(API_REQUEST_TIMEOUT)
                    .with_ssrf_policy(self.ssrf_policy))
                },
                "Slack files.getUploadURLExternal failed",
            )?;
            let url_json: Value = url_resp.json().unwrap_or(Value::Null);
            if !(url_resp.is_success() && url_json.get("ok").and_then(Value::as_bool) == Some(true))
            {
                return Err(io::Error::other(
                    url_json.get("error").and_then(Value::as_str).map_or_else(
                        || format!("HTTP {}", url_resp.status),
                        sanitize_error_for_status,
                    ),
                ));
            }
            let upload_url = url_json
                .get("upload_url")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "missing Slack upload_url")
                })?;
            let file_id = url_json
                .get("file_id")
                .and_then(Value::as_str)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing Slack file_id"))?
                .to_owned();

            let up_resp = self.send_with_rate_limit(
                || {
                    Ok(HttpRequest::new(http_client::HttpMethod::Post, upload_url)
                        .with_header("Content-Type", "application/octet-stream")
                        .with_body(bytes.clone())
                        .with_timeout(API_REQUEST_TIMEOUT)
                        .with_ssrf_policy(self.ssrf_policy))
                },
                "Slack external file upload failed",
            )?;
            if !up_resp.is_success() {
                return Err(io::Error::other(format!(
                    "Slack upload returned HTTP {}",
                    up_resp.status
                )));
            }
            uploaded.push(json!({ "id": file_id, "title": filename }));
        }
        if uploaded.is_empty() {
            return Ok(None);
        }
        let last_id = uploaded
            .last()
            .and_then(|v| v.get("id"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let mut complete_payload = json!({
            "files": uploaded,
            "channel_id": target.channel_id,
        });
        if let Some(ref ts) = target.thread_id
            && !ts.trim().is_empty()
            && let Some(obj) = complete_payload.as_object_mut()
        {
            obj.insert("thread_ts".to_owned(), json!(ts));
        }
        if let Some(cap) = caption.filter(|c| !c.trim().is_empty())
            && let Some(obj) = complete_payload.as_object_mut()
        {
            obj.insert("initial_comment".to_owned(), json!(cap));
        }
        self.post_api(
            "files.completeUploadExternal",
            self.bot_token.as_str(),
            &complete_payload,
        )?;
        Ok(last_id)
    }
}

/// Spawns a 128 KiB Slack Socket Mode worker thread for `bot`.
pub(crate) fn spawn_slack_worker(
    bot: BotConfig,
    app_token: Zeroizing<String>,
    sender: Arc<SlackSender>,
    bridge: Arc<dyn ConnectorBridge>,
    router: Arc<ConversationRouter>,
    stop: Arc<StopFlag>,
    done: Arc<WorkerDoneSignal>,
) -> io::Result<JoinHandle<()>> {
    let thread_name = format!("bot-slack-{}", bot.slug.as_str());
    thread::Builder::new()
        .name(thread_name)
        .stack_size(WORKER_STACK_SIZE)
        .spawn(move || {
            let _done_guard = WorkerDoneGuard::new(done);
            let bot_id = bot.id.clone();
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_slack_loop(&bot, &app_token, &sender, &bridge, &router, &stop);
            }));
            if outcome.is_err() {
                tracing::warn!(
                    bot_id = bot_id.as_str(),
                    source = "slack",
                    "slack socket mode worker panicked; isolated"
                );
                bridge.update_connector_status(BotConnectorStatus {
                    bot_id,
                    source: ExternalSource::Slack,
                    enabled: true,
                    connected: false,
                    state: ConnectorHealthState::Error,
                    account_label: None,
                    last_sync_ms: None,
                    last_error: Some("connector worker panicked".to_owned()),
                    error_category: Some(BotErrorCategory::AgentError),
                });
            }
        })
}

#[derive(Debug, Clone, Copy)]
struct SlackLoopTimings {
    ping_interval: Duration,
    pong_timeout: Duration,
    healthy_uptime: Duration,
    initial_backoff_ms: u64,
    max_backoff_ms: u64,
    auth_retry_cooldown: Duration,
}

const DEFAULT_SLACK_TIMINGS: SlackLoopTimings = SlackLoopTimings {
    ping_interval: Duration::from_secs(30),
    pong_timeout: Duration::from_secs(20),
    healthy_uptime: Duration::from_secs(30),
    initial_backoff_ms: 1_000,
    max_backoff_ms: 30_000,
    auth_retry_cooldown: AUTH_TEST_RETRY_COOLDOWN,
};

struct SlackAuthCache {
    bot_user_id: Option<String>,
    account_label: Option<String>,
    last_attempt: Option<Instant>,
    retry_cooldown: Duration,
}

impl SlackAuthCache {
    fn refresh_if_needed(self_arc: &Arc<Mutex<Self>>, sender: &SlackSender) -> Option<String> {
        let should_try = {
            let mut g = lock(self_arc);
            if let Some(ref uid) = g.bot_user_id {
                return Some(uid.clone());
            }
            let due = g
                .last_attempt
                .is_none_or(|t| t.elapsed() >= g.retry_cooldown);
            if due {
                g.last_attempt = Some(Instant::now());
            }
            due
        };
        if !should_try {
            return None;
        }
        if let Ok((uid, team)) = sender.auth_test() {
            let mut g = lock(self_arc);
            if g.bot_user_id.is_none() {
                g.bot_user_id = uid;
            }
            if g.account_label.is_none() {
                g.account_label = team;
            }
            return g.bot_user_id.clone();
        }
        None
    }

    fn account_label(self_arc: &Arc<Mutex<Self>>) -> Option<String> {
        lock(self_arc).account_label.clone()
    }
}

fn slack_event_dispatch_key(payload: &Value) -> String {
    let Some(event) = payload.get("event") else {
        return "ev:none".to_owned();
    };
    let channel_id = event
        .get("channel")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let channel_type = event
        .get("channel_type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let is_dm = channel_type == "im" || channel_id.starts_with('D');
    let thread_ts = event.get("thread_ts").and_then(Value::as_str);
    let ts = event.get("ts").and_then(Value::as_str);
    if is_dm && thread_ts.is_none() {
        format!("ev:{channel_id}:dm")
    } else {
        format!("ev:{channel_id}:{}", thread_ts.or(ts).unwrap_or_default())
    }
}

fn run_slack_loop(
    bot: &BotConfig,
    app_token: &Zeroizing<String>,
    sender: &Arc<SlackSender>,
    bridge: &Arc<dyn ConnectorBridge>,
    router: &Arc<ConversationRouter>,
    stop: &Arc<StopFlag>,
) {
    run_slack_loop_with_timings(
        bot,
        app_token,
        sender,
        bridge,
        router,
        stop,
        DEFAULT_SLACK_TIMINGS,
    );
}

fn run_slack_loop_with_timings(
    bot: &BotConfig,
    app_token: &Zeroizing<String>,
    sender: &Arc<SlackSender>,
    bridge: &Arc<dyn ConnectorBridge>,
    router: &Arc<ConversationRouter>,
    stop: &Arc<StopFlag>,
    timings: SlackLoopTimings,
) {
    let (init_uid, init_label) = sender.auth_test().unwrap_or((None, None));
    let auth_cache = Arc::new(Mutex::new(SlackAuthCache {
        bot_user_id: init_uid,
        account_label: init_label,
        last_attempt: Some(Instant::now()),
        retry_cooldown: timings.auth_retry_cooldown,
    }));
    let seen_events = Arc::new(Mutex::new(VecDeque::<String>::with_capacity(
        DEDUP_RING_CAPACITY,
    )));
    let dispatcher = InboundDispatcher::new(format!("bot-slack-{}", bot.slug.as_str()));
    let interactive_seq = AtomicU64::new(1);
    let mut backoff_ms: u64 = timings.initial_backoff_ms;
    let mut consecutive_disconnects: u32 = 0;

    while !stop.is_stopped() {
        report_status(
            bridge,
            &bot.id,
            false,
            ConnectorHealthState::Connecting,
            SlackAuthCache::account_label(&auth_cache),
            None,
            None,
            None,
        );

        let ws_url = match sender.open_socket_mode_url(app_token.as_str()) {
            Ok(url) => url,
            Err(err) => {
                if stop.is_stopped() {
                    break;
                }
                let raw = err.to_string();
                let cat = classify_error(&raw);
                report_status(
                    bridge,
                    &bot.id,
                    false,
                    ConnectorHealthState::Error,
                    SlackAuthCache::account_label(&auth_cache),
                    None,
                    Some(sanitize_error_for_status(&raw)),
                    Some(cat),
                );
                if stop.wait(Duration::from_millis(backoff_ms)) {
                    break;
                }
                backoff_ms = backoff_ms.saturating_mul(2).min(timings.max_backoff_ms);
                continue;
            }
        };

        let ws_connect_slot = stop.register_socket_slot();
        let ws_res = WsClient::connect_with_policy_interruptible(
            &ws_url,
            &[],
            WS_CONNECT_TIMEOUT,
            sender.ssrf_policy,
            Some(stop.cancel_flag()),
            Some(ws_connect_slot.slot()),
        );
        drop(ws_connect_slot);

        let mut ws = match ws_res {
            Ok(client) => client,
            Err(err) => {
                if stop.is_stopped() {
                    break;
                }
                let raw = err.to_string();
                let cat = classify_error(&raw);
                report_status(
                    bridge,
                    &bot.id,
                    false,
                    ConnectorHealthState::Error,
                    SlackAuthCache::account_label(&auth_cache),
                    None,
                    Some(sanitize_error_for_status(&raw)),
                    Some(cat),
                );
                if stop.wait(Duration::from_millis(backoff_ms)) {
                    break;
                }
                backoff_ms = backoff_ms.saturating_mul(2).min(timings.max_backoff_ms);
                continue;
            }
        };

        if lock(&auth_cache).bot_user_id.is_none() {
            let mut g = lock(&auth_cache);
            g.last_attempt = Some(Instant::now());
            drop(g);
            if let Ok((uid, team)) = sender.auth_test() {
                let mut g = lock(&auth_cache);
                g.bot_user_id = uid;
                if g.account_label.is_none() {
                    g.account_label = team;
                }
            }
        }

        let connected_at = Instant::now();
        let mut last_rx = connected_at;
        let mut ping_sent_at: Option<Instant> = None;
        let mut saw_hello = false;
        let mut clean_reconnect = false;
        let mut saw_activity = false;
        let mut reported_error = false;
        let poll_timeout = WS_POLL_TIMEOUT
            .min(timings.ping_interval)
            .min(timings.pong_timeout)
            .max(Duration::from_millis(20));

        while !stop.is_stopped() {
            match ws.poll_event(poll_timeout) {
                Ok(WsEvent::Timeout) => {
                    // Periodic client Ping + Pong liveness check to detect half-open sockets (MB-16).
                    if let Some(sent_at) = ping_sent_at {
                        if sent_at.elapsed() >= timings.pong_timeout {
                            tracing::warn!(
                                bot_id = bot.id.as_str(),
                                "Slack Socket Mode pong timeout; reconnecting"
                            );
                            reported_error = true;
                            report_status(
                                bridge,
                                &bot.id,
                                false,
                                ConnectorHealthState::Error,
                                SlackAuthCache::account_label(&auth_cache),
                                None,
                                Some("Slack Socket Mode keepalive pong timeout".to_owned()),
                                Some(BotErrorCategory::AgentError),
                            );
                            break;
                        }
                    } else if last_rx.elapsed() >= timings.ping_interval {
                        if let Err(err) = ws.send_ping(b"krill-ping") {
                            let raw = err.to_string();
                            reported_error = true;
                            report_status(
                                bridge,
                                &bot.id,
                                false,
                                ConnectorHealthState::Error,
                                SlackAuthCache::account_label(&auth_cache),
                                None,
                                Some(sanitize_error_for_status(&raw)),
                                Some(classify_error(&raw)),
                            );
                            break;
                        }
                        ping_sent_at = Some(Instant::now());
                    }
                }
                Ok(WsEvent::Pong(_) | WsEvent::Binary(_)) => {
                    last_rx = Instant::now();
                    ping_sent_at = None;
                }
                Ok(WsEvent::Text(raw)) => {
                    last_rx = Instant::now();
                    ping_sent_at = None;
                    let Ok(envelope) = serde_json::from_str::<Value>(&raw) else {
                        continue;
                    };
                    // Slack Socket Mode requires immediate ACK of every envelope carrying `envelope_id`.
                    if let Some(envelope_id) = envelope.get("envelope_id").and_then(Value::as_str) {
                        let ack = json!({"envelope_id": envelope_id}).to_string();
                        if ws.send_text(&ack).is_err() {
                            break;
                        }
                    }

                    let env_type = envelope
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    match env_type {
                        "hello" => {
                            saw_hello = true;
                            report_status(
                                bridge,
                                &bot.id,
                                true,
                                ConnectorHealthState::Connected,
                                SlackAuthCache::account_label(&auth_cache),
                                Some(now_ms()),
                                None,
                                None,
                            );
                        }
                        "disconnect" => {
                            clean_reconnect = true;
                            consecutive_disconnects = consecutive_disconnects.saturating_add(1);
                            break;
                        }
                        "events_api" => {
                            saw_activity = true;
                            consecutive_disconnects = 0;
                            if let Some(payload) = envelope.get("payload").cloned() {
                                let key = slack_event_dispatch_key(&payload);
                                let bot_id_owned = bot.id.clone();
                                let auth_owned = Arc::clone(&auth_cache);
                                let sender_owned = Arc::clone(sender);
                                let bridge_owned = Arc::clone(bridge);
                                let router_owned = Arc::clone(router);
                                let seen_owned = Arc::clone(&seen_events);
                                if !dispatcher.submit(key, move || {
                                    let uid = SlackAuthCache::refresh_if_needed(
                                        &auth_owned,
                                        &sender_owned,
                                    );
                                    handle_events_api_locked(
                                        &bot_id_owned,
                                        uid.as_deref(),
                                        &sender_owned,
                                        &bridge_owned,
                                        &router_owned,
                                        &payload,
                                        &seen_owned,
                                    );
                                }) {
                                    tracing::warn!(
                                        bot_id = bot.id.as_str(),
                                        "Slack inbound dispatch queue full; dropping event"
                                    );
                                }
                            }
                        }
                        "interactive" => {
                            saw_activity = true;
                            consecutive_disconnects = 0;
                            if let Some(payload) = envelope.get("payload").cloned() {
                                let seq = interactive_seq.fetch_add(1, Ordering::Relaxed);
                                let key = format!("act:{seq}");
                                let bot_id_owned = bot.id.clone();
                                let sender_owned = Arc::clone(sender);
                                let router_owned = Arc::clone(router);
                                if !dispatcher.submit(key, move || {
                                    handle_interactive(
                                        &bot_id_owned,
                                        &sender_owned,
                                        &router_owned,
                                        &payload,
                                    );
                                }) {
                                    tracing::warn!(
                                        bot_id = bot.id.as_str(),
                                        "Slack inbound dispatch queue full; dropping interactive action"
                                    );
                                }
                            }
                        }
                        _ => {}
                    }
                }
                Ok(WsEvent::Closed { .. }) => break,
                Err(err) => {
                    if !stop.is_stopped() {
                        let raw = err.to_string();
                        reported_error = true;
                        report_status(
                            bridge,
                            &bot.id,
                            false,
                            ConnectorHealthState::Error,
                            SlackAuthCache::account_label(&auth_cache),
                            None,
                            Some(sanitize_error_for_status(&raw)),
                            Some(classify_error(&raw)),
                        );
                    }
                    break;
                }
            }
        }

        ws.close();
        if stop.is_stopped() {
            break;
        }
        // Reset reconnect backoff ONLY once the socket completed `hello` AND stayed healthy or
        // processed real traffic, preventing 1s reconnect hot-loops on immediate drops (MB-40).
        if saw_hello && (saw_activity || connected_at.elapsed() >= timings.healthy_uptime) {
            backoff_ms = timings.initial_backoff_ms;
        }
        if clean_reconnect {
            if !saw_activity && consecutive_disconnects >= 2 {
                if !reported_error {
                    report_status(
                        bridge,
                        &bot.id,
                        false,
                        ConnectorHealthState::Disconnected,
                        SlackAuthCache::account_label(&auth_cache),
                        None,
                        None,
                        None,
                    );
                }
                let exp = timings
                    .initial_backoff_ms
                    .saturating_mul(1_u64 << (consecutive_disconnects.saturating_sub(2)).min(4))
                    .min(timings.max_backoff_ms);
                let jitter = slack_jitter_ms(exp / 2);
                if stop.wait(Duration::from_millis(exp.saturating_add(jitter))) {
                    break;
                }
            }
        } else {
            consecutive_disconnects = 0;
            if !reported_error {
                report_status(
                    bridge,
                    &bot.id,
                    false,
                    ConnectorHealthState::Disconnected,
                    SlackAuthCache::account_label(&auth_cache),
                    None,
                    None,
                    None,
                );
            }
            if stop.wait(Duration::from_millis(backoff_ms)) {
                break;
            }
            backoff_ms = backoff_ms.saturating_mul(2).min(timings.max_backoff_ms);
        }
    }

    dispatcher.shutdown_and_drain(INBOUND_DISPATCH_DRAIN_TIMEOUT);

    report_status(
        bridge,
        &bot.id,
        false,
        ConnectorHealthState::Disconnected,
        SlackAuthCache::account_label(&auth_cache),
        None,
        None,
        None,
    );
}

fn try_claim_seen_event(seen_events: &mut VecDeque<String>, dedup_key: String) -> bool {
    if seen_events.iter().any(|k| k == &dedup_key) {
        return false;
    }
    if seen_events.len() >= DEDUP_RING_CAPACITY {
        seen_events.pop_front();
    }
    seen_events.push_back(dedup_key);
    true
}

fn handle_events_api_locked(
    bot_id: &BotId,
    bot_user_id: Option<&str>,
    sender: &Arc<SlackSender>,
    bridge: &Arc<dyn ConnectorBridge>,
    router: &Arc<ConversationRouter>,
    payload: &Value,
    seen_events: &Mutex<VecDeque<String>>,
) {
    handle_events_api_with_dedup(
        bot_id,
        bot_user_id,
        sender,
        bridge,
        router,
        payload,
        |dedup_key| try_claim_seen_event(&mut lock(seen_events), dedup_key),
    );
}

#[cfg(test)]
fn handle_events_api(
    bot_id: &BotId,
    bot_user_id: Option<&str>,
    sender: &Arc<SlackSender>,
    bridge: &Arc<dyn ConnectorBridge>,
    router: &Arc<ConversationRouter>,
    payload: &Value,
    seen_events: &mut VecDeque<String>,
) {
    handle_events_api_with_dedup(
        bot_id,
        bot_user_id,
        sender,
        bridge,
        router,
        payload,
        |dedup_key| try_claim_seen_event(seen_events, dedup_key),
    );
}

fn handle_events_api_with_dedup(
    bot_id: &BotId,
    bot_user_id: Option<&str>,
    sender: &Arc<SlackSender>,
    bridge: &Arc<dyn ConnectorBridge>,
    router: &Arc<ConversationRouter>,
    payload: &Value,
    mut claim_seen: impl FnMut(String) -> bool,
) {
    let Some(event) = payload.get("event") else {
        return;
    };
    let event_type = event
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if event_type != "app_mention" && event_type != "message" {
        return;
    }

    // Suppress bot self-echoes and non-human system subtypes (strict allowlist, C-16).
    if event.get("bot_id").and_then(Value::as_str).is_some()
        || event.get("bot_profile").is_some_and(|v| !v.is_null())
    {
        return;
    }
    if !matches!(
        event.get("subtype").and_then(Value::as_str),
        None | Some("file_share" | "thread_broadcast" | "me_message")
    ) {
        return;
    }

    let Some(user_id) = event.get("user").and_then(Value::as_str) else {
        return;
    };
    if bot_user_id.is_some_and(|self_id| self_id == user_id) {
        return;
    }
    let Some(channel_id) = event.get("channel").and_then(Value::as_str) else {
        return;
    };
    let channel_type = event
        .get("channel_type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let is_dm = channel_type == "im" || channel_id.starts_with('D');
    let explicit_thread_ts = event.get("thread_ts").and_then(Value::as_str);

    let raw_text = event
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mentions_bot =
        bot_user_id.is_some_and(|uid| find_slack_bot_mention(raw_text, uid).is_some());

    // Gate non-DM `message` events: only respond inside threads the bot participates in or @mentions.
    if event_type == "message" && !is_dm {
        let in_participated_thread = explicit_thread_ts.is_some_and(|tts| {
            router.is_participated_thread(bot_id, ExternalSource::Slack, channel_id, tts)
        });
        if !in_participated_thread && !mentions_bot {
            return;
        }
    }

    let bot_cfg = bridge.get_bot_config(bot_id);
    if bot_cfg.as_ref().is_some_and(|cfg| cfg.paused) {
        return;
    }
    if let Some(ref cfg) = bot_cfg
        && !is_dm
        && !cfg.connectors.slack.allowed_channel_ids.is_empty()
        && !cfg
            .connectors
            .slack
            .allowed_channel_ids
            .iter()
            .any(|c| c == channel_id)
    {
        return;
    }

    let ts = event.get("ts").and_then(Value::as_str);

    // Deduplicate dual delivery of `app_mention` + `message` for the same `(channel, ts)`.
    // Lock is acquired only inside `claim_seen` and dropped before any HTTP or BotRuntime I/O.
    if let Some(msg_ts) = ts {
        let dedup_key = format!("{channel_id}:{msg_ts}");
        if !claim_seen(dedup_key) {
            return;
        }
    }

    let cleaned = strip_slack_bot_mention(raw_text, bot_user_id);
    if cleaned.is_empty() {
        return;
    }

    // DMs stay unthreaded unless `explicit_thread_ts` is present, preventing dual-delivery
    // `app_mention` from forking a DM into a brand-new sub-thread session (C-08).
    let thread_id = explicit_thread_ts.map(ToOwned::to_owned).or_else(|| {
        if is_dm {
            None
        } else {
            ts.map(ToOwned::to_owned)
        }
    });

    let workspace_id = payload
        .get("team_id")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let acts_for = bot_cfg.map_or_else(Default::default, |b| b.connectors.slack.acts_for);
    let sender_name = sender.resolve_sender_name(user_id);

    let target = DeliveryTarget {
        source: ExternalSource::Slack,
        workspace_id: workspace_id.clone(),
        channel_id: channel_id.to_owned(),
        thread_id: thread_id.clone(),
        reply_to_message_id: ts.map(ToOwned::to_owned),
    };
    let inbound = InboundExternalMessage {
        bot_id: bot_id.clone(),
        source: ExternalSource::Slack,
        workspace_id,
        channel_id: channel_id.to_owned(),
        thread_id,
        sender_id: user_id.to_owned(),
        sender_name,
        text: cleaned,
        attachments: Vec::new(),
        external_message_id: ts.map(ToOwned::to_owned),
        acts_for,
    };
    let _ = router.handle_inbound_message(inbound, target, sender.as_ref());
}

fn handle_interactive(
    bot_id: &BotId,
    sender: &Arc<SlackSender>,
    router: &Arc<ConversationRouter>,
    payload: &Value,
) {
    if payload.get("type").and_then(Value::as_str) != Some("block_actions") {
        return;
    }
    let Some(user) = payload.get("user") else {
        return;
    };
    let Some(sender_id) = user.get("id").and_then(Value::as_str) else {
        return;
    };
    let sender_name = user
        .get("username")
        .or_else(|| user.get("name"))
        .and_then(Value::as_str)
        .unwrap_or(sender_id);
    let channel_id = payload
        .get("channel")
        .and_then(|c| c.get("id"))
        .and_then(Value::as_str)
        .or_else(|| {
            payload
                .get("container")
                .and_then(|c| c.get("channel_id"))
                .and_then(Value::as_str)
        })
        .unwrap_or_default();
    let thread_ts = payload
        .get("message")
        .and_then(|m| m.get("thread_ts").or_else(|| m.get("ts")))
        .and_then(Value::as_str)
        .or_else(|| {
            payload
                .get("container")
                .and_then(|c| c.get("thread_ts").or_else(|| c.get("message_ts")))
                .and_then(Value::as_str)
        })
        .map(ToOwned::to_owned);
    let workspace_id = payload
        .get("team")
        .and_then(|t| t.get("id"))
        .or_else(|| payload.get("team_id"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);

    let message_ts = payload
        .get("message")
        .and_then(|m| m.get("ts"))
        .and_then(Value::as_str)
        .or_else(|| {
            payload
                .get("container")
                .and_then(|c| c.get("message_ts"))
                .and_then(Value::as_str)
        })
        .map(ToOwned::to_owned);
    let Some(actions) = payload.get("actions").and_then(Value::as_array) else {
        return;
    };
    for action in actions {
        let action_id = action
            .get("action_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let action_val = action.get("value").and_then(Value::as_str);

        if action_id == SLACK_RESUME_ACTION_ID
            || action_val.is_some_and(|v| v.starts_with("resume:"))
        {
            let resume_payload = action_val
                .filter(|v| v.starts_with("resume:"))
                .unwrap_or(action_id);
            let outcome = router.handle_resume_callback_with_context(
                bot_id,
                ExternalSource::Slack,
                workspace_id.as_deref(),
                sender_id,
                sender_name,
                channel_id,
                thread_ts.as_deref(),
                resume_payload,
            );
            if !channel_id.is_empty() {
                let target = DeliveryTarget {
                    source: ExternalSource::Slack,
                    workspace_id: workspace_id.clone(),
                    channel_id: channel_id.to_owned(),
                    thread_id: thread_ts.clone(),
                    reply_to_message_id: None,
                };
                let notice = outcome.user_notice();
                if matches!(outcome, ResumeCallbackOutcome::Resumed { .. })
                    && let Some(ref mts) = message_ts
                    && sender
                        .edit_message_clearing_blocks(&target, mts, &notice)
                        .is_ok()
                {
                    continue;
                }
                sender.send_message(&target, &notice).ok();
            }
            continue;
        }

        if action_id.starts_with(SLACK_ITEM_ANSWER_ACTION_PREFIX)
            || action_val.is_some_and(|v| v.starts_with("item_answer:"))
        {
            let answer_payload = action_val
                .filter(|v| v.starts_with("item_answer:"))
                .unwrap_or(action_id);
            let outcome = router.handle_item_answer_callback_with_context(
                bot_id,
                ExternalSource::Slack,
                workspace_id.as_deref(),
                sender_id,
                sender_name,
                channel_id,
                thread_ts.as_deref(),
                message_ts.as_deref(),
                answer_payload,
            );
            if !channel_id.is_empty() {
                let target = DeliveryTarget {
                    source: ExternalSource::Slack,
                    workspace_id: workspace_id.clone(),
                    channel_id: channel_id.to_owned(),
                    thread_id: thread_ts.clone(),
                    reply_to_message_id: None,
                };
                match outcome {
                    ItemAnswerCallbackOutcome::Answered { ref item } => {
                        let updated_blocks = SlackSender::build_item_question_blocks(item);
                        let fallback = format!("Item #{}: {}", item.number, item.title);
                        if let Some(ref mts) = message_ts
                            && sender
                                .edit_blocks(&target, mts, &fallback, &updated_blocks)
                                .is_ok()
                        {
                            continue;
                        }
                        sender.send_message(&target, &outcome.user_notice()).ok();
                    }
                    other => {
                        sender.send_message(&target, &other.user_notice()).ok();
                    }
                }
            }
            continue;
        }

        let candidate = action_val.filter(|v| v.starts_with("gate:")).or_else(|| {
            (!action_id.is_empty() && action_id.starts_with("gate:")).then_some(action_id)
        });
        let Some(gate_payload) = candidate else {
            continue;
        };
        let outcome = router.handle_gate_callback_with_context(
            bot_id,
            ExternalSource::Slack,
            workspace_id.as_deref(),
            sender_id,
            sender_name,
            channel_id,
            thread_ts.as_deref(),
            gate_payload,
        );
        if !channel_id.is_empty() {
            let target = DeliveryTarget {
                source: ExternalSource::Slack,
                workspace_id: workspace_id.clone(),
                channel_id: channel_id.to_owned(),
                thread_id: thread_ts.clone(),
                reply_to_message_id: None,
            };
            sender.send_message(&target, &outcome.user_notice()).ok();
        }
    }
}

fn find_slack_bot_mention(text: &str, uid: &str) -> Option<(usize, usize)> {
    if uid.is_empty() {
        return None;
    }
    let prefix = format!("<@{uid}");
    let mut search_from = 0;
    while let Some(rel) = text.get(search_from..)?.find(&prefix) {
        let start = search_from + rel;
        let after_uid = start + prefix.len();
        let rest = text.get(after_uid..)?;
        if rest.starts_with('>') {
            return Some((start, after_uid + 1));
        }
        if let Some(after_pipe) = rest.strip_prefix('|')
            && let Some(close) = after_pipe.find('>')
            && !after_pipe
                .get(..close)
                .unwrap_or_default()
                .contains(['<', '\n', '\r'])
        {
            return Some((start, after_uid + 1 + close + 1));
        }
        search_from = after_uid;
    }
    None
}

fn strip_leading_mention_separators(rest: &str) -> &str {
    let mut s = rest.trim_start_matches([' ', '\t']);
    if let Some(after) = s.strip_prefix(':').or_else(|| s.strip_prefix(',')) {
        s = after.trim_start_matches([' ', '\t']);
    } else if let Some(after) = s.strip_prefix('-')
        && (after.is_empty() || after.starts_with([' ', '\t', '\r', '\n']))
    {
        s = after.trim_start_matches([' ', '\t']);
    }
    if let Some(after) = s.strip_prefix("\r\n") {
        s = after;
    } else if let Some(after) = s.strip_prefix('\n') {
        s = after;
    }
    s
}

fn decode_slack_html_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(rest.get(..amp).unwrap_or_default());
        let tail = rest.get(amp..).unwrap_or_default();
        if let Some(after) = tail.strip_prefix("&amp;") {
            out.push('&');
            rest = after;
        } else if let Some(after) = tail.strip_prefix("&lt;") {
            out.push('<');
            rest = after;
        } else if let Some(after) = tail.strip_prefix("&gt;") {
            out.push('>');
            rest = after;
        } else {
            out.push('&');
            rest = tail.get(1..).unwrap_or_default();
        }
    }
    out.push_str(rest);
    out
}

fn strip_slack_bot_mention(text: &str, bot_user_id: Option<&str>) -> String {
    let mut cur = text.to_owned();
    if let Some(uid) = bot_user_id {
        while let Some((start, end)) = find_slack_bot_mention(&cur, uid) {
            let before = cur.get(..start).unwrap_or_default();
            let after = cur.get(end..).unwrap_or_default();
            if before.trim().is_empty() {
                cur = strip_leading_mention_separators(after).to_owned();
            } else {
                let prev_is_hspace = before.ends_with([' ', '\t']);
                let next_is_hspace = after.starts_with([' ', '\t']);
                let next_is_eol = after.is_empty() || after.starts_with(['\r', '\n']);
                let prev_is_newline = before.ends_with('\n');
                let mut rebuilt = String::with_capacity(cur.len());
                if prev_is_hspace && next_is_hspace {
                    rebuilt.push_str(before);
                    rebuilt.push_str(after.trim_start_matches([' ', '\t']));
                } else if prev_is_hspace && next_is_eol {
                    rebuilt.push_str(before.trim_end_matches([' ', '\t']));
                    rebuilt.push_str(after);
                } else if prev_is_newline && next_is_hspace {
                    rebuilt.push_str(before);
                    rebuilt.push_str(after.trim_start_matches([' ', '\t']));
                } else {
                    rebuilt.push_str(before);
                    rebuilt.push_str(after);
                }
                cur = rebuilt;
            }
        }
    }
    if cur.trim().is_empty() {
        return String::new();
    }
    let trimmed_end = cur.trim_end();
    let cleaned = if trimmed_end.contains('\n') {
        trimmed_end.trim_start_matches(['\r', '\n'])
    } else {
        trimmed_end.trim_start()
    };
    decode_slack_html_entities(cleaned)
}

fn slack_jitter_ms(max_jitter: u64) -> u64 {
    if max_jitter == 0 {
        return 0;
    }
    let nanos = u64::from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .subsec_nanos(),
    );
    nanos % max_jitter.saturating_add(1)
}

#[expect(
    clippy::too_many_arguments,
    reason = "maps directly onto BotConnectorStatus fields"
)]
fn report_status(
    bridge: &Arc<dyn ConnectorBridge>,
    bot_id: &BotId,
    connected: bool,
    state: ConnectorHealthState,
    account_label: Option<String>,
    last_sync_ms: Option<u64>,
    last_error: Option<String>,
    error_category: Option<BotErrorCategory>,
) {
    bridge.update_connector_status(BotConnectorStatus {
        bot_id: bot_id.clone(),
        source: ExternalSource::Slack,
        enabled: true,
        connected,
        state,
        account_label,
        last_sync_ms,
        last_error,
        error_category,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::Mutex;
    use std::time::Instant;

    use krill_proto::SessionId;
    use krill_proto::bots::{ActsFor, CreateBotParams};
    use krill_proto::orchestration::OrchestrationStore;

    use crate::bots::connectors::ws_client::tests::{
        accept_ws_test_handshake, read_client_frame, write_server_frame,
    };
    use crate::bots::connectors::{
        AccessDecision, ConnectorEndpoints, ConnectorManager, DispatchOutcome,
    };
    use crate::bots::secrets::SecretVault;
    use crate::bots::store::BotStore;
    use crate::session::lock;

    struct SlackMockState {
        posted: Vec<Value>,
        updated: Vec<Value>,
        reactions: Vec<Value>,
        acks: Vec<Value>,
        connections_opened: usize,
    }

    fn read_http(stream: &mut std::net::TcpStream) -> (String, String, Vec<u8>) {
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        let end = loop {
            if let Some(p) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                break p;
            }
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => return (String::new(), String::new(), Vec::new()),
                Ok(n) => raw.extend_from_slice(&buf[..n]),
            }
        };
        let head = String::from_utf8_lossy(&raw[..end]).into_owned();
        let path = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .unwrap_or_default()
            .to_owned();
        let auth = head
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case("authorization")
                    .then(|| v.trim().to_owned())
            })
            .unwrap_or_default();
        let content_len = head
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        let mut body = raw[end + 4..].to_vec();
        while body.len() < content_len {
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => body.extend_from_slice(&buf[..n]),
            }
        }
        body.truncate(content_len);
        (path, auth, body)
    }

    struct BridgeForSlack {
        state_dir: std::path::PathBuf,
        store: Arc<BotStore>,
        secrets: Arc<SecretVault>,
        dispatched: Mutex<Vec<InboundExternalMessage>>,
    }

    impl ConnectorBridge for BridgeForSlack {
        fn dispatch_external_message(
            &self,
            msg: InboundExternalMessage,
        ) -> io::Result<DispatchOutcome> {
            let link = self.store.lookup_or_create_link(
                &msg.bot_id,
                msg.source,
                msg.workspace_id.as_deref(),
                &msg.channel_id,
                msg.thread_id.as_deref(),
                msg.acts_for.clone(),
                now_ms(),
            )?;
            let link = self
                .store
                .bind_link_session(&link.id, SessionId(88), now_ms())?
                .unwrap_or(link);
            lock(&self.dispatched).push(msg);
            Ok(DispatchOutcome {
                link,
                session_id: SessionId(88),
                started_new_session: true,
            })
        }
        fn check_or_request_access(
            &self,
            bot_id: &BotId,
            source: ExternalSource,
            sender_id: &str,
            sender_name: &str,
            channel_id: &str,
        ) -> io::Result<AccessDecision> {
            self.store.check_or_request_access(
                bot_id,
                source,
                sender_id,
                sender_name,
                channel_id,
                now_ms(),
            )
        }
        fn resolve_secret(
            &self,
            bot_id: &BotId,
            explicit_ref: Option<&str>,
            fallback_key: &str,
        ) -> io::Result<Option<Zeroizing<String>>> {
            self.secrets
                .resolve_secret(bot_id, explicit_ref, fallback_key)
        }
        fn lookup_or_create_link(
            &self,
            bot_id: &BotId,
            source: ExternalSource,
            workspace_id: Option<&str>,
            channel_id: &str,
            thread_id: Option<&str>,
            acts_for: ActsFor,
        ) -> io::Result<krill_proto::bots::ExternalConversationLink> {
            self.store.lookup_or_create_link(
                bot_id,
                source,
                workspace_id,
                channel_id,
                thread_id,
                acts_for,
                now_ms(),
            )
        }
        fn reply_orchestration_gate(
            &self,
            gate_id: &str,
            decision: &str,
            rationale: Option<String>,
            resolved_by: &str,
        ) -> io::Result<()> {
            OrchestrationStore::mutate(&self.state_dir, |s| {
                s.resolve_gate(gate_id, decision, rationale, resolved_by)?;
                Ok(())
            })
        }
        fn update_connector_status(&self, _status: BotConnectorStatus) {}
        fn get_bot_config(&self, bot_id: &BotId) -> Option<BotConfig> {
            self.store.get_bot(bot_id).ok().flatten()
        }
        fn list_bots(&self) -> Vec<BotConfig> {
            self.store.list_bots().unwrap_or_default()
        }
    }

    #[test]
    fn slack_socket_mode_e2e_ack_echo_suppression_mention_activity_gate_and_mirror() {
        let dir = std::env::temp_dir().join(format!("krill-slack-e2e-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();

        let ws_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let ws_addr = ws_listener.local_addr().unwrap();
        let http_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        http_listener.set_nonblocking(true).unwrap();
        let http_addr = http_listener.local_addr().unwrap();

        let state = Arc::new(Mutex::new(SlackMockState {
            posted: Vec::new(),
            updated: Vec::new(),
            reactions: Vec::new(),
            acks: Vec::new(),
            connections_opened: 0,
        }));
        let stop = Arc::new(StopFlag::default());

        let gate = OrchestrationStore::mutate(&dir, |s| {
            s.create_gate(
                "worker-slack",
                "Merge PR?",
                vec!["yes".to_owned(), "no".to_owned()],
                None,
                None,
            )
        })
        .unwrap();

        // Loopback HTTP server for Slack Web API.
        let http_state = Arc::clone(&state);
        let http_stop = Arc::clone(&stop);
        let ws_url_str = format!("ws://{ws_addr}/link?ticket=t1");
        let http_thread = thread::spawn(move || {
            let mut next_ts = 1000_u64;
            while !http_stop.is_stopped() {
                match http_listener.accept() {
                    Ok((mut sock, _)) => {
                        sock.set_nonblocking(false).ok();
                        sock.set_read_timeout(Some(Duration::from_secs(2))).ok();
                        let (path, auth, body) = read_http(&mut sock);
                        let req_json: Value = serde_json::from_slice(&body).unwrap_or(json!({}));
                        let resp = if path.ends_with("/apps.connections.open") {
                            assert_eq!(auth, "Bearer xapp-test-token");
                            lock(&http_state).connections_opened += 1;
                            json!({"ok": true, "url": ws_url_str})
                        } else if path.ends_with("/auth.test") {
                            assert_eq!(auth, "Bearer xoxb-test-token");
                            json!({"ok": true, "user_id": "U_BOT", "team": "KrillHQ"})
                        } else if path.ends_with("/chat.postMessage") {
                            assert_eq!(auth, "Bearer xoxb-test-token");
                            next_ts += 1;
                            lock(&http_state).posted.push(req_json);
                            json!({"ok": true, "ts": format!("{next_ts}.0001")})
                        } else if path.ends_with("/chat.update") {
                            assert_eq!(auth, "Bearer xoxb-test-token");
                            lock(&http_state).updated.push(req_json);
                            json!({"ok": true})
                        } else if path.ends_with("/reactions.add") {
                            lock(&http_state).reactions.push(req_json);
                            json!({"ok": true})
                        } else {
                            json!({"ok": false, "error": "unknown"})
                        };
                        let payload = serde_json::to_vec(&resp).unwrap();
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            payload.len()
                        );
                        sock.write_all(header.as_bytes()).ok();
                        sock.write_all(&payload).ok();
                    }
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        // Loopback Socket Mode WebSocket server.
        let ws_state = Arc::clone(&state);
        let gate_id_clone = gate.id.clone();
        let ws_thread = thread::spawn(move || {
            let (mut sock, _) = ws_listener.accept().unwrap();
            accept_ws_test_handshake(&mut sock).unwrap();
            sock.set_read_timeout(Some(Duration::from_secs(5))).ok();

            // 1. Hello envelope.
            write_server_frame(
                &mut sock,
                true,
                1,
                br#"{"type":"hello","num_connections":1}"#,
            )
            .unwrap();

            // 2. Bot self-echo event (MUST be ACKed but NOT dispatched).
            let echo_env = json!({
                "envelope_id": "env-echo",
                "type": "events_api",
                "payload": {
                    "team_id": "T1",
                    "event": {
                        "type": "message",
                        "subtype": "bot_message",
                        "bot_id": "B999",
                        "user": "U_BOT",
                        "channel": "C_DEV",
                        "text": "my own echo",
                        "ts": "100.1"
                    }
                }
            })
            .to_string();
            write_server_frame(&mut sock, true, 1, echo_env.as_bytes()).unwrap();
            let (_, ack1) = read_client_frame(&mut sock).unwrap();
            lock(&ws_state)
                .acks
                .push(serde_json::from_slice(&ack1).unwrap());

            // 3. Real app_mention event from allowed user U_OWEN.
            let mention_env = json!({
                "envelope_id": "env-mention",
                "type": "events_api",
                "payload": {
                    "team_id": "T1",
                    "event": {
                        "type": "app_mention",
                        "user": "U_OWEN",
                        "channel": "C_DEV",
                        "text": "<@U_BOT> check failing tests",
                        "ts": "200.1"
                    }
                }
            })
            .to_string();
            write_server_frame(&mut sock, true, 1, mention_env.as_bytes()).unwrap();
            let (_, ack2) = read_client_frame(&mut sock).unwrap();
            lock(&ws_state)
                .acks
                .push(serde_json::from_slice(&ack2).unwrap());

            // 4. Interactive block_actions gate approval from allowed user U_OWEN.
            let gate_env = json!({
                "envelope_id": "env-gate",
                "type": "interactive",
                "payload": {
                    "type": "block_actions",
                    "team": {"id": "T1"},
                    "user": {"id": "U_OWEN", "username": "owen"},
                    "channel": {"id": "C_DEV"},
                    "message": {"ts": "200.1"},
                    "actions": [{"action_id": "approve_btn", "value": format!("gate:{gate_id_clone}:yes")}]
                }
            })
            .to_string();
            write_server_frame(&mut sock, true, 1, gate_env.as_bytes()).unwrap();
            let (_, ack3) = read_client_frame(&mut sock).unwrap();
            lock(&ws_state)
                .acks
                .push(serde_json::from_slice(&ack3).unwrap());

            // Keep socket open briefly until client closes cleanly on shutdown.
            read_client_frame(&mut sock).ok();
        });

        let bots_root = dir.join("bots");
        let store = Arc::new(BotStore::new(bots_root.clone()));
        let secrets = Arc::new(SecretVault::with_static_key(bots_root, [0x33; 32]));
        let bot = store
            .create_bot(
                CreateBotParams {
                    name: "Slack Bot".to_owned(),
                    agent_id: "claude".to_owned(),
                    description: String::new(),
                    emoji: None,
                    avatar: None,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    workspace: None,
                    template_id: None,
                    initial_soul: None,
                    can_orchestrate_bots: None,
                },
                1_000,
            )
            .unwrap();
        let mut connectors = bot.connectors.clone();
        connectors.slack.enabled = true;
        connectors.slack.allowed_user_ids = vec!["U_OWEN".to_owned()];
        connectors.slack.allowed_channel_ids = vec!["C_DEV".to_owned()];
        connectors.slack.mirror_desktop = true;
        store
            .set_connector_config(&bot.id, connectors, 1_100)
            .unwrap();
        secrets
            .set_secret(
                &bot.id,
                "slack-app",
                Zeroizing::new("xapp-test-token".to_owned()),
            )
            .unwrap();
        secrets
            .set_secret(
                &bot.id,
                "slack-bot",
                Zeroizing::new("xoxb-test-token".to_owned()),
            )
            .unwrap();

        let bridge = Arc::new(BridgeForSlack {
            state_dir: dir.clone(),
            store: Arc::clone(&store),
            secrets: Arc::clone(&secrets),
            dispatched: Mutex::new(Vec::new()),
        });
        let mgr = ConnectorManager::with_endpoints(
            Arc::clone(&bridge) as Arc<dyn ConnectorBridge>,
            ConnectorEndpoints {
                slack: format!("http://{http_addr}"),
                ..ConnectorEndpoints::default()
            },
        );
        mgr.reload(None).unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        while (lock(&state).acks.len() < 3
            || lock(&bridge.dispatched).is_empty()
            || lock(&state).posted.is_empty())
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(20));
        }

        // Verify all 3 envelopes ACKed immediately, self-echo suppressed, and mention stripped.
        assert_eq!(lock(&state).acks.len(), 3);
        assert_eq!(lock(&state).acks[0]["envelope_id"], "env-echo");
        assert_eq!(lock(&state).acks[1]["envelope_id"], "env-mention");
        assert_eq!(lock(&state).acks[2]["envelope_id"], "env-gate");
        assert_eq!(lock(&bridge.dispatched).len(), 1);
        assert_eq!(lock(&bridge.dispatched)[0].text, "check failing tests");
        assert_eq!(
            lock(&bridge.dispatched)[0].thread_id.as_deref(),
            Some("200.1")
        );
        assert!(
            lock(&state).posted[0]["text"]
                .as_str()
                .unwrap()
                .contains("yes")
        );

        // Verify block_actions gate resolved in OrchestrationStore.
        let orch = OrchestrationStore::load(&dir).unwrap();
        assert_eq!(orch.gates[0].decision.as_deref(), Some("yes"));

        // Verify 3s-throttled activity -> chat.postMessage + chat.update.
        lock(&state).posted.clear();
        mgr.router()
            .on_turn_activity_at(&bot.id, SessionId(88), "Using Cargo...", 20_000);
        mgr.router()
            .on_turn_activity_at(&bot.id, SessionId(88), "Thinking...", 23_500);
        assert_eq!(lock(&state).posted.len(), 1);
        assert_eq!(lock(&state).posted[0]["thread_ts"], "200.1");
        assert_eq!(lock(&state).updated.len(), 1);
        assert_eq!(lock(&state).updated[0]["text"], "Thinking...");

        // Final turn reply + desktop mirror check.
        lock(&state).posted.clear();
        mgr.on_turn_complete(&bot.id, SessionId(88), Some("All tests green."));
        assert_eq!(lock(&state).posted.len(), 1);
        assert_eq!(lock(&state).posted[0]["text"], "All tests green.");

        // Desktop-only session (SessionId(999), no active external turn) mirrors because mirror_desktop=true!
        mgr.on_turn_complete(&bot.id, SessionId(999), Some("Desktop turn mirrored."));
        assert_eq!(lock(&state).posted.len(), 2);
        assert_eq!(lock(&state).posted[1]["channel"], "C_DEV");
        assert_eq!(lock(&state).posted[1]["text"], "Desktop turn mirrored.");

        mgr.shutdown();
        stop.signal();
        ws_thread.join().unwrap();
        http_thread.join().unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn slack_inline_mention_users_info_cache_gating_and_file_upload_work() {
        assert_eq!(
            strip_slack_bot_mention("hey <@U_BOT> please deploy", Some("U_BOT")),
            "hey please deploy"
        );

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let dir = std::env::temp_dir().join(format!("krill-slack-w3-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let fpath = dir.join("report.txt");
        std::fs::write(&fpath, b"slack file content").unwrap();

        let srv = thread::spawn(move || {
            for _ in 0..4 {
                let (mut sock, _) = listener.accept().unwrap();
                let (path, _auth, _body) = read_http(&mut sock);
                let resp = if path.starts_with("/users.info") {
                    json!({"ok": true, "user": {"name": "owen", "profile": {"display_name": "Owen"}}})
                } else if path.ends_with("/files.getUploadURLExternal") {
                    json!({"ok": true, "upload_url": format!("http://{addr}/upload-bin"), "file_id": "F123"})
                } else if path.ends_with("/upload-bin")
                    || path.ends_with("/files.completeUploadExternal")
                {
                    json!({"ok": true})
                } else {
                    json!({"ok": false, "error": "unexpected"})
                };
                let body = serde_json::to_vec(&resp).unwrap();
                let wire = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                sock.write_all(wire.as_bytes()).unwrap();
                sock.write_all(&body).unwrap();
            }
        });

        let sender = SlackSender::new(
            &format!("http://{addr}"),
            Zeroizing::new("xoxb-t".to_owned()),
        );
        // Cached after first users.info hit: second call must not hit mock server.
        assert_eq!(sender.resolve_sender_name("U_1"), "Owen");
        assert_eq!(sender.resolve_sender_name("U_1"), "Owen");

        let target = DeliveryTarget {
            source: ExternalSource::Slack,
            workspace_id: Some("T1".to_owned()),
            channel_id: "C_DEV".to_owned(),
            thread_id: Some("100.1".to_owned()),
            reply_to_message_id: None,
        };
        let fid = sender
            .send_files(
                &target,
                &[fpath.to_string_lossy().into_owned()],
                Some("cap"),
            )
            .unwrap();
        assert_eq!(fid.as_deref(), Some("F123"));

        srv.join().unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn slack_test_connection_validates_app_token_and_threads_only_tracked_after_dispatch() {
        struct PausedBridge(BotConfig);
        impl ConnectorBridge for PausedBridge {
            fn dispatch_external_message(
                &self,
                _msg: InboundExternalMessage,
            ) -> io::Result<DispatchOutcome> {
                Err(io::Error::other("unexpected"))
            }
            fn check_or_request_access(
                &self,
                _bot_id: &BotId,
                _source: ExternalSource,
                _sender_id: &str,
                _sender_name: &str,
                _channel_id: &str,
            ) -> io::Result<AccessDecision> {
                Ok(AccessDecision::Denied("nope".to_owned()))
            }
            fn resolve_secret(
                &self,
                _bot_id: &BotId,
                _explicit_ref: Option<&str>,
                _fallback_key: &str,
            ) -> io::Result<Option<Zeroizing<String>>> {
                Ok(None)
            }
            fn lookup_or_create_link(
                &self,
                _bot_id: &BotId,
                _source: ExternalSource,
                _workspace_id: Option<&str>,
                _channel_id: &str,
                _thread_id: Option<&str>,
                _acts_for: ActsFor,
            ) -> io::Result<krill_proto::bots::ExternalConversationLink> {
                Err(io::Error::other("unused"))
            }
            fn reply_orchestration_gate(
                &self,
                _gate_id: &str,
                _decision: &str,
                _rationale: Option<String>,
                _resolved_by: &str,
            ) -> io::Result<()> {
                Ok(())
            }
            fn update_connector_status(&self, _status: BotConnectorStatus) {}
            fn get_bot_config(&self, bot_id: &BotId) -> Option<BotConfig> {
                (&self.0.id == bot_id).then(|| self.0.clone())
            }
            fn list_bots(&self) -> Vec<BotConfig> {
                vec![self.0.clone()]
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let srv = thread::spawn(move || {
            for idx in 0..2 {
                let (mut sock, _) = listener.accept().unwrap();
                let (path, _auth, _body) = read_http(&mut sock);
                let resp = if idx == 0 {
                    assert!(path.ends_with("/auth.test"));
                    json!({"ok": true, "user_id": "U_BOT", "team": "Acme"})
                } else {
                    assert!(path.ends_with("/apps.connections.open"));
                    json!({"ok": false, "error": "invalid_auth"})
                };
                let body = serde_json::to_vec(&resp).unwrap();
                let wire = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                sock.write_all(wire.as_bytes()).unwrap();
                sock.write_all(&body).unwrap();
            }
        });

        let sender = Arc::new(SlackSender::new(
            &format!("http://{addr}"),
            Zeroizing::new("xoxb-good".to_owned()),
        ));
        let res = sender.test_connection_with_app_token("xapp-bad");
        assert!(!res.ok);
        assert!(res.detail.contains("xapp-"));
        srv.join().unwrap();

        // D-23c: Paused bot mention in a Slack thread must NOT populate participated_threads.
        let bot_id = BotId::new("sl-part").unwrap();
        let mut bot = BotConfig::new(bot_id.clone(), "SlPart", "claude", 1_000).unwrap();
        bot.paused = true;
        let bridge: Arc<dyn ConnectorBridge> = Arc::new(PausedBridge(bot));
        let router = Arc::new(ConversationRouter::new(Arc::clone(&bridge)));
        let mut seen = VecDeque::new();
        let payload = json!({
            "team_id": "T1",
            "event": {
                "type": "app_mention",
                "user": "U_EVIL",
                "channel": "C1",
                "ts": "100.1",
                "thread_ts": "100.1",
                "text": "<@U_BOT> hi"
            }
        });
        handle_events_api(
            &bot_id,
            Some("U_BOT"),
            &sender,
            &bridge,
            &router,
            &payload,
            &mut seen,
        );
        assert!(!router.is_participated_thread(&bot_id, ExternalSource::Slack, "C1", "100.1"));
    }

    #[test]
    fn slack_loop_sends_ping_reconnects_on_pong_timeout_and_escalates_backoff() {
        struct MinimalBridge(BotConfig);
        impl ConnectorBridge for MinimalBridge {
            fn dispatch_external_message(
                &self,
                _: InboundExternalMessage,
            ) -> io::Result<DispatchOutcome> {
                Err(io::Error::other("unused"))
            }
            fn check_or_request_access(
                &self,
                _: &BotId,
                _: ExternalSource,
                _: &str,
                _: &str,
                _: &str,
            ) -> io::Result<AccessDecision> {
                Ok(AccessDecision::Allowed)
            }
            fn resolve_secret(
                &self,
                _: &BotId,
                _: Option<&str>,
                _: &str,
            ) -> io::Result<Option<Zeroizing<String>>> {
                Ok(None)
            }
            fn lookup_or_create_link(
                &self,
                _: &BotId,
                _: ExternalSource,
                _: Option<&str>,
                _: &str,
                _: Option<&str>,
                _: ActsFor,
            ) -> io::Result<krill_proto::bots::ExternalConversationLink> {
                Err(io::Error::other("unused"))
            }
            fn reply_orchestration_gate(
                &self,
                _: &str,
                _: &str,
                _: Option<String>,
                _: &str,
            ) -> io::Result<()> {
                Ok(())
            }
            fn update_connector_status(&self, _: BotConnectorStatus) {}
            fn get_bot_config(&self, bot_id: &BotId) -> Option<BotConfig> {
                (&self.0.id == bot_id).then(|| self.0.clone())
            }
            fn list_bots(&self) -> Vec<BotConfig> {
                vec![self.0.clone()]
            }
        }

        let api_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let api_addr = api_listener.local_addr().unwrap();
        let ws_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let ws_addr = ws_listener.local_addr().unwrap();
        let stop = Arc::new(StopFlag::default());
        let stop_api = Arc::clone(&stop);
        let stop_ws = Arc::clone(&stop);

        let api_thread = thread::spawn(move || {
            api_listener.set_nonblocking(true).ok();
            let ws_url = format!("ws://{ws_addr}/link");
            while !stop_api.is_stopped() {
                match api_listener.accept() {
                    Ok((mut sock, _)) => {
                        sock.set_nonblocking(false).ok();
                        sock.set_read_timeout(Some(Duration::from_secs(2))).ok();
                        let (path, _, _) = read_http(&mut sock);
                        let resp = if path.ends_with("/auth.test") {
                            json!({"ok": true, "user_id": "U_BOT", "team": "Acme"})
                        } else {
                            json!({"ok": true, "url": ws_url})
                        };
                        let body = serde_json::to_vec(&resp).unwrap();
                        let wire = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                            body.len()
                        );
                        sock.write_all(wire.as_bytes()).ok();
                        sock.write_all(&body).ok();
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let saw_ping = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let saw_ping_bg = Arc::clone(&saw_ping);
        let connect_times = Arc::new(Mutex::new(Vec::<Instant>::new()));
        let connect_times_bg = Arc::clone(&connect_times);

        let ws_thread = thread::spawn(move || {
            for idx in 0..4 {
                let (mut sock, _) = ws_listener.accept().unwrap();
                sock.set_read_timeout(Some(Duration::from_secs(3))).ok();
                accept_ws_test_handshake(&mut sock).unwrap();
                lock(&connect_times_bg).push(Instant::now());
                if idx == 0 {
                    // Send hello, then stay silent so client MUST send a Ping and time out waiting for Pong.
                    write_server_frame(&mut sock, true, 0x1, br#"{"type":"hello"}"#).unwrap();
                    let (op, payload) = read_client_frame(&mut sock).unwrap();
                    if op == 0x9 && payload == b"krill-ping" {
                        saw_ping_bg.store(true, std::sync::atomic::Ordering::Release);
                    }
                    // Intentionally never reply with Pong; hold open until client disconnects.
                    let mut drain = [0u8; 64];
                    while sock.read(&mut drain).unwrap_or(0) > 0 {}
                } else if idx == 3 {
                    stop_ws.signal();
                }
                // Connections 1 & 2 drop immediately without hello/uptime to test backoff escalation.
                drop(sock);
            }
        });

        let bot_id = BotId::new("sl-ka").unwrap();
        let bot = BotConfig::new(bot_id, "SlKeepAlive", "claude", 1_000).unwrap();
        let bridge: Arc<dyn ConnectorBridge> = Arc::new(MinimalBridge(bot.clone()));
        let router = Arc::new(ConversationRouter::new(Arc::clone(&bridge)));
        let sender = Arc::new(SlackSender::new(
            &format!("http://{api_addr}"),
            Zeroizing::new("xoxb-ka".to_owned()),
        ));

        let timings = SlackLoopTimings {
            ping_interval: Duration::from_millis(60),
            pong_timeout: Duration::from_millis(80),
            healthy_uptime: Duration::from_secs(30),
            initial_backoff_ms: 50,
            max_backoff_ms: 400,
            auth_retry_cooldown: AUTH_TEST_RETRY_COOLDOWN,
        };
        run_slack_loop_with_timings(
            &bot,
            &Zeroizing::new("xapp-ka".to_owned()),
            &sender,
            &bridge,
            &router,
            &stop,
            timings,
        );

        ws_thread.join().unwrap();
        api_thread.join().unwrap();

        assert!(
            saw_ping.load(std::sync::atomic::Ordering::Acquire),
            "MB-16: Slack client must send WebSocket Ping on idle connection"
        );
        let times = lock(&connect_times);
        assert_eq!(times.len(), 4);
        // Backoffs after conn 0, 1, 2 should escalate: 50ms -> 100ms -> 200ms.
        let gap_after_2 = times[3].saturating_duration_since(times[2]);
        assert!(
            gap_after_2 >= Duration::from_millis(160),
            "MB-40: backoff must escalate instead of resetting on connect (gap_after_2={gap_after_2:?})"
        );
    }

    #[test]
    fn slack_failed_turn_emits_resume_button_and_interactive_click_retries_and_clears_blocks() {
        struct SlackResumeBridge {
            bot: BotConfig,
            link: krill_proto::bots::ExternalConversationLink,
            pending: Mutex<bool>,
            resumed: Mutex<Vec<(String, u64, String)>>,
        }
        impl ConnectorBridge for SlackResumeBridge {
            fn dispatch_external_message(
                &self,
                _msg: InboundExternalMessage,
            ) -> io::Result<DispatchOutcome> {
                Err(io::Error::other("unused"))
            }
            fn check_or_request_access(
                &self,
                _bot_id: &BotId,
                _source: ExternalSource,
                sender_id: &str,
                _sender_name: &str,
                _channel_id: &str,
            ) -> io::Result<AccessDecision> {
                if sender_id == "U_ALLOWED" {
                    Ok(AccessDecision::Allowed)
                } else {
                    Ok(AccessDecision::Denied("denied".to_owned()))
                }
            }
            fn resolve_secret(
                &self,
                _bot_id: &BotId,
                _explicit_ref: Option<&str>,
                _fallback_key: &str,
            ) -> io::Result<Option<Zeroizing<String>>> {
                Ok(None)
            }
            fn lookup_or_create_link(
                &self,
                _bot_id: &BotId,
                _source: ExternalSource,
                _workspace_id: Option<&str>,
                _channel_id: &str,
                _thread_id: Option<&str>,
                _acts_for: ActsFor,
            ) -> io::Result<krill_proto::bots::ExternalConversationLink> {
                Ok(self.link.clone())
            }
            fn reply_orchestration_gate(
                &self,
                _gate_id: &str,
                _decision: &str,
                _rationale: Option<String>,
                _resolved_by: &str,
            ) -> io::Result<()> {
                Ok(())
            }
            fn update_connector_status(&self, _status: BotConnectorStatus) {}
            fn get_bot_config(&self, bot_id: &BotId) -> Option<BotConfig> {
                (&self.bot.id == bot_id).then(|| self.bot.clone())
            }
            fn list_bots(&self) -> Vec<BotConfig> {
                vec![self.bot.clone()]
            }
            fn get_link(
                &self,
                link_id: &str,
            ) -> io::Result<Option<krill_proto::bots::ExternalConversationLink>> {
                Ok((self.link.id == link_id).then(|| self.link.clone()))
            }
            fn resume_failed_external_turn(
                &self,
                bot_id: &BotId,
                link_id: &str,
                turn_seq: u64,
                sender_id: &str,
                _sender_name: &str,
            ) -> io::Result<super::super::ExternalResumeResult> {
                let mut pending = lock(&self.pending);
                if !*pending || &self.link.bot_id != bot_id || self.link.id != link_id {
                    return Ok(super::super::ExternalResumeResult::NotFailed);
                }
                *pending = false;
                lock(&self.resumed).push((link_id.to_owned(), turn_seq, sender_id.to_owned()));
                Ok(super::super::ExternalResumeResult::Resumed {
                    link: Box::new(self.link.clone()),
                    session_id: SessionId(77),
                    turn_seq: turn_seq + 1,
                    queued_count: 1,
                })
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let recorded = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let rec_srv = Arc::clone(&recorded);
        let srv = thread::spawn(move || {
            for _ in 0..4 {
                let (mut sock, _) = listener.accept().unwrap();
                let (path, _auth, body) = read_http(&mut sock);
                let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                lock(&rec_srv).push((path.clone(), parsed));
                let resp = if path.ends_with("/chat.postMessage") {
                    json!({"ok": true, "ts": "500.9"})
                } else {
                    json!({"ok": true})
                };
                let raw = serde_json::to_vec(&resp).unwrap();
                let wire = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                    raw.len()
                );
                sock.write_all(wire.as_bytes()).unwrap();
                sock.write_all(&raw).unwrap();
            }
        });

        let bot_id = BotId::new("bot-sl-res").unwrap();
        let mut bot = BotConfig::new(bot_id.clone(), "SlackRes", "claude", 1_000).unwrap();
        bot.connectors.slack.allowed_channel_ids = vec!["C_DEV".to_owned()];
        bot.connectors.slack.allowed_user_ids = vec!["U_ALLOWED".to_owned()];
        let link = krill_proto::bots::ExternalConversationLink {
            id: "lnk-sl-1".to_owned(),
            bot_id: bot_id.clone(),
            source: ExternalSource::Slack,
            workspace_id: Some("T1".to_owned()),
            channel_id: "C_DEV".to_owned(),
            thread_id: Some("200.1".to_owned()),
            session_id: Some(SessionId(77)),
            acts_for: ActsFor::Owner,
            created_at_ms: 1,
            updated_at_ms: 1,
        };
        let bridge = Arc::new(SlackResumeBridge {
            bot,
            link: link.clone(),
            pending: Mutex::new(true),
            resumed: Mutex::new(Vec::new()),
        });
        let router = Arc::new(ConversationRouter::new(
            Arc::clone(&bridge) as Arc<dyn ConnectorBridge>
        ));
        let sender = Arc::new(SlackSender::new(
            &format!("http://{addr}"),
            Zeroizing::new("xoxb-test".to_owned()),
        ));
        router.register_sender(
            bot_id.clone(),
            ExternalSource::Slack,
            Arc::clone(&sender) as Arc<dyn PlatformSender>,
        );

        // 1. Failed turn emits Block Kit Resume button.
        router.on_turn_failed(
            &bot_id,
            SessionId(77),
            Some(&link.id),
            3,
            super::super::router::TurnFailureKind::Error,
            "upstream failure",
        );

        let resume_value = format!("resume:{}:{}:3", bot_id.as_str(), link.id);
        let mk_click = |uid: &str| {
            json!({
                "type": "block_actions",
                "team": {"id": "T1"},
                "user": {"id": uid, "username": uid},
                "channel": {"id": "C_DEV"},
                "message": {"ts": "500.9", "thread_ts": "200.1"},
                "actions": [{"action_id": SLACK_RESUME_ACTION_ID, "value": resume_value}]
            })
        };

        // 2. Unauthorized user click is refused and posts refusal notice without resuming.
        handle_interactive(&bot_id, &sender, &router, &mk_click("U_INTRUDER"));
        assert!(lock(&bridge.resumed).is_empty());

        // 3. Authorized click resumes turn and updates failure message with empty `blocks: []`.
        handle_interactive(&bot_id, &sender, &router, &mk_click("U_ALLOWED"));
        assert_eq!(lock(&bridge.resumed).len(), 1);
        assert_eq!(
            lock(&bridge.resumed)[0],
            ("lnk-sl-1".to_owned(), 3, "U_ALLOWED".to_owned())
        );

        // 4. Second click sees NotFailed and posts clean notice.
        handle_interactive(&bot_id, &sender, &router, &mk_click("U_ALLOWED"));

        srv.join().unwrap();

        let reqs = lock(&recorded);
        assert_eq!(reqs.len(), 4);
        // Request 0: chat.postMessage with Block Kit Resume button.
        assert!(reqs[0].0.ends_with("/chat.postMessage"));
        let blocks = reqs[0].1["blocks"].as_array().expect("blocks array");
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[1]["type"], "actions");
        assert_eq!(
            blocks[1]["elements"][0]["action_id"],
            SLACK_RESUME_ACTION_ID
        );
        assert_eq!(blocks[1]["elements"][0]["value"], resume_value);
        assert_eq!(blocks[1]["elements"][0]["text"]["text"], "Resume");
        // Request 1: unauthorized user notice via chat.postMessage.
        assert!(reqs[1].0.ends_with("/chat.postMessage"));
        assert!(
            reqs[1].1["text"]
                .as_str()
                .unwrap()
                .contains("do not have permission")
        );
        // Request 2: authorized resume clears blocks via chat.update.
        assert!(reqs[2].0.ends_with("/chat.update"));
        assert_eq!(reqs[2].1["ts"], "500.9");
        assert_eq!(reqs[2].1["blocks"], json!([]));
        assert!(reqs[2].1["text"].as_str().unwrap().contains("Resuming"));
        assert!(reqs[2].1["text"].as_str().unwrap().contains("queued"));
        // Request 3: duplicate click notice.
        assert!(reqs[3].0.ends_with("/chat.postMessage"));
        assert!(
            reqs[3].1["text"]
                .as_str()
                .unwrap()
                .contains("already been resumed")
        );
    }

    #[test]
    fn strip_slack_bot_mention_preserves_multiline_code_punctuation_and_decodes_entities() {
        // Multiline code blocks, indentation, and leading `-`/`:`/`,` without mention survive intact.
        let code =
            "- item 1\n  - nested\n```py\ndef f(x):\n    return x &lt; 10 &amp;&amp; x &gt; 0\n```";
        assert_eq!(
            strip_slack_bot_mention(code, Some("U_BOT")),
            "- item 1\n  - nested\n```py\ndef f(x):\n    return x < 10 && x > 0\n```"
        );
        assert_eq!(
            strip_slack_bot_mention("--flag=1", Some("U_BOT")),
            "--flag=1"
        );
        assert_eq!(strip_slack_bot_mention(":colon", Some("U_BOT")), ":colon");
        assert_eq!(strip_slack_bot_mention(",comma", Some("U_BOT")), ",comma");

        // `<@UID|name>` mention format + separator punctuation + HTML entity decoding.
        assert_eq!(
            strip_slack_bot_mention(
                "<@U_BOT|krill>: check Vec&lt;String&gt; &amp;&amp; ok",
                Some("U_BOT")
            ),
            "check Vec<String> && ok"
        );
        assert_eq!(
            strip_slack_bot_mention("<@U_BOT> - run tests", Some("U_BOT")),
            "run tests"
        );
        assert_eq!(
            strip_slack_bot_mention("<@U_BOT> --verbose", Some("U_BOT")),
            "--verbose"
        );
        assert_eq!(
            strip_slack_bot_mention("<@U_BOT>\n- bullet 1\n  - bullet 2", Some("U_BOT")),
            "- bullet 1\n  - bullet 2"
        );
        // Literal escaped `&lt;@U_BOT&gt;` is NOT stripped as a mention and decodes cleanly.
        assert_eq!(
            strip_slack_bot_mention("use &lt;@U_BOT&gt; to ping", Some("U_BOT")),
            "use <@U_BOT> to ping"
        );
        // Single-pass decode does not double-unescape `&amp;lt;`.
        assert_eq!(
            strip_slack_bot_mention("&amp;lt;tag&amp;gt;", Some("U_BOT")),
            "&lt;tag&gt;"
        );
    }

    #[test]
    fn slack_dm_app_mention_no_fork_subtype_allowlist_negative_users_cache_and_container_thread() {
        struct CapBridge {
            bot: BotConfig,
            dispatched: Mutex<Vec<InboundExternalMessage>>,
            link: krill_proto::bots::ExternalConversationLink,
            resumed: Mutex<Vec<String>>,
        }
        impl ConnectorBridge for CapBridge {
            fn dispatch_external_message(
                &self,
                msg: InboundExternalMessage,
            ) -> io::Result<DispatchOutcome> {
                let link = krill_proto::bots::ExternalConversationLink {
                    id: "lnk-sl-cap".to_owned(),
                    bot_id: msg.bot_id.clone(),
                    source: msg.source,
                    workspace_id: msg.workspace_id.clone(),
                    channel_id: msg.channel_id.clone(),
                    thread_id: msg.thread_id.clone(),
                    session_id: Some(SessionId(44)),
                    acts_for: msg.acts_for.clone(),
                    created_at_ms: 1,
                    updated_at_ms: 1,
                };
                lock(&self.dispatched).push(msg);
                Ok(DispatchOutcome {
                    link,
                    session_id: SessionId(44),
                    started_new_session: true,
                })
            }
            fn check_or_request_access(
                &self,
                _: &BotId,
                _: ExternalSource,
                _: &str,
                _: &str,
                _: &str,
            ) -> io::Result<AccessDecision> {
                Ok(AccessDecision::Allowed)
            }
            fn resolve_secret(
                &self,
                _: &BotId,
                _: Option<&str>,
                _: &str,
            ) -> io::Result<Option<Zeroizing<String>>> {
                Ok(None)
            }
            fn lookup_or_create_link(
                &self,
                bot_id: &BotId,
                source: ExternalSource,
                workspace_id: Option<&str>,
                channel_id: &str,
                thread_id: Option<&str>,
                acts_for: ActsFor,
            ) -> io::Result<krill_proto::bots::ExternalConversationLink> {
                Ok(krill_proto::bots::ExternalConversationLink {
                    id: "lnk-sl-cap".to_owned(),
                    bot_id: bot_id.clone(),
                    source,
                    workspace_id: workspace_id.map(ToOwned::to_owned),
                    channel_id: channel_id.to_owned(),
                    thread_id: thread_id.map(ToOwned::to_owned),
                    session_id: Some(SessionId(44)),
                    acts_for,
                    created_at_ms: 1,
                    updated_at_ms: 1,
                })
            }
            fn get_link(
                &self,
                link_id: &str,
            ) -> io::Result<Option<krill_proto::bots::ExternalConversationLink>> {
                Ok((self.link.id == link_id).then(|| self.link.clone()))
            }
            fn resume_failed_external_turn(
                &self,
                _: &BotId,
                link_id: &str,
                turn_seq: u64,
                _: &str,
                _: &str,
            ) -> io::Result<super::super::ExternalResumeResult> {
                lock(&self.resumed).push(link_id.to_owned());
                Ok(super::super::ExternalResumeResult::Resumed {
                    link: Box::new(self.link.clone()),
                    session_id: SessionId(44),
                    turn_seq: turn_seq + 1,
                    queued_count: 0,
                })
            }
            fn reply_orchestration_gate(
                &self,
                _: &str,
                _: &str,
                _: Option<String>,
                _: &str,
            ) -> io::Result<()> {
                Ok(())
            }
            fn update_connector_status(&self, _: BotConnectorStatus) {}
            fn get_bot_config(&self, bot_id: &BotId) -> Option<BotConfig> {
                (&self.bot.id == bot_id).then(|| self.bot.clone())
            }
            fn list_bots(&self) -> Vec<BotConfig> {
                vec![self.bot.clone()]
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let users_info_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_bg = Arc::clone(&users_info_hits);
        let srv = thread::spawn(move || {
            // Expect: 1 failing users.info (negatively cached!), 1 chat.postMessage (429), 1 retry (200),
            // and 1 chat.update for container.thread_ts Resume.
            for idx in 0..4 {
                let (mut sock, _) = listener.accept().unwrap();
                let (path, _, _) = read_http(&mut sock);
                let (status, hdrs, body) = if path.starts_with("/users.info") {
                    hits_bg.fetch_add(1, Ordering::AcqRel);
                    ("200 OK", "", r#"{"ok":false,"error":"missing_scope"}"#)
                } else if idx == 1 && path.ends_with("/chat.postMessage") {
                    (
                        "429 Too Many Requests",
                        "Retry-After: 0.05\r\n",
                        r#"{"ok":false,"error":"ratelimited"}"#,
                    )
                } else if path.ends_with("/chat.postMessage") {
                    ("200 OK", "", r#"{"ok":true,"ts":"900.1"}"#)
                } else {
                    ("200 OK", "", r#"{"ok":true}"#)
                };
                let wire = format!(
                    "HTTP/1.1 {status}\r\n{hdrs}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(wire.as_bytes()).unwrap();
            }
        });

        let bot_id = BotId::new("bot-sl-edge").unwrap();
        let bot = BotConfig::new(bot_id.clone(), "SlackEdge", "claude", 1_000).unwrap();
        let link = krill_proto::bots::ExternalConversationLink {
            id: "lnk-cont-1".to_owned(),
            bot_id: bot_id.clone(),
            source: ExternalSource::Slack,
            workspace_id: Some("T1".to_owned()),
            channel_id: "C_DEV".to_owned(),
            thread_id: Some("200.1".to_owned()),
            session_id: Some(SessionId(44)),
            acts_for: ActsFor::Owner,
            created_at_ms: 1,
            updated_at_ms: 1,
        };
        let bridge = Arc::new(CapBridge {
            bot,
            dispatched: Mutex::new(Vec::new()),
            link,
            resumed: Mutex::new(Vec::new()),
        });
        let bridge_dyn: Arc<dyn ConnectorBridge> = bridge.clone();
        let router = Arc::new(ConversationRouter::new(Arc::clone(&bridge_dyn)));
        let sender = Arc::new(SlackSender::new(
            &format!("http://{addr}"),
            Zeroizing::new("xoxb-edge".to_owned()),
        ));

        // 1. Negative caching of users.info: 2 calls hit server only ONCE.
        assert_eq!(sender.resolve_sender_name("U_NOSCOPE"), "U_NOSCOPE");
        assert_eq!(sender.resolve_sender_name("U_NOSCOPE"), "U_NOSCOPE");
        assert_eq!(users_info_hits.load(Ordering::Acquire), 1);

        // 2. HTTP 429 Retry-After retry succeeds on chat.postMessage.
        let target = DeliveryTarget {
            source: ExternalSource::Slack,
            workspace_id: Some("T1".to_owned()),
            channel_id: "C_DEV".to_owned(),
            thread_id: None,
            reply_to_message_id: None,
        };
        assert_eq!(
            sender.send_message(&target, "hello retry").unwrap(),
            "900.1"
        );

        // 3. DM app_mention stays unthreaded (`thread_id == None`, no thread fork!).
        let mut seen = VecDeque::new();
        let dm_app_mention = json!({
            "team_id": "T1",
            "event": {
                "type": "app_mention",
                "user": "U_NOSCOPE",
                "channel": "D999",
                "channel_type": "im",
                "text": "<@U_BOT|krill> continue dm",
                "ts": "300.1"
            }
        });
        handle_events_api(
            &bot_id,
            Some("U_BOT"),
            &sender,
            &bridge_dyn,
            &router,
            &dm_app_mention,
            &mut seen,
        );
        assert_eq!(lock(&bridge.dispatched).len(), 1);
        assert_eq!(lock(&bridge.dispatched)[0].thread_id, None);
        assert_eq!(lock(&bridge.dispatched)[0].text, "continue dm");

        // 4. Subtype allowlist rejects system subtypes (group_join, channel_topic) and allows file_share.
        for blocked_sub in ["group_join", "channel_topic", "pinned_item", "tombstone"] {
            let ev = json!({
                "team_id": "T1",
                "event": {
                    "type": "message",
                    "subtype": blocked_sub,
                    "user": "U_NOSCOPE",
                    "channel": "D999",
                    "channel_type": "im",
                    "text": "system noise",
                    "ts": format!("301.{blocked_sub}")
                }
            });
            handle_events_api(
                &bot_id,
                Some("U_BOT"),
                &sender,
                &bridge_dyn,
                &router,
                &ev,
                &mut seen,
            );
        }
        assert_eq!(lock(&bridge.dispatched).len(), 1);

        let file_share_ev = json!({
            "team_id": "T1",
            "event": {
                "type": "message",
                "subtype": "file_share",
                "user": "U_NOSCOPE",
                "channel": "D999",
                "channel_type": "im",
                "text": "attached logs",
                "ts": "302.1"
            }
        });
        handle_events_api(
            &bot_id,
            Some("U_BOT"),
            &sender,
            &bridge_dyn,
            &router,
            &file_share_ev,
            &mut seen,
        );
        assert_eq!(lock(&bridge.dispatched).len(), 2);

        // 5. handle_interactive falls back to container.thread_ts before container.message_ts.
        let container_click = json!({
            "type": "block_actions",
            "team": {"id": "T1"},
            "user": {"id": "U_NOSCOPE", "username": "dev"},
            "container": {
                "channel_id": "C_DEV",
                "thread_ts": "200.1",
                "message_ts": "500.9"
            },
            "actions": [{
                "action_id": SLACK_RESUME_ACTION_ID,
                "value": format!("resume:{}:lnk-cont-1:2", bot_id.as_str())
            }]
        });
        handle_interactive(&bot_id, &sender, &router, &container_click);
        assert_eq!(*lock(&bridge.resumed), vec!["lnk-cont-1".to_owned()]);

        srv.join().unwrap();
    }

    #[test]
    fn slack_gates_connected_on_hello_reports_disconnected_on_backoff_and_retries_auth_test() {
        struct StatusCaptureBridge {
            bot: BotConfig,
            statuses: Mutex<Vec<BotConnectorStatus>>,
            dispatched: Mutex<Vec<InboundExternalMessage>>,
        }
        impl ConnectorBridge for StatusCaptureBridge {
            fn dispatch_external_message(
                &self,
                msg: InboundExternalMessage,
            ) -> io::Result<DispatchOutcome> {
                let link = krill_proto::bots::ExternalConversationLink {
                    id: "lnk-auth".to_owned(),
                    bot_id: msg.bot_id.clone(),
                    source: msg.source,
                    workspace_id: msg.workspace_id.clone(),
                    channel_id: msg.channel_id.clone(),
                    thread_id: msg.thread_id.clone(),
                    session_id: Some(SessionId(45)),
                    acts_for: msg.acts_for.clone(),
                    created_at_ms: 1,
                    updated_at_ms: 1,
                };
                lock(&self.dispatched).push(msg);
                Ok(DispatchOutcome {
                    link,
                    session_id: SessionId(45),
                    started_new_session: true,
                })
            }
            fn check_or_request_access(
                &self,
                _: &BotId,
                _: ExternalSource,
                _: &str,
                _: &str,
                _: &str,
            ) -> io::Result<AccessDecision> {
                Ok(AccessDecision::Allowed)
            }
            fn resolve_secret(
                &self,
                _: &BotId,
                _: Option<&str>,
                _: &str,
            ) -> io::Result<Option<Zeroizing<String>>> {
                Ok(None)
            }
            fn lookup_or_create_link(
                &self,
                bot_id: &BotId,
                source: ExternalSource,
                workspace_id: Option<&str>,
                channel_id: &str,
                thread_id: Option<&str>,
                acts_for: ActsFor,
            ) -> io::Result<krill_proto::bots::ExternalConversationLink> {
                Ok(krill_proto::bots::ExternalConversationLink {
                    id: "lnk-auth".to_owned(),
                    bot_id: bot_id.clone(),
                    source,
                    workspace_id: workspace_id.map(ToOwned::to_owned),
                    channel_id: channel_id.to_owned(),
                    thread_id: thread_id.map(ToOwned::to_owned),
                    session_id: Some(SessionId(45)),
                    acts_for,
                    created_at_ms: 1,
                    updated_at_ms: 1,
                })
            }
            fn reply_orchestration_gate(
                &self,
                _: &str,
                _: &str,
                _: Option<String>,
                _: &str,
            ) -> io::Result<()> {
                Ok(())
            }
            fn update_connector_status(&self, st: BotConnectorStatus) {
                lock(&self.statuses).push(st);
            }
            fn get_bot_config(&self, bot_id: &BotId) -> Option<BotConfig> {
                (&self.bot.id == bot_id).then(|| self.bot.clone())
            }
            fn list_bots(&self) -> Vec<BotConfig> {
                vec![self.bot.clone()]
            }
        }

        let api_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let api_addr = api_listener.local_addr().unwrap();
        let ws_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let ws_addr = ws_listener.local_addr().unwrap();
        let stop = Arc::new(StopFlag::default());
        let stop_api = Arc::clone(&stop);
        let auth_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let auth_bg = Arc::clone(&auth_calls);

        let api_thread = thread::spawn(move || {
            api_listener.set_nonblocking(true).ok();
            let ws_url = format!("ws://{ws_addr}/link");
            while !stop_api.is_stopped() {
                match api_listener.accept() {
                    Ok((mut sock, _)) => {
                        sock.set_nonblocking(false).ok();
                        sock.set_read_timeout(Some(Duration::from_secs(2))).ok();
                        let (path, _, _) = read_http(&mut sock);
                        let resp = if path.ends_with("/auth.test") {
                            let n = auth_bg.fetch_add(1, Ordering::AcqRel);
                            // Fail startup (0), conn 0 connect (1), AND conn 1 connect (2);
                            // succeed mid-session (3) when events_api triggers cooldown retry!
                            if n < 3 {
                                json!({"ok": false, "error": "internal_error"})
                            } else {
                                json!({"ok": true, "user_id": "U_RECOVERED", "team": "Krill"})
                            }
                        } else if path.starts_with("/users.info") {
                            json!({"ok": true, "user": {"name": "alice"}})
                        } else {
                            json!({"ok": true, "url": ws_url})
                        };
                        let body = serde_json::to_vec(&resp).unwrap();
                        let wire = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                            body.len()
                        );
                        sock.write_all(wire.as_bytes()).ok();
                        sock.write_all(&body).ok();
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let stop_ws = Arc::clone(&stop);
        let ws_thread = thread::spawn(move || {
            // Connection 0: drop cleanly BEFORE sending "hello" -> must NEVER report Connected,
            // and MUST report Disconnected before backoff!
            let (mut s0, _) = ws_listener.accept().unwrap();
            accept_ws_test_handshake(&mut s0).unwrap();
            write_server_frame(&mut s0, true, 0x8, &[0x03, 0xe8]).unwrap();
            drop(s0);

            // Connection 1: send "hello" then an app_mention referencing U_RECOVERED -> auth.test
            // retries and strips `<@U_RECOVERED>` cleanly!
            let (mut s1, _) = ws_listener.accept().unwrap();
            accept_ws_test_handshake(&mut s1).unwrap();
            s1.set_read_timeout(Some(Duration::from_secs(3))).ok();
            write_server_frame(&mut s1, true, 0x1, br#"{"type":"hello"}"#).unwrap();
            let ev = json!({
                "envelope_id": "env-rec",
                "type": "events_api",
                "payload": {
                    "team_id": "T1",
                    "event": {
                        "type": "app_mention",
                        "user": "U_ALICE",
                        "channel": "C_DEV",
                        "text": "<@U_RECOVERED> hello after auth recovery",
                        "ts": "500.1"
                    }
                }
            })
            .to_string();
            write_server_frame(&mut s1, true, 0x1, ev.as_bytes()).unwrap();
            read_client_frame(&mut s1).ok();
            thread::sleep(Duration::from_millis(120));
            stop_ws.signal();
        });

        let bot_id = BotId::new("sl-auth-rec").unwrap();
        let bot = BotConfig::new(bot_id, "SlAuthRec", "claude", 1_000).unwrap();
        let bridge = Arc::new(StatusCaptureBridge {
            bot: bot.clone(),
            statuses: Mutex::new(Vec::new()),
            dispatched: Mutex::new(Vec::new()),
        });
        let bridge_dyn: Arc<dyn ConnectorBridge> = bridge.clone();
        let router = Arc::new(ConversationRouter::new(Arc::clone(&bridge_dyn)));
        let sender = Arc::new(SlackSender::new(
            &format!("http://{api_addr}"),
            Zeroizing::new("xoxb-rec".to_owned()),
        ));
        let timings = SlackLoopTimings {
            ping_interval: Duration::from_secs(30),
            pong_timeout: Duration::from_secs(20),
            healthy_uptime: Duration::from_secs(30),
            initial_backoff_ms: 40,
            max_backoff_ms: 200,
            auth_retry_cooldown: Duration::ZERO,
        };
        run_slack_loop_with_timings(
            &bot,
            &Zeroizing::new("xapp-rec".to_owned()),
            &sender,
            &bridge_dyn,
            &router,
            &stop,
            timings,
        );
        ws_thread.join().unwrap();
        api_thread.join().unwrap();

        let states: Vec<ConnectorHealthState> =
            lock(&bridge.statuses).iter().map(|s| s.state).collect();
        // Connection 0 dropped without hello: sequence starts Connecting -> Disconnected -> Connecting -> Connected.
        assert!(states.len() >= 4, "states={states:?}");
        assert_eq!(states[0], ConnectorHealthState::Connecting);
        assert_eq!(states[1], ConnectorHealthState::Disconnected);
        assert_eq!(states[2], ConnectorHealthState::Connecting);
        assert_eq!(states[3], ConnectorHealthState::Connected);

        let disp = lock(&bridge.dispatched);
        assert_eq!(disp.len(), 1);
        assert_eq!(disp[0].text, "hello after auth recovery");
    }

    #[test]
    fn auth_cache_suppresses_retry_until_cooldown_elapses() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_srv = Arc::clone(&calls);
        let srv = thread::spawn(move || {
            for idx in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap();
                assert!(n > 0, "expected HTTP auth.test request");
                calls_srv.fetch_add(1, Ordering::SeqCst);
                let body = if idx == 0 {
                    r#"{"ok":false,"error":"ratelimited"}"#
                } else {
                    r#"{"ok":true,"user_id":"U_BOT","team":"Acme"}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(resp.as_bytes()).unwrap();
            }
        });

        let sender = SlackSender::new(
            &format!("http://{addr}"),
            Zeroizing::new("xoxb-cooldown".to_owned()),
        );
        let cache = Arc::new(Mutex::new(SlackAuthCache {
            bot_user_id: None,
            account_label: None,
            last_attempt: Some(Instant::now()),
            retry_cooldown: Duration::from_secs(60),
        }));

        // Inside cooldown window: no HTTP call is issued.
        assert_eq!(SlackAuthCache::refresh_if_needed(&cache, &sender), None);
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        // First real attempt fails and records a fresh timestamp, suppressing immediate retry.
        lock(&cache).last_attempt = None;
        assert_eq!(SlackAuthCache::refresh_if_needed(&cache, &sender), None);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(SlackAuthCache::refresh_if_needed(&cache, &sender), None);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // After cooldown expires, retry succeeds and caches bot_user_id + account_label.
        lock(&cache).last_attempt = Instant::now().checked_sub(Duration::from_secs(61));
        assert_eq!(
            SlackAuthCache::refresh_if_needed(&cache, &sender).as_deref(),
            Some("U_BOT")
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            SlackAuthCache::account_label(&cache).as_deref(),
            Some("Acme")
        );

        // Subsequent call serves cached value without hitting the server again.
        assert_eq!(
            SlackAuthCache::refresh_if_needed(&cache, &sender).as_deref(),
            Some("U_BOT")
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        srv.join().unwrap();
    }

    #[test]
    fn handle_events_api_locked_drops_seen_events_before_dispatch_io() {
        use krill_proto::bots::ExternalConversationLink;
        use std::sync::Condvar;
        use std::sync::atomic::AtomicBool;

        struct BlockingChannelBridge {
            bot: BotConfig,
            entered_a: (Mutex<bool>, Condvar),
            release_a: (Mutex<bool>, Condvar),
            b_dispatched: (Mutex<bool>, Condvar),
        }

        impl ConnectorBridge for BlockingChannelBridge {
            fn dispatch_external_message(
                &self,
                msg: InboundExternalMessage,
            ) -> io::Result<DispatchOutcome> {
                if msg.channel_id == "C_SLOW" {
                    *lock(&self.entered_a.0) = true;
                    self.entered_a.1.notify_all();
                    let mut g = lock(&self.release_a.0);
                    while !*g {
                        g = self.release_a.1.wait(g).unwrap();
                    }
                } else if msg.channel_id == "C_FAST" {
                    *lock(&self.b_dispatched.0) = true;
                    self.b_dispatched.1.notify_all();
                }
                Ok(DispatchOutcome {
                    link: ExternalConversationLink {
                        id: format!("lnk-{}", msg.channel_id),
                        bot_id: self.bot.id.clone(),
                        source: ExternalSource::Slack,
                        workspace_id: msg.workspace_id,
                        channel_id: msg.channel_id,
                        thread_id: msg.thread_id,
                        session_id: Some(SessionId(55)),
                        acts_for: ActsFor::Owner,
                        created_at_ms: 1,
                        updated_at_ms: 1,
                    },
                    session_id: SessionId(55),
                    started_new_session: false,
                })
            }
            fn check_or_request_access(
                &self,
                _: &BotId,
                _: ExternalSource,
                _: &str,
                _: &str,
                _: &str,
            ) -> io::Result<AccessDecision> {
                Ok(AccessDecision::Allowed)
            }
            fn resolve_secret(
                &self,
                _: &BotId,
                _: Option<&str>,
                _: &str,
            ) -> io::Result<Option<Zeroizing<String>>> {
                Ok(None)
            }
            fn lookup_or_create_link(
                &self,
                bot_id: &BotId,
                source: ExternalSource,
                workspace_id: Option<&str>,
                channel_id: &str,
                thread_id: Option<&str>,
                acts_for: ActsFor,
            ) -> io::Result<ExternalConversationLink> {
                Ok(ExternalConversationLink {
                    id: format!("lnk-{channel_id}"),
                    bot_id: bot_id.clone(),
                    source,
                    workspace_id: workspace_id.map(ToOwned::to_owned),
                    channel_id: channel_id.to_owned(),
                    thread_id: thread_id.map(ToOwned::to_owned),
                    session_id: Some(SessionId(55)),
                    acts_for,
                    created_at_ms: 1,
                    updated_at_ms: 1,
                })
            }
            fn reply_orchestration_gate(
                &self,
                _: &str,
                _: &str,
                _: Option<String>,
                _: &str,
            ) -> io::Result<()> {
                Ok(())
            }
            fn update_connector_status(&self, _: BotConnectorStatus) {}
            fn get_bot_config(&self, _: &BotId) -> Option<BotConfig> {
                Some(self.bot.clone())
            }
            fn list_bots(&self) -> Vec<BotConfig> {
                vec![self.bot.clone()]
            }
        }

        let bot_id = BotId::new("sl-nolock").unwrap();
        let bot = BotConfig::new(bot_id.clone(), "SlNoLock", "claude", 1_000).unwrap();
        let bridge = Arc::new(BlockingChannelBridge {
            bot,
            entered_a: (Mutex::new(false), Condvar::new()),
            release_a: (Mutex::new(false), Condvar::new()),
            b_dispatched: (Mutex::new(false), Condvar::new()),
        });
        let bridge_dyn: Arc<dyn ConnectorBridge> = bridge.clone();
        let router = Arc::new(ConversationRouter::new(Arc::clone(&bridge_dyn)));
        // Point sender to an unreachable localhost port? Better: resolve_sender_name fails fast on
        // invalid URL or cached name; use an immediate-EOF local listener so resolve_sender_name
        // returns quickly without waiting on DNS/timeouts.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let api_addr = listener.local_addr().unwrap();
        let api_stop = Arc::new(AtomicBool::new(false));
        let api_stop_bg = Arc::clone(&api_stop);
        let api_thread = thread::spawn(move || {
            listener.set_nonblocking(true).ok();
            while !api_stop_bg.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).ok();
                        stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
                        let _ = read_http(&mut stream);
                        let body = r#"{"ok":true,"ts":"999.1","user":{"real_name":"Alice"}}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        stream.write_all(resp.as_bytes()).ok();
                        stream.flush().ok();
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        let sender = Arc::new(SlackSender::new(
            &format!("http://{api_addr}"),
            Zeroizing::new("xoxb-nolock".to_owned()),
        ));
        let seen = Arc::new(Mutex::new(VecDeque::<String>::new()));

        let slow_payload = json!({
            "team_id": "T1",
            "event": {
                "type": "app_mention",
                "user": "U1",
                "channel": "C_SLOW",
                "text": "<@U_BOT> slow task",
                "ts": "100.1"
            }
        });
        let fast_payload = json!({
            "team_id": "T1",
            "event": {
                "type": "app_mention",
                "user": "U2",
                "channel": "C_FAST",
                "text": "<@U_BOT> fast task",
                "ts": "100.2"
            }
        });

        let bot_id_a = bot_id.clone();
        let sender_a = Arc::clone(&sender);
        let bridge_a = Arc::clone(&bridge_dyn);
        let router_a = Arc::clone(&router);
        let seen_a = Arc::clone(&seen);
        let t_slow = thread::spawn(move || {
            handle_events_api_locked(
                &bot_id_a,
                Some("U_BOT"),
                &sender_a,
                &bridge_a,
                &router_a,
                &slow_payload,
                &seen_a,
            );
        });

        // Wait until slow event is blocked inside `dispatch_external_message`.
        {
            let g = lock(&bridge.entered_a.0);
            let (g, _) = bridge
                .entered_a
                .1
                .wait_timeout_while(g, Duration::from_secs(3), |entered| !*entered)
                .unwrap();
            assert!(*g, "slow event must reach dispatch_external_message");
        }

        // Fast event on another channel MUST complete while slow event is still blocked!
        let bot_id_b = bot_id.clone();
        let sender_b = Arc::clone(&sender);
        let bridge_b = Arc::clone(&bridge_dyn);
        let router_b = Arc::clone(&router);
        let seen_b = Arc::clone(&seen);
        let t_fast = thread::spawn(move || {
            handle_events_api_locked(
                &bot_id_b,
                Some("U_BOT"),
                &sender_b,
                &bridge_b,
                &router_b,
                &fast_payload,
                &seen_b,
            );
        });
        {
            let g = lock(&bridge.b_dispatched.0);
            let (g, _) = bridge
                .b_dispatched
                .1
                .wait_timeout_while(g, Duration::from_secs(3), |done| !*done)
                .unwrap();
            assert!(
                *g,
                "seen_events lock must NOT be held across dispatch I/O and block other channels"
            );
        }

        // Duplicate slow event must still be deduplicated cleanly while slow event is running.
        assert!(lock(&seen).iter().any(|k| k == "C_SLOW:100.1"));
        assert!(lock(&seen).iter().any(|k| k == "C_FAST:100.2"));

        *lock(&bridge.release_a.0) = true;
        bridge.release_a.1.notify_all();
        t_fast.join().unwrap();
        t_slow.join().unwrap();
        api_stop.store(true, Ordering::Release);
        api_thread.join().unwrap();
    }

    #[test]
    fn p5_slack_item_question_blocks_chunking_truncation_and_callback_auth() {
        use crate::bots::connectors::AccessDecision;
        use crate::bots::connectors::router::{
            ConversationRouter, ItemAnswerCallbackOutcome, encode_item_answer_callback,
            parse_item_answer_callback,
        };
        use krill_proto::bots::{
            ActsFor, BotItem, BotItemActor, BotItemDecision, BotItemEvent, BotItemEventKind,
            BotItemStatus, ExternalConversationLink,
        };

        struct CardBridge {
            bot: BotConfig,
            link: ExternalConversationLink,
            item: BotItem,
            requests: Mutex<Vec<String>>,
        }
        impl ConnectorBridge for CardBridge {
            fn dispatch_external_message(
                &self,
                _msg: InboundExternalMessage,
            ) -> io::Result<crate::bots::connectors::DispatchOutcome> {
                Err(io::Error::other("unused"))
            }
            fn check_or_request_access(
                &self,
                _bot_id: &BotId,
                _source: ExternalSource,
                sender_id: &str,
                _sender_name: &str,
                _channel_id: &str,
            ) -> io::Result<AccessDecision> {
                if sender_id == "U_OWNER" {
                    Ok(AccessDecision::Allowed)
                } else {
                    Ok(AccessDecision::Denied("nope".to_owned()))
                }
            }
            fn resolve_secret(
                &self,
                _bot_id: &BotId,
                _explicit_ref: Option<&str>,
                _fallback_key: &str,
            ) -> io::Result<Option<Zeroizing<String>>> {
                Ok(None)
            }
            fn lookup_or_create_link(
                &self,
                _bot_id: &BotId,
                _source: ExternalSource,
                _workspace_id: Option<&str>,
                _channel_id: &str,
                _thread_id: Option<&str>,
                _acts_for: ActsFor,
            ) -> io::Result<ExternalConversationLink> {
                Ok(self.link.clone())
            }
            fn reply_orchestration_gate(
                &self,
                _gate_id: &str,
                _decision: &str,
                _rationale: Option<String>,
                _resolved_by: &str,
            ) -> io::Result<()> {
                Ok(())
            }
            fn update_connector_status(&self, _status: BotConnectorStatus) {}
            fn get_bot_config(&self, _bot_id: &BotId) -> Option<BotConfig> {
                Some(self.bot.clone())
            }
            fn list_bots(&self) -> Vec<BotConfig> {
                vec![self.bot.clone()]
            }
            fn get_link(&self, link_id: &str) -> io::Result<Option<ExternalConversationLink>> {
                Ok((link_id == self.link.id).then(|| self.link.clone()))
            }
            fn get_item_origin_link(&self, item_uid: &str) -> io::Result<Option<String>> {
                Ok((item_uid == self.item.uid).then(|| self.link.id.clone()))
            }
            fn answer_bot_item(
                &self,
                _item_id: &str,
                _option_index: u32,
                _decision_id: Option<&str>,
                request_id: &str,
            ) -> io::Result<BotItem> {
                let mut seen = lock(&self.requests);
                if !seen.iter().any(|r| r == request_id) {
                    seen.push(request_id.to_owned());
                }
                Ok(self.item.clone())
            }
        }

        let bot_id = BotId::new("bot-slack-card").unwrap();
        let long_opt = "A".repeat(120);
        let item = BotItem {
            uid: "item-card-1".to_owned(),
            number: 7,
            owner_bot_id: bot_id.clone(),
            title: "Deploy strategy".to_owned(),
            description: None,
            done_means: None,
            status: BotItemStatus::NeedsYou,
            close_note: None,
            links: Vec::new(),
            events: vec![BotItemEvent {
                id: 1,
                item_uid: "item-card-1".to_owned(),
                kind: BotItemEventKind::Commented,
                actor: BotItemActor::Bot {
                    bot_id: bot_id.clone(),
                    session_id: None,
                },
                text: "Pick rollout settings".to_owned(),
                decisions: vec![
                    BotItemDecision {
                        question: "Which target?".to_owned(),
                        options: vec![
                            long_opt,
                            "Opt2".to_owned(),
                            "Opt3".to_owned(),
                            "Opt4".to_owned(),
                            "Opt5".to_owned(),
                            "Opt6".to_owned(),
                            "Opt7".to_owned(),
                        ],
                        recommended: Some(1),
                        multi: false,
                    },
                    BotItemDecision {
                        question: "Notify team?".to_owned(),
                        options: vec!["Yes".to_owned(), "No".to_owned()],
                        recommended: Some(0),
                        multi: false,
                    },
                ],
                created_at_ms: 1_000,
            }],
            snoozed_until_ms: None,
            version: 1,
            last_activity_at_ms: 1_000,
            created_at_ms: 1_000,
            updated_at_ms: 1_000,
            closed_at_ms: None,
            waiting_reason: None,
            waiting_since_ms: None,
        };

        let blocks = SlackSender::build_item_question_blocks(&item);
        let arr = blocks.as_array().unwrap();
        let action_blocks: Vec<&Value> = arr
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("actions"))
            .collect();
        // 7 options -> 2 action blocks (5 + 2), plus 1 action block for 2nd question = 3 total.
        assert_eq!(action_blocks.len(), 3);
        assert_eq!(action_blocks[0]["elements"].as_array().unwrap().len(), 5);
        assert_eq!(action_blocks[1]["elements"].as_array().unwrap().len(), 2);
        assert_eq!(action_blocks[2]["elements"].as_array().unwrap().len(), 2);

        // 75-char truncation on first button label.
        let btn0_text = action_blocks[0]["elements"][0]["text"]["text"]
            .as_str()
            .unwrap();
        assert_eq!(btn0_text.chars().count(), 75);
        assert!(btn0_text.ends_with('\u{2026}'));

        // Primary style applied only to recommended option.
        assert_eq!(action_blocks[0]["elements"][1]["style"], "primary");
        assert!(action_blocks[0]["elements"][0].get("style").is_none());

        // Callback encode/parse roundtrip.
        let encoded = encode_item_answer_callback("item-card-1", 0, 1);
        assert_eq!(
            parse_item_answer_callback(&encoded),
            Some(("item-card-1", 0, 1))
        );
        assert_eq!(parse_item_answer_callback("gate:1:approve"), None);

        // Settled item renders checkmark context with zero action blocks.
        let mut settled = item.clone();
        settled.status = BotItemStatus::Working;
        settled.events.push(BotItemEvent {
            id: 2,
            item_uid: "item-card-1".to_owned(),
            kind: BotItemEventKind::Commented,
            actor: BotItemActor::Owner {
                device: Some("slack".to_owned()),
            },
            text: "Selected Opt2".to_owned(),
            decisions: Vec::new(),
            created_at_ms: 2_000,
        });
        let settled_blocks = SlackSender::build_item_question_blocks(&settled);
        assert!(
            settled_blocks
                .as_array()
                .unwrap()
                .iter()
                .all(|b| b["type"] != "actions")
        );

        // Callback authorization & origin-thread fencing.
        let mut bot = BotConfig::new(bot_id.clone(), "CardBot", "claude", 1_000).unwrap();
        bot.connectors.slack.enabled = true;
        bot.connectors.slack.allowed_channel_ids = vec!["C1".to_owned()];
        bot.connectors.slack.allowed_user_ids = vec!["U_OWNER".to_owned()];
        let link = ExternalConversationLink {
            id: "link-1".to_owned(),
            bot_id: bot_id.clone(),
            source: ExternalSource::Slack,
            workspace_id: Some("T1".to_owned()),
            channel_id: "C1".to_owned(),
            thread_id: Some("100.1".to_owned()),
            session_id: None,
            acts_for: ActsFor::Owner,
            created_at_ms: 1_000,
            updated_at_ms: 1_000,
        };
        let bridge = Arc::new(CardBridge {
            bot,
            link,
            item,
            requests: Mutex::new(Vec::new()),
        });
        let router = ConversationRouter::new(bridge.clone());

        // Unauthorized user denied.
        assert!(matches!(
            router.handle_item_answer_callback_with_context(
                &bot_id,
                ExternalSource::Slack,
                Some("T1"),
                "U_INTRUDER",
                "Bad",
                "C1",
                Some("100.1"),
                Some("200.1"),
                &encoded,
            ),
            ItemAnswerCallbackOutcome::Denied
        ));
        // Cross-thread click denied.
        assert!(matches!(
            router.handle_item_answer_callback_with_context(
                &bot_id,
                ExternalSource::Slack,
                Some("T1"),
                "U_OWNER",
                "Owner",
                "C1",
                Some("999.9"),
                Some("200.1"),
                &encoded,
            ),
            ItemAnswerCallbackOutcome::Denied
        ));
        // Authorized click succeeds and duplicate click keeps a single idempotent request_id.
        for _ in 0..2 {
            assert!(matches!(
                router.handle_item_answer_callback_with_context(
                    &bot_id,
                    ExternalSource::Slack,
                    Some("T1"),
                    "U_OWNER",
                    "Owner",
                    "C1",
                    Some("100.1"),
                    Some("200.1"),
                    &encoded,
                ),
                ItemAnswerCallbackOutcome::Answered { .. }
            ));
        }
        assert_eq!(lock(&bridge.requests).len(), 1);
    }
}
