use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, BufRead as _, BufReader, Cursor, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use krill_proto::SessionId;
use krill_proto::agent::Permission;
use krill_proto::agent_history::{ChatItem, ChatItemKind};
use serde_json::{Value, json};

use super::claude::{
    ClaudeStreamDriver, build_claude_command, build_claude_launch_args,
    deterministic_claude_session_id, probe_claude_transcript,
};
use super::codex::CodexAppServerDriver;
use super::handoff::{
    DIVIDER_TOOL_PREFIX, HandoffInput, MAX_CONTEXT_CHARS, MAX_TOOL_CHARS, build_handoff_context,
    prepend_handoff_to_prompt, truncate_middle_chars,
};
use super::{
    ActiveTurnStream, BoundedLine, EventSink, LiveOptionApply, MAX_STREAM_PREVIEW_BYTES,
    PersistedStructuredPid, StructuredDriver, StructuredEngine, StructuredEvent,
    StructuredLaunchConfig, StructuredPidBook, StructuredSendOutcome, read_bounded_line,
    supports_structured_provider,
};

fn unique_temp_dir(label: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "krill-structured-{label}-{}-{seq}",
        std::process::id()
    ));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

fn collect_events_sink() -> (EventSink, mpsc::Receiver<StructuredEvent>) {
    let (tx, rx) = mpsc::channel();
    let sink: EventSink = Arc::new(move |ev| {
        tx.send(ev).ok();
    });
    (sink, rx)
}

fn recv_matching<F>(
    rx: &mpsc::Receiver<StructuredEvent>,
    timeout: Duration,
    mut pred: F,
) -> StructuredEvent
where
    F: FnMut(&StructuredEvent) -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(
            !left.is_zero(),
            "timed out waiting for expected StructuredEvent"
        );
        let ev = rx
            .recv_timeout(left)
            .expect("channel closed before expected StructuredEvent");
        if pred(&ev) {
            return ev;
        }
    }
}

fn read_json_line(reader: &mut BufReader<io::PipeReader>) -> Option<Value> {
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) | Err(_) => None,
        Ok(_) => serde_json::from_str(line.trim()).ok(),
    }
}

fn write_json_line(writer: &mut io::PipeWriter, value: &Value) {
    let text = serde_json::to_string(value).expect("serialize mock json");
    writeln!(writer, "{text}").expect("write mock json");
    writer.flush().expect("flush mock json");
}

#[test]
fn supports_structured_provider_matches_claude_and_codex_only() {
    assert!(supports_structured_provider("claude"));
    assert!(supports_structured_provider("CLAUDE"));
    assert!(supports_structured_provider("claude-code"));
    assert!(supports_structured_provider("codex"));
    assert!(supports_structured_provider("Codex"));
    assert!(!supports_structured_provider("agy"));
    assert!(!supports_structured_provider("opencode"));
    assert!(!supports_structured_provider("pi"));
    assert!(!supports_structured_provider("openclaude"));
    assert!(!supports_structured_provider("custom-bot"));
}

#[test]
fn claude_deterministic_uuid_and_transcript_probe_and_launch_args() {
    let sid = SessionId(42);
    let uuid_initial = deterministic_claude_session_id(sid, "");
    let uuid_again = deterministic_claude_session_id(sid, "");
    let uuid_cleared = deterministic_claude_session_id(sid, "clear:1700000:2");
    assert_eq!(uuid_initial, uuid_again);
    assert_ne!(uuid_initial, uuid_cleared);

    // Verify RFC 4122 UUIDv4 format: xxxxxxxx-xxxx-4xxx-[89ab]xxx-xxxxxxxxxxxx.
    let parts: Vec<&str> = uuid_initial.split('-').collect();
    assert_eq!(parts.len(), 5);
    assert_eq!(parts[0].len(), 8);
    assert_eq!(parts[1].len(), 4);
    assert_eq!(parts[2].len(), 4);
    assert_eq!(parts[3].len(), 4);
    assert_eq!(parts[4].len(), 12);
    assert!(
        parts[2].starts_with('4'),
        "version nibble must be 4: {uuid_initial}"
    );
    let variant_char = parts[3].chars().next().unwrap();
    assert!(
        matches!(variant_char, '8' | '9' | 'a' | 'b'),
        "variant nibble must be RFC 4122: {uuid_initial}"
    );

    let root = unique_temp_dir("claude-probe");
    let _guard = TempDirGuard(root.clone());
    let cwd = root.join("workspace");
    let config_dir = root.join("claude-home");
    fs::create_dir_all(&cwd).unwrap();
    fs::create_dir_all(config_dir.join("projects")).unwrap();

    // No transcript yet -> None (`--session-id`).
    assert!(probe_claude_transcript(&config_dir, &cwd, &uuid_initial).is_none());

    let cfg = StructuredLaunchConfig {
        session_id: sid,
        provider: "claude".to_owned(),
        cwd: cwd.clone(),
        account_home: None,
        model: Some("claude-sonnet-4-6".to_owned()),
        permission: Permission::Manual,
        append_system_prompt: Some("You are Krill Bot.".to_owned()),
        mcp_config_path: Some(root.join("mcp.json")),
        ..StructuredLaunchConfig::default()
    };
    let fresh_args = build_claude_launch_args(&cfg, &uuid_initial, false);
    assert!(fresh_args.contains(&"-p".to_owned()));
    assert!(fresh_args.contains(&"--input-format".to_owned()));
    assert!(fresh_args.contains(&"--output-format".to_owned()));
    assert!(fresh_args.contains(&"--verbose".to_owned()));
    assert!(fresh_args.contains(&"--replay-user-messages".to_owned()));
    assert!(fresh_args.contains(&"--include-partial-messages".to_owned()));
    assert!(fresh_args.contains(&"--permission-mode".to_owned()));
    assert!(fresh_args.contains(&"default".to_owned()));
    assert!(fresh_args.contains(&"--model".to_owned()));
    assert!(fresh_args.contains(&"--append-system-prompt".to_owned()));
    assert!(fresh_args.contains(&"--mcp-config".to_owned()));
    assert!(fresh_args.contains(&"--session-id".to_owned()));
    assert!(!fresh_args.contains(&"--resume".to_owned()));

    // Verify env scrubbing on `build_claude_command` without mutating process env.
    let cmd_no_home = build_claude_command(
        &StructuredLaunchConfig {
            binary: Some(PathBuf::from("claude")),
            ..cfg.clone()
        },
        &uuid_initial,
        false,
    )
    .unwrap();
    let envs: Vec<(&OsStr, Option<&OsStr>)> = cmd_no_home.get_envs().collect();
    assert!(envs.contains(&(OsStr::new("CLAUDE_CONFIG_DIR"), None)));
    assert!(envs.contains(&(
        OsStr::new("CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS"),
        Some(OsStr::new("1"))
    )));
    assert!(envs.contains(&(
        OsStr::new("CLAUDE_CODE_ENABLE_BG_SHELL_PRESSURE_REAP"),
        Some(OsStr::new("1"))
    )));

    // Explicit account_home overrides CLAUDE_CONFIG_DIR.
    let cmd_with_home = build_claude_command(
        &StructuredLaunchConfig {
            binary: Some(PathBuf::from("claude")),
            account_home: Some(config_dir.clone()),
            ..cfg.clone()
        },
        &uuid_initial,
        false,
    )
    .unwrap();
    let envs_with_home: Vec<(&OsStr, Option<&OsStr>)> = cmd_with_home.get_envs().collect();
    assert!(envs_with_home.contains(&(
        OsStr::new("CLAUDE_CONFIG_DIR"),
        Some(config_dir.as_os_str())
    )));

    // Create transcript file -> probe finds it -> launch args switch to `--resume`.
    let project_dir = config_dir.join("projects").join("any-project");
    fs::create_dir_all(&project_dir).unwrap();
    let transcript = project_dir.join(format!("{uuid_initial}.jsonl"));
    fs::write(&transcript, b"{\"type\":\"user\"}\n").unwrap();
    let found = probe_claude_transcript(&config_dir, &cwd, &uuid_initial);
    assert_eq!(found, Some(transcript));

    let resume_args = build_claude_launch_args(&cfg, &uuid_initial, true);
    assert!(resume_args.contains(&"--resume".to_owned()));
    assert!(!resume_args.contains(&"--session-id".to_owned()));
}

#[test]
fn claude_stdio_handshake_stream_commit_live_options_and_interrupt() {
    let (to_mock_read, to_mock_write) = io::pipe().unwrap();
    let (from_mock_read, mut from_mock_write) = io::pipe().unwrap();

    let recorded_stdin = Arc::new(Mutex::new(Vec::<Value>::new()));
    let recorded_clone = Arc::clone(&recorded_stdin);

    let mock_peer = thread::spawn(move || {
        let mut reader = BufReader::new(to_mock_read);
        while let Some(msg) = read_json_line(&mut reader) {
            recorded_clone.lock().unwrap().push(msg.clone());
            let msg_type = msg.get("type").and_then(Value::as_str).unwrap_or("");
            if msg_type == "control_request" {
                let req_id = msg["request_id"].as_str().unwrap();
                let subtype = msg["request"]["subtype"].as_str().unwrap();
                match subtype {
                    "initialize" => {
                        write_json_line(
                            &mut from_mock_write,
                            &json!({
                                "type": "control_response",
                                "response": {
                                    "subtype": "success",
                                    "request_id": req_id,
                                    "response": {
                                        "session_id": "11111111-2222-4333-8444-555555555555",
                                        "current_permission_mode": "bypassPermissions",
                                        "capabilities": ["set_model", "apply_flag_settings", "interrupt"],
                                        "models": [
                                            {
                                                "value": "claude-sonnet-4-6",
                                                "displayName": "Claude Sonnet 4.6",
                                                "supportsEffort": true,
                                                "supportedEffortLevels": ["low", "medium", "high"],
                                                "supportsFastMode": true
                                            }
                                        ]
                                    }
                                }
                            }),
                        );
                    }
                    "set_model" | "set_permission_mode" | "interrupt" => {
                        write_json_line(
                            &mut from_mock_write,
                            &json!({
                                "type": "control_response",
                                "response": {
                                    "subtype": "success",
                                    "request_id": req_id,
                                    "response": { "ok": true }
                                }
                            }),
                        );
                    }
                    "apply_flag_settings" => {
                        let level = msg["request"]["settings"]["effortLevel"]
                            .as_str()
                            .unwrap_or("");
                        if level == "max" {
                            write_json_line(
                                &mut from_mock_write,
                                &json!({
                                    "type": "control_response",
                                    "response": {
                                        "subtype": "error",
                                        "request_id": req_id,
                                        "error": "effortLevel 'max' unsupported by CLI"
                                    }
                                }),
                            );
                        } else {
                            write_json_line(
                                &mut from_mock_write,
                                &json!({
                                    "type": "control_response",
                                    "response": {
                                        "subtype": "success",
                                        "request_id": req_id,
                                        "response": {}
                                    }
                                }),
                            );
                        }
                    }
                    _ => {}
                }
            } else if msg_type == "user" {
                let uuid = msg["uuid"].as_str().unwrap();
                // 1. User prompt echo
                write_json_line(
                    &mut from_mock_write,
                    &json!({
                        "type": "user",
                        "uuid": uuid,
                        "message": { "role": "user", "content": [{ "type": "text", "text": "hi" }] }
                    }),
                );
                // 2. Streaming thinking + text deltas
                write_json_line(
                    &mut from_mock_write,
                    &json!({
                        "type": "stream_event",
                        "event": {
                            "type": "message_start",
                            "message": { "id": "msg_abc", "model": "claude-sonnet-4-6" }
                        }
                    }),
                );
                write_json_line(
                    &mut from_mock_write,
                    &json!({
                        "type": "stream_event",
                        "event": {
                            "type": "content_block_delta",
                            "index": 0,
                            "delta": { "type": "thinking_delta", "thinking": "분석 중..." }
                        }
                    }),
                );
                write_json_line(
                    &mut from_mock_write,
                    &json!({
                        "type": "stream_event",
                        "event": {
                            "type": "content_block_delta",
                            "index": 1,
                            "delta": { "type": "text_delta", "text": "안녕" }
                        }
                    }),
                );
                write_json_line(
                    &mut from_mock_write,
                    &json!({
                        "type": "stream_event",
                        "event": {
                            "type": "content_block_delta",
                            "index": 1,
                            "delta": { "type": "text_delta", "text": "하세요!" }
                        }
                    }),
                );
                // 3. Committed assistant frame with thinking + text + tool_use
                write_json_line(
                    &mut from_mock_write,
                    &json!({
                        "type": "assistant",
                        "uuid": "leaf-1",
                        "message": {
                            "id": "msg_abc",
                            "model": "claude-sonnet-4-6",
                            "content": [
                                { "type": "thinking", "thinking": "분석 중..." },
                                { "type": "text", "text": "안녕하세요!" },
                                { "type": "tool_use", "id": "toolu_1", "name": "Read", "input": { "file_path": "src/main.rs" } }
                            ]
                        }
                    }),
                );
                // 4. User tool_result frame
                write_json_line(
                    &mut from_mock_write,
                    &json!({
                        "type": "user",
                        "uuid": "u-tool-1",
                        "message": {
                            "role": "user",
                            "content": [
                                { "type": "tool_result", "tool_use_id": "toolu_1", "content": "fn main() {}", "is_error": false }
                            ]
                        }
                    }),
                );
                // 5. Rate limit event
                write_json_line(
                    &mut from_mock_write,
                    &json!({
                        "type": "rate_limit_event",
                        "rate_limit_info": {
                            "resetsAt": 1_750_000_000_u64,
                            "message": "5h window limit"
                        }
                    }),
                );
                // 6. Result + trailing session_state_changed: idle (must NOT double-emit TurnFinished)
                write_json_line(
                    &mut from_mock_write,
                    &json!({
                        "type": "result",
                        "subtype": "success",
                        "is_error": false,
                        "uuid": "leaf-1",
                        "user_message_uuid": uuid,
                        "session_id": "11111111-2222-4333-8444-555555555555",
                        "usage": {
                            "input_tokens": 1200,
                            "cache_creation_input_tokens": 300,
                            "cache_read_input_tokens": 500,
                            "output_tokens": 150
                        },
                        "modelUsage": {
                            "claude-sonnet-4-6": { "contextWindow": 200_000 }
                        }
                    }),
                );
                write_json_line(
                    &mut from_mock_write,
                    &json!({
                        "type": "system",
                        "subtype": "session_state_changed",
                        "state": "idle"
                    }),
                );
            }
        }
    });

    let sid = SessionId(101);
    let (sink, rx) = collect_events_sink();
    let cfg = StructuredLaunchConfig {
        session_id: sid,
        provider: "claude".to_owned(),
        permission: Permission::Yolo,
        control_timeout: Some(Duration::from_secs(5)),
        initialize_timeout: Some(Duration::from_secs(5)),
        ..StructuredLaunchConfig::default()
    };

    let driver = ClaudeStreamDriver::from_pipes(&cfg, from_mock_read, to_mock_write, 9999, sink)
        .expect("initialize claude driver");
    assert_eq!(driver.provider(), "claude");
    assert_eq!(driver.pid(), 9999);
    assert!(driver.is_idle());
    assert_eq!(
        driver.native_session_id().as_deref(),
        Some("11111111-2222-4333-8444-555555555555")
    );

    // Check SessionInitialized
    let init_ev = recv_matching(&rx, Duration::from_secs(2), |ev| {
        matches!(ev, StructuredEvent::SessionInitialized { .. })
    });
    if let StructuredEvent::SessionInitialized {
        models,
        capabilities,
        ..
    } = init_ev
    {
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "claude-sonnet-4-6");
        assert!(models[0].supports_effort);
        assert!(capabilities.contains(&"set_model".to_owned()));
    }

    // Live model & effort control (including graceful fallback on rejected effort)
    assert_eq!(
        driver.set_model("claude-opus-4-6").unwrap(),
        LiveOptionApply::Applied {
            model: Some("claude-opus-4-6".to_owned()),
            effort: None,
        }
    );
    assert_eq!(
        driver.set_effort("high").unwrap(),
        LiveOptionApply::Applied {
            model: None,
            effort: Some("high".to_owned()),
        }
    );
    assert!(matches!(
        driver.set_effort("max").unwrap(),
        LiveOptionApply::Unsupported { .. }
    ));
    driver.set_permission_mode(Permission::Manual).unwrap();

    // Send prompt
    let outcome = driver.send_prompt("sub-1", "hello claude", false).unwrap();
    assert_eq!(
        outcome,
        StructuredSendOutcome::Accepted {
            turn_id: Some("sub-1".to_owned()),
            steered: false,
        }
    );

    // Collect all turn events through TurnFinished
    let mut events = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Ok(ev) = rx.recv_timeout(Duration::from_millis(100)) {
            let is_done = matches!(ev, StructuredEvent::TurnFinished { .. });
            events.push(ev);
            if is_done {
                break;
            }
        }
    }
    // Wait briefly to confirm trailing `session_state_changed: idle` did NOT double-emit TurnFinished.
    thread::sleep(Duration::from_millis(60));
    while let Ok(ev) = rx.try_recv() {
        events.push(ev);
    }

    assert!(events.iter().any(|e| matches!(
        e,
        StructuredEvent::PromptEchoObserved { submission_id, .. } if submission_id == "sub-1"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        StructuredEvent::StreamDelta { is_reasoning: true, text_delta, .. } if text_delta == "분석 중..."
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        StructuredEvent::StreamDelta { is_reasoning: false, text_delta, .. } if text_delta == "안녕"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        StructuredEvent::ItemCommitted { item_key, item, .. }
            if item_key == "block:leaf-1:0" && item.kind == ChatItemKind::Reasoning
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        StructuredEvent::ItemCommitted { item_key, item, .. }
            if item_key == "block:leaf-1:1" && item.kind == ChatItemKind::Assistant && item.text == "안녕하세요!"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        StructuredEvent::ItemCommitted { item_key, item, .. }
            if item_key == "tool_use:toolu_1" && item.kind == ChatItemKind::ToolCall && item.file_path == "src/main.rs"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        StructuredEvent::ItemCommitted { item_key, item, .. }
            if item_key == "tool_result:toolu_1" && item.kind == ChatItemKind::ToolResult && item.text == "fn main() {}"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        StructuredEvent::RateLimited {
            reset_at_secs: Some(1_750_000_000),
            ..
        }
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        StructuredEvent::ContextUsage { usage, .. }
            if usage.used_tokens() == 2000 && usage.context_window_tokens == 200_000
    )));
    let finished_count = events
        .iter()
        .filter(|e| matches!(e, StructuredEvent::TurnFinished { .. }))
        .count();
    assert_eq!(
        finished_count, 1,
        "TurnFinished must be emitted exactly once"
    );
    assert!(driver.is_idle());

    // Interrupt
    driver.interrupt().unwrap();
    let sent_frames = recorded_stdin.lock().unwrap().clone();
    assert!(sent_frames.iter().any(|f| {
        f.pointer("/request/subtype").and_then(Value::as_str) == Some("interrupt")
            && f.pointer("/request/cancel_queued").and_then(Value::as_bool) == Some(true)
    }));

    // Clean shutdown
    driver.shutdown(Duration::from_secs(1));
    mock_peer.join().unwrap();
    let exited = recv_matching(&rx, Duration::from_secs(2), |ev| {
        matches!(ev, StructuredEvent::Exited { .. })
    });
    assert!(matches!(
        exited,
        StructuredEvent::Exited {
            unexpected: false,
            ..
        }
    ));
}

#[test]
fn claude_can_use_tool_auto_approve_and_manual_waiter() {
    // 1. Auto-approve under Permission::Yolo
    {
        let (to_mock_read, to_mock_write) = io::pipe().unwrap();
        let (from_mock_read, mut from_mock_write) = io::pipe().unwrap();
        let (auto_tx, auto_rx) = mpsc::channel();

        let peer = thread::spawn(move || {
            let mut reader = BufReader::new(to_mock_read);
            let init = read_json_line(&mut reader).unwrap();
            write_json_line(
                &mut from_mock_write,
                &json!({
                    "type": "control_response",
                    "response": { "subtype": "success", "request_id": init["request_id"], "response": {} }
                }),
            );
            // Send inbound can_use_tool
            write_json_line(
                &mut from_mock_write,
                &json!({
                    "type": "control_request",
                    "request_id": "perm-auto-1",
                    "request": {
                        "subtype": "can_use_tool",
                        "tool_name": "Bash",
                        "input": { "command": "ls -la" }
                    }
                }),
            );
            let reply = read_json_line(&mut reader).unwrap();
            auto_tx.send(reply).unwrap();
        });

        let (sink, rx) = collect_events_sink();
        let cfg = StructuredLaunchConfig {
            session_id: SessionId(201),
            provider: "claude".to_owned(),
            permission: Permission::Yolo,
            ..StructuredLaunchConfig::default()
        };
        let driver =
            ClaudeStreamDriver::from_pipes(&cfg, from_mock_read, to_mock_write, 1001, sink)
                .unwrap();

        let reply = auto_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(reply["type"], "control_response");
        assert_eq!(reply["response"]["request_id"], "perm-auto-1");
        assert_eq!(reply["response"]["response"]["behavior"], "allow");
        assert_eq!(
            reply["response"]["response"]["updatedInput"]["command"],
            "ls -la"
        );
        // No PermissionRequested emitted for auto-approved tool
        thread::sleep(Duration::from_millis(30));
        while let Ok(ev) = rx.try_recv() {
            assert!(
                !matches!(ev, StructuredEvent::PermissionRequested { .. }),
                "auto-approve must not emit PermissionRequested"
            );
        }

        driver.shutdown(Duration::from_secs(1));
        peer.join().unwrap();
    }

    // 2. Manual waiter under Permission::Manual + control_cancel_request
    {
        let (to_mock_read, to_mock_write) = io::pipe().unwrap();
        let (from_mock_read, mut from_mock_write) = io::pipe().unwrap();
        let (reply_tx, reply_rx) = mpsc::channel();

        let peer = thread::spawn(move || {
            let mut reader = BufReader::new(to_mock_read);
            let init = read_json_line(&mut reader).unwrap();
            write_json_line(
                &mut from_mock_write,
                &json!({
                    "type": "control_response",
                    "response": { "subtype": "success", "request_id": init["request_id"], "response": {} }
                }),
            );
            // Inbound permission request that will be answered manually
            write_json_line(
                &mut from_mock_write,
                &json!({
                    "type": "control_request",
                    "request_id": "perm-manual-1",
                    "request": {
                        "subtype": "can_use_tool",
                        "tool_name": "Bash",
                        "input": { "command": "rm -rf build" }
                    }
                }),
            );
            // Second request that gets cancelled by CLI
            write_json_line(
                &mut from_mock_write,
                &json!({
                    "type": "control_request",
                    "request_id": "dialog-cancel-2",
                    "request": {
                        "subtype": "request_user_dialog",
                        "title": "Select target",
                        "question": "Pick one",
                        "options": [{ "label": "A", "description": "Option A" }]
                    }
                }),
            );
            let reply = read_json_line(&mut reader).unwrap();
            reply_tx.send(reply).unwrap();
            // Cancel second dialog
            write_json_line(
                &mut from_mock_write,
                &json!({
                    "type": "control_cancel_request",
                    "request_id": "dialog-cancel-2"
                }),
            );
            // Wait until stdin closes
            while read_json_line(&mut reader).is_some() {}
        });

        let (sink, rx) = collect_events_sink();
        let cfg = StructuredLaunchConfig {
            session_id: SessionId(202),
            provider: "claude".to_owned(),
            permission: Permission::Manual,
            ..StructuredLaunchConfig::default()
        };
        let driver =
            ClaudeStreamDriver::from_pipes(&cfg, from_mock_read, to_mock_write, 1002, sink)
                .unwrap();

        let perm_ev = recv_matching(
            &rx,
            Duration::from_secs(2),
            |ev| matches!(ev, StructuredEvent::PermissionRequested { req, .. } if req.request_id == "perm-manual-1"),
        );
        assert!(matches!(
            perm_ev,
            StructuredEvent::PermissionRequested { req, .. }
                if req.kind == "permission" && req.tool_name == "Bash"
        ));
        assert!(
            !driver.is_idle(),
            "driver must not be idle while prompt is pending"
        );

        driver
            .respond_prompt("perm-manual-1", false, Some("Not allowed"), &[])
            .unwrap();
        let reply = reply_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(reply["response"]["request_id"], "perm-manual-1");
        assert_eq!(reply["response"]["response"]["behavior"], "deny");
        assert_eq!(reply["response"]["response"]["message"], "Not allowed");

        // Wait for cancellation of dialog-cancel-2
        let cancel_deadline = Instant::now() + Duration::from_secs(2);
        while driver.has_pending_inbound("dialog-cancel-2") && Instant::now() < cancel_deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!driver.has_pending_inbound("dialog-cancel-2"));
        assert!(
            driver
                .respond_prompt("dialog-cancel-2", true, None, &[])
                .is_err()
        );

        driver.shutdown(Duration::from_secs(1));
        peer.join().unwrap();
    }
}

#[test]
fn codex_stdio_zero_restart_options_streaming_steer_interrupt_and_models() {
    let (to_mock_read, to_mock_write) = io::pipe().unwrap();
    let (from_mock_read, mut from_mock_write) = io::pipe().unwrap();

    let captured_turn_start = Arc::new(Mutex::new(Option::<Value>::None));
    let captured_turn_start_clone = Arc::clone(&captured_turn_start);
    let captured_methods = Arc::new(Mutex::new(Vec::<String>::new()));
    let captured_methods_clone = Arc::clone(&captured_methods);

    let mock_peer = thread::spawn(move || {
        let mut reader = BufReader::new(to_mock_read);
        while let Some(msg) = read_json_line(&mut reader) {
            let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
            captured_methods_clone
                .lock()
                .unwrap()
                .push(method.to_owned());
            let id = msg.get("id").cloned();
            match method {
                "initialize" => {
                    write_json_line(
                        &mut from_mock_write,
                        &json!({
                            "id": id,
                            "result": {
                                "capabilities": { "experimentalApi": true },
                                "models": [
                                    { "id": "gpt-5.4", "displayName": "GPT-5.4", "supportedReasoningEfforts": ["low", "medium", "high"] }
                                ]
                            }
                        }),
                    );
                }
                "thread/start" => {
                    write_json_line(
                        &mut from_mock_write,
                        &json!({
                            "id": id,
                            "result": {
                                "thread": { "id": "thr_codex_001" },
                                "model": "gpt-5.3-codex"
                            }
                        }),
                    );
                }
                "model/list" => {
                    write_json_line(
                        &mut from_mock_write,
                        &json!({
                            "id": id,
                            "result": {
                                "data": [
                                    { "id": "gpt-5.4", "displayName": "GPT-5.4", "supportedReasoningEfforts": ["medium", "high"] }
                                ]
                            }
                        }),
                    );
                }
                "turn/start" => {
                    *captured_turn_start_clone.lock().unwrap() = Some(msg["params"].clone());
                    write_json_line(
                        &mut from_mock_write,
                        &json!({
                            "id": id,
                            "result": { "turn": { "id": "turn_1" } }
                        }),
                    );
                    write_json_line(
                        &mut from_mock_write,
                        &json!({ "method": "turn/started", "params": { "turn": { "id": "turn_1" } } }),
                    );
                    write_json_line(
                        &mut from_mock_write,
                        &json!({
                            "method": "item/started",
                            "params": { "turnId": "turn_1", "item": { "id": "i_reason", "type": "reasoning" } }
                        }),
                    );
                    write_json_line(
                        &mut from_mock_write,
                        &json!({
                            "method": "item/reasoning/summaryTextDelta",
                            "params": { "turnId": "turn_1", "delta": "Checking crate..." }
                        }),
                    );
                    write_json_line(
                        &mut from_mock_write,
                        &json!({
                            "method": "item/agentMessage/delta",
                            "params": { "turnId": "turn_1", "delta": "All good!" }
                        }),
                    );
                    write_json_line(
                        &mut from_mock_write,
                        &json!({
                            "method": "item/completed",
                            "params": {
                                "turnId": "turn_1",
                                "item": {
                                    "id": "i_cmd",
                                    "type": "commandExecution",
                                    "command": "cargo check -p krilld",
                                    "aggregatedOutput": "Finished dev",
                                    "exitCode": 0
                                }
                            }
                        }),
                    );
                    write_json_line(
                        &mut from_mock_write,
                        &json!({
                            "method": "item/completed",
                            "params": {
                                "turnId": "turn_1",
                                "item": {
                                    "id": "i_msg",
                                    "type": "agentMessage",
                                    "text": "All good!"
                                }
                            }
                        }),
                    );
                    write_json_line(
                        &mut from_mock_write,
                        &json!({
                            "method": "thread/tokenUsage/updated",
                            "params": {
                                "tokenUsage": {
                                    "modelContextWindow": 258_000,
                                    "last": {
                                        "inputTokens": 4000,
                                        "cachedInputTokens": 1500,
                                        "outputTokens": 250
                                    }
                                }
                            }
                        }),
                    );
                }
                "turn/steer" => {
                    write_json_line(
                        &mut from_mock_write,
                        &json!({ "id": id, "result": { "ok": true } }),
                    );
                }
                "turn/interrupt" => {
                    write_json_line(
                        &mut from_mock_write,
                        &json!({ "id": id, "result": { "ok": true } }),
                    );
                    write_json_line(
                        &mut from_mock_write,
                        &json!({
                            "method": "turn/completed",
                            "params": { "turn": { "id": "turn_1", "status": "completed" } }
                        }),
                    );
                }
                _ => {}
            }
        }
    });

    let sid = SessionId(301);
    let (sink, rx) = collect_events_sink();
    let cfg = StructuredLaunchConfig {
        session_id: sid,
        provider: "codex".to_owned(),
        permission: Permission::Manual,
        control_timeout: Some(Duration::from_secs(5)),
        initialize_timeout: Some(Duration::from_secs(5)),
        ..StructuredLaunchConfig::default()
    };
    let driver =
        CodexAppServerDriver::from_pipes(&cfg, from_mock_read, to_mock_write, 8888, sink).unwrap();
    assert_eq!(driver.provider(), "codex");
    assert_eq!(driver.native_session_id().as_deref(), Some("thr_codex_001"));

    // Zero-restart live options update BEFORE turn/start!
    assert_eq!(
        driver.set_model("gpt-5.4").unwrap(),
        LiveOptionApply::Applied {
            model: Some("gpt-5.4".to_owned()),
            effort: None,
        }
    );
    assert_eq!(
        driver.set_effort("high").unwrap(),
        LiveOptionApply::Applied {
            model: None,
            effort: Some("high".to_owned()),
        }
    );
    driver.set_permission_mode(Permission::Yolo).unwrap();

    // Query live models via model/list
    let models = driver.list_models().unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "gpt-5.4");

    // Start turn and verify live model/effort/approvalPolicy reached wire on turn/start!
    let sent = driver
        .send_prompt("sub-codex-1", "check build", false)
        .unwrap();
    assert_eq!(
        sent,
        StructuredSendOutcome::Accepted {
            turn_id: Some("turn_1".to_owned()),
            steered: false,
        }
    );
    let turn_params = captured_turn_start.lock().unwrap().clone().unwrap();
    assert_eq!(turn_params["model"], "gpt-5.4");
    assert_eq!(turn_params["effort"], "high");
    assert_eq!(turn_params["approvalPolicy"], "never");
    assert_eq!(turn_params["threadId"], "thr_codex_001");

    // Steer active turn
    let steered = driver
        .send_prompt("sub-codex-2", "also run clippy", true)
        .unwrap();
    assert_eq!(
        steered,
        StructuredSendOutcome::Accepted {
            turn_id: Some("turn_1".to_owned()),
            steered: true,
        }
    );

    // Interrupt active turn -> mock emits turn/completed
    driver.interrupt().unwrap();

    let mut events = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Ok(ev) = rx.recv_timeout(Duration::from_millis(100)) {
            let done = matches!(ev, StructuredEvent::TurnFinished { .. });
            events.push(ev);
            if done {
                break;
            }
        }
    }

    assert!(events.iter().any(|e| matches!(
        e,
        StructuredEvent::StreamDelta { is_reasoning: true, text_delta, .. } if text_delta == "Checking crate..."
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        StructuredEvent::StreamDelta { is_reasoning: false, text_delta, .. } if text_delta == "All good!"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        StructuredEvent::ItemCommitted { item_key, item, .. }
            if item_key == "codex:i_cmd" && item.kind == ChatItemKind::ToolCall && item.text == "cargo check -p krilld"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        StructuredEvent::ItemCommitted { item_key, item, .. }
            if item_key == "codex:i_cmd:result" && item.kind == ChatItemKind::ToolResult && item.text == "Finished dev"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        StructuredEvent::ItemCommitted { item_key, item, .. }
            if item_key == "codex:i_msg" && item.kind == ChatItemKind::Assistant && item.text == "All good!"
    )));
    // OpenAI inputTokens (4000) includes cachedInputTokens (1500) -> input=2500, cached=1500, used=4000
    assert!(events.iter().any(|e| matches!(
        e,
        StructuredEvent::ContextUsage { usage, .. }
            if usage.input_tokens == 2500
                && usage.cache_read_input_tokens == 1500
                && usage.used_tokens() == 4000
                && usage.context_window_tokens == 258_000
    )));
    assert!(driver.is_idle());

    let methods = captured_methods.lock().unwrap().clone();
    assert!(methods.contains(&"initialized".to_owned()));
    assert!(methods.contains(&"turn/steer".to_owned()));
    assert!(methods.contains(&"turn/interrupt".to_owned()));

    driver.shutdown(Duration::from_secs(1));
    mock_peer.join().unwrap();
}

#[test]
fn codex_thread_resume_archived_recovery_and_missing_rollout_fallback() {
    // Case 1: -32600 "thread is archived" -> thread/unarchive -> retry thread/resume succeeds.
    {
        let (to_mock_read, to_mock_write) = io::pipe().unwrap();
        let (from_mock_read, mut from_mock_write) = io::pipe().unwrap();
        let seen_methods = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_clone = Arc::clone(&seen_methods);

        let peer = thread::spawn(move || {
            let mut reader = BufReader::new(to_mock_read);
            let mut unarchived = false;
            while let Some(msg) = read_json_line(&mut reader) {
                let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                seen_clone.lock().unwrap().push(method.to_owned());
                let id = msg.get("id").cloned();
                match method {
                    "initialize" => {
                        write_json_line(&mut from_mock_write, &json!({ "id": id, "result": {} }));
                    }
                    "thread/resume" => {
                        assert_eq!(msg["params"]["excludeTurns"], true);
                        if unarchived {
                            write_json_line(
                                &mut from_mock_write,
                                &json!({
                                    "id": id,
                                    "result": { "thread": { "id": "thr_old" } }
                                }),
                            );
                        } else {
                            write_json_line(
                                &mut from_mock_write,
                                &json!({
                                    "id": id,
                                    "error": { "code": -32600, "message": "thread thr_old is archived" }
                                }),
                            );
                        }
                    }
                    "thread/unarchive" => {
                        assert_eq!(msg["params"]["threadId"], "thr_old");
                        unarchived = true;
                        write_json_line(&mut from_mock_write, &json!({ "id": id, "result": {} }));
                    }
                    "model/list" => {
                        write_json_line(
                            &mut from_mock_write,
                            &json!({ "id": id, "result": { "data": [] } }),
                        );
                    }
                    _ => {}
                }
            }
        });

        let (sink, _rx) = collect_events_sink();
        let cfg = StructuredLaunchConfig {
            session_id: SessionId(302),
            provider: "codex".to_owned(),
            resume_native_id: Some("thr_old".to_owned()),
            ..StructuredLaunchConfig::default()
        };
        let driver =
            CodexAppServerDriver::from_pipes(&cfg, from_mock_read, to_mock_write, 8889, sink)
                .expect("archived recovery should succeed");
        assert_eq!(driver.native_session_id().as_deref(), Some("thr_old"));
        let methods = seen_methods.lock().unwrap().clone();
        assert_eq!(
            methods,
            vec![
                "initialize",
                "initialized",
                "thread/resume",
                "thread/unarchive",
                "thread/resume",
                "model/list"
            ]
        );
        driver.shutdown(Duration::from_secs(1));
        peer.join().unwrap();
    }

    // Case 2: "no rollout found" -> automatic fallback to thread/start.
    {
        let (to_mock_read, to_mock_write) = io::pipe().unwrap();
        let (from_mock_read, mut from_mock_write) = io::pipe().unwrap();

        let peer = thread::spawn(move || {
            let mut reader = BufReader::new(to_mock_read);
            while let Some(msg) = read_json_line(&mut reader) {
                let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                let id = msg.get("id").cloned();
                match method {
                    "initialize" => {
                        write_json_line(&mut from_mock_write, &json!({ "id": id, "result": {} }));
                    }
                    "thread/resume" => {
                        write_json_line(
                            &mut from_mock_write,
                            &json!({
                                "id": id,
                                "error": { "code": -32600, "message": "no rollout found for thread thr_gone" }
                            }),
                        );
                    }
                    "thread/start" => {
                        write_json_line(
                            &mut from_mock_write,
                            &json!({
                                "id": id,
                                "result": { "thread": { "id": "thr_fresh_replacement" } }
                            }),
                        );
                    }
                    "model/list" => {
                        write_json_line(
                            &mut from_mock_write,
                            &json!({ "id": id, "result": { "data": [] } }),
                        );
                    }
                    _ => {}
                }
            }
        });

        let (sink, _rx) = collect_events_sink();
        let cfg = StructuredLaunchConfig {
            session_id: SessionId(303),
            provider: "codex".to_owned(),
            resume_native_id: Some("thr_gone".to_owned()),
            ..StructuredLaunchConfig::default()
        };
        let driver =
            CodexAppServerDriver::from_pipes(&cfg, from_mock_read, to_mock_write, 8890, sink)
                .expect("missing rollout fallback should start fresh thread");
        assert_eq!(
            driver.native_session_id().as_deref(),
            Some("thr_fresh_replacement")
        );
        driver.shutdown(Duration::from_secs(1));
        peer.join().unwrap();
    }
}

#[test]
fn codex_inbound_approval_manual_waiter_and_auto_approve() {
    let (to_mock_read, to_mock_write) = io::pipe().unwrap();
    let (from_mock_read, mut from_mock_write) = io::pipe().unwrap();
    let (reply_tx, reply_rx) = mpsc::channel();

    let peer = thread::spawn(move || {
        let mut reader = BufReader::new(to_mock_read);
        while let Some(msg) = read_json_line(&mut reader) {
            if let Some(method) = msg.get("method").and_then(Value::as_str) {
                let id = msg.get("id").cloned();
                match method {
                    "initialize" => {
                        write_json_line(&mut from_mock_write, &json!({ "id": id, "result": {} }));
                    }
                    "thread/start" => {
                        write_json_line(
                            &mut from_mock_write,
                            &json!({ "id": id, "result": { "thread": { "id": "thr_perm" } } }),
                        );
                    }
                    "model/list" => {
                        write_json_line(
                            &mut from_mock_write,
                            &json!({ "id": id, "result": { "data": [] } }),
                        );
                        // Emit manual approval request from server
                        write_json_line(
                            &mut from_mock_write,
                            &json!({
                                "id": 77,
                                "method": "item/commandExecution/requestApproval",
                                "params": { "command": "git push --force" }
                            }),
                        );
                    }
                    _ => {}
                }
            } else if msg.get("id") == Some(&json!(77)) {
                reply_tx.send(msg).unwrap();
            }
        }
    });

    let (sink, rx) = collect_events_sink();
    let cfg = StructuredLaunchConfig {
        session_id: SessionId(304),
        provider: "codex".to_owned(),
        permission: Permission::Manual,
        ..StructuredLaunchConfig::default()
    };
    let driver =
        CodexAppServerDriver::from_pipes(&cfg, from_mock_read, to_mock_write, 8891, sink).unwrap();

    let perm = recv_matching(&rx, Duration::from_secs(2), |ev| {
        matches!(ev, StructuredEvent::PermissionRequested { .. })
    });
    assert!(matches!(
        perm,
        StructuredEvent::PermissionRequested { req, .. }
            if req.request_id == "77" && req.tool_name == "Bash" && req.text == "git push --force"
    ));
    driver
        .respond_prompt("77", false, Some("never force push"), &[])
        .unwrap();

    let reply = reply_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(reply["result"]["decision"], "decline");
    assert_eq!(reply["result"]["message"], "never force push");

    driver.shutdown(Duration::from_secs(1));
    peer.join().unwrap();
}

#[test]
fn active_turn_stream_enforces_64kib_cap_and_utf8_safety() {
    let mut stream = ActiveTurnStream::new();
    // 3-byte Korean char '한' repeated to exceed 64 KiB (MAX_STREAM_PREVIEW_BYTES = 65536).
    let chunk = "한글테스트🚀".repeat(200);
    for _ in 0..40 {
        stream.push_delta("turn-1", false, &chunk);
        stream.push_delta("turn-1", true, &chunk);
    }
    assert!(stream.text().len() <= MAX_STREAM_PREVIEW_BYTES);
    assert!(stream.reasoning().len() <= MAX_STREAM_PREVIEW_BYTES);
    assert!(stream.text().len() >= MAX_STREAM_PREVIEW_BYTES - 4);
    assert!(stream.reasoning().len() >= MAX_STREAM_PREVIEW_BYTES - 4);
    assert!(stream.text_truncated());
    assert!(stream.reasoning_truncated());
    // Must remain valid UTF-8 (iterating chars never panics).
    assert!(stream.text().chars().count() > 10_000);
    assert!(stream.reasoning().chars().count() > 10_000);

    // Switching turn_id clears prior buffers automatically.
    stream.push_delta("turn-2", false, "새 턴");
    assert_eq!(stream.turn_id(), "turn-2");
    assert_eq!(stream.text(), "새 턴");
    assert!(stream.reasoning().is_empty());
    assert!(!stream.text_truncated());

    stream.clear();
    assert!(stream.is_empty());
}

#[test]
fn bounded_line_reader_discards_oversized_and_resyncs() {
    let oversized = "x".repeat(128);
    let data = format!("{oversized}\n{{\"ok\":true}}\nlast_without_newline");
    let mut reader = BufReader::new(Cursor::new(data.into_bytes()));
    let mut buf = Vec::new();

    assert_eq!(
        read_bounded_line(&mut reader, &mut buf, 64).unwrap(),
        BoundedLine::Oversized
    );
    assert!(buf.is_empty());

    assert_eq!(
        read_bounded_line(&mut reader, &mut buf, 64).unwrap(),
        BoundedLine::Line
    );
    assert_eq!(buf, br#"{"ok":true}"#);

    assert_eq!(
        read_bounded_line(&mut reader, &mut buf, 64).unwrap(),
        BoundedLine::Line
    );
    assert_eq!(buf, b"last_without_newline");

    assert_eq!(
        read_bounded_line(&mut reader, &mut buf, 64).unwrap(),
        BoundedLine::Eof
    );
}

#[test]
fn structured_pid_book_persists_removes_and_reaps_orphans() {
    let root = unique_temp_dir("pid-book");
    let _guard = TempDirGuard(root.clone());
    let book = StructuredPidBook::new(Some(root.clone()));

    let my_pid = std::process::id();
    book.record(SessionId(10), "claude", my_pid);
    let pids_path = book.pids_path().unwrap();
    assert!(pids_path.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&pids_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    assert_eq!(book.snapshot().len(), 1);
    book.remove(SessionId(10));
    assert!(!pids_path.exists(), "empty PID book should remove file");

    // Simulate crash leftovers on disk and verify reaper kills only verified entries.
    let stale = vec![
        PersistedStructuredPid {
            session_id: 50,
            provider: "claude".to_owned(),
            pid: 55_001,
            start_us: 1234,
            started_at_ms: 100,
        },
        PersistedStructuredPid {
            session_id: 51,
            provider: "codex".to_owned(),
            pid: 55_002,
            start_us: 9999,
            started_at_ms: 200,
        },
    ];
    fs::create_dir_all(pids_path.parent().unwrap()).unwrap();
    fs::write(&pids_path, serde_json::to_vec_pretty(&stale).unwrap()).unwrap();

    let killed = Arc::new(Mutex::new(Vec::<u32>::new()));
    let killed_clone = Arc::clone(&killed);
    let reaped = book.reap_stale_orphans_with(
        |entry| entry.pid == 55_001,
        move |pid| killed_clone.lock().unwrap().push(pid),
    );
    assert_eq!(reaped.len(), 1);
    assert_eq!(reaped[0].pid, 55_001);
    assert_eq!(*killed.lock().unwrap(), vec![55_001]);
    assert!(!pids_path.exists());
}

#[cfg(unix)]
#[test]
fn structured_pid_book_reaps_real_orphan_process_on_unix() {
    use std::os::unix::fs::PermissionsExt as _;

    let root = unique_temp_dir("pid-book-unix");
    let _guard = TempDirGuard(root.clone());
    let book = StructuredPidBook::new(Some(root.clone()));

    // Keep the shell process alive without exec-replacing argv (`sleep 30; true` prevents
    // POSIX `sh -c` single-command exec optimization that would drop `app-server` from argv).
    let mock_script = root.join("mock-codex-orphan.sh");
    fs::write(&mock_script, "#!/bin/sh\nsleep 30\ntrue\n").unwrap();
    fs::set_permissions(&mock_script, fs::Permissions::from_mode(0o755)).unwrap();

    let mut cmd = krill_proto::os::background_command(&mock_script);
    cmd.arg("app-server")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = crate::child::own_group(&mut cmd).spawn().unwrap();
    let pid = child.id();
    // Wait briefly for execve to settle argv before capturing start_us and reaping.
    let argv_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < argv_deadline {
        if crate::sys::process_args(pid).is_ok_and(|args| args.iter().any(|a| a == "app-server")) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let start_us = crate::sys::start_us(pid).unwrap_or(0);

    let pids_path = book.pids_path().unwrap();
    fs::create_dir_all(pids_path.parent().unwrap()).unwrap();
    let persisted = vec![PersistedStructuredPid {
        session_id: 77,
        provider: "codex".to_owned(),
        pid,
        start_us,
        started_at_ms: 1,
    }];
    fs::write(&pids_path, serde_json::to_vec_pretty(&persisted).unwrap()).unwrap();

    let reaped = book.reap_stale_orphans();
    if reaped.is_empty() {
        child.kill().ok();
    }
    let status = child.wait().unwrap();
    assert_eq!(reaped.len(), 1);
    assert_eq!(reaped[0].pid, pid);
    assert!(!status.success());
}

#[test]
fn structured_engine_wires_streaming_cache_and_idle_eviction() {
    let root = unique_temp_dir("engine");
    let _guard = TempDirGuard(root.clone());
    let engine = StructuredEngine::new(Some(root));

    let (to_mock_read, to_mock_write) = io::pipe().unwrap();
    let (from_mock_read, mut from_mock_write) = io::pipe().unwrap();

    let peer = thread::spawn(move || {
        let mut reader = BufReader::new(to_mock_read);
        while let Some(msg) = read_json_line(&mut reader) {
            if msg["type"] == "control_request" && msg["request"]["subtype"] == "initialize" {
                write_json_line(
                    &mut from_mock_write,
                    &json!({
                        "type": "control_response",
                        "response": {
                            "subtype": "success",
                            "request_id": msg["request_id"],
                            "response": {
                                "models": [{ "value": "claude-sonnet-4-6", "displayName": "Sonnet 4.6" }]
                            }
                        }
                    }),
                );
            } else if msg["type"] == "user" {
                write_json_line(
                    &mut from_mock_write,
                    &json!({
                        "type": "stream_event",
                        "event": {
                            "type": "content_block_delta",
                            "delta": { "type": "text_delta", "text": "streaming chunk" }
                        }
                    }),
                );
            }
        }
    });

    let sid = SessionId(401);
    let sink = engine.session_event_sink(sid, "claude".to_owned(), None);
    let cfg = StructuredLaunchConfig {
        session_id: sid,
        provider: "claude".to_owned(),
        permission: Permission::Yolo,
        ..StructuredLaunchConfig::default()
    };
    let driver = Arc::new(
        ClaudeStreamDriver::from_pipes(&cfg, from_mock_read, to_mock_write, 0, sink).unwrap(),
    );
    engine.attach_driver(sid, "claude", None, driver);

    // Model catalog cache populated from SessionInitialized
    let models = engine.cached_models("claude", None).unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "claude-sonnet-4-6");

    // StreamDelta updates engine.active_stream()
    engine.send_prompt(sid, "s-1", "hi", false).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(snap) = engine.active_stream(sid)
            && snap.text == "streaming chunk"
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for active_stream delta"
        );
        thread::sleep(Duration::from_millis(10));
    }

    // Active turn is NOT evicted by evict_idle
    assert!(engine.evict_idle(Duration::ZERO).is_empty());
    assert!(engine.has_live_session(sid));

    engine.shutdown_all(Duration::from_secs(1));
    assert!(!engine.has_live_session(sid));
    peer.join().unwrap();
}

#[test]
fn handoff_preserves_p0_anchors_prioritizes_p1_p2_and_restores_chronological_order() {
    let mut items = Vec::new();
    // P0: first user message
    items.push(ChatItem {
        kind: ChatItemKind::User,
        text: "FIRST_USER_ANCHOR: Build structured bot engine.".to_owned(),
        ..ChatItem::default()
    });
    // Synthetic divider that MUST be excluded
    items.push(ChatItem {
        kind: ChatItemKind::Assistant,
        tool_name: format!("{DIVIDER_TOOL_PREFIX}context_clear"),
        text: "Context cleared".to_owned(),
        ..ChatItem::default()
    });
    // Many older filler turns to exceed MAX_CONTEXT_CHARS (36,000)
    for i in 0..12 {
        items.push(ChatItem {
            kind: ChatItemKind::User,
            text: format!("OLD_USER_{i:02}: {}", "u".repeat(2_000)),
            ..ChatItem::default()
        });
        items.push(ChatItem {
            kind: ChatItemKind::Assistant,
            text: format!("OLD_ASSISTANT_{i:02}: {}", "a".repeat(2_000)),
            ..ChatItem::default()
        });
    }
    // Paired tool calls & results exceeding MAX_TOOL_CHARS (8,000)
    for i in 0..8 {
        items.push(ChatItem {
            kind: ChatItemKind::ToolCall,
            tool_name: "Bash".to_owned(),
            tool_id: format!("call_{i}"),
            text: format!("cmd_{i}: {}", "c".repeat(800)),
            ..ChatItem::default()
        });
        items.push(ChatItem {
            kind: ChatItemKind::ToolResult,
            tool_id: format!("call_{i}"),
            text: format!("out_{i}: {}", "o".repeat(1_800)),
            is_error: i == 7,
            ..ChatItem::default()
        });
    }
    // P0: latest user & latest assistant
    items.push(ChatItem {
        kind: ChatItemKind::User,
        text: "LATEST_USER_ANCHOR: Switch to Codex now.".to_owned(),
        ..ChatItem::default()
    });
    items.push(ChatItem {
        kind: ChatItemKind::Assistant,
        text: "LATEST_ASSISTANT_ANCHOR: Ready to hand off cleanly.".to_owned(),
        ..ChatItem::default()
    });

    let out = build_handoff_context(&HandoffInput {
        from_provider: "claude",
        to_provider: "codex",
        items: &items,
        cwd: Some("/workspace/krill"),
    })
    .expect("handoff should be produced");

    assert!(out.total_chars <= MAX_CONTEXT_CHARS);
    assert_eq!(out.total_chars, out.text.chars().count());
    assert!(out.omitted_entries > 0);
    assert!(
        out.text
            .contains("[Conversation context from previous agent (claude -> codex)")
    );
    assert!(!out.text.contains("Context cleared"));

    // All three P0 anchors MUST survive
    let p_first = out
        .text
        .find("FIRST_USER_ANCHOR")
        .expect("firstUser missing");
    let p_latest_u = out
        .text
        .find("LATEST_USER_ANCHOR")
        .expect("latestUser missing");
    let p_latest_a = out
        .text
        .find("LATEST_ASSISTANT_ANCHOR")
        .expect("latestAssistant missing");
    // Strict chronological order preserved
    assert!(p_first < p_latest_u && p_latest_u < p_latest_a);

    // Newest P1 message kept over oldest filler
    assert!(out.text.contains("OLD_ASSISTANT_11"));
    assert!(!out.text.contains("OLD_USER_00"));

    // Confirm prepend helper works cleanly
    let combined = prepend_handoff_to_prompt(&out.text, "Continue implementing tests");
    assert!(combined.ends_with("Continue implementing tests"));
}

#[test]
fn handoff_enforces_tool_budget_and_excludes_dividers() {
    // Divider-only chat returns None
    let only_dividers = vec![
        ChatItem {
            kind: ChatItemKind::Assistant,
            tool_name: format!("{DIVIDER_TOOL_PREFIX}context_clear"),
            text: "Cleared".to_owned(),
            ..ChatItem::default()
        },
        ChatItem {
            kind: ChatItemKind::Assistant,
            tool_name: format!("{DIVIDER_TOOL_PREFIX}harness_switch"),
            text: "Switched from Claude to Codex".to_owned(),
            ..ChatItem::default()
        },
    ];
    assert!(
        build_handoff_context(&HandoffInput {
            from_provider: "claude",
            to_provider: "codex",
            items: &only_dividers,
            cwd: None,
        })
        .is_none()
    );

    // Tool-heavy chat stays within MAX_TOOL_CHARS + framing
    let mut tool_items = vec![ChatItem {
        kind: ChatItemKind::User,
        text: "Run diagnostics".to_owned(),
        ..ChatItem::default()
    }];
    for i in 0..10 {
        tool_items.push(ChatItem {
            kind: ChatItemKind::ToolCall,
            tool_name: "Read".to_owned(),
            tool_id: format!("t-{i}"),
            file_path: format!("src/file_{i}.rs"),
            text: format!("read_{i}: {}", "x".repeat(900)),
            ..ChatItem::default()
        });
        tool_items.push(ChatItem {
            kind: ChatItemKind::ToolResult,
            tool_id: format!("t-{i}"),
            text: format!("body_{i}: {}", "y".repeat(1900)),
            ..ChatItem::default()
        });
    }
    let out = build_handoff_context(&HandoffInput {
        from_provider: "claude",
        to_provider: "codex",
        items: &tool_items,
        cwd: None,
    })
    .unwrap();
    // Newest tool t-9 must be included; oldest t-0 must be dropped due to MAX_TOOL_CHARS (8,000)
    assert!(out.text.contains("src/file_9.rs"));
    assert!(!out.text.contains("src/file_0.rs"));
    assert!(out.total_chars <= MAX_TOOL_CHARS + 1_000);
}

#[test]
fn handoff_korean_multibyte_middle_truncation_is_utf8_safe() {
    let korean = format!(
        "시작부분_한국어_컨텍스트_{}_끝부분_최종결과🚀",
        "가나다라마바사아자차카타파하".repeat(1_000)
    );
    let truncated = truncate_middle_chars(&korean, 400);
    assert_eq!(truncated.chars().count(), 400);
    assert!(truncated.starts_with("시작부분_한국어_컨텍스트_"));
    assert!(truncated.contains("...[truncated]..."));
    assert!(truncated.ends_with("_끝부분_최종결과🚀"));

    // Tiny caps never panic on multibyte chars
    assert_eq!(truncate_middle_chars("가나다라마바", 0), "");
    assert_eq!(truncate_middle_chars("가나다라마바", 2), "가나");
    assert_eq!(truncate_middle_chars("가나다라마바사아자", 5), "가...자");

    // Full handoff with oversized Korean message stays valid UTF-8 and within budget
    let items = vec![
        ChatItem {
            kind: ChatItemKind::User,
            text: korean.clone(),
            ..ChatItem::default()
        },
        ChatItem {
            kind: ChatItemKind::Assistant,
            text: korean,
            ..ChatItem::default()
        },
    ];
    let out = build_handoff_context(&HandoffInput {
        from_provider: "claude",
        to_provider: "codex",
        items: &items,
        cwd: Some("/경로/크릴"),
    })
    .unwrap();
    assert!(out.total_chars <= MAX_CONTEXT_CHARS);
    assert!(out.text.contains("시작부분_한국어_컨텍스트_"));
    assert!(out.text.contains("_끝부분_최종결과🚀"));
}

#[test]
fn claude_session_state_changed_idle_completes_turn_without_result_frame() {
    let (to_mock_read, to_mock_write) = io::pipe().unwrap();
    let (from_mock_read, mut from_mock_write) = io::pipe().unwrap();

    let peer = thread::spawn(move || {
        let mut reader = BufReader::new(to_mock_read);
        while let Some(msg) = read_json_line(&mut reader) {
            if msg["type"] == "control_request" && msg["request"]["subtype"] == "initialize" {
                write_json_line(
                    &mut from_mock_write,
                    &json!({
                        "type": "control_response",
                        "response": { "subtype": "success", "request_id": msg["request_id"], "response": {} }
                    }),
                );
            } else if msg["type"] == "user" {
                write_json_line(
                    &mut from_mock_write,
                    &json!({
                        "type": "system",
                        "subtype": "session_state_changed",
                        "state": "idle",
                        "uuid": "idle-leaf-99"
                    }),
                );
            }
        }
    });

    let (sink, rx) = collect_events_sink();
    let cfg = StructuredLaunchConfig {
        session_id: SessionId(205),
        provider: "claude".to_owned(),
        permission: Permission::Yolo,
        ..StructuredLaunchConfig::default()
    };
    let driver =
        ClaudeStreamDriver::from_pipes(&cfg, from_mock_read, to_mock_write, 1005, sink).unwrap();
    driver.send_prompt("turn-idle-only", "ping", false).unwrap();

    let finished = recv_matching(&rx, Duration::from_secs(2), |ev| {
        matches!(ev, StructuredEvent::TurnFinished { .. })
    });
    assert!(matches!(
        finished,
        StructuredEvent::TurnFinished {
            turn_id,
            is_error: false,
            leaf_uuid: Some(leaf),
            ..
        } if turn_id == "turn-idle-only" && leaf == "idle-leaf-99"
    ));
    assert!(driver.is_idle());

    driver.shutdown(Duration::from_secs(1));
    peer.join().unwrap();
}

#[cfg(unix)]
#[test]
fn structured_engine_spawns_real_mock_claude_and_codex_processes_and_tracks_pids() {
    use std::os::unix::fs::PermissionsExt as _;

    let root = unique_temp_dir("real-spawn");
    let _guard = TempDirGuard(root.clone());
    let bin_dir = root.join("bin");
    fs::create_dir_all(&bin_dir).unwrap();

    let mock_claude = bin_dir.join("claude");
    fs::write(
        &mock_claude,
        concat!(
            "#!/bin/sh\n",
            "set -eu\n",
            "if [ \"${CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS:-}\" != \"1\" ]; then exit 21; fi\n",
            "if [ \"${CLAUDE_CODE_ENABLE_BG_SHELL_PRESSURE_REAP:-}\" != \"1\" ]; then exit 22; fi\n",
            "while IFS= read -r line; do\n",
            "  case \"$line\" in\n",
            "    *'\"subtype\":\"initialize\"'*)\n",
            "      req_id=$(printf '%s' \"$line\" | sed -n 's/.*\"request_id\":\"\\([^\"]*\\)\".*/\\1/p')\n",
            "      printf '{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"%s\",\"response\":{\"session_id\":\"aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee\"}}}\\n' \"$req_id\"\n",
            "      ;;\n",
            "  esac\n",
            "done\n",
        ),
    )
    .unwrap();
    fs::set_permissions(&mock_claude, fs::Permissions::from_mode(0o755)).unwrap();

    let mock_codex = bin_dir.join("codex");
    fs::write(
        &mock_codex,
        concat!(
            "#!/bin/sh\n",
            "set -eu\n",
            "if [ \"${1:-}\" != \"app-server\" ]; then exit 31; fi\n",
            "while IFS= read -r line; do\n",
            "  case \"$line\" in\n",
            "    *'\"method\":\"initialize\"'*)\n",
            "      req_id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9]*\\).*/\\1/p')\n",
            "      printf '{\"id\":%s,\"result\":{\"capabilities\":{\"experimentalApi\":true}}}\\n' \"$req_id\"\n",
            "      ;;\n",
            "    *'\"method\":\"thread/start\"'*)\n",
            "      req_id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9]*\\).*/\\1/p')\n",
            "      printf '{\"id\":%s,\"result\":{\"thread\":{\"id\":\"thr_real_spawn\"}}}\\n' \"$req_id\"\n",
            "      ;;\n",
            "    *'\"method\":\"model/list\"'*)\n",
            "      req_id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9]*\\).*/\\1/p')\n",
            "      printf '{\"id\":%s,\"result\":{\"data\":[]}}\\n' \"$req_id\"\n",
            "      ;;\n",
            "  esac\n",
            "done\n",
        ),
    )
    .unwrap();
    fs::set_permissions(&mock_codex, fs::Permissions::from_mode(0o755)).unwrap();

    let engine = StructuredEngine::new(Some(root.clone()));

    let claude_drv = engine
        .start_session(&StructuredLaunchConfig {
            session_id: SessionId(501),
            provider: "claude".to_owned(),
            binary: Some(mock_claude),
            cwd: root.clone(),
            permission: Permission::Yolo,
            initialize_timeout: Some(Duration::from_secs(5)),
            ..StructuredLaunchConfig::default()
        })
        .expect("spawn mock claude");
    assert_ne!(claude_drv.pid(), 0);
    assert_eq!(
        claude_drv.native_session_id().as_deref(),
        Some("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee")
    );

    let codex_drv = engine
        .start_session(&StructuredLaunchConfig {
            session_id: SessionId(502),
            provider: "codex".to_owned(),
            binary: Some(mock_codex),
            cwd: root.clone(),
            permission: Permission::Yolo,
            initialize_timeout: Some(Duration::from_secs(5)),
            ..StructuredLaunchConfig::default()
        })
        .expect("spawn mock codex");
    assert_ne!(codex_drv.pid(), 0);
    assert_eq!(
        codex_drv.native_session_id().as_deref(),
        Some("thr_real_spawn")
    );

    // Both live PIDs must be persisted in structured-pids.json.
    assert_eq!(engine.pid_book().snapshot().len(), 2);
    assert!(engine.pid_book().pids_path().unwrap().is_file());

    engine.shutdown_all(Duration::from_secs(2));
    assert!(engine.pid_book().snapshot().is_empty());
    assert!(!engine.pid_book().pids_path().unwrap().exists());
}

#[test]
fn claude_multiblock_keys_rate_limit_filter_yolo_flag_and_error_after_idle() {
    // 1. `build_claude_launch_args` must always include `--allow-dangerously-skip-permissions`.
    let launch_cfg = StructuredLaunchConfig {
        session_id: SessionId(601),
        provider: "claude".to_owned(),
        permission: Permission::Manual,
        account_home: Some(PathBuf::from("/tmp/claude-acct-isolated")),
        ..StructuredLaunchConfig::default()
    };
    let args = build_claude_launch_args(&launch_cfg, "11111111-2222-4333-8444-555555555555", false);
    assert!(
        args.iter()
            .any(|a| a == "--allow-dangerously-skip-permissions"),
        "missing --allow-dangerously-skip-permissions in {args:?}"
    );

    let (to_mock_read, to_mock_write) = io::pipe().unwrap();
    let (from_mock_read, mut from_mock_write) = io::pipe().unwrap();
    let (perm_reply_tx, perm_reply_rx) = mpsc::channel();

    let peer = thread::spawn(move || {
        let mut reader = BufReader::new(to_mock_read);
        let mut reject_first_perm = true;
        while let Some(msg) = read_json_line(&mut reader) {
            let mtype = msg.get("type").and_then(Value::as_str).unwrap_or("");
            if mtype == "control_request" {
                let req_id = msg["request_id"].as_str().unwrap_or("");
                let subtype = msg["request"]["subtype"].as_str().unwrap_or("");
                match subtype {
                    "initialize" => {
                        write_json_line(
                            &mut from_mock_write,
                            &json!({
                                "type": "control_response",
                                "response": {
                                    "subtype": "success",
                                    "request_id": req_id,
                                    "response": { "session_id": "11111111-2222-4333-8444-555555555555" }
                                }
                            }),
                        );
                    }
                    "set_permission_mode" => {
                        if reject_first_perm {
                            reject_first_perm = false;
                            write_json_line(
                                &mut from_mock_write,
                                &json!({
                                    "type": "control_response",
                                    "response": {
                                        "subtype": "error",
                                        "request_id": req_id,
                                        "error": "bypass_not_launched"
                                    }
                                }),
                            );
                        } else {
                            write_json_line(
                                &mut from_mock_write,
                                &json!({
                                    "type": "control_response",
                                    "response": {
                                        "subtype": "success",
                                        "request_id": req_id,
                                        "response": {}
                                    }
                                }),
                            );
                        }
                    }
                    _ => {}
                }
            } else if mtype == "user" {
                let uuid = msg["uuid"].as_str().unwrap_or("sub");
                // Send an inbound `can_use_tool` after rejected `set_permission_mode(Yolo)` to
                // verify `auto_approve` stayed false!
                write_json_line(
                    &mut from_mock_write,
                    &json!({
                        "type": "control_request",
                        "request_id": "perm-after-reject",
                        "request": {
                            "subtype": "can_use_tool",
                            "tool_name": "Bash",
                            "input": { "command": "ls" }
                        }
                    }),
                );
                // 3 separate assistant frames sharing the SAME `message.id` with distinct outer
                // `uuid`s (exact real `claude 2.1.357` stream-json shape).
                write_json_line(
                    &mut from_mock_write,
                    &json!({
                        "type": "assistant",
                        "uuid": "frame-uuid-think",
                        "message": {
                            "id": "msg_shared_01",
                            "content": [{ "type": "thinking", "thinking": "step 1" }]
                        }
                    }),
                );
                write_json_line(
                    &mut from_mock_write,
                    &json!({
                        "type": "assistant",
                        "uuid": "frame-uuid-tool",
                        "message": {
                            "id": "msg_shared_01",
                            "content": [{ "type": "tool_use", "id": "toolu_xyz", "name": "Read", "input": { "file_path": "a.rs" } }]
                        }
                    }),
                );
                write_json_line(
                    &mut from_mock_write,
                    &json!({
                        "type": "assistant",
                        "uuid": "frame-uuid-text",
                        "message": {
                            "id": "msg_shared_01",
                            "content": [{ "type": "text", "text": "final answer" }]
                        }
                    }),
                );
                // Normal turn `rate_limit_event` with status `"allowed"` & `"allowed_warning"`
                // must NOT emit `RateLimited`, whereas `"rejected"` MUST emit `RateLimited`.
                write_json_line(
                    &mut from_mock_write,
                    &json!({
                        "type": "rate_limit_event",
                        "rate_limit_info": { "status": "allowed", "resetsAt": 1_800_000_000_u64 }
                    }),
                );
                write_json_line(
                    &mut from_mock_write,
                    &json!({
                        "type": "rate_limit_event",
                        "rate_limit_info": { "status": "allowed_warning", "resetsAt": 1_800_000_000_u64 }
                    }),
                );
                write_json_line(
                    &mut from_mock_write,
                    &json!({
                        "type": "rate_limit_event",
                        "rate_limit_info": { "status": "rejected", "resetsAt": 1_800_000_999_u64, "message": "quota exceeded" }
                    }),
                );
                // `session_state_changed: idle` arrives BEFORE `result { is_error: true }`!
                write_json_line(
                    &mut from_mock_write,
                    &json!({
                        "type": "system",
                        "subtype": "session_state_changed",
                        "state": "idle"
                    }),
                );
                write_json_line(
                    &mut from_mock_write,
                    &json!({
                        "type": "result",
                        "subtype": "error_during_execution",
                        "is_error": true,
                        "user_message_uuid": uuid,
                        "errors": ["tool execution exploded"]
                    }),
                );
            } else if mtype == "control_response" {
                perm_reply_tx.send(msg).ok();
            }
        }
    });

    let (sink, rx) = collect_events_sink();
    let driver =
        ClaudeStreamDriver::from_pipes(&launch_cfg, from_mock_read, to_mock_write, 6001, sink)
            .unwrap();

    // `SessionInitialized` must carry `account_home`.
    let init = recv_matching(&rx, Duration::from_secs(2), |ev| {
        matches!(ev, StructuredEvent::SessionInitialized { .. })
    });
    assert!(matches!(
        init,
        StructuredEvent::SessionInitialized { account_home: Some(ref p), .. }
            if p == Path::new("/tmp/claude-acct-isolated")
    ));

    // Rejected `set_permission_mode(Yolo)` must return Err and NOT flip `auto_approve`.
    assert!(driver.set_permission_mode(Permission::Yolo).is_err());

    driver.send_prompt("sub-601", "hello", false).unwrap();

    // Must receive `PermissionRequested` (proving rejected Yolo did NOT flip `auto_approve`!).
    let perm = recv_matching(&rx, Duration::from_secs(2), |ev| {
        matches!(ev, StructuredEvent::PermissionRequested { .. })
    });
    assert!(matches!(
        perm,
        StructuredEvent::PermissionRequested { req, .. } if req.request_id == "perm-after-reject"
    ));
    driver
        .respond_prompt("perm-after-reject", true, None, &[])
        .unwrap();
    let _ = perm_reply_rx.recv_timeout(Duration::from_secs(2)).unwrap();

    let mut events = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if let Ok(ev) = rx.recv_timeout(Duration::from_millis(80)) {
            let got_err_finish = matches!(ev, StructuredEvent::TurnFinished { is_error: true, .. });
            events.push(ev);
            if got_err_finish {
                break;
            }
        }
    }

    // All 3 assistant frames must have distinct non-colliding item keys!
    let item_keys: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            StructuredEvent::ItemCommitted { item_key, .. } => Some(item_key.clone()),
            _ => None,
        })
        .collect();
    assert!(
        item_keys.contains(&"block:frame-uuid-think:0".to_owned()),
        "missing thinking key in {item_keys:?}"
    );
    assert!(
        item_keys.contains(&"tool_use:toolu_xyz".to_owned()),
        "missing tool_use key in {item_keys:?}"
    );
    assert!(
        item_keys.contains(&"block:frame-uuid-text:0".to_owned()),
        "missing text key in {item_keys:?}"
    );

    // Exactly ONE `RateLimited` event (from `"rejected"` only; `"allowed"` & `"allowed_warning"` ignored).
    let rate_limits: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            StructuredEvent::RateLimited {
                reset_at_secs,
                message,
                ..
            } => Some((*reset_at_secs, message.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        rate_limits,
        vec![(Some(1_800_000_999), "quota exceeded".to_owned())]
    );

    // Trailing `result { is_error: true }` MUST still emit `TurnFinished { is_error: true }` even
    // though `session_state_changed: idle` arrived first!
    assert!(events.iter().any(|e| matches!(
        e,
        StructuredEvent::TurnFinished {
            is_error: true,
            error_text: Some(msg),
            ..
        } if msg.contains("tool execution exploded")
    )));

    // Second `set_permission_mode(Yolo)` succeeds.
    assert!(driver.set_permission_mode(Permission::Yolo).is_ok());

    driver.shutdown(Duration::from_secs(1));
    peer.join().unwrap();
}

#[test]
fn codex_v0177_sandbox_policy_model_list_prompt_schemas_and_rate_limit_filter() {
    let (to_mock_read, to_mock_write) = io::pipe().unwrap();
    let (from_mock_read, mut from_mock_write) = io::pipe().unwrap();

    let captured_turn_start = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured_turn_start_clone = Arc::clone(&captured_turn_start);
    let captured_replies = Arc::new(Mutex::new(HashMap::<String, Value>::new()));
    let captured_replies_clone = Arc::clone(&captured_replies);

    let peer = thread::spawn(move || {
        let mut reader = BufReader::new(to_mock_read);
        while let Some(msg) = read_json_line(&mut reader) {
            if let Some(method) = msg.get("method").and_then(Value::as_str) {
                let id = msg.get("id").cloned();
                match method {
                    "initialize" => {
                        // Real Codex 0.177.3 returns no models in `initialize`.
                        write_json_line(
                            &mut from_mock_write,
                            &json!({
                                "id": id,
                                "result": { "codexHome": "/tmp/codex", "userAgent": "codex/0.177.3" }
                            }),
                        );
                    }
                    "thread/start" => {
                        write_json_line(
                            &mut from_mock_write,
                            &json!({ "id": id, "result": { "thread": { "id": "thr_v0177" } } }),
                        );
                    }
                    "model/list" => {
                        write_json_line(
                            &mut from_mock_write,
                            &json!({
                                "id": id,
                                "result": {
                                    "data": [{
                                        "id": "gpt-5.4",
                                        "displayName": "GPT-5.4",
                                        "supportedReasoningEfforts": [
                                            { "reasoningEffort": "medium", "description": "Balanced" },
                                            { "reasoningEffort": "high", "description": "Deep" }
                                        ]
                                    }]
                                }
                            }),
                        );
                    }
                    "turn/start" => {
                        captured_turn_start_clone
                            .lock()
                            .unwrap()
                            .push(msg["params"].clone());
                        write_json_line(
                            &mut from_mock_write,
                            &json!({ "id": id, "result": { "turn": { "id": "t-1" } } }),
                        );
                        // Routine rolling rateLimits snapshot (`usedPercent: 35`) must NOT emit RateLimited.
                        write_json_line(
                            &mut from_mock_write,
                            &json!({
                                "method": "account/rateLimits/updated",
                                "params": {
                                    "rateLimits": {
                                        "primary": { "usedPercent": 35, "resetsAt": 1_900_000_000_u64 }
                                    }
                                }
                            }),
                        );
                        // Exhausted rateLimits snapshot (`usedPercent: 100`) MUST emit RateLimited.
                        write_json_line(
                            &mut from_mock_write,
                            &json!({
                                "method": "account/rateLimits/updated",
                                "params": {
                                    "rateLimits": {
                                        "primary": { "usedPercent": 100, "resetsAt": 1_900_000_555_u64 }
                                    }
                                }
                            }),
                        );
                        // 1. `item/tool/requestUserInput`
                        write_json_line(
                            &mut from_mock_write,
                            &json!({
                                "id": "q-1",
                                "method": "item/tool/requestUserInput",
                                "params": {
                                    "threadId": "thr_v0177",
                                    "turnId": "t-1",
                                    "itemId": "item-q1",
                                    "isBlocking": true,
                                    "questions": [{
                                        "id": "env_choice",
                                        "header": "Target Env",
                                        "question": "Which environment?",
                                        "options": [
                                            { "label": "staging", "description": "Safe" },
                                            { "label": "prod", "description": "Live" }
                                        ]
                                    }]
                                }
                            }),
                        );
                        // 2. `mcpServer/elicitation/request`
                        write_json_line(
                            &mut from_mock_write,
                            &json!({
                                "id": "el-1",
                                "method": "mcpServer/elicitation/request",
                                "params": {
                                    "serverName": "linear",
                                    "threadId": "thr_v0177",
                                    "mode": "form",
                                    "message": "Enter project key",
                                    "requestedSchema": {
                                        "type": "object",
                                        "properties": { "project": { "type": "string" } }
                                    }
                                }
                            }),
                        );
                        // 3. `item/permissions/requestApproval`
                        write_json_line(
                            &mut from_mock_write,
                            &json!({
                                "id": "perm-1",
                                "method": "item/permissions/requestApproval",
                                "params": {
                                    "cwd": "/tmp",
                                    "itemId": "item-p1",
                                    "threadId": "thr_v0177",
                                    "turnId": "t-1",
                                    "startedAtMs": 1_000,
                                    "reason": "Need network access",
                                    "permissions": { "network": { "enabled": true } }
                                }
                            }),
                        );
                        // 4. Legacy `execCommandApproval`
                        write_json_line(
                            &mut from_mock_write,
                            &json!({
                                "id": "exec-1",
                                "method": "execCommandApproval",
                                "params": {
                                    "callId": "call-1",
                                    "conversationId": "thr_v0177",
                                    "cwd": "/tmp",
                                    "command": ["rm", "-rf", "/tmp/x"],
                                    "parsedCmd": []
                                }
                            }),
                        );
                    }
                    _ => {}
                }
            } else if let Some(id_val) = msg.get("id") {
                let key = id_val
                    .as_str()
                    .map_or_else(|| id_val.to_string(), str::to_owned);
                captured_replies_clone
                    .lock()
                    .unwrap()
                    .insert(key, msg["result"].clone());
            }
        }
    });

    let (sink, rx) = collect_events_sink();
    let cfg = StructuredLaunchConfig {
        session_id: SessionId(602),
        provider: "codex".to_owned(),
        permission: Permission::Manual,
        account_home: Some(PathBuf::from("/tmp/codex-acct-1")),
        control_timeout: Some(Duration::from_secs(5)),
        initialize_timeout: Some(Duration::from_secs(5)),
        ..StructuredLaunchConfig::default()
    };
    let driver =
        CodexAppServerDriver::from_pipes(&cfg, from_mock_read, to_mock_write, 6002, sink).unwrap();

    // `SessionInitialized` must have populated live models via best-effort `model/list` AND `account_home`!
    let init = recv_matching(&rx, Duration::from_secs(2), |ev| {
        matches!(ev, StructuredEvent::SessionInitialized { .. })
    });
    match init {
        StructuredEvent::SessionInitialized {
            models,
            account_home,
            ..
        } => {
            assert_eq!(models.len(), 1);
            assert_eq!(models[0].id, "gpt-5.4");
            assert_eq!(models[0].supported_effort_levels, vec!["medium", "high"]);
            assert_eq!(account_home, Some(PathBuf::from("/tmp/codex-acct-1")));
        }
        other => panic!("expected SessionInitialized, got {other:?}"),
    }

    // Switch permission to Yolo -> `turn/start` must emit tagged `"sandboxPolicy"` object, NOT `"sandbox"` string!
    driver.set_permission_mode(Permission::Yolo).unwrap();
    // Switch back to Manual so interactive approval cards are emitted for the 4 prompts.
    driver.set_permission_mode(Permission::Manual).unwrap();
    driver.send_prompt("sub-602", "go", false).unwrap();

    let params = captured_turn_start.lock().unwrap()[0].clone();
    assert!(
        params.get("sandbox").is_none(),
        "turn/start must NOT emit legacy string `sandbox`: {params}"
    );
    assert_eq!(params["sandboxPolicy"], json!({ "type": "workspaceWrite" }));

    // Collect the 1 exhausted rate limit + 4 prompt requests.
    let mut prompts = HashMap::new();
    let mut rate_limits = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(2);
    while prompts.len() < 4 && Instant::now() < deadline {
        if let Ok(ev) = rx.recv_timeout(Duration::from_millis(100)) {
            match ev {
                StructuredEvent::PermissionRequested { req, .. } => {
                    prompts.insert(req.request_id.clone(), req);
                }
                StructuredEvent::RateLimited { reset_at_secs, .. } => {
                    rate_limits.push(reset_at_secs);
                }
                _ => {}
            }
        }
    }
    assert_eq!(
        rate_limits,
        vec![Some(1_900_000_555)],
        "only exhausted usedPercent>=100 snapshot must emit RateLimited"
    );

    // Verify parsed prompt cards!
    let q1 = prompts.get("q-1").expect("requestUserInput card");
    assert_eq!(q1.title, "Target Env");
    assert_eq!(q1.text, "Which environment?");
    assert_eq!(q1.options.len(), 2);
    assert_eq!(q1.options[0].label, "staging");

    let el1 = prompts.get("el-1").expect("elicitation card");
    assert_eq!(el1.title, "Input from linear");
    assert_eq!(el1.text, "Enter project key");

    let perm1 = prompts.get("perm-1").expect("permissions card");
    assert_eq!(perm1.tool_name, "Permissions");
    assert_eq!(perm1.text, "Need network access");

    let exec1 = prompts.get("exec-1").expect("execCommandApproval card");
    assert_eq!(exec1.text, "rm -rf /tmp/x");

    // Respond to all 4 prompts and verify exact Codex 0.177.3 response schemas!
    driver
        .respond_prompt("q-1", true, None, &["staging".to_owned()])
        .unwrap();
    driver
        .respond_prompt("el-1", true, Some("OWE"), &[])
        .unwrap();
    driver.respond_prompt("perm-1", true, None, &[]).unwrap();
    driver
        .respond_prompt("exec-1", false, Some("too risky"), &[])
        .unwrap();

    let reply_deadline = Instant::now() + Duration::from_secs(2);
    while captured_replies.lock().unwrap().len() < 4 && Instant::now() < reply_deadline {
        thread::sleep(Duration::from_millis(10));
    }
    let replies = captured_replies.lock().unwrap().clone();
    assert_eq!(
        replies["q-1"],
        json!({ "answers": { "env_choice": { "answers": ["staging"] } } })
    );
    assert_eq!(
        replies["el-1"],
        json!({ "action": "accept", "content": { "project": "OWE" } })
    );
    assert_eq!(
        replies["perm-1"],
        json!({ "permissions": { "network": { "enabled": true } }, "scope": "turn" })
    );
    assert_eq!(
        replies["exec-1"],
        json!({ "decision": { "denied": { "rejection": "too risky" } } })
    );

    driver.shutdown(Duration::from_secs(1));
    peer.join().unwrap();
}

#[test]
fn displaced_structured_driver_exited_does_not_remove_new_live_driver() {
    struct DummyDriver {
        pid: u32,
        shutdown_called: AtomicBool,
    }
    impl StructuredDriver for DummyDriver {
        fn provider(&self) -> &'static str {
            "claude"
        }
        fn pid(&self) -> u32 {
            self.pid
        }
        fn is_idle(&self) -> bool {
            true
        }
        fn send_prompt(&self, _: &str, _: &str, _: bool) -> io::Result<StructuredSendOutcome> {
            Ok(StructuredSendOutcome::Accepted {
                turn_id: None,
                steered: false,
            })
        }
        fn set_model(&self, m: &str) -> io::Result<LiveOptionApply> {
            Ok(LiveOptionApply::Applied {
                model: Some(m.to_owned()),
                effort: None,
            })
        }
        fn set_effort(&self, e: &str) -> io::Result<LiveOptionApply> {
            Ok(LiveOptionApply::Applied {
                model: None,
                effort: Some(e.to_owned()),
            })
        }
        fn set_permission_mode(&self, _: Permission) -> io::Result<()> {
            Ok(())
        }
        fn respond_prompt(
            &self,
            _: &str,
            _: bool,
            _: Option<&str>,
            _: &[String],
        ) -> io::Result<()> {
            Ok(())
        }
        fn interrupt(&self) -> io::Result<()> {
            Ok(())
        }
        fn shutdown(&self, _: Duration) {
            self.shutdown_called.store(true, Ordering::Relaxed);
        }
    }

    let root = unique_temp_dir("displaced-driver");
    let _guard = TempDirGuard(root.clone());
    let engine = StructuredEngine::new(Some(root));
    let forwarded = Arc::new(Mutex::new(Vec::<StructuredEvent>::new()));
    let forwarded_clone = Arc::clone(&forwarded);
    engine.set_event_sink(Arc::new(move |ev| {
        forwarded_clone.lock().unwrap().push(ev);
    }));

    let sid = SessionId(707);
    let old_id = engine.allocate_driver_id();
    let old_sink = engine.session_event_sink_for_driver(sid, old_id, "claude".to_owned(), None);
    let old_drv = Arc::new(DummyDriver {
        pid: 1111,
        shutdown_called: AtomicBool::new(false),
    });
    engine.attach_driver_with_id(sid, old_id, "claude", None, Arc::clone(&old_drv) as _);

    let new_id = engine.allocate_driver_id();
    let new_sink = engine.session_event_sink_for_driver(sid, new_id, "claude".to_owned(), None);
    let new_drv = Arc::new(DummyDriver {
        pid: 2222,
        shutdown_called: AtomicBool::new(false),
    });
    engine.attach_driver_with_id(sid, new_id, "claude", None, Arc::clone(&new_drv) as _);
    assert!(old_drv.shutdown_called.load(Ordering::Relaxed));

    // Displaced old driver's stdout thread now emits `Exited`: MUST be completely ignored!
    old_sink(StructuredEvent::Exited {
        session_id: sid,
        exit_code: Some(0),
        unexpected: false,
    });
    assert!(
        engine.has_live_session(sid),
        "displaced driver Exited must NOT remove the replacement live driver"
    );
    assert_eq!(engine.driver(sid).map(|d| d.pid()), Some(2222));
    assert_eq!(
        engine
            .pid_book()
            .snapshot()
            .into_iter()
            .find(|p| p.session_id == sid.0)
            .map(|p| p.pid),
        Some(2222)
    );
    assert!(
        forwarded.lock().unwrap().is_empty(),
        "stale driver Exited must NOT forward to downstream event_sink"
    );

    // Current driver's own `Exited` IS honored normally.
    new_sink(StructuredEvent::Exited {
        session_id: sid,
        exit_code: Some(0),
        unexpected: false,
    });
    assert!(!engine.has_live_session(sid));
    assert_eq!(forwarded.lock().unwrap().len(), 1);
}
