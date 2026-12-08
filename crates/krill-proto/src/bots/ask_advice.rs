// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! Linter for `NeedsYou` bot item asks (`bot-item-ask-advice`).
//!
//! Checks a bot's owner-facing question(s) and optional context comment against five rules in
//! strict priority order and returns at most one actionable tip so the bot can rewrite a
//! hard-to-skim ask into a clean quick-reply decision.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use super::types::BotItemDecision;

const SCAN_LIMIT: usize = 8_000;
const QUESTION_LIMIT: usize = 140;
const LEAD_LIMIT: usize = 300;
const CONTEXT_LIMIT: usize = 300;
const CONTEXT_LINES: usize = 5;
const PIECE_LIMIT: usize = 200;

/// Machine-readable code for the highest-priority issue found in a `NeedsYou` ask.
///
/// Ordered from highest priority to lowest priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AskAdviceCode {
    ProseChoices,
    NoQuestion,
    LongQuestion,
    LongContext,
    Jargon,
}

impl AskAdviceCode {
    /// Canonical `snake_case` identifier matching Orca's `bot-item-ask-advice`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ProseChoices => "prose_choices",
            Self::NoQuestion => "no_question",
            Self::LongQuestion => "long_question",
            Self::LongContext => "long_context",
            Self::Jargon => "jargon",
        }
    }

    /// Actionable tip body for this advice code.
    #[must_use]
    pub const fn tip_body(self) -> &'static str {
        match self {
            Self::ProseChoices => {
                "Give the choices as --option values after --ask, so they show as quick replies."
            }
            Self::NoQuestion => "Lead with the question itself, ending in a question mark.",
            Self::LongQuestion => {
                "Keep the question to one line under 140 characters; put the why in --comment."
            }
            Self::LongContext => {
                "Keep --comment short or link to details; longer context fits in the same call with --comment-file instead."
            }
            Self::Jargon => "Say in plain words what each hash or ID is, or link it instead.",
        }
    }

    /// Full formatted tip sentence matching Orca's `Posted. Tip: ... Set Needs you again if you rewrite it.`
    #[must_use]
    pub fn full_tip(self) -> String {
        format!(
            "Posted. Tip: {} Set Needs you again if you rewrite it.",
            self.tip_body()
        )
    }
}

/// Priority-ordered advice codes (highest first).
const ORDER: [AskAdviceCode; 5] = [
    AskAdviceCode::ProseChoices,
    AskAdviceCode::NoQuestion,
    AskAdviceCode::LongQuestion,
    AskAdviceCode::LongContext,
    AskAdviceCode::Jargon,
];

/// Single highest-priority tip returned when a bot's `NeedsYou` ask triggers lint advice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskAdvice {
    pub code: AskAdviceCode,
    pub tip: String,
}

impl AskAdvice {
    /// Builds an [`AskAdvice`] for `code` with its canonical formatted tip.
    #[must_use]
    pub fn from_code(code: AskAdviceCode) -> Self {
        Self {
            code,
            tip: code.full_tip(),
        }
    }
}

/// Evaluates a `NeedsYou` item write and returns the highest-priority single [`AskAdvice`],
/// or `None` when the ask reads cleanly.
///
/// When `decisions` is non-empty, `comment` is treated as optional supporting context;
/// when `decisions` is empty, `comment` is linted as a prose-only `NeedsYou` ask.
#[must_use]
pub fn bot_item_ask_advice(
    comment: Option<&str>,
    decisions: &[BotItemDecision],
) -> Option<AskAdvice> {
    let codes = collect_ask_advice_codes(comment, decisions);
    codes.first().copied().map(AskAdvice::from_code)
}

/// Like [`bot_item_ask_advice`], but drops `excluded` (for example `LongContext` when the CLI
/// loaded context from a file rather than inline `--comment`), letting the next-highest code
/// surface if any remains.
#[must_use]
pub fn bot_item_ask_advice_without(
    comment: Option<&str>,
    decisions: &[BotItemDecision],
    excluded: AskAdviceCode,
) -> Option<AskAdvice> {
    let codes = collect_ask_advice_codes(comment, decisions);
    codes
        .into_iter()
        .find(|&code| code != excluded)
        .map(AskAdvice::from_code)
}

fn collect_ask_advice_codes(
    comment: Option<&str>,
    decisions: &[BotItemDecision],
) -> Vec<AskAdviceCode> {
    let mut found = [false; 5];
    let mut mark = |code: AskAdviceCode| match code {
        AskAdviceCode::ProseChoices => found[0] = true,
        AskAdviceCode::NoQuestion => found[1] = true,
        AskAdviceCode::LongQuestion => found[2] = true,
        AskAdviceCode::LongContext => found[3] = true,
        AskAdviceCode::Jargon => found[4] = true,
    };

    let words = if decisions.is_empty() {
        let text = comment.unwrap_or("");
        let words = prose(text);
        if has_prose_choices(&words) {
            mark(AskAdviceCode::ProseChoices);
        }
        if !has_question_mark(&words) {
            mark(AskAdviceCode::NoQuestion);
        }
        if lead_length(slice_chars(text, SCAN_LIMIT)) > LEAD_LIMIT {
            mark(AskAdviceCode::LongQuestion);
        }
        words
    } else {
        let context = comment.unwrap_or("").trim();
        let prompts: Vec<&str> = decisions.iter().map(|d| d.question.as_str()).collect();

        // A question mark inside a URL or code is not the question's own.
        if prompts.iter().any(|p| !has_question_mark(&prose(p))) {
            mark(AskAdviceCode::NoQuestion);
        }
        if prompts
            .iter()
            .any(|p| p.chars().count() > QUESTION_LIMIT || p.trim().contains('\n'))
        {
            mark(AskAdviceCode::LongQuestion);
        }

        let non_empty_lines = context.lines().filter(|l| !l.trim().is_empty()).count();
        if context.chars().count() > CONTEXT_LIMIT || non_empty_lines > CONTEXT_LINES {
            mark(AskAdviceCode::LongContext);
        }

        // Each field is masked on its own so backticks never pair across two fields.
        let mut written: Vec<String> = Vec::with_capacity(prompts.len().saturating_add(1));
        written.push(prose(context));
        for p in &prompts {
            written.push(prose(p));
        }

        // Choices spelled out in prose instead of quick-reply options; once every question has
        // options, choices named in the context refer to those buttons.
        let bare: Vec<&BotItemDecision> =
            decisions.iter().filter(|d| d.options.is_empty()).collect();
        if !bare.is_empty() {
            let mut bare_parts: Vec<String> = Vec::with_capacity(bare.len().saturating_add(1));
            bare_parts.push(prose(context));
            for d in &bare {
                bare_parts.push(prose(&d.question));
            }
            if has_prose_choices(&bare_parts.join("\n")) {
                mark(AskAdviceCode::ProseChoices);
            }
        }

        for d in decisions {
            for opt in &d.options {
                written.push(prose(opt));
            }
        }
        written.join("\n")
    };

    if has_jargon(&words) {
        mark(AskAdviceCode::Jargon);
    }

    ORDER
        .into_iter()
        .enumerate()
        .filter_map(|(i, code)| found.get(i).copied().filter(|&v| v).map(|_| code))
        .collect()
}

fn slice_chars(text: &str, max_chars: usize) -> &str {
    match text.char_indices().nth(max_chars) {
        Some((idx, _)) => text.get(..idx).unwrap_or(text),
        None => text,
    }
}

fn has_question_mark(text: &str) -> bool {
    text.chars()
        .any(|c| matches!(c, '?' | '\u{ff1f}' | '\u{061f}'))
}

fn has_prose_choices(words: &str) -> bool {
    static PATTERNS: LazyLock<[Option<Regex>; 11]> = LazyLock::new(|| {
        [
            Regex::new(r#"(?i)\b(?:reply|answer|say)\s+(?:with\s+)?(?:e\.g\.\s*)?[*"\u{201c}'`]"#)
                .ok(),
            Regex::new(r"(?i)\b(?:pick(?: one)?|choose|options?)\s*:").ok(),
            Regex::new(r"\(\s*[a-dA-D1-4]\s*\)\s").ok(),
            Regex::new(r"(?m)(?:^|\s)[A-D]\)\s").ok(),
            Regex::new(r"\bOption [A-D1-4]\b").ok(),
            Regex::new(r"\b[A-D]/[A-D]\b").ok(),
            Regex::new(r"(?i)\(recommended\)|,\s*recommended\)").ok(),
            // Korean recommendation marker: "(추천)", "(1, 추천)", "(A, 추천)", "(1번, 추천)".
            // Hangul is spelled as `\x{..}` escapes so production literals stay English-only
            // (`cli_and_daemon_messages_are_english`): U+CD94 U+CC9C = "recommended", U+BC88 = "No.".
            Regex::new(r"\(\s*(?:[^()\n]{0,16}[,\s·/\-])?\x{CD94}\x{CC9C}\s*\)").ok(),
            // Korean numbered choice list: "1번 ... 2번" (not preceded by another digit, e.g. 11번/12번).
            Regex::new(r"(?s)(?:^|[^\d])1\x{BC88}.*[^\d]2\x{BC88}").ok(),
            // Explicit comparison with a numbered/lettered option: "vs (2)", "vs. (2)", "vs (B)".
            Regex::new(r"(?i)(?:^|[^a-z])vs\.?\s*\(\s*[a-d1-4]\s*\)").ok(),
            // Paired numbered choices even without trailing space (common in Korean): "(1)배포 (2)보류".
            Regex::new(r"(?s)\(\s*1\s*\).*\(\s*2\s*\)").ok(),
        ]
    });

    PATTERNS.iter().flatten().any(|re| re.is_match(words)) || replies_with_option(words)
}

fn replies_with_option(words: &str) -> bool {
    // "Reply A or B" in any case; the letter must be a capital or a digit, so
    // "reply with a summary" is not option A.
    static REPLY_WITH: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(?:reply|answer|say)\s+(?:with\s+)?([a-dA-D1-4])").ok()
    });
    let Some(re) = REPLY_WITH.as_ref() else {
        return false;
    };
    for caps in re.captures_iter(words) {
        let Some(token) = caps.get(1) else {
            continue;
        };
        let rest = words.get(token.end()..).unwrap_or("");
        let boundary_ok = match rest.chars().next() {
            None => true,
            Some(c) => c.is_whitespace() || matches!(c, ',' | '.' | ';'),
        };
        if !boundary_ok {
            continue;
        }
        let s = token.as_str();
        if s.chars()
            .any(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        {
            return true;
        }
    }
    false
}

/// Without closed code: a run of backticks hides text only up to the next run of the same length,
/// on the same line for one or two ticks (a span), anywhere for three or more (a fence). A run
/// with no such closer is plain text. Linear.
fn without_code(text: &str) -> String {
    struct Run {
        start: usize,
        end: usize,
        line: usize,
    }

    let bytes = text.as_bytes();
    let mut runs: Vec<Run> = Vec::new();
    let mut line = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let Some(&b) = bytes.get(i) else {
            break;
        };
        if b != b'`' {
            if b == b'\n' {
                line = line.saturating_add(1);
            }
            i = i.saturating_add(1);
            continue;
        }
        let start = i;
        while bytes.get(i) == Some(&b'`') {
            i = i.saturating_add(1);
        }
        runs.push(Run {
            start,
            end: i,
            line,
        });
    }

    if runs.is_empty() {
        return text.to_owned();
    }

    let mut closer: Vec<Option<usize>> = vec![None; runs.len()];
    let mut next_of_length: HashMap<usize, usize> = HashMap::new();
    for k in (0..runs.len()).rev() {
        if let Some(run) = runs.get(k) {
            let len = run.end.saturating_sub(run.start);
            if let Some(slot) = closer.get_mut(k) {
                *slot = next_of_length.get(&len).copied();
            }
            next_of_length.insert(len, k);
        }
    }

    let mut shown = String::with_capacity(text.len());
    let mut at = 0usize;
    for (k, run) in runs.iter().enumerate() {
        let close = closer
            .get(k)
            .copied()
            .flatten()
            .and_then(|idx| runs.get(idx));
        let Some(close) = close else {
            continue;
        };
        let ticks = run.end.saturating_sub(run.start);
        if run.start < at || (ticks < 3 && close.line != run.line) {
            continue;
        }
        if let Some(seg) = text.get(at..run.start) {
            shown.push_str(seg);
        }
        shown.push(' ');
        at = close.end;
    }
    if let Some(tail) = text.get(at..) {
        shown.push_str(tail);
    }
    shown
}

/// Without closed link targets: `[label](target)` shows as `[label]` when the label's `[` is on
/// the same line and the target has no spaces, brackets or parentheses. Anything else is plain
/// text. Linear.
fn without_link_targets(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut at = 0usize;
    let mut label_open = false;
    let mut iter = text.char_indices().peekable();
    while let Some((i, ch)) = iter.next() {
        if ch == '\n' {
            label_open = false;
        } else if ch == '[' {
            label_open = true;
        } else if ch == ']' {
            let is_label = label_open;
            label_open = false;
            if !is_label {
                continue;
            }
            if iter.peek().map(|&(_, c)| c) != Some('(') {
                continue;
            }
            let target_start = i.saturating_add(2);
            let tail = text.get(target_start..).unwrap_or("");
            let mut closed_at: Option<usize> = None;
            for (rel, tc) in tail.char_indices() {
                if tc == ')' {
                    closed_at = Some(target_start.saturating_add(rel));
                    break;
                }
                if tc.is_whitespace() || matches!(tc, '(' | '[' | ']') {
                    break;
                }
            }
            if let Some(close_idx) = closed_at {
                if let Some(seg) = text.get(at..=i) {
                    shown.push_str(seg);
                }
                at = close_idx.saturating_add(1);
                while let Some(&(next_i, _)) = iter.peek() {
                    if next_i <= close_idx {
                        iter.next();
                    } else {
                        break;
                    }
                }
            }
        }
    }
    if let Some(tail) = text.get(at..) {
        shown.push_str(tail);
    }
    shown
}

fn is_scheme_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-')
}

fn is_url_end_char(c: char) -> bool {
    matches!(
        c,
        '.' | ',' | ';' | ':' | '!' | '?' | '\u{ff1f}' | '\u{061f}' | ')'
    )
}

/// A word without its URL (from the scheme to the word's end), keeping text before it and
/// punctuation after it. Linear in the word.
fn without_url_word(word: &str) -> String {
    let Some(slashes) = word.find("://") else {
        return word.to_owned();
    };
    let bytes = word.as_bytes();
    let mut start = slashes;
    while let Some(prev) = start.checked_sub(1)
        && bytes.get(prev).is_some_and(|&b| is_scheme_byte(b))
    {
        start = prev;
    }
    let mut end = word.len();
    while end > slashes {
        let Some(prefix) = word.get(..end) else {
            break;
        };
        let Some(ch) = prefix.chars().next_back() else {
            break;
        };
        if is_url_end_char(ch) {
            end = end.saturating_sub(ch.len_utf8());
        } else {
            break;
        }
    }
    let head = word.get(..start).unwrap_or("");
    let tail = word.get(end..).unwrap_or("");
    format!("{head} {tail}")
}

fn strip_urls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pos = 0usize;
    let mut in_word = false;
    let mut word_start = 0usize;
    for (idx, ch) in text.char_indices() {
        if ch.is_whitespace() {
            if in_word {
                if let Some(word) = text.get(word_start..idx) {
                    out.push_str(&without_url_word(word));
                }
                in_word = false;
            }
            out.push(ch);
            pos = idx.saturating_add(ch.len_utf8());
        } else if !in_word {
            word_start = idx;
            in_word = true;
        }
    }
    if in_word {
        if let Some(word) = text.get(word_start..) {
            out.push_str(&without_url_word(word));
        }
    } else if pos < text.len()
        && let Some(tail) = text.get(pos..)
    {
        out.push_str(tail);
    }
    out
}

/// The words a reader sees: closed code, closed link targets and URLs are hidden; nothing else is.
fn prose(text: &str) -> String {
    let bounded = slice_chars(text, SCAN_LIMIT);
    let no_code = without_code(bounded);
    let no_links = without_link_targets(&no_code);
    strip_urls(&no_links)
}

/// A path, even wrapped in brackets or quotes: the bot pointed at it, so its ids are fine.
fn is_path(token: &str) -> bool {
    let bare = token.trim_start_matches(|c| {
        matches!(
            c,
            '(' | '[' | '{' | '<' | '"' | '\'' | '\u{201c}' | '\u{2018}' | '`'
        )
    });
    if bare.starts_with('/')
        || bare.starts_with("~/")
        || bare.starts_with("./")
        || bare.starts_with("../")
    {
        return true;
    }
    let bytes = bare.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_alphabetic)
        && bytes.get(1) == Some(&b':')
        && matches!(bytes.get(2), Some(b'\\' | b'/'))
}

fn has_hash(piece: &str) -> bool {
    static HEX_RUN: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"[0-9a-f]{12,}").ok());
    let Some(re) = HEX_RUN.as_ref() else {
        return false;
    };
    re.find_iter(piece).any(|m| {
        let s = m.as_str();
        s.bytes().any(|b| b.is_ascii_digit()) && s.bytes().any(|b| matches!(b, b'a'..=b'f'))
    })
}

fn is_piece_split_char(c: char) -> bool {
    matches!(
        c,
        '/' | '+'
            | ','
            | ';'
            | ':'
            | '('
            | ')'
            | '['
            | ']'
            | '{'
            | '}'
            | '<'
            | '>'
            | '"'
            | '\''
            | '\u{201c}'
            | '\u{201d}'
            | '\u{2018}'
            | '\u{2019}'
            | '|'
            | '='
            | '*'
            | '`'
    )
}

fn trim_end_marks(s: &str) -> &str {
    s.trim_matches(|c| matches!(c, '.' | '!' | '?' | '\u{2026}' | '-'))
}

/// Hashes, internal IDs, UUIDs, or two or more run-together words: things the owner can't decode.
fn has_jargon(words: &str) -> bool {
    static INTERNAL_ID: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"^(?:ctx|task|msg|wf|run)_[0-9a-z]{8,}$").ok());
    static UUID: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r"(?i)^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$").ok()
    });
    // A long lowercase run into a capital or digit ("questionalreadyNeedsyou"), or one past real
    // English words ("internationalization" is 20); camelCase identifiers keep their runs short.
    static FUSED: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"[a-z]{12}[A-Z0-9]|[a-z]{22}").ok());

    let mut fused = 0usize;
    for token in words.split_whitespace() {
        if is_path(token) {
            continue;
        }
        if token.contains("orca_session_id:") || token.contains("krill_session_id:") {
            return true;
        }
        for raw in token.split(is_piece_split_char) {
            let piece = trim_end_marks(slice_chars(raw, PIECE_LIMIT));
            if piece.chars().count() < 8 {
                continue;
            }
            if INTERNAL_ID.as_ref().is_some_and(|re| re.is_match(piece))
                || UUID.as_ref().is_some_and(|re| re.is_match(piece))
                || has_hash(piece)
            {
                return true;
            }
            if FUSED.as_ref().is_some_and(|re| re.is_match(piece)) {
                fused = fused.saturating_add(1);
                if fused >= 2 {
                    return true;
                }
            }
        }
    }
    false
}

/// The first paragraph's length in chars: up to a blank line or the first list item.
fn lead_length(text: &str) -> usize {
    static LEAD_STOP: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"\n\s*\n|\n\s*(?:[-*]|\d+[.)])\s").ok());
    let rest = text.trim_start();
    match LEAD_STOP.as_ref().and_then(|re| re.find(rest)) {
        Some(m) => rest.get(..m.start()).unwrap_or(rest).chars().count(),
        None => rest.chars().count(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dec(question: &str, options: &[&str]) -> BotItemDecision {
        BotItemDecision {
            question: question.to_owned(),
            options: options.iter().map(|s| (*s).to_owned()).collect(),
            recommended: None,
            multi: false,
        }
    }

    #[test]
    fn clean_structured_ask_returns_none() {
        let advice = bot_item_ask_advice(
            Some("CI passed on PR #42."),
            &[dec("Should I merge PR #42 now?", &["Merge", "Wait"])],
        );
        assert_eq!(advice, None);
    }

    #[test]
    fn clean_comment_only_ask_returns_none() {
        let advice = bot_item_ask_advice(Some("Should we deploy staging first?"), &[]);
        assert_eq!(advice, None);
    }

    #[test]
    fn rule_prose_choices_triggers_on_bare_ask_and_comment_only() {
        let a1 =
            bot_item_ask_advice(None, &[dec("Deploy now? Reply **yes** or **no**.", &[])]).unwrap();
        assert_eq!(a1.code, AskAdviceCode::ProseChoices);
        assert!(a1.tip.contains("--option"));

        let a2 = bot_item_ask_advice(Some("Pick one: A) Staging B) Production?"), &[]).unwrap();
        assert_eq!(a2.code, AskAdviceCode::ProseChoices);

        let a3 = bot_item_ask_advice(Some("Reply A or B?"), &[]).unwrap();
        assert_eq!(a3.code, AskAdviceCode::ProseChoices);

        // Lowercase "reply with a summary?" must NOT trigger prose_choices.
        let clean = bot_item_ask_advice(Some("Can you reply with a summary?"), &[]);
        assert_eq!(clean, None);

        // Once every question already has --option buttons, prose choices in context are fine.
        let with_opts = bot_item_ask_advice(
            Some("Options: A) Merge (recommended) B) Hold"),
            &[dec("How should we proceed?", &["Merge", "Hold"])],
        );
        assert_eq!(with_opts, None);
    }

    #[test]
    fn rule_no_question_ignores_question_marks_in_urls_and_code() {
        let a1 = bot_item_ask_advice(
            None,
            &[dec(
                "Please approve https://example.com/pr?id=1",
                &["Yes", "No"],
            )],
        )
        .unwrap();
        assert_eq!(a1.code, AskAdviceCode::NoQuestion);

        let a2 =
            bot_item_ask_advice(None, &[dec("Confirm `foo?` is okay", &["Yes", "No"])]).unwrap();
        assert_eq!(a2.code, AskAdviceCode::NoQuestion);

        // Full-width CJK question mark is accepted.
        let cjk = bot_item_ask_advice(None, &[dec("지금 배포할까요？", &["네", "아니오"])]);
        assert_eq!(cjk, None);
    }

    #[test]
    fn rule_long_question_triggers_on_over_140_chars_or_multiline() {
        let long_q = format!("{}?", "a".repeat(141));
        let a1 = bot_item_ask_advice(None, &[dec(&long_q, &["Yes", "No"])]).unwrap();
        assert_eq!(a1.code, AskAdviceCode::LongQuestion);

        let multi_q = "First line of question\nSecond line?";
        let a2 = bot_item_ask_advice(None, &[dec(multi_q, &["Yes", "No"])]).unwrap();
        assert_eq!(a2.code, AskAdviceCode::LongQuestion);

        // Comment-only lead > 300 chars triggers long_question too.
        let long_lead = format!("{}?", "word ".repeat(65));
        let a3 = bot_item_ask_advice(Some(&long_lead), &[]).unwrap();
        assert_eq!(a3.code, AskAdviceCode::LongQuestion);
    }

    #[test]
    fn rule_long_context_triggers_on_over_300_chars_or_over_5_lines() {
        let long_ctx = "x".repeat(301);
        let a1 = bot_item_ask_advice(Some(&long_ctx), &[dec("Ship it?", &["Yes", "No"])]).unwrap();
        assert_eq!(a1.code, AskAdviceCode::LongContext);

        let six_lines = "line 1\nline 2\nline 3\nline 4\nline 5\nline 6";
        let a2 = bot_item_ask_advice(Some(six_lines), &[dec("Ship it?", &["Yes", "No"])]).unwrap();
        assert_eq!(a2.code, AskAdviceCode::LongContext);

        // Dropping LongContext via bot_item_ask_advice_without clears it when no other issue.
        assert_eq!(
            bot_item_ask_advice_without(
                Some(six_lines),
                &[dec("Ship it?", &["Yes", "No"])],
                AskAdviceCode::LongContext,
            ),
            None
        );
    }

    #[test]
    fn rule_jargon_detects_hashes_uuids_internal_ids_and_fused_words_but_allows_paths_and_links() {
        // Hex hash >= 12 chars (mixed hex digits + a-f)
        let a_hex = bot_item_ask_advice(
            Some("Commit a1b2c3d4e5f6 failed."),
            &[dec("Revert?", &["Yes", "No"])],
        )
        .unwrap();
        assert_eq!(a_hex.code, AskAdviceCode::Jargon);

        // UUID
        let a_uuid = bot_item_ask_advice(
            Some("Check 550e8400-e29b-41d4-a716-446655440000."),
            &[dec("Retry?", &["Yes", "No"])],
        )
        .unwrap();
        assert_eq!(a_uuid.code, AskAdviceCode::Jargon);

        // Internal IDs
        for prefix in ["ctx", "task", "msg", "wf", "run"] {
            let ctx = format!("Related to {prefix}_abc12345.");
            let a = bot_item_ask_advice(Some(&ctx), &[dec("Close it?", &["Yes", "No"])]).unwrap();
            assert_eq!(a.code, AskAdviceCode::Jargon, "prefix {prefix}");
        }

        // Two fused/22+ char slugs
        let a_fused = bot_item_ask_advice(
            Some("See questionalreadyNeedsyou and superlongunbrokenlowercaseword."),
            &[dec("Keep?", &["Yes", "No"])],
        )
        .unwrap();
        assert_eq!(a_fused.code, AskAdviceCode::Jargon);

        // File paths, markdown link targets, URLs, and code spans are masked and allowed.
        let masked = bot_item_ask_advice(
            Some(
                "See [build log](https://ci.example.com/run_12345678/a1b2c3d4e5f6) \
                 and /tmp/550e8400-e29b-41d4-a716-446655440000/out.log and `task_12345678`.",
            ),
            &[dec("Retry build?", &["Yes", "No"])],
        );
        assert_eq!(masked, None);
    }

    #[test]
    fn priority_order_is_strictly_enforced() {
        // Trigger ALL 5 at once:
        // prose_choices + no_question + long_question + long_context + jargon
        let all_five_ctx = format!(
            "{}\nline2\nline3\nline4\nline5\nline6 task_12345678",
            "c".repeat(310)
        );
        let all_five_q = format!("Option A or Option B {}", "x".repeat(150));
        let a1 = bot_item_ask_advice(Some(&all_five_ctx), &[dec(&all_five_q, &[])]).unwrap();
        assert_eq!(a1.code, AskAdviceCode::ProseChoices);

        // Fix prose_choices by adding options -> next is NoQuestion.
        let a2 =
            bot_item_ask_advice(Some(&all_five_ctx), &[dec(&all_five_q, &["A", "B"])]).unwrap();
        assert_eq!(a2.code, AskAdviceCode::NoQuestion);

        // Fix no_question by adding '?' -> next is LongQuestion.
        let long_with_q = format!("{all_five_q}?");
        let a3 =
            bot_item_ask_advice(Some(&all_five_ctx), &[dec(&long_with_q, &["A", "B"])]).unwrap();
        assert_eq!(a3.code, AskAdviceCode::LongQuestion);

        // Fix long_question -> next is LongContext.
        let a4 =
            bot_item_ask_advice(Some(&all_five_ctx), &[dec("Pick one?", &["A", "B"])]).unwrap();
        assert_eq!(a4.code, AskAdviceCode::LongContext);

        // Fix long_context (or exclude it) -> next is Jargon.
        let a5 = bot_item_ask_advice_without(
            Some(&all_five_ctx),
            &[dec("Pick one?", &["A", "B"])],
            AskAdviceCode::LongContext,
        )
        .unwrap();
        assert_eq!(a5.code, AskAdviceCode::Jargon);
    }

    #[test]
    fn rule_prose_choices_detects_korean_patterns_without_plain_number_false_positives() {
        let positives = [
            "어떻게 진행할까요? (1, 추천) 지금 배포 / 보류",
            "지금 바로 머지할까요 (추천)? 아니면 내일 할까요?",
            "배포 방식 골라주세요?\n1번: 블루그린\n2번: 롤링",
            "1번 지금 진행 vs 2번 내일 진행 중 어떤 걸로 할까요?",
            "바로 배포할까요 vs (2) 스테이징 먼저?",
            "(1)바로 머지 (2)리뷰 후 머지 중 선택해 주세요?",
            "(1)지금 진행 vs (2)보류할까요?",
        ];
        for sample in positives {
            let adv = bot_item_ask_advice(Some(sample), &[])
                .unwrap_or_else(|| panic!("expected prose_choices for: {sample}"));
            assert_eq!(adv.code, AskAdviceCode::ProseChoices, "sample: {sample}");
        }

        let negatives = [
            "3개 파일 수정, 2개 테스트 통과했습니다. 머지할까요?",
            "1번만 더 재시도해 볼까요?",
            "2번 실패해서 멈췄습니다. 계속 진행할까요?",
            "11번 이슈와 12번 PR을 함께 닫을까요?",
            "v1.2 배포하고 2시간 뒤 모니터링할까요?",
            "점심 메뉴 추천해 드릴까요?",
            "이슈 (추천 받아요) 정리해서 올릴까요?",
            "100명 중 2명만 오류가 납니다. 지금 배포할까요?",
            "PR #1과 #2 중 먼저 머지할 게 있나요?",
        ];
        for sample in negatives {
            assert_eq!(
                bot_item_ask_advice(Some(sample), &[]),
                None,
                "unexpected advice for clean sample: {sample}"
            );
        }
    }
}
