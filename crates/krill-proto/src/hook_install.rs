//! Shared hook installation, receipts, conflict checks and item-wise rollback.
//! Callers resolve configuration roots and obtain consent before applying a plan.
//! Paths must have environment-root symlinks resolved; selected files and their
//! descendants still reject symlinks. No process environment is changed here.

mod codex;
mod json;
pub mod store;

use std::ffi::OsStr;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::agent::hooks::{self, Agent};
use serde::{Deserialize, Serialize};

pub use codex::Record as CodexRecord;
use store::error;

/// Whether verified Krill session hooks may replace older Codex trust hashes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexTrust {
    Preserve,
    /// Used when the user has enabled automatic status-hook installation.
    Refresh,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetAgent {
    Claude,
    Other(Agent),
}

impl TargetAgent {
    pub fn parse(id: &str) -> Option<Self> {
        if id == "claude" {
            Some(Self::Claude)
        } else {
            Agent::parse(id).map(Self::Other)
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Other(a) => a.id(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub agent: String,
    pub complete: bool,
    pub changes: Vec<Change>,
    pub codex: Option<CodexRecord>,
}

impl Receipt {
    /// Whether this completed receipt records a superseded hook wrapper that should be
    /// replaced in place when installing hooks again.
    #[must_use]
    pub fn needs_upgrade(&self) -> bool {
        if !self.complete {
            return false;
        }
        if self
            .codex
            .as_ref()
            .is_some_and(|codex| codex.command.starts_with(hooks::POWERSHELL_CODEX_PREFIX))
        {
            return true;
        }
        if self.agent == Agent::Agy.id() && self.is_legacy_agy() {
            return true;
        }
        if self.agent == Agent::OpenCode.id() && self.is_legacy_opencode() {
            return true;
        }
        self.agent == Agent::Pi.id() && self.is_legacy_pi()
    }

    fn is_legacy_agy(&self) -> bool {
        self.changes.iter().any(|change| {
            change.after.contains("hook agy")
                && !change.after.contains(hooks::AGY_ASYNC_HOOK_MARKER)
        })
    }

    fn is_legacy_opencode(&self) -> bool {
        let has_server_v2 = self.changes.iter().any(|c| {
            c.path.file_name().is_some_and(|n| n == "krill.js")
                && c.after.contains(hooks::OPENCODE_HOOK_MARKER)
        });
        let has_tui_plugin = self.changes.iter().any(|c| {
            c.path.file_name().is_some_and(|n| n == "tui.js")
                && c.after.contains(hooks::OPENCODE_HOOK_MARKER)
        });
        let has_tui_config = self.changes.iter().any(|c| {
            c.path
                .file_name()
                .is_some_and(|n| n == "tui.json" || n == "tui.jsonc")
        });
        !(has_server_v2 && has_tui_plugin && has_tui_config)
    }

    fn is_legacy_pi(&self) -> bool {
        self.changes.is_empty()
            || !self
                .changes
                .iter()
                .all(|change| change.after.contains(hooks::PI_EXTENSION_MARKER))
    }
}

fn is_script_change_path(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| matches!(ext, "js" | "mjs" | "cjs" | "ts" | "mts"))
}

fn same_change_path(a: &Path, b: &Path) -> bool {
    a == b
        || std::fs::canonicalize(a)
            .ok()
            .zip(std::fs::canonicalize(b).ok())
            .is_some_and(|(ca, cb)| ca == cb)
}

fn opencode_tui_paths(server_plugin: &Path) -> io::Result<(PathBuf, PathBuf)> {
    let parent = server_plugin
        .parent()
        .ok_or_else(|| error("missing OpenCode plugin parent directory"))?;
    let config_dir = if parent.file_name().is_some_and(|n| n == "plugins") {
        parent
            .parent()
            .ok_or_else(|| error("missing OpenCode config directory"))?
    } else {
        parent
    };
    let tui_plugin = parent.join("krill-tui").join("tui.js");
    let tui_config = crate::user_dirs::opencode_tui_config(config_dir);
    Ok((tui_plugin, tui_config))
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub path: PathBuf,
    pub before: Option<String>,
    pub after: String,
}

#[derive(Debug)]
struct Edit {
    path: PathBuf,
    current: Option<String>,
    next: Option<String>,
}

/// Whether to add hooks or remove only the receipt-owned additions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Install,
    Uninstall,
}

/// A reviewed snapshot. Preparation reads files but never creates locks, backups or receipts.
/// Applying rechecks every snapshot while holding the shared `hooks/install.lock`.
pub struct Plan {
    action: Action,
    receipt_path: PathBuf,
    previous: Option<String>,
    receipt: Receipt,
    edits: Vec<Edit>,
    codex: Option<codex::Plan>,
}

impl std::fmt::Debug for Plan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Plan")
            .field("action", &self.action)
            .field("receipt", &self.receipt)
            .field("edits", &self.edits)
            .finish_non_exhaustive()
    }
}

impl Plan {
    /// Prepare installation or rollback using explicit config, state and executable paths.
    /// `path` is the selected config file (Codex: `config.toml`, `OpenCode`: plugin file).
    /// `None` means hooks are already recorded for install, or no receipt exists for uninstall.
    /// An incomplete installation is an error until uninstall recovers it.
    pub fn prepare(
        action: Action,
        agent: TargetAgent,
        path: &Path,
        state: &Path,
        exe: &Path,
    ) -> io::Result<Option<Self>> {
        Self::prepare_with_path(action, agent, path, state, exe, None)
    }

    /// [`Plan::prepare`] with the `PATH` used to find `codex app-server`.
    /// GUI apps launched from Finder inherit launchd's minimal `PATH`, so they pass the login shell's.
    pub fn prepare_with_path(
        action: Action,
        agent: TargetAgent,
        path: &Path,
        state: &Path,
        exe: &Path,
        search: Option<&OsStr>,
    ) -> io::Result<Option<Self>> {
        Self::prepare_with_trust(
            action,
            agent,
            path,
            state,
            exe,
            search,
            CodexTrust::Preserve,
        )
    }

    /// Like `prepare_with_path`, with an explicit policy for existing Codex session trust.
    /// Refreshed hashes come from Codex itself for the exact Krill command; previous
    /// values are recorded and restored on uninstall if they have not changed again.
    pub fn prepare_with_trust(
        action: Action,
        agent: TargetAgent,
        path: &Path,
        state: &Path,
        exe: &Path,
        search: Option<&OsStr>,
        trust: CodexTrust,
    ) -> io::Result<Option<Self>> {
        let receipt_path = match agent {
            TargetAgent::Claude => state.join("hooks/claude.json"),
            TargetAgent::Other(a) => hooks::receipt(state, a),
        };
        let previous = store::read(&receipt_path)?;
        #[cfg(windows)]
        if action == Action::Install && agent == TargetAgent::Other(Agent::Agy) {
            // Antigravity's Windows hook shell is undocumented; its POSIX command cannot run there.
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Antigravity status hooks are not supported on Windows",
            ));
        }
        let command = match agent {
            TargetAgent::Claude => {
                let exe_str = exe
                    .to_str()
                    .ok_or_else(|| error("krill executable path is not UTF-8"))?;
                #[cfg(windows)]
                {
                    exe_str.to_owned()
                }
                #[cfg(not(windows))]
                {
                    format!(
                        "if [ -n \"${{MK_PANE_ID:-}}\" ]; then exec {} hook claude; else printf '{{}}\\n'; fi",
                        hooks::shell_quote(exe_str)
                    )
                }
            }
            TargetAgent::Other(a) => {
                hooks::command(exe, a).ok_or_else(|| error("krill executable path is not UTF-8"))?
            }
        };
        // A complete receipt is kept, except:
        // - an old Windows Codex PowerShell command that npm's codex.cmd cannot start
        // - a legacy synchronous Antigravity (`agy`) command that can block `PreToolUse` with SIGKILL
        // - a legacy v1-only OpenCode plugin (missing v2 default export / TUI plugin / tui.json)
        // - a legacy synchronous Pi extension (missing lifecycle events / marker)
        let mut superseded_codex = None;
        let mut superseded_changes: Option<Vec<Change>> = None;
        if action == Action::Install && previous.is_some() {
            let existing: Receipt = serde_json::from_str(previous.as_deref().unwrap_or(""))?;
            if !existing.complete {
                return Err(error(
                    "interrupted hook installation; uninstall to recover first",
                ));
            }
            let legacy_agy = agent == TargetAgent::Other(Agent::Agy) && existing.is_legacy_agy();
            let legacy_opencode =
                agent == TargetAgent::Other(Agent::OpenCode) && existing.is_legacy_opencode();
            let legacy_pi = agent == TargetAgent::Other(Agent::Pi) && existing.is_legacy_pi();
            superseded_codex = existing.codex.filter(|record| {
                codex::same_config_path(&record.path, path)
                    && record.command != command
                    && record.command.starts_with(hooks::POWERSHELL_CODEX_PREFIX)
            });
            if legacy_agy || legacy_opencode || legacy_pi {
                superseded_changes = Some(existing.changes);
            }
            if superseded_codex.is_none() && superseded_changes.is_none() {
                return Ok(None);
            }
        }
        let trust = if superseded_codex.is_some() {
            CodexTrust::Refresh
        } else {
            trust
        };
        let mut codex_plan = None;
        let receipt = if action == Action::Install {
            let find_superseded = |target: &Path| {
                superseded_changes.as_ref().and_then(|list| {
                    list.iter()
                        .find(|change| same_change_path(&change.path, target))
                })
            };
            let resolve_script_before = |target: &Path| -> io::Result<Option<String>> {
                let current = store::read(target)?;
                if let Some(old) = find_superseded(target) {
                    match current {
                        Some(ref text) if text == &old.after => return Ok(old.before.clone()),
                        Some(_) => {
                            return Err(io::Error::new(
                                io::ErrorKind::AlreadyExists,
                                "agent extension path was modified; refusing to overwrite",
                            ));
                        }
                        None => return Ok(None),
                    }
                }
                if current.is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "agent extension path already exists; refusing to overwrite",
                    ));
                }
                Ok(None)
            };
            let resolve_json_before = |target: &Path| -> io::Result<Option<String>> {
                if let Some(old) = find_superseded(target) {
                    match store::read(target)? {
                        Some(current) if current == old.after => Ok(old.before.clone()),
                        Some(current) => Ok(Some(json::uninstall(
                            &current,
                            old.before.as_deref(),
                            &old.after,
                        )?)),
                        None => Ok(None),
                    }
                } else {
                    store::read(target)
                }
            };
            let changes = if agent == TargetAgent::Other(Agent::Codex) {
                let codex_home = path.parent().ok_or_else(|| error("missing Codex home"))?;
                let mut plan = codex::Plan::install(codex_home, &command, search, trust)?;
                if let Some(old) = &superseded_codex {
                    plan.record.supersede(old);
                }
                codex_plan = Some(plan);
                Vec::new()
            } else if agent == TargetAgent::Other(Agent::OpenCode) {
                let server_path = path.to_path_buf();
                let server_before = resolve_script_before(&server_path)?;
                let server_after = hooks::opencode_plugin(exe)
                    .ok_or_else(|| error("krill executable path is not UTF-8"))?;
                let (tui_plugin_path, tui_config_path) = opencode_tui_paths(&server_path)?;
                let tui_plugin_before = resolve_script_before(&tui_plugin_path)?;
                let tui_plugin_after = hooks::opencode_tui_plugin(exe)
                    .ok_or_else(|| error("krill executable path is not UTF-8"))?;
                let tui_plugin_url = hooks::path_to_file_url(&tui_plugin_path)
                    .ok_or_else(|| error("OpenCode TUI plugin path is not UTF-8"))?;
                let tui_config_before = resolve_json_before(&tui_config_path)?;
                let tui_config_after = hooks::install_opencode_tui_json(
                    tui_config_before.as_deref(),
                    &tui_plugin_url,
                )?;
                vec![
                    Change {
                        path: server_path,
                        before: server_before,
                        after: server_after,
                    },
                    Change {
                        path: tui_plugin_path,
                        before: tui_plugin_before,
                        after: tui_plugin_after,
                    },
                    Change {
                        path: tui_config_path,
                        before: tui_config_before,
                        after: tui_config_after,
                    },
                ]
            } else if agent == TargetAgent::Other(Agent::Pi) {
                let pi_path = path.to_path_buf();
                let before = resolve_script_before(&pi_path)?;
                let after = hooks::pi_extension(exe)
                    .ok_or_else(|| error("krill executable path is not UTF-8"))?;
                vec![Change {
                    path: pi_path,
                    before,
                    after,
                }]
            } else {
                let path = path.to_path_buf();
                let before = resolve_json_before(&path)?;
                let after = match agent {
                    TargetAgent::Claude => install_claude_json(before.as_deref(), &command)?,
                    TargetAgent::Other(a) => json::install(before.as_deref(), a, &command)?,
                };
                vec![Change {
                    path,
                    before,
                    after,
                }]
            };
            Receipt {
                agent: agent.id().to_owned(),
                complete: false,
                changes,
                codex: codex_plan.as_ref().map(|p| p.record.clone()),
            }
        } else {
            let Some(text) = &previous else {
                return Ok(None);
            };
            let receipt: Receipt = serde_json::from_str(text)?;
            if receipt.agent != agent.id() {
                return Err(error("receipt agent mismatch"));
            }
            if let Some(record) = &receipt.codex {
                codex_plan = Some(codex::Plan::uninstall(record, search)?);
            }
            receipt
        };
        let mut edits = Vec::new();
        for change in &receipt.changes {
            let current = store::read(&change.path)?;
            let next = if action == Action::Install {
                Some(change.after.clone())
            } else if current == change.before || current.is_none() {
                current.clone()
            } else if current.as_deref() == Some(&change.after) {
                change.before.clone()
            } else if is_script_change_path(&change.path) {
                eprintln!(
                    "preserved modified {} extension: {}",
                    agent.id(),
                    change.path.display()
                );
                current.clone()
            } else {
                let text = current
                    .as_deref()
                    .ok_or_else(|| error("configuration disappeared"))?;
                Some(json::uninstall(
                    text,
                    change.before.as_deref(),
                    &change.after,
                )?)
            };
            edits.push(Edit {
                path: change.path.clone(),
                current,
                next,
            });
        }
        Ok(Some(Self {
            action,
            receipt_path,
            previous,
            receipt,
            edits,
            codex: codex_plan,
        }))
    }

    /// Render the same review diff as `krill hook install|uninstall`.
    pub fn write_diff(&self, writer: &mut impl Write) -> io::Result<()> {
        for edit in &self.edits {
            if edit.current == edit.next {
                continue;
            }
            writeln!(
                writer,
                "--- {}\n+++ {}",
                edit.path.display(),
                edit.path.display()
            )?;
            for line in edit.current.as_deref().unwrap_or("").lines() {
                writeln!(writer, "-{line}")?;
            }
            for line in edit.next.as_deref().unwrap_or("").lines() {
                writeln!(writer, "+{line}")?;
            }
        }
        if let Some(plan) = &self.codex {
            plan.diff(writer)?;
        }
        Ok(())
    }

    /// Apply after consent. Failures preserve originals or a pending receipt for uninstall recovery.
    /// Codex trust is still persisted through its version-checked RPC writer.
    pub fn apply(self) -> io::Result<Receipt> {
        let Self {
            action,
            receipt_path,
            previous,
            mut receipt,
            edits,
            codex: mut codex_plan,
        } = self;
        // Hold the receipt lock through all writes. Recheck the reviewed snapshots after consent.
        let _lock = store::lock(
            receipt_path
                .parent()
                .ok_or_else(|| error("missing receipt parent"))?,
        )?;
        if store::read(&receipt_path)? != previous {
            return Err(error("hook receipt changed; rerun to review"));
        }
        for edit in &edits {
            if store::read(&edit.path)? != edit.current {
                return Err(error("configuration changed; rerun to review"));
            }
        }
        if let Some(plan) = &codex_plan
            && store::read(&plan.record.path)? != plan.original
        {
            return Err(error("Codex configuration changed; rerun to review"));
        }
        if action == Action::Install {
            // Write intent first. A crash or partial failure can be recovered by uninstall without
            // guessing ownership, including a Codex writer which committed before losing its reply.
            let text = serde_json::to_string_pretty(&receipt)? + "\n";
            if u64::try_from(text.len()).unwrap_or(u64::MAX) > store::LIMIT {
                return Err(error(
                    "installation receipt exceeds 4 MiB; configuration was not changed",
                ));
            }
            store::replace(&receipt_path, previous.as_deref(), Some(&text))?;
        }
        for edit in edits {
            store::replace(&edit.path, edit.current.as_deref(), edit.next.as_deref())?;
        }
        if let Some(plan) = &mut codex_plan {
            plan.apply()?;
        }
        if action == Action::Install {
            let pending = serde_json::to_string_pretty(&receipt)? + "\n";
            receipt.complete = true;
            let completed = serde_json::to_string_pretty(&receipt)? + "\n";
            store::replace(&receipt_path, Some(&pending), Some(&completed))?;
        }
        if action == Action::Uninstall {
            store::replace(&receipt_path, previous.as_deref(), None)?;
        }
        Ok(receipt)
    }
}

/// Install with consent already obtained by the caller. Returns `None` when already recorded.
/// CLI and GUI use the same state root to share the receipt and installation lock.
/// Parsing, path validation and optimistic-conflict errors never overwrite user settings.
pub fn install_hooks(
    agent: TargetAgent,
    path: &Path,
    state: &Path,
    executable: &Path,
) -> io::Result<Option<Receipt>> {
    Plan::prepare(Action::Install, agent, path, state, executable)?
        .map(Plan::apply)
        .transpose()
}

/// Trust the exact Krill session-hook `command` in another Codex home, e.g. an account profile.
/// Codex trusts session hooks per `CODEX_HOME`, so that home's Codex computes the hashes and
/// persists them through its version-checked writer; stale hashes under the same keys are
/// replaced. Returns whether it wrote. Callers pass a completed receipt's command (consent)
/// and a symlink-free `home`; no receipt is written, so the installer's rollback is unchanged.
pub fn refresh_codex_trust(home: &Path, command: &str, search: Option<&OsStr>) -> io::Result<bool> {
    let mut plan = codex::Plan::install(home, command, search, CodexTrust::Refresh)?;
    if plan.record.added.is_empty() {
        return Ok(false);
    }
    plan.apply()?;
    Ok(true)
}

/// 계정 프로필의 `settings.json`은 기본 `~/.claude/settings.json`을 가리키는 링크다.
/// 훅 저장소는 링크를 거부하므로 그 경우에만 기본 파일을 대상으로 삼는다.
#[must_use]
pub fn claude_settings_path(config_dir: &Path, home: &Path) -> PathBuf {
    let path = config_dir.join("settings.json");
    let host = home.join(".claude").join("settings.json");
    let shared = path.is_symlink()
        && path
            .canonicalize()
            .ok()
            .zip(host.canonicalize().ok())
            .is_some_and(|(linked, host)| linked == host);
    if shared { host } else { path }
}

fn install_claude_json(before: Option<&str>, command: &str) -> io::Result<String> {
    hooks::install_claude_json(before, command)
}

#[cfg(test)]
mod tests;
