//! `OpenCode` model catalog discovery (`opencode models` + local config/state fallback)
//! and live model observation (SQLite metadata + `OpenCode` v2 TUI footer fallback).
use super::{
    Adapter, ChatPollSnapshot, Context, Duration, Instant, Live, ResolvedSelection, Value, io,
    json, native, no_current_model, observe_live_model, read, set, valid_id,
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

const TTL: Duration = Duration::from_mins(15);
const LIST_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 30 } else { 15 });
const RETRY: Duration = LIST_TIMEOUT.saturating_add(Duration::from_secs(10));
const SETTLE: Duration = Duration::from_secs(if cfg!(test) { 30 } else { 10 });
const SETTLE_RETRY_MIN: Duration = if cfg!(test) {
    Duration::ZERO
} else {
    Duration::from_secs(2)
};
const MAX_BYTES: u64 = 256 * 1024;
const MAX_ITEMS: usize = 256;

const LOADING: &str = "OpenCode models are still loading. Try again in a moment.";
const NOT_INSTALLED: &str = "OpenCode CLI was not found on this computer.";
const LIST_FAILED: &str = "OpenCode did not return its model list. Try again in a moment.";
const NO_LIVE_CONTROL: &str =
    "OpenCode changes models inside its /models dialog or at session launch. No model was changed.";

#[derive(Debug, Clone, PartialEq, Eq)]
struct OpenCodeModel {
    id: String,
    label: String,
}

impl OpenCodeModel {
    fn item(&self) -> Value {
        json!({
            "id": self.id,
            "label": self.label,
            "efforts": [],
        })
    }
}

type Models = Arc<Vec<OpenCodeModel>>;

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
        .map(Path::to_path_buf)
        .or_else(|| {
            context
                .env
                .get("OPENCODE_CONFIG_DIR")
                .map(String::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| {
            context
                .env
                .get("XDG_CONFIG_HOME")
                .map(String::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(|v| PathBuf::from(v).join("opencode"))
        })
        .unwrap_or_else(|| context.home.join(".config/opencode"))
}

fn cache_key(context: &Context) -> Option<PathBuf> {
    let root = config_root(context);
    (root != context.home.join(".config/opencode")).then_some(root)
}

fn state_root(context: &Context) -> PathBuf {
    context
        .env
        .get("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map_or_else(
            || context.home.join(".local/state/opencode"),
            |v| PathBuf::from(v).join("opencode"),
        )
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
        let cfg = config_root(context);
        let state = state_root(context);
        let env = context.env.clone();
        std::thread::Builder::new()
            .name("opencode-models".into())
            .spawn(move || refresh(key, &cfg, &state, &env))
            .ok();
    }
    (slot.models.clone(), slot.failure)
}

fn refresh(key: Option<PathBuf>, cfg: &Path, state: &Path, env: &BTreeMap<String, String>) {
    let result = fetch(cfg, state, env);
    let mut cache = lock(&CACHE);
    let slot = cache.entry(key).or_default();
    match result {
        Ok(models) => {
            slot.models = Some(Arc::new(models));
            slot.failure = None;
            slot.loaded = Some(Instant::now());
        }
        Err(reason) => {
            if slot.models.is_none() {
                slot.failure = Some(reason);
            }
        }
    }
}

fn find_opencode_exe() -> Option<PathBuf> {
    let login_path = crate::shell::login_path();
    let path_os = std::ffi::OsStr::from_bytes(login_path);
    krill_proto::agent::which("opencode", path_os)
        .or_else(|| krill_proto::agent::which("opencode2", path_os))
        .or_else(|| {
            std::env::var_os("PATH").and_then(|p| {
                krill_proto::agent::which("opencode", &p)
                    .or_else(|| krill_proto::agent::which("opencode2", &p))
            })
        })
}

fn run_opencode_models(exe: &Path, cfg: &Path, env: &BTreeMap<String, String>) -> Option<String> {
    run_opencode_models_with_timeout(exe, cfg, env, LIST_TIMEOUT)
}

fn run_opencode_models_with_timeout(
    exe: &Path,
    cfg: &Path,
    env: &BTreeMap<String, String>,
    timeout: Duration,
) -> Option<String> {
    let mut cmd = krill_proto::os::background_command(exe);
    cmd.arg("models")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.env("OPENCODE_CONFIG_DIR", cfg);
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

fn fetch(
    cfg: &Path,
    state: &Path,
    env: &BTreeMap<String, String>,
) -> Result<Vec<OpenCodeModel>, &'static str> {
    let fallback = read_local_fallback(cfg, state);
    let Some(exe) = find_opencode_exe() else {
        return if fallback.is_empty() {
            Err(NOT_INSTALLED)
        } else {
            Ok(fallback)
        };
    };
    let Some(output) = run_opencode_models(&exe, cfg, env) else {
        return if fallback.is_empty() {
            Err(LIST_FAILED)
        } else {
            Ok(fallback)
        };
    };
    let mut merged = parse_models_output(&output);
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

fn format_label(id: &str) -> String {
    if let Some((provider, model)) = id.split_once('/') {
        format!("{model} ({provider})")
    } else {
        id.to_owned()
    }
}

fn push_model(out: &mut Vec<OpenCodeModel>, raw: &str) {
    if out.len() >= MAX_ITEMS {
        return;
    }
    let id = raw.trim();
    if id.is_empty() || !id.contains('/') || !valid_id(id) {
        return;
    }
    if out.iter().any(|m| m.id == id) {
        return;
    }
    out.push(OpenCodeModel {
        id: id.to_owned(),
        label: format_label(id),
    });
}

/// Parses `opencode models` newline-delimited `<provider>/<model>` output.
fn parse_models_output(output: &str) -> Vec<OpenCodeModel> {
    let mut out = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.contains(char::is_whitespace) {
            continue;
        }
        push_model(&mut out, trimmed);
    }
    out
}

fn read_local_fallback(cfg: &Path, state: &Path) -> Vec<OpenCodeModel> {
    let mut out = Vec::new();
    // 1. Recent / favorite models from `~/.local/state/opencode/model.json`.
    if let Some(model_state) =
        read(&state.join("model.json")).and_then(|s| serde_json::from_str::<Value>(&s).ok())
    {
        for key in ["favorite", "recent"] {
            for entry in model_state
                .get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .take(MAX_ITEMS)
            {
                if let (Some(prov), Some(mid)) = (
                    entry.get("providerID").and_then(Value::as_str),
                    entry.get("modelID").and_then(Value::as_str),
                ) {
                    push_model(&mut out, &format!("{prov}/{mid}"));
                }
            }
        }
    }
    // 2. Configured default model & custom providers in `opencode.json[c]`.
    for name in ["opencode.json", "opencode.jsonc"] {
        let Some(raw) = read(&cfg.join(name)) else {
            continue;
        };
        let cleaned = krill_proto::agent::hooks::strip_jsonc(&raw);
        let Ok(doc) = serde_json::from_str::<Value>(&cleaned) else {
            continue;
        };
        if let Some(model_val) = doc.get("model") {
            if let Some(model) = model_val.as_str() {
                push_model(&mut out, model);
            } else if let (Some(prov), Some(mid)) = (
                model_val
                    .get("providerID")
                    .or_else(|| model_val.get("provider"))
                    .and_then(Value::as_str),
                model_val
                    .get("model")
                    .or_else(|| model_val.get("modelID"))
                    .or_else(|| model_val.get("id"))
                    .and_then(Value::as_str),
            ) {
                push_model(&mut out, &format!("{prov}/{mid}"));
            }
        }
        for key in ["provider", "providers"] {
            if let Some(providers) = doc.get(key).and_then(Value::as_object) {
                for (prov, pcfg) in providers {
                    if let Some(models) = pcfg.get("models").and_then(Value::as_object) {
                        for model_id in models.keys() {
                            push_model(&mut out, &format!("{prov}/{model_id}"));
                        }
                    }
                }
            }
        }
    }
    out
}

/// Extracts a human-readable model label from `OpenCode` v2's composer agent/model row:
/// `┃  Build auto · DeepSeek V4.1 Flash  OpenCode Go` or `┃  Build  Claude Sonnet 4.5  Anthropic`.
fn screen_model_label(screen: &Screen) -> Option<String> {
    let start = screen.rows.len().saturating_sub(10);
    for y in (start..screen.rows.len()).rev() {
        let line = native::row(screen, y);
        let trimmed = line.trim();
        let Some(after_bar) = trimmed
            .strip_prefix('┃')
            .or_else(|| trimmed.strip_prefix('│'))
        else {
            continue;
        };
        let body = after_bar.trim();
        let lower = body.to_ascii_lowercase();
        let is_agent_row = lower.starts_with("build ")
            || lower.starts_with("plan ")
            || lower.starts_with("general ");
        if !is_agent_row {
            continue;
        }
        let rest = if let Some((_, after_dot)) = body.split_once(" · ") {
            after_dot.trim()
        } else {
            body.split_once("  ").map_or("", |(_, r)| r.trim())
        };
        let model_part = rest.split("  ").next().unwrap_or(rest).trim();
        if !model_part.is_empty() && model_part.len() <= 96 {
            return Some(model_part.to_owned());
        }
    }
    None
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

pub(super) struct OpenCode;

impl Adapter for OpenCode {
    fn catalog(&self, context: &Context) -> Value {
        let (models, failure) = cached(context);
        let loading = models.is_none() && failure.is_none();
        let items: Vec<Value> = models
            .iter()
            .flat_map(|list| list.iter().map(OpenCodeModel::item))
            .collect();
        let reason = if items.is_empty() {
            failure.unwrap_or(LOADING)
        } else {
            NO_LIVE_CONTROL
        };
        let mut out = json!({
            "agent": "opencode",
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

    fn control(&self, _context: &Context, _live: &Live<'_>, catalog: &mut Value) {
        set(catalog, "supported", false.into());
        if catalog
            .get("items")
            .and_then(Value::as_array)
            .is_some_and(|items| !items.is_empty())
        {
            set(catalog, "reason", NO_LIVE_CONTROL.into());
        }
    }

    fn has_native_authority(&self, _context: &Context, _live: &Live<'_>) -> bool {
        false
    }

    fn resolve_model_selection(
        &self,
        context: &Context,
        _live: &Live<'_>,
        model: &str,
        _effort: Option<&str>,
    ) -> io::Result<ResolvedSelection> {
        let catalog = self.catalog(context);
        super::validate_model(&catalog, model)?;
        Ok(ResolvedSelection {
            model: Some(model.to_owned()),
            label: Some(format_label(model)),
            effort: None,
            clear_effort: true,
        })
    }

    fn resolve_effort_selection(
        &self,
        _context: &Context,
        _live: &Live<'_>,
        _fallback_model: Option<&str>,
        _effort: &str,
    ) -> io::Result<ResolvedSelection> {
        Err(no_current_model())
    }

    fn set_model(
        &self,
        context: &Context,
        _live: &Live<'_>,
        model: &str,
        _effort: Option<&str>,
    ) -> io::Result<Value> {
        super::validate_model(&self.catalog(context), model)
    }

    fn set_effort(&self, _context: &Context, _live: &Live<'_>, _effort: &str) -> io::Result<Value> {
        Err(no_current_model())
    }

    fn observe(
        &self,
        context: &Context,
        live: &Live<'_>,
        _catalog: &Value,
        _snapshot: &ChatPollSnapshot,
        status: &mut Value,
    ) {
        set(status, "effort_supported", false.into());
        if let Some(model) = status
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_owned)
            && !model.is_empty()
        {
            let (models, _) = cached(context);
            let label = models
                .as_deref()
                .and_then(|list| list.iter().find(|m| m.id == model))
                .map_or_else(|| format_label(&model), |m| m.label.clone());
            set(status, "model_label", label.into());
            return;
        }
        if let Some(label) = live.screen().as_ref().and_then(screen_model_label) {
            let (models, _) = cached(context);
            if let Some(found) = models.as_deref().and_then(|list| {
                let needle = label.to_ascii_lowercase();
                list.iter().find(|m| {
                    m.id.to_ascii_lowercase().ends_with(&needle)
                        || m.label.to_ascii_lowercase().starts_with(&needle)
                })
            }) {
                observe_live_model(status, &found.id);
                set(status, "model_label", found.label.as_str().into());
            } else {
                set(status, "model_label", label.into());
            }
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
    fn parses_opencode_models_output_and_jsonc_fallback() {
        let sample = "\
cloudflare-ai-gateway/google/gemini-4-carbon
opencode-go/deepseek-v4.1-flash
not a valid line with spaces
";
        let models = parse_models_output(sample);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "cloudflare-ai-gateway/google/gemini-4-carbon");
        assert_eq!(models[1].id, "opencode-go/deepseek-v4.1-flash");

        let root = std::env::temp_dir().join(format!(
            "krill-opencode-composer-fallback-{}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&root).ok();
        let cfg = root.join("cfg");
        let state = root.join("state");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(
            cfg.join("opencode.jsonc"),
            r#"{
  // comment
  "model": { "providerID": "opencode-go", "model": "muse-spark-1.3" },
  "providers": {
    "macstudio": { "models": { "qwen3.6:35b-a3b-nvfp4": {} } }
  },
  "provider": {
    "local": { "models": { "qwen-3": {} } }
  },
}"#,
        )
        .unwrap();
        std::fs::write(
            state.join("model.json"),
            r#"{"recent":[{"providerID":"anthropic","modelID":"claude-sonnet-4-5"}]}"#,
        )
        .unwrap();
        let fallback = read_local_fallback(&cfg, &state);
        let ids: Vec<&str> = fallback.iter().map(|m| m.id.as_str()).collect();
        assert!(ids.contains(&"anthropic/claude-sonnet-4-5"), "{ids:?}");
        assert!(ids.contains(&"opencode-go/muse-spark-1.3"), "{ids:?}");
        assert!(ids.contains(&"macstudio/qwen3.6:35b-a3b-nvfp4"), "{ids:?}");
        assert!(ids.contains(&"local/qwen-3"), "{ids:?}");
        std::fs::remove_dir_all(&root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn run_opencode_models_timeout_kills_grandchild_promptly() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = std::env::temp_dir().join(format!(
            "krill-opencode-models-timeout-{}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();

        let pid_file = dir.join("grandchild.pid");
        let script = dir.join("fake-opencode.sh");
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
        let out = run_opencode_models_with_timeout(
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
            "grandchild pid {gpid_raw} must be killed on opencode models timeout"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn config_root_and_cache_key_normalize_host_and_env_and_settle_retries_failure() {
        let home = PathBuf::from("/tmp/krill-oc-home");
        let mut ctx_default = Context {
            home: home.clone(),
            cwd: home.clone(),
            agent: "opencode".into(),
            config: None,
            env: BTreeMap::new(),
        };
        assert_eq!(config_root(&ctx_default), home.join(".config/opencode"));
        assert_eq!(cache_key(&ctx_default), None);

        ctx_default.config = Some(home.join(".config/opencode"));
        assert_eq!(cache_key(&ctx_default), None);

        let mut ctx_xdg = Context {
            home: home.clone(),
            cwd: home.clone(),
            agent: "opencode".into(),
            config: None,
            env: BTreeMap::from([("XDG_CONFIG_HOME".to_owned(), "/tmp/krill-oc-xdg".to_owned())]),
        };
        assert_eq!(
            config_root(&ctx_xdg),
            PathBuf::from("/tmp/krill-oc-xdg/opencode")
        );
        assert_eq!(
            cache_key(&ctx_xdg),
            Some(PathBuf::from("/tmp/krill-oc-xdg/opencode"))
        );

        ctx_xdg.env.insert(
            "OPENCODE_CONFIG_DIR".to_owned(),
            "/tmp/krill-oc-dir".to_owned(),
        );
        assert_eq!(config_root(&ctx_xdg), PathBuf::from("/tmp/krill-oc-dir"));

        // Seed a cold failure slot; explicit settle() must retry immediately (in test mode)
        // and discover models from local fallback under the isolated config dir.
        let root = std::env::temp_dir().join(format!(
            "krill-opencode-settle-retry-{}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&root).ok();
        let cfg = root.join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        let ctx = Context {
            home: root.join("home"),
            cwd: root.clone(),
            agent: "opencode".into(),
            config: Some(cfg.clone()),
            env: BTreeMap::new(),
        };
        let key = cache_key(&ctx);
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
            cfg.join("opencode.json"),
            r#"{"model":"anthropic/claude-sonnet-4-5"}"#,
        )
        .unwrap();
        OpenCode.settle(&ctx);
        let (models, failure) = cached(&ctx);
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
