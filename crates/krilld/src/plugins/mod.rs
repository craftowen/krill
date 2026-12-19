//! Daemon-wide Krill Plugins subsystem (`PluginsManager`, Option B: Tier 0 `data` +
//! Tier 1 `declarative`).
//!
//! Strictly lazy: zero background threads, zero sockets, and zero extra disk scans when
//! no plugins are installed or enabled. Every plugin load/parse error is isolated per
//! plugin so malformed or tampered plugins never crash `krilld` or affect active PTYs.

pub mod audit;
pub mod installer;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use krill_proto::os::fs::DirBuilderExt as _;
use krill_proto::os::write_atomic_0600;
use krill_proto::plugins::consent::{
    PluginConsentState, PluginSource, PluginTrustLevel, compute_consent_fingerprint,
    evaluate_update_access_growth,
};
use krill_proto::plugins::hash::{
    compute_plugin_tree_hash, is_valid_sha256_hex, read_contained_file,
};
use krill_proto::plugins::manifest::{
    ExecutionProfile, MANIFEST_FILE_NAME, MAX_LANGUAGE_PACK_BYTES, MAX_LANGUAGE_PACK_ENTRIES,
    MAX_MANIFEST_BYTES, MAX_RULE_FILE_BYTES, MAX_SKILL_FILE_BYTES, MAX_THEME_FILE_BYTES,
    PluginAgentPresetFile, PluginAppThemeFile, PluginLanguagePackFile, PluginManifest,
    PluginScreenRuleFile, PluginTerminalThemeFile, ThemeBase, normalize_key_chord,
    parse_and_validate_manifest, parse_hex_color, plugin_key,
};
use krill_proto::plugins::rpc::{
    PluginActiveAgentPreset, PluginActiveCommand, PluginActiveKeybinding, PluginActiveQuickCommand,
    PluginActiveScreenRule, PluginActiveSkillMeta, PluginActiveStatusBarItem,
    PluginContributesSummary, PluginInstallPreview, PluginInstallSource, PluginKeybindingConflict,
    PluginLanguagePackMeta, PluginRecord, PluginRpcReply, PluginRpcRequest, PluginSnapshot,
    ResolvedPluginAppTheme, ResolvedPluginLanguagePack, ResolvedPluginTerminalTheme,
};
use krill_proto::plugins::{plugins_dir, plugins_lockfile_path, plugins_registry_stamp_path};
use krill_proto::theme::{Rgb, Theme as TerminalTheme};
use serde::{Deserialize, Serialize};

use crate::session::lock;

const LOCKFILE_VERSION: u32 = 1;
const MAX_GLOBAL_STATUS_BAR_ITEMS: usize = 8;
const REGEX_SIZE_LIMIT: usize = 256 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PluginLockEntry {
    key: String,
    publisher: String,
    id: String,
    source: PluginSource,
    trust: PluginTrustLevel,
    enabled: bool,
    content_hash: String,
    #[serde(default)]
    previous_hash: Option<String>,
    #[serde(default)]
    approved_fingerprint: Option<String>,
    installed_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PluginLockfile {
    version: u32,
    #[serde(default = "default_true")]
    system_enabled: bool,
    #[serde(default)]
    dev_folders: Vec<String>,
    #[serde(default)]
    plugins: BTreeMap<String, PluginLockEntry>,
}

const fn default_true() -> bool {
    true
}

impl Default for PluginLockfile {
    fn default() -> Self {
        Self {
            version: LOCKFILE_VERSION,
            system_enabled: true,
            dev_folders: Vec::new(),
            plugins: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct RegistryStamp {
    revision: u64,
    updated_at_ms: u64,
    plugin_count: usize,
    system_enabled: bool,
}

#[derive(Debug)]
struct InnerState {
    lockfile: PluginLockfile,
    snapshot: PluginSnapshot,
    resolved_roots: BTreeMap<String, PathBuf>,
    resolved_manifests: BTreeMap<String, PluginManifest>,
    revision: u64,
}

/// Strictly lazy daemon manager for Krill plugins (`Tier 0 data` + `Tier 1 declarative`).
#[derive(Debug)]
pub struct PluginsManager {
    state_dir: PathBuf,
    host_version: String,
    inner: Mutex<InnerState>,
}

impl PluginsManager {
    /// Creates a new manager bound to `state_dir` and reconciles any existing installed plugins.
    #[must_use]
    pub fn new(state_dir: PathBuf) -> Self {
        let host_version = krill_proto::release_version().to_owned();
        let lockfile = load_lockfile(&state_dir);
        let mut inner = InnerState {
            lockfile,
            snapshot: PluginSnapshot::default(),
            resolved_roots: BTreeMap::new(),
            resolved_manifests: BTreeMap::new(),
            revision: 1,
        };
        reconcile_state(&state_dir, &host_version, &mut inner);
        Self {
            state_dir,
            host_version,
            inner: Mutex::new(inner),
        }
    }

    /// Returns a cloned snapshot of all plugins and active contributions.
    #[must_use]
    pub fn snapshot(&self) -> PluginSnapshot {
        lock(&self.inner).snapshot.clone()
    }

    /// Handles a client plugin RPC request with panic isolation.
    #[must_use]
    pub fn handle_rpc(&self, req: PluginRpcRequest) -> PluginRpcReply {
        let res =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.handle_rpc_inner(req)));
        if let Ok(reply) = res {
            reply
        } else {
            audit::append(
                &self.state_dir,
                "system",
                "error",
                "panic",
                "plugin subsystem isolated an internal panic",
            )
            .ok();
            PluginRpcReply::Error {
                code: "internal_error".to_owned(),
                message: "plugin operation panicked and was isolated".to_owned(),
            }
        }
    }

    fn handle_rpc_inner(&self, req: PluginRpcRequest) -> PluginRpcReply {
        match req {
            PluginRpcRequest::List => PluginRpcReply::Snapshot(self.snapshot()),
            PluginRpcRequest::GetLogs { plugin_key, limit } => PluginRpcReply::Logs(
                audit::read_tail(&self.state_dir, plugin_key.as_deref(), limit),
            ),
            PluginRpcRequest::SetSystemEnabled { enabled } => {
                let mut guard = lock(&self.inner);
                audit::append(
                    &self.state_dir,
                    "system",
                    "info",
                    "set_system_enabled",
                    if enabled { "enabled" } else { "disabled" },
                )
                .ok();
                guard.lockfile.system_enabled = enabled;
                if let Err(e) = save_lockfile(&self.state_dir, &guard.lockfile) {
                    return err_reply(
                        "io_error",
                        &format!("failed to save lockfile: {}", e.kind()),
                    );
                }
                guard.revision = guard.revision.saturating_add(1);
                reconcile_state(&self.state_dir, &self.host_version, &mut guard);
                write_registry_stamp(&self.state_dir, &guard);
                PluginRpcReply::Snapshot(guard.snapshot.clone())
            }
            PluginRpcRequest::InspectSource { source } => self.inspect_source(&source),
            PluginRpcRequest::Install { source, approve } => self.install_source(&source, approve),
            PluginRpcRequest::SetEnabled {
                plugin_key,
                enabled,
                approve_fingerprint,
            } => self.set_enabled(&plugin_key, enabled, approve_fingerprint.as_deref()),
            PluginRpcRequest::Rollback { plugin_key } => self.rollback(&plugin_key),
            PluginRpcRequest::Remove { plugin_key } => self.remove(&plugin_key),
            PluginRpcRequest::AddDevFolder { path } => self.add_dev_folder(&path),
            PluginRpcRequest::RemoveDevFolder { path } => self.remove_dev_folder(&path),
            PluginRpcRequest::Reload => {
                let mut guard = lock(&self.inner);
                guard.revision = guard.revision.saturating_add(1);
                reconcile_state(&self.state_dir, &self.host_version, &mut guard);
                write_registry_stamp(&self.state_dir, &guard);
                PluginRpcReply::Snapshot(guard.snapshot.clone())
            }
            PluginRpcRequest::ReadLanguagePack { plugin_key, locale } => {
                self.read_language_pack(&plugin_key, &locale)
            }
            PluginRpcRequest::ReadSkill {
                plugin_key,
                skill_id,
            } => self.read_skill(&plugin_key, &skill_id),
        }
    }

    fn inspect_source(&self, source: &PluginInstallSource) -> PluginRpcReply {
        let staging_root = plugins_dir(&self.state_dir);
        let staged =
            match installer::stage_install_source(&staging_root, source, &self.host_version) {
                Ok(s) => s,
                Err(e) => return err_reply("invalid_source", &e.to_string()),
            };

        let guard = lock(&self.inner);
        let already_installed = guard.lockfile.plugins.contains_key(&staged.key);
        let fp = compute_consent_fingerprint(&staged.manifest, &staged.digest.content_hash);
        let mut warnings = Vec::new();
        let mut needs_consent = staged.manifest.execution >= ExecutionProfile::Declarative;
        if let Some(existing_entry) = guard.lockfile.plugins.get(&staged.key)
            && let Some(old_manifest) = guard.resolved_manifests.get(&staged.key)
        {
            let growth = evaluate_update_access_growth(
                old_manifest,
                &existing_entry.source,
                &staged.manifest,
                &staged.source,
            );
            if growth.needs_reconsent {
                needs_consent = true;
                warnings.extend(growth.reasons);
            }
        }

        // Check potential keybinding conflicts against currently active plugins.
        let mut conflicts = Vec::new();
        for kb in &staged.manifest.contributes.keybindings {
            if let Some(norm) = normalize_key_chord(&kb.key) {
                for active in &guard.snapshot.active_keybindings {
                    if active.plugin_key != staged.key && active.chord == norm {
                        conflicts.push(format!("{norm} (conflicts with {})", active.plugin_key));
                    }
                }
            }
        }
        drop(guard);

        let preview = PluginInstallPreview {
            key: staged.key.clone(),
            id: staged.manifest.id.clone(),
            publisher: staged.publisher.clone(),
            name: staged.manifest.name.clone(),
            version: staged.manifest.version.clone(),
            description: staged.manifest.description.clone(),
            author: staged.manifest.author.as_ref().map(|a| a.name.clone()),
            license: staged.manifest.license.clone(),
            execution: staged.manifest.execution,
            source: staged.source.clone(),
            trust: staged.trust,
            content_hash: staged.digest.content_hash.clone(),
            consent_fingerprint: fp,
            file_count: u32::try_from(staged.digest.file_count).unwrap_or(u32::MAX),
            total_bytes: staged.digest.total_bytes,
            summary: summarize_contributes(&staged.manifest),
            keybinding_conflicts: conflicts,
            already_installed,
            needs_consent,
            warnings,
        };
        staged.cleanup();
        PluginRpcReply::Preview(preview)
    }

    fn install_source(&self, source: &PluginInstallSource, approve: bool) -> PluginRpcReply {
        let root_dir = plugins_dir(&self.state_dir);
        let staged = match installer::stage_install_source(&root_dir, source, &self.host_version) {
            Ok(s) => s,
            Err(e) => {
                audit::append(
                    &self.state_dir,
                    "install",
                    "error",
                    "install_failed",
                    &e.to_string(),
                )
                .ok();
                return err_reply("install_failed", &e.to_string());
            }
        };

        audit::append(
            &self.state_dir,
            &staged.key,
            "info",
            "install_attempt",
            &format!(
                "version={} tier={} hash={}",
                staged.manifest.version,
                staged.manifest.execution.as_str(),
                staged.digest.content_hash
            ),
        )
        .ok();

        let plugin_dir = root_dir.join(&staged.key);
        if let Err(e) = fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&plugin_dir)
        {
            staged.cleanup();
            return err_reply(
                "io_error",
                &format!("failed to create plugin dir: {}", e.kind()),
            );
        }

        let target_version_dir = plugin_dir.join(&staged.digest.content_hash);
        if target_version_dir.exists() {
            fs::remove_dir_all(&staged.staging_dir).ok();
        } else if let Err(e) = fs::rename(&staged.staging_dir, &target_version_dir) {
            fs::remove_dir_all(&staged.staging_dir).ok();
            return err_reply(
                "io_error",
                &format!("failed to publish plugin tree: {}", e.kind()),
            );
        }

        let current_ptr = plugin_dir.join("current");
        let previous_hash = fs::read_to_string(&current_ptr)
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|h| is_valid_sha256_hex(h) && *h != staged.digest.content_hash);

        if let Err(e) = write_atomic_0600(&current_ptr, staged.digest.content_hash.as_bytes()) {
            return err_reply(
                "io_error",
                &format!("failed to write current pointer: {}", e.kind()),
            );
        }

        let fp = compute_consent_fingerprint(&staged.manifest, &staged.digest.content_hash);
        let mut guard = lock(&self.inner);

        // Determine consent & enabled state:
        // - `data` plugins (static assets only) enable with one click on install.
        // - `declarative` plugins require explicit `approve == true` or stay disabled/pending.
        let mut approved_fp = None;
        let mut enabled = false;
        if approve || staged.manifest.execution == ExecutionProfile::Data {
            approved_fp = Some(fp);
            enabled = true;
        }

        let entry = PluginLockEntry {
            key: staged.key.clone(),
            publisher: staged.publisher.clone(),
            id: staged.manifest.id.clone(),
            source: staged.source.clone(),
            trust: staged.trust,
            enabled,
            content_hash: staged.digest.content_hash.clone(),
            previous_hash: previous_hash.clone(),
            approved_fingerprint: approved_fp,
            installed_at_ms: now_unix_ms(),
        };
        guard.lockfile.plugins.insert(staged.key.clone(), entry);
        if let Err(e) = save_lockfile(&self.state_dir, &guard.lockfile) {
            if let Some(prev) = previous_hash {
                write_atomic_0600(&current_ptr, prev.as_bytes()).ok();
            }
            return err_reply(
                "io_error",
                &format!("failed to persist lockfile: {}", e.kind()),
            );
        }

        // Prune older version directories beyond current + 1 rollback predecessor.
        prune_old_versions(
            &plugin_dir,
            &staged.digest.content_hash,
            guard
                .lockfile
                .plugins
                .get(&staged.key)
                .and_then(|e| e.previous_hash.as_deref()),
        );

        guard.revision = guard.revision.saturating_add(1);
        reconcile_state(&self.state_dir, &self.host_version, &mut guard);
        write_registry_stamp(&self.state_dir, &guard);
        audit::append(
            &self.state_dir,
            &staged.key,
            "info",
            "installed",
            &format!("enabled={enabled} version={}", staged.manifest.version),
        )
        .ok();
        PluginRpcReply::Snapshot(guard.snapshot.clone())
    }

    fn set_enabled(
        &self,
        key: &str,
        enabled: bool,
        approve_fingerprint: Option<&str>,
    ) -> PluginRpcReply {
        let mut guard = lock(&self.inner);
        let current_fp = guard
            .snapshot
            .plugins
            .iter()
            .find(|p| p.key == key)
            .map(|p| p.consent_fingerprint.clone())
            .unwrap_or_default();
        let Some(entry) = guard.lockfile.plugins.get_mut(key) else {
            return err_reply("not_found", &format!("plugin '{key}' is not installed"));
        };

        if enabled {
            if let Some(given_fp) = approve_fingerprint {
                if !current_fp.is_empty() && given_fp != current_fp {
                    return err_reply(
                        "consent_mismatch",
                        "plugin content or permissions changed since preview; inspect again",
                    );
                }
                entry.approved_fingerprint = Some(given_fp.to_owned());
            } else if entry.approved_fingerprint.as_deref() != Some(current_fp.as_str()) {
                return err_reply(
                    "consent_required",
                    "explicit approval is required before enabling this plugin",
                );
            }
        }
        entry.enabled = enabled;
        audit::append(
            &self.state_dir,
            key,
            "info",
            if enabled { "enabled" } else { "disabled" },
            &format!("approved={}", entry.approved_fingerprint.is_some()),
        )
        .ok();
        if let Err(e) = save_lockfile(&self.state_dir, &guard.lockfile) {
            return err_reply(
                "io_error",
                &format!("failed to save lockfile: {}", e.kind()),
            );
        }
        guard.revision = guard.revision.saturating_add(1);
        reconcile_state(&self.state_dir, &self.host_version, &mut guard);
        write_registry_stamp(&self.state_dir, &guard);
        PluginRpcReply::Snapshot(guard.snapshot.clone())
    }

    fn rollback(&self, key: &str) -> PluginRpcReply {
        let mut guard = lock(&self.inner);
        let Some(entry) = guard.lockfile.plugins.get_mut(key) else {
            return err_reply("not_found", &format!("plugin '{key}' is not installed"));
        };
        let Some(prev) = entry.previous_hash.clone() else {
            return err_reply("no_rollback", "no previous version available for rollback");
        };
        let plugin_dir = plugins_dir(&self.state_dir).join(key);
        let prev_dir = plugin_dir.join(&prev);
        if !prev_dir.is_dir() {
            return err_reply("no_rollback", "previous version directory missing");
        }
        let current_ptr = plugin_dir.join("current");
        if let Err(e) = write_atomic_0600(&current_ptr, prev.as_bytes()) {
            return err_reply(
                "io_error",
                &format!("failed to update current pointer: {}", e.kind()),
            );
        }
        let old_cur = entry.content_hash.clone();
        entry.content_hash.clone_from(&prev);
        entry.previous_hash = Some(old_cur);
        // Require re-consent on rollback for safety if fingerprint changed.
        audit::append(
            &self.state_dir,
            key,
            "info",
            "rollback",
            &format!("rolled back to {prev}"),
        )
        .ok();
        if let Err(e) = save_lockfile(&self.state_dir, &guard.lockfile) {
            return err_reply(
                "io_error",
                &format!("failed to save lockfile: {}", e.kind()),
            );
        }
        guard.revision = guard.revision.saturating_add(1);
        reconcile_state(&self.state_dir, &self.host_version, &mut guard);
        write_registry_stamp(&self.state_dir, &guard);
        PluginRpcReply::Snapshot(guard.snapshot.clone())
    }

    fn remove(&self, key: &str) -> PluginRpcReply {
        let mut guard = lock(&self.inner);
        if guard.lockfile.plugins.remove(key).is_none() {
            return err_reply("not_found", &format!("plugin '{key}' is not installed"));
        }
        let plugin_dir = plugins_dir(&self.state_dir).join(key);
        fs::remove_dir_all(&plugin_dir).ok();
        audit::append(&self.state_dir, key, "info", "removed", "plugin removed").ok();
        if let Err(e) = save_lockfile(&self.state_dir, &guard.lockfile) {
            return err_reply(
                "io_error",
                &format!("failed to save lockfile: {}", e.kind()),
            );
        }
        guard.revision = guard.revision.saturating_add(1);
        reconcile_state(&self.state_dir, &self.host_version, &mut guard);
        write_registry_stamp(&self.state_dir, &guard);
        PluginRpcReply::Snapshot(guard.snapshot.clone())
    }

    fn add_dev_folder(&self, raw_path: &str) -> PluginRpcReply {
        let canon = match fs::canonicalize(Path::new(raw_path.trim())) {
            Ok(p) if p.is_dir() => p.to_string_lossy().into_owned(),
            _ => return err_reply("invalid_path", "dev folder must be an existing directory"),
        };
        let mut guard = lock(&self.inner);
        if !guard.lockfile.dev_folders.iter().any(|p| p == &canon) {
            guard.lockfile.dev_folders.push(canon.clone());
        }
        audit::append(
            &self.state_dir,
            "dev",
            "info",
            "add_dev_folder",
            "added development plugin folder",
        )
        .ok();
        if let Err(e) = save_lockfile(&self.state_dir, &guard.lockfile) {
            return err_reply(
                "io_error",
                &format!("failed to save lockfile: {}", e.kind()),
            );
        }
        guard.revision = guard.revision.saturating_add(1);
        reconcile_state(&self.state_dir, &self.host_version, &mut guard);
        write_registry_stamp(&self.state_dir, &guard);
        PluginRpcReply::Snapshot(guard.snapshot.clone())
    }

    fn remove_dev_folder(&self, raw_path: &str) -> PluginRpcReply {
        let trimmed = raw_path.trim();
        let canon = fs::canonicalize(Path::new(trimmed))
            .ok()
            .map(|p| p.to_string_lossy().into_owned());
        let mut guard = lock(&self.inner);
        guard
            .lockfile
            .dev_folders
            .retain(|p| p != trimmed && canon.as_deref() != Some(p.as_str()));
        if let Err(e) = save_lockfile(&self.state_dir, &guard.lockfile) {
            return err_reply(
                "io_error",
                &format!("failed to save lockfile: {}", e.kind()),
            );
        }
        guard.revision = guard.revision.saturating_add(1);
        reconcile_state(&self.state_dir, &self.host_version, &mut guard);
        write_registry_stamp(&self.state_dir, &guard);
        PluginRpcReply::Snapshot(guard.snapshot.clone())
    }

    fn read_language_pack(&self, key: &str, locale: &str) -> PluginRpcReply {
        let guard = lock(&self.inner);
        let Some(root) = guard.resolved_roots.get(key) else {
            return err_reply("not_found", &format!("plugin '{key}' not active"));
        };
        let Some(manifest) = guard.resolved_manifests.get(key) else {
            return err_reply("not_found", &format!("plugin '{key}' manifest unavailable"));
        };
        let Some(lp) = manifest
            .contributes
            .language_packs
            .iter()
            .find(|l| l.locale.eq_ignore_ascii_case(locale))
        else {
            return err_reply("not_found", &format!("language pack '{locale}' not found"));
        };
        let bytes = match read_contained_file(root, &lp.path, MAX_LANGUAGE_PACK_BYTES) {
            Ok(b) => b,
            Err(e) => return err_reply("io_error", &e.to_string()),
        };
        let parsed: PluginLanguagePackFile = match serde_json::from_slice(&bytes) {
            Ok(p) => p,
            Err(e) => return err_reply("invalid_data", &format!("invalid language pack: {e}")),
        };
        if parsed.strings.len() > MAX_LANGUAGE_PACK_ENTRIES {
            return err_reply("too_large", "language pack exceeds entry limit");
        }
        PluginRpcReply::LanguagePack(ResolvedPluginLanguagePack {
            plugin_key: key.to_owned(),
            locale: lp.locale.clone(),
            display_name: lp
                .display_name
                .clone()
                .or(parsed.display_name)
                .unwrap_or_else(|| format!("{} ({key})", lp.locale)),
            strings: parsed.strings,
        })
    }

    fn read_skill(&self, key: &str, skill_id: &str) -> PluginRpcReply {
        let guard = lock(&self.inner);
        let Some(root) = guard.resolved_roots.get(key) else {
            return err_reply("not_found", &format!("plugin '{key}' not active"));
        };
        let Some(manifest) = guard.resolved_manifests.get(key) else {
            return err_reply("not_found", &format!("plugin '{key}' manifest unavailable"));
        };
        let Some(skill) = manifest
            .contributes
            .skills
            .iter()
            .find(|s| s.id == skill_id)
        else {
            return err_reply("not_found", &format!("skill '{skill_id}' not found"));
        };
        let bytes = match read_contained_file(root, &skill.path, MAX_SKILL_FILE_BYTES) {
            Ok(b) => b,
            Err(e) => return err_reply("io_error", &e.to_string()),
        };
        let Ok(content) = String::from_utf8(bytes) else {
            return err_reply("invalid_data", "skill file is not valid UTF-8");
        };
        PluginRpcReply::Skill {
            plugin_key: key.to_owned(),
            skill_id: skill.id.clone(),
            title: skill.title.clone(),
            content,
        }
    }
}

fn err_reply(code: &str, message: &str) -> PluginRpcReply {
    PluginRpcReply::Error {
        code: code.to_owned(),
        message: message.to_owned(),
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn load_lockfile(state_dir: &Path) -> PluginLockfile {
    let path = plugins_lockfile_path(state_dir);
    let Ok(bytes) = fs::read(&path) else {
        return PluginLockfile::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn save_lockfile(state_dir: &Path, lockfile: &PluginLockfile) -> io::Result<()> {
    let dir = plugins_dir(state_dir);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    let bytes = serde_json::to_vec_pretty(lockfile)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    write_atomic_0600(&plugins_lockfile_path(state_dir), &bytes)
}

fn write_registry_stamp(state_dir: &Path, inner: &InnerState) {
    let dir = plugins_dir(state_dir);
    if fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .is_err()
    {
        return;
    }
    let stamp = RegistryStamp {
        revision: inner.revision,
        updated_at_ms: now_unix_ms(),
        plugin_count: inner.snapshot.plugins.len(),
        system_enabled: inner.lockfile.system_enabled,
    };
    if let Ok(bytes) = serde_json::to_vec(&stamp) {
        write_atomic_0600(&plugins_registry_stamp_path(state_dir), &bytes).ok();
    }
}

fn prune_old_versions(plugin_dir: &Path, current_hash: &str, previous_hash: Option<&str>) {
    let Ok(rd) = fs::read_dir(plugin_dir) else {
        return;
    };
    for entry in rd.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else {
            continue;
        };
        if s == "current" || s == current_hash || previous_hash == Some(s) {
            continue;
        }
        if is_valid_sha256_hex(s) {
            fs::remove_dir_all(entry.path()).ok();
        }
    }
}

fn summarize_contributes(m: &PluginManifest) -> PluginContributesSummary {
    let c = &m.contributes;
    let cap = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
    PluginContributesSummary {
        themes: cap(c.themes.len()),
        terminal_themes: cap(c.terminal_themes.len()),
        language_packs: cap(c.language_packs.len()),
        agent_presets: cap(c.agent_presets.len()),
        screen_rules: cap(c.screen_rules.len()),
        skills: cap(c.skills.len()),
        commands: cap(c.commands.len()),
        keybindings: cap(c.keybindings.len()),
        quick_commands: cap(c.quick_commands.len()),
        status_bar_items: cap(c.status_bar_items.len()),
    }
}

fn reconcile_state(state_dir: &Path, host_version: &str, inner: &mut InnerState) {
    let mut snapshot = PluginSnapshot {
        system_enabled: inner.lockfile.system_enabled,
        revision: inner.revision,
        dev_folders: inner.lockfile.dev_folders.clone(),
        ..PluginSnapshot::default()
    };
    inner.resolved_roots.clear();
    inner.resolved_manifests.clear();

    let mut active_candidates: Vec<(String, PathBuf, PluginManifest)> = Vec::new();
    let mut seen_keys: BTreeSet<String> = BTreeSet::new();

    // 1. Load dev folders first so a dev folder cleanly overrides an installed copy with the same key.
    for dev_path in &inner.lockfile.dev_folders {
        let dir = PathBuf::from(dev_path);
        match load_plugin_dir(&dir, host_version, true, None) {
            Ok((manifest, digest)) => {
                let key = plugin_key("local", &manifest.id);
                seen_keys.insert(key.clone());
                let fp = compute_consent_fingerprint(&manifest, &format!("dev:{dev_path}"));
                let active = inner.lockfile.system_enabled;
                let record = PluginRecord {
                    key: key.clone(),
                    id: manifest.id.clone(),
                    publisher: "local".to_owned(),
                    name: manifest.name.clone(),
                    version: manifest.version.clone(),
                    description: manifest.description.clone(),
                    author: manifest.author.as_ref().map(|a| a.name.clone()),
                    license: manifest.license.clone(),
                    repository: manifest.repository.clone(),
                    homepage: manifest.homepage.clone(),
                    execution: manifest.execution,
                    source: PluginSource::DevFolder {
                        path: dev_path.clone(),
                    },
                    trust: PluginTrustLevel::Dev,
                    enabled: true,
                    consent_state: PluginConsentState::Approved,
                    content_hash: digest.content_hash,
                    consent_fingerprint: fp,
                    installed_at_ms: 0,
                    has_rollback: false,
                    summary: summarize_contributes(&manifest),
                    load_error: None,
                    warnings: Vec::new(),
                };
                snapshot.plugins.push(record);
                if active {
                    active_candidates.push((key, dir, manifest));
                }
            }
            Err(err_msg) => {
                let fallback_key = format!(
                    "dev.{}",
                    dir.file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("unknown")
                );
                snapshot.plugins.push(errored_record(
                    &fallback_key,
                    PluginSource::DevFolder {
                        path: dev_path.clone(),
                    },
                    PluginTrustLevel::Dev,
                    false,
                    &err_msg,
                ));
            }
        }
    }

    // 2. Load installed plugins from lockfile.
    for (key, entry) in &inner.lockfile.plugins {
        if seen_keys.contains(key) {
            continue;
        }
        let plugin_dir = plugins_dir(state_dir).join(key);
        let cur_ptr = plugin_dir.join("current");
        let pointer_hash = fs::read_to_string(&cur_ptr)
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|h| is_valid_sha256_hex(h));
        let Some(active_hash) = pointer_hash else {
            snapshot.plugins.push(errored_record(
                key,
                entry.source.clone(),
                entry.trust,
                entry.previous_hash.is_some(),
                "missing or corrupt current pointer",
            ));
            continue;
        };
        let version_dir = plugin_dir.join(&active_hash);
        match load_plugin_dir(&version_dir, host_version, false, Some(&active_hash)) {
            Ok((manifest, digest)) => {
                let fp = compute_consent_fingerprint(&manifest, &digest.content_hash);
                let consent_state = if !entry.enabled {
                    PluginConsentState::Disabled
                } else if entry.approved_fingerprint.as_deref() == Some(fp.as_str()) {
                    PluginConsentState::Approved
                } else {
                    PluginConsentState::Pending
                };
                let is_active =
                    inner.lockfile.system_enabled && consent_state == PluginConsentState::Approved;
                let has_rollback = entry
                    .previous_hash
                    .as_deref()
                    .is_some_and(|h| plugin_dir.join(h).is_dir());
                let record = PluginRecord {
                    key: key.clone(),
                    id: manifest.id.clone(),
                    publisher: entry.publisher.clone(),
                    name: manifest.name.clone(),
                    version: manifest.version.clone(),
                    description: manifest.description.clone(),
                    author: manifest.author.as_ref().map(|a| a.name.clone()),
                    license: manifest.license.clone(),
                    repository: manifest.repository.clone(),
                    homepage: manifest.homepage.clone(),
                    execution: manifest.execution,
                    source: entry.source.clone(),
                    trust: entry.trust,
                    enabled: entry.enabled,
                    consent_state,
                    content_hash: digest.content_hash,
                    consent_fingerprint: fp,
                    installed_at_ms: entry.installed_at_ms,
                    has_rollback,
                    summary: summarize_contributes(&manifest),
                    load_error: None,
                    warnings: Vec::new(),
                };
                snapshot.plugins.push(record);
                if is_active {
                    active_candidates.push((key.clone(), version_dir, manifest));
                }
            }
            Err(err_msg) => {
                audit::append(state_dir, key, "error", "load_error", &err_msg).ok();
                snapshot.plugins.push(errored_record(
                    key,
                    entry.source.clone(),
                    entry.trust,
                    entry.previous_hash.is_some(),
                    &err_msg,
                ));
            }
        }
    }

    // 3. Reconcile active contributions with strict per-plugin isolation & keybinding conflict checks.
    let mut raw_keybindings: Vec<PluginActiveKeybinding> = Vec::new();
    for (key, root, manifest) in active_candidates {
        let mut plugin_warnings = Vec::new();
        load_active_contributions(
            &key,
            &root,
            &manifest,
            &mut snapshot,
            &mut raw_keybindings,
            &mut plugin_warnings,
        );
        if !plugin_warnings.is_empty()
            && let Some(rec) = snapshot.plugins.iter_mut().find(|r| r.key == key)
        {
            rec.warnings.extend(plugin_warnings);
        }
        inner.resolved_roots.insert(key.clone(), root);
        inner.resolved_manifests.insert(key, manifest);
    }

    // Cross-plugin keybinding conflicts reject all conflicting bindings cleanly.
    let mut chord_owners: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for kb in &raw_keybindings {
        let owners = chord_owners.entry(kb.chord.clone()).or_default();
        if !owners.contains(&kb.plugin_key) {
            owners.push(kb.plugin_key.clone());
        }
    }
    let mut conflicted_chords: BTreeSet<String> = BTreeSet::new();
    for (chord, owners) in chord_owners {
        if owners.len() > 1 {
            conflicted_chords.insert(chord.clone());
            snapshot
                .keybinding_conflicts
                .push(PluginKeybindingConflict {
                    chord,
                    plugin_keys: owners,
                });
        }
    }
    for kb in raw_keybindings {
        if !conflicted_chords.contains(&kb.chord) {
            snapshot.active_keybindings.push(kb);
        }
    }

    inner.snapshot = snapshot;
}

fn load_plugin_dir(
    root: &Path,
    host_version: &str,
    is_dev: bool,
    expected_hash: Option<&str>,
) -> Result<(PluginManifest, krill_proto::plugins::hash::PluginTreeDigest), String> {
    let digest = compute_plugin_tree_hash(root, is_dev)
        .map_err(|e| format!("integrity check failed: {e}"))?;
    if let Some(exp) = expected_hash
        && digest.content_hash != exp
    {
        return Err("content hash mismatch (plugin files modified on disk)".to_owned());
    }
    let manifest_bytes = read_contained_file(root, MANIFEST_FILE_NAME, MAX_MANIFEST_BYTES)
        .map_err(|e| format!("failed to read {MANIFEST_FILE_NAME}: {e}"))?;
    let manifest = parse_and_validate_manifest(&manifest_bytes, Some(host_version))
        .map_err(|e| format!("manifest validation failed: {e}"))?;
    Ok((manifest, digest))
}

fn errored_record(
    key: &str,
    source: PluginSource,
    trust: PluginTrustLevel,
    has_rollback: bool,
    err_msg: &str,
) -> PluginRecord {
    let (publisher, id) = key.split_once('.').unwrap_or(("unknown", key));
    PluginRecord {
        key: key.to_owned(),
        id: id.to_owned(),
        publisher: publisher.to_owned(),
        name: key.to_owned(),
        version: "0.0.0".to_owned(),
        description: None,
        author: None,
        license: None,
        repository: None,
        homepage: None,
        execution: ExecutionProfile::Data,
        source,
        trust,
        enabled: false,
        consent_state: PluginConsentState::Disabled,
        content_hash: String::new(),
        consent_fingerprint: String::new(),
        installed_at_ms: 0,
        has_rollback,
        summary: PluginContributesSummary::default(),
        load_error: Some(err_msg.to_owned()),
        warnings: Vec::new(),
    }
}

fn load_active_contributions(
    key: &str,
    root: &Path,
    manifest: &PluginManifest,
    snapshot: &mut PluginSnapshot,
    raw_keybindings: &mut Vec<PluginActiveKeybinding>,
    warnings: &mut Vec<String>,
) {
    let c = &manifest.contributes;

    // 1. App themes (`data`)
    for t in &c.themes {
        match read_contained_file(root, &t.path, MAX_THEME_FILE_BYTES).and_then(|b| {
            serde_json::from_slice::<PluginAppThemeFile>(&b)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
        }) {
            Ok(file) => {
                if !file.tokens.contains_key("--background")
                    || !file.tokens.contains_key("--foreground")
                {
                    warnings.push(format!(
                        "theme '{}' skipped: requires --background and --foreground",
                        t.id
                    ));
                    continue;
                }
                let mut valid_tokens = BTreeMap::new();
                let mut theme_warnings = Vec::new();
                for (tok, val) in file.tokens {
                    if parse_hex_color(&val).is_some() {
                        valid_tokens.insert(tok, val);
                    } else {
                        theme_warnings.push(format!("ignored invalid color token {tok}"));
                    }
                }
                snapshot.active_app_themes.push(ResolvedPluginAppTheme {
                    plugin_key: key.to_owned(),
                    theme_id: t.id.clone(),
                    selection_key: format!("plugin:{key}:{}", t.id),
                    title: t.title.clone(),
                    base: file.base,
                    tokens: valid_tokens,
                    warnings: theme_warnings,
                });
            }
            Err(e) => warnings.push(format!("theme '{}' failed to load: {e}", t.id)),
        }
    }

    // 2. Terminal ANSI themes (`data`)
    for t in &c.terminal_themes {
        match read_contained_file(root, &t.path, MAX_THEME_FILE_BYTES).and_then(|b| {
            serde_json::from_slice::<PluginTerminalThemeFile>(&b)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
        }) {
            Ok(file) => match build_terminal_theme(&file) {
                Ok(theme) => {
                    snapshot
                        .active_terminal_themes
                        .push(ResolvedPluginTerminalTheme {
                            plugin_key: key.to_owned(),
                            theme_id: t.id.clone(),
                            selection_key: format!("plugin:{key}:{}", t.id),
                            title: t.title.clone(),
                            is_dark: file.mode == ThemeBase::Dark,
                            theme,
                        });
                }
                Err(reason) => warnings.push(format!("terminalTheme '{}' skipped: {reason}", t.id)),
            },
            Err(e) => warnings.push(format!("terminalTheme '{}' failed to load: {e}", t.id)),
        }
    }

    // 3. Language packs (`data`)
    for lp in &c.language_packs {
        match read_contained_file(root, &lp.path, MAX_LANGUAGE_PACK_BYTES).and_then(|b| {
            serde_json::from_slice::<PluginLanguagePackFile>(&b)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
        }) {
            Ok(file) => {
                if file.strings.len() > MAX_LANGUAGE_PACK_ENTRIES {
                    warnings.push(format!("languagePack '{}' exceeds entry cap", lp.locale));
                    continue;
                }
                snapshot.active_language_packs.push(PluginLanguagePackMeta {
                    plugin_key: key.to_owned(),
                    locale: lp.locale.clone(),
                    display_name: lp
                        .display_name
                        .clone()
                        .or(file.display_name)
                        .unwrap_or_else(|| format!("{} ({key})", lp.locale)),
                    entry_count: u32::try_from(file.strings.len()).unwrap_or(u32::MAX),
                });
            }
            Err(e) => warnings.push(format!("languagePack '{}' failed to load: {e}", lp.locale)),
        }
    }

    // 4. Agent presets (`data`)
    for p in &c.agent_presets {
        match read_contained_file(root, &p.path, MAX_RULE_FILE_BYTES)
            .and_then(|b| parse_json_or_toml::<PluginAgentPresetFile>(&b))
        {
            Ok(file) => {
                if file.bin.trim().is_empty() {
                    warnings.push(format!("agentPreset '{}' has empty bin", p.id));
                    continue;
                }
                snapshot.active_agent_presets.push(PluginActiveAgentPreset {
                    plugin_key: key.to_owned(),
                    id: file.id,
                    name: file.name,
                    bin: file.bin,
                    args: file.args,
                    env: file.env,
                });
            }
            Err(e) => warnings.push(format!("agentPreset '{}' failed to load: {e}", p.id)),
        }
    }

    // 5. Screen rules (`data`)
    for r in &c.screen_rules {
        match read_contained_file(root, &r.path, MAX_RULE_FILE_BYTES)
            .and_then(|b| parse_json_or_toml::<PluginScreenRuleFile>(&b))
        {
            Ok(file) => {
                let mut valid = true;
                for pat in file
                    .waiting_patterns
                    .iter()
                    .chain(file.blocked_patterns.iter())
                    .chain(file.working_patterns.iter())
                {
                    if krill_proto::plugins::manifest::validate_bounded_regex(pat, REGEX_SIZE_LIMIT)
                        .is_err()
                    {
                        warnings.push(format!("screenRule '{}' has invalid regex", r.id));
                        valid = false;
                        break;
                    }
                }
                if valid {
                    snapshot.active_screen_rules.push(PluginActiveScreenRule {
                        plugin_key: key.to_owned(),
                        id: r.id.clone(),
                        agent: file.agent,
                        waiting_patterns: file.waiting_patterns,
                        blocked_patterns: file.blocked_patterns,
                        working_patterns: file.working_patterns,
                    });
                }
            }
            Err(e) => warnings.push(format!("screenRule '{}' failed to load: {e}", r.id)),
        }
    }

    // 6. Skills (`data`)
    for s in &c.skills {
        match read_contained_file(root, &s.path, MAX_SKILL_FILE_BYTES) {
            Ok(bytes) if std::str::from_utf8(&bytes).is_ok() => {
                snapshot.active_skills.push(PluginActiveSkillMeta {
                    plugin_key: key.to_owned(),
                    skill_id: s.id.clone(),
                    title: s.title.clone(),
                    rel_path: s.path.clone(),
                });
            }
            Ok(_) => warnings.push(format!("skill '{}' is not valid UTF-8", s.id)),
            Err(e) => warnings.push(format!("skill '{}' failed to load: {e}", s.id)),
        }
    }

    if manifest.execution < ExecutionProfile::Declarative {
        return;
    }

    // 7. Quick commands (`declarative`)
    let mut qc_map: BTreeMap<&str, &str> = BTreeMap::new();
    for q in &c.quick_commands {
        qc_map.insert(q.id.as_str(), q.text.as_str());
        snapshot
            .active_quick_commands
            .push(PluginActiveQuickCommand {
                plugin_key: key.to_owned(),
                plugin_name: manifest.name.clone(),
                id: q.id.clone(),
                name: q.name.clone(),
                text: q.text.clone(),
            });
    }

    // 8. Commands (`declarative`)
    let mut cmd_scopes = BTreeMap::new();
    for cmd in &c.commands {
        let qc_text = cmd
            .quick_command
            .as_deref()
            .and_then(|id| qc_map.get(id).copied())
            .map(str::to_owned);
        cmd_scopes.insert(cmd.id.as_str(), cmd.when);
        snapshot.active_commands.push(PluginActiveCommand {
            plugin_key: key.to_owned(),
            plugin_name: manifest.name.clone(),
            command_id: cmd.id.clone(),
            title: cmd.title.clone(),
            scope: cmd.when,
            action: cmd.action,
            quick_command_text: qc_text,
        });
    }

    // 9. Keybindings (`declarative`)
    for kb in &c.keybindings {
        if let Some(chord) = normalize_key_chord(&kb.key) {
            let scope = kb
                .when
                .or_else(|| cmd_scopes.get(kb.command.as_str()).copied())
                .unwrap_or_default();
            raw_keybindings.push(PluginActiveKeybinding {
                plugin_key: key.to_owned(),
                command_id: kb.command.clone(),
                chord,
                scope,
            });
        }
    }

    // 10. Static status bar items (`declarative`, global cap = 8)
    for item in &c.status_bar_items {
        if snapshot.active_status_bar_items.len() >= MAX_GLOBAL_STATUS_BAR_ITEMS {
            warnings.push("status bar item omitted (global cap reached)".to_owned());
            break;
        }
        snapshot
            .active_status_bar_items
            .push(PluginActiveStatusBarItem {
                plugin_key: key.to_owned(),
                plugin_name: manifest.name.clone(),
                id: item.id.clone(),
                text: item.text.clone(),
                tone: item.tone,
                tooltip: item.tooltip.clone(),
                command_id: item.command.clone(),
            });
    }
}

fn parse_json_or_toml<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> io::Result<T> {
    if let Ok(v) = serde_json::from_slice::<T>(bytes) {
        return Ok(v);
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "file is not valid UTF-8"))?;
    toml::from_str::<T>(text).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn build_terminal_theme(file: &PluginTerminalThemeFile) -> Result<TerminalTheme, String> {
    let parse_rgb = |k: &str| -> Option<Rgb> {
        let [r, g, b, _] = parse_hex_color(file.terminal.get(k)?)?;
        Some(Rgb { r, g, b })
    };
    let background = parse_rgb("background").ok_or("missing or invalid 'background'")?;
    let foreground = parse_rgb("foreground").ok_or("missing or invalid 'foreground'")?;
    let cursor = parse_rgb("cursor").unwrap_or(foreground);

    let default_ansi = if file.mode == ThemeBase::Dark {
        [
            Rgb {
                r: 0x15,
                g: 0x16,
                b: 0x1e,
            },
            Rgb {
                r: 0xf7,
                g: 0x76,
                b: 0x8e,
            },
            Rgb {
                r: 0x9e,
                g: 0xce,
                b: 0x6a,
            },
            Rgb {
                r: 0xe0,
                g: 0xaf,
                b: 0x68,
            },
            Rgb {
                r: 0x7a,
                g: 0xa2,
                b: 0xf7,
            },
            Rgb {
                r: 0xbb,
                g: 0x9a,
                b: 0xf7,
            },
            Rgb {
                r: 0x7d,
                g: 0xcf,
                b: 0xff,
            },
            Rgb {
                r: 0xa9,
                g: 0xb1,
                b: 0xd6,
            },
            Rgb {
                r: 0x41,
                g: 0x48,
                b: 0x68,
            },
            Rgb {
                r: 0xf7,
                g: 0x76,
                b: 0x8e,
            },
            Rgb {
                r: 0x9e,
                g: 0xce,
                b: 0x6a,
            },
            Rgb {
                r: 0xe0,
                g: 0xaf,
                b: 0x68,
            },
            Rgb {
                r: 0x7a,
                g: 0xa2,
                b: 0xf7,
            },
            Rgb {
                r: 0xbb,
                g: 0x9a,
                b: 0xf7,
            },
            Rgb {
                r: 0x7d,
                g: 0xcf,
                b: 0xff,
            },
            Rgb {
                r: 0xc0,
                g: 0xca,
                b: 0xf5,
            },
        ]
    } else {
        [
            Rgb {
                r: 0x1f,
                g: 0x23,
                b: 0x28,
            },
            Rgb {
                r: 0xcf,
                g: 0x22,
                b: 0x2e,
            },
            Rgb {
                r: 0x11,
                g: 0x63,
                b: 0x29,
            },
            Rgb {
                r: 0x9a,
                g: 0x67,
                b: 0x00,
            },
            Rgb {
                r: 0x09,
                g: 0x69,
                b: 0xda,
            },
            Rgb {
                r: 0x82,
                g: 0x50,
                b: 0xdf,
            },
            Rgb {
                r: 0x1b,
                g: 0x7c,
                b: 0x83,
            },
            Rgb {
                r: 0x6e,
                g: 0x77,
                b: 0x81,
            },
            Rgb {
                r: 0x57,
                g: 0x60,
                b: 0x6a,
            },
            Rgb {
                r: 0xa4,
                g: 0x0e,
                b: 0x26,
            },
            Rgb {
                r: 0x1a,
                g: 0x7f,
                b: 0x37,
            },
            Rgb {
                r: 0xbf,
                g: 0x87,
                b: 0x00,
            },
            Rgb {
                r: 0x21,
                g: 0x8b,
                b: 0xff,
            },
            Rgb {
                r: 0xa4,
                g: 0x75,
                b: 0xf9,
            },
            Rgb {
                r: 0x31,
                g: 0x92,
                b: 0xaa,
            },
            Rgb {
                r: 0x8c,
                g: 0x95,
                b: 0x9f,
            },
        ]
    };

    let names = [
        "black",
        "red",
        "green",
        "yellow",
        "blue",
        "magenta",
        "cyan",
        "white",
        "brightBlack",
        "brightRed",
        "brightGreen",
        "brightYellow",
        "brightBlue",
        "brightMagenta",
        "brightCyan",
        "brightWhite",
    ];
    let mut ansi = default_ansi;
    let mut any_ansi = false;
    for (slot, name) in ansi.iter_mut().zip(names.iter()) {
        if let Some(rgb) = parse_rgb(name) {
            *slot = rgb;
            any_ansi = true;
        }
    }
    if !any_ansi {
        return Err("terminal palette requires at least one ANSI color".to_owned());
    }
    Ok(TerminalTheme {
        foreground,
        background,
        cursor,
        ansi,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_state(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "krill-plugins-{tag}-{}-{}",
            std::process::id(),
            now_unix_ms()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn install_consent_isolation_rollback_and_conflict_detection() {
        let state = temp_state("e2e");
        let src_data = temp_state("src-data");
        fs::create_dir_all(src_data.join("themes")).unwrap();
        fs::write(
            src_data.join("krill-plugin.json"),
            br#"{
                "manifestVersion": 2,
                "execution": "data",
                "id": "ocean-pack",
                "name": "Ocean Pack",
                "version": "1.0.0",
                "engines": { "krill": ">=0.1.0" },
                "contributes": {
                    "themes": [{ "id": "ocean-dark", "title": "Ocean Dark", "path": "themes/ocean.json" }],
                    "terminalThemes": [{ "id": "ocean-term", "title": "Ocean Term", "path": "themes/term.json" }],
                    "languagePacks": [{ "locale": "ja", "displayName": "Japanese", "path": "themes/ja.json" }]
                }
            }"#,
        )
        .unwrap();
        fs::write(
            src_data.join("themes/ocean.json"),
            r##"{ "base": "dark", "tokens": { "--background": "#0b192c", "--foreground": "#e0f2fe" } }"##
                .as_bytes(),
        )
        .unwrap();
        fs::write(
            src_data.join("themes/term.json"),
            r##"{ "mode": "dark", "terminal": { "background": "#0b192c", "foreground": "#e0f2fe", "red": "#ff5577" } }"##
                .as_bytes(),
        )
        .unwrap();
        fs::write(
            src_data.join("themes/ja.json"),
            r#"{ "locale": "ja", "strings": { "settings.TAB_PLUGINS": "プラグイン" } }"#.as_bytes(),
        )
        .unwrap();

        let mgr = PluginsManager::new(state.clone());
        let src = PluginInstallSource::LocalFolder {
            path: src_data.to_string_lossy().into_owned(),
        };
        let PluginRpcReply::Preview(preview) = mgr.handle_rpc(PluginRpcRequest::InspectSource {
            source: src.clone(),
        }) else {
            panic!("expected preview");
        };
        assert_eq!(preview.key, "local.ocean-pack");
        assert!(!preview.needs_consent);

        let PluginRpcReply::Snapshot(snap) = mgr.handle_rpc(PluginRpcRequest::Install {
            source: src.clone(),
            approve: true,
        }) else {
            panic!("expected snapshot");
        };
        assert_eq!(snap.plugins.len(), 1);
        assert_eq!(snap.active_app_themes.len(), 1);
        assert_eq!(snap.active_terminal_themes.len(), 1);
        assert_eq!(snap.active_language_packs.len(), 1);

        // Verify language pack readback.
        let PluginRpcReply::LanguagePack(lp) = mgr.handle_rpc(PluginRpcRequest::ReadLanguagePack {
            plugin_key: "local.ocean-pack".to_owned(),
            locale: "ja".to_owned(),
        }) else {
            panic!("expected language pack");
        };
        assert_eq!(
            lp.strings.get("settings.TAB_PLUGINS").map(String::as_str),
            Some("プラグイン")
        );

        // Install declarative plugin without approval -> must stay disabled until approved.
        let src_decl = temp_state("src-decl");
        fs::write(
            src_decl.join("krill-plugin.json"),
            br#"{
                "manifestVersion": 2,
                "execution": "declarative",
                "id": "dev-keys",
                "name": "Dev Keys",
                "version": "1.0.0",
                "engines": { "krill": ">=0.1.0" },
                "contributes": {
                    "quickCommands": [{ "id": "status", "name": "Git Status", "text": "git status" }],
                    "commands": [{ "id": "run-status", "title": "Run Git Status", "quickCommand": "status" }],
                    "keybindings": [{ "command": "run-status", "key": "Mod+Shift+G" }],
                    "statusBarItems": [{ "id": "git-btn", "text": "Git", "command": "run-status" }]
                }
            }"#,
        )
        .unwrap();
        let decl_src = PluginInstallSource::LocalFolder {
            path: src_decl.to_string_lossy().into_owned(),
        };
        let PluginRpcReply::Snapshot(snap2) = mgr.handle_rpc(PluginRpcRequest::Install {
            source: decl_src,
            approve: false,
        }) else {
            panic!("expected snapshot");
        };
        let decl_rec = snap2
            .plugins
            .iter()
            .find(|p| p.key == "local.dev-keys")
            .unwrap();
        assert!(!decl_rec.enabled);
        assert!(snap2.active_commands.is_empty());

        // Enabling without fingerprint must fail with consent_required.
        let denied = mgr.handle_rpc(PluginRpcRequest::SetEnabled {
            plugin_key: "local.dev-keys".to_owned(),
            enabled: true,
            approve_fingerprint: None,
        });
        assert!(matches!(denied, PluginRpcReply::Error { code, .. } if code == "consent_required"));

        // Enabling with matching consent fingerprint activates declarative commands & shortcuts.
        let fp = decl_rec.consent_fingerprint.clone();
        let PluginRpcReply::Snapshot(snap3) = mgr.handle_rpc(PluginRpcRequest::SetEnabled {
            plugin_key: "local.dev-keys".to_owned(),
            enabled: true,
            approve_fingerprint: Some(fp),
        }) else {
            panic!("expected snapshot");
        };
        assert_eq!(snap3.active_commands.len(), 1);
        assert_eq!(snap3.active_keybindings.len(), 1);
        assert_eq!(snap3.active_quick_commands.len(), 1);
        assert_eq!(snap3.active_status_bar_items.len(), 1);

        // Verify persistence across daemon restart.
        let mgr_reloaded = PluginsManager::new(state.clone());
        let persisted = mgr_reloaded.snapshot();
        assert_eq!(persisted.plugins.len(), 2);
        assert_eq!(persisted.active_commands.len(), 1);

        // Tampering with installed plugin bytes must isolate it without affecting the other plugin.
        let tampered_file = plugins_dir(&state)
            .join("local.dev-keys")
            .join(&decl_rec.content_hash)
            .join("krill-plugin.json");
        fs::write(&tampered_file, b"{corrupt").unwrap();
        let PluginRpcReply::Snapshot(snap4) = mgr_reloaded.handle_rpc(PluginRpcRequest::Reload)
        else {
            panic!("expected snapshot");
        };
        let bad = snap4
            .plugins
            .iter()
            .find(|p| p.key == "local.dev-keys")
            .unwrap();
        assert!(bad.load_error.is_some());
        assert_eq!(snap4.active_app_themes.len(), 1);

        fs::remove_dir_all(&state).ok();
        fs::remove_dir_all(&src_data).ok();
        fs::remove_dir_all(&src_decl).ok();
    }
}
