//! The decision an item waits on, as the bot's own chat asks it: one question at a time with its
//! answers. It reads the same ask as the item's page (`home_item.rs`) and answers with the same
//! request, so a decision looks and behaves alike in both places.

use std::collections::BTreeSet;

use gpui::Context;
use krill_proto::SessionId;
use krill_proto::bots::{BotItem, BotItemActor, BotItemEvent, BotRpcRequest};

use super::home::LiveStatus;
use super::home_item::{
    FallbackChoice, extract_fallback_choices, fallback_ask_event, first_choice_at, waiting_question,
};
use super::home_item_parts::{question_line, question_step_state};
use crate::i18n::catalog::bot_item_ux as bi;

/// One answer a [`PendingDecision`] offers.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DecisionOption {
    pub label: String,
    pub recommended: bool,
    /// What answering with it says when the bot asked in prose; `None` answers by its position.
    reply: Option<String>,
}

/// What an item that needs its owner asks right now.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PendingDecision {
    pub item_uid: String,
    pub number: u64,
    /// The item's title.
    pub title: String,
    pub done_means: Option<String>,
    pub question: String,
    /// What the bot said around the question.
    pub detail: Option<String>,
    /// This question's place among the ones asked at once, from 1; `None` when it is the only one.
    pub step: Option<(usize, usize)>,
    pub options: Vec<DecisionOption>,
    /// Several answers may be picked and sent together.
    pub multi: bool,
    pub asked_at_ms: u64,
    /// The chat that asked.
    pub asked_in: Option<SessionId>,
    /// The item's version when it was read.
    pub version: u64,
    decision_id: Option<String>,
}

impl PendingDecision {
    /// The decision `item` waits on; `None` unless it needs its owner now.
    #[must_use]
    pub fn of(item: &BotItem, now_ms: u64) -> Option<Self> {
        if LiveStatus::of(item, now_ms) != Some(LiveStatus::NeedsYou) {
            return None;
        }
        Some(waiting_question(item).map_or_else(
            || Self::from_prose(item),
            |ask| Self::from_ask(item, ask).unwrap_or_else(|| Self::from_prose(item)),
        ))
    }

    fn blank(item: &BotItem, ask: Option<&BotItemEvent>) -> Self {
        Self {
            item_uid: item.uid.clone(),
            number: item.number,
            title: item.title.clone(),
            done_means: item.done_means.clone().filter(|s| !s.trim().is_empty()),
            question: String::new(),
            detail: None,
            step: None,
            options: Vec::new(),
            multi: false,
            asked_at_ms: ask.map_or(item.last_activity_at_ms, |e| e.created_at_ms),
            asked_in: ask.and_then(|e| match &e.actor {
                BotItemActor::Bot { session_id, .. } => *session_id,
                BotItemActor::Owner { .. } | BotItemActor::System { .. } => None,
            }),
            decision_id: None,
            version: item.version,
        }
    }

    /// The first question of `ask` still without an answer.
    fn from_ask(item: &BotItem, ask: &BotItemEvent) -> Option<Self> {
        let index = question_step_state(item, ask, None).current;
        let decision = ask.decisions.get(index)?;
        let count = ask.decisions.len();
        let mut lines = plain_lines(&decision.question);
        let question = if lines.is_empty() {
            bi::NEEDS_REPLY_TITLE.get().to_owned()
        } else {
            lines.remove(0)
        };
        let said = plain_lines(&ask.text);
        // An ask's own words often are the question again.
        lines.splice(0..0, said.into_iter().filter(|line| *line != question));
        Some(Self {
            question,
            detail: joined(&lines),
            step: (count > 1).then_some((index + 1, count)),
            options: decision
                .options
                .iter()
                .enumerate()
                .map(|(o, label)| DecisionOption {
                    label: label.clone(),
                    recommended: decision.recommended == Some(o),
                    reply: None,
                })
                .collect(),
            multi: decision.multi,
            decision_id: Some(format!("{}:{index}", ask.id)),
            ..Self::blank(item, Some(ask))
        })
    }

    /// An item whose bot asked in plain words: the numbered choices it wrote, or a go-ahead.
    fn from_prose(item: &BotItem) -> Self {
        let ask = fallback_ask_event(item, &BTreeSet::new());
        let choices = ask.map_or_else(Vec::new, |e| extract_fallback_choices(&e.text));
        // An owner's own comment is not the bot's question, unless it lists the choices.
        let words = ask
            .filter(|e| !choices.is_empty() || !matches!(e.actor, BotItemActor::Owner { .. }))
            .map_or("", |e| e.text.as_str());
        let mut lines = plain_lines(
            first_choice_at(words)
                .and_then(|at| words.get(..at))
                .unwrap_or(words),
        );
        let asks = lines.iter().rposition(|l| l.ends_with(['?', '？']));
        let question = if lines.is_empty() {
            if choices.is_empty() {
                bi::NEEDS_REPLY_TITLE.get().to_owned()
            } else {
                bi::PICK_CHOICE_TITLE.get().to_owned()
            }
        } else {
            lines.remove(asks.unwrap_or(0))
        };
        let options = if choices.is_empty() {
            vec![DecisionOption {
                label: bi::QUICK_PROCEED.get().to_owned(),
                recommended: false,
                reply: Some(bi::QUICK_PROCEED_SEND.get().to_owned()),
            }]
        } else {
            choices.into_iter().map(prose_option).collect()
        };
        Self {
            question,
            detail: joined(&lines),
            options,
            ..Self::blank(item, ask)
        }
    }

    /// Tells one question from the next, so an answer in flight is never shown on another one.
    #[must_use]
    pub fn key(&self) -> String {
        format!(
            "{}:{}:{}",
            self.item_uid,
            self.decision_id.as_deref().unwrap_or("prose"),
            self.asked_at_ms
        )
    }

    /// The request that answers with the options at `picks`; `None` when none of them exists.
    #[must_use]
    pub fn answer(&self, picks: &[usize]) -> Option<BotRpcRequest> {
        let picked: Vec<(usize, &DecisionOption)> = picks
            .iter()
            .filter_map(|&i| Some((i, self.options.get(i)?)))
            .collect();
        let &(index, first) = picked.first()?;
        let (answer_text, option_index) = if self.multi {
            let labels: Vec<&str> = picked.iter().map(|(_, o)| o.label.as_str()).collect();
            (Some(labels.join(", ")), None)
        } else if first.reply.is_some() {
            (first.reply.clone(), None)
        } else {
            (None, Some(u32::try_from(index).ok()?))
        };
        Some(BotRpcRequest::AnswerBotItem {
            item_id: self.item_uid.clone(),
            answer_text,
            option_index,
            decision_id: self.decision_id.clone(),
            // The same answer to the same state of the item is the same request, so sending it
            // again after a lost reply records it once.
            request_id: Some(format!("chat:{}:{}:{picks:?}", self.key(), self.version)),
        })
    }
}

impl super::View {
    /// Takes an item as krilld just returned it, for a decision answered outside this view.
    pub fn apply_item(&mut self, updated: BotItem, cx: &mut Context<Self>) {
        let owner = updated.owner_bot_id.clone();
        self.upsert_item(updated, &owner);
        self.emit_badge(cx);
        cx.notify();
    }
}

fn prose_option(choice: FallbackChoice) -> DecisionOption {
    DecisionOption {
        reply: Some(
            bi::CHOICE_ANSWER
                .format(&[("n", &choice.number.to_string()), ("choice", &choice.label)]),
        ),
        label: choice.label,
        recommended: choice.recommended,
    }
}

/// The non-empty lines of `text` without their Markdown marks.
fn plain_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(question_line)
        .map(|l| l.trim_end_matches([':', '：']).trim_end().to_owned())
        .filter(|l| !l.is_empty())
        .collect()
}

fn joined(lines: &[String]) -> Option<String> {
    (!lines.is_empty()).then(|| lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use krill_proto::bots::{BotId, BotItemDecision, BotItemEventKind, BotItemStatus};

    use super::*;

    const NOW: u64 = 1_900_000_000_000;

    fn bot() -> BotItemActor {
        BotItemActor::Bot {
            bot_id: BotId::new("shop").unwrap(),
            session_id: Some(SessionId(7)),
        }
    }

    fn owner() -> BotItemActor {
        BotItemActor::Owner { device: None }
    }

    fn event(id: u64, kind: BotItemEventKind, actor: BotItemActor, text: &str) -> BotItemEvent {
        BotItemEvent {
            id,
            item_uid: "it".into(),
            kind,
            actor,
            text: text.into(),
            decisions: Vec::new(),
            created_at_ms: NOW - 60_000 + id,
        }
    }

    fn question(question: &str, options: &[&str], recommended: Option<usize>) -> BotItemDecision {
        BotItemDecision {
            question: question.into(),
            options: options.iter().map(|o| (*o).to_owned()).collect(),
            recommended,
            multi: false,
        }
    }

    fn waiting(events: Vec<BotItemEvent>) -> BotItem {
        BotItem {
            uid: "it".into(),
            number: 79,
            owner_bot_id: BotId::new("shop").unwrap(),
            title: "Payments guide".into(),
            description: None,
            done_means: Some("Merged".into()),
            status: BotItemStatus::NeedsYou,
            close_note: None,
            links: Vec::new(),
            events,
            snoozed_until_ms: None,
            version: 4,
            last_activity_at_ms: NOW - 1_000,
            created_at_ms: 0,
            updated_at_ms: 0,
            closed_at_ms: None,
            waiting_reason: None,
            waiting_since_ms: None,
        }
    }

    fn labels(decision: &PendingDecision) -> Vec<(&str, bool)> {
        decision
            .options
            .iter()
            .map(|o| (o.label.as_str(), o.recommended))
            .collect()
    }

    #[test]
    fn a_structured_ask_keeps_its_words_and_answers_by_position() {
        let mut ask = event(
            5,
            BotItemEventKind::Commented,
            bot(),
            "The build is ready.\nShip it?",
        );
        ask.decisions = vec![question("**Ship it?**", &["Now", "Tomorrow"], Some(1))];
        let mut item = waiting(vec![ask]);
        let decision = PendingDecision::of(&item, NOW).unwrap();
        assert_eq!(decision.question, "Ship it?");
        assert_eq!(decision.detail.as_deref(), Some("The build is ready."));
        assert_eq!(labels(&decision), [("Now", false), ("Tomorrow", true)]);
        assert_eq!((decision.number, decision.step), (79, None));
        assert_eq!(decision.asked_in, Some(SessionId(7)));
        let Some(BotRpcRequest::AnswerBotItem {
            item_id,
            answer_text,
            option_index,
            decision_id,
            request_id,
        }) = decision.answer(&[1])
        else {
            panic!("an answer request");
        };
        assert_eq!((item_id.as_str(), answer_text), ("it", None));
        assert_eq!(
            (option_index, decision_id.as_deref()),
            (Some(1), Some("5:0"))
        );
        // The same click again is the same request; a changed item makes it a new one.
        let again = |d: &PendingDecision| match d.answer(&[1]) {
            Some(BotRpcRequest::AnswerBotItem { request_id, .. }) => request_id,
            _ => None,
        };
        assert!(request_id.is_some());
        assert_eq!(again(&decision), request_id);
        item.version += 1;
        assert_ne!(again(&PendingDecision::of(&item, NOW).unwrap()), request_id);
        assert!(decision.answer(&[]).is_none());
        assert!(decision.answer(&[9]).is_none());

        // Nothing to decide once it moved on, or while it is put off.
        item.snoozed_until_ms = Some(NOW + 1);
        assert!(PendingDecision::of(&item, NOW).is_none());
        item.snoozed_until_ms = None;
        item.status = BotItemStatus::Working;
        assert!(PendingDecision::of(&item, NOW).is_none());
    }

    #[test]
    fn several_questions_come_one_at_a_time_and_multi_picks_go_together() {
        let mut ask = event(5, BotItemEventKind::Commented, bot(), "");
        ask.decisions = vec![
            question("Region?", &["Seoul", "Tokyo"], Some(0)),
            BotItemDecision {
                multi: true,
                ..question("Which checks?", &["Lint", "Tests", "Docs"], None)
            },
        ];
        let first = PendingDecision::of(&waiting(vec![ask.clone()]), NOW).unwrap();
        assert_eq!(
            (first.question.as_str(), first.step),
            ("Region?", Some((1, 2)))
        );

        let answered = event(6, BotItemEventKind::Commented, owner(), "Region? → Seoul");
        let second = PendingDecision::of(&waiting(vec![ask, answered]), NOW).unwrap();
        assert_eq!(
            (second.question.as_str(), second.step),
            ("Which checks?", Some((2, 2)))
        );
        assert_ne!(first.key(), second.key());
        assert!(second.multi);
        let Some(BotRpcRequest::AnswerBotItem {
            answer_text,
            option_index,
            decision_id,
            ..
        }) = second.answer(&[0, 2])
        else {
            panic!("an answer request");
        };
        assert_eq!(answer_text.as_deref(), Some("Lint, Docs"));
        assert_eq!((option_index, decision_id.as_deref()), (None, Some("5:1")));
    }

    #[test]
    fn a_question_in_prose_offers_its_numbered_choices_or_a_go_ahead() {
        let ask = |text: &str| {
            PendingDecision::of(
                &waiting(vec![event(5, BotItemEventKind::Commented, bot(), text)]),
                NOW,
            )
            .unwrap()
        };
        let listed =
            ask("Tests passed.\n\nWhich way?\n1. Deploy now (recommended)\n2. Wait for review");
        assert_eq!(listed.question, "Which way?");
        assert_eq!(listed.detail.as_deref(), Some("Tests passed."));
        assert_eq!(
            labels(&listed),
            [("Deploy now", true), ("Wait for review", false)]
        );
        let Some(BotRpcRequest::AnswerBotItem {
            answer_text,
            option_index: None,
            decision_id: None,
            ..
        }) = listed.answer(&[1])
        else {
            panic!("a prose choice answers in words");
        };
        assert!(answer_text.is_some_and(|t| t.contains("Wait for review")));

        let inline = ask("배포 방식을 골라 주세요: (1, 추천) 바로 배포 (2) 내일 배포");
        assert_eq!(inline.question, "배포 방식을 골라 주세요");
        assert_eq!(inline.detail, None);
        assert_eq!(inline.options.len(), 2);

        // Nothing but choices still reads as a question.
        assert_eq!(
            ask("1. Deploy now\n2. Wait").question,
            bi::PICK_CHOICE_TITLE.get()
        );

        let open = ask("Tell me the token.\nIt is on the dashboard.");
        assert_eq!(open.question, "Tell me the token.");
        assert_eq!(open.detail.as_deref(), Some("It is on the dashboard."));
        assert_eq!(labels(&open), [(bi::QUICK_PROCEED.get(), false)]);
    }

    /// The owner's last reply is not what the bot asks next.
    #[test]
    fn an_owners_comment_is_never_shown_as_the_question() {
        let item = waiting(vec![
            event(5, BotItemEventKind::Commented, owner(), "Go ahead"),
            event(6, BotItemEventKind::Status, owner(), "needs_you -> working"),
            event(7, BotItemEventKind::Status, bot(), "status -> needs_you"),
        ]);
        let decision = PendingDecision::of(&item, NOW).unwrap();
        assert_eq!(decision.question, bi::NEEDS_REPLY_TITLE.get());
        assert_eq!(decision.detail, None);
    }
}
