use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{ClipboardItem, EntityInputHandler as _, Modifiers, TestAppContext, px};
use krill_app_core::layout::Axis;
use krill_proto::SessionId;
use krill_proto::ipc;
use krill_proto::screen::{
    Cell, CursorShape, CursorStyle, HistoryRequest, HistoryRows, Msg as _, Op, Revision, Seq,
    encode_update,
};

use super::tests::{layout_of, open, pick_overflow, state_path};
use super::{CURSOR_BLINK, Context, Shell};

#[cfg(target_os = "macos")]
#[derive(Default)]
struct WorkTraceCollector {
    events: Mutex<Vec<(String, u64)>>,
}

#[cfg(target_os = "macos")]
struct WorkTraceVisitor {
    operation: Option<String>,
    elapsed_us: Option<u64>,
}

#[cfg(target_os = "macos")]
impl tracing::field::Visit for WorkTraceVisitor {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "operation" {
            self.operation = Some(value.to_owned());
        }
    }

    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        if field.name() == "elapsed_us" {
            self.elapsed_us = Some(value);
        }
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "operation" && self.operation.is_none() {
            self.operation = Some(format!("{value:?}").trim_matches('"').to_owned());
        }
    }
}

#[cfg(target_os = "macos")]
impl tracing::Subscriber for WorkTraceCollector {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.target() == "krill_ui_work"
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        if event.metadata().target() != "krill_ui_work" {
            return;
        }
        let mut visitor = WorkTraceVisitor {
            operation: None,
            elapsed_us: None,
        };
        event.record(&mut visitor);
        if let (Some(op), Some(us)) = (visitor.operation, visitor.elapsed_us)
            && let Ok(mut events) = self.events.lock()
        {
            events.push((op, us));
        }
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

fn text_cells(text: &str) -> Vec<Cell> {
    text.chars()
        .map(|ch| Cell {
            ch,
            ..Cell::default()
        })
        .collect()
}

fn send_frame(
    shell: &mut Shell,
    pane: krill_app_core::layout::PaneId,
    bytes: &[u8],
    cx: &mut Context<Shell>,
) {
    let parsed = ipc::read_frame(&mut &bytes[..]).ok().flatten();
    assert!(parsed.is_some(), "encoded frame must decode");
    if let Some((kind, body)) = parsed {
        assert!(shell.on_frame(pane, kind, &body, cx));
    }
}

fn pane_view_renders(shell: &Shell, pane: krill_app_core::layout::PaneId, cx: &gpui::App) -> usize {
    shell
        .pane_views
        .get(&pane)
        .map_or(0, |view| view.read(cx).renders)
}

#[gpui::test]
fn render_counters_and_work_trace_record_terminal_updates(cx: &mut TestAppContext) {
    const UPDATES: u64 = 10;
    let (view, cx) = open(cx, state_path("render-boundary-counters"));
    let (ours, _theirs) = UnixStream::pair().unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, SessionId(701), ours, cx);
            s.layout.set_session(pane, SessionId(701));
            let init = encode_update(
                Revision(1),
                Seq(0),
                vec![
                    Op::Reset {
                        cols: 80,
                        lines: 24,
                    },
                    Op::Title("stable-title".into()),
                    Op::Line {
                        line: 0,
                        cells: text_cells("boot"),
                    },
                ],
            )
            .unwrap();
            send_frame(s, pane, &init[0], cx);
        });
    });
    cx.run_until_parked();

    let (shell_before, pane_before, pane_view_before) = cx.update(|_, cx| {
        let s = view.read(cx);
        (
            s.renders,
            s.pane_renders.get(&pane).copied().unwrap_or(0),
            pane_view_renders(s, pane, cx),
        )
    });
    assert!(shell_before > 0, "initial draw must count Shell::render");
    assert!(
        pane_before > 0,
        "initial draw must count terminal pane render"
    );
    assert_eq!(pane_view_before, pane_before);

    #[cfg(target_os = "macos")]
    let collector = Arc::new(WorkTraceCollector::default());
    #[cfg(target_os = "macos")]
    let _guard = tracing::subscriber::set_default(Arc::clone(&collector));

    for step in 1..=UPDATES {
        let update = encode_update(
            Revision(1 + step),
            Seq(step),
            vec![Op::Line {
                line: 0,
                cells: text_cells(&format!("line output tick {step:02}")),
            }],
        )
        .unwrap();
        cx.update(|_, cx| {
            view.update(cx, |s, cx| {
                send_frame(s, pane, &update[0], cx);
            });
        });
        cx.run_until_parked();
    }

    let (shell_after, pane_after, pane_view_after) = cx.update(|_, cx| {
        let s = view.read(cx);
        (
            s.renders,
            s.pane_renders.get(&pane).copied().unwrap_or(0),
            pane_view_renders(s, pane, cx),
        )
    });
    let shell_delta = shell_after - shell_before;
    let pane_delta = pane_after - pane_before;
    let pane_view_delta = pane_view_after - pane_view_before;
    assert_eq!(pane_delta, usize::try_from(UPDATES).unwrap());
    assert_eq!(pane_view_delta, usize::try_from(UPDATES).unwrap());

    #[cfg(target_os = "macos")]
    {
        let events = collector.events.lock().unwrap();
        let shell_samples: Vec<u64> = events
            .iter()
            .filter(|(op, _)| op == "shell.render")
            .map(|(_, us)| *us)
            .collect();
        let refresh_samples: Vec<u64> = events
            .iter()
            .filter(|(op, _)| op == "pane.refresh")
            .map(|(_, us)| *us)
            .collect();
        let paint_samples: Vec<u64> = events
            .iter()
            .filter(|(op, _)| op == "terminal.paint")
            .map(|(_, us)| *us)
            .collect();
        assert_eq!(shell_samples.len(), shell_delta);
        assert_eq!(refresh_samples.len(), usize::try_from(UPDATES).unwrap());
        assert!(!paint_samples.is_empty());
        let sum = |xs: &[u64]| xs.iter().sum::<u64>();
        println!(
            "render boundary ({UPDATES} UPDATEs): shell_renders=+{shell_delta} pane_renders=+{pane_delta} pane_view=+{pane_view_delta} shell.render_total_us={} pane.refresh_total_us={} terminal.paint_total_us={} (paint_n={})",
            sum(&shell_samples),
            sum(&refresh_samples),
            sum(&paint_samples),
            paint_samples.len(),
        );
    }
}

/// 렌더 중 새로 만든 패인 뷰도 오른쪽 패널만 다시 그린 프레임을 거친 뒤 알림을 받는다.
/// gpui는 렌더 중 만든 캐시 뷰를 그 뷰의 접근 목록에 넣지 못해, 그런 프레임 뒤에는 새 패인으로
/// 가는 알림(터미널 출력·hover·셸 알림)이 무시됐다.
#[gpui::test]
fn new_pane_view_takes_notifications_after_a_panel_only_frame(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("render-boundary-new-pane-tracked"));
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.change(true, cx, krill_app_core::layout::Layout::new_tab);
        });
    });
    cx.run_until_parked();
    let pane = layout_of(&view, cx).active_tab().focused;
    assert!(cx.update(|_, cx| pane_view_renders(view.read(cx), pane, cx)) > 0);
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.right_panel_view.update(cx, |_, cx| cx.notify());
        });
    });
    cx.run_until_parked();
    let before = cx.update(|_, cx| pane_view_renders(view.read(cx), pane, cx));
    cx.update(|_, cx| view.update(cx, |s, cx| s.notify_pane(pane, cx)));
    cx.run_until_parked();
    let after = cx.update(|_, cx| pane_view_renders(view.read(cx), pane, cx));
    assert!(
        after > before,
        "new pane view ignored notify_pane: {before} -> {after}"
    );
}

#[gpui::test]
fn terminal_update_isolates_siblings_and_chrome_while_shell_notify_rerenders_panes(
    cx: &mut TestAppContext,
) {
    const UPDATES: u64 = 10;
    let (view, cx) = open(cx, state_path("render-boundary-t4c-isolation"));
    let (ours_a, _theirs_a) = UnixStream::pair().unwrap();
    let (ours_b, _theirs_b) = UnixStream::pair().unwrap();
    let pane_a = layout_of(&view, cx).active_tab().focused;

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            if s.panel_collapsed {
                s.toggle_panel(cx);
            }
            s.attach_test(pane_a, SessionId(711), ours_a, cx);
            s.layout.set_session(pane_a, SessionId(711));
            s.change(true, cx, |l| {
                l.split(Axis::Horizontal);
            });
            let pane_b = s.layout.focused().unwrap();
            assert_ne!(pane_a, pane_b);
            s.attach_test(pane_b, SessionId(712), ours_b, cx);
            s.layout.set_session(pane_b, SessionId(712));
            let init_a = encode_update(
                Revision(1),
                Seq(0),
                vec![
                    Op::Reset {
                        cols: 40,
                        lines: 24,
                    },
                    Op::Title("pane-a".into()),
                    Op::Line {
                        line: 0,
                        cells: text_cells("a0"),
                    },
                ],
            )
            .unwrap();
            let init_b = encode_update(
                Revision(1),
                Seq(0),
                vec![
                    Op::Reset {
                        cols: 40,
                        lines: 24,
                    },
                    Op::Title("pane-b".into()),
                    Op::Line {
                        line: 0,
                        cells: text_cells("b0"),
                    },
                ],
            )
            .unwrap();
            send_frame(s, pane_a, &init_a[0], cx);
            send_frame(s, pane_b, &init_b[0], cx);
        });
    });
    cx.run_until_parked();

    let pane_b = layout_of(&view, cx).active_tab().focused;
    assert_ne!(pane_a, pane_b);

    let sidebar_notifies = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let _sidebar_obs = {
        let counter = Arc::clone(&sidebar_notifies);
        cx.update(|_, cx| {
            let sidebar = view.read(cx).sidebar.clone();
            cx.observe(&sidebar, move |_, _| {
                counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            })
        })
    };

    let (a_before, b_before, status_bar_before, right_panel_before) = cx.update(|_, cx| {
        let s = view.read(cx);
        (
            pane_view_renders(s, pane_a, cx),
            pane_view_renders(s, pane_b, cx),
            s.status_bar_view.read(cx).renders,
            s.right_panel_view.read(cx).renders,
        )
    });
    assert!(
        right_panel_before > 0,
        "right panel must be mounted and rendered before UPDATE loop"
    );

    // A': UPDATEs on focused pane_b re-render pane_b (+N) but NOT pane_a (+0),
    // status_bar (+0), right_panel (+0), or sidebar (+0).
    for step in 1..=UPDATES {
        let update = encode_update(
            Revision(1 + step),
            Seq(step),
            vec![Op::Line {
                line: 0,
                cells: text_cells(&format!("b tick {step:02}")),
            }],
        )
        .unwrap();
        cx.update(|_, cx| {
            view.update(cx, |s, cx| {
                send_frame(s, pane_b, &update[0], cx);
            });
        });
        cx.run_until_parked();
    }

    let (a_after, b_after, status_bar_after, right_panel_after) = cx.update(|_, cx| {
        let s = view.read(cx);
        (
            pane_view_renders(s, pane_a, cx),
            pane_view_renders(s, pane_b, cx),
            s.status_bar_view.read(cx).renders,
            s.right_panel_view.read(cx).renders,
        )
    });
    assert_eq!(b_after - b_before, usize::try_from(UPDATES).unwrap());
    assert_eq!(
        a_after - a_before,
        0,
        "sibling split pane must not re-render"
    );
    assert_eq!(
        status_bar_after - status_bar_before,
        0,
        "status bar must not re-render on stable-title terminal UPDATEs"
    );
    assert_eq!(
        right_panel_after - right_panel_before,
        0,
        "right panel must not re-render on stable-title terminal UPDATEs"
    );
    assert_eq!(
        sidebar_notifies.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "sidebar must receive 0 notifies on stable-title terminal UPDATEs"
    );

    // B' (title + status + right panel positive checks):
    // 1. Title change updates tab label.
    let title_update = encode_update(
        Revision(1 + UPDATES + 1),
        Seq(UPDATES + 1),
        vec![Op::Title("pane-b-renamed".into())],
    )
    .unwrap();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            send_frame(s, pane_b, &title_update[0], cx);
        });
    });
    cx.run_until_parked();
    let label_after_title = cx.update(|_, cx| view.read(cx).pane_label(pane_b, cx));
    assert_eq!(label_after_title, "pane-b-renamed");

    // 2. Daemon/link status change re-renders status bar.
    let status_before_link = cx.update(|_, cx| view.read(cx).status_bar_view.read(cx).renders);
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.set_link(super::Link::Up, cx);
        });
    });
    cx.run_until_parked();
    let status_after_link = cx.update(|_, cx| view.read(cx).status_bar_view.read(cx).renders);
    assert!(
        status_after_link > status_before_link,
        "status bar must re-render when daemon/session status changes"
    );

    // 3. RightPanelView positive test: notifying `diff` re-renders RightPanelView
    // while leaving cached terminal panes untouched (+0).
    let (rp_before_diff, a_before_diff, b_before_diff) = cx.update(|_, cx| {
        let s = view.read(cx);
        (
            s.right_panel_view.read(cx).renders,
            pane_view_renders(s, pane_a, cx),
            pane_view_renders(s, pane_b, cx),
        )
    });
    cx.update(|_, cx| {
        let diff = view.read(cx).diff.clone();
        diff.update(cx, |_, cx| cx.notify());
    });
    cx.run_until_parked();
    let (rp_after_diff, a_after_diff, b_after_diff) = cx.update(|_, cx| {
        let s = view.read(cx);
        (
            s.right_panel_view.read(cx).renders,
            pane_view_renders(s, pane_a, cx),
            pane_view_renders(s, pane_b, cx),
        )
    });
    assert!(
        rp_after_diff > rp_before_diff,
        "right panel must re-render when diff panel notifies"
    );
    assert_eq!(
        a_after_diff, a_before_diff,
        "diff notify must not re-render pane_a"
    );
    assert_eq!(
        b_after_diff, b_before_diff,
        "diff notify must not re-render pane_b"
    );

    // Structural freshness: Shell notify MUST re-render all mounted
    // PaneViews (+N) alongside chrome views so external inputs never go stale.
    let (shell_before, a_before, b_before, status_before, right_before) = cx.update(|_, cx| {
        let s = view.read(cx);
        (
            s.renders,
            pane_view_renders(s, pane_a, cx),
            pane_view_renders(s, pane_b, cx),
            s.status_bar_view.read(cx).renders,
            s.right_panel_view.read(cx).renders,
        )
    });
    for _ in 0..5 {
        cx.update(|_, cx| {
            view.update(cx, |_, cx| cx.notify());
        });
        cx.run_until_parked();
    }
    let (shell_after, a_after, b_after, status_after, right_after) = cx.update(|_, cx| {
        let s = view.read(cx);
        (
            s.renders,
            pane_view_renders(s, pane_a, cx),
            pane_view_renders(s, pane_b, cx),
            s.status_bar_view.read(cx).renders,
            s.right_panel_view.read(cx).renders,
        )
    });
    assert_eq!(shell_after - shell_before, 5);
    assert_eq!(
        a_after - a_before,
        5,
        "Shell notify must propagate to mounted pane_a"
    );
    assert_eq!(
        b_after - b_before,
        5,
        "Shell notify must propagate to mounted pane_b"
    );
    assert_eq!(
        status_after - status_before,
        5,
        "Shell notify must propagate to status_bar_view"
    );
    assert_eq!(
        right_after - right_before,
        5,
        "Shell notify must propagate to right_panel_view"
    );

    // B' (layout close): closing pane_b removes it from layout and prunes its PaneView.
    let closed_body = krill_proto::screen::Closed {
        seq: Seq(UPDATES + 2),
    };
    let closed_frame = ipc::encode_frame(
        krill_proto::screen::kind::CLOSED,
        &postcard::to_stdvec(&closed_body).unwrap(),
    )
    .unwrap();
    let (closed_kind, closed_payload) = ipc::read_frame(&mut &closed_frame[..]).unwrap().unwrap();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            assert!(!s.on_frame(pane_b, closed_kind, &closed_payload, cx));
        });
    });
    cx.run_until_parked();
    let remaining = layout_of(&view, cx).visible();
    assert_eq!(remaining, vec![pane_a]);
    let pruned = cx.update(|_, cx| !view.read(cx).pane_views.contains_key(&pane_b));
    assert!(pruned, "closed pane's PaneView must be pruned");
}

#[gpui::test]
fn pane_local_ime_selection_scroll_blink_and_hover_skip_chrome_views(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("render-boundary-pane-local"));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let (ours_a, _theirs_a) = UnixStream::pair().unwrap();
    let (ours_b, _theirs_b) = UnixStream::pair().unwrap();
    let pane_a = layout_of(&view, cx).active_tab().focused;

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            if s.panel_collapsed {
                s.toggle_panel(cx);
            }
            s.attach_test(pane_a, SessionId(721), ours_a, cx);
            s.layout.set_session(pane_a, SessionId(721));
            s.change(true, cx, |l| {
                l.split(Axis::Horizontal);
            });
            let pane_b = s.layout.focused().unwrap();
            s.attach_test(pane_b, SessionId(722), ours_b, cx);
            s.layout.set_session(pane_b, SessionId(722));
            let init_a = encode_update(
                Revision(1),
                Seq(0),
                vec![Op::Reset {
                    cols: 40,
                    lines: 10,
                }],
            )
            .unwrap();
            let init_b = encode_update(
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
                    Op::Line {
                        line: 0,
                        cells: text_cells("visit https://example.com today"),
                    },
                ],
            )
            .unwrap();
            send_frame(s, pane_a, &init_a[0], cx);
            send_frame(s, pane_b, &init_b[0], cx);
        });
    });
    cx.run_until_parked();

    let pane_b = layout_of(&view, cx).active_tab().focused;
    let snapshot = |cx: &mut gpui::VisualTestContext| {
        cx.update(|_, cx| {
            let s = view.read(cx);
            (
                pane_view_renders(s, pane_a, cx),
                pane_view_renders(s, pane_b, cx),
                s.status_bar_view.read(cx).renders,
                s.right_panel_view.read(cx).renders,
            )
        })
    };

    // 1. IME preedit mark
    let before = snapshot(cx);
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.replace_and_mark_text_in_range(None, "한", None, window, cx);
        });
    });
    cx.run_until_parked();
    let after = snapshot(cx);
    assert!(after.1 > before.1, "IME preedit must re-render target pane");
    assert_eq!(after.0, before.0, "IME must not re-render sibling pane");
    assert_eq!(after.2, before.2, "IME must not re-render status bar");
    assert_eq!(after.3, before.3, "IME must not re-render right panel");

    // 2. Selection begin/end + link hover
    let painted_b = cx.update(|_, cx| view.read(cx).live[&pane_b].painted.get());
    let link_pos = gpui::point(
        painted_b.0.origin.x + painted_b.1.width * 8.0,
        painted_b.0.origin.y + painted_b.1.height * 0.5,
    );
    let before = snapshot(cx);
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.select_begin(pane_b, link_pos, 2, Modifiers::default(), cx);
            s.select_end(pane_b, cx);
            s.update_path_hover(pane_b, link_pos, true, cx);
        });
    });
    cx.run_until_parked();
    let after = snapshot(cx);
    assert!(
        after.1 > before.1,
        "selection/hover must re-render target pane"
    );
    assert_eq!(
        after.0, before.0,
        "selection/hover must not re-render sibling pane"
    );
    assert_eq!(
        after.2, before.2,
        "selection/hover must not re-render status bar"
    );
    assert_eq!(
        after.3, before.3,
        "selection/hover must not re-render right panel"
    );

    // 3. Scroll path (`scroll_terminal` / `on_scroll` wheel) must isolate chrome & sibling pane.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            // Feed scrollback lines so scrolling moves offset.
            let scrollback = encode_update(
                Revision(2),
                Seq(1),
                vec![
                    Op::Scroll(5),
                    Op::Line {
                        line: 9,
                        cells: text_cells("scrolled-bottom"),
                    },
                ],
            )
            .unwrap();
            send_frame(s, pane_b, &scrollback[0], cx);
        });
    });
    cx.run_until_parked();
    let before = snapshot(cx);
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.scroll_terminal(3, cx);
            s.scroll_terminal(-2, cx);
        });
    });
    cx.run_until_parked();
    let after = snapshot(cx);
    assert!(
        after.1 > before.1,
        "scroll_terminal must re-render target pane"
    );
    assert_eq!(
        after.0, before.0,
        "scroll_terminal must not re-render sibling pane"
    );
    assert_eq!(
        after.2, before.2,
        "scroll_terminal must not re-render status bar"
    );
    assert_eq!(
        after.3, before.3,
        "scroll_terminal must not re-render right panel"
    );

    // 4. Cursor blink tick: sync each mock pane's screen dimensions to its fitted grid
    // so the 75ms fit-reclaim timer does not fire against the mock socket during the
    // 530ms clock advance.
    cx.executor().advance_clock(Duration::from_millis(100));
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let grid_a = s.live[&pane_a].pane.grid().unwrap_or((40, 10));
            let grid_b = s.live[&pane_b].pane.grid().unwrap_or((40, 10));
            let fit_a = encode_update(
                Revision(3),
                Seq(2),
                vec![Op::Reset {
                    cols: grid_a.0,
                    lines: grid_a.1,
                }],
            )
            .unwrap();
            let fit_b = encode_update(
                Revision(3),
                Seq(2),
                vec![
                    Op::Reset {
                        cols: grid_b.0,
                        lines: grid_b.1,
                    },
                    Op::CursorStyle(CursorStyle {
                        shape: CursorShape::Bar,
                        blink: true,
                    }),
                ],
            )
            .unwrap();
            send_frame(s, pane_a, &fit_a[0], cx);
            send_frame(s, pane_b, &fit_b[0], cx);
        });
    });
    cx.run_until_parked();

    let before = snapshot(cx);
    cx.executor().advance_clock(CURSOR_BLINK);
    cx.run_until_parked();
    let after = snapshot(cx);
    assert!(
        after.1 > before.1,
        "cursor blink must re-render focused pane"
    );
    assert_eq!(
        after.0, before.0,
        "cursor blink must not re-render sibling pane"
    );
    assert_eq!(
        after.2, before.2,
        "cursor blink must not re-render status bar"
    );
    assert_eq!(
        after.3, before.3,
        "cursor blink must not re-render right panel"
    );
}

/// Regression: transitioning a terminal pane to Hybrid Chat overlay must drop
/// its cached `PaneView` and fall back to `Shell::notify` on subsequent terminal
/// UPDATEs and `schedule_fit` ticks; switching back to Terminal restores isolation.
#[gpui::test]
fn chat_overlay_transition_wakes_shell_on_terminal_update_and_fit(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("render-boundary-chat-overlay"));
    let (ours, _theirs) = UnixStream::pair().unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, SessionId(731), ours, cx);
            s.layout.set_session(pane, SessionId(731));
            let init = encode_update(
                Revision(1),
                Seq(0),
                vec![
                    Op::Reset {
                        cols: 80,
                        lines: 24,
                    },
                    Op::Title("chat-pane".into()),
                    Op::Line {
                        line: 0,
                        cells: text_cells("initial"),
                    },
                ],
            )
            .unwrap();
            send_frame(s, pane, &init[0], cx);
        });
    });
    cx.run_until_parked();

    let cached_before = cx.update(|_, cx| {
        let s = view.read(cx);
        s.uses_cached_pane_view(pane, cx) && s.pane_views.contains_key(&pane)
    });
    assert!(
        cached_before,
        "terminal pane must start with cached PaneView"
    );

    // Switch to Hybrid Chat overlay.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.set_pane_chat_view(pane, true, cx);
        });
    });
    cx.run_until_parked();

    let uncached_in_chat = cx.update(|_, cx| {
        let s = view.read(cx);
        !s.uses_cached_pane_view(pane, cx) && !s.pane_views.contains_key(&pane)
    });
    assert!(
        uncached_in_chat,
        "chat overlay must evict stale PaneView so notifications wake Shell"
    );

    // Terminal UPDATE with unchanged title must wake Shell while in chat mode.
    let shell_before_update = cx.update(|_, cx| view.read(cx).renders);
    let update = encode_update(
        Revision(2),
        Seq(1),
        vec![Op::Line {
            line: 0,
            cells: text_cells("chat-mode-output"),
        }],
    )
    .unwrap();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            send_frame(s, pane, &update[0], cx);
        });
    });
    cx.run_until_parked();
    let shell_after_update = cx.update(|_, cx| view.read(cx).renders);
    assert!(
        shell_after_update > shell_before_update,
        "terminal UPDATE while in chat overlay must wake Shell"
    );

    // `schedule_fit` timer firing while in chat mode must also wake Shell.
    let shell_before_fit = cx.update(|_, cx| view.read(cx).renders);
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.schedule_fit(pane, (60, 18), cx);
        });
    });
    cx.executor().advance_clock(Duration::from_millis(80));
    cx.run_until_parked();
    let shell_after_fit = cx.update(|_, cx| view.read(cx).renders);
    assert!(
        shell_after_fit > shell_before_fit,
        "schedule_fit while in chat overlay must wake Shell"
    );

    // Switching back to Terminal restores cached PaneView isolation.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.set_pane_chat_view(pane, false, cx);
        });
    });
    cx.run_until_parked();
    let (cached_again, status_before) = cx.update(|_, cx| {
        let s = view.read(cx);
        (
            s.uses_cached_pane_view(pane, cx) && s.pane_views.contains_key(&pane),
            s.status_bar_view.read(cx).renders,
        )
    });
    assert!(cached_again, "returning to terminal must remount PaneView");

    let update2 = encode_update(
        Revision(3),
        Seq(2),
        vec![Op::Line {
            line: 0,
            cells: text_cells("back-in-terminal"),
        }],
    )
    .unwrap();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            send_frame(s, pane, &update2[0], cx);
        });
    });
    cx.run_until_parked();
    let status_after = cx.update(|_, cx| view.read(cx).status_bar_view.read(cx).renders);
    assert_eq!(
        status_after, status_before,
        "returning to terminal must restore StatusBarView cache isolation"
    );
}

/// Regression: changing `terminal_font_family` in `Config` must
/// re-render all mounted `PaneView`s (both focused and unfocused split panes)
/// in the same frame without any manual `PaneRenderKey` enumeration.
#[gpui::test]
fn terminal_font_family_change_rerenders_all_mounted_panes(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("render-boundary-font-family"));
    let (ours_a, _theirs_a) = UnixStream::pair().unwrap();
    let (ours_b, _theirs_b) = UnixStream::pair().unwrap();
    let pane_a = layout_of(&view, cx).active_tab().focused;

    let cfg_dir = state_path("render-boundary-font-family-cfg")
        .parent()
        .unwrap()
        .to_path_buf();
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("settings.toml"),
        "terminal_font_family = \"Menlo\"\n",
    )
    .unwrap();
    cx.update(|_, cx| krill_app_core::settings::init_at(Some(cfg_dir.clone()), cx));

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane_a, SessionId(735), ours_a, cx);
            s.layout.set_session(pane_a, SessionId(735));
            s.change(true, cx, |l| {
                l.split(Axis::Horizontal);
            });
            let pane_b = s.layout.focused().unwrap();
            s.attach_test(pane_b, SessionId(736), ours_b, cx);
            s.layout.set_session(pane_b, SessionId(736));
        });
    });
    cx.run_until_parked();

    let pane_b = layout_of(&view, cx).active_tab().focused;
    let (a_before, b_before) = cx.update(|_, cx| {
        let s = view.read(cx);
        (
            pane_view_renders(s, pane_a, cx),
            pane_view_renders(s, pane_b, cx),
        )
    });

    std::fs::write(
        cfg_dir.join("settings.toml"),
        "terminal_font_family = \"Courier\"\n",
    )
    .unwrap();
    cx.update(|_, cx| krill_app_core::settings::init_at(Some(cfg_dir.clone()), cx));
    cx.run_until_parked();

    let (a_after, b_after, active_family) = cx.update(|_, cx| {
        let s = view.read(cx);
        (
            pane_view_renders(s, pane_a, cx),
            pane_view_renders(s, pane_b, cx),
            krill_app_core::settings::terminal_font_family(cx),
        )
    });
    assert_eq!(active_family.as_ref(), "Courier");
    assert!(
        a_after > a_before,
        "unfocused split pane_a must re-render when terminal_font_family changes"
    );
    assert!(
        b_after > b_before,
        "focused split pane_b must re-render when terminal_font_family changes"
    );
    std::fs::remove_dir_all(cfg_dir).unwrap();
}

/// Regression: `StatusBarView` must NOT snapshot `screen_plain_text` during render;
/// after a stable-title UPDATE (with `StatusBarView` staying cached at +0 renders),
/// opening `status-orchestration-menu` and triggering Codex handoff must use the latest text.
#[gpui::test]
fn status_bar_handoff_reads_latest_screen_without_status_bar_rerender(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("render-boundary-handoff-fresh"));
    cx.simulate_resize(gpui::size(px(1600.), px(900.)));
    let (ours, _theirs) = UnixStream::pair().unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, SessionId(741), ours, cx);
            s.layout.set_session(pane, SessionId(741));
            let init = encode_update(
                Revision(1),
                Seq(0),
                vec![
                    Op::Reset {
                        cols: 80,
                        lines: 10,
                    },
                    Op::Title("handoff-tab".into()),
                    Op::Line {
                        line: 0,
                        cells: text_cells("stale-initial-output"),
                    },
                ],
            )
            .unwrap();
            send_frame(s, pane, &init[0], cx);
        });
    });
    cx.run_until_parked();

    let status_before = cx.update(|_, cx| view.read(cx).status_bar_view.read(cx).renders);
    let update = encode_update(
        Revision(2),
        Seq(1),
        vec![Op::Line {
            line: 0,
            cells: text_cells("fresh-latest-handoff-output"),
        }],
    )
    .unwrap();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            send_frame(s, pane, &update[0], cx);
        });
    });
    cx.run_until_parked();

    let status_after = cx.update(|_, cx| view.read(cx).status_bar_view.read(cx).renders);
    assert_eq!(
        status_after, status_before,
        "stable-title UPDATE must keep StatusBarView cached (+0)"
    );

    // Open status-orchestration-menu and activate the first enabled item (Hand off to Codex).
    // First `down` lands on index 0 (label header); second `down` skips disabled/separator to Codex.
    cx.write_to_clipboard(ClipboardItem::new_string("empty".into()));
    let menu_bounds = cx.debug_bounds("status-orchestration-menu").unwrap();
    cx.simulate_click(menu_bounds.center(), Modifiers::default());
    cx.run_until_parked();
    cx.simulate_keystrokes("down down enter");
    cx.run_until_parked();

    let clip = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default();
    assert!(
        clip.contains("fresh-latest-handoff-output"),
        "handoff clipboard must contain latest terminal output, got: {clip:?}"
    );
    assert!(
        !clip.contains("stale-initial-output"),
        "handoff clipboard must not contain stale cached output, got: {clip:?}"
    );
}

/// Regression: starting from an empty screen (e.g. cold -> restart -> linked),
/// the first terminal UPDATE with an unchanged title must enable "Copy last N lines"
/// in `toolbar_menu` because `can_copy` is evaluated lazily when the menu opens.
#[gpui::test]
fn toolbar_menu_copy_enabled_after_first_output_with_same_title(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("render-boundary-copy-lazy"));
    let (ours, mut theirs) = UnixStream::pair().unwrap();
    theirs
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, SessionId(742), ours, cx);
            s.layout.set_session(pane, SessionId(742));
            // Confirm screen starts empty before any Reset/Line frame.
            assert!(s.live[&pane].pane.screen().rows.is_empty());
        });
    });
    cx.run_until_parked();

    // First UPDATE populates rows without changing title.
    let init = encode_update(
        Revision(1),
        Seq(0),
        vec![
            Op::Reset { cols: 20, lines: 2 },
            Op::Line {
                line: 0,
                cells: text_cells("first-line"),
            },
        ],
    )
    .unwrap();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            send_frame(s, pane, &init[0], cx);
        });
    });
    cx.run_until_parked();

    // Trigger "Copy last N lines" through the toolbar overflow menu.
    cx.write_to_clipboard(ClipboardItem::new_string("before-copy".into()));
    pick_overflow(cx, "down down down down down enter");
    let (k, body) = ipc::read_frame(&mut theirs)
        .expect("copy context must be enabled and request HistoryRequest")
        .unwrap();
    let req = HistoryRequest::decode(k, &body).unwrap();
    let rows = HistoryRows {
        req: req.req,
        skip: 0,
        total: 0,
        pages: 0,
        rows: Vec::new(),
    };
    let frame = rows.encode().unwrap();
    let (k, body) = ipc::read_frame(&mut &frame[..]).unwrap().unwrap();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            assert!(s.on_frame(pane, k, &body, cx));
        });
    });
    let copied = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default();
    assert!(
        copied.contains("first-line"),
        "toolbar copy must copy the first output line, got: {copied:?}"
    );
}

/// Regression: in-render `cell_pixels` changes inside `Shell::render` must
/// schedule a post-draw `Shell` notify (`defer_notify`) so `observe_self` propagates
/// to cached child views (`StatusBarView`, `RightPanelView`, mounted `PaneView`s).
#[gpui::test]
fn in_render_cell_pixels_change_propagates_to_cached_views(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("render-boundary-in-render-notify"));
    let (ours, _theirs) = UnixStream::pair().unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            if s.panel_collapsed {
                s.toggle_panel(cx);
            }
            s.attach_test(pane, SessionId(743), ours, cx);
            s.layout.set_session(pane, SessionId(743));
        });
    });
    cx.run_until_parked();

    let (status_before, right_before, pane_before) = cx.update(|_, cx| {
        let s = view.read(cx);
        assert!(s.cell_pixels.is_some());
        (
            s.status_bar_view.read(cx).renders,
            s.right_panel_view.read(cx).renders,
            pane_view_renders(s, pane, cx),
        )
    });

    // Simulate a scale/metric change observed only inside `Shell::render` (without a
    // pre-draw `Shell::notify`), triggered by a pane-only notify.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.cell_pixels = Some(krill_proto::theme::CellSize {
                width: 1,
                height: 1,
            });
            s.notify_pane(pane, cx);
        });
    });
    cx.run_until_parked();

    let (status_after, right_after, pane_after) = cx.update(|_, cx| {
        let s = view.read(cx);
        (
            s.status_bar_view.read(cx).renders,
            s.right_panel_view.read(cx).renders,
            pane_view_renders(s, pane, cx),
        )
    });
    assert!(
        status_after > status_before,
        "in-render cell_pixels change must propagate to StatusBarView"
    );
    assert!(
        right_after > right_before,
        "in-render cell_pixels change must propagate to RightPanelView"
    );
    assert!(
        pane_after >= pane_before + 2,
        "in-render cell_pixels change must trigger a post-draw PaneView re-render"
    );
}

/// Regression: blurring `pane-rename-input` without pressing Enter
/// runs inside `DrawPhase::Focus`; `on_blur_deferred` must defer `Shell` notify so
/// `observe_self` re-renders `PaneView`, removing the input and displaying the new title.
#[gpui::test]
fn pane_rename_blur_clears_input_and_updates_pane_view_title(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("render-boundary-pane-rename-blur"));
    cx.update(|window, _| window.activate_window());
    let (ours_a, _theirs_a) = UnixStream::pair().unwrap();
    let (ours_b, _theirs_b) = UnixStream::pair().unwrap();
    let pane_a = layout_of(&view, cx).active_tab().focused;

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane_a, SessionId(751), ours_a, cx);
            s.layout.set_session(pane_a, SessionId(751));
            s.change(true, cx, |l| {
                l.split(Axis::Horizontal);
            });
            let pane_b = s.layout.focused().unwrap();
            s.attach_test(pane_b, SessionId(752), ours_b, cx);
            s.layout.set_session(pane_b, SessionId(752));
        });
    });
    cx.run_until_parked();

    let pane_b = layout_of(&view, cx).active_tab().focused;
    let title_selector: &'static str =
        Box::leak(format!("pane-title-{}", pane_b.get()).into_boxed_str());

    // Open inline pane rename and type a new title without pressing Enter.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.begin_pane_rename(pane_b, window, cx);
            if let Some(rename) = &s.pane_rename {
                rename
                    .input
                    .update(cx, |input, cx| input.set_value("API", window, cx));
            }
        });
    });
    cx.run_until_parked();

    assert!(
        cx.debug_bounds("pane-rename-input").is_some(),
        "pane-rename-input must be mounted inside PaneView before blur"
    );
    assert!(
        cx.debug_bounds(title_selector).is_none(),
        "pane-title badge must be hidden while pane-rename-input is active"
    );

    let pane_b_before = cx.update(|_, cx| pane_view_renders(view.read(cx), pane_b, cx));

    // Move focus elsewhere without pressing Enter (triggers `on_blur` in `DrawPhase::Focus`).
    let other_focus = cx.update(|_, cx| cx.focus_handle());
    cx.update(|window, cx| window.focus(&other_focus, cx));
    cx.run_until_parked();

    let (renaming, saved_title, pane_b_after) = cx.update(|_, cx| {
        let s = view.read(cx);
        (
            s.pane_rename.is_some(),
            s.layout.pane_title(pane_b).map(str::to_owned),
            pane_view_renders(s, pane_b, cx),
        )
    });
    assert!(!renaming, "pane_rename must clear on blur");
    assert_eq!(saved_title.as_deref(), Some("API"));
    assert!(
        pane_b_after > pane_b_before,
        "PaneView must re-render after DrawPhase::Focus blur commits rename"
    );
    assert!(
        cx.debug_bounds("pane-rename-input").is_none(),
        "stale pane-rename-input must not remain in PaneView after blur"
    );
    assert!(
        cx.debug_bounds(title_selector).is_some(),
        "new pane-title badge must appear in PaneView after blur"
    );
}

/// Regression: blurring `tab-rename-input` without pressing Enter
/// must propagate `Shell` notify past `DrawPhase::Focus` so the focused `PaneView`
/// re-renders out of `PaneFocusState::Retained` back to `PaneFocusState::Active`.
#[gpui::test]
fn tab_rename_blur_restores_focused_pane_focus_indicator(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("render-boundary-tab-rename-blur"));
    cx.update(|window, cx| {
        window.activate_window();
        let focus = view.read(cx).focus.clone();
        window.focus(&focus, cx);
    });
    let (ours, _theirs) = UnixStream::pair().unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane, SessionId(753), ours, cx);
            s.layout.set_session(pane, SessionId(753));
        });
    });
    cx.run_until_parked();

    let initial_state = cx.update(|window, cx| view.read(cx).pane_focus_state(pane, window, cx));
    assert_eq!(initial_state, super::pane_frame::PaneFocusState::Active);

    // Begin tab rename: `tab_rename` acts as a workspace focus blocker -> PaneView caches Retained.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.begin_tab_rename(0, window, cx);
        });
    });
    cx.run_until_parked();

    let (renaming, blocked_state, pane_before_blur) = cx.update(|window, cx| {
        let s = view.read(cx);
        (
            s.tab_rename.is_some(),
            s.pane_focus_state(pane, window, cx),
            pane_view_renders(s, pane, cx),
        )
    });
    assert!(renaming);
    assert_eq!(blocked_state, super::pane_frame::PaneFocusState::Retained);
    assert!(cx.debug_bounds("tab-rename-input").is_some());

    // Blur tab-rename-input by focusing workspace directly without pressing Enter.
    cx.update(|window, cx| {
        let focus = view.read(cx).focus.clone();
        window.focus(&focus, cx);
    });
    cx.run_until_parked();

    let (renaming_after, restored_state, pane_after_blur) = cx.update(|window, cx| {
        let s = view.read(cx);
        (
            s.tab_rename.is_some(),
            s.pane_focus_state(pane, window, cx),
            pane_view_renders(s, pane, cx),
        )
    });
    assert!(!renaming_after, "tab_rename must clear on blur");
    assert!(cx.debug_bounds("tab-rename-input").is_none());
    assert_eq!(
        restored_state,
        super::pane_frame::PaneFocusState::Active,
        "focused pane focus state must return to Active after tab rename blur"
    );
    assert!(
        pane_after_blur > pane_before_blur,
        "PaneView must re-render after tab rename blur to clear Retained focus visuals"
    );
}

/// Regression: blurring and re-focusing `Shell::focus` (runs in `DrawPhase::Focus`)
/// must propagate through `observe_self` to re-render mounted `PaneView`, `StatusBarView`,
/// and `RightPanelView`.
#[gpui::test]
fn shell_focus_and_blur_rerender_pane_status_bar_and_right_panel(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("render-boundary-focus-blur-chrome"));
    cx.update(|window, cx| {
        window.activate_window();
        let focus = view.read(cx).focus.clone();
        window.focus(&focus, cx);
    });
    let (ours, _theirs) = UnixStream::pair().unwrap();
    let pane = layout_of(&view, cx).active_tab().focused;

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            if s.panel_collapsed {
                s.toggle_panel(cx);
            }
            s.attach_test(pane, SessionId(754), ours, cx);
            s.layout.set_session(pane, SessionId(754));
        });
    });
    cx.run_until_parked();

    let counts = |cx: &mut gpui::VisualTestContext| {
        cx.update(|_, cx| {
            let s = view.read(cx);
            (
                pane_view_renders(s, pane, cx),
                s.status_bar_view.read(cx).renders,
                s.right_panel_view.read(cx).renders,
            )
        })
    };

    let before_blur = counts(cx);
    let external = cx.update(|_, cx| cx.focus_handle());
    cx.update(|window, cx| window.focus(&external, cx));
    cx.run_until_parked();
    let after_blur = counts(cx);
    assert!(
        after_blur.0 > before_blur.0,
        "Shell::focus blur must re-render PaneView"
    );
    assert!(
        after_blur.1 > before_blur.1,
        "Shell::focus blur must re-render StatusBarView"
    );
    assert!(
        after_blur.2 > before_blur.2,
        "Shell::focus blur must re-render RightPanelView"
    );

    cx.update(|window, cx| {
        let focus = view.read(cx).focus.clone();
        window.focus(&focus, cx);
    });
    cx.run_until_parked();
    let after_focus = counts(cx);
    assert!(
        after_focus.0 > after_blur.0,
        "Shell::focus focus must re-render PaneView"
    );
    assert!(
        after_focus.1 > after_blur.1,
        "Shell::focus focus must re-render StatusBarView"
    );
    assert!(
        after_focus.2 > after_blur.2,
        "Shell::focus focus must re-render RightPanelView"
    );
}

fn collect_non_test_rs_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if path.is_dir() {
            if name != "tests" {
                collect_non_test_rs_files(&path, out);
            }
        } else if path.extension().is_some_and(|e| e == "rs") && !name.contains("test") {
            out.push(path);
        }
    }
}

/// Strips comments and string literals while preserving newlines so line numbers match.
fn strip_comments_and_strings(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            let mut depth = 1usize;
            i += 2;
            while i < bytes.len() && depth > 0 {
                if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    if bytes[i] == b'\n' {
                        out.push(b'\n');
                    }
                    i += 1;
                }
            }
            continue;
        }
        if bytes[i] == b'r' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j] == b'#' {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'"' {
                let hashes = j - (i + 1);
                i = j + 1;
                while i < bytes.len() {
                    if bytes[i] == b'"' {
                        let mut k = 0;
                        while k < hashes && i + 1 + k < bytes.len() && bytes[i + 1 + k] == b'#' {
                            k += 1;
                        }
                        if k == hashes {
                            i += 1 + hashes;
                            break;
                        }
                    }
                    if bytes[i] == b'\n' {
                        out.push(b'\n');
                    }
                    i += 1;
                }
                continue;
            }
        }
        if bytes[i] == b'"' {
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    if bytes[i + 1] == b'\n' {
                        out.push(b'\n');
                    }
                    i += 2;
                    continue;
                }
                let b = bytes[i];
                i += 1;
                if b == b'\n' {
                    out.push(b'\n');
                }
                if b == b'"' {
                    break;
                }
            }
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn scan_direct_focus_listeners(rel_path: &str, src: &str) -> Vec<String> {
    let stripped = strip_comments_and_strings(src);
    let mut violations = Vec::new();
    let mut in_deferred_helper = false;
    let mut brace_depth = 0isize;
    for (idx, line) in stripped.lines().enumerate() {
        if line.contains("fn on_focus_deferred(") || line.contains("fn on_blur_deferred(") {
            in_deferred_helper = true;
            brace_depth = 0;
        }
        let opens = line.bytes().filter(|&b| b == b'{').count();
        let closes = line.bytes().filter(|&b| b == b'}').count();
        let allowed_here = in_deferred_helper && rel_path == "shell.rs";
        if !allowed_here {
            for pat in [".on_focus(", ".on_blur(", ".on_focus_in(", ".on_focus_out("] {
                if line.contains(pat) {
                    violations.push(format!(
                        "{rel_path}:{}: direct `{pat}` bypasses Shell::defer_notify in DrawPhase::Focus; use Shell::on_focus_deferred / Shell::on_blur_deferred",
                        idx + 1
                    ));
                }
            }
        }
        if in_deferred_helper {
            brace_depth += isize::try_from(opens).unwrap_or(0);
            brace_depth -= isize::try_from(closes).unwrap_or(0);
            if closes > 0 && brace_depth <= 0 {
                in_deferred_helper = false;
            }
        }
    }
    violations
}

/// Guardrail: prevents adding direct `.on_focus`/`.on_blur`/`.on_focus_in`/`.on_focus_out`
/// registrations in `krill-app-shell` non-test code outside `Shell::on_focus_deferred` /
/// `Shell::on_blur_deferred`.
#[test]
fn no_direct_focus_or_blur_listeners_outside_deferred_helpers() {
    let clean = r##"
        // cx.on_blur(&h, window, |_, _, cx| cx.notify());
        /* cx.on_focus(&h, window, |_, _, cx| cx.notify()); */
        let s = "cx.on_blur(&h, window, ...)";
        let r = r#"cx.on_focus_out(&h, window, ...)"#;
        Self::on_focus_deferred(&h, window, cx, |_, _, _| true);
        Self::on_blur_deferred(&h, window, cx, |_, _, _| true);
    "##;
    assert!(scan_direct_focus_listeners("other.rs", clean).is_empty());
    for bad in [
        "cx.on_focus(&h, window, |_, _, cx| cx.notify())",
        "cx.on_blur(&h, window, |_, _, cx| cx.notify())",
        "cx.on_focus_in(&h, window, |_, _, cx| cx.notify())",
        "cx.on_focus_out(&h, window, |_, _, cx| cx.notify())",
    ] {
        assert!(
            !scan_direct_focus_listeners("other.rs", bad).is_empty(),
            "scanner must reject `{bad}`"
        );
    }

    let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_non_test_rs_files(&src_dir, &mut files);
    files.sort();
    let mut violations = Vec::new();
    for file in files {
        let content = std::fs::read_to_string(&file).unwrap();
        let rel = file.strip_prefix(&src_dir).unwrap_or(&file);
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        violations.extend(scan_direct_focus_listeners(&rel_str, &content));
    }
    assert!(
        violations.is_empty(),
        "Direct focus/blur listener registrations found outside deferred helpers:\n{}",
        violations.join("\n")
    );
}

/// SHELL-7: Inline pane rename cancels on Escape (without committing on blur), respects IME
/// preedit on the first Escape, and is a no-op on file/chat/split-launcher panes.
#[gpui::test]
fn pane_rename_escape_cancels_respects_ime_and_rejects_non_terminal_panes(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("render-boundary-pane-rename-escape"));
    cx.update(|window, _| window.activate_window());
    let (ours_a, _theirs_a) = UnixStream::pair().unwrap();
    let (ours_b, _theirs_b) = UnixStream::pair().unwrap();
    let pane_a = layout_of(&view, cx).active_tab().focused;

    let pane_b = cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.attach_test(pane_a, SessionId(761), ours_a, cx);
            s.layout.set_session(pane_a, SessionId(761));
            s.change(true, cx, |l| {
                l.split(Axis::Horizontal);
            });
            let pane_b = s.layout.focused().unwrap();
            s.attach_test(pane_b, SessionId(762), ours_b, cx);
            s.layout.set_session(pane_b, SessionId(762));
            s.layout.set_pane_title(pane_b, Some("Orig"));
            pane_b
        })
    });
    cx.run_until_parked();

    // 1. Open inline pane rename, edit text, start IME preedit: first Escape must NOT cancel.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.begin_pane_rename(pane_b, window, cx);
            let rename = s.pane_rename.as_ref().expect("terminal pane opens rename");
            rename.input.update(cx, |input, cx| {
                input.set_value("Temp", window, cx);
                gpui::EntityInputHandler::replace_and_mark_text_in_range(
                    input, None, "한", None, window, cx,
                );
            });
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("pane-rename-input").is_some());

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert!(
            s.pane_rename.is_some(),
            "first Escape during IME preedit must keep pane-rename-input open"
        );
    });

    // Clear preedit and press Escape: must cancel without saving and restore workspace focus.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            if let Some(rename) = &s.pane_rename {
                rename.input.update(cx, |input, cx| {
                    gpui::EntityInputHandler::unmark_text(input, window, cx);
                });
            }
        });
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.update(|window, cx| {
        let s = view.read(cx);
        assert!(
            s.pane_rename.is_none(),
            "Escape must cancel inline pane rename"
        );
        assert_eq!(
            s.layout.pane_title(pane_b),
            Some("Orig"),
            "cancelled inline pane rename must not commit on blur"
        );
        assert!(
            s.focus.is_focused(window),
            "Escape cancel must restore Shell workspace focus"
        );
    });
    assert!(cx.debug_bounds("pane-rename-input").is_none());

    // 2. No-op on file pane, chat view pane, and split-launcher pane.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            // (a) Chat view pane
            s.layout.set_chat_view(pane_b, true);
            assert!(s.is_pane_chat_view(pane_b, cx));
            s.begin_pane_rename(pane_b, window, cx);
            assert!(
                s.pane_rename.is_none(),
                "begin_pane_rename must be a no-op on chat view panes"
            );

            // (b) File pane
            let file_pane = s
                .layout
                .open_file(std::path::PathBuf::from("/tmp/readme.md"));
            s.begin_pane_rename(file_pane, window, cx);
            assert!(
                s.pane_rename.is_none(),
                "begin_pane_rename must be a no-op on file panes"
            );

            // (c) Split-launcher pane
            s.layout.new_tab();
            let launcher_pane = s.layout.focused().unwrap();
            s.register_split_launcher(launcher_pane, None, None);
            assert!(s.is_split_launcher(launcher_pane));
            s.begin_pane_rename(launcher_pane, window, cx);
            assert!(
                s.pane_rename.is_none(),
                "begin_pane_rename must be a no-op on split-launcher panes"
            );
        });
    });
}

/// TERM-UI-4: closing a pane, switching tabs, or closing a tab while inline pane/tab rename
/// is active must clear stale `pane_rename`/`tab_rename` and restore workspace focus.
#[gpui::test]
fn layout_changes_clear_orphaned_pane_and_tab_rename_focus_blockers(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("term-ui-4-rename-cleanup"));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();

    // 1. Closing a split pane while renaming it clears pane_rename & workspace focus blocker.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.change(true, cx, |l| {
                l.split(Axis::Horizontal);
            });
            let pane_b = s.layout.focused().unwrap();
            s.begin_pane_rename(pane_b, window, cx);
            assert!(s.pane_rename.is_some());
            assert!(s.has_workspace_focus_blocker());
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.change(true, cx, |l| {
                l.close_pane();
            });
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        let s = view.read(cx);
        assert!(
            s.pane_rename.is_none(),
            "closing renamed pane must clear pane_rename"
        );
        assert!(!s.has_workspace_focus_blocker());
        assert!(
            s.focus.is_focused(window),
            "closing renamed pane must restore Shell workspace focus"
        );
    });

    // 2. Switching away to another tab while pane_rename is open clears pane_rename.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let pane_a = s.layout.focused().unwrap();
            s.change(true, cx, |l| {
                l.new_tab();
            });
            s.change(true, cx, |l| {
                l.activate(0);
            });
            s.begin_pane_rename(pane_a, window, cx);
            assert!(s.pane_rename.is_some());
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.change(true, cx, |l| {
                l.activate(1);
            });
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        let s = view.read(cx);
        assert!(
            s.pane_rename.is_none(),
            "switching tabs while pane_rename is active must clear hidden pane_rename"
        );
        assert!(!s.has_workspace_focus_blocker());
        assert!(s.focus.is_focused(window));
    });

    // 3. Closing the tab being renamed clears tab_rename and restores focus.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.begin_tab_rename(1, window, cx);
            assert!(s.tab_rename.is_some());
            assert!(s.has_workspace_focus_blocker());
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.change(true, cx, |l| {
                l.close_tab(1);
            });
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        let s = view.read(cx);
        assert!(
            s.tab_rename.is_none(),
            "closing renamed tab must clear tab_rename"
        );
        assert!(!s.has_workspace_focus_blocker());
        assert!(s.focus.is_focused(window));
    });

    // 4. Switching workspaces while tab_rename is open unmounts the renamed tab -> must clear tab_rename.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let pane_a = s.layout.focused().unwrap();
            s.layout.set_launch(
                pane_a,
                krill_proto::control::Create {
                    account: None,
                    program: krill_proto::control::Program::Login,
                    cwd: b"/tmp/term-ui-4-ws-a".to_vec(),
                    cols: 80,
                    rows: 24,
                },
            );
            s.change(true, cx, |l| {
                l.new_tab();
            });
            let pane_b = s.layout.focused().unwrap();
            s.layout.set_launch(
                pane_b,
                krill_proto::control::Create {
                    account: None,
                    program: krill_proto::control::Program::Login,
                    cwd: b"/tmp/term-ui-4-ws-b".to_vec(),
                    cols: 80,
                    rows: 24,
                },
            );
            s.change(true, cx, |l| {
                l.activate(0);
            });
            assert_eq!(s.workspace_tabs(cx), vec![0]);
            s.begin_tab_rename(0, window, cx);
            assert!(s.tab_rename.is_some());
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.change(true, cx, |l| {
                l.activate(1);
            });
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        let s = view.read(cx);
        assert!(
            s.tab_rename.is_none(),
            "switching to another workspace must clear hidden tab_rename"
        );
        assert!(!s.has_workspace_focus_blocker());
        assert!(s.focus.is_focused(window));
    });

    // 5. Toggling Chat View on a pane being renamed must clear pane_rename.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let pane = s.layout.focused().unwrap();
            s.layout.set_session(pane, SessionId(909));
            s.begin_pane_rename(pane, window, cx);
            assert!(s.pane_rename.is_some());
            s.set_pane_chat_view(pane, true, cx);
            assert!(
                s.pane_rename.is_none(),
                "entering Chat View must clear active pane_rename on that pane"
            );
            assert!(!s.has_workspace_focus_blocker());
        });
    });
}

#[gpui::test]
fn bot_panel_chat_rename_blur_clears_input_and_updates_right_panel_view(cx: &mut TestAppContext) {
    use krill_proto::SessionId;
    use krill_proto::bots::{BotConfig, BotId, BotRpcResponse, BotSessionKind, BotSessionSummary};

    let (view, cx) = open(cx, state_path("render-boundary-bot-panel-rename-blur"));
    cx.update(|window, _| window.activate_window());
    let bot_id = BotId::new("krill-blur").unwrap();
    let home_sid = SessionId(910);
    let side_sid = SessionId(911);
    let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(|_| Ok(BotRpcResponse::Ok));

    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.bot_rpc_override = Some(rpc);
            let cfg = BotConfig::new(bot_id.clone(), "Krill", "claude", 1_700_000_000_000).unwrap();
            let sessions = vec![
                BotSessionSummary {
                    session_id: home_sid,
                    bot_id: bot_id.clone(),
                    link_id: None,
                    pid: 1,
                    live: true,
                    working: false,
                    label: String::new(),
                    created_at_ms: 1_700_000_000_000,
                    kind: BotSessionKind::Home,
                    last_error: None,
                    last_message: None,
                    last_activity_at_ms: 0,
                    engine_mode: krill_proto::bots::BotEngineMode::Pty,
                    lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
                    active_agent_id: None,
                    staged_agent_id: None,
                },
                BotSessionSummary {
                    session_id: side_sid,
                    bot_id: bot_id.clone(),
                    link_id: None,
                    pid: 2,
                    live: true,
                    working: false,
                    label: "Original Title".to_owned(),
                    created_at_ms: 1_700_000_000_100,
                    kind: BotSessionKind::Chat,
                    last_error: None,
                    last_message: None,
                    last_activity_at_ms: 0,
                    engine_mode: krill_proto::bots::BotEngineMode::Pty,
                    lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
                    active_agent_id: None,
                    staged_agent_id: None,
                },
            ];
            let mut row = krill_bots_ui::bots::rpc::sidebar_snapshot(&[cfg], &[], &[], &sessions)
                .bots
                .remove(0);
            row.sessions = sessions;
            s.apply_sidebar_state(0, vec![row], Vec::new(), cx);
            let p0 = s.layout.focused().unwrap();
            s.layout.set_session(p0, side_sid);
            s.bot_ui.panel.tab = crate::shell::bot_panel::BotPanelTab::Chats;
            s.panel_collapsed = false;
            s.begin_rename_bot_chat(
                &krill_app_core::hosts::HostId::Local,
                bot_id.clone(),
                side_sid,
                "Original Title",
                true,
                window,
                cx,
            );
            cx.notify();
        });
    });
    cx.run_until_parked();

    assert!(
        cx.debug_bounds("bot-panel-chat-rename-911").is_some(),
        "right panel inline chat rename input must render before blur"
    );
    let right_before = cx.update(|_, cx| view.read(cx).right_panel_view.read(cx).renders);

    // Move focus elsewhere without pressing Enter/Escape (triggers InputEvent::Blur in DrawPhase::Focus).
    let other_focus = cx.update(|_, cx| cx.focus_handle());
    cx.update(|window, cx| window.focus(&other_focus, cx));
    cx.run_until_parked();

    let (renaming_after, right_after) = cx.update(|_, cx| {
        let s = view.read(cx);
        (
            s.bot_ui.renaming_chat.is_some(),
            s.right_panel_view.read(cx).renders,
        )
    });
    assert!(!renaming_after, "renaming_chat must clear on blur");
    assert!(
        right_after > right_before,
        "RightPanelView must re-render after DrawPhase::Focus blur cancels bot chat rename"
    );
    assert!(
        cx.debug_bounds("bot-panel-chat-rename-911").is_none(),
        "stale bot-panel-chat-rename input must not remain in RightPanelView after blur"
    );
}

#[gpui::test]
fn chrome_sync_skips_hidden_tabs_and_collapsed_right_panel(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("render-boundary-hidden-tabs"));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();

    let pane_tab0 = layout_of(&view, cx).active_tab().focused;
    // Open 4 more tabs so 4 tabs are hidden while tab 4 is active.
    let mut hidden_panes = vec![pane_tab0];
    for _ in 0..4 {
        cx.update(|_, cx| {
            view.update(cx, |s, cx| {
                s.new_tab_on_launch_host(cx);
            });
        });
        cx.run_until_parked();
        hidden_panes.push(layout_of(&view, cx).active_tab().focused);
    }
    let active_pane = hidden_panes.pop().unwrap();
    // Collapse right panel.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.panel_collapsed = true;
            cx.notify();
        });
    });
    cx.run_until_parked();

    let (active_before, hidden_before, right_before) = cx.update(|_, cx| {
        let s = view.read(cx);
        let hidden: Vec<usize> = hidden_panes
            .iter()
            .map(|&p| pane_view_renders(s, p, cx))
            .collect();
        (
            pane_view_renders(s, active_pane, cx),
            hidden,
            s.right_panel_view.read(cx).renders,
        )
    });

    for _ in 0..6 {
        cx.update(|_, cx| {
            view.update(cx, |_, cx| cx.notify());
        });
        cx.run_until_parked();
    }

    let (active_after, hidden_after, right_after) = cx.update(|_, cx| {
        let s = view.read(cx);
        let hidden: Vec<usize> = hidden_panes
            .iter()
            .map(|&p| pane_view_renders(s, p, cx))
            .collect();
        (
            pane_view_renders(s, active_pane, cx),
            hidden,
            s.right_panel_view.read(cx).renders,
        )
    });

    assert_eq!(
        active_after - active_before,
        6,
        "visible active pane must receive all 6 Shell notifies"
    );
    for (idx, (before, after)) in hidden_before.iter().zip(hidden_after.iter()).enumerate() {
        assert_eq!(
            after - before,
            0,
            "hidden tab pane #{idx} must NOT re-render on Shell::notify (was 6 before)"
        );
    }
    assert_eq!(
        right_after - right_before,
        0,
        "collapsed right_panel_view must NOT re-render on Shell::notify (was 6 before)"
    );
}

#[gpui::test]
fn chat_composer_typing_notifies_shell_only_on_visual_transitions(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("render-boundary-chat-typing"));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();

    let pane = layout_of(&view, cx).active_tab().focused;
    let session = SessionId(77);
    let key = (krill_app_core::hosts::HostId::Local, session);
    let input = cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.change(false, cx, |l| l.set_session(pane, session));
            s.ensure_chat_input(key.clone(), window, cx)
        })
    });
    cx.run_until_parked();

    let renders_before = cx.update(|_, cx| view.read(cx).renders);
    // Type 30 ordinary characters: only char #1 (empty -> non-empty) should notify Shell!
    for ch in "abcdefghijklmnopqrstuvwxyz1234".chars() {
        cx.update(|window, cx| {
            input.update(cx, |st, cx| {
                let mut next = st.value().to_string();
                next.push(ch);
                st.set_value(next, window, cx);
            });
        });
        cx.run_until_parked();
    }
    let renders_after = cx.update(|_, cx| view.read(cx).renders);
    let delta = renders_after - renders_before;
    assert!(
        delta <= 2,
        "typing 30 chars must only notify Shell on empty->non-empty transition, not per char (delta={delta}, was >=30)"
    );
}

#[gpui::test]
fn group_chat_virtualizes_200_messages_and_prunes_closed_rooms(cx: &mut TestAppContext) {
    use krill_proto::bots::{
        BotGroupChat, BotGroupMessage, BotGroupReplyAudience, BotGroupRoomView, BotId,
    };

    let (view, cx) = open(cx, state_path("render-boundary-group-chat-virt"));
    cx.update(|window, _| window.activate_window());
    cx.simulate_resize(gpui::size(px(1000.), px(640.)));
    cx.run_until_parked();

    let bot_a = BotId::new("bot-alpha").unwrap();
    let key = super::bot_group_chat::GroupRoomKey {
        host: krill_app_core::hosts::HostId::Local,
        group_id: "grp-perf".into(),
        thread_id: Some("main".into()),
    };
    let messages: Vec<BotGroupMessage> = (0..200)
        .map(|i| BotGroupMessage {
            message_id: format!("m-{i:03}"),
            group_id: "grp-perf".into(),
            thread_id: "main".into(),
            sender_id: if i % 2 == 0 {
                "owner".into()
            } else {
                bot_a.as_str().to_owned()
            },
            sender_name: if i % 2 == 0 {
                "You".into()
            } else {
                "Alpha".into()
            },
            body: format!("Message body number {i} with **markdown** content"),
            mentions: Vec::new(),
            created_at_ms: 1_700_000_000_000 + u64::try_from(i).unwrap() * 1_000,
            in_progress: false,
        })
        .collect();
    let room_view = BotGroupRoomView {
        group: BotGroupChat {
            id: "grp-perf".into(),
            name: "Perf Group".into(),
            description: String::new(),
            bot_ids: vec![bot_a],
            created_at_ms: 1,
            updated_at_ms: 1,
        },
        reply_audience: BotGroupReplyAudience::All,
        threads: Vec::new(),
        active_thread_id: Some("main".into()),
        messages,
        has_earlier: false,
        active_turns: Vec::new(),
    };

    let group_pane = cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let p = s.layout.active_tab().focused;
            s.change(false, cx, |l| {
                l.set_group_pane(
                    p,
                    Some(krill_app_core::layout::GroupPaneTarget {
                        group_id: "grp-perf".into(),
                        thread_id: Some("main".into()),
                    }),
                );
            });
            let entry = s.bot_ui.group_chat.rooms.entry(key.clone()).or_default();
            entry.room = Some(room_view);
            cx.notify();
            p
        })
    });
    cx.run_until_parked();

    let (total_rows, rendered_rows) = cx.update(|_, cx| {
        let room = &view.read(cx).bot_ui.group_chat.rooms[&key];
        (room.timeline.rows.len(), room.timeline.rendered_rows.get())
    });
    assert_eq!(total_rows, 200);
    assert!(
        rendered_rows > 0 && rendered_rows < 40,
        "200-message group chat must virtualize via gpui::list (rendered={rendered_rows}, was 200)"
    );

    // Verify P1 #3: closing the group tab prunes its RoomState (and composer subscription).
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.new_tab_on_launch_host(cx);
            s.close_matching_panes(vec![group_pane], cx);
        });
    });
    cx.run_until_parked();
    let remaining = cx.update(|_, cx| view.read(cx).bot_ui.group_chat.rooms.contains_key(&key));
    assert!(
        !remaining,
        "closed group chat pane must prune its RoomState and composer subscription"
    );
}

#[gpui::test]
fn bots_section_memo_cache_bot_state_unsupported_and_auth_scan(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("render-boundary-bots-cache-and-auth"));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();

    // 1. Zero-alloc ASCII case-insensitive auth prompt scan.
    let make_row = |text: &str| -> Vec<Cell> {
        text.chars()
            .map(|ch| Cell {
                ch,
                ..Cell::default()
            })
            .collect()
    };
    assert!(Shell::screen_row_contains_ascii_icase(
        &make_row("  Please Sign In With ChatGPT to continue  "),
        b"sign in with chatgpt"
    ));
    assert!(!Shell::screen_row_contains_ascii_icase(
        &make_row("Ready for next prompt"),
        b"sign in with chatgpt"
    ));

    // 2. P1 #1: `bot_state_unsupported` must clear on local reconnect (`Link::Down -> Link::Up`).
    let local = krill_app_core::hosts::HostId::Local;
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.chat.bot_state_unsupported.insert(local.clone());
            s.set_link(super::Link::Down, cx);
            assert!(s.chat.bot_state_unsupported.contains(&local));
            s.set_link(super::Link::Up, cx);
            assert!(
                !s.chat.bot_state_unsupported.contains(&local),
                "reconnecting local daemon must clear bot_state_unsupported"
            );
        });
    });

    // 3. Perf #5: Bots section memoization avoids recomputation across unrelated Shell notifies.
    let bot_id = krill_proto::bots::BotId::new("bot-memo-1").unwrap();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let cfg =
                krill_proto::bots::BotConfig::new(bot_id.clone(), "MemoBot", "agy", 1).unwrap();
            let row = krill_bots_ui::bots::rpc::sidebar_snapshot(&[cfg], &[], &[], &[])
                .bots
                .remove(0);
            s.sidebar_bots.push(row);
            s.bot_ui.loaded = true;
            s.bot_ui.section_cache_computations.set(0);
            cx.notify();
        });
    });
    cx.run_until_parked();
    let after_first = cx.update(|_, cx| view.read(cx).bot_ui.section_cache_computations.get());
    assert_eq!(after_first, 1);

    for _ in 0..5 {
        cx.update(|_, cx| {
            view.update(cx, |_, cx| cx.notify());
        });
        cx.run_until_parked();
    }
    let after_five = cx.update(|_, cx| view.read(cx).bot_ui.section_cache_computations.get());
    assert_eq!(
        after_five, 1,
        "5 unrelated Shell renders must hit bots section memo cache (computations stayed at 1, was 6)"
    );
}

#[gpui::test]
fn empty_workspace_keyboard_and_narrow_tabbar_badge_bounded(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("render-boundary-empty-ws-narrow"));
    cx.update(|window, _| window.activate_window());
    cx.simulate_resize(gpui::size(px(720.), px(420.)));
    cx.run_until_parked();

    // Close all tabs and bind a very long active project workspace path.
    let long_ws = std::path::PathBuf::from(format!(
        "/tmp/{}",
        "very-long-workspace-project-name-for-overflow-check".repeat(3)
    ));
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let panes: Vec<_> = (0..s.layout.tabs().len())
                .flat_map(|i| s.layout.tab_panes(i))
                .collect();
            s.close_matching_panes(panes, cx);
            s.active_workspace = Some(super::workspaces::Workspace {
                host: krill_app_core::hosts::HostId::Local,
                folder: long_ws.clone(),
            });
            cx.notify();
        });
    });
    cx.run_until_parked();

    // Empty workspace renders inside narrow/short window with bounded tabbar badge.
    let badge = cx
        .debug_bounds("empty-tabbar-workspace")
        .expect("empty-tabbar-workspace badge must render");
    assert!(
        f32::from(badge.size.width) <= 261.0,
        "empty-tabbar-workspace badge width {} must be capped <= 260px so trailing chrome stays visible",
        f32::from(badge.size.width)
    );
    let new_term = cx
        .debug_bounds("empty-new-terminal")
        .expect("empty-new-terminal action row must render");
    assert!(
        f32::from(new_term.right()) <= 720.0,
        "empty-new-terminal must stay inside 720px viewport"
    );
}
