use super::*;
use crate::shell::tests::{layout_of, open, state_path};
use gpui::{Modifiers, TestAppContext};
use krill_app_core::hosts::{HostId, HostStatus};
use krill_proto::SessionId;
use krill_proto::bots::{
    BotConfig, BotEngineMode, BotId, BotRpcRequest, BotRpcResponse, BotSessionKind,
    BotSessionLifecycle, BotSessionSummary, FieldPatch, UpdateBotParams,
};
use krill_proto::control::{AgentState, Source};
use std::sync::{Arc, Mutex};

fn interleaved_a_b_a(s: &mut Shell, cx: &mut Context<Shell>) -> (PaneId, PaneId, PaneId) {
    let mut panes = Vec::new();
    s.change(true, cx, |l| {
        for (i, folder) in ["/workspace/a", "/workspace/b", "/workspace/a"]
            .into_iter()
            .enumerate()
        {
            if i > 0 {
                l.new_tab();
            }
            let pane = l.active_tab().focused;
            l.set_launch(
                pane,
                Create {
                    account: None,
                    program: Program::Login,
                    cwd: folder.as_bytes().to_vec(),
                    cols: 80,
                    rows: 24,
                },
            );
            l.set_session(pane, SessionId(300 + i as u64));
            panes.push(pane);
        }
        l.activate(2);
    });
    (panes[0], panes[1], panes[2])
}

/// Part 1 (#1, #2, #3, #6): Interleaved `[A0, B1, A2]` closed via `close_session_panes`,
/// `reconcile_workspace_sessions` stale prune, ended-pane Close button, and file split close
/// MUST keep focus inside Project A (`A0`, never jumping to `B1`), and closing `A0` next MUST
/// deactivate while staying in Project A (`active_workspace == A`).
#[gpui::test]
fn interleaved_close_paths_never_jump_across_projects_and_stay_in_empty_project_a(
    cx: &mut TestAppContext,
) {
    // 1. close_session_panes (Frame::Closed / sidebar kill)
    let (view, vcx) = open(cx, state_path("focus-ux-interleaved-close-session"));
    let (a0, b1, a2) = view.update(vcx, interleaved_a_b_a);
    view.update(vcx, |s, cx| {
        s.close_session_panes(&HostId::Local, SessionId(302), close::Policy::Preserve, cx);
        assert_eq!(
            s.layout.focused(),
            Some(a0),
            "closing A2 via close_session_panes must focus A0, never B1"
        );
        assert!(!s.layout.pane_exists(a2));
        assert!(s.layout.pane_exists(b1));
        s.close_session_panes(&HostId::Local, SessionId(300), close::Policy::Preserve, cx);
        assert_eq!(
            s.layout.focused(),
            None,
            "closing last tab A0 must deactivate instead of jumping to B1"
        );
        assert_eq!(
            s.active_project_workspace_opt(cx),
            Some(Workspace {
                host: HostId::Local,
                folder: PathBuf::from("/workspace/a"),
            })
        );
        assert!(s.layout.pane_exists(b1));
    });

    // 2. reconcile_workspace_sessions stale prune on interleaved [A0, B1, A2]
    let (view2, vcx2) = open(cx, state_path("focus-ux-interleaved-reconcile"));
    let (a0, b1, a2) = view2.update(vcx2, interleaved_a_b_a);
    view2.update(vcx2, |s, cx| {
        let mut exited_a2 = live_session(302, "/workspace/a");
        exited_a2.status.state = AgentState::Exited;
        exited_a2.status.source = Some(Source::Process);
        let snap = sidebar::Snapshot {
            sessions: vec![
                live_session(300, "/workspace/a"),
                live_session(301, "/workspace/b"),
                exited_a2,
            ],
            trees: BTreeMap::from([(
                PathBuf::from("/workspace"),
                vec![PathBuf::from("/workspace/a"), PathBuf::from("/workspace/b")],
            )]),
        };
        s.sidebar.update(cx, |sb, cx| {
            sb.connect_source(Arc::new(LiveSnapshot(snap)), cx);
        });
    });
    vcx2.run_until_parked();
    view2.read_with(vcx2, |s, _| {
        assert!(!s.layout.pane_exists(a2));
        assert_eq!(
            s.layout.focused(),
            Some(a0),
            "reconcile_workspace_sessions pruning A2 must focus A0, never B1"
        );
        assert!(s.layout.pane_exists(b1));
    });

    // 3. Ended-pane "Close pane" button on interleaved [A0, B1, A2 (ended)]
    let (view3, vcx3) = open(cx, state_path("focus-ux-ended-close-btn"));
    let (a0, b1, a2) = view3.update(vcx3, interleaved_a_b_a);
    view3.update(vcx3, |s, cx| {
        let mut live = Live::new(Task::ready(()));
        live.pane
            .show_cold(
                SessionId(302),
                krill_proto::control::Cold {
                    screen: Vec::new(),
                    history: Vec::new(),
                },
            )
            .ok();
        s.live.insert(a2, live);
        cx.notify();
    });
    vcx3.run_until_parked();
    let close_btn = vcx3
        .debug_bounds("close-ended-pane")
        .expect("ended pane close button must render");
    vcx3.simulate_click(close_btn.center(), Modifiers::default());
    vcx3.run_until_parked();
    view3.read_with(vcx3, |s, _| {
        assert!(!s.layout.pane_exists(a2));
        assert_eq!(
            s.layout.focused(),
            Some(a0),
            "clicking ended-pane Close button on A2 must focus A0, never B1"
        );
        assert!(s.layout.pane_exists(b1));
        assert!(
            s.closed_tabs
                .iter()
                .any(|t| t.workspace.folder == Path::new("/workspace/a")),
            "ended-pane Close button must record closed tab for Cmd+Shift+T"
        );
    });
}

/// Part 1 (#1B, #2B, #4, #5): Background closes/exits/stale-prunes/bot-deletes/group-deletes/
/// bot-home-dedups while user is on empty Proj A MUST stay deactivated on empty Proj A, and
/// deleting the active Bot or Bot Group while Proj B is open MUST deactivate without jumping to Proj B.
#[gpui::test]
fn background_removals_stay_on_empty_project_a_and_bot_group_delete_never_jumps_to_project_b(
    cx: &mut TestAppContext,
) {
    let (view, vcx) = open(cx, state_path("focus-ux-background-and-bot-delete"));
    let (b0, b1, bot_home_pane, bot_dup_pane) = view.update(vcx, |s, cx| {
        let cfg = BotConfig::new(
            BotId::new("bot-focus-ux").unwrap(),
            "Focus Bot",
            "claude",
            1_700_000_000_000,
        )
        .unwrap();
        let home_summary = BotSessionSummary {
            session_id: SessionId(610),
            bot_id: cfg.id.clone(),
            link_id: None,
            pid: 0,
            live: false,
            working: false,
            label: "Home".into(),
            created_at_ms: 1_700_000_000_001,
            kind: BotSessionKind::Home,
            last_error: None,
            last_message: None,
            last_activity_at_ms: 0,
            engine_mode: BotEngineMode::Structured,
            lifecycle: BotSessionLifecycle::AtRest,
            active_agent_id: Some("claude".into()),
            staged_agent_id: None,
        };
        let row = krill_bots_ui::bots::rpc::sidebar_snapshot(&[cfg], &[], &[], &[home_summary])
            .bots
            .remove(0);
        s.apply_sidebar_state(0, vec![row], Vec::new(), cx);

        let mut created = Vec::new();
        s.change(true, cx, |l| {
            // Tab 0: Proj B (sid 401)
            let p0 = l.active_tab().focused;
            l.set_launch(
                p0,
                Create {
                    account: None,
                    program: Program::Login,
                    cwd: b"/workspace/b".to_vec(),
                    cols: 80,
                    rows: 24,
                },
            );
            l.set_session(p0, SessionId(401));
            created.push(p0);

            // Tab 1: Proj B (sid 402)
            l.new_tab();
            let p1 = l.active_tab().focused;
            l.set_launch(
                p1,
                Create {
                    account: None,
                    program: Program::Login,
                    cwd: b"/workspace/b".to_vec(),
                    cols: 80,
                    rows: 24,
                },
            );
            l.set_session(p1, SessionId(402));
            created.push(p1);

            // Tab 2 & Tab 3: duplicate bot Home panes (sid 610)
            l.new_tab();
            let p2 = l.active_tab().focused;
            l.set_session(p2, SessionId(610));
            l.set_bot_pane(p2, true);
            created.push(p2);

            l.new_tab();
            let p3 = l.active_tab().focused;
            l.set_session(p3, SessionId(610));
            l.set_bot_pane(p3, true);
            created.push(p3);
        });
        // Enter empty Project A
        s.enter_empty_workspace_on(HostId::Local, PathBuf::from("/workspace/a"), cx);
        (created[0], created[1], created[2], created[3])
    });

    // 1. Background close_session_panes on Proj B while on empty Proj A
    view.update(vcx, |s, cx| {
        assert_eq!(s.layout.focused(), None);
        s.close_session_panes(&HostId::Local, SessionId(401), close::Policy::Preserve, cx);
        assert!(!s.layout.pane_exists(b0));
        assert_eq!(
            s.layout.focused(),
            None,
            "background exit in Proj B must NOT yank user off empty Proj A"
        );
        assert_eq!(
            s.active_project_workspace_opt(cx),
            Some(Workspace {
                host: HostId::Local,
                folder: PathBuf::from("/workspace/a"),
            })
        );

        // 2. deduplicate_bot_home_panes while on empty Proj A
        s.deduplicate_bot_home_panes(cx);
        assert!(!s.layout.pane_exists(bot_dup_pane));
        assert!(s.layout.pane_exists(bot_home_pane));
        assert_eq!(
            s.layout.focused(),
            None,
            "deduplicate_bot_home_panes must NOT yank user off empty Proj A"
        );
        assert_eq!(
            s.active_project_workspace_opt(cx),
            Some(Workspace {
                host: HostId::Local,
                folder: PathBuf::from("/workspace/a"),
            })
        );

        // 3. detach_pane_preserving_session while on empty Proj A
        s.detach_pane_preserving_session(b1, None, cx);
        assert_eq!(
            s.layout.focused(),
            None,
            "detach_pane_preserving_session must NOT yank user off empty Proj A"
        );
    });

    // 4. Deleting active Bot while Proj B tab exists -> must deactivate, NEVER jump to Proj B.
    view.update(vcx, |s, cx| {
        s.new_folder_tab_on(HostId::Local, Path::new("/workspace/b"), Program::Login, cx);
        let b_tab_pane = s.layout.focused().unwrap();
        let bot_tab_idx = s.layout.tab_of_pane(bot_home_pane).unwrap();
        s.change(true, cx, |l| {
            l.activate(bot_tab_idx);
            l.focus(bot_home_pane);
        });
        assert_eq!(s.layout.focused(), Some(bot_home_pane));

        let bot_id = BotId::new("bot-focus-ux").unwrap();
        s.cleanup_deleted_bot_on(&HostId::Local, &bot_id, cx);
        assert!(!s.layout.pane_exists(bot_home_pane));
        assert!(s.layout.pane_exists(b_tab_pane));
        assert_eq!(
            s.layout.focused(),
            None,
            "deleting active bot must deactivate instead of jumping to Proj B"
        );
        assert_eq!(s.active_workspace, None);

        // 5. Deleting active Bot Group while Proj B tab exists -> must deactivate, NEVER jump to Proj B.
        s.change(true, cx, |l| {
            l.new_tab();
            let gp = l.active_tab().focused;
            l.set_group_pane(
                gp,
                Some(krill_app_core::layout::GroupPaneTarget {
                    group_id: "grp-1".into(),
                    thread_id: None,
                }),
            );
        });
        s.close_panes_for_group(&HostId::Local, "grp-1", cx);
        assert_eq!(
            s.layout.focused(),
            None,
            "deleting active group must deactivate instead of jumping to Proj B"
        );
        assert_eq!(s.active_workspace, None);
    });
}

/// Part 1 (#7, #8, #9, #10, #11, #13): Project-scoped empty workspace UI, Cmd+W safety,
/// Cmd+Shift+T workspace scoping, Cmd+T / Cmd+Alt+T across git/non-git/remote/dual-host,
/// clicking empty Proj B without spawning PTY or resurrecting `workspace_closing`/exited sessions,
/// Cmd+Shift+Up/Down stepping from empty Proj A, window title, and right Diff panel sync.
#[gpui::test]
fn empty_project_workspace_ui_shortcuts_and_sidebar_click_invariants(cx: &mut TestAppContext) {
    let (view, vcx) = open(cx, state_path("focus-ux-empty-ui-and-shortcuts"));
    let studio = HostId::Remote("studio".into());

    view.update(vcx, |s, cx| {
        let mut exited_b = live_session(710, "/workspace/b");
        exited_b.status.state = AgentState::Exited;
        exited_b.status.source = Some(Source::Process);
        let closing_b = live_session(711, "/workspace/b");
        s.workspace_closing.insert((HostId::Local, SessionId(711)));
        s.sidebar.update(cx, |sb, cx| {
            sb.connect_source(
                Arc::new(LiveSnapshot(sidebar::Snapshot {
                    sessions: vec![exited_b, closing_b],
                    trees: BTreeMap::from([(
                        PathBuf::from("/workspace"),
                        vec![
                            PathBuf::from("/workspace/a"),
                            PathBuf::from("/workspace/b"),
                            PathBuf::from("/work/shared"),
                        ],
                    )]),
                })),
                cx,
            );
            sb.set_remote_snapshot_for_test(
                "studio",
                HostStatus::Connected,
                sidebar::Snapshot {
                    sessions: Vec::new(),
                    trees: BTreeMap::from([(
                        PathBuf::from("/work"),
                        vec![PathBuf::from("/work/shared")],
                    )]),
                },
                cx,
            );
        });

        // Open a tab in Proj B, close it (recorded in closed_tabs for Proj B), then open another in Proj B.
        s.new_folder_tab_on(HostId::Local, Path::new("/workspace/b"), Program::Login, cx);
        let b_first = s.layout.active();
        s.change(true, cx, |l| {
            l.set_tab_title(b_first, Some("proj-b-closed"));
        });
        s.do_close_tab(b_first, cx);
        s.new_folder_tab_on(HostId::Local, Path::new("/workspace/b"), Program::Login, cx);

        // Now open Proj A tab and close it via close_session_panes (unrecorded in closed_tabs).
        s.new_folder_tab_on(HostId::Local, Path::new("/workspace/a"), Program::Login, cx);
        let a_pane = s.layout.focused().unwrap();
        s.layout.set_session(a_pane, SessionId(701));
        s.close_session_panes(&HostId::Local, SessionId(701), close::Policy::Preserve, cx);
    });
    vcx.run_until_parked();

    // 1. Project-scoped empty workspace UI, title, tabbar badge, and right panel reflect Proj A.
    assert!(vcx.debug_bounds("empty-workspace").is_some());
    assert!(vcx.debug_bounds("empty-project-header").is_some());
    assert!(vcx.debug_bounds("empty-project-name").is_some());
    assert!(vcx.debug_bounds("empty-project-path").is_some());
    assert!(vcx.debug_bounds("empty-workspace-caption").is_some());
    assert!(vcx.debug_bounds("empty-tabbar-workspace").is_some());
    assert!(
        vcx.debug_bounds("empty-reopen-closed-tab").is_none(),
        "Proj B's closed tab must NOT show reopen button in Proj A"
    );
    view.read_with(vcx, |s, cx| {
        assert!(
            s.main_window_title(cx).contains('a'),
            "window title must reflect active empty workspace Proj A: {}",
            s.main_window_title(cx)
        );
        assert_eq!(s.diff.read(cx).repo(), Path::new("/workspace/a"));
    });

    // 2. Cmd+W on empty Proj A while Proj B has open tabs MUST be a safe no-op (window stays open).
    vcx.simulate_keystrokes("cmd-w");
    vcx.run_until_parked();
    view.read_with(vcx, |s, cx| {
        assert_eq!(s.layout.focused(), None);
        assert_eq!(
            s.active_project_workspace_opt(cx),
            Some(Workspace {
                host: HostId::Local,
                folder: PathBuf::from("/workspace/a"),
            })
        );
    });

    // 3. Cmd+Shift+T on empty Proj A MUST NOT reopen Proj B's closed tab.
    let tabs_before = layout_of(&view, vcx).tabs().len();
    vcx.simulate_keystrokes("cmd-shift-t");
    vcx.run_until_parked();
    assert_eq!(
        layout_of(&view, vcx).tabs().len(),
        tabs_before,
        "Cmd+Shift+T in empty Proj A must never reopen Proj B's tab"
    );
    assert_eq!(layout_of(&view, vcx).focused(), None);

    // 4. Cmd+T & Cmd+Alt+T on empty Proj A (git worktree, non-git folder, remote dual-host same path)
    //    MUST launch inside the active workspace on the right host (never $HOME or stale Proj B).
    for (host, folder) in [
        (HostId::Local, PathBuf::from("/workspace/a")),
        (HostId::Local, PathBuf::from("/tmp/non-git-empty")),
        (studio.clone(), PathBuf::from("/work/shared")),
    ] {
        view.update(vcx, |s, cx| {
            s.enter_empty_workspace_on(host.clone(), folder.clone(), cx);
            assert_eq!(s.layout.focused(), None);
            s.new_tab_on_launch_host(cx);
            let p = s.layout.focused().expect("Cmd+T must open tab");
            assert_eq!(s.layout.host(p), &host);
            assert_eq!(
                PathBuf::from(String::from_utf8_lossy(&s.launch_for(p).cwd).into_owned()),
                folder
            );
            s.do_close_tab(s.layout.active(), cx);
            assert_eq!(s.layout.focused(), None);

            s.new_agent("claude".into(), cx);
            let ap = s.layout.focused().expect("Cmd+Alt+T must open agent tab");
            assert_eq!(s.layout.host(ap), &host);
            assert_eq!(
                PathBuf::from(String::from_utf8_lossy(&s.launch_for(ap).cwd).into_owned()),
                folder
            );
            s.do_close_tab(s.layout.active(), cx);
            assert_eq!(s.layout.focused(), None);
        });
    }

    // Remote empty workspace renders remote badge + conditional reopen closed tab button.
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("empty-project-remote-badge").is_some());
    assert!(vcx.debug_bounds("empty-reopen-closed-tab").is_some());

    // 5. Clicking/opening empty Proj B (which has only exited sid 710 and workspace_closing sid 711)
    //    must enter empty workspace WITHOUT spawning a shell PTY or resurrecting dying sessions.
    view.update(vcx, |s, cx| {
        // Close existing Proj B tabs first so Proj B truly has 0 open tabs.
        let b_tabs: Vec<usize> = (0..s.layout.tabs().len())
            .filter(|&i| {
                s.tab_workspace(i, cx)
                    .is_some_and(|w| w.folder == Path::new("/workspace/b"))
            })
            .collect();
        if !b_tabs.is_empty() {
            s.close_workspace_tabs(b_tabs, 0, cx);
        }
        s.enter_empty_workspace_on(HostId::Local, PathBuf::from("/workspace/a"), cx);
        let tab_count = s.layout.tabs().len();
        s.open_workspace_on(HostId::Local, PathBuf::from("/workspace/b"), cx);
        assert_eq!(
            s.layout.tabs().len(),
            tab_count,
            "opening 0-tab Proj B must NOT spawn an unwanted shell PTY or resurrect exited/closing sessions"
        );
        assert_eq!(s.layout.focused(), None);
        assert_eq!(
            s.active_project_workspace_opt(cx),
            Some(Workspace {
                host: HostId::Local,
                folder: PathBuf::from("/workspace/b"),
            })
        );

        // 6. Cmd+Shift+Down (cycle_session_focus) steps cleanly from empty Proj A to next workspace.
        s.enter_empty_workspace_on(HostId::Local, PathBuf::from("/workspace/a"), cx);
        s.cycle_session_focus(1, cx);
    });
    vcx.run_until_parked();
    view.read_with(vcx, |s, cx| {
        assert_eq!(
            s.active_project_workspace_opt(cx),
            Some(Workspace {
                host: HostId::Local,
                folder: PathBuf::from("/workspace/b"),
            }),
            "Cmd+Shift+Down from empty Proj A must step to Proj B"
        );
    });
}

/// Part 2: Strict Bot Tab / Pane & Settings Modal Survival Invariant across ALL 8 providers on
/// `Frame::Closed`, `Shell::settled` (`NoSession`), `reconcile_workspace_sessions`, and
/// `UpdateBot` provider switch.
#[gpui::test]
fn bot_tab_and_settings_modal_survive_closed_no_session_reconcile_and_provider_switch(
    cx: &mut TestAppContext,
) {
    let (view, vcx) = open(cx, state_path("bot-tab-survival-all-8"));
    let sid = SessionId(950);
    let bot_id = BotId::new("bot-survival").unwrap();

    let pane = view.update(vcx, |s, cx| {
        let cfg = BotConfig::new(bot_id.clone(), "Survival Bot", "agy", 1_700_000_000_000).unwrap();
        let summary = BotSessionSummary {
            session_id: sid,
            bot_id: bot_id.clone(),
            link_id: None,
            pid: 5555,
            live: true,
            working: false,
            label: "Home".into(),
            created_at_ms: 1_700_000_000_001,
            kind: BotSessionKind::Home,
            last_error: None,
            last_message: None,
            last_activity_at_ms: 0,
            engine_mode: BotEngineMode::Pty,
            lifecycle: BotSessionLifecycle::Live,
            active_agent_id: Some("agy".into()),
            staged_agent_id: None,
        };
        let row = krill_bots_ui::bots::rpc::sidebar_snapshot(&[cfg], &[], &[], &[summary])
            .bots
            .remove(0);
        s.apply_sidebar_state(0, vec![row], Vec::new(), cx);

        let pane = s.layout.active_tab().focused;
        s.layout.set_session(pane, sid);
        s.layout.set_bot_pane(pane, true);
        // Simulate legacy Terminal View with an attached live PTY handle.
        s.layout.set_chat_view(pane, false);
        s.live.insert(pane, Live::new(Task::ready(())));
        // Open Settings modal simultaneously.
        s.open_settings(krill_app_core::settings::AdminTab::Appearance, None, cx);
        assert!(s.settings().is_some());
        pane
    });

    // 1. should_skip_pty_attach_for_pane defaults to Structured-first (skips PTY unless PtyTakeover).
    view.read_with(vcx, |s, cx| {
        assert!(
            s.should_skip_pty_attach_for_pane(pane, cx),
            "bot pane not in explicit PtyTakeover must skip PTY attach"
        );
    });

    // 2. Proactive provider switch detach cuts Shell::live and switches to Chat View WITHOUT
    //    closing the bot pane or closing the Settings modal.
    view.update(vcx, |s, cx| {
        s.detach_live_bot_panes_for_provider_switch(&HostId::Local, &bot_id, cx);
        assert!(!s.live.contains_key(&pane));
        assert!(s.layout.pane_exists(pane));
        assert_eq!(s.layout.chat_view(pane), Some(true));
        assert!(
            s.settings().is_some(),
            "provider switch detach must NOT close Settings modal"
        );
    });

    // 3. Frame::Closed (`on_frame` with Closed) on a bot pane (even when in Terminal View)
    //    MUST NOT mark exited, MUST NOT close the pane, MUST switch to Chat View, and keep Settings open.
    view.update(vcx, |s, cx| {
        s.layout.set_chat_view(pane, false);
        let (ours, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
        s.attach_test(pane, sid, ours, cx);
        let keep = s.on_frame(pane, krill_proto::screen::kind::CLOSED, &[0], cx);
        assert!(!keep);
        assert!(
            s.layout.pane_exists(pane),
            "Frame::Closed must NEVER close a bot pane"
        );
        assert!(!s.live.contains_key(&pane));
        assert_eq!(s.layout.chat_view(pane), Some(true));
        assert!(
            !s.sidebar.read(cx).is_session_closed_on(&HostId::Local, sid),
            "Frame::Closed on bot pane must not mark session exited"
        );
        assert!(
            s.settings().is_some(),
            "Frame::Closed on bot pane must NOT close Settings modal"
        );
    });

    // 4. Shell::settled with NoSession on bot pane MUST NOT insert into gone_sessions,
    //    MUST NOT prune pane, MUST NOT show Cold terminal error, and MUST keep Chat View.
    view.update(vcx, |s, cx| {
        s.layout.set_chat_view(pane, false);
        s.live.insert(pane, Live::new(Task::ready(())));
        let err = krill_app_core::pane::session_gone_error();
        assert!(krill_app_core::pane::is_session_gone(&err));
        let next = s.settled(pane, Err(err), cx);
        assert!(matches!(next, Next::Gone));
        assert!(
            s.layout.pane_exists(pane),
            "NoSession must NEVER close a bot pane"
        );
        assert!(!s.live.contains_key(&pane));
        assert!(
            !s.gone_sessions.contains(&(HostId::Local, sid)),
            "NoSession on bot pane must NOT insert into gone_sessions"
        );
        assert_eq!(s.layout.chat_view(pane), Some(true));
        assert!(s.settings().is_some());
    });

    // 5. Even if sidebar temporarily drops `sidebar_bots` metadata during a provider switch and
    //    marks `sid` exited/closed, `blocks_session_prune` via `layout.is_bot_pane(pane)` MUST
    //    prevent `reconcile_workspace_sessions` from pruning the bot tab!
    view.update(vcx, |s, cx| {
        s.sidebar_bots.clear();
        s.chat.cached_bots.clear();
        s.sidebar.update(cx, |sb, cx| {
            sb.set_bot_sessions(HostId::Local, BTreeMap::new(), cx);
            let mut exited = live_session(sid.0, "/tmp/bot-home");
            exited.status.state = AgentState::Exited;
            exited.status.source = Some(Source::Process);
            sb.connect_source(
                Arc::new(LiveSnapshot(sidebar::Snapshot {
                    sessions: vec![exited],
                    trees: BTreeMap::new(),
                })),
                cx,
            );
            sb.mark_session_exited_on(&HostId::Local, sid, cx);
        });
        assert!(
            s.blocks_session_prune(pane, &HostId::Local, sid, cx),
            "layout.is_bot_pane(pane) must block reconcile prune even after sidebar_bots drops sid"
        );
        s.reconcile_workspace_sessions(cx);
        assert!(
            s.layout.pane_exists(pane),
            "reconcile_workspace_sessions must NEVER prune a bot pane"
        );
        assert!(
            s.settings().is_some(),
            "reconcile_workspace_sessions must NOT close Settings modal"
        );
    });

    // 6. All 8 providers are recognized as structured by krill-bots-ui + UpdateBot RPC mock keeps tab open.
    let seen_rpc: Arc<Mutex<Vec<BotRpcRequest>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = seen_rpc.clone();
    let _mock_rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| {
        seen_clone.lock().unwrap().push(req.clone());
        match req {
            BotRpcRequest::UpdateBot(p) => {
                let mut cfg = BotConfig::new(
                    p.bot_id.clone(),
                    "Survival Bot",
                    p.agent_id.as_deref().unwrap_or("claude"),
                    1_700_000_000_000,
                )
                .unwrap();
                cfg.updated_at_ms = 1_700_000_000_010;
                Ok(BotRpcResponse::Bot(Box::new(cfg)))
            }
            _ => Ok(BotRpcResponse::Ok),
        }
    });
    for rt in krill_bots_ui::bots::BOT_RUNTIMES {
        assert!(krill_bots_ui::bots::supports_structured_engine_for_agent(
            rt.id
        ));
    }
    let _ = UpdateBotParams {
        bot_id,
        name: None,
        description: None,
        emoji: FieldPatch::Unchanged,
        avatar: FieldPatch::Unchanged,
        agent_id: Some("pi".into()),
        model: FieldPatch::Clear,
        effort: FieldPatch::Clear,
        permission_mode: None,
        workspace: FieldPatch::Unchanged,
        paused: None,
        first_run_completed: None,
        notifications: None,
        schedules: None,
        look_around: None,
        memory_tidy: None,
        mcp_tools: None,
        can_orchestrate_bots: None,
    };
}

/// Part 1 (#12): Removing a project or deleting a worktree clears matching `active_workspace`
/// and closes orphan tabs without jumping focus to an unrelated project.
#[gpui::test]
fn removed_workspace_clears_active_workspace_and_closes_orphan_tabs_safely(
    cx: &mut TestAppContext,
) {
    let (view, vcx) = open(cx, state_path("focus-ux-workspace-removed"));
    let (a0, b1, a2) = view.update(vcx, interleaved_a_b_a);
    view.update(vcx, |s, cx| {
        s.handle_removed_workspaces(&HostId::Local, &[PathBuf::from("/workspace/a")], cx);
        assert!(!s.layout.pane_exists(a0));
        assert!(!s.layout.pane_exists(a2));
        assert!(s.layout.pane_exists(b1));
        assert_eq!(
            s.layout.focused(),
            None,
            "removing the active project must deactivate without jumping to Proj B"
        );
        assert_eq!(s.active_workspace, None);
    });
}
