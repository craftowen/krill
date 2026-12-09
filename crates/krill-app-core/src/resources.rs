//! Resource Manager 경량판(MK-071). 사이드바 아래 접이식 구역: 펼친 동안 [`POLL`]마다 krilld에 측정값
//! ([`krill_proto::resources`])을 묻고 앱·데몬(krilld+holder)·세션별 메모리와 디스크를 보인다. 값은 krilld가 읽은 커널
//! `phys_footprint` 그대로라 `footprint(1)`과 같은 기준이다. 데몬 재시작·세션 종료는 확인 대화상자에서 고른 뒤에만
//! 보낸다. 재시작 뒤 재연결은 셸의 감시 연결이 맡는다(MK-026). [`FEAT_RESOURCES`]를 광고하지 않는 이전 krilld에는
//! 아무 요청도 보내지 않고 "데몬 업데이트 필요"를 보인다.

use std::io::{self, Read, Write};
use std::sync::Arc;
use std::time::Duration;

use gpui::{Context, Entity, EventEmitter, PromptLevel, Task, WeakEntity, Window, div, prelude::*};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{IconName, Sizable as _};
use krill_proto::SessionId;
use krill_proto::control::{FEAT_CONTROL, Reply, Request};
use krill_proto::daemon;
use krill_proto::ipc::{self, ClientRole};
use krill_proto::resources::{Action, FEAT_RESOURCES, Resources};
use krill_proto::screen::Msg as _;

/// 펼친 동안의 조회 간격.
const POLL: Duration = Duration::from_secs(2);
const TIMEOUT: Duration = Duration::from_secs(5);

use crate::hosts::HostTarget;
use crate::i18n::catalog::resources as text;
use crate::sidebar::Sidebar;

/// 행 클릭으로 해당 세션을 메인 창에 보인다. [`krill_app::agent_history::Open`]과 같은 규약.
#[derive(Debug, Clone, Copy)]
pub struct Open(pub SessionId);
impl EventEmitter<Open> for Panel {}

/// 제어 요청 하나. gpui 테스트는 인메모리 구현을 쓴다(CONVENTIONS §6).
pub type Call = Arc<dyn Fn(&Request) -> io::Result<Reply> + Send + Sync>;

fn daemon_call() -> Call {
    daemon_call_for(None)
}

pub fn daemon_call_for(target: Option<HostTarget>) -> Call {
    if target.is_none()
        && (cfg!(test)
            || (krill_log::is_test_process() && !krill_proto::daemon::state_dir_isolated()))
    {
        return Arc::new(|_| {
            Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "daemon disabled in unit tests",
            ))
        });
    }
    Arc::new(move |req| {
        let hello = daemon::client_hello(ClientRole::App, "krill-app-resources");
        let target = match &target {
            Some(t) => t.clone(),
            None => HostTarget::local_dev()?,
        };
        let conn = target.connect(&hello).map_err(io::Error::other)?;
        let mut sock = conn.stream;
        sock.set_read_timeout(Some(TIMEOUT))?;
        sock.set_write_timeout(Some(TIMEOUT))?;
        exchange(conn.negotiated.features, &mut sock, req)
    })
}

/// 협상한 `features`에 [`FEAT_RESOURCES`]가 없으면 아무것도 쓰지 않고 `Unsupported`(이전 krilld는 variant를 모른다).
fn exchange(features: u64, sock: &mut (impl Read + Write), req: &Request) -> io::Result<Reply> {
    let need = FEAT_CONTROL | FEAT_RESOURCES;
    if features & need != need {
        return Err(io::ErrorKind::Unsupported.into());
    }
    sock.write_all(&req.encode()?)?;
    let (kind, bytes) = ipc::read_frame(sock)?.ok_or(io::ErrorKind::UnexpectedEof)?;
    Ok(Reply::decode(kind, &bytes)?)
}

/// 바이트를 `footprint(1)`과 같은 1024 기준 MB로, 소수 한 자리(반올림).
#[must_use]
pub fn mb(bytes: u64) -> String {
    const MIB: u64 = 1 << 20;
    let tenths = bytes.saturating_mul(10).saturating_add(MIB / 2) / MIB;
    format!("{}.{} MB", tenths / 10, tenths % 10)
}

/// Workspace recency is the newest session activity, keeping its PTYs together.
fn session_order(
    sessions: &[krill_proto::resources::SessionUsage],
    mut metadata: impl FnMut(SessionId) -> (Option<krill_hosts::ssh::HostPath>, u64),
) -> Vec<usize> {
    use std::cmp::Reverse;
    use std::collections::BTreeMap;
    let metadata: Vec<_> = sessions.iter().map(|s| metadata(s.session)).collect();
    let mut activity = BTreeMap::new();
    for (workspace, timestamp) in &metadata {
        if let Some(workspace) = workspace {
            let latest = activity.entry(workspace).or_insert(0);
            *latest = (*latest).max(*timestamp);
        }
    }
    let mut order: Vec<_> = (0..sessions.len()).collect();
    order.sort_by_key(|&i| {
        let (workspace, timestamp) = &metadata[i];
        (
            workspace.is_none(),
            Reverse(
                workspace
                    .as_ref()
                    .and_then(|w| activity.get(w))
                    .copied()
                    .unwrap_or(0),
            ),
            workspace,
            Reverse(*timestamp),
            sessions[i].session,
        )
    });
    order
}

fn popover_height(available: f32) -> f32 {
    available.clamp(0., f32::from(crate::ui::DIALOG_WIDTH))
}

pub struct Panel {
    call: Call,
    open: bool,
    visible: bool,
    data: Option<Resources>,
    /// 연결한 krilld가 [`FEAT_RESOURCES`]를 광고하지 않는다.
    outdated: bool,
    note: Option<String>,
    poll: Option<Task<()>>,
    /// OWE-652: 바깥 클릭으로 닫힌 시각. 같은 제스처의 헤더 클릭이 다시 열지 않게 한다.
    dismissed_at: Option<std::time::Instant>,
    /// OWE-851: 세션 행에 `세션 N` 대신 워크트리·에이전트 이름을 보이기 위한 사이드바.
    sidebar: Option<WeakEntity<Sidebar>>,
}

impl std::fmt::Debug for Panel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Panel")
            .field("open", &self.open)
            .field("data", &self.data)
            .finish_non_exhaustive()
    }
}

impl Default for Panel {
    fn default() -> Self {
        Self::new(daemon_call())
    }
}

impl Panel {
    #[must_use]
    pub fn new(call: Call) -> Self {
        Self {
            call,
            open: false,
            visible: true,
            data: None,
            outdated: false,
            note: None,
            poll: None,
            dismissed_at: None,
            sidebar: None,
        }
    }

    /// OWE-851: 세션 행 라벨용 사이드바를 연결한다(읽기만 하고 구독하지 않는다).
    pub fn set_sidebar(&mut self, sidebar: &Entity<Sidebar>) {
        self.sidebar = Some(sidebar.downgrade());
    }

    /// OWE-851: `Esc`로 닫기 위한 열림 상태.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// OWE-851: 행 라벨. 에이전트 → 워크트리 이름 순으로, 모르면 `세션 N`.
    fn session_name(&self, cx: &gpui::App, id: SessionId) -> String {
        let named = self
            .sidebar
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .and_then(|sidebar| {
                let sidebar = sidebar.read(cx);
                sidebar.session(id).map(|s| sidebar.session_who(s))
            });
        named.unwrap_or_else(|| format!("{} {}", text::SESSION.get(), id.0))
    }

    /// Pause measurements while the owning window/page is hidden; reopen catches up immediately.
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        if self.open {
            self.poll = if visible {
                Some(self.start_poll(cx))
            } else {
                None
            };
        }
    }

    /// 펼치면 조회를 시작하고, 접으면 멈춘다(접힌 동안 데몬에 묻지 않는다).
    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        if self.open {
            self.close(cx);
            return;
        }
        self.open = true;
        if self.visible {
            self.poll = Some(self.start_poll(cx));
        }
        cx.notify();
    }

    /// OWE-652: 바깥 클릭·다른 팝오버가 열릴 때 닫는다. 폴링도 함께 멈춘다.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        if self.open {
            self.open = false;
            self.poll = None;
            cx.notify();
        }
    }

    /// OWE-652: 팝오버 밖 마우스 눌림에 닫는다. 같은 제스처의 헤더 클릭이
    /// 다시 열지 않게 시각을 남긴다(클릭은 마우스 뗌 뒤에 온다).
    fn on_outside_down(&mut self, cx: &mut Context<Self>) {
        self.close(cx);
        self.dismissed_at = Some(std::time::Instant::now());
    }

    /// OWE-652: 헤더 클릭. 바깥 닫기와 같은 제스처(약 150ms 안)면 닫힌 채로 둔다.
    fn on_toggle_click(&mut self, cx: &mut Context<Self>) {
        let same_gesture = self
            .dismissed_at
            .take()
            .is_some_and(|at| at.elapsed() < std::time::Duration::from_millis(150));
        if !same_gesture {
            self.toggle(cx);
        }
    }

    fn start_poll(&self, cx: &mut Context<Self>) -> Task<()> {
        let call = Arc::clone(&self.call);
        cx.spawn(async move |this, cx| {
            loop {
                let call = Arc::clone(&call);
                let got = cx
                    .background_executor()
                    .spawn(async move { call(&Request::Resources(Action::Query)) })
                    .await;
                let alive = this.update(cx, |this, cx| {
                    let previous_outdated = this.outdated;
                    this.outdated =
                        matches!(&got, Err(e) if e.kind() == io::ErrorKind::Unsupported);
                    let data = match got {
                        Ok(Reply::Resources(r)) => Some(r),
                        Ok(_) | Err(_) => None,
                    };
                    if this.data != data || this.outdated != previous_outdated {
                        this.data = data;
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    return;
                }
                cx.background_executor().timer(POLL).await;
            }
        })
    }

    /// 확인 대화상자에서 첫 버튼을 고르면 `req`를 보낸다. 결과는 `note`에 남긴다.
    fn confirm(
        &mut self,
        prompt: (&str, &str, &str),
        req: Request,
        sent: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (title, detail, yes) = prompt;
        let answer = window.prompt(
            PromptLevel::Warning,
            title,
            Some(detail),
            &[yes, text::CANCEL.get()],
            cx,
        );
        let call = Arc::clone(&self.call);
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let got = cx
                .background_executor()
                .spawn(async move { call(&req) })
                .await;
            this.update(cx, |this, cx| {
                this.note = Some(match got {
                    Ok(Reply::Failed(f)) => f.to_string(),
                    Ok(_) => sent.to_owned(),
                    Err(e) => e.to_string(),
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn confirm_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = (
            text::RESTART_TITLE.get(),
            text::RESTART_DETAIL.get(),
            text::RESTART.get(),
        );
        let req = Request::Resources(Action::RestartDaemon);
        self.confirm(prompt, req, text::RESTART_SENT.get(), window, cx);
    }

    pub fn confirm_kill(
        &mut self,
        session: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = text::KILL_TITLE_NAMED.format(&[("name", &self.session_name(cx, session))]);
        let prompt = (
            title.as_str(),
            text::KILL_DETAIL.get(),
            text::KILL_CONFIRM.get(),
        );
        let req = Request::Close { session };
        self.confirm(prompt, req, text::KILL_SENT.get(), window, cx);
    }

    /// 상태바 토글 버튼(OWE-856: 버튼 역할·이름 노출).
    fn render_toggle(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let p = crate::ui::palette(cx);
        let tooltip_text = match &self.data {
            Some(r) => {
                let daemon = r.daemon.saturating_add(r.holder.unwrap_or(0));
                format!(
                    "{} · {}: {} · {}: {} · {}: {}",
                    text::TITLE.get(),
                    text::TOTAL.get(),
                    mb(r.total()),
                    text::APP.get(),
                    r.client.map_or_else(|| "-".to_owned(), mb),
                    text::DAEMON.get(),
                    mb(daemon),
                )
            }
            None => text::TITLE.get().to_owned(),
        };
        let total_label = self.data.as_ref().map(|r| mb(r.total()));
        div()
            .id("resources-toggle")
            .debug_selector(|| "resources-toggle".into())
            .role(gpui::Role::Button)
            .tab_index(0)
            .aria_label(tooltip_text.clone())
            .flex()
            .items_center()
            .gap_1()
            .px_1()
            .h(crate::ui::STATUS_BAR_BUTTON_HEIGHT)
            .rounded(crate::ui::RADIUS_XS)
            .cursor_pointer()
            .text_size(crate::ui::TEXT_XS)
            .text_color(if self.open {
                p.foreground
            } else {
                p.muted_foreground
            })
            .hover(|d| d.bg(p.accent).text_color(p.accent_foreground))
            .child(
                gpui_component::Icon::default()
                    .data(crate::ui::icons::MEMORY_STICK_SVG)
                    .with_size(gpui_component::Size::XSmall),
            )
            .children(total_label)
            .tooltip(move |window, cx| {
                crate::ui::tooltip_view("resources-toggle", tooltip_text.clone(), window, cx)
            })
            .on_click(cx.listener(|this, _, _, cx| this.on_toggle_click(cx)))
    }
}

fn row(label: impl Into<String>, value: impl Into<String>, p: &crate::ui::Palette) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .py_0p5()
        .text_size(crate::ui::TEXT_XS)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(p.muted_foreground)
                .child(label.into()),
        )
        .child(
            div()
                .flex_none()
                .font_family(crate::ui::FONT_MONO)
                .text_color(p.popover_foreground)
                .child(value.into()),
        )
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = crate::ui::palette(cx);
        let header = self.render_toggle(cx);
        let popover = self.open.then(|| {
            let content =
                match &self.data {
                    None => {
                        let why = if self.outdated {
                            text::OUTDATED.get()
                        } else {
                            text::FAILED.get()
                        };
                        div()
                            .py_1()
                            .text_size(crate::ui::TEXT_XS)
                            .text_color(p.muted_foreground)
                            .child(why)
                    }
                    Some(r) => {
                        let daemon = r.daemon.saturating_add(r.holder.unwrap_or(0));
                        let sidebar = self.sidebar.as_ref().and_then(WeakEntity::upgrade);
                        let order = session_order(&r.sessions, |id| {
                            let Some(sidebar) = &sidebar else {
                                return (None, 0);
                            };
                            let sidebar = sidebar.read(cx);
                            let host = crate::hosts::HostId::Local;
                            let Some(session) = sidebar.session_on(&host, id) else {
                                return (None, 0);
                            };
                            let folder = session.worktree.as_deref().or(session.cwd.as_deref());
                            let workspace = folder.map(|folder| {
                                let root = sidebar
                                    .workspace_for_path_on(&host, folder)
                                    .unwrap_or_else(|| folder.to_owned());
                                krill_hosts::ssh::HostPath::new(host, root)
                            });
                            (workspace, session.status.since_unix_ns)
                        });
                        div()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(row(
                                text::APP.get(),
                                r.client.map_or_else(|| "-".to_owned(), mb),
                                p,
                            ))
                            .child(row(text::DAEMON.get(), mb(daemon), p))
                            .children(order.into_iter().filter_map(|i| r.sessions.get(i)).map(
                                |s| {
                                    let id = s.session;
                                    let value = if s.processes == 0 {
                                        text::EXITED.get().to_owned()
                                    } else {
                                        mb(s.footprint)
                                    };
                                    // OWE-851: `세션 N` 대신 워크트리·에이전트 이름을 보이고,
                                    // 클릭하면 메인 창 해당 세션으로 이동한다.
                                    div()
                                        .id(("resources-session", id.0))
                                        .debug_selector(move || {
                                            format!("resources-session-{}", id.0)
                                        })
                                        .role(gpui::Role::Button)
                                        .aria_label(self.session_name(cx, id))
                                        .tab_index(0)
                                        .cursor_pointer()
                                        .rounded(crate::ui::RADIUS_XS)
                                        .hover(|d| d.bg(p.accent))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.close(cx);
                                            cx.emit(Open(id));
                                        }))
                                        .child(
                                            row(self.session_name(cx, id), value, p).child(
                                                div()
                                                    .flex_none()
                                                    .ml_2()
                                                    .pl_2()
                                                    .border_l_1()
                                                    .border_color(p.border)
                                                    .child(
                                                        crate::ui::button_with_tooltip(
                                                            Button::new(("resources-kill", id.0))
                                                                .ghost()
                                                                .xsmall()
                                                                .icon(IconName::Close),
                                                            format!("resources-kill-{}", id.0),
                                                            text::KILL_CONFIRM.get(),
                                                        )
                                                        .debug_selector(move || {
                                                            format!("resources-kill-{}", id.0)
                                                        })
                                                        .accessibility_label(
                                                            text::KILL_CONFIRM.get(),
                                                        )
                                                        .on_click(cx.listener(
                                                            move |this, _, window, cx| {
                                                                cx.stop_propagation();
                                                                this.confirm_kill(id, window, cx);
                                                            },
                                                        )),
                                                    ),
                                            ),
                                        )
                                },
                            ))
                            .child(row(text::DISK.get(), mb(r.disk), p))
                            .child(
                                div()
                                    .mt_1()
                                    .pt_1()
                                    .border_t_1()
                                    .border_color(p.border)
                                    .child(row(text::TOTAL.get(), mb(r.total()), p)),
                            )
                    }
                };
            let restart = (!self.outdated).then(|| {
                crate::ui::secondary("resources-restart", text::RESTART.get())
                    .debug_selector(|| "resources-restart".into())
                    .mt_2()
                    .on_click(cx.listener(|this, _, window, cx| this.confirm_restart(window, cx)))
            });
            div()
                .id("resources-popover")
                .debug_selector(|| "resources-popover".into())
                .absolute()
                .bottom(gpui::px(26.))
                .right(gpui::px(0.))
                .w(gpui::px(260.))
                .max_w((window.viewport_size().width - crate::ui::SPACE_4 * 2.).max(gpui::px(0.)))
                .max_h(gpui::px(popover_height(f32::from(
                    window.viewport_size().height - crate::ui::SPACE_4 * 3.,
                ))))
                .overflow_y_scroll()
                .p_3()
                .rounded(crate::ui::RADIUS_MD)
                .bg(p.popover)
                .font_family(crate::ui::FONT_UI)
                .text_size(crate::ui::TEXT_XS)
                .text_color(p.popover_foreground)
                .border_1()
                .border_color(p.border)
                .shadow_lg()
                .flex()
                .flex_col()
                // OWE-652: 바깥 클릭·다른 팝오버가 열리면 닫는다.
                .on_mouse_down_out(cx.listener(|this, _, _, cx| this.on_outside_down(cx)))
                .child(content.flex_none())
                .children(restart)
                .children(self.note.clone().map(|n| {
                    div()
                        .mt_1()
                        .text_size(crate::ui::TEXT_XS)
                        .text_color(p.muted_foreground)
                        .child(crate::i18n::cached_notice(&n))
                }))
        });
        div()
            .relative()
            .flex()
            .items_center()
            .child(header)
            .children(popover)
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod activity_tests {
    use super::*;
    use crate::hosts::HostId;
    use krill_hosts::ssh::HostPath;
    use krill_proto::resources::SessionUsage;

    #[test]
    fn resources_group_ptys_by_workspace_recency_with_stable_unknowns() {
        let sessions: Vec<_> = (1..=5)
            .map(|id| SessionUsage {
                session: SessionId(id),
                footprint: 0,
                processes: 1,
            })
            .collect();
        let order = session_order(&sessions, |id| match id.0 {
            1 => (Some(HostPath::new(HostId::Local, "/a")), 2),
            2 => (Some(HostPath::new(HostId::Local, "/b")), 50),
            3 => (Some(HostPath::new(HostId::Local, "/a")), 100),
            _ => (None, 0),
        });
        assert_eq!(order, vec![2, 0, 1, 3, 4]);
        assert_eq!(session_order(&[], |_| (None, 0)), Vec::<usize>::new());
        assert!(popover_height(-40.).abs() < f32::EPSILON);
        assert!((popover_height(100.) - 100.).abs() < f32::EPSILON);
        assert!(popover_height(10000.) < 10000.);
    }
}
