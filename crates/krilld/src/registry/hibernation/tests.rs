use super::*;
use crate::holder::Holder;
use crate::os::OwnedFd;
use crate::scope::{Peer, Scope};
use krill_proto::agent::Permission;
use krill_proto::control::{AgentLaunch, Create, Program, Reply};
use krill_proto::holder::{FromHolder, ToHolder, VERSION};
use krill_proto::os::net::UnixStream;
use std::io::{Read as _, Write as _};

#[test]
fn unslept_session_is_never_automatically_restarted() {
    let reg = Registry::new(None, None);
    let peer = Peer {
        pid: None,
        scope: Scope::Full,
    };
    let create = Create {
        account: None,
        program: Program::Login,
        cwd: vec![],
        cols: 80,
        rows: 24,
    };
    assert_eq!(
        reg.wake_hibernated(&peer, SessionId(9), create),
        Ok(Reply::Hibernation { session: None })
    );
}

/// OWE-698: 휴면 뒤 계정을 바꿔도 깨우기는 실행 당시 계정의 `CLAUDE_CONFIG_DIR`로 띄운다.
/// holder가 받은 Spawn env를 관측하고 실패로 답해 실제 프로세스는 띄우지 않는다.
#[test]
fn wake_after_account_switch_keeps_launch_profile() {
    use crate::agent::control::LaunchAccount;
    use crate::usage::accounts;
    use krill_proto::usage::ProviderKind;
    let dir = std::env::temp_dir().join(format!("owe698-wake-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(dir.join("hibernated")).unwrap();
    let claude_exe = dir.join("claude");
    fs::write(&claude_exe, "#!/bin/sh\nprintf '2.1.299\\n'\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&claude_exe, fs::Permissions::from_mode(0o700)).unwrap();
    }
    fs::write(
        dir.join(krill_proto::agent::FILE_NAME),
        format!(
            "permission = \"manual\"\n[profiles.claude]\nname = \"Claude\"\nlaunch = [{:?}]\n",
            claude_exe.to_str().unwrap()
        ),
    )
    .unwrap();
    let home = accounts::default_home();
    let add = |label: &str| {
        let profile = dir.join(label);
        fs::create_dir_all(&profile).unwrap();
        let id = accounts::add_account(
            &home,
            Some(&dir),
            ProviderKind::Claude,
            label,
            None,
            profile.to_str().unwrap(),
        )
        .unwrap()
        .accounts
        .into_iter()
        .find(|a| a.label == label)
        .unwrap()
        .id;
        (id, profile.to_str().unwrap().to_owned())
    };
    let ((a, a_dir), (b, _)) = (add("A"), add("B"));
    accounts::switch_account(&home, Some(&dir), ProviderKind::Claude, &a).unwrap();

    let (daemon_end, mut holder_end) = UnixStream::pair().unwrap();
    for m in [
        FromHolder::Hello {
            version: VERSION,
            holder_pid: std::process::id(),
            inbox: false,
        },
        FromHolder::Ready,
    ] {
        holder_end.write_all(&m.encode().unwrap()).unwrap();
    }
    let (holder, link, _, _) = Holder::connect(OwnedFd::from(daemon_end)).unwrap();
    let reg = Registry::new(Some((holder, Vec::new())), Some(&dir));
    let old = SessionId(5);
    reg.agents
        .remember_session(
            old,
            &AgentLaunch {
                profile: "claude".into(),
                permission: Permission::Manual,
            },
            Some("11111111-2222-4333-8444-555555555555".into()),
            dir.as_os_str().as_encoded_bytes().to_vec(),
            Some(LaunchAccount {
                id: a,
                env_key: "CLAUDE_CONFIG_DIR".into(),
                dir: a_dir.clone(),
            }),
        )
        .unwrap();
    fs::write(dir.join("hibernated").join("5"), b"").unwrap();
    accounts::switch_account(&home, Some(&dir), ProviderKind::Claude, &b).unwrap();

    let observed = std::thread::spawn(move || {
        let mut header = [0; 4];
        holder_end.read_exact(&mut header).unwrap();
        let mut body = vec![0; usize::try_from(u32::from_le_bytes(header)).unwrap()];
        holder_end.read_exact(&mut body).unwrap();
        let (&[kind, fds], payload) = body.split_first_chunk::<2>().unwrap();
        let frame = krill_proto::holder::Frame {
            kind,
            fds,
            body: payload,
        };
        let ToHolder::Spawn { req, env, .. } = ToHolder::decode(frame).unwrap() else {
            panic!("expected Spawn");
        };
        let failed = FromHolder::Failed {
            req,
            errno: libc::EIO,
        };
        holder_end.write_all(&failed.encode().unwrap()).unwrap();
        (env, holder_end)
    });
    let peer = Peer {
        pid: None,
        scope: Scope::Full,
    };
    let create = Create {
        account: None,
        program: Program::Login,
        cwd: vec![],
        cols: 80,
        rows: 24,
    };
    let (env, holder_end) = std::thread::scope(|scope| {
        let holder = reg.holder.as_ref().unwrap();
        let pump = scope.spawn(move || holder.run(link, |_, _| {}));
        assert!(reg.wake_hibernated(&peer, old, create).is_err());
        let (env, holder_end) = observed.join().unwrap();
        // 링크를 닫아 `run`을 끝낸다.
        holder_end.shutdown(std::net::Shutdown::Both).unwrap();
        pump.join().unwrap();
        (env, holder_end)
    });
    let config: Vec<_> = env
        .iter()
        .filter(|(k, _)| k == b"CLAUDE_CONFIG_DIR")
        .map(|(_, v)| v.as_slice())
        .collect();
    assert_eq!(
        config,
        [a_dir.as_bytes()],
        "활성 계정 B가 아니라 실행 당시 A"
    );
    drop((holder_end, reg));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn idle_stop_policy_enforces_all_safety_exclusions() {
    let base = IdleStopProbe {
        is_bot_session: true,
        is_resumable: true,
        state: AgentState::Done,
        bot_turn_pending: false,
        bot_turns_queued: false,
        has_active_child_workers: false,
        is_attached_in_foreground: false,
        idle_elapsed_ok: true,
        quiet_ok: true,
    };
    let threshold = Some(Duration::from_mins(30));

    assert_eq!(
        evaluate_idle_stop(threshold, base),
        IdleStopDecision::Eligible
    );
    assert_eq!(evaluate_idle_stop(None, base), IdleStopDecision::Disabled);

    for active_state in [
        AgentState::Working,
        AgentState::Waiting,
        AgentState::Unknown,
        AgentState::Exited,
    ] {
        assert_eq!(
            evaluate_idle_stop(
                threshold,
                IdleStopProbe {
                    state: active_state,
                    ..base
                }
            ),
            IdleStopDecision::StateNotIdle(active_state)
        );
    }

    assert_eq!(
        evaluate_idle_stop(
            threshold,
            IdleStopProbe {
                is_bot_session: true,
                bot_turn_pending: true,
                ..base
            }
        ),
        IdleStopDecision::BotTurnPending
    );

    assert_eq!(
        evaluate_idle_stop(
            threshold,
            IdleStopProbe {
                is_bot_session: true,
                bot_turns_queued: true,
                ..base
            }
        ),
        IdleStopDecision::BotTurnsQueued
    );

    assert_eq!(
        evaluate_idle_stop(
            threshold,
            IdleStopProbe {
                has_active_child_workers: true,
                ..base
            }
        ),
        IdleStopDecision::ActiveChildWorkers
    );

    assert_eq!(
        evaluate_idle_stop(
            threshold,
            IdleStopProbe {
                is_attached_in_foreground: true,
                ..base
            }
        ),
        IdleStopDecision::AttachedInForeground
    );

    assert_eq!(
        evaluate_idle_stop(
            threshold,
            IdleStopProbe {
                is_resumable: false,
                ..base
            }
        ),
        IdleStopDecision::NotResumable
    );

    assert_eq!(
        evaluate_idle_stop(
            threshold,
            IdleStopProbe {
                idle_elapsed_ok: false,
                ..base
            }
        ),
        IdleStopDecision::NotIdleLongEnough
    );

    assert_eq!(
        evaluate_idle_stop(
            threshold,
            IdleStopProbe {
                quiet_ok: false,
                ..base
            }
        ),
        IdleStopDecision::RecentInputOrOutput
    );

    assert_eq!(
        evaluate_idle_stop(
            threshold,
            IdleStopProbe {
                is_bot_session: false,
                ..base
            }
        ),
        IdleStopDecision::NotBotSession,
        "ordinary terminal-pane agent sessions must never be auto-stopped"
    );
}

#[test]
fn settings_toml_controls_idle_stop_minutes_and_defaults_to_never() {
    let dir = std::env::temp_dir().join(format!("krill-idle-stop-cfg-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();

    let reg = Registry::new(None, Some(&dir));
    // Opt-in: no setting means Never, so Krill never ends sessions by default.
    assert_eq!(reg.native_chat_idle_stop_minutes(), 0);

    fs::write(
        dir.join("settings.toml"),
        "native_chat_idle_stop_minutes = 0\n",
    )
    .unwrap();
    assert_eq!(reg.native_chat_idle_stop_minutes(), 0);

    fs::write(
        dir.join("settings.toml"),
        "native_chat_idle_stop_minutes = 120\n",
    )
    .unwrap();
    assert_eq!(reg.native_chat_idle_stop_minutes(), 120);

    fs::write(
        dir.join("settings.toml"),
        "native_chat_idle_stop_minutes = -10\n",
    )
    .unwrap();
    assert_eq!(reg.native_chat_idle_stop_minutes(), 0);

    reg.set_native_chat_idle_stop_minutes_for_test(Some(15));
    assert_eq!(reg.native_chat_idle_stop_minutes(), 15);

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn idle_sweep_hibernates_only_idle_bot_chats_and_never_ordinary_agent_terminals() {
    use crate::bots::runtime::{BotChatLabelSource, BotSessionBinding};
    use crate::holder::link::Link;
    use crate::session::Session;
    use krill_proto::bots::{BotId, BotSessionKind, MemorySnapshot};
    use krill_proto::holder::WinSize;
    use krill_proto::orchestration::OrchestrationStore;
    use std::sync::Arc;

    let dir = std::env::temp_dir().join(format!("krill-idle-sweep-live-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();

    let (daemon_end, holder_end) = UnixStream::pair().unwrap();
    let mut holder_link = Link::new(OwnedFd::from(holder_end));
    for m in [
        FromHolder::Hello {
            version: VERSION,
            holder_pid: std::process::id(),
            inbox: false,
        },
        FromHolder::Ready,
    ] {
        holder_link.send(&m.encode().unwrap(), &[]).unwrap();
    }
    let (holder, _link, _, _) = Holder::connect(OwnedFd::from(daemon_end)).unwrap();
    let reg = Registry::new(Some((holder, Vec::new())), Some(&dir));
    let bots = reg.bots().expect("init bots manager");
    let bot_id = BotId::new("idle-stop-bot").unwrap();

    let register_session = |id: SessionId, conv_id: &str, state: AgentState| -> UnixStream {
        reg.agents
            .remember_session(
                id,
                &AgentLaunch {
                    profile: "claude".into(),
                    permission: Permission::Manual,
                },
                Some(conv_id.into()),
                dir.as_os_str().as_encoded_bytes().to_vec(),
                None,
            )
            .unwrap();
        let (master, peer_end) = UnixStream::pair().unwrap();
        let session = Session::start(
            id,
            OwnedFd::from(master),
            WinSize { cols: 80, rows: 24 },
            Arc::clone(&reg.look),
            None,
        )
        .unwrap();
        lock(&reg.state).sessions.insert(
            id,
            super::super::Entry {
                session,
                pid: std::process::id(),
                cwd: dir.clone(),
                wrapped: false,
            },
        );
        reg.status.set_state_for_test(id, state);
        if state == AgentState::Done {
            let status = reg.status.get(id);
            if let Some(tap) = reg.session_tap(id) {
                tap.agent_done(status.since_unix_ns);
            }
        }
        peer_end
    };
    let bind_bot = |id: SessionId, owner_turn_pending: bool| {
        lock(bots.runtime_for_test().sessions_for_test()).insert(
            id,
            BotSessionBinding {
                bot_id: bot_id.clone(),
                link_id: None,
                kind: BotSessionKind::Home,
                memory_snapshot: MemorySnapshot::capture(""),
                chat_offset: 0,
                explicit_reply_posted: false,
                launch_token: None,
                pid: std::process::id(),
                label: format!("bot-{}", id.0),
                label_source: BotChatLabelSource::Default,
                first_prompt: None,
                created_at_ms: 1_000,
                owner_turn_pending,
                last_prompt: None,
                status_message_id: None,
                rate_limit_pause: None,
            },
        );
    };

    let _p11 = register_session(
        SessionId(11),
        "11111111-2222-4333-8444-555555555511",
        AgentState::Done,
    );
    let _p12 = register_session(
        SessionId(12),
        "11111111-2222-4333-8444-555555555512",
        AgentState::Working,
    );
    let _p13 = register_session(
        SessionId(13),
        "11111111-2222-4333-8444-555555555513",
        AgentState::Done,
    );
    let _p14 = register_session(
        SessionId(14),
        "11111111-2222-4333-8444-555555555514",
        AgentState::Done,
    );
    // Ordinary terminal-pane agent (resumable claude conversation, idle, detached) that is NOT a bot.
    let _p15 = register_session(
        SessionId(15),
        "11111111-2222-4333-8444-555555555515",
        AgentState::Done,
    );
    let _p16 = register_session(
        SessionId(16),
        "11111111-2222-4333-8444-555555555516",
        AgentState::Done,
    );
    for id in [11, 12, 13, 14] {
        bind_bot(SessionId(id), false);
    }
    // Session 16 is a bot whose owner turn is in flight -> MUST NEVER be stopped.
    bind_bot(SessionId(16), true);

    // Session 13 is actively viewed in foreground -> MUST NEVER be stopped.
    let viewer = reg.session_tap(SessionId(13)).unwrap().watch();

    // Session 14 coordinates an active child orchestration worker -> MUST NEVER be stopped.
    OrchestrationStore::mutate(&dir, |store| {
        let run = store.create_run("idle-stop-guard", Some(14))?;
        let task = store.create_task(&run.id, "child work", "", Vec::new())?;
        store.start_worker(
            &run.id,
            Some(&task.id),
            "worker-1",
            "codex",
            Some(99),
            &dir.display().to_string(),
            "work",
        )?;
        Ok(())
    })
    .unwrap();

    // Wait briefly so quiet_ms >= 5ms threshold.
    std::thread::sleep(Duration::from_millis(15));

    // Default settings (no `native_chat_idle_stop_minutes`) mean Never: nothing is stopped.
    assert!(reg.sweep_idle_chats().is_empty());
    assert!(!reg.sleeping(SessionId(11)));

    let threshold = Some(Duration::from_millis(5));
    let t0 = Instant::now();

    // First sweep observes idle epoch without immediately terminating before threshold.
    assert!(reg.sweep_idle_chats_for_test(t0, threshold).is_empty());

    // After threshold elapses, ONLY bot Session 11 is hibernated; 12 (Working), 13 (Attached),
    // 14 (Active child worker), 15 (ordinary agent terminal) and 16 (bot turn pending) remain.
    let hibernated = reg.sweep_idle_chats_for_test(t0 + Duration::from_secs(1), threshold);
    assert_eq!(hibernated, vec![SessionId(11)]);
    assert!(
        reg.sleeping(SessionId(11)),
        "hibernated marker must be written for seamless resume"
    );
    for id in [12, 13, 14, 15, 16] {
        assert!(
            !reg.sleeping(SessionId(id)),
            "session {id} must not be stopped"
        );
    }
    assert!(
        reg.agents.stored(SessionId(11)).unwrap().is_some(),
        "resumable launch metadata must be preserved after hibernation"
    );
    // The hibernated session refuses new attaches while the holder terminates it.
    assert!(lock(reg.session_tap(SessionId(11)).unwrap().clients()).sleeping);

    // Verify holder received Terminate for Session 11 only.
    let pkt = holder_link.recv().unwrap().unwrap();
    let msg = ToHolder::decode(pkt.frame()).unwrap();
    assert!(matches!(
        msg,
        ToHolder::Terminate {
            id: SessionId(11),
            ..
        }
    ));

    // An idle non-bot agent terminal stays untouched on later sweeps too.
    let later = reg.sweep_idle_chats_for_test(t0 + Duration::from_secs(5), threshold);
    assert!(!later.contains(&SessionId(15)));
    assert!(!reg.sleeping(SessionId(15)));

    drop(viewer);
    drop(reg);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn post_guard_recheck_vetoes_unbound_session_and_vetoed_marker_is_removed() {
    let dir = std::env::temp_dir().join(format!("krill-idle-veto-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    let reg = Registry::new(None, Some(&dir));
    // No bots manager bound: the post-guard re-check must treat the session as not quiescent.
    assert!(!reg.bot_session_quiescent(SessionId(21)));
    // The marker written before the guard is removed again when vetoed.
    reg.write_sleep_marker(SessionId(21)).unwrap();
    assert!(reg.sleeping(SessionId(21)));
    reg.clear_sleeping(SessionId(21));
    assert!(!reg.sleeping(SessionId(21)));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn wake_hibernated_does_not_block_unrelated_sessions_while_resuming() {
    use krill_proto::control::{Create, Program, Reply};
    use std::sync::{Arc, Condvar, Mutex};

    let dir = std::env::temp_dir().join(format!(
        "krill-wake-nonblocking-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    let reg = Arc::new(Registry::new(None, Some(&dir)));
    let peer = crate::scope::Peer {
        pid: None,
        scope: crate::scope::Scope::Full,
    };
    let create = Create {
        account: None,
        program: Program::Login,
        cwd: Vec::new(),
        cols: 80,
        rows: 24,
    };

    // Simulate Session 100 mid-wake via its per-session slot.
    let slot: WakeSlot = Arc::new((Mutex::new(None), Condvar::new()));
    lock(&reg.hibernation)
        .waking
        .insert(SessionId(100), Arc::clone(&slot));

    // Unrelated Session 200 must return immediately without blocking on Session 100's wake.
    let started = Instant::now();
    let reply = reg
        .wake_hibernated(&peer, SessionId(200), create.clone())
        .unwrap();
    assert_eq!(reply, Reply::Hibernation { session: None });
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "unrelated session wake must not block on another session's resume"
    );

    // Concurrent caller for the SAME Session 100 waits on the slot and receives its outcome.
    let reg_waiter = Arc::clone(&reg);
    let create_waiter = create;
    let waiter = std::thread::spawn(move || {
        let waiter_peer = crate::scope::Peer {
            pid: None,
            scope: crate::scope::Scope::Full,
        };
        reg_waiter.wake_hibernated(&waiter_peer, SessionId(100), create_waiter)
    });
    std::thread::sleep(Duration::from_millis(40));
    {
        let (mu, cvar) = &*slot;
        *lock(mu) = Some(Ok(Some(SessionId(101))));
        cvar.notify_all();
    }
    assert_eq!(
        waiter.join().unwrap().unwrap(),
        Reply::Hibernation {
            session: Some(SessionId(101))
        }
    );
    lock(&reg.hibernation).waking.remove(&SessionId(100));
    fs::remove_dir_all(&dir).ok();
}
