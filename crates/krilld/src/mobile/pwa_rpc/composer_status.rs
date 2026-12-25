//! Display metadata from the selected transcript and its launch account's model catalog.
use super::composer::Context;
use super::{Value, fs, io, json};
use krill_proto::agent_history::ChatPollSnapshot;
use std::collections::HashMap;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

const MAX_BYTES: u64 = 2 * 1024 * 1024;
const PREFIX_FINGERPRINT_BYTES: usize = 64;
const CACHE_TTL: Duration = Duration::from_secs(300);
const CACHE_CAP: usize = 64;

type FileStamp = Option<(Option<SystemTime>, u64)>;
type StatusKey = (String, String, String);
type StatusCache = Mutex<HashMap<StatusKey, CachedStatus>>;

#[derive(Clone)]
struct CachedStatus {
    stamp: FileStamp,
    read_end: u64,
    prefix_hash: [u8; 32],
    at: Instant,
    value: Value,
}

fn status_cache() -> &'static StatusCache {
    static CACHE: OnceLock<StatusCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn invalidate_all() {
    crate::session::lock(status_cache()).clear();
}

fn file_stamp(file: &fs::File) -> FileStamp {
    let meta = file.metadata().ok()?;
    Some((meta.modified().ok(), meta.len()))
}

fn command_value(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-:/@[]".contains(&b))
}

fn set(state: &mut Value, key: &str, value: Value) {
    if let Some(fields) = state.as_object_mut() {
        fields.insert(key.to_owned(), value);
    }
}

fn observe(record: &Value, state: &mut Value) {
    let payload = record.get("payload").unwrap_or(record);
    let message = record.get("message").unwrap_or(record);
    if record.get("type").and_then(Value::as_str) == Some("turn_context") {
        if payload
            .get("model")
            .is_some_and(|model| state.get("model").is_some_and(|old| old != model))
        {
            set(state, "context", Value::Null);
        }
        for (source, target) in [
            ("model", "model"),
            ("effort", "effort"),
            ("reasoning_effort", "effort"),
        ] {
            if let Some(value) = payload
                .get(source)
                .and_then(Value::as_str)
                .filter(|v| command_value(v))
            {
                set(state, target, value.into());
            }
        }
    }
    if record.get("type").and_then(Value::as_str) == Some("model_change")
        && let Some(model) = record
            .get("modelId")
            .and_then(Value::as_str)
            .filter(|v| command_value(v))
    {
        set(state, "model", model.into());
    }
    if record.get("type").and_then(Value::as_str) == Some("thinking_level_change")
        && let Some(effort) = record
            .get("thinkingLevel")
            .and_then(Value::as_str)
            .filter(|v| command_value(v))
    {
        set(state, "effort", effort.into());
    }
    if let Some(model) = message
        .get("model")
        .and_then(Value::as_str)
        .filter(|v| command_value(v) && !v.starts_with('<'))
    {
        set(state, "model", model.into());
    }
    if let Some(effort) = message
        .get("thinkingLevel")
        .and_then(Value::as_str)
        .filter(|v| command_value(v))
    {
        set(state, "effort", effort.into());
    }
    if let Some(info) = payload.get("info") {
        let used = info
            .pointer("/last_token_usage/total_tokens")
            .and_then(Value::as_u64);
        let limit = info.get("model_context_window").and_then(Value::as_u64);
        if let (Some(used), Some(limit)) = (used, limit.filter(|n| *n > 0))
            && let (Ok(numerator), Ok(denominator)) = (u32::try_from(used), u32::try_from(limit))
        {
            set(
                state,
                "context",
                json!({"used":used,"limit":limit,"percent":(f64::from(numerator) / f64::from(denominator) * 100.0).clamp(0.0,100.0)}),
            );
        }
    }
}

fn line_might_affect_status(line: &str) -> bool {
    line.contains("\"model\"")
        || line.contains("\"info\"")
        || line.contains("turn_context")
        || line.contains("model_change")
        || line.contains("thinking_level_change")
        || line.contains("\"thinkingLevel\"")
}

fn prefix_hash(file: &mut fs::File) -> io::Result<[u8; 32]> {
    file.seek(SeekFrom::Start(0))?;
    let mut buf = [0u8; PREFIX_FINGERPRINT_BYTES];
    let n = file.read(&mut buf)?;
    let digest = ring::digest::digest(&ring::digest::SHA256, buf.get(..n).unwrap_or(&buf));
    let mut out = [0u8; 32];
    out.copy_from_slice(digest.as_ref());
    Ok(out)
}

fn observe_chunk(bytes: &[u8], skip_first: bool, state: &mut Value) {
    for line in String::from_utf8_lossy(bytes)
        .lines()
        .skip(usize::from(skip_first))
    {
        if line_might_affect_status(line)
            && let Ok(record) = serde_json::from_str::<Value>(line)
        {
            observe(&record, state);
        }
    }
}

fn complete_line_end(start: u64, bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .rposition(|b| *b == b'\n')
        .map_or(start, |idx| start.saturating_add((idx + 1) as u64))
}

fn same_provider(snapshot_agent: &str, context_agent: &str) -> bool {
    let snap = krill_proto::agent::canonical_id(snapshot_agent);
    let ctx = krill_proto::agent::canonical_id(context_agent);
    snap == ctx
        || (matches!(snap, "opencode" | "opencode2") && matches!(ctx, "opencode" | "opencode2"))
}

pub(super) fn read(snapshot: &ChatPollSnapshot, context: &Context) -> io::Result<Value> {
    let agent = context.agent.as_str();
    let cache_key = (
        snapshot.session_id.clone(),
        agent.to_owned(),
        snapshot.transcript_path.clone(),
    );
    let mut state =
        json!({"agent":agent,"model":null,"effort":null,"context":null,"models":[],"efforts":[]});
    // Bot chat journal sessions point `transcript_path` at the binary SQLite `bot-chats.db`;
    // never scan it as text JSONL (journal metadata populates composer status in `composer.rs`).
    if crate::bots::journal::is_bot_chat_journal_session_id(&snapshot.session_id) {
        return Ok(state);
    }
    if snapshot.bound
        && same_provider(&snapshot.agent, agent)
        && std::path::Path::new(&snapshot.transcript_path)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("db"))
        && !snapshot.session_id.is_empty()
    {
        let db_path = std::path::Path::new(&snapshot.transcript_path);
        if let Some(meta) =
            crate::agent_history::opencode_sqlite::read_session_meta(db_path, &snapshot.session_id)
        {
            if let Some(model) = meta.model.as_deref().filter(|v| command_value(v)) {
                set(&mut state, "model", model.into());
            }
            if let Some(effort) = meta.effort.as_deref().filter(|v| command_value(v)) {
                set(&mut state, "effort", effort.into());
            }
        }
        return Ok(state);
    }
    if snapshot.bound && same_provider(&snapshot.agent, agent) {
        let meta_stamp = fs::metadata(&snapshot.transcript_path)
            .ok()
            .map(|meta| (meta.modified().ok(), meta.len()));
        if meta_stamp.is_some() {
            let cached_entry = {
                let guard = crate::session::lock(status_cache());
                guard.get(&cache_key).cloned()
            };
            if let Some(ref entry) = cached_entry
                && entry.at.elapsed() < CACHE_TTL
                && entry.stamp == meta_stamp
            {
                return Ok(entry.value.clone());
            }
            if let Ok(mut file) = fs::File::open(&snapshot.transcript_path) {
                let stamp = file_stamp(&file);
                if let Some(ref entry) = cached_entry
                    && entry.at.elapsed() < CACHE_TTL
                    && entry.stamp == stamp
                {
                    return Ok(entry.value.clone());
                }
                let len = file.metadata()?.len();
                let file_prefix = prefix_hash(&mut file)?;
                let read_end = if let Some(entry) = cached_entry
                    && entry.at.elapsed() < CACHE_TTL
                    && entry.read_end > 0
                    && len >= entry.read_end
                    && len.saturating_sub(entry.read_end) <= MAX_BYTES
                    && entry.prefix_hash == file_prefix
                {
                    state = entry.value;
                    file.seek(SeekFrom::Start(entry.read_end))?;
                    let mut delta = Vec::new();
                    file.take(MAX_BYTES).read_to_end(&mut delta)?;
                    observe_chunk(&delta, false, &mut state);
                    complete_line_end(entry.read_end, &delta)
                } else {
                    let start = len.saturating_sub(MAX_BYTES);
                    file.seek(SeekFrom::Start(start))?;
                    let mut bytes = Vec::new();
                    file.take(MAX_BYTES).read_to_end(&mut bytes)?;
                    observe_chunk(&bytes, start > 0, &mut state);
                    complete_line_end(start, &bytes)
                };
                let mut guard = crate::session::lock(status_cache());
                if guard.len() >= CACHE_CAP {
                    guard.retain(|_, v| v.at.elapsed() < CACHE_TTL);
                    if guard.len() >= CACHE_CAP
                        && let Some(oldest_key) = guard
                            .iter()
                            .min_by_key(|(_, v)| v.at)
                            .map(|(k, _)| k.clone())
                    {
                        guard.remove(&oldest_key);
                    }
                }
                guard.insert(
                    cache_key,
                    CachedStatus {
                        stamp,
                        read_end,
                        prefix_hash: file_prefix,
                        at: Instant::now(),
                        value: state.clone(),
                    },
                );
            }
        }
    }
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn observed_codex_context_uses_current_turn_instead_of_lifetime_totals() {
        let mut state = json!({"model":null,"effort":null,"context":null});
        observe(
            &json!({"type":"turn_context","payload":{"model":"observed-model","effort":"high"}}),
            &mut state,
        );
        observe(
            &json!({"type":"event_msg","payload":{"type":"token_count","info":{"model_context_window":1000,"total_token_usage":{"total_tokens":9000},"last_token_usage":{"total_tokens":250}}}}),
            &mut state,
        );
        assert_eq!(state["model"], "observed-model");
        assert_eq!(state["effort"], "high");
        assert_eq!(state["context"]["percent"], 25.0);
        observe(&json!({"message":{"model":"<synthetic>"}}), &mut state);
        assert_eq!(state["model"], "observed-model");
    }
    #[test]
    fn observed_pi_model_and_thinking_level_records_update_state() {
        let mut state = json!({"model":null,"effort":null,"context":null});
        observe(
            &json!({"type":"model_change","provider":"opengateway","modelId":"deepseek/deepseek-v4.1"}),
            &mut state,
        );
        observe(
            &json!({"type":"thinking_level_change","thinkingLevel":"medium"}),
            &mut state,
        );
        assert_eq!(state["model"], "deepseek/deepseek-v4.1");
        assert_eq!(state["effort"], "medium");
        observe(
            &json!({"type":"message","message":{"role":"assistant","model":"claude-sonnet-4-5","thinkingLevel":"high"}}),
            &mut state,
        );
        assert_eq!(state["model"], "claude-sonnet-4-5");
        assert_eq!(state["effort"], "high");
    }
    #[test]
    fn missing_context_window_does_not_invent_a_percentage() {
        let mut state = json!({"context":null});
        observe(
            &json!({"payload":{"info":{"last_token_usage":{"total_tokens":250}}}}),
            &mut state,
        );
        assert!(state["context"].is_null());
    }

    #[test]
    fn transcript_cache_reuses_unchanged_file_and_invalidates_on_change() {
        let dir = std::env::temp_dir().join(format!("krill-cs-ttl-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let transcript = dir.join("claude.jsonl");
        fs::write(&transcript, "{\"message\":{\"model\":\"claude-alpha\"}}\n").unwrap();

        let ctx = Context::test_context(dir.clone(), dir.clone(), "claude");
        let mut snap = ChatPollSnapshot {
            bound: true,
            agent: "claude".into(),
            session_id: "ttl-s1".into(),
            transcript_path: transcript.to_string_lossy().into_owned(),
            ..ChatPollSnapshot::default()
        };

        invalidate_all();
        let first = read(&snap, &ctx).unwrap();
        assert_eq!(first["model"], "claude-alpha");

        // Second read with identical metadata hits cache even before changing content.
        let cached = read(&snap, &ctx).unwrap();
        assert_eq!(cached["model"], "claude-alpha");

        // Changing file length invalidates cache immediately without waiting 300s.
        fs::write(
            &transcript,
            "{\"message\":{\"model\":\"claude-alpha\"}}\n{\"message\":{\"model\":\"claude-beta-newer\"}}\n",
        )
        .unwrap();
        let refreshed = read(&snap, &ctx).unwrap();
        assert_eq!(refreshed["model"], "claude-beta-newer");
        snap.bound = false;
        assert!(read(&snap, &ctx).unwrap()["model"].is_null());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn incremental_append_updates_state_and_rewrite_or_truncation_falls_back_cleanly() {
        use std::fmt::Write as _;
        use std::io::Write as _;
        let dir = std::env::temp_dir().join(format!("krill-cs-inc-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let transcript = dir.join("codex.jsonl");
        let mut body = String::from(
            "{\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-5-a\",\"effort\":\"medium\"}}\n",
        );
        let pad = "x".repeat(512);
        for i in 0..400 {
            writeln!(
                body,
                "{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"tool_output\",\"idx\":{i},\"data\":\"{pad}\"}}}}"
            )
            .unwrap();
        }
        fs::write(&transcript, &body).unwrap();

        let ctx = Context::test_context(dir.clone(), dir.clone(), "codex");
        let snap = ChatPollSnapshot {
            bound: true,
            agent: "codex".into(),
            session_id: "inc-s1".into(),
            transcript_path: transcript.to_string_lossy().into_owned(),
            ..ChatPollSnapshot::default()
        };

        invalidate_all();
        let first = read(&snap, &ctx).unwrap();
        assert_eq!(first["model"], "gpt-5-a");
        assert_eq!(first["effort"], "medium");
        assert!(first["context"].is_null());

        // Appending a new token_count + model switch uses incremental tail scan and resets stale context.
        {
            let mut f = fs::OpenOptions::new()
                .append(true)
                .open(&transcript)
                .unwrap();
            writeln!(
                f,
                "{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"model_context_window\":1000,\"last_token_usage\":{{\"total_tokens\":400}}}}}}}}"
            )
            .unwrap();
        }
        let appended = read(&snap, &ctx).unwrap();
        assert_eq!(appended["model"], "gpt-5-a");
        assert_eq!(appended["context"]["percent"], 40.0);

        {
            let mut f = fs::OpenOptions::new()
                .append(true)
                .open(&transcript)
                .unwrap();
            writeln!(
                f,
                "{{\"type\":\"turn_context\",\"payload\":{{\"model\":\"gpt-5-b\",\"effort\":\"high\"}}}}"
            )
            .unwrap();
        }
        let switched = read(&snap, &ctx).unwrap();
        assert_eq!(switched["model"], "gpt-5-b");
        assert_eq!(switched["effort"], "high");
        assert!(switched["context"].is_null());

        // Truncation or prefix rewrite falls back to a full scan cleanly.
        fs::write(
            &transcript,
            "{\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-5-reset\",\"effort\":\"low\"}}\n",
        )
        .unwrap();
        let reset = read(&snap, &ctx).unwrap();
        assert_eq!(reset["model"], "gpt-5-reset");
        assert_eq!(reset["effort"], "low");
        fs::remove_dir_all(&dir).ok();
    }
}
