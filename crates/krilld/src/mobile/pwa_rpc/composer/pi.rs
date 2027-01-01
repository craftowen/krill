//! Pi CLI model & thinking-level discovery and live `/model` + `/thinking` control.
//! `pi --list-models` runs on a background thread, never on the polled status path.
use super::{
    Adapter, ChatPollSnapshot, Context, Duration, Instant, Live, ResolvedSelection, Value, io,
    json, native, no_current_model, observe_live_model, read, set, valid_effort, valid_id,
};
use crate::session::lock;
use krill_proto::bots::{BotAgentModel, BotAgentModels};
use krill_proto::os::ffi::OsStrExt as _;
use krill_proto::screen::Screen;
use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};

const TTL: Duration = Duration::from_mins(10);
const LIST_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 30 } else { 15 });
const RETRY: Duration = LIST_TIMEOUT.saturating_add(Duration::from_secs(10));
const SETTLE: Duration = Duration::from_secs(if cfg!(test) { 30 } else { 10 });
const SETTLE_RETRY_MIN: Duration = if cfg!(test) {
    Duration::ZERO
} else {
    Duration::from_secs(2)
};
const CONFIRM: Duration = Duration::from_secs(3);
const FOOTER_SYNC_WAIT: Duration = Duration::from_millis(600);
const MAX_BYTES: u64 = 256 * 1024;
const MAX_ITEMS: usize = 256;

const PI_EFFORTS: &[&str] = &["minimal", "low", "medium", "high", "xhigh", "max"];
const LOADING: &str = "Pi models are still loading. Try again in a moment.";
const NOT_INSTALLED: &str = "Pi CLI was not found on this computer.";
const LIST_FAILED: &str = "Pi did not return its model list. Try again in a moment.";
const WAIT: &str = "Wait for an idle Pi chat with an empty composer.";
const NOT_CONFIRMED: &str =
    "Pi received the command, but its confirmation was not recognized. It will not be resent.";

#[derive(Debug, Clone, PartialEq, Eq)]
struct PiModel {
    provider: String,
    model_id: String,
    /// Full `<provider>/<model>` identifier accepted by `pi --model` and `/model`.
    id: String,
    label: String,
    thinking: bool,
}

impl PiModel {
    fn item(&self) -> Value {
        let efforts: &[&str] = if self.thinking { PI_EFFORTS } else { &[] };
        json!({
            "id": self.id,
            "label": self.label,
            "efforts": efforts,
        })
    }
}

type Models = Arc<Vec<PiModel>>;

#[derive(Default)]
struct Slot {
    models: Option<Models>,
    failure: Option<&'static str>,
    loaded: Option<Instant>,
    attempted: Option<Instant>,
}

static CACHE: Mutex<BTreeMap<Option<PathBuf>, Slot>> = Mutex::new(BTreeMap::new());

pub(super) fn prewarm(context: &Context) {
    let _ = ensure_cached(context);
}

fn config_root(context: &Context) -> PathBuf {
    context
        .config
        .as_deref()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(|| context.home.join(".pi/agent"), Path::to_path_buf)
}

fn cache_key(context: &Context) -> Option<PathBuf> {
    let root = config_root(context);
    (root != context.home.join(".pi/agent")).then_some(root)
}

fn cached(context: &Context) -> (Option<Models>, Option<&'static str>) {
    ensure_cached(context)
}

fn ensure_cached(context: &Context) -> (Option<Models>, Option<&'static str>) {
    let key = cache_key(context);
    let mut cache = lock(&CACHE);
    if cache.len() >= 16 && !cache.contains_key(&key) {
        cache.pop_first();
    }
    let slot = cache.entry(key.clone()).or_default();
    if slot.loaded.is_none_or(|at| at.elapsed() >= TTL)
        && slot.attempted.is_none_or(|at| at.elapsed() >= RETRY)
    {
        slot.attempted = Some(Instant::now());
        let root = config_root(context);
        let env = context.env.clone();
        std::thread::Builder::new()
            .name("pi-models".into())
            .spawn(move || refresh(key, &root, &env))
            .ok();
    }
    (slot.models.clone(), slot.failure)
}

fn refresh(key: Option<PathBuf>, root: &Path, env: &BTreeMap<String, String>) {
    let result = fetch(root, env);
    let mut cache = lock(&CACHE);
    let slot = cache.entry(key).or_default();
    match result {
        Ok(models) => {
            slot.models = Some(Arc::new(models));
            slot.failure = None;
            slot.loaded = Some(Instant::now());
        }
        Err(reason) => {
            // Keep previously loaded models if a transient refresh fails.
            if slot.models.is_none() {
                slot.failure = Some(reason);
            }
        }
    }
}

fn find_pi_exe() -> Option<PathBuf> {
    let login_path = crate::shell::login_path();
    let path_os = std::ffi::OsStr::from_bytes(login_path);
    krill_proto::agent::which("pi", path_os)
        .or_else(|| std::env::var_os("PATH").and_then(|p| krill_proto::agent::which("pi", &p)))
}

fn run_pi_list_models(exe: &Path, root: &Path, env: &BTreeMap<String, String>) -> Option<String> {
    run_pi_list_models_with_timeout(exe, root, env, LIST_TIMEOUT)
}

fn run_pi_list_models_with_timeout(
    exe: &Path,
    root: &Path,
    env: &BTreeMap<String, String>,
    timeout: Duration,
) -> Option<String> {
    let mut cmd = krill_proto::os::background_command(exe);
    cmd.arg("--list-models")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.env("PI_CODING_AGENT_DIR", root);
    let mut child = crate::child::spawn(crate::child::own_group(&mut cmd)).ok()?;
    let stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        stdout.take(MAX_BYTES).read_to_end(&mut buf).ok();
        tx.send(buf).ok();
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(15)),
            _ => {
                drop(child);
                return None;
            }
        }
    };
    let bytes = rx.recv_timeout(Duration::from_millis(500)).ok()?;
    if !status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn fetch(root: &Path, env: &BTreeMap<String, String>) -> Result<Vec<PiModel>, &'static str> {
    let fallback = read_local_fallback(root);
    let Some(exe) = find_pi_exe() else {
        return if fallback.is_empty() {
            Err(NOT_INSTALLED)
        } else {
            Ok(fallback)
        };
    };
    let Some(output) = run_pi_list_models(&exe, root, env) else {
        return if fallback.is_empty() {
            Err(LIST_FAILED)
        } else {
            Ok(fallback)
        };
    };
    let mut merged = parse_list_models(&output);
    for item in fallback {
        if merged.len() >= MAX_ITEMS {
            break;
        }
        if !merged.iter().any(|m| m.id == item.id) {
            merged.push(item);
        }
    }
    if merged.is_empty() {
        Err(LIST_FAILED)
    } else {
        Ok(merged)
    }
}

fn push_pi_model(out: &mut Vec<PiModel>, provider: &str, model_id: &str, thinking: bool) {
    if out.len() >= MAX_ITEMS {
        return;
    }
    let provider = provider.trim();
    let model_id = model_id.trim();
    if provider.is_empty() || model_id.is_empty() {
        return;
    }
    let id = if model_id.starts_with(&format!("{provider}/")) {
        model_id.to_owned()
    } else {
        format!("{provider}/{model_id}")
    };
    if !valid_id(&id) || out.iter().any(|m| m.id == id) {
        return;
    }
    let label = format!("{model_id} ({provider})");
    out.push(PiModel {
        provider: provider.to_owned(),
        model_id: model_id.to_owned(),
        id,
        label,
        thinking,
    });
}

/// Parses `pi --list-models` tabular stdout:
/// `provider  model  context  max-out  thinking  images`
fn parse_list_models(output: &str) -> Vec<PiModel> {
    let mut out = Vec::new();
    for line in output.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 5 {
            continue;
        }
        let (Some(&provider), Some(&model_id)) = (cols.first(), cols.get(1)) else {
            continue;
        };
        if provider.eq_ignore_ascii_case("provider") && model_id.eq_ignore_ascii_case("model") {
            continue;
        }
        if provider.chars().all(|c| c == '-' || c == '─') {
            continue;
        }
        let thinking = cols
            .get(4)
            .is_some_and(|v| v.eq_ignore_ascii_case("yes") || v.eq_ignore_ascii_case("true"));
        push_pi_model(&mut out, provider, model_id, thinking);
    }
    out
}

/// Fallback when `pi --list-models` is unavailable: reads `$PI_CODING_AGENT_DIR/settings.json`
/// and `$PI_CODING_AGENT_DIR/models.json`.
fn read_local_fallback(root: &Path) -> Vec<PiModel> {
    let mut out = Vec::new();
    if let Some(settings) =
        read(&root.join("settings.json")).and_then(|s| serde_json::from_str::<Value>(&s).ok())
        && let (Some(provider), Some(model)) = (
            settings.get("defaultProvider").and_then(Value::as_str),
            settings.get("defaultModel").and_then(Value::as_str),
        )
    {
        push_pi_model(&mut out, provider, model, true);
    }
    if let Some(models_json) =
        read(&root.join("models.json")).and_then(|s| serde_json::from_str::<Value>(&s).ok())
        && let Some(providers) = models_json.get("providers").and_then(Value::as_object)
    {
        for (provider, cfg) in providers {
            for model in cfg
                .get("models")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .take(MAX_ITEMS)
            {
                if let Some(id) = model.get("id").and_then(Value::as_str) {
                    let reasoning = model
                        .get("reasoning")
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    push_pi_model(&mut out, provider, id, reasoning);
                }
            }
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq)]
struct FooterInfo {
    provider: Option<String>,
    model_id: Option<String>,
    model_label: Option<String>,
    effort: Option<String>,
    context: Option<Value>,
}

fn parse_compact_tokens(token: &str) -> Option<u64> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (num_str, mult) = if let Some(n) = trimmed.strip_suffix(['M', 'm']) {
        (n, 1_000_000.0)
    } else if let Some(n) = trimmed.strip_suffix(['K', 'k']) {
        (n, 1_000.0)
    } else {
        (trimmed, 1.0)
    };
    let val: f64 = num_str.parse().ok()?;
    if !val.is_finite() || val < 0.0 {
        return None;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "non-negative finite token window count clamped to u64"
    )]
    Some((val * mult).round() as u64)
}

fn parse_pi_context(left: &str) -> Option<Value> {
    for word in left.split_whitespace() {
        let Some((pct_raw, rest)) = word.split_once("%/") else {
            continue;
        };
        let pct: f64 = pct_raw.parse().ok()?;
        let limit_tok = rest.split('(').next().unwrap_or(rest);
        let limit = parse_compact_tokens(limit_tok)?;
        if limit == 0 || !pct.is_finite() {
            continue;
        }
        let clamped = pct.clamp(0.0, 100.0);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss,
            reason = "percentage display estimate from footer summary"
        )]
        let used = ((limit as f64) * clamped / 100.0).round() as u64;
        return Some(json!({"used": used, "limit": limit, "percent": clamped}));
    }
    None
}

fn parse_custom_statusline_footer(trimmed: &str) -> Option<FooterInfo> {
    let mut parts = trimmed.split(" | ");
    let first = parts.next()?.trim();
    if first.is_empty() {
        return None;
    }
    let mut context = None;
    for seg in parts {
        let seg = seg.trim();
        if let Some((used_raw, limit_raw)) = seg.split_once('/')
            && !used_raw.ends_with('%')
            && let (Some(used), Some(limit)) = (
                parse_compact_tokens(used_raw),
                parse_compact_tokens(limit_raw.split_whitespace().next().unwrap_or(limit_raw)),
            )
            && limit > 0
        {
            #[expect(
                clippy::cast_precision_loss,
                reason = "display percentage estimate from footer token ratio"
            )]
            let pct = ((used as f64) * 100.0 / (limit as f64)).clamp(0.0, 100.0);
            context = Some(json!({"used": used, "limit": limit, "percent": pct}));
            break;
        }
    }
    context.as_ref()?;
    let (label, effort) = if let Some(without_close) = first.strip_suffix(')')
        && let Some((head, eff_raw)) = without_close.rsplit_once(" (")
    {
        let lvl = eff_raw.trim().to_ascii_lowercase();
        if lvl == "off" || lvl == "thinking off" {
            (head.trim(), None)
        } else if valid_effort(&lvl) {
            (head.trim(), Some(lvl))
        } else {
            (first, None)
        }
    } else {
        (first, None)
    };
    let model_id = valid_id(label).then(|| label.to_owned());
    Some(FooterInfo {
        provider: None,
        model_id,
        model_label: (!label.is_empty()).then(|| label.to_owned()),
        effort,
        context,
    })
}

/// Parses Pi's bottom stats footer line (stock Pi or custom `cc-statusline` extensions):
/// `[stats ...] 12.3%/1.0M (auto)     [(provider) ]model-id[ • high][ → routed]`
/// or `Model Display Name (medium) | 0/1.0M | $0.000`.
fn parse_footer_line(line: &str) -> Option<FooterInfo> {
    let trimmed = line.trim();
    if trimmed.is_empty() || !trimmed.contains('/') {
        return None;
    }
    if trimmed.contains(" | ")
        && let Some(custom) = parse_custom_statusline_footer(trimmed)
    {
        return Some(custom);
    }
    // Footer stats line always contains either `%/` or `?/` context usage on the left side.
    if !trimmed.contains("%/") && !trimmed.contains("?/") {
        return None;
    }
    let (left, right_raw) = trimmed.rsplit_once("  ")?;
    let right = right_raw.trim();
    if right.is_empty() || right == "no-model" {
        return None;
    }
    // Strip routed virtual model suffix (` → physical-model`).
    let base = right.split(" → ").next().unwrap_or(right).trim();
    let (provider, rest) = if let Some(after_open) = base.strip_prefix('(')
        && let Some((prov, tail)) = after_open.split_once(") ")
        && !prov.is_empty()
        && !prov.contains(char::is_whitespace)
    {
        (Some(prov.to_owned()), tail.trim())
    } else {
        (None, base)
    };
    let (model_id, effort) = if let Some((m, lvl)) = rest.rsplit_once(" • ") {
        let lvl = lvl.trim().to_ascii_lowercase();
        let eff = if lvl == "thinking off" || lvl == "off" {
            None
        } else if valid_effort(&lvl) {
            Some(lvl)
        } else {
            return None;
        };
        (m.trim(), eff)
    } else {
        (rest, None)
    };
    if model_id.is_empty() || model_id == "no-model" || !valid_id(model_id) {
        return None;
    }
    Some(FooterInfo {
        provider,
        model_id: Some(model_id.to_owned()),
        model_label: None,
        effort,
        context: parse_pi_context(left),
    })
}

fn footer(screen: &Screen) -> Option<FooterInfo> {
    let start = screen.rows.len().saturating_sub(6);
    for y in (start..screen.rows.len()).rev() {
        let line = native::row(screen, y);
        if let Some(info) = parse_footer_line(&line) {
            return Some(info);
        }
    }
    None
}

fn pi_composer_bounds(screen: &Screen) -> Option<(usize, usize)> {
    let rows = &screen.rows;
    if rows.len() < 4 || footer(screen).is_none() {
        return None;
    }
    if krill_proto::screen::prompt::detect(rows).is_some() {
        return None;
    }
    let mut bottom = rows.len();
    while bottom > 2 {
        bottom = bottom.saturating_sub(1);
        if !native::border(screen, bottom) {
            continue;
        }
        let min_top = bottom.saturating_sub(25);
        for top in (min_top..bottom.saturating_sub(1)).rev() {
            if native::border(screen, top) {
                return Some((top, bottom));
            }
        }
        break;
    }
    None
}

fn composer_empty(screen: &Screen) -> bool {
    let Some((top, bottom)) = pi_composer_bounds(screen) else {
        return false;
    };
    ((top + 1)..bottom).all(|y| native::row(screen, y).trim().is_empty())
}

fn composer_has_command(screen: &Screen, command: &str) -> bool {
    let Some((top, bottom)) = pi_composer_bounds(screen) else {
        return false;
    };
    let interior: Vec<String> = ((top + 1)..bottom)
        .map(|y| native::row(screen, y))
        .collect();
    native::words(&interior) == command.trim()
}

fn find_model<'a>(models: &'a [PiModel], query: &str) -> Option<&'a PiModel> {
    if let Some(exact) = models.iter().find(|m| m.id == query) {
        return Some(exact);
    }
    let mut matches = models.iter().filter(|m| m.model_id == query);
    let first = matches.next()?;
    if matches.next().is_none() {
        Some(first)
    } else {
        None
    }
}

fn find_footer_model<'a>(models: &'a [PiModel], info: &FooterInfo) -> Option<&'a PiModel> {
    let model_id = info.model_id.as_deref()?;
    if let Some(provider) = info.provider.as_deref() {
        let full = format!("{provider}/{model_id}");
        if let Some(exact) = models.iter().find(|m| m.id == full) {
            return Some(exact);
        }
    }
    find_model(models, model_id)
}

pub(super) fn launch_models(context: &Context) -> BotAgentModels {
    let (models, failure) = cached(context);
    let items: Vec<BotAgentModel> = models
        .iter()
        .flat_map(|list| list.iter())
        .map(|m| BotAgentModel {
            id: m.id.clone(),
            label: m.label.clone(),
        })
        .collect();
    let reason = items
        .is_empty()
        .then(|| failure.unwrap_or(LOADING).to_owned());
    BotAgentModels {
        models: items,
        reason,
    }
}

pub(super) struct Pi;

impl Pi {
    fn set_effort_locked(
        live: &Live<'_>,
        tap: &crate::session::Tap,
        effort: &str,
    ) -> io::Result<Value> {
        let deadline = Instant::now() + FOOTER_SYNC_WAIT;
        let (before, revision, seq) = loop {
            let snap = tap.capture();
            if composer_empty(&snap.0) {
                break snap;
            }
            if Instant::now() >= deadline {
                return Err(io::Error::other(WAIT));
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        if footer(&before).is_some_and(|info| info.effort.as_deref() == Some(effort)) {
            return Ok(json!({
                "applied": true,
                "supported": true,
                "effort": effort,
                "already_selected": true,
            }));
        }
        let cmd = format!("/thinking {effort}");
        let working = live.working();
        let (rev_after, seq_after) = super::command_waiting(
            tap,
            working,
            revision.0,
            seq.0,
            cmd.as_bytes(),
            composer_empty,
            |screen, pasted| {
                if pasted {
                    composer_has_command(screen, &cmd)
                } else {
                    composer_empty(screen)
                }
            },
        )?;
        let started = Instant::now();
        while started.elapsed() < CONFIRM {
            std::thread::sleep(Duration::from_millis(25));
            let (screen, after, _) = tap.capture();
            if after.0 > rev_after {
                let footer_ok =
                    footer(&screen).is_some_and(|info| info.effort.as_deref() == Some(effort));
                let fresh = native::fresh_text(tap, seq_after);
                let status_ok =
                    native::contains_phrase(&fresh, &format!("Thinking level: {effort}"))
                        || native::contains_phrase(
                            &fresh,
                            &format!("Default thinking level: {effort}"),
                        );
                if footer_ok || (status_ok && composer_empty(&screen)) {
                    return Ok(json!({
                        "applied": true,
                        "supported": true,
                        "effort": effort,
                    }));
                }
            }
        }
        Ok(json!({"applied":false,"supported":true,"reason":NOT_CONFIRMED}))
    }
}

impl Adapter for Pi {
    fn catalog(&self, context: &Context) -> Value {
        let (models, failure) = cached(context);
        let loading = models.is_none() && failure.is_none();
        let reason = failure.unwrap_or(if models.is_some() { WAIT } else { LOADING });
        let items: Vec<Value> = models
            .iter()
            .flat_map(|list| list.iter().map(PiModel::item))
            .collect();
        let mut out = json!({
            "agent": "pi",
            "supported": false,
            "current": null,
            "items": items,
            "truncated": items.len() >= MAX_ITEMS,
            "reason": reason,
        });
        if loading {
            set(&mut out, "loading", true.into());
        }
        out
    }

    fn control(&self, context: &Context, live: &Live<'_>, catalog: &mut Value) {
        let (Some(models), _) = cached(context) else {
            return;
        };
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
        let (screen, _, _) = tap.capture();
        let Some(info) = footer(&screen) else {
            return set(catalog, "reason", WAIT.into());
        };
        set(catalog, "supported", true.into());
        super::remove(catalog, "reason");
        super::remove(catalog, "note");
        if let Some(found) = find_footer_model(&models, &info) {
            set(catalog, "current", found.id.as_str().into());
        } else if let Some(model_id) = info.model_id.as_deref() {
            let current = info
                .provider
                .as_deref()
                .map_or_else(|| model_id.to_owned(), |p| format!("{p}/{model_id}"));
            set(catalog, "current", current.into());
        }
    }

    fn has_native_authority(&self, _context: &Context, live: &Live<'_>) -> bool {
        live.tap()
            .is_ok_and(|tap| footer(&tap.capture().0).is_some())
    }

    fn resolve_model_selection(
        &self,
        context: &Context,
        _live: &Live<'_>,
        model: &str,
        effort: Option<&str>,
    ) -> io::Result<ResolvedSelection> {
        let (models, failure) = cached(context);
        let models = models.ok_or_else(|| io::Error::other(failure.unwrap_or(LOADING)))?;
        let found = find_model(&models, model).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "Model is not in this session's discovered catalog",
            )
        })?;
        if let Some(eff) = effort
            && (!found.thinking || !PI_EFFORTS.contains(&eff))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Effort is not in this session model's discovered catalog",
            ));
        }
        Ok(ResolvedSelection {
            model: Some(found.id.clone()),
            label: Some(found.label.clone()),
            effort: effort.map(str::to_owned),
            clear_effort: !found.thinking,
        })
    }

    fn resolve_effort_selection(
        &self,
        context: &Context,
        live: &Live<'_>,
        fallback_model: Option<&str>,
        effort: &str,
    ) -> io::Result<ResolvedSelection> {
        if !PI_EFFORTS.contains(&effort) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Effort is not in this session model's discovered catalog",
            ));
        }
        let (models, _) = cached(context);
        let screen_info = live.screen().as_ref().and_then(footer);
        let found = models.as_deref().and_then(|list| {
            screen_info
                .as_ref()
                .and_then(|info| find_footer_model(list, info))
                .or_else(|| fallback_model.and_then(|m| find_model(list, m)))
        });
        if let Some(m) = found
            && !m.thinking
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Current Pi model does not support thinking levels",
            ));
        }
        if screen_info.is_none() && fallback_model.is_none() && found.is_none() {
            return Err(no_current_model());
        }
        Ok(ResolvedSelection {
            model: found.map(|m| m.id.clone()),
            label: found.map(|m| m.label.clone()),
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
        let (models, failure) = cached(context);
        let models = models.ok_or_else(|| io::Error::other(failure.unwrap_or(LOADING)))?;
        let found = find_model(&models, model).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "Model is not in this session's discovered catalog",
            )
        })?;
        if let Some(eff) = effort
            && (!found.thinking || !PI_EFFORTS.contains(&eff))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Effort is not in this session model's discovered catalog",
            ));
        }
        let tap = live.tap()?;
        let _composer_turn = tap.lock_composer_turn();
        let (before, revision, seq) = tap.capture();
        if !composer_empty(&before) {
            return Err(io::Error::other(WAIT));
        }
        let current = footer(&before);
        let already_model = current.as_ref().is_some_and(|info| {
            info.model_id.as_deref() == Some(found.model_id.as_str())
                && info.provider.as_deref().is_none_or(|p| p == found.provider)
        });
        if !already_model {
            let cmd = format!("/model {}", found.id);
            let working = live.working();
            let (rev_after, seq_after) = super::command_waiting(
                &tap,
                working,
                revision.0,
                seq.0,
                cmd.as_bytes(),
                composer_empty,
                |screen, pasted| {
                    if pasted {
                        composer_has_command(screen, &cmd)
                    } else {
                        composer_empty(screen)
                    }
                },
            )?;
            let started = Instant::now();
            let mut confirmed = false;
            while started.elapsed() < CONFIRM {
                std::thread::sleep(Duration::from_millis(25));
                let (screen, after, _) = tap.capture();
                if after.0 > rev_after {
                    let footer_ok = footer(&screen).is_some_and(|info| {
                        info.model_id.as_deref() == Some(found.model_id.as_str())
                            && info.provider.as_deref().is_none_or(|p| p == found.provider)
                    });
                    let fresh = native::fresh_text(&tap, seq_after);
                    let status_ok =
                        native::contains_phrase(&fresh, &format!("Model: {}", found.model_id))
                            || native::contains_phrase(
                                &fresh,
                                &format!("Default model: {}", found.id),
                            );
                    if footer_ok || (status_ok && composer_empty(&screen)) {
                        confirmed = true;
                        break;
                    }
                }
            }
            if !confirmed {
                return Ok(json!({"applied":false,"supported":true,"reason":NOT_CONFIRMED}));
            }
        }
        if let Some(eff) = effort {
            let eff_res = Self::set_effort_locked(live, &tap, eff)?;
            if eff_res.get("applied").and_then(Value::as_bool) != Some(true) {
                return Ok(eff_res);
            }
        }
        let mut reply = json!({
            "applied": true,
            "supported": true,
            "model": found.id,
            "label": found.label,
        });
        if let Some(eff) = effort {
            set(&mut reply, "effort", eff.into());
        } else if !found.thinking {
            set(&mut reply, "effort", Value::Null);
        }
        if already_model && effort.is_none() {
            set(&mut reply, "already_selected", true.into());
        }
        Ok(reply)
    }

    fn set_effort(&self, _context: &Context, live: &Live<'_>, effort: &str) -> io::Result<Value> {
        if !PI_EFFORTS.contains(&effort) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Effort is not in this session model's discovered catalog",
            ));
        }
        let tap = live.tap()?;
        let _composer_turn = tap.lock_composer_turn();
        Self::set_effort_locked(live, &tap, effort)
    }

    fn observe(
        &self,
        context: &Context,
        live: &Live<'_>,
        _catalog: &Value,
        _snapshot: &ChatPollSnapshot,
        status: &mut Value,
    ) {
        let supported = status
            .get("supported")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let (models, _) = cached(context);
        let screen_info = live.screen().as_ref().and_then(footer);
        if let Some(info) = screen_info {
            let found = models
                .as_deref()
                .and_then(|list| find_footer_model(list, &info));
            if let Some(found) = found {
                observe_live_model(status, &found.id);
                set(status, "model_label", found.label.as_str().into());
            } else if let Some(model_id) = info.model_id.as_deref() {
                let full_id = info
                    .provider
                    .as_deref()
                    .map_or_else(|| model_id.to_owned(), |p| format!("{p}/{model_id}"));
                observe_live_model(status, &full_id);
                set(status, "model_label", model_id.into());
            } else if let Some(label) = info.model_label.as_deref() {
                set(status, "model_label", label.into());
            }
            set(
                status,
                "effort",
                info.effort.as_deref().map_or(Value::Null, Into::into),
            );
            if let Some(ctx) = info.context {
                set(status, "context", ctx);
            }
            let thinking_ok = found.map_or(info.effort.is_some(), |m| m.thinking);
            set(
                status,
                "effort_supported",
                (supported && thinking_ok).into(),
            );
            return;
        }
        if let Some(existing_model) = status
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_owned)
            && let Some(found) = models
                .as_deref()
                .and_then(|list| find_model(list, &existing_model))
        {
            set(status, "model", found.id.as_str().into());
            set(status, "model_label", found.label.as_str().into());
            set(
                status,
                "effort_supported",
                (supported && found.thinking).into(),
            );
        } else {
            set(status, "effort_supported", supported.into());
        }
    }

    fn settle(&self, context: &Context) {
        let key = cache_key(context);
        {
            let mut cache = lock(&CACHE);
            if let Some(slot) = cache.get_mut(&key)
                && slot.models.is_none()
                && slot.failure.is_some()
                && slot
                    .attempted
                    .is_none_or(|at| at.elapsed() >= SETTLE_RETRY_MIN)
            {
                slot.failure = None;
                slot.attempted = None;
            }
        }
        let started = Instant::now();
        while started.elapsed() < SETTLE {
            let (models, failure) = cached(context);
            if models.is_some() || failure.is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pi_list_models_table_including_at_prefixed_ids() {
        let sample = "\
provider               model                                         context  max-out  thinking  images
opencode-go            deepseek-v4.1-flash                           1M       384K     yes       yes
cloudflare-workers-ai  @cf/deepseek-ai/deepseek-v4.1-flash-1017      1.0M     1.0M     yes       yes
cloudflare-workers-ai  @cf/meta/llama-3.3-70b-instruct-fp8-fast      24K      24K      no        no
";
        let models = parse_list_models(sample);
        assert_eq!(models.len(), 3);
        assert_eq!(models[0].id, "opencode-go/deepseek-v4.1-flash");
        assert!(models[0].thinking);
        assert_eq!(
            models[1].id,
            "cloudflare-workers-ai/@cf/deepseek-ai/deepseek-v4.1-flash-1017"
        );
        assert!(models[1].thinking);
        assert_eq!(
            models[2].id,
            "cloudflare-workers-ai/@cf/meta/llama-3.3-70b-instruct-fp8-fast"
        );
        assert!(!models[2].thinking);
    }

    #[test]
    fn parses_pi_footer_model_thinking_and_context_usage() {
        let line =
            "↑12k ↓3.4k $0.012 12.5%/1.0M (auto)          (opencode-go) deepseek-v4.1-flash • high";
        let info = parse_footer_line(line).unwrap();
        assert_eq!(info.provider.as_deref(), Some("opencode-go"));
        assert_eq!(info.model_id.as_deref(), Some("deepseek-v4.1-flash"));
        assert_eq!(info.effort.as_deref(), Some("high"));
        let ctx = info.context.unwrap();
        assert_eq!(ctx["limit"], 1_000_000);
        assert_eq!(ctx["used"], 125_000);
        assert_eq!(ctx["percent"], 12.5);

        let off_line = "0.0%/256k (auto)      claude-sonnet-4-5 • thinking off";
        let off = parse_footer_line(off_line).unwrap();
        assert_eq!(off.provider, None);
        assert_eq!(off.model_id.as_deref(), Some("claude-sonnet-4-5"));
        assert_eq!(off.effort, None);

        let custom_line = "DeepSeek V4.1 Flash Ultrafast (medium) | 0/1.0M | $0.000";
        let custom = parse_footer_line(custom_line).unwrap();
        assert_eq!(custom.model_id, None);
        assert_eq!(
            custom.model_label.as_deref(),
            Some("DeepSeek V4.1 Flash Ultrafast")
        );
        assert_eq!(custom.effort.as_deref(), Some("medium"));
        let cctx = custom.context.unwrap();
        assert_eq!(cctx["used"], 0);
        assert_eq!(cctx["limit"], 1_000_000);
    }

    #[cfg(unix)]
    #[test]
    fn run_pi_list_models_timeout_kills_grandchild_promptly() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = std::env::temp_dir().join(format!(
            "krill-pi-list-models-timeout-{}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();

        let pid_file = dir.join("grandchild.pid");
        let script = dir.join("fake-pi.sh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nsleep 30 &\necho $! > \"{}\"\nwait\n",
                pid_file.display()
            ),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();

        let started = Instant::now();
        let out = run_pi_list_models_with_timeout(
            &script,
            &dir,
            &BTreeMap::new(),
            Duration::from_millis(800),
        );
        assert!(out.is_none());
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "timeout must return immediately after dropping Process, elapsed={:?}",
            started.elapsed()
        );

        let raw_pid = std::fs::read_to_string(&pid_file).expect("grandchild pid recorded");
        let gpid_raw: i32 = raw_pid.trim().parse().expect("valid pid");
        let gpid = rustix::process::Pid::from_raw(gpid_raw).expect("non-zero pid");
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut dead = false;
        while Instant::now() < deadline {
            match rustix::process::test_kill_process(gpid) {
                Err(rustix::io::Errno::SRCH) => {
                    dead = true;
                    break;
                }
                _ => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        assert!(
            dead,
            "grandchild pid {gpid_raw} must be killed on pi --list-models timeout"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn cache_key_normalizes_host_default_and_settle_retries_failure() {
        let root =
            std::env::temp_dir().join(format!("krill-pi-settle-retry-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let home = root.join("home");
        let host_pi = home.join(".pi/agent");
        let iso = root.join("iso-pi");
        std::fs::create_dir_all(&iso).unwrap();

        let ctx_none = Context {
            home: home.clone(),
            cwd: root.clone(),
            agent: "pi".into(),
            config: None,
            env: BTreeMap::new(),
        };
        let ctx_host = Context {
            config: Some(host_pi),
            ..ctx_none.clone()
        };
        assert_eq!(cache_key(&ctx_none), None);
        assert_eq!(cache_key(&ctx_host), None);

        let ctx_iso = Context {
            home,
            cwd: root.clone(),
            agent: "pi".into(),
            config: Some(iso.clone()),
            env: BTreeMap::new(),
        };
        let key = cache_key(&ctx_iso);
        assert_eq!(key, Some(iso.clone()));
        {
            let mut cache = lock(&CACHE);
            cache.insert(
                key.clone(),
                Slot {
                    models: None,
                    failure: Some(LIST_FAILED),
                    loaded: None,
                    attempted: Some(Instant::now()),
                },
            );
        }
        std::fs::write(
            iso.join("settings.json"),
            r#"{"defaultProvider":"anthropic","defaultModel":"claude-sonnet-4-5"}"#,
        )
        .unwrap();
        Pi.settle(&ctx_iso);
        let (models, failure) = cached(&ctx_iso);
        assert!(models.is_some(), "settle must retry cold failure slot");
        assert_eq!(failure, None);
        assert!(
            models
                .unwrap()
                .iter()
                .any(|m| m.id == "anthropic/claude-sonnet-4-5")
        );
        lock(&CACHE).remove(&key);
        std::fs::remove_dir_all(&root).ok();
    }
}
