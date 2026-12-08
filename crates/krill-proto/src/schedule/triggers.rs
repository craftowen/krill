// Automation design reference: Orca (MIT, Copyright (c) 2026 Lovecast Inc.).
// Shared one-shot wait (`once`), event triggers, and webhook contracts; independently implemented for Krill.
//! One-shot wait (`once`), event trigger matching/validation, and webhook contracts for schedules.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::File;
use std::io::{self, Read as _};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{Schedule, ScheduleRun, coalesce_runs, invalid};

/// Filename in the daemon state directory holding per-hook signing secrets (`0o600`).
pub const WEBHOOK_SECRETS_FILE: &str = "webhook-secrets.json";
const MAX_WEBHOOK_SECRETS_FILE: u64 = 128 * 1024;

/// Default expiry window for a one-shot (`once`) wait automation without an explicit `--by` deadline (30 days).
pub const WAIT_EXPIRY_MS: u64 = 30 * 24 * 60 * 60 * 1_000;
/// Maximum allowed deadline horizon from creation for a one-shot (`once`) wait automation (365 days).
pub const WAIT_MAX_DEADLINE_MS: u64 = 365 * 24 * 60 * 60 * 1_000;
/// Sentinel cron value for automations that fire only on events or a one-shot deadline (no recurring cron).
pub const EVENT_ONLY_SCHEDULE: &str = "event-only";
/// Maximum number of event triggers attached to a single automation.
pub const MAX_AUTOMATION_EVENT_TRIGGERS: usize = 20;
/// Maximum UTF-8 byte length of folded event text/payload injected into an automation prompt.
pub const MAX_AUTOMATION_EVENT_TEXT_LENGTH: usize = 4_096;
/// Maximum byte length of a single trigger filter string (repo, branch, from, subject, contains, path, value).
pub const MAX_TRIGGER_FILTER_LENGTH: usize = 200;
/// Maximum number of folded event keys remembered per run for delivery deduplication.
pub const MAX_RUN_EVENT_KEYS: usize = 50;
/// Maximum number of `where` filter clauses on a single webhook trigger.
pub const MAX_WEBHOOK_WHERE_CLAUSES: usize = 8;
/// Maximum number of values in a single `in` webhook filter clause.
pub const MAX_WEBHOOK_WHERE_VALUES: usize = 10;
/// Maximum raw HTTP body size accepted by a webhook trigger endpoint (64 KiB).
pub const MAX_WEBHOOK_BODY_BYTES: usize = 64 * 1024;

/// Supported GitHub event kinds (Orca `AUTOMATION_EVENT_KINDS.github` + `ci_completed` alias).
pub const GITHUB_EVENT_KINDS: &[&str] = &[
    "issue_opened",
    "pr_opened",
    "pr_pushed",
    "pr_merged",
    "comment",
    "review_comment",
    "review",
    "mentioned",
    "review_requested",
    "assigned",
    "ci_failed",
    "ci_passed",
    "ci_finished",
    "ci_completed",
    "pr_conflicted",
    "pr_closed",
    "pr_ready",
    "labeled",
    "issue_closed",
    "deploy_finished",
    "security_alert",
    "workflow_finished",
];

/// Supported Google event kinds (Gmail & Calendar).
pub const GOOGLE_EVENT_KINDS: &[&str] = &[
    "new_email",
    "starting_soon",
    "gmail.new_email",
    "calendar.starting_soon",
];

/// One-shot "wait" configuration: fires at most once on the first matching event or at `by_ms`
/// (defaulting to `created_at_ms + WAIT_EXPIRY_MS`), then auto-cleans up once completed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleOnce {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by_ms: Option<u64>,
}

impl ScheduleOnce {
    /// Timestamp in Unix milliseconds when the scheduler tick takes this one-shot wait:
    /// its explicit `by_ms` deadline, or `created_at_ms + WAIT_EXPIRY_MS` (30 days) without one.
    #[must_use]
    pub const fn due_at_ms(&self, created_at_ms: u64) -> u64 {
        match self.by_ms {
            Some(by) => by,
            None => created_at_ms.saturating_add(WAIT_EXPIRY_MS),
        }
    }
}

/// Returns true when a schedule's cron expression is absent or set to [`EVENT_ONLY_SCHEDULE`].
#[must_use]
pub fn is_event_only_schedule(cron: &str) -> bool {
    let trimmed = cron.trim();
    trimmed.is_empty() || trimmed.eq_ignore_ascii_case(EVENT_ONLY_SCHEDULE)
}

/// Returns true when the schedule has a recurring cron expression (not event-only).
#[must_use]
pub fn has_automation_schedule(schedule: &Schedule) -> bool {
    !is_event_only_schedule(&schedule.cron)
}

/// When the scheduler tick takes a one-shot automation (`Some(due_ms)`), or `None` for non-`once` schedules.
#[must_use]
pub fn once_due_at(schedule: &Schedule, fallback_created_at_ms: u64) -> Option<u64> {
    schedule
        .once
        .as_ref()
        .map(|once| once.due_at_ms(schedule.created_at_ms.unwrap_or(fallback_created_at_ms)))
}

/// Returns true for skipped run phases (`"skipped"` or `"skipped_*"`), which do not burn a `once` run.
#[must_use]
pub fn is_skipped_phase(phase: &str) -> bool {
    phase == "skipped" || phase.starts_with("skipped_")
}

/// Returns true when a run has reached a terminal phase.
#[must_use]
pub fn is_final_run_phase(phase: &str) -> bool {
    matches!(phase, "finished" | "failed") || is_skipped_phase(phase)
}

/// A manual run or a refused/missed/precheck-skipped run never spends the one-shot wait.
#[must_use]
pub fn run_claims_once(run: &ScheduleRun) -> bool {
    run.trigger.as_deref() != Some("manual") && !is_skipped_phase(&run.phase)
}

/// Internal `event_keys` metadata prefix recording a run's millisecond start timestamp so
/// same-minute recreated `once` automations distinguish incarnations without altering `ScheduleRun` wire fields.
pub const RUN_STARTED_AT_MS_PREFIX: &str = "krill:started_at_ms=";

/// Extracts the millisecond start timestamp recorded on `run` (`0` if absent).
#[must_use]
pub fn run_started_at_ms(run: &ScheduleRun) -> u64 {
    run.event_keys
        .iter()
        .find_map(|k| {
            k.strip_prefix(RUN_STARTED_AT_MS_PREFIX)?
                .parse::<u64>()
                .ok()
        })
        .unwrap_or(0)
}

/// Records `started_at_ms` in `run.event_keys` when non-zero.
pub fn record_run_started_at_ms(run: &mut ScheduleRun, started_at_ms: u64) {
    if started_at_ms == 0 {
        return;
    }
    run.event_keys
        .retain(|k| !k.starts_with(RUN_STARTED_AT_MS_PREFIX));
    run.event_keys
        .insert(0, format!("{RUN_STARTED_AT_MS_PREFIX}{started_at_ms}"));
}

/// Returns `true` when `run` belongs to the schedule incarnation created at `created_at_ms`.
/// Compares `run_started_at_ms(run) >= created_ms` when both are non-zero, falling back to
/// [`run_at_or_after_creation`] minute granularity only for legacy records without a millisecond timestamp.
#[must_use]
pub fn run_belongs_to_creation(run: &ScheduleRun, created_at_ms: Option<u64>) -> bool {
    match created_at_ms {
        Some(created_ms) if created_ms > 0 => {
            let started_ms = run_started_at_ms(run);
            if started_ms > 0 {
                started_ms >= created_ms
            } else {
                run_at_or_after_creation(run.minute, Some(created_ms))
            }
        }
        Some(created_ms) => run_at_or_after_creation(run.minute, Some(created_ms)),
        None => true,
    }
}

/// Returns `true` when a run recorded at `run_minute` could belong to a schedule incarnation
/// created at `created_at_ms`. Runs recorded in earlier epoch minutes (`run_minute < created_at_ms / 60_000`)
/// belong to a previous incarnation of the same schedule ID and are ignored, while same-minute runs
/// are preserved.
#[must_use]
pub const fn run_at_or_after_creation(run_minute: u64, created_at_ms: Option<u64>) -> bool {
    match created_at_ms {
        Some(created_ms) => run_minute >= created_ms.wrapping_div(60_000),
        None => true,
    }
}

/// Whether this one-shot automation's single run has already been claimed (started/spawned/finished/failed).
/// Coalesces raw journal records first so a `started` -> `skipped` / `skipped_*` run never burns the one-shot.
#[must_use]
pub fn once_claimed(runs: &[ScheduleRun]) -> bool {
    coalesce_runs(runs).iter().any(run_claims_once)
}

/// Whether a one-shot automation created at `created_at_ms` has already had its run claimed,
/// ignoring historical runs from earlier incarnations of the same schedule ID.
#[must_use]
pub fn once_claimed_since(runs: &[ScheduleRun], created_at_ms: Option<u64>) -> bool {
    let relevant: Vec<ScheduleRun> = runs
        .iter()
        .filter(|run| run_belongs_to_creation(run, created_at_ms))
        .cloned()
        .collect();
    once_claimed(&relevant)
}

/// Whether this one-shot automation's claimed run has reached a final state and may be auto-cleaned.
#[must_use]
pub fn once_run_finished(runs: &[ScheduleRun]) -> bool {
    let coalesced = coalesce_runs(runs);
    let mut claimed = coalesced
        .iter()
        .filter(|run| run_claims_once(run))
        .peekable();
    claimed.peek().is_some() && claimed.all(|run| is_final_run_phase(&run.phase))
}

/// Whether a one-shot automation created at `created_at_ms` has reached a final state and may be
/// auto-cleaned, ignoring historical runs from earlier incarnations of the same schedule ID.
#[must_use]
pub fn once_run_finished_since(runs: &[ScheduleRun], created_at_ms: Option<u64>) -> bool {
    let relevant: Vec<ScheduleRun> = runs
        .iter()
        .filter(|run| run_belongs_to_creation(run, created_at_ms))
        .cloned()
        .collect();
    once_run_finished(&relevant)
}

/// Whether the given event delivery key already reached this run (directly or folded).
#[must_use]
pub fn run_has_event(run: &ScheduleRun, key: &str) -> bool {
    !key.starts_with(RUN_STARTED_AT_MS_PREFIX)
        && (run.event_key.as_deref() == Some(key)
            || run
                .event_keys
                .iter()
                .any(|k| !k.starts_with(RUN_STARTED_AT_MS_PREFIX) && k == key))
}

/// Records an event key on `run`, folding prior keys into `event_keys` up to [`MAX_RUN_EVENT_KEYS`].
pub fn fold_event_key(run: &mut ScheduleRun, key: String) {
    if key.starts_with(RUN_STARTED_AT_MS_PREFIX) || run_has_event(run, &key) {
        return;
    }
    if let Some(prev) = run.event_key.replace(key) {
        let started_ms = run_started_at_ms(run);
        run.event_keys
            .retain(|k| !k.starts_with(RUN_STARTED_AT_MS_PREFIX));
        run.event_keys.push(prev);
        if run.event_keys.len() > MAX_RUN_EVENT_KEYS {
            let excess = run.event_keys.len().saturating_sub(MAX_RUN_EVENT_KEYS);
            run.event_keys.drain(..excess);
        }
        record_run_started_at_ms(run, started_ms);
    }
}

/// Comparison operator for [`WebhookWhere`] JSON payload filters (Orca `WEBHOOK_WHERE_OPS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WebhookFilterOp {
    #[serde(rename = "=", alias = "eq")]
    Eq,
    #[serde(rename = "!=", alias = "ne")]
    Ne,
    #[serde(rename = "in")]
    In,
    #[serde(rename = "contains")]
    Contains,
    #[serde(rename = "exists")]
    Exists,
    #[serde(rename = "!exists", alias = "not_exists")]
    NotExists,
}

/// Single JSON dot-path filter clause evaluated against an incoming webhook payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookWhere {
    pub path: String,
    pub op: WebhookFilterOp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,
}

/// Filter rules attached to an [`AutomationEventTrigger::Webhook`] trigger.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookFilter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contains: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clauses: Vec<WebhookWhere>,
}

/// Event trigger rule that can start an automation without (or in addition to) a cron schedule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AutomationEventTrigger {
    Github {
        event: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
    },
    Google {
        event: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subject: Option<String>,
    },
    Connector {
        source: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        contains: Option<String>,
    },
    Webhook {
        hook_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        secret_hash: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        filter: Option<WebhookFilter>,
    },
}

impl AutomationEventTrigger {
    /// Short compact badge label suitable for list rows and detail headers (e.g. `github:pr_merged`).
    #[must_use]
    pub fn badge_label(&self) -> String {
        match self {
            Self::Github { event, .. } => format!("github:{event}"),
            Self::Google { event, .. } => format!("google:{event}"),
            Self::Connector {
                source, channel, ..
            } => match channel.as_deref().filter(|c| !c.trim().is_empty()) {
                Some(ch) => format!("{source}:{ch}"),
                None => source.clone(),
            },
            Self::Webhook { hook_id, .. } => format!("webhook:{hook_id}"),
        }
    }

    /// Returns true if this is a webhook trigger.
    #[must_use]
    pub const fn is_webhook(&self) -> bool {
        matches!(self, Self::Webhook { .. })
    }
}

/// Incoming event delivered to the daemon scheduler via IPC or a loopback webhook endpoint.
/// Never carries secrets or auth tokens (those travel separately in [`FireEventRequest`]).
/// Note: intentionally omits `skip_serializing_if` because this struct is wire-encoded with `postcard`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationIncomingEvent {
    #[serde(default)]
    pub key: Option<String>,
    pub source: String,
    pub event: String,
    #[serde(default)]
    pub occurred_at_ms: u64,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub actor: Option<String>,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub hook_id: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub payload_json: Option<String>,
}

/// IPC request body for [`crate::control::Request::FireAutomationEvent`].
/// Note: intentionally omits `skip_serializing_if` because this struct is wire-encoded with `postcard`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FireEventRequest {
    pub event: AutomationIncomingEvent,
    /// Optional raw body bytes used to verify HMAC-SHA256 webhook signatures.
    #[serde(default)]
    pub raw_body: Option<Vec<u8>>,
    /// Optional HMAC-SHA256 signature header value (`sha256=<hex>` or `<hex>`).
    #[serde(default)]
    pub signature: Option<String>,
    /// Optional Bearer token for webhook authentication.
    #[serde(default)]
    pub bearer_token: Option<String>,
}

impl fmt::Debug for FireEventRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FireEventRequest")
            .field("event", &self.event)
            .field("raw_body_len", &self.raw_body.as_ref().map(Vec::len))
            .field("signature", &self.signature.as_ref().map(|_| "[REDACTED]"))
            .field(
                "bearer_token",
                &self.bearer_token.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

/// Result of dispatching an incoming automation event against active schedules.
#[expect(
    clippy::struct_field_names,
    reason = "explicit _ids suffix clarifies schedule IDs in JSON/IPC responses"
)]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FireEventResponse {
    pub matched_ids: Vec<String>,
    pub triggered_ids: Vec<String>,
    pub skipped_ids: Vec<String>,
    pub rejected_auth_ids: Vec<String>,
}

/// Returns true when `hook_id` is a valid webhook identifier (`1..=64` ASCII `[A-Za-z0-9_-]`).
#[must_use]
pub fn is_valid_hook_id(hook_id: &str) -> bool {
    !hook_id.is_empty()
        && hook_id.len() <= 64
        && hook_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

/// Redacted store of webhook HMAC signing secrets (`hook_id -> secret`).
/// Plaintext secrets are kept strictly out of `schedules.toml` and never logged.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct WebhookSecrets {
    secrets: BTreeMap<String, String>,
}

impl fmt::Debug for WebhookSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let keys: Vec<&str> = self.secrets.keys().map(String::as_str).collect();
        f.debug_struct("WebhookSecrets")
            .field("hook_ids", &keys)
            .finish()
    }
}

impl WebhookSecrets {
    pub fn load(dir: &Path) -> io::Result<Self> {
        let path = dir.join(WEBHOOK_SECRETS_FILE);
        match File::open(&path) {
            Ok(file) => {
                let mut text = String::new();
                file.take(MAX_WEBHOOK_SECRETS_FILE.saturating_add(1))
                    .read_to_string(&mut text)?;
                if u64::try_from(text.len()).unwrap_or(u64::MAX) > MAX_WEBHOOK_SECRETS_FILE {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "webhook secrets file too large",
                    ));
                }
                let secrets: BTreeMap<String, String> = serde_json::from_str(&text)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                Ok(Self { secrets })
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }

    pub fn save(&self, dir: &Path) -> io::Result<()> {
        let bytes = serde_json::to_vec(&self.secrets).map_err(io::Error::other)?;
        crate::os::write_atomic_0600(&dir.join(WEBHOOK_SECRETS_FILE), &bytes)
    }

    #[must_use]
    pub fn get(&self, hook_id: &str) -> Option<&str> {
        self.secrets.get(hook_id).map(String::as_str)
    }

    pub fn insert(&mut self, hook_id: String, secret: String) {
        self.secrets.insert(hook_id, secret);
    }

    pub fn remove(&mut self, hook_id: &str) -> bool {
        self.secrets.remove(hook_id).is_some()
    }
}

/// Computes canonical `"sha256:<64-hex>"` hash for storing a webhook secret hash in `schedules.toml`.
#[must_use]
pub fn hash_webhook_secret(secret: &str) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, secret.as_bytes());
    let mut hex = String::with_capacity("sha256:".len().saturating_add(64));
    hex.push_str("sha256:");
    for &byte in digest.as_ref() {
        hex.push(hex_digit(byte >> 4));
        hex.push(hex_digit(byte & 0x0f));
    }
    hex
}

fn hex_digit(nibble: u8) -> char {
    match nibble {
        0..=9 => char::from(b'0'.saturating_add(nibble)),
        10..=15 => char::from(b'a'.saturating_add(nibble.saturating_sub(10))),
        _ => '0',
    }
}

/// Decodes `"sha256:<64-hex>"` or bare `"<64-hex>"` into 32 digest bytes.
#[must_use]
pub fn decode_secret_hash(raw: &str) -> Option<[u8; 32]> {
    let hex = raw.trim().strip_prefix("sha256:").unwrap_or(raw.trim());
    let bytes = hex.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let mut out = [0_u8; 32];
    for (idx, &[hi_b, lo_b]) in bytes.as_chunks::<2>().0.iter().enumerate() {
        let hi = hex_nibble(hi_b)?;
        let lo = hex_nibble(lo_b)?;
        if let Some(slot) = out.get_mut(idx) {
            *slot = (hi << 4) | lo;
        }
    }
    Some(out)
}

const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b.saturating_sub(b'0')),
        b'a'..=b'f' => Some(b.saturating_sub(b'a').saturating_add(10)),
        b'A'..=b'F' => Some(b.saturating_sub(b'A').saturating_add(10)),
        _ => None,
    }
}

fn validate_optional_filter(label: &str, value: Option<&str>) -> io::Result<()> {
    if let Some(text) = value
        && (text.trim().is_empty()
            || text.len() > MAX_TRIGGER_FILTER_LENGTH
            || text.chars().any(char::is_control))
    {
        return Err(invalid(format!("invalid trigger filter '{label}'")));
    }
    Ok(())
}

fn validate_webhook_filter(filter: &WebhookFilter) -> io::Result<()> {
    validate_optional_filter("contains", filter.contains.as_deref())?;
    if filter.clauses.len() > MAX_WEBHOOK_WHERE_CLAUSES {
        return Err(invalid("webhook filter exceeds maximum clause count"));
    }
    for clause in &filter.clauses {
        if clause.path.trim().is_empty()
            || clause.path.len() > MAX_TRIGGER_FILTER_LENGTH
            || clause.path.chars().any(char::is_control)
        {
            return Err(invalid("invalid webhook filter path"));
        }
        if clause.values.len() > MAX_WEBHOOK_WHERE_VALUES {
            return Err(invalid("webhook filter clause exceeds maximum values"));
        }
        validate_optional_filter("value", clause.value.as_deref())?;
        for val in &clause.values {
            validate_optional_filter("values", Some(val.as_str()))?;
        }
        match clause.op {
            WebhookFilterOp::Eq | WebhookFilterOp::Ne | WebhookFilterOp::Contains => {
                if clause.value.is_none() {
                    return Err(invalid("webhook filter operator requires a value"));
                }
            }
            WebhookFilterOp::In => {
                if clause.values.is_empty() {
                    return Err(invalid("webhook 'in' filter requires non-empty values"));
                }
            }
            WebhookFilterOp::Exists | WebhookFilterOp::NotExists => {}
        }
    }
    Ok(())
}

/// Validates event trigger rules against Orca parity limits and constraints.
pub fn validate_event_triggers(
    triggers: &[AutomationEventTrigger],
    once: Option<&ScheduleOnce>,
) -> io::Result<()> {
    if triggers.len() > MAX_AUTOMATION_EVENT_TRIGGERS {
        return Err(invalid(format!(
            "automation can have at most {MAX_AUTOMATION_EVENT_TRIGGERS} event triggers"
        )));
    }
    let webhook_count = triggers.iter().filter(|t| t.is_webhook()).count();
    if webhook_count > 1 {
        return Err(invalid("automation can have at most one webhook trigger"));
    }
    for trigger in triggers {
        match trigger {
            AutomationEventTrigger::Github {
                event,
                repo,
                branch,
                from,
            } => {
                if !GITHUB_EVENT_KINDS
                    .iter()
                    .any(|kind| kind.eq_ignore_ascii_case(event))
                {
                    return Err(invalid(format!("unknown github event '{event}'")));
                }
                if event.eq_ignore_ascii_case("workflow_finished")
                    && once.and_then(|o| o.by_ms).is_none()
                {
                    return Err(invalid(
                        "github.workflow_finished requires --once with a --by deadline",
                    ));
                }
                validate_optional_filter("repo", repo.as_deref())?;
                validate_optional_filter("branch", branch.as_deref())?;
                validate_optional_filter("from", from.as_deref())?;
            }
            AutomationEventTrigger::Google {
                event,
                from,
                subject,
            } => {
                if !GOOGLE_EVENT_KINDS
                    .iter()
                    .any(|kind| kind.eq_ignore_ascii_case(event))
                {
                    return Err(invalid(format!("unknown google event '{event}'")));
                }
                validate_optional_filter("from", from.as_deref())?;
                validate_optional_filter("subject", subject.as_deref())?;
            }
            AutomationEventTrigger::Connector {
                source,
                channel,
                from,
                contains,
            } => {
                if source.is_empty()
                    || source.len() > 32
                    || !source
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b))
                    || matches!(source.as_str(), "github" | "google" | "webhook")
                {
                    return Err(invalid(format!("invalid connector source '{source}'")));
                }
                validate_optional_filter("channel", channel.as_deref())?;
                validate_optional_filter("from", from.as_deref())?;
                validate_optional_filter("contains", contains.as_deref())?;
            }
            AutomationEventTrigger::Webhook {
                hook_id,
                secret_hash,
                filter,
            } => {
                if !is_valid_hook_id(hook_id) {
                    return Err(invalid("invalid webhook hook_id"));
                }
                match secret_hash.as_deref() {
                    Some(hash) if decode_secret_hash(hash).is_some() => {}
                    Some(_) => {
                        return Err(invalid(
                            "invalid webhook secret_hash (expected sha256:<64 hex chars>)",
                        ));
                    }
                    None => {
                        return Err(invalid(
                            "webhook trigger requires a secret_hash (use --webhook-secret-env, --webhook-secret-stdin, or secret_hash=sha256:...)",
                        ));
                    }
                }
                if let Some(f) = filter {
                    validate_webhook_filter(f)?;
                }
            }
        }
    }
    Ok(())
}

/// Validates a schedule's `once` configuration (deadline bounds, mutual exclusion with cron,
/// and requirement for either a deadline or at least one event trigger).
pub fn validate_once(schedule: &Schedule) -> io::Result<()> {
    let Some(once) = &schedule.once else {
        return Ok(());
    };
    if has_automation_schedule(schedule) {
        return Err(invalid(
            "run-once automation cannot combine a recurring cron schedule with once",
        ));
    }
    if schedule.triggers.is_empty() && once.by_ms.is_none() {
        return Err(invalid(
            "run-once automation requires at least one event trigger or a --by deadline",
        ));
    }
    if let Some(by_ms) = once.by_ms {
        if by_ms == 0 {
            return Err(invalid("run-once --by deadline must be positive"));
        }
        if let Some(created) = schedule.created_at_ms {
            if by_ms <= created {
                return Err(invalid(
                    "run-once --by deadline must be after creation time",
                ));
            }
            if by_ms > created.saturating_add(WAIT_MAX_DEADLINE_MS) {
                return Err(invalid("run-once --by deadline must be within 365 days"));
            }
        }
    }
    Ok(())
}

fn normalize_github_event(event: &str) -> String {
    let lower = event.trim().to_ascii_lowercase();
    if lower == "ci_completed" {
        "ci_finished".to_owned()
    } else {
        lower
    }
}

fn normalize_google_event(event: &str) -> &str {
    let trimmed = event.trim();
    trimmed
        .strip_prefix("gmail.")
        .or_else(|| trimmed.strip_prefix("calendar."))
        .or_else(|| trimmed.strip_prefix("gmail:"))
        .or_else(|| trimmed.strip_prefix("calendar:"))
        .unwrap_or(trimmed)
}

fn contains_ci(haystack: &str, needle: &str) -> bool {
    haystack
        .to_ascii_lowercase()
        .contains(&needle.to_ascii_lowercase())
}

fn lookup_json_path<'a>(root: &'a serde_json::Value, path: &str) -> Option<&'a serde_json::Value> {
    let mut current = root;
    for segment in path.split('.') {
        if segment.is_empty() {
            return None;
        }
        match current {
            serde_json::Value::Object(map) => {
                current = map.get(segment)?;
            }
            serde_json::Value::Array(items) => {
                let idx = segment.parse::<usize>().ok()?;
                current = items.get(idx)?;
            }
            _ => return None,
        }
    }
    Some(current)
}

fn json_scalar_to_string(val: &serde_json::Value) -> Option<String> {
    match val {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Null => Some("null".to_owned()),
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => None,
    }
}

fn matches_webhook_where(root: Option<&serde_json::Value>, clause: &WebhookWhere) -> bool {
    let found = root.and_then(|v| lookup_json_path(v, &clause.path));
    match clause.op {
        WebhookFilterOp::Exists => found.is_some_and(|v| !v.is_null()),
        WebhookFilterOp::NotExists => found.is_none_or(serde_json::Value::is_null),
        WebhookFilterOp::Eq => {
            let Some(expected) = clause.value.as_deref() else {
                return false;
            };
            found
                .and_then(json_scalar_to_string)
                .is_some_and(|actual| actual == expected)
        }
        WebhookFilterOp::Ne => {
            let Some(expected) = clause.value.as_deref() else {
                return false;
            };
            found
                .and_then(json_scalar_to_string)
                .is_none_or(|actual| actual != expected)
        }
        WebhookFilterOp::In => found
            .and_then(json_scalar_to_string)
            .is_some_and(|actual| clause.values.iter().any(|v| v == &actual)),
        WebhookFilterOp::Contains => {
            let Some(needle) = clause.value.as_deref() else {
                return false;
            };
            found.is_some_and(|val| match val {
                serde_json::Value::String(s) => contains_ci(s, needle),
                serde_json::Value::Array(items) => items
                    .iter()
                    .filter_map(json_scalar_to_string)
                    .any(|item| item == needle),
                _ => json_scalar_to_string(val).is_some_and(|s| contains_ci(&s, needle)),
            })
        }
    }
}

/// Evaluates whether an incoming event matches a configured [`AutomationEventTrigger`].
#[must_use]
pub fn matches_event(trigger: &AutomationEventTrigger, event: &AutomationIncomingEvent) -> bool {
    match trigger {
        AutomationEventTrigger::Github {
            event: trig_event,
            repo,
            branch,
            from,
        } => {
            if !event.source.eq_ignore_ascii_case("github") {
                return false;
            }
            if normalize_github_event(trig_event) != normalize_github_event(&event.event) {
                return false;
            }
            if let Some(expected_repo) = repo
                && !event
                    .repo
                    .as_deref()
                    .is_some_and(|r| r.eq_ignore_ascii_case(expected_repo))
            {
                return false;
            }
            if let Some(expected_branch) = branch
                && event.branch.as_deref().is_none_or(|b| b != expected_branch)
            {
                return false;
            }
            if let Some(expected_from) = from
                && !event
                    .actor
                    .as_deref()
                    .is_some_and(|a| a.eq_ignore_ascii_case(expected_from))
            {
                return false;
            }
            true
        }
        AutomationEventTrigger::Google {
            event: trig_event,
            from,
            subject,
        } => {
            if !(event.source.eq_ignore_ascii_case("google")
                || event.source.eq_ignore_ascii_case("gmail")
                || event.source.eq_ignore_ascii_case("calendar"))
            {
                return false;
            }
            if !normalize_google_event(trig_event)
                .eq_ignore_ascii_case(normalize_google_event(&event.event))
            {
                return false;
            }
            if let Some(expected_from) = from
                && !event
                    .actor
                    .as_deref()
                    .is_some_and(|a| contains_ci(a, expected_from))
            {
                return false;
            }
            if let Some(expected_subject) = subject
                && !event
                    .subject
                    .as_deref()
                    .is_some_and(|s| contains_ci(s, expected_subject))
            {
                return false;
            }
            true
        }
        AutomationEventTrigger::Connector {
            source,
            channel,
            from,
            contains,
        } => {
            if !event.source.eq_ignore_ascii_case(source) {
                return false;
            }
            if let Some(expected_channel) = channel {
                let norm_expected = expected_channel.trim_start_matches('#');
                if !event.channel.as_deref().is_some_and(|c| {
                    c.trim_start_matches('#')
                        .eq_ignore_ascii_case(norm_expected)
                }) {
                    return false;
                }
            }
            if let Some(expected_from) = from
                && !event
                    .actor
                    .as_deref()
                    .is_some_and(|a| a.eq_ignore_ascii_case(expected_from))
            {
                return false;
            }
            if let Some(needle) = contains {
                let matched_text = event
                    .text
                    .as_deref()
                    .is_some_and(|t| contains_ci(t, needle))
                    || event
                        .subject
                        .as_deref()
                        .is_some_and(|s| contains_ci(s, needle))
                    || event
                        .payload_json
                        .as_deref()
                        .is_some_and(|p| contains_ci(p, needle));
                if !matched_text {
                    return false;
                }
            }
            true
        }
        AutomationEventTrigger::Webhook {
            hook_id,
            secret_hash: _,
            filter,
        } => {
            if !event.source.eq_ignore_ascii_case("webhook") {
                return false;
            }
            if event.hook_id.as_deref() != Some(hook_id.as_str()) {
                return false;
            }
            if let Some(filter) = filter {
                if let Some(needle) = filter.contains.as_deref() {
                    let matched = event
                        .payload_json
                        .as_deref()
                        .is_some_and(|p| contains_ci(p, needle))
                        || event
                            .text
                            .as_deref()
                            .is_some_and(|t| contains_ci(t, needle))
                        || event
                            .subject
                            .as_deref()
                            .is_some_and(|s| contains_ci(s, needle));
                    if !matched {
                        return false;
                    }
                }
                if !filter.clauses.is_empty() {
                    let parsed = event
                        .payload_json
                        .as_deref()
                        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok());
                    if !filter
                        .clauses
                        .iter()
                        .all(|clause| matches_webhook_where(parsed.as_ref(), clause))
                    {
                        return false;
                    }
                }
            }
            true
        }
    }
}

#[cfg(test)]
mod once_recreation_tests {
    use super::*;

    #[test]
    fn once_helpers_ignore_runs_predating_recreated_schedule_creation_and_keep_same_minute() {
        let old_finished = vec![
            ScheduleRun {
                id: "wait-deploy".into(),
                minute: 100,
                phase: "started".into(),
                trigger: Some("event".into()),
                ..Default::default()
            },
            ScheduleRun {
                id: "wait-deploy".into(),
                minute: 100,
                phase: "finished".into(),
                trigger: Some("event".into()),
                status: Some(0),
                ..Default::default()
            },
        ];

        // Recreated in a later minute: historical runs must not claim or finish the new schedule.
        let recreated_at_ms = Some(105_u64.saturating_mul(60_000).saturating_add(12_345));
        assert!(!run_at_or_after_creation(100, recreated_at_ms));
        assert!(!once_claimed_since(&old_finished, recreated_at_ms));
        assert!(!once_run_finished_since(&old_finished, recreated_at_ms));

        // Same-minute run (created mid-minute 100, ran in minute 100) must still be counted.
        let same_minute_created_ms = Some(100_u64.saturating_mul(60_000).saturating_add(45_000));
        assert!(run_at_or_after_creation(100, same_minute_created_ms));
        assert!(once_claimed_since(&old_finished, same_minute_created_ms));
        assert!(once_run_finished_since(
            &old_finished,
            same_minute_created_ms
        ));

        // Legacy entries without created_at_ms preserve previous behavior.
        assert!(once_claimed_since(&old_finished, None));
        assert!(once_run_finished_since(&old_finished, None));

        // Same-minute recreated once schedule ignores an earlier run from the same UTC minute
        // when started_at_ms < new created_at_ms.
        let mut earlier_same_min = old_finished;
        for r in &mut earlier_same_min {
            record_run_started_at_ms(r, 100_u64 * 60_000 + 10_000);
        }
        let recreated_same_min_ms = Some(100_u64 * 60_000 + 30_000);
        assert!(!run_belongs_to_creation(
            &earlier_same_min[0],
            recreated_same_min_ms
        ));
        assert!(!once_claimed_since(
            &earlier_same_min,
            recreated_same_min_ms
        ));
        assert!(!once_run_finished_since(
            &earlier_same_min,
            recreated_same_min_ms
        ));
    }
}
