//! 에이전트 프로필(MK-037): 내장 5종 + 사용자 `agents.toml`, PATH 감지·버전.
//!
//! 내장 프로필도 사용자 파일과 같은 TOML([`BUILTIN`])이라 사용자가 같은 id로 덮어쓰거나 새 id를 더한다.
//! 새 세션의 기본 권한은 YOLO이고, `permission = "manual"`로 에이전트 자체 권한을 쓸 수 있다.
//! `yolo_args`는 전역 `permission = "yolo"`일 때만 붙는다
//! (ARCHITECTURE §6, T1-D6). 모르는 키는 무시한다(hook·session 등은 뒤 이슈가 더한다).

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub mod claude;
pub mod external;
pub mod hooks;
pub mod rules;

/// 내장 5종(T4 §3.1.3 + Antigravity CLI). YOLO 인자: claude·codex·agy는 이 맥의 `--help`로 확인,
/// cursor-agent `--force`는 미설치라 미확인. `OpenCode` `--auto`는 설치된 CLI의 `--help`로 확인.
pub const BUILTIN: &str = r#"
[agent.claude]
name = "Claude Code"
launch = ["claude"]
yolo_args = ["--dangerously-skip-permissions"]
install = "curl -fsSL https://claude.ai/install.sh | bash -s -- latest"
install_windows = '& ([scriptblock]::Create((irm https://claude.ai/install.ps1))) latest'

[agent.codex]
name = "Codex"
launch = ["codex"]
yolo_args = ["--dangerously-bypass-approvals-and-sandbox"]
install = "npm install -g @openai/codex@latest"
install_windows = "npm.cmd install -g @openai/codex@latest"

[agent.opencode]
name = "OpenCode"
launch = ["opencode"]
yolo_args = ["--auto"]
install = "curl -fsSL https://opencode.ai/install | bash"
install_windows = "npm install -g opencode-ai"

[agent.cursor]
name = "Cursor CLI"
launch = ["cursor-agent"]
yolo_args = ["--force"]
install = "curl https://cursor.com/install -fsS | bash"
install_windows = "irm 'https://cursor.com/install?win32=true' | iex"

[agent.agy]
name = "Antigravity"
launch = ["agy"]
yolo_args = ["--dangerously-skip-permissions"]
install = 'if command -v agy >/dev/null 2>&1; then agy update; elif [ -x "$HOME/.local/bin/agy" ]; then "$HOME/.local/bin/agy" update; else curl -fsSL https://antigravity.google/cli/install.sh | bash; fi'
install_windows = 'if (Get-Command agy -ErrorAction SilentlyContinue) { agy update } elseif (Test-Path "$env:LOCALAPPDATA/agy/bin/agy.exe") { & "$env:LOCALAPPDATA/agy/bin/agy.exe" update } else { irm https://antigravity.google/cli/install.ps1 | iex }'
"#;

/// 추가 에이전트 생태계 프리셋(MK-229, Orca 카탈로그 기반). `Agents::load(None)`의 기본 5종([`BUILTIN`])은
/// 그대로 두고, UI 카탈로그 추가·`Agents::resolve(id)`·`krill agent list`에서 해석·실행할 수 있게 한다.
pub const PRESETS: &str = r#"
[agent.grok]
name = "Grok"
launch = ["grok"]
yolo_args = ["--permission-mode", "bypassPermissions"]

[agent.muse]
name = "Muse"
launch = ["muse"]
yolo_args = ["--yolo"]

[agent.copilot]
name = "GitHub Copilot"
launch = ["copilot"]
yolo_args = ["--yolo"]

[agent.pi]
name = "Pi"
launch = ["pi"]
install = "npm install -g --ignore-scripts @earendil-works/pi-coding-agent"

[agent.omp]
name = "OMP"
launch = ["omp"]

[agent.hermes]
name = "Hermes"
launch = ["hermes", "--tui"]
yolo_args = ["--yolo"]

[agent.kimi]
name = "Kimi"
launch = ["kimi"]
yolo_args = ["--yolo"]
install = "uv tool install kimi-cli"

[agent.qwen]
name = "Qwen Code"
launch = ["qwen"]
yolo_args = ["--yolo"]
install = "npm install -g @qwen-code/qwen-code"

[agent.droid]
name = "Droid"
launch = ["droid"]
yolo_args = ["--auto", "high"]

[agent.kiro]
name = "Kiro"
launch = ["kiro-cli", "chat", "--tui"]
yolo_args = ["--trust-all-tools"]

[agent.aider]
name = "Aider"
launch = ["aider"]
yolo_args = ["--yes-always"]
install = "pipx install aider-chat"

[agent.goose]
name = "Goose"
launch = ["goose"]
install = "curl -fsSL https://github.com/block/goose/releases/download/stable/download_cli.sh | bash"
install_windows = "irm https://raw.githubusercontent.com/block/goose/main/download_cli.ps1 | iex"

[agent.amp]
name = "Amp"
launch = ["amp"]
yolo_args = ["--dangerously-allow-all"]
install = "npm install -g @sourcegraph/amp"

[agent.mistral-vibe]
name = "Mistral Vibe"
launch = ["vibe"]
yolo_args = ["--agent", "auto-approve"]
install = "uv tool install mistral-vibe"

[agent.crush]
name = "Charm"
launch = ["crush"]
yolo_args = ["--yolo"]

[agent.cline]
name = "Cline"
launch = ["cline"]
yolo_args = ["--auto-approve", "true"]

[agent.kilo]
name = "Kilocode"
launch = ["kilo"]

[agent.continue]
name = "Continue"
launch = ["cn"]
yolo_args = ["--allow", "*"]

[agent.devin]
name = "Devin"
launch = ["devin"]
yolo_args = ["--permission-mode", "bypass", "--respect-workspace-trust", "false"]

[agent.trae]
name = "Trae"
launch = ["traecli"]
yolo_args = ["--yolo"]

[agent.zcode]
name = "ZCode"
launch = ["zcode"]
yolo_args = ["--mode", "yolo"]

[agent.dsh]
name = "DeepSeek Harness"
launch = ["dsh-tui", "."]

[agent.openclaude]
name = "OpenClaude"
launch = ["openclaude"]
yolo_args = ["--dangerously-skip-permissions"]

[agent.opencode2]
name = "OpenCode 2"
launch = ["opencode2", "--standalone"]
yolo_args = ["--auto"]
"#;

/// UI 카탈로그·정렬에서 프리셋 프로바이더를 노출하는 기본 순서.
pub const PRESET_ORDER: &[&str] = &[
    "grok",
    "muse",
    "copilot",
    "pi",
    "omp",
    "hermes",
    "kimi",
    "qwen",
    "droid",
    "kiro",
    "aider",
    "goose",
    "amp",
    "mistral-vibe",
    "crush",
    "cline",
    "kilo",
    "continue",
    "devin",
    "trae",
    "zcode",
    "dsh",
    "openclaude",
    "opencode2",
];

/// 내장·프리셋 에이전트의 공식 문서/설치 안내 URL.
#[must_use]
pub fn agent_homepage(id: &str) -> Option<&'static str> {
    let canon = canonical_id(id);
    if canon.eq_ignore_ascii_case("claude") {
        Some("https://code.claude.com/docs")
    } else if canon.eq_ignore_ascii_case("codex") {
        Some("https://github.com/openai/codex")
    } else if canon.eq_ignore_ascii_case("agy") {
        Some("https://antigravity.google/docs/cli-overview")
    } else if canon.eq_ignore_ascii_case("cursor") {
        Some("https://cursor.com/cli")
    } else if canon.eq_ignore_ascii_case("opencode") {
        Some("https://opencode.ai/docs/cli/")
    } else if canon.eq_ignore_ascii_case("grok") {
        Some("https://x.ai/cli")
    } else if canon.eq_ignore_ascii_case("muse") {
        Some("https://dev.meta.ai/docs/muse-code")
    } else if canon.eq_ignore_ascii_case("copilot") {
        Some("https://docs.github.com/en/copilot/how-tos/set-up/install-copilot-cli")
    } else if canon.eq_ignore_ascii_case("pi") {
        Some("https://pi.dev")
    } else if canon.eq_ignore_ascii_case("omp") {
        Some("https://omp.sh")
    } else if canon.eq_ignore_ascii_case("hermes") {
        Some("https://hermes-agent.nousresearch.com/docs/")
    } else if canon.eq_ignore_ascii_case("kimi") {
        Some("https://www.kimi.com/code/docs/en/kimi-code-cli/getting-started.html")
    } else if canon.eq_ignore_ascii_case("qwen") {
        Some("https://github.com/QwenLM/qwen-code")
    } else if canon.eq_ignore_ascii_case("droid") {
        Some("https://docs.factory.ai/cli/getting-started/quickstart")
    } else if canon.eq_ignore_ascii_case("kiro") {
        Some("https://kiro.dev/docs/cli/")
    } else if canon.eq_ignore_ascii_case("aider") {
        Some("https://aider.chat/docs/")
    } else if canon.eq_ignore_ascii_case("goose") {
        Some("https://block.github.io/goose/docs/quickstart/")
    } else if canon.eq_ignore_ascii_case("amp") {
        Some("https://ampcode.com/manual#install")
    } else if canon.eq_ignore_ascii_case("mistral-vibe") {
        Some("https://github.com/mistralai/mistral-vibe")
    } else if canon.eq_ignore_ascii_case("crush") {
        Some("https://github.com/charmbracelet/crush")
    } else if canon.eq_ignore_ascii_case("cline") {
        Some("https://docs.cline.bot/cline-cli/overview")
    } else if canon.eq_ignore_ascii_case("kilo") {
        Some("https://kilo.ai/docs/cli")
    } else if canon.eq_ignore_ascii_case("continue") {
        Some("https://docs.continue.dev/guides/cli")
    } else if canon.eq_ignore_ascii_case("devin") {
        Some("https://devin.ai/cli")
    } else if canon.eq_ignore_ascii_case("trae") {
        Some("https://docs.trae.cn/cli_get-started-with-trae-cli")
    } else if canon.eq_ignore_ascii_case("zcode") {
        Some("https://zcode.z.ai/en/docs")
    } else if canon.eq_ignore_ascii_case("dsh") {
        Some("https://deepseek-harness.github.io/deepseek-harness/")
    } else if canon.eq_ignore_ascii_case("openclaude") {
        Some("https://openclaude.gitlawb.com/")
    } else if canon.eq_ignore_ascii_case("opencode2") {
        Some("https://opencode.ai/v2/docs/")
    } else {
        None
    }
}

/// 내장 외 확장 프리셋 프로필 목록.
#[must_use]
pub fn preset_profiles() -> &'static BTreeMap<String, Profile> {
    static PARSED: std::sync::LazyLock<BTreeMap<String, Profile>> =
        std::sync::LazyLock::new(|| {
            toml::from_str::<Agents>(PRESETS)
                .map(|a| a.profiles)
                .unwrap_or_default()
        });
    &PARSED
}

/// 에이전트 ID 별칭을 기본 ID로 정규화한다(`"antigravity"` -> `"agy"` 등).
#[must_use]
pub fn canonical_id(id: &str) -> &str {
    let trimmed = id.trim();
    for builtin in ["claude", "codex", "agy", "cursor", "opencode"] {
        if trimmed.eq_ignore_ascii_case(builtin) {
            return builtin;
        }
    }
    for &preset in PRESET_ORDER {
        if trimmed.eq_ignore_ascii_case(preset) {
            return preset;
        }
    }
    if trimmed.eq_ignore_ascii_case("antigravity") {
        "agy"
    } else if trimmed.eq_ignore_ascii_case("cursor-agent") {
        "cursor"
    } else if trimmed.eq_ignore_ascii_case("github-copilot-cli")
        || trimmed.eq_ignore_ascii_case("gh-copilot")
    {
        "copilot"
    } else if trimmed.eq_ignore_ascii_case("aider-chat") {
        "aider"
    } else if trimmed.eq_ignore_ascii_case("qwen-code") {
        "qwen"
    } else if trimmed.eq_ignore_ascii_case("kimi-cli") || trimmed.eq_ignore_ascii_case("kimi-code")
    {
        "kimi"
    } else if trimmed.eq_ignore_ascii_case("kiro-cli") {
        "kiro"
    } else if trimmed.eq_ignore_ascii_case("vibe") {
        "mistral-vibe"
    } else if trimmed.eq_ignore_ascii_case("cn") {
        "continue"
    } else if trimmed.eq_ignore_ascii_case("traecli") {
        "trae"
    } else if trimmed.eq_ignore_ascii_case("dsh-tui") || trimmed.eq_ignore_ascii_case("dst") {
        "dsh"
    } else if trimmed.eq_ignore_ascii_case("zcode-cli") {
        "zcode"
    } else if trimmed.eq_ignore_ascii_case("open-code") {
        "opencode"
    } else if trimmed.eq_ignore_ascii_case("claude-code")
        || trimmed.eq_ignore_ascii_case("claudecode")
    {
        "claude"
    } else {
        trimmed
    }
}

/// Identify a configured executable without changing the command that is launched.
/// Windows wrappers and separators are recognized on every client platform.
#[must_use]
pub fn executable_id(program: &str) -> &str {
    let name = program.trim().rsplit(['/', '\\']).next().unwrap_or(program);
    let name = [".exe", ".cmd", ".bat"]
        .iter()
        .find_map(|ext| {
            let split = name.len().checked_sub(ext.len())?;
            name.get(split..)
                .filter(|suffix| suffix.eq_ignore_ascii_case(ext))?;
            name.get(..split)
        })
        .unwrap_or(name);
    for id in [
        "claude",
        "codex",
        "agy",
        "opencode",
        "opencode2",
        "grok",
        "muse",
    ] {
        if name.eq_ignore_ascii_case(id) {
            return id;
        }
    }
    if name.eq_ignore_ascii_case("antigravity-cli") {
        return "agy";
    }
    if name
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("grok-"))
    {
        return "grok";
    }
    if name
        .get(..9)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("muse-bin-"))
    {
        return "muse";
    }
    canonical_id(name)
}

fn exact_provider_id(raw: &str) -> Option<&'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    for candidate in [canonical_id(trimmed), executable_id(trimmed)] {
        match candidate {
            "claude" | "openclaude" => return Some("claude"),
            "codex" => return Some("codex"),
            "agy" | "antigravity" => return Some("agy"),
            "cursor" | "cursor-agent" => return Some("cursor"),
            "opencode" | "opencode2" => return Some("opencode"),
            "pi" => return Some("pi"),
            "omp" => return Some("omp"),
            other if other.eq_ignore_ascii_case("gemini") => return Some("agy"),
            _ => {}
        }
    }
    None
}

/// Recognizes a known agent provider family (`"claude"`, `"codex"`, `"agy"`, `"cursor"`,
/// `"opencode"`, `"pi"`, `"omp"`) from a canonical ID, alias, executable path, or custom display
/// name (such as `"내 agy"` or `"my-codex"`). Returns `None` for generic shells or unrelated names.
#[must_use]
pub fn infer_provider(raw: &str) -> Option<&'static str> {
    if let Some(exact) = exact_provider_id(raw) {
        return Some(exact);
    }
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    if lower.contains("codex") {
        Some("codex")
    } else if lower.contains("opencode") || lower.contains("open-code") {
        Some("opencode")
    } else if lower.contains("antigravity") || lower.contains("gemini") {
        Some("agy")
    } else if lower.contains("cursor") {
        Some("cursor")
    } else if lower.contains("claude") {
        Some("claude")
    } else {
        let mut tokens = lower.split(|c: char| !c.is_ascii_alphanumeric());
        tokens.find_map(|tok| match tok {
            "agy" => Some("agy"),
            "omp" => Some("omp"),
            "pi" => Some("pi"),
            _ => None,
        })
    }
}

/// Resolves the underlying known provider family for `agent` given an optional [`Profile`]
/// (inspecting canonical ID, launch program / wrapper argv, custom display name, and profile name).
#[must_use]
pub fn resolve_provider(agent: &str, profile: Option<&Profile>) -> Option<&'static str> {
    if let Some(exact) = exact_provider_id(agent) {
        return Some(exact);
    }
    if let Some(profile) = profile {
        if let Some(program) = profile.program()
            && let Some(found) = exact_provider_id(program)
        {
            return Some(found);
        }
        for arg in profile.launch.iter().skip(1) {
            if arg.starts_with('-') || arg.contains('=') {
                continue;
            }
            if let Some(found) = exact_provider_id(arg) {
                return Some(found);
            }
        }
        if let Some(found) = infer_provider(&profile.name) {
            return Some(found);
        }
    }
    infer_provider(agent)
}

/// UI·단축키(`⌥⌘1~4`) 및 설정 목록에서 내장·프리셋 에이전트의 표준 표시 순서.
#[must_use]
pub fn profile_rank(id: &str) -> u8 {
    match id {
        "claude" => 0,
        "codex" => 1,
        "agy" => 2,
        "cursor" => 3,
        "opencode" => 4,
        _ => PRESET_ORDER
            .iter()
            .position(|&preset| preset == id)
            .and_then(|idx| idx.checked_add(5))
            .and_then(|rank| u8::try_from(rank).ok())
            .unwrap_or(u8::MAX),
    }
}

/// 데몬 프로세스 모니터에서 알려진 AI 에이전트 전경 프로세스인지 판정한다.
#[must_use]
pub fn is_known_agent_process(name: &str) -> bool {
    let exe = executable_id(name);
    let lower = exe.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "claude" | "codex" | "agy" | "cursor" | "opencode"
    ) || lower.starts_with("codex-")
        || preset_profiles().contains_key(lower.as_str())
}

/// Interactive TUI coding agents cancel an active turn with single `Esc` (`\x1b`), except
/// Antigravity (`agy` / `gemini`), where live `agy 1.5.27` testing proved single `Ctrl-C`
/// (`\x03`) aborts active streaming and early generation reliably (~0.2–0.6s in both legacy and
/// Kitty flags=5 modes), keeps the `agy` TUI alive when streaming or idle (2x Ctrl-C is required
/// to exit), and avoids `press esc again to rewind` and `0x1b` paste-prefix collisions.
/// Sending `Ctrl-C` (`\x03`) kills idle Codex/OpenCode on 1x; keep `\x1b` for those TUI agents
/// and reserve `\x03` for `agy`, raw shells, and unknown sessions.
#[must_use]
pub fn interrupt_sequence(agent: &str) -> &'static [u8] {
    let canon = canonical_id(agent);
    if canon == "agy" || canon.eq_ignore_ascii_case("gemini") {
        b"\x03"
    } else if matches!(
        canon,
        "claude" | "openclaude" | "codex" | "opencode" | "opencode2" | "pi" | "omp" | "cursor"
    ) {
        b"\x1b"
    } else {
        b"\x03"
    }
}

/// 사용자 프로필 파일 이름. 상태 디렉터리([`crate::daemon::state_dir`]) 아래에 둔다.
pub const FILE_NAME: &str = "agents.toml";

/// `--version`을 기다리는 최대 시간. 멈춘 CLI 하나가 `krill agent list`를 붙잡지 않게 한다.
const VERSION_TIMEOUT: Duration = Duration::from_secs(5);

/// 에이전트 권한 모드. 전역 토글 하나다.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Permission {
    /// 에이전트 자체 기본 권한(매번 묻기).
    Manual,
    /// 프로필의 `yolo_args`를 붙인다. 켜진 pane에는 배지를 단다.
    #[default]
    Yolo,
}

/// 에이전트 하나.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    /// 사람이 읽는 이름.
    pub name: String,
    /// 실행 argv. 첫 원소가 PATH에서 찾는 프로그램이다.
    pub launch: Vec<String>,
    /// YOLO일 때만 붙이는 인자.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub yolo_args: Vec<String>,
    /// 미설치일 때 보여 줄 설치 명령.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub install: String,
    /// Windows에서 `install` 대신 보여 줄 `PowerShell` 설치 명령. 비면 `install`을 쓴다.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub install_windows: String,
    /// 자식 환경에 덮어쓰는 값(OWE-657). 없으면 기존 `agents.toml`과 같다.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

impl Profile {
    /// PATH에서 찾는 프로그램.
    pub fn program(&self) -> Option<&str> {
        self.launch.first().map(String::as_str)
    }

    /// 이 플랫폼에서 보여 줄 설치 명령.
    #[must_use]
    pub fn install_command(&self) -> &str {
        if cfg!(windows) && !self.install_windows.is_empty() {
            &self.install_windows
        } else {
            &self.install
        }
    }

    /// 실행 argv. `yolo_args`는 [`Permission::Yolo`]일 때만 붙는다.
    pub fn argv(&self, permission: Permission) -> Vec<String> {
        let yolo = match permission {
            Permission::Manual => &[][..],
            Permission::Yolo => &self.yolo_args,
        };
        self.launch.iter().chain(yolo).cloned().collect()
    }
}

/// `KEY=VALUE` 줄 목록을 환경 맵으로 읽는다. 빈 줄은 건너뛴다.
///
/// # Errors
/// `=`이 없거나 키가 비었거나 키에 공백·NUL이 있는 줄의 번호(1부터)를 돌려준다.
pub fn parse_env_lines(text: &str) -> Result<BTreeMap<String, String>, usize> {
    let mut env = BTreeMap::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let bad = || i.saturating_add(1);
        let (key, value) = line.split_once('=').ok_or_else(bad)?;
        let key = key.trim();
        if key.is_empty() || key.contains(|c: char| c.is_whitespace() || c == '\0') {
            return Err(bad());
        }
        env.insert(key.to_owned(), value.trim().to_owned());
    }
    Ok(env)
}

/// [`parse_env_lines`]의 역. 키 순서로 한 줄에 하나.
#[must_use]
pub fn format_env_lines(env: &BTreeMap<String, String>) -> String {
    env.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// 사용자 `agents.toml` 텍스트에서 `[agent.<id>]`를 `profile`로 바꾼 새 텍스트. 다른 프로필·전역 키·
/// 그 항목의 모르는 키·원문 주석을 보존한다.
///
/// # Errors
/// 기존 텍스트가 TOML이 아니거나 `agent`/`agent.<id>`가 테이블이 아니면 실패한다.
pub fn set_user_profile(user: Option<&str>, id: &str, profile: &Profile) -> Result<String, String> {
    let original = user.unwrap_or_default();
    let mut agents: Agents = toml::from_str(original).map_err(|e| e.to_string())?;
    agents.profiles.insert(id.to_owned(), profile.clone());
    crate::config_document::edit_toml(original, &agents).map_err(|e| e.to_string())
}

/// 사용자 `agents.toml` 텍스트에서 `[agent.<id>]`를 제거한 새 텍스트. 다른 프로필·전역 키·원문 주석을 보존한다.
///
/// # Errors
/// 기존 텍스트가 TOML이 아니거나 `agent` 테이블이 올바르지 않으면 실패한다.
pub fn remove_user_profile(user: Option<&str>, id: &str) -> Result<String, String> {
    let original = user.unwrap_or_default();
    let mut agents: Agents = toml::from_str(original).map_err(|e| e.to_string())?;
    agents.profiles.remove(id);
    crate::config_document::edit_toml(original, &agents).map_err(|e| e.to_string())
}

/// 사용자 정의 에이전트 ID를 정규화하고 TOML·UI 식별자 규칙을 검증한다.
///
/// # Errors
/// 비어 있거나, 48자를 넘거나, 소문자 영숫자/`-`/`_` 규칙에 어긋나거나 예약된 ID이면 오류 문자열을 돌려준다.
pub fn validate_custom_agent_id(raw: &str) -> Result<String, &'static str> {
    let id = raw.trim().to_ascii_lowercase();
    if id.is_empty() {
        return Err("empty agent id");
    }
    if id.len() > 48 {
        return Err("agent id too long");
    }
    if !id.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        || !id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
    {
        return Err("invalid agent id characters");
    }
    if id == "gemini" {
        return Err("reserved agent id");
    }
    Ok(id)
}

/// 전역 권한과 프로필 전부(id 순).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agents {
    #[serde(default)]
    pub permission: Permission,
    #[serde(default, rename = "agent")]
    pub profiles: BTreeMap<String, Profile>,
}

impl Agents {
    /// 내장 프로필에 사용자 TOML을 겹친다. 같은 id는 사용자 것이 통째로 이긴다.
    pub fn load(user: Option<&str>) -> Result<Self, toml::de::Error> {
        let mut agents: Self = toml::from_str(BUILTIN)?;
        if let Some(text) = user {
            let user: Self = toml::from_str(text)?;
            agents.permission = user.permission;
            agents.profiles.extend(user.profiles);
        }
        agents.profiles.remove("gemini");
        Ok(agents)
    }

    /// `id` 또는 정규화한 기본 ID(`"antigravity"` -> `"agy"`)로 프로필과 실제 키를 찾는다.
    /// `self.profiles`에 없으면 [`preset_profiles`]에서 찾는다(MK-229).
    #[must_use]
    pub fn resolve<'a>(&'a self, id: &str) -> Option<(&'a str, &'a Profile)> {
        if let Some((k, p)) = self.profiles.get_key_value(id) {
            return Some((k.as_str(), p));
        }
        let canon = canonical_id(id);
        if let Some((k, p)) = self.profiles.get_key_value(canon) {
            return Some((k.as_str(), p));
        }
        let presets = preset_profiles();
        if let Some((k, p)) = presets.get_key_value(id) {
            return Some((k.as_str(), p));
        }
        presets.get_key_value(canon).map(|(k, p)| (k.as_str(), p))
    }

    /// `resolve`에 더해 사람이 읽는 프로필 표시 이름(`Profile::name`, 대소문자 무시)으로도 프로필을 찾는다.
    #[must_use]
    pub fn resolve_by_id_or_name<'a>(&'a self, query: &str) -> Option<(&'a str, &'a Profile)> {
        if let Some(found) = self.resolve(query) {
            return Some(found);
        }
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some((k, p)) = self
            .profiles
            .iter()
            .find(|(_, p)| p.name.trim().eq_ignore_ascii_case(trimmed))
        {
            return Some((k.as_str(), p));
        }
        preset_profiles()
            .iter()
            .find(|(_, p)| p.name.trim().eq_ignore_ascii_case(trimmed))
            .map(|(k, p)| (k.as_str(), p))
    }

    /// 내장·사용자 프로필과 [`preset_profiles`]를 합친 전체 프로필 맵(사용자·내장 우선).
    #[must_use]
    pub fn all_profiles_with_presets(&self) -> BTreeMap<String, Profile> {
        let mut all = preset_profiles().clone();
        for (k, v) in &self.profiles {
            all.insert(k.clone(), v.clone());
        }
        all
    }
}

const LAUNCH_OVERRIDE_PREFIX: &str = "launch\x1f";

/// 에이전트 세션 기동 시 프로필 기본값 위에 얹는 런타임 모델·추론 강도 오버라이드.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

impl LaunchOverrides {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.model.is_none() && self.effort.is_none()
    }
}

fn validate_model_syntax(raw: &str) -> Result<String, String> {
    let model = raw.trim();
    if model.is_empty() {
        return Err("model must not be empty".to_owned());
    }
    if model.len() > 128 {
        return Err("model exceeds 128 bytes".to_owned());
    }
    if model.starts_with('-') {
        return Err(format!("model must not start with '-': {model}"));
    }
    if !model
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':' | '/' | '@'))
    {
        return Err(format!(
            "model contains unsupported characters: {model} (allowed: ASCII alphanumeric, '.', '_', '-', ':', '/', '@')"
        ));
    }
    Ok(model.to_owned())
}

fn validate_effort_syntax(raw: &str) -> Result<String, String> {
    let effort = raw.trim().to_ascii_lowercase();
    if effort.is_empty() {
        return Err("effort must not be empty".to_owned());
    }
    if !matches!(
        effort.as_str(),
        "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
    ) {
        return Err(format!(
            "unsupported effort '{raw}'; expected one of: minimal, low, medium, high, xhigh, max"
        ));
    }
    Ok(effort)
}

fn has_model_flag_in_args(args: &[String]) -> bool {
    args.iter().any(|arg| {
        arg == "--model" || arg == "-m" || arg.starts_with("--model=") || arg.starts_with("-m=")
    })
}

fn has_effort_flag_in_args(args: &[String]) -> bool {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--effort"
            || arg.starts_with("--effort=")
            || arg == "--reasoning-effort"
            || arg.starts_with("--reasoning-effort=")
            || arg == "--thinking"
            || arg.starts_with("--thinking=")
            || arg.contains("model_reasoning_effort")
        {
            return true;
        }
        if (arg == "-c" || arg == "--config")
            && iter
                .next()
                .is_some_and(|val| val.contains("model_reasoning_effort"))
        {
            return true;
        }
    }
    false
}

/// Splits a trailing Antigravity effort suffix (`-low`, `-medium`, `-high`, `-xhigh`, `-max`)
/// from a model ID (e.g., `gemini-4-neon-high` -> `("gemini-4-neon", Some("high"))`).
#[must_use]
pub fn strip_agy_effort_suffix(model: &str) -> (&str, Option<&str>) {
    for effort in ["low", "medium", "high", "xhigh", "max"] {
        if let Some(prefix) = model
            .strip_suffix(effort)
            .and_then(|rest| rest.strip_suffix('-'))
            .filter(|prefix| !prefix.is_empty())
        {
            return (prefix, Some(effort));
        }
    }
    (model, None)
}

/// One row from an Antigravity model listing used to fold a level ID back onto its listed family
/// (Orca `c5de2672` / `#46941`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyListedModel {
    pub id: String,
    pub efforts: Vec<String>,
}

/// Folds an Antigravity level model ID (e.g. `gemini-4-argon-medium`) onto its listed family row
/// and effort (`("gemini-4-argon", "medium")`) so the chat's effort picker stays adjustable.
///
/// Returns `None` when the listing names `model` on its own, the listing is cold/empty, or the
/// family does not offer both the level implied by `model` and the requested `effort` — callers
/// then keep the level ID, which `agy` also accepts.
#[must_use]
pub fn antigravity_listed_family_selection(
    model: &str,
    effort: Option<&str>,
    listed: &[AgyListedModel],
) -> Option<(String, String)> {
    let (family, level) = strip_agy_effort_suffix(model);
    let level = level?;
    if listed.iter().any(|entry| entry.id == model) {
        return None;
    }
    let family_row = listed.iter().find(|entry| entry.id == family)?;
    let target_effort = effort.unwrap_or(level);
    let has_level = family_row.efforts.iter().any(|e| e == level);
    let has_target = family_row.efforts.iter().any(|e| e == target_effort);
    if has_level && has_target {
        Some((family.to_owned(), target_effort.to_owned()))
    } else {
        None
    }
}

/// 에이전트 ID와 프로필에 대해 `overrides`가 문법·공급자·프로필 인자와 충돌하지 않는지 검증하고
/// 정규화된 [`LaunchOverrides`]를 돌려준다.
pub fn validate_launch_overrides(
    agent_id: &str,
    profile: &Profile,
    overrides: &LaunchOverrides,
) -> Result<LaunchOverrides, String> {
    let canon = canonical_id(agent_id);
    let model = match overrides.model.as_deref() {
        Some(raw) => {
            let valid = validate_model_syntax(raw)?;
            if !matches!(
                canon,
                "claude"
                    | "codex"
                    | "agy"
                    | "opencode"
                    | "opencode2"
                    | "openclaude"
                    | "cursor"
                    | "pi"
                    | "omp"
                    | "kimi"
                    | "grok"
                    | "aider"
                    | "qwen"
            ) {
                return Err(format!(
                    "--model override is not supported for agent '{agent_id}'"
                ));
            }
            if has_model_flag_in_args(&profile.launch) || has_model_flag_in_args(&profile.yolo_args)
            {
                return Err(format!(
                    "agent profile '{agent_id}' already defines a model flag in launch/yolo_args"
                ));
            }
            Some(valid)
        }
        None => None,
    };

    let effort = match overrides.effort.as_deref() {
        Some(raw) => {
            let valid = validate_effort_syntax(raw)?;
            match canon {
                "codex" => {
                    if !matches!(
                        valid.as_str(),
                        "minimal" | "low" | "medium" | "high" | "xhigh"
                    ) {
                        return Err(format!(
                            "agent '{agent_id}' supports effort: minimal, low, medium, high, xhigh (got '{valid}')"
                        ));
                    }
                }
                "claude" | "openclaude" => {
                    if !matches!(valid.as_str(), "low" | "medium" | "high" | "xhigh" | "max") {
                        return Err(format!(
                            "agent '{agent_id}' supports effort: low, medium, high, xhigh, max (got '{valid}')"
                        ));
                    }
                }
                "agy" => {
                    if !matches!(valid.as_str(), "low" | "medium" | "high" | "xhigh" | "max") {
                        return Err(format!(
                            "agent '{agent_id}' supports effort: low, medium, high, xhigh, max (got '{valid}')"
                        ));
                    }
                }
                "pi" => {
                    if !matches!(
                        valid.as_str(),
                        "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
                    ) {
                        return Err(format!(
                            "agent '{agent_id}' supports effort: minimal, low, medium, high, xhigh, max (got '{valid}')"
                        ));
                    }
                }
                "omp" => {
                    if !matches!(
                        valid.as_str(),
                        "minimal" | "low" | "medium" | "high" | "xhigh"
                    ) {
                        return Err(format!(
                            "agent '{agent_id}' supports effort: minimal, low, medium, high, xhigh (got '{valid}')"
                        ));
                    }
                }
                "grok" => {
                    if !matches!(valid.as_str(), "low" | "medium" | "high" | "xhigh") {
                        return Err(format!(
                            "agent '{agent_id}' supports effort: low, medium, high, xhigh (got '{valid}')"
                        ));
                    }
                }
                _ => {
                    return Err(format!(
                        "--effort override is not supported for agent '{agent_id}' (supported: agy, claude, codex, grok, pi, omp)"
                    ));
                }
            }
            if has_effort_flag_in_args(&profile.launch)
                || has_effort_flag_in_args(&profile.yolo_args)
            {
                return Err(format!(
                    "agent profile '{agent_id}' already defines an effort/thinking flag in launch/yolo_args"
                ));
            }
            Some(valid)
        }
        None => None,
    };

    Ok(LaunchOverrides { model, effort })
}

/// 검증된 [`LaunchOverrides`]를 `profile.launch`에 반영한다.
pub fn apply_launch_overrides(
    agent_id: &str,
    profile: &mut Profile,
    overrides: &LaunchOverrides,
) -> Result<(), String> {
    let normalized = validate_launch_overrides(agent_id, profile, overrides)?;
    let canon = canonical_id(agent_id);
    let mut model = normalized.model;
    let mut effort = normalized.effort;
    if canon == "agy"
        && let (Some(m), Some(eff)) = (&mut model, &effort)
    {
        let (family, existing_suffix) = strip_agy_effort_suffix(m);
        match existing_suffix {
            Some(existing) if existing == eff.as_str() => {
                // Model ID already encodes the requested effort; avoid redundant --effort.
                effort = None;
            }
            Some(_) => {
                // Antigravity CLI rejects `--model <family>-<old> --effort <new>`.
                // Strip the conflicting suffix so `--model <family> --effort <new>` succeeds.
                *m = family.to_owned();
            }
            None => {}
        }
    }
    if let Some(model) = model {
        if matches!(canon, "opencode" | "opencode2") {
            // Interactive OpenCode v2 TUI rejects `--model` on argv and prints help;
            // pass the model override through `OPENCODE_CONFIG_CONTENT` JSON instead.
            let mut config = match profile.env.get("OPENCODE_CONFIG_CONTENT") {
                Some(raw) if !raw.trim().is_empty() => {
                    let parsed: serde_json::Value = serde_json::from_str(raw).map_err(|e| {
                        format!("profile OPENCODE_CONFIG_CONTENT must be valid JSON: {e}")
                    })?;
                    match parsed {
                        serde_json::Value::Object(map) => map,
                        _ => {
                            return Err(
                                "profile OPENCODE_CONFIG_CONTENT must be a JSON object".to_owned()
                            );
                        }
                    }
                }
                _ => serde_json::Map::new(),
            };
            config.insert("model".to_owned(), serde_json::Value::String(model));
            let encoded = serde_json::to_string(&serde_json::Value::Object(config))
                .map_err(|e| e.to_string())?;
            profile
                .env
                .insert("OPENCODE_CONFIG_CONTENT".to_owned(), encoded);
        } else {
            profile
                .launch
                .push(if canon == "grok" { "-m" } else { "--model" }.to_owned());
            profile.launch.push(model);
        }
    }
    if let Some(effort) = effort {
        match canon {
            "codex" => {
                profile.launch.push("-c".to_owned());
                profile
                    .launch
                    .push(format!("model_reasoning_effort=\"{effort}\""));
            }
            "claude" | "openclaude" | "agy" => {
                profile.launch.push("--effort".to_owned());
                profile.launch.push(effort);
            }
            "grok" => {
                profile.launch.push("--reasoning-effort".to_owned());
                profile.launch.push(effort);
            }
            "pi" | "omp" => {
                profile.launch.push("--thinking".to_owned());
                profile.launch.push(effort);
            }
            _ => {
                return Err(format!(
                    "--effort override is not supported for agent '{agent_id}'"
                ));
            }
        }
    }
    Ok(())
}

/// `Program::Agent { id }` 필드에 에이전트 ID와 [`LaunchOverrides`]를 인코딩한다.
/// 오버라이드가 비어 있으면 기존 프로토콜과 100% 동일하게 `agent_id` 그대로 돌려준다.
pub fn encode_agent_program_id(
    agent_id: &str,
    overrides: &LaunchOverrides,
) -> Result<String, String> {
    let agent_id = agent_id.trim();
    if agent_id.is_empty() || agent_id.contains('\x1f') || agent_id.contains('\0') {
        return Err("invalid agent id".to_owned());
    }
    if overrides.is_empty() {
        return Ok(agent_id.to_owned());
    }
    let model = match overrides.model.as_deref() {
        Some(raw) => validate_model_syntax(raw)?,
        None => String::new(),
    };
    let effort = match overrides.effort.as_deref() {
        Some(raw) => validate_effort_syntax(raw)?,
        None => String::new(),
    };
    Ok(format!(
        "{LAUNCH_OVERRIDE_PREFIX}{agent_id}\x1f{model}\x1f{effort}"
    ))
}

/// [`encode_agent_program_id`]로 인코딩된 `Program::Agent { id }`를 `(agent_id, overrides)`로 복원한다.
pub fn decode_agent_program_id(encoded: &str) -> Result<(&str, LaunchOverrides), String> {
    let Some(rest) = encoded.strip_prefix(LAUNCH_OVERRIDE_PREFIX) else {
        if encoded.is_empty() || encoded.contains('\x1f') || encoded.contains('\0') {
            return Err("invalid agent id".to_owned());
        }
        return Ok((encoded, LaunchOverrides::default()));
    };
    let mut parts = rest.split('\x1f');
    let agent_id = parts
        .next()
        .filter(|s| !s.is_empty() && !s.contains('\0'))
        .ok_or_else(|| "invalid launch override encoding: missing agent id".to_owned())?;
    let model_raw = parts
        .next()
        .ok_or_else(|| "invalid launch override encoding: missing model slot".to_owned())?;
    let effort_raw = parts
        .next()
        .ok_or_else(|| "invalid launch override encoding: missing effort slot".to_owned())?;
    if parts.next().is_some() {
        return Err("invalid launch override encoding: unexpected extra fields".to_owned());
    }
    let model = if model_raw.is_empty() {
        None
    } else {
        Some(validate_model_syntax(model_raw)?)
    };
    let effort = if effort_raw.is_empty() {
        None
    } else {
        Some(validate_effort_syntax(effort_raw)?)
    };
    Ok((agent_id, LaunchOverrides { model, effort }))
}

/// `program`을 `path`(PATH 형식)에서 찾는다. 경로 구분자(`/`, Windows는 `\`도)가 들어 있으면 그 경로만 본다
/// (셸 `command -v`와 같은 규칙).
pub fn which(program: &str, path: &OsStr) -> Option<PathBuf> {
    which_all(program, path).into_iter().next()
}

/// `program`과 일치하는 모든 실행 파일 후보를 `path` 순서대로(중복 제외) 찾는다.
pub fn which_all(program: &str, path: &OsStr) -> Vec<PathBuf> {
    if program.is_empty() {
        return Vec::new();
    }
    if program.contains(std::path::is_separator) {
        return executable(PathBuf::from(program)).into_iter().collect();
    }
    let mut found = Vec::new();
    for dir in std::env::split_paths(path).filter(|d| !d.as_os_str().is_empty()) {
        if let Some(exe) = executable(dir.join(program))
            && !found.contains(&exe)
        {
            found.push(exe);
        }
    }
    found
}

/// 실행 비트가 있는 일반 파일이면 그 경로.
#[cfg(unix)]
fn executable(p: PathBuf) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    p.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .then_some(p)
}

/// Windows에는 실행 비트가 없어 `PATHEXT`(없으면 `.COM;.EXE;.BAT;.CMD`) 확장자를 붙여 본다(`claude` → `claude.cmd`).
/// 이미 확장자가 있으면 그 이름을 먼저 본다.
#[cfg(windows)]
fn executable(p: PathBuf) -> Option<PathBuf> {
    if p.extension().is_some() && p.is_file() {
        return Some(p);
    }
    let exts = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned());
    exts.split(';').filter(|e| !e.is_empty()).find_map(|ext| {
        let mut name = p.clone().into_os_string();
        name.push(ext.to_ascii_lowercase());
        let candidate = PathBuf::from(name);
        candidate.is_file().then_some(candidate)
    })
}

/// `<exe> --version` 출력의 첫 줄. 실패하거나 [`VERSION_TIMEOUT`] 안에 끝나지 않으면 `None`.
pub fn version(exe: &Path) -> Option<String> {
    let mut cmd = crate::os::background_command(exe);
    cmd.arg("--version");
    run_version(cmd)
}

/// `PATH=path` 환경에서 `<exe> --version` 출력의 첫 줄을 읽는다.
/// GUI 앱처럼 최소 PATH로 뜬 프로세스에서도 `#!/usr/bin/env node` 기반 CLI 버전을 확인할 수 있다.
pub fn version_in(exe: &Path, path: &OsStr) -> Option<String> {
    let mut cmd = crate::os::background_command(exe);
    cmd.arg("--version").env("PATH", path);
    run_version(cmd)
}

/// 실행 파일(`exe`)이 Homebrew `Cellar`/`Caskroom` 또는 npm `node_modules` 패키지 심볼릭 링크일 때
/// 바이너리를 실행하지 않고 패키지 메타데이터(폴더명 또는 `package.json`)에서 버전을 읽는다.
#[must_use]
pub fn package_version(exe: &Path) -> Option<String> {
    let canon = exe.canonicalize().ok()?;
    for dir in canon.ancestors().skip(1) {
        let Some(ver_name) = dir.file_name().and_then(OsStr::to_str) else {
            continue;
        };
        if let Some(pkg_dir) = dir.parent()
            && pkg_dir
                .parent()
                .and_then(Path::file_name)
                .and_then(OsStr::to_str)
                .is_some_and(|kind| matches!(kind, "Cellar" | "Caskroom"))
            && !ver_name.is_empty()
            && !ver_name.starts_with('.')
        {
            return Some(ver_name.to_owned());
        }
        let in_node_modules = dir
            .parent()
            .and_then(Path::file_name)
            .and_then(OsStr::to_str)
            .is_some_and(|parent| {
                parent == "node_modules"
                    || (parent.starts_with('@')
                        && dir
                            .parent()
                            .and_then(Path::parent)
                            .and_then(Path::file_name)
                            .and_then(OsStr::to_str)
                            == Some("node_modules"))
            });
        if in_node_modules {
            let pkg_json = dir.join("package.json");
            let Ok(bytes) = std::fs::read(&pkg_json) else {
                continue;
            };
            if bytes.len() > 65_536 {
                continue;
            }
            if let Ok(json) = serde_json::from_slice::<serde_json::Value>(&bytes)
                && let Some(ver) = json
                    .get("version")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
            {
                return Some(ver.to_owned());
            }
        }
    }
    None
}

fn run_version(cmd: Command) -> Option<String> {
    capture(cmd, VERSION_TIMEOUT)?
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_owned)
}

const MAX_CAPTURE_BYTES: u64 = 64 * 1024;

/// 명령의 표준 출력 전체(stderr 버림). 실패하거나 `timeout` 안에 끝나지 않으면 `None`이고 자식은 죽인다.
pub fn capture(mut cmd: Command, timeout: Duration) -> Option<String> {
    let deadline = std::time::Instant::now().checked_add(timeout)?;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    // 손자 프로세스가 파이프를 쥐고 있으면 읽기가 끝나지 않으므로 읽기를 따로 돌리고 시간으로 끊는다.
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let result = stdout
            .by_ref()
            .take(MAX_CAPTURE_BYTES)
            .read_to_end(&mut buf)
            .map(|_| {
                std::io::copy(&mut stdout, &mut std::io::sink()).ok();
                String::from_utf8_lossy(&buf).into_owned()
            });
        tx.send(result).ok();
    });
    let Ok(Ok(out)) =
        rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
    else {
        // 시간 초과 또는 읽기 오류: Windows `.cmd` shim의 손자(node)까지 끝낸다.
        crate::os::kill_tree(&mut child);
        return None;
    };
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            _ => {
                crate::os::kill_tree(&mut child);
                return None;
            }
        }
    };
    status.success().then_some(out)
}

/// Native chat & bot idle auto-stop disabled sentinel (`0` = Never, Orca parity).
pub const NATIVE_CHAT_IDLE_STOP_NEVER: u32 = 0;

/// Default idle window in minutes before stopping an idle native chat or bot agent.
///
/// Idle auto-stop is strictly opt-in: Krill never ends user sessions by default, so the default
/// is [`NATIVE_CHAT_IDLE_STOP_NEVER`]. Users choose a preset from
/// [`NATIVE_CHAT_IDLE_STOP_MINUTE_CHOICES`] to enable it.
pub const DEFAULT_NATIVE_CHAT_IDLE_STOP_MINUTES: u32 = NATIVE_CHAT_IDLE_STOP_NEVER;

/// Allowed preset minute choices for native chat & bot idle auto-stop (Orca parity).
pub const NATIVE_CHAT_IDLE_STOP_MINUTE_CHOICES: [u32; 8] =
    [15, 30, 60, 120, 240, 480, 1440, NATIVE_CHAT_IDLE_STOP_NEVER];

/// Returns `true` when `minutes` is one of the standard preset choices in
/// [`NATIVE_CHAT_IDLE_STOP_MINUTE_CHOICES`].
#[must_use]
pub const fn is_native_chat_idle_stop_choice(minutes: u32) -> bool {
    matches!(
        minutes,
        15 | 30 | 60 | 120 | 240 | 480 | 1440 | NATIVE_CHAT_IDLE_STOP_NEVER
    )
}

/// Validates a persisted `native_chat_idle_stop_minutes` setting value, falling back to
/// [`DEFAULT_NATIVE_CHAT_IDLE_STOP_MINUTES`] when absent, negative, or out of `u32` range.
#[must_use]
pub fn native_chat_idle_stop_minutes(raw: Option<i64>) -> u32 {
    match raw {
        Some(minutes) if minutes >= 0 => {
            u32::try_from(minutes).unwrap_or(DEFAULT_NATIVE_CHAT_IDLE_STOP_MINUTES)
        }
        _ => DEFAULT_NATIVE_CHAT_IDLE_STOP_MINUTES,
    }
}

/// Returns the idle window in milliseconds before stopping an idle chat or bot agent,
/// or `None` when disabled (`0` = Never).
#[must_use]
pub fn native_chat_idle_stop_ms(minutes: Option<u32>) -> Option<u64> {
    let mins = minutes.unwrap_or(DEFAULT_NATIVE_CHAT_IDLE_STOP_MINUTES);
    if mins == NATIVE_CHAT_IDLE_STOP_NEVER {
        None
    } else {
        Some(u64::from(mins).saturating_mul(60_000))
    }
}

/// Returns the idle window as a [`Duration`], or `None` when disabled (`0` = Never).
#[must_use]
pub fn native_chat_idle_stop_duration(minutes: Option<u32>) -> Option<Duration> {
    native_chat_idle_stop_ms(minutes).map(Duration::from_millis)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod native_chat_idle_stop_tests {
    use super::*;

    #[test]
    fn choices_and_defaults_keep_idle_stop_opt_in() {
        assert_eq!(NATIVE_CHAT_IDLE_STOP_NEVER, 0);
        // Krill never ends user sessions by default: idle auto-stop is opt-in.
        assert_eq!(
            DEFAULT_NATIVE_CHAT_IDLE_STOP_MINUTES,
            NATIVE_CHAT_IDLE_STOP_NEVER
        );
        assert_eq!(
            NATIVE_CHAT_IDLE_STOP_MINUTE_CHOICES,
            [15, 30, 60, 120, 240, 480, 1440, 0]
        );
        for choice in NATIVE_CHAT_IDLE_STOP_MINUTE_CHOICES {
            assert!(is_native_chat_idle_stop_choice(choice));
        }
        assert!(!is_native_chat_idle_stop_choice(45));
    }

    #[test]
    fn minutes_and_ms_conversion_handles_never_and_invalid_values() {
        assert_eq!(native_chat_idle_stop_minutes(None), 0);
        assert_eq!(native_chat_idle_stop_minutes(Some(-5)), 0);
        assert_eq!(native_chat_idle_stop_minutes(Some(0)), 0);
        assert_eq!(native_chat_idle_stop_minutes(Some(120)), 120);
        assert_eq!(native_chat_idle_stop_minutes(Some(i64::MAX)), 0);

        // Absent setting means Never (opt-in), not a 30-minute timer.
        assert_eq!(native_chat_idle_stop_ms(None), None);
        assert_eq!(native_chat_idle_stop_duration(None), None);
        assert_eq!(native_chat_idle_stop_ms(Some(30)), Some(30 * 60_000));
        assert_eq!(native_chat_idle_stop_ms(Some(0)), None);
        assert_eq!(native_chat_idle_stop_ms(Some(15)), Some(900_000));
        assert_eq!(native_chat_idle_stop_ms(Some(1440)), Some(86_400_000));
        assert_eq!(native_chat_idle_stop_duration(Some(0)), None);
        assert_eq!(
            native_chat_idle_stop_duration(Some(30)),
            Some(Duration::from_mins(30))
        );
    }
}

/// A `.cmd` shim's cmd.exe is the child; its grandchild holds stdout. Timing out must end both.
#[cfg(all(test, windows))]
mod capture_tree_tests {
    const HELPER_EXE_ENV: &str = "KRILL_CAPTURE_HELPER_EXE";
    const HELPER_PID_FILE_ENV: &str = "KRILL_CAPTURE_GRANDCHILD_PID_FILE";
    const HELPER_TEST: &str = "agent::capture_tree_tests::capture_grandchild_helper";

    /// Grandchild helper invoked through `agent.cmd`. Returns immediately unless the parent test
    /// sets `HELPER_PID_FILE_ENV`, so `cargo test -- --ignored` stays harmless.
    #[test]
    #[ignore = "helper process for batch shim timeout test"]
    fn capture_grandchild_helper() {
        let Some(pid_file) = std::env::var_os(HELPER_PID_FILE_ENV) else {
            return;
        };
        let pid_file = std::path::PathBuf::from(pid_file);
        let tmp = pid_file.with_extension("pid.tmp");
        std::fs::write(&tmp, std::process::id().to_string()).unwrap();
        std::fs::rename(&tmp, &pid_file).unwrap();
        std::thread::sleep(std::time::Duration::from_secs(60));
    }

    #[test]
    fn capture_timeout_ends_batch_shim_grandchild() {
        let root = std::env::temp_dir().join(format!("krill-capture-tree-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        std::fs::create_dir_all(&root).unwrap();
        let pid_file = root.join("grandchild.pid");
        let shim = root.join("agent.cmd");
        std::fs::write(
            &shim,
            format!(
                "@echo off\r\n\"%{HELPER_EXE_ENV}%\" {HELPER_TEST} --exact --ignored --nocapture --test-threads=1\r\n"
            ),
        )
        .unwrap();
        let exe = std::env::current_exe().unwrap();
        let mut cmd = std::process::Command::new(&shim);
        cmd.env(HELPER_EXE_ENV, exe)
            .env(HELPER_PID_FILE_ENV, &pid_file);
        let out = super::capture(cmd, std::time::Duration::from_secs(5));
        assert!(out.is_none());
        let pid = std::fs::read_to_string(&pid_file).unwrap();
        let pid = pid.trim();
        assert!(!pid.is_empty(), "grandchild pid file was empty");
        let list = std::process::Command::new("tasklist.exe")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .output()
            .unwrap();
        let list = String::from_utf8_lossy(&list.stdout);
        assert!(!list.contains(&format!("\"{pid}\"")), "{list}");
        std::fs::remove_dir_all(root).ok();
    }
}

#[cfg(test)]
mod executable_identity_tests {
    use super::*;
    #[test]
    fn provider_identity_accepts_windows_wrappers_without_rewriting_program() {
        for program in [r"C:\Tools\Claude.EXE", "/tools/claude.cmd", "CLAUDE.bat"] {
            assert_eq!(executable_id(program), "claude");
            assert_eq!(
                crate::usage::ProviderKind::parse(program),
                Some(crate::usage::ProviderKind::Claude)
            );
        }
        assert_eq!(executable_id(r"\\server\cli\Antigravity.cmd"), "agy");
        assert_eq!(executable_id("claude.exe.backup"), "claude.exe.backup");
    }
}
