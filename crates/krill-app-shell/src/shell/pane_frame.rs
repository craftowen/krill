use gpui::{
    AnyElement, App, Context, ElementId, Hsla, Pixels, SharedString, Window, div, prelude::*,
};
use krill_app_core::layout::{self, Axis, Branch, PaneId};

use super::{Drag, DragGhost, Shell, WindowRole};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WorkspaceStage {
    CardStage,
    Flush,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PaneFocusState {
    Active,
    Retained,
    Inactive,
}

impl PaneFocusState {
    #[must_use]
    pub(super) const fn shows_solid_terminal_cursor(self) -> bool {
        matches!(self, Self::Active)
    }

    /// 분할된 칸 중 입력을 받는 칸만 `ring`으로 강조한다. 칸이 하나면 고를 칸이 없고 포커스는
    /// 터미널 커서(채움·빈 칸)가 이미 보여 주므로 `border` 머리카락 선만 그린다.
    #[must_use]
    pub(super) const fn border_color(
        self,
        palette: &krill_app_core::ui::Palette,
        is_split: bool,
    ) -> Hsla {
        match self {
            Self::Active if is_split => palette.ring,
            Self::Active | Self::Retained | Self::Inactive => palette.border,
        }
    }

    #[must_use]
    pub(super) const fn debug_label(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Retained => "retained",
            Self::Inactive => "inactive",
        }
    }
}

#[must_use]
pub(super) fn render_card_stage(tree: AnyElement) -> AnyElement {
    div()
        .id("pane-card-stage")
        .debug_selector(|| "pane-card-stage".into())
        .size_full()
        .min_w_0()
        .min_h_0()
        .p(krill_app_core::ui::PANE_GAP)
        .child(tree)
        .into_any_element()
}

/// Computes the veil opacity for an unfocused split pane, returning `None` for single-pane,
/// focused, or zoomed panes or when the configured veil is `0.0`.
#[must_use]
pub(super) fn pane_veil_alpha(
    is_split: bool,
    focused: bool,
    zoomed: bool,
    configured_veil: f32,
) -> Option<f32> {
    if !is_split || focused || zoomed || !configured_veil.is_finite() || configured_veil <= 0.0 {
        return None;
    }
    Some(configured_veil.clamp(
        krill_app_core::settings::UNFOCUSED_PANE_VEIL_MIN,
        krill_app_core::settings::UNFOCUSED_PANE_VEIL_MAX,
    ))
}

/// Click-through veil overlay painted over unfocused split panes using the terminal background color.
#[must_use]
pub(super) fn render_pane_veil(id: PaneId, color: Hsla) -> AnyElement {
    let pane_num = id.get();
    div()
        .id(ElementId::Name(format!("pane-veil-{pane_num}").into()))
        .debug_selector(move || format!("pane-veil-{pane_num}"))
        .absolute()
        .inset_0()
        .bg(color)
        .into_any_element()
}

/// gpui paints `border_1` after children while `overflow_hidden` clips to an axis-aligned box,
/// so a single rounded card `div` paints `surface_bg` and strokes the 1px focus ring on top.
#[must_use]
pub(super) fn render_pane_card(
    id: PaneId,
    focus: PaneFocusState,
    is_split: bool,
    translucent: bool,
    palette: &krill_app_core::ui::Palette,
    surface_bg: Hsla,
    content: AnyElement,
) -> AnyElement {
    let pane_num = id.get();
    let label = focus.debug_label();
    let is_dark = krill_app_core::ui::is_dark_palette(palette);
    let card_border = if is_split && focus == PaneFocusState::Active {
        focus.border_color(palette, is_split)
    } else {
        krill_app_core::ui::smoked_glass_border(
            translucent,
            is_dark,
            focus.border_color(palette, is_split),
        )
    };
    div()
        .id(ElementId::Name(format!("pane-card-{pane_num}").into()))
        .debug_selector(move || format!("pane-card-{pane_num}-{label}"))
        .relative()
        .size_full()
        .min_w_0()
        .min_h_0()
        .rounded(krill_app_core::ui::RADIUS_SM)
        .border_1()
        .border_color(card_border)
        .bg(surface_bg)
        .overflow_hidden()
        .child(content)
        .when(translucent, |d| {
            d.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(gpui::px(1.))
                    .bg(krill_app_core::ui::smoked_glass_bevel(translucent, is_dark)),
            )
        })
        .into_any_element()
}

#[must_use]
pub(super) fn split_drag_ratio(cursor_pos: Pixels, split_start: Pixels, split_span: Pixels) -> f32 {
    let gutter_width = f32::from(krill_app_core::ui::PANE_GAP);
    let first_card_end = f32::from(cursor_pos) - 0.5 * gutter_width;
    let cards_span = (f32::from(split_span) - gutter_width).max(1.0);
    layout::drag_ratio(first_card_end, f32::from(split_start), cards_span)
}

#[must_use]
pub(super) fn split_gutter(
    mine: Vec<Branch>,
    axis: Axis,
    dragging: bool,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let p = krill_app_core::ui::palette(cx);
    let id = ElementId::Name(format!("split-{mine:?}").into());
    let selector_mine = mine.clone();
    let group_name = SharedString::from(format!("split-gutter-{mine:?}"));
    let pill_group = group_name.clone();
    let drag = Drag::Split(mine.clone());
    let drag_path = mine.clone();
    let reset_path = mine;
    let weak = cx.weak_entity();

    let pill = div()
        .rounded_full()
        .map(|d| match axis {
            Axis::Horizontal => d
                .w(krill_app_core::ui::SPLIT_GUTTER_PILL_THICKNESS)
                .h(krill_app_core::ui::SPLIT_GUTTER_PILL_LENGTH),
            Axis::Vertical => d
                .h(krill_app_core::ui::SPLIT_GUTTER_PILL_THICKNESS)
                .w(krill_app_core::ui::SPLIT_GUTTER_PILL_LENGTH),
        })
        .map(|d| {
            if dragging {
                d.bg(p.split_divider_strong)
            } else {
                d.bg(krill_app_core::ui::transparent())
                    .group_hover(pill_group, |s| s.bg(p.split_divider))
            }
        });

    div()
        .id(id)
        .debug_selector(move || format!("split-{selector_mine:?}"))
        .group(group_name)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .map(|d| match axis {
            Axis::Horizontal => d
                .w(krill_app_core::ui::PANE_GAP)
                .h_full()
                .cursor_col_resize(),
            Axis::Vertical => d
                .h(krill_app_core::ui::PANE_GAP)
                .w_full()
                .flex_col()
                .cursor_row_resize(),
        })
        .child(pill)
        .on_drag(drag, move |_, _, _, cx| {
            let path = drag_path.clone();
            weak.update(cx, |this, cx| {
                this.active_split_drag = Some(path);
                cx.notify();
            })
            .ok();
            cx.new(|_| DragGhost)
        })
        .on_click(cx.listener(move |this, e: &gpui::ClickEvent, _, cx| {
            if e.click_count() < 2 {
                return;
            }
            let path = reset_path.clone();
            this.change(false, cx, move |l| l.set_ratio(&path, 0.5));
            this.save();
        }))
        .into_any_element()
}

impl Shell {
    #[must_use]
    pub(super) fn workspace_stage(&self) -> WorkspaceStage {
        // Orca bot chat pages render flush on `--chat-canvas` with no rounded outer card border.
        if self.focused_bot().is_some() || self.focused_bot_group().is_some() {
            return WorkspaceStage::Flush;
        }
        if self.role == WindowRole::Main && !self.layout.tabs().is_empty() {
            WorkspaceStage::CardStage
        } else {
            WorkspaceStage::Flush
        }
    }

    pub(super) fn flush_pending_pane_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_chat_focus(window, cx);
    }

    #[must_use]
    pub(super) fn has_workspace_focus_blocker(&self, cx: &App) -> bool {
        self.modal.is_some()
            || self.dashboard.is_some()
            || self.diff.read(cx).has_center_diff()
            || self.onboarding.is_some()
            || self.jump.is_some()
            || self.files.has_quick_open()
            || self.tab_rename.is_some()
            || self.pane_rename.is_some()
            || self.add_project.is_some()
            || self.continue_session.is_some()
            || self.confirm_close_tab.is_some()
            || self.pending_running_close.is_some()
            || self.session_switch.is_some()
            || self.tab_context_menu.is_some()
            || self.has_dialog_or_viewer_overlay()
    }

    #[must_use]
    pub(super) fn has_side_panel_focus(&self, window: &Window, cx: &App) -> bool {
        self.side_panel_focus.contains_focused(window, cx)
    }

    #[must_use]
    pub(super) fn pane_focus_state(&self, id: PaneId, window: &Window, cx: &App) -> PaneFocusState {
        if self.layout.focused() != Some(id) {
            return PaneFocusState::Inactive;
        }
        if !window.is_window_active()
            || !self.security.is_window_active()
            || self.has_workspace_focus_blocker(cx)
        {
            return PaneFocusState::Retained;
        }
        let owns_focus = if self.layout.file(id).is_some() {
            if self.file_pane_uses_editor_focus(id) {
                self.file_editor_has_focus(id, window, cx)
            } else {
                self.focus.is_focused(window)
            }
        } else if self.is_split_launcher(id) {
            self.split_launcher_has_focus(id, window, cx) || self.focus.is_focused(window)
        } else if self.is_group_pane(id) {
            self.group_pane_has_focus(id, window, cx) || self.focus.is_focused(window)
        } else if self.is_pane_chat_view(id, cx) {
            self.chat_pane_has_focus(id, window, cx) || self.focus.is_focused(window)
        } else {
            self.focus.is_focused(window)
        };
        if owns_focus {
            PaneFocusState::Active
        } else {
            PaneFocusState::Retained
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PaneFocusState;
    use gpui_component::ThemeMode;

    #[test]
    fn focus_ring_only_marks_the_active_pane_of_a_split() {
        let p = krill_app_core::ui::palette_for(ThemeMode::Dark);
        assert_eq!(PaneFocusState::Active.border_color(p, true), p.ring);
        assert_eq!(PaneFocusState::Active.border_color(p, false), p.border);
        assert_eq!(PaneFocusState::Retained.border_color(p, true), p.border);
        assert_eq!(PaneFocusState::Inactive.border_color(p, true), p.border);
    }
}
