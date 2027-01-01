//! Orca 디자인 시스템 기반 공용 UI 프리미티브(카드·행·라벨·컨트롤·키캡·배지·오류 배너·모달 배경).
//!
//! 구조와 시각 규칙은 `.ref/orca/docs/STYLEGUIDE.md`,
//! `.ref/orca/src/renderer/src/components/settings/SettingsFormControls.tsx`,
//! `.ref/orca/src/renderer/src/components/ShortcutKeyCombo.tsx`,
//! `.ref/orca/src/renderer/src/components/ui/{button,badge,card,dialog}.tsx`를 참고해 순수 Rust/gpui로 옮겼다.
//! 출처·저작권: Copyright (c) 2026 Lovecast Inc. (MIT License, `.ref/orca/LICENSE`).

use gpui::{
    Deferred, Div, ElementId, FontWeight, Hsla, IntoElement, Pixels, SharedString, Stateful,
    Styled as _, anchored, deferred, div, point, prelude::*, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{Selectable as _, Sizable as _};

use super::theme::{
    FONT_MONO, MODAL_BACKDROP, Palette, RADIUS_MD, RADIUS_SM, RADIUS_XS, SPACE_2, SPACE_4,
    SWITCH_COMPACT_HEIGHT, SWITCH_COMPACT_THUMB, SWITCH_COMPACT_WIDTH, SWITCH_HEIGHT, SWITCH_THUMB,
    SWITCH_WIDTH, TEXT_2XS, TEXT_SM, TEXT_XS,
};

/// 테두리 있는 카드(섹션·그룹 내용 묶음, Orca `Card` / `Inset hairline` 대응).
///
/// `w_full().min_w_0()`을 기본 포함해 부모 열을 채우면서 내부 긴 텍스트·자식 요소 때문에
/// 부모 폭 밖으로 넘치지 않게 한다(OWE-793).
pub fn card(p: &Palette) -> Div {
    div()
        .w_full()
        .min_w_0()
        .p_3()
        .rounded(RADIUS_MD)
        .bg(p.card)
        .border_1()
        .border_color(p.border)
}

/// 2열 설정·폼 행(Orca `SettingsRow` 대응): 왼쪽 [`label`], 오른쪽 [`controls`].
pub fn row(p: &Palette) -> Div {
    card(p)
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_3()
}

/// 관련 행을 구분선으로 이은 한 장의 카드(얇은 묶음). 행마다 [`group_row`]를 넘기면 사이 구분선은 여기서 그린다.
pub fn group(p: &Palette, rows: impl IntoIterator<Item = impl IntoElement>) -> Div {
    let mut group = div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .rounded(RADIUS_MD)
        .bg(p.card)
        .border_1()
        .border_color(p.border)
        .overflow_hidden();
    for (i, row) in rows.into_iter().enumerate() {
        if i > 0 {
            group = group.child(div().flex_none().h_px().bg(p.border));
        }
        group = group.child(row);
    }
    group
}

/// [`group`] 안의 2열 행. [`row`]와 문법이 같고 바탕과 테두리만 없다.
pub fn group_row() -> Div {
    div()
        .w_full()
        .min_w_0()
        .p_3()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_3()
}

/// [`label`]의 선택 설명 인자 변환 트레이트.
///
/// `Option<&'static str>`(`None` 또는 `Some("...")`)과 동적 문자열(`String`, `SharedString`)을
/// 모두 받아 정적 설정 행과 동적 목록 행(스킬 카드 등)이 같은 2열 라벨 프리미티브를 쓰게 한다(OWE-793).
pub trait LabelDesc {
    fn into_label_desc(self) -> Option<SharedString>;
}

impl LabelDesc for Option<&'static str> {
    fn into_label_desc(self) -> Option<SharedString> {
        self.map(SharedString::from)
    }
}

impl LabelDesc for &'static str {
    fn into_label_desc(self) -> Option<SharedString> {
        (!self.is_empty()).then(|| SharedString::from(self))
    }
}

impl LabelDesc for String {
    fn into_label_desc(self) -> Option<SharedString> {
        (!self.is_empty()).then(|| SharedString::from(self))
    }
}

impl LabelDesc for SharedString {
    fn into_label_desc(self) -> Option<SharedString> {
        (!self.is_empty()).then_some(self)
    }
}

/// 2열 행의 왼쪽 라벨 열(제목 + 선택 설명).
///
/// 행(`justify_between`) 안의 텍스트 열은 flex 기준 폭이 내용 폭이 아니라 0에 가깝게 잡히고,
/// `min_w_0`만 주면 자동 최소 폭마저 사라져 폭 0px로 무너진다. 따라서 라벨 열은 반드시
/// `flex_1().min_w_0()`로 남는 폭을 차지하고, 오른쪽 컨트롤 묶음은 [`controls`]로 `flex_none` 처리한다.
pub fn label(p: &Palette, title: impl Into<SharedString>, desc: impl LabelDesc) -> Div {
    let title: SharedString = title.into();
    let desc = desc.into_label_desc();
    div()
        .flex_1()
        .min_w_0()
        .min_w(px(180.))
        .flex()
        .flex_col()
        .gap_0p5()
        .child(
            div()
                .min_w_0()
                .flex()
                .items_center()
                .gap_1p5()
                .text_size(TEXT_SM)
                .font_weight(FontWeight::MEDIUM)
                .child(
                    div()
                        .min_w_0()
                        .flex_shrink_1()
                        .overflow_hidden()
                        .child(title),
                ),
        )
        .children(desc.map(|desc| {
            div()
                .min_w_0()
                .text_size(TEXT_XS)
                .text_color(p.muted_foreground)
                .child(desc)
        }))
}

/// 세로 스택 입력 폼(대화상자 등)에서 `<Input>` 위에 놓는 필드 라벨과 선택 꼬리표.
pub fn field_label(name: &'static str, optional: Option<&'static str>, p: &Palette) -> Div {
    div()
        .flex()
        .flex_wrap()
        .gap_1()
        .text_size(TEXT_XS)
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.muted_foreground)
        .child(name)
        .children(optional.map(|opt| div().opacity(0.7).child(opt)))
}

/// 2열 행의 오른쪽 컨트롤 묶음(`shrink-0` / `flex_none`). 라벨 열에 밀려 줄어들지 않는다.
pub fn controls() -> Div {
    div()
        .flex_none()
        .min_w_0()
        .max_w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_1p5()
}

/// 카드가 아닌 섹션 머리글(Orca `SettingsSubsectionHeader` 대응).
pub fn section_title(p: &Palette, id: &'static str, title: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.into())
        .pt_2()
        .pb_1()
        .border_b_1()
        .border_color(p.border)
        .text_size(TEXT_SM)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.muted_foreground)
        .child(title)
}

/// 대표 긍정 주 동작 버튼(전체 설치·모두 자동 설정·저장 등, Orca `Button variant="default" size="sm"` 대응, OWE-793).
pub fn primary(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    Button::new(id).small().primary().label(label)
}

/// 보조 동작 버튼(개별 설치·파일 열기·가져오기·복사 등, Orca `Button variant="outline" size="sm"` 대응).
pub fn secondary(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    Button::new(id).small().outline().label(label)
}

/// 가벼운 부가·취소·초기화 동작 버튼(Orca `Button variant="ghost" size="sm"` 대응, OWE-793).
pub fn ghost(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    Button::new(id).small().ghost().label(label)
}

/// 불리언(켜기/끄기) 토글 스위치(Orca `SettingsSwitch` / `ui/switch.tsx` 대응).
///
/// 슬림 알약 트랙(32×18px)과 원형 썸(14px)으로 현재 활성 상태와 클릭 시 반전 동작을 표현한다.
pub fn switch(
    p: &Palette,
    id: impl Into<SharedString>,
    checked: bool,
    disabled: bool,
    on_toggle: impl Fn(bool, &mut gpui::Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    switch_sized(
        p,
        id,
        checked,
        disabled,
        SWITCH_WIDTH,
        SWITCH_HEIGHT,
        SWITCH_THUMB,
        on_toggle,
    )
}

/// 콤팩트 불리언 토글 스위치(Orca `Switch size="sm"` `24×14px` / `10px` 썸 대응).
pub fn switch_compact(
    p: &Palette,
    id: impl Into<SharedString>,
    checked: bool,
    disabled: bool,
    on_toggle: impl Fn(bool, &mut gpui::Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    switch_sized(
        p,
        id,
        checked,
        disabled,
        SWITCH_COMPACT_WIDTH,
        SWITCH_COMPACT_HEIGHT,
        SWITCH_COMPACT_THUMB,
        on_toggle,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "shared switch primitive parameterized by Orca default vs compact size"
)]
fn switch_sized(
    p: &Palette,
    id: impl Into<SharedString>,
    checked: bool,
    disabled: bool,
    width: Pixels,
    height: Pixels,
    thumb: Pixels,
    on_toggle: impl Fn(bool, &mut gpui::Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    let id: SharedString = id.into();
    let selector = id.clone();
    let thumb_id: SharedString = format!("{id}-thumb").into();
    let thumb_selector = thumb_id.clone();
    let track_bg = if checked { p.primary } else { p.input };
    let track_border = if checked {
        p.primary
    } else {
        super::theme::TRANSPARENT
    };
    let hover_bg = if checked {
        p.primary.opacity(0.88)
    } else {
        p.foreground.opacity(0.22)
    };
    let active_bg = if checked {
        p.primary.opacity(0.75)
    } else {
        p.foreground.opacity(0.28)
    };
    let thumb_bg = if checked {
        p.primary_foreground
    } else if p.is_dark() {
        p.foreground.opacity(0.9)
    } else {
        p.background
    };
    div()
        .id(ElementId::Name(id.clone()))
        .debug_selector(move || selector.to_string())
        .role(gpui::Role::Switch)
        .aria_label(id)
        .aria_toggled(if checked {
            gpui::Toggled::True
        } else {
            gpui::Toggled::False
        })
        .flex_none()
        .w(width)
        .h(height)
        .p(px(1.))
        .rounded_full()
        .border_1()
        .border_color(track_border)
        .bg(track_bg)
        .flex()
        .items_center()
        .when(checked, Styled::justify_end)
        .when(!checked, Styled::justify_start)
        .when(disabled, |d| {
            d.opacity(0.5)
                .cursor_default()
                .aria_description(crate::i18n::catalog::general::CONTROL_UNAVAILABLE.get())
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        })
        .when(!disabled, |d| {
            d.tab_index(0)
                .cursor_pointer()
                .focus_visible(|s| s.border_color(p.ring))
                .hover(|s| {
                    s.bg(hover_bg)
                        .border_color(if checked { hover_bg } else { p.ring })
                })
                .active(|s| s.bg(active_bg))
                .on_click(move |_, window, cx| on_toggle(!checked, window, cx))
        })
        .child(
            div()
                .id(ElementId::Name(thumb_id))
                .debug_selector(move || thumb_selector.to_string())
                .size(thumb)
                .rounded_full()
                .bg(thumb_bg),
        )
}

/// Orca `formatShortTimeAgo` (`src/renderer/src/lib/short-time-ago.ts` 1:1):
/// 콤팩트 상대 시각(`now`, `13m`, `1h`, `18h`, `1d`, `2w`, `3mo`, `1y`).
#[must_use]
pub fn format_short_time_ago(ts_ms: u64, now_ms: u64) -> String {
    format_short_time_ago_secs(ts_ms / 1000, now_ms / 1000)
}

/// 초 단위 타임스탬프용 Orca 콤팩트 상대 시각(`now`, `13m`, `1h`, `1d`, `2w`, `3mo`, `1y`).
/// 로케일 인식 포맷은 [`format_short_time_ago_secs_localized`] 또는
/// [`format_short_time_ago_secs_in`]을 사용한다.
#[must_use]
pub fn format_short_time_ago_secs(ts_secs: u64, now_secs: u64) -> String {
    format_short_time_ago_secs_in(ts_secs, now_secs, crate::i18n::Language::En)
}

/// 현재 앱 언어로 초 단위 상대 시각(`방금`/`now`, `13분`/`13m`, `1시간`/`1h` 등)을 포맷한다.
#[must_use]
pub fn format_short_time_ago_secs_localized(ts_secs: u64, now_secs: u64) -> String {
    format_short_time_ago_secs_in(ts_secs, now_secs, crate::i18n::language())
}

/// 지정 언어의 콤팩트 상대 시각을 포맷한다.
#[must_use]
pub fn format_short_time_ago_secs_in(
    ts_secs: u64,
    now_secs: u64,
    lang: crate::i18n::Language,
) -> String {
    use crate::i18n::catalog::chat as ctext;
    let diff = now_secs.saturating_sub(ts_secs);
    let mins = diff / 60;
    if mins < 1 {
        return ctext::SHORT_AGO_NOW.in_language(lang).to_owned();
    }
    if mins < 60 {
        return ctext::SHORT_AGO_MINUTES.format_in(lang, &[("n", &mins.to_string())]);
    }
    let hours = mins / 60;
    if hours < 24 {
        return ctext::SHORT_AGO_HOURS.format_in(lang, &[("n", &hours.to_string())]);
    }
    let days = hours / 24;
    if days < 7 {
        return ctext::SHORT_AGO_DAYS.format_in(lang, &[("n", &days.to_string())]);
    }
    if days < 30 {
        let weeks = days / 7;
        return ctext::SHORT_AGO_WEEKS.format_in(lang, &[("n", &weeks.to_string())]);
    }
    if days < 365 {
        let months = (days / 30).min(11);
        return ctext::SHORT_AGO_MONTHS.format_in(lang, &[("n", &months.to_string())]);
    }
    let years = days / 365;
    ctext::SHORT_AGO_YEARS.format_in(lang, &[("n", &years.to_string())])
}

/// 다중 선택지(2~4개) 세그먼트 컨트롤 트랙(Orca `SegmentedControl` 대응, OWE-793).
///
/// 개별 버튼이 흩어져 보이지 않도록 테두리 있는 트랙 안에 선택지([`segment`])들을 묶는다.
pub fn segmented_control(p: &Palette, items: impl IntoIterator<Item = impl IntoElement>) -> Div {
    div()
        .flex_none()
        .min_w_0()
        .max_w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_0p5()
        .p(px(2.))
        .rounded(RADIUS_SM)
        .bg(p.background.opacity(0.5))
        .border_1()
        .border_color(p.border)
        .children(items)
}

/// [`segmented_control`] 안에 들어가는 개별 선택지 버튼(Orca `SettingsSegmentedControl` 대응, OWE-793).
///
/// 활성 항목은 `accent` 바탕 + `accent_foreground` + `MEDIUM`, 비활성 항목은 `muted_foreground` 글자만
/// 있는 `ghost`다. 활성 항목을 `primary`(흰 채움)로 그리면 같은 화면의 주 동작 버튼과 무게가 겹친다.
///
/// OWE-856: `toggled`는 접근성 메타데이터에만 반영되고(스타일 불변), 선택 상태를
/// 보조 기술에 알린다.
pub fn segment(
    p: &Palette,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
) -> Button {
    let btn = Button::new(id)
        .small()
        .ghost()
        .rounded(RADIUS_XS)
        .label(label)
        .toggled(active);
    if active {
        btn.selected(true)
            .bg(p.accent)
            .text_color(p.accent_foreground)
            .font_weight(FontWeight::MEDIUM)
    } else {
        btn.text_color(p.muted_foreground)
    }
}

/// 두 문구 중 넓은 쪽의 공간을 항상 예약하는 버튼(STYLEGUIDE §7.3).
///
/// 스타일·크기·아이콘은 반환한 버튼에 지정한다. 숨긴 문구는 레이아웃에만 참여하고
/// 그리지 않는다. 셀·텍스트에 접근성 역할과 ID를 주지 않아 별도 노드를 만들지 않으며,
/// 버튼의 접근성 라벨은 현재 보이는 문구와 일치한다.
pub fn button_with_reserved_label(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    alternate: impl Into<SharedString>,
    alternate_active: bool,
) -> Button {
    let label = label.into();
    let alternate = alternate.into();
    let cell = |text: SharedString, shown: bool| {
        div()
            .row_start(1)
            .col_start(1)
            .flex()
            .justify_center()
            .when(!shown, Styled::invisible)
            .child(text)
    };
    Button::new(id)
        .accessibility_label(if alternate_active {
            alternate.clone()
        } else {
            label.clone()
        })
        .child(
            div()
                .grid()
                .child(cell(label, !alternate_active))
                .child(cell(alternate, alternate_active)),
        )
}

/// 2단계 확인이 있는 파괴적 동작 버튼(Orca UX Rule 1 공간 사전 예약 적용).
///
/// 기본 문구(`label`)와 무장 문구(`confirm`)를 같은 1×1 grid 칸에 겹쳐 그려 폭을 넓은 쪽으로 고정한다.
/// 무장(`armed`) 상태가 되어도 버튼 폭이 변하지 않아 옆 버튼을 덮거나 밀어내지 않는다.
pub fn danger_confirm(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    confirm: impl Into<SharedString>,
    armed: bool,
) -> Button {
    button_with_reserved_label(id, label, confirm, armed)
        .small()
        .danger()
}

/// 단축키 조합을 키캡 모양으로 그린다(Orca `ShortcutKeyCombo` / `KeyCap` 대응).
pub fn keycap(p: &Palette, keys: impl Into<SharedString>) -> Div {
    div()
        .px_1p5()
        .py(px(1.))
        .rounded(RADIUS_XS)
        .bg(p.muted)
        .border_1()
        .border_color(p.border)
        .font_family(FONT_MONO)
        .text_size(TEXT_XS)
        .child(keys.into())
}

/// 상태 알약 배지 톤(Orca `SettingsBadge` / `Badge` 대응).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgeTone {
    Neutral,
    Accent,
    Muted,
    Success,
    Warning,
    Destructive,
}

impl BadgeTone {
    /// 주어진 팔레트에서 `(배경색, 테두리색, 글자색)` 3원소를 돌려준다.
    #[must_use]
    pub fn colors(self, p: &Palette) -> (Hsla, Hsla, Hsla) {
        match self {
            Self::Neutral => (
                p.background.opacity(0.5),
                p.border.opacity(0.5),
                p.foreground.opacity(0.8),
            ),
            Self::Accent => (
                p.foreground.opacity(0.10),
                p.foreground.opacity(0.20),
                p.foreground,
            ),
            Self::Muted => (
                p.muted.opacity(0.30),
                p.border.opacity(0.40),
                p.muted_foreground,
            ),
            Self::Success => (p.success.opacity(0.12), p.success.opacity(0.30), p.success),
            Self::Warning => (p.warning.opacity(0.12), p.warning.opacity(0.30), p.warning),
            Self::Destructive => (
                p.destructive.opacity(0.12),
                p.destructive.opacity(0.30),
                p.destructive,
            ),
        }
    }
}

/// 시맨틱 상태 알약 배지(Orca `SettingsBadge` 대응).
pub fn badge(p: &Palette, tone: BadgeTone, text: impl Into<SharedString>) -> Div {
    let (bg, border, fg) = tone.colors(p);
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap_1()
        .px_1p5()
        .py_0p5()
        .rounded_full()
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_size(TEXT_2XS)
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .child(text.into())
}

/// 인라인 오류 상자(Orca `border-destructive/30 bg-destructive/10 text-destructive` 대응).
pub fn error_banner(p: &Palette, message: impl Into<SharedString>) -> Div {
    div()
        .px_3()
        .py_2()
        .rounded(RADIUS_SM)
        .border_1()
        .border_color(p.destructive.opacity(0.3))
        .bg(p.destructive.opacity(0.1))
        .text_size(TEXT_XS)
        .text_color(p.destructive)
        // 버튼을 곁들인 가로 배치에서도 긴 이유가 버튼을 밀어내지 않고 줄바꿈된다.
        .child(div().flex_1().min_w_0().child(message.into()))
}

/// 창 전체를 덮는 중앙 정렬 모달 오버레이(Orca `DialogOverlay` `fixed inset-0 bg-black/55` 대응).
/// 메인 창 위 큰 모달(설정, 아티팩트, 자동화)의 크기. 작은 창에서는 가장자리 8px을 남기고 줄어든다.
#[must_use]
pub fn page_modal_size(viewport: gpui::Size<Pixels>) -> gpui::Size<Pixels> {
    gpui::size(
        (viewport.width - SPACE_4 * 4.)
            .clamp(px(680.), px(1080.))
            .min(viewport.width - SPACE_2 * 2.),
        (viewport.height - SPACE_4 * 4.)
            .clamp(px(480.), px(760.))
            .min(viewport.height - SPACE_2 * 2.),
    )
}

pub fn modal_backdrop(viewport: gpui::Size<Pixels>, content: impl IntoElement) -> Deferred {
    deferred(
        anchored().position(point(px(0.), px(0.))).child(
            div()
                .w(viewport.width)
                .h(viewport.height)
                .occlude()
                .bg(MODAL_BACKDROP)
                .flex()
                .items_center()
                .justify_center()
                .child(content),
        ),
    )
    .with_priority(1)
}

/// `gpui_component::Root` 없이도 동작하는 모달의 Tab/Shift-Tab 포커스 범위.
/// 원래 요소를 그대로 반환하므로 대화상자의 역할·이름도 접근성 트리에 남는다.
pub fn modal_focus_scope<E>(content: E, focus: &gpui::FocusHandle) -> E
where
    E: StatefulInteractiveElement + 'static,
{
    let scope = focus.clone();
    content
        .track_focus(focus)
        .tab_group()
        .capture_key_down(move |event, window, cx| {
            let modifiers = event.keystroke.modifiers;
            if event.keystroke.key != "tab"
                || modifiers.control
                || modifiers.alt
                || modifiers.platform
                || modifiers.function
            {
                return;
            }
            cx.stop_propagation();
            window.prevent_default();
            let advance = |window: &mut gpui::Window, cx: &mut gpui::App| {
                if modifiers.shift {
                    window.focus_prev(cx);
                } else {
                    window.focus_next(cx);
                }
            };
            advance(window, cx);
            let first = window.focused(cx);
            while !scope.contains_focused(window, cx) {
                advance(window, cx);
                if window.focused(cx) == first {
                    window.focus(&scope, cx);
                    break;
                }
            }
        })
}

/// 상태바·툴바 요소의 마우스 오버 툴팁 뷰를 생성한다(OWE-788).
///
/// `gpui_base::Root` 없이 `Shell`을 루트로 여는 창에서도 GPUI 기본 툴팁 파이프라인으로 그려지며,
/// 테스트에서는 `tooltip:{id}` 및 `tooltip-text:{id}:{text}` 선택자로 노출 여부와 문구를 검증한다.
pub fn tooltip_view(
    id: impl Into<SharedString>,
    text: impl Into<SharedString>,
    window: &mut gpui::Window,
    cx: &mut gpui::App,
) -> gpui::AnyView {
    let id: SharedString = id.into();
    let text: SharedString = text.into();
    gpui_component::tooltip::Tooltip::element(move |_, _| {
        let id = id.clone();
        let text = text.clone();
        let text_id = id.clone();
        let text_val = text.clone();
        div().debug_selector(move || format!("tooltip:{id}")).child(
            div()
                .debug_selector(move || format!("tooltip-text:{text_id}:{text_val}"))
                .child(text),
        )
    })
    .build(window, cx)
}

/// [`Button`]에 GPUI 기본 마우스 오버 툴팁과 접근성 라벨을 함께 연결한다(OWE-788).
pub fn button_with_tooltip(
    mut button: Button,
    id: impl Into<SharedString>,
    text: impl Into<SharedString>,
) -> Button {
    let id: SharedString = id.into();
    let text: SharedString = text.into();
    let tip_id = id;
    let tip_text = text.clone();
    button
        .interactivity()
        .tooltip(move |window, cx| tooltip_view(tip_id.clone(), tip_text.clone(), window, cx));
    button.tooltip(text.clone()).accessibility_label(text)
}

/// OWE-851: 메뉴가 열려 있는 동안(`on == false`)은 호버 툴팁을 달지 않고 접근성
/// 라벨만 둔다. 열린 팝오버 하단 글자를 툴팁이 가리는 문제를 막는다.
pub fn button_with_tooltip_when(
    on: bool,
    button: Button,
    id: impl Into<SharedString>,
    text: impl Into<SharedString>,
) -> Button {
    if on {
        button_with_tooltip(button, id, text)
    } else {
        button.accessibility_label(text.into())
    }
}

/// 사이드바 세션 행·상단 탭 호버 시 표시할 구조화된 멀티라인 세션 맥락 카드 명세(제안 B).
#[derive(Debug, Clone)]
pub struct SessionHoverCardSpec {
    pub id: SharedString,
    pub title: SharedString,
    pub agent: SharedString,
    pub state_line: SharedString,
    pub total_turns: u32,
    pub last_prompt: Option<SharedString>,
    pub last_prompt_age: Option<SharedString>,
    pub prev_turn: Option<(u32, SharedString)>,
}

/// 사이드바 세션 행 및 상단 탭의 구조화된 멀티라인 호버 카드 뷰를 생성한다(제안 B).
pub fn session_hover_card_view(
    spec: SessionHoverCardSpec,
    window: &mut gpui::Window,
    cx: &mut gpui::App,
) -> gpui::AnyView {
    gpui_component::tooltip::Tooltip::element(move |_, cx| {
        let p = super::theme::palette(cx);
        let id = spec.id.clone();
        let title = spec.title.clone();
        let title_id = id.clone();
        let title_val = title.clone();
        let header_meta = if spec.agent.is_empty() {
            spec.state_line.clone()
        } else if spec.state_line.is_empty() {
            spec.agent.clone()
        } else {
            format!("{} · {}", spec.agent, spec.state_line).into()
        };
        let total_turns = spec.total_turns;
        let turn_id = id.clone();

        div()
            .debug_selector(move || format!("tooltip:{id}"))
            .max_w(px(340.))
            .min_w(px(210.))
            .flex()
            .flex_col()
            .gap_1p5()
            .py_0p5()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(TEXT_2XS)
                            .text_color(p.muted_foreground)
                            .child(header_meta),
                    )
                    .when(total_turns > 0, |d| {
                        let turn_label = crate::i18n::catalog::sidebar::TURN_BADGE
                            .format(&[("n", &total_turns.to_string())]);
                        d.child(
                            badge(p, BadgeTone::Accent, turn_label).debug_selector(move || {
                                format!("tooltip-turn:{turn_id}:{total_turns}")
                            }),
                        )
                    }),
            )
            .child(
                div()
                    .debug_selector(move || format!("tooltip-title:{title_id}:{title_val}"))
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(TEXT_XS)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.popover_foreground)
                    .child(title),
            )
            .when_some(spec.last_prompt.clone(), |d, prompt| {
                let prompt_box_id = spec.id.clone();
                let prompt_text_id = spec.id.clone();
                let prompt_text_val = prompt.clone();
                let age = spec.last_prompt_age.clone();
                d.child(
                    div()
                        .debug_selector(move || format!("tooltip-last-prompt:{prompt_box_id}"))
                        .w_full()
                        .min_w_0()
                        .px_2()
                        .py_1p5()
                        .rounded(RADIUS_SM)
                        .bg(p.accent.opacity(0.45))
                        .border_1()
                        .border_color(p.border)
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .text_size(TEXT_2XS)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.muted_foreground)
                                .child(crate::i18n::catalog::sidebar::LAST_PROMPT_LABEL.get())
                                .when_some(age, gpui::ParentElement::child),
                        )
                        .child(
                            div()
                                .debug_selector(move || {
                                    format!(
                                        "tooltip-prompt-text:{prompt_text_id}:{prompt_text_val}"
                                    )
                                })
                                .min_w_0()
                                .whitespace_normal()
                                .text_size(TEXT_XS)
                                .text_color(p.popover_foreground)
                                .child(prompt),
                        ),
                )
            })
            .when_some(spec.prev_turn.clone(), |d, (prev_num, prev_text)| {
                let prev_id = spec.id.clone();
                let prev_turn_badge = crate::i18n::catalog::sidebar::TURN_BADGE
                    .format(&[("n", &prev_num.to_string())]);
                let single_line_prev = prev_text.split_whitespace().collect::<Vec<_>>().join(" ");
                let summary = format!(
                    "{} ({prev_turn_badge}): \"{single_line_prev}\"",
                    crate::i18n::catalog::sidebar::PREV_PROMPT_PREFIX.get()
                );
                d.child(
                    div()
                        .debug_selector(move || format!("tooltip-prev-prompt:{prev_id}"))
                        .min_w_0()
                        .truncate()
                        .text_size(TEXT_2XS)
                        .text_color(p.muted_foreground)
                        .child(summary),
                )
            })
    })
    .build(window, cx)
}

#[derive(Default)]
struct TitlebarActionStats {
    double_clicks: u64,
    window_moves: u64,
}

impl gpui::Global for TitlebarActionStats {}

/// 지금까지 macOS 투명 제목 표시줄 더블클릭으로 네이티브 창 확대/최소화를 호출한 횟수(테스트 검증용).
#[must_use]
pub fn titlebar_double_click_count(cx: &gpui::App) -> u64 {
    cx.try_global::<TitlebarActionStats>()
        .map_or(0, |stats| stats.double_clicks)
}

/// 지금까지 macOS 투명 제목 표시줄 드래그로 네이티브 창 이동을 시작한 횟수(테스트 검증용).
#[must_use]
pub fn titlebar_window_move_count(cx: &gpui::App) -> u64 {
    cx.try_global::<TitlebarActionStats>()
        .map_or(0, |stats| stats.window_moves)
}

#[cfg(target_os = "macos")]
#[derive(Default)]
struct TitlebarPointerState {
    active: Option<(gpui::WindowId, ElementId, TitlebarPress)>,
}

#[cfg(target_os = "macos")]
impl gpui::Global for TitlebarPointerState {}

#[cfg(target_os = "macos")]
#[derive(Clone, Copy, PartialEq)]
enum TitlebarPress {
    DragCandidate(gpui::Point<Pixels>),
    DoubleClick(gpui::Point<Pixels>),
}

#[cfg(target_os = "macos")]
const TITLEBAR_DRAG_THRESHOLD_PX: f64 = 2.0;

#[cfg(target_os = "macos")]
const TITLEBAR_DOUBLE_CLICK_SLOP_PX: f64 = 8.0;

#[cfg(target_os = "macos")]
fn clear_titlebar_press_if_matches(window_id: gpui::WindowId, key: &ElementId, cx: &mut gpui::App) {
    if cx.has_global::<TitlebarPointerState>() {
        let state = cx.global_mut::<TitlebarPointerState>();
        if matches!(&state.active, Some((w, k, _)) if *w == window_id && k == key) {
            state.active = None;
        }
    }
}

#[cfg(target_os = "macos")]
fn record_titlebar_double_click(cx: &mut gpui::App) {
    if !cx.has_global::<TitlebarActionStats>() {
        cx.set_global(TitlebarActionStats::default());
    }
    let stats = cx.global_mut::<TitlebarActionStats>();
    stats.double_clicks = stats.double_clicks.saturating_add(1);
}

#[cfg(target_os = "macos")]
fn record_titlebar_window_move(cx: &mut gpui::App) {
    if !cx.has_global::<TitlebarActionStats>() {
        cx.set_global(TitlebarActionStats::default());
    }
    let stats = cx.global_mut::<TitlebarActionStats>();
    stats.window_moves = stats.window_moves.saturating_add(1);
}

#[cfg(target_os = "macos")]
fn perform_titlebar_double_click(window: &mut gpui::Window, cx: &mut gpui::App) {
    if window.is_fullscreen() || window.is_simple_fullscreen() {
        return;
    }
    record_titlebar_double_click(cx);
    window.titlebar_double_click();
}

#[cfg(target_os = "macos")]
fn start_titlebar_window_move(window: &mut gpui::Window, cx: &mut gpui::App) {
    if window.is_fullscreen() || window.is_simple_fullscreen() {
        return;
    }
    record_titlebar_window_move(cx);
    // `TestWindow::start_window_move` panics with `unimplemented!()`; only call the native
    // window drag when backed by a real OS window handle.
    if raw_window_handle::HasWindowHandle::window_handle(window).is_ok() {
        window.start_window_move();
    }
}

/// macOS 투명 제목 표시줄 영역에 창 드래그와 네이티브 더블클릭 동작(`AppleActionOnDoubleClick`)을 붙인다.
///
/// 제목 표시줄 안의 인터랙티브 자식(버튼·탭·드롭다운 등)은 `block_mouse_except_scroll`이나
/// `window.prevent_default()`로 이벤트를 막아 오작동하지 않게 한다. Windows·Linux는 OS 기본
/// 제목 표시줄을 쓰므로 요소를 그대로 돌려준다.
///
/// `window.use_keyed_state` 대신 `App` 전역 상태를 써서 렌더 패스 밖에서 호출되는 단위 테스트
/// 헬퍼(예: `render_bot_panel` 직접 호출)에서도 안전하게 동작한다.
#[cfg_attr(
    not(target_os = "macos"),
    expect(
        clippy::needless_pass_by_value,
        reason = "macOS consumes key into ElementId for titlebar drag state"
    )
)]
pub fn titlebar_chrome(
    el: Stateful<Div>,
    key: impl Into<ElementId>,
    window: &mut gpui::Window,
    cx: &mut gpui::App,
) -> Stateful<Div> {
    let _ = (window, cx);
    #[cfg(target_os = "macos")]
    {
        use gpui::{MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent};

        let key = key.into();
        let down_key = key.clone();
        let move_key = key.clone();
        let up_key = key.clone();
        let down_out_key = key.clone();
        let up_out_key = key;

        el.on_mouse_down(
            MouseButton::Left,
            move |event: &MouseDownEvent, window, cx| {
                let window_id = window.window_handle().window_id();
                if window.default_prevented() || event.modifiers.modified() {
                    clear_titlebar_press_if_matches(window_id, &down_key, cx);
                    return;
                }
                if !cx.has_global::<TitlebarPointerState>() {
                    cx.set_global(TitlebarPointerState::default());
                }
                let state = cx.global_mut::<TitlebarPointerState>();
                state.active = match event.click_count {
                    1 => Some((
                        window_id,
                        down_key.clone(),
                        TitlebarPress::DragCandidate(event.position),
                    )),
                    2 => Some((
                        window_id,
                        down_key.clone(),
                        TitlebarPress::DoubleClick(event.position),
                    )),
                    _ => None,
                };
            },
        )
        .on_mouse_move(move |event: &MouseMoveEvent, window, cx| {
            let window_id = window.window_handle().window_id();
            let drag_origin =
                cx.try_global::<TitlebarPointerState>()
                    .and_then(|state| match &state.active {
                        Some((w, k, TitlebarPress::DragCandidate(origin)))
                            if *w == window_id && *k == move_key =>
                        {
                            Some(*origin)
                        }
                        _ => None,
                    });
            let Some(origin) = drag_origin else {
                return;
            };
            if event.pressed_button != Some(MouseButton::Left) {
                clear_titlebar_press_if_matches(window_id, &move_key, cx);
            } else if (event.position - origin).magnitude() >= TITLEBAR_DRAG_THRESHOLD_PX {
                clear_titlebar_press_if_matches(window_id, &move_key, cx);
                start_titlebar_window_move(window, cx);
            }
        })
        .on_mouse_up(
            MouseButton::Left,
            move |event: &MouseUpEvent, window, cx| {
                let window_id = window.window_handle().window_id();
                let press = if cx.has_global::<TitlebarPointerState>() {
                    let state = cx.global_mut::<TitlebarPointerState>();
                    if matches!(&state.active, Some((w, k, _)) if *w == window_id && *k == up_key) {
                        state.active.take().map(|(_, _, press)| press)
                    } else {
                        None
                    }
                } else {
                    None
                };
                let Some(press) = press else {
                    return;
                };
                if let TitlebarPress::DoubleClick(origin) = press
                    && event.click_count == 2
                    && !window.default_prevented()
                    && !event.modifiers.modified()
                    && (event.position - origin).magnitude() <= TITLEBAR_DOUBLE_CLICK_SLOP_PX
                {
                    perform_titlebar_double_click(window, cx);
                }
            },
        )
        .on_mouse_down_out(move |_, window, cx| {
            clear_titlebar_press_if_matches(window.window_handle().window_id(), &down_out_key, cx);
        })
        .on_mouse_up_out(MouseButton::Left, move |_, window, cx| {
            clear_titlebar_press_if_matches(window.window_handle().window_id(), &up_out_key, cx);
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = key;
        el
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::{DARK, LIGHT};
    use gpui_component::button::ButtonVariants;

    struct SettingsLayoutProbe {
        width: f32,
        title: &'static str,
        desc: &'static str,
    }

    impl gpui::Render for SettingsLayoutProbe {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            div()
                .w(px(self.width))
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div().w_full().flex().child(
                        label(&DARK, self.title, Some(self.desc))
                            .debug_selector(|| "layout-long-label".into()),
                    ),
                )
                .child(
                    row(&DARK)
                        .debug_selector(|| "layout-row".into())
                        .child(label(&DARK, "Context", Some(self.desc)))
                        .child(
                            controls()
                                .debug_selector(|| "layout-controls".into())
                                .child(
                                    segmented_control(
                                        &DARK,
                                        ["50", "100", "250", "500", "1,000"].map(|value| {
                                            segment(&DARK, value, value, false)
                                                .debug_selector(move || value.into())
                                        }),
                                    )
                                    .debug_selector(|| "layout-segments".into()),
                                )
                                .child(
                                    secondary("layout-reset", "Reset")
                                        .debug_selector(|| "layout-reset".into()),
                                ),
                        ),
                )
        }
    }

    /// Long unbroken titles stay inside their label column; control
    /// groups and their segments stay inside a narrow card at both UI zoom limits.
    #[gpui::test]
    fn settings_labels_and_controls_stay_inside_narrow_rows(cx: &mut gpui::TestAppContext) {
        use crate::i18n::{Language, catalog::settings};

        cx.update(gpui_component::init);
        for language in [Language::Ko, Language::En] {
            for width in [280., 480., 720.] {
                for rem in [16., 32.] {
                    let title = "https://very-long-machine-name.example.invalid/0123456789012345678901234567890123456789";
                    let (_, visual) = cx.add_window_view(|_, _| SettingsLayoutProbe {
                        width,
                        title,
                        desc: settings::ACCOUNTS_HOST_DESC.in_language(language),
                    });
                    visual.update(|window, _| window.set_rem_size(px(rem)));
                    visual.run_until_parked();
                    let label = visual.debug_bounds("layout-long-label").expect("label");
                    assert!(
                        label.right() <= px(width) + px(0.5),
                        "{label:?} wider than {width}"
                    );
                    let row = visual.debug_bounds("layout-row").expect("row");
                    for selector in [
                        "layout-controls",
                        "layout-segments",
                        "50",
                        "100",
                        "250",
                        "500",
                        "1,000",
                        "layout-reset",
                    ] {
                        let control = visual.debug_bounds(selector).expect("control");
                        assert!(
                            control.left() >= row.left() && control.right() <= row.right(),
                            "{language:?}, width={width}, rem={rem}, {selector}: {control:?} outside {row:?}"
                        );
                    }
                }
            }
        }
    }

    #[gpui::test]
    fn switch_exposes_checked_state_and_unavailable_description(cx: &mut gpui::TestAppContext) {
        use gpui::Element as _;
        for checked in [false, true] {
            for disabled in [false, true] {
                let element = switch(&DARK, "switch-probe", checked, disabled, |_, _, _| {})
                    .aria_label("Notifications");
                let mut node = gpui::accesskit::Node::new(gpui::Role::Unknown);
                element.write_a11y_info(&mut node);
                assert_eq!(element.a11y_role(), Some(gpui::Role::Switch));
                assert_eq!(node.label(), Some("Notifications"));
                assert_eq!(
                    node.toggled(),
                    Some(if checked {
                        gpui::Toggled::True
                    } else {
                        gpui::Toggled::False
                    })
                );
                assert_eq!(node.description().is_some(), disabled);
            }
        }
        cx.run_until_parked();
    }

    #[derive(Default)]
    struct SwitchProbe {
        checked: bool,
        disabled: bool,
        activations: usize,
    }

    impl gpui::Render for SwitchProbe {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            let weak = cx.weak_entity();
            div().p_4().child(
                switch(
                    &DARK,
                    "keyboard-switch",
                    self.checked,
                    self.disabled,
                    move |value, _, cx| {
                        weak.update(cx, |this, cx| {
                            this.checked = value;
                            this.activations += 1;
                            cx.notify();
                        })
                        .ok();
                    },
                )
                .aria_label("Notifications"),
            )
        }
    }

    #[gpui::test]
    fn switch_accepts_keyboard_once_and_disabled_ignores_activation(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let (view, visual) = cx.add_window_view(|_, _| SwitchProbe::default());
        visual.run_until_parked();
        let bounds = visual.debug_bounds("keyboard-switch").unwrap();
        visual.simulate_click(bounds.center(), gpui::Modifiers::default());
        visual.run_until_parked();
        visual.simulate_keystrokes("space");
        visual.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("space").unwrap(),
        });
        visual.run_until_parked();
        visual.update(|_, cx| {
            let state = view.read(cx);
            assert!(!state.checked);
            assert_eq!(state.activations, 2);
        });
        visual.simulate_keystrokes("enter");
        visual.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        visual.run_until_parked();
        visual.update(|_, cx| {
            view.update(cx, |this, cx| {
                this.disabled = true;
                cx.notify();
            });
        });
        visual.run_until_parked();
        visual.simulate_click(bounds.center(), gpui::Modifiers::default());
        visual.simulate_keystrokes("space enter");
        visual.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        visual.run_until_parked();
        visual.update(|_, cx| {
            assert!(view.read(cx).checked);
            assert_eq!(view.read(cx).activations, 3);
        });
    }

    struct ReservedLabelProbe {
        label: SharedString,
        alternate: SharedString,
        busy: bool,
        danger: bool,
    }

    struct ModalScopeProbe {
        scope: gpui::FocusHandle,
        first: gpui::FocusHandle,
        last: gpui::FocusHandle,
        outside: gpui::FocusHandle,
    }

    impl gpui::Render for ModalScopeProbe {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            let control = |id, focus: &gpui::FocusHandle| {
                div()
                    .id(id)
                    .track_focus(focus)
                    .tab_index(0)
                    .on_click(|_, _, _| {})
                    .child(id)
            };
            div()
                .tab_group()
                .child(control("outside", &self.outside))
                .child(modal_focus_scope(
                    div()
                        .id("scope")
                        .role(gpui::Role::Dialog)
                        .aria_label("Test dialog")
                        .child(control("first", &self.first))
                        .child(control("last", &self.last)),
                    &self.scope,
                ))
        }
    }

    #[gpui::test]
    fn modal_scope_keeps_tab_inside_without_component_root_and_preserves_role(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::Element as _;
        let (view, visual) = cx.add_window_view(|_, cx| ModalScopeProbe {
            scope: cx.focus_handle(),
            first: cx.focus_handle().tab_stop(true),
            last: cx.focus_handle().tab_stop(true),
            outside: cx.focus_handle().tab_stop(true),
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            let state = view.read(cx);
            let element = modal_focus_scope(
                div()
                    .id("semantics")
                    .role(gpui::Role::Dialog)
                    .aria_label("Test dialog"),
                &state.scope,
            );
            let mut node = gpui::accesskit::Node::new(gpui::Role::Unknown);
            element.write_a11y_info(&mut node);
            assert_eq!(element.a11y_role(), Some(gpui::Role::Dialog));
            assert_eq!(node.label(), Some("Test dialog"));
            let first = state.first.clone();
            window.focus(&first, cx);
        });
        visual.simulate_keystrokes("tab");
        visual.update(|window, cx| assert!(view.read(cx).last.is_focused(window)));
        visual.simulate_keystrokes("tab");
        visual.update(|window, cx| assert!(view.read(cx).first.is_focused(window)));
        visual.simulate_keystrokes("shift-tab");
        visual.update(|window, cx| assert!(view.read(cx).last.is_focused(window)));
    }

    impl gpui::Render for ReservedLabelProbe {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            let button = button_with_reserved_label(
                "reserved-label",
                self.label.clone(),
                self.alternate.clone(),
                self.busy,
            )
            .small()
            .when(self.danger, ButtonVariants::danger)
            .when(!self.danger, ButtonVariants::primary)
            .debug_selector(|| "reserved-label".into());
            div()
                .w(px(600.))
                .flex()
                .justify_end()
                .gap_2()
                .child(ghost("reserved-close", "닫기").debug_selector(|| "reserved-close".into()))
                .child(button)
        }
    }

    /// 짧아지는 진행 문구와 길어지는 진행 문구 모두 실제 버튼 폭과 옆 버튼 위치를 유지한다.
    #[gpui::test]
    fn reserved_label_keeps_button_and_sibling_bounds(cx: &mut gpui::TestAppContext) {
        use crate::i18n::{Language, catalog};

        cx.update(gpui_component::init);
        let pairs = [
            (
                catalog::artifacts::SHARE_BUTTON,
                catalog::artifacts::SHARING,
            ),
            (catalog::import_bot::CREATE, catalog::import_bot::CREATING),
            (
                catalog::bots::NB_CREATE_SHORT,
                catalog::bots::NB_CREATING_SHORT,
            ),
        ];
        for language in [Language::Ko, Language::En] {
            for (label, alternate) in pairs {
                // 순서를 바꿔 넓은 쪽이 어느 상태든 같은 공간을 예약하는지 확인한다.
                for reverse in [false, true] {
                    let mut labels = [label.in_language(language), alternate.in_language(language)];
                    if reverse {
                        labels.swap(0, 1);
                    }
                    let (view, vcx) = cx.add_window_view(|_, _| ReservedLabelProbe {
                        label: labels[0].into(),
                        alternate: labels[1].into(),
                        busy: false,
                        danger: reverse,
                    });
                    vcx.run_until_parked();
                    let before = vcx.debug_bounds("reserved-label").expect("버튼 bounds");
                    let close_before = vcx.debug_bounds("reserved-close").expect("닫기 bounds");
                    assert!(before.size.width > px(0.));
                    view.update(vcx, |probe, cx| {
                        probe.busy = true;
                        cx.notify();
                    });
                    vcx.run_until_parked();
                    assert_eq!(vcx.debug_bounds("reserved-label"), Some(before));
                    assert_eq!(vcx.debug_bounds("reserved-close"), Some(close_before));
                }
            }
        }
    }

    #[test]
    fn badge_tones_derive_distinct_semantic_colors_in_light_and_dark() {
        for p in [&LIGHT, &DARK] {
            let (_, _, neutral_fg) = BadgeTone::Neutral.colors(p);
            let (_, _, success_fg) = BadgeTone::Success.colors(p);
            let (_, _, warning_fg) = BadgeTone::Warning.colors(p);
            let (_, _, danger_fg) = BadgeTone::Destructive.colors(p);
            assert_eq!(success_fg, p.success);
            assert_eq!(warning_fg, p.warning);
            assert_eq!(danger_fg, p.destructive);
            assert_ne!(neutral_fg, danger_fg);
        }
    }

    struct SegmentProbe;
    impl gpui::Render for SegmentProbe {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            // `Button::render`는 렌더 중인 뷰 문맥을 쓰므로 뷰 안에서 그린다.
            gpui::div()
                .debug_selector(|| "seg-probe-root".into())
                .child(super::segmented_control(
                    &DARK,
                    [
                        super::segment(&DARK, "seg-a", "worktree", true),
                        super::segment(&DARK, "seg-b", "index", false),
                    ],
                ))
        }
    }

    /// OWE-856: 세그먼트 선택지는 보조 기술에 토글 상태로 노출된다.
    /// 토글→`aria_toggled` 매핑은 gpui-component이 보장하므로, 여기서는 활성 항목만
    /// 선택 스타일(`accent` 채움)을 갖고 두 상태가 모두 그려지는지를 잠근다.
    #[gpui::test]
    fn segment_buttons_expose_toggle_state(cx: &mut gpui::TestAppContext) {
        for active in [false, true] {
            assert_eq!(
                super::segment(&DARK, "seg-probe", "worktree", active).is_selected(),
                active
            );
        }
        cx.update(gpui_component::init);
        let window = cx.add_window(|_, _| SegmentProbe);
        let mut vcx = gpui::VisualTestContext::from_window(window.into(), cx);
        vcx.run_until_parked();
        // 두 상태의 세그먼트가 한 컨트롤 안에 그려졌으면 렌더 경로가 동작한 것이다.
        assert!(vcx.debug_bounds("seg-probe-root").is_some());
    }

    #[test]
    fn short_time_ago_matches_orca_format() {
        use crate::i18n::Language;
        let now = 1_700_000_000_u64;
        assert_eq!(
            super::format_short_time_ago_secs_in(now, now, Language::En),
            "now"
        );
        assert_eq!(
            super::format_short_time_ago_secs_in(now + 10, now, Language::En),
            "now"
        );
        assert_eq!(
            super::format_short_time_ago_secs_in(now - 59, now, Language::En),
            "now"
        );
        assert_eq!(
            super::format_short_time_ago_secs_in(now - 60, now, Language::En),
            "1m"
        );
        assert_eq!(
            super::format_short_time_ago_secs_in(now - 13 * 60, now, Language::En),
            "13m"
        );
        assert_eq!(
            super::format_short_time_ago_secs_in(now - 59 * 60, now, Language::En),
            "59m"
        );
        assert_eq!(
            super::format_short_time_ago_secs_in(now - 3600, now, Language::En),
            "1h"
        );
        assert_eq!(
            super::format_short_time_ago_secs_in(now - 18 * 3600, now, Language::En),
            "18h"
        );
        assert_eq!(
            super::format_short_time_ago_secs_in(now - 86_400, now, Language::En),
            "1d"
        );
        assert_eq!(
            super::format_short_time_ago_secs_in(now - 6 * 86_400, now, Language::En),
            "6d"
        );
        assert_eq!(
            super::format_short_time_ago_secs_in(now - 7 * 86_400, now, Language::En),
            "1w"
        );
        assert_eq!(
            super::format_short_time_ago_secs_in(now - 30 * 86_400, now, Language::En),
            "1mo"
        );
        assert_eq!(
            super::format_short_time_ago_secs_in(now - 365 * 86_400, now, Language::En),
            "1y"
        );

        assert_eq!(
            super::format_short_time_ago_secs_in(now, now, Language::Ko),
            "방금"
        );
        assert_eq!(
            super::format_short_time_ago_secs_in(now - 60, now, Language::Ko),
            "1분"
        );
        assert_eq!(
            super::format_short_time_ago_secs_in(now - 3600, now, Language::Ko),
            "1시간"
        );
        assert_eq!(
            super::format_short_time_ago_secs_in(now - 86_400, now, Language::Ko),
            "1일"
        );
        assert_eq!(
            super::format_short_time_ago_secs_in(now - 7 * 86_400, now, Language::Ko),
            "1주"
        );
        assert_eq!(
            super::format_short_time_ago_secs_in(now - 30 * 86_400, now, Language::Ko),
            "1개월"
        );
        assert_eq!(
            super::format_short_time_ago_secs_in(now - 365 * 86_400, now, Language::Ko),
            "1년"
        );
        assert_eq!(
            super::format_short_time_ago((now - 120) * 1000, now * 1000),
            "2m"
        );
        assert_eq!(
            super::format_short_time_ago_secs_localized(now - 120, now),
            super::format_short_time_ago_secs_in(now - 120, now, crate::i18n::language())
        );
    }

    #[test]
    fn short_time_ago_day_boundaries_never_render_zero_months_or_years() {
        use crate::i18n::Language;
        let now = 1_700_000_000_u64;
        let cases: &[(u64, &str, &str)] = &[
            (6, "6d", "6일"),
            (7, "1w", "1주"),
            (27, "3w", "3주"),
            (28, "4w", "4주"),
            (29, "4w", "4주"),
            (30, "1mo", "1개월"),
            (359, "11mo", "11개월"),
            (360, "11mo", "11개월"),
            (364, "11mo", "11개월"),
            (365, "1y", "1년"),
        ];
        for &(days, en, ko) in cases {
            let ts = now - days * 86_400;
            assert_eq!(
                super::format_short_time_ago_secs_in(ts, now, Language::En),
                en,
                "days={days} En"
            );
            assert_eq!(
                super::format_short_time_ago_secs_in(ts, now, Language::Ko),
                ko,
                "days={days} Ko"
            );
        }
    }

    #[cfg(target_os = "macos")]
    struct TitlebarChromeProbe {
        button_clicks: std::rc::Rc<std::cell::Cell<usize>>,
    }

    #[cfg(target_os = "macos")]
    impl gpui::Render for TitlebarChromeProbe {
        fn render(
            &mut self,
            window: &mut gpui::Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            use gpui_component::Disableable as _;
            let clicks = self.button_clicks.clone();
            let bar = div()
                .id("probe-titlebar")
                .debug_selector(|| "probe-titlebar".into())
                .w(px(400.))
                .h(crate::ui::TITLEBAR_HEIGHT)
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div().flex_none().block_mouse_except_scroll().child(
                        Button::new("probe-enabled-btn")
                            .debug_selector(|| "probe-enabled-btn".into())
                            .label("Act")
                            .xsmall()
                            .on_click(move |_, _, _| clicks.set(clicks.get() + 1)),
                    ),
                )
                .child(
                    div().flex_none().block_mouse_except_scroll().child(
                        Button::new("probe-disabled-btn")
                            .debug_selector(|| "probe-disabled-btn".into())
                            .label("Off")
                            .xsmall()
                            .disabled(true),
                    ),
                )
                .child(
                    div()
                        .id("probe-empty-drag")
                        .debug_selector(|| "probe-empty-drag".into())
                        .flex_1()
                        .h_full(),
                );
            super::titlebar_chrome(bar, "probe-titlebar-chrome", window, cx)
        }
    }

    #[cfg(target_os = "macos")]
    fn simulate_double_click(
        vcx: &mut gpui::VisualTestContext,
        pos: gpui::Point<Pixels>,
        modifiers: gpui::Modifiers,
    ) {
        for click_count in 1..=2 {
            vcx.simulate_event(gpui::MouseDownEvent {
                button: gpui::MouseButton::Left,
                position: pos,
                modifiers,
                click_count,
                first_mouse: false,
            });
            vcx.simulate_event(gpui::MouseUpEvent {
                button: gpui::MouseButton::Left,
                position: pos,
                modifiers,
                click_count,
            });
        }
        vcx.run_until_parked();
    }

    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn titlebar_chrome_handles_empty_double_click_and_drag_without_affecting_buttons(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        let button_clicks = std::rc::Rc::new(std::cell::Cell::new(0));
        let clicks_ref = button_clicks.clone();
        let window = cx.add_window(move |_, _| TitlebarChromeProbe {
            button_clicks: clicks_ref,
        });
        let mut vcx = gpui::VisualTestContext::from_window(window.into(), cx);
        vcx.run_until_parked();

        let empty = vcx.debug_bounds("probe-empty-drag").unwrap().center();
        let enabled_btn = vcx.debug_bounds("probe-enabled-btn").unwrap().center();
        let disabled_btn = vcx.debug_bounds("probe-disabled-btn").unwrap().center();

        // Single click on empty area does not zoom or move.
        vcx.simulate_mouse_down(empty, gpui::MouseButton::Left, gpui::Modifiers::none());
        vcx.simulate_mouse_up(empty, gpui::MouseButton::Left, gpui::Modifiers::none());
        vcx.run_until_parked();
        assert_eq!(vcx.read(super::titlebar_double_click_count), 0);
        assert_eq!(vcx.read(super::titlebar_window_move_count), 0);

        // Double click on empty area triggers native titlebar double-click once.
        simulate_double_click(&mut vcx, empty, gpui::Modifiers::none());
        assert_eq!(vcx.read(super::titlebar_double_click_count), 1);
        assert_eq!(vcx.read(super::titlebar_window_move_count), 0);

        // Modified double click (Shift) is ignored.
        simulate_double_click(
            &mut vcx,
            empty,
            gpui::Modifiers {
                shift: true,
                ..gpui::Modifiers::none()
            },
        );
        assert_eq!(vcx.read(super::titlebar_double_click_count), 1);

        // Double click on enabled or disabled buttons does not trigger titlebar double-click.
        simulate_double_click(&mut vcx, enabled_btn, gpui::Modifiers::none());
        assert_eq!(button_clicks.get(), 2);
        assert_eq!(vcx.read(super::titlebar_double_click_count), 1);

        simulate_double_click(&mut vcx, disabled_btn, gpui::Modifiers::none());
        assert_eq!(vcx.read(super::titlebar_double_click_count), 1);

        // Dragging empty area past threshold starts native window move; micro-jitter does not.
        vcx.simulate_mouse_down(empty, gpui::MouseButton::Left, gpui::Modifiers::none());
        vcx.simulate_event(gpui::MouseMoveEvent {
            position: point(empty.x + px(1.), empty.y),
            pressed_button: Some(gpui::MouseButton::Left),
            modifiers: gpui::Modifiers::none(),
        });
        vcx.run_until_parked();
        assert_eq!(vcx.read(super::titlebar_window_move_count), 0);

        vcx.simulate_event(gpui::MouseMoveEvent {
            position: point(empty.x + px(6.), empty.y),
            pressed_button: Some(gpui::MouseButton::Left),
            modifiers: gpui::Modifiers::none(),
        });
        vcx.simulate_mouse_up(
            point(empty.x + px(6.), empty.y),
            gpui::MouseButton::Left,
            gpui::Modifiers::none(),
        );
        vcx.run_until_parked();
        assert_eq!(vcx.read(super::titlebar_window_move_count), 1);
        assert_eq!(vcx.read(super::titlebar_double_click_count), 1);

        // In fullscreen, titlebar double-click is suppressed.
        vcx.update(|window, _| window.toggle_fullscreen());
        simulate_double_click(&mut vcx, empty, gpui::Modifiers::none());
        assert_eq!(vcx.read(super::titlebar_double_click_count), 1);
    }
}
