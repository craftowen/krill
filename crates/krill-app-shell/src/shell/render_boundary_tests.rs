use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};

use gpui::{EntityInputHandler as _, Modifiers, TestAppContext};
use krill_app_core::layout::Axis;
use krill_proto::SessionId;
use krill_proto::ipc;
use krill_proto::screen::{Cell, CursorShape, CursorStyle, Op, Revision, Seq, encode_update};

use super::tests::{layout_of, open, state_path};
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
            "T4b Stage2 ({UPDATES} UPDATEs): shell_renders=+{shell_delta} pane_renders=+{pane_delta} pane_view=+{pane_view_delta} shell.render_total_us={} pane.refresh_total_us={} terminal.paint_total_us={} (paint_n={})",
            sum(&shell_samples),
            sum(&refresh_samples),
            sum(&paint_samples),
            paint_samples.len(),
        );
    }
}

#[gpui::test]
fn terminal_update_skips_sibling_pane_chrome_and_sidebar_and_shell_notify_skips_panes(
    cx: &mut TestAppContext,
) {
    const UPDATES: u64 = 10;
    let (view, cx) = open(cx, state_path("render-boundary-stage2-isolation"));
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

    let (a_before, b_before, tab_bar_before, status_bar_before, right_panel_before) =
        cx.update(|_, cx| {
            let s = view.read(cx);
            (
                pane_view_renders(s, pane_a, cx),
                pane_view_renders(s, pane_b, cx),
                s.tab_bar_view.read(cx).renders,
                s.status_bar_view.read(cx).renders,
                s.right_panel_view.read(cx).renders,
            )
        });
    assert!(
        right_panel_before > 0,
        "right panel must be mounted and rendered before UPDATE loop"
    );

    // A': UPDATEs on focused pane_b re-render pane_b (+N) but NOT pane_a (+0),
    // tab_bar (+0), status_bar (+0), right_panel (+0), or sidebar (+0).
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

    let (a_after, b_after, tab_bar_after, status_bar_after, right_panel_after) =
        cx.update(|_, cx| {
            let s = view.read(cx);
            (
                pane_view_renders(s, pane_a, cx),
                pane_view_renders(s, pane_b, cx),
                s.tab_bar_view.read(cx).renders,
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
        tab_bar_after - tab_bar_before,
        0,
        "tab bar must not re-render on stable-title terminal UPDATEs"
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

    // B' (title + status change): changing title re-renders tab bar; changing status re-renders status bar.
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
    let tab_bar_after_title = cx.update(|_, cx| view.read(cx).tab_bar_view.read(cx).renders);
    assert!(
        tab_bar_after_title > tab_bar_after,
        "tab bar must re-render when pane title changes"
    );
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

    // C': Shell-only notify (chrome refresh) must not re-render cached terminal panes (+0).
    let (shell_before, a_before, b_before) = cx.update(|_, cx| {
        let s = view.read(cx);
        (
            s.renders,
            pane_view_renders(s, pane_a, cx),
            pane_view_renders(s, pane_b, cx),
        )
    });
    for _ in 0..5 {
        cx.update(|_, cx| {
            view.update(cx, |_, cx| cx.notify());
        });
        cx.run_until_parked();
    }
    let (shell_after, a_after, b_after) = cx.update(|_, cx| {
        let s = view.read(cx);
        (
            s.renders,
            pane_view_renders(s, pane_a, cx),
            pane_view_renders(s, pane_b, cx),
        )
    });
    assert_eq!(shell_after - shell_before, 5);
    assert_eq!(
        a_after - a_before,
        0,
        "Shell-only notify must not re-render pane_a"
    );
    assert_eq!(
        b_after - b_before,
        0,
        "Shell-only notify must not re-render pane_b"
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
}

#[gpui::test]
fn pane_local_ime_selection_blink_and_hover_skip_chrome_views(cx: &mut TestAppContext) {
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
                s.tab_bar_view.read(cx).renders,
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
    assert_eq!(after.2, before.2, "IME must not re-render tab bar");
    assert_eq!(after.3, before.3, "IME must not re-render status bar");
    assert_eq!(after.4, before.4, "IME must not re-render right panel");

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
        "selection/hover must not re-render tab bar"
    );
    assert_eq!(
        after.3, before.3,
        "selection/hover must not re-render status bar"
    );
    assert_eq!(
        after.4, before.4,
        "selection/hover must not re-render right panel"
    );

    // 3. Cursor blink tick: sync each mock pane's screen dimensions to its fitted grid
    // so the 75ms fit-reclaim timer does not fire against the mock socket during the
    // 530ms clock advance.
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(100));
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let grid_a = s.live[&pane_a].pane.grid().unwrap_or((40, 10));
            let grid_b = s.live[&pane_b].pane.grid().unwrap_or((40, 10));
            let fit_a = encode_update(
                Revision(2),
                Seq(1),
                vec![Op::Reset {
                    cols: grid_a.0,
                    lines: grid_a.1,
                }],
            )
            .unwrap();
            let fit_b = encode_update(
                Revision(2),
                Seq(1),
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
    assert_eq!(after.2, before.2, "cursor blink must not re-render tab bar");
    assert_eq!(
        after.3, before.3,
        "cursor blink must not re-render status bar"
    );
    assert_eq!(
        after.4, before.4,
        "cursor blink must not re-render right panel"
    );
}
