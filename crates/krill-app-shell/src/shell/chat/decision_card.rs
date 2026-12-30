//! The decision a bot waits on, asked at the end of its own chat: the question, the facts around
//! it and one full-width button per answer. One press answers. The item's page in the workroom
//! shows the same ask, for an answer in the owner's own words.

use std::collections::BTreeSet;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{AnyElement, Context, SharedString, div};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{Disableable as _, Sizable as _};
use gpui_kit_assets::IconName;
use krill_app_core::i18n::catalog::{
    bot_item_ux as item_text, bots as text, chat_work as work, settings,
};
use krill_app_core::ui;
use krill_bots_ui::bots::{DecisionOption, LiveStatus, PendingDecision};
use krill_proto::bots::BotRpcResponse;

use super::bot_work::Workroom;
use super::{BotKey, ChatKey};
use crate::shell::{PaneId, Shell};

/// How much of the bot's own words a card shows; the item's page has all of them.
const DETAIL_LINES: usize = 6;

const FACT_LABEL_WIDTH: gpui::Rems = gpui::rems(4.5);

/// An answer being given on a decision card.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct DecisionDraft {
    /// The options picked, by position.
    picks: BTreeSet<usize>,
    /// Sent, and not yet seen in the bot's items.
    sent: bool,
    /// The item's version once krilld took the answer.
    taken_at: Option<u64>,
    error: Option<String>,
}

impl Shell {
    /// The decision this chat asks, and how many more wait behind it. The Home Chat asks all of
    /// its bot's; another chat only its own.
    pub(super) fn chat_decision(&self, key: &ChatKey) -> Option<(Arc<PendingDecision>, usize)> {
        let home =
            crate::shell::bot_section::is_bot_home_session_record(self.chat_bot(key)?, key.1);
        let mut asked = self
            .chat_bot_work(key)?
            .decisions
            .iter()
            .filter(|d| home || d.asked_in == Some(key.1));
        let first = Arc::clone(asked.next()?);
        Some((first, asked.count()))
    }

    /// The answer being given to `decision` in this chat, if any.
    pub(super) fn decision_draft(
        &self,
        key: &ChatKey,
        decision: &PendingDecision,
    ) -> Option<&DecisionDraft> {
        self.chat
            .decision_drafts
            .get(&(self.decision_owner(key)?, decision.key()))
    }

    fn decision_owner(&self, key: &ChatKey) -> Option<BotKey> {
        Some((key.0.clone(), self.chat_bot(key)?.id.clone()))
    }

    /// Forgets the answers to questions `bot` no longer asks. One it asks again after taking the
    /// answer starts over.
    pub(super) fn settle_decision_drafts(
        &mut self,
        bot: &BotKey,
        decisions: &[Arc<PendingDecision>],
    ) {
        self.chat.decision_drafts.retain(|(owner, asked), draft| {
            owner != bot
                || decisions.iter().any(|d| {
                    d.key() == *asked && draft.taken_at.is_none_or(|taken| d.version < taken)
                })
        });
    }

    /// Picks one answer: the only one of a single choice, or one more (or less) of several.
    fn pick_decision_option(
        &mut self,
        key: &ChatKey,
        decision: &PendingDecision,
        option: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(owner) = self.decision_owner(key) else {
            return;
        };
        let draft = self
            .chat
            .decision_drafts
            .entry((owner, decision.key()))
            .or_default();
        if draft.sent {
            return;
        }
        if !decision.multi {
            draft.picks = BTreeSet::from([option]);
            self.send_decision(key, decision, cx);
        } else if !draft.picks.remove(&option) {
            draft.picks.insert(option);
        }
        cx.notify();
    }

    /// Answers `decision` with what is picked. The card shows it as chosen at once and takes it
    /// back, saying why, if krilld refuses.
    fn send_decision(&mut self, key: &ChatKey, decision: &PendingDecision, cx: &mut Context<Self>) {
        let Some(owner) = self.decision_owner(key) else {
            return;
        };
        let slot = (owner, decision.key());
        let rpc = self.bot_rpc_on(&key.0);
        let Some(draft) = self.chat.decision_drafts.get_mut(&slot) else {
            return;
        };
        let picks: Vec<usize> = draft.picks.iter().copied().collect();
        let Some(request) = decision.answer(&picks).filter(|_| !draft.sent) else {
            return;
        };
        draft.sent = true;
        draft.error = None;
        cx.notify();
        let multi = decision.multi;
        let Some(rpc) = rpc else {
            let offline = if key.0.is_local() {
                text::DAEMON_UNAVAILABLE.get()
            } else {
                settings::REMOTE_HOST_DISCONNECTED.get()
            };
            self.finish_decision(&slot, multi, Err(offline.to_owned()), cx);
            return;
        };
        cx.spawn(async move |this, cx| {
            let answered = cx
                .background_executor()
                .spawn(async move { krill_bots_ui::bots::rpc::call_checked(&rpc, &request) })
                .await;
            this.update(cx, |this, cx| {
                this.finish_decision(&slot, multi, answered, cx);
            })
            .ok();
        })
        .detach();
    }

    fn finish_decision(
        &mut self,
        slot: &(BotKey, String),
        multi: bool,
        answered: Result<BotRpcResponse, String>,
        cx: &mut Context<Self>,
    ) {
        let host = slot.0.0.clone();
        let draft = self.chat.decision_drafts.get_mut(slot);
        match answered {
            Ok(BotRpcResponse::Item(item)) => {
                if let Some(draft) = draft {
                    draft.taken_at = Some(item.version);
                }
                // The workroom may be showing the same ask.
                if let Some(view) = self.bot_ui.panel.view.clone()
                    && view.read(cx).host() == &host
                {
                    view.update(cx, |v, cx| v.apply_item(*item, cx));
                }
            }
            Ok(_) => {}
            Err(error) => {
                if let Some(draft) = draft {
                    draft.sent = false;
                    draft.error = Some(error);
                    if !multi {
                        draft.picks.clear();
                    }
                }
            }
        }
        // Also after a refusal: the question may have been answered elsewhere.
        self.reread_bot_items(&host);
        self.refresh_bots_for_host(&host, true, cx);
        cx.notify();
    }

    /// The card that asks `decision`, with a way to the `more` that wait behind it.
    #[inline(never)]
    pub(super) fn render_decision_card(
        &mut self,
        pane: PaneId,
        key: &ChatKey,
        decision: &Arc<PendingDecision>,
        more: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = ui::palette(cx);
        let draft = self
            .decision_draft(key, decision)
            .cloned()
            .unwrap_or_default();
        let head = div()
            .w_full()
            .min_w_0()
            .flex()
            .items_start()
            .gap_2p5()
            .child(
                div()
                    .flex_none()
                    .size_8()
                    .rounded(ui::RADIUS_MD)
                    .bg(p.agent_question.opacity(0.16))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        gpui_component::Icon::new(IconName::MessageCircleQuestionMark)
                            .with_size(ui::ICON_LG)
                            .text_color(p.agent_question),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .w_full()
                            .min_h(gpui::px(20.))
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .text_size(ui::TEXT_XS)
                            .child(
                                div()
                                    .flex_none()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(p.agent_question)
                                    .child(text::STATUS_NEEDS_YOU.get()),
                            )
                            .child(Self::item_tag(
                                pane,
                                "decision",
                                decision.number,
                                &decision.title,
                                decision.item_uid.clone(),
                                cx,
                            ))
                            .children(decision.step.map(|(n, count)| {
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(p.muted_foreground)
                                    .child(work::DECISION_STEP.format(&[
                                        ("n", &n.to_string()),
                                        ("count", &count.to_string()),
                                    ]))
                            })),
                    )
                    .child(
                        div()
                            .debug_selector(|| "chat-decision-question".into())
                            .w_full()
                            .min_w_0()
                            .whitespace_normal()
                            .text_size(ui::TEXT_LG)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(p.foreground)
                            .child(decision.question.clone()),
                    )
                    .children(decision.detail.clone().map(|detail| {
                        div()
                            .debug_selector(|| "chat-decision-detail".into())
                            .w_full()
                            .min_w_0()
                            .whitespace_normal()
                            .line_clamp(DETAIL_LINES)
                            .text_size(ui::TEXT_SM)
                            .text_color(p.muted_foreground)
                            .child(detail)
                    })),
            );
        let card = div()
            .id(SharedString::from(format!(
                "chat-decision-card-{}",
                pane.get()
            )))
            .debug_selector(|| "chat-decision-card".into())
            .role(gpui::Role::Group)
            .aria_label(decision.question.clone())
            .w_full()
            .min_w_0()
            .rounded(ui::RADIUS_XL)
            .border_1()
            .border_color(p.agent_question.opacity(0.65))
            .bg(p.chat_composer_surface())
            .p_3()
            .flex()
            .flex_col()
            .gap_3()
            .child(head)
            .child(self.render_decision_facts(pane, decision, draft.error.as_deref(), p))
            .child(Self::render_decision_options(
                pane, key, decision, &draft, cx,
            ))
            .child(Self::render_decision_footer(
                pane, key, decision, &draft, more, cx,
            ));
        div()
            .w_full()
            .min_w_0()
            .flex()
            .justify_center()
            .pb_4()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                    .child(card),
            )
            .into_any_element()
    }

    /// What the decision is about, as label and value rows. Why an answer was refused takes the
    /// last row's place: were it added, the answers would move under the pointer.
    fn render_decision_facts(
        &self,
        pane: PaneId,
        decision: &PendingDecision,
        error: Option<&str>,
        p: &ui::Palette,
    ) -> gpui::Div {
        let facts = [
            (
                work::DECISION_TASK.get(),
                Some(format!("#{} {}", decision.number, decision.title)),
            ),
            (text::HM_DONE_MEANS.get(), decision.done_means.clone()),
            (
                work::DECISION_ASKED.get(),
                self.chat_clock(decision.asked_at_ms)
                    .filter(|_| error.is_none()),
            ),
        ];
        let refusal = error.map(|error| {
            let id = SharedString::from(format!("chat-decision-error-{}", pane.get()));
            let label = work::DECISION_FAILED.get();
            let (tip_id, tip) = (id.clone(), SharedString::from(error.to_owned()));
            div()
                .id(id)
                .debug_selector(|| "chat-decision-error".into())
                .role(gpui::Role::Alert)
                .aria_label(format!("{label}: {error}"))
                .w_full()
                .min_w_0()
                .flex()
                .gap_3()
                .text_color(p.destructive)
                .child(div().flex_none().w(FACT_LABEL_WIDTH).child(label))
                .child(div().flex_1().min_w_0().truncate().child(tip.clone()))
                .tooltip(move |window, cx| {
                    ui::tooltip_view(tip_id.clone(), tip.clone(), window, cx)
                })
        });
        div()
            .debug_selector(|| "chat-decision-facts".into())
            .w_full()
            .min_w_0()
            .rounded(ui::RADIUS_MD)
            .bg(p.muted.opacity(0.6))
            .px_3()
            .py_2()
            .flex()
            .flex_col()
            .gap_1p5()
            .text_size(ui::TEXT_SM)
            .children(facts.into_iter().filter_map(|(label, value)| {
                Some(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .gap_3()
                        .child(
                            div()
                                .flex_none()
                                .w(FACT_LABEL_WIDTH)
                                .text_color(p.muted_foreground)
                                .child(label),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_normal()
                                .line_clamp(2)
                                .text_color(p.foreground)
                                .child(value?),
                        ),
                )
            }))
            .children(refusal)
    }

    /// One full-width button per answer, the recommended one filled.
    fn render_decision_options(
        pane: PaneId,
        key: &ChatKey,
        decision: &Arc<PendingDecision>,
        draft: &DecisionDraft,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        // A single go-ahead is the one thing to press. Several picks are sent by their own button.
        let only = decision.options.len() == 1;
        let p = ui::palette(cx);
        div()
            .debug_selector(|| "chat-decision-options".into())
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1p5()
            .children(decision.options.iter().enumerate().map(|(ix, option)| {
                let picked = draft.picks.contains(&ix);
                let (key, asked) = (key.clone(), Arc::clone(decision));
                decision_option(pane, ix, option, picked, decision.multi, p)
                    .map(|b| {
                        if !decision.multi && (option.recommended || only) {
                            b.primary()
                        } else {
                            b.outline()
                        }
                    })
                    .disabled(draft.sent && !picked)
                    .on_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
                        // The second press of a double click would answer the next question.
                        if asked.multi || event.click_count() < 2 {
                            this.pick_decision_option(&key, &asked, ix, cx);
                        }
                    }))
            }))
    }

    fn render_decision_footer(
        pane: PaneId,
        key: &ChatKey,
        decision: &Arc<PendingDecision>,
        draft: &DecisionDraft,
        more: usize,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let uid = decision.item_uid.clone();
        let send = decision.multi.then(|| {
            let (key, asked) = (key.clone(), Arc::clone(decision));
            ui::primary(
                SharedString::from(format!("chat-decision-send-{}", pane.get())),
                item_text::MULTI_SEND.get(),
            )
            .debug_selector(|| "chat-decision-send".into())
            .disabled(draft.sent || draft.picks.is_empty())
            .on_click(cx.listener(move |this, _, _, cx| this.send_decision(&key, &asked, cx)))
        });
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1p5()
            .children(send)
            .child(
                ui::ghost(
                    SharedString::from(format!("chat-decision-reply-{}", pane.get())),
                    text::HM_TYPE_ANSWER.get(),
                )
                .debug_selector(|| "chat-decision-reply".into())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open_workroom(pane, Workroom::Item(uid.clone()), cx);
                })),
            )
            .children((more > 0).then(|| {
                ui::ghost(
                    SharedString::from(format!("chat-decision-more-{}", pane.get())),
                    work::DECISION_MORE.format(&[("n", &more.to_string())]),
                )
                .debug_selector(|| "chat-decision-more".into())
                .on_click(cx.listener(move |this, _, _, cx| {
                    let waiting = Workroom::List(Some(LiveStatus::NeedsYou));
                    this.open_workroom(pane, waiting, cx);
                }))
            }))
    }
}

/// An answer across the card's width: its words, whether it is recommended, and a check once it
/// is picked. One of several has a box to tick; a single choice shows the check in place of the
/// recommendation. Neither moves the words.
fn decision_option(
    pane: PaneId,
    ix: usize,
    option: &DecisionOption,
    picked: bool,
    multi: bool,
    p: &ui::Palette,
) -> Button {
    let spoken = if option.recommended {
        work::OPTION_RECOMMENDED.format(&[("option", &option.label)])
    } else {
        option.label.clone()
    };
    let check = |size: f32| gpui_component::Icon::new(IconName::Check).with_size(size);
    let tick = multi.then(|| {
        div()
            .flex_none()
            .size_4()
            .rounded(ui::RADIUS_XS)
            .border_1()
            .flex()
            .items_center()
            .justify_center()
            .map(|d| {
                if picked {
                    d.border_color(p.primary)
                        .bg(p.primary)
                        .text_color(p.primary_foreground)
                        .child(check(ui::ICON_XS))
                } else {
                    d.border_color(p.muted_foreground)
                }
            })
    });
    let chosen = picked && !multi;
    let mark = div()
        .flex_none()
        .min_w(gpui::px(ui::ICON_MD))
        .flex()
        .items_center()
        .justify_end()
        .children(option.recommended.then(|| {
            div()
                .text_size(ui::TEXT_XS)
                .opacity(if chosen { 0. } else { 0.75 })
                .child(text::HM_RECOMMENDED.get())
        }))
        .when(chosen, |d| {
            d.child(div().absolute().child(check(ui::ICON_MD)))
        });
    Button::new(SharedString::from(format!(
        "chat-decision-option-{}-{ix}",
        pane.get()
    )))
    .debug_selector(move || format!("chat-decision-option-{ix}"))
    .small()
    .accessibility_label(spoken)
    .when(multi, |b| b.toggled(picked))
    .flex_none()
    .w_full()
    .h_auto()
    .min_h(gpui::px(34.))
    .py_1p5()
    .child(
        div()
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .gap_2()
            .children(tick)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_normal()
                    .text_align(gpui::TextAlign::Left)
                    .text_size(ui::TEXT_MD)
                    .child(option.label.clone()),
            )
            .child(mark),
    )
}
