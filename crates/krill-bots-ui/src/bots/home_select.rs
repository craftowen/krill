// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! Home's row selection and its batch moves: a row's checkbox (shift-click checks a range), the
//! pill at the list's foot while rows are checked (`BotItemSelectionPill`), the Cancel dialog
//! that asks why (`BotItemCancelDialog`), and Stale's "Cancel all" confirmation.

use gpui::{AnyElement, Context, FontWeight, SharedString, Window, div, prelude::*, px};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::{Disableable as _, Icon, Sizable as _};
use gpui_kit_assets::IconName;
use krill_proto::bots::{BotId, BotItem, BotItemStatus, FieldPatch, UpdateBotItemParams};

use super::home::{is_snoozed, status_icon, status_name};
use super::{View, now_unix_ms};
use crate::i18n::catalog::{bot_home as hm, bots as text};
use crate::ui;

/// Orca's `BOT_ITEM_STATUSES`, in the Move to menu's order.
const STATUSES: [BotItemStatus; 6] = BotItemStatus::ALL;

/// Checks (`on`) or unchecks a row; with `range`, every row from the last one clicked to it, in
/// the list's order.
pub(super) fn select_rows(
    selected: &mut std::collections::BTreeSet<String>,
    anchor: Option<&str>,
    order: &[String],
    uid: &str,
    on: bool,
    range: bool,
) {
    let from = anchor.and_then(|a| order.iter().position(|u| u == a));
    let to = order.iter().position(|u| u == uid);
    let uids: Vec<&String> = match (range, from, to) {
        (true, Some(from), Some(to)) => order[from.min(to)..=from.max(to)].iter().collect(),
        _ => order.iter().filter(|u| *u == uid).collect(),
    };
    for u in uids {
        if on {
            selected.insert(u.clone());
        } else {
            selected.remove(u);
        }
    }
    if !order.iter().any(|u| u == uid) {
        if on {
            selected.insert(uid.to_owned());
        } else {
            selected.remove(uid);
        }
    }
}

/// The Waiting status note dialog's state (Orca `BotItemStatusNoteDialog`, `#47308`/`#47309`).
/// Cancel happens immediately without a dialog (`#47934`); only Waiting asks what it waits on.
pub(super) struct WaitAsk {
    pub bot_id: BotId,
    pub uids: Vec<String>,
    pub titles: Vec<String>,
    pub initial_note: Option<String>,
    pub input: Option<gpui::Entity<InputState>>,
}

impl View {
    /// A row's checkbox, in place of its status glyph while hovered or while any row is checked.
    pub(super) fn render_row_checkbox(
        uid: &str,
        title: &str,
        checked: bool,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let uid = uid.to_owned();
        let sel = format!("bot-home-item-check-{uid}");
        let debug = sel.clone();
        div()
            .id(SharedString::from(sel))
            .debug_selector(move || debug.clone())
            .role(gpui::Role::CheckBox)
            .aria_label(SharedString::from(
                hm::SELECT_ROW.format(&[("title", title)]),
            ))
            .aria_toggled(if checked {
                gpui::Toggled::True
            } else {
                gpui::Toggled::False
            })
            .tab_index(0)
            .size(px(14.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .border_1()
            .border_color(if checked { p.primary } else { p.input })
            .when(checked, |d| d.bg(p.primary))
            .cursor_pointer()
            .when(checked, |d| {
                d.child(
                    Icon::new(IconName::Check)
                        .size(px(10.))
                        .text_color(p.primary_foreground),
                )
            })
            .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, _, cx| {
                cx.stop_propagation();
                let order = this.items.shown_order.clone();
                select_rows(
                    &mut this.items.selected,
                    this.items.select_anchor.as_deref(),
                    &order,
                    &uid,
                    !checked,
                    ev.modifiers().shift,
                );
                this.items.select_anchor = Some(uid.clone());
                cx.notify();
            }))
    }

    /// Orca's selection pill: "N selected · Move to · ×", floating at the list's foot.
    pub(super) fn render_selection_pill(
        &self,
        bot_id: &BotId,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let items: Vec<BotItem> = self
            .items
            .items
            .iter()
            .filter(|i| self.items.selected.contains(&i.uid))
            .cloned()
            .collect();
        if items.is_empty() {
            return None;
        }
        let count = items.len();
        let this = cx.weak_entity();
        let bot = bot_id.clone();
        let now = now_unix_ms();
        let open: Vec<String> = items
            .iter()
            .filter(|i| i.status.is_open())
            .map(|i| i.uid.clone())
            .collect();
        let any_snoozed = items.iter().any(|i| is_snoozed(i, now));
        let all: Vec<(String, String)> = items
            .iter()
            .map(|i| (i.uid.clone(), i.title.clone()))
            .collect();
        let move_to = Button::new("bot-home-pill-move")
            .debug_selector(|| "bot-home-pill-move".into())
            .ghost()
            .xsmall()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(hm::MOVE_TO.get())
                    .child(Icon::new(IconName::ChevronUp).size(px(12.))),
            )
            .dropdown_menu(move |menu, _, _| {
                let mut menu = menu.label(if count == 1 {
                    hm::MOVE_ONE.get().to_owned()
                } else {
                    hm::MOVE_MANY.format(&[("n", &count.to_string())])
                });
                let existing_wait = if items.len() == 1 {
                    items
                        .first()
                        .and_then(super::home::waiting_note)
                        .map(str::to_owned)
                } else {
                    None
                };
                let any_needs_you = items.iter().any(|i| i.status == BotItemStatus::NeedsYou);
                for status in STATUSES {
                    let (this, bot, all, existing_w) = (
                        this.clone(),
                        bot.clone(),
                        all.clone(),
                        existing_wait.clone(),
                    );
                    let name = match status {
                        BotItemStatus::Canceled => text::HM_CANCELED_ITEM.get(),
                        BotItemStatus::Waiting => text::HM_WAITING_ITEM.get(),
                        _ => status_name(status),
                    };
                    let glyph = PopupMenuItem::element(move |_, cx| {
                        let p = ui::palette(cx);
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .w(px(16.))
                                    .flex()
                                    .justify_center()
                                    .child(status_icon(status, false, false, p, cx)),
                            )
                            .child(name)
                    })
                    .disabled(status == BotItemStatus::Waiting && any_needs_you);
                    menu = menu.item(glyph.on_click(move |_, _, cx| {
                        this.update(cx, |v, cx| {
                            if status == BotItemStatus::Waiting {
                                v.ask_waiting(bot.clone(), all.clone(), existing_w.clone(), cx);
                            } else {
                                let uids: Vec<String> =
                                    all.iter().map(|(u, _)| u.clone()).collect();
                                // Orca #47934: Cancel (and every non-Waiting move) happens at once.
                                v.set_items_status(bot.clone(), &uids, status, cx);
                            }
                        })
                        .ok();
                    }));
                }
                if !open.is_empty() {
                    menu = Self::snooze_menu_for(menu.separator(), &this, &bot, &open, any_snoozed);
                }
                menu
            });
        Some(
            div()
                .debug_selector(|| "bot-home-selection-pill".into())
                .absolute()
                .bottom(px(8.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_0p5()
                        .rounded_full()
                        .border_1()
                        .border_color(p.border)
                        .bg(p.popover)
                        .py_0p5()
                        .pl_3()
                        .pr_1()
                        .text_size(ui::TEXT_XS)
                        .shadow_lg()
                        .child(
                            div()
                                .whitespace_nowrap()
                                .font_weight(FontWeight::MEDIUM)
                                .child(hm::SELECTED_COUNT.format(&[("n", &count.to_string())])),
                        )
                        .child(move_to)
                        .child(
                            Button::new("bot-home-pill-clear")
                                .debug_selector(|| "bot-home-pill-clear".into())
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::X).size(px(14.)))
                                .accessibility_label(hm::CLEAR_SELECTION.get())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.items.selected.clear();
                                    cx.notify();
                                })),
                        ),
                ),
        )
    }

    /// The snooze presets, Pick a time… and (while any is snoozed) Unsnooze, for these items.
    pub(super) fn snooze_menu_for(
        mut menu: gpui_component::menu::PopupMenu,
        this: &gpui::WeakEntity<Self>,
        bot_id: &BotId,
        uids: &[String],
        any_snoozed: bool,
    ) -> gpui_component::menu::PopupMenu {
        let now = now_unix_ms();
        for (idx, (label, at)) in super::home::snooze_presets_local(now)
            .into_iter()
            .enumerate()
        {
            let (this, bot, uids) = (this.clone(), bot_id.clone(), uids.to_vec());
            menu = menu.item(
                PopupMenuItem::new(format!(
                    "{label}  {}",
                    super::home_time::snooze_time(at, now)
                ))
                .on_click(move |_, _, cx| {
                    let fresh_now = now_unix_ms();
                    let fresh_at = super::home::snooze_presets_local(fresh_now)
                        .get(idx)
                        .map_or(at, |(_, ts)| *ts)
                        .max(fresh_now.saturating_add(60_000));
                    this.update(cx, |v, cx| {
                        v.snooze_items(bot.clone(), &uids, Some(fresh_at), cx);
                    })
                    .ok();
                }),
            );
        }
        let (pick_this, pick_bot, pick_uids) = (this.clone(), bot_id.clone(), uids.to_vec());
        menu = menu.separator().item(
            PopupMenuItem::new(hm::SNOOZE_PICK.get())
                .icon(IconName::CalendarClock)
                .on_click(move |_, window, cx| {
                    pick_this
                        .update(cx, |v, cx| {
                            v.open_snooze_pick_in(pick_bot.clone(), pick_uids.clone(), window, cx);
                        })
                        .ok();
                }),
        );
        if any_snoozed {
            let (this, bot, uids) = (this.clone(), bot_id.clone(), uids.to_vec());
            menu = menu.item(
                PopupMenuItem::new(text::HM_UNSNOOZE.get())
                    .icon(IconName::AlarmClockOff)
                    .on_click(move |_, _, cx| {
                        this.update(cx, |v, cx| v.snooze_items(bot.clone(), &uids, None, cx))
                            .ok();
                    }),
            );
        }
        menu
    }

    /// Opens the Waiting note dialog for these items (`#47308`/`#47309`).
    pub(super) fn ask_waiting(
        &mut self,
        bot_id: BotId,
        items: Vec<(String, String)>,
        initial_note: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let (uids, titles) = items.into_iter().unzip();
        self.items.cancel_ask = Some(WaitAsk {
            bot_id,
            uids,
            titles,
            initial_note,
            input: None,
        });
        cx.notify();
    }

    fn submit_wait(&mut self, cx: &mut Context<Self>) {
        if self.items.busy {
            return;
        }
        let Some(ask) = self.items.cancel_ask.as_ref() else {
            return;
        };
        let raw = ask
            .input
            .as_ref()
            .map(|i| i.read(cx).value().to_string())
            .unwrap_or_default();
        let Ok(reason) = krill_proto::bots::validate_waiting_reason(&raw) else {
            return;
        };
        let Some(ask) = self.items.cancel_ask.take() else {
            return;
        };
        self.set_items_waiting(ask.bot_id, &ask.uids, &reason, cx);
    }

    /// Marks these items as `Waiting` with a validated single-line `reason`.
    pub(super) fn set_items_waiting(
        &mut self,
        bot_id: BotId,
        uids: &[String],
        note: &str,
        cx: &mut Context<Self>,
    ) {
        let params = uids
            .iter()
            .map(|uid| UpdateBotItemParams {
                item_id: uid.clone(),
                title: None,
                description: None,
                done_means: None,
                status: Some(BotItemStatus::Waiting),
                comment: None,
                decisions: Vec::new(),
                close_note: None,
                snoozed_until_ms: FieldPatch::Unchanged,
                waiting_reason: Some(note.to_owned()),
            })
            .collect();
        self.update_items_batch(bot_id, params, cx);
    }

    /// Cancels these items with `reason` as their close note (used by Stale's "Cancel all").
    pub(super) fn cancel_items(
        &mut self,
        bot_id: BotId,
        uids: &[String],
        reason: &str,
        cx: &mut Context<Self>,
    ) {
        let params = uids
            .iter()
            .map(|uid| UpdateBotItemParams {
                item_id: uid.clone(),
                title: None,
                description: None,
                done_means: None,
                status: Some(BotItemStatus::Canceled),
                comment: None,
                decisions: Vec::new(),
                close_note: Some(reason.to_owned()),
                snoozed_until_ms: FieldPatch::Unchanged,
                waiting_reason: None,
            })
            .collect();
        self.update_items_batch(bot_id, params, cx);
    }

    /// Alias kept for `group_panel.rs` (Domain D) so the Waiting dialog renders there too.
    pub(super) fn render_cancel_ask(
        &mut self,
        p: &ui::Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.render_wait_ask(p, window, cx)
    }

    /// Orca's `BotItemStatusNoteDialog` over the window while setting Waiting (`#47308`/`#47309`).
    pub(super) fn render_wait_ask(
        &mut self,
        p: &ui::Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let ask = self.items.cancel_ask.as_mut()?;
        let initial = ask.initial_note.clone();
        let input = ask
            .input
            .get_or_insert_with(|| {
                let input = cx.new(|cx| {
                    InputState::new(window, cx).placeholder(hm::WAIT_ON_PLACEHOLDER.get())
                });
                cx.observe(&input, |_, _, cx| cx.notify()).detach();
                input.update(cx, |s, cx| {
                    if let Some(text) = initial {
                        s.set_value(text, window, cx);
                    }
                    s.focus(window, cx);
                });
                input
            })
            .clone();
        crate::i18n::sync_input_placeholder(&input, hm::WAIT_ON_PLACEHOLDER.get(), window, cx);
        let count = ask.uids.len();
        let title = if count == 1 {
            hm::WAIT_ON_TITLE_ONE
                .format(&[("title", ask.titles.first().map_or("", String::as_str))])
        } else {
            hm::WAIT_ON_TITLE_MANY.format(&[("n", &count.to_string())])
        };
        let current_val = input.read(cx).value().to_string();
        let ready = krill_proto::bots::validate_waiting_reason(&current_val).is_ok();
        let invalid_non_empty = !current_val.trim().is_empty() && !ready;
        let viewport = window.viewport_size();
        let dialog_w = px(384.).min((viewport.width - px(32.)).max(px(0.)));
        let dialog_max_h = (viewport.height - px(32.)).max(px(0.));
        let close = cx.listener(|this, _, _, cx| {
            this.items.cancel_ask = None;
            cx.notify();
        });
        let dialog = div()
            .id("bot-wait-ask")
            .debug_selector(|| "bot-wait-ask".into())
            .role(gpui::Role::Dialog)
            .aria_label(SharedString::from(title.clone()))
            .w(dialog_w)
            .max_h(dialog_max_h)
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_4()
            .p_6()
            .rounded(ui::RADIUS_LG)
            .border_1()
            .border_color(p.border)
            .bg(p.popover)
            .text_color(p.popover_foreground)
            .font_family(ui::FONT_UI)
            .shadow_lg()
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_action(
                cx.listener(|this, action: &gpui_component::input::Enter, window, cx| {
                    if !action.secondary && !action.shift && !this.input_is_composing(window, cx) {
                        this.submit_wait(cx);
                    }
                }),
            )
            .child(
                div()
                    .text_size(ui::TEXT_LG)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(Input::new(&input))
            .when(invalid_non_empty, |d| {
                d.child(
                    div()
                        .id("bot-wait-ask-error")
                        .debug_selector(|| "bot-wait-ask-error".into())
                        .role(gpui::Role::Alert)
                        .text_size(ui::TEXT_XS)
                        .text_color(p.destructive)
                        .child(text::ERR_WAIT_REASON_INVALID.format(&[(
                            "max",
                            &krill_proto::bots::BOT_ITEM_WAITING_REASON_MAX_CHARS.to_string(),
                        )])),
                )
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        ui::ghost("bot-wait-cancel", hm::WAIT_ON_CANCEL.get())
                            .small()
                            .on_click(close),
                    )
                    .child(
                        ui::primary("bot-wait-confirm", hm::WAIT_ON_CONFIRM.get())
                            .small()
                            .disabled(!ready || self.items.busy)
                            .on_click(cx.listener(|this, _, _, cx| this.submit_wait(cx))),
                    ),
            );
        let backdrop = ui::modal_focus_scope(
            div()
                .id("bot-wait-ask-backdrop")
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, window, cx| {
                    if ev.keystroke.key == "escape"
                        && !ev.keystroke.modifiers.modified()
                        && !this.input_is_composing(window, cx)
                    {
                        this.items.cancel_ask = None;
                        cx.stop_propagation();
                        cx.notify();
                    }
                }))
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.items.cancel_ask = None;
                        cx.notify();
                    }),
                )
                .child(dialog),
            &self.focus,
        );
        Some(ui::modal_backdrop(window.viewport_size(), backdrop).into_any_element())
    }

    /// Stale's "Cancel all" confirmation under its header.
    pub(super) fn render_stale_confirm(
        &self,
        bot_id: &BotId,
        stale: &[&BotItem],
        stale_days: u64,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let count = stale.len();
        let reason = hm::STALE_REASON.format(&[("n", &stale_days.to_string())]);
        let uids: Vec<String> = stale.iter().map(|i| i.uid.clone()).collect();
        let bot = bot_id.clone();
        let confirm_reason = reason.clone();
        div()
            .debug_selector(|| "bot-home-stale-confirm".into())
            .mx_1()
            .my_1()
            .flex()
            .flex_col()
            .gap_2()
            .rounded(ui::RADIUS_SM)
            .border_1()
            .border_color(p.border)
            .bg(p.popover)
            .p(px(10.))
            .text_size(ui::TEXT_XS)
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.foreground)
                    .child(if count == 1 {
                        hm::STALE_CONFIRM_ONE.get().to_owned()
                    } else {
                        hm::STALE_CONFIRM_MANY.format(&[("n", &count.to_string())])
                    }),
            )
            .child(
                div()
                    .text_color(p.muted_foreground)
                    .child(hm::STALE_CONFIRM_WHY.format(&[("reason", &reason)])),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_1()
                    .child(
                        ui::ghost("bot-home-stale-keep", hm::KEEP.get())
                            .xsmall()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.items.stale_confirm = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        ui::primary("bot-home-stale-cancel-all", hm::CANCEL_ALL.get())
                            .debug_selector(|| "bot-home-stale-cancel-all".into())
                            .xsmall()
                            .disabled(self.items.busy)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.items.busy {
                                    return;
                                }
                                this.items.stale_confirm = None;
                                this.cancel_items(bot.clone(), &uids, &confirm_reason, cx);
                            })),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shift_click_checks_the_range_from_the_anchor() {
        let order: Vec<String> = ["a", "b", "c", "d"].map(str::to_owned).to_vec();
        let mut sel = std::collections::BTreeSet::new();
        select_rows(&mut sel, None, &order, "b", true, false);
        select_rows(&mut sel, Some("b"), &order, "d", true, true);
        assert_eq!(
            sel.iter().map(String::as_str).collect::<Vec<_>>(),
            ["b", "c", "d"]
        );
        select_rows(&mut sel, Some("d"), &order, "c", false, true);
        assert_eq!(sel.iter().map(String::as_str).collect::<Vec<_>>(), ["b"]);
    }

    #[gpui::test]
    fn submit_wait_keeps_modal_open_when_busy(cx: &mut gpui::TestAppContext) {
        use krill_proto::bots::{BotConfig, BotRpcRequest, BotRpcResponse};
        use std::sync::Arc;

        let bot_id = BotId::new("bot-busy").unwrap();
        let bot = BotConfig::new(bot_id.clone(), "Busy Bot", "agy", 1_700_000_000_000).unwrap();
        let bot_rpc = bot.clone();
        let rpc: super::super::BotRpcCall = Arc::new(move |req| match req {
            BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(vec![bot_rpc.clone()])),
            _ => Ok(BotRpcResponse::Ok),
        });

        cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                let input = cx.new(|cx| {
                    let mut st = InputState::new(window, cx);
                    st.set_value("Waiting on deploy".to_owned(), window, cx);
                    st
                });
                v.items.cancel_ask = Some(WaitAsk {
                    bot_id: bot_id.clone(),
                    uids: vec!["u1".to_owned()],
                    titles: vec!["Task".to_owned()],
                    initial_note: None,
                    input: Some(input),
                });
                v.items.busy = true;
                v.submit_wait(cx);
                assert!(
                    v.items.cancel_ask.is_some(),
                    "cancel_ask must not be cleared while items.busy is true"
                );
            });
        });
    }

    #[gpui::test]
    fn wait_dialog_guards_ime_enter_modified_enter_and_ime_escape(cx: &mut gpui::TestAppContext) {
        use gpui::EntityInputHandler as _;
        use krill_proto::bots::{BotConfig, BotRpcRequest, BotRpcResponse};
        use std::sync::{Arc, Mutex};

        let bot_id = BotId::new("bot-wait-ime").unwrap();
        let bot = BotConfig::new(bot_id.clone(), "Wait Bot", "agy", 1_700_000_000_000).unwrap();
        let bot_rpc = bot.clone();
        let updates = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&updates);
        let rpc: super::super::BotRpcCall = Arc::new(move |req| match req {
            BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(vec![bot_rpc.clone()])),
            BotRpcRequest::UpdateItem(params) => {
                seen.lock().unwrap().push(params.as_ref().clone());
                Ok(BotRpcResponse::Ok)
            }
            _ => Ok(BotRpcResponse::Ok),
        });

        cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
        vcx.run_until_parked();

        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.show_in_panel(&bot_id, super::super::DetailTab::Items, cx);
                v.ask_waiting(
                    bot_id.clone(),
                    vec![("u1".to_owned(), "Task".to_owned())],
                    None,
                    cx,
                );
            });
        });
        vcx.run_until_parked();

        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                let input = v
                    .items
                    .cancel_ask
                    .as_ref()
                    .and_then(|a| a.input.as_ref())
                    .expect("wait dialog input mounted")
                    .clone();
                input.update(cx, |st, cx| {
                    st.focus(window, cx);
                    st.set_value("reason ".to_owned(), window, cx);
                    st.replace_and_mark_text_in_range(None, "한", None, window, cx);
                });
                assert!(v.input_is_composing(window, cx));
            });
        });
        vcx.run_until_parked();

        // Enter during IME composition must not submit or close the dialog.
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        assert!(updates.lock().unwrap().is_empty());
        view.read_with(vcx, |v, _| assert!(v.items.cancel_ask.is_some()));

        // Escape during IME composition must only unmark preedit, keeping the dialog open.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        view.read_with(vcx, |v, _| assert!(v.items.cancel_ask.is_some()));
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                assert!(
                    !v.input_is_composing(window, cx),
                    "Escape during IME composition must unmark preedit"
                );
            });
        });

        // Modified Enter chords must not submit the dialog.
        for key in ["shift-enter", "secondary-shift-enter", "secondary-enter"] {
            vcx.simulate_keystrokes(key);
            vcx.run_until_parked();
            assert!(
                updates.lock().unwrap().is_empty(),
                "{key} must not submit Waiting note dialog"
            );
            view.read_with(vcx, |v, _| assert!(v.items.cancel_ask.is_some()));
        }

        // Plain Enter after composition ends submits the waiting note and closes the dialog.
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        view.read_with(vcx, |v, _| assert!(v.items.cancel_ask.is_none()));
        let recorded = updates.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].status, Some(BotItemStatus::Waiting));
        assert_eq!(recorded[0].waiting_reason.as_deref(), Some("reason 한"));
    }
}
