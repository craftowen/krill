// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License):
// src/renderer/src/components/settings/bots/BotSoulEditor.tsx, BotMemoryPanel.tsx,
// BotMemoryList.tsx, BotMemoryHistory.tsx, bots/settings-view/BotMemoryTopicFiles.tsx and
// shared/bots/bot-memory-history-copy.ts.
//! Settings › Soul (SOUL.md read or edit), Settings › Memory (what it knows, its History and
//! topic files) and Krill's Settings › Scheduled tasks.

use gpui::{
    AnyElement, AppContext as _, Context, FontWeight, InteractiveElement as _, IntoElement as _,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px, relative,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState, Textarea};
use gpui_component::{ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _};
use krill_proto::bots::{
    BOT_MEMORY_INDEX_LINE_CAP, BotConfig, BotMemoryHistoryEntry, append_memory_fact,
    count_memory_lines, parse_memory_facts,
};

use crate::i18n::catalog::bot_settings_ux as ux;
use crate::i18n::catalog::bots as text;
use crate::ui;

use super::View;
use super::settings_root::{Open, Row, row_switch};

const SOUL_FILE: &str = "SOUL.md";

/// Orca's `BotMemoryHistoryKind`: the row's mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HistoryKind {
    TidyUp,
    Undo,
    Edit,
    Forget,
    Add,
}

pub(super) fn history_kind(e: &BotMemoryHistoryEntry) -> HistoryKind {
    if e.actor == "system:tidy" || e.action == "tidy" {
        HistoryKind::TidyUp
    } else if e.action.contains("undo") {
        HistoryKind::Undo
    } else if !e.added.is_empty() && !e.removed.is_empty() {
        HistoryKind::Edit
    } else if e.removed.is_empty() {
        HistoryKind::Add
    } else {
        HistoryKind::Forget
    }
}

fn line_text(line: &str) -> String {
    parse_memory_facts(line).first().map_or_else(
        || line.trim().trim_start_matches(['-', '*']).trim().to_owned(),
        |f| f.text.clone(),
    )
}

/// What changed, in a few words (Orca's `botMemoryHistorySummary`).
pub(super) fn history_summary(e: &BotMemoryHistoryEntry) -> String {
    let (added, removed) = (&e.added, &e.removed);
    let n = |n: usize| n.to_string();
    if history_kind(e) == HistoryKind::TidyUp {
        return text::SV_HIST_TIDIED.format(&[("n", &n(added.len() + removed.len()))]);
    }
    match (added.as_slice(), removed.as_slice()) {
        ([one], []) => text::SV_HIST_ADDED.format(&[("fact", &line_text(one))]),
        ([one], [_]) => text::SV_HIST_EDITED.format(&[("fact", &line_text(one))]),
        ([], [one]) => text::SV_HIST_FORGOT.format(&[("fact", &line_text(one))]),
        (a, []) => text::SV_HIST_ADDED_MANY.format(&[("n", &n(a.len()))]),
        ([], r) => text::SV_HIST_FORGOT_MANY.format(&[("n", &n(r.len()))]),
        (a, r) => text::SV_HIST_CHANGED_MANY.format(&[("n", &n(a.len() + r.len()))]),
    }
}

/// Who made it (Orca's `botMemoryHistoryAuthor`).
fn history_author(e: &BotMemoryHistoryEntry) -> String {
    let author = match history_kind(e) {
        HistoryKind::TidyUp => text::SV_HIST_BY_TIDY.get(),
        HistoryKind::Undo => text::SV_HIST_BY_UNDO.get(),
        _ if e.actor == "owner" => text::SV_HIST_BY_OWNER.get(),
        _ => text::SV_HIST_BY_CHAT.get(),
    };
    if e.undoable || e.undone {
        author.to_owned()
    } else {
        text::SV_HIST_SECRET.format(&[("author", author)])
    }
}

/// "Today", "Yesterday", then the date, on this computer's clock.
fn day_label(at_ms: u64, now_ms: u64) -> String {
    let day = |ms: u64| {
        crate::local_time::format_timestamp(i64::try_from(ms / 1_000).unwrap_or(0))
            .map(|s| s.chars().take(10).collect::<String>())
    };
    let (d, today) = (day(at_ms), day(now_ms));
    if d == today {
        text::SV_TODAY.get().to_owned()
    } else if d == day(now_ms.saturating_sub(86_400_000)) {
        text::SV_YESTERDAY.get().to_owned()
    } else {
        d.map(|d| super::settings_pages::short_date(&d))
            .unwrap_or_default()
    }
}

fn clock(at_ms: u64) -> String {
    crate::local_time::format_clock(i64::try_from(at_ms / 1_000).unwrap_or(0)).unwrap_or_default()
}

impl View {
    pub(super) fn render_soul_page(
        &mut self,
        bot: &BotConfig,
        p: &ui::Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        self.ensure_soul_inputs(bot, window, cx);
        let draft = self.soul_memory.soul_input.as_ref().map_or_else(
            || self.soul_memory.soul_loaded.clone(),
            |i| i.read(cx).value().to_string(),
        );
        let dirty = draft != self.soul_memory.soul_loaded;
        let editing = self
            .settings
            .soul_editing
            .unwrap_or_else(|| self.soul_memory.soul_loaded.trim().is_empty());
        let saving = self.soul_memory.busy;
        let status: AnyElement = if saving {
            text::SV_SAVING.get().into_any_element()
        } else if dirty {
            text::SV_UNSAVED.get().into_any_element()
        } else {
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(Icon::new(IconName::Check).size(px(12.)))
                .child(text::SV_SAVED.get())
                .into_any_element()
        };
        let save_bot = bot.id.clone();
        let dark = cx.theme().mode.is_dark();
        let active_pill_bg = if dark {
            p.foreground.opacity(0.14)
        } else {
            p.background
        };
        let mode_tab = |id: &'static str, label: &'static str, on: bool| {
            div()
                .id(id)
                .debug_selector(move || id.into())
                .role(gpui::Role::Tab)
                .tab_index(0)
                .focus_visible(|d| d.border_1().border_color(p.ring))
                .h(px(24.))
                .px(px(10.))
                .flex()
                .items_center()
                .rounded(px(5.))
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .map(|d| {
                    if on {
                        d.bg(active_pill_bg).text_color(p.foreground)
                    } else {
                        d.text_color(p.muted_foreground)
                            .hover(|d| d.text_color(p.foreground))
                    }
                })
                .child(label)
        };
        let header = div()
            .h(px(40.))
            .flex_none()
            .px_3()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .border_b_1()
            .border_color(p.border.opacity(0.6))
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .truncate()
                            .font_family(ui::FONT_MONO)
                            .text_size(ui::TEXT_SM)
                            .text_color(p.foreground.opacity(0.85))
                            .child(SOUL_FILE),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(ui::TEXT_XS)
                            .text_color(p.muted_foreground)
                            .child(status),
                    ),
            )
            .child(
                div()
                    .h(px(28.))
                    .p(px(2.))
                    .flex()
                    .items_center()
                    .rounded(ui::RADIUS_SM)
                    .bg(p.foreground.opacity(0.06))
                    .text_size(ui::TEXT_XS)
                    .child(
                        mode_tab("bot-soul-read", text::SV_SOUL_READ.get(), !editing).on_click(
                            cx.listener(move |this, _, _, cx| {
                                // Leaving Edit saves, as Orca's editor does on Read and blur.
                                let mut can_leave = true;
                                if let Some(i) = &this.soul_memory.soul_input {
                                    let draft = i.read(cx).value().to_string();
                                    if draft != this.soul_memory.soul_loaded {
                                        let already_saving_same = this.soul_memory.busy
                                            && this.soul_memory.saving_soul_content.as_deref()
                                                == Some(draft.as_str());
                                        if !already_saving_same {
                                            can_leave =
                                                this.try_save_soul(save_bot.clone(), draft, cx);
                                        }
                                    }
                                }
                                if can_leave {
                                    this.settings.soul_editing = Some(false);
                                }
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        mode_tab("bot-soul-edit", text::SV_SOUL_EDIT.get(), editing).on_click(
                            cx.listener(|this, _, window, cx| {
                                this.settings.soul_editing = Some(true);
                                if let Some(i) = &this.soul_memory.soul_input {
                                    i.update(cx, |s, cx| s.focus(window, cx));
                                }
                                cx.notify();
                            }),
                        ),
                    ),
            );
        let body: AnyElement = if editing {
            div()
                .flex_1()
                .min_h_0()
                .px_4()
                .py(px(14.))
                .flex()
                .children(self.soul_memory.soul_input.as_ref().map(|i| {
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Textarea::new(i).appearance(false))
                }))
                .into_any_element()
        } else {
            div()
                .id("bot-soul-preview")
                .debug_selector(|| "bot-soul-preview".into())
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px_4()
                .py_4()
                .text_size(ui::TEXT_MD)
                .line_height(relative(1.55))
                .text_color(p.foreground)
                .whitespace_normal()
                .on_mouse_down(gpui::MouseButton::Left, |ev, _, cx| {
                    if ev.click_count < 2 {
                        cx.propagate();
                    }
                })
                .on_click(cx.listener(|this, ev: &gpui::ClickEvent, window, cx| {
                    if ev.click_count() >= 2 {
                        this.settings.soul_editing = Some(true);
                        if let Some(i) = &this.soul_memory.soul_input {
                            i.update(cx, |s, cx| s.focus(window, cx));
                        }
                        cx.notify();
                    }
                }))
                .children(draft.lines().map(|line| {
                    let t = line.trim_start();
                    if let Some(h) = t.strip_prefix("# ") {
                        div()
                            .pt_1()
                            .text_size(ui::TEXT_XL)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(h.to_owned())
                    } else if let Some(h) = t.strip_prefix("## ").or_else(|| t.strip_prefix("### "))
                    {
                        div()
                            .pt_2()
                            .text_size(ui::TEXT_LG)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(h.to_owned())
                    } else if line.trim().is_empty() {
                        div().h(px(8.))
                    } else {
                        div().child(line.to_owned())
                    }
                }))
                .into_any_element()
        };
        let lines = if draft.is_empty() {
            0
        } else {
            draft.split('\n').count()
        };
        let words = draft.split_whitespace().count();
        let footer = div()
            .h(px(32.))
            .flex_none()
            .px_3()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .border_t_1()
            .border_color(p.border.opacity(0.6))
            .text_size(ui::TEXT_XS)
            .text_color(p.muted_foreground)
            .child(
                div().flex_none().child(
                    text::SV_SOUL_STATS
                        .format(&[("lines", &lines.to_string()), ("words", &words.to_string())]),
                ),
            )
            .when(!editing, |d| {
                d.child(div().min_w_0().truncate().child(text::SV_SOUL_HINT.get()))
            });
        let card = div()
            .id("bot-soul-card")
            .debug_selector(|| "bot-soul-card".into())
            .flex_1()
            .min_h(px(360.))
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(ui::RADIUS_LG)
            .map(|d| {
                if editing {
                    d.border_1().border_color(p.border).bg(p.background)
                } else {
                    d.bg(p.foreground.opacity(0.035))
                }
            })
            .child(header)
            .child(body)
            .child(footer);
        Self::settings_screen("bot-settings-soul-page").child(card)
    }

    fn ensure_soul_inputs(&mut self, bot: &BotConfig, window: &mut Window, cx: &mut Context<Self>) {
        // Always delegate so pending SYNC_SOUL / SYNC_MEMORY / SYNC_TOPIC flags are
        // applied even after the inputs have already been created.
        self.ensure_soul_memory_inputs(bot, window, cx);
    }

    fn ensure_memory_add_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(input) = self.settings.memory_add_input.clone() {
            crate::i18n::sync_input_placeholder(
                &input,
                text::SV_MEMORY_ADD_PLACEHOLDER.get(),
                window,
                cx,
            );
            return;
        }
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(text::SV_MEMORY_ADD_PLACEHOLDER.get())
        });
        self.settings.memory_add_sub =
            Some(
                cx.subscribe_in(&input, window, |this, ent, ev: &InputEvent, window, cx| {
                    if matches!(
                        ev,
                        InputEvent::PressEnter {
                            secondary: false,
                            shift: false,
                        }
                    ) && !crate::jump::entity_input_is_composing(ent, window, cx)
                    {
                        let typed = ent.read(cx).value().trim().to_owned();
                        let _ = this.remember_fact(&typed, cx);
                    }
                    if matches!(ev, InputEvent::Change) {
                        cx.notify();
                    }
                }),
            );
        self.settings.memory_add_input = Some(input);
    }

    /// Quick-add: one new fact at the top of MEMORY.md, dated today.
    /// Preserves `memory_add_input` until the async save returns `Ok` (`BOT-21`).
    fn remember_fact(&mut self, typed: &str, cx: &mut Context<Self>) -> bool {
        let Some(bot_id) = self.selected_bot_id.clone() else {
            return false;
        };
        if typed.is_empty() || self.soul_memory.busy || !self.soul_memory.is_memory_loaded(&bot_id)
        {
            return false;
        }
        let today = crate::local_time::format_timestamp(
            i64::try_from(super::now_unix_ms() / 1_000).unwrap_or(0),
        )
        .map(|s| s.chars().take(10).collect::<String>());
        let next = append_memory_fact(
            &self.soul_memory.memory_loaded,
            typed,
            today.as_deref(),
            None,
        );
        self.save_memory_with_clear_quick_add(bot_id, next, cx)
    }

    pub(super) fn render_memory_page(
        &mut self,
        bot: &BotConfig,
        p: &ui::Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        self.ensure_soul_inputs(bot, window, cx);
        self.ensure_memory_add_input(window, cx);
        let facts = parse_memory_facts(&self.soul_memory.memory_loaded);
        let history = self.settings.memory_history_tab;
        let dark = cx.theme().mode.is_dark();
        let active_pill_bg = if dark {
            p.foreground.opacity(0.14)
        } else {
            p.background
        };
        let tab = |id: &'static str, on: bool| {
            div()
                .id(id)
                .debug_selector(move || id.into())
                .role(gpui::Role::Tab)
                .tab_index(0)
                .focus_visible(|d| d.border_1().border_color(p.ring))
                .flex_1()
                .h(px(24.))
                .flex()
                .items_center()
                .justify_center()
                .gap_1()
                .rounded(px(5.))
                .text_size(ui::TEXT_SM)
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .map(|d| {
                    if on {
                        d.bg(active_pill_bg).text_color(p.foreground)
                    } else {
                        d.text_color(p.muted_foreground)
                            .hover(|d| d.text_color(p.foreground))
                    }
                })
        };
        let tabs = div()
            .w_full()
            .h(px(28.))
            .p(px(2.))
            .flex()
            .rounded(ui::RADIUS_SM)
            .bg(p.foreground.opacity(0.06))
            .child(
                tab("bot-memory-tab-facts", !history)
                    .child(text::SV_MEMORY_FACTS.get())
                    .when(!facts.is_empty(), |d| {
                        d.child(
                            div()
                                .px(px(6.))
                                .rounded_full()
                                .bg(p.foreground.opacity(0.08))
                                .text_size(ui::TEXT_3XS)
                                .text_color(p.muted_foreground)
                                .child(facts.len().to_string()),
                        )
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.settings.memory_history_tab = false;
                        cx.notify();
                    })),
            )
            .child(
                tab("bot-memory-tab-history", history)
                    .child(text::SV_MEMORY_HISTORY.get())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.settings.memory_history_tab = true;
                        cx.notify();
                    })),
            );
        let screen = Self::settings_screen("bot-settings-memory-page").child(tabs);
        if history {
            return screen.child(self.render_memory_history(bot, p, cx));
        }
        screen
            .child(self.render_memory_facts(bot, p, cx))
            .children(self.render_topic_files(bot, p, cx))
    }

    fn render_memory_facts(
        &self,
        bot: &BotConfig,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let typed = self
            .settings
            .memory_add_input
            .as_ref()
            .map(|i| i.read(cx).value().trim().to_owned())
            .unwrap_or_default();
        let quick_add = div()
            .h(px(36.))
            .px_3()
            .flex()
            .items_center()
            .gap_2()
            .rounded(ui::RADIUS_MD)
            .border_1()
            .border_color(p.border)
            .bg(p.background)
            .child(
                Icon::new(IconName::Plus)
                    .size(px(ui::ICON_MD))
                    .text_color(p.muted_foreground),
            )
            .children(self.settings.memory_add_input.as_ref().map(|i| {
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(i).appearance(false).small())
            }))
            .when(!typed.is_empty(), |d| {
                d.child(
                    ui::primary("bot-memory-add-save", text::SV_SAVE.get())
                        .xsmall()
                        .disabled(
                            self.soul_memory.busy || !self.soul_memory.is_memory_loaded(&bot.id),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let _ = this.remember_fact(&typed, cx);
                        })),
                )
            });

        let lines = count_memory_lines(&self.soul_memory.memory_loaded);
        #[expect(
            clippy::cast_precision_loss,
            reason = "line counts stay far below f32's exact range"
        )]
        let pct = (lines as f32 / BOT_MEMORY_INDEX_LINE_CAP as f32).min(1.0);
        let title = div()
            .font_family(ui::FONT_MONO)
            .text_size(ui::TEXT_2XS)
            .child(text::SV_MEMORY_FILE.get())
            .into_any_element();
        let action = div()
            .flex()
            .items_center()
            .gap_2()
            .text_size(ui::TEXT_2XS)
            .text_color(p.muted_foreground)
            .child(text::SV_MEMORY_LINES.format(&[
                ("n", &lines.to_string()),
                ("cap", &BOT_MEMORY_INDEX_LINE_CAP.to_string()),
            ]))
            .child(
                div()
                    .h(px(4.))
                    .w(px(40.))
                    .overflow_hidden()
                    .rounded_full()
                    .bg(p.foreground.opacity(0.1))
                    .child(
                        div()
                            .h_full()
                            .w(relative(pct))
                            .rounded_full()
                            .bg(p.foreground.opacity(0.6)),
                    ),
            )
            .into_any_element();

        let facts = parse_memory_facts(&self.soul_memory.memory_loaded);
        let mut card = div()
            .w_full()
            .rounded(ui::RADIUS_LG)
            .overflow_hidden()
            .bg(p.foreground.opacity(0.035))
            .flex()
            .flex_col();
        if facts.is_empty() {
            card = card.child(
                div()
                    .px_3()
                    .py_3()
                    .text_size(ui::TEXT_SM)
                    .text_color(p.muted_foreground)
                    .child(text::SV_MEMORY_EMPTY.get()),
            );
        }
        for (i, fact) in facts.into_iter().enumerate() {
            if i > 0 {
                card = card.child(div().pl_3().child(div().h(px(1.)).bg(p.border)));
            }
            let editing = self
                .soul_memory
                .editing_fact
                .as_ref()
                .is_some_and(|(row_idx, orig)| *row_idx == i && orig == &fact.text);
            if editing && let Some(input) = &self.soul_memory.fact_edit_input {
                let save_bot = bot.id.clone();
                let old = fact.text.clone();
                let read = input.clone();
                card = card.child(
                    div()
                        .id(SharedString::from(format!("bot-memory-edit-row-{i}")))
                        .p(px(10.))
                        .flex()
                        .flex_col()
                        .gap_2()
                        .bg(p.background.opacity(0.8))
                        .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, window, cx| {
                            if ev.keystroke.key == "escape"
                                && !ev.keystroke.modifiers.modified()
                                && !this.soul_memory.input_is_composing(window, cx)
                            {
                                this.soul_memory.editing_fact = None;
                                cx.stop_propagation();
                                cx.notify();
                            }
                        }))
                        .child(Input::new(input).small())
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap_1()
                                .child(
                                    ui::ghost(
                                        SharedString::from(format!("bot-memory-edit-cancel-{i}")),
                                        text::CANCEL.get(),
                                    )
                                    .debug_selector(move || format!("bot-memory-edit-cancel-{i}"))
                                    .xsmall()
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.soul_memory.editing_fact = None;
                                            cx.notify();
                                        },
                                    )),
                                )
                                .child(
                                    ui::primary(
                                        SharedString::from(format!("bot-memory-edit-save-{i}")),
                                        text::SV_SAVE.get(),
                                    )
                                    .debug_selector(move || format!("bot-memory-edit-save-{i}"))
                                    .xsmall()
                                    .disabled(self.soul_memory.busy)
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            let val = read.read(cx).value().to_string();
                                            this.edit_memory_fact(
                                                save_bot.clone(),
                                                old.clone(),
                                                &val,
                                                cx,
                                            );
                                        },
                                    )),
                                ),
                        ),
                );
                continue;
            }
            let meta: Vec<String> = fact
                .date
                .iter()
                .map(|d| super::settings_pages::short_date(d))
                .chain(
                    fact.source
                        .iter()
                        .map(|s| text::SV_MEMORY_SOURCE.format(&[("source", s)])),
                )
                .collect();
            let group: SharedString = format!("bot-fact-{i}").into();
            let edit_text = fact.text.clone();
            let edit_text_btn = fact.text.clone();
            let forget_text = fact.text.clone();
            let forget_bot = bot.id.clone();
            let armed = self.soul_memory.armed_forget.as_deref() == Some(fact.text.as_str());
            card = card.child(
                div()
                    .id(SharedString::from(format!("bot-memory-fact-{i}")))
                    .group(group.clone())
                    .relative()
                    .role(gpui::Role::Button)
                    .tab_index(0)
                    .focus_visible(|d| d.border_1().border_color(p.ring))
                    .px_3()
                    .py_2()
                    .hover(|d| d.bg(p.accent.opacity(0.5)))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.start_fact_edit(i, &edit_text, window, cx);
                    }))
                    .child(
                        div()
                            .text_size(ui::TEXT_MD)
                            .line_height(px(18.5))
                            .text_color(p.foreground)
                            .child(fact.text.clone()),
                    )
                    .when(!meta.is_empty(), |d| {
                        d.child(
                            div()
                                .mt_1()
                                .truncate()
                                .text_size(ui::TEXT_2XS)
                                .text_color(p.muted_foreground)
                                .child(meta.join(" · ")),
                        )
                    })
                    .child(
                        div()
                            .absolute()
                            .top(px(6.))
                            .right_2()
                            .flex()
                            .items_center()
                            .gap_0p5()
                            .rounded(ui::RADIUS_SM)
                            .bg(p.sidebar.opacity(0.9))
                            .pl(px(6.))
                            // An armed Forget stays on screen until confirmed or moved off.
                            .when(!armed, |d| {
                                d.invisible().group_hover(group, gpui::Styled::visible)
                            })
                            .child(
                                Button::new(SharedString::from(format!("bot-fact-edit-{i}")))
                                    .debug_selector(move || format!("bot-fact-edit-{i}"))
                                    .ghost()
                                    .xsmall()
                                    .icon(
                                        Icon::default()
                                            .data(ui::icons::PENCIL_SVG)
                                            .size(px(ui::ICON_XS)),
                                    )
                                    .tooltip(text::SV_EDIT.get())
                                    .accessibility_label(text::SV_EDIT.get())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.start_fact_edit(i, &edit_text_btn, window, cx);
                                    })),
                            )
                            .child({
                                // Two clicks to forget, as the modal's list (DESK-16).
                                let forget =
                                    Button::new(SharedString::from(format!("bot-fact-forget-{i}")))
                                        .debug_selector(move || format!("bot-fact-forget-{i}"))
                                        .ghost()
                                        .xsmall()
                                        .icon(
                                            Icon::default()
                                                .data(ui::icons::TRASH_SVG)
                                                .size(px(ui::ICON_XS)),
                                        )
                                        .text_color(p.destructive)
                                        .tooltip(if armed {
                                            text::FORGET_CONFIRM.get()
                                        } else {
                                            text::SV_FORGET.get()
                                        })
                                        .accessibility_label(if armed {
                                            text::FORGET_CONFIRM.get()
                                        } else {
                                            text::SV_FORGET.get()
                                        })
                                        .disabled(self.soul_memory.busy);
                                let forget = if armed {
                                    forget.label(text::FORGET_CONFIRM.get())
                                } else {
                                    forget
                                };
                                forget.on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if this.soul_memory.armed_forget.as_deref()
                                        == Some(forget_text.as_str())
                                    {
                                        this.forget_memory_fact(
                                            forget_bot.clone(),
                                            forget_text.clone(),
                                            cx,
                                        );
                                    } else {
                                        this.soul_memory.armed_forget = Some(forget_text.clone());
                                        cx.notify();
                                    }
                                }))
                            }),
                    ),
            );
        }
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(quick_add)
            .child(Self::inset_frame(Some(title), Some(action), card, None, p))
    }

    fn start_fact_edit(
        &mut self,
        row_idx: usize,
        fact: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cur = fact.to_owned();
        let input = cx.new(|cx| {
            let mut s = InputState::new(window, cx);
            s.set_value(cur.clone(), window, cx);
            s
        });
        let old = fact.to_owned();
        self.soul_memory.fact_edit_sub = Some(cx.subscribe_in(
            &input,
            window,
            move |this, ent, ev: &InputEvent, window, cx| {
                if matches!(
                    ev,
                    InputEvent::PressEnter {
                        secondary: false,
                        shift: false,
                    }
                ) && !crate::jump::entity_input_is_composing(ent, window, cx)
                    && let Some(bid) = this.selected_bot_id.clone()
                {
                    let val = ent.read(cx).value().to_string();
                    this.edit_memory_fact(bid, old.clone(), &val, cx);
                }
            },
        ));
        input.update(cx, |s, cx| s.focus(window, cx));
        self.soul_memory.fact_edit_input = Some(input);
        self.soul_memory.editing_fact = Some((row_idx, fact.to_owned()));
        cx.notify();
    }

    /// Orca's `BotMemoryHistory`: every change, newest first, grouped by day.
    fn render_memory_history(
        &self,
        bot: &BotConfig,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let entries = &self.soul_memory.memory_history;
        if entries.is_empty() {
            return div()
                .px_1()
                .text_size(ui::TEXT_SM)
                .text_color(p.muted_foreground)
                .child(text::SV_HIST_EMPTY.get());
        }
        let now = super::now_unix_ms();
        let mut sorted: Vec<&BotMemoryHistoryEntry> = entries.iter().collect();
        sorted.sort_by_key(|e| std::cmp::Reverse(e.timestamp_ms));
        let mut groups: Vec<(String, Vec<&BotMemoryHistoryEntry>)> = Vec::new();
        for e in sorted {
            let day = day_label(e.timestamp_ms, now);
            match groups.last_mut() {
                Some((d, rows)) if *d == day => rows.push(e),
                _ => groups.push((day, vec![e])),
            }
        }
        let mut out = div().w_full().flex().flex_col().gap(px(14.));
        for (day, rows) in groups {
            let mut card = div()
                .w_full()
                .rounded(ui::RADIUS_LG)
                .overflow_hidden()
                .bg(p.foreground.opacity(0.035))
                .flex()
                .flex_col();
            for (i, e) in rows.into_iter().enumerate() {
                if i > 0 {
                    card = card.child(div().pl(px(38.)).child(div().h(px(1.)).bg(p.border)));
                }
                card = card.child(self.render_history_row(bot, e, p, cx));
            }
            out = out.child(Self::inset_frame(
                Some(Self::group_title(&day)),
                None,
                card,
                None,
                p,
            ));
        }
        out
    }

    fn render_history_row(
        &self,
        bot: &BotConfig,
        e: &BotMemoryHistoryEntry,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.settings.history_open.as_deref() == Some(e.entry_id.as_str());
        let icon = match history_kind(e) {
            HistoryKind::TidyUp => Icon::default().data(ui::icons::SPARKLES_SVG),
            HistoryKind::Undo => Icon::default().data(ui::icons::ROTATE_CCW_SVG),
            HistoryKind::Edit => Icon::default().data(ui::icons::PENCIL_SVG),
            HistoryKind::Forget => Icon::new(IconName::Minus),
            HistoryKind::Add => Icon::new(IconName::Plus),
        };
        let id = e.entry_id.clone();
        let undo_id = e.entry_id.clone();
        let undo_bot = bot.id.clone();
        let line = |l: &String, sign: &'static str, fg| {
            div()
                .flex()
                .gap_1p5()
                .text_color(fg)
                .child(div().flex_none().child(sign))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(l.trim().trim_start_matches(['-', '*']).trim().to_owned()),
                )
        };
        let diff_bg = if cx.theme().mode.is_dark() {
            p.background.opacity(0.5)
        } else {
            p.foreground.opacity(0.045)
        };
        div()
            .id(SharedString::from(format!("bot-history-{}", e.entry_id)))
            .px_3()
            .py(px(10.))
            .hover(|d| d.bg(p.accent.opacity(0.4)))
            .child(
                div()
                    .id(SharedString::from(format!(
                        "bot-history-toggle-{}",
                        e.entry_id
                    )))
                    .role(gpui::Role::Button)
                    .tab_index(0)
                    .focus_visible(|d| d.border_1().border_color(p.ring))
                    .w_full()
                    .flex()
                    .items_start()
                    .gap(px(10.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.settings.history_open = (this.settings.history_open.as_deref()
                            != Some(id.as_str()))
                        .then(|| id.clone());
                        cx.notify();
                    }))
                    .child(
                        div()
                            .mt_0p5()
                            .size(px(16.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(ui::RADIUS_XS)
                            .bg(p.foreground.opacity(0.07))
                            .child(icon.size(px(10.)).text_color(p.muted_foreground)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(ui::TEXT_MD)
                                    .line_height(px(18.))
                                    .text_color(p.foreground)
                                    .child(history_summary(e)),
                            )
                            .child(
                                div()
                                    .mt_0p5()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .text_size(ui::TEXT_2XS)
                                    .text_color(p.muted_foreground)
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .child(history_author(e)),
                                    )
                                    .child(div().flex_none().child(clock(e.timestamp_ms))),
                            ),
                    )
                    .child(
                        Icon::new(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .mt_1()
                        .size(px(ui::ICON_MD))
                        .text_color(p.muted_foreground.opacity(0.7)),
                    ),
            )
            .when(open, |d| {
                d.child(
                    div()
                        .mt(px(10.))
                        .ml(px(26.))
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .rounded(ui::RADIUS_SM)
                                .bg(diff_bg)
                                .p_2()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .font_family(ui::FONT_MONO)
                                .text_size(ui::TEXT_2XS)
                                .line_height(px(17.))
                                .children(
                                    e.removed.iter().map(|l| line(l, "−", p.muted_foreground)),
                                )
                                .children(e.added.iter().map(|l| line(l, "+", p.foreground))),
                        )
                        .when(e.undoable && !e.undone, |d| {
                            d.child(
                                div().flex().justify_end().child(
                                    Button::new(SharedString::from(format!(
                                        "bot-history-undo-{}",
                                        e.entry_id
                                    )))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Undo2)
                                    .label(text::SV_HIST_UNDO.get())
                                    .disabled(self.soul_memory.busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.undo_memory_change(
                                            undo_bot.clone(),
                                            undo_id.clone(),
                                            cx,
                                        );
                                    })),
                                ),
                            )
                        }),
                )
            })
            .into_any_element()
    }

    /// Orca's `BotMemoryTopicFiles`: the topic files, then the archive, each opening in place.
    fn render_topic_files(
        &self,
        bot: &BotConfig,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::Div> {
        let (archive, topics): (Vec<_>, Vec<_>) = self
            .soul_memory
            .memory_topics
            .iter()
            .partition(|t| t.topic.starts_with("archive"));
        let row = |t: &krill_proto::bots::BotMemoryTopicInfo, icon: Option<&'static [u8]>| {
            let name = format!("{}.md", t.topic);
            let topic = t.topic.clone();
            let bot_id = bot.id.clone();
            let open = self.settings.topic_open.as_deref() == Some(t.topic.as_str());
            let row = Row::new(
                SharedString::from(format!("bot-memory-topic-{}", t.topic)),
                icon,
                name,
            );
            let row = if icon.is_none() {
                row.icon_name(IconName::FileText)
            } else {
                row
            };
            row.detail(text::SV_TOPIC_BYTES.format(&[("n", &t.bytes.to_string())]))
                .end(
                    // Opens in place below, so a disclosure chevron (not "external").
                    Icon::new(if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .size(px(ui::ICON_MD))
                    .text_color(p.muted_foreground),
                )
                .opens(Open::run(move |this, _, cx| {
                    // Switching or collapsing over unsaved topic edits asks for a second
                    // click instead of silently dropping them (DESK-16).
                    if this.soul_memory.has_unsaved_topic_edits(cx)
                        && !super::settings::arm_or_confirm(
                            &mut this.settings.topic_discard_armed,
                            &topic,
                        )
                    {
                        cx.notify();
                        return;
                    }
                    this.settings.topic_discard_armed = None;
                    if this.settings.topic_open.as_deref() == Some(topic.as_str()) {
                        this.settings.topic_open = None;
                        this.soul_memory.selected_topic = None;
                        this.soul_memory.topic_loaded_name = None;
                        this.soul_memory.topic_loaded.clear();
                        this.soul_memory.topic_loading = false;
                        this.soul_memory.topic_load_error = None;
                        this.topic_read_task = None;
                    } else {
                        this.settings.topic_open = Some(topic.clone());
                        this.select_memory_topic(bot_id.clone(), &topic, cx);
                    }
                    cx.notify();
                }))
        };
        let mut out = Vec::new();
        if !topics.is_empty() {
            out.push(Self::render_inset_group(
                Some(Self::group_title(text::SV_TOPIC_FILES.get())),
                None,
                topics.iter().map(|t| row(t, None)).collect(),
                None,
                false,
                p,
                cx,
            ));
        }
        if !archive.is_empty() {
            out.push(Self::render_inset_group(
                None,
                None,
                archive
                    .iter()
                    .map(|t| row(t, Some(ui::icons::HISTORY_SVG)))
                    .collect(),
                None,
                false,
                p,
                cx,
            ));
        }
        if let Some(topic) = self.settings.topic_open.clone() {
            let bot_id = bot.id.clone();
            let loading = self.soul_memory.topic_loading;
            let loaded_matches =
                !loading && self.soul_memory.topic_loaded_name.as_deref() == Some(topic.as_str());
            let load_error = self.soul_memory.topic_load_error.clone();
            let mut panel = div().w_full().flex().flex_col().gap_2().child(
                div()
                    .px_3()
                    .font_family(ui::FONT_MONO)
                    .text_size(ui::TEXT_2XS)
                    .text_color(p.muted_foreground)
                    .child(text::SV_TOPIC_FILE.format(&[("topic", &topic)])),
            );
            if self.settings.topic_discard_armed.is_some() {
                panel = panel.child(
                    div()
                        .debug_selector(|| "bot-memory-topic-discard-hint".into())
                        .px_3()
                        .py_2()
                        .rounded(ui::RADIUS_SM)
                        .border_1()
                        .border_color(p.warning.opacity(0.4))
                        .bg(p.warning.opacity(0.1))
                        .text_size(ui::TEXT_XS)
                        .text_color(p.foreground)
                        .child(ux::TOPIC_DISCARD_HINT.format(&[("topic", &topic)])),
                );
            }
            if loading {
                panel = panel.child(
                    div()
                        .debug_selector(|| "bot-memory-topic-loading".into())
                        .px_3()
                        .py_2()
                        .rounded(ui::RADIUS_SM)
                        .border_1()
                        .border_color(p.border)
                        .text_size(ui::TEXT_XS)
                        .text_color(p.muted_foreground)
                        .child(text::TOPIC_LOADING.get()),
                );
            } else if let Some(err) = load_error.filter(|_| !loaded_matches) {
                let retry_bot = bot.id.clone();
                let retry_topic = topic.clone();
                panel = panel.child(
                    div()
                        .debug_selector(|| "bot-memory-topic-error".into())
                        .px_3()
                        .py_2()
                        .rounded(ui::RADIUS_SM)
                        .border_1()
                        .border_color(p.destructive.opacity(0.35))
                        .bg(p.destructive.opacity(0.08))
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .text_size(ui::TEXT_XS)
                        .text_color(p.destructive)
                        .child(div().flex_1().min_w(px(120.)).child(err))
                        .child(
                            ui::secondary("bot-memory-topic-retry", text::RETRY.get())
                                .debug_selector(|| "bot-memory-topic-retry".into())
                                .xsmall()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.select_memory_topic(retry_bot.clone(), &retry_topic, cx);
                                })),
                        ),
                );
            } else if let Some(input) = &self.soul_memory.topic_content_input {
                let read = input.clone();
                panel = panel.child(Textarea::new(input).small()).child(
                    div().flex().justify_end().child(
                        ui::primary("bot-memory-topic-save", text::SV_SAVE.get())
                            .debug_selector(|| "bot-memory-topic-save".into())
                            .xsmall()
                            .disabled(self.soul_memory.busy || !loaded_matches)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let content = read.read(cx).value().to_string();
                                this.save_memory_topic(bot_id.clone(), &topic, content, cx);
                            })),
                    ),
                );
            }
            out.push(panel);
        }
        out
    }

    /// Krill's bot schedules, as rows with Run-now, Edit, Enable switch and Remove, then Add/Edit form (`D-01`).
    pub(super) fn render_schedules_page(
        &mut self,
        bot: &BotConfig,
        p: &ui::Palette,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let saving = self.settings.saving;
        let is_editing = self.settings.sched_editing_id.is_some();
        let rows: Vec<Row> = self
            .settings
            .schedules
            .iter()
            .enumerate()
            .map(|(idx, sched)| {
                let ent = cx.entity();
                let (bid_t, sid_t) = (bot.id.clone(), sched.id.clone());
                let (bid_d, sid_d) = (bot.id.clone(), sched.id.clone());
                let (bid_r, sid_r) = (bot.id.clone(), sched.id.clone());
                let sched_for_edit = sched.clone();
                let armed_del = self.settings.sched_delete_armed.as_deref() == Some(&sched.id);
                let tz_label = sched
                    .timezone
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map_or_else(
                        || super::settings::schedule_tz_local_label().to_owned(),
                        ToOwned::to_owned,
                    );
                Row::new(
                    SharedString::from(format!("bot-schedule-{idx}")),
                    Some(ui::icons::CALENDAR_CLOCK_SVG),
                    sched.name.clone(),
                )
                .detail(format!("{} ({tz_label}) · {}", sched.cron, sched.prompt))
                .wrap_detail()
                .end(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            Button::new(SharedString::from(format!("bots-sched-run-{idx}")))
                                .debug_selector(move || format!("bots-sched-run-{idx}"))
                                .ghost()
                                .xsmall()
                                .icon(
                                    Icon::new(gpui_kit_assets::IconName::Play)
                                        .size(px(ui::ICON_XS)),
                                )
                                .tooltip(crate::i18n::catalog::bot_home::RUN_NOW.get())
                                .accessibility_label(format!(
                                    "{} ({})",
                                    sched.name,
                                    crate::i18n::catalog::bot_home::RUN_NOW.get()
                                ))
                                .disabled(saving || bot.paused)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.run_schedule_now(bid_r.clone(), sid_r.clone(), cx);
                                })),
                        )
                        .child(
                            Button::new(SharedString::from(format!("bots-sched-edit-{idx}")))
                                .debug_selector(move || format!("bots-sched-edit-{idx}"))
                                .ghost()
                                .xsmall()
                                .icon(
                                    Icon::new(gpui_kit_assets::IconName::Pencil)
                                        .size(px(ui::ICON_XS)),
                                )
                                .tooltip(text::SV_EDIT.get())
                                .accessibility_label(format!(
                                    "{} ({})",
                                    sched.name,
                                    text::SV_EDIT.get()
                                ))
                                .disabled(saving)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.start_edit_schedule(&sched_for_edit, window, cx);
                                })),
                        )
                        .child(row_switch(
                            p,
                            SharedString::from(format!("bots-sched-toggle-{idx}")),
                            format!("{} ({})", sched.name, text::ENABLE_LABEL.get()),
                            sched.enabled,
                            saving,
                            move |on, _, cx| {
                                let (b, s) = (bid_t.clone(), sid_t.clone());
                                ent.update(cx, |this, cx| {
                                    this.toggle_schedule_enabled(b, &s, on, cx);
                                });
                            },
                        ))
                        .child({
                            // Destructive and two-step: the first click arms it (DESK-20).
                            let del =
                                Button::new(SharedString::from(format!("bots-sched-del-{idx}")))
                                    .debug_selector(move || format!("bots-sched-del-{idx}"))
                                    .ghost()
                                    .xsmall()
                                    .icon(
                                        Icon::default()
                                            .data(ui::icons::TRASH_SVG)
                                            .size(px(ui::ICON_XS)),
                                    )
                                    .text_color(p.destructive)
                                    .tooltip(if armed_del {
                                        ux::SCHEDULE_REMOVE_CONFIRM.get()
                                    } else {
                                        text::SV_REMOVE.get()
                                    })
                                    .accessibility_label(if armed_del {
                                        ux::SCHEDULE_REMOVE_CONFIRM.get()
                                    } else {
                                        text::SV_REMOVE.get()
                                    })
                                    .disabled(saving);
                            let del = if armed_del {
                                del.label(ux::SCHEDULE_REMOVE_CONFIRM.get())
                            } else {
                                del
                            };
                            del.on_click(cx.listener(move |this, _, _, cx| {
                                this.remove_schedule_confirmed(bid_d.clone(), &sid_d, cx);
                            }))
                        }),
                )
            })
            .collect();
        let list = if rows.is_empty() {
            div()
                .px_1()
                .text_size(ui::TEXT_XS)
                .text_color(p.muted_foreground)
                .child(text::SCHEDULE_EMPTY.get())
        } else {
            Self::render_inset_group(None, None, rows, None, false, p, cx)
        };
        let add_bot = bot.id.clone();
        let form = div()
            .w_full()
            .rounded(ui::RADIUS_LG)
            .bg(p.foreground.opacity(0.035))
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .children(
                        self.settings
                            .sched_name_input
                            .as_ref()
                            .map(|i| div().flex_1().min_w(px(140.)).child(Input::new(i).small())),
                    )
                    .children(self.settings.sched_cron_input.as_ref().map(|i| {
                        div()
                            .flex_1()
                            .min_w(px(120.))
                            .max_w_full()
                            .child(Input::new(i).small())
                    }))
                    .children(self.settings.sched_tz_input.as_ref().map(|i| {
                        div()
                            .flex_1()
                            .min_w(px(140.))
                            .max_w_full()
                            .child(Input::new(i).small())
                    })),
            )
            .children(
                self.settings
                    .sched_prompt_input
                    .as_ref()
                    .map(|i| Input::new(i).small()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .when(is_editing, |d| {
                        d.child(
                            ui::ghost("bots-sched-cancel-edit", text::CANCEL.get())
                                .debug_selector(|| "bots-sched-cancel-edit".into())
                                .small()
                                .disabled(saving)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.cancel_edit_schedule(window, cx);
                                })),
                        )
                    })
                    .child(
                        if is_editing {
                            ui::primary("bots-sched-add", text::SAVE.get())
                        } else {
                            ui::secondary("bots-sched-add", text::SCHEDULE_ADD_BTN.get())
                        }
                        .debug_selector(|| "bots-sched-add".into())
                        .small()
                        .disabled(saving)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.add_schedule(add_bot.clone(), cx);
                        })),
                    ),
            );
        Self::settings_screen("bot-settings-schedules-page")
            .child(list)
            .child(Self::inset_frame(
                Some(Self::group_title(if is_editing {
                    super::settings::schedule_edit_heading()
                } else {
                    text::SCHEDULE_ADD_BTN.get()
                })),
                None,
                form,
                None,
                p,
            ))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use krill_proto::bots::{BotConfig, BotId, BotRpcRequest, BotRpcResponse};

    use super::*;
    use crate::bots::{DetailTab, settings_root::SettingsPage};

    #[gpui::test]
    fn duplicate_fact_inline_edit_matches_only_clicked_row_with_indexed_buttons(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let bot = BotConfig::new(
            BotId::new("bot-1").unwrap(),
            "Memo",
            "claude",
            1_700_000_000_000,
        )
        .unwrap();
        let bot_id = bot.id.clone();
        let bots = vec![bot];
        let rpc: super::super::BotRpcCall = Arc::new(move |req| match req {
            BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(bots.clone())),
            BotRpcRequest::GetMemory { .. } => Ok(BotRpcResponse::Text(
                "# Memory\n\n- 2026-11-20 Same fact\n- 2026-11-21 Same fact\n".to_owned(),
            )),
            _ => Ok(BotRpcResponse::Ok),
        });
        let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
        vcx.simulate_resize(gpui::size(gpui::px(400.), gpui::px(900.)));
        vcx.run_until_parked();

        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.show_in_panel(&bot_id, DetailTab::Settings, cx);
                v.open_settings_page(SettingsPage::Memory, cx);
            });
        });
        vcx.run_until_parked();

        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.start_fact_edit(1, "Same fact", window, cx);
            });
        });
        vcx.run_until_parked();

        assert!(
            vcx.debug_bounds("bot-memory-edit-save-1").is_some(),
            "clicked row index 1 must render indexed save button"
        );
        assert!(
            vcx.debug_bounds("bot-memory-edit-cancel-1").is_some(),
            "clicked row index 1 must render indexed cancel button"
        );
        assert!(
            vcx.debug_bounds("bot-memory-edit-save-0").is_none(),
            "duplicate text at index 0 must NOT enter edit mode"
        );

        // Modified Enter (Cmd+Shift+Enter / Shift+Enter) must not submit or close fact edit (R3A-05).
        for key in ["secondary-shift-enter", "shift-enter", "secondary-enter"] {
            vcx.simulate_keystrokes(key);
            vcx.run_until_parked();
            view.read_with(vcx, |v, _| {
                assert!(
                    v.soul_memory.editing_fact.is_some(),
                    "{key} must not commit fact edit"
                );
            });
        }
    }

    #[gpui::test]
    fn escape_cancels_panel_inline_memory_fact_edit_and_respects_ime(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::EntityInputHandler as _;

        cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let bot = BotConfig::new(
            BotId::new("bot-esc-mem").unwrap(),
            "Memo",
            "claude",
            1_700_000_000_000,
        )
        .unwrap();
        let bot_id = bot.id.clone();
        let bots = vec![bot];
        let rpc: super::super::BotRpcCall = Arc::new(move |req| match req {
            BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(bots.clone())),
            BotRpcRequest::GetMemory { .. } => Ok(BotRpcResponse::Text(
                "# Memory\n\n- 2026-11-20 Remember dark mode\n".to_owned(),
            )),
            _ => Ok(BotRpcResponse::Ok),
        });
        let (view, vcx) = cx.add_window_view(|_, cx| View::with_rpc(rpc, None, cx).into_panel());
        vcx.simulate_resize(gpui::size(gpui::px(400.), gpui::px(900.)));
        vcx.run_until_parked();

        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.show_in_panel(&bot_id, DetailTab::Settings, cx);
                v.open_settings_page(SettingsPage::Memory, cx);
            });
        });
        vcx.run_until_parked();

        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.start_fact_edit(0, "Remember dark mode", window, cx);
                let inp = v.soul_memory.fact_edit_input.clone().unwrap();
                inp.update(cx, |st, cx| {
                    st.replace_and_mark_text_in_range(None, "한", None, window, cx);
                });
                assert!(v.input_is_composing(window, cx));
            });
        });
        vcx.run_until_parked();

        // First Escape during IME composition must only unmark preedit, keeping inline edit open.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| {
                assert!(
                    v.soul_memory.editing_fact.is_some(),
                    "Escape while IME is composing must keep panel memory fact edit open"
                );
                assert!(
                    !v.input_is_composing(window, cx),
                    "Escape while IME is composing must clear marked preedit"
                );
            });
        });

        // Second Escape with no active IME composition cancels inline fact editing.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        view.read_with(vcx, |v, _| {
            assert!(
                v.soul_memory.editing_fact.is_none(),
                "plain Escape must cancel panel memory inline fact edit"
            );
        });
    }
}
