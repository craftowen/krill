// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! A bot's chats under its row (Orca `BotSidebarChats`): Home Chat, then its other chats, each
//! a 24 px row whose chevron unfolds the workers it started (`AttachedWorktreeCards`, compact
//! lines), capped with "Show N more".

use std::time::Duration;

use gpui::{AnyElement, Context, FontWeight, SharedString, Window, div, prelude::*, px};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_component::{IconName, Sizable as _};
use krill_app_core::hosts::HostId;
use krill_app_core::i18n::catalog::bots as text;
use krill_app_core::ui;
use krill_bots_ui::bots::SidebarBot;
use krill_proto::SessionId;
use krill_proto::bots::{BotId, BotRpcRequest, BotRpcResponse};
use krill_proto::control::AgentState;

use super::Shell;
use super::now_secs;
use super::rows::{BotFacts, ChatFacts, WorkerFacts};

/// Orca `CHAT_TREE_CAPS.finishedShown` / `.step`.
const FINISHED_SHOWN: usize = 2;
const STEP: usize = 8;
/// Orca `BOT_WORKSPACE_LINE_INDENT_NEW_CARD_STYLE` (its default card style): the chat glyphs
/// land under the bot's picture.
const LINE_INDENT: f32 = 27.;

impl Shell {
    pub(super) fn render_bot_sidebar_chats(
        &self,
        bot: &SidebarBot,
        facts: &BotFacts,
        p: &'static ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let mut col = div().ml(px(LINE_INDENT)).flex().flex_col().gap_1();
        for chat in &facts.chats {
            col = col.child(self.render_bot_chat(bot, chat, p, cx));
        }
        for worker in &facts.stray {
            col = col.child(self.render_worker_line(
                &bot.host,
                worker,
                Some(text::SB_FROM_CLOSED_CHAT.get()),
                p,
                cx,
            ));
        }
        col
    }

    fn render_bot_chat(
        &self,
        bot: &SidebarBot,
        chat: &ChatFacts,
        p: &'static ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let foldable = !chat.workers.is_empty();
        let host = bot.host.clone();
        let chat_key = (host.clone(), chat.session);
        let open = foldable && !self.bot_ui.folded_chats.contains(&chat_key);
        let live = chat.workers.iter().filter(|w| w.live).count();
        let waiting = chat.workers.iter().filter(|w| w.waiting()).count();
        let running = live - waiting;
        // Orca `chatTrailing`: folded, what runs or waits; else when it last moved, except
        // while it replies (the spinner says enough).
        let trailing: Option<String> = if foldable && !open && live > 0 {
            Some(
                [
                    (waiting > 0)
                        .then(|| text::SB_WAITING_COUNT.format(&[("n", &waiting.to_string())])),
                    (running > 0)
                        .then(|| text::SB_RUNNING_COUNT.format(&[("n", &running.to_string())])),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" · "),
            )
        } else if let Some(staged) = chat.staged_agent.as_deref() {
            Some(text::CHAT_STAGED_BADGE.format(&[("target", staged)]))
        } else if chat.working && (!foldable || open) {
            None
        } else if chat.at_ms > 0 {
            Some(ui::format_short_time_ago_secs_localized(
                chat.at_ms / 1000,
                now_secs(),
            ))
        } else if chat.at_rest {
            Some(text::CHAT_SESSION_READY.get().to_owned())
        } else {
            None
        };
        let display_title: SharedString = if chat.home {
            text::SB_HOME_CHAT_EXACT.get().into()
        } else {
            chat.title.clone()
        };
        let sel = SharedString::from(format!("bot-chat-{}", chat.session.0));
        let elem_id = SharedString::from(if host.is_local() {
            format!("bot-chat-{}", chat.session.0)
        } else {
            format!("bot-chat-{}-{}", host.as_key(), chat.session.0)
        });
        let click_host = host.clone();
        let bot_id = bot.id.clone();
        let session = chat.session;
        let home = chat.home;
        let can_regenerate = chat.can_regenerate_title;
        let bot_paused = bot.paused;
        let this = cx.weak_entity();
        let menu_host = host.clone();
        let menu_bot = bot.id.clone();
        let more_this = cx.weak_entity();
        let more_host = host.clone();
        let more_bot = bot.id.clone();
        let more_title = display_title.clone();
        let menu_title = display_title.clone();
        let renaming = self
            .bot_ui
            .renaming_chat
            .as_ref()
            .filter(|(h, b, s, _, _, in_panel)| {
                !*in_panel && *h == host && *b == bot.id && *s == chat.session
            })
            .map(|(_, _, _, input, _, _)| input.clone());
        let is_renaming = renaming.is_some();
        let title_slot: AnyElement = match renaming {
            Some(input) => {
                let esc_input = input.clone();
                let rename_sel = format!("bot-chat-rename-{}", chat.session.0);
                div()
                    .id(SharedString::from(rename_sel.clone()))
                    .debug_selector(move || rename_sel.clone())
                    .flex_1()
                    .min_w_0()
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .capture_key_down(cx.listener(
                        move |this, e: &gpui::KeyDownEvent, window, cx| {
                            if e.keystroke.key == "escape" && !e.keystroke.modifiers.modified() {
                                let composing = esc_input.update(cx, |s, cx| {
                                    gpui::EntityInputHandler::marked_text_range(s, window, cx)
                                        .is_some()
                                });
                                if !composing {
                                    cx.stop_propagation();
                                    window.prevent_default();
                                    this.cancel_rename_bot_chat(cx);
                                    this.focus.focus(window, cx);
                                }
                            }
                        },
                    ))
                    .child(Input::new(&input).xsmall().appearance(false))
                    .into_any_element()
            }
            None => div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(p.foreground)
                .when(chat.unread || chat.active, |d| {
                    d.font_weight(FontWeight::SEMIBOLD)
                })
                .child(display_title.clone())
                .into_any_element(),
        };
        let group = SharedString::from(if host.is_local() {
            format!("bot-chat-group-{}", chat.session.0)
        } else {
            format!("bot-chat-group-{}-{}", host.as_key(), chat.session.0)
        });
        let row = div()
            .id(elem_id)
            .debug_selector(move || sel.to_string())
            .role(gpui::Role::Button)
            .tab_index(0)
            .focus_visible(|d| d.border_1().border_color(p.ring))
            .aria_label(display_title.clone())
            .when(foldable, |d| d.aria_expanded(open))
            .group(group.clone())
            // Orca: `h-6 gap-1.5 rounded-md (6px) pr-0.5 pl-1 text-xs (12px) text-muted-foreground`.
            .h(px(24.))
            .min_w_0()
            .pl_1()
            .pr_0p5()
            .rounded(ui::RADIUS_SM)
            .flex()
            .items_center()
            .gap_1p5()
            .text_size(ui::TEXT_SM)
            .text_color(p.muted_foreground)
            .cursor_pointer()
            .when(chat.active, |d| d.bg(p.worktree_sidebar_accent))
            .when(!chat.active, |d| {
                d.hover(|d| d.bg(p.worktree_sidebar_accent))
            })
            .on_click(cx.listener(move |this, e: &gpui::ClickEvent, _, cx| {
                if e.click_count() <= 1 {
                    this.open_bot_session_on(&click_host, &bot_id, session, cx);
                }
            }))
            .child(self.chat_status_slot(chat, p, cx))
            .child(title_slot)
            .when(!is_renaming, |d| {
                d.child(
                    div()
                        .flex_none()
                        .max_w(gpui::relative(0.6))
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap_1()
                        .child({
                            let age_sel = format!("bot-chat-age-{}", chat.session.0);
                            let more_sel = format!("bot-chat-more-{}", chat.session.0);
                            let more_btn_id = if host.is_local() {
                                format!("bot-chat-more-btn-{}", chat.session.0)
                            } else {
                                format!("bot-chat-more-btn-{}-{}", host.as_key(), chat.session.0)
                            };
                            let more_wrap_id = if host.is_local() {
                                format!("bot-chat-more-wrap-{}", chat.session.0)
                            } else {
                                format!("bot-chat-more-wrap-{}-{}", host.as_key(), chat.session.0)
                            };
                            let more_dbg = more_sel;
                            div()
                                .relative()
                                .min_w(px(24.))
                                .flex()
                                .items_center()
                                .justify_end()
                                .child(
                                    div()
                                        .debug_selector(move || age_sel.clone())
                                        .min_w(px(24.))
                                        .truncate()
                                        .text_right()
                                        .text_size(ui::TEXT_3XS)
                                        .line_height(gpui::relative(1.))
                                        .text_color(if chat.staged_agent.is_some() {
                                            p.preserve
                                        } else {
                                            p.muted_foreground
                                        })
                                        .group_hover(group.clone(), gpui::Styled::invisible)
                                        .children(trailing),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(more_wrap_id))
                                        .absolute()
                                        .right_0()
                                        .invisible()
                                        .group_hover(group, gpui::Styled::visible)
                                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_click(|_, _, cx| cx.stop_propagation())
                                        .child(
                                            Button::new(SharedString::from(more_btn_id))
                                                .ghost()
                                                .xsmall()
                                                .icon(
                                                    gpui_component::Icon::new(IconName::Ellipsis)
                                                        .size(px(14.)),
                                                )
                                                .accessibility_label(text::SB_CHAT_ACTIONS.get())
                                                .debug_selector(move || more_dbg.clone())
                                                .dropdown_menu(move |menu, _, _| {
                                                    bot_chat_menu(
                                                        menu,
                                                        &more_this,
                                                        &more_host,
                                                        &more_bot,
                                                        session,
                                                        home,
                                                        can_regenerate,
                                                        bot_paused,
                                                        &more_title,
                                                    )
                                                }),
                                        ),
                                )
                        })
                        .when(foldable, |d| {
                            let fold_host = host.clone();
                            let fold = chat.session;
                            let name = display_title.to_string();
                            let fold_id = if host.is_local() {
                                format!("bot-chat-fold-{}", chat.session.0)
                            } else {
                                format!("bot-chat-fold-{}-{}", host.as_key(), chat.session.0)
                            };
                            d.child(
                                div()
                                    .id(SharedString::from(fold_id))
                                    .debug_selector({
                                        let sel = format!("bot-chat-fold-{}", chat.session.0);
                                        move || sel.clone()
                                    })
                                    .role(gpui::Role::Button)
                                    .aria_label(if open {
                                        text::SB_FOLD.format(&[("name", &name)])
                                    } else {
                                        text::SB_UNFOLD.format(&[("name", &name)])
                                    })
                                    .aria_expanded(open)
                                    .size_4()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(ui::RADIUS_XS)
                                    .text_color(p.muted_foreground)
                                    .hover(|d| d.text_color(p.foreground))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        let key = (fold_host.clone(), fold);
                                        if !this.bot_ui.folded_chats.remove(&key) {
                                            this.bot_ui.folded_chats.insert(key);
                                        }
                                        cx.notify();
                                    }))
                                    .child(
                                        gpui_component::Icon::new(if open {
                                            IconName::ChevronDown
                                        } else {
                                            IconName::ChevronRight
                                        })
                                        .size(px(14.)),
                                    ),
                            )
                        }),
                )
            })
            // Orca `BotChatRowMenu`: Open, Rename/Regenerate, then Delete chat (not Home Chat).
            .context_menu(move |menu, _, _| {
                bot_chat_menu(
                    menu,
                    &this,
                    &menu_host,
                    &menu_bot,
                    session,
                    home,
                    can_regenerate,
                    bot_paused,
                    &menu_title,
                )
            });
        let mut col = div().flex().flex_col().gap_1().child(row);
        if open {
            let steps = self.bot_ui.chat_steps.get(&chat_key).copied().unwrap_or(0);
            let cap = live + FINISHED_SHOWN + steps * STEP;
            let shown = chat.workers.len().min(cap);
            let remaining = chat.workers.len() - shown;
            let mut lines = div().ml_3().flex().flex_col().gap_1();
            for (i, w) in chat.workers.iter().enumerate() {
                if i < shown || w.active {
                    lines = lines.child(self.render_worker_line(&host, w, None, p, cx));
                }
            }
            let fold = chat.session;
            let more_host = host.clone();
            let more = (remaining > 0).then(|| {
                link(
                    format!("sb-bot-chat-show-more-{}-{}", host.as_key(), chat.session.0),
                    format!("bot-chat-more-{}", chat.session.0),
                    text::SB_SHOW_MORE.format(&[("n", &remaining.min(STEP).to_string())]),
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    *this
                        .bot_ui
                        .chat_steps
                        .entry((more_host.clone(), fold))
                        .or_default() += 1;
                    cx.notify();
                }))
            });
            let fewer_host = host.clone();
            let fewer = (steps > 0).then(|| {
                link(
                    if host.is_local() {
                        format!("bot-chat-fewer-{}", chat.session.0)
                    } else {
                        format!("bot-chat-fewer-{}-{}", host.as_key(), chat.session.0)
                    },
                    format!("bot-chat-fewer-{}", chat.session.0),
                    text::SB_SHOW_FEWER.get().to_owned(),
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.bot_ui.chat_steps.remove(&(fewer_host.clone(), fold));
                    cx.notify();
                }))
            });
            if more.is_some() || fewer.is_some() {
                lines = lines.child(
                    div()
                        .pr_2()
                        .pb_1()
                        .pl_1()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_x_1()
                        .text_size(ui::TEXT_XS)
                        .text_color(p.muted_foreground)
                        .children(more)
                        .when(remaining > 0 && steps > 0, |d| d.child("·"))
                        .children(fewer),
                );
            }
            col = col.child(lines);
        }
        col
    }

    /// Orca `BotChatStatusSlot`: the chat's kind icon, with a corner badge while it is live
    /// (spinner replying, dot waiting) or stopped on its usage limit.
    fn chat_status_slot(
        &self,
        chat: &ChatFacts,
        p: &'static ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let icon = if chat.home {
            ui::icons::HOUSE_SVG
        } else {
            ui::icons::MESSAGE_SQUARE_SVG
        };
        let badge = if chat.working {
            Some(ui::status::status_glyph_slot(
                AgentState::Working,
                false,
                ui::status::Size::Sm,
                Some(&self.bot_ui.spinners),
                cx,
            ))
        } else if chat.needs_you {
            Some(div().size(px(7.)).rounded_full().bg(p.agent_question))
        } else {
            chat.stop
                .as_ref()
                .map(|_| ui::icons::svg_box(ui::icons::GAUGE_SVG, 8., p.warning))
        };
        let badge_bg = if chat.active {
            p.worktree_sidebar_accent
        } else {
            p.worktree_sidebar
        };
        div()
            .relative()
            .size_3()
            .flex_none()
            .child(ui::icons::svg_box(icon, ui::ICON_XS, p.muted_foreground))
            .when_some(badge, |d, badge| {
                d.child(
                    div()
                        .absolute()
                        .right(px(-3.))
                        .bottom(px(-3.))
                        .size(px(9.))
                        .rounded_full()
                        .bg(badge_bg)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(badge),
                )
            })
    }

    /// One worker as Orca's compact workspace line (`BotChatTreeWorkerRow` / `AttachedWorktreeCards`):
    /// 24 px height, state glyph, agent, title, inline note (`handed over` / `from closed chat`),
    /// repo badge, and right-aligned relative age.
    fn render_worker_line(
        &self,
        host: &krill_app_core::hosts::HostId,
        worker: &WorkerFacts,
        note: Option<&'static str>,
        p: &'static ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let sel = format!("bot-worker-{}", worker.key);
        let elem_id = if host.is_local() {
            sel.clone()
        } else {
            format!("bot-worker-{}-{}", host.as_key(), worker.key)
        };
        let click_host = host.clone();
        let session = worker.session;
        let state = if worker.live {
            worker.state
        } else {
            AgentState::Done
        };
        let age = (worker.at_ms > 0)
            .then(|| ui::format_short_time_ago_secs_localized(worker.at_ms / 1000, now_secs()));
        div()
            .id(SharedString::from(elem_id))
            .debug_selector(move || sel.clone())
            .role(gpui::Role::Button)
            .aria_label(worker.title.clone())
            // Orca compact worker line: 24 px tall, 6 px radius, 12 px text.
            .h(px(24.))
            .min_w_0()
            .ml_1()
            .pl(px(6.))
            .pr_1p5()
            .rounded(ui::RADIUS_SM)
            .border_1()
            .flex()
            .items_center()
            .gap_1p5()
            .text_size(ui::TEXT_SM)
            .when(worker.active, |d| {
                d.bg(p.worktree_sidebar_active())
                    .border_color(p.worktree_sidebar_active_border())
            })
            .when(!worker.active, |d| {
                d.border_color(ui::TRANSPARENT)
                    .hover(|d| d.bg(p.worktree_sidebar_accent))
            })
            .when(session.is_some(), gpui::Styled::cursor_pointer)
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(session) = session {
                    this.open_session_on(click_host.clone(), session, cx);
                }
            }))
            .child(ui::status::status_glyph_slot(
                state,
                worker.unread,
                ui::status::Size::Md,
                Some(&self.bot_ui.spinners),
                cx,
            ))
            .child(ui::status::agent_icon(
                &worker.agent,
                ui::ICON_XS,
                p.muted_foreground,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(if worker.unread || worker.live {
                        p.foreground
                    } else {
                        p.foreground.opacity(0.8)
                    })
                    .when(worker.unread, |d| d.font_weight(FontWeight::SEMIBOLD))
                    .child(worker.title.clone()),
            )
            .when_some(note, |d, note| {
                d.child(
                    div()
                        .flex_none()
                        .text_size(ui::TEXT_XS)
                        .text_color(p.muted_foreground.opacity(0.85))
                        .child(note),
                )
            })
            .when_some(worker.repo.clone(), |d, repo| {
                d.child(
                    div()
                        .flex_none()
                        .max_w(px(96.))
                        .h(px(16.))
                        .px_1()
                        .rounded(ui::RADIUS_XS)
                        .border_1()
                        .border_color(p.border)
                        .flex()
                        .items_center()
                        .gap_0p5()
                        .text_size(ui::TEXT_3XS)
                        .text_color(p.muted_foreground)
                        .child(ui::icons::svg_box(
                            ui::icons::FOLDER_SVG,
                            10.,
                            p.muted_foreground,
                        ))
                        .child(div().min_w_0().truncate().child(repo)),
                )
            })
            .when_some(age, |d, age| {
                let age_sel = format!("bot-worker-age-{}", worker.key);
                d.child(
                    div()
                        .debug_selector(move || age_sel.clone())
                        .flex_none()
                        .text_size(ui::TEXT_3XS)
                        .line_height(gpui::relative(1.))
                        .text_color(p.muted_foreground)
                        .child(age),
                )
            })
    }

    /// Starts inline renaming for a non-home bot chat row in either the left sidebar
    /// (`in_panel = false`) or the right bot panel (`in_panel = true`).
    #[expect(clippy::too_many_arguments, reason = "inline chat rename coordinates")]
    pub(crate) fn begin_rename_bot_chat(
        &mut self,
        host: &HostId,
        bot_id: BotId,
        session: SessionId,
        current_title: &str,
        in_panel: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.bot_ui.renaming = None;
        self.bot_ui.renaming_group = None;
        self.bot_ui.renaming_folder = None;
        self.bot_ui.renaming_chat = None;
        let initial = current_title.trim().to_owned();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(text::SB_CHAT_TITLE_PLACEHOLDER.get())
                .default_value(initial)
        });
        let sub = cx.subscribe_in(
            &input,
            window,
            move |this, input, ev: &InputEvent, window, cx| match ev {
                InputEvent::PressEnter {
                    secondary: false,
                    shift: false,
                } => {
                    let composing = input.update(cx, |s, cx| {
                        gpui::EntityInputHandler::marked_text_range(s, window, cx).is_some()
                    });
                    if composing {
                        return;
                    }
                    this.commit_rename_bot_chat(cx);
                }
                InputEvent::Blur if this.bot_ui.renaming_chat.take().is_some() => {
                    Self::defer_notify(cx);
                }
                _ => {}
            },
        );
        input.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        self.bot_ui.renaming_chat = Some((host.clone(), bot_id, session, input, sub, in_panel));
        cx.notify();
    }

    /// Cancels any active inline bot chat rename without modifying the title.
    pub(crate) fn cancel_rename_bot_chat(&mut self, cx: &mut Context<Self>) {
        if self.bot_ui.renaming_chat.take().is_some() {
            cx.notify();
        }
    }

    /// Commits the active inline bot chat rename via `BotRpcRequest::RenameBotChat`,
    /// updating cached summaries optimistically and refreshing bots for the host.
    pub(crate) fn commit_rename_bot_chat(&mut self, cx: &mut Context<Self>) {
        let Some((host, bot_id, session, input, _sub, _in_panel)) =
            self.bot_ui.renaming_chat.take()
        else {
            return;
        };
        let title = input.read(cx).value().trim().to_owned();
        if title.is_empty() {
            cx.notify();
            return;
        }
        let unchanged = self.sidebar_bots.iter().any(|b| {
            b.host == host
                && b.id == bot_id
                && b.sessions
                    .iter()
                    .any(|s| s.session_id == session && s.label.trim() == title)
        });
        if unchanged {
            cx.notify();
            return;
        }
        let Some(rpc) = self.bot_rpc_on(&host) else {
            self.notice = Some(text::DAEMON_UNAVAILABLE.get().to_owned());
            cx.notify();
            return;
        };
        self.update_cached_bot_chat_label(&host, &bot_id, session, &title);
        cx.notify();
        let host_owned = host.clone();
        let req_bot = bot_id.clone();
        let req_title = title;
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    krill_bots_ui::bots::rpc::call_checked(
                        &rpc,
                        &BotRpcRequest::RenameBotChat {
                            bot_id: req_bot,
                            session_id: session,
                            title: req_title,
                        },
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                match res {
                    Ok(BotRpcResponse::Text(normalized)) => {
                        this.update_cached_bot_chat_label(
                            &host_owned,
                            &bot_id,
                            session,
                            &normalized,
                        );
                    }
                    Ok(_) => {}
                    Err(err) => {
                        this.notice = Some(err);
                    }
                }
                this.refresh_bots_for_host(&host_owned, true, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Dispatches `BotRpcRequest::RegenerateBotChatTitle`, applies the immediate fallback title,
    /// refreshes immediately, and schedules follow-up refreshes so async CLI-generated titles
    /// appear promptly in the sidebar, right panel, and tab bar.
    pub(crate) fn regenerate_bot_chat_title(
        &mut self,
        host: &HostId,
        bot_id: BotId,
        session: SessionId,
        cx: &mut Context<Self>,
    ) {
        let Some(rpc) = self.bot_rpc_on(host) else {
            self.notice = Some(text::DAEMON_UNAVAILABLE.get().to_owned());
            cx.notify();
            return;
        };
        let host_owned = host.clone();
        let req_bot = bot_id.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    krill_bots_ui::bots::rpc::call_checked(
                        &rpc,
                        &BotRpcRequest::RegenerateBotChatTitle {
                            bot_id: req_bot,
                            session_id: session,
                        },
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                match res {
                    Ok(BotRpcResponse::Text(new_title)) => {
                        this.update_cached_bot_chat_label(
                            &host_owned,
                            &bot_id,
                            session,
                            &new_title,
                        );
                        this.schedule_bot_chat_title_refresh(&host_owned, session, cx);
                    }
                    Ok(_) => {
                        this.schedule_bot_chat_title_refresh(&host_owned, session, cx);
                    }
                    Err(err) => {
                        this.notice = Some(err);
                    }
                }
                this.refresh_bots_for_host(&host_owned, true, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn schedule_bot_chat_title_refresh(
        &mut self,
        host: &HostId,
        session: SessionId,
        cx: &mut Context<Self>,
    ) {
        let host_owned = host.clone();
        let key = (host_owned.clone(), session);
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(4)).await;
            if this
                .update(cx, |this, cx| {
                    this.refresh_bots_for_host(&host_owned, true, cx);
                })
                .is_err()
            {
                return;
            }
            cx.background_executor().timer(Duration::from_secs(6)).await;
            this.update(cx, |this, cx| {
                this.bot_ui
                    .title_refresh_tasks
                    .remove(&(host_owned.clone(), session));
                this.refresh_bots_for_host(&host_owned, true, cx);
            })
            .ok();
        });
        self.bot_ui.title_refresh_tasks.insert(key, task);
    }

    pub(crate) fn update_cached_bot_chat_label(
        &mut self,
        host: &HostId,
        bot_id: &BotId,
        session: SessionId,
        label: &str,
    ) {
        for bot in &mut self.sidebar_bots {
            if &bot.host == host && &bot.id == bot_id {
                for summary in &mut bot.sessions {
                    if summary.session_id == session {
                        label.clone_into(&mut summary.label);
                    }
                }
            }
        }
        if let Some(entry) = self.bot_ui.hosts.get_mut(host) {
            for bot in &mut entry.snapshot.bots {
                if &bot.id == bot_id {
                    for summary in &mut bot.sessions {
                        if summary.session_id == session {
                            label.clone_into(&mut summary.label);
                        }
                    }
                }
            }
        }
        for ((cached_host, _), bot) in &mut self.chat.cached_bots {
            if cached_host == host && &bot.id == bot_id {
                for summary in &mut bot.sessions {
                    if summary.session_id == session {
                        label.clone_into(&mut summary.label);
                    }
                }
            }
        }
    }

    /// Orca "Delete chat": closes any open panes/tabs, hides the row optimistically, and stops the
    /// bot session via the shared `delete_bot_chat_on` path (`CHAT-10`).
    pub(super) fn stop_bot_chat_on(
        &mut self,
        host: &krill_app_core::hosts::HostId,
        bot_id: krill_proto::bots::BotId,
        session_id: SessionId,
        cx: &mut Context<Self>,
    ) {
        self.delete_bot_chat_on(host, bot_id, session_id, cx);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BotChatMenuAction {
    Open,
    Restart,
    Rename,
    RegenerateTitle,
    Delete,
}

pub(super) const fn bot_chat_menu_actions(
    home: bool,
    can_regenerate_title: bool,
) -> &'static [BotChatMenuAction] {
    if home {
        &[BotChatMenuAction::Open, BotChatMenuAction::Restart]
    } else if can_regenerate_title {
        &[
            BotChatMenuAction::Open,
            BotChatMenuAction::Restart,
            BotChatMenuAction::Rename,
            BotChatMenuAction::RegenerateTitle,
            BotChatMenuAction::Delete,
        ]
    } else {
        &[
            BotChatMenuAction::Open,
            BotChatMenuAction::Restart,
            BotChatMenuAction::Rename,
            BotChatMenuAction::Delete,
        ]
    }
}

/// Orca `BotChatMenuItems`: shared by right-click context menu and hover `⋯` dropdown.
#[expect(clippy::too_many_arguments, reason = "shared chat row menu builder")]
fn bot_chat_menu(
    mut menu: PopupMenu,
    this: &gpui::WeakEntity<Shell>,
    host: &krill_app_core::hosts::HostId,
    bot_id: &krill_proto::bots::BotId,
    session: SessionId,
    home: bool,
    can_regenerate_title: bool,
    bot_paused: bool,
    current_title: &SharedString,
) -> PopupMenu {
    for &action in bot_chat_menu_actions(home, can_regenerate_title) {
        match action {
            BotChatMenuAction::Open => {
                let open_this = this.clone();
                let open_host = host.clone();
                let open_bot = bot_id.clone();
                menu = menu.item(
                    PopupMenuItem::new(text::SB_OPEN.get())
                        .icon(gpui_component::Icon::default().data(ui::icons::ARROW_UP_RIGHT_SVG))
                        .on_click(move |_, _, cx| {
                            open_this
                                .update(cx, |s, cx| {
                                    s.open_bot_session_on(&open_host, &open_bot, session, cx);
                                })
                                .ok();
                        }),
                );
            }
            BotChatMenuAction::Restart => {
                let restart_this = this.clone();
                let restart_host = host.clone();
                let restart_bot = bot_id.clone();
                menu = menu.item(
                    PopupMenuItem::new(text::SB_RESTART_SESSION.get())
                        .icon(gpui_component::Icon::default().data(ui::icons::ROTATE_CCW_SVG))
                        .disabled(bot_paused)
                        .on_click(move |_, _, cx| {
                            restart_this
                                .update(cx, |s, cx| {
                                    s.restart_bot_session_on(
                                        &restart_host,
                                        &restart_bot,
                                        Some(session),
                                        cx,
                                    );
                                })
                                .ok();
                        }),
                );
            }
            BotChatMenuAction::Rename => {
                let rename_this = this.clone();
                let rename_host = host.clone();
                let rename_bot = bot_id.clone();
                let rename_title = current_title.clone();
                menu = menu.item(
                    PopupMenuItem::new(text::SB_RENAME_CHAT.get())
                        .icon(gpui_component::Icon::default().data(ui::icons::PENCIL_SVG))
                        .on_click(move |_, window, cx| {
                            rename_this
                                .update(cx, |s, cx| {
                                    s.begin_rename_bot_chat(
                                        &rename_host,
                                        rename_bot.clone(),
                                        session,
                                        &rename_title,
                                        false,
                                        window,
                                        cx,
                                    );
                                })
                                .ok();
                        }),
                );
            }
            BotChatMenuAction::RegenerateTitle => {
                let regen_this = this.clone();
                let regen_host = host.clone();
                let regen_bot = bot_id.clone();
                menu = menu.item(
                    PopupMenuItem::new(text::SB_REGENERATE_CHAT_TITLE.get())
                        .icon(gpui_component::Icon::default().data(ui::icons::ROTATE_CCW_SVG))
                        .on_click(move |_, _, cx| {
                            regen_this
                                .update(cx, |s, cx| {
                                    s.regenerate_bot_chat_title(
                                        &regen_host,
                                        regen_bot.clone(),
                                        session,
                                        cx,
                                    );
                                })
                                .ok();
                        }),
                );
            }
            BotChatMenuAction::Delete => {
                let del_this = this.clone();
                let del_host = host.clone();
                let del_bot = bot_id.clone();
                menu = menu.separator().item(
                    PopupMenuItem::new(text::SB_DELETE_CHAT.get())
                        .icon(gpui_component::Icon::default().data(ui::icons::TRASH_SVG))
                        .on_click(move |_, _, cx| {
                            del_this
                                .update(cx, |s, cx| {
                                    s.stop_bot_chat_on(&del_host, del_bot.clone(), session, cx);
                                })
                                .ok();
                        }),
                );
            }
        }
    }
    menu
}

/// Orca `BotChatPaging`'s links.
fn link(
    id: String,
    sel: String,
    label: String,
    p: &'static ui::Palette,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(SharedString::from(id))
        .debug_selector(move || sel.clone())
        .cursor_pointer()
        .whitespace_nowrap()
        .hover(|d| d.text_color(p.foreground))
        .child(label)
}
