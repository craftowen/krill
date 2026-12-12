// Automation design reference: Orca (MIT, Copyright (c) 2026 Lovecast Inc.).
// Event trigger dispatch, one-shot wait cleanup, constant-time webhook auth, and loopback HTTP trigger endpoint.
//! Automation event ingestion, prompt folding, and loopback webhook verification for `krilld`.

use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use krill_proto::schedule::{
    AutomationEventTrigger, AutomationIncomingEvent, FireEventRequest, FireEventResponse,
    MAX_AUTOMATION_EVENT_TEXT_LENGTH, MAX_WEBHOOK_BODY_BYTES, ScheduleRun as Run, Schedules,
    decode_secret_hash, is_valid_hook_id, load_runs, matches_event, once_claimed_since,
    once_run_finished_since, run_belongs_to_creation, run_has_event,
};
pub use krill_proto::schedule::{WEBHOOK_SECRETS_FILE, WebhookSecrets};

use super::super::{Registry, lock};
use super::{Journal, RunExecutionContext, RunOutcomeRecord, exclusive_wait};

const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;
const MAX_HTTP_HEADERS: usize = 64;
const MAX_HTTP_LINE_BYTES: usize = 4 * 1024;
const HTTP_IO_TIMEOUT: Duration = Duration::from_secs(5);
const HTTP_REQUEST_DEADLINE: Duration = Duration::from_secs(10);
const MAX_CONCURRENT_WEBHOOK_CONNS: usize = 8;
const EVENT_LOCK_WAIT: Duration = Duration::from_secs(5);
const EVENT_LOCK_POLL: Duration = Duration::from_millis(50);

/// Computes `"sha256=<64-hex>"` HMAC-SHA256 signature over `body` using `secret`.
#[must_use]
pub fn compute_hmac_sha256_header(secret: &str, body: &[u8]) -> String {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes());
    let tag = ring::hmac::sign(&key, body);
    let mut out = String::with_capacity("sha256=".len().saturating_add(64));
    out.push_str("sha256=");
    for &byte in tag.as_ref() {
        out.push(hex_digit(byte >> 4));
        out.push(hex_digit(byte & 0x0f));
    }
    out
}

fn hex_digit(nibble: u8) -> char {
    match nibble {
        0..=9 => char::from(b'0'.saturating_add(nibble)),
        10..=15 => char::from(b'a'.saturating_add(nibble.saturating_sub(10))),
        _ => '0',
    }
}

fn decode_hex_32(hex: &str) -> Option<[u8; 32]> {
    let trimmed = hex
        .trim()
        .strip_prefix("sha256=")
        .or_else(|| hex.trim().strip_prefix("SHA256="))
        .unwrap_or_else(|| hex.trim());
    let bytes = trimmed.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let mut out = [0_u8; 32];
    for (idx, chunk) in bytes.as_chunks::<2>().0.iter().enumerate() {
        let hi = hex_nibble(*chunk.first()?)?;
        let lo = hex_nibble(*chunk.get(1)?)?;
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

fn ct_eq_digest(a: &[u8], b: &[u8; 32]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

/// Constant-time webhook authentication verifier supporting both Bearer tokens
/// (SHA-256 compared in constant time) and HMAC-SHA256 body signatures (`ring::hmac::verify`).
/// Never logs or exposes secrets, tokens, or signatures.
#[must_use]
pub fn verify_webhook_auth(
    secret_hash: Option<&str>,
    stored_secret: Option<&str>,
    raw_body: &[u8],
    signature: Option<&str>,
    bearer_token: Option<&str>,
) -> bool {
    let expected_digest = if let Some(hash) = secret_hash {
        let Some(decoded) = decode_secret_hash(hash) else {
            return false;
        };
        decoded
    } else if let Some(secret) = stored_secret.filter(|s| !s.is_empty()) {
        let digest = ring::digest::digest(&ring::digest::SHA256, secret.as_bytes());
        let mut arr = [0_u8; 32];
        if digest.as_ref().len() != arr.len() {
            return false;
        }
        arr.copy_from_slice(digest.as_ref());
        arr
    } else {
        // Fail closed: never accept unauthenticated webhook triggers.
        return false;
    };

    // 1. Constant-time Bearer token check against SHA-256 digest.
    if let Some(token) = bearer_token.map(str::trim).filter(|s| !s.is_empty()) {
        let candidate = ring::digest::digest(&ring::digest::SHA256, token.as_bytes());
        if ct_eq_digest(candidate.as_ref(), &expected_digest) {
            return true;
        }
    }

    // 2. Constant-time HMAC-SHA256 signature verification using the bound stored secret.
    if let (Some(sig), Some(secret)) = (
        signature.map(str::trim).filter(|s| !s.is_empty()),
        stored_secret.filter(|s| !s.is_empty()),
    ) {
        let stored_digest = ring::digest::digest(&ring::digest::SHA256, secret.as_bytes());
        if ct_eq_digest(stored_digest.as_ref(), &expected_digest)
            && let Some(sig_bytes) = decode_hex_32(sig)
        {
            let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes());
            if ring::hmac::verify(&key, raw_body, &sig_bytes).is_ok() {
                return true;
            }
        }
    }

    false
}

fn is_blocked_terminal_control(c: char) -> bool {
    let code = u32::from(c);
    (code < 0x20 && c != '\n' && c != '\t') || code == 0x7f || (0x80..=0x9f).contains(&code)
}

fn sanitize_inline(raw: &str, max_bytes: usize) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !is_blocked_terminal_control(*c))
        .map(|c| if c == '\n' || c == '\t' { ' ' } else { c })
        .collect();
    truncate_utf8(cleaned.trim(), max_bytes)
}

fn truncate_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let end = text.floor_char_boundary(max_bytes);
    text.get(..end).unwrap_or("").to_owned()
}

/// Safely folds incoming event metadata and payload into an automation's prompt,
/// escaping triple backticks, stripping NUL bytes, and bounding the event block
/// to [`MAX_AUTOMATION_EVENT_TEXT_LENGTH`].
#[must_use]
pub fn format_event_prompt(base_prompt: &str, event: &AutomationIncomingEvent) -> String {
    let mut header = String::new();
    header.push_str("[Incoming Automation Event]\n");
    header.push_str("source: ");
    header.push_str(&sanitize_inline(&event.source, 64));
    header.push('\n');
    header.push_str("event: ");
    header.push_str(&sanitize_inline(&event.event, 128));
    header.push('\n');
    for (label, value) in [
        ("repo", event.repo.as_deref()),
        ("branch", event.branch.as_deref()),
        ("channel", event.channel.as_deref()),
        ("actor", event.actor.as_deref()),
        ("subject", event.subject.as_deref()),
        ("hook_id", event.hook_id.as_deref()),
        ("key", event.key.as_deref()),
    ] {
        if let Some(val) = value.filter(|s| !s.trim().is_empty()) {
            header.push_str(label);
            header.push_str(": ");
            header.push_str(&sanitize_inline(val, 200));
            header.push('\n');
        }
    }

    let raw_body = event
        .payload_json
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| event.text.as_deref().filter(|s| !s.trim().is_empty()));

    let mut event_block = header;
    if let Some(body) = raw_body {
        let escaped: String = body
            .chars()
            .filter(|c| !is_blocked_terminal_control(*c))
            .collect::<String>()
            .replace("```", "` ` `");
        let fence_open = "payload:\n```text\n";
        let fence_close = "\n```";
        let overhead = event_block
            .len()
            .saturating_add(fence_open.len())
            .saturating_add(fence_close.len());
        let budget = MAX_AUTOMATION_EVENT_TEXT_LENGTH.saturating_sub(overhead);
        if budget > 0 {
            let bounded = truncate_utf8(escaped.trim(), budget);
            event_block.push_str(fence_open);
            event_block.push_str(&bounded);
            event_block.push_str(fence_close);
        }
    }
    let event_block = truncate_utf8(&event_block, MAX_AUTOMATION_EVENT_TEXT_LENGTH);

    if base_prompt.trim().is_empty() {
        event_block
    } else {
        format!("{base_prompt}\n\n{event_block}")
    }
}

/// Concise, secret-free summary recorded on event-triggered [`Run`] journal records.
#[must_use]
pub fn format_event_summary(event: &AutomationIncomingEvent) -> String {
    let mut summary = format!(
        "{}:{}",
        sanitize_inline(&event.source, 32),
        sanitize_inline(&event.event, 64)
    );
    let mut details = Vec::new();
    if let Some(hook_id) = event.hook_id.as_deref().filter(|s| !s.trim().is_empty()) {
        details.push(format!("hook={}", sanitize_inline(hook_id, 64)));
    }
    if let Some(repo) = event.repo.as_deref().filter(|s| !s.trim().is_empty()) {
        details.push(format!("repo={}", sanitize_inline(repo, 96)));
    }
    if let Some(channel) = event.channel.as_deref().filter(|s| !s.trim().is_empty()) {
        details.push(format!("channel={}", sanitize_inline(channel, 64)));
    }
    if let Some(actor) = event.actor.as_deref().filter(|s| !s.trim().is_empty()) {
        details.push(format!("actor={}", sanitize_inline(actor, 64)));
    }
    if !details.is_empty() {
        summary.push_str(" (");
        summary.push_str(&details.join(", "));
        summary.push(')');
    }
    truncate_utf8(&summary, 256)
}

/// Auto-removes finished one-shot (`once`) automations from `schedules.toml`,
/// matching both `id` and `created_at_ms` so a recreated schedule with the same ID is never deleted.
pub(super) fn cleanup_finished_once_schedules(
    dir: &Path,
    completed: &[(String, Option<u64>)],
) -> io::Result<()> {
    if completed.is_empty() {
        return Ok(());
    }
    let _guard = Schedules::exclusive_edit(dir)?;
    let mut schedules = Schedules::load(dir)?;
    let before = schedules.schedule.len();
    schedules.schedule.retain(|s| {
        !(s.once.is_some()
            && completed
                .iter()
                .any(|(id, created_at_ms)| id == &s.id && s.created_at_ms == *created_at_ms))
    });
    if schedules.schedule.len() != before {
        schedules.save(dir)?;
    }
    Ok(())
}

impl Registry {
    /// Dispatches an incoming event against all enabled schedules with matching event triggers.
    /// For webhook triggers with configured secrets, use [`Self::fire_event_request`] to supply
    /// constant-time HMAC-SHA256 or Bearer credentials.
    pub fn fire_event(&self, event: &AutomationIncomingEvent) -> io::Result<FireEventResponse> {
        self.fire_event_request(&FireEventRequest {
            event: event.clone(),
            raw_body: event.payload_json.as_ref().map(|s| s.as_bytes().to_vec()),
            signature: None,
            bearer_token: None,
        })
    }

    /// Dispatches an incoming event with optional webhook authentication credentials.
    pub fn fire_event_request(&self, req: &FireEventRequest) -> io::Result<FireEventResponse> {
        self.fire_event_request_with_failures(req)
            .map(|(resp, _)| resp)
    }

    fn fire_event_request_with_failures(
        &self,
        req: &FireEventRequest,
    ) -> io::Result<(FireEventResponse, usize)> {
        let Some(dir) = self.dir.as_deref() else {
            return Ok((FireEventResponse::default(), 0));
        };
        if *lock(&self.upgrading) {
            return Ok((FireEventResponse::default(), 0));
        }
        if self
            .holder
            .as_ref()
            .is_some_and(|holder| !holder.is_connected())
        {
            return Ok((FireEventResponse::default(), 0));
        }
        let now_ms = u64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(io::Error::other)?
                .as_millis(),
        )
        .unwrap_or(u64::MAX);
        let minute = now_ms / 60_000;

        let _guard = exclusive_wait(dir, EVENT_LOCK_WAIT, EVENT_LOCK_POLL)?;
        let schedules = Schedules::load(dir)?;
        let secrets = WebhookSecrets::load(dir)?;
        let mut journal = Journal::open(dir)?;
        let mut history = load_runs(dir)?;
        let mut response = FireEventResponse::default();
        let mut failed_count = 0_usize;
        let mut completed_once: Vec<(String, Option<u64>)> = Vec::new();
        let raw_body_slice: &[u8] = req
            .raw_body
            .as_deref()
            .unwrap_or_else(|| req.event.payload_json.as_deref().map_or(&[], str::as_bytes));

        for entry in schedules.schedule {
            if !entry.enabled || entry.triggers.is_empty() {
                continue;
            }
            let mut matched = false;
            let mut auth_rejected = false;
            for trigger in &entry.triggers {
                if let AutomationEventTrigger::Webhook {
                    hook_id,
                    secret_hash,
                    ..
                } = trigger
                {
                    if !req.event.source.eq_ignore_ascii_case("webhook")
                        || req.event.hook_id.as_deref() != Some(hook_id.as_str())
                    {
                        continue;
                    }
                    // Authenticate before evaluating payload filters so untrusted bodies are never
                    // parsed or exposed as a pre-auth filter oracle.
                    let stored = secrets.get(hook_id);
                    if !verify_webhook_auth(
                        secret_hash.as_deref(),
                        stored,
                        raw_body_slice,
                        req.signature.as_deref(),
                        req.bearer_token.as_deref(),
                    ) {
                        tracing::warn!(
                            schedule = %entry.id,
                            hook_id = %hook_id,
                            "rejected webhook trigger due to invalid credentials"
                        );
                        auth_rejected = true;
                        break;
                    }
                    if matches_event(trigger, &req.event) {
                        matched = true;
                        break;
                    }
                } else if matches_event(trigger, &req.event) {
                    matched = true;
                    break;
                }
            }
            if auth_rejected {
                response.rejected_auth_ids.push(entry.id.clone());
                continue;
            }
            if !matched {
                continue;
            }
            response.matched_ids.push(entry.id.clone());

            let entry_history: Vec<Run> = history
                .iter()
                .filter(|r| {
                    r.id == entry.id
                        && (entry.once.is_none() || run_belongs_to_creation(r, entry.created_at_ms))
                })
                .cloned()
                .collect();
            if let Some(key) = req.event.key.as_deref().filter(|k| !k.trim().is_empty())
                && entry_history.iter().any(|r| run_has_event(r, key))
            {
                response.skipped_ids.push(entry.id.clone());
                continue;
            }
            if entry.once.is_some() && once_claimed_since(&entry_history, entry.created_at_ms) {
                response.skipped_ids.push(entry.id.clone());
                continue;
            }

            let entry_id = entry.id.clone();
            let entry_created_at_ms = entry.created_at_ms;
            let is_once = entry.once.is_some();
            let folded_prompt = format_event_prompt(&entry.prompt, &req.event);
            let event_summary = format_event_summary(&req.event);
            let outcome = self.execute_schedule_entry(
                entry,
                RunExecutionContext {
                    dir,
                    target_minute: minute,
                    started_at_ms: now_ms,
                    trigger: "event",
                    event_key: req.event.key.clone(),
                    event_summary: Some(event_summary),
                    prompt_override: Some(folded_prompt),
                },
                &mut journal,
                &mut history,
            )?;
            match outcome {
                RunOutcomeRecord::Skipped => {
                    response.skipped_ids.push(entry_id);
                }
                RunOutcomeRecord::Spawned => {
                    response.triggered_ids.push(entry_id.clone());
                    if is_once {
                        let updated_runs: Vec<Run> = history
                            .iter()
                            .filter(|r| {
                                r.id == entry_id && run_belongs_to_creation(r, entry_created_at_ms)
                            })
                            .cloned()
                            .collect();
                        if once_run_finished_since(&updated_runs, entry_created_at_ms) {
                            completed_once.push((entry_id, entry_created_at_ms));
                        }
                    }
                }
                RunOutcomeRecord::Failed => {
                    failed_count = failed_count.saturating_add(1);
                    if is_once {
                        let updated_runs: Vec<Run> = history
                            .iter()
                            .filter(|r| {
                                r.id == entry_id && run_belongs_to_creation(r, entry_created_at_ms)
                            })
                            .cloned()
                            .collect();
                        if once_run_finished_since(&updated_runs, entry_created_at_ms) {
                            completed_once.push((entry_id, entry_created_at_ms));
                        }
                    }
                }
                RunOutcomeRecord::UpgradeStop => {
                    failed_count = failed_count.saturating_add(1);
                    break;
                }
            }
        }

        if !completed_once.is_empty() {
            cleanup_finished_once_schedules(dir, &completed_once)?;
        }
        Ok((response, failed_count))
    }
}

/// Processes a single loopback HTTP webhook request (`POST /webhooks/<hook_id>`).
/// Returns `(http_status_code, json_body)`.
#[must_use]
pub fn handle_webhook_http(
    registry: &Registry,
    method: &str,
    path: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> (u16, String) {
    if headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("origin"))
    {
        return (
            403,
            r#"{"error":"forbidden: browser Origin header rejected"}"#.to_owned(),
        );
    }
    if !method.eq_ignore_ascii_case("POST") {
        return (405, r#"{"error":"method not allowed"}"#.to_owned());
    }
    let clean_path = path.split('?').next().unwrap_or(path);
    let Some(hook_id) = clean_path.strip_prefix("/webhooks/") else {
        return (404, r#"{"error":"not found"}"#.to_owned());
    };
    if !is_valid_hook_id(hook_id) {
        return (400, r#"{"error":"invalid hook_id"}"#.to_owned());
    }
    if body.len() > MAX_WEBHOOK_BODY_BYTES {
        return (413, r#"{"error":"payload too large"}"#.to_owned());
    }

    let find_header = |name: &str| -> Option<String> {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };

    let bearer_token = find_header("authorization").and_then(|val| {
        val.strip_prefix("Bearer ")
            .or_else(|| val.strip_prefix("bearer "))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    });
    let signature =
        find_header("x-hub-signature-256").or_else(|| find_header("x-krill-signature-256"));
    let delivery_key = find_header("x-krill-delivery").or_else(|| find_header("x-github-delivery"));
    let payload_json = std::str::from_utf8(body)
        .ok()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let occurred_at_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0);

    let req = FireEventRequest {
        event: AutomationIncomingEvent {
            key: delivery_key,
            source: "webhook".into(),
            event: "call".into(),
            occurred_at_ms,
            hook_id: Some(hook_id.to_owned()),
            payload_json,
            ..Default::default()
        },
        raw_body: Some(body.to_vec()),
        signature,
        bearer_token,
    };

    match registry.fire_event_request_with_failures(&req) {
        Ok((mut resp, failed_count)) => {
            if !resp.rejected_auth_ids.is_empty() && resp.matched_ids.is_empty() {
                return (401, r#"{"error":"unauthorized"}"#.to_owned());
            }
            // Never leak unrelated schedule IDs whose auth failed alongside an authenticated match.
            resp.rejected_auth_ids.clear();
            let status = if resp.matched_ids.is_empty() {
                404
            } else if failed_count > 0 && resp.triggered_ids.is_empty() {
                500
            } else {
                200
            };
            let json = serde_json::to_string(&resp)
                .unwrap_or_else(|_| r#"{"error":"serialization failed"}"#.to_owned());
            (status, json)
        }
        Err(_) => (500, r#"{"error":"internal scheduler error"}"#.to_owned()),
    }
}

struct ActiveConnGuard {
    counter: Arc<AtomicUsize>,
}

impl Drop for ActiveConnGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AcceptErrorAction {
    Immediate,
    PollBackoff(Duration),
    TransientBackoff(Duration),
}

const fn classify_accept_error(kind: io::ErrorKind) -> AcceptErrorAction {
    match kind {
        io::ErrorKind::Interrupted => AcceptErrorAction::Immediate,
        io::ErrorKind::WouldBlock => AcceptErrorAction::PollBackoff(Duration::from_millis(10)),
        _ => AcceptErrorAction::TransientBackoff(Duration::from_millis(50)),
    }
}

/// Loopback-only (`127.0.0.1`) HTTP webhook server dispatching `POST /webhooks/<hook_id>`
/// into [`Registry::fire_event_request`].
#[derive(Debug)]
pub struct LoopbackWebhookServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl LoopbackWebhookServer {
    /// Binds on `127.0.0.1:<port>` (pass `0` for an ephemeral port) and starts serving requests.
    pub fn start(registry: Arc<Registry>, port: u16) -> io::Result<Self> {
        Self::start_with_limits(
            registry,
            port,
            HTTP_REQUEST_DEADLINE,
            MAX_CONCURRENT_WEBHOOK_CONNS,
        )
    }

    pub(super) fn start_with_limits(
        registry: Arc<Registry>,
        port: u16,
        request_deadline: Duration,
        max_concurrent: usize,
    ) -> io::Result<Self> {
        let listener =
            TcpListener::bind(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)))?;
        let addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name("krilld-webhook".into())
            .spawn(move || {
                let active_conns = Arc::new(AtomicUsize::new(0));
                while !stop_flag.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, peer)) if peer.ip().is_loopback() => {
                            let acquired = active_conns
                                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                                    (cur < max_concurrent).then_some(cur.saturating_add(1))
                                })
                                .is_ok();
                            if !acquired {
                                drop(stream.set_nonblocking(false));
                                drop(stream.set_write_timeout(Some(Duration::from_secs(1))));
                                drop(write_http_response(
                                    &mut stream,
                                    503,
                                    r#"{"error":"too many concurrent webhook requests"}"#,
                                ));
                                graceful_http_close(&mut stream);
                                continue;
                            }
                            let guard = ActiveConnGuard {
                                counter: Arc::clone(&active_conns),
                            };
                            let reg = Arc::clone(&registry);
                            if let Err(err) = thread::Builder::new()
                                .name("krilld-webhook-conn".into())
                                .spawn(move || {
                                    let res =
                                        serve_webhook_connection(&reg, &stream, request_deadline);
                                    // Release the concurrency slot immediately before any optional
                                    // unread-request drain on early 4xx rejections.
                                    drop(guard);
                                    if matches!(res, Ok(false)) {
                                        let mut closing = stream;
                                        graceful_http_close(&mut closing);
                                    } else {
                                        drop(stream);
                                    }
                                    drop(res);
                                })
                            {
                                tracing::warn!(
                                    kind = ?err.kind(),
                                    "failed to spawn webhook connection worker"
                                );
                            }
                        }
                        Ok(_) => {}
                        Err(e) => match classify_accept_error(e.kind()) {
                            AcceptErrorAction::Immediate => {}
                            AcceptErrorAction::PollBackoff(delay) => {
                                if !stop_flag.load(Ordering::Acquire) {
                                    thread::sleep(delay);
                                }
                            }
                            AcceptErrorAction::TransientBackoff(delay) => {
                                tracing::warn!(
                                    kind = ?e.kind(),
                                    "transient webhook listener accept error; retrying"
                                );
                                if !stop_flag.load(Ordering::Acquire) {
                                    thread::sleep(delay);
                                }
                            }
                        },
                    }
                }
            })?;
        Ok(Self {
            addr,
            stop,
            handle: Some(handle),
        })
    }

    #[must_use]
    pub const fn addr(&self) -> SocketAddr {
        self.addr
    }
}

impl Drop for LoopbackWebhookServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        drop(TcpStream::connect_timeout(
            &self.addr,
            Duration::from_millis(50),
        ));
        if let Some(handle) = self.handle.take() {
            drop(handle.join());
        }
    }
}

fn read_http_line_bounded(
    reader: &mut BufReader<TcpStream>,
    max_bytes: usize,
    deadline: Instant,
) -> io::Result<Option<String>> {
    let mut buf = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "request deadline exceeded",
            ));
        }
        reader
            .get_ref()
            .set_read_timeout(Some(remaining.min(HTTP_IO_TIMEOUT)))?;
        let available = match reader.fill_buf() {
            Ok(slice) => slice,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        let mut consumed = 0_usize;
        let mut done = false;
        for &b in available {
            consumed = consumed.saturating_add(1);
            buf.push(b);
            if b == b'\n' || buf.len() >= max_bytes {
                done = true;
                break;
            }
        }
        reader.consume(consumed);
        if done {
            break;
        }
    }
    let line = String::from_utf8(buf)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 HTTP header"))?;
    Ok(Some(line))
}

fn serve_webhook_connection(
    registry: &Registry,
    stream: &TcpStream,
    request_deadline: Duration,
) -> io::Result<bool> {
    let deadline = Instant::now() + request_deadline;
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(request_deadline.min(HTTP_IO_TIMEOUT)))?;
    stream.set_write_timeout(Some(HTTP_IO_TIMEOUT))?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream.try_clone()?);

    let request_line = match read_http_line_bounded(&mut reader, MAX_HTTP_LINE_BYTES, deadline) {
        Ok(Some(line)) => line,
        Ok(None) => return Ok(true),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            ) =>
        {
            return write_http_response(&mut writer, 408, r#"{"error":"request timeout"}"#);
        }
        Err(e) if e.kind() == io::ErrorKind::InvalidData => {
            return write_http_response(&mut writer, 400, r#"{"error":"bad request"}"#);
        }
        Err(e) => return Err(e),
    };
    if !request_line.ends_with('\n') {
        if request_line.len() >= MAX_HTTP_LINE_BYTES {
            return write_http_response(&mut writer, 431, r#"{"error":"headers too large"}"#);
        }
        return write_http_response(&mut writer, 400, r#"{"error":"incomplete request line"}"#);
    }
    let line_len = request_line.len();
    let mut parts = request_line.split_whitespace();
    let (Some(method), Some(path)) = (parts.next(), parts.next()) else {
        return write_http_response(&mut writer, 400, r#"{"error":"bad request"}"#);
    };

    let mut headers = Vec::new();
    let mut header_bytes = line_len;
    let mut content_length: Option<usize> = None;
    let mut saw_header_end = false;
    loop {
        let line = match read_http_line_bounded(&mut reader, MAX_HTTP_LINE_BYTES, deadline) {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) =>
            {
                return write_http_response(&mut writer, 408, r#"{"error":"request timeout"}"#);
            }
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                return write_http_response(&mut writer, 400, r#"{"error":"bad request"}"#);
            }
            Err(e) => return Err(e),
        };
        if !line.ends_with('\n') {
            if line.len() >= MAX_HTTP_LINE_BYTES {
                return write_http_response(&mut writer, 431, r#"{"error":"headers too large"}"#);
            }
            return write_http_response(
                &mut writer,
                400,
                r#"{"error":"incomplete request headers"}"#,
            );
        }
        if line == "\r\n" || line == "\n" {
            saw_header_end = true;
            break;
        }
        header_bytes = header_bytes.saturating_add(line.len());
        if header_bytes > MAX_HTTP_HEADER_BYTES || headers.len() >= MAX_HTTP_HEADERS {
            return write_http_response(&mut writer, 431, r#"{"error":"headers too large"}"#);
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_owned();
            let val = v.trim().to_owned();
            if key.eq_ignore_ascii_case("transfer-encoding") {
                return write_http_response(
                    &mut writer,
                    501,
                    r#"{"error":"transfer-encoding not supported"}"#,
                );
            }
            if key.eq_ignore_ascii_case("content-length") {
                if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
                    return write_http_response(
                        &mut writer,
                        400,
                        r#"{"error":"invalid content-length"}"#,
                    );
                }
                match val.parse::<usize>() {
                    Ok(len) if len <= MAX_WEBHOOK_BODY_BYTES => {
                        if let Some(prev) = content_length
                            && prev != len
                        {
                            return write_http_response(
                                &mut writer,
                                400,
                                r#"{"error":"conflicting content-length headers"}"#,
                            );
                        }
                        content_length = Some(len);
                    }
                    Ok(_) => {
                        return write_http_response(
                            &mut writer,
                            413,
                            r#"{"error":"payload too large"}"#,
                        );
                    }
                    Err(_) => {
                        return write_http_response(
                            &mut writer,
                            400,
                            r#"{"error":"invalid content-length"}"#,
                        );
                    }
                }
            }
            headers.push((key, val));
        }
    }
    if !saw_header_end {
        return write_http_response(
            &mut writer,
            400,
            r#"{"error":"incomplete request headers"}"#,
        );
    }
    let content_length = content_length.unwrap_or(0);

    let mut body = vec![0_u8; content_length];
    let mut read_total = 0_usize;
    while read_total < content_length {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return write_http_response(&mut writer, 408, r#"{"error":"request timeout"}"#);
        }
        reader
            .get_ref()
            .set_read_timeout(Some(remaining.min(HTTP_IO_TIMEOUT)))?;
        let Some(dst) = body.get_mut(read_total..) else {
            break;
        };
        match reader.read(dst) {
            Ok(0) => {
                return write_http_response(
                    &mut writer,
                    400,
                    r#"{"error":"incomplete request body"}"#,
                );
            }
            Ok(n) => {
                read_total = read_total.saturating_add(n);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) =>
            {
                return write_http_response(&mut writer, 408, r#"{"error":"request timeout"}"#);
            }
            Err(e) => return Err(e),
        }
    }

    let (status, json) = handle_webhook_http(registry, method, path, &headers, &body);
    write_http_response(&mut writer, status, &json)?;
    Ok(true)
}

const HTTP_CLOSE_DRAIN_BUDGET: Duration = Duration::from_millis(40);
const HTTP_CLOSE_DRAIN_CHUNKS: usize = 4;

fn graceful_http_close(stream: &mut TcpStream) {
    drop(stream.shutdown(std::net::Shutdown::Write));
    drop(stream.set_nonblocking(false));
    let deadline = Instant::now() + HTTP_CLOSE_DRAIN_BUDGET;
    let mut drain = [0_u8; 4096];
    for _ in 0..HTTP_CLOSE_DRAIN_CHUNKS {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        if stream.set_read_timeout(Some(remaining)).is_err() {
            break;
        }
        match stream.read(&mut drain) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
}

fn write_http_response(writer: &mut TcpStream, status: u16, json: &str) -> io::Result<bool> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        _ => "Internal Server Error",
    };
    write!(
        writer,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
        json.len()
    )?;
    writer.flush()?;
    drop(writer.shutdown(std::net::Shutdown::Write));
    Ok(false)
}

#[cfg(test)]
mod regression_tests {
    use super::*;
    use krill_proto::schedule::{
        EVENT_ONLY_SCHEDULE, Schedule, ScheduleOnce, WebhookFilter, WebhookFilterOp, WebhookWhere,
        hash_webhook_secret,
    };
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU64;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "krill-triggers-reg-{label}-{}-{n}",
                std::process::id()
            ));
            std::fs::remove_dir_all(&path).ok();
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    #[test]
    fn recreated_once_schedule_with_same_id_is_not_deleted_by_stale_history() {
        let dir = TempDir::new("once-recreate");
        let first_created_ms = 60_000 * 300;
        let first_due_ms = 60_000 * 305;
        let make_once = |created_ms: u64, by_ms: u64| Schedule {
            id: "once-same-id".into(),
            cron: EVENT_ONLY_SCHEDULE.into(),
            cwd: std::env::temp_dir().to_string_lossy().into_owned(),
            command: vec!["/bin/echo".into()],
            prompt: "run once".into(),
            created_at_ms: Some(created_ms),
            once: Some(ScheduleOnce { by_ms: Some(by_ms) }),
            ..Default::default()
        };

        // 1. First incarnation runs at minute 305 (no holder -> failed -> final) and auto-removes.
        Schedules {
            schedule: vec![make_once(first_created_ms, first_due_ms)],
        }
        .save(&dir.0)
        .unwrap();
        let registry = Registry::new(None, Some(&dir.0));
        registry
            .poll_schedules(UNIX_EPOCH + Duration::from_mins(305))
            .unwrap();
        assert!(Schedules::load(&dir.0).unwrap().schedule.is_empty());

        // 2. Recreate a new --once schedule with the exact same ID at minute 310 (due minute 320).
        let second_created_ms = 60_000 * 310;
        let second_due_ms = 60_000 * 320;
        Schedules {
            schedule: vec![make_once(second_created_ms, second_due_ms)],
        }
        .save(&dir.0)
        .unwrap();

        // Polling at minute 311 must NOT delete the recreated schedule based on minute 305's run.
        registry
            .poll_schedules(UNIX_EPOCH + Duration::from_mins(311))
            .unwrap();
        let remaining = Schedules::load(&dir.0).unwrap().schedule;
        assert_eq!(
            remaining.len(),
            1,
            "recreated once schedule must survive stale finished history"
        );
        assert_eq!(remaining[0].created_at_ms, Some(second_created_ms));

        // Polling at minute 320 runs the new incarnation and then auto-removes it.
        registry
            .poll_schedules(UNIX_EPOCH + Duration::from_mins(320))
            .unwrap();
        assert!(Schedules::load(&dir.0).unwrap().schedule.is_empty());
        let runs = krill_proto::schedule::load_coalesced_runs(&dir.0).unwrap();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].minute, 320);
        assert_eq!(runs[1].minute, 305);

        // 3. Same-minute recreation + sub-minute poll: recreating in minute 320 (+10s) due at
        //    minute 320 (+20s) is neither auto-deleted at +15s nor blocked by minute 320's claim.
        let third_created_ms = 60_000 * 320 + 10_000;
        let third_due_ms = 60_000 * 320 + 20_000;
        Schedules {
            schedule: vec![make_once(third_created_ms, third_due_ms)],
        }
        .save(&dir.0)
        .unwrap();
        registry
            .poll_schedules(UNIX_EPOCH + Duration::from_secs(60 * 320 + 15))
            .unwrap();
        assert_eq!(Schedules::load(&dir.0).unwrap().schedule.len(), 1);
        registry
            .poll_schedules(UNIX_EPOCH + Duration::from_secs(60 * 320 + 25))
            .unwrap();
        assert!(Schedules::load(&dir.0).unwrap().schedule.is_empty());
        assert_eq!(
            krill_proto::schedule::load_coalesced_runs(&dir.0)
                .unwrap()
                .len(),
            3
        );
    }

    #[test]
    fn webhook_http_framing_rejects_truncated_headers_transfer_encoding_and_conflicting_cl() {
        let dir = TempDir::new("webhook-framing");
        let secret = "whsec_framing_secret";
        let secret_hash = hash_webhook_secret(secret);
        let mut secrets = WebhookSecrets::default();
        secrets.insert("frame_hook".into(), secret.into());
        secrets.save(&dir.0).unwrap();

        Schedules {
            schedule: vec![Schedule {
                id: "frame-job".into(),
                cron: EVENT_ONLY_SCHEDULE.into(),
                cwd: std::env::temp_dir().to_string_lossy().into_owned(),
                command: vec!["/bin/echo".into()],
                prompt: "framing".into(),
                triggers: vec![AutomationEventTrigger::Webhook {
                    hook_id: "frame_hook".into(),
                    secret_hash: Some(secret_hash),
                    filter: None,
                }],
                ..Default::default()
            }],
        }
        .save(&dir.0)
        .unwrap();

        let registry = Arc::new(Registry::new(None, Some(&dir.0)));
        let server = LoopbackWebhookServer::start(Arc::clone(&registry), 0).unwrap();
        let addr = server.addr();

        let send_and_shutdown_write = |raw: &str| -> String {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream.write_all(raw.as_bytes()).unwrap();
            stream.shutdown(std::net::Shutdown::Write).ok();
            let mut resp = String::new();
            stream.read_to_string(&mut resp).unwrap();
            resp
        };

        // 1. Truncated request line (no '\n') -> 400 Bad Request.
        let truncated_req = send_and_shutdown_write("POST /webhooks/frame_hook HTTP/1.1");
        assert!(
            truncated_req.starts_with("HTTP/1.1 400"),
            "truncated request line must be rejected with 400: {truncated_req}"
        );

        // 2. Truncated headers (EOF before blank line) -> 400 Bad Request, never dispatched.
        let truncated = send_and_shutdown_write(&format!(
            "POST /webhooks/frame_hook HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {secret}\r\n"
        ));
        assert!(
            truncated.starts_with("HTTP/1.1 400"),
            "truncated headers must be rejected with 400: {truncated}"
        );
        assert!(
            krill_proto::schedule::load_runs(&dir.0).unwrap().is_empty(),
            "truncated request must not dispatch any run"
        );

        // 3. Transfer-Encoding: chunked -> 501 Not Implemented.
        let chunked = send_and_shutdown_write(&format!(
            "POST /webhooks/frame_hook HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {secret}\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n"
        ));
        assert!(
            chunked.starts_with("HTTP/1.1 501"),
            "chunked Transfer-Encoding must return 501: {chunked}"
        );

        // 4. Signed / non-ASCII-digit Content-Length -> 400 Bad Request.
        let signed_cl = send_and_shutdown_write(&format!(
            "POST /webhooks/frame_hook HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {secret}\r\nContent-Length: +2\r\n\r\n{{}}"
        ));
        assert!(
            signed_cl.starts_with("HTTP/1.1 400"),
            "non-digit Content-Length must return 400: {signed_cl}"
        );

        // 5. Conflicting Content-Length headers -> 400 Bad Request.
        let conflicting_cl = send_and_shutdown_write(&format!(
            "POST /webhooks/frame_hook HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {secret}\r\nContent-Length: 2\r\nContent-Length: 4\r\n\r\n{{}}"
        ));
        assert!(
            conflicting_cl.starts_with("HTTP/1.1 400"),
            "conflicting Content-Length headers must return 400: {conflicting_cl}"
        );
    }

    #[test]
    fn webhook_pre_auth_401_hides_schedule_ids_and_prevents_filter_oracle() {
        let dir = TempDir::new("webhook-preauth");
        let secret = "whsec_preauth_secret";
        let secret_hash = hash_webhook_secret(secret);
        let sibling_secret_hash = hash_webhook_secret("whsec_different_sibling_secret");
        let mut secrets = WebhookSecrets::default();
        secrets.insert("filtered_hook".into(), secret.into());
        secrets.save(&dir.0).unwrap();

        Schedules {
            schedule: vec![
                Schedule {
                    id: "secret-internal-schedule-id".into(),
                    cron: EVENT_ONLY_SCHEDULE.into(),
                    cwd: std::env::temp_dir().to_string_lossy().into_owned(),
                    command: vec!["/bin/echo".into()],
                    prompt: "filtered".into(),
                    triggers: vec![AutomationEventTrigger::Webhook {
                        hook_id: "filtered_hook".into(),
                        secret_hash: Some(secret_hash),
                        filter: Some(WebhookFilter {
                            contains: None,
                            clauses: vec![WebhookWhere {
                                path: "action".into(),
                                op: WebhookFilterOp::Eq,
                                value: Some("deploy".into()),
                                values: Vec::new(),
                            }],
                        }),
                    }],
                    ..Default::default()
                },
                Schedule {
                    id: "unrelated-sibling-schedule-id".into(),
                    cron: EVENT_ONLY_SCHEDULE.into(),
                    cwd: std::env::temp_dir().to_string_lossy().into_owned(),
                    command: vec!["/bin/echo".into()],
                    prompt: "sibling".into(),
                    triggers: vec![AutomationEventTrigger::Webhook {
                        hook_id: "filtered_hook".into(),
                        secret_hash: Some(sibling_secret_hash),
                        filter: None,
                    }],
                    ..Default::default()
                },
            ],
        }
        .save(&dir.0)
        .unwrap();

        let registry = Registry::new(None, Some(&dir.0));
        let headers: Vec<(String, String)> = Vec::new();

        // Both matching and non-matching unauthenticated payloads must yield identical 401
        // without leaking the internal schedule ID or whether the filter matched.
        let (status_match, body_match) = handle_webhook_http(
            &registry,
            "POST",
            "/webhooks/filtered_hook",
            &headers,
            br#"{"action":"deploy"}"#,
        );
        let (status_miss, body_miss) = handle_webhook_http(
            &registry,
            "POST",
            "/webhooks/filtered_hook",
            &headers,
            br#"{"action":"other"}"#,
        );
        let (status_bad_json, body_bad_json) = handle_webhook_http(
            &registry,
            "POST",
            "/webhooks/filtered_hook",
            &headers,
            b"not-even-json{{{",
        );

        assert_eq!(status_match, 401);
        assert_eq!(status_miss, 401);
        assert_eq!(status_bad_json, 401);
        assert_eq!(body_match, r#"{"error":"unauthorized"}"#);
        assert_eq!(body_miss, body_match);
        assert_eq!(body_bad_json, body_match);
        assert!(!body_match.contains("secret-internal-schedule-id"));
        assert!(!body_match.contains("unrelated-sibling-schedule-id"));

        // Authenticated matching payload without a holder fails session spawn -> 500, while still
        // clearing rejected_auth_ids so unrelated schedule IDs that failed auth are never exposed;
        // deduplicated delivery of an already-recorded key succeeds with 200.
        let authed_headers = vec![
            ("Authorization".into(), format!("Bearer {secret}")),
            ("X-Krill-Delivery".into(), "preauth-deliv-1".into()),
        ];
        let (status_fail, body_fail) = handle_webhook_http(
            &registry,
            "POST",
            "/webhooks/filtered_hook",
            &authed_headers,
            br#"{"action":"deploy"}"#,
        );
        assert_eq!(status_fail, 500);
        assert!(
            body_fail.contains("secret-internal-schedule-id"),
            "{body_fail}"
        );
        assert!(
            !body_fail.contains("unrelated-sibling-schedule-id"),
            "non-401 HTTP response must clear rejected_auth_ids: {body_fail}"
        );

        let (status_ok, body_ok) = handle_webhook_http(
            &registry,
            "POST",
            "/webhooks/filtered_hook",
            &authed_headers,
            br#"{"action":"deploy"}"#,
        );
        assert_eq!(status_ok, 200);
        assert!(body_ok.contains("secret-internal-schedule-id"), "{body_ok}");
        assert!(
            !body_ok.contains("unrelated-sibling-schedule-id"),
            "non-401 HTTP response must clear rejected_auth_ids: {body_ok}"
        );
    }

    #[test]
    fn webhook_accept_loop_recovers_from_interrupted_and_transient_errors() {
        assert_eq!(
            classify_accept_error(io::ErrorKind::Interrupted),
            AcceptErrorAction::Immediate
        );
        assert_eq!(
            classify_accept_error(io::ErrorKind::WouldBlock),
            AcceptErrorAction::PollBackoff(Duration::from_millis(10))
        );
        for transient in [
            io::ErrorKind::ConnectionAborted,
            io::ErrorKind::ConnectionReset,
            io::ErrorKind::Other,
        ] {
            assert_eq!(
                classify_accept_error(transient),
                AcceptErrorAction::TransientBackoff(Duration::from_millis(50))
            );
        }

        let dir = TempDir::new("webhook-accept-recover");
        let secret = "whsec_accept_recover";
        let secret_hash = hash_webhook_secret(secret);
        let mut secrets = WebhookSecrets::default();
        secrets.insert("recover_hook".into(), secret.into());
        secrets.save(&dir.0).unwrap();

        Schedules {
            schedule: vec![Schedule {
                id: "recover-job".into(),
                cron: EVENT_ONLY_SCHEDULE.into(),
                cwd: std::env::temp_dir().to_string_lossy().into_owned(),
                command: vec!["/bin/echo".into()],
                prompt: "recover".into(),
                triggers: vec![AutomationEventTrigger::Webhook {
                    hook_id: "recover_hook".into(),
                    secret_hash: Some(secret_hash),
                    filter: None,
                }],
                ..Default::default()
            }],
        }
        .save(&dir.0)
        .unwrap();

        let registry = Arc::new(Registry::new(None, Some(&dir.0)));
        Journal::open(&dir.0)
            .unwrap()
            .append(&Run {
                id: "recover-job".into(),
                minute: 1,
                phase: "finished".into(),
                trigger: Some("event".into()),
                event_key: Some("recover-seen".into()),
                ..Default::default()
            })
            .unwrap();
        let server = LoopbackWebhookServer::start(Arc::clone(&registry), 0).unwrap();
        let addr = server.addr();

        // Connect and immediately drop without sending bytes; server accept loop must keep serving.
        drop(TcpStream::connect(addr).unwrap());

        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let req = format!(
            "POST /webhooks/recover_hook HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {secret}\r\nX-Krill-Delivery: recover-seen\r\nContent-Length: 2\r\n\r\n{{}}"
        );
        stream.write_all(req.as_bytes()).unwrap();
        stream.shutdown(std::net::Shutdown::Write).ok();
        let mut resp = String::new();
        stream.read_to_string(&mut resp).unwrap();
        assert!(
            resp.starts_with("HTTP/1.1 200"),
            "webhook server must remain alive after abrupt disconnect: {resp}"
        );
    }

    #[test]
    fn deduplicated_authenticated_webhook_returns_200_despite_sibling_auth_rejection() {
        let dir = TempDir::new("webhook-dedup-sibling-auth");
        let secret_a = "whsec_dedup_a";
        let secret_b = "whsec_dedup_b";
        let hash_a = hash_webhook_secret(secret_a);
        let hash_b = hash_webhook_secret(secret_b);

        Schedules {
            schedule: vec![
                Schedule {
                    id: "schedule-a".into(),
                    cron: EVENT_ONLY_SCHEDULE.into(),
                    cwd: std::env::temp_dir().to_string_lossy().into_owned(),
                    command: vec!["/bin/echo".into()],
                    prompt: "a".into(),
                    triggers: vec![AutomationEventTrigger::Webhook {
                        hook_id: "shared_hook".into(),
                        secret_hash: Some(hash_a),
                        filter: None,
                    }],
                    ..Default::default()
                },
                Schedule {
                    id: "schedule-b".into(),
                    cron: EVENT_ONLY_SCHEDULE.into(),
                    cwd: std::env::temp_dir().to_string_lossy().into_owned(),
                    command: vec!["/bin/echo".into()],
                    prompt: "b".into(),
                    triggers: vec![AutomationEventTrigger::Webhook {
                        hook_id: "shared_hook".into(),
                        secret_hash: Some(hash_b),
                        filter: None,
                    }],
                    ..Default::default()
                },
            ],
        }
        .save(&dir.0)
        .unwrap();

        let registry = Arc::new(Registry::new(None, Some(&dir.0)));
        let headers = vec![
            ("authorization".to_owned(), format!("Bearer {secret_a}")),
            ("x-krill-delivery".to_owned(), "evt-dedup-1".to_owned()),
        ];

        // First delivery without a holder records a Failed run (0 Spawned -> HTTP 500), clearing sibling auth failure.
        let (status1, body1) =
            handle_webhook_http(&registry, "POST", "/webhooks/shared_hook", &headers, b"{}");
        assert_eq!(
            status1, 500,
            "failed spawn with 0 triggered runs must return 500: {body1}"
        );
        assert!(!body1.contains("schedule-b"), "{body1}");

        // Second delivery with same delivery key is authenticated and matched, but deduplicated/skipped;
        // sibling schedule-b's auth rejection must not turn this into a 401.
        let (status2, body2) =
            handle_webhook_http(&registry, "POST", "/webhooks/shared_hook", &headers, b"{}");
        assert_eq!(
            status2, 200,
            "deduplicated authenticated webhook must return 200, not 401: {body2}"
        );
        assert!(body2.contains("schedule-a"), "{body2}");
        assert!(!body2.contains("schedule-b"), "{body2}");
    }
}
