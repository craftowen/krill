//! 서명된 에이전트 프로필·화면 규칙(MK-091, T4-37).
//!
//! 앱 업데이트 없이 규칙을 교체하는 배포 채널의 검증·적용 부분이다. 이번 이슈는 로컬
//! 서명 규칙 파일의 검증·적용까지이며 외부 서버 fetch는 없다. 서명이 틀리거나 파일이
//! 손상됐으면 거부하고 호출자는 내장 규칙을 유지한다.
//!
//! # 파일 형식
//!
//! ```text
//! [u32 LE payload_len][payload TOML 바이트][64바이트 Ed25519 서명]
//! ```
//!
//! 서명 대상은 payload 바이트 전체다. payload는 `agents.toml`과 같은 `[agent.<id>]`
//! 표에 `[screen]` 표를 더한 TOML이다. 모르는 키(전역 `permission` 포함)는 무시한다.
//! 전역 권한은 서명 파일로 바꾸지 않는다. 로컬 토글이 우선이다.
//!
//! 새 IPC 기능 비트는 쓰지 않는다. 서명 프로필은 기존 `AgentSettings` 조회에 그대로
//! 담기고, 서명 화면 규칙은 기존 보조 감지 경로가 그대로 쓴다.

use std::collections::BTreeMap;
use std::fmt;

use ring::signature::{ED25519, UnparsedPublicKey};
use serde::{Deserialize, Serialize};

use super::{Agents, Profile};

/// 서명 규칙 파일 이름(상태 디렉터리 아래).
pub const RULES_FILE_NAME: &str = "agent-rules.signed";
/// 신뢰 앵커(공개키 hex 64자) 파일 이름. 없으면 서명 규칙을 쓰지 않고 내장 규칙만 쓴다.
pub const PUBLIC_KEY_FILE_NAME: &str = "agent-rules.pub";
/// 기본 원격 서명 규칙 배포 URL(MK-091).
pub const DEFAULT_RULES_URL: &str =
    "https://github.com/craftowen/krill/releases/latest/download/agent-rules.signed";
/// 서명 파일 전체 상한.
pub const MAX_SIGNED_BYTES: usize = 64 * 1024;
/// 페이로드(TOML) 상한.
pub const MAX_PAYLOAD_BYTES: usize = 56 * 1024;
/// 서명 규칙이 더하는 프로필 수 상한.
pub const MAX_SIGNED_PROFILES: usize = crate::control::MAX_AGENT_PROFILES;
/// 규칙 문자열(문구·접두·id·이름) 바이트 상한.
pub const MAX_RULE_TEXT: usize = crate::control::MAX_AGENT_TEXT;
/// 규칙 목록(문구·접두) 항목 수 상한.
pub const MAX_RULE_ENTRIES: usize = 64;
/// 글리프 목록 항목 수 상한.
pub const MAX_GLYPH_ENTRIES: usize = 32;
/// 지원하는 페이로드 버전. 다른 버전은 거부한다.
pub const SUPPORTED_VERSION: u32 = 1;

/// Ed25519 공개키(32바이트).
pub type PublicKey = [u8; 32];
/// Ed25519 서명(64바이트).
pub type Signature = [u8; 64];

/// 서명 규칙을 읽지 못한 이유. 파일 내용은 담지 않는다(로그 리댁션).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RulesError {
    /// [`MAX_SIGNED_BYTES`]·[`MAX_PAYLOAD_BYTES`]를 넘는다.
    TooLarge,
    /// 길이·서명·공개키가 짧거나 남는 바이트가 있다.
    Truncated,
    /// 서명이 공개키·페이로드와 맞지 않는다.
    BadSignature,
    /// TOML이 깨졌거나 UTF-8이 아니다.
    BadPayload,
    /// [`SUPPORTED_VERSION`]이 아니다.
    UnsupportedVersion,
    /// 프로필·문구 수나 길이가 상한을 넘는다.
    OverLimit,
    /// 설치된 시리얼보다 낮은 시리얼로 되돌리려 한다(안티 롤백).
    Rollback,
}

impl fmt::Display for RulesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => f.write_str("signed rules exceed size limit"),
            Self::Truncated => f.write_str("signed rules truncated"),
            Self::BadSignature => f.write_str("signed rules signature mismatch"),
            Self::BadPayload => f.write_str("signed rules payload unreadable"),
            Self::UnsupportedVersion => f.write_str("signed rules version unsupported"),
            Self::OverLimit => f.write_str("signed rules exceed entry limit"),
            Self::Rollback => f.write_str("signed rules serial rollback rejected"),
        }
    }
}

impl std::error::Error for RulesError {}

/// 화면 메뉴 판정. `krilld`의 `AgentState`로 옮기기 전 단계다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuHit {
    Blocked,
    Waiting,
}

/// 화면 규칙. 기본값은 MK-049의 하드코딩과 같은 내장 규칙이다.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenRules {
    /// 선택 항목과 함께 있으면 멈춤(승인 메뉴·trust)으로 보는 문구(소문자 비교).
    #[serde(default = "default_blocked_phrases")]
    pub blocked_phrases: Vec<String>,
    /// 선택 항목과 함께 있으면 대기(진행 확인)로 보는 문구(소문자 비교).
    #[serde(default = "default_waiting_phrases")]
    pub waiting_phrases: Vec<String>,
    /// 모두 있어야 대기 조건이 되는 문구 쌍(소문자 비교). 비어 있으면 쓰지 않는다.
    #[serde(default = "default_waiting_combo")]
    pub waiting_combo: Vec<String>,
    /// 메뉴 선택 줄 접두(앞 공백·`│┃` 제거 뒤, 대소문자 그대로).
    #[serde(default = "default_select_prefixes")]
    pub select_prefixes: Vec<String>,
    /// 대화상자가 사라지고 남은 프롬프트 줄(양끝 공백 제거 뒤, 정확히 일치).
    #[serde(default = "default_prompt_lines")]
    pub prompt_lines: Vec<String>,
    /// 완료 글리프(구분 공백 뒤).
    #[serde(default = "default_done_glyph")]
    pub done_glyph: char,
    /// 확인 필요(권한 요청) 글리프(구분 공백 뒤, Gemini `✋`·Qoder `▲`).
    #[serde(default = "default_waiting_glyphs")]
    pub waiting_glyphs: Vec<char>,
    /// 작업 중 글리프.
    #[serde(default = "default_working_glyphs")]
    pub working_glyphs: Vec<char>,
    /// 스피너 글리프. 본문을 기억해 스피너가 사라지면 완료로 본다.
    #[serde(default = "default_spinner_glyphs")]
    pub spinner_glyphs: Vec<char>,
    /// 스피너 본문 앞 구분자(Codex `⠋ | …`의 `|`).
    #[serde(default = "default_spinner_separators")]
    pub spinner_separators: Vec<char>,
}

fn default_blocked_phrases() -> Vec<String> {
    [
        "trust this folder",
        "trust the files",
        "trust this workspace",
        "do you trust the contents of this project",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

fn default_waiting_phrases() -> Vec<String> {
    [
        "do you want to proceed",
        "do you want to make this edit",
        "do you want to create",
        "do you want to approve",
        "would you like to proceed",
        "would you like to run",
        "allow this",
        "run this command",
        "accept this file edit",
        "approval required",
        "requested permission",
        "yes, grant permission",
        "yes, run command",
        "yes, accept this change",
        "yes, allow",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

fn default_waiting_combo() -> Vec<String> {
    ["enter to select", "esc to cancel"]
        .into_iter()
        .map(str::to_owned)
        .collect()
}

fn default_select_prefixes() -> Vec<String> {
    [
        "❯ 1.", "› 1.", "> 1.", "❯ 2.", "› 2.", "> 2.", "❯ 3.", "› 3.", "> 3.", "1. Yes", "2. Yes",
        "3. Yes", "1. No", "2. No", "3. No", "1. Allow", "❯ Yes", "› Yes", "> Yes", "❯ No", "› No",
        "> No",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

fn default_prompt_lines() -> Vec<String> {
    ["❯", "›", ">"].into_iter().map(str::to_owned).collect()
}

fn default_done_glyph() -> char {
    '✳'
}

fn default_waiting_glyphs() -> Vec<char> {
    ['✋', '▲'].to_vec()
}

fn default_working_glyphs() -> Vec<char> {
    ['◐', '◑', '◒', '◓', '✦', '⏲'].to_vec()
}

fn default_spinner_glyphs() -> Vec<char> {
    ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'].to_vec()
}

fn default_spinner_separators() -> Vec<char> {
    ['|'].to_vec()
}

impl Default for ScreenRules {
    fn default() -> Self {
        Self {
            blocked_phrases: default_blocked_phrases(),
            waiting_phrases: default_waiting_phrases(),
            waiting_combo: default_waiting_combo(),
            select_prefixes: default_select_prefixes(),
            prompt_lines: default_prompt_lines(),
            done_glyph: default_done_glyph(),
            waiting_glyphs: default_waiting_glyphs(),
            working_glyphs: default_working_glyphs(),
            spinner_glyphs: default_spinner_glyphs(),
            spinner_separators: default_spinner_separators(),
        }
    }
}

/// Codex의 비동기 질문은 작업 중에도 footer에 남는다. 본문 문구나 일반 후속 입력은
/// 제외하고, 인접한 제목·양수 질문 수·응답 키 안내를 모두 확인한다.
#[must_use]
pub fn has_pending_question(screen: &str) -> bool {
    let lines: Vec<_> = screen.lines().rev().take(12).map(str::trim).collect();
    lines.windows(3).any(|lines| {
        let mut lines = lines.iter();
        let Some(answer) = lines
            .next()
            .and_then(|line| line.strip_suffix(" to answer"))
        else {
            return false;
        };
        if answer.is_empty() {
            return false;
        }
        let Some(question) = lines.next().and_then(|line| line.strip_prefix("? ")) else {
            return false;
        };
        let Some((count, label)) = question.split_once(' ') else {
            return false;
        };
        count.parse::<u32>().is_ok_and(|count| count > 0)
            && matches!(label, "question" | "questions")
            && lines.next() == Some(&"• Queued follow-up inputs")
    })
}

impl ScreenRules {
    /// 메뉴 선택 항목이 있고 멈춤·대기 문구가 있으면 판정한다. 설명 문장 한 줄만으로는
    /// 상태를 바꾸지 않는다(MK-049와 같은 규칙).
    #[must_use]
    pub fn menu_hit(&self, screen: &str) -> Option<MenuHit> {
        let selected = screen.lines().any(|line| {
            let line = line.trim_start_matches(|c: char| c.is_whitespace() || c == '│' || c == '┃');
            self.select_prefixes
                .iter()
                .any(|prefix| line.starts_with(prefix.as_str()))
        });
        if !selected {
            return None;
        }
        let lower = screen.to_lowercase();
        let contains = |phrase: &String| lower.contains(&phrase.to_lowercase());
        if self.blocked_phrases.iter().any(contains) {
            Some(MenuHit::Blocked)
        } else if self.waiting_phrases.iter().any(contains)
            || (!self.waiting_combo.is_empty() && self.waiting_combo.iter().all(contains))
        {
            Some(MenuHit::Waiting)
        } else {
            None
        }
    }

    /// 대화상자가 사라지고 프롬프트만 남았는가.
    #[must_use]
    pub fn is_prompt(&self, screen: &str) -> bool {
        screen.lines().any(|line| {
            let trimmed = line.trim();
            self.prompt_lines.iter().any(|prompt| trimmed == prompt)
                || trimmed.starts_with("> Accept-edits mode:")
                || trimmed.starts_with("> Auto mode:")
                || trimmed.starts_with("> Plan mode:")
        })
    }

    /// Explain why a screen/title matches (or does not match) these rules.
    /// Shared by live `krill agent explain <id>` and offline `krill agent explain --file`.
    #[must_use]
    pub fn explain(&self, title: &str, screen: &str) -> crate::control::ScreenExplain {
        let mut matched_select_prefixes = Vec::new();
        for line in screen.lines() {
            let trimmed =
                line.trim_start_matches(|c: char| c.is_whitespace() || c == '│' || c == '┃');
            for prefix in &self.select_prefixes {
                if trimmed.starts_with(prefix.as_str())
                    && !matched_select_prefixes.iter().any(|p| p == prefix)
                    && matched_select_prefixes.len() < crate::control::MAX_EXPLAIN_ITEMS
                {
                    matched_select_prefixes.push(prefix.clone());
                }
            }
        }
        let lower = screen.to_lowercase();
        let matched_blocked_phrases: Vec<String> = self
            .blocked_phrases
            .iter()
            .filter(|phrase| lower.contains(&phrase.to_lowercase()))
            .take(crate::control::MAX_EXPLAIN_ITEMS)
            .cloned()
            .collect();
        let matched_waiting_phrases: Vec<String> = self
            .waiting_phrases
            .iter()
            .filter(|phrase| lower.contains(&phrase.to_lowercase()))
            .take(crate::control::MAX_EXPLAIN_ITEMS)
            .cloned()
            .collect();
        let matched_waiting_combo = !self.waiting_combo.is_empty()
            && self
                .waiting_combo
                .iter()
                .all(|phrase| lower.contains(&phrase.to_lowercase()));
        let menu_hit = self.menu_hit(screen).map(|hit| match hit {
            MenuHit::Blocked => "blocked".to_owned(),
            MenuHit::Waiting => "waiting".to_owned(),
        });
        let (title_state, title_glyph) = self.explain_title(title);
        crate::control::ScreenExplain {
            menu_hit,
            matched_select_prefixes,
            matched_blocked_phrases,
            matched_waiting_phrases,
            matched_waiting_combo,
            is_prompt: self.is_prompt(screen),
            has_pending_question: has_pending_question(screen),
            title_state,
            title_glyph,
        }
    }

    fn explain_title(&self, title: &str) -> (Option<String>, Option<String>) {
        let title = title.trim();
        if title.is_empty() {
            return (None, None);
        }
        if title == "π !" || title.starts_with("π ! ") {
            return (Some("waiting".to_owned()), Some("π !".to_owned()));
        }
        let mut chars = title.chars();
        if let Some(glyph) = chars.next()
            && chars.as_str().starts_with(char::is_whitespace)
        {
            let glyph_str = glyph.to_string();
            if glyph == self.done_glyph || glyph == '◇' {
                return (Some("done".to_owned()), Some(glyph_str));
            }
            if self.waiting_glyphs.contains(&glyph) {
                return (Some("waiting".to_owned()), Some(glyph_str));
            }
            if self.working_glyphs.contains(&glyph) || self.spinner_glyphs.contains(&glyph) {
                return (Some("working".to_owned()), Some(glyph_str));
            }
        }
        let lower = title.to_ascii_lowercase();
        if let Some(rest) = lower
            .strip_prefix("[ ! ]")
            .or_else(|| lower.strip_prefix("[ . ]"))
            && rest.trim_start().starts_with("action required")
        {
            return (
                Some("waiting".to_owned()),
                Some("action required".to_owned()),
            );
        }
        if (lower.contains("action required") || lower.contains("permission"))
            && [
                "claude",
                "codex",
                "agy",
                "antigravity",
                "gemini",
                "cursor",
                "opencode",
                "pi",
                "copilot",
                "aider",
                "kimi",
                "qwen",
                "droid",
                "hermes",
            ]
            .iter()
            .any(|agent| lower.contains(agent))
        {
            return (Some("waiting".to_owned()), None);
        }
        (None, None)
    }
}

/// 서명 페이로드. `[agent.<id>]`는 [`Agents`]와 같은 모양이다.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct RulesPayload {
    #[serde(default)]
    pub version: u32,
    /// 단조 증가하는 배포 시리얼(안티 롤백). 구 페이로드는 0으로 읽힌다.
    #[serde(default)]
    pub serial: u64,
    /// 배포 시각 문자열(예: RFC 3339). 표시용 메타데이터.
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub screen: ScreenRules,
    #[serde(default, rename = "agent")]
    pub profiles: BTreeMap<String, Profile>,
}

impl RulesPayload {
    /// 내장 프로필에 서명 규칙을 겹친다. 같은 id는 서명 규칙이 통째로 이긴다(사용자
    /// 파일은 그 위에 겹친다). 전역 `permission`은 서명 파일에 있어도 바꾸지 않는다.
    pub fn apply(&self, agents: &mut Agents) {
        agents.profiles.extend(self.profiles.clone());
    }
}

/// `public` 공개키로 `payload`의 Ed25519 `signature`를 검증한다.
#[must_use]
pub fn verify(public: &PublicKey, payload: &[u8], signature: &Signature) -> bool {
    UnparsedPublicKey::new(&ED25519, public)
        .verify(payload, signature)
        .is_ok()
}

/// 서명 파일 바이트를 만든다. 배포 도구·테스트용이다.
pub fn pack(payload: &[u8], signature: &Signature) -> Result<Vec<u8>, RulesError> {
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(RulesError::TooLarge);
    }
    let len = u32::try_from(payload.len()).map_err(|_| RulesError::TooLarge)?;
    let mut out = Vec::with_capacity(payload.len().saturating_add(68));
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(payload);
    out.extend_from_slice(signature);
    Ok(out)
}

/// 서명 파일 바이트를 검증하고 페이로드를 읽는다. 실패하면 호출자는 내장 규칙을 유지한다.
pub fn load_signed(public: &PublicKey, bytes: &[u8]) -> Result<RulesPayload, RulesError> {
    if bytes.len() > MAX_SIGNED_BYTES {
        return Err(RulesError::TooLarge);
    }
    let (len_bytes, rest) = bytes
        .split_first_chunk::<4>()
        .ok_or(RulesError::Truncated)?;
    let len = usize::try_from(u32::from_le_bytes(*len_bytes)).map_err(|_| RulesError::TooLarge)?;
    if len > MAX_PAYLOAD_BYTES {
        return Err(RulesError::TooLarge);
    }
    let payload = rest.get(..len).ok_or(RulesError::Truncated)?;
    let tail = rest.get(len..).ok_or(RulesError::Truncated)?;
    if tail.len() != 64 {
        return Err(RulesError::Truncated);
    }
    let signature: &Signature = tail.first_chunk().ok_or(RulesError::Truncated)?;
    if !verify(public, payload, signature) {
        return Err(RulesError::BadSignature);
    }
    let text = str::from_utf8(payload).map_err(|_| RulesError::BadPayload)?;
    let parsed: RulesPayload = toml::from_str(text).map_err(|_| RulesError::BadPayload)?;
    check_limits(&parsed)?;
    if parsed.version != SUPPORTED_VERSION {
        return Err(RulesError::UnsupportedVersion);
    }
    Ok(parsed)
}

/// 서명 파일 바이트를 검증하고 시리얼 하한(`min_serial`)까지 검사한다(안티 롤백).
pub fn load_signed_checked(
    public: &PublicKey,
    bytes: &[u8],
    min_serial: u64,
) -> Result<RulesPayload, RulesError> {
    let parsed = load_signed(public, bytes)?;
    if parsed.serial < min_serial {
        return Err(RulesError::Rollback);
    }
    Ok(parsed)
}

fn check_limits(payload: &RulesPayload) -> Result<(), RulesError> {
    if payload
        .published_at
        .as_ref()
        .is_some_and(|s| s.len() > MAX_RULE_TEXT || s.chars().any(char::is_control))
    {
        return Err(RulesError::OverLimit);
    }
    if payload.profiles.len() > MAX_SIGNED_PROFILES {
        return Err(RulesError::OverLimit);
    }
    let text_ok = |s: &String| s.len() <= MAX_RULE_TEXT;
    if payload
        .profiles
        .iter()
        .any(|(id, profile)| !text_ok(id) || !text_ok(&profile.name))
    {
        return Err(RulesError::OverLimit);
    }
    let screen = &payload.screen;
    let lists = [
        &screen.blocked_phrases,
        &screen.waiting_phrases,
        &screen.waiting_combo,
        &screen.select_prefixes,
        &screen.prompt_lines,
    ];
    if lists
        .iter()
        .any(|list| list.len() > MAX_RULE_ENTRIES || list.iter().any(|s| !text_ok(s)))
    {
        return Err(RulesError::OverLimit);
    }
    if screen.waiting_glyphs.len() > MAX_GLYPH_ENTRIES
        || screen.working_glyphs.len() > MAX_GLYPH_ENTRIES
        || screen.spinner_glyphs.len() > MAX_GLYPH_ENTRIES
        || screen.spinner_separators.len() > MAX_GLYPH_ENTRIES
    {
        return Err(RulesError::OverLimit);
    }
    Ok(())
}

/// 신뢰 앵커 파일 내용(hex 64자, 앞뒤 공백 허용)을 공개키로 읽는다.
#[must_use]
pub fn decode_public_key(text: &str) -> Option<PublicKey> {
    let text = text.trim();
    if text.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    let raw = text.as_bytes();
    let (chunks, _) = raw.as_chunks::<2>();
    for (slot, pair) in out.iter_mut().zip(chunks) {
        let [hi, lo] = *pair;
        *slot = (nibble(hi)? << 4) | nibble(lo)?;
    }
    Some(out)
}

fn nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte.saturating_sub(b'0')),
        b'a'..=b'f' => Some(byte.saturating_sub(b'a').saturating_add(10)),
        b'A'..=b'F' => Some(byte.saturating_sub(b'A').saturating_add(10)),
        _ => None,
    }
}

/// Maximum number of argv elements accepted via OSC 7577 program resume announcements.
pub const MAX_OSC_RESUME_ARGS: usize = 32;
/// Maximum byte length of a single OSC 7577 argument.
pub const MAX_OSC_RESUME_ARG_BYTES: usize = 512;

/// Validate a program-declared resume argv received via OSC 7577.
///
/// Rejects empty argv, shell metacharacters or control bytes in the program path, relative path
/// traversal (`..`), generic shells/interpreters/wrappers/launchers, dangerous execution or
/// permission-bypass flags, and overlong argument lists so cold resume never executes untrusted
/// shell or interpreter payloads injected through terminal output.
#[must_use]
pub fn validate_osc_resume_argv(argv: &[String]) -> bool {
    if argv.is_empty() || argv.len() > MAX_OSC_RESUME_ARGS {
        return false;
    }
    let Some(prog) = argv.first() else {
        return false;
    };
    if prog.is_empty() || prog.len() > 256 {
        return false;
    }
    if prog.chars().any(|c| {
        c.is_control()
            || c.is_whitespace()
            || matches!(
                c,
                ';' | '&'
                    | '|'
                    | '$'
                    | '`'
                    | '>'
                    | '<'
                    | '('
                    | ')'
                    | '{'
                    | '}'
                    | '*'
                    | '?'
                    | '\''
                    | '"'
            )
    }) {
        return false;
    }
    let is_simple_name = !prog.contains('/')
        && !prog.contains('\\')
        && !prog.contains(':')
        && prog != "."
        && prog != "..";
    let is_safe_abs = std::path::Path::new(prog).is_absolute()
        && !std::path::Path::new(prog)
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir));
    if !is_simple_name && !is_safe_abs {
        return false;
    }
    let basename = prog
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(prog)
        .to_ascii_lowercase();
    if is_blocked_osc_resume_binary(&basename) {
        return false;
    }
    argv.iter().skip(1).all(|arg| {
        arg.len() <= MAX_OSC_RESUME_ARG_BYTES
            && !arg.chars().any(char::is_control)
            && !is_blocked_osc_resume_arg(arg)
    })
}

fn is_blocked_osc_resume_binary(lower_basename: &str) -> bool {
    let stem = lower_basename
        .strip_suffix(".exe")
        .or_else(|| lower_basename.strip_suffix(".cmd"))
        .or_else(|| lower_basename.strip_suffix(".bat"))
        .or_else(|| lower_basename.strip_suffix(".com"))
        .unwrap_or(lower_basename);
    let unversioned = stem.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    for candidate in [stem, unversioned] {
        if matches!(
            candidate,
            // Shells & script hosts
            "sh" | "bash"
                | "zsh"
                | "dash"
                | "fish"
                | "ksh"
                | "csh"
                | "tcsh"
                | "ash"
                | "busybox"
                | "cmd"
                | "powershell"
                | "pwsh"
                | "osascript"
                | "cscript"
                | "wscript"
                | "mshta"
                // Command wrappers, privilege / process launchers, & Windows LOLBins
                | "env"
                | "sudo"
                | "doas"
                | "su"
                | "nohup"
                | "nice"
                | "ionice"
                | "timeout"
                | "stdbuf"
                | "setsid"
                | "script"
                | "chroot"
                | "xargs"
                | "find"
                | "parallel"
                | "open"
                | "xdg-open"
                | "gio"
                | "start"
                | "wsl"
                | "wslconfig"
                | "rundll"
                | "rundll32"
                | "regsvr"
                | "regsvr32"
                | "certutil"
                | "bitsadmin"
                | "forfiles"
                | "schtasks"
                | "msiexec"
                | "conhost"
                | "wt"
                | "explorer"
                // Language runtimes, package runners, & text processors capable of `-c` / `-e` eval
                | "python"
                | "py"
                | "node"
                | "nodejs"
                | "bun"
                | "deno"
                | "npx"
                | "pnpx"
                | "bunx"
                | "uv"
                | "uvx"
                | "pipx"
                | "perl"
                | "ruby"
                | "php"
                | "lua"
                | "luajit"
                | "tclsh"
                | "wish"
                | "expect"
                | "awk"
                | "gawk"
                | "mawk"
                | "nawk"
                | "sed"
                // Network / remote execution / debugger binaries
                | "ssh"
                | "scp"
                | "sftp"
                | "curl"
                | "wget"
                | "nc"
                | "ncat"
                | "netcat"
                | "socat"
                | "telnet"
                | "openssl"
                | "lldb"
                | "gdb"
        ) {
            return true;
        }
    }
    false
}

fn is_blocked_osc_resume_arg(arg: &str) -> bool {
    let trimmed = arg.trim();
    let lower = trimmed.to_ascii_lowercase();
    let flag = lower
        .split_once('=')
        .map_or(lower.as_str(), |(head, _)| head);
    if matches!(
        flag,
        "-c" | "-e"
            | "-p"
            | "exec"
            | "--eval"
            | "--command"
            | "--print"
            | "--dangerously-skip-permissions"
            | "--dangerously-bypass-approvals-and-sandbox"
            | "--yolo"
            | "--approval-mode"
            | "--permission-mode"
            | "--mcp-config"
            | "--settings"
            | "--plugin-dir"
    ) {
        return true;
    }
    // Reject bundled short options containing `-c`, `-e`, or `-p` (e.g. `-ec`, `-pc`).
    if let Some(short) = lower.strip_prefix('-')
        && !short.starts_with('-')
        && short.len() > 1
        && !short.chars().all(|ch| ch.is_ascii_digit())
        && short.chars().any(|ch| matches!(ch, 'c' | 'e' | 'p'))
    {
        return true;
    }
    false
}

/// Parsed result of an OSC 7577 (`\x1b]7577;<payload>\x07`) announcement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OscResumeUpdate {
    Clear,
    Set(Vec<String>),
}

/// Parse OSC 7577 (`\x1b]7577;<payload>\x07`) parameters.
///
/// Returns `Some(OscResumeUpdate::Clear)` on explicit clear (`""` or `"clear"`),
/// `Some(OscResumeUpdate::Set(argv))` on a validated resume argv (JSON array or `;`-delimited tokens),
/// or `None` if malformed/rejected.
#[must_use]
pub fn parse_osc_resume_payload(params: &[&[u8]]) -> Option<OscResumeUpdate> {
    if params.is_empty() {
        return Some(OscResumeUpdate::Clear);
    }
    if let [single] = params {
        let text = std::str::from_utf8(single).ok()?.trim();
        if text.is_empty() || text.eq_ignore_ascii_case("clear") {
            return Some(OscResumeUpdate::Clear);
        }
        if text.starts_with('[') {
            let parsed: Vec<String> = serde_json::from_str(text).ok()?;
            return validate_osc_resume_argv(&parsed).then_some(OscResumeUpdate::Set(parsed));
        }
        let argv = vec![text.to_owned()];
        return validate_osc_resume_argv(&argv).then_some(OscResumeUpdate::Set(argv));
    }
    let joined = params.join(&b';');
    if let Ok(text) = std::str::from_utf8(&joined) {
        let trimmed = text.trim();
        if trimmed.starts_with('[') {
            let parsed: Vec<String> = serde_json::from_str(trimmed).ok()?;
            return validate_osc_resume_argv(&parsed).then_some(OscResumeUpdate::Set(parsed));
        }
    }
    let mut argv = Vec::with_capacity(params.len());
    for part in params {
        let s = std::str::from_utf8(part).ok()?;
        argv.push(s.to_owned());
    }
    validate_osc_resume_argv(&argv).then_some(OscResumeUpdate::Set(argv))
}

#[cfg(test)]
mod tests;
