//! Cached sibling chrome views for `Shell` (T4b/T4c).
//!
//! Each view owns an independent GPUI [`Entity`] embedded via [`Entity::cached`]
//! as a sibling of the terminal pane surface. Pane-local updates notify only
//! [`super::pane_view::PaneView`], skipping cached chrome re-renders completely;
//! `Shell` notifications fan out synchronously via `observe_self` so chrome and
//! mounted panes stay fresh in the same frame.

use gpui::{
    Context, IntoElement, ParentElement as _, Render, Styled as _, WeakEntity, Window, div,
};

use super::Shell;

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
