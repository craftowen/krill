//! 플러그인 관리 페이지. 상태 디렉터리에서 매니페스트를 발견하고 활성화 상태를 편집한다.

use gpui::{Context, Window, div, prelude::*};

use super::{SettingsView, layout, state_dir};
use crate::i18n::catalog::settings as text;

/// 플러그인 탭의 캐시. 처음 열 때(또는 탭을 다시 열 때) 디스크에서 다시 읽는다.
#[derive(Default)]
pub(super) struct Panel {
    loaded: bool,
    plugins: Vec<krill_proto::plugins::DiscoveredPlugin>,
    save_error: Option<String>,
}

impl Panel {
    /// 다음 렌더에서 디스크를 다시 읽도록 캐시를 무효화한다.
    pub(super) fn reset(&mut self) {
        self.loaded = false;
    }
}

impl std::fmt::Debug for Panel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginsPanel")
            .field("loaded", &self.loaded)
            .field("plugins", &self.plugins.len())
            .finish_non_exhaustive()
    }
}

/// 신뢰 계층 라벨을 현지 문구로 감싼다.
fn tier_label(tier: krill_proto::plugins::PluginTier) -> String {
    text::PLUGINS_TIER.format(&[("tier", tier.as_str())])
}

/// 권한 목록을 쉼표로 잇는다. 없으면 대시를 쓴다.
fn permissions_label(permissions: &[krill_proto::plugins::PluginPermission]) -> String {
    let joined = permissions
        .iter()
        .map(|permission| permission.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    text::PLUGINS_PERMISSIONS
        .format(&[("permissions", if joined.is_empty() { "-" } else { &joined })])
}

impl SettingsView {
    /// 탭을 열 때마다 최신 상태를 디스크에서 읽어 캐시를 갱신한다.
    fn refresh_plugins(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = state_dir(cx) else {
            self.plugins.loaded = false;
            self.plugins.plugins.clear();
            return;
        };
        self.plugins.plugins = krill_proto::plugins::discover_plugins(&dir);
        self.plugins.loaded = true;
        self.plugins.save_error = None;
    }

    /// 플러그인 활성화 상태를 바꾸고 즉시 디스크에 저장한 뒤 캐시를 갱신한다.
    fn toggle_plugin(&mut self, id: &str, enable: bool, cx: &mut Context<Self>) {
        let Some(dir) = state_dir(cx) else {
            return;
        };
        let state_path = krill_proto::plugins::default_plugins_state_path(&dir);
        let mut state = krill_proto::plugins::load_plugins_state(&state_path);
        if enable {
            let Some(plugin) = self
                .plugins
                .plugins
                .iter()
                .find(|plugin| plugin.id == id)
                .and_then(|plugin| plugin.manifest.as_ref())
            else {
                return;
            };
            krill_proto::plugins::enable_plugin(&mut state, plugin);
        } else {
            krill_proto::plugins::disable_plugin(&mut state, id);
        }
        self.plugins.save_error =
            match krill_proto::plugins::save_plugins_state(&state_path, &state) {
                Ok(()) => None,
                Err(err) => Some(text::PLUGINS_LOAD_FAILED.format(&[("error", &err.to_string())])),
            };
        // 저장 결과와 무관하게 화면의 상태는 요청을 반영한다(§7.0 낙관적 갱신).
        if let Some(plugin) = self
            .plugins
            .plugins
            .iter_mut()
            .find(|plugin| plugin.id == id)
        {
            plugin.enabled = enable;
        }
        cx.notify();
    }

    pub(super) fn render_plugins_page(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        if !self.plugins.loaded {
            self.refresh_plugins(cx);
        }
        let p = crate::ui::palette(cx);
        let _ = window;
        let state_dir = state_dir(cx);
        let default_dir = state_dir
            .as_deref()
            .map(krill_proto::plugins::default_plugins_dir)
            .map(|dir| dir.display().to_string())
            .unwrap_or_default();
        let empty_label = text::PLUGINS_EMPTY.format(&[]);
        let folder_label = if default_dir.is_empty() {
            None
        } else {
            Some(text::PLUGINS_FOLDER.format(&[("folder", &default_dir)]))
        };

        let rows = self
            .plugins
            .plugins
            .iter()
            .map(|plugin| self.render_plugin_row(plugin, cx))
            .collect::<Vec<_>>();

        let body: gpui::AnyElement = if rows.is_empty() {
            layout::card(p)
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_size(crate::ui::TEXT_SM)
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(text::TAB_PLUGINS.get()),
                )
                .child(
                    div()
                        .min_w_0()
                        .text_size(crate::ui::TEXT_XS)
                        .text_color(p.muted_foreground)
                        .child(empty_label),
                )
                .when_some(folder_label, |this, folder| {
                    this.child(
                        div()
                            .min_w_0()
                            .text_size(crate::ui::TEXT_XS)
                            .text_color(p.muted_foreground)
                            .child(folder),
                    )
                })
                .into_any_element()
        } else {
            crate::ui::group(p, rows)
                .id("admin-plugins-list")
                .into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(body)
            .when_some(self.plugins.save_error.clone(), |this, error| {
                this.child(crate::ui::error_banner(p, error))
            })
    }

    fn render_plugin_row(
        &self,
        plugin: &krill_proto::plugins::DiscoveredPlugin,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let p = crate::ui::palette(cx);
        let id = plugin.id.clone();
        let selector = format!("admin-plugin-toggle-{id}");
        let title = plugin
            .manifest
            .as_ref()
            .map(|manifest| format!("{} {} ({})", manifest.name, manifest.version, manifest.id))
            .unwrap_or_else(|| plugin.id.clone());
        let author = plugin
            .manifest
            .as_ref()
            .map_or(String::new(), |manifest| manifest.author.clone());
        let (tier, permissions, status) = match &plugin.manifest {
            Some(manifest) => (
                tier_label(manifest.tier),
                permissions_label(&manifest.permissions),
                if plugin.enabled {
                    text::PLUGINS_ENABLED.get()
                } else {
                    text::PLUGINS_DISABLED.get()
                }
                .to_owned(),
            ),
            None => (String::new(), String::new(), String::new()),
        };
        let error = plugin
            .error
            .clone()
            .map(|err| text::PLUGINS_ERROR.format(&[("error", &err)]));
        let folder = text::PLUGINS_FOLDER.format(&[("folder", &plugin.dir.display().to_string())]);

        let details = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(crate::ui::TEXT_SM)
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(crate::ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .child(folder),
            )
            .when(!author.is_empty(), |d| {
                d.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(crate::ui::TEXT_XS)
                        .text_color(p.muted_foreground)
                        .child(author),
                )
            })
            .when(!tier.is_empty(), |d| {
                d.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(crate::ui::TEXT_XS)
                        .text_color(p.muted_foreground)
                        .child(tier),
                )
            })
            .when(!permissions.is_empty(), |d| {
                d.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(crate::ui::TEXT_XS)
                        .text_color(p.muted_foreground)
                        .child(permissions),
                )
            })
            .when(!status.is_empty(), |d| {
                d.child(
                    div()
                        .min_w_0()
                        .text_size(crate::ui::TEXT_XS)
                        .text_color(if plugin.enabled {
                            p.success
                        } else {
                            p.muted_foreground
                        })
                        .child(status),
                )
            })
            .when_some(error, |d, error| {
                d.child(
                    div()
                        .min_w_0()
                        .text_size(crate::ui::TEXT_XS)
                        .text_color(p.destructive)
                        .child(error),
                )
            });

        let controls = div().flex_none().when(plugin.manifest.is_some(), |d| {
            let label = if plugin.enabled {
                text::PLUGINS_DISABLE.get()
            } else {
                text::PLUGINS_ENABLE.get()
            };
            let enable = !plugin.enabled;
            let toggle_id = id.clone();
            d.child(
                layout::secondary(selector.clone(), label)
                    .debug_selector(move || selector.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let id = toggle_id.clone();
                        this.toggle_plugin(&id, enable, cx);
                    })),
            )
        });

        crate::ui::group_row()
            .id(format!("admin-plugin-{id}"))
            .debug_selector(|| format!("admin-plugin-{}", plugin.id))
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_3()
            .child(details)
            .child(controls)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use krill_proto::plugins::{PluginPermission, PluginTier};

    #[test]
    fn tier_and_permissions_labels_are_localized_and_stable() {
        assert_eq!(
            tier_label(PluginTier::TrustedWorker),
            text::PLUGINS_TIER.format(&[("tier", "trusted_worker")])
        );
        assert_eq!(
            tier_label(PluginTier::Data),
            text::PLUGINS_TIER.format(&[("tier", "data")])
        );
        assert_eq!(
            permissions_label(&[]),
            text::PLUGINS_PERMISSIONS.format(&[("permissions", "-")])
        );
        assert_eq!(
            permissions_label(&[PluginPermission::ConfigRead, PluginPermission::Network]),
            text::PLUGINS_PERMISSIONS.format(&[("permissions", "config_read, network")])
        );
    }
}
