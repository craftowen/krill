//! Cached sibling chrome views for `Shell` (T4b Stage 2).
//!
//! Each view owns an independent GPUI [`Entity`] embedded via [`Entity::cached`]
//! as a sibling of the terminal pane surface. Pane-local updates notify only
//! [`super::pane_view::PaneView`], skipping chrome re-renders completely;
//! `Shell` notifications fan out synchronously via `observe_self` so chrome
//! stays fresh in the same frame.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use gpui::{
    Context, IntoElement, ParentElement as _, Render, Styled as _, WeakEntity, Window, div,
};

use super::Shell;

pub(super) struct TabBarView {
    shell: WeakEntity<Shell>,
    last_layout_sig: u64,
    #[cfg(test)]
    pub(super) renders: usize,
}

impl TabBarView {
    pub(super) fn new(shell: WeakEntity<Shell>) -> Self {
        Self {
            shell,
            last_layout_sig: 0,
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
        let (el, layout_sig) = shell.update(cx, |this, cx| {
            let mut hasher = DefaultHasher::new();
            this.layout.active().hash(&mut hasher);
            this.sidebar_collapsed.hash(&mut hasher);
            let labels = this.workspace_tab_labels(cx);
            labels.len().hash(&mut hasher);
            for (ix, label) in &labels {
                ix.hash(&mut hasher);
                label.len().hash(&mut hasher);
            }
            (
                this.render_tab_bar(window, cx).into_any_element(),
                hasher.finish(),
            )
        });
        // `TabBar::reveal_selected` reads scroll item bounds recorded at the end of the
        // current frame; when tab count/selection/label lengths change inside a cached view,
        // schedule one follow-up frame for `TabBarView` so overflow reveal observes the
        // freshly measured bounds.
        if self.last_layout_sig != layout_sig {
            let had_prev = self.last_layout_sig != 0;
            self.last_layout_sig = layout_sig;
            if had_prev {
                let this = cx.entity().downgrade();
                window.on_next_frame(move |_, cx| {
                    this.update(cx, |_, cx| cx.notify()).ok();
                });
            }
        }
        el
    }
}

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
