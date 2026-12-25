//! 터미널 렌더러(MK-027). `krill_term::grid`가 만든 행 계획을 gpui로 칠한다.
//!
//! 클린룸: Zed `terminal`·`terminal_view`(GPL-3.0)는 보지 않았다. 근거는 Apache-2.0 gpui 소스와 MK-013 측정뿐이다.
//! gpui 의존(MK-002·MK-013 잠정 결정)은 이 파일에 가둔다. gpui를 버리면 이 파일만 다시 쓴다.
//!
//! - **레이어 2장**: 배경 사각형을 레이어 하나에, 글리프를 다른 레이어 하나에 넣는다. 레이어 안의 primitive는 레이어 순서를
//!   그대로 받아 `BoundsTree` 삽입이 없다(gpui `Scene::insert_primitive`). `ShapedLine::paint`는 호출마다 레이어를 만들어
//!   run이 많은 화면에서 삽입이 프레임의 87%였다(MK-013 결정 1).
//! - **글리프마다 색칠**: 색 없이 `layout_line`(셰이핑 캐시 키에도 색이 없다), 글리프마다 그 칸의 색으로 `paint_glyph`.
//! - **밑줄·취소선**(OWE-481): `TextRun`의 `underline`·`strikethrough`를 쓰지 않고(색이 run을 나눈다) 행 계획의 구간을
//!   글자 레이어에 두께 [`DECORATION`] 사각형으로 칠한다. 세로 위치는 기본 글꼴 기준이라 대체 글꼴 칸과도 이어진다.
//! - **vsync 합치기**: [`Terminal::set_screen`]은 화면을 바꾸고 `notify`만 한다. gpui는 디스플레이 링크 틱에서 더러운
//!   창을 한 번 그리므로, 틱 사이에 화면이 여러 번 와도 마지막 화면 하나만 그린다. 바뀐 게 없으면 그리지 않는다(유휴 프레임 0).
//! - **커서 모양**(OWE-490): 블록은 반투명 칸, 밑줄·막대는 [`CURSOR_THIN`] 두께 사각형. 프로그램이 모양을 지정하지
//!   않았으면 설정 기본 커서([`effective_cursor`], OWE-658). 깜박임은 셸이 타이머로 [`TerminalElement::cursor_hidden`]을 뒤집는다.
//! - **선택**(MK-033): 배경 레이어 맨 끝에 반투명 사각형을 칠해 글자는 그대로 보인다.
//! - **IME 조합 중 글자**(MK-028, OWE-615): 확정 에코 대기 글자(`pending`)와 조합 중 글자(`preedit`)를
//!   확정 셀과 같은 폭(`layout_line` + 셀 폭 강제)으로 그린다. 밑줄도 확정 셀과 같은 `underline_dy` 장식
//!   사각형이라 확정 전후 픽셀 위치가 같다. 그리드 커서 대신 마지막 글자 끝에 같은 모양 커서를 그린다.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Weak};

use gpui::{
    App, Bounds, Context, Element, ElementId, Font, FontFeatures, FontId, FontStyle, FontWeight,
    GlobalElementId, Hsla, InspectorElementId, IntoElement, LayoutId, LineLayout, Pixels, Render,
    ShapedGlyph, ShapedRun, SharedString, Size, Style, TextRun, Window, WindowTextSystem, fill,
    font, point, px, rems, size, underline_y_offset,
};
use krill_proto::screen::{CursorShape, CursorStyle};
use krill_proto::theme::{Rgb, Theme};
use krill_term::grid::{Screen, plan_row};
use krill_term::ime::CellPoint;
use krill_term::select::Selection;

pub const FONT_SIZE: Pixels = px(14.);
/// 커서 블록 불투명도(밑 글자가 보이게).
const CURSOR_ALPHA: f32 = 0.5;
/// 선택 영역 불투명도(테마에 선택 색이 없어 전경색을 덮는다).
const SELECTION_ALPHA: f32 = 0.3;
/// 검색 일치(비활성) 불투명도. 선택보다 엷게, 활성보다 진하게는 아니다.
const SEARCH_OTHER_ALPHA: f32 = 0.25;
/// 검색 활성 일치 불투명도. 비활성·선택과 구분되게 가장 진하게.
const SEARCH_ACTIVE_ALPHA: f32 = 0.55;
/// 밑줄·취소선 두께.
const DECORATION: Pixels = px(1.);
/// 밑줄·막대 커서 두께.
const CURSOR_THIN: Pixels = px(2.);
/// 취소선 높이: 기준선 위로 ascent의 이 비율(소문자 높이 가운데쯤, 추정).
const STRIKE_RISE: f32 = 0.3;

/// 창의 `rem_size`(줌 단계)와 설정 글꼴 크기(`terminal_font_size`, 10..=24pt)를
/// 반영한 터미널 글자 크기. 바꾸면 칸 크기가 바뀌어 PTY 리사이즈(`grid`)까지 이어진다.
pub fn font_size(window: &Window, cx: &App) -> Pixels {
    let pt = f32::from(crate::settings::terminal_font_pt(cx));
    rems(pt / 16.).to_pixels(window.rem_size())
}

/// Typography settings applied to terminal shaping and cell layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TerminalFontConfig {
    pub weight: u16,
    pub bold_weight: u16,
    pub ligatures: bool,
}

impl TerminalFontConfig {
    #[must_use]
    pub fn from_settings(cx: &App) -> Self {
        Self {
            weight: crate::settings::terminal_font_weight(cx),
            bold_weight: crate::settings::terminal_font_weight_bold(cx),
            ligatures: crate::settings::terminal_font_ligatures(cx),
        }
    }
}

/// Computed cell dimensions and horizontal glyph centering offset.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellMetrics {
    pub size: Size<Pixels>,
    /// Horizontal offset to center a single-cell glyph inside `size.width`.
    pub glyph_x: Pixels,
}

/// Pure cell metric computation from raw font advance, ascent, descent, and multipliers.
/// Uses tighter font-metric row height (`ascent + |descent|`) instead of excessive extra
/// padding, and centers glyphs within scaled cell widths.
#[must_use]
pub fn compute_cell_metrics(
    font_size: Pixels,
    face_width: Pixels,
    ascent: Pixels,
    descent: Pixels,
    line_height_mult: f32,
    cell_width_mult: f32,
) -> CellMetrics {
    let font_px = f32::from(font_size).max(1.0);
    let face_w = {
        let w = f32::from(face_width);
        if w.is_finite() && w > 0.0 {
            w
        } else {
            font_px * 0.6
        }
    };
    let metric_h = {
        let a = f32::from(ascent);
        let d = f32::from(descent);
        let sum = if a.is_finite() && d.is_finite() {
            a.abs() + d.abs()
        } else {
            0.0
        };
        if sum > 0.0 { sum } else { font_px * 1.2 }
    };
    let lh = if line_height_mult.is_finite() {
        line_height_mult.clamp(
            crate::settings::TERMINAL_LINE_HEIGHT_MIN,
            crate::settings::TERMINAL_LINE_HEIGHT_MAX,
        )
    } else {
        crate::settings::DEFAULT_TERMINAL_LINE_HEIGHT
    };
    let cw = if cell_width_mult.is_finite() {
        cell_width_mult.clamp(
            crate::settings::TERMINAL_CELL_WIDTH_MIN,
            crate::settings::TERMINAL_CELL_WIDTH_MAX,
        )
    } else {
        crate::settings::DEFAULT_TERMINAL_CELL_WIDTH
    };
    let width = (face_w * cw).max(1.0);
    let height = (metric_h * lh).round().max(1.0);
    let glyph_x = (width - face_w) * 0.5;
    CellMetrics {
        size: size(px(width), px(height)),
        glyph_x: px(glyph_x),
    }
}

/// OpenType feature set for terminal programming ligatures (opt-in `calt`/`liga`, off by default).
#[must_use]
pub fn ligature_features(enabled: bool) -> FontFeatures {
    let flag = u32::from(enabled);
    FontFeatures(Arc::new(vec![
        ("calt".into(), flag),
        ("liga".into(), flag),
        ("dlig".into(), 0),
    ]))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CellMetricsKey {
    family: SharedString,
    font_size_bits: u32,
    font_cfg: TerminalFontConfig,
    line_height_bits: u32,
    cell_width_bits: u32,
}

const CELL_METRICS_CACHE_CAP: usize = 8;

#[derive(Default)]
struct CellMetricsCache {
    entries: Vec<(CellMetricsKey, CellMetrics)>,
    #[cfg(test)]
    computations: usize,
}

impl CellMetricsCache {
    fn get_or_compute(
        &mut self,
        key: CellMetricsKey,
        compute: impl FnOnce() -> CellMetrics,
    ) -> CellMetrics {
        if let Some(pos) = self.entries.iter().position(|(k, _)| *k == key) {
            let entry = self.entries.remove(pos);
            let metrics = entry.1;
            self.entries.push(entry);
            return metrics;
        }
        #[cfg(test)]
        {
            self.computations = self.computations.saturating_add(1);
        }
        let metrics = compute();
        if self.entries.len() >= CELL_METRICS_CACHE_CAP {
            self.entries.remove(0);
        }
        self.entries.push((key, metrics));
        metrics
    }
}

thread_local! {
    static CELL_METRICS_CACHE: RefCell<CellMetricsCache> = RefCell::new(CellMetricsCache::default());
}

/// 칸 크기와 가로 글리프 가운데 정렬 오프셋.
/// `(family, font_size_bits, font_cfg, line_height_bits, cell_width_bits)` 키로 캐시해
/// 렌더·레이아웃·페인트 프레임마다 CoreText `resolve_font`/`advance`/`ascent`/`descent` 반복 호출을 없앤다.
pub fn cell_metrics(window: &Window, cx: &App) -> CellMetrics {
    let font_size = font_size(window, cx);
    let family = crate::settings::terminal_font_family(cx);
    let font_cfg = TerminalFontConfig::from_settings(cx);
    let line_height = crate::settings::terminal_line_height(cx);
    let cell_width = crate::settings::terminal_cell_width(cx);
    let key = CellMetricsKey {
        family: family.clone(),
        font_size_bits: f32::from(font_size).to_bits(),
        font_cfg,
        line_height_bits: line_height.to_bits(),
        cell_width_bits: cell_width.to_bits(),
    };
    CELL_METRICS_CACHE.with(|cache| {
        cache.borrow_mut().get_or_compute(key, || {
            let text = window.text_system();
            let id = text.resolve_font(&term_font(&family, false, false, font_cfg));
            let face_width = text
                .advance(id, font_size, 'm')
                .map_or(font_size * 0.6, |s| s.width);
            let ascent = text.ascent(id, font_size);
            let descent = text.descent(id, font_size);
            compute_cell_metrics(
                font_size,
                face_width,
                ascent,
                descent,
                line_height,
                cell_width,
            )
        })
    })
}

/// 칸 크기: 'm' 폭 × 셀 폭 배율, 글꼴 메트릭(ascent + |descent|) × 줄 높이 배율.
pub fn cell_size(window: &Window, cx: &App) -> Size<Pixels> {
    cell_metrics(window, cx).size
}

/// `area`에 들어가는 (열, 행). 최소 1(빈 영역·잴 수 없는 칸에서도 PTY가 0이 되지 않게).
pub fn grid(area: Size<Pixels>, cell: Size<Pixels>) -> (u16, u16) {
    let fit = |len: Pixels, unit: Pixels| {
        let n = (f32::from(len) / f32::from(unit)).floor();
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "유한한 1 이상 값을 u16 최대로 자른 뒤 바꾼다"
        )]
        if n.is_finite() && n >= 1. {
            n.min(f32::from(u16::MAX)) as u16
        } else {
            1
        }
    };
    (fit(area.width, cell.width), fit(area.height, cell.height))
}

fn term_font(family: &SharedString, bold: bool, italic: bool, cfg: TerminalFontConfig) -> Font {
    let mut f = font(family.clone());
    let weight = if bold { cfg.bold_weight } else { cfg.weight }.clamp(
        crate::settings::TERMINAL_FONT_WEIGHT_MIN,
        crate::settings::TERMINAL_FONT_WEIGHT_MAX,
    );
    f.weight = FontWeight(f32::from(weight));
    f.features = ligature_features(cfg.ligatures);
    if italic {
        f.style = FontStyle::Italic;
    }
    f
}

fn text_run(
    family: &SharedString,
    len: usize,
    bold: bool,
    italic: bool,
    cfg: TerminalFontConfig,
) -> TextRun {
    TextRun {
        len,
        font: term_font(family, bold, italic, cfg),
        color: Hsla::default(),
        background_color: None,
        underline: None,
        strikethrough: None,
    }
}

/// 프로그램이 DECSCUSR로 커서를 지정하지 않았으면(기본값 그대로) 설정 기본 커서를 쓴다(OWE-658).
/// The explicit marker distinguishes a requested steady block from an implicit
/// default. A legacy daemon has no marker; retain its non-default style fallback.
pub fn effective_cursor(program: CursorStyle, explicit: bool, default: CursorStyle) -> CursorStyle {
    if !explicit && program == CursorStyle::default() {
        default
    } else {
        program
    }
}

fn hsla(c: Rgb) -> Hsla {
    gpui::rgb((u32::from(c.r) << 16) | (u32::from(c.g) << 8) | u32::from(c.b)).into()
}

/// 터미널 하나의 뷰. 화면은 데몬 델타를 적용한 결과를 통째로 받는다(앱은 Term이 없다, MK-010).
#[derive(Debug)]
pub struct Terminal {
    screen: Rc<Screen>,
    theme: Theme,
    row_cache: RowPlanCache,
}

impl Terminal {
    pub fn new(screen: Screen, theme: Theme) -> Self {
        Self {
            screen: Rc::new(screen),
            theme,
            row_cache: RowPlanCache::default(),
        }
    }

    pub fn screen(&self) -> &Screen {
        &self.screen
    }

    /// 화면을 바꾼다. 그리기는 다음 디스플레이 링크 틱에 한 번(vsync 합치기).
    pub fn set_screen(&mut self, screen: Screen, cx: &mut Context<Self>) {
        self.screen = Rc::new(screen);
        cx.notify();
    }
}

impl Render for Terminal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut element = TerminalElement::new(self.screen.clone(), self.theme)
            .with_row_cache(self.row_cache.clone());
        element.opacity = crate::settings::effective_terminal_opacity_alpha(cx);
        element.cursor = effective_cursor(
            self.screen.cursor_style,
            self.screen.cursor_explicit,
            crate::settings::terminal_cursor(cx),
        );
        element
    }
}

/// 그린 자리와 칸 크기. 요소가 칠할 때 적고 셸이 읽는다(IME 후보창 위치).
pub type Painted = Rc<Cell<(Bounds<Pixels>, Size<Pixels>)>>;

/// 포인터를 실제로 그린 터미널 칸에 맞춘다. 패딩·빈 창·그리드 밖은 제외한다.
pub fn cell_at(
    painted: &Painted,
    screen: &Screen,
    position: gpui::Point<Pixels>,
) -> Option<(u16, u16)> {
    let (bounds, cell) = painted.get();
    if !bounds.contains(&position) || cell.width <= px(0.) || cell.height <= px(0.) {
        return None;
    }
    let x = f32::from(position.x - bounds.origin.x) / f32::from(cell.width);
    let y = f32::from(position.y - bounds.origin.y) / f32::from(cell.height);
    if !x.is_finite()
        || !y.is_finite()
        || x < 0.
        || y < 0.
        || x >= f32::from(screen.cols)
        || y >= f32::from(screen.lines)
    {
        return None;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "유한한 그리드 안 좌표임을 위에서 검사했다"
    )]
    Some((x as u16, y as u16))
}

/// 진행 중인 TUI 마우스 끌기·놓기 좌표를 그리드 경계로 고정한다.
pub fn cell_at_clamped(
    painted: &Painted,
    screen: &Screen,
    position: gpui::Point<Pixels>,
) -> Option<(u16, u16)> {
    let (bounds, cell) = painted.get();
    if screen.cols == 0
        || screen.lines == 0
        || bounds.size.width <= px(0.)
        || bounds.size.height <= px(0.)
        || cell.width <= px(0.)
        || cell.height <= px(0.)
    {
        return None;
    }
    let x = (f32::from(position.x - bounds.origin.x) / f32::from(cell.width)).floor();
    let y = (f32::from(position.y - bounds.origin.y) / f32::from(cell.height)).floor();
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let max_x = f32::from(screen.cols - 1);
    let max_y = f32::from(screen.lines - 1);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "0..=cols-1 / 0..=lines-1 범위로 고정한 유한한 좌표다"
    )]
    Some((x.clamp(0., max_x) as u16, y.clamp(0., max_y) as u16))
}

/// Cmd+클릭 대상. OSC 8이 임의 앱 실행용 scheme을 열지 않도록 일반 링크만 허용한다.
pub fn link_target<'a>(
    screen: &'a Screen,
    painted: &Painted,
    position: gpui::Point<Pixels>,
) -> Option<&'a str> {
    let (column, line) = cell_at(painted, screen, position)?;
    let uri = screen.link_at(line, column)?;
    if uri
        .chars()
        .any(|c| c.is_control() || krill_proto::screen::is_bidi_control(c))
    {
        return None;
    }
    if krill_proto::screen::url::url_scheme_prefix_len_ascii_ci(uri) > 0 {
        let valid = gpui::http_client::Url::parse(uri).is_ok_and(|u| {
            matches!(u.scheme(), "http" | "https" | "cursor" | "vscode")
                && u.host_str()
                    .is_some_and(|h| !h.is_empty() && !h.chars().all(|c| c == '.'))
        });
        return valid.then_some(uri);
    }
    if uri
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("mailto:"))
    {
        let valid = gpui::http_client::Url::parse(uri)
            .is_ok_and(|u| u.scheme() == "mailto" && !u.path().is_empty());
        return valid.then_some(uri);
    }
    None
}

/// 로컬 파일 링크는 실행하지 않고 Finder에서 위치만 표시한다.
pub fn file_link_target(
    screen: &Screen,
    painted: &Painted,
    position: gpui::Point<Pixels>,
) -> Option<std::path::PathBuf> {
    let (column, line) = cell_at(painted, screen, position)?;
    let uri = screen.link_at(line, column)?;
    if !uri
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file://"))
    {
        return None;
    }
    let url = gpui::http_client::Url::parse(uri).ok()?;
    // Windows converts remote file:// hosts to UNC paths; reveal only local files.
    if url
        .host_str()
        .is_some_and(|host| !host.is_empty() && !host.eq_ignore_ascii_case("localhost"))
    {
        return None;
    }
    let path = url.to_file_path().ok()?;
    if uri
        .chars()
        .chain(path.to_string_lossy().chars())
        .any(|c| c.is_control() || krill_proto::screen::is_bidi_control(c))
    {
        return None;
    }
    Some(path)
}

/// ⌘+호버 시 유효한 OSC 8 링크 칸 범위를 밑줄·포인터 커서 대상으로 돌려준다(OWE-867).
pub fn osc_link_highlight(
    screen: &Screen,
    painted: &Painted,
    position: gpui::Point<Pixels>,
) -> Option<Highlight> {
    if link_target(screen, painted, position).is_none()
        && file_link_target(screen, painted, position).is_none()
    {
        return None;
    }
    let (column, line) = cell_at(painted, screen, position)?;
    let uri = screen.link_at(line, column)?;
    let mut start = column;
    while start > 0 && screen.link_at(line, start - 1) == Some(uri) {
        start -= 1;
    }
    let mut end = column.saturating_add(1);
    while end < screen.cols && screen.link_at(line, end) == Some(uri) {
        end = end.saturating_add(1);
    }
    Some(Highlight {
        line,
        column: start,
        cols: end.saturating_sub(start),
    })
}

/// ⌘+호버·⌘+클릭 대상인 평문 `http://`·`https://` URL과 밑줄 범위를 돌려준다(OWE-867).
pub fn url_link_target(
    screen: &Screen,
    painted: &Painted,
    position: gpui::Point<Pixels>,
) -> Option<(Highlight, String)> {
    let (column, line) = cell_at(painted, screen, position)?;
    if screen.link_at(line, column).is_some() {
        return None;
    }
    url_link::at(screen, line, column)
}

/// IME 조합 중 글자(커서 칸 `origin`부터 `columns`칸).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preedit {
    pub origin: CellPoint,
    pub text: String,
    pub columns: usize,
    /// Active conversion clause or mid-preedit caret range in column offsets from `origin`.
    pub selected: Option<std::ops::Range<usize>>,
}

impl Preedit {
    /// Caret column offset relative to `origin`, honoring mid-preedit IME cursor or active clause.
    #[must_use]
    pub(crate) fn caret_offset(&self) -> usize {
        self.selected.as_ref().map_or(self.columns, |sel| {
            if sel.start == sel.end {
                sel.start.min(self.columns)
            } else {
                sel.end.min(self.columns)
            }
        })
    }

    /// Horizontal column scroll offset keeping the active clause/caret visible in narrow panes.
    #[must_use]
    pub(crate) fn visible_scroll_columns(&self, screen_cols: usize) -> usize {
        let avail = screen_cols.saturating_sub(self.origin.column);
        if avail == 0 || self.columns <= avail {
            return 0;
        }
        let max_scroll = self.columns.saturating_sub(avail);
        let focus = self.caret_offset();
        let scroll = focus
            .saturating_sub(avail.saturating_sub(1))
            .min(max_scroll);
        // Align to a cell-group boundary so narrow panes never split a 2-column CJK
        // character, leaving a dead blank leading column or dropping the visible char.
        for (start, _, group_cols) in self.groups() {
            let end = start.saturating_add(group_cols);
            if start < scroll && scroll < end {
                let keep_clause = self
                    .selected
                    .as_ref()
                    .is_some_and(|sel| sel.start < sel.end && sel.start < end)
                    && focus <= start.saturating_add(avail);
                return if keep_clause { start } else { end };
            }
        }
        scroll
    }

    /// 한 셀에 그릴 묶음들: (칸 오프셋, 묶음 글자, 묶음 칸 수). 폭 0 문자는 앞 글자와 같은 칸이다.
    pub(crate) fn groups(&self) -> Vec<(usize, String, usize)> {
        let overlay = krill_term::ime::Overlay {
            origin: self.origin,
            text: &self.text,
            columns: self.columns,
        };
        let mut groups: Vec<(usize, String, usize)> = Vec::new();
        for (offset, ch) in overlay.cells() {
            if groups.last().is_some_and(|g| g.0 == offset) {
                if let Some(g) = groups.last_mut() {
                    g.1.push(ch);
                }
            } else {
                groups.push((offset, ch.to_string(), 0));
            }
        }
        for i in 0..groups.len() {
            let next = groups.get(i + 1).map_or(self.columns, |g| g.0);
            if let Some(g) = groups.get_mut(i) {
                let cur = g.0;
                g.2 = next.saturating_sub(cur);
            }
        }
        groups
    }
}

/// 검색 일치 범위(MK-059). 배경 위·글자 아래에 반투명으로 칠한다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Highlight {
    pub line: u16,
    pub column: u16,
    pub cols: u16,
}

/// 화면 하나를 그리는 요소. 크기는 칸 × (열, 행).
#[derive(Debug)]
pub struct TerminalElement {
    pub screen: Rc<Screen>,
    pub theme: Theme,
    pub preedit: Option<Preedit>,
    /// 확정 뒤 에코 대기 중인 낙관적 글자(OWE-615 원인 1). 화면에 아직 없어도 그린다.
    pub pending: Option<Preedit>,
    /// 원격 예측 로컬 에코 오버레이(Mosh식 낙관적 입력). IME `preedit`/`pending`이 없을 때만 그린다.
    pub prediction: Option<krill_term::predict::PredictionOverlay>,
    /// 그린 자리와 칸 크기를 적어 둔다(IME 후보창 위치).
    pub painted: Option<Painted>,
    /// 마우스 선택(MK-033). 배경 위·글자 아래에 반투명으로 칠한다.
    pub selection: Option<Selection>,
    /// 검색 활성 일치(MK-059). `highlights` 위에 진하게 덧칠한다.
    pub highlight: Option<Highlight>,
    /// 검색 일치 범위 전부(OWE-868). 활성(`highlight`)과 겹치는 칸은 건너뛰고 엷게 칠한다.
    pub highlights: Vec<Highlight>,
    /// ⌘ 아래 파일 경로 링크(OWE-663). 글자색 밑줄을 긋는다.
    pub link: Option<Highlight>,
    /// 터미널 배경 알파(`terminal_opacity_pct / 100`, 글자·장식은 그대로).
    /// 배경 quad에만 곱한다. 기본 1.0(불투명).
    pub opacity: f32,
    /// 그릴 커서 모양(OWE-658). 기본은 화면이 가진 프로그램 지정값, 셸이 [`effective_cursor`]로 덮는다.
    pub cursor: CursorStyle,
    /// 깜박임의 꺼진 순간(OWE-658). 셸 타이머가 뒤집는다.
    pub cursor_hidden: bool,
    /// 비포커스 칸의 빈 테두리 블록 커서(OWE-871). 셸이 포커스 칸이 아닐 때 켠다.
    pub cursor_hollow: bool,
    row_cache: Option<RowPlanCache>,
}

impl TerminalElement {
    pub fn new(screen: Rc<Screen>, theme: Theme) -> Self {
        Self {
            cursor: screen.cursor_style,
            screen,
            theme,
            preedit: None,
            pending: None,
            prediction: None,
            painted: None,
            selection: None,
            highlight: None,
            highlights: Vec::new(),
            link: None,
            opacity: 1.,
            cursor_hidden: false,
            cursor_hollow: false,
            row_cache: None,
        }
    }

    /// 요소를 다시 만들어도 같은 가시 pane의 행 계획을 재사용한다.
    #[must_use]
    pub fn with_row_cache(mut self, cache: RowPlanCache) -> Self {
        self.row_cache = Some(cache);
        self
    }

    /// 배경 알파를 곱한 터미널 배경색.
    fn background(&self) -> Hsla {
        hsla(self.theme.background).opacity(self.opacity.clamp(0., 1.))
    }
}

impl IntoElement for TerminalElement {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for TerminalElement {
    type RequestLayoutState = Size<Pixels>;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Size<Pixels>) {
        let cell = cell_size(window, cx);
        let mut style = Style::default();
        style.size.width = (cell.width * f32::from(self.screen.cols)).into();
        style.size.height = (cell.height * f32::from(self.screen.lines)).into();
        (window.request_layout(style, [], cx), cell)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _cell: &mut Size<Pixels>,
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        cell: &mut Size<Pixels>,
        _prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        #[cfg(target_os = "macos")]
        let _work = crate::responsiveness::work("terminal.paint");
        let cell = *cell;
        if let Some(p) = &self.painted {
            p.set((bounds, cell));
        }
        let theme = &self.theme;
        let family = crate::settings::terminal_font_family(cx);
        let background = self.background();
        window.paint_quad(fill(bounds, background));
        let plans = self.row_cache.as_ref().map_or_else(
            || {
                self.screen
                    .rows
                    .iter()
                    .map(|row| Rc::new(plan_row(row, theme)))
                    .collect()
            },
            |cache| cache.plans(&self.screen, theme),
        );
        let x0 = bounds.origin.x;
        let col_x = |col: u16| x0 + cell.width * f32::from(col);
        let line_y = |line: u16| bounds.origin.y + cell.height * f32::from(line);

        window.paint_layer(bounds, |window| {
            for (line, plan) in (0u16..).zip(plans.iter()) {
                for span in &plan.bg {
                    let origin = point(col_x(span.column), line_y(line));
                    let extent = size(cell.width * f32::from(span.cols), cell.height);
                    window.paint_quad(fill(Bounds::new(origin, extent), hsla(span.color)));
                }
            }
            if let Some(sel) = &self.selection {
                for line in 0..self.screen.lines {
                    if let Some((column, cols)) = sel.span(line, self.screen.cols) {
                        let origin = point(col_x(column), line_y(line));
                        let extent = size(cell.width * f32::from(cols), cell.height);
                        let color = hsla(theme.foreground).opacity(SELECTION_ALPHA);
                        window.paint_quad(fill(Bounds::new(origin, extent), color));
                    }
                }
            }
            for h in &self.highlights {
                if self.highlight.is_some_and(|active| active == *h) {
                    continue;
                }
                if h.line < self.screen.lines && h.cols > 0 {
                    let origin = point(col_x(h.column), line_y(h.line));
                    let extent = size(cell.width * f32::from(h.cols), cell.height);
                    let color = hsla(theme.ansi[3]).opacity(SEARCH_OTHER_ALPHA);
                    window.paint_quad(fill(Bounds::new(origin, extent), color));
                }
            }
            if let Some(h) = self.highlight
                && h.line < self.screen.lines
                && h.cols > 0
            {
                let origin = point(col_x(h.column), line_y(h.line));
                let extent = size(cell.width * f32::from(h.cols), cell.height);
                let color = hsla(theme.ansi[3]).opacity(SEARCH_ACTIVE_ALPHA);
                window.paint_quad(fill(Bounds::new(origin, extent), color));
            }
        });

        // 밑줄·취소선 세로 위치(칸 위에서부터). 기본 글꼴 한 글자 레이아웃의 ascent·descent로(스타일별 캐시).
        let font_size = font_size(window, cx);
        let font_cfg = TerminalFontConfig::from_settings(cx);
        let metrics = cell_metrics(window, cx);
        let text_system = window.text_system();
        let base_font_id = text_system.resolve_font(&term_font(&family, false, false, font_cfg));
        let (style_id, probe_ascent, probe_descent) = if let Some(resolved) =
            SHAPE_CACHE.with(|cache| {
                cache.borrow_mut().resolve_style(
                    text_system,
                    base_font_id,
                    &family,
                    font_size,
                    cell.width,
                    font_cfg,
                )
            }) {
            resolved
        } else {
            let probe = text_system.layout_line(
                "m",
                font_size,
                &[text_run(&family, 1, false, false, font_cfg)],
                None,
            );
            let style_id = SHAPE_CACHE.with(|cache| {
                cache.borrow_mut().register_style(
                    text_system,
                    base_font_id,
                    family.clone(),
                    font_size,
                    cell.width,
                    font_cfg,
                    probe.ascent,
                    probe.descent,
                )
            });
            (style_id, probe.ascent, probe.descent)
        };
        let underline_dy = underline_y_offset(cell.height, probe_ascent, probe_descent);
        let strike_dy =
            (cell.height - probe_ascent - probe_descent) / 2. + probe_ascent * (1. - STRIKE_RISE);

        let mut runs_scratch = SHAPE_CACHE.with(|cache| cache.borrow_mut().take_runs());
        let cursor_state = self.screen.cursor;
        let cursor_width = self.screen.cursor_width();
        window.paint_layer(bounds, |window| {
            let mut paint_segment = |line: u16,
                                     seg: &krill_term::grid::Segment,
                                     window: &mut Window| {
                let two_cell = seg.wide || seg.overflow;
                let cached = SHAPE_CACHE.with(|cache| {
                    cache
                        .borrow_mut()
                        .get_layout(style_id, two_cell, &seg.text, &seg.runs)
                });
                let layout = if let Some(layout) = cached {
                    layout
                } else {
                    runs_scratch.clear();
                    runs_scratch.extend(
                        seg.runs
                            .iter()
                            .map(|r| text_run(&family, r.len, r.bold, r.italic, font_cfg)),
                    );
                    // MK-058: ZWJ 묶음·넘침(VS16) 묶음은 2칸 간격으로 칠한다(엔진 열은 그대로).
                    let force = cell.width * if two_cell { 2. } else { 1. };
                    let layout = window.text_system().layout_line(
                        &seg.text,
                        font_size,
                        &runs_scratch,
                        Some(force),
                    );
                    SHAPE_CACHE.with(|cache| {
                        cache.borrow_mut().insert_layout(
                            style_id,
                            two_cell,
                            &seg.text,
                            &seg.runs,
                            Arc::clone(&layout),
                        );
                    });
                    layout
                };
                // 줄 높이 안에서 세로 가운데(gpui ShapedLine::paint와 같은 계산).
                let baseline = line_y(line)
                    + (cell.height - layout.ascent - layout.descent) / 2.
                    + layout.ascent;
                let glyph_offset_x = metrics.glyph_x * if two_cell { 2. } else { 1. };
                let x = col_x(seg.column) + glyph_offset_x;
                for run in &layout.runs {
                    for g in &run.glyphs {
                        let origin = point(x + g.position.x, baseline + g.position.y);
                        // 글리프 하나를 못 그려도(아틀라스 실패) 화면 나머지는 그린다.
                        let painted = if g.is_emoji {
                            window.paint_emoji(origin, run.font_id, g.id, font_size)
                        } else {
                            let color = seg.color_at(g.index).unwrap_or(theme.foreground);
                            window.paint_glyph(origin, run.font_id, g.id, font_size, hsla(color))
                        };
                        painted.ok();
                    }
                }
            };
            for (line, plan) in (0u16..).zip(plans.iter()) {
                for (spans, dy) in [(&plan.underlines, underline_dy), (&plan.strikes, strike_dy)] {
                    for span in spans {
                        let origin = point(col_x(span.column), line_y(line) + dy);
                        let extent = size(cell.width * f32::from(span.cols), DECORATION);
                        window.paint_quad(fill(Bounds::new(origin, extent), hsla(span.color)));
                    }
                }
                if let Some(link) = self.link.filter(|l| l.line == line) {
                    let origin = point(col_x(link.column), line_y(line) + underline_dy);
                    let extent = size(cell.width * f32::from(link.cols), DECORATION);
                    window.paint_quad(fill(Bounds::new(origin, extent), hsla(theme.foreground)));
                }
                let ligature_breaks = if font_cfg.ligatures {
                    let cursor_span =
                        (cursor_state.visible && !self.cursor_hidden && cursor_state.line == line)
                            .then_some((cursor_state.column, cursor_width));
                    let selection_span = self
                        .selection
                        .as_ref()
                        .and_then(|sel| sel.span(line, self.screen.cols));
                    krill_term::grid::ligature_break_columns(plan, cursor_span, selection_span)
                } else {
                    Vec::new()
                };
                if ligature_breaks.is_empty() {
                    for seg in &plan.segments {
                        paint_segment(line, seg, window);
                    }
                } else {
                    for seg in &plan.segments {
                        for piece in
                            krill_term::grid::split_segment_at_columns(seg, &ligature_breaks)
                        {
                            paint_segment(line, &piece, window);
                        }
                    }
                }
            }
        });
        SHAPE_CACHE.with(|cache| cache.borrow_mut().put_runs(runs_scratch));

        // OWE-615 원인 1·3: 확정 에코 대기 글자와 조합 중 글자를 확정 셀과 같은 폭으로 그린다.
        // `pending`은 밑줄 없이(확정된 글자), `preedit`는 밑줄 장식으로. 커서는 마지막 글자 끝에.
        if self.pending.is_some() || self.preedit.is_some() {
            let screen_cols = usize::from(self.screen.cols);
            let screen_lines = usize::from(self.screen.lines);
            if screen_cols == 0 || screen_lines == 0 {
                return;
            }
            let ime_font_cfg = TerminalFontConfig {
                ligatures: false,
                ..font_cfg
            };
            let paint_run = |run: &Preedit, underline: bool, window: &mut Window| {
                if run.origin.line >= screen_lines || run.origin.column >= screen_cols {
                    return;
                }
                let cols = |v: usize| cell.width * f32::from(u16::try_from(v).unwrap_or(u16::MAX));
                let scroll = run.visible_scroll_columns(screen_cols);
                let visible_cols = run
                    .columns
                    .saturating_sub(scroll)
                    .min(screen_cols.saturating_sub(run.origin.column));
                let row = point(
                    x0 + cell.width
                        * f32::from(u16::try_from(run.origin.column).unwrap_or(u16::MAX)),
                    bounds.origin.y
                        + cell.height
                            * f32::from(u16::try_from(run.origin.line).unwrap_or(u16::MAX)),
                );
                window.paint_quad(fill(
                    Bounds::new(row, size(cols(visible_cols), cell.height)),
                    background,
                ));
                for (offset, text, group_cols) in run.groups() {
                    if offset < scroll {
                        continue;
                    }
                    let rel = offset - scroll;
                    // 확정 셀과 같은 강제 폭(2칸 글자는 2칸, 아니면 1칸)으로 같은 자리에 그린다.
                    let span_cols = f32::from(u16::try_from(group_cols.max(1)).unwrap_or(u16::MAX));
                    let force = cell.width * span_cols;
                    if run
                        .origin
                        .column
                        .saturating_add(rel)
                        .saturating_add(group_cols)
                        > screen_cols
                    {
                        continue;
                    }
                    let x = row.x + cell.width * f32::from(u16::try_from(rel).unwrap_or(u16::MAX));
                    let glyph_x = x + metrics.glyph_x * span_cols;
                    let layout = window.text_system().layout_line(
                        &text,
                        font_size,
                        &[text_run(&family, text.len(), false, false, ime_font_cfg)],
                        Some(force),
                    );
                    // 줄 높이 안에서 세로 가운데(확정 셀과 같은 계산).
                    let baseline =
                        row.y + (cell.height - layout.ascent - layout.descent) / 2. + layout.ascent;
                    for layout_run in &layout.runs {
                        for g in &layout_run.glyphs {
                            let origin = point(glyph_x + g.position.x, baseline + g.position.y);
                            let painted = if g.is_emoji {
                                window.paint_emoji(origin, layout_run.font_id, g.id, font_size)
                            } else {
                                window.paint_glyph(
                                    origin,
                                    layout_run.font_id,
                                    g.id,
                                    font_size,
                                    hsla(theme.foreground),
                                )
                            };
                            // 글리프 하나를 못 그려도(아틀라스 실패) 화면 나머지는 그린다.
                            painted.ok();
                        }
                    }
                    if underline && group_cols > 0 {
                        let active_clause = run.selected.as_ref().is_some_and(|sel| {
                            sel.start < sel.end
                                && offset < sel.end
                                && offset.saturating_add(group_cols) > sel.start
                        });
                        let thickness = if active_clause {
                            DECORATION * 2.
                        } else {
                            DECORATION
                        };
                        let dy = if active_clause {
                            underline_dy - DECORATION
                        } else {
                            underline_dy
                        };
                        let origin = point(x, row.y + dy);
                        let extent = size(cols(group_cols), thickness);
                        window
                            .paint_quad(fill(Bounds::new(origin, extent), hsla(theme.foreground)));
                    }
                }
            };
            if let Some(p) = &self.pending {
                paint_run(p, false, window);
            }
            if let Some(p) = &self.preedit {
                paint_run(p, true, window);
            }
            // 조합 중이면 활성 문절/편집 커서 위치에, 확정 대기면 끝 위치에 그리드와 같은 모양 커서.
            let (caret_column, caret_line) = match (&self.preedit, &self.pending) {
                (Some(p), _) | (None, Some(p)) => {
                    if p.origin.line >= screen_lines || p.origin.column >= screen_cols {
                        return;
                    }
                    let scroll = p.visible_scroll_columns(screen_cols);
                    let rel = p.caret_offset().saturating_sub(scroll);
                    (
                        (p.origin.column + rel).min(screen_cols.saturating_sub(1)),
                        p.origin.line,
                    )
                }
                (None, None) => return,
            };
            let caret = |v: usize| f32::from(u16::try_from(v).unwrap_or(u16::MAX));
            let origin = point(
                x0 + cell.width * caret(caret_column),
                bounds.origin.y + cell.height * caret(caret_line),
            );
            let (origin, extent, alpha) = match self.cursor.shape {
                CursorShape::Block => (origin, size(cell.width, cell.height), CURSOR_ALPHA),
                CursorShape::Underline => (
                    point(origin.x, origin.y + cell.height - CURSOR_THIN),
                    size(cell.width, CURSOR_THIN),
                    1.,
                ),
                CursorShape::Bar => (origin, size(CURSOR_THIN, cell.height), 1.),
            };
            window.paint_quad(fill(
                Bounds::new(origin, extent),
                hsla(theme.cursor).opacity(alpha),
            ));
            return;
        }
        // 원격 예측 로컬 에코 오버레이: IME 조합/대기 중이 아니고 터미널 커서가 보이는 상태(`DECTCEM`)일 때만 그리며 RowPlanCache를 무효화하지 않는다.
        if let Some(pred) = &self.prediction
            && can_paint_prediction_overlay(
                self.screen.cursor.visible,
                pred,
                self.screen.cols,
                self.screen.lines,
            )
        {
            let screen_cols = usize::from(self.screen.cols);
            let pred_font_cfg = TerminalFontConfig {
                ligatures: false,
                ..font_cfg
            };
            let visible_cols = pred
                .columns
                .min(screen_cols.saturating_sub(pred.origin.column));
            let col_px = |v: usize| cell.width * f32::from(u16::try_from(v).unwrap_or(u16::MAX));
            let row = point(
                x0 + col_px(pred.origin.column),
                bounds.origin.y
                    + cell.height * f32::from(u16::try_from(pred.origin.line).unwrap_or(u16::MAX)),
            );
            window.paint_quad(fill(
                Bounds::new(row, size(col_px(visible_cols), cell.height)),
                background,
            ));
            let fg = match pred.style {
                krill_term::predict::PredictStyle::Dim => hsla(theme.foreground).opacity(0.55),
                krill_term::predict::PredictStyle::Underline
                | krill_term::predict::PredictStyle::None => hsla(theme.foreground),
            };
            for (offset, ch) in pred.text.chars().take(visible_cols).enumerate() {
                let mut buf = [0_u8; 4];
                let s = ch.encode_utf8(&mut buf);
                let x = row.x + col_px(offset);
                let glyph_x = x + metrics.glyph_x;
                let layout = window.text_system().layout_line(
                    s,
                    font_size,
                    &[text_run(&family, s.len(), false, false, pred_font_cfg)],
                    Some(cell.width),
                );
                let baseline =
                    row.y + (cell.height - layout.ascent - layout.descent) / 2. + layout.ascent;
                for layout_run in &layout.runs {
                    for g in &layout_run.glyphs {
                        let origin = point(glyph_x + g.position.x, baseline + g.position.y);
                        window
                            .paint_glyph(origin, layout_run.font_id, g.id, font_size, fg)
                            .ok();
                    }
                }
            }
            if pred.style == krill_term::predict::PredictStyle::Underline {
                let origin = point(row.x, row.y + underline_dy);
                let extent = size(col_px(visible_cols), DECORATION);
                window.paint_quad(fill(
                    Bounds::new(origin, extent),
                    hsla(theme.foreground).opacity(0.65),
                ));
            }
            if !self.cursor_hidden && self.screen.cursor.visible {
                let caret_col = pred
                    .origin
                    .column
                    .saturating_add(visible_cols)
                    .min(screen_cols.saturating_sub(1));
                let caret_origin = point(x0 + col_px(caret_col), row.y);
                let (origin, extent, alpha) = match self.cursor.shape {
                    CursorShape::Block => {
                        (caret_origin, size(cell.width, cell.height), CURSOR_ALPHA)
                    }
                    CursorShape::Underline => (
                        point(caret_origin.x, caret_origin.y + cell.height - CURSOR_THIN),
                        size(cell.width, CURSOR_THIN),
                        1.,
                    ),
                    CursorShape::Bar => (caret_origin, size(CURSOR_THIN, cell.height), 1.),
                };
                window.paint_quad(fill(
                    Bounds::new(origin, extent),
                    hsla(theme.cursor).opacity(alpha),
                ));
            }
            return;
        }
        let cur = self.screen.cursor;
        if cur.visible && !self.cursor_hidden {
            let origin = point(col_x(cur.column), line_y(cur.line));
            let width = cell.width * f32::from(self.screen.cursor_width());
            // OWE-871: 비포커스 칸의 블록 커서는 채우지 않고 테두리만 그린다.
            if self.cursor_hollow && self.cursor.shape == CursorShape::Block {
                let color = hsla(theme.cursor);
                let top = Bounds::new(origin, size(width, CURSOR_THIN));
                let bottom = Bounds::new(
                    point(origin.x, origin.y + cell.height - CURSOR_THIN),
                    size(width, CURSOR_THIN),
                );
                let left = Bounds::new(origin, size(CURSOR_THIN, cell.height));
                let right = Bounds::new(
                    point(origin.x + width - CURSOR_THIN, origin.y),
                    size(CURSOR_THIN, cell.height),
                );
                for bounds in [top, bottom, left, right] {
                    window.paint_quad(fill(bounds, color));
                }
                return;
            }
            let (origin, extent, alpha) = match self.cursor.shape {
                CursorShape::Block => (origin, size(width, cell.height), CURSOR_ALPHA),
                CursorShape::Underline => (
                    point(origin.x, origin.y + cell.height - CURSOR_THIN),
                    size(width, CURSOR_THIN),
                    1.,
                ),
                CursorShape::Bar => (origin, size(CURSOR_THIN, cell.height), 1.),
            };
            window.paint_quad(fill(
                Bounds::new(origin, extent),
                hsla(theme.cursor).opacity(alpha),
            ));
        }
    }
}

fn can_paint_prediction_overlay(
    cursor_visible: bool,
    pred: &krill_term::predict::PredictionOverlay,
    cols: u16,
    lines: u16,
) -> bool {
    let screen_cols = usize::from(cols);
    let screen_lines = usize::from(lines);
    cursor_visible
        && screen_cols > 0
        && screen_lines > 0
        && pred.origin.line < screen_lines
        && pred.origin.column < screen_cols
        && pred.columns > 0
}

pub mod path_link;
mod row_cache;
mod url_link;
pub use row_cache::RowPlanCache;

const SHAPE_CACHE_MAX_ENTRIES: usize = 4096;
const SHAPE_CACHE_MAX_BYTES: usize = 8 * 1024 * 1024;
const SHAPE_CACHE_MAX_STYLES: usize = 32;

thread_local! {
    static SHAPE_CACHE: RefCell<ShapeCache> = RefCell::new(ShapeCache::default());
}

fn px_bits(p: Pixels) -> u32 {
    let v = f32::from(p);
    if v == 0.0 { 0 } else { v.to_bits() }
}

fn hash_segment(style_id: u64, two_cell: bool, text: &str, runs: &[krill_term::grid::Run]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    feed(&style_id.to_le_bytes());
    feed(&[u8::from(two_cell)]);
    feed(&text.len().to_le_bytes());
    feed(text.as_bytes());
    feed(&runs.len().to_le_bytes());
    for r in runs {
        feed(&r.len.to_le_bytes());
        feed(&[u8::from(r.bold), u8::from(r.italic)]);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h
}

fn entry_bytes(text_len: usize, runs_len: usize, layout: &LineLayout) -> usize {
    let glyphs: usize = layout.runs.iter().map(|r| r.glyphs.len()).sum();
    std::mem::size_of::<ShapeSlot>()
        + text_len
        + runs_len * std::mem::size_of::<krill_term::grid::Run>()
        + std::mem::size_of::<LineLayout>()
        + layout.runs.len() * std::mem::size_of::<ShapedRun>()
        + glyphs * std::mem::size_of::<ShapedGlyph>()
        + 64
}

struct StyleEntry {
    id: u64,
    text_system: Weak<WindowTextSystem>,
    base_font_id: FontId,
    family: SharedString,
    font_size_bits: u32,
    cell_width_bits: u32,
    font_cfg: TerminalFontConfig,
    probe_ascent: Pixels,
    probe_descent: Pixels,
}

struct ShapeSlot {
    hash: u64,
    style_id: u64,
    two_cell: bool,
    text: Box<str>,
    runs: Box<[krill_term::grid::Run]>,
    layout: Arc<LineLayout>,
    bytes: usize,
    bucket_next: Option<usize>,
    lru_prev: Option<usize>,
    lru_next: Option<usize>,
}

struct ShapeCache {
    next_style_id: u64,
    styles: Vec<StyleEntry>,
    slots: Vec<Option<ShapeSlot>>,
    free_slots: Vec<usize>,
    buckets: HashMap<u64, usize>,
    head: Option<usize>,
    tail: Option<usize>,
    len: usize,
    total_bytes: usize,
    max_entries: usize,
    max_bytes: usize,
    scratch_runs: Vec<TextRun>,
    #[cfg(test)]
    hits: u64,
    #[cfg(test)]
    misses: u64,
}

impl Default for ShapeCache {
    fn default() -> Self {
        Self::with_limits(SHAPE_CACHE_MAX_ENTRIES, SHAPE_CACHE_MAX_BYTES)
    }
}

impl ShapeCache {
    fn with_limits(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            next_style_id: 1,
            styles: Vec::new(),
            slots: Vec::new(),
            free_slots: Vec::new(),
            buckets: HashMap::new(),
            head: None,
            tail: None,
            len: 0,
            total_bytes: 0,
            max_entries,
            max_bytes,
            scratch_runs: Vec::new(),
            #[cfg(test)]
            hits: 0,
            #[cfg(test)]
            misses: 0,
        }
    }

    fn take_runs(&mut self) -> Vec<TextRun> {
        std::mem::take(&mut self.scratch_runs)
    }

    fn put_runs(&mut self, mut runs: Vec<TextRun>) {
        runs.clear();
        if self.scratch_runs.capacity() < runs.capacity() && runs.capacity() <= 256 {
            self.scratch_runs = runs;
        }
    }

    fn prune_dead_styles(&mut self) {
        let mut i = 0;
        while i < self.styles.len() {
            let dead = self
                .styles
                .get(i)
                .is_some_and(|style| style.text_system.upgrade().is_none());
            if dead {
                let removed = self.styles.remove(i);
                self.purge_style(removed.id);
            } else {
                i += 1;
            }
        }
    }

    fn resolve_style(
        &mut self,
        text_system: &Arc<WindowTextSystem>,
        base_font_id: FontId,
        family: &SharedString,
        font_size: Pixels,
        cell_width: Pixels,
        font_cfg: TerminalFontConfig,
    ) -> Option<(u64, Pixels, Pixels)> {
        self.prune_dead_styles();
        let font_size_bits = px_bits(font_size);
        let cell_width_bits = px_bits(cell_width);
        let idx = self.styles.iter().position(|entry| {
            entry.base_font_id == base_font_id
                && entry.font_size_bits == font_size_bits
                && entry.cell_width_bits == cell_width_bits
                && entry.font_cfg == font_cfg
                && entry.family == *family
                && entry
                    .text_system
                    .upgrade()
                    .is_some_and(|arc| Arc::ptr_eq(&arc, text_system))
        })?;
        if idx > 0
            && let Some(prefix) = self.styles.get_mut(..=idx)
        {
            prefix.rotate_right(1);
        }
        self.styles
            .first()
            .map(|s| (s.id, s.probe_ascent, s.probe_descent))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Style key fields and probe metrics are recorded together on miss"
    )]
    fn register_style(
        &mut self,
        text_system: &Arc<WindowTextSystem>,
        base_font_id: FontId,
        family: SharedString,
        font_size: Pixels,
        cell_width: Pixels,
        font_cfg: TerminalFontConfig,
        probe_ascent: Pixels,
        probe_descent: Pixels,
    ) -> u64 {
        if let Some((id, _, _)) = self.resolve_style(
            text_system,
            base_font_id,
            &family,
            font_size,
            cell_width,
            font_cfg,
        ) {
            return id;
        }
        if self.styles.len() >= SHAPE_CACHE_MAX_STYLES
            && let Some(evicted) = self.styles.pop()
        {
            self.purge_style(evicted.id);
        }
        let id = self.next_style_id;
        self.next_style_id = self.next_style_id.wrapping_add(1);
        self.styles.insert(
            0,
            StyleEntry {
                id,
                text_system: Arc::downgrade(text_system),
                base_font_id,
                family,
                font_size_bits: px_bits(font_size),
                cell_width_bits: px_bits(cell_width),
                font_cfg,
                probe_ascent,
                probe_descent,
            },
        );
        id
    }

    fn get_layout(
        &mut self,
        style_id: u64,
        two_cell: bool,
        text: &str,
        runs: &[krill_term::grid::Run],
    ) -> Option<Arc<LineLayout>> {
        let hash = hash_segment(style_id, two_cell, text, runs);
        let mut cur = self.buckets.get(&hash).copied();
        while let Some(idx) = cur {
            let Some(slot) = self.slots.get(idx).and_then(Option::as_ref) else {
                break;
            };
            if slot.style_id == style_id
                && slot.two_cell == two_cell
                && slot.text.as_ref() == text
                && slot.runs.as_ref() == runs
            {
                let layout = Arc::clone(&slot.layout);
                self.touch_lru(idx);
                #[cfg(test)]
                {
                    self.hits = self.hits.saturating_add(1);
                }
                return Some(layout);
            }
            cur = slot.bucket_next;
        }
        #[cfg(test)]
        {
            self.misses = self.misses.saturating_add(1);
        }
        None
    }

    fn insert_layout(
        &mut self,
        style_id: u64,
        two_cell: bool,
        text: &str,
        runs: &[krill_term::grid::Run],
        layout: Arc<LineLayout>,
    ) {
        let bytes = entry_bytes(text.len(), runs.len(), &layout);
        if self.max_entries == 0 || bytes > self.max_bytes {
            return;
        }
        let hash = hash_segment(style_id, two_cell, text, runs);
        let mut cur = self.buckets.get(&hash).copied();
        while let Some(idx) = cur {
            let Some(slot) = self.slots.get(idx).and_then(Option::as_ref) else {
                break;
            };
            if slot.style_id == style_id
                && slot.two_cell == two_cell
                && slot.text.as_ref() == text
                && slot.runs.as_ref() == runs
            {
                self.touch_lru(idx);
                return;
            }
            cur = slot.bucket_next;
        }
        while self.len >= self.max_entries
            || self.total_bytes.saturating_add(bytes) > self.max_bytes
        {
            if !self.evict_lru() {
                break;
            }
        }
        let bucket_head = self.buckets.get(&hash).copied();
        let slot = ShapeSlot {
            hash,
            style_id,
            two_cell,
            text: text.into(),
            runs: runs.into(),
            layout,
            bytes,
            bucket_next: bucket_head,
            lru_prev: None,
            lru_next: None,
        };
        let idx = if let Some(free) = self.free_slots.pop() {
            if let Some(cell) = self.slots.get_mut(free) {
                *cell = Some(slot);
            }
            free
        } else {
            let idx = self.slots.len();
            self.slots.push(Some(slot));
            idx
        };
        self.buckets.insert(hash, idx);
        self.push_front_lru(idx);
        self.len = self.len.saturating_add(1);
        self.total_bytes = self.total_bytes.saturating_add(bytes);
    }

    fn purge_style(&mut self, style_id: u64) {
        let mut cur = self.head;
        while let Some(idx) = cur {
            let Some(slot) = self.slots.get(idx).and_then(Option::as_ref) else {
                break;
            };
            let next = slot.lru_next;
            if slot.style_id == style_id {
                self.remove_slot(idx);
            }
            cur = next;
        }
    }

    fn evict_lru(&mut self) -> bool {
        let Some(tail_idx) = self.tail else {
            return false;
        };
        self.remove_slot(tail_idx)
    }

    fn remove_slot(&mut self, idx: usize) -> bool {
        self.unlink_lru(idx);
        let Some(slot) = self.slots.get_mut(idx).and_then(Option::take) else {
            return false;
        };
        self.unlink_bucket(idx, slot.hash, slot.bucket_next);
        self.len = self.len.saturating_sub(1);
        self.total_bytes = self.total_bytes.saturating_sub(slot.bytes);
        self.free_slots.push(idx);
        true
    }

    fn unlink_bucket(&mut self, idx: usize, hash: u64, bucket_next: Option<usize>) {
        let Some(head_idx) = self.buckets.get(&hash).copied() else {
            return;
        };
        if head_idx == idx {
            if let Some(next) = bucket_next {
                self.buckets.insert(hash, next);
            } else {
                self.buckets.remove(&hash);
            }
            return;
        }
        let mut prev_idx = head_idx;
        while let Some(next) = self
            .slots
            .get(prev_idx)
            .and_then(Option::as_ref)
            .and_then(|s| s.bucket_next)
        {
            if next == idx {
                if let Some(ps) = self.slots.get_mut(prev_idx).and_then(Option::as_mut) {
                    ps.bucket_next = bucket_next;
                }
                break;
            }
            prev_idx = next;
        }
    }

    fn unlink_lru(&mut self, idx: usize) {
        let Some((prev, next)) = self
            .slots
            .get(idx)
            .and_then(Option::as_ref)
            .map(|s| (s.lru_prev, s.lru_next))
        else {
            return;
        };
        match prev {
            Some(p) => {
                if let Some(ps) = self.slots.get_mut(p).and_then(Option::as_mut) {
                    ps.lru_next = next;
                }
            }
            None => self.head = next,
        }
        match next {
            Some(n) => {
                if let Some(ns) = self.slots.get_mut(n).and_then(Option::as_mut) {
                    ns.lru_prev = prev;
                }
            }
            None => self.tail = prev,
        }
        if let Some(s) = self.slots.get_mut(idx).and_then(Option::as_mut) {
            s.lru_prev = None;
            s.lru_next = None;
        }
    }

    fn push_front_lru(&mut self, idx: usize) {
        let old_head = self.head;
        if let Some(h) = old_head
            && let Some(hs) = self.slots.get_mut(h).and_then(Option::as_mut)
        {
            hs.lru_prev = Some(idx);
        }
        if let Some(s) = self.slots.get_mut(idx).and_then(Option::as_mut) {
            s.lru_prev = None;
            s.lru_next = old_head;
        }
        self.head = Some(idx);
        if self.tail.is_none() {
            self.tail = Some(idx);
        }
    }

    fn touch_lru(&mut self, idx: usize) {
        if self.head == Some(idx) {
            return;
        }
        self.unlink_lru(idx);
        self.push_front_lru(idx);
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod shape_cache_tests {
    use super::*;
    use gpui::{TestAppContext, point};
    use krill_proto::theme::DEFAULT;
    use krill_term::grid::{Cell, Flags, Run};

    fn fake_layout(glyphs: usize) -> Arc<LineLayout> {
        let len_px = f32::from(u16::try_from(glyphs).unwrap_or(u16::MAX));
        let shaped = (0..glyphs)
            .map(|i| ShapedGlyph {
                id: gpui::GlyphId(u32::try_from(i).unwrap_or(0)),
                position: point(px(8. * f32::from(u16::try_from(i).unwrap_or(0))), px(0.)),
                index: i,
                is_emoji: false,
            })
            .collect();
        Arc::new(LineLayout {
            font_size: px(14.),
            width: px(8. * len_px),
            ascent: px(11.),
            descent: px(3.),
            runs: vec![ShapedRun {
                font_id: FontId(0),
                glyphs: shaped,
            }],
            len: glyphs,
        })
    }

    #[test]
    fn shape_cache_hits_on_repeat_and_misses_on_style_or_content_change() {
        let mut cache = ShapeCache::with_limits(16, 1024 * 1024);
        let runs = [Run {
            len: 5,
            bold: false,
            italic: false,
        }];
        let layout_a = fake_layout(5);
        cache.insert_layout(1, false, "hello", &runs, Arc::clone(&layout_a));

        let hit = cache.get_layout(1, false, "hello", &runs).unwrap();
        assert!(Arc::ptr_eq(&hit, &layout_a));
        assert_eq!((cache.hits, cache.misses), (1, 0));

        assert!(cache.get_layout(2, false, "hello", &runs).is_none());
        assert!(cache.get_layout(1, true, "hello", &runs).is_none());
        assert!(cache.get_layout(1, false, "world", &runs).is_none());
        let bold_runs = [Run {
            len: 5,
            bold: true,
            italic: false,
        }];
        assert!(cache.get_layout(1, false, "hello", &bold_runs).is_none());
        assert_eq!((cache.hits, cache.misses), (1, 4));
    }

    #[test]
    fn shape_cache_evicts_lru_within_entry_and_byte_bounds() {
        let layout = fake_layout(4);
        let one_bytes = entry_bytes(4, 1, &layout);
        let mut cache = ShapeCache::with_limits(2, one_bytes * 2);
        let runs = [Run {
            len: 4,
            bold: false,
            italic: false,
        }];
        cache.insert_layout(1, false, "aaaa", &runs, Arc::clone(&layout));
        cache.insert_layout(1, false, "bbbb", &runs, Arc::clone(&layout));
        assert_eq!(cache.len, 2);
        assert!(cache.total_bytes <= one_bytes * 2);

        // Touch "aaaa" so "bbbb" becomes LRU tail and gets evicted on "cccc".
        assert!(cache.get_layout(1, false, "aaaa", &runs).is_some());
        cache.insert_layout(1, false, "cccc", &runs, Arc::clone(&layout));
        assert_eq!(cache.len, 2);
        assert!(cache.total_bytes <= one_bytes * 2);
        assert!(cache.get_layout(1, false, "aaaa", &runs).is_some());
        assert!(cache.get_layout(1, false, "cccc", &runs).is_some());
        assert!(cache.get_layout(1, false, "bbbb", &runs).is_none());

        // Byte bound smaller than 2 entries forces eviction down to 1 entry.
        let mut tight = ShapeCache::with_limits(64, one_bytes + 8);
        tight.insert_layout(1, false, "aaaa", &runs, Arc::clone(&layout));
        tight.insert_layout(1, false, "bbbb", &runs, Arc::clone(&layout));
        assert_eq!(tight.len, 1);
        assert!(tight.total_bytes <= one_bytes + 8);
        assert!(tight.get_layout(1, false, "aaaa", &runs).is_none());
        assert!(tight.get_layout(1, false, "bbbb", &runs).is_some());

        // Oversized entry never exceeds max_bytes or evicts existing cached entries.
        let huge = fake_layout(500);
        tight.insert_layout(1, false, "huge", &runs, huge);
        assert_eq!(tight.len, 1);
        assert!(tight.total_bytes <= one_bytes + 8);
        assert!(tight.get_layout(1, false, "bbbb", &runs).is_some());
    }

    #[test]
    fn shape_cache_purge_style_reclaims_all_slots_and_bytes() {
        let mut cache = ShapeCache::with_limits(16, 1024 * 1024);
        let runs = [Run {
            len: 3,
            bold: false,
            italic: false,
        }];
        let layout = fake_layout(3);
        cache.insert_layout(10, false, "one", &runs, Arc::clone(&layout));
        cache.insert_layout(10, false, "two", &runs, Arc::clone(&layout));
        cache.insert_layout(20, false, "keep", &runs, Arc::clone(&layout));
        let bytes_20 = entry_bytes(4, 1, &layout);
        cache.purge_style(10);
        assert_eq!(cache.len, 1);
        assert_eq!(cache.total_bytes, bytes_20);
        assert!(cache.get_layout(10, false, "one", &runs).is_none());
        assert!(cache.get_layout(10, false, "two", &runs).is_none());
        assert!(cache.get_layout(20, false, "keep", &runs).is_some());
    }

    #[gpui::test]
    fn terminal_element_paint_caches_and_invalidates_across_frames_theme_zoom_and_content(
        cx: &mut TestAppContext,
    ) {
        let mut screen = Screen::blank(12, 2);
        screen.rows[0] = "hello world!"
            .chars()
            .map(|ch| Cell {
                ch,
                ..Cell::default()
            })
            .collect();
        screen.rows[1] = "second row!!"
            .chars()
            .map(|ch| Cell {
                ch,
                flags: Flags::BOLD,
                ..Cell::default()
            })
            .collect();
        let screen = Rc::new(screen);
        let (_, cx) = cx.add_window_view(|_, _| Terminal::new(Screen::blank(1, 1), DEFAULT));

        SHAPE_CACHE.with(|cache| {
            *cache.borrow_mut() = ShapeCache::default();
        });

        // Frame 1: cold miss populates the cache for both rows.
        cx.draw(point(px(0.), px(0.)), size(px(400.), px(200.)), |_, _| {
            TerminalElement::new(screen.clone(), DEFAULT)
        });
        let (hits1, misses1, len1) = SHAPE_CACHE.with(|c| {
            let c = c.borrow();
            (c.hits, c.misses, c.len)
        });
        assert_eq!(hits1, 0);
        assert_eq!(misses1, 2);
        assert_eq!(len1, 2);

        // Frame 2: identical screen + theme hits both segments without shaping.
        cx.draw(point(px(0.), px(0.)), size(px(400.), px(200.)), |_, _| {
            TerminalElement::new(screen.clone(), DEFAULT)
        });
        let (hits2, misses2) = SHAPE_CACHE.with(|c| {
            let c = c.borrow();
            (c.hits, c.misses)
        });
        assert_eq!(hits2, 2);
        assert_eq!(misses2, 2);

        // Frame 3: theme color change keeps color-independent shaping hits.
        let mut alt_theme = DEFAULT;
        alt_theme.foreground = Rgb {
            r: 10,
            g: 200,
            b: 30,
        };
        cx.draw(point(px(0.), px(0.)), size(px(400.), px(200.)), |_, _| {
            TerminalElement::new(screen.clone(), alt_theme)
        });
        let (hits3, misses3) = SHAPE_CACHE.with(|c| {
            let c = c.borrow();
            (c.hits, c.misses)
        });
        assert_eq!(hits3, 4);
        assert_eq!(misses3, 2);

        // Frame 4: single row content edit misses only the modified row.
        let mut edited = (*screen).clone();
        edited.rows[0][0].ch = 'H';
        let edited = Rc::new(edited);
        cx.draw(point(px(0.), px(0.)), size(px(400.), px(200.)), |_, _| {
            TerminalElement::new(edited.clone(), alt_theme)
        });
        let (hits4, misses4) = SHAPE_CACHE.with(|c| {
            let c = c.borrow();
            (c.hits, c.misses)
        });
        assert_eq!(hits4, 5);
        assert_eq!(misses4, 3);

        // Frame 5: font size / zoom change invalidates style and re-shapes cleanly.
        cx.update(|window, _| window.set_rem_size(px(24.)));
        cx.draw(point(px(0.), px(0.)), size(px(400.), px(200.)), |_, _| {
            TerminalElement::new(edited.clone(), alt_theme)
        });
        let (hits5, misses5, styles5) = SHAPE_CACHE.with(|c| {
            let c = c.borrow();
            (c.hits, c.misses, c.styles.len())
        });
        assert_eq!(hits5, 5);
        assert_eq!(misses5, 5);
        assert_eq!(styles5, 2);
    }

    #[gpui::test]
    fn hidden_cursor_suppresses_prediction_overlay_and_predicted_caret(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut screen = Screen::blank(40, 5);
        screen.cursor.line = 0;
        screen.cursor.column = 2;
        screen.cursor.visible = true;
        let overlay = krill_term::predict::PredictionOverlay {
            origin: krill_term::ime::CellPoint { line: 0, column: 2 },
            text: "hi".to_owned(),
            columns: 2,
            style: krill_term::predict::PredictStyle::Underline,
        };
        assert!(can_paint_prediction_overlay(
            screen.cursor.visible,
            &overlay,
            screen.cols,
            screen.lines
        ));

        screen.cursor.visible = false;
        assert!(
            !can_paint_prediction_overlay(
                screen.cursor.visible,
                &overlay,
                screen.cols,
                screen.lines
            ),
            "DECTCEM hidden cursor must suppress prediction overlay and caret painting"
        );

        let hidden_screen = Rc::new(screen);
        let (_, vcx) = cx.add_window_view(|_, _| Terminal::new(Screen::blank(1, 1), DEFAULT));
        vcx.draw(point(px(0.), px(0.)), size(px(400.), px(120.)), |_, _| {
            let mut el = TerminalElement::new(hidden_screen.clone(), DEFAULT);
            el.prediction = Some(overlay.clone());
            el
        });
    }

    #[test]
    fn cell_metrics_cache_reuses_entries_across_thousand_calls() {
        let mut cache = CellMetricsCache::default();
        let base_key = CellMetricsKey {
            family: SharedString::from("Menlo"),
            font_size_bits: 14.0_f32.to_bits(),
            font_cfg: TerminalFontConfig {
                weight: 400,
                bold_weight: 700,
                ligatures: false,
            },
            line_height_bits: 1.2_f32.to_bits(),
            cell_width_bits: 1.0_f32.to_bits(),
        };
        let expected = compute_cell_metrics(px(14.), px(8.4), px(11.0), px(-3.0), 1.2, 1.0);
        for _ in 0..1_000 {
            let m = cache.get_or_compute(base_key.clone(), || expected);
            assert_eq!(m, expected);
        }
        assert_eq!(
            cache.computations, 1,
            "1,000 cell_metrics lookups with identical key must compute once (99.9% cache hit)"
        );

        let zoomed_key = CellMetricsKey {
            font_size_bits: 16.0_f32.to_bits(),
            ..base_key.clone()
        };
        let zoomed = compute_cell_metrics(px(16.), px(9.6), px(12.5), px(-3.5), 1.2, 1.0);
        assert_eq!(cache.get_or_compute(zoomed_key, || zoomed), zoomed);
        assert_eq!(cache.computations, 2);
        // Original entry still hits LRU cache.
        assert_eq!(cache.get_or_compute(base_key, || expected), expected);
        assert_eq!(cache.computations, 2);
    }
}
