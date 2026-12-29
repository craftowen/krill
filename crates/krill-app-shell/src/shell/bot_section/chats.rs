// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! Bot chat rename, title regeneration, and stop/delete actions shared by the right panel archive.
//! Sidebar bot rows no longer expand a sub-chat tree (single chat per bot).

use std::time::Duration;

use gpui::{AppContext as _, Context, Window};
use gpui_component::input::{InputEvent, InputState};
use krill_app_core::hosts::HostId;
use krill_app_core::i18n::catalog::bots as text;
use krill_proto::SessionId;
use krill_proto::bots::{BotId, BotRpcRequest, BotRpcResponse};

use super::Shell;

impl Shell {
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
    #[cfg(all(test, unix))]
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

#[cfg(all(test, unix))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BotChatMenuAction {
    Open,
    Restart,
    Rename,
    RegenerateTitle,
    Delete,
}

#[cfg(all(test, unix))]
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
