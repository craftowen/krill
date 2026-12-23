//! Settings -> Plugins tab (`AdminTab::Plugins`):
//! master switch, local/Git install + inspect, theme-immune consent review card,
//! installed plugins list with per-plugin isolation & rollback, and audit logs.

use gpui::{Context, Entity, FontWeight, SharedString, Window, div, prelude::*};
use gpui_component::input::{Input, InputState};
use gpui_component::{ActiveTheme as _, Disableable as _};
use krill_proto::plugins::consent::{PluginConsentState, PluginTrustLevel};
use krill_proto::plugins::manifest::ExecutionProfile;
use krill_proto::plugins::rpc::{
    PluginInstallPreview, PluginInstallSource, PluginRecord, PluginRpcRequest,
};

use super::{SettingsView, layout, text};
use crate::plugins::{self, PluginState};

#[derive(Default)]
pub(super) struct Panel {
    source_input: Option<Entity<InputState>>,
    ref_input: Option<Entity<InputState>>,
    logs_open: bool,
}

impl Panel {
    fn source_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) -> Entity<InputState> {
        if let Some(existing) = &self.source_input {
            return existing.clone();
        }
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(text::PLUGINS_SOURCE_PLACEHOLDER.get())
        });
        self.source_input = Some(input.clone());
        input
    }

    fn ref_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) -> Entity<InputState> {
        if let Some(existing) = &self.ref_input {
            return existing.clone();
        }
        let input = cx
            .new(|cx| InputState::new(window, cx).placeholder(text::PLUGINS_REF_PLACEHOLDER.get()));
        self.ref_input = Some(input.clone());
        input
    }
}

fn parse_install_source(raw_source: &str, raw_ref: &str) -> Option<PluginInstallSource> {
    let source = raw_source.trim();
    if source.is_empty() {
        return None;
    }
    let ref_name = {
        let r = raw_ref.trim();
        (!r.is_empty()).then(|| r.to_owned())
    };
    let is_git = source.starts_with("https://")
        || source.starts_with("ssh://")
        || source.starts_with("git@")
        || source.starts_with("http://")
        || source.starts_with("file://");
    if is_git {
        Some(PluginInstallSource::Git {
            url: source.to_owned(),
            ref_name,
            subpath: None,
        })
    } else {
        Some(PluginInstallSource::LocalFolder {
            path: source.to_owned(),
        })
    }
}

fn trust_label(trust: PluginTrustLevel) -> &'static str {
    match trust {
        PluginTrustLevel::Local => text::PLUGINS_TRUST_LOCAL.get(),
        PluginTrustLevel::Dev => text::PLUGINS_TRUST_DEV.get(),
        PluginTrustLevel::UnverifiedGit => text::PLUGINS_TRUST_GIT.get(),
        PluginTrustLevel::Official => text::PLUGINS_TRUST_OFFICIAL.get(),
    }
}

fn tier_label(exec: ExecutionProfile) -> &'static str {
    match exec {
        ExecutionProfile::Data => text::PLUGINS_TIER_DATA.get(),
        ExecutionProfile::Declarative => text::PLUGINS_TIER_DECL.get(),
    }
}

fn pill(
    bg: gpui::Hsla,
    fg: gpui::Hsla,
    border: gpui::Hsla,
    label: impl Into<SharedString>,
) -> gpui::Div {
    div()
        .px_2()
        .py_0p5()
        .rounded(crate::ui::RADIUS_XS)
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(crate::ui::TEXT_XS)
        .text_color(fg)
        .child(label.into())
}

impl SettingsView {
    pub(super) fn plugins_enter(cx: &mut Context<Self>) {
        plugins::refresh_async(cx);
    }

    pub(super) fn render_plugins_tab(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        plugins::ensure_global(cx);
        let p = crate::ui::palette(cx);
        // Theme-immune built-in palette for security/consent review surface.
        let safe_p = if cx.theme().mode.is_dark() {
            &crate::ui::DARK
        } else {
            &crate::ui::LIGHT
        };

        let source_input = self.plugins_panel.source_input(window, cx);
        let ref_input = self.plugins_panel.ref_input(window, cx);
        let logs_open = self.plugins_panel.logs_open;

        let state = cx.global::<PluginState>();
        let snap = state.snapshot.clone();
        let busy = state.busy;
        let last_error = state.last_error.clone();
        let pending_preview = state.pending_preview.clone();
        let logs = state.logs.clone();

        let source_for_inspect = source_input.clone();
        let ref_for_inspect = ref_input.clone();

        // 1. Master switch + reload + logs controls
        let master_row = crate::ui::group_row()
            .child(self.search_focus.label(
                p,
                text::PLUGINS_MASTER_TITLE.get(),
                Some(text::PLUGINS_MASTER_DESC.get()),
            ))
            .child(
                layout::controls()
                    .child(
                        layout::secondary("plugins-reload-btn", text::PLUGINS_RELOAD_BTN.get())
                            .disabled(busy)
                            .debug_selector(|| "plugins-reload-btn".into())
                            .on_click(|_, _, cx| {
                                plugins::run_rpc_async(PluginRpcRequest::Reload, None, cx);
                            }),
                    )
                    .child(
                        layout::ghost("plugins-logs-toggle-btn", text::PLUGINS_LOGS_TITLE.get())
                            .debug_selector(|| "plugins-logs-toggle-btn".into())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.plugins_panel.logs_open = !this.plugins_panel.logs_open;
                                if this.plugins_panel.logs_open {
                                    plugins::run_rpc_async(
                                        PluginRpcRequest::GetLogs {
                                            plugin_key: None,
                                            limit: 50,
                                        },
                                        None,
                                        cx,
                                    );
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        layout::switch(
                            p,
                            "plugins-master-switch",
                            snap.system_enabled,
                            busy,
                            |enabled, _, cx| {
                                plugins::run_rpc_async(
                                    PluginRpcRequest::SetSystemEnabled { enabled },
                                    None,
                                    cx,
                                );
                            },
                        )
                        .aria_label(text::PLUGINS_MASTER_TITLE.get()),
                    ),
            );

        // 2. Install form (Local Folder or Git URL + optional ref)
        let install_row = div()
            .w_full()
            .min_w_0()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .child(layout::label(
                p,
                text::PLUGINS_INSTALL_TITLE.get(),
                Some(text::PLUGINS_INSTALL_DESC.get()),
            ))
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
                            .flex_1()
                            .min_w(gpui::px(220.))
                            .child(Input::new(&source_input)),
                    )
                    .child(div().w(gpui::px(180.)).child(Input::new(&ref_input)))
                    .child(
                        layout::primary("plugins-inspect-btn", text::PLUGINS_INSPECT_BTN.get())
                            .disabled(busy)
                            .debug_selector(|| "plugins-inspect-btn".into())
                            .on_click(move |_, _, cx| {
                                let raw_src = source_for_inspect.read(cx).value().to_string();
                                let raw_ref = ref_for_inspect.read(cx).value().to_string();
                                if let Some(source) = parse_install_source(&raw_src, &raw_ref) {
                                    plugins::run_rpc_async(
                                        PluginRpcRequest::InspectSource {
                                            source: source.clone(),
                                        },
                                        Some(source),
                                        cx,
                                    );
                                }
                            }),
                    ),
            );

        let mut root = div().w_full().min_w_0().flex().flex_col().gap_3().child(
            crate::ui::group(
                p,
                [
                    master_row.into_any_element(),
                    install_row.into_any_element(),
                ],
            )
            .debug_selector(|| "plugins-controls-group".into()),
        );

        // 3. Error banner if last RPC failed
        if let Some(err) = last_error {
            root = root.child(
                div()
                    .id("plugins-error-banner")
                    .debug_selector(|| "plugins-error-banner".into())
                    .w_full()
                    .p_3()
                    .rounded(crate::ui::RADIUS_MD)
                    .bg(safe_p.destructive.opacity(0.12))
                    .border_1()
                    .border_color(safe_p.destructive.opacity(0.4))
                    .text_size(crate::ui::TEXT_SM)
                    .text_color(safe_p.destructive)
                    .child(err),
            );
        }

        // 4. Theme-immune consent review surface when inspecting a candidate plugin
        if let Some((source, preview)) = pending_preview {
            root = root.child(render_consent_card(safe_p, source, &preview, busy));
        }

        // 5. Keybinding conflict banner (if any active cross-plugin chords collided)
        if !snap.keybinding_conflicts.is_empty() {
            let count = snap.keybinding_conflicts.len().to_string();
            let detail = snap
                .keybinding_conflicts
                .iter()
                .map(|c| format!("{} ({})", c.chord, c.plugin_keys.join(", ")))
                .collect::<Vec<_>>()
                .join(" / ");
            root = root.child(
                div()
                    .id("plugins-conflicts-banner")
                    .debug_selector(|| "plugins-conflicts-banner".into())
                    .w_full()
                    .p_3()
                    .rounded(crate::ui::RADIUS_MD)
                    .bg(p.warning.opacity(0.12))
                    .border_1()
                    .border_color(p.warning.opacity(0.4))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(crate::ui::TEXT_SM)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.warning)
                            .child(text::PLUGINS_CONFLICTS_TITLE.format(&[("count", &count)])),
                    )
                    .child(
                        div()
                            .font_family(crate::ui::FONT_MONO)
                            .text_size(crate::ui::TEXT_XS)
                            .text_color(p.foreground)
                            .child(detail),
                    ),
            );
        }

        // 6. Installed plugins list
        let installed_heading =
            text::PLUGINS_INSTALLED_TITLE.format(&[("count", &snap.plugins.len().to_string())]);
        let mut installed_section = div().w_full().min_w_0().flex().flex_col().gap_2().child(
            div()
                .id("plugins-installed-heading")
                .debug_selector(|| "plugins-installed-heading".into())
                .text_size(crate::ui::TEXT_XS)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.muted_foreground)
                .child(installed_heading),
        );

        if snap.plugins.is_empty() {
            installed_section = installed_section.child(
                layout::card(p)
                    .p_4()
                    .text_size(crate::ui::TEXT_SM)
                    .text_color(p.muted_foreground)
                    .child(text::PLUGINS_EMPTY.get()),
            );
        } else {
            let rows: Vec<gpui::AnyElement> = snap
                .plugins
                .iter()
                .enumerate()
                .map(|(i, rec)| render_plugin_row(p, rec, snap.system_enabled, busy, i))
                .collect();
            installed_section = installed_section.child(
                crate::ui::group(p, rows).debug_selector(|| "plugins-installed-list".into()),
            );
        }
        root = root.child(installed_section);

        // 7. Optional audit/error logs viewer
        if logs_open {
            let mut log_box = layout::card(p)
                .id("plugins-audit-logs")
                .debug_selector(|| "plugins-audit-logs".into())
                .p_3()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(crate::ui::TEXT_SM)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.foreground)
                        .child(text::PLUGINS_LOGS_TITLE.get()),
                );
            for entry in logs.iter().rev().take(25) {
                log_box = log_box.child(
                    div()
                        .font_family(crate::ui::FONT_MONO)
                        .text_size(crate::ui::TEXT_XS)
                        .text_color(p.muted_foreground)
                        .child(format!(
                            "[{}] {} {} - {}",
                            entry.level, entry.plugin_key, entry.event, entry.detail
                        )),
                );
            }
            root = root.child(log_box);
        }

        root
    }
}

fn render_consent_card(
    safe_p: &'static crate::ui::Palette,
    source: PluginInstallSource,
    preview: &PluginInstallPreview,
    busy: bool,
) -> gpui::Stateful<gpui::Div> {
    let is_decl = preview.execution == ExecutionProfile::Declarative;
    let short_hash = preview
        .content_hash
        .get(..16)
        .unwrap_or(&preview.content_hash)
        .to_owned();
    let short_fp = preview
        .consent_fingerprint
        .get(..16)
        .unwrap_or(&preview.consent_fingerprint)
        .to_owned();
    let identity = format!("{} ({}) v{}", preview.name, preview.key, preview.version);
    let meta_line = format!(
        "{} / {} B / #{} / {}",
        preview.file_count, preview.total_bytes, short_hash, short_fp
    );
    let counts = format_summary(&preview.summary);
    let install_label = if is_decl || preview.needs_consent {
        text::PLUGINS_INSTALL_APPROVE_BTN.get()
    } else {
        text::PLUGINS_INSTALL_DATA_BTN.get()
    };

    div()
        .id("plugins-consent-surface")
        .debug_selector(|| "plugins-consent-surface".into())
        .w_full()
        .p_4()
        .rounded(crate::ui::RADIUS_MD)
        .bg(safe_p.card)
        .border_2()
        .border_color(if is_decl {
            safe_p.warning
        } else {
            safe_p.primary
        })
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .text_size(crate::ui::TEXT_MD)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(safe_p.foreground)
                        .child(text::PLUGINS_CONSENT_TITLE.get()),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(pill(
                            safe_p.secondary,
                            safe_p.foreground,
                            safe_p.border,
                            tier_label(preview.execution),
                        ))
                        .child(pill(
                            safe_p.secondary,
                            safe_p.foreground,
                            safe_p.border,
                            trust_label(preview.trust),
                        )),
                ),
        )
        .child(
            div()
                .text_size(crate::ui::TEXT_SM)
                .font_weight(FontWeight::MEDIUM)
                .text_color(safe_p.foreground)
                .child(identity),
        )
        .child(
            div()
                .text_size(crate::ui::TEXT_SM)
                .text_color(if is_decl {
                    safe_p.warning
                } else {
                    safe_p.muted_foreground
                })
                .child(if is_decl {
                    text::PLUGINS_CONSENT_DECL_WARN.get()
                } else {
                    text::PLUGINS_CONSENT_DATA_INFO.get()
                }),
        )
        .child(
            div()
                .font_family(crate::ui::FONT_MONO)
                .text_size(crate::ui::TEXT_XS)
                .text_color(safe_p.muted_foreground)
                .child(meta_line),
        )
        .when(!counts.is_empty(), |d| {
            d.child(
                div()
                    .text_size(crate::ui::TEXT_XS)
                    .text_color(safe_p.foreground)
                    .child(counts),
            )
        })
        .when(!preview.warnings.is_empty(), |d| {
            d.child(
                div()
                    .text_size(crate::ui::TEXT_XS)
                    .text_color(safe_p.warning)
                    .child(preview.warnings.join(" | ")),
            )
        })
        .child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap_2()
                .pt_1()
                .child(
                    layout::ghost("plugins-consent-cancel", text::PLUGINS_CANCEL_BTN.get())
                        .debug_selector(|| "plugins-consent-cancel".into())
                        .on_click(|_, _, cx| {
                            plugins::ensure_global(cx);
                            cx.global_mut::<PluginState>().pending_preview = None;
                            cx.refresh_windows();
                        }),
                )
                .child(
                    layout::primary("plugins-consent-approve", install_label)
                        .disabled(busy)
                        .debug_selector(|| "plugins-consent-approve".into())
                        .on_click(move |_, _, cx| {
                            plugins::run_rpc_async(
                                PluginRpcRequest::Install {
                                    source: source.clone(),
                                    approve: true,
                                },
                                None,
                                cx,
                            );
                        }),
                ),
        )
}

fn render_plugin_row(
    p: &crate::ui::Palette,
    rec: &PluginRecord,
    system_enabled: bool,
    busy: bool,
    idx: usize,
) -> gpui::AnyElement {
    let key = rec.key.clone();
    let fp = rec.consent_fingerprint.clone();
    let needs_approval = rec.consent_state == PluginConsentState::Pending;
    let status_text = if rec.load_error.is_some() {
        text::PLUGINS_STATUS_ERROR.get()
    } else if !rec.enabled {
        if needs_approval {
            text::PLUGINS_STATUS_PENDING.get()
        } else {
            text::PLUGINS_STATUS_DISABLED.get()
        }
    } else if !system_enabled {
        text::PLUGINS_STATUS_DISABLED.get()
    } else {
        text::PLUGINS_STATUS_ACTIVE.get()
    };
    let status_color = if rec.load_error.is_some() {
        p.destructive
    } else if !rec.enabled || !system_enabled {
        if needs_approval {
            p.warning
        } else {
            p.muted_foreground
        }
    } else {
        p.primary
    };
    let key_version = format!("{} v{}", rec.key, rec.version);
    let summary = format_summary(&rec.summary);

    let key_toggle = key.clone();
    let key_rollback = key.clone();
    let key_remove = key.clone();

    div()
        .id(("plugin-row", idx))
        .debug_selector(move || format!("plugin-row-{idx}"))
        .w_full()
        .min_w_0()
        .p_3()
        .flex()
        .flex_col()
        .gap_1p5()
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .text_size(crate::ui::TEXT_SM)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.foreground)
                                .child(rec.name.clone()),
                        )
                        .child(
                            div()
                                .font_family(crate::ui::FONT_MONO)
                                .text_size(crate::ui::TEXT_XS)
                                .text_color(p.muted_foreground)
                                .child(key_version),
                        )
                        .child(pill(
                            p.secondary,
                            p.foreground,
                            p.border,
                            tier_label(rec.execution),
                        ))
                        .child(pill(
                            p.secondary,
                            p.muted_foreground,
                            p.border,
                            trust_label(rec.trust),
                        ))
                        .child(pill(
                            status_color.opacity(0.14),
                            status_color,
                            status_color.opacity(0.4),
                            status_text,
                        )),
                )
                .child(
                    layout::controls()
                        .child(if rec.enabled {
                            layout::secondary(
                                format!("plugin-disable-{idx}"),
                                text::PLUGINS_DISABLE_BTN.get(),
                            )
                            .disabled(busy)
                            .on_click(move |_, _, cx| {
                                plugins::run_rpc_async(
                                    PluginRpcRequest::SetEnabled {
                                        plugin_key: key_toggle.clone(),
                                        enabled: false,
                                        approve_fingerprint: None,
                                    },
                                    None,
                                    cx,
                                );
                            })
                        } else {
                            let btn_label = if needs_approval {
                                text::PLUGINS_APPROVE_ENABLE_BTN.get()
                            } else {
                                text::PLUGINS_ENABLE_BTN.get()
                            };
                            layout::primary(format!("plugin-enable-{idx}"), btn_label)
                                .disabled(busy)
                                .on_click(move |_, _, cx| {
                                    plugins::run_rpc_async(
                                        PluginRpcRequest::SetEnabled {
                                            plugin_key: key_toggle.clone(),
                                            enabled: true,
                                            approve_fingerprint: Some(fp.clone()),
                                        },
                                        None,
                                        cx,
                                    );
                                })
                        })
                        .when(rec.has_rollback, |d| {
                            d.child(
                                layout::ghost(
                                    format!("plugin-rollback-{idx}"),
                                    text::PLUGINS_ROLLBACK_BTN.get(),
                                )
                                .disabled(busy)
                                .on_click(move |_, _, cx| {
                                    plugins::run_rpc_async(
                                        PluginRpcRequest::Rollback {
                                            plugin_key: key_rollback.clone(),
                                        },
                                        None,
                                        cx,
                                    );
                                }),
                            )
                        })
                        .child(
                            layout::ghost(
                                format!("plugin-remove-{idx}"),
                                text::PLUGINS_REMOVE_BTN.get(),
                            )
                            .disabled(busy)
                            .on_click(move |_, _, cx| {
                                plugins::run_rpc_async(
                                    PluginRpcRequest::Remove {
                                        plugin_key: key_remove.clone(),
                                    },
                                    None,
                                    cx,
                                );
                            }),
                        ),
                ),
        )
        .when(!summary.is_empty(), |d| {
            d.child(
                div()
                    .text_size(crate::ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .child(summary),
            )
        })
        .when_some(rec.load_error.clone(), |d, err| {
            d.child(
                div()
                    .font_family(crate::ui::FONT_MONO)
                    .text_size(crate::ui::TEXT_XS)
                    .text_color(p.destructive)
                    .child(err),
            )
        })
        .when(!rec.warnings.is_empty(), |d| {
            d.child(
                div()
                    .text_size(crate::ui::TEXT_XS)
                    .text_color(p.warning)
                    .child(rec.warnings.join(" | ")),
            )
        })
        .into_any_element()
}

fn format_summary(s: &krill_proto::plugins::rpc::PluginContributesSummary) -> String {
    let mut parts = Vec::new();
    if s.themes > 0 {
        parts.push(format!("themes: {}", s.themes));
    }
    if s.terminal_themes > 0 {
        parts.push(format!("terminalThemes: {}", s.terminal_themes));
    }
    if s.language_packs > 0 {
        parts.push(format!("languagePacks: {}", s.language_packs));
    }
    if s.agent_presets > 0 {
        parts.push(format!("agentPresets: {}", s.agent_presets));
    }
    if s.screen_rules > 0 {
        parts.push(format!("screenRules: {}", s.screen_rules));
    }
    if s.skills > 0 {
        parts.push(format!("skills: {}", s.skills));
    }
    if s.commands > 0 {
        parts.push(format!("commands: {}", s.commands));
    }
    if s.keybindings > 0 {
        parts.push(format!("keybindings: {}", s.keybindings));
    }
    if s.quick_commands > 0 {
        parts.push(format!("quickCommands: {}", s.quick_commands));
    }
    if s.status_bar_items > 0 {
        parts.push(format!("statusBarItems: {}", s.status_bar_items));
    }
    parts.join(" / ")
}
