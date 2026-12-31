//! 앱 설정(MK-070, MK-044): `settings.toml`(테마·UI 줌·알림·잠자기 방지)과 `keys.toml`(키 바인딩 재정의). 둘 다
//! 상태 디렉터리(`krill_proto::daemon::state_dir`)에 있고, 1초마다 수정 시각을 보고 바뀌면 재시작 없이 다시 적용한다.
//! 파일이 틀리면 직전 설정을 유지하고 오류를 설정 창에 보인다. 설정 창(⌘,)은 주요 항목을 고치고 파일 편집은 시스템 편집기에 맡긴다.
//!
//! 라이트/다크는 터미널 팔레트도 바꾸며 셸이 krilld에 전달한다(OWE-590). 줌은 rem 기반 UI 크기에 적용한다.

// Automations design reference: Orca (MIT, Copyright (c) 2026 Lovecast Inc.).
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use gpui::{
    App, AppContext as _, Bounds, Context, Global, KeyBinding, Keystroke, Render, SharedString,
    Subscription, Window, WindowBackgroundAppearance, WindowBounds, WindowOptions, actions, div,
    prelude::*, px, size,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{Disableable as _, Sizable as _, ThemeMode};
use serde::{Deserialize, Serialize};

use crate::ui::{DarkUiTheme, LightUiTheme};

pub use crate::i18n::Language;

mod accounts_dashboard;
mod antigravity;
mod locale;
mod location;
mod machines;

const SETTINGS_FILE: &str = "settings.toml";
const KEYS_FILE: &str = "keys.toml";
/// gpui 창의 기본 rem 크기. 줌 1.0일 때 값.
const BASE_REM: f32 = 16.;
const ZOOM_STEP: f32 = 0.1;
const ZOOM_MIN: f32 = 0.5;
const ZOOM_MAX: f32 = 2.0;
const POLL: Duration = Duration::from_secs(1);

/// 사용자에게 보이는 ko/en 문자열 키(MK-094).
use crate::i18n::catalog::settings as text;

actions!(
    settings,
    [
        OpenSettings,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        FocusSearch,
        ToggleMobileButton,
        CloseSettingsWindow
    ]
);

/// UI 언어 선택. 기본값은 `System`이며 OS 기본 언어를 따른다.
/// 첫 실행에서 무관한 설정을 바꿔도 사용자가 직접 고르지 않은 언어가 파일에 고정되지 않는다.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LanguageChoice {
    #[default]
    System,
    Ko,
    En,
}

impl LanguageChoice {
    #[must_use]
    pub const fn resolve(self, system: Language) -> Language {
        match self {
            Self::System => system,
            Self::Ko => Language::Ko,
            Self::En => Language::En,
        }
    }

    #[must_use]
    pub fn parse_tag(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("system")
            || trimmed.eq_ignore_ascii_case("auto")
        {
            return Self::System;
        }
        let primary = trimmed
            .split(['-', '_', '.', '@'])
            .next()
            .unwrap_or_default();
        if primary.eq_ignore_ascii_case("ko") {
            Self::Ko
        } else if primary.eq_ignore_ascii_case("en") {
            Self::En
        } else {
            tracing::warn!(
                language = trimmed,
                "unsupported language in settings.toml; falling back to system"
            );
            Self::System
        }
    }
}

impl From<Language> for LanguageChoice {
    fn from(language: Language) -> Self {
        match language {
            Language::Ko => Self::Ko,
            Language::En => Self::En,
        }
    }
}

impl PartialEq<Language> for LanguageChoice {
    fn eq(&self, other: &Language) -> bool {
        matches!(
            (self, other),
            (Self::Ko, Language::Ko) | (Self::En, Language::En)
        )
    }
}

impl Serialize for LanguageChoice {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(match self {
            Self::System => "system",
            Self::Ko => "ko",
            Self::En => "en",
        })
    }
}

impl<'de> Deserialize<'de> for LanguageChoice {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Ok(Self::parse_tag(&raw))
    }
}

/// 창 표면 스타일 선택. macOS 기본값은 `Glass`(글래스), 그 외 플랫폼 기본값은 `Classic`(단색)이다.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WindowStyle {
    Glass,
    Classic,
}

impl Default for WindowStyle {
    fn default() -> Self {
        default_window_style()
    }
}

/// 테마 선택. 기본값은 `Dark`이며, `System`은 적용 시점의 OS 모양을 따른다.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeChoice {
    System,
    Light,
    #[default]
    Dark,
}

/// 잠자기 방지 모드(MK-044, `IOPMAssertion` On/Agent/Off).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeepAwake {
    /// 앱이 켜져 있는 동안 항상 유휴 잠자기 방지.
    On,
    /// `working` 상태인 세션이 하나라도 있을 때만 유휴 잠자기 방지.
    Agent,
    /// 잠자기 방지를 쓰지 않음(기본값).
    #[default]
    Off,
}

/// 기본 계정을 바꿀 때 실행 중 세션을 어떻게 할지. `Ask`는 매번 고르게 한다.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunningSessionSwitchPolicy {
    #[default]
    Ask,
    /// 옮길 수 있는 세션을 새 계정으로 다시 시작한다.
    Restart,
    /// 실행 중 세션은 그대로 두고 기본 계정만 바꾼다.
    Keep,
}

/// 원격 터미널 예측 로컬 에코 모드(기본값 `Off`, 옵트인).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemotePredictiveEcho {
    #[default]
    Off,
    Auto,
    Always,
}

impl RemotePredictiveEcho {
    #[must_use]
    pub const fn to_mode(self) -> krill_term::predict::PredictMode {
        match self {
            Self::Off => krill_term::predict::PredictMode::Off,
            Self::Auto => krill_term::predict::PredictMode::Auto,
            Self::Always => krill_term::predict::PredictMode::Always,
        }
    }
}

/// 원격 예측 로컬 에코의 미확정 글자 표시 스타일.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemotePredictiveEchoStyle {
    #[default]
    Underline,
    Dim,
    None,
}

impl RemotePredictiveEchoStyle {
    #[must_use]
    pub const fn to_style(self) -> krill_term::predict::PredictStyle {
        match self {
            Self::Underline => krill_term::predict::PredictStyle::Underline,
            Self::Dim => krill_term::predict::PredictStyle::Dim,
            Self::None => krill_term::predict::PredictStyle::None,
        }
    }
}

/// `settings.toml`. 빠진 키는 기본값.
#[expect(
    clippy::struct_excessive_bools,
    reason = "settings.toml 플랫 스키마의 독립 토글 필드들"
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: ThemeChoice,
    /// 다크 모드에서 쓸 앱 색 조합.
    pub ui_theme_dark: crate::ui::DarkUiTheme,
    /// 라이트 모드에서 쓸 앱 색 조합.
    pub ui_theme_light: crate::ui::LightUiTheme,
    /// Saved choices win; `system` (or an absent key) follows the OS preferred language (ko, otherwise en).
    pub language: LanguageChoice,
    /// 한국어 설정 시 영어로 출력되는 에이전트 생각 과정을 실시간 한국어로 번역할지(기본 true, Item #59).
    #[serde(default = "default_true")]
    pub translate_thinking: bool,
    /// UI 배율(1.0 = 100%). 적용할 때 `ZOOM_MIN..=ZOOM_MAX`로 자른다.
    /// 레거시 `zoom` 키는 첫 로드 시 `terminal_font_size`로 이관하고 `ui_zoom = 1.0`으로 초기화한다(OWE-843).
    #[serde(rename = "ui_zoom")]
    pub zoom: f32,
    /// 에이전트 입력 대기·완료 알림과 Dock 배지 켜기/끄기(MK-044).
    pub notifications: bool,
    /// 잠자기 방지 모드(MK-044: `on` / `agent` / `off`).
    #[serde(alias = "awake")]
    pub keep_awake: KeepAwake,
    /// 하단 상태바 사용량에서 숨길 프로바이더 목록(기본 빈 목록 = 모두 표시).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_status_providers: Vec<String>,
    /// Copy Context의 최근 출력 행 수(1..=1000으로 제한).
    pub copy_context_lines: u16,
    /// 저장 명령·프롬프트(MK-092). 클릭하면 실행 키 없이 붙여넣는다.
    pub quick_commands: Vec<crate::commands::QuickCommand>,
    /// 터미널 글꼴 크기(10..=24pt, 기본 14).
    #[serde(default = "default_terminal_font_size")]
    pub terminal_font_size: u8,
    /// 코드 에디터 글꼴 크기(8..=32pt, 기본 12, OWE-843).
    #[serde(default = "default_editor_font_size")]
    pub editor_font_size: u8,
    /// 터미널 배경 불투명도(50..=100%, 기본 100).
    #[serde(default = "default_terminal_opacity_pct")]
    pub terminal_opacity_pct: u8,
    /// 터미널 글꼴 패밀리(기본 Menlo, OWE-658). 고정폭으로 해석되지 않으면 Menlo로
    /// 폴백한다(OWE-899: SF Mono처럼 비례 대체로 떨어지는 지정값이 셀을 어긋나게 했다).
    #[serde(default = "default_terminal_font_family")]
    pub terminal_font_family: String,
    /// 터미널 기본 글자 굵기(100..=900, 기본 400).
    #[serde(default = "default_terminal_font_weight")]
    pub terminal_font_weight: u16,
    /// 터미널 굵은 글씨 굵기(100..=900, 기본 700).
    #[serde(default = "default_terminal_font_weight_bold")]
    pub terminal_font_weight_bold: u16,
    /// 터미널 줄 높이 배율(0.8..=2.0, 기본 1.0). 글자 메트릭 기준 행 높이에 곱한다.
    #[serde(default = "default_terminal_line_height")]
    pub terminal_line_height: f32,
    /// 터미널 셀 가로 폭 배율(0.8..=2.0, 기본 1.0). 글리프는 셀 가운데에 정렬한다.
    #[serde(default = "default_terminal_cell_width")]
    pub terminal_cell_width: f32,
    /// 터미널 휠·트랙패드 스크롤 속도 배율(0.25..=5.0, 기본 1.0).
    #[serde(default = "default_terminal_scroll_speed")]
    pub terminal_scroll_speed: f32,
    /// 프로그래밍 합자 켜기/끄기(기본 false). 커서·선택 경계에서는 자동으로 분리한다.
    #[serde(default)]
    pub terminal_font_ligatures: bool,
    /// 창 표면 스타일(macOS `glass` 기본 / 그 외 `classic` 단색).
    #[serde(default = "default_window_style")]
    pub window_style: WindowStyle,
    /// 창 배경 흐림(macOS vibrancy / Windows blur). macOS에서는 프로 스튜디오 스모크 글라스 기본값으로 켠다.
    #[serde(default = "default_window_blur")]
    pub window_blur: bool,
    /// 다중 분할 탭에서 비활성 칸을 터미널 배경색으로 덮는 불투명도(0.0..=0.8, 기본 0.0).
    #[serde(default = "default_unfocused_pane_veil")]
    pub unfocused_pane_veil: f32,
    /// 프로그램이 커서 모양을 지정하지 않았을 때의 기본 커서(기본 블록, OWE-658).
    #[serde(default)]
    pub terminal_cursor_shape: TerminalCursorShape,
    /// 기본 커서 깜박임(기본 켬). 프로그램이 지정하지 않았을 때만 쓴다.
    #[serde(default = "default_true")]
    pub terminal_cursor_blink: bool,
    /// Option+글자 키를 ESC+글자(Meta)로 보낸다(기본 끔, OWE-658).
    #[serde(default)]
    pub option_as_meta: bool,
    /// 미국식 키보드 레이아웃에서 Option을 Meta로 자동 설정한다. 기존 명시값은 수동으로 이관한다.
    #[serde(default = "default_true")]
    pub option_as_meta_auto: bool,
    /// 마우스로 선택을 마치면 바로 클립보드에 복사한다(기본 끔, OWE-658).
    #[serde(default)]
    pub copy_on_select: bool,
    /// 알림 사운드 켜기/끄기(기본 true).
    #[serde(default = "default_true")]
    pub notification_sound: bool,
    /// 입력·승인 대기 알림(기본 켬, OWE-659). 마스터 `notifications`가 꺼지면 함께 꺼진다.
    #[serde(default = "default_true")]
    pub notify_on_input: bool,
    /// 작업 완료 알림(기본 켬, OWE-659).
    #[serde(default = "default_true")]
    pub notify_on_done: bool,
    /// 터미널 벨 알림(기본 끔).
    #[serde(default)]
    pub notify_on_bell: bool,
    /// 기본 에이전트 ID(기본 `"claude"`).
    #[serde(default = "default_agent_id")]
    pub default_agent: String,
    /// 세션 칸의 기본 보기 모드(기본 `Terminal`).
    #[serde(default)]
    pub default_view_mode: DefaultViewMode,
    /// 새 에이전트 세션 YOLO 권한 우회 모드(기본 true).
    #[serde(default = "default_true")]
    pub yolo_mode: bool,
    /// 설치된 에이전트의 상태 감지 훅을 앱 시작 때 자동 설치(기본 켬). 끄면 Krill이 설치한 훅을 되돌린다.
    #[serde(default = "default_true")]
    pub agent_status_hooks: bool,
    /// 히스토리 세그먼트 기록 일시중지(기본 false).
    #[serde(default)]
    pub recording_paused: bool,
    /// 보안 키보드 입력(Secure Keyboard Entry, 기본 false).
    #[serde(default)]
    pub secure_keyboard_entry: bool,
    /// 새 버전 스테이징 완료 시 자동으로 앱을 재시작해 적용(기본 false, MK-156).
    #[serde(default)]
    pub auto_restart_update: bool,
    /// 첫 프롬프트 기반 브랜치·세션 이름 자동 변경 켜기/끄기(기본 true, OWE-737).
    #[serde(default = "default_true")]
    pub auto_rename_branch_from_work: bool,
    /// 실행 중인 탭·칸을 닫기 전에 확인할지(기본 true, OWE-872).
    /// '다시 묻지 않기'를 고르면 false로 저장된다.
    #[serde(default = "default_true")]
    pub confirm_running_close: bool,
    /// 워크스페이스 신뢰 프리셋 자동 등록 켜기/끄기(기본 true, OWE-737).
    #[serde(default = "default_true")]
    pub workspace_trust_preset_enabled: bool,
    /// 다크 모드 터미널 색상 테마 이름 또는 `custom:<id>`(기본 `"Tokyo Night"`, OWE-956).
    #[serde(default = "default_terminal_theme_dark")]
    pub terminal_theme_dark: String,
    /// 라이트 모드 터미널 색상 테마 이름 또는 `custom:<id>`(기본 `"Krill Paper"`, OWE-956).
    #[serde(default = "default_terminal_theme_light")]
    pub terminal_theme_light: String,
    /// 라이트 모드에서 별도 터미널 테마를 쓸지(기본 true, Orca `terminalUseSeparateLightTheme`, OWE-956).
    /// false면 라이트 모드에서도 다크 모드 테마를 쓴다.
    #[serde(default = "default_true")]
    pub terminal_use_separate_light_theme: bool,
    /// 사이드바 자동화 진입점 표시. 명령 팔레트의 '자동화 열기'가 다시 켠다.
    #[serde(default = "default_true")]
    pub show_automations_button: bool,
    /// 사이드바 'Krill 모바일' 진입점 표시(Orca `showMobileButton`).
    #[serde(default = "default_true")]
    pub show_mobile_button: bool,
    /// 기본 계정 전환 시 실행 중 세션 처리(기본 `ask`).
    #[serde(default)]
    pub running_session_switch_policy: RunningSessionSwitchPolicy,
    /// 채팅 한도 배너: 리셋 시각이 보이면 그 뒤에 이어서 진행하라는 프롬프트를 자동 전송(기본 켬, Orca #47221).
    #[serde(default = "default_true")]
    pub chat_auto_continue_after_rate_limit: bool,
    /// 채팅 턴 하단에 수정 파일·증감 줄 수 요약 카드를 표시할지(기본 켬).
    #[serde(default = "default_true")]
    pub native_chat_turn_diff_summary: bool,
    /// 완료된 최신 어시스턴트 응답 아래에 후속 프롬프트 제안 칩을 표시할지(기본 켬).
    #[serde(default = "default_true")]
    pub native_chat_prompt_suggestions: bool,
    /// 채팅 마크다운의 차트·다이어그램·시각 코드 블록을 인라인 시각 카드로 렌더링할지(기본 켬).
    #[serde(default = "default_true")]
    pub native_chat_inline_visuals: bool,
    /// 재부팅이나 데몬 크래시로 터미널 워커가 끊어졌을 때 저장된 대화를 자동 재개할지(기본 끔, Orca #46643).
    #[serde(default)]
    pub resume_work_on_restart: bool,
    /// 사이드바 봇 섹션 "봇 옵션"의 정렬(Orca `botSidebarView.sortBy`).
    pub bot_sidebar_sort: krill_ui::bot_types::BotSidebarSort,
    /// 일시정지한 봇 숨기기(Orca `hidePausedBots`).
    pub bot_sidebar_hide_paused: bool,
    /// 하는 일이 없는 봇 워커 줄 숨기기(Orca `hideSleepingWorkers`).
    pub bot_sidebar_hide_sleeping_workers: bool,
    /// 사이드바 봇 섹션에 표시할 봇 필터(`<host_key>:<bot_id>`). 비어 있으면 전체 표시.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub bot_sidebar_selected_bots: std::collections::BTreeSet<String>,
    /// 사이드바 봇 섹션에서 접힌 폴더 키(`<host_key>:<folder_id>`).
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub bot_sidebar_collapsed_folders: std::collections::BTreeSet<String>,
    /// 봇 워커가 만든 워크스페이스를 프로젝트에서 숨기고 봇 아래에만 둔다(Orca `hideBotCreatedWorkspaces`, 기본 켬).
    pub hide_bot_workspaces: bool,
    /// Whether the project list scrolls to a session when it gets focus.
    pub sidebar_follow_session: bool,
    /// 봇 작업 중 추가 메시지를 대기열에 넣을지(Orca `botFollowUps === 'queue'`, 기본 거짓 = 즉시 반영/steer).
    #[serde(default, alias = "botQueueFollowUps")]
    pub bot_queue_follow_ups: bool,
    /// 새 봇 만들기 상단의 외부 봇 가져오기 안내 배너를 다시 보지 않음(기본 거짓).
    #[serde(default)]
    pub bot_import_nudge_dismissed: bool,
    /// 아바타 생성에 마지막으로 고른 로컬 에이전트(`codex`, `grok`, `agy`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_generation_agent: Option<String>,
    /// 중첩 워커 최대 깊이(Orca `nestedWorkerMaxDepth`, 기본 4).
    #[serde(
        default = "default_nested_worker_max_depth",
        alias = "nestedWorkerMaxDepth"
    )]
    pub nested_worker_max_depth: u32,
    /// 완료된 오케스트레이션 워커 세션 자동 해제(Orca `orchestrationWorkerAutoReleaseEnabled`, 기본 true).
    #[serde(
        default = "default_true",
        alias = "orchestrationWorkerAutoReleaseEnabled"
    )]
    pub orchestration_worker_auto_release_enabled: bool,
    /// 채팅 입력창에 프롬프트 캐시 만료 카운트다운 표시(기본 false, Orca parity).
    #[serde(default)]
    pub prompt_cache_timer_enabled: bool,
    /// 프롬프트 캐시 TTL(밀리초, 기본 `300_000` = 5분, Orca parity).
    #[serde(default = "default_prompt_cache_ttl_ms")]
    pub prompt_cache_ttl_ms: u64,
    /// 원격 예측 로컬 에코 모드(`off` | `auto` | `always`, 기본 `off`).
    #[serde(default)]
    pub remote_predictive_echo: RemotePredictiveEcho,
    /// 원격 예측 로컬 에코 표시 스타일(`underline` | `dim` | `none`, 기본 `underline`).
    #[serde(default)]
    pub remote_predictive_echo_style: RemotePredictiveEchoStyle,
    /// 커뮤니티 플러그인 다크 앱 테마 선택값(`plugin:<publisher>.<id>:<theme_id>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_ui_theme_dark: Option<String>,
    /// 커뮤니티 플러그인 라이트 앱 테마 선택값(`plugin:<publisher>.<id>:<theme_id>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_ui_theme_light: Option<String>,
    /// 커뮤니티 플러그인 번역 팩 선택값(`<publisher>.<id>:<locale>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_language_pack: Option<String>,
    /// 워크스페이스 자동 정리 정책(Orca `workspaceCleanupPolicy`, 기본 모든 규칙 꺼짐).
    /// TOML 테이블은 스칼라 키 뒤에 와야 하므로 구조체 끝부분에 둔다.
    #[serde(default, alias = "workspaceCleanupPolicy")]
    pub workspace_cleanup_policy: krill_proto::workspace_cleanup::WorkspaceCleanupPolicy,
    /// 가져온 사용자 터미널 테마(Ghostty·Warp, OWE-956).
    /// TOML 테이블 배열(`[[terminal_custom_themes]]`)은 스칼라 키 뒤에 와야 하므로 구조체 맨 끝에 둔다.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub terminal_custom_themes: Vec<crate::ui::CustomTerminalTheme>,
}

pub const DEFAULT_PROMPT_CACHE_TTL_MS: u64 = 300_000;

const fn default_prompt_cache_ttl_ms() -> u64 {
    DEFAULT_PROMPT_CACHE_TTL_MS
}

pub const DEFAULT_TERMINAL_FONT_SIZE: u8 = 14;
pub const TERMINAL_FONT_SIZE_MIN: u8 = 10;
pub const TERMINAL_FONT_SIZE_MAX: u8 = 24;

pub const DEFAULT_EDITOR_FONT_SIZE: u8 = 12;
pub const EDITOR_FONT_SIZE_MIN: u8 = 8;
pub const EDITOR_FONT_SIZE_MAX: u8 = 32;

pub const DEFAULT_TERMINAL_FONT_WEIGHT: u16 = 400;
pub const DEFAULT_TERMINAL_FONT_WEIGHT_BOLD: u16 = 700;
pub const TERMINAL_FONT_WEIGHT_MIN: u16 = 100;
pub const TERMINAL_FONT_WEIGHT_MAX: u16 = 900;
const TERMINAL_FONT_WEIGHT_STEP: i16 = 100;

pub const DEFAULT_TERMINAL_LINE_HEIGHT: f32 = 1.0;
pub const TERMINAL_LINE_HEIGHT_MIN: f32 = 0.8;
pub const TERMINAL_LINE_HEIGHT_MAX: f32 = 2.0;
const TERMINAL_LINE_HEIGHT_STEP: f32 = 0.05;

pub const DEFAULT_TERMINAL_CELL_WIDTH: f32 = 1.0;
pub const TERMINAL_CELL_WIDTH_MIN: f32 = 0.8;
pub const TERMINAL_CELL_WIDTH_MAX: f32 = 2.0;
const TERMINAL_CELL_WIDTH_STEP: f32 = 0.05;

pub const DEFAULT_TERMINAL_SCROLL_SPEED: f32 = 1.0;
pub const TERMINAL_SCROLL_SPEED_MIN: f32 = 0.25;
pub const TERMINAL_SCROLL_SPEED_MAX: f32 = 5.0;
const TERMINAL_SCROLL_SPEED_STEP: f32 = 0.25;

pub const DEFAULT_UNFOCUSED_PANE_VEIL: f32 = 0.0;
pub const UNFOCUSED_PANE_VEIL_MIN: f32 = 0.0;
pub const UNFOCUSED_PANE_VEIL_MAX: f32 = 0.8;
const UNFOCUSED_PANE_VEIL_STEP: f32 = 0.05;

const fn default_terminal_font_size() -> u8 {
    DEFAULT_TERMINAL_FONT_SIZE
}

const fn default_editor_font_size() -> u8 {
    DEFAULT_EDITOR_FONT_SIZE
}

const fn default_terminal_opacity_pct() -> u8 {
    100
}

const fn default_terminal_font_weight() -> u16 {
    DEFAULT_TERMINAL_FONT_WEIGHT
}

const fn default_terminal_font_weight_bold() -> u16 {
    DEFAULT_TERMINAL_FONT_WEIGHT_BOLD
}

const fn default_terminal_line_height() -> f32 {
    DEFAULT_TERMINAL_LINE_HEIGHT
}

const fn default_terminal_cell_width() -> f32 {
    DEFAULT_TERMINAL_CELL_WIDTH
}

const fn default_terminal_scroll_speed() -> f32 {
    DEFAULT_TERMINAL_SCROLL_SPEED
}

#[must_use]
pub const fn default_window_style() -> WindowStyle {
    if cfg!(target_os = "macos") {
        WindowStyle::Glass
    } else {
        WindowStyle::Classic
    }
}

const fn default_window_blur() -> bool {
    cfg!(target_os = "macos")
}

const fn default_unfocused_pane_veil() -> f32 {
    DEFAULT_UNFOCUSED_PANE_VEIL
}

fn clamp_finite(value: f32, default: f32, min: f32, max: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        default
    }
}

fn step_f32(current: f32, dir: i8, step: f32, min: f32, max: f32) -> f32 {
    let next = current + f32::from(dir) * step;
    ((next * 100.0).round() / 100.0).clamp(min, max)
}

const fn default_true() -> bool {
    true
}

const fn default_nested_worker_max_depth() -> u32 {
    krill_proto::orchestration::NESTED_WORKER_MAX_DEPTH_DEFAULT
}

fn default_terminal_font_family() -> String {
    crate::ui::FONT_MONO.to_owned()
}

fn default_terminal_theme_dark() -> String {
    crate::ui::DarkUiTheme::default()
        .terminal_theme_name()
        .to_owned()
}

fn default_terminal_theme_light() -> String {
    crate::ui::LightUiTheme::default()
        .terminal_theme_name()
        .to_owned()
}

/// 기본 터미널 커서 모양(OWE-658). `krill_proto::screen::CursorShape`는 와이어 타입이라 설정용 이름을 따로 둔다.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalCursorShape {
    #[default]
    Block,
    Bar,
    Underline,
}

impl TerminalCursorShape {
    pub fn to_shape(self) -> krill_proto::screen::CursorShape {
        use krill_proto::screen::CursorShape;
        match self {
            Self::Block => CursorShape::Block,
            Self::Bar => CursorShape::Bar,
            Self::Underline => CursorShape::Underline,
        }
    }
}

/// 세션 칸의 기본 보기 모드(`terminal` / `chat`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DefaultViewMode {
    #[default]
    Terminal,
    Chat,
}

fn default_agent_id() -> String {
    "claude".to_owned()
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::Dark,
            ui_theme_dark: crate::ui::DarkUiTheme::default(),
            ui_theme_light: crate::ui::LightUiTheme::default(),
            language: LanguageChoice::System,
            translate_thinking: true,
            zoom: 1.0,
            notifications: true,
            keep_awake: KeepAwake::Off,
            hidden_status_providers: Vec::new(),
            copy_context_lines: 100,
            quick_commands: Vec::new(),
            terminal_font_size: DEFAULT_TERMINAL_FONT_SIZE,
            editor_font_size: DEFAULT_EDITOR_FONT_SIZE,
            terminal_opacity_pct: 100,
            terminal_font_family: default_terminal_font_family(),
            terminal_font_weight: DEFAULT_TERMINAL_FONT_WEIGHT,
            terminal_font_weight_bold: DEFAULT_TERMINAL_FONT_WEIGHT_BOLD,
            terminal_line_height: DEFAULT_TERMINAL_LINE_HEIGHT,
            terminal_cell_width: DEFAULT_TERMINAL_CELL_WIDTH,
            terminal_scroll_speed: DEFAULT_TERMINAL_SCROLL_SPEED,
            terminal_font_ligatures: false,
            window_style: default_window_style(),
            window_blur: default_window_blur(),
            unfocused_pane_veil: DEFAULT_UNFOCUSED_PANE_VEIL,
            terminal_cursor_shape: TerminalCursorShape::Block,
            terminal_cursor_blink: true,
            option_as_meta: false,
            option_as_meta_auto: true,
            copy_on_select: false,
            notification_sound: true,
            notify_on_input: true,
            notify_on_done: true,
            notify_on_bell: false,
            default_agent: "claude".to_owned(),
            default_view_mode: DefaultViewMode::Terminal,
            yolo_mode: true,
            agent_status_hooks: true,
            recording_paused: false,
            secure_keyboard_entry: false,
            auto_restart_update: false,
            auto_rename_branch_from_work: true,
            confirm_running_close: true,
            workspace_trust_preset_enabled: true,
            terminal_theme_dark: default_terminal_theme_dark(),
            terminal_theme_light: default_terminal_theme_light(),
            terminal_use_separate_light_theme: true,
            show_automations_button: true,
            show_mobile_button: true,
            running_session_switch_policy: RunningSessionSwitchPolicy::Ask,
            chat_auto_continue_after_rate_limit: true,
            native_chat_turn_diff_summary: true,
            native_chat_prompt_suggestions: true,
            native_chat_inline_visuals: true,
            resume_work_on_restart: false,
            bot_sidebar_sort: krill_ui::bot_types::BotSidebarSort::Manual,
            bot_sidebar_hide_paused: false,
            bot_sidebar_hide_sleeping_workers: false,
            bot_sidebar_selected_bots: std::collections::BTreeSet::new(),
            bot_sidebar_collapsed_folders: std::collections::BTreeSet::new(),
            hide_bot_workspaces: true,
            sidebar_follow_session: true,
            bot_queue_follow_ups: false,
            bot_import_nudge_dismissed: false,
            avatar_generation_agent: None,
            nested_worker_max_depth: default_nested_worker_max_depth(),
            orchestration_worker_auto_release_enabled: true,
            prompt_cache_timer_enabled: false,
            prompt_cache_ttl_ms: DEFAULT_PROMPT_CACHE_TTL_MS,
            remote_predictive_echo: RemotePredictiveEcho::Off,
            remote_predictive_echo_style: RemotePredictiveEchoStyle::Underline,
            plugin_ui_theme_dark: None,
            plugin_ui_theme_light: None,
            plugin_language_pack: None,
            workspace_cleanup_policy:
                krill_proto::workspace_cleanup::WorkspaceCleanupPolicy::default(),
            terminal_custom_themes: Vec::new(),
        }
    }
}

fn has_legacy_zoom(s: &str) -> bool {
    toml::from_str::<toml::Table>(s)
        .is_ok_and(|t| !t.contains_key("ui_zoom") && t.contains_key("zoom"))
}

impl Settings {
    /// 다크 앱 테마를 바꾼다. 다크 터미널 테마가 이전 앱 테마의 짝이면 새 테마의 짝으로 함께 바꾼다.
    pub fn set_ui_theme_dark(&mut self, theme: crate::ui::DarkUiTheme) {
        let paired = self.ui_theme_dark.terminal_theme_name();
        if crate::ui::canonical_terminal_theme_name(&self.terminal_theme_dark) == paired {
            theme
                .terminal_theme_name()
                .clone_into(&mut self.terminal_theme_dark);
        }
        self.ui_theme_dark = theme;
        self.plugin_ui_theme_dark = None;
    }

    /// 라이트 앱 테마를 바꾼다. 라이트 터미널 테마가 이전 앱 테마의 짝이면 새 테마의 짝으로 함께 바꾼다.
    pub fn set_ui_theme_light(&mut self, theme: crate::ui::LightUiTheme) {
        let paired = self.ui_theme_light.terminal_theme_name();
        if crate::ui::canonical_terminal_theme_name(&self.terminal_theme_light) == paired {
            theme
                .terminal_theme_name()
                .clone_into(&mut self.terminal_theme_light);
        }
        self.ui_theme_light = theme;
        self.plugin_ui_theme_light = None;
    }

    /// 커뮤니티 플러그인 다크 앱 테마를 선택하거나 해제한다.
    pub fn set_plugin_ui_theme_dark(&mut self, selection: Option<String>) {
        self.plugin_ui_theme_dark = selection;
    }

    /// 커뮤니티 플러그인 라이트 앱 테마를 선택하거나 해제한다.
    pub fn set_plugin_ui_theme_light(&mut self, selection: Option<String>) {
        self.plugin_ui_theme_light = selection;
    }

    /// 모드에 적용되는 터미널 테마 선택값.
    #[must_use]
    pub fn terminal_selection(&self, mode: ThemeMode) -> &str {
        if mode == ThemeMode::Light && self.terminal_use_separate_light_theme {
            &self.terminal_theme_light
        } else {
            &self.terminal_theme_dark
        }
    }

    /// 모드에 적용되는 터미널 테마가 앱 테마의 짝이 아니면 그 표시 이름을 돌려준다.
    #[must_use]
    pub fn unpaired_terminal_theme(&self, mode: ThemeMode) -> Option<&str> {
        let paired = match mode {
            ThemeMode::Dark => self.ui_theme_dark.terminal_theme_name(),
            ThemeMode::Light => self.ui_theme_light.terminal_theme_name(),
        };
        let name = crate::ui::canonical_terminal_theme_name(self.terminal_selection(mode));
        (name != paired).then(|| {
            name.strip_prefix(crate::ui::terminal_themes::CUSTOM_TERMINAL_THEME_PREFIX)
                .and_then(|id| {
                    self.terminal_custom_themes
                        .iter()
                        .find(|theme| theme.id.eq_ignore_ascii_case(id.trim()))
                })
                .map_or(name, |theme| theme.name.as_str())
        })
    }

    /// 모드의 터미널 테마를 가져온 테마 같은 임의 선택값으로 바꾼다.
    pub fn select_terminal_theme(&mut self, mode: ThemeMode, selection: String) {
        match mode {
            ThemeMode::Dark => self.terminal_theme_dark = selection,
            ThemeMode::Light => {
                self.terminal_use_separate_light_theme = true;
                self.terminal_theme_light = selection;
            }
        }
    }

    /// 모드의 터미널 테마를 앱 테마의 짝으로 되돌린다.
    pub fn match_terminal_theme(&mut self, mode: ThemeMode) {
        match mode {
            ThemeMode::Dark => self
                .ui_theme_dark
                .terminal_theme_name()
                .clone_into(&mut self.terminal_theme_dark),
            ThemeMode::Light => {
                self.terminal_use_separate_light_theme = true;
                self.ui_theme_light
                    .terminal_theme_name()
                    .clone_into(&mut self.terminal_theme_light);
            }
        }
    }

    #[must_use]
    pub fn resolved_language(&self) -> Language {
        self.language.resolve(locale::system_language())
    }

    #[must_use]
    pub const fn resolved_language_with(&self, system: Language) -> Language {
        self.language.resolve(system)
    }

    /// Effective UI language (`"ko"` / `"en"`) and thinking-translation preference for daemon sync.
    #[must_use]
    pub fn effective_ui_prefs(&self) -> krill_proto::control::UiPrefs {
        self.effective_ui_prefs_with(locale::system_language())
    }

    /// Deterministic variant of [`Self::effective_ui_prefs`] for a caller-provided system language.
    #[must_use]
    pub fn effective_ui_prefs_with(&self, system: Language) -> krill_proto::control::UiPrefs {
        let language = match self.resolved_language_with(system) {
            Language::Ko => "ko",
            Language::En => "en",
        };
        krill_proto::control::UiPrefs {
            language: language.to_owned(),
            translate_thinking: self.translate_thinking,
        }
    }

    pub fn parse(s: &str) -> Result<Self, toml::de::Error> {
        Self::parse_with_language(s, locale::system_language())
    }

    /// Parse `settings.toml`; `default_language` is kept for callers that resolve `System`
    /// deterministically via [`Self::resolved_language_with`].
    fn parse_with_language(s: &str, _default_language: Language) -> Result<Self, toml::de::Error> {
        let mut parsed: Self = toml::from_str(s)?;
        parsed.terminal_font_size = parsed
            .terminal_font_size
            .clamp(TERMINAL_FONT_SIZE_MIN, TERMINAL_FONT_SIZE_MAX);
        parsed.editor_font_size = parsed
            .editor_font_size
            .clamp(EDITOR_FONT_SIZE_MIN, EDITOR_FONT_SIZE_MAX);
        parsed.terminal_opacity_pct = parsed.terminal_opacity_pct.clamp(50, 100);
        parsed.terminal_font_weight = parsed.terminal_font_weight();
        parsed.terminal_font_weight_bold = parsed.terminal_font_weight_bold();
        parsed.terminal_line_height = parsed.terminal_line_height();
        parsed.terminal_cell_width = parsed.terminal_cell_width();
        parsed.terminal_scroll_speed = parsed.terminal_scroll_speed();
        parsed.unfocused_pane_veil = parsed.unfocused_pane_veil();
        if parsed.terminal_theme_dark.trim().is_empty() {
            parsed.terminal_theme_dark = default_terminal_theme_dark();
        }
        if parsed.terminal_theme_light.trim().is_empty() {
            parsed.terminal_theme_light = default_terminal_theme_light();
        }
        let mut hidden_providers = Vec::new();
        for raw in &parsed.hidden_status_providers {
            if let Some(p) = krill_proto::usage::ProviderKind::parse(raw) {
                let key = p.as_str();
                if !key.is_empty() && !hidden_providers.iter().any(|k| k == key) {
                    hidden_providers.push(key.to_owned());
                }
            }
        }
        parsed.hidden_status_providers = hidden_providers;
        let table: toml::Table = toml::from_str(s)?;
        if !table.contains_key("terminal_theme_dark") {
            parsed
                .ui_theme_dark
                .terminal_theme_name()
                .clone_into(&mut parsed.terminal_theme_dark);
        }
        if !table.contains_key("terminal_theme_light") {
            parsed
                .ui_theme_light
                .terminal_theme_name()
                .clone_into(&mut parsed.terminal_theme_light);
        }
        if !table.contains_key("language") {
            parsed.language = LanguageChoice::System;
        }
        if table.contains_key("option_as_meta") && !table.contains_key("option_as_meta_auto") {
            parsed.option_as_meta_auto = false;
        }
        if !table.contains_key("ui_zoom")
            && let Some(val) = table.get("zoom")
        {
            #[expect(
                clippy::cast_precision_loss,
                reason = "TOML 정수 배율은 소수 범위(0.5..=2.0)로 자르므로 정밀도 손실 무관"
            )]
            let raw = val
                .as_float()
                .or_else(|| val.as_integer().map(|n| n as f64))
                .ok_or_else(|| <toml::de::Error as serde::de::Error>::custom("invalid zoom"))?;
            #[expect(
                clippy::cast_possible_truncation,
                reason = "ZOOM_MIN..=ZOOM_MAX(0.5..=2.0)로 자르므로 f32 범위 내"
            )]
            let z = (raw as f32).clamp(ZOOM_MIN, ZOOM_MAX);
            if z.is_finite() && (z - 1.0).abs() > f32::EPSILON {
                // 옛 zoom의 기준은 13pt다. 기본값 변경으로 기존 사용자 크기를 다시 바꾸지 않는다.
                let legacy_font = if table.contains_key("terminal_font_size") {
                    parsed.terminal_font_size
                } else {
                    13
                };
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "10..=24 * 0.5..=2.0 반올림은 양수 u8 범위 내"
                )]
                let migrated = (f32::from(legacy_font) * z).round() as u8;
                parsed.terminal_font_size =
                    migrated.clamp(TERMINAL_FONT_SIZE_MIN, TERMINAL_FONT_SIZE_MAX);
            }
            parsed.zoom = 1.0;
        }
        Ok(parsed)
    }

    pub fn to_toml(&self) -> String {
        toml::to_string(self).unwrap_or_default()
    }

    /// 자른 줌 값. `NaN`이면 1.0.
    pub fn zoom(&self) -> f32 {
        if self.zoom.is_nan() {
            1.0
        } else {
            self.zoom.clamp(ZOOM_MIN, ZOOM_MAX)
        }
    }

    /// 한 단계 키우거나(`+1`) 줄인(`-1`) 줌. 0.1 단위로 반올림해 부동소수 누적을 막는다.
    pub fn zoom_step(&self, dir: i8) -> f32 {
        let z = self.zoom() + f32::from(dir) * ZOOM_STEP;
        ((z * 10.).round() / 10.).clamp(ZOOM_MIN, ZOOM_MAX)
    }

    /// 자른 터미널 글꼴 크기(`10..=24`).
    pub fn terminal_font_size(&self) -> u8 {
        self.terminal_font_size
            .clamp(TERMINAL_FONT_SIZE_MIN, TERMINAL_FONT_SIZE_MAX)
    }

    /// 한 단계 키우거나(`+1`) 줄인(`-1`) 터미널 글꼴 크기(`10..=24`).
    pub fn terminal_font_size_step(&self, dir: i8) -> u8 {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "10..=24 범위로 clamp된 i16을 u8로 변환"
        )]
        let next = (i16::from(self.terminal_font_size()) + i16::from(dir)).clamp(
            i16::from(TERMINAL_FONT_SIZE_MIN),
            i16::from(TERMINAL_FONT_SIZE_MAX),
        ) as u8;
        next
    }

    /// 자른 코드 에디터 글꼴 크기(`8..=32`).
    pub fn editor_font_size(&self) -> u8 {
        self.editor_font_size
            .clamp(EDITOR_FONT_SIZE_MIN, EDITOR_FONT_SIZE_MAX)
    }

    /// 한 단계 키우거나(`+1`) 줄인(`-1`) 코드 에디터 글꼴 크기(`8..=32`).
    pub fn editor_font_size_step(&self, dir: i8) -> u8 {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "8..=32 범위로 clamp된 i16을 u8로 변환"
        )]
        let next = (i16::from(self.editor_font_size()) + i16::from(dir)).clamp(
            i16::from(EDITOR_FONT_SIZE_MIN),
            i16::from(EDITOR_FONT_SIZE_MAX),
        ) as u8;
        next
    }

    /// 자른 터미널 배경 불투명도(`50..=100`).
    pub fn terminal_opacity_pct(&self) -> u8 {
        self.terminal_opacity_pct.clamp(50, 100)
    }

    /// 자른 터미널 기본 글자 굵기(`100..=900`).
    #[must_use]
    pub fn terminal_font_weight(&self) -> u16 {
        self.terminal_font_weight
            .clamp(TERMINAL_FONT_WEIGHT_MIN, TERMINAL_FONT_WEIGHT_MAX)
    }

    /// 한 단계 조절한 터미널 기본 글자 굵기(`100..=900`, 100 단위).
    #[must_use]
    pub fn terminal_font_weight_step(&self, dir: i8) -> u16 {
        let cur = i16::try_from(self.terminal_font_weight()).unwrap_or(400);
        let next = (cur + i16::from(dir) * TERMINAL_FONT_WEIGHT_STEP).clamp(
            i16::try_from(TERMINAL_FONT_WEIGHT_MIN).unwrap_or(100),
            i16::try_from(TERMINAL_FONT_WEIGHT_MAX).unwrap_or(900),
        );
        u16::try_from(next).unwrap_or(DEFAULT_TERMINAL_FONT_WEIGHT)
    }

    /// 자른 터미널 굵은 글씨 굵기(`100..=900`).
    #[must_use]
    pub fn terminal_font_weight_bold(&self) -> u16 {
        self.terminal_font_weight_bold
            .clamp(TERMINAL_FONT_WEIGHT_MIN, TERMINAL_FONT_WEIGHT_MAX)
    }

    /// 한 단계 조절한 터미널 굵은 글씨 굵기(`100..=900`, 100 단위).
    #[must_use]
    pub fn terminal_font_weight_bold_step(&self, dir: i8) -> u16 {
        let cur = i16::try_from(self.terminal_font_weight_bold()).unwrap_or(700);
        let next = (cur + i16::from(dir) * TERMINAL_FONT_WEIGHT_STEP).clamp(
            i16::try_from(TERMINAL_FONT_WEIGHT_MIN).unwrap_or(100),
            i16::try_from(TERMINAL_FONT_WEIGHT_MAX).unwrap_or(900),
        );
        u16::try_from(next).unwrap_or(DEFAULT_TERMINAL_FONT_WEIGHT_BOLD)
    }

    /// 자른 터미널 줄 높이 배율(`0.8..=2.0`). `NaN`·무한대는 `1.0`.
    #[must_use]
    pub fn terminal_line_height(&self) -> f32 {
        clamp_finite(
            self.terminal_line_height,
            DEFAULT_TERMINAL_LINE_HEIGHT,
            TERMINAL_LINE_HEIGHT_MIN,
            TERMINAL_LINE_HEIGHT_MAX,
        )
    }

    #[must_use]
    pub fn terminal_line_height_step(&self, dir: i8) -> f32 {
        step_f32(
            self.terminal_line_height(),
            dir,
            TERMINAL_LINE_HEIGHT_STEP,
            TERMINAL_LINE_HEIGHT_MIN,
            TERMINAL_LINE_HEIGHT_MAX,
        )
    }

    /// 자른 터미널 셀 폭 배율(`0.8..=2.0`). `NaN`·무한대는 `1.0`.
    #[must_use]
    pub fn terminal_cell_width(&self) -> f32 {
        clamp_finite(
            self.terminal_cell_width,
            DEFAULT_TERMINAL_CELL_WIDTH,
            TERMINAL_CELL_WIDTH_MIN,
            TERMINAL_CELL_WIDTH_MAX,
        )
    }

    #[must_use]
    pub fn terminal_cell_width_step(&self, dir: i8) -> f32 {
        step_f32(
            self.terminal_cell_width(),
            dir,
            TERMINAL_CELL_WIDTH_STEP,
            TERMINAL_CELL_WIDTH_MIN,
            TERMINAL_CELL_WIDTH_MAX,
        )
    }

    /// 자른 터미널 스크롤 속도 배율(`0.25..=5.0`). `NaN`·무한대는 `1.0`.
    #[must_use]
    pub fn terminal_scroll_speed(&self) -> f32 {
        clamp_finite(
            self.terminal_scroll_speed,
            DEFAULT_TERMINAL_SCROLL_SPEED,
            TERMINAL_SCROLL_SPEED_MIN,
            TERMINAL_SCROLL_SPEED_MAX,
        )
    }

    #[must_use]
    pub fn terminal_scroll_speed_step(&self, dir: i8) -> f32 {
        step_f32(
            self.terminal_scroll_speed(),
            dir,
            TERMINAL_SCROLL_SPEED_STEP,
            TERMINAL_SCROLL_SPEED_MIN,
            TERMINAL_SCROLL_SPEED_MAX,
        )
    }

    /// 자른 비활성 분할 칸 가림막 불투명도(`0.0..=0.8`). `NaN`·무한대는 `0.0`.
    #[must_use]
    pub fn unfocused_pane_veil(&self) -> f32 {
        clamp_finite(
            self.unfocused_pane_veil,
            DEFAULT_UNFOCUSED_PANE_VEIL,
            UNFOCUSED_PANE_VEIL_MIN,
            UNFOCUSED_PANE_VEIL_MAX,
        )
    }

    #[must_use]
    pub fn unfocused_pane_veil_step(&self, dir: i8) -> f32 {
        step_f32(
            self.unfocused_pane_veil(),
            dir,
            UNFOCUSED_PANE_VEIL_STEP,
            UNFOCUSED_PANE_VEIL_MIN,
            UNFOCUSED_PANE_VEIL_MAX,
        )
    }

    /// 해당 프로바이더를 하단 상태바에 표시할지 여부(기본 true).
    #[must_use]
    pub fn status_provider_visible(&self, provider: krill_proto::usage::ProviderKind) -> bool {
        !self
            .hidden_status_providers
            .iter()
            .any(|s| krill_proto::usage::ProviderKind::parse(s) == Some(provider))
    }

    /// 하단 상태바 프로바이더 표시 여부를 바꾼다.
    pub fn set_status_provider_visible(
        &mut self,
        provider: krill_proto::usage::ProviderKind,
        visible: bool,
    ) {
        self.hidden_status_providers
            .retain(|s| krill_proto::usage::ProviderKind::parse(s) != Some(provider));
        if !visible {
            let key = provider.as_str();
            if !key.is_empty() {
                self.hidden_status_providers.push(key.to_owned());
            }
        }
    }
}

/// `keys.toml`: 키 → 액션 이름. 빈 이름은 그 키의 기본 바인딩을 모두 끈다.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Keys {
    pub bindings: toml::Table,
    /// 액션 → 끈 기본 키들(OWE-863). 같은 키를 쓰는 다른 액션의 기본 바인딩은 그대로 둔다.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub disabled: std::collections::BTreeMap<String, Vec<String>>,
}

impl Keys {
    pub fn parse(s: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(s)
    }
}

/// 없앤 동작. `keys.toml`에 남아 있어도 파일 전체를 거부하지 않고 건너뛴다(2026-12-07 변경 사항 탭 제거).
const REMOVED_ACTIONS: &[&str] = &["shell::ToggleChanges"];

/// 기본 바인딩(`defaults`) 위에 `keys`를 얹은 최종 바인딩. 재정의는 같은 액션의 기본 바인딩과 같은 문맥에
/// 걸어(깊이가 같아야 나중 것이 이긴다) 기본 키를 대신한다. 빈 이름은 그 키의 기본 바인딩을 모두 빼고,
/// `[disabled]`는 그 액션의 기본 바인딩만 뺀다.
///
/// # Errors
/// 키 문법이나 액션 이름이 틀리면 첫 오류를 돌려준다(이때는 아무것도 적용하지 않는다).
pub fn bindings(
    defaults: Vec<KeyBinding>,
    keys: &Keys,
    cx: &App,
) -> Result<Vec<KeyBinding>, String> {
    // 문맥은 끄기 전 기본 바인딩에서 찾는다(키를 끄고 같은 액션을 다른 키로 옮기는 경우).
    let contexts: Vec<_> = defaults
        .iter()
        .map(|b| (b.action().name(), b.predicate()))
        .collect();
    let mut out = crate::plugins::plugin_key_bindings(cx);
    out.extend(defaults);
    let parse = |key: &str| {
        let typed = key
            .split_whitespace()
            .map(Keystroke::parse)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("{KEYS_FILE}: \"{key}\": {e}"))?;
        if typed.is_empty() {
            return Err(text::EMPTY_KEY.format(&[("file", KEYS_FILE)]));
        }
        Ok(typed)
    };
    for (name, disabled) in &keys.disabled {
        for key in disabled {
            let typed = parse(key)?;
            out.retain(|b| b.action().name() != name || b.match_keystrokes(&typed) != Some(false));
        }
    }
    let mut user = Vec::new();
    for (key, action) in &keys.bindings {
        let Some(name) = action.as_str() else {
            return Err(text::KEY_VALUE.format(&[("file", KEYS_FILE), ("key", key)]));
        };
        let typed = parse(key)?;
        if name.is_empty() {
            out.retain(|b| b.match_keystrokes(&typed) != Some(false));
            continue;
        }
        if REMOVED_ACTIONS.contains(&name) {
            continue;
        }
        let action = cx
            .build_action(name, None)
            .map_err(|e| format!("{KEYS_FILE}: \"{key}\" = \"{name}\": {e}"))?;
        let context = contexts
            .iter()
            .find(|(n, _)| *n == action.name())
            .and_then(|(_, p)| p.clone());
        let binding = KeyBinding::load(
            key,
            action,
            context,
            false,
            None,
            &gpui::DummyKeyboardMapper,
        )
        .map_err(|e| format!("{KEYS_FILE}: \"{key}\": {e}"))?;
        // Displace any default binding on this exact keystroke so the overridden default action
        // neither keeps showing a stale duplicate keycap nor shadows this binding via a narrower
        // context; resetting the user binding later restores the default automatically.
        out.retain(|b| b.match_keystrokes(&typed) != Some(false));
        user.push(binding);
    }
    out.extend(user);
    Ok(out)
}

const ACCOUNTS_FILE: &str = "accounts.toml";
const HOSTS_FILE: &str = "hosts.toml";

/// 앱 전역 설정 상태.
#[derive(Default)]
pub struct Config {
    settings: std::sync::Arc<Settings>,
    system_language: Language,
    initial_loaded: bool,
    durable: Settings,
    epoch: u64,
    revision: u64,
    /// 마지막 읽기 오류. 설정 창에 보인다.
    error: Option<SharedString>,
    dir: Option<PathBuf>,
    /// 재정의 전 기본 키맵: 초기화 시점에 묶여 있던 모든 바인딩(셸·gpui-component) + 설정 액션.
    defaults: Vec<KeyBinding>,
    /// 설정·키맵·계정·호스트·에이전트·플러그인 스탬프의 마지막 수정 시각(바뀌었는지 보는 용도).
    stamp: [Option<SystemTime>; 9],
    /// 관리자 창에서 요청한 원격 터미널 열기 호스트(메인 셸 창이 꺼내 실행).
    pending_ssh_connect: Option<crate::ssh_hosts::SshHost>,
    /// 설정·점검 창에서 요청한 터미널 명령 자동 입력 큐(메인 셸 창이 순서대로 꺼내 실행).
    pending_terminal_commands: std::collections::VecDeque<String>,
    /// 설정·점검 창에서 요청한 터미널 명령의 실행 대상 호스트(`None`이면 로컬).
    pending_terminal_host: Option<crate::hosts::HostId>,
    /// 관리자 YOLO 토글이 요청한 새 세션 권한(메인 셸 창이 꺼내 데몬에 적용).
    pending_permission: Option<krill_proto::agent::Permission>,
    /// `agents.toml`이 바뀌어 메인 셸이 데몬에서 에이전트 프로필을 다시 불러와야 함을 알린다.
    pending_agents_reload: bool,
    /// `ssh-copy-id` 실행 안내처럼 설정 창이 닫힌 뒤에도 보여야 할 문구(메인 셸 창이 꺼내 배너로 표시).
    pending_notice: Option<String>,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("settings", &self.settings)
            .field("error", &self.error)
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

impl Global for Config {}

fn own_bindings() -> Vec<KeyBinding> {
    vec![
        crate::keys::bind("cmd-,", OpenSettings, None),
        crate::keys::bind("cmd-=", ZoomIn, None),
        crate::keys::bind("cmd-+", ZoomIn, None),
        crate::keys::bind("cmd--", ZoomOut, None),
        crate::keys::bind("cmd-0", ZoomReset, None),
        crate::keys::bind("cmd-f", FocusSearch, Some(SEARCH_CONTEXT)),
        crate::keys::bind("cmd-w", CloseSettingsWindow, Some(WINDOW_CONTEXT)),
    ]
}

fn modified(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

fn file_stamps(dir: &Path) -> [Option<SystemTime>; 9] {
    [
        modified(&dir.join(SETTINGS_FILE)),
        modified(&dir.join(KEYS_FILE)),
        modified(&dir.join(ACCOUNTS_FILE)),
        modified(&dir.join(HOSTS_FILE)),
        modified(&dir.join("link/hosts.toml")),
        modified(&dir.join("link/devices.toml")),
        // 터미널의 `krill import orca`가 쓴 projects.toml도 `on_config_changed` → 사이드바 재로드로 잇는다(OWE-744).
        modified(&dir.join("projects.toml")),
        modified(&dir.join(krill_proto::agent::FILE_NAME)),
        // Single-file plugin registry stamp: one stat(2) per poll, zero read_dir while idle.
        modified(&krill_proto::plugins::plugins_registry_stamp_path(dir)),
    ]
}

/// 설정 디렉터리 경로. `init_at`으로 지정된 경로가 있으면 우선하고, 비테스트 실행에서만 기본 상태 디렉터리를 돌려준다.
pub fn state_dir(cx: &App) -> Option<PathBuf> {
    let configured = cx.try_global::<Config>().and_then(|c| c.dir.clone());
    if cfg!(test) || krill_log::is_test_process() {
        configured
    } else {
        configured.or_else(krill_proto::daemon::state_dir)
    }
}

/// 지정된 설정 디렉터리가 실제 데몬이 관리하는 기본 상태 디렉터리인지 판정한다(OWE-771).
/// 테스트 프로세스에서는 전역 데몬(`Paths::dev()`)을 자동 기동하지 않도록 항상 `false`를 돌려준다.
fn is_daemon_state_dir(dir: Option<&Path>) -> bool {
    if cfg!(test) || krill_log::is_test_process() {
        false
    } else {
        dir.is_some() && dir == krill_proto::daemon::state_dir().as_deref()
    }
}

/// `accounts.toml`·`hosts.toml` 등이 바뀌었음을 전역 설정 관찰자(`Shell`·`SettingsView`)에 알린다.
pub fn notify_external_change(cx: &mut App) {
    if !cx.has_global::<Config>() {
        return;
    }
    // Notify observers using memory only; even metadata may block on a remote volume.
    cx.global_mut::<Config>().stamp = [None; 9];
    reload(cx);
}

/// `agents.toml`이 바뀌었음을 메인 셸과 설정 창에 알린다.
pub fn notify_agents_changed(cx: &mut App) {
    if !cx.has_global::<Config>() {
        return;
    }
    let config = cx.global_mut::<Config>();
    config.pending_agents_reload = true;
    config.stamp = [None; 9];
    reload(cx);
}

/// 관리자 창에서 요청한 SSH 호스트 연결 요청을 꺼낸다.
pub fn take_pending_ssh_connect(cx: &mut App) -> Option<crate::ssh_hosts::SshHost> {
    if cx
        .try_global::<Config>()
        .is_none_or(|c| c.pending_ssh_connect.is_none())
    {
        return None;
    }
    cx.global_mut::<Config>().pending_ssh_connect.take()
}

/// 설정·점검 화면에서 메인 셸 터미널 탭에 자동 입력·실행할 명령을 예약한다.
pub fn queue_terminal_command(cmd: impl Into<String>, cx: &mut App) {
    queue_terminal_command_on(crate::hosts::HostId::Local, cmd, cx);
}

/// 지정한 호스트의 터미널 탭에 자동 입력·실행할 명령을 예약한다.
pub fn queue_terminal_command_on(host: crate::hosts::HostId, cmd: impl Into<String>, cx: &mut App) {
    let cmd = cmd.into().trim().to_owned();
    if cmd.is_empty() {
        return;
    }
    if !cx.has_global::<Config>() {
        cx.set_global(Config::default());
    }
    let config = cx.global_mut::<Config>();
    config.pending_terminal_host = host.is_remote().then_some(host);
    config.pending_terminal_commands.push_back(cmd);
}

/// 예약된 터미널 자동 입력 명령의 대상 호스트를 꺼낸다(`None`이면 로컬).
pub fn take_pending_terminal_host(cx: &mut App) -> Option<crate::hosts::HostId> {
    cx.try_global::<Config>()
        .and_then(|c| c.pending_terminal_host.clone())
        .and_then(|_| cx.global_mut::<Config>().pending_terminal_host.take())
}

/// 예약된 터미널 자동 입력 명령을 순서대로 꺼낸다.
pub fn take_pending_terminal_command(cx: &mut App) -> Option<String> {
    if cx
        .try_global::<Config>()
        .is_none_or(|c| c.pending_terminal_commands.is_empty())
    {
        return None;
    }
    cx.global_mut::<Config>()
        .pending_terminal_commands
        .pop_front()
}

/// OWE-897: 관리형 설치 전체 수행(백그라운드 전용).
/// 로컬 런타임 탐색 → 원격 프로브 → 전송 → 원격 설정 순이며,
/// 어떤 단계도 사용자 파일·셸 설정을 건드리지 않는다.
fn run_managed_install(
    host: &crate::ssh_hosts::SshHost,
) -> Result<krill_hosts::managed::InstallReport, krill_hosts::managed::InstallError> {
    use krill_hosts::managed::{
        InstallBlob, InstallError, InstallFailureKind, InstallPayload, InstallSpec,
    };
    let local = |kind: InstallFailureKind, step: &'static str, detail: String| InstallError {
        kind,
        step,
        detail,
    };
    let runtime = crate::ssh_hosts::find_local_runtime().ok_or_else(|| {
        local(
            InstallFailureKind::Other,
            "local",
            "local runtime missing".to_owned(),
        )
    })?;
    let opts = host.to_ssh_options();
    let remote = krill_hosts::managed::query_remote_info(&opts).map_err(|e| {
        local(
            InstallFailureKind::Network,
            "probe",
            short_error(&e.to_string()),
        )
    })?;
    let spec = InstallSpec::new(&remote.home, &runtime.version).map_err(|e| {
        local(
            InstallFailureKind::Protocol,
            "spec",
            short_error(&e.to_string()),
        )
    })?;
    let read_blob = |path: &std::path::Path, name: &'static str| {
        std::fs::read(path).map_err(|e| {
            local(
                InstallFailureKind::Other,
                "read-local",
                format!("cannot read local {name}: {e}"),
            )
        })
    };
    let krill = read_blob(&runtime.krill, "krill")?;
    let krilld = read_blob(&runtime.krilld, "krilld")?;
    let holder = read_blob(&runtime.holder, "krill-holder")?;
    let blobs = [
        InstallBlob {
            name: "krill",
            bytes: &krill,
        },
        InstallBlob {
            name: "krilld",
            bytes: &krilld,
        },
        InstallBlob {
            name: "krill-holder",
            bytes: &holder,
        },
    ];
    let payload = InstallPayload {
        blobs: &blobs,
        plist_xml: &spec.render_plist(),
    };
    krill_hosts::managed::install_remote(
        &opts,
        &spec,
        std::env::consts::ARCH,
        payload.blobs,
        payload.plist_xml,
        &remote,
    )
}

/// OWE-897: 설치 실패 원인을 설정 화면 안내문으로 바꾼다.
fn install_failure_guide(e: &krill_hosts::managed::InstallError) -> String {
    use krill_hosts::managed::InstallFailureKind as Kind;
    let short = short_error(&e.detail);
    match (e.kind, e.step) {
        (_, "local") => text::SSH_REMOTE_RUNTIME_MISSING.get().to_owned(),
        (Kind::Auth, _) => text::SSH_REMOTE_GUIDE_AUTH.format(&[("error", &short)]),
        (Kind::Permission, _) => text::SSH_REMOTE_GUIDE_PERMISSION.format(&[("error", &short)]),
        (Kind::Network, _) => text::SSH_REMOTE_GUIDE_NETWORK.format(&[("error", &short)]),
        (Kind::DiskFull, _) => text::SSH_REMOTE_GUIDE_DISK.format(&[("error", &short)]),
        (Kind::UnsupportedOs | Kind::UnsupportedArch, _) => {
            text::SSH_REMOTE_GUIDE_UNSUPPORTED.format(&[("os", &e.detail)])
        }
        (Kind::ArchMismatch, _) => text::SSH_REMOTE_GUIDE_ARCH.format(&[("os", &e.detail)]),
        (Kind::Bootstrap, _) => text::SSH_REMOTE_GUIDE_BOOTSTRAP.format(&[("error", &short)]),
        (Kind::Protocol | Kind::Other, _) => {
            text::SSH_REMOTE_GUIDE_OTHER.format(&[("error", &short)])
        }
    }
}

/// OWE-897: 호스트 카드의 원격 상태 행 텍스트와 오류 여부.
fn remote_line_text(state: Option<&RemoteCardState>) -> (String, bool) {
    use krill_hosts::managed::{RemoteVersion, VersionStatus};
    let Some(state) = state else {
        return (text::SSH_REMOTE_BIN.get().to_owned(), false);
    };
    // 설치 결과는 새 프로브가 없을 때만 행에 남긴다(배너가 다른 동작에 덮여도 카드에 유지).
    if !matches!(state.probe, RemoteProbeState::Ready(_)) {
        match &state.install {
            RemoteInstallState::Running => {
                return (text::SSH_REMOTE_INSTALLING.get().to_owned(), false);
            }
            RemoteInstallState::Done(version) => {
                return (text::SSH_REMOTE_DONE.format(&[("version", version)]), false);
            }
            RemoteInstallState::Failed(msg) => {
                return (
                    text::SSH_REMOTE_PROBE_FAILED.format(&[("error", msg)]),
                    true,
                );
            }
            RemoteInstallState::Idle => {}
        }
    }
    match &state.probe {
        RemoteProbeState::Unknown => (text::SSH_REMOTE_BIN.get().to_owned(), false),
        RemoteProbeState::Loading => (text::SSH_REMOTE_CHECKING.get().to_owned(), false),
        RemoteProbeState::Failed(msg) => (
            text::SSH_REMOTE_PROBE_FAILED.format(&[("error", msg)]),
            true,
        ),
        RemoteProbeState::Ready(info) => {
            let os = info.platform.describe();
            let short = |v: &str| v.split('+').next().unwrap_or(v).to_owned();
            // Windows 원격은 원격 krill 중계로 붙는다. Mac 바이너리를 보낼 수 없어 설치·업데이트는 그 PC에서 한다.
            if info.platform.os == krill_hosts::managed::RemoteOs::Windows {
                let version = match &info.version {
                    RemoteVersion::Known(v) => format!("krill {}", short(v)),
                    _ => text::SSH_REMOTE_UNKNOWN_VERSION.get().to_owned(),
                };
                return (
                    text::SSH_REMOTE_WINDOWS.format(&[("os", &os), ("version", &version)]),
                    false,
                );
            }
            if !info.platform.is_supported() {
                return (text::SSH_REMOTE_UNSUPPORTED.format(&[("os", &os)]), false);
            }
            match &info.version {
                RemoteVersion::Missing => (
                    format!("{os} · {}", text::SSH_REMOTE_NOT_INSTALLED.get()),
                    false,
                ),
                RemoteVersion::Unmanaged => (
                    format!("{os} · {}", text::SSH_REMOTE_UNKNOWN_VERSION.get()),
                    false,
                ),
                RemoteVersion::Known(v) => {
                    let version_label = format!("krill {}", short(v));
                    match info.version_status(krill_proto::build_id()) {
                        VersionStatus::UpToDate => (
                            text::SSH_REMOTE_LINE.format(&[
                                ("os", &os),
                                ("version", &version_label),
                                ("state", text::SSH_REMOTE_UP_TO_DATE.get()),
                            ]),
                            false,
                        ),
                        VersionStatus::UpdateAvailable { local, .. } => {
                            let state_label = text::SSH_REMOTE_UPDATE_AVAILABLE
                                .format(&[("local", &short(&local))]);
                            (
                                text::SSH_REMOTE_LINE.format(&[
                                    ("os", &os),
                                    ("version", &version_label),
                                    ("state", &state_label),
                                ]),
                                false,
                            )
                        }
                        VersionStatus::NotInstalled | VersionStatus::Unknown => {
                            (format!("{os} · {version_label}"), false)
                        }
                    }
                }
            }
        }
    }
}

/// OWE-897: 상태 표시용 오류 축약(200자, 제어문자 제거).
fn short_error(s: &str) -> String {
    let clean: String = s.chars().filter(|c| !c.is_control()).collect();
    let trimmed = clean.trim();
    if trimmed.chars().count() > 200 {
        format!("{}…", trimmed.chars().take(200).collect::<String>())
    } else {
        trimmed.to_owned()
    }
}

/// 관리자 YOLO 토글이 요청한 새 세션 권한을 꺼낸다.
pub fn take_pending_permission(cx: &mut App) -> Option<krill_proto::agent::Permission> {
    if cx
        .try_global::<Config>()
        .is_none_or(|c| c.pending_permission.is_none())
    {
        return None;
    }
    cx.global_mut::<Config>().pending_permission.take()
}

/// `agents.toml` 변경으로 데몬 에이전트 목록을 다시 읽어야 하는지 확인하고 플래그를 비운다.
pub fn take_pending_agents_reload(cx: &mut App) -> bool {
    if cx
        .try_global::<Config>()
        .is_none_or(|c| !c.pending_agents_reload)
    {
        return false;
    }
    let reload_needed = cx.global::<Config>().pending_agents_reload;
    cx.global_mut::<Config>().pending_agents_reload = false;
    reload_needed
}

/// 설정 창이 닫힌 뒤 메인 셸 배너로 보여줄 문구를 예약한다.
pub fn queue_notice(msg: impl Into<String>, cx: &mut App) {
    let msg = msg.into();
    if msg.trim().is_empty() {
        return;
    }
    if !cx.has_global::<Config>() {
        cx.set_global(Config::default());
    }
    cx.global_mut::<Config>().pending_notice = Some(msg);
}

/// 예약된 메인 셸 배너 문구를 꺼낸다.
pub fn take_pending_notice(cx: &mut App) -> Option<String> {
    if cx
        .try_global::<Config>()
        .is_none_or(|c| c.pending_notice.is_none())
    {
        return None;
    }
    cx.global_mut::<Config>().pending_notice.take()
}

#[derive(Default)]
struct MobileButtonActionRegistered;
impl Global for MobileButtonActionRegistered {}

/// 사이드바 'Krill 모바일' 버튼 표시 여부를 설정하고 저장한다.
pub fn set_show_mobile_button(show: bool, cx: &mut App) {
    edit_or_in_memory(cx, move |s| s.show_mobile_button = show);
}

/// 사이드바 'Krill 모바일' 버튼 표시 여부를 반전하고 저장한다.
pub fn toggle_mobile_button(cx: &mut App) {
    edit_or_in_memory(cx, |s| s.show_mobile_button = !s.show_mobile_button);
}

/// 전역 설정 메뉴 액션(`ToggleMobileButton`)을 한 번만 등록한다.
pub fn init_actions(cx: &mut App) {
    if cx.has_global::<MobileButtonActionRegistered>() {
        return;
    }
    cx.set_global(MobileButtonActionRegistered);
    cx.on_action(|_: &ToggleMobileButton, cx| toggle_mobile_button(cx));
    cx.bind_keys([crate::keys::bind(
        "cmd-w",
        CloseSettingsWindow,
        Some(WINDOW_CONTEXT),
    )]);
}

/// 설정을 읽어 적용하고, 1초마다 파일 변경을 보는 태스크를 띄운다. 앱 기본 키를 모두 묶은 뒤에
/// 부른다(그때의 키맵이 재정의의 바탕이 된다). 첫 창 전에도 언어를 적용하고, 줌은 열린 창에 적용한다.
/// `ZoomIn`/`ZoomOut`/`ZoomReset`은 전역 UI 배율이 아니라 `Shell`이 포커스된 터미널·에디터 글꼴 크기를
/// 조절하도록 `Shell` 루트에 묶는다(OWE-843).
pub fn init(cx: &mut App) {
    let dir = krill_proto::daemon::state_dir().filter(|_| {
        !(cfg!(test) || krill_log::is_test_process()) || krill_proto::daemon::state_dir_isolated()
    });
    init_at(dir, cx);
    cx.on_action(|_: &OpenSettings, cx| open_window(cx));
    cx.on_app_quit(|cx| {
        let pending = cx
            .try_global::<FileIoQueue>()
            .is_some()
            .then(|| cx.global_mut::<FileIoQueue>().0.take())
            .flatten();
        cx.background_spawn(async move {
            if let Some(pending) = pending {
                pending.await.ok();
            }
        })
    })
    .detach();
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(POLL).await;
            cx.update(reload_if_changed);
        }
    })
    .detach();
}

/// Seed `i18n` with the OS preferred language before native menus are installed at startup
/// so non-Korean launches never flash Korean menu titles while async startup runs.
pub fn init_startup_language(cx: &mut App) {
    crate::i18n::set_language(locale::system_language(), cx);
}

/// `dir`의 설정으로 초기화한다(테스트는 임시 디렉터리를 준다).
pub fn init_at(dir: Option<PathBuf>, cx: &mut App) {
    init_at_with_language(dir, locale::system_language(), cx);
}

fn init_at_with_language(dir: Option<PathBuf>, language: Language, cx: &mut App) {
    init_actions(cx);
    let settings = Settings::default();
    // The disk read is asynchronous; render the first window in the OS language
    // until a saved selection arrives, rather than the catalog's bootstrap language.
    crate::i18n::set_language(settings.resolved_language_with(language), cx);
    let mut defaults: Vec<_> = cx.key_bindings().borrow().bindings().cloned().collect();
    for b in own_bindings() {
        if !defaults
            .iter()
            .any(|d| d.action().name() == b.action().name() && d.keystrokes() == b.keystrokes())
        {
            defaults.push(b);
        }
    }
    cx.set_global(Config {
        settings: settings.clone().into(),
        system_language: language,
        initial_loaded: false,
        durable: settings,
        epoch: next_revision(),
        revision: next_revision(),
        error: None,
        dir,
        defaults,
        stamp: [None; 9],
        pending_ssh_connect: None,
        pending_terminal_commands: std::collections::VecDeque::new(),
        pending_terminal_host: None,
        pending_permission: None,
        pending_agents_reload: false,
        pending_notice: None,
    });
    sync_ui_theme_settings(cx);
    reload(cx);
}

fn next_revision() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Await queued configuration writes before an explicit application quit.
pub fn flush_file_io(cx: &mut App) -> gpui::Task<()> {
    background_file_io(cx, || ())
}

#[derive(Default)]
struct ReloadState {
    pending_epoch: Option<u64>,
    again: bool,
}
impl Global for ReloadState {}

/// File mutations are serialized without making the event loop wait on a lock.
#[derive(Default)]
struct FileIoQueue(Option<tokio::sync::oneshot::Receiver<()>>);
impl Global for FileIoQueue {}

pub(crate) fn background_file_io<R: Send + 'static>(
    cx: &mut App,
    work: impl FnOnce() -> R + Send + 'static,
) -> gpui::Task<R> {
    if !cx.has_global::<FileIoQueue>() {
        cx.set_global(FileIoQueue::default());
    }
    let (done, next) = tokio::sync::oneshot::channel();
    let previous = cx.global_mut::<FileIoQueue>().0.replace(next);
    cx.background_spawn(async move {
        if let Some(previous) = previous {
            previous.await.ok();
        }
        let result = work();
        done.send(()).ok();
        result
    })
}

fn reload_if_changed(cx: &mut App) {
    start_reload(false, cx);
}

/// Load files on the background executor; completion only applies the current revision.
pub fn reload(cx: &mut App) {
    start_reload(true, cx);
}

fn start_reload(force: bool, cx: &mut App) {
    let c = cx.global::<Config>();
    let epoch = c.epoch;
    let (dir, settings, revision, previous) =
        (c.dir.clone(), (*c.settings).clone(), c.revision, c.stamp);
    if !cx.has_global::<ReloadState>() {
        cx.set_global(ReloadState::default());
    }
    let pending = cx.global_mut::<ReloadState>();
    if pending.pending_epoch == Some(epoch) {
        pending.again |= force;
        return;
    }
    pending.pending_epoch = Some(epoch);
    pending.again = false;
    let work = background_file_io(cx, move || {
        if !force && dir.as_deref().map_or([None; 9], file_stamps) == previous {
            return None;
        }
        Some(read_config(dir.as_deref(), settings))
    });
    cx.spawn(async move |cx| {
        let loaded = work.await;
        cx.update(|cx| {
            if cx.global::<Config>().epoch != epoch {
                return;
            }
            let pending = cx.global_mut::<ReloadState>();
            pending.pending_epoch = None;
            let again = std::mem::take(&mut pending.again);
            let c = cx.global::<Config>();
            if c.revision == revision
                && let Some((settings, keys, stamp, mut errors)) = loaded
            {
                let defaults = c.defaults.clone();
                let system_language = c.system_language;
                crate::i18n::set_language(settings.resolved_language_with(system_language), cx);
                match keys.map(|keys| bindings(defaults, &keys, cx)) {
                    Some(Ok(bindings)) => {
                        cx.clear_key_bindings();
                        cx.bind_keys(bindings);
                    }
                    Some(Err(error)) => errors.push(error),
                    None => {}
                }
                let c = cx.global_mut::<Config>();
                let was_initial = !c.initial_loaded;
                let agents_changed = c.stamp[7] != stamp[7];
                let plugins_changed = c.stamp[8] != stamp[8];
                c.initial_loaded = true;
                c.durable = settings.clone();
                c.settings = settings.into();
                c.stamp = stamp;
                c.pending_agents_reload |= agents_changed;
                c.error = (!errors.is_empty()).then(|| errors.join("\n").into());
                if plugins_changed || (was_initial && stamp[8].is_some()) {
                    crate::plugins::refresh_async(cx);
                }
                sync_ui_theme_settings(cx);
                crate::alert::sync_settings(cx);
                cx.defer(apply);
            }
            if again {
                reload(cx);
            }
        });
    })
    .detach();
}

type LoadedConfig = (Settings, Option<Keys>, [Option<SystemTime>; 9], Vec<String>);

fn read_config(dir: Option<&Path>, mut settings: Settings) -> LoadedConfig {
    let mut errors = Vec::new();
    // 틀린 keys.toml이면 `None`: 키맵을 건드리지 않는다(직전 재정의 유지).
    let mut keys = Some(Keys::default());
    let mut stamp = [None; 9];
    let mut settings_read_failed = false;
    if let Some(dir) = &dir {
        stamp = file_stamps(dir);
        // 일시 IO 오류(EACCES·EMFILE 등)는 NotFound와 다르다. 전부 기본값으로
        // 리셋하면 테마·줌·알림이 한 틱 뒤집히고 동면 표식이 지워진다(AS-02).
        // 오류면 직전 설정을 유지하고 표식 동기화를 건너뛴다.
        match std::fs::read_to_string(dir.join(SETTINGS_FILE)) {
            Ok(s) => match Settings::parse(&s) {
                Ok(parsed) => {
                    if has_legacy_zoom(&s)
                        && save_settings(&dir.join(SETTINGS_FILE), &parsed, Some(&s)).is_ok()
                    {
                        stamp = file_stamps(dir);
                    }
                    settings = parsed;
                }
                // TOML 원문 진단에는 비밀 토큰이 섞일 수 있어 원문을 표시하지 않는다.
                Err(_) => {
                    errors.push(format!("{SETTINGS_FILE}: {}", text::INVALID_SETTINGS.get()));
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                settings = Settings::default();
            }
            Err(e) => {
                settings_read_failed = true;
                errors.push(format!("{SETTINGS_FILE}: {e}"));
            }
        }
        match std::fs::read_to_string(dir.join(KEYS_FILE)) {
            Ok(s) => match Keys::parse(&s) {
                Ok(k) => keys = Some(k),
                Err(e) => {
                    keys = None;
                    errors.push(format!("{KEYS_FILE}: {e}"));
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                keys = None;
                errors.push(format!("{KEYS_FILE}: {e}"));
            }
        }
    }
    if !settings_read_failed {
        sync_auto_rename_file(dir, settings.auto_rename_branch_from_work);
        sync_workspace_trust_file(dir, settings.workspace_trust_preset_enabled);
    }
    (settings, keys, stamp, errors)
}

/// `dir`의 `settings.toml`에서 상태 감지 훅 자동 설치가 켜져 있는지. 파일이 없으면 기본값(켬),
/// 읽기·파싱에 실패하면 사용자 의도를 모르므로 끈 것으로 본다.
#[must_use]
pub fn agent_status_hooks_enabled_at(dir: &Path) -> bool {
    match std::fs::read_to_string(dir.join(SETTINGS_FILE)) {
        Ok(s) => Settings::parse(&s).is_ok_and(|s| s.agent_status_hooks),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

/// Whether the initial disk read has completed; absent configuration uses normal defaults.
pub fn is_loaded(cx: &App) -> bool {
    cx.try_global::<Config>()
        .is_none_or(|config| config.initial_loaded || config.dir.is_none())
}

/// 현재 적용된 설정. `init` 전(단위 테스트 등)이면 기본값을 돌려준다.
pub fn current(cx: &App) -> Settings {
    cx.try_global::<Config>()
        .map_or_else(Settings::default, |c| (*c.settings).clone())
}

/// 터미널 글꼴 크기(pt, `10..=24`). 매 프레임 렌더에서 부르므로 전체 복제 없이 읽는다.
/// `init` 전이면 기본값 13.
pub fn terminal_font_pt(cx: &App) -> u8 {
    cx.try_global::<Config>()
        .map_or_else(default_terminal_font_size, |c| {
            c.settings.terminal_font_size()
        })
}

/// 코드 에디터 글꼴 크기(pt, `8..=32`). `init` 전이면 기본값 12(OWE-843).
pub fn editor_font_pt(cx: &App) -> u8 {
    cx.try_global::<Config>()
        .map_or_else(default_editor_font_size, |c| c.settings.editor_font_size())
}

/// 세션 칸 기본 보기 모드(`Terminal` / `Chat`). 매 프레임 렌더에서 부르므로 전체 복제 없이 읽는다.
pub fn default_view_mode(cx: &App) -> DefaultViewMode {
    cx.try_global::<Config>()
        .map_or(DefaultViewMode::Terminal, |c| c.settings.default_view_mode)
}

fn edit_or_in_memory(cx: &mut App, f: impl Fn(&mut Settings) + Send + 'static) {
    if !cx.has_global::<Config>() {
        cx.set_global(Config::default());
    }
    if cx.global::<Config>().dir.is_some() {
        edit(cx, f);
    } else {
        f(std::sync::Arc::make_mut(
            &mut cx.global_mut::<Config>().settings,
        ));
        sync_ui_theme_settings(cx);
        cx.defer(apply);
    }
}

/// 포커스된 터미널에서 `⌘=`/`⌘+`/`⌘-`로 터미널 글꼴 크기를 한 단계 조절하고 `settings.toml`에 저장한다(OWE-843).
pub fn step_terminal_font_size(dir: i8, cx: &mut App) {
    edit_or_in_memory(cx, move |s| {
        s.terminal_font_size = s.terminal_font_size_step(dir);
    });
}

/// 포커스된 터미널에서 `⌘0`으로 터미널 글꼴 크기를 기본값(13pt)으로 되돌리고 저장한다(OWE-843).
pub fn reset_terminal_font_size(cx: &mut App) {
    edit_or_in_memory(cx, move |s| {
        s.terminal_font_size = DEFAULT_TERMINAL_FONT_SIZE;
    });
}

/// 포커스된 코드 에디터 탭에서 `⌘=`/`⌘+`/`⌘-`로 에디터 글꼴 크기를 한 단계 조절하고 `settings.toml`에 저장한다(OWE-843).
pub fn step_editor_font_size(dir: i8, cx: &mut App) {
    edit_or_in_memory(cx, move |s| {
        s.editor_font_size = s.editor_font_size_step(dir);
    });
}

/// 포커스된 코드 에디터 탭에서 `⌘0`으로 에디터 글꼴 크기를 기본값(12pt)으로 되돌리고 저장한다(OWE-843).
pub fn reset_editor_font_size(cx: &mut App) {
    edit_or_in_memory(cx, move |s| s.editor_font_size = DEFAULT_EDITOR_FONT_SIZE);
}

/// 터미널 배경 불투명도(`50..=100`). 매 프레임 렌더에서 부르므로 전체 복제 없이 읽는다.
/// `init` 전이면 100.
pub fn terminal_opacity_pct(cx: &App) -> u8 {
    cx.try_global::<Config>()
        .map_or_else(default_terminal_opacity_pct, |c| {
            c.settings.terminal_opacity_pct()
        })
}

/// 터미널 배경 알파(`0.5..=1.0`). `init` 전이면 1.0.
pub fn terminal_opacity_alpha(cx: &App) -> f32 {
    f32::from(terminal_opacity_pct(cx)) / 100.
}

/// 창 표면 스타일(macOS `Glass` 기본 / 그 외 `Classic` 단색). `init` 전이면 플랫폼 기본값.
pub fn window_style(cx: &App) -> WindowStyle {
    cx.try_global::<Config>()
        .map_or_else(default_window_style, |c| c.settings.window_style)
}

/// 애플 글래스 스타일이 켜져 있는지 여부.
pub fn glass_enabled(cx: &App) -> bool {
    window_style(cx) == WindowStyle::Glass
}

/// `window_style`과 `window_blur`를 합쳐 실제로 네이티브 창 배경 흐림을 켤지 판별한다.
#[must_use]
pub const fn effective_window_blur_for(style: WindowStyle, blur: bool) -> bool {
    matches!(style, WindowStyle::Glass) || blur
}

/// 현재 설정에서 네이티브 창 배경 흐림을 켤지 여부.
pub fn effective_window_blur(cx: &App) -> bool {
    cx.try_global::<Config>()
        .is_some_and(|c| effective_window_blur_for(c.settings.window_style, c.settings.window_blur))
}

/// `window_style`과 `window_blur`를 반영한 실효 터미널 불투명도(`50..=100%`).
/// 글래스 모드에서는 82% 상한을 적용해 바탕화면 빛이 부드럽게 비치면서 글자 가독성을 지키고,
/// 클래식 모드에서 창 흐림만 켠 경우 94% 상한을 적용한다.
pub fn effective_terminal_opacity_pct(cx: &App) -> u8 {
    let pct = terminal_opacity_pct(cx);
    if glass_enabled(cx) {
        pct.min(82)
    } else if window_blur(cx) {
        pct.min(94)
    } else {
        pct
    }
}

/// 크롬(사이드바·타이틀바·패널·상태바·모달)에 글래스 반투명을 입힐지 판별한다.
/// `Classic` 모드에서는 터미널 투명도용 `window_blur`를 켜더라도 56% 반투명 크롬을 그리지 않는다.
#[must_use]
pub const fn chrome_translucent_for(style: WindowStyle, _blur: bool) -> bool {
    matches!(style, WindowStyle::Glass)
}

/// 현재 설정에서 크롬(사이드바·타이틀바·패널·상태바·모달)에 글래스 반투명을 입힐지 여부.
pub fn chrome_translucent(cx: &App) -> bool {
    chrome_translucent_for(window_style(cx), window_blur(cx))
}

/// `effective_terminal_opacity_pct`의 알파값(`0.5..=1.0`).
pub fn effective_terminal_opacity_alpha(cx: &App) -> f32 {
    f32::from(effective_terminal_opacity_pct(cx)) / 100.
}

/// 터미널 기본 글자 굵기(`100..=900`). `init` 전이면 400.
pub fn terminal_font_weight(cx: &App) -> u16 {
    cx.try_global::<Config>()
        .map_or(DEFAULT_TERMINAL_FONT_WEIGHT, |c| {
            c.settings.terminal_font_weight()
        })
}

/// 터미널 굵은 글씨 굵기(`100..=900`). `init` 전이면 700.
pub fn terminal_font_weight_bold(cx: &App) -> u16 {
    cx.try_global::<Config>()
        .map_or(DEFAULT_TERMINAL_FONT_WEIGHT_BOLD, |c| {
            c.settings.terminal_font_weight_bold()
        })
}

/// 터미널 줄 높이 배율(`0.8..=2.0`). `init` 전이면 1.0.
pub fn terminal_line_height(cx: &App) -> f32 {
    cx.try_global::<Config>()
        .map_or(DEFAULT_TERMINAL_LINE_HEIGHT, |c| {
            c.settings.terminal_line_height()
        })
}

/// 터미널 셀 가로 폭 배율(`0.8..=2.0`). `init` 전이면 1.0.
pub fn terminal_cell_width(cx: &App) -> f32 {
    cx.try_global::<Config>()
        .map_or(DEFAULT_TERMINAL_CELL_WIDTH, |c| {
            c.settings.terminal_cell_width()
        })
}

/// 터미널 스크롤 속도 배율(`0.25..=5.0`). `init` 전이면 1.0.
pub fn terminal_scroll_speed(cx: &App) -> f32 {
    cx.try_global::<Config>()
        .map_or(DEFAULT_TERMINAL_SCROLL_SPEED, |c| {
            c.settings.terminal_scroll_speed()
        })
}

/// 터미널 프로그래밍 합자 사용 여부. `init` 전이면 false.
pub fn terminal_font_ligatures(cx: &App) -> bool {
    cx.try_global::<Config>()
        .is_some_and(|c| c.settings.terminal_font_ligatures)
}

/// 창 배경 흐림 사용 여부. `init` 전이면 false.
pub fn window_blur(cx: &App) -> bool {
    cx.try_global::<Config>()
        .is_some_and(|c| c.settings.window_blur)
}

/// `window_blur` 설정에 대응하는 GPUI 창 배경 모양.
#[must_use]
pub const fn window_background_appearance(blur: bool) -> WindowBackgroundAppearance {
    if blur {
        WindowBackgroundAppearance::Blurred
    } else {
        WindowBackgroundAppearance::Opaque
    }
}

/// 다중 분할 탭의 비활성 칸 가림막 불투명도(`0.0..=0.8`). `init` 전이면 0.0.
pub fn unfocused_pane_veil(cx: &App) -> f32 {
    cx.try_global::<Config>()
        .map_or(DEFAULT_UNFOCUSED_PANE_VEIL, |c| {
            c.settings.unfocused_pane_veil()
        })
}

/// 터미널 글꼴 패밀리(OWE-658, OWE-899). 비었거나 `init` 전이면 Menlo.
/// 지정값이 고정폭으로 해석되지 않으면 Menlo로 폴백한다(SF Mono 등).
/// 셀 폭과 그리기가 같은 이름을 쓰므로 셀이 어긋나지 않는다.
pub fn terminal_font_family(cx: &App) -> SharedString {
    let raw = cx
        .try_global::<Config>()
        .map(|c| c.settings.terminal_font_family.trim())
        .filter(|f| !f.is_empty());
    let Some(raw) = raw else {
        return SharedString::new_static(crate::ui::FONT_MONO);
    };
    let effective = crate::terminal_font::effective_terminal_font(cx.text_system(), raw);
    if effective.replaced {
        warn_terminal_font_fallback_once(raw, &effective.family);
    }
    effective.family
}

/// 지정 터미널 글꼴을 못 써 대체할 때 운영 로그에 지정값마다 한 번 남긴다. gpui의 'm' 글리프 건너뜀 경고는
/// 글꼴 목록 탐색 소음이라 krill-log가 거르므로, 사용자 글꼴 실패는 여기서 보인다. 매 프레임 불려서 중복을 막는다.
fn warn_terminal_font_fallback_once(requested: &str, family: &str) -> bool {
    thread_local! {
        static WARNED: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    }
    WARNED.with_borrow_mut(|warned| {
        if warned == requested {
            return false;
        }
        tracing::warn!(
            requested,
            family,
            "configured terminal font is not usable; drawing with fallback"
        );
        requested.clone_into(warned);
        true
    })
}

/// 지정 글꼴이 고정폭으로 해석되지 않아 Menlo로 대신 그릴 때 (지정값, 실제값).
/// 설정 화면 경고용(OWE-899). `init` 전이거나 대체가 없으면 None.
pub fn terminal_font_fallback(cx: &App) -> Option<(String, SharedString)> {
    let raw = cx
        .try_global::<Config>()
        .map(|c| c.settings.terminal_font_family.trim().to_owned())
        .filter(|f| !f.is_empty())?;
    let effective = crate::terminal_font::effective_terminal_font(cx.text_system(), &raw);
    effective.replaced.then_some((raw, effective.family))
}

/// 프로그램이 지정하지 않았을 때 쓸 기본 커서(OWE-658). `init` 전이면 깜박이지 않는 블록.
pub fn terminal_cursor(cx: &App) -> krill_proto::screen::CursorStyle {
    cx.try_global::<Config>()
        .map_or_else(Default::default, |c| krill_proto::screen::CursorStyle {
            shape: c.settings.terminal_cursor_shape.to_shape(),
            blink: c.settings.terminal_cursor_blink,
        })
}

/// 원격 예측 로컬 에코 모드 및 스타일. `init` 전이면 `(Off, Underline)`.
#[must_use]
pub fn remote_predictive_echo(
    cx: &App,
) -> (
    krill_term::predict::PredictMode,
    krill_term::predict::PredictStyle,
) {
    cx.try_global::<Config>().map_or(
        (
            krill_term::predict::PredictMode::Off,
            krill_term::predict::PredictStyle::Underline,
        ),
        |c| {
            (
                c.settings.remote_predictive_echo.to_mode(),
                c.settings.remote_predictive_echo_style.to_style(),
            )
        },
    )
}

/// Option+키를 Meta(ESC+키)로 보낼지(OWE-658). `init` 전이면 false.
/// 자판 배열 조건은 macOS Option 전용이다. Windows·Linux의 Alt는 문자를 조합하지 않고
/// `AltGr`는 Ctrl+Alt로 따로 오므로, 자동 모드면 배열과 상관없이 Meta로 보낸다(#349).
pub fn option_as_meta(cx: &App) -> bool {
    let Some(config) = cx.try_global::<Config>() else {
        return false;
    };
    config.settings.option_as_meta
        || (config.settings.option_as_meta_auto
            && (!cfg!(target_os = "macos") || us_keyboard_layout(cx.keyboard_layout().id())))
}

fn us_keyboard_layout(id: &str) -> bool {
    matches!(
        id,
        "com.apple.keylayout.US" | "com.apple.keylayout.ABC" | "00000409" | "us"
    )
}

/// 선택을 마치면 바로 복사할지(OWE-658). `init` 전이면 false.
pub fn copy_on_select(cx: &App) -> bool {
    cx.try_global::<Config>()
        .is_some_and(|c| c.settings.copy_on_select)
}

/// 채팅 한도 리셋 뒤 자동 재개를 기본으로 예약할지. `init` 전이면 기본값 true.
pub fn chat_auto_continue_after_rate_limit(cx: &App) -> bool {
    cx.try_global::<Config>()
        .is_none_or(|c| c.settings.chat_auto_continue_after_rate_limit)
}

/// 한국어 설정 시 에이전트 생각 과정 자동 번역 켜기/끄기. `init` 전이면 기본값 true.
pub fn translate_thinking(cx: &App) -> bool {
    cx.try_global::<Config>()
        .is_none_or(|c| c.settings.translate_thinking)
}

/// 현재 UI 언어와 생각 번역 설정을 데몬 동기화용 `UiPrefs`로 돌려준다(Item #59).
pub fn effective_ui_prefs(cx: &App) -> krill_proto::control::UiPrefs {
    let system_language = cx
        .try_global::<Config>()
        .map_or_else(locale::system_language, |c| c.system_language);
    current(cx).effective_ui_prefs_with(system_language)
}

/// 채팅 턴 하단에 수정 파일·증감 줄 수 요약 카드를 표시할지. `init` 전이면 기본값 true.
pub fn native_chat_turn_diff_summary(cx: &App) -> bool {
    cx.try_global::<Config>()
        .is_none_or(|c| c.settings.native_chat_turn_diff_summary)
}

/// 완료된 최신 어시스턴트 응답 아래에 후속 프롬프트 제안 칩을 표시할지. `init` 전이면 기본값 true.
pub fn native_chat_prompt_suggestions(cx: &App) -> bool {
    cx.try_global::<Config>()
        .is_none_or(|c| c.settings.native_chat_prompt_suggestions)
}

/// 채팅 마크다운의 시각 코드 블록을 인라인 시각 카드로 렌더링할지. `init` 전이면 기본값 true.
pub fn native_chat_inline_visuals(cx: &App) -> bool {
    cx.try_global::<Config>()
        .is_none_or(|c| c.settings.native_chat_inline_visuals)
}

/// 재부팅·데몬 크래시 뒤 중단된 터미널 워커 대화를 자동 재개할지. `init` 전이면 기본값 false.
pub fn resume_work_on_restart(cx: &App) -> bool {
    cx.try_global::<Config>()
        .is_some_and(|c| c.settings.resume_work_on_restart)
}

/// 채팅 입력창에 프롬프트 캐시 카운트다운 배지를 표시할지. `init` 전이면 기본값 false.
pub fn prompt_cache_timer_enabled(cx: &App) -> bool {
    cx.try_global::<Config>()
        .is_some_and(|c| c.settings.prompt_cache_timer_enabled)
}

/// 프롬프트 캐시 TTL(밀리초). `init` 전이면 기본값 `300_000`(5분).
pub fn prompt_cache_ttl_ms(cx: &App) -> u64 {
    cx.try_global::<Config>()
        .map_or(DEFAULT_PROMPT_CACHE_TTL_MS, |c| {
            c.settings.prompt_cache_ttl_ms
        })
}

/// 사이드바 봇 섹션의 "봇 옵션". `init` 전이면 기본값.
pub fn bot_sidebar_view(cx: &App) -> krill_ui::bot_types::BotSidebarView {
    cx.try_global::<Config>()
        .map_or_else(Default::default, |c| krill_ui::bot_types::BotSidebarView {
            sort: c.settings.bot_sidebar_sort,
            hide_paused: c.settings.bot_sidebar_hide_paused,
            hide_sleeping_workers: c.settings.bot_sidebar_hide_sleeping_workers,
            selected_bots: c.settings.bot_sidebar_selected_bots.clone(),
            collapsed_folders: c.settings.bot_sidebar_collapsed_folders.clone(),
        })
}

/// "봇 옵션"을 바꾸고 `settings.toml`에 저장한다.
pub fn set_bot_sidebar_view(view: krill_ui::bot_types::BotSidebarView, cx: &mut App) {
    if cx.has_global::<Config>() && bot_sidebar_view(cx) != view {
        edit(cx, move |s| {
            s.bot_sidebar_sort = view.sort;
            s.bot_sidebar_hide_paused = view.hide_paused;
            s.bot_sidebar_hide_sleeping_workers = view.hide_sleeping_workers;
            s.bot_sidebar_selected_bots.clone_from(&view.selected_bots);
            s.bot_sidebar_collapsed_folders
                .clone_from(&view.collapsed_folders);
        });
    }
}

/// 봇 워크스페이스를 프로젝트에서 숨길지. `init` 전이면 기본값 true.
pub fn hide_bot_workspaces(cx: &App) -> bool {
    cx.try_global::<Config>()
        .is_none_or(|c| c.settings.hide_bot_workspaces)
}

pub fn set_hide_bot_workspaces(hide: bool, cx: &mut App) {
    if cx.has_global::<Config>() && current(cx).hide_bot_workspaces != hide {
        edit(cx, move |s| s.hide_bot_workspaces = hide);
    }
}

/// Whether the project list follows the focused session; true before `init`.
pub fn sidebar_follow_session(cx: &App) -> bool {
    cx.try_global::<Config>()
        .is_none_or(|c| c.settings.sidebar_follow_session)
}

pub fn set_sidebar_follow_session(follow: bool, cx: &mut App) {
    if cx.has_global::<Config>() && current(cx).sidebar_follow_session != follow {
        edit(cx, move |s| s.sidebar_follow_session = follow);
    }
}

/// 봇이 작업 중일 때 추가 메시지를 대기열에 넣을지(Orca `botQueueFollowUps`, 기본 false = Steer).
pub fn bot_queue_follow_ups(cx: &App) -> bool {
    cx.try_global::<Config>()
        .is_some_and(|c| c.settings.bot_queue_follow_ups)
}

pub fn set_bot_queue_follow_ups(queue: bool, cx: &mut App) {
    if cx.has_global::<Config>() && current(cx).bot_queue_follow_ups != queue {
        edit(cx, move |s| s.bot_queue_follow_ups = queue);
    }
}

/// 실행 중인 탭·칸을 닫기 전에 확인할지(OWE-872). `init` 전이면 기본값 true.
pub fn confirm_running_close(cx: &App) -> bool {
    cx.try_global::<Config>()
        .is_none_or(|c| c.settings.confirm_running_close)
}

/// 실행 중 닫기 확인을 켜고 끄고 `settings.toml`에 저장한다(OWE-872 '다시 묻지 않기'·설정 스위치).
pub fn set_confirm_running_close(enabled: bool, cx: &mut App) {
    if cx.has_global::<Config>() && current(cx).confirm_running_close != enabled {
        edit(cx, move |s| s.confirm_running_close = enabled);
    }
}

/// 기본 계정 전환 시 실행 중 세션 처리. `init` 전이면 기본값 `Ask`.
pub fn running_session_switch_policy(cx: &App) -> RunningSessionSwitchPolicy {
    cx.try_global::<Config>()
        .map_or_else(RunningSessionSwitchPolicy::default, |c| {
            c.settings.running_session_switch_policy
        })
}

/// 실행 중 세션 처리 방식을 바꾸고 `settings.toml`에 저장한다.
pub fn set_running_session_switch_policy(policy: RunningSessionSwitchPolicy, cx: &mut App) {
    if cx.has_global::<Config>() && current(cx).running_session_switch_policy != policy {
        edit(cx, move |s| s.running_session_switch_policy = policy);
    }
}

type AccountSwitchHandler = std::rc::Rc<
    dyn Fn(
        crate::hosts::HostId,
        krill_proto::usage::ProviderKind,
        String,
        &mut App,
    ) -> Option<bool>,
>;

#[derive(Default)]
struct AccountSwitchHosts(Vec<AccountSwitchHandler>);
impl gpui::Global for AccountSwitchHosts {}

/// 메인 창(`Shell`)을 기본 계정 전환 호스트로 등록한다. 설정의 계정 전환도 상태바와
/// 같은 실행 중 세션 정책을 따르게 한다. 콜백은 호스트가 해제됐으면 `None`,
/// 처리했으면 `Some(true)`, 건너뛰면 `Some(false)`.
pub fn register_account_switch_host(
    cx: &mut App,
    handler: impl Fn(
        crate::hosts::HostId,
        krill_proto::usage::ProviderKind,
        String,
        &mut App,
    ) -> Option<bool>
    + 'static,
) {
    cx.default_global::<AccountSwitchHosts>()
        .0
        .push(std::rc::Rc::new(handler));
}

fn dispatch_account_switch(
    host: &crate::hosts::HostId,
    provider: krill_proto::usage::ProviderKind,
    account_id: &str,
    cx: &mut App,
) -> bool {
    let handlers = cx
        .try_global::<AccountSwitchHosts>()
        .map(|h| h.0.clone())
        .unwrap_or_default();
    let mut gone = Vec::new();
    let mut handled = false;
    for (i, handler) in handlers.iter().enumerate().rev() {
        match handler(host.clone(), provider, account_id.to_owned(), cx) {
            Some(true) => {
                handled = true;
                break;
            }
            Some(false) => {}
            None => gone.push(i),
        }
    }
    if !gone.is_empty() && cx.has_global::<AccountSwitchHosts>() {
        // `gone`은 큰 인덱스부터 쌓이므로 앞 항목 위치가 밀리지 않는다.
        let list = &mut cx.global_mut::<AccountSwitchHosts>().0;
        for i in gone {
            if i < list.len() {
                list.remove(i);
            }
        }
    }
    handled
}

/// 해당 프로바이더를 하단 상태바에 표시할지 여부(기본 true).
#[must_use]
pub fn status_provider_visible(provider: krill_proto::usage::ProviderKind, cx: &App) -> bool {
    cx.try_global::<Config>()
        .is_none_or(|c| c.settings.status_provider_visible(provider))
}

/// 하단 상태바 프로바이더 표시 여부를 바꾸고 `settings.toml`에 저장한다.
pub fn set_status_provider_visible(
    provider: krill_proto::usage::ProviderKind,
    visible: bool,
    cx: &mut App,
) {
    edit_or_in_memory(cx, move |s| {
        s.set_status_provider_visible(provider, visible);
    });
    cx.refresh_windows();
    cx.defer(gpui::App::refresh_windows);
}

/// 알림 사운드 켜짐 여부. `init` 전이면 기본값 true.
pub fn notification_sound(cx: &App) -> bool {
    cx.try_global::<Config>()
        .is_none_or(|c| c.settings.notification_sound)
}

/// 설정 화면이나 명령에서 수동 업데이트 점검을 시작한다(MK-156).
pub fn trigger_manual_update_check(cx: &mut App) {
    use crate::updater::{CheckStatus, UpdateState, check_and_stage_current_app};
    let mut state = cx.try_global::<UpdateState>().cloned().unwrap_or_default();
    if matches!(state.status, CheckStatus::Checking) || state.restart.is_starting() {
        return;
    }
    state.status = CheckStatus::Checking;
    cx.set_global(state);
    cx.refresh_windows();

    let Some(dir) = state_dir(cx) else {
        let mut s = cx.try_global::<UpdateState>().cloned().unwrap_or_default();
        s.status = CheckStatus::Error(text::NO_STATE_DIR.get().to_owned());
        cx.set_global(s);
        cx.refresh_windows();
        return;
    };

    let work = cx.background_spawn(async move { check_and_stage_current_app(&dir) });
    cx.spawn(async move |cx| {
        let res = work.await;
        cx.update(|cx| {
            let mut next = cx.try_global::<UpdateState>().cloned().unwrap_or_default();
            if next.restart.is_starting() {
                return;
            }
            let automatic = current(cx).auto_restart_update;
            let mut restart = None;
            match res {
                Ok(CheckStatus::Ready(staged)) => {
                    next.restart = crate::updater::RestartStatus::Idle;
                    next.staged = Some(staged.clone());
                    next.status = CheckStatus::Ready(staged);
                    next.card_collapsed = false;
                    if automatic {
                        restart.clone_from(&next.staged);
                    }
                }
                Ok(status) => {
                    next.status = status;
                }
                Err(err) => {
                    // OWE-883: 영문 Display 대신 사용자용 문구를 보인다.
                    next.status = CheckStatus::Error(err.user_message());
                }
            }
            cx.set_global(next);
            cx.refresh_windows();
            if let Some(staged) = restart {
                restart_staged_update(staged, cx);
            }
        });
    })
    .detach();
}

/// Prepare the relauncher off the event loop, then use the application's durable quit action.
fn restart_staged_update(staged: crate::updater::StagedUpdate, cx: &mut App) {
    crate::updater::restart_staged_update(staged, cx);
}

/// `auto_rename_branch_from_work` 값을 상태 디렉터리의 비활성화 표식(`auto-rename-branch.disabled`)에 반영한다(OWE-737).
/// 기본값이 `true`이므로 켜져 있으면 파일을 지우고, 꺼져 있을 때만 빈 파일을 남긴다.
pub fn sync_auto_rename_file(dir: Option<&Path>, enabled: bool) {
    let Some(dir) = dir else { return };
    let path = dir.join(krill_proto::git::AUTO_RENAME_DISABLED_FLAG);
    if enabled {
        std::fs::remove_file(&path).ok();
    } else {
        if path.is_file() {
            return;
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        std::fs::write(&path, "").ok();
    }
}

/// `workspace_trust_preset_enabled` 값을 상태 디렉터리의 opt-in 표식(`workspace-trust-preset.enabled`)에 반영한다(OWE-737).
/// 기본값이 `false`이므로 동의 후 켜졌을 때만 빈 파일을 남기고, 꺼져 있으면 파일을 지운다.
pub fn sync_workspace_trust_file(dir: Option<&Path>, enabled: bool) {
    let Some(dir) = dir else { return };
    let path = dir.join(krill_proto::git::WORKSPACE_TRUST_PRESET_ENABLED_FLAG);
    if enabled {
        if path.is_file() {
            return;
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        std::fs::write(&path, "").ok();
    } else {
        std::fs::remove_file(&path).ok();
    }
}

impl crate::ui::TerminalThemeSource for Settings {
    fn terminal_use_separate_light_theme(&self) -> bool {
        self.terminal_use_separate_light_theme
    }

    fn terminal_theme_dark(&self) -> &str {
        &self.terminal_theme_dark
    }

    fn terminal_theme_light(&self) -> &str {
        &self.terminal_theme_light
    }

    fn terminal_custom_themes(&self) -> &[crate::ui::CustomTerminalTheme] {
        &self.terminal_custom_themes
    }
}

fn sync_ui_theme_settings(cx: &mut App) {
    let s = current(cx);
    crate::ui::set_theme_settings(
        crate::ui::UiThemeSettings {
            ui_theme_dark: s.ui_theme_dark,
            ui_theme_light: s.ui_theme_light,
            plugin_ui_theme_dark: s.plugin_ui_theme_dark.clone(),
            plugin_ui_theme_light: s.plugin_ui_theme_light.clone(),
            zoom: s.zoom(),
            editor_font_size: u16::from(s.editor_font_size()),
            terminal_use_separate_light_theme: s.terminal_use_separate_light_theme,
            terminal_theme_dark: s.terminal_theme_dark.clone(),
            terminal_theme_light: s.terminal_theme_light.clone(),
            terminal_custom_themes: s.terminal_custom_themes.clone(),
        },
        cx,
    );
}

/// Reapplies plugin themes, language packs, and keybindings after a daemon plugin snapshot arrives.
pub fn refresh_plugin_runtime(cx: &mut App) {
    if !cx.has_global::<Config>() {
        return;
    }
    let dir = cx.global::<Config>().dir.clone();
    let defaults = cx.global::<Config>().defaults.clone();
    let keys = dir
        .as_deref()
        .and_then(|d| std::fs::read_to_string(d.join(KEYS_FILE)).ok())
        .and_then(|raw| Keys::parse(&raw).ok())
        .unwrap_or_default();
    if let Ok(rebound) = bindings(defaults, &keys, cx) {
        cx.clear_key_bindings();
        cx.bind_keys(rebound);
    }
    sync_ui_theme_settings(cx);
    cx.defer(apply);
}

/// 시스템 외관 변경은 System 선택일 때 외관을 따르고, Dark/Light 고정 선택일 때는 고정 모드를 유지한다.
pub fn system_appearance_changed(appearance: gpui::WindowAppearance, cx: &mut App) {
    sync_ui_theme_settings(cx);
    match current(cx).theme {
        ThemeChoice::System => cx.defer(move |cx| crate::ui::apply(appearance.into(), cx)),
        ThemeChoice::Dark => cx.defer(|cx| crate::ui::apply(ThemeMode::Dark, cx)),
        ThemeChoice::Light => cx.defer(|cx| crate::ui::apply(ThemeMode::Light, cx)),
    }
}

/// 현재 설정을 테마와 열린 모든 창의 rem 크기에 반영한다. 액션·클릭 처리 중에는 그 창이 빌려져 있어
/// `update`가 실패하므로 호출자는 `cx.defer`로 부른다.
#[derive(Clone, Copy, PartialEq, Eq)]
struct AppliedAppearanceKey {
    theme: ThemeChoice,
    language: Language,
    zoom_bits: u32,
    editor_font_size: u8,
    ui_theme_dark: crate::ui::DarkUiTheme,
    ui_theme_light: crate::ui::LightUiTheme,
    terminal_font_size: u8,
    terminal_font_weight: u16,
    terminal_font_weight_bold: u16,
    terminal_line_height_bits: u32,
    terminal_cell_width_bits: u32,
    terminal_font_ligatures: bool,
    terminal_opacity_pct: u8,
    window_style: WindowStyle,
    window_blur: bool,
    unfocused_pane_veil_bits: u32,
    plugin_appearance_hash: u64,
}

#[derive(Default)]
struct AppliedAppearance(Option<AppliedAppearanceKey>);
impl Global for AppliedAppearance {}

fn apply(cx: &mut App) {
    sync_ui_theme_settings(cx);
    crate::alert::sync_settings(cx);
    let s = current(cx);
    let system_language = cx
        .try_global::<Config>()
        .map_or_else(locale::system_language, |c| c.system_language);
    let resolved_language = s.resolved_language_with(system_language);
    if !cx.has_global::<AppliedAppearance>() {
        cx.set_global(AppliedAppearance::default());
    }
    let previous = cx.global::<AppliedAppearance>().0;
    crate::plugins::sync_selected_language_pack(s.plugin_language_pack.as_deref(), cx);
    let plugin_appearance_hash = {
        use std::hash::{Hash as _, Hasher as _};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        s.plugin_ui_theme_dark.hash(&mut h);
        s.plugin_ui_theme_light.hash(&mut h);
        s.plugin_language_pack.hash(&mut h);
        let snap_rev = cx
            .try_global::<crate::plugins::PluginState>()
            .map_or(0, |st| st.snapshot.revision);
        snap_rev.hash(&mut h);
        h.finish()
    };
    let next = AppliedAppearanceKey {
        theme: s.theme,
        language: resolved_language,
        zoom_bits: s.zoom().to_bits(),
        editor_font_size: s.editor_font_size(),
        ui_theme_dark: s.ui_theme_dark,
        ui_theme_light: s.ui_theme_light,
        terminal_font_size: s.terminal_font_size(),
        terminal_font_weight: s.terminal_font_weight(),
        terminal_font_weight_bold: s.terminal_font_weight_bold(),
        terminal_line_height_bits: s.terminal_line_height().to_bits(),
        terminal_cell_width_bits: s.terminal_cell_width().to_bits(),
        terminal_font_ligatures: s.terminal_font_ligatures,
        terminal_opacity_pct: s.terminal_opacity_pct(),
        window_style: s.window_style,
        window_blur: s.window_blur,
        unfocused_pane_veil_bits: s.unfocused_pane_veil().to_bits(),
        plugin_appearance_hash,
    };
    cx.global_mut::<AppliedAppearance>().0 = Some(next);
    let language_changed = previous.is_none_or(|p| p.language != next.language);
    let blur_changed = previous.is_none_or(|p| {
        effective_window_blur_for(p.window_style, p.window_blur)
            != effective_window_blur_for(next.window_style, next.window_blur)
            || p.window_style != next.window_style
            || p.window_blur != next.window_blur
    });
    let appearance_changed = previous.is_none_or(|p| p != next);
    if language_changed {
        crate::i18n::set_language(resolved_language, cx);
        crate::menu_bar::refresh_language(cx);
    }
    if !language_changed && !appearance_changed {
        return;
    }
    let mode = match s.theme {
        ThemeChoice::Light => ThemeMode::Light,
        ThemeChoice::Dark => ThemeMode::Dark,
        ThemeChoice::System => cx.window_appearance().into(),
    };
    crate::ui::apply(mode, cx);
    let rem = px(BASE_REM * s.zoom());
    let bg_appearance =
        window_background_appearance(effective_window_blur_for(s.window_style, s.window_blur));
    for w in cx.windows() {
        w.update(cx, |_, window, _| {
            window.set_rem_size(rem);
            if blur_changed {
                window.set_background_appearance(bg_appearance);
            }
            window.refresh();
        })
        .ok();
    }
}

/// 설정을 고쳐 바로 적용하고 `settings.toml`에 쓴다. 디스크의 유효한 최신 파일을
/// 바탕으로 변경을 적용해 1초 폴링 전 외부 편집이 메모리 설정으로 덮어쓰기되지 않게 한다.
/// 디스크 파일이 손상됐거나 읽을 수 없으면 쓰지 않고 오류만 남긴다.
pub fn edit(cx: &mut App, f: impl Fn(&mut Settings) + Send + 'static) {
    let c = cx.global::<Config>();
    let Some(dir) = c.dir.clone() else {
        cx.global_mut::<Config>().error = Some(text::NO_STATE_DIR.get().into());
        return;
    };
    let before = (*c.settings).clone();
    let mut next = before.clone();
    f(&mut next);
    let c = cx.global_mut::<Config>();
    c.revision = next_revision();
    let revision = c.revision;
    let epoch = c.epoch;
    c.settings = next.into();
    c.error = None;
    sync_ui_theme_settings(cx);
    cx.defer(apply);
    let work = background_file_io(cx, move || persist_settings_edit(&dir, f));
    cx.spawn(async move |cx| {
        let result = work.await;
        cx.update(|cx| {
            let c = cx.global_mut::<Config>();
            if c.epoch != epoch {
                return;
            }
            if let Ok((settings, _)) = &result {
                c.durable = settings.clone();
            }
            if c.revision != revision {
                return;
            }
            c.initial_loaded = true;
            match result {
                Ok((settings, stamp)) => {
                    c.settings = settings.into();
                    c.stamp[0] = stamp;
                }
                Err(error) => {
                    c.settings = c.durable.clone().into();
                    let notice = match error {
                        PersistSettingsError::InvalidSettings => {
                            format!("{SETTINGS_FILE}: {}", text::INVALID_SETTINGS.get())
                        }
                        PersistSettingsError::Io(io_err) => {
                            tracing::warn!(
                                file = SETTINGS_FILE,
                                error = %io_err,
                                "failed to persist settings"
                            );
                            format!("{SETTINGS_FILE}: {}", text::IO_GENERIC.get())
                        }
                    };
                    c.error = Some(notice.into());
                }
            }
            sync_ui_theme_settings(cx);
            cx.defer(apply);
        });
    })
    .detach();
}

#[derive(Debug)]
enum PersistSettingsError {
    InvalidSettings,
    Io(std::io::Error),
}

fn persist_settings_edit(
    dir: &Path,
    edit: impl Fn(&mut Settings),
) -> Result<(Settings, Option<SystemTime>), PersistSettingsError> {
    let path = dir.join(SETTINGS_FILE);
    let base = match std::fs::read_to_string(&path) {
        Ok(body) => {
            Settings::parse(&body).map_err(|_| PersistSettingsError::InvalidSettings)?;
            Some(body)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(PersistSettingsError::Io(error)),
    };
    let mut settings = base
        .as_deref()
        .map(Settings::parse)
        .transpose()
        .map_err(|_| PersistSettingsError::InvalidSettings)?
        .unwrap_or_default();
    edit(&mut settings);
    save_settings(&path, &settings, base.as_deref()).map_err(PersistSettingsError::Io)?;
    sync_auto_rename_file(Some(dir), settings.auto_rename_branch_from_work);
    sync_workspace_trust_file(Some(dir), settings.workspace_trust_preset_enabled);
    Ok((settings, modified(&path)))
}

/// 가져온 터미널 테마 메뉴. 고르면 터미널 색만 바꾼다.
fn imported_theme_items(
    mut menu: gpui_component::menu::PopupMenu,
    themes: &[(String, String)],
    selected: &str,
    mode: ThemeMode,
) -> gpui_component::menu::PopupMenu {
    use gpui_component::menu::PopupMenuItem;
    menu = menu.scrollable(true).max_h(px(360.));
    for (name, selection) in themes.iter().cloned() {
        let checked = selection == selected;
        menu = menu.item(
            PopupMenuItem::new(name)
                .checked(checked)
                .on_click(move |_, _, cx| {
                    let selection = selection.clone();
                    edit(cx, move |s| {
                        s.select_terminal_theme(mode, selection.clone());
                    });
                }),
        );
    }
    menu
}

/// Ghostty·Warp 터미널 테마를 settings.toml로 가져오고 결과 문구를 돌려준다.
pub fn import_terminal_themes(cx: &mut App) -> gpui::Task<String> {
    let revision = cx.try_global::<Config>().map(|config| config.revision);
    let found = cx.background_spawn(async {
        (
            crate::ui::discover_and_import_ghostty(),
            crate::ui::discover_and_import_warp_themes(),
        )
    });
    cx.spawn(async move |cx| {
        let (ghostty, warp) = found.await;
        cx.update(|cx| {
            let select = cx.try_global::<Config>().map(|config| config.revision) == revision;
            let count = ghostty.custom_themes.len() + warp.themes.len();
            let has_any = count > 0
                || ghostty.found
                || ghostty.dark_theme.is_some()
                || ghostty.light_theme.is_some();
            if !has_any {
                return text::TERMINAL_THEME_IMPORT_NONE.get().to_owned();
            }
            edit(cx, move |s| {
                crate::ui::merge_custom_themes(
                    &mut s.terminal_custom_themes,
                    ghostty.custom_themes.clone(),
                );
                crate::ui::merge_custom_themes(&mut s.terminal_custom_themes, warp.themes.clone());
                if select && let Some(dark) = ghostty.dark_theme.clone() {
                    s.terminal_theme_dark = dark;
                }
                if select && let Some(light) = ghostty.light_theme.clone() {
                    s.terminal_theme_light = light;
                }
                if select && let Some(separate) = ghostty.use_separate_light_theme {
                    s.terminal_use_separate_light_theme = separate;
                }
            });
            text::TERMINAL_THEME_IMPORTED_OK.format(&[("count", &count.max(1).to_string())])
        })
    })
}

/// Select the UI language, apply it to open windows, and persist it in settings.toml.
pub fn set_language(language: impl Into<LanguageChoice>, cx: &mut App) {
    let choice = language.into();
    edit(cx, move |settings| settings.language = choice);
}

/// 손상 파일을 덮어쓰지 않는다. 완성된 임시 파일만 같은 디렉터리에서 원자 교체한다.
///
/// `base`는 [`edit`]이 읽은 디스크 원문이다. 저장 직전 다시 읽은 원문과 다르면
/// 외부 편집이 낀 것이므로 덮어쓰지 않고 오류를 낸다(AS-07 lost-update 방지).
fn save_settings(path: &Path, settings: &Settings, base: Option<&str>) -> std::io::Result<()> {
    use std::io;
    let _document_lock = krill_proto::config_document::lock_toml(path)?;

    let body = match std::fs::read_to_string(path) {
        Ok(body) => {
            Settings::parse(&body).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            if base != Some(body.as_str()) {
                return Err(io::Error::other(text::SETTINGS_CONFLICT.get()));
            }
            if has_legacy_zoom(&body) && (settings.zoom() - 1.0).abs() < f32::EPSILON {
                let mut temp = settings.clone();
                temp.zoom = 0.0;
                let step1 = krill_proto::config_document::edit_toml_aliases(
                    &body,
                    &temp,
                    &[("awake", "keep_awake"), ("zoom", "ui_zoom")],
                )?;
                krill_proto::config_document::edit_toml_aliases(
                    &step1,
                    settings,
                    &[("awake", "keep_awake"), ("zoom", "ui_zoom")],
                )?
            } else {
                krill_proto::config_document::edit_toml_aliases(
                    &body,
                    settings,
                    &[("awake", "keep_awake"), ("zoom", "ui_zoom")],
                )?
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if base.is_some() {
                return Err(io::Error::other(text::SETTINGS_CONFLICT.get()));
            }
            settings.to_toml()
        }
        Err(e) => return Err(e),
    };
    krill_proto::os::write_atomic_0600(path, body.as_bytes())
}

fn read_agents_file(path: &Path) -> Result<(Option<String>, krill_proto::agent::Agents), String> {
    let user = match std::fs::read_to_string(path) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.to_string()),
    };
    let agents = krill_proto::agent::Agents::load(user.as_deref()).map_err(|e| e.to_string())?;
    Ok((user, agents))
}

fn mutate_agents_toml<R>(
    dir: &Path,
    f: impl FnOnce(Option<&str>, &krill_proto::agent::Agents) -> Result<(Option<String>, R), String>,
) -> Result<R, String> {
    let path = dir.join(krill_proto::agent::FILE_NAME);
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let _lock = krill_proto::config_document::lock_toml(&path).map_err(|e| e.to_string())?;
    let (user, agents) = read_agents_file(&path)?;
    let (body, out) = f(user.as_deref(), &agents)?;
    if let Some(body) = body {
        // krilld가 읽는 도중 반쯤 쓴 파일을 보지 않게 원자 교체한다(AS-08).
        krill_proto::os::write_atomic_0600(&path, body.as_bytes()).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

fn read_agents_cache(
    dir: &Path,
) -> (
    (Option<SystemTime>, Option<String>),
    std::sync::Arc<krill_proto::agent::Agents>,
) {
    let path = dir.join(krill_proto::agent::FILE_NAME);
    let body = std::fs::read_to_string(&path).ok();
    let parsed =
        std::sync::Arc::new(krill_proto::agent::Agents::load(body.as_deref()).unwrap_or_default());
    ((modified(&path), body), parsed)
}

/// 에이전트 카드의 실행 명령어·추가 인자·환경변수를 `agents.toml`의 `[agent.<id>]`에 쓴다.
// ponytail: 인자 따옴표·이스케이프 미지원(공백 분리). 공백 든 인자가 필요하면 agents.toml을 직접 고친다.
fn save_agent_profile_with_command(
    dir: &Path,
    id: &str,
    command: Option<&str>,
    args: &str,
    env: &str,
) -> Result<(), String> {
    let env = krill_proto::agent::parse_env_lines(env)
        .map_err(|line| text::AGENT_ENV_BAD_LINE.format(&[("line", &line.to_string())]))?;
    let next_cmd = match command {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(text::AGENT_CMD_EMPTY.get().to_owned());
            }
            Some(trimmed.to_owned())
        }
        None => None,
    };
    mutate_agents_toml(dir, |user, agents| {
        let mut profile = agents
            .resolve(id)
            .map(|(_, p)| p.clone())
            .ok_or_else(|| format!("{id}: unknown agent"))?;
        if let Some(cmd) = next_cmd {
            profile.launch = std::iter::once(cmd)
                .chain(args.split_whitespace().map(str::to_owned))
                .collect();
        } else {
            profile.launch.truncate(1);
            profile
                .launch
                .extend(args.split_whitespace().map(str::to_owned));
        }
        profile.env = env;
        let body = krill_proto::agent::set_user_profile(user, id, &profile)?;
        Ok((Some(body), ()))
    })
}

/// 에이전트 카드의 추가 인자·환경변수를 `agents.toml`의 `[agent.<id>]`에 쓴다(OWE-657). 인자는 공백으로
/// 나누고 실행 프로그램(`launch[0]`)은 유지한다. 환경변수에 잘못된 줄이 있으면 쓰지 않는다.
#[cfg(all(test, unix))]
fn save_agent_profile(dir: &Path, id: &str, args: &str, env: &str) -> Result<(), String> {
    save_agent_profile_with_command(dir, id, None, args, env)
}

/// 큐레이션 프리셋 에이전트를 `agents.toml`에 추가한다. 이미 설정되어 있으면 그대로 둔다.
fn add_preset_agent_profile(dir: &Path, id: &str) -> Result<(), String> {
    let preset = krill_proto::agent::preset_profiles()
        .get(id)
        .cloned()
        .ok_or_else(|| format!("{id}: unknown preset agent"))?;
    mutate_agents_toml(dir, |user, agents| {
        if agents.profiles.contains_key(id) {
            return Ok((None, ()));
        }
        let body = krill_proto::agent::set_user_profile(user, id, &preset)?;
        Ok((Some(body), ()))
    })
}

/// 사용자 정의 에이전트를 `agents.toml`의 `[agent.<id>]`에 등록한다.
fn add_custom_agent_profile(
    dir: &Path,
    raw_id: &str,
    name: &str,
    command: &str,
    env: &str,
) -> Result<(String, String), String> {
    let id = krill_proto::agent::validate_custom_agent_id(raw_id)
        .map_err(|_| text::AGENTS_CUSTOM_BAD_ID.get().to_owned())?;
    let launch: Vec<String> = command.split_whitespace().map(str::to_owned).collect();
    if launch.is_empty() {
        return Err(text::AGENT_CMD_EMPTY.get().to_owned());
    }
    let env = krill_proto::agent::parse_env_lines(env)
        .map_err(|line| text::AGENT_ENV_BAD_LINE.format(&[("line", &line.to_string())]))?;
    let display_name = {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            id.clone()
        } else {
            trimmed.to_owned()
        }
    };
    mutate_agents_toml(dir, |user, agents| {
        if agents.profiles.contains_key(&id) {
            return Err(text::AGENTS_CUSTOM_EXISTS.format(&[("id", &id)]));
        }
        let profile = krill_proto::agent::Profile {
            name: display_name.clone(),
            launch,
            yolo_args: Vec::new(),
            install: String::new(),
            install_windows: String::new(),
            env,
        };
        let body = krill_proto::agent::set_user_profile(user, &id, &profile)?;
        Ok((Some(body), (id, display_name)))
    })
}

/// 내장 에이전트를 제외한 사용자·프리셋 프로필을 `agents.toml`에서 제거한다.
fn remove_agent_profile_from_disk(dir: &Path, id: &str) -> Result<(), String> {
    if builtin_agents().profiles.contains_key(id) {
        return Err(format!("{id}: built-in agent cannot be removed"));
    }
    mutate_agents_toml(dir, |user, _| {
        let body = krill_proto::agent::remove_user_profile(user, id)?;
        Ok((Some(body), ()))
    })
}

/// 파일을 시스템 편집기로 연다. 없으면 `template`로 만든다.
fn open_file(name: &str, template: &str, cx: &mut App) {
    let Some(dir) = cx.try_global::<Config>().and_then(|c| c.dir.clone()) else {
        return;
    };
    let path = dir.join(name);
    let template = template.to_owned();
    let name = name.to_owned();
    let work = background_file_io(cx, move || {
        if !path.exists() {
            std::fs::create_dir_all(&dir).ok();
            if name == SETTINGS_FILE {
                krill_proto::os::write_atomic_0600(&path, template.as_bytes()).ok();
            } else {
                std::fs::write(&path, template).ok();
            }
        }
        path
    });
    cx.spawn(async move |cx| {
        let path = work.await;
        cx.update(|cx| crate::file_format::open_local_with_system(&path, cx));
    })
    .detach();
}

/// 메인 워크스페이스 창(`Shell`)이 설정 페이지를 인앱 뷰로 열거나 닫을 때 쓰는 명령(Orca `activeView === 'settings'` 패리티).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostCommand {
    Open {
        tab: AdminTab,
        window: Option<gpui::AnyWindowHandle>,
    },
    Close {
        window: gpui::AnyWindowHandle,
        view: Option<gpui::EntityId>,
    },
}

type HostHandler = std::rc::Rc<dyn Fn(HostCommand, &mut App) -> Option<bool>>;

struct HostRegistry {
    handlers: Vec<HostHandler>,
}

impl Global for HostRegistry {}

/// 메인 워크스페이스 창(`Shell`)을 설정 페이지 호스트로 등록한다.
/// 콜백은 호스트 엔티티가 이미 해제됐으면 `None`, 이 창이 처리했으면 `Some(true)`, 건너뛰면 `Some(false)`를 돌려준다.
pub fn register_host(
    cx: &mut App,
    handler: impl Fn(HostCommand, &mut App) -> Option<bool> + 'static,
) {
    let handler: HostHandler = std::rc::Rc::new(handler);
    if cx.has_global::<HostRegistry>() {
        cx.global_mut::<HostRegistry>().handlers.push(handler);
    } else {
        cx.set_global(HostRegistry {
            handlers: vec![handler],
        });
    }
}

fn dispatch_host(cmd: HostCommand, cx: &mut App) -> bool {
    let Some(mut handlers) = cx.try_global::<HostRegistry>().map(|r| r.handlers.clone()) else {
        return false;
    };
    let mut handled = false;
    for i in (0..handlers.len()).rev() {
        let Some(handler) = handlers.get_mut(i) else {
            continue;
        };
        match handler(cmd, cx) {
            Some(true) => {
                handled = true;
                break;
            }
            Some(false) => {}
            None => {
                handlers.remove(i);
            }
        }
    }
    if cx.has_global::<HostRegistry>() {
        cx.global_mut::<HostRegistry>().handlers = handlers;
    }
    handled
}

/// 인앱 설정 호스트(`Shell`)가 있으면 워크스페이스로 돌아가고, 단독 설정 창이면 창을 닫는다.
pub fn close_settings_page(window: &mut Window, cx: &mut App) {
    close_settings_page_for(None, window, cx);
}

fn close_settings_page_for(view: Option<gpui::EntityId>, window: &mut Window, cx: &mut App) {
    if !dispatch_host(
        HostCommand::Close {
            window: window.window_handle(),
            view,
        },
        cx,
    ) {
        window.remove_window();
    }
}

pub fn open_window(cx: &mut App) {
    // OWE-860: ⌘, 재입력 시 이미 열린 설정 창은 현재 탭을 유지한 채 앞으로만 가져온다(모양 탭 강제 초기화 없음).
    if let Some(handle) = cx
        .windows()
        .into_iter()
        .find_map(|w| w.downcast::<SettingsView>())
    {
        cx.defer(move |cx| {
            handle
                .update(cx, |_, window, _| window.activate_window())
                .ok();
        });
        return;
    }
    open_window_at_tab(AdminTab::Appearance, cx);
}

/// 프로젝트 메뉴가 고른 저장소. 프로젝트 페이지가 처음 그려질 때 가져간다.
struct PendingProject(Option<String>);

impl gpui::Global for PendingProject {}

/// 프로젝트 설정 페이지를 해당 저장소로 연다.
pub fn open_project_settings(repo: &Path, cx: &mut App) {
    cx.set_global(PendingProject(Some(repo.display().to_string())));
    open_window_at_tab(AdminTab::Project, cx);
}

pub fn open_window_at_tab(tab: AdminTab, cx: &mut App) {
    if let Some(handle) = cx
        .windows()
        .into_iter()
        .find_map(|w| w.downcast::<SettingsView>())
    {
        cx.defer(move |cx| {
            handle
                .update(cx, |view, window, cx| {
                    view.set_tab(tab, cx);
                    window.activate_window();
                })
                .ok();
        });
        return;
    }
    let opened_in_host = cx.active_window().is_some_and(|w| {
        dispatch_host(
            HostCommand::Open {
                tab,
                window: Some(w),
            },
            cx,
        )
    }) || dispatch_host(HostCommand::Open { tab, window: None }, cx);
    if opened_in_host {
        cx.defer(apply);
        return;
    }
    if cx
        .open_window(window_options(cx), move |_, cx| {
            cx.new(|cx| {
                let mut v = SettingsView::new(cx);
                v.tab = tab;
                SettingsView::sync_recording_paused(cx);
                v
            })
        })
        .is_err()
    {
        tracing::warn!("settings window creation failed");
    }
    cx.defer(apply);
}

/// 설정 창 옵션. 제목 표시줄은 투명하게 두고 테마 색 제목 띠를 직접 그린다(다크 테마에서 흰 시스템 제목 표시줄 방지).
fn window_options(cx: &App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(1100.), px(740.)),
            cx,
        ))),
        titlebar: Some(crate::ui::titlebar(text::TITLE.get())),
        app_owns_titlebar_drag: crate::ui::APP_OWNS_TITLEBAR_DRAG,
        ..Default::default()
    }
}

pub use krill_ui::admin_tab::{AdminTab, TabIcons};

fn settings_nav_tab(tab: AdminTab, selected: bool) -> gpui::Stateful<gpui::Div> {
    let selector = tab.selector();
    div()
        .id(selector)
        .debug_selector(move || selector.into())
        .role(gpui::Role::Tab)
        .aria_label(tab.label())
        .aria_selected(selected)
        .tab_index(0)
}

fn has_valid_reset(resets_at: Option<&str>) -> Option<&str> {
    let s = resets_at?.trim();
    if s.is_empty() || s == "0" {
        return None;
    }
    if let Ok(n) = s.parse::<i64>()
        && n <= 0
    {
        return None;
    }
    Some(s)
}

/// OWE-652: `resets_at` 분류(순수 함수). epoch 초 문자열 또는 RFC 3339
/// (`YYYY-MM-DDTHH:MM:SS[.frac][Z|±HH:MM]`)를 `now_secs`(epoch 초)와 비교한다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetDue {
    /// 앞으로 리셋됨. 남은 초.
    Future(u64),
    /// 리셋 시각이 지남(리셋 시각 ≤ 현재).
    Stale,
    /// 빈 값·0·음수·파싱 실패(표시 숨김).
    Unknown,
}

/// OWE-652: `resets_at`을 상대 시각으로 분류한다. `now_secs`를 주입받아 테스트한다.
#[must_use]
pub fn classify_reset(resets_at: &str, now_secs: u64) -> ResetDue {
    let Some(epoch) = parse_reset_epoch_secs(resets_at.trim()) else {
        return ResetDue::Unknown;
    };
    if epoch <= now_secs {
        ResetDue::Stale
    } else {
        ResetDue::Future(epoch.saturating_sub(now_secs))
    }
}

/// 공용 파서를 써 데몬과 같은 리셋 시각을 표시한다(OWE-709).
/// UI는 epoch 0·음수를 계속 숨긴다.
fn parse_reset_epoch_secs(s: &str) -> Option<u64> {
    u64::try_from(krill_proto::time::parse_reset_epoch(s)?)
        .ok()
        .filter(|epoch| *epoch > 0)
}

/// OWE-652: `resets_at`의 상대 시각 꼬리표(앞의 " · " 제외). 미래면 카운트다운,
/// 과거면 '갱신 필요', 모르면 None(숨김).
#[must_use]
pub fn relative_reset_suffix(resets_at: Option<&str>, now_secs: u64) -> Option<String> {
    let ts = has_valid_reset(resets_at)?;
    match classify_reset(ts, now_secs) {
        ResetDue::Unknown => None,
        ResetDue::Stale => Some(text::ACCOUNT_USAGE_RESET_STALE.get().to_owned()),
        ResetDue::Future(left) => Some(format_reset_countdown(left)),
    }
}

/// 창(`Window`)의 `resets_at`을 현재 시각 기준 상대 시각 문자열로 포맷한다.
#[must_use]
pub fn window_reset_suffix(win: Option<&krill_proto::usage::Window>) -> Option<String> {
    let ts = win.and_then(|w| has_valid_reset(w.resets_at.as_deref()))?;
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    relative_reset_suffix(Some(ts), now_secs)
}

fn format_reset_countdown(left_secs: u64) -> String {
    if left_secs < 60 {
        return text::ACCOUNT_USAGE_RESET_SOON.get().to_owned();
    }
    let minutes = left_secs / 60;
    if minutes < 60 {
        return text::ACCOUNT_USAGE_RESET_M.format(&[("m", &minutes.to_string())]);
    }
    let hours = minutes / 60;
    if hours < 24 {
        return text::ACCOUNT_USAGE_RESET_HM.format(&[
            ("h", &hours.to_string()),
            ("m", &(minutes % 60).to_string()),
        ]);
    }
    text::ACCOUNT_USAGE_RESET_DH.format(&[
        ("d", &(hours / 24).to_string()),
        ("h", &(hours % 24).to_string()),
    ])
}

/// 계정 카드의 제목·보조 줄. 시스템 기본값(호스트) 계정은 `시스템 기본값[: 이메일]`과 안내문, 저장된 계정은 이메일(없으면 라벨)과 프로필 경로.
#[must_use]
pub fn account_heading(acc: &krill_proto::usage::AccountInfo) -> (String, String) {
    let email = acc.email.as_deref().filter(|s| !s.is_empty());
    if acc.host_default {
        (
            email.map_or_else(
                || text::SYSTEM_DEFAULT.get().to_owned(),
                |email| text::SYSTEM_DEFAULT_EMAIL.format(&[("email", email)]),
            ),
            text::SYSTEM_DEFAULT_DESC.format(&[("provider", acc.provider.display_name())]),
        )
    } else if crate::accounts::orca_managed(acc) {
        (
            email.unwrap_or(&acc.label).to_owned(),
            text::ACCOUNT_ORCA_MANAGED.get().to_owned(),
        )
    } else {
        (
            email.unwrap_or(&acc.label).to_owned(),
            acc.profile_dir.clone(),
        )
    }
}

fn account_has_retryable_switch_failure(
    snapshot: &krill_proto::usage::AccountsSnapshot,
    account_id: &str,
) -> bool {
    snapshot.details.handoffs.iter().any(|handoff| {
        handoff.account_id == account_id
            && matches!(
                handoff.outcome(),
                krill_proto::usage::HandoffOutcome::RetryableFailure { .. }
            )
    })
}

/// 계정의 5h/7d 사용량 문자열을 포맷한다. `resets_at`이 있으면 상대 시각 꼬리표를 덧붙인다.
pub fn format_account_usage(usage: &krill_proto::usage::Snapshot) -> String {
    if usage.is_empty() {
        return text::ACCOUNT_USAGE_EMPTY.get().to_owned();
    }
    let mut out = crate::accounts::display::summary(usage, crate::accounts::display::now());
    let reset_ts = usage
        .five_hour
        .as_ref()
        .and_then(|w| has_valid_reset(w.resets_at.as_deref()))
        .or_else(|| {
            usage
                .seven_day
                .as_ref()
                .and_then(|w| has_valid_reset(w.resets_at.as_deref()))
        });
    if let Some(ts) = reset_ts {
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        if let Some(suffix) = relative_reset_suffix(Some(ts), now_secs) {
            out.push_str(" · ");
            out.push_str(&suffix);
        }
    }
    out
}

/// 에이전트 ID별 상태 감지 훅 설정 파일 경로와 설치 대상을 돌려준다.
#[must_use]
pub fn agent_hook_target_path(
    agent_id: &str,
    home: &Path,
) -> Option<(PathBuf, krill_proto::hook_install::TargetAgent)> {
    use krill_proto::agent::hooks::Agent;
    use krill_proto::hook_install::TargetAgent;
    match krill_proto::agent::canonical_id(agent_id) {
        "claude" => Some((
            home.join(".claude").join("settings.json"),
            TargetAgent::Claude,
        )),
        "codex" => Some((
            home.join(".codex").join("config.toml"),
            TargetAgent::Other(Agent::Codex),
        )),
        "agy" => Some((
            home.join(".gemini").join("config").join("hooks.json"),
            TargetAgent::Other(Agent::Agy),
        )),
        "cursor" => Some((
            home.join(".cursor").join("hooks.json"),
            TargetAgent::Other(Agent::Cursor),
        )),
        "opencode" | "opencode2" => Some((
            krill_proto::user_dirs::opencode_plugin(&home.join(".config/opencode")),
            TargetAgent::Other(Agent::OpenCode),
        )),
        "pi" => Some((
            krill_proto::agent::hooks::pi_extension_path(&home.join(".pi/agent")),
            TargetAgent::Other(Agent::Pi),
        )),
        _ => None,
    }
}

/// 지정한 홈·상태 디렉터리 기준으로 에이전트 상태 감지 훅을 설치한다.
pub fn install_agent_hook_at(
    agent_id: &str,
    home: &Path,
    state: &Path,
) -> std::io::Result<PathBuf> {
    let (target_path, target_agent) = agent_hook_target_path(agent_id, home)
        .ok_or_else(|| std::io::Error::other(format!("unsupported agent: {agent_id}")))?;
    let staged = crate::onboarding::staged_krill(home);
    // Windows 설치본은 사본을 만들지 않는다(onboarding `stage_binaries`). 번들의 krill을 그대로 쓴다.
    let bundled = krill_proto::daemon::sibling_exe("krill")
        .ok()
        .filter(|krill| crate::onboarding::in_app_bundle(krill))
        .map(|krill| krill_proto::os::shell_path(&krill));
    let exe = match &bundled {
        Some(krill) => krill.as_path(),
        None if staged.is_file() => staged.as_path(),
        None => Path::new("krill"),
    };
    install_hook_file_with_exe(&target_path, target_agent, state, exe)
}

/// 내장 스킬 전체를 지원 에이전트 스킬 디렉터리에 한 번에 설치한다.
#[must_use]
pub fn install_all_skills_at(home: &Path) -> Vec<String> {
    let report = krill_proto::orchestration::sync_builtin_skills_at(home);
    if !report.failures.is_empty() {
        tracing::warn!(
            count = report.failures.len(),
            "built-in skill synchronization skipped targets"
        );
    }
    if !report.busy.is_empty() {
        // 앱 시작과 krilld 세션 복원이 같은 폴더를 동시에 맞추는 예상된 경합이다. 잠금을 쥔 쪽이 같은 묶음을 쓴다.
        tracing::debug!(
            count = report.busy.len(),
            "built-in skill synchronization deferred to the running installer"
        );
    }
    report
        .installed
        .iter()
        .map(|path| path.display().to_string())
        .collect()
}

/// 모든 지원 에이전트 상태 감지 훅과 내장 스킬을 원클릭으로 일괄 설치한다.
/// (`codex`는 외부 `codex app-server` 프로세스 왕복이 필요해 UI 스레드를 막지 않도록 호출부 백그라운드에서 처리한다.)
#[must_use]
pub fn setup_all_agents_and_skills_at(home: &Path, state: &Path) -> Vec<String> {
    let mut summary = Vec::new();
    for agent_id in ["claude", "agy", "cursor", "opencode", "pi"] {
        if let Ok(path) = install_agent_hook_at(agent_id, home, state) {
            summary.push(path.display().to_string());
        }
    }
    let skills = install_all_skills_at(home);
    summary.extend(skills);
    krill_proto::orchestration::ensure_agent_desktop_installed(home, None).ok();
    summary
}

/// 에이전트 기본 설치 명령(`BUILTIN` 프로필의 `install`).
/// Only a confirmed active connection receives a success badge.
fn provider_connection_badge(
    connection: Option<krill_proto::usage::ConnectionStatus>,
) -> (crate::ui::BadgeTone, &'static str) {
    use krill_proto::usage::ConnectionStatus;
    match connection {
        Some(ConnectionStatus::NeedsLogin) => (
            crate::ui::BadgeTone::Warning,
            text::ACCOUNT_LOGIN_REQUIRED.get(),
        ),
        Some(ConnectionStatus::CheckFailed) => (
            crate::ui::BadgeTone::Warning,
            text::CONNECTION_CHECK_FAILED.get(),
        ),
        Some(ConnectionStatus::Checking) => {
            (crate::ui::BadgeTone::Muted, text::CONNECTION_CHECKING.get())
        }
        Some(ConnectionStatus::NotInstalled) => (
            crate::ui::BadgeTone::Muted,
            text::CONNECTION_NOT_INSTALLED.get(),
        ),
        None => (crate::ui::BadgeTone::Muted, text::CONNECTION_CHECKING.get()),
        Some(ConnectionStatus::Connected) => (
            crate::ui::BadgeTone::Success,
            text::CONNECTION_CONNECTED.get(),
        ),
    }
}

/// Collapsed summaries expose variable names; values remain in the explicit editor.
fn agent_environment_summary(profile: Option<&krill_proto::agent::Profile>) -> String {
    profile
        .map(|profile| profile.env.keys().cloned().collect::<Vec<_>>().join(" "))
        .unwrap_or_default()
}

/// 내장 프로필 문서는 바뀌지 않으니 처음 쓸 때 한 번만 해석한다.
fn builtin_agents() -> &'static krill_proto::agent::Agents {
    static BUILTIN: std::sync::OnceLock<krill_proto::agent::Agents> = std::sync::OnceLock::new();
    BUILTIN.get_or_init(|| krill_proto::agent::Agents::load(None).unwrap_or_default())
}

#[must_use]
pub fn agent_install_command(agent_id: &str) -> Option<String> {
    let id = krill_proto::agent::canonical_id(agent_id);
    builtin_agents()
        .profiles
        .get(id)
        .or_else(|| krill_proto::agent::preset_profiles().get(id))
        .map(|p| p.install_command().to_owned())
        .filter(|s| !s.trim().is_empty())
}

#[cfg(all(test, unix))]
fn install_hook_file_at(
    path: &Path,
    target: krill_proto::hook_install::TargetAgent,
    state: &Path,
) -> std::io::Result<PathBuf> {
    install_hook_file_with_exe(path, target, state, Path::new("krill"))
}

fn install_hook_file_with_exe(
    path: &Path,
    target: krill_proto::hook_install::TargetAgent,
    state: &Path,
    exe: &Path,
) -> std::io::Result<PathBuf> {
    // 선택된 파일 자체의 심볼릭은 정규화 전에 거부한다.
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(std::io::Error::other(format!(
            "refusing symlink: {}",
            path.display()
        )));
    }
    let canonical = canonical_hook_path(path)?;
    let state = canonical_hook_path(state)?;
    krill_proto::hook_install::install_hooks(target, &canonical, &state, exe)?;
    Ok(path.to_path_buf())
}

/// 존재하는 가장 긴 조상을 기준으로 심볼릭을 풀어 절대경로로 만든다.
/// 풀고 남은 경로의 심볼릭은 공용 훅 저장 계층이 거부한다.
fn canonical_hook_path(path: &Path) -> std::io::Result<PathBuf> {
    let mut ancestor = path;
    let mut tail = Vec::new();
    while !ancestor.exists() {
        tail.push(
            ancestor
                .file_name()
                .ok_or_else(|| std::io::Error::other("invalid hook path"))?
                .to_owned(),
        );
        ancestor = ancestor
            .parent()
            .ok_or_else(|| std::io::Error::other("missing hook parent"))?;
    }
    let mut result = std::fs::canonicalize(ancestor)?;
    for component in tail.into_iter().rev() {
        result.push(component);
    }
    Ok(result)
}

/// 디스크 기록(zstd 세그먼트) 즉시 삭제(MK-075). 데몬(`krilld`)에 `HistoryRequest::Clear`를
/// 보내며, PTY·화면·상태·설정은 유지된다. 로컬 폴백은 없다 — 데몬이 살아 있을 수 있어 직접
/// 지우면 세대 가드(`Store::clear`)를 우회한다.
///
/// # Errors
/// 데몬 미연결·미지원·거부(`Scope::Full` 아님) 시 사유를 돌려준다.
pub fn request_history_clear(paths: Option<&krill_proto::daemon::Paths>) -> Result<(), String> {
    request_history_clear_on(paths.cloned().map(crate::hosts::HostTarget::from))
}

/// 대상 호스트의 디스크 기록(zstd 세그먼트) 즉시 삭제.
pub fn request_history_clear_on(target: Option<crate::hosts::HostTarget>) -> Result<(), String> {
    use krill_proto::screen::Msg as _;
    let target = target.ok_or_else(|| "history: daemon unavailable".to_owned())?;
    let mut hello =
        krill_proto::daemon::client_hello(krill_proto::ipc::ClientRole::App, "krill-app history");
    hello.features = krill_proto::history::FEAT_HISTORY;
    let mut conn = target.connect(&hello).map_err(|e| e.to_string())?;
    if conn.negotiated.features & krill_proto::history::FEAT_HISTORY == 0 {
        return Err("history: krilld does not support history clear".to_owned());
    }
    let timeout = Some(Duration::from_secs(30));
    conn.stream.set_read_timeout(timeout).ok();
    conn.stream.set_write_timeout(timeout).ok();
    conn.stream
        .write_all(
            &krill_proto::history::HistoryRequest::Clear
                .encode()
                .map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
    let (kind, body) = krill_proto::ipc::read_frame(&mut conn.stream)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "history: krilld disconnected".to_owned())?;
    match krill_proto::history::HistoryReply::decode(kind, &body).map_err(|e| e.to_string())? {
        krill_proto::history::HistoryReply::Cleared => Ok(()),
        krill_proto::history::HistoryReply::Failed(e) => Err(format!("history: {e}")),
        krill_proto::history::HistoryReply::Paused { .. } => {
            Err("history: unexpected reply to clear".to_owned())
        }
    }
}

/// 기록 일시중지 요청 결과. `Unsupported`는 구 데몬(협상 비트 없음·EOF·디코드 실패·
/// 다른 응답)이며 UI는 토글을 원복하고 업데이트 안내를 보인다.
#[derive(Debug, PartialEq, Eq)]
pub enum PauseError {
    Unsupported,
    Failed(String),
}

/// 기록 일시중지(MK-075): `SetPaused` 전송 후 같은 값의 `Paused` ACK만 성공이다.
/// `hello`에 `FEAT_HISTORY_PAUSE`를 광고하고, 데몬이 협상하지 않으면 요청을 보내지 않는다.
///
/// # Errors
/// 데몬 미연결·전송 실패는 `Failed`, 구 데몬은 `Unsupported`를 돌려준다.
pub fn request_history_pause(
    paths: Option<&krill_proto::daemon::Paths>,
    paused: bool,
) -> Result<bool, PauseError> {
    request_history_pause_on(paths.cloned().map(crate::hosts::HostTarget::from), paused)
}

/// 대상 호스트의 기록 일시중지 설정.
pub fn request_history_pause_on(
    target: Option<crate::hosts::HostTarget>,
    paused: bool,
) -> Result<bool, PauseError> {
    use krill_proto::screen::Msg as _;
    let fail = |message: String| PauseError::Failed(message);
    let target = target.ok_or_else(|| fail("history: daemon unavailable".to_owned()))?;
    let mut hello =
        krill_proto::daemon::client_hello(krill_proto::ipc::ClientRole::App, "krill-app history");
    hello.features = krill_proto::history::FEAT_HISTORY | krill_proto::history::FEAT_HISTORY_PAUSE;
    let mut conn = target.connect(&hello).map_err(|e| fail(e.to_string()))?;
    if conn.negotiated.features & krill_proto::history::FEAT_HISTORY_PAUSE == 0 {
        return Err(PauseError::Unsupported);
    }
    let timeout = Some(Duration::from_secs(30));
    conn.stream.set_read_timeout(timeout).ok();
    conn.stream.set_write_timeout(timeout).ok();
    conn.stream
        .write_all(
            &krill_proto::history::HistoryRequest::SetPaused { paused }
                .encode()
                .map_err(|e| fail(e.to_string()))?,
        )
        .map_err(|e| fail(e.to_string()))?;
    let Some((kind, body)) =
        krill_proto::ipc::read_frame(&mut conn.stream).map_err(|_| PauseError::Unsupported)?
    else {
        return Err(PauseError::Unsupported);
    };
    match krill_proto::history::HistoryReply::decode(kind, &body) {
        Ok(krill_proto::history::HistoryReply::Paused { paused: echoed }) if echoed == paused => {
            Ok(echoed)
        }
        Ok(_) | Err(_) => Err(PauseError::Unsupported),
    }
}

type AgentsFileCache = (Option<(Option<SystemTime>, Option<String>)>, bool);

/// 관리자 페이지(Settings & Admin Center, MK-109): 7개 탭(일반·계정·에이전트·SSH·워크플로·단축키·리소스).
#[expect(
    clippy::struct_excessive_bools,
    reason = "서로 독립인 요청 진행·데몬 연결 플래그"
)]
pub struct SettingsView {
    _observe: Subscription,
    tab: AdminTab,
    visible: bool,
    account_probe_pending: bool,
    account_file_stamp: Vec<Option<AdminFileStamp>>,
    mobile: mobile::Panel,
    voice: voice::VoicePanel,
    release_notes: updates::Panel,
    _update_state: Subscription,
    /// 사이드바 'Krill 모바일'에서 연 단독 페이지 모드. 설정 내비 없이 페어링 화면만 그린다.
    mobile_page: bool,
    /// 단독 설정 창(`own_window == true`)에서 마지막으로 적용한 창 제목(중복 `AppKit` 호출 방지).
    last_window_title: Option<&'static str>,
    remote_krill: Option<gpui::Entity<crate::link_ui::PairingView>>,
    /// 펼친 머신 행. 머신의 경로 중 하나로 가리킨다.
    machine_open: Option<crate::hosts::HostId>,
    /// 펼친 머신 추가와 고른 방법.
    machine_add: Option<crate::machines::AddMethod>,
    machine_hub_open: bool,
    machine_add_focus: Option<crate::machines::AddMethod>,
    machine_pairing_observe: Option<Subscription>,
    machine_local_status: crate::hosts::HostStatus,
    machine_remote_statuses:
        std::collections::BTreeMap<crate::hosts::HostId, crate::hosts::HostStatus>,
    machine_identities:
        std::collections::BTreeMap<crate::hosts::HostId, krill_proto::ipc::MachineIdentity>,
    account_host: crate::hosts::HostId,
    account_hosts: Vec<(
        crate::hosts::HostId,
        String,
        Option<crate::hosts::HostTarget>,
    )>,
    local_accounts_snapshot: krill_proto::usage::AccountsSnapshot,
    remote_accounts_snapshots:
        std::collections::BTreeMap<crate::hosts::HostId, krill_proto::usage::AccountsSnapshot>,
    remote_orphan_profiles:
        std::collections::BTreeMap<crate::hosts::HostId, Vec<krill_proto::usage::OrphanProfile>>,
    accounts_snapshot: krill_proto::usage::AccountsSnapshot,
    account_error: Option<SharedString>,
    /// 마지막 계정 갱신 때 데몬에 닿지 못했다. 로컬 파일을 읽기 전용으로 보이고 변경은 막는다(OWE-697).
    accounts_offline: bool,
    /// 규칙 변경 응답 전에는 다음 변경을 보내지 않는다.
    account_rule_pending: bool,
    account_rule_generation: u64,
    /// 브라우저 OAuth 로그인 진행 중(OWE-881). 있으면 해당 계정 행에 진행 표시·[취소].
    login_pending: Option<PendingLogin>,
    /// agy·OpenCode 대화형 로그인 안내를 표시할 제공자. 값이 있으면 안내 카드와
    /// [터미널에서 실행] 버튼을 보이고, 버튼을 누르기 전에는 명령을 큐에 넣지 않는다.
    terminal_login_provider: Option<krill_proto::usage::ProviderKind>,
    terminal_login_account: Option<krill_proto::usage::AccountInfo>,
    /// `OpenCode` Go API key override (Orca `OpenCodeGoCredentials` parity): input + saved badge + error.
    opencode_api_key_input: Option<gpui::Entity<gpui_component::input::InputState>>,
    opencode_api_key_configured: Option<bool>,
    opencode_api_key_load_started: bool,
    opencode_key_open: bool,
    opencode_api_key_pending: bool,
    opencode_api_key_error: Option<SharedString>,
    /// Native Antigravity (`agy`) account section state (1:1 Orca `AntigravityAccountsSection`).
    antigravity: antigravity::AntigravityPanelState,
    ssh_hosts: Vec<crate::ssh_hosts::SshHost>,
    /// 같은 기기 중복 등록 `(중복 id, 남길 id)`와 그것을 구한 호스트 목록(`ssh -G`, 백그라운드).
    ssh_duplicates: Vec<(String, String)>,
    ssh_duplicates_for: Option<Vec<crate::ssh_hosts::SshHost>>,
    ssh_host_statuses: std::collections::BTreeMap<String, SshHostCardStatus>,
    /// OWE-897: 호스트 카드별 원격 관리 상태(프로브·설치, 백그라운드에서만 갱신).
    ssh_remote_infos: std::collections::BTreeMap<String, RemoteCardState>,
    ssh_status: Option<SharedString>,
    /// 연결 테스트 실행 중인 호스트 id. 결과(`apply_ssh_test_result`)가 오면 빠진다(OWE-884).
    ssh_test_pending: std::collections::BTreeSet<String>,
    ssh_form: Option<SshForm>,
    tailscale_peers: Vec<crate::ssh_hosts::TailscalePeer>,
    tailscale_loaded: bool,
    tailscale_pending: bool,
    ssh_auth_failed_host: Option<crate::ssh_hosts::SshHost>,
    ssh_keygen_confirm_host: Option<crate::ssh_hosts::SshHost>,
    skill_status: Option<SharedString>,
    error_reporting: crate::errors::Panel,
    history_status: Option<SharedString>,
    history_status_failed: bool,
    /// 기록 즉시 삭제 IPC 진행 중. UI 스레드를 막지 않고 백그라운드에서 돌린다(AS-01).
    history_clear_pending: bool,
    /// 계정·호스트 새로고침 진행 중. 관찰자·적용 경로의 동기 스캔을 하나로 합친다(AS-06).
    accounts_refresh_pending: bool,
    /// Agents 탭 렌더용 `agents.toml` 캐시((수정 시각, 본문), 새로고침 진행 중)와 디스크 읽기 횟수(AS-06).
    agents_file_cache: AgentsFileCache,
    agents_file_reads: u64,
    agents_parsed: Option<std::sync::Arc<krill_proto::agent::Agents>>,
    font_names: std::sync::Arc<Vec<String>>,
    fonts_pending: bool,
    fonts_checked: Option<std::time::Instant>,
    /// 기록 일시중지 데몬 지원. `None`은 아직 확인 전, `Some(false)`면 토글 비활성.
    history_pause_supported: Option<bool>,
    recording_status: Option<SharedString>,
    added_counter: usize,
    /// 확인 대기 중인 파괴적 동작 버튼 ID. 같은 버튼을 한 번 더 눌러야 실행한다.
    armed: Option<SharedString>,
    /// 무장 자동 해제 타이머. 다시 무장하면 바꿔 끼워 이전 타이머를 취소한다.
    armed_timer: Option<gpui::Task<()>>,
    project_section: ProjectSection,
    meters_open: Option<String>,
    orphans_open: bool,
    /// 제거 확인 상자를 연 계정 id(OWE-719).
    removing: Option<String>,
    /// 등록되지 않은 Krill 프로필 폴더(OWE-704). 계정 갱신과 함께 백그라운드에서 채운다.
    orphan_profiles: Vec<krill_proto::usage::OrphanProfile>,
    /// 이름을 바꾸는 중인 계정 id와 입력(OWE-705).
    rename: Option<(String, gpui::Entity<gpui_component::input::InputState>)>,
    /// AI 공급자 계정 탭에서 펼친 공급자 집합(Orca 스타일 아코디언, 기본 접힘).
    accounts_expanded: std::collections::BTreeSet<krill_proto::usage::ProviderKind>,
    /// AI 공급자 계정 통합 검색 입력(실시간 필터링 + 매칭 공급자 자동 펼침).
    accounts_search: Option<(
        gpui::Entity<gpui_component::input::InputState>,
        Subscription,
    )>,
    /// 계정 탭의 "설치 안 됨" 프로바이더 묶음을 펼쳤는지(OWE-706, 기본 접힘).
    not_installed_open: bool,
    /// 워크스페이스 신뢰 프리셋을 처음 켤 때 확인·diff 미리보기 표시 여부(OWE-737).
    workspace_trust_confirm_pending: bool,
    /// `claude auth status`로 확인한 로그인(계정 id → 신원)과 이미 물어본 계정. 화면을 연 동안 계정마다 한 번(OWE-705).
    identities: (
        std::collections::BTreeMap<String, crate::accounts::Identity>,
        std::collections::BTreeSet<String>,
    ),
    /// 에이전트 카드의 명령어·추가 인자·환경변수 편집(OWE-657). 에이전트 탭을 처음 그릴 때 만든다.
    agent_edits: std::collections::BTreeMap<String, AgentEdit>,
    /// 피드백 입력. 창이 필요해 처음 그릴 때 만들고, 보내고 나면 비운다.
    feedback_input: Option<gpui::Entity<gpui_component::input::TextareaState>>,
    feedback_input_sub: Option<Subscription>,
    feedback_last_value: String,
    feedback_status: Option<feedback::Status>,
    /// 에이전트 탭에서 명령어·인자·환경변수 편집기를 펼친 에이전트 id 집합(OWE-796). 기본 접힘.
    agent_expanded: std::collections::BTreeSet<String>,
    /// 추가 프로바이더 섹션 검색 입력과 전체 프리셋 펼침 상태·커스텀 프로바이더 폼.
    agent_preset_search: Option<(
        gpui::Entity<gpui_component::input::InputState>,
        Subscription,
    )>,
    agent_presets_show_all: bool,
    custom_agent_form: Option<CustomAgentForm>,
    /// 사이드바 설정 검색 입력(OWE-656). 창이 필요해 처음 그릴 때 만든다.
    search_focus: search::SearchFocus,
    search_pending: bool,
    /// 결과 목록에서 키보드로 고른 행. 검색어가 바뀌면 처음으로 돌아간다.
    search_selected: usize,
    search_results_scroll: gpui::ScrollHandle,
    /// 다음 렌더에서 검색어를 비운다. 입력 상태를 고치려면 창이 필요한데 [`Self::set_tab`]에는 없다.
    search_reset: bool,
    /// 하위 페이지로 들어가기 전 부모 탭의 스크롤 위치. 돌아올 때 복원한다.
    parent_scroll: Option<(AdminTab, gpui::Point<gpui::Pixels>)>,
    search: Option<(
        gpui::Entity<gpui_component::input::InputState>,
        Subscription,
    )>,
    /// 단축키 탭 기록기·충돌 확인(OWE-660).
    shortcuts: shortcuts::Recorder,
    /// 프로젝트 페이지의 저장소별 심볼릭 링크·훅 입력 폼(MK-174).
    workflow_form: Option<WorkflowRepoForm>,
    quick_form: Option<QuickCommandForm>,
    /// 워크스페이스 디스크 용량 분석(Space) 및 워크트리 일괄 클린업 패널(MK-175·OWE-729).
    space: space::Panel,
    /// 프론티어 CLI·개발 도구 설치 및 에일리어스 패널.
    install: install::Panel,
    /// 커뮤니티 플러그인 설치·동의·관리 패널.
    plugins_panel: plugins::Panel,
    /// 스케줄 추가/편집 모달 상태(OWE-740).
    schedule_modal: Option<schedules::ScheduleModal>,
    schedule_form_generation: u64,
    schedule_log_generation: u64,
    /// 선택된 스케줄 실행 기록 로그 뷰어(OWE-740).
    schedule_log: Option<schedules::ScheduleLogView>,
    /// 스케줄 즉시 실행·조작 오류(OWE-740).
    schedule_error: Option<SharedString>,
    /// 설정 창 루트 포커스. 아무것도 포커스되지 않으면 ⌘F 문맥([`SEARCH_CONTEXT`])이 키 경로에 없다.
    file_jobs: std::collections::BTreeMap<&'static str, u64>,
    file_revision: u64,
    services: ServiceCache,
    service_stamp: Option<Vec<Option<AdminFileStamp>>>,
    services_pending: bool,
    services_checked: Option<std::time::Instant>,
    services_poll: Option<gpui::Task<()>>,
    focus: gpui::FocusHandle,
    modal_focus: gpui::FocusHandle,
    modal_dismiss_focus: gpui::FocusHandle,
    modal_return_focus: Option<gpui::FocusHandle>,
    rename_return_focus: Option<gpui::FocusHandle>,
}

#[derive(Clone, Default)]
struct ServiceCache {
    worktree_locations: std::collections::BTreeMap<String, String>,
    worktrees: std::sync::Arc<krill_proto::orchestration::WorktreeStore>,
    aliases: std::collections::BTreeMap<String, String>,
    schedules: Vec<krill_proto::schedule::Schedule>,
    runs: Vec<krill_proto::schedule::ScheduleRun>,
}

impl ServiceCache {
    fn script_for(
        &self,
        scripts: &std::collections::BTreeMap<String, String>,
        raw: &str,
    ) -> Option<String> {
        let resolved = self.aliases.get(raw).map_or(raw, String::as_str);
        scripts
            .get(resolved)
            .or_else(|| scripts.get(raw))
            .cloned()
            .filter(|script| !script.trim().is_empty())
    }
    fn setup_script_for(&self, raw: &str) -> Option<String> {
        self.script_for(&self.worktrees.setup_scripts, raw)
    }
    fn archive_script_for(&self, raw: &str) -> Option<String> {
        self.script_for(&self.worktrees.archive_scripts, raw)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AdminFileStamp {
    modified: SystemTime,
    len: u64,
    identity: u64,
}
fn admin_stamp(path: &Path) -> Option<AdminFileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    let identity = {
        use std::os::unix::fs::MetadataExt as _;
        meta.ino()
    };
    #[cfg(not(unix))]
    let identity = meta
        .created()
        .ok()
        .and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    Some(AdminFileStamp {
        modified: meta.modified().ok()?,
        len: meta.len(),
        identity,
    })
}
fn account_stamps(dir: Option<&Path>) -> Vec<Option<AdminFileStamp>> {
    [
        ACCOUNTS_FILE,
        HOSTS_FILE,
        "link/hosts.toml",
        "link/devices.toml",
    ]
    .iter()
    .map(|name| dir.and_then(|dir| admin_stamp(&dir.join(name))))
    .collect()
}
fn service_stamps(dir: &Path) -> Vec<Option<AdminFileStamp>> {
    [
        krill_proto::orchestration::COMMENTS_FILE,
        krill_proto::schedule::FILE,
        krill_proto::schedule::RUNS,
        krill_proto::schedule::PREVIOUS_RUNS,
        crate::sidebar::external::PROJECTS_FILE,
    ]
    .iter()
    .map(|name| admin_stamp(&dir.join(name)))
    .collect()
}

fn duplicate_account_labels(
    accounts: &[krill_proto::usage::AccountInfo],
    identities: &std::collections::BTreeMap<String, crate::accounts::Identity>,
) -> std::collections::BTreeMap<String, String> {
    let mut groups = std::collections::BTreeMap::new();
    for account in accounts {
        if let Some(identity) = identities.get(&account.id) {
            groups
                .entry((
                    account.provider.as_str(),
                    identity.email.to_ascii_lowercase(),
                    identity.org_id.clone(),
                ))
                .or_insert_with(Vec::new)
                .push(account);
        }
    }
    let mut labels = std::collections::BTreeMap::new();
    for group in groups.values_mut() {
        group.sort_by_key(|account| !account.host_default);
        let mut seen = std::collections::BTreeSet::new();
        let preferred: Vec<_> = group
            .iter()
            .filter(|account| seen.insert(account.id.as_str()))
            .take(2)
            .collect();
        for account in group.iter() {
            if let Some(other) = preferred.iter().find(|other| other.id != account.id) {
                labels.insert(
                    account.id.clone(),
                    if other.host_default {
                        text::ACCOUNT_DUPLICATE_HOST.get().to_owned()
                    } else {
                        text::ACCOUNT_DUPLICATE.format(&[("label", &other.label)])
                    },
                );
            }
        }
    }
    labels
}

fn canonical_repo_key(raw: &str) -> String {
    krill_proto::orchestration::worktree_key(Path::new(raw))
}

/// ⌘F([`FocusSearch`])가 설정 창 안에서만 동작하게 하는 키 문맥. 셸의 터미널 찾기 ⌘F와 겹치지 않는다.
const SEARCH_CONTEXT: &str = "AdminSettings";
/// 단독 설정 OS 창(`own_window == true`)에서만 macOS 표준 ⌘W([`CloseSettingsWindow`])가 창을 닫게 하는 키 문맥.
const WINDOW_CONTEXT: &str = "AdminSettingsWindow";

/// 파괴적 동작 버튼의 무장(첫 클릭) 유지 시간. 지나면 다시 처음부터 두 번 눌러야 한다.
const CONFIRM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// 에이전트 카드 하나의 편집 입력과 저장 결과(오류면 `true`).
struct AgentEdit {
    cmd: gpui::Entity<gpui_component::input::InputState>,
    args: gpui::Entity<gpui_component::input::InputState>,
    env: gpui::Entity<gpui_component::input::TextareaState>,
    status: Option<(SharedString, bool)>,
}

/// 커스텀 프로바이더 추가 인라인 폼.
struct CustomAgentForm {
    id: gpui::Entity<gpui_component::input::InputState>,
    name: gpui::Entity<gpui_component::input::InputState>,
    command: gpui::Entity<gpui_component::input::InputState>,
    env: gpui::Entity<gpui_component::input::TextareaState>,
    status: Option<SharedString>,
}

/// SSH 호스트 카드의 최근 연결 상태(OWE-800).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SshHostCardStatus {
    Connected,
    #[default]
    Disconnected,
    Error,
}

/// 브라우저 OAuth 로그인 진행 상태(OWE-881). `account-login-browser` 스레드가
/// 최대 600초 대기하는 동안 설정 탭은 이 계정 행에 진행 표시·[링크 복사]·[취소]를 보이고,
/// 스레드가 남긴 [`crate::accounts::LoginOutcome`]으로 성공·실패를 닫는다.
struct PendingLogin {
    account_id: String,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    cancelling: bool,
    started: std::time::Instant,
    url: Option<String>,
    copy_on_ready: bool,
    copied: bool,
}

/// 브라우저 로그인 대기 상한(OWE-881). CLI 스레드의 600초 데드라인에 여유를 둔다.
const LOGIN_WAIT_TIMEOUT: Duration = Duration::from_secs(605);
/// 인증 링크가 아직 캡처되지 않았을 때의 빠른 폴링 간격.
const LOGIN_URL_POLL_INTERVAL: Duration = Duration::from_millis(100);
/// 로그인 결과 폴링 간격(OWE-881). 데몬 `ListAccounts`가 아니라 인메모리 결과만 본다.
const LOGIN_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// OWE-897: 원격 프로브 상태(백그라운드 `ssh` 한 번 조회 결과 캐시).
#[derive(Debug, Clone, Default)]
enum RemoteProbeState {
    #[default]
    Unknown,
    Loading,
    Ready(krill_hosts::managed::RemoteInfo),
    Failed(String),
}

/// OWE-897: 원격 설치 진행 상태.
#[derive(Debug, Clone, Default)]
enum RemoteInstallState {
    #[default]
    Idle,
    Running,
    Done(String),
    Failed(String),
}

/// OWE-897: 호스트 카드별 원격 관리 상태.
#[derive(Debug, Clone, Default)]
struct RemoteCardState {
    probe: RemoteProbeState,
    install: RemoteInstallState,
}

/// SSH 호스트 추가·편집 입력 폼 상태(MK-132·OWE-800).
struct SshForm {
    label: gpui::Entity<gpui_component::input::InputState>,
    address: gpui::Entity<gpui_component::input::InputState>,
    port: gpui::Entity<gpui_component::input::InputState>,
    identity_file: gpui::Entity<gpui_component::input::InputState>,
    editing_id: Option<String>,
    error: Option<SharedString>,
    /// Enter 제출 구독. 버리면 구독이 취소되므로 폼 수명 동안 둔다(OWE-884).
    _subs: Vec<Subscription>,
}

/// 프로젝트·빠른 명령 페이지의 저장소별 공유 심볼릭 링크·setup/archive 훅·빠른 명령 입력 폼(MK-174·OWE-801).
struct WorkflowRepoForm {
    repo_path: gpui::Entity<gpui_component::input::InputState>,
    symlink_path: gpui::Entity<gpui_component::input::InputState>,
    setup_script: gpui::Entity<gpui_component::input::InputState>,
    archive_script: gpui::Entity<gpui_component::input::InputState>,
    pending_repo_path: Option<String>,
    loaded_repo: Option<String>,
    loaded_setup: String,
    loaded_archive: String,
    worktree_location: gpui::Entity<gpui_component::input::InputState>,
    loaded_location: String,
    location_status: Option<(SharedString, bool)>,
    symlink_status: Option<(SharedString, bool)>,
    refresh_hooks: bool,
    status: Option<(SharedString, bool)>,
    _subs: Vec<Subscription>,
}

/// 빠른 명령 한 행을 가리킨다. 파일이 바뀌어 행 번호가 밀려도 값으로 따라가고,
/// 값까지 같은 행은 그중 몇 번째인지로 가른다.
#[derive(Clone, PartialEq)]
struct QuickRowRef {
    cmd: crate::commands::QuickCommand,
    same_before: usize,
}

impl QuickRowRef {
    fn at(commands: &[crate::commands::QuickCommand], idx: usize) -> Self {
        let cmd = commands[idx].clone();
        let same_before = commands[..idx].iter().filter(|c| **c == cmd).count();
        Self { cmd, same_before }
    }

    fn position(&self, commands: &[crate::commands::QuickCommand]) -> Option<usize> {
        commands
            .iter()
            .enumerate()
            .filter(|(_, c)| **c == self.cmd)
            .nth(self.same_before)
            .map(|(idx, _)| idx)
    }
}

/// 빠른 명령 페이지의 입력칸 2개. `editing`은 편집 중인 행이다.
struct QuickCommandForm {
    name: gpui::Entity<gpui_component::input::InputState>,
    command: gpui::Entity<gpui_component::input::InputState>,
    editing: Option<QuickRowRef>,
    _subs: [Subscription; 2],
}

/// 에이전트 목록의 행들이 함께 쓰는 값.
#[derive(Clone, Copy)]
struct AgentRowContext<'a> {
    default_agent: &'a str,
    loaded: bool,
    effective: &'a krill_proto::agent::Agents,
    checks: &'a [krill_proto::doctor::Check],
}

/// 프로젝트 페이지의 두 구역.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ProjectSection {
    #[default]
    Project,
    Schedules,
}

/// 오케스트레이션 작업 상태의 표시 이름(OWE-883). 내부 영문(`ready` 등)을 그대로 보이지 않는다.
#[must_use]
pub fn orchestration_task_status_label(
    status: krill_proto::orchestration::TaskStatus,
) -> &'static str {
    use krill_proto::orchestration::TaskStatus as S;
    match status {
        S::Pending => text::ORCH_TASK_STATUS_PENDING.get(),
        S::Ready => text::ORCH_TASK_STATUS_READY.get(),
        S::Dispatched => text::ORCH_TASK_STATUS_DISPATCHED.get(),
        S::Completed => text::ORCH_TASK_STATUS_COMPLETED.get(),
        S::Failed => text::ORCH_TASK_STATUS_FAILED.get(),
        S::Blocked => text::ORCH_TASK_STATUS_BLOCKED.get(),
    }
}

/// 오케스트레이션 작업 한 줄(OWE-883). `{:?}` 의존성·영문 상태를 사람이 읽을 수 있게 푼다.
/// 설정 탭과 상태바 메뉴가 같이 쓴다.
#[must_use]
pub fn orchestration_task_line(
    run_id: &str,
    id: &str,
    title: &str,
    status: krill_proto::orchestration::TaskStatus,
    deps: &[String],
) -> String {
    let line = text::ORCH_TASK_LINE.format(&[
        ("run", run_id),
        ("id", id),
        ("title", title),
        ("status", orchestration_task_status_label(status)),
    ]);
    if deps.is_empty() {
        line
    } else {
        format!(
            "{} · {}",
            line,
            text::ORCH_TASK_DEPS.format(&[("deps", &deps.join(", "))])
        )
    }
}

impl std::fmt::Debug for SettingsView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SettingsView")
            .field("tab", &self.tab)
            .finish_non_exhaustive()
    }
}

impl SettingsView {
    /// 계정·호스트는 UI 스레드에서 읽지 않는다(AS-06·OWE-697). 첫 스냅샷은 백그라운드 갱신이 채운다.
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            _observe: cx.observe_global::<Config>(|this, cx| {
                this.refresh_accounts_if_changed(cx);
                cx.notify();
            }),
            tab: AdminTab::Appearance,
            visible: true,
            account_probe_pending: false,
            account_file_stamp: Vec::new(),
            mobile: mobile::Panel::default(),
            voice: voice::VoicePanel::default(),
            release_notes: updates::Panel::default(),
            // 새 버전이 준비되면 열려 있는 페이지에도 그 버전의 변경 사항을 채운다.
            _update_state: cx.observe_global::<crate::updater::UpdateState>(|this, cx| {
                this.track_update_check(cx);
                if this.tab == AdminTab::Updates {
                    this.refresh_release_notes(cx);
                }
            }),
            mobile_page: false,
            last_window_title: None,
            remote_krill: None,
            machine_open: None,
            machine_add: None,
            machine_hub_open: false,
            machine_add_focus: None,
            machine_pairing_observe: None,
            machine_local_status: crate::hosts::HostStatus::Connecting,
            machine_remote_statuses: std::collections::BTreeMap::new(),
            machine_identities: std::collections::BTreeMap::new(),
            account_host: crate::hosts::HostId::Local,
            account_hosts: Vec::new(),
            local_accounts_snapshot: krill_proto::usage::AccountsSnapshot::default(),
            remote_accounts_snapshots: std::collections::BTreeMap::new(),
            remote_orphan_profiles: std::collections::BTreeMap::new(),
            accounts_snapshot: krill_proto::usage::AccountsSnapshot::default(),
            account_error: None,
            accounts_offline: false,
            account_rule_pending: false,
            account_rule_generation: 0,
            login_pending: None,
            terminal_login_provider: None,
            terminal_login_account: None,
            opencode_api_key_input: None,
            opencode_api_key_configured: None,
            opencode_api_key_load_started: false,
            opencode_key_open: false,
            opencode_api_key_pending: false,
            opencode_api_key_error: None,
            antigravity: antigravity::AntigravityPanelState::default(),
            ssh_hosts: Vec::new(),
            ssh_duplicates: Vec::new(),
            ssh_duplicates_for: None,
            ssh_host_statuses: std::collections::BTreeMap::new(),
            ssh_remote_infos: std::collections::BTreeMap::new(),
            ssh_status: None,
            ssh_test_pending: std::collections::BTreeSet::new(),
            ssh_form: None,
            tailscale_peers: Vec::new(),
            tailscale_loaded: false,
            tailscale_pending: false,
            ssh_auth_failed_host: None,
            ssh_keygen_confirm_host: None,
            skill_status: None,
            error_reporting: crate::errors::Panel::default(),
            history_status: None,
            history_status_failed: false,
            history_clear_pending: false,
            accounts_refresh_pending: false,
            agents_file_cache: (None, false),
            agents_file_reads: 0,
            agents_parsed: None,
            font_names: std::sync::Arc::new(Vec::new()),
            fonts_pending: false,
            fonts_checked: None,
            history_pause_supported: None,
            recording_status: None,
            added_counter: 1,
            armed: None,
            armed_timer: None,
            project_section: ProjectSection::Project,
            meters_open: None,
            orphans_open: false,
            removing: None,
            orphan_profiles: Vec::new(),
            rename: None,
            accounts_expanded: std::collections::BTreeSet::new(),
            accounts_search: None,
            not_installed_open: false,
            workspace_trust_confirm_pending: false,
            identities: Default::default(),
            agent_edits: std::collections::BTreeMap::new(),
            feedback_input: None,
            feedback_input_sub: None,
            feedback_last_value: String::new(),
            feedback_status: None,
            agent_expanded: std::collections::BTreeSet::new(),
            agent_preset_search: None,
            agent_presets_show_all: false,
            custom_agent_form: None,
            search_focus: search::SearchFocus::new(cx),
            search_pending: false,
            search_selected: 0,
            search_results_scroll: gpui::ScrollHandle::default(),
            search_reset: false,
            parent_scroll: None,
            search: None,
            shortcuts: shortcuts::Recorder::default(),
            workflow_form: None,
            quick_form: None,
            space: space::Panel::default(),
            install: install::Panel::default(),
            plugins_panel: plugins::Panel::default(),
            schedule_modal: None,
            schedule_form_generation: 0,
            schedule_log_generation: 0,
            schedule_log: None,
            schedule_error: None,
            file_jobs: std::collections::BTreeMap::default(),
            file_revision: 0,
            services: ServiceCache::default(),
            service_stamp: None,
            services_pending: false,
            services_checked: None,
            services_poll: None,
            focus: cx.focus_handle(),
            modal_focus: cx.focus_handle(),
            modal_dismiss_focus: cx.focus_handle().tab_stop(true),
            modal_return_focus: None,
            rename_return_focus: None,
        };
        view.services_poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL).await;
                if this
                    .update(cx, |this, cx| {
                        if this.visible && this.tab == AdminTab::Project {
                            this.refresh_service_cache(cx);
                        }
                    })
                    .is_err()
                {
                    return;
                }
            }
        }));
        view.refresh_accounts_async(cx);
        // 점검 스냅샷이 바뀌면 시스템 탭 요약도 다시 그린다(구독은 앱 수명 동안 둔다).
        cx.observe_global::<crate::onboarding::ChecksSnapshot>(|_, cx| cx.notify())
            .detach();
        cx.observe_global::<crate::star_nag::StarNag>(|_, cx| cx.notify())
            .detach();
        cx.observe_global::<crate::accounts::installed::Installed>(|_, cx| cx.notify())
            .detach();
        cx.observe_global::<crate::accounts::installed::InstalledAgents>(|_, cx| cx.notify())
            .detach();
        view
    }

    fn refresh_font_names(&mut self, cx: &mut Context<Self>) {
        if self.fonts_pending
            || self
                .fonts_checked
                .is_some_and(|at| at.elapsed() < Duration::from_mins(1))
        {
            return;
        }
        self.fonts_pending = true;
        let text = cx.text_system().clone();
        cx.spawn(async move |this, cx| {
            let names = cx
                .background_executor()
                .spawn(async move {
                    let mut names = text.all_font_names();
                    names.retain(|name| !name.starts_with('.'));
                    let mut names = crate::terminal_font::usable_terminal_fonts(&text, &names);
                    names.sort_unstable();
                    names.dedup();
                    std::sync::Arc::new(names)
                })
                .await;
            this.update(cx, |this, cx| {
                this.fonts_pending = false;
                this.fonts_checked = Some(std::time::Instant::now());
                this.font_names = names;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn save_agent_edit(
        &mut self,
        agent_id: String,
        cmd: String,
        args: String,
        env: String,
        cx: &mut Context<Self>,
    ) {
        let dir = state_dir(cx);
        let id_bg = agent_id.clone();
        self.file_job(
            "agent-edit",
            move || {
                let dir = dir.ok_or_else(|| text::NO_STATE_DIR.get().to_owned())?;
                save_agent_profile_with_command(&dir, &id_bg, Some(&cmd), &args, &env)?;
                Ok::<_, String>(read_agents_cache(&dir))
            },
            move |this, result, cx| {
                let status = match result {
                    Ok((cache, parsed)) => {
                        this.agents_file_cache.0 = Some(cache);
                        this.agents_parsed = Some(parsed);
                        notify_agents_changed(cx);
                        (text::AGENT_SAVED.get().into(), false)
                    }
                    Err(error) => (error.into(), true),
                };
                if let Some(edit) = this.agent_edits.get_mut(&agent_id) {
                    edit.status = Some(status);
                }
            },
            cx,
        );
    }

    fn add_preset_agent(&mut self, agent_id: String, display_name: String, cx: &mut Context<Self>) {
        let dir = state_dir(cx);
        let id_bg = agent_id.clone();
        self.file_job(
            "agent-edit",
            move || {
                let dir = dir.ok_or_else(|| text::NO_STATE_DIR.get().to_owned())?;
                add_preset_agent_profile(&dir, &id_bg)?;
                Ok::<_, String>(read_agents_cache(&dir))
            },
            move |this, result, cx| match result {
                Ok((cache, parsed)) => {
                    this.agents_file_cache.0 = Some(cache);
                    this.agents_parsed = Some(parsed);
                    this.agent_edits.remove(&agent_id);
                    this.skill_status = Some(
                        text::AGENTS_ADDED_MSG
                            .format(&[("name", &display_name)])
                            .into(),
                    );
                    notify_agents_changed(cx);
                }
                Err(error) => {
                    this.skill_status = Some(error.into());
                }
            },
            cx,
        );
    }

    fn remove_agent_profile(
        &mut self,
        agent_id: String,
        display_name: String,
        cx: &mut Context<Self>,
    ) {
        let dir = state_dir(cx);
        let id_bg = agent_id.clone();
        self.file_job(
            "agent-edit",
            move || {
                let dir = dir.ok_or_else(|| text::NO_STATE_DIR.get().to_owned())?;
                remove_agent_profile_from_disk(&dir, &id_bg)?;
                Ok::<_, String>(read_agents_cache(&dir))
            },
            move |this, result, cx| match result {
                Ok((cache, parsed)) => {
                    this.agents_file_cache.0 = Some(cache);
                    this.agents_parsed = Some(parsed);
                    this.agent_edits.remove(&agent_id);
                    this.agent_expanded.remove(&agent_id);
                    if current(cx).default_agent == agent_id {
                        edit(cx, |s| "claude".clone_into(&mut s.default_agent));
                    }
                    this.skill_status = Some(
                        text::AGENT_REMOVED
                            .format(&[("name", &display_name)])
                            .into(),
                    );
                    notify_agents_changed(cx);
                }
                Err(error) => {
                    this.skill_status = Some(error.into());
                }
            },
            cx,
        );
    }

    fn submit_custom_agent(
        &mut self,
        raw_id: String,
        name: String,
        command: String,
        env: String,
        cx: &mut Context<Self>,
    ) {
        let dir = state_dir(cx);
        self.file_job(
            "agent-edit",
            move || {
                let dir = dir.ok_or_else(|| text::NO_STATE_DIR.get().to_owned())?;
                let (id, display_name) =
                    add_custom_agent_profile(&dir, &raw_id, &name, &command, &env)?;
                Ok::<_, String>((id, display_name, read_agents_cache(&dir)))
            },
            move |this, result, cx| match result {
                Ok((_id, display_name, (cache, parsed))) => {
                    this.agents_file_cache.0 = Some(cache);
                    this.agents_parsed = Some(parsed);
                    this.custom_agent_form = None;
                    this.skill_status = Some(
                        text::AGENTS_ADDED_MSG
                            .format(&[("name", &display_name)])
                            .into(),
                    );
                    notify_agents_changed(cx);
                }
                Err(error) => {
                    if let Some(form) = &mut this.custom_agent_form {
                        form.status = Some(error.into());
                    }
                }
            },
            cx,
        );
    }

    fn file_job<R: Send + 'static>(
        &mut self,
        key: &'static str,
        work: impl FnOnce() -> R + Send + 'static,
        finish: impl FnOnce(&mut Self, R, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.file_jobs.contains_key(key)
            && !matches!(
                key,
                "ssh-edit"
                    | "worktree-edit"
                    | "schedule-edit"
                    | "keys-edit"
                    | "account-local"
                    | "agent-edit"
            )
        {
            return;
        }
        self.file_revision = self.file_revision.wrapping_add(1);
        let revision = self.file_revision;
        self.file_jobs.insert(key, revision);
        let job = background_file_io(cx, work);
        cx.spawn(async move |this, cx| {
            let result = job.await;
            this.update(cx, |this, cx| {
                if this.file_jobs.get(key) != Some(&revision) {
                    return;
                }
                this.file_jobs.remove(key);
                if matches!(
                    key,
                    "worktree-edit" | "worktree-location-edit" | "schedule-edit" | "schedule-run"
                ) {
                    this.services_checked = None;
                }
                finish(this, result, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn refresh_service_cache(&mut self, cx: &mut Context<Self>) {
        if self.services_pending {
            return;
        }
        let dir = state_dir(cx);
        let revision = self.file_revision;
        let previous_stamp = self.service_stamp.clone();
        let repo = self
            .workflow_form
            .as_ref()
            .map(|form| form.repo_path.read(cx).value().trim().to_owned());
        let known_repo = repo
            .as_ref()
            .is_none_or(|r| self.services.aliases.contains_key(r));
        if known_repo && self.services_checked.is_some_and(|at| at.elapsed() < POLL) {
            return;
        }
        self.services_pending = true;
        cx.spawn(async move |this, cx| {
            let (stamp, cache) = cx
                .background_executor()
                .spawn(async move {
                    let Some(dir) = dir else {
                        return (None, None);
                    };
                    let stamp = service_stamps(&dir);
                    if previous_stamp.as_ref() == Some(&stamp) && known_repo {
                        return (Some(stamp), None);
                    }
                    let schedules = krill_proto::schedule::Schedules::load(&dir);
                    let runs = krill_proto::schedule::load_coalesced_runs(&dir);
                    (
                        Some(stamp),
                        Some(ServiceCache {
                            worktree_locations:
                                crate::sidebar::external::project_worktree_locations(
                                    &dir,
                                    repo.as_deref(),
                                ),
                            worktrees: std::sync::Arc::new(
                                krill_proto::orchestration::WorktreeStore::load(&dir)
                                    .unwrap_or_default(),
                            ),
                            aliases: repo
                                .into_iter()
                                .map(|raw| {
                                    let canonical = canonical_repo_key(&raw);
                                    (raw, canonical)
                                })
                                .collect(),
                            schedules: schedules.unwrap_or_default().schedule,
                            runs: runs.unwrap_or_default(),
                        }),
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                this.services_pending = false;
                if this.file_revision != revision {
                    return;
                }
                this.services_checked = Some(std::time::Instant::now());
                let worktrees_changed = this.service_stamp.as_ref().and_then(|s| s.first())
                    != stamp.as_ref().and_then(|s| s.first())
                    || this.service_stamp.as_ref().and_then(|s| s.last())
                        != stamp.as_ref().and_then(|s| s.last());
                this.service_stamp = stamp;
                if let Some(cache) = cache {
                    let aliases_changed = this.services.aliases != cache.aliases;
                    this.services = cache;
                    if (worktrees_changed || aliases_changed)
                        && let Some(form) = &mut this.workflow_form
                    {
                        form.refresh_hooks = true;
                    }
                    cx.notify();
                }
                // The repository can change while a background load is running. Resolve
                // its filesystem identity off-thread before the next form projection.
                let missing_alias = this.workflow_form.as_ref().is_some_and(|form| {
                    !this
                        .services
                        .aliases
                        .contains_key(form.repo_path.read(cx).value().trim())
                });
                if missing_alias && state_dir(cx).is_some() {
                    this.services_checked = None;
                    this.refresh_service_cache(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn tab(&self) -> AdminTab {
        self.tab
    }

    pub fn mobile_page(&self) -> bool {
        self.mobile_page
    }

    /// 단독 모바일 페이지 모드를 켜거나 끈다. 켤 때는 모바일 탭으로 전환한다.
    pub fn set_mobile_page(&mut self, on: bool, cx: &mut Context<Self>) {
        self.mobile_page = on;
        if on && self.tab != AdminTab::Mobile {
            self.set_tab(AdminTab::Mobile, cx);
        } else if on && self.mobile.offer.is_none() {
            self.mobile_enter(cx);
        }
        cx.notify();
    }

    pub fn focus_handle(&self) -> gpui::FocusHandle {
        self.focus.clone()
    }

    pub fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.search_input(window, cx);
        input.update(cx, |s, cx| s.focus(window, cx));
    }

    /// 사이드바 검색 입력. 처음 부를 때 만들고 창 루트에 포커스를 둬 ⌘F 문맥을 켠다.
    fn search_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Entity<gpui_component::input::InputState> {
        if let Some((input, _)) = &self.search {
            let input = input.clone();
            crate::i18n::sync_input_placeholder(&input, text::SEARCH_SETTINGS.get(), window, cx);
            return input;
        }
        let input = cx.new(|cx| {
            gpui_component::input::InputState::new(window, cx)
                .placeholder(text::SEARCH_SETTINGS.get())
        });
        let sub = cx.subscribe(
            &input,
            |this, _, event: &gpui_component::input::InputEvent, cx| {
                if matches!(event, gpui_component::input::InputEvent::Change) {
                    this.search_selected = 0;
                    this.search_results_scroll
                        .set_offset(gpui::Point::default());
                }
                cx.notify();
            },
        );
        self.search = Some((input.clone(), sub));
        window.focus(&self.focus, cx);
        input
    }

    fn search_query(&self, cx: &App) -> String {
        self.search
            .as_ref()
            .map(|(input, _)| input.read(cx).value().to_string())
            .unwrap_or_default()
    }

    /// Shell calls this when its in-app settings page is hidden or foregrounded.
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        if !visible {
            self.cancel_shortcut_recording();
            self.stop_voice_shortcut_capture();
            self.abandon_antigravity_sign_in(cx);
        }
        if let Some(view) = &self.remote_krill {
            view.update(cx, |view, cx| {
                view.set_visible(visible && self.tab == AdminTab::Machines, cx);
            });
        }
        if visible {
            if self.tab == AdminTab::Mobile {
                self.mobile_enter(cx);
            }
            if self.tab == AdminTab::Project {
                self.refresh_service_cache(cx);
            }
            if self.tab == AdminTab::Updates {
                self.refresh_release_notes(cx);
            }
            if self.tab == AdminTab::Plugins {
                Self::plugins_enter(cx);
            }
        }
    }

    pub fn set_tab(&mut self, tab: AdminTab, cx: &mut Context<Self>) {
        if self.tab != tab {
            if matches!(
                self.feedback_status,
                Some(feedback::Status::Sent | feedback::Status::Failed)
            ) {
                self.feedback_status = None;
            }
            self.project_section = ProjectSection::default();
            // The tracked handle survives tab IDs; reset it before a new page
            // lays out, except when coming back up to the parent we left.
            let scroll = &self.search_focus.scroll;
            let restored = self
                .parent_scroll
                .take_if(|(parent, _)| *parent == tab && self.tab.page() == tab);
            if tab != self.tab && tab.page() == self.tab {
                self.parent_scroll = Some((self.tab, scroll.offset()));
            }
            scroll.set_offset(restored.map_or_else(gpui::Point::default, |(_, offset)| offset));
        }
        self.tab = tab;
        self.search_focus.title = None;
        self.search_pending = false;
        self.search_reset = true;
        if let Some(view) = &self.remote_krill {
            view.update(cx, |view, cx| {
                view.set_visible(self.visible && tab == AdminTab::Machines, cx);
            });
        }
        self.disarm(cx);
        self.cancel_shortcut_recording();
        self.shortcuts = shortcuts::Recorder::default();
        self.stop_voice_shortcut_capture();
        if tab == AdminTab::Machines && !self.tailscale_loaded {
            self.refresh_tailscale_peers(cx);
        }
        if tab == AdminTab::Project {
            self.services_checked = None;
            self.refresh_service_cache(cx);
        }
        if tab == AdminTab::Mobile {
            // 진입 시 기기 목록·활성 오퍼를 자동 조회한다(수동 새로고침 전 빈 화면 방지, OWE-880).
            self.mobile_enter(cx);
        }
        if tab == AdminTab::Voice {
            self.voice_enter(cx);
        }
        if tab == AdminTab::Disk {
            self.enter_disk_page(cx);
        }
        if tab == AdminTab::System {
            self.refresh_error_reporting(cx);
        }
        if tab == AdminTab::Updates {
            self.refresh_release_notes(cx);
        }
        if tab == AdminTab::Plugins {
            Self::plugins_enter(cx);
        }
        cx.notify();
    }

    /// 파괴적 동작 버튼(위험 색). 첫 클릭은 "다시 눌러 확인"으로 무장만 하고, 두 번째 클릭에 실행한다.
    /// 무장은 버튼 바깥 클릭·Tab/Esc·[`CONFIRM_TIMEOUT`] 경과 시 풀린다(OWE-704 실화면 QA). 폭은 [`layout::danger`]가 고정.
    fn confirm_button(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        cx: &mut Context<Self>,
        run: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> Button {
        self.confirm_button_with(id, label, None, cx, move |this, _, cx| run(this, cx))
    }

    /// [`Self::confirm_button`]에 창 접근을 더한다. `in_flight`가 있으면 무장 문구 자리에 진행 문구를 보인다.
    fn confirm_button_with(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        in_flight: Option<&'static str>,
        cx: &mut Context<Self>,
        run: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Button {
        let id: SharedString = id.into();
        let armed = self.armed.as_ref() == Some(&id);
        let selector = id.to_string();
        let out_id = id.clone();
        layout::danger(
            id.clone(),
            label,
            in_flight.unwrap_or_else(|| text::CONFIRM_AGAIN.get()),
            armed || in_flight.is_some(),
        )
        .debug_selector(move || selector.clone())
        .when(armed, |b| {
            b.on_mouse_down_out(cx.listener(move |this, _, _, cx| {
                if this.armed.as_ref() == Some(&out_id) {
                    this.disarm(cx);
                }
            }))
        })
        .on_click(cx.listener(move |this, _, window, cx| {
            if this.armed.as_ref() == Some(&id) {
                this.disarm(cx);
                run(this, window, cx);
            } else {
                this.arm(id.clone(), cx);
            }
            cx.notify();
        }))
    }

    /// 2단계 확인을 무장한다. [`CONFIRM_TIMEOUT`]이 지나면 풀린다.
    fn arm(&mut self, id: SharedString, cx: &mut Context<Self>) {
        self.armed = Some(id);
        // 새 타이머가 이전 타이머(Task)를 버려 취소한다.
        self.armed_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CONFIRM_TIMEOUT).await;
            // disarm()은 자기 Task를 버리므로 여기선 상태만 푼다.
            this.update(cx, |this, cx| {
                this.armed = None;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn disarm(&mut self, cx: &mut Context<Self>) {
        if self.armed.take().is_some() {
            cx.notify();
        }
        self.armed_timer = None;
    }

    pub(crate) fn input_is_composing(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let app: &mut gpui::App = cx;
        for input in [
            self.opencode_api_key_input.as_ref(),
            self.antigravity.code_input.as_ref().map(|(input, _)| input),
            self.rename.as_ref().map(|(_, input)| input),
            self.search.as_ref().map(|(input, _)| input),
            self.shortcuts.search.as_ref().map(|(input, _)| input),
            self.voice.word_input.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if crate::jump::entity_input_is_composing(input, window, app) {
                return true;
            }
        }
        if let Some(view) = self.remote_krill.as_ref() {
            let handles = view.read(app).client_input_handles(app);
            for input in &handles {
                if crate::jump::entity_input_is_composing(input, window, app) {
                    return true;
                }
            }
        }
        if self
            .feedback_input
            .as_ref()
            .is_some_and(|input| textarea_is_composing(input, window, app))
        {
            return true;
        }
        if self.install.any_alias_input_is_composing(window, app) {
            return true;
        }
        for edit in self.agent_edits.values() {
            for input in [&edit.cmd, &edit.args] {
                if crate::jump::entity_input_is_composing(input, window, app) {
                    return true;
                }
            }
            if textarea_is_composing(&edit.env, window, app) {
                return true;
            }
        }
        if let Some((search, _)) = &self.accounts_search
            && crate::jump::entity_input_is_composing(search, window, app)
        {
            return true;
        }
        if let Some((search, _)) = &self.agent_preset_search
            && crate::jump::entity_input_is_composing(search, window, app)
        {
            return true;
        }
        if let Some(form) = &self.custom_agent_form {
            for input in [&form.id, &form.name, &form.command] {
                if crate::jump::entity_input_is_composing(input, window, app) {
                    return true;
                }
            }
            if textarea_is_composing(&form.env, window, app) {
                return true;
            }
        }
        if let Some(form) = &self.ssh_form {
            for input in [&form.label, &form.address, &form.port, &form.identity_file] {
                if crate::jump::entity_input_is_composing(input, window, app) {
                    return true;
                }
            }
        }
        if let Some(form) = &self.workflow_form {
            for input in [
                &form.repo_path,
                &form.symlink_path,
                &form.setup_script,
                &form.archive_script,
                &form.worktree_location,
            ] {
                if crate::jump::entity_input_is_composing(input, window, app) {
                    return true;
                }
            }
        }
        if let Some(form) = &self.quick_form
            && (crate::jump::entity_input_is_composing(&form.name, window, app)
                || crate::jump::entity_input_is_composing(&form.command, window, app))
        {
            return true;
        }
        if let Some(modal) = &self.schedule_modal {
            for input in [
                &modal.id,
                &modal.cron,
                &modal.cwd,
                &modal.command,
                &modal.name,
                &modal.extra_args,
                &modal.precheck_timeout,
                &modal.base_branch,
                &modal.grace,
                &modal.precheck,
            ] {
                if crate::jump::entity_input_is_composing(input, window, app) {
                    return true;
                }
            }
            if textarea_is_composing(&modal.prompt, window, app) {
                return true;
            }
        }
        false
    }

    pub fn accounts(&self) -> &krill_proto::usage::AccountsSnapshot {
        &self.accounts_snapshot
    }

    #[must_use]
    pub fn account_host(&self) -> &crate::hosts::HostId {
        &self.account_host
    }

    fn selected_account_target(&self) -> Option<crate::hosts::HostTarget> {
        self.account_hosts
            .iter()
            .find(|(h, _, _)| h == &self.account_host)
            .and_then(|(_, _, target)| target.clone())
    }

    /// 메인 셸(`Shell`)에서 연결된 원격 호스트 목록·타깃·계정 스냅샷을 설정 뷰와 동기화한다.
    pub fn sync_account_hosts(
        &mut self,
        hosts: Vec<(
            crate::hosts::HostId,
            String,
            Option<crate::hosts::HostTarget>,
        )>,
        snapshots: std::collections::BTreeMap<
            crate::hosts::HostId,
            krill_proto::usage::AccountsSnapshot,
        >,
        cx: &mut Context<Self>,
    ) {
        self.account_hosts = hosts;
        for (host, snap) in snapshots {
            if host.is_local() {
                self.local_accounts_snapshot = snap.clone();
            } else {
                self.remote_accounts_snapshots
                    .insert(host.clone(), snap.clone());
            }
            if !self.account_rule_pending && self.account_host == host {
                self.accounts_snapshot = snap;
            }
        }
        if self.account_host.is_remote()
            && !self
                .account_hosts
                .iter()
                .any(|(h, _, _)| h == &self.account_host)
        {
            self.select_account_host(crate::hosts::HostId::Local, cx);
            return;
        }
        cx.notify();
    }

    /// `AI 제공자 계정` 탭에서 관리할 대상 호스트를 전환한다.
    pub fn select_account_host(&mut self, host: crate::hosts::HostId, cx: &mut Context<Self>) {
        if self.account_host != host {
            self.account_rule_generation = self.account_rule_generation.wrapping_add(1);
            self.account_rule_pending = false;
            if self.account_host.is_local() {
                self.local_accounts_snapshot = self.accounts_snapshot.clone();
            } else {
                self.remote_accounts_snapshots
                    .insert(self.account_host.clone(), self.accounts_snapshot.clone());
            }
            self.account_error = None;
            self.accounts_offline = false;
            self.terminal_login_provider = None;
            self.terminal_login_account = None;
            self.abandon_antigravity_sign_in(cx);
            self.antigravity.reset_for_host_switch();
            self.removing = None;
            self.rename = None;
            self.disarm(cx);
            self.accounts_snapshot = if host.is_local() {
                self.local_accounts_snapshot.clone()
            } else {
                self.remote_accounts_snapshots
                    .get(&host)
                    .cloned()
                    .unwrap_or_default()
            };
            self.orphan_profiles = if host.is_local() {
                Vec::new()
            } else {
                self.remote_orphan_profiles
                    .get(&host)
                    .cloned()
                    .unwrap_or_default()
            };
            self.account_host = host;
        }
        self.accounts_refresh_pending = false;
        self.refresh_accounts_async(cx);
        cx.notify();
    }

    pub fn update_accounts_snapshot_for_host(
        &mut self,
        host: &crate::hosts::HostId,
        snapshot: krill_proto::usage::AccountsSnapshot,
        cx: &mut Context<Self>,
    ) {
        if host.is_local() {
            self.local_accounts_snapshot = snapshot.clone();
        } else {
            self.remote_accounts_snapshots
                .insert(host.clone(), snapshot.clone());
        }
        if &self.account_host != host || self.account_rule_pending {
            return;
        }
        self.accounts_snapshot = snapshot;
        cx.notify();
    }

    fn displayed_account_error(&self) -> Option<SharedString> {
        if let Some(error) = &self.account_error {
            return Some(SharedString::from(crate::i18n::cached_notice(error)));
        }
        self.accounts_snapshot
            .details
            .handoffs
            .iter()
            .find_map(|handoff| match handoff.outcome() {
                krill_proto::usage::HandoffOutcome::RetryableFailure { message }
                | krill_proto::usage::HandoffOutcome::RetainedReplacement { message, .. } => Some(
                    SharedString::from(crate::i18n::sanitize_handoff_error(message)),
                ),
                krill_proto::usage::HandoffOutcome::Pending
                | krill_proto::usage::HandoffOutcome::Completed { .. } => None,
            })
    }

    pub fn ssh_hosts(&self) -> &[crate::ssh_hosts::SshHost] {
        &self.ssh_hosts
    }

    /// 데몬 IPC(연결·읽기 타임아웃 포함)는 UI 스레드를 막지 않게 백그라운드에서 돌린다.
    fn spawn_account_rule_request(
        &mut self,
        request: impl std::future::Future<Output = Result<krill_proto::usage::AccountsSnapshot, String>>
        + Send
        + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.account_rule_pending {
            return;
        }
        let request_host = self.account_host.clone();
        let req_gen = self.account_rule_generation.wrapping_add(1);
        self.account_rule_generation = req_gen;
        self.account_rule_pending = true;
        self.account_error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(request).await;
            this.update(cx, |this, cx| {
                this.finish_account_rule_request_for(&request_host, req_gen, result, cx);
            })
            .ok();
        })
        .detach();
    }

    #[cfg(all(test, unix))]
    fn finish_account_rule_request(
        &mut self,
        result: Result<krill_proto::usage::AccountsSnapshot, String>,
        cx: &mut Context<Self>,
    ) {
        let host = self.account_host.clone();
        self.finish_account_rule_request_for(&host, self.account_rule_generation, result, cx);
    }

    fn finish_account_rule_request_for(
        &mut self,
        request_host: &crate::hosts::HostId,
        req_gen: u64,
        result: Result<krill_proto::usage::AccountsSnapshot, String>,
        cx: &mut Context<Self>,
    ) {
        if self.account_rule_generation == req_gen {
            self.account_rule_pending = false;
        }
        let is_current = accept_account_mutation_reply(
            &self.account_host,
            self.account_rule_generation,
            request_host,
            req_gen,
        );
        match result {
            Ok(snap) => {
                if request_host.is_local() {
                    self.local_accounts_snapshot = snap.clone();
                } else {
                    self.remote_accounts_snapshots
                        .insert(request_host.clone(), snap.clone());
                }
                if is_current {
                    self.accounts_snapshot = snap;
                    self.account_error = None;
                    cx.defer(notify_external_change);
                }
            }
            Err(error) => {
                if is_current {
                    self.account_error = Some(error.into());
                }
            }
        }
        cx.notify();
    }

    /// 렌더는 메모리 캐시만 읽고, 수정 시각 확인·본문 읽기는 백그라운드로 보낸다(AS-06).
    #[cfg(all(test, unix))]
    fn cached_agents_file(&mut self, dir: Option<&Path>, cx: &mut Context<Self>) -> Option<String> {
        self.ensure_agents_file(dir, cx);
        self.agents_file_cache
            .0
            .as_ref()
            .and_then(|(_, body)| body.clone())
    }

    fn ensure_agents_file(&mut self, dir: Option<&Path>, cx: &mut Context<Self>) {
        let Some(dir) = dir else {
            return;
        };
        if self.agents_file_cache.1 {
            return;
        }
        self.agents_file_cache.1 = true;
        let path = dir.join(krill_proto::agent::FILE_NAME);
        let previous = self.agents_file_cache.0.as_ref().map(|(stamp, _)| *stamp);
        let revision = self.file_revision;
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move {
                    let stamp = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
                    if previous == Some(stamp) {
                        None
                    } else {
                        let body = std::fs::read_to_string(path).ok();
                        let parsed = std::sync::Arc::new(
                            krill_proto::agent::Agents::load(body.as_deref()).unwrap_or_default(),
                        );
                        Some(((stamp, body), parsed))
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                this.agents_file_cache.1 = false;
                if this.file_revision != revision {
                    return;
                }
                if let Some((loaded, parsed)) = loaded {
                    this.agents_file_reads += 1;
                    this.agents_file_cache.0 = Some(loaded);
                    this.agents_parsed = Some(parsed);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// 데몬 없이 계정을 바꾸려 하면 막고 "데몬 연결 필요"를 띄운 뒤 다시 연결을 확인한다(OWE-697).
    fn daemon_required(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.accounts_offline {
            return false;
        }
        self.account_error = Some(text::ACCOUNTS_DAEMON_REQUIRED.get().into());
        cx.notify();
        self.refresh_accounts_async(cx);
        true
    }

    /// 계정·호스트 스냅샷을 백그라운드에서 갱신한다. 파일·디렉터리 스캔(`read_codex_rollout`
    /// 포함)을 UI 스레드에서 동기 수행하면 클릭 반응이 늦어진다(AS-06). 진행 중
    /// 요청은 합쳐 하나로만 돌린다. 손상된 `accounts.toml`은 오류로 알린다(AS-04).
    /// 실제 상태 디렉터리에서는 데몬 `ListAccounts` 응답만 쓰고(상태바와 같은 값), 데몬에
    /// 닿지 못하면 로컬 파일을 읽기 전용으로 보인다(OWE-697).
    fn refresh_accounts_if_changed(&mut self, cx: &mut Context<Self>) {
        if self.account_probe_pending {
            return;
        }
        self.account_probe_pending = true;
        let dir = state_dir(cx);
        cx.spawn(async move |this, cx| {
            let stamp = cx
                .background_executor()
                .spawn(async move { account_stamps(dir.as_deref()) })
                .await;
            this.update(cx, |this, cx| {
                this.account_probe_pending = false;
                if this.account_file_stamp != stamp {
                    this.account_file_stamp = stamp;
                    this.refresh_accounts_async(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn refresh_accounts_async(&mut self, cx: &mut Context<Self>) {
        if self.antigravity.state.is_none() && !self.antigravity.busy {
            self.run_antigravity_action(antigravity::AntigravityAction::List, cx);
        }
        if self.accounts_refresh_pending {
            return;
        }
        self.accounts_refresh_pending = true;
        if self.account_host.is_remote() {
            let host = self.account_host.clone();
            let target = self.selected_account_target();
            let before = (self.accounts_snapshot.clone(), self.account_error.clone());
            cx.notify();
            cx.spawn(async move |this, cx| {
                let loaded = cx
                    .background_executor()
                    .spawn(async move {
                        let target = target
                            .ok_or_else(|| text::REMOTE_HOST_DISCONNECTED.get().to_owned())?;
                        let snapshot = crate::accounts::request_target(
                            &target,
                            &krill_proto::usage::UsageRequest::ListAccounts,
                        )?;
                        let orphans = crate::accounts::orphans_target(
                            &target,
                            &krill_proto::usage::UsageRequest::ListOrphanProfiles,
                        )
                        .unwrap_or_default();
                        Ok::<_, String>((snapshot, orphans))
                    })
                    .await;
                this.update(cx, |this, cx| {
                    this.accounts_refresh_pending = false;
                    if this.account_host != host {
                        return;
                    }
                    this.accounts_offline = false;
                    match loaded {
                        Ok((snapshot, orphans)) => {
                            this.orphan_profiles.clone_from(&orphans);
                            this.remote_orphan_profiles.insert(host.clone(), orphans);
                            this.remote_accounts_snapshots
                                .insert(host, snapshot.clone());
                            if !this.account_rule_pending
                                && this.accounts_snapshot == before.0
                                && this.account_error == before.1
                            {
                                this.accounts_snapshot = snapshot;
                                this.account_error = None;
                            }
                        }
                        Err(error) => {
                            this.account_error = Some(error.into());
                        }
                    }
                    cx.notify();
                })
                .ok();
            })
            .detach();
            return;
        }
        let file_revision = self.file_revision;
        cx.notify();
        let before = (self.accounts_snapshot.clone(), self.account_error.clone());
        let home = crate::accounts::default_home();
        let dir = state_dir(cx);
        let daemon = is_daemon_state_dir(dir.as_deref());
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move {
                    let remote = daemon
                        .then(|| krill_proto::daemon::Paths::dev().ok())
                        .flatten()
                        .and_then(|paths| {
                            crate::accounts::request_ipc(
                                &paths,
                                &krill_proto::usage::UsageRequest::ListAccounts,
                            )
                            .ok()
                        });
                    let offline = daemon && remote.is_none();
                    // OWE-704: 구 데몬(FEAT_USAGE_MANAGE 없음)이면 목록 없이 둔다.
                    let orphans = if daemon {
                        krill_proto::daemon::Paths::dev()
                            .ok()
                            .and_then(|paths| {
                                crate::accounts::orphans_ipc(
                                    &paths,
                                    &krill_proto::usage::UsageRequest::ListOrphanProfiles,
                                )
                                .ok()
                            })
                            .unwrap_or_default()
                    } else {
                        crate::accounts::orphans_local(&home, dir.as_deref())
                    };
                    let snapshot = remote
                        .unwrap_or_else(|| crate::accounts::refresh_local(&home, dir.as_deref()));
                    let hosts = crate::ssh_hosts::load_hosts(dir.as_deref());
                    let problem = crate::accounts::load_problem(&home, dir.as_deref());
                    (
                        snapshot,
                        hosts,
                        problem,
                        offline,
                        orphans,
                        account_stamps(dir.as_deref()),
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                this.accounts_refresh_pending = false;
                if this.account_host.is_remote() {
                    if this.file_revision == file_revision {
                        this.ssh_hosts = loaded.1;
                    }
                    this.local_accounts_snapshot = loaded.0;
                    cx.notify();
                    return;
                }
                this.accounts_offline = loaded.3;
                this.orphan_profiles = loaded.4;
                this.account_file_stamp = loaded.5;
                if daemon && !loaded.3 {
                    this.probe_identities(cx);
                }
                // 시작 뒤 처리된 계정 요청의 성공·거부는 오래된 갱신보다 최신이다.
                if !this.account_rule_pending
                    && this.accounts_snapshot == before.0
                    && this.account_error == before.1
                {
                    let mut next = loaded.0;
                    if !daemon {
                        Self::merge_local_snapshot_tails(&this.accounts_snapshot, &mut next);
                    }
                    this.local_accounts_snapshot = next.clone();
                    this.accounts_snapshot = next;
                    this.account_error = loaded.2.map(SharedString::from);
                }
                if this.file_revision == file_revision {
                    this.ssh_hosts = loaded.1;
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn refresh_accounts_manually(&mut self, cx: &mut Context<Self>) {
        let daemon = self.account_host.is_remote() || is_daemon_state_dir(state_dir(cx).as_deref());
        self.apply_account_request(krill_proto::usage::UsageRequest::ListAccounts, cx);
        if daemon {
            if !self.antigravity.busy
                && !self.antigravity.sign_in_busy
                && !self.antigravity.has_own_running_sign_in()
            {
                self.run_antigravity_action(antigravity::AntigravityAction::Usage, cx);
            }
            cx.spawn(async move |this, cx| {
                for delay_ms in [700_u64, 1_100] {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(delay_ms))
                        .await;
                    this.update(cx, |this, cx| {
                        this.refresh_accounts_async(cx);
                    })
                    .ok();
                }
            })
            .detach();
        }
    }

    fn merge_local_snapshot_tails(
        prev: &krill_proto::usage::AccountsSnapshot,
        next: &mut krill_proto::usage::AccountsSnapshot,
    ) {
        if prev.connections.supported {
            next.connections.clone_from(&prev.connections);
        }
        if prev.advanced.supported {
            next.advanced.clone_from(&prev.advanced);
        }
        if prev.details.supported {
            next.details.clone_from(&prev.details);
        }
        if !prev.statuses.is_empty() && next.statuses.is_empty() {
            next.statuses.clone_from(&prev.statuses);
        }
        for acc in &mut next.accounts {
            if acc.usage.is_empty()
                && let Some(prev_acc) = prev
                    .accounts
                    .iter()
                    .find(|a| a.id == acc.id && !a.usage.is_empty())
            {
                acc.usage.clone_from(&prev_acc.usage);
            }
        }
    }

    /// Claude 계정 로그인을 `claude auth status`로 확인한다(OWE-705). 처음 보는 계정만, 백그라운드에서.
    /// 이메일이 빈 계정은 확인된 이메일로 채우고, 자동 라벨(`Claude Code Profile #n`)은 조직 이름으로 바꾼다.
    /// 명령이 없거나 실패하면 아무것도 하지 않는다. 데몬이 있는 실제 상태 디렉터리에서만 부른다.
    fn probe_identities(&mut self, cx: &mut Context<Self>) {
        use krill_proto::usage::{ProviderKind, UsageRequest};
        let todo: Vec<_> = self
            .accounts_snapshot
            .accounts
            .iter()
            .filter(|a| {
                matches!(a.provider, ProviderKind::Claude | ProviderKind::Codex)
                    && !crate::accounts::orca_managed(a)
                    && !self.identities.1.contains(&a.id)
            })
            .cloned()
            .collect();
        if todo.is_empty() {
            return;
        }
        self.identities.1.extend(todo.iter().map(|a| a.id.clone()));
        let before = self.accounts_snapshot.clone();
        cx.spawn(async move |this, cx| {
            let (found, snapshot) = cx
                .background_executor()
                .spawn(async move {
                    let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/zsh".into());
                    let path = crate::onboarding::login_path(&shell)
                        .unwrap_or_else(|| std::env::var_os("PATH").unwrap_or_default());
                    let claude_exe = krill_proto::agent::which("claude", &path);
                    let paths = krill_proto::daemon::Paths::dev().ok();
                    let mut found = Vec::new();
                    let mut snapshot = None;
                    for acc in todo {
                        let identity = match acc.provider {
                            ProviderKind::Claude => {
                                let dir =
                                    (!acc.host_default).then(|| PathBuf::from(&acc.profile_dir));
                                claude_exe.as_deref().and_then(|exe| {
                                    crate::accounts::claude_identity(exe, dir.as_deref())
                                })
                            }
                            ProviderKind::Codex => (!acc.profile_dir.is_empty())
                                .then(|| {
                                    krill_proto::account_login::codex_identity_from_dir(
                                        std::path::Path::new(&acc.profile_dir),
                                    )
                                })
                                .flatten(),
                            _ => None,
                        };
                        let Some(identity) = identity else {
                            continue;
                        };
                        if !acc.host_default && acc.email.as_deref().is_none_or(str::is_empty) {
                            let label = if crate::accounts::auto_label(&acc) {
                                identity
                                    .org_name
                                    .clone()
                                    .unwrap_or_else(|| identity.email.clone())
                            } else {
                                acc.label.clone()
                            };
                            let req = UsageRequest::RenameAccount {
                                provider: acc.provider,
                                account_id: acc.id.clone(),
                                label,
                                email: Some(identity.email.clone()),
                            };
                            if let Some(paths) = paths.as_ref()
                                && let Ok(snap) = crate::accounts::request_ipc(paths, &req)
                            {
                                snapshot = Some(snap);
                            }
                        }
                        found.push((acc.id, identity));
                    }
                    (found, snapshot)
                })
                .await;
            this.update(cx, |this, cx| {
                this.identities.0.extend(found);
                if !this.account_rule_pending
                    && this.accounts_snapshot == before
                    && let Some(snap) = snapshot
                {
                    this.accounts_snapshot = snap;
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 고아 프로필 폴더를 휴지통으로 옮긴다(OWE-704). 실제 상태 디렉터리에서는 데몬이 세션이 쓰는 폴더를 건너뛴다.
    fn purge_orphan_profiles(&mut self, cx: &mut Context<Self>) {
        if self.daemon_required(cx) {
            return;
        }
        let req_gen = self.account_rule_generation;
        if self.account_host.is_remote() {
            let host = self.account_host.clone();
            let target = self.selected_account_target();
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let target = target
                            .ok_or_else(|| text::REMOTE_HOST_DISCONNECTED.get().to_owned())?;
                        crate::accounts::orphans_target(
                            &target,
                            &krill_proto::usage::UsageRequest::PurgeOrphanProfiles,
                        )
                    })
                    .await;
                this.update(cx, |this, cx| {
                    let is_current = accept_account_mutation_reply(
                        &this.account_host,
                        this.account_rule_generation,
                        &host,
                        req_gen,
                    );
                    match result {
                        Ok(left) => {
                            this.remote_orphan_profiles
                                .insert(host.clone(), left.clone());
                            if is_current {
                                this.orphan_profiles = left;
                            }
                        }
                        Err(e) => {
                            if is_current {
                                this.account_error = Some(e.into());
                            }
                        }
                    }
                    cx.notify();
                })
                .ok();
            })
            .detach();
            return;
        }
        let dir = state_dir(cx);
        let request_host = self.account_host.clone();
        if !is_daemon_state_dir(dir.as_deref()) {
            let home = crate::accounts::default_home();
            self.file_job(
                "account-local",
                move || {
                    let result = crate::accounts::request_local(
                        &home,
                        dir.as_deref(),
                        &krill_proto::usage::UsageRequest::PurgeOrphanProfiles,
                    );
                    let orphans = crate::accounts::orphans_local(&home, dir.as_deref());
                    (result, orphans)
                },
                move |this, (result, orphans), cx| {
                    let is_current = accept_account_mutation_reply(
                        &this.account_host,
                        this.account_rule_generation,
                        &request_host,
                        req_gen,
                    );
                    match result {
                        Ok(snapshot) => {
                            this.local_accounts_snapshot = snapshot.clone();
                            if is_current {
                                this.accounts_snapshot = snapshot;
                                this.orphan_profiles = orphans;
                            }
                        }
                        Err(error) => {
                            if is_current {
                                this.account_error =
                                    Some(crate::errors::user_io_error(&error).into());
                            }
                        }
                    }
                    cx.notify();
                },
                cx,
            );
            return;
        }
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let paths = krill_proto::daemon::Paths::dev()
                        .map_err(|e| crate::errors::user_io_error(&e))?;
                    crate::accounts::orphans_ipc(
                        &paths,
                        &krill_proto::usage::UsageRequest::PurgeOrphanProfiles,
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                let is_current = accept_account_mutation_reply(
                    &this.account_host,
                    this.account_rule_generation,
                    &request_host,
                    req_gen,
                );
                if is_current {
                    match result {
                        Ok(left) => this.orphan_profiles = left,
                        Err(e) => this.account_error = Some(e.into()),
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Claude·Codex는 백그라운드, agy·OpenCode는 안내 후 터미널에서 로그인한다.
    /// 원격 호스트를 선택 중이면 모든 제공자를 원격 터미널 안내 카드로 처리한다.
    /// 브라우저 로그인이 끝나기 전에는 `login_pending`을 유지해 진행 표시·[링크 복사]·[취소]를 보이고,
    /// 스레드가 남긴 [`crate::accounts::LoginOutcome`]으로 성공·실패·취소를 닫는다(OWE-881).
    fn login_account(
        &mut self,
        provider: krill_proto::usage::ProviderKind,
        account: Option<krill_proto::usage::AccountInfo>,
        cx: &mut Context<Self>,
    ) {
        self.login_account_with_mode(provider, account, true, cx);
    }

    fn login_account_with_mode(
        &mut self,
        provider: krill_proto::usage::ProviderKind,
        account: Option<krill_proto::usage::AccountInfo>,
        open_browser: bool,
        cx: &mut Context<Self>,
    ) {
        use krill_proto::usage::UsageRequest;
        if self.account_rule_pending || self.login_pending.is_some() {
            return;
        }
        if self.account_host.is_remote()
            || !matches!(
                provider,
                krill_proto::usage::ProviderKind::Claude | krill_proto::usage::ProviderKind::Codex
            )
        {
            // 대화형 로그인은 안내 카드에서 [터미널에서 실행]을 눌러야 명령이 간다.
            // 예전처럼 호출 즉시 큐에 넣고 설정 화면을 닫지 않는다.
            self.terminal_login_provider = Some(provider);
            self.terminal_login_account = account;
            self.accounts_expanded.insert(provider);
            self.account_error = None;
            cx.notify();
            return;
        }
        if self.daemon_required(cx) {
            return;
        }
        let n = self.added_counter;
        self.added_counter = self.added_counter.saturating_add(1);
        self.account_rule_pending = true;
        self.account_error = None;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let paths = krill_proto::daemon::Paths::dev()
                        .map_err(|e| crate::errors::user_io_error(&e))?;
                    let (account, newly_added) = if let Some(account) = account {
                        (account, false)
                    } else {
                        // 같은 라벨의 AddAccount는 기존 계정을 고친다(멱등). 화면 스냅샷은 비었거나 낡을 수 있어
                        // (설정을 막 열었거나 CLI로 추가) 데몬 목록을 새로 받아 라벨을 고른다.
                        let existing =
                            crate::accounts::request_ipc(&paths, &UsageRequest::ListAccounts)?
                                .accounts;
                        let mut next = n;
                        let label = loop {
                            let label = format!("{} Profile #{next}", provider.display_name());
                            if !existing
                                .iter()
                                .any(|a| a.provider == provider && a.label == label)
                            {
                                break label;
                            }
                            next = next.saturating_add(1);
                        };
                        let snap = crate::accounts::request_ipc(
                            &paths,
                            &UsageRequest::AddAccount {
                                provider,
                                label: label.clone(),
                                email: None,
                                profile_dir: String::new(),
                            },
                        )?;
                        let added = snap
                            .accounts
                            .into_iter()
                            .find(|a| a.provider == provider && a.label == label)
                            .ok_or_else(|| text::ACCOUNTS_PROFILE_MISSING.get().to_owned())?;
                        // 그사이 같은 라벨이 생겨 기존 계정이 돌아왔으면, 로그인을 취소해도 정리(삭제)하지 않는다.
                        let newly_added = !existing.iter().any(|a| a.id == added.id);
                        (added, newly_added)
                    };
                    let cancel = crate::accounts::start_login_with_mode(
                        &paths,
                        &account,
                        newly_added,
                        open_browser,
                    )?;
                    Ok::<_, String>((account, cancel))
                })
                .await;
            this.update(cx, |this, cx| {
                this.account_rule_pending = false;
                // 갱신을 먼저 예약해야 뒤이은 오류가 갱신 완료에 지워지지 않는다.
                this.refresh_accounts_async(cx);
                match result {
                    Ok((account, cancel)) => {
                        let initial_url = crate::accounts::login_url(&account.id);
                        let copied = !open_browser && initial_url.is_some();
                        if let Some(url) = initial_url.as_ref().filter(|_| !open_browser) {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(url.clone()));
                        }
                        this.accounts_expanded.insert(account.provider);
                        this.login_pending = Some(PendingLogin {
                            account_id: account.id.clone(),
                            cancel,
                            cancelling: false,
                            started: std::time::Instant::now(),
                            url: initial_url,
                            copy_on_ready: !open_browser && !copied,
                            copied,
                        });
                        // 결과 폴링: 스레드가 남긴 LoginOutcome이 있거나 타임아웃이면 닫는다.
                        cx.spawn(async move |this, cx| {
                            loop {
                                let wait = this
                                    .read_with(cx, |this, _| {
                                        if this
                                            .login_pending
                                            .as_ref()
                                            .is_some_and(|p| p.url.is_none())
                                        {
                                            LOGIN_URL_POLL_INTERVAL
                                        } else {
                                            LOGIN_POLL_INTERVAL
                                        }
                                    })
                                    .unwrap_or(LOGIN_POLL_INTERVAL);
                                cx.background_executor().timer(wait).await;
                                let settled = this
                                    .update(cx, SettingsView::poll_login_once)
                                    .unwrap_or(true);
                                if settled {
                                    break;
                                }
                            }
                        })
                        .detach();
                    }
                    Err(e) => this.account_error = Some(e.into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 로그인 결과 폴링 한 걸음(OWE-881). 끝나면 `true`. 테스트에서 직접 부른다.
    fn poll_login_once(&mut self, cx: &mut Context<Self>) -> bool {
        let (account_id, timed_out) = match self.login_pending.as_ref() {
            Some(pending) => (
                pending.account_id.clone(),
                pending.started.elapsed() >= LOGIN_WAIT_TIMEOUT,
            ),
            None => return true,
        };
        if let Some(pending) = self.login_pending.as_mut()
            && pending.url.is_none()
            && let Some(url) = crate::accounts::login_url(&account_id)
        {
            if pending.copy_on_ready {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(url.clone()));
                pending.copy_on_ready = false;
                pending.copied = true;
            }
            pending.url = Some(url);
            cx.notify();
        }
        match crate::accounts::take_login_outcome(&account_id) {
            None => {
                if !timed_out {
                    return false;
                }
                // 갱신을 먼저 예약해야 완료 시점이 오류보다 앞서 오류가 유지된다.
                // 반대로 하면 갱신 완료가 시간 초과 안내를 지워 버린다.
                self.login_pending = None;
                self.refresh_accounts_async(cx);
                self.account_error = Some(text::ACCOUNT_LOGIN_TIMED_OUT.get().into());
                cx.notify();
                true
            }
            Some(outcome) => {
                self.login_pending = None;
                if outcome == crate::accounts::LoginOutcome::Succeeded {
                    for id in [
                        account_id.as_str(),
                        "codex-host",
                        "claude-host",
                        "agy-host",
                        "opencode-host",
                    ] {
                        self.identities.0.remove(id);
                        self.identities.1.remove(id);
                    }
                }
                self.refresh_accounts_async(cx);
                match outcome {
                    crate::accounts::LoginOutcome::Succeeded => {
                        if self.account_host.is_remote()
                            || is_daemon_state_dir(state_dir(cx).as_deref())
                        {
                            cx.spawn(async move |this, cx| {
                                for delay_ms in [700_u64, 1_500] {
                                    cx.background_executor()
                                        .timer(std::time::Duration::from_millis(delay_ms))
                                        .await;
                                    this.update(cx, |this, cx| {
                                        this.refresh_accounts_async(cx);
                                    })
                                    .ok();
                                }
                            })
                            .detach();
                        }
                    }
                    crate::accounts::LoginOutcome::Cancelled => {}
                    crate::accounts::LoginOutcome::Failed(reason) => {
                        let msg = match reason {
                            crate::accounts::LoginFailReason::TimedOut => {
                                text::ACCOUNT_LOGIN_TIMED_OUT.get()
                            }
                            crate::accounts::LoginFailReason::SpawnFailed => {
                                text::ACCOUNT_LOGIN_SPAWN_FAILED.get()
                            }
                            crate::accounts::LoginFailReason::Unsuccessful => {
                                text::ACCOUNT_LOGIN_FAILED.get()
                            }
                        };
                        self.account_error = Some(msg.into());
                    }
                }
                cx.notify();
                true
            }
        }
    }

    /// 진행 중 브라우저 로그인의 인증 링크를 클립보드에 복사한다.
    /// 아직 CLI가 링크를 내보내기 전이면 준비되는 즉시 복사하도록 예약한다.
    fn copy_pending_login_link(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.login_pending.as_mut() else {
            return;
        };
        if pending.url.is_none() {
            pending.url = crate::accounts::login_url(&pending.account_id);
        }
        if let Some(url) = pending.url.clone() {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(url));
            pending.copy_on_ready = false;
            pending.copied = true;
        } else {
            pending.copy_on_ready = true;
        }
        cx.notify();
    }

    /// 진행 중 브라우저 로그인을 취소한다(OWE-881). 스레드가 자식 CLI를 죽이고
    /// 정리한 뒤 남긴 `Cancelled`를 모니터가 보고 `login_pending`을 치운다.
    fn cancel_login(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.login_pending.as_mut() else {
            return;
        };
        if pending.cancelling {
            return;
        }
        pending.cancelling = true;
        pending
            .cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
        cx.notify();
    }

    /// 대화형 로그인 안내 카드의 [터미널에서 실행]. 사용자가 직접 누른 뒤라
    /// 설정 화면이 닫히고 활성 터미널에서 로그인 명령이 실행돼도 된다.
    fn run_terminal_login(&mut self, cx: &mut Context<Self>) {
        use krill_proto::usage::UsageRequest;
        if self.account_rule_pending || self.daemon_required(cx) {
            return;
        }
        let Some(provider) = self.terminal_login_provider.take() else {
            return;
        };
        let account = self.terminal_login_account.take();
        let host = self.account_host.clone();
        let remote_target = host.is_remote().then(|| self.selected_account_target());
        let dir = state_dir(cx);
        let daemon = is_daemon_state_dir(dir.as_deref());
        let n = self.added_counter;
        let home = cfg!(test)
            .then(|| dir.as_ref().map(|d| d.join("test-home")))
            .flatten()
            .unwrap_or_else(crate::accounts::default_home);
        self.added_counter = n.saturating_add(1);
        let request = move || {
            let paths = if remote_target.is_none() && daemon {
                Some(
                    krill_proto::daemon::Paths::dev()
                        .map_err(|e| crate::errors::user_io_error(&e))?,
                )
            } else {
                None
            };
            let send = |req: &UsageRequest| match &remote_target {
                Some(Some(target)) => crate::accounts::request_target(target, req),
                Some(None) => Err(text::REMOTE_HOST_DISCONNECTED.get().to_owned()),
                None => match &paths {
                    Some(paths) => crate::accounts::request_ipc(paths, req),
                    None => crate::accounts::request_local(&home, dir.as_deref(), req)
                        .map_err(|e| crate::errors::user_io_error(&e)),
                },
            };
            let snap = send(&UsageRequest::ListAccounts)?;
            let account = if let Some(account) = account {
                account
            } else {
                let mut next = n;
                let label = loop {
                    let label = format!("{} Profile #{next}", provider.display_name());
                    if !snap
                        .accounts
                        .iter()
                        .any(|a| a.provider == provider && a.label == label)
                    {
                        break label;
                    }
                    next = next.saturating_add(1);
                };
                send(&UsageRequest::AddAccount {
                    provider,
                    label: label.clone(),
                    email: None,
                    profile_dir: String::new(),
                })?
                .accounts
                .into_iter()
                .find(|a| a.provider == provider && a.label == label)
                .ok_or_else(|| text::ACCOUNTS_PROFILE_MISSING.get().to_owned())?
            };
            Ok::<_, String>((
                send(&UsageRequest::ListAccounts)?,
                crate::accounts::terminal_login_command(&account),
            ))
        };
        {
            let req_gen = self.account_rule_generation.wrapping_add(1);
            self.account_rule_generation = req_gen;
            self.account_rule_pending = true;
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move { request() })
                    .await;
                this.update(cx, |this, cx| {
                    if this.account_rule_generation == req_gen {
                        this.account_rule_pending = false;
                    }
                    let is_current = accept_account_mutation_reply(
                        &this.account_host,
                        this.account_rule_generation,
                        &host,
                        req_gen,
                    );
                    match result {
                        Ok((snap, command)) => {
                            if host.is_local() {
                                this.local_accounts_snapshot = snap.clone();
                            } else {
                                this.remote_accounts_snapshots
                                    .insert(host.clone(), snap.clone());
                            }
                            if is_current {
                                this.accounts_snapshot = snap;
                                this.account_error = None;
                                queue_terminal_command_on(host, &command, cx);
                            }
                        }
                        Err(error) => {
                            if is_current {
                                this.account_error = Some(error.into());
                            }
                        }
                    }
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        cx.notify();
    }

    fn opencode_home_and_state(cx: &App) -> (std::path::PathBuf, Option<std::path::PathBuf>) {
        let dir = state_dir(cx);
        let home = cfg!(test)
            .then(|| dir.as_ref().map(|d| d.join("test-home")))
            .flatten()
            .unwrap_or_else(crate::accounts::default_home);
        (home, dir)
    }

    fn ensure_opencode_api_key_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Entity<gpui_component::input::InputState> {
        if let Some(input) = self.opencode_api_key_input.clone() {
            crate::i18n::sync_input_placeholder(
                &input,
                text::OPENCODE_APIKEY_PLACEHOLDER.get(),
                window,
                cx,
            );
            return input;
        }
        let input = cx.new(|cx| {
            gpui_component::input::InputState::new(window, cx)
                .placeholder(text::OPENCODE_APIKEY_PLACEHOLDER.get())
                .masked(true)
        });
        self.opencode_api_key_input = Some(input.clone());
        input
    }

    /// 제공자 키가 저장되어 있는지 처음 한 번만 뒤에서 읽는다. 그 뒤로는 저장과 지우기가 값을 갱신하므로
    /// 그리는 동안 파일을 읽지 않는다.
    fn load_opencode_api_key_state(&mut self, cx: &mut Context<Self>) {
        if self.opencode_api_key_load_started || !self.account_host.is_local() {
            return;
        }
        self.opencode_api_key_load_started = true;
        let (home, dir) = Self::opencode_home_and_state(cx);
        cx.spawn(async move |this, cx| {
            let configured =
                cx.background_executor()
                    .spawn(async move {
                        crate::accounts::opencode_go::has_override(&home, dir.as_deref())
                    })
                    .await;
            this.update(cx, |this, cx| {
                // 읽는 사이 저장이나 지우기가 끝났으면 그 값이 더 새롭다.
                if this.opencode_api_key_configured.is_none() {
                    this.opencode_api_key_configured = Some(configured);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn save_opencode_api_key(&mut self, cx: &mut Context<Self>) {
        let key = self
            .opencode_api_key_input
            .as_ref()
            .map(|i| i.read(cx).value().trim().to_owned())
            .unwrap_or_default();
        if key.is_empty() {
            self.opencode_api_key_error = Some(text::OPENCODE_APIKEY_EMPTY.get().into());
            cx.notify();
            return;
        }
        let (home, dir) = Self::opencode_home_and_state(cx);
        self.opencode_api_key_pending = true;
        self.opencode_api_key_error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_executor()
                .spawn(async move {
                    crate::accounts::opencode_go::save_override(&home, dir.as_deref(), &key)
                })
                .await;
            this.update(cx, |this, cx| {
                this.opencode_api_key_pending = false;
                match saved {
                    Ok(()) => {
                        this.opencode_api_key_configured = Some(true);
                        this.opencode_api_key_error = None;
                        this.opencode_api_key_input = None;
                    }
                    Err(e) => {
                        this.opencode_api_key_error = Some(crate::errors::user_io_error(&e).into());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn clear_opencode_api_key(&mut self, cx: &mut Context<Self>) {
        let (home, dir) = Self::opencode_home_and_state(cx);
        self.opencode_api_key_pending = true;
        self.opencode_api_key_error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let cleared = cx
                .background_executor()
                .spawn(async move {
                    crate::accounts::opencode_go::clear_override(&home, dir.as_deref())
                })
                .await;
            this.update(cx, |this, cx| {
                this.opencode_api_key_pending = false;
                match cleared {
                    Ok(()) => {
                        this.opencode_api_key_configured = Some(false);
                        this.opencode_api_key_error = None;
                    }
                    Err(e) => {
                        this.opencode_api_key_error = Some(crate::errors::user_io_error(&e).into());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 셸이 이 창의 기본 계정 전환을 외부 전환으로 오인하지 않게 표식을 남긴다.
    fn mark_in_app_switch(&self, req: &krill_proto::usage::UsageRequest, cx: &mut App) {
        if let krill_proto::usage::UsageRequest::SwitchAccount {
            provider,
            account_id,
        }
        | krill_proto::usage::UsageRequest::SwitchAccountOnly {
            provider,
            account_id,
        } = req
        {
            crate::accounts::mark_in_app_switch(
                self.account_host.clone(),
                *provider,
                account_id.clone(),
                cx,
            );
        }
    }

    pub fn apply_account_request(
        &mut self,
        req: krill_proto::usage::UsageRequest,
        cx: &mut Context<Self>,
    ) {
        let listing = matches!(req, krill_proto::usage::UsageRequest::ListAccounts);
        if let krill_proto::usage::UsageRequest::AddAccount { provider, .. } = &req {
            self.accounts_expanded.insert(*provider);
        }
        if !listing && self.daemon_required(cx) {
            return;
        }
        if self.account_host.is_remote() {
            if listing {
                self.refresh_accounts_async(cx);
                return;
            }
            if self.account_rule_pending {
                return;
            }
            let Some(target) = self.selected_account_target() else {
                self.account_error = Some(text::REMOTE_HOST_DISCONNECTED.get().into());
                cx.notify();
                return;
            };
            self.mark_in_app_switch(&req, cx);
            self.spawn_account_rule_request(
                async move { crate::accounts::request_target(&target, &req) },
                cx,
            );
            return;
        }
        let dir = state_dir(cx);
        // 테스트용 임시 상태 디렉터리에서는 데몬 없이 로컬 파일로 동기 처리한다.
        if !is_daemon_state_dir(dir.as_deref()) {
            let home = crate::accounts::default_home();
            let prev = self.accounts_snapshot.clone();
            let request_host = self.account_host.clone();
            let req_gen = self.account_rule_generation;
            self.account_error = None;
            self.mark_in_app_switch(&req, cx);
            self.file_job(
                "account-local",
                move || crate::accounts::request_local(&home, dir.as_deref(), &req),
                move |this, result, cx| {
                    let is_current = accept_account_mutation_reply(
                        &this.account_host,
                        this.account_rule_generation,
                        &request_host,
                        req_gen,
                    );
                    match result {
                        Ok(mut snap) => {
                            Self::merge_local_snapshot_tails(&prev, &mut snap);
                            this.local_accounts_snapshot = snap.clone();
                            if is_current {
                                this.accounts_snapshot = snap;
                                this.account_error = None;
                                cx.defer(notify_external_change);
                            }
                        }
                        Err(error) => {
                            if is_current {
                                this.account_error =
                                    Some(crate::errors::user_io_error(&error).into());
                            }
                        }
                    }
                },
                cx,
            );
            return;
        }
        // 실제 상태 디렉터리에서는 데몬이 확정 경로다. 로컬을 먼저 쓰면 데몬
        // 거부와 갈라지는 split-brain이 되므로(AS-03) 데몬에만 백그라운드로 묻고,
        // 파일 스캔도 UI 스레드에서 하지 않는다(AS-06).
        if listing {
            self.refresh_accounts_async(cx);
            return;
        }
        if !self.account_rule_pending {
            self.mark_in_app_switch(&req, cx);
        }
        self.spawn_account_rule_request(
            async move {
                let paths = krill_proto::daemon::Paths::dev().ok();
                crate::accounts::request(paths.as_ref(), &req)
            },
            cx,
        );
    }

    /// 기본 계정 전환. 메인 창이 등록돼 있으면 실행 중 세션 정책(묻기·재시작·유지)을
    /// 그쪽에서 적용하고, 없으면 기존 `SwitchAccount`로 바꾼다.
    fn switch_default_account(
        &mut self,
        provider: krill_proto::usage::ProviderKind,
        account_id: String,
        cx: &mut Context<Self>,
    ) {
        if self.daemon_required(cx) || self.account_rule_pending {
            return;
        }
        if dispatch_account_switch(&self.account_host, provider, &account_id, cx) {
            return;
        }
        self.apply_account_request(
            krill_proto::usage::UsageRequest::SwitchAccount {
                provider,
                account_id,
            },
            cx,
        );
    }

    fn consume_reset_credit(
        &mut self,
        provider: krill_proto::usage::ProviderKind,
        account_id: String,
        cx: &mut Context<Self>,
    ) {
        use crate::i18n::catalog::status as status_text;
        use krill_proto::usage::{ResetConsumeOutcome, UsageRequest};
        if self.account_rule_pending || self.daemon_required(cx) {
            return;
        }
        let host = self.account_host.clone();
        let target = if host.is_remote() {
            let Some(target) = self.selected_account_target() else {
                self.account_error = Some(text::REMOTE_HOST_DISCONNECTED.get().into());
                cx.notify();
                return;
            };
            target
        } else {
            let Ok(paths) = krill_proto::daemon::Paths::dev() else {
                self.account_error = Some(text::ACCOUNTS_DAEMON_REQUIRED.get().into());
                cx.notify();
                return;
            };
            crate::hosts::HostTarget::local(paths)
        };
        let req = UsageRequest::ConsumeResetCredit {
            provider,
            account_id,
        };
        let req_gen = self.account_rule_generation.wrapping_add(1);
        self.account_rule_generation = req_gen;
        self.account_rule_pending = true;
        self.account_error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let consumed = crate::accounts::consume_reset_credit_target(&target, &req)?;
                    drop(crate::accounts::request_target(
                        &target,
                        &UsageRequest::RefreshUsage,
                    ));
                    Ok::<_, String>(consumed)
                })
                .await;
            this.update(cx, |this, cx| {
                if this.account_rule_generation == req_gen {
                    this.account_rule_pending = false;
                }
                let is_current = accept_account_mutation_reply(
                    &this.account_host,
                    this.account_rule_generation,
                    &host,
                    req_gen,
                );
                let mut next_error: Option<SharedString> = None;
                let mut notify_external = false;
                match result {
                    Ok(consumed) => {
                        if host.is_local() {
                            this.local_accounts_snapshot = consumed.snapshot.clone();
                        } else {
                            this.remote_accounts_snapshots
                                .insert(host.clone(), consumed.snapshot.clone());
                        }
                        if is_current {
                            this.accounts_snapshot = consumed.snapshot;
                            match consumed.outcome {
                                ResetConsumeOutcome::Reset
                                | ResetConsumeOutcome::AlreadyRedeemed => {
                                    notify_external = true;
                                }
                                ResetConsumeOutcome::NoCredit => {
                                    next_error = Some(
                                        status_text::PROVIDER_RESET_USAGE_NO_CREDIT.get().into(),
                                    );
                                }
                                ResetConsumeOutcome::NothingToReset => {
                                    next_error = Some(
                                        status_text::PROVIDER_RESET_USAGE_NOTHING.get().into(),
                                    );
                                }
                            }
                        }
                    }
                    Err(err) => {
                        if is_current {
                            next_error = Some(err.into());
                        }
                    }
                }
                if is_current {
                    this.account_error = None;
                    this.refresh_accounts_async(cx);
                    this.account_error = next_error;
                    if notify_external {
                        cx.defer(notify_external_change);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn import_ssh_hosts(&mut self, cx: &mut Context<Self>) {
        let dir = state_dir(cx);
        self.file_job(
            "ssh-edit",
            move || crate::ssh_hosts::import_from_ssh_config(dir.as_deref(), None),
            |this, result, cx| match result {
                Ok(hosts) => {
                    this.ssh_hosts = hosts;
                    cx.defer(notify_external_change);
                }
                Err(error) => this.ssh_status = Some(error.to_string().into()),
            },
            cx,
        );
    }

    /// 호스트 목록이 바뀌었으면 같은 기기 중복을 백그라운드에서 다시 구한다.
    fn refresh_ssh_duplicates(&mut self, cx: &mut Context<Self>) {
        if self.ssh_duplicates_for.as_ref() == Some(&self.ssh_hosts) {
            return;
        }
        let hosts = self.ssh_hosts.clone();
        let requested_hosts = hosts.clone();
        self.ssh_duplicates_for = Some(hosts.clone());
        cx.spawn(async move |this, cx| {
            let dups = cx
                .background_executor()
                .spawn(async move { crate::ssh_hosts::duplicate_hosts(&hosts) })
                .await;
            this.update(cx, |this, cx| {
                if this.ssh_duplicates_for.as_ref() == Some(&requested_hosts)
                    && this.ssh_hosts == requested_hosts
                {
                    this.ssh_duplicates = dups;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// 같은 기기 중복 등록을 지운다(먼저 등록한 항목만 남긴다).
    pub fn remove_ssh_duplicates(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<String> = self
            .ssh_duplicates
            .iter()
            .map(|(id, _)| id.clone())
            .collect();
        let dir = state_dir(cx);
        let expected = self.ssh_hosts.clone();
        self.file_job(
            "ssh-edit",
            move || crate::ssh_hosts::remove_hosts_if_current(dir.as_deref(), &ids, &expected),
            move |this, result, cx| {
                match result {
                    Ok(hosts) => {
                        let live: std::collections::BTreeSet<_> =
                            hosts.iter().map(|h| h.id.clone()).collect();
                        this.ssh_hosts = hosts;
                        this.ssh_duplicates.clear();
                        this.ssh_host_statuses.retain(|id, _| live.contains(id));
                        this.ssh_remote_infos.retain(|id, _| live.contains(id));
                        cx.defer(notify_external_change);
                    }
                    Err(error) => this.ssh_status = Some(error.to_string().into()),
                }
                cx.notify();
            },
            cx,
        );
    }

    pub fn remove_ssh_host(&mut self, id: &str, cx: &mut Context<Self>) {
        let dir = state_dir(cx);
        let id = id.to_owned();
        let bg_id = id.clone();
        self.file_job(
            "ssh-edit",
            move || crate::ssh_hosts::remove_host(dir.as_deref(), &bg_id),
            move |this, result, cx| {
                let hosts = match result {
                    Ok(hosts) => hosts,
                    Err(error) => {
                        this.ssh_status = Some(error.to_string().into());
                        return;
                    }
                };
                this.ssh_hosts = hosts;
                this.ssh_host_statuses.remove(&id);
                this.ssh_remote_infos.remove(&id);
                if let Some(form) = &mut this.ssh_form
                    && form.editing_id.as_deref() == Some(id.as_str())
                {
                    form.editing_id = None;
                    form.error = None;
                }
                if this
                    .ssh_auth_failed_host
                    .as_ref()
                    .is_some_and(|h| h.id == id)
                {
                    this.ssh_auth_failed_host = None;
                }
                if this
                    .ssh_keygen_confirm_host
                    .as_ref()
                    .is_some_and(|h| h.id == id)
                {
                    this.ssh_keygen_confirm_host = None;
                }
                cx.defer(notify_external_change);
                cx.notify();
            },
            cx,
        );
    }

    pub fn ssh_host_status(&self, id: &str) -> SshHostCardStatus {
        self.ssh_host_statuses.get(id).copied().unwrap_or_default()
    }

    pub fn editing_ssh_host_id(&self) -> Option<&str> {
        self.ssh_form.as_ref().and_then(|f| f.editing_id.as_deref())
    }

    pub fn start_edit_ssh_host(
        &mut self,
        host: &crate::ssh_hosts::SshHost,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_ssh_form(window, cx);
        let Some(form) = &mut self.ssh_form else {
            return;
        };
        form.editing_id = Some(host.id.clone());
        form.error = None;
        let label_input = form.label.clone();
        let addr_input = form.address.clone();
        let port_input = form.port.clone();
        let key_input = form.identity_file.clone();
        let label = host.label.clone();
        let addr = host.destination.clone();
        let port = host.port.map(|p| p.to_string()).unwrap_or_default();
        let key = host.identity_file.clone().unwrap_or_default();
        label_input.update(cx, |s, cx| s.set_value(label, window, cx));
        addr_input.update(cx, |s, cx| s.set_value(addr, window, cx));
        port_input.update(cx, |s, cx| s.set_value(port, window, cx));
        key_input.update(cx, |s, cx| s.set_value(key, window, cx));
        cx.notify();
    }

    pub fn cancel_edit_ssh_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.ssh_form else {
            return;
        };
        form.editing_id = None;
        form.error = None;
        let label_input = form.label.clone();
        let addr_input = form.address.clone();
        let port_input = form.port.clone();
        let key_input = form.identity_file.clone();
        label_input.update(cx, |s, cx| s.set_value("", window, cx));
        addr_input.update(cx, |s, cx| s.set_value("", window, cx));
        port_input.update(cx, |s, cx| s.set_value("", window, cx));
        key_input.update(cx, |s, cx| s.set_value("", window, cx));
        cx.notify();
    }

    fn ensure_ssh_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(form) = &self.ssh_form {
            let (label, address, port, identity_file) = (
                form.label.clone(),
                form.address.clone(),
                form.port.clone(),
                form.identity_file.clone(),
            );
            crate::i18n::sync_input_placeholder(
                &label,
                text::SSH_NAME_PLACEHOLDER.get(),
                window,
                cx,
            );
            crate::i18n::sync_input_placeholder(
                &address,
                text::SSH_ADDRESS_PLACEHOLDER.get(),
                window,
                cx,
            );
            crate::i18n::sync_input_placeholder(
                &port,
                text::SSH_PORT_PLACEHOLDER.get(),
                window,
                cx,
            );
            crate::i18n::sync_input_placeholder(
                &identity_file,
                text::SSH_KEY_PLACEHOLDER.get(),
                window,
                cx,
            );
            return;
        }
        let label = cx.new(|cx| {
            gpui_component::input::InputState::new(window, cx)
                .placeholder(text::SSH_NAME_PLACEHOLDER.get())
        });
        let address = cx.new(|cx| {
            gpui_component::input::InputState::new(window, cx)
                .placeholder(text::SSH_ADDRESS_PLACEHOLDER.get())
        });
        let port = cx.new(|cx| {
            gpui_component::input::InputState::new(window, cx)
                .placeholder(text::SSH_PORT_PLACEHOLDER.get())
        });
        let identity_file = cx.new(|cx| {
            gpui_component::input::InputState::new(window, cx)
                .placeholder(text::SSH_KEY_PLACEHOLDER.get())
        });
        // 입력칸 Enter 제출(Orca `SshTargetForm` form onSubmit 대응, OWE-884).
        // 네 칸 중 어디서 Enter를 눌러도 추가·저장 버튼과 같은 경로로 제출한다.
        let mut subs = Vec::with_capacity(4);
        for input in [&label, &address, &port, &identity_file] {
            subs.push(cx.subscribe_in(
                input,
                window,
                |this, input, event: &gpui_component::input::InputEvent, window, cx| {
                    if matches!(
                        event,
                        gpui_component::input::InputEvent::PressEnter {
                            secondary: false,
                            shift: false,
                        }
                    ) && !crate::jump::entity_input_is_composing(input, window, cx)
                    {
                        this.submit_ssh_host_form(window, cx);
                    }
                },
            ));
        }
        self.ssh_form = Some(SshForm {
            label,
            address,
            port,
            identity_file,
            editing_id: None,
            error: None,
            _subs: subs,
        });
    }

    fn ssh_error_message(err: crate::ssh_hosts::HostInputError) -> &'static str {
        match err {
            crate::ssh_hosts::HostInputError::EmptyAddress => text::SSH_ERR_EMPTY_ADDRESS.get(),
            crate::ssh_hosts::HostInputError::InvalidAddress => text::SSH_ERR_INVALID_ADDRESS.get(),
            crate::ssh_hosts::HostInputError::InvalidPort => text::SSH_ERR_INVALID_PORT.get(),
            crate::ssh_hosts::HostInputError::InvalidIdentityFile => {
                text::SSH_ERR_INVALID_KEY.get()
            }
        }
    }

    /// Validate immediately and queue `hosts.toml` persistence; completion reports storage errors.
    /// Input fields are cleared only after a successful write and only if the user has not edited them.
    pub fn submit_ssh_host(
        &mut self,
        label: &str,
        address: &str,
        port: &str,
        identity_file: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), crate::ssh_hosts::HostInputError> {
        let valid = match crate::ssh_hosts::validate_host_input(label, address, port, identity_file)
        {
            Ok(v) => v,
            Err(err) => {
                let msg: SharedString = Self::ssh_error_message(err).into();
                if let Some(form) = &mut self.ssh_form {
                    form.error = Some(msg.clone());
                }
                self.ssh_status = Some(msg);
                cx.notify();
                return Err(err);
            }
        };
        let dir = state_dir(cx);
        let editing_id = self.ssh_form.as_ref().and_then(|f| f.editing_id.clone());
        let initial_form_values = self.ssh_form.as_ref().map(|form| {
            [
                form.label.read(cx).value().to_string(),
                form.address.read(cx).value().to_string(),
                form.port.read(cx).value().to_string(),
                form.identity_file.read(cx).value().to_string(),
            ]
        });
        let submitted_edit_id = editing_id.clone();
        let label = valid.label.clone();
        let destination = valid.destination.clone();
        let editing = editing_id.is_some();
        self.file_job(
            "ssh-edit",
            move || {
                if let Some(id) = &editing_id {
                    crate::ssh_hosts::update_host(
                        dir.as_deref(),
                        id,
                        &valid.label,
                        &valid.destination,
                        valid.port,
                        valid.identity_file,
                    )
                } else {
                    crate::ssh_hosts::add_host(
                        dir.as_deref(),
                        &valid.label,
                        &valid.destination,
                        valid.port,
                        valid.identity_file,
                    )
                }
            },
            move |this, result, cx| match result {
                Ok(hosts) => {
                    this.ssh_hosts = hosts;
                    if !editing
                        && this.machine_add == Some(crate::machines::AddMethod::Ssh)
                        && let Some(host) = this
                            .ssh_hosts
                            .iter()
                            .find(|h| h.label == label && h.destination == destination)
                    {
                        this.machine_open = Some(crate::hosts::HostId::Remote(host.id.clone()));
                        this.machine_add = None;
                    }
                    cx.spawn(async move |this, cx| {
                        this.update_in(cx, |this, window, cx| {
                            let Some(form) = &mut this.ssh_form else {
                                return;
                            };
                            let Some(submitted) = initial_form_values else {
                                return;
                            };
                            let inputs =
                                [&form.label, &form.address, &form.port, &form.identity_file];
                            if form.editing_id != submitted_edit_id
                                || inputs
                                    .iter()
                                    .zip(&submitted)
                                    .any(|(input, value)| input.read(cx).value().as_str() != value)
                            {
                                return;
                            }
                            let inputs = inputs.map(Clone::clone);
                            form.editing_id = None;
                            form.error = None;
                            for input in inputs {
                                input.update(cx, |input, cx| input.set_value("", window, cx));
                            }
                            cx.notify();
                        })
                        .ok();
                    })
                    .detach();
                    let message = if editing {
                        text::SSH_UPDATED
                    } else {
                        text::SSH_ADDED
                    };
                    this.ssh_status = Some(message.format(&[("label", &label)]).into());
                    cx.defer(notify_external_change);
                }
                Err(error) => {
                    let message: SharedString = error.to_string().into();
                    if let Some(form) = &mut this.ssh_form {
                        form.error = Some(message.clone());
                    }
                    this.ssh_status = Some(message);
                }
            },
            cx,
        );
        Ok(())
    }

    fn submit_ssh_host_form(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.ssh_form else {
            return;
        };
        let label = form.label.read(cx).value().to_string();
        let address = form.address.read(cx).value().to_string();
        let port = form.port.read(cx).value().to_string();
        let identity_file = form.identity_file.read(cx).value().to_string();
        self.submit_ssh_host(&label, &address, &port, &identity_file, cx)
            .ok();
    }

    /// Tailscale 피어 목록을 백그라운드 실행기에서 조회해 갱신한다(UI 스레드 블로킹 금지).
    pub fn refresh_tailscale_peers(&mut self, cx: &mut Context<Self>) {
        if self.tailscale_pending {
            return;
        }
        self.tailscale_loaded = true;
        if (cfg!(test) || krill_log::is_test_process())
            && std::env::var_os("KRILL_TAILSCALE_BIN").is_none()
        {
            return;
        }
        self.tailscale_pending = true;
        cx.spawn(async move |this, cx| {
            let peers = cx
                .background_executor()
                .spawn(async move { crate::ssh_hosts::discover_tailscale_peers() })
                .await;
            this.update(cx, |this, cx| {
                this.tailscale_pending = false;
                this.tailscale_peers = peers;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn set_tailscale_peers(
        &mut self,
        peers: Vec<crate::ssh_hosts::TailscalePeer>,
        cx: &mut Context<Self>,
    ) {
        self.tailscale_loaded = true;
        self.tailscale_peers = peers;
        cx.notify();
    }

    pub fn add_tailscale_peer(
        &mut self,
        peer: &crate::ssh_hosts::TailscalePeer,
        cx: &mut Context<Self>,
    ) {
        let prev_editing = self
            .ssh_form
            .as_mut()
            .and_then(|form| form.editing_id.take());
        self.submit_ssh_host(&peer.hostname, &peer.address, "", "", cx)
            .ok();
        if let Some(id) = prev_editing
            && let Some(form) = &mut self.ssh_form
        {
            form.editing_id = Some(id);
        }
    }

    pub fn connect_ssh_host(&mut self, host: crate::ssh_hosts::SshHost, cx: &mut Context<Self>) {
        let cmd = crate::ssh_hosts::build_connect_command(&host)
            .trim()
            .to_owned();
        self.ssh_host_statuses
            .insert(host.id.clone(), SshHostCardStatus::Connected);
        self.ssh_status = Some(format!("{}: {cmd}", host.label).into());
        cx.defer(move |cx| {
            if cx.has_global::<Config>() {
                cx.global_mut::<Config>().pending_ssh_connect = Some(host);
            }
        });
        cx.notify();
    }

    pub fn disconnect_ssh_host(
        &mut self,
        host: &crate::ssh_hosts::SshHost,
        cx: &mut Context<Self>,
    ) {
        let host_id = host.id.clone();
        self.ssh_host_statuses
            .insert(host_id.clone(), SshHostCardStatus::Disconnected);
        self.ssh_status = Some(
            text::SSH_DISCONNECTED_MSG
                .format(&[("label", &host.label)])
                .into(),
        );
        cx.defer(move |cx| {
            if cx.has_global::<Config>()
                && cx
                    .global::<Config>()
                    .pending_ssh_connect
                    .as_ref()
                    .is_some_and(|h| h.id == host_id)
            {
                cx.global_mut::<Config>().pending_ssh_connect = None;
            }
        });
        cx.notify();
    }

    /// 연결 테스트 결과를 상태 배너와 첫 연결 도우미 상태(`ssh_auth_failed_host`)에 반영한다.
    pub fn apply_ssh_test_result(
        &mut self,
        host: crate::ssh_hosts::SshHost,
        res: Result<String, String>,
        cx: &mut Context<Self>,
    ) {
        self.ssh_test_pending.remove(&host.id);
        match res {
            Ok(ok) => {
                self.ssh_host_statuses
                    .insert(host.id.clone(), SshHostCardStatus::Connected);
                self.ssh_auth_failed_host = None;
                self.ssh_keygen_confirm_host = None;
                self.ssh_status = Some(format!("{}: {ok}", host.label).into());
            }
            Err(err) => {
                self.ssh_host_statuses
                    .insert(host.id.clone(), SshHostCardStatus::Error);
                match crate::ssh_hosts::classify_ssh_error(&err) {
                    crate::ssh_hosts::SshTestFailureKind::AuthFailed => {
                        let mut msg = text::SSH_AUTH_FAILED_GUIDE
                            .format(&[("label", &host.label), ("error", &err)]);
                        if !host.destination.contains('@')
                            && let Ok(user) = std::env::var("USER")
                        {
                            msg.push_str(
                                &text::SSH_AUTH_USER_HINT
                                    .format(&[("user", &user), ("address", &host.destination)]),
                            );
                        }
                        self.ssh_auth_failed_host = Some(host);
                        self.ssh_keygen_confirm_host = None;
                        self.ssh_status = Some(msg.into());
                    }
                    crate::ssh_hosts::SshTestFailureKind::ConnectionRefused => {
                        let msg = text::SSH_CONN_REFUSED_GUIDE.format(&[("label", &host.label)]);
                        self.ssh_auth_failed_host = None;
                        self.ssh_keygen_confirm_host = None;
                        self.ssh_status = Some(msg.into());
                    }
                    crate::ssh_hosts::SshTestFailureKind::Other => {
                        self.ssh_auth_failed_host = None;
                        self.ssh_keygen_confirm_host = None;
                        self.ssh_status = Some(format!("{}: {err}", host.label).into());
                    }
                }
            }
        }
        cx.notify();
    }

    pub fn test_ssh_host(&mut self, host: crate::ssh_hosts::SshHost, cx: &mut Context<Self>) {
        // 같은 호스트의 중복 실행은 막는다. 완료·실패는 `apply_ssh_test_result`가 푼다.
        if !self.ssh_test_pending.insert(host.id.clone()) {
            return;
        }
        self.ssh_status = Some(format!("{}: {}", host.label, text::SSH_TESTING.get()).into());
        cx.notify();
        let revision = self.file_revision;
        cx.spawn(async move |this, cx| {
            let host_for_bg = host.clone();
            let res = cx
                .background_executor()
                .spawn(async move { crate::ssh_hosts::test_connection(&host_for_bg) })
                .await;
            this.update(cx, |this, cx| {
                if this.file_revision != revision {
                    this.ssh_test_pending.remove(&host.id);
                    this.ssh_remote_infos.remove(&host.id);
                    return;
                }
                this.apply_ssh_test_result(host, res, cx);
            })
            .ok();
        })
        .detach();
    }

    /// 호스트의 연결 테스트가 실행 중인지(진행 표시·버튼 비활성화용, OWE-884).
    pub fn is_ssh_test_pending(&self, id: &str) -> bool {
        self.ssh_test_pending.contains(id)
    }

    fn ssh_home_dir(cx: &App) -> PathBuf {
        if cfg!(test) {
            state_dir(cx).unwrap_or_else(crate::accounts::default_home)
        } else {
            crate::accounts::default_home()
        }
    }

    /// "이 기기 등록하기" 클릭 시: `~/.ssh/id_ed25519`(또는 호스트 지정 키)가 있으면 바로
    /// 새 터미널 탭에서 `ssh-copy-id`를 실행하고, 없으면 키 생성 확인 프롬프트를 띄운다.
    pub fn start_register_ssh_host(
        &mut self,
        host: crate::ssh_hosts::SshHost,
        cx: &mut Context<Self>,
    ) {
        let has_custom_key = host
            .identity_file
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let home = Self::ssh_home_dir(cx);
        let revision = self.file_revision.wrapping_add(1);
        self.file_job(
            "ssh-key-check",
            move || has_custom_key || crate::ssh_hosts::has_default_ssh_key(Some(&home)),
            move |this, has_key, cx| {
                if this.file_revision != revision {
                    return;
                }
                if has_key {
                    this.launch_ssh_copy_id(host, cx);
                } else {
                    this.ssh_keygen_confirm_host = Some(host);
                }
            },
            cx,
        );
    }

    /// 키 생성 확인 후 `~/.ssh/id_ed25519`를 생성하고 새 터미널 탭에서 `ssh-copy-id`를 실행한다.
    pub fn confirm_keygen_and_register(&mut self, cx: &mut Context<Self>) {
        let Some(host) = self.ssh_keygen_confirm_host.take() else {
            return;
        };
        let home = Self::ssh_home_dir(cx);
        let revision = self.file_revision;
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { crate::ssh_hosts::generate_default_ssh_key(Some(&home)) })
                .await;
            this.update(cx, |this, cx| {
                if this.file_revision != revision {
                    return;
                }
                match res {
                    Ok(_) => this.launch_ssh_copy_id(host, cx),
                    Err(e) => {
                        this.ssh_status = Some(format!("{}: {e}", host.label).into());
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// 새 터미널 탭에서 `ssh-copy-id`(비밀번호 1회 입력)를 실행한다.
    /// 설정 창은 셸이 닫으므로(`on_config_changed`), 안내 문구는 메인 창 배너로도
    /// 전달해 터미널 탭에서 비밀번호 입력을 볼 수 있게 한다(OWE-884).
    pub fn launch_ssh_copy_id(&mut self, host: crate::ssh_hosts::SshHost, cx: &mut Context<Self>) {
        let label = host.label.clone();
        self.ssh_auth_failed_host = None;
        self.ssh_keygen_confirm_host = None;
        let started: String = text::SSH_REGISTER_STARTED.format(&[("label", &label)]);
        self.ssh_status = Some(started.clone().into());
        queue_notice(started, cx);
        let copy_host = host.with_copy_id();
        cx.defer(move |cx| {
            if cx.has_global::<Config>() {
                cx.global_mut::<Config>().pending_ssh_connect = Some(copy_host);
            }
        });
        cx.notify();
    }

    /// OWE-897: 원격 OS·아키·버전·소켓을 백그라운드에서 조회한다.
    /// 네트워크 IO는 UI 스레드에서 절대 하지 않는다(CONVENTIONS T7).
    pub fn refresh_remote_info(&mut self, host: crate::ssh_hosts::SshHost, cx: &mut Context<Self>) {
        if self
            .ssh_remote_infos
            .get(&host.id)
            .is_some_and(|state| matches!(state.probe, RemoteProbeState::Loading))
        {
            return;
        }
        self.ssh_remote_infos
            .entry(host.id.clone())
            .or_default()
            .probe = RemoteProbeState::Loading;
        cx.notify();
        let revision = self.file_revision;
        cx.spawn(async move |this, cx| {
            let opts = host.to_ssh_options();
            let res = cx
                .background_executor()
                .spawn(async move { krill_hosts::managed::query_remote_info(&opts) })
                .await;
            this.update(cx, |this, cx| {
                if this.file_revision != revision {
                    this.ssh_test_pending.remove(&host.id);
                    this.ssh_remote_infos.remove(&host.id);
                    return;
                }
                this.apply_remote_probe(&host, res, cx);
            })
            .ok();
        })
        .detach();
    }

    fn apply_remote_probe(
        &mut self,
        host: &crate::ssh_hosts::SshHost,
        res: Result<krill_hosts::managed::RemoteInfo, std::io::Error>,
        cx: &mut Context<Self>,
    ) {
        let state = self.ssh_remote_infos.entry(host.id.clone()).or_default();
        match res {
            Ok(info) => state.probe = RemoteProbeState::Ready(info),
            Err(e) => {
                let mut msg = e.to_string();
                if msg.chars().count() > 200 {
                    msg = format!("{}…", msg.chars().take(200).collect::<String>());
                }
                state.probe = RemoteProbeState::Failed(msg);
            }
        }
        cx.notify();
    }

    /// OWE-897: 원격에 로컬 런타임을 설치·기동한다(전 과정 백그라운드).
    pub fn install_remote(&mut self, host: crate::ssh_hosts::SshHost, cx: &mut Context<Self>) {
        if self
            .ssh_remote_infos
            .get(&host.id)
            .is_some_and(|state| matches!(state.install, RemoteInstallState::Running))
        {
            return;
        }
        self.ssh_remote_infos
            .entry(host.id.clone())
            .or_default()
            .install = RemoteInstallState::Running;
        self.ssh_status = Some(text::SSH_REMOTE_INSTALLING.get().into());
        cx.notify();
        let bg_host = host.clone();
        let revision = self.file_revision;
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { run_managed_install(&bg_host) })
                .await;
            this.update(cx, |this, cx| {
                if this.file_revision != revision {
                    this.ssh_test_pending.remove(&host.id);
                    this.ssh_remote_infos.remove(&host.id);
                    return;
                }
                this.apply_install_result(&host, res, cx);
            })
            .ok();
        })
        .detach();
    }

    fn apply_install_result(
        &mut self,
        host: &crate::ssh_hosts::SshHost,
        res: Result<krill_hosts::managed::InstallReport, krill_hosts::managed::InstallError>,
        cx: &mut Context<Self>,
    ) {
        match res {
            Ok(report) => {
                self.ssh_remote_infos
                    .entry(host.id.clone())
                    .or_default()
                    .install = RemoteInstallState::Done(report.version.clone());
                self.ssh_status = Some(
                    text::SSH_REMOTE_INSTALL_OK
                        .format(&[("label", &host.label), ("version", &report.version)])
                        .into(),
                );
                // 설치 직후 원격 버전을 다시 읽어 카드에 반영한다.
                self.refresh_remote_info(host.clone(), cx);
            }
            Err(e) => {
                let guide = install_failure_guide(&e);
                self.ssh_remote_infos
                    .entry(host.id.clone())
                    .or_default()
                    .install = RemoteInstallState::Failed(short_error(&e.to_string()));
                self.ssh_status = Some(
                    text::SSH_REMOTE_INSTALL_FAILED
                        .format(&[("label", &host.label), ("guide", &guide)])
                        .into(),
                );
                cx.notify();
            }
        }
    }

    fn refresh_error_reporting(&mut self, cx: &mut Context<Self>) {
        if self.error_reporting.pending || self.file_jobs.contains_key("error-reporting-read") {
            return;
        }
        let dir = state_dir(cx);
        self.error_reporting.revision = self.error_reporting.revision.wrapping_add(1);
        let revision = self.error_reporting.revision;
        self.file_job(
            "error-reporting-read",
            move || dir.as_deref().map(krill_proto::error_reporting::status),
            move |this, result, _| {
                if this.error_reporting.revision != revision {
                    return;
                }
                match result {
                    Some(Ok(status)) => {
                        this.error_reporting.status = Some(status);
                        this.error_reporting.message = None;
                    }
                    _ => {
                        this.error_reporting.message =
                            Some(text::ERROR_REPORTS_FAILED.get().into());
                    }
                }
            },
            cx,
        );
    }

    fn set_error_reporting(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.error_reporting.pending {
            return;
        }
        let Some(dir) = state_dir(cx) else {
            self.error_reporting.message = Some(text::ERROR_REPORTS_FAILED.get().into());
            cx.notify();
            return;
        };
        self.error_reporting.pending = true;
        self.error_reporting.started = Some(std::time::Instant::now());
        self.error_reporting.revision = self.error_reporting.revision.wrapping_add(1);
        self.error_reporting.message = None;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            this.update(cx, |this, cx| {
                if this.error_reporting.pending {
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        self.file_job(
            "error-reporting-toggle",
            move || {
                if enabled {
                    krill_proto::error_reporting::enable(&dir)?;
                } else {
                    krill_proto::error_reporting::disable(&dir)?;
                }
                krill_proto::error_reporting::status(&dir)
            },
            |this, result, cx| {
                this.error_reporting.pending = false;
                this.error_reporting.started = None;
                match result {
                    Ok(status) => this.error_reporting.status = Some(status),
                    Err(_) => {
                        this.error_reporting.message =
                            Some(text::ERROR_REPORTS_FAILED.get().into());
                    }
                }
                crate::errors::refresh_run(cx);
            },
            cx,
        );
        cx.notify();
    }

    /// 7탭 기록 일시중지 토글. `Paused` ACK를 받은 뒤에만 `settings.toml`에 저장하고,
    /// 실패·구 데몬이면 저장하지 않아 표시가 자동으로 원복된다.
    pub fn set_recording_paused(&mut self, paused: bool, cx: &mut Context<Self>) {
        if self.history_pause_supported == Some(false) {
            self.recording_status = Some(text::RECORDING_UPDATE_NEEDED.get().into());
            cx.notify();
            return;
        }
        if !is_daemon_state_dir(state_dir(cx).as_deref()) {
            // 테스트용 임시 상태 디렉터리에서는 실제 데몬을 건드리지 않는다.
            self.recording_status = Some(text::RECORDING_DELETE_UNAVAILABLE.get().into());
            cx.notify();
            return;
        }
        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    request_history_pause(krill_proto::daemon::Paths::dev().ok().as_ref(), paused)
                })
                .await;
            this.update(cx, |this, cx| match outcome {
                Ok(echoed) if echoed == paused => {
                    this.history_pause_supported = Some(true);
                    this.recording_status = None;
                    edit(cx, move |s| s.recording_paused = paused);
                }
                Ok(_) | Err(PauseError::Unsupported) => {
                    this.history_pause_supported = Some(false);
                    this.recording_status = Some(text::RECORDING_UPDATE_NEEDED.get().into());
                    cx.notify();
                }
                Err(PauseError::Failed(message)) => {
                    this.recording_status = Some(
                        text::RECORDING_SET_FAILED
                            .format(&[("error", &message)])
                            .into(),
                    );
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn apply_recording_pause_sync_outcome(&mut self, outcome: &Result<bool, PauseError>) {
        match outcome {
            Ok(_) => self.history_pause_supported = Some(true),
            Err(PauseError::Unsupported) => self.history_pause_supported = Some(false),
            Err(PauseError::Failed(_)) => {}
        }
    }

    /// 앱 시작 시 저장된 일시중지 값을 데몬에 전달한다. 실제 상태 디렉터리에서만 보내고,
    /// 실패는 조용히 둔다(토글을 누르면 다시 확인한다).
    pub fn sync_recording_paused(cx: &mut Context<Self>) {
        if !is_daemon_state_dir(state_dir(cx).as_deref()) {
            return;
        }
        let paused = current(cx).recording_paused;
        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    request_history_pause(krill_proto::daemon::Paths::dev().ok().as_ref(), paused)
                })
                .await;
            this.update(cx, |this, cx| {
                this.apply_recording_pause_sync_outcome(&outcome);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 기록 즉시 삭제. 데몬 IPC(연결·읽기 타임아웃 포함)는 UI 스레드를 막지 않게
    /// 백그라운드에서 돌리고, 그 사이 in-flight 표시를 보인다(AS-01).
    pub fn clear_history(&mut self, cx: &mut Context<Self>) {
        if self.history_clear_pending {
            return;
        }
        self.history_clear_pending = true;
        self.history_status = Some(text::RECORDING_DELETING.get().into());
        self.history_status_failed = false;
        cx.notify();
        let dir = state_dir(cx);
        let daemon = is_daemon_state_dir(dir.as_deref());
        cx.spawn(async move |this, cx| {
            let (msg, failed) = cx
                .background_executor()
                .spawn(async move {
                    // 테스트용 임시 상태 디렉터리에서는 실제 데몬 기록을 건드리지 않는다.
                    if daemon {
                        match request_history_clear(krill_proto::daemon::Paths::dev().ok().as_ref())
                        {
                            Ok(()) => (text::RECORDING_DELETED.get().to_owned(), false),
                            Err(e) => (text::RECORDING_CLEAR_FAILED.format(&[("error", &e)]), true),
                        }
                    } else {
                        (text::RECORDING_DELETE_UNAVAILABLE.get().to_owned(), true)
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                this.history_clear_pending = false;
                this.history_status = Some(msg.into());
                this.history_status_failed = failed;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 모양 탭: 테마 견본 판과 나머지 항목 묶음. `terminal_rows`는 [`Self::render_terminal_tab`]의 글꼴 행이다.
    fn render_general_tab(
        &self,
        s: &Settings,
        terminal_rows: Vec<gpui::AnyElement>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        use gpui_component::menu::DropdownMenu as _;
        let search_focus = self.search_focus.clone();
        let p = crate::ui::palette(cx);
        let columns = SettingsFrame::new(window).theme_columns();
        let theme_button = |id: &'static str, label: &'static str, choice: ThemeChoice| {
            layout::segment(p, id, label, s.theme == choice)
                .debug_selector(move || id.into())
                .on_click(move |_, _, cx| {
                    edit(cx, move |s| s.theme = choice);
                })
        };
        let mut imported_vec: Vec<(String, String)> = s
            .terminal_custom_themes
            .iter()
            .map(|theme| (theme.name.clone(), theme.selection_value()))
            .collect();
        for pt in crate::ui::plugin_terminal_themes() {
            imported_vec.push((format!("{} [plugin]", pt.title), pt.selection_key));
        }
        let imported: std::rc::Rc<[(String, String)]> = imported_vec.into();
        // 터미널 테마가 앱 테마의 짝이 아니면 견본을 눌러도 터미널 색이 그대로라 이름과 맞추는 버튼을 둔다.
        let theme_section = |mode: ThemeMode, title: &'static str, swatches: Vec<_>| {
            let (terminal_id, match_id, imported_id, board_id) = match mode {
                ThemeMode::Dark => (
                    "ui-theme-dark-terminal",
                    "ui-theme-dark-match",
                    "ui-theme-dark-imported",
                    "ui-theme-dark-board",
                ),
                ThemeMode::Light => (
                    "ui-theme-light-terminal",
                    "ui-theme-light-match",
                    "ui-theme-light-imported",
                    "ui-theme-light-board",
                ),
            };
            let unpaired = s.unpaired_terminal_theme(mode);
            let selection = s.terminal_selection(mode).to_owned();
            let imported = imported.clone();
            div()
                .w_full()
                .min_w_0()
                .p_3()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(search_focus.label(p, title, None))
                        .child(
                            layout::controls()
                                .children(unpaired.map(|name| {
                                    div()
                                        .debug_selector(move || terminal_id.into())
                                        .max_w(gpui::rems(15.))
                                        .truncate()
                                        .text_size(crate::ui::TEXT_XS)
                                        .text_color(p.muted_foreground)
                                        .child(text::THEME_TERMINAL_NAME.format(&[("name", name)]))
                                }))
                                .children(unpaired.map(|name| {
                                    layout::ghost(match_id, text::THEME_MATCH.get())
                                        .tooltip(
                                            text::THEME_MATCH_TOOLTIP.format(&[("name", name)]),
                                        )
                                        .debug_selector(move || match_id.into())
                                        .on_click(move |_, _, cx| {
                                            edit(cx, move |s| s.match_terminal_theme(mode));
                                        })
                                }))
                                .when(!imported.is_empty(), |d| {
                                    d.child(
                                        layout::secondary(
                                            imported_id,
                                            text::IMPORTED_TERMINAL_THEMES.get(),
                                        )
                                        .dropdown_caret(true)
                                        .debug_selector(move || imported_id.into())
                                        .dropdown_menu(
                                            move |menu, _, _| {
                                                imported_theme_items(
                                                    menu, &imported, &selection, mode,
                                                )
                                            },
                                        ),
                                    )
                                }),
                        ),
                )
                .child(
                    div()
                        .id(board_id)
                        .debug_selector(move || board_id.into())
                        .role(gpui::Role::RadioGroup)
                        .aria_label(title)
                        .w_full()
                        .min_w_0()
                        .grid()
                        .grid_cols(columns)
                        .gap_2()
                        .children(swatches),
                )
        };
        let window_style_button = |id: &'static str, label: &'static str, style: WindowStyle| {
            layout::segment(p, id, label, s.window_style == style)
                .debug_selector(move || id.into())
                .on_click(move |_, _, cx| {
                    edit(cx, move |s| {
                        s.window_style = style;
                        s.window_blur = matches!(style, WindowStyle::Glass);
                    });
                })
        };
        let mut theme_rows = vec![
            crate::ui::group_row()
                .child(
                    search_focus.label(
                        p,
                        text::THEME.get(),
                        text::THEME_DESC
                            .mac_or(crate::i18n::catalog::other_os::THEME_DESC)
                            .get(),
                    ),
                )
                .child(
                    layout::controls().child(layout::segmented_control(
                        p,
                        [
                            ("theme-dark", text::DARK.get(), ThemeChoice::Dark),
                            ("theme-light", text::LIGHT.get(), ThemeChoice::Light),
                            ("theme-system", text::SYSTEM.get(), ThemeChoice::System),
                        ]
                        .into_iter()
                        .map(|(id, l, choice)| theme_button(id, l, choice)),
                    )),
                ),
            crate::ui::group_row()
                .child(search_focus.label(
                    p,
                    text::WINDOW_STYLE.get(),
                    text::WINDOW_STYLE_DESC.get(),
                ))
                .child(
                    layout::controls().child(layout::segmented_control(
                        p,
                        [
                            (
                                "window-style-glass",
                                text::WINDOW_STYLE_GLASS.get(),
                                WindowStyle::Glass,
                            ),
                            (
                                "window-style-classic",
                                text::WINDOW_STYLE_CLASSIC.get(),
                                WindowStyle::Classic,
                            ),
                        ]
                        .into_iter()
                        .map(|(id, l, style)| window_style_button(id, l, style)),
                    )),
                ),
        ];
        let active_plugin_themes = crate::ui::plugin_app_themes();
        if s.theme != ThemeChoice::Light {
            let mut swatches: Vec<_> = DarkUiTheme::ALL
                .into_iter()
                .enumerate()
                .map(|(i, theme)| {
                    crate::ui::theme_swatch(
                        p,
                        format!("ui-theme-swatch-dark-{i}"),
                        theme.label(),
                        theme.palette(),
                        theme.terminal_theme_name(),
                        s.plugin_ui_theme_dark.is_none() && s.ui_theme_dark == theme,
                    )
                    .on_click(move |_, _, cx| edit(cx, move |s| s.set_ui_theme_dark(theme)))
                })
                .collect();
            for (pi, pt) in active_plugin_themes
                .iter()
                .filter(|t| t.base == krill_proto::plugins::manifest::ThemeBase::Dark)
                .enumerate()
            {
                let sel = pt.selection_key.clone();
                let is_selected = s
                    .plugin_ui_theme_dark
                    .as_deref()
                    .is_some_and(|cur| cur.eq_ignore_ascii_case(&sel));
                swatches.push(
                    crate::ui::theme_swatch(
                        p,
                        format!("ui-theme-swatch-plugin-dark-{pi}"),
                        pt.title.clone(),
                        &pt.palette,
                        s.terminal_selection(ThemeMode::Dark),
                        is_selected,
                    )
                    .on_click(move |_, _, cx| {
                        let sel = sel.clone();
                        edit(cx, move |s| s.set_plugin_ui_theme_dark(Some(sel.clone())));
                    }),
                );
            }
            theme_rows.push(theme_section(
                ThemeMode::Dark,
                text::DARK_THEME.get(),
                swatches,
            ));
        }
        if s.theme != ThemeChoice::Dark {
            let mut swatches: Vec<_> = LightUiTheme::ALL
                .into_iter()
                .enumerate()
                .map(|(i, theme)| {
                    crate::ui::theme_swatch(
                        p,
                        format!("ui-theme-swatch-light-{i}"),
                        theme.label(),
                        theme.palette(),
                        theme.terminal_theme_name(),
                        s.plugin_ui_theme_light.is_none() && s.ui_theme_light == theme,
                    )
                    .on_click(move |_, _, cx| edit(cx, move |s| s.set_ui_theme_light(theme)))
                })
                .collect();
            for (pi, pt) in active_plugin_themes
                .iter()
                .filter(|t| t.base == krill_proto::plugins::manifest::ThemeBase::Light)
                .enumerate()
            {
                let sel = pt.selection_key.clone();
                let is_selected = s
                    .plugin_ui_theme_light
                    .as_deref()
                    .is_some_and(|cur| cur.eq_ignore_ascii_case(&sel));
                swatches.push(
                    crate::ui::theme_swatch(
                        p,
                        format!("ui-theme-swatch-plugin-light-{pi}"),
                        pt.title.clone(),
                        &pt.palette,
                        s.terminal_selection(ThemeMode::Light),
                        is_selected,
                    )
                    .on_click(move |_, _, cx| {
                        let sel = sel.clone();
                        edit(cx, move |s| s.set_plugin_ui_theme_light(Some(sel.clone())));
                    }),
                );
            }
            theme_rows.push(theme_section(
                ThemeMode::Light,
                text::LIGHT_THEME.get(),
                swatches,
            ));
        }
        let language_button = |id: &'static str, label: &'static str, language: LanguageChoice| {
            layout::segment(p, id, label, s.language == language)
                .debug_selector(move || id.into())
                .on_click(move |_, _, cx| {
                    set_language(language, cx);
                })
        };
        let zoom_val = s.zoom();
        let zoom_pct = format!("{:.0}%", zoom_val * 100.);
        let zoom_at_min = zoom_val <= ZOOM_MIN + f32::EPSILON;
        let zoom_at_max = zoom_val >= ZOOM_MAX - f32::EPSILON;
        let zoom_at_default = (zoom_val - 1.0).abs() < f32::EPSILON;
        let view_mode_term = layout::segment(
            p,
            "admin-view-mode-terminal",
            text::DEFAULT_VIEW_MODE_TERMINAL.get(),
            s.default_view_mode == DefaultViewMode::Terminal,
        )
        .debug_selector(|| "admin-view-mode-terminal".into())
        .on_click(|_, _, cx| {
            edit(cx, move |s| s.default_view_mode = DefaultViewMode::Terminal);
        });
        let view_mode_chat = layout::segment(
            p,
            "admin-view-mode-chat",
            text::DEFAULT_VIEW_MODE_CHAT.get(),
            s.default_view_mode == DefaultViewMode::Chat,
        )
        .debug_selector(|| "admin-view-mode-chat".into())
        .on_click(|_, _, cx| {
            edit(cx, move |s| s.default_view_mode = DefaultViewMode::Chat);
        });
        let default_view_mode_row = crate::ui::group_row()
            .child(search_focus.label(
                p,
                text::DEFAULT_VIEW_MODE_TITLE.get(),
                Some(text::DEFAULT_VIEW_MODE_DESC.get()),
            ))
            .child(
                layout::controls().child(
                    layout::segmented_control(p, [view_mode_term, view_mode_chat])
                        .id("admin-default-view-mode")
                        .debug_selector(|| "admin-default-view-mode".into()),
                ),
            )
            .into_any_element();

        let mut rows = vec![
            default_view_mode_row,
            crate::ui::group_row()
                .child(search_focus.label(p, text::LANGUAGE.get(), None))
                .child(layout::controls().child(layout::segmented_control(
                    p,
                    [
                        language_button(
                            "language-system",
                            text::SYSTEM.get(),
                            LanguageChoice::System,
                        ),
                        language_button("language-ko", text::KO.get(), LanguageChoice::Ko),
                        language_button("language-en", text::EN.get(), LanguageChoice::En),
                    ],
                )))
                .into_any_element(),
            crate::ui::group_row()
                .child(search_focus.label(
                    p,
                    text::TRANSLATE_THINKING_TITLE.get(),
                    Some(text::TRANSLATE_THINKING_DESC.get()),
                ))
                .child(
                    layout::controls().child(
                        layout::switch(
                            p,
                            "translate-thinking-toggle",
                            s.translate_thinking,
                            false,
                            |next, _, cx| edit(cx, move |s| s.translate_thinking = next),
                        )
                        .aria_label(text::TRANSLATE_THINKING_TITLE.get()),
                    ),
                )
                .into_any_element(),
            crate::ui::group_row()
                .child(search_focus.label(p, text::ZOOM.get(), None))
                .child(
                    layout::controls()
                        .child(
                            layout::secondary("zoom-out", "−")
                                .accessibility_label(
                                    text::STEP_DEC.format(&[("name", text::ZOOM.get())]),
                                )
                                .disabled(zoom_at_min)
                                .debug_selector(|| "zoom-out".into())
                                .on_click(|_, _, cx| {
                                    edit(cx, move |s| s.zoom = s.zoom_step(-1));
                                }),
                        )
                        .child(
                            div()
                                .id("zoom-value")
                                .debug_selector(|| "zoom-value".into())
                                .w(px(48.))
                                .text_center()
                                .font_family(crate::ui::FONT_MONO)
                                .text_size(crate::ui::TEXT_SM)
                                .child(zoom_pct),
                        )
                        .child(
                            layout::secondary("zoom-in", "+")
                                .accessibility_label(
                                    text::STEP_INC.format(&[("name", text::ZOOM.get())]),
                                )
                                .disabled(zoom_at_max)
                                .debug_selector(|| "zoom-in".into())
                                .on_click(|_, _, cx| {
                                    edit(cx, move |s| s.zoom = s.zoom_step(1));
                                }),
                        )
                        .child(
                            layout::ghost("zoom-reset", text::RESET.get())
                                .disabled(zoom_at_default)
                                .debug_selector(|| "zoom-reset".into())
                                .on_click(|_, _, cx| edit(cx, move |s| s.zoom = 1.0)),
                        ),
                )
                .into_any_element(),
        ];
        let active_language_packs = crate::plugins::snapshot(cx).active_language_packs;
        if !active_language_packs.is_empty() {
            let current_lp = s.plugin_language_pack.clone();
            let current_label = current_lp
                .as_deref()
                .and_then(|sel| {
                    let (k, loc) = sel.split_once(':')?;
                    active_language_packs
                        .iter()
                        .find(|lp| lp.plugin_key == k && lp.locale == loc)
                        .map(|lp| format!("{} ({})", lp.display_name, lp.locale))
                })
                .unwrap_or_else(|| text::PLUGINS_LANG_PACK_NONE.get().to_owned());
            let lp_list = active_language_packs;
            rows.push(
                crate::ui::group_row()
                    .child(search_focus.label(p, text::PLUGINS_LANG_PACK_TITLE.get(), None))
                    .child(
                        layout::controls().child(
                            layout::secondary("appearance-plugin-language-pack", current_label)
                                .dropdown_caret(true)
                                .debug_selector(|| "appearance-plugin-language-pack".into())
                                .dropdown_menu(move |mut menu, _, _| {
                                    use gpui_component::menu::PopupMenuItem;
                                    menu = menu.item(
                                        PopupMenuItem::new(text::PLUGINS_LANG_PACK_NONE.get())
                                            .checked(current_lp.is_none())
                                            .on_click(|_, _, cx| {
                                                edit(cx, |s| s.plugin_language_pack = None);
                                            }),
                                    );
                                    for lp in &lp_list {
                                        let sel = format!("{}:{}", lp.plugin_key, lp.locale);
                                        let checked = current_lp.as_deref() == Some(sel.as_str());
                                        let label = format!("{} ({})", lp.display_name, lp.locale);
                                        menu = menu.item(
                                            PopupMenuItem::new(label).checked(checked).on_click(
                                                move |_, _, cx| {
                                                    let sel = sel.clone();
                                                    edit(cx, move |s| {
                                                        s.plugin_language_pack = Some(sel.clone());
                                                    });
                                                },
                                            ),
                                        );
                                    }
                                    menu
                                }),
                        ),
                    )
                    .into_any_element(),
            );
        }
        rows.push(
            crate::ui::group_row()
                .child(search_focus.label(
                    p,
                    crate::i18n::catalog::mobile::SHOW_MOBILE_BUTTON.get(),
                    Some(crate::i18n::catalog::mobile::SHOW_MOBILE_BUTTON_APPEARANCE_DESC.get()),
                ))
                .child(
                    layout::controls().child(
                        layout::switch(
                            p,
                            "appearance-show-mobile-toggle",
                            s.show_mobile_button,
                            false,
                            |next, _, cx| set_show_mobile_button(next, cx),
                        )
                        .aria_label(crate::i18n::catalog::mobile::SHOW_MOBILE_BUTTON.get()),
                    ),
                )
                .into_any_element(),
        );
        rows.extend(terminal_rows);
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                crate::ui::group(p, theme_rows)
                    .debug_selector(|| "general-section-appearance".into()),
            )
            .child(
                crate::ui::group(p, rows).debug_selector(|| "terminal-section-appearance".into()),
            )
    }

    /// 시스템 탭 윗부분: 가져오기 배너·알림·전원·설정 파일·업데이트.
    fn render_system_rows(&self, s: &Settings, cx: &mut Context<Self>) -> gpui::Div {
        let search_focus = self.search_focus.clone();
        let p = crate::ui::palette(cx);
        let awake_button = |id: &'static str, label: &'static str, mode: KeepAwake| {
            layout::segment(p, id, label, s.keep_awake == mode)
                .debug_selector(move || id.into())
                .on_click(move |_, _, cx| {
                    edit(cx, move |s| s.keep_awake = mode);
                })
        };
        let notif_disabled = !s.notifications;
        let label =
            |title: &'static str, desc: &'static str| search_focus.label(p, title, Some(desc));
        crate::ui::group(
            p,
            [
                crate::ui::group_row()
                    .child(label(
                        text::NOTIFICATIONS.get(),
                        text::NOTIFICATIONS_DESC
                            .mac_or(crate::i18n::catalog::other_os::NOTIFICATIONS_DESC)
                            .get(),
                    ))
                    .child(
                        layout::controls().child(
                            layout::switch(
                                p,
                                "notif-toggle",
                                s.notifications,
                                false,
                                |next, _, cx| edit(cx, move |s| s.notifications = next),
                            )
                            .aria_label(text::NOTIFICATIONS.get()),
                        ),
                    )
                    .into_any_element(),
                crate::ui::group_row()
                    .id("notify-sound-row")
                    .debug_selector(|| "notify-sound-row".into())
                    .when(notif_disabled, |d| d.opacity(0.5))
                    .child(label(text::ALERT_SOUND.get(), text::ALERT_SOUND_DESC.get()))
                    .child(
                        layout::controls().child(
                            layout::switch(
                                p,
                                "sound-toggle",
                                s.notification_sound,
                                notif_disabled,
                                |next, _, cx| edit(cx, move |s| s.notification_sound = next),
                            )
                            .aria_label(text::ALERT_SOUND.get()),
                        ),
                    )
                    .into_any_element(),
                crate::ui::group_row()
                    .child(label(
                        text::KEEP_AWAKE.get(),
                        text::KEEP_AWAKE_DESC
                            .mac_or(crate::i18n::catalog::other_os::KEEP_AWAKE_DESC)
                            .get(),
                    ))
                    .child(
                        layout::controls().child(layout::segmented_control(
                            p,
                            [
                                ("awake-off", text::AWAKE_OFF.get(), KeepAwake::Off),
                                ("awake-agent", text::AWAKE_AGENT.get(), KeepAwake::Agent),
                                ("awake-on", text::AWAKE_ON.get(), KeepAwake::On),
                            ]
                            .into_iter()
                            .map(|(id, l, mode)| awake_button(id, l, mode)),
                        )),
                    )
                    .into_any_element(),
            ],
        )
    }

    /// 시스템 탭의 들어가는 도구 칸. 점검, 설치, 디스크는 칸 전체가 입구이고 설정 파일은 버튼으로 연다.
    fn render_system_tools(&self, cx: &mut Context<Self>) -> gpui::Div {
        use gpui_component::{Icon, IconName, Sizable as _};
        let p = crate::ui::palette(cx);
        let search_focus = self.search_focus.clone();
        let cell = || {
            div()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_0p5()
                .p_2p5()
                .rounded(crate::ui::RADIUS_MD)
                .bg(p.card)
                .border_1()
                .border_color(p.border)
        };
        let desc = |d: gpui::Div| {
            d.text_size(crate::ui::TEXT_XS)
                .text_color(p.muted_foreground)
        };
        let entry = |id: &'static str, title: &'static str, body: gpui::Div| {
            cell()
                .id(id)
                .debug_selector(move || id.into())
                .role(gpui::Role::Button)
                .aria_label(title)
                .tab_index(0)
                .cursor_pointer()
                .hover(|d| d.bg(p.accent))
                .active(|d| d.bg(p.sidebar_accent))
                .focus_visible(|d| d.bg(p.accent))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_1p5()
                        .child(search_focus.label(p, title, None))
                        .child(
                            Icon::new(IconName::ChevronRight)
                                .with_size(crate::ui::ICON_XS)
                                .text_color(p.muted_foreground),
                        ),
                )
                .child(body)
        };
        div()
            .grid()
            .grid_cols(2)
            .gap_2()
            .child(
                entry(
                    "open-checks",
                    text::CHECKS_TITLE.get(),
                    desc(div())
                        .debug_selector(|| "checks-summary".into())
                        .child(crate::onboarding::checks_summary_text(
                            &crate::onboarding::snapshot(cx),
                        )),
                )
                .on_click(|_, _, cx| {
                    crate::onboarding::open_checks_current(cx);
                }),
            )
            .child(
                entry(
                    "open-install",
                    text::TAB_INSTALL.get(),
                    desc(div()).child(text::INSTALL_ENTRY_DESC.get()),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.set_tab(AdminTab::Install, cx);
                })),
            )
            .child(
                entry(
                    "open-disk",
                    text::TAB_DISK.get(),
                    desc(div()).child(text::TAB_DISK_DESC.get()),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.set_tab(AdminTab::Disk, cx);
                })),
            )
            .child(
                cell()
                    .child(search_focus.label(
                        p,
                        text::FILES_TITLE.get(),
                        Some(text::FILES_DESC.get()),
                    ))
                    .child(
                        div()
                            .pt_1p5()
                            .flex()
                            .flex_wrap()
                            .gap_1()
                            .child(
                                layout::secondary("open-settings", text::OPEN_SETTINGS.get())
                                    .xsmall()
                                    .debug_selector(|| "open-settings".into())
                                    .on_click(|_, _, cx| {
                                        let body = current(cx).to_toml();
                                        open_file(SETTINGS_FILE, &body, cx);
                                    }),
                            )
                            .child(
                                layout::secondary("open-keys", text::OPEN_KEYS.get())
                                    .xsmall()
                                    .debug_selector(|| "open-keys".into())
                                    .on_click(|_, _, cx| {
                                        open_file(KEYS_FILE, text::KEYS_TEMPLATE.get(), cx);
                                    }),
                            ),
                    ),
            )
    }

    /// 모양 탭의 터미널 글꼴·크기 행(OWE-658, OWE-798).
    fn render_terminal_tab(
        &mut self,
        s: &Settings,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
        let search_focus = self.search_focus.clone();
        let p = crate::ui::palette(cx);
        let font_size = s.terminal_font_size();
        let font_pt = format!("{font_size}pt");
        self.refresh_font_names(cx);
        let font_names = self.font_names.clone();
        let family = s.terminal_font_family.clone();
        let font_family = layout::secondary("terminal-font-family", family.clone())
            .dropdown_caret(true)
            .debug_selector(|| "terminal-font-family".into())
            .disabled(self.fonts_pending && self.font_names.is_empty())
            .dropdown_menu(move |mut menu, _, _| {
                menu = menu.scrollable(true).max_h(px(360.));
                for name in font_names.iter().cloned() {
                    let checked = name == family;
                    menu = menu.item(PopupMenuItem::new(name.clone()).checked(checked).on_click(
                        move |_, _, cx| {
                            let name = name.clone();
                            edit(cx, move |s| s.terminal_font_family.clone_from(&name));
                        },
                    ));
                }
                menu
            });
        let mut rows = vec![
            crate::ui::group_row()
                .child(search_focus.label(
                    p,
                    text::TERMINAL_FONT.get(),
                    text::TERMINAL_FONT_DESC.get(),
                ))
                .child(
                    layout::controls()
                        .child(div().max_w(px(240.)).overflow_hidden().child(font_family)),
                )
                .into_any_element(),
        ];
        // 지정 글꼴이 고정폭으로 해석되지 않으면 Menlo로 대신 그리고 사유를 밝힌다(OWE-899).
        rows.extend(terminal_font_fallback(cx).map(|(requested, effective)| {
            crate::ui::group_row()
                .child(
                    div()
                        .id("terminal-font-fallback")
                        .debug_selector(|| "terminal-font-fallback".into())
                        .text_size(crate::ui::TEXT_XS)
                        .text_color(p.warning)
                        .child(text::TERMINAL_FONT_FALLBACK.format(&[
                            ("requested", requested.as_str()),
                            ("effective", effective.as_ref()),
                        ])),
                )
                .into_any_element()
        }));
        rows.push(
            crate::ui::group_row()
                .child(search_focus.label(p, text::FONT_SIZE.get(), text::FONT_SIZE_DESC.get()))
                .child(
                    layout::controls()
                        .child(
                            layout::secondary("font-dec", "−")
                                .accessibility_label(
                                    text::STEP_DEC.format(&[("name", text::FONT_SIZE.get())]),
                                )
                                .disabled(font_size <= 10)
                                .debug_selector(|| "font-dec".into())
                                .on_click(|_, _, cx| {
                                    edit(cx, move |s| {
                                        s.terminal_font_size =
                                            s.terminal_font_size().saturating_sub(1).max(10);
                                    });
                                }),
                        )
                        .child(
                            div()
                                .id("font-size-value")
                                .debug_selector(|| "font-size-value".into())
                                .w(px(48.))
                                .text_center()
                                .font_family(crate::ui::FONT_MONO)
                                .text_size(crate::ui::TEXT_SM)
                                .child(font_pt),
                        )
                        .child(
                            layout::secondary("font-inc", "+")
                                .accessibility_label(
                                    text::STEP_INC.format(&[("name", text::FONT_SIZE.get())]),
                                )
                                .disabled(font_size >= 24)
                                .debug_selector(|| "font-inc".into())
                                .on_click(|_, _, cx| {
                                    edit(cx, move |s| {
                                        s.terminal_font_size =
                                            s.terminal_font_size().saturating_add(1).min(24);
                                    });
                                }),
                        )
                        .child(
                            layout::ghost("font-reset", text::RESET.get())
                                .disabled(font_size == default_terminal_font_size())
                                .tooltip(
                                    text::FONT_RESET.format(&[(
                                        "size",
                                        &default_terminal_font_size().to_string(),
                                    )]),
                                )
                                .debug_selector(|| "font-reset".into())
                                .on_click(|_, _, cx| {
                                    edit(cx, move |s| {
                                        s.terminal_font_size = default_terminal_font_size();
                                    });
                                }),
                        ),
                )
                .into_any_element(),
        );
        let weight = s.terminal_font_weight();
        let bold_weight = s.terminal_font_weight_bold();
        let line_height = s.terminal_line_height();
        let cell_width = s.terminal_cell_width();
        let scroll_speed = s.terminal_scroll_speed();
        let veil = s.unfocused_pane_veil();
        let stepper_row = |title: &'static str,
                           desc: &'static str,
                           prefix: &'static str,
                           value_text: String,
                           at_min: bool,
                           at_max: bool,
                           at_default: bool,
                           on_dec: fn(&mut Settings),
                           on_inc: fn(&mut Settings),
                           on_reset: fn(&mut Settings)| {
            let dec_id = SharedString::from(format!("{prefix}-dec"));
            let val_id = SharedString::from(format!("{prefix}-value"));
            let inc_id = SharedString::from(format!("{prefix}-inc"));
            let rst_id = SharedString::from(format!("{prefix}-reset"));
            let dec_sel = dec_id.clone();
            let val_sel = val_id.clone();
            let inc_sel = inc_id.clone();
            let rst_sel = rst_id.clone();
            crate::ui::group_row()
                .child(search_focus.label(p, title, desc))
                .child(
                    layout::controls()
                        .child(
                            layout::secondary(dec_id, "−")
                                .accessibility_label(text::STEP_DEC.format(&[("name", title)]))
                                .disabled(at_min)
                                .debug_selector(move || dec_sel.to_string())
                                .on_click(move |_, _, cx| edit(cx, on_dec)),
                        )
                        .child(
                            div()
                                .id(val_id)
                                .debug_selector(move || val_sel.to_string())
                                .w(px(48.))
                                .text_center()
                                .font_family(crate::ui::FONT_MONO)
                                .text_size(crate::ui::TEXT_SM)
                                .child(value_text),
                        )
                        .child(
                            layout::secondary(inc_id, "+")
                                .accessibility_label(text::STEP_INC.format(&[("name", title)]))
                                .disabled(at_max)
                                .debug_selector(move || inc_sel.to_string())
                                .on_click(move |_, _, cx| edit(cx, on_inc)),
                        )
                        .child(
                            layout::ghost(rst_id, text::RESET.get())
                                .disabled(at_default)
                                .debug_selector(move || rst_sel.to_string())
                                .on_click(move |_, _, cx| edit(cx, on_reset)),
                        ),
                )
                .into_any_element()
        };
        rows.push(stepper_row(
            text::TERMINAL_FONT_WEIGHT.get(),
            text::TERMINAL_FONT_WEIGHT_DESC.get(),
            "terminal-font-weight",
            weight.to_string(),
            weight <= TERMINAL_FONT_WEIGHT_MIN,
            weight >= TERMINAL_FONT_WEIGHT_MAX,
            weight == DEFAULT_TERMINAL_FONT_WEIGHT,
            |s| s.terminal_font_weight = s.terminal_font_weight_step(-1),
            |s| s.terminal_font_weight = s.terminal_font_weight_step(1),
            |s| s.terminal_font_weight = DEFAULT_TERMINAL_FONT_WEIGHT,
        ));
        rows.push(stepper_row(
            text::TERMINAL_FONT_WEIGHT_BOLD.get(),
            text::TERMINAL_FONT_WEIGHT_BOLD_DESC.get(),
            "terminal-font-weight-bold",
            bold_weight.to_string(),
            bold_weight <= TERMINAL_FONT_WEIGHT_MIN,
            bold_weight >= TERMINAL_FONT_WEIGHT_MAX,
            bold_weight == DEFAULT_TERMINAL_FONT_WEIGHT_BOLD,
            |s| s.terminal_font_weight_bold = s.terminal_font_weight_bold_step(-1),
            |s| s.terminal_font_weight_bold = s.terminal_font_weight_bold_step(1),
            |s| s.terminal_font_weight_bold = DEFAULT_TERMINAL_FONT_WEIGHT_BOLD,
        ));
        rows.push(stepper_row(
            text::TERMINAL_LINE_HEIGHT.get(),
            text::TERMINAL_LINE_HEIGHT_DESC.get(),
            "terminal-line-height",
            format!("{line_height:.2}×"),
            line_height <= TERMINAL_LINE_HEIGHT_MIN + f32::EPSILON,
            line_height >= TERMINAL_LINE_HEIGHT_MAX - f32::EPSILON,
            (line_height - DEFAULT_TERMINAL_LINE_HEIGHT).abs() < 1e-4,
            |s| s.terminal_line_height = s.terminal_line_height_step(-1),
            |s| s.terminal_line_height = s.terminal_line_height_step(1),
            |s| s.terminal_line_height = DEFAULT_TERMINAL_LINE_HEIGHT,
        ));
        rows.push(stepper_row(
            text::TERMINAL_CELL_WIDTH.get(),
            text::TERMINAL_CELL_WIDTH_DESC.get(),
            "terminal-cell-width",
            format!("{cell_width:.2}×"),
            cell_width <= TERMINAL_CELL_WIDTH_MIN + f32::EPSILON,
            cell_width >= TERMINAL_CELL_WIDTH_MAX - f32::EPSILON,
            (cell_width - DEFAULT_TERMINAL_CELL_WIDTH).abs() < 1e-4,
            |s| s.terminal_cell_width = s.terminal_cell_width_step(-1),
            |s| s.terminal_cell_width = s.terminal_cell_width_step(1),
            |s| s.terminal_cell_width = DEFAULT_TERMINAL_CELL_WIDTH,
        ));
        rows.push(stepper_row(
            text::TERMINAL_SCROLL_SPEED.get(),
            text::TERMINAL_SCROLL_SPEED_DESC.get(),
            "terminal-scroll-speed",
            format!("{scroll_speed:.2}×"),
            scroll_speed <= TERMINAL_SCROLL_SPEED_MIN + f32::EPSILON,
            scroll_speed >= TERMINAL_SCROLL_SPEED_MAX - f32::EPSILON,
            (scroll_speed - DEFAULT_TERMINAL_SCROLL_SPEED).abs() < 1e-4,
            |s| s.terminal_scroll_speed = s.terminal_scroll_speed_step(-1),
            |s| s.terminal_scroll_speed = s.terminal_scroll_speed_step(1),
            |s| s.terminal_scroll_speed = DEFAULT_TERMINAL_SCROLL_SPEED,
        ));
        rows.push(
            crate::ui::group_row()
                .child(search_focus.label(
                    p,
                    text::TERMINAL_FONT_LIGATURES.get(),
                    text::TERMINAL_FONT_LIGATURES_DESC.get(),
                ))
                .child(
                    layout::controls().child(
                        layout::switch(
                            p,
                            "terminal-font-ligatures-toggle",
                            s.terminal_font_ligatures,
                            false,
                            |next, _, cx| edit(cx, move |s| s.terminal_font_ligatures = next),
                        )
                        .aria_label(text::TERMINAL_FONT_LIGATURES.get()),
                    ),
                )
                .into_any_element(),
        );
        rows.push(
            crate::ui::group_row()
                .child(search_focus.label(p, text::WINDOW_BLUR.get(), text::WINDOW_BLUR_DESC.get()))
                .child(
                    layout::controls().child(
                        layout::switch(
                            p,
                            "window-blur-toggle",
                            effective_window_blur_for(s.window_style, s.window_blur),
                            false,
                            |next, _, cx| {
                                edit(cx, move |s| {
                                    s.window_blur = next;
                                    if !next && s.window_style == WindowStyle::Glass {
                                        s.window_style = WindowStyle::Classic;
                                    }
                                });
                            },
                        )
                        .aria_label(text::WINDOW_BLUR.get()),
                    ),
                )
                .into_any_element(),
        );
        rows.push(stepper_row(
            text::UNFOCUSED_PANE_VEIL.get(),
            text::UNFOCUSED_PANE_VEIL_DESC.get(),
            "unfocused-pane-veil",
            format!("{:.0}%", veil * 100.0),
            veil <= UNFOCUSED_PANE_VEIL_MIN + f32::EPSILON,
            veil >= UNFOCUSED_PANE_VEIL_MAX - f32::EPSILON,
            (veil - DEFAULT_UNFOCUSED_PANE_VEIL).abs() < 1e-4,
            |s| s.unfocused_pane_veil = s.unfocused_pane_veil_step(-1),
            |s| s.unfocused_pane_veil = s.unfocused_pane_veil_step(1),
            |s| s.unfocused_pane_veil = DEFAULT_UNFOCUSED_PANE_VEIL,
        ));
        let predict_mode = s.remote_predictive_echo;
        rows.push(
            crate::ui::group_row()
                .child(search_focus.label(
                    p,
                    text::REMOTE_PREDICTIVE_ECHO.get(),
                    text::REMOTE_PREDICTIVE_ECHO_DESC.get(),
                ))
                .child(
                    layout::controls().child(crate::ui::segmented_control(
                        p,
                        [
                            (
                                RemotePredictiveEcho::Off,
                                "remote-predict-off",
                                text::REMOTE_PREDICTIVE_ECHO_OFF.get(),
                            ),
                            (
                                RemotePredictiveEcho::Auto,
                                "remote-predict-auto",
                                text::REMOTE_PREDICTIVE_ECHO_AUTO.get(),
                            ),
                            (
                                RemotePredictiveEcho::Always,
                                "remote-predict-always",
                                text::REMOTE_PREDICTIVE_ECHO_ALWAYS.get(),
                            ),
                        ]
                        .into_iter()
                        .map(|(choice, id, label)| {
                            layout::segment(p, id, label, predict_mode == choice)
                                .debug_selector(move || id.to_owned())
                                .on_click(move |_, _, cx| {
                                    edit(cx, move |s| s.remote_predictive_echo = choice);
                                })
                        }),
                    )),
                )
                .into_any_element(),
        );
        let predict_style = s.remote_predictive_echo_style;
        rows.push(
            crate::ui::group_row()
                .child(search_focus.label(
                    p,
                    text::REMOTE_PREDICTIVE_ECHO_STYLE.get(),
                    text::REMOTE_PREDICTIVE_ECHO_STYLE_DESC.get(),
                ))
                .child(
                    layout::controls().child(crate::ui::segmented_control(
                        p,
                        [
                            (
                                RemotePredictiveEchoStyle::Underline,
                                "remote-predict-style-underline",
                                text::REMOTE_PREDICTIVE_ECHO_STYLE_UNDERLINE.get(),
                            ),
                            (
                                RemotePredictiveEchoStyle::Dim,
                                "remote-predict-style-dim",
                                text::REMOTE_PREDICTIVE_ECHO_STYLE_DIM.get(),
                            ),
                            (
                                RemotePredictiveEchoStyle::None,
                                "remote-predict-style-none",
                                text::REMOTE_PREDICTIVE_ECHO_STYLE_NONE.get(),
                            ),
                        ]
                        .into_iter()
                        .map(|(choice, id, label)| {
                            layout::segment(p, id, label, predict_style == choice)
                                .debug_selector(move || id.to_owned())
                                .on_click(move |_, _, cx| {
                                    edit(cx, move |s| s.remote_predictive_echo_style = choice);
                                })
                        }),
                    )),
                )
                .into_any_element(),
        );
        rows
    }

    /// 계정 행의 5h·7d 미니 사용량 바(OWE-719, OWE-797). 리셋 시각은 인라인 메타데이터와 묶음 툴팁([`format_account_usage`])에 함께 표시한다.
    fn render_usage_bar(
        key: &str,
        window_label: &str,
        win: Option<&krill_proto::usage::Window>,
        brand_color: gpui::Hsla,
        p: &crate::ui::Palette,
    ) -> gpui::Div {
        const BAR_W: f32 = 44.;
        let label_id = format!("admin-usage-label-{key}");
        let reset_id = format!("admin-usage-reset-{key}");
        let now_secs = crate::accounts::display::now();
        let display =
            crate::accounts::display::window(win, i64::try_from(now_secs).unwrap_or(i64::MAX));
        // 리셋이 지난 창은 "리셋됨" 하나로 충분하다. 다음 조회가 알아서 값을 채운다.
        let reset = display
            .percent
            .and(win)
            .and_then(|w| has_valid_reset(w.resets_at.as_deref()))
            .and_then(|ts| relative_reset_suffix(Some(ts), now_secs));
        let pct = display.percent.unwrap_or(0);
        let fill_w = (f32::from(pct) / 100.0) * BAR_W;
        let mono = |d: gpui::Div| {
            d.font_family(crate::ui::FONT_MONO)
                .text_size(crate::ui::TEXT_2XS)
        };
        div()
            .max_w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1p5()
            .child(
                // 내용 폭 + 줄바꿈 금지: 고정폭이면 "5시간"이 접히고 긴 라벨이 잘렸다(OWE-719 QA D3).
                mono(div().min_w(px(28.)).flex_none().whitespace_nowrap())
                    .debug_selector(move || label_id.clone())
                    .text_color(p.muted_foreground)
                    .child(window_label.to_owned()),
            )
            .child(
                div()
                    .w(px(BAR_W))
                    .h(px(4.))
                    .rounded_full()
                    .bg(p.muted)
                    .overflow_hidden()
                    .child(div().h_full().w(px(fill_w)).rounded_full().bg(brand_color)),
            )
            .child(
                mono(div().w(px(34.)).flex().justify_end())
                    .text_color(p.foreground)
                    .child(display.text),
            )
            // 리셋 문구가 없는 행도 같은 폭을 잡아 계정 사이 막대 줄이 맞는다.
            .child(
                div()
                    .min_w(px(112.))
                    .flex_none()
                    .children(reset.map(|reset| {
                        mono(div().whitespace_nowrap())
                            .debug_selector(move || reset_id.clone())
                            .text_color(p.muted_foreground)
                            .child(reset)
                    })),
            )
    }

    /// 이름 변경 입력과 저장·취소(OWE-705). 저장은 라벨만 바꾸고 id·프로필 폴더는 그대로다.
    fn render_rename_row(
        acc: &krill_proto::usage::AccountInfo,
        input: &gpui::Entity<gpui_component::input::InputState>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        use gpui_component::Sizable as _;
        let save_id = format!("admin-rename-save-{}", acc.id);
        let cancel_id = format!("admin-rename-cancel-{}", acc.id);
        let (provider, account_id, state) = (acc.provider, acc.id.clone(), input.clone());
        let enter_id = account_id.clone();
        let enter_state = state.clone();
        div()
            .id("admin-account-rename-row")
            .capture_action(cx.listener(
                move |this, _: &gpui_component::input::Enter, window, cx| {
                    if this.input_is_composing(window, cx) {
                        return;
                    }
                    cx.stop_propagation();
                    let label = enter_state.read(cx).value().trim().to_owned();
                    this.rename = None;
                    if let Some(focus) = this.rename_return_focus.take() {
                        window.focus(&focus, cx);
                    }
                    if !label.is_empty() {
                        this.apply_account_request(
                            krill_proto::usage::UsageRequest::RenameAccount {
                                provider,
                                account_id: enter_id.clone(),
                                label,
                                email: None,
                            },
                            cx,
                        );
                    }
                    cx.notify();
                },
            ))
            .capture_action(
                cx.listener(|this, _: &gpui_component::input::Escape, window, cx| {
                    if this.input_is_composing(window, cx) {
                        window.prevent_default();
                        return;
                    }
                    cx.stop_propagation();
                    this.rename = None;
                    if let Some(focus) = this.rename_return_focus.take() {
                        window.focus(&focus, cx);
                    }
                    cx.notify();
                }),
            )
            .min_w_0()
            .flex_1()
            .flex_wrap()
            .flex()
            .items_center()
            .gap_1()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(gpui_component::input::Input::new(input).small()),
            )
            .child(
                layout::primary(
                    SharedString::from(save_id.clone()),
                    text::ACCOUNT_RENAME_SAVE.get(),
                )
                .debug_selector(move || save_id.clone())
                .on_click(cx.listener(move |this, _, window, cx| {
                    let label = state.read(cx).value().trim().to_owned();
                    this.rename = None;
                    if let Some(focus) = this.rename_return_focus.take() {
                        window.focus(&focus, cx);
                    }
                    if !label.is_empty() {
                        this.apply_account_request(
                            krill_proto::usage::UsageRequest::RenameAccount {
                                provider,
                                account_id: account_id.clone(),
                                label,
                                email: None,
                            },
                            cx,
                        );
                    }
                    cx.notify();
                })),
            )
            .child(
                layout::ghost(
                    SharedString::from(cancel_id.clone()),
                    text::ACCOUNT_RENAME_CANCEL.get(),
                )
                .debug_selector(move || cancel_id.clone())
                .on_click(cx.listener(|this, _, window, cx| {
                    this.rename = None;
                    if let Some(focus) = this.rename_return_focus.take() {
                        window.focus(&focus, cx);
                    }
                    cx.notify();
                })),
            )
    }

    /// 지금 보는 호스트의 이름. 호스트 목록을 받기 전에는 이 기기로 부른다.
    fn account_host_label(&self) -> String {
        self.account_hosts
            .iter()
            .find(|(host, _, _)| *host == self.account_host)
            .map_or_else(
                || text::ACCOUNTS_THIS_DEVICE.get().to_owned(),
                |(_, label, _)| label.clone(),
            )
    }

    /// 계정 행 아래 보조 줄: 시스템 기본값·Orca 설명, 로그인 필요 안내, 아니면 라벨·조직(없으면 프로필 폴더).
    fn account_detail(&self, acc: &krill_proto::usage::AccountInfo, heading: String) -> String {
        if acc.host_default && self.account_host.is_remote() {
            return text::SYSTEM_DEFAULT_DESC_ON_HOST.format(&[
                ("host", &self.account_host_label()),
                ("provider", acc.provider.display_name()),
            ]);
        }
        if acc.host_default || crate::accounts::orca_managed(acc) {
            return heading;
        }
        let email = acc.email.as_deref().filter(|e| !e.is_empty());
        let org = self
            .identities
            .0
            .get(&acc.id)
            .and_then(|i| i.org_name.as_deref())
            .filter(|o| !o.is_empty() && *o != acc.label);
        let parts: Vec<&str> = [
            email
                .filter(|e| *e != acc.label)
                .map(|_| acc.label.as_str()),
            org,
        ]
        .into_iter()
        .flatten()
        .collect();
        if parts.is_empty() {
            heading
        } else {
            parts.join(" · ")
        }
    }

    fn start_rename(
        &mut self,
        id: String,
        label: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input =
            cx.new(|cx| gpui_component::input::InputState::new(window, cx).default_value(label));
        self.removing = None;
        self.rename_return_focus = window.focused(cx);
        input.update(cx, |input, cx| input.focus(window, cx));
        self.rename = Some((id, input));
        cx.notify();
    }

    fn start_remove(&mut self, id: String, cx: &mut Context<Self>) {
        self.rename = None;
        self.removing = Some(id);
        cx.notify();
    }

    fn render_opencode_api_key_card(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        use gpui_component::{IconName, Sizable as _};
        let p = crate::ui::palette(cx);
        let configured = self.opencode_api_key_configured == Some(true);
        let input = self.ensure_opencode_api_key_input(window, cx);
        let draft_empty = input.read(cx).value().trim().is_empty();
        let pending = self.opencode_api_key_pending;
        let mut card = layout::card(p)
            .id("admin-opencode-api-key-card")
            .debug_selector(|| "admin-opencode-api-key-card".into())
            .flex()
            .flex_col()
            .gap_2()
            .child(layout::label(
                p,
                text::OPENCODE_APIKEY_TITLE.get(),
                Some(text::OPENCODE_APIKEY_DESC.get()),
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex_basis(gpui::relative(0.5))
                            .child(
                                gpui_component::input::Input::new(&input)
                                    .content_type(gpui_component::input::InputContentType::Password)
                                    .small(),
                            ),
                    )
                    .child(
                        layout::controls()
                            .child(
                                layout::secondary(
                                    "admin-opencode-api-key-save",
                                    if configured {
                                        text::OPENCODE_APIKEY_REPLACE.get()
                                    } else {
                                        text::OPENCODE_APIKEY_SAVE.get()
                                    },
                                )
                                .disabled(pending || draft_empty)
                                .debug_selector(|| "admin-opencode-api-key-save".into())
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.save_opencode_api_key(cx);
                                    },
                                )),
                            )
                            .when(configured, |c| {
                                c.child(
                                    layout::ghost(
                                        "admin-opencode-api-key-clear",
                                        text::OPENCODE_APIKEY_CLEAR.get(),
                                    )
                                    .icon(IconName::Close)
                                    .disabled(pending)
                                    .debug_selector(|| "admin-opencode-api-key-clear".into())
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.clear_opencode_api_key(cx);
                                        },
                                    )),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .text_size(crate::ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .child(text::OPENCODE_APIKEY_HELP.get()),
            );
        if let Some(err) = self.opencode_api_key_error.clone() {
            card = card.child(
                crate::ui::error_banner(p, crate::i18n::cached_notice(&err))
                    .id("admin-opencode-api-key-error")
                    .debug_selector(|| "admin-opencode-api-key-error".into()),
            );
        }
        card
    }

    /// 계정 한 행(OWE-719): 아바타+상태 점, 이름·보조 줄, 미니 막대 둘, 주 동작 하나(전환 또는 다시 로그인)와
    /// … 메뉴(사용량 초기화·다시 로그인·링크 복사·이름 변경·제거). 사용 중 표시는 행 강조와 "사용 중" 하나뿐이다.
    fn render_account_row(
        &self,
        acc: &krill_proto::usage::AccountInfo,
        status: Option<&krill_proto::usage::AccountStatusInfo>,
        duplicate: Option<String>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
        use gpui_component::{IconName, Sizable as _};
        use krill_proto::usage::{ConnectionStatus, ProviderKind};

        let p = crate::ui::palette(cx);
        let provider = acc.provider;
        let orca = crate::accounts::orca_managed(acc);
        let snap = &self.accounts_snapshot;
        let usage = crate::accounts::display::account(acc, status, crate::accounts::display::now());
        let conn = crate::accounts::display::connection(snap, acc, &usage);
        let needs_login = conn == Some(ConnectionStatus::NeedsLogin);
        let can_login = !orca
            && matches!(
                provider,
                ProviderKind::Claude
                    | ProviderKind::Codex
                    | ProviderKind::Antigravity
                    | ProviderKind::OpenCode
            );
        let can_browser_login = can_login
            && !self.account_host.is_remote()
            && matches!(provider, ProviderKind::Claude | ProviderKind::Codex);
        let can_reset_usage = !orca
            && !needs_login
            && matches!(provider, ProviderKind::Claude | ProviderKind::Codex)
            && crate::accounts::display::reset_available(
                snap.meters_for(&acc.id),
                crate::accounts::display::now(),
            );
        let manageable = !acc.host_default && !orca;
        // Orca 감지 계정은 실행·이름 변경은 못 해도 Krill 목록에서 지울 수는 있다.
        let removable = !acc.host_default;
        // OWE-881: 이 계정이 브라우저 로그인 대기 중이면 진행 문구와 [링크 복사]·[취소]만 보인다.
        let pending_for_row = self
            .login_pending
            .as_ref()
            .filter(|p| p.account_id == acc.id);
        let logging_in = pending_for_row.is_some();
        let cancelling = pending_for_row.is_some_and(|p| p.cancelling);
        let login_link_copied = pending_for_row.is_some_and(|p| p.copied);
        let login_link_preparing =
            pending_for_row.is_some_and(|p| p.copy_on_ready && p.url.is_none());
        let (primary, heading) = account_heading(acc);
        let switching = snap
            .details
            .handoffs
            .iter()
            .any(|h| h.account_id == acc.id && h.to.is_none() && h.error.is_none());
        let switch_failed = account_has_retryable_switch_failure(snap, &acc.id);
        let detail = if switching {
            text::ACCOUNT_SESSION_SWITCHING.get().to_owned()
        } else if logging_in {
            if login_link_copied {
                text::ACCOUNT_LOGIN_LINK_COPIED_WAITING.get().to_owned()
            } else if login_link_preparing {
                text::ACCOUNT_LOGIN_LINK_PREPARING.get().to_owned()
            } else {
                text::ACCOUNT_LOGIN_WAITING.get().to_owned()
            }
        } else if needs_login && can_login {
            text::ACCOUNT_SIGN_IN_TO_USE.get().to_owned()
        } else {
            self.account_detail(acc, heading)
        };
        let brand = crate::ui::icons::provider_brand_color(provider, p.accent);

        // 아바타(이름 첫 글자) + 오른쪽 아래 상태 점. 툴팁·접근성 설명에 연결·사용량 상태와 갱신 시각.
        let tip = text::CONNECTION_TOOLTIP.format(&[
            (
                "connection",
                crate::accounts::display::connection_label(conn),
            ),
            ("usage", usage.label),
            ("updated", &usage.updated),
        ]);
        let status_id = format!("admin-account-status-{}", acc.id);
        let status_tip_id = status_id.clone();
        let dot_id = format!("admin-account-dot-{}", acc.id);
        let initial: String = primary
            .chars()
            .find(|c| c.is_alphanumeric())
            .map(|c| c.to_uppercase().collect())
            .unwrap_or_default();
        let avatar = div()
            .id(SharedString::from(status_id.clone()))
            .debug_selector(move || status_id.clone())
            .role(gpui::Role::Status)
            .aria_label(tip.clone())
            .tooltip(move |window, cx| {
                crate::ui::tooltip_view(status_tip_id.clone(), tip.clone(), window, cx)
            })
            .relative()
            .flex_none()
            .size(px(26.))
            .rounded_full()
            .bg(brand.opacity(0.16))
            .flex()
            .items_center()
            .justify_center()
            .text_size(crate::ui::TEXT_XS)
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(brand)
            .child(initial)
            .child(
                div()
                    .debug_selector(move || dot_id.clone())
                    .absolute()
                    .right(px(-1.))
                    .bottom(px(-1.))
                    .size(crate::ui::STATE_DOT)
                    .rounded_full()
                    .bg(crate::accounts::display::connection_color(conn, p)),
            );

        let renaming = self
            .rename
            .as_ref()
            .filter(|(id, _)| *id == acc.id)
            .map(|(_, input)| input.clone());
        let in_use_id = format!("admin-account-in-use-{}", acc.id);
        let needs_login_id = format!("admin-account-needs-login-{}", acc.id);
        let rate_limited_id = format!("admin-account-rate-limited-{}", acc.id);
        let is_rate_limited =
            !needs_login && usage.status == krill_proto::usage::AccountStatus::RateLimited;
        let name_line = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .min_w_0()
            .map(|d| match renaming {
                Some(input) => d.child(Self::render_rename_row(acc, &input, cx)),
                None => d.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(crate::ui::TEXT_SM)
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child(primary.clone()),
                ),
            })
            .when(acc.active, |d| {
                d.child(
                    crate::ui::badge(p, crate::ui::BadgeTone::Success, text::ACCOUNT_IN_USE.get())
                        .id(SharedString::from(in_use_id.clone()))
                        .debug_selector(move || in_use_id.clone()),
                )
            })
            .when(needs_login, |d| {
                d.child(
                    crate::ui::badge(
                        p,
                        crate::ui::BadgeTone::Warning,
                        text::ACCOUNT_LOGIN_REQUIRED.get(),
                    )
                    .id(SharedString::from(needs_login_id.clone()))
                    .debug_selector(move || needs_login_id.clone()),
                )
            })
            .when(is_rate_limited, |d| {
                d.child(
                    crate::ui::badge(
                        p,
                        crate::ui::BadgeTone::Warning,
                        text::ACCOUNT_STATUS_LIMITED.get(),
                    )
                    .id(SharedString::from(rate_limited_id.clone()))
                    .debug_selector(move || rate_limited_id.clone()),
                )
            });
        let detail_line = div()
            .flex()
            .items_center()
            .gap_1p5()
            .min_w_0()
            .text_size(crate::ui::TEXT_2XS)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(if needs_login {
                        p.warning
                    } else {
                        p.muted_foreground
                    })
                    .child(detail),
            )
            .children(duplicate.map(|dup| {
                let id = format!("admin-account-duplicate-{}", acc.id);
                div()
                    .id(SharedString::from(id.clone()))
                    .debug_selector(move || id.clone())
                    .flex_none()
                    .text_color(p.warning)
                    .child(format!("· {dup}"))
            }));

        let usage_id = format!("admin-account-usage-{}", acc.id);
        let usage_tip_id = usage_id.clone();
        let now = crate::accounts::display::now();
        let meters = snap.meters_for(&acc.id);
        let usage_tip = meters.map_or_else(
            || format_account_usage(&acc.usage),
            |m| crate::accounts::display::meters_summary(m, now),
        );
        let meter_row = |meter: &krill_proto::usage::UsageMeter| {
            let label = crate::accounts::display::meter_label(meter);
            if let Some(value) = crate::accounts::display::meter_value(meter, now) {
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(crate::ui::TEXT_2XS)
                    .text_color(p.muted_foreground)
                    .child(label)
                    .child(value)
            } else {
                Self::render_usage_bar(&meter.key, &label, meter.window.as_ref(), brand, p)
            }
        };
        // 행에는 막대 둘(막대가 없으면 첫 값 하나)만 두고 나머지는 +숫자로 펼친다.
        let all_meters = meters.map_or(&[][..], |m| m.meters.as_slice());
        let bars: Vec<_> = all_meters
            .iter()
            .filter(|m| crate::accounts::display::meter_value(m, now).is_none())
            .take(2)
            .collect();
        let shown_meters: Vec<_> = if bars.is_empty() {
            all_meters.iter().take(1).collect()
        } else {
            bars
        };
        let more_meters: Vec<_> = all_meters
            .iter()
            .filter(|m| !shown_meters.iter().any(|s| std::ptr::eq(*s, *m)))
            .collect();
        let meters_open = self.meters_open.as_deref() == Some(acc.id.as_str());
        let mut usage_cluster = div()
            .id(SharedString::from(usage_id.clone()))
            .debug_selector(move || usage_id.clone())
            .tooltip(move |window, cx| {
                crate::ui::tooltip_view(usage_tip_id.clone(), usage_tip.clone(), window, cx)
            })
            .flex_none()
            .max_w_full()
            .flex()
            .flex_col()
            .gap_0p5();
        if meters.is_some() {
            usage_cluster = usage_cluster.children(shown_meters.iter().map(|m| meter_row(m)));
            if all_meters.is_empty() {
                usage_cluster = usage_cluster.child(
                    div()
                        .text_size(crate::ui::TEXT_XS)
                        .text_color(p.muted_foreground)
                        .child("—"),
                );
            }
        } else {
            usage_cluster = usage_cluster
                .child(Self::render_usage_bar(
                    "5h",
                    text::WINDOW_5H.get(),
                    acc.usage.five_hour.as_ref(),
                    brand,
                    p,
                ))
                .child(Self::render_usage_bar(
                    "7d",
                    text::WINDOW_7D.get(),
                    acc.usage.seven_day.as_ref(),
                    brand,
                    p,
                ));
        }
        let meters_expansion = (meters_open && !more_meters.is_empty()).then(|| {
            let id = format!("admin-account-meters-{}", acc.id);
            div()
                .id(SharedString::from(id.clone()))
                .debug_selector(move || id.clone())
                .w_full()
                .min_w_0()
                .pl(px(34.))
                .flex()
                .flex_col()
                .gap_0p5()
                .cursor_default()
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .children(more_meters.iter().map(|m| meter_row(m)))
        });

        // 주 동작 하나: 로그인이 필요하면 "다시 로그인", 아니면 비활성 계정에만 "전환"(.ghost().small()).
        // 로그인 대기 중이면 진행 표시 대신 [링크 복사]·[로그인 취소]만 둔다(OWE-881).
        let mut actions = div()
            .flex_none()
            .max_w_full()
            .min_w(px(124.))
            .ml_auto()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap_1()
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation());
        if logging_in {
            let copy_id = format!("admin-copy-login-link-{}", acc.id);
            let cancel_id = format!("admin-cancel-login-{}", acc.id);
            actions = actions
                .child(
                    crate::ui::button_with_reserved_label(
                        gpui::ElementId::Name(copy_id.clone().into()),
                        text::ACCOUNT_LOGIN_COPY_LINK_SHORT.get(),
                        text::ACCOUNT_LOGIN_LINK_COPIED.get(),
                        login_link_copied,
                    )
                    .small()
                    .outline()
                    .icon(if login_link_copied {
                        IconName::Check
                    } else {
                        IconName::Copy
                    })
                    .disabled(cancelling)
                    .debug_selector(move || copy_id.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.copy_pending_login_link(cx);
                    })),
                )
                .child(
                    crate::ui::button_with_reserved_label(
                        gpui::ElementId::Name(cancel_id.clone().into()),
                        text::ACCOUNT_LOGIN_CANCEL.get(),
                        text::ACCOUNT_LOGIN_CANCELLING.get(),
                        cancelling,
                    )
                    .small()
                    .outline()
                    .icon(IconName::Close)
                    .disabled(cancelling)
                    .debug_selector(move || cancel_id.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.cancel_login(cx);
                    })),
                );
        } else if can_login && needs_login {
            let login_account = acc.clone();
            let login_id = format!("admin-login-account-{}", acc.id);
            let login_disabled =
                self.account_rule_pending || self.login_pending.is_some() || self.accounts_offline;
            actions = actions.child(
                layout::ghost(
                    gpui::ElementId::Name(login_id.clone().into()),
                    text::ACCOUNT_LOGIN.get(),
                )
                .icon(IconName::RefreshCw)
                .disabled(login_disabled)
                .debug_selector(move || login_id.clone())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.login_account(provider, Some(login_account.clone()), cx);
                })),
            );
        } else if !orca && (!acc.active || switch_failed) && !switching {
            let switch_id = format!("admin-switch-account-{}", acc.id);
            let acc_id = acc.id.clone();
            actions = actions.child(
                layout::ghost(
                    gpui::ElementId::Name(switch_id.clone().into()),
                    text::ACCOUNT_SWITCH.get(),
                )
                .debug_selector(move || switch_id.clone())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.switch_default_account(provider, acc_id.clone(), cx);
                })),
            );
        }
        // 사용량 초기화는 메뉴에서 시작하고, 무장한 동안만 행에 확인 버튼이 나온다(크레딧을 쓰는 2단계 확인).
        let reset_id: SharedString = format!("admin-reset-usage-{}", acc.id).into();
        if !logging_in && can_reset_usage && self.armed.as_ref() == Some(&reset_id) {
            let reset_acc_id = acc.id.clone();
            let reset_disabled =
                self.account_rule_pending || self.login_pending.is_some() || self.accounts_offline;
            actions = actions.child(
                self.confirm_button(
                    reset_id,
                    crate::i18n::catalog::status::PROVIDER_RESET_USAGE.get(),
                    cx,
                    move |this, cx| {
                        this.consume_reset_credit(provider, reset_acc_id.clone(), cx);
                    },
                )
                .disabled(reset_disabled),
            );
        }
        if !more_meters.is_empty() {
            let meters_id = format!("admin-account-meters-toggle-{}", acc.id);
            let toggle_acc = acc.id.clone();
            let count = more_meters.len().to_string();
            let tip = if meters_open {
                text::ACCOUNT_METERS_LESS
            } else {
                text::ACCOUNT_METERS_MORE
            }
            .format(&[("n", &count)]);
            actions = actions.child(
                Button::new(gpui::ElementId::Name(meters_id.clone().into()))
                    .xsmall()
                    .ghost()
                    .map(|b| {
                        if meters_open {
                            b.icon(IconName::ChevronDown)
                        } else {
                            b.label(format!("+{count}"))
                        }
                    })
                    .tooltip(tip.clone())
                    .accessibility_label(tip)
                    .debug_selector(move || meters_id.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.meters_open =
                            if this.meters_open.as_deref() == Some(toggle_acc.as_str()) {
                                None
                            } else {
                                Some(toggle_acc.clone())
                            };
                        cx.notify();
                    })),
            );
        }
        if can_login || can_reset_usage || removable {
            let menu_id = format!("admin-account-menu-{}", acc.id);
            let view = cx.entity().downgrade();
            let menu_acc = acc.clone();
            let busy =
                self.account_rule_pending || self.login_pending.is_some() || self.accounts_offline;
            actions = actions.child(
                Button::new(gpui::ElementId::Name(menu_id.clone().into()))
                    .small()
                    .ghost()
                    .icon(IconName::Ellipsis)
                    .tooltip(text::ACCOUNT_MORE.get())
                    .accessibility_label(text::ACCOUNT_MORE.get())
                    .debug_selector(move || menu_id.clone())
                    .dropdown_menu(move |mut menu, _, _| {
                        if can_reset_usage {
                            let (view, acc) = (view.clone(), menu_acc.clone());
                            menu = menu.item(
                                PopupMenuItem::new(
                                    crate::i18n::catalog::status::PROVIDER_RESET_USAGE.get(),
                                )
                                .disabled(busy)
                                .on_click(move |_, _, cx| {
                                    view.update(cx, |this, cx| {
                                        this.arm(
                                            format!("admin-reset-usage-{}", acc.id).into(),
                                            cx,
                                        );
                                    })
                                    .ok();
                                }),
                            );
                        }
                        if can_login {
                            let (view, acc) = (view.clone(), menu_acc.clone());
                            menu = menu.item(
                                PopupMenuItem::new(text::ACCOUNT_LOGIN.get())
                                    .disabled(busy)
                                    .on_click(move |_, _, cx| {
                                        view.update(cx, |this, cx| {
                                            this.login_account(acc.provider, Some(acc.clone()), cx);
                                        })
                                        .ok();
                                    }),
                            );
                        }
                        if can_browser_login {
                            let (view, acc) = (view.clone(), menu_acc.clone());
                            menu = menu.item(
                                PopupMenuItem::new(text::ACCOUNT_LOGIN_COPY_LINK.get())
                                    .disabled(busy)
                                    .on_click(move |_, _, cx| {
                                        view.update(cx, |this, cx| {
                                            this.login_account_with_mode(
                                                acc.provider,
                                                Some(acc.clone()),
                                                false,
                                                cx,
                                            );
                                        })
                                        .ok();
                                    }),
                            );
                        }
                        if manageable {
                            let (rename_view, id, label) =
                                (view.clone(), menu_acc.id.clone(), menu_acc.label.clone());
                            menu =
                                menu.item(PopupMenuItem::new(text::ACCOUNT_RENAME.get()).on_click(
                                    move |_, window, cx| {
                                        rename_view
                                            .update(cx, |this, cx| {
                                                this.start_rename(
                                                    id.clone(),
                                                    label.clone(),
                                                    window,
                                                    cx,
                                                );
                                            })
                                            .ok();
                                    },
                                ));
                        }
                        if removable {
                            let (view, id) = (view.clone(), menu_acc.id.clone());
                            if can_login || manageable {
                                menu = menu.separator();
                            }
                            menu =
                                menu.item(PopupMenuItem::new(text::ACCOUNT_REMOVE.get()).on_click(
                                    move |_, _, cx| {
                                        view.update(cx, |this, cx| {
                                            this.start_remove(id.clone(), cx);
                                        })
                                        .ok();
                                    },
                                ));
                        }
                        menu
                    }),
            );
        }

        let can_click_switch = !(orca
            || acc.active && !switch_failed
            || switching
            || self.rename.is_some()
            || self.removing.is_some()
            || self.armed.is_some()
            || can_login && needs_login);
        let row_acc_id = acc.id.clone();
        let row_id = format!("admin-account-row-{}", acc.id);
        div()
            .id(SharedString::from(row_id.clone()))
            .debug_selector(move || row_id.clone())
            .w_full()
            .min_w_0()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .px_2()
            .py_1p5()
            .when(acc.active, |d| d.bg(p.accent))
            .when(can_click_switch, |d| {
                d.cursor_pointer()
                    .hover(|s| s.bg(p.accent))
                    .active(|s| s.bg(p.sidebar_accent))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.rename.is_none() && this.removing.is_none() && this.armed.is_none()
                        {
                            this.switch_default_account(provider, row_acc_id.clone(), cx);
                        }
                    }))
            })
            .child(avatar)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex_basis(px(150.))
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(name_line)
                    .child(detail_line),
            )
            .child(usage_cluster)
            .child(actions)
            .children(meters_expansion)
    }

    /// 계정 제거 확인 대화상자(OWE-719, Orca removal dialog 대응). … 메뉴 "제거"가 열고, 창 가운데 모달에서 한 번 더
    /// 골라야 지운다. 바깥 클릭·Esc·취소는 닫기만 한다.
    fn render_remove_dialog(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Deferred> {
        use gpui_component::Sizable as _;
        use krill_proto::usage::UsageRequest;
        let id = self.removing.as_deref()?;
        let acc = self
            .accounts_snapshot
            .accounts
            .iter()
            .find(|a| a.id == id && !a.host_default)?;
        let hint = if crate::accounts::orca_managed(acc) {
            text::ACCOUNT_REMOVE_ORCA_HINT.get()
        } else {
            text::ACCOUNT_REMOVE_HINT.get()
        };
        let p = crate::ui::palette(cx);
        let (provider, rm_acc) = (acc.provider, acc.id.clone());
        let cancel_id = format!("admin-remove-cancel-{}", acc.id);
        let rm_id = format!("admin-remove-account-{}", acc.id);
        let confirm_id = format!("admin-remove-confirm-{}", acc.id);
        let close = |this: &mut Self, cx: &mut Context<Self>| {
            this.removing = None;
            cx.notify();
        };
        let card = div()
            .id(SharedString::from(confirm_id.clone()))
            .debug_selector(move || confirm_id.clone())
            .occlude()
            .role(gpui::Role::AlertDialog)
            .capture_action(
                cx.listener(|this, _: &gpui_component::input::Escape, _, cx| {
                    this.removing = None;
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .capture_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" {
                    this.removing = None;
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .aria_label(text::ACCOUNT_REMOVE_TITLE.format(&[("name", &account_heading(acc).0)]))
            .max_h(window.viewport_size().height - crate::ui::SPACE_4 * 2.)
            .overflow_y_scroll()
            .w(crate::ui::DIALOG_WIDTH)
            .max_w(window.viewport_size().width - crate::ui::SPACE_4 * 2.)
            .p_6()
            .rounded(crate::ui::RADIUS_LG)
            .bg(p.popover)
            .text_color(p.popover_foreground)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .flex()
            .flex_col()
            .gap_4()
            .on_mouse_down_out(cx.listener(move |this, _, _, cx| close(this, cx)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .text_size(crate::ui::TEXT_LG)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(
                                text::ACCOUNT_REMOVE_TITLE
                                    .format(&[("name", &account_heading(acc).0)]),
                            ),
                    )
                    .child(
                        div()
                            .text_size(crate::ui::TEXT_XS)
                            .text_color(p.muted_foreground)
                            .child(hint),
                    ),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        div()
                            .id("admin-remove-cancel-focus")
                            .track_focus(&self.modal_dismiss_focus)
                            .tab_index(0)
                            .role(gpui::Role::Button)
                            .aria_label(text::ACCOUNT_RENAME_CANCEL.get())
                            .focus_visible(|style| style.bg(p.accent))
                            .on_click(cx.listener(move |this, _, _, cx| close(this, cx)))
                            .child(
                                layout::ghost(
                                    gpui::ElementId::Name(cancel_id.clone().into()),
                                    text::ACCOUNT_RENAME_CANCEL.get(),
                                )
                                .debug_selector(move || cancel_id.clone())
                                .tab_stop(false)
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        close(this, cx);
                                    },
                                )),
                            ),
                    )
                    .child(
                        Button::new(gpui::ElementId::Name(rm_id.clone().into()))
                            .small()
                            .danger()
                            .label(text::ACCOUNT_REMOVE.get())
                            .disabled(self.accounts_offline)
                            .debug_selector(move || rm_id.clone())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.removing = None;
                                this.apply_account_request(
                                    UsageRequest::DeleteAccount {
                                        provider,
                                        account_id: rm_acc.clone(),
                                    },
                                    cx,
                                );
                            })),
                    ),
            );
        Some(crate::ui::modal_backdrop(
            window.viewport_size(),
            crate::ui::modal_focus_scope(card, &self.modal_focus),
        ))
    }

    fn render_accounts_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        use gpui_component::{Icon, IconName, Sizable as _};
        use krill_proto::usage::{AccountStatus, AntigravitySignInIntent, ProviderKind};
        self.load_opencode_api_key_state(cx);
        let p = crate::ui::palette(cx);

        let search_input = self
            .accounts_search
            .get_or_insert_with(|| {
                let inp = cx.new(|cx| {
                    gpui_component::input::InputState::new(window, cx)
                        .placeholder(text::ACCOUNTS_SEARCH_PLACEHOLDER.get())
                });
                let sub = cx.subscribe(
                    &inp,
                    |_, _, event: &gpui_component::input::InputEvent, cx| {
                        if matches!(event, gpui_component::input::InputEvent::Change) {
                            cx.notify();
                        }
                    },
                );
                (inp, sub)
            })
            .0
            .clone();
        let raw_query = search_input.read(cx).value();
        let query = raw_query.trim().to_lowercase();
        let has_query = !query.is_empty();

        let mut root = div()
            .flex()
            .flex_col()
            .gap_3()
            .when(self.accounts_offline, |d| {
                d.child(
                    div()
                        .id("admin-accounts-daemon-required")
                        .debug_selector(|| "admin-accounts-daemon-required".into())
                        .text_size(crate::ui::TEXT_XS)
                        .text_color(p.warning)
                        .child(text::ACCOUNTS_DAEMON_REQUIRED.get()),
                )
            })
            .children(self.displayed_account_error().map(|error| {
                crate::ui::error_banner(p, error)
                    .id("admin-account-error")
                    .debug_selector(|| "admin-account-error".into())
            }))
            .child(Self::render_switch_policy_row(cx));

        if self.account_hosts.len() > 1 {
            let current_host = self.account_host.clone();
            let host_btns = self
                .account_hosts
                .iter()
                .map(|(host, label, _)| {
                    let key = match host {
                        crate::hosts::HostId::Local => "local".to_owned(),
                        crate::hosts::HostId::Remote(id) => id.clone(),
                    };
                    let id_str = format!("admin-accounts-host-{key}");
                    let selected = *host == current_host;
                    let target_host = host.clone();
                    layout::segment(
                        p,
                        gpui::ElementId::Name(id_str.clone().into()),
                        label.clone(),
                        selected,
                    )
                    .debug_selector(move || id_str.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_account_host(target_host.clone(), cx);
                    }))
                })
                .collect::<Vec<_>>();
            // 호스트 수에 상한이 없어 칸이 모자라면 선택 줄이 라벨 아래로 내려간다.
            root = root.child(
                div()
                    .id("admin-accounts-host-bar")
                    .debug_selector(|| "admin-accounts-host-bar".into())
                    .w_full()
                    .min_w_0()
                    .max_w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("admin-accounts-host-label")
                            .debug_selector(|| "admin-accounts-host-label".into())
                            .tooltip(|window, cx| {
                                crate::ui::tooltip_view(
                                    "admin-accounts-host-tip",
                                    text::ACCOUNTS_HOST_DESC.get(),
                                    window,
                                    cx,
                                )
                            })
                            .flex_none()
                            .text_size(crate::ui::TEXT_XS)
                            .text_color(p.muted_foreground)
                            .child(text::ACCOUNTS_HOST_TITLE.get()),
                    )
                    .child(
                        layout::segmented_control(p, host_btns)
                            .max_w_full()
                            .flex_wrap(),
                    ),
            );
        }

        // 보조 안내 + 로컬 accounts.toml 링크 (기존 검색 앵커 및 무장 해제 클릭 영역 유지).
        root = root.child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    self.search_focus.anchored(
                        p,
                        text::ACCOUNTS_SUBHEADER.get(),
                        div()
                            .id("admin-accounts-active-hint")
                            .debug_selector(|| "admin-accounts-active-hint".into())
                            .min_w_0()
                            .text_size(crate::ui::TEXT_XS)
                            .text_color(p.muted_foreground)
                            .child(text::ACCOUNTS_ACTIVE_HINT.get()),
                    ),
                )
                .when(self.account_host.is_local(), |d| {
                    d.child(
                        layout::ghost("admin-open-accounts-toml", text::ACCOUNTS_OPEN_TOML.get())
                            .xsmall()
                            .icon(IconName::ExternalLink)
                            .debug_selector(|| "admin-open-accounts-toml".into())
                            .on_click(|_, _, cx| {
                                open_file("accounts.toml", "", cx);
                            }),
                    )
                }),
        );

        // 통합 검색 바 + 우측 새로고침 아이콘 버튼 (Orca 대시보드 상단 바).
        let clear_input = search_input.clone();
        let refresh_loading = self.accounts_refresh_pending || self.antigravity.busy;
        root = root.child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .id("admin-accounts-search")
                        .debug_selector(|| "admin-accounts-search".into())
                        .flex_1()
                        .min_w_0()
                        .child(
                            gpui_component::input::Input::new(&search_input)
                                .small()
                                .prefix(Icon::new(IconName::Search).xsmall())
                                .suffix(if has_query {
                                    crate::ui::button_with_tooltip(
                                        Button::new("admin-accounts-search-clear")
                                            .icon(IconName::Close)
                                            .ghost()
                                            .xsmall()
                                            .debug_selector(|| "admin-accounts-search-clear".into())
                                            .on_click(cx.listener(move |_, _, window, cx| {
                                                clear_input.update(cx, |s, cx| {
                                                    s.set_value("", window, cx);
                                                });
                                                cx.notify();
                                            })),
                                        "admin-accounts-search-clear",
                                        text::SEARCH_CLEAR.get(),
                                    )
                                    .into_any_element()
                                } else {
                                    div().into_any_element()
                                }),
                        ),
                )
                .child(
                    Button::new("admin-accounts-refresh")
                        .small()
                        .ghost()
                        .icon(IconName::RefreshCw)
                        .loading(refresh_loading)
                        .tooltip(text::ACCOUNTS_REFRESH.get())
                        .accessibility_label(text::ACCOUNTS_REFRESH.get())
                        .debug_selector(|| "admin-accounts-refresh".into())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.refresh_accounts_manually(cx);
                        })),
                ),
        );

        let providers = [
            (
                ProviderKind::Codex,
                "Codex",
                text::PROVIDER_CODEX_DESC.get(),
            ),
            (
                ProviderKind::Claude,
                "Claude",
                text::PROVIDER_CLAUDE_DESC.get(),
            ),
            (
                ProviderKind::Antigravity,
                "Antigravity",
                text::PROVIDER_AGY_DESC.get(),
            ),
            (
                ProviderKind::OpenCode,
                "OpenCode",
                text::PROVIDER_OPENCODE_DESC.get(),
            ),
        ];

        let now = crate::accounts::display::now();
        let duplicates =
            duplicate_account_labels(&self.accounts_snapshot.accounts, &self.identities.0);
        let mut status_index = std::collections::BTreeMap::new();
        for status in &self.accounts_snapshot.statuses {
            status_index
                .entry(status.account_id.clone())
                .or_insert_with(|| status.clone());
        }
        let host_label = self.account_host_label();

        let mut installed_rows: Vec<gpui::AnyElement> = Vec::new();
        let mut not_installed_count = 0usize;
        let mut not_installed_matched_any = false;
        let mut not_installed_rows: Vec<gpui::AnyElement> = Vec::new();

        for (provider, title, subtitle) in providers {
            let mut accounts: Vec<_> = self
                .accounts_snapshot
                .accounts
                .iter()
                // Orca 캐시 감지 행은 실행할 프로필이 없으므로 계정 목록에 노출하지 않는다.
                .filter(|a| a.provider == provider && !crate::accounts::orca_managed(a))
                .cloned()
                .collect();
            let provider_installed = if self.account_host.is_remote() {
                if provider == ProviderKind::Antigravity {
                    self.antigravity
                        .state
                        .as_ref()
                        .is_some_and(|s| !s.accounts.is_empty() || s.current_account.is_some())
                        || !accounts.is_empty()
                } else {
                    !accounts.is_empty()
                }
            } else {
                crate::accounts::installed::is_installed(cx, provider)
            };

            let provider_matched =
                accounts_dashboard::provider_matches_query(provider, title, &query);
            let show_in_bar = status_provider_visible(provider, cx);
            let install_action = (!provider_installed)
                .then(|| agent_install_command(provider.as_str()))
                .flatten()
                .map(|install_cmd| {
                    let install_id = format!("admin-install-provider-{}", provider.as_str());
                    let install_debug = install_id.clone();
                    let install_host = self.account_host.clone();
                    layout::secondary(
                        gpui::ElementId::Name(install_id.into()),
                        text::INSTALL_IN_TERMINAL.get(),
                    )
                    .xsmall()
                    .icon(IconName::SquareTerminal)
                    .debug_selector(move || install_debug.clone())
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(install_cmd.clone()));
                        queue_terminal_command_on(install_host.clone(), install_cmd.clone(), cx);
                    })
                    .into_any_element()
                });

            if provider == ProviderKind::Antigravity {
                let agy_state = self.antigravity.state.as_ref();
                let agy_account_matched = has_query
                    && (agy_state.is_some_and(|s| {
                        s.accounts.iter().any(|a| {
                            accounts_dashboard::antigravity_account_matches_query(
                                a.email.as_deref(),
                                text::AGY_SAVED_ACCOUNT.get(),
                                &query,
                            )
                        }) || s.current_account.as_ref().is_some_and(|c| {
                            accounts_dashboard::antigravity_account_matches_query(
                                c.email.as_deref(),
                                text::AGY_CURRENT_LOGIN.get(),
                                &query,
                            )
                        })
                    }) || accounts.iter().any(|a| {
                        let (_, heading) = account_heading(a);
                        accounts_dashboard::account_matches_query(a, &heading, &query)
                    }));
                let matches_search = !has_query || provider_matched || agy_account_matched;

                if !provider_installed {
                    not_installed_count += 1;
                    if matches_search && has_query {
                        not_installed_matched_any = true;
                    }
                    if !(self.not_installed_open || (has_query && matches_search)) {
                        continue;
                    }
                } else if !matches_search {
                    continue;
                }

                let forced_open = (has_query && matches_search)
                    || self.terminal_login_provider == Some(provider)
                    || self.antigravity.sign_in_flow_id.is_some()
                    || self.antigravity.has_own_running_sign_in();
                let expanded = forced_open || self.accounts_expanded.contains(&provider);

                let account_count = match agy_state {
                    Some(s) if !s.accounts.is_empty() => s.accounts.len(),
                    Some(s) if s.current_account.is_some() => 1,
                    _ => accounts.len(),
                };
                let active_conn = if !provider_installed {
                    None
                } else if agy_state.and_then(|s| s.current_account.as_ref()).is_some() {
                    Some(krill_proto::usage::ConnectionStatus::Connected)
                } else if agy_state.is_some() {
                    Some(krill_proto::usage::ConnectionStatus::NeedsLogin)
                } else {
                    Some(krill_proto::usage::ConnectionStatus::Checking)
                };
                let (status_tone, status_label) = accounts_dashboard::summary_status_badge(
                    provider_installed,
                    active_conn,
                    false,
                );

                let fallback_active = accounts.iter().find(|a| a.active);
                let (active_label, active_muted) = if let Some(s) = agy_state {
                    if let Some(active_acc) = s
                        .active_account_id
                        .as_deref()
                        .and_then(|id| s.accounts.iter().find(|a| a.id == id))
                    {
                        (
                            active_acc
                                .email
                                .clone()
                                .unwrap_or_else(|| text::AGY_SAVED_ACCOUNT.get().to_owned()),
                            false,
                        )
                    } else if let Some(curr) = s.current_account.as_ref() {
                        (
                            curr.email
                                .clone()
                                .unwrap_or_else(|| text::AGY_CURRENT_LOGIN.get().to_owned()),
                            false,
                        )
                    } else {
                        (text::ACCOUNTS_NOT_SIGNED_IN.get().to_owned(), true)
                    }
                } else if let Some(acc) = fallback_active {
                    let label = acc
                        .email
                        .as_deref()
                        .filter(|e| !e.trim().is_empty())
                        .unwrap_or(acc.label.as_str())
                        .to_owned();
                    (label, false)
                } else {
                    (text::ACCOUNTS_NOT_SIGNED_IN.get().to_owned(), true)
                };

                let stored_usage = self.antigravity.usage.as_ref().or_else(|| {
                    agy_state.and_then(|s| {
                        s.active_account_id
                            .as_deref()
                            .and_then(|id| s.accounts.iter().find(|a| a.id == id))
                            .and_then(|a| a.usage.as_ref())
                    })
                });
                let gauges = accounts_dashboard::summary_gauges_for_antigravity(
                    stored_usage,
                    Some(&self.accounts_snapshot),
                    fallback_active,
                    now,
                );
                let can_start_agy_sign_in = provider_installed
                    && agy_state.is_some_and(|s| s.sign_in_supported && !s.vault_locked);
                let agy_busy = self.antigravity.busy;
                let agy_sign_in_busy = self.antigravity.sign_in_busy;
                let agy_other_window = self.antigravity.other_window_running();
                let agy_own_running = self.antigravity.has_own_running_sign_in();
                let agy_add_intent = if agy_state.is_some_and(|s| s.current_account.is_some()) {
                    AntigravitySignInIntent::AddAccount
                } else {
                    AntigravitySignInIntent::SignIn
                };
                let add_disabled = !can_start_agy_sign_in
                    || agy_busy
                    || agy_sign_in_busy
                    || agy_own_running
                    || agy_other_window;

                let summary_row = accounts_dashboard::render_provider_summary_row(
                    accounts_dashboard::ProviderSummaryRow {
                        provider,
                        title,
                        subtitle,
                        account_count,
                        status_tone,
                        status_label,
                        active_label,
                        active_muted,
                        gauges: &gauges,
                        expanded,
                        show_in_bar,
                        add_disabled,
                        add_loading: agy_sign_in_busy,
                        extra_action: install_action,
                    },
                    p,
                    cx.listener(move |this, _, _, cx| {
                        if this.accounts_expanded.contains(&provider) {
                            this.accounts_expanded.remove(&provider);
                        } else {
                            this.accounts_expanded.insert(provider);
                        }
                        cx.notify();
                    }),
                    cx.listener(move |this, _, _, cx| {
                        this.accounts_expanded.insert(provider);
                        if can_start_agy_sign_in {
                            this.start_antigravity_sign_in(agy_add_intent, cx);
                        } else {
                            cx.notify();
                        }
                    }),
                    move |on, _, cx| {
                        set_status_provider_visible(provider, on, cx);
                    },
                );

                let mut entry = div()
                    .id("admin-accounts-section-agy")
                    .debug_selector(|| "admin-accounts-section-agy".into())
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(summary_row);

                if expanded {
                    let agy_refresh_disabled = agy_busy || agy_sign_in_busy || agy_own_running;
                    let body_rows = self.render_antigravity_rows(provider_installed, window, cx);
                    let mut body = div()
                        .id("admin-accounts-body-agy")
                        .debug_selector(|| "admin-accounts-body-agy".into())
                        .w_full()
                        .min_w_0()
                        .bg(p.background.opacity(0.35))
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .px_3()
                                .py_2()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .id("admin-agy-description")
                                        .debug_selector(|| "admin-agy-description".into())
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(crate::ui::TEXT_XS)
                                        .text_color(p.muted_foreground)
                                        .child(subtitle),
                                )
                                .child(
                                    Button::new("admin-agy-refresh-accounts")
                                        .xsmall()
                                        .ghost()
                                        .icon(if agy_busy {
                                            IconName::LoaderCircle
                                        } else {
                                            IconName::RefreshCw
                                        })
                                        .tooltip(text::AGY_REFRESH_ACCOUNTS.get())
                                        .accessibility_label(text::AGY_REFRESH_ACCOUNTS.get())
                                        .disabled(agy_refresh_disabled)
                                        .debug_selector(|| "admin-agy-refresh-accounts".into())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.run_antigravity_action(
                                                antigravity::AntigravityAction::List,
                                                cx,
                                            );
                                        })),
                                ),
                        );
                    for row in body_rows {
                        body = body.child(div().flex_none().h_px().bg(p.border)).child(row);
                    }
                    entry = entry
                        .child(div().flex_none().h_px().bg(p.border))
                        .child(body);
                }

                if provider_installed {
                    installed_rows.push(entry.into_any_element());
                } else {
                    not_installed_rows.push(entry.into_any_element());
                }
                continue;
            }

            // 시스템 기본값(호스트) 계정을 맨 위에 둔다(Orca accounts-pane 패리티).
            accounts.sort_by_key(|a| !a.host_default);
            let matching_accounts: Vec<_> = if !has_query || provider_matched {
                accounts.iter().collect()
            } else {
                accounts
                    .iter()
                    .filter(|a| {
                        let (_, heading) = account_heading(a);
                        accounts_dashboard::account_matches_query(a, &heading, &query)
                    })
                    .collect()
            };
            let matches_search = !has_query || provider_matched || !matching_accounts.is_empty();

            // OWE-706: 설치되지 않은 프로바이더는 접힌 묶음 아래로 보낸다. 접혀 있으면 만들지 않는다.
            if !provider_installed {
                not_installed_count += 1;
                if matches_search && has_query {
                    not_installed_matched_any = true;
                }
                if !(self.not_installed_open || (has_query && matches_search)) {
                    continue;
                }
            } else if !matches_search {
                continue;
            }

            let active_acc = accounts.iter().find(|a| a.active);
            let active_usage = active_acc.map(|acc| {
                crate::accounts::display::account(acc, status_index.get(acc.id.as_str()), now)
            });
            let active_conn = active_acc.zip(active_usage.as_ref()).and_then(|(acc, u)| {
                crate::accounts::display::connection(&self.accounts_snapshot, acc, u)
            });
            let active_rate_limited = active_usage
                .as_ref()
                .is_some_and(|u| u.status == AccountStatus::RateLimited);
            let (status_tone, status_label) = accounts_dashboard::summary_status_badge(
                provider_installed,
                active_conn,
                active_rate_limited,
            );
            let (active_label, active_muted) = if let Some(acc) = active_acc {
                let text_val = acc
                    .email
                    .as_deref()
                    .filter(|e| !e.trim().is_empty())
                    .map_or_else(
                        || {
                            if acc.host_default {
                                text::SYSTEM_DEFAULT.get().to_owned()
                            } else {
                                acc.label.clone()
                            }
                        },
                        str::to_owned,
                    );
                (text_val, false)
            } else if !provider_installed {
                (text::ACCOUNTS_NOT_SIGNED_IN.get().to_owned(), true)
            } else {
                (text::SYSTEM_DEFAULT.get().to_owned(), true)
            };
            let gauges = active_acc
                .or_else(|| accounts.first())
                .map(|acc| {
                    accounts_dashboard::summary_gauges_for_account(
                        &self.accounts_snapshot,
                        acc,
                        now,
                    )
                })
                .unwrap_or_default();

            let forced_open = (has_query && matches_search)
                || self.terminal_login_provider == Some(provider)
                || self
                    .login_pending
                    .as_ref()
                    .is_some_and(|lp| accounts.iter().any(|a| a.id == lp.account_id))
                || self
                    .rename
                    .as_ref()
                    .is_some_and(|(id, _)| accounts.iter().any(|a| a.id == *id))
                || self
                    .removing
                    .as_deref()
                    .is_some_and(|id| accounts.iter().any(|a| a.id == id))
                || self.armed.as_deref().is_some_and(|armed| {
                    armed
                        .strip_prefix("admin-reset-usage-")
                        .is_some_and(|id| accounts.iter().any(|a| a.id == id))
                });
            let expanded = forced_open || self.accounts_expanded.contains(&provider);

            let summary_row = accounts_dashboard::render_provider_summary_row(
                accounts_dashboard::ProviderSummaryRow {
                    provider,
                    title,
                    subtitle,
                    account_count: accounts.len(),
                    status_tone,
                    status_label,
                    active_label,
                    active_muted,
                    gauges: &gauges,
                    expanded,
                    show_in_bar,
                    // OWE-881: 브라우저 로그인 진행 중에는 중복 시작을 막는다.
                    add_disabled: self.login_pending.is_some(),
                    add_loading: false,
                    extra_action: install_action,
                },
                p,
                cx.listener(move |this, _, _, cx| {
                    if this.accounts_expanded.contains(&provider) {
                        this.accounts_expanded.remove(&provider);
                    } else {
                        this.accounts_expanded.insert(provider);
                    }
                    cx.notify();
                }),
                cx.listener(move |this, _, _, cx| {
                    this.accounts_expanded.insert(provider);
                    this.login_account(provider, None, cx);
                }),
                move |on, _, cx| {
                    set_status_provider_visible(provider, on, cx);
                },
            );

            let section_id = format!("admin-accounts-section-{}", provider.as_str());
            let section_debug = section_id.clone();
            let mut entry = div()
                .id(SharedString::from(section_id))
                .debug_selector(move || section_debug.clone())
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .child(summary_row);

            if expanded {
                let body_id = format!("admin-accounts-body-{}", provider.as_str());
                let body_debug = body_id.clone();
                let mut body = div()
                    .id(SharedString::from(body_id))
                    .debug_selector(move || body_debug.clone())
                    .w_full()
                    .min_w_0()
                    .bg(p.background.opacity(0.35))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .px_3()
                            .py_2()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(crate::ui::TEXT_XS)
                                    .text_color(p.muted_foreground)
                                    .child(subtitle),
                            )
                            .when(
                                !self.account_host.is_remote()
                                    && matches!(
                                        provider,
                                        ProviderKind::Claude | ProviderKind::Codex
                                    ),
                                |d| {
                                    let add_copy_id = format!(
                                        "admin-add-account-copy-link-{}",
                                        provider.as_str()
                                    );
                                    let add_copy_debug = add_copy_id.clone();
                                    d.child(
                                        layout::ghost(
                                            gpui::ElementId::Name(add_copy_id.into()),
                                            text::ACCOUNTS_ADD_COPY_LINK.get(),
                                        )
                                        .xsmall()
                                        .icon(IconName::Copy)
                                        .disabled(self.login_pending.is_some())
                                        .debug_selector(move || add_copy_debug.clone())
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                this.accounts_expanded.insert(provider);
                                                this.login_account_with_mode(
                                                    provider, None, false, cx,
                                                );
                                            }),
                                        ),
                                    )
                                },
                            ),
                    );

                // OpenCode·원격 로그인은 안내 카드의 [터미널에서 실행]을 눌러야 명령이 간다.
                if self.terminal_login_provider == Some(provider) {
                    let run_id = format!("admin-{}-login-run", provider.as_str());
                    let dismiss_id = format!("admin-{}-login-dismiss", provider.as_str());
                    let guide_id = format!("admin-{}-login-guide", provider.as_str());
                    body =
                        body.child(
                            div().w_full().min_w_0().px_3().pb_2().child(
                                layout::card(p)
                                    .id(SharedString::from(guide_id.clone()))
                                    .debug_selector(move || guide_id.clone())
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .child(layout::label(
                                        p,
                                        text::ACCOUNT_LOGIN_UNSUPPORTED.get(),
                                        if provider == ProviderKind::Antigravity {
                                            text::AGY_LOGIN_GUIDE.get().to_owned()
                                        } else if provider == ProviderKind::OpenCode {
                                            text::OPENCODE_LOGIN_GUIDE.get().to_owned()
                                        } else {
                                            text::REMOTE_CLI_LOGIN_GUIDE.get().to_owned()
                                        },
                                    ))
                                    .child(
                                        layout::controls()
                                            .child(
                                                layout::secondary(
                                                    gpui::ElementId::Name(run_id.clone().into()),
                                                    text::OPENCODE_LOGIN_RUN.get(),
                                                )
                                                .icon(IconName::SquareTerminal)
                                                .debug_selector(move || run_id.clone())
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.run_terminal_login(cx);
                                                })),
                                            )
                                            .child(
                                                layout::ghost(
                                                    gpui::ElementId::Name(
                                                        dismiss_id.clone().into(),
                                                    ),
                                                    text::OPENCODE_LOGIN_DISMISS.get(),
                                                )
                                                .debug_selector(move || dismiss_id.clone())
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.terminal_login_provider = None;
                                                    this.terminal_login_account = None;
                                                    cx.notify();
                                                })),
                                            ),
                                    ),
                            ),
                        );
                }

                if provider == ProviderKind::OpenCode && self.account_host.is_local() {
                    let open = self.opencode_key_open;
                    let configured = self.opencode_api_key_configured;
                    body = body.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .px_3()
                            .pb_2()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        layout::ghost(
                                            "admin-opencode-api-key-toggle",
                                            text::OPENCODE_APIKEY_TITLE.get(),
                                        )
                                        .icon(if open {
                                            IconName::ChevronDown
                                        } else {
                                            IconName::ChevronRight
                                        })
                                        .debug_selector(|| "admin-opencode-api-key-toggle".into())
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.opencode_key_open = !this.opencode_key_open;
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                    // 파일을 읽기 전에는 저장 여부를 단정하지 않는다.
                                    .children(configured.map(|configured| {
                                        crate::ui::badge(
                                            p,
                                            if configured {
                                                crate::ui::BadgeTone::Success
                                            } else {
                                                crate::ui::BadgeTone::Muted
                                            },
                                            if configured {
                                                text::OPENCODE_APIKEY_SAVED.get()
                                            } else {
                                                text::OPENCODE_APIKEY_NOT_SAVED.get()
                                            },
                                        )
                                        .id("admin-opencode-api-key-badge")
                                        .debug_selector(|| "admin-opencode-api-key-badge".into())
                                    })),
                            )
                            .when(open, |d| {
                                d.child(self.render_opencode_api_key_card(window, cx))
                            }),
                    );
                }

                for acc in &matching_accounts {
                    body = body.child(div().flex_none().h_px().bg(p.border)).child(
                        self.render_account_row(
                            acc,
                            status_index.get(acc.id.as_str()),
                            duplicates.get(&acc.id).cloned(),
                            cx,
                        ),
                    );
                }

                // 이 호스트에 추가한 계정이 없으면 한 줄로 안내한다.
                if (!has_query || provider_matched)
                    && !accounts
                        .iter()
                        .any(|a| !a.host_default && !crate::accounts::orca_managed(a))
                {
                    let empty_id = format!("admin-accounts-empty-{}", provider.as_str());
                    body = body.child(
                        div()
                            .id(SharedString::from(empty_id.clone()))
                            .debug_selector(move || empty_id.clone())
                            .w_full()
                            .min_w_0()
                            .px_3()
                            .py_2()
                            .border_t_1()
                            .border_color(p.border)
                            .text_size(crate::ui::TEXT_XS)
                            .text_color(p.muted_foreground)
                            .child(text::ACCOUNTS_EMPTY_HINT.format(&[("host", &host_label)])),
                    );
                }

                entry = entry
                    .child(div().flex_none().h_px().bg(p.border))
                    .child(body);
            }

            if provider_installed {
                installed_rows.push(entry.into_any_element());
            } else {
                not_installed_rows.push(entry.into_any_element());
            }
        }

        let mut card_rows: Vec<gpui::AnyElement> = installed_rows;
        if card_rows.is_empty() && has_query && !not_installed_matched_any {
            card_rows.push(
                div()
                    .id("admin-accounts-search-empty")
                    .debug_selector(|| "admin-accounts-search-empty".into())
                    .w_full()
                    .px_3()
                    .py_4()
                    .text_size(crate::ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .child(text::ACCOUNTS_SEARCH_EMPTY.get())
                    .into_any_element(),
            );
        }

        if not_installed_count > 0 {
            let fold_open = self.not_installed_open || (has_query && not_installed_matched_any);
            card_rows.push(
                accounts_dashboard::render_not_installed_fold_row(
                    not_installed_count,
                    fold_open,
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.not_installed_open = !this.not_installed_open;
                        cx.notify();
                    }),
                )
                .into_any_element(),
            );
            if fold_open {
                card_rows.extend(not_installed_rows);
            }
        }

        root = root.child(crate::ui::group(p, card_rows));

        let orphans_open = self.orphans_open;
        if !self.orphan_profiles.is_empty() {
            root = root.child(
                div().flex().flex_wrap().items_center().gap_2().child(
                    layout::ghost(
                        "admin-orphan-toggle",
                        text::ORPHANS_TITLE
                            .format(&[("count", &self.orphan_profiles.len().to_string())]),
                    )
                    .icon(if orphans_open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .debug_selector(|| "admin-orphan-toggle".into())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.orphans_open = !this.orphans_open;
                        cx.notify();
                    })),
                ),
            );
        }

        // OWE-704: 이전 "제거"가 남긴 프로필 폴더 정리(휴지통 이동, 두 번 눌러 확인).
        if orphans_open && !self.orphan_profiles.is_empty() {
            let purge = self.confirm_button(
                "admin-purge-orphans",
                text::ORPHANS_PURGE.get(),
                cx,
                Self::purge_orphan_profiles,
            );
            root = root.child(
                layout::card(p)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .id("admin-orphan-profiles")
                    .debug_selector(|| "admin-orphan-profiles".into())
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(layout::label(
                                p,
                                text::ORPHANS_TITLE
                                    .format(&[("count", &self.orphan_profiles.len().to_string())]),
                                Some(text::ORPHANS_DESC.get()),
                            ))
                            .child(layout::controls().child(purge)),
                    )
                    .children(self.orphan_profiles.iter().map(|o| {
                        div()
                            .w_full()
                            .min_w_0()
                            .font_family(crate::ui::FONT_MONO)
                            .text_size(crate::ui::TEXT_SM)
                            .text_color(p.muted_foreground)
                            .truncate()
                            .child(o.dir.clone())
                    })),
            );
        }
        root
    }

    /// 기본 계정을 바꿀 때 실행 중 세션 처리(묻기·자동 재시작·유지) 선택기.
    fn render_switch_policy_row(cx: &mut Context<Self>) -> gpui::Div {
        use crate::i18n::catalog::session_switch as switch_text;
        let p = crate::ui::palette(cx);
        let current = running_session_switch_policy(cx);
        let option = |id: &'static str, label: &'static str, policy: RunningSessionSwitchPolicy| {
            layout::segment(p, id, label, current == policy)
                .debug_selector(move || id.into())
                .on_click(move |_, _, cx| set_running_session_switch_policy(policy, cx))
        };
        crate::ui::group(
            p,
            [crate::ui::group_row()
                .child(layout::label(p, switch_text::POLICY_TITLE.get(), None))
                .child(
                    layout::controls().child(layout::segmented_control(
                        p,
                        [
                            (
                                "settings-switch-policy-ask",
                                switch_text::POLICY_ASK.get(),
                                RunningSessionSwitchPolicy::Ask,
                            ),
                            (
                                "settings-switch-policy-restart",
                                switch_text::POLICY_RESTART.get(),
                                RunningSessionSwitchPolicy::Restart,
                            ),
                            (
                                "settings-switch-policy-keep",
                                switch_text::POLICY_KEEP.get(),
                                RunningSessionSwitchPolicy::Keep,
                            ),
                        ]
                        .into_iter()
                        .map(|(id, label, policy)| option(id, label, policy)),
                    )),
                )],
        )
    }

    fn render_agents_tab(
        &mut self,
        s: &Settings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let p = crate::ui::palette(cx);
        let chat_auto_continue_row = crate::ui::group_row()
            .child(self.search_focus.label(
                p,
                text::CHAT_AUTO_CONTINUE_TITLE.get(),
                Some(text::CHAT_AUTO_CONTINUE_DESC.get()),
            ))
            .child(
                layout::controls().child(
                    layout::switch(
                        p,
                        "admin-chat-auto-continue",
                        s.chat_auto_continue_after_rate_limit,
                        false,
                        |next, _, cx| {
                            edit(cx, move |s| s.chat_auto_continue_after_rate_limit = next);
                        },
                    )
                    .aria_label(text::CHAT_AUTO_CONTINUE_TITLE.get()),
                ),
            );

        let resume_work_on_restart_row = crate::ui::group_row()
            .child(self.search_focus.label(
                p,
                text::RESUME_WORK_ON_RESTART_TITLE.get(),
                Some(text::RESUME_WORK_ON_RESTART_DESC.get()),
            ))
            .child(
                layout::controls().child(
                    layout::switch(
                        p,
                        "admin-resume-work-on-restart",
                        s.resume_work_on_restart,
                        false,
                        |next, _, cx| {
                            edit(cx, move |s| s.resume_work_on_restart = next);
                        },
                    )
                    .aria_label(text::RESUME_WORK_ON_RESTART_TITLE.get()),
                ),
            );

        let prompt_cache_timer_row = crate::ui::group_row()
            .child(self.search_focus.label(
                p,
                text::PROMPT_CACHE_TIMER_TITLE.get(),
                Some(text::PROMPT_CACHE_TIMER_DESC.get()),
            ))
            .child(
                layout::controls().child(
                    layout::switch(
                        p,
                        "admin-prompt-cache-timer",
                        s.prompt_cache_timer_enabled,
                        false,
                        |next, _, cx| {
                            edit(cx, move |s| s.prompt_cache_timer_enabled = next);
                        },
                    )
                    .aria_label(text::PROMPT_CACHE_TIMER_TITLE.get()),
                ),
            );

        let bot_queue_follow_ups_row = crate::ui::group_row()
            .child(self.search_focus.label(
                p,
                text::BOT_QUEUE_FOLLOW_UPS_TITLE.get(),
                Some(text::BOT_QUEUE_FOLLOW_UPS_DESC.get()),
            ))
            .child(
                layout::controls().child(
                    layout::switch(
                        p,
                        "admin-bot-queue-follow-ups",
                        s.bot_queue_follow_ups,
                        false,
                        |next, _, cx| {
                            edit(cx, move |s| s.bot_queue_follow_ups = next);
                        },
                    )
                    .aria_label(text::BOT_QUEUE_FOLLOW_UPS_TITLE.get()),
                ),
            );

        // YOLO 토글은 `settings.toml` 저장과 함께 셸이 데몬에 적용할 권한 요청을 남긴다(Orca AgentPermissionsSetting 세그먼트).
        let yolo_seg = layout::segment(
            p,
            "admin-yolo-yolo",
            text::YOLO_MODE_YOLO.get(),
            s.yolo_mode,
        )
        .debug_selector(|| "admin-yolo-yolo".into())
        .on_click(|_, _, cx| {
            cx.global_mut::<Config>().pending_permission =
                Some(krill_proto::agent::Permission::Yolo);
            edit(cx, move |s| s.yolo_mode = true);
        });
        let manual_seg = layout::segment(
            p,
            "admin-yolo-manual",
            text::YOLO_MODE_MANUAL.get(),
            !s.yolo_mode,
        )
        .debug_selector(|| "admin-yolo-manual".into())
        .on_click(|_, _, cx| {
            cx.global_mut::<Config>().pending_permission =
                Some(krill_proto::agent::Permission::Manual);
            edit(cx, move |s| s.yolo_mode = false);
        });
        let yolo_row = crate::ui::group_row()
            .py_1p5()
            .child(
                self.search_focus
                    .label(p, text::YOLO_TITLE.get(), Some(text::YOLO_DESC.get())),
            )
            .child(
                layout::controls().child(
                    layout::segmented_control(p, [yolo_seg, manual_seg])
                        .id("admin-yolo-toggle")
                        .debug_selector(|| "admin-yolo-toggle".into()),
                ),
            );

        let hooks_row = crate::ui::group_row()
            .child(self.search_focus.label(
                p,
                text::AGENT_HOOKS_TITLE.get(),
                Some(text::AGENT_HOOKS_DESC.get()),
            ))
            .child(
                layout::controls().child(
                    layout::switch(
                        p,
                        "agent-hooks-toggle",
                        s.agent_status_hooks,
                        false,
                        |next, _, cx| {
                            edit(cx, move |s| s.agent_status_hooks = next);
                            if let Some(env) = (!cfg!(test))
                                .then(crate::onboarding::Env::current)
                                .flatten()
                            {
                                crate::onboarding::actions::apply_hook_preference(env, next, cx)
                                    .detach();
                            }
                        },
                    )
                    .aria_label(text::AGENT_HOOKS_TITLE.get()),
                ),
            );

        let auto_setup_row = crate::ui::group_row()
            .child(self.search_focus.label(
                p,
                text::AUTO_SETUP_ALL_TITLE.get(),
                Some(text::AUTO_SETUP_ALL_DESC.get()),
            ))
            .child(
                layout::controls().child(
                    layout::primary("admin-agents-setup-all", text::AUTO_SETUP_ALL_BTN.get())
                        .debug_selector(|| "admin-agents-setup-all".into())
                        .on_click(cx.listener(|this, _, _, cx| {
                            let base = if cfg!(test) {
                                state_dir(cx).unwrap_or_else(crate::accounts::default_home)
                            } else {
                                crate::accounts::default_home()
                            };
                            let state = state_dir(cx).unwrap_or_else(|| base.clone());
                            let env = (!cfg!(test))
                                .then(crate::onboarding::Env::current)
                                .flatten();
                            let bg_env = env.clone();
                            this.file_job(
                                "setup-agents",
                                move || {
                                    if let Some(env) = &bg_env
                                        && !env.is_isolated_state()
                                    {
                                        drop(crate::onboarding::stage_binaries(&env.krill, &base));
                                    }
                                    let installed = setup_all_agents_and_skills_at(&base, &state);
                                    if let Some(env) = &bg_env
                                        && !env.is_isolated_state()
                                    {
                                        drop(
                                            crate::onboarding::install_codex_hook_with_login_path(
                                                env, &state,
                                            ),
                                        );
                                    }
                                    installed
                                },
                                move |this, installed, cx| {
                                    if let Some(env) = env
                                        && !env.is_isolated_state()
                                    {
                                        crate::onboarding::actions::auto_prepare(env, cx).detach();
                                    }
                                    if !installed.is_empty() {
                                        this.skill_status = Some(
                                            text::SKILLS_INSTALLED
                                                .format(&[("path", &installed.join(", "))])
                                                .into(),
                                        );
                                    }
                                },
                                cx,
                            );
                        })),
                ),
            );

        let open_toml_row = crate::ui::group_row()
            .child(self.search_focus.label(
                p,
                text::AGENTS_PROFILES_TITLE.get(),
                Some(text::AGENTS_PROFILES_DESC.get()),
            ))
            .child(
                layout::controls().child(
                    layout::secondary("admin-agents-open-toml", text::AGENTS_OPEN_TOML.get())
                        .icon(gpui_component::IconName::ExternalLink)
                        .debug_selector(|| "admin-agents-open-toml".into())
                        .on_click(|_, _, cx| {
                            open_file(krill_proto::agent::FILE_NAME, "", cx);
                        }),
                ),
            );
        let quick_commands_row = crate::ui::group_row()
            .child(layout::label(
                p,
                text::TAB_QUICK_COMMANDS.get(),
                Some(text::TAB_QUICK_COMMANDS_DESC.get()),
            ))
            .child(
                layout::controls().child(
                    layout::secondary("open-quick-commands", text::DISK_OPEN.get())
                        .debug_selector(|| "open-quick-commands".into())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.set_tab(AdminTab::QuickCommands, cx);
                        })),
                ),
            );
        let project_row = crate::ui::group_row()
            .child(layout::label(
                p,
                text::TAB_PROJECT.get(),
                Some(text::TAB_PROJECT_DESC.get()),
            ))
            .child(
                layout::controls().child(
                    layout::secondary("open-project-settings", text::DISK_OPEN.get())
                        .debug_selector(|| "open-project-settings".into())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.set_tab(AdminTab::Project, cx);
                        })),
                ),
            );

        let (trust_row, trust_confirm) = self.render_workspace_trust(s, cx);
        let dir = state_dir(cx);
        self.ensure_agents_file(dir.as_deref(), cx);
        // 초기 읽기가 끝나기 전에는 행 자리만 두고 펼치기를 잠근다. 이때 편집기를 기본값으로 만들면
        // 사용자 인자가 늦게 도착해도 입력 상태에 반영되지 않는다.
        let loaded = dir.is_none() || self.agents_file_cache.0.is_some();
        let list = self.render_agent_list(&s.default_agent, loaded, window, cx);
        let add_providers = self.render_add_providers_section(loaded, window, cx);
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(layout::section_title(
                p,
                "agents-section-safety",
                text::SECTION_AGENT_SAFETY.get(),
            ))
            .child(crate::ui::group(p, [yolo_row, trust_row]))
            .children(trust_confirm)
            .child(list)
            .child(add_providers)
            .children(self.skill_status.clone().map(|status| {
                layout::card(p)
                    .debug_selector(|| "admin-agent-setup-status".into())
                    .child(div().text_size(crate::ui::TEXT_XS).child(status))
            }))
            .child(crate::ui::group(
                p,
                [
                    open_toml_row,
                    chat_auto_continue_row,
                    resume_work_on_restart_row,
                    prompt_cache_timer_row,
                    bot_queue_follow_ups_row,
                    hooks_row,
                    auto_setup_row,
                    quick_commands_row,
                    project_row,
                ],
            ))
    }

    /// 신뢰 확인 자동 통과 행과, 켤 때 나오는 확인 카드.
    #[inline(never)]
    fn render_workspace_trust(
        &mut self,
        s: &Settings,
        cx: &mut Context<Self>,
    ) -> (gpui::Div, Option<gpui::Stateful<gpui::Div>>) {
        let p = crate::ui::palette(cx);
        let view = cx.entity();
        let row = crate::ui::group_row()
            .py_1p5()
            .child(self.search_focus.label(
                p,
                text::WORKSPACE_TRUST_PRESET.get(),
                Some(text::WORKSPACE_TRUST_PRESET_DESC.get()),
            ))
            .child(
                layout::controls().child(
                    layout::switch(
                        p,
                        "workspace-trust-preset-toggle",
                        s.workspace_trust_preset_enabled,
                        false,
                        move |next, _, cx| {
                            view.update(cx, |this, cx| {
                                if next {
                                    if !current(cx).workspace_trust_preset_enabled {
                                        this.workspace_trust_confirm_pending = true;
                                        cx.notify();
                                    }
                                } else {
                                    this.workspace_trust_confirm_pending = false;
                                    edit(cx, move |s| s.workspace_trust_preset_enabled = false);
                                    cx.notify();
                                }
                            });
                        },
                    )
                    .aria_label(text::WORKSPACE_TRUST_PRESET.get()),
                ),
            );
        let confirm = (self.workspace_trust_confirm_pending && !s.workspace_trust_preset_enabled)
            .then(|| {
                layout::card(p)
                    .id("workspace-trust-preset-confirm")
                    .debug_selector(|| "workspace-trust-preset-confirm".into())
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_size(crate::ui::TEXT_XS)
                            .text_color(p.foreground)
                            .child(text::WORKSPACE_TRUST_PRESET_CONFIRM_PROMPT.get()),
                    )
                    .child(
                        div()
                            .p_2()
                            .rounded(crate::ui::RADIUS_SM)
                            .bg(p.background)
                            .border_1()
                            .border_color(p.border)
                            .font_family(crate::ui::FONT_MONO)
                            .text_size(crate::ui::TEXT_SM)
                            .text_color(p.muted_foreground)
                            .child(text::WORKSPACE_TRUST_PRESET_CONFIRM_DIFF.get()),
                    )
                    .child(
                        layout::controls()
                            .child(
                                layout::primary(
                                    "workspace-trust-preset-confirm-yes",
                                    text::WORKSPACE_TRUST_PRESET_CONFIRM_YES.get(),
                                )
                                .debug_selector(|| "workspace-trust-preset-confirm-yes".into())
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.workspace_trust_confirm_pending = false;
                                        edit(cx, move |s| s.workspace_trust_preset_enabled = true);
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                layout::ghost(
                                    "workspace-trust-preset-confirm-cancel",
                                    text::WORKSPACE_TRUST_PRESET_CANCEL.get(),
                                )
                                .debug_selector(|| "workspace-trust-preset-confirm-cancel".into())
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.workspace_trust_confirm_pending = false;
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
            });
        (row, confirm)
    }

    /// 기본 에이전트 고르기와 실행 프로필을 합친 한 목록. 검색의 "기본 에이전트"는 이 목록으로 온다.
    #[inline(never)]
    fn render_agent_list(
        &mut self,
        default_agent: &str,
        loaded: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let p = crate::ui::palette(cx);
        let parsed = self.agents_parsed.clone();
        let effective = parsed.as_deref().unwrap_or_else(|| builtin_agents());
        let checks = crate::onboarding::snapshot(cx).checks;
        let row_context = AgentRowContext {
            default_agent,
            loaded,
            effective,
            checks: &checks,
        };
        let mut agent_ids: Vec<String> = effective.profiles.keys().cloned().collect();
        agent_ids.sort_by(|a, b| {
            krill_proto::agent::profile_rank(a)
                .cmp(&krill_proto::agent::profile_rank(b))
                .then_with(|| a.cmp(b))
        });
        let rows: Vec<_> = agent_ids
            .iter()
            .map(|agent_id| self.render_agent_catalog_row(agent_id, &row_context, window, cx))
            .collect();
        self.search_focus.anchored(
            p,
            text::DEFAULT_AGENT_TITLE.get(),
            crate::ui::group(p, rows)
                .id("admin-agents-catalog-card")
                .debug_selector(|| "admin-agents-catalog-card".into())
                .role(gpui::Role::RadioGroup)
                .aria_label(text::DEFAULT_AGENT_TITLE.get()),
        )
    }

    fn toggle_agent_row(&mut self, agent_id: &str, cx: &mut Context<Self>) {
        if !self.agent_expanded.remove(agent_id) {
            self.agent_expanded.insert(agent_id.to_owned());
        }
        cx.notify();
    }

    #[inline(never)]
    fn render_agent_catalog_row(
        &mut self,
        agent_id: &str,
        row_context: &AgentRowContext<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        use gpui_component::Sizable as _;
        use krill_proto::doctor::Status as DoctorStatus;
        use krill_proto::usage::ProviderKind;
        let p = crate::ui::palette(cx);
        let agent_id_owned = agent_id.to_owned();
        let AgentRowContext {
            default_agent,
            loaded,
            effective,
            checks,
        } = *row_context;
        let builtin_prof = builtin_agents().profiles.get(agent_id);
        let preset_prof = krill_proto::agent::preset_profiles().get(agent_id);
        let eff_prof = effective.profiles.get(agent_id);
        let is_builtin = builtin_prof.is_some();
        let display_name = eff_prof
            .or(builtin_prof)
            .or(preset_prof)
            .map_or(agent_id, |prof| prof.name.as_str())
            .to_owned();
        let provider = ProviderKind::parse(agent_id);
        let agent_check_id = format!("agent.{agent_id}");
        let hook_check_id = format!("hook.{agent_id}");
        let doctor_version = checks
            .iter()
            .find(|c| c.id == agent_check_id && c.status == DoctorStatus::Ok)
            .map(|c| c.detail.trim().to_owned())
            .filter(|d| !d.is_empty() && d != "version unknown");
        let doctor_not_installed = checks
            .iter()
            .any(|c| c.id == hook_check_id && c.status == DoctorStatus::Skip);
        let detected = if let Some(prov) = provider {
            crate::accounts::installed::is_installed(cx, prov)
        } else if cx
            .try_global::<crate::accounts::installed::InstalledAgents>()
            .and_then(|i| i.0.as_ref())
            .is_none()
        {
            true
        } else {
            crate::accounts::installed::agent_detected(
                cx,
                agent_id,
                eff_prof.and_then(krill_proto::agent::Profile::program),
            )
        };
        let is_installed = if doctor_version.is_some()
            || checks
                .iter()
                .any(|c| c.id == agent_check_id && c.status == DoctorStatus::Ok)
        {
            true
        } else if doctor_not_installed {
            false
        } else {
            detected
        };
        let (badge_tone, badge_text) = if is_installed {
            let text = match &doctor_version {
                Some(ver) => format!("{} {ver}", crate::i18n::catalog::onboarding::READY.get()),
                None => crate::i18n::catalog::onboarding::READY.get().to_owned(),
            };
            (crate::ui::BadgeTone::Success, text)
        } else {
            (
                crate::ui::BadgeTone::Muted,
                text::CONNECTION_NOT_INSTALLED.get().to_owned(),
            )
        };
        let badge_id = format!("admin-agent-installed-badge-{agent_id}");

        let cmd_name = eff_prof
            .and_then(krill_proto::agent::Profile::program)
            .unwrap_or(agent_id);
        let eff_args = eff_prof
            .map(|p| p.launch.get(1..).unwrap_or_default().join(" "))
            .unwrap_or_default();
        let eff_env = agent_environment_summary(eff_prof);
        let mut launch_summary = cmd_name.to_owned();
        if !eff_args.is_empty() {
            launch_summary.push(' ');
            launch_summary.push_str(&eff_args);
        }
        if !eff_env.is_empty() {
            launch_summary.push(' ');
            launch_summary.push_str(&eff_env);
        }
        let summary_id = format!("admin-agent-summary-{agent_id}");

        let install_button = agent_install_command(agent_id).map(|cmd_str| {
            let install_id = format!("admin-agent-install-{agent_id}");
            let sel = install_id.clone();
            let name = display_name.clone();
            layout::secondary(
                gpui::ElementId::Name(install_id.into()),
                text::INSTALL_IN_TERMINAL.get(),
            )
            .xsmall()
            .debug_selector(move || sel.clone())
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(cmd_str.clone()));
                queue_terminal_command(cmd_str.clone(), cx);
                this.skill_status =
                    Some(text::AGENT_INSTALL_QUEUED.format(&[("name", &name)]).into());
                cx.notify();
            }))
        });
        let (row_install, body_install) = if is_installed {
            (None, install_button)
        } else {
            (install_button, None)
        };

        let is_open = loaded && self.agent_expanded.contains(agent_id);
        let body = if is_open {
            let profile_count = provider.map_or(1usize, |prov| {
                self.accounts_snapshot
                    .accounts
                    .iter()
                    .filter(|a| a.provider == prov)
                    .count()
                    .max(1)
            });
            let active = provider.and_then(|prov| {
                self.accounts_snapshot
                    .accounts
                    .iter()
                    .find(|a| a.provider == prov && a.active)
            });
            let profiles = text::PROFILES_COUNT.format(&[("count", &profile_count.to_string())]);
            let dir_info = match active {
                Some(a) => format!("{} ({}), {profiles}", a.label, a.profile_dir),
                None => format!("{display_name}, {profiles}"),
            };
            let summary_text = format!("{launch_summary}, {dir_info}");
            let hook_button = is_builtin.then(|| {
                let hook_cmd = format!("krill hook install {agent_id}");
                let hook_id = format!("admin-agent-hook-{agent_id}");
                let hook_copy = hook_cmd.clone();
                let id_owned = agent_id_owned.clone();
                layout::secondary(
                    gpui::ElementId::Name(hook_id.clone().into()),
                    text::HOOK_INSTALL.get(),
                )
                .xsmall()
                .debug_selector(move || hook_id.clone())
                .tooltip(text::HOOK_INSTALL_TIP.format(&[("cmd", &hook_cmd)]))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(hook_copy.clone()));
                    let base = if cfg!(test) {
                        state_dir(cx).unwrap_or_else(crate::accounts::default_home)
                    } else {
                        crate::accounts::default_home()
                    };
                    let state = state_dir(cx).unwrap_or_else(|| base.clone());
                    if id_owned == "codex" {
                        queue_terminal_command(format!("{hook_copy} --yes"), cx);
                        this.skill_status = Some(text::HOOK_QUEUED.get().into());
                    } else {
                        let id = id_owned.clone();
                        let fallback = hook_copy.clone();
                        this.file_job(
                            "hook-install",
                            move || install_agent_hook_at(&id, &base, &state),
                            move |this, result, cx| {
                                this.skill_status = Some(match result {
                                    Ok(path) => text::SKILLS_INSTALLED
                                        .format(&[("path", &path.display().to_string())])
                                        .into(),
                                    Err(error) => {
                                        queue_terminal_command(format!("{fallback} --yes"), cx);
                                        text::HOOK_INSTALL_FAILED
                                            .format(&[("error", &error.to_string())])
                                            .into()
                                    }
                                });
                            },
                            cx,
                        );
                    }
                    cx.notify();
                }))
            });
            let docs_button = krill_proto::agent::agent_homepage(agent_id).map(|url| {
                let docs_id = format!("admin-agent-docs-{agent_id}");
                let sel = docs_id.clone();
                layout::secondary(
                    gpui::ElementId::Name(docs_id.into()),
                    text::AGENT_DOCS.get(),
                )
                .xsmall()
                .icon(gpui_component::IconName::ExternalLink)
                .debug_selector(move || sel.clone())
                .on_click(move |_, _, cx| cx.open_url(url))
            });
            let remove_button = (!is_builtin).then(|| {
                let remove_id = format!("admin-agent-remove-{agent_id}");
                let sel = remove_id.clone();
                let rm_id = agent_id_owned.clone();
                let rm_name = display_name.clone();
                layout::secondary(
                    gpui::ElementId::Name(remove_id.into()),
                    text::AGENT_REMOVE.get(),
                )
                .xsmall()
                .debug_selector(move || sel.clone())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.remove_agent_profile(rm_id.clone(), rm_name.clone(), cx);
                }))
            });
            let base_prof = builtin_prof.or(preset_prof);
            let default_cmd = base_prof
                .and_then(krill_proto::agent::Profile::program)
                .unwrap_or(cmd_name)
                .to_owned();
            let default_args = base_prof
                .map(|p| p.launch.get(1..).unwrap_or_default().join(" "))
                .unwrap_or_default();
            let default_env = base_prof
                .map(|p| krill_proto::agent::format_env_lines(&p.env))
                .unwrap_or_default();
            // 입력 상태는 처음 펼칠 때 만든다.
            let edit_state = self
                .agent_edits
                .entry(agent_id_owned.clone())
                .or_insert_with(|| {
                    let cmd = cmd_name.to_owned();
                    let args = eff_prof
                        .map(|p| p.launch.get(1..).unwrap_or_default().join(" "))
                        .unwrap_or_default();
                    let env = eff_prof
                        .map(|p| krill_proto::agent::format_env_lines(&p.env))
                        .unwrap_or_default();
                    AgentEdit {
                        cmd: cx.new(|cx| {
                            gpui_component::input::InputState::new(window, cx).default_value(cmd)
                        }),
                        args: cx.new(|cx| {
                            gpui_component::input::InputState::new(window, cx).default_value(args)
                        }),
                        env: cx.new(|cx| {
                            gpui_component::input::TextareaState::new(window, cx)
                                .auto_grow(2, 6)
                                .default_value(env)
                        }),
                        status: None,
                    }
                });
            let (cmd_input, args_input, env_input) = (
                edit_state.cmd.clone(),
                edit_state.args.clone(),
                edit_state.env.clone(),
            );
            let status = edit_state.status.clone();
            let editor_id = format!("admin-agent-editor-{agent_id}");
            let cmd_id = format!("admin-agent-cmd-{agent_id}");
            let save_id = format!("admin-agent-save-{agent_id}");
            let reset_id = format!("admin-agent-reset-{agent_id}");
            let status_id = format!("admin-agent-status-{agent_id}");
            let save_agent = agent_id_owned.clone();
            let reset_agent = agent_id_owned.clone();
            Some(
                div()
                    .id(gpui::ElementId::Name(editor_id.clone().into()))
                    .debug_selector(move || editor_id.clone())
                    .w_full()
                    .min_w_0()
                    .pl(px(42.))
                    .pr_2p5()
                    .pb_2p5()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .text_size(crate::ui::TEXT_XS)
                    .child(
                        div()
                            .font_family(crate::ui::FONT_MONO)
                            .text_color(p.muted_foreground)
                            .child(summary_text),
                    )
                    .child(
                        layout::controls()
                            .pb_1()
                            .children(body_install)
                            .children(docs_button)
                            .children(hook_button)
                            .children(remove_button),
                    )
                    .child(
                        div()
                            .text_color(p.muted_foreground)
                            .child(text::AGENT_CMD.get()),
                    )
                    .child(
                        div()
                            .id(gpui::ElementId::Name(cmd_id.clone().into()))
                            .debug_selector(move || cmd_id.clone())
                            .child(gpui_component::input::Input::new(&cmd_input).small()),
                    )
                    .child({
                        let args_label = div()
                            .id(gpui::ElementId::Name(
                                format!("admin-agent-args-label-{agent_id}").into(),
                            ))
                            .text_color(p.muted_foreground)
                            .child(text::AGENT_ARGS.get());
                        if self.search_focus.rendered.get() {
                            args_label
                        } else {
                            self.search_focus
                                .anchored(p, text::AGENT_ARGS.get(), args_label)
                        }
                    })
                    .child(gpui_component::input::Input::new(&args_input).small())
                    .child({
                        let env_label = div()
                            .id(gpui::ElementId::Name(
                                format!("admin-agent-env-label-{agent_id}").into(),
                            ))
                            .text_color(p.muted_foreground)
                            .child(text::AGENT_ENV.get());
                        if self.search_focus.rendered.get() {
                            env_label
                        } else {
                            self.search_focus
                                .anchored(p, text::AGENT_ENV.get(), env_label)
                        }
                    })
                    .child(gpui_component::input::Textarea::new(&env_input).small())
                    .when_some(status, |d, (msg, is_err)| {
                        d.child(
                            div()
                                .debug_selector(move || status_id.clone())
                                .text_color(if is_err {
                                    p.destructive
                                } else {
                                    p.muted_foreground
                                })
                                .child(msg),
                        )
                    })
                    .child(
                        layout::controls()
                            .child(
                                layout::primary(
                                    gpui::ElementId::Name(save_id.clone().into()),
                                    text::AGENT_SAVE.get(),
                                )
                                .debug_selector(move || save_id.clone())
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        let Some(edit) = this.agent_edits.get(&save_agent) else {
                                            return;
                                        };
                                        let cmd = edit.cmd.read(cx).value();
                                        let args = edit.args.read(cx).value();
                                        let env = edit.env.read(cx).value();
                                        this.save_agent_edit(
                                            save_agent.clone(),
                                            cmd.to_string(),
                                            args.to_string(),
                                            env.to_string(),
                                            cx,
                                        );
                                    },
                                )),
                            )
                            .child(
                                layout::ghost(
                                    gpui::ElementId::Name(reset_id.clone().into()),
                                    text::AGENT_RESET.get(),
                                )
                                .debug_selector(move || reset_id.clone())
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        let Some(edit) = this.agent_edits.get(&reset_agent) else {
                                            return;
                                        };
                                        let cmd_entity = edit.cmd.clone();
                                        let args_entity = edit.args.clone();
                                        let env_entity = edit.env.clone();
                                        let def_cmd = default_cmd.clone();
                                        let def_args = default_args.clone();
                                        let def_env = default_env.clone();
                                        cmd_entity.update(cx, |s, cx| {
                                            s.set_value(def_cmd.clone(), window, cx);
                                        });
                                        args_entity.update(cx, |s, cx| {
                                            s.set_value(def_args.clone(), window, cx);
                                        });
                                        env_entity.update(cx, |s, cx| {
                                            s.set_value(def_env.clone(), window, cx);
                                        });
                                        this.save_agent_edit(
                                            reset_agent.clone(),
                                            def_cmd,
                                            def_args,
                                            def_env,
                                            cx,
                                        );
                                    },
                                )),
                            ),
                    ),
            )
        } else {
            None
        };

        let is_default = default_agent == agent_id;
        let radio_id = format!("admin-default-agent-{agent_id}");
        let default_badge_id = format!("admin-default-agent-check-{agent_id}");
        let set_default_label: SharedString = text::AGENT_SET_DEFAULT
            .format(&[("name", &display_name)])
            .into();
        let radio_tip = set_default_label.clone();
        let radio_tip_id = radio_id.clone();
        let toggle_id = format!("admin-agent-toggle-{agent_id}");
        let header_id = format!("admin-agent-header-{agent_id}");
        let card_id = format!("admin-agent-card-{agent_id}");
        let default_target = agent_id_owned.clone();
        let toggle_header_target = agent_id_owned.clone();
        let toggle_btn_target = agent_id_owned.clone();
        div()
            .id(gpui::ElementId::Name(card_id.clone().into()))
            .debug_selector(move || card_id.clone())
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .min_h(px(34.))
                    .px_2p5()
                    .py(px(3.))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .hover(|d| d.bg(p.accent.opacity(0.4)))
                    .child(
                        div()
                            .id(gpui::ElementId::Name(radio_id.clone().into()))
                            .debug_selector(move || radio_id.clone())
                            .role(gpui::Role::RadioButton)
                            .aria_label(set_default_label)
                            .aria_toggled(if is_default {
                                gpui::Toggled::True
                            } else {
                                gpui::Toggled::False
                            })
                            .tab_index(0)
                            .flex_none()
                            .size(px(24.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .cursor_pointer()
                            .hover(|d| d.bg(p.accent))
                            .focus_visible(|d| d.bg(p.accent))
                            .tooltip(move |window, cx| {
                                crate::ui::tooltip_view(
                                    radio_tip_id.clone(),
                                    radio_tip.clone(),
                                    window,
                                    cx,
                                )
                            })
                            .on_click(move |_, _, cx| {
                                let next = default_target.clone();
                                edit(cx, move |s| next.clone_into(&mut s.default_agent));
                            })
                            .child(
                                div()
                                    .size(px(16.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_full()
                                    .border_1()
                                    .border_color(if is_default { p.ring } else { p.input })
                                    .when(is_default, |d| {
                                        d.child(div().size(px(8.)).rounded_full().bg(p.ring))
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .id(gpui::ElementId::Name(header_id.clone().into()))
                            .debug_selector(move || header_id.clone())
                            .flex_1()
                            .min_w_0()
                            .min_w(px(180.))
                            .flex()
                            .items_center()
                            .gap_2()
                            .overflow_hidden()
                            .when(!is_installed, |d| d.opacity(0.75))
                            .when(loaded, |d| {
                                let id = toggle_header_target.clone();
                                d.cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.toggle_agent_row(&id, cx);
                                    }))
                            })
                            .child(
                                div()
                                    .flex_none()
                                    .size(px(20.))
                                    .rounded(crate::ui::RADIUS_SM)
                                    .bg(p.muted)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(crate::ui::icons::agent_brand_icon(
                                        agent_id,
                                        crate::ui::ICON_MD,
                                        p.foreground,
                                    )),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_shrink_1()
                                    .truncate()
                                    .text_size(crate::ui::TEXT_SM)
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .child(display_name),
                            )
                            .when(is_default, |d| {
                                d.child(
                                    crate::ui::badge(
                                        p,
                                        crate::ui::BadgeTone::Accent,
                                        text::AGENT_DEFAULT_BADGE.get(),
                                    )
                                    .id(gpui::ElementId::Name(default_badge_id.clone().into()))
                                    .debug_selector(move || default_badge_id.clone()),
                                )
                            })
                            .child(
                                crate::ui::badge(p, badge_tone, badge_text)
                                    .id(gpui::ElementId::Name(badge_id.clone().into()))
                                    .debug_selector(move || badge_id.clone()),
                            )
                            .child(
                                div()
                                    .id(gpui::ElementId::Name(summary_id.clone().into()))
                                    .debug_selector(move || summary_id.clone())
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(crate::ui::FONT_MONO)
                                    .text_size(crate::ui::TEXT_XS)
                                    .text_color(p.muted_foreground)
                                    .when(loaded, |d| d.child(launch_summary)),
                            ),
                    )
                    .children(row_install)
                    .child(
                        Button::new(gpui::ElementId::Name(toggle_id.clone().into()))
                            .xsmall()
                            .ghost()
                            .icon(if is_open {
                                gpui_component::IconName::ChevronDown
                            } else {
                                gpui_component::IconName::ChevronRight
                            })
                            .accessibility_label(if is_open {
                                text::AGENT_COLLAPSE.get()
                            } else {
                                text::AGENT_EXPAND.get()
                            })
                            .disabled(!loaded)
                            .debug_selector(move || toggle_id.clone())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_agent_row(&toggle_btn_target, cx);
                            })),
                    ),
            )
            .children(body)
    }

    #[inline(never)]
    fn render_add_providers_section(
        &mut self,
        loaded: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        struct PresetCandidate<'a> {
            id: &'static str,
            name: &'a str,
            program: &'a str,
            detected: bool,
        }

        let p = crate::ui::palette(cx);
        let search_input = self
            .agent_preset_search
            .get_or_insert_with(|| {
                let inp = cx.new(|cx| {
                    gpui_component::input::InputState::new(window, cx)
                        .placeholder(text::AGENTS_SEARCH_PLACEHOLDER.get())
                });
                let sub = cx.subscribe(
                    &inp,
                    |_, _, event: &gpui_component::input::InputEvent, cx| {
                        if matches!(event, gpui_component::input::InputEvent::Change) {
                            cx.notify();
                        }
                    },
                );
                (inp, sub)
            })
            .0
            .clone();
        let query = search_input.read(cx).value().trim().to_ascii_lowercase();
        let effective = self
            .agents_parsed
            .as_deref()
            .unwrap_or_else(|| builtin_agents());
        let presets = krill_proto::agent::preset_profiles();

        let mut unadded = Vec::new();
        for &id in krill_proto::agent::PRESET_ORDER {
            if effective.profiles.contains_key(id) {
                continue;
            }
            let Some(profile) = presets.get(id) else {
                continue;
            };
            let program = profile.program().unwrap_or(id);
            let detected = crate::accounts::installed::agent_detected(cx, id, Some(program));
            unadded.push(PresetCandidate {
                id,
                name: profile.name.as_str(),
                program,
                detected,
            });
        }
        let all_added = unadded.is_empty();
        let mut matching: Vec<PresetCandidate<'_>> = unadded
            .into_iter()
            .filter(|item| {
                query.is_empty()
                    || item.id.contains(&query)
                    || item.name.to_ascii_lowercase().contains(&query)
                    || item.program.to_ascii_lowercase().contains(&query)
            })
            .collect();
        matching.sort_by_key(|item| !item.detected);

        let total_matches = matching.len();
        let truncated = query.is_empty() && !self.agent_presets_show_all && total_matches > 8;
        let visible = if truncated {
            &matching[..8]
        } else {
            &matching[..]
        };

        let preset_list = if all_added {
            div()
                .text_size(crate::ui::TEXT_XS)
                .text_color(p.muted_foreground)
                .child(text::AGENTS_ALL_ADDED.get())
                .into_any_element()
        } else if visible.is_empty() {
            div()
                .text_size(crate::ui::TEXT_XS)
                .text_color(p.muted_foreground)
                .child(text::AGENTS_SEARCH_EMPTY.get())
                .into_any_element()
        } else {
            crate::ui::group(
                p,
                visible.iter().map(|item| {
                    Self::render_preset_add_row(
                        item.id,
                        item.name,
                        item.program,
                        item.detected,
                        loaded,
                        cx,
                    )
                }),
            )
            .into_any_element()
        };

        let toggle_all_btn = (query.is_empty() && total_matches > 8).then(|| {
            let label: SharedString = if self.agent_presets_show_all {
                text::AGENTS_SHOW_LESS.get().into()
            } else {
                text::AGENTS_SHOW_ALL
                    .format(&[("count", &total_matches.to_string())])
                    .into()
            };
            layout::ghost("admin-agents-presets-toggle-all", label)
                .xsmall()
                .debug_selector(|| "admin-agents-presets-toggle-all".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.agent_presets_show_all = !this.agent_presets_show_all;
                    cx.notify();
                }))
        });

        let custom_toggle_btn =
            layout::secondary("admin-agents-custom-toggle", text::AGENTS_CUSTOM_BTN.get())
                .xsmall()
                .debug_selector(|| "admin-agents-custom-toggle".into())
                .on_click(cx.listener(|this, _, window, cx| {
                    if this.custom_agent_form.is_some() {
                        this.custom_agent_form = None;
                    } else {
                        this.custom_agent_form = Some(CustomAgentForm {
                            id: cx.new(|cx| {
                                gpui_component::input::InputState::new(window, cx)
                                    .placeholder(text::AGENTS_CUSTOM_ID_PLACEHOLDER.get())
                            }),
                            name: cx.new(|cx| {
                                gpui_component::input::InputState::new(window, cx)
                                    .placeholder(text::AGENTS_CUSTOM_NAME_PLACEHOLDER.get())
                            }),
                            command: cx.new(|cx| {
                                gpui_component::input::InputState::new(window, cx)
                                    .placeholder(text::AGENTS_CUSTOM_CMD_PLACEHOLDER.get())
                            }),
                            env: cx.new(|cx| {
                                gpui_component::input::TextareaState::new(window, cx)
                                    .auto_grow(2, 5)
                            }),
                            status: None,
                        });
                    }
                    cx.notify();
                }));

        let custom_form = {
            if let Some(form) = &self.custom_agent_form {
                let (id, name, command) =
                    (form.id.clone(), form.name.clone(), form.command.clone());
                crate::i18n::sync_input_placeholder(
                    &id,
                    text::AGENTS_CUSTOM_ID_PLACEHOLDER.get(),
                    window,
                    cx,
                );
                crate::i18n::sync_input_placeholder(
                    &name,
                    text::AGENTS_CUSTOM_NAME_PLACEHOLDER.get(),
                    window,
                    cx,
                );
                crate::i18n::sync_input_placeholder(
                    &command,
                    text::AGENTS_CUSTOM_CMD_PLACEHOLDER.get(),
                    window,
                    cx,
                );
            }
            crate::i18n::sync_input_placeholder(
                &search_input,
                text::AGENTS_SEARCH_PLACEHOLDER.get(),
                window,
                cx,
            );
            self.render_custom_agent_form(cx)
        };

        self.search_focus.anchored(
            p,
            text::AGENTS_ADD_SECTION_TITLE.get(),
            crate::ui::card(p)
                .id("admin-agents-add-card")
                .debug_selector(|| "admin-agents-add-card".into())
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_2p5()
                .child(self.search_focus.label(
                    p,
                    text::AGENTS_ADD_SECTION_TITLE.get(),
                    Some(text::AGENTS_ADD_SECTION_DESC.get()),
                ))
                .child(
                    div()
                        .id("admin-agents-preset-search")
                        .debug_selector(|| "admin-agents-preset-search".into())
                        .w_full()
                        .min_w_0()
                        .child(gpui_component::input::Input::new(&search_input).small()),
                )
                .child(preset_list)
                .child(
                    layout::controls()
                        .children(toggle_all_btn)
                        .child(custom_toggle_btn),
                )
                .children(custom_form),
        )
    }

    fn render_preset_add_row(
        id: &'static str,
        name: &str,
        program: &str,
        detected: bool,
        loaded: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let p = crate::ui::palette(cx);
        let row_id = format!("admin-preset-row-{id}");
        let row_sel = row_id.clone();
        let add_id = format!("admin-preset-add-{id}");
        let add_sel = add_id.clone();
        let detected_id = format!("admin-preset-detected-{id}");
        let detected_sel = detected_id.clone();
        let docs_button = krill_proto::agent::agent_homepage(id).map(|url| {
            let docs_id = format!("admin-preset-docs-{id}");
            let docs_sel = docs_id.clone();
            layout::ghost(
                gpui::ElementId::Name(docs_id.into()),
                text::AGENT_DOCS.get(),
            )
            .xsmall()
            .icon(gpui_component::IconName::ExternalLink)
            .debug_selector(move || docs_sel.clone())
            .on_click(move |_, _, cx| cx.open_url(url))
        });
        let add_agent = id.to_owned();
        let add_name = name.to_owned();
        crate::ui::group_row()
            .id(gpui::ElementId::Name(row_id.into()))
            .debug_selector(move || row_sel.clone())
            .min_h(px(34.))
            .px_2p5()
            .py(px(3.))
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .overflow_hidden()
                    .child(
                        div()
                            .flex_none()
                            .size(px(20.))
                            .rounded(crate::ui::RADIUS_SM)
                            .bg(p.muted)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(crate::ui::icons::agent_brand_icon(
                                id,
                                crate::ui::ICON_MD,
                                p.foreground,
                            )),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_shrink_1()
                            .truncate()
                            .text_size(crate::ui::TEXT_SM)
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(name.to_owned()),
                    )
                    .when(detected, |d| {
                        d.child(
                            crate::ui::badge(
                                p,
                                crate::ui::BadgeTone::Success,
                                text::AGENTS_DETECTED_BADGE.get(),
                            )
                            .id(gpui::ElementId::Name(detected_id.into()))
                            .debug_selector(move || detected_sel.clone()),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(crate::ui::FONT_MONO)
                            .text_size(crate::ui::TEXT_XS)
                            .text_color(p.muted_foreground)
                            .child(program.to_owned()),
                    ),
            )
            .child(
                layout::controls().children(docs_button).child(
                    layout::secondary(
                        gpui::ElementId::Name(add_id.into()),
                        text::AGENTS_ADD_BTN.get(),
                    )
                    .xsmall()
                    .disabled(!loaded)
                    .debug_selector(move || add_sel.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.add_preset_agent(add_agent.clone(), add_name.clone(), cx);
                    })),
                ),
            )
    }

    fn render_custom_agent_form(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        let form = self.custom_agent_form.as_ref()?;
        let p = crate::ui::palette(cx);
        let id_input = form.id.clone();
        let name_input = form.name.clone();
        let cmd_input = form.command.clone();
        let env_input = form.env.clone();
        let status = form.status.clone();
        Some(
            crate::ui::card(p)
                .id("admin-agents-custom-form")
                .debug_selector(|| "admin-agents-custom-form".into())
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_size(crate::ui::TEXT_SM)
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child(text::AGENTS_CUSTOM_TITLE.get()),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(crate::ui::field_label(
                            text::AGENTS_CUSTOM_ID_LABEL.get(),
                            None,
                            p,
                        ))
                        .child(
                            div()
                                .id("admin-custom-agent-id")
                                .debug_selector(|| "admin-custom-agent-id".into())
                                .child(gpui_component::input::Input::new(&id_input).small()),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(crate::ui::field_label(
                            text::AGENTS_CUSTOM_NAME_LABEL.get(),
                            Some(crate::i18n::catalog::worktree::OPTIONAL.get()),
                            p,
                        ))
                        .child(
                            div()
                                .id("admin-custom-agent-name")
                                .debug_selector(|| "admin-custom-agent-name".into())
                                .child(gpui_component::input::Input::new(&name_input).small()),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(crate::ui::field_label(text::AGENT_CMD.get(), None, p))
                        .child(
                            div()
                                .id("admin-custom-agent-cmd")
                                .debug_selector(|| "admin-custom-agent-cmd".into())
                                .child(gpui_component::input::Input::new(&cmd_input).small()),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(crate::ui::field_label(
                            text::AGENT_ENV.get(),
                            Some(crate::i18n::catalog::worktree::OPTIONAL.get()),
                            p,
                        ))
                        .child(
                            div()
                                .id("admin-custom-agent-env")
                                .debug_selector(|| "admin-custom-agent-env".into())
                                .child(gpui_component::input::Textarea::new(&env_input).small()),
                        ),
                )
                .when_some(status, |d, msg| {
                    d.child(
                        div()
                            .debug_selector(|| "admin-custom-agent-status".into())
                            .text_size(crate::ui::TEXT_XS)
                            .text_color(p.destructive)
                            .child(msg),
                    )
                })
                .child(
                    layout::controls()
                        .child(
                            layout::primary(
                                "admin-custom-agent-submit",
                                text::AGENTS_ADD_BTN.get(),
                            )
                            .debug_selector(|| "admin-custom-agent-submit".into())
                            .on_click(cx.listener(|this, _, _, cx| {
                                let Some(form) = &this.custom_agent_form else {
                                    return;
                                };
                                let raw_id = form.id.read(cx).value().to_string();
                                let name = form.name.read(cx).value().to_string();
                                let command = form.command.read(cx).value().to_string();
                                let env = form.env.read(cx).value().to_string();
                                this.submit_custom_agent(raw_id, name, command, env, cx);
                            })),
                        )
                        .child(
                            layout::ghost("admin-custom-agent-cancel", text::SSH_EDIT_CANCEL.get())
                                .debug_selector(|| "admin-custom-agent-cancel".into())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.custom_agent_form = None;
                                    cx.notify();
                                })),
                        ),
                ),
        )
    }

    fn ensure_workflow_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.workflow_form {
            let (worktree_location, repo_path, symlink_path, setup_script, archive_script) = (
                form.worktree_location.clone(),
                form.repo_path.clone(),
                form.symlink_path.clone(),
                form.setup_script.clone(),
                form.archive_script.clone(),
            );
            if let Some(pending) = form.pending_repo_path.take()
                && repo_path.read(cx).value().as_str() != pending
            {
                repo_path.update(cx, |inp, cx| inp.set_value(pending, window, cx));
            }
            crate::i18n::sync_input_placeholder(
                &worktree_location,
                text::WORKTREE_LOCATION_PLACEHOLDER.get(),
                window,
                cx,
            );
            crate::i18n::sync_input_placeholder(
                &repo_path,
                text::HOOKS_REPO_PLACEHOLDER.get(),
                window,
                cx,
            );
            crate::i18n::sync_input_placeholder(
                &symlink_path,
                text::SYMLINKS_PLACEHOLDER.get(),
                window,
                cx,
            );
            crate::i18n::sync_input_placeholder(
                &setup_script,
                text::HOOKS_SETUP_PLACEHOLDER.get(),
                window,
                cx,
            );
            crate::i18n::sync_input_placeholder(
                &archive_script,
                text::HOOKS_ARCHIVE_PLACEHOLDER.get(),
                window,
                cx,
            );
            self.sync_workflow_repo_hooks(window, cx);
            return;
        }
        self.refresh_service_cache(cx);
        let store = self.services.worktrees.clone();
        let default_repo = std::env::var("PWD")
            .ok()
            .filter(|pwd| Path::new(pwd).is_absolute() && Path::new(pwd).parent().is_some())
            .or_else(|| Self::workflow_repo_candidates(&store).into_iter().next())
            .unwrap_or_default();
        let loaded_repo = Self::normalize_repo_key(&default_repo);
        let default_setup = self
            .services
            .setup_script_for(&default_repo)
            .unwrap_or_default();
        let default_archive = self
            .services
            .archive_script_for(&default_repo)
            .unwrap_or_default();
        let loaded_setup = default_setup.clone();
        let loaded_archive = default_archive.clone();
        let loaded_location = self
            .services
            .script_for(&self.services.worktree_locations, &default_repo)
            .unwrap_or_default();
        let worktree_location = cx.new(|cx| {
            let mut input = gpui_component::input::InputState::new(window, cx)
                .placeholder(text::WORKTREE_LOCATION_PLACEHOLDER.get());
            input.set_value(loaded_location.clone(), window, cx);
            input
        });
        let repo_path = cx.new(|cx| {
            let mut input = gpui_component::input::InputState::new(window, cx)
                .placeholder(text::HOOKS_REPO_PLACEHOLDER.get());
            if !default_repo.is_empty() {
                input.set_value(default_repo, window, cx);
            }
            input
        });
        let symlink_path = cx.new(|cx| {
            gpui_component::input::InputState::new(window, cx)
                .placeholder(text::SYMLINKS_PLACEHOLDER.get())
        });
        let setup_script = cx.new(|cx| {
            let mut input = gpui_component::input::InputState::new(window, cx)
                .placeholder(text::HOOKS_SETUP_PLACEHOLDER.get());
            if !default_setup.is_empty() {
                input.set_value(default_setup, window, cx);
            }
            input
        });
        let archive_script = cx.new(|cx| {
            let mut input = gpui_component::input::InputState::new(window, cx)
                .placeholder(text::HOOKS_ARCHIVE_PLACEHOLDER.get());
            if !default_archive.is_empty() {
                input.set_value(default_archive, window, cx);
            }
            input
        });
        let repo_obs = cx.observe_in(&repo_path, window, |this, _, window, cx| {
            this.sync_workflow_repo_hooks(window, cx);
        });
        let repo_sub = cx.subscribe_in(
            &repo_path,
            window,
            |this, _, _: &gpui_component::input::InputEvent, window, cx| {
                this.sync_workflow_repo_hooks(window, cx);
            },
        );
        // Input observers notify only; saved disk baselines must never advance with an unsent edit.
        let setup_obs = cx.observe(&setup_script, |_, _, cx| cx.notify());
        let archive_obs = cx.observe(&archive_script, |_, _, cx| cx.notify());
        let location_obs = cx.observe(&worktree_location, |_, _, cx| cx.notify());
        self.workflow_form = Some(WorkflowRepoForm {
            repo_path,
            symlink_path,
            setup_script,
            archive_script,
            pending_repo_path: None,
            loaded_repo,
            loaded_setup,
            loaded_archive,
            worktree_location,
            loaded_location,
            location_status: None,
            symlink_status: None,
            refresh_hooks: false,
            status: None,
            _subs: vec![repo_obs, repo_sub, setup_obs, archive_obs, location_obs],
        });
    }

    fn sync_workflow_repo_hooks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.workflow_form else {
            return;
        };
        let raw_repo = form.repo_path.read(cx).value().to_string();
        let next_repo = Self::normalize_repo_key(&raw_repo);
        if next_repo
            .as_ref()
            .is_some_and(|repo| !self.services.aliases.contains_key(repo))
            && state_dir(cx).is_some()
        {
            self.refresh_service_cache(cx);
            return;
        }
        let navigating = next_repo != form.loaded_repo;
        if !navigating && !form.refresh_hooks {
            return;
        }
        let prev_setup = form.loaded_setup.clone();
        let prev_archive = form.loaded_archive.clone();
        let cur_location = form.worktree_location.read(cx).value().to_string();
        let location_input = form.worktree_location.clone();
        let refresh_location = navigating || cur_location == form.loaded_location;
        let cur_setup = form.setup_script.read(cx).value().to_string();
        let cur_archive = form.archive_script.read(cx).value().to_string();
        let setup_inp = form.setup_script.clone();
        let archive_inp = form.archive_script.clone();
        let symlink_inp = form.symlink_path.clone();

        self.refresh_service_cache(cx);
        let repo_setup = next_repo
            .as_deref()
            .and_then(|key| self.services.setup_script_for(key))
            .unwrap_or_default();
        let repo_archive = next_repo
            .as_deref()
            .and_then(|key| self.services.archive_script_for(key))
            .unwrap_or_default();

        let repo_location = next_repo
            .as_deref()
            .and_then(|key| {
                self.services
                    .script_for(&self.services.worktree_locations, key)
            })
            .unwrap_or_default();
        let target_location = if refresh_location {
            repo_location.clone()
        } else {
            cur_location.clone()
        };

        let target_setup = if cur_setup == prev_setup {
            repo_setup.clone()
        } else {
            cur_setup.clone()
        };
        let target_archive = if cur_archive == prev_archive {
            repo_archive.clone()
        } else {
            cur_archive.clone()
        };

        if let Some(form) = &mut self.workflow_form {
            if navigating {
                form.pending_repo_path = None;
                form.status = None;
            }
            form.loaded_repo = next_repo;
            form.loaded_setup = repo_setup;
            form.loaded_archive = repo_archive;
            form.loaded_location = repo_location;
            if navigating {
                form.location_status = None;
                form.symlink_status = None;
            }
            form.refresh_hooks = false;
        }
        if cur_location != target_location {
            location_input.update(cx, |inp, cx| inp.set_value(target_location, window, cx));
        }
        if cur_setup != target_setup {
            setup_inp.update(cx, |inp, cx| inp.set_value(target_setup, window, cx));
        }
        if cur_archive != target_archive {
            archive_inp.update(cx, |inp, cx| inp.set_value(target_archive, window, cx));
        }
        if navigating && !symlink_inp.read(cx).value().is_empty() {
            symlink_inp.update(cx, |inp, cx| inp.set_value("", window, cx));
        }
        cx.notify();
    }

    /// 지정한 저장소 경로의 setup/archive 훅 설정을 워크플로 입력 폼에 불러온다.
    pub fn load_repo_hooks_for(
        &mut self,
        repo_raw: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_workflow_form(window, cx);
        let Some(form) = &self.workflow_form else {
            return;
        };
        let repo_inp = form.repo_path.clone();
        let setup_inp = form.setup_script.clone();
        let archive_inp = form.archive_script.clone();
        let symlink_inp = form.symlink_path.clone();
        let location_input = form.worktree_location.clone();
        let next_repo = Self::normalize_repo_key(repo_raw);
        self.refresh_service_cache(cx);
        let repo_setup = next_repo
            .as_deref()
            .and_then(|key| self.services.setup_script_for(key))
            .unwrap_or_default();
        let repo_archive = next_repo
            .as_deref()
            .and_then(|key| self.services.archive_script_for(key))
            .unwrap_or_default();
        let repo_location = next_repo
            .as_deref()
            .and_then(|key| {
                self.services
                    .script_for(&self.services.worktree_locations, key)
            })
            .unwrap_or_default();
        let resolved = next_repo
            .as_ref()
            .is_none_or(|repo| self.services.aliases.contains_key(repo));
        if let Some(form) = &mut self.workflow_form {
            form.pending_repo_path = None;
            form.loaded_repo = if resolved { next_repo } else { None };
            form.loaded_setup.clone_from(&repo_setup);
            form.loaded_archive.clone_from(&repo_archive);
            form.refresh_hooks = !resolved;
            form.status = None;
            form.loaded_location.clone_from(&repo_location);
            form.location_status = None;
            form.symlink_status = None;
        }
        if repo_inp.read(cx).value().as_str() != repo_raw {
            repo_inp.update(cx, |inp, cx| inp.set_value(repo_raw.to_owned(), window, cx));
        }
        location_input.update(cx, |inp, cx| inp.set_value(repo_location, window, cx));
        setup_inp.update(cx, |inp, cx| inp.set_value(repo_setup, window, cx));
        archive_inp.update(cx, |inp, cx| inp.set_value(repo_archive, window, cx));
        if !symlink_inp.read(cx).value().is_empty() {
            symlink_inp.update(cx, |inp, cx| inp.set_value("", window, cx));
        }
        self.refresh_service_cache(cx);
        cx.notify();
    }

    /// 프로젝트 페이지의 프로젝트 선택 후보. 심볼릭 링크·훅·코멘트·워크트리 부모에 등록된 저장소 중
    /// 실제 절대 경로만 남긴다(`내 드라이브::workspace:…` 같은 내부 키는 프로젝트가 아니다).
    fn workflow_repo_candidates(
        store: &krill_proto::orchestration::WorktreeStore,
    ) -> std::collections::BTreeSet<String> {
        store
            .symlinks
            .keys()
            .chain(store.setup_scripts.keys())
            .chain(store.archive_scripts.keys())
            .chain(store.comments.keys())
            .chain(store.parents.values())
            .map(|r| krill_proto::orchestration::clean_workspace_path_str(r))
            .filter(|r| Path::new(r).is_absolute() && !r.contains("::workspace:"))
            .collect()
    }

    fn workflow_hooks_ready(&self, cx: &App) -> bool {
        self.workflow_form.as_ref().is_some_and(|form| {
            let repo = form.repo_path.read(cx).value();
            let repo = repo.trim();
            !repo.is_empty()
                && self.services.aliases.contains_key(repo)
                && form.loaded_repo.as_deref() == Some(repo)
        })
    }

    fn save_workflow_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_workflow_repo_hooks(window, cx);
        if !self.workflow_hooks_ready(cx) {
            return;
        }
        let Some(form) = &mut self.workflow_form else {
            return;
        };
        form.status = None;
        form.location_status = None;
        let repo = form.repo_path.read(cx).value().to_string();
        let setup = form.setup_script.read(cx).value().to_string();
        let archive = form.archive_script.read(cx).value().to_string();
        let location = form.worktree_location.read(cx).value().to_string();
        let location_changed = location.trim() != form.loaded_location.trim();
        let hooks_changed = setup.trim() != form.loaded_setup.trim()
            || archive.trim() != form.loaded_archive.trim();
        if location_changed {
            self.save_worktree_location(location, cx);
        }
        if hooks_changed || !location_changed {
            self.save_repo_hooks_for(&repo, Some(&setup), Some(&archive), cx)
                .ok();
        }
    }

    /// 저장 버튼 옆에 보일 바뀐 항목 수. 저장 값은 앞뒤 공백을 지우므로 같은 기준으로 잰다.
    fn workflow_dirty_count(&self, cx: &App) -> usize {
        self.workflow_form.as_ref().map_or(0, |form| {
            [
                (&form.setup_script, &form.loaded_setup),
                (&form.archive_script, &form.loaded_archive),
                (&form.worktree_location, &form.loaded_location),
            ]
            .into_iter()
            .filter(|(input, loaded)| input.read(cx).value().trim() != loaded.trim())
            .count()
        })
    }

    fn normalize_repo_key(raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        Some(trimmed.to_owned())
    }

    pub fn add_worktree_symlink_for(
        &mut self,
        repo_raw: &str,
        rel_path: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let Some(dir) = state_dir(cx) else {
            return self.fail_symlink_form(text::NO_STATE_DIR.get().to_owned(), cx);
        };
        let Some(repo_key) = Self::normalize_repo_key(repo_raw) else {
            return self.fail_symlink_form(text::HOOKS_REPO_PLACEHOLDER.get().to_owned(), cx);
        };
        if let Some(form) = &mut self.workflow_form
            && Self::normalize_repo_key(&form.repo_path.read(cx).value()).as_deref()
                != Some(repo_key.as_str())
        {
            form.pending_repo_path = Some(repo_key.clone());
        }
        let rel_path = match krill_proto::orchestration::validate_symlink_path(rel_path) {
            Ok(rel_path) => rel_path,
            Err(error) => {
                let msg = text::SYMLINK_PATH_INVALID.format(&[("error", &error.to_string())]);
                return self.fail_symlink_form(msg, cx);
            }
        };
        self.file_job(
            "worktree-edit",
            move || {
                let repo_key = canonical_repo_key(&repo_key);
                krill_proto::orchestration::WorktreeStore::mutate(&dir, |store| {
                    store.add_symlink(&repo_key, &rel_path)
                })
                .map_err(|error| error.to_string())
            },
            |this, result, cx| this.finish_symlink_write(result.map(|_| ()), cx),
            cx,
        );
        Ok(())
    }

    fn fail_symlink_form(&mut self, msg: String, cx: &mut Context<Self>) -> Result<(), String> {
        if let Some(form) = &mut self.workflow_form {
            form.symlink_status = Some((msg.clone().into(), true));
        }
        cx.notify();
        Err(msg)
    }

    pub fn remove_worktree_symlink_for(
        &mut self,
        repo_key: &str,
        rel_path: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(dir) = state_dir(cx) {
            let repo_key = repo_key.to_owned();
            let rel_path = rel_path.to_owned();
            self.file_job(
                "worktree-edit",
                move || {
                    let repo_key = canonical_repo_key(&repo_key);
                    krill_proto::orchestration::WorktreeStore::mutate(&dir, |store| {
                        store.remove_symlink(&repo_key, &rel_path);
                        Ok(())
                    })
                    .map_err(|error| error.to_string())
                },
                SettingsView::finish_symlink_write,
                cx,
            );
        }
    }

    fn finish_symlink_write(&mut self, result: Result<(), String>, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.workflow_form {
            form.symlink_status = Some(match result {
                Ok(()) => (text::HOOKS_SAVED.get().into(), false),
                Err(error) => (error.into(), true),
            });
        }
        self.refresh_service_cache(cx);
        cx.defer(notify_external_change);
    }

    pub fn save_repo_hooks_for(
        &mut self,
        repo_raw: &str,
        setup_cmd: Option<&str>,
        archive_cmd: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let Some(dir) = state_dir(cx) else {
            let msg = text::NO_STATE_DIR.get().to_owned();
            if let Some(form) = &mut self.workflow_form {
                form.status = Some((msg.clone().into(), true));
            }
            cx.notify();
            return Err(msg);
        };
        let Some(repo_key) = Self::normalize_repo_key(repo_raw) else {
            let msg = text::HOOKS_REPO_PLACEHOLDER.get().to_owned();
            if let Some(form) = &mut self.workflow_form {
                form.status = Some((msg.clone().into(), true));
            }
            cx.notify();
            return Err(msg);
        };
        let setup_trimmed = setup_cmd.unwrap_or("").trim().to_owned();
        let archive_trimmed = archive_cmd.unwrap_or("").trim().to_owned();
        let saved_repo = repo_key.clone();
        let saved_setup = setup_trimmed.clone();
        let saved_archive = archive_trimmed.clone();
        self.file_job(
            "worktree-edit",
            move || {
                let repo_key = canonical_repo_key(&repo_key);
                krill_proto::orchestration::WorktreeStore::mutate(&dir, |store| {
                    store.set_setup_script(&repo_key, &setup_trimmed)?;
                    store.set_archive_script(&repo_key, &archive_trimmed)?;
                    Ok(())
                })
                .map_err(|error| error.to_string())
            },
            move |this, result, cx| {
                if let Some(form) = &mut this.workflow_form {
                    // 그사이 다른 저장소로 옮겼으면 그쪽 기준과 입력을 건드리지 않는다.
                    let current = Self::normalize_repo_key(&form.repo_path.read(cx).value());
                    if current.as_deref() == Some(saved_repo.as_str()) {
                        if result.is_ok() {
                            form.loaded_setup = saved_setup;
                            form.loaded_archive = saved_archive;
                        }
                        form.status = Some(match result {
                            Ok(()) => (text::HOOKS_SAVED.get().into(), false),
                            Err(error) => (error.into(), true),
                        });
                    }
                }
                this.refresh_service_cache(cx);
                cx.defer(notify_external_change);
            },
            cx,
        );
        Ok(())
    }

    /// 빠른 명령 입력칸. 프로젝트 폼과 파일 읽기 없이 이 페이지만 쓴다.
    fn ensure_quick_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(form) = &self.quick_form {
            let (name, command) = (form.name.clone(), form.command.clone());
            crate::i18n::sync_input_placeholder(&name, text::QC_NAME_PLACEHOLDER.get(), window, cx);
            crate::i18n::sync_input_placeholder(
                &command,
                text::QC_TEXT_PLACEHOLDER.get(),
                window,
                cx,
            );
            return;
        }
        let name = cx.new(|cx| {
            gpui_component::input::InputState::new(window, cx)
                .placeholder(text::QC_NAME_PLACEHOLDER.get())
        });
        let command = cx.new(|cx| {
            gpui_component::input::InputState::new(window, cx)
                .placeholder(text::QC_TEXT_PLACEHOLDER.get())
        });
        let subs = [&name, &command].map(|input| {
            cx.subscribe_in(
                input,
                window,
                |this, input, event: &gpui_component::input::InputEvent, window, cx| {
                    if matches!(
                        event,
                        gpui_component::input::InputEvent::PressEnter {
                            secondary: false,
                            shift: false,
                        }
                    ) && !crate::jump::entity_input_is_composing(input, window, cx)
                    {
                        this.submit_quick_command(window, cx);
                    }
                },
            )
        });
        self.quick_form = Some(QuickCommandForm {
            name,
            command,
            editing: None,
            _subs: subs,
        });
    }

    fn clear_quick_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.quick_form else {
            return;
        };
        form.editing = None;
        let (name, command) = (form.name.clone(), form.command.clone());
        name.update(cx, |input, cx| input.set_value("", window, cx));
        command.update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    /// 빈 칸이 있으면 저장하지 않고 입력 상태를 그대로 둔다.
    pub fn submit_quick_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.quick_form else {
            return;
        };
        let name = form.name.read(cx).value().trim().to_owned();
        let command = form.command.read(cx).value().trim().to_owned();
        if name.is_empty() || command.is_empty() {
            return;
        }
        let editing = form.editing.clone();
        edit(cx, move |s| {
            let entry = crate::commands::QuickCommand {
                name: name.clone(),
                text: command.clone(),
            };
            // 편집 중 파일에서 사라진 행이면 입력을 잃지 않게 새 행으로 남긴다.
            match editing
                .as_ref()
                .and_then(|old| old.position(&s.quick_commands))
            {
                Some(idx) => s.quick_commands[idx] = entry,
                None => s.quick_commands.push(entry),
            }
        });
        self.clear_quick_inputs(window, cx);
    }

    /// 행의 값을 그 자리 입력칸으로 옮긴다. `focus_command`면 명령 칸에 포커스를 둔다.
    fn edit_quick_command(
        &mut self,
        row: QuickRowRef,
        focus_command: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(form) = &mut self.quick_form else {
            return;
        };
        let (name, command) = (form.name.clone(), form.command.clone());
        name.update(cx, |input, cx| {
            input.set_value(row.cmd.name.clone(), window, cx);
        });
        command.update(cx, |input, cx| {
            input.set_value(row.cmd.text.clone(), window, cx);
        });
        form.editing = Some(row);
        let target = if focus_command { command } else { name };
        target.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// 편집이나 입력 중이었으면 비우고 `true`를 돌려준다.
    fn cancel_quick_command_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let active = self.quick_form.as_ref().is_some_and(|form| {
            form.editing.is_some()
                || !form.name.read(cx).value().is_empty()
                || !form.command.read(cx).value().is_empty()
        });
        if active {
            self.clear_quick_inputs(window, cx);
        }
        active
    }

    fn quick_input_focused(&self, window: &Window, cx: &App) -> bool {
        use gpui::Focusable as _;
        self.quick_form.as_ref().is_some_and(|form| {
            [&form.name, &form.command]
                .into_iter()
                .any(|input| input.read(cx).focus_handle(cx).is_focused(window))
        })
    }

    /// 입력칸 한 줄. 편집 중이 아니면 표 맨 위의 추가 행, 편집 중이면 그 행 자리에 그린다.
    fn render_quick_form_row(&self, is_editing: bool, cx: &mut Context<Self>) -> Option<gpui::Div> {
        use gpui_component::Sizable as _;
        let p = crate::ui::palette(cx);
        let form = self.quick_form.as_ref()?;
        Some(
            div()
                .w_full()
                .min_w_0()
                .px_3()
                .py_2()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .bg(p.accent.opacity(0.4))
                .child(
                    div()
                        .id("admin-qc-name-input")
                        .debug_selector(|| "admin-qc-name-input".into())
                        .w(px(130.))
                        .max_w_full()
                        .flex_none()
                        .child(gpui_component::input::Input::new(&form.name).small()),
                )
                .child(
                    div()
                        .id("admin-qc-text-input")
                        .debug_selector(|| "admin-qc-text-input".into())
                        .flex_1()
                        .min_w(px(120.))
                        .child(gpui_component::input::Input::new(&form.command).small()),
                )
                .child(
                    layout::controls()
                        .when(is_editing, |d| {
                            d.child(
                                layout::ghost("admin-qc-cancel", text::QC_CANCEL.get())
                                    .xsmall()
                                    .debug_selector(|| "admin-qc-cancel".into())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.clear_quick_inputs(window, cx);
                                    })),
                            )
                        })
                        .child(
                            layout::primary(
                                "admin-qc-add",
                                if is_editing {
                                    text::QC_SAVE.get()
                                } else {
                                    text::QC_ADD.get()
                                },
                            )
                            .xsmall()
                            .debug_selector(|| "admin-qc-add".into())
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.submit_quick_command(window, cx);
                                },
                            )),
                        ),
                ),
        )
    }

    /// 빠른 명령 편집 페이지. 메뉴·팔레트에서 바로 온다.
    fn render_quick_commands_page(
        &mut self,
        s: &Settings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        use gpui_component::Sizable as _;
        self.ensure_quick_form(window, cx);
        let p = crate::ui::palette(cx);
        let name_width = px(if SettingsFrame::new(window).narrow {
            86.
        } else {
            130.
        });
        let commands = &s.quick_commands;
        // 파일이 바뀌어 행 번호가 밀려도 편집과 2단계 확인은 값으로 그 행을 따라간다.
        let editing_idx = self
            .quick_form
            .as_ref()
            .and_then(|form| form.editing.as_ref())
            .and_then(|editing| editing.position(commands));
        let mut rows: Vec<gpui::AnyElement> = Vec::with_capacity(commands.len() + 1);
        if editing_idx.is_none() {
            rows.extend(
                self.render_quick_form_row(false, cx)
                    .map(IntoElement::into_any_element),
            );
        }
        if commands.is_empty() {
            rows.push(
                div()
                    .id("admin-qc-empty")
                    .debug_selector(|| "admin-qc-empty".into())
                    .px_3()
                    .py_2()
                    .text_size(crate::ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .child(text::QC_EMPTY.get())
                    .into_any_element(),
            );
        }
        for (idx, cmd) in commands.iter().enumerate() {
            if editing_idx == Some(idx) {
                rows.extend(
                    self.render_quick_form_row(true, cx)
                        .map(IntoElement::into_any_element),
                );
                continue;
            }
            let row_id = format!("admin-qc-row-{idx}");
            let edit_id = format!("admin-qc-edit-{idx}");
            let rm_selector = format!("admin-qc-remove-{idx}");
            let row = QuickRowRef::at(commands, idx);
            let rm_id = format!(
                "admin-qc-remove-{}-{}\0{}",
                row.same_before, cmd.name, cmd.text
            );
            let (name_row, text_row, edit_row, rm_row) =
                (row.clone(), row.clone(), row.clone(), row);
            rows.push(
                div()
                    .id(gpui::ElementId::Name(row_id.clone().into()))
                    .debug_selector(move || row_id.clone())
                    .w_full()
                    .min_w_0()
                    .min_h(px(34.))
                    .pl_3()
                    .pr_1p5()
                    .py(px(3.))
                    .flex()
                    .items_center()
                    .gap_2p5()
                    .text_size(crate::ui::TEXT_SM)
                    .hover(|d| d.bg(p.accent.opacity(0.4)))
                    .child(
                        div()
                            .id(("admin-qc-name", idx))
                            .flex_none()
                            .w(name_width)
                            .truncate()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .cursor_text()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.edit_quick_command(name_row.clone(), false, window, cx);
                            }))
                            .child(cmd.name.clone()),
                    )
                    .child(
                        div()
                            .id(("admin-qc-text", idx))
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(crate::ui::FONT_MONO)
                            .text_color(p.muted_foreground)
                            .cursor_text()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.edit_quick_command(text_row.clone(), true, window, cx);
                            }))
                            .child(cmd.text.clone()),
                    )
                    .child(
                        layout::controls()
                            .flex_nowrap()
                            .gap_0p5()
                            .child(
                                layout::ghost(
                                    gpui::ElementId::Name(edit_id.clone().into()),
                                    text::QC_EDIT.get(),
                                )
                                .xsmall()
                                .debug_selector(move || edit_id.clone())
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.edit_quick_command(
                                            edit_row.clone(),
                                            false,
                                            window,
                                            cx,
                                        );
                                    },
                                )),
                            )
                            .child(
                                div().debug_selector(move || rm_selector.clone()).child(
                                    self.confirm_button_with(
                                        rm_id.clone(),
                                        text::ACCOUNT_REMOVE.get(),
                                        None,
                                        cx,
                                        move |this, window, cx| {
                                            let removed = rm_row.clone();
                                            let editing = this
                                                .quick_form
                                                .as_mut()
                                                .and_then(|form| form.editing.as_mut());
                                            match editing {
                                                Some(row) if *row == removed => {
                                                    this.clear_quick_inputs(window, cx);
                                                }
                                                // 앞의 같은 값 행이 사라지면 편집 중인 행의 순번도 당긴다.
                                                Some(row)
                                                    if row.cmd == removed.cmd
                                                        && row.same_before
                                                            > removed.same_before =>
                                                {
                                                    row.same_before -= 1;
                                                }
                                                _ => {}
                                            }
                                            edit(cx, move |s| {
                                                if let Some(pos) =
                                                    removed.position(&s.quick_commands)
                                                {
                                                    s.quick_commands.remove(pos);
                                                }
                                            });
                                        },
                                    )
                                    .xsmall()
                                    // 행마다 위험 색이 늘어서지 않게 무장했을 때만 위험 색을 쓴다.
                                    .when(self.armed.as_deref() != Some(rm_id.as_str()), |b| {
                                        b.ghost()
                                    }),
                                ),
                            ),
                    )
                    .into_any_element(),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .text_size(crate::ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .child(div().min_w_0().child(text::QC_DESC.get()))
                    .child(
                        div().flex_none().child(
                            text::QUICK_COMMANDS_COUNT
                                .format(&[("count", &commands.len().to_string())]),
                        ),
                    ),
            )
            .child(
                crate::ui::group(p, rows)
                    .id("admin-qc-card")
                    .debug_selector(|| "admin-qc-card".into()),
            )
    }

    /// 프로젝트 페이지. 이 프로젝트와 예약 작업 두 구역으로 나뉜다. 프로젝트 메뉴가 고른 저장소가 있으면 먼저 불러온다.
    fn render_project_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        use gpui_component::Sizable as _;
        use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
        if let Some(repo) = cx
            .try_global::<PendingProject>()
            .and_then(|pending| pending.0.clone())
        {
            cx.set_global(PendingProject(None));
            self.project_section = ProjectSection::Project;
            self.load_repo_hooks_for(&repo, window, cx);
        }
        self.ensure_workflow_form(window, cx);
        let p = crate::ui::palette(cx);
        self.refresh_service_cache(cx);

        let section = self.project_section;
        let schedule_count = self.services.schedules.len().to_string();
        let section_bar = layout::segmented_control(
            p,
            [
                (
                    "admin-project-section-project",
                    text::PROJECT_SECTION_THIS.get().to_owned(),
                    ProjectSection::Project,
                ),
                (
                    "admin-project-section-schedules",
                    text::PROJECT_SECTION_SCHEDULES.format(&[("n", &schedule_count)]),
                    ProjectSection::Schedules,
                ),
            ]
            .into_iter()
            .map(|(id, label, target)| {
                layout::segment(p, id, label, section == target)
                    .debug_selector(move || id.into())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.project_section = target;
                        cx.notify();
                    }))
            }),
        )
        .self_start();
        let root = div().flex().flex_col().gap_3().child(section_bar);
        if section == ProjectSection::Schedules {
            return root.child(self.render_schedules_section(cx));
        }

        let wt_store = self.services.worktrees.clone();

        let active_repo = self
            .workflow_form
            .as_ref()
            .and_then(|f| Self::normalize_repo_key(&f.repo_path.read(cx).value()))
            .or_else(|| {
                self.workflow_form
                    .as_ref()
                    .and_then(|f| f.loaded_repo.clone())
            });
        let active_repo =
            active_repo.map(|raw| self.services.aliases.get(&raw).cloned().unwrap_or(raw));
        let active_repo_display = active_repo
            .as_deref()
            .and_then(|r| Path::new(r).file_name().and_then(|n| n.to_str()))
            .filter(|s| !s.is_empty())
            .or(active_repo.as_deref())
            .unwrap_or("—")
            .to_owned();

        let mut known_repos = Self::workflow_repo_candidates(&wt_store);
        known_repos.extend(self.services.worktree_locations.keys().cloned());
        if let Some(cur) = active_repo.as_ref().filter(|r| Path::new(r).is_absolute()) {
            known_repos.insert(cur.clone());
        }
        // 메뉴 항목에 붙일 저장소별 요약: Setup, Archive, 공유 개수.
        let known_repos_list: Vec<(String, Vec<String>)> = known_repos
            .into_iter()
            .map(|repo| {
                let mut marks = Vec::new();
                if self.services.setup_script_for(&repo).is_some() {
                    marks.push("Setup".to_owned());
                }
                if self.services.archive_script_for(&repo).is_some() {
                    marks.push("Archive".to_owned());
                }
                let shared = wt_store.symlinks.get(&repo).map_or(0, Vec::len);
                if shared > 0 {
                    marks.push(text::PROJECT_MENU_SHARED.format(&[("n", &shared.to_string())]));
                }
                (repo, marks)
            })
            .collect();

        let mut repo_row = div()
            .id("admin-workflow-repo-card")
            .debug_selector(|| "admin-workflow-repo-card".into())
            .w_full()
            .min_w_0();

        let mut symlinks_card = layout::card(p)
            .id("admin-worktree-symlinks-card")
            .debug_selector(|| "admin-worktree-symlinks-card".into())
            .flex()
            .flex_col()
            .gap_2p5()
            .child(self.search_focus.label(
                p,
                text::SYMLINKS_TITLE.get(),
                Some(text::SYMLINKS_DESC.get()),
            ));

        let mut hooks_card = layout::card(p)
            .id("admin-repo-hooks-card")
            .debug_selector(|| "admin-repo-hooks-card".into())
            .flex()
            .flex_col()
            .gap_2p5();

        if let Some(form) = &self.workflow_form {
            let repo_input = form.repo_path.clone();
            let symlink_input = form.symlink_path.clone();
            let setup_input = form.setup_script.clone();
            let archive_input = form.archive_script.clone();
            let status = form.status.clone();
            let symlink_status = form.symlink_status.clone();

            let weak = cx.weak_entity();
            let dropdown_repos = known_repos_list;
            let dropdown_active = active_repo.clone();
            let repo_dropdown = layout::secondary(
                "admin-workflow-repo-select",
                format!(
                    "{}{} \u{25BE}",
                    active_repo_display.chars().take(28).collect::<String>(),
                    if active_repo_display.chars().count() > 28 {
                        "…"
                    } else {
                        ""
                    }
                ),
            )
            .tooltip(active_repo.clone().unwrap_or_default())
            .max_w(crate::ui::SETTINGS_NAV_WIDTH)
            .debug_selector(|| "admin-workflow-repo-select".into())
            .dropdown_menu(move |mut menu, _, _| {
                menu = menu.scrollable(true).max_h(px(360.));
                for (repo_choice, marks) in &dropdown_repos {
                    let weak = weak.clone();
                    let repo_choice = repo_choice.clone();
                    let checked = dropdown_active.as_deref() == Some(repo_choice.as_str());
                    let name = Path::new(&repo_choice)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(repo_choice.as_str())
                        .to_owned();
                    let path = repo_choice.clone();
                    let marks = marks.clone();
                    menu = menu.item(
                        PopupMenuItem::element(move |_, cx| {
                            let p = crate::ui::palette(cx);
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div().flex().flex_col().child(name.clone()).child(
                                        div()
                                            .font_family(crate::ui::FONT_MONO)
                                            .text_size(crate::ui::TEXT_2XS)
                                            .text_color(p.muted_foreground)
                                            .child(path.clone()),
                                    ),
                                )
                                .children(marks.iter().map(|mark| {
                                    crate::ui::badge(p, crate::ui::BadgeTone::Neutral, mark.clone())
                                }))
                        })
                        .checked(checked)
                        .on_click(move |_, window, cx| {
                            weak.update(cx, |this, cx| {
                                this.load_repo_hooks_for(&repo_choice, window, cx);
                            })
                            .ok();
                        }),
                    );
                }
                menu
            });

            repo_row = repo_row
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_none()
                        .text_size(crate::ui::TEXT_SM)
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child(text::WORKFLOW_REPO_TITLE.get()),
                )
                .child(
                    div()
                        .id("admin-workflow-repo-input")
                        .debug_selector(|| "admin-workflow-repo-input".into())
                        .flex_1()
                        .min_w_0()
                        .flex_basis(px(120.))
                        .child(gpui_component::input::Input::new(&repo_input).small()),
                )
                .child(layout::controls().child(repo_dropdown));

            symlinks_card = symlinks_card
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .id("admin-worktree-symlink-input")
                                .debug_selector(|| "admin-worktree-symlink-input".into())
                                .flex_1()
                                .min_w_0()
                                .flex_basis(gpui::relative(0.5))
                                .child(gpui_component::input::Input::new(&symlink_input).small()),
                        )
                        .child(
                            layout::controls().child(
                                layout::secondary(
                                    "admin-worktree-symlink-add",
                                    text::SYMLINKS_ADD.get(),
                                )
                                .debug_selector(|| "admin-worktree-symlink-add".into())
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        let Some(form) = &this.workflow_form else {
                                            return;
                                        };
                                        let repo = form.repo_path.read(cx).value().to_string();
                                        let rel = form.symlink_path.read(cx).value().to_string();
                                        let symlink_input = form.symlink_path.clone();
                                        if this.add_worktree_symlink_for(&repo, &rel, cx).is_ok() {
                                            symlink_input.update(cx, |inp, cx| {
                                                inp.set_value("", window, cx);
                                            });
                                        }
                                    },
                                )),
                            ),
                        ),
                )
                .children(symlink_status.map(|(msg, is_error)| {
                    div()
                        .id("admin-worktree-symlink-status")
                        .debug_selector(|| "admin-worktree-symlink-status".into())
                        .text_size(crate::ui::TEXT_XS)
                        .text_color(if is_error {
                            p.destructive
                        } else {
                            p.muted_foreground
                        })
                        .child(msg)
                }))
                .child({
                    let mut row = div().flex().flex_wrap().items_center().gap_1p5();
                    for (id, preset) in [
                        ("admin-symlink-preset-env", ".env"),
                        ("admin-symlink-preset-env-local", ".env.local"),
                        ("admin-symlink-preset-node-modules", "node_modules"),
                    ] {
                        row = row.child(
                            layout::ghost(id, preset)
                                .debug_selector(move || id.into())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(form) = &this.workflow_form {
                                        let repo = form.repo_path.read(cx).value().to_string();
                                        this.add_worktree_symlink_for(&repo, preset, cx).ok();
                                    }
                                })),
                        );
                    }
                    row
                });

            let symlink_rows: Vec<(String, String)> = if let Some(repo_key) = active_repo.as_deref()
            {
                wt_store
                    .symlinks
                    .get(repo_key)
                    .into_iter()
                    .flatten()
                    .cloned()
                    .map(|rel| (repo_key.to_owned(), rel))
                    .collect()
            } else {
                let mut rows = Vec::new();
                for (repo_key, paths) in &wt_store.symlinks {
                    for rel_path in paths {
                        rows.push((repo_key.clone(), rel_path.clone()));
                    }
                }
                rows
            };
            if symlink_rows.is_empty() {
                symlinks_card = symlinks_card.child(
                    div()
                        .id("admin-worktree-symlinks-empty")
                        .debug_selector(|| "admin-worktree-symlinks-empty".into())
                        .text_size(crate::ui::TEXT_XS)
                        .text_color(p.muted_foreground)
                        .child(text::SYMLINKS_EMPTY.get()),
                );
            } else {
                let mut chips_wrap = div()
                    .id("admin-worktree-symlinks-chips")
                    .debug_selector(|| "admin-worktree-symlinks-chips".into())
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1p5();
                for (idx, (repo_key, rel_path)) in symlink_rows.into_iter().enumerate() {
                    let chip_id = format!("admin-symlink-chip-{idx}");
                    let rm_id = format!("admin-symlink-remove-{idx}");
                    let repo_cl = repo_key.clone();
                    let rel_cl = rel_path.clone();
                    chips_wrap = chips_wrap.child(
                        div()
                            .id(gpui::ElementId::Name(chip_id.clone().into()))
                            .debug_selector(move || chip_id.clone())
                            .flex()
                            .items_center()
                            .gap_1()
                            .px_2()
                            .py_0p5()
                            .rounded(crate::ui::RADIUS_SM)
                            .border_1()
                            .border_color(p.border)
                            .bg(p.background)
                            .child(
                                div()
                                    .font_family(crate::ui::FONT_MONO)
                                    .text_size(crate::ui::TEXT_SM)
                                    .text_color(p.foreground)
                                    .child(rel_path.clone()),
                            )
                            .child(
                                Button::new(gpui::ElementId::Name(rm_id.clone().into()))
                                    .ghost()
                                    .icon(gpui_component::IconName::Close)
                                    .accessibility_label(format!(
                                        "{} · {}",
                                        text::SSH_REMOVE.get(),
                                        rel_path
                                    ))
                                    .tooltip(format!("{} · {}", text::SSH_REMOVE.get(), rel_path))
                                    .xsmall()
                                    .debug_selector(move || rm_id.clone())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.remove_worktree_symlink_for(&repo_cl, &rel_cl, cx);
                                    })),
                            ),
                    );
                }
                symlinks_card = symlinks_card.child(chips_wrap);
            }

            let dirty = self.workflow_dirty_count(cx);
            let ready = self.workflow_hooks_ready(cx);
            let saving = self.file_jobs.contains_key("worktree-location-edit");
            hooks_card = hooks_card
                .child(self.render_worktree_location(cx))
                .child(
                    self.search_focus.anchored(
                        p,
                        text::HOOKS_TITLE.get(),
                        div()
                            .id("admin-repo-setup-field")
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(crate::ui::field_label(
                                text::HOOKS_SETUP_LABEL.get(),
                                None,
                                p,
                            ))
                            .child(
                                div()
                                    .id("admin-repo-setup-input")
                                    .debug_selector(|| "admin-repo-setup-input".into())
                                    .child(gpui_component::input::Input::new(&setup_input).small()),
                            ),
                    ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(crate::ui::field_label(
                            text::HOOKS_ARCHIVE_LABEL.get(),
                            None,
                            p,
                        ))
                        .child(
                            div()
                                .id("admin-repo-archive-input")
                                .debug_selector(|| "admin-repo-archive-input".into())
                                .child(gpui_component::input::Input::new(&archive_input).small()),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_end()
                        .gap_2()
                        .child(
                            layout::ghost("admin-repo-hooks-clear", text::HOOKS_CLEAR.get())
                                .debug_selector(|| "admin-repo-hooks-clear".into())
                                .disabled(!ready)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if !this.workflow_hooks_ready(cx) {
                                        return;
                                    }
                                    let Some(form) = &this.workflow_form else {
                                        return;
                                    };
                                    let repo = form.repo_path.read(cx).value().to_string();
                                    let setup_inp = form.setup_script.clone();
                                    let archive_inp = form.archive_script.clone();
                                    if this.save_repo_hooks_for(&repo, None, None, cx).is_ok() {
                                        setup_inp
                                            .update(cx, |inp, cx| inp.set_value("", window, cx));
                                        archive_inp
                                            .update(cx, |inp, cx| inp.set_value("", window, cx));
                                    }
                                })),
                        )
                        .child(
                            layout::primary("admin-repo-hooks-save", text::QC_SAVE.get())
                                .debug_selector(|| "admin-repo-hooks-save".into())
                                .disabled(!ready || dirty == 0 || saving)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.save_workflow_form(window, cx);
                                })),
                        )
                        .when(dirty > 0, |d| {
                            d.child(
                                div()
                                    .id("admin-workflow-dirty")
                                    .debug_selector(|| "admin-workflow-dirty".into())
                                    .w_full()
                                    .flex()
                                    .justify_end()
                                    .text_size(crate::ui::TEXT_XS)
                                    .text_color(p.muted_foreground)
                                    .child(
                                        text::PROJECT_CHANGED_COUNT
                                            .format(&[("n", &dirty.to_string())]),
                                    ),
                            )
                        })
                        // 바뀐 항목이 남아 있어도 실패는 가리지 않는다.
                        .when_some(
                            status.filter(|(_, is_error)| *is_error || dirty == 0),
                            |d, (msg, is_error)| {
                                d.child(
                                    div()
                                        .id("admin-workflow-repo-status")
                                        .debug_selector(|| "admin-workflow-repo-status".into())
                                        .w_full()
                                        .flex()
                                        .justify_end()
                                        .text_size(crate::ui::TEXT_XS)
                                        .text_color(if is_error {
                                            p.destructive
                                        } else {
                                            p.muted_foreground
                                        })
                                        .child(msg),
                                )
                            },
                        ),
                );
        }

        root.child(repo_row).child(hooks_card).child(symlinks_card)
    }

    /// 시스템 탭 아래쪽: 개인정보 묶음, 도구 칸, 맨 아래 삭제 칸. 동작의 결과와 오류는 그 행 안에 나온다.
    fn render_resources_tab(&self, s: &Settings, cx: &mut Context<Self>) -> gpui::Div {
        let p = crate::ui::palette(cx);
        let search_focus = self.search_focus.clone();
        let label =
            |title: &'static str, desc: &'static str| search_focus.label(p, title, Some(desc));
        let detail = |label: gpui::Stateful<gpui::Div>, status: Option<gpui::AnyElement>| {
            div()
                .flex_1()
                .min_w_0()
                .flex_basis(gpui::relative(0.5))
                .flex()
                .flex_col()
                .gap_1()
                .child(label)
                .children(status)
        };
        let status = |id: &'static str, message: SharedString, color: gpui::Hsla| {
            div()
                .id(id)
                .debug_selector(move || id.into())
                .min_w_0()
                .text_size(crate::ui::TEXT_XS)
                .text_color(color)
                .child(message)
                .into_any_element()
        };
        // 구 데몬이면 토글 대신 업데이트 안내만 보인다(요청을 보내지 않는다).
        let recording_controls = if self.history_pause_supported == Some(false) {
            layout::controls().child(
                div()
                    .text_size(crate::ui::TEXT_XS)
                    .text_color(p.warning)
                    .child(text::RECORDING_UPDATE_NEEDED.get()),
            )
        } else {
            let view = cx.entity();
            layout::controls().child(
                layout::switch(
                    p,
                    "admin-recording-paused",
                    !s.recording_paused,
                    false,
                    move |active, _, cx| {
                        view.update(cx, |this, cx| {
                            this.set_recording_paused(!active, cx);
                        });
                    },
                )
                .aria_label(text::RECORDING_TITLE.get()),
            )
        };

        let clear = self
            .confirm_button(
                "admin-history-clear",
                text::RECORDING_DELETE_NOW.get(),
                cx,
                Self::clear_history,
            )
            .disabled(self.history_clear_pending);
        let privacy = crate::ui::group(
            p,
            [
                crate::ui::group_row()
                    .child(detail(
                        label(
                            text::ERROR_REPORTS_TITLE.get(),
                            text::ERROR_REPORTS_DESC.get(),
                        ),
                        self.error_reporting.description().map(|message| {
                            status(
                                "admin-error-reporting-status",
                                message.into(),
                                if self.error_reporting.message.is_some() {
                                    p.destructive
                                } else {
                                    p.muted_foreground
                                },
                            )
                        }),
                    ))
                    .child(
                        layout::controls().child(
                            layout::switch(
                                p,
                                "admin-error-reporting-toggle",
                                self.error_reporting
                                    .status
                                    .as_ref()
                                    .is_some_and(|status| status.consented),
                                self.error_reporting.pending
                                    || self.error_reporting.status.is_none(),
                                {
                                    let view = cx.entity();
                                    move |enabled, _, cx| {
                                        view.update(cx, |this, cx| {
                                            this.set_error_reporting(enabled, cx);
                                        });
                                    }
                                },
                            )
                            .aria_label(text::ERROR_REPORTS_TITLE.get()),
                        ),
                    ),
                crate::ui::group_row()
                    .child(detail(
                        label(text::RECORDING_TITLE.get(), text::RECORDING_DESC.get()),
                        // 구 데몬이면 오른쪽 안내와 같은 말이라 되풀이하지 않는다.
                        self.recording_status
                            .clone()
                            .filter(|_| self.history_pause_supported != Some(false))
                            .map(|message| {
                                status("admin-recording-status", message, p.destructive)
                            }),
                    ))
                    .child(recording_controls),
            ],
        )
        .id("admin-section-resources")
        .debug_selector(|| "admin-section-resources".into());
        let danger = div()
            .id("admin-history-danger")
            .debug_selector(|| "admin-history-danger".into())
            .w_full()
            .min_w_0()
            .rounded(crate::ui::RADIUS_MD)
            .border_1()
            .border_color(p.destructive.opacity(0.35))
            .bg(p.destructive.opacity(0.05))
            .child(
                crate::ui::group_row()
                    .child(detail(
                        label(
                            text::RECORDING_DELETE_TITLE.get(),
                            text::RECORDING_DELETE_DESC.get(),
                        ),
                        self.history_status.clone().map(|message| {
                            status(
                                "admin-history-status",
                                message,
                                if self.history_status_failed {
                                    p.destructive
                                } else {
                                    p.muted_foreground
                                },
                            )
                        }),
                    ))
                    .child(layout::controls().child(clear)),
            );
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                self.search_focus
                    .anchored(p, text::RESOURCES_TITLE.get(), privacy),
            )
            .child(self.render_system_tools(cx))
            .child(danger)
    }
}

/// 설정 틀의 치수. 창이 아니라 모달 폭으로 정한다. 기준이 rem이라 UI 줌을 높이면 그만큼 일찍 좁아진다.
#[derive(Clone, Copy)]
struct SettingsFrame {
    /// 왼쪽 탭 대신 탭 메뉴를 쓰는 작은 창.
    compact: bool,
    narrow: bool,
    nav_width: gpui::Pixels,
    /// 신호등 버튼이 모달 위로 겹칠 때 그것을 피하는 왼쪽 여백.
    traffic_lights: gpui::Pixels,
    /// 별도 OS 창 루트로 열렸는지(모달일 때는 상단 띠를 창 제목 표시줄로 취급하지 않는다).
    own_window: bool,
}

impl SettingsFrame {
    fn new(window: &Window) -> Self {
        let rem = window.rem_size();
        let viewport = window.viewport_size();
        let modal = crate::ui::page_modal_size(viewport);
        let narrow = modal.width < rem * 60.;
        // 메인 창이 낮으면 모달이 제목 표시줄까지 올라와 신호등 버튼과 겹친다.
        let over_title_bar = (viewport.height - modal.height) / 2.
            < crate::ui::TRAFFIC_LIGHT_INSET.y + crate::ui::SPACE_4;
        let own_window = window.root::<SettingsView>().flatten().is_some();
        let traffic_lights = if own_window {
            crate::ui::TRAFFIC_LIGHT_PAD
        } else if over_title_bar {
            (crate::ui::TRAFFIC_LIGHT_PAD - (viewport.width - modal.width) / 2.).max(px(0.))
        } else {
            px(0.)
        };
        Self {
            compact: modal.width < rem * 42.5,
            narrow,
            nav_width: if narrow {
                crate::ui::SETTINGS_NAV_WIDTH_NARROW.to_pixels(rem)
            } else {
                crate::ui::SETTINGS_NAV_WIDTH
            },
            traffic_lights,
            own_window,
        }
    }

    /// 테마 견본 판의 열 수. 어느 판정에서든 칸 안에 색 칩이 8px 이상으로 들어간다.
    fn theme_columns(self) -> u16 {
        match (self.compact, self.narrow) {
            (true, _) => 3,
            (false, true) => 5,
            (false, false) => 7,
        }
    }

    fn band_height(self) -> gpui::Pixels {
        if self.narrow {
            crate::ui::SETTINGS_BAND_HEIGHT_NARROW
        } else {
            crate::ui::SETTINGS_BAND_HEIGHT
        }
    }

    fn body_inset(self) -> gpui::Point<gpui::Pixels> {
        match (self.compact, self.narrow) {
            (true, _) => gpui::point(crate::ui::SPACE_4, crate::ui::SPACE_3),
            (false, true) => gpui::point(px(20.), crate::ui::SPACE_3),
            (false, false) => gpui::point(px(32.), crate::ui::SPACE_4),
        }
    }
}

/// 검색으로 맞는 항목이 없는 내비 탭의 투명도.
const NO_HIT_TAB_OPACITY: f32 = 0.45;
const BREADCRUMB_SEPARATOR: &str = "›";

impl SettingsView {
    /// 검색 입력의 Enter. 고른 결과로 간다. 창 폭과 상관없이 세그먼트, 하위 페이지까지 같은 곳으로 간다.
    fn submit_search(&mut self, cx: &mut Context<Self>) {
        let hits = search::search_hits(&self.search_query(cx));
        if let Some(&hit) = hits.get(self.search_selected).or(hits.first()) {
            cx.stop_propagation();
            self.open_search_hit(hit, cx);
        }
    }

    /// 검색 입력의 ↑↓. 결과 목록의 선택을 끝에서 끝으로 돌리고 그 행이 보이게 스크롤한다.
    fn move_search_selection(&mut self, down: bool, cx: &mut Context<Self>) {
        let count = search::search_hits(&self.search_query(cx)).len();
        if count == 0 {
            return;
        }
        cx.stop_propagation();
        self.search_selected = if down {
            (self.search_selected + 1) % count
        } else {
            (self.search_selected + count - 1) % count
        };
        self.search_results_scroll
            .scroll_to_item(self.search_selected);
        cx.notify();
    }

    /// 결과 항목의 페이지로 가서 그 행에 포커스와 스크롤을 맞춘다. 검색어는 비워진다.
    fn open_search_hit(
        &mut self,
        (tab, title): (AdminTab, crate::i18n::Message),
        cx: &mut Context<Self>,
    ) {
        self.set_tab(tab, cx);
        if tab == AdminTab::Project {
            self.project_section = if title == text::SCHEDULES_TITLE {
                ProjectSection::Schedules
            } else {
                ProjectSection::Project
            };
        }
        // 접힌 곳에 있는 항목은 펼쳐 둔다.
        match tab {
            AdminTab::Agents if title == text::AGENT_ARGS || title == text::AGENT_ENV => {
                let default_agent = current(cx).default_agent;
                self.agent_expanded.insert(default_agent);
            }
            AdminTab::Machines => self.reveal_machine_search_hit(title, cx),
            AdminTab::Mobile => self.mobile.reveal_search_hit(title),
            _ => {}
        }
        self.search_focus.title = Some(title);
        self.search_pending = true;
    }

    /// 사이드바 검색 입력을 비우고 현재 탭 본문을 복원한다(OWE-795).
    pub fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_focus.title = None;
        self.search_pending = false;
        if let Some((input, _)) = &self.search {
            input.update(cx, |s, cx| s.set_value("", window, cx));
        }
        cx.notify();
    }

    /// 본문 위 머리 띠: 현재 위치와 닫기. 하위 페이지는 부모로 돌아가는 버튼이 앞에 붙는다.
    fn render_page_band(
        &self,
        frame: SettingsFrame,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        use gpui_component::{IconName, Sizable as _};
        let p = crate::ui::palette(cx);
        let tab = self.tab;
        let parent = tab.page();
        let title = div()
            .id("admin-page-title")
            .debug_selector(|| "admin-page-title".into())
            .min_w_0()
            .truncate()
            .text_size(crate::ui::TEXT_LG)
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .child(tab.label());
        let crumb = div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap_2()
            .when(parent == tab, |d| d.child(tab.icon_element().small()))
            .when(parent != tab, |d| {
                d.child(
                    div().flex_none().block_mouse_except_scroll().child(
                        layout::ghost("admin-page-back", parent.label())
                            .icon(IconName::ChevronLeft)
                            .xsmall()
                            .flex_none()
                            .debug_selector(|| "admin-page-back".into())
                            .on_click(cx.listener(move |this, _, _, cx| this.set_tab(parent, cx))),
                    ),
                )
                .child(
                    div()
                        .flex_none()
                        .text_color(p.muted_foreground)
                        .child(BREADCRUMB_SEPARATOR),
                )
            })
            .child(title);
        let band = div()
            .id("admin-page-header")
            .debug_selector(|| "admin-page-header".into())
            .h(frame.band_height())
            .w_full()
            .min_w_0()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .pl(frame.body_inset().x.max(if frame.compact {
                frame.traffic_lights
            } else {
                px(0.)
            }))
            .pr_3()
            .border_b_1()
            .border_color(p.border)
            .when(frame.own_window, |d| {
                d.window_control_area(gpui::WindowControlArea::Drag)
            })
            .child(crumb)
            .child(
                div().flex_none().block_mouse_except_scroll().child(
                    Button::new("admin-modal-close")
                        .icon(IconName::Close)
                        .ghost()
                        .xsmall()
                        .flex_none()
                        .tooltip(crate::i18n::catalog::add_project::CLOSE.get())
                        .accessibility_label(crate::i18n::catalog::add_project::CLOSE.get())
                        .debug_selector(|| "admin-modal-close".into())
                        .on_click(cx.listener(|_, _, window, cx| {
                            close_settings_page_for(Some(cx.entity_id()), window, cx);
                        })),
                ),
            );
        if frame.own_window {
            crate::ui::titlebar_chrome(band, "admin-page-header-titlebar", window, cx)
        } else {
            band
        }
    }

    /// 넓은 모양과 좁은 모양이 같이 쓰는 검색 칸.
    fn render_search_field(
        input: &gpui::Entity<gpui_component::input::InputState>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        use gpui_component::input::{Enter, Escape, MoveDown, MoveUp};
        use gpui_component::{Icon, IconName, Sizable as _};
        let p = crate::ui::palette(cx);
        let has_query = !input.read(cx).value().is_empty();
        div()
            .id("admin-search-pill")
            .debug_selector(|| "admin-search-pill".into())
            // Esc는 검색어를 지우고, 이미 비어 있으면 설정 페이지를 닫는다. ↑↓와 Enter는 결과 목록을 다룬다.
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                if this.input_is_composing(window, cx) {
                    window.prevent_default();
                    return;
                }
                cx.stop_propagation();
                if !this.search_query(cx).is_empty() {
                    this.clear_search(window, cx);
                } else if this.shortcuts.target.is_none() {
                    close_settings_page_for(Some(cx.entity_id()), window, cx);
                }
            }))
            .capture_action(cx.listener(|this, _: &Enter, window, cx| {
                if this.input_is_composing(window, cx) {
                    return;
                }
                this.submit_search(cx);
            }))
            .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
                if this.input_is_composing(window, cx) {
                    return;
                }
                this.move_search_selection(false, cx);
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
                if this.input_is_composing(window, cx) {
                    return;
                }
                this.move_search_selection(true, cx);
            }))
            .child(
                gpui_component::input::Input::new(input)
                    .small()
                    .prefix(Icon::new(IconName::Search).xsmall())
                    .suffix(if has_query {
                        crate::ui::button_with_tooltip(
                            Button::new("admin-search-clear")
                                .icon(IconName::Close)
                                .ghost()
                                .xsmall()
                                .debug_selector(|| "admin-search-clear".into())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.clear_search(window, cx);
                                })),
                            "admin-search-clear",
                            text::SEARCH_CLEAR.get(),
                        )
                        .into_any_element()
                    } else {
                        div()
                            .id("admin-search-hint")
                            .debug_selector(|| "admin-search-hint".into())
                            .px_1()
                            .rounded(crate::ui::RADIUS_XS)
                            .bg(p.muted)
                            .font_family(crate::ui::FONT_MONO)
                            .text_size(crate::ui::TEXT_2XS)
                            .text_color(p.muted_foreground)
                            .child(text::SEARCH_HINT_CMD_F.get())
                            .into_any_element()
                    }),
            )
    }

    /// 왼쪽 탭 기둥. 탭 자리는 검색해도 움직이지 않고, 맞은 개수가 붙거나 흐려진다.
    /// 맨 아래 피드백 행은 메뉴 막대가 없는 Windows에서도 피드백 창구를 찾게 한다.
    fn render_settings_nav(
        &self,
        search_field: gpui::Stateful<gpui::Div>,
        hits: Option<&[(AdminTab, crate::i18n::Message)]>,
        frame: SettingsFrame,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let p = crate::ui::palette(cx);
        let update_waiting = cx
            .try_global::<crate::updater::UpdateState>()
            .is_some_and(|u| u.staged.is_some());
        let mut tabs = div().flex_none().flex().flex_col().gap_1();
        for tab in AdminTab::ALL {
            let selected = hits.is_none() && tab == self.tab.page();
            let count = hits.map(|hits| hits.iter().filter(|(hit, _)| hit.page() == tab).count());
            tabs = tabs.child(
                settings_nav_tab(tab, selected)
                    .focus_visible(|style| style.border_color(p.ring))
                    .min_h(px(30.))
                    .flex_none()
                    .py_1()
                    .px_2()
                    .rounded(crate::ui::RADIUS_SM)
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(crate::ui::TEXT_SM)
                    .text_color(if selected {
                        p.foreground
                    } else {
                        p.muted_foreground
                    })
                    .when(selected, |d| {
                        d.bg(p.sidebar_accent).font_weight(gpui::FontWeight::MEDIUM)
                    })
                    .when(count == Some(0), |d| d.opacity(NO_HIT_TAB_OPACITY))
                    .hover(|d| d.bg(p.sidebar_accent).text_color(p.foreground))
                    .active(|d| d.bg(p.accent).text_color(p.foreground))
                    .on_click(cx.listener(move |this, _, _, cx| this.set_tab(tab, cx)))
                    .child(tab.icon_element().small())
                    .child(div().flex_1().min_w_0().child(tab.label()))
                    .when(tab == AdminTab::Updates && update_waiting, |d| {
                        d.child(
                            div()
                                .debug_selector(|| "admin-tab-updates-dot".into())
                                .flex_none()
                                .size(crate::ui::STATE_DOT)
                                .rounded_full()
                                .bg(p.primary),
                        )
                    })
                    .children(count.filter(|count| *count > 0).map(|count| {
                        div()
                            .flex_none()
                            .font_family(crate::ui::FONT_MONO)
                            .text_size(crate::ui::TEXT_2XS)
                            .text_color(p.muted_foreground)
                            .child(count.to_string())
                    })),
            );
        }
        let nav_title = div()
            .id("admin-nav-title")
            .debug_selector(|| "admin-nav-title".into())
            .h(frame.band_height())
            .flex_none()
            .flex()
            .items_center()
            .pl(crate::ui::SPACE_2.max(frame.traffic_lights))
            .mb(-crate::ui::SPACE_2)
            .when(frame.own_window, |d| {
                d.window_control_area(gpui::WindowControlArea::Drag)
            })
            .text_size(crate::ui::TEXT_SM)
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .child(text::TITLE.get());
        let nav_title = if frame.own_window {
            crate::ui::titlebar_chrome(nav_title, "admin-nav-title-titlebar", window, cx)
        } else {
            nav_title
        };
        div()
            .id("admin-sidebar")
            .debug_selector(|| "admin-sidebar".into())
            .tab_group()
            .w(frame.nav_width)
            .h_full()
            .min_h_0()
            .overflow_y_scroll()
            .flex_none()
            .px_2p5()
            .pb_3()
            .bg(p.worktree_sidebar)
            .border_r_1()
            .border_color(p.border)
            .flex()
            .flex_col()
            .gap_2p5()
            .child(nav_title)
            .child(search_field)
            .child(tabs)
            .child(div().flex_1())
            .child(
                div()
                    .id("admin-feedback")
                    .debug_selector(|| "admin-feedback".into())
                    .min_h(px(30.))
                    .flex_none()
                    .py_1()
                    .px_2()
                    .rounded(crate::ui::RADIUS_SM)
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(crate::ui::TEXT_SM)
                    .text_color(p.muted_foreground)
                    .hover(|d| d.bg(p.sidebar_accent).text_color(p.foreground))
                    .active(|d| d.bg(p.accent).text_color(p.foreground))
                    .when(self.tab == AdminTab::Feedback, |d| {
                        d.bg(p.sidebar_accent).text_color(p.foreground)
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.set_tab(AdminTab::Feedback, cx)))
                    .child(AdminTab::Feedback.icon_element().small())
                    .child(div().flex_1().min_w_0().child(AdminTab::Feedback.label())),
            )
    }

    /// 작은 창에서 왼쪽 탭 기둥 대신 쓰는 탭 메뉴와 검색 칸.
    fn render_compact_nav(
        &self,
        search_field: gpui::Stateful<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
        let p = crate::ui::palette(cx);
        let page = self.tab.page();
        let view = cx.entity();
        div()
            .id("admin-compact-navigation")
            .debug_selector(|| "admin-compact-navigation".into())
            .flex_none()
            .w_full()
            .min_w_0()
            .px_4()
            .py_2()
            .bg(p.worktree_sidebar)
            .border_b_1()
            .border_color(p.border)
            .flex()
            .flex_col()
            .gap_2()
            .child(
                layout::secondary("admin-compact-tabs", page.label())
                    .w_full()
                    .max_w_full()
                    .dropdown_caret(true)
                    .debug_selector(|| "admin-compact-tabs".into())
                    .dropdown_menu(move |mut menu, window, _| {
                        menu = menu
                            .scrollable(true)
                            .max_h(window.viewport_size().height * 0.6);
                        for tab in AdminTab::ALL {
                            let view = view.clone();
                            menu = menu.item(
                                PopupMenuItem::new(tab.label())
                                    .checked(tab == page)
                                    .on_click(move |_, _, cx| {
                                        view.update(cx, |this, cx| this.set_tab(tab, cx));
                                    }),
                            );
                        }
                        let view = view.clone();
                        menu.separator().item(
                            PopupMenuItem::new(AdminTab::Feedback.label())
                                .checked(page == AdminTab::Feedback)
                                .on_click(move |_, _, cx| {
                                    view.update(cx, |this, cx| {
                                        this.set_tab(AdminTab::Feedback, cx);
                                    });
                                }),
                        )
                    }),
            )
            .child(search_field)
    }

    /// 검색 중인 본문. 탭 본문을 만들지 않고 맞은 설정 목록만 그린다.
    /// 탭 본문과 스크롤 핸들을 나눠 검색을 지우면 보던 위치로 돌아간다.
    fn render_search_results(
        &self,
        query: &str,
        hits: &[(AdminTab, crate::i18n::Message)],
        frame: SettingsFrame,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let p = crate::ui::palette(cx);
        let inset = frame.body_inset();
        let body = div().flex_1().min_h_0().min_w_0().flex().flex_col();
        if hits.is_empty() {
            return body.child(
                div()
                    .id("admin-search-results")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(inset.x)
                    .py(inset.y)
                    .child(Self::render_search_empty(query, cx)),
            );
        }
        let rows = hits.iter().enumerate().map(|(index, &hit)| {
            let (tab, title) = hit;
            let path = if tab.page() == tab {
                tab.label().to_owned()
            } else {
                format!(
                    "{} {} {}",
                    tab.page().label(),
                    BREADCRUMB_SEPARATOR,
                    tab.label()
                )
            };
            let selector = format!("admin-search-hit-{index}");
            div()
                .id(("admin-search-hit", index))
                .debug_selector(move || selector)
                .role(gpui::Role::ListBoxOption)
                .aria_label(title.get())
                .aria_selected(index == self.search_selected)
                .flex_none()
                .w_full()
                .min_h(px(30.))
                .px_2()
                .py_1()
                .flex()
                .items_center()
                .gap_2()
                .rounded(crate::ui::RADIUS_SM)
                .cursor_pointer()
                .text_size(crate::ui::TEXT_SM)
                .when(index == self.search_selected, |d| d.bg(p.accent))
                .hover(|d| d.bg(p.accent))
                .on_click(cx.listener(move |this, _, _, cx| this.open_search_hit(hit, cx)))
                .child(tab.icon_element().small())
                .child(div().flex_1().min_w_0().child(title.get()))
                .child(
                    div()
                        .flex_none()
                        .text_size(crate::ui::TEXT_XS)
                        .text_color(p.muted_foreground)
                        .child(path),
                )
        });
        let count = hits.len().to_string();
        body.child(
            div()
                .debug_selector(|| "admin-search-head".into())
                .flex_none()
                .px(inset.x)
                .pt(inset.y)
                .pb_1()
                .text_size(crate::ui::TEXT_XS)
                .text_color(p.muted_foreground)
                .child(
                    text::SEARCH_RESULTS
                        .format(&[("query", query.trim()), ("count", count.as_str())]),
                ),
        )
        .child(
            div()
                .id("admin-search-results")
                .debug_selector(|| "admin-search-results".into())
                .role(gpui::Role::ListBox)
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.search_results_scroll)
                .flex()
                .flex_col()
                .gap_0p5()
                .px(inset.x)
                .pb(inset.y)
                .children(rows),
        )
    }

    fn render_search_empty(query: &str, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        use gpui_component::{Icon, IconName, Sizable as _};
        let p = crate::ui::palette(cx);
        layout::card(p)
            .id("admin-content-search-empty")
            .debug_selector(|| "admin-content-search-empty".into())
            .py_8()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .child(
                Icon::new(IconName::Search)
                    .small()
                    .text_color(p.muted_foreground),
            )
            .child(
                div()
                    .text_size(crate::ui::TEXT_SM)
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(p.foreground)
                    .child(text::SEARCH_EMPTY_TITLE.get()),
            )
            .child(
                div()
                    .text_size(crate::ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .text_center()
                    .child(text::SEARCH_EMPTY_DESC.format(&[("query", query)])),
            )
            .child(
                layout::secondary("admin-content-search-clear", text::SEARCH_CLEAR.get())
                    .debug_selector(|| "admin-content-search-clear".into())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.clear_search(window, cx);
                    })),
            )
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let own_window = window.root::<Self>().flatten().is_some();
        if self.mobile_page {
            if own_window {
                let title = crate::i18n::catalog::mobile::TITLE.get();
                if self.last_window_title != Some(title) {
                    window.set_window_title(title);
                    self.last_window_title = Some(title);
                }
            }
            return self.render_mobile_page(window, cx).into_any_element();
        }
        if let Some(modal) = &self.schedule_modal {
            let pairs = [
                (modal.name.clone(), text::AUTOMATIONS_NAME.get()),
                (modal.extra_args.clone(), text::AUTOMATIONS_EXTRA_ARGS.get()),
                (
                    modal.precheck_timeout.clone(),
                    text::AUTOMATIONS_PRECHECK_TIMEOUT.get(),
                ),
                (
                    modal.base_branch.clone(),
                    text::AUTOMATIONS_BASE_BRANCH.get(),
                ),
                (modal.grace.clone(), text::AUTOMATIONS_GRACE.get()),
                (modal.id.clone(), text::SCHEDULE_FIELD_ID_PLACEHOLDER.get()),
                (
                    modal.cron.clone(),
                    text::SCHEDULE_FIELD_CRON_PLACEHOLDER.get(),
                ),
                (
                    modal.cwd.clone(),
                    text::SCHEDULE_FIELD_CWD_PLACEHOLDER.get(),
                ),
                (
                    modal.command.clone(),
                    text::SCHEDULE_FIELD_COMMAND_PLACEHOLDER.get(),
                ),
                (
                    modal.precheck.clone(),
                    text::SCHEDULE_FIELD_PRECHECK_PLACEHOLDER.get(),
                ),
            ];
            for (input, placeholder) in pairs {
                crate::i18n::sync_input_placeholder(&input, placeholder, window, cx);
            }
        }
        let has_modal = self.removing.is_some() || self.schedule_modal.is_some();
        if has_modal && self.modal_return_focus.is_none() {
            self.modal_return_focus =
                Some(window.focused(cx).unwrap_or_else(|| self.focus.clone()));
            if let Some(modal) = &self.schedule_modal {
                let input = if modal.editing_id.is_some() {
                    &modal.cron
                } else {
                    &modal.id
                };
                input.update(cx, |input, cx| input.focus(window, cx));
            } else {
                window.focus(&self.modal_dismiss_focus, cx);
            }
        } else if !has_modal && let Some(focus) = self.modal_return_focus.take() {
            window.focus(&focus, cx);
        }
        if own_window {
            let title = text::TITLE.get();
            if self.last_window_title != Some(title) {
                window.set_window_title(title);
                self.last_window_title = Some(title);
            }
        }
        let error = cx.try_global::<Config>().and_then(|c| c.error.clone());
        let settings = |cx: &App| {
            cx.try_global::<Config>()
                .map_or_else(Default::default, |c| c.settings.clone())
        };
        let p = crate::ui::palette(cx);
        let current_tab = self.tab;
        let frame = SettingsFrame::new(window);

        let search_input = self.search_input(window, cx);
        if std::mem::take(&mut self.search_reset) && !search_input.read(cx).value().is_empty() {
            search_input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        let search_value = search_input.read(cx).value().to_string();
        let searching = !search_value.trim().is_empty();
        let hits = search::search_hits(&search_value);
        let search_field = Self::render_search_field(&search_input, cx);
        let navigation = if frame.compact {
            self.render_compact_nav(search_field, cx)
        } else {
            self.render_settings_nav(search_field, searching.then_some(&*hits), frame, window, cx)
        };
        let band = self.render_page_band(frame, window, cx);

        self.search_focus.rendered.set(false);
        let main = if searching {
            self.render_search_results(&search_value, &hits, frame, cx)
                .into_any_element()
        } else {
            let content = match current_tab {
                AdminTab::Appearance => {
                    let s = settings(cx);
                    let terminal_rows = self.render_terminal_tab(&s, cx);
                    self.render_general_tab(&s, terminal_rows, window, cx)
                }
                AdminTab::Accounts => self.render_accounts_tab(window, cx),
                AdminTab::Agents => self.render_agents_tab(&settings(cx), window, cx),
                AdminTab::Install => self.render_install_tab(window, cx),
                AdminTab::Machines => self.render_machines_tab(window, cx),
                AdminTab::Project => self.render_project_page(window, cx),
                AdminTab::QuickCommands => {
                    self.render_quick_commands_page(&settings(cx), window, cx)
                }
                // OWE-799: 단축키 탭은 카테고리 그룹·로컬 검색·인라인 기록을 위해 window를 받는다.
                AdminTab::Shortcuts => self.render_shortcuts_tab(window, cx),
                AdminTab::System => {
                    let s = settings(cx);
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(self.render_system_rows(&s, cx))
                        .child(self.render_resources_tab(&s, cx))
                }
                AdminTab::Disk => div().child(self.render_space_section(window, cx)),
                AdminTab::Feedback => self.render_feedback_page(window, cx),
                AdminTab::Updates => self.render_updates_tab(&settings(cx), cx),
                AdminTab::Mobile => self.render_mobile_tab(window, cx),
                AdminTab::Voice => self.render_voice_tab(window, cx),
                AdminTab::Plugins => self.render_plugins_tab(window, cx),
            };
            let body = div()
                .flex()
                .flex_col()
                .gap_3()
                .child(content)
                .w_full()
                .min_w_0()
                .id("admin-tab-body")
                .debug_selector(|| "admin-tab-body".into());
            let body = if !self.search_focus.rendered.get()
                && self.search_focus.title.is_some_and(|t| {
                    t == current_tab.title_message()
                        || (current_tab == AdminTab::Updates && t == text::UPDATES_TITLE)
                        || (current_tab == AdminTab::Disk && t == text::SPACE_TITLE)
                }) {
                self.search_focus
                    .anchored(p, self.search_focus.title.map_or("", |t| t.get()), body)
            } else {
                body.when(
                    !self.search_focus.rendered.get() && self.search_pending,
                    |body| body.anchor_scroll(Some(self.search_focus.anchor.clone())),
                )
            };
            let inset = frame.body_inset();
            // 디스크의 삭제 띠는 스크롤되지 않게 본문 아래에 둔다.
            let footer = (current_tab == AdminTab::Disk)
                .then(|| self.render_disk_footer(window, inset.x, cx))
                .flatten();
            let scroll = div()
                // 탭별 스크롤 id: 탭 전환 시 스크롤 위치를 최상단으로 되돌린다(OWE-858).
                .id(("admin-content", current_tab as usize))
                .debug_selector(|| "admin-content".into())
                .flex_1()
                .min_h_0()
                .min_w_0()
                .overflow_y_scroll()
                .track_scroll(&self.search_focus.scroll)
                .px(inset.x)
                .py(inset.y)
                .child(
                    div()
                        .id("admin-content-column")
                        .debug_selector(|| "admin-content-column".into())
                        // OWE-719·OWE-793·OWE-795: 왼쪽 정렬 + 창 폭에 맞춰 유동 확장하되 초대형 화면에서 과도한 행 길이만 제한.
                        .max_w(crate::ui::SETTINGS_CONTENT_MAX_WIDTH)
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .id("admin-page-subtitle")
                                .debug_selector(|| "admin-page-subtitle".into())
                                .min_w_0()
                                .text_size(crate::ui::TEXT_XS)
                                .text_color(p.muted_foreground)
                                .child(current_tab.subtitle()),
                        )
                        .child(body)
                        .children(error.map(|e| {
                            crate::ui::error_banner(p, crate::i18n::cached_notice(&e))
                                .font_family(crate::ui::FONT_UI)
                        })),
                );
            div()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .flex()
                .flex_col()
                .child(scroll)
                .children(footer)
                .into_any_element()
        };

        if self.search_pending {
            self.search_pending = false;
            if self.search_focus.rendered.get() {
                window.focus(&self.search_focus.focus, cx);
            } else {
                window.focus(&self.focus, cx);
            }
            self.search_focus.anchor.scroll_to(window, cx);
            window.on_next_frame(|window, _| window.refresh());
        }
        let mut key_context = gpui::KeyContext::new_with_defaults();
        key_context.add(SEARCH_CONTEXT);
        if frame.own_window {
            key_context.add(WINDOW_CONTEXT);
        }
        div()
            .id("admin-center")
            .debug_selector(|| "admin-center".into())
            .key_context(key_context)
            .capture_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, _, cx| {
                if this.armed.is_some() && ev.keystroke.key == "tab" {
                    this.disarm(cx);
                }
            }))
            .capture_action(
                cx.listener(|this, _: &gpui_component::input::Escape, window, cx| {
                    if this.input_is_composing(window, cx) {
                        window.prevent_default();
                        return;
                    }
                    if this.schedule_modal.is_some() {
                        this.close_schedule_modal(cx);
                        cx.stop_propagation();
                        return;
                    }
                    if this.antigravity.has_own_running_sign_in() || this.antigravity.sign_in_busy {
                        this.cancel_antigravity_sign_in(cx);
                        window.focus(&this.focus, cx);
                        cx.stop_propagation();
                        return;
                    }
                    if this.removing.take().is_some() {
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    if this.armed.is_some() {
                        this.disarm(cx);
                        cx.stop_propagation();
                        return;
                    }
                    let handled = if this.rename.take().is_some() {
                        if let Some(focus) = this.rename_return_focus.take() {
                            window.focus(&focus, cx);
                        }
                        true
                    } else if this.cancel_shortcut_conflict(window, cx) {
                        true
                    } else if this.ssh_keygen_confirm_host.take().is_some() {
                        window.focus(&this.focus, cx);
                        true
                    } else if this.editing_ssh_host_id().is_some() {
                        this.cancel_edit_ssh_host(window, cx);
                        window.focus(&this.focus, cx);
                        true
                    } else {
                        this.quick_input_focused(window, cx)
                            && this.cancel_quick_command_edit(window, cx)
                    };
                    if handled {
                        cx.stop_propagation();
                        cx.notify();
                    } else {
                        cx.propagate();
                    }
                }),
            )
            .when(!has_modal, |d| crate::ui::modal_focus_scope(d, &self.focus))
            .when(has_modal, |d| d.track_focus(&self.focus))
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| {
                this.focus_search(window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseSettingsWindow, window, cx| {
                if this.shortcuts.target.is_none() {
                    close_settings_page_for(Some(cx.entity_id()), window, cx);
                }
            }))
            .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, window, cx| {
                if this.handle_voice_shortcut_key(ev, cx) {
                    cx.stop_propagation();
                    return;
                }
                if ev.keystroke.key == "escape"
                    && (window.default_prevented() || this.input_is_composing(window, cx))
                {
                    return;
                }
                if ev.keystroke.key == "escape" {
                    // Foreground modals always take Escape precedence over background inline states.
                    if this.schedule_modal.is_some() {
                        this.close_schedule_modal(cx);
                        cx.stop_propagation();
                        return;
                    }
                    // 계정 제거 확인 대화상자가 열려 있으면 Esc는 그것만 닫는다(OWE-719).
                    if this.removing.is_some() {
                        this.removing = None;
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    if this.antigravity.has_own_running_sign_in() || this.antigravity.sign_in_busy {
                        this.cancel_antigravity_sign_in(cx);
                        window.focus(&this.focus, cx);
                        cx.stop_propagation();
                        return;
                    }
                    if this.rename.take().is_some() {
                        if let Some(focus) = this.rename_return_focus.take() {
                            window.focus(&focus, cx);
                        }
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    if this.cancel_shortcut_conflict(window, cx) {
                        cx.stop_propagation();
                        return;
                    }
                    if this.ssh_keygen_confirm_host.take().is_some() {
                        window.focus(&this.focus, cx);
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    if this.editing_ssh_host_id().is_some() {
                        this.cancel_edit_ssh_host(window, cx);
                        window.focus(&this.focus, cx);
                        cx.stop_propagation();
                        return;
                    }
                    if this.workspace_trust_confirm_pending {
                        this.workspace_trust_confirm_pending = false;
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                }
                // 포커스 이동(Tab)·Esc는 무장한 파괴적 버튼을 먼저 푼다(Esc는 창을 닫지 않고 해제만).
                if this.armed.is_some() && matches!(ev.keystroke.key.as_str(), "tab" | "escape") {
                    this.disarm(cx);
                    if ev.keystroke.key == "escape" {
                        cx.stop_propagation();
                        return;
                    }
                }
                if ev.keystroke.key == "escape"
                    && !ev.keystroke.modifiers.modified()
                    && cx
                        .try_global::<crate::updater::UpdateState>()
                        .is_some_and(|u| u.staged.is_some() && !u.card_collapsed)
                {
                    let mut u = cx
                        .try_global::<crate::updater::UpdateState>()
                        .cloned()
                        .unwrap_or_default();
                    u.card_collapsed = true;
                    cx.set_global(u);
                    cx.stop_propagation();
                    cx.refresh_windows();
                    cx.notify();
                    return;
                }
                if ev.keystroke.key == "escape"
                    && !ev.keystroke.modifiers.modified()
                    && this.tab == AdminTab::Shortcuts
                    && !this.shortcuts.search_query(cx).is_empty()
                    && this.shortcuts.target.is_none()
                {
                    this.shortcuts.clear_search(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                if ev.keystroke.key == "escape"
                    && !ev.keystroke.modifiers.modified()
                    && this.shortcuts.target.is_none()
                {
                    cx.stop_propagation();
                    if this.search_query(cx).is_empty() {
                        close_settings_page_for(Some(cx.entity_id()), window, cx);
                    } else {
                        this.clear_search(window, cx);
                    }
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(p.background)
            .text_color(p.foreground)
            .font_family(crate::ui::FONT_UI)
            .text_size(crate::ui::TEXT_MD)
            .children(self.render_remove_dialog(window, cx))
            .children(self.render_schedule_modal(window, cx))
            .map(|root| {
                if frame.compact {
                    root.child(band).child(navigation).child(main)
                } else {
                    root.child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .flex()
                            .child(navigation)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .h_full()
                                    .flex()
                                    .flex_col()
                                    .child(band)
                                    .child(main),
                            ),
                    )
                }
            })
            .into_any_element()
    }
}

pub mod child;
mod feedback;
pub mod install;
pub(crate) mod layout;
mod mobile;
mod plugins;
pub mod schedules;
mod search;
mod shortcuts;
pub mod space;
#[cfg(test)]
#[cfg(unix)]
mod tests;
mod voice;
#[cfg(test)]
mod host_fence_tests {
    use super::*;
    use gpui::{EntityInputHandler as _, TestAppContext};

    #[test]
    fn host_and_generation_fence_rejects_stale_or_wrong_host_replies() {
        let local = crate::hosts::HostId::Local;
        let studio = crate::hosts::HostId::Remote("studio".to_owned());
        assert!(accept_account_mutation_reply(&local, 3, &local, 3));
        assert!(!accept_account_mutation_reply(&studio, 3, &local, 3));
        assert!(!accept_account_mutation_reply(&local, 4, &local, 3));
    }

    #[test]
    fn window_style_and_chrome_translucent_follow_platform_and_classic_solid_rules() {
        let expected_default = if cfg!(target_os = "macos") {
            WindowStyle::Glass
        } else {
            WindowStyle::Classic
        };
        assert_eq!(default_window_style(), expected_default);
        assert_eq!(WindowStyle::default(), expected_default);
        assert_eq!(Settings::default().window_style, expected_default);
        assert!(chrome_translucent_for(WindowStyle::Glass, false));
        assert!(chrome_translucent_for(WindowStyle::Glass, true));
        assert!(!chrome_translucent_for(WindowStyle::Classic, false));
        assert!(!chrome_translucent_for(WindowStyle::Classic, true));
        assert!(effective_window_blur_for(WindowStyle::Glass, false));
        assert!(!effective_window_blur_for(WindowStyle::Classic, false));
        assert!(effective_window_blur_for(WindowStyle::Classic, true));
    }

    #[gpui::test]
    fn select_account_host_resets_pending_and_fences_stale_rule_completion(
        cx: &mut TestAppContext,
    ) {
        let dir = std::env::temp_dir().join(format!("krill-settings-fence-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let d = dir.clone();
        cx.update(|cx| {
            gpui_component::init(cx);
            init_at(Some(d), cx);
        });
        cx.run_until_parked();

        let (view, vcx) = cx.add_window_view(|_, cx| SettingsView::new(cx));
        let studio = crate::hosts::HostId::Remote("studio".to_owned());
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.account_rule_pending = true;
                v.account_rule_generation = 7;
                v.select_account_host(studio.clone(), cx);
                assert!(!v.account_rule_pending);
                assert_eq!(v.account_rule_generation, 8);

                // Stale local error from generation 7 must not overwrite active remote host.
                v.finish_account_rule_request_for(
                    &crate::hosts::HostId::Local,
                    7,
                    Err("stale local failure".to_owned()),
                    cx,
                );
                assert!(v.account_error.is_none());

                // Stale error matching generation 8? No, different host must also be ignored.
                v.finish_account_rule_request_for(
                    &crate::hosts::HostId::Local,
                    8,
                    Err("wrong host error".to_owned()),
                    cx,
                );
                assert!(v.account_error.is_none());

                // Matching host & generation records the error.
                v.finish_account_rule_request_for(
                    &studio,
                    8,
                    Err("current host error".to_owned()),
                    cx,
                );
                assert_eq!(v.account_error.as_deref(), Some("current host error"));
            });
        });
        std::fs::remove_dir_all(dir).ok();
    }

    #[gpui::test]
    fn settings_ime_preedit_blocks_rename_and_search_actions(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("krill-settings-ime-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let d = dir.clone();
        cx.update(|cx| {
            gpui_component::init(cx);
            init_at(Some(d), cx);
        });
        cx.run_until_parked();

        let (view, vcx) = cx.add_window_view(|_, cx| SettingsView::new(cx));
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                let rename_input = cx.new(|cx| gpui_component::input::InputState::new(window, cx));
                rename_input.update(cx, |input, cx| {
                    input.focus(window, cx);
                    input.replace_and_mark_text_in_range(None, "ㅎ", None, window, cx);
                });
                v.rename = Some(("acc-1".to_owned(), rename_input));
                assert!(v.input_is_composing(window, cx));
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.read_entity(&view, |v, _| {
            assert!(
                v.rename.is_some(),
                "IME preedit Escape must not cancel settings account rename"
            );
        });
        std::fs::remove_dir_all(dir).ok();
    }

    #[gpui::test]
    fn settings_ime_preedit_covers_shortcuts_search_and_all_textareas(cx: &mut TestAppContext) {
        let dir =
            std::env::temp_dir().join(format!("krill-settings-ime-all-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let d = dir.clone();
        cx.update(|cx| {
            gpui_component::init(cx);
            init_at(Some(d), cx);
        });
        cx.run_until_parked();

        let (view, vcx) = cx.add_window_view(|_, cx| SettingsView::new(cx));

        // 1. Shortcuts search input: composing must be detected and Escape must not clear search.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_tab(AdminTab::Shortcuts, cx);
            });
            window.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                let search_input = v.shortcuts.search.as_ref().unwrap().0.clone();
                search_input.update(cx, |input, cx| {
                    input.set_value("zoom", window, cx);
                    input.focus(window, cx);
                    input.replace_and_mark_text_in_range(None, "ㅎ", None, window, cx);
                });
                assert!(
                    v.input_is_composing(window, cx),
                    "shortcuts.search preedit must be detected"
                );
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.read_entity(&view, |v, cx| {
            assert!(
                !v.shortcuts.search_query(cx).is_empty(),
                "IME preedit Escape in shortcuts search must not clear query"
            );
        });

        // 2-5. All four TextareaState fields must be checked by input_is_composing.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                if let Some((search_input, _)) = &v.shortcuts.search {
                    search_input.update(cx, |input, cx| input.unmark_text(window, cx));
                }
                let mk_input = |window: &mut Window, cx: &mut Context<SettingsView>| {
                    cx.new(|cx| gpui_component::input::InputState::new(window, cx))
                };
                let mk_textarea = |window: &mut Window, cx: &mut Context<SettingsView>| {
                    cx.new(|cx| gpui_component::input::TextareaState::new(window, cx))
                };

                // feedback_input
                let fb = mk_textarea(window, cx);
                v.feedback_input = Some(fb.clone());
                fb.update(cx, |ta, cx| {
                    ta.focus(window, cx);
                    ta.replace_and_mark_text_in_range(None, "ㅎ", None, window, cx);
                });
                assert!(
                    v.input_is_composing(window, cx),
                    "feedback_input preedit must be detected"
                );
                fb.update(cx, |ta, cx| ta.unmark_text(window, cx));
                assert!(!v.input_is_composing(window, cx));

                // agent_edits[*].env
                let agent_env = mk_textarea(window, cx);
                v.agent_edits.insert(
                    "claude".into(),
                    AgentEdit {
                        cmd: mk_input(window, cx),
                        args: mk_input(window, cx),
                        env: agent_env.clone(),
                        status: None,
                    },
                );
                agent_env.update(cx, |ta, cx| {
                    ta.focus(window, cx);
                    ta.replace_and_mark_text_in_range(None, "ㅎ", None, window, cx);
                });
                assert!(
                    v.input_is_composing(window, cx),
                    "agent_edits.env preedit must be detected"
                );
                agent_env.update(cx, |ta, cx| ta.unmark_text(window, cx));
                assert!(!v.input_is_composing(window, cx));

                // custom_agent_form.env
                let custom_env = mk_textarea(window, cx);
                v.custom_agent_form = Some(CustomAgentForm {
                    id: mk_input(window, cx),
                    name: mk_input(window, cx),
                    command: mk_input(window, cx),
                    env: custom_env.clone(),
                    status: None,
                });
                custom_env.update(cx, |ta, cx| {
                    ta.focus(window, cx);
                    ta.replace_and_mark_text_in_range(None, "ㅎ", None, window, cx);
                });
                assert!(
                    v.input_is_composing(window, cx),
                    "custom_agent_form.env preedit must be detected"
                );
                custom_env.update(cx, |ta, cx| ta.unmark_text(window, cx));
                assert!(!v.input_is_composing(window, cx));

                // schedule_modal.prompt
                let prompt = mk_textarea(window, cx);
                v.schedule_modal = Some(schedules::ScheduleModal {
                    editing_id: None,
                    id: mk_input(window, cx),
                    cron: mk_input(window, cx),
                    cwd: mk_input(window, cx),
                    command: mk_input(window, cx),
                    prompt: prompt.clone(),
                    name: mk_input(window, cx),
                    extra_args: mk_input(window, cx),
                    precheck_timeout: mk_input(window, cx),
                    base_branch: mk_input(window, cx),
                    grace: mk_input(window, cx),
                    agent: None,
                    reuse_session: false,
                    preset: krill_proto::schedule::classify_schedule("0 9 * * *").preset,
                    subscriptions: Vec::new(),
                    precheck: mk_input(window, cx),
                    workspace_mode: krill_proto::schedule::WorkspaceMode::Reuse,
                    enabled: true,
                    triggers: Vec::new(),
                    once: None,
                    created_at_ms: None,
                    error: None,
                });
                prompt.update(cx, |ta, cx| {
                    ta.focus(window, cx);
                    ta.replace_and_mark_text_in_range(None, "ㅎ", None, window, cx);
                });
                assert!(
                    v.input_is_composing(window, cx),
                    "schedule_modal.prompt preedit must be detected"
                );
                prompt.update(cx, |ta, cx| ta.unmark_text(window, cx));
                assert!(!v.input_is_composing(window, cx));

                // UI-14: voice.word_input preedit must be detected.
                let word_input = mk_input(window, cx);
                v.voice.word_input = Some(word_input.clone());
                word_input.update(cx, |input, cx| {
                    input.focus(window, cx);
                    input.replace_and_mark_text_in_range(None, "ㅎ", None, window, cx);
                });
                assert!(
                    v.input_is_composing(window, cx),
                    "voice.word_input preedit must be detected"
                );
                word_input.update(cx, |input, cx| input.unmark_text(window, cx));
                assert!(!v.input_is_composing(window, cx));
            });
        });

        // UI-14: PairingView (Machines -> Add another computer) client inputs preedit must be detected.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_tab(AdminTab::Machines, cx);
            });
            window.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                let pairing = v
                    .remote_krill
                    .clone()
                    .expect("Machines tab must initialize PairingView");
                let handles = pairing.read(cx).client_input_handles(cx);
                for input in handles {
                    input.update(cx, |input, cx| {
                        input.focus(window, cx);
                        input.replace_and_mark_text_in_range(None, "ㅎ", None, window, cx);
                    });
                    assert!(
                        v.input_is_composing(window, cx),
                        "PairingView client input preedit must be detected"
                    );
                    input.update(cx, |input, cx| input.unmark_text(window, cx));
                    assert!(!v.input_is_composing(window, cx));
                }
            });
        });

        std::fs::remove_dir_all(dir).ok();
    }

    #[gpui::test]
    fn escape_clears_settings_search_when_focus_outside_input_then_closes(cx: &mut TestAppContext) {
        let dir =
            std::env::temp_dir().join(format!("krill-settings-esc-search-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let d = dir.clone();
        let closed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let closed_cb = std::sync::Arc::clone(&closed);
        cx.update(|cx| {
            gpui_component::init(cx);
            init_at(Some(d), cx);
            register_host(cx, move |cmd, _| {
                if matches!(cmd, HostCommand::Close { .. }) {
                    closed_cb.store(true, std::sync::atomic::Ordering::Release);
                    return Some(true);
                }
                Some(false)
            });
        });
        cx.run_until_parked();

        let (view, vcx) = cx.add_window_view(|_, cx| SettingsView::new(cx));
        vcx.run_until_parked();

        // Populate search query, then move focus outside search_input onto the page root focus.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                let search = v.search.as_ref().expect("settings search input").0.clone();
                search.update(cx, |s, cx| s.set_value("theme", window, cx));
                window.focus(&v.focus, cx);
                cx.notify();
            });
        });
        vcx.run_until_parked();
        vcx.read_entity(&view, |v, cx| {
            assert_eq!(v.search_query(cx), "theme");
        });

        // First Escape clears the non-empty search query without closing Settings.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.read_entity(&view, |v, cx| {
            assert!(
                v.search_query(cx).is_empty(),
                "first Escape with focus outside search_input must clear settings search query"
            );
        });
        assert!(
            !closed.load(std::sync::atomic::Ordering::Acquire),
            "first Escape must not close Settings while clearing search"
        );

        // Second Escape closes Settings now that search is empty.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        assert!(
            closed.load(std::sync::atomic::Ordering::Acquire),
            "second Escape must close Settings once search query is empty"
        );

        std::fs::remove_dir_all(dir).ok();
    }
}
mod updates;
#[cfg(test)]
mod v0334_tests;

pub fn usage_color(pct: u8, normal: gpui::Hsla, p: &crate::ui::Palette) -> gpui::Hsla {
    match usage_tone(pct) {
        UsageTone::Critical => p.destructive,
        UsageTone::Warn => p.warning,
        UsageTone::Normal => normal,
    }
}

/// 사용률 단계. 색 판정과 테스트가 공유한다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageTone {
    Normal,
    Warn,
    Critical,
}

#[must_use]
pub fn usage_tone(pct: u8) -> UsageTone {
    if pct >= krill_proto::usage::CRITICAL_PERCENT {
        UsageTone::Critical
    } else if pct >= krill_proto::usage::WARN_PERCENT {
        UsageTone::Warn
    } else {
        UsageTone::Normal
    }
}

fn textarea_is_composing(
    input: &gpui::Entity<gpui_component::input::TextareaState>,
    window: &mut Window,
    cx: &mut gpui::App,
) -> bool {
    use gpui::Focusable as _;
    input.update(cx, |input, cx| {
        input.focus_handle(cx).is_focused(window)
            && gpui::EntityInputHandler::marked_text_range(input, window, cx).is_some()
    })
}

fn accept_account_mutation_reply(
    current_host: &crate::hosts::HostId,
    current_gen: u64,
    req_host: &crate::hosts::HostId,
    req_gen: u64,
) -> bool {
    current_host == req_host && current_gen == req_gen
}
