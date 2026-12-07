//! Cached per-pane view boundary for terminal panes.
//!
//! Wraps a terminal pane in its own GPUI [`Entity`] embedded via
//! [`Entity::cached`], so pane-local updates (terminal `UPDATE`, IME,
//! selection, scroll, cursor blink, link hover) notify only that pane's view
//! while sibling split panes and cached chrome views reuse prepaint/paint
//! frames. Whenever `Shell` itself is notified (`observe_self`), all mounted
//! [`PaneView`]s are notified alongside chrome views so external inputs
//! (theme, font, focus, banners, rename) never go stale.

use gpui::{
    App, AppContext as _, Context, IntoElement, Render, StyleRefinement, Styled as _, WeakEntity,
    Window,
};
use krill_app_core::layout::PaneId;

use super::Shell;

pub(super) struct PaneView {
    shell: WeakEntity<Shell>,
    id: PaneId,
    #[cfg(test)]
    pub(super) renders: usize,
}

impl PaneView {
    pub(super) fn new(shell: WeakEntity<Shell>, id: PaneId) -> Self {
        Self {
            shell,
            id,
            #[cfg(test)]
            renders: 0,
        }
    }
}

impl Render for PaneView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let Some(shell) = self.shell.upgrade() else {
            return gpui::Empty.into_any_element();
        };
        let id = self.id;
        shell.update(cx, |this, cx| this.render_pane(id, window, cx))
    }
}

impl Shell {
    pub(super) fn uses_cached_pane_view(&self, id: PaneId, cx: &App) -> bool {
        !self.is_split_launcher(id)
            && !self.is_group_pane(id)
            && self.layout.file(id).is_none()
            && !self.is_pane_chat_view(id, cx)
    }

    pub(super) fn notify_pane(&mut self, id: PaneId, cx: &mut Context<Self>) {
        if self.uses_cached_pane_view(id, cx)
            && let Some(view) = self.pane_views.get(&id).cloned()
        {
            view.update(cx, |_, cx| cx.notify());
        } else {
            cx.notify();
        }
    }

    pub(super) fn notify_visible_panes(&mut self, cx: &mut Context<Self>) {
        let visible = self.layout.visible();
        let mut needs_shell = false;
        for id in visible {
            if self.uses_cached_pane_view(id, cx)
                && let Some(view) = self.pane_views.get(&id).cloned()
            {
                view.update(cx, |_, cx| cx.notify());
            } else {
                needs_shell = true;
            }
        }
        if needs_shell {
            cx.notify();
        }
    }

    pub(super) fn render_cached_pane(
        &mut self,
        id: PaneId,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        self.note_visible_pane(id);
        let view = self
            .pane_views
            .entry(id)
            .or_insert_with(|| {
                let weak = cx.weak_entity();
                let view = cx.new(|_| PaneView::new(weak, id));
                // gpui는 렌더 중에 만든 캐시 뷰를 그 뷰의 접근 목록에 넣지 못한다. 그대로 두면 다른
                // 뷰만 다시 그린 프레임을 한 번 거친 뒤부터 이 패인으로 가는 알림(터미널 출력·hover·
                // 셸 알림)이 무시된다. 그리기가 끝나면 한 번 더 그려 목록에 올린다.
                let fresh = view.downgrade();
                cx.defer(move |cx| {
                    fresh.update(cx, |_, cx| cx.notify()).ok();
                });
                view
            })
            .clone();
        view.cached(StyleRefinement::default().size_full())
            .into_any_element()
    }
}
