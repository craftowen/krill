use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash as _, Hasher as _};
use std::ops::Range;
use std::sync::Arc;

use gpui::{
    App, BorderStyle, Bounds, Corners, Edges, Element, ElementId, GlobalElementId, HighlightStyle,
    Hitbox, HitboxBehavior, Hsla, InspectorElementId, IntoElement, LayoutId, PaintQuad, Pixels,
    Point, SharedString, StyledText, TextLayout, Window,
};
use gpui_component::highlighter::{HighlightTheme, SyntaxHighlighter};
use gpui_component::{
    ActiveTheme as _, Rope, TextSelection, TextSelectionHandle, TextSelectionRegistration,
    TextSelectionRun,
};

/// Fenced code block text with syntax highlights that participates in window-scoped `TextSelection`.
pub(super) struct SelectableHighlightedText {
    id: ElementId,
    text: SharedString,
    styled_text: StyledText,
    selection_color: Hsla,
}

impl SelectableHighlightedText {
    pub(super) fn new(
        id: impl Into<ElementId>,
        language_tag: &str,
        code: impl Into<SharedString>,
        cx: &App,
    ) -> Self {
        let text: SharedString = code.into();
        let theme = cx.theme();
        let runs = highlight_code_runs_cached(language_tag, text.as_ref(), &theme.highlight_theme);
        let styled_text = if runs.is_empty() {
            StyledText::new(text.clone())
        } else {
            StyledText::new(text.clone()).with_highlights(runs.iter().cloned())
        };
        Self {
            id: id.into(),
            text,
            styled_text,
            selection_color: theme.selection,
        }
    }

    fn paint_selection(layout: &TextLayout, range: Range<usize>, color: Hsla, window: &mut Window) {
        let (Some(start), Some(end)) = (
            layout.position_for_index(range.start),
            layout.position_for_index(range.end),
        ) else {
            return;
        };
        for bounds in selection_quad_bounds(start, end, layout.bounds(), layout.line_height()) {
            window.paint_quad(PaintQuad {
                bounds,
                background: color.into(),
                corner_radii: Corners::default(),
                border_widths: Edges::default(),
                border_color: krill_app_core::ui::transparent(),
                border_style: BorderStyle::default(),
            });
        }
    }
}

fn selection_quad_bounds(
    start: Point<Pixels>,
    end: Point<Pixels>,
    bounds: Bounds<Pixels>,
    line_height: Pixels,
) -> Vec<Bounds<Pixels>> {
    if start.y == end.y {
        return vec![Bounds::from_corners(
            start,
            Point::new(end.x, end.y + line_height),
        )];
    }

    let mut quads = vec![Bounds::from_corners(
        start,
        Point::new(bounds.right(), start.y + line_height),
    )];
    if end.y > start.y + line_height {
        quads.push(Bounds::from_corners(
            Point::new(bounds.left(), start.y + line_height),
            Point::new(bounds.right(), end.y),
        ));
    }
    quads.push(Bounds::from_corners(
        Point::new(bounds.left(), end.y),
        Point::new(end.x, end.y + line_height),
    ));
    quads
}

impl IntoElement for SelectableHighlightedText {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

#[derive(Clone)]
pub(super) struct SelectableTextState {
    handle: TextSelectionHandle,
    last_selected_text: Option<String>,
}

impl Element for SelectableHighlightedText {
    type RequestLayoutState = SelectableTextState;
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let state = if let Some(global_id) = global_id {
            window.with_element_state(global_id, |retained: Option<SelectableTextState>, _| {
                let state = retained.unwrap_or_else(|| SelectableTextState {
                    handle: TextSelectionHandle::new(self.text.clone(), cx),
                    last_selected_text: None,
                });
                (state.clone(), state)
            })
        } else {
            SelectableTextState {
                handle: TextSelectionHandle::new(self.text.clone(), cx),
                last_selected_text: None,
            }
        };
        let (layout_id, ()) = self
            .styled_text
            .request_layout(global_id, inspector_id, window, cx);
        (layout_id, state)
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.styled_text
            .prepaint(global_id, inspector_id, bounds, &mut (), window, cx);
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let registration = TextSelectionRegistration::new(hitbox.clone(), bounds)
            .with_text_bounds(vec![bounds])
            .with_rendered_element(&state.handle, window, cx);
        state.handle.register(registration, window, cx);
        hitbox
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let layout = self.styled_text.layout().clone();
        let has_selection = TextSelection::has_selection(window, cx);
        let projection = state.handle.update_runs(
            &[TextSelectionRun::new(
                self.text.clone(),
                layout.clone(),
                bounds,
            )],
            cx,
        );
        let has_projected_ranges = projection.ranges().iter().any(Option::is_some);
        if has_selection || has_projected_ranges {
            let selected_after = TextSelection::selected_text(window, cx);
            if state.last_selected_text.as_deref() != Some(selected_after.as_str()) {
                state.last_selected_text = Some(selected_after);
                if let Some(global_id) = global_id {
                    let updated = state.clone();
                    window.with_element_state(global_id, |_: Option<SelectableTextState>, _| {
                        ((), updated)
                    });
                }
                window.refresh();
            }
        } else if state.last_selected_text.is_some() {
            state.last_selected_text = None;
            if let Some(global_id) = global_id {
                let updated = state.clone();
                window.with_element_state(global_id, |_: Option<SelectableTextState>, _| {
                    ((), updated)
                });
            }
        }
        for range in projection.ranges().iter().flatten().cloned() {
            Self::paint_selection(&layout, range, self.selection_color, window);
        }
        self.styled_text.paint(
            global_id,
            inspector_id,
            bounds,
            &mut (),
            &mut (),
            window,
            cx,
        );
    }
}

pub(super) fn normalize_fence_language_key(tag: &str) -> String {
    let token = tag
        .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
        .next()
        .unwrap_or("")
        .trim_matches(|c: char| matches!(c, '{' | '}' | '`' | '"' | '\''))
        .trim()
        .to_ascii_lowercase();
    match token.as_str() {
        "rs" | "rust" => "rust".to_owned(),
        "json" | "jsonc" | "json5" => "json".to_owned(),
        _ => token,
    }
}

const MAX_HIGHLIGHT_CACHE_ENTRIES: usize = 256;
const MAX_HIGHLIGHT_CACHE_CODE_BYTES: usize = 64 * 1024;
const MAX_SYNTAX_LINE_BYTES: usize = krill_app_core::editor::syntax::MAX_SYNTAX_LINE_BYTES;
const TREESITTER_PARSE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(2);

type HighlightRuns = Arc<[(Range<usize>, HighlightStyle)]>;

#[derive(Clone, PartialEq, Eq, Hash)]
struct HighlightCacheKey {
    lang: String,
    theme_sig: u64,
    code_hash: u64,
    code_len: usize,
}

struct HighlightCacheEntry {
    code: String,
    runs: HighlightRuns,
}

#[derive(Default)]
struct HighlightCache {
    map: HashMap<HighlightCacheKey, HighlightCacheEntry>,
    order: VecDeque<HighlightCacheKey>,
}

fn highlight_theme_signature(theme: &HighlightTheme) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    theme.name.hash(&mut hasher);
    theme.appearance.hash(&mut hasher);
    if let Some(bg) = theme.style.editor_background {
        bg.h.to_bits().hash(&mut hasher);
        bg.s.to_bits().hash(&mut hasher);
        bg.l.to_bits().hash(&mut hasher);
        bg.a.to_bits().hash(&mut hasher);
    }
    if let Some(fg) = theme.style.editor_foreground {
        fg.h.to_bits().hash(&mut hasher);
        fg.s.to_bits().hash(&mut hasher);
        fg.l.to_bits().hash(&mut hasher);
        fg.a.to_bits().hash(&mut hasher);
    }
    hasher.finish()
}

pub(super) fn highlight_code_runs_cached(
    language_tag: &str,
    code: &str,
    highlight_theme: &HighlightTheme,
) -> HighlightRuns {
    if code.is_empty() {
        return Arc::from([]);
    }
    let key_lang = normalize_fence_language_key(language_tag);
    if key_lang.is_empty() {
        return Arc::from([]);
    }
    if code.len() > MAX_HIGHLIGHT_CACHE_CODE_BYTES {
        // Avoid synchronous per-frame tree-sitter reparsing on oversized (>64 KiB) code fences.
        return Arc::from([]);
    }
    if !code
        .split('\n')
        .any(|line| line.trim_end_matches('\r').len() <= MAX_SYNTAX_LINE_BYTES)
    {
        // Skip highlighting blocks whose lines all exceed the 4 KiB per-line syntax cap.
        return Arc::from([]);
    }

    let mut code_hasher = std::collections::hash_map::DefaultHasher::new();
    code.hash(&mut code_hasher);
    let cache_key = HighlightCacheKey {
        lang: key_lang.clone(),
        theme_sig: highlight_theme_signature(highlight_theme),
        code_hash: code_hasher.finish(),
        code_len: code.len(),
    };

    thread_local! {
        static RUNS_CACHE: RefCell<HighlightCache> = RefCell::new(HighlightCache::default());
    }

    if let Some(hit) = RUNS_CACHE.with(|cell| {
        cell.borrow()
            .map
            .get(&cache_key)
            .filter(|entry| entry.code == code)
            .map(|entry| Arc::clone(&entry.runs))
    }) {
        return hit;
    }

    let runs: HighlightRuns = Arc::from(compute_highlight_runs(&key_lang, code, highlight_theme));
    RUNS_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if !cache.map.contains_key(&cache_key) {
            while cache.map.len() >= MAX_HIGHLIGHT_CACHE_ENTRIES {
                let Some(oldest) = cache.order.pop_front() else {
                    break;
                };
                cache.map.remove(&oldest);
            }
            cache.order.push_back(cache_key.clone());
        }
        cache.map.insert(
            cache_key,
            HighlightCacheEntry {
                code: code.to_owned(),
                runs: Arc::clone(&runs),
            },
        );
    });
    runs
}

#[cfg(test)]
pub(super) fn highlight_code_runs(
    language_tag: &str,
    code: &str,
    highlight_theme: &HighlightTheme,
) -> Vec<(Range<usize>, HighlightStyle)> {
    highlight_code_runs_cached(language_tag, code, highlight_theme).to_vec()
}

fn compute_highlight_runs(
    key: &str,
    code: &str,
    highlight_theme: &HighlightTheme,
) -> Vec<(Range<usize>, HighlightStyle)> {
    compute_highlight_runs_with_timeout(key, code, highlight_theme, Some(TREESITTER_PARSE_TIMEOUT))
}

fn compute_highlight_runs_with_timeout(
    key: &str,
    code: &str,
    highlight_theme: &HighlightTheme,
    parse_timeout: Option<std::time::Duration>,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let raw = if matches!(key, "rust" | "json") {
        let masked = mask_overlong_lines(code);
        highlight_with_treesitter(key, masked.as_ref(), highlight_theme, parse_timeout)
    } else {
        krill_app_core::editor::syntax::tokenize_for(key, code)
            .into_iter()
            .filter_map(|(range, kind)| highlight_theme.style(kind).map(|style| (range, style)))
            .collect()
    };

    sanitize_highlight_runs(code, raw)
}

/// Replaces lines whose body exceeds `MAX_SYNTAX_LINE_BYTES` with equal-length ASCII spaces
/// while keeping `\r`/`\n` line endings intact so byte offsets remain aligned with `code`.
fn mask_overlong_lines(code: &str) -> std::borrow::Cow<'_, str> {
    if !code
        .split('\n')
        .any(|line| line.trim_end_matches('\r').len() > MAX_SYNTAX_LINE_BYTES)
    {
        return std::borrow::Cow::Borrowed(code);
    }
    let mut out = String::with_capacity(code.len());
    for chunk in code.split_inclusive('\n') {
        let (without_lf, lf) = chunk.strip_suffix('\n').map_or((chunk, ""), |s| (s, "\n"));
        let (body, cr) = without_lf
            .strip_suffix('\r')
            .map_or((without_lf, ""), |s| (s, "\r"));
        if body.len() > MAX_SYNTAX_LINE_BYTES {
            out.extend(std::iter::repeat_n(' ', body.len()));
        } else {
            out.push_str(body);
        }
        out.push_str(cr);
        out.push_str(lf);
    }
    std::borrow::Cow::Owned(out)
}

fn highlight_with_treesitter(
    lang: &str,
    code: &str,
    highlight_theme: &HighlightTheme,
    parse_timeout: Option<std::time::Duration>,
) -> Vec<(Range<usize>, HighlightStyle)> {
    thread_local! {
        static HIGHLIGHTERS: RefCell<HashMap<String, SyntaxHighlighter>> =
            RefCell::new(HashMap::new());
    }
    HIGHLIGHTERS.with(|cache| {
        let mut cache = cache.borrow_mut();
        let highlighter = cache
            .entry(lang.to_owned())
            .or_insert_with(|| SyntaxHighlighter::new(lang));
        let rope = Rope::from_str(code);
        if !highlighter.update(None, &rope, parse_timeout) {
            return Vec::new();
        }
        highlighter
            .styles(&(0..code.len()), highlight_theme)
            .into_iter()
            .filter(|(_, style)| *style != HighlightStyle::default())
            .collect()
    })
}

fn sanitize_highlight_runs(
    code: &str,
    mut runs: Vec<(Range<usize>, HighlightStyle)>,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let len = code.len();
    runs.retain(|(r, _)| {
        r.start < r.end
            && r.end <= len
            && code.is_char_boundary(r.start)
            && code.is_char_boundary(r.end)
    });
    if runs.is_empty() {
        return Vec::new();
    }
    // Flatten potentially nested/overlapping spans: narrower (inner) spans take precedence
    // over wider outer spans while preserving non-overlapped outer prefixes and suffixes.
    runs.sort_by(|(a, _), (b, _)| a.start.cmp(&b.start).then_with(|| b.end.cmp(&a.end)));
    let mut boundaries = Vec::with_capacity(runs.len() * 2);
    for (r, _) in &runs {
        boundaries.push(r.start);
        boundaries.push(r.end);
    }
    boundaries.sort_unstable();
    boundaries.dedup();
    let mut out: Vec<(Range<usize>, HighlightStyle)> = Vec::with_capacity(runs.len());
    let mut active_start = 0usize;
    for pair in boundaries.windows(2) {
        let seg_start = pair[0];
        let seg_end = pair[1];
        if seg_start >= seg_end {
            continue;
        }
        while active_start < runs.len() && runs[active_start].0.end <= seg_start {
            active_start += 1;
        }
        let mut best: Option<(usize, HighlightStyle)> = None;
        for (r, style) in runs.iter().skip(active_start) {
            if r.start >= seg_end {
                break;
            }
            if r.start <= seg_start && r.end >= seg_end {
                let span_len = r.end - r.start;
                if best.is_none_or(|(best_len, _)| span_len <= best_len) {
                    best = Some((span_len, *style));
                }
            }
        }
        if let Some((_, style)) = best {
            if let Some((last_range, last_style)) = out.last_mut()
                && last_range.end == seg_start
                && *last_style == style
            {
                last_range.end = seg_end;
            } else {
                out.push((seg_start..seg_end, style));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlight_code_runs_covers_rust_json_and_python_safely() {
        let theme = HighlightTheme::default_dark();

        let rust_runs = highlight_code_runs("rs", "fn main() { let x = 1; }", &theme);
        assert!(!rust_runs.is_empty(), "rust fence should highlight");

        let json_runs = highlight_code_runs("json", "{\"ok\": true, \"n\": 42}", &theme);
        assert!(!json_runs.is_empty(), "json fence should highlight");

        let py_runs = highlight_code_runs("python", "def f():\n    return '한글'\n", &theme);
        assert!(!py_runs.is_empty(), "python fence should highlight");
        for (r, _) in &py_runs {
            assert!(r.start < r.end && r.end <= "def f():\n    return '한글'\n".len());
        }
    }

    #[test]
    fn sanitize_highlight_runs_flattens_overlapping_nested_spans() {
        let text = "hello ${name} world";
        let outer = HighlightStyle {
            font_style: Some(gpui::FontStyle::Italic),
            ..Default::default()
        };
        let inner = HighlightStyle {
            font_weight: Some(gpui::FontWeight::BOLD),
            ..Default::default()
        };
        let runs = sanitize_highlight_runs(text, vec![(0..text.len(), outer), (6..13, inner)]);
        assert_eq!(
            runs,
            vec![(0..6, outer), (6..13, inner), (13..text.len(), outer)],
            "narrower inner span must take precedence while keeping outer prefix and suffix"
        );
    }

    #[test]
    fn highlight_code_runs_caps_500kib_single_line_and_mixed_overlong_lines() {
        let theme = HighlightTheme::default_dark();

        // 500 KiB single-line JS, CSS, and JSON must all return empty runs in < 50ms.
        let minified_js = "const x=1;function f(a){return a+1;}".repeat(15_000);
        let minified_css = ".card{color:#fff;margin:8px;}".repeat(18_000);
        let minified_json = format!("[{}0]", "{\"k\":\"value\",\"n\":42},".repeat(25_000));
        for (lang, src) in [
            ("js", &minified_js),
            ("css", &minified_css),
            ("json", &minified_json),
        ] {
            assert!(src.len() > 500 * 1024);
            let start = std::time::Instant::now();
            let runs = highlight_code_runs(lang, src, &theme);
            let elapsed = start.elapsed();
            assert!(
                runs.is_empty(),
                "{lang} 500 KiB single line must skip highlighting"
            );
            assert!(
                elapsed < std::time::Duration::from_millis(50),
                "{lang} 500 KiB single line took {elapsed:?} (>= 50ms)"
            );
        }

        // Mixed short + >4 KiB single line within 64 KiB block: short lines highlight, >4 KiB line stays plain.
        let long_line = format!("let s = \"{}\";", "a".repeat(MAX_SYNTAX_LINE_BYTES + 128));
        let mixed_rust = format!("fn a() {{ let x = 1; }}\n{long_line}\nfn b() {{ let y = 2; }}\n");
        assert!(mixed_rust.len() < MAX_HIGHLIGHT_CACHE_CODE_BYTES);
        let long_start = mixed_rust.find(&long_line).unwrap();
        let long_end = long_start + long_line.len();
        let masked = mask_overlong_lines(&mixed_rust);
        let masked_bytes = masked.as_bytes();
        let src_bytes = mixed_rust.as_bytes();
        assert_eq!(masked_bytes.len(), src_bytes.len());
        assert_eq!(masked_bytes.get(..long_start), src_bytes.get(..long_start));
        assert!(
            masked_bytes
                .get(long_start..long_end)
                .is_some_and(|s| s.iter().all(|&b| b == b' '))
        );
        assert_eq!(masked_bytes.get(long_end..), src_bytes.get(long_end..));
        // Pass None for parse_timeout so this test verifies masking + span behavior deterministically
        // without failing under CI debug-build 2ms wall-clock contention.
        let runs = compute_highlight_runs_with_timeout("rust", &mixed_rust, &theme, None);
        assert!(
            runs.iter().any(|(r, _)| r.end <= long_start),
            "short line before >4 KiB line must still highlight"
        );
        assert!(
            runs.iter().any(|(r, _)| r.start >= long_end),
            "short line after >4 KiB line must still highlight"
        );
        assert!(
            runs.iter()
                .all(|(r, _)| r.end <= long_start || r.start >= long_end),
            "overlong >4 KiB Rust line must emit zero styled highlight runs"
        );
    }

    #[test]
    fn mask_overlong_lines_preserves_utf8_boundaries_and_crlf() {
        let short = "let ok = 1;\r\n";
        let long_utf8 = format!("let k = \"{}\";", "가".repeat(MAX_SYNTAX_LINE_BYTES / 2));
        let tail = "let end = 2;\n";
        let src = format!("{short}{long_utf8}\r\n{tail}");
        let masked = mask_overlong_lines(&src);
        assert_eq!(masked.len(), src.len());
        assert!(masked.starts_with(short));
        assert!(masked.ends_with(&format!("\r\n{tail}")));
        let middle_end = src.len() - tail.len() - 2;
        let middle = masked
            .as_bytes()
            .get(short.len()..middle_end)
            .unwrap_or_default();
        assert_eq!(middle.len(), long_utf8.len());
        assert!(middle.iter().all(|&b| b == b' '));
    }
}
