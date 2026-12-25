//! 내장 경량 문법 하이라이터(HTML·CSS·JavaScript/TypeScript·TOML·YAML·Bash·SQL·Diff).
//!
//! `gpui-component`가 기본 탑재한 `rust`·`json` 외에 외부 tree-sitter C 문법 크레이트 의존성 없이
//! 파일 에디터에서 바로 문법 색상과 코드 접기(folding)를 제공한다.

use std::ops::Range;
use std::rc::Rc;

use gpui::{Context, HighlightStyle, SharedString, Window};
use gpui_component::input::{
    EditorState, FoldRange, HighlightStyleResolver, InputEdit, InputHighlighter,
    InputHighlighterFactory, Rope, RopeExt as _,
};

/// Files larger than 128 KiB use windowed incremental re-tokenization on edits instead of
/// copying and re-scanning the full rope synchronously on every keystroke.
const LARGE_FILE_INCREMENTAL_BYTES: usize = 128 * 1024;
/// Lines of context above and below an edit re-tokenized during incremental updates.
const INCREMENTAL_CONTEXT_LINES: usize = 64;

/// 파일 에디터(`EditorState`)에 경량 문법 하이라이터 팩토리를 설치한다.
/// 지원하는 언어(`html`, `css`, `javascript`, `typescript`, `tsx`, `toml`, `yaml`, `bash`, `sql`, `diff`, `python`, `go`, `c`, `cpp`, `java`, `swift`, `kotlin`)는
/// 내장 토크나이저를 쓰고, 그 외(`rust`, `json` 등)는 `gpui-component` 기본 하이라이터를 그대로 유지한다.
pub fn install(state: &mut EditorState, language: &str, cx: &mut Context<EditorState>) {
    if supports(language) {
        state.set_highlighter_factory(factory(), cx);
    }
}

/// 경량 문법 하이라이터를 지원하는 언어인가.
#[must_use]
pub fn supports(language: &str) -> bool {
    Lang::parse(language).is_some()
}

/// HTML 문서 본문에서 `<title>...</title>` 텍스트를 추출한다.
#[must_use]
pub fn html_title(src: &str) -> Option<String> {
    let bytes = src.as_bytes();
    let open = find_ascii_case_insensitive(bytes, b"<title", 0)?;
    let after_name = open + b"<title".len();
    if bytes
        .get(after_name)
        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
    {
        return None;
    }
    let tag_close = bytes[after_name..].iter().position(|&b| b == b'>')? + after_name + 1;
    let close = find_ascii_case_insensitive(bytes, b"</title>", tag_close)?;
    let raw = src.get(tag_close..close)?.trim();
    if raw.is_empty() {
        return None;
    }
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        None
    } else {
        Some(collapsed.chars().take(160).collect())
    }
}

/// 지정한 언어로 소스를 토크나이즈한 `(바이트 범위, 하이라이트 종류)` 목록을 돌려준다.
#[must_use]
pub fn tokenize_for(language: &str, src: &str) -> Vec<(Range<usize>, &'static str)> {
    let Some(lang) = Lang::parse(language) else {
        return Vec::new();
    };
    tokenize(lang, src)
        .into_iter()
        .map(|span| (span.range, span.kind))
        .collect()
}

fn factory() -> InputHighlighterFactory {
    Rc::new(|language| {
        Lang::parse(language).map(|lang| {
            Box::new(BuiltinHighlighter {
                lang,
                name: SharedString::from(language.to_owned()),
                tokens: Vec::new(),
            }) as Box<dyn InputHighlighter>
        })
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lang {
    Html,
    Css,
    Js,
    Toml,
    Yaml,
    Bash,
    Sql,
    Diff,
    Python,
    Go,
    CFamily,
    Swift,
}

impl Lang {
    fn parse(name: &str) -> Option<Self> {
        match name {
            "html" | "htm" | "svg" | "xml" => Some(Self::Html),
            "css" | "scss" => Some(Self::Css),
            "javascript" | "js" | "jsx" | "mjs" | "cjs" | "typescript" | "ts" | "tsx" => {
                Some(Self::Js)
            }
            "toml" => Some(Self::Toml),
            "yaml" | "yml" => Some(Self::Yaml),
            "bash" | "sh" | "shell" | "zsh" => Some(Self::Bash),
            "sql" => Some(Self::Sql),
            "diff" | "patch" => Some(Self::Diff),
            "python" | "py" | "python3" => Some(Self::Python),
            "go" | "golang" => Some(Self::Go),
            "c" | "cpp" | "c++" | "cxx" | "cc" | "h" | "hpp" | "java" | "kotlin" | "kt" => {
                Some(Self::CFamily)
            }
            "swift" => Some(Self::Swift),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TokenSpan {
    range: Range<usize>,
    kind: &'static str,
}

struct BuiltinHighlighter {
    lang: Lang,
    name: SharedString,
    tokens: Vec<TokenSpan>,
}

impl BuiltinHighlighter {
    fn update_tokens(&mut self, edit: Option<InputEdit>, text: &Rope) {
        if let Some(edit) = edit
            && text.len() > LARGE_FILE_INCREMENTAL_BYTES
            && !self.tokens.is_empty()
            && self.try_incremental_update(edit, text)
        {
            return;
        }
        // Keep the full string only for the duration of tokenization so editor RSS stays halved.
        let src = text.to_string();
        self.tokens = tokenize_with_base(self.lang, &src, 0);
    }

    fn try_incremental_update(&mut self, edit: InputEdit, text: &Rope) -> bool {
        let total_lines = text.lines_len();
        if total_lines == 0 {
            self.tokens.clear();
            return true;
        }
        let delta = match (
            isize::try_from(edit.new_end_byte),
            isize::try_from(edit.old_end_byte),
        ) {
            (Ok(new_end), Ok(old_end)) => new_end.saturating_sub(old_end),
            _ => return false,
        };
        let start_row = edit
            .start_position
            .row
            .saturating_sub(INCREMENTAL_CONTEXT_LINES)
            .min(total_lines.saturating_sub(1));
        let end_row = edit
            .new_end_position
            .row
            .saturating_add(INCREMENTAL_CONTEXT_LINES)
            .min(total_lines.saturating_sub(1));
        let win_start = text.line_start_offset(start_row);
        let win_end = text
            .line_end_offset(end_row)
            .saturating_add(1)
            .min(text.len());
        if win_start > win_end || win_start > edit.start_byte || win_end < edit.new_end_byte {
            return false;
        }
        let Ok(old_win_end_signed) = isize::try_from(win_end).map(|e| e - delta) else {
            return false;
        };
        let Ok(old_win_end) = usize::try_from(old_win_end_signed) else {
            return false;
        };
        if old_win_end < edit.old_end_byte {
            return false;
        }
        // If either window edge cuts inside a previously multiline span, fall back to a full pass.
        if self.tokens.iter().any(|t| {
            (t.range.start < win_start && t.range.end > win_start)
                || (t.range.start < old_win_end && t.range.end > old_win_end)
        }) {
            return false;
        }
        let window_src = text.slice(win_start..win_end).to_string();
        if has_unbalanced_multiline_delimiter(self.lang, &window_src) {
            return false;
        }
        let replacement = tokenize_with_base(self.lang, &window_src, win_start);
        // If the last token runs straight to the window edge as a comment/string, a multiline
        // construct may have opened inside the edited window; fall back to full retokenization.
        if replacement.last().is_some_and(|t| {
            t.range.end == win_end && win_end < text.len() && matches!(t.kind, "comment" | "string")
        }) {
            return false;
        }

        let prefix_end = self.tokens.partition_point(|t| t.range.end <= win_start);
        let suffix_start = self.tokens.partition_point(|t| t.range.start < old_win_end);
        let suffix_len = self.tokens.len().saturating_sub(suffix_start);
        let mut next = Vec::with_capacity(prefix_end + replacement.len() + suffix_len);
        next.extend(self.tokens[..prefix_end].iter().cloned());
        next.extend(replacement);
        for token in &self.tokens[suffix_start..] {
            let Some(new_start) = shift_offset(token.range.start, delta) else {
                return false;
            };
            let Some(new_end) = shift_offset(token.range.end, delta) else {
                return false;
            };
            next.push(TokenSpan {
                range: new_start..new_end,
                kind: token.kind,
            });
        }
        self.tokens = next;
        true
    }
}

fn shift_offset(offset: usize, delta: isize) -> Option<usize> {
    let signed = isize::try_from(offset).ok()?;
    usize::try_from(signed.checked_add(delta)?).ok()
}

fn has_unbalanced_multiline_delimiter(lang: Lang, src: &str) -> bool {
    match lang {
        Lang::Html => src.matches("<!--").count() != src.matches("-->").count(),
        Lang::Css | Lang::Js | Lang::Go | Lang::CFamily | Lang::Swift => {
            src.matches("/*").count() != src.matches("*/").count()
                || (matches!(lang, Lang::Js | Lang::Go)
                    && src.bytes().filter(|&b| b == b'`').count() % 2 == 1)
        }
        Lang::Python => {
            src.matches("\"\"\"").count() % 2 == 1 || src.matches("'''").count() % 2 == 1
        }
        Lang::Sql => src.matches("/*").count() != src.matches("*/").count(),
        Lang::Toml | Lang::Yaml | Lang::Bash | Lang::Diff => false,
    }
}

impl InputHighlighter for BuiltinHighlighter {
    fn language(&self) -> SharedString {
        self.name.clone()
    }

    fn update(
        &mut self,
        edit: Option<InputEdit>,
        text: &Rope,
        _folding: bool,
        _window: &mut Window,
        _cx: &mut Context<EditorState>,
    ) {
        self.update_tokens(edit, text);
    }

    fn styles(
        &self,
        range: &Range<usize>,
        resolver: &dyn HighlightStyleResolver,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        if range.is_empty() {
            return Vec::new();
        }
        let start_idx = self.tokens.partition_point(|t| t.range.end <= range.start);
        let mut out = Vec::new();
        let mut cursor = range.start;
        for token in self.tokens.get(start_idx..).unwrap_or_default() {
            if token.range.start >= range.end {
                break;
            }
            let s = token.range.start.max(range.start);
            let e = token.range.end.min(range.end);
            if s > cursor {
                out.push((cursor..s, HighlightStyle::default()));
            }
            if s < e {
                let style = resolver.style(token.kind).unwrap_or_default();
                out.push((s..e, style));
                cursor = e;
            }
        }
        if cursor < range.end {
            out.push((cursor..range.end, HighlightStyle::default()));
        }
        out
    }

    fn fold_ranges(&self, _text: &Rope) -> Vec<FoldRange> {
        Vec::new()
    }
}

fn tokenize(lang: Lang, src: &str) -> Vec<TokenSpan> {
    tokenize_with_base(lang, src, 0)
}

fn tokenize_with_base(lang: Lang, src: &str, base: usize) -> Vec<TokenSpan> {
    let mut out = Vec::new();
    match lang {
        Lang::Html => tokenize_html(src, base, &mut out),
        Lang::Css => tokenize_css(src, base, &mut out),
        Lang::Js => tokenize_js(src, base, &mut out),
        Lang::Toml => tokenize_toml(src, base, &mut out),
        Lang::Yaml => tokenize_yaml(src, base, &mut out),
        Lang::Bash => tokenize_bash(src, base, &mut out),
        Lang::Sql => tokenize_sql(src, base, &mut out),
        Lang::Diff => tokenize_diff(src, base, &mut out),
        Lang::Python => tokenize_python(src, base, &mut out),
        Lang::Go => tokenize_c_like(
            src,
            base,
            &mut out,
            &[
                "break",
                "case",
                "chan",
                "const",
                "continue",
                "default",
                "defer",
                "else",
                "fallthrough",
                "for",
                "func",
                "go",
                "goto",
                "if",
                "import",
                "interface",
                "map",
                "package",
                "range",
                "return",
                "select",
                "struct",
                "switch",
                "type",
                "var",
            ],
            &["true", "false", "nil", "iota"],
            false,
            true,
        ),
        Lang::CFamily => tokenize_c_like(
            src,
            base,
            &mut out,
            &[
                "auto",
                "break",
                "case",
                "catch",
                "class",
                "const",
                "constexpr",
                "continue",
                "default",
                "do",
                "else",
                "enum",
                "explicit",
                "extends",
                "final",
                "finally",
                "for",
                "fun",
                "if",
                "implements",
                "import",
                "in",
                "inline",
                "interface",
                "namespace",
                "new",
                "operator",
                "override",
                "package",
                "private",
                "protected",
                "public",
                "return",
                "sizeof",
                "static",
                "struct",
                "switch",
                "template",
                "throw",
                "throws",
                "try",
                "typedef",
                "typename",
                "using",
                "val",
                "var",
                "virtual",
                "void",
                "while",
            ],
            &["true", "false", "null", "nullptr", "this", "super", "NULL"],
            true,
            false,
        ),
        Lang::Swift => tokenize_c_like(
            src,
            base,
            &mut out,
            &[
                "actor",
                "as",
                "async",
                "await",
                "break",
                "case",
                "catch",
                "class",
                "continue",
                "default",
                "defer",
                "do",
                "else",
                "enum",
                "extension",
                "fallthrough",
                "for",
                "func",
                "guard",
                "if",
                "import",
                "in",
                "init",
                "inout",
                "internal",
                "is",
                "let",
                "mutating",
                "override",
                "private",
                "protocol",
                "public",
                "repeat",
                "return",
                "static",
                "struct",
                "switch",
                "throw",
                "throws",
                "try",
                "typealias",
                "var",
                "where",
                "while",
            ],
            &["true", "false", "nil", "self", "Self", "super"],
            true,
            false,
        ),
    }
    out
}

fn push(out: &mut Vec<TokenSpan>, base: usize, range: Range<usize>, kind: &'static str) {
    if range.start < range.end {
        out.push(TokenSpan {
            range: (base + range.start)..(base + range.end),
            kind,
        });
    }
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b == b'-'
}

fn find_ascii_case_insensitive(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from + needle.len() > haystack.len() {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|w| w.eq_ignore_ascii_case(needle))
        .map(|pos| from + pos)
}

fn tokenize_html(src: &str, base: usize, out: &mut Vec<TokenSpan>) {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        // HTML comment <!-- ... -->
        if bytes[i..].starts_with(b"<!--") {
            let end = src
                .get(i + 4..)
                .unwrap_or_default()
                .find("-->")
                .map_or(len, |pos| i + 4 + pos + 3);
            push(out, base, i..end, "comment");
            i = end;
            continue;
        }
        // DOCTYPE <!doctype ...>
        if bytes[i..].len() >= 9 && bytes[i..i + 9].eq_ignore_ascii_case(b"<!doctype") {
            let end = bytes[i..]
                .iter()
                .position(|&b| b == b'>')
                .map_or(len, |p| i + p + 1);
            push(out, base, i..end, "keyword");
            i = end;
            continue;
        }
        // Closing tag </tag>
        if bytes.get(i + 1) == Some(&b'/') {
            push(out, base, i..(i + 2), "punctuation.bracket");
            i += 2;
            let name_start = i;
            while i < len && (is_ident_continue(bytes[i]) || bytes[i] == b':') {
                i += 1;
            }
            push(out, base, name_start..i, "tag");
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if bytes.get(i) == Some(&b'>') {
                push(out, base, i..(i + 1), "punctuation.bracket");
                i += 1;
            }
            continue;
        }
        // Opening tag <tag ...>
        if bytes.get(i + 1).is_some_and(|&b| is_ident_start(b)) {
            push(out, base, i..(i + 1), "punctuation.bracket");
            i += 1;
            let name_start = i;
            while i < len && (is_ident_continue(bytes[i]) || bytes[i] == b':') {
                i += 1;
            }
            let tag_name = src.get(name_start..i).unwrap_or_default();
            push(out, base, name_start..i, "tag");

            // Attributes inside tag
            while i < len {
                while i < len && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if i >= len {
                    break;
                }
                if bytes[i..].starts_with(b"/>") {
                    push(out, base, i..(i + 2), "punctuation.bracket");
                    i += 2;
                    break;
                }
                if bytes[i] == b'>' {
                    push(out, base, i..(i + 1), "punctuation.bracket");
                    i += 1;
                    // Embedded <style> or <script>
                    if tag_name.eq_ignore_ascii_case("style") {
                        let close =
                            find_ascii_case_insensitive(bytes, b"</style", i).unwrap_or(len);
                        tokenize_css(src.get(i..close).unwrap_or_default(), base + i, out);
                        i = close;
                    } else if tag_name.eq_ignore_ascii_case("script") {
                        let close =
                            find_ascii_case_insensitive(bytes, b"</script", i).unwrap_or(len);
                        tokenize_js(src.get(i..close).unwrap_or_default(), base + i, out);
                        i = close;
                    }
                    break;
                }
                // Attribute name
                let attr_start = i;
                while i < len
                    && !bytes[i].is_ascii_whitespace()
                    && !matches!(bytes[i], b'=' | b'>' | b'/' | b'"' | b'\'')
                {
                    i += 1;
                }
                if i > attr_start {
                    push(out, base, attr_start..i, "attribute");
                } else {
                    i += 1;
                    continue;
                }
                while i < len && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if bytes.get(i) == Some(&b'=') {
                    push(out, base, i..(i + 1), "operator");
                    i += 1;
                    while i < len && bytes[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    if let Some(&quote @ (b'"' | b'\'')) = bytes.get(i) {
                        let val_start = i;
                        i += 1;
                        while i < len && bytes[i] != quote {
                            i += 1;
                        }
                        if i < len {
                            i += 1;
                        }
                        push(out, base, val_start..i, "string");
                    } else {
                        let val_start = i;
                        while i < len
                            && !bytes[i].is_ascii_whitespace()
                            && !matches!(bytes[i], b'>' | b'/')
                        {
                            i += 1;
                        }
                        push(out, base, val_start..i, "string");
                    }
                }
            }
            continue;
        }
        i += 1;
    }
}

fn tokenize_css(src: &str, base: usize, out: &mut Vec<TokenSpan>) {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut brace_depth: usize = 0;
    let mut after_colon = false;

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Block comment /* ... */
        if bytes[i..].starts_with(b"/*") {
            let end = src
                .get(i + 2..)
                .unwrap_or_default()
                .find("*/")
                .map_or(len, |pos| i + 2 + pos + 2);
            push(out, base, i..end, "comment");
            i = end;
            continue;
        }
        // Quoted string
        if b == b'"' || b == b'\'' {
            let end = scan_quoted(bytes, i);
            push(out, base, i..end, "string");
            i = end;
            continue;
        }
        if b == b'{' {
            brace_depth += 1;
            after_colon = false;
            push(out, base, i..(i + 1), "punctuation.bracket");
            i += 1;
            continue;
        }
        if b == b'}' {
            brace_depth = brace_depth.saturating_sub(1);
            after_colon = false;
            push(out, base, i..(i + 1), "punctuation.bracket");
            i += 1;
            continue;
        }
        if b == b';' {
            after_colon = false;
            push(out, base, i..(i + 1), "punctuation.delimiter");
            i += 1;
            continue;
        }
        if b == b':' && brace_depth > 0 && !after_colon {
            after_colon = true;
            push(out, base, i..(i + 1), "punctuation.delimiter");
            i += 1;
            continue;
        }
        // At-rule (@media, @keyframes, @import)
        if b == b'@' {
            let start = i;
            i += 1;
            while i < len && is_ident_continue(bytes[i]) {
                i += 1;
            }
            push(out, base, start..i, "keyword");
            continue;
        }
        // Hex color or ID selector
        if b == b'#' {
            let start = i;
            i += 1;
            while i < len && is_ident_continue(bytes[i]) {
                i += 1;
            }
            push(
                out,
                base,
                start..i,
                if after_colon { "constant" } else { "type" },
            );
            continue;
        }
        // Numbers & units (e.g. 16px, 1.5rem, 100%)
        if b.is_ascii_digit() || (b == b'.' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)) {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'.' | b'%')) {
                i += 1;
            }
            push(out, base, start..i, "number");
            continue;
        }
        // Custom property `--var` or property/selector identifier
        if is_ident_start(b) || b == b'-' || b == b'.' {
            let start = i;
            i += 1;
            while i < len && is_ident_continue(bytes[i]) {
                i += 1;
            }
            let word = src.get(start..i).unwrap_or_default();
            if word.starts_with("--") {
                push(out, base, start..i, "variable");
            } else if bytes.get(i) == Some(&b'(') {
                push(out, base, start..i, "function");
            } else if brace_depth > 0 && !after_colon {
                push(out, base, start..i, "property");
            } else if brace_depth == 0 {
                push(
                    out,
                    base,
                    start..i,
                    if word.starts_with('.') { "type" } else { "tag" },
                );
            } else if matches!(
                word,
                "important"
                    | "none"
                    | "auto"
                    | "inherit"
                    | "initial"
                    | "unset"
                    | "solid"
                    | "flex"
                    | "grid"
                    | "block"
                    | "inline"
                    | "inline-block"
                    | "relative"
                    | "absolute"
                    | "fixed"
                    | "sticky"
                    | "hidden"
                    | "scroll"
                    | "pointer"
                    | "center"
                    | "transparent"
            ) {
                push(out, base, start..i, "constant");
            }
            continue;
        }
        if matches!(b, b'(' | b')' | b'[' | b']') {
            push(out, base, i..(i + 1), "punctuation.bracket");
        }
        i += 1;
    }
}

fn tokenize_js(src: &str, base: usize, out: &mut Vec<TokenSpan>) {
    const KEYWORDS: &[&str] = &[
        "async",
        "await",
        "break",
        "case",
        "catch",
        "class",
        "const",
        "continue",
        "debugger",
        "default",
        "delete",
        "do",
        "else",
        "export",
        "extends",
        "finally",
        "for",
        "from",
        "function",
        "if",
        "import",
        "in",
        "instanceof",
        "interface",
        "let",
        "new",
        "of",
        "return",
        "static",
        "switch",
        "throw",
        "try",
        "type",
        "typeof",
        "var",
        "void",
        "while",
        "yield",
        "as",
        "implements",
        "enum",
        "public",
        "private",
        "protected",
        "readonly",
    ];
    const CONSTANTS: &[&str] = &[
        "true",
        "false",
        "null",
        "undefined",
        "NaN",
        "Infinity",
        "this",
        "super",
    ];

    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if bytes[i..].starts_with(b"//") {
            let end = bytes[i..]
                .iter()
                .position(|&c| c == b'\n')
                .map_or(len, |p| i + p);
            push(out, base, i..end, "comment");
            i = end;
            continue;
        }
        if bytes[i..].starts_with(b"/*") {
            let end = src
                .get(i + 2..)
                .unwrap_or_default()
                .find("*/")
                .map_or(len, |pos| i + 2 + pos + 2);
            push(out, base, i..end, "comment");
            i = end;
            continue;
        }
        if matches!(b, b'"' | b'\'' | b'`') {
            let end = scan_quoted(bytes, i);
            push(out, base, i..end, "string");
            i = end;
            continue;
        }
        if b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'.' | b'_')) {
                i += 1;
            }
            push(out, base, start..i, "number");
            continue;
        }
        if is_ident_start(b) {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'$')) {
                i += 1;
            }
            let word = src.get(start..i).unwrap_or_default();
            let kind = if KEYWORDS.contains(&word) {
                Some("keyword")
            } else if CONSTANTS.contains(&word) {
                Some("constant")
            } else if bytes.get(i) == Some(&b'(') {
                Some("function")
            } else if word.as_bytes().first().is_some_and(u8::is_ascii_uppercase) {
                Some("type")
            } else {
                None
            };
            if let Some(kind) = kind {
                push(out, base, start..i, kind);
            }
            continue;
        }
        if matches!(b, b'{' | b'}' | b'(' | b')' | b'[' | b']') {
            push(out, base, i..(i + 1), "punctuation.bracket");
        } else if matches!(
            b,
            b'=' | b'+' | b'-' | b'*' | b'!' | b'<' | b'>' | b'&' | b'|' | b'?'
        ) {
            push(out, base, i..(i + 1), "operator");
        }
        i += 1;
    }
}

fn tokenize_toml(src: &str, base: usize, out: &mut Vec<TokenSpan>) {
    let mut offset = 0;
    for line in src.split_inclusive('\n') {
        let bytes = line.as_bytes();
        let trimmed = line.trim_start();
        let lead = line.len() - trimmed.len();
        if trimmed.starts_with('#') {
            push(out, base + offset, lead..line.len(), "comment");
            offset += line.len();
            continue;
        }
        if trimmed.starts_with('[') {
            let end = trimmed.find('#').unwrap_or(trimmed.len());
            push(out, base + offset, lead..(lead + end), "type");
            if end < trimmed.len() {
                push(out, base + offset, (lead + end)..line.len(), "comment");
            }
            offset += line.len();
            continue;
        }
        let mut i = lead;
        if let Some(eq_rel) = bytes[lead..].iter().position(|&b| b == b'=') {
            let eq = lead + eq_rel;
            push(out, base + offset, lead..eq, "property");
            push(out, base + offset, eq..(eq + 1), "operator");
            i = eq + 1;
        }
        while i < bytes.len() {
            let b = bytes[i];
            if b == b'#' {
                push(out, base + offset, i..bytes.len(), "comment");
                break;
            }
            if b == b'"' || b == b'\'' {
                let end = scan_quoted(bytes, i);
                push(out, base + offset, i..end, "string");
                i = end;
                continue;
            }
            if b.is_ascii_digit() {
                let start = i;
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric()
                        || matches!(bytes[i], b'.' | b'_' | b'-' | b':'))
                {
                    i += 1;
                }
                push(out, base + offset, start..i, "number");
                continue;
            }
            if is_ident_start(b) {
                let start = i;
                while i < bytes.len() && is_ident_continue(bytes[i]) {
                    i += 1;
                }
                if matches!(line.get(start..i).unwrap_or_default(), "true" | "false") {
                    push(out, base + offset, start..i, "boolean");
                }
                continue;
            }
            i += 1;
        }
        offset += line.len();
    }
}

fn tokenize_yaml(src: &str, base: usize, out: &mut Vec<TokenSpan>) {
    let mut offset = 0;
    for line in src.split_inclusive('\n') {
        let bytes = line.as_bytes();
        let trimmed = line.trim_start();
        let lead = line.len() - trimmed.len();
        if trimmed.starts_with('#') {
            push(out, base + offset, lead..line.len(), "comment");
            offset += line.len();
            continue;
        }
        let mut i = lead;
        if trimmed.starts_with("- ") {
            push(
                out,
                base + offset,
                lead..(lead + 1),
                "punctuation.list_marker",
            );
            i += 2;
        }
        if let Some(colon_rel) = line.get(i..).unwrap_or_default().find(':') {
            let colon = i + colon_rel;
            if bytes.get(colon + 1).is_none_or(u8::is_ascii_whitespace) {
                push(out, base + offset, i..colon, "property");
                push(
                    out,
                    base + offset,
                    colon..(colon + 1),
                    "punctuation.delimiter",
                );
                i = colon + 1;
            }
        }
        while i < bytes.len() {
            let b = bytes[i];
            if b == b'#'
                && bytes
                    .get(i.saturating_sub(1))
                    .is_some_and(u8::is_ascii_whitespace)
            {
                push(out, base + offset, i..bytes.len(), "comment");
                break;
            }
            if b == b'"' || b == b'\'' {
                let end = scan_quoted(bytes, i);
                push(out, base + offset, i..end, "string");
                i = end;
                continue;
            }
            if b.is_ascii_digit() {
                let start = i;
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'.' | b'-'))
                {
                    i += 1;
                }
                push(out, base + offset, start..i, "number");
                continue;
            }
            if is_ident_start(b) {
                let start = i;
                while i < bytes.len() && is_ident_continue(bytes[i]) {
                    i += 1;
                }
                if matches!(
                    line.get(start..i).unwrap_or_default(),
                    "true" | "false" | "null" | "yes" | "no"
                ) {
                    push(out, base + offset, start..i, "boolean");
                }
                continue;
            }
            i += 1;
        }
        offset += line.len();
    }
}

fn tokenize_bash(src: &str, base: usize, out: &mut Vec<TokenSpan>) {
    const KEYWORDS: &[&str] = &[
        "if", "then", "else", "elif", "fi", "for", "in", "do", "done", "while", "until", "case",
        "esac", "function", "return", "exit", "local", "export", "readonly", "set", "unset",
    ];
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len {
        let b = bytes[i];
        if b == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            let end = bytes[i..]
                .iter()
                .position(|&c| c == b'\n')
                .map_or(len, |p| i + p);
            push(out, base, i..end, "comment");
            i = end;
            continue;
        }
        if b == b'"' || b == b'\'' {
            let end = scan_quoted(bytes, i);
            push(out, base, i..end, "string");
            i = end;
            continue;
        }
        if b == b'$' {
            let start = i;
            i += 1;
            if bytes.get(i) == Some(&b'{') {
                while i < len && bytes[i] != b'}' {
                    i += 1;
                }
                if i < len {
                    i += 1;
                }
            } else {
                while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
            }
            push(out, base, start..i, "variable");
            continue;
        }
        if is_ident_start(b) {
            let start = i;
            while i < len && is_ident_continue(bytes[i]) {
                i += 1;
            }
            if KEYWORDS.contains(&src.get(start..i).unwrap_or_default()) {
                push(out, base, start..i, "keyword");
            }
            continue;
        }
        i += 1;
    }
}

fn tokenize_sql(src: &str, base: usize, out: &mut Vec<TokenSpan>) {
    const KEYWORDS: &[&str] = &[
        "SELECT",
        "FROM",
        "WHERE",
        "INSERT",
        "INTO",
        "VALUES",
        "UPDATE",
        "SET",
        "DELETE",
        "CREATE",
        "TABLE",
        "INDEX",
        "DROP",
        "ALTER",
        "ADD",
        "PRIMARY",
        "KEY",
        "FOREIGN",
        "REFERENCES",
        "JOIN",
        "LEFT",
        "RIGHT",
        "INNER",
        "OUTER",
        "ON",
        "AS",
        "AND",
        "OR",
        "NOT",
        "NULL",
        "IS",
        "IN",
        "EXISTS",
        "ORDER",
        "BY",
        "GROUP",
        "HAVING",
        "LIMIT",
        "OFFSET",
        "DISTINCT",
        "UNION",
        "ALL",
        "CASE",
        "WHEN",
        "THEN",
        "ELSE",
        "END",
        "BEGIN",
        "COMMIT",
        "ROLLBACK",
        "PRAGMA",
    ];
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len {
        let b = bytes[i];
        if bytes[i..].starts_with(b"--") {
            let end = bytes[i..]
                .iter()
                .position(|&c| c == b'\n')
                .map_or(len, |p| i + p);
            push(out, base, i..end, "comment");
            i = end;
            continue;
        }
        if b == b'\'' || b == b'"' {
            let end = scan_quoted(bytes, i);
            push(out, base, i..end, "string");
            i = end;
            continue;
        }
        if b.is_ascii_digit() {
            let start = i;
            while i < len && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            push(out, base, start..i, "number");
            continue;
        }
        if is_ident_start(b) {
            let start = i;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = src.get(start..i).unwrap_or_default();
            if KEYWORDS.iter().any(|k| k.eq_ignore_ascii_case(word)) {
                push(out, base, start..i, "keyword");
            }
            continue;
        }
        i += 1;
    }
}

fn tokenize_diff(src: &str, base: usize, out: &mut Vec<TokenSpan>) {
    let mut offset = 0;
    for line in src.split_inclusive('\n') {
        let kind = if line.starts_with("@@") {
            Some("keyword")
        } else if line.starts_with("+++") || line.starts_with("---") {
            Some("title")
        } else if line.starts_with('+') {
            Some("string")
        } else if line.starts_with('-') {
            Some("constant")
        } else {
            None
        };
        if let Some(kind) = kind {
            push(out, base + offset, 0..line.len(), kind);
        }
        offset += line.len();
    }
}

fn tokenize_python(src: &str, base: usize, out: &mut Vec<TokenSpan>) {
    const KEYWORDS: &[&str] = &[
        "and", "as", "assert", "async", "await", "break", "case", "class", "continue", "def",
        "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import", "in",
        "is", "lambda", "match", "nonlocal", "not", "or", "pass", "raise", "return", "try",
        "while", "with", "yield",
    ];
    const CONSTANTS: &[&str] = &["True", "False", "None", "self", "cls"];
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'#' {
            let end = bytes[i..]
                .iter()
                .position(|&c| c == b'\n')
                .map_or(len, |p| i + p);
            push(out, base, i..end, "comment");
            i = end;
            continue;
        }
        if bytes[i..].starts_with(b"\"\"\"") || bytes[i..].starts_with(b"'''") {
            let delim = &bytes[i..i + 3];
            let mut j = i + 3;
            while j + 3 <= len {
                if bytes[j] == b'\\' {
                    j = (j + 2).min(len);
                    continue;
                }
                if &bytes[j..j + 3] == delim {
                    j += 3;
                    break;
                }
                j += 1;
            }
            if j + 3 > len && (j == len || &bytes[j.saturating_sub(3)..j] != delim) {
                j = len;
            }
            push(out, base, i..j, "string");
            i = j;
            continue;
        }
        if b == b'"' || b == b'\'' {
            let end = scan_quoted(bytes, i);
            push(out, base, i..end, "string");
            i = end;
            continue;
        }
        if b == b'@' {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'.')) {
                i += 1;
            }
            push(out, base, start..i, "attribute");
            continue;
        }
        if b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'.' | b'_')) {
                i += 1;
            }
            push(out, base, start..i, "number");
            continue;
        }
        if is_ident_start(b) {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = src.get(start..i).unwrap_or_default();
            let kind = if KEYWORDS.contains(&word) {
                Some("keyword")
            } else if CONSTANTS.contains(&word) {
                Some("constant")
            } else if bytes.get(i) == Some(&b'(') {
                Some("function")
            } else if word.as_bytes().first().is_some_and(u8::is_ascii_uppercase) {
                Some("type")
            } else {
                None
            };
            if let Some(kind) = kind {
                push(out, base, start..i, kind);
            }
            continue;
        }
        if matches!(b, b'{' | b'}' | b'(' | b')' | b'[' | b']') {
            push(out, base, i..(i + 1), "punctuation.bracket");
        } else if matches!(
            b,
            b'=' | b'+' | b'-' | b'*' | b'/' | b'!' | b'<' | b'>' | b':' | b'%'
        ) {
            push(out, base, i..(i + 1), "operator");
        }
        i += 1;
    }
}

fn tokenize_c_like(
    src: &str,
    base: usize,
    out: &mut Vec<TokenSpan>,
    keywords: &[&str],
    constants: &[&str],
    has_preproc: bool,
    has_backtick: bool,
) {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if bytes[i..].starts_with(b"//") {
            let end = bytes[i..]
                .iter()
                .position(|&c| c == b'\n')
                .map_or(len, |p| i + p);
            push(out, base, i..end, "comment");
            i = end;
            continue;
        }
        if bytes[i..].starts_with(b"/*") {
            let end = src
                .get(i + 2..)
                .unwrap_or_default()
                .find("*/")
                .map_or(len, |pos| i + 2 + pos + 2);
            push(out, base, i..end, "comment");
            i = end;
            continue;
        }
        if has_preproc && b == b'#' && (i == 0 || bytes[i - 1] == b'\n') {
            let end = bytes[i..]
                .iter()
                .position(|&c| c == b'\n')
                .map_or(len, |p| i + p);
            push(out, base, i..end, "preproc");
            i = end;
            continue;
        }
        if b == b'"' || b == b'\'' || (has_backtick && b == b'`') {
            let end = scan_quoted(bytes, i);
            push(out, base, i..end, "string");
            i = end;
            continue;
        }
        if b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'.' | b'_')) {
                i += 1;
            }
            push(out, base, start..i, "number");
            continue;
        }
        if is_ident_start(b) {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = src.get(start..i).unwrap_or_default();
            let kind = if keywords.contains(&word) {
                Some("keyword")
            } else if constants.contains(&word) {
                Some("constant")
            } else if bytes.get(i) == Some(&b'(') {
                Some("function")
            } else if word.as_bytes().first().is_some_and(u8::is_ascii_uppercase) {
                Some("type")
            } else {
                None
            };
            if let Some(kind) = kind {
                push(out, base, start..i, kind);
            }
            continue;
        }
        if matches!(b, b'{' | b'}' | b'(' | b')' | b'[' | b']') {
            push(out, base, i..(i + 1), "punctuation.bracket");
        } else if matches!(
            b,
            b'=' | b'+' | b'-' | b'*' | b'/' | b'!' | b'<' | b'>' | b'&' | b'|' | b':' | b'?'
        ) {
            push(out, base, i..(i + 1), "operator");
        }
        i += 1;
    }
}

fn scan_quoted(bytes: &[u8], start: usize) -> usize {
    let quote = bytes[start];
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i] == quote {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_component::input::Point;

    #[test]
    fn large_file_incremental_retokenize_matches_full_and_avoids_retained_text() {
        use std::fmt::Write as _;

        // BuiltinHighlighter must not permanently retain a full copy of the file String.
        assert!(
            std::mem::size_of::<BuiltinHighlighter>() <= 64,
            "BuiltinHighlighter should not retain a duplicate text String; size={}",
            std::mem::size_of::<BuiltinHighlighter>()
        );

        let mut source = String::with_capacity(200 * 1024);
        for line in 0..5_000 {
            writeln!(
                source,
                "export function compute_{line}(value) {{ const x = value + {line}; return x; }}"
            )
            .unwrap();
        }
        assert!(source.len() > LARGE_FILE_INCREMENTAL_BYTES);

        let mut rope = Rope::from(source.as_str());
        let mut hl = BuiltinHighlighter {
            lang: Lang::Js,
            name: SharedString::from("js"),
            tokens: Vec::new(),
        };
        hl.update_tokens(None, &rope);
        assert_eq!(hl.tokens, tokenize(Lang::Js, &source));

        // Benchmark 20 single-char edits in the middle of the 5,000-line file:
        // incremental windowed re-tokenization vs full-file synchronous re-tokenization.
        let mid_row = 2_500;
        let mut full_total = std::time::Duration::ZERO;
        let mut inc_total = std::time::Duration::ZERO;
        for step in 0..20 {
            let start_byte = rope.line_start_offset(mid_row) + 16;
            let inserted = if step % 2 == 0 { "a" } else { "9" };
            rope.replace(start_byte..start_byte, inserted);
            let edit = InputEdit {
                start_byte,
                old_end_byte: start_byte,
                new_end_byte: start_byte + inserted.len(),
                start_position: Point::new(mid_row, 16),
                old_end_position: Point::new(mid_row, 16),
                new_end_position: Point::new(mid_row, 16 + inserted.len()),
            };

            let t_inc = std::time::Instant::now();
            hl.update_tokens(Some(edit), &rope);
            inc_total += t_inc.elapsed();

            let t_full = std::time::Instant::now();
            let full_tokens = tokenize(Lang::Js, &rope.to_string());
            full_total += t_full.elapsed();

            assert_eq!(
                hl.tokens, full_tokens,
                "incremental tokens must match full retokenization on edit step {step}"
            );
        }
        eprintln!(
            "[bench syntax 5000-line JS x20 edits] full={:?} incremental={:?} speedup={:.2}x",
            full_total,
            inc_total,
            full_total.as_secs_f64() / inc_total.as_secs_f64().max(1e-9)
        );
        assert!(
            inc_total < full_total,
            "incremental update ({inc_total:?}) should beat full retokenize ({full_total:?}) on >128 KiB files"
        );
    }
}
