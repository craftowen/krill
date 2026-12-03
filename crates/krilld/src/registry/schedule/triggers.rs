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
    decode_secret_hash, is_valid_hook_id, load_runs, matches_event, once_claimed,
    once_run_finished, run_has_event,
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

/// Auto-removes finished one-shot (`once`) automations from `schedules.toml`.
pub(super) fn cleanup_finished_once_schedules(dir: &Path, ids: &[String]) -> io::Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let _guard = Schedules::exclusive_edit(dir)?;
    let mut schedules = Schedules::load(dir)?;
    let before = schedules.schedule.len();
    schedules
        .schedule
        .retain(|s| !(s.once.is_some() && ids.iter().any(|id| id == &s.id)));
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
        let Some(dir) = self.dir.as_deref() else {
            return Ok(FireEventResponse::default());
        };
        if *lock(&self.upgrading) {
            return Ok(FireEventResponse::default());
        }
        if self
            .holder
            .as_ref()
            .is_some_and(|holder| !holder.is_connected())
        {
            return Ok(FireEventResponse::default());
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
        let mut completed_once_ids: Vec<String> = Vec::new();
        let raw_body_slice: &[u8] = req
            .raw_body
            .as_deref()
            .unwrap_or_else(|| req.event.payload_json.as_deref().map_or(&[], str::as_bytes));

        for entry in schedules.schedule {
            if !entry.enabled || entry.triggers.is_empty() {
                continue;
            }
            let Some(matched_trigger) = entry
                .triggers
                .iter()
                .find(|trigger| matches_event(trigger, &req.event))
            else {
                continue;
            };
            response.matched_ids.push(entry.id.clone());

            if let AutomationEventTrigger::Webhook {
                hook_id,
                secret_hash,
                ..
            } = matched_trigger
            {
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
                    response.rejected_auth_ids.push(entry.id.clone());
                    continue;
                }
            }

            let entry_history: Vec<Run> = history
                .iter()
                .filter(|r| r.id == entry.id)
                .cloned()
                .collect();
            if let Some(key) = req.event.key.as_deref().filter(|k| !k.trim().is_empty())
                && entry_history.iter().any(|r| run_has_event(r, key))
            {
                response.skipped_ids.push(entry.id.clone());
                continue;
            }
            if entry.once.is_some() && once_claimed(&entry_history) {
                response.skipped_ids.push(entry.id.clone());
                continue;
            }

            let entry_id = entry.id.clone();
            let is_once = entry.once.is_some();
            let folded_prompt = format_event_prompt(&entry.prompt, &req.event);
            let event_summary = format_event_summary(&req.event);
            let outcome = self.execute_schedule_entry(
                entry,
                RunExecutionContext {
                    dir,
                    target_minute: minute,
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
                RunOutcomeRecord::Spawned | RunOutcomeRecord::Failed => {
                    response.triggered_ids.push(entry_id.clone());
                    if is_once {
                        let updated_runs: Vec<Run> = history
                            .iter()
                            .filter(|r| r.id == entry_id)
                            .cloned()
                            .collect();
                        if once_run_finished(&updated_runs) {
                            completed_once_ids.push(entry_id);
                        }
                    }
                }
                RunOutcomeRecord::UpgradeStop => break,
            }
        }

        if !completed_once_ids.is_empty() {
            cleanup_finished_once_schedules(dir, &completed_once_ids)?;
        }
        Ok(response)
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

    match registry.fire_event_request(&req) {
        Ok(resp) => {
            let status = if !resp.rejected_auth_ids.is_empty() && resp.triggered_ids.is_empty() {
                401
            } else if resp.matched_ids.is_empty() {
                404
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
                                drop(stream.set_nonblocking(true));
                                let mut drain = [0u8; 4096];
                                drop(stream.read(&mut drain));
                                drop(stream.set_nonblocking(false));
                                drop(stream.set_write_timeout(Some(Duration::from_secs(1))));
                                drop(write_http_response(
                                    &mut stream,
                                    503,
                                    r#"{"error":"too many concurrent webhook requests"}"#,
                                ));
                                drop(stream.shutdown(std::net::Shutdown::Write));
                                continue;
                            }
                            let guard = ActiveConnGuard {
                                counter: Arc::clone(&active_conns),
                            };
                            let reg = Arc::clone(&registry);
                            if let Err(err) = thread::Builder::new()
                                .name("krilld-webhook-conn".into())
                                .spawn(move || {
                                    let _guard = guard;
                                    drop(serve_webhook_connection(&reg, stream, request_deadline));
                                })
                            {
                                tracing::warn!(
                                    kind = ?err.kind(),
                                    "failed to spawn webhook connection worker"
                                );
                            }
                        }
                        Ok(_) => {}
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(10));
                        }
                        Err(_) => break,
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
    stream: TcpStream,
    request_deadline: Duration,
) -> io::Result<()> {
    let deadline = Instant::now() + request_deadline;
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(request_deadline.min(HTTP_IO_TIMEOUT)))?;
    stream.set_write_timeout(Some(HTTP_IO_TIMEOUT))?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);

    let request_line = match read_http_line_bounded(&mut reader, MAX_HTTP_LINE_BYTES, deadline) {
        Ok(Some(line)) => line,
        Ok(None) => return Ok(()),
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
    if !request_line.ends_with('\n') && request_line.len() >= MAX_HTTP_LINE_BYTES {
        return write_http_response(&mut writer, 431, r#"{"error":"headers too large"}"#);
    }
    let line_len = request_line.len();
    let mut parts = request_line.split_whitespace();
    let (Some(method), Some(path)) = (parts.next(), parts.next()) else {
        return write_http_response(&mut writer, 400, r#"{"error":"bad request"}"#);
    };

    let mut headers = Vec::new();
    let mut header_bytes = line_len;
    let mut content_length: usize = 0;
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
        if !line.ends_with('\n') && line.len() >= MAX_HTTP_LINE_BYTES {
            return write_http_response(&mut writer, 431, r#"{"error":"headers too large"}"#);
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        header_bytes = header_bytes.saturating_add(line.len());
        if header_bytes > MAX_HTTP_HEADER_BYTES || headers.len() >= MAX_HTTP_HEADERS {
            return write_http_response(&mut writer, 431, r#"{"error":"headers too large"}"#);
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_owned();
            let val = v.trim().to_owned();
            if key.eq_ignore_ascii_case("content-length") {
                match val.parse::<usize>() {
                    Ok(len) if len <= MAX_WEBHOOK_BODY_BYTES => content_length = len,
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
    write_http_response(&mut writer, status, &json)
}

fn write_http_response(writer: &mut TcpStream, status: u16, json: &str) -> io::Result<()> {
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
        503 => "Service Unavailable",
        _ => "Internal Server Error",
    };
    write!(
        writer,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
        json.len()
    )?;
    writer.flush()
}
