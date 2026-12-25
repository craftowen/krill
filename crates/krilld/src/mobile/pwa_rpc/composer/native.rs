//! Codex direct /model argument semantics, from 0.164.0. Unknown layouts fail closed.
use super::{
    Adapter, ChatPollSnapshot, Context, Discovered, Duration, Instant, Live, ResolvedSelection,
    Value, io, json, no_current_model, observe_live_model, read, set, validate_effort,
    validate_model,
};
use crate::session::lock;
use krill_proto::screen::{Flags, Screen};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

pub(super) struct Codex;

const CODEX_CATALOG_TTL: Duration = Duration::from_mins(15);

type FileStamp = Option<(u64, Option<SystemTime>)>;

struct CodexCacheSlot {
    stamps: (FileStamp, FileStamp),
    loaded: Instant,
    catalog: Value,
}

static CODEX_CACHE: Mutex<BTreeMap<PathBuf, CodexCacheSlot>> = Mutex::new(BTreeMap::new());

fn file_stamp(path: &Path) -> FileStamp {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()))
}

pub(super) fn prewarm_codex(context: &Context) {
    let _ = Codex.catalog(context);
}

const BANNER: &str = ">_ OpenAI Codex (v";
const FLOOR: &[u64] = &[0, 164, 0];

/// ponytail: a floor rather than an allowlist, because these CLIs auto-update. A later CLI that
/// changes /model is caught by the composer, echo and confirmation checks, but one that stops
/// recognising /model could receive the text as a prompt. Upgrade path: restore an allowlist.
pub(super) fn at_least(version: &str, floor: &[u64]) -> bool {
    version
        .split('.')
        .map(|part| part.parse().ok())
        .collect::<Option<Vec<u64>>>()
        .is_some_and(|version| version.as_slice() >= floor)
}

fn banner<'a>(row: &'a str, name: &str) -> Option<&'a str> {
    let (art, rest) = row.rsplit_once(name)?;
    let word = rest.split_whitespace().next()?;
    // `)` closes Codex's `(v…)`, so the word claims to be a version even when it does not parse.
    let closed = word.strip_suffix(')');
    (!art.chars().any(char::is_alphanumeric)
        && (closed.is_some() || word.starts_with(|c: char| c.is_ascii_digit())))
    .then_some(closed.unwrap_or(word))
}

/// A banner still on screen must meet `floor`. Absence proves nothing, because startup hook output
/// scrolls the banner away within a second.
pub(super) fn banner_meets(screen: &Screen, name: &str, floor: &[u64]) -> bool {
    (0..screen.rows.len())
        .rev()
        .find_map(|y| banner(&row(screen, y), name).map(str::to_owned))
        .is_none_or(|version| at_least(&version, floor))
}

pub(super) fn has_banner(screen: &Screen, name: &str) -> bool {
    (0..screen.rows.len()).any(|y| banner(&row(screen, y), name).is_some())
}

/// Whitespace-normalized text of wrapped rows, including the NBSP after a prompt.
pub(super) fn words(rows: &[String]) -> String {
    rows.join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Exact matcher for a command wrapped across 1..=4 narrow composer interior rows (with prompt
/// prefix already stripped from row 0). Accepts word wraps (line break at a space) AND mid-word
/// soft/TUI wraps (line break inside a long token such as `/model gemini-pro-orchestrator-neon`
/// on a 36-col screen) while rejecting any forged prefix, suffix, or missing separator.
pub(super) fn wrapped_command_matches(lines: &[String], command: &str) -> bool {
    let expected = command.trim();
    if expected.is_empty() {
        return false;
    }
    if words(lines) == expected {
        return true;
    }
    if lines.len() <= 1 {
        return false;
    }
    let mut rest = expected;
    let mut matched_any = false;
    for raw in lines {
        let seg = raw.trim();
        if seg.is_empty() {
            continue;
        }
        if matched_any {
            rest = rest.strip_prefix(' ').unwrap_or(rest);
        }
        let Some(next) = rest.strip_prefix(seg) else {
            return false;
        };
        rest = next;
        matched_any = true;
    }
    matched_any && rest.is_empty()
}

impl Adapter for Codex {
    fn catalog(&self, context: &Context) -> Value {
        let root = context
            .config
            .clone()
            .unwrap_or_else(|| context.home.join(".codex"));
        let cache_path = root.join("models_cache.json");
        let config_path = root.join("config.toml");
        let stamps = (file_stamp(&cache_path), file_stamp(&config_path));
        {
            let cache = lock(&CODEX_CACHE);
            if let Some(slot) = cache.get(&root)
                && slot.stamps == stamps
                && slot.loaded.elapsed() < CODEX_CATALOG_TTL
            {
                return slot.catalog.clone();
            }
        }
        let mut models = Discovered::default();
        if let Some(cache) = read(&cache_path).and_then(|s| serde_json::from_str::<Value>(&s).ok())
        {
            for model in cache
                .get("models")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .take(512)
            {
                if model
                    .get("visibility")
                    .and_then(Value::as_str)
                    .is_some_and(|v| v != "list")
                {
                    continue;
                }
                if let Some(id) = model.get("slug").and_then(Value::as_str) {
                    models.add(
                        id,
                        model
                            .get("display_name")
                            .and_then(Value::as_str)
                            .unwrap_or(id),
                        Some(model),
                    );
                }
            }
        }
        if let Some(config) =
            read(&config_path).and_then(|s| toml::from_str::<toml::Table>(&s).ok())
        {
            if let Some(id) = config.get("model").and_then(toml::Value::as_str) {
                models.add(id, id, None);
            }
            for profile in config
                .get("profiles")
                .and_then(toml::Value::as_table)
                .into_iter()
                .flat_map(|p| p.values())
                .take(128)
            {
                if let Some(id) = profile.get("model").and_then(toml::Value::as_str) {
                    models.add(id, id, None);
                }
            }
        }
        let catalog = models.into_catalog("codex", "This running Codex session does not expose a verified model control connection. Discovered models are from local configuration/cache; no model was changed.");
        let mut cache = lock(&CODEX_CACHE);
        if cache.len() >= 16 && !cache.contains_key(&root) {
            cache.pop_first();
        }
        cache.insert(
            root,
            CodexCacheSlot {
                stamps,
                loaded: Instant::now(),
                catalog: catalog.clone(),
            },
        );
        catalog
    }

    fn control(&self, _context: &Context, live: &Live<'_>, models: &mut Value) {
        match live.tap() {
            Ok(tap) => {
                let (screen, _, _) = tap.capture();
                if has_native_ui(models, &screen) {
                    set(models, "supported", true.into());
                    super::remove(models, "reason");
                    super::remove(models, "note");
                    if let Some(current) = observed_model(models, &screen)
                        .or_else(|| banner_model(models, &screen).map(|(id, _)| id))
                    {
                        set(models, "current", current.into());
                    }
                } else {
                    set(models, "reason", "Wait for an idle Codex chat with an empty native composer. Direct model control needs Codex 0.164.0 or later.".into());
                }
            }
            Err(error) => set(
                models,
                "reason",
                super::super::sanitize_tap_reason(&error).into(),
            ),
        }
    }

    fn has_native_authority(&self, context: &Context, live: &Live<'_>) -> bool {
        let Ok(tap) = live.tap() else {
            return false;
        };
        let (screen, _, _) = tap.capture();
        has_native_ui(&self.catalog(context), &screen)
    }

    fn resolve_model_selection(
        &self,
        context: &Context,
        _live: &Live<'_>,
        model: &str,
        effort: Option<&str>,
    ) -> io::Result<ResolvedSelection> {
        let catalog = context.models();
        validate_model(&catalog, model)?;
        validate_effort(&catalog, model, effort)?;
        let item = catalog
            .get("items")
            .and_then(Value::as_array)
            .and_then(|items| {
                items
                    .iter()
                    .find(|item| item.get("id").and_then(Value::as_str) == Some(model))
            });
        let label = item
            .and_then(|i| i.get("label").and_then(Value::as_str))
            .map(str::to_owned);
        let has_efforts = item.is_some_and(|i| {
            i.get("efforts")
                .and_then(Value::as_array)
                .is_some_and(|levels| !levels.is_empty())
                || i.get("default_effort").and_then(Value::as_str).is_some()
        });
        Ok(ResolvedSelection {
            model: Some(model.to_owned()),
            label,
            effort: effort.map(str::to_owned),
            clear_effort: effort.is_none() && !has_efforts,
        })
    }

    fn resolve_effort_selection(
        &self,
        context: &Context,
        live: &Live<'_>,
        fallback_model: Option<&str>,
        effort: &str,
    ) -> io::Result<ResolvedSelection> {
        let catalog = context.models();
        let screen_model = live.screen().as_ref().and_then(|screen| {
            observed_model(&catalog, screen)
                .or_else(|| banner_model(&catalog, screen).map(|(id, _)| id))
        });
        let model = screen_model
            .or_else(|| fallback_model.map(str::to_owned))
            .ok_or_else(no_current_model)?;
        self.resolve_model_selection(context, live, &model, Some(effort))
    }

    fn set_model(
        &self,
        context: &Context,
        live: &Live<'_>,
        model: &str,
        effort: Option<&str>,
    ) -> io::Result<Value> {
        let catalog = context.models();
        validate_model(&catalog, model)?;
        validate_effort(&catalog, model, effort)?;
        let tap = live.tap()?;
        let _composer_turn = tap.lock_composer_turn();
        Self::set_model_locked(&catalog, live, &tap, model, effort)
    }

    fn set_effort(&self, context: &Context, live: &Live<'_>, effort: &str) -> io::Result<Value> {
        let tap = live.tap()?;
        let _composer_turn = tap.lock_composer_turn();
        let mut catalog = context.models();
        self.control(context, live, &mut catalog);
        let model = catalog
            .get("current")
            .and_then(Value::as_str)
            .ok_or_else(no_current_model)?
            .to_owned();
        validate_model(&catalog, &model)?;
        validate_effort(&catalog, &model, Some(effort))?;
        Self::set_model_locked(&catalog, live, &tap, &model, Some(effort))
    }

    fn observe(
        &self,
        _context: &Context,
        live: &Live<'_>,
        catalog: &Value,
        _snapshot: &ChatPollSnapshot,
        status: &mut Value,
    ) {
        if let Some(screen) = live.screen() {
            observe_screen_into(catalog, &screen, status);
        }
        let supported = status
            .get("supported")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let active_model = status.get("model").and_then(Value::as_str);
        let active_model_has_efforts = active_model.is_none_or(|model_id| {
            catalog
                .get("items")
                .and_then(Value::as_array)
                .and_then(|items| {
                    items
                        .iter()
                        .find(|item| item.get("id").and_then(Value::as_str) == Some(model_id))
                })
                .is_none_or(|item| {
                    item.get("efforts")
                        .and_then(Value::as_array)
                        .is_some_and(|levels| !levels.is_empty())
                        || item.get("default_effort").and_then(Value::as_str).is_some()
                })
        });
        set(
            status,
            "effort_supported",
            (supported && active_model_has_efforts).into(),
        );
    }
}

impl Codex {
    fn set_model_locked(
        catalog: &Value,
        live: &Live<'_>,
        tap: &crate::session::Tap,
        model: &str,
        effort: Option<&str>,
    ) -> io::Result<Value> {
        let (before, revision, seq) = tap.capture();
        if !idle(&before) {
            return Err(io::Error::other(
                "Wait for an idle Codex 0.164.0 or later chat with an empty native composer",
            ));
        }
        if observed_model(catalog, &before).as_deref() == Some(model)
            && effort.is_none_or(|effort| self::effort(&before).as_deref() == Some(effort))
        {
            return Ok(
                json!({"applied":true,"supported":true,"model":model,"effort":effort,"already_selected":true}),
            );
        }
        let command = effort.map_or_else(
            || format!("/model {model}"),
            |effort| format!("/model {model} --reasoning={effort}"),
        );
        let working = live.working();
        let (revision, seq) = super::command_waiting(
            tap,
            working,
            revision.0,
            seq.0,
            command.as_bytes(),
            idle,
            |screen, pasted| {
                verified(screen) && composer(screen, pasted.then_some(command.as_str()))
            },
        )?;
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(25));
            let (screen, observed, _) = tap.capture();
            let settled = composer(&screen, None)
                && observed_model(catalog, &screen).as_deref() == Some(model)
                && latest_confirmation(&screen, model)
                && fresh_confirmation(tap, seq, model)
                && effort.is_none_or(|effort| self::effort(&screen).as_deref() == Some(effort));
            // Codex hides its cursor while it streams, so only fresh output can confirm mid-turn.
            if observed.0 > revision
                && (settled || working && streamed_confirmation(tap, seq, model, effort))
            {
                return Ok(json!({"applied":true,"supported":true,"model":model,"effort":effort}));
            }
        }
        Ok(
            json!({"applied":false,"supported":true,"reason":"Codex received the model command, but its session-only change was not confirmed. Check the chat; the command will not be resent."}),
        )
    }
}

fn observe_screen_into(catalog: &Value, screen: &Screen, status: &mut Value) {
    let banner = verified(screen)
        .then(|| banner_model(catalog, screen))
        .flatten();
    if idle(screen) {
        if let Some(model) =
            observed_model(catalog, screen).or_else(|| banner.as_ref().map(|(id, _)| id.clone()))
        {
            observe_live_model(status, &model);
        }
        if let Some(effort) = effort(screen).or_else(|| banner.and_then(|(_, e)| e)) {
            set(status, "effort", effort.into());
        }
    } else if verified(screen) {
        if status.get("model").and_then(Value::as_str).is_none()
            && let Some((id, _)) = banner.as_ref()
        {
            observe_live_model(status, id);
        }
        if status.get("effort").and_then(Value::as_str).is_none()
            && let Some((_, Some(effort))) = banner
        {
            set(status, "effort", effort.into());
        }
    }
}

fn idle(screen: &Screen) -> bool {
    verified(screen) && composer(screen, None)
}

fn row_wraps(screen: &Screen, y: usize) -> bool {
    screen
        .rows
        .get(y)
        .and_then(|cells| cells.last())
        .is_some_and(|cell| cell.flags.contains(krill_proto::screen::Flags::WRAPLINE))
}

fn wrapped_row(screen: &Screen, start_y: usize) -> String {
    let lines = screen.rows.len();
    let mut joined = String::new();
    let mut y = start_y;
    let max_y = start_y.saturating_add(4).min(lines);
    while y < max_y {
        if row_wraps(screen, y) {
            if let Some(cells) = screen.rows.get(y) {
                for cell in cells {
                    if !cell.flags.contains(krill_proto::screen::Flags::SPACER) {
                        joined.push(cell.ch);
                        joined.extend(cell.zerowidth.iter().copied());
                    }
                }
            }
            y += 1;
        } else {
            joined.push_str(&row(screen, y));
            break;
        }
    }
    joined
}

fn starts_with_token(haystack: &str, token: &str) -> bool {
    !token.is_empty()
        && haystack.strip_prefix(token).is_some_and(|rest| {
            rest.is_empty() || rest.starts_with(char::is_whitespace) || rest.starts_with('·')
        })
}

fn match_model_prefix(models: &Value, text: &str) -> Option<(String, usize)> {
    let head = text.trim_start().to_ascii_lowercase();
    models
        .get("items")?
        .as_array()?
        .iter()
        .filter_map(|item| {
            let label = item.get("label")?.as_str()?;
            let id = item.get("id")?.as_str()?;
            let label_len =
                starts_with_token(&head, &label.to_ascii_lowercase()).then_some(label.len());
            let id_len = starts_with_token(&head, &id.to_ascii_lowercase()).then_some(id.len());
            label_len.max(id_len).map(|len| (id.to_owned(), len))
        })
        .max_by_key(|(_, len)| *len)
}

fn observed_model(models: &Value, screen: &Screen) -> Option<String> {
    let footer_y = composer_bounds(screen, None).map_or_else(
        || usize::from(screen.cursor.line) + 2,
        |(_, blank_y)| blank_y + 1,
    );
    let footer = wrapped_row(screen, footer_y);
    match_model_prefix(models, &footer).map(|(id, _)| id)
}

fn banner_model(models: &Value, screen: &Screen) -> Option<(String, Option<String>)> {
    let lines = screen.rows.len();
    let banner_y = (0..lines).find(|&y| row(screen, y).contains(BANNER))?;
    for y in (banner_y + 1)..=(banner_y + 6).min(lines.saturating_sub(1)) {
        let text = wrapped_row(screen, y);
        let inner = text
            .trim()
            .trim_start_matches(['│', '┃'])
            .trim_end_matches(['│', '┃'])
            .trim();
        let Some(prefix) = inner.get(..6).filter(|p| p.eq_ignore_ascii_case("model:")) else {
            continue;
        };
        let Some(rest) = inner.get(prefix.len()..).map(str::trim_start) else {
            continue;
        };
        if let Some((id, matched_len)) = match_model_prefix(models, rest) {
            let after = rest.get(matched_len..).unwrap_or("").trim_start();
            let before_slash = after.split('/').next().unwrap_or("");
            let effort = before_slash
                .split_whitespace()
                .map(str::to_ascii_lowercase)
                .find(|word| super::valid_effort(word));
            return Some((id, effort));
        }
    }
    None
}

pub(super) fn border(screen: &Screen, y: usize) -> bool {
    let row = row(screen, y);
    row.chars().count() >= 20 && row.chars().all(|c| c == '─')
}

pub(super) fn row(screen: &Screen, y: usize) -> String {
    screen
        .rows
        .get(y)
        .into_iter()
        .flatten()
        .map(|c| c.ch)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

fn verified(screen: &Screen) -> bool {
    banner_meets(screen, BANNER, FLOOR)
}

fn has_codex_composer(screen: &Screen) -> bool {
    let start = screen.rows.len().saturating_sub(14);
    (start..screen.rows.len()).any(|y| {
        screen.rows.get(y).is_some_and(|cells| {
            matches!(
                cells.as_slice(),
                [first, second, ..]
                    if first.ch == '›'
                        && first.flags.contains(Flags::BOLD)
                        && second.ch == ' '
            )
        }) && (1..=3).any(|off| wrapped_row(screen, y + off).contains(" · "))
    })
}

fn has_native_ui(catalog: &Value, screen: &Screen) -> bool {
    verified(screen)
        && (composer(screen, None)
            || has_codex_composer(screen)
            || observed_model(catalog, screen).is_some()
            || banner_model(catalog, screen).is_some()
            || has_banner(screen, BANNER)
            || krill_proto::screen::prompt::detect(&screen.rows).is_some())
}

fn effort(screen: &Screen) -> Option<String> {
    let footer_y = composer_bounds(screen, None).map_or_else(
        || usize::from(screen.cursor.line) + 2,
        |(_, blank_y)| blank_y + 1,
    );
    let footer = wrapped_row(screen, footer_y);
    let (model, _) = footer.split_once(" · ")?;
    let mut words = model.split_whitespace();
    words.next()?;
    words
        .rev()
        .map(str::to_ascii_lowercase)
        .find(|effort| super::valid_effort(effort))
}

fn codex_span_end(screen: &Screen, y: usize) -> Option<usize> {
    let rows = screen.rows.len();
    if y == 0 || !row(screen, y - 1).trim().is_empty() {
        return None;
    }
    let max_end = y.saturating_add(4).min(rows.saturating_sub(2));
    for end_y in (y + 1)..=max_end {
        if row(screen, end_y).trim().is_empty() {
            if wrapped_row(screen, end_y + 1).contains(" · ") {
                return Some(end_y);
            }
            return None;
        }
    }
    None
}

fn codex_row_matches(
    screen: &Screen,
    y: usize,
    command: Option<&str>,
    check_cursor_col: bool,
) -> Option<usize> {
    let cells = screen.rows.get(y)?;
    if cells
        .first()
        .is_none_or(|c| c.ch != '›' || !c.flags.contains(Flags::BOLD))
        || cells.get(1).is_none_or(|c| c.ch != ' ')
    {
        return None;
    }
    let end_y = codex_span_end(screen, y)?;
    for r in y..end_y {
        let r_cells = screen.rows.get(r)?;
        if !r_cells.iter().all(|c| c.zerowidth.is_empty()) {
            return None;
        }
    }
    let single_line = end_y == y + 1;
    let cursor_y = usize::from(screen.cursor.line);
    if let Some(command) = command {
        if !cells.iter().skip(2).all(|c| !c.flags.contains(Flags::DIM)) {
            return None;
        }
        for r in (y + 1)..end_y {
            let r_cells = screen.rows.get(r)?;
            if r_cells.iter().any(|c| c.flags.contains(Flags::DIM)) {
                return None;
            }
        }
        if single_line {
            let matched = row(screen, y) == format!("› {command}")
                && (!check_cursor_col || usize::from(screen.cursor.column) == command.len() + 2);
            return matched.then_some(end_y);
        }
        if check_cursor_col && !(y..end_y).contains(&cursor_y) {
            return None;
        }
        let mut lines = Vec::with_capacity(end_y - y);
        let first_row = row(screen, y);
        let first = first_row
            .strip_prefix("› ")
            .or_else(|| first_row.strip_prefix('›'))?;
        lines.push(first.to_owned());
        for r in (y + 1)..end_y {
            lines.push(row(screen, r));
        }
        wrapped_command_matches(&lines, command).then_some(end_y)
    } else {
        if check_cursor_col && (cursor_y != y || screen.cursor.column != 2) {
            return None;
        }
        if !cells
            .iter()
            .skip(2)
            .all(|c| c.ch.is_whitespace() || c.flags.contains(Flags::DIM))
        {
            return None;
        }
        for r in (y + 1)..end_y {
            let r_cells = screen.rows.get(r)?;
            if !r_cells
                .iter()
                .all(|c| c.ch.is_whitespace() || c.flags.contains(Flags::DIM))
            {
                return None;
            }
        }
        Some(end_y)
    }
}

fn composer_bounds(screen: &Screen, command: Option<&str>) -> Option<(usize, usize)> {
    if krill_proto::screen::prompt::detect(&screen.rows).is_some() {
        return None;
    }
    let cursor_y = usize::from(screen.cursor.line);
    if screen.cursor.visible && cursor_y < screen.rows.len() {
        let min_y = cursor_y.saturating_sub(3);
        for y in (min_y..=cursor_y).rev() {
            if screen
                .rows
                .get(y)
                .and_then(|cells| cells.first())
                .is_some_and(|c| c.ch == '›' && c.flags.contains(Flags::BOLD))
            {
                if codex_span_end(screen, y).is_some_and(|end_y| cursor_y < end_y) {
                    return codex_row_matches(screen, y, command, true).map(|end_y| (y, end_y));
                }
                if y == cursor_y {
                    return None;
                }
            }
        }
    }
    // Codex hides its hardware cursor while streaming a turn; scan the bottom viewport for the
    // bordered `› ` composer above the ` · ` footer so mid-turn `/model` works without waiting.
    let start = screen.rows.len().saturating_sub(14);
    (start..screen.rows.len())
        .rev()
        .find_map(|y| codex_row_matches(screen, y, command, false).map(|end_y| (y, end_y)))
}

fn composer_line(screen: &Screen, command: Option<&str>) -> Option<usize> {
    composer_bounds(screen, command).map(|(y, _)| y)
}

fn composer(screen: &Screen, command: Option<&str>) -> bool {
    composer_line(screen, command).is_some()
}

#[cfg(test)]
fn confirmations(screen: &Screen, id: &str) -> usize {
    let prefix = format!("• Model changed to {id} ");
    let mut count = 0;
    let mut line = String::new();
    for cells in screen.rows.iter().take(usize::from(screen.cursor.line)) {
        let wrapped = cells
            .last()
            .is_some_and(|c| c.flags.contains(Flags::WRAPLINE));
        let text: String = cells.iter().map(|c| c.ch).collect();
        line.push_str(if wrapped { &text } else { text.trim_end() });
        if !wrapped {
            count +=
                usize::from(line.starts_with(&prefix) && line.ends_with(" for this session only"));
            line.clear();
        }
    }
    count
}

pub(super) fn fresh_text(tap: &crate::session::Tap, from: u64) -> String {
    const CHUNK: usize = 64 * 1024;
    const MAX_BYTES: usize = 512 * 1024;
    let mut pos = from;
    let mut bytes = Vec::new();
    for _ in 0..16 {
        match tap.read(pos, CHUNK) {
            crate::session::Read::Bytes(chunk) => {
                if chunk.is_empty() {
                    break;
                }
                let take = chunk.len().min(MAX_BYTES.saturating_sub(bytes.len()));
                bytes.extend_from_slice(chunk.get(..take).unwrap_or_default());
                pos = pos.saturating_add(u64::try_from(take).unwrap_or(u64::MAX));
                if bytes.len() >= MAX_BYTES || chunk.len() < CHUNK {
                    break;
                }
            }
            crate::session::Read::Disk { to } => {
                if to <= pos {
                    break;
                }
                pos = to;
            }
            crate::session::Read::Idle(_) => break,
        }
    }
    plain(&bytes)
}

fn plain(bytes: &[u8]) -> String {
    crate::term::printed_text(bytes)
}

pub(super) fn contains_phrase(output: &str, phrase: &str) -> bool {
    // Native renderers may position each word with CSI column moves instead of printing spaces.
    // The current screen still supplies exact target/layout authority; this only checks fresh text.
    output
        .split_whitespace()
        .collect::<String>()
        .contains(&phrase.split_whitespace().collect::<String>())
}

fn fresh_confirmation(tap: &crate::session::Tap, from: u64, id: &str) -> bool {
    let output = fresh_text(tap, from);
    contains_phrase(&output, &format!("Model changed to {id} "))
        && contains_phrase(&output, "for this session only")
}

/// Reads from the newest bullet down. Below it can sit the acknowledgment's own wrapped tail and
/// the right-aligned rate-limit warning Codex pins above the composer.
fn streamed_confirmation(
    tap: &crate::session::Tap,
    from: u64,
    id: &str,
    effort: Option<&str>,
) -> bool {
    confirms_change(&fresh_text(tap, from), id, effort)
}

fn confirms_change(output: &str, id: &str, effort: Option<&str>) -> bool {
    let change = format!("Model changed to {id}");
    contains_phrase(
        output,
        &effort.map_or_else(
            || format!("{change} "),
            |effort| format!("{change} {effort} "),
        ),
    )
}

fn latest_confirmation(screen: &Screen, id: &str) -> bool {
    let base = composer_line(screen, None).unwrap_or_else(|| usize::from(screen.cursor.line));
    let rows: Vec<_> = (0..base).map(|y| row(screen, y)).collect();
    let Some(text) = rows
        .iter()
        .rposition(|row| row.starts_with('•'))
        .and_then(|newest| rows.get(newest..))
        .map(words)
    else {
        return false;
    };
    text.starts_with(&format!("• Model changed to {id} "))
        && text.contains(" for this session only")
}

#[cfg(test)]
mod tests {
    use super::*;
    use krill_proto::screen::{Cell, Cursor};
    #[test]
    fn streamed_output_confirms_the_requested_model_and_effort_only() {
        let output = "234\n• Model changed to gpt-luna high for this session only\n235";
        assert!(confirms_change(output, "gpt-luna", None));
        assert!(confirms_change(output, "gpt-luna", Some("high")));
        assert!(!confirms_change(output, "gpt-luna", Some("low")));
        assert!(!confirms_change("/model gpt-luna", "gpt-luna", None));
    }

    #[test]
    fn cursor_positioned_words_are_fresh_confirmation_text() {
        let printed = plain(b"\x1b[2GSet\x1b[6Gmodel\x1b[12Gto\x1b[15GOpus\x1b[20G5.5");
        assert!(contains_phrase(&printed, "Set model to"));
        assert!(!contains_phrase(&printed, "Model changed to"));
        assert!(!contains_phrase("unrelated output", "Set model to"));
    }
    fn screen(draft: &str) -> Screen {
        let lines = [
            ">_ OpenAI Codex (v0.164.0)",
            "",
            "› ",
            "",
            "  Actual model default · /workspace",
        ];
        let mut screen = Screen {
            cols: 80,
            lines: 5,
            rows: lines
                .iter()
                .map(|s| {
                    s.chars()
                        .map(|ch| Cell {
                            ch,
                            ..Cell::default()
                        })
                        .collect()
                })
                .collect(),
            cursor: Cursor {
                line: 2,
                column: 2,
                visible: true,
            },
            ..Screen::default()
        };
        screen.rows[2][0].flags = Flags::BOLD;
        screen.rows[2].extend(draft.chars().map(|ch| Cell {
            ch,
            ..Cell::default()
        }));
        screen
    }
    #[test]
    fn draft_cursor_and_styles_are_required() {
        let mut s = screen("Ask Codex to do anything");
        assert!(!composer(&s, None));
        for c in s.rows[2].iter_mut().skip(2) {
            c.flags = Flags::DIM;
        }
        assert!(composer(&s, None));
        s.cursor.column = 3;
        assert!(!composer(&s, None));
        let mut draft = screen("/model actual-model");
        draft.cursor.column = 21;
        assert!(!composer(&draft, None));
        assert!(composer(&draft, Some("/model actual-model")));
        assert!(!composer(&draft, Some("/model forged")));
    }
    #[test]
    fn acknowledgment_must_match_exact_id_and_session_only_semantics() {
        let mut s = screen("");
        s.rows.insert(
            0,
            "• Model changed to actual-model medium for this session only"
                .chars()
                .map(|ch| Cell {
                    ch,
                    ..Cell::default()
                })
                .collect(),
        );
        assert_eq!(confirmations(&s, "actual-model"), 1);
        assert_eq!(confirmations(&s, "actual"), 0);
        assert_eq!(confirmations(&s, "forged"), 0);
    }

    #[test]
    fn repeated_model_confirmation_does_not_depend_on_viewport_counts() {
        let output =
            plain(b"\x1b[32mModel changed to actual-model medium for this session only\x1b[0m");
        assert!(output.contains("Model changed to actual-model "));
        // An old identical acknowledgment may leave the viewport as this new one enters.
        // The backend uses this command's raw seq plus the actual live model footer instead of count growth.
        let stale = plain(b"\x1b[2Jmodel selector closed");
        assert!(!stale.contains("Model changed to actual-model "));
        let ack_a = "• Model changed to model-a medium for this session only";
        let ack_b = "• Model changed to model-b medium for this session only";
        let mut before = screen("");
        before.rows[0] = ack_a
            .chars()
            .map(|ch| Cell {
                ch,
                ..Cell::default()
            })
            .collect();
        before.rows[1] = ack_b
            .chars()
            .map(|ch| Cell {
                ch,
                ..Cell::default()
            })
            .collect();
        let mut after = before.clone();
        after.rows.swap(0, 1);
        assert_eq!(
            confirmations(&before, "model-a"),
            confirmations(&after, "model-a")
        );
        assert!(!latest_confirmation(&before, "model-a"));
        assert!(latest_confirmation(&after, "model-a"));
    }
    /// Rows `above` the 0.166.0 composer and footer.
    fn composer_below(above: &[&str]) -> Screen {
        let mut screen = screen("");
        let at = above.len();
        screen.rows.splice(
            0..2,
            above.iter().map(|line| {
                line.chars()
                    .map(|ch| Cell {
                        ch,
                        ..Cell::default()
                    })
                    .collect::<Vec<_>>()
            }),
        );
        screen.cursor.line = u16::try_from(at).unwrap();
        screen
    }
    #[test]
    fn versions_compare_numerically_and_unparsable_fails_closed() {
        for version in ["0.164.0", "0.166.0", "0.1000.0", "0.164.0.1", "1.0.0"] {
            assert!(at_least(version, &[0, 164, 0]), "{version}");
        }
        for version in [
            "0.163.9",
            "0.99.0",
            "0.164",
            "",
            "v0.166.0",
            "0.166.0-alpha.1",
            "0..1",
        ] {
            assert!(!at_least(version, &[0, 164, 0]), "{version}");
        }
    }
    #[test]
    fn a_banner_on_screen_must_meet_the_floor_and_absence_passes() {
        let idle_below = |line: &str| {
            let mut s = screen("");
            s.rows[0] = line
                .chars()
                .map(|ch| Cell {
                    ch,
                    ..Cell::default()
                })
                .collect();
            idle(&s)
        };
        assert!(idle_below(""), "a banner scrolled off the screen passes");
        assert!(idle_below("  >_ OpenAI Codex (v0.164.0)"));
        assert!(idle_below("  >_ OpenAI Codex (v0.166.0)"));
        assert!(idle_below("  >_ OpenAI Codex (v1.0.0)"));
        assert!(!idle_below("  >_ OpenAI Codex (v0.163.9)"));
        for unparsable in ["0.167.0-alpha.1", "next", ""] {
            let line = format!("  >_ OpenAI Codex (v{unparsable})");
            assert!(!idle_below(&line), "{line}");
        }
        assert!(
            idle_below("Compared with >_ OpenAI Codex (v0.1.0)"),
            "prose is not a banner"
        );
    }
    #[test]
    fn the_pinned_rate_limit_warning_does_not_hide_the_acknowledgment() {
        let warning = "                                                                     ⚠ 5h limit: 22% left · /status";
        let s = composer_below(&[
            "  >_ OpenAI Codex (v0.166.0)",
            "⚠ Heads up, you have less than 25% of your 5h limit left. Run /status for a breakdown.",
            "",
            "• Model changed to gpt-6.1-sol low for this session only",
            warning,
            "",
        ]);
        assert!(composer(&s, None));
        assert!(latest_confirmation(&s, "gpt-6.1-sol"));
        assert!(!latest_confirmation(&s, "gpt-6"));
    }
    #[test]
    fn an_acknowledgment_wrapped_by_a_narrow_terminal_is_recognized() {
        let s = composer_below(&[
            "• Model changed to gpt-6.1-sol low for this",
            "session only",
            "                         ⚠ 5h limit: 22% left",
            "",
        ]);
        assert!(latest_confirmation(&s, "gpt-6.1-sol"));
    }
    #[test]
    fn newer_output_outranks_an_older_acknowledgment() {
        let s = composer_below(&[
            "• Model changed to gpt-6.1-sol low for this session only",
            "• Done",
            "",
        ]);
        assert!(!latest_confirmation(&s, "gpt-6.1-sol"));
    }
    #[test]
    fn effort_is_read_from_the_verified_native_footer_only() {
        let mut current = screen("");
        current.rows[4] = "  Actual model xhigh · /workspace"
            .chars()
            .map(|ch| Cell {
                ch,
                ..Cell::default()
            })
            .collect();
        assert_eq!(effort(&current).as_deref(), Some("xhigh"));
        current.rows[4] = "arbitrary assistant response high"
            .chars()
            .map(|ch| Cell {
                ch,
                ..Cell::default()
            })
            .collect();
        assert!(effort(&current).is_none());
    }
    #[test]
    fn observed_model_handles_wrapped_footer_and_case_insensitive_ids() {
        let catalog = serde_json::json!({
            "items": [
                {"id": "gpt-5.4", "label": "GPT-5.4"},
                {"id": "gpt-5.4-codex", "label": "GPT-5.4-Codex"}
            ]
        });
        let mut s = screen("");
        s.cursor.line = 1;
        let to_cells = |text: &str, wraps: bool| -> Vec<Cell> {
            let mut cells: Vec<Cell> = text
                .chars()
                .map(|ch| Cell {
                    ch,
                    ..Cell::default()
                })
                .collect();
            if wraps && let Some(last) = cells.last_mut() {
                last.flags |= krill_proto::screen::Flags::WRAPLINE;
            }
            cells
        };
        s.rows[3] = to_cells("  gpt-5.4-", true);
        s.rows[4] = to_cells("codex xhigh · 100% left", false);
        assert_eq!(
            observed_model(&catalog, &s).as_deref(),
            Some("gpt-5.4-codex")
        );
        assert_eq!(effort(&s).as_deref(), Some("xhigh"));

        s.rows[3] = to_cells("  GPT-5.4·100% left", false);
        s.rows[4].clear();
        assert_eq!(observed_model(&catalog, &s).as_deref(), Some("gpt-5.4"));
        assert!(effort(&s).is_none());
    }
    #[test]
    fn banner_model_reads_startup_box_and_effort() {
        let catalog = serde_json::json!({
            "items": [
                {"id": "gpt-5.4", "label": "GPT-5.4"}
            ]
        });
        let s = composer_below(&[
            "╭──────────────────────────────────╮",
            "│ >_ OpenAI Codex (v0.166.0)       │",
            "│                                  │",
            "│ model:     gpt-5.4 high /model   │",
            "│ directory: ~/repo                │",
            "╰──────────────────────────────────╯",
        ]);
        assert_eq!(
            banner_model(&catalog, &s),
            Some(("gpt-5.4".to_owned(), Some("high".to_owned())))
        );
    }
    #[test]
    fn waiting_screen_observation_populates_missing_banner_without_overwriting() {
        let catalog = serde_json::json!({
            "items": [
                {"id": "gpt-5.4", "label": "GPT-5.4"},
                {"id": "gpt-5.4-mini", "label": "GPT-5.4-Mini"}
            ]
        });
        let prompt_screen = composer_below(&[
            "╭──────────────────────────────────╮",
            "│ >_ OpenAI Codex (v0.166.0)       │",
            "│ model:     gpt-5.4 high /model   │",
            "╰──────────────────────────────────╯",
            "Approve running cargo test?",
        ]);
        let mut status = serde_json::json!({
            "agent": "codex",
            "supported": true,
            "model": null,
            "effort": null
        });
        observe_screen_into(&catalog, &prompt_screen, &mut status);
        assert_eq!(status["model"], "gpt-5.4");
        assert_eq!(status["effort"], "high");

        let mut existing = serde_json::json!({
            "agent": "codex",
            "supported": true,
            "model": "gpt-5.4-mini",
            "effort": "low"
        });
        observe_screen_into(&catalog, &prompt_screen, &mut existing);
        assert_eq!(existing["model"], "gpt-5.4-mini");
        assert_eq!(existing["effort"], "low");
    }
    #[test]
    fn fast_mode_badge_in_footer_does_not_mask_model_or_effort() {
        let catalog = serde_json::json!({
            "items": [
                {"id": "gpt-6.2-sol", "label": "GPT-6.2-Sol"}
            ]
        });
        let make = |footer: &str| {
            let mut s = screen("");
            s.rows[4] = footer
                .chars()
                .map(|ch| Cell {
                    ch,
                    ..Cell::default()
                })
                .collect();
            s
        };
        let medium_fast = make("  GPT-6.2-Sol medium fast · main · Context 0% used");
        assert_eq!(
            observed_model(&catalog, &medium_fast).as_deref(),
            Some("gpt-6.2-sol")
        );
        assert_eq!(effort(&medium_fast).as_deref(), Some("medium"));

        let high_fast =
            make("  GPT-6.2-Sol high fast · main · Context 0% used · 5h 0% left · weekly 22% left");
        assert_eq!(
            observed_model(&catalog, &high_fast).as_deref(),
            Some("gpt-6.2-sol")
        );
        assert_eq!(effort(&high_fast).as_deref(), Some("high"));

        let plain_xhigh = make("  GPT-6.2-Sol xhigh · main");
        assert_eq!(
            observed_model(&catalog, &plain_xhigh).as_deref(),
            Some("gpt-6.2-sol")
        );
        assert_eq!(effort(&plain_xhigh).as_deref(), Some("xhigh"));

        let fast_only = make("  GPT-6.2-Sol fast · main · Context 0% used");
        assert_eq!(
            observed_model(&catalog, &fast_only).as_deref(),
            Some("gpt-6.2-sol")
        );
        assert!(effort(&fast_only).is_none());
    }

    #[test]
    fn hidden_cursor_while_streaming_still_finds_empty_codex_composer_and_rejects_live_prompts() {
        let mut hidden = screen("");
        hidden.cursor.visible = false;
        hidden.cursor.line = 0;
        hidden.cursor.column = 0;
        assert!(
            composer(&hidden, None),
            "Codex hides the hardware cursor while streaming; empty bottom composer must still be recognized"
        );
        assert_eq!(composer_line(&hidden, None), Some(2));

        let mut hidden_draft = screen("still typing");
        hidden_draft.cursor.visible = false;
        hidden_draft.cursor.line = 0;
        assert!(
            !composer(&hidden_draft, None),
            "non-empty draft must still be rejected when cursor is hidden"
        );

        let mut hidden_prompt = composer_below(&["Do you want to proceed?", "› 1. Yes", "  2. No"]);
        hidden_prompt.cursor.visible = false;
        assert!(
            !composer(&hidden_prompt, None),
            "live numbered prompt must not be treated as a ready composer"
        );
        let empty_catalog = serde_json::json!({"items": []});
        assert!(
            has_native_ui(&empty_catalog, &hidden_draft),
            "Codex composer with draft still authorizes queued model selection"
        );
        assert!(
            !has_native_ui(&empty_catalog, &Screen::default()),
            "blank/mock shell screen must not authorize Codex model control"
        );
    }

    #[test]
    fn narrow_mobile_wrapped_codex_command_matches_up_to_four_lines() {
        let make_wrapped = |rows_in: &[&str], cursor: (u16, u16), visible: bool| -> Screen {
            let mut s = Screen {
                cols: 36,
                lines: u16::try_from(rows_in.len()).unwrap(),
                rows: rows_in
                    .iter()
                    .map(|line| {
                        line.chars()
                            .map(|ch| Cell {
                                ch,
                                ..Cell::default()
                            })
                            .collect()
                    })
                    .collect(),
                cursor: Cursor {
                    line: cursor.0,
                    column: cursor.1,
                    visible,
                },
                ..Screen::default()
            };
            if let Some(first_cell) = s.rows.get_mut(2).and_then(|r| r.first_mut()) {
                first_cell.flags = Flags::BOLD;
            }
            s
        };

        let cmd = "/model gpt-5.4 --reasoning=xhigh";
        // Word-wrapped across 2 interior rows with visible cursor on row 3.
        let word_wrap = make_wrapped(
            &[
                ">_ OpenAI Codex (v0.164.0)",
                "",
                "› /model gpt-5.4",
                "  --reasoning=xhigh",
                "",
                "  gpt-5.4 high · /workspace",
            ],
            (3, 19),
            true,
        );
        assert!(composer(&word_wrap, Some(cmd)));
        assert!(!composer(
            &word_wrap,
            Some("/model gpt-5.4 --reasoning=low")
        ));
        assert!(!composer(&word_wrap, None));

        // Mid-word wrapped across 3 interior rows while streaming (hidden cursor).
        let mid_wrap = make_wrapped(
            &[
                ">_ OpenAI Codex (v0.164.0)",
                "",
                "› /model gpt-5.4",
                "  --reason",
                "  ing=xhigh",
                "",
                "  gpt-5.4 high · /workspace",
            ],
            (0, 0),
            false,
        );
        assert!(composer(&mid_wrap, Some(cmd)));

        // Dimmed continuation row must fail closed.
        let mut dim_cont = word_wrap.clone();
        for c in &mut dim_cont.rows[3] {
            c.flags = Flags::DIM;
        }
        assert!(!composer(&dim_cont, Some(cmd)));
    }
}
