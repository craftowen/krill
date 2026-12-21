//! Claude native aliases, from 2.1.311. Discovery is read-only; native /model may save its default.
use super::{
    Adapter, ChatPollSnapshot, Context, Discovered, Duration, Instant, Live, ResolvedSelection,
    Tap, Value, io, json, native, read, set,
};
use krill_proto::screen::{Flags, Screen};
use native::border;

const BANNER: &str = "Claude Code v";
const FLOOR: &[u64] = &[2, 1, 311];
const EFFORT_FLOOR: &[u64] = &[2, 1, 314];
const CONFIRM: Duration = Duration::from_secs(5);
const MANUAL_CONFIRM: &str = "Claude asked for confirmation in the terminal. Confirm in Term.";
const WAIT: &str =
    "Wait for an idle Claude Code 2.1.311 or later chat with an empty native composer";

pub(super) struct Claude;

impl Adapter for Claude {
    fn catalog(&self, context: &Context) -> Value {
        let mut models = Discovered::default();
        let root = context
            .config
            .clone()
            .unwrap_or_else(|| context.home.join(".claude"));
        for path in [
            root.join("settings.json"),
            context.cwd.join(".claude/settings.json"),
            context.cwd.join(".claude/settings.local.json"),
        ] {
            if let Some(settings) = read(&path).and_then(|s| serde_json::from_str::<Value>(&s).ok())
            {
                if let Some(id) = settings.get("model").and_then(Value::as_str) {
                    models.add(id, id, None);
                }
                for id in settings
                    .get("availableModels")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .take(128)
                {
                    models.add(id, id, None);
                }
            }
        }
        for (key, id) in &context.env {
            if key == "ANTHROPIC_MODEL"
                || key.starts_with("ANTHROPIC_DEFAULT_") && key.ends_with("_MODEL")
            {
                models.add(id, id, None);
            }
        }
        models.into_catalog("claude", "This running Claude Code session does not expose verified model control. Configured models are shown for reference; no model was changed.")
    }

    fn control(&self, context: &Context, live: &Live<'_>, catalog: &mut Value) {
        let tap = match live.tap() {
            Ok(tap) => tap,
            Err(error) => {
                return set(
                    catalog,
                    "reason",
                    super::super::sanitize_tap_reason(&error).into(),
                );
            }
        };
        match models(context, &tap) {
            Ok(native) => *catalog = native,
            Err(error) => set(
                catalog,
                "reason",
                super::super::sanitize_tap_reason(&error).into(),
            ),
        }
    }

    fn has_native_authority(&self, _context: &Context, live: &Live<'_>) -> bool {
        live.tap().is_ok_and(|tap| has_native_ui(&tap.capture().0))
    }

    fn resolve_model_selection(
        &self,
        context: &Context,
        _live: &Live<'_>,
        model: &str,
        effort: Option<&str>,
    ) -> io::Result<ResolvedSelection> {
        if effort.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Choose Claude effort separately from the model",
            ));
        }
        let choices = choices(context);
        let Some((id, label)) = choices.iter().find(|(alias, _)| *alias == model) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Model is not a verified Claude native alias",
            ));
        };
        let friendly = VERSIONS
            .iter()
            .find(|(alias, _)| alias == id)
            .map_or(*label, |(_, name)| *name);
        Ok(ResolvedSelection {
            model: Some((*id).to_owned()),
            label: Some(friendly.to_owned()),
            effort: None,
            clear_effort: false,
        })
    }

    fn resolve_effort_selection(
        &self,
        _context: &Context,
        _live: &Live<'_>,
        _fallback_model: Option<&str>,
        effort: &str,
    ) -> io::Result<ResolvedSelection> {
        if !matches!(effort, "low" | "medium" | "high" | "xhigh" | "max") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Effort is not a verified Claude effort level",
            ));
        }
        Ok(ResolvedSelection {
            model: None,
            label: None,
            effort: Some(effort.to_owned()),
            clear_effort: false,
        })
    }

    fn set_model(
        &self,
        context: &Context,
        live: &Live<'_>,
        model: &str,
        effort: Option<&str>,
    ) -> io::Result<Value> {
        if effort.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Choose Claude effort separately from the model",
            ));
        }
        set_model(context, &live.tap()?, live.working(), model)
    }

    fn set_effort(&self, _context: &Context, live: &Live<'_>, effort: &str) -> io::Result<Value> {
        set_effort(&live.tap()?, live.working(), effort)
    }

    fn observe(
        &self,
        context: &Context,
        live: &Live<'_>,
        _catalog: &Value,
        snapshot: &ChatPollSnapshot,
        status: &mut Value,
    ) {
        observe_statusline(context, live, snapshot, status);
        let screen = live.screen();
        observe_screen_into(screen.as_ref(), status);
    }
}

fn observe_screen_into(screen: Option<&Screen>, status: &mut Value) {
    if let Some(screen) = screen {
        merge_screen_observation(status, screen);
    }
    let effort_supported = status.get("supported").and_then(Value::as_bool) == Some(true)
        && screen.is_none_or(effort_version);
    set(status, "effort_supported", effort_supported.into());
    if effort_supported {
        set(
            status,
            "efforts",
            json!(["low", "medium", "high", "xhigh", "max"]),
        );
    }
}

fn observe_statusline(
    context: &Context,
    live: &Live<'_>,
    snapshot: &ChatPollSnapshot,
    status: &mut Value,
) {
    let profile = context
        .config
        .clone()
        .unwrap_or_else(|| context.home.join(".claude"));
    if krill_proto::agent::canonical_id(&snapshot.agent) == "claude"
        && snapshot.bound
        && let Some(observed) = live.dir.and_then(|dir| {
            krill_proto::statusline::context::read(dir, &profile, &snapshot.session_id)
        })
        && (status.get("model").is_none_or(Value::is_null)
            || status.get("model").and_then(Value::as_str) == observed.model.as_deref())
    {
        if let Some(model) = observed.model {
            set(status, "model", model.into());
        }
        if let Some(effort) = observed.effort {
            set(status, "effort", effort.into());
        }
        if let Some(percent) = observed
            .percent
            .filter(|n| n.is_finite() && (0.0..=100.0).contains(n))
        {
            set(status, "context", json!({"percent":percent}));
        }
    }
}

// Claude Code names an alias's version only once that model runs, and the phone shows the running
// model's observed id. ponytail: static list; update it when a Claude model family moves.
const VERSIONS: &[(&str, &str)] = &[
    ("opus", "Opus 5.5"),
    ("fable", "Fable 5.2"),
    ("sonnet", "Sonnet 5.5"),
    ("haiku", "Haiku 5.5"),
];

const ALIASES: &[(&str, &str)] = &[
    ("default", "Default (recommended)"),
    ("opus", "Opus"),
    ("fable", "Fable"),
    ("sonnet", "Sonnet"),
    ("haiku", "Haiku"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScreenSource {
    Footer,
    Banner,
}

pub(super) fn merge_screen_observation(status: &mut Value, screen: &Screen) {
    let Some((source, id, label, effort)) = observe_screen_with_source(screen) else {
        return;
    };
    let existing = status.get("model").and_then(Value::as_str);
    let matches_existing =
        existing.is_none_or(|cur| cur == id || cur.starts_with(&format!("claude-{id}-")));
    match source {
        ScreenSource::Footer => {
            if existing.is_none() || !matches_existing {
                super::observe_live_model(status, &id);
            }
            set(status, "model_label", label.into());
            if let Some(effort) = effort {
                set(status, "effort", effort.into());
            }
        }
        ScreenSource::Banner => {
            if existing.is_none() {
                super::observe_live_model(status, &id);
            }
            if matches_existing {
                if status.get("model_label").and_then(Value::as_str).is_none() {
                    set(status, "model_label", label.into());
                }
                if let Some(effort) =
                    effort.filter(|_| status.get("effort").and_then(Value::as_str).is_none())
                {
                    set(status, "effort", effort.into());
                }
            }
        }
    }
}

fn observe_screen_with_source(
    screen: &Screen,
) -> Option<(ScreenSource, String, String, Option<String>)> {
    if let Some((id, label, effort)) = observe_footer(screen) {
        return Some((ScreenSource::Footer, id, label, effort));
    }
    observe_banner(screen).map(|(id, label, effort)| (ScreenSource::Banner, id, label, effort))
}

pub(super) fn observe_screen(screen: &Screen) -> Option<(String, String, Option<String>)> {
    observe_screen_with_source(screen).map(|(_, id, label, effort)| (id, label, effort))
}

pub(super) fn parse_model_spec(segment: &str) -> Option<(String, String, Option<String>)> {
    let trimmed = segment.trim();
    let (id, label, rest) = parse_claude_model(trimmed)?;
    let rest = skip_model_context(rest)?;
    let TrailingStatus::Valid(effort) = parse_trailing_status(rest) else {
        return None;
    };
    Some((id, label, effort))
}

fn parse_claude_model(text: &str) -> Option<(String, String, &str)> {
    let lower = text.to_ascii_lowercase();
    if let Some(after_claude) = lower.strip_prefix("claude-") {
        for (alias, _) in VERSIONS {
            if let Some(after_alias) = after_claude.strip_prefix(alias)
                && (after_alias.is_empty()
                    || !after_alias
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphanumeric()))
            {
                let consumed = "claude-".len() + alias.len();
                let mut rest = text.get(consumed..)?;
                let mut version = String::new();
                while let Some(part) = rest.strip_prefix('-') {
                    let digits_len = part.chars().take_while(char::is_ascii_digit).count();
                    if digits_len == 0 {
                        break;
                    }
                    let (token, after_digits) = part.split_at_checked(digits_len)?;
                    if digits_len == 8 && !version.is_empty() {
                        rest = after_digits;
                        break;
                    }
                    if !version.is_empty() {
                        version.push('.');
                    }
                    version.push_str(token);
                    rest = after_digits;
                }
                if !rest.is_empty()
                    && !rest
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_whitespace() || matches!(c, '(' | '·' | '|'))
                {
                    return None;
                }
                let title = title_case_family(alias);
                let label = if version.is_empty() {
                    title
                } else {
                    format!("{title} {version}")
                };
                return Some(((*alias).to_owned(), label, rest));
            }
        }
        return None;
    }

    for (alias, _) in VERSIONS {
        if lower.starts_with(alias) {
            let Some(after_alias) = text.get(alias.len()..) else {
                continue;
            };
            if after_alias
                .chars()
                .next()
                .is_some_and(|c| !c.is_whitespace() && !matches!(c, '(' | '·' | '|'))
            {
                continue;
            }
            let title = title_case_family(alias);
            let after_ws = after_alias.trim_start();
            let ver_len = after_ws
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .count();
            if ver_len > 0
                && let Some((candidate, after_ver)) = after_ws.split_at_checked(ver_len)
                && candidate.chars().any(|c| c.is_ascii_digit())
                && !candidate.starts_with('.')
                && !candidate.ends_with('.')
                && !candidate.contains("..")
                && after_ver
                    .chars()
                    .next()
                    .is_none_or(|c| c.is_whitespace() || matches!(c, '(' | '·' | '|'))
            {
                return Some((
                    (*alias).to_owned(),
                    format!("{title} {candidate}"),
                    after_ver,
                ));
            }
            return Some(((*alias).to_owned(), title, after_alias));
        }
    }
    None
}

fn title_case_family(alias: &str) -> String {
    let mut chars = alias.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

fn skip_model_context(mut rest: &str) -> Option<&str> {
    loop {
        rest = rest.trim_start();
        let Some(inside) = rest.strip_prefix('(') else {
            return Some(rest);
        };
        if let Some((body, after_paren)) = inside.split_once(')') {
            if body.len() > 36 || body.contains(['?', '!']) || body.contains(". ") {
                return None;
            }
            rest = after_paren;
        } else {
            if inside.len() <= 24
                && !inside.contains(['?', '!', ';'])
                && inside
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '-' | '/'))
            {
                return Some("");
            }
            return None;
        }
    }
}

enum TrailingStatus {
    Valid(Option<String>),
    Invalid,
}

fn parse_trailing_status(rest: &str) -> TrailingStatus {
    let trimmed = rest.trim();
    if trimmed.is_empty() {
        return TrailingStatus::Valid(None);
    }
    if let Some(after_sep) = trimmed
        .strip_prefix('·')
        .or_else(|| trimmed.strip_prefix('|'))
    {
        let tail = after_sep.trim();
        if tail.contains(". ") || tail.contains(['?', '!']) || tail.ends_with('.') {
            return TrailingStatus::Invalid;
        }
        let first_seg = tail.split(['·', '|']).next().unwrap_or("").trim();
        return TrailingStatus::Valid(extract_effort_token(first_seg));
    }
    let first_word = trimmed.split([' ', '\t', '·', '|']).next().unwrap_or("");
    let lower = first_word.to_ascii_lowercase();
    if super::valid_effort(&lower) {
        let rem = trimmed.get(first_word.len()..).unwrap_or("").trim_start();
        if rem.is_empty() || rem.starts_with('·') || rem.starts_with('|') {
            return TrailingStatus::Valid(Some(lower));
        }
    }
    TrailingStatus::Invalid
}

fn extract_effort_token(segment: &str) -> Option<String> {
    let mut words = segment.split_whitespace();
    let first = words.next()?;
    let lower = first.to_ascii_lowercase();
    if !super::valid_effort(&lower) {
        return None;
    }
    match words.next() {
        None => Some(lower),
        Some(second) if second.eq_ignore_ascii_case("effort") && words.next().is_none() => {
            Some(lower)
        }
        Some(_) => None,
    }
}

fn observe_footer(screen: &Screen) -> Option<(String, String, Option<String>)> {
    let lines = screen.rows.len();
    let border_y = if let Some(composer_y) = composer_line(screen, None) {
        ((composer_y + 1)..=(composer_y + 5).min(lines.saturating_sub(1)))
            .find(|&y| native::border(screen, y))
    } else {
        (0..lines).rev().find(|&y| {
            native::border(screen, y)
                && (y.saturating_sub(5)..y)
                    .any(|py| native::row(screen, py).trim_start().starts_with('❯'))
                && ((y + 1)..lines)
                    .filter(|&ry| !native::row(screen, ry).trim().is_empty())
                    .count()
                    <= 3
        })
    }?;

    let mut rows = Vec::new();
    for y in (border_y + 1)..=(border_y + 3).min(lines.saturating_sub(1)) {
        if native::border(screen, y) {
            break;
        }
        let text = native::row(screen, y);
        if !text.trim().is_empty() {
            rows.push(text);
        }
    }

    let mut fallback = None;
    for (idx, line) in rows.iter().enumerate() {
        if let Some(next) = rows.get(idx + 1) {
            let joined = format!("{} {}", line.trim_end(), next.trim_start());
            if let Some(spec) = scan_statusline_segments(&joined)
                && spec.2.is_some()
            {
                return Some(spec);
            }
            if fallback.is_none() {
                fallback = scan_statusline_segments(&joined);
            }
        }
        if let Some(spec) = scan_statusline_segments(line) {
            if spec.2.is_some() {
                return Some(spec);
            }
            if fallback.is_none() {
                fallback = Some(spec);
            }
        }
    }
    fallback
}

fn scan_statusline_segments(line: &str) -> Option<(String, String, Option<String>)> {
    let mut pipe_parts = line.split('|').peekable();
    while let Some(part) = pipe_parts.next() {
        let trimmed = part.trim();
        let mut candidates = vec![trimmed];
        for (idx, ch) in trimmed.char_indices() {
            if ch == '·'
                && let Some(after) = trimmed.get(idx + ch.len_utf8()..)
            {
                candidates.push(after.trim_start());
            }
        }
        for candidate in candidates {
            if let Some((id, label, mut effort)) = parse_model_spec(candidate) {
                if effort.is_none()
                    && let Some(next_part) = pipe_parts.peek()
                {
                    effort = extract_effort_token(next_part.trim());
                }
                return Some((id, label, effort));
            }
        }
    }
    None
}

fn strip_banner_frame(row: &str) -> &str {
    row.trim_start_matches(|c: char| {
        c.is_whitespace()
            || matches!(c, '*' | '│' | '┃' | '╭' | '╰' | '├' | '✻' | '✳' | '✶')
            || ('\u{2580}'..='\u{259F}').contains(&c)
    })
    .trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '│' | '┃'))
}

fn observe_banner(screen: &Screen) -> Option<(String, String, Option<String>)> {
    if !verified(screen) {
        return None;
    }
    let lines = screen.rows.len();
    let banner_y = (0..lines).find(|&y| native::row(screen, y).contains(BANNER))?;
    let rows: Vec<String> = ((banner_y + 1)..=(banner_y + 4).min(lines.saturating_sub(1)))
        .map(|y| strip_banner_frame(&native::row(screen, y)).to_owned())
        .collect();
    for (idx, row_text) in rows.iter().enumerate() {
        if let Some(next) = rows.get(idx + 1)
            && !next.is_empty()
            && (row_text.ends_with('(')
                || row_text
                    .rsplit_once('(')
                    .is_some_and(|(_, tail)| !tail.contains(')'))
                || next.starts_with('·'))
        {
            let joined = format!("{row_text} {next}");
            if let Some(found) = parse_model_spec(&joined) {
                return Some(found);
            }
        }
        if let Some(found) = parse_model_spec(row_text) {
            return Some(found);
        }
    }
    None
}

fn verified(screen: &Screen) -> bool {
    native::banner_meets(screen, BANNER, FLOOR)
}

fn claude_row_matches(
    screen: &Screen,
    top: usize,
    bottom: usize,
    command: Option<&str>,
    check_cursor_col: bool,
) -> bool {
    let interior_rows = bottom.saturating_sub(top).saturating_sub(1);
    if interior_rows == 0 || interior_rows > 4 || !border(screen, top) || !border(screen, bottom) {
        return false;
    }
    let start_y = top + 1;
    let Some(cells) = screen.rows.get(start_y) else {
        return false;
    };
    if cells.first().is_none_or(|c| c.ch != '❯') || cells.get(1).is_none_or(|c| c.ch != '\u{a0}')
    {
        return false;
    }
    for y in start_y..bottom {
        let Some(row_cells) = screen.rows.get(y) else {
            return false;
        };
        if row_cells.iter().any(|c| !c.zerowidth.is_empty()) {
            return false;
        }
    }
    let cursor_y = usize::from(screen.cursor.line);
    if let Some(command) = command {
        if interior_rows == 1 {
            return native::row(screen, start_y) == format!("❯\u{a0}{command}")
                && (!check_cursor_col
                    || (cursor_y == start_y
                        && usize::from(screen.cursor.column) == command.len() + 2));
        }
        if check_cursor_col && !(start_y..bottom).contains(&cursor_y) {
            return false;
        }
        let mut lines = Vec::with_capacity(interior_rows);
        let first_row = native::row(screen, start_y);
        let Some(first) = first_row.strip_prefix("❯\u{a0}") else {
            return false;
        };
        lines.push(first.to_owned());
        for y in (start_y + 1)..bottom {
            lines.push(native::row(screen, y));
        }
        native::wrapped_command_matches(&lines, command)
    } else {
        if check_cursor_col && (cursor_y != start_y || screen.cursor.column != 2) {
            return false;
        }
        if !cells
            .iter()
            .skip(2)
            .all(|c| c.ch.is_whitespace() || c.flags.contains(Flags::DIM))
        {
            return false;
        }
        for y in (start_y + 1)..bottom {
            let Some(row_cells) = screen.rows.get(y) else {
                return false;
            };
            if !row_cells
                .iter()
                .all(|c| c.ch.is_whitespace() || c.flags.contains(Flags::DIM))
            {
                return false;
            }
        }
        true
    }
}

fn composer_line(screen: &Screen, command: Option<&str>) -> Option<usize> {
    if krill_proto::screen::prompt::detect(&screen.rows).is_some() || needs_manual_confirm(screen) {
        return None;
    }
    let rows = screen.rows.len();
    if rows < 3 {
        return None;
    }
    let cursor_y = usize::from(screen.cursor.line);
    if cursor_y > 0 && cursor_y < rows.saturating_sub(1) {
        let min_top = cursor_y.saturating_sub(4);
        if let Some(top) = (min_top..cursor_y).rev().find(|&y| border(screen, y)) {
            let max_bottom = (top + 5).min(rows.saturating_sub(1));
            if let Some(bottom) = ((cursor_y + 1)..=max_bottom).find(|&y| border(screen, y))
                && screen
                    .rows
                    .get(top + 1)
                    .is_some_and(|cells| cells.first().is_some_and(|c| c.ch == '❯'))
            {
                return claude_row_matches(screen, top, bottom, command, true).then_some(top + 1);
            }
        }
    }
    let mut bottom = rows;
    while bottom > 2 {
        bottom = bottom.saturating_sub(1);
        if !border(screen, bottom) {
            continue;
        }
        let min_top = bottom.saturating_sub(5);
        for top in (min_top..bottom.saturating_sub(1)).rev() {
            if !border(screen, top) {
                continue;
            }
            let y = top + 1;
            if claude_row_matches(screen, top, bottom, command, false) {
                return Some(y);
            }
            break;
        }
    }
    None
}

fn composer(screen: &Screen, command: Option<&str>) -> bool {
    composer_line(screen, command).is_some()
}

fn has_bordered_composer(screen: &Screen) -> bool {
    let rows = screen.rows.len();
    if rows < 3 {
        return false;
    }
    (1..rows - 1).any(|y| {
        border(screen, y - 1)
            && (y + 1..=(y + 5).min(rows - 1)).any(|b| border(screen, b))
            && screen.rows.get(y).is_some_and(|cells| {
                matches!(
                    cells.as_slice(),
                    [first, second, ..] if first.ch == '❯' && second.ch == '\u{a0}'
                )
            })
    })
}

fn has_native_ui(screen: &Screen) -> bool {
    verified(screen)
        && (composer(screen, None)
            || has_bordered_composer(screen)
            || observe_screen(screen).is_some()
            || native::has_banner(screen, BANNER)
            || krill_proto::screen::prompt::detect(&screen.rows).is_some()
            || needs_manual_confirm(screen))
}

fn allowed(context: &Context) -> Option<Vec<String>> {
    let root = context
        .config
        .clone()
        .unwrap_or_else(|| context.home.join(".claude"));
    let mut allowed = None;
    for path in [
        root.join("settings.json"),
        context.cwd.join(".claude/settings.json"),
        context.cwd.join(".claude/settings.local.json"),
    ] {
        if let Some(settings) = read(&path).and_then(|s| serde_json::from_str::<Value>(&s).ok())
            && let Some(values) = settings.get("availableModels").and_then(Value::as_array)
        {
            allowed = Some(
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .take(128)
                    .map(str::to_owned)
                    .collect(),
            );
        }
    }
    allowed
}

fn choices(context: &Context) -> Vec<(&'static str, &'static str)> {
    let allowed = allowed(context);
    ALIASES
        .iter()
        .copied()
        .filter(|(id, _)| {
            allowed
                .as_ref()
                .is_none_or(|items| items.iter().any(|item| item == id))
        })
        .collect()
}

fn models(context: &Context, tap: &Tap) -> io::Result<Value> {
    let (screen, _, _) = tap.capture();
    if !has_native_ui(&screen) {
        return Err(io::Error::other(WAIT));
    }
    let current = observe_screen(&screen).map(|(id, _, _)| id);
    Ok(
        json!({"agent":"claude","supported":true,"current":current,"items":choices(context).iter().map(|(id,label)|json!({"id":id,"label":VERSIONS.iter().find(|(alias,_)|alias==id).map_or(*label,|(_,name)|*name)})).collect::<Vec<_>>(),"truncated":false}),
    )
}

#[derive(Clone, Copy)]
enum CacheDialog<'a> {
    Model { id: &'a str, label: &'a str },
    Effort(&'a str),
}

fn screen_words(screen: &Screen) -> String {
    let rows: Vec<_> = (0..screen.rows.len())
        .map(|y| native::row(screen, y))
        .collect();
    native::words(&rows)
}

fn needs_manual_confirm(screen: &Screen) -> bool {
    let words = screen_words(screen);
    words.contains("PreModelSwitch")
        || words.contains("uses usage credits and needs a one-time consent")
}

fn cache_confirm_dialog(screen: &Screen, target: CacheDialog<'_>) -> bool {
    let rows: Vec<_> = (0..screen.rows.len())
        .map(|y| native::row(screen, y))
        .collect();
    let words = native::words(&rows);
    let title = match target {
        CacheDialog::Model { .. } => "Switch model?",
        CacheDialog::Effort(_) => "Change effort level?",
    };
    if !words.contains(title)
        || !words.contains("This conversation is cached for the current")
        || !words.contains("No, go back")
        || words.contains("PreModelSwitch")
    {
        return false;
    }
    let dialog_start = rows.iter().rposition(|r| r.contains(title)).unwrap_or(0);
    let Some(focused) = rows
        .get(dialog_start..)
        .unwrap_or_default()
        .iter()
        .enumerate()
        .rev()
        .find(|(_, row)| row.trim_start().starts_with('❯'))
        .map(|(offset, row)| {
            let idx = dialog_start + offset;
            let mut parts = vec![row.clone()];
            if let Some(next) = rows.get(idx + 1)
                && !next.trim().is_empty()
                && !next.trim_start().starts_with('❯')
                && !next.contains("No, go back")
            {
                parts.push(next.clone());
            }
            native::words(&parts)
        })
    else {
        return false;
    };
    if !focused.contains("Yes, switch to ") {
        return false;
    }
    match target {
        CacheDialog::Effort(effort) => {
            focused.contains(&format!("Yes, switch to {effort}"))
                || focused
                    .to_ascii_lowercase()
                    .contains(&format!("yes, switch to {}", effort.to_ascii_lowercase()))
        }
        CacheDialog::Model { id, label } => {
            if id == "default" {
                focused.contains("(default)") || focused.contains("Default")
            } else {
                let plain = label.strip_suffix(" (recommended)").unwrap_or(label);
                focused.contains(&format!("Yes, switch to {plain}"))
            }
        }
    }
}

fn set_model(context: &Context, tap: &Tap, working: bool, id: &str) -> io::Result<Value> {
    let choices = choices(context);
    let Some((_, label)) = choices.iter().find(|(alias, _)| *alias == id) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Model is not a verified Claude native alias",
        ));
    };
    let _composer_turn = tap.lock_composer_turn();
    let (before, revision, seq) = tap.capture();
    if !verified(&before) || !composer(&before, None) {
        return Err(io::Error::other(WAIT));
    }
    let before_model = observe_footer(&before).map(|(m, _, _)| m);
    let before_manual = needs_manual_confirm(&before);
    let command = format!("/model {id}");
    let (revision, seq) = super::command_waiting(
        tap,
        working,
        revision.0,
        seq.0,
        command.as_bytes(),
        |screen| verified(screen) && composer(screen, None),
        |screen, pasted| verified(screen) && composer(screen, pasted.then_some(command.as_str())),
    )?;
    let mut dialog_confirmed = false;
    let mut deadline = Instant::now() + CONFIRM;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
        let (screen, after, _) = tap.capture();
        if after.0 <= revision {
            continue;
        }
        if !dialog_confirmed
            && cache_confirm_dialog(&screen, CacheDialog::Model { id, label })
            && tap.guarded_enter(|s| cache_confirm_dialog(s, CacheDialog::Model { id, label }))?
        {
            dialog_confirmed = true;
            deadline = Instant::now() + CONFIRM;
            continue;
        }
        let fresh = native::fresh_text(tap, seq);
        if composer(&screen, None)
            && (confirmed(&fresh, id, label)
                || (id != "default"
                    && before_model.as_deref() != Some(id)
                    && observe_footer(&screen).is_some_and(|(m, _, _)| m == id)))
        {
            return Ok(json!({"applied":true,"supported":true,"model":id}));
        }
        if (!before_manual && needs_manual_confirm(&screen))
            || native::contains_phrase(&fresh, "uses usage credits and needs a one-time consent")
            || native::contains_phrase(&fresh, "PreModelSwitch")
        {
            return Ok(json!({"applied":false,"supported":true,"reason":MANUAL_CONFIRM}));
        }
    }
    Ok(
        json!({"applied":false,"supported":true,"reason":"Claude received the model command, but its native confirmation was not recognized. It will not be resent."}),
    )
}

fn effort_version(screen: &Screen) -> bool {
    native::banner_meets(screen, BANNER, EFFORT_FLOOR)
}

fn effort_available(screen: &Screen) -> bool {
    effort_version(screen) && composer(screen, None)
}

fn set_effort(tap: &Tap, working: bool, effort: &str) -> io::Result<Value> {
    if !matches!(effort, "low" | "medium" | "high" | "xhigh" | "max") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Effort is not a verified Claude effort level",
        ));
    }
    let _composer_turn = tap.lock_composer_turn();
    let (before, revision, seq) = tap.capture();
    if !effort_available(&before) {
        return Err(io::Error::other(
            "Wait for an idle Claude Code chat with an empty native composer",
        ));
    }
    let before_effort = observe_footer(&before).and_then(|(_, _, e)| e);
    let before_manual = needs_manual_confirm(&before);
    let command = format!("/effort {effort}");
    let (revision, seq) = super::command_waiting(
        tap,
        working,
        revision.0,
        seq.0,
        command.as_bytes(),
        effort_available,
        |screen, pasted| {
            effort_version(screen) && composer(screen, pasted.then_some(command.as_str()))
        },
    )?;
    let mut dialog_confirmed = false;
    let mut deadline = Instant::now() + CONFIRM;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
        let (screen, after, _) = tap.capture();
        if after.0 <= revision {
            continue;
        }
        if !dialog_confirmed
            && cache_confirm_dialog(&screen, CacheDialog::Effort(effort))
            && tap.guarded_enter(|s| cache_confirm_dialog(s, CacheDialog::Effort(effort)))?
        {
            dialog_confirmed = true;
            deadline = Instant::now() + CONFIRM;
            continue;
        }
        let fresh = native::fresh_text(tap, seq);
        if composer(&screen, None) {
            if let Some(applied_effort) = effort_confirmed(&fresh, effort) {
                return Ok(json!({"applied":true,"supported":true,"effort":applied_effort}));
            }
            if effort_rejected(&fresh) {
                break;
            }
            if before_effort.as_deref() != Some(effort)
                && observe_footer(&screen).and_then(|(_, _, e)| e).as_deref() == Some(effort)
            {
                return Ok(json!({"applied":true,"supported":true,"effort":effort}));
            }
        }
        if (!before_manual && needs_manual_confirm(&screen))
            || native::contains_phrase(&fresh, "uses usage credits and needs a one-time consent")
            || native::contains_phrase(&fresh, "PreModelSwitch")
        {
            return Ok(json!({"applied":false,"supported":true,"reason":MANUAL_CONFIRM}));
        }
    }
    Ok(
        json!({"applied":false,"requested":true,"supported":true,"effort":effort,"reason":"Claude received the effort command, but its native confirmation was not recognized. It will not be resent."}),
    )
}

/// Only output since the command counts, so an older confirmation cannot match. Claude draws
/// this as a transcript row when idle and as a floating note mid-turn.
fn confirmed(fresh: &str, id: &str, label: &str) -> bool {
    if id == "default" {
        return native::contains_phrase(fresh, "Set model to Default")
            || (native::contains_phrase(fresh, "Set model to")
                && native::contains_phrase(fresh, "(default)"))
            || native::contains_phrase(fresh, "Model set to Default");
    }
    let plain = label.strip_suffix(" (recommended)").unwrap_or(label);
    native::contains_phrase(fresh, &format!("Set model to {plain}"))
        || native::contains_phrase(fresh, &format!("Model set to {plain}"))
        || native::contains_phrase(fresh, &format!("Kept model as {plain}"))
}

fn effort_confirmed(fresh: &str, requested: &str) -> Option<String> {
    if native::contains_phrase(fresh, &format!("Set effort level to {requested}")) {
        return Some(requested.to_owned());
    }
    if native::contains_phrase(fresh, &format!("Effort '{requested}' exceeds the cap")) {
        for actual in ["low", "medium", "high", "xhigh", "max"] {
            if native::contains_phrase(fresh, &format!("set to '{actual}' instead")) {
                return Some(actual.to_owned());
            }
        }
    }
    None
}

fn effort_rejected(fresh: &str) -> bool {
    native::contains_phrase(fresh, "Couldn't set effort level:")
        || native::contains_phrase(fresh, "CLAUDE_CODE_EFFORT_LEVEL=")
}

#[cfg(test)]
mod tests;
