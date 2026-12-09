//! 앱 안 피드백 보내기. 사용자가 쓴 글과 Krill 버전·OS·아키텍처만 `errors.krill.page/v1/feedback`으로 보낸다.

use std::io;
use std::path::Path;
use std::time::Duration;

use gpui::{Context, Window, div, prelude::*};
use gpui_component::Disableable as _;
use gpui_component::input::{Textarea, TextareaState};

use super::{SettingsView, layout};
use crate::i18n::catalog::settings as text;

const ENDPOINT: &str = "https://errors.krill.page/v1/feedback";
/// 로컬 수신기 시험용 주소 덮어쓰기(`http://127.0.0.1:<port>/v1/feedback` 등).
const ENDPOINT_VAR: &str = "KRILL_FEEDBACK_ENDPOINT";
/// 수신기(`services/errors/src/feedback.js`)와 같은 글자 수 상한.
pub(super) const MAX_CHARS: usize = 4000;
const MAX_URL_BYTES: usize = 2048;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Endpoint {
    url: String,
    loopback_http: bool,
}

impl Endpoint {
    fn parse(raw: &str) -> io::Result<Self> {
        let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "invalid feedback endpoint");
        if raw.len() > MAX_URL_BYTES
            || raw.chars().any(|c| c.is_control() || c.is_whitespace())
            || raw.contains(['\\', '@', '?', '#', '"'])
        {
            return Err(invalid());
        }
        let (scheme, rest) = raw.split_once("://").ok_or_else(invalid)?;
        let authority = rest.split('/').next().unwrap_or_default();
        let host = if authority.starts_with('[') {
            authority
                .find(']')
                .and_then(|end| authority.get(..=end))
                .unwrap_or_default()
        } else {
            authority.split(':').next().unwrap_or_default()
        };
        if host.is_empty() {
            return Err(invalid());
        }
        let loopback = matches!(
            host.to_ascii_lowercase().as_str(),
            "127.0.0.1" | "localhost" | "[::1]"
        );
        match scheme {
            "https" => Ok(Self {
                url: raw.to_owned(),
                loopback_http: false,
            }),
            "http" if loopback => Ok(Self {
                url: raw.to_owned(),
                loopback_http: true,
            }),
            _ => Err(invalid()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Status {
    Sending,
    Sent,
    Failed,
}

/// 보낼 글. 앞뒤 공백(BOM 포함)을 빼고 비었으면 `None`, 상한을 넘으면 잘라 낸다.
pub(super) fn message(raw: &str) -> Option<String> {
    let trimmed = raw.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    (!trimmed.is_empty()).then(|| {
        trimmed
            .chars()
            .take(MAX_CHARS)
            .collect::<String>()
            .trim_end_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
            .to_owned()
    })
}

fn body(message: &str) -> String {
    serde_json::json!({
        "message": message,
        "release": krill_proto::release_version(),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
    })
    .to_string()
}

/// 한 번 보낸다(백그라운드 스레드에서 부른다). 테스트·미초기화 빌드·비운영 상태 폴더에서는
/// `KRILL_FEEDBACK_ENDPOINT`를 명시하지 않으면 운영 수신기로 보내지 않는다.
pub(super) fn send_with_state(message: &str, state: Option<&Path>) -> io::Result<()> {
    let endpoint = match std::env::var(ENDPOINT_VAR) {
        Ok(url) => Endpoint::parse(&url)?,
        Err(_)
            if cfg!(test)
                || krill_log::is_test_process()
                || !krill_proto::build_info_initialized()
                || state.is_some_and(|dir| {
                    !krill_proto::error_reporting::is_production_state_dir(dir)
                }) =>
        {
            return Err(io::Error::other("feedback upload disabled in tests"));
        }
        Err(_) => Endpoint {
            url: ENDPOINT.to_owned(),
            loopback_http: false,
        },
    };
    let proto = if endpoint.loopback_http {
        "=http"
    } else {
        "=https"
    };
    let body = body(message);
    let output = super::child::output_with_stdin(
        crate::platform::background_command(crate::updater::system_tool("curl")).args([
            "--disable",
            "--fail",
            "--silent",
            "--globoff",
            "--proto",
            proto,
            "--connect-timeout",
            "10",
            "--max-time",
            "20",
            "--header",
            "Content-Type: application/json",
            "--header",
            "Expect:",
            "--data-binary",
            "@-",
            "--url",
            &endpoint.url,
        ]),
        body.as_bytes(),
        Duration::from_secs(25),
        4096,
    )?;
    if output.status.success() {
        Ok(())
    } else {
        Err(io::Error::other("feedback upload failed"))
    }
}

impl SettingsView {
    pub(super) fn render_feedback_page(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let p = crate::ui::palette(cx);
        let input = if let Some(input) = self.feedback_input.clone() {
            if self.feedback_input_sub.is_none() {
                self.feedback_last_value = input.read(cx).value().to_string();
                self.feedback_input_sub = Some(cx.observe(&input, |this, input, cx| {
                    let current = input.read(cx).value();
                    if this.feedback_last_value != current.as_ref() {
                        this.feedback_last_value = current.to_string();
                        if matches!(this.feedback_status, Some(Status::Sent | Status::Failed)) {
                            this.feedback_status = None;
                        }
                    }
                    cx.notify();
                }));
            }
            input
        } else {
            let input = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(6, 14)
                    .placeholder(text::FEEDBACK_PLACEHOLDER.get())
            });
            self.feedback_last_value.clear();
            self.feedback_input_sub = Some(cx.observe(&input, |this, input, cx| {
                let current = input.read(cx).value();
                if this.feedback_last_value != current.as_ref() {
                    this.feedback_last_value = current.to_string();
                    if matches!(this.feedback_status, Some(Status::Sent | Status::Failed)) {
                        this.feedback_status = None;
                    }
                }
                cx.notify();
            }));
            self.feedback_input = Some(input.clone());
            input
        };
        crate::i18n::sync_textarea_placeholder(
            &input,
            text::FEEDBACK_PLACEHOLDER.get(),
            window,
            cx,
        );
        let sending = self.feedback_status == Some(Status::Sending);
        let empty = message(&input.read(cx).value()).is_none();
        let status = self.feedback_status.and_then(|status| match status {
            Status::Sending => None,
            Status::Sent => Some((text::FEEDBACK_SENT.get(), p.muted_foreground)),
            Status::Failed => Some((text::FEEDBACK_FAILED.get(), p.destructive)),
        });
        div().child(
            layout::card(p)
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    Textarea::new(&input)
                        .disabled(sending)
                        .aria_label(text::TAB_FEEDBACK.get()),
                )
                .child(
                    layout::controls()
                        .justify_between()
                        .child(
                            div()
                                .debug_selector(|| "admin-feedback-status".into())
                                .min_w_0()
                                .text_size(crate::ui::TEXT_XS)
                                .when_some(status, |d, (msg, color)| {
                                    d.text_color(color).child(msg)
                                }),
                        )
                        .child(
                            layout::primary("admin-feedback-send", text::FEEDBACK_SEND.get())
                                .debug_selector(|| "admin-feedback-send".into())
                                .loading(sending)
                                .disabled(sending || empty)
                                .on_click(cx.listener(|this, _, _, cx| this.send_feedback(cx))),
                        ),
                ),
        )
    }

    fn send_feedback(&mut self, cx: &mut Context<Self>) {
        let Some(input) = &self.feedback_input else {
            return;
        };
        let Some(msg) = message(&input.read(cx).value()) else {
            return;
        };
        if self.feedback_status == Some(Status::Sending) {
            return;
        }
        let state = super::state_dir(cx);
        self.feedback_status = Some(Status::Sending);
        self.file_job(
            "feedback-send",
            move || send_with_state(&msg, state.as_deref()),
            |this, result, cx| {
                this.feedback_status = Some(if result.is_ok() {
                    // 보낸 글은 지운다. 다음에 그릴 때 빈 입력을 새로 만든다.
                    this.feedback_input = None;
                    this.feedback_input_sub = None;
                    this.feedback_last_value.clear();
                    Status::Sent
                } else {
                    Status::Failed
                });
                cx.notify();
            },
            cx,
        );
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_trims_rejects_blank_and_caps_length() {
        assert_eq!(message("  \n "), None);
        assert_eq!(message("\u{feff} \t\u{feff}"), None);
        assert_eq!(
            message("  탭이 안 닫혀요\n").as_deref(),
            Some("탭이 안 닫혀요")
        );
        assert_eq!(
            message(&"가".repeat(MAX_CHARS + 5)).map(|m| m.chars().count()),
            Some(MAX_CHARS)
        );
    }

    #[test]
    fn endpoint_parse_enforces_https_or_loopback_http() {
        assert!(Endpoint::parse("https://errors.krill.page/v1/feedback").is_ok());
        assert!(Endpoint::parse("http://127.0.0.1:8787/v1/feedback").is_ok());
        assert!(Endpoint::parse("http://localhost:8787/v1/feedback").is_ok());
        assert!(Endpoint::parse("http://[::1]:8787/v1/feedback").is_ok());
        for bad in [
            "",
            "http://errors.krill.page/v1/feedback",
            "ftp://errors.krill.page/v1/feedback",
            "https://user:pw@errors.krill.page/v1/feedback",
            "https://errors.krill.page/v1/feedback?a=1",
            "https://errors.krill.page/v1/feedback\n",
        ] {
            assert!(Endpoint::parse(bad).is_err(), "must reject {bad:?}");
        }
    }

    #[test]
    fn body_carries_only_message_version_and_platform() {
        let value: serde_json::Value = serde_json::from_str(&body("@hi \"q\"")).unwrap();
        let object = value.as_object().unwrap();
        assert_eq!(object.len(), 4);
        assert_eq!(object["message"], "@hi \"q\"");
        assert_eq!(object["release"], krill_proto::release_version());
        assert!(["macos", "windows", "linux"].contains(&object["os"].as_str().unwrap()));
    }

    #[gpui::test]
    fn feedback_send_enables_when_typing_inside_child_settings_view(cx: &mut gpui::TestAppContext) {
        struct Host(gpui::Entity<SettingsView>);
        impl Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(self.0.clone())
            }
        }
        cx.update(gpui_component::init);
        let (host, vcx) = cx.add_window_view(|_, cx| {
            let view = cx.new(|cx| {
                let mut v = SettingsView::new(cx);
                v.set_tab(super::super::AdminTab::Feedback, cx);
                v
            });
            Host(view)
        });
        let view = vcx.update(|_, cx| host.read(cx).0.clone());
        vcx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(800.)));
        vcx.run_until_parked();

        // Clicking Send while empty must remain disabled and do nothing.
        let send = vcx
            .debug_bounds("admin-feedback-send")
            .expect("missing admin-feedback-send");
        vcx.simulate_click(send.center(), gpui::Modifiers::default());
        vcx.run_until_parked();
        view.read_with(vcx, |v, _| assert_eq!(v.feedback_status, None));

        // Focus textarea and type directly without touching SettingsView — observer must notify
        // SettingsView so Send enables immediately.
        vcx.update(|window, cx| {
            let input = view
                .read(cx)
                .feedback_input
                .clone()
                .expect("feedback_input");
            input.update(cx, |s, cx| s.focus(window, cx));
        });
        vcx.run_until_parked();
        vcx.simulate_input("키보드 입력이 전송 버튼을 켜야 합니다");
        vcx.run_until_parked();

        let send = vcx
            .debug_bounds("admin-feedback-send")
            .expect("missing admin-feedback-send");
        vcx.simulate_click(send.center(), gpui::Modifiers::default());
        vcx.run_until_parked();
        view.read_with(vcx, |v, _| {
            assert_eq!(
                v.feedback_status,
                Some(Status::Failed),
                "typing into feedback textarea inside a child SettingsView must enable Send"
            );
        });

        // Editing text after failure must clear the stale Failed status immediately.
        vcx.update(|window, cx| {
            let input = view
                .read(cx)
                .feedback_input
                .clone()
                .expect("feedback_input");
            input.update(cx, |s, cx| s.focus(window, cx));
        });
        vcx.run_until_parked();
        vcx.simulate_input("!");
        vcx.run_until_parked();
        view.read_with(vcx, |v, _| {
            assert_eq!(
                v.feedback_status, None,
                "editing feedback input after failure must clear stale status"
            );
        });
    }
}
