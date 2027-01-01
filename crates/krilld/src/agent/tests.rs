//! MK-037: YOLO는 토글 시만, 자식 env에 내부 값 없음, preflight 안내와 실제 실행.

use krill_proto::os::ffi::OsStrExt;
use std::ffi::OsStr;
use std::process::{Command, Output, Stdio};

use krill_proto::agent::Agents;

use super::*;
use crate::sys::User;

fn kv(k: &str, v: &str) -> (Vec<u8>, Vec<u8>) {
    (k.as_bytes().to_vec(), v.as_bytes().to_vec())
}

fn user() -> User {
    User {
        name: b"owen".to_vec(),
        home: b"/Users/owen".to_vec(),
        shell: b"/bin/zsh".to_vec(),
    }
}

/// Orca·Claude Code·krill 개발 셸 안에서 krilld가 떴을 때 섞여 있을 법한 내부 값.
fn polluted() -> Vec<(Vec<u8>, Vec<u8>)> {
    vec![
        kv("KRILL_STATE_DIR", "/tmp/krill"),
        kv("MK_PANE_ID", "7"),
        kv("ORCA_TERMINAL_HANDLE", "term_x"),
        kv("ORCA_AGENT_HOOK_TOKEN", "secret"),
        kv("CLAUDECODE", "1"),
        kv("CLAUDE_CODE_ENTRYPOINT", "cli"),
        kv("ANTHROPIC_API_KEY", "sk-ant-x"),
        kv("PATH", "/polluted/bin:/usr/bin"),
        kv("TMPDIR", "/var/folders/x/T/"),
    ]
}

fn claude(permission: Permission) -> Launch {
    let agents = Agents::load(None).unwrap();
    let login = Shell::Login.launch_with(Some(&user()), polluted());
    wrap(&agents.profiles["claude"], permission, login)
}

#[test]
fn argv_goes_through_login_interactive_shell() {
    let l = claude(Permission::Manual);
    let argv: Vec<_> = l.argv.iter().map(|a| String::from_utf8_lossy(a)).collect();
    assert_eq!(argv[..4], ["/bin/zsh", "-l", "-i", "-c"]);
    assert_eq!(argv[5], "mk-agent");
    assert!(argv[6].contains("claude.ai/install.sh"));
    assert_eq!(argv[7..], ["claude"]);
}

#[test]
fn yolo_only_when_toggled() {
    let flag = b"--dangerously-skip-permissions".as_slice();
    assert!(!claude(Permission::Manual).argv.iter().any(|a| a == flag));
    assert_eq!(claude(Permission::Yolo).argv.last().unwrap(), flag);
}

#[test]
fn child_env_has_no_internal_values() {
    let l = claude(Permission::Yolo);
    let keys: Vec<_> = l
        .env
        .iter()
        .map(|(k, _)| String::from_utf8_lossy(k))
        .collect();
    for k in &keys {
        assert!(
            !["MK_", "ORCA_", "CLAUDE", "ANTHROPIC_"]
                .iter()
                .any(|p| k.starts_with(p)),
            "내부 값 누출: {k}"
        );
    }
    // 셸 실행과 같은 환경이다(에이전트용으로 더하는 값 없음).
    assert_eq!(
        l.env,
        Shell::Login.launch_with(Some(&user()), polluted()).env
    );
}

/// 만들어진 argv를 실제 zsh로 돌린다. 사용자 rc 대신 빈 ZDOTDIR을 쓴다.
fn run(profile: &Profile) -> Output {
    let dir = std::env::temp_dir().join(format!("mk037-zdot-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut l = wrap(
        profile,
        Permission::Manual,
        Shell::Login.launch_with(Some(&user()), polluted()),
    );
    l.env
        .push((b"ZDOTDIR".to_vec(), dir.as_os_str().as_bytes().to_vec()));
    let (prog, args) = l.argv.split_first().unwrap();
    Command::new(OsStr::from_bytes(prog))
        .args(args.iter().map(|a| OsStr::from_bytes(a)))
        .env_clear()
        .envs(
            l.env
                .iter()
                .map(|(k, v)| (OsStr::from_bytes(k), OsStr::from_bytes(v))),
        )
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn profile(launch: &[&str]) -> Profile {
    Profile {
        name: "test".into(),
        launch: launch.iter().map(|s| (*s).to_owned()).collect(),
        yolo_args: vec![],
        install: "brew install mk-nope".into(),
        install_windows: String::new(),
        env: std::collections::BTreeMap::new(),
    }
}

#[test]
fn preflight_prints_install_hint_when_missing() {
    let out = run(&profile(&["mk-037-no-such-agent", "--x"]));
    assert_eq!(out.status.code(), Some(127));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("mk-037-no-such-agent: not installed. install: brew install mk-nope"),
        "{err}"
    );
}

#[test]
fn installed_agent_is_execed_with_args() {
    let out = run(&profile(&["/bin/echo", "mk-ok", "it's \"quoted\""]));
    assert!(out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("mk-ok it's \"quoted\""),
        "{out:?}"
    );
}

/// 에이전트가 실패 코드로 끝나도 세션은 로그인 셸로 이어진다. 여기선 stdin이 비어 셸이 바로 0으로 끝난다.
#[test]
fn agent_exit_falls_back_to_login_shell() {
    let out = run(&profile(&["/bin/sh", "-c", "echo mk-agent-done; exit 3"]));
    assert!(out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("mk-agent-done"),
        "{out:?}"
    );
}

#[test]
fn selected_credentials_win_over_login_rc_and_custom_profile_environment() {
    use std::os::unix::fs::PermissionsExt as _;
    let root = std::env::temp_dir().join(format!("krill-account-rc-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    std::fs::create_dir_all(&root).unwrap();
    let exe = root.join("codex");
    std::fs::write(&exe, "#!/bin/sh\nprintf '%s\\n' \"$CODEX_HOME\" \"${OPENAI_API_KEY-unset}\" \"${KRILL_ACCOUNT_DIR-unset}\"\n").unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(
        root.join(".zshrc"),
        "export CODEX_HOME=/wrong/from-rc OPENAI_API_KEY=wrong-from-rc\n",
    )
    .unwrap();
    let mut profile = profile(&[exe.to_str().unwrap()]);
    profile
        .env
        .insert("CODEX_HOME".into(), "/wrong/from-profile".into());
    profile
        .env
        .insert("OPENAI_API_KEY".into(), "wrong-from-profile".into());
    for dir in [root.join("selected").display().to_string(), String::new()] {
        let pinned = LaunchAccount {
            id: "codex-selected".into(),
            env_key: "CODEX_HOME".into(),
            dir,
        };
        let mut login = Shell::Login.launch_with(Some(&user()), polluted());
        login
            .env
            .push((b"ZDOTDIR".to_vec(), root.as_os_str().as_bytes().to_vec()));
        let applied = apply_account_env(&mut login, &profile, Some(&root), Some(&pinned));
        let launch = wrap_account(&profile, Permission::Manual, login, applied.as_ref());
        let (program, args) = launch.argv.split_first().unwrap();
        let out = Command::new(OsStr::from_bytes(program))
            .args(args.iter().map(|a| OsStr::from_bytes(a)))
            .env_clear()
            .envs(
                launch
                    .env
                    .iter()
                    .map(|(k, v)| (OsStr::from_bytes(k), OsStr::from_bytes(v))),
            )
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            format!("{}\nunset\nunset\n", pinned.dir)
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

/// OWE-503: 설치가 끝난 receipt의 고정 명령만 `-c` hook으로, 프로그램 바로 뒤에 붙인다.
#[test]
fn codex_hooks_follow_complete_receipt_only() {
    let dir = std::env::temp_dir().join(format!("mk503-codex-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(dir.join("hooks")).unwrap();
    let agents = Agents::load(None).unwrap();
    let codex = &agents.profiles["codex"];
    let receipt = |complete: bool| {
        let r = serde_json::json!({"agent": "codex", "complete": complete, "changes": [],
            "codex": {"path": "/x/config.toml", "command": "fixed 'cmd'", "added": {}}});
        std::fs::write(hooks::receipt(&dir, Agent::Codex), r.to_string()).unwrap();
    };
    assert!(
        codex_hooks(codex, Some(&dir), &[]).unwrap().is_none(),
        "no receipt"
    );
    receipt(false);
    assert!(
        codex_hooks(codex, Some(&dir), &[]).unwrap().is_none(),
        "interrupted install"
    );
    receipt(true);
    let hooked = codex_hooks(codex, Some(&dir), &[]).unwrap().unwrap();
    let mut want = vec!["codex".to_owned()];
    want.extend(hooks::codex_args("fixed 'cmd'"));
    want.extend(codex.launch[1..].iter().cloned());
    assert_eq!(hooked.launch, want);
    let filtered = serde_json::json!({"agent":"codex","complete":true,"codex":{
    "command":"fixed 'cmd'","added":{
        "/<session-flags>/config.toml:permission_request:0:0":{"trusted_hash":"sha256:permission"},
        "/<session-flags>/config.toml:post_tool_use:0:0":{"trusted_hash":"sha256:post"}
    }}});
    std::fs::write(hooks::receipt(&dir, Agent::Codex), filtered.to_string()).unwrap();
    let filtered = codex_hooks(codex, Some(&dir), &[]).unwrap().unwrap();
    assert!(
        filtered
            .launch
            .iter()
            .any(|a| a.starts_with("hooks.PermissionRequest="))
    );
    assert!(
        filtered
            .launch
            .iter()
            .any(|a| a.starts_with("hooks.PostToolUse="))
    );
    assert!(
        !filtered
            .launch
            .iter()
            .any(|a| a.starts_with("hooks.PreToolUse="))
    );
    assert!(
        codex_hooks(&agents.profiles["claude"], Some(&dir), &[])
            .unwrap()
            .is_none()
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// Codex trust는 `CODEX_HOME`마다 따로다. 실행 env가 PREFLIGHT처럼 가리키는 홈만 갱신 대상이다.
#[test]
fn codex_trust_home_follows_launch_env_like_preflight() {
    let env = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| kv(k, v)).collect::<Vec<_>>();
    // 선택 계정 프로필이 상속된 CODEX_HOME을 대신한다.
    assert_eq!(
        codex::launch_home(&env(&[
            ("CODEX_HOME", "/inherited"),
            ("KRILL_ACCOUNT_PROVIDER", "codex"),
            ("KRILL_ACCOUNT_DIR", "/account")
        ])),
        Some(PathBuf::from("/account"))
    );
    // 호스트 기본 계정은 PREFLIGHT가 CODEX_HOME을 지우므로 설치기 몫이다.
    assert_eq!(
        codex::launch_home(&env(&[
            ("CODEX_HOME", "/inherited"),
            ("KRILL_ACCOUNT_PROVIDER", "codex"),
            ("KRILL_ACCOUNT_DIR", "")
        ])),
        None
    );
    // 계정이 Codex를 맡지 않으면 프로필 env의 홈을 쓴다.
    assert_eq!(
        codex::launch_home(&env(&[("CODEX_HOME", "/custom")])),
        Some(PathBuf::from("/custom"))
    );
    assert_eq!(codex::launch_home(&[]), None);
    // 실제 재개 실행 env도 선택 계정 홈을 가리킨다.
    let state = std::env::temp_dir().join(format!("kd-codex-home-{}", std::process::id()));
    std::fs::create_dir_all(&state).unwrap();
    let agents = Agents::load(None).unwrap();
    let pinned = LaunchAccount {
        id: "codex-selected".into(),
        env_key: "CODEX_HOME".into(),
        dir: "/selected/codex".into(),
    };
    let (launch, _, _) = resume_in(
        &agents.profiles["codex"],
        Permission::Manual,
        krill_proto::SessionId(31),
        Some(&state),
        Some("codex-sid"),
        Some(&pinned),
    )
    .unwrap();
    assert_eq!(
        codex::launch_home(&launch.env),
        Some(PathBuf::from("/selected/codex"))
    );
    // 프로필 env는 계정 적용 때 이미 들어가 있고, 계정이 Codex를 맡으면 PREFLIGHT처럼 계정 홈이 이긴다.
    let mut custom = profile(&["codex"]);
    custom
        .env
        .insert("CODEX_HOME".into(), "/profile/custom".into());
    let (launch, _, _) = resume_in(
        &custom,
        Permission::Manual,
        krill_proto::SessionId(32),
        Some(&state),
        Some("codex-sid"),
        Some(&pinned),
    )
    .unwrap();
    assert_eq!(
        codex::launch_home(&launch.env),
        Some(PathBuf::from("/selected/codex"))
    );
    std::fs::remove_dir_all(state).ok();
}

/// 계정 홈은 그 홈의 Codex가 receipt 명령으로 계산한 해시를 받는다. receipt 홈·호스트는 쓰지 않고,
/// 확인한 홈은 `config.toml`이 바뀔 때만 다시 묻는다.
#[test]
fn codex_trust_refreshes_selected_home_only_and_rechecks_after_config_changes() {
    use std::os::unix::fs::PermissionsExt as _;
    let root = std::fs::canonicalize(std::env::temp_dir())
        .unwrap()
        .join(format!("kd-codex-trust-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    let bin = root.join("bin");
    let host = root.join("home/.codex");
    let account = root.join("account");
    for dir in [&bin, &host, &account] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let fake = include_str!("../../../krill/tests/fixtures/mk413-codex.py");
    let codex_exe = bin.join("codex");
    let install = || {
        std::fs::write(&codex_exe, fake).unwrap();
        std::fs::set_permissions(&codex_exe, std::fs::Permissions::from_mode(0o700)).unwrap();
    };
    install();
    let receipt_config = host.join("config.toml");
    std::fs::write(&receipt_config, "# installer owned\n").unwrap();
    let command = "fixed 'cmd'";
    let search = Some(bin.as_os_str());
    let refresh =
        |home: &Path| codex::ensure_trust_in(home, &host, Some(&receipt_config), command, search);

    assert!(
        !refresh(&host).unwrap(),
        "receipt home belongs to the installer"
    );
    assert_eq!(
        std::fs::read_to_string(&receipt_config).unwrap(),
        "# installer owned\n"
    );
    assert!(refresh(&account).unwrap());
    let config = account.join("config.toml");
    let trusted = std::fs::read_to_string(&config).unwrap();
    assert_eq!(
        trusted.matches("[hooks.state.").count(),
        Agent::Codex.events().len()
    );
    // 확인한 홈은 Codex 프로세스 없이 넘어간다.
    std::fs::remove_file(&codex_exe).unwrap();
    assert!(!refresh(&account).unwrap());
    // 설정이 바뀌면 다시 묻는다. 실패는 잠깐만 기억하고, 설정이 그대로여도 곧 다시 묻는다.
    std::fs::write(&config, "model = 'user edit'\n").unwrap();
    assert_eq!(
        refresh(&account).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    assert_eq!(
        refresh(&account).unwrap_err().raw_os_error(),
        Some(libc::EBUSY)
    );
    install();
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(refresh(&account).unwrap());
    let value: toml::Value = toml::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
    assert_eq!(value["model"].as_str(), Some("user edit"));
    assert_eq!(
        value["hooks"]["state"].as_table().unwrap().len(),
        Agent::Codex.events().len()
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn second_codex_trust_check_waits_for_the_one_in_progress() {
    let root = std::fs::canonicalize(std::env::temp_dir())
        .unwrap()
        .join(format!("kd-codex-wait-{}", std::process::id()));
    let (host, account) = (root.join("host"), root.join("account"));
    for dir in [&host, &account] {
        std::fs::create_dir_all(dir).unwrap();
    }
    codex::set_checking_for_test(&account, None);
    let finisher = {
        let account = account.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(150));
            codex::set_checking_for_test(&account, Some("cmd"));
        })
    };
    let waited = codex::ensure_trust_in(&account, &host, None, "cmd", None);
    finisher.join().unwrap();
    std::fs::remove_dir_all(root).ok();
    assert!(!waited.unwrap(), "waiter reuses the finished trust");
}

#[test]
fn pane_env_has_pane_id() {
    let env = pane_env(krill_proto::SessionId(42));
    assert_eq!(env[0], kv("MK_PANE_ID", "42"));
    assert!(env.contains(&kv("HERDR_ENV", "1")));
    assert!(env.contains(&kv("PI_CLIPBOARD_OSC52", "1")));
    assert!(super::ZSH_ACCOUNT_SYNC_ENV.contains("PI_CLIPBOARD_OSC52=1"));
}

#[test]
fn pane_env_passes_state_dir() {
    let env = pane_env_in(krill_proto::SessionId(7), Some(Path::new("/s")));
    assert!(env.contains(&kv("MK_PANE_ID", "7")));
    assert!(env.contains(&kv("KRILL_STATE_DIR", "/s")));
    let (_, executable) = env.iter().find(|(key, _)| key == b"KRILL_CLI").unwrap();
    assert!(Path::new(OsStr::from_bytes(executable)).is_absolute());
}

#[test]
fn resume_in_builds_claude_and_codex_resume_commands() {
    let dir = std::env::temp_dir().join(format!("mk052-resume-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(dir.join("hooks")).unwrap();
    let agents = Agents::load(None).unwrap();
    let claude_exe = dir.join("claude");
    std::fs::write(&claude_exe, "#!/bin/sh\nprintf '2.1.299\\n'\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&claude_exe, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    let r = serde_json::json!({"agent": "codex", "complete": true, "changes": [],
        "codex": {"path": "/x/config.toml", "command": "fixed 'cmd'", "added": {}}});
    std::fs::write(hooks::receipt(&dir, Agent::Codex), r.to_string()).unwrap();

    let (codex_with_id, sid, _) = resume_in(
        &agents.profiles["codex"],
        Permission::Yolo,
        krill_proto::SessionId(9),
        Some(&dir),
        Some("codex-sid-1"),
        None,
    )
    .unwrap();
    assert_eq!(sid.as_deref(), Some("codex-sid-1"));
    let argv: Vec<_> = codex_with_id
        .argv
        .iter()
        .map(|a| String::from_utf8_lossy(a))
        .collect();
    assert_eq!(
        &argv[argv.len() - 3..],
        [
            "--dangerously-bypass-approvals-and-sandbox",
            "resume",
            "codex-sid-1"
        ]
    );

    let (codex_plain, sid_none, _) = resume_in(
        &agents.profiles["codex"],
        Permission::Manual,
        krill_proto::SessionId(10),
        Some(&dir),
        None,
        None,
    )
    .unwrap();
    assert_eq!(sid_none, None);
    let tail: Vec<_> = codex_plain
        .argv
        .iter()
        .rev()
        .take(2)
        .rev()
        .map(Vec::as_slice)
        .collect();
    assert_eq!(tail, [b"resume".as_slice(), b"--last".as_slice()]);

    let mut claude_prof = agents.profiles["claude"].clone();
    claude_prof.launch = vec![claude_exe.to_str().unwrap().into()];
    let (claude_resumed, claude_sid, _) = resume_in(
        &claude_prof,
        Permission::Yolo,
        krill_proto::SessionId(11),
        Some(&dir),
        Some("11111111-2222-4333-8444-555555555555"),
        None,
    )
    .unwrap();
    assert_eq!(
        claude_sid.as_deref(),
        Some("11111111-2222-4333-8444-555555555555")
    );
    let claude_argv: Vec<_> = claude_resumed
        .argv
        .iter()
        .map(|a| String::from_utf8_lossy(a))
        .collect();
    assert_eq!(
        &claude_argv[claude_argv.len() - 1..],
        ["--resume=11111111-2222-4333-8444-555555555555"]
    );

    let (agy_with_id, agy_sid, _) = resume_in(
        &agents.profiles["agy"],
        Permission::Yolo,
        krill_proto::SessionId(12),
        Some(&dir),
        Some("conv-123"),
        None,
    )
    .unwrap();
    assert_eq!(agy_sid.as_deref(), Some("conv-123"));
    let agy_argv: Vec<_> = agy_with_id
        .argv
        .iter()
        .map(|a| String::from_utf8_lossy(a))
        .collect();
    assert_eq!(
        &agy_argv[agy_argv.len() - 3..],
        [
            "--dangerously-skip-permissions",
            "--conversation",
            "conv-123"
        ]
    );

    let (agy_plain, agy_sid_none, _) = resume_in(
        &agents.profiles["agy"],
        Permission::Manual,
        krill_proto::SessionId(13),
        Some(&dir),
        None,
        None,
    )
    .unwrap();
    assert_eq!(agy_sid_none, None);
    assert_eq!(agy_plain.argv.last().unwrap().as_slice(), b"-c");

    let home = dir.join("home");
    let ws = dir.join("workspace");
    std::fs::create_dir_all(&ws).unwrap();
    super::pre_trust_workspace_in(&home, &ws).unwrap();
    let settings_text =
        std::fs::read_to_string(home.join(".gemini/antigravity-cli/settings.json")).unwrap();
    let settings: serde_json::Value = serde_json::from_str(&settings_text).unwrap();
    let trusted = settings["trustedWorkspaces"].as_array().unwrap();
    assert!(trusted.contains(&serde_json::Value::String(
        ws.to_string_lossy().into_owned()
    )));

    std::fs::remove_dir_all(&dir).ok();
}

/// K-09: 병렬 워커 기동 때 trust 추가분이 유실되지 않는다.
#[test]
fn concurrent_trust_updates_keep_all_workspaces() {
    use std::sync::{Arc, Barrier};

    let dir = std::env::temp_dir().join(format!("mk-trust-race-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let home = dir.join("home");
    let barrier = Arc::new(Barrier::new(8));
    let handles: Vec<_> = (0..8)
        .map(|n| {
            let (dir, home, barrier) = (dir.clone(), home.clone(), Arc::clone(&barrier));
            std::thread::spawn(move || {
                let ws = dir.join(format!("ws-{n}"));
                std::fs::create_dir_all(&ws).unwrap();
                barrier.wait();
                super::pre_trust_workspace_in(&home, &ws)
            })
        })
        .collect();
    for handle in handles {
        handle.join().unwrap().unwrap();
    }
    let settings: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(home.join(".gemini/antigravity-cli/settings.json")).unwrap(),
    )
    .unwrap();
    let trusted = settings["trustedWorkspaces"].as_array().unwrap();
    // macOS `/tmp`(`TMPDIR`)는 `/private` 심링크라 원문·정규 경로 두 형태가 들어간다. 어느 쪽이든
    // 8개 워크스페이스가 하나도 유실되지 않아야 한다(잠금 전에는 읽기-수정-쓰기 경합으로 빠졌다).
    assert!(trusted.len() >= 8, "{trusted:?}");
    for n in 0..8 {
        let ws = dir.join(format!("ws-{n}"));
        let raw = ws.to_string_lossy().into_owned();
        let canonicalized = std::fs::canonicalize(&ws)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(
            trusted.contains(&serde_json::Value::String(raw.clone()))
                || trusted.contains(&serde_json::Value::String(canonicalized.clone())),
            "ws-{n} lost: {trusted:?}"
        );
    }

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn resume_rejects_invalid_ids_from_older_metadata() {
    let agents = Agents::load(None).unwrap();
    for name in ["claude", "codex", "agy"] {
        for id in ["--help", "bad/path", "two words", ""] {
            assert!(
                resume_in(
                    &agents.profiles[name],
                    Permission::Manual,
                    krill_proto::SessionId(1),
                    None,
                    Some(id),
                    None
                )
                .is_err(),
                "{name}: {id:?}"
            );
        }
    }
}

#[test]
fn profile_env_and_args_reach_launch_and_resume() {
    let mut p = profile(&["mk-657-agent", "--extra", "x y"]);
    p.env.insert("PATH".into(), "/mk657/bin".into());
    p.env.insert("MK657_KEY".into(), "v=1".into());
    let session = krill_proto::SessionId(657);
    let (launched, _, _) = launch_in(&p, Permission::Manual, session, None).unwrap();
    let (resumed, _, _) = resume_in(&p, Permission::Manual, session, None, None, None).unwrap();
    for l in [launched, resumed] {
        assert_eq!(
            l.argv[l.argv.len() - 3..],
            [
                b"mk-657-agent".to_vec(),
                b"--extra".to_vec(),
                b"x y".to_vec()
            ]
        );
        let path: Vec<_> = l.env.iter().filter(|(k, _)| k == b"PATH").collect();
        assert_eq!(path, [&kv("PATH", "/mk657/bin")], "기존 PATH 위에 덮어쓴다");
        assert!(l.env.contains(&kv("MK657_KEY", "v=1")));
    }
}

/// OWE-706/721: Codex는 선택 `CODEX_HOME`, agy는 선택 프로필 `.gemini` 폴더로 재개한다.
#[test]
fn codex_and_agy_resume_use_selected_profile() {
    let state = std::env::temp_dir().join(format!("owe721-agent-{}", std::process::id()));
    std::fs::create_dir_all(&state).unwrap();
    for (program, key, expected_dir) in [
        ("codex", "CODEX_HOME", Some("/fixture/account-b")),
        ("agy", "ANTIGRAVITY_CLI_HOME", Some("/fixture/account-b")),
        (
            "antigravity",
            "ANTIGRAVITY_CLI_HOME",
            Some("/fixture/account-b"),
        ),
    ] {
        let p = profile(&[program]);
        let provider = ProviderKind::parse(program).unwrap();
        let selected = LaunchAccount {
            id: "account-b".into(),
            env_key: key.into(),
            dir: "/fixture/account-b".into(),
        };
        let (launch, _, recorded) = resume_in(
            &p,
            Permission::Manual,
            krill_proto::SessionId(721),
            Some(&state),
            Some("0199f6c0-1234-7000-8000-000000000158"),
            Some(&selected),
        )
        .unwrap();
        let env: Vec<_> = launch
            .env
            .iter()
            .filter(|(k, _)| k == key.as_bytes())
            .collect();
        if let Some(dir) = expected_dir {
            if provider == ProviderKind::Antigravity {
                assert!(env.is_empty());
                assert!(
                    !launch
                        .argv
                        .iter()
                        .any(|arg| arg.starts_with(b"--gemini_dir="))
                );
                assert!(!launch.env.iter().any(|(k, _)| k == b"SSH_CONNECTION"));
            } else {
                assert_eq!(env, [&kv(key, dir)]);
            }
            assert_eq!(recorded, Some(selected));
            let resume_arg = if provider == ProviderKind::Antigravity {
                b"--conversation".as_slice()
            } else {
                b"resume".as_slice()
            };
            assert!(launch.argv.iter().any(|arg| arg == resume_arg));
        } else {
            assert!(env.is_empty());
        }
    }
    // Explicit account selection wins over stale profile and inherited credentials.
    let mut p = profile(&["codex"]);
    p.env
        .insert("CODEX_HOME".into(), "/fixture/override".into());
    let mut login =
        Shell::Login.launch_with(Some(&user()), vec![kv("CODEX_HOME", "/fixture/inherited")]);
    apply_account_env(
        &mut login,
        &p,
        Some(&state),
        Some(&LaunchAccount {
            id: "b".into(),
            env_key: "CODEX_HOME".into(),
            dir: "/fixture/account-b".into(),
        }),
    );
    assert_eq!(
        login
            .env
            .iter()
            .filter(|(k, _)| k == b"CODEX_HOME")
            .collect::<Vec<_>>(),
        [&kv("CODEX_HOME", "/fixture/account-b")]
    );
    std::fs::remove_dir_all(state).unwrap();
}

#[test]
fn opencode_account_uses_xdg_data_and_state_profile_directories() {
    let profile = profile(&["opencode"]);
    let selected = LaunchAccount {
        id: "opencode-one".into(),
        env_key: "OPENCODE_CONFIG_DIR".into(),
        dir: "/fixture/opencode-one".into(),
    };
    let mut login = Launch {
        argv: Vec::new(),
        env: vec![kv("OPENCODE_CONFIG_DIR", "/stale")],
    };
    apply_account_env(&mut login, &profile, None, Some(&selected));
    assert!(
        login
            .env
            .contains(&kv("XDG_DATA_HOME", "/fixture/opencode-one/data"))
    );
    assert!(
        login
            .env
            .contains(&kv("XDG_STATE_HOME", "/fixture/opencode-one/state"))
    );
    assert!(login.env.contains(&kv("OPENCODE_DB", "opencode.db")));
    assert!(
        !login
            .env
            .iter()
            .any(|(key, _)| key == b"OPENCODE_CONFIG_DIR")
    );
}

#[test]
fn agy_keychain_account_recorded_with_host_dir_keeps_keychain_storage() {
    let host = accounts::host_default_dir(&accounts::default_home(), ProviderKind::Antigravity);
    let recorded = LaunchAccount {
        id: "vault-account".into(),
        env_key: "ANTIGRAVITY_CLI_HOME".into(),
        dir: host.display().to_string(),
    };
    let mut login = Launch {
        argv: Vec::new(),
        env: Vec::new(),
    };
    let applied = apply_account_env(&mut login, &profile(&["agy"]), None, Some(&recorded));
    assert_eq!(
        applied.map(|a| (a.id, a.dir)),
        Some(("vault-account".into(), String::new()))
    );
    assert!(
        login.env.contains(&kv("KRILL_ACCOUNT_DIR", "")),
        "{:?}",
        login.env
    );
}

#[test]
fn agy_workspace_trust_is_written_inside_selected_profile() {
    let root = std::env::temp_dir().join(format!("owe706-agy-trust-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    let profile_dir = root.join("profile");
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let account = LaunchAccount {
        id: "agy-one".into(),
        env_key: "ANTIGRAVITY_CLI_HOME".into(),
        dir: profile_dir.display().to_string(),
    };
    let agents = Agents::load(None).unwrap();
    super::pre_trust_workspace(
        &agents.profiles["agy"],
        workspace.as_os_str().as_encoded_bytes(),
        Some(&account),
    );
    let path = profile_dir.join(".gemini/antigravity-cli/settings.json");
    let settings: serde_json::Value =
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert!(
        settings["trustedWorkspaces"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == workspace.to_str().unwrap())
    );
    assert!(!root.join(".gemini/antigravity-cli/settings.json").exists());
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn agy_hidden_flag_guard_uses_only_temporary_home_and_profile() {
    use std::os::unix::fs::PermissionsExt as _;

    let root = std::env::temp_dir().join(format!("owe706-agy-guard-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    std::fs::create_dir_all(&root).unwrap();
    let exe = root.join("agy");
    std::fs::write(
        &exe,
        "#!/bin/sh\ntest -d \"$HOME\" && test \"$SSH_CONNECTION\" = krill && test \"$AGY_CLI_FORCE_FILE_TOKEN_STORAGE\" = 1 && case \"$1\" in --gemini_dir=*) test \"$2 $3\" = 'mcp list' ;; *) exit 1 ;; esac\n",
    )
    .unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(super::agy_gemini_dir_supported_with(&exe, &root));
    assert!(!root.exists());
}

/// OWE-901: 가드 결과는 (실행 경로, mtime, 버전) 키로 캐시돼 같은 바이너리는 다시 실행하지 않는다.
#[test]
fn agy_guard_result_is_cached_per_binary_and_version() {
    use std::os::unix::fs::PermissionsExt as _;

    let root = std::env::temp_dir().join(format!("owe901-agy-guard-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    std::fs::create_dir_all(&root).unwrap();
    super::clear_agy_guard_cache_for_tests();
    let before = super::agy_guard_cache_len_for_tests();
    let exe = root.join("agy");
    let counter = root.join("calls");
    std::fs::write(
        &exe,
        format!(
            "#!/bin/sh\necho x >> '{}'\nif [ \"$1\" = '--version' ]; then echo 'agy 1.2.0'; exit 0; fi\ntest -d \"$HOME\" && test \"$SSH_CONNECTION\" = krill && test \"$AGY_CLI_FORCE_FILE_TOKEN_STORAGE\" = 1 && case \"$1\" in --gemini_dir=*) test \"$2 $3\" = 'mcp list' ;; *) exit 1 ;; esac\n",
            counter.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
    // 1회차: `--version` + `mcp list` 2회 실행.
    assert!(super::agy_gemini_dir_supported_cached(&exe));
    assert_eq!(super::agy_guard_cache_len_for_tests(), before + 1);
    assert_eq!(
        std::fs::read_to_string(&counter).unwrap().lines().count(),
        2
    );
    // 2회차: 캐시 적중이라 추가 실행 없음.
    assert!(super::agy_gemini_dir_supported_cached(&exe));
    assert_eq!(
        std::fs::read_to_string(&counter).unwrap().lines().count(),
        2
    );
    super::clear_agy_guard_cache_for_tests();
    std::fs::remove_dir_all(root).unwrap();
}

/// OWE-698: 실행 뒤 계정을 바꿔도 재개는 실행 당시 계정 프로필로 이어 간다.
/// 기록 계정 폴더가 없어지면 대화가 든 프로필, 호스트 기본 기록이면 env를 덮어쓰지 않는다.
#[test]
fn resume_keeps_launch_account_after_switch() {
    use krill_proto::usage::ProviderKind;
    let dir = std::env::temp_dir().join(format!("owe698-resume-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    // 실제 홈을 쓰므로 프로비저닝(기본 켜짐)이 ~/.claude를 링크하지 않게 끈다.
    std::fs::write(dir.join("accounts.toml"), "provisioning = false\n").unwrap();
    let home = accounts::default_home();
    let id_of = |label: &str, dir_path: &Path| {
        accounts::add_account(
            &home,
            Some(&dir),
            ProviderKind::Claude,
            label,
            None,
            dir_path.to_str().unwrap(),
        )
        .unwrap()
        .accounts
        .into_iter()
        .find(|a| a.label == label)
        .unwrap()
        .id
    };
    let (a_dir, b_dir) = (dir.join("profile-a"), dir.join("profile-b"));
    std::fs::create_dir_all(&a_dir).unwrap();
    std::fs::create_dir_all(&b_dir).unwrap();
    let (a, b) = (id_of("A", &a_dir), id_of("B", &b_dir));
    accounts::switch_account(&home, Some(&dir), ProviderKind::Claude, &a).unwrap();

    let claude_exe = dir.join("claude");
    std::fs::write(&claude_exe, "#!/bin/sh\nprintf '2.1.299\\n'\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&claude_exe, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut claude = Agents::load(None).unwrap().profiles["claude"].clone();
    claude.launch = vec![claude_exe.to_str().unwrap().into()];
    let config = |l: &Launch| {
        l.env
            .iter()
            .filter(|(k, _)| k == b"CLAUDE_CONFIG_DIR")
            .map(|(_, v)| String::from_utf8_lossy(v).into_owned())
            .collect::<Vec<_>>()
    };
    let a_path = a_dir.to_str().unwrap().to_owned();
    let b_path = b_dir.to_str().unwrap().to_owned();

    let (launched, sid, recorded) = launch_in(
        &claude,
        Permission::Manual,
        krill_proto::SessionId(1),
        Some(&dir),
    )
    .unwrap();
    assert_eq!(config(&launched), [a_path.as_str()]);
    let recorded = recorded.unwrap();
    assert_eq!(
        recorded,
        LaunchAccount {
            id: a.clone(),
            env_key: "CLAUDE_CONFIG_DIR".into(),
            dir: a_path.clone(),
        }
    );

    accounts::switch_account(&home, Some(&dir), ProviderKind::Claude, &b).unwrap();
    let resume = |pin: Option<&LaunchAccount>| {
        resume_in(
            &claude,
            Permission::Manual,
            krill_proto::SessionId(2),
            Some(&dir),
            sid.as_deref(),
            pin,
        )
        .unwrap()
    };
    // 수정 전 경로(기록 없이 재개)는 지금 활성 계정 B로 간다 — 이 결함을 막는 것이 OWE-698이다.
    assert_eq!(config(&resume(None).0), [b_path.as_str()]);
    let pin = resume_account(&claude, Some(&dir), Some(&recorded), sid.as_deref());
    assert_eq!(pin.as_ref(), Some(&recorded));
    let (resumed, _, again) = resume(pin.as_ref());
    assert_eq!(config(&resumed), [a_path.as_str()]);
    assert_eq!(again.as_ref(), Some(&recorded), "다음 재개에도 같은 계정");

    // 기록 계정 폴더가 사라지면 대화가 실제로 든 프로필(B)로 대체한다.
    std::fs::remove_dir_all(&a_dir).unwrap();
    let project = b_dir.join("projects").join("-tmp-work");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join(format!("{}.jsonl", sid.as_deref().unwrap())),
        "{}\n",
    )
    .unwrap();
    let moved = resume_account(&claude, Some(&dir), Some(&recorded), sid.as_deref()).unwrap();
    assert_eq!(
        (moved.id.as_str(), moved.dir.as_str()),
        (b.as_str(), b_path.as_str())
    );
    // 대화도 못 찾으면 `None` → 지금 활성 계정.
    assert_eq!(
        resume_account(&claude, Some(&dir), Some(&recorded), Some("not-found-id")),
        None
    );

    // 호스트 기본 기록: 계정을 바꿔도 env를 덮어쓰지 않는다.
    let host = LaunchAccount {
        id: accounts::host_default_id(ProviderKind::Claude),
        env_key: "CLAUDE_CONFIG_DIR".into(),
        dir: String::new(),
    };
    let pin = resume_account(&claude, Some(&dir), Some(&host), sid.as_deref());
    assert!(config(&resume(pin.as_ref()).0).is_empty());

    // 프로필이 다른 프로바이더로 바뀌었으면 기록을 쓰지 않는다.
    let mut codex = claude.clone();
    codex.launch = vec!["codex".into()];
    assert_eq!(
        resume_account(&codex, Some(&dir), Some(&recorded), None),
        None
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn selected_account_is_per_session_and_does_not_change_global_selection() {
    use krill_proto::usage::ProviderKind;
    let root = std::env::temp_dir().join(format!("owe712-selected-{}", std::process::id()));
    let home = accounts::default_home();
    let state = root.join("state");
    let dir = root.join("codex");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    let mut file = accounts::AccountsFile::default();
    file.accounts.push(accounts::StoredAccount {
        id: "codex-selected".into(),
        provider: "codex".into(),
        label: "Selected".into(),
        email: None,
        profile_dir: dir.display().to_string(),
    });
    accounts::save_file(&home, Some(&state), &file).unwrap();
    let p = profile(&["codex"]);
    let (launch, _, account) = launch_selected_in(
        &p,
        Permission::Manual,
        krill_proto::SessionId(712),
        Some(&state),
        Some("codex-selected"),
    )
    .unwrap();
    assert!(
        launch
            .env
            .contains(&kv(ProviderKind::Codex.env_var(), dir.to_str().unwrap()))
    );
    assert_eq!(account.as_ref().unwrap().id, "codex-selected");
    assert!(accounts::load_file(&home, Some(&state)).active.is_empty());
    assert!(selected_account(&profile(&["claude"]), Some(&state), "codex-selected").is_err());
    assert!(selected_account(&p, Some(&state), "missing").is_err());
    std::fs::remove_dir_all(root).ok();
}

/// OWE-699: 재개 요청이 계정을 지정하면(다른 계정으로 이어가기) 기록 계정 대신 그 계정 프로필로 이어 간다.
/// 지정이 없으면 기존(OWE-698)처럼 기록 계정, 모르는 계정은 거부한다.
#[test]
fn resume_target_honors_requested_account() {
    use krill_proto::usage::ProviderKind;
    let dir = std::env::temp_dir().join(format!("owe699-target-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    // 실제 HOME(`~/.claude`·Orca 캐시)을 읽지 않게 임시 홈을 쓴다.
    let home = dir.join("home");
    let (a_dir, b_dir) = (dir.join("profile-a"), dir.join("profile-b"));
    let add = |label: &str, path: &Path| {
        std::fs::create_dir_all(path).unwrap();
        accounts::add_account(
            &home,
            Some(&dir),
            ProviderKind::Claude,
            label,
            None,
            path.to_str().unwrap(),
        )
        .unwrap()
        .accounts
        .into_iter()
        .find(|a| a.label == label)
        .unwrap()
        .id
    };
    let (a, b) = (add("A", &a_dir), add("B", &b_dir));
    let mut claude = Agents::load(None).unwrap().profiles["claude"].clone();
    claude.launch = vec!["claude".into()];
    let recorded = LaunchAccount {
        id: a.clone(),
        env_key: "CLAUDE_CONFIG_DIR".into(),
        dir: a_dir.to_str().unwrap().into(),
    };
    let target = |req: Option<&str>| resume_target(&claude, Some(&dir), req, Some(&recorded), None);

    assert_eq!(target(None).unwrap(), Some(recorded.clone()));
    let other = target(Some(&b)).unwrap().unwrap();
    assert_eq!(other.id, b);
    assert_eq!(other.dir, b_dir.to_str().unwrap());
    assert_eq!(
        target(Some("claude-nope")).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// OWE-736: Claude는 `--resume=<id> --fork-session`(또는 `--continue --fork-session`),
/// Codex는 `fork <id>`(또는 `fork --last`) 인자로 포크 실행 명령을 만든다.
#[test]
fn fork_in_builds_claude_and_codex_fork_argv() {
    let dir = std::env::temp_dir().join(format!("owe736-fork-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();

    let claude = profile(&["claude"]);
    let (launch_with_id, sid, _) = fork_in(
        &claude,
        Permission::Manual,
        krill_proto::SessionId(10),
        Some(&dir),
        Some("11111111-2222-4333-8444-555555555555"),
        None,
    )
    .unwrap();
    assert_eq!(sid, None);
    let args: Vec<_> = launch_with_id
        .argv
        .iter()
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();
    assert!(args.iter().any(|a| a == "--settings"));
    assert!(
        args.iter()
            .any(|a| a == "--resume=11111111-2222-4333-8444-555555555555")
    );
    assert_eq!(args.last().map(String::as_str), Some("--fork-session"));

    let (launch_no_id, _, _) = fork_in(
        &claude,
        Permission::Manual,
        krill_proto::SessionId(11),
        Some(&dir),
        None,
        None,
    )
    .unwrap();
    let args_no_id: Vec<_> = launch_no_id
        .argv
        .iter()
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();
    assert!(args_no_id.iter().any(|a| a == "--continue"));
    assert_eq!(
        args_no_id.last().map(String::as_str),
        Some("--fork-session")
    );

    let codex = profile(&["codex"]);
    let (codex_with_id, _, _) = fork_in(
        &codex,
        Permission::Yolo,
        krill_proto::SessionId(12),
        Some(&dir),
        Some("0199f6c0-1234-7000-8000-000000000158"),
        None,
    )
    .unwrap();
    let codex_args: Vec<_> = codex_with_id
        .argv
        .iter()
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();
    assert_eq!(
        &codex_args[codex_args.len() - 2..],
        ["fork", "0199f6c0-1234-7000-8000-000000000158"]
    );

    let (codex_last, _, _) = fork_in(
        &codex,
        Permission::Manual,
        krill_proto::SessionId(13),
        Some(&dir),
        None,
        None,
    )
    .unwrap();
    let codex_last_args: Vec<_> = codex_last
        .argv
        .iter()
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();
    assert_eq!(
        &codex_last_args[codex_last_args.len() - 2..],
        ["fork", "--last"]
    );

    // OWE-752: Claude 포크 세션은 `--session-id`를 주입하지 않으므로 hook 수신 전 `claude::session_id`가
    // 미주입 UUID를 반환하지 않아야 하며, ID 없는 `--resume` 후에도 마찬가지여야 한다.
    assert_eq!(claude::session_id(&dir, krill_proto::SessionId(10)), None);
    assert_eq!(claude::session_id(&dir, krill_proto::SessionId(11)), None);
    let (resumed_without_id, resumed_sid, _) = resume_in(
        &claude,
        Permission::Manual,
        krill_proto::SessionId(14),
        Some(&dir),
        None,
        None,
    )
    .unwrap();
    assert_eq!(resumed_sid, None);
    assert_eq!(
        resumed_without_id.argv.last().map(Vec::as_slice),
        Some(b"--continue".as_slice())
    );
    assert_eq!(claude::session_id(&dir, krill_proto::SessionId(14)), None);

    // OWE-752: 격리 계정이 지정된 Antigravity(`agy`·`antigravity`) 세션을 포크할 때도
    // `--gemini_dir=<account.dir>/.gemini` 플래그가 보존되어야 한다.
    for prog in ["agy", "antigravity"] {
        let agy_prof = profile(&[prog]);
        let agy_acc = LaunchAccount {
            id: "agy-b".into(),
            env_key: "ANTIGRAVITY_CLI_HOME".into(),
            dir: "/fixture/agy-b".into(),
        };
        let (agy_fork, agy_fork_sid, agy_recorded) = fork_in(
            &agy_prof,
            Permission::Yolo,
            krill_proto::SessionId(15),
            Some(&dir),
            Some("33333333-2222-4333-8444-555555555555"),
            Some(&agy_acc),
        )
        .unwrap();
        assert_eq!(agy_fork_sid, None);
        assert_eq!(agy_recorded, Some(agy_acc));
        assert!(
            !agy_fork
                .argv
                .iter()
                .any(|arg| arg.starts_with(b"--gemini_dir=")),
            "{prog} fork argv={:?}",
            agy_fork.argv
        );
    }

    std::fs::remove_dir_all(&dir).ok();
}

/// OWE-753: Antigravity(`agy`)·`OpenCode` 볼트 재개 시 `accounts.toml` 및 `<state_dir>/profiles/*`의
/// 격리 프로필 디렉터리(`.gemini/antigravity-cli/brain/<id>` 등)를 찾아 실행 계정을 결정한다.
#[test]
fn resume_account_resolves_agy_and_opencode_vault_profiles() {
    let dir = std::env::temp_dir().join(format!("owe753-resume-acc-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let state = dir.join("state");
    let home = accounts::default_home();
    let agy_acc_dir = dir.join("agy-account-a");
    let agy_state_profile = state.join("profiles/agy/work-slot");
    let oc_state_profile = state.join("profiles/opencode/oc-slot");
    let conv_a = "aaaaaaaa-1111-4222-8333-444444444444";
    let conv_b = "bbbbbbbb-1111-4222-8333-444444444444";
    let oc_conv = "ses_owe753_opencode";

    std::fs::create_dir_all(
        agy_acc_dir
            .join(".gemini/antigravity-cli/brain")
            .join(conv_a),
    )
    .unwrap();
    std::fs::create_dir_all(
        agy_state_profile
            .join(".gemini/antigravity/brain")
            .join(conv_b),
    )
    .unwrap();
    std::fs::create_dir_all(oc_state_profile.join("data/opencode/storage/session/global")).unwrap();
    std::fs::write(
        oc_state_profile
            .join("data/opencode/storage/session/global")
            .join(format!("{oc_conv}.json")),
        "{}\n",
    )
    .unwrap();

    let mut file = accounts::AccountsFile::default();
    file.accounts.push(accounts::StoredAccount {
        id: "agy-a".into(),
        provider: "antigravity".into(),
        label: "Agy A".into(),
        email: None,
        profile_dir: agy_acc_dir.display().to_string(),
    });
    accounts::save_file(&home, Some(&state), &file).unwrap();

    let agy_prof = profile(&["agy"]);
    let resolved_a = resume_account(&agy_prof, Some(&state), None, Some(conv_a)).unwrap();
    assert_eq!(resolved_a.id, "agy-a");
    assert_eq!(resolved_a.env_key, "ANTIGRAVITY_CLI_HOME");
    assert_eq!(resolved_a.dir, agy_acc_dir.display().to_string());

    let resolved_b = resume_account(&agy_prof, Some(&state), None, Some(conv_b)).unwrap();
    assert_eq!(resolved_b.env_key, "ANTIGRAVITY_CLI_HOME");
    assert_eq!(resolved_b.dir, agy_state_profile.display().to_string());

    let oc_prof = profile(&["opencode"]);
    let resolved_oc = resume_account(&oc_prof, Some(&state), None, Some(oc_conv)).unwrap();
    assert_eq!(resolved_oc.env_key, "OPENCODE_CONFIG_DIR");
    assert_eq!(resolved_oc.dir, oc_state_profile.display().to_string());

    std::fs::remove_dir_all(&dir).ok();
}

/// OWE-737: 새 워크스페이스 trust 프리셋 주입(Claude·Codex·Cursor·Antigravity)과 안전 가드 검증.
#[test]
fn pre_trust_all_agents_preserves_existing_configs_and_skips_broad_paths() {
    let dir = std::env::temp_dir().join(format!("owe737-trust-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let home = dir.join("home");
    let ws = dir.join("worktrees/repo/feat-login");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&ws).unwrap();
    let ws_canon = std::fs::canonicalize(&ws).unwrap();
    let ws_canon_str = ws_canon.to_string_lossy().into_owned();

    // 1. 루트(/)와 홈 디렉터리 자체는 거부해야 한다.
    assert!(super::is_too_broad_to_pre_trust(&home, Path::new("/")));
    assert!(super::is_too_broad_to_pre_trust(&home, &home));
    assert!(!super::pre_trust_claude_in(&home, None, &home).unwrap());
    assert!(!super::pre_trust_codex_in(&home, None, Path::new("/")).unwrap());

    // 2. Claude: 기존 설정 필드와 다른 프로젝트 항목을 보존하면서 hasTrustDialogAccepted = true 주입.
    let claude_json = home.join(".claude.json");
    std::fs::write(
        &claude_json,
        serde_json::json!({
            "numStartups": 42,
            "projects": {
                "/existing/proj": {
                    "hasTrustDialogAccepted": true,
                    "allowedTools": ["Bash"]
                },
                ws_canon_str.clone(): {
                    "allowedTools": ["Read"]
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    assert!(super::pre_trust_claude_in(&home, None, &ws).unwrap());
    // 멱등성: 이미 신뢰된 경로는 다시 쓰지 않고 false.
    assert!(!super::pre_trust_claude_in(&home, None, &ws).unwrap());
    let parsed: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&claude_json).unwrap()).unwrap();
    assert_eq!(parsed["numStartups"], 42);
    assert_eq!(
        parsed["projects"]["/existing/proj"]["allowedTools"],
        serde_json::json!(["Bash"])
    );
    assert_eq!(
        parsed["projects"][&ws_canon_str]["hasTrustDialogAccepted"],
        serde_json::Value::Bool(true)
    );
    assert_eq!(
        parsed["projects"][&ws_canon_str]["allowedTools"],
        serde_json::json!(["Read"])
    );

    // 손상된 .claude.json은 덮어쓰지 않고 보존해야 한다.
    let custom_claude_dir = dir.join("custom-claude");
    std::fs::create_dir_all(&custom_claude_dir).unwrap();
    let broken_path = custom_claude_dir.join(".claude.json");
    std::fs::write(&broken_path, "{broken json").unwrap();
    assert!(!super::pre_trust_claude_in(&home, Some(&custom_claude_dir), &ws).unwrap());
    assert_eq!(
        std::fs::read_to_string(&broken_path).unwrap(),
        "{broken json"
    );

    // 3. Codex: 기존 config.toml 주석·설정을 유지하면서 [projects."<realpath>"] trust_level = "trusted" 추가.
    let codex_dir = home.join(".codex");
    std::fs::create_dir_all(&codex_dir).unwrap();
    let codex_toml = codex_dir.join("config.toml");
    std::fs::write(
        &codex_toml,
        "# user comment\nmodel = \"gpt-5-codex\"\n\n[projects.\"/other\"]\ntrust_level = \"untrusted\"\n",
    )
    .unwrap();
    assert!(super::pre_trust_codex_in(&home, None, &ws).unwrap());
    assert!(!super::pre_trust_codex_in(&home, None, &ws).unwrap());
    let toml_text = std::fs::read_to_string(&codex_toml).unwrap();
    assert!(toml_text.contains("# user comment"));
    assert!(toml_text.contains("model = \"gpt-5-codex\""));
    assert!(toml_text.contains(&format!(
        "[projects.\"{ws_canon_str}\"]\ntrust_level = \"trusted\""
    )));

    // 사용자가 명시한 untrusted 값은 뒤집지 않는다.
    let (updated, changed) = super::upsert_codex_project_trust(&toml_text, "/other");
    assert!(!changed);
    assert_eq!(updated, toml_text);

    // 4. Cursor & Antigravity 통합 호출(pre_trust_all_agents_in) 검증.
    let ws2 = dir.join("worktrees/repo/feat-two");
    std::fs::create_dir_all(&ws2).unwrap();
    let ws2_canon = std::fs::canonicalize(&ws2)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    super::pre_trust_all_agents_in(&home, None, None, &ws2);
    let slug = super::cursor_project_slug(&ws2_canon);
    let marker = home
        .join(".cursor/projects")
        .join(slug)
        .join(".workspace-trusted");
    let marker_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&marker).unwrap()).unwrap();
    assert_eq!(marker_json["workspacePath"], ws2_canon);

    let agy_json: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(home.join(".gemini/antigravity-cli/settings.json")).unwrap(),
    )
    .unwrap();
    assert!(
        agy_json["trustedWorkspaces"]
            .as_array()
            .unwrap()
            .contains(&serde_json::Value::String(ws2_canon))
    );

    std::fs::remove_dir_all(&dir).ok();
}

/// OWE-737 후속: (1) 기본 꺼짐(동의 플래그 필수), (2) JSON 키 순서·TOML 주석 보존 및 예상 밖 스키마 거부,
/// (3) 동시 수정 감지(CAS 실패 시 덮어쓰지 않고 건너뜀) 검증.
#[test]
fn trust_preset_default_off_preserves_key_order_and_aborts_on_concurrent_modification() {
    let dir = std::env::temp_dir().join(format!("owe737-safety-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let state_dir = dir.join("state");
    let home = dir.join("home");
    let ws = dir.join("worktrees/repo/feat-safe");
    std::fs::create_dir_all(&state_dir).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&ws).unwrap();
    let ws_canon_str = std::fs::canonicalize(&ws)
        .unwrap()
        .to_string_lossy()
        .into_owned();

    // (1) 기본 꺼짐: 상태 디렉터리에 workspace-trust-preset.enabled 파일이 없으면 아무 파일도 쓰지 않는다.
    assert!(!super::is_trust_preset_enabled_in(Some(&state_dir)));
    assert!(!super::pre_trust_all_agents_if_enabled(
        Some(&state_dir),
        &home,
        None,
        None,
        &ws,
    ));
    assert!(!home.join(".claude.json").exists());
    assert!(!home.join(".codex/config.toml").exists());
    assert!(!home.join(".gemini/antigravity-cli/settings.json").exists());

    // 동의 플래그 파일을 생성하면 활성화된다.
    std::fs::write(
        state_dir.join(krill_proto::git::WORKSPACE_TRUST_PRESET_ENABLED_FLAG),
        b"1\n",
    )
    .unwrap();
    assert!(super::is_trust_preset_enabled_in(Some(&state_dir)));

    // (2) JSON 키 순서 보존(.claude.json & settings.json)과 예상 밖 스키마 거부.
    let claude_json = home.join(".claude.json");
    let original_claude = format!(
        "{{\n  \"zetaRoot\": 1,\n  \"alphaRoot\": \"keep\",\n  \"projects\": {{\n    \"/z-first\": {{\n      \"zTool\": true,\n      \"aTool\": false\n    }},\n    \"{ws_canon_str}\": {{\n      \"customZ\": [3, 2, 1],\n      \"hasTrustDialogAccepted\": false,\n      \"customA\": \"tail\"\n    }}\n  }},\n  \"middleRoot\": {{\n    \"nestedZ\": 9,\n    \"nestedA\": 1\n  }}\n}}\n"
    );
    std::fs::write(&claude_json, &original_claude).unwrap();
    assert!(super::pre_trust_claude_in(&home, None, &ws).unwrap());
    let updated_claude = std::fs::read_to_string(&claude_json).unwrap();
    let z_root = updated_claude.find("\"zetaRoot\"").unwrap();
    let a_root = updated_claude.find("\"alphaRoot\"").unwrap();
    let p_root = updated_claude.find("\"projects\"").unwrap();
    let m_root = updated_claude.find("\"middleRoot\"").unwrap();
    assert!(
        z_root < a_root && a_root < p_root && p_root < m_root,
        "최상위 키 순서가 보존되어야 한다: {updated_claude}"
    );
    let z_tool = updated_claude.find("\"zTool\"").unwrap();
    let a_tool = updated_claude.find("\"aTool\"").unwrap();
    let custom_z = updated_claude.find("\"customZ\"").unwrap();
    let trust_key = updated_claude
        .find("\"hasTrustDialogAccepted\": true")
        .unwrap();
    let custom_a = updated_claude.find("\"customA\"").unwrap();
    let nested_z = updated_claude.find("\"nestedZ\"").unwrap();
    let nested_a = updated_claude.find("\"nestedA\"").unwrap();
    assert!(z_tool < a_tool);
    assert!(custom_z < trust_key && trust_key < custom_a);
    assert!(nested_z < nested_a);

    // projects가 객체가 아닌 경우(null 또는 배열) 건드리지 않고 그대로 두어야 한다.
    let bad_schema_dir = dir.join("bad-claude");
    std::fs::create_dir_all(&bad_schema_dir).unwrap();
    let bad_claude_path = bad_schema_dir.join(".claude.json");
    let null_projects = "{\n  \"zeta\": 1,\n  \"projects\": null\n}\n";
    std::fs::write(&bad_claude_path, null_projects).unwrap();
    assert!(!super::pre_trust_claude_in(&home, Some(&bad_schema_dir), &ws).unwrap());
    assert_eq!(
        std::fs::read_to_string(&bad_claude_path).unwrap(),
        null_projects
    );

    // Antigravity settings.json 키 순서 보존 검증.
    let agy_settings = home.join(".gemini/antigravity-cli/settings.json");
    std::fs::create_dir_all(agy_settings.parent().unwrap()).unwrap();
    std::fs::write(
        &agy_settings,
        "{\n  \"zetaFlag\": true,\n  \"trustedWorkspaces\": [\n    \"/first/ws\"\n  ],\n  \"alphaFlag\": 7\n}\n",
    )
    .unwrap();
    super::pre_trust_workspace_in(&home, &ws).unwrap();
    let updated_agy = std::fs::read_to_string(&agy_settings).unwrap();
    assert!(
        updated_agy.find("\"zetaFlag\"").unwrap()
            < updated_agy.find("\"trustedWorkspaces\"").unwrap()
            && updated_agy.find("\"trustedWorkspaces\"").unwrap()
                < updated_agy.find("\"alphaFlag\"").unwrap(),
        "settings.json 키 순서가 보존되어야 한다: {updated_agy}"
    );

    // Codex config.toml: 손상된 TOML이나 projects가 테이블이 아닌 경우 건드리지 않는다.
    let bad_codex_dir = dir.join("bad-codex");
    std::fs::create_dir_all(&bad_codex_dir).unwrap();
    let bad_codex_toml = bad_codex_dir.join("config.toml");
    let broken_toml = "# comment\nprojects = \"not-a-table\"\n";
    std::fs::write(&bad_codex_toml, broken_toml).unwrap();
    assert!(!super::pre_trust_codex_in(&home, Some(&bad_codex_dir), &ws).unwrap());
    assert_eq!(
        std::fs::read_to_string(&bad_codex_toml).unwrap(),
        broken_toml
    );

    // (3) 동시 수정 감지: 읽기 이후 rename 직전에 다른 프로세스가 원본을 수정하면 덮어쓰지 않고 건너뛴다.
    let race_claude_dir = dir.join("race-claude");
    std::fs::create_dir_all(&race_claude_dir).unwrap();
    let race_claude_json = race_claude_dir.join(".claude.json");
    std::fs::write(&race_claude_json, "{\n  \"initial\": 1\n}\n").unwrap();
    let concurrent_content = "{\n  \"initial\": 1,\n  \"concurrentFromClaudeCli\": true\n}\n";
    let wrote = super::pre_trust_claude_in_with_hook(
        &home,
        Some(&race_claude_dir),
        &ws,
        Some(&|target| {
            std::fs::write(target, concurrent_content).unwrap();
        }),
    )
    .unwrap();
    assert!(
        !wrote,
        "동시 수정이 감지되면 false를 반환하고 쓰지 않아야 한다"
    );
    assert_eq!(
        std::fs::read_to_string(&race_claude_json).unwrap(),
        concurrent_content,
        "외부 프로세스가 기록한 변경분이 보존되어야 한다"
    );

    let race_codex_dir = dir.join("race-codex");
    std::fs::create_dir_all(&race_codex_dir).unwrap();
    let race_codex_toml = race_codex_dir.join("config.toml");
    std::fs::write(&race_codex_toml, "model = \"o3\"\n").unwrap();
    let concurrent_toml = "model = \"o4-mini\" # updated by codex\n";
    let codex_wrote = super::pre_trust_codex_in_with_hook(
        &home,
        Some(&race_codex_dir),
        &ws,
        Some(&|target| {
            std::fs::write(target, concurrent_toml).unwrap();
        }),
    )
    .unwrap();
    assert!(
        !codex_wrote,
        "Codex 설정 동시 수정 감지 시 쓰지 않아야 한다"
    );
    assert_eq!(
        std::fs::read_to_string(&race_codex_toml).unwrap(),
        concurrent_toml
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn sync_agy_profile_hooks_copies_krill_bundle_while_preserving_existing_hooks() {
    let dir = std::env::temp_dir().join(format!("krill-agy-hook-sync-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let host_home = dir.join("host");
    let account_dir = dir.join("account");
    let host_hooks = host_home.join(".gemini/config/hooks.json");
    let account_hooks = account_dir.join(".gemini/config/hooks.json");
    std::fs::create_dir_all(host_hooks.parent().unwrap()).unwrap();
    std::fs::create_dir_all(account_hooks.parent().unwrap()).unwrap();

    std::fs::write(
        &host_hooks,
        "{\n  \"krill\": {\n    \"hooks\": {\n      \"PreInvocation\": [\n        {\n          \"hooks\": [\n            {\n              \"command\": \"'/usr/local/bin/krill' hook agy user-prompt-submit\",\n              \"type\": \"command\"\n            }\n          ]\n        }\n      ]\n    }\n  }\n}\n",
    )
    .unwrap();
    std::fs::write(
        &account_hooks,
        "{\n  \"userCustom\": {\n    \"enabled\": true\n  }\n}\n",
    )
    .unwrap();

    assert!(super::sync_agy_profile_hooks_in(&host_home, &account_dir).unwrap());
    // 두 번째 호출은 멱등(변경 없음 -> false)이어야 한다.
    assert!(!super::sync_agy_profile_hooks_in(&host_home, &account_dir).unwrap());

    let parsed: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&account_hooks).unwrap()).unwrap();
    assert_eq!(
        parsed
            .pointer("/userCustom/enabled")
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );
    assert_eq!(
        parsed
            .pointer("/krill/hooks/PreInvocation/0/hooks/0/command")
            .and_then(serde_json::Value::as_str),
        Some("'/usr/local/bin/krill' hook agy user-prompt-submit")
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn account_for_stored_in_prefers_transcript_path_and_detects_agy_conversations_db() {
    let dir = std::env::temp_dir().join(format!("krill-agy-stored-acc-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let home = dir.join("home");
    let state = dir.join("state");
    let host_agy = home.join(".gemini/antigravity-cli");
    let prof_dir = state.join("profiles/agy/antigravity-profile-2");
    let sid = "d559a535-297c-41f1-a1d6-6c826192f913";

    std::fs::create_dir_all(host_agy.join("conversations")).unwrap();
    std::fs::write(
        host_agy.join("conversations").join(format!("{sid}.db")),
        b"SQLite format 3\0host",
    )
    .unwrap();
    let prof_sessions = prof_dir.join(".gemini/antigravity-cli/sessions");
    std::fs::create_dir_all(&prof_sessions).unwrap();
    let tp = prof_sessions.join(format!("{sid}.jsonl"));
    std::fs::write(&tp, b"{}\n").unwrap();

    let mut file = accounts::AccountsFile::default();
    file.accounts.push(accounts::StoredAccount {
        id: "agy-2".into(),
        provider: "antigravity".into(),
        label: "Profile 2".into(),
        email: Some("two@example.com".into()),
        profile_dir: prof_dir.display().to_string(),
    });
    accounts::save_file(&home, Some(&state), &file).unwrap();

    let agy = profile(&["agy"]);
    // 호스트에도 bridged 대화가 있을 때 transcript_path가 격리 프로필을 가리키면 격리 프로필을 선택해야 한다.
    let stored_in_profile = control::StoredLaunch {
        profile: "agy".into(),
        permission: Permission::Yolo,
        session_id: Some(sid.into()),
        transcript_path: Some(tp.display().to_string()),
        cwd: Vec::new(),
        hibernation_blocked: false,
        account: None,
        bot_instructions: None,
        launched_at: None,
    };
    let resolved = super::account_for_stored_in(&home, &agy, Some(&state), &stored_in_profile)
        .expect("resolved from transcript_path");
    assert_eq!(resolved.id, "agy-2");
    assert_eq!(resolved.dir, prof_dir.display().to_string());

    // transcript_path가 호스트 기본 경로를 가리키면 agy-host를 반환한다.
    let host_tp = host_agy.join("sessions").join(format!("{sid}.jsonl"));
    let stored_in_host = control::StoredLaunch {
        transcript_path: Some(host_tp.display().to_string()),
        ..stored_in_profile.clone()
    };
    let resolved_host =
        super::account_for_stored_in(&home, &agy, Some(&state), &stored_in_host).unwrap();
    assert_eq!(resolved_host.id, "agy-host");
    assert_eq!(resolved_host.dir, "");

    // transcript_path가 없을 때도 conversations/<id>.db 만으로 볼트 탐색이 동작해야 한다.
    let db_only_sid = "eeeeeeee-1111-4222-8333-444444444444";
    let prof_convs = prof_dir.join(".gemini/antigravity-cli/conversations");
    std::fs::create_dir_all(&prof_convs).unwrap();
    std::fs::write(
        prof_convs.join(format!("{db_only_sid}.db")),
        b"SQLite format 3\0prof",
    )
    .unwrap();
    let stored_db_only = control::StoredLaunch {
        session_id: Some(db_only_sid.into()),
        transcript_path: None,
        ..stored_in_profile
    };
    let resolved_db =
        super::account_for_stored_in(&home, &agy, Some(&state), &stored_db_only).unwrap();
    assert_eq!(resolved_db.id, "agy-2");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn codex_no_daemon_probe_and_zsh_wrapper_isolate_sessions() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = std::env::temp_dir().join(format!("krill-codex-nodaemon-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();

    let supported_exe = dir.join("codex-modern");
    std::fs::write(
        &supported_exe,
        "#!/bin/sh\nif [ \"$1\" = \"--help\" ]; then\n  printf 'Usage: codex [--no-daemon]\\n'\n  exit 0\nfi\nexit 0\n",
    )
    .unwrap();
    std::fs::set_permissions(&supported_exe, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(super::codex::no_daemon_supported_with(&supported_exe));

    let legacy_exe = dir.join("codex-legacy");
    std::fs::write(
        &legacy_exe,
        "#!/bin/sh\nif [ \"$1\" = \"--help\" ]; then\n  printf 'Usage: codex [PROMPT]\\n'\n  exit 0\nfi\nexit 0\n",
    )
    .unwrap();
    std::fs::set_permissions(&legacy_exe, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(!super::codex::no_daemon_supported_with(&legacy_exe));

    assert!(
        super::ZSH_ACCOUNT_SYNC_ENV.contains("command codex --no-daemon \"$@\""),
        "ZSH_ACCOUNT_SYNC_ENV must define codex() wrapper with --no-daemon"
    );

    // 심볼릭 링크된 sessions 디렉터리(예: ~/.krill/p/codex/i-*/sessions -> orca/codex-accounts/*/home/sessions)도
    // account_for_stored_in이 계정을 역추적해야 한다.
    let home = dir.join("home");
    let state = dir.join("state");
    let real_sessions = dir.join("orca-codex/home/sessions/2026/10/25");
    std::fs::create_dir_all(&real_sessions).unwrap();
    let prof_dir = home.join(".krill/p/codex/i-12345678");
    std::fs::create_dir_all(&prof_dir).unwrap();
    std::os::unix::fs::symlink(
        dir.join("orca-codex/home/sessions"),
        prof_dir.join("sessions"),
    )
    .unwrap();
    let sid = "0199f5ea-dd58-7cf2-a0e1-034fa939619b";
    let real_rollout = real_sessions.join(format!("rollout-2026-10-25-{sid}.jsonl"));
    std::fs::write(
        &real_rollout,
        format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{sid}\"}}}}\n"),
    )
    .unwrap();

    let mut file = accounts::AccountsFile::default();
    file.accounts.push(accounts::StoredAccount {
        id: "codex-imported".into(),
        provider: "codex".into(),
        label: "Imported".into(),
        email: Some("imported@example.com".into()),
        profile_dir: prof_dir.display().to_string(),
    });
    accounts::save_file(&home, Some(&state), &file).unwrap();

    let codex_prof = profile(&["codex"]);
    let stored = control::StoredLaunch {
        profile: "codex".into(),
        permission: Permission::Yolo,
        session_id: Some(sid.into()),
        transcript_path: Some(real_rollout.display().to_string()),
        cwd: Vec::new(),
        hibernation_blocked: false,
        account: None,
        bot_instructions: None,
        launched_at: None,
    };
    let resolved = super::account_for_stored_in(&home, &codex_prof, Some(&state), &stored)
        .expect("resolved symlinked codex sessions dir");
    assert_eq!(resolved.id, "codex-imported");
    assert_eq!(resolved.dir, prof_dir.display().to_string());

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn zsh_wrapper_handles_compdef_before_compinit_without_error() {
    if !Path::new("/bin/zsh").exists() {
        return;
    }
    let root = std::env::temp_dir().join(format!("krill-zsh-compdef-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    let home = root.join("home");
    let state = root.join("state");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&state).unwrap();

    // 1. .zshrc에서 compinit 없이 compdef만 호출하는 경우(예: openclaw.zsh)
    std::fs::write(
        home.join(".zshrc"),
        "compdef _openclaw_root_completion openclaw\n",
    )
    .unwrap();

    let mut login = Launch {
        argv: vec![b"/bin/zsh".to_vec(), b"-l".to_vec()],
        env: vec![
            kv("HOME", home.to_str().unwrap()),
            kv("PATH", "/usr/bin:/bin:/usr/sbin:/sbin"),
        ],
    };
    super::inject_zsh_env(&mut login, &state);
    let out = Command::new("/bin/zsh")
        .args([
            "-l",
            "-i",
            "-c",
            "__krill_sync_accounts; printf 'comp=%s\\n' \"${_comps[openclaw]-missing}\"",
        ])
        .env_clear()
        .envs(
            login
                .env
                .iter()
                .map(|(k, v)| (OsStr::from_bytes(k), OsStr::from_bytes(v))),
        )
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "stderr={stderr} stdout={stdout}");
    assert!(
        !stderr.contains("command not found: compdef"),
        "stderr={stderr}"
    );
    assert!(
        stdout.contains("comp=_openclaw_root_completion"),
        "stdout={stdout} stderr={stderr}"
    );

    // 2. .zshrc에서 compdef 호출 뒤 나중에 compinit이 실행되는 경우(예: openclaw.zsh + ~/.bun/_bun)
    std::fs::write(
        home.join(".zshrc"),
        "compdef _openclaw_root_completion openclaw\nautoload -U compinit && compinit -u\ncompdef _bun bun\n",
    )
    .unwrap();
    let out = Command::new("/bin/zsh")
        .args([
            "-l",
            "-i",
            "-c",
            "__krill_sync_accounts; printf 'openclaw=%s bun=%s\\n' \"${_comps[openclaw]-missing}\" \"${_comps[bun]-missing}\"",
        ])
        .env_clear()
        .envs(
            login
                .env
                .iter()
                .map(|(k, v)| (OsStr::from_bytes(k), OsStr::from_bytes(v))),
        )
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "stderr={stderr} stdout={stdout}");
    assert!(
        !stderr.contains("command not found: compdef"),
        "stderr={stderr}"
    );
    assert!(
        stdout.contains("openclaw=_openclaw_root_completion bun=_bun"),
        "stdout={stdout} stderr={stderr}"
    );

    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn sync_claude_profile_hooks_preserve_existing_config() {
    let dir = std::env::temp_dir().join(format!("krill-profile-hook-sync-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let host_home = dir.join("host");
    let claude_acc = dir.join("claude-acc");
    std::fs::create_dir_all(host_home.join(".claude")).unwrap();
    std::fs::create_dir_all(&claude_acc).unwrap();

    let host_claude = krill_proto::agent::hooks::install_claude_json(
        Some(r#"{"theme":"dark"}"#),
        "if [ -n \"${MK_PANE_ID:-}\" ]; then exec '/usr/local/bin/krill' hook claude; else printf '{}\\n'; fi",
    )
    .unwrap();
    std::fs::write(host_home.join(".claude/settings.json"), &host_claude).unwrap();
    std::fs::write(
        claude_acc.join("settings.json"),
        "{\n  \"model\": \"opus\"\n}\n",
    )
    .unwrap();

    assert!(super::sync_claude_profile_hooks_in(&host_home, &claude_acc).unwrap());
    assert!(!super::sync_claude_profile_hooks_in(&host_home, &claude_acc).unwrap());
    let synced_claude: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(claude_acc.join("settings.json")).unwrap())
            .unwrap();
    assert_eq!(synced_claude["model"], "opus");
    assert!(synced_claude["hooks"]["PreToolUse"].is_array());

    std::fs::remove_dir_all(&dir).ok();
}

/// daemon-01: the zsh host check must name the same directory `host_default_dir` writes for the `OpenCode`
/// host account, or a host selection is treated as an isolated profile.
#[test]
fn zsh_opencode_host_check_matches_host_default_dir() {
    let home = Path::new("/fixture/home");
    assert_eq!(
        accounts::host_default_dir(home, ProviderKind::OpenCode),
        home.join(".config").join("opencode")
    );
    assert!(
        super::ZSH_ACCOUNT_SYNC_ENV
            .contains(r#""$OPENCODE_CONFIG_DIR" != "$HOME/.config/opencode""#)
    );
    assert!(
        super::ZSH_ACCOUNT_SYNC_ENV
            .contains(r#""$OPENCODE_CONFIG_DIR" != "$HOME/.local/share/opencode""#)
    );
}

/// daemon-01: switching `OpenCode` custom → host → removed in one managed zsh restores the shell's original
/// `XDG_DATA_HOME`/`XDG_STATE_HOME` (set or unset) and keeps a value the user changed meanwhile.
#[test]
fn zsh_opencode_host_and_removal_restore_original_xdg_dirs() {
    if !Path::new("/bin/zsh").exists() {
        return;
    }
    let root = std::env::temp_dir().join(format!("krill-zsh-xdg-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    let home = root.join("home");
    let state = root.join("state");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    let sync = root.join("sync.zsh");
    std::fs::write(&sync, super::ZSH_ACCOUNT_SYNC_ENV).unwrap();
    let a = root.join("profile-a").display().to_string();
    let b = root.join("profile-b").display().to_string();
    let env_file = state.join("active-accounts.env");
    let driver = r#"
source "$1"
p() { printf 'data=%s state=%s db=%s\n' "${XDG_DATA_HOME-UNSET}" "${XDG_STATE_HOME-UNSET}" "${OPENCODE_DB-UNSET}"; }
set_env() { printf "export OPENCODE_CONFIG_DIR='%s'\n" "$1" > "$KRILL_STATE_DIR/active-accounts.env"; __krill_sync_accounts; }
p
set_env "$CUSTOM_B"; p
set_env "$HOME/.config/opencode"; p
set_env "$CUSTOM_A"; p
set_env "$HOME/.local/share/opencode"; p
set_env "$CUSTOM_A"; p
: > "$KRILL_STATE_DIR/active-accounts.env"; __krill_sync_accounts; p
set_env "$CUSTOM_A"; export XDG_DATA_HOME=/user/changed; : > "$KRILL_STATE_DIR/active-accounts.env"; __krill_sync_accounts; p
"#;
    let run = |baseline: Option<(&str, &str)>| {
        std::fs::write(&env_file, format!("export OPENCODE_CONFIG_DIR='{a}'\n")).unwrap();
        let mut cmd = Command::new("/bin/zsh");
        cmd.args(["-f", "-c", driver, "daemon-01"])
            .arg(&sync)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &home)
            .env("ZDOTDIR", &home)
            .env("KRILL_STATE_DIR", &state)
            .env("CUSTOM_A", &a)
            .env("CUSTOM_B", &b)
            .stdin(Stdio::null());
        if let Some((data, state)) = baseline {
            cmd.env("XDG_DATA_HOME", data).env("XDG_STATE_HOME", state);
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let custom = |dir: &str| format!("data={dir}/data state={dir}/state db=opencode.db\n");

    // 1. Shell without XDG overrides: host and removal unset the profile-only exports.
    let unset = "data=UNSET state=UNSET db=UNSET\n";
    let expected = format!(
        "{}{}{unset}{}{unset}{}{unset}data=/user/changed state=UNSET db=UNSET\n",
        custom(&a),
        custom(&b),
        custom(&a),
        custom(&a)
    );
    assert_eq!(run(None), expected);

    // 2. Shell with its own XDG dirs: host and removal restore them; the user's later change survives.
    let orig = "data=/orig/data state=/orig/state db=UNSET\n";
    let expected = format!(
        "{}{}{orig}{}{orig}{}{orig}data=/user/changed state=/orig/state db=UNSET\n",
        custom(&a),
        custom(&b),
        custom(&a),
        custom(&a)
    );
    assert_eq!(run(Some(("/orig/data", "/orig/state"))), expected);

    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn pane_env_propagates_only_explicit_socket_override() {
    let env = pane_env_with_socket(
        krill_proto::SessionId(7),
        Some(Path::new("/state")),
        Some(OsStr::new("/private/socket-root")),
    );
    assert!(env.contains(&kv("HERDR_ENV", "1")));
    assert!(env.contains(&kv("PI_CLIPBOARD_OSC52", "1")));
    assert!(env.contains(&kv("KRILL_SOCKET_DIR", "/private/socket-root")));
    assert!(env.contains(&kv("KRILL_STATE_DIR", "/state")));
    assert_eq!(env.len(), 6); // Pane ID, HERDR_ENV, PI_CLIPBOARD_OSC52, CLI, state, socket root; no arbitrary parent env.
    // Preserve invalid overrides too: consumers must report them, never use the old endpoint.
    let env = pane_env_with_socket(
        krill_proto::SessionId(7),
        None,
        Some(OsStr::new("relative")),
    );
    assert!(env.contains(&kv("KRILL_SOCKET_DIR", "relative")));
}

#[test]
fn pane_env_inherits_socket_override_from_process() {
    const CHILD: &str = "KRILL_PANE_ENV_TEST_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let env = pane_env_in(krill_proto::SessionId(11), Some(Path::new("/state")));
        assert!(env.contains(&kv("KRILL_SOCKET_DIR", "private-socket-root")));
        assert!(!env.iter().any(|(key, _)| key == b"UNRELATED_SECRET"));
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "agent::tests::pane_env_inherits_socket_override_from_process",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env("KRILL_SOCKET_DIR", "private-socket-root")
        .env("UNRELATED_SECRET", "must-not-propagate")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("1 passed")
    );
}

#[test]
fn bot_mcp_launch_injects_claude_and_codex_mcp_add_dir_and_no_proxy() {
    let dir = std::env::temp_dir().join(format!("krill-bot-mcp-launch-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let state = dir.join("state");
    let bot_home = dir.join("bot-home");
    let workspace = dir.join("workspace");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&bot_home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();

    let mcp = BotMcpLaunchConfig {
        bot_home: Some(bot_home.clone()),
        http_servers: vec![BotMcpHttpServer {
            id: "krill".to_owned(),
            url: "http://127.0.0.1:45123/bot-tools/krill/mcp".to_owned(),
            bearer_token: "secret-tok-123".to_owned(),
        }],
        stdio_servers: vec![BotMcpStdioServer {
            id: "gh-local".to_owned(),
            command: vec!["gh-mcp".to_owned(), "--readonly".to_owned()],
            env: vec![("GH_TOKEN".to_owned(), "ghp_abc".to_owned())],
        }],
        instructions: None,
    };

    // 1. Claude gets `--mcp-config <0600 file>`, the bot home in its settings, and NO_PROXY loopback.
    let claude_prof = profile(&["claude"]);
    let (claude_launch, _, _) = launch_selected_in_with_bot_mcp(
        &claude_prof,
        Permission::Manual,
        krill_proto::SessionId(901),
        Some(&state),
        None,
        Some(&workspace),
        Some(&mcp),
    )
    .unwrap();
    let claude_argv: Vec<String> = claude_launch
        .argv
        .iter()
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();
    let mcp_pos = claude_argv
        .iter()
        .position(|a| a == "--mcp-config")
        .unwrap();
    let mcp_path = PathBuf::from(&claude_argv[mcp_pos + 1]);
    assert!(mcp_path.is_file());
    let mcp_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&mcp_path).unwrap()).unwrap();
    assert_eq!(
        mcp_json["mcpServers"]["krill"]["url"],
        "http://127.0.0.1:45123/bot-tools/krill/mcp"
    );
    assert_eq!(
        mcp_json["mcpServers"]["gh-local"]["env"]["GH_TOKEN"],
        "ghp_abc"
    );
    // `--add-dir` makes Claude Code ask a trust question nobody on Slack can answer; the bot
    // home goes through the session settings instead.
    assert!(!claude_argv.iter().any(|a| a == "--add-dir"));
    let settings_pos = claude_argv.iter().position(|a| a == "--settings").unwrap();
    let settings_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&claude_argv[settings_pos + 1]).unwrap()).unwrap();
    assert_eq!(
        settings_json["permissions"]["additionalDirectories"],
        serde_json::json!([bot_home.to_str().unwrap()])
    );
    assert!(settings_json["hooks"].is_object());
    assert!(
        claude_launch.env.iter().any(|(k, v)| k == b"NO_PROXY"
            && String::from_utf8_lossy(v).contains("127.0.0.1,localhost,::1"))
    );
    assert!(
        claude_launch
            .env
            .iter()
            .any(|(k, v)| k == b"no_proxy" && String::from_utf8_lossy(v).contains("127.0.0.1"))
    );

    // Discard cleans up both Claude settings JSON and `-mcp-` JSON.
    claude::discard(&state, krill_proto::SessionId(901));
    assert!(!mcp_path.exists());

    // 2. Codex gets `-c mcp_servers.*` flags, env vars, and NO_PROXY without raw token in argv.
    let codex_prof = profile(&["codex"]);
    let (codex_launch, _, _) = launch_selected_in_with_bot_mcp(
        &codex_prof,
        Permission::Manual,
        krill_proto::SessionId(902),
        Some(&state),
        None,
        Some(&workspace),
        Some(&mcp),
    )
    .unwrap();
    let codex_argv: Vec<String> = codex_launch
        .argv
        .iter()
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();
    let joined = codex_argv.join(" ");
    assert!(joined.contains("mcp_servers.krill.url="));
    assert!(joined.contains("mcp_servers.krill.bearer_token_env_var="));
    assert!(!joined.contains("secret-tok-123"));
    assert!(joined.contains("mcp_servers.gh-local.command="));
    assert!(joined.contains("mcp_servers.gh-local.env_vars=[\"GH_TOKEN\"]"));
    assert!(
        codex_launch
            .env
            .iter()
            .any(|(k, v)| k == b"GH_TOKEN" && v == b"ghp_abc")
    );
    assert!(
        codex_launch
            .env
            .iter()
            .any(|(k, v)| k == b"NO_PROXY" && String::from_utf8_lossy(v).contains("::1"))
    );

    std::fs::remove_dir_all(&dir).ok();
}

/// 봇 지침은 첫 사용자 메시지가 아니라 각 에이전트의 시스템 프롬프트 경로로 간다(Orca `bot-session-instructions`).
#[test]
fn bot_instructions_reach_each_agent_system_prompt_not_first_input() {
    let dir = std::env::temp_dir().join(format!("krill-bot-instr-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let state = dir.join("state");
    let bot_home = dir.join("bot-home");
    let xdg = dir.join("xdg");
    let oc_config = xdg.join("opencode");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&bot_home).unwrap();
    std::fs::create_dir_all(&oc_config).unwrap();
    std::fs::write(oc_config.join("AGENTS.md"), "user global rules\n").unwrap();
    std::fs::write(oc_config.join("opencode.jsonc"), "{}").unwrap();
    let text = "You are Shop, a bot that runs in Krill.\n\"quoted\" \\ line";
    let mcp = BotMcpLaunchConfig {
        bot_home: Some(bot_home.clone()),
        instructions: Some(text.to_owned()),
        ..BotMcpLaunchConfig::default()
    };
    let launch = |argv: &[&str], sid: u64, env: &[(&str, &Path)]| {
        let mut p = profile(argv);
        for (k, v) in env {
            p.env
                .insert((*k).to_owned(), v.to_str().unwrap().to_owned());
        }
        let (l, _, _) = launch_selected_in_with_bot_mcp(
            &p,
            Permission::Manual,
            krill_proto::SessionId(sid),
            Some(&state),
            None,
            Some(&bot_home),
            Some(&mcp),
        )
        .unwrap();
        let argv: Vec<String> = l
            .argv
            .iter()
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect();
        (argv, l.env)
    };
    let after = |argv: &[String], flag: &str| {
        let at = argv.iter().position(|a| a == flag).unwrap();
        argv[at + 1].clone()
    };

    let (claude, _) = launch(&["claude"], 911, &[]);
    let file = after(&claude, "--append-system-prompt-file");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), text);

    let (codex, _) = launch(&["codex"], 912, &[]);
    let toml = codex
        .iter()
        .find_map(|a| a.strip_prefix("developer_instructions="))
        .unwrap();
    assert_eq!(serde_json::from_str::<String>(toml).unwrap(), text);

    let (pi, _) = launch(&["pi"], 913, &[]);
    assert_eq!(
        std::fs::read_to_string(after(&pi, "--append-system-prompt")).unwrap(),
        text
    );

    let (omp, _) = launch(&["omp"], 914, &[]);
    let arg = omp
        .iter()
        .find_map(|a| a.strip_prefix("--append-system-prompt="))
        .unwrap();
    assert_eq!(std::fs::read_to_string(arg).unwrap(), text);

    let (agy, _) = launch(&["agy"], 915, &[]);
    let added = PathBuf::from(after(&agy, "--add-dir"));
    assert_eq!(
        std::fs::read_to_string(added.join("AGENTS.md")).unwrap(),
        text
    );

    let (_, oc_env) = launch(&["opencode"], 916, &[("XDG_CONFIG_HOME", &xdg)]);
    assert!(
        !oc_env.iter().any(|(k, _)| k == b"OPENCODE_CONFIG_DIR"),
        "launch.env should pass bot instructions via KRILL_OPENCODE_INSTRUCTIONS_DIR, not OPENCODE_CONFIG_DIR"
    );
    let oc_dir = oc_env
        .iter()
        .rev()
        .find(|(k, _)| k == b"KRILL_OPENCODE_INSTRUCTIONS_DIR")
        .map(|(_, v)| PathBuf::from(String::from_utf8_lossy(v).into_owned()))
        .unwrap();
    assert_ne!(oc_dir, oc_config);
    assert_eq!(
        std::fs::read_to_string(oc_dir.join("AGENTS.md")).unwrap(),
        format!("user global rules\n\n{text}\n")
    );
    assert!(oc_dir.join("opencode.jsonc").exists());

    // No system-prompt channel: the caller still sends it as the first input.
    assert!(!takes_bot_instructions(&profile(&["cursor-agent"])));
    let (cursor, _) = launch(&["cursor-agent"], 917, &[]);
    assert!(!cursor.iter().any(|a| a.contains("You are Shop")));

    // Session close removes the files and folders, never what a folder links to.
    for sid in 911..=916 {
        claude::discard(&state, krill_proto::SessionId(sid));
    }
    assert!(!Path::new(&file).exists());
    assert!(!added.exists() && !oc_dir.exists());
    assert!(oc_config.join("opencode.jsonc").exists());
    std::fs::remove_dir_all(&dir).ok();
}

/// 봇 지침은 대화 기록이 아니라 시스템 프롬프트에 있으니 재개(cold resume) 때도 다시 넘긴다.
#[test]
fn resume_passes_bot_instructions_again_and_plain_resume_is_unchanged() {
    let dir = std::env::temp_dir().join(format!("krill-bot-resume-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(dir.join("hooks")).unwrap();
    let claude_exe = dir.join("claude");
    std::fs::write(&claude_exe, "#!/bin/sh\nprintf '2.1.299\\n'\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&claude_exe, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let text = "You are Shop, a bot that runs in Krill.";
    let argv_of = |launch: &Launch| -> Vec<String> {
        launch
            .argv
            .iter()
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect()
    };
    let resume = |p: &Profile, sid: u64, conv: Option<&str>, instr: Option<&str>| {
        let (launch, _, _) = resume_in_with_bot_instructions(
            p,
            Permission::Manual,
            krill_proto::SessionId(sid),
            Some(&dir),
            conv,
            None,
            instr,
        )
        .unwrap();
        argv_of(&launch)
    };

    let claude = profile(&[claude_exe.to_str().unwrap()]);
    let conv = "11111111-2222-4333-8444-555555555555";
    let resumed = resume(&claude, 931, Some(conv), Some(text));
    let at = resumed
        .iter()
        .position(|a| a == "--append-system-prompt-file")
        .unwrap();
    assert_eq!(std::fs::read_to_string(&resumed[at + 1]).unwrap(), text);
    assert_eq!(resumed.last().unwrap(), &format!("--resume={conv}"));

    let pi = resume(&profile(&["pi"]), 932, None, Some(text));
    let at = pi
        .iter()
        .position(|a| a == "--append-system-prompt")
        .unwrap();
    assert_eq!(std::fs::read_to_string(&pi[at + 1]).unwrap(), text);
    assert_eq!(pi.last().map(String::as_str), Some("--continue"));

    let pi_with_id = resume(&profile(&["pi"]), 935, Some("pi-conv-1"), Some(text));
    assert!(pi_with_id.ends_with(&["--session".to_owned(), "pi-conv-1".to_owned()]));

    let (pi_fork, _, _) = fork_in(
        &profile(&["pi"]),
        Permission::Manual,
        krill_proto::SessionId(936),
        Some(&dir),
        Some("pi-conv-1"),
        None,
    )
    .unwrap();
    assert!(argv_of(&pi_fork).ends_with(&["--fork".to_owned(), "pi-conv-1".to_owned()]));

    let agy = resume(&profile(&["agy"]), 933, Some("conv-1"), Some(text));
    let at = agy.iter().position(|a| a == "--add-dir").unwrap();
    assert_eq!(
        std::fs::read_to_string(Path::new(&agy[at + 1]).join("AGENTS.md")).unwrap(),
        text
    );
    assert!(agy.ends_with(&["--conversation".to_owned(), "conv-1".to_owned()]));

    // A chat that never took bot instructions resumes exactly as before.
    let plain = resume(&profile(&["pi"]), 934, None, None);
    let (before, _, _) = resume_in(
        &profile(&["pi"]),
        Permission::Manual,
        krill_proto::SessionId(934),
        Some(&dir),
        None,
        None,
    )
    .unwrap();
    assert_eq!(plain, argv_of(&before));
    assert!(!plain.iter().any(|a| a.contains("append-system-prompt")));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn resume_opencode_bot_instructions_reads_custom_config_dir_from_login_env() {
    let dir =
        std::env::temp_dir().join(format!("krill-opencode-resume-env-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let state = dir.join("state");
    let custom_cfg = dir.join("custom-opencode-cfg");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&custom_cfg).unwrap();
    std::fs::write(custom_cfg.join("AGENTS.md"), "User base rules").unwrap();
    std::fs::write(custom_cfg.join("opencode.jsonc"), r#"{"theme":"dark"}"#).unwrap();

    let mut oc = profile(&["opencode"]);
    oc.env.insert(
        "OPENCODE_CONFIG_DIR".into(),
        custom_cfg.display().to_string(),
    );
    let (launch, _, _) = resume_in_with_bot_instructions(
        &oc,
        Permission::Manual,
        krill_proto::SessionId(941),
        Some(&state),
        Some("ses_resume_1"),
        None,
        Some("Bot resume instructions"),
    )
    .unwrap();

    assert!(
        !launch
            .env
            .iter()
            .any(|(k, _)| k.as_slice() == b"OPENCODE_CONFIG_DIR"),
        "resume launch.env should pass bot instructions via KRILL_OPENCODE_INSTRUCTIONS_DIR"
    );
    let resumed_cfg = launch
        .env
        .iter()
        .rev()
        .find(|(k, _)| k.as_slice() == b"KRILL_OPENCODE_INSTRUCTIONS_DIR")
        .map(|(_, v)| PathBuf::from(String::from_utf8_lossy(v).into_owned()))
        .expect("KRILL_OPENCODE_INSTRUCTIONS_DIR set on resume");
    assert_ne!(resumed_cfg, custom_cfg);
    let agents_md = std::fs::read_to_string(resumed_cfg.join("AGENTS.md")).unwrap();
    assert!(agents_md.contains("User base rules"), "{agents_md}");
    assert!(agents_md.contains("Bot resume instructions"), "{agents_md}");
    assert!(
        resumed_cfg.join("opencode.jsonc").exists(),
        "sibling config files from custom OPENCODE_CONFIG_DIR must be linked"
    );
    claude::discard(&state, krill_proto::SessionId(941));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn resume_in_with_bot_mcp_preserves_bot_context_for_all_four_providers() {
    let dir = std::env::temp_dir().join(format!(
        "krill-bot-resume-all-providers-{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    let state = dir.join("state");
    let bot_home = dir.join("bot-home");
    let workspace = dir.join("workspace");
    let acct_dir = dir.join("acct-profile");
    std::fs::create_dir_all(state.join("hooks")).unwrap();
    std::fs::create_dir_all(&bot_home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&acct_dir).unwrap();

    let claude_exe = dir.join("claude");
    std::fs::write(&claude_exe, "#!/bin/sh\nprintf '2.1.299\\n'\n").unwrap();
    let opencode_exe = dir.join("opencode");
    std::fs::write(
        &opencode_exe,
        "#!/bin/sh\nprintf 'CFG=%s|DATA=%s|MARKER=%s\\n' \"${OPENCODE_CONFIG_DIR-}\" \"${XDG_DATA_HOME-}\" \"${KRILL_OPENCODE_INSTRUCTIONS_DIR-}\"\n",
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt as _;
        for exe in [&claude_exe, &opencode_exe] {
            std::fs::set_permissions(exe, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
    }

    let bot_mcp = BotMcpLaunchConfig {
        bot_home: Some(bot_home.clone()),
        http_servers: vec![BotMcpHttpServer {
            id: "krill".into(),
            url: "http://127.0.0.1:41234/bot-tools/krill/mcp".into(),
            bearer_token: "secret-tok".into(),
        }],
        stdio_servers: vec![BotMcpStdioServer {
            id: "helper".into(),
            command: vec!["helper-bin".into()],
            env: vec![("KRILL_MCP_HELPER_TOKEN".into(), "stdio-secret".into())],
        }],
        instructions: Some("You are Krill Bot, keep persona across account switches.".into()),
    };

    let argv_of = |launch: &Launch| -> Vec<String> {
        launch
            .argv
            .iter()
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect()
    };
    let env_val = |launch: &Launch, key: &[u8]| -> Option<String> {
        launch
            .env
            .iter()
            .rev()
            .find(|(k, _)| k.as_slice() == key)
            .map(|(_, v)| String::from_utf8_lossy(v).into_owned())
    };

    // 1. Claude: additionalDirectories (bot_home), --mcp-config, --append-system-prompt-file, NO_PROXY.
    let claude_acct = LaunchAccount {
        id: "claude-2".into(),
        env_key: "CLAUDE_CONFIG_DIR".into(),
        dir: acct_dir.display().to_string(),
    };
    let (claude_launch, _, _) = resume_in_with_bot_mcp(
        &profile(&[claude_exe.to_str().unwrap()]),
        Permission::Yolo,
        krill_proto::SessionId(951),
        Some(&state),
        Some("11111111-2222-4333-8444-555555555555"),
        Some(&claude_acct),
        Some(&workspace),
        Some(&bot_mcp),
        None,
    )
    .unwrap();
    let claude_argv = argv_of(&claude_launch);
    let settings_idx = claude_argv.iter().position(|a| a == "--settings").unwrap();
    let settings_json = std::fs::read_to_string(&claude_argv[settings_idx + 1]).unwrap();
    assert!(
        settings_json.contains(&bot_home.display().to_string()),
        "Claude resume settings must include bot_home in additionalDirectories: {settings_json}"
    );
    let mcp_idx = claude_argv
        .iter()
        .position(|a| a == "--mcp-config")
        .expect("Claude resume must preserve --mcp-config");
    let mcp_json = std::fs::read_to_string(&claude_argv[mcp_idx + 1]).unwrap();
    assert!(mcp_json.contains("/bot-tools/krill/mcp"), "{mcp_json}");
    let instr_idx = claude_argv
        .iter()
        .position(|a| a == "--append-system-prompt-file")
        .expect("Claude resume must preserve bot instructions");
    assert!(
        std::fs::read_to_string(&claude_argv[instr_idx + 1])
            .unwrap()
            .contains("You are Krill Bot")
    );
    assert!(
        env_val(&claude_launch, b"NO_PROXY")
            .unwrap_or_default()
            .contains("127.0.0.1")
    );

    // 2. Codex: mcp_servers args + developer_instructions + resume <id> + NO_PROXY.
    let codex_acct = LaunchAccount {
        id: "codex-2".into(),
        env_key: "CODEX_HOME".into(),
        dir: acct_dir.display().to_string(),
    };
    let (codex_launch, _, _) = resume_in_with_bot_mcp(
        &profile(&["codex"]),
        Permission::Yolo,
        krill_proto::SessionId(952),
        Some(&state),
        Some("22222222-3333-4444-8555-666666666666"),
        Some(&codex_acct),
        Some(&workspace),
        Some(&bot_mcp),
        None,
    )
    .unwrap();
    let codex_argv = argv_of(&codex_launch);
    assert!(
        codex_argv
            .iter()
            .any(|a| a.contains("mcp_servers.krill.url")),
        "Codex resume must preserve bot MCP server config: {codex_argv:?}"
    );
    assert!(
        codex_argv
            .iter()
            .any(|a| a.starts_with("developer_instructions=") && a.contains("You are Krill Bot")),
        "Codex resume must preserve developer_instructions: {codex_argv:?}"
    );
    assert!(codex_argv.ends_with(&[
        "resume".to_owned(),
        "22222222-3333-4444-8555-666666666666".to_owned()
    ]));

    // 3. Antigravity: --add-dir bot_home + --add-dir instructions_dir + stdio env + --conversation.
    let agy_acct = LaunchAccount {
        id: "agy-2".into(),
        env_key: "ANTIGRAVITY_CLI_HOME".into(),
        dir: acct_dir.display().to_string(),
    };
    let (agy_launch, _, _) = resume_in_with_bot_mcp(
        &profile(&["agy"]),
        Permission::Yolo,
        krill_proto::SessionId(953),
        Some(&state),
        Some("conv-agy-1"),
        Some(&agy_acct),
        Some(&workspace),
        Some(&bot_mcp),
        None,
    )
    .unwrap();
    let agy_argv = argv_of(&agy_launch);
    let add_dirs: Vec<&str> = agy_argv
        .windows(2)
        .filter_map(|w| (w[0] == "--add-dir").then_some(w[1].as_str()))
        .collect();
    assert!(
        add_dirs.contains(&bot_home.to_str().unwrap()),
        "Antigravity resume must preserve --add-dir bot_home: {add_dirs:?}"
    );
    assert!(
        add_dirs.iter().any(|d| {
            std::fs::read_to_string(Path::new(d).join("AGENTS.md"))
                .is_ok_and(|c| c.contains("You are Krill Bot"))
        }),
        "Antigravity resume must preserve instructions AGENTS.md dir: {add_dirs:?}"
    );
    assert_eq!(
        env_val(&agy_launch, b"KRILL_MCP_HELPER_TOKEN").as_deref(),
        Some("stdio-secret")
    );
    assert!(agy_argv.ends_with(&["--conversation".to_owned(), "conv-agy-1".to_owned()]));

    // 4. OpenCode: OPENCODE_CONFIG_DIR survives Unix PREFLIGHT isolation under KRILL_ACCOUNT_PROVIDER=opencode!
    let oc_acct = LaunchAccount {
        id: "opencode-2".into(),
        env_key: "OPENCODE_CONFIG_DIR".into(),
        dir: acct_dir.display().to_string(),
    };
    let (oc_launch, _, _) = resume_in_with_bot_mcp(
        &profile(&[opencode_exe.to_str().unwrap()]),
        Permission::Yolo,
        krill_proto::SessionId(954),
        Some(&state),
        Some("ses_oc_1"),
        Some(&oc_acct),
        Some(&workspace),
        Some(&bot_mcp),
        None,
    )
    .unwrap();
    let oc_instr_dir = env_val(&oc_launch, b"KRILL_OPENCODE_INSTRUCTIONS_DIR")
        .expect("KRILL_OPENCODE_INSTRUCTIONS_DIR marker set");
    assert!(
        env_val(&oc_launch, b"OPENCODE_CONFIG_DIR").is_none(),
        "outer launch.env must not leak OPENCODE_CONFIG_DIR to fallback shell"
    );
    assert_eq!(
        env_val(&oc_launch, b"KRILL_MCP_HELPER_TOKEN").as_deref(),
        Some("stdio-secret")
    );
    // Run the actual PREFLIGHT subshell with /bin/sh to verify OPENCODE_CONFIG_DIR is preserved!
    let preflight_only = format!(
        "set -- \"$@\"\n{}\n",
        PREFLIGHT
            .lines()
            .filter(|line| !line.trim_start().starts_with("exec \"${SHELL"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg(&preflight_only).arg("mk-agent");
    // Launch argv ends with: ..., "-c", PREFLIGHT, WRAPPER_ARG0, hint, program, args...
    let arg0_pos = oc_launch
        .argv
        .iter()
        .position(|a| a.as_slice() == WRAPPER_ARG0.as_bytes())
        .unwrap();
    for arg in &oc_launch.argv[arg0_pos + 1..] {
        cmd.arg(std::ffi::OsStr::from_bytes(arg));
    }
    cmd.env_clear();
    for (k, v) in &oc_launch.env {
        cmd.env(
            std::ffi::OsStr::from_bytes(k),
            std::ffi::OsStr::from_bytes(v),
        );
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "preflight failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let expected_data = acct_dir.join("data");
    assert_eq!(
        stdout.trim(),
        format!(
            "CFG={oc_instr_dir}|DATA={}|MARKER=",
            expected_data.display()
        ),
        "PREFLIGHT must restore bot OPENCODE_CONFIG_DIR while isolating XDG_DATA_HOME and clearing marker"
    );

    for sid in [951, 952, 953, 954] {
        claude::discard(&state, krill_proto::SessionId(sid));
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn opencode_bot_instructions_survive_preflight_launch_and_resume_without_leaking() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = std::env::temp_dir().join(format!("krill-dc24-opencode-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let state = dir.join("state");
    let bot_home = dir.join("bot-home");
    let zdot = dir.join("zdot");
    let bin = dir.join("bin");
    let iso = dir.join("iso-account");
    for d in [&state, &bot_home, &zdot, &bin, &iso] {
        std::fs::create_dir_all(d).unwrap();
    }
    let opencode_exe = bin.join("opencode");
    std::fs::write(
        &opencode_exe,
        "#!/bin/sh\nprintf 'AGENT_CFG=%s\\nAGENT_MARKER=%s\\nAGENT_KEY=%s\\nAGENT_XDG=%s\\n' \"${OPENCODE_CONFIG_DIR-unset}\" \"${KRILL_OPENCODE_INSTRUCTIONS_DIR-unset}\" \"${OPENAI_API_KEY-unset}\" \"${XDG_DATA_HOME-unset}\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&opencode_exe, std::fs::Permissions::from_mode(0o700)).unwrap();

    let fallback_shell = bin.join("fallback-shell");
    std::fs::write(
        &fallback_shell,
        "#!/bin/sh\nprintf 'SHELL_CFG=%s\\nSHELL_MARKER=%s\\n' \"${OPENCODE_CONFIG_DIR-unset}\" \"${KRILL_OPENCODE_INSTRUCTIONS_DIR-unset}\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&fallback_shell, std::fs::Permissions::from_mode(0o700)).unwrap();

    let exec_launch = |mut launch: Launch| -> String {
        launch.env.retain(|(k, _)| {
            !matches!(
                k.as_slice(),
                b"HOME" | b"ZDOTDIR" | b"SHELL" | b"OPENAI_API_KEY"
            )
        });
        launch.env.extend([
            kv("HOME", zdot.to_str().unwrap()),
            kv("ZDOTDIR", zdot.to_str().unwrap()),
            kv("SHELL", fallback_shell.to_str().unwrap()),
            kv("OPENAI_API_KEY", "should-be-cleared"),
        ]);
        let (prog, args) = launch.argv.split_first().unwrap();
        let out = Command::new(OsStr::from_bytes(prog))
            .args(args.iter().map(|a| OsStr::from_bytes(a)))
            .env_clear()
            .envs(
                launch
                    .env
                    .iter()
                    .map(|(k, v)| (OsStr::from_bytes(k), OsStr::from_bytes(v))),
            )
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    // 1. Fresh bot launch with OpenCode host account.
    let oc = profile(&[opencode_exe.to_str().unwrap()]);
    let mcp = BotMcpLaunchConfig {
        bot_home: Some(bot_home.clone()),
        instructions: Some("Bot launch instructions".into()),
        ..BotMcpLaunchConfig::default()
    };
    let (launch, _, _) = launch_selected_in_with_bot_mcp(
        &oc,
        Permission::Manual,
        krill_proto::SessionId(951),
        Some(&state),
        None,
        Some(&bot_home),
        Some(&mcp),
    )
    .unwrap();
    let expected_dir = launch
        .env
        .iter()
        .rev()
        .find(|(k, _)| k.as_slice() == b"KRILL_OPENCODE_INSTRUCTIONS_DIR")
        .map(|(_, v)| String::from_utf8_lossy(v).into_owned())
        .expect("instructions marker on launch");
    let stdout = exec_launch(launch);
    assert!(
        stdout.contains(&format!("AGENT_CFG={expected_dir}\n")),
        "{stdout}"
    );
    assert!(stdout.contains("AGENT_MARKER=unset\n"), "{stdout}");
    assert!(stdout.contains("AGENT_KEY=unset\n"), "{stdout}");
    assert!(stdout.contains("SHELL_CFG=unset\n"), "{stdout}");
    assert!(stdout.contains("SHELL_MARKER=unset\n"), "{stdout}");

    // 2. Cold resume with isolated OpenCode account preserves both XDG isolation and instructions dir.
    let isolated = LaunchAccount {
        id: "oc-iso".into(),
        env_key: "OPENCODE_CONFIG_DIR".into(),
        dir: iso.to_str().unwrap().to_owned(),
    };
    let (resumed, _, _) = resume_in_with_bot_instructions(
        &oc,
        Permission::Manual,
        krill_proto::SessionId(952),
        Some(&state),
        Some("ses_bot_952"),
        Some(&isolated),
        Some("Bot resume instructions"),
    )
    .unwrap();
    let expected_resumed_dir = resumed
        .env
        .iter()
        .rev()
        .find(|(k, _)| k.as_slice() == b"KRILL_OPENCODE_INSTRUCTIONS_DIR")
        .map(|(_, v)| String::from_utf8_lossy(v).into_owned())
        .expect("instructions marker on resume");
    let stdout = exec_launch(resumed);
    assert!(
        stdout.contains(&format!("AGENT_CFG={expected_resumed_dir}\n")),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!("AGENT_XDG={}\n", iso.join("data").display())),
        "{stdout}"
    );
    assert!(stdout.contains("AGENT_MARKER=unset\n"), "{stdout}");
    assert!(stdout.contains("AGENT_KEY=unset\n"), "{stdout}");
    assert!(stdout.contains("SHELL_CFG=unset\n"), "{stdout}");
    assert!(stdout.contains("SHELL_MARKER=unset\n"), "{stdout}");

    // 3. Profile env cannot forge KRILL_OPENCODE_INSTRUCTIONS_DIR to bypass credential clearing.
    let mut forged = profile(&["opencode"]);
    forged
        .env
        .insert("KRILL_OPENCODE_INSTRUCTIONS_DIR".into(), "/forged".into());
    let mut login = Launch {
        argv: Vec::new(),
        env: vec![kv("KRILL_OPENCODE_INSTRUCTIONS_DIR", "/inherited")],
    };
    apply_account_env(&mut login, &forged, None, Some(&isolated));
    assert!(
        !login
            .env
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case(b"KRILL_OPENCODE_INSTRUCTIONS_DIR"))
    );

    claude::discard(&state, krill_proto::SessionId(951));
    claude::discard(&state, krill_proto::SessionId(952));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn preflight_sets_ssh_connection_for_antigravity_alias_and_spliced_args() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = std::env::temp_dir().join(format!("krill-dc35-preflight-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let zdot = dir.join("zdot");
    std::fs::create_dir_all(&zdot).unwrap();
    let exe = dir.join("antigravity");
    std::fs::write(
        &exe,
        "#!/bin/sh\nprintf 'SSH=%s\\n' \"${SSH_CONNECTION-unset}\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
    let done_shell = dir.join("done-shell");
    std::fs::write(&done_shell, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&done_shell, std::fs::Permissions::from_mode(0o700)).unwrap();

    let run_with = |args: &[&str]| -> String {
        let mut launch = wrap(
            &profile(args),
            Permission::Manual,
            Shell::Login.launch_with(Some(&user()), vec![kv("PATH", "/usr/bin:/bin")]),
        );
        launch
            .env
            .retain(|(k, _)| !matches!(k.as_slice(), b"HOME" | b"ZDOTDIR" | b"SSH_CONNECTION"));
        launch.env.extend([
            kv("HOME", zdot.to_str().unwrap()),
            kv("ZDOTDIR", zdot.to_str().unwrap()),
            kv("SHELL", done_shell.to_str().unwrap()),
        ]);
        let (prog, argv) = launch.argv.split_first().unwrap();
        let out = Command::new(OsStr::from_bytes(prog))
            .args(argv.iter().map(|a| OsStr::from_bytes(a)))
            .env_clear()
            .envs(
                launch
                    .env
                    .iter()
                    .map(|(k, v)| (OsStr::from_bytes(k), OsStr::from_bytes(v))),
            )
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    let exe_str = exe.to_str().unwrap();
    let with_spliced = run_with(&[
        exe_str,
        "--add-dir",
        "/tmp/bot-home",
        "--gemini_dir=/tmp/profile/.gemini",
    ]);
    assert!(with_spliced.contains("SSH=krill\n"), "{with_spliced}");

    let without_gemini = run_with(&[exe_str, "--add-dir", "/tmp/bot-home"]);
    assert!(without_gemini.contains("SSH=unset\n"), "{without_gemini}");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn upsert_codex_project_trust_handles_commented_headers_and_guards_other_tables() {
    // Commented following header `[features] # enabled` must end the project section
    // so `trust_level = "trusted"` is placed in `[projects."/ws"]`, never `[features]`.
    let with_commented_next = "\
[projects.\"/ws\"]
sandbox_mode = \"workspace-write\"

[features] # enabled
multi_agent = true
";
    let (next, changed) =
        upsert_codex_project_trust_checked(with_commented_next, "/ws").expect("valid update");
    assert!(changed);
    let parsed: toml::Value = toml::from_str(&next).unwrap();
    assert_eq!(
        parsed["projects"]["/ws"]["trust_level"].as_str(),
        Some("trusted")
    );
    assert_eq!(
        parsed["projects"]["/ws"]["sandbox_mode"].as_str(),
        Some("workspace-write")
    );
    assert!(parsed["features"].get("trust_level").is_none());
    assert_eq!(parsed["features"]["multi_agent"].as_bool(), Some(true));

    // Commented target header and `#` inside a quoted path must match cleanly without duplicating.
    let with_hash_path = "\
[projects.\"/tmp/a#b\"] # my project
foo = 1
[other] # trailing comment
bar = 2
";
    let (next_hash, changed_hash) =
        upsert_codex_project_trust_checked(with_hash_path, "/tmp/a#b").expect("hash path update");
    assert!(changed_hash);
    let parsed_hash: toml::Value = toml::from_str(&next_hash).unwrap();
    assert_eq!(
        parsed_hash["projects"]["/tmp/a#b"]["trust_level"].as_str(),
        Some("trusted")
    );
    assert!(parsed_hash["other"].get("trust_level").is_none());

    // Existing dotted-key untrusted choice must not be overwritten or duplicated.
    let dotted_untrusted = "projects.\"/ws\".trust_level = \"untrusted\"\n";
    assert!(upsert_codex_project_trust_checked(dotted_untrusted, "/ws").is_none());
}

#[test]
fn launch_selected_in_with_bot_mcp_cleans_up_claude_files_on_intermediate_failure() {
    let dir = std::env::temp_dir().join(format!(
        "krill-claude-launch-cleanup-{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    let state = dir.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let claude_exe = dir.join("claude");
    std::fs::write(&claude_exe, "#!/bin/sh\nprintf '2.1.299\\n'\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&claude_exe, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    // A conflicting `--settings` flag causes `settings.launch(...)` to fail after `Settings::create`
    // and `add_directories` have already written the settings file.
    let bad_claude = profile(&[
        claude_exe.to_str().unwrap(),
        "--settings",
        "/tmp/other.json",
    ]);
    let session = krill_proto::SessionId(942);
    let bot_mcp = BotMcpLaunchConfig {
        bot_home: Some(dir.join("bot-home")),
        instructions: Some("bot instructions".into()),
        ..BotMcpLaunchConfig::default()
    };
    let err = launch_selected_in_with_bot_mcp(
        &bad_claude,
        Permission::Manual,
        session,
        Some(&state),
        None,
        Some(&dir),
        Some(&bot_mcp),
    );
    assert!(err.is_err());
    let leftovers: Vec<_> = std::fs::read_dir(state.join("claude-settings"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert!(
        leftovers.is_empty(),
        "failed launch must not leak claude settings/mcp/instruction files: {leftovers:?}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn fast_shell_launch_skips_startup_rc_files_and_keeps_wrapper_contract() {
    let dir = std::env::temp_dir().join(format!("krill-fast-shell-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let home = dir.join("home");
    let bin = home.join(".local/bin");
    std::fs::create_dir_all(&bin).unwrap();
    // Simulate a broken/hanging .zprofile that would stall `-l -i -c` forever.
    std::fs::write(home.join(".zprofile"), "sleep 60\n").unwrap();
    let fake_agy = bin.join("agy");
    std::fs::write(
        &fake_agy,
        "#!/bin/sh\nprintf 'AGY_OK ZDOT=%s HERDR=%s TOKEN=%s\\n' \"${ZDOTDIR-unset}\" \"${HERDR_ENV-unset}\" \"${USER_EXPORT-unset}\"\n",
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&fake_agy, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    let u = User {
        name: b"owen".to_vec(),
        home: home.as_os_str().as_bytes().to_vec(),
        shell: b"/bin/zsh".to_vec(),
    };
    let mut login = Shell::Login.launch_with_lang(Some(&u), polluted(), None);
    login.env.push(kv("MK_PANE_ID", "42"));
    login.env.push(kv("ZDOTDIR", "/tmp/krill-managed-zdot"));
    login.env.push(kv("KRILL_ORIG_ZDOTDIR", ""));
    let agy_profile = profile(&["agy"]);

    // 1. Probed login env succeeds -> uses `zsh -f +i -c` and merges user exports.
    let probed = vec![
        kv("PATH", &format!("{}:/usr/bin:/bin", bin.display())),
        kv("USER_EXPORT", "from-profile"),
    ];
    let fast = wrap_account_with_probed_env(
        &agy_profile,
        Permission::Manual,
        login.clone(),
        None,
        ProbedLoginEnv::Ready(probed),
    );
    let argv: Vec<_> = fast
        .argv
        .iter()
        .map(|a| String::from_utf8_lossy(a))
        .collect();
    assert_eq!(argv[..4], ["/bin/zsh", "-f", "+i", "-c"]);
    assert_eq!(argv[5], WRAPPER_ARG0);
    assert_eq!(argv[7..], ["agy"]);
    assert!(crate::registry::is_wrapper_argv(&fast.argv));

    // Actually run the fast-path launch with SHELL=/usr/bin/true (so post-agent exec exits immediately)
    // and verify it completes without executing the hanging `sleep 60` in .zprofile!
    let mut exec_env = fast.env.clone();
    exec_env.retain(|(k, _)| k.as_slice() != b"SHELL");
    exec_env.push(kv("SHELL", "/usr/bin/true"));
    let (prog, args) = fast.argv.split_first().unwrap();
    let started = Instant::now();
    let out = Command::new(OsStr::from_bytes(prog))
        .args(args.iter().map(|a| OsStr::from_bytes(a)))
        .env_clear()
        .envs(
            exec_env
                .iter()
                .map(|(k, v)| (OsStr::from_bytes(k), OsStr::from_bytes(v))),
        )
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "fast launch must bypass hanging .zprofile, took {:?}",
        started.elapsed()
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("AGY_OK ZDOT=unset HERDR=1 TOKEN=from-profile"),
        "unexpected stdout={stdout:?} stderr={:?}",
        String::from_utf8_lossy(&out.stderr)
    );

    // 2. Probed login env failed/timed out (`Unavailable`) -> fallback PATH still finds ~/.local/bin/agy
    // and launches via `-f +i -c` instead of hanging on .zprofile!
    let fallback = wrap_account_with_probed_env(
        &agy_profile,
        Permission::Manual,
        login,
        None,
        ProbedLoginEnv::Unavailable,
    );
    let fb_argv: Vec<_> = fallback
        .argv
        .iter()
        .map(|a| String::from_utf8_lossy(a))
        .collect();
    assert_eq!(fb_argv[..4], ["/bin/zsh", "-f", "+i", "-c"]);

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn preflight_injects_host_gemini_dir_without_forcing_ssh_or_file_storage() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = std::env::temp_dir().join(format!("krill-agy-preflight-gd-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let home = dir.join("home");
    let bin = home.join(".local/bin");
    std::fs::create_dir_all(&bin).unwrap();
    let agy_bin = bin.join("agy");
    std::fs::write(
        &agy_bin,
        "#!/bin/sh\nprintf 'ARGS=%s|SSH=%s|FORCE=%s\\n' \"$*\" \"${SSH_CONNECTION-unset}\" \"${AGY_CLI_FORCE_FILE_TOKEN_STORAGE-unset}\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&agy_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    // 1. Standard native host launch: injects --gemini_dir=$HOME/.gemini, strips leaked
    //    SSH_CONNECTION=krill, and does NOT force AGY_CLI_FORCE_FILE_TOKEN_STORAGE.
    let out = std::process::Command::new("/bin/sh")
        .args([
            "-c",
            PREFLIGHT,
            WRAPPER_ARG0,
            "hint",
            "agy",
            "--mode",
            "yolo",
        ])
        .env_clear()
        .env("HOME", &home)
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("KRILL_ACCOUNT_PROVIDER", "agy")
        .env("SSH_CONNECTION", "krill")
        .env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1")
        .env("SHELL", "/bin/sh")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let expected_gd = format!("--gemini_dir={}/.gemini --mode yolo", home.display());
    assert!(
        stdout.contains(&format!("ARGS={expected_gd}|SSH=unset|FORCE=unset")),
        "unexpected stdout={stdout:?} stderr={:?}",
        String::from_utf8_lossy(&out.stderr)
    );

    // 2. Host with explicit AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1 (without fake SSH_CONNECTION=krill)
    //    preserves AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1 and still injects host --gemini_dir.
    let out2 = std::process::Command::new("/bin/sh")
        .args(["-c", PREFLIGHT, WRAPPER_ARG0, "hint", "agy", "--version"])
        .env_clear()
        .env("HOME", &home)
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("KRILL_ACCOUNT_PROVIDER", "agy")
        .env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1")
        .env("SHELL", "/bin/sh")
        .output()
        .unwrap();
    let stdout2 = String::from_utf8_lossy(&out2.stdout);
    let expected_gd2 = format!("--gemini_dir={}/.gemini --version", home.display());
    assert!(
        stdout2.contains(&format!("ARGS={expected_gd2}|SSH=unset|FORCE=1")),
        "unexpected stdout2={stdout2:?} stderr={:?}",
        String::from_utf8_lossy(&out2.stderr)
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn opencode_and_pi_bot_mcp_injection_and_cleanup() {
    let dir =
        std::env::temp_dir().join(format!("krill-pi-opencode-bot-mcp-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let state = dir.join("state");
    std::fs::create_dir_all(&state).unwrap();

    let bot_mcp = BotMcpLaunchConfig {
        bot_home: Some(dir.join("bot-home")),
        http_servers: vec![BotMcpHttpServer {
            id: "krill".into(),
            url: "http://127.0.0.1:43210/bot-tools/krill/mcp".into(),
            bearer_token: "secret-tok".into(),
        }],
        stdio_servers: vec![BotMcpStdioServer {
            id: "local-tool".into(),
            command: vec!["node".into(), "server.js".into()],
            env: vec![("API_KEY".into(), "k123".into())],
        }],
        instructions: Some("You are a test bot.".into()),
    };

    // 1. OpenCode 2 merges model override + bot MCP into KRILL_OPENCODE_CONFIG_CONTENT + keeps --standalone.
    let mut oc2 = krill_proto::agent::Agents::load(None)
        .unwrap()
        .resolve("opencode2")
        .unwrap()
        .1
        .clone();
    krill_proto::agent::apply_launch_overrides(
        "opencode2",
        &mut oc2,
        &krill_proto::agent::LaunchOverrides {
            model: Some("opencode-go/deepseek-v4.1-flash".into()),
            effort: None,
        },
    )
    .unwrap();
    let oc_session = krill_proto::SessionId(9801);
    let (oc_launch, _, _) = launch_selected_in_with_bot_mcp(
        &oc2,
        Permission::Manual,
        oc_session,
        Some(&state),
        None,
        Some(&dir),
        Some(&bot_mcp),
    )
    .unwrap();
    let oc_argv: Vec<String> = oc_launch
        .argv
        .iter()
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();
    assert!(oc_argv.contains(&"--standalone".to_owned()), "{oc_argv:?}");
    assert!(!oc_argv.contains(&"--model".to_owned()), "{oc_argv:?}");
    let oc_cfg_raw = oc_launch
        .env
        .iter()
        .find(|(k, _)| k.as_slice() == b"KRILL_OPENCODE_CONFIG_CONTENT")
        .map(|(_, v)| String::from_utf8_lossy(v).into_owned())
        .expect("KRILL_OPENCODE_CONFIG_CONTENT must be set");
    let oc_cfg: serde_json::Value = serde_json::from_str(&oc_cfg_raw).unwrap();
    assert_eq!(oc_cfg["model"], "opencode-go/deepseek-v4.1-flash");
    assert_eq!(oc_cfg["mcp"]["krill"]["type"], "remote");
    assert_eq!(
        oc_cfg["mcp"]["krill"]["headers"]["Authorization"],
        "Bearer secret-tok"
    );
    assert_eq!(oc_cfg["mcp"]["local-tool"]["type"], "local");
    assert_eq!(
        oc_cfg["mcp"]["local-tool"]["command"],
        serde_json::json!(["node", "server.js"])
    );
    assert_eq!(
        oc_cfg["mcp"]["local-tool"]["environment"]["API_KEY"],
        "k123"
    );
    assert!(opencode_version_supports_standalone("2.4.2"));
    assert!(!opencode_version_supports_standalone("1.18.32"));
    claude::discard(&state, oc_session);

    // 2. Pi creates a 0600 --extension script + KRILL_PI_MCP_SERVERS env and cleans it up via discard.
    let pi = krill_proto::agent::Agents::load(None)
        .unwrap()
        .resolve("pi")
        .unwrap()
        .1
        .clone();
    let pi_session = krill_proto::SessionId(9802);
    let (pi_launch, _, _) = launch_selected_in_with_bot_mcp(
        &pi,
        Permission::Manual,
        pi_session,
        Some(&state),
        None,
        Some(&dir),
        Some(&bot_mcp),
    )
    .unwrap();
    let pi_argv: Vec<String> = pi_launch
        .argv
        .iter()
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();
    let ext_pos = pi_argv
        .iter()
        .position(|a| a == "--extension")
        .expect("pi launch must include --extension for bot MCP");
    let ext_path = PathBuf::from(&pi_argv[ext_pos + 1]);
    assert!(
        ext_path.is_file(),
        "extension file must exist: {ext_path:?}"
    );
    let ext_src = std::fs::read_to_string(&ext_path).unwrap();
    assert!(ext_src.contains("registerMcpServer"));
    assert!(
        !ext_src.contains("secret-tok"),
        "secret must not be written to extension file"
    );
    let pi_mcp_raw = pi_launch
        .env
        .iter()
        .find(|(k, _)| k.as_slice() == b"KRILL_PI_MCP_SERVERS")
        .map(|(_, v)| String::from_utf8_lossy(v).into_owned())
        .expect("KRILL_PI_MCP_SERVERS must be set");
    let pi_mcp: serde_json::Value = serde_json::from_str(&pi_mcp_raw).unwrap();
    assert_eq!(
        pi_mcp["krill"]["url"],
        "http://127.0.0.1:43210/bot-tools/krill/mcp"
    );
    assert_eq!(
        pi_mcp["krill"]["headers"]["Authorization"],
        "Bearer secret-tok"
    );
    assert_eq!(pi_mcp["local-tool"]["command"], "node");
    assert_eq!(
        pi_mcp["local-tool"]["args"],
        serde_json::json!(["server.js"])
    );

    claude::discard(&state, pi_session);
    assert!(
        !ext_path.exists(),
        "claude::discard must remove per-session Pi MCP extension"
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn daemon1_bot_home_pre_trusted_unconditionally_while_external_workspace_stays_gated() {
    let dir = std::env::temp_dir().join(format!("daemon1-pretrust-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let home = dir.join("home");
    let state_dir = dir.join("state");
    let bot_home = state_dir.join("bots").join("my-helper");
    let ext_repo = dir.join("external-repo");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&bot_home).unwrap();
    std::fs::create_dir_all(&ext_repo).unwrap();

    assert!(!super::is_trust_preset_enabled_in(Some(&state_dir)));

    let bot_cwd = bot_home.as_os_str().as_bytes();
    let ext_cwd = ext_repo.as_os_str().as_bytes();
    let fake_krill = dir.join("fake-krill");
    std::fs::write(&fake_krill, "#!/bin/sh\nexit 0\n").unwrap();

    // 1. External user workspace with preset OFF must NOT pre-trust claude/codex/cursor.
    for id in ["claude", "codex", "cursor"] {
        let prof = profile(&[id]);
        assert!(
            !super::pre_trust_workspace_for_home(
                Some(&home),
                Some(&fake_krill),
                &prof,
                ext_cwd,
                None,
                Some(&state_dir),
                false,
            ),
            "{id} must remain gated on external workspace when trust preset is off"
        );
    }
    assert!(!home.join(".claude.json").exists());
    assert!(!home.join(".codex/config.toml").exists());
    assert!(
        !home.join(".cursor/projects").exists(),
        "external workspace must not create Cursor .workspace-trusted marker when preset is off"
    );

    // 2. Krill-owned bot home (`<state_dir>/bots/<slug>`) MUST pre-trust ALL four unconditionally
    //    even with trust preset OFF.
    for id in ["claude", "codex", "cursor", "agy"] {
        let prof = profile(&[id]);
        assert!(
            super::pre_trust_workspace_for_home(
                Some(&home),
                Some(&fake_krill),
                &prof,
                bot_cwd,
                None,
                Some(&state_dir),
                false,
            ),
            "{id} must unconditionally pre-trust Krill-owned bot home"
        );
    }
    let claude_json = std::fs::read_to_string(home.join(".claude.json")).unwrap();
    assert!(claude_json.contains("my-helper"), "{claude_json}");
    let codex_toml = std::fs::read_to_string(home.join(".codex/config.toml")).unwrap();
    assert!(codex_toml.contains("my-helper"), "{codex_toml}");
    let canon_bot = krill_proto::os::canonicalize(&bot_home).unwrap_or_else(|_| bot_home.clone());
    let cursor_slug = super::cursor_project_slug(canon_bot.to_str().unwrap());
    let cursor_marker = home
        .join(".cursor/projects")
        .join(&cursor_slug)
        .join(".workspace-trusted");
    assert!(
        cursor_marker.is_file(),
        "Cursor bot home trust marker must exist on disk at {}",
        cursor_marker.display()
    );
    let cursor_json = std::fs::read_to_string(&cursor_marker).unwrap();
    assert!(cursor_json.contains("my-helper"), "{cursor_json}");
    let agy_settings =
        std::fs::read_to_string(home.join(".gemini/antigravity-cli/settings.json")).unwrap();
    assert!(agy_settings.contains("my-helper"), "{agy_settings}");
    // DAEMON-7: spawning an agy bot also auto-installs Krill's async agy hook bundle.
    let agy_hooks = std::fs::read_to_string(home.join(".gemini/config/hooks.json")).unwrap();
    assert!(
        agy_hooks.contains("\"krill\"")
            && agy_hooks.contains(krill_proto::agent::hooks::AGY_ASYNC_HOOK_MARKER),
        "agy bot spawn must auto-install Krill async hooks: {agy_hooks}"
    );

    // 3. Re-running ensure_agy_hooks_installed_in is idempotent and preserves user hooks.
    let hooks_path = home.join(".gemini/config/hooks.json");
    std::fs::write(&hooks_path, r#"{"userHook":{"Stop":[]}}"#).unwrap();
    assert!(super::ensure_agy_hooks_installed_in(&home, &fake_krill).unwrap());
    let merged = std::fs::read_to_string(&hooks_path).unwrap();
    assert!(merged.contains("\"userHook\""), "{merged}");
    assert!(merged.contains("\"krill\""), "{merged}");
    assert!(!super::ensure_agy_hooks_installed_in(&home, &fake_krill).unwrap());

    // 4. Legacy async bundles ({"decision":"ask"} or empty-stdout PreToolUse) are upgraded
    //    in place to {"decision":"allow"} while preserving third-party hooks.
    let third_party = serde_json::json!({
        "PreToolUse": [{
            "matcher": "*",
            "hooks": [{"type": "command", "command": "orca-status && printf '{\"decision\":\"ask\"}\\n'"}]
        }]
    });
    let legacy_ask_cmd = format!(
        "/bin/sh -c 'export MK_HOOK_EVENT='\"'\"'PreToolUse'\"'\"' {}=\"${{PPID:-}}\"; printf '\"'\"'{{\"decision\":\"ask\"}}\\n'\"'\"'; if [ -n \"${{MK_PANE_ID:-}}\" ]; then ( exec '\"'\"'/Applications/Krill.app/Contents/MacOS/krill'\"'\"' hook agy '\"'\"'PreToolUse'\"'\"' ) & fi'",
        krill_proto::agent::hooks::AGY_ASYNC_HOOK_MARKER
    );
    let legacy_empty_cmd = format!(
        "/bin/sh -c 'export MK_HOOK_EVENT='\"'\"'PreToolUse'\"'\"' {}=\"${{PPID:-}}\"; exec 3<&0; if [ -n \"${{MK_PANE_ID:-}}\" ]; then ( exec '\"'\"'/Applications/Krill.app/Contents/MacOS/krill'\"'\"' hook agy '\"'\"'PreToolUse'\"'\"' ) & fi; exec 3<&-'",
        krill_proto::agent::hooks::AGY_ASYNC_HOOK_MARKER
    );
    for (label, legacy_cmd) in [
        ("decision-ask", legacy_ask_cmd),
        ("empty-stdout", legacy_empty_cmd),
    ] {
        let legacy_hooks = serde_json::json!({
            "orca-status": third_party,
            "krill": {
                "PreToolUse": [{
                    "matcher": "*",
                    "hooks": [{"type": "command", "command": legacy_cmd, "timeout": 10}]
                }]
            }
        });
        std::fs::write(
            &hooks_path,
            serde_json::to_string_pretty(&legacy_hooks).unwrap(),
        )
        .unwrap();
        assert!(
            super::ensure_agy_hooks_installed_in(&home, &fake_krill).unwrap(),
            "{label}"
        );
        let upgraded: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&hooks_path).unwrap()).unwrap();
        assert_eq!(upgraded["orca-status"], third_party, "{label}");
        let pre_entries = upgraded["krill"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre_entries.len(), 1, "{label}");
        let pre_cmd = pre_entries[0]["hooks"][0]["command"].as_str().unwrap();
        assert!(
            pre_cmd.contains(krill_proto::agent::hooks::AGY_ASYNC_HOOK_MARKER),
            "{label}"
        );
        assert!(pre_cmd.contains(r#""decision":"allow""#), "{label}");
        assert!(!pre_cmd.contains(r#""decision":"ask""#), "{label}");
        assert!(
            !super::ensure_agy_hooks_installed_in(&home, &fake_krill).unwrap(),
            "{label}"
        );
    }

    std::fs::remove_dir_all(&dir).ok();
}
