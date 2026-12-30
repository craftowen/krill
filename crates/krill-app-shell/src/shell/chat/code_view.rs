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
/// 파싱 시간을 넘긴 블록을 다시 시도하기까지 건너뛰는 조회(렌더) 수의 상한. 1부터 두 배씩 늘어난다.
const MAX_HIGHLIGHT_RETRY_LOOKUPS: u32 = 256;

#[cfg(not(test))]
const fn parse_timeout() -> std::time::Duration {
    TREESITTER_PARSE_TIMEOUT
}

#[cfg(test)]
thread_local! {
    static TEST_PARSE_TIMEOUT: std::cell::Cell<std::time::Duration> =
        const { std::cell::Cell::new(TREESITTER_PARSE_TIMEOUT) };
}

#[cfg(test)]
fn parse_timeout() -> std::time::Duration {
    TEST_PARSE_TIMEOUT.get()
}

/// 현재 스레드의 파싱 제한을 바꾼다. `Duration::MAX`면 부하와 무관하게 끝까지 파싱하고, 0이면 항상 시간 초과다.
#[cfg(test)]
pub(super) fn set_parse_timeout_for_test(timeout: std::time::Duration) {
    TEST_PARSE_TIMEOUT.set(timeout);
}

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
    /// 시간 초과로 `runs`가 비어 있을 때만 있다. 정상 결과(빈 결과 포함)는 `None`이라 다시 계산하지 않는다.
    retry: Option<HighlightRetry>,
}

struct HighlightRetry {
    /// 다시 시도하기 전에 더 건너뛸 조회 수.
    skip: u32,
    backoff: u32,
}

#[derive(Default)]
struct HighlightCache {
    map: HashMap<HighlightCacheKey, HighlightCacheEntry>,
    order: VecDeque<HighlightCacheKey>,
}

impl HighlightCache {
    /// `compute`의 `None`은 시간 초과다. 확정 결과로 남기지 않되, 매 프레임 다시 파싱하지 않게 조회 수 기준으로
    /// 간격을 늘려 가며 재시도한다.
    fn get_or_compute(
        &mut self,
        key: HighlightCacheKey,
        code: &str,
        compute: impl FnOnce() -> Option<Vec<(Range<usize>, HighlightStyle)>>,
    ) -> HighlightRuns {
        let mut backoff = 1;
        if let Some(entry) = self.map.get_mut(&key).filter(|entry| entry.code == code) {
            match &mut entry.retry {
                None => return Arc::clone(&entry.runs),
                Some(retry) if retry.skip > 0 => {
                    retry.skip -= 1;
                    return Arc::clone(&entry.runs);
                }
                Some(retry) => backoff = (retry.backoff * 2).min(MAX_HIGHLIGHT_RETRY_LOOKUPS),
            }
        }

        let computed = compute();
        let retry = computed.is_none().then_some(HighlightRetry {
            skip: backoff,
            backoff,
        });
        let runs: HighlightRuns = Arc::from(computed.unwrap_or_default());
        if !self.map.contains_key(&key) {
            while self.map.len() >= MAX_HIGHLIGHT_CACHE_ENTRIES {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                self.map.remove(&oldest);
            }
            self.order.push_back(key.clone());
        }
        self.map.insert(
            key,
            HighlightCacheEntry {
                code: code.to_owned(),
                runs: Arc::clone(&runs),
                retry,
            },
        );
        runs
    }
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

    RUNS_CACHE.with(|cell| {
        cell.borrow_mut().get_or_compute(cache_key, code, || {
            compute_highlight_runs(&key_lang, code, highlight_theme)
        })
    })
}

#[cfg(test)]
pub(super) fn highlight_code_runs(
    language_tag: &str,
    code: &str,
    highlight_theme: &HighlightTheme,
) -> Vec<(Range<usize>, HighlightStyle)> {
    set_parse_timeout_for_test(std::time::Duration::MAX);
    highlight_code_runs_cached(language_tag, code, highlight_theme).to_vec()
}

/// 파싱 시간을 넘기면 `None`. 강조할 것이 없는 정상 결과는 `Some(vec![])`다.
fn compute_highlight_runs(
    key: &str,
    code: &str,
    highlight_theme: &HighlightTheme,
) -> Option<Vec<(Range<usize>, HighlightStyle)>> {
    let raw = if matches!(key, "rust" | "json") {
        highlight_with_treesitter(key, code, highlight_theme)?
    } else {
        krill_app_core::editor::syntax::tokenize_for(key, code)
            .into_iter()
            .filter_map(|(range, kind)| highlight_theme.style(kind).map(|style| (range, style)))
            .collect()
    };

    Some(sanitize_highlight_runs(code, raw))
}

fn highlight_with_treesitter(
    lang: &str,
    code: &str,
    highlight_theme: &HighlightTheme,
) -> Option<Vec<(Range<usize>, HighlightStyle)>> {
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
        if !highlighter.update(None, &rope, Some(parse_timeout())) {
            // update는 시간 초과여도 text를 새 글로 바꿔 두어 같은 글의 재시도를 이미 파싱한 것으로 본다. 비워서 막는다.
            highlighter.update(None, &Rope::new(), None);
            return None;
        }
        let runs = highlighter
            .styles(&(0..code.len()), highlight_theme)
            .into_iter()
            .filter(|(_, style)| *style != HighlightStyle::default())
            .collect();
        Some(runs)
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

    /// 시간 초과 뒤 같은 블록은 다음 조회들에서 색을 되찾고, 다른 블록도 중단된 파싱을 이어받지 않는다.
    /// 60KB 코드는 0.5ms 안에 파싱되지 않으므로 파싱 도중에 끊기며, 부하는 시간 초과 쪽으로만 작용한다.
    #[test]
    fn timed_out_highlight_recovers_without_polluting_other_blocks() {
        let theme = HighlightTheme::default_dark();
        let slow = "fn slow() { let x = \"a\"; }\n".repeat(2_200);
        assert!(slow.len() < MAX_HIGHLIGHT_CACHE_CODE_BYTES);
        let other = "struct Other { n: u32 }\n// done\n".repeat(50);
        // 하이라이터가 thread-local이라 새 스레드의 결과는 시간 초과를 겪지 않은 기준값이다.
        let fresh = |code: &str| {
            let (code, theme) = (code.to_owned(), theme.clone());
            std::thread::spawn(move || highlight_code_runs("rust", &code, &theme))
                .join()
                .unwrap()
        };

        for (i, timeout_us) in [0, 500].into_iter().enumerate() {
            let slow = format!("// {i}\n{slow}");
            let other = format!("// {i}\n{other}");
            set_parse_timeout_for_test(std::time::Duration::from_micros(timeout_us));
            assert!(highlight_code_runs_cached("rust", &slow, &theme).is_empty());

            set_parse_timeout_for_test(std::time::Duration::MAX);
            let got = highlight_code_runs_cached("rust", &other, &theme).to_vec();
            assert!(
                got == fresh(&other),
                "other block polluted ({timeout_us}us)"
            );
            // 첫 시간 초과 뒤에는 한 번만 건너뛰고 다시 파싱한다.
            assert!(highlight_code_runs_cached("rust", &slow, &theme).is_empty());
            let got = highlight_code_runs_cached("rust", &slow, &theme).to_vec();
            assert!(!got.is_empty());
            assert!(
                got == fresh(&slow),
                "recovered runs differ ({timeout_us}us)"
            );

            // 다른 블록을 거치지 않고 바로 같은 블록을 다시 파싱해도 같다.
            let again = format!("{slow}// again\n");
            set_parse_timeout_for_test(std::time::Duration::from_micros(timeout_us));
            assert!(highlight_code_runs_cached("rust", &again, &theme).is_empty());
            set_parse_timeout_for_test(std::time::Duration::MAX);
            assert!(highlight_code_runs_cached("rust", &again, &theme).is_empty());
            let got = highlight_code_runs_cached("rust", &again, &theme).to_vec();
            assert!(
                got == fresh(&again),
                "same block retry differs ({timeout_us}us)"
            );
        }
    }

    #[test]
    fn highlight_cache_limits_timeout_retries_and_keeps_empty_results() {
        let key = |lang: &str| HighlightCacheKey {
            lang: lang.to_owned(),
            theme_sig: 0,
            code_hash: 0,
            code_len: 1,
        };
        let mut cache = HighlightCache::default();

        // 항상 시간을 넘기는 블록: 1만 프레임에서 간격이 1, 2, 4 .. 256으로 늘어 재파싱은 50번 미만이다.
        let mut attempts = 0;
        for _ in 0..10_000 {
            let runs = cache.get_or_compute(key("slow"), "x", || {
                attempts += 1;
                None
            });
            assert!(runs.is_empty());
        }
        assert!((9..50).contains(&attempts), "attempts={attempts}");

        // 그 뒤에도 영구 실패가 아니라 상한 간격 안에 회복하고, 회복한 결과는 다시 계산하지 않는다.
        let style = HighlightStyle::default();
        let recovered = (0..=MAX_HIGHLIGHT_RETRY_LOOKUPS).any(|_| {
            !cache
                .get_or_compute(key("slow"), "x", || Some(vec![(0..1, style)]))
                .is_empty()
        });
        assert!(recovered);
        let runs = cache.get_or_compute(key("slow"), "x", || unreachable!("cached"));
        assert_eq!(runs.len(), 1);

        // 정상적인 빈 결과는 한 번만 계산한다.
        cache.get_or_compute(key("plain"), "x", || Some(Vec::new()));
        let runs = cache.get_or_compute(key("plain"), "x", || unreachable!("cached"));
        assert!(runs.is_empty());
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
        let runs = highlight_code_runs("rust", &mixed_rust, &theme);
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
}
