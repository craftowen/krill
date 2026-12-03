use std::{os::unix::net::UnixStream, sync::Arc, time::Duration};

use gpui::{TestAppContext, VisualTestContext};
use krill_proto::{control::AgentStatus, input::Input, ipc, screen::Msg as _};

use super::*;

#[test]
fn port_cache_tracks_replaced_screens_and_removes_stale_urls() {
    use std::rc::Rc;
    let screen_with_text = |text: &str| {
        let mut screen = Screen::blank(80, 1);
        screen.rows[0] = text
            .chars()
            .map(|ch| krill_proto::screen::Cell {
                ch,
                ..Default::default()
            })
            .collect();
        Rc::new(screen)
    };
    let mut cache = PortCache::default();
    let first = screen_with_text("Local: http://localhost:3000");
    let expected =
        krill_proto::orchestration::extract_local_urls(42, &screen_plain_text(&first), false);
    assert!(!expected.is_empty());
    assert_eq!(cache.detect(42, &first), expected);
    let allocation = cache.entries.as_ptr();
    assert_eq!(cache.detect(42, &first), expected);
    assert_eq!(cache.entries.as_ptr(), allocation);

    let mut cursor = (*first).clone();
    cursor.cursor.column = 5;
    let cursor = Rc::new(cursor);
    assert_eq!(cache.detect(42, &cursor), expected);
    assert_eq!(cache.entries.as_ptr(), allocation);
    assert!(Rc::ptr_eq(&cache.screen.upgrade().unwrap(), &cursor));
    drop(first);
    drop(cursor);
    assert!(cache.screen.upgrade().is_none());

    let changed = screen_with_text("http://127.0.0.1:8080");
    assert_eq!(
        cache.detect(42, &changed),
        krill_proto::orchestration::extract_local_urls(42, &screen_plain_text(&changed), false)
    );
    let cleared = screen_with_text("ready");
    assert!(cache.detect(42, &cleared).is_empty());
}

#[test]
fn status_indicators_expose_status_role_and_label() {
    let p = &krill_app_core::ui::DARK;
    let el = daemon_status_dot("daemon up".to_owned(), p.success);
    let mut node = gpui::accesskit::Node::new(gpui::Role::Unknown);
    gpui::Element::write_a11y_info(&el, &mut node);
    assert_eq!(gpui::Element::a11y_role(&el), Some(gpui::Role::Status));
    assert_eq!(node.label(), Some("daemon up"));

    let el = usage_status(p, 3, 1);
    let mut node = gpui::accesskit::Node::new(gpui::Role::Unknown);
    gpui::Element::write_a11y_info(&el, &mut node);
    assert_eq!(gpui::Element::a11y_role(&el), Some(gpui::Role::Status));
    assert_eq!(node.label().map(str::to_owned), Some(counts(3, 1)));
}

#[gpui::test]
fn provider_popup_exposes_account_status_and_updated_row(cx: &mut TestAppContext) {
    use krill_proto::usage::{AccountInfo, AccountStatus, AccountStatusInfo, Snapshot};
    let (shell, handle) = open(cx);
    cx.run_until_parked();
    shell.update(cx, |s, cx| {
        std::sync::Arc::make_mut(&mut s.accounts_snapshot).accounts = vec![AccountInfo {
            id: "claude-status-test".into(),
            provider: ProviderKind::Claude,
            label: "Test".into(),
            email: None,
            profile_dir: "/tmp/status-test".into(),
            active: true,
            host_default: false,
            stale: false,
            usage: Snapshot::default(),
        }];
        std::sync::Arc::make_mut(&mut s.accounts_snapshot).statuses = vec![AccountStatusInfo {
            account_id: "claude-status-test".into(),
            status: AccountStatus::RateLimited,
            updated_at: Some(krill_app_core::accounts::display::now()),
            detail: None,
        }];
        cx.notify();
    });
    cx.run_until_parked();
    let vcx = &mut VisualTestContext::from_window(handle, cx);
    let pill = vcx.debug_bounds("status-provider-pill-claude").unwrap();
    vcx.simulate_click(pill.center(), gpui::Modifiers::default());
    vcx.run_until_parked();
    // OWE-851d: 상태 배지는 계정 행에만 그린다(헤더 카드 중복 제거).
    assert!(vcx.debug_bounds("status-provider-status-claude").is_none());
    assert!(
        vcx.debug_bounds("status-provider-account-claude-claude-status-test-status")
            .is_some()
    );
}

/// 하-4: 상태바를 우클릭하면 상태바 동작 메뉴가 열린다.
#[gpui::test]
fn status_bar_right_click_opens_menu(cx: &mut TestAppContext) {
    let (_shell, handle) = open(cx);
    cx.run_until_parked();
    let vcx = &mut VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("status-bar-menu-refresh").is_none());
    let bar = vcx.debug_bounds("status-bar").unwrap();
    vcx.simulate_mouse_down(
        bar.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::default(),
    );
    vcx.simulate_mouse_up(
        bar.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::default(),
    );
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("status-bar-menu-refresh").is_some());
}

pub(super) fn open(cx: &mut TestAppContext) -> (Entity<Shell>, gpui::AnyWindowHandle) {
    cx.update(|cx| {
        gpui_component::init(cx);
        super::super::bind_keys(cx);
    });
    let handle = cx.add_window(|window, cx| {
        let shell = Shell::new(None, cx);
        window.focus(shell.focus_handle(), cx);
        shell
    });
    let shell = handle.update(cx, |_, _, cx| cx.entity()).unwrap();
    cx.run_until_parked();
    (shell, handle.into())
}

#[gpui::test]
fn linked_account_refresh_keeps_daemon_snapshot_on_ipc_failure(cx: &mut TestAppContext) {
    use krill_proto::usage::{AccountStatus, AccountStatusInfo, AccountsSnapshot, UsageRequest};

    let (shell, _) = open(cx);
    let root = std::env::temp_dir().join(format!("acct-offline-{}", std::process::id()));
    let snapshot = AccountsSnapshot {
        statuses: vec![AccountStatusInfo {
            account_id: "daemon-account".to_owned(),
            status: AccountStatus::Ok,
            updated_at: Some(1),
            detail: None,
        }],
        ..AccountsSnapshot::default()
    };
    shell.update(cx, |shell, cx| {
        shell.paths = Some(krill_proto::daemon::Paths {
            socket: root.join("missing.sock"),
            holder: root.join("missing-holder"),
            krilld: root.join("missing-daemon"),
        });
        shell.link = Link::Up;
        shell.accounts_snapshot = (snapshot.clone()).into();
        shell.notice = None;
        shell.refresh_accounts(UsageRequest::RefreshUsage, cx);
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    let (actual, notice) =
        shell.read_with(cx, |s, _| (s.accounts_snapshot.clone(), s.notice.clone()));
    assert_eq!(
        actual.as_ref(),
        &snapshot,
        "연결 중 IPC 실패를 로컬 스냅샷으로 숨기지 않는다"
    );
    assert!(notice.is_some(), "명시적 새로고침 실패를 알린다");
}

/// 상태바 기록 버튼은 우측 패널 탭을 열고, 바깥 클릭 후에도 열린 상태를 유지한다.
#[gpui::test]
fn status_history_toggle_opens_right_panel_and_stays_open(cx: &mut TestAppContext) {
    use krill_app_core::diff::PanelTab;
    let (main, main_window) = open(cx);
    cx.run_until_parked();
    let mut visual = VisualTestContext::from_window(main_window, cx);
    let toggle = visual
        .debug_bounds("agent-history-toggle")
        .expect("history toggle");
    visual.simulate_click(toggle.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let is_open =
        |cx: &mut TestAppContext| cx.update(|cx| main.read(cx).history.read(cx).is_open());
    assert!(is_open(cx));
    main.read_with(cx, |s, cx| {
        assert!(!s.panel_collapsed);
        assert_eq!(s.diff.read(cx).active_tab(), PanelTab::History);
        assert_eq!(s.layout.panel_tab(), PanelTab::History);
    });
    let column = visual.debug_bounds("panel-column").expect("right panel");
    let history = visual
        .debug_bounds("agent-history-panel")
        .expect("history body");
    assert!(history.origin.x >= column.origin.x);
    assert!(history.right() <= column.right());
    assert!(history.bottom() <= column.bottom());
    assert!(visual.debug_bounds("agent-history-popover").is_none());
    // 터미널 영역을 눌러도 기록이 유지된다.
    let terminal = visual
        .debug_bounds("terminal-surface")
        .expect("terminal surface");
    visual.simulate_click(terminal.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(is_open(cx));
    let files = visual
        .debug_bounds(PanelTab::Files.selector())
        .expect("files tab");
    visual.simulate_click(files.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(!is_open(cx));
    visual.simulate_click(toggle.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(is_open(cx));
    visual.simulate_click(toggle.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(!is_open(cx));
    main.read_with(cx, |s, _| assert!(s.panel_collapsed));
    // 접힌 패널도 기록 탭을 선택하면 다시 열린다.
    visual.simulate_click(toggle.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(is_open(cx));
    visual.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!is_open(cx));
    main.read_with(cx, |s, _| assert!(s.panel_collapsed));
}

/// OWE-652: 오케스트레이션 빈 상태 조건 — Run·Task가 모두 없을 때만 안내한다.
#[test]
fn orch_empty_only_when_no_runs_and_no_tasks() {
    use krill_proto::orchestration::OrchestrationStore;
    assert!(!orch_has_content(&OrchestrationStore::default()));
}

/// AS-21: 플로팅 창은 링크를 직접 대입하지 않고 `set_link`으로 연결한다.
/// 데몬이 없어도 "연결됨" 경로(에이전트·계정 조회 시도)를 타 실패를 배너로 알린다.
#[gpui::test]
fn floating_window_connects_through_set_link(cx: &mut TestAppContext) {
    let (_main, _main_window) = open(cx);
    let dir = std::env::temp_dir().join(format!("mk-float-link-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let paths = krill_proto::daemon::Paths {
        socket: dir.join("krilld.sock"),
        holder: dir.join("krill-holder"),
        krilld: dir.join("krilld"),
    };
    cx.update(|cx| {
        let theme = ui::terminal_theme(cx);
        open_floating(SessionId(99), Some(paths.into()), theme, cx).unwrap();
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    let floating = cx.read(|cx| existing::<Floating>(cx).unwrap());
    let child = floating.update(cx, |f, _, _| f.shell.clone()).unwrap();
    let (link, notice) = child.read_with(cx, |s, _| (s.link.clone(), s.notice.clone()));
    assert_eq!(link, Link::Up, "플로팅 창도 데몬 상태를 공유한다");
    assert!(
        notice.is_some(),
        "연결 실패(에이전트·계정 조회 시도)를 배너로 알린다"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// AS-22: 질문 응답·Gate 승인은 백그라운드 저장 + 실패 배너 (UI 스레드 flock 대기 없음,
/// 실패를 조용히 버리지 않음).
#[gpui::test]
fn question_and_gate_resolve_off_ui_thread_and_report_errors(cx: &mut TestAppContext) {
    use krill_proto::orchestration::{MessageType, OrchestrationStore, SendParams};
    let (main, _main_window) = open(cx);
    let dir = std::env::temp_dir().join(format!("mk-orch-qa-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let mut store = OrchestrationStore::default();
    let sent = store
        .send_message(&SendParams {
            from: "worker".to_owned(),
            to: "coordinator".to_owned(),
            msg_type: MessageType::Question,
            summary: "계속할까요?".to_owned(),
            body: String::new(),
            run_id: None,
            task_id: None,
            dispatch_id: None,
            outcome: None,
            reply_to: None,
        })
        .unwrap();
    let gate = store
        .create_gate("worker", "배포할까요?", vec![], None, None)
        .unwrap();
    store.save(&dir).unwrap();
    let qid = sent[0].id.clone();
    let gid = gate.id.clone();

    // 성공 경로: 저장되고 배너가 없다.
    cx.update(|cx| {
        main.update(cx, |_, cx| {
            Shell::answer_question(Some(dir.clone()), qid.clone(), "yes", cx);
            Shell::resolve_gate(Some(dir.clone()), gid.clone(), "approve", cx);
        });
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    let reloaded = OrchestrationStore::load(&dir).unwrap();
    assert!(
        reloaded.messages.iter().any(|m| m.id == qid && m.acked),
        "질문 응답이 저장된다"
    );
    assert!(
        reloaded
            .gates
            .iter()
            .any(|g| g.id == gid && g.status != krill_proto::orchestration::GateStatus::Pending),
        "Gate 결정이 저장된다"
    );
    assert!(
        main.read_with(cx, |s, _| s.notice.clone()).is_none(),
        "성공하면 배너 없음"
    );

    // 실패 경로: 없는 Gate를 승인하면 배너로 알린다(버리지 않음).
    cx.update(|cx| {
        main.update(cx, |_, cx| {
            Shell::resolve_gate(Some(dir.clone()), "gate-missing".to_owned(), "approve", cx);
        });
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert!(
        main.read_with(cx, |s, _| s.notice.clone())
            .is_some_and(|n| n.contains("승인 처리 실패")),
        "실패를 배너로 알린다"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[gpui::test]
fn floating_keys_ime_close_and_singleton_preserve_main_session(cx: &mut TestAppContext) {
    let (main, main_window) = open(cx);
    let (ours, mut main_peer) = UnixStream::pair().unwrap();
    cx.update(|cx| {
        main.update(cx, |s, cx| {
            let pane = s.layout.active_tab().focused;
            s.layout.set_session(pane, SessionId(41));
            s.attach_test(pane, SessionId(41), ours, cx);
        });
    });
    cx.simulate_keystrokes(main_window, "alt-cmd-a");
    cx.run_until_parked();
    let floating = cx.read(|cx| existing::<Floating>(cx).unwrap());
    let child = floating.update(cx, |f, _, _| f.shell.clone()).unwrap();
    let (ours, mut peer) = UnixStream::pair().unwrap();
    cx.update(|cx| {
        child.update(cx, |s, cx| {
            assert!(s.path.is_none());
            assert!(s.sidebar_collapsed && s.panel_collapsed);
            let pane = s.layout.active_tab().focused;
            assert_eq!(s.layout.session(pane), Some(SessionId(41)));
            s.attach_test(pane, SessionId(41), ours, cx);
        });
    });
    cx.run_until_parked();
    cx.simulate_input(floating.into(), "한글🙂");
    peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut input = Vec::new();
    while input.len() < "한글🙂".len() {
        let (k, body) = ipc::read_frame(&mut peer).unwrap().unwrap();
        input.extend(Input::decode(k, &body).unwrap().bytes);
    }
    assert_eq!(input, "한글🙂".as_bytes());

    // 플로팅 창 자신의 단축키로 재요청해도 동일 엔티티 중첩 update/새 창이 없다.
    cx.simulate_keystrokes(floating.into(), "alt-cmd-a");
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 2);
    cx.simulate_keystrokes(floating.into(), "cmd-w");
    cx.run_until_parked();
    drop(child);
    drop(peer);
    cx.update(|_| {});
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1);
    // 창을 닫아도 세션 종료 요청을 보내지 않음은 메인 Live가 살아 입력이 전달되는 것으로 확인한다.
    // (gpui 테스트에서 창 제거 뒤 Entity drop 시점은 비결정적이라 소켓 EOF 단언은 하지 않는다.)

    // 메인 창의 같은 세션 입력은 계속 전달된다.
    cx.simulate_keystrokes(main_window, "enter");
    main_peer
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let (k, body) = ipc::read_frame(&mut main_peer).unwrap().unwrap();
    assert_eq!(Input::decode(k, &body).unwrap().bytes, b"\r");
    assert_eq!(
        cx.read(|cx| main
            .read(cx)
            .layout
            .session(main.read(cx).layout.active_tab().focused)),
        Some(SessionId(41))
    );

    cx.simulate_keystrokes(main_window, "alt-cmd-a");
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 2, "닫은 뒤 재열기");
}

struct Fixed;
impl sidebar::Source for Fixed {
    fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
        Ok(sidebar::Snapshot {
            sessions: [
                AgentState::Working,
                AgentState::Waiting,
                AgentState::Blocked,
                AgentState::Done,
                AgentState::Exited,
                AgentState::Unknown,
            ]
            .into_iter()
            .enumerate()
            .map(|(i, state)| sidebar::Session {
                id: SessionId(u64::try_from(i).unwrap()),
                status: AgentStatus {
                    state,
                    ..AgentStatus::UNKNOWN
                },
                worktree: None,
                cwd: None,
                account: None,
            })
            .collect(),
            ..Default::default()
        })
    }
}

#[test]
fn dashboard_provider_uses_status_foreground_and_original_title_after_rename() {
    let mut card = SidebarCard {
        host: krill_app_core::hosts::HostId::Local,
        session: sidebar::Session {
            id: SessionId(1),
            status: AgentStatus {
                agent: "zsh".into(),
                foreground: Some("/opt/bin/codex".into()),
                title: Some("Claude task".into()),
                ..AgentStatus::UNKNOWN
            },
            worktree: None,
            cwd: None,
            account: None,
        },
        name: "Renamed task".into(),
        detail: String::new(),
        unread: false,
        read_order: None,
    };
    assert_eq!(card.agent(), "codex");
    card.session.status.foreground = None;
    assert_eq!(card.agent(), "claude");
    card.session.status.agent = "pi".into();
    assert_eq!(card.agent(), "pi");
    card.session.status.agent = "custom-agent".into();
    assert_eq!(card.agent(), "custom-agent");
    card.session.status.agent.clear();
    card.session.status.title = None;
    assert_eq!(card.agent(), "");
}

#[gpui::test]
fn dashboard_expands_and_keeps_readable_lanes_in_small_windows(cx: &mut TestAppContext) {
    let (main, window) = open(cx);
    cx.simulate_keystrokes(window, "cmd-shift-l");
    cx.run_until_parked();
    let dashboard = cx.read(|cx| existing_dashboard(cx).unwrap());
    dashboard.update(cx, |d, cx| {
        d.sidebar
            .update(cx, |s, cx| s.connect_source(Arc::new(Fixed), cx));
    });
    cx.run_until_parked();
    let visual = &mut VisualTestContext::from_window(window, cx);
    for (width, height, rem) in [
        (2560., 1319., 16.),
        (1440., 900., 24.),
        (900., 600., 32.),
        (640., 480., 32.),
    ] {
        visual.simulate_resize(gpui::size(px(width), px(height)));
        visual.update(|window, _| window.set_rem_size(px(rem)));
        visual.run_until_parked();
        let modal = visual.debug_bounds("dashboard-modal").unwrap();
        assert_eq!(
            modal.size.width,
            ui::DASHBOARD_SIZE.width.min(px(width - 32.))
        );
        assert_eq!(
            modal.size.height,
            ui::DASHBOARD_SIZE.height.min(px(height - 32.))
        );
        let close = visual.debug_bounds("dashboard-close").unwrap();
        assert!(close.left() >= modal.left() && close.right() <= modal.right());
        assert!(close.top() >= modal.top() && close.bottom() <= modal.bottom());
        for selector in [
            "dashboard-lane-0",
            "dashboard-lane-1",
            "dashboard-lane-2",
            "dashboard-lane-3",
        ] {
            let lane = visual.debug_bounds(selector).unwrap();
            assert!(lane.size.width >= ui::DASHBOARD_LANE_MIN_WIDTH);
        }
    }
    // 마지막 레인까지 실제로 스크롤한 뒤 카드를 눌러 세션으로 이동할 수 있다.
    let lanes = visual.debug_bounds("dashboard-lanes").unwrap();
    visual.simulate_event(gpui::ScrollWheelEvent {
        position: lanes.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(-1000.), px(0.))),
        modifiers: gpui::Modifiers::default(),
        touch_phase: gpui::TouchPhase::Moved,
    });
    visual.run_until_parked();
    let last = visual.debug_bounds("dashboard-session-5").unwrap();
    assert!(
        last.left() >= lanes.left() && last.right() <= lanes.right(),
        "last lane must be reachable"
    );
    visual.simulate_click(last.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        main.read_with(cx, |s, _| s.layout.session(s.layout.active_tab().focused)),
        Some(SessionId(5))
    );
}

#[gpui::test]
fn dashboard_many_cards_scroll_to_last_at_large_zoom(cx: &mut TestAppContext) {
    struct Many;
    impl sidebar::Source for Many {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            let mut snapshot = Fixed.fetch()?;
            let template = snapshot.sessions[3].clone();
            snapshot.sessions = (0..40)
                .map(|id| sidebar::Session {
                    id: SessionId(id),
                    status: AgentStatus {
                        title: Some(format!("Session {id:02}")),
                        ..template.status.clone()
                    },
                    ..template.clone()
                })
                .collect();
            Ok(snapshot)
        }
    }
    let (_, window) = open(cx);
    cx.simulate_keystrokes(window, "cmd-shift-l");
    let dashboard = cx.read(|cx| existing_dashboard(cx).unwrap());
    dashboard.update(cx, |d, cx| {
        d.sidebar
            .update(cx, |s, cx| s.connect_source(Arc::new(Many), cx));
    });
    let visual = &mut VisualTestContext::from_window(window, cx);
    visual.simulate_resize(gpui::size(px(1200.), px(480.)));
    visual.update(|window, _| window.set_rem_size(px(32.)));
    visual.run_until_parked();
    let list = visual.debug_bounds("dashboard-cards-2").unwrap();
    let last = visual.debug_bounds("dashboard-session-39").unwrap();
    assert!(last.bottom() > list.bottom());
    visual.simulate_event(gpui::ScrollWheelEvent {
        position: list.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-20000.))),
        modifiers: gpui::Modifiers::default(),
        touch_phase: gpui::TouchPhase::Moved,
    });
    visual.run_until_parked();
    let last = visual.debug_bounds("dashboard-session-39").unwrap();
    assert!(last.top() >= list.top() && last.bottom() <= list.bottom());
}

#[gpui::test]
fn dashboard_lanes_live_updates_click_and_singleton(cx: &mut TestAppContext) {
    let (main, main_window) = open(cx);
    cx.simulate_keystrokes(main_window, "cmd-shift-l");
    cx.run_until_parked();
    let dashboard = cx.read(|cx| existing_dashboard(cx).unwrap());
    cx.update(|cx| {
        dashboard.update(cx, |d, cx| {
            d.sidebar
                .update(cx, |s, cx| s.connect_source(Arc::new(Fixed), cx));
        });
    });
    cx.run_until_parked();
    let mut visual = VisualTestContext::from_window(main_window, cx);
    for selector in [
        "dashboard-session-0",
        "dashboard-session-1",
        "dashboard-session-2",
        "dashboard-session-3",
        "dashboard-session-5",
    ] {
        assert!(visual.debug_bounds(selector).is_some());
    }
    assert!(
        visual.debug_bounds("dashboard-session-4").is_none(),
        "ended sessions are not dashboard cards"
    );
    assert_eq!(
        [
            lane(AgentState::Waiting),
            lane(AgentState::Blocked),
            lane(AgentState::Working),
            lane(AgentState::Done),
            lane(AgentState::Exited),
            lane(AgentState::Unknown)
        ],
        [0, 0, 1, 2, 2, 3]
    );
    assert_eq!(
        LANES.map(|m| m.in_language(krill_app_core::i18n::Language::Ko)),
        ["확인 필요", "작업 중", "완료", "알 수 없음"]
    );
    assert_eq!(
        LANES.map(|m| m.in_language(krill_app_core::i18n::Language::En)),
        ["Needs You", "Working", "Done", "Unknown"]
    );
    cx.update(|cx| main.update(cx, super::super::Shell::dashboard));
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1);
    let card = visual.debug_bounds("dashboard-session-2").unwrap();
    visual.simulate_click(card.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.read(|cx| existing_dashboard(cx).is_none()),
        "카드 클릭 시 대시보드 모달이 닫힌다"
    );
    assert_eq!(
        main.read_with(cx, |s, _| s.layout.session(s.layout.active_tab().focused)),
        Some(SessionId(2)),
        "카드 클릭 시 메인 창이 해당 세션 화면으로 이동한다"
    );

    // 사이드바 '에이전트 대시보드' 항목을 눌러 다시 열고 cmd-w·Escape·닫기 버튼으로 닫을 수 있다.
    let nav = visual.debug_bounds("nav-agent-dashboard").unwrap();
    visual.simulate_click(nav.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.read(|cx| existing_dashboard(cx).is_some()));
    cx.simulate_keystrokes(main_window, "cmd-w");
    cx.run_until_parked();
    assert!(cx.read(|cx| existing_dashboard(cx).is_none()));

    let nav = visual.debug_bounds("nav-agent-dashboard").unwrap();
    visual.simulate_click(nav.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.read(|cx| existing_dashboard(cx).is_some()));
    cx.simulate_keystrokes(main_window, "escape");
    cx.run_until_parked();
    assert!(cx.read(|cx| existing_dashboard(cx).is_none()));

    let nav = visual.debug_bounds("nav-agent-dashboard").unwrap();
    visual.simulate_click(nav.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    let close_btn = visual.debug_bounds("dashboard-close").unwrap();
    visual.simulate_click(close_btn.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.read(|cx| existing_dashboard(cx).is_none()));

    // 플로팅 터미널은 같은 플로팅 창을 재사용한다.
    cx.update(|cx| main.update(cx, |s, cx| s.float_terminal(SessionId(2), cx)));
    cx.run_until_parked();
    let floating = cx.read(|cx| existing::<Floating>(cx).unwrap());
    cx.update(|cx| main.update(cx, |s, cx| s.float_terminal(SessionId(5), cx)));
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 2);
    floating
        .update(cx, |f, _, cx| {
            let s = f.shell.read(cx);
            assert_eq!(
                s.layout.session(s.layout.active_tab().focused),
                Some(SessionId(5))
            );
        })
        .unwrap();

    // 플로팅 창에서 에이전트 대시보드를 호출하면 메인 창에 인앱 모달을 띄운다.
    cx.simulate_keystrokes(floating.into(), "cmd-shift-l");
    cx.run_until_parked();
    assert!(
        cx.read(|cx| existing_dashboard(cx).is_some()),
        "플로팅 창 단축키는 메인 창의 대시보드 모달을 연다"
    );
    floating
        .update(cx, |f, _, cx| {
            assert!(
                f.shell.read(cx).dashboard.is_none(),
                "플로팅 창 자체에는 빈 대시보드를 띄우지 않는다"
            );
        })
        .unwrap();
}

/// OWE-861: 대시보드는 Esc로 닫히고, 실시간 미리보기가 있는 카드에는
/// '미리보기 없음'이 중복 출력되지 않는다.
#[gpui::test]
fn dashboard_esc_closes_and_preview_hides_no_preview(cx: &mut TestAppContext) {
    let (main, main_window) = open(cx);
    // 세션 2번 칸에 테스트 PTY를 붙여 미리보기가 생기게 한다.
    let (ours, mut peer) = UnixStream::pair().unwrap();
    peer.set_nonblocking(true).unwrap();
    cx.update(|cx| {
        main.update(cx, |s, cx| {
            let pane = s.layout.active_tab().focused;
            s.layout.set_session(pane, SessionId(2));
            s.attach_test(pane, SessionId(2), ours, cx);
        });
    });
    cx.simulate_keystrokes(main_window, "cmd-shift-l");
    cx.run_until_parked();
    let dashboard = cx.read(|cx| existing_dashboard(cx).unwrap());
    cx.update(|cx| {
        dashboard.update(cx, |d, cx| {
            d.sidebar
                .update(cx, |s, cx| s.connect_source(Arc::new(Fixed), cx));
        });
    });
    cx.run_until_parked();
    let mut visual = VisualTestContext::from_window(main_window, cx);
    // 미리보기가 있는 세션 2번 카드: PREVIEW만 있고 NO_PREVIEW는 없다.
    assert!(visual.debug_bounds("dashboard-preview-2").is_some());
    assert!(
        visual.debug_bounds("dashboard-no-preview-2").is_none(),
        "preview card must not show NO_PREVIEW"
    );
    // 미리보기가 없는 세션 0번 카드: NO_PREVIEW만 있고 PREVIEW는 없다.
    assert!(visual.debug_bounds("dashboard-no-preview-0").is_some());
    assert!(visual.debug_bounds("dashboard-preview-0").is_none());
    // 뒷배경 Shell이나 사이드바로 포커스가 넘어가더라도 대시보드가 열려 있는 동안
    // Esc는 대시보드를 닫아야 하며 뒷배경 PTY로 `\x1b`를 보내지 않는다.
    visual.update(|window, cx| {
        let focus = main.read(cx).focus.clone();
        window.focus(&focus, cx);
    });
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(
        cx.read(|cx| existing_dashboard(cx).is_none()),
        "escape closes dashboard"
    );
    let mut buf = [0u8; 16];
    assert_eq!(
        std::io::Read::read(&mut peer, &mut buf).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "escape while dashboard is open must not send \\x1b to background session PTY"
    );
}

/// OWE-861: 플로팅 창에서 터미널 단축키(⌘F 찾기)가 Shell 키 문맥으로 동작한다.
#[gpui::test]
fn floating_find_shortcut_opens_search(cx: &mut TestAppContext) {
    let (main, main_window) = open(cx);
    let (ours, _peer) = UnixStream::pair().unwrap();
    cx.update(|cx| {
        main.update(cx, |s, cx| {
            let pane = s.layout.active_tab().focused;
            s.layout.set_session(pane, SessionId(61));
            s.attach_test(pane, SessionId(61), ours, cx);
        });
    });
    cx.simulate_keystrokes(main_window, "alt-cmd-a");
    cx.run_until_parked();
    let floating = cx.read(|cx| existing::<Floating>(cx).unwrap());
    let child = floating.update(cx, |f, _, _| f.shell.clone()).unwrap();
    // OWE-868: 검색 바는 라이브 세션이 있을 때만 열린다. 플로팅 셸은 실제 환경에서
    // 데몬 동기화로 라이브 세션이 붙으므로, 테스트에서도 같은 세션을 직접 붙여 준다.
    let (ours_floating, _peer_floating) = UnixStream::pair().unwrap();
    cx.update(|cx| {
        child.update(cx, |s, cx| {
            let pane = s.layout.active_tab().focused;
            s.layout.set_session(pane, SessionId(61));
            s.attach_test(pane, SessionId(61), ours_floating, cx);
        });
    });
    cx.run_until_parked();
    assert!(
        child.read_with(cx, |s, _| s.search.is_none()),
        "search starts closed"
    );
    cx.simulate_keystrokes(floating.into(), "cmd-f");
    cx.run_until_parked();
    assert!(
        child.read_with(cx, |s, _| s.search.is_some()),
        "cmd-f opens terminal search in floating window"
    );
}

/// OWE-851: 대시보드는 Esc로도 닫힌다.
#[gpui::test]
fn dashboard_escape_closes_window(cx: &mut TestAppContext) {
    let (_main, main_window) = open(cx);
    cx.simulate_keystrokes(main_window, "cmd-shift-l");
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1);
    assert!(cx.read(|cx| existing_dashboard(cx).is_some()));
    cx.simulate_keystrokes(main_window, "escape");
    cx.run_until_parked();
    assert!(cx.read(|cx| existing_dashboard(cx).is_none()));
}

#[gpui::test]
fn dashboard_stable_poll_does_not_notify_and_changed_snapshot_refreshes(cx: &mut TestAppContext) {
    struct Empty;
    impl sidebar::Source for Empty {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(sidebar::Snapshot::default())
        }
    }
    let (main, main_window) = open(cx);
    cx.simulate_keystrokes(main_window, "cmd-shift-l");
    cx.run_until_parked();
    let entity = cx.read(|cx| existing_dashboard(cx).unwrap());
    cx.update(|cx| {
        entity.update(cx, |d, cx| {
            d.sidebar
                .update(cx, |s, cx| s.connect_source(Arc::new(Fixed), cx));
        });
    });
    cx.run_until_parked();
    let notifications = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = notifications.clone();
    let _subscription = cx.update(|cx| cx.observe(&entity, move |_, _| count.set(count.get() + 1)));
    for _ in 0..4 {
        cx.executor().advance_clock(Duration::from_millis(500));
        cx.run_until_parked();
    }
    assert_eq!(
        notifications.get(),
        0,
        "변화 없는 폴링은 redraw를 요청하지 않는다"
    );
    cx.update(|cx| {
        entity.update(cx, |d, cx| {
            d.sidebar
                .update(cx, |s, cx| s.connect_source(Arc::new(Empty), cx));
        });
    });
    cx.executor().advance_clock(Duration::from_millis(500));
    cx.run_until_parked();
    assert!(notifications.get() > 0);
    assert!(entity.read_with(cx, |d, cx| d.sidebar.read(cx).jump_items().is_empty()));
    drop(main);
}

#[gpui::test]
fn dashboard_card_click_closes_settings_unzooms_pane_and_routes_remote_host(
    cx: &mut TestAppContext,
) {
    #[derive(Clone)]
    struct DynamicLocal(Arc<std::sync::Mutex<sidebar::Snapshot>>);
    impl sidebar::Source for DynamicLocal {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(self.0.lock().unwrap().clone())
        }
    }

    struct RemoteOne;
    impl sidebar::Source for RemoteOne {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(sidebar::Snapshot {
                sessions: vec![sidebar::Session {
                    id: SessionId(1),
                    status: AgentStatus {
                        state: AgentState::Waiting,
                        ..AgentStatus::UNKNOWN
                    },
                    worktree: None,
                    cwd: None,
                    account: None,
                }],
                ..Default::default()
            })
        }
    }

    let local_source = DynamicLocal(Arc::new(std::sync::Mutex::new(sidebar::Snapshot {
        sessions: vec![
            sidebar::Session {
                id: SessionId(1),
                status: AgentStatus {
                    state: AgentState::Working,
                    ..AgentStatus::UNKNOWN
                },
                worktree: None,
                cwd: None,
                account: None,
            },
            sidebar::Session {
                id: SessionId(2),
                status: AgentStatus {
                    state: AgentState::Working,
                    ..AgentStatus::UNKNOWN
                },
                worktree: None,
                cwd: None,
                account: None,
            },
        ],
        ..Default::default()
    })));

    let (main, main_window) = open(cx);
    // Split tab into two panes (Session 1 and Session 2), zoom pane 1, collapse sidebar, and open Settings.
    cx.update(|cx| {
        main.update(cx, |shell, cx| {
            let pane_a = shell.layout.active_tab().focused;
            shell.layout.set_session(pane_a, SessionId(1));
            shell.layout.split(krill_app_core::layout::Axis::Horizontal);
            let pane_b = shell.layout.active_tab().focused;
            shell.layout.set_session(pane_b, SessionId(2));
            shell.layout.focus(pane_a);
            shell.layout.set_zoomed_pane(Some(pane_a));
            shell.toggle_sidebar(cx);
            assert!(!shell.sidebar.read(cx).is_visible());
            shell.sidebar.update(cx, |s, cx| {
                s.connect_source(Arc::new(local_source.clone()), cx);
                s.set_remote_host_source(
                    "remote-box",
                    "Remote Box",
                    krill_app_core::hosts::HostStatus::Connected,
                    Arc::new(RemoteOne),
                    cx,
                );
            });
            shell.open_settings(krill_app_core::settings::AdminTab::Appearance, None, cx);
        });
    });
    cx.run_until_parked();
    // Pressing Shift+Cmd+L while SettingsView is open opens the Dashboard modal.
    cx.simulate_keystrokes(main_window, "cmd-shift-l");
    cx.run_until_parked();
    main.read_with(cx, |shell, cx| {
        assert!(shell.dashboard.is_some());
        assert!(
            shell.sidebar.read(cx).is_visible(),
            "사이드바가 접혀 있어도 대시보드가 열리면 폴링을 켠다"
        );
    });

    let mut visual = VisualTestContext::from_window(main_window, cx);
    // Local Session 1, Local Session 2, and Remote Session 1 all render simultaneously.
    assert!(visual.debug_bounds("dashboard-session-1").is_some());
    assert!(visual.debug_bounds("dashboard-session-2").is_some());
    assert!(
        visual
            .debug_bounds("dashboard-session-remote-box-1")
            .is_some()
    );

    // Click Session 2 card while Settings is open and Pane A is zoomed.
    let card_2 = visual.debug_bounds("dashboard-session-2").unwrap();
    visual.simulate_click(card_2.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    main.read_with(cx, |shell, cx| {
        assert!(shell.dashboard.is_none());
        assert!(shell.settings().is_none(), "설정 화면이 닫힌다");
        assert!(
            shell.layout.zoomed_pane().is_none(),
            "다른 칸이 확대되어 있었으면 확대를 풀어 선택한 세션을 보이게 한다"
        );
        assert!(
            !shell.sidebar.read(cx).is_visible(),
            "대시보드가 닫히면 접힌 사이드바 가시성으로 복원한다"
        );
        let focused = shell.layout.active_tab().focused;
        assert_eq!(shell.layout.session(focused), Some(SessionId(2)));
        assert_eq!(
            shell.layout.host(focused),
            &krill_app_core::hosts::HostId::Local
        );
    });

    // Session 2 is now the active tab's focused pane. Open Dashboard; while Dashboard covers the
    // terminal, terminal pane shortcuts (cmd-d, cmd-f, cmd-k, cmd-v) must not leak to the hidden
    // pane, and when Session 2 completes (`Working -> Done`) and becomes unread, clicking
    // Session 2's card closes Dashboard and marks Session 2 as focused/read on sidebar.
    cx.update(|cx| main.update(cx, super::super::Shell::dashboard));
    cx.run_until_parked();
    cx.simulate_keystrokes(main_window, "cmd-d cmd-f cmd-k");
    cx.run_until_parked();
    main.read_with(cx, |shell, _| {
        assert_eq!(
            shell.layout.visible().len(),
            2,
            "대시보드 모달이 열린 동안 cmd-d가 뒤쪽 터미널 칸을 분할하지 않는다"
        );
        assert!(
            shell.search.is_none(),
            "대시보드 모달이 열린 동안 cmd-f가 터미널 검색 바를 열지 않는다"
        );
    });
    local_source.0.lock().unwrap().sessions[1].status.state = AgentState::Done;
    cx.executor().advance_clock(Duration::from_millis(501));
    cx.run_until_parked();
    assert!(
        main.read_with(cx, |shell, cx| shell
            .sidebar
            .read(cx)
            .is_unread(SessionId(2))),
        "대시보드가 열려 있는 동안 완료된 세션은 미확인 상태가 된다"
    );
    let card_2 = visual.debug_bounds("dashboard-session-2").unwrap();
    visual.simulate_click(card_2.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        !main.read_with(cx, |shell, cx| shell
            .sidebar
            .read(cx)
            .is_unread(SessionId(2))),
        "이미 포커스였던 칸의 세션을 대시보드에서 눌러도 미확인 표시가 해제된다"
    );

    // Reopen dashboard and click the remote session that shares SessionId(1) with Local.
    cx.update(|cx| main.update(cx, super::super::Shell::dashboard));
    cx.run_until_parked();
    let remote_card = visual
        .debug_bounds("dashboard-session-remote-box-1")
        .unwrap();
    visual.simulate_click(remote_card.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    main.read_with(cx, |shell, _| {
        assert!(shell.dashboard.is_none());
        let focused = shell.layout.active_tab().focused;
        assert_eq!(shell.layout.session(focused), Some(SessionId(1)));
        assert_eq!(
            shell.layout.host(focused),
            &krill_app_core::hosts::HostId::Remote("remote-box".into()),
            "같은 숫자 SessionId라도 원격 호스트 카드는 원격 세션으로 이동한다"
        );
    });
}

#[test]
fn status_windows_normalizes_raw_minute_meter_labels() {
    let account = AccountInfo {
        id: "codex-1".into(),
        provider: ProviderKind::Codex,
        label: "Codex".into(),
        email: None,
        profile_dir: String::new(),
        active: true,
        host_default: false,
        stale: false,
        usage: krill_proto::usage::Snapshot::default(),
    };
    let mut snap = AccountsSnapshot::default();
    snap.accounts.push(account.clone());
    snap.details
        .accounts
        .push(krill_proto::usage::AccountMeters {
            account_id: "codex-1".into(),
            plan: None,
            meters: vec![krill_proto::usage::UsageMeter {
                key: "primary_window".into(),
                label: "43200m".into(),
                window: Some(krill_proto::usage::Window {
                    percent: 100,
                    resets_at: None,
                }),
                value: None,
            }],
        });
    let windows = status_windows(&snap, &account);
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].label, "30d");
}

#[test]
fn preview_is_bounded_and_keeps_combining_characters() {
    let cell = krill_proto::screen::Cell {
        ch: 'ᄒ',
        zerowidth: vec!['ᅡ', 'ᆫ'],
        ..Default::default()
    };
    let screen = Screen {
        rows: vec![vec![cell; 50]; 50],
        ..Default::default()
    };
    let text = preview(&screen);
    assert_eq!(text.lines().count(), 3);
    assert!(text.lines().all(|line| line.chars().count() == 32 * 3));
}

/// OWE-633: 완료된 Run의 미해제 워커도 보인다. `Released`만 숨는다.
#[test]
fn unreleased_workers_includes_completed_runs_and_hides_released() {
    use krill_proto::orchestration::{Dispatch, DispatchStatus, OrchestrationStore};
    fn dispatch(id: &str, run: &str, status: DispatchStatus) -> Dispatch {
        Dispatch {
            id: id.to_owned(),
            run_id: run.to_owned(),
            task_id: None,
            worker_name: format!("worker-{id}"),
            agent: "claude".to_owned(),
            session_id: Some(7),
            depth: 0,
            cwd: "/tmp".to_owned(),
            prompt: "do it".to_owned(),
            status,
            summary: None,
            archived_output: None,
            started_at_ms: 1,
            ended_at_ms: None,
            release_state: krill_proto::orchestration::DispatchReleaseState::default(),
            session_origin: krill_proto::orchestration::DispatchSessionOrigin::default(),
            model: None,
            effort: None,
            retry_of: None,
            request_id: None,
        }
    }
    let store = OrchestrationStore {
        dispatches: vec![
            dispatch("active", "run-new", DispatchStatus::Active),
            dispatch("done-old", "run-completed", DispatchStatus::Succeeded),
            dispatch("failed-old", "run-completed", DispatchStatus::Failed),
            dispatch("gone", "run-completed", DispatchStatus::Released),
        ],
        ..OrchestrationStore::default()
    };
    let shown: Vec<_> = unreleased_workers(&store)
        .iter()
        .map(|d| d.id.as_str())
        .collect();
    assert_eq!(shown, ["active", "done-old", "failed-old"]);
}

/// OWE-702: 데몬 연결 중에만 `ACCOUNTS_POLL`마다 계정을 다시 묻고, 링크가 끊기면 멈춘다.
/// 가짜 데몬은 준비·감시 연결을 제외하고 계정 요청만 센다(응답 없음 → 조용히 다음 바퀴).
#[gpui::test]
fn accounts_poll_runs_only_while_linked(cx: &mut TestAppContext) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (main, _window) = open(cx);
    let dir = std::env::temp_dir().join(format!("mk-acct-poll-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("krilld.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    std::thread::spawn(move || {
        use std::io::Write as _;
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                break;
            };
            let server = ipc::ServerHello {
                proto_min: ipc::PROTO_MIN,
                proto_max: ipc::PROTO_MAX,
                features: krill_proto::usage::FEAT_USAGE,
                build: "fixture".into(),
                instance_id: 1,
            };
            if stream.write_all(&server.encode().unwrap()).is_err() {
                continue;
            }
            let Ok(Some((kind, body))) = ipc::read_frame(&mut stream) else {
                continue;
            };
            let Ok(hello) = ipc::ClientHello::decode(kind, &body) else {
                continue;
            };
            if hello.features & krill_proto::usage::FEAT_USAGE != 0
                && matches!(ipc::read_frame(&mut stream), Ok(Some(_)))
            {
                counter.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    let paths = krill_proto::daemon::Paths {
        socket,
        holder: dir.join("krill-holder"),
        krilld: dir.join("krilld"),
    };
    let wait_for = |n: usize| {
        for _ in 0..200 {
            if hits.load(Ordering::SeqCst) >= n {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        hits.load(Ordering::SeqCst)
    };
    main.update(cx, |s, cx| {
        s.paths = Some(paths);
        s.link = Link::Up;
        s.accounts_poll = Some(Shell::poll_accounts(cx));
    });
    cx.run_until_parked();
    assert_eq!(wait_for(1), 0, "타이머 전에는 묻지 않는다");
    cx.executor().advance_clock(ACCOUNTS_POLL);
    cx.run_until_parked();
    assert_eq!(wait_for(1), 1, "연결 중 한 바퀴");
    cx.executor().advance_clock(ACCOUNTS_POLL);
    cx.run_until_parked();
    assert_eq!(wait_for(2), 2, "연결 중 다음 바퀴");
    assert!(
        main.read_with(cx, |s, _| s.notice.clone()).is_none(),
        "주기 갱신 실패는 배너를 띄우지 않는다"
    );

    main.update(cx, |s, _| s.link = Link::Down);
    cx.executor().advance_clock(ACCOUNTS_POLL * 3);
    cx.run_until_parked();
    assert_eq!(wait_for(3), 2, "끊기면 묻지 않는다");
    std::fs::remove_dir_all(&dir).ok();
}

/// OWE-706: 설치 감지에서 빠진 프로바이더는 계정이 있어도 상태바 알약을 그리지 않는다.
#[gpui::test]
fn status_bar_hides_pills_of_not_installed_providers(cx: &mut TestAppContext) {
    use krill_proto::usage::{AccountInfo, Snapshot};
    let account = |provider: ProviderKind, id: &str| AccountInfo {
        id: id.into(),
        provider,
        label: id.into(),
        email: None,
        profile_dir: format!("/tmp/{id}"),
        active: true,
        host_default: false,
        stale: false,
        usage: Snapshot::default(),
    };
    let (shell, handle) = open(cx);
    cx.update(|cx| {
        cx.set_global(krill_app_core::accounts::installed::Installed(Some(vec![
            ProviderKind::Claude,
        ])));
    });
    shell.update(cx, |s, cx| {
        std::sync::Arc::make_mut(&mut s.accounts_snapshot).accounts = vec![
            account(ProviderKind::Claude, "claude-a"),
            account(ProviderKind::Codex, "codex-a"),
        ];
        cx.notify();
    });
    cx.run_until_parked();
    let vcx = &mut VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("status-provider-pill-claude").is_some());
    assert!(vcx.debug_bounds("status-provider-pill-codex").is_none());
}

/// MK-156: 로컬 HTTP 테스트 서버에서 새 버전을 스테이징하면 플로팅 `UpdateCard`와 상태바 배지가 표시되고,
/// `Esc`·`[-]` 축소 버튼·상태바 배지 클릭으로 접기·펼치기가 토글되며, `[재시작하여 업데이트]` 클릭 시 relauncher가 기동된다.
#[gpui::test]
fn update_card_and_status_bar_badge_toggle_collapse_and_expand(cx: &mut TestAppContext) {
    use krill_app_core::updater::{CheckStatus, UpdateState, stage_update_for_bundle};
    use std::fs;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt as _;
    use std::process::Command;

    let tmp = std::env::temp_dir().join(format!("mk156-update-card-{}", std::process::id()));
    fs::remove_dir_all(&tmp).ok();
    let state = tmp.join("state");
    fs::create_dir_all(&state).unwrap();

    let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let script = repo_root.join("packaging/macos/ed25519_manifest.py");
    let key_file = tmp.join("release.ed25519.key");
    let keygen = Command::new("/usr/bin/python3")
        .arg(&script)
        .args(["keygen", "--key-file"])
        .arg(&key_file)
        .output()
        .unwrap();
    assert!(keygen.status.success());
    let pub_hex = String::from_utf8(keygen.stdout).unwrap().trim().to_owned();

    let make_bundle = |bundle: &std::path::Path, ver: &str| {
        let macos = bundle.join("Contents/MacOS");
        fs::create_dir_all(&macos).unwrap();
        fs::write(
            bundle.join("Contents/Info.plist"),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>dev.krill.app</string>
<key>CFBundleExecutable</key><string>krill-app</string>
<key>CFBundleShortVersionString</key><string>{ver}</string>
</dict></plist>"#
            ),
        )
        .unwrap();
        let exe = macos.join("krill-app");
        fs::write(&exe, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            Command::new("/usr/bin/codesign")
                .args(["--force", "-s", "-"])
                .arg(&exe)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("/usr/bin/codesign")
                .args(["--force", "-s", "-"])
                .arg(bundle)
                .status()
                .unwrap()
                .success()
        );
    };

    let app = tmp.join("Krill.app");
    make_bundle(&app, "0.1.1");
    let v2_bundle = tmp.join("v2/Krill.app");
    make_bundle(&v2_bundle, "0.2.0");
    let zip_path = tmp.join("Krill-0.2.0.zip");
    assert!(
        Command::new("/usr/bin/ditto")
            .args(["-c", "-k", "--keepParent"])
            .arg(&v2_bundle)
            .arg(&zip_path)
            .status()
            .unwrap()
            .success()
    );
    let zip_bytes = fs::read(&zip_path).unwrap();
    let zip_sha = krill_app_core::updater::ed25519::sha256_hex(&zip_bytes);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let manifest_url = format!("{base_url}/latest.json");
    let zip_url = format!("{base_url}/Krill-0.2.0.zip");
    let manifest_file = tmp.join("latest.json");
    assert!(
        Command::new("/usr/bin/python3")
            .arg(&script)
            .args([
                "sign",
                "--key-file",
                &key_file.to_string_lossy(),
                "--version",
                "0.2.0",
                "--url",
                &zip_url,
                "--sha256",
                &zip_sha,
                "--output",
                &manifest_file.to_string_lossy(),
            ])
            .status()
            .unwrap()
            .success()
    );
    let manifest_bytes = fs::read(&manifest_file).unwrap();
    fs::write(
        state.join(krill_app_core::updater::CONFIG_FILE),
        format!("url = \"{manifest_url}\"\npublic_key = \"{pub_hex}\"\n"),
    )
    .unwrap();

    let server = std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let path = req
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/");
            let body: &[u8] = match path {
                "/latest.json" => &manifest_bytes,
                "/Krill-0.2.0.zip" => &zip_bytes,
                "/stop" => break,
                _ => b"not found",
            };
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(header.as_bytes()).ok();
            stream.write_all(body).ok();
        }
    });

    let mut staged = stage_update_for_bundle(Some(&manifest_url), &app, &state)
        .unwrap()
        .expect("staged from local HTTP server");
    // GitHub 릴리스 URL일 때 릴리스 노트 버튼도 함께 검증한다.
    staged.manifest_url =
        "https://github.com/craftowen/krill/releases/latest/download/latest.json".to_owned();

    let (shell, handle) = open(cx);
    cx.update(|cx| {
        cx.set_global(UpdateState {
            status: CheckStatus::Ready(staged.clone()),
            staged: Some(staged),
            card_collapsed: false,
            ..Default::default()
        });
    });
    shell.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();

    let vcx = &mut VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("update-card").is_some());
    assert!(vcx.debug_bounds("update-card-minimize").is_some());
    assert!(vcx.debug_bounds("update-card-restart").is_some());
    assert!(vcx.debug_bounds("update-card-release-notes").is_some());
    assert!(vcx.debug_bounds("status-update-ready").is_some());

    // Esc 키로 플로팅 카드를 상태바 배지로 축소할 수 있어야 한다(MK-156).
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("update-card").is_none(),
        "Escape key collapses floating card to status bar"
    );
    assert!(vcx.debug_bounds("status-update-ready").is_some());

    // 상태바 배지를 클릭하면 다시 펼쳐진다.
    let badge = vcx.debug_bounds("status-update-ready").unwrap();
    vcx.simulate_click(badge.center(), gpui::Modifiers::default());
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("update-card").is_some(),
        "status bar badge re-expands floating card"
    );

    // [-] 축소 버튼 클릭 시 상태바 배지로 접힌다.
    let minimize = vcx.debug_bounds("update-card-minimize").unwrap();
    vcx.simulate_click(minimize.center(), gpui::Modifiers::default());
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("update-card").is_none(),
        "minimize button collapses floating card"
    );
    assert!(
        vcx.debug_bounds("status-update-ready").is_some(),
        "status bar badge remains visible when card is collapsed"
    );

    // 다시 펼친 뒤 [재시작하여 업데이트] 클릭 시 relauncher가 준비·기동된다.
    let badge = vcx.debug_bounds("status-update-ready").unwrap();
    vcx.simulate_click(badge.center(), gpui::Modifiers::default());
    vcx.run_until_parked();
    let restart = vcx.debug_bounds("update-card-restart").unwrap();
    vcx.simulate_click(restart.center(), gpui::Modifiers::default());
    vcx.run_until_parked();
    assert!(
        state.join("update/relauncher").is_file(),
        "clicking restart button stages and spawns detached relauncher"
    );

    krill_app_core::updater::fetch_bytes(&format!("{base_url}/stop"), 64).ok();
    server.join().ok();
    fs::remove_dir_all(&tmp).ok();
}

/// OWE-788: 상태바 우측 항목은 아이콘 중심으로 축약되어 그려지고, 마우스 오버 시 전체 이름·상세 툴팁이 노출되며 클릭 동작을 유지한다.
#[gpui::test]
fn status_bar_right_items_render_compact_icons_and_show_hover_tooltips(cx: &mut TestAppContext) {
    use krill_app_core::updater::{CheckStatus, StagedUpdate, UpdateState};
    use krill_proto::doctor::{Check, Fix, FixKind, Level, Status as DoctorStatus};
    use std::path::PathBuf;

    let (shell, handle) = open(cx);
    shell.update(cx, |shell, _| {
        // 사용자의 실제 orchestration 실행 수가 빈 상태 툴팁 fixture에 섞이지 않게 한다.
        shell.path = Some(super::super::tests::state_path("status-tooltips"));
        shell.orch_snapshot = Arc::default();
    });
    cx.update(|cx| {
        krill_app_core::onboarding::store_snapshot(
            cx,
            vec![Check {
                id: "git.identity".to_owned(),
                level: Level::Required,
                status: DoctorStatus::Fail,
                summary: "user.name 미설정".to_owned(),
                detail: String::new(),
                fix: Fix {
                    kind: FixKind::None,
                    value: String::new(),
                },
            }],
        );

        let staged = StagedUpdate {
            from_version: "0.1.0".to_owned(),
            to_version: "0.2.0".to_owned(),
            manifest_url: "http://127.0.0.1/latest.json".to_owned(),
            state_dir: PathBuf::from("/tmp/krill-state"),
            app_bundle: PathBuf::from("/tmp/Krill.app"),
            relaunched: false,
        };
        cx.set_global(UpdateState {
            status: CheckStatus::Ready(staged.clone()),
            staged: Some(staged),
            card_collapsed: true,
            ..Default::default()
        });
    });
    shell.update(cx, |s, cx| {
        // Keep tooltip counts deterministic without reading or writing a state directory.
        s.orch_poll = None;
        s.orch_snapshot = Arc::default();
        s.recording = krill_app_core::recording::Status::Unavailable;
        s.link = Link::Up;
        s.ssh_hosts.clear();
        if let Some(pane) = s.layout.focused() {
            s.layout.set_session(pane, SessionId(1));
        }
        cx.notify();
    });
    cx.run_until_parked();

    let vcx = &mut VisualTestContext::from_window(handle, cx);

    // 아이콘 전용·점 전용 항목은 텍스트 라벨 없이 좁은 폭(≤ 32px)으로 축약되어야 한다.
    // 0이거나 정상인 카운터는 그리지 않는다.
    for hidden in [
        "status-daemon",
        "status-needs-you",
        "status-ports-menu",
        "status-ssh-switcher",
    ] {
        assert!(
            vcx.debug_bounds(hidden).is_none(),
            "{hidden} must hide at zero"
        );
    }
    vcx.update(|_, cx| {
        shell.update(cx, |s, cx| {
            s.link = Link::Connecting;
            cx.notify();
        });
    });
    vcx.run_until_parked();

    for icon_only_id in [
        "status-recording-warning",
        "status-daemon",
        "float-terminal",
        "dashboard-popout",
        "agent-history-toggle",
        "resources-toggle",
    ] {
        let b = vcx
            .debug_bounds(icon_only_id)
            .unwrap_or_else(|| panic!("missing {icon_only_id}"));
        assert!(
            b.size.width <= gpui::px(32.),
            "{icon_only_id} should be compact icon/dot, got width {:?}",
            b.size.width
        );
    }
    assert!(vcx.debug_bounds("status-sessions").is_some());

    let orch_full = text::ORCH_MENU_BTN.format(&[("runs", "0"), ("tasks", "0")]);
    let checks_warn = krill_app_core::i18n::catalog::onboarding::STATUS_CHECKS_WARN.get();
    let update_badge = krill_app_core::i18n::catalog::updater_relaunch::STATUS_READY_BADGE
        .format(&[("version", "0.2.0")]);

    let expected_tooltips = [
        (
            "status-recording-warning",
            krill_app_core::i18n::catalog::recording::WARNING
                .get()
                .to_owned(),
        ),
        (
            "status-checks-warning",
            format!("{checks_warn}: user.name 미설정"),
        ),
        ("status-update-ready", update_badge),
        ("status-daemon", text::DAEMON_CONNECTING.get().to_owned()),
        ("status-usage", counts(0, 0)),
        (
            "status-orchestration-menu",
            format!("{} — {orch_full}", text::ORCH_MENU_TITLE.get()),
        ),
        (
            "float-terminal",
            format!("{} — {}", text::FLOAT_BUTTON.get(), text::FLOAT_LABEL.get()),
        ),
        (
            "dashboard-popout",
            format!(
                "{} — {}",
                text::DASHBOARD.get(),
                text::DASHBOARD_LABEL.get()
            ),
        ),
        (
            "agent-history-toggle",
            krill_app_core::i18n::catalog::agent_history::TITLE
                .get()
                .to_owned(),
        ),
        (
            "resources-toggle",
            krill_app_core::i18n::catalog::resources::TITLE
                .get()
                .to_owned(),
        ),
    ];

    for (selector, expected_text) in expected_tooltips {
        let bounds = vcx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing selector {selector}"));
        vcx.simulate_mouse_move(bounds.center(), None, gpui::Modifiers::default());
        vcx.executor().advance_clock(Duration::from_millis(600));
        vcx.run_until_parked();
        let tip_sel: &'static str = Box::leak(format!("tooltip:{selector}").into_boxed_str());
        let text_sel: &'static str =
            Box::leak(format!("tooltip-text:{selector}:{expected_text}").into_boxed_str());
        assert!(
            vcx.debug_bounds(tip_sel).is_some(),
            "hovering {selector} must show its tooltip"
        );
        assert!(
            vcx.debug_bounds(text_sel).is_some(),
            "tooltip for {selector} must render '{expected_text}'"
        );
    }

    // 업데이트 배지 클릭 시 업데이트 카드가 펼쳐지고, 리소스 아이콘 클릭 시 리소스 팝오버가 열린다.
    let update_bounds = vcx.debug_bounds("status-update-ready").unwrap();
    vcx.simulate_click(update_bounds.center(), gpui::Modifiers::default());
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("update-card").is_some(),
        "clicking status-update-ready expands update card"
    );

    let resources_bounds = vcx.debug_bounds("resources-toggle").unwrap();
    vcx.simulate_click(resources_bounds.center(), gpui::Modifiers::default());
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("resources-popover").is_some(),
        "clicking resources-toggle opens resources popover"
    );
}

/// OWE-851: 상태바 메뉴가 열려 있는 동안은 다른 버튼의 호버 툴팁을 숨겨 팝오버 글자를 가리지 않는다.
#[gpui::test]
fn status_menu_open_hides_sibling_tooltips(cx: &mut TestAppContext) {
    let (shell, handle) = open(cx);
    cx.run_until_parked();
    let vcx = &mut VisualTestContext::from_window(handle, cx);
    let orch = vcx
        .debug_bounds("status-orchestration-menu")
        .expect("orchestration menu button");
    vcx.simulate_click(orch.center(), gpui::Modifiers::default());
    vcx.run_until_parked();
    assert_eq!(vcx.read(|cx| shell.read(cx).status_menus_open), 1);
    let refresh = vcx
        .debug_bounds("status-usage-refresh")
        .expect("refresh button");
    vcx.simulate_mouse_move(refresh.center(), None, gpui::Modifiers::default());
    vcx.executor().advance_clock(Duration::from_millis(600));
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("tooltip:status-usage-refresh").is_none(),
        "open menu must hide sibling tooltips"
    );
    // 메뉴를 닫으면(Esc) 툴팁이 다시 나온다.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert_eq!(vcx.read(|cx| shell.read(cx).status_menus_open), 0);
    vcx.simulate_mouse_move(refresh.center(), None, gpui::Modifiers::default());
    vcx.executor().advance_clock(Duration::from_millis(600));
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("tooltip:status-usage-refresh").is_some(),
        "closed menu must restore tooltips"
    );
}

/// OWE-857: SSH 메뉴 하단 버튼은 설정 목적에 맞는 라벨을 쓴다.
#[test]
fn settings_shortcut_labels_match_their_admin_tabs() {
    assert_eq!(text::OPEN_SSH_SETTINGS.get(), "SSH 호스트 설정…");
    assert_ne!(
        text::OPEN_SSH_SETTINGS.get(),
        text::OPEN_ADMIN_ACCOUNTS.get()
    );
}

#[gpui::test]
fn status_bar_hides_unconfigured_opencode_host_default_and_shows_managed_opencode(
    cx: &mut TestAppContext,
) {
    use krill_proto::usage::{AccountInfo, Snapshot};
    let (shell, handle) = open(cx);
    cx.update(|cx| {
        cx.set_global(krill_app_core::accounts::installed::Installed(Some(vec![
            ProviderKind::Claude,
            ProviderKind::OpenCode,
        ])));
    });
    shell.update(cx, |s, cx| {
        std::sync::Arc::make_mut(&mut s.accounts_snapshot).accounts = vec![
            AccountInfo {
                id: "claude:default".into(),
                provider: ProviderKind::Claude,
                label: "Default".into(),
                email: None,
                profile_dir: "/tmp/claude".into(),
                active: true,
                host_default: true,
                stale: false,
                usage: Snapshot::default(),
            },
            AccountInfo {
                id: "opencode:default".into(),
                provider: ProviderKind::OpenCode,
                label: "Default".into(),
                email: None,
                profile_dir: "/tmp/opencode".into(),
                active: true,
                host_default: true,
                stale: false,
                usage: Snapshot::default(),
            },
        ];
        cx.notify();
    });
    cx.run_until_parked();
    let vcx = &mut VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("status-provider-pill-claude").is_some());
    assert!(
        vcx.debug_bounds("status-provider-pill-opencode").is_none(),
        "unconfigured host-default OpenCode pill without usage should stay hidden"
    );

    shell.update(cx, |s, cx| {
        std::sync::Arc::make_mut(&mut s.accounts_snapshot).accounts[1].host_default = false;
        cx.notify();
    });
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("status-provider-pill-opencode").is_some(),
        "managed OpenCode profile should show its status bar pill"
    );
}

#[gpui::test]
fn status_usage_refresh_sets_loading_and_schedules_followup_polls(cx: &mut TestAppContext) {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (main, handle) = open(cx);
    let dir = std::env::temp_dir().join(format!("mk-usage-refresh-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("krilld.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    std::thread::spawn(move || {
        let server_hello = krill_proto::ipc::ServerHello {
            proto_min: krill_proto::ipc::PROTO_MIN,
            proto_max: krill_proto::ipc::PROTO_MAX,
            features: krill_proto::ipc::FEATURES & !krill_proto::daemon::FEAT_HOLDER_WATCH,
            build: krill_proto::build_id().to_owned(),
            instance_id: 1,
        }
        .encode()
        .unwrap();
        let reply = krill_proto::usage::UsageReply::Accounts(
            krill_proto::usage::AccountsSnapshot::default(),
        )
        .encode()
        .unwrap();
        for mut stream in listener.incoming().flatten() {
            stream.write_all(&server_hello).ok();
            krill_proto::ipc::read_frame(&mut stream).ok();
            if let Ok(Some(_)) = krill_proto::ipc::read_frame(&mut stream) {
                stream.write_all(&reply).ok();
                counter.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    let paths = krill_proto::daemon::Paths {
        socket,
        holder: dir.join("krill-holder"),
        krilld: dir.join("krilld"),
    };
    main.update(cx, |s, cx| {
        s.paths = Some(paths);
        s.link = Link::Up;
        cx.notify();
    });
    cx.run_until_parked();

    let vcx = &mut VisualTestContext::from_window(handle, cx);
    let refresh = vcx
        .debug_bounds("status-usage-refresh")
        .expect("refresh button");
    vcx.simulate_click(refresh.center(), gpui::Modifiers::default());
    assert!(
        vcx.read(|cx| main.read(cx).usage_refresh.is_some()),
        "manual refresh immediately enters loading state"
    );

    vcx.executor().advance_clock(Duration::from_millis(800));
    vcx.run_until_parked();
    vcx.executor().advance_clock(Duration::from_millis(1200));
    vcx.run_until_parked();

    for _ in 0..100 {
        if hits.load(Ordering::SeqCst) >= 3 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        hits.load(Ordering::SeqCst) >= 3,
        "manual refresh issues immediate + follow-up ListAccounts probes, got {}",
        hits.load(Ordering::SeqCst)
    );
    assert!(
        !vcx.read(|cx| main.read(cx).usage_refresh.is_some()),
        "loading state clears after follow-up polls complete"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn expanded_usage_keeps_both_windows_and_never_invents_zero() {
    use krill_proto::usage::{Snapshot, Window};
    let usage = Snapshot {
        five_hour: Some(Window {
            percent: 23,
            resets_at: None,
        }),
        seven_day: Some(Window {
            percent: 76,
            resets_at: None,
        }),
    };
    let snap = krill_proto::usage::AccountsSnapshot::default();
    let account = usage_account(ProviderKind::Claude, usage);
    assert_eq!(
        expanded_account_usage(&status_windows(&snap, &account), 1000),
        "5h 23% · 7d 76%"
    );
    let empty = usage_account(ProviderKind::Claude, Snapshot::default());
    assert_eq!(
        expanded_account_usage(&status_windows(&snap, &empty), 1000),
        "—"
    );
    let expired = Window {
        percent: 99,
        resets_at: Some("900".into()),
    };
    let label = status_window_label(Some(&expired), 1000);
    assert!(!label.contains("99%"));
    assert!(!label.contains("0%"));
    assert!(expanded_usage_fits(px(1800.), px(16.), 4));
    assert!(!expanded_usage_fits(px(1000.), px(16.), 4));
    assert!(!expanded_usage_fits(px(1800.), px(24.), 4));
    assert!(expanded_usage_fits(px(1000.), px(16.), 1));
}

#[gpui::test]
fn status_bar_switches_provider_windows_when_resized(cx: &mut TestAppContext) {
    use krill_proto::usage::{AccountInfo, Snapshot, Window};
    let (shell, handle) = open(cx);
    shell.update(cx, |s, cx| {
        std::sync::Arc::make_mut(&mut s.accounts_snapshot).accounts = ProviderKind::ALL
            .into_iter()
            .map(|provider| AccountInfo {
                id: provider.as_str().into(),
                provider,
                label: provider.display_name().into(),
                email: None,
                profile_dir: "/tmp/provider-layout".into(),
                active: true,
                host_default: false,
                stale: false,
                usage: Snapshot {
                    five_hour: Some(Window {
                        percent: 23,
                        resets_at: Some(
                            (krill_app_core::accounts::display::now() + 12_600).to_string(),
                        ),
                    }),
                    seven_day: Some(Window {
                        percent: 76,
                        resets_at: Some(
                            (krill_app_core::accounts::display::now() + 432_000).to_string(),
                        ),
                    }),
                },
            })
            .collect();
        cx.notify();
    });
    cx.run_until_parked();
    let vcx = &mut VisualTestContext::from_window(handle, cx);
    for (width, mode) in [(1800., "expanded"), (1000., "compact"), (1800., "expanded")] {
        vcx.simulate_resize(gpui::size(px(width), px(900.)));
        vcx.run_until_parked();
        let selectors = if mode == "expanded" {
            [
                "status-provider-expanded-claude",
                "status-provider-expanded-codex",
                "status-provider-expanded-agy",
                "status-provider-expanded-opencode",
            ]
        } else {
            [
                "status-provider-compact-claude",
                "status-provider-compact-codex",
                "status-provider-compact-agy",
                "status-provider-compact-opencode",
            ]
        };
        for selector in selectors {
            assert!(vcx.debug_bounds(selector).is_some(), "missing {selector}");
        }
        let left = vcx.debug_bounds("status-bar-left").unwrap();
        let right = vcx.debug_bounds("status-bar-right").unwrap();
        assert!(
            left.right() <= right.left(),
            "usage overlaps status actions at {width}px"
        );
    }
}

#[test]
fn status_usage_is_percent_and_live_compact_duration_in_both_languages() {
    use krill_proto::usage::{Snapshot, Window};
    let now = 1_800_000_000;
    let usage = Snapshot {
        five_hour: Some(Window {
            percent: 0,
            resets_at: Some((now + 5460).to_string()),
        }),
        seven_day: Some(Window {
            percent: 92,
            resets_at: Some((now + 154_800).to_string()),
        }),
    };
    let snap = krill_proto::usage::AccountsSnapshot::default();
    let account = usage_account(ProviderKind::Codex, usage.clone());
    let windows = status_windows(&snap, &account);
    // Formatting is deliberately independent of the app's selected language.
    assert_eq!(
        expanded_account_usage(&windows, now),
        "5h 0% 1h 31m · 7d 92% 1d 19h"
    );
    assert_eq!(
        expanded_account_usage(&windows, now + 60),
        "5h 0% 1h 30m · 7d 92% 1d 18h"
    );
    // 5시간 사용량은 분까지, 주간 사용량은 남은 시간까지 표기한다.
    assert_eq!(
        status_window_parts(usage.seven_day.as_ref(), now),
        (Some(92), Some("1d 19h".to_owned()))
    );
    assert_eq!(
        status_window_parts(usage.five_hour.as_ref(), now),
        (Some(0), Some("1h 31m".to_owned()))
    );
    assert_eq!(status_window_parts(None, now), (None, None));
    assert_eq!(status_window_label(None, now), "—");
    for (secs, expected) in [
        (0, "0m"),
        (59, "0m"),
        (60, "1m"),
        (3600, "1h"),
        (86400, "1d"),
    ] {
        assert_eq!(status_reset_duration(secs), expected);
    }
}

/// 하단바 B안: 추가 한도는 경고 수준이면서 보이는 두 기간보다 높을 때만 덧붙인다.
#[test]
fn status_hot_meter_shows_only_a_higher_warning_pool() {
    use krill_proto::usage::{
        AccountInfo, AccountMeters, AccountsSnapshot, Snapshot, UsageMeter, Window,
    };
    let now = 1_800_000_000;
    let win = |percent| Window {
        percent,
        resets_at: Some((now + 3600).to_string()),
    };
    let account = AccountInfo {
        id: "agy".into(),
        provider: ProviderKind::Antigravity,
        label: "Antigravity".into(),
        email: None,
        profile_dir: "/tmp/hot-meter".into(),
        active: true,
        host_default: false,
        stale: false,
        usage: Snapshot {
            five_hour: Some(win(0)),
            seven_day: Some(win(76)),
        },
    };
    let meter = |label: &str, percent| UsageMeter {
        key: label.to_lowercase(),
        label: label.into(),
        window: Some(win(percent)),
        value: None,
    };
    let mut snap = AccountsSnapshot::default();
    snap.details.accounts.push(AccountMeters {
        account_id: "agy".into(),
        plan: None,
        meters: vec![meter("Gemini", 100), meter("Flash", 50)],
    });
    assert_eq!(
        status_hot_meter(&snap, &account, now),
        Some(("Gemini".to_owned(), 100))
    );
    snap.details.accounts[0].meters = vec![meter("Gemini", 70)];
    assert_eq!(status_hot_meter(&snap, &account, now), None);
}

fn usage_account(provider: ProviderKind, usage: krill_proto::usage::Snapshot) -> AccountInfo {
    AccountInfo {
        id: provider.as_str().into(),
        provider,
        label: provider.display_name().into(),
        email: None,
        profile_dir: "/tmp/status-windows".into(),
        active: true,
        host_default: false,
        stale: false,
        usage,
    }
}

/// Orca처럼 보고된 기간만 그린다: Codex Pro의 주간 단독 한도는 빈 5시간 칸 없이 주간만.
#[test]
fn status_windows_show_only_reported_limits_per_provider() {
    use krill_proto::usage::{AccountMeters, AccountsSnapshot, Snapshot, UsageMeter, Window};
    let win = |percent| Window {
        percent,
        resets_at: None,
    };
    let labels = |windows: &[StatusWindow<'_>]| {
        windows
            .iter()
            .map(|w| (w.label.clone(), w.window.percent))
            .collect::<Vec<_>>()
    };
    let mut snap = AccountsSnapshot::default();
    let weekly_only = usage_account(
        ProviderKind::Codex,
        Snapshot {
            five_hour: None,
            seven_day: Some(win(31)),
        },
    );
    let windows = status_windows(&snap, &weekly_only);
    assert_eq!(labels(&windows), [("7d".to_owned(), 31)]);
    assert_eq!(expanded_account_usage(&windows, 1000), "7d 31%");

    let meter = |label: &str, percent| UsageMeter {
        key: label.into(),
        label: label.into(),
        window: Some(win(percent)),
        value: None,
    };
    // OpenCode Go: 5시간·주간이 없을 때만 월간을 보인다.
    let opencode = usage_account(ProviderKind::OpenCode, Snapshot::default());
    snap.details.accounts.push(AccountMeters {
        account_id: opencode.id.clone(),
        plan: None,
        meters: vec![meter("30d", 40)],
    });
    assert_eq!(
        labels(&status_windows(&snap, &opencode)),
        [("30d".to_owned(), 40)]
    );
    snap.details.accounts[0].meters = vec![meter("30d", 40), meter("7d", 12)];
    assert_eq!(
        labels(&status_windows(&snap, &opencode)),
        [("7d".to_owned(), 12)]
    );
    // 기간 이름이 없는 모델 풀만 있으면 가장 높은 풀 하나를 보이고, hot meter로 겹쳐 붙이지 않는다.
    snap.details.accounts[0].meters = vec![meter("Gemini · 7d", 90), meter("Flash · 7d", 20)];
    assert_eq!(
        labels(&status_windows(&snap, &opencode)),
        [("Gemini · 7d".to_owned(), 90)]
    );
    assert_eq!(status_hot_meter(&snap, &opencode, 1000), None);
}

/// 값이 없을 때 Orca처럼 불러오는 중·조회 불가·실패를 구분하고, 실패 뒤 남은 값에는 경고를 붙인다.
#[test]
fn status_pill_state_follows_orca_failure_rules() {
    use krill_app_core::i18n::catalog::settings as settings_text;
    assert_eq!(
        pill_state(Some(AccountStatus::Ok), true, false),
        PillState::Usage { warn: false }
    );
    assert_eq!(
        pill_state(Some(AccountStatus::Error), true, true),
        PillState::Usage { warn: true }
    );
    assert_eq!(
        pill_state(Some(AccountStatus::NeedsLogin), true, false),
        PillState::Usage { warn: true }
    );
    assert_eq!(
        pill_state(Some(AccountStatus::RateLimited), true, false),
        PillState::Usage { warn: false }
    );
    assert_eq!(
        pill_state(Some(AccountStatus::Error), false, true),
        PillState::Loading
    );
    assert_eq!(pill_state(None, false, false), PillState::Unavailable);
    for status in [
        AccountStatus::Unknown,
        AccountStatus::Stale,
        AccountStatus::Ok,
    ] {
        assert_eq!(
            pill_state(Some(status), false, false),
            PillState::Unavailable
        );
    }
    assert_eq!(
        pill_state(Some(AccountStatus::Error), false, false),
        PillState::Failed(settings_text::ACCOUNT_STATUS_ERROR)
    );
    assert_eq!(
        pill_state(Some(AccountStatus::NeedsLogin), false, false),
        PillState::Failed(settings_text::ACCOUNT_LOGIN_REQUIRED)
    );
    assert_eq!(
        pill_state(Some(AccountStatus::RateLimited), false, false),
        PillState::Failed(settings_text::ACCOUNT_STATUS_LIMITED)
    );
}

#[gpui::test]
fn dashboard_done_lane_orders_unread_top_and_clicked_cards_move_to_bottom(cx: &mut TestAppContext) {
    #[derive(Clone)]
    struct DynamicLocal(Arc<std::sync::Mutex<sidebar::Snapshot>>);
    impl sidebar::Source for DynamicLocal {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(self.0.lock().unwrap().clone())
        }
    }

    let (main, main_window) = open(cx);
    let source = DynamicLocal(Arc::new(std::sync::Mutex::new(sidebar::Snapshot {
        sessions: vec![
            sidebar::Session {
                id: SessionId(1),
                status: AgentStatus {
                    agent: "claude".into(),
                    state: AgentState::Done,
                    since_unix_ns: 100,
                    title: Some("done-older".into()),
                    ..AgentStatus::UNKNOWN
                },
                worktree: Some("/repo/one".into()),
                cwd: Some("/repo/one".into()),
                account: None,
            },
            sidebar::Session {
                id: SessionId(2),
                status: AgentStatus {
                    agent: "codex".into(),
                    state: AgentState::Done,
                    since_unix_ns: 300,
                    title: Some("done-newest".into()),
                    ..AgentStatus::UNKNOWN
                },
                worktree: Some("/repo/two".into()),
                cwd: Some("/repo/two".into()),
                account: None,
            },
            sidebar::Session {
                id: SessionId(3),
                status: AgentStatus {
                    agent: "gemini".into(),
                    state: AgentState::Done,
                    since_unix_ns: 200,
                    title: Some("done-mid".into()),
                    ..AgentStatus::UNKNOWN
                },
                worktree: Some("/repo/three".into()),
                cwd: Some("/repo/three".into()),
                account: None,
            },
        ],
        trees: std::collections::BTreeMap::new(),
    })));
    cx.update(|cx| {
        main.update(cx, |shell, cx| {
            let pane_a = shell.layout.active_tab().focused;
            shell.layout.set_session(pane_a, SessionId(1));
            shell.sidebar.update(cx, |s, cx| {
                s.connect_source(Arc::new(source.clone()), cx);
            });
            shell.dashboard(cx);
        });
    });
    cx.run_until_parked();

    let done_lane_ids = |cx: &mut TestAppContext| -> Vec<(SessionId, bool, Option<u64>)> {
        main.read_with(cx, |shell, cx| {
            let dash = shell.dashboard.as_ref().unwrap().read(cx);
            dash.lanes[2]
                .iter()
                .map(|&idx| {
                    let card = &dash.cards[idx];
                    (card.session.id, card.unread, card.read_order)
                })
                .collect()
        })
    };

    // 1. 초기 상태: 세 완료 카드 모두 안 읽음(unread = true)이며 최신 완료순(2 -> 3 -> 1)으로 상단에 정렬된다.
    assert_eq!(
        done_lane_ids(cx),
        vec![
            (SessionId(2), true, None),
            (SessionId(3), true, None),
            (SessionId(1), true, None),
        ]
    );

    let mut visual = VisualTestContext::from_window(main_window, cx);
    let y2 = visual.debug_bounds("dashboard-session-2").unwrap().origin.y;
    let y3 = visual.debug_bounds("dashboard-session-3").unwrap().origin.y;
    let y1 = visual.debug_bounds("dashboard-session-1").unwrap().origin.y;
    assert!(
        y2 < y3 && y3 < y1,
        "안 읽은 완료 카드들이 최신순으로 위에서 아래로 배치된다"
    );

    // 2. 맨 위의 완료 카드(Session 2)를 클릭하면 즉시 읽음 처리되어 완료 레인 맨 아래로 내려간다.
    let card_2 = visual.debug_bounds("dashboard-session-2").unwrap();
    visual.simulate_click(card_2.center(), gpui::Modifiers::default());
    cx.run_until_parked();

    // 대시보드를 다시 열어 확인하면 안 읽은 카드(3, 1)가 상단에, 방금 클릭한 카드(2)가 하단에 위치한다.
    cx.update(|cx| main.update(cx, super::super::Shell::dashboard));
    cx.run_until_parked();
    assert_eq!(
        done_lane_ids(cx),
        vec![
            (SessionId(3), true, None),
            (SessionId(1), true, None),
            (SessionId(2), false, Some(1)),
        ]
    );
    let mut visual = VisualTestContext::from_window(main_window, cx);
    let y3 = visual.debug_bounds("dashboard-session-3").unwrap().origin.y;
    let y1 = visual.debug_bounds("dashboard-session-1").unwrap().origin.y;
    let y2 = visual.debug_bounds("dashboard-session-2").unwrap().origin.y;
    assert!(
        y3 < y1 && y1 < y2,
        "클릭한 완료 카드는 안 읽은 카드들 아래(하단)로 내려간다"
    );

    // 3. 이어서 상단의 Session 3을 클릭하면 Session 1(안 읽음)이 맨 위, 읽은 카드들은 읽은 순서(2 -> 3)대로 하단에 쌓인다.
    let card_3 = visual.debug_bounds("dashboard-session-3").unwrap();
    visual.simulate_click(card_3.center(), gpui::Modifiers::default());
    cx.run_until_parked();

    cx.update(|cx| main.update(cx, super::super::Shell::dashboard));
    cx.run_until_parked();
    assert_eq!(
        done_lane_ids(cx),
        vec![
            (SessionId(1), true, None),
            (SessionId(2), false, Some(1)),
            (SessionId(3), false, Some(2)),
        ]
    );

    // 4. 이미 읽은 Session 2가 다시 작업(Working) 후 새로운 시각에 완료(Done)되면 다시 안 읽음 상태가 되어 최상단으로 올라온다.
    {
        let mut snap = source.0.lock().unwrap();
        snap.sessions[1].status.state = AgentState::Working;
        snap.sessions[1].status.since_unix_ns = 400;
    }
    cx.executor().advance_clock(Duration::from_millis(501));
    cx.run_until_parked();
    {
        let mut snap = source.0.lock().unwrap();
        snap.sessions[1].status.state = AgentState::Done;
        snap.sessions[1].status.since_unix_ns = 500;
    }
    cx.executor().advance_clock(Duration::from_millis(501));
    cx.run_until_parked();

    assert_eq!(
        done_lane_ids(cx),
        vec![
            (SessionId(2), true, None),
            (SessionId(1), true, None),
            (SessionId(3), false, Some(2)),
        ]
    );
}

#[gpui::test]
fn status_bar_provider_visibility_toggle_hides_and_restores_pill(cx: &mut TestAppContext) {
    use krill_proto::usage::{AccountInfo, Snapshot, Window};
    let (shell, handle) = open(cx);
    shell.update(cx, |s, cx| {
        // Keep the seeded daemon snapshot when Config changes request a refresh.
        s.link = Link::Up;
        s.paths = Some(krill_proto::daemon::Paths {
            socket: std::env::temp_dir()
                .join(format!("provider-toggle-{}.sock", std::process::id())),
            holder: "/unused/provider-toggle-holder".into(),
            krilld: "/unused/provider-toggle-daemon".into(),
        });
        cx.set_global(krill_app_core::accounts::installed::Installed(Some(vec![
            ProviderKind::Claude,
            ProviderKind::OpenCode,
        ])));
        std::sync::Arc::make_mut(&mut s.accounts_snapshot).accounts =
            [ProviderKind::Claude, ProviderKind::OpenCode]
                .into_iter()
                .map(|provider| AccountInfo {
                    id: provider.as_str().into(),
                    provider,
                    label: provider.display_name().into(),
                    email: None,
                    profile_dir: "/tmp/provider-toggle".into(),
                    active: true,
                    host_default: false,
                    stale: false,
                    usage: Snapshot {
                        five_hour: Some(Window {
                            percent: 12,
                            resets_at: Some(
                                (krill_app_core::accounts::display::now() + 5400).to_string(),
                            ),
                        }),
                        seven_day: Some(Window {
                            percent: 34,
                            resets_at: Some(
                                (krill_app_core::accounts::display::now() + 172_800).to_string(),
                            ),
                        }),
                    },
                })
                .collect();
        cx.notify();
    });
    cx.run_until_parked();
    let vcx = &mut VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("status-provider-pill-claude").is_some());
    assert!(vcx.debug_bounds("status-provider-pill-opencode").is_some());

    // OpenCode pill 메뉴에서 하단바 표시 끄기
    let oc_pill = vcx.debug_bounds("status-provider-pill-opencode").unwrap();
    vcx.simulate_click(oc_pill.center(), gpui::Modifiers::default());
    vcx.run_until_parked();
    let toggle = vcx
        .debug_bounds("status-provider-toggle-bar-opencode")
        .unwrap();
    vcx.simulate_click(toggle.center(), gpui::Modifiers::default());
    vcx.run_until_parked();

    assert!(vcx.debug_bounds("status-provider-pill-claude").is_some());
    assert!(vcx.debug_bounds("status-provider-pill-opencode").is_none());

    // 상태바 우클릭 메뉴에서 다시 켜기
    let bar = vcx.debug_bounds("status-bar").unwrap();
    vcx.simulate_mouse_down(
        bar.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::default(),
    );
    vcx.simulate_mouse_up(
        bar.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::default(),
    );
    vcx.run_until_parked();
    let restore = vcx
        .debug_bounds("status-bar-menu-provider-opencode")
        .unwrap();
    vcx.simulate_click(restore.center(), gpui::Modifiers::default());
    vcx.run_until_parked();
    assert!(
        vcx.read(|cx| krill_app_core::settings::status_provider_visible(
            ProviderKind::OpenCode,
            cx
        ))
    );
    assert!(vcx.debug_bounds("status-provider-pill-opencode").is_some());
}

#[gpui::test]
fn open_floating_registers_remote_target_and_distinguishes_hosts(cx: &mut TestAppContext) {
    use krill_app_core::hosts::HostId;
    use std::path::PathBuf;

    cx.update(gpui_component::init);
    cx.update(super::super::bind_keys);
    let remote_a = HostId::Remote("box-a".into());
    let remote_b = HostId::Remote("box-b".into());
    let target_a =
        krill_app_core::hosts::HostTarget::remote("box-a", PathBuf::from("/tmp/box-a.sock"));
    let target_b =
        krill_app_core::hosts::HostTarget::remote("box-b", PathBuf::from("/tmp/box-b.sock"));

    cx.update(|cx| {
        super::open_floating(
            SessionId(1),
            Some(target_a.clone()),
            krill_proto::theme::DEFAULT,
            cx,
        )
        .unwrap();
    });
    cx.run_until_parked();

    let floating = cx
        .update(|cx| super::existing::<super::Floating>(cx))
        .expect("floating window must open");
    cx.update(|cx| {
        floating
            .read_with(cx, |f, cx| {
                let shell = f.shell.read(cx);
                let pane = shell.layout.focused().unwrap();
                assert_eq!(shell.layout.host(pane), &remote_a);
                assert_eq!(shell.layout.session(pane), Some(SessionId(1)));
                assert!(
                    shell.host_targets.contains_key(&remote_a),
                    "remote target must be registered in floating shell host_targets"
                );
            })
            .unwrap();
    });

    // Floating same numeric SessionId(1) on a different remote host must switch host & target.
    cx.update(|cx| {
        super::open_floating(
            SessionId(1),
            Some(target_b.clone()),
            krill_proto::theme::DEFAULT,
            cx,
        )
        .unwrap();
    });
    cx.run_until_parked();
    cx.update(|cx| {
        floating
            .read_with(cx, |f, cx| {
                let shell = f.shell.read(cx);
                let pane = shell.layout.focused().unwrap();
                assert_eq!(shell.layout.host(pane), &remote_b);
                assert_eq!(shell.layout.session(pane), Some(SessionId(1)));
                assert!(shell.host_targets.contains_key(&remote_b));
                assert!(!shell.host_targets.contains_key(&remote_a));
            })
            .unwrap();
    });
}

#[gpui::test]
fn provider_remote_tab_uses_inert_local_ghost_without_interactive_ids(cx: &mut TestAppContext) {
    use krill_app_core::hosts::HostId;
    use krill_proto::usage::{AccountInfo, AccountsSnapshot, Snapshot, Window};
    let (shell, handle) = open(cx);
    let make_acc = |id: &str, active: bool| AccountInfo {
        id: id.into(),
        provider: ProviderKind::Claude,
        label: id.into(),
        email: None,
        profile_dir: format!("/tmp/{id}"),
        active,
        host_default: false,
        stale: false,
        usage: Snapshot {
            five_hour: Some(Window {
                percent: 25,
                resets_at: None,
            }),
            seven_day: Some(Window {
                percent: 40,
                resets_at: None,
            }),
        },
    };
    shell.update(cx, |s, cx| {
        s.link = Link::Up;
        cx.set_global(krill_app_core::accounts::installed::Installed(Some(vec![
            ProviderKind::Claude,
        ])));
        std::sync::Arc::make_mut(&mut s.accounts_snapshot).accounts =
            vec![make_acc("local-a", true), make_acc("local-b", false)];
        let remote_snap = AccountsSnapshot {
            accounts: vec![make_acc("remote-a", true)],
            ..AccountsSnapshot::default()
        };
        s.remote_accounts.insert(
            HostId::Remote("studio".into()),
            std::sync::Arc::new(remote_snap),
        );
        s.host_statuses.push((
            krill_app_core::hosts::RemoteHostSpec {
                id: "studio".into(),
                label: "Mac Studio".into(),
                address: "owen@studio.local".into(),
                port: None,
                identity_file: None,
                remote_socket: None,
            },
            krill_app_core::hosts::HostStatus::Connected,
        ));
        cx.notify();
    });
    cx.run_until_parked();
    let vcx = &mut VisualTestContext::from_window(handle, cx);
    let pill = vcx.debug_bounds("status-provider-pill-claude").unwrap();
    vcx.simulate_click(pill.center(), gpui::Modifiers::default());
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("status-provider-account-claude-local-a")
            .is_some(),
        "local account card must be present on Local tab"
    );
    let remote_tab_btn = vcx.debug_bounds("status-provider-tab-remote").unwrap();
    vcx.simulate_click(remote_tab_btn.center(), gpui::Modifiers::default());
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("status-provider-account-claude-local-a")
            .is_none(),
        "UI-25: live local interactive account cards must not be prepainted when Remote tab is active"
    );
    assert!(
        vcx.debug_bounds("status-provider-local-scroll").is_none(),
        "UI-25: live local scroll viewport must not be prepainted when Remote tab is active"
    );
}

/// SHELL-9: Floating popout windows hide tab close buttons, close only the floating window on
/// `CloseTab` / `request_close_tab` / `CloseWindow`, and never close the live daemon session.
#[gpui::test]
fn floating_window_close_tab_and_close_window_detach_without_closing_session(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        crate::app_host::init(cx);
    });

    let open_floating_window = |cx: &mut TestAppContext, sid: SessionId| {
        let handle = cx.add_window(|window, cx| {
            let shell = cx.new(|cx| {
                let mut s = Shell::new(None, cx);
                s.role = WindowRole::Floating;
                let pane = s.layout.focused().unwrap();
                s.layout.set_session(pane, sid);
                s
            });
            let focus = shell.read(cx).focus_handle().clone();
            window.focus(&focus, cx);
            Floating { shell }
        });
        let shell = handle.read_with(cx, |f, _| f.shell.clone()).unwrap();
        cx.run_until_parked();
        (handle, shell)
    };

    // 1. Tab close button is hidden and Shift+Cmd+W (`CloseTab`) closes floating window cleanly.
    let (handle1, shell1) = open_floating_window(cx, SessionId(9101));
    let any1: gpui::AnyWindowHandle = handle1.into();
    {
        let vcx = &mut VisualTestContext::from_window(any1, cx);
        assert!(
            vcx.debug_bounds("close-tab-0").is_none(),
            "floating window must hide tab close button"
        );
        vcx.dispatch_action(super::super::CloseTab);
        vcx.run_until_parked();
    }
    assert!(
        cx.update(|cx| !cx.windows().contains(&any1)),
        "CloseTab must remove the floating window"
    );
    shell1.read_with(cx, |s, _| {
        assert!(
            s.closed_sessions.is_empty(),
            "closing floating window via CloseTab must not terminate live daemon sessions"
        );
    });

    // 2. Direct `request_close_tab` / `do_close_tab` closes floating window without touching session.
    let (handle2, shell2) = open_floating_window(cx, SessionId(9102));
    let any2: gpui::AnyWindowHandle = handle2.into();
    shell2.update(cx, |s, cx| s.request_close_tab(0, cx));
    cx.run_until_parked();
    assert!(
        cx.update(|cx| !cx.windows().contains(&any2)),
        "request_close_tab on Floating shell must remove the floating window"
    );
    shell2.read_with(cx, |s, _| {
        assert!(s.closed_sessions.is_empty());
        assert_eq!(s.layout.tabs().len(), 1);
    });

    // 3. `File -> Close Window` (`app_host::CloseWindow`) closes the active floating window.
    let (handle3, shell3) = open_floating_window(cx, SessionId(9103));
    let any3: gpui::AnyWindowHandle = handle3.into();
    {
        let vcx = &mut VisualTestContext::from_window(any3, cx);
        vcx.update_window(any3, |_, window, _| window.activate_window())
            .unwrap();
        vcx.dispatch_action(crate::app_host::CloseWindow);
        vcx.run_until_parked();
    }
    assert!(
        cx.update(|cx| !cx.windows().contains(&any3)),
        "CloseWindow action must close the active Floating window"
    );
    shell3.read_with(cx, |s, _| {
        assert!(s.closed_sessions.is_empty());
    });
}

/// TERM-UI-8: `open_floating` reuse and `sync_floating_host_targets` replace stale remote
/// `HostTarget`s after an SSH reconnect instead of keeping the old socket frozen.
#[gpui::test]
fn floating_window_refreshes_stale_remote_host_target_on_reuse_and_reconnect(
    cx: &mut TestAppContext,
) {
    let (_main, _main_window) = open(cx);
    let dir = std::env::temp_dir().join(format!("term-ui-8-float-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let host = krill_app_core::hosts::HostId::Remote("studio".into());
    let old_target = krill_app_core::hosts::HostTarget::remote("studio", dir.join("old.sock"));
    let new_target = krill_app_core::hosts::HostTarget::remote("studio", dir.join("new.sock"));
    let newer_target = krill_app_core::hosts::HostTarget::remote("studio", dir.join("newer.sock"));

    // 1. Open floating window on remote session with old_target.
    cx.update(|cx| {
        let theme = ui::terminal_theme(cx);
        open_floating(SessionId(515), Some(old_target.clone()), theme, cx).unwrap();
    });
    cx.run_until_parked();
    let floating = cx.read(|cx| existing::<Floating>(cx).unwrap());
    let child = floating.update(cx, |f, _, _| f.shell.clone()).unwrap();
    child.read_with(cx, |s, _| {
        assert_eq!(s.host_targets.get(&host), Some(&old_target));
    });

    // 2. Re-invoking open_floating for the SAME (host, session) with a refreshed HostTarget
    //    must replace the stale remote HostTarget.
    cx.update(|cx| {
        let theme = ui::terminal_theme(cx);
        open_floating(SessionId(515), Some(new_target.clone()), theme, cx).unwrap();
    });
    cx.run_until_parked();
    child.read_with(cx, |s, _| {
        assert_eq!(
            s.host_targets.get(&host),
            Some(&new_target),
            "open_floating reuse must adopt refreshed remote HostTarget for same (host, session)"
        );
    });

    // 3. Main window reconnect propagates refreshed HostTarget to open Floating window.
    let mut targets = std::collections::HashMap::new();
    targets.insert(host.clone(), newer_target.clone());
    cx.update(|cx| {
        sync_floating_host_targets(&targets, cx);
    });
    cx.run_until_parked();
    child.read_with(cx, |s, _| {
        assert_eq!(
            s.host_targets.get(&host),
            Some(&newer_target),
            "sync_floating_host_targets must update open Floating window on remote reconnect"
        );
    });
    std::fs::remove_dir_all(&dir).ok();
}
