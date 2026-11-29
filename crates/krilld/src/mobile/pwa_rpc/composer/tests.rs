use super::*;
fn stored(profile: &str, account: Option<LaunchAccount>) -> StoredLaunch {
    StoredLaunch {
        profile: profile.into(),
        permission: krill_proto::agent::Permission::Manual,
        session_id: None,
        transcript_path: None,
        cwd: Vec::new(),
        hibernation_blocked: true,
        account,
        bot_instructions: None,
        launched_at: None,
    }
}
#[test]
fn canonical_hook_keeps_custom_profile_account_and_cwd_relative_scope() {
    let agents=Agents::load(Some("[agent.work]\nname = 'Work'\nlaunch = ['codex']\n[agent.work.env]\nCODEX_HOME = 'profile'\n")).unwrap();
    let mut launch = stored("work", None);
    let ctx = resolve(
        Path::new("/host"),
        Path::new("/repo"),
        "codex",
        Some(&launch),
        &agents,
        |_| Some("/wrong".into()),
    );
    assert_eq!(ctx.agent, "codex");
    assert_eq!(ctx.config, Some(PathBuf::from("/repo/profile")));
    launch.account = Some(LaunchAccount {
        id: "account".into(),
        env_key: "CODEX_HOME".into(),
        dir: "/account".into(),
    });
    assert_eq!(
        resolve(
            Path::new("/host"),
            Path::new("/repo"),
            "codex",
            Some(&launch),
            &agents,
            |_| None
        )
        .config,
        Some(PathBuf::from("/account"))
    );
    launch.account.as_mut().unwrap().dir.clear();
    assert_eq!(
        resolve(
            Path::new("/host"),
            Path::new("/repo"),
            "codex",
            Some(&launch),
            &agents,
            |_| Some("/wrong".into())
        )
        .config,
        None
    );
}
#[test]
fn agy_config_env_and_changed_provider_do_not_reuse_wrong_account() {
    let agents = Agents::load(None).unwrap();
    let launch = stored(
        "agy",
        Some(LaunchAccount {
            id: "agy".into(),
            env_key: "ANTIGRAVITY_CLI_HOME".into(),
            dir: "/agy".into(),
        }),
    );
    assert_eq!(
        resolve(
            Path::new("/host"),
            Path::new("/repo"),
            "antigravity",
            Some(&launch),
            &agents,
            |_| None
        )
        .config,
        Some(PathBuf::from("/agy"))
    );
    let changed = resolve(
        Path::new("/host"),
        Path::new("/repo"),
        "claude",
        Some(&launch),
        &agents,
        |key| (key == "CLAUDE_CONFIG_DIR").then(|| "/claude".into()),
    );
    assert_eq!(changed.agent, "claude");
    assert_eq!(changed.config, Some(PathBuf::from("/claude")));
}

#[test]
fn observed_known_provider_wins_over_shell_wrapper() {
    let agents = Agents::load(Some(
        "[agent.claude]\nname='Wrapped Claude'\nlaunch=['/bin/sh']\n",
    ))
    .unwrap();
    let ctx = resolve(
        Path::new("/home"),
        Path::new("/repo"),
        "claude",
        None,
        &agents,
        |_| None,
    );
    assert_eq!(ctx.agent, "claude");
}

#[test]
fn command_context_changes_for_real_account_profile_binding_without_exposing_paths() {
    let agents = Agents::load(None).unwrap();
    let mut launch = stored(
        "codex",
        Some(LaunchAccount {
            id: "same-account-id".into(),
            env_key: "CODEX_HOME".into(),
            dir: "/private/account-a".into(),
        }),
    );
    let before = command_context(Some(&launch), &agents, "codex");
    launch.account.as_mut().unwrap().dir = "/private/account-b".into();
    let after = command_context(Some(&launch), &agents, "codex");
    assert_ne!(before, after);
    assert_eq!(before.len(), 64);
    assert!(before.chars().all(|c| c.is_ascii_hexdigit()));
    launch.profile = "claude".into();
    assert_ne!(after, command_context(Some(&launch), &agents, "claude"));
    assert!(!before.contains("private"));
}
#[test]
fn model_discovery_uses_account_and_never_claims_config_is_current_or_applied() {
    let root = std::env::temp_dir().join(format!("krill-composer-models-{}", std::process::id()));
    fs::create_dir_all(root.join("account")).unwrap();
    fs::write(root.join("account/models_cache.json"),r#"{"models":[{"slug":"actual-model","display_name":"Actual"},{"slug":"hidden-model","visibility":"hide"},{"slug":"bad\n/model"}]}"#).unwrap();
    fs::write(
        root.join("account/config.toml"),
        "model = 'configured-model'\nsecret='private'\n",
    )
    .unwrap();
    let ctx = Context {
        home: root.clone(),
        cwd: root.clone(),
        agent: "codex".into(),
        config: Some(root.join("account")),
        env: BTreeMap::new(),
    };
    let value = ctx.models();
    assert_eq!(value["supported"], false);
    assert!(value["current"].is_null());
    assert_eq!(value["items"].as_array().unwrap().len(), 2);
    assert!(!value.to_string().contains("private"));
    assert_eq!(ctx.set_model("actual-model").unwrap()["applied"], false);
    for id in ["forged", "actual-model\r/model", "../config", ""] {
        assert!(ctx.set_model(id).is_err());
    }
    assert_eq!(
        fs::read_to_string(root.join("account/config.toml")).unwrap(),
        "model = 'configured-model'\nsecret='private'\n"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn reasoning_choices_are_model_scoped_and_reject_command_text() {
    let catalog = json!({"items":[{"id":"observed-model","efforts":["low","high"],"default_effort":"low"},{"id":"other-model","efforts":["max"],"default_effort":"max"}]});
    assert!(validate_effort(&catalog, "observed-model", Some("high")).is_ok());
    assert!(validate_effort(&catalog, "observed-model", None).is_ok());
    for effort in ["max", "high\n/model", "--speed=fast", "", "ultra"] {
        assert!(validate_effort(&catalog, "observed-model", Some(effort)).is_err());
    }
    assert!(validate_effort(&catalog, "other-model", Some("max")).is_ok());
}

#[test]
fn live_model_switch_does_not_reuse_the_previous_context_window() {
    let mut metadata = json!({"model":"before-model","effort":"high","context":{"percent":80}});
    observe_live_model(&mut metadata, "before-model");
    assert_eq!(metadata["context"]["percent"], 80);
    observe_live_model(&mut metadata, "after-model");
    assert_eq!(metadata["model"], "after-model");
    assert!(metadata["context"].is_null());
    assert!(metadata["effort"].is_null());
}

#[test]
fn windows_platform_blocks_model_and_effort_changes() {
    assert!(ensure_model_change_platform(false).is_ok());
    let err = ensure_model_change_platform(true).unwrap_err();
    assert_eq!(err.to_string(), WINDOWS_UNAVAILABLE);
}

#[test]
fn only_pre_write_wait_errors_are_queueable_never_validation_or_post_write_errors() {
    for wait_msg in [
        "Wait for an idle Antigravity chat with an empty composer.",
        "Wait for an idle Codex 0.164.0 or later chat with an empty native composer",
        "Wait for an idle Claude Code 2.1.311 or later chat with an empty native composer",
        "Wait for the running agent to become idle",
        "Terminal input is busy",
        "Antigravity models are still loading. Try again in a moment.",
    ] {
        assert!(
            is_queueable_wait_error(&io::Error::other(wait_msg)),
            "expected queueable wait error: {wait_msg}"
        );
    }

    for non_queueable in [
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Model is not in this session's discovered catalog",
        ),
        io::Error::new(io::ErrorKind::InvalidInput, "Wait for forged invalid input"),
        io::Error::new(io::ErrorKind::NotFound, "session closed"),
        io::Error::new(io::ErrorKind::Unsupported, "unsupported provider"),
        io::Error::other(WINDOWS_UNAVAILABLE),
        io::Error::other("Native command echo was not recognized; no Enter was sent"),
        io::Error::other(
            "Antigravity received the model command, but its confirmation was not recognized. It will not be resent.",
        ),
    ] {
        assert!(
            !is_queueable_wait_error(&non_queueable),
            "must NOT queue: {non_queueable}"
        );
    }
}

#[test]
fn queued_reply_reports_applied_queued_and_preserves_effort_clear() {
    let with_effort = queued_reply(&ResolvedSelection {
        model: Some("gemini-4-carbon".into()),
        label: Some("Gemini 4 Carbon".into()),
        effort: Some("high".into()),
        clear_effort: false,
    });
    assert_eq!(with_effort["applied"], true);
    assert_eq!(with_effort["queued"], true);
    assert_eq!(with_effort["supported"], true);
    assert_eq!(with_effort["model"], "gemini-4-carbon");
    assert_eq!(with_effort["label"], "Gemini 4 Carbon");
    assert_eq!(with_effort["effort"], "high");

    let cleared = queued_reply(&ResolvedSelection {
        model: Some("gemini-pro-orchestrator".into()),
        label: Some("Orchestrator".into()),
        effort: None,
        clear_effort: true,
    });
    assert_eq!(cleared["applied"], true);
    assert_eq!(cleared["queued"], true);
    assert!(cleared["effort"].is_null());
}
