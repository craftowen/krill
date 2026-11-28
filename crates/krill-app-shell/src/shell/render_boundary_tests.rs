use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};

use gpui::TestAppContext;
use krill_proto::SessionId;
use krill_proto::ipc;
use krill_proto::screen::{Cell, Op, Revision, Seq, encode_update};

use super::tests::{layout_of, open, state_path};
use super::{Context, Shell};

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

    let (shell_before, pane_before) = cx.update(|_, cx| {
        let s = view.read(cx);
        (s.renders, s.pane_renders.get(&pane).copied().unwrap_or(0))
    });
    assert!(shell_before > 0, "initial draw must count Shell::render");
    assert!(
        pane_before > 0,
        "initial draw must count terminal pane render"
    );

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

    let (shell_after, pane_after) = cx.update(|_, cx| {
        let s = view.read(cx);
        (s.renders, s.pane_renders.get(&pane).copied().unwrap_or(0))
    });
    let shell_delta = shell_after - shell_before;
    let pane_delta = pane_after - pane_before;
    assert_eq!(pane_delta, usize::try_from(UPDATES).unwrap());
    assert!(
        shell_delta >= usize::try_from(UPDATES).unwrap(),
        "baseline before boundary split re-renders Shell on every UPDATE (delta={shell_delta})"
    );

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
            "T4 baseline ({UPDATES} UPDATEs): shell_renders=+{shell_delta} pane_renders=+{pane_delta} shell.render_total_us={} pane.refresh_total_us={} terminal.paint_total_us={} (paint_n={})",
            sum(&shell_samples),
            sum(&refresh_samples),
            sum(&paint_samples),
            paint_samples.len(),
        );
    }
}
