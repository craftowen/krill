//! Shell notices share the component toast stack. Only cards intercept the pointer;
//! the absolute overlay never changes terminal geometry or takes keyboard focus.

use super::*;
use gpui::{Anchor, Entity};
use gpui_component::notification::{
    Notification, NotificationDelivery, NotificationList, NotificationType,
};
use krill_app_core::onboarding::actions::{FixNeed, FixNeeds};
use krill_app_core::ui;

#[cfg(all(test, unix))]
mod tests;

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
enum Kind {
    Link,
    Notice,
    SidebarNotice,
    SidebarPreferenceError,
    SidebarPollError,
    Stalled,
    StartupStall,
    AccountInput,
    ExternalAccountSwitch,
    Fix(String),
    Paste,
}

impl Kind {
    fn key(&self) -> SharedString {
        match self {
            Self::Link => "link-banner".into(),
            Self::Notice => "notice".into(),
            Self::SidebarNotice => "sidebar-notice".into(),
            Self::SidebarPreferenceError => "sidebar-preference-error".into(),
            Self::SidebarPollError => "sidebar-poll-error".into(),
            Self::Stalled => "stalled".into(),
            Self::StartupStall => "agent-startup-stall".into(),
            Self::AccountInput => "account-input-recovery".into(),
            Self::ExternalAccountSwitch => "external-switch-notice".into(),
            Self::Fix(id) => format!("fix-{id}").into(),
            Self::Paste => "multiline-paste-warning".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum NoticeSeverity {
    Info,
    #[default]
    Warning,
    Error,
}

/// Infers severity for legacy direct `self.notice = Some(...)` writes so error messages
/// automatically render with `NotificationType::Error` instead of ambiguous warning styling.
pub(super) fn classify_notice_severity(message: &str) -> NoticeSeverity {
    use krill_app_core::i18n;
    let lower = message.to_ascii_lowercase();
    let failed_ko = i18n::catalog::automations::LAST_RUN_FAILED.in_language(i18n::Language::Ko);
    let error_ko = i18n::catalog::settings::SSH_STATUS_ERROR.in_language(i18n::Language::Ko);
    let failed_active = i18n::catalog::automations::LAST_RUN_FAILED.get();
    let error_active = i18n::catalog::settings::SSH_STATUS_ERROR.get();
    if lower.contains("failed")
        || lower.contains("error")
        || lower.contains("cannot ")
        || lower.contains("unable to")
        || lower.contains("denied")
        || lower.contains("unavailable")
        || message.contains(failed_ko)
        || message.contains(error_ko)
        || (!failed_active.is_empty() && message.contains(failed_active))
        || (!error_active.is_empty() && message.contains(error_active))
    {
        NoticeSeverity::Error
    } else {
        NoticeSeverity::Warning
    }
}

#[derive(Clone, PartialEq, Eq)]
enum Value {
    Text(String),
    Notice {
        seq: u64,
        severity: NoticeSeverity,
        message: String,
    },
    Fix(FixNeed),
    Paste(krill_app_core::security::PendingPaste),
    AccountInput {
        hold: Box<account_input::Hold>,
        cancelling: bool,
    },
    ExternalSwitch(Box<super::external_switch::ExternalSwitchReview>),
}

#[derive(Default)]
pub(super) struct Notifications {
    list: Option<Entity<NotificationList>>,
    /// Remember dismissed/expired values until their source changes. Rendering
    /// an unchanged daemon snapshot must not restart the toast timeout.
    seen: HashMap<Kind, Value>,
    notes: HashMap<Kind, Entity<Notification>>,
    /// Per-session failed handoffs whose recovery card was explicitly closed.
    dismissed_account_input: std::collections::HashSet<account_input::Hold>,
}

impl Shell {
    pub(super) fn sync_notifications(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.notifications.dismissed_account_input.retain(|hold| {
            self.account_holds.get(&(hold.host.clone(), hold.session)) == Some(hold)
        });
        let mut current = Vec::new();
        let (sb_notice, sb_pref_err, sb_poll_err) = {
            let sb = self.sidebar.read(cx);
            (
                sb.notice().map(str::to_owned),
                sb.preference_error().map(str::to_owned),
                sb.poll_error_notice().map(str::to_owned),
            )
        };
        if let Some(message) = self.notice.clone() {
            let severity = if self.notice_seq == 0 {
                classify_notice_severity(&message)
            } else {
                self.notice_severity
            };
            current.push((
                Kind::Notice,
                Value::Notice {
                    seq: self.notice_seq,
                    severity,
                    message,
                },
            ));
        }
        for (kind, message) in [
            (
                Kind::Link,
                matches!(self.link, Link::Failed(_) | Link::Restricted)
                    .then(|| self.link.banner())
                    .flatten(),
            ),
            (Kind::SidebarNotice, sb_notice),
            (Kind::SidebarPreferenceError, sb_pref_err),
            (Kind::SidebarPollError, sb_poll_err),
            (Kind::Stalled, self.stalled_banner()),
            (Kind::StartupStall, self.startup_stall_banner(cx)),
        ] {
            if let Some(message) = message {
                current.push((kind, Value::Text(message)));
            }
        }
        if let Some(needs) = cx.try_global::<FixNeeds>() {
            current.extend(
                needs
                    .items
                    .iter()
                    .cloned()
                    .map(|need| (Kind::Fix(need.check_id.clone()), Value::Fix(need))),
            );
        }
        if let Some(pending) = self.security.pending_paste() {
            current.push((Kind::Paste, Value::Paste(pending.clone())));
        }
        if let Some(hold) = self.cancellable_account_hold()
            && !self.account_input_recovers_silently(&hold, cx)
            && !self.notifications.dismissed_account_input.contains(&hold)
        {
            current.push((
                Kind::AccountInput,
                Value::AccountInput {
                    hold: Box::new(hold),
                    cancelling: self.account_cancel.is_some(),
                },
            ));
        }
        if let Some(review) = &self.external_switch.pending_review {
            current.push((
                Kind::ExternalAccountSwitch,
                Value::ExternalSwitch(Box::new(review.clone())),
            ));
        }
        if current.is_empty() && self.notifications.list.is_none() {
            return;
        }
        let list = self
            .notifications
            .list
            .get_or_insert_with(|| cx.new(|cx| NotificationList::new(window, cx)))
            .clone();
        let removed: Vec<_> = self
            .notifications
            .seen
            .keys()
            .filter(|kind| !current.iter().any(|(key, _)| key == *kind))
            .cloned()
            .collect();
        for kind in removed {
            self.notifications.seen.remove(&kind);
            if let Some(note) = self.notifications.notes.remove(&kind) {
                note.update(cx, |note, cx| note.dismiss(window, cx));
            }
        }
        for (kind, value) in current {
            if self.notifications.seen.get(&kind) == Some(&value) {
                continue;
            }
            self.notifications.seen.insert(kind.clone(), value.clone());
            let shell = cx.entity().downgrade();
            let closed_kind = kind.clone();
            let closed_value = value.clone();
            let close_shell = shell.clone();
            let note = match &value {
                Value::Notice {
                    seq,
                    severity,
                    message,
                } => {
                    let message_text = krill_app_core::i18n::cached_notice(message);
                    let note = match severity {
                        NoticeSeverity::Error => {
                            Notification::new().with_type(NotificationType::Error)
                        }
                        NoticeSeverity::Warning => {
                            Notification::new().with_type(NotificationType::Warning)
                        }
                        NoticeSeverity::Info => {
                            Notification::new().with_type(NotificationType::Info)
                        }
                    }
                    .autohide(true);
                    let marker = kind.key();
                    let note = note.content(move |_, _, _| {
                        div()
                            .w_full()
                            .min_w_0()
                            .whitespace_normal()
                            .debug_selector({
                                let marker = marker.clone();
                                move || marker.to_string()
                            })
                            .child(message_text.clone())
                            .into_any_element()
                    });
                    let click_shell = close_shell.clone();
                    let click_seq = *seq;
                    let click_msg = message.clone();
                    note.on_click(move |_, _, cx| {
                        click_shell
                            .update(cx, |this, cx| {
                                if this.notice_seq == click_seq
                                    && this.notice.as_ref() == Some(&click_msg)
                                {
                                    this.clear_notice();
                                    cx.notify();
                                }
                            })
                            .ok();
                    })
                }
                Value::Text(message) => {
                    let message = krill_app_core::i18n::cached_notice(message);
                    let note = match kind {
                        Kind::Notice
                        | Kind::SidebarNotice
                        | Kind::SidebarPollError
                        | Kind::Stalled
                        | Kind::StartupStall => {
                            Notification::new().with_type(NotificationType::Warning)
                        }
                        Kind::SidebarPreferenceError => {
                            Notification::new().with_type(NotificationType::Error)
                        }
                        Kind::Link if matches!(self.link, Link::Failed(_) | Link::Restricted) => {
                            Notification::new().with_type(NotificationType::Error)
                        }
                        _ => Notification::new().icon(
                            gpui_component::Icon::new(IconName::Info)
                                .text_color(ui::palette(cx).preserve),
                        ),
                    };
                    // State-dependent warnings and errors remain readable until
                    // resolved or dismissed. One-shot notices use the stack's 5s timer.
                    let note = note.autohide(matches!(
                        kind,
                        Kind::Notice | Kind::SidebarNotice
                    ));
                    let marker = kind.key();
                    let note = note.content(move |_, _, _| {
                        div()
                            .w_full()
                            .min_w_0()
                            .whitespace_normal()
                            .debug_selector({
                                let marker = marker.clone();
                                move || marker.to_string()
                            })
                            .child(message.clone())
                            .into_any_element()
                    });
                    if matches!(
                        kind,
                        Kind::Notice
                            | Kind::SidebarNotice
                            | Kind::SidebarPreferenceError
                            | Kind::SidebarPollError
                    ) {
                        let click_shell = close_shell.clone();
                        let click_value = value.clone();
                        let click_kind = kind.clone();
                        note.on_click(move |_, _, cx| {
                            click_shell
                                .update(cx, |this, cx| {
                                    match (&click_kind, &click_value) {
                                        (Kind::SidebarNotice, Value::Text(message)) => {
                                            this.sidebar.update(cx, |sb, cx| {
                                                if sb.notice() == Some(message.as_str()) {
                                                    sb.clear_notice(cx);
                                                }
                                            });
                                        }
                                        (Kind::SidebarPreferenceError, Value::Text(message)) => {
                                            this.sidebar.update(cx, |sb, cx| {
                                                if sb.preference_error() == Some(message.as_str()) {
                                                    sb.clear_preference_error(cx);
                                                }
                                            });
                                        }
                                        (Kind::SidebarPollError, Value::Text(message)) => {
                                            this.sidebar.update(cx, |sb, cx| {
                                                if sb.poll_error() == Some(message.as_str()) {
                                                    sb.clear_poll_error(cx);
                                                }
                                            });
                                        }
                                        _ => {}
                                    }
                                    cx.notify();
                                })
                                .ok();
                        })
                    } else {
                        note
                    }
                }
                Value::Fix(need) => {
                    let need = need.clone();
                    Notification::new()
                        .autohide(need.check_id.starts_with("hook."))
                        .content(move |_, _, cx| {
                            krill_app_core::onboarding::banner::render_need(need.clone(), cx)
                        })
                }
                Value::Paste(pending) => {
                    let pending = pending.clone();
                    Notification::new()
                        .autohide(false)
                        .content(move |_, _, cx| {
                            Self::render_security_notice(&pending, shell.clone(), cx)
                        })
                }
                Value::AccountInput {
                    hold,
                    cancelling,
                } => {
                    let hold = hold.clone();
                    let cancelling = *cancelling;
                    Notification::new()
                        .with_type(NotificationType::Warning)
                        .autohide(false)
                        .content(move |_, _, _| {
                            let shell = shell.clone();
                            let hold = hold.clone();
                            div()
                                .debug_selector(|| "account-input-recovery".into())
                                .flex()
                                .flex_col()
                                .gap_2()
                                .w_full()
                                .min_w_0()
                                .whitespace_normal()
                                .child(krill_app_core::i18n::catalog::settings::ACCOUNT_INPUT_HELD.get())
                                .child(
                                    ui::secondary(
                                        "account-continue-original",
                                        krill_app_core::i18n::catalog::settings::ACCOUNT_CONTINUE_ORIGINAL.get(),
                                    )
                                    .debug_selector(|| "account-continue-original".into())
                                    .disabled(cancelling)
                                    .on_click(move |_, _, cx| {
                                        shell
                                            .update(cx, |this, cx| {
                                                this.continue_original_account(hold.as_ref().clone(), cx);
                                            })
                                            .ok();
                                    }),
                                )
                                .into_any_element()
                        })
                }
                Value::ExternalSwitch(review) => Self::external_switch_note(review, shell.clone()),
            }
            .id1::<Kind>(kind.key())
            .placement(Anchor::TopRight)
            .delivery(NotificationDelivery::InApp)
            .font_family(ui::FONT_UI)
            .text_size(ui::TEXT_SM)
            .rounded(ui::RADIUS_LG)
            .shadow_lg()
            .on_close(move |_, cx| {
                close_shell
                    .update(cx, |this, cx| {
                        match (&closed_kind, &closed_value) {
                            (
                                Kind::Notice,
                                Value::Notice {
                                    seq,
                                    message,
                                    ..
                                },
                            ) if this.notice_seq == *seq && this.notice.as_ref() == Some(message) =>
                            {
                                this.clear_notice();
                            }
                            (Kind::SidebarNotice, Value::Text(message)) => {
                                this.sidebar.update(cx, |sb, cx| {
                                    if sb.notice() == Some(message.as_str()) {
                                        sb.clear_notice(cx);
                                    }
                                });
                            }
                            (Kind::SidebarPreferenceError, Value::Text(message)) => {
                                this.sidebar.update(cx, |sb, cx| {
                                    if sb.preference_error() == Some(message.as_str()) {
                                        sb.clear_preference_error(cx);
                                    }
                                });
                            }
                            (Kind::SidebarPollError, Value::Text(message)) => {
                                this.sidebar.update(cx, |sb, cx| {
                                    if sb.poll_error() == Some(message.as_str()) {
                                        sb.clear_poll_error(cx);
                                    }
                                });
                            }
                            (Kind::Paste, Value::Paste(pending))
                                if this.security.pending_paste() == Some(pending) =>
                            {
                                this.cancel_pending_paste(cx);
                            }
                            (Kind::Fix(id), Value::Fix(need))
                                if cx
                                    .try_global::<FixNeeds>()
                                    .is_some_and(|needs| needs.items.contains(need)) =>
                            {
                                krill_app_core::onboarding::actions::dismiss_need(id, cx);
                            }
                            (Kind::AccountInput, Value::AccountInput { hold, .. })
                                if this.notifications.seen.get(&Kind::AccountInput)
                                    == Some(&closed_value)
                                    && this.cancellable_account_hold().as_ref() == Some(hold.as_ref()) =>
                            {
                                this.notifications.dismissed_account_input.insert(hold.as_ref().clone());
                                this.notifications.seen.remove(&Kind::AccountInput);
                                this.notifications.notes.remove(&Kind::AccountInput);
                            }
                            (Kind::ExternalAccountSwitch, Value::ExternalSwitch(review)) => {
                                this.dismiss_external_switch(review, cx);
                            }
                            _ => {}
                        }
                        cx.notify();
                    })
                    .ok();
            });
            // Keep the newly mounted entity through the public list API so a
            // resolved source can dismiss that card without clearing other kinds.
            let mounted = list.update(cx, |list, cx| {
                let before: Vec<_> = list.notifications().iter().map(Entity::entity_id).collect();
                list.push(note, window, cx);
                list.notifications()
                    .into_iter()
                    .find(|note| !before.contains(&note.entity_id()))
            });
            if let Some(note) = mounted {
                self.notifications.notes.insert(kind, note);
            }
        }
    }

    fn external_switch_note(
        review: &super::external_switch::ExternalSwitchReview,
        shell: gpui::WeakEntity<Self>,
    ) -> Notification {
        use krill_app_core::i18n::catalog::external_switch as text;
        use krill_app_core::settings::RunningSessionSwitchPolicy as Policy;
        let review = review.clone();
        let actionable = review.actionable();
        let note = if actionable {
            Notification::new().with_type(NotificationType::Warning)
        } else {
            Notification::new().with_type(NotificationType::Info)
        };
        note.autohide(!actionable).content(move |_, _, _| {
            let mut card = div()
                .debug_selector(|| "external-switch-notice".into())
                .flex()
                .flex_col()
                .gap_2()
                .w_full()
                .min_w_0()
                .whitespace_normal()
                .child(review.title())
                .children(review.summary());
            if actionable {
                let mut actions = div().flex().gap_2();
                if let Some(label) = review.review_label() {
                    let open = shell.clone();
                    actions = actions.child(
                        ui::primary("external-switch-review-action", label)
                            .debug_selector(|| "external-switch-review-action".into())
                            .on_click(move |_, _, cx| {
                                open.update(cx, Shell::open_external_switch_review).ok();
                            }),
                    );
                }
                let close = shell.clone();
                let dismissed = review.clone();
                let label = if review.policy == Policy::Ask {
                    text::KEEP.get()
                } else {
                    text::OK.get()
                };
                actions = actions.child(
                    ui::secondary("external-switch-dismiss", label)
                        .debug_selector(|| "external-switch-dismiss".into())
                        .on_click(move |_, _, cx| {
                            close
                                .update(cx, |this, cx| this.dismiss_external_switch(&dismissed, cx))
                                .ok();
                        }),
                );
                card = card.child(actions);
            }
            card.into_any_element()
        })
    }

    pub(super) fn has_notifications(&self, cx: &App) -> bool {
        self.notifications
            .list
            .as_ref()
            .is_some_and(|list| !list.read(cx).notifications().is_empty())
    }

    pub(super) fn notification_overlay(&self) -> Option<AnyElement> {
        let list = self.notifications.list.as_ref()?;
        Some(
            div()
                .absolute()
                .inset_0()
                .bottom(ui::STATUS_BAR_HEIGHT)
                .debug_selector(|| "shell-toasts".into())
                .child(list.clone())
                .into_any_element(),
        )
    }
}

#[cfg(all(test, unix))]
mod seq_tests {
    use super::*;
    use crate::shell::tests::{open, state_path};
    use gpui::TestAppContext;

    #[gpui::test]
    fn repeated_identical_error_notice_retriggers_via_notice_seq(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (view, cx) = open(cx, state_path("toast-notice-seq-repeat"));

        assert_eq!(
            classify_notice_severity("Action failed: connection refused"),
            NoticeSeverity::Error
        );
        assert_eq!(
            classify_notice_severity("세션 재시작됨"),
            NoticeSeverity::Warning
        );

        view.update(cx, |s, cx| {
            s.set_error_notice("RPC failed: daemon busy");
            assert_eq!(s.notice_seq, 1);
            assert_eq!(s.notice_severity, NoticeSeverity::Error);
            cx.notify();
        });
        cx.run_until_parked();

        let first_id = view.read_with(cx, |s, _| s.notifications.notes[&Kind::Notice].entity_id());

        // Repeating the exact same error text increments notice_seq and mounts a fresh toast.
        view.update(cx, |s, cx| {
            s.set_error_notice("RPC failed: daemon busy");
            assert_eq!(s.notice_seq, 2);
            cx.notify();
        });
        cx.run_until_parked();

        let second_id = view.read_with(cx, |s, _| s.notifications.notes[&Kind::Notice].entity_id());
        assert_ne!(
            first_id, second_id,
            "identical repeated error must re-trigger toast via monotonic notice_seq"
        );
    }
}
