use super::*;
use crate::shell::tests::{open, state_path};
use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
use krill_app_core::hosts::{HostStatus, HostTarget};
use krill_proto::SessionId;
use krill_proto::control::{AgentState, AgentStatus, SessionAccount};
use krill_proto::ipc::{self, ClientHello, ServerHello};
use krill_proto::screen::Msg as _;
use krill_proto::usage::{
    AccountInfo, AccountStatus, AccountStatusInfo, AccountsSnapshot, FEAT_PROVIDER_DETAILS,
    FEAT_SESSION_ACCOUNT_SWITCH, FEAT_USAGE, ProviderKind, SessionHandoff, UsageReply,
    UsageRequest,
};
use std::io::Write as _;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};

const SESSION: SessionId = SessionId(410);
const FEATURES: u64 = FEAT_USAGE | FEAT_SESSION_ACCOUNT_SWITCH | FEAT_PROVIDER_DETAILS;

fn studio() -> HostId {
    HostId::Remote("studio".into())
}

fn accounts(active: &str) -> AccountsSnapshot {
    AccountsSnapshot {
        accounts: ["old", "new", "third"]
            .into_iter()
            .map(|id| AccountInfo {
                id: id.into(),
                provider: ProviderKind::Claude,
                label: id.into(),
                email: Some(format!("{id}@example.test")),
                profile_dir: format!("/synthetic/{id}"),
                active: id == active,
                host_default: false,
                stale: false,
                usage: krill_proto::usage::Snapshot::default(),
            })
            .collect(),
        ..AccountsSnapshot::default()
    }
}

/// A live remote pane whose session runs on `old`; the caller keeps the peer open.
fn setup<'a>(
    cx: &'a mut TestAppContext,
    name: &str,
) -> (Entity<Shell>, &'a mut VisualTestContext, PaneId, UnixStream) {
    let (view, cx) = open(cx, state_path(name));
    let (ours, peer) = UnixStream::pair().unwrap();
    let pane = view.update(cx, |s, cx| {
        let pane = s.layout.focused().unwrap();
        s.layout.set_host(pane, studio());
        s.layout.set_session(pane, SESSION);
        s.attach_test(pane, SESSION, ours, cx);
        s.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_remote_snapshot_for_test(
                "studio",
                HostStatus::Connected,
                sidebar::Snapshot {
                    sessions: vec![sidebar::Session {
                        id: SESSION,
                        status: AgentStatus {
                            state: AgentState::Working,
                            agent: "claude".into(),
                            ..AgentStatus::UNKNOWN
                        },
                        worktree: None,
                        cwd: None,
                        account: Some(SessionAccount {
                            session: SESSION,
                            account_id: "old".into(),
                            label: "Old".into(),
                        }),
                    }],
                    trees: std::collections::BTreeMap::new(),
                },
                cx,
            );
            sidebar.set_session_account_features(studio(), FEATURES, cx);
        });
        pane
    });
    cx.run_until_parked();
    (view, cx, pane, peer)
}

fn apply(view: &Entity<Shell>, cx: &mut VisualTestContext, host: HostId, snap: AccountsSnapshot) {
    view.update(cx, |s, cx| {
        s.apply_accounts_snapshot_for_host(host, snap, cx);
    });
    cx.run_until_parked();
}

fn shown(cx: &mut VisualTestContext, pane: PaneId) -> bool {
    let switch = cx
        .debug_bounds(Box::leak(
            format!("stale-account-switch-{}", pane.get()).into_boxed_str(),
        ))
        .is_some();
    let dismiss = cx
        .debug_bounds(Box::leak(
            format!("stale-account-dismiss-{}", pane.get()).into_boxed_str(),
        ))
        .is_some();
    assert_eq!(switch, dismiss, "both banner actions appear together");
    switch
}

fn click(cx: &mut VisualTestContext, selector: String) {
    let at = cx
        .debug_bounds(Box::leak(selector.into_boxed_str()))
        .unwrap()
        .center();
    cx.simulate_click(at, Modifiers::default());
    cx.run_until_parked();
}

#[gpui::test]
fn stale_account_banner_follows_the_hosts_active_account(cx: &mut TestAppContext) {
    let (view, cx, pane, _peer) = setup(cx, "stale-account-shown");
    apply(&view, cx, studio(), accounts("old"));
    assert!(!shown(cx, pane), "matching accounts need no banner");

    apply(&view, cx, studio(), accounts("new"));
    assert!(shown(cx, pane));

    let mut handoff = accounts("new");
    handoff.details.supported = true;
    handoff.details.handoffs.push(SessionHandoff {
        from: SESSION,
        to: None,
        account_id: "new".into(),
        error: None,
    });
    apply(&view, cx, studio(), handoff);
    assert!(
        !shown(cx, pane),
        "a running handoff already moves the session"
    );

    for status in [AccountStatus::RateLimited, AccountStatus::NeedsLogin] {
        let mut blocked = accounts("new");
        blocked.statuses.push(AccountStatusInfo {
            account_id: "new".into(),
            status,
            updated_at: None,
            detail: None,
        });
        apply(&view, cx, studio(), blocked);
        assert!(
            !shown(cx, pane),
            "{status:?} target cannot take the session"
        );
    }

    apply(&view, cx, studio(), accounts("new"));
    assert!(shown(cx, pane));
    view.update(cx, |s, cx| {
        s.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_session_account_features(studio(), FEAT_USAGE, cx);
        });
    });
    cx.run_until_parked();
    assert!(!shown(cx, pane), "hosts without session switching hide it");
}

#[gpui::test]
fn stale_account_banner_reads_only_its_own_hosts_snapshot(cx: &mut TestAppContext) {
    let (view, cx, pane, _peer) = setup(cx, "stale-account-remote");
    view.update(cx, |s, cx| {
        s.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_session_account_features(HostId::Local, FEATURES, cx);
        });
    });
    apply(&view, cx, HostId::Local, accounts("new"));
    assert!(
        !shown(cx, pane),
        "the local snapshot says nothing about studio"
    );
    apply(&view, cx, studio(), accounts("new"));
    assert!(shown(cx, pane));
}

#[gpui::test]
fn keeping_the_account_hides_until_a_newer_target_appears(cx: &mut TestAppContext) {
    let (view, cx, pane, _peer) = setup(cx, "stale-account-dismiss");
    apply(&view, cx, studio(), accounts("new"));
    click(cx, format!("stale-account-dismiss-{}", pane.get()));
    assert!(!shown(cx, pane));
    apply(&view, cx, studio(), accounts("new"));
    assert!(!shown(cx, pane), "the same target stays dismissed");
    apply(&view, cx, studio(), accounts("third"));
    assert!(shown(cx, pane), "a different active account asks again");
}

#[gpui::test]
fn switch_sends_the_session_to_the_active_account(cx: &mut TestAppContext) {
    let root = std::env::temp_dir().join(format!("stale-account-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let socket = root.join("daemon.sock");
    let listener = krill_proto::os::net::UnixListener::bind(&socket).unwrap();
    let captured = Arc::new(Mutex::new(None));
    let capture = captured.clone();
    // Other account reads may reach the daemon first; answer each until the switch arrives.
    let server = std::thread::spawn(move || {
        for _ in 0..32 {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let hello = ServerHello {
                proto_min: ipc::PROTO_MIN,
                proto_max: ipc::PROTO_MAX,
                features: FEATURES,
                build: "synthetic".into(),
                instance_id: 9996,
            };
            stream.write_all(&hello.encode().unwrap()).unwrap();
            let (kind, body) = ipc::read_frame(&mut stream).unwrap().unwrap();
            let client = ClientHello::decode(kind, &body).unwrap();
            let negotiated = ipc::negotiate(&hello, &client).unwrap();
            let Ok(Some((kind, body))) = ipc::read_frame(&mut stream) else {
                continue;
            };
            let request = UsageRequest::decode(kind, &body);
            let reply = UsageReply::Accounts(accounts("new")).for_features(negotiated.features);
            stream.write_all(&reply.encode().unwrap()).ok();
            if let Ok(request @ UsageRequest::SwitchSessionAccount { .. }) = request {
                *capture.lock().unwrap() = Some(request);
                return;
            }
        }
    });
    let (view, cx, pane, _peer) = setup(cx, "stale-account-switch");
    view.update(cx, |s, _| {
        s.host_targets
            .insert(studio(), HostTarget::remote("studio", socket));
    });
    apply(&view, cx, studio(), accounts("new"));
    click(cx, format!("stale-account-switch-{}", pane.get()));
    server.join().unwrap();
    cx.run_until_parked();
    assert_eq!(
        *captured.lock().unwrap(),
        Some(UsageRequest::SwitchSessionAccount {
            session: SESSION,
            provider: ProviderKind::Claude,
            account_id: "new".into(),
        })
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn switching_banner_shows_in_place_progress_while_pending_and_clears_after_rebind(
    cx: &mut TestAppContext,
) {
    let (view, cx, pane, _peer) = setup(cx, "stale-account-switching-banner");
    view.update(cx, |s, _| {
        s.host_targets.insert(
            studio(),
            HostTarget::remote(
                "studio",
                state_path("stale-account-switching-banner").join("daemon.sock"),
            ),
        );
    });
    apply(&view, cx, studio(), accounts("new"));
    assert!(shown(cx, pane));
    let switching_sel: &'static str =
        Box::leak(format!("account-switching-banner-{}", pane.get()).into_boxed_str());
    assert!(cx.debug_bounds(switching_sel).is_none());

    // Pending handoff replaces action buttons with an in-place switching notice in the same pane.
    let mut handoff = accounts("new");
    handoff.details.supported = true;
    handoff.details.handoffs.push(SessionHandoff {
        from: SESSION,
        to: None,
        account_id: "new".into(),
        error: None,
    });
    apply(&view, cx, studio(), handoff);
    assert!(!shown(cx, pane));
    assert!(
        cx.debug_bounds(switching_sel).is_some(),
        "in-place switching status banner must appear while handoff is active"
    );

    // Once rebound to the replacement running on "new", both banners clear in the same pane.
    let replacement = SessionId(411);
    view.update(cx, |s, cx| {
        s.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_remote_snapshot_for_test(
                "studio",
                HostStatus::Connected,
                sidebar::Snapshot {
                    sessions: vec![sidebar::Session {
                        id: replacement,
                        status: AgentStatus {
                            state: AgentState::Done,
                            agent: "claude".into(),
                            ..AgentStatus::UNKNOWN
                        },
                        worktree: None,
                        cwd: None,
                        account: Some(SessionAccount {
                            session: replacement,
                            account_id: "new".into(),
                            label: "New".into(),
                        }),
                    }],
                    trees: std::collections::BTreeMap::new(),
                },
                cx,
            );
        });
    });
    let mut done = accounts("new");
    done.details.supported = true;
    done.details.handoffs.push(SessionHandoff {
        from: SESSION,
        to: Some(replacement),
        account_id: "new".into(),
        error: None,
    });
    apply(&view, cx, studio(), done);
    assert!(!shown(cx, pane));
    assert!(
        cx.debug_bounds(switching_sel).is_none(),
        "switching status banner must disappear once rebound onto target account"
    );
    view.read_with(cx, |s, _| {
        assert_eq!(s.layout.session(pane), Some(replacement));
    });
}

/// ACCT-3: switching and failed banners expose an explicit Cancel button that sends
/// `UsageRequest::CancelAccountSwitch` and restores input; even if the daemon returns an
/// error for a Failed handoff with zero held bytes, Cancel unlocks the pane.
#[gpui::test]
fn switching_and_failed_banners_cancel_switch_and_unblock_input(cx: &mut TestAppContext) {
    let root = std::env::temp_dir().join(format!("acct-cancel-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    std::fs::create_dir_all(&root).unwrap();
    let socket = root.join("daemon.sock");
    let listener = krill_proto::os::net::UnixListener::bind(&socket).unwrap();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let capture = captured.clone();
    let server = std::thread::spawn(move || {
        for _ in 0..32 {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let hello = ServerHello {
                proto_min: ipc::PROTO_MIN,
                proto_max: ipc::PROTO_MAX,
                features: FEATURES | krill_proto::usage::FEAT_ACCOUNT_CANCEL,
                build: "synthetic".into(),
                instance_id: 9997,
            };
            stream.write_all(&hello.encode().unwrap()).unwrap();
            let (kind, body) = ipc::read_frame(&mut stream).unwrap().unwrap();
            let client = ClientHello::decode(kind, &body).unwrap();
            let negotiated = ipc::negotiate(&hello, &client).unwrap();
            let Ok(Some((kind, body))) = ipc::read_frame(&mut stream) else {
                continue;
            };
            let request = UsageRequest::decode(kind, &body);
            let reply = if matches!(request, Ok(UsageRequest::CancelAccountSwitch { .. })) {
                capture.lock().unwrap().push(request.unwrap());
                // First Cancel succeeds; second Cancel returns an error (older daemon) to test local fallback.
                if capture.lock().unwrap().len() == 1 {
                    let mut clean = accounts("old");
                    clean.details.supported = true;
                    UsageReply::Accounts(clean).for_features(negotiated.features)
                } else {
                    UsageReply::Failed(krill_proto::control::Failure::BadRequest)
                        .for_features(negotiated.features)
                }
            } else {
                UsageReply::Accounts(accounts("old")).for_features(negotiated.features)
            };
            stream.write_all(&reply.encode().unwrap()).ok();
            if capture.lock().unwrap().len() >= 2 {
                return;
            }
        }
    });

    let (view, cx, pane, _peer) = setup(cx, "acct-cancel-banners");
    cx.update(|_, cx| cx.set_reduce_motion(true));
    view.update(cx, |s, _| {
        s.host_targets
            .insert(studio(), HostTarget::remote("studio", socket));
    });

    // 1. Pending switching banner -> Cancel button sends CancelAccountSwitch & unblocks.
    let mut pending = accounts("new");
    pending.details.supported = true;
    pending.details.handoffs.push(SessionHandoff {
        from: SESSION,
        to: None,
        account_id: "new".into(),
        error: None,
    });
    apply(&view, cx, studio(), pending);
    let cancel_sel: &'static str =
        Box::leak(format!("account-switch-cancel-{}", pane.get()).into_boxed_str());
    assert!(cx.debug_bounds(cancel_sel).is_some());
    click(cx, cancel_sel.to_owned());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while view.read_with(cx, |s, cx| {
        s.sidebar
            .read(cx)
            .session_account_pending(&studio(), SESSION)
            || s.live[&pane].pane.account_switching()
    }) {
        cx.run_until_parked();
        assert!(
            std::time::Instant::now() < deadline,
            "pending switch cancel did not settle"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    // 2. Failed handoff banner with zero held bytes -> Cancel unblocks even if daemon errors.
    let mut failed = accounts("new");
    failed.details.supported = true;
    failed.details.handoffs.push(SessionHandoff {
        from: SESSION,
        to: None,
        account_id: "new".into(),
        error: Some("handoff failed".into()),
    });
    apply(&view, cx, studio(), failed);
    let failed_sel: &'static str =
        Box::leak(format!("account-switch-failed-banner-{}", pane.get()).into_boxed_str());
    assert!(
        cx.debug_bounds(failed_sel).is_some(),
        "failed handoff banner must render with Cancel action"
    );
    assert!(cx.debug_bounds(cancel_sel).is_some());
    assert!(view.read_with(cx, |s, _| s.live[&pane].pane.account_switch_failed()));
    click(cx, cancel_sel.to_owned());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while view.read_with(cx, |s, _| s.live[&pane].pane.account_switching()) {
        cx.run_until_parked();
        assert!(
            std::time::Instant::now() < deadline,
            "failed switch with no held bytes must unblock on Cancel even if daemon errors"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    cx.run_until_parked();
    assert!(
        cx.debug_bounds(failed_sel).is_none(),
        "local Cancel fallback must dismiss account-switch-failed-banner immediately"
    );
    view.read_with(cx, |s, cx| {
        assert!(
            s.sidebar
                .read(cx)
                .session_account_error(&studio(), SESSION)
                .is_none(),
            "sidebar failed error state must clear on local Cancel dismissal"
        );
    });
    // Re-applying the exact same failed snapshot from a background poll must NOT re-lock input or re-show banner.
    let mut same_failed = accounts("new");
    same_failed.details.supported = true;
    same_failed.details.handoffs.push(SessionHandoff {
        from: SESSION,
        to: None,
        account_id: "new".into(),
        error: Some("handoff failed".into()),
    });
    apply(&view, cx, studio(), same_failed);
    view.read_with(cx, |s, _| {
        assert!(
            !s.live[&pane].pane.account_switching(),
            "re-polling the same locally dismissed failed handoff must not re-lock input"
        );
    });
    assert!(
        cx.debug_bounds(failed_sel).is_none(),
        "re-polling the same locally dismissed failed handoff must not re-show banner"
    );

    // A genuinely new/different failed handoff error must surface again.
    let mut newer_failed = accounts("new");
    newer_failed.details.supported = true;
    newer_failed.details.handoffs.push(SessionHandoff {
        from: SESSION,
        to: None,
        account_id: "new".into(),
        error: Some("new failure reason".into()),
    });
    apply(&view, cx, studio(), newer_failed);
    assert!(
        cx.debug_bounds(failed_sel).is_some(),
        "a distinct failure must supersede the previous local dismissal"
    );

    server.join().unwrap();
    assert_eq!(
        *captured.lock().unwrap(),
        vec![
            UsageRequest::CancelAccountSwitch { session: SESSION },
            UsageRequest::CancelAccountSwitch { session: SESSION },
        ]
    );
    std::fs::remove_dir_all(root).ok();
}

/// ACCT-3: Chat composer explicitly blocks submit with a status strip + Cancel button during
/// active or failed account switch instead of silently dropping/failing prompts.
#[gpui::test]
fn chat_composer_blocks_submit_with_cancel_action_during_account_switch(cx: &mut TestAppContext) {
    let (view, cx, pane, _peer) = setup(cx, "acct-chat-composer-block");
    let key = (studio(), SESSION);
    // Put pane into Chat View with an idle agent so pause_account_input engages.
    view.update(cx, |s, cx| {
        s.sidebar_collapsed = true;
        s.panel_collapsed = true;
        s.layout.set_chat_view(pane, true);
        s.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_remote_snapshot_for_test(
                "studio",
                HostStatus::Connected,
                sidebar::Snapshot {
                    sessions: vec![sidebar::Session {
                        id: SESSION,
                        status: AgentStatus {
                            state: AgentState::Done,
                            agent: "claude".into(),
                            ..AgentStatus::UNKNOWN
                        },
                        worktree: None,
                        cwd: None,
                        account: Some(SessionAccount {
                            session: SESSION,
                            account_id: "old".into(),
                            label: "Old".into(),
                        }),
                    }],
                    trees: std::collections::BTreeMap::new(),
                },
                cx,
            );
        });
        cx.notify();
    });
    cx.run_until_parked();

    // Pending switch blocks chat submit with AccountSwitching and renders inline strip + Cancel.
    let mut pending = accounts("new");
    pending.details.supported = true;
    pending.details.handoffs.push(SessionHandoff {
        from: SESSION,
        to: None,
        account_id: "new".into(),
        error: None,
    });
    apply(&view, cx, studio(), pending);
    view.read_with(cx, |s, cx| {
        assert_eq!(
            s.chat_submit_blocked_reason(&key, cx),
            Some(crate::shell::chat::ChatSubmitBlock::AccountSwitching)
        );
    });
    assert!(cx.debug_bounds("chat-account-switch-block").is_some());
    assert!(cx.debug_bounds("chat-account-switch-cancel").is_some());

    // Failed handoff reports AccountSwitchFailed and clicking Cancel unblocks chat submit.
    let mut failed = accounts("new");
    failed.details.supported = true;
    failed.details.handoffs.push(SessionHandoff {
        from: SESSION,
        to: None,
        account_id: "new".into(),
        error: Some("auth failed".into()),
    });
    apply(&view, cx, studio(), failed);
    view.read_with(cx, |s, cx| {
        assert_eq!(
            s.chat_submit_blocked_reason(&key, cx),
            Some(crate::shell::chat::ChatSubmitBlock::AccountSwitchFailed)
        );
    });
    click(cx, "chat-account-switch-cancel".to_owned());
    view.read_with(cx, |s, cx| {
        assert_eq!(
            s.chat_submit_blocked_reason(&key, cx),
            None,
            "cancelling failed switch from chat composer must restore chat submission"
        );
    });
    assert!(cx.debug_bounds("chat-account-switch-block").is_none());
}
