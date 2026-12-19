//! Orca 수준 디자인 토큰 체계(OWE-575): 라이트/다크 색 팔레트, 타이포그래피, 간격·반경, 창 크롬 상수.
//!
//! 색 토큰과 치수 체계는 `.ref/orca/src/renderer/src/assets/main.css` (`:root` / `.dark`) 및
//! `.ref/orca/src/shared/terminal-themes/defaults.ts`에서 가져와 순수 Rust/gpui 상수로 옮겼다.
//! 출처·저작권: Copyright (c) 2026 Lovecast Inc. (MIT License, `.ref/orca/LICENSE`).

use gpui::{App, Hsla, Pixels, Point, Rems, SharedString, TitlebarOptions, point, px, rems};
use gpui_component::{ActiveTheme as _, Theme, ThemeMode};
use krill_proto::control::AgentState;
use krill_proto::theme::{Rgb, Theme as TerminalTheme};
use serde::{Deserialize, Serialize};

use super::app_themes::{
    AMETHYST, CELADON, DUSK, GLACIER, GRAPHITE, LIMESTONE, MIDNIGHT, MOCHA, MOONLIGHT, PEAT, PINE,
    ROSE_PINE, TOKYO_NIGHT, TRENCH,
};

/// UI 크롬(사이드바·탭 바·패널·대화상자·상태 바) 기본 산세리프 글꼴.
/// `gpui-component`가 macOS에서 SF Pro(`.AppleSystemUIFont`)로 해석한다.
pub const FONT_UI: &str = ".SystemUIFont";

/// 터미널 격자·코드·Diff hunk·경로·단축키 배지 전용 고정폭 글꼴.
#[cfg(target_os = "macos")]
pub const FONT_MONO: &str = "Menlo";
/// Windows는 모든 버전에 있는 Consolas(Cascadia Mono는 Windows 10에 없을 수 있고, 없는 이름이면 gpui가 비고정폭 시스템
/// 글꼴로 떨어진다). 한글처럼 없는 글리프는 DirectWrite 시스템 폴백(맑은 고딕)이 채운다(OWE-828 실측).
#[cfg(windows)]
pub const FONT_MONO: &str = "Consolas";
/// Linux는 fontconfig의 표준 고정폭 별칭 `"monospace"`를 써서 비고정폭 산세리프 폴백을 막는다.
#[cfg(not(any(target_os = "macos", windows)))]
pub const FONT_MONO: &str = "monospace";

/// 글자 크기 단계(Orca `text-[10px]` ~ `text-2xl` 대응, 창의 `rem_size`/줌을 따른다).
pub const TEXT_3XS: Rems = rems(10. / 16.);
pub const TEXT_2XS: Rems = rems(10. / 16.);
pub const TEXT_XS: Rems = rems(11. / 16.);
pub const TEXT_SM: Rems = rems(12. / 16.);
pub const TEXT_DETAIL: Rems = rems(12.5 / 16.);
pub const TEXT_MD: Rems = rems(13. / 16.);
pub const TEXT_LG: Rems = rems(14. / 16.);
/// Orca `text-[15px]`: 봇 항목 상세 제목·모달 부제목.
pub const TEXT_HEADING: Rems = rems(15. / 16.);
/// Orca `text-lg`(18px): 새 봇 대화상자 제목.
pub const TEXT_XL: Rems = rems(18. / 16.);
/// Orca `text-2xl`(24px): 새 봇 이름 입력처럼 한 화면의 주인공 입력.
pub const TEXT_2XL: Rems = rems(24. / 16.);

/// 모서리 반경 단계(Orca `--radius: 0.625rem` = 10px 기준).
pub const RADIUS_XS: Pixels = px(4.);
pub const RADIUS_SM: Pixels = px(6.);
pub const RADIUS_MD: Pixels = px(8.);
pub const RADIUS_LG: Pixels = px(10.);
pub const RADIUS_XL: Pixels = px(14.);

/// 기본 간격 단계(4px 격자).
pub const SPACE_1: Pixels = px(4.);
pub const SPACE_2: Pixels = px(8.);
pub const SPACE_3: Pixels = px(12.);
pub const SPACE_4: Pixels = px(16.);

/// 투명 타이틀바 높이(Orca `h-[36px]`).
pub const TITLEBAR_HEIGHT: Pixels = px(36.);
/// macOS 신호등(닫기·최소화·전체화면) 위치 inset.
pub const TRAFFIC_LIGHT_INSET: Point<Pixels> = point(px(12.), px(10.));
/// 신호등 오른쪽에 오는 타이틀바 첫 컨트롤의 왼쪽 여백(Orca `pl-20` 대응). 신호등이 없는 OS는 기본 간격만 둔다.
pub const TRAFFIC_LIGHT_PAD: Pixels = if cfg!(target_os = "macos") {
    px(78.)
} else {
    SPACE_2
};

/// 창 제목 표시줄(OWE-834). macOS는 투명 제목 표시줄 위에 신호등을 띄우고 앱이 상단 막대를 그린다. 그 밖의 OS는 OS 기본
/// 제목 표시줄을 쓴다 — 최소화·최대화·닫기 버튼, 드래그, 더블클릭 최대화, 스냅 레이아웃을 OS가 맡는다.
pub fn titlebar(title: impl Into<SharedString>) -> TitlebarOptions {
    TitlebarOptions {
        title: Some(title.into()),
        appears_transparent: cfg!(target_os = "macos"),
        traffic_light_position: cfg!(target_os = "macos").then_some(TRAFFIC_LIGHT_INSET),
    }
}

/// macOS 투명 제목 표시줄을 쓰는 창은 앱이 직접 드래그(`Window::start_window_move`)와
/// 더블클릭(`Window::titlebar_double_click`)을 처리한다. `AppKit`이 제목 표시줄 클릭을
/// 시스템 드래그/더블클릭으로 가로채 지연·중복 실행하지 않도록 `app_owns_titlebar_drag`를 켠다.
pub const APP_OWNS_TITLEBAR_DRAG: bool = cfg!(target_os = "macos");
/// 탭 바 높이(1단 통합 상단 바와 동일하게 36px).
pub const TAB_BAR_HEIGHT: Pixels = px(36.);
/// Orca 탭 너비(`tab-width-rules.ts`: 기본 180px·넓은 화면 220px·최소 72px).
/// `gpui-component` `TabBar`의 `max_width`는 탭당 최대라 넓은 화면 값(220px)을 쓴다.
/// 내용 기반 너비라 한 탭 제목이 바뀌면 다른 탭 너비도 바뀐다(Orca는 고정폭) — API에 탭당 고정폭이 없어 고정하지 못한다.
pub const TAB_MAX_WIDTH: Pixels = px(220.);
/// 탭 최소 폭: 짧은 제목도 탭 모양을 유지한다. Orca는 고정폭 180px(창 1280px 미만)이지만 Krill은 넘치면
/// 줄이지 않고 스크롤하므로, 1200px 창에서 탭이 몇 개 더 보이도록 그보다 작게 둔다.
pub const TAB_MIN_WIDTH: Pixels = px(120.);
/// 비활성 탭 앞부분(에이전트 아이콘·상태 점) 투명도(Orca 비활성 `opacity-70`).
pub const TAB_INACTIVE_OPACITY: f32 = 0.7;
/// 탭·사이드바 상태 점 지름(Orca `size-1.5`).
pub const STATE_DOT: Pixels = px(6.);
/// 미확인 완료 벨·점 색(Orca `amber-500`, OWE-662).
pub const AGENT_UNREAD: Hsla = hex(0x00f5_9e0b);
/// 모달 대화상자 스크림 배경(Orca `DialogOverlay` `bg-black/55`).
pub const MODAL_BACKDROP: Hsla = hexa(0x0000_0000, 0.55);
/// QR 코드 밝은 칸·어두운 칸. 테마와 무관하게 고정해야 카메라가 읽는다(M9 모바일 페어링).
pub const QR_LIGHT: Hsla = hex(0x00ff_ffff);
pub const QR_DARK: Hsla = hex(0x0000_0000);
/// 완전 투명(유휴 행 테두리·겹침 마스크 등). 생 `gpui::transparent_black()` 대신 사용한다.
pub const TRANSPARENT: Hsla = hexa(0x0000_0000, 0.0);

/// Pipito 스타일 하단 음성 플로팅 필 전용 다크 캡슐 토큰(테마와 무관하게 Pipito 오버레이 정체성 유지).
pub const VOICE_PILL_BG: Hsla = hex(0x0000_0000);
pub const VOICE_PILL_FG: Hsla = hex(0x00ff_ffff);
pub const VOICE_PILL_BORDER: Hsla = hexa(0x00ff_ffff, 0.14);
pub const VOICE_PILL_RED: Hsla = hex(0x00ff_453a);
pub const VOICE_PILL_FAIL_TEXT: Hsla = hex(0x00ff_8982);
pub const VOICE_PILL_JADE: Hsla = hex(0x003c_c7a4);
pub const VOICE_PILL_JADE_SOFT: Hsla = hex(0x00a8_f0de);
pub const VOICE_PILL_DONE_BORDER: Hsla = hexa(0x003c_c7a4, 0.65);
pub const VOICE_PILL_CANCEL_BORDER: Hsla = hexa(0x00ff_ffff, 0.28);
pub const VOICE_PILL_FAIL_BORDER: Hsla = hexa(0x00ff_453a, 0.70);
pub const VOICE_PILL_CONTROL_BG: Hsla = hexa(0x00ff_ffff, 0.14);
pub const VOICE_PILL_CONTROL_HOVER: Hsla = hexa(0x00ff_ffff, 0.24);

/// 완전 투명을 돌려준다. `gpui::transparent_black()` 직접 호출 대신 사용한다.
#[must_use]
pub const fn transparent() -> Hsla {
    TRANSPARENT
}
/// 사이드바 헤더 높이(Orca `h-8`).
pub const SIDEBAR_HEADER_HEIGHT: Pixels = px(32.);
/// 사이드바 빈 상태 상하 여백(Orca `py-6`).
pub const SIDEBAR_EMPTY_PY: Pixels = px(24.);
/// 터미널 영역을 넓히는 하단 상태 바 높이(20px).
pub const STATUS_BAR_HEIGHT: Pixels = px(20.);
/// 하단 상태 바 버튼 높이(18px, 바 안에 위아래 여유를 둔다).
pub const STATUS_BAR_BUTTON_HEIGHT: Pixels = px(18.);
/// Space reserved for status actions, refresh, gaps and window padding at 100% UI zoom.
pub const STATUS_USAGE_CONTROLS_WIDTH: Pixels = px(480.);
/// Budget per expanded provider, including both usage windows and reset countdowns.
pub const STATUS_USAGE_PROVIDER_WIDTH: Pixels = px(280.);
/// Maximum account popup body height; long local/remote lists scroll inside it.
pub const STATUS_PROVIDER_BODY_MAX_HEIGHT: Pixels = px(320.);
/// Header/action space reserved before fitting the account body, scaled with UI zoom.
pub const STATUS_PROVIDER_CHROME_RESERVE: Rems = rems(16.);
/// 사이드바 세션 행 높이(32px, `sidebar::ROW_HEIGHT` 정본).
pub const SIDEBAR_ROW_HEIGHT: Pixels = px(32.);
/// 우측 패널 파일·검색 행 높이(26px, `diff::explorer::ROW_HEIGHT` 정본).
pub const PANEL_ROW_HEIGHT: Pixels = px(26.);
/// 우측 패널 탭 높이(24px, `diff::search::ROW_HEIGHT` 정본).
pub const PANEL_TAB_HEIGHT: Pixels = px(24.);
/// 분할 창 헤더 높이(26px).
pub const PANE_HEADER_HEIGHT: Pixels = px(26.);
pub const PANE_GAP: Pixels = px(6.);
/// Matches `RADIUS_SM - 1px` because gpui's `overflow_hidden` clips only to an axis-aligned box,
/// so opaque edge-touching children round their own corners to stay inside the 1px card border.
pub const PANE_CARD_INNER_RADIUS: Pixels = px(5.);
pub const SPLIT_GUTTER_PILL_THICKNESS: Pixels = px(2.);
pub const SPLIT_GUTTER_PILL_LENGTH: Pixels = px(24.);
/// 워크트리 상태 요약 에이전트 아이콘 타일 크기(15px, `ui::status::summary_element` 전용).
pub const STATUS_GROUP_ICON: Pixels = px(15.);
/// 상태 요약 에이전트 아이콘 사이 간격(2px).
pub const STATUS_GROUP_GAP: Pixels = px(2.);
/// 창 가운데 모달 대화상자 기본 너비(Orca `DialogContent` `sm:max-w-lg` = 512px).
pub const DIALOG_WIDTH: Pixels = px(512.);
/// 설정 내 넓은 모달 대화상자 너비(공간 관리 정리 미리보기 등, 640px).
pub const SETTINGS_MODAL_WIDTH: Pixels = px(640.);
/// 설정 화면 왼쪽 탭 탐색 열 고정 너비(248px).
pub const SETTINGS_NAV_WIDTH: Pixels = px(248.);
/// 모달이 좁을 때의 설정 왼쪽 탐색 열 너비(줌 100%에서 168px). UI 줌을 따라 탭 이름이 덜 잘린다.
pub const SETTINGS_NAV_WIDTH_NARROW: Rems = rems(10.5);
/// 설정 본문 위 머리 띠 높이(44px).
pub const SETTINGS_BAND_HEIGHT: Pixels = px(44.);
/// 모달이 좁을 때의 설정 머리 띠 높이(40px).
pub const SETTINGS_BAND_HEIGHT_NARROW: Pixels = px(40.);
/// 설정 화면 오른쪽 본문 열 최대 너비(1120px, 창 너비에 맞춰 유동 확장하되 초대형 모니터에서 과도한 행 길이 방지, OWE-793).
pub const SETTINGS_CONTENT_MAX_WIDTH: Pixels = px(1120.);

/// Orca `--chat-content-max-width`: transcript and composer share a readable column.
pub const CHAT_CONTENT_MAX_WIDTH: Rems = rems(46.);
/// 토글 스위치 트랙 너비(Orca `Switch` `w-8` = 32px).
pub const SWITCH_WIDTH: Pixels = px(32.);
/// 토글 스위치 트랙 높이(Orca `Switch` `h-[18px]` = 18px).
pub const SWITCH_HEIGHT: Pixels = px(18.);
/// 토글 스위치 원형 썸 지름(Orca `Switch` 썸 `size-3.5` = 14px).
pub const SWITCH_THUMB: Pixels = px(14.);
/// 콤팩트 토글 스위치 치수(Orca `Switch size="sm"` `w-6 h-3.5` / `size-2.5`).
pub const SWITCH_COMPACT_WIDTH: Pixels = px(24.);
pub const SWITCH_COMPACT_HEIGHT: Pixels = px(14.);
pub const SWITCH_COMPACT_THUMB: Pixels = px(10.);
/// 상단 Jump/커맨드 팔레트 기본 너비(Orca `WorktreeJumpPalette` `w-[900px]` 대응).
pub const COMMAND_PALETTE_WIDTH: Pixels = px(900.);

/// MK-098 팝아웃 기본 크기. 두 번째 창의 drawable 예산을 제한한다.
pub const FLOATING_SIZE: gpui::Size<Pixels> = gpui::Size {
    width: px(640.),
    height: px(400.),
};
pub const DASHBOARD_SIZE: gpui::Size<Pixels> = gpui::Size {
    width: px(1800.),
    height: px(1100.),
};
/// 좁은 창에서도 대시보드 카드를 읽을 수 있게 유지하는 레인 최소 폭.
pub const DASHBOARD_LANE_MIN_WIDTH: Pixels = px(240.);

/// 분할선 마우스 드래그 잡는 폭(pt). 시각적 선은 1pt로 그린다.
pub const DIVIDER_HIT_PX: Pixels = px(5.);

/// 0..=255 RGBA 바이트를 `Hsla` 상수로 변환한다.
pub(super) const fn rgba_bytes(red: u8, green: u8, blue: u8, alpha: u8) -> Hsla {
    let max_u8 = if red >= green && red >= blue {
        red
    } else if green >= blue {
        green
    } else {
        blue
    };
    let min_u8 = if red <= green && red <= blue {
        red
    } else if green <= blue {
        green
    } else {
        blue
    };
    let rf = red as f32 / 255.0;
    let gf = green as f32 / 255.0;
    let bf = blue as f32 / 255.0;
    let af = alpha as f32 / 255.0;
    let max = max_u8 as f32 / 255.0;
    let min = min_u8 as f32 / 255.0;
    let lightness = f32::midpoint(max, min);
    if max_u8 == min_u8 {
        return gpui::hsla(0.0, 0.0, lightness, af);
    }
    let delta = max - min;
    let sat = if lightness > 0.5 {
        delta / (2.0 - max - min)
    } else {
        delta / (max + min)
    };
    let mut hue = if max_u8 == red {
        (gf - bf) / delta + if gf < bf { 6.0 } else { 0.0 }
    } else if max_u8 == green {
        (bf - rf) / delta + 2.0
    } else {
        (rf - gf) / delta + 4.0
    };
    hue /= 6.0;
    gpui::hsla(hue, sat, lightness, af)
}

/// Orca 새 봇 배경 견본(마스코트 뒤 정사각 배경색). 첫 칸 Sky가 기본값이며 저장하지 않는다.
pub const BOT_AVATAR_BACKGROUNDS: [(u32, &str); 11] = [
    (0x00b3_dbf4, "Sky"),
    (0x00ff_ffff, "White"),
    (0x00c9_b8e8, "Lavender"),
    (0x00f4_c4cf, "Pink"),
    (0x00f8_cfa8, "Peach"),
    (0x00f6_e3a1, "Butter"),
    (0x00c5_dfb5, "Sage"),
    (0x00b5_e3d8, "Mint"),
    (0x008f_a3b8, "Slate"),
    (0x003a_3f4b, "Graphite"),
    (0x001f_2126, "Ink"),
];

/// 봇 아바타 배경 견본 색. 견본 색은 테마와 무관한 사용자 데이터라 팔레트 밖에 둔다.
#[must_use]
pub const fn bot_avatar_background(rgb: u32) -> Hsla {
    hex(rgb)
}

/// 새 봇 대화상자 상단의 부드러운 색 띠 그라데이션(Orca `--new-bot-band`).
#[must_use]
pub fn new_bot_band_fill(rgb: u32, dark: bool) -> gpui::Background {
    let base = hex(rgb);
    let alpha = if dark { 0.26 } else { 0.46 };
    gpui::linear_gradient(
        180.,
        gpui::linear_color_stop(base.opacity(alpha), 0.),
        gpui::linear_color_stop(base.opacity(0.0), 1.),
    )
}

/// 24비트 RGB 정수(`0x00RR_GGBB`)를 불투명 [`Hsla`]로 바꾼다.
pub const fn hex(rgb: u32) -> Hsla {
    rgba_bytes(
        ((rgb >> 16) & 0xff) as u8,
        ((rgb >> 8) & 0xff) as u8,
        (rgb & 0xff) as u8,
        0xff,
    )
}

/// 24비트 RGB 정수(`0x00RR_GGBB`)에 투명도 `alpha`(0.0..=1.0)를 입힌 [`Hsla`]를 만든다.
pub const fn hexa(rgb: u32, alpha: f32) -> Hsla {
    let mut c = hex(rgb);
    c.a = alpha;
    c
}

pub(super) const fn term_rgb(r: u8, g: u8, b: u8) -> Rgb {
    Rgb { r, g, b }
}

/// 시맨틱 색 토큰. 이름·역할은 Orca `.ref/orca/src/renderer/src/assets/main.css`를 따르고, 무채색 크롬 값과 `preserve`는 Krill 고유다.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    pub background: Hsla,
    pub editor_surface: Hsla,
    pub foreground: Hsla,
    pub card: Hsla,
    pub card_foreground: Hsla,
    pub popover: Hsla,
    pub popover_foreground: Hsla,
    pub primary: Hsla,
    pub primary_foreground: Hsla,
    pub secondary: Hsla,
    pub secondary_foreground: Hsla,
    pub muted: Hsla,
    pub muted_foreground: Hsla,
    pub accent: Hsla,
    pub accent_foreground: Hsla,
    pub destructive: Hsla,
    pub destructive_foreground: Hsla,
    pub border: Hsla,
    pub input: Hsla,
    pub ring: Hsla,
    pub sidebar: Hsla,
    pub sidebar_foreground: Hsla,
    pub sidebar_primary: Hsla,
    pub sidebar_primary_foreground: Hsla,
    pub sidebar_accent: Hsla,
    pub sidebar_accent_foreground: Hsla,
    pub sidebar_border: Hsla,
    pub sidebar_ring: Hsla,
    pub worktree_sidebar: Hsla,
    pub worktree_sidebar_foreground: Hsla,
    pub worktree_sidebar_accent: Hsla,
    pub worktree_sidebar_border: Hsla,
    pub success: Hsla,
    pub warning: Hsla,
    pub warning_foreground: Hsla,
    pub agent_question: Hsla,
    pub unread: Hsla,
    pub preserve: Hsla,
    pub split_divider: Hsla,
    pub split_divider_strong: Hsla,
}

/// sRGB 공간에서 `fg`를 `pct`(0.0..=1.0) 비율로 `bg`와 섞는다(CSS `color-mix(in srgb, fg P%, bg)` 대응).
#[must_use]
pub fn color_mix(fg: Hsla, pct: f32, bg: Hsla) -> Hsla {
    let fg = fg.to_rgb();
    let bg = bg.to_rgb();
    let t = pct.clamp(0.0, 1.0);
    Hsla::from(gpui::Rgba {
        r: fg.r * t + bg.r * (1.0 - t),
        g: fg.g * t + bg.g * (1.0 - t),
        b: fg.b * t + bg.b * (1.0 - t),
        a: fg.a * t + bg.a * (1.0 - t),
    })
}

impl Palette {
    /// 어두운 팔레트인지 여부.
    #[must_use]
    pub const fn is_dark(&self) -> bool {
        self.background.l < 0.5
    }

    /// Orca `--chat-canvas`: 다크는 `color-mix(in srgb, foreground 5%, background)`(`#161616`), 라이트는 `background`.
    #[must_use]
    pub fn chat_canvas(&self) -> Hsla {
        if self.is_dark() {
            color_mix(self.foreground, 0.05, self.background)
        } else {
            self.background
        }
    }

    /// Orca `--chat-composer-surface`: 다크는 `color-mix(in srgb, foreground 4%, chat_canvas)`(`#1f1f1f`), 라이트는 `background`.
    #[must_use]
    pub fn chat_composer_surface(&self) -> Hsla {
        if self.is_dark() {
            color_mix(self.foreground, 0.04, self.chat_canvas())
        } else {
            self.background
        }
    }

    /// Orca `--chat-composer-border`: 다크 `foreground/9%`, 라이트 `foreground/11%`.
    #[must_use]
    pub fn chat_composer_border(&self) -> Hsla {
        self.foreground
            .opacity(if self.is_dark() { 0.09 } else { 0.11 })
    }

    /// Orca `--notice-surface` (`BotHomeBanner` 알약 등): 다크 `color-mix(in srgb, foreground 15%, card)`(`#383838`), 라이트 `card`.
    #[must_use]
    pub fn notice_surface(&self) -> Hsla {
        if self.is_dark() {
            color_mix(self.foreground, 0.15, self.card)
        } else {
            self.card
        }
    }

    /// Orca `--tab-bar` (`card` / `#171717`).
    #[must_use]
    pub const fn tab_bar(&self) -> Hsla {
        self.card
    }

    /// Orca `--tab-active`: 다크 `color-mix(in srgb, foreground 6%, card)`(`#242424`), 라이트 `background`.
    #[must_use]
    pub fn tab_active(&self) -> Hsla {
        if self.is_dark() {
            color_mix(self.foreground, 0.06, self.card)
        } else {
            self.background
        }
    }

    /// Orca `--tab-inactive`: 다크 `card`(`#171717`), 라이트 `color-mix(in srgb, foreground 4%, card)`(`#f5f5f5`).
    #[must_use]
    pub fn tab_inactive(&self) -> Hsla {
        if self.is_dark() {
            self.card
        } else {
            color_mix(self.foreground, 0.04, self.card)
        }
    }

    /// Orca `[data-worktree-card-active='primary']` 배경: 왼쪽 사이드바 위 선택 카드 표면.
    #[must_use]
    pub fn worktree_sidebar_active(&self) -> Hsla {
        if self.is_dark() {
            color_mix(self.foreground, 0.10, self.worktree_sidebar)
        } else {
            color_mix(self.background, 0.90, self.worktree_sidebar)
        }
    }

    /// Orca `[data-worktree-card-active='primary']` 테두리: 다크 `white/18%`, 라이트 `black/10%`.
    #[must_use]
    pub const fn worktree_sidebar_active_border(&self) -> Hsla {
        if self.is_dark() {
            hexa(0x00ff_ffff, 0.18)
        } else {
            hexa(0x0000_0000, 0.10)
        }
    }

    /// Orca `--theme-accent`: Home 탭 하단 2px 언더라인 등 강조 파랑(다크 `#4493f8`, 라이트 `#0969da`).
    #[must_use]
    pub const fn theme_accent(&self) -> Hsla {
        if self.is_dark() {
            hex(0x0044_93f8)
        } else {
            hex(0x0009_69da)
        }
    }

    /// Orca `--agent-working` (`#eab308` / `warning` 토큰).
    #[must_use]
    pub const fn agent_working(&self) -> Hsla {
        self.warning
    }
}

/// 라이트 팔레트. Orca 기본 라이트 모드(`:root`) 1:1 중립 팔레트(보조 글자·포커스 링은 WCAG 대비 충족).
pub const LIGHT: Palette = Palette {
    background: hex(0x00ff_ffff),
    editor_surface: hex(0x00ff_ffff),
    foreground: hex(0x000a_0a0a),
    card: hex(0x00ff_ffff),
    card_foreground: hex(0x000a_0a0a),
    popover: hex(0x00ff_ffff),
    popover_foreground: hex(0x000a_0a0a),
    primary: hex(0x0017_1717),
    primary_foreground: hex(0x00fa_fafa),
    secondary: hex(0x00f5_f5f5),
    secondary_foreground: hex(0x0017_1717),
    muted: hex(0x00f5_f5f5),
    // Orca `#737373`은 `#f5f5f5` 위 4.35:1이라 WCAG AA(4.5:1)에 맞춰 `#696969`(5.04:1)로 보정.
    muted_foreground: hex(0x0069_6969),
    accent: hex(0x00f5_f5f5),
    accent_foreground: hex(0x0017_1717),
    destructive: hex(0x00e4_0014),
    destructive_foreground: hex(0x00fa_fafa),
    border: hex(0x00e5_e5e5),
    input: hex(0x00e5_e5e5),
    // Orca `#a1a1a1`은 `#ffffff` 위 2.58:1이라 WCAG 비텍스트 대비(3.0:1)에 맞춰 중립 `#767676`(4.54:1)로 보정.
    ring: hex(0x0076_7676),
    sidebar: hex(0x00fa_fafa),
    sidebar_foreground: hex(0x000a_0a0a),
    sidebar_primary: hex(0x0017_1717),
    sidebar_primary_foreground: hex(0x00fa_fafa),
    sidebar_accent: hex(0x00f5_f5f5),
    sidebar_accent_foreground: hex(0x0017_1717),
    sidebar_border: hex(0x00e5_e5e5),
    sidebar_ring: hex(0x0076_7676),
    worktree_sidebar: hex(0x00f5_f5f5),
    worktree_sidebar_foreground: hex(0x000a_0a0a),
    worktree_sidebar_accent: hex(0x00ea_eaea),
    worktree_sidebar_border: hex(0x00e5_e5e5),
    success: hex(0x0014_7638),
    warning: hex(0x00a1_6207),
    warning_foreground: hex(0x00fa_fafa),
    agent_question: hex(0x00ea_580c),
    unread: hex(0x003b_82f6),
    // Krill 고유: 세션 보존·이어짐(데몬 재연결 중, 탭 밖 분리 세션). 상태색과 섞지 않는다.
    preserve: hex(0x0003_69a1),
    split_divider: hex(0x0086_8690),
    split_divider_strong: hex(0x0071_717a),
};

/// 다크 팔레트. Orca 다크 모드(`.dark`) 기반, 무채색 크롬은 Krill 심해 틴트(Orca 값에서 변경). 상태색은 Orca 값 그대로다.
pub const DARK: Palette = Palette {
    // Krill 심해 틴트(Orca 값에서 변경): background·card·popover·secondary·muted·accent·ring.
    background: hex(0x000b_0d13),
    editor_surface: hex(0x001e_1e1e),
    foreground: hex(0x00fa_fafa),
    card: hex(0x0016_1a24),
    card_foreground: hex(0x00fa_fafa),
    popover: hex(0x0016_1a24),
    popover_foreground: hex(0x00fa_fafa),
    primary: hex(0x00e5_e5e5),
    primary_foreground: hex(0x0017_1717),
    secondary: hex(0x001f_2430),
    secondary_foreground: hex(0x00fa_fafa),
    muted: hex(0x001f_2430),
    muted_foreground: hex(0x009a_a3b5),
    accent: hex(0x002a_3040),
    accent_foreground: hex(0x00fa_fafa),
    destructive: hex(0x00ff_6568),
    destructive_foreground: hex(0x0017_1717),
    border: hexa(0x00ff_ffff, 0.08),
    input: hexa(0x00ff_ffff, 0.15),
    ring: hex(0x007c_869c),
    // Krill 심해 틴트(Orca 값에서 변경): sidebar·worktree_sidebar 계열.
    sidebar: hex(0x0012_151d),
    sidebar_foreground: hex(0x00fa_fafa),
    sidebar_primary: hex(0x0014_47e6),
    sidebar_primary_foreground: hex(0x00fa_fafa),
    sidebar_accent: hex(0x0022_2836),
    sidebar_accent_foreground: hex(0x00fa_fafa),
    sidebar_border: hexa(0x00ff_ffff, 0.07),
    sidebar_ring: hex(0x007c_869c),
    worktree_sidebar: hex(0x0023_2836),
    worktree_sidebar_foreground: hex(0x00fa_fafa),
    worktree_sidebar_accent: hex(0x002e_3445),
    worktree_sidebar_border: hexa(0x00ff_ffff, 0.07),
    success: hex(0x0086_efac),
    warning: hex(0x00ea_b308),
    warning_foreground: hex(0x0017_1717),
    agent_question: hex(0x00f9_7316),
    unread: hex(0x0060_a5fa),
    // Krill 고유: 세션 보존·이어짐(데몬 재연결 중, 탭 밖 분리 세션). 상태색과 섞지 않는다.
    preserve: hex(0x007d_d3fc),
    split_divider: hex(0x0071_717a),
    split_divider_strong: hex(0x00a1_a1aa),
};

/// 다크 테마 `심연`: OLED 순수 검정과 무채색 크롬. 색은 상태색만 남긴다.
pub const ABYSS: Palette = Palette {
    background: hex(0x0000_0000),
    editor_surface: hex(0x000a_0a0a),
    foreground: hex(0x00ed_eded),
    card: hex(0x000e_0e0e),
    card_foreground: hex(0x00ed_eded),
    popover: hex(0x000e_0e0e),
    popover_foreground: hex(0x00ed_eded),
    primary: hex(0x00e5_e5e5),
    primary_foreground: hex(0x0017_1717),
    secondary: hex(0x001a_1a1a),
    secondary_foreground: hex(0x00ed_eded),
    muted: hex(0x001a_1a1a),
    muted_foreground: hex(0x008f_8f8f),
    accent: hex(0x001f_1f1f),
    accent_foreground: hex(0x00ed_eded),
    destructive: hex(0x00ff_6568),
    destructive_foreground: hex(0x0017_1717),
    border: hexa(0x00ff_ffff, 0.09),
    input: hexa(0x00ff_ffff, 0.15),
    ring: hex(0x007a_7a7a),
    sidebar: hex(0x0000_0000),
    sidebar_foreground: hex(0x00ed_eded),
    sidebar_primary: hex(0x0040_4040),
    sidebar_primary_foreground: hex(0x00fa_fafa),
    sidebar_accent: hex(0x001a_1a1a),
    sidebar_accent_foreground: hex(0x00ed_eded),
    sidebar_border: hexa(0x00ff_ffff, 0.08),
    sidebar_ring: hex(0x007a_7a7a),
    worktree_sidebar: hex(0x000f_0f0f),
    worktree_sidebar_foreground: hex(0x00ed_eded),
    worktree_sidebar_accent: hex(0x001c_1c1c),
    worktree_sidebar_border: hexa(0x00ff_ffff, 0.08),
    success: hex(0x004a_de80),
    warning: hex(0x00ea_b308),
    warning_foreground: hex(0x0017_1717),
    agent_question: hex(0x00fb_923c),
    unread: hex(0x0060_a5fa),
    preserve: hex(0x007d_d3fc),
    split_divider: hex(0x0052_525b),
    split_divider_strong: hex(0x00a1_a1aa),
};

/// 다크 테마 `조수`: 대비를 낮춘 청회색 슬레이트. 상태색도 채도를 낮춘다.
pub const TIDEPOOL: Palette = Palette {
    background: hex(0x001d_222c),
    editor_surface: hex(0x0023_2936),
    foreground: hex(0x00e5_e9f0),
    card: hex(0x0026_2c38),
    card_foreground: hex(0x00e5_e9f0),
    popover: hex(0x002a_3140),
    popover_foreground: hex(0x00e5_e9f0),
    primary: hex(0x00e5_e9f0),
    primary_foreground: hex(0x001d_222c),
    secondary: hex(0x002e_3545),
    secondary_foreground: hex(0x00e5_e9f0),
    muted: hex(0x002e_3545),
    muted_foreground: hex(0x00aa_b4c5),
    accent: hex(0x0038_4052),
    accent_foreground: hex(0x00e5_e9f0),
    destructive: hex(0x00d0_707a),
    destructive_foreground: hex(0x0017_1717),
    border: hexa(0x00ff_ffff, 0.07),
    input: hexa(0x00ff_ffff, 0.14),
    ring: hex(0x005e_81ac),
    sidebar: hex(0x0023_2935),
    sidebar_foreground: hex(0x00e5_e9f0),
    sidebar_primary: hex(0x003b_6391),
    sidebar_primary_foreground: hex(0x00fa_fafa),
    sidebar_accent: hex(0x0032_3a4b),
    sidebar_accent_foreground: hex(0x00e5_e9f0),
    sidebar_border: hexa(0x00ff_ffff, 0.06),
    sidebar_ring: hex(0x004c_566a),
    worktree_sidebar: hex(0x002a_3140),
    worktree_sidebar_foreground: hex(0x00e5_e9f0),
    worktree_sidebar_accent: hex(0x0034_3c4e),
    worktree_sidebar_border: hexa(0x00ff_ffff, 0.06),
    success: hex(0x00a3_be8c),
    warning: hex(0x00eb_cb8b),
    warning_foreground: hex(0x001d_222c),
    agent_question: hex(0x00d0_8770),
    unread: hex(0x0060_a5fa),
    preserve: hex(0x0088_c0d0),
    split_divider: hex(0x004c_566a),
    split_divider_strong: hex(0x007b_88a1),
};

/// 다크 테마 `발광`: 거의 검은 남색 위 시안 강조. 상태색은 밝은 발광색을 쓴다.
pub const GLOW: Palette = Palette {
    background: hex(0x0004_070e),
    editor_surface: hex(0x000a_1120),
    foreground: hex(0x00e6_f4ff),
    card: hex(0x000b_1220),
    card_foreground: hex(0x00e6_f4ff),
    popover: hex(0x000d_1526),
    popover_foreground: hex(0x00e6_f4ff),
    primary: hex(0x00df_eeff),
    primary_foreground: hex(0x000b_1220),
    secondary: hex(0x0011_1c30),
    secondary_foreground: hex(0x00e6_f4ff),
    muted: hex(0x0011_1c30),
    muted_foreground: hex(0x007f_9cb8),
    accent: hex(0x0016_263f),
    accent_foreground: hex(0x00e6_f4ff),
    destructive: hex(0x00ff_6b8b),
    destructive_foreground: hex(0x0004_070e),
    border: hexa(0x0050_c8ff, 0.10),
    input: hexa(0x0050_c8ff, 0.18),
    ring: hex(0x001f_a8b0),
    sidebar: hex(0x0006_0a13),
    sidebar_foreground: hex(0x00e6_f4ff),
    sidebar_primary: hex(0x000b_7f86),
    sidebar_primary_foreground: hex(0x00fa_fafa),
    sidebar_accent: hex(0x0010_203a),
    sidebar_accent_foreground: hex(0x00e6_f4ff),
    sidebar_border: hexa(0x0050_c8ff, 0.08),
    sidebar_ring: hex(0x001f_5c70),
    worktree_sidebar: hex(0x000c_1628),
    worktree_sidebar_foreground: hex(0x00e6_f4ff),
    worktree_sidebar_accent: hex(0x0013_2640),
    worktree_sidebar_border: hexa(0x0050_c8ff, 0.08),
    success: hex(0x0039_f5a8),
    warning: hex(0x00ff_d84d),
    warning_foreground: hex(0x0004_070e),
    agent_question: hex(0x00ff_8a3d),
    unread: hex(0x0060_a5fa),
    preserve: hex(0x007c_c4ff),
    split_divider: hex(0x001e_3a52),
    split_divider_strong: hex(0x003d_6b8a),
};

/// 라이트 테마 `종이`: 따뜻한 미색 바탕과 잉크색 글자.
pub const PAPER: Palette = Palette {
    background: hex(0x00f7_f4ee),
    editor_surface: hex(0x00fb_f9f4),
    foreground: hex(0x001f_1d1a),
    card: hex(0x00fb_f9f4),
    card_foreground: hex(0x001f_1d1a),
    popover: hex(0x00ff_fdf8),
    popover_foreground: hex(0x001f_1d1a),
    primary: hex(0x001f_1d1a),
    primary_foreground: hex(0x00fa_f7f0),
    secondary: hex(0x00ec_e6da),
    secondary_foreground: hex(0x001f_1d1a),
    muted: hex(0x00ec_e6da),
    muted_foreground: hex(0x005f_5a50),
    accent: hex(0x00e9_e3d6),
    accent_foreground: hex(0x001f_1d1a),
    destructive: hex(0x00c6_2828),
    destructive_foreground: hex(0x00fd_f3f2),
    border: hex(0x00e2_dccf),
    input: hex(0x00dd_d6c7),
    ring: hex(0x0075_6f63),
    sidebar: hex(0x00ef_ebe3),
    sidebar_foreground: hex(0x001f_1d1a),
    sidebar_primary: hex(0x001f_1d1a),
    sidebar_primary_foreground: hex(0x00fa_f7f0),
    sidebar_accent: hex(0x00e3_dccd),
    sidebar_accent_foreground: hex(0x001f_1d1a),
    sidebar_border: hex(0x00e2_dccf),
    sidebar_ring: hex(0x0075_6f63),
    worktree_sidebar: hex(0x00ea_e5da),
    worktree_sidebar_foreground: hex(0x001f_1d1a),
    worktree_sidebar_accent: hex(0x00e0_d9ca),
    worktree_sidebar_border: hex(0x00e2_dccf),
    success: hex(0x001f_7a45),
    warning: hex(0x0094_5804),
    warning_foreground: hex(0x00fa_fafa),
    agent_question: hex(0x00c2_410c),
    unread: hex(0x003b_82f6),
    preserve: hex(0x0003_69a1),
    split_divider: hex(0x008a_8474),
    split_divider_strong: hex(0x006f_6a60),
};

/// 다크 모드 앱 테마. 설정 `ui_theme_dark`에 저장한다.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DarkUiTheme {
    TokyoNight,
    Mocha,
    RosePine,
    Trench,
    Graphite,
    Pine,
    Amethyst,
    Peat,
    Dusk,
    Deep,
    Abyss,
    Tidepool,
    Glow,
    #[default]
    Midnight,
}

impl DarkUiTheme {
    pub const ALL: [Self; 14] = [
        Self::Midnight,
        Self::TokyoNight,
        Self::Mocha,
        Self::RosePine,
        Self::Trench,
        Self::Graphite,
        Self::Pine,
        Self::Amethyst,
        Self::Peat,
        Self::Dusk,
        Self::Deep,
        Self::Abyss,
        Self::Tidepool,
        Self::Glow,
    ];

    #[must_use]
    pub const fn palette(self) -> &'static Palette {
        match self {
            Self::TokyoNight => &TOKYO_NIGHT,
            Self::Mocha => &MOCHA,
            Self::RosePine => &ROSE_PINE,
            Self::Trench => &TRENCH,
            Self::Graphite => &GRAPHITE,
            Self::Pine => &PINE,
            Self::Amethyst => &AMETHYST,
            Self::Peat => &PEAT,
            Self::Dusk => &DUSK,
            Self::Deep => &DARK,
            Self::Abyss => &ABYSS,
            Self::Tidepool => &TIDEPOOL,
            Self::Glow => &GLOW,
            Self::Midnight => &MIDNIGHT,
        }
    }

    /// 설정 목록에 표시할 번역된 테마 이름.
    #[must_use]
    pub fn label(self) -> &'static str {
        use crate::i18n::catalog::settings as text;
        match self {
            Self::TokyoNight => text::UI_THEME_TOKYO_NIGHT.get(),
            Self::Mocha => text::UI_THEME_MOCHA.get(),
            Self::RosePine => text::UI_THEME_ROSE_PINE.get(),
            Self::Trench => text::UI_THEME_TRENCH.get(),
            Self::Graphite => text::UI_THEME_GRAPHITE.get(),
            Self::Pine => text::UI_THEME_PINE.get(),
            Self::Amethyst => text::UI_THEME_AMETHYST.get(),
            Self::Peat => text::UI_THEME_PEAT.get(),
            Self::Dusk => text::UI_THEME_DUSK.get(),
            Self::Deep => text::UI_THEME_DEEP.get(),
            Self::Abyss => text::UI_THEME_ABYSS.get(),
            Self::Tidepool => text::UI_THEME_TIDEPOOL.get(),
            Self::Glow => text::UI_THEME_GLOW.get(),
            Self::Midnight => text::UI_THEME_MIDNIGHT.get(),
        }
    }

    /// 이 테마와 짝인 내장 터미널 테마 이름.
    #[must_use]
    pub const fn terminal_theme_name(self) -> &'static str {
        match self {
            Self::TokyoNight => super::terminal_themes::DEFAULT_TERMINAL_THEME_DARK,
            Self::Mocha => super::terminal_themes::CATPPUCCIN_MOCHA,
            Self::RosePine => super::terminal_themes::ROSE_PINE,
            Self::Trench => super::terminal_themes::KRILL_TRENCH,
            Self::Graphite => super::terminal_themes::KRILL_GRAPHITE,
            Self::Pine => super::terminal_themes::KRILL_PINE,
            Self::Amethyst => super::terminal_themes::KRILL_AMETHYST,
            Self::Peat => super::terminal_themes::KRILL_PEAT,
            Self::Dusk => super::terminal_themes::KRILL_DUSK,
            Self::Deep => super::terminal_themes::KRILL_DEEP,
            Self::Abyss => super::terminal_themes::KRILL_ABYSS,
            Self::Tidepool => super::terminal_themes::KRILL_TIDEPOOL,
            Self::Glow => super::terminal_themes::KRILL_GLOW,
            Self::Midnight => super::terminal_themes::GITHUB_DARK,
        }
    }
}

/// 라이트 모드 앱 테마. 설정 `ui_theme_light`에 저장한다.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LightUiTheme {
    Paper,
    #[default]
    Classic,
    Moonlight,
    Limestone,
    Celadon,
    Glacier,
}

impl LightUiTheme {
    pub const ALL: [Self; 6] = [
        Self::Paper,
        Self::Classic,
        Self::Moonlight,
        Self::Limestone,
        Self::Celadon,
        Self::Glacier,
    ];

    #[must_use]
    pub const fn palette(self) -> &'static Palette {
        match self {
            Self::Paper => &PAPER,
            Self::Classic => &LIGHT,
            Self::Moonlight => &MOONLIGHT,
            Self::Limestone => &LIMESTONE,
            Self::Celadon => &CELADON,
            Self::Glacier => &GLACIER,
        }
    }

    /// 설정 목록에 표시할 번역된 테마 이름.
    #[must_use]
    pub fn label(self) -> &'static str {
        use crate::i18n::catalog::settings as text;
        match self {
            Self::Paper => text::UI_THEME_PAPER.get(),
            Self::Classic => text::UI_THEME_CLASSIC.get(),
            Self::Moonlight => text::UI_THEME_MOONLIGHT.get(),
            Self::Limestone => text::UI_THEME_LIMESTONE.get(),
            Self::Celadon => text::UI_THEME_CELADON.get(),
            Self::Glacier => text::UI_THEME_GLACIER.get(),
        }
    }

    /// 이 테마와 짝인 내장 터미널 테마 이름.
    #[must_use]
    pub const fn terminal_theme_name(self) -> &'static str {
        match self {
            Self::Paper => super::terminal_themes::DEFAULT_TERMINAL_THEME_LIGHT,
            Self::Classic => super::terminal_themes::BUILTIN_TANGO_LIGHT,
            Self::Moonlight => super::terminal_themes::KRILL_MOONLIGHT,
            Self::Limestone => super::terminal_themes::KRILL_LIMESTONE,
            Self::Celadon => super::terminal_themes::KRILL_CELADON,
            Self::Glacier => super::terminal_themes::KRILL_GLACIER,
        }
    }
}

/// [`apply`]가 고른 팔레트. [`palette`]가 매 렌더 설정을 복제하지 않고 읽는다.
struct ActivePalette(&'static Palette);

impl gpui::Global for ActivePalette {}

/// Krill 다크 터미널 기본 테마 `Tokyo Night`(야광). 데몬이 테마를 받기 전에 답하는 [`krill_proto::theme::DEFAULT`]와 같은 값이다.
pub const TERMINAL_DARK: TerminalTheme = krill_proto::theme::DEFAULT;

/// Orca 다크 터미널 팔레트(`Ghostty Default Style Dark`, `.ref/orca/src/shared/terminal-themes/defaults.ts`).
/// 기존 `Krill Deep`과 글자·ANSI 색은 같고 배경·커서만 다르다.
pub const TERMINAL_GHOSTTY_DARK: TerminalTheme = TerminalTheme {
    foreground: term_rgb(0xff, 0xff, 0xff),
    background: term_rgb(0x28, 0x2c, 0x34),
    cursor: term_rgb(0xff, 0xff, 0xff),
    ansi: [
        term_rgb(0x1d, 0x1f, 0x21),
        term_rgb(0xcc, 0x66, 0x66),
        term_rgb(0xb5, 0xbd, 0x68),
        term_rgb(0xf0, 0xc6, 0x74),
        term_rgb(0x81, 0xa2, 0xbe),
        term_rgb(0xb2, 0x94, 0xbb),
        term_rgb(0x8a, 0xbe, 0xb7),
        term_rgb(0xc5, 0xc8, 0xc6),
        term_rgb(0x66, 0x66, 0x66),
        term_rgb(0xd5, 0x4e, 0x53),
        term_rgb(0xb9, 0xca, 0x4a),
        term_rgb(0xe7, 0xc5, 0x47),
        term_rgb(0x7a, 0xa6, 0xda),
        term_rgb(0xc3, 0x97, 0xd8),
        term_rgb(0x70, 0xc0, 0xb1),
        term_rgb(0xea, 0xea, 0xea),
    ],
};

/// 기존 심해 터미널 테마. 저장된 `Krill Deep` 선택값과 색을 유지한다.
pub const TERMINAL_DEEP: TerminalTheme = TerminalTheme {
    background: term_rgb(0x10, 0x13, 0x1b),
    cursor: term_rgb(0xff, 0x52, 0x38),
    ..TERMINAL_GHOSTTY_DARK
};

/// Krill 라이트 터미널 기본 테마 `Krill Paper`.
pub const TERMINAL_LIGHT: TerminalTheme = TerminalTheme {
    foreground: term_rgb(0x24, 0x21, 0x1d),
    background: term_rgb(0xfb, 0xf9, 0xf4),
    cursor: term_rgb(0xe5, 0x48, 0x2f),
    ansi: [
        term_rgb(0x24, 0x21, 0x1d),
        term_rgb(0xc6, 0x28, 0x28),
        term_rgb(0x3f, 0x7d, 0x20),
        term_rgb(0x9a, 0x6a, 0x00),
        term_rgb(0x1f, 0x5f, 0xae),
        term_rgb(0x7b, 0x3f, 0xa8),
        term_rgb(0x0e, 0x7c, 0x86),
        term_rgb(0xbf, 0xb8, 0xa8),
        term_rgb(0x77, 0x71, 0x5f),
        term_rgb(0xe5, 0x39, 0x35),
        term_rgb(0x4e, 0x9a, 0x2a),
        term_rgb(0xb0, 0x7d, 0x00),
        term_rgb(0x2f, 0x74, 0xc9),
        term_rgb(0x95, 0x50, 0xc2),
        term_rgb(0x15, 0x97, 0xa0),
        term_rgb(0xec, 0xe6, 0xda),
    ],
};

/// Orca 라이트 터미널 팔레트(`Builtin Tango Light`, `.ref/orca/src/shared/terminal-themes/defaults.ts`).
pub const TERMINAL_TANGO_LIGHT: TerminalTheme = TerminalTheme {
    foreground: term_rgb(0x00, 0x00, 0x00),
    background: term_rgb(0xff, 0xff, 0xff),
    cursor: term_rgb(0x00, 0x00, 0x00),
    ansi: [
        term_rgb(0x00, 0x00, 0x00),
        term_rgb(0xcc, 0x00, 0x00),
        term_rgb(0x4e, 0x9a, 0x06),
        term_rgb(0xc4, 0xa0, 0x00),
        term_rgb(0x34, 0x65, 0xa4),
        term_rgb(0x75, 0x50, 0x7b),
        term_rgb(0x06, 0x98, 0x9a),
        term_rgb(0xd3, 0xd7, 0xcf),
        term_rgb(0x55, 0x57, 0x53),
        term_rgb(0xef, 0x29, 0x29),
        term_rgb(0x8a, 0xe2, 0x34),
        term_rgb(0xfc, 0xe9, 0x4f),
        term_rgb(0x72, 0x9f, 0xcf),
        term_rgb(0xad, 0x7f, 0xa8),
        term_rgb(0x34, 0xe2, 0xe2),
        term_rgb(0xee, 0xee, 0xec),
    ],
};

/// 터미널 칸 여백도 셀과 같은 테마 배경을 쓴다.
pub const fn terminal_surface(theme: TerminalTheme) -> Hsla {
    rgba_bytes(
        theme.background.r,
        theme.background.g,
        theme.background.b,
        0xff,
    )
}

/// 설정 불투명도(`terminal_opacity_pct`, 50..=100)를 입힌 터미널 배경.
/// 범위 밖은 `50..=100`으로 자른다. 글자·장식색은 그대로 둔다.
pub fn terminal_surface_alpha(theme: TerminalTheme, opacity_pct: u8) -> Hsla {
    terminal_surface(theme).opacity(f32::from(opacity_pct.clamp(50, 100)) / 100.)
}

#[must_use]
pub fn workspace_surface_alpha(palette: &Palette, opacity_pct: u8) -> Hsla {
    palette
        .sidebar
        .opacity(f32::from(opacity_pct.clamp(50, 100)) / 100.)
}

/// 팔레트 배경 명도로 다크/라이트 테마 여부를 판별한다.
#[must_use]
pub const fn is_dark_palette(palette: &Palette) -> bool {
    palette.is_dark()
}

/// 애플 글래스 크롬 표면(사이드바·타이틀바·우측 패널).
///
/// 글래스 모드에서는 [`GLASS_TEXT_SURFACE_ALPHA`]로 바탕화면 빛을 은은하게만 투과시켜, 뒤 배경색과
/// 상관없이 흐린 글자(`muted_foreground`)도 읽히게 한다. 클래식 불투명 모드에서는 원래 색을 반환한다.
#[must_use]
pub fn smoked_glass_chrome(base: Hsla, translucent: bool, _is_dark: bool) -> Hsla {
    if !translucent {
        return base;
    }
    base.opacity(GLASS_TEXT_SURFACE_ALPHA)
}

/// 글자가 올라가는 글래스 표면(사이드바·타이틀바·패널·상태바)의 알파.
/// 흰색·검정·원색 바탕화면 어느 것이 비쳐도 흐린 글자 대비 3:1 이상을 지키는 값이다(테스트가 고정).
pub const GLASS_TEXT_SURFACE_ALPHA: f32 = 0.9;

/// 카드 무대 바깥 여백·분할 거터용 맑은 유리 미스트 표면.
///
/// 터미널 카드 뒤에 진한 불투명 배경이 이중으로 겹치지 않도록 낮은 알파(`0.28`·`0.36`)를 쓴다.
#[must_use]
pub fn smoked_glass_stage(base: Hsla, translucent: bool, is_dark: bool) -> Hsla {
    if !translucent {
        return base;
    }
    let alpha = if is_dark { 0.28 } else { 0.36 };
    base.opacity(alpha)
}

/// 애플 글래스 상태 바 표면(하단 훈제 틴트).
#[must_use]
pub fn smoked_glass_statusbar(base: Hsla, translucent: bool, is_dark: bool) -> Hsla {
    if !translucent {
        return base;
    }
    if is_dark {
        color_mix(hex(0x0000_0000), 0.20, base).opacity(GLASS_TEXT_SURFACE_ALPHA)
    } else {
        color_mix(hex(0x00ff_ffff), 0.38, base).opacity(GLASS_TEXT_SURFACE_ALPHA)
    }
}

/// 상단 통합 헤더(사이드바 헤더·탭 바·우측 패널 헤더)용 브러시드 유리 광택 그라데이션.
/// 불투명 모드에서는 투명 배경을 반환해 클래식 테마 헤더를 덮지 않는다.
#[must_use]
pub fn smoked_glass_header_sheen(translucent: bool, is_dark: bool) -> gpui::Background {
    if !translucent {
        return transparent().into();
    }
    let (top, bottom) = if is_dark {
        (hexa(0x00ff_ffff, 0.11), hexa(0x00ff_ffff, 0.0))
    } else {
        (hexa(0x00ff_ffff, 0.62), hexa(0x00ff_ffff, 0.10))
    };
    gpui::linear_gradient(
        180.,
        gpui::linear_color_stop(top, 0.),
        gpui::linear_color_stop(bottom, 1.),
    )
}

/// 창 상단·모달·카드에 얹는 1px 스펙큘러 베벨 하이라이트 선.
/// 불투명 모드에서는 투명을 반환해 클래식 테마의 색감을 유지한다.
#[must_use]
pub const fn smoked_glass_bevel(translucent: bool, is_dark: bool) -> Hsla {
    if !translucent {
        return transparent();
    }
    if is_dark {
        hexa(0x00ff_ffff, 0.24)
    } else {
        hexa(0x00ff_ffff, 0.92)
    }
}

/// 글래스 카드·모달·구분선용 스펙큘러 유리 테두리.
#[must_use]
pub const fn smoked_glass_border(translucent: bool, is_dark: bool, fallback: Hsla) -> Hsla {
    if !translucent {
        return fallback;
    }
    if is_dark {
        hexa(0x00ff_ffff, 0.16)
    } else {
        hexa(0x00ff_ffff, 0.65)
    }
}

/// 우측 인스펙터 카드 등 보조 유리 컨테이너 표면.
#[must_use]
pub fn smoked_glass_card(palette: &Palette, translucent: bool) -> Hsla {
    let is_dark = is_dark_palette(palette);
    let lifted = if is_dark {
        color_mix(palette.foreground, 0.05, palette.sidebar)
    } else {
        color_mix(palette.sidebar, 0.16, palette.card)
    };
    if translucent {
        lifted.opacity(if is_dark { 0.44 } else { 0.66 })
    } else {
        lifted
    }
}

/// 사이드바 3단 세그먼트 트랙용 훈제 유리 홈 배경.
#[must_use]
pub fn smoked_glass_segment_track(palette: &Palette, translucent: bool) -> Hsla {
    let is_dark = is_dark_palette(palette);
    let recessed = if is_dark {
        color_mix(hex(0x0000_0000), 0.36, palette.background)
    } else {
        color_mix(palette.foreground, 0.07, palette.sidebar)
    };
    if translucent {
        recessed.opacity(if is_dark { 0.48 } else { 0.58 })
    } else {
        recessed
    }
}

/// 중앙 모달·Jump 팔레트 등 플로팅 표면의 스모크 글라스 배경.
#[must_use]
pub fn smoked_glass_popover(palette: &Palette, translucent: bool) -> Hsla {
    if !translucent {
        return palette.popover;
    }
    palette.popover.opacity(0.94)
}

/// 터미널 테마 해석에 필요한 설정 값 뷰. `settings::Settings` 등이 구현한다.
pub trait TerminalThemeSource {
    fn terminal_use_separate_light_theme(&self) -> bool;
    fn terminal_theme_dark(&self) -> &str;
    fn terminal_theme_light(&self) -> &str;
    fn terminal_custom_themes(&self) -> &[super::terminal_themes::CustomTerminalTheme];
}

/// [`apply`]·[`terminal_theme`]가 읽는 전역 테마 설정 스냅샷(`settings`가 변경 시 동기화한다).
#[derive(Clone, Debug)]
pub struct UiThemeSettings {
    pub ui_theme_dark: DarkUiTheme,
    pub ui_theme_light: LightUiTheme,
    pub plugin_ui_theme_dark: Option<String>,
    pub plugin_ui_theme_light: Option<String>,
    pub zoom: f32,
    pub editor_font_size: u16,
    pub terminal_use_separate_light_theme: bool,
    pub terminal_theme_dark: String,
    pub terminal_theme_light: String,
    pub terminal_custom_themes: Vec<super::terminal_themes::CustomTerminalTheme>,
}

impl Default for UiThemeSettings {
    fn default() -> Self {
        Self {
            ui_theme_dark: DarkUiTheme::default(),
            ui_theme_light: LightUiTheme::default(),
            plugin_ui_theme_dark: None,
            plugin_ui_theme_light: None,
            zoom: 1.0,
            editor_font_size: 13,
            terminal_use_separate_light_theme: false,
            terminal_theme_dark: super::terminal_themes::DEFAULT_TERMINAL_THEME_DARK.to_owned(),
            terminal_theme_light: super::terminal_themes::DEFAULT_TERMINAL_THEME_LIGHT.to_owned(),
            terminal_custom_themes: Vec::new(),
        }
    }
}

impl gpui::Global for UiThemeSettings {}

impl TerminalThemeSource for UiThemeSettings {
    fn terminal_use_separate_light_theme(&self) -> bool {
        self.terminal_use_separate_light_theme
    }

    fn terminal_theme_dark(&self) -> &str {
        &self.terminal_theme_dark
    }

    fn terminal_theme_light(&self) -> &str {
        &self.terminal_theme_light
    }

    fn terminal_custom_themes(&self) -> &[super::terminal_themes::CustomTerminalTheme] {
        &self.terminal_custom_themes
    }
}

/// 전역 테마 설정 스냅샷을 갱신한다(`settings` 초기화·변경 시 호출).
pub fn set_theme_settings(settings: UiThemeSettings, cx: &mut App) {
    cx.set_global(settings);
}

fn current_theme_settings(cx: &App) -> UiThemeSettings {
    cx.try_global::<UiThemeSettings>()
        .cloned()
        .unwrap_or_default()
}

/// 주어진 [`ThemeMode`]와 설정에 따라 적용할 터미널 테마를 계산한다(OWE-956).
/// 라이트 모드에서도 `terminal_use_separate_light_theme`가 `false`면 다크 터미널 테마를 그대로 쓴다.
/// 선택값을 해석하지 못하면 모드별 기본 테마로 돌아간다.
#[must_use]
pub fn terminal_theme_for_mode(mode: ThemeMode, s: &impl TerminalThemeSource) -> TerminalTheme {
    let use_light = mode == ThemeMode::Light && s.terminal_use_separate_light_theme();
    let (selection, fallback) = if use_light {
        (s.terminal_theme_light(), TERMINAL_LIGHT)
    } else {
        (s.terminal_theme_dark(), TERMINAL_DARK)
    };
    super::terminal_themes::resolve_terminal_theme(selection, s.terminal_custom_themes())
        .unwrap_or(fallback)
}

#[must_use]
pub fn terminal_theme(cx: &App) -> TerminalTheme {
    let mode = cx.try_global::<Theme>().map_or(ThemeMode::Dark, |t| t.mode);
    terminal_theme_for_mode(mode, &current_theme_settings(cx))
}

/// 주어진 [`ThemeMode`]의 기본 팔레트(자정·[`LIGHT`]). 설정 테마는 [`palette`]가 반영한다.
#[inline]
pub const fn palette_for(mode: ThemeMode) -> &'static Palette {
    if matches!(mode, ThemeMode::Dark) {
        &MIDNIGHT
    } else {
        &LIGHT
    }
}

/// [`apply`]가 설정 테마(`ui_theme_dark`·`ui_theme_light`)로 고른 [`Palette`]를 돌려준다. [`apply`] 전에는 활성
/// [`ThemeMode`]의 기본 팔레트다.
/// `gpui_component::init`를 부르지 않은 단위 테스트에서도 패닉 없이 자정 팔레트로 동작한다.
#[inline]
pub fn palette(cx: &App) -> &'static Palette {
    if let Some(active) = cx.try_global::<ActivePalette>() {
        active.0
    } else if cx.has_global::<Theme>() {
        palette_for(cx.theme().mode)
    } else {
        &MIDNIGHT
    }
}

/// 에이전트 상태별 인디케이터 점/배지 색.
pub fn agent_state_color(state: AgentState, cx: &App) -> Hsla {
    let p = palette(cx);
    match state {
        // OWE-662: 작업 중 스피너는 Orca처럼 노랑(`yellow-500` = warning 토큰).
        AgentState::Working => p.warning,
        AgentState::Waiting => p.agent_question,
        AgentState::Blocked => p.destructive,
        AgentState::Done => p.success,
        AgentState::Exited | AgentState::Unknown => p.muted_foreground,
    }
}

/// Git 변경 상태(`porcelain v2` XY 2바이트)별 배지 색.
pub fn git_status_color(status: [u8; 2], cx: &App) -> Hsla {
    let p = palette(cx);
    match status {
        [b'A', _] | [_, b'A'] | [b'?', b'?'] => p.success,
        [b'M', _] | [_, b'M'] => p.warning,
        [b'D' | b'U', _] | [_, b'D' | b'U'] => p.destructive,
        [b'R' | b'C', _] | [_, b'R' | b'C'] => p.sidebar_primary,
        _ => p.muted_foreground,
    }
}

/// 탭 9색 태그(`TabColor`, Orca `TabBar.tsx` `TAB_COLORS` 패리티) 시맨틱 색상 토큰(OWE-734).
#[must_use]
pub const fn tab_tag_color(color: crate::tab_color::TabColor) -> Hsla {
    use crate::tab_color::TabColor;
    match color {
        TabColor::Blue => hex(0x003b_82f6),
        TabColor::Purple => hex(0x00a8_55f7),
        TabColor::Pink => hex(0x00ec_4899),
        TabColor::Red => hex(0x00ef_4444),
        TabColor::Orange => hex(0x00f9_7316),
        TabColor::Yellow => hex(0x00ea_b308),
        TabColor::Green => hex(0x0022_c55e),
        TabColor::Teal => hex(0x0014_b8a6),
        TabColor::Gray => hex(0x009c_a3af),
    }
}

fn danger_button_states(p: &Palette, dark: bool) -> (Hsla, Hsla) {
    if dark {
        let hover = Hsla {
            l: (p.destructive.l + 0.06).min(0.84),
            ..p.destructive
        };
        let active = Hsla {
            l: (p.destructive.l - 0.035).max(0.56),
            ..p.destructive
        };
        (hover, active)
    } else {
        (hex(0x00c8_0010), hex(0x00a8_000d))
    }
}

/// `gpui-component`의 전역 [`Theme`]에 `mode`와 Orca 색·글꼴·반경 토큰을 적용한다.
pub fn apply(mode: ThemeMode, cx: &mut App) {
    Theme::change(mode, None, cx);
    let s = current_theme_settings(cx);
    let p = if mode.is_dark() {
        s.plugin_ui_theme_dark
            .as_deref()
            .and_then(|key| super::plugin_themes::resolve_plugin_palette(key, true))
            .unwrap_or_else(|| s.ui_theme_dark.palette())
    } else {
        s.plugin_ui_theme_light
            .as_deref()
            .and_then(|key| super::plugin_themes::resolve_plugin_palette(key, false))
            .unwrap_or_else(|| s.ui_theme_light.palette())
    };
    cx.set_global(ActivePalette(p));
    let zoom = s.zoom;
    let rem = px(16. * zoom);
    let mono_pt = f32::from(s.editor_font_size);
    Theme::update(cx, |theme| {
        theme.font_family = FONT_UI.into();
        theme.mono_font_family = FONT_MONO.into();
        theme.font_size = TEXT_MD.to_pixels(rem);
        theme.mono_font_size = px(mono_pt * zoom);
        theme.radius = RADIUS_SM;
        theme.radius_lg = RADIUS_LG;

        theme.colors.background = p.background;
        theme.colors.foreground = p.foreground;
        theme.colors.group_box = p.card;
        theme.colors.group_box_foreground = p.card_foreground;
        theme.colors.popover = p.popover;
        theme.colors.popover_foreground = p.popover_foreground;
        theme.colors.primary = p.primary;
        theme.colors.primary_foreground = p.primary_foreground;
        theme.colors.secondary = p.secondary;
        theme.colors.secondary_foreground = p.secondary_foreground;
        theme.colors.muted = p.muted;
        theme.colors.muted_foreground = p.muted_foreground;
        theme.colors.accent = p.accent;
        theme.colors.accent_foreground = p.accent_foreground;
        theme.colors.border = p.border;
        theme.colors.input = p.input;
        theme.colors.ring = p.ring;

        theme.colors.sidebar = p.sidebar;
        theme.colors.sidebar_foreground = p.sidebar_foreground;
        theme.colors.sidebar_primary = p.sidebar_primary;
        theme.colors.sidebar_primary_foreground = p.sidebar_primary_foreground;
        theme.colors.sidebar_accent = p.sidebar_accent;
        theme.colors.sidebar_accent_foreground = p.sidebar_accent_foreground;
        theme.colors.sidebar_border = p.sidebar_border;

        theme.colors.title_bar = p.tab_bar();
        theme.colors.title_bar_border = p.border;
        theme.colors.tab_bar = p.tab_bar();
        theme.colors.tab = p.tab_inactive();
        theme.colors.tab_foreground = p.muted_foreground;
        theme.colors.tab_active = p.tab_active();
        theme.colors.tab_active_foreground = p.foreground;

        theme.colors.danger = p.destructive;
        theme.colors.danger_foreground = p.destructive_foreground;
        theme.colors.warning = p.warning;
        theme.colors.warning_foreground = p.warning_foreground;
        theme.colors.success = p.success;
        theme.colors.success_foreground = p.primary_foreground;

        let (danger_hover, danger_active) = danger_button_states(p, mode.is_dark());
        let (
            button_bg,
            button_hover,
            button_active,
            primary_hover,
            primary_active,
            secondary_hover,
            secondary_active,
        ) = if mode.is_dark() {
            (
                hexa(0x00ff_ffff, 0.05),
                hexa(0x00ff_ffff, 0.13),
                hexa(0x00ff_ffff, 0.21),
                hex(0x00ff_ffff),
                hex(0x00c8_c8c8),
                hex(0x0036_3636),
                hex(0x0044_4444),
            )
        } else {
            (
                p.background,
                hexa(0x0000_0000, 0.07),
                hexa(0x0000_0000, 0.13),
                hex(0x0030_3030),
                hex(0x0000_0000),
                hex(0x00e5_e5e5),
                hex(0x00d4_d4d4),
            )
        };
        theme.colors.button = button_bg;
        theme.colors.button_foreground = p.foreground;
        theme.colors.button_hover = button_hover;
        theme.colors.button_active = button_active;

        theme.colors.primary_hover = primary_hover;
        theme.colors.primary_active = primary_active;
        theme.colors.button_primary = p.primary;
        theme.colors.button_primary_foreground = p.primary_foreground;
        theme.colors.button_primary_hover = primary_hover;
        theme.colors.button_primary_active = primary_active;

        theme.colors.secondary_hover = secondary_hover;
        theme.colors.secondary_active = secondary_active;
        theme.colors.button_secondary = p.secondary;
        theme.colors.button_secondary_foreground = p.secondary_foreground;
        theme.colors.button_secondary_hover = secondary_hover;
        theme.colors.button_secondary_active = secondary_active;

        theme.colors.danger_hover = danger_hover;
        theme.colors.danger_active = danger_active;
        theme.colors.button_danger = p.destructive;
        theme.colors.button_danger_foreground = p.destructive_foreground;
        theme.colors.button_danger_hover = danger_hover;
        theme.colors.button_danger_active = danger_active;

        theme.colors.list = p.sidebar;
        theme.colors.list_hover = p.sidebar_accent;
        theme.colors.list_active = p.sidebar_accent;
        theme.colors.list_active_border = p.sidebar_border;
    });
    #[cfg(windows)]
    crate::platform::sync_windows(cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Widget-internal styles must not override Krill's scale with GPUI's 12/14/16px defaults.
    #[test]
    fn component_control_typography_matches_tokens_at_every_zoom() {
        use gpui::{Styled as _, div};
        use gpui_component::{Size, StyleSized as _};

        for (size, token) in [
            (Size::XSmall, TEXT_XS),
            (Size::Small, TEXT_SM),
            (Size::Medium, TEXT_SM),
            (Size::Large, TEXT_LG),
        ] {
            for mut control in [
                div().button_text_size(size),
                div().input_text_size(size),
                div().list_size(size),
                div().table_cell_size(size),
            ] {
                let actual = control.style().text.font_size.expect("control font size");
                for zoom in [0.75, 1., 1.25, 1.5, 2.] {
                    let rem = px(16. * zoom);
                    assert_eq!(
                        actual.to_pixels(rem),
                        token.to_pixels(rem),
                        "{size:?} at {zoom}"
                    );
                }
            }
        }
    }

    #[test]
    fn hex_conversion_matches_gpui_rgb() {
        for raw in [
            0x0000_0000,
            0x00ff_ffff,
            0x000a_0a0a,
            0x0017_1717,
            0x0014_47e6,
            0x00e4_0014,
        ] {
            let a = hex(raw);
            let b = Hsla::from(gpui::rgb(raw));
            assert!((a.h - b.h).abs() < 1e-5, "{raw:#08x}: h {} vs {}", a.h, b.h);
            assert!((a.s - b.s).abs() < 1e-5, "{raw:#08x}: s {} vs {}", a.s, b.s);
            assert!((a.l - b.l).abs() < 1e-5, "{raw:#08x}: l {} vs {}", a.l, b.l);
            assert!((a.a - 1.0).abs() < f32::EPSILON);
        }
    }

    #[test]
    fn palettes_distinguish_light_and_dark_surfaces() {
        let light = palette_for(ThemeMode::Light);
        let dark = palette_for(ThemeMode::Dark);
        assert!(light.background.l > 0.95);
        assert!(dark.background.l < 0.15);
        assert!(light.foreground.l < 0.15);
        assert!(dark.foreground.l > 0.90);
        assert_eq!(light, &LIGHT);
        assert_eq!(dark, &MIDNIGHT);
    }

    #[gpui::test]
    fn apply_installs_orca_tokens_on_global_theme(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            apply(ThemeMode::Dark, cx);
            assert_eq!(cx.theme().mode, ThemeMode::Dark);
            assert_eq!(cx.theme().background, MIDNIGHT.background);
            assert_eq!(cx.theme().sidebar, MIDNIGHT.sidebar);
            assert_eq!(cx.theme().tab_bar, MIDNIGHT.tab_bar());
            assert_eq!(cx.theme().tab_active, MIDNIGHT.tab_active());
            assert_eq!(cx.theme().radius, RADIUS_SM);
            assert_ne!(cx.theme().button, cx.theme().button_hover);
            assert_ne!(cx.theme().button_hover, cx.theme().button_active);
            assert_ne!(cx.theme().button_primary, cx.theme().button_primary_hover);
            assert_ne!(
                cx.theme().button_primary_hover,
                cx.theme().button_primary_active
            );
            assert_ne!(
                cx.theme().button_secondary,
                cx.theme().button_secondary_hover
            );
            assert_ne!(
                cx.theme().button_secondary_hover,
                cx.theme().button_secondary_active
            );
            assert_ne!(cx.theme().button_danger, cx.theme().button_danger_hover);
            assert_ne!(
                cx.theme().button_danger_hover,
                cx.theme().button_danger_active
            );

            apply(ThemeMode::Light, cx);
            assert_eq!(cx.theme().mode, ThemeMode::Light);
            assert_eq!(cx.theme().background, LIGHT.background);
            assert_eq!(cx.theme().sidebar, LIGHT.sidebar);
            assert_eq!(cx.theme().tab_bar, LIGHT.tab_bar());
            assert_eq!(cx.theme().tab_active, LIGHT.tab_active());
            assert_eq!(cx.theme().tab, LIGHT.tab_inactive());
            assert_ne!(
                LIGHT.tab_active(),
                LIGHT.tab_inactive(),
                "Light Mode active and inactive tabs must remain visually distinct"
            );
            assert_ne!(cx.theme().button, cx.theme().button_hover);
            assert_ne!(cx.theme().button_hover, cx.theme().button_active);
            assert_ne!(cx.theme().button_primary, cx.theme().button_primary_hover);
            assert_ne!(
                cx.theme().button_secondary,
                cx.theme().button_secondary_hover
            );
            assert_ne!(cx.theme().button_danger, cx.theme().button_danger_hover);
        });
    }

    /// Orca 정합 토큰 회귀 방지: 탭 최대폭 220px·비활성 투명도 0.7·상태 점 6px·사이드바 헤더 32px·빈 상태 여백 24px.
    /// OWE-885: 사이드바·패널 행 높이와 상태 요약 치수·완전 투명 토큰도 고정한다.
    #[test]
    fn orca_parity_tokens() {
        assert_eq!(TAB_MAX_WIDTH, px(220.));
        assert_eq!(TAB_MIN_WIDTH, px(120.));
        assert!((TAB_INACTIVE_OPACITY - 0.7).abs() < f32::EPSILON);
        assert_eq!(STATE_DOT, px(6.));
        assert_eq!(SIDEBAR_HEADER_HEIGHT, px(32.));
        assert_eq!(SIDEBAR_EMPTY_PY, px(24.));
        assert_eq!(TITLEBAR_HEIGHT, TAB_BAR_HEIGHT);
        assert_eq!(SIDEBAR_ROW_HEIGHT, px(32.));
        assert_eq!(PANEL_ROW_HEIGHT, px(26.));
        assert_eq!(PANEL_TAB_HEIGHT, px(24.));
        assert_eq!(PANE_HEADER_HEIGHT, px(26.));
        assert_eq!(STATUS_GROUP_ICON, px(15.));
        assert_eq!(STATUS_GROUP_GAP, px(2.));
        assert!((TRANSPARENT.a - 0.0).abs() < f32::EPSILON);
        assert_eq!(transparent(), TRANSPARENT);
    }

    /// WCAG 2.x 상대휘도.
    fn relative_luminance(c: Hsla) -> f32 {
        let rgba = c.to_rgb();
        let lin = |v: f32| {
            if v <= 0.040_45 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(rgba.r) + 0.7152 * lin(rgba.g) + 0.0722 * lin(rgba.b)
    }

    fn contrast(a: Hsla, b: Hsla) -> f32 {
        let (la, lb) = (relative_luminance(a), relative_luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    fn blend_over(fg: Hsla, bg: Hsla) -> Hsla {
        let fg = fg.to_rgb();
        let bg = bg.to_rgb();
        let a = fg.a.clamp(0.0, 1.0);
        Hsla::from(gpui::Rgba {
            r: fg.r * a + bg.r * (1.0 - a),
            g: fg.g * a + bg.g * (1.0 - a),
            b: fg.b * a + bg.b * (1.0 - a),
            a: 1.0,
        })
    }

    #[test]
    fn focus_ring_meets_non_text_contrast_on_workspace_surfaces() {
        let themes: Vec<(&'static str, &'static Palette, &'static str)> = DarkUiTheme::ALL
            .into_iter()
            .map(|t| (t.label(), t.palette(), t.terminal_theme_name()))
            .chain(
                LightUiTheme::ALL
                    .into_iter()
                    .map(|t| (t.label(), t.palette(), t.terminal_theme_name())),
            )
            .collect();
        assert_eq!(themes.len(), 20);
        for (name, p, term_name) in themes {
            let paired = super::super::builtin_terminal_theme(term_name)
                .unwrap_or_else(|| panic!("{name} paired terminal theme `{term_name}` missing"));
            let term_bg = terminal_surface(paired.theme);
            let surfaces = [
                ("background", p.background),
                ("sidebar", p.sidebar),
                ("editor_surface", p.editor_surface),
                ("card", p.card),
                ("terminal_background", term_bg),
            ];
            for (surface_name, surface) in surfaces {
                let ring_on_surface = blend_over(p.ring, surface);
                let ratio = contrast(ring_on_surface, surface);
                assert!(
                    ratio >= 3.0,
                    "{name}: ring on {surface_name} = {ratio:.2}:1 < 3.0:1"
                );
            }
            let ring_on_sidebar = blend_over(p.ring, p.sidebar);
            let border_on_sidebar = blend_over(p.border, p.sidebar);
            let ring_vs_border = contrast(ring_on_sidebar, border_on_sidebar);
            assert!(
                ring_vs_border >= 2.25,
                "{name}: ring vs border on sidebar = {ring_vs_border:.2}:1 < 2.25:1"
            );
        }
    }

    /// 심해 틴트·앱 테마 대비 회귀: 본문·보조 글자가 모든 크롬 표면 위에서 WCAG AA(4.5:1) 이상, `preserve`도 바탕 위 AA.
    #[test]
    fn text_tokens_meet_wcag_aa_on_every_surface() {
        let palettes = DarkUiTheme::ALL
            .into_iter()
            .map(|t| (t.label(), t.palette(), true))
            .chain(
                LightUiTheme::ALL
                    .into_iter()
                    .map(|t| (t.label(), t.palette(), false)),
            );
        for (name, p, is_dark) in palettes {
            let surfaces = [
                ("background", p.background),
                ("sidebar", p.sidebar),
                ("card", p.card),
                ("popover", p.popover),
                ("muted", p.muted),
                ("accent", p.accent),
                ("sidebar_accent", p.sidebar_accent),
                ("worktree_sidebar", p.worktree_sidebar),
            ];
            for (fg_name, fg) in [
                ("foreground", p.foreground),
                ("muted_foreground", p.muted_foreground),
            ] {
                for (bg_name, bg) in surfaces {
                    let ratio = contrast(fg, bg);
                    assert!(
                        ratio >= 4.5,
                        "{name}: {fg_name} on {bg_name} = {ratio:.2}:1 < 4.5:1"
                    );
                }
            }
            let ratio = contrast(p.preserve, p.background);
            assert!(
                ratio >= 4.5,
                "{name}: preserve on background = {ratio:.2}:1"
            );
            let (danger_hover, danger_active) = danger_button_states(p, is_dark);
            for (state_name, bg) in [
                ("destructive", p.destructive),
                ("danger_hover", danger_hover),
                ("danger_active", danger_active),
            ] {
                let ratio = contrast(p.destructive_foreground, bg);
                assert!(
                    ratio >= 4.5,
                    "{name}: destructive_foreground on {state_name} = {ratio:.2}:1 < 4.5:1"
                );
            }
            let warning_ratio = contrast(p.warning_foreground, p.warning);
            assert!(
                warning_ratio >= 4.5,
                "{name}: warning_foreground on warning = {warning_ratio:.2}:1 < 4.5:1"
            );
            let warning_on_bg = contrast(p.warning, p.background);
            assert!(
                warning_on_bg >= 4.5,
                "{name}: warning on background = {warning_on_bg:.2}:1 < 4.5:1"
            );
            for (pair_name, fg, bg) in [
                ("card_foreground/card", p.card_foreground, p.card),
                (
                    "popover_foreground/popover",
                    p.popover_foreground,
                    p.popover,
                ),
                (
                    "primary_foreground/primary",
                    p.primary_foreground,
                    p.primary,
                ),
                (
                    "secondary_foreground/secondary",
                    p.secondary_foreground,
                    p.secondary,
                ),
                ("accent_foreground/accent", p.accent_foreground, p.accent),
                (
                    "sidebar_foreground/sidebar",
                    p.sidebar_foreground,
                    p.sidebar,
                ),
                (
                    "sidebar_primary_foreground/sidebar_primary",
                    p.sidebar_primary_foreground,
                    p.sidebar_primary,
                ),
                (
                    "sidebar_accent_foreground/sidebar_accent",
                    p.sidebar_accent_foreground,
                    p.sidebar_accent,
                ),
                (
                    "worktree_sidebar_foreground/worktree_sidebar",
                    p.worktree_sidebar_foreground,
                    p.worktree_sidebar,
                ),
            ] {
                let ratio = contrast(fg, bg);
                assert!(ratio >= 4.5, "{name}: {pair_name} = {ratio:.2}:1 < 4.5:1");
            }
        }
    }

    /// 앱 테마마다 자기 팔레트를 쓰고, 짝 터미널 테마는 같은 밝기(다크·라이트)의 내장 테마다.
    #[test]
    fn ui_themes_map_to_palettes_and_paired_terminal_themes() {
        assert_eq!(DarkUiTheme::default().palette(), &MIDNIGHT);
        assert_eq!(LightUiTheme::default().palette(), &LIGHT);
        for theme in DarkUiTheme::ALL {
            let p = theme.palette();
            assert!(p.background.l < 0.15, "{theme:?}");
            let paired = super::super::builtin_terminal_theme(theme.terminal_theme_name())
                .unwrap_or_else(|| panic!("{theme:?} paired terminal theme missing"));
            assert!(paired.is_dark, "{theme:?}");
        }
        for theme in LightUiTheme::ALL {
            let p = theme.palette();
            assert!(p.background.l > 0.9, "{theme:?}");
            let paired = super::super::builtin_terminal_theme(theme.terminal_theme_name())
                .unwrap_or_else(|| panic!("{theme:?} paired terminal theme missing"));
            assert!(!paired.is_dark, "{theme:?}");
        }
        assert_eq!(
            DarkUiTheme::TokyoNight.terminal_theme_name(),
            super::super::DEFAULT_TERMINAL_THEME_DARK
        );
        assert_eq!(
            LightUiTheme::Paper.terminal_theme_name(),
            super::super::DEFAULT_TERMINAL_THEME_LIGHT
        );
    }

    /// 야광의 화면·데몬 기본값이 일치하며 기존 심해·해구 터미널의 색도 유지한다.
    #[test]
    fn krill_trench_terminal_matches_daemon_default() {
        assert_eq!(TERMINAL_DARK, krill_proto::theme::DEFAULT);
        assert_eq!(TERMINAL_DARK.background, term_rgb(0x1a, 0x1b, 0x26));
        assert_eq!(TERMINAL_DARK.foreground, term_rgb(0xc0, 0xca, 0xf5));
        assert_eq!(TERMINAL_DARK.cursor, term_rgb(0xc0, 0xca, 0xf5));
        assert_eq!(TERMINAL_DEEP.ansi, TERMINAL_GHOSTTY_DARK.ansi);
        assert_eq!(TERMINAL_DEEP.foreground, TERMINAL_GHOSTTY_DARK.foreground);
        assert_eq!(TERMINAL_DEEP.background, term_rgb(0x10, 0x13, 0x1b));
        assert_eq!(TERMINAL_DEEP.cursor, term_rgb(0xff, 0x52, 0x38));
        assert!(terminal_surface(TERMINAL_DARK).l < 0.15);
    }

    /// OWE-655: 터미널 배경 불투명도는 50..=100으로 자르고 그 외 색은 그대로 둔다.
    #[test]
    fn terminal_surface_alpha_clamps_and_scales() {
        let opaque = terminal_surface_alpha(TERMINAL_DARK, 100);
        assert!((opaque.a - 1.).abs() < 1e-6);
        let half = terminal_surface_alpha(TERMINAL_DARK, 50);
        assert!((half.a - 0.5).abs() < 1e-6);
        assert!((half.h - opaque.h).abs() < 1e-6);
        assert_eq!(terminal_surface_alpha(TERMINAL_DARK, 0), half);
        assert_eq!(terminal_surface_alpha(TERMINAL_DARK, 200), opaque);
        assert!((terminal_surface_alpha(TERMINAL_DARK, 75).a - opaque.a * 0.75).abs() < 1e-6);

        let stage_opaque = workspace_surface_alpha(&TOKYO_NIGHT, 100);
        assert!((stage_opaque.a - 1.).abs() < 1e-6);
        assert_eq!(stage_opaque, TOKYO_NIGHT.sidebar);
        let stage_half = workspace_surface_alpha(&TOKYO_NIGHT, 50);
        assert!((stage_half.a - 0.5).abs() < 1e-6);
        assert!((stage_half.h - stage_opaque.h).abs() < 1e-6);
        assert_eq!(workspace_surface_alpha(&TOKYO_NIGHT, 0), stage_half);
        assert_eq!(workspace_surface_alpha(&TOKYO_NIGHT, 200), stage_opaque);
    }

    fn collect_rs_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let entries = std::fs::read_dir(dir).unwrap();
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                collect_rs_files(&path, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                out.push(path);
            }
        }
    }

    /// 주석(`//`, 중첩 가능한 `/* ... */`)과 문자열 리터럴(`"..."`, `r#"..."#`)의 내용만 공백으로 지우고
    /// 줄바꿈(`\n`)은 그대로 유지해 줄 번호가 어긋나지 않게 한다.
    fn strip_comments_and_strings(src: &str) -> String {
        let bytes = src.as_bytes();
        let mut out = String::with_capacity(src.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                let mut depth = 1usize;
                i += 2;
                while i < bytes.len() && depth > 0 {
                    if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                        depth += 1;
                        i += 2;
                    } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                        depth -= 1;
                        i += 2;
                    } else {
                        if bytes[i] == b'\n' {
                            out.push('\n');
                        }
                        i += 1;
                    }
                }
                continue;
            }
            // raw string: r"...", r#"..."#, br"...", br#"..."#
            let raw_start = if bytes[i] == b'r' {
                Some(i + 1)
            } else if bytes[i] == b'b' && bytes.get(i + 1) == Some(&b'r') {
                Some(i + 2)
            } else {
                None
            };
            if let Some(mut j) = raw_start {
                let mut hashes = 0usize;
                while bytes.get(j) == Some(&b'#') {
                    hashes += 1;
                    j += 1;
                }
                if (hashes > 0
                    || bytes
                        .get(i.wrapping_sub(1))
                        .is_none_or(|b| !b.is_ascii_alphanumeric() && *b != b'_'))
                    && bytes.get(j) == Some(&b'"')
                {
                    out.push_str("\"\"");
                    i = j + 1;
                    while i < bytes.len() {
                        if bytes[i] == b'\n' {
                            out.push('\n');
                            i += 1;
                            continue;
                        }
                        if bytes[i] == b'"'
                            && bytes
                                .get(i + 1..i + 1 + hashes)
                                .is_some_and(|s| s.iter().all(|&b| b == b'#'))
                        {
                            i += 1 + hashes;
                            break;
                        }
                        i += 1;
                    }
                    continue;
                }
            }
            if bytes[i] == b'"' {
                out.push_str("\"\"");
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == b'\n' {
                        out.push('\n');
                    } else if bytes[i] == b'"' {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                continue;
            }
            let ch = src.get(i..).and_then(|rest| rest.chars().next()).unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    }

    fn has_unqualified_call(line: &str, ident: &str) -> bool {
        let needle = format!("{ident}(");
        let mut start = 0;
        while let Some(pos) = line.get(start..).and_then(|rest| rest.find(&needle)) {
            let idx = start + pos;
            let prev = idx
                .checked_sub(1)
                .and_then(|p| line.as_bytes().get(p))
                .copied();
            let boundary_ok = prev
                .is_none_or(|b| !b.is_ascii_alphanumeric() && b != b'_' && b != b':' && b != b'.');
            let is_fn_decl = line
                .get(..idx)
                .is_some_and(|prefix| prefix.trim_end().ends_with("fn"));
            if boundary_ok && !is_fn_decl {
                return true;
            }
            start = idx + needle.len();
        }
        false
    }

    /// `Hsla { .. }`·`gpui::Rgba { .. }` 구조체 리터럴(생 색상 우회). `-> Hsla {` 반환형·`for Hsla {` impl은 제외한다.
    fn has_struct_literal(line: &str, ty: &str) -> bool {
        let mut start = 0;
        while let Some(pos) = line.get(start..).and_then(|rest| rest.find(ty)) {
            let idx = start + pos;
            let end = idx + ty.len();
            start = end;
            let opens_brace = line
                .get(end..)
                .is_some_and(|rest| rest.trim_start().starts_with('{'));
            let prefix = line.get(..idx).unwrap_or_default();
            let ident_start = prefix
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
            let before_path = prefix
                .trim_end_matches(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == ':')
                .trim_end();
            let is_type_position = ["->", "for", "impl"]
                .iter()
                .any(|kw| before_path.ends_with(kw));
            if opens_brace && ident_start && !is_type_position {
                return true;
            }
        }
        false
    }

    fn collapse_whitespace_with_lines(src: &str) -> (String, Vec<usize>) {
        let mut compact = String::with_capacity(src.len());
        let mut lines = Vec::with_capacity(src.len());
        let mut line_no = 1usize;
        for ch in src.chars() {
            if ch == '\n' {
                line_no += 1;
                continue;
            }
            if ch.is_ascii_whitespace() {
                continue;
            }
            let start = compact.len();
            compact.push(ch);
            for _ in start..compact.len() {
                lines.push(line_no);
            }
        }
        (compact, lines)
    }

    fn scan_design_system_violations(rel: &str, src: &str) -> Vec<String> {
        let stripped = strip_comments_and_strings(src);
        let (compact, compact_lines) = collapse_whitespace_with_lines(&stripped);
        let forbidden = [
            "gpui::rgb(",
            "gpui::rgba(",
            "gpui::hsla(",
            "gpui::black(",
            "gpui::white(",
            "gpui::transparent_black(",
            "gpui::transparent_white(",
            "gpui::opaque_grey(",
            "gpui::red(",
            "gpui::green(",
            "gpui::blue(",
            "gpui::yellow(",
            "ui::hex(",
            "ui::hexa(",
            "theme::hex(",
            "theme::hexa(",
            // STYLEGUIDE §5.4: `.shadow_lg()` 외 그림자 단계 금지(OWE-885).
            ".shadow_xs(",
            ".shadow_sm(",
            ".shadow_md(",
            ".shadow_xl(",
            ".shadow_2xl(",
            ".text_size(px(",
            ".text_size(gpui::px(",
            ".text_size(rems(",
            ".text_size(gpui::rems(",
            // STYLEGUIDE §4: GPUI 기본 `.text_xs/sm/base/lg/xl/2xl/3xl` 대신 `ui::TEXT_*` 정본 토큰만 쓴다.
            ".text_xs(",
            ".text_sm(",
            ".text_base(",
            ".text_lg(",
            ".text_xl(",
            ".text_2xl(",
            ".text_3xl(",
            // STYLEGUIDE §6.5: 생 픽셀 아이콘 크기(`.with_size(px(..))`) 대신 `ui::ICON_*` 토큰만 쓴다.
            ".with_size(px(",
            ".with_size(gpui::px(",
            // STYLEGUIDE §4: 생 문자열 글꼴명 대신 `ui::FONT_UI` / `ui::FONT_MONO` 토큰만 쓴다.
            ".font_family(\"\"",
        ];
        // 비수식 `hex(0x...)` 호출(`use crate::ui::hex;` 임포트 우회, OWE-885).
        // `worktree::hex(hash)` 같은 비색상 헬퍼와 구분되도록 `0x` 리터럴에만 반응한다.
        let line_only_forbidden = ["hex(0x", "hexa(0x"];
        let unqualified = [
            "rgb",
            "rgba",
            "hsla",
            "black",
            "white",
            "transparent_black",
            "transparent_white",
            "red",
            "green",
            "blue",
            "yellow",
            "opaque_grey",
            "hex",
            "hexa",
        ];

        let mut violations = Vec::new();
        for pat in forbidden {
            let mut offset = 0usize;
            while let Some(pos) = compact.get(offset..).and_then(|s| s.find(pat)) {
                let abs = offset + pos;
                let line_no = compact_lines.get(abs).copied().unwrap_or(1);
                violations.push(format!(
                    "src/{rel}:{line_no}: forbidden `{pat}` (use `crate::ui` tokens per docs/STYLEGUIDE.md)"
                ));
                offset = abs + pat.len();
            }
        }
        for (line_no, line) in stripped.lines().enumerate() {
            for pat in line_only_forbidden {
                if line.contains(pat) {
                    violations.push(format!(
                        "src/{rel}:{}: forbidden `{pat}` (use `crate::ui` tokens per docs/STYLEGUIDE.md)",
                        line_no + 1
                    ));
                }
            }
            for ident in unqualified {
                if has_unqualified_call(line, ident) {
                    violations.push(format!(
                        "src/{rel}:{}: forbidden `{ident}(` (use `crate::ui` tokens per docs/STYLEGUIDE.md)",
                        line_no + 1
                    ));
                }
            }
            for ty in ["Hsla", "Rgba"] {
                if has_struct_literal(line, ty) {
                    violations.push(format!(
                        "src/{rel}:{}: forbidden `{ty} {{ .. }}` literal (use `crate::ui` tokens per docs/STYLEGUIDE.md)",
                        line_no + 1
                    ));
                }
            }
        }
        violations
    }

    /// 디자인 시스템 게이트(Orca `lint:design-system` 대응): `src/ui/`와 터미널 격자(`terminal.rs`) 밖에서
    /// 생 색상(`gpui::rgb`/`rgba`/`hsla`/`black`/`white`/`transparent_black`/`red`/`green`/`blue`/`yellow`,
    /// 비수식 `rgb(`·`hex(` 등, `ui::hex`/`hexa`, `Hsla { .. }`·`Rgba { .. }` 구조체 리터럴)이나
    /// 비허용 그림자 단계(`.shadow_xs/sm/md/xl/2xl`, `.shadow_lg()`만 허용)나
    /// 임의 글자 크기(`.text_size(px(..))`, `.text_size(rems(..))`)를 직접 쓰면 실패한다(`docs/STYLEGUIDE.md` §2·§4·§5.4·§9).
    #[test]
    fn no_raw_colors_or_arbitrary_font_sizes_outside_ui_module() {
        let crates_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("crates/ directory must exist");
        let ui_dir = crates_dir.join("krill-ui/src/ui");
        let terminal_rs = crates_dir.join("krill-app-core/src/terminal.rs");
        let terminal_tests_rs = crates_dir.join("krill-app-core/src/terminal/tests.rs");
        let mut violations = Vec::new();
        for crate_name in [
            "krill-ui",
            "krill-app-core",
            "krill-bots-ui",
            "krill-app-shell",
            "krill-app",
        ] {
            let src_dir = crates_dir.join(crate_name).join("src");
            let mut dirs = vec![(src_dir.clone(), "src")];
            if crate_name == "krill-app" {
                dirs.push((crates_dir.join(crate_name).join("examples"), "examples"));
            }
            for (dir, prefix) in dirs {
                let mut files = Vec::new();
                collect_rs_files(&dir, &mut files);
                files.sort();
                for file in files {
                    if file.starts_with(&ui_dir) || file == terminal_rs || file == terminal_tests_rs
                    {
                        continue;
                    }
                    let content = std::fs::read_to_string(&file).unwrap();
                    let rel = file.strip_prefix(&dir).unwrap_or(&file);
                    violations.extend(scan_design_system_violations(
                        &format!("{crate_name}/{prefix}/{}", rel.display()),
                        &content,
                    ));
                }
            }
        }
        assert!(
            violations.is_empty(),
            "Design system violations found:\n{}",
            violations.join("\n")
        );
    }

    #[test]
    fn design_system_scanner_catches_unqualified_calls_and_ignores_comments_and_strings() {
        let clean = r##"
            // gpui::rgb(0x123456) in line comment
            /*
               gpui::rgb(0x123456) and .text_size(px(13.)) in block comment
               /* nested rgb(0x000000) */
            */
            let s = "gpui::rgb(0x123456) .text_size(px(12.)) rgb(0)";
            let r = r#"hsla(0., 0., 0., 1.) black() Hsla { h: 0. }"#;
            div().bg(p.background).text_size(ui::TEXT_SM).font_family(ui::FONT_MONO)
            fn tint(p: &Palette) -> gpui::Hsla {
            impl From<Rgb> for Hsla {
            let digest = worktree::hex(hash);
        "##;
        assert!(scan_design_system_violations("clean.rs", clean).is_empty());

        for bad in [
            "div().bg(gpui::rgb(0x112233))",
            "div().bg(rgb(0x112233))",
            "div().bg(rgba(0x112233ff))",
            "div().bg(hsla(0., 0., 0., 1.))",
            "div().bg(black())",
            "div().bg(white())",
            "div().bg(ui::hex(0x112233))",
            "div().bg(hex(0x112233))",
            "div().bg(hexa(0x112233, 0.5))",
            "div().bg(hex(BRAND))",
            "div().bg(hexa(BRAND, 0.5))",
            "div().bg(Hsla { h: 0., s: 0., l: 0., a: 1. })",
            "div().bg(gpui::Hsla { h: 0., s: 0., l: 0., a: 1. })",
            "div().bg(Rgba{ r: 0., g: 0., b: 0., a: 1. })",
            "let c = gpui::Rgba {",
            "div().border_color(gpui::transparent_black())",
            "div().border_color(transparent_black())",
            "div().border_color(transparent_white())",
            "div().text_color(red())",
            "div().bg(opaque_grey(0.5, 0.5))",
            "div().text_color(gpui::red())",
            "div().text_color(gpui::green())",
            "div().text_color(gpui::blue())",
            "div().text_color(gpui::yellow())",
            "div().shadow_xs()",
            "div().shadow_sm()",
            "div().shadow_md()",
            "div().shadow_xl()",
            "div().shadow_2xl()",
            "div().text_size(px(13.))",
            "div()\n  .text_size(\n    px(13.)\n  )",
            "div().text_size(rems(0.75))",
            "div().text_sm()",
            "Icon::new(IconName::File).with_size(px(14.))",
            "div().font_family(\"Menlo\")",
        ] {
            let v = scan_design_system_violations("bad.rs", bad);
            assert!(!v.is_empty(), "expected violation for `{bad}`");
        }
    }

    /// `Palette` 구조체의 모든 시맨틱 색 필드와 핵심 토큰·프리미티브가 `docs/STYLEGUIDE.md`에 문서화되어 있고,
    /// 저장소 기본 개발 문서(`AGENTS.md`, `docs/CONVENTIONS.md`, `CONTRIBUTING.md`, `README.md`)가 이를 참조하는지 검사한다.
    #[test]
    fn styleguide_doc_stays_in_sync_with_palette_and_tokens() {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let root = manifest.join("../..");
        let styleguide_path = root.join("docs/STYLEGUIDE.md");
        let styleguide = std::fs::read_to_string(&styleguide_path)
            .expect("docs/STYLEGUIDE.md must exist at workspace docs/STYLEGUIDE.md");
        let theme_src = std::fs::read_to_string(manifest.join("src/ui/theme.rs")).unwrap();

        let palette_block = theme_src
            .split("pub struct Palette {")
            .nth(1)
            .and_then(|s| s.split('}').next())
            .expect("Palette struct definition must exist in src/ui/theme.rs");

        let mut field_count = 0;
        for line in palette_block.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("pub ")
                && let Some((field, _)) = rest.split_once(':')
            {
                let field = field.trim();
                field_count += 1;
                assert!(
                    styleguide.contains(&format!("`{field}`")),
                    "Palette field `{field}` is missing from docs/STYLEGUIDE.md"
                );
            }
        }
        assert_eq!(
            field_count, 40,
            "unexpected Palette field count: {field_count}"
        );

        for required in [
            "FONT_UI",
            "FONT_MONO",
            "TEXT_3XS",
            "TEXT_2XS",
            "TEXT_XS",
            "TEXT_SM",
            "TEXT_DETAIL",
            "TEXT_MD",
            "TEXT_LG",
            "TEXT_HEADING",
            "TEXT_XL",
            "TEXT_2XL",
            "RADIUS_XS",
            "RADIUS_SM",
            "RADIUS_MD",
            "RADIUS_LG",
            "RADIUS_XL",
            "SPACE_1",
            "SPACE_2",
            "SPACE_3",
            "SPACE_4",
            "DIALOG_WIDTH",
            "SETTINGS_MODAL_WIDTH",
            "SETTINGS_NAV_WIDTH",
            "SETTINGS_NAV_WIDTH_NARROW",
            "SETTINGS_BAND_HEIGHT",
            "SETTINGS_BAND_HEIGHT_NARROW",
            "SETTINGS_CONTENT_MAX_WIDTH",
            "CHAT_CONTENT_MAX_WIDTH",
            "SWITCH_WIDTH",
            "SWITCH_HEIGHT",
            "SWITCH_THUMB",
            "SWITCH_COMPACT_WIDTH",
            "SWITCH_COMPACT_HEIGHT",
            "SWITCH_COMPACT_THUMB",
            "COMMAND_PALETTE_WIDTH",
            "MODAL_BACKDROP",
            "AGENT_UNREAD",
            "TRANSPARENT",
            "ui::transparent",
            "SIDEBAR_ROW_HEIGHT",
            "PANEL_ROW_HEIGHT",
            "PANEL_TAB_HEIGHT",
            "PANE_HEADER_HEIGHT",
            "PANE_GAP",
            "PANE_CARD_INNER_RADIUS",
            "SPLIT_GUTTER_PILL_THICKNESS",
            "SPLIT_GUTTER_PILL_LENGTH",
            "workspace_surface_alpha",
            "STATUS_GROUP_ICON",
            "STATUS_GROUP_GAP",
            "ui::card",
            "ui::row",
            "ui::group",
            "ui::group_row",
            "ui::label",
            "ui::controls",
            "ui::primary",
            "ui::secondary",
            "ui::ghost",
            "ui::switch",
            "ui::segmented_control",
            "ui::segment",
            "ui::keycap",
            "ui::badge",
            "ui::error_banner",
            "ui::danger_confirm",
            "ui::modal_backdrop",
            "ICON_XS",
            "ICON_SM",
            "ICON_MD",
            "ICON_LG",
            "ICON_XL",
            "ui::icons::provider_icon",
            "ui::icons::agent_brand_icon",
            "ui::icons::provider_menu_icon",
            "ui::icons::agent_menu_icon",
            "프로바이더 아이콘",
        ] {
            assert!(
                styleguide.contains(required),
                "Design system token/primitive `{required}` must be documented in docs/STYLEGUIDE.md"
            );
        }

        for doc in [
            "AGENTS.md",
            "docs/CONVENTIONS.md",
            "CONTRIBUTING.md",
            "README.md",
        ] {
            let content = std::fs::read_to_string(root.join(doc))
                .unwrap_or_else(|e| panic!("failed to read {doc}: {e}"));
            assert!(
                content.contains("STYLEGUIDE.md"),
                "{doc} must reference docs/STYLEGUIDE.md by default"
            );
        }
    }

    #[test]
    fn smoked_glass_helpers_preserve_opaque_and_bound_translucent_alpha() {
        assert!(is_dark_palette(&DARK));
        assert!(!is_dark_palette(&LIGHT));

        assert_eq!(smoked_glass_chrome(DARK.sidebar, false, true), DARK.sidebar);
        let dark_chrome = smoked_glass_chrome(DARK.sidebar, true, true);
        assert!((dark_chrome.a - GLASS_TEXT_SURFACE_ALPHA).abs() < 1e-4);
        let light_chrome = smoked_glass_chrome(LIGHT.sidebar, true, false);
        assert!((light_chrome.a - GLASS_TEXT_SURFACE_ALPHA).abs() < 1e-4);

        assert_eq!(smoked_glass_stage(DARK.sidebar, false, true), DARK.sidebar);
        assert!((smoked_glass_stage(DARK.sidebar, true, true).a - 0.28).abs() < 1e-4);
        assert!((smoked_glass_stage(LIGHT.sidebar, true, false).a - 0.36).abs() < 1e-4);

        assert_eq!(
            smoked_glass_statusbar(DARK.sidebar, false, true),
            DARK.sidebar
        );
        assert!(
            (smoked_glass_statusbar(DARK.sidebar, true, true).a - GLASS_TEXT_SURFACE_ALPHA).abs()
                < 1e-4
        );

        assert_eq!(smoked_glass_popover(&DARK, false), DARK.popover);
        assert!((smoked_glass_popover(&DARK, true).a - 0.94).abs() < 1e-4);
        assert!((smoked_glass_popover(&LIGHT, true).a - 0.94).abs() < 1e-4);

        assert!(smoked_glass_bevel(false, true).a.abs() < 1e-6);
        assert!(smoked_glass_bevel(false, false).a.abs() < 1e-6);
        assert!(smoked_glass_bevel(true, true).a > 0.15 && smoked_glass_bevel(true, true).a < 0.35);
        assert!(smoked_glass_bevel(true, false).a > 0.8);
        assert_eq!(smoked_glass_border(false, true, DARK.border), DARK.border);
        assert!(smoked_glass_border(true, true, DARK.border).a > 0.1);
        assert!(smoked_glass_card(&DARK, true).a < 0.6);
        assert!(smoked_glass_segment_track(&DARK, true).a < 0.6);
    }

    /// 글래스 사이드바·상태바의 흐린 글자는 어떤 바탕화면이 비쳐도 읽혀야 한다(주황 바탕화면 회귀).
    #[test]
    fn glass_text_surfaces_keep_muted_text_readable_over_any_wallpaper() {
        let wallpapers = [
            hex(0x00ff_ffff),
            hex(0x0000_0000),
            hex(0x00ff_8c3c),
            hex(0x00ff_d23c),
            hex(0x003c_a0ff),
        ];
        let palettes = [&LIGHT, &DARK, &ABYSS, &TIDEPOOL, &GLOW, &PAPER];
        for p in palettes {
            let dark = is_dark_palette(p);
            let surfaces = [
                smoked_glass_chrome(p.sidebar, true, dark),
                smoked_glass_chrome(p.worktree_sidebar, true, dark),
                smoked_glass_statusbar(p.sidebar, true, dark),
            ];
            for wall in wallpapers {
                for surface in surfaces {
                    let bg = blend_over(surface, wall);
                    let ratio = contrast(p.muted_foreground, bg);
                    assert!(
                        ratio >= 3.0,
                        "muted text contrast {ratio:.2} < 3.0 (dark={dark}, wall={wall:?})"
                    );
                }
            }
        }
    }
}
