//! IPC RPC DTOs between `krilld` and clients (`krill-app`, `krill` CLI, mobile PWA).
//!
//! All enum variants are strictly append-only for N-1 postcard compatibility.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::consent::{PluginConsentState, PluginSource, PluginTrustLevel};
use super::manifest::{BuiltInAction, CommandScope, ExecutionProfile, StatusBarTone, ThemeBase};
use crate::theme::Theme as TerminalTheme;

/// Install target supplied by user/CLI/UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PluginInstallSource {
    LocalFolder {
        path: String,
    },
    Git {
        url: String,
        ref_name: Option<String>,
        subpath: Option<String>,
    },
}

/// Concise contribution count summary for list cards and consent dialogs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginContributesSummary {
    pub themes: u16,
    pub terminal_themes: u16,
    pub language_packs: u16,
    pub agent_presets: u16,
    pub screen_rules: u16,
    pub skills: u16,
    pub commands: u16,
    pub keybindings: u16,
    pub quick_commands: u16,
    pub status_bar_items: u16,
}

/// Resolved app theme ready for GPUI `Palette` synthesis and preview swatch display.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedPluginAppTheme {
    pub plugin_key: String,
    pub theme_id: String,
    /// Selection key persisted in `settings.toml` (`plugin:<plugin_key>:<theme_id>`).
    pub selection_key: String,
    pub title: String,
    pub base: ThemeBase,
    /// Validated `#RRGGBB` / `#RRGGBBAA` token map (`--background`, `--foreground`, etc.).
    pub tokens: BTreeMap<String, String>,
    /// Any contrast or token warnings recorded while parsing.
    pub warnings: Vec<String>,
}

/// Resolved terminal theme ready for `terminal_themes` and `FEAT_THEME` push.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedPluginTerminalTheme {
    pub plugin_key: String,
    pub theme_id: String,
    /// Selection key (`plugin:<plugin_key>:<theme_id>`).
    pub selection_key: String,
    pub title: String,
    pub is_dark: bool,
    pub theme: TerminalTheme,
}

/// Metadata for an installed active language pack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginLanguagePackMeta {
    pub plugin_key: String,
    pub locale: String,
    pub display_name: String,
    pub entry_count: u32,
}

/// Full translation table for an active language pack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedPluginLanguagePack {
    pub plugin_key: String,
    pub locale: String,
    pub display_name: String,
    pub strings: BTreeMap<String, String>,
}

/// Active declarative command exposed in the command palette and shortcut bindings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginActiveCommand {
    pub plugin_key: String,
    pub plugin_name: String,
    pub command_id: String,
    pub title: String,
    pub scope: CommandScope,
    pub action: Option<BuiltInAction>,
    pub quick_command_text: Option<String>,
}

/// Active keybinding bound to a declarative plugin command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginActiveKeybinding {
    pub plugin_key: String,
    pub command_id: String,
    /// Normalized chord (`mod+shift+k`).
    pub chord: String,
    pub scope: CommandScope,
}

/// Cross-plugin keybinding conflict isolated at reconcile time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginKeybindingConflict {
    pub chord: String,
    pub plugin_keys: Vec<String>,
}

/// Active quick terminal command contributed by a `declarative` plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginActiveQuickCommand {
    pub plugin_key: String,
    pub plugin_name: String,
    pub id: String,
    pub name: String,
    pub text: String,
}

/// Active declarative status bar pill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginActiveStatusBarItem {
    pub plugin_key: String,
    pub plugin_name: String,
    pub id: String,
    pub text: String,
    pub tone: StatusBarTone,
    pub tooltip: Option<String>,
    pub command_id: Option<String>,
}

/// Active skill metadata contributed by a `data` plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginActiveSkillMeta {
    pub plugin_key: String,
    pub skill_id: String,
    pub title: String,
    pub rel_path: String,
}

/// Active agent preset contributed by a `data` plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginActiveAgentPreset {
    pub plugin_key: String,
    pub id: String,
    pub name: String,
    pub bin: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

/// Active screen rule set contributed by a `data` plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginActiveScreenRule {
    pub plugin_key: String,
    pub id: String,
    pub agent: String,
    pub waiting_patterns: Vec<String>,
    pub blocked_patterns: Vec<String>,
    pub working_patterns: Vec<String>,
}

/// Record describing one discovered/installed plugin (healthy or isolated-with-error).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginRecord {
    pub key: String,
    pub id: String,
    pub publisher: String,
    pub name: String,
    pub version: String,
    pub description: Option<String>,
    pub author: Option<String>,
    pub license: Option<String>,
    pub repository: Option<String>,
    pub homepage: Option<String>,
    pub execution: ExecutionProfile,
    pub source: PluginSource,
    pub trust: PluginTrustLevel,
    pub enabled: bool,
    pub consent_state: PluginConsentState,
    pub content_hash: String,
    pub consent_fingerprint: String,
    pub installed_at_ms: u64,
    pub has_rollback: bool,
    pub summary: PluginContributesSummary,
    /// Non-empty when manifest or contribution loading failed (plugin isolated, app unaffected).
    pub load_error: Option<String>,
    /// Warnings (e.g. dropped contrast-failing tokens or keybinding conflicts).
    pub warnings: Vec<String>,
}

/// Preview returned before installation or re-consent so UI/CLI can render a review card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginInstallPreview {
    pub key: String,
    pub id: String,
    pub publisher: String,
    pub name: String,
    pub version: String,
    pub description: Option<String>,
    pub author: Option<String>,
    pub license: Option<String>,
    pub execution: ExecutionProfile,
    pub source: PluginSource,
    pub trust: PluginTrustLevel,
    pub content_hash: String,
    pub consent_fingerprint: String,
    pub file_count: u32,
    pub total_bytes: u64,
    pub summary: PluginContributesSummary,
    pub keybinding_conflicts: Vec<String>,
    pub already_installed: bool,
    pub needs_consent: bool,
    pub warnings: Vec<String>,
}

/// One audit/diagnostic log line for Settings -> Plugins and `krill plugin logs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginLogEntry {
    pub timestamp_ms: u64,
    pub plugin_key: String,
    pub level: String,
    pub event: String,
    pub detail: String,
}

/// Full daemon plugin snapshot delivered to `krill-app`, `krill` CLI, and mobile bridge.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginSnapshot {
    pub system_enabled: bool,
    pub revision: u64,
    pub plugins: Vec<PluginRecord>,
    pub dev_folders: Vec<String>,
    pub keybinding_conflicts: Vec<PluginKeybindingConflict>,
    pub active_app_themes: Vec<ResolvedPluginAppTheme>,
    pub active_terminal_themes: Vec<ResolvedPluginTerminalTheme>,
    pub active_language_packs: Vec<PluginLanguagePackMeta>,
    pub active_commands: Vec<PluginActiveCommand>,
    pub active_keybindings: Vec<PluginActiveKeybinding>,
    pub active_quick_commands: Vec<PluginActiveQuickCommand>,
    pub active_status_bar_items: Vec<PluginActiveStatusBarItem>,
    pub active_skills: Vec<PluginActiveSkillMeta>,
    pub active_agent_presets: Vec<PluginActiveAgentPreset>,
    pub active_screen_rules: Vec<PluginActiveScreenRule>,
}

/// Client -> daemon plugin RPC requests (`PLUGIN_REQ = 0x49`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PluginRpcRequest {
    List,
    GetLogs {
        plugin_key: Option<String>,
        limit: u16,
    },
    SetSystemEnabled {
        enabled: bool,
    },
    InspectSource {
        source: PluginInstallSource,
    },
    Install {
        source: PluginInstallSource,
        approve: bool,
    },
    SetEnabled {
        plugin_key: String,
        enabled: bool,
        approve_fingerprint: Option<String>,
    },
    Rollback {
        plugin_key: String,
    },
    Remove {
        plugin_key: String,
    },
    AddDevFolder {
        path: String,
    },
    RemoveDevFolder {
        path: String,
    },
    Reload,
    ReadLanguagePack {
        plugin_key: String,
        locale: String,
    },
    ReadSkill {
        plugin_key: String,
        skill_id: String,
    },
}

/// Daemon -> client plugin RPC replies (`PLUGIN_REPLY = 0x69`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PluginRpcReply {
    Snapshot(PluginSnapshot),
    Logs(Vec<PluginLogEntry>),
    Preview(PluginInstallPreview),
    LanguagePack(ResolvedPluginLanguagePack),
    Skill {
        plugin_key: String,
        skill_id: String,
        title: String,
        content: String,
    },
    Error {
        code: String,
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::{decode_reply, decode_request, encode_reply, encode_request};

    #[test]
    fn postcard_ipc_round_trips_populated_plugin_snapshot_and_preview() {
        let snap = PluginSnapshot {
            system_enabled: true,
            revision: 3,
            plugins: vec![PluginRecord {
                key: "local.ocean".to_owned(),
                id: "ocean".to_owned(),
                publisher: "local".to_owned(),
                name: "Ocean".to_owned(),
                version: "1.0.0".to_owned(),
                description: Some("desc".to_owned()),
                author: Some("Alice".to_owned()),
                license: Some("MIT".to_owned()),
                repository: None,
                homepage: None,
                execution: ExecutionProfile::Data,
                source: PluginSource::LocalFolder {
                    path: "/tmp/ocean".to_owned(),
                },
                trust: PluginTrustLevel::Local,
                enabled: true,
                consent_state: PluginConsentState::Approved,
                content_hash: "a".repeat(64),
                consent_fingerprint: "b".repeat(64),
                installed_at_ms: 1_700_000_000_000,
                has_rollback: false,
                summary: PluginContributesSummary {
                    themes: 1,
                    ..Default::default()
                },
                load_error: None,
                warnings: Vec::new(),
            }],
            ..Default::default()
        };
        let reply = PluginRpcReply::Snapshot(snap.clone());
        let frame = encode_reply(&reply).unwrap();
        let (kind, body) = (frame[4], &frame[5..]);
        let decoded = decode_reply(kind, body).unwrap();
        assert_eq!(decoded, reply);

        let preview = PluginRpcReply::Preview(PluginInstallPreview {
            key: "alice.dev".to_owned(),
            id: "dev".to_owned(),
            publisher: "alice".to_owned(),
            name: "Dev".to_owned(),
            version: "1.0.0".to_owned(),
            description: None,
            author: None,
            license: None,
            execution: ExecutionProfile::Declarative,
            source: PluginSource::Git {
                url: "https://github.com/alice/dev.git".to_owned(),
                ref_name: Some("v1.0.0".to_owned()),
                commit: "c".repeat(40),
                subpath: None,
            },
            trust: PluginTrustLevel::UnverifiedGit,
            content_hash: "a".repeat(64),
            consent_fingerprint: "b".repeat(64),
            file_count: 2,
            total_bytes: 1024,
            summary: PluginContributesSummary::default(),
            keybinding_conflicts: Vec::new(),
            already_installed: false,
            needs_consent: true,
            warnings: Vec::new(),
        });
        let pframe = encode_reply(&preview).unwrap();
        assert_eq!(decode_reply(pframe[4], &pframe[5..]).unwrap(), preview);

        let req = PluginRpcRequest::Install {
            source: PluginInstallSource::LocalFolder {
                path: "/tmp/ocean".to_owned(),
            },
            approve: true,
        };
        let rframe = encode_request(&req).unwrap();
        assert_eq!(decode_request(rframe[4], &rframe[5..]).unwrap(), req);
    }
}
