// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! The bot page's Connectors tab as Orca draws it (`BotConnectorsPanel` → `BotConnectorsSection`):
//! "Connectors" with Add, the bot's connectors as rows in one card (logo, name, what it is
//! connected as; a click opens the connector's page in the list's place), or, with none, their
//! logos, what they are for and "Add a connector". Add opens "Add to {bot}" (`AddConnectorDialog`).

use gpui::{AnyElement, Context, FontWeight, SharedString, Window, div, prelude::*, px};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{Icon, Sizable as _};
use gpui_kit_assets::IconName;
use krill_proto::bots::{
    BotAccessRequestStatus, BotConfig, BotErrorCategory, ConnectorHealthState, ExternalSource,
};

use super::View;
use super::connector_logos as logo;
use crate::i18n::catalog::{bot_home as hm, bots as text};
use crate::ui;

/// The apps rail's categories (Orca `bot-app-catalog`), with Krill's connectors in them.
const CATEGORIES: [(&crate::i18n::Message, IconName, &[ExternalSource]); 5] = [
    (
        &hm::CAT_CODING,
        IconName::CodeXml,
        &[ExternalSource::GitHub],
    ),
    (
        &hm::CAT_CHAT,
        IconName::MessageSquare,
        &[
            ExternalSource::Slack,
            ExternalSource::Discord,
            ExternalSource::Telegram,
        ],
    ),
    (&hm::CAT_DOCS, IconName::Files, &[ExternalSource::Linear]),
    (
        &hm::CAT_MAIL,
        IconName::Briefcase,
        &[ExternalSource::Google],
    ),
    (&hm::CAT_MORE, IconName::Plug, &[ExternalSource::Composio]),
];

const SOURCES: [ExternalSource; 7] = [
    ExternalSource::Slack,
    ExternalSource::GitHub,
    ExternalSource::Linear,
    ExternalSource::Google,
    ExternalSource::Discord,
    ExternalSource::Telegram,
    ExternalSource::Composio,
];

/// A connector's one-color logo.
fn logo(source: ExternalSource) -> Icon {
    match source {
        ExternalSource::Slack => Icon::default().data(logo::SLACK_SVG),
        ExternalSource::GitHub => Icon::default().data(logo::GITHUB_SVG),
        ExternalSource::Linear => Icon::default().data(logo::LINEAR_SVG),
        ExternalSource::Google => Icon::default().data(logo::GOOGLE_SVG),
        ExternalSource::Discord => Icon::default().data(logo::DISCORD_SVG),
        ExternalSource::Telegram => Icon::new(IconName::MessageSquare),
        ExternalSource::Composio => Icon::new(IconName::Plug),
    }
}

/// A connector's logo in Orca's 32 px tile.
fn tile(source: ExternalSource, size: f32, p: &ui::Palette) -> gpui::Div {
    let icon = logo(source);
    div()
        .size(px(size))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(ui::RADIUS_SM)
        .bg(p.muted)
        .child(icon.size(px(size / 2.)).text_color(p.foreground))
}

/// What a connector is for, under its name in Add to {bot}.
fn about(source: ExternalSource) -> &'static str {
    match source {
        ExternalSource::Telegram => text::CONN_TELEGRAM_DESC.get(),
        ExternalSource::Slack => text::CONN_SLACK_DESC.get(),
        ExternalSource::Discord => text::CONN_DISCORD_DESC.get(),
        ExternalSource::Google => text::CONN_GOOGLE_DESC.get(),
        ExternalSource::GitHub => text::CONN_GITHUB_DESC.get(),
        ExternalSource::Linear => text::CONN_LINEAR_DESC.get(),
        ExternalSource::Composio => text::CONN_COMPOSIO_DESC.get(),
    }
}

/// Whether `source` is enabled OR has persisted configuration (credentials/allowlists/targets)
/// so a user who temporarily disabled a configured connector can still find and re-enable it.
fn source_is_configured(bot: &BotConfig, source: ExternalSource) -> bool {
    let c = &bot.connectors;
    match source {
        ExternalSource::Telegram => {
            c.telegram.enabled
                || c.telegram.secret_ref.is_some()
                || !c.telegram.allowed_chat_ids.is_empty()
                || !c.telegram.allowed_user_ids.is_empty()
        }
        ExternalSource::Slack => {
            c.slack.enabled
                || c.slack.app_token_secret_ref.is_some()
                || c.slack.bot_token_secret_ref.is_some()
                || !c.slack.allowed_channel_ids.is_empty()
                || !c.slack.allowed_user_ids.is_empty()
        }
        ExternalSource::Discord => {
            c.discord.enabled
                || c.discord.bot_token_secret_ref.is_some()
                || !c.discord.allowed_guild_ids.is_empty()
                || !c.discord.allowed_channel_ids.is_empty()
                || !c.discord.allowed_user_ids.is_empty()
        }
        ExternalSource::Google => {
            c.google.enabled
                || c.google.oauth_client_secret_ref.is_some()
                || c.google.token_secret_ref.is_some()
        }
        ExternalSource::GitHub => {
            c.github.enabled || c.github.token_secret_ref.is_some() || !c.github.repos.is_empty()
        }
        ExternalSource::Linear => {
            c.linear.enabled
                || c.linear.api_key_secret_ref.is_some()
                || !c.linear.team_keys.is_empty()
        }
        ExternalSource::Composio => {
            c.composio.enabled
                || c.composio.api_key_secret_ref.is_some()
                || !c.composio.enabled_apps.is_empty()
        }
    }
}

impl View {
    /// The bot's connectors (enabled or configured-but-disabled), in Orca's order of its list.
    pub(super) fn added_connectors(bot: &BotConfig) -> Vec<ExternalSource> {
        SOURCES
            .into_iter()
            .filter(|&s| source_is_configured(bot, s))
            .collect()
    }

    pub(super) fn render_connectors_panel(
        &mut self,
        bot: &BotConfig,
        p: &ui::Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let body = div()
            .id("bots-tab-connectors-body")
            .debug_selector(|| "bots-tab-connectors-body".into())
            .flex_1()
            .min_h_0()
            .size_full()
            .overflow_y_scroll()
            .px_2()
            .py_3()
            .flex()
            .flex_col()
            .gap_0p5();
        let add = self.render_add_connector(bot, p, window, cx);
        if let Some(source) = self.connectors.page {
            return body
                .child(
                    div().pb_2().flex().child(
                        Button::new("bot-connector-page-back")
                            .debug_selector(|| "bot-connector-page-back".into())
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::ArrowLeft).size(px(14.)))
                            .label(text::BP_CONNECTORS.get())
                            .text_color(p.muted_foreground)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.connectors.page = None;
                                cx.notify();
                            })),
                    ),
                )
                .child(self.render_connector_card(bot, source, p, window, cx))
                .children(add);
        }
        let host_notice = (!self.host.is_local()).then(|| self.render_host_notice(p));
        let reconnect_notice = self.render_reconnect_notice(bot, p, cx);
        let access_banner = self.render_access_requests_banner(bot, p, cx);
        let added = Self::added_connectors(bot);
        if added.is_empty() {
            return body
                .children(host_notice)
                .children(reconnect_notice)
                .children(access_banner)
                .child(
                    div()
                        .debug_selector(|| "bot-connectors-empty".into())
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_3()
                        .px_4()
                        .py_8()
                        .text_center()
                        .child(
                            div().flex().gap_2().children(
                                [
                                    ExternalSource::Slack,
                                    ExternalSource::GitHub,
                                    ExternalSource::Linear,
                                    ExternalSource::Google,
                                ]
                                .map(|s| tile(s, 32., p)),
                            ),
                        )
                        .child(
                            div()
                                .max_w(px(256.))
                                .text_size(ui::TEXT_XS)
                                .line_height(px(20.))
                                .text_color(p.muted_foreground)
                                .child(hm::CONNECTORS_EMPTY.format(&[("name", &bot.name)])),
                        )
                        .child(
                            ui::primary("bot-connectors-add-first", hm::ADD_CONNECTOR.get())
                                .small()
                                .icon(Icon::new(IconName::Plus))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_connector_add_dialog(window, cx);
                                })),
                        ),
                )
                .children(add);
        }
        let mut list = div()
            .debug_selector(|| "bot-connectors-list".into())
            .rounded(px(10.))
            .border_1()
            .border_color(p.border)
            .bg(p.card)
            .p_1()
            .flex()
            .flex_col();
        for source in added {
            let enabled = bot.connectors.enabled_sources().contains(&source);
            list = list.child(self.render_connector_row(source, enabled, p, cx));
        }
        body.children(host_notice)
            .children(reconnect_notice)
            .children(access_banner)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .pr_1()
                    .pb_1()
                    .pl(px(13.))
                    .child(
                        div()
                            .text_size(ui::TEXT_SM)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(text::BP_CONNECTORS.get()),
                    )
                    .child(
                        Button::new("bot-connectors-add")
                            .debug_selector(|| "bot-connectors-add".into())
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::Plus).size(px(14.)))
                            .label(hm::ADD.get())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_connector_add_dialog(window, cx);
                            })),
                    ),
            )
            .child(list)
            .children(add)
    }

    pub(super) fn open_connector_add_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.connectors.adding = Some(());
        let search = self
            .connectors
            .add_search
            .get_or_insert_with(|| {
                let input = cx.new(|cx| {
                    gpui_component::input::InputState::new(window, cx)
                        .placeholder(hm::SEARCH_APPS.get())
                });
                cx.observe(&input, |_, _, cx| cx.notify()).detach();
                input
            })
            .clone();
        search.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    /// Orca `BotConnectorsHostNotice`: explains when connectors run on a remote host.
    fn render_host_notice(&self, p: &ui::Palette) -> gpui::Div {
        let host_label = self.host_label();
        div()
            .debug_selector(|| "bot-connectors-host-notice".into())
            .mb_2()
            .rounded(px(10.))
            .border_1()
            .border_color(p.border)
            .bg(p.notice_surface())
            .px_3()
            .py_2()
            .text_size(ui::TEXT_XS)
            .line_height(px(17.))
            .text_color(p.muted_foreground)
            .child(hm::CONN_REMOTE_HOST_NOTICE.format(&[("host", &host_label)]))
    }

    /// Orca `BotCloudSignInNotice` (`#47505`, `#47336`, `#47905`): shown when a connector
    /// session expired or errored and needs reconnection or refresh.
    fn render_reconnect_notice(
        &self,
        bot: &BotConfig,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let broken = self.connectors.bot_statuses.iter().find(|s| {
            s.bot_id == bot.id
                && s.enabled
                && (s.error_category == Some(BotErrorCategory::SignedOut)
                    || s.state == ConnectorHealthState::Error)
        })?;
        let source = broken.source;
        let bot_id = bot.id.clone();
        Some(
            div()
                .debug_selector(|| "bot-connectors-reconnect-notice".into())
                .mb_2()
                .rounded(px(10.))
                .border_1()
                .border_color(p.warning.opacity(0.4))
                .bg(p.notice_surface())
                .px_3()
                .py_2()
                .flex()
                .items_start()
                .gap_2()
                .child(
                    Icon::new(IconName::CircleAlert)
                        .size(px(14.))
                        .flex_none()
                        .mt(px(2.))
                        .text_color(p.warning),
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
                                .text_size(ui::TEXT_XS)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.foreground)
                                .child(hm::CONN_RECONNECT_HINT.get()),
                        )
                        .when_some(broken.last_error.clone(), |d, err| {
                            d.child(
                                div()
                                    .text_size(ui::TEXT_XS)
                                    .line_height(px(16.))
                                    .text_color(p.muted_foreground)
                                    .child(crate::i18n::cached_notice(&err)),
                            )
                        }),
                )
                .child(
                    Button::new("bot-connectors-reconnect-btn")
                        .debug_selector(|| "bot-connectors-reconnect-btn".into())
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(IconName::RefreshCw).size(px(12.)))
                        .label(hm::CONN_GITHUB_REFRESH.get())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.connectors.page = Some(source);
                            this.reload_connectors(bot_id.clone(), cx);
                        })),
                ),
        )
    }

    /// Surfaces pending access requests in the Panel Connectors tab with a shortcut into
    /// Settings › Who can ask (replaces the non-existent `hooks.krill.local` webhooks card,
    /// `BOTS-14`/`BOTS-26`).
    fn render_access_requests_banner(
        &self,
        bot: &BotConfig,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let pending = super::connectors::access_requests_for_bot(
            &self.connectors.bot_access_requests,
            &self.all_access_requests,
            &bot.id,
        )
        .iter()
        .filter(|r| r.status == BotAccessRequestStatus::Pending)
        .count();
        if pending == 0 {
            return None;
        }
        Some(
            div()
                .debug_selector(|| "bot-connectors-access-banner".into())
                .mb_2()
                .rounded(px(10.))
                .border_1()
                .border_color(p.border)
                .bg(p.notice_surface())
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
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(IconName::Users)
                                .size(px(14.))
                                .flex_none()
                                .text_color(p.muted_foreground),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(ui::TEXT_XS)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.foreground)
                                .child(
                                    text::ACCESS_REQUESTS_PENDING_BANNER
                                        .format(&[("n", &pending.to_string())]),
                                ),
                        ),
                )
                .child(
                    Button::new("bot-connectors-access-open")
                        .debug_selector(|| "bot-connectors-access-open".into())
                        .ghost()
                        .xsmall()
                        .label(text::SV_WHO_CAN_ASK.get())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.open_settings_page(
                                super::settings_root::SettingsPage::WhoCanAsk,
                                cx,
                            );
                            cx.emit(super::OpenSettingsPage(super::DetailTab::Settings));
                        })),
                ),
        )
    }

    /// Orca's `BotConnectorPageRow`: logo, name and what it is connected as; its state only when
    /// something needs the owner; a click opens its page.
    fn render_connector_row(
        &self,
        source: ExternalSource,
        enabled: bool,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let status = self.connectors.bot_statuses.iter().find(|s| {
            s.source == source
                && self
                    .selected_bot_id
                    .as_ref()
                    .is_none_or(|id| &s.bot_id == id)
        });
        let state = if enabled {
            status.map_or(ConnectorHealthState::Disconnected, |s| s.state)
        } else {
            ConnectorHealthState::Disabled
        };
        let description = match (state, status) {
            (ConnectorHealthState::Disabled, _) => text::HEALTH_DISABLED.get().to_owned(),
            (ConnectorHealthState::Connected, Some(s)) => s
                .account_label
                .clone()
                .unwrap_or_else(|| text::HEALTH_CONNECTED.get().to_owned()),
            (ConnectorHealthState::Connecting, _) => text::HEALTH_CONNECTING.get().to_owned(),
            (ConnectorHealthState::Error, Some(s)) => s.last_error.as_deref().map_or_else(
                || text::HEALTH_ERROR.get().to_owned(),
                crate::i18n::cached_notice,
            ),
            _ => text::HEALTH_DISCONNECTED.get().to_owned(),
        };
        let trouble = state == ConnectorHealthState::Error;
        let sel = format!("bot-connector-row-{}", source.as_str());
        let debug = sel.clone();
        div()
            .id(SharedString::from(sel))
            .debug_selector(move || debug.clone())
            .role(gpui::Role::Button)
            .aria_label(Self::source_label(source))
            .tab_index(0)
            .focus_visible(|d| d.border_1().border_color(p.ring))
            .flex()
            .items_center()
            .gap_3()
            .rounded(ui::RADIUS_LG)
            .px_2()
            .py_2()
            .cursor_pointer()
            .hover(|d| d.bg(p.accent.opacity(0.4)))
            // A list row shows the bare logo, as Orca's does.
            .child(
                div()
                    .size(px(20.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(logo(source).size(px(20.)).text_color(p.foreground)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_size(ui::TEXT_SM)
                            .font_weight(FontWeight::MEDIUM)
                            .child(Self::source_label(source)),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(ui::TEXT_XS)
                            .text_color(p.muted_foreground)
                            .child(description),
                    ),
            )
            .when(trouble, |d| {
                d.child(
                    Icon::new(IconName::CircleAlert)
                        .size(px(14.))
                        .text_color(p.destructive),
                )
            })
            .child(
                Icon::new(IconName::ChevronRight)
                    .size(px(16.))
                    .text_color(p.muted_foreground),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.connectors.page = Some(source);
                cx.notify();
            }))
    }

    /// One connector's page: its setup card, as the modal shows it.
    fn render_connector_card(
        &mut self,
        bot: &BotConfig,
        source: ExternalSource,
        p: &ui::Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.ensure_connector_inputs(bot, window, cx);
        let c = bot.connectors.clone();
        match source {
            ExternalSource::Telegram => {
                self.render_telegram_card(bot, &c, p, cx).into_any_element()
            }
            ExternalSource::Slack => self
                .render_slack_card(bot, &c, &bot.name, p, cx)
                .into_any_element(),
            ExternalSource::Discord => self.render_discord_card(bot, &c, p, cx).into_any_element(),
            ExternalSource::Google => self.render_google_card(bot, &c, p, cx).into_any_element(),
            ExternalSource::GitHub => self.render_github_card(bot, &c, p, cx).into_any_element(),
            ExternalSource::Linear => self.render_linear_card(bot, &c, p, cx).into_any_element(),
            ExternalSource::Composio => {
                self.render_composio_card(bot, &c, p, cx).into_any_element()
            }
        }
    }

    /// Orca's "Add to {bot}" (`AddConnectorDialog`): the apps rail (`BotAppsRail`: all apps, the
    /// bot's own, each category), search, then each category's apps; Add opens its page to set
    /// it up, Manage the page of one already added.
    fn render_add_connector(
        &mut self,
        bot: &BotConfig,
        p: &ui::Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.connectors.adding?;
        let search = self
            .connectors
            .add_search
            .get_or_insert_with(|| {
                let input = cx.new(|cx| {
                    gpui_component::input::InputState::new(window, cx)
                        .placeholder(hm::SEARCH_APPS.get())
                });
                cx.observe(&input, |_, _, cx| cx.notify()).detach();
                input
            })
            .clone();
        crate::i18n::sync_input_placeholder(&search, hm::SEARCH_APPS.get(), window, cx);
        let query = search.read(cx).value().trim().to_lowercase();
        let added = Self::added_connectors(bot);
        let rail = self.connectors.add_rail;
        let title = hm::ADD_TO.format(&[("bot", &bot.name)]);
        let viewport = window.viewport_size();
        let max_dialog_w = (viewport.width - ui::SPACE_4 * 2.).max(px(0.));
        let max_dialog_h = (viewport.height - ui::SPACE_4 * 2.).max(px(0.));
        let rail_w = if max_dialog_w < px(520.) {
            px(140.)
        } else {
            px(208.)
        };
        // Rail: 0 all apps, 1 the bot's own, then a category.
        let mut rail_col = div()
            .id("bot-connector-add-rail")
            .w(rail_w)
            .flex_none()
            .h_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(1.))
            .border_r_1()
            .border_color(p.border)
            .px_2()
            .py(px(10.));
        let rail_button = |idx: u8, icon: AnyElement, label: String, count: Option<usize>| {
            let pressed = rail == idx;
            div()
                .id(("bot-apps-rail", usize::from(idx)))
                .debug_selector(move || format!("bot-apps-rail-{idx}"))
                .role(gpui::Role::Button)
                .aria_selected(pressed)
                .tab_index(0)
                .focus_visible(|d| d.border_1().border_color(p.ring))
                .h(px(28.))
                .w_full()
                .flex_none()
                .flex()
                .items_center()
                .gap_2()
                .rounded(ui::RADIUS_SM)
                .px_2()
                .cursor_pointer()
                .text_size(ui::TEXT_SM)
                .when(pressed, |d| {
                    d.bg(p.accent)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.accent_foreground)
                })
                .when(!pressed, |d| {
                    d.text_color(p.foreground.opacity(0.6))
                        .hover(|d| d.bg(p.accent.opacity(0.2)))
                })
                .child(icon)
                .child(div().flex_1().min_w_0().truncate().child(label))
                .children(count.map(|n| {
                    div()
                        .flex_none()
                        .text_size(ui::TEXT_XS)
                        .opacity(0.7)
                        .child(n.to_string())
                }))
        };
        let small = |name: IconName| Icon::new(name).size(px(14.)).into_any_element();
        let pick = |idx: u8| {
            move |this: &mut Self, _: &gpui::ClickEvent, _: &mut Window, cx: &mut Context<Self>| {
                this.connectors.add_rail = idx;
                cx.notify();
            }
        };
        rail_col = rail_col
            .child(
                rail_button(
                    0,
                    small(IconName::LayoutGrid),
                    hm::ALL_APPS.get().to_owned(),
                    None,
                )
                .on_click(cx.listener(pick(0))),
            )
            .child(
                rail_button(
                    1,
                    small(IconName::Bot),
                    hm::ADDED_TO.format(&[("bot", &bot.name)]),
                    Some(added.len()),
                )
                .on_click(cx.listener(pick(1))),
            )
            .child(div().mx_1().my_1p5().h(px(1.)).bg(p.border));
        for (c, (name, icon, members)) in CATEGORIES.iter().enumerate() {
            let idx = u8::try_from(c + 2).unwrap_or(u8::MAX);
            rail_col = rail_col.child(
                rail_button(
                    idx,
                    small(*icon),
                    name.get().to_owned(),
                    Some(members.len()),
                )
                .on_click(cx.listener(pick(idx))),
            );
        }
        // The list: each category's apps that the rail and search keep.
        let mut list = div().flex().flex_col().px_2().pb_3();
        let mut shown = 0;
        for (c, (name, icon, members)) in CATEGORIES.iter().enumerate() {
            let idx = u8::try_from(c + 2).unwrap_or(u8::MAX);
            if rail >= 2 && rail != idx {
                continue;
            }
            let apps: Vec<ExternalSource> = members
                .iter()
                .copied()
                .filter(|s| rail != 1 || added.contains(s))
                .filter(|s| {
                    query.is_empty()
                        || Self::source_label(*s).to_lowercase().contains(&query)
                        || about(*s).to_lowercase().contains(&query)
                })
                .collect();
            if apps.is_empty() {
                continue;
            }
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px_2()
                    .pt(px(10.))
                    .pb_1()
                    .text_size(ui::TEXT_2XS)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.muted_foreground)
                    .child(Icon::new(*icon).size(px(12.)))
                    .child(name.get()),
            );
            for source in apps {
                shown += 1;
                let on = added.contains(&source);
                let sel = format!("bot-connector-add-{}", source.as_str());
                let debug = sel.clone();
                let open = cx.listener(move |this, _: &gpui::ClickEvent, _, cx| {
                    this.connectors.adding = None;
                    this.connectors.add_rail = 0;
                    super::clear_input_on_window(
                        &mut this.connectors.add_search,
                        this.window_handle,
                        cx,
                    );
                    this.connectors.page = Some(source);
                    cx.notify();
                });
                list = list.child(
                    div()
                        .id(SharedString::from(sel.clone()))
                        .debug_selector(move || debug.clone())
                        .flex()
                        .items_center()
                        .gap_3()
                        .rounded(ui::RADIUS_LG)
                        .p_2()
                        .hover(|d| d.bg(p.accent.opacity(0.4)))
                        .child(tile(source, 32., p))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_size(ui::TEXT_SM)
                                        .line_height(px(18.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(Self::source_label(source)),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(ui::TEXT_XS)
                                        .line_height(px(16.))
                                        .text_color(p.muted_foreground)
                                        .child(about(source)),
                                ),
                        )
                        .child(if on {
                            Button::new(SharedString::from(format!("{sel}-manage")))
                                .ghost()
                                .xsmall()
                                .label(hm::MANAGE.get())
                                .on_click(open)
                        } else {
                            Button::new(SharedString::from(format!("{sel}-add")))
                                .outline()
                                .xsmall()
                                .label(hm::ADD.get())
                                .on_click(open)
                        }),
                );
            }
        }
        if shown == 0 {
            list = list.child(
                div()
                    .px_2()
                    .py_6()
                    .text_center()
                    .text_size(ui::TEXT_SM)
                    .text_color(p.muted_foreground)
                    .child(hm::NO_APPS.get()),
            );
        }
        let close = cx.listener(|this, _, _, cx| {
            this.connectors.adding = None;
            this.connectors.add_rail = 0;
            super::clear_input_on_window(&mut this.connectors.add_search, this.window_handle, cx);
            cx.notify();
        });
        let dialog = div()
            .id("bot-connector-add-dialog")
            .debug_selector(|| "bot-connector-add-dialog".into())
            .role(gpui::Role::Dialog)
            .aria_label(SharedString::from(title.clone()))
            .w(px(760.))
            .h(px(660.))
            .max_w(max_dialog_w)
            .max_h(max_dialog_h)
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(ui::RADIUS_LG)
            .border_1()
            .border_color(p.border)
            .bg(p.popover)
            .text_color(p.popover_foreground)
            .font_family(ui::FONT_UI)
            .shadow_lg()
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .border_b_1()
                    .border_color(p.border)
                    .py(px(14.))
                    .pr(px(14.))
                    .pl_5()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(ui::TEXT_LG)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(
                        Button::new("bot-connector-add-close")
                            .debug_selector(|| "bot-connector-add-close".into())
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::X).size(px(14.)))
                            .accessibility_label(hm::CLOSE.get())
                            .on_click(close),
                    ),
            )
            .child(
                div().flex_1().min_h_0().flex().child(rail_col).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .h_full()
                        .flex()
                        .flex_col()
                        .child(
                            div().flex_none().px_4().pt_3().child(
                                gpui_component::input::Input::new(&search)
                                    .prefix(Icon::new(IconName::Search).size(px(14.))),
                            ),
                        )
                        .child(
                            div()
                                .id("bot-connector-add-list")
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .child(list),
                        ),
                ),
            );
        let backdrop = ui::modal_focus_scope(
            div()
                .id("bot-connector-add-backdrop")
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, window, cx| {
                    if ev.keystroke.key == "escape"
                        && !ev.keystroke.modifiers.modified()
                        && !this.input_is_composing(window, cx)
                    {
                        this.connectors.adding = None;
                        this.connectors.add_rail = 0;
                        super::clear_input_on_window(
                            &mut this.connectors.add_search,
                            this.window_handle,
                            cx,
                        );
                        cx.stop_propagation();
                        cx.notify();
                    }
                }))
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.connectors.adding = None;
                        this.connectors.add_rail = 0;
                        super::clear_input_on_window(
                            &mut this.connectors.add_search,
                            this.window_handle,
                            cx,
                        );
                        cx.notify();
                    }),
                )
                .child(dialog),
            &self.focus,
        );
        Some(ui::modal_backdrop(window.viewport_size(), backdrop).into_any_element())
    }
}
