// Accordion dashboard layout adapted from Orca's AI accounts settings screen
// (Copyright (c) 2026 Lovecast Inc., MIT License).
//! Orca-style accordion summary rows, semantic usage mini-gauges, and search matching
//! for Krill's supported AI providers (`Codex`, `Claude`, `Antigravity`, `OpenCode`).

use gpui::{
    AnyElement, ElementId, FontWeight, InteractiveElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{Disableable as _, Icon, IconName, Sizable as _};
use krill_proto::usage::{
    AccountInfo, AccountsSnapshot, AntigravityStoredUsage, ConnectionStatus, ProviderKind,
    UsageMeter, Window,
};

use super::{UsageTone, text, usage_color, usage_tone};

const SUMMARY_BAR_W: f32 = 64.;
const MAX_SUMMARY_GAUGES: usize = 2;

/// One compact horizontal progress bar rendered inside a collapsed provider summary row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SummaryGauge {
    pub key: String,
    pub label: String,
    pub percent: Option<u8>,
    pub text: String,
}

fn format_summary_window_gauge(key: String, label: String, win: &Window, now: i64) -> SummaryGauge {
    let display = crate::accounts::display::window(Some(win), now);
    let text = match display.percent {
        Some(pct) => text::ACCOUNTS_USAGE_PERCENT_USED.format(&[("pct", &pct.to_string())]),
        None => display.text,
    };
    SummaryGauge {
        key,
        label,
        percent: display.percent,
        text,
    }
}

fn short_window_label(raw: &str) -> String {
    let normalized = crate::accounts::display::normalize_window_label(raw);
    match normalized.as_ref() {
        "5h" | "five_hour" => text::ACCOUNTS_WINDOW_5H_SHORT.get().to_owned(),
        "7d" | "seven_day" => text::ACCOUNTS_WINDOW_WEEKLY_SHORT.get().to_owned(),
        "30d" => text::WINDOW_MONTHLY.get().to_owned(),
        other => {
            if let Some(group) = other.strip_suffix(" · 7d") {
                format!("{group} {}", text::ACCOUNTS_WINDOW_WEEKLY_SHORT.get())
            } else if let Some(group) = other.strip_suffix(" · 5h") {
                format!("{group} {}", text::ACCOUNTS_WINDOW_5H_SHORT.get())
            } else {
                other.to_owned()
            }
        }
    }
}

fn meter_priority(meter: &UsageMeter) -> u8 {
    let normalized = crate::accounts::display::normalize_window_label(&meter.label);
    match (meter.key.as_str(), normalized.as_ref()) {
        ("seven_day", _) | (_, "7d") => 0,
        ("five_hour", _) | (_, "5h") => 1,
        (_, "30d") => 2,
        _ => 3,
    }
}

/// Extracts up to two key usage windows (preferring weekly and 5h) for Claude/Codex/OpenCode.
pub(super) fn summary_gauges_for_account(
    snap: &AccountsSnapshot,
    acc: &AccountInfo,
    now_secs: u64,
) -> Vec<SummaryGauge> {
    let now = i64::try_from(now_secs).unwrap_or(i64::MAX);
    if let Some(meters) = snap.meters_for(&acc.id) {
        let mut windows: Vec<&UsageMeter> = meters
            .meters
            .iter()
            .filter(|m| {
                m.window.is_some() && crate::accounts::display::meter_value(m, now_secs).is_none()
            })
            .collect();
        windows.sort_by_key(|m| meter_priority(m));
        let gauges: Vec<SummaryGauge> = windows
            .into_iter()
            .take(MAX_SUMMARY_GAUGES)
            .filter_map(|m| {
                let win = m.window.as_ref()?;
                let label = short_window_label(&m.label);
                Some(format_summary_window_gauge(m.key.clone(), label, win, now))
            })
            .collect();
        if !gauges.is_empty() {
            return gauges;
        }
    }

    let mut gauges = Vec::with_capacity(MAX_SUMMARY_GAUGES);
    if let Some(win) = acc.usage.seven_day.as_ref() {
        gauges.push(format_summary_window_gauge(
            "7d".to_owned(),
            text::ACCOUNTS_WINDOW_WEEKLY_SHORT.get().to_owned(),
            win,
            now,
        ));
    }
    if let Some(win) = acc.usage.five_hour.as_ref() {
        gauges.push(format_summary_window_gauge(
            "5h".to_owned(),
            text::ACCOUNTS_WINDOW_5H_SHORT.get().to_owned(),
            win,
            now,
        ));
    }
    gauges
}

/// Extracts up to two key model-group usage windows (e.g. `Gemini 5h`, `Gemini 주간`)
/// for Antigravity from `AntigravityStoredUsage` or a fallback snapshot account.
pub(super) fn summary_gauges_for_antigravity(
    stored: Option<&AntigravityStoredUsage>,
    fallback_snap: Option<&AccountsSnapshot>,
    fallback_acc: Option<&AccountInfo>,
    now_secs: u64,
) -> Vec<SummaryGauge> {
    let now = i64::try_from(now_secs).unwrap_or(i64::MAX);
    if let Some(usage) = stored {
        let mut windows: Vec<&UsageMeter> = usage
            .meters
            .iter()
            .filter(|m| {
                m.window.is_some() && crate::accounts::display::meter_value(m, now_secs).is_none()
            })
            .collect();
        windows.sort_by_key(|m| {
            let is_gemini = m.label.to_ascii_lowercase().contains("gemini");
            let normalized = crate::accounts::display::normalize_window_label(&m.label);
            let win_order: u8 = if m.key == "five_hour"
                || normalized == "5h"
                || normalized.ends_with(" · 5h")
            {
                0
            } else if m.key == "seven_day" || normalized == "7d" || normalized.ends_with(" · 7d") {
                1
            } else {
                2
            };
            (!is_gemini, win_order)
        });
        let gauges: Vec<SummaryGauge> = windows
            .into_iter()
            .take(MAX_SUMMARY_GAUGES)
            .filter_map(|m| {
                let win = m.window.as_ref()?;
                let label = short_window_label(&m.label);
                Some(format_summary_window_gauge(m.key.clone(), label, win, now))
            })
            .collect();
        if !gauges.is_empty() {
            return gauges;
        }

        let mut fallback = Vec::with_capacity(MAX_SUMMARY_GAUGES);
        if let Some(win) = usage.usage.five_hour.as_ref() {
            fallback.push(format_summary_window_gauge(
                "5h".to_owned(),
                format!("Gemini {}", text::ACCOUNTS_WINDOW_5H_SHORT.get()),
                win,
                now,
            ));
        }
        if let Some(win) = usage.usage.seven_day.as_ref() {
            fallback.push(format_summary_window_gauge(
                "7d".to_owned(),
                format!("Gemini {}", text::ACCOUNTS_WINDOW_WEEKLY_SHORT.get()),
                win,
                now,
            ));
        }
        if !fallback.is_empty() {
            return fallback;
        }
    }

    if let (Some(snap), Some(acc)) = (fallback_snap, fallback_acc) {
        return summary_gauges_for_account(snap, acc, now_secs);
    }
    Vec::new()
}

pub(super) fn provider_matches_query(provider: ProviderKind, title: &str, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    title.to_lowercase().contains(query)
        || provider.as_str().to_lowercase().contains(query)
        || provider.display_name().to_lowercase().contains(query)
}

pub(super) fn account_matches_query(acc: &AccountInfo, heading: &str, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    acc.label.to_lowercase().contains(query)
        || heading.to_lowercase().contains(query)
        || acc
            .email
            .as_deref()
            .is_some_and(|email| email.to_lowercase().contains(query))
        || (acc.host_default && text::SYSTEM_DEFAULT.get().to_lowercase().contains(query))
}

pub(super) fn antigravity_account_matches_query(
    email: Option<&str>,
    fallback_label: &str,
    query: &str,
) -> bool {
    if query.is_empty() {
        return true;
    }
    email.is_some_and(|e| e.to_lowercase().contains(query))
        || fallback_label.to_lowercase().contains(query)
}

/// Renders 1–2 compact horizontal mini progress bars with semantic coloring
/// (`success` normal, `warning` >= 80%, `destructive` >= 90%).
pub(super) fn render_summary_gauges(
    provider_slug: &str,
    gauges: &[SummaryGauge],
    p: &crate::ui::Palette,
) -> gpui::Stateful<gpui::Div> {
    let container_id = format!("admin-provider-summary-usage-{provider_slug}");
    let container_debug = container_id.clone();
    let mut col = div()
        .id(SharedString::from(container_id))
        .debug_selector(move || container_debug.clone())
        .flex_none()
        .max_w_full()
        .flex()
        .flex_col()
        .items_end()
        .gap_0p5();

    for gauge in gauges.iter().take(MAX_SUMMARY_GAUGES) {
        let pct = gauge.percent.unwrap_or(0).min(100);
        let fill_w = (f32::from(pct) / 100.0) * SUMMARY_BAR_W;
        let bar_color = usage_color(pct, p.success, p);
        let value_color = match gauge.percent.map(usage_tone) {
            Some(UsageTone::Critical) => p.destructive,
            Some(UsageTone::Warn) => p.warning,
            Some(UsageTone::Normal) => p.foreground,
            None => p.muted_foreground,
        };
        let row_id = format!("admin-provider-summary-gauge-{provider_slug}-{}", gauge.key);
        let row_debug = row_id.clone();
        col = col.child(
            div()
                .id(SharedString::from(row_id))
                .debug_selector(move || row_debug.clone())
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_size(crate::ui::TEXT_2XS)
                        .text_color(p.muted_foreground)
                        .child(gauge.label.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .w(px(SUMMARY_BAR_W))
                        .h(px(4.))
                        .rounded_full()
                        .bg(p.muted)
                        .overflow_hidden()
                        .child(div().h_full().w(px(fill_w)).rounded_full().bg(bar_color)),
                )
                .child(
                    div()
                        .flex_none()
                        .min_w(px(54.))
                        .flex()
                        .justify_end()
                        .whitespace_nowrap()
                        .font_family(crate::ui::FONT_MONO)
                        .text_size(crate::ui::TEXT_2XS)
                        .text_color(value_color)
                        .child(gauge.text.clone()),
                ),
        );
    }

    col
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "accordion summary row display/control state flags"
)]
pub(super) struct ProviderSummaryRow<'a> {
    pub provider: ProviderKind,
    pub title: &'static str,
    pub subtitle: &'static str,
    pub account_count: usize,
    pub status_tone: crate::ui::BadgeTone,
    pub status_label: &'static str,
    pub active_label: String,
    pub active_muted: bool,
    pub gauges: &'a [SummaryGauge],
    pub expanded: bool,
    pub show_in_bar: bool,
    pub add_disabled: bool,
    pub add_loading: bool,
    pub extra_action: Option<AnyElement>,
}

/// Renders one collapsed-style dashboard summary row for an AI provider inside the unified
/// accordion group card.
pub(super) fn render_provider_summary_row(
    row: ProviderSummaryRow<'_>,
    p: &crate::ui::Palette,
    on_toggle_expand: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
    on_add_account: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
    on_toggle_status_bar: impl Fn(bool, &mut gpui::Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let slug = row.provider.as_str();
    let sub_id = format!("admin-accounts-subheader-{slug}");
    let sub_debug = sub_id.clone();
    let title_id = format!("admin-provider-title-{slug}");
    let title_tip_id = title_id.clone();
    let status_id = format!("admin-provider-status-{slug}");
    let status_debug = status_id.clone();
    let count_id = format!("admin-provider-count-{slug}");
    let count_debug = count_id.clone();
    let active_id = format!("admin-accounts-active-{slug}");
    let active_debug = active_id.clone();
    let add_id = format!("admin-add-account-{slug}");
    let add_debug = add_id.clone();
    let status_bar_id = format!("admin-provider-status-bar-{slug}");
    let toggle_id = format!("admin-provider-toggle-{slug}");
    let toggle_debug = toggle_id.clone();
    let subtitle = row.subtitle;
    let status_bar_aria = format!(
        "{} · {}",
        row.title,
        text::PROVIDER_SHOW_IN_STATUS_BAR.get()
    );
    let expand_tip = if row.expanded {
        text::ACCOUNTS_COLLAPSE_PROVIDER.format(&[("provider", row.title)])
    } else {
        text::ACCOUNTS_EXPAND_PROVIDER.format(&[("provider", row.title)])
    };
    let on_toggle_chevron = std::rc::Rc::new(on_toggle_expand);
    let on_toggle_row = std::rc::Rc::clone(&on_toggle_chevron);

    let mut identity = div()
        .id(SharedString::from(title_id))
        .tooltip(move |window, cx| {
            crate::ui::tooltip_view(title_tip_id.clone(), subtitle, window, cx)
        })
        .min_w_0()
        .max_w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x_2()
        .gap_y_1()
        .child(crate::ui::icons::provider_icon(
            row.provider,
            crate::ui::ICON_MD,
            p.foreground,
        ))
        .child(
            div()
                .flex_none()
                .whitespace_nowrap()
                .text_size(crate::ui::TEXT_SM)
                .font_weight(FontWeight::SEMIBOLD)
                .child(row.title),
        );

    if row.account_count >= 1 {
        let count_str = row.account_count.to_string();
        identity = identity.child(
            div()
                .id(SharedString::from(count_id))
                .debug_selector(move || count_debug.clone())
                .aria_label(text::ACCOUNTS_COUNT_ARIA.format(&[("n", &count_str)]))
                .flex_none()
                .flex()
                .items_center()
                .gap_1()
                .text_size(crate::ui::TEXT_XS)
                .text_color(p.muted_foreground)
                .child(Icon::new(gpui_kit_assets::IconName::Users).xsmall())
                .child(count_str),
        );
    }

    identity = identity.child(
        crate::ui::badge(p, row.status_tone, row.status_label)
            .id(SharedString::from(status_id))
            .debug_selector(move || status_debug.clone()),
    );

    let mut actions = div()
        .flex_none()
        .max_w_full()
        .ml_auto()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_end()
        .gap_1p5()
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation());

    if let Some(extra) = row.extra_action {
        actions = actions.child(extra);
    }

    let add_tip = format!("{} · {}", row.title, text::ACCOUNTS_ADD.get());
    let status_bar_tip = status_bar_aria.clone();
    let status_bar_tip_id = format!("admin-provider-status-bar-tip-{slug}");
    actions = actions
        .child(
            Button::new(ElementId::Name(add_id.clone().into()))
                .xsmall()
                .ghost()
                .icon(IconName::Plus)
                .loading(row.add_loading)
                .disabled(row.add_disabled)
                .tooltip(add_tip.clone())
                .accessibility_label(add_tip)
                .debug_selector(move || add_debug.clone())
                .on_click(on_add_account),
        )
        .child(
            div()
                .id(SharedString::from(format!("{status_bar_id}-wrap")))
                .flex_none()
                .flex()
                .items_center()
                .tooltip(move |window, cx| {
                    crate::ui::tooltip_view(
                        status_bar_tip_id.clone(),
                        status_bar_tip.clone(),
                        window,
                        cx,
                    )
                })
                .child(
                    crate::ui::switch_compact(
                        p,
                        status_bar_id,
                        row.show_in_bar,
                        false,
                        on_toggle_status_bar,
                    )
                    .aria_label(status_bar_aria),
                ),
        )
        .child(
            Button::new(ElementId::Name(toggle_id.clone().into()))
                .xsmall()
                .ghost()
                .icon(if row.expanded {
                    IconName::ChevronUp
                } else {
                    IconName::ChevronDown
                })
                .tooltip(expand_tip.clone())
                .accessibility_label(expand_tip)
                .debug_selector(move || toggle_debug.clone())
                .on_click(move |ev, window, cx| {
                    on_toggle_chevron(ev, window, cx);
                }),
        );

    div()
        .id(SharedString::from(sub_id))
        .debug_selector(move || sub_debug.clone())
        .w_full()
        .min_w_0()
        .px_3()
        .py_2p5()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_x_3()
        .gap_y_2()
        .cursor_pointer()
        .hover(|s| s.bg(p.accent.opacity(0.45)))
        .when(row.expanded, |d| d.bg(p.accent.opacity(0.25)))
        .on_click(move |ev, window, cx| {
            on_toggle_row(ev, window, cx);
        })
        .child(
            div()
                .flex_grow_1()
                .flex_shrink_1()
                .flex_basis(px(220.))
                .min_w_0()
                .max_w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_x_3()
                .gap_y_1p5()
                .child(identity)
                .child(
                    div()
                        .id(SharedString::from(active_id))
                        .debug_selector(move || active_debug.clone())
                        .flex_grow_1()
                        .flex_shrink_1()
                        .flex_basis(px(64.))
                        .min_w_0()
                        .truncate()
                        .text_size(crate::ui::TEXT_XS)
                        .font_weight(if row.active_muted {
                            FontWeight::NORMAL
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if row.active_muted {
                            p.muted_foreground
                        } else {
                            p.foreground
                        })
                        .child(row.active_label),
                )
                .when(!row.gauges.is_empty(), |d| {
                    d.child(render_summary_gauges(slug, row.gauges, p))
                }),
        )
        .child(actions)
}

/// Computes the summary status badge `(tone, label)` for an installed provider,
/// upgrading `Connected` to a warning badge if its active account is rate-limited.
pub(super) fn summary_status_badge(
    installed: bool,
    conn: Option<ConnectionStatus>,
    active_rate_limited: bool,
) -> (crate::ui::BadgeTone, &'static str) {
    if !installed {
        return (
            crate::ui::BadgeTone::Muted,
            text::CONNECTION_NOT_INSTALLED.get(),
        );
    }
    if active_rate_limited && conn != Some(ConnectionStatus::NeedsLogin) {
        return (
            crate::ui::BadgeTone::Warning,
            text::ACCOUNT_STATUS_LIMITED.get(),
        );
    }
    super::provider_connection_badge(conn)
}

/// Renders the bottom collapsible row (`더 많은 공급자 (n) ∨`) inside the unified card.
pub(super) fn render_not_installed_fold_row(
    count: usize,
    open: bool,
    p: &crate::ui::Palette,
    on_click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id("admin-accounts-not-installed")
        .debug_selector(|| "admin-accounts-not-installed".into())
        .w_full()
        .min_w_0()
        .px_3()
        .py_2p5()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .cursor_pointer()
        .hover(|s| s.bg(p.accent.opacity(0.45)))
        .text_size(crate::ui::TEXT_XS)
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.muted_foreground)
        .on_click(on_click)
        .child(text::ACCOUNTS_MORE_PROVIDERS.format(&[("n", &count.to_string())]))
        .child(
            Icon::new(if open {
                IconName::ChevronUp
            } else {
                IconName::ChevronDown
            })
            .xsmall(),
        )
}
