//! Cached sibling chrome views for `Shell`.
//!
//! Each view owns an independent GPUI [`Entity`] embedded via [`Entity::cached`]
//! as a sibling of the terminal pane surface. Pane-local updates notify only
//! [`super::pane_view::PaneView`], skipping cached chrome re-renders completely;
//! `Shell` notifications fan out synchronously via `observe_self` so chrome and
//! mounted panes stay fresh in the same frame.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    Context, IntoElement, ParentElement as _, Pixels, Render, Styled as _, WeakEntity, Window, div,
};

use super::Shell;

/// Measured height cell `(layout_sig, height)` shared between `BotsSectionView` and its render probe.
pub(super) type BotsSectionMeasuredHeight = Rc<Cell<Option<(u64, Pixels)>>>;
/// Uncached layout pass height probe `(cell, layout_sig)`.
pub(super) type BotsSectionHeightProbe = (BotsSectionMeasuredHeight, u64);

// 렌더에서 칸 화면 내용을 읽지 않는다, 필요하면 핸들러에서 읽는다.
pub(super) struct StatusBarView {
    shell: WeakEntity<Shell>,
    #[cfg(test)]
    pub(super) renders: usize,
}

impl StatusBarView {
    pub(super) fn new(shell: WeakEntity<Shell>) -> Self {
        Self {
            shell,
            #[cfg(test)]
            renders: 0,
        }
    }
}

impl Render for StatusBarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let Some(shell) = self.shell.upgrade() else {
            return gpui::Empty.into_any_element();
        };
        shell.update(cx, |this, cx| {
            this.render_status_bar(window, cx).into_any_element()
        })
    }
}

// 렌더에서 칸 화면 내용을 읽지 않는다, 필요하면 핸들러에서 읽는다.
pub(super) struct TabBarView {
    shell: WeakEntity<Shell>,
    last_labels_hash: Option<u64>,
    #[cfg(test)]
    pub(super) renders: usize,
}

impl TabBarView {
    pub(super) fn new(shell: WeakEntity<Shell>) -> Self {
        Self {
            shell,
            last_labels_hash: None,
            #[cfg(test)]
            renders: 0,
        }
    }
}

impl Render for TabBarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let Some(shell) = self.shell.upgrade() else {
            return gpui::Empty.into_any_element();
        };
        let (bar, labels_hash) = shell.update(cx, |this, cx| {
            let bar = this.render_tab_bar(window, cx).into_any_element();
            let labels_hash = this.tab_bar_labels_hash();
            (bar, labels_hash)
        });
        if self
            .last_labels_hash
            .is_some_and(|prev| prev != labels_hash)
        {
            // `TabBar::render` checks `reveal.visible_at` against the previous frame's
            // laid-out tab bounds; when tab titles or count change, schedule one follow-up
            // settle frame so a newly widened title can re-reveal the active tab.
            let entity = cx.entity();
            window.on_next_frame(move |_, cx| {
                entity.update(cx, |_, cx| cx.notify());
            });
        }
        self.last_labels_hash = Some(labels_hash);
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(bar)
            .into_any_element()
    }
}

// 렌더에서 칸 화면 내용을 읽지 않는다, 필요하면 핸들러에서 읽는다.
/// Cached sibling view for the sidebar `bots-section`.
///
/// In `Tools`-only expanded scope it fills the remaining flex space (`flex_1`), so `.cached()`
/// always knows its exact bounds. In `All` scope (capped at `max_h(40%)` above Projects), it
/// measures its intrinsic height once whenever the layout signature changes, then reuses that
/// exact measured height inside `.cached()` across spinner ticks and pane-local updates.
pub(super) struct BotsSectionView {
    shell: WeakEntity<Shell>,
    measured_height: BotsSectionMeasuredHeight,
    fill_container: Rc<Cell<bool>>,
    pending_sig: Rc<Cell<u64>>,
    #[cfg(test)]
    pub(super) renders: usize,
}

impl BotsSectionView {
    pub(super) fn new(shell: WeakEntity<Shell>) -> Self {
        Self {
            shell,
            measured_height: Rc::new(Cell::new(None)),
            fill_container: Rc::new(Cell::new(false)),
            pending_sig: Rc::new(Cell::new(0)),
            #[cfg(test)]
            renders: 0,
        }
    }

    /// Prepares render mode for the current frame.
    /// Returns `Some(height)` when non-expanded `bots-section` can be mounted `.cached()`
    /// at a valid previously measured height for `layout_sig`, or `None` when a single
    /// uncached measuring pass is required.
    pub(super) fn prepare_for_render(&self, expand_full: bool, layout_sig: u64) -> Option<Pixels> {
        self.pending_sig.set(layout_sig);
        if expand_full {
            self.fill_container.set(true);
            return None;
        }
        if let Some((sig, height)) = self.measured_height.get()
            && sig == layout_sig
            && height > gpui::px(0.)
        {
            self.fill_container.set(true);
            Some(height)
        } else {
            self.fill_container.set(false);
            None
        }
    }
}

impl Render for BotsSectionView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let Some(shell) = self.shell.upgrade() else {
            return gpui::Empty.into_any_element();
        };
        let fill_container = self.fill_container.get();
        let height_probe =
            (!fill_container).then(|| (Rc::clone(&self.measured_height), self.pending_sig.get()));
        shell.update(cx, |this, cx| {
            this.render_bots_section_with_probe(fill_container, height_probe, cx)
        })
    }
}

// 렌더에서 칸 화면 내용을 읽지 않는다, 필요하면 핸들러에서 읽는다.
pub(super) struct RightPanelView {
    shell: WeakEntity<Shell>,
    #[cfg(test)]
    pub(super) renders: usize,
}

impl RightPanelView {
    pub(super) fn new(shell: WeakEntity<Shell>) -> Self {
        Self {
            shell,
            #[cfg(test)]
            renders: 0,
        }
    }
}

impl Render for RightPanelView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let Some(shell) = self.shell.upgrade() else {
            return gpui::Empty.into_any_element();
        };
        let body = shell.update(cx, |this, cx| {
            let (_, panel_width) = super::fitted_column_widths(
                window.viewport_size().width,
                if this.sidebar_collapsed {
                    0.
                } else {
                    this.layout.sidebar_width
                },
                this.layout.panel_width,
            );
            let group_page = this.focused_bot_group().cloned();
            let bot_page = if group_page.is_none() {
                this.focused_bot().cloned()
            } else {
                None
            };
            if let Some(group) = group_page {
                this.render_bot_group_panel(&group, panel_width, window, cx)
            } else if let Some(bot) = bot_page {
                this.render_bot_panel(&bot, panel_width, window, cx)
            } else {
                this.diff.clone().into_any_element()
            }
        });
        div().size_full().child(body).into_any_element()
    }
}
