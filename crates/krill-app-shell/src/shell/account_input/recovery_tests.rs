use super::*;
use crate::shell::tests::{open, state_path};
use gpui::TestAppContext;
use krill_proto::input::Input;
use krill_proto::ipc::{ClientHello, ServerHello};
use krill_proto::os::net::UnixListener;
use krill_proto::screen::Msg as _;
use krill_proto::usage::UsageReply;
use std::io::{Read as _, Write as _};

#[gpui::test]
fn changed_forwarding_socket_rechecks_same_session_and_releases_held_enter(
    cx: &mut TestAppContext,
) {
    let (view, cx) = open(cx, state_path("silent-renew-target"));
    let (ours, mut peer) = UnixStream::pair().unwrap();
    view.update(cx, |s, cx| {
        let pane = s.layout.focused().unwrap();
        let host = HostId::Remote("same-registration".into());
        let registration = Arc::new(());
        let target = |name: &str, key| {
            HostTarget::remote_with_connector(
                "same-registration",
                state_path(name),
                krill_app_core::hosts::RemoteConnector::new(
                    || Err(std::io::ErrorKind::ConnectionRefused.into()),
                    |_, _| {},
                )
                .with_lifetime(key, || true),
            )
        };
        let old = target("old-forwarding", registration.clone());
        let new = target("new-forwarding", registration);
        let different = target("other-registration", Arc::new(()));
        assert!(old.same_session_authority(&new));
        assert!(!old.same_session_authority(&different));
        s.layout.set_host(pane, host.clone());
        s.layout.set_session(pane, SessionId(220));
        s.host_targets.insert(host.clone(), old.clone());
        s.attach_test(pane, SessionId(220), ours, cx);
        s.live.get_mut(&pane).unwrap().target = Some(old.clone());
        let mut failed = AccountsSnapshot::default();
        failed.details.supported = true;
        failed.details.handoffs.push(SessionHandoff {
            from: SessionId(220),
            to: None,
            account_id: "selected".into(),
            error: Some("fixture".into()),
        });
        s.apply_accounts_snapshot_for_host(host.clone(), failed, cx);
        s.live
            .get_mut(&pane)
            .unwrap()
            .pane
            .input(b"abc\r", Now::get());
        let before = s.account_holds[&(host.clone(), SessionId(220))].clone();
        let stale = Cancel {
            hold: before.clone(),
            target: old,
            epoch: s.account_epochs.get(&host).copied().unwrap_or_default(),
        };
        s.host_targets.insert(host.clone(), different.clone());
        s.live.get_mut(&pane).unwrap().target = Some(different);
        s.rebind_account_input_target(pane, cx);
        assert_eq!(
            s.account_holds[&(host.clone(), SessionId(220))].serial,
            before.serial,
            "a different registration must never inherit held commands"
        );
        s.host_targets.insert(host.clone(), new.clone());
        s.live.get_mut(&pane).unwrap().target = Some(new.clone());
        s.rebind_account_input_target(pane, cx);
        let renewed = s.account_holds[&(host.clone(), SessionId(220))].clone();
        assert_ne!(renewed.serial, before.serial);
        let mut receipt = AccountsSnapshot::default();
        receipt.details.supported = true;
        s.finish_account_cancel(&stale, receipt.clone(), cx);
        assert!(s.live[&pane].pane.account_switching());
        let cancel = Cancel {
            hold: renewed,
            target: new,
            epoch: s.account_epochs[&host],
        };
        s.finish_account_cancel(&cancel, receipt, cx);
        assert!(!s.live[&pane].pane.account_switching());
        assert!(!s.account_holds.contains_key(&(host, SessionId(220))));
    });
    peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let (kind, body) = ipc::read_frame(&mut peer).unwrap().unwrap();
    assert_eq!(Input::decode(kind, &body).unwrap().bytes, b"abc\r");
    peer.set_nonblocking(true).unwrap();
    assert_eq!(
        peer.read(&mut [0]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[gpui::test]
fn pending_switch_stays_silent_and_recovers_only_after_its_grace_period(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("silent-pending-grace"));
    view.update(cx, |s, cx| {
        s.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_session_account_features(HostId::Local, ipc::FEATURES, cx);
        });
        let key = (HostId::Local, SessionId(220));
        s.observe_account_hold(
            &key.0,
            &SessionHandoff {
                from: key.1,
                to: None,
                account_id: "selected".into(),
                error: None,
            },
            cx,
        );
        assert!(s.account_input_recovers_silently(&s.account_holds[&key], cx));
        assert!(!s.can_recover_account_input(&s.account_holds[&key], cx));
        s.account_holds.get_mut(&key).unwrap().observed_at -= Duration::from_secs(6);
        assert!(s.can_recover_account_input(&s.account_holds[&key], cx));
        s.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_session_account_features(
                HostId::Local,
                ipc::FEATURES & !krill_proto::usage::FEAT_ACCOUNT_INPUT_RECOVERY,
                cx,
            );
        });
        assert!(
            !s.can_recover_account_input(&s.account_holds[&key], cx),
            "older daemons must not receive automatic rollback requests"
        );
    });
}

#[gpui::test]
fn late_automatic_receipt_cannot_release_input_after_a_new_account_mutation(
    cx: &mut TestAppContext,
) {
    let (view, cx) = open(cx, state_path("silent-late-receipt"));
    let (ours, mut peer) = UnixStream::pair().unwrap();
    view.update(cx, |s, cx| {
        let pane = s.layout.focused().unwrap();
        let paths = Paths {
            socket: state_path("silent-late-socket"),
            holder: state_path("silent-late-holder"),
            krilld: state_path("silent-late-daemon"),
        };
        let target = HostTarget::local(paths.clone());
        s.paths = Some(paths);
        s.link = Link::Up;
        s.attach_test(pane, SessionId(220), ours, cx);
        s.layout.set_session(pane, SessionId(220));
        s.live.get_mut(&pane).unwrap().target = Some(target.clone());
        let mut failed = AccountsSnapshot::default();
        failed.details.supported = true;
        failed.details.handoffs.push(SessionHandoff {
            from: SessionId(220),
            to: None,
            account_id: "selected".into(),
            error: Some("fixture".into()),
        });
        s.apply_accounts_snapshot(failed, cx);
        let cancel = Cancel {
            hold: s.account_holds[&(HostId::Local, SessionId(220))].clone(),
            target,
            epoch: s
                .account_epochs
                .get(&HostId::Local)
                .copied()
                .unwrap_or_default(),
        };
        s.account_cancel = Some(cancel.clone());
        s.account_recovery.automatic = true;
        s.send_inner(
            &Output {
                pty: b"abc\r".to_vec(),
                ..Output::default()
            },
            false,
            None,
            cx,
        );
        s.begin_account_mutation(&HostId::Local);
        let mut receipt = AccountsSnapshot::default();
        receipt.details.supported = true;
        s.settle_account_recovery(&cancel, Ok(Some(receipt)), cx);
        assert!(s.live[&pane].pane.account_switching());
        assert!(
            s.account_holds
                .contains_key(&(HostId::Local, SessionId(220)))
        );
    });
    peer.set_nonblocking(true).unwrap();
    assert_eq!(
        peer.read(&mut [0]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[gpui::test]
fn automatic_recovery_keeps_typing_and_enter_then_delivers_once_without_a_toast(
    cx: &mut TestAppContext,
) {
    let (view, cx) = open(cx, state_path("silent-account-input"));
    let root = state_path("silent-account-daemon")
        .parent()
        .unwrap()
        .to_path_buf();
    std::fs::create_dir_all(&root).unwrap();
    let paths = Paths {
        socket: root.join("daemon.sock"),
        holder: root.join("unused-holder"),
        krilld: root.join("unused-daemon"),
    };
    let listener = UnixListener::bind(&paths.socket).unwrap();
    let (release, blocked) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let hello = ServerHello {
            proto_min: ipc::PROTO_MIN,
            proto_max: ipc::PROTO_MAX,
            features: ipc::FEATURES & !krill_proto::daemon::FEAT_HOLDER_WATCH,
            build: "recovery fixture".into(),
            instance_id: 1,
        };
        let (mut watch, _) = listener.accept().unwrap();
        watch.write_all(&hello.encode().unwrap()).unwrap();
        ipc::read_frame(&mut watch).unwrap().unwrap();
        drop(watch);
        // Other app clients (the right panel's git sync probe, capability checks) may connect
        // and close first; only the connection that carries the account request matters.
        let (mut connection, client, kind, body) = loop {
            let (mut connection, _) = listener.accept().unwrap();
            connection
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            connection.write_all(&hello.encode().unwrap()).unwrap();
            let (kind, body) = ipc::read_frame(&mut connection).unwrap().unwrap();
            let client = ClientHello::decode(kind, &body).unwrap();
            if let Some((kind, body)) = ipc::read_frame(&mut connection).unwrap() {
                break (connection, client, kind, body);
            }
        };
        assert_eq!(
            UsageRequest::decode(kind, &body).unwrap(),
            UsageRequest::RecoverAccountInput {
                session: SessionId(220),
                account_id: "selected".into(),
            }
        );
        blocked.recv_timeout(Duration::from_secs(3)).unwrap();
        let mut recovered = AccountsSnapshot::default();
        recovered.details.supported = true;
        connection
            .write_all(
                &UsageReply::Accounts(recovered)
                    .for_features(client.features)
                    .encode()
                    .unwrap(),
            )
            .unwrap();
    });
    let (ours, mut peer) = UnixStream::pair().unwrap();
    let pane = view.read_with(cx, |s, _| s.layout.focused().unwrap());
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, SessionId(220), ours, cx);
            s.paths = Some(paths.clone());
            s.link = Link::Up;
            s.layout.set_session(pane, SessionId(220));
            s.live.get_mut(&pane).unwrap().target = Some(HostTarget::local(paths));
            s.sidebar.update(cx, |sidebar, cx| {
                sidebar.set_session_account_features(HostId::Local, ipc::FEATURES, cx);
            });
            let mut failed = AccountsSnapshot::default();
            failed.details.supported = true;
            failed.details.handoffs.push(SessionHandoff {
                from: SessionId(220),
                to: None,
                account_id: "selected".into(),
                error: Some("fixture failure".into()),
            });
            s.apply_accounts_snapshot(failed, cx);
            assert!(s.account_cancel.is_some());
            assert!(s.account_recovery.automatic);
            // Deliver both handlers before the asynchronous recovery receipt can apply.
            s.replace_text_in_range(None, "abc", window, cx);
            s.on_key_down(
                &gpui::KeyDownEvent {
                    keystroke: gpui::Keystroke::parse("enter").unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                },
                window,
                cx,
            );
            assert!(s.live[&pane].pane.account_switching());
            assert!(s.notice.is_none());
        });
    });
    peer.set_nonblocking(true).unwrap();
    assert_eq!(
        peer.read(&mut [0]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    release.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        cx.run_until_parked();
        if view.read_with(cx, |s, _| !s.live[&pane].pane.account_switching()) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "automatic rollback did not complete"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    worker.join().unwrap();
    assert!(cx.debug_bounds("account-input-recovery").is_none());
    assert!(cx.debug_bounds("notice").is_none());
    peer.set_nonblocking(false).unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut bytes = Vec::new();
    while bytes.len() < 4 {
        let (kind, body) = ipc::read_frame(&mut peer).unwrap().unwrap();
        bytes.extend(Input::decode(kind, &body).unwrap().bytes);
    }
    assert_eq!(bytes, b"abc\r");
    peer.set_nonblocking(true).unwrap();
    assert_eq!(
        peer.read(&mut [0]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    cx.update(|window, cx| {
        let s = view.read(cx);
        assert!(s.focus.is_focused(window));
        assert!(s.notice.is_none());
        assert!(s.account_holds.is_empty());
        assert!(s.closed_sessions.is_empty());
    });
}

#[gpui::test]
fn queued_switch_leaves_input_open_until_the_agent_goes_idle(cx: &mut TestAppContext) {
    use krill_proto::control::{AgentState, AgentStatus};
    let (view, cx) = open(cx, state_path("queued-switch-busy-agent"));
    let (ours, mut peer) = UnixStream::pair().unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let session = SessionId(220);
    let host = HostId::Remote("studio".into());
    let pane = view.update(cx, |s, cx| {
        let pane = s.layout.focused().unwrap();
        s.layout.set_host(pane, host.clone());
        s.layout.set_session(pane, session);
        s.attach_test(pane, session, ours, cx);
        pane
    });
    let set_state = |view: &gpui::Entity<Shell>, cx: &mut gpui::VisualTestContext, state| {
        view.update(cx, |s, cx| {
            s.sidebar.update(cx, |sidebar, cx| {
                sidebar.set_remote_snapshot_for_test(
                    "studio",
                    krill_app_core::hosts::HostStatus::Connected,
                    sidebar::Snapshot {
                        sessions: vec![sidebar::Session {
                            id: session,
                            status: AgentStatus {
                                state,
                                ..AgentStatus::UNKNOWN
                            },
                            worktree: None,
                            cwd: None,
                            account: None,
                        }],
                        trees: std::collections::BTreeMap::new(),
                    },
                    cx,
                );
            });
            let mut queued = AccountsSnapshot::default();
            queued.details.supported = true;
            queued.details.handoffs.push(SessionHandoff {
                from: session,
                to: None,
                account_id: "selected".into(),
                error: None,
            });
            s.apply_accounts_snapshot_for_host(host.clone(), queued, cx);
        });
    };
    let type_bytes =
        |view: &gpui::Entity<Shell>, cx: &mut gpui::VisualTestContext, bytes: &[u8]| {
            view.update(cx, |s, _| {
                s.live.get_mut(&pane).unwrap().pane.input(bytes, Now::get());
            });
        };
    let mut read_input = |len: usize| {
        let mut bytes = Vec::new();
        while bytes.len() < len {
            let (kind, body) = ipc::read_frame(&mut peer).unwrap().unwrap();
            bytes.extend(Input::decode(kind, &body).unwrap().bytes);
        }
        bytes
    };

    for state in [
        AgentState::Waiting,
        AgentState::Blocked,
        AgentState::Working,
    ] {
        set_state(&view, cx, state);
        assert!(
            view.read_with(cx, |s, _| !s.live[&pane].pane.account_switching()),
            "{state:?} agent cannot reach the idle state a queued switch waits for"
        );
        type_bytes(&view, cx, b"1");
        assert_eq!(read_input(1), b"1", "{state:?} agent must receive input");
    }

    set_state(&view, cx, AgentState::Done);
    assert!(
        view.read_with(cx, |s, _| s.live[&pane].pane.account_switching()),
        "an idle agent is about to be replaced, so new prompts wait for the replacement"
    );
    type_bytes(&view, cx, b"x\r");

    set_state(&view, cx, AgentState::Waiting);
    assert_eq!(
        read_input(2),
        b"x\r",
        "input held for a switch that can no longer start reaches the agent"
    );
}

/// ACCT-3: consecutive recovery failures (EBUSY/timeout) or elapsed silent hold >= 10s
/// must stop suppressing the manual recovery toast so the user can always unstick input.
#[gpui::test]
fn repeated_recovery_failures_and_hold_timeout_unblock_manual_recovery_toast(
    cx: &mut TestAppContext,
) {
    let (view, cx) = open(cx, state_path("acct3-recovery-unblock"));
    let (ours, _peer) = UnixStream::pair().unwrap();
    let sid = SessionId(225);
    let pane = view.update(cx, |s, cx| {
        let pane = s.layout.focused().unwrap();
        let paths = Paths {
            socket: state_path("acct3-recovery-sock"),
            holder: state_path("acct3-recovery-holder"),
            krilld: state_path("acct3-recovery-daemon"),
        };
        let target = HostTarget::local(paths.clone());
        s.paths = Some(paths);
        s.link = Link::Up;
        s.attach_test(pane, sid, ours, cx);
        s.layout.set_session(pane, sid);
        s.live.get_mut(&pane).unwrap().target = Some(target.clone());
        s.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_session_account_features(HostId::Local, ipc::FEATURES, cx);
        });
        let mut failed = AccountsSnapshot::default();
        failed.details.supported = true;
        failed.details.handoffs.push(SessionHandoff {
            from: sid,
            to: None,
            account_id: "selected".into(),
            error: Some("fixture".into()),
        });
        s.apply_accounts_snapshot(failed, cx);
        s.live.get_mut(&pane).unwrap().pane.input(b"hi", Now::get());

        // 1. Three consecutive Err responses (e.g. EBUSY / RPC timeout) block silent recovery.
        let key = (HostId::Local, sid);
        let hold = s.account_holds[&key].clone();
        assert!(s.account_input_recovers_silently(&hold, cx));
        for attempt in 1..=AUTO_RECOVERY_MAX_FAILURES {
            let cancel = Cancel {
                hold: hold.clone(),
                target: target.clone(),
                epoch: s
                    .account_epochs
                    .get(&HostId::Local)
                    .copied()
                    .unwrap_or_default(),
            };
            s.account_cancel = Some(cancel.clone());
            s.account_recovery.automatic = true;
            s.settle_account_recovery(&cancel, Err("EBUSY".into()), cx);
            if attempt < AUTO_RECOVERY_MAX_FAILURES {
                assert!(
                    s.account_input_recovers_silently(&hold, cx),
                    "silent recovery stays active before {AUTO_RECOVERY_MAX_FAILURES} failures"
                );
            }
        }
        assert!(
            !s.account_input_recovers_silently(&hold, cx),
            "consecutive failures must mark hold blocked so manual recovery toast appears"
        );
        pane
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("account-input-recovery").is_some(),
        "manual recovery toast must render once silent recovery is blocked"
    );
    assert!(cx.debug_bounds("account-continue-original").is_some());

    // 2. Independently, a hold older than SILENT_HOLD_MAX_DURATION stops silent suppression.
    view.update(cx, |s, cx| {
        let key = (HostId::Local, sid);
        s.account_recovery.blocked.clear();
        s.account_recovery.failures.clear();
        let hold = s.account_holds.get_mut(&key).unwrap();
        hold.observed_at -= SILENT_HOLD_MAX_DURATION + Duration::from_secs(1);
        let snapshot_hold = hold.clone();
        assert!(
            !s.account_input_recovers_silently(&snapshot_hold, cx),
            "holds exceeding silent timeout must expose manual recovery controls"
        );
        assert!(s.live[&pane].pane.account_switching());
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("account-input-recovery").is_some());
}

/// ACCT-6: when a handoff disappears from `AccountsSnapshot` (`None` branch) and no input
/// bytes are held, even a still-linked pane must resume input and prune its stale hold.
#[gpui::test]
fn disappeared_handoff_releases_linked_paused_pane_without_held_bytes(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("acct6-disappeared-linked"));
    let (ours, _peer) = UnixStream::pair().unwrap();
    let sid = SessionId(226);
    let host = HostId::Remote("studio".into());
    view.update(cx, |s, cx| {
        let pane = s.layout.focused().unwrap();
        s.layout.set_host(pane, host.clone());
        s.layout.set_session(pane, sid);
        s.attach_test(pane, sid, ours, cx);
        assert!(s.live[&pane].pane.is_linked());

        let mut pending = AccountsSnapshot::default();
        pending.details.supported = true;
        pending.details.handoffs.push(SessionHandoff {
            from: sid,
            to: None,
            account_id: "new".into(),
            error: None,
        });
        s.apply_accounts_snapshot_for_host(host.clone(), pending, cx);
        assert!(s.live[&pane].pane.account_switching());
        assert!(!s.live[&pane].pane.holds_account_input());
        assert!(s.account_holds.contains_key(&(host.clone(), sid)));

        // Handoff vanishes from daemon snapshot while pane is still linked with 0 held bytes.
        let mut gone = AccountsSnapshot::default();
        gone.details.supported = true;
        s.apply_accounts_snapshot_for_host(host.clone(), gone, cx);
        assert!(
            !s.live[&pane].pane.account_switching(),
            "linked paused pane with no held bytes must unlock when handoff disappears"
        );
        assert!(
            !s.account_holds.contains_key(&(host.clone(), sid)),
            "stale account_holds entry must be pruned"
        );
        assert!(
            !s.sidebar.read(cx).session_account_pending(&host, sid),
            "sidebar pending badge must clear when handoff disappears"
        );
    });
}

/// ACCT-7: discarding deferred `SwitchSelectedSessions` or `SwitchAccount` mutations on a
/// stale/disconnected host must clear optimistic sidebar pending badges.
#[gpui::test]
fn discarded_deferred_account_mutations_clear_pending_badges(cx: &mut TestAppContext) {
    use krill_proto::usage::ProviderKind;

    let (view, cx) = open(cx, state_path("acct7-deferred-drop"));
    let host = HostId::Remote("studio".into());
    let sid1 = SessionId(227);
    let sid2 = SessionId(228);
    let stale_target = HostTarget::remote("studio", state_path("acct7-stale.sock"));
    let fresh_target = HostTarget::remote("studio", state_path("acct7-fresh.sock"));

    view.update(cx, |s, cx| {
        s.host_targets.insert(host.clone(), fresh_target);
        s.sidebar.update(cx, |sidebar, cx| {
            sidebar.mark_session_account_pending(host.clone(), sid1, "target-a".into(), cx);
            sidebar.mark_session_account_pending(host.clone(), sid2, "target-b".into(), cx);
        });
        assert!(s.sidebar.read(cx).session_account_pending(&host, sid1));
        assert!(s.sidebar.read(cx).session_account_pending(&host, sid2));

        s.account_deferred.push((
            Some(stale_target.clone()),
            DeferredMutation::Refresh(
                host.clone(),
                UsageRequest::SwitchSelectedSessions {
                    provider: ProviderKind::Claude,
                    account_id: "target-a".into(),
                    sessions: vec![sid1],
                    interrupt_busy: false,
                },
            ),
        ));
        s.account_deferred.push((
            Some(stale_target),
            DeferredMutation::Refresh(
                host.clone(),
                UsageRequest::SwitchAccount {
                    provider: ProviderKind::Claude,
                    account_id: "target-b".into(),
                },
            ),
        ));
        s.drain_deferred_account_mutations(cx);

        assert!(
            !s.sidebar.read(cx).session_account_pending(&host, sid1),
            "discarded SwitchSelectedSessions must clear pending session badge"
        );
        assert!(
            !s.sidebar.read(cx).session_account_pending(&host, sid2),
            "discarded SwitchAccount must clear pending target badges"
        );
    });
}

/// ACCT-8b/c/d: remote disconnect clears transient state & unheld holds; SSH reconnect with
/// matching `MachineIdentity` adopts refreshed `HostTarget` while different identity is rejected;
/// and stale account poll stamps are rejected after a newer mutation.
#[gpui::test]
fn remote_disconnect_reconnect_identity_adoption_and_poll_stamp(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("acct8-remote-reconcile"));
    let (ours_a, mut peer_a) = UnixStream::pair().unwrap();
    let (ours_b, _peer_b) = UnixStream::pair().unwrap();
    let host = HostId::Remote("studio".into());
    let sid_held = SessionId(230);
    let sid_unheld = SessionId(231);
    let id_a = krill_proto::ipc::MachineIdentity([1u8; 16]);
    let id_b = krill_proto::ipc::MachineIdentity([2u8; 16]);

    let make_target = |name: &str| {
        HostTarget::remote_with_connector(
            "studio",
            state_path(name),
            krill_app_core::hosts::RemoteConnector::new(
                || Err(std::io::ErrorKind::ConnectionRefused.into()),
                |_, _| {},
            )
            .with_lifetime(Arc::new(()), || true),
        )
    };

    view.update(cx, |s, cx| {
        let pane_a = s.layout.focused().unwrap();
        s.layout.split(Axis::Horizontal);
        let pane_b = s.layout.focused().unwrap();
        let old_target = make_target("acct8-old");
        let new_target = make_target("acct8-new");
        let other_target = make_target("acct8-other");

        s.host_targets.insert(host.clone(), old_target.clone());
        s.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_machine_identity_for_test(host.clone(), Some(id_a), cx);
        });
        s.layout.set_host(pane_a, host.clone());
        s.layout.set_session(pane_a, sid_held);
        s.attach_test(pane_a, sid_held, ours_a, cx);
        s.live.get_mut(&pane_a).unwrap().target = Some(old_target.clone());

        s.layout.set_host(pane_b, host.clone());
        s.layout.set_session(pane_b, sid_unheld);
        s.attach_test(pane_b, sid_unheld, ours_b, cx);
        s.live.get_mut(&pane_b).unwrap().target = Some(old_target.clone());

        // Start failed handoff on sid_held (with held bytes) and pending handoff on sid_unheld (no held bytes).
        let mut snap = AccountsSnapshot::default();
        snap.details.supported = true;
        snap.details.handoffs.push(SessionHandoff {
            from: sid_held,
            to: None,
            account_id: "next".into(),
            error: Some("err".into()),
        });
        snap.details.handoffs.push(SessionHandoff {
            from: sid_unheld,
            to: None,
            account_id: "next".into(),
            error: None,
        });
        s.apply_accounts_snapshot_for_host(host.clone(), snap, cx);
        s.live
            .get_mut(&pane_a)
            .unwrap()
            .pane
            .input(b"cmd\r", Now::get());

        // ACCT-8b: disconnect clears transient sidebar pending & unheld paused pane, preserving held bytes.
        s.clear_disconnected_host_account_holds(&host, cx);
        assert!(
            !s.live[&pane_b].pane.account_switching(),
            "unheld paused remote pane must unlock on disconnect"
        );
        assert!(!s.account_holds.contains_key(&(host.clone(), sid_unheld)));
        assert!(
            s.live[&pane_a].pane.account_switching() && s.live[&pane_a].pane.holds_account_input(),
            "held bytes must stay protected across disconnect"
        );

        // ACCT-8c (negative): different MachineIdentity must NOT adopt the hold.
        let before_serial = s.account_holds[&(host.clone(), sid_held)].serial;
        s.host_targets.insert(host.clone(), other_target);
        s.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_machine_identity_for_test(host.clone(), Some(id_b), cx);
        });
        s.reconcile_account_hold_targets_for_host(&host, cx);
        assert_eq!(
            s.account_holds[&(host.clone(), sid_held)].serial,
            before_serial,
            "different remote machine identity must never adopt an account hold"
        );

        // ACCT-8c (positive): SSH reconnect with matching MachineIdentity adopts new HostTarget.
        s.host_targets.insert(host.clone(), new_target.clone());
        s.live.get_mut(&pane_a).unwrap().target = Some(new_target.clone());
        s.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_machine_identity_for_test(host.clone(), Some(id_a), cx);
        });
        s.reconcile_account_hold_targets_for_host(&host, cx);
        let adopted = s.account_holds[&(host.clone(), sid_held)].clone();
        assert_ne!(
            adopted.serial, before_serial,
            "matching remote MachineIdentity must adopt refreshed HostTarget"
        );
        assert_eq!(adopted.target.as_ref(), Some(&new_target));

        // ACCT-8d: poll stamp taken before a mutation is rejected after begin_account_mutation.
        let stamp = s.account_read_stamp_for(&host, &new_target).unwrap();
        assert!(s.account_read_is_current(&stamp));
        s.begin_account_mutation(&host);
        assert!(
            !s.account_read_is_current(&stamp),
            "in-flight account poll stamp must be dropped once a newer mutation begins"
        );
        s.finish_account_mutation(&host, cx);
        assert!(
            !s.account_read_is_current(&stamp),
            "stamp with old account epoch must remain stale after mutation completes"
        );

        // Verify cancel on adopted target flushes held bytes cleanly.
        let cancel = Cancel {
            hold: adopted,
            target: new_target,
            epoch: s.account_epochs[&host],
        };
        let mut clean = AccountsSnapshot::default();
        clean.details.supported = true;
        s.finish_account_cancel(&cancel, clean, cx);
        assert!(!s.live[&pane_a].pane.account_switching());
    });

    peer_a
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let (kind, body) = ipc::read_frame(&mut peer_a).unwrap().unwrap();
    assert_eq!(Input::decode(kind, &body).unwrap().bytes, b"cmd\r");
}

/// ACCT-3 + ACCT-8c: hidden paused pane kept alive across SSH drop + late `MachineIdentity`
/// arrival after reconnect reconciles both `account_holds` and `live.target`, rebinds a
/// cached completed handoff, and cancels cleanly without stranding held bytes or leaving
/// `suspended == true`.
#[gpui::test]
fn hidden_paused_pane_and_late_machine_identity_reconcile_after_reconnect(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("acct8c-hidden-late-identity"));
    let (ours_a, _peer_a) = UnixStream::pair().unwrap();
    let (ours_b, _peer_b) = UnixStream::pair().unwrap();
    let host = HostId::Remote("studio".into());
    let sid_rebind = SessionId(240);
    let sid_cancel = SessionId(241);
    let replacement = SessionId(242);
    let id_a = krill_proto::ipc::MachineIdentity([7u8; 16]);

    let make_target = |name: &str| {
        HostTarget::remote_with_connector(
            "studio",
            state_path(name),
            krill_app_core::hosts::RemoteConnector::new(
                || Err(std::io::ErrorKind::ConnectionRefused.into()),
                |_, _| {},
            )
            .with_lifetime(Arc::new(()), || true),
        )
    };

    let (hidden_rebind_pane, hidden_cancel_pane, new_target) = view.update(cx, |s, cx| {
        let pane_rebind = s.layout.focused().unwrap();
        s.layout.split(Axis::Horizontal);
        let pane_cancel = s.layout.focused().unwrap();

        let old_target = make_target("acct8c-old");
        let new_target = make_target("acct8c-new");

        s.host_targets.insert(host.clone(), old_target.clone());
        s.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_machine_identity_for_test(host.clone(), Some(id_a), cx);
        });
        for (pane, sid, sock) in [
            (pane_rebind, sid_rebind, ours_a),
            (pane_cancel, sid_cancel, ours_b),
        ] {
            s.layout.set_host(pane, host.clone());
            s.layout.set_session(pane, sid);
            s.attach_test(pane, sid, sock, cx);
            s.live.get_mut(&pane).unwrap().target = Some(old_target.clone());
        }

        // Start failed handoffs with held bytes on both panes, then switch to Tab 1 so Tab 0 is hidden.
        let mut failed = AccountsSnapshot::default();
        failed.details.supported = true;
        failed.details.handoffs.push(SessionHandoff {
            from: sid_rebind,
            to: None,
            account_id: "next".into(),
            error: Some("err".into()),
        });
        failed.details.handoffs.push(SessionHandoff {
            from: sid_cancel,
            to: None,
            account_id: "next".into(),
            error: Some("err".into()),
        });
        s.apply_accounts_snapshot_for_host(host.clone(), failed, cx);
        s.live
            .get_mut(&pane_rebind)
            .unwrap()
            .pane
            .input(b"rebind\r", Now::get());
        s.live
            .get_mut(&pane_cancel)
            .unwrap()
            .pane
            .input(b"cancel\r", Now::get());

        // Hide Tab 0 behind Tab 1, then simulate SSH disconnect: `sync()` sets live.target = None, suspended = true.
        s.layout.new_tab();
        s.host_targets.remove(&host);
        s.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_machine_identity_for_test(host.clone(), None, cx);
        });
        s.sync(cx);
        assert!(s.live[&pane_rebind].target.is_none());
        assert!(s.live[&pane_rebind].suspended);
        assert!(s.live[&pane_cancel].target.is_none());
        assert!(s.live[&pane_cancel].suspended);

        // SSH reconnects with new_target; ListAccounts arrives BEFORE sidebar polls MachineIdentity!
        s.host_targets.insert(host.clone(), new_target.clone());
        let mut completed = AccountsSnapshot::default();
        completed.details.supported = true;
        completed.details.handoffs.push(SessionHandoff {
            from: sid_rebind,
            to: Some(replacement),
            account_id: "next".into(),
            error: None,
        });
        completed.details.handoffs.push(SessionHandoff {
            from: sid_cancel,
            to: None,
            account_id: "next".into(),
            error: Some("err".into()),
        });
        s.apply_accounts_snapshot_for_host(host.clone(), completed, cx);
        assert_eq!(
            s.layout.session(pane_rebind),
            Some(sid_rebind),
            "rebind waits while machine_identity is still unknown"
        );
        (pane_rebind, pane_cancel, new_target)
    });

    // Sidebar later delivers MachineIdentity -> cx.observe(&sidebar) reconciles holds + live.target
    // and re-applies cached remote_accounts[&host], completing the deferred rebind automatically!
    view.update(cx, |s, cx| {
        s.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_machine_identity_for_test(host.clone(), Some(id_a), cx);
        });
    });
    cx.run_until_parked();

    view.update(cx, |s, cx| {
        assert_eq!(
            s.layout.session(hidden_rebind_pane),
            Some(replacement),
            "late MachineIdentity arrival must reconcile hold and complete cached handoff rebind"
        );
        assert_eq!(
            s.live[&hidden_cancel_pane].target.as_ref(),
            Some(&new_target),
            "hidden paused pane must adopt refreshed live.target once MachineIdentity matches"
        );

        // Cancelling the hidden detached paused pane must resume it, clear account_holds,
        // and respawn with live.target = Some(new_target) and live.suspended = false.
        let cancel = Cancel {
            hold: s.account_holds[&(host.clone(), sid_cancel)].clone(),
            target: new_target.clone(),
            epoch: s.account_epochs[&host],
        };
        let mut clean = AccountsSnapshot::default();
        clean.details.supported = true;
        s.finish_account_cancel(&cancel, clean, cx);
        assert!(!s.live[&hidden_cancel_pane].pane.account_switching());
        assert!(!s.account_holds.contains_key(&(host, sid_cancel)));
        assert_eq!(
            s.live[&hidden_cancel_pane].target.as_ref(),
            Some(&new_target)
        );
        assert!(
            !s.live[&hidden_cancel_pane].suspended,
            "detached respawn after cancel must clear suspended so sync() does not immediately cut it"
        );
    });
}
