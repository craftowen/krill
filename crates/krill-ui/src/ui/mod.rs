//! UI 디자인 시스템 모듈(OWE-575).
//!
//! 색 토큰·타이포그래피·간격·반경·창 크롬 상수는 [`theme`], 공용 레이아웃·컴포넌트 프리미티브는 [`primitives`],
//! 브랜드·Lucide 아이콘은 [`icons`], 에이전트·워크트리 상태 인디케이터는 [`status`],
//! 터미널 테마 카탈로그·가져오기는 [`terminal_themes`]에 모은다.
//! 모든 UI/UX 작업은 [docs/STYLEGUIDE.md] 규범과 이 모듈의 토큰·프리미티브를 따른다.

mod app_themes;

pub use app_themes::{GRAPHITE, MIDNIGHT, MOCHA, ROSE_PINE, TOKYO_NIGHT, TRENCH};

pub mod icons;
pub mod plugin_themes;
pub mod primitives;
pub mod status;
pub mod terminal_themes;
pub mod theme;
pub mod theme_swatch;

/// macOS 메뉴바 템플릿 아이콘. 앱과 같은 Lucide 자산을 쓴다.
pub const MENU_BAR_ICON: gpui_kit_assets::IconName = gpui_kit_assets::IconName::SquareTerminal;
pub const MENU_BAR_ICON_SIZE: i32 = 18;

pub use icons::{ICON_LG, ICON_MD, ICON_SM, ICON_XL, ICON_XS};
pub use plugin_themes::{
    PLUGIN_APP_THEME_PREFIX, PluginAppThemeEntry, build_palette_from_tokens, plugin_app_themes,
    resolve_plugin_palette, set_plugin_app_themes,
};
pub use primitives::{
    BadgeTone, LabelDesc, SessionHoverCardSpec, badge, button_with_reserved_label,
    button_with_tooltip, button_with_tooltip_when, card, controls, danger_confirm, error_banner,
    field_label, format_short_time_ago, format_short_time_ago_secs, format_short_time_ago_secs_in,
    format_short_time_ago_secs_localized, ghost, group, group_row, keycap, label, modal_backdrop,
    modal_focus_scope, page_modal_size, primary, row, secondary, section_title, segment,
    segmented_control, session_hover_card_view, switch, switch_compact, titlebar_chrome,
    titlebar_double_click_count, titlebar_window_move_count, tooltip_view,
};
pub use terminal_themes::{
    BUILTIN_TERMINAL_THEMES, BuiltinTerminalTheme, CustomTerminalTheme,
    DEFAULT_TERMINAL_THEME_DARK, DEFAULT_TERMINAL_THEME_LIGHT, PLUGIN_TERMINAL_THEME_PREFIX,
    builtin_terminal_theme, canonical_terminal_theme_name, discover_and_import_ghostty,
    discover_and_import_warp_themes, merge_custom_themes, parse_warp_theme_yaml,
    plugin_terminal_themes, resolve_terminal_theme, set_plugin_terminal_themes,
    terminal_theme_display_label,
};
pub use theme::{
    ABYSS, AGENT_UNREAD, APP_OWNS_TITLEBAR_DRAG, BOT_AVATAR_BACKGROUNDS, CHAT_CONTENT_MAX_WIDTH,
    COMMAND_PALETTE_WIDTH, DARK, DASHBOARD_LANE_MIN_WIDTH, DASHBOARD_SIZE, DIALOG_WIDTH,
    DIVIDER_HIT_PX, DarkUiTheme, FLOATING_SIZE, FONT_MONO, FONT_UI, GLOW, LIGHT, LightUiTheme,
    MODAL_BACKDROP, PANE_CARD_INNER_RADIUS, PANE_GAP, PANE_HEADER_HEIGHT, PANEL_ROW_HEIGHT,
    PANEL_TAB_HEIGHT, PAPER, Palette, RADIUS_LG, RADIUS_MD, RADIUS_SM, RADIUS_XL, RADIUS_XS,
    SETTINGS_BAND_HEIGHT, SETTINGS_BAND_HEIGHT_NARROW, SETTINGS_CONTENT_MAX_WIDTH,
    SETTINGS_MODAL_WIDTH, SETTINGS_NAV_WIDTH, SETTINGS_NAV_WIDTH_NARROW, SIDEBAR_EMPTY_PY,
    SIDEBAR_HEADER_HEIGHT, SIDEBAR_ROW_HEIGHT, SPACE_1, SPACE_2, SPACE_3, SPACE_4,
    SPLIT_GUTTER_PILL_LENGTH, SPLIT_GUTTER_PILL_THICKNESS, STATE_DOT, STATUS_BAR_BUTTON_HEIGHT,
    STATUS_BAR_HEIGHT, STATUS_GROUP_GAP, STATUS_GROUP_ICON, STATUS_PROVIDER_BODY_MAX_HEIGHT,
    STATUS_PROVIDER_CHROME_RESERVE, SWITCH_COMPACT_HEIGHT, SWITCH_COMPACT_THUMB,
    SWITCH_COMPACT_WIDTH, SWITCH_HEIGHT, SWITCH_THUMB, SWITCH_WIDTH, TAB_BAR_HEIGHT,
    TAB_INACTIVE_OPACITY, TAB_MAX_WIDTH, TAB_MIN_WIDTH, TERMINAL_DARK, TERMINAL_GHOSTTY_DARK,
    TERMINAL_LIGHT, TERMINAL_TANGO_LIGHT, TEXT_2XL, TEXT_2XS, TEXT_3XS, TEXT_DETAIL, TEXT_HEADING,
    TEXT_LG, TEXT_MD, TEXT_SM, TEXT_XL, TEXT_XS, TIDEPOOL, TITLEBAR_HEIGHT, TRAFFIC_LIGHT_INSET,
    TRAFFIC_LIGHT_PAD, TRANSPARENT, TerminalThemeSource, UiThemeSettings, VOICE_PILL_BG,
    VOICE_PILL_BORDER, VOICE_PILL_CANCEL_BORDER, VOICE_PILL_CONTROL_BG, VOICE_PILL_CONTROL_HOVER,
    VOICE_PILL_DONE_BORDER, VOICE_PILL_FAIL_BORDER, VOICE_PILL_FAIL_TEXT, VOICE_PILL_FG,
    VOICE_PILL_JADE, VOICE_PILL_JADE_SOFT, VOICE_PILL_RED, agent_state_color, apply,
    bot_avatar_background, color_mix, git_status_color, hex, hexa, is_dark_palette,
    new_bot_band_fill, palette, palette_for, set_theme_settings, smoked_glass_bevel,
    smoked_glass_border, smoked_glass_card, smoked_glass_chrome, smoked_glass_header_sheen,
    smoked_glass_popover, smoked_glass_segment_track, smoked_glass_stage, smoked_glass_statusbar,
    tab_tag_color, terminal_surface, terminal_surface_alpha, terminal_theme,
    terminal_theme_for_mode, titlebar, transparent, workspace_surface_alpha,
};
pub use theme_swatch::theme_swatch;
