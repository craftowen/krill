//! OWE-534: 칸 크기 → PTY 크기.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use gpui::{Context, Pixels, Size, Task, canvas, prelude::*, px};
use krill_app_core::layout::PaneId;
use krill_app_core::terminal::{cell_size, grid};

use super::Shell;

fn clamp_grid(want: (u16, u16)) -> (u16, u16) {
    (
        want.0.clamp(1, krill_proto::screen::MAX_COLS),
        want.1.clamp(1, krill_proto::screen::MAX_LINES),
    )
}

/// Converts measured pane bounds and cell metrics into a clamped PTY grid, returning `None`
/// for minimized/unlaid-out zero, negative, or non-finite bounds/cells so transient zero-size
/// frames never resize a live PTY to `1×1` or poison `full_tab_grid`.
pub(super) fn measured_grid(area: Size<Pixels>, cell: Size<Pixels>) -> Option<(u16, u16)> {
    let (aw, ah) = (f32::from(area.width), f32::from(area.height));
    let (cw, ch) = (f32::from(cell.width), f32::from(cell.height));
    if !aw.is_finite()
        || !ah.is_finite()
        || !cw.is_finite()
        || !ch.is_finite()
        || area.width <= px(0.)
        || area.height <= px(0.)
        || cell.width <= px(0.)
        || cell.height <= px(0.)
    {
        return None;
    }
    Some(clamp_grid(grid(area, cell)))
}

#[derive(Default)]
pub(super) struct Pending {
    pub(super) tasks: HashMap<PaneId, ((u16, u16), Task<()>)>,
    /// 단일 칸 탭의 최근 측정 `(열, 행)`. 새 탭이 첫 페인트 전에 `80×24`로 생성되어 75ms 뒤 다시 리사이즈되는
    /// 이중 리플로우를 피한다.
    pub(super) full_tab_grid: Option<(u16, u16)>,
    /// 직전 렌더와 이번 렌더에 그린 칸. 직전에 없던 칸이 새로 보인 칸이다([`Pane::show`](krill_app_core::pane::Pane::show)).
    drawn: HashSet<PaneId>,
    drawing: HashSet<PaneId>,
}

impl Pending {
    pub(super) fn next_frame(&mut self) {
        self.drawn = std::mem::take(&mut self.drawing);
    }
}

impl Shell {
    pub(super) fn is_full_tab_pane(&self, pane: PaneId) -> bool {
        self.layout
            .tab_of_pane(pane)
            .is_some_and(|tab| self.layout.tab_panes(tab) == [pane])
    }

    pub(super) fn initial_pane_grid(&self, pane: PaneId) -> Option<(u16, u16)> {
        self.is_full_tab_pane(pane)
            .then_some(self.fits.full_tab_grid)
            .flatten()
    }

    pub(super) fn schedule_fit(&mut self, pane: PaneId, want: (u16, u16), cx: &mut Context<Self>) {
        let want = clamp_grid(want);
        if self.is_full_tab_pane(pane) && !cx.has_active_drag() {
            self.fits.full_tab_grid = Some(want);
        }
        let Some(live) = self.live.get_mut(&pane) else {
            return;
        };
        if live.pane.grid() == Some(want) && !live.pane.reclaims(want) {
            self.fits.tasks.remove(&pane);
            return;
        }
        if self
            .fits
            .tasks
            .get(&pane)
            .is_some_and(|(grid, _)| *grid == want)
        {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(75))
                .await;
            this.update(cx, |this, cx| {
                this.fits.tasks.remove(&pane);
                if cx.has_active_drag() {
                    this.schedule_fit(pane, want, cx);
                    return;
                }
                if let Some(live) = this.live.get_mut(&pane) {
                    let notice = live.pane.fit(want.0, want.1);
                    this.show(notice.as_ref(), cx);
                    this.notify_pane(pane, cx);
                }
            })
            .ok();
        });
        self.fits.tasks.insert(pane, (want, task));
    }

    /// Marks a pane as visible in the current frame so cached pane views do not drop
    /// visibility tracking when their render is skipped.
    pub(super) fn note_visible_pane(&mut self, pane: PaneId) {
        if let Some(live) = self.live.get_mut(&pane)
            && self.fits.drawing.insert(pane)
            && !self.fits.drawn.contains(&pane)
        {
            live.pane.show();
        }
    }

    /// 칸 몸통을 덮는 빈 요소. 잰 크기가 75ms 동안 바뀌지 않으면 [`Pane::fit`](krill_app_core::pane::Pane::fit)한다.
    /// 분할선을 끄는 동안은 보내지 않는다(놓으면 gpui가 다시 그린다) — 드래그 중 리사이즈를 놓을 때 하나로 합친다.
    pub(super) fn fit_probe(
        &mut self,
        pane: PaneId,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        self.note_visible_pane(pane);
        self.live.get(&pane)?;
        let me = cx.weak_entity();
        let probe = canvas(
            move |bounds, window, cx| {
                let Some(want) = measured_grid(bounds.size, cell_size(window, cx)) else {
                    return;
                };
                cx.defer(move |cx| {
                    me.update(cx, |t, cx| {
                        t.schedule_fit(pane, want, cx);
                    })
                    .ok();
                });
            },
            |_, (), _, _| {},
        );
        Some(probe.absolute().size_full())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::size;

    #[test]
    fn measured_grid_ignores_zero_negative_and_non_finite_bounds_and_clamps_max() {
        let cell = size(px(8.), px(16.));
        assert_eq!(measured_grid(size(px(0.), px(400.)), cell), None);
        assert_eq!(measured_grid(size(px(800.), px(0.)), cell), None);
        assert_eq!(measured_grid(size(px(-10.), px(400.)), cell), None);
        assert_eq!(measured_grid(size(px(f32::NAN), px(400.)), cell), None);
        assert_eq!(measured_grid(size(px(800.), px(f32::INFINITY)), cell), None);
        assert_eq!(
            measured_grid(size(px(800.), px(400.)), size(px(0.), px(16.))),
            None
        );
        assert_eq!(
            measured_grid(size(px(800.), px(400.)), size(px(8.), px(f32::NAN))),
            None
        );
        assert_eq!(
            measured_grid(size(px(640.), px(384.)), cell),
            Some((80, 24))
        );
        assert_eq!(
            measured_grid(size(px(100_000.), px(100_000.)), cell),
            Some((
                krill_proto::screen::MAX_COLS,
                krill_proto::screen::MAX_LINES
            ))
        );
    }

    #[cfg(unix)]
    #[gpui::test]
    fn schedule_fit_clamps_oversized_grid_and_converges_without_retriggering(
        cx: &mut gpui::TestAppContext,
    ) {
        let (view, cx) =
            super::super::tests::open(cx, super::super::tests::state_path("fit-clamp-converge"));
        let (ours, _theirs) = krill_proto::os::net::UnixStream::pair().unwrap();
        let pane = cx.update(|_, cx| view.read(cx).layout.focused().unwrap());
        let oversized = (
            krill_proto::screen::MAX_COLS.saturating_add(200),
            krill_proto::screen::MAX_LINES.saturating_add(100),
        );
        let max_grid = (
            krill_proto::screen::MAX_COLS,
            krill_proto::screen::MAX_LINES,
        );
        cx.update(|_, cx| {
            view.update(cx, |s, cx| {
                s.attach_test(pane, krill_proto::SessionId(401), ours, cx);
                s.schedule_fit(pane, oversized, cx);
                assert_eq!(s.fits.full_tab_grid, Some(max_grid));
                assert_eq!(
                    s.fits.tasks.get(&pane).map(|(g, _)| *g),
                    Some(max_grid),
                    "pending fit task must store clamped grid"
                );
                // Once Pane::fit applies the clamped size, re-probing with the same unclamped
                // oversized dimensions must clear/skip scheduling instead of looping forever.
                s.live
                    .get_mut(&pane)
                    .unwrap()
                    .pane
                    .fit(oversized.0, oversized.1);
                assert_eq!(s.live[&pane].pane.grid(), Some(max_grid));
                s.schedule_fit(pane, oversized, cx);
                assert!(
                    !s.fits.tasks.contains_key(&pane),
                    "matching clamped grid must clear pending task and not loop"
                );
            });
        });
    }
}
