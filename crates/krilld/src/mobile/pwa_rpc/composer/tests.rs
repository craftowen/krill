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

#[test]
fn pending_worker_slot_release_does_not_evict_successor_worker_on_drop() {
    let models = Mutex::new(HashMap::new());
    let workers = Mutex::new(HashSet::new());
    let id = SessionId(42);
    let ctx = Context {
        home: PathBuf::from("/home"),
        cwd: PathBuf::from("/repo"),
        agent: "claude".into(),
        config: None,
        env: BTreeMap::new(),
    };
    models.lock().unwrap().insert(
        id,
        PendingModelChange {
            generation: 1,
            context: ctx.clone(),
            model: Some("opus".into()),
            label: Some("Opus".into()),
            effort: None,
            clear_effort: false,
        },
    );
    workers.lock().unwrap().insert(id);

    let mut worker1 = PendingWorkerSlot::new(id, &models, &workers);
    assert!(
        worker1.release_if_empty(Some(1), false),
        "worker 1 releases its slot once generation 1 completes"
    );
    assert!(!workers.lock().unwrap().contains(&id));

    // Before worker 1's guard drops, a new selection spawns worker 2 for the same session.
    models.lock().unwrap().insert(
        id,
        PendingModelChange {
            generation: 2,
            context: ctx,
            model: Some("sonnet".into()),
            label: Some("Sonnet".into()),
            effort: None,
            clear_effort: false,
        },
    );
    assert!(workers.lock().unwrap().insert(id));

    // Dropping the disarmed worker 1 slot must NOT erase worker 2's active slot or pending entry.
    drop(worker1);
    assert!(
        workers.lock().unwrap().contains(&id),
        "dropping a released worker slot must preserve successor worker registration"
    );
    assert_eq!(
        models.lock().unwrap().get(&id).map(|p| p.generation),
        Some(2)
    );
}

#[test]
fn pending_worker_slot_panic_drop_cleans_up_pending_model_and_worker() {
    let models = Mutex::new(HashMap::new());
    let workers = Mutex::new(HashSet::new());
    let id = SessionId(99);
    models.lock().unwrap().insert(
        id,
        PendingModelChange {
            generation: 1,
            context: Context {
                home: PathBuf::from("/home"),
                cwd: PathBuf::from("/repo"),
                agent: "codex".into(),
                config: None,
                env: BTreeMap::new(),
            },
            model: Some("gpt-5".into()),
            label: Some("GPT-5".into()),
            effort: None,
            clear_effort: false,
        },
    );
    workers.lock().unwrap().insert(id);

    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _worker = PendingWorkerSlot::new(id, &models, &workers);
        panic!("simulated worker panic");
    }));
    assert!(panicked.is_err());
    assert!(
        !workers.lock().unwrap().contains(&id),
        "unwinding worker must release its worker slot"
    );
    assert!(
        !models.lock().unwrap().contains_key(&id),
        "unwinding worker must clear orphaned pending model state"
    );
}

#[test]
fn resolve_preserves_stored_agent_when_foreground_is_shell_and_supports_custom_display_names() {
    let agents = Agents::load(Some(
        "[agent.my-agy]\nname = '내 agy'\nlaunch = ['/usr/local/bin/antigravity-cli']\n[agent.my-agy.env]\nANTIGRAVITY_CLI_HOME = '/custom/agy'\n",
    ))
    .unwrap();

    // Wrapper shell foreground (`bash`) must not override a known stored agent launch.
    let launch = stored("my-agy", None);
    let wrapped = resolve(
        Path::new("/home"),
        Path::new("/repo"),
        "bash",
        Some(&launch),
        &agents,
        |_| None,
    );
    assert_eq!(wrapped.agent, "agy");
    assert_eq!(wrapped.config, Some(PathBuf::from("/custom/agy")));

    // Custom display name (`내 agy`) resolves to the underlying `agy` provider and retains env.
    let by_name = resolve(
        Path::new("/home"),
        Path::new("/repo"),
        "내 agy",
        Some(&launch),
        &agents,
        |_| None,
    );
    assert_eq!(by_name.agent, "agy");
    assert_eq!(by_name.config, Some(PathBuf::from("/custom/agy")));

    // Unregistered custom display name (`내 agy`) still resolves to `agy`.
    let unregistered = resolve(
        Path::new("/home"),
        Path::new("/repo"),
        "내 agy",
        None,
        &Agents::load(None).unwrap(),
        |_| None,
    );
    assert_eq!(unregistered.agent, "agy");
}

#[test]
fn catalog_contains_effort_validates_efforts_and_rejects_injection() {
    let catalog = json!({
        "items": [
            {"id": "gemini-4-argon", "efforts": ["low", "medium", "high"]},
            {"id": "gemini-pro-orchestrator", "efforts": []},
        ]
    });
    assert!(catalog_contains_effort(&catalog, "high"));
    assert!(catalog_contains_effort(&catalog, "MEDIUM"));
    assert!(!catalog_contains_effort(&catalog, "ultra"));
    assert!(!catalog_contains_effort(&catalog, "high\n/model"));
    assert!(!catalog_contains_effort(&catalog, ""));
}

#[test]
fn is_host_default_provider_home_matches_all_canonical_defaults() {
    let home = Path::new("/Users/owen");
    assert!(is_host_default_provider_home("claude", home, None));
    assert!(is_host_default_provider_home(
        "claude",
        home,
        Some(Path::new("/Users/owen/.claude"))
    ));
    assert!(is_host_default_provider_home(
        "codex",
        home,
        Some(Path::new("/Users/owen/.codex"))
    ));
    assert!(is_host_default_provider_home(
        "agy",
        home,
        Some(Path::new("/Users/owen/.gemini/antigravity-cli"))
    ));
    assert!(is_host_default_provider_home(
        "agy",
        home,
        Some(Path::new("/Users/owen/.gemini"))
    ));
    assert!(is_host_default_provider_home(
        "opencode",
        home,
        Some(Path::new("/Users/owen/.config/opencode"))
    ));
    assert!(is_host_default_provider_home(
        "pi",
        home,
        Some(Path::new("/Users/owen/.pi/agent"))
    ));
    assert!(!is_host_default_provider_home(
        "agy",
        home,
        Some(Path::new("/tmp/isolated-agy"))
    ));
    assert!(!is_host_default_provider_home(
        "claude",
        home,
        Some(Path::new("/tmp/isolated-claude"))
    ));
}
