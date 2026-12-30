//! Collapsible sidebar bot & group folder rows, create/rename/delete dialogs, and move-to-folder menus.

use gpui::{
    AnyElement, Context, FontWeight, KeyDownEvent, MouseButton, SharedString, Window, div,
    prelude::*, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_component::{IconName, Sizable as _};
use krill_app_core::hosts::HostId;
use krill_app_core::i18n::catalog::bots as text;
use krill_app_core::ui;
use krill_bots_ui::bots::rpc::{create_bot_folder, delete_bot_folder, update_bot_folder};
use krill_bots_ui::bots::sidebar_view::{ArrangedFolder, BotSidebarView};
use krill_proto::bots::{BotFolder, BotId, FieldPatch};

use super::{FolderPendingMember, Shell, SidebarFolder};

impl Shell {
    /// Renders one collapsible folder header row above its indented members.
    pub(super) fn render_folder_row(
        &self,
        folder: &SidebarFolder,
        arranged: &ArrangedFolder,
        p: &'static ui::Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let host = folder.host.clone();
        let fid = folder.folder.id.clone();
        let folder_sel = format!("bot-folder-row-{fid}");
        let folder_elem_id = if host.is_local() {
            folder_sel.clone()
        } else {
            format!("bot-folder-row-{}-{fid}", host.as_key())
        };
        let renaming = self
            .bot_ui
            .renaming_folder
            .as_ref()
            .filter(|(h, id, _, _)| *h == host && id == &fid)
            .map(|(_, _, input, _)| input.clone());
        let is_renaming = renaming.is_some();
        let collapsed = arranged.collapsed;
        let chevron = if collapsed {
            IconName::ChevronRight
        } else {
            IconName::ChevronDown
        };
        let toggle_label: SharedString = if collapsed {
            text::SB_FOLDER_UNFOLD
                .format(&[("name", &folder.folder.name)])
                .into()
        } else {
            text::SB_FOLDER_FOLD
                .format(&[("name", &folder.folder.name)])
                .into()
        };
        let name_el: AnyElement = match renaming {
            Some(input) => {
                let esc_input = input.clone();
                let rename_sel = format!("bot-folder-row-rename-{fid}");
                div()
                    .id(SharedString::from(rename_sel.clone()))
                    .debug_selector(move || rename_sel.clone())
                    .flex_1()
                    .min_w_0()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .capture_key_down(cx.listener(move |this, e: &KeyDownEvent, window, cx| {
                        if e.keystroke.key == "escape" && !e.keystroke.modifiers.modified() {
                            let composing = esc_input.update(cx, |s, cx| {
                                gpui::EntityInputHandler::marked_text_range(s, window, cx).is_some()
                            });
                            if !composing {
                                cx.stop_propagation();
                                window.prevent_default();
                                this.bot_ui.renaming_folder = None;
                                this.focus.focus(window, cx);
                                cx.notify();
                            }
                        }
                    }))
                    .child(Input::new(&input).xsmall().appearance(false))
                    .into_any_element()
            }
            None => div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(ui::TEXT_XS)
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.foreground)
                .child(folder.folder.name.clone())
                .into_any_element(),
        };
        let click_host = host.clone();
        let click_fid = fid.clone();
        let show_unread_dot = arranged.unread && arranged.attention_count == 0 && collapsed;
        div()
            .id(SharedString::from(folder_elem_id))
            .debug_selector(move || folder_sel.clone())
            .role(gpui::Role::Button)
            .aria_label(toggle_label)
            .aria_expanded(!collapsed)
            .flex_shrink_0()
            .w_full()
            .h(px(26.))
            .px_1p5()
            .rounded(ui::RADIUS_SM)
            .cursor_pointer()
            .flex()
            .items_center()
            .gap_1p5()
            .hover(|d| d.bg(p.worktree_sidebar_accent))
            .on_click(cx.listener(move |this, e: &gpui::ClickEvent, window, cx| {
                if this
                    .bot_ui
                    .renaming_folder
                    .as_ref()
                    .is_some_and(|(h, id, _, _)| *h == click_host && id == &click_fid)
                {
                    return;
                }
                if e.click_count() > 1 {
                    this.start_folder_rename_on(&click_host, &click_fid, window, cx);
                } else {
                    this.toggle_folder_collapsed_on(&click_host, &click_fid, cx);
                }
            }))
            .child(
                div().flex_none().flex().items_center().child(
                    gpui_component::Icon::new(chevron)
                        .size(px(14.))
                        .text_color(p.muted_foreground),
                ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .child(ui::icons::svg_box(
                        ui::icons::FOLDER_SVG,
                        14.,
                        p.muted_foreground,
                    )),
            )
            .child(name_el)
            .when(!is_renaming, |d| {
                d.child(
                    div()
                        .flex_none()
                        .text_size(ui::TEXT_3XS)
                        .text_color(p.muted_foreground)
                        .child(arranged.visible_count.to_string()),
                )
            })
            .when(show_unread_dot, |d| {
                d.child(div().flex_none().size(px(6.)).rounded_full().bg(p.primary))
            })
            .when(arranged.attention_count > 0, |d| {
                d.child(
                    div()
                        .flex_none()
                        .min_w(px(16.))
                        .h(px(16.))
                        .px_1()
                        .rounded_full()
                        .bg(p.primary)
                        .text_color(p.primary_foreground)
                        .text_size(ui::TEXT_2XS)
                        .font_weight(FontWeight::SEMIBOLD)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(arranged.attention_count.to_string()),
                )
            })
            .context_menu(Self::folder_row_menu(folder, cx.weak_entity()))
    }

    fn folder_row_menu(
        folder: &SidebarFolder,
        this: gpui::WeakEntity<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        let host = folder.host.clone();
        let data = folder.folder.clone();
        move |menu, _, _| {
            let t_rename = this.clone();
            let t_delete = this.clone();
            let h_rename = host.clone();
            let h_delete = host.clone();
            let id_rename = data.id.clone();
            let d_delete = data.clone();
            menu.item(
                PopupMenuItem::new(text::SB_RENAME_FOLDER.get())
                    .icon(gpui_component::Icon::default().data(ui::icons::PENCIL_SVG))
                    .on_click(move |_, window, cx| {
                        t_rename
                            .update(cx, |s, cx| {
                                s.start_folder_rename_on(&h_rename, &id_rename, window, cx);
                            })
                            .ok();
                    }),
            )
            .separator()
            .item(
                PopupMenuItem::new(text::SB_DELETE_FOLDER.get())
                    .icon(gpui_component::Icon::default().data(ui::icons::TRASH_SVG))
                    .on_click(move |_, _, cx| {
                        t_delete
                            .update(cx, |s, cx| {
                                s.bot_ui.delete_folder = Some((h_delete.clone(), d_delete.clone()));
                                cx.notify();
                            })
                            .ok();
                    }),
            )
        }
    }

    /// Snapshot of all folders on `host` plus which folder currently holds `member`.
    pub(super) fn host_folders_for_menu(
        &self,
        host: &HostId,
        member: &FolderPendingMember,
    ) -> (Vec<BotFolder>, Option<String>) {
        let folders: Vec<BotFolder> = self
            .sidebar_folders
            .iter()
            .filter(|f| &f.host == host)
            .map(|f| f.folder.clone())
            .collect();
        let current = folders
            .iter()
            .find(|f| match member {
                FolderPendingMember::Bot(bot_id) => f.bot_ids.contains(bot_id),
                FolderPendingMember::Group(group_id) => f.group_ids.contains(group_id),
            })
            .map(|f| f.id.clone());
        (folders, current)
    }

    /// Shared "Move to folder" submenu appended to both bot and group context menus.
    pub(super) fn move_to_folder_submenu(
        host: HostId,
        member: FolderPendingMember,
        folders: Vec<BotFolder>,
        current_folder_id: Option<String>,
        this: gpui::WeakEntity<Self>,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenuItem {
        let sub_menu = PopupMenu::build(window, cx, move |mut sub, _, _| {
            if folders.is_empty() {
                sub = sub.item(PopupMenuItem::new(text::SB_NO_FOLDERS.get()).disabled(true));
            } else {
                for folder in &folders {
                    let is_current = current_folder_id.as_deref() == Some(folder.id.as_str());
                    let t = this.clone();
                    let h = host.clone();
                    let m = member.clone();
                    let fid = folder.id.clone();
                    let icon = if is_current {
                        gpui_component::Icon::new(IconName::Check)
                    } else {
                        gpui_component::Icon::default().data(ui::icons::FOLDER_SVG)
                    };
                    sub = sub.item(
                        PopupMenuItem::new(folder.name.clone())
                            .icon(icon)
                            .disabled(is_current)
                            .on_click(move |_, _, cx| {
                                t.update(cx, |s, cx| {
                                    s.move_member_to_folder_on(&h, &m, Some(fid.as_str()), cx);
                                })
                                .ok();
                            }),
                    );
                }
            }
            if current_folder_id.is_some() {
                let t = this.clone();
                let h = host.clone();
                let m = member.clone();
                sub = sub.separator().item(
                    PopupMenuItem::new(text::SB_REMOVE_FROM_FOLDER.get())
                        .icon(IconName::Close)
                        .on_click(move |_, _, cx| {
                            t.update(cx, |s, cx| {
                                s.move_member_to_folder_on(&h, &m, None, cx);
                            })
                            .ok();
                        }),
                );
            }
            let t_new = this.clone();
            let h_new = host.clone();
            let m_new = member.clone();
            sub.separator().item(
                PopupMenuItem::new(text::SB_NEW_FOLDER.get())
                    .icon(gpui_component::Icon::default().data(ui::icons::FOLDER_PLUS_SVG))
                    .on_click(move |_, window, cx| {
                        t_new
                            .update(cx, |s, cx| {
                                s.open_create_folder_dialog_for_member(
                                    &h_new,
                                    Some(m_new.clone()),
                                    window,
                                    cx,
                                );
                            })
                            .ok();
                    }),
            )
        });
        PopupMenuItem::submenu(text::SB_MOVE_TO_FOLDER.get(), sub_menu)
    }

    pub(super) fn toggle_folder_collapsed_on(
        &mut self,
        host: &HostId,
        folder_id: &str,
        cx: &mut Context<Self>,
    ) {
        let mut view = self.bot_view(cx);
        let next = view.toggle_folder_collapsed(host.as_key(), folder_id);
        let prev = !next;
        self.set_bot_view(view, cx);

        if let Some(f) = self
            .sidebar_folders
            .iter_mut()
            .find(|f| &f.host == host && f.folder.id == folder_id)
        {
            f.folder.collapsed = next;
        }
        if let Some(entry) = self.bot_ui.hosts.get_mut(host)
            && let Some(f) = entry.folders.iter_mut().find(|f| f.id == folder_id)
        {
            f.collapsed = next;
        }

        if let Some(rpc) = self.bot_rpc_on(host) {
            let fid = folder_id.to_owned();
            let host_owned = host.clone();
            cx.spawn(async move |this, cx| {
                let fid_bg = fid.clone();
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        update_bot_folder(
                            &rpc,
                            fid_bg,
                            None,
                            FieldPatch::Unchanged,
                            Some(next),
                            None,
                            None,
                        )
                    })
                    .await;
                if let Err(err) = res {
                    this.update(cx, |this, cx| {
                        let mut view = this.bot_view(cx);
                        if view.is_folder_collapsed(host_owned.as_key(), &fid) == next {
                            let _ = view.toggle_folder_collapsed(host_owned.as_key(), &fid);
                            this.set_bot_view(view, cx);
                        }
                        if let Some(f) = this
                            .sidebar_folders
                            .iter_mut()
                            .find(|f| f.host == host_owned && f.folder.id == fid)
                            && f.folder.collapsed == next
                        {
                            f.folder.collapsed = prev;
                        }
                        if let Some(entry) = this.bot_ui.hosts.get_mut(&host_owned)
                            && let Some(f) = entry.folders.iter_mut().find(|f| f.id == fid)
                            && f.collapsed == next
                        {
                            f.collapsed = prev;
                        }
                        this.set_error_notice(err);
                        cx.notify();
                    })
                    .ok();
                }
            })
            .detach();
        }
    }

    pub(super) fn open_create_folder_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.default_group_host() else {
            self.notice = Some(text::DAEMON_UNAVAILABLE.get().to_owned());
            cx.notify();
            return;
        };
        self.open_create_folder_dialog_for_member(&host, None, window, cx);
    }

    pub(super) fn open_create_folder_dialog_for_member(
        &mut self,
        host: &HostId,
        pending: Option<FolderPendingMember>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(text::SB_FOLDER_NAME_PLACEHOLDER.get())
        });
        let sub = cx.subscribe_in(
            &input,
            window,
            move |this, input, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter {
                    secondary: false,
                    shift: false,
                } = ev
                {
                    let composing = input.update(cx, |s, cx| {
                        gpui::EntityInputHandler::marked_text_range(s, window, cx).is_some()
                    });
                    if !composing {
                        this.submit_create_folder(cx);
                    }
                }
            },
        );
        input.update(cx, |s, cx| s.focus(window, cx));
        self.bot_ui.create_folder = Some((host.clone(), input, sub, pending));
        cx.notify();
    }

    pub(super) fn submit_create_folder(&mut self, cx: &mut Context<Self>) {
        let Some((host, input, _sub, pending)) = self.bot_ui.create_folder.take() else {
            return;
        };
        let name = input.read(cx).value().trim().to_owned();
        if name.is_empty() {
            cx.notify();
            return;
        }
        let Some(rpc) = self.bot_rpc_on(&host) else {
            self.notice = Some(text::DAEMON_UNAVAILABLE.get().to_owned());
            cx.notify();
            return;
        };
        let (bot_ids, group_ids) = match &pending {
            Some(FolderPendingMember::Bot(bot_id)) => (vec![bot_id.clone()], Vec::new()),
            Some(FolderPendingMember::Group(group_id)) => (Vec::new(), vec![group_id.clone()]),
            None => (Vec::new(), Vec::new()),
        };
        let host_owned = host.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { create_bot_folder(&rpc, name, None, bot_ids, group_ids) })
                .await;
            this.update(cx, |this, cx| {
                match res {
                    Ok(created) => {
                        let key = BotSidebarView::folder_key(host_owned.as_key(), &created.id);
                        let mut view = this.bot_view(cx);
                        if view.collapsed_folders.remove(&key) {
                            this.set_bot_view(view, cx);
                        }
                        // Ensure the created member is removed locally from any prior folder until refresh lands.
                        if let Some(member) = pending {
                            this.remove_member_locally(&host_owned, &member, Some(&created.id));
                        }
                        if let Some(entry) = this.bot_ui.hosts.get_mut(&host_owned) {
                            if let Some(existing) =
                                entry.folders.iter_mut().find(|f| f.id == created.id)
                            {
                                *existing = created.clone();
                            } else {
                                entry.folders.push(created.clone());
                            }
                        }
                        if let Some(existing) = this
                            .sidebar_folders
                            .iter_mut()
                            .find(|f| f.host == host_owned && f.folder.id == created.id)
                        {
                            existing.folder = created;
                        } else {
                            this.sidebar_folders.push(SidebarFolder {
                                host: host_owned.clone(),
                                folder: created,
                            });
                        }
                        cx.notify();
                    }
                    Err(err) => {
                        this.notice = Some(err);
                        cx.notify();
                    }
                }
                this.refresh_bots_for_host(&host_owned, true, cx);
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn render_folder_create(
        &mut self,
        input: &gpui::Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = ui::palette(cx);
        let focus = self
            .bot_ui
            .delete_focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        let card = div()
            .id("bot-folder-create-dialog")
            .debug_selector(|| "bot-folder-create-dialog".into())
            .role(gpui::Role::Dialog)
            .aria_label(text::SB_CREATE_FOLDER_TITLE.get())
            .occlude()
            .w(ui::DIALOG_WIDTH)
            .max_w((window.viewport_size().width - ui::SPACE_4 * 2.).max(px(0.)))
            .p_6()
            .rounded(ui::RADIUS_LG)
            .bg(p.popover)
            .text_color(p.popover_foreground)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .flex()
            .flex_col()
            .gap_4()
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                if e.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.bot_ui.create_folder = None;
                    cx.notify();
                }
            }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .text_size(ui::TEXT_LG)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(text::SB_CREATE_FOLDER_TITLE.get()),
            )
            .child(Input::new(input))
            .child(
                ui::controls()
                    .justify_end()
                    .child(
                        ui::ghost("bot-folder-create-cancel", text::CANCEL.get()).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.bot_ui.create_folder = None;
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        ui::primary(
                            "bot-folder-create-confirm",
                            text::SB_CREATE_FOLDER_BTN.get(),
                        )
                        .debug_selector(|| "bot-folder-create-confirm".into())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.submit_create_folder(cx);
                        })),
                    ),
            );
        ui::modal_backdrop(
            window.viewport_size(),
            div()
                .id("bot-folder-create-backdrop")
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.bot_ui.create_folder = None;
                        cx.notify();
                    }),
                )
                .child(ui::modal_focus_scope(card, &focus)),
        )
        .into_any_element()
    }

    pub(super) fn start_folder_rename_on(
        &mut self,
        host: &HostId,
        folder_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(folder) = self
            .sidebar_folders
            .iter()
            .find(|f| &f.host == host && f.folder.id == folder_id)
        else {
            return;
        };
        let initial = folder.folder.name.clone();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(initial));
        let host_sub = host.clone();
        let fid_sub = folder_id.to_owned();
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
                    let next = input.read(cx).value().trim().to_owned();
                    this.bot_ui.renaming_folder = None;
                    this.rename_folder_on(&host_sub, &fid_sub, &next, cx);
                }
                InputEvent::Blur if this.bot_ui.renaming_folder.take().is_some() => {
                    Self::defer_notify(cx);
                }
                _ => {}
            },
        );
        input.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        self.bot_ui.renaming = None;
        self.bot_ui.renaming_chat = None;
        self.bot_ui.renaming_group = None;
        self.bot_ui.renaming_folder = Some((host.clone(), folder_id.to_owned(), input, sub));
        cx.notify();
    }

    pub(super) fn rename_folder_on(
        &mut self,
        host: &HostId,
        folder_id: &str,
        new_name: &str,
        cx: &mut Context<Self>,
    ) {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            cx.notify();
            return;
        }
        let Some(rpc) = self.bot_rpc_on(host) else {
            self.notice = Some(text::DAEMON_UNAVAILABLE.get().to_owned());
            cx.notify();
            return;
        };
        let host_owned = host.clone();
        let fid = folder_id.to_owned();
        let name = trimmed.to_owned();
        let previous = self
            .sidebar_folders
            .iter_mut()
            .find(|f| f.host == host_owned && f.folder.id == fid)
            .map(|f| {
                let prev = f.folder.name.clone();
                f.folder.name.clone_from(&name);
                prev
            });
        if previous.as_deref() == Some(name.as_str()) {
            cx.notify();
            return;
        }
        if let Some(entry) = self.bot_ui.hosts.get_mut(&host_owned)
            && let Some(f) = entry.folders.iter_mut().find(|f| f.id == fid)
        {
            f.name.clone_from(&name);
        }
        let optimistic = name.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let fid_bg = fid.clone();
            let res = cx
                .background_executor()
                .spawn(async move {
                    update_bot_folder(
                        &rpc,
                        fid_bg,
                        Some(name),
                        FieldPatch::Unchanged,
                        None,
                        None,
                        None,
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                match res {
                    Ok(updated) => {
                        if let Some(f) = this
                            .sidebar_folders
                            .iter_mut()
                            .find(|f| f.host == host_owned && f.folder.id == fid)
                        {
                            f.folder = updated.clone();
                        }
                        if let Some(entry) = this.bot_ui.hosts.get_mut(&host_owned)
                            && let Some(f) = entry.folders.iter_mut().find(|f| f.id == fid)
                        {
                            *f = updated;
                        }
                    }
                    Err(err) => {
                        if let Some(prev) = previous {
                            if let Some(f) = this.sidebar_folders.iter_mut().find(|f| {
                                f.host == host_owned
                                    && f.folder.id == fid
                                    && f.folder.name == optimistic
                            }) {
                                f.folder.name.clone_from(&prev);
                            }
                            if let Some(entry) = this.bot_ui.hosts.get_mut(&host_owned)
                                && let Some(f) = entry
                                    .folders
                                    .iter_mut()
                                    .find(|f| f.id == fid && f.name == optimistic)
                            {
                                f.name = prev;
                            }
                        }
                        this.notice = Some(err);
                    }
                }
                cx.notify();
                this.refresh_bots_for_host(&host_owned, true, cx);
            })
            .ok();
        })
        .detach();
    }

    pub(in crate::shell) fn confirm_delete_folder_on(
        &mut self,
        host: &HostId,
        folder_id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(rpc) = self.bot_rpc_on(host) else {
            self.bot_ui.delete_folder = None;
            self.notice = Some(text::DAEMON_UNAVAILABLE.get().to_owned());
            cx.notify();
            return;
        };
        let host_owned = host.clone();
        self.bot_ui.delete_folder = None;
        cx.notify();
        let fid_done = folder_id.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { delete_bot_folder(&rpc, folder_id) })
                .await;
            this.update(cx, |this, cx| {
                match res {
                    Ok(()) => {
                        this.sidebar_folders
                            .retain(|f| !(f.host == host_owned && f.folder.id == fid_done));
                        if let Some(entry) = this.bot_ui.hosts.get_mut(&host_owned) {
                            entry.folders.retain(|f| f.id != fid_done);
                        }
                        let mut view = this.bot_view(cx);
                        let key = BotSidebarView::folder_key(host_owned.as_key(), &fid_done);
                        if view.collapsed_folders.remove(&key) {
                            this.set_bot_view(view, cx);
                        }
                        cx.notify();
                    }
                    Err(err) => {
                        this.notice = Some(err);
                        cx.notify();
                    }
                }
                this.refresh_bots_for_host(&host_owned, true, cx);
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn render_folder_delete(
        &mut self,
        host: &HostId,
        folder: &BotFolder,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = ui::palette(cx);
        let focus = self
            .bot_ui
            .delete_focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        if !focus.contains_focused(window, cx) {
            window.focus(&focus, cx);
        }
        let host_owned = host.clone();
        let id = folder.id.clone();
        let card = div()
            .id("bot-folder-delete-dialog")
            .debug_selector(|| "bot-folder-delete-dialog".into())
            .role(gpui::Role::AlertDialog)
            .aria_label(text::SB_DELETE_FOLDER_TITLE.format(&[("name", &folder.name)]))
            .occlude()
            .w(ui::DIALOG_WIDTH)
            .max_w((window.viewport_size().width - ui::SPACE_4 * 2.).max(px(0.)))
            .max_h((window.viewport_size().height - ui::SPACE_4 * 2.).max(px(0.)))
            .p_6()
            .rounded(ui::RADIUS_LG)
            .bg(p.popover)
            .text_color(p.popover_foreground)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .flex()
            .flex_col()
            .gap_4()
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                if e.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.bot_ui.delete_folder = None;
                    cx.notify();
                }
            }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .text_size(ui::TEXT_LG)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(text::SB_DELETE_FOLDER_TITLE.format(&[("name", &folder.name)])),
            )
            .child(
                div()
                    .text_size(ui::TEXT_SM)
                    .text_color(p.muted_foreground)
                    .child(text::SB_DELETE_FOLDER_BODY.get()),
            )
            .child(
                ui::controls()
                    .justify_end()
                    .child(
                        ui::ghost("bot-folder-delete-cancel", text::CANCEL.get()).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.bot_ui.delete_folder = None;
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        Button::new("bot-folder-delete-confirm")
                            .small()
                            .danger()
                            .label(text::SB_DELETE_FOLDER_BTN.get())
                            .debug_selector(|| "bot-folder-delete-confirm".into())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.confirm_delete_folder_on(&host_owned, id.clone(), cx);
                            })),
                    ),
            );
        ui::modal_backdrop(
            window.viewport_size(),
            div()
                .id("bot-folder-delete-backdrop")
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.bot_ui.delete_folder = None;
                        cx.notify();
                    }),
                )
                .child(ui::modal_focus_scope(card, &focus)),
        )
        .into_any_element()
    }

    fn remove_member_locally(
        &mut self,
        host: &HostId,
        member: &FolderPendingMember,
        except_folder_id: Option<&str>,
    ) {
        for f in &mut self.sidebar_folders {
            if &f.host != host || except_folder_id == Some(f.folder.id.as_str()) {
                continue;
            }
            match member {
                FolderPendingMember::Bot(bid) => f.folder.bot_ids.retain(|id| id != bid),
                FolderPendingMember::Group(gid) => f.folder.group_ids.retain(|id| id != gid),
            }
        }
        if let Some(entry) = self.bot_ui.hosts.get_mut(host) {
            for f in &mut entry.folders {
                if except_folder_id == Some(f.id.as_str()) {
                    continue;
                }
                match member {
                    FolderPendingMember::Bot(bid) => f.bot_ids.retain(|id| id != bid),
                    FolderPendingMember::Group(gid) => f.group_ids.retain(|id| id != gid),
                }
            }
        }
    }

    /// Moves a bot or group into `target_folder_id` (or removes it from all folders when `None`).
    pub(super) fn move_member_to_folder_on(
        &mut self,
        host: &HostId,
        member: &FolderPendingMember,
        target_folder_id: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        type FolderMemberPatch = (String, Option<Vec<BotId>>, Option<Vec<String>>);

        let Some(rpc) = self.bot_rpc_on(host) else {
            self.notice = Some(text::DAEMON_UNAVAILABLE.get().to_owned());
            cx.notify();
            return;
        };
        let host_owned = host.clone();
        // Capture updates needed for previous folder(s) and the target folder.
        let mut removals: Vec<FolderMemberPatch> = Vec::new();
        let mut target_patch: Option<FolderMemberPatch> = None;

        for sf in self.sidebar_folders.iter().filter(|f| f.host == host_owned) {
            let is_target = target_folder_id == Some(sf.folder.id.as_str());
            match member {
                FolderPendingMember::Bot(bid) => {
                    let has = sf.folder.bot_ids.contains(bid);
                    if is_target && !has {
                        let mut next = sf.folder.bot_ids.clone();
                        next.push(bid.clone());
                        target_patch = Some((sf.folder.id.clone(), Some(next), None));
                    } else if !is_target && has {
                        let mut next = sf.folder.bot_ids.clone();
                        next.retain(|id| id != bid);
                        removals.push((sf.folder.id.clone(), Some(next), None));
                    }
                }
                FolderPendingMember::Group(gid) => {
                    let has = sf.folder.group_ids.contains(gid);
                    if is_target && !has {
                        let mut next = sf.folder.group_ids.clone();
                        next.push(gid.clone());
                        target_patch = Some((sf.folder.id.clone(), None, Some(next)));
                    } else if !is_target && has {
                        let mut next = sf.folder.group_ids.clone();
                        next.retain(|id| id != gid);
                        removals.push((sf.folder.id.clone(), None, Some(next)));
                    }
                }
            }
        }
        if removals.is_empty() && target_patch.is_none() {
            return;
        }
        let mut rpc_patches = removals;
        if let Some(patch) = target_patch {
            rpc_patches.push(patch);
        }
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let mut last_err: Option<String> = None;
                    for (fid, bot_ids, group_ids) in rpc_patches {
                        if let Err(err) = update_bot_folder(
                            &rpc,
                            fid,
                            None,
                            FieldPatch::Unchanged,
                            None,
                            bot_ids,
                            group_ids,
                        ) {
                            last_err = Some(err);
                            break;
                        }
                    }
                    last_err
                })
                .await;
            this.update(cx, |this, cx| {
                if let Some(err) = res {
                    this.set_error_notice(err);
                    cx.notify();
                }
                this.refresh_bots_for_host(&host_owned, true, cx);
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(all(test, unix))]
mod collapse_rollback_tests {
    use std::sync::Arc;

    use gpui::TestAppContext;
    use krill_app_core::hosts::HostId;
    use krill_proto::bots::BotFolder;

    use super::super::SidebarFolder;
    use crate::shell::notifications::NoticeSeverity;
    use crate::shell::tests::{open, state_path};

    #[gpui::test]
    fn toggle_folder_collapsed_reverts_and_notifies_on_rpc_error(cx: &mut TestAppContext) {
        let (view, cx) = open(cx, state_path("folder-collapse-rollback"));
        let folder = BotFolder {
            id: "f-1".into(),
            name: "Ops".into(),
            color: None,
            collapsed: false,
            bot_ids: Vec::new(),
            group_ids: Vec::new(),
            created_at_ms: 1_000,
            updated_at_ms: 1_000,
        };
        view.update(cx, |s, cx| {
            s.bot_rpc_override = Some(Arc::new(|_| Err("folder update rejected".to_owned())));
            s.sidebar_folders = vec![SidebarFolder {
                host: HostId::Local,
                folder: folder.clone(),
            }];
            s.bot_ui.hosts.entry(HostId::Local).or_default().folders = vec![folder];
            s.toggle_folder_collapsed_on(&HostId::Local, "f-1", cx);
            assert!(
                s.bot_view(cx)
                    .is_folder_collapsed(HostId::Local.as_key(), "f-1"),
                "optimistic toggle should collapse immediately"
            );
        });
        cx.run_until_parked();
        view.read_with(cx, |s, cx| {
            assert!(
                !s.bot_view(cx)
                    .is_folder_collapsed(HostId::Local.as_key(), "f-1"),
                "RPC failure must revert optimistic collapsed state in BotSidebarView"
            );
            assert!(
                !s.sidebar_folders[0].folder.collapsed,
                "RPC failure must revert optimistic collapsed state in sidebar_folders"
            );
            assert_eq!(s.notice.as_deref(), Some("folder update rejected"));
            assert_eq!(s.notice_severity, NoticeSeverity::Error);
        });
    }
}
