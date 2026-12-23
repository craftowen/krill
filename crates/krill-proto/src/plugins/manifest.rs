//! `krill-plugin.json` manifest v2 schema, strict validation, path safety,
//! publisher derivation, and Tier 0 (`data`) / Tier 1 (`declarative`) contribution types.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

/// Current manifest format version.
pub const MANIFEST_VERSION: u32 = 2;
/// Manifest file name at a plugin root directory.
pub const MANIFEST_FILE_NAME: &str = "krill-plugin.json";

/// Maximum manifest JSON file size (256 KiB).
pub const MAX_MANIFEST_BYTES: usize = 256 * 1024;
/// Maximum JSON file size for an app or terminal theme (32 KiB).
pub const MAX_THEME_FILE_BYTES: usize = 32 * 1024;
/// Maximum JSON file size for a language pack (512 KiB).
pub const MAX_LANGUAGE_PACK_BYTES: usize = 512 * 1024;
/// Maximum entries in a language pack.
pub const MAX_LANGUAGE_PACK_ENTRIES: usize = 4_096;
/// Maximum file size for an agent preset or screen rules file (64 KiB).
pub const MAX_RULE_FILE_BYTES: usize = 64 * 1024;
/// Maximum file size for a skill markdown file (256 KiB).
pub const MAX_SKILL_FILE_BYTES: usize = 256 * 1024;

pub const MAX_THEMES: usize = 64;
pub const MAX_TERMINAL_THEMES: usize = 64;
pub const MAX_LANGUAGE_PACKS: usize = 16;
pub const MAX_AGENT_PRESETS: usize = 32;
pub const MAX_SCREEN_RULES: usize = 32;
pub const MAX_SKILLS: usize = 64;
pub const MAX_COMMANDS: usize = 256;
pub const MAX_KEYBINDINGS: usize = 256;
pub const MAX_QUICK_COMMANDS: usize = 64;
pub const MAX_STATUS_BAR_ITEMS: usize = 4;

const RESERVED_IDENTIFIERS: &[&str] = &["constructor", "prototype", "__proto__"];
const RESERVED_PUBLISHERS: &[&str] = &[
    "craftowen",
    "krill",
    "official",
    "anthropic",
    "openai",
    "github",
];
const WINDOWS_DEVICE_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Monotonic least-privilege execution tier declared by a plugin manifest.
///
/// Option B supports `Data` (Tier 0) and `Declarative` (Tier 1); higher tiers
/// (`sandboxed-ui`, `trusted-worker`) are rejected cleanly with a clear error until
/// future phases enable them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExecutionProfile {
    Data,
    Declarative,
}

impl ExecutionProfile {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Data => "data",
            Self::Declarative => "declarative",
        }
    }
}

/// Author metadata inside `krill-plugin.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginAuthor {
    pub name: String,
    #[serde(default)]
    pub url: Option<String>,
}

/// Host compatibility constraints (`engines.krill: ">=x.y.z"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginEngines {
    pub krill: String,
}

/// App or terminal theme contribution entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ThemeContribution {
    pub id: String,
    pub title: String,
    pub path: String,
}

/// Interface translation pack entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LanguagePackContribution {
    pub locale: String,
    pub path: String,
    #[serde(default)]
    pub display_name: Option<String>,
}

/// Declarative coding-agent preset entry (TOML/JSON matching `AgentProfile` shape).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentPresetContribution {
    pub id: String,
    pub title: String,
    pub path: String,
}

/// Declarative screen state detection rules entry (TOML/JSON).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScreenRuleContribution {
    pub id: String,
    pub path: String,
}

/// Agent skill markdown file entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SkillContribution {
    pub id: String,
    pub title: String,
    pub path: String,
}

/// Where a declarative command or shortcut is active.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CommandScope {
    #[default]
    Global,
    Workspace,
}

/// Closed set of safe built-in Krill UI actions a `declarative` command may trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BuiltInAction {
    #[serde(rename = "settings.open")]
    SettingsOpen,
    #[serde(rename = "settings.appearance")]
    SettingsAppearance,
    #[serde(rename = "settings.plugins")]
    SettingsPlugins,
    #[serde(rename = "settings.shortcuts")]
    SettingsShortcuts,
    #[serde(rename = "jump.open")]
    JumpOpen,
    #[serde(rename = "commands.open")]
    CommandsOpen,
    #[serde(rename = "sidebar.toggle")]
    SidebarToggle,
    #[serde(rename = "rightPanel.toggle")]
    RightPanelToggle,
    #[serde(rename = "rightPanel.files")]
    RightPanelFiles,
    #[serde(rename = "rightPanel.search")]
    RightPanelSearch,
    #[serde(rename = "rightPanel.history")]
    RightPanelHistory,
    #[serde(rename = "terminal.new")]
    NewTerminal,
    #[serde(rename = "view.zoomIn")]
    ZoomIn,
    #[serde(rename = "view.zoomOut")]
    ZoomOut,
    #[serde(rename = "view.zoomReset")]
    ZoomReset,
    #[serde(rename = "bots.open")]
    OpenBots,
    #[serde(rename = "automations.open")]
    OpenAutomations,
    #[serde(rename = "artifacts.open")]
    OpenArtifacts,
}

impl BuiltInAction {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SettingsOpen => "settings.open",
            Self::SettingsAppearance => "settings.appearance",
            Self::SettingsPlugins => "settings.plugins",
            Self::SettingsShortcuts => "settings.shortcuts",
            Self::JumpOpen => "jump.open",
            Self::CommandsOpen => "commands.open",
            Self::SidebarToggle => "sidebar.toggle",
            Self::RightPanelToggle => "rightPanel.toggle",
            Self::RightPanelFiles => "rightPanel.files",
            Self::RightPanelSearch => "rightPanel.search",
            Self::RightPanelHistory => "rightPanel.history",
            Self::NewTerminal => "terminal.new",
            Self::ZoomIn => "view.zoomIn",
            Self::ZoomOut => "view.zoomOut",
            Self::ZoomReset => "view.zoomReset",
            Self::OpenBots => "bots.open",
            Self::OpenAutomations => "automations.open",
            Self::OpenArtifacts => "artifacts.open",
        }
    }
}

/// Declarative command palette entry. Must specify either `action` (a built-in Krill action)
/// or `quickCommand` (the id of a quick command contributed by the same plugin).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CommandContribution {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub when: CommandScope,
    #[serde(default)]
    pub action: Option<BuiltInAction>,
    #[serde(default)]
    pub quick_command: Option<String>,
}

/// Keyboard shortcut bound to one of this plugin's contributed commands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KeybindingContribution {
    pub command: String,
    pub key: String,
    #[serde(default)]
    pub when: Option<CommandScope>,
}

/// Quick terminal command snippet contributed by a `declarative` plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QuickCommandContribution {
    pub id: String,
    pub name: String,
    pub text: String,
}

/// Semantic tone for a declarative status bar item.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StatusBarTone {
    #[default]
    Neutral,
    Accent,
    Success,
    Warning,
    Danger,
}

/// Static status bar button contributed by a `declarative` plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StatusBarItemContribution {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub tone: StatusBarTone,
    #[serde(default)]
    pub tooltip: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
}

/// All contribution points supported in `krill-plugin.json` v2 (Option B: Tier 0 + Tier 1).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginContributes {
    #[serde(default)]
    pub themes: Vec<ThemeContribution>,
    #[serde(default)]
    pub terminal_themes: Vec<ThemeContribution>,
    #[serde(default)]
    pub language_packs: Vec<LanguagePackContribution>,
    #[serde(default)]
    pub agent_presets: Vec<AgentPresetContribution>,
    #[serde(default)]
    pub screen_rules: Vec<ScreenRuleContribution>,
    #[serde(default)]
    pub skills: Vec<SkillContribution>,
    #[serde(default)]
    pub commands: Vec<CommandContribution>,
    #[serde(default)]
    pub keybindings: Vec<KeybindingContribution>,
    #[serde(default)]
    pub quick_commands: Vec<QuickCommandContribution>,
    #[serde(default)]
    pub status_bar_items: Vec<StatusBarItemContribution>,
}

/// Top-level `krill-plugin.json` v2 manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginManifest {
    #[serde(rename = "$schema", default)]
    pub schema: Option<String>,
    pub manifest_version: u32,
    pub execution: ExecutionProfile,
    pub id: String,
    #[serde(default)]
    pub publisher: Option<String>,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub author: Option<PluginAuthor>,
    #[serde(default)]
    pub repository: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    pub engines: PluginEngines,
    #[serde(default)]
    pub contributes: PluginContributes,
}

/// Base light/dark slot for an app UI theme JSON file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeBase {
    Dark,
    Light,
}

/// App UI theme file schema (`contributes.themes[*].path`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginAppThemeFile {
    #[serde(default)]
    pub schema_version: Option<u32>,
    pub base: ThemeBase,
    pub tokens: BTreeMap<String, String>,
}

/// Terminal ANSI palette JSON file schema (`contributes.terminalThemes[*].path`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginTerminalThemeFile {
    #[serde(default)]
    pub schema_version: Option<u32>,
    pub mode: ThemeBase,
    pub terminal: BTreeMap<String, String>,
}

/// Language pack JSON file schema (`contributes.languagePacks[*].path`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginLanguagePackFile {
    #[serde(default)]
    pub schema_version: Option<u32>,
    pub locale: String,
    #[serde(default)]
    pub display_name: Option<String>,
    pub strings: BTreeMap<String, String>,
}

/// Agent preset JSON/TOML file schema (`contributes.agentPresets[*].path`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginAgentPresetFile {
    #[serde(default)]
    pub schema_version: Option<u32>,
    pub id: String,
    pub name: String,
    pub bin: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// Screen state detection rule file schema (`contributes.screenRules[*].path`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginScreenRuleFile {
    #[serde(default)]
    pub schema_version: Option<u32>,
    pub agent: String,
    #[serde(default)]
    pub waiting_patterns: Vec<String>,
    #[serde(default)]
    pub blocked_patterns: Vec<String>,
    #[serde(default)]
    pub working_patterns: Vec<String>,
}

/// Validation failure reason for a manifest or contributed file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationError {
    pub field: String,
    pub message: String,
}

impl ValidationError {
    #[must_use]
    pub fn new(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.field, self.message)
    }
}

impl std::error::Error for ValidationError {}

/// Parses and strictly validates a `krill-plugin.json` document.
pub fn parse_and_validate_manifest(
    bytes: &[u8],
    host_version: Option<&str>,
) -> Result<PluginManifest, ValidationError> {
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(ValidationError::new(
            "manifest",
            format!("manifest exceeds {MAX_MANIFEST_BYTES} bytes"),
        ));
    }
    let manifest: PluginManifest = serde_json::from_slice(bytes)
        .map_err(|e| ValidationError::new("manifest", format!("invalid JSON: {e}")))?;
    validate_manifest(&manifest, host_version)?;
    Ok(manifest)
}

/// Validates all semantic, tier, path, and size invariants on a parsed [`PluginManifest`].
pub fn validate_manifest(
    m: &PluginManifest,
    host_version: Option<&str>,
) -> Result<(), ValidationError> {
    if m.manifest_version != MANIFEST_VERSION {
        return Err(ValidationError::new(
            "manifestVersion",
            format!("expected {MANIFEST_VERSION}, got {}", m.manifest_version),
        ));
    }
    if let Some(schema) = &m.schema
        && schema.len() > 2048
    {
        return Err(ValidationError::new("$schema", "exceeds 2048 bytes"));
    }
    validate_kebab_id("id", &m.id)?;
    if let Some(pub_id) = &m.publisher {
        validate_kebab_id("publisher", pub_id)?;
    }
    validate_display_text("name", &m.name, 1, 256)?;
    parse_semver(&m.version).ok_or_else(|| {
        ValidationError::new("version", "must be valid semver (MAJOR.MINOR.PATCH)")
    })?;
    if let Some(desc) = &m.description {
        validate_display_text("description", desc, 0, 4096)?;
    }
    if let Some(author) = &m.author {
        validate_display_text("author.name", &author.name, 1, 128)?;
        if let Some(url) = &author.url {
            validate_https_url("author.url", url)?;
        }
    }
    if let Some(repo) = &m.repository {
        validate_https_url("repository", repo)?;
    }
    if let Some(license) = &m.license
        && (license.trim().is_empty() || license.len() > 128)
    {
        return Err(ValidationError::new(
            "license",
            "must be 1..=128 non-empty characters",
        ));
    }
    if let Some(homepage) = &m.homepage {
        validate_https_url("homepage", homepage)?;
    }
    if let Some(icon) = &m.icon {
        validate_relative_path("icon", icon)?;
    }

    let min_ver = m
        .engines
        .krill
        .strip_prefix(">=")
        .and_then(parse_semver)
        .ok_or_else(|| {
            ValidationError::new(
                "engines.krill",
                "must be formatted as '>=MAJOR.MINOR.PATCH'",
            )
        })?;
    if let Some(host) = host_version {
        let host_ver = parse_semver(host).unwrap_or((0, 0, 0));
        if host_ver < min_ver {
            return Err(ValidationError::new(
                "engines.krill",
                format!("requires Krill {}, current host is {host}", m.engines.krill),
            ));
        }
    }

    validate_contributes(m.execution, &m.contributes)
}

fn validate_contributes(
    exec: ExecutionProfile,
    c: &PluginContributes,
) -> Result<(), ValidationError> {
    if c.themes.len() > MAX_THEMES {
        return Err(ValidationError::new(
            "contributes.themes",
            format!("at most {MAX_THEMES} themes allowed"),
        ));
    }
    let mut theme_ids = BTreeSet::new();
    for (i, t) in c.themes.iter().enumerate() {
        let f = format!("contributes.themes[{i}]");
        validate_kebab_id(&format!("{f}.id"), &t.id)?;
        validate_display_text(&format!("{f}.title"), &t.title, 1, 128)?;
        validate_relative_path(&format!("{f}.path"), &t.path)?;
        if !theme_ids.insert(t.id.as_str()) {
            return Err(ValidationError::new(
                format!("{f}.id"),
                "duplicate app theme id",
            ));
        }
    }

    if c.terminal_themes.len() > MAX_TERMINAL_THEMES {
        return Err(ValidationError::new(
            "contributes.terminalThemes",
            format!("at most {MAX_TERMINAL_THEMES} terminal themes allowed"),
        ));
    }
    let mut term_ids = BTreeSet::new();
    for (i, t) in c.terminal_themes.iter().enumerate() {
        let f = format!("contributes.terminalThemes[{i}]");
        validate_kebab_id(&format!("{f}.id"), &t.id)?;
        validate_display_text(&format!("{f}.title"), &t.title, 1, 128)?;
        validate_relative_path(&format!("{f}.path"), &t.path)?;
        if !term_ids.insert(t.id.as_str()) {
            return Err(ValidationError::new(
                format!("{f}.id"),
                "duplicate terminal theme id",
            ));
        }
    }

    if c.language_packs.len() > MAX_LANGUAGE_PACKS {
        return Err(ValidationError::new(
            "contributes.languagePacks",
            format!("at most {MAX_LANGUAGE_PACKS} language packs allowed"),
        ));
    }
    let mut locales = BTreeSet::new();
    for (i, lp) in c.language_packs.iter().enumerate() {
        let f = format!("contributes.languagePacks[{i}]");
        validate_locale_tag(&format!("{f}.locale"), &lp.locale)?;
        validate_relative_path(&format!("{f}.path"), &lp.path)?;
        if let Some(dn) = &lp.display_name {
            validate_display_text(&format!("{f}.displayName"), dn, 1, 96)?;
        }
        if !locales.insert(lp.locale.to_ascii_lowercase()) {
            return Err(ValidationError::new(
                format!("{f}.locale"),
                "duplicate language pack locale",
            ));
        }
    }

    if c.agent_presets.len() > MAX_AGENT_PRESETS {
        return Err(ValidationError::new(
            "contributes.agentPresets",
            format!("at most {MAX_AGENT_PRESETS} agent presets allowed"),
        ));
    }
    let mut preset_ids = BTreeSet::new();
    for (i, p) in c.agent_presets.iter().enumerate() {
        let f = format!("contributes.agentPresets[{i}]");
        validate_kebab_id(&format!("{f}.id"), &p.id)?;
        validate_display_text(&format!("{f}.title"), &p.title, 1, 128)?;
        validate_relative_path(&format!("{f}.path"), &p.path)?;
        if !preset_ids.insert(p.id.as_str()) {
            return Err(ValidationError::new(
                format!("{f}.id"),
                "duplicate agent preset id",
            ));
        }
    }

    if c.screen_rules.len() > MAX_SCREEN_RULES {
        return Err(ValidationError::new(
            "contributes.screenRules",
            format!("at most {MAX_SCREEN_RULES} screen rule files allowed"),
        ));
    }
    let mut rule_ids = BTreeSet::new();
    for (i, r) in c.screen_rules.iter().enumerate() {
        let f = format!("contributes.screenRules[{i}]");
        validate_kebab_id(&format!("{f}.id"), &r.id)?;
        validate_relative_path(&format!("{f}.path"), &r.path)?;
        if !rule_ids.insert(r.id.as_str()) {
            return Err(ValidationError::new(
                format!("{f}.id"),
                "duplicate screen rule id",
            ));
        }
    }

    if c.skills.len() > MAX_SKILLS {
        return Err(ValidationError::new(
            "contributes.skills",
            format!("at most {MAX_SKILLS} skills allowed"),
        ));
    }
    let mut skill_ids = BTreeSet::new();
    for (i, s) in c.skills.iter().enumerate() {
        let f = format!("contributes.skills[{i}]");
        validate_kebab_id(&format!("{f}.id"), &s.id)?;
        validate_display_text(&format!("{f}.title"), &s.title, 1, 128)?;
        validate_relative_path(&format!("{f}.path"), &s.path)?;
        if !skill_ids.insert(s.id.as_str()) {
            return Err(ValidationError::new(
                format!("{f}.id"),
                "duplicate skill id",
            ));
        }
    }

    let has_declarative = !c.commands.is_empty()
        || !c.keybindings.is_empty()
        || !c.quick_commands.is_empty()
        || !c.status_bar_items.is_empty();
    if has_declarative && exec < ExecutionProfile::Declarative {
        return Err(ValidationError::new(
            "execution",
            "commands, keybindings, quickCommands, and statusBarItems require execution='declarative'",
        ));
    }

    if c.quick_commands.len() > MAX_QUICK_COMMANDS {
        return Err(ValidationError::new(
            "contributes.quickCommands",
            format!("at most {MAX_QUICK_COMMANDS} quick commands allowed"),
        ));
    }
    let mut qc_ids = BTreeSet::new();
    for (i, q) in c.quick_commands.iter().enumerate() {
        let f = format!("contributes.quickCommands[{i}]");
        validate_dotted_id(&format!("{f}.id"), &q.id)?;
        validate_display_text(&format!("{f}.name"), &q.name, 1, 96)?;
        if q.text.trim().is_empty() || q.text.len() > 2048 {
            return Err(ValidationError::new(
                format!("{f}.text"),
                "must be 1..=2048 non-empty bytes",
            ));
        }
        if !qc_ids.insert(q.id.as_str()) {
            return Err(ValidationError::new(
                format!("{f}.id"),
                "duplicate quick command id",
            ));
        }
    }

    if c.commands.len() > MAX_COMMANDS {
        return Err(ValidationError::new(
            "contributes.commands",
            format!("at most {MAX_COMMANDS} commands allowed"),
        ));
    }
    let mut cmd_ids = BTreeSet::new();
    let mut cmd_scopes = BTreeMap::new();
    for (i, cmd) in c.commands.iter().enumerate() {
        let f = format!("contributes.commands[{i}]");
        validate_dotted_id(&format!("{f}.id"), &cmd.id)?;
        validate_display_text(&format!("{f}.title"), &cmd.title, 1, 128)?;
        match (&cmd.action, &cmd.quick_command) {
            (Some(_), None) => {}
            (None, Some(qc_id)) => {
                if !qc_ids.contains(qc_id.as_str()) {
                    return Err(ValidationError::new(
                        format!("{f}.quickCommand"),
                        format!("references unknown quick command '{qc_id}'"),
                    ));
                }
            }
            (Some(_), Some(_)) => {
                return Err(ValidationError::new(
                    f,
                    "specify either action or quickCommand, not both",
                ));
            }
            (None, None) => {
                return Err(ValidationError::new(
                    f,
                    "declarative commands must declare either action or quickCommand",
                ));
            }
        }
        if !cmd_ids.insert(cmd.id.as_str()) {
            return Err(ValidationError::new(
                format!("{f}.id"),
                "duplicate command id",
            ));
        }
        cmd_scopes.insert(cmd.id.as_str(), cmd.when);
    }

    if c.keybindings.len() > MAX_KEYBINDINGS {
        return Err(ValidationError::new(
            "contributes.keybindings",
            format!("at most {MAX_KEYBINDINGS} keybindings allowed"),
        ));
    }
    let mut bound_chords = BTreeSet::new();
    for (i, kb) in c.keybindings.iter().enumerate() {
        let f = format!("contributes.keybindings[{i}]");
        let Some(&cmd_scope) = cmd_scopes.get(kb.command.as_str()) else {
            return Err(ValidationError::new(
                format!("{f}.command"),
                format!("references unknown command '{}'", kb.command),
            ));
        };
        if let Some(when) = kb.when
            && when != cmd_scope
        {
            return Err(ValidationError::new(
                format!("{f}.when"),
                "must match the referenced command's scope",
            ));
        }
        let normalized = normalize_key_chord(&kb.key)
            .ok_or_else(|| ValidationError::new(format!("{f}.key"), "invalid key chord"))?;
        if !bound_chords.insert(normalized) {
            return Err(ValidationError::new(
                format!("{f}.key"),
                "duplicate key chord within plugin",
            ));
        }
    }

    if c.status_bar_items.len() > MAX_STATUS_BAR_ITEMS {
        return Err(ValidationError::new(
            "contributes.statusBarItems",
            format!("at most {MAX_STATUS_BAR_ITEMS} status bar items allowed"),
        ));
    }
    let mut sb_ids = BTreeSet::new();
    for (i, item) in c.status_bar_items.iter().enumerate() {
        let f = format!("contributes.statusBarItems[{i}]");
        validate_kebab_id(&format!("{f}.id"), &item.id)?;
        validate_display_text(&format!("{f}.text"), &item.text, 1, 32)?;
        if let Some(tip) = &item.tooltip {
            validate_display_text(&format!("{f}.tooltip"), tip, 1, 160)?;
        }
        if let Some(cmd) = &item.command
            && !cmd_ids.contains(cmd.as_str())
        {
            return Err(ValidationError::new(
                format!("{f}.command"),
                format!("references unknown command '{cmd}'"),
            ));
        }
        if !sb_ids.insert(item.id.as_str()) {
            return Err(ValidationError::new(
                format!("{f}.id"),
                "duplicate status bar item id",
            ));
        }
    }

    Ok(())
}

/// Validates kebab-case identifier (`^[a-z0-9]+(?:-[a-z0-9]+)*$`, `1..=64`).
pub fn validate_kebab_id(field: &str, value: &str) -> Result<(), ValidationError> {
    if value.is_empty() || value.len() > 64 {
        return Err(ValidationError::new(field, "must be 1..=64 characters"));
    }
    if RESERVED_IDENTIFIERS.contains(&value) {
        return Err(ValidationError::new(field, "reserved identifier"));
    }
    let mut prev_hyphen = true;
    for b in value.bytes() {
        if b == b'-' {
            if prev_hyphen {
                return Err(ValidationError::new(
                    field,
                    "must be lowercase kebab-case without leading or consecutive hyphens",
                ));
            }
            prev_hyphen = true;
        } else if b.is_ascii_lowercase() || b.is_ascii_digit() {
            prev_hyphen = false;
        } else {
            return Err(ValidationError::new(
                field,
                "must contain only lowercase ASCII letters, digits, and hyphens",
            ));
        }
    }
    if prev_hyphen {
        return Err(ValidationError::new(field, "must not end with a hyphen"));
    }
    Ok(())
}

/// Validates dotted command or quick-command identifier (`a-z0-9`, `-`, `.`, `1..=96`).
pub fn validate_dotted_id(field: &str, value: &str) -> Result<(), ValidationError> {
    if value.is_empty() || value.len() > 96 {
        return Err(ValidationError::new(field, "must be 1..=96 characters"));
    }
    for segment in value.split('.') {
        if segment.is_empty() || RESERVED_IDENTIFIERS.contains(&segment) {
            return Err(ValidationError::new(
                field,
                "must be dot-separated non-empty segments",
            ));
        }
        for b in segment.bytes() {
            if !(b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
                return Err(ValidationError::new(
                    field,
                    "contains invalid characters in identifier",
                ));
            }
        }
    }
    Ok(())
}

/// Rejects control chars and Unicode bidirectional override characters in UI text.
pub fn validate_display_text(
    field: &str,
    value: &str,
    min_len: usize,
    max_len: usize,
) -> Result<(), ValidationError> {
    let trimmed = value.trim();
    if trimmed.len() < min_len || value.len() > max_len {
        return Err(ValidationError::new(
            field,
            format!("length must be within {min_len}..={max_len} bytes"),
        ));
    }
    for ch in value.chars() {
        let is_bidi = matches!(
            ch,
            '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{200E}'
                | '\u{200F}'
                | '\u{061C}'
        );
        if is_bidi || (ch.is_control() && ch != '\n' && ch != '\t') {
            return Err(ValidationError::new(
                field,
                "contains forbidden control or bidirectional override characters",
            ));
        }
    }
    Ok(())
}

/// Validates an `https://` URL with length cap and no whitespace/control chars.
pub fn validate_https_url(field: &str, value: &str) -> Result<(), ValidationError> {
    if value.len() > 2048 || !value.starts_with("https://") {
        return Err(ValidationError::new(
            field,
            "must be an https:// URL under 2048 bytes",
        ));
    }
    if value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(ValidationError::new(
            field,
            "URL must not contain whitespace or control characters",
        ));
    }
    Ok(())
}

/// Validates a BCP-47-like locale tag (e.g. `ja`, `zh-CN`, `pt-BR`).
pub fn validate_locale_tag(field: &str, value: &str) -> Result<(), ValidationError> {
    if value.len() < 2 || value.len() > 35 {
        return Err(ValidationError::new(field, "invalid BCP-47 locale tag"));
    }
    for (idx, subtag) in value.split('-').enumerate() {
        if subtag.is_empty() || subtag.len() > 8 {
            return Err(ValidationError::new(field, "invalid locale subtag"));
        }
        let valid = if idx == 0 {
            subtag.bytes().all(|b| b.is_ascii_alphabetic())
        } else {
            subtag.bytes().all(|b| b.is_ascii_alphanumeric())
        };
        if !valid {
            return Err(ValidationError::new(field, "invalid characters in locale"));
        }
    }
    Ok(())
}

/// Validates a plugin-root-relative path (rejects `..`, absolute paths, Windows device
/// names, trailing dots/spaces, backslashes, and control characters).
pub fn validate_relative_path(field: &str, path: &str) -> Result<(), ValidationError> {
    if path.is_empty() || path.len() > 1024 {
        return Err(ValidationError::new(field, "path must be 1..=1024 bytes"));
    }
    if path.starts_with('/') || path.ends_with('/') || path.contains('\\') {
        return Err(ValidationError::new(
            field,
            "must be a normalized relative POSIX path without backslashes",
        ));
    }
    let mut depth: usize = 0;
    for seg in path.split('/') {
        depth = depth.saturating_add(1);
        if depth > 64 {
            return Err(ValidationError::new(field, "path nesting exceeds 64"));
        }
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(ValidationError::new(
                field,
                "path must not contain empty, '.', or '..' segments",
            ));
        }
        if seg.ends_with('.') || seg.ends_with(' ') {
            return Err(ValidationError::new(
                field,
                "path segment must not end with '.' or space",
            ));
        }
        if seg
            .chars()
            .any(|c| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
        {
            return Err(ValidationError::new(
                field,
                "path segment contains forbidden characters",
            ));
        }
        let stem = seg.split('.').next().unwrap_or(seg).to_ascii_uppercase();
        if WINDOWS_DEVICE_NAMES.contains(&stem.as_str()) {
            return Err(ValidationError::new(
                field,
                "path segment uses a reserved Windows device name",
            ));
        }
    }
    Ok(())
}

/// Parses `MAJOR.MINOR.PATCH` (ignoring an optional `-prerelease` or `+build` suffix).
#[must_use]
pub fn parse_semver(raw: &str) -> Option<(u32, u32, u32)> {
    let core = raw.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major: u32 = parts.next()?.parse().ok()?;
    let minor: u32 = parts.next()?.parse().ok()?;
    let patch: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Normalizes a shortcut chord such as `Mod+Shift+P` or `cmd-shift-p` into canonical
/// lowercase `mod+shift+p` form for conflict detection and GPUI binding conversion.
#[must_use]
pub fn normalize_key_chord(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return None;
    }
    let sep = if trimmed.contains('+') { '+' } else { '-' };
    let parts: Vec<String> = trimmed
        .split(sep)
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| !p.is_empty())
        .collect();
    if parts.is_empty() {
        return None;
    }
    let (key, mods) = parts.split_last()?;
    if key.is_empty() || key.len() > 16 || key.chars().any(char::is_control) {
        return None;
    }
    let mut has_mod = false;
    let mut has_ctrl = false;
    let mut has_alt = false;
    let mut has_shift = false;
    for m in mods {
        match m.as_str() {
            "mod" | "cmd" | "super" | "secondary" => has_mod = true,
            "ctrl" | "control" => has_ctrl = true,
            "alt" | "opt" | "option" => has_alt = true,
            "shift" => has_shift = true,
            _ => return None,
        }
    }
    let mut out = Vec::new();
    if has_mod {
        out.push("mod");
    }
    if has_ctrl {
        out.push("ctrl");
    }
    if has_alt {
        out.push("alt");
    }
    if has_shift {
        out.push("shift");
    }
    out.push(key.as_str());
    Some(out.join("+"))
}

/// Converts a normalized plugin chord (`mod+shift+p`) into a GPUI keystroke string
/// (`cmd-shift-p` on macOS, `ctrl-shift-p` on Windows/Linux).
#[must_use]
pub fn chord_to_gpui_keystroke(normalized: &str) -> String {
    let mut parts = Vec::new();
    for tok in normalized.split('+') {
        if tok == "mod" {
            if cfg!(target_os = "macos") {
                parts.push("cmd");
            } else {
                parts.push("ctrl");
            }
        } else {
            parts.push(tok);
        }
    }
    parts.join("-")
}

/// Derives a sanitized lowercase publisher slug from an HTTPS or SSH Git URL
/// (e.g. `https://github.com/Acme/my-plugin.git` -> `acme`).
#[must_use]
pub fn derive_publisher_from_git_url(url: &str) -> Option<String> {
    let trimmed = url.trim().trim_end_matches('/');
    let rest = if let Some(after) = trimmed.strip_prefix("https://") {
        let (_, path) = after.split_once('/')?;
        path
    } else if let Some(after) = trimmed.strip_prefix("ssh://") {
        let (_, path) = after.split_once('/')?;
        path
    } else if let Some((_, path)) = trimmed.split_once(':') {
        path
    } else {
        return None;
    };
    let owner = rest.split('/').next()?.trim();
    if owner.is_empty() {
        return None;
    }
    let mut slug = String::new();
    let mut prev_hyphen = true;
    for ch in owner.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
            slug.push(lower);
            prev_hyphen = false;
        } else if !prev_hyphen {
            slug.push('-');
            prev_hyphen = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    validate_kebab_id("publisher", &slug).ok()?;
    Some(slug)
}

/// Returns `true` if `publisher` is reserved for official Krill catalog distribution.
#[must_use]
pub fn is_reserved_publisher(publisher: &str) -> bool {
    let lower = publisher.to_ascii_lowercase();
    RESERVED_PUBLISHERS.contains(&lower.as_str()) || lower.starts_with("krill")
}

/// Returns `true` if `id` uses the reserved `krill-` prefix.
#[must_use]
pub fn is_reserved_plugin_id(id: &str) -> bool {
    id.to_ascii_lowercase().starts_with("krill-")
}

/// Formats canonical `<publisher>.<id>` plugin install key.
#[must_use]
pub fn plugin_key(publisher: &str, id: &str) -> String {
    format!("{publisher}.{id}")
}

/// Validates a `#RRGGBB` or `#RRGGBBAA` hex color literal (strictly rejects CSS
/// expressions such as `var()`, `url()`, `calc()`).
#[must_use]
pub fn parse_hex_color(raw: &str) -> Option<[u8; 4]> {
    let hex = raw.trim().strip_prefix('#')?;
    let bytes = hex.as_bytes();
    match bytes {
        [r1, r2, g1, g2, b1, b2] => Some([
            hex_byte(*r1, *r2)?,
            hex_byte(*g1, *g2)?,
            hex_byte(*b1, *b2)?,
            255,
        ]),
        [r1, r2, g1, g2, b1, b2, a1, a2] => Some([
            hex_byte(*r1, *r2)?,
            hex_byte(*g1, *g2)?,
            hex_byte(*b1, *b2)?,
            hex_byte(*a1, *a2)?,
        ]),
        _ => None,
    }
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => b.checked_sub(b'0'),
        b'a'..=b'f' => b.checked_sub(b'a')?.checked_add(10),
        b'A'..=b'F' => b.checked_sub(b'A')?.checked_add(10),
        _ => None,
    }
}

fn hex_byte(hi: u8, lo: u8) -> Option<u8> {
    let h = hex_nibble(hi)?;
    let l = hex_nibble(lo)?;
    h.checked_mul(16)?.checked_add(l)
}

/// Compiles `pattern` with a bounded NFA/DFA size budget to prevent catastrophic
/// regex memory usage in plugin-provided screen detection rules.
///
/// # Errors
/// Returns an error message when the pattern is invalid or exceeds `size_limit`.
pub fn validate_bounded_regex(pattern: &str, size_limit: usize) -> Result<(), String> {
    regex::RegexBuilder::new(pattern)
        .size_limit(size_limit)
        .dfa_size_limit(size_limit)
        .build()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_data_and_declarative_manifests_and_enforces_tier() {
        let data_json = br#"{
            "manifestVersion": 2,
            "execution": "data",
            "id": "ocean-theme",
            "name": "Ocean Theme",
            "version": "1.0.0",
            "engines": { "krill": ">=0.5.0" },
            "contributes": {
                "themes": [{ "id": "ocean-dark", "title": "Ocean Dark", "path": "themes/ocean.json" }]
            }
        }"#;
        let m = parse_and_validate_manifest(data_json, Some("0.5.12")).unwrap();
        assert_eq!(m.execution, ExecutionProfile::Data);

        let too_low_tier = br#"{
            "manifestVersion": 2,
            "execution": "data",
            "id": "bad-tier",
            "name": "Bad Tier",
            "version": "1.0.0",
            "engines": { "krill": ">=0.5.0" },
            "contributes": {
                "commands": [{ "id": "open-settings", "title": "Open Settings", "action": "settings.open" }]
            }
        }"#;
        assert!(parse_and_validate_manifest(too_low_tier, Some("0.5.12")).is_err());

        let unknown_field = br#"{
            "manifestVersion": 2,
            "execution": "data",
            "id": "bad-extra",
            "name": "Bad Extra",
            "version": "1.0.0",
            "engines": { "krill": ">=0.5.0" },
            "unexpectedKey": true
        }"#;
        assert!(parse_and_validate_manifest(unknown_field, Some("0.5.12")).is_err());
    }

    #[test]
    fn rejects_path_traversal_and_windows_reserved_names() {
        assert!(validate_relative_path("p", "../secret.json").is_err());
        assert!(validate_relative_path("p", "/etc/passwd").is_err());
        assert!(validate_relative_path("p", "themes\\a.json").is_err());
        assert!(validate_relative_path("p", "themes/CON.json").is_err());
        assert!(validate_relative_path("p", "themes/file.").is_err());
        assert!(validate_relative_path("p", "themes/ocean.json").is_ok());
    }

    #[test]
    fn derives_publisher_and_normalizes_chords() {
        assert_eq!(
            derive_publisher_from_git_url("https://github.com/Acme_Org/krill-ocean.git").as_deref(),
            Some("acme-org")
        );
        assert_eq!(
            derive_publisher_from_git_url("git@github.com:JaneDoe/my-pack.git").as_deref(),
            Some("janedoe")
        );
        assert_eq!(
            normalize_key_chord("Shift+Mod+K").as_deref(),
            Some("mod+shift+k")
        );
        assert!(is_reserved_publisher("craftowen"));
        assert!(is_reserved_publisher("krill-labs"));
        assert!(!is_reserved_publisher("acme"));
    }
}
