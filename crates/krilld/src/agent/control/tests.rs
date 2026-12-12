use super::*;
use std::os::unix::fs::PermissionsExt as _;

use krill_proto::agent::rules::{PUBLIC_KEY_FILE_NAME, RULES_FILE_NAME};
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair as _};

#[test]
fn forgotten_session_drops_its_rate_limit_mark() {
    let control = Control::new(None);
    control.mark_rate_limited(SessionId(5));
    control.forget(SessionId(5));
    assert!(!control.is_rate_limited(SessionId(5)));
}

#[test]
fn startup_sweep_prunes_only_expired_orphan_launches() {
    use std::time::{Duration, SystemTime};

    let dir = std::env::temp_dir().join(format!("launch-sweep-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    let control = Control::new(Some(&dir));
    control.sweep(&[], SystemTime::now()).unwrap();
    assert!(!dir.exists());
    let launch = AgentLaunch {
        profile: "codex".into(),
        permission: Permission::Manual,
    };
    for id in 1..=6 {
        control.remember(SessionId(id), &launch).unwrap();
    }
    fs::create_dir_all(dir.join("sessions/2.noindex")).unwrap();
    fs::create_dir_all(dir.join("hibernated")).unwrap();
    fs::write(dir.join("hibernated/3"), b"resume").unwrap();
    fs::write(dir.join("agent-launches/notes.json"), b"unrelated").unwrap();
    let later = SystemTime::now() + Duration::from_hours(8 * 24);
    let recent = later - Duration::from_secs(60);
    fs::File::options()
        .write(true)
        .open(control.launch_path(SessionId(4)).unwrap())
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(recent))
        .unwrap();
    fs::File::options()
        .write(true)
        .open(control.launch_path(SessionId(6)).unwrap())
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(later + Duration::from_secs(60)))
        .unwrap();
    control.sweep(&[SessionId(1)], later).unwrap();
    for id in [1, 2, 3, 4, 6] {
        assert!(control.has(SessionId(id)), "lost recoverable launch {id}");
    }
    assert!(!control.has(SessionId(5)), "expired orphan was retained");
    assert!(dir.join("agent-launches/notes.json").is_file());
    // Once the cold history is collected, its launch is an orphan too.
    fs::remove_dir_all(dir.join("sessions/2.noindex")).unwrap();
    control.sweep(&[SessionId(1)], later).unwrap();
    assert!(!control.has(SessionId(2)));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn switch_identity_merge_keeps_late_hook_and_source_account_across_restart() {
    let dir = std::env::temp_dir().join(format!("switch-identity-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    let c = Control::new(Some(&dir));
    let session = SessionId(1);
    let mut discovered = StoredLaunch {
        profile: "codex".into(),
        permission: Permission::Manual,
        session_id: Some("exact".into()),
        transcript_path: Some("/tmp/exact.jsonl".into()),
        cwd: b"/project".to_vec(),
        hibernation_blocked: true,
        account: Some(LaunchAccount {
            id: "source".into(),
            env_key: "CODEX_HOME".into(),
            dir: "/source".into(),
        }),
        bot_instructions: None,
        launched_at: None,
    };
    let first = c.bind_switch_identity(session, &discovered).unwrap();
    assert_eq!(first, discovered);
    c.record_hook_session(session, br#"{"hook_event_name":"SessionStart","source":"clear","session_id":"rotated","transcript_path":"/tmp/rotated.jsonl"}"#);
    let current = c.stored(session).unwrap().unwrap();
    assert_eq!(current.session_id.as_deref(), Some("rotated"));
    assert!(c.bind_switch_identity(session, &discovered).is_err());
    assert_eq!(c.stored(session).unwrap().unwrap(), current);
    discovered.session_id = Some("rotated".into());
    let merged = c.bind_switch_identity(session, &discovered).unwrap();
    assert_eq!(
        merged.transcript_path.as_deref(),
        Some("/tmp/rotated.jsonl")
    );
    assert_eq!(
        Control::new(Some(&dir)).stored(session).unwrap().unwrap(),
        merged
    );
    let agy_session = SessionId(2);
    let db_path = Path::new("/tmp/profile/.gemini/antigravity-cli/conversations/conv-1.db");
    let jsonl_path = Path::new(
        "/tmp/profile/.gemini/antigravity-cli/brain/conv-1/.system_generated/logs/transcript.jsonl",
    );
    assert!(valid_transcript_path(db_path.to_str().unwrap()));
    assert!(!valid_transcript_path("/tmp/other/conv-1.db"));
    c.remember_session(
        agy_session,
        &AgentLaunch {
            profile: "agy".into(),
            permission: Permission::Yolo,
        },
        None,
        b"/project".to_vec(),
        None,
    )
    .unwrap();
    c.bind_discovered_session(agy_session, "conv-1", Some(db_path));
    assert_eq!(
        c.stored(agy_session)
            .unwrap()
            .unwrap()
            .transcript_path
            .as_deref(),
        db_path.to_str()
    );
    c.bind_discovered_session(agy_session, "conv-1", Some(jsonl_path));
    assert_eq!(
        c.stored(agy_session)
            .unwrap()
            .unwrap()
            .transcript_path
            .as_deref(),
        jsonl_path.to_str()
    );
    let full_jsonl_path = Path::new(
        "/tmp/profile/.gemini/antigravity-cli/brain/conv-1/.system_generated/logs/transcript_full.jsonl",
    );
    c.bind_discovered_session(agy_session, "conv-1", Some(full_jsonl_path));
    assert_eq!(
        c.stored(agy_session)
            .unwrap()
            .unwrap()
            .transcript_path
            .as_deref(),
        full_jsonl_path.to_str()
    );
    fs::remove_dir_all(dir).unwrap();
}

/// 테스트용 서명 키와 서명 규칙 파일 바이트. 외부 서버 호출 없이 로컬에서 만든다.
fn fresh_key() -> Ed25519KeyPair {
    Ed25519KeyPair::from_pkcs8(
        Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
            .unwrap()
            .as_ref(),
    )
    .unwrap()
}
fn sign_bytes(key: &Ed25519KeyPair, payload: &str) -> (String, Vec<u8>) {
    use std::fmt::Write as _;
    let public: [u8; 32] = <[u8; 32]>::try_from(key.public_key().as_ref()).unwrap();
    let signature: [u8; 64] = <[u8; 64]>::try_from(key.sign(payload.as_bytes()).as_ref()).unwrap();
    let hex: String = public.iter().fold(String::new(), |mut s, b| {
        write!(s, "{b:02x}").unwrap();
        s
    });
    let bytes = krill_proto::agent::rules::pack(payload.as_bytes(), &signature).unwrap();
    (hex, bytes)
}

fn signed_fixture(payload: &str) -> (String, Vec<u8>) {
    sign_bytes(&fresh_key(), payload)
}

fn write_signed(dir: &std::path::Path, payload: &str) -> String {
    let (hex, bytes) = signed_fixture(payload);
    fs::write(dir.join(PUBLIC_KEY_FILE_NAME), format!("{hex}\n")).unwrap();
    fs::write(dir.join(RULES_FILE_NAME), &bytes).unwrap();
    hex
}

const SIGNED_PAYLOAD: &str = r#"
version = 1
permission = "yolo"

[screen]
blocked_phrases = ["trust this folder", "새 승인 문구"]

[agent.aider]
name = "Aider"
launch = ["aider"]
"#;

/// 서명 규칙이 재시작 없이 반영되고, 서명 파일의 전역 권한은 무시된다.
#[test]
fn signed_rules_apply_without_restart_and_ignore_permission() {
    let dir = std::env::temp_dir().join(format!("mk091-signed-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(FILE_NAME), "permission = 'manual'\n").unwrap();
    let c = Control::new(Some(&dir));
    assert!(!c.agents().unwrap().profiles.contains_key("aider"));

    write_signed(&dir, SIGNED_PAYLOAD);
    let agents = c.agents().unwrap();
    assert_eq!(agents.profiles["aider"].launch, ["aider"]);
    assert_eq!(agents.permission, Permission::Manual);
    assert!(
        c.screen_rules()
            .blocked_phrases
            .contains(&"새 승인 문구".to_owned())
    );

    // 같은 Control(재시작 없음)에서 서명 파일을 교체하면 다음 조회부터 바뀐다.
    let key = fresh_key();
    let (hex, first) = sign_bytes(&key, SIGNED_PAYLOAD);
    fs::write(dir.join(PUBLIC_KEY_FILE_NAME), format!("{hex}\n")).unwrap();
    fs::write(dir.join(RULES_FILE_NAME), &first).unwrap();
    assert!(c.agents().unwrap().profiles.contains_key("aider"));
    let rotated = SIGNED_PAYLOAD.replace("[agent.aider]", "[agent.pear]");
    let (_, second) = sign_bytes(&key, &rotated);
    fs::write(dir.join(RULES_FILE_NAME), &second).unwrap();
    let agents = c.agents().unwrap();
    assert!(!agents.profiles.contains_key("aider"));
    assert!(agents.profiles.contains_key("pear"));
    fs::remove_dir_all(&dir).unwrap();
}

/// 서명이 틀리거나 파일이 손상됐으면 거부하고 내장 규칙을 유지한다.
#[test]
fn broken_signature_keeps_builtin_rules() {
    let dir = std::env::temp_dir().join(format!("mk091-reject-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    let (hex, mut bytes) = signed_fixture(SIGNED_PAYLOAD);
    fs::write(dir.join(PUBLIC_KEY_FILE_NAME), format!("{hex}\n")).unwrap();
    fs::write(dir.join(RULES_FILE_NAME), &bytes).unwrap();
    let c = Control::new(Some(&dir));
    assert!(c.agents().unwrap().profiles.contains_key("aider"));

    // 페이로드 1바이트를 뒤집으면 서명이 틀려 내장으로 돌아간다.
    let last_payload = bytes.len() - 65;
    bytes[last_payload] ^= 0x01;
    fs::write(dir.join(RULES_FILE_NAME), &bytes).unwrap();
    let agents = c.agents().unwrap();
    assert!(!agents.profiles.contains_key("aider"));
    assert_eq!(agents.permission, Permission::Yolo);
    assert_eq!(c.screen_rules(), ScreenRules::default());

    // 잘린 파일도 마찬가지다.
    fs::write(dir.join(RULES_FILE_NAME), &bytes[..bytes.len() - 10]).unwrap();
    assert!(!c.agents().unwrap().profiles.contains_key("aider"));
    fs::remove_dir_all(&dir).unwrap();
}

/// 같은 id는 사용자 파일이 서명 규칙보다 우선한다.
#[test]
fn user_file_wins_over_signed_rules() {
    let dir = std::env::temp_dir().join(format!("mk091-user-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join(FILE_NAME),
        "[agent.aider]\nname = 'Mine'\nlaunch = ['mine']\n",
    )
    .unwrap();
    write_signed(&dir, SIGNED_PAYLOAD);
    let c = Control::new(Some(&dir));
    assert_eq!(c.agents().unwrap().profiles["aider"].launch, ["mine"]);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn permission_and_launch_survive_restart_without_changing_profiles() {
    let dir = std::env::temp_dir().join(format!("mk488-settings-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(FILE_NAME);
    fs::write(&path, "extra = 'kept'\n[agent.fixture]\nname = 'fixture'\nlaunch = ['/bin/echo', 'hi']\nyolo_args = ['--yes']\n").unwrap();
    let c = Control::new(Some(&dir));
    assert_eq!(c.settings(None).unwrap().permission, Permission::Yolo);
    assert_eq!(
        c.settings(Some(Permission::Yolo)).unwrap().permission,
        Permission::Yolo
    );
    let launch = AgentLaunch {
        profile: "fixture".into(),
        permission: Permission::Yolo,
    };
    c.remember(SessionId(1), &launch).unwrap();
    c.settings(Some(Permission::Manual)).unwrap();
    let restarted = Control::new(Some(&dir));
    assert_eq!(
        restarted.settings(None).unwrap().permission,
        Permission::Manual
    );
    assert_eq!(restarted.launch(SessionId(1)).unwrap(), Some(launch));
    assert_eq!(
        restarted.agents().unwrap().profiles["fixture"].launch,
        ["/bin/echo", "hi"]
    );
    assert!(fs::read_to_string(&path).unwrap().contains("kept"));
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(c.launch_path(SessionId(1)).unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    c.forget(SessionId(1));
    assert_eq!(c.launch(SessionId(1)).unwrap(), None);
    fs::write(&path, "broken = [").unwrap();
    assert!(c.settings(Some(Permission::Yolo)).is_err());
    assert!(c.agents().is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "broken = [");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn stored_session_id_and_hook_payload_persist_across_restart() {
    let dir = std::env::temp_dir().join(format!("mk052-stored-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    let c = Control::new(Some(&dir));
    let launch = AgentLaunch {
        profile: "codex".into(),
        permission: Permission::Yolo,
    };
    c.remember_session(SessionId(3), &launch, None, b"/tmp/work".to_vec(), None)
        .unwrap();
    assert!(c.has(SessionId(3)));
    c.remember_bot_instructions(SessionId(3), "You are Shop.")
        .unwrap();
    c.record_hook_session(
        SessionId(3),
        br#"{"hook_event_name":"SessionStart","session_id":"0197-codex-sid"}"#,
    );
    let restarted = Control::new(Some(&dir));
    assert!(restarted.has(SessionId(3)));
    let stored = restarted.stored(SessionId(3)).unwrap().unwrap();
    assert_eq!(stored.profile, "codex");
    assert_eq!(stored.permission, Permission::Yolo);
    assert_eq!(stored.session_id.as_deref(), Some("0197-codex-sid"));
    assert_eq!(stored.cwd, b"/tmp/work");
    // Bot instructions outlive the hook's session-id update, so a cold resume can pass them again.
    assert_eq!(stored.bot_instructions.as_deref(), Some("You are Shop."));
    restarted.forget(SessionId(3));
    assert!(!restarted.has(SessionId(3)));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn hook_session_id_rejects_options_and_non_identifier_bytes() {
    let dir = std::env::temp_dir().join(format!("mk595-hook-id-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let c = Control::new(Some(&dir));
    let launch = AgentLaunch {
        profile: "codex".into(),
        permission: Permission::Manual,
    };
    c.remember_session(
        SessionId(1),
        &launch,
        Some("valid_ID-9".into()),
        vec![],
        None,
    )
    .unwrap();
    for id in [
        "-option", "--help", "a b", "a/b", "a.b", "a\n", "한글", "", "a=1", "a\0b",
    ] {
        let payload = serde_json::to_vec(&serde_json::json!({"session_id": id})).unwrap();
        c.record_hook_session(SessionId(1), &payload);
        assert_eq!(
            c.stored(SessionId(1))
                .unwrap()
                .unwrap()
                .session_id
                .as_deref(),
            Some("valid_ID-9"),
            "{id:?}"
        );
    }
    // 이벤트 이름 없는 훅은 묶인 대화를 바꾸지 못하므로 정당한 회전(SessionStart clear)으로 바꾼다.
    c.record_hook_session(
        SessionId(1),
        br#"{"hook_event_name":"SessionStart","source":"clear","session_id":"_new-ID_123"}"#,
    );
    assert_eq!(
        c.stored(SessionId(1))
            .unwrap()
            .unwrap()
            .session_id
            .as_deref(),
        Some("_new-ID_123")
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn roster_use_and_unknown_old_metadata_permanently_veto_hibernation() {
    let dir = std::env::temp_dir().join(format!("mk081-roster-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(dir.join("agent-launches")).unwrap();
    let control = Control::new(Some(&dir));
    let id = SessionId(81);
    fs::write(
        control.launch_path(id).unwrap(),
        br#"{"profile":"codex","permission":"manual","session_id":"sid"}"#,
    )
    .unwrap();
    assert!(control.stored(id).unwrap().unwrap().hibernation_blocked);
    for payload in [
        br#"{"hook_event_name":"PreToolUse","tool_name":"spawn_agent"}"#.as_slice(),
        br#"{"hook_event_name":"PreToolUse","tool_name":"Agent"}"#,
        br#"{"hook_event_name":"SubagentStart","agent_id":"child"}"#,
        b"malformed",
    ] {
        control
            .remember_session(
                id,
                &AgentLaunch {
                    profile: "codex".into(),
                    permission: Permission::Manual,
                },
                Some("sid".into()),
                vec![],
                None,
            )
            .unwrap();
        control.record_hook_session(id, payload);
        control.record_hook_session(id, br#"{"hook_event_name":"Stop","session_id":"sid"}"#);
        assert!(control.stored(id).unwrap().unwrap().hibernation_blocked);
        assert!(
            Control::new(Some(&dir))
                .stored(id)
                .unwrap()
                .unwrap()
                .hibernation_blocked
        );
        assert!(control.hibernation_blocked(id));
    }
    control.forget(id);
    fs::remove_dir_all(dir).unwrap();
}

/// OWE-698: 실행 계정이 hook 갱신·재시작을 지나도 남고, 계정 필드 없는 구 기록도 그대로 읽힌다.
#[test]
fn launch_account_persists_and_old_records_still_read() {
    let dir = std::env::temp_dir().join(format!("owe698-stored-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(dir.join("agent-launches")).unwrap();
    let c = Control::new(Some(&dir));
    let launch = AgentLaunch {
        profile: "claude".into(),
        permission: Permission::Manual,
    };
    let account = LaunchAccount {
        id: "claude-a".into(),
        env_key: "CLAUDE_CONFIG_DIR".into(),
        dir: "/profiles/a".into(),
    };
    c.remember_session(SessionId(4), &launch, None, vec![], Some(account.clone()))
        .unwrap();
    c.record_hook_session(
        SessionId(4),
        br#"{"hook_event_name":"SessionStart","session_id":"sid-698"}"#,
    );
    let stored = Control::new(Some(&dir))
        .stored(SessionId(4))
        .unwrap()
        .unwrap();
    assert_eq!(stored.session_id.as_deref(), Some("sid-698"));
    assert_eq!(stored.account, Some(account));

    fs::write(
        dir.join("agent-launches").join("5.json"),
        br#"{"profile":"claude","permission":"manual","session_id":"old-sid"}"#,
    )
    .unwrap();
    let old = c.stored(SessionId(5)).unwrap().unwrap();
    assert_eq!(old.session_id.as_deref(), Some("old-sid"));
    assert_eq!(old.account, None);
    fs::remove_dir_all(dir).unwrap();
}

/// OWE-929 / MK-233: 서브에이전트·보조(`claude -p`) 외래 훅은 부모 `session_id`를 덮어쓰지 않고
/// 외래 훅으로 판정하되, `/clear`·`resume`·`compact` 회전은 허용한다(#30067, #29429, #28966).
#[test]
fn subagent_and_foreign_hooks_do_not_clobber_parent_session_id() {
    let dir = std::env::temp_dir().join(format!("owe929-subagent-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    let c = Control::new(Some(&dir));
    let launch = AgentLaunch {
        profile: "claude".into(),
        permission: Permission::Manual,
    };
    let id = SessionId(29);
    c.remember_session(id, &launch, None, vec![], None).unwrap();

    // 최초 부모 SessionStart는 session_id를 바인딩하고 외래 훅이 아니다.
    let parent_start =
        br#"{"hook_event_name":"SessionStart","source":"startup","session_id":"parent-sid-1"}"#;
    assert!(!c.is_subagent_or_foreign_hook(id, parent_start));
    assert!(!c.record_hook_session(id, parent_start));
    assert_eq!(
        c.stored(id).unwrap().unwrap().session_id.as_deref(),
        Some("parent-sid-1")
    );

    // 명시적 subagent/teammate 페이로드는 같은 session_id여도 외래(서브에이전트)로 판정한다.
    for sub in [
        br#"{"hook_event_name":"UserPromptSubmit","session_id":"parent-sid-1","agent_id":"sub-1","prompt":"sub task"}"#.as_slice(),
        br#"{"hook_event_name":"Stop","session_id":"parent-sid-1","subagent_id":"sub-1"}"#,
        br#"{"hook_event_name":"Stop","session_id":"child-sid","parent_session_id":"parent-sid-1"}"#,
        br#"{"hook_event_name":"UserPromptSubmit","session_id":"child-sid","is_subagent":true}"#,
    ] {
        assert!(c.is_subagent_or_foreign_hook(id, sub));
        assert!(c.record_hook_session(id, sub));
        assert_eq!(
            c.stored(id).unwrap().unwrap().session_id.as_deref(),
            Some("parent-sid-1")
        );
    }

    // 같은 터미널 안에서 실행된 보조 `claude -p` (다른 session_id, startup/Stop/UserPromptSubmit)도 부모를 덮어쓰지 않는다.
    for aux in [
        br#"{"hook_event_name":"SessionStart","source":"startup","session_id":"aux-sid-99"}"#.as_slice(),
        br#"{"hook_event_name":"UserPromptSubmit","session_id":"aux-sid-99","prompt":"commit msg"}"#,
        br#"{"hook_event_name":"Stop","session_id":"aux-sid-99"}"#,
    ] {
        assert!(c.is_subagent_or_foreign_hook(id, aux));
        assert!(c.record_hook_session(id, aux));
        assert_eq!(
            c.stored(id).unwrap().unwrap().session_id.as_deref(),
            Some("parent-sid-1")
        );
    }

    // 반면 `/clear`·`compact`·`resume`으로 인한 부모 세션 ID 회전은 정상 반영한다.
    let clear_rotate =
        br#"{"hook_event_name":"SessionStart","source":"clear","session_id":"parent-sid-2"}"#;
    assert!(!c.is_subagent_or_foreign_hook(id, clear_rotate));
    assert!(!c.record_hook_session(id, clear_rotate));
    assert_eq!(
        c.stored(id).unwrap().unwrap().session_id.as_deref(),
        Some("parent-sid-2")
    );
    fs::remove_dir_all(dir).unwrap();
}

/// OWE-944 / MK-241: 훅 payload의 `transcript_path`를 기록하고, 로그인 셸에서 직접 실행된 에이전트도
/// 첫 훅 수신 시 `StoredLaunch`에 자동 바인딩하되 외래/서브에이전트 훅은 부모 경로를 덮어쓰지 않는다.
#[test]
fn hook_transcript_path_and_login_shell_auto_binding_work() {
    let dir = std::env::temp_dir().join(format!("owe944-bind-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    let c = Control::new(Some(&dir));

    // 1) 비정상(malformed) 페이로드가 바인딩 전 로그인 셸에 오더라도 StoredLaunch를 만들지 않는다.
    let login_id = SessionId(77);
    assert!(!c.has(login_id));
    c.record_hook_session_with_context(login_id, b"malformed", Some("claude"), None);
    assert!(!c.has(login_id));

    // 2) 로그인 셸(StoredLaunch 없음)에서 수동 실행된 claude가 첫 훅을 보내면 자동 바인딩된다.
    let payload = br#"{"hook_event_name":"SessionStart","session_id":"login-sid-1","transcript_path":"/Users/test/.claude/projects/demo/login-sid-1.jsonl","cwd":"/Users/test/demo"}"#;
    assert!(!c.record_hook_session_with_context(
        login_id,
        payload,
        Some("claude-code"),
        Some(b"/Users/test/fallback")
    ));
    let stored = c.stored(login_id).unwrap().unwrap();
    assert_eq!(stored.profile, "claude");
    assert_eq!(stored.session_id.as_deref(), Some("login-sid-1"));
    assert_eq!(
        stored.transcript_path.as_deref(),
        Some("/Users/test/.claude/projects/demo/login-sid-1.jsonl")
    );
    assert_eq!(stored.cwd, b"/Users/test/demo");
    assert!(stored.hibernation_blocked);
    assert!(c.hibernation_blocked(login_id));

    // 3) 외래 보조 훅이나 상대 경로·비허용 확장자·부모 디렉터리(`..`) 탈출 경로는 부모의 transcript_path를 덮어쓰지 않는다.
    let foreign = br#"{"hook_event_name":"UserPromptSubmit","session_id":"aux-sid-2","transcript_path":"/Users/test/.claude/projects/demo/aux.jsonl"}"#;
    assert!(c.record_hook_session_with_context(login_id, foreign, Some("claude"), None));
    assert_eq!(
        c.stored(login_id)
            .unwrap()
            .unwrap()
            .transcript_path
            .as_deref(),
        Some("/Users/test/.claude/projects/demo/login-sid-1.jsonl")
    );
    for bad_path in [
        "relative/path.jsonl",
        "/etc/passwd",
        "/Users/test/.claude/../escape.jsonl",
        "/Users/test/.claude/note.txt",
    ] {
        let bad = serde_json::to_vec(&serde_json::json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "login-sid-1",
            "transcript_path": bad_path,
        }))
        .unwrap();
        c.record_hook_session_with_context(login_id, &bad, Some("claude"), None);
        assert_eq!(
            c.stored(login_id)
                .unwrap()
                .unwrap()
                .transcript_path
                .as_deref(),
            Some("/Users/test/.claude/projects/demo/login-sid-1.jsonl"),
            "{bad_path}"
        );
    }

    // 4) `/clear` 등으로 session_id가 합법 회전될 때 새 transcript_path가 없으면 이전 파일 경로를 비운다.
    let rotated =
        br#"{"hook_event_name":"SessionStart","source":"clear","session_id":"login-sid-2"}"#;
    assert!(!c.record_hook_session_with_context(login_id, rotated, Some("claude"), None));
    let after_rotate = c.stored(login_id).unwrap().unwrap();
    assert_eq!(after_rotate.session_id.as_deref(), Some("login-sid-2"));
    assert_eq!(after_rotate.transcript_path, None);

    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn hooks_without_event_name_cannot_replace_bound_conversation_identity() {
    let dir = std::env::temp_dir().join(format!("account-bound-hook-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    let control = Control::new(Some(&dir));
    for (session, sid) in [
        (SessionId(1), "conversation-one"),
        (SessionId(2), "conversation-two"),
    ] {
        control
            .remember_session(
                session,
                &AgentLaunch {
                    profile: "codex".into(),
                    permission: Permission::Yolo,
                },
                Some(sid.into()),
                b"/same/project".to_vec(),
                None,
            )
            .unwrap();
        let foreign =
            br#"{"conversation_id":"unrelated","transcript_path":"/tmp/unrelated.jsonl"}"#;
        assert!(control.is_subagent_or_foreign_hook(session, foreign));
        assert!(control.record_hook_session(session, foreign));
        let stored = control.stored(session).unwrap().unwrap();
        assert_eq!(stored.session_id.as_deref(), Some(sid));
        assert_eq!(stored.transcript_path, None);
        let same = serde_json::to_vec(&serde_json::json!({"conversation_id": sid})).unwrap();
        assert!(!control.is_subagent_or_foreign_hook(session, &same));
        assert!(!control.record_hook_session(session, &same));
    }
    let reloaded = Control::new(Some(&dir));
    assert_eq!(
        reloaded
            .stored(SessionId(1))
            .unwrap()
            .unwrap()
            .session_id
            .as_deref(),
        Some("conversation-one")
    );
    assert_eq!(
        reloaded
            .stored(SessionId(2))
            .unwrap()
            .unwrap()
            .session_id
            .as_deref(),
        Some("conversation-two")
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn account_resume_requires_an_observed_parent_hook_not_launch_metadata() {
    let dir = std::env::temp_dir().join(format!("kas-observed-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let control = Control::new(Some(&dir));
    let session = SessionId(17);
    control.watch_account_resume(session);
    control
        .remember_session(
            session,
            &AgentLaunch {
                profile: "codex".into(),
                permission: Permission::Yolo,
            },
            Some("expected".into()),
            Vec::new(),
            None,
        )
        .unwrap();
    assert!(!control.account_resume_observed(session, "expected"));
    for payload in [
        r#"{"hook_event_name":"SessionStart","session_id":"other"}"#,
        r#"{"hook_event_name":"SessionStart","session_id":"expected","agent_id":"child"}"#,
        r#"{"hook_event_name":"SessionEnd","session_id":"expected"}"#,
        r#"{"session_id":"expected"}"#,
    ] {
        control.record_hook_session(session, payload.as_bytes());
        assert!(!control.account_resume_observed(session, "expected"));
    }
    control.record_hook_session(
        session,
        br#"{"hook_event_name":"SessionStart","session_id":"expected"}"#,
    );
    assert!(control.account_resume_observed(session, "expected"));
    for payload in [
        r#"{"hookEventName":"SessionStart","session_id":"expected"}"#,
        r#"{"event":"PreInvocation","conversation_id":"expected"}"#,
    ] {
        control.watch_account_resume(session);
        control.record_hook_session(session, payload.as_bytes());
        assert!(control.account_resume_observed(session, "expected"));
    }
    control.finish_account_resume(session);
    assert!(!control.account_resume_observed(session, "expected"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn cached_signed_rules_fail_closed_after_public_key_removal() {
    let dir = std::env::temp_dir().join(format!("rules-cache-delete-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    write_signed(&dir, SIGNED_PAYLOAD);
    let control = Control::new(Some(&dir));
    assert!(control.agents().unwrap().profiles.contains_key("aider"));
    fs::remove_file(dir.join(PUBLIC_KEY_FILE_NAME)).unwrap();
    assert!(!control.agents().unwrap().profiles.contains_key("aider"));
    assert_eq!(control.screen_rules(), ScreenRules::default());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn another_providers_resume_hook_cannot_replace_a_bound_conversation() {
    let dir = std::env::temp_dir().join(format!("account-provider-hook-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let control = Control::new(Some(&dir));
    let session = SessionId(39374);
    control
        .remember_session(
            session,
            &AgentLaunch {
                profile: "codex".into(),
                permission: Permission::Manual,
            },
            Some("codex-parent".into()),
            b"/parent".to_vec(),
            Some(LaunchAccount {
                id: "codex-original".into(),
                env_key: "CODEX_HOME".into(),
                dir: String::new(),
            }),
        )
        .unwrap();
    let before = control.stored(session).unwrap().unwrap();
    control.watch_account_resume(session);
    for id in ["claude-child", "codex-parent"] {
        let payload = serde_json::to_vec(&serde_json::json!({
            "hook_event_name": "SessionStart", "source": "resume",
            "session_id": id, "transcript_path": "/foreign/projects/demo/claude-child.jsonl"
        }))
        .unwrap();
        assert!(control.record_hook_session_with_context(
            session,
            &payload,
            Some("claude-code"),
            None
        ));
        assert_eq!(control.stored(session).unwrap().unwrap(), before);
        assert!(!control.account_resume_observed(session, id));
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn retiring_binding_rejects_hooks_until_retirement_finishes_or_is_cancelled() {
    let dir = std::env::temp_dir().join(format!("account-retiring-hook-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let control = Control::new(Some(&dir));
    let session = SessionId(1);
    control
        .remember_session(
            session,
            &AgentLaunch {
                profile: "claude".into(),
                permission: Permission::Manual,
            },
            Some("original".into()),
            Vec::new(),
            None,
        )
        .unwrap();
    let before = control.stored(session).unwrap().unwrap();
    let retiring = control.retire_account_binding(session);
    let payload = br#"{"hook_event_name":"SessionStart","source":"resume","session_id":"other"}"#;
    assert!(control.record_foreground_hook_session(session, payload, "codex", None));
    assert_eq!(control.stored(session).unwrap().unwrap(), before);
    drop(retiring);
    assert!(!control.record_foreground_hook_session(session, payload, "codex", None));
    assert_eq!(control.stored(session).unwrap().unwrap().profile, "codex");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn first_foreground_hook_keeps_the_selected_launch_account_and_permission() {
    let dir = std::env::temp_dir().join(format!("account-first-hook-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let control = Control::new(Some(&dir));
    let session = SessionId(1);
    let account = LaunchAccount {
        id: "codex-selected".into(),
        env_key: "CODEX_HOME".into(),
        dir: String::new(),
    };
    control
        .remember_session(
            session,
            &AgentLaunch {
                profile: "codex".into(),
                permission: Permission::Yolo,
            },
            None,
            b"/launch".to_vec(),
            Some(account.clone()),
        )
        .unwrap();
    assert!(!control.record_foreground_hook_session(
        session,
        br#"{"hook_event_name":"SessionStart","source":"startup","session_id":"first"}"#,
        "codex",
        None
    ));
    let stored = control.stored(session).unwrap().unwrap();
    assert_eq!(stored.session_id.as_deref(), Some("first"));
    assert_eq!(stored.account.as_ref(), Some(&account));
    assert_eq!(stored.permission, Permission::Yolo);
    assert_eq!(stored.cwd, b"/launch");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn verified_foreground_session_replaces_stale_identity_as_one_binding() {
    let dir = std::env::temp_dir().join(format!("account-foreground-hook-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let control = Control::new(Some(&dir));
    for (number, provider, source) in [(1, "claude", "startup"), (2, "codex", "resume")] {
        let session = SessionId(number);
        control
            .remember_session(
                session,
                &AgentLaunch {
                    profile: "claude".into(),
                    permission: Permission::Yolo,
                },
                Some("previous-conversation".into()),
                b"/old".to_vec(),
                Some(LaunchAccount {
                    id: "claude-original".into(),
                    env_key: "CLAUDE_CONFIG_DIR".into(),
                    dir: String::new(),
                }),
            )
            .unwrap();
        let payload = serde_json::to_vec(&serde_json::json!({
            "hook_event_name": "SessionStart", "source": source, "session_id": "current-conversation",
            "transcript_path": "/current/transcript.jsonl", "cwd": "/current"
        })).unwrap();
        assert!(!control.record_foreground_hook_session(session, &payload, provider, None));
        let stored = control.stored(session).unwrap().unwrap();
        assert_eq!(stored.profile, provider);
        assert_eq!(stored.session_id.as_deref(), Some("current-conversation"));
        assert_eq!(
            stored.transcript_path.as_deref(),
            Some("/current/transcript.jsonl")
        );
        assert_eq!(stored.cwd, b"/current");
        assert_eq!(stored.account, None);
        assert_eq!(stored.permission, Permission::Manual);
        assert!(stored.hibernation_blocked);
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn foreground_rotation_preserves_account_and_unexpected_resume_cannot_confirm_handoff() {
    let dir = std::env::temp_dir().join(format!(
        "account-foreground-rotation-{}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    let control = Control::new(Some(&dir));
    let session = SessionId(1);
    let account = LaunchAccount {
        id: "claude-original".into(),
        env_key: "CLAUDE_CONFIG_DIR".into(),
        dir: String::new(),
    };
    control
        .remember_session(
            session,
            &AgentLaunch {
                profile: "claude".into(),
                permission: Permission::Yolo,
            },
            Some("original".into()),
            b"/original".to_vec(),
            Some(account.clone()),
        )
        .unwrap();
    let rotated = br#"{"hook_event_name":"SessionStart","source":"clear","session_id":"rotated"}"#;
    assert!(!control.record_foreground_hook_session(session, rotated, "claude", None));
    let expected = control.stored(session).unwrap().unwrap();
    assert_eq!(expected.account.as_ref(), Some(&account));
    assert_eq!(expected.permission, Permission::Yolo);
    control.watch_account_resume(session);
    for (source, provider) in [
        ("startup", "claude"),
        ("resume", "claude"),
        ("resume", "codex"),
    ] {
        let payload = serde_json::to_vec(&serde_json::json!({
            "hook_event_name": "SessionStart", "source": source, "session_id": "unexpected",
            "transcript_path": "/other/transcript.jsonl"
        }))
        .unwrap();
        assert!(control.record_foreground_hook_session(session, &payload, provider, None));
        assert_eq!(control.stored(session).unwrap().unwrap(), expected);
        assert!(!control.account_resume_observed(session, "unexpected"));
    }
    assert!(!control.record_foreground_hook_session(
        session,
        br#"{"hook_event_name":"SessionStart","source":"resume","session_id":"rotated"}"#,
        "claude",
        None
    ));
    assert!(control.account_resume_observed(session, "rotated"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn launched_at_stays_immutable_across_all_atomic_rewrites_and_backfills_legacy_files() {
    let dir = std::env::temp_dir().join(format!(
        "krill-launched-at-immutable-{}",
        std::process::id()
    ));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    let control = Control::new(Some(&dir));
    let session = SessionId(77);
    control
        .remember_session(
            session,
            &AgentLaunch {
                profile: "claude".into(),
                permission: Permission::Manual,
            },
            None,
            b"/work".to_vec(),
            None,
        )
        .unwrap();
    let initial = control.launched_at(session).expect("initial launched_at");
    assert_eq!(
        control.stored(session).unwrap().unwrap().launched_at,
        Some(initial)
    );

    // Backdate JSON `launched_at` by 200 seconds so any reset to NOW is immediately detectable.
    let backdated = initial.saturating_sub(200);
    let path = dir.join("agent-launches/77.json");
    let mut raw: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    raw["launched_at"] = serde_json::json!(backdated);
    fs::write(&path, serde_json::to_vec(&raw).unwrap()).unwrap();
    assert_eq!(control.launched_at(session), Some(backdated));

    // 1. remember_bot_instructions rewrite preserves launched_at
    control
        .remember_bot_instructions(session, "bot system prompt")
        .unwrap();
    assert_eq!(control.launched_at(session), Some(backdated));

    // 2. record_hook_identity (hibernation_blocked / subagent update) preserves launched_at
    control.record_hook_session(
        session,
        br#"{"hook_event_name":"PreToolUse","tool_name":"Task"}"#,
    );
    assert_eq!(control.launched_at(session), Some(backdated));

    // 3. bind_discovered_session preserves launched_at
    control.bind_discovered_session(
        session,
        "conv-immutable-1",
        Some(Path::new("/tmp/conv-immutable-1.jsonl")),
    );
    assert_eq!(control.launched_at(session), Some(backdated));

    // 4. bind_switch_identity preserves launched_at
    let discovered = StoredLaunch {
        profile: "claude".into(),
        permission: Permission::Yolo,
        session_id: Some("conv-immutable-1".into()),
        transcript_path: Some("/tmp/conv-immutable-1.jsonl".into()),
        cwd: b"/work".to_vec(),
        hibernation_blocked: true,
        account: None,
        bot_instructions: None,
        launched_at: Some(initial + 999),
    };
    let merged = control.bind_switch_identity(session, &discovered).unwrap();
    assert_eq!(merged.launched_at, Some(backdated));
    assert_eq!(control.launched_at(session), Some(backdated));

    // 5. Foreground rebind also preserves launched_at
    let rebind_payload = br#"{"hook_event_name":"SessionStart","source":"startup","session_id":"conv-rebound","transcript_path":"/tmp/rebound.jsonl","cwd":"/work"}"#;
    assert!(!control.record_foreground_hook_session(session, rebind_payload, "codex", None));
    assert_eq!(control.launched_at(session), Some(backdated));

    // 6. Legacy JSON file without `launched_at` falls back to file metadata and backfills on rewrite
    let legacy_session = SessionId(78);
    let legacy_path = dir.join("agent-launches/78.json");
    fs::write(
        &legacy_path,
        br#"{"profile":"claude","permission":"manual","cwd":[]}"#,
    )
    .unwrap();
    let legacy_meta_ts = control
        .launched_at(legacy_session)
        .expect("legacy fallback");
    control
        .remember_bot_instructions(legacy_session, "legacy rewrite")
        .unwrap();
    assert_eq!(
        control.stored(legacy_session).unwrap().unwrap().launched_at,
        Some(legacy_meta_ts)
    );
    assert_eq!(control.launched_at(legacy_session), Some(legacy_meta_ts));

    // 7. clear_bot_instructions removes bot_instructions while preserving launched_at & other fields
    control.clear_bot_instructions(session).unwrap();
    let cleared = control.stored(session).unwrap().unwrap();
    assert_eq!(cleared.bot_instructions, None);
    assert_eq!(cleared.launched_at, Some(backdated));
    // Clearing again or on a missing session is a clean no-op
    control.clear_bot_instructions(session).unwrap();
    control.clear_bot_instructions(SessionId(9999)).unwrap();

    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn clear_chat_binding_retires_old_conversation_persists_and_allows_agy_rebind_preserving_metadata()
{
    let dir = std::env::temp_dir().join(format!(
        "krill-clear-chat-binding-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    let control = Control::new(Some(&dir));
    let session = SessionId(88);
    let account = LaunchAccount {
        id: "acc-agy-1".into(),
        env_key: "ANTIGRAVITY_CLI_HOME".into(),
        dir: "/tmp/agy-profile-1".into(),
    };
    control
        .remember_session(
            session,
            &AgentLaunch {
                profile: "agy".into(),
                permission: Permission::Yolo,
            },
            Some("conv-old-1".into()),
            b"/work/bot-7".to_vec(),
            Some(account.clone()),
        )
        .unwrap();
    control
        .remember_bot_instructions(session, "bot-7 soul")
        .unwrap();
    control.bind_discovered_session(
        session,
        "conv-old-1",
        Some(Path::new(
            "/tmp/brain/conv-old-1/.system_generated/logs/transcript_full.jsonl",
        )),
    );

    // 1. `/clear` retires the old conversation while preserving profile, YOLO permission, account, and bot instructions.
    let cleared_at_ms = control
        .clear_chat_binding(session, &[], &[])
        .expect("clear_chat_binding");
    assert!(
        cleared_at_ms.is_some(),
        "clear_chat_binding should stamp cleared_at_ms"
    );
    let stored_after_clear = control.stored(session).unwrap().unwrap();
    assert_eq!(stored_after_clear.session_id, None);
    assert_eq!(stored_after_clear.transcript_path, None);
    assert_eq!(stored_after_clear.permission, Permission::Yolo);
    assert_eq!(stored_after_clear.account, Some(account.clone()));
    assert_eq!(
        stored_after_clear.bot_instructions.as_deref(),
        Some("bot-7 soul")
    );

    // 2. Persists across a fresh Control reload (daemon restart).
    let reloaded = Control::new(Some(&dir));
    let cleared = reloaded.cleared_bindings(session);
    assert!(cleared.session_ids.iter().any(|id| id == "conv-old-1"));
    assert!(
        cleared
            .transcript_paths
            .iter()
            .any(|p| p.contains("conv-old-1"))
    );
    assert!(cleared.cleared_at.is_some());
    assert_eq!(cleared.cleared_at_ms, cleared_at_ms);
    assert_eq!(cleared.effective_cleared_at_ms(), cleared_at_ms);

    // 3. Delayed pre-clear hook and discovery for the retired conversation are ignored (never resurrect).
    let stale_stop = br#"{"hook_event_name":"Stop","conversation_id":"conv-old-1","transcript_path":"/tmp/brain/conv-old-1/.system_generated/logs/transcript_full.jsonl"}"#;
    assert!(
        reloaded.record_hook_session_with_context(session, stale_stop, Some("agy"), None),
        "delayed pre-clear hook must be treated as stale/foreign"
    );
    assert_eq!(reloaded.stored(session).unwrap().unwrap().session_id, None);
    reloaded.bind_discovered_session(
        session,
        "conv-old-1",
        Some(Path::new(
            "/tmp/brain/conv-old-1/.system_generated/logs/transcript_full.jsonl",
        )),
    );
    assert_eq!(reloaded.stored(session).unwrap().unwrap().session_id, None);

    // 4. Next turn's `agy` PreInvocation hook with a NEW conversation ID binds cleanly and preserves YOLO + account.
    let next_turn_hook = br#"{"hook_event_name":"PreInvocation","conversation_id":"conv-new-2","transcript_path":"/tmp/brain/conv-new-2/.system_generated/logs/transcript_full.jsonl"}"#;
    assert!(
        !reloaded.record_hook_session_with_context(session, next_turn_hook, Some("agy"), None),
        "new post-clear agy conversation must bind cleanly"
    );
    let rebound = reloaded.stored(session).unwrap().unwrap();
    assert_eq!(rebound.session_id.as_deref(), Some("conv-new-2"));
    assert_eq!(
        rebound.transcript_path.as_deref(),
        Some("/tmp/brain/conv-new-2/.system_generated/logs/transcript_full.jsonl")
    );
    assert_eq!(rebound.permission, Permission::Yolo);
    assert_eq!(rebound.account, Some(account.clone()));
    assert_eq!(rebound.bot_instructions.as_deref(), Some("bot-7 soul"));

    // 5. Same-provider foreground PreInvocation rotation (e.g. terminal `/clear` in agy) also preserves YOLO + account
    //    and retires conv-new-2.
    let term_clear_hook = br#"{"hook_event_name":"PreInvocation","conversation_id":"conv-new-3","transcript_path":"/tmp/brain/conv-new-3/.system_generated/logs/transcript_full.jsonl"}"#;
    assert!(
        !reloaded.record_foreground_hook_session(session, term_clear_hook, "agy", None),
        "same-provider foreground PreInvocation rotation must succeed"
    );
    let rotated = reloaded.stored(session).unwrap().unwrap();
    assert_eq!(rotated.session_id.as_deref(), Some("conv-new-3"));
    assert_eq!(rotated.permission, Permission::Yolo);
    assert_eq!(rotated.account, Some(account));
    assert!(
        reloaded
            .cleared_bindings(session)
            .session_ids
            .iter()
            .any(|id| id == "conv-new-2")
    );
    assert!(
        reloaded
            .cleared_bindings(session)
            .cleared_at_ms
            .is_some_and(|ms| ms >= cleared_at_ms.unwrap_or(0)),
        "in-process agy rotation must update cleared_at_ms"
    );

    // 6. forget() cleans up the cleared sidecar file as well.
    reloaded.forget(session);
    assert!(reloaded.cleared_bindings(session).is_empty());
    assert!(!dir.join("agent-launches/88.cleared.json").exists());

    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn cleared_bindings_persists_ms_falls_back_from_legacy_secs_and_tracks_terminal_clear() {
    let dir = std::env::temp_dir().join(format!(
        "krill-cleared-ms-terminal-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(dir.join("agent-launches")).unwrap();

    // 1. Legacy `<id>.cleared.json` with only `cleared_at` (seconds) falls back to `secs * 1_000`.
    let legacy_session = SessionId(91);
    fs::write(
        dir.join("agent-launches/91.cleared.json"),
        br#"{"cleared_at":1700000123}"#,
    )
    .unwrap();
    let control = Control::new(Some(&dir));
    let legacy = control.cleared_bindings(legacy_session);
    assert!(!legacy.is_empty());
    assert_eq!(legacy.cleared_at, Some(1_700_000_123));
    assert_eq!(legacy.cleared_at_ms, None);
    assert_eq!(legacy.effective_cleared_at_ms(), Some(1_700_000_123_000));

    // When `cleared_at_ms` is present, `effective_cleared_at_ms` prefers it over `cleared_at`.
    let with_ms = ClearedBindings {
        session_ids: Vec::new(),
        transcript_paths: Vec::new(),
        cleared_at: Some(1_700_000_123),
        cleared_at_ms: Some(1_700_000_123_456),
    };
    assert!(!with_ms.is_empty());
    assert_eq!(with_ms.effective_cleared_at_ms(), Some(1_700_000_123_456));
    let only_ms = ClearedBindings {
        cleared_at_ms: Some(42),
        ..Default::default()
    };
    assert!(!only_ms.is_empty());
    assert_eq!(only_ms.effective_cleared_at_ms(), Some(42));

    // 2. Terminal `/clear` (`SessionStart` with `source == "clear"`) while `stored.session_id.is_some()`
    //    retires the previous session_id/transcript_path and stamps both `cleared_at` and `cleared_at_ms`.
    let term_session = SessionId(92);
    control
        .remember_session(
            term_session,
            &AgentLaunch {
                profile: "claude".into(),
                permission: Permission::Manual,
            },
            Some("claude-old-1".into()),
            b"/work/repo".to_vec(),
            None,
        )
        .unwrap();
    control.bind_discovered_session(
        term_session,
        "claude-old-1",
        Some(Path::new("/tmp/claude-old-1.jsonl")),
    );
    let term_clear_hook = br#"{"hook_event_name":"SessionStart","source":"clear","session_id":"claude-new-2","transcript_path":"/tmp/claude-new-2.jsonl"}"#;
    assert!(
        !control.record_hook_session(term_session, term_clear_hook),
        "terminal SessionStart(clear) rotation must succeed"
    );
    let rotated = control.stored(term_session).unwrap().unwrap();
    assert_eq!(rotated.session_id.as_deref(), Some("claude-new-2"));
    assert_eq!(
        rotated.transcript_path.as_deref(),
        Some("/tmp/claude-new-2.jsonl")
    );
    let reloaded = Control::new(Some(&dir));
    let term_cleared = reloaded.cleared_bindings(term_session);
    assert!(
        term_cleared
            .session_ids
            .iter()
            .any(|id| id == "claude-old-1")
    );
    assert!(
        term_cleared
            .transcript_paths
            .iter()
            .any(|p| p == "/tmp/claude-old-1.jsonl")
    );
    assert!(term_cleared.cleared_at.is_some());
    let first_clear_ms = term_cleared
        .cleared_at_ms
        .expect("terminal clear must persist cleared_at_ms");
    assert_eq!(term_cleared.effective_cleared_at_ms(), Some(first_clear_ms));

    // Duplicate SessionStart(clear) for the same already-bound session_id must NOT retire it.
    assert!(!reloaded.record_hook_session(term_session, term_clear_hook));
    let after_dup = reloaded.cleared_bindings(term_session);
    assert!(
        !after_dup.session_ids.iter().any(|id| id == "claude-new-2"),
        "duplicate clear hook must not retire the active session"
    );
    assert_eq!(after_dup.cleared_at_ms, Some(first_clear_ms));

    // 3. If `clear_chat_binding` already cleared `stored.session_id`, a subsequent
    //    `SessionStart(source: "clear")` hook binds the new session without overwriting `cleared_at_ms`.
    let rpc_session = SessionId(93);
    reloaded
        .remember_session(
            rpc_session,
            &AgentLaunch {
                profile: "claude".into(),
                permission: Permission::Manual,
            },
            Some("rpc-old-1".into()),
            b"/work/repo".to_vec(),
            None,
        )
        .unwrap();
    let rpc_clear_ms = reloaded
        .clear_chat_binding(rpc_session, &[], &[])
        .expect("clear_chat_binding")
        .expect("cleared_at_ms");
    std::thread::sleep(std::time::Duration::from_millis(5));
    let follow_up_hook = br#"{"hook_event_name":"SessionStart","source":"clear","session_id":"rpc-new-2","transcript_path":"/tmp/rpc-new-2.jsonl"}"#;
    assert!(!reloaded.record_hook_session(rpc_session, follow_up_hook));
    assert_eq!(
        reloaded
            .stored(rpc_session)
            .unwrap()
            .unwrap()
            .session_id
            .as_deref(),
        Some("rpc-new-2")
    );
    assert_eq!(
        reloaded.cleared_bindings(rpc_session).cleared_at_ms,
        Some(rpc_clear_ms),
        "follow-up SessionStart(clear) after clear_chat_binding must preserve cleared_at_ms"
    );

    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn daemon4_remember_resumed_and_fallback_binding_preserve_history_and_switch_invariants() {
    let dir = std::env::temp_dir().join(format!("daemon4-control-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    let control = Control::new(Some(&dir));

    let old_sid = SessionId(701);
    control
        .remember_session(
            old_sid,
            &AgentLaunch {
                profile: "opencode".into(),
                permission: Permission::Manual,
            },
            None,
            b"/work/bot-opencode".to_vec(),
            None,
        )
        .unwrap();
    let old_launched_at = control.launched_at(old_sid).unwrap();
    // Bind fallback without transcript_path first, then fill transcript_path via bind_fallback_session
    // and confirm it stays a non-authoritative fallback (no self-promotion).
    control.bind_fallback_session(old_sid, "ses_abc123", None);
    assert!(control.is_fallback_binding(old_sid, Some("ses_abc123")));
    let tp = Path::new("/tmp/opencode/ses_abc123.json");
    control.bind_fallback_session(old_sid, "ses_abc123", Some(tp));

    let stored = control.stored(old_sid).unwrap().unwrap();
    assert_eq!(stored.session_id.as_deref(), Some("ses_abc123"));
    assert_eq!(
        stored.transcript_path.as_deref(),
        Some("/tmp/opencode/ses_abc123.json")
    );
    assert!(
        control.is_fallback_binding(old_sid, Some("ses_abc123")),
        "filling transcript_path on a fallback binding must not self-promote to authoritative"
    );

    let reloaded = Control::new(Some(&dir));
    assert!(reloaded.is_fallback_binding(old_sid, Some("ses_abc123")));
    let (claimed_ids, claimed_paths) = reloaded.claimed_transcripts(SessionId(999));
    assert!(claimed_ids.contains("ses_abc123"));
    assert!(claimed_paths.contains(tp));

    let new_sid = SessionId(702);
    reloaded
        .remember_resumed_session(
            new_sid,
            old_sid,
            &AgentLaunch {
                profile: "opencode".into(),
                permission: Permission::Manual,
            },
            Some("ses_abc123".into()),
            Some("/tmp/opencode/ses_abc123.json".into()),
            b"/work/bot-opencode".to_vec(),
            None,
            Some(old_launched_at.saturating_sub(3600)),
        )
        .unwrap();
    let resumed = reloaded.stored(new_sid).unwrap().unwrap();
    assert_eq!(
        resumed.launched_at,
        Some(old_launched_at.saturating_sub(3600))
    );
    assert_eq!(
        resumed.transcript_path.as_deref(),
        Some("/tmp/opencode/ses_abc123.json")
    );
    assert!(reloaded.is_fallback_binding(new_sid, Some("ses_abc123")));

    let hook = br#"{"hook_event_name":"UserPromptSubmit","session_id":"ses_real_999","transcript_path":"/tmp/opencode/ses_real_999.json"}"#;
    assert!(
        !reloaded.record_hook_session_with_context(new_sid, hook, Some("opencode"), None),
        "authoritative hook must upgrade fallback binding, never be treated as foreign"
    );
    let upgraded = reloaded.stored(new_sid).unwrap().unwrap();
    assert_eq!(upgraded.session_id.as_deref(), Some("ses_real_999"));
    assert!(!reloaded.is_fallback_binding(new_sid, Some("ses_real_999")));

    fs::remove_dir_all(dir).ok();
}

#[test]
fn agy_swarm_worker_and_subagent_preinvocation_never_hijacks_parent_or_poisons_cleared() {
    let dir = std::env::temp_dir().join(format!(
        "krill-agy-swarm-guard-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let agy_root = dir.join("antigravity-cli");
    fs::create_dir_all(agy_root.join("presence")).unwrap();

    let make_transcript = |conv_id: &str, lines: &[&str]| {
        let p = agy_root
            .join("brain")
            .join(conv_id)
            .join(".system_generated/logs/transcript_full.jsonl");
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, format!("{}\n", lines.join("\n"))).unwrap();
        p
    };

    let parent_tp = make_transcript(
        "conv-parent",
        &[r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"hello"}"#],
    );
    fs::write(agy_root.join("presence/conv-parent.lock"), b"").unwrap();
    let worker_tp = make_transcript(
        "conv-worker-1",
        &[
            r#"{"step_index":0,"source":"SYSTEM","type":"SYSTEM_MESSAGE","content":"<SYSTEM_MESSAGE>swarm brief</SYSTEM_MESSAGE>"}"#,
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","content":""}"#,
        ],
    );
    let session_start_user_tp = make_transcript(
        "conv-injected-user",
        &[
            r#"{"step_index":0,"source":"SYSTEM","type":"SYSTEM_MESSAGE","content":"SessionStart banner"}"#,
            r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"real turn"}"#,
        ],
    );
    assert_eq!(inspect_agy_transcript(&parent_tp), AgyTranscriptKind::User);
    assert_eq!(
        inspect_agy_transcript(&worker_tp),
        AgyTranscriptKind::SystemOnly
    );
    assert_eq!(
        inspect_agy_transcript(&session_start_user_tp),
        AgyTranscriptKind::User,
        "SessionStart system banner followed by USER_EXPLICIT must not be treated as SystemOnly"
    );

    let control = Control::new(Some(&dir));
    let session = SessionId(42104);
    control
        .remember_session(
            session,
            &AgentLaunch {
                profile: "agy".into(),
                permission: Permission::Yolo,
            },
            Some("conv-parent".into()),
            b"/bots/bot-3".to_vec(),
            None,
        )
        .unwrap();
    control.bind_discovered_session(session, "conv-parent", Some(&parent_tp));

    // 1. Live presence lock proves conv-parent is still foreground -> swarm worker PreInvocation
    //    must be rejected as subagent, never rotate session_id or poison `<id>.cleared.json`.
    let worker_hook = serde_json::json!({
        "hookEventName": "PreInvocation",
        "conversationId": "conv-worker-1",
        "transcriptPath": worker_tp.to_string_lossy(),
    })
    .to_string();
    assert!(
        control.record_foreground_hook_session_with_live_agy(
            session,
            worker_hook.as_bytes(),
            "agy",
            None,
            Some("conv-parent"),
        ),
        "swarm worker PreInvocation must be rejected when live presence still holds parent"
    );
    let after_live = control.stored(session).unwrap().unwrap();
    assert_eq!(after_live.session_id.as_deref(), Some("conv-parent"));
    assert_eq!(
        after_live.transcript_path.as_deref(),
        Some(parent_tp.to_string_lossy().as_ref())
    );
    assert!(
        control.cleared_bindings(session).is_empty(),
        "swarm worker hook must not add parent to cleared.json"
    );
    assert!(after_live.hibernation_blocked);

    // 2. Cross-platform (Windows / no live_agy_presence): SYSTEM-only transcript still rejected.
    assert!(
        control.record_foreground_hook_session_with_live_agy(
            session,
            worker_hook.as_bytes(),
            "agy",
            None,
            None,
        ),
        "SYSTEM-only transcript must be rejected even without live presence lock"
    );
    assert!(control.is_subagent_or_foreign_hook(session, worker_hook.as_bytes()));
    assert_eq!(
        control
            .stored(session)
            .unwrap()
            .unwrap()
            .session_id
            .as_deref(),
        Some("conv-parent")
    );
    assert!(control.cleared_bindings(session).is_empty());

    // 3. Cross-platform sibling presence check: before worker transcript even exists on disk,
    //    missing `presence/<worker>.lock` while `presence/<parent>.lock` exists rejects hijack.
    let unflushed_worker_tp = agy_root
        .join("brain")
        .join("conv-worker-unflushed")
        .join(".system_generated/logs/transcript_full.jsonl");
    let unflushed_hook = serde_json::json!({
        "hookEventName": "PreInvocation",
        "conversationId": "conv-worker-unflushed",
        "transcriptPath": unflushed_worker_tp.to_string_lossy(),
    })
    .to_string();
    assert!(
        control.record_foreground_hook_session_with_live_agy(
            session,
            unflushed_hook.as_bytes(),
            "agy",
            None,
            None,
        ),
        "unflushed worker lacking sibling presence lock must not hijack parent"
    );
    assert_eq!(
        control
            .stored(session)
            .unwrap()
            .unwrap()
            .session_id
            .as_deref(),
        Some("conv-parent")
    );
    assert!(control.cleared_bindings(session).is_empty());

    // 4. Empty `lastUserInput` on PreInvocation rotation is rejected even without presence dir.
    let empty_input_hook = br#"{"hookEventName":"PreInvocation","conversationId":"conv-empty-in","lastUserInput":"   "}"#;
    assert!(
        control.record_foreground_hook_session_with_live_agy(
            session,
            empty_input_hook,
            "agy",
            None,
            None,
        ),
        "empty lastUserInput PreInvocation must not hijack bound agy conversation"
    );
    assert_eq!(
        control
            .stored(session)
            .unwrap()
            .unwrap()
            .session_id
            .as_deref(),
        Some("conv-parent")
    );

    // 5. Genuine in-process `/clear` rotation (live presence moved to new conversation) succeeds.
    let cleared_new_tp = make_transcript(
        "conv-after-clear",
        &[r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"fresh"}"#],
    );
    fs::write(agy_root.join("presence/conv-after-clear.lock"), b"").unwrap();
    let real_clear_hook = serde_json::json!({
        "hookEventName": "PreInvocation",
        "conversationId": "conv-after-clear",
        "transcriptPath": cleared_new_tp.to_string_lossy(),
        "lastUserInput": "fresh",
    })
    .to_string();
    assert!(
        !control.record_foreground_hook_session_with_live_agy(
            session,
            real_clear_hook.as_bytes(),
            "agy",
            None,
            Some("conv-after-clear"),
        ),
        "genuine /clear rotation confirmed by live presence must succeed"
    );
    assert_eq!(
        control
            .stored(session)
            .unwrap()
            .unwrap()
            .session_id
            .as_deref(),
        Some("conv-after-clear")
    );
    assert!(
        control
            .cleared_bindings(session)
            .session_ids
            .iter()
            .any(|id| id == "conv-parent")
    );

    // 6. After explicit `/clear` leaves session unbound, lingering background worker hook must
    //    still be rejected instead of binding the cleared session to a worker.
    control.clear_chat_binding(session, &[], &[]).unwrap();
    assert!(
        control.record_foreground_hook_session_with_live_agy(
            session,
            worker_hook.as_bytes(),
            "agy",
            None,
            None,
        ),
        "background SYSTEM-only worker must not bind an unbound post-clear session"
    );
    assert_eq!(control.stored(session).unwrap().unwrap().session_id, None);

    fs::remove_dir_all(dir).ok();
}

#[test]
fn repair_agy_hijacked_binding_restores_parent_and_prunes_poisoned_cleared() {
    let dir = std::env::temp_dir().join(format!(
        "krill-agy-hijack-repair-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let agy_root = dir.join("antigravity-cli");
    let make_transcript = |conv_id: &str, line: &str| {
        let p = agy_root
            .join("brain")
            .join(conv_id)
            .join(".system_generated/logs/transcript_full.jsonl");
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, format!("{line}\n")).unwrap();
        p
    };

    let parent_tp = make_transcript(
        "conv-parent-real",
        r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"real bot prompt"}"#,
    );
    let worker1_tp = make_transcript(
        "conv-worker-a",
        r#"{"step_index":0,"source":"SYSTEM","type":"SYSTEM_MESSAGE","content":"worker a"}"#,
    );
    let worker2_tp = make_transcript(
        "conv-worker-b",
        r#"{"step_index":0,"source":"SYSTEM","type":"SYSTEM_MESSAGE","content":"worker b"}"#,
    );

    let control = Control::new(Some(&dir));
    let session = SessionId(42104);
    control
        .remember_session(
            session,
            &AgentLaunch {
                profile: "agy".into(),
                permission: Permission::Yolo,
            },
            Some("conv-worker-b".into()),
            b"/bots/bot-3".to_vec(),
            None,
        )
        .unwrap();
    control
        .remember_bot_instructions(session, "krill bot soul")
        .unwrap();
    control.bind_discovered_session(session, "conv-worker-b", Some(&worker2_tp));

    // Seed poisoned `<id>.cleared.json` containing the real parent + an earlier swarm worker.
    let poisoned = ClearedBindings {
        session_ids: vec!["conv-parent-real".into(), "conv-worker-a".into()],
        transcript_paths: vec![
            parent_tp.to_string_lossy().into_owned(),
            worker1_tp.to_string_lossy().into_owned(),
        ],
        cleared_at: Some(1_796_103_722),
        cleared_at_ms: Some(1_796_103_722_680),
    };
    fs::write(
        dir.join("agent-launches/42104.cleared.json"),
        serde_json::to_vec(&poisoned).unwrap(),
    )
    .unwrap();
    let reloaded = Control::new(Some(&dir));

    // Must refuse repairing to another SystemOnly worker.
    assert!(!reloaded.repair_agy_hijacked_binding(session, "conv-worker-a", &worker1_tp));

    // Repairing to the real presence-locked parent succeeds, restores metadata, and deletes the
    // fully-poisoned cleared sidecar.
    assert!(reloaded.repair_agy_hijacked_binding(session, "conv-parent-real", &parent_tp));
    let restored = reloaded.stored(session).unwrap().unwrap();
    assert_eq!(restored.session_id.as_deref(), Some("conv-parent-real"));
    assert_eq!(
        restored.transcript_path.as_deref(),
        Some(parent_tp.to_string_lossy().as_ref())
    );
    assert_eq!(restored.permission, Permission::Yolo);
    assert_eq!(restored.bot_instructions.as_deref(), Some("krill bot soul"));
    assert!(reloaded.cleared_bindings(session).is_empty());
    assert!(!dir.join("agent-launches/42104.cleared.json").exists());

    // Once bound to a real user transcript, repair_agy_hijacked_binding must refuse further changes.
    assert!(!reloaded.repair_agy_hijacked_binding(session, "conv-other", &parent_tp));

    fs::remove_dir_all(dir).ok();
}

#[test]
fn tier1_signed_rules_install_hot_reload_and_anti_rollback() {
    let dir = std::env::temp_dir().join(format!("tier1-rules-hotpatch-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    let control = Control::new(Some(&dir));

    // Without agent-rules.pub, install fails closed.
    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    let key = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
    let mut pub_hex = String::with_capacity(64);
    for b in key.public_key().as_ref() {
        use std::fmt::Write as _;
        write!(&mut pub_hex, "{b:02x}").unwrap();
    }
    let sign = |payload: &str| {
        let sig: [u8; 64] = key.sign(payload.as_bytes()).as_ref().try_into().unwrap();
        krill_proto::agent::rules::pack(payload.as_bytes(), &sig).unwrap()
    };

    let v2 = sign(
        r#"
version = 1
serial = 2
published_at = "2026-12-12T00:00:00Z"

[screen]
waiting_phrases = ["confirm deploy"]

[agent.custom_tool]
name = "Custom"
launch = ["custom-tool"]
"#,
    );
    assert!(control.install_signed_rules(&v2).is_err());

    // Configure trust anchor and install serial 2.
    fs::write(dir.join(PUBLIC_KEY_FILE_NAME), format!("{pub_hex}\n")).unwrap();
    let reply = control.install_signed_rules(&v2).unwrap();
    assert!(reply.updated);
    assert_eq!(reply.status.source, RulesSourceKind::Signed);
    assert_eq!(reply.status.serial, 2);
    assert_eq!(reply.status.signed_profiles, 1);
    assert!(
        control
            .agents()
            .unwrap()
            .profiles
            .contains_key("custom_tool")
    );

    // Anti-rollback rejects serial 1 while keeping serial 2 live.
    let v1 = sign("version = 1\nserial = 1\n");
    let err = control.install_signed_rules(&v1).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert_eq!(control.rules_status().serial, 2);

    // Tampered signature is rejected and keeps serial 2 intact.
    let mut tampered = v2.clone();
    *tampered.last_mut().unwrap() ^= 0xff;
    assert!(control.install_signed_rules(&tampered).is_err());
    assert_eq!(control.rules_status().serial, 2);

    // OSC 7577 resume argv persists atomically and clears on forget.
    control
        .remember_osc_resume_argv(
            SessionId(77),
            Some(vec!["claude".into(), "--resume".into(), "abc".into()]),
        )
        .unwrap();
    assert_eq!(
        control.osc_resume_argv(SessionId(77)),
        Some(vec!["claude".into(), "--resume".into(), "abc".into()])
    );
    control.forget(SessionId(77));
    assert_eq!(control.osc_resume_argv(SessionId(77)), None);

    fs::remove_dir_all(dir).ok();
}

#[test]
fn osc_resume_sweep_gc_claimed_transcripts_isolation_and_configured_agent_whitelist() {
    use std::time::{Duration, SystemTime};

    let dir = std::env::temp_dir().join(format!(
        "krill-osc-resume-gc-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(dir.join("agent-launches")).unwrap();
    let control = Control::new(Some(&dir));

    // 1. `.osc-resume.json` is swept when expired and not kept/cold/hibernated, while kept or
    //    cold-history sessions preserve their `.osc-resume.json`.
    for sid in [10_u64, 11, 12] {
        control
            .remember_osc_resume_argv(
                SessionId(sid),
                Some(vec!["claude".into(), "--resume".into(), format!("s-{sid}")]),
            )
            .unwrap();
    }
    fs::create_dir_all(dir.join("sessions/11.noindex")).unwrap();
    let later = SystemTime::now() + Duration::from_hours(8 * 24);
    control.sweep(&[SessionId(10)], later).unwrap();
    assert!(
        control.osc_resume_argv(SessionId(10)).is_some(),
        "kept session must retain .osc-resume.json"
    );
    assert!(
        control.osc_resume_argv(SessionId(11)).is_some(),
        "cold history session must retain .osc-resume.json"
    );
    assert_eq!(
        control.osc_resume_argv(SessionId(12)),
        None,
        "expired orphan .osc-resume.json must be garbage-collected by sweep"
    );

    // 2. `claimed_transcripts` filters `.osc-resume.json`, `.fallback.json`, and `.cleared.json`
    //    BEFORE `.take(512)` so sidecar metadata files cannot starve the 512-session scan budget.
    for i in 1_000..1_220_u64 {
        fs::write(
            dir.join(format!("agent-launches/{i}.osc-resume.json")),
            br#"["claude","--resume","x"]"#,
        )
        .unwrap();
        fs::write(
            dir.join(format!("agent-launches/{i}.fallback.json")),
            br#""fb-id""#,
        )
        .unwrap();
        fs::write(
            dir.join(format!("agent-launches/{i}.cleared.json")),
            br#"{"session_ids":["old"]}"#,
        )
        .unwrap();
    }
    let real_sid = SessionId(9_999);
    let tp = "/tmp/claimed-osc-isolation.jsonl";
    control
        .remember_session(
            real_sid,
            &AgentLaunch {
                profile: "claude".into(),
                permission: Permission::Manual,
            },
            Some("claimed-conv-9999".into()),
            b"/work".to_vec(),
            None,
        )
        .unwrap();
    control.bind_discovered_session(real_sid, "claimed-conv-9999", Some(Path::new(tp)));
    let (claimed_ids, claimed_paths) = control.claimed_transcripts(SessionId(1));
    assert!(
        claimed_ids.contains("claimed-conv-9999"),
        "sidecar files must not evict real launch records from the 512-entry scan budget"
    );
    assert!(claimed_paths.contains(Path::new(tp)));

    // 3. `is_configured_agent_program` allows built-in, signed-rules, and user `agents.toml`
    //    agent programs (matching full path or lowercase basename without `.exe`/`.cmd`) and
    //    rejects arbitrary unregistered binaries.
    assert!(control.is_configured_agent_program("claude"));
    assert!(control.is_configured_agent_program("CLAUDE.EXE"));
    assert!(control.is_configured_agent_program(r"C:\Users\dev\AppData\Roaming\npm\codex.cmd"));
    assert!(control.is_configured_agent_program("/usr/local/bin/agy"));
    assert!(!control.is_configured_agent_program("unregistered-tool"));
    assert!(!control.is_configured_agent_program("/tmp/arbitrary-binary"));
    assert!(!control.is_configured_agent_program("aider"));

    write_signed(&dir, SIGNED_PAYLOAD);
    assert!(
        control.is_configured_agent_program("aider"),
        "signed rules profile program must be whitelisted"
    );
    fs::write(
        dir.join(FILE_NAME),
        "[agent.custom]\nname = 'Custom'\nlaunch = ['/opt/agents/my-bot']\n",
    )
    .unwrap();
    assert!(control.is_configured_agent_program("/opt/agents/my-bot"));
    assert!(control.is_configured_agent_program("my-bot.exe"));
    assert!(!control.is_configured_agent_program("still-unregistered"));

    fs::remove_dir_all(dir).ok();
}
