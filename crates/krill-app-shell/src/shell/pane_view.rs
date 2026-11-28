//! Cached per-pane view boundary for terminal panes (T4b Stage 1).
//!
//! Wraps a terminal pane in its own GPUI [`Entity`] embedded via
//! [`Entity::cached`], so pane-local updates (terminal `UPDATE`, IME,
//! selection, scroll, cursor blink, link hover) notify only that pane's view
//! while sibling split panes and `Shell`-only chrome refreshes reuse cached
//! prepaint/paint frames.

use std::ops::Range;
use std::rc::Rc;

use gpui::{
    App, AppContext as _, Context, Hsla, IntoElement, Render, StyleRefinement, Styled as _,
    WeakEntity, Window,
};
use krill_app_core::i18n::Language;
use krill_app_core::layout::PaneId;
use krill_app_core::terminal::Highlight;
use krill_proto::screen::CursorStyle;
use krill_proto::theme::Theme;
use krill_term::select::Anchored;

use super::pane_frame::{PaneFocusState, WorkspaceStage};
use super::stale_account_banner::StaleAccountKey;
use super::{CONNECTING_GRACE, Shell};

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
        shell.update(cx, |this, cx| {
            this.pane_views_notified.remove(&id);
            this.render_pane(id, window, cx)
        })
    }
}

#[derive(Clone, PartialEq, Eq)]
struct StickyPromptKey {
    expanded: bool,
    total_turns: u32,
    turns_len: usize,
    latest_unix_ns: u64,
    age_text: Option<String>,
    summary: String,
}

#[derive(Clone, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Independent terminal pane render-input flags for cache invalidation"
)]
pub(super) struct PaneRenderKey {
    focused: bool,
    in_card: bool,
    focus_state: PaneFocusState,
    is_split: bool,
    zoomed: bool,
    any_zoomed: bool,
    ended: bool,
    has_session: bool,
    connecting_past_grace: bool,
    error: Option<String>,
    outcome_unknown: bool,
    pane_title: Option<String>,
    renaming: bool,
    host_badge: Option<String>,
    cursor_blink_hidden: bool,
    terminal_theme: Theme,
    palette_surface: (Hsla, Hsla, Hsla),
    opacity_pct: u8,
    cursor_setting: CursorStyle,
    veil_bits: u32,
    font_pt: u8,
    language: Language,
    mouse_selects: bool,
    hover: Option<Highlight>,
    scrollbar_dragging: bool,
    sticky_prompt: Option<StickyPromptKey>,
    stale_account: Option<StaleAccountKey>,
    shown_ptr: usize,
    scroll_offset: usize,
    scrollback_len: usize,
    selection: Option<Anchored>,
    highlight: Option<Highlight>,
    highlights_len: usize,
    ime_marked: Option<Range<usize>>,
    ime_pending: bool,
}

impl Shell {
    pub(super) fn uses_cached_pane_view(&self, id: PaneId, cx: &App) -> bool {
        !self.is_split_launcher(id)
            && !self.is_group_pane(id)
            && self.layout.file(id).is_none()
            && !self.is_pane_chat_view(id, cx)
    }

    pub(super) fn notify_pane(&mut self, id: PaneId, cx: &mut Context<Self>) {
        if let Some(view) = self.pane_views.get(&id).cloned() {
            self.pane_views_notified.insert(id);
            view.update(cx, |_, cx| cx.notify());
        } else {
            cx.notify();
        }
    }

    pub(super) fn notify_visible_panes(&mut self, cx: &mut Context<Self>) {
        let visible = self.layout.visible();
        for id in visible {
            if let Some(view) = self.pane_views.get(&id).cloned() {
                self.pane_views_notified.insert(id);
                view.update(cx, |_, cx| cx.notify());
            }
        }
    }

    fn sticky_prompt_key(&self, id: PaneId, cx: &App) -> Option<StickyPromptKey> {
        let host = self.layout.host(id);
        let session_id = self
            .layout
            .session(id)
            .or_else(|| self.live.get(&id).and_then(|l| l.pane.session()))?;
        if self.chat_bot(&(host.clone(), session_id)).is_some() {
            return None;
        }
        let sidebar_ref = self.sidebar.read(cx);
        if sidebar_ref
            .session_on(host, session_id)
            .is_some_and(super::sidebar::Session::agent_ended)
        {
            return None;
        }
        let history = sidebar_ref.session_prompt_history_on(host, session_id)?;
        let summary = history.single_line_summary()?;
        let now_ns = sidebar_ref.now_unix_ns();
        let latest_unix_ns = history.latest_unix_ns().unwrap_or(0);
        let age_text = (latest_unix_ns > 0)
            .then(|| krill_app_core::jump::format_age_ns(latest_unix_ns, now_ns));
        Some(StickyPromptKey {
            expanded: self.expanded_prompt_panes.contains(&id),
            total_turns: history.total_turns,
            turns_len: history.turns.len(),
            latest_unix_ns,
            age_text,
            summary,
        })
    }

    fn compute_pane_render_key(&self, id: PaneId, window: &Window, cx: &App) -> PaneRenderKey {
        let focused = self.layout.focused() == Some(id);
        let in_card = self.workspace_stage() == WorkspaceStage::CardStage;
        let focus_state = self.pane_focus_state(id, window, cx);
        let solid_cursor = focus_state.shows_solid_terminal_cursor();
        let is_split = self.layout.visible().len() > 1;
        let zoomed = self.layout.zoomed_pane() == Some(id);
        let any_zoomed = self.layout.zoomed_pane().is_some();
        let p = krill_app_core::ui::palette(cx);
        let (
            has_session,
            ended,
            connecting_past_grace,
            error,
            shown_ptr,
            scroll_offset,
            scrollback_len,
            selection,
            highlight,
            highlights_len,
            ime_marked,
            ime_pending,
        ) = match self.live.get(&id) {
            Some(l) => {
                let has_session = l.pane.session().is_some();
                let ended = has_session && (l.pane.is_cold() || l.pane.is_closed());
                let connecting_past_grace =
                    !has_session && l.error.is_none() && l.born.elapsed() >= CONNECTING_GRACE;
                let shown_ptr = if has_session {
                    Rc::as_ptr(&l.pane.shown()).addr()
                } else {
                    0
                };
                (
                    has_session,
                    ended,
                    connecting_past_grace,
                    l.error.clone(),
                    shown_ptr,
                    l.pane.scroll_offset(),
                    l.pane.scrollback_len(),
                    l.selection,
                    l.pane.highlight(),
                    l.pane.highlights().len(),
                    l.ime.marked_range_utf16(),
                    l.ime.pending().is_some(),
                )
            }
            None => (
                false, false, false, None, 0, 0, 0, None, None, 0, None, false,
            ),
        };
        PaneRenderKey {
            focused,
            in_card,
            focus_state,
            is_split,
            zoomed,
            any_zoomed,
            ended,
            has_session,
            connecting_past_grace,
            error,
            outcome_unknown: self.outcome_unknown.contains_key(&id),
            pane_title: self.layout.pane_title(id).map(str::to_owned),
            renaming: self.pane_rename.as_ref().is_some_and(|r| r.pane == id),
            host_badge: self.host_name_for_pane(id, cx),
            cursor_blink_hidden: solid_cursor && self.cursor_blink.as_ref().is_some_and(|b| b.1),
            terminal_theme: self.terminal_theme,
            palette_surface: (p.background, p.ring, p.border),
            opacity_pct: krill_app_core::settings::effective_terminal_opacity_pct(cx),
            cursor_setting: krill_app_core::settings::terminal_cursor(cx),
            veil_bits: krill_app_core::settings::unfocused_pane_veil(cx).to_bits(),
            font_pt: krill_app_core::settings::terminal_font_pt(cx),
            language: self.language,
            mouse_selects: self.selects(id, window.modifiers()),
            hover: self.path_hover(id),
            scrollbar_dragging: self.scrollbar_drag.is_some_and(|d| d.pane == id),
            sticky_prompt: self.sticky_prompt_key(id, cx),
            stale_account: self.stale_account_key(id, cx),
            shown_ptr,
            scroll_offset,
            scrollback_len,
            selection,
            highlight,
            highlights_len,
            ime_marked,
            ime_pending,
        }
    }

    pub(super) fn render_cached_pane(
        &mut self,
        id: PaneId,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        self.note_visible_pane(id);
        let key = self.compute_pane_render_key(id, window, cx);
        let existed = self.pane_views.contains_key(&id);
        let view = self
            .pane_views
            .entry(id)
            .or_insert_with(|| {
                let weak = cx.weak_entity();
                cx.new(|_| PaneView::new(weak, id))
            })
            .clone();
        let prev = self.pane_render_keys.insert(id, key.clone());
        if existed && prev.as_ref() != Some(&key) && self.pane_views_notified.insert(id) {
            let target = view.clone();
            cx.defer(move |cx| {
                target.update(cx, |_, cx| cx.notify());
            });
        }
        view.cached(StyleRefinement::default().size_full())
            .into_any_element()
    }
}
