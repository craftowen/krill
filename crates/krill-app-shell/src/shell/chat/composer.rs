// Composer pattern adapted from Orca NativeChatComposerField.tsx (MIT).
// Copyright (c) 2026 Lovecast Inc.
use super::*;
use gpui::prelude::FluentBuilder as _;
use gpui::{Focusable as _, StatefulInteractiveElement as _, px};
use gpui_component::{Icon, IconName, Selectable as _, progress::ProgressCircle, tooltip::Tooltip};
use krill_app_core::i18n::catalog::bots as btext;

#[derive(Default)]
struct DismissedComposerPopovers {
    quick_menu: Option<ChatKey>,
    model_picker: Option<ChatKey>,
    effort_picker: Option<ChatKey>,
    permission_picker: Option<ChatKey>,
    agy_picker: Option<ChatKey>,
    bot_agent_picker: Option<ChatKey>,
}

impl gpui::Global for DismissedComposerPopovers {}

pub(super) fn agent_display_name(agent: &str) -> String {
    match agent.to_ascii_lowercase().as_str() {
        "claude" => "Claude".to_string(),
        "codex" => "Codex".to_string(),
        "gemini" => "Gemini".to_string(),
        "agy" | "antigravity" => "Antigravity".to_string(),
        "opencode" => "OpenCode".to_string(),
        "cursor" => "Cursor".to_string(),
        "pi" => "Pi".to_string(),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                None => ctext::AGENT_FALLBACK.get().to_string(),
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
            }
        }
    }
}

pub(super) fn fallback_choices_for_agent(agent: &str) -> (Vec<ComposerModelItem>, Vec<String>) {
    let (models, efforts) = krill_bots_ui::agent_models::builtin(agent);
    let models = models
        .iter()
        .map(|m| ComposerModelItem {
            id: m.id.to_owned(),
            label: if m.id == "default" {
                ctext::MODEL_DEFAULT.get().to_owned()
            } else {
                m.label.to_owned()
            },
            efforts: m.efforts.iter().map(|e| (*e).to_owned()).collect(),
            default_effort: m.default_effort.map(str::to_owned),
        })
        .collect();
    (models, efforts.iter().map(|e| (*e).to_owned()).collect())
}

/// `claude-opus-5-5` reads as `opus 5.5`, the way the phone shows it. Other labels stay as reported.
pub(super) fn short_model_name(text: &str) -> String {
    let lower = text.to_lowercase();
    let name = lower.split(['(', '[']).next().unwrap_or_default().trim();
    let Some(rest) = name.strip_prefix("claude-") else {
        return name
            .strip_prefix("claude ")
            .map_or_else(|| text.to_owned(), str::to_owned);
    };
    let mut parts: Vec<_> = rest.split('-').collect();
    if parts
        .last()
        .is_some_and(|part| part.len() == 8 && part.bytes().all(|b| b.is_ascii_digit()))
    {
        parts.pop();
    }
    let digits = parts
        .iter()
        .rev()
        .take_while(|part| part.bytes().all(|b| b.is_ascii_digit()))
        .count()
        .min(2);
    match parts.split_at(parts.len() - digits) {
        (family, []) => family.join("-"),
        (family, version) => format!("{} {}", family.join("-"), version.join(".")),
    }
}

#[cfg(test)]
fn effort_bars(effort: &str) -> Option<usize> {
    match effort {
        "minimal" | "low" => Some(1),
        "medium" => Some(2),
        "high" => Some(3),
        "xhigh" | "very_high" | "very-high" => Some(4),
        "max" | "ultra" => Some(5),
        _ => None,
    }
}

pub(super) fn effort_text(effort: &str) -> String {
    match effort.trim().to_ascii_lowercase().as_str() {
        "minimal" => ctext::EFFORT_MINIMAL.get().to_owned(),
        "low" => ctext::EFFORT_LOW.get().to_owned(),
        "medium" => ctext::EFFORT_MEDIUM.get().to_owned(),
        "high" => ctext::EFFORT_HIGH.get().to_owned(),
        "xhigh" | "x-high" | "extra-high" | "very_high" | "very-high" => {
            ctext::EFFORT_XHIGH.get().to_owned()
        }
        "max" => ctext::EFFORT_MAX.get().to_owned(),
        "ultra" => ctext::EFFORT_ULTRA.get().to_owned(),
        "none" => ctext::EFFORT_NONE.get().to_owned(),
        "off" => ctext::EFFORT_OFF.get().to_owned(),
        "auto" => ctext::EFFORT_AUTO.get().to_owned(),
        "default" => ctext::EFFORT_DEFAULT.get().to_owned(),
        _ => effort.trim().to_owned(),
    }
}

/// Formats a token count compactly for the composer context badge (e.g. `84k`, `200k`, `1M`).
#[must_use]
pub(crate) fn format_compact_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        let tenths = tokens.saturating_add(50_000) / 100_000;
        if tenths.is_multiple_of(10) {
            format!("{}M", tenths / 10)
        } else {
            format!("{}.{}M", tenths / 10, tenths % 10)
        }
    } else if tokens >= 10_000 {
        format!("{}k", tokens.saturating_add(500) / 1_000)
    } else if tokens >= 1_000 {
        let tenths = tokens.saturating_add(50) / 100;
        if tenths.is_multiple_of(10) {
            format!("{}k", tenths / 10)
        } else {
            format!("{}.{}k", tenths / 10, tenths % 10)
        }
    } else {
        tokens.to_string()
    }
}

/// Builds `(percent, badge_label, tooltip)` for the composer context usage badge.
#[must_use]
pub(crate) fn format_context_badge_label(
    usage: Option<&ContextUsageSnapshot>,
    fallback_pct: Option<u8>,
) -> Option<(u8, String, String)> {
    if let Some(u) = usage
        && let Some(pct) = u.percent()
    {
        let used_s = format_compact_tokens(u.used_tokens());
        let win_s = format_compact_tokens(u.context_window_tokens);
        let badge = format!("{pct}% · {used_s}/{win_s}");
        let tip = ctext::CONTEXT_BREAKDOWN_TIP
            .get()
            .replace("{percent}", &pct.to_string())
            .replace("{used}", &used_s)
            .replace("{window}", &win_s)
            .replace("{input}", &format_compact_tokens(u.input_tokens))
            .replace(
                "{cache_read}",
                &format_compact_tokens(u.cache_read_input_tokens),
            )
            .replace(
                "{cache_write}",
                &format_compact_tokens(u.cache_creation_input_tokens),
            )
            .replace("{output}", &format_compact_tokens(u.output_tokens));
        return Some((pct, badge, tip));
    }
    let pct = fallback_pct?;
    let badge = format!("{pct}%");
    let tip = ctext::CONTEXT_USED
        .get()
        .replace("{percent}", &pct.to_string());
    Some((pct, badge, tip))
}

/// Computes remaining milliseconds in the prompt cache TTL window, or `None` when expired/inactive.
#[must_use]
pub(crate) fn prompt_cache_remaining_ms(
    completed_at_ms: u64,
    now_ms: u64,
    ttl_ms: u64,
) -> Option<u64> {
    if completed_at_ms == 0 || ttl_ms == 0 || now_ms < completed_at_ms {
        return None;
    }
    let elapsed = now_ms.saturating_sub(completed_at_ms);
    if elapsed >= ttl_ms {
        return None;
    }
    Some(ttl_ms.saturating_sub(elapsed))
}

/// Formats remaining prompt cache milliseconds as `m:ss` (rounding up seconds, matching Orca's `CacheTimer`).
#[must_use]
pub(crate) fn format_prompt_cache_countdown(remaining_ms: u64) -> String {
    let secs = remaining_ms.div_ceil(1_000);
    let mins = secs / 60;
    let rem = secs % 60;
    format!("{mins}:{rem:02}")
}

pub(super) fn model_is_selected(active: Option<&str>, id: &str) -> bool {
    active.is_some_and(|active| active == id || active.starts_with(&format!("claude-{id}-")))
}

pub(super) fn has_exact_model_match(active: Option<&str>, models: &[ComposerModelItem]) -> bool {
    active.is_some_and(|active| models.iter().any(|item| item.id == active))
}

pub(super) fn model_choice_is_selected(
    active: Option<&str>,
    id: &str,
    has_exact_match: bool,
) -> bool {
    if has_exact_match {
        active == Some(id)
    } else {
        model_is_selected(active, id)
    }
}

/// Maps backend English composer status reasons and apply errors to concise localized 1-line
/// Korean/English copy (`CHAT-10`, `CHAT-11`). Never leaks raw English strings into the popover.
pub(super) fn localize_composer_notice(raw: Option<&str>, supported: bool) -> Option<SharedString> {
    if let Some(text) = raw.map(str::trim).filter(|t| !t.is_empty()) {
        let lower = text.to_ascii_lowercase();
        let localized = if lower.starts_with("wait for") {
            ctext::PICKER_WAIT.get()
        } else if lower.contains("still loading") || lower.contains("starting") {
            ctext::PICKER_LOADING.get()
        } else if lower.contains("not found") || lower.contains("no such file") {
            ctext::PICKER_CLI_NOT_FOUND.get()
        } else if lower.contains("1.4.12")
            || lower.contains("0.164.0")
            || lower.contains("2.1.311")
            || lower.contains("too old")
            || lower.contains("upgrade")
            || lower.contains("requires")
        {
            ctext::PICKER_CLI_TOO_OLD.get()
        } else if lower.contains("did not return its model list") || lower.contains("model list") {
            ctext::PICKER_LIST_FAILED.get()
        } else if lower.contains("windows") {
            ctext::PICKER_WINDOWS_UNAVAILABLE.get()
        } else if lower.contains("confirm in term") || lower.contains("asked for confirmation") {
            ctext::PICKER_CONFIRM_IN_TERM.get()
        } else if lower.contains("not recognized")
            || lower.contains("not confirmed")
            || lower.contains("reject")
            || lower.contains("failed")
        {
            ctext::PICKER_NOT_CONFIRMED.get()
        } else if lower.contains("does not expose")
            || lower.contains("not in this session")
            || lower.contains("cannot switch")
            || lower.contains("unsupported")
        {
            ctext::PICKER_SESSION_UNAVAILABLE.get()
        } else if !supported {
            ctext::PICKER_UNAVAILABLE.get()
        } else {
            ctext::PICKER_NOT_CONFIRMED.get()
        };
        return Some(SharedString::from(localized));
    }
    (!supported).then(|| SharedString::from(ctext::PICKER_UNAVAILABLE.get()))
}

fn composer_popup(palette: &ui::Palette) -> gpui::Div {
    composer_popup_at(palette, false)
}

/// Above the composer, under the control that opened it (Orca's model picker sits at the right).
fn composer_popup_at(palette: &ui::Palette, right: bool) -> gpui::Div {
    div()
        .occlude()
        .absolute()
        .when(right, gpui::Styled::right_0)
        .when(!right, gpui::Styled::left_0)
        .bottom_full()
        .mb_1p5()
        .w(px(280.))
        .max_w_full()
        .rounded(ui::RADIUS_LG)
        .border_1()
        .border_color(palette.border)
        .bg(palette.popover)
        .shadow_lg()
        .p_1p5()
        .flex()
        .flex_col()
        .gap_0p5()
}

fn popup_row(palette: &ui::Palette, id: SharedString, enabled: bool) -> gpui::Stateful<gpui::Div> {
    let hover = palette.muted;
    div()
        .id(id)
        .role(gpui::Role::ListBoxOption)
        .w_full()
        .min_h(px(28.))
        .px_2()
        .rounded(ui::RADIUS_SM)
        .flex()
        .items_center()
        .justify_between()
        .text_size(ui::TEXT_SM)
        .text_color(if enabled {
            palette.foreground
        } else {
            palette.muted_foreground
        })
        .when(enabled, |row| {
            row.cursor_pointer().hover(move |style| style.bg(hover))
        })
}

fn popup_heading(palette: &ui::Palette, text: &'static str) -> gpui::Div {
    div()
        .px_2()
        .pt_1()
        .pb_0p5()
        .text_size(ui::TEXT_XS)
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(palette.muted_foreground)
        .child(text)
}

pub(super) fn effort_rank(raw: &str) -> usize {
    match raw.trim().to_ascii_lowercase().as_str() {
        "none" | "off" => 0,
        "minimal" => 1,
        "low" => 2,
        "medium" => 3,
        "high" => 4,
        "xhigh" | "x-high" | "extra-high" | "very_high" | "very-high" => 5,
        "max" => 6,
        "ultra" => 7,
        _ => usize::MAX,
    }
}

pub(super) fn sort_effort_choices(mut efforts: Vec<String>) -> Vec<String> {
    efforts.sort_by_key(|effort| effort_rank(effort));
    efforts
}

pub(super) fn resolved_efforts_for_model(
    agent: &str,
    meta: Option<&ComposerMeta>,
    selected_model_id: Option<&str>,
) -> Vec<String> {
    if meta.is_some_and(|m| m.supported && !m.effort_supported) {
        return Vec::new();
    }
    let trimmed_agent = agent.trim();
    let (_, fallback_efforts) = if trimmed_agent.is_empty() {
        (Vec::new(), Vec::new())
    } else {
        fallback_choices_for_agent(trimmed_agent)
    };
    let claude = trimmed_agent.eq_ignore_ascii_case("claude");
    if let Some(m) = meta {
        let matched = selected_model_id.and_then(|id| {
            m.models.iter().find(|item| item.id == id).or_else(|| {
                m.models
                    .iter()
                    .find(|item| model_is_selected(Some(id), &item.id))
            })
        });
        if let Some(item) = matched {
            if !item.efforts.is_empty() {
                return sort_effort_choices(item.efforts.clone());
            }
            if claude {
                if !m.efforts.is_empty() {
                    return sort_effort_choices(m.efforts.clone());
                }
                if !m.supported {
                    return sort_effort_choices(fallback_efforts);
                }
                return Vec::new();
            }
            if m.supported {
                // Codex/Agy per-model effort lists are authoritative (standalone models have `[]`).
                return Vec::new();
            }
            if !m.efforts.is_empty() {
                return sort_effort_choices(m.efforts.clone());
            }
            return sort_effort_choices(fallback_efforts);
        }
        if !m.efforts.is_empty() {
            return sort_effort_choices(m.efforts.clone());
        }
        if m.supported {
            return Vec::new();
        }
    }
    sort_effort_choices(fallback_efforts)
}

pub(super) fn resolved_composer_choices(
    agent: &str,
    meta: Option<&ComposerMeta>,
) -> (Vec<ComposerModelItem>, Vec<String>) {
    let trimmed_agent = agent.trim();
    let (fallback_models, _) = if trimmed_agent.is_empty() {
        (Vec::new(), Vec::new())
    } else {
        fallback_choices_for_agent(trimmed_agent)
    };
    // A busy Claude session only reports its configured model, so keep every native alias listed.
    let claude = trimmed_agent.eq_ignore_ascii_case("claude");
    let models = meta
        .filter(|m| !m.models.is_empty() && (m.supported || !claude))
        .map_or(fallback_models, |m| m.models.clone());
    let active_id = meta.and_then(|m| m.current_model_id.as_deref().or(m.model.as_deref()));
    let efforts = resolved_efforts_for_model(trimmed_agent, meta, active_id);
    (models, efforts)
}

#[derive(Default)]
struct ComposerPopovers {
    quick_menu: Option<AnyElement>,
    model_picker: Option<AnyElement>,
    provider_picker: Option<AnyElement>,
    bot_agent_picker: Option<AnyElement>,
    effort_picker: Option<AnyElement>,
    permission_popover: Option<AnyElement>,
    agy_auth_popover: Option<AnyElement>,
    resume_search_popover: Option<AnyElement>,
    autocomplete_popover: Option<AnyElement>,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "composer popover visibility flags represent orthogonal picker states"
)]
struct ComposerPopoverParams<'a> {
    pane: super::super::PaneId,
    key: &'a ChatKey,
    input_state: &'a gpui::Entity<TextareaState>,
    effective_model: Option<&'a str>,
    effective_effort: Option<&'a str>,
    effort_choices: &'a [String],
    selected_provider_id: Option<&'a str>,
    supported: bool,
    effort_supported: bool,
    show_effort: bool,
    bot_perm: Option<(&'a krill_proto::bots::BotId, krill_proto::agent::Permission)>,
    quick_menu_open: bool,
    model_picker_open: bool,
    provider_picker_open: bool,
    bot_agent_picker_open: bool,
    effort_picker_open: bool,
    permission_picker_open: bool,
    agy_auth_open: bool,
    autocomplete_open: bool,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "composer toolbar flags represent orthogonal picker and pending states"
)]
struct ComposerToolbarParams {
    pane: super::super::PaneId,
    key: ChatKey,
    input_state: gpui::Entity<TextareaState>,
    no_agent: bool,
    selected_provider_id: Option<String>,
    bot_agent_chip: Option<(String, bool)>,
    bot_agent_picker_open: bool,
    staged_switch_label: Option<String>,
    model_label: String,
    effort_label: String,
    is_pending: bool,
    show_effort: bool,
    quick_menu_open: bool,
    model_picker_open: bool,
    provider_picker_open: bool,
    effort_picker_open: bool,
    permission_picker_open: bool,
    bot_permission: Option<krill_proto::agent::Permission>,
    context_ring: Option<AnyElement>,
    cache_timer_pill: Option<AnyElement>,
    primary_action: super::ComposerPrimaryAction,
    blocked_reason: Option<super::ChatSubmitBlock>,
    narrow_toolbar: bool,
    ultra_narrow_toolbar: bool,
}

impl Shell {
    #[inline(never)]
    fn render_chat_model_picker_popovers(
        &self,
        params: &ComposerPopoverParams<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Option<AnyElement>, Option<AnyElement>) {
        let palette = ui::palette(cx);
        let muted_fg = palette.muted_foreground;
        let pane = params.pane;
        let key = params.key;
        let input_state = params.input_state;
        let effective_model = params.effective_model;
        let effective_effort = params.effective_effort;
        let effort_choices = params.effort_choices;
        let supported = params.supported;
        let effort_supported = params.effort_supported;
        let show_effort = params.show_effort;
        let meta = self.chat.logs.get(key).map(|l| &l.meta);

        let model_picker = params.model_picker_open.then(|| {
            let filtered_models = self.filtered_model_choices(key, cx);
            let (kbd_selected_idx, search_input, list_scroll, query_empty) =
                self.chat.composer_popover.get(key).map_or_else(
                    || (0, None, gpui::ScrollHandle::new(), true),
                    |p| {
                        let empty = p.search_input.as_ref().map_or_else(
                            || p.query.trim().is_empty(),
                            |si| si.read(cx).value().trim().is_empty(),
                        );
                        (
                            p.selected_idx,
                            p.search_input.clone(),
                            p.list_scroll.clone(),
                            empty,
                        )
                    },
                );
            let models_loading = filtered_models.is_empty()
                && query_empty
                && (meta.is_some_and(|m| m.models_loading)
                    || self.chat.composer_models_in_flight.contains_key(key));
            let models_error = (filtered_models.is_empty() && query_empty && !models_loading)
                .then(|| meta.and_then(|m| m.models_error.as_deref()))
                .flatten();
            let active_model = effective_model.map(str::to_owned);
            let picker_agent = self.chat_agent_id(key, cx);
            let (all_picker_models, _) = resolved_composer_choices(&picker_agent, meta);
            let has_exact_match =
                has_exact_model_match(active_model.as_deref(), &all_picker_models)
                    || has_exact_model_match(active_model.as_deref(), &filtered_models);
            let active_effort = effective_effort.map(str::to_owned);
            let has_apply_error = meta.is_some_and(|m| m.apply_error.is_some());
            let zero_restart_bot =
                self.is_bot_session_structured(key) || self.is_bot_session_at_rest(key);
            let restart_action = (!zero_restart_bot)
                .then(|| {
                    meta.filter(|m| m.restart_required).and_then(|m| {
                        let (host, sid) = key;
                        let unpaused_bot = self
                            .sidebar_bots
                            .iter()
                            .find(|b| {
                                b.host == *host && b.sessions.iter().any(|s| s.session_id == *sid)
                            })
                            .map(|b| !b.paused)
                            .or_else(|| {
                                let bid = self.bound_bot_id_for_chat(key, cx)?;
                                Some(
                                    !self
                                        .sidebar_bots
                                        .iter()
                                        .find(|b| b.host == *host && b.id == bid)
                                        .is_some_and(|b| b.paused),
                                )
                            })
                            .unwrap_or(false);
                        unpaused_bot.then(|| (key.clone(), m.requested_model.clone()))
                    })
                })
                .flatten();
            // Plan A Pillar 1: render `chat-model-picker-reason` ONLY on apply error or unsupported.
            let notice = if let Some(err) = meta.and_then(|m| m.apply_error.as_deref()) {
                localize_composer_notice(Some(err), true)
            } else if !supported && models_error.is_none() && !models_loading {
                localize_composer_notice(meta.and_then(|m| m.unavailable_reason.as_deref()), false)
            } else {
                None
            };
            let close_key = key.clone();
            let up_key = key.clone();
            let down_key = key.clone();
            let enter_key = key.clone();
            let esc_key = key.clone();
            let esc_focus = input_state.clone();
            let enter_search = search_input.clone();
            let esc_search = search_input.clone();
            let effort_items = effort_choices.to_vec();
            let mut popup = composer_popup_at(palette, true)
                .w(px(300.))
                .id(SharedString::from(format!(
                    "chat-model-picker-{}",
                    pane.get()
                )))
                .debug_selector(|| "chat-model-picker".into())
                .capture_action(cx.listener(
                    move |this, _: &gpui_component::input::MoveUp, window, cx| {
                        if this.step_chat_model_picker(&up_key, -1, cx) {
                            window.prevent_default();
                            cx.stop_propagation();
                            cx.notify();
                        }
                    },
                ))
                .capture_action(cx.listener(
                    move |this, _: &gpui_component::input::MoveDown, window, cx| {
                        if this.step_chat_model_picker(&down_key, 1, cx) {
                            window.prevent_default();
                            cx.stop_propagation();
                            cx.notify();
                        }
                    },
                ))
                .capture_action(cx.listener(
                    move |this, action: &gpui_component::input::Enter, window, cx| {
                        if action.secondary || action.shift {
                            return;
                        }
                        if enter_search.as_ref().is_some_and(|si| {
                            krill_app_core::jump::entity_input_is_composing(si, window, cx)
                        }) {
                            return;
                        }
                        if this.accept_chat_model_picker(&enter_key, cx) {
                            window.prevent_default();
                            cx.stop_propagation();
                        }
                    },
                ))
                .capture_action(cx.listener(
                    move |this, _: &gpui_component::input::Escape, window, cx| {
                        if esc_search.as_ref().is_some_and(|si| {
                            krill_app_core::jump::entity_input_is_composing(si, window, cx)
                        }) {
                            return;
                        }
                        if this.chat.composer_popover.remove(&esc_key).is_some() {
                            this.stop_composer_models_retry(&esc_key);
                            window.prevent_default();
                            cx.stop_propagation();
                            esc_focus.update(cx, |state, cx| state.focus(window, cx));
                            cx.notify();
                        }
                    },
                ))
                // Orca `#47587`: clicking or dragging the picker's scrollbar must not close it.
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down_out(cx.listener(move |this, _, _, cx| {
                    this.chat.composer_popover.remove(&close_key);
                    this.stop_composer_models_retry(&close_key);
                    cx.notify();
                }));
            if let Some(search_input) = search_input {
                // CHAT-17: Keep model search placeholder in sync across live language switches.
                krill_app_core::i18n::sync_input_placeholder(
                    &search_input,
                    ctext::PICKER_MODEL_SEARCH_PLACEHOLDER.get(),
                    window,
                    cx,
                );
                popup = popup.child(
                    div()
                        .id(SharedString::from(format!(
                            "chat-model-search-{}",
                            pane.get()
                        )))
                        .debug_selector(|| "chat-model-search".into())
                        .pb_1()
                        .child(gpui_component::input::Input::new(&search_input).small()),
                );
            } else {
                popup = popup.child(popup_heading(palette, ctext::PICKER_MODEL.get()));
            }
            let list_el = div()
                .id(SharedString::from(format!(
                    "chat-model-list-{}",
                    pane.get()
                )))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .track_scroll(&list_scroll)
                .max_h(px(220.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_0p5();
            let list_el = if filtered_models.is_empty() {
                if models_loading {
                    list_el.child(
                        div()
                            .id(SharedString::from(format!(
                                "chat-model-loading-{}",
                                pane.get()
                            )))
                            .debug_selector(|| "chat-model-loading".into())
                            .px_2()
                            .py_1p5()
                            .text_size(ui::TEXT_XS)
                            .text_color(muted_fg)
                            .child(ctext::PICKER_MODEL_LOADING.get()),
                    )
                } else if let Some(err) = models_error {
                    let retry_key = key.clone();
                    let err_text = localize_composer_notice(Some(err), false)
                        .unwrap_or_else(|| SharedString::from(ctext::PICKER_LIST_FAILED.get()));
                    list_el.child(
                        div()
                            .px_2()
                            .py_1p5()
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_size(ui::TEXT_XS)
                                    .text_color(muted_fg)
                                    .child(err_text),
                            )
                            .child(
                                div().flex().child(
                                    ui::secondary(
                                        SharedString::from(format!(
                                            "chat-model-retry-{}",
                                            pane.get()
                                        )),
                                        ctext::PICKER_MODEL_RETRY.get(),
                                    )
                                    .debug_selector(|| "chat-model-retry".into())
                                    .xsmall()
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.retry_chat_composer_models(&retry_key, cx);
                                        },
                                    )),
                                ),
                            ),
                    )
                } else {
                    list_el.child(
                        div()
                            .debug_selector(|| "chat-model-no-match".into())
                            .px_2()
                            .py_1p5()
                            .text_size(ui::TEXT_XS)
                            .text_color(muted_fg)
                            .child(ctext::PICKER_MODEL_NO_MATCH.get()),
                    )
                }
            } else {
                list_el.children(filtered_models.into_iter().enumerate().map(|(idx, item)| {
                    let id = item.id;
                    let is_selected =
                        model_choice_is_selected(active_model.as_deref(), &id, has_exact_match);
                    let is_kbd = kbd_selected_idx == idx;
                    let key = key.clone();
                    let option_id = id.clone();
                    let selector_id = id.clone();
                    let enabled = supported;
                    popup_row(
                        palette,
                        SharedString::from(format!("chat-model-option-{id}-{}", pane.get())),
                        enabled,
                    )
                    .debug_selector(move || format!("chat-model-option-{selector_id}"))
                    .when(is_kbd, |row| row.bg(palette.muted))
                    .child(div().min_w_0().truncate().child(item.label))
                    .when(is_selected, |row| {
                        row.child(Icon::new(IconName::Check).size(px(ui::ICON_SM)))
                    })
                    .when(enabled, |row| {
                        row.on_click(cx.listener(move |this, _, _, cx| {
                            // Plan A Pillar 4: clicking a model applies optimistically and
                            // KEEPS POPOVER OPEN so effort can be adjusted right below.
                            this.select_chat_model(&key, &option_id, cx);
                        }))
                    })
                }))
            };
            popup
                .child(list_el)
                .when(show_effort, |popup| {
                    popup
                        .child(div().h_px().w_full().my_1().bg(palette.border))
                        .child(popup_heading(palette, ctext::PICKER_EFFORT.get()))
                        .child(ui::segmented_control(
                            palette,
                            effort_items.into_iter().map(|effort| {
                                let is_selected = active_effort
                                    .as_deref()
                                    .is_some_and(|cur| cur.eq_ignore_ascii_case(&effort));
                                let key = key.clone();
                                let option_effort = effort.clone();
                                let selector_effort = effort.clone();
                                let focus_input = input_state.clone();
                                ui::segment(
                                    palette,
                                    SharedString::from(format!(
                                        "chat-effort-option-{effort}-{}",
                                        pane.get()
                                    )),
                                    effort_text(&effort),
                                    is_selected,
                                )
                                .debug_selector(move || {
                                    format!("chat-effort-option-{selector_effort}")
                                })
                                .xsmall()
                                .disabled(!effort_supported)
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.select_chat_effort(&key, &option_effort, cx);
                                        if !focus_input.read(cx).focus_handle(cx).is_focused(window)
                                        {
                                            focus_input
                                                .update(cx, |state, cx| state.focus(window, cx));
                                        }
                                    },
                                ))
                            }),
                        ))
                })
                .children(notice.map(|notice| {
                    div()
                        .id(SharedString::from(format!(
                            "chat-model-picker-reason-{}",
                            pane.get()
                        )))
                        .debug_selector(|| "chat-model-picker-reason".into())
                        .px_2()
                        .pt_1()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(
                            div()
                                .text_size(ui::TEXT_XS)
                                .text_color(if has_apply_error {
                                    palette.destructive
                                } else {
                                    muted_fg
                                })
                                .child(notice),
                        )
                        .when_some(restart_action, |d, (restart_key, requested_model)| {
                            d.child(
                                div().flex().child(
                                    ui::secondary(
                                        SharedString::from(format!(
                                            "chat-model-picker-apply-restart-{}",
                                            pane.get()
                                        )),
                                        krill_app_core::i18n::catalog::bots::CHAT_APPLY_RESTART_BTN
                                            .get(),
                                    )
                                    .debug_selector(|| "chat-model-picker-apply-restart".into())
                                    .xsmall()
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.apply_model_and_restart_bot_session(
                                                &restart_key,
                                                requested_model.clone(),
                                                cx,
                                            );
                                        },
                                    )),
                                ),
                            )
                        })
                }))
                .into_any_element()
        });

        // Plan A Pillar 3: standalone 1-row effort mini segmented popover.
        let effort_picker = (params.effort_picker_open && show_effort).then(|| {
            let active_effort = effective_effort.map(str::to_owned);
            let close_key = key.clone();
            let effort_items = effort_choices.to_vec();
            composer_popup_at(palette, true)
                .w_auto()
                .id(SharedString::from(format!(
                    "chat-effort-picker-{}",
                    pane.get()
                )))
                .debug_selector(|| "chat-effort-picker".into())
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down_out(cx.listener(move |this, _, _, cx| {
                    this.chat.composer_popover.remove(&close_key);
                    cx.notify();
                }))
                .child(ui::segmented_control(
                    palette,
                    effort_items.into_iter().map(|effort| {
                        let is_selected = active_effort
                            .as_deref()
                            .is_some_and(|cur| cur.eq_ignore_ascii_case(&effort));
                        let key = key.clone();
                        let option_effort = effort.clone();
                        let selector_effort = effort.clone();
                        let focus_input = input_state.clone();
                        ui::segment(
                            palette,
                            SharedString::from(format!(
                                "chat-effort-option-{effort}-{}",
                                pane.get()
                            )),
                            effort_text(&effort),
                            is_selected,
                        )
                        .debug_selector(move || format!("chat-effort-option-{selector_effort}"))
                        .xsmall()
                        .disabled(!effort_supported)
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.select_chat_effort(&key, &option_effort, cx);
                                if !focus_input.read(cx).focus_handle(cx).is_focused(window) {
                                    focus_input.update(cx, |state, cx| state.focus(window, cx));
                                }
                            },
                        ))
                    }),
                ))
                .into_any_element()
        });

        (model_picker, effort_picker)
    }

    #[inline(never)]
    fn render_chat_composer_popovers(
        &self,
        params: &ComposerPopoverParams<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ComposerPopovers {
        let has_resume_search = self.chat.resume_search.contains_key(params.key);
        if !(params.quick_menu_open
            || params.model_picker_open
            || params.provider_picker_open
            || params.bot_agent_picker_open
            || params.permission_picker_open
            || params.agy_auth_open
            || params.autocomplete_open
            || has_resume_search
            || params.effort_picker_open && params.show_effort)
        {
            return ComposerPopovers::default();
        }
        let palette = ui::palette(cx);
        let muted_fg = palette.muted_foreground;
        let pane = params.pane;
        let key = params.key;
        let input_state = params.input_state;

        let quick_menu = params.quick_menu_open.then(|| {
            let close_key = key.clone();
            let attach_key = key.clone();
            composer_popup(palette)
                .id(SharedString::from(format!(
                    "chat-quick-menu-{}",
                    pane.get()
                )))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down_out(cx.listener(move |this, _, _, cx| {
                    this.chat.quick_menu.remove(&close_key);
                    cx.notify();
                }))
                .child(
                    popup_row(
                        palette,
                        SharedString::from(format!("chat-quick-attach-{}", pane.get())),
                        true,
                    )
                    .debug_selector(|| "chat-quick-attach".into())
                    .role(gpui::Role::Button)
                    .aria_label(ctext::ATTACH_FILE.get())
                    .child(
                        // A-07: Group icon + label on the left so `justify_between()` never
                        // pushes the label to the right edge when no shortcut slot is present.
                        div()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                gpui_component::Icon::new(IconName::File)
                                    .size(px(ui::ICON_SM))
                                    .text_color(palette.muted_foreground),
                            )
                            .child(div().min_w_0().truncate().child(ctext::ATTACH_FILE.get())),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.chat.quick_menu.remove(&attach_key);
                        this.prompt_for_chat_attachments(&attach_key, cx);
                        cx.notify();
                    })),
                )
                .child(div().h_px().w_full().my_0p5().bg(palette.border))
                .children(
                    ["/model", "/compact", "/clear", "/review"]
                        .into_iter()
                        .map(|cmd| {
                            let cmd_str = cmd.to_owned();
                            let input_state = input_state.clone();
                            let key = key.clone();
                            let slug = cmd.trim_start_matches('/').to_owned();
                            popup_row(
                                palette,
                                SharedString::from(format!("chat-quick-{slug}-{}", pane.get())),
                                true,
                            )
                            .debug_selector(move || format!("chat-quick-{slug}"))
                            .role(gpui::Role::Button)
                            .aria_label(cmd)
                            .child(cmd)
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.chat.quick_menu.remove(&key);
                                    if cmd_str == "/model" {
                                        this.toggle_chat_model_picker(&key, Some(window), cx);
                                        return;
                                    }
                                    let ac = this.chat.autocomplete.entry(key.clone()).or_default();
                                    ac.dismissed = Some((
                                        super::catalog::AutocompleteKind::Slash,
                                        0,
                                        cmd_str.trim_start_matches('/').to_owned(),
                                    ));
                                    ac.close();
                                    if cmd_str == "/clear" {
                                        // CHAT-11: Execute `/clear` directly instead of routing
                                        // through `submit_chat_prompt`, which would bypass clear
                                        // when `draft_attachments`, `side_chat_mode`, or
                                        // `editing_queued` is active.
                                        if let Some(clear_pane) = this.chat_pane(&key) {
                                            this.execute_chat_clear(
                                                &key,
                                                clear_pane,
                                                Some(window),
                                                cx,
                                            );
                                        }
                                        input_state.update(cx, |state, cx| {
                                            state.focus(window, cx);
                                        });
                                        return;
                                    }
                                    input_state.update(cx, |state, cx| {
                                        if state.value().trim().is_empty()
                                            && state.tokens().is_empty()
                                        {
                                            let len_u16 = state.value().encode_utf16().count();
                                            gpui::EntityInputHandler::replace_text_in_range(
                                                state,
                                                Some(0..len_u16),
                                                &format!("{cmd_str} "),
                                                window,
                                                cx,
                                            );
                                        } else {
                                            let prefix = if state
                                                .value()
                                                .chars()
                                                .next()
                                                .is_some_and(|ch| ch == ' ' || ch == '\t')
                                            {
                                                cmd_str.clone()
                                            } else {
                                                format!("{cmd_str} ")
                                            };
                                            gpui::EntityInputHandler::replace_text_in_range(
                                                state,
                                                Some(0..0),
                                                &prefix,
                                                window,
                                                cx,
                                            );
                                        }
                                        state.focus(window, cx);
                                    });
                                    cx.notify();
                                },
                            ))
                        }),
                )
                .into_any_element()
        });

        let (model_picker, effort_picker) =
            if params.model_picker_open || (params.effort_picker_open && params.show_effort) {
                self.render_chat_model_picker_popovers(params, window, cx)
            } else {
                (None, None)
            };

        let provider_picker = params.provider_picker_open.then(|| {
            let providers = self.available_chat_providers(&key.0, cx);
            let (kbd_selected_idx, list_scroll) = self.chat.composer_popover.get(key).map_or_else(
                || (0, gpui::ScrollHandle::new()),
                |p| (p.selected_idx, p.list_scroll.clone()),
            );
            let active_provider = params.selected_provider_id.map(str::to_owned);
            let close_key = key.clone();
            let list_el = div()
                .id(SharedString::from(format!(
                    "chat-provider-list-{}",
                    pane.get()
                )))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .track_scroll(&list_scroll)
                .max_h(px(220.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_0p5();
            let list_el = if providers.is_empty() {
                list_el.child(
                    div()
                        .id(SharedString::from(format!(
                            "chat-provider-picker-empty-{}",
                            pane.get()
                        )))
                        .debug_selector(|| "chat-provider-picker-empty".into())
                        .px_2()
                        .py_1p5()
                        .text_size(ui::TEXT_XS)
                        .text_color(muted_fg)
                        .child(ctext::NO_AGENT_NONE_INSTALLED_SHORT.get()),
                )
            } else {
                list_el.children(providers.into_iter().enumerate().map(|(idx, (id, label))| {
                    let is_selected = active_provider
                        .as_deref()
                        .is_some_and(|cur| cur.eq_ignore_ascii_case(&id));
                    let is_kbd = kbd_selected_idx == idx;
                    let key = key.clone();
                    let option_id = id.clone();
                    let selector_id = id.clone();
                    let focus_input = input_state.clone();
                    popup_row(
                        palette,
                        SharedString::from(format!("chat-provider-option-{id}-{}", pane.get())),
                        true,
                    )
                    .debug_selector(move || format!("chat-provider-option-{selector_id}"))
                    .when(is_kbd, |row| row.bg(palette.muted))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(ui::icons::agent_brand_icon(
                                &id,
                                ui::ICON_SM,
                                palette.foreground,
                            ))
                            .child(div().min_w_0().truncate().child(label)),
                    )
                    .when(is_selected, |row| {
                        row.child(Icon::new(IconName::Check).size(px(ui::ICON_SM)))
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_chat_provider(&key, &option_id, cx);
                        if !focus_input.read(cx).focus_handle(cx).is_focused(window) {
                            focus_input.update(cx, |state, cx| state.focus(window, cx));
                        }
                    }))
                }))
            };
            composer_popup_at(palette, true)
                .w(px(240.))
                .id(SharedString::from(format!(
                    "chat-provider-picker-{}",
                    pane.get()
                )))
                .debug_selector(|| "chat-provider-picker".into())
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down_out(cx.listener(move |this, _, _, cx| {
                    this.chat.composer_popover.remove(&close_key);
                    cx.notify();
                }))
                .child(popup_heading(palette, ctext::PROVIDER_PICKER_TITLE.get()))
                .child(list_el)
                .into_any_element()
        });

        let autocomplete_popover = params.autocomplete_open.then(|| {
            let Some(ac) = self.chat.autocomplete.get(key) else {
                return div().into_any_element();
            };
            let items = ac.items.clone();
            let loading = ac.loading;
            let selected = ac.selected.min(items.len().saturating_sub(1));
            let kind = ac
                .trigger
                .as_ref()
                .map_or(super::catalog::AutocompleteKind::File, |t| t.kind);
            let has_bots = items
                .iter()
                .any(|item| matches!(item.source, super::catalog::AutocompleteSource::Bot { .. }));
            let has_files = items
                .iter()
                .any(|item| matches!(item.source, super::catalog::AutocompleteSource::File));
            let heading: SharedString = match kind {
                super::catalog::AutocompleteKind::File => {
                    if has_bots && has_files {
                        format!(
                            "{} · {}",
                            ctext::AUTOCOMPLETE_BOTS.get(),
                            ctext::AUTOCOMPLETE_FILES.get()
                        )
                        .into()
                    } else if has_bots {
                        ctext::AUTOCOMPLETE_BOTS.get().into()
                    } else {
                        ctext::AUTOCOMPLETE_FILES.get().into()
                    }
                }
                super::catalog::AutocompleteKind::Slash => {
                    ctext::AUTOCOMPLETE_COMMANDS.get().into()
                }
            };
            let close_key = key.clone();
            let mut list_box = div()
                .id(SharedString::from(format!(
                    "chat-autocomplete-list-{}",
                    pane.get()
                )))
                .max_h(px(216.))
                .overflow_y_scroll()
                .track_scroll(&ac.scroll)
                .flex()
                .flex_col()
                .gap_0p5();
            for (idx, item) in items.iter().enumerate() {
                let is_selected = idx == selected;
                let accept_key = key.clone();
                let icon_name = match item.source {
                    super::catalog::AutocompleteSource::File => gpui_kit_assets::IconName::File,
                    super::catalog::AutocompleteSource::Skill => {
                        gpui_kit_assets::IconName::Sparkles
                    }
                    super::catalog::AutocompleteSource::Builtin
                    | super::catalog::AutocompleteSource::Command => {
                        gpui_kit_assets::IconName::Terminal
                    }
                    super::catalog::AutocompleteSource::Bot { .. } => {
                        gpui_kit_assets::IconName::Bot
                    }
                };
                let (badge, badge_warning) = match item.source {
                    super::catalog::AutocompleteSource::Skill => {
                        (Some(ctext::AUTOCOMPLETE_SKILL_BADGE.get()), false)
                    }
                    super::catalog::AutocompleteSource::Command => {
                        (Some(ctext::AUTOCOMPLETE_CMD_BADGE.get()), false)
                    }
                    super::catalog::AutocompleteSource::Bot { paused: true } => {
                        (Some(ctext::AUTOCOMPLETE_PAUSED_BADGE.get()), true)
                    }
                    super::catalog::AutocompleteSource::Bot { paused: false } => {
                        (Some(ctext::AUTOCOMPLETE_BOT_BADGE.get()), false)
                    }
                    super::catalog::AutocompleteSource::Builtin
                    | super::catalog::AutocompleteSource::File => (None, false),
                };
                let mut row = popup_row(
                    palette,
                    SharedString::from(format!("chat-autocomplete-option-{idx}-{}", pane.get())),
                    true,
                )
                .debug_selector(move || format!("chat-autocomplete-option-{idx}"))
                .gap_2()
                .justify_between();
                if is_selected {
                    row = row.bg(palette.muted);
                }
                row = row
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .flex_1()
                            .child(Icon::new(icon_name).size(px(ui::ICON_SM)).text_color(
                                if is_selected {
                                    palette.foreground
                                } else {
                                    palette.muted_foreground
                                },
                            ))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(palette.foreground)
                                    .child(item.label.clone()),
                            )
                            .when(!item.detail.is_empty(), |parent| {
                                parent.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(ui::TEXT_XS)
                                        .text_color(palette.muted_foreground)
                                        .child(item.detail.clone()),
                                )
                            }),
                    )
                    .children(badge.map(|badge_text| {
                        div()
                            .flex_none()
                            .rounded(ui::RADIUS_SM)
                            .bg(if badge_warning {
                                palette.warning.opacity(0.16)
                            } else {
                                palette.muted
                            })
                            .px_1p5()
                            .py_0p5()
                            .text_size(ui::TEXT_XS)
                            .text_color(if badge_warning {
                                palette.warning
                            } else {
                                palette.muted_foreground
                            })
                            .child(badge_text)
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.accept_chat_autocomplete(&accept_key, Some(idx), true, window, cx);
                    }));
                list_box = list_box.child(row);
            }
            div()
                .id(SharedString::from(format!(
                    "chat-autocomplete-popover-{}",
                    pane.get()
                )))
                .debug_selector(|| "chat-autocomplete-popover".into())
                .occlude()
                .absolute()
                .left_0()
                .bottom_full()
                .mb_1p5()
                .w_full()
                .rounded(ui::RADIUS_MD)
                .border_1()
                .border_color(palette.border)
                .bg(palette.popover)
                .shadow_lg()
                .p_1p5()
                .flex()
                .flex_col()
                .gap_1()
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down_out(cx.listener(move |this, _, _, cx| {
                    if let Some(ac) = this.chat.autocomplete.get_mut(&close_key) {
                        ac.dismiss_current();
                    }
                    cx.notify();
                }))
                .child(
                    div()
                        .px_2()
                        .py_0p5()
                        .text_size(ui::TEXT_XS)
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(palette.muted_foreground)
                        .child(heading),
                )
                .child(if loading {
                    div()
                        .id(SharedString::from(format!(
                            "chat-autocomplete-loading-{}",
                            pane.get()
                        )))
                        .debug_selector(|| "chat-autocomplete-loading".into())
                        .px_2()
                        .py_1p5()
                        .text_size(ui::TEXT_XS)
                        .text_color(palette.muted_foreground)
                        .child(ctext::AUTOCOMPLETE_LOADING.get())
                        .into_any_element()
                } else if items.is_empty() {
                    div()
                        .id(SharedString::from(format!(
                            "chat-autocomplete-empty-{}",
                            pane.get()
                        )))
                        .debug_selector(|| "chat-autocomplete-empty".into())
                        .px_2()
                        .py_1p5()
                        .text_size(ui::TEXT_XS)
                        .text_color(palette.muted_foreground)
                        .child(ctext::AUTOCOMPLETE_EMPTY.get())
                        .into_any_element()
                } else {
                    list_box.into_any_element()
                })
                .into_any_element()
        });

        let permission_popover = params
            .permission_picker_open
            .then(|| {
                let (bot_id, current_perm) = params.bot_perm?;
                let close_key = key.clone();
                let full_bot = bot_id.clone();
                let ask_bot = bot_id.clone();
                let full_key = key.clone();
                let ask_key = key.clone();
                let is_full = current_perm == krill_proto::agent::Permission::Yolo;
                Some(
                    composer_popup(palette)
                        .id(SharedString::from(format!(
                            "chat-permission-popover-{}",
                            pane.get()
                        )))
                        .debug_selector(|| "chat-permission-popover".into())
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_down_out(cx.listener(move |this, _, _, cx| {
                            this.chat.permission_picker.remove(&close_key);
                            cx.notify();
                        }))
                        .child(
                            popup_row(
                                palette,
                                SharedString::from(format!("chat-perm-opt-full-{}", pane.get())),
                                true,
                            )
                            .debug_selector(|| "chat-perm-opt-full".into())
                            .py_1p5()
                            .h_auto()
                            .items_start()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1p5()
                                            .text_color(palette.warning)
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .child(
                                                Icon::default()
                                                    .data(ui::icons::SHIELD_ALERT_SVG)
                                                    .size(px(ui::ICON_MD)),
                                            )
                                            .child(ctext::PERMISSION_FULL_ACCESS.get()),
                                    )
                                    .child(
                                        div()
                                            .text_size(ui::TEXT_XS)
                                            .text_color(muted_fg)
                                            .child(ctext::PERMISSION_FULL_ACCESS_DESC.get()),
                                    ),
                            )
                            .when(is_full, |r| {
                                r.child(Icon::new(IconName::Check).size(px(ui::ICON_SM)))
                            })
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.chat.permission_picker.remove(&full_key);
                                    this.set_bot_permission(
                                        full_key.0.clone(),
                                        full_bot.clone(),
                                        krill_proto::agent::Permission::Yolo,
                                        cx,
                                    );
                                },
                            )),
                        )
                        .child(
                            popup_row(
                                palette,
                                SharedString::from(format!("chat-perm-opt-ask-{}", pane.get())),
                                true,
                            )
                            .debug_selector(|| "chat-perm-opt-ask".into())
                            .py_1p5()
                            .h_auto()
                            .items_start()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1p5()
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .child(
                                                Icon::default()
                                                    .data(ui::icons::HAND_SVG)
                                                    .size(px(ui::ICON_MD)),
                                            )
                                            .child(ctext::PERMISSION_ASK.get()),
                                    )
                                    .child(
                                        div()
                                            .text_size(ui::TEXT_XS)
                                            .text_color(muted_fg)
                                            .child(ctext::PERMISSION_ASK_DESC.get()),
                                    ),
                            )
                            .when(!is_full, |r| {
                                r.child(Icon::new(IconName::Check).size(px(ui::ICON_SM)))
                            })
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.chat.permission_picker.remove(&ask_key);
                                    this.set_bot_permission(
                                        ask_key.0.clone(),
                                        ask_bot.clone(),
                                        krill_proto::agent::Permission::Manual,
                                        cx,
                                    );
                                },
                            )),
                        )
                        .into_any_element(),
                )
            })
            .flatten();

        let agy_auth_popover = params.agy_auth_open.then(|| {
            let close_key = key.clone();
            let settings_key = key.clone();
            let program = match &self.chat.agy_version {
                Some(ver) => ctext::AGY_PROGRAM_YOUR_VER.format(&[("version", ver.as_str())]),
                None => ctext::AGY_PROGRAM_YOUR.get().to_owned(),
            };
            composer_popup_at(palette, true)
                .id(SharedString::from(format!(
                    "chat-agy-auth-popover-{}",
                    pane.get()
                )))
                .debug_selector(|| "chat-agy-auth-popover".into())
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down_out(cx.listener(move |this, _, _, cx| {
                    this.chat.agy_auth_picker.remove(&close_key);
                    cx.notify();
                }))
                .child(popup_heading(palette, ctext::AGY_AUTH_TITLE.get()))
                .child(
                    div()
                        .px_2()
                        .py_1p5()
                        .rounded(ui::RADIUS_SM)
                        .bg(palette.muted.opacity(0.45))
                        .flex()
                        .items_start()
                        .gap_2()
                        .child(
                            Icon::new(IconName::Check)
                                .size(px(ui::ICON_SM))
                                .text_color(palette.foreground),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_size(ui::TEXT_SM)
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(palette.foreground)
                                        .child(ctext::AGY_AUTH_ITEM.get()),
                                )
                                .child(
                                    div()
                                        .text_size(ui::TEXT_XS)
                                        .text_color(muted_fg)
                                        .child(ctext::AGY_AUTH_HINT.get()),
                                ),
                        ),
                )
                .child(div().h_px().w_full().my_0p5().bg(palette.border))
                .child(
                    div()
                        .px_2()
                        .py_1()
                        .text_size(ui::TEXT_XS)
                        .text_color(muted_fg)
                        .child(ctext::AGY_AUTH_RUNS_ON.format(&[("program", program.as_str())])),
                )
                .child(
                    popup_row(
                        palette,
                        SharedString::from(format!("chat-agy-auth-settings-{}", pane.get())),
                        true,
                    )
                    .gap_2()
                    .justify_start()
                    .child(
                        Icon::new(gpui_kit_assets::IconName::Settings2)
                            .size(px(ui::ICON_MD))
                            .text_color(muted_fg),
                    )
                    .child(ctext::AGY_AUTH_SETTINGS.get())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.chat.agy_auth_picker.remove(&settings_key);
                        this.open_settings(
                            krill_app_core::settings::AdminTab::Accounts,
                            Some(window),
                            cx,
                        );
                    })),
                )
                .into_any_element()
        });

        let resume_search_popover = self.chat.resume_search.get(key).cloned().map(|query| {
            let q_lower = query.to_lowercase();
            let close_key = key.clone();
            let sidebar = self.sidebar.read(cx);
            let matches: Vec<(krill_app_core::hosts::HostId, SessionId, String, String)> = sidebar
                .connected_sessions()
                .filter_map(|(h, sid)| {
                    let s = sidebar.session_on(&h, sid)?;
                    let title = s
                        .status
                        .title
                        .as_deref()
                        .filter(|t| !t.is_empty())
                        .unwrap_or(&s.status.agent)
                        .to_owned();
                    let cwd = s
                        .cwd
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default();
                    let agent = s.status.agent.as_str();
                    let hit = q_lower.is_empty()
                        || title.to_lowercase().contains(&q_lower)
                        || cwd.to_lowercase().contains(&q_lower)
                        || agent.to_lowercase().contains(&q_lower);
                    hit.then_some((h, sid, title, cwd))
                })
                .take(8)
                .collect();
            composer_popup(palette)
                .id(SharedString::from(format!(
                    "chat-resume-search-popover-{}",
                    pane.get()
                )))
                .debug_selector(|| "chat-resume-search-popover".into())
                .w_full()
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down_out(cx.listener(move |this, _, _, cx| {
                    this.chat.resume_search.remove(&close_key);
                    cx.notify();
                }))
                .child(popup_heading(palette, ctext::RESUME_SEARCH_TITLE.get()))
                .when(matches.is_empty(), |p| {
                    p.child(
                        div()
                            .px_2()
                            .py_1p5()
                            .text_size(ui::TEXT_XS)
                            .text_color(muted_fg)
                            .child(ctext::AUTOCOMPLETE_EMPTY.get()),
                    )
                })
                .children(
                    matches
                        .into_iter()
                        .enumerate()
                        .map(|(idx, (h, sid, title, cwd))| {
                            let pick_key = key.clone();
                            popup_row(
                                palette,
                                SharedString::from(format!(
                                    "chat-resume-hit-{idx}-{}-{}",
                                    sid.0,
                                    pane.get()
                                )),
                                true,
                            )
                            .debug_selector(move || format!("chat-resume-hit-{}", sid.0))
                            .gap_2()
                            .child(div().min_w_0().truncate().child(title))
                            .child(
                                div()
                                    .flex_none()
                                    .max_w(px(140.))
                                    .truncate()
                                    .text_size(ui::TEXT_XS)
                                    .text_color(muted_fg)
                                    .child(cwd),
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.chat.resume_search.remove(&pick_key);
                                    this.open_worker_session_from_dock(h.clone(), sid, cx);
                                },
                            ))
                        }),
                )
                .into_any_element()
        });

        let bot_agent_picker = params.bot_agent_picker_open.then(|| {
            let agents = self.available_bot_switch_agents(key, cx);
            let active_agent =
                krill_proto::agent::canonical_id(&self.chat_agent_id(key, cx)).to_owned();
            let pending = self.chat.bot_agent_switch_pending.contains(key);
            let list_scroll = self
                .chat
                .composer_popover
                .get(key)
                .map_or_else(gpui::ScrollHandle::new, |p| p.list_scroll.clone());
            let close_key = key.clone();
            let list_el = div()
                .id(SharedString::from(format!(
                    "chat-bot-agent-list-{}",
                    pane.get()
                )))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .track_scroll(&list_scroll)
                .max_h(px(220.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_0p5()
                .children(agents.into_iter().map(|(id, label)| {
                    let is_selected = id.eq_ignore_ascii_case(&active_agent);
                    let click_key = key.clone();
                    let option_id = id.clone();
                    let selector_id = id.clone();
                    let focus_input = input_state.clone();
                    popup_row(
                        palette,
                        SharedString::from(format!("chat-bot-agent-option-{id}-{}", pane.get())),
                        !pending,
                    )
                    .debug_selector(move || format!("chat-bot-agent-option-{selector_id}"))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(ui::icons::agent_brand_icon(
                                &id,
                                ui::ICON_SM,
                                palette.foreground,
                            ))
                            .child(div().min_w_0().truncate().child(label)),
                    )
                    .when(is_selected, |row| {
                        row.child(Icon::new(IconName::Check).size(px(ui::ICON_SM)))
                    })
                    .when(!pending, |row| {
                        row.on_click(cx.listener(move |this, _, window, cx| {
                            this.switch_bot_session_agent(&click_key, &option_id, cx);
                            if !focus_input.read(cx).focus_handle(cx).is_focused(window) {
                                focus_input.update(cx, |state, cx| state.focus(window, cx));
                            }
                        }))
                    })
                }));
            composer_popup_at(palette, true)
                .w(px(220.))
                .id(SharedString::from(format!(
                    "chat-bot-agent-picker-{}",
                    pane.get()
                )))
                .debug_selector(|| "chat-bot-agent-picker".into())
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down_out(cx.listener(move |this, _, _, cx| {
                    this.chat.composer_popover.remove(&close_key);
                    cx.notify();
                }))
                .child(popup_heading(
                    palette,
                    ctext::AGENT_SWITCH_PICKER_TITLE.get(),
                ))
                .child(list_el)
                .into_any_element()
        });

        ComposerPopovers {
            quick_menu,
            model_picker,
            provider_picker,
            bot_agent_picker,
            effort_picker,
            permission_popover,
            agy_auth_popover,
            resume_search_popover,
            autocomplete_popover,
        }
    }

    #[inline(never)]
    fn render_chat_composer_attachments(
        &mut self,
        pane: super::super::PaneId,
        key: &ChatKey,
        cx: &mut Context<Self>,
    ) -> (
        Vec<std::path::PathBuf>,
        Option<AnyElement>,
        Option<AnyElement>,
    ) {
        let attachments = self
            .chat
            .draft_attachments
            .get(key)
            .map_or(&[][..], Vec::as_slice);
        if attachments.is_empty() {
            return (Vec::new(), None, None);
        }
        let palette = ui::palette(cx);
        let image_slots: Vec<(usize, std::path::PathBuf, std::path::PathBuf)> = attachments
            .iter()
            .enumerate()
            .filter(|(_, a)| a.is_image)
            .map(|(idx, a)| (idx, a.path.clone(), a.preview_path().to_path_buf()))
            .collect();
        let image_paths: Vec<std::path::PathBuf> = image_slots
            .iter()
            .map(|(_, path, _)| path.clone())
            .collect();
        let preview_paths: Vec<std::path::PathBuf> = image_slots
            .iter()
            .map(|(_, _, preview)| preview.clone())
            .collect();
        let image_numbers: Vec<usize> = (1..=image_paths.len()).collect();
        let file_attachments: Vec<(usize, DraftAttachment)> = attachments
            .iter()
            .enumerate()
            .filter(|(_, a)| !a.is_image)
            .map(|(idx, a)| (idx, a.clone()))
            .collect();
        let image_thumbs = (!image_slots.is_empty()).then(|| {
            let mut row = div()
                .id(SharedString::from(format!(
                    "chat-attachment-images-{}",
                    pane.get()
                )))
                .debug_selector(|| "chat-attachment-images".into())
                .flex()
                .flex_wrap()
                .gap_2()
                .px_1()
                .pt_1p5()
                .mb_2();
            for (n, (idx, _, preview_path)) in image_slots.iter().enumerate() {
                let idx = *idx;
                let loaded = self.chat_thumbnail(preview_path, cx);
                let number = n + 1;
                let remove_key = key.clone();
                let open_paths = preview_paths.clone();
                let open_numbers = image_numbers.clone();
                let label = format!(
                    "{}: {}",
                    ctext::IMAGE_NUMBER.format(&[("number", &number.to_string())]),
                    ctext::IMAGE_VIEW.get()
                );
                let tile = super::images::image_tile(
                    SharedString::from(format!("chat-attachment-image-{idx}-{}", pane.get())),
                    &loaded,
                    super::images::COMPOSER_TILE,
                    Some(number),
                    palette,
                )
                .debug_selector(move || format!("chat-attachment-image-{n}"))
                .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_chat_image_viewer(
                        open_paths.clone(),
                        open_numbers.clone(),
                        n,
                        window,
                        cx,
                    );
                }))
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "chat-attachment-remove-{idx}-{}",
                            pane.get()
                        )))
                        .debug_selector(move || format!("chat-attachment-remove-{idx}"))
                        .absolute()
                        .top(px(-6.))
                        .right(px(-6.))
                        .size_4()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .border_1()
                        .border_color(palette.border)
                        .bg(palette.background)
                        .text_color(palette.muted_foreground)
                        .cursor_pointer()
                        .hover(|s| s.bg(palette.accent).text_color(palette.accent_foreground))
                        .tooltip(|window, cx| {
                            Tooltip::new(ctext::ATTACH_REMOVE.get()).build(window, cx)
                        })
                        .child(Icon::new(IconName::Close).size(px(12.)))
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.remove_chat_attachment(&remove_key, idx, cx);
                        })),
                );
                row = row.child(tile);
            }
            row.into_any_element()
        });
        let attachment_chips = (!file_attachments.is_empty()).then(|| {
            div()
                .id(SharedString::from(format!(
                    "chat-attachment-chips-{}",
                    pane.get()
                )))
                .debug_selector(|| "chat-attachment-chips".into())
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1p5()
                .px_1p5()
                .pt_0p5()
                .children(file_attachments.into_iter().map(|(idx, attachment)| {
                    let remove_key = key.clone();
                    let label = format!(
                        "{} ({})",
                        attachment.display_name,
                        super::catalog::format_byte_len(attachment.byte_len)
                    );
                    div()
                        .id(SharedString::from(format!(
                            "chat-attachment-chip-{idx}-{}",
                            pane.get()
                        )))
                        .debug_selector(move || format!("chat-attachment-chip-{idx}"))
                        .max_w(px(260.))
                        .rounded(ui::RADIUS_SM)
                        .border_1()
                        .border_color(palette.border)
                        .bg(palette.muted)
                        .px_2()
                        .py_1()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .text_size(ui::TEXT_XS)
                        .text_color(palette.foreground)
                        .child(
                            Icon::new(gpui_kit_assets::IconName::File)
                                .size(px(ui::ICON_SM))
                                .text_color(palette.muted_foreground),
                        )
                        .child(div().min_w_0().truncate().child(label))
                        .child(
                            Button::new(SharedString::from(format!(
                                "chat-attachment-remove-{idx}-{}",
                                pane.get()
                            )))
                            .debug_selector(move || format!("chat-attachment-remove-{idx}"))
                            .icon(IconName::Close)
                            .tooltip(ctext::ATTACH_REMOVE.get())
                            .xsmall()
                            .ghost()
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.remove_chat_attachment(&remove_key, idx, cx);
                                },
                            )),
                        )
                }))
                .into_any_element()
        });
        (image_paths, image_thumbs, attachment_chips)
    }

    #[inline(never)]
    fn render_chat_queued_strip(
        &self,
        pane: super::super::PaneId,
        key: &ChatKey,
        is_working_now: bool,
        submission: super::ComposerSubmissionState,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let queued_prompts: Vec<_> = self
            .chat
            .logs
            .get(key)
            .map(|log| log.queued_prompts.iter().cloned().collect())
            .unwrap_or_default();
        if queued_prompts.is_empty() {
            return None;
        }
        let palette = ui::palette(cx);
        let muted_fg = palette.muted_foreground;
        let focused_queued = self.chat.queued_focused.get(key).copied();
        let q_key = key.clone();
        Some(
            div()
                .id(SharedString::from(format!(
                    "chat-queued-strip-{}",
                    pane.get()
                )))
                .debug_selector(|| "chat-queued-strip".into())
                .w_full()
                .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                .min_w_0()
                .mb_1p5()
                .rounded(ui::RADIUS_LG)
                .border_1()
                .border_color(palette.border)
                .bg(palette.chat_composer_surface())
                .overflow_hidden()
                .flex()
                .flex_col()
                .children(queued_prompts.into_iter().enumerate().map(|(idx, queued)| {
                    let cancel_key = q_key.clone();
                    let edit_key = q_key.clone();
                    let steer_key = q_key.clone();
                    let focus_key = q_key.clone();
                    let q_id = queued.id;
                    let editable = !queued.display_text.trim().is_empty();
                    // The user's own words on one line, not the quote a reply sends ahead of them.
                    let words = super::selection_quote::typed_words(&queued.display_text)
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    let row_focused = focused_queued == Some(q_id);
                    let row_group =
                        SharedString::from(format!("chat-queued-row-{}-{q_id}", pane.get()));
                    let preview: String = words.chars().take(96).collect();
                    let label = if preview.is_empty() {
                        let n = queued.attachments.len();
                        let msg = if n == 1 {
                            ctext::QUEUED_ATTACHMENT_ONE
                        } else {
                            ctext::QUEUED_ATTACHMENT_MANY
                        };
                        msg.format(&[("n", &n.to_string())])
                    } else {
                        preview
                    };
                    div()
                        .id(SharedString::from(format!(
                            "chat-queued-{}-{q_id}",
                            pane.get()
                        )))
                        .debug_selector(|| "chat-queued-item".into())
                        .group(row_group.clone())
                        .tab_index(0)
                        .focus_visible(|d| d.border_color(palette.ring))
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.focus_queued_chat_prompt(&focus_key, q_id, cx);
                            }),
                        )
                        .w_full()
                        .min_w_0()
                        .when(idx > 0, |d| d.border_t_1().border_color(palette.border))
                        .when(row_focused, |d| d.bg(palette.muted))
                        .px_2p5()
                        .py_1p5()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_1p5()
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    Icon::new(gpui_kit_assets::IconName::ListEnd)
                                        .flex_none()
                                        .size(px(ui::ICON_MD))
                                        .text_color(muted_fg),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .truncate()
                                        .text_size(ui::TEXT_SM)
                                        .text_color(palette.foreground)
                                        .child(label),
                                ),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap_0p5()
                                // A-09: Keep Edit & Cancel buttons always visible and clickable
                                // (dimmed at rest, full opacity on row hover/focus) so users and
                                // assistive tech can always cancel/edit queued prompts without hover.
                                .when(editable, |d| {
                                    d.child(
                                        div()
                                            .flex_none()
                                            .when(!row_focused, |d| {
                                                d.opacity(0.65)
                                                    .group_hover(row_group.clone(), |s| {
                                                        s.opacity(1.0)
                                                    })
                                            })
                                            .child(
                                                Button::new(SharedString::from(format!(
                                                    "chat-queued-edit-{}-{q_id}",
                                                    pane.get()
                                                )))
                                                .debug_selector(|| "chat-queued-edit".into())
                                                .icon(gpui_kit_assets::IconName::Pencil)
                                                .tooltip(ctext::EDIT_QUEUED.get())
                                                .accessibility_label(ctext::EDIT_QUEUED.get())
                                                .xsmall()
                                                .ghost()
                                                .on_mouse_down(
                                                    gpui::MouseButton::Left,
                                                    |_, _, cx| cx.stop_propagation(),
                                                )
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        cx.stop_propagation();
                                                        this.edit_queued_chat_prompt(
                                                            &edit_key, q_id, window, cx,
                                                        );
                                                    },
                                                )),
                                            ),
                                    )
                                })
                                .child(
                                    div()
                                        .flex_none()
                                        .when(!row_focused, |d| {
                                            d.opacity(0.65)
                                                .group_hover(row_group.clone(), |s| s.opacity(1.0))
                                        })
                                        .child(
                                            Button::new(SharedString::from(format!(
                                                "chat-queued-cancel-{}-{q_id}",
                                                pane.get()
                                            )))
                                            .debug_selector(|| "chat-queued-cancel".into())
                                            .icon(gpui_kit_assets::IconName::Trash)
                                            .tooltip(ctext::REMOVE_QUEUED.get())
                                            .accessibility_label(ctext::REMOVE_QUEUED.get())
                                            .xsmall()
                                            .ghost()
                                            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation();
                                            })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.remove_queued_chat_prompt(
                                                    &cancel_key,
                                                    q_id,
                                                    cx,
                                                );
                                            })),
                                        ),
                                )
                                // Steer stays visible on every queued row (`#47346`).
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "chat-queued-steer-{}-{q_id}",
                                        pane.get()
                                    )))
                                    .debug_selector(|| "chat-queued-steer".into())
                                    .icon(if is_working_now {
                                        gpui_kit_assets::IconName::CornerDownRight
                                    } else {
                                        gpui_kit_assets::IconName::Send
                                    })
                                    .label(if is_working_now {
                                        ctext::STEER_HINT.get()
                                    } else {
                                        ctext::QUEUED_SEND_NOW.get()
                                    })
                                    .xsmall()
                                    .ghost()
                                    .disabled(
                                        submission != super::ComposerSubmissionState::Ready
                                            || self.chat_composer_apply_in_flight(key),
                                    )
                                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.steer_queued_chat_prompt(&steer_key, q_id, window, cx);
                                    })),
                                ),
                        )
                }))
                .into_any_element(),
        )
    }

    #[inline(never)]
    fn render_chat_composer_toolbar(
        &self,
        params: ComposerToolbarParams,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ComposerToolbarParams {
            pane,
            key,
            input_state,
            no_agent,
            selected_provider_id,
            bot_agent_chip,
            bot_agent_picker_open,
            staged_switch_label,
            model_label,
            effort_label,
            is_pending,
            show_effort,
            quick_menu_open,
            model_picker_open,
            provider_picker_open,
            effort_picker_open,
            permission_picker_open,
            bot_permission,
            context_ring,
            cache_timer_pill,
            primary_action,
            blocked_reason,
            narrow_toolbar,
            ultra_narrow_toolbar,
        } = params;
        let palette = ui::palette(cx);
        let muted_fg = palette.muted_foreground;

        // Orca `NativeChatPermissionModePicker` `appearance="icon"`: icon + chevron only, tooltip names mode.
        let permission_chip = bot_permission.map(|permission| {
            let full = permission == krill_proto::agent::Permission::Yolo;
            let (icon, label, desc) = if full {
                (
                    ui::icons::SHIELD_ALERT_SVG,
                    ctext::PERMISSION_FULL_ACCESS.get(),
                    ctext::PERMISSION_FULL_ACCESS_DESC.get(),
                )
            } else {
                (
                    ui::icons::HAND_SVG,
                    ctext::PERMISSION_ASK.get(),
                    ctext::PERMISSION_ASK_DESC.get(),
                )
            };
            let tip = format!("{label} · {desc}");
            let perm_key = key.clone();
            let perm_down_key = key.clone();
            let icon_color = if full { palette.warning } else { muted_fg };
            div()
                .id(SharedString::from(format!(
                    "chat-composer-permission-{}",
                    pane.get()
                )))
                .debug_selector(|| "chat-composer-permission".into())
                .role(gpui::Role::Button)
                .aria_label(ctext::PERMISSION_CHIP_LABEL.format(&[("mode", label)]))
                .tab_index(0)
                .cursor_pointer()
                .h(px(24.))
                .px_1p5()
                .rounded(ui::RADIUS_SM)
                .hover(|s| s.bg(palette.secondary))
                .flex()
                .items_center()
                .gap_0p5()
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                    cx.stop_propagation();
                    cx.default_global::<DismissedComposerPopovers>()
                        .permission_picker = permission_picker_open.then(|| perm_down_key.clone());
                })
                .on_click(cx.listener(move |this, event, _, cx| {
                    let dismissed = matches!(event, gpui::ClickEvent::Mouse(_))
                        && cx
                            .default_global::<DismissedComposerPopovers>()
                            .permission_picker
                            .take()
                            .as_ref()
                            == Some(&perm_key);
                    if dismissed {
                        this.chat.permission_picker.remove(&perm_key);
                        cx.notify();
                        return;
                    }
                    let was_open = this.chat.permission_picker.contains(&perm_key);
                    this.close_all_composer_popovers(&perm_key);
                    if !was_open {
                        this.chat.permission_picker.insert(perm_key.clone());
                    }
                    cx.notify();
                }))
                .child(
                    Icon::default()
                        .data(icon)
                        .size(px(ui::ICON_MD))
                        .text_color(icon_color),
                )
                .child(
                    Icon::new(IconName::ChevronDown)
                        .size(px(10.))
                        .text_color(muted_fg),
                )
        });

        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_x_2()
            .gap_y_1()
            .child(
                div()
                    .min_w_0()
                    .flex_shrink(1.)
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(ui::button_with_tooltip_when(
                        !quick_menu_open,
                        Button::new(SharedString::from(format!(
                            "chat-composer-plus-{}",
                            pane.get()
                        )))
                        .debug_selector(|| "chat-composer-plus".into())
                        .accessibility_label(
                            krill_app_core::i18n::catalog::settings::TAB_QUICK_COMMANDS.get(),
                        )
                        .icon(IconName::Plus)
                        .ghost()
                        .xsmall()
                        .on_mouse_down(gpui::MouseButton::Left, {
                            let down_key = key.clone();
                            move |_, _, cx| {
                                cx.stop_propagation();
                                cx.default_global::<DismissedComposerPopovers>().quick_menu =
                                    quick_menu_open.then(|| down_key.clone());
                            }
                        })
                        .on_click(cx.listener({
                            let key = key.clone();
                            move |this, event, window, cx| {
                                let dismissed = matches!(event, gpui::ClickEvent::Mouse(_))
                                    && cx
                                        .default_global::<DismissedComposerPopovers>()
                                        .quick_menu
                                        .take()
                                        .as_ref()
                                        == Some(&key);
                                if dismissed {
                                    this.chat.quick_menu.remove(&key);
                                    cx.notify();
                                    return;
                                }
                                let was_open = this.chat.quick_menu.contains(&key);
                                this.close_all_composer_popovers(&key);
                                if let Some(ac) = this.chat.autocomplete.get_mut(&key) {
                                    ac.dismiss_current();
                                }
                                if !was_open {
                                    this.chat.quick_menu.insert(key.clone());
                                    if matches!(event, gpui::ClickEvent::Mouse(_))
                                        && !input_state
                                            .read(cx)
                                            .focus_handle(cx)
                                            .is_focused(window)
                                    {
                                        input_state.update(cx, |state, cx| {
                                            state.focus(window, cx);
                                        });
                                    }
                                }
                                cx.notify();
                            }
                        })),
                        "chat-composer-plus",
                        krill_app_core::i18n::catalog::settings::TAB_QUICK_COMMANDS.get(),
                    ))
                    .children(permission_chip)
                    .children(staged_switch_label.map(|staged_text| {
                        let tip = staged_text.clone();
                        div()
                            .id(SharedString::from(format!(
                                "chat-staged-switch-badge-{}",
                                pane.get()
                            )))
                            .debug_selector(|| "chat-staged-switch-badge".into())
                            .min_w_0()
                            .max_w(px(120.))
                            .h(px(20.))
                            .px_1p5()
                            .rounded_full()
                            .border_1()
                            .border_color(palette.preserve.opacity(0.3))
                            .bg(palette.preserve.opacity(0.12))
                            .flex()
                            .items_center()
                            .text_size(ui::TEXT_2XS)
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(palette.preserve)
                            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                            .child(div().min_w_0().truncate().child(staged_text))
                    })),
            )
            .child(
                div()
                    .min_w_0()
                    .flex_shrink(1.)
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap_1p5()
                    .children(bot_agent_chip.map(|(agent_id, switch_pending)| {
                        let agent_label = agent_display_name(&agent_id);
                        let agent_aria = ctext::AGENT_SWITCH_CHIP_LABEL
                            .format(&[("agent", agent_label.as_str())]);
                        let down_key = key.clone();
                        let click_key = key.clone();
                        let tip = agent_aria.clone();
                        div()
                            .id(SharedString::from(format!(
                                "chat-composer-agent-{}",
                                pane.get()
                            )))
                            .debug_selector(|| "chat-composer-agent".into())
                            .role(gpui::Role::Button)
                            .aria_label(agent_aria)
                            // A narrow pane leaves only its icon.
                            .when(narrow_toolbar && !bot_agent_picker_open, |d| {
                                d.tooltip(move |window, cx| {
                                    ui::tooltip_view("chat-composer-agent", tip.clone(), window, cx)
                                })
                            })
                            .tab_index(0)
                            .flex_none()
                            .h(px(24.))
                            .px_1p5()
                            .rounded(ui::RADIUS_SM)
                            .flex()
                            .items_center()
                            .gap_1()
                            .cursor_pointer()
                            .hover(|s| s.bg(palette.secondary))
                            .when(switch_pending, |d| d.opacity(0.65))
                            .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                                cx.stop_propagation();
                                cx.default_global::<DismissedComposerPopovers>()
                                    .bot_agent_picker =
                                    bot_agent_picker_open.then(|| down_key.clone());
                            })
                            .on_click(cx.listener(move |this, event, _, cx| {
                                let dismissed = matches!(event, gpui::ClickEvent::Mouse(_))
                                    && cx
                                        .default_global::<DismissedComposerPopovers>()
                                        .bot_agent_picker
                                        .take()
                                        .as_ref()
                                        == Some(&click_key);
                                if dismissed {
                                    this.chat.composer_popover.remove(&click_key);
                                    cx.notify();
                                    return;
                                }
                                this.toggle_bot_agent_picker(&click_key, cx);
                            }))
                            .child(ui::icons::agent_brand_icon(
                                &agent_id,
                                ui::ICON_XS,
                                palette.foreground,
                            ))
                            .when(!narrow_toolbar, |d| {
                                d.child(
                                    div()
                                        .max_w(px(88.))
                                        .truncate()
                                        .text_size(ui::TEXT_XS)
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(palette.foreground)
                                        .child(agent_label),
                                )
                            })
                            .child(
                                Icon::new(IconName::ChevronDown)
                                    .size(px(10.))
                                    .text_color(muted_fg),
                            )
                    }))
                    .child({
                        let chip_picker_open = model_picker_open || provider_picker_open;
                        let chip_aria = if no_agent {
                            if selected_provider_id.is_some() {
                                ctext::PROVIDER_CHIP_LABEL
                                    .format(&[("provider", model_label.as_str())])
                            } else {
                                ctext::PROVIDER_PICKER_TITLE.get().to_owned()
                            }
                        } else {
                            ctext::MODEL_CHIP_LABEL.format(&[("model", model_label.as_str())])
                        };
                        div()
                            .id(SharedString::from(format!(
                                "chat-composer-model-{}",
                                pane.get()
                            )))
                            .debug_selector(|| "chat-composer-model".into())
                            .role(gpui::Role::Button)
                            .aria_label(chip_aria)
                            .tab_index(0)
                            // A-14: Keep at least 56px of readable model label in split panes
                            // (>= 360px) so `[Opus 5.5]` never collapses to an empty chevron,
                            // while letting ultra-narrow (< 360px) viewports keep Stop/Send inside.
                            .when(!ultra_narrow_toolbar, |d| d.min_w(px(72.)))
                            .when(ultra_narrow_toolbar, gpui::Styled::min_w_0)
                            .flex_shrink(1.)
                            .h(px(24.))
                            .px_1p5()
                            .rounded(ui::RADIUS_SM)
                            .flex()
                            .items_center()
                            .gap_1()
                            .cursor_pointer()
                            .hover(|s| s.bg(palette.secondary))
                            .when(is_pending, |d| d.opacity(0.65))
                            .on_mouse_down(gpui::MouseButton::Left, {
                                let down_key = key.clone();
                                move |_, _, cx| {
                                    cx.stop_propagation();
                                    cx.default_global::<DismissedComposerPopovers>()
                                        .model_picker = chip_picker_open.then(|| down_key.clone());
                                }
                            })
                            .on_click(cx.listener({
                                let key = key.clone();
                                move |this, event, window, cx| {
                                    let dismissed = matches!(event, gpui::ClickEvent::Mouse(_))
                                        && cx
                                            .default_global::<DismissedComposerPopovers>()
                                            .model_picker
                                            .take()
                                            .as_ref()
                                            == Some(&key);
                                    if dismissed {
                                        this.chat.composer_popover.remove(&key);
                                        cx.notify();
                                        return;
                                    }
                                    this.toggle_chat_model_picker(&key, Some(window), cx);
                                }
                            }))
                            .children(selected_provider_id.as_deref().map(|prov_id| {
                                ui::icons::agent_brand_icon(
                                    prov_id,
                                    ui::ICON_XS,
                                    palette.foreground,
                                )
                            }))
                            .child(
                                div()
                                    .when(!ultra_narrow_toolbar, |d| d.min_w(px(56.)))
                                    .when(ultra_narrow_toolbar, gpui::Styled::min_w_0)
                                    .max_w(px(140.))
                                    .truncate()
                                    .text_size(ui::TEXT_XS)
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(palette.foreground)
                                    .child(model_label.clone()),
                            )
                            .child(
                                Icon::new(IconName::ChevronDown)
                                    .size(px(11.))
                                    .text_color(muted_fg),
                            )
                    })
                    .children(show_effort.then(|| {
                        let eff_down_key = key.clone();
                        let eff_click_key = key.clone();
                        let effort_aria =
                            ctext::EFFORT_CHIP_LABEL.format(&[("effort", effort_label.as_str())]);
                        div()
                            .id(SharedString::from(format!(
                                "chat-composer-effort-{}",
                                pane.get()
                            )))
                            .debug_selector(|| "chat-composer-effort".into())
                            .role(gpui::Role::Button)
                            .aria_label(effort_aria)
                            .tab_index(0)
                            .flex_none()
                            .h(px(24.))
                            .px_1p5()
                            .rounded(ui::RADIUS_SM)
                            .flex()
                            .items_center()
                            .gap_0p5()
                            .cursor_pointer()
                            .hover(|s| s.bg(palette.secondary))
                            .when(is_pending, |d| d.opacity(0.65))
                            .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                                cx.stop_propagation();
                                cx.default_global::<DismissedComposerPopovers>().effort_picker =
                                    effort_picker_open.then(|| eff_down_key.clone());
                            })
                            .on_click(cx.listener(move |this, event, _, cx| {
                                let dismissed = matches!(event, gpui::ClickEvent::Mouse(_))
                                    && cx
                                        .default_global::<DismissedComposerPopovers>()
                                        .effort_picker
                                        .take()
                                        .as_ref()
                                        == Some(&eff_click_key);
                                if dismissed {
                                    this.chat.composer_popover.remove(&eff_click_key);
                                    cx.notify();
                                    return;
                                }
                                this.toggle_chat_effort_picker(&eff_click_key, cx);
                            }))
                            .child(
                                div()
                                    .text_size(ui::TEXT_XS)
                                    .text_color(muted_fg)
                                    .child(effort_label),
                            )
                            .child(
                                Icon::new(IconName::ChevronDown)
                                    .size(px(10.))
                                    .text_color(muted_fg),
                            )
                    }))
                    .children(context_ring.map(|ring| div().flex_none().child(ring)))
                    .children(
                        (!narrow_toolbar)
                            .then_some(cache_timer_pill)
                            .flatten()
                            .map(|pill| div().flex_none().child(pill)),
                    )
                    .children(
                        // A direct Home sorts out by itself what waits and what joins its turn.
                        (matches!(
                            primary_action,
                            super::ComposerPrimaryAction::SendAndStop {
                                send_enabled: true,
                                ..
                            }
                        ) && !self.is_direct_bot_home(&key))
                        .then(|| {
                            let queue_key = key.clone();
                            let steer_key = key.clone();
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "chat-composer-queue-{}",
                                        pane.get()
                                    )))
                                    .debug_selector(|| "chat-composer-queue".into())
                                    .label(ctext::QUEUE_HINT.get())
                                    .xsmall()
                                    .ghost()
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.queue_chat_prompt_from_click(
                                                &queue_key, window, cx,
                                            );
                                        },
                                    )),
                                )
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "chat-composer-steer-{}",
                                        pane.get()
                                    )))
                                    .debug_selector(|| "chat-composer-steer".into())
                                    .label(ctext::STEER_HINT.get())
                                    .xsmall()
                                    .ghost()
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.steer_chat_prompt_from_click(
                                                &steer_key, window, cx,
                                            );
                                        },
                                    )),
                                )
                        }),
                    )
                    .children(
                        self.render_chat_voice_control(
                            pane,
                            &key,
                            matches!(primary_action, super::ComposerPrimaryAction::Sending),
                            cx,
                        )
                        .map(|mic| div().flex_none().child(mic)),
                    )
                    .child(div().flex_none().flex().items_center().gap_1().child({
                        use gpui_component::button::ButtonCustomVariant;
                        match primary_action {
                            super::ComposerPrimaryAction::Stop { cooling_down } => {
                                Button::new(SharedString::from(format!(
                                    "desktop-chat-stop-{}",
                                    pane.get()
                                )))
                                .debug_selector(|| "desktop-chat-stop".into())
                                .icon(
                                    gpui_component::Icon::default()
                                        .data(ui::icons::STOP_SQUARE_SVG)
                                        .size(px(ui::ICON_SM)),
                                )
                                .tooltip(if cooling_down {
                                    ctext::STOPPING.get()
                                } else {
                                    ctext::STOP.get()
                                })
                                .accessibility_label(if cooling_down {
                                    ctext::STOPPING.get()
                                } else {
                                    ctext::STOP.get()
                                })
                                .custom(
                                    ButtonCustomVariant::new(cx)
                                        .color(palette.foreground)
                                        .foreground(palette.background)
                                        .hover(palette.foreground.opacity(0.88))
                                        .active(palette.foreground.opacity(0.76)),
                                )
                                .w(px(28.))
                                .h(px(28.))
                                .p_0()
                                .rounded(px(999.))
                                .disabled(cooling_down)
                                .on_click(cx.listener(
                                    move |this, event: &gpui::ClickEvent, _, cx| {
                                        if event.click_count() > 1 {
                                            return;
                                        }
                                        // Orca `#47784`: clicking Stop focuses this chat pane.
                                        if this.layout.focused() != Some(pane) {
                                            this.change(false, cx, |l| l.focus(pane));
                                        }
                                        this.interrupt_chat_turn(&key, cx);
                                    },
                                ))
                                .into_any_element()
                            }
                            super::ComposerPrimaryAction::SendAndStop {
                                send_enabled,
                                stop_cooling_down,
                            } => {
                                let stop_key = key.clone();
                                let send_key = key;
                                let send_bg = if send_enabled {
                                    palette.foreground
                                } else {
                                    palette.foreground.opacity(0.4)
                                };
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "desktop-chat-stop-{}",
                                            pane.get()
                                        )))
                                        .debug_selector(|| "desktop-chat-stop".into())
                                        .icon(
                                            gpui_component::Icon::default()
                                                .data(ui::icons::STOP_SQUARE_SVG)
                                                .size(px(ui::ICON_SM)),
                                        )
                                        .tooltip(if stop_cooling_down {
                                            ctext::STOPPING.get()
                                        } else {
                                            ctext::STOP.get()
                                        })
                                        .accessibility_label(if stop_cooling_down {
                                            ctext::STOPPING.get()
                                        } else {
                                            ctext::STOP.get()
                                        })
                                        .custom(
                                            ButtonCustomVariant::new(cx)
                                                .color(palette.secondary)
                                                .foreground(palette.foreground)
                                                .hover(palette.muted)
                                                .active(palette.muted),
                                        )
                                        .w(px(28.))
                                        .h(px(28.))
                                        .p_0()
                                        .rounded(px(999.))
                                        .disabled(stop_cooling_down)
                                        .on_click(cx.listener(
                                            move |this, event: &gpui::ClickEvent, _, cx| {
                                                if event.click_count() > 1 {
                                                    return;
                                                }
                                                if this.layout.focused() != Some(pane) {
                                                    this.change(false, cx, |l| {
                                                        l.focus(pane);
                                                    });
                                                }
                                                this.interrupt_chat_turn(&stop_key, cx);
                                            },
                                        )),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "desktop-chat-send-{}",
                                            pane.get()
                                        )))
                                        .debug_selector(|| "desktop-chat-send".into())
                                        .icon(Icon::new(IconName::ArrowUp).size(px(ui::ICON_MD)))
                                        .tooltip(ctext::SEND.get())
                                        .accessibility_label(ctext::SEND.get())
                                        .custom(
                                            ButtonCustomVariant::new(cx)
                                                .color(send_bg)
                                                .foreground(palette.background)
                                                .hover(palette.foreground.opacity(0.88))
                                                .active(palette.foreground.opacity(0.76)),
                                        )
                                        .w(px(28.))
                                        .h(px(28.))
                                        .p_0()
                                        .rounded(px(999.))
                                        .disabled(!send_enabled)
                                        .on_click(cx.listener(
                                            move |this, event: &gpui::ClickEvent, window, cx| {
                                                if event.click_count() > 1 {
                                                    return;
                                                }
                                                if this.layout.focused() != Some(pane) {
                                                    this.change(false, cx, |l| {
                                                        l.focus(pane);
                                                    });
                                                }
                                                this.submit_chat_prompt_from_click(
                                                    &send_key, window, cx,
                                                );
                                            },
                                        )),
                                    )
                                    .into_any_element()
                            }
                            super::ComposerPrimaryAction::Sending => div()
                                .id(SharedString::from(format!(
                                    "desktop-chat-send-{}",
                                    pane.get()
                                )))
                                .debug_selector(|| "desktop-chat-send".into())
                                .role(gpui::Role::Button)
                                .aria_label(ctext::PENDING_SENDING.get())
                                .size(px(28.))
                                .rounded(px(999.))
                                .bg(palette.foreground.opacity(0.4))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    Icon::new(IconName::ArrowUp)
                                        .size(px(ui::ICON_MD))
                                        .text_color(palette.background),
                                )
                                .into_any_element(),
                            super::ComposerPrimaryAction::Send { enabled } => {
                                let bg = if enabled {
                                    palette.foreground
                                } else {
                                    palette.foreground.opacity(0.4)
                                };
                                let send_tooltip: SharedString = match blocked_reason {
                                    Some(super::ChatSubmitBlock::PausedBot) => {
                                        krill_app_core::i18n::catalog::bots::OPEN_CHAT_PAUSED_TOOLTIP
                                            .get()
                                            .into()
                                    }
                                    Some(super::ChatSubmitBlock::ExitedSession) => {
                                        krill_app_core::i18n::catalog::detached::EXITED.get().into()
                                    }
                                    Some(super::ChatSubmitBlock::Starting) => {
                                        krill_app_core::i18n::catalog::bots::GRP_STARTING
                                            .get()
                                            .into()
                                    }
                                    Some(super::ChatSubmitBlock::AccountSwitching) => {
                                        ctext::ACCOUNT_SWITCHING_BLOCKED.get().into()
                                    }
                                    Some(super::ChatSubmitBlock::AccountSwitchFailed) => {
                                        ctext::ACCOUNT_SWITCH_FAILED_BLOCKED.get().into()
                                    }
                                    Some(super::ChatSubmitBlock::NoAgent) => {
                                        ctext::NO_AGENT_SUBMIT_BLOCKED.get().into()
                                    }
                                    None if no_agent && selected_provider_id.is_some() => {
                                        ctext::START_AND_SEND
                                            .format(&[("agent", model_label.as_str())])
                                            .into()
                                    }
                                    None => ctext::SEND.get().into(),
                                };
                                Button::new(SharedString::from(format!(
                                    "desktop-chat-send-{}",
                                    pane.get()
                                )))
                                .debug_selector(|| "desktop-chat-send".into())
                                .icon(Icon::new(IconName::ArrowUp).size(px(ui::ICON_MD)))
                                .tooltip(send_tooltip.clone())
                                .accessibility_label(send_tooltip)
                                .custom(
                                    ButtonCustomVariant::new(cx)
                                        .color(bg)
                                        .foreground(palette.background)
                                        .hover(palette.foreground.opacity(0.88))
                                        .active(palette.foreground.opacity(0.76)),
                                )
                                .w(px(28.))
                                .h(px(28.))
                                .p_0()
                                .rounded(px(999.))
                                .disabled(!enabled)
                                .on_click(cx.listener(
                                    move |this, event: &gpui::ClickEvent, window, cx| {
                                        if event.click_count() > 1 {
                                            return;
                                        }
                                        // Orca `#47784`: clicking Send focuses this chat pane.
                                        if this.layout.focused() != Some(pane) {
                                            this.change(false, cx, |l| l.focus(pane));
                                        }
                                        this.submit_chat_prompt_from_click(&key, window, cx);
                                    },
                                ))
                                .into_any_element()
                            }
                        }
                    })),
            )
            .into_any_element()
    }

    #[inline(never)]
    pub(super) fn render_chat_composer(
        &mut self,
        pane: super::super::PaneId,
        key: ChatKey,
        input_state: &gpui::Entity<TextareaState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.maybe_ensure_voice_status_synced(cx);
        let submit_key = key.clone();
        let palette = ui::palette(cx);
        let muted_fg = palette.muted_foreground;
        let log = self.chat.logs.get(&key);
        let meta = log.map(|l| &l.meta);
        let no_agent = self.is_chat_without_agent(&key, cx);
        let selected_provider = no_agent
            .then(|| self.resolved_selected_chat_provider(&key, cx))
            .flatten();
        let selected_provider_id = selected_provider.as_ref().map(|(id, _)| id.clone());
        let agent_id = self.chat_agent_id(&key, cx);
        let (model_choices, _) = resolved_composer_choices(&agent_id, meta);
        let apply = self.chat.composer_applies.get(&key);
        let optimistic_model = apply.and_then(|a| a.optimistic_model.as_deref());
        let optimistic_label = apply.and_then(|a| a.optimistic_label.as_deref());
        let optimistic_effort = apply.and_then(|a| a.optimistic_effort.as_deref());
        let effective_model = optimistic_model
            .or_else(|| meta.and_then(|m| m.current_model_id.as_deref().or(m.model.as_deref())))
            .map(str::to_owned);
        let effective_effort = optimistic_effort
            .or_else(|| meta.and_then(|m| m.effort.as_deref()))
            .map(str::to_owned);
        let effort_choices =
            resolved_efforts_for_model(&agent_id, meta, effective_model.as_deref());
        let is_pending = meta.is_some_and(|m| m.pending || m.model_queued)
            || apply.is_some_and(|a| a.in_flight.is_some());

        let is_structured_or_at_rest_bot =
            self.is_bot_session_structured(&key) || self.is_bot_session_at_rest(&key);
        let supported = is_structured_or_at_rest_bot || meta.is_some_and(|m| m.supported);
        let effort_supported = if is_structured_or_at_rest_bot {
            effort_choices.len() > 1
        } else {
            meta.is_some_and(|m| m.supported && m.effort_supported)
        };
        let show_effort = !no_agent
            && effort_choices.len() > 1
            && (is_structured_or_at_rest_bot || meta.is_some_and(|m| m.effort_supported));
        let model_label = if no_agent {
            selected_provider.as_ref().map_or_else(
                || ctext::AGENT_FALLBACK.get().to_string(),
                |(_, name)| name.clone(),
            )
        } else if let Some(label) = optimistic_label {
            short_model_name(label)
        } else if let Some(m) = optimistic_model {
            let exact = has_exact_model_match(Some(m), &model_choices);
            model_choices
                .iter()
                .find(|item| model_choice_is_selected(Some(m), &item.id, exact))
                .map_or_else(|| short_model_name(m), |item| item.label.clone())
        } else if let Some(label) = meta.and_then(|m| m.model_label.as_deref()) {
            short_model_name(label)
        } else if let Some(m) = effective_model.as_deref() {
            let exact = has_exact_model_match(Some(m), &model_choices);
            model_choices
                .iter()
                .find(|item| model_choice_is_selected(Some(m), &item.id, exact))
                .map_or_else(|| short_model_name(m), |item| item.label.clone())
        } else if !agent_id.is_empty() {
            agent_display_name(&agent_id)
        } else {
            ctext::AGENT_FALLBACK.get().to_string()
        };
        let effort_label = effective_effort
            .as_deref()
            .filter(|e| !e.trim().is_empty())
            .map_or_else(|| ctext::PICKER_EFFORT.get().to_owned(), effort_text);

        let context_usage = log.and_then(|l| l.context_usage.as_ref());
        let fallback_pct = meta.and_then(|m| m.context_percent);
        // A-14: On narrow split panes, collapse the secondary context metric text (`5% · 45k/1M`)
        // to ring-only first so the primary model chip stays legible.
        let compact_context_badge = self
            .chat
            .pane_widths
            .get(&pane)
            .is_some_and(|w| *w <= px(460.));
        let context_ring = format_context_badge_label(context_usage, fallback_pct)
            .filter(|(pct, _, _)| *pct >= 75 || log.is_some_and(|log| log.detailed_view))
            .map(|(pct, badge_text, tooltip_text)| {
                let color = if pct >= 90 {
                    palette.destructive
                } else if pct >= 75 {
                    palette.warning
                } else {
                    muted_fg
                };
                let description: SharedString = tooltip_text.into();
                div()
                    .id(SharedString::from(format!(
                        "chat-composer-context-{}",
                        pane.get()
                    )))
                    .debug_selector(|| "chat-composer-context".into())
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_1p5()
                    .py_0p5()
                    .rounded(ui::RADIUS_SM)
                    .bg(palette.muted.opacity(0.45))
                    .tooltip({
                        let description = description.clone();
                        move |window, cx| Tooltip::new(description.clone()).build(window, cx)
                    })
                    .child(
                        ProgressCircle::new(SharedString::from(format!(
                            "chat-composer-context-ring-{}",
                            pane.get()
                        )))
                        .value(f32::from(pct))
                        .color(color)
                        .size_4()
                        .accessibility_label(description),
                    )
                    .when(!compact_context_badge, |d| {
                        d.child(
                            div()
                                .text_size(ui::TEXT_XS)
                                .text_color(color)
                                .child(badge_text),
                        )
                    })
                    .into_any_element()
            });

        let agent_is_working =
            self.effective_chat_agent_state(&key, cx) == krill_proto::control::AgentState::Working;
        let cache_timer_pill = (!agent_is_working
            && krill_app_core::settings::prompt_cache_timer_enabled(cx))
        .then(|| {
            let ttl_ms = krill_app_core::settings::prompt_cache_ttl_ms(cx);
            // A-13 / G3: For remote hosts, only use local-clock-normalized
            // `last_turn_completed_at_ms` instead of raw remote `context_usage.captured_at_ms`.
            let completed_at_ms = log
                .and_then(|l| {
                    l.last_turn_completed_at_ms.or_else(|| {
                        (!key.0.is_remote())
                            .then(|| {
                                l.context_usage
                                    .as_ref()
                                    .map(|u| u.captured_at_ms)
                                    .filter(|&ts| ts > 0)
                            })
                            .flatten()
                    })
                })
                .unwrap_or(0);
            let now_ms = self.chat_now_epoch_ms();
            let remaining_ms = prompt_cache_remaining_ms(completed_at_ms, now_ms, ttl_ms)?;
            let countdown = format_prompt_cache_countdown(remaining_ms);
            let tip: SharedString = ctext::PROMPT_CACHE_REMAINING
                .get()
                .replace("{time}", &countdown)
                .into();
            let color = if remaining_ms < 60_000 {
                palette.warning
            } else {
                muted_fg
            };
            Some(
                div()
                    .id(SharedString::from(format!(
                        "chat-composer-cache-timer-{}",
                        pane.get()
                    )))
                    .debug_selector(|| "chat-composer-cache-timer".into())
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_1p5()
                    .py_0p5()
                    .rounded(ui::RADIUS_SM)
                    .bg(palette.muted.opacity(0.45))
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .child(
                        Icon::new(gpui_kit_assets::IconName::Timer)
                            .size(px(ui::ICON_XS))
                            .text_color(color),
                    )
                    .child(
                        div()
                            .text_size(ui::TEXT_XS)
                            .text_color(color)
                            .child(countdown),
                    )
                    .into_any_element(),
            )
        })
        .flatten();
        let cache_timer_key = key.clone();
        let cache_timer_active = cache_timer_pill.is_some();

        let quick_menu_open = self.chat.quick_menu.contains(&key);
        let model_picker_open = self.is_model_picker_open(&key);
        let provider_picker_open = self.is_provider_picker_open(&key);
        let bot_agent_picker_open = self.is_bot_agent_picker_open(&key);
        let effort_picker_open = self.is_effort_picker_open(&key);
        let bot_agent_chip = (!no_agent
            && self.bot_supports_structured_controls(&key, cx)
            && !agent_id.trim().is_empty())
        .then(|| {
            (
                krill_proto::agent::canonical_id(&agent_id).to_owned(),
                self.chat.bot_agent_switch_pending.contains(&key),
            )
        });
        let staged_switch_label = self.active_bot_staged_switch(&key).map(|sw| {
            let mut parts = Vec::new();
            if !sw.agent_id.trim().is_empty() {
                parts.push(agent_display_name(krill_proto::agent::canonical_id(
                    &sw.agent_id,
                )));
            }
            if let Some(lbl) = sw
                .model_label
                .as_deref()
                .or(sw.model.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                parts.push(short_model_name(lbl));
            }
            let target = parts.join(" ");
            ctext::AGENT_SWITCH_STAGED.format(&[("target", target.as_str())])
        });
        let has_attachments = self
            .chat
            .draft_attachments
            .get(&key)
            .is_some_and(|atts| !atts.is_empty());
        let autocomplete_open = self
            .chat
            .autocomplete
            .get(&key)
            .is_some_and(super::catalog::AutocompleteState::should_render_popover);

        // Orca's bot chat: icon-only permission picker in toolbar + host/folder/agy footer below.
        let bot = self.chat_bot(&key).map(|bot| {
            let bot_home_dir = Self::bot_folder_on(&key.0, bot);
            let path = bot
                .workspace
                .as_deref()
                .map(std::path::PathBuf::from)
                .or_else(|| bot_home_dir.clone());
            let folder = bot.workspace.as_deref().map_or_else(
                || bot.name.clone(),
                |w| {
                    let wp = std::path::Path::new(w);
                    let base = wp
                        .file_name()
                        .map_or_else(|| w.to_owned(), |n| n.to_string_lossy().into_owned());
                    let is_own_folder = bot_home_dir
                        .as_deref()
                        .is_some_and(|home| krill_proto::path::equivalent(home, wp))
                        || base == bot.slug
                        || base == bot.id.as_str();
                    if is_own_folder {
                        bot.name.clone()
                    } else {
                        base
                    }
                },
            );
            (bot.id.clone(), bot.permission, folder, path)
        });
        let permission_picker_open = self.chat.permission_picker.contains(&key);
        let agy_auth_open = self.chat.agy_auth_picker.contains(&key);
        let bot_permission = bot.as_ref().map(|(_, perm, _, _)| *perm);
        let is_primary_pane = self.is_primary_chat_pane_for_key(pane, &key, cx);

        let popovers = if is_primary_pane {
            self.render_chat_composer_popovers(
                &ComposerPopoverParams {
                    pane,
                    key: &key,
                    input_state,
                    effective_model: effective_model.as_deref(),
                    effective_effort: effective_effort.as_deref(),
                    effort_choices: &effort_choices,
                    selected_provider_id: selected_provider_id.as_deref(),
                    supported,
                    effort_supported,
                    show_effort,
                    bot_perm: bot.as_ref().map(|(id, perm, _, _)| (id, *perm)),
                    quick_menu_open,
                    model_picker_open,
                    provider_picker_open,
                    bot_agent_picker_open,
                    effort_picker_open,
                    permission_picker_open,
                    agy_auth_open,
                    autocomplete_open,
                },
                window,
                cx,
            )
        } else {
            ComposerPopovers::default()
        };
        let (image_paths, image_thumbs, attachment_chips) =
            self.render_chat_composer_attachments(pane, &key, cx);

        let blocked_reason = self.chat_submit_blocked_reason(&key, cx);
        let agent_state = self.effective_chat_agent_state(&key, cx);
        let cancel_account_key = key.clone();
        // S-09: For bound bot chats, `prompt_tasks` awaits daemon `SendBotChatPrompt` (not raw PTY
        // paste). Once the bot is `Working`, allow Stop instead of showing an unclickable spinner.
        let bot_working_with_rpc = bot.is_some()
            && agent_state == krill_proto::control::AgentState::Working
            && !self.paste_queue.has_pending_for(pane)
            && self.chat.prompt_tasks.contains_key(&key);
        let submission = if !bot_working_with_rpc
            && (self.chat.prompt_tasks.contains_key(&key)
                || self.chat.launch_prompt_tasks.contains_key(&pane)
                || self.paste_queue.has_pending_for(pane))
        {
            super::ComposerSubmissionState::InFlight
        } else if self.chat.prompt_review.contains(&key) {
            super::ComposerSubmissionState::ReviewRequired
        } else if blocked_reason.is_some() || bot_working_with_rpc {
            super::ComposerSubmissionState::Blocked
        } else {
            super::ComposerSubmissionState::Ready
        };
        let stop_cooling_down = self.is_chat_stop_cooldown(&key, cx);
        let draft_empty = {
            let state = input_state.read(cx);
            super::strip_image_token_spans(state.value().as_ref(), state.tokens())
                .trim()
                .is_empty()
                && !has_attachments
        };
        // S-02: Non-paused bot chats with Bot RPC auto-resume dormant/exited sessions on send,
        // so keep Send enabled when `blocked_reason.is_none()`.
        let effective_agent_state = if agent_state == krill_proto::control::AgentState::Exited
            && blocked_reason.is_none()
        {
            krill_proto::control::AgentState::Done
        } else {
            agent_state
        };
        let primary_action = super::composer_primary_action(super::ComposerPrimaryInput {
            agent_state: effective_agent_state,
            submission,
            draft_empty,
            stop_cooling_down,
        });
        let is_working_now = agent_state == krill_proto::control::AgentState::Working;
        let queued_strip =
            self.render_chat_queued_strip(pane, &key, is_working_now, submission, cx);

        let agy_chip = self.chat_is_agy(&key, cx).then(|| {
            let agy_label = match &self.chat.agy_version {
                Some(ver) => ctext::AGY_PROGRAM_YOUR_VER.format(&[("version", ver.as_str())]),
                None => ctext::AGY_PROGRAM_YOUR.get().to_owned(),
            };
            let agy_key = key.clone();
            let agy_down_key = key.clone();
            Button::new(SharedString::from(format!(
                "chat-composer-agy-auth-{}",
                pane.get()
            )))
            .debug_selector(|| "chat-composer-agy-auth".into())
            .icon(
                Icon::new(gpui_kit_assets::IconName::SquareTerminal)
                    .size(px(ui::ICON_XS))
                    .text_color(muted_fg),
            )
            .label(agy_label)
            .dropdown_caret(true)
            .ghost()
            .xsmall()
            .text_color(muted_fg)
            .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                cx.stop_propagation();
                cx.default_global::<DismissedComposerPopovers>().agy_picker =
                    agy_auth_open.then(|| agy_down_key.clone());
            })
            .on_click(cx.listener(move |this, event, _, cx| {
                let dismissed = matches!(event, gpui::ClickEvent::Mouse(_))
                    && cx
                        .default_global::<DismissedComposerPopovers>()
                        .agy_picker
                        .take()
                        .as_ref()
                        == Some(&agy_key);
                if dismissed {
                    this.chat.agy_auth_picker.remove(&agy_key);
                    cx.notify();
                    return;
                }
                let was_open = this.chat.agy_auth_picker.contains(&agy_key);
                this.close_all_composer_popovers(&agy_key);
                if !was_open {
                    this.chat.agy_auth_picker.insert(agy_key.clone());
                }
                cx.notify();
            }))
        });

        let workspace_footer = (bot.is_some() || agy_chip.is_some()).then(|| {
            let host_label = self.chat_host_label(&key.0, cx);
            let folder_el = bot.map(|(_, _, folder, path)| {
                let path_text = path.map(|p| p.display().to_string()).unwrap_or_default();
                // Orca `NativeChatComposerWorkspace.tsx`: plain bot folder shows name only (no "· Folder").
                let folder_label = folder;
                if path_text.is_empty() {
                    div()
                        .id(SharedString::from(format!(
                            "chat-composer-folder-{}",
                            pane.get()
                        )))
                        .debug_selector(|| "chat-composer-folder".into())
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_1p5()
                        .text_size(ui::TEXT_XS)
                        .text_color(muted_fg)
                        .child(
                            Icon::default()
                                .data(ui::icons::FOLDER_SVG)
                                .size(px(ui::ICON_XS)),
                        )
                        .child(div().truncate().child(folder_label))
                        .into_any_element()
                } else {
                    ui::button_with_tooltip(
                        Button::new(SharedString::from(format!(
                            "chat-composer-folder-{}",
                            pane.get()
                        )))
                        .debug_selector(|| "chat-composer-folder".into())
                        .icon(
                            Icon::default()
                                .data(ui::icons::FOLDER_SVG)
                                .size(px(ui::ICON_XS)),
                        )
                        .label(folder_label)
                        .ghost()
                        .xsmall()
                        .max_w_full()
                        .text_color(muted_fg)
                        .on_click({
                            let path_text = path_text.clone();
                            cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    path_text.clone(),
                                ));
                                this.notice = Some(btext::SV_PATH_COPIED.get().to_owned());
                                cx.notify();
                            })
                        }),
                        format!("chat-composer-folder-tip-{}", pane.get()),
                        format!("{}: {path_text}", btext::SV_COPY_PATH.get()),
                    )
                    .into_any_element()
                }
            });
            div()
                .id(SharedString::from(format!(
                    "chat-composer-workspace-{}",
                    pane.get()
                )))
                .debug_selector(|| "chat-composer-workspace".into())
                .w_full()
                .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                .min_w_0()
                .mt_1()
                .h(px(22.))
                .px_3()
                .flex()
                .items_center()
                .gap_1p5()
                .text_size(ui::TEXT_XS)
                .text_color(muted_fg)
                .child(
                    div()
                        .flex_none()
                        .max_w(px(160.))
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            Icon::default()
                                .data(ui::icons::SERVER_SVG)
                                .size(px(ui::ICON_XS)),
                        )
                        .child(div().truncate().child(host_label)),
                )
                .children(folder_el.map(|el| {
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .flex()
                        .items_center()
                        .child(el)
                }))
                .children(agy_chip.map(|chip| {
                    div()
                        .ml_auto()
                        .flex_none()
                        .flex()
                        .items_center()
                        .child(chip)
                }))
        });

        let reply_banner = self
            .chat
            .reply_targets
            .get(&key)
            .cloned()
            .map(|target| super::selection_quote::render_reply_banner(pane, &key, &target, cx));
        // Orca `#42129`: leading `/btw ` or `/side ` shows a muted dismissible `Side chat` pill.
        let side_chat_pill = self
            .chat
            .side_chat_mode
            .get(&key)
            .cloned()
            .map(|prefix| super::side_chat::render_side_chat_pill(pane, &key, &prefix, cx));
        let worker_dock = self.render_chat_worker_dock(pane, &key, cx);
        let narrow_toolbar = window.viewport_size().width <= px(460.)
            || self
                .chat
                .pane_widths
                .get(&pane)
                .is_some_and(|w| *w <= px(460.));
        let ultra_narrow_toolbar = window.viewport_size().width <= px(360.)
            || self
                .chat
                .pane_widths
                .get(&pane)
                .is_some_and(|w| *w <= px(360.));
        let toolbar = self.render_chat_composer_toolbar(
            ComposerToolbarParams {
                pane,
                key: key.clone(),
                input_state: input_state.clone(),
                no_agent,
                selected_provider_id,
                bot_agent_chip,
                bot_agent_picker_open,
                staged_switch_label,
                model_label,
                effort_label,
                is_pending,
                show_effort,
                quick_menu_open,
                model_picker_open,
                provider_picker_open,
                effort_picker_open,
                permission_picker_open,
                bot_permission,
                context_ring,
                cache_timer_pill,
                primary_action,
                blocked_reason,
                narrow_toolbar,
                ultra_narrow_toolbar,
            },
            cx,
        );
        let inner_card = div()
            .id(SharedString::from(format!(
                "desktop-chat-composer-{}",
                pane.get()
            )))
            .debug_selector(|| "desktop-chat-composer".into())
            .capture_action(cx.listener({
                let bs_key = key.clone();
                let bs_input = input_state.clone();
                move |this, _: &gpui_component::input::Backspace, window, cx| {
                    if bs_input.read(cx).focus_handle(cx).is_focused(window)
                        && !super::Shell::chat_input_is_composing(&bs_input, window, cx)
                        && this.side_chat_backspace(&bs_key, window, cx)
                    {
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                }
            }))
            .capture_action(cx.listener({
                let up_key = key.clone();
                let up_input = input_state.clone();
                move |this, _: &gpui_component::input::MoveUp, window, cx| {
                    if let Some(ac) = this.chat.autocomplete.get_mut(&up_key)
                        && ac.is_open()
                    {
                        ac.step_selection(-1);
                        cx.stop_propagation();
                        cx.notify();
                    } else if this
                        .chat
                        .autocomplete
                        .get(&up_key)
                        .is_some_and(super::catalog::AutocompleteState::should_render_popover)
                    {
                        cx.stop_propagation();
                    } else if this.step_chat_model_picker(&up_key, -1, cx) {
                        cx.stop_propagation();
                        cx.notify();
                    } else if up_input.read(cx).focus_handle(cx).is_focused(window)
                        && this.step_chat_prompt_history(&up_key, -1, window, cx)
                    {
                        window.prevent_default();
                        cx.stop_propagation();
                        cx.notify();
                    }
                }
            }))
            .capture_action(cx.listener({
                let down_key = key.clone();
                let down_input = input_state.clone();
                move |this, _: &gpui_component::input::MoveDown, window, cx| {
                    if let Some(ac) = this.chat.autocomplete.get_mut(&down_key)
                        && ac.is_open()
                    {
                        ac.step_selection(1);
                        cx.stop_propagation();
                        cx.notify();
                    } else if this
                        .chat
                        .autocomplete
                        .get(&down_key)
                        .is_some_and(super::catalog::AutocompleteState::should_render_popover)
                    {
                        cx.stop_propagation();
                    } else if this.step_chat_model_picker(&down_key, 1, cx) {
                        cx.stop_propagation();
                        cx.notify();
                    } else if down_input.read(cx).focus_handle(cx).is_focused(window)
                        && this.step_chat_prompt_history(&down_key, 1, window, cx)
                    {
                        window.prevent_default();
                        cx.stop_propagation();
                        cx.notify();
                    }
                }
            }))
            .capture_action(cx.listener({
                let tab_key = key.clone();
                move |this, _: &gpui_component::input::IndentInline, window, cx| {
                    if this.accept_chat_autocomplete(&tab_key, None, false, window, cx) {
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                }
            }))
            .capture_action(cx.listener({
                let enter_key = key.clone();
                let enter_input = input_state.clone();
                move |this, action: &gpui_component::input::Enter, window, cx| {
                    if this.chat_model_search_is_focused(&enter_key, window, cx) {
                        if this.chat_model_search_is_composing(&enter_key, window, cx) {
                            return;
                        }
                        if !action.secondary && !action.shift {
                            let _ = this.accept_chat_model_picker(&enter_key, cx);
                        }
                        window.prevent_default();
                        cx.stop_propagation();
                        return;
                    }
                    if !action.secondary && !action.shift {
                        if super::Shell::chat_input_is_composing(&enter_input, window, cx) {
                            return;
                        }
                        if this.chat_autocomplete_should_submit_directly(
                            &enter_key,
                            &enter_input,
                            cx,
                        ) {
                            if let Some(ac) = this.chat.autocomplete.get_mut(&enter_key) {
                                ac.close();
                                ac.dismissed = None;
                            }
                            return;
                        }
                        if this.accept_chat_autocomplete(&enter_key, None, true, window, cx)
                            || this.accept_chat_model_picker(&enter_key, cx)
                        {
                            window.prevent_default();
                            cx.stop_propagation();
                        }
                    }
                }
            }))
            .capture_action(cx.listener({
                let paste_key = key.clone();
                let paste_input = input_state.clone();
                move |this, _: &gpui_component::input::Paste, window, cx| {
                    if paste_input.read(cx).focus_handle(cx).is_focused(window) {
                        this.intercept_chat_clipboard_paste(&paste_key, window, cx);
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                }
            }))
            .capture_action(cx.listener({
                let escape_key = key.clone();
                let escape_input = input_state.clone();
                move |this, _: &gpui_component::input::Escape, window, cx| {
                    if super::Shell::chat_input_is_composing(&escape_input, window, cx)
                        || this.chat_model_search_is_composing(&escape_key, window, cx)
                    {
                        window.prevent_default();
                        return;
                    }
                    if this.dismiss_open_composer_popover(&escape_key) {
                        window.prevent_default();
                        cx.stop_propagation();
                        if !escape_input.read(cx).focus_handle(cx).is_focused(window) {
                            escape_input.update(cx, |state, cx| state.focus(window, cx));
                        }
                        cx.notify();
                    } else if this.chat.finds.contains_key(&escape_key) {
                        this.close_chat_find(&escape_key, window, cx);
                        window.prevent_default();
                        cx.stop_propagation();
                    } else if this.dismiss_chat_selection_quote(&escape_key, window, cx)
                        || this.dismiss_chat_reply_target(&escape_key, cx)
                        || ((this.effective_chat_agent_state(&escape_key, cx)
                            == krill_proto::control::AgentState::Working
                            || (this.bound_bot_id_for_chat(&escape_key, cx).is_some()
                                && this.bot_prompt_in_flight(&escape_key)))
                            && this.interrupt_chat_turn(&escape_key, cx))
                    {
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                }
            }))
            .capture_key_down(cx.listener({
                let escape_key = key.clone();
                let escape_input = input_state.clone();
                move |this, e: &gpui::KeyDownEvent, window, cx| {
                    if e.keystroke.key != "escape"
                        || e.keystroke.modifiers.modified()
                        || window.default_prevented()
                    {
                        return;
                    }
                    if super::Shell::chat_input_is_composing(&escape_input, window, cx)
                        || this.chat_model_search_is_composing(&escape_key, window, cx)
                    {
                        return;
                    }
                    if this.dismiss_open_composer_popover(&escape_key) {
                        cx.stop_propagation();
                        if !escape_input.read(cx).focus_handle(cx).is_focused(window) {
                            escape_input.update(cx, |state, cx| state.focus(window, cx));
                        }
                        cx.notify();
                    } else if this.chat.finds.contains_key(&escape_key) {
                        this.close_chat_find(&escape_key, window, cx);
                        cx.stop_propagation();
                    } else if this.dismiss_chat_selection_quote(&escape_key, window, cx)
                        || this.dismiss_chat_reply_target(&escape_key, cx)
                        || ((this.effective_chat_agent_state(&escape_key, cx)
                            == krill_proto::control::AgentState::Working
                            || (this.bound_bot_id_for_chat(&escape_key, cx).is_some()
                                && this.bot_prompt_in_flight(&escape_key)))
                            && this.interrupt_chat_turn(&escape_key, cx))
                    {
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                }
            }))
            .on_action(cx.listener({
                let submit_input = input_state.clone();
                move |this, action: &gpui_component::input::Enter, window, cx| {
                    if !submit_input.read(cx).focus_handle(cx).is_focused(window) {
                        return;
                    }
                    if action.secondary && !action.shift {
                        this.submit_alternate_chat_prompt(&submit_key, window, cx);
                    } else if action.shift {
                        cx.propagate();
                    } else {
                        this.submit_chat_prompt(&submit_key, window, cx);
                    }
                }
            }))
            .relative()
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener({
                    let sync_key = key.clone();
                    move |_, _, window, cx| {
                        let sync_key = sync_key.clone();
                        let weak = cx.weak_entity();
                        window.defer(cx, move |window, cx| {
                            weak.update(cx, |this, cx| {
                                this.sync_chat_autocomplete(&sync_key, window, cx);
                            })
                            .ok();
                        });
                    }
                }),
            )
            .on_key_up(cx.listener({
                let sync_key = key.clone();
                move |_, e: &gpui::KeyUpEvent, window, cx| {
                    if matches!(
                        e.keystroke.key.as_str(),
                        "left" | "right" | "up" | "down" | "home" | "end"
                    ) {
                        let sync_key = sync_key.clone();
                        let weak = cx.weak_entity();
                        window.defer(cx, move |window, cx| {
                            weak.update(cx, |this, cx| {
                                this.sync_chat_autocomplete(&sync_key, window, cx);
                            })
                            .ok();
                        });
                    }
                }
            }))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener({
                    let focus_input = input_state.clone();
                    let card_key = key.clone();
                    move |this, _, window, cx| {
                        if this.close_all_composer_popovers(&card_key) {
                            cx.notify();
                        }
                        this.focus_chat_pane_for_input(pane, cx);
                        if !focus_input.read(cx).focus_handle(cx).is_focused(window) {
                            focus_input.update(cx, |state, cx| state.focus(window, cx));
                        }
                        cx.stop_propagation();
                    }
                }),
            )
            .w_full()
            .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
            .min_w_0()
            .rounded(ui::RADIUS_XL)
            .border_1()
            .border_color(palette.chat_composer_border())
            .bg(palette.chat_composer_surface())
            .p_1p5()
            .flex()
            .flex_col()
            .gap_1()
            .children(popovers.quick_menu)
            .children(popovers.model_picker)
            .children(popovers.provider_picker)
            .children(popovers.bot_agent_picker)
            .children(popovers.effort_picker)
            .children(popovers.permission_popover)
            .children(popovers.agy_auth_popover)
            .children(popovers.resume_search_popover)
            .children(popovers.autocomplete_popover)
            .children(reply_banner)
            .children(side_chat_pill)
            .children(image_thumbs)
            .children(attachment_chips)
            .child({
                let input_aria_label = if stop_cooling_down {
                    ctext::SEND_AFTER_STOP.get()
                } else {
                    ctext::PROMPT_PLACEHOLDER.get()
                };
                if is_primary_pane {
                    Textarea::new(input_state)
                        .small()
                        .appearance(false)
                        // Orca `NativeChatImageReferencePill`: an image sits in the prompt as a chip
                        // numbered like its thumbnail, "이미지가 제거됨" once the thumbnail is gone.
                        .token({
                            move |token, _, cx| {
                                let number = token
                                    .token()
                                    .id()
                                    .strip_prefix(super::IMAGE_TOKEN_PREFIX)
                                    .and_then(|path| {
                                        image_paths.iter().position(|p| {
                                            p.as_os_str() == std::ffi::OsStr::new(path)
                                        })
                                    })
                                    .map(|ix| ix + 1);
                                super::image_token_pill(number, token.is_selected(), cx)
                            }
                        })
                        .w_full()
                        .min_w_0()
                        .accessibility_id("chat-composer-input")
                        .aria_label(input_aria_label)
                        .into_any_element()
                } else {
                    let (draft_text, placeholder) = {
                        let state = input_state.read(cx);
                        (
                            state.value().to_string(),
                            state.presentation().placeholder().clone(),
                        )
                    };
                    let draft_empty = draft_text.is_empty();
                    let slot_input_down = input_state.clone();
                    let slot_input_click = input_state.clone();
                    let slot_key_down = key.clone();
                    let slot_key_click = key;
                    div()
                        .id(SharedString::from(format!(
                            "chat-composer-input-slot-{}",
                            pane.get()
                        )))
                        .debug_selector(|| "chat-composer-input-slot".into())
                        .role(gpui::Role::Button)
                        .aria_label(input_aria_label)
                        .w_full()
                        .min_w_0()
                        .min_h(px(40.))
                        .px_2()
                        .py_1()
                        .cursor_text()
                        .text_size(ui::TEXT_SM)
                        .text_color(if draft_empty {
                            muted_fg
                        } else {
                            palette.foreground
                        })
                        .line_clamp(8)
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                this.close_all_composer_popovers(&slot_key_down);
                                this.focus_chat_pane_for_input(pane, cx);
                                slot_input_down.update(cx, |state, cx| state.focus(window, cx));
                                cx.notify();
                                cx.stop_propagation();
                            }),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.close_all_composer_popovers(&slot_key_click);
                            this.focus_chat_pane_for_input(pane, cx);
                            slot_input_click.update(cx, |state, cx| state.focus(window, cx));
                            cx.notify();
                            cx.stop_propagation();
                        }))
                        .child(if draft_empty {
                            placeholder
                        } else {
                            SharedString::from(draft_text)
                        })
                        .into_any_element()
                }
            })
            .child(toolbar);

        let account_switch_block_strip = match blocked_reason {
            Some(
                reason @ (super::ChatSubmitBlock::AccountSwitching
                | super::ChatSubmitBlock::AccountSwitchFailed),
            ) => {
                let failed = reason == super::ChatSubmitBlock::AccountSwitchFailed;
                let (cancel_host, cancel_session) = cancel_account_key;
                let strip_bg = if failed {
                    palette.destructive.opacity(0.10)
                } else {
                    palette.accent.opacity(0.10)
                };
                let message = if failed {
                    ctext::ACCOUNT_SWITCH_FAILED_BLOCKED.get()
                } else {
                    ctext::ACCOUNT_SWITCHING_BLOCKED.get()
                };
                Some(
                    div()
                        .id(SharedString::from(format!(
                            "chat-account-switch-block-{}",
                            pane.get()
                        )))
                        .debug_selector(|| "chat-account-switch-block".into())
                        .w_full()
                        .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                        .min_w_0()
                        .mb_1p5()
                        .px_3()
                        .py_1p5()
                        .rounded(ui::RADIUS_SM)
                        .border_1()
                        .border_color(palette.border)
                        .bg(strip_bg)
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(ui::TEXT_XS)
                                .text_color(palette.foreground)
                                .child(message),
                        )
                        .child(
                            ui::ghost(
                                SharedString::from(format!(
                                    "chat-account-switch-cancel-{}",
                                    pane.get()
                                )),
                                krill_app_core::i18n::catalog::shell::ACCOUNT_SWITCH_CANCEL_BTN
                                    .get(),
                            )
                            .flex_none()
                            .xsmall()
                            .debug_selector(|| "chat-account-switch-cancel".into())
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.cancel_session_account_switch(
                                        cancel_host.clone(),
                                        cancel_session,
                                        cx,
                                    );
                                },
                            )),
                        ),
                )
            }
            _ => None,
        };

        let no_agent_block_strip =
            (blocked_reason == Some(super::ChatSubmitBlock::NoAgent)).then(|| {
                div()
                    .id(SharedString::from(format!(
                        "chat-no-agent-block-{}",
                        pane.get()
                    )))
                    .debug_selector(|| "chat-no-agent-block".into())
                    .w_full()
                    .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                    .min_w_0()
                    .mb_1p5()
                    .px_3()
                    .py_1p5()
                    .rounded(ui::RADIUS_SM)
                    .border_1()
                    .border_color(palette.border)
                    .bg(palette.muted.opacity(0.45))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(ui::TEXT_XS)
                            .text_color(muted_fg)
                            .child(ctext::NO_AGENT_SUBMIT_BLOCKED.get()),
                    )
                    .child(
                        ui::ghost(
                            SharedString::from(format!(
                                "chat-no-agent-switch-terminal-{}",
                                pane.get()
                            )),
                            ctext::SWITCH_TO_TERMINAL.get(),
                        )
                        .flex_none()
                        .xsmall()
                        .debug_selector(|| "chat-no-agent-switch-terminal".into())
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                if this.layout.focused() != Some(pane) {
                                    this.change(false, cx, |l| l.focus(pane));
                                }
                                this.switch_pane_to_terminal(pane, window, cx);
                            },
                        )),
                    )
            });

        self.sync_prompt_cache_timer(&cache_timer_key, cache_timer_active, cx);

        div()
            .w_full()
            .min_w_0()
            .flex_none()
            .px_3()
            .pt_2()
            .pb_3()
            .bg(palette.chat_canvas())
            .flex()
            .flex_col()
            .items_center()
            .children(worker_dock)
            .children(queued_strip)
            .children(account_switch_block_strip)
            .children(no_agent_block_strip)
            .child(inner_card)
            .children(workspace_footer)
            .into_any_element()
    }

    pub(super) fn render_chat_prompt_notices(
        &self,
        pane: super::super::PaneId,
        key: &ChatKey,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let palette = ui::palette(cx);
        let pid = pane.get();
        let mut notices = Vec::new();
        // An error lines up with the composer under it instead of running edge to edge.
        let column = |strip: AnyElement| {
            div()
                .w_full()
                .flex()
                .justify_center()
                .px_3()
                .pb_1()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                        .child(strip),
                )
                .into_any_element()
        };
        if self.chat.poll_failed.contains(key) && !self.is_remote_host_offline(&key.0, cx) {
            notices.push(column(
                ui::error_banner(palette, ctext::POLL_FAILED.get())
                    .id(SharedString::from(format!("chat-poll-error-{pid}")))
                    .debug_selector(|| "chat-poll-error".into())
                    .into_any_element(),
            ));
        }
        let is_working = self.effective_chat_agent_state(key, cx)
            == krill_proto::control::AgentState::Working
            || self.bot_prompt_in_flight(key);
        let prompt_error_text = self.chat.prompt_error_messages.get(key).map(String::as_str);
        if self.chat.prompt_failed.contains(key) {
            let dismiss_key = key.clone();
            let banner_text = prompt_error_text.unwrap_or_else(|| ctext::PROMPT_FAILED.get());
            notices.push(column(
                ui::error_banner(palette, banner_text)
                    .id(SharedString::from(format!("chat-prompt-error-{pid}")))
                    .debug_selector(|| "chat-prompt-error".into())
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        Button::new(SharedString::from(format!(
                            "chat-prompt-error-dismiss-{pid}"
                        )))
                        .debug_selector(|| "chat-prompt-error-dismiss".into())
                        .flex_none()
                        .icon(IconName::Close)
                        .tooltip(ctext::DISMISS_ERROR.get())
                        .accessibility_label(ctext::DISMISS_ERROR.get())
                        .xsmall()
                        .ghost()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.chat.prompt_failed.remove(&dismiss_key);
                            this.chat.prompt_error_messages.remove(&dismiss_key);
                            cx.notify();
                        })),
                    )
                    .into_any_element(),
            ));
        }
        // DAEMON-2: Surface `BotSessionSummary.last_error` in Chat UI when non-empty and not
        // already dismissed or duplicated by the active prompt error banner.
        if !is_working
            && let Some(last_err) = self
                .chat_bot_session_summary(key)
                .and_then(|s| s.last_error.as_deref())
                .map(str::trim)
                .filter(|e| !e.is_empty())
            && self
                .chat
                .dismissed_bot_session_errors
                .get(key)
                .map(String::as_str)
                != Some(last_err)
            && prompt_error_text != Some(last_err)
        {
            let dismiss_key = key.clone();
            let dismissed_text = last_err.to_owned();
            notices.push(column(
                ui::error_banner(palette, last_err)
                    .id(SharedString::from(format!("chat-bot-session-error-{pid}")))
                    .debug_selector(|| "chat-bot-session-error".into())
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        Button::new(SharedString::from(format!(
                            "chat-bot-session-error-dismiss-{pid}"
                        )))
                        .debug_selector(|| "chat-bot-session-error-dismiss".into())
                        .flex_none()
                        .icon(IconName::Close)
                        .tooltip(ctext::DISMISS_ERROR.get())
                        .accessibility_label(ctext::DISMISS_ERROR.get())
                        .xsmall()
                        .ghost()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.chat
                                .dismissed_bot_session_errors
                                .insert(dismiss_key.clone(), dismissed_text.clone());
                            cx.notify();
                        })),
                    )
                    .into_any_element(),
            ));
        }
        if self.chat.multiline_blocked.contains(key) {
            let dismiss_key = key.clone();
            notices.push(column(
                ui::error_banner(palette, ctext::MULTILINE_BLOCKED.get())
                    .id(SharedString::from(format!("chat-multiline-error-{pid}")))
                    .debug_selector(|| "chat-multiline-error".into())
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        Button::new(SharedString::from(format!(
                            "chat-multiline-error-dismiss-{pid}"
                        )))
                        .debug_selector(|| "chat-multiline-error-dismiss".into())
                        .flex_none()
                        .icon(IconName::Close)
                        .tooltip(ctext::DISMISS_ERROR.get())
                        .accessibility_label(ctext::DISMISS_ERROR.get())
                        .xsmall()
                        .ghost()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.chat.multiline_blocked.remove(&dismiss_key);
                            cx.notify();
                        })),
                    )
                    .into_any_element(),
            ));
        }
        if !is_working
            && self
                .chat
                .logs
                .get(key)
                .is_some_and(|log| log.meta.rate_limited)
        {
            notices.push(column(self.render_rate_limit_banner(pane, key, cx)));
        }
        if let Some((busy_pane, busy_bot_id)) = self.chat.bot_takeover_busy.get(key).cloned() {
            let force_key = key.clone();
            let cancel_key = key.clone();
            notices.push(
                div()
                    .id(SharedString::from(format!(
                        "chat-takeover-busy-banner-{pid}"
                    )))
                    .debug_selector(|| "chat-takeover-busy-banner".into())
                    .role(gpui::Role::Alert)
                    .w_full()
                    .flex()
                    .justify_center()
                    .px_3()
                    .pb_1()
                    .child(
                        div()
                            .w_full()
                            .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                            .rounded(ui::RADIUS_MD)
                            .border_1()
                            .border_color(palette.warning.opacity(0.35))
                            .bg(palette.warning.opacity(0.1))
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
                                    .min_w(px(180.))
                                    .flex()
                                    .flex_col()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .text_size(ui::TEXT_SM)
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(palette.foreground)
                                            .child(ctext::TAKEOVER_BUSY_TITLE.get()),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .text_size(ui::TEXT_XS)
                                            .text_color(palette.muted_foreground)
                                            .child(ctext::TAKEOVER_BUSY_DESC.get()),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "chat-takeover-cancel-{pid}"
                                        )))
                                        .debug_selector(|| "chat-takeover-cancel-btn".into())
                                        .label(ctext::QUESTION_CANCEL.get())
                                        .ghost()
                                        .xsmall()
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                this.dismiss_bot_takeover_busy(&cancel_key, cx);
                                            }),
                                        ),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "chat-takeover-force-{pid}"
                                        )))
                                        .debug_selector(|| "chat-takeover-force-btn".into())
                                        .label(ctext::TAKEOVER_FORCE_BTN.get())
                                        .danger()
                                        .xsmall()
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                this.takeover_bot_terminal_for_pane(
                                                    busy_pane,
                                                    force_key.clone(),
                                                    busy_bot_id.clone(),
                                                    true,
                                                    Some(window.window_handle()),
                                                    cx,
                                                );
                                            }),
                                        ),
                                    ),
                            ),
                    )
                    .into_any_element(),
            );
        }
        if let Some(prompt) = self
            .bot_chat_state(key)
            .and_then(|st| st.pending_prompt.clone())
        {
            notices.push(self.render_structured_pending_prompt_card(pane, key, &prompt, cx));
        }
        if self.chat.prompt_review.contains(key) {
            notices.push(column(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        ui::error_banner(palette, ctext::PROMPT_REVIEW.get())
                            .id(SharedString::from(format!("chat-prompt-review-{pid}")))
                            .debug_selector(|| "chat-prompt-review".into()),
                    )
                    .child(
                        Button::new(SharedString::from(format!("chat-prompt-review-done-{pid}")))
                            .debug_selector(|| "chat-prompt-review-done".into())
                            .flex_none()
                            .label(ctext::REVIEW_DONE.get())
                            .small()
                            .ghost()
                            .on_click(cx.listener({
                                let key = key.clone();
                                move |this, _, _, cx| {
                                    this.chat.prompt_review.remove(&key);
                                    cx.notify();
                                }
                            })),
                    )
                    .into_any_element(),
            ));
        }
        notices
    }
}

impl Shell {
    /// Orca's `NativeChatUsageLimitRow` (`#47079`): the gauge, "{agent} 사용량 한도에 도달했습니다"
    /// with when it can continue, Switch account, Continue after switch even when reset time is
    /// unknown, auto-continue clock, and more-options dropdown.
    fn render_rate_limit_banner(
        &self,
        pane: super::super::PaneId,
        key: &ChatKey,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
        let palette = ui::palette(cx);
        let pid = pane.get();
        let now = self.chat_now_secs();
        let info = self.chat_limit_info(key, cx);
        let ready_after_switch = self.rate_limit_ready_after_switch(key, cx);
        let resumable = info.is_some_and(|i| {
            i.reset_at.saturating_sub(now) <= rate_limit::RESET_HORIZON_SECS
                && rate_limit::reset_clock(i.reset_at).is_some()
        });
        let scheduled = self.chat.auto_continue.get(key).map(|e| e.reset_at);
        let agent = self
            .chat
            .logs
            .get(key)
            .map(|log| log.agent.clone())
            .unwrap_or_default();
        let (title, status) = if ready_after_switch {
            (ctext::LIMIT_SWITCHED_READY.get().to_owned(), String::new())
        } else {
            rate_limit::banner_words(info, &agent, scheduled.is_some())
        };
        let muted = palette.muted_foreground;
        let mut tools = div().flex_none().ml_auto().flex().items_center().gap_0p5();
        if ready_after_switch {
            let continue_key = key.clone();
            tools = tools.child(
                Button::new(SharedString::from(format!(
                    "chat-rate-limit-continue-{pid}"
                )))
                .debug_selector(|| "chat-rate-limit-continue".into())
                .label(ctext::LIMIT_CONTINUE_NOW.get())
                .primary()
                .xsmall()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.continue_after_rate_limit(&continue_key, cx);
                })),
            );
        }
        let alternatives = self
            .sidebar
            .read(cx)
            .session_account_alternatives(&key.0, key.1);
        let switch = Button::new(SharedString::from(format!("chat-switch-account-{pid}")))
            .debug_selector(|| "chat-switch-account".into())
            .icon(gpui_kit_assets::IconName::ArrowLeftRight)
            .small()
            .ghost()
            .text_color(muted);
        let switch = if alternatives.is_empty() {
            switch
                .tooltip(ctext::ADD_ACCOUNT.get())
                .accessibility_label(ctext::ADD_ACCOUNT.get())
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_settings(
                        krill_app_core::settings::AdminTab::Accounts,
                        Some(window),
                        cx,
                    );
                }))
                .into_any_element()
        } else {
            let shell = cx.weak_entity();
            let key = key.clone();
            switch
                .tooltip(ctext::SWITCH_ACCOUNT.get())
                .accessibility_label(ctext::SWITCH_ACCOUNT.get())
                .dropdown_menu(move |mut menu, _, _| {
                    let now = krill_app_core::accounts::display::now();
                    for (account, label) in &alternatives {
                        let usage = krill_app_core::accounts::display::summary(&account.usage, now);
                        let target = krill_app_core::sidebar::SwitchSessionAccount {
                            host: key.0.clone(),
                            session: key.1,
                            provider: account.provider,
                            account_id: account.id.clone(),
                        };
                        let (shell, key) = (shell.clone(), key.clone());
                        menu = menu.item(
                            PopupMenuItem::new(format!("{label} · {usage}"))
                                .icon(ui::icons::provider_menu_icon(account.provider))
                                .on_click(move |_, _, cx| {
                                    shell
                                        .update(cx, |this, cx| {
                                            this.cancel_auto_continue(&key, cx);
                                            this.sidebar.update(cx, |s, cx| {
                                                s.switch_session_account(target.clone(), cx);
                                            });
                                            cx.notify();
                                        })
                                        .ok();
                                }),
                        );
                    }
                    let shell = shell.clone();
                    menu.separator().item(
                        PopupMenuItem::new(ctext::MANAGE_ACCOUNTS.get()).on_click(
                            move |_, window, cx| {
                                shell
                                    .update(cx, |this, cx| {
                                        this.open_settings(
                                            krill_app_core::settings::AdminTab::Accounts,
                                            Some(window),
                                            cx,
                                        );
                                    })
                                    .ok();
                            },
                        ),
                    )
                })
                .into_any_element()
        };
        tools = tools.child(switch);
        // The clock: pressed while it will continue by itself (Orca's auto-continue toggle).
        if let Some(reset_at) = scheduled {
            let time = rate_limit::reset_clock(reset_at).unwrap_or_default();
            let label = ctext::LIMIT_CANCEL_AT.format(&[("time", &time)]);
            tools = tools.child(
                Button::new(SharedString::from(format!(
                    "chat-auto-continue-cancel-{pid}"
                )))
                .debug_selector(|| "chat-auto-continue-cancel".into())
                .icon(gpui_kit_assets::IconName::Clock)
                .tooltip(label.clone())
                .accessibility_label(label)
                .small()
                .ghost()
                .selected(true)
                .on_click(cx.listener({
                    let key = key.clone();
                    move |this, _, _, cx| this.cancel_auto_continue(&key, cx)
                })),
            );
        } else if resumable && !ready_after_switch {
            tools = tools.child(
                Button::new(SharedString::from(format!("chat-auto-continue-arm-{pid}")))
                    .debug_selector(|| "chat-auto-continue-arm".into())
                    .icon(gpui_kit_assets::IconName::Clock)
                    .tooltip(ctext::LIMIT_TURN_ON_AUTO.get())
                    .accessibility_label(ctext::LIMIT_TURN_ON_AUTO.get())
                    .small()
                    .ghost()
                    .text_color(muted)
                    .on_click(cx.listener({
                        let key = key.clone();
                        move |this, _, _, cx| {
                            this.arm_auto_continue(&key, cx);
                        }
                    })),
            );
        }
        let copy_text = format!("{title} {status}").trim().to_owned();
        let more_shell = cx.weak_entity();
        tools = tools.child(
            Button::new(SharedString::from(format!("chat-rate-limit-more-{pid}")))
                .debug_selector(|| "chat-rate-limit-more".into())
                .icon(gpui_kit_assets::IconName::Ellipsis)
                .tooltip(ctext::MORE_OPTIONS.get())
                .accessibility_label(ctext::MORE_OPTIONS.get())
                .small()
                .ghost()
                .text_color(muted)
                .dropdown_menu(move |menu, _, _| {
                    let copy_text = copy_text.clone();
                    let more_shell = more_shell.clone();
                    menu.item(PopupMenuItem::new(ctext::LIMIT_COPY_ERROR.get()).on_click(
                        move |_, _, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                copy_text.clone(),
                            ));
                        },
                    ))
                    .item(
                        PopupMenuItem::new(ctext::LIMIT_AUTO_SETTINGS.get()).on_click(
                            move |_, window, cx| {
                                more_shell
                                    .update(cx, |this, cx| {
                                        this.open_settings(
                                            krill_app_core::settings::AdminTab::Accounts,
                                            Some(window),
                                            cx,
                                        );
                                    })
                                    .ok();
                            },
                        ),
                    )
                }),
        );
        div()
            .id(SharedString::from(format!("chat-rate-limit-banner-{pid}")))
            .debug_selector(|| "chat-rate-limit-banner".into())
            .w_full()
            .min_w_0()
            .flex_none()
            .rounded(ui::RADIUS_MD)
            .border_1()
            .border_color(palette.border)
            .bg(palette.muted.opacity(0.2))
            .min_h(gpui::px(40.))
            .py_1p5()
            .pl_2p5()
            .pr_1p5()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_x_2()
            .gap_y_1()
            .text_size(ui::TEXT_SM)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_none().child(if ready_after_switch {
                        gpui_component::Icon::new(gpui_kit_assets::IconName::Check)
                            .with_size(ui::ICON_MD)
                            .text_color(palette.success)
                    } else {
                        gpui_component::Icon::new(gpui_kit_assets::IconName::Gauge)
                            .with_size(ui::ICON_MD)
                            .text_color(palette.warning)
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_wrap()
                            .items_baseline()
                            .gap_x_1p5()
                            .child(
                                div()
                                    .debug_selector(|| "chat-rate-limit-text".into())
                                    .text_size(ui::TEXT_SM)
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(palette.foreground)
                                    .child(title),
                            )
                            .when(!status.is_empty(), |d| {
                                d.child(
                                    div()
                                        .when(scheduled.is_some(), |d| {
                                            d.debug_selector(|| {
                                                "chat-auto-continue-scheduled".into()
                                            })
                                        })
                                        .text_size(ui::TEXT_XS)
                                        .text_color(muted)
                                        .child(status),
                                )
                            }),
                    ),
            )
            .child(tools)
            .into_any_element()
    }
}

#[cfg(test)]
mod name_tests {
    use super::*;

    #[test]
    fn model_ids_read_like_the_phone() {
        for (raw, short) in [
            ("claude-opus-5-5", "opus 5.5"),
            ("claude-opus-5-6", "opus 5.6"),
            ("claude-sonnet-5-6", "sonnet 5.6"),
            ("claude-fable-5-1", "fable 5.1"),
            ("claude-sonnet-4-5-20251101", "sonnet 4.5"),
            ("claude-opus-5-5[1m]", "opus 5.5"),
            ("Claude Opus 5.5", "opus 5.5"),
            ("GPT-6.1-Sol", "GPT-6.1-Sol"),
            ("Opus", "Opus"),
        ] {
            assert_eq!(short_model_name(raw), short, "{raw}");
        }
    }

    #[test]
    fn aliases_match_the_running_model_and_unknown_effort_shows_no_bars() {
        assert!(model_is_selected(Some("claude-opus-5-5"), "opus"));
        assert!(model_is_selected(Some("opus"), "opus"));
        assert!(!model_is_selected(Some("claude-opus-5-5"), "sonnet"));

        let both_versions = vec![
            ComposerModelItem {
                id: "opus".into(),
                label: "Opus 5.6".into(),
                efforts: vec![],
                default_effort: None,
            },
            ComposerModelItem {
                id: "claude-opus-5-5".into(),
                label: "Opus 5.5".into(),
                efforts: vec![],
                default_effort: None,
            },
        ];
        let exact = has_exact_model_match(Some("claude-opus-5-5"), &both_versions);
        assert!(exact);
        assert!(!model_choice_is_selected(
            Some("claude-opus-5-5"),
            "opus",
            exact
        ));
        assert!(model_choice_is_selected(
            Some("claude-opus-5-5"),
            "claude-opus-5-5",
            exact
        ));

        let alias_only = vec![both_versions[0].clone()];
        let no_exact = has_exact_model_match(Some("claude-opus-5-6"), &alias_only);
        assert!(!no_exact);
        assert!(model_choice_is_selected(
            Some("claude-opus-5-6"),
            "opus",
            no_exact
        ));
        assert_eq!(effort_bars("high"), Some(3));
        assert_eq!(effort_bars("very_high"), Some(4));
        assert_eq!(effort_rank("very_high"), effort_rank("xhigh"));
        assert_eq!(effort_bars("unknown"), None);
    }

    #[test]
    fn effort_choices_sort_lowest_to_highest_including_live_meta() {
        let sorted = sort_effort_choices(vec![
            "max".into(),
            "high".into(),
            "low".into(),
            "xhigh".into(),
            "medium".into(),
            "custom".into(),
        ]);
        assert_eq!(
            sorted,
            vec!["low", "medium", "high", "xhigh", "max", "custom"]
        );

        let meta = ComposerMeta {
            model: Some("gpt-5.4".into()),
            current_model_id: Some("gpt-5.4".into()),
            models: vec![ComposerModelItem {
                id: "gpt-5.4".into(),
                label: "GPT-5.4".into(),
                efforts: vec!["xhigh".into(), "high".into(), "medium".into(), "low".into()],
                default_effort: Some("medium".into()),
            }],
            effort: Some("medium".into()),
            efforts: vec![],
            supported: true,
            effort_supported: true,
            ..Default::default()
        };
        let (_, resolved_efforts) = resolved_composer_choices("codex", Some(&meta));
        assert_eq!(resolved_efforts, vec!["low", "medium", "high", "xhigh"]);
    }
}

#[cfg(all(test, unix))]
mod prompt_cache_timer_tests {
    use std::time::Duration;

    use crate::shell::tests::{open, state_path};
    use gpui::{px, size};
    use krill_proto::SessionId;
    use krill_proto::agent_history::{
        ChatItem, ChatItemKind, ChatPollSnapshot, ContextUsageSnapshot,
    };

    #[gpui::test]
    fn prompt_cache_countdown_ticks_every_second_and_stops_at_expiry(
        cx: &mut gpui::TestAppContext,
    ) {
        const SESSION: SessionId = SessionId(894);
        let t0_secs = 1_760_000_000_u64;
        let t0_ms = t0_secs * 1_000;
        let (shell, cx) = open(cx, state_path("prompt-cache-live-tick"));
        let key = super::super::local_key(SESSION);

        cx.update(|_, cx| {
            krill_app_core::settings::edit(cx, |s| {
                s.prompt_cache_timer_enabled = true;
                s.prompt_cache_ttl_ms = 2_000;
            });
        });
        shell.update(cx, |s, cx| {
            s.sidebar_collapsed = true;
            s.panel_collapsed = true;
            s.chat.now_override = Some(t0_secs);
            let pane = s.layout.focused().unwrap();
            s.layout.set_session(pane, SESSION);
            s.layout.set_chat_view(pane, true);
            s.apply_chat_poll(
                SESSION,
                ChatPollSnapshot {
                    agent: "claude".into(),
                    bound: true,
                    items: vec![
                        ChatItem {
                            kind: ChatItemKind::User,
                            text: "hello".into(),
                            ..Default::default()
                        },
                        ChatItem {
                            kind: ChatItemKind::Assistant,
                            text: "world".into(),
                            ..Default::default()
                        },
                    ],
                    context_usage: Some(ContextUsageSnapshot {
                        input_tokens: 1_000,
                        context_window_tokens: 100_000,
                        captured_at_ms: t0_ms,
                        ..Default::default()
                    }),
                    session_id: "cache-tick".into(),
                    transcript_path: "/fake/cache-tick.jsonl".into(),
                    ..Default::default()
                },
            );
            cx.notify();
        });
        cx.simulate_resize(size(px(800.), px(700.)));
        cx.run_until_parked();

        // Pill is visible and 1s countdown timer is running.
        assert!(cx.debug_bounds("chat-composer-cache-timer").is_some());
        assert!(shell.read_with(cx, |s, _| s.chat.prompt_cache_timers.contains_key(&key)));

        // Advance 1s -> still within 2s TTL, timer stays active and pill stays visible.
        shell.update(cx, |s, _| {
            s.chat.now_override = Some(t0_secs + 1);
        });
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert!(cx.debug_bounds("chat-composer-cache-timer").is_some());
        assert!(shell.read_with(cx, |s, _| s.chat.prompt_cache_timers.contains_key(&key)));

        // Advance past 2s TTL -> next 1s tick re-renders, hides the pill, and stops the timer.
        shell.update(cx, |s, _| {
            s.chat.now_override = Some(t0_secs + 2);
        });
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("chat-composer-cache-timer").is_none(),
            "expired prompt cache pill must disappear cleanly on its own 1s tick"
        );
        assert!(
            !shell.read_with(cx, |s, _| s.chat.prompt_cache_timers.contains_key(&key)),
            "prompt cache timer task must stop automatically once expired"
        );
    }
}
