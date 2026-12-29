//! OWE-577: 탭 크롬·닫기·재정렬·에이전트 런처. gpui 의존은 셸 경계 안에 둔다.

use gpui::Entity;
use gpui_component::Icon;
use gpui_component::checkbox::Checkbox;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::tab::{Tab, TabBar};
use krill_app_core::ui;
use krill_proto::control::AgentState;

use super::*;

/// Enumerate only enabled tab stops in the rendered menu. GPUI's global
/// `focus_prev` from the container can select a control behind the popover.
fn navigate_menu(
    menu: &gpui::FocusHandle,
    key: &str,
    count: usize,
    window: &mut Window,
    cx: &mut App,
) {
    let current = window.focused(cx);
    menu.focus(window, cx);
    let mut items = Vec::new();
    for _ in 0..count {
        window.focus_next(cx);
        let Some(next) = window.focused(cx) else {
            break;
        };
        if !menu.contains_focused(window, cx) || items.contains(&next) {
            break;
        }
        items.push(next);
    }
    let index = current.and_then(|handle| items.iter().position(|item| *item == handle));
    let target = match key {
        "home" => items.first(),
        "end" => items.last(),
        "up" => items.get(index.map_or(items.len().saturating_sub(1), |i| {
            if i == 0 { items.len() - 1 } else { i - 1 }
        })),
        _ => items.get(index.map_or(0, |i| (i + 1) % items.len())),
    };
    target.unwrap_or(menu).focus(window, cx);
}

/// 탭 안에서 편집하는 이름과 입력 이벤트 구독.
pub(super) struct TabRename {
    pub(super) pane: PaneId,
    pub(super) input: Entity<InputState>,
    pub(super) _enter: Subscription,
    _blur: Subscription,
}

/// 세션은 재사용하지 않고 새 프로세스로 열되, 사용자 탭 속성은 복원한다.
pub(super) struct ClosedTab {
    pub(super) workspace: workspaces::Workspace,
    position: usize,
    launch: Create,
    file: Option<PathBuf>,
    title: Option<String>,
    color: Option<krill_app_core::layout::TabColor>,
}

const CLOSE_GROUP: &str = "session-tab";

#[derive(Clone)]
struct TabDrag {
    pane: PaneId,
    title: SharedString,
    agent: String,
}

impl Render for TabDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = ui::palette(cx);
        div()
            .px(ui::SPACE_3)
            .py(ui::SPACE_2)
            .rounded(ui::RADIUS_SM)
            .bg(p.popover)
            .text_color(p.popover_foreground)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .font_family(ui::FONT_UI)
            .text_size(ui::TEXT_SM)
            .flex()
            .items_center()
            .gap(ui::SPACE_1)
            // OWE-886: 탭과 같은 식별자(상태는 드래그 프리뷰에 두지 않고 브랜드 아이콘만, §6.5).
            .child(ui::status::agent_icon(
                &self.agent,
                ui::ICON_MD,
                p.foreground,
            ))
            .child(self.title.clone())
    }
}

fn state_label(state: AgentState) -> &'static str {
    match state {
        AgentState::Working => krill_app_core::i18n::catalog::sidebar::STATE_0.get(),
        AgentState::Waiting => krill_app_core::i18n::catalog::sidebar::STATE_1.get(),
        AgentState::Blocked => krill_app_core::i18n::catalog::sidebar::STATE_2.get(),
        AgentState::Done => krill_app_core::i18n::catalog::sidebar::STATE_3.get(),
        AgentState::Exited => krill_app_core::i18n::catalog::sidebar::STATE_4.get(),
        AgentState::Unknown => krill_app_core::i18n::catalog::sidebar::STATE_5.get(),
    }
}

/// 같은 이름의 탭은 두 번째부터 " 2", " 3"을 붙여 구분한다(Orca 탭과 같은 의도).
pub(super) fn number_duplicates(labels: &mut [String]) {
    let mut seen: HashMap<String, usize> = HashMap::new();
    for label in labels.iter_mut() {
        let n = seen.entry(label.clone()).or_insert(0);
        *n += 1;
        if *n > 1 {
            *label = format!("{label} {n}");
        }
    }
}

/// `Program::Agent { id }`가 `"fork:<agent>:<sid>"` 또는 `"fork:<sid>"`일 때
/// 실제 에이전트 프로필 ID만 돌려준다.
pub(super) fn launch_agent_id(id: &str) -> &str {
    match id.strip_prefix("fork:") {
        Some(rest) => rest.split_once(':').map_or("", |(agent, _)| agent),
        None => id,
    }
}

impl Shell {
    /// 에이전트 프로필 ID의 표시 이름. 설정을 아직 못 읽었거나 없는 프로필이면 `None`.
    pub(super) fn agent_profile_name(&self, id: &str) -> Option<&str> {
        self.agents
            .as_ref()
            .and_then(|a| a.profiles.iter().find(|p| p.id == id))
            .map(|p| p.name.as_str())
    }

    /// 탭·패인 헤더 제목. 터미널 제목이 비어 있으면 사이드바의 대화·자동 제목을 쓴다.
    /// 세션이 아직 없으면 제목 → 실행한 에이전트 이름 → "새 터미널" 순서로 고른다.
    pub(super) fn pane_label(&self, pane: PaneId, cx: &App) -> String {
        if self.is_split_launcher(pane) {
            return krill_app_core::i18n::catalog::shell::LAUNCHER_TAB_TITLE
                .get()
                .to_owned();
        }
        if let Some(title) = self.group_tab_title(pane) {
            return title;
        }
        if let Some(path) = self.layout.file(pane) {
            return krill_app_core::editor::file_name(path);
        }
        if let Some(session_id) = self.layout.session(pane)
            && let Some(bot) = self.bot_for_pane(pane)
            && !super::bot_section::is_bot_home_session_record(bot, session_id)
            && let Some(summary) = bot.sessions.iter().find(|s| s.session_id == session_id)
        {
            let label = summary.label.trim();
            if !label.is_empty() && label != bot.name.trim() {
                return label.to_owned();
            }
        }
        let title = self.titles.get(&pane).map(String::as_str);
        let host = self.layout.host(pane);
        if let Some(session) = self
            .layout
            .session(pane)
            .and_then(|id| self.sidebar.read(cx).session_on(host, id))
        {
            return self
                .sidebar
                .read(cx)
                // Local screen titles already enter the sidebar through
                // on_frame. Its cache expires when the daemon title changes;
                // overriding it with this pane's older copy freezes hidden tabs.
                .session_label_on_with_title(
                    host,
                    session,
                    host.is_remote().then_some(title).flatten(),
                )
                .0;
        }
        let launched = match self.layout.launch(pane).map(|l| &l.program) {
            Some(Program::Agent { id }) => self.agent_profile_name(launch_agent_id(id)),
            _ => None,
        };
        title
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .or(launched)
            .unwrap_or(krill_app_core::i18n::catalog::shell::NEW_TERMINAL.get())
            .to_owned()
    }

    pub(super) fn render_tab_bar(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = ui::palette(cx);
        let active = self.layout.active();
        let labels = self.workspace_tab_labels(cx);
        let visible_tab_count = labels.len();
        let is_bot_workspace = self.focused_bot().is_some();
        let visible_active = labels.iter().position(|(i, _)| *i == active).unwrap_or(0);
        let indices: Vec<_> = labels.iter().map(|(i, _)| *i).collect();
        let tabs = labels
            .into_iter()
            .enumerate()
            .map(|(position, (i, label))| {
                let tab = &self.layout.tabs()[i];
                let selected = i == active;
                let home_pane = self.bot_home_pane_in_tab(i);
                let tab_pane = home_pane.unwrap_or(tab.focused);
                let host = self.layout.host(tab_pane);
                let session = self
                    .layout
                    .session(tab_pane)
                    .and_then(|id| self.sidebar.read(cx).session_on(host, id));
                let bot_meta = self
                    .layout
                    .session(tab_pane)
                    .and_then(|id| self.sidebar.read(cx).bot_session_meta_on(host, id).cloned());
                let launch_agent = match self.layout.launch(tab_pane).map(|l| &l.program) {
                    Some(Program::Agent { id }) => launch_agent_id(id),
                    _ => "",
                };
                let detected_agent = session.map_or("", |s| {
                    ui::status::infer_agent_from_status(&s.status, &label)
                });
                let raw_agent = if detected_agent.is_empty() {
                    launch_agent
                } else {
                    detected_agent
                };
                let agent = ui::status::infer_agent_from_title(raw_agent, &label);
                let state = session.map_or(AgentState::Unknown, |s| s.status.state);
                let unread = self
                    .layout
                    .session(tab_pane)
                    .is_some_and(|id| self.sidebar.read(cx).is_unread_on(host, id))
                    || self.layout.group_pane(tab_pane).is_some_and(|g| {
                        self.sidebar_groups
                            .iter()
                            .find(|s| &s.host == host && s.group.id == g.group_id)
                            .is_some_and(|s| {
                                !selected && self.group_is_unread(host, &g.group_id, &s.summary)
                            })
                    });
                let inferred = session
                    .and_then(|s| s.status.badge())
                    .map(|_| krill_app_core::i18n::catalog::general::INFERRED.get())
                    .unwrap_or_default();
                // OWE-707: 실행 당시 계정 배지(좁은 탭이라 이니셜 1자, 툴팁 전체 이름).
                // 이어가기 칩은 OWE-699까지 숨기고, 원 세션 PTY는 절대 닫지 않는다.
                let account_label = session
                    .and_then(|s| s.account.as_ref())
                    .map(|a| a.label.trim())
                    .filter(|l| !l.is_empty());
                // OWE-851: 에이전트명이 비면 `home ·  · 알 수 없음` 같은 빈 칸을 두지 않는다.
                let agent_segment = if agent.trim().is_empty() {
                    String::new()
                } else {
                    format!(" · {agent}")
                };
                let turn_error = session
                    .and_then(|s| s.status.turn_error.as_deref())
                    .map(str::trim)
                    .filter(|e| !e.is_empty());
                let state_text = format!("{} {inferred}", state_label(state));
                let state_display = match turn_error {
                    Some(err) => format!("{} · {err}", state_text.trim_end()),
                    None => state_text.trim_end().to_owned(),
                };
                let description = format!(
                    "{label}{agent_segment} · {state_display}{}{}",
                    account_label
                        .map(|l| {
                            krill_app_core::i18n::catalog::sidebar::SESSION_ACCOUNT
                                .format(&[("label", l)])
                        })
                        .map(|b| format!(" · {b}"))
                        .unwrap_or_default(),
                    if unread {
                        format!(
                            " · {}",
                            krill_app_core::i18n::catalog::sidebar::UNREAD.get()
                        )
                    } else {
                        String::new()
                    }
                );
                let bot_dot_color = if tab.color.is_some() || self.layout.file(tab_pane).is_some() {
                    None
                } else {
                    bot_meta
                        .as_ref()
                        .map(|m| m.tab_color().map_or(p.primary, ui::tab_tag_color))
                };
                let tab_bot_meta = bot_meta.clone();
                let description = if let Some(meta) = &bot_meta {
                    format!("{description} · {}", meta.display_prefix())
                } else {
                    description
                };
                let drag_pane = tab.focused;
                let pane = tab_pane;
                let is_launcher = self.is_split_launcher(pane);
                let is_group = self.is_group_pane(pane);
                let bot_for_tab = (!is_launcher && !is_group && self.layout.file(pane).is_none())
                    .then(|| self.bot_for_pane(pane))
                    .flatten();
                let is_bot_home = home_pane.is_some();
                let unclosable = self.is_tab_unclosable(i);
                let display_label = if is_bot_home {
                    krill_app_core::i18n::catalog::bots::BP_HOME
                        .get()
                        .to_owned()
                } else {
                    label.clone()
                };
                // 파일·빈 런처·그룹 탭에는 단일 에이전트 상태가 없어 스크린리더에도 이름만 읽힌다.
                let description = if self.layout.file(pane).is_some() || is_launcher || is_group {
                    display_label.clone()
                } else {
                    description
                };
                let file_prefix = self.file_tab_prefix(pane);
                let group_prefix = if is_group {
                    self.group_for_pane(pane).map(|summary| {
                        let group_host = &summary.host;
                        let host_bots: Vec<krill_bots_ui::bots::SidebarBot> = self
                            .sidebar_bots
                            .iter()
                            .filter(|b| &b.host == group_host)
                            .cloned()
                            .collect();
                        let face_members = krill_bots_ui::bots::group_faces::resolve_members(
                            &summary.group.bot_ids,
                            &host_bots,
                            &|id| {
                                self.bot_ui
                                    .avatars
                                    .get(&(group_host.clone(), id.clone()))
                                    .and_then(|(_, img)| img.clone())
                            },
                        );
                        let ring_bg = if selected { p.background } else { p.sidebar };
                        krill_bots_ui::bots::group_faces::render_group_tab_icon(
                            &face_members,
                            ring_bg,
                            p,
                        )
                    })
                } else {
                    None
                };
                let rename_input = self
                    .tab_rename
                    .as_ref()
                    .filter(|r| tab.root.contains(r.pane))
                    .map(|r| r.input.clone());
                let tab_hover_spec = if self.layout.file(pane).is_none()
                    && !is_launcher
                    && !is_group
                {
                    let sidebar_ref = self.sidebar.read(cx);
                    let now_ns = sidebar_ref.now_unix_ns();
                    let prompt_history = self
                        .layout
                        .session(pane)
                        .and_then(|sid| sidebar_ref.session_prompt_history_on(host, sid));
                    let since_ns = session.map_or(0, |s| s.status.since_unix_ns);
                    let state_with_age = if since_ns > 0 {
                        format!(
                            "{} ({})",
                            state_text.trim_end(),
                            krill_app_core::jump::format_age_ns(since_ns, now_ns)
                        )
                    } else {
                        state_text.trim_end().to_owned()
                    };
                    let state_line = match turn_error {
                        Some(err) => format!("{state_with_age} · {err}"),
                        None => state_with_age,
                    };
                    Some(ui::SessionHoverCardSpec {
                        id: format!("tab-hover-{i}").into(),
                        title: label.clone().into(),
                        agent: agent.to_owned().into(),
                        state_line: state_line.into(),
                        total_turns: prompt_history.map_or(0, |h| h.total_turns),
                        last_prompt: prompt_history
                            .and_then(krill_proto::git::SessionPromptHistory::display_last_prompt)
                            .map(Into::into),
                        last_prompt_age: prompt_history
                            .and_then(krill_proto::git::SessionPromptHistory::latest_unix_ns)
                            .filter(|&ts| ts > 0)
                            .map(|ts| krill_app_core::jump::format_age_ns(ts, now_ns).into()),
                        prev_turn: prompt_history
                            .and_then(krill_proto::git::SessionPromptHistory::previous_turn)
                            .map(|t| (t.turn, t.text.clone().into())),
                    })
                } else {
                    None
                };
                let tab_bottom_accent = if is_bot_home {
                    Some(p.theme_accent())
                } else if selected && bot_for_tab.is_some() && visible_tab_count > 1 {
                    Some(p.foreground)
                } else {
                    None
                };
                Tab::new()
                    .when(rename_input.is_none(), |t| {
                        t.label(SharedString::from(display_label.clone()))
                    })
                    .when(is_bot_home, |t| t.font_weight(gpui::FontWeight::SEMIBOLD))
                    .when_some(tab_bottom_accent, Tab::bottom_accent)
                    .when_some(tab_hover_spec, |t, spec| {
                        t.tooltip(move |window, cx| {
                            ui::session_hover_card_view(spec.clone(), window, cx)
                        })
                    })
                    .when_some(rename_input, |t, input| {
                        let escape_capture_input = input.clone();
                        let escape_keydown_input = input.clone();
                        t.child(
                            div()
                                .id("tab-rename-input")
                                .debug_selector(|| "tab-rename-input".into())
                                .w(px(140.))
                                .min_w_0()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .capture_action(cx.listener(
                                    move |_, _: &gpui_component::input::Escape, window, cx| {
                                        let composing = escape_capture_input.update(cx, |s, cx| {
                                            gpui::EntityInputHandler::marked_text_range(
                                                s, window, cx,
                                            )
                                            .is_some()
                                        });
                                        if composing {
                                            window.prevent_default();
                                        }
                                    },
                                ))
                                .on_key_down(cx.listener(
                                    move |this, ev: &KeyDownEvent, window, cx| {
                                        if ev.keystroke.key == "escape"
                                            && !ev.keystroke.modifiers.modified()
                                        {
                                            let composing =
                                                escape_keydown_input.update(cx, |s, cx| {
                                                    gpui::EntityInputHandler::marked_text_range(
                                                        s, window, cx,
                                                    )
                                                    .is_some()
                                                });
                                            if window.default_prevented() || composing {
                                                return;
                                            }
                                            this.cancel_tab_rename(cx);
                                            this.focus.focus(window, cx);
                                            cx.stop_propagation();
                                        }
                                    },
                                ))
                                .child(Input::new(&input).small()),
                        )
                    })
                    .text_size(ui::TEXT_SM)
                    .aria_label(description)
                    .group(CLOSE_GROUP)
                    .debug_selector(move || format!("session-tab-{i}"))
                    // 탭 안쪽 왼쪽 여백 12px, 짧은 제목도 탭 모양이 나게 최소 폭(STYLEGUIDE §5.3 탭 규칙).
                    .pl(ui::SPACE_3)
                    .min_w(if is_bot_home {
                        px(96.)
                    } else {
                        ui::TAB_MIN_WIDTH
                    })
                    .prefix(
                        div()
                            .debug_selector(move || format!("tab-prefix-{i}"))
                            .flex()
                            .items_center()
                            // Orca `gap-1`(4px): 상태 글리프와 에이전트 아이콘 사이.
                            .gap(ui::SPACE_1)
                            // 탭 기본 간격 4px과 더해 아이콘-제목 간격 8px.
                            .pr(ui::SPACE_1)
                            // Orca 비활성 탭 `opacity-70`: 아이덴티티는 유지하고 강조만 낮춘다.
                            .when(!selected && !is_bot_home, |d| {
                                d.opacity(ui::TAB_INACTIVE_OPACITY)
                            })
                            .when(tab.pinned && !is_bot_home, |d| {
                                d.child(
                                    ui::icons::svg_box(
                                        ui::icons::PIN_SVG,
                                        ui::ICON_XS,
                                        p.muted_foreground,
                                    )
                                    .debug_selector(move || format!("tab-pin-{i}")),
                                )
                            })
                            .children(tab.color.map(|color| {
                                div()
                                    .debug_selector(move || format!("tab-color-{i}"))
                                    .flex_none()
                                    .size(ui::STATE_DOT)
                                    .rounded_full()
                                    .bg(ui::tab_tag_color(color))
                            }))
                            .children(bot_dot_color.filter(|_| bot_for_tab.is_none()).map(
                                |color| {
                                    div()
                                        .debug_selector(move || format!("tab-bot-color-{i}"))
                                        .flex_none()
                                        .size(ui::STATE_DOT)
                                        .rounded_full()
                                        .bg(color)
                                },
                            ))
                            .child(if let Some(fp) = file_prefix {
                                // MK-119: 파일 탭은 [파일 아이콘][미저장 점]으로 바꾼다.
                                fp.into_any_element()
                            } else if let Some(gp) = group_prefix {
                                gp
                            } else if is_launcher {
                                gpui_component::Icon::new(IconName::Plus)
                                    .with_size(ui::ICON_SM)
                                    .text_color(p.muted_foreground)
                                    .into_any_element()
                            } else if let Some(bot) = bot_for_tab {
                                if is_bot_home {
                                    // Orca Home 고정 탭: [BotAvatar 12px][Pin 12px] + "Home" + 2px theme_accent 언더라인.
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(ui::SPACE_1)
                                        .child(self.bot_avatar(bot, ui::ICON_XS, px(3.), p))
                                        .child(
                                            ui::icons::svg_box(
                                                ui::icons::PIN_SVG,
                                                ui::ICON_XS,
                                                p.muted_foreground,
                                            )
                                            .debug_selector(move || format!("tab-pin-{i}")),
                                        )
                                        .into_any_element()
                                } else {
                                    // Orca 봇 사이드 채팅 탭: [상태 글리프(활성 상태일 때)][BotAvatar 12px].
                                    let show_status = unread
                                        || matches!(
                                            state,
                                            AgentState::Working
                                                | AgentState::Waiting
                                                | AgentState::Blocked
                                        );
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(ui::SPACE_1)
                                        .when(show_status, |d| {
                                            d.child(
                                                match session {
                                                    Some(session) => ui::status::status_glyph_for(
                                                        &session.status,
                                                        unread,
                                                        ui::status::Size::Md,
                                                        None,
                                                        cx,
                                                    ),
                                                    None => ui::status::status_glyph(
                                                        state,
                                                        unread,
                                                        ui::status::Size::Md,
                                                        cx,
                                                    ),
                                                }
                                                .debug_selector(move || format!("tab-state-{i}")),
                                            )
                                        })
                                        .child(self.bot_avatar(bot, ui::ICON_XS, px(3.), p))
                                        .into_any_element()
                                }
                            } else {
                                // OWE-662: [상태 글리프(미확인이면 벨)][봇 배지/에이전트 아이콘][제목].
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(ui::SPACE_1)
                                    .child(
                                        match session {
                                            Some(session) => ui::status::status_glyph_for(
                                                &session.status,
                                                unread,
                                                ui::status::Size::Md,
                                                None,
                                                cx,
                                            ),
                                            None => ui::status::status_glyph(
                                                state,
                                                unread,
                                                ui::status::Size::Md,
                                                cx,
                                            ),
                                        }
                                        .debug_selector(move || format!("tab-state-{i}")),
                                    )
                                    .children(tab_bot_meta.map(|meta| {
                                        div()
                                            .debug_selector(move || format!("tab-bot-{i}"))
                                            .flex_none()
                                            .flex()
                                            .items_center()
                                            .child(
                                                if let Some(emoji) =
                                                    meta.emoji.filter(|e| !e.trim().is_empty())
                                                {
                                                    div()
                                                        .text_size(ui::TEXT_XS)
                                                        .child(emoji)
                                                        .into_any_element()
                                                } else {
                                                    ui::icons::svg_icon(
                                                        ui::icons::CUSTOM_AGENT_SVG,
                                                        ui::ICON_XS,
                                                        p.muted_foreground,
                                                    )
                                                    .into_any_element()
                                                },
                                            )
                                    }))
                                    .child(
                                        // OWE-886: 빈 에이전트도 `status::agent_icon` 하나로 통일(§6.5).
                                        ui::status::agent_icon(agent, ui::ICON_SM, p.foreground),
                                    )
                                    .into_any_element()
                            }),
                    )
                    .suffix(
                        div()
                            .flex()
                            .items_center()
                            .gap(ui::SPACE_1)
                            .when(!unclosable, |d| {
                                d.child(
                                    div()
                                        .invisible()
                                        // Orca: 활성 탭의 닫기는 항상 보이고, 비활성은 호버 때만.
                                        .when(selected, Styled::visible)
                                        .group_hover(CLOSE_GROUP, Styled::visible)
                                        .child(ui::button_with_tooltip(
                                            Button::new(("close-tab", i))
                                                .icon(IconName::Close)
                                                .ghost()
                                                .xsmall()
                                                .debug_selector(move || format!("close-tab-{i}"))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.request_close_tab(i, cx);
                                                })),
                                            format!("close-tab-{i}"),
                                            text::CLOSE_TAB.get(),
                                        )),
                                )
                            })
                            // 탭 사이 구분선(Orca `border-r`). 활성 탭 양옆은 활성 탭 테두리가 대신해
                            // 겹치지 않게 숨기되 자리는 지켜 탭 폭이 바뀌지 않는다.
                            .child(
                                div()
                                    .debug_selector(move || format!("tab-separator-{i}"))
                                    .flex_none()
                                    .w(px(1.))
                                    .h(ui::SPACE_4)
                                    .bg(p.border)
                                    .when(
                                        selected || position + 1 == visible_active,
                                        Styled::invisible,
                                    ),
                            ),
                    )
                    .block_mouse_except_scroll()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, e: &gpui::MouseDownEvent, window, cx| {
                            // OWE-870: 더블클릭으로 탭 이름 변경 대화상자를 연다(한 번 클릭은 탭바가 받는다).
                            if e.click_count >= 2 && !is_bot_home {
                                cx.stop_propagation();
                                this.begin_tab_rename(i, window, cx);
                            }
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Middle,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            if !unclosable && !this.layout.is_tab_pinned(i) {
                                this.request_close_tab(i, cx);
                            }
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, e: &gpui::MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.open_tab_context_menu(i, e.position, cx);
                        }),
                    )
                    .on_drag(
                        TabDrag {
                            pane: drag_pane,
                            title: label.into(),
                            agent: agent.to_owned(),
                        },
                        |drag, _, _, cx| cx.new(|_| drag.clone()),
                    )
                    .on_drop(cx.listener(move |this, drag: &TabDrag, _, cx| {
                        cx.stop_propagation();
                        if let Some(from) = this
                            .layout
                            .tabs()
                            .iter()
                            .position(|t| t.root.contains(drag.pane))
                        {
                            this.change(true, cx, |l| l.reorder_tab(from, i));
                        }
                    }))
            })
            .collect::<Vec<_>>();
        let trailing = self.render_tab_bar_trailing(is_bot_workspace, cx);
        let translucent = krill_app_core::settings::chrome_translucent(cx);
        let is_dark = ui::is_dark_palette(p);
        let titlebar = div()
            .id("titlebar")
            .debug_selector(|| "titlebar".into())
            .relative()
            .flex()
            .items_center()
            .h(ui::TITLEBAR_HEIGHT)
            .min_w_0()
            .bg(ui::smoked_glass_chrome(p.tab_bar(), translucent, is_dark))
            .border_b_1()
            .border_color(p.border)
            .font_family(ui::FONT_UI)
            .text_size(ui::TEXT_SM)
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .bg(ui::smoked_glass_header_sheen(translucent, is_dark)),
            )
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(1.))
                    .bg(ui::smoked_glass_bevel(translucent, is_dark)),
            )
            .when(self.sidebar_collapsed, |d| {
                d.child(
                    div()
                        .pl(super::traffic_light_pad(window))
                        .pr_1p5()
                        .h_full()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_1()
                        .border_r_1()
                        .border_color(p.sidebar_border)
                        .child(
                            div().flex_none().block_mouse_except_scroll().child(
                                ui::button_with_tooltip(
                                    Button::new("toggle-sidebar")
                                        .icon(IconName::PanelLeft)
                                        .ghost()
                                        .xsmall()
                                        .toggled(false)
                                        .debug_selector(|| "toggle-sidebar".into())
                                        .on_click(
                                            cx.listener(|this, _, _, cx| this.toggle_sidebar(cx)),
                                        ),
                                    "toggle-sidebar",
                                    text::TOGGLE_SIDEBAR.get(),
                                ),
                            ),
                        ),
                )
            })
            .when(tabs.is_empty(), |d| {
                d.children(self.render_empty_tabbar_workspace_badge(p, cx))
            })
            .child(
                TabBar::new("tabs")
                    .flex_1()
                    .min_w_0()
                    // TabBar는 자기 밑줄을 따로 긋는다. 제목줄 테두리 위에 겹쳐 놓아 한 줄로 보이게
                    // 한다(gpui는 부모 테두리를 자식 위에 그린다).
                    .self_end()
                    .mb(px(-1.))
                    .max_width(ui::TAB_MAX_WIDTH)
                    .menu(!is_bot_workspace)
                    .reveal_selected(true)
                    .selected_index(visible_active)
                    .children(tabs)
                    .on_click(cx.listener(move |this, i: &usize, _, cx| {
                        if let Some(&index) = indices.get(*i) {
                            this.change(true, cx, |l| l.activate(index));
                            this.files.refocus = true;
                            cx.notify();
                        }
                    })),
            )
            .child(trailing);
        ui::titlebar_chrome(titlebar, "main-titlebar-chrome", window, cx)
    }

    fn render_empty_tabbar_workspace_badge(
        &self,
        p: &ui::Palette,
        cx: &App,
    ) -> Option<gpui::AnyElement> {
        let ws = self.active_project_workspace_opt(cx)?;
        let sb = self.sidebar.read(cx);
        let name = sb.workspace_display_name(&ws.host, &ws.folder);
        let remote_label = ws.host.is_remote().then(|| {
            sb.remote_host_label(&ws.host)
                .unwrap_or_else(|| ws.host.as_key().to_owned())
        });
        Some(
            div()
                .id("empty-tabbar-workspace")
                .debug_selector(|| "empty-tabbar-workspace".into())
                .min_w_0()
                .max_w(px(260.))
                .overflow_hidden()
                .flex()
                .items_center()
                .gap(ui::SPACE_1)
                .ml(ui::SPACE_3)
                .px(ui::SPACE_2)
                .py(px(2.))
                .rounded(ui::RADIUS_XS)
                .bg(p.secondary)
                .border_1()
                .border_color(p.border)
                .text_size(ui::TEXT_XS)
                .text_color(p.muted_foreground)
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(p.foreground)
                        .child(name),
                )
                .when_some(remote_label, |d, host_label| {
                    d.child(div().flex_none().child(ui::icons::svg_icon(
                        ui::icons::SERVER_SVG,
                        ui::ICON_XS,
                        p.muted_foreground,
                    )))
                    .child(div().min_w_0().truncate().child(host_label))
                })
                .into_any_element(),
        )
    }

    #[inline(never)]
    fn render_tab_bar_trailing(
        &self,
        is_bot_workspace: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        if is_bot_workspace {
            // Orca 봇 워크스페이스 상단 탭바: 탭 바로 뒤 `+` 버튼, 나머지 드래그 영역, 우측 패널 접혔을 때만 패널 토글.
            return div()
                .flex_none()
                .h_full()
                .flex()
                .items_center()
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .pl_1()
                        .block_mouse_except_scroll()
                        .child(ui::button_with_tooltip(
                            Button::new("new-tab")
                                .debug_selector(|| "new-tab".into())
                                .icon(IconName::Plus)
                                .ghost()
                                .xsmall()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.on_new_tab_button(cx);
                                })),
                            "new-tab",
                            text::NEW_TAB.get(),
                        )),
                )
                .child(
                    div()
                        .id("titlebar-drag")
                        .debug_selector(|| "titlebar-drag".into())
                        .w(px(36.))
                        .h_full()
                        .flex_none()
                        .window_control_area(gpui::WindowControlArea::Drag),
                )
                .when(self.panel_collapsed, |d| {
                    d.child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .pr_2()
                            .block_mouse_except_scroll()
                            .child(ui::button_with_tooltip(
                                Button::new("toggle-panel")
                                    .icon(IconName::PanelRight)
                                    .ghost()
                                    .xsmall()
                                    .toggled(false)
                                    .debug_selector(|| "toggle-panel".into())
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_panel(cx))),
                                "toggle-panel",
                                text::TOGGLE_PANEL.get(),
                            )),
                    )
                })
                .into_any_element();
        }
        let profiles = self
            .agents
            .as_ref()
            .map(|s| s.profiles.clone())
            .unwrap_or_default();
        let locations = self.execution_locations(cx);
        let launch_host = self.launch_host.clone();
        let weak = cx.weak_entity();
        let disabled = self.agents_busy || self.agents.is_none() || self.link != Link::Up;
        let toolbar_menu = Self::toolbar_menu(cx);
        div()
            .flex_none()
            .h_full()
            .flex()
            .items_center()
            .child(
                div()
                    .id("titlebar-drag")
                    .debug_selector(|| "titlebar-drag".into())
                    .w(px(36.))
                    .h_full()
                    .flex_none()
                    .window_control_area(gpui::WindowControlArea::Drag),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_0p5()
                    .pr_2()
                    .block_mouse_except_scroll()
                    .child(ui::button_with_tooltip(
                        Button::new("new-tab")
                            .debug_selector(|| "new-tab".into())
                            .icon(IconName::Plus)
                            .ghost()
                            .xsmall()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.on_new_tab_button(cx);
                            })),
                        "new-tab",
                        text::NEW_TAB.get(),
                    ))
                    .child(
                        ui::button_with_tooltip(
                            Button::new("tab-agent-menu")
                                .icon(IconName::ChevronDown)
                                .ghost()
                                .xsmall()
                                .disabled(disabled),
                            "tab-agent-menu",
                            krill_app_core::i18n::catalog::general::AGENT_CHOICE.get(),
                        )
                        .dropdown_menu(move |mut menu, _, _| {
                            menu = menu.label(text::AGENTS.get());
                            for profile in &profiles {
                                let id = profile.id.clone();
                                let weak = weak.clone();
                                let icon = ui::icons::agent_menu_icon(&id);
                                menu = menu.item(
                                    PopupMenuItem::new(profile.name.clone())
                                        .icon(icon)
                                        .on_click(move |_, _, cx| {
                                            weak.update(cx, |this, cx| {
                                                this.new_agent(id.clone(), cx);
                                            })
                                            .ok();
                                        }),
                                );
                            }
                            menu = menu.separator().label(text::EXECUTION_LOCATION.get());
                            for (host_id, label) in &locations {
                                let weak = weak.clone();
                                let chosen = host_id.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(label.clone())
                                        .checked(&launch_host == host_id)
                                        .on_click(move |_, _, cx| {
                                            weak.update(cx, |this, cx| {
                                                this.set_launch_host(chosen.clone(), cx);
                                            })
                                            .ok();
                                        }),
                                );
                            }
                            menu
                        }),
                    )
                    .child(ui::button_with_tooltip(
                        Button::new("titlebar-jump")
                            .icon(IconName::Search)
                            .ghost()
                            .xsmall()
                            .on_click(
                                cx.listener(|this, _, window, cx| this.toggle_jump(window, cx)),
                            ),
                        "titlebar-jump",
                        text::JUMP_TOOLTIP.get(),
                    ))
                    .child(
                        ui::button_with_tooltip(
                            Button::new("titlebar-more")
                                .debug_selector(|| "titlebar-more".into())
                                .icon(IconName::Ellipsis)
                                .ghost()
                                .xsmall(),
                            "titlebar-more",
                            text::MORE_ACTIONS.get(),
                        )
                        .dropdown_menu(toolbar_menu),
                    )
                    .child(ui::button_with_tooltip(
                        Button::new("toggle-panel")
                            .icon(IconName::PanelRight)
                            .ghost()
                            .xsmall()
                            .toggled(!self.panel_collapsed)
                            .debug_selector(|| "toggle-panel".into())
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_panel(cx))),
                        "toggle-panel",
                        text::TOGGLE_PANEL.get(),
                    )),
            )
            .into_any_element()
    }

    pub(super) fn remember_closed_tab(&mut self, index: usize, cx: &App) {
        let Some(workspace) = self.tab_workspace(index, cx) else {
            return;
        };
        let Some(tab) = self.layout.tabs().get(index) else {
            return;
        };
        let position = self
            .tabs_in_workspace(index, cx)
            .iter()
            .position(|&i| i == index)
            .unwrap_or_default();
        let closed = ClosedTab {
            workspace: workspace.clone(),
            position,
            launch: self.launch_for(tab.focused),
            file: self.layout.file(tab.focused).map(ToOwned::to_owned),
            title: tab.custom_title.clone(),
            color: tab.color,
        };
        // 각 워크스페이스의 스택만 상한을 적용한다.
        if self
            .closed_tabs
            .iter()
            .filter(|t| t.workspace == workspace)
            .count()
            >= 10
            && let Some(oldest) = self
                .closed_tabs
                .iter()
                .position(|t| t.workspace == workspace)
        {
            self.closed_tabs.remove(oldest);
        }
        self.closed_tabs.push(closed);
    }

    pub(super) fn reopen_closed_tab(&mut self, cx: &mut Context<Self>) {
        let workspace = if self.layout.focused().is_some() {
            self.tab_workspace(self.layout.active(), cx)
        } else {
            self.active_workspace_opt(cx)
        };
        let Some(index) = self.closed_tabs.iter().rposition(|t| match &workspace {
            Some(w) => &t.workspace == w,
            None => self.layout.tabs().is_empty(),
        }) else {
            return;
        };
        let closed = self.closed_tabs.remove(index);
        let visible = self.workspace_tabs(cx);
        let destination = visible
            .get(closed.position)
            .copied()
            .or_else(|| visible.last().map(|i| i + 1))
            .unwrap_or(self.layout.tabs().len());
        self.change(true, cx, |l| {
            // 호스트를 먼저 정해 연다: 포커스 칸 기준으로 같은 경로의 로컬 칸을 재사용한 뒤 호스트만
            // 바꾸면 로컬에서 읽은 버퍼가 원격 칸이 된다(APP-F01 후속).
            let pane = if let Some(file) = closed.file {
                l.open_file_on(closed.workspace.host, file)
            } else {
                l.new_tab();
                let pane = l.active_tab().focused;
                l.set_host(pane, closed.workspace.host);
                pane
            };
            l.set_launch(pane, closed.launch);
            let active = l.active();
            l.set_tab_title(active, closed.title.as_deref());
            l.set_tab_color(active, closed.color);
            l.reorder_tab(active, destination.min(l.tabs().len().saturating_sub(1)));
        });
    }

    pub(super) fn shift_closed_tabs_after_restore(&mut self, saved_tab_count: usize, cx: &App) {
        if self.closed_tabs.is_empty() || saved_tab_count == 0 {
            return;
        }
        let saved_workspaces: Vec<Option<workspaces::Workspace>> = (0..saved_tab_count)
            .map(|i| self.tab_workspace(i, cx))
            .collect();
        for closed in &mut self.closed_tabs {
            let prepended = saved_workspaces
                .iter()
                .filter(|ws| ws.as_ref() == Some(&closed.workspace))
                .count();
            closed.position = closed.position.saturating_add(prepended);
        }
    }

    pub(super) fn primary_bot_home_pane_for_bot(
        &self,
        host: &krill_app_core::hosts::HostId,
        bot_id: &krill_proto::bots::BotId,
        home_sid: krill_proto::SessionId,
    ) -> Option<PaneId> {
        for tab_idx in 0..self.layout.tabs().len() {
            for pane in self.layout.tab_panes(tab_idx) {
                if self.is_split_launcher(pane)
                    || self.is_group_pane(pane)
                    || self.layout.file(pane).is_some()
                {
                    continue;
                }
                if self.layout.session(pane) == Some(home_sid)
                    && self
                        .bot_for_pane(pane)
                        .is_some_and(|b| &b.host == host && &b.id == bot_id)
                {
                    return Some(pane);
                }
            }
        }
        None
    }

    pub(super) fn is_bot_home_pane(&self, pane: PaneId) -> bool {
        if self.is_split_launcher(pane)
            || self.is_group_pane(pane)
            || self.layout.file(pane).is_some()
        {
            return false;
        }
        let Some(bot) = self.bot_for_pane(pane) else {
            return false;
        };
        let Some(sid) = self.layout.session(pane) else {
            return false;
        };
        super::bot_section::is_bot_home_session_record(bot, sid)
            && self.primary_bot_home_pane_for_bot(&bot.host, &bot.id, sid) == Some(pane)
    }

    pub(super) fn bot_home_pane_in_tab(&self, index: usize) -> Option<PaneId> {
        let tab = self.layout.tabs().get(index)?;
        if self.is_bot_home_pane(tab.focused) {
            return Some(tab.focused);
        }
        self.layout
            .tab_panes(index)
            .into_iter()
            .find(|&pane| self.is_bot_home_pane(pane))
    }

    pub(super) fn is_bot_home_tab(&self, index: usize) -> bool {
        self.bot_home_pane_in_tab(index).is_some()
    }

    /// True when the active screen is a bot's single Home chat (no top tab bar).
    /// Group chats, project/worktree workspaces, and archive views keep the tab bar intact.
    pub(super) fn is_single_bot_chat_focused(&self) -> bool {
        self.focused_bot_group().is_none()
            && self
                .layout
                .focused()
                .is_some_and(|pane| self.is_bot_home_pane(pane))
    }

    pub(super) fn is_tab_unclosable(&self, index: usize) -> bool {
        self.role == WindowRole::Floating
            || self.layout.is_tab_pinned(index)
            || self.is_bot_home_tab(index)
    }

    fn close_floating_window(cx: &mut Context<Self>) {
        let target = cx.entity();
        cx.defer(move |cx| {
            for handle in cx.windows() {
                if let Some(floating) = handle.downcast::<super::popout::Floating>()
                    && floating.read(cx).is_ok_and(|f| f.shell == target)
                {
                    floating
                        .update(cx, |_, window, _| window.remove_window())
                        .ok();
                    break;
                }
            }
        });
    }

    /// OWE-734: 탭 닫기 요청. 봇 홈 탭은 닫지 않고, 고정된 탭(`pinned`)이면 확인 모달을 띄우고, 아니면 바로 닫는다.
    pub(super) fn request_close_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.role == WindowRole::Floating {
            self.tab_context_menu = None;
            Self::close_floating_window(cx);
            return;
        }
        let Some(tab) = self.layout.tabs().get(index) else {
            return;
        };
        let anchor = tab.focused;
        self.tab_context_menu = None;
        if self.is_bot_home_tab(index) {
            cx.notify();
            return;
        }
        if self.layout.is_tab_pinned(index) {
            self.confirm_close_tab = Some(anchor);
            cx.notify();
            return;
        }
        self.maybe_close_tab(index, cx);
    }

    /// OWE-872: 칸에서 실행 중인 전경 프로세스 이름(루트 셸 제외).
    pub(super) fn pane_running_process(&self, pane: PaneId, cx: &App) -> Option<String> {
        let host = self.layout.host(pane);
        self.layout
            .session(pane)
            .and_then(|id| self.sidebar.read(cx).session_on(host, id))
            .and_then(|s| s.status.foreground.as_deref())
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
    }

    /// OWE-872: 탭 안의 칸에 실행 중인 에이전트(Working·Waiting·Blocked)나
    /// 셸이 아닌 전경 프로세스가 있으면 true.
    pub(super) fn pane_is_running(&self, pane: PaneId, cx: &App) -> bool {
        let host = self.layout.host(pane);
        let Some(id) = self.layout.session(pane) else {
            return false;
        };
        let key = (host.clone(), id);
        if self
            .bot_chat_state(&key)
            .is_some_and(|st| st.working || st.pending_prompt.is_some())
        {
            return true;
        }
        if self
            .chat_bot_session_summary(&key)
            .is_some_and(|s| s.working)
        {
            return true;
        }
        self.sidebar.read(cx).session_on(host, id).is_some_and(|s| {
            matches!(
                s.status.state,
                AgentState::Working | AgentState::Waiting | AgentState::Blocked
            ) || s
                .status
                .foreground
                .as_deref()
                .is_some_and(|name| !name.trim().is_empty())
        })
    }

    /// OWE-872: 탭 안의 칸 중 실행 중인 세션이 하나라도 있으면 true.
    pub(super) fn tab_has_running(&self, index: usize, cx: &App) -> bool {
        self.layout
            .tab_panes(index)
            .iter()
            .any(|p| self.pane_is_running(*p, cx))
    }

    /// OWE-872: 탭을 닫기 전에 실행 중인지 본다. 실행 중이면 확인 대화상자를 띄우고,
    /// 아니면 바로 닫는다. 일괄 닫기(다른·오른쪽·왼쪽 탭)는 메뉴에서 고른 명시적 동작이라 묻지 않는다.
    pub(super) fn maybe_close_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.layout.tabs().len()
            && self.tab_has_running(index, cx)
            && krill_app_core::settings::confirm_running_close(cx)
        {
            self.pending_running_close = Some((
                PendingRunningClose::Tab(self.layout.tabs()[index].focused),
                false,
            ));
            cx.notify();
            return;
        }
        self.do_close_tab(index, cx);
    }

    /// OWE-872: 탭을 실제로 닫는다(탭 세션 데몬 종료 포함).
    pub(super) fn do_close_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.role == WindowRole::Floating {
            Self::close_floating_window(cx);
            return;
        }
        if index >= self.layout.tabs().len() {
            return;
        }
        self.close_workspace_tabs(vec![index], self.layout.active(), cx);
    }

    /// OWE-872: 실행 중 닫기 확인 대화상자에서 '닫기'를 눌렀다.
    /// '다시 묻지 않기'를 골랐으면 설정에 영속하고(`settings.toml` + 설정 스위치) 닫는다.
    pub(super) fn confirm_running_close(&mut self, cx: &mut Context<Self>) {
        let Some((pending, dont_ask)) = self.pending_running_close.take() else {
            return;
        };
        if dont_ask {
            krill_app_core::settings::set_confirm_running_close(false, cx);
        }
        match pending {
            PendingRunningClose::Tab(anchor) => match self.layout.tab_of_pane(anchor) {
                Some(index) => self.do_close_tab(index, cx),
                None => cx.notify(),
            },
            PendingRunningClose::Pane(pane) => self.do_close_pane(pane, cx),
        }
    }

    /// OWE-872: 실행 중 닫기 확인 대화상자를 취소한다.
    pub(super) fn cancel_running_close(&mut self, cx: &mut Context<Self>) {
        self.pending_running_close = None;
        cx.notify();
    }

    /// OWE-734: 고정된 탭 닫기 확인 모달에서 '닫기'를 눌렀을 때 실제 탭을 닫는다.
    pub(super) fn confirm_close_pinned_tab(&mut self, cx: &mut Context<Self>) {
        let Some(anchor) = self.confirm_close_tab.take() else {
            return;
        };
        if let Some(index) = self.layout.tab_of_pane(anchor) {
            // 고정 탭 확인은 실행 중 세션도 포함한 한 번의 확인이다.
            self.do_close_tab(index, cx);
        } else {
            cx.notify();
        }
    }

    /// OWE-734: 고정된 탭 닫기 확인 모달을 취소한다.
    pub(super) fn cancel_close_pinned_tab(&mut self, cx: &mut Context<Self>) {
        self.confirm_close_tab = None;
        cx.notify();
    }

    /// OWE-870: 탭 표시 이름. 봇 홈 탭은 지역화된 홈 이름을, 사용자 지정 제목이 있으면 그걸, 없으면 자동 제목을 쓴다.
    pub(super) fn tab_display_label(&self, index: usize, cx: &App) -> String {
        if self.is_bot_home_tab(index) {
            return krill_app_core::i18n::catalog::bots::BP_HOME
                .get()
                .to_owned();
        }
        if let Some(custom) = self.layout.tab_title(index) {
            return custom.to_owned();
        }
        self.layout
            .tabs()
            .get(index)
            .map_or(String::new(), |t| self.pane_label(t.focused, cx))
    }

    /// OWE-870: 탭 이름 인라인 편집을 연다. 입력창에는 지금 표시 이름이 미리 채워진다.
    pub(super) fn begin_tab_rename(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if index >= self.layout.tabs().len() || self.is_bot_home_tab(index) {
            return;
        }
        self.tab_context_menu = None;
        self.pending_focus = PendingFocus::None;
        self.files.refocus = false;
        self.change(true, cx, |l| l.activate(index));
        let current = self.tab_display_label(index, cx);
        let input = cx.new(|cx| InputState::new(window, cx).default_value(current));
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        let enter = cx.subscribe_in(
            &input,
            window,
            |this, input, event: &InputEvent, window, cx| {
                if this.tab_rename.as_ref().is_none_or(|r| r.input != *input) {
                    return;
                }
                if let InputEvent::PressEnter {
                    secondary: false, ..
                } = event
                {
                    let composing = input.update(cx, |s, cx| {
                        gpui::EntityInputHandler::marked_text_range(s, window, cx).is_some()
                    });
                    if !composing {
                        this.finish_tab_rename(true, cx);
                        this.focus.focus(window, cx);
                    }
                }
            },
        );
        let input_handle = gpui::Focusable::focus_handle(input.read(cx), cx);
        let input_id = input.entity_id();
        let blur = Self::on_blur_deferred(&input_handle, window, cx, move |this, _, cx| {
            if this
                .tab_rename
                .as_ref()
                .is_some_and(|r| r.input.entity_id() == input_id)
            {
                this.finish_tab_rename(true, cx);
                true
            } else {
                false
            }
        });
        self.tab_rename = Some(TabRename {
            pane: self.layout.tabs()[index].focused,
            input,
            _enter: enter,
            _blur: blur,
        });
        cx.notify();
    }

    /// OWE-870: 이름 인라인 편집을 끝낸다. `save`면 입력값을 제목으로 저장(비우면 자동 제목으로 복귀).
    pub(super) fn finish_tab_rename(&mut self, save: bool, cx: &mut Context<Self>) {
        let Some(rename) = self.tab_rename.take() else {
            return;
        };
        if save {
            let title = rename.input.read(cx).value().trim().to_owned();
            let Some(index) = self
                .layout
                .tabs()
                .iter()
                .position(|tab| tab.root.contains(rename.pane))
            else {
                cx.notify();
                return;
            };
            self.change(true, cx, move |l| {
                l.set_tab_title(index, (!title.is_empty()).then_some(title.as_str()));
            });
        } else {
            cx.notify();
        }
    }

    /// OWE-870: 이름 인라인 편집을 취소한다.
    pub(super) fn cancel_tab_rename(&mut self, cx: &mut Context<Self>) {
        self.finish_tab_rename(false, cx);
        self.pending_focus = PendingFocus::Workspace;
    }

    /// 개별 분할 칸 이름의 인라인 편집을 연다(탭 이름 변경과 별개).
    pub(super) fn begin_pane_rename(
        &mut self,
        pane: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_terminal_pane(pane)
            || self.is_split_launcher(pane)
            || self.is_pane_chat_view(pane, cx)
        {
            return;
        }
        self.tab_rename = None;
        self.tab_context_menu = None;
        self.pending_focus = PendingFocus::None;
        self.files.refocus = false;
        if let Some(tab) = self.layout.tab_of_pane(pane) {
            self.change(true, cx, |l| {
                l.activate(tab);
                l.focus(pane);
            });
        }
        let current = self.layout.pane_title(pane).unwrap_or_default().to_owned();
        let placeholder = self.pane_label(pane, cx);
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder)
                .default_value(current)
        });
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        let enter = cx.subscribe_in(
            &input,
            window,
            |this, input, event: &InputEvent, window, cx| {
                if this.pane_rename.as_ref().is_none_or(|r| r.input != *input) {
                    return;
                }
                if let InputEvent::PressEnter { .. } = event {
                    let composing = input.update(cx, |s, cx| {
                        gpui::EntityInputHandler::marked_text_range(s, window, cx).is_some()
                    });
                    if !composing {
                        this.finish_pane_rename(true, cx);
                        this.focus.focus(window, cx);
                    }
                }
            },
        );
        let input_handle = gpui::Focusable::focus_handle(input.read(cx), cx);
        let input_id = input.entity_id();
        let blur = Self::on_blur_deferred(&input_handle, window, cx, move |this, _, cx| {
            if this
                .pane_rename
                .as_ref()
                .is_some_and(|r| r.input.entity_id() == input_id)
            {
                this.finish_pane_rename(true, cx);
                true
            } else {
                false
            }
        });
        self.pane_rename = Some(TabRename {
            pane,
            input,
            _enter: enter,
            _blur: blur,
        });
        cx.notify();
    }

    /// 개별 분할 칸 이름의 인라인 편집을 마친다. `save`면 저장(빈 값은 커스텀 이름 제거).
    pub(super) fn finish_pane_rename(&mut self, save: bool, cx: &mut Context<Self>) {
        let Some(rename) = self.pane_rename.take() else {
            return;
        };
        if save && self.layout.pane_exists(rename.pane) {
            let title = rename.input.read(cx).value().trim().to_owned();
            self.change(true, cx, move |l| {
                l.set_pane_title(rename.pane, (!title.is_empty()).then_some(title.as_str()));
            });
        } else {
            cx.notify();
        }
    }

    /// 개별 분할 칸 이름의 인라인 편집을 취소한다.
    pub(super) fn cancel_pane_rename(&mut self, cx: &mut Context<Self>) {
        self.finish_pane_rename(false, cx);
        self.pending_focus = PendingFocus::Workspace;
    }

    /// 탭 메뉴를 닫고 메뉴를 연 탭의 지금 번호를 돌려준다. 그사이 탭이 사라졌으면 `None`.
    fn take_tab_menu_target(&mut self, cx: &mut Context<Self>) -> Option<usize> {
        let (anchor, _) = self.tab_context_menu.take()?;
        let index = self.layout.tab_of_pane(anchor);
        if index.is_none() {
            cx.notify();
        }
        index
    }

    /// 닫힌 칸을 가리키는 탭 메뉴·닫기 확인·인라인 이름 변경을 비운다(`TERM-UI-4`).
    pub(super) fn forget_closed_tab_targets(&mut self, cx: &App) {
        let visible_tabs = self.workspace_tabs(cx);
        let layout = &self.layout;
        self.confirm_close_tab = self.confirm_close_tab.filter(|p| layout.pane_exists(*p));
        self.tab_context_menu = self
            .tab_context_menu
            .filter(|(p, _)| layout.pane_exists(*p));
        self.pending_running_close = self.pending_running_close.filter(|(target, _)| {
            let (PendingRunningClose::Tab(p) | PendingRunningClose::Pane(p)) = target;
            layout.pane_exists(*p)
        });
        let mut cleared_rename = false;
        if self.tab_rename.as_ref().is_some_and(|r| {
            !layout.pane_exists(r.pane)
                || layout
                    .tab_of_pane(r.pane)
                    .is_none_or(|index| !visible_tabs.contains(&index))
        }) {
            self.tab_rename = None;
            cleared_rename = true;
        }
        if self
            .pane_rename
            .as_ref()
            .is_some_and(|r| !layout.pane_exists(r.pane) || !layout.visible().contains(&r.pane))
        {
            self.pane_rename = None;
            cleared_rename = true;
        }
        if cleared_rename {
            self.files.refocus = true;
        }
    }

    /// OWE-734: 탭 우클릭 컨텍스트 메뉴를 연다.
    pub(super) fn open_tab_context_menu(
        &mut self,
        index: usize,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab) = self.layout.tabs().get(index) {
            self.tab_context_menu = Some((tab.focused, position));
            cx.notify();
        }
    }

    /// OWE-734: `keep_index`와 고정된 탭·봇 홈 탭을 제외한 나머지 탭을 일괄 닫는다.
    pub(super) fn close_other_tabs(&mut self, keep_index: usize, cx: &mut Context<Self>) {
        let closing = self
            .tabs_in_workspace(keep_index, cx)
            .into_iter()
            .filter(|&i| i != keep_index && !self.is_tab_unclosable(i))
            .collect();
        self.close_workspace_tabs(closing, keep_index, cx);
    }

    /// 현재 워크스페이스에서 오른쪽의 닫을 수 있는 탭만 닫는다.
    pub(super) fn close_tabs_to_right(&mut self, index: usize, cx: &mut Context<Self>) {
        let closing = self
            .tabs_in_workspace(index, cx)
            .into_iter()
            .filter(|&i| i > index && !self.is_tab_unclosable(i))
            .collect();
        self.close_workspace_tabs(closing, self.layout.active(), cx);
    }

    /// 현재 워크스페이스에서 왼쪽의 닫을 수 있는 탭만 닫는다.
    pub(super) fn close_tabs_to_left(&mut self, index: usize, cx: &mut Context<Self>) {
        let closing = self
            .tabs_in_workspace(index, cx)
            .into_iter()
            .filter(|&i| i < index && !self.is_tab_unclosable(i))
            .collect();
        self.close_workspace_tabs(closing, self.layout.active(), cx);
    }

    /// 현재 워크스페이스에서 비고정 파일 탭만 닫는다.
    pub(super) fn close_all_editor_tabs(&mut self, cx: &mut Context<Self>) {
        let closing = self
            .workspace_tabs(cx)
            .into_iter()
            .filter(|&i| self.layout.is_editor_tab(i) && !self.layout.is_tab_pinned(i))
            .collect();
        self.close_workspace_tabs(closing, self.layout.active(), cx);
    }

    /// OWE-734: `Ctrl+Tab` / `Ctrl+Shift+Tab`으로 최근 사용(MRU) 순서대로 탭을 순환한다.
    pub(super) fn on_recent_tab(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.page_open() || self.dashboard.is_some() {
            return;
        }
        self.tab_context_menu = None;
        let panes = self.recent_panes(cx);
        self.layout.cycle_pane_mru_in(delta, &panes);
        if let Some(cursor) = self.layout.pane_mru_cursor() {
            let order = self.layout.pane_mru_order();
            let row = order
                .iter()
                .take(cursor)
                .filter(|p| panes.contains(p))
                .count();
            self.recent_tab_scroll.scroll_to_item(row);
        }
        cx.notify();
    }

    fn recent_pane_workspace(&self, pane: PaneId, cx: &App) -> Option<krill_hosts::ssh::HostPath> {
        self.pane_workspace(pane, cx)
            .map(|w| krill_hosts::ssh::HostPath::new(w.host, w.folder))
    }

    pub(super) fn recent_panes(&self, cx: &App) -> Vec<PaneId> {
        let workspace = self
            .tab_workspace(self.layout.active(), cx)
            .map(|workspace| krill_hosts::ssh::HostPath::new(workspace.host, workspace.folder));
        self.layout
            .pane_mru_order()
            .into_iter()
            .filter(|&pane| {
                self.layout.mru_scope() == krill_app_core::layout::MruScope::AllWorkspaces
                    || (workspace.is_some() && workspace == self.recent_pane_workspace(pane, cx))
            })
            .collect()
    }

    /// OWE-734: `Ctrl` 키를 떼거나 스위처를 닫을 때 MRU 순서를 확정한다.
    pub(super) fn commit_mru_switcher(&mut self, cx: &mut Context<Self>) {
        if self.layout.mru_switching() {
            self.change(true, cx, |l| {
                l.commit_mru();
            });
        }
    }

    // Design adapted from Orca (.ref/orca/src/renderer/src/components/tab-bar/SortableTabContextMenu.tsx),
    // MIT License — Copyright (c) 2026 Lovecast Inc.
    pub(super) fn render_tab_context_menu(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Deferred> {
        let (anchor, pos) = self.tab_context_menu?;
        let index = self.layout.tab_of_pane(anchor)?;
        let tab = self.layout.tabs().get(index)?;
        let is_pinned = tab.pinned;
        let is_bot_home = self.is_bot_home_tab(index);
        let is_unclosable = is_pinned || is_bot_home;
        let current_color = tab.color;
        let visible = self.tabs_in_workspace(index, cx);
        let has_closable_others = visible
            .iter()
            .any(|&i| i != index && !self.is_tab_unclosable(i));
        let has_closable_right = visible
            .iter()
            .any(|&i| i > index && !self.is_tab_unclosable(i));
        let has_closable_left = visible
            .iter()
            .any(|&i| i < index && !self.is_tab_unclosable(i));
        let has_closable_editors = visible
            .iter()
            .any(|&i| !self.layout.is_tab_pinned(i) && self.layout.is_editor_tab(i));
        // OWE-736: 데몬이 세션 포크를 협상했을 때만 포크·이어하기 항목을 보인다.
        let pane = tab.focused;
        let is_session_tab =
            self.layout.file(pane).is_none() && self.layout.session(pane).is_some();
        let bot_session_restart = if is_session_tab {
            self.layout.session(pane).and_then(|sid| {
                let host = self.layout.host(pane).clone();
                self.sidebar_bots
                    .iter()
                    .find_map(|b| {
                        (b.host == host
                            && !b.paused
                            && b.sessions.iter().any(|s| s.session_id == sid))
                        .then(|| (host.clone(), b.id.clone(), sid))
                    })
                    .or_else(|| {
                        let bid = self.bound_bot_id_for_chat(&(host.clone(), sid), cx)?;
                        let paused = self
                            .sidebar_bots
                            .iter()
                            .find(|b| b.host == host && b.id == bid)
                            .is_some_and(|b| b.paused);
                        (!paused).then_some((host, bid, sid))
                    })
            })
        } else {
            None
        };
        let peer_supports_fork = self.peer_supports_fork(pane);
        let can_fork = self.can_fork_pane(pane, cx);
        let can_continue = self.can_continue_pane(pane);
        // OWE-874: 파일 탭이면 경로 복사·Finder 메뉴를 맨 위에 둔다(Orca EditorFileTabContextMenu).
        let file_path = self.layout.file(pane).map(ToOwned::to_owned);

        let p = ui::palette(cx);
        let viewport = window.viewport_size();
        let menu_w = px(232.);
        let max_w = (viewport.width - ui::SPACE_2 * 2.).max(px(0.));
        let max_h = (viewport.height - ui::SPACE_2 * 2.).max(px(0.));
        let x = pos
            .x
            .min((viewport.width - menu_w - ui::SPACE_2).max(ui::SPACE_2))
            .max(ui::SPACE_2);
        // Anchor above or below the pointer, using the actual available viewport half.
        // The scrollable menu fits even when rem-sized rows exceed the window.
        let below = pos.y <= viewport.height / 2.;
        let available_h = if below {
            viewport.height - pos.y - ui::SPACE_2
        } else {
            pos.y - ui::SPACE_2
        };

        // Color swatches are always enabled; Pin is disabled for Bot Home tabs (`CHAT-15`).
        // Other actual builders add themselves below; navigation never needs a global tab stop.
        let pin_enabled = !is_bot_home;
        let item_count = std::rc::Rc::new(std::cell::Cell::new(
            usize::from(pin_enabled) + 1 + krill_app_core::layout::TabColor::ALL.len(),
        ));
        let key_item_count = item_count.clone();
        let menu_item =
            |id: &'static str, label: &'static str, enabled: bool, shortcut: Option<String>| {
                if enabled {
                    item_count.set(item_count.get() + 1);
                }
                div()
                    .id(id)
                    .debug_selector(move || id.into())
                    .role(gpui::Role::MenuItem)
                    .aria_label(label)
                    .tab_index(0)
                    .tab_stop(enabled)
                    .focus_visible(|d| d.bg(p.accent).border_1().border_color(p.ring))
                    .px_2()
                    .py_1()
                    .rounded(ui::RADIUS_SM)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .text_size(ui::TEXT_SM)
                    .when(enabled, |d| {
                        d.cursor_pointer()
                            .text_color(p.popover_foreground)
                            .hover(|d| d.bg(p.accent).text_color(p.accent_foreground))
                    })
                    .when(!enabled, |d| d.text_color(p.muted_foreground).opacity(0.5))
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .children(shortcut.map(|sc| ui::keycap(p, sc)))
            };

        let pin_label = if is_pinned {
            text::UNPIN_TAB.get()
        } else {
            text::PIN_TAB.get()
        };
        let pin_svg = if is_pinned {
            ui::icons::PIN_OFF_SVG
        } else {
            ui::icons::PIN_SVG
        };

        let swatches = std::iter::once({
            let selected = current_color.is_none();
            div()
                .id("tab-menu-color-none")
                .role(gpui::Role::Button)
                .tab_index(0)
                .focus_visible(|d| d.border_1().border_color(p.ring))
                .debug_selector(|| "tab-menu-color-none".into())
                .aria_label(text::COLOR_NONE.get())
                .size(px(16.))
                .rounded_full()
                .border_1()
                .border_color(if selected {
                    p.foreground
                } else {
                    p.muted_foreground
                })
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .child(div().w(px(8.)).h(px(1.)).bg(p.muted_foreground))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let Some(index) = this.take_tab_menu_target(cx) else {
                        return;
                    };
                    this.change(true, cx, |l| {
                        l.set_tab_color(index, None);
                    });
                }))
                .into_any_element()
        })
        .chain(
            krill_app_core::layout::TabColor::ALL
                .into_iter()
                .enumerate()
                .map(|(ci, color)| {
                    let selected = current_color == Some(color);
                    let slug = color.slug();
                    div()
                        .id(("tab-menu-color", ci))
                        .role(gpui::Role::Button)
                        .tab_index(0)
                        .focus_visible(|d| d.border_color(p.ring))
                        .debug_selector(move || format!("tab-menu-color-{slug}"))
                        .aria_label(color_label(color))
                        .size(px(16.))
                        .rounded_full()
                        .bg(ui::tab_tag_color(color))
                        .border_2()
                        .border_color(if selected { p.foreground } else { p.popover })
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let Some(index) = this.take_tab_menu_target(cx) else {
                                return;
                            };
                            this.change(true, cx, |l| {
                                l.set_tab_color(index, Some(color));
                            });
                        }))
                        .into_any_element()
                }),
        );

        // OWE-874: 파일 탭 경로 메뉴(절대·상대 복사, Finder 보기). 세션 탭에는 두지 않는다.
        let mut file_items: Vec<AnyElement> = Vec::new();
        if let Some(path) = file_path {
            let abs = path.display().to_string();
            let rel = path
                .strip_prefix(self.folder())
                .map_or_else(|_| abs.clone(), |p| p.display().to_string());
            for (id, label, value) in [
                (
                    "tab-menu-copy-path",
                    krill_app_core::i18n::catalog::diff::EXPLORER_COPY_PATH.get(),
                    abs,
                ),
                (
                    "tab-menu-copy-relative-path",
                    krill_app_core::i18n::catalog::diff::EXPLORER_COPY_REL_PATH.get(),
                    rel,
                ),
            ] {
                file_items.push(
                    menu_item(id, label, true, None)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.tab_context_menu = None;
                            cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
                            cx.notify();
                        }))
                        .into_any_element(),
                );
            }
            let is_remote_file = self.layout.host(pane).is_remote();
            file_items.push(
                menu_item(
                    "tab-menu-reveal-finder",
                    krill_app_core::file_format::view::reveal_action_label(is_remote_file),
                    true,
                    None,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.tab_context_menu = None;
                    match this.file_host_for_pane(pane) {
                        super::files::FileHost::Local => {
                            #[cfg(not(test))]
                            krill_app_core::file_format::reveal_local_path(&path, cx);
                            #[cfg(test)]
                            let _ = &path;
                        }
                        super::files::FileHost::Remote(..) => {
                            this.start_file_pane_open(pane, true, cx);
                        }
                        super::files::FileHost::Unavailable(_) => {
                            this.notice = Some(
                                krill_app_core::i18n::catalog::editor::REMOTE_DISCONNECTED
                                    .get()
                                    .to_owned(),
                            );
                        }
                    }
                    cx.notify();
                }))
                .into_any_element(),
            );
            file_items.push(
                div()
                    .my_1()
                    .h(px(1.))
                    .w_full()
                    .bg(p.border)
                    .into_any_element(),
            );
        }
        if let Some(summary) = self.group_for_pane(pane).cloned() {
            item_count.set(item_count.get() + 1);
            let group_host = summary.host.clone();
            let gid = summary.group.id.clone();
            let new_thread_label = krill_app_core::i18n::catalog::bots::GRP_NEW_THREAD
                .format(&[("name", &summary.group.name)]);
            file_items.push(
                div()
                    .id("tab-menu-group-new-thread")
                    .debug_selector(|| "tab-menu-group-new-thread".into())
                    .role(gpui::Role::MenuItem)
                    .aria_label(new_thread_label.clone())
                    .tab_index(0)
                    .focus_visible(|d| d.bg(p.accent).border_1().border_color(p.ring))
                    .px_2()
                    .py_1()
                    .rounded(ui::RADIUS_SM)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .text_size(ui::TEXT_SM)
                    .cursor_pointer()
                    .text_color(p.popover_foreground)
                    .hover(|d| d.bg(p.accent).text_color(p.accent_foreground))
                    .child(div().flex_1().min_w_0().truncate().child(new_thread_label))
                    .child(
                        div()
                            .flex_none()
                            .text_size(ui::TEXT_2XS)
                            .text_color(p.muted_foreground)
                            .child(krill_app_core::i18n::catalog::bots::GRP_STARTS_FRESH.get()),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.tab_context_menu = None;
                        this.create_and_open_group_thread_on(&group_host, gid.clone(), window, cx);
                    }))
                    .into_any_element(),
            );
            file_items.push(
                div()
                    .my_1()
                    .h(px(1.))
                    .w_full()
                    .bg(p.border)
                    .into_any_element(),
            );
        }

        let menu = div()
            .id("tab-context-menu")
            .track_focus(&self.tab_menu_focus)
            .role(gpui::Role::Menu)
            .tab_group()
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    this.tab_context_menu = None;
                    cx.stop_propagation();
                    cx.notify();
                } else if matches!(event.keystroke.key.as_str(), "down" | "up" | "home" | "end")
                    && !event.keystroke.modifiers.control
                    && !event.keystroke.modifiers.alt
                    && !event.keystroke.modifiers.platform
                {
                    navigate_menu(
                        &this.tab_menu_focus,
                        &event.keystroke.key,
                        key_item_count.get(),
                        window,
                        cx,
                    );
                    cx.stop_propagation();
                    window.prevent_default();
                } else if event.keystroke.key == "tab"
                    && !event.keystroke.modifiers.control
                    && !event.keystroke.modifiers.alt
                    && !event.keystroke.modifiers.platform
                {
                    let key = if event.keystroke.modifiers.shift {
                        "up"
                    } else {
                        "down"
                    };
                    navigate_menu(&this.tab_menu_focus, key, key_item_count.get(), window, cx);
                    cx.stop_propagation();
                    window.prevent_default();
                }
            }))
            .debug_selector(|| "tab-context-menu".into())
            .occlude()
            .absolute()
            .left(x)
            .when(below, |d| d.top(pos.y.max(ui::SPACE_2)))
            .when(!below, |d| {
                d.bottom((viewport.height - pos.y).max(ui::SPACE_2))
            })
            .w(menu_w)
            .max_w(max_w)
            .max_h(available_h.max(px(0.)).min(max_h))
            .overflow_y_scroll()
            .p_1()
            .rounded(ui::RADIUS_MD)
            .bg(p.popover)
            .text_color(p.popover_foreground)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .font_family(ui::FONT_UI)
            .text_size(ui::TEXT_SM)
            .flex()
            .flex_col()
            .gap_0p5()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .children(file_items)
            .child(
                div()
                    .id("tab-menu-pin")
                    .role(gpui::Role::MenuItem)
                    .tab_index(0)
                    .tab_stop(pin_enabled)
                    .focus_visible(|d| d.border_1().border_color(p.ring))
                    .debug_selector(|| "tab-menu-pin".into())
                    .px_2()
                    .py_1()
                    .rounded(ui::RADIUS_SM)
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(pin_enabled, |d| {
                        d.cursor_pointer()
                            .text_color(p.popover_foreground)
                            .hover(|d| d.bg(p.accent).text_color(p.accent_foreground))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let Some(index) = this.take_tab_menu_target(cx) else {
                                    return;
                                };
                                this.change(true, cx, |l| {
                                    l.toggle_pin_tab(index);
                                });
                            }))
                    })
                    .when(!pin_enabled, |d| {
                        d.text_color(p.muted_foreground).opacity(0.5)
                    })
                    .child(ui::icons::svg_box(
                        pin_svg,
                        13.,
                        if pin_enabled {
                            p.popover_foreground
                        } else {
                            p.muted_foreground
                        },
                    ))
                    .child(pin_label),
            )
            .child(div().my_1().h(px(1.)).w_full().bg(p.border))
            // OWE-870: 탭 이름 변경(더블클릭과 같은 대화상자). 봇 홈 탭은 이름이 고정되어 비활성화한다.
            .child(
                menu_item(
                    "tab-menu-rename",
                    text::RENAME_TAB.get(),
                    !is_bot_home,
                    None,
                )
                .when(!is_bot_home, |d| {
                    d.on_click(cx.listener(move |this, _, window, cx| {
                        let Some(index) = this.take_tab_menu_target(cx) else {
                            return;
                        };
                        this.begin_tab_rename(index, window, cx);
                    }))
                }),
            )
            .child(
                menu_item(
                    "tab-menu-close",
                    text::CLOSE_TAB_MENU.get(),
                    !is_unclosable,
                    krill_app_core::keys::shortcut_label(window, &super::CloseTab),
                )
                .when(!is_unclosable, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| {
                        let Some(index) = this.take_tab_menu_target(cx) else {
                            return;
                        };
                        if !this.is_tab_unclosable(index) {
                            this.request_close_tab(index, cx);
                        }
                    }))
                }),
            )
            .child(
                menu_item(
                    "tab-menu-close-others",
                    text::CLOSE_OTHER_TABS.get(),
                    has_closable_others,
                    None,
                )
                .when(has_closable_others, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| {
                        let Some(index) = this.take_tab_menu_target(cx) else {
                            return;
                        };
                        this.close_other_tabs(index, cx);
                    }))
                }),
            )
            .child(
                menu_item(
                    "tab-menu-close-right",
                    text::CLOSE_TABS_TO_RIGHT.get(),
                    has_closable_right,
                    None,
                )
                .when(has_closable_right, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| {
                        let Some(index) = this.take_tab_menu_target(cx) else {
                            return;
                        };
                        this.close_tabs_to_right(index, cx);
                    }))
                }),
            )
            // OWE-870: 왼쪽 탭 닫기(핀 고정 탭은 유지).
            .child(
                menu_item(
                    "tab-menu-close-left",
                    text::CLOSE_TABS_TO_LEFT.get(),
                    has_closable_left,
                    None,
                )
                .when(has_closable_left, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| {
                        let Some(index) = this.take_tab_menu_target(cx) else {
                            return;
                        };
                        this.close_tabs_to_left(index, cx);
                    }))
                }),
            )
            .child(
                menu_item(
                    "tab-menu-close-editors",
                    text::CLOSE_ALL_EDITOR_TABS.get(),
                    has_closable_editors,
                    None,
                )
                .when(has_closable_editors, |d| {
                    d.on_click(cx.listener(|this, _, _, cx| {
                        this.tab_context_menu = None;
                        this.close_all_editor_tabs(cx);
                    }))
                }),
            )
            .when(is_session_tab, |d| {
                d.child(div().my_1().h(px(1.)).w_full().bg(p.border))
                    .child(
                        menu_item(
                            "tab-menu-toggle-chat",
                            text::TOGGLE_CHAT_VIEW.get(),
                            true,
                            krill_app_core::keys::shortcut_label(window, &super::ToggleChatView),
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.tab_context_menu = None;
                                let Some(tab) = this.layout.tab_of_pane(pane) else {
                                    return;
                                };
                                if this.layout.focused() != Some(pane) {
                                    this.change(false, cx, |l| {
                                        l.activate(tab);
                                        l.focus(pane);
                                    });
                                }
                                this.toggle_chat_view_with_focus(window, cx);
                            },
                        )),
                    )
                    .when_some(bot_session_restart, |d, (r_host, r_bot, r_sid)| {
                        d.child(
                            menu_item(
                                "tab-menu-restart-bot-session",
                                krill_app_core::i18n::catalog::bots::SB_RESTART_SESSION.get(),
                                true,
                                None,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.tab_context_menu = None;
                                    this.restart_bot_session_on(&r_host, &r_bot, Some(r_sid), cx);
                                },
                            )),
                        )
                    })
            })
            .when(peer_supports_fork, |d| {
                d.child(div().my_1().h(px(1.)).w_full().bg(p.border))
                    .child(
                        menu_item("tab-menu-fork", text::FORK_SESSION.get(), can_fork, None).when(
                            can_fork,
                            |d| {
                                d.on_click(cx.listener(move |this, _, _, cx| {
                                    this.tab_context_menu = None;
                                    this.fork_pane_session(pane, cx);
                                }))
                            },
                        ),
                    )
                    .child(
                        menu_item(
                            "tab-menu-continue",
                            text::CONTINUE_IN_NEW_SESSION.get(),
                            can_continue,
                            None,
                        )
                        .when(can_continue, |d| {
                            d.on_click(cx.listener(move |this, _, window, cx| {
                                this.tab_context_menu = None;
                                this.open_continue_session(pane, window, cx);
                            }))
                        }),
                    )
            })
            .child(div().my_1().h(px(1.)).w_full().bg(p.border))
            .child(
                div()
                    .px_2()
                    .pt_1()
                    .pb_1p5()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .text_size(ui::TEXT_XS)
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(p.muted_foreground)
                            .child(text::TAB_COLOR.get()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_1()
                            .children(swatches),
                    ),
            );

        Some(
            gpui::deferred(
                gpui::anchored().position(point(px(0.), px(0.))).child(
                    div()
                        .id("tab-context-menu-backdrop")
                        .debug_selector(|| "tab-context-menu-backdrop".into())
                        .occlude()
                        .w(viewport.width)
                        .h(viewport.height)
                        .relative()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.tab_context_menu = None;
                                cx.notify();
                            }),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|this, _, _, cx| {
                                this.tab_context_menu = None;
                                cx.notify();
                            }),
                        )
                        .child(menu),
                ),
            )
            .with_priority(2),
        )
    }

    /// OWE-734: 고정된 탭 닫기 확인 모달(`PinnedTabCloseDialog`).
    pub(super) fn render_pinned_close_dialog(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Deferred> {
        let index = self.layout.tab_of_pane(self.confirm_close_tab?)?;
        let tab = self.layout.tabs().get(index)?;
        let label = self.pane_label(tab.focused, cx);
        let p = ui::palette(cx);
        let card = div()
            .id("pinned-tab-close-dialog")
            .capture_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    this.cancel_close_pinned_tab(cx);
                    cx.stop_propagation();
                } else if event.keystroke.key == "enter" && this.tab_dialog_focus.is_focused(window)
                {
                    this.confirm_close_pinned_tab(cx);
                    cx.stop_propagation();
                }
            }))
            .role(gpui::Role::AlertDialog)
            .debug_selector(|| "pinned-tab-close-dialog".into())
            .occlude()
            .w(ui::DIALOG_WIDTH)
            .max_w((window.viewport_size().width - ui::SPACE_4 * 2.).max(px(0.)))
            .max_h((window.viewport_size().height - ui::SPACE_4 * 2.).max(px(0.)))
            .p_4()
            .rounded(ui::RADIUS_LG)
            .bg(p.popover)
            .text_color(p.popover_foreground)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .font_family(ui::FONT_UI)
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .id("pinned-tab-close-dialog-body")
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(ui::TEXT_LG)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(p.popover_foreground)
                            .child(text::PINNED_CLOSE_TITLE.get()),
                    )
                    .child(
                        div()
                            .text_size(ui::TEXT_XS)
                            .font_family(ui::FONT_UI)
                            .text_color(p.muted_foreground)
                            .truncate()
                            .child(label.clone()),
                    )
                    .child(
                        div()
                            .text_size(ui::TEXT_SM)
                            .text_color(p.muted_foreground)
                            .child(text::PINNED_CLOSE_DETAIL.format(&[("title", label.as_str())])),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_none()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .child(
                        ui::ghost("cancel-close-pinned-tab", text::PINNED_CLOSE_CANCEL.get())
                            .debug_selector(|| "cancel-close-pinned-tab".into())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.cancel_close_pinned_tab(cx);
                            })),
                    )
                    .child(
                        Button::new("confirm-close-pinned-tab")
                            .small()
                            .danger()
                            .label(text::PINNED_CLOSE_CONFIRM.get())
                            .debug_selector(|| "confirm-close-pinned-tab".into())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.confirm_close_pinned_tab(cx);
                            })),
                    ),
            );
        Some(ui::modal_backdrop(
            window.viewport_size(),
            ui::modal_focus_scope(card, &self.tab_dialog_focus),
        ))
    }

    /// OWE-872: 실행 중 닫기 확인 대화상자의 본문 문구. 전경 프로세스 이름이 있으면 함께 보인다.
    pub(super) fn running_close_detail(&self, cx: &App) -> Option<String> {
        let (pending, _) = self.pending_running_close.as_ref()?;
        let (title, process) = match *pending {
            PendingRunningClose::Tab(anchor) => {
                let index = self.layout.tab_of_pane(anchor)?;
                let process = self
                    .layout
                    .tab_panes(index)
                    .into_iter()
                    .find_map(|p| self.pane_running_process(p, cx));
                (self.tab_display_label(index, cx), process)
            }
            PendingRunningClose::Pane(pane) => {
                if !self.layout.tabs().iter().any(|t| t.root.contains(pane)) {
                    return None;
                }
                (
                    self.pane_label(pane, cx),
                    self.pane_running_process(pane, cx),
                )
            }
        };
        Some(match process {
            Some(process) => text::RUNNING_CLOSE_PROCESS_DETAIL
                .format(&[("title", title.as_str()), ("process", process.as_str())]),
            None => text::RUNNING_CLOSE_DETAIL.format(&[("title", title.as_str())]),
        })
    }

    /// OWE-872: 실행 중인 탭·칸 닫기 확인 대화상자('다시 묻지 않기' 포함).
    pub(super) fn render_running_close_dialog(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Deferred> {
        let (_, dont_ask) = self.pending_running_close.as_ref()?;
        let checked = *dont_ask;
        // 대화상자를 기다리는 동안 대상이 사라졌으면 그리지 않는다.
        let detail = self.running_close_detail(cx)?;
        let p = ui::palette(cx);
        let card = div()
            .id("running-close-dialog")
            .capture_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    this.cancel_running_close(cx);
                    cx.stop_propagation();
                } else if event.keystroke.key == "enter" && this.tab_dialog_focus.is_focused(window)
                {
                    this.confirm_running_close(cx);
                    cx.stop_propagation();
                }
            }))
            .role(gpui::Role::AlertDialog)
            .debug_selector(|| "running-close-dialog".into())
            .occlude()
            .w(ui::DIALOG_WIDTH)
            .max_w((window.viewport_size().width - ui::SPACE_4 * 2.).max(px(0.)))
            .max_h((window.viewport_size().height - ui::SPACE_4 * 2.).max(px(0.)))
            .p_4()
            .rounded(ui::RADIUS_LG)
            .bg(p.popover)
            .text_color(p.popover_foreground)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .font_family(ui::FONT_UI)
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .id("running-close-dialog-body")
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(ui::TEXT_LG)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(p.foreground)
                            .child(text::RUNNING_CLOSE_TITLE.get()),
                    )
                    .child(
                        div()
                            .text_size(ui::TEXT_SM)
                            .text_color(p.muted_foreground)
                            .child(detail),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .debug_selector(|| "dont-ask-again".into())
                    .child(
                        Checkbox::new("dont-ask-again")
                            .label(text::DONT_ASK_AGAIN.get())
                            .checked(checked)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                if let Some((_, dont_ask)) = this.pending_running_close.as_mut() {
                                    *dont_ask = *checked;
                                }
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_none()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .child(
                        ui::ghost("cancel-running-close", text::RUNNING_CLOSE_CANCEL.get())
                            .debug_selector(|| "cancel-running-close".into())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.cancel_running_close(cx);
                            })),
                    )
                    .child(
                        Button::new("confirm-running-close")
                            .debug_selector(|| "confirm-running-close".into())
                            .small()
                            .danger()
                            .label(text::RUNNING_CLOSE_CONFIRM.get())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.confirm_running_close(cx);
                            })),
                    ),
            );
        Some(ui::modal_backdrop(
            window.viewport_size(),
            ui::modal_focus_scope(card, &self.tab_dialog_focus),
        ))
    }

    // Design adapted from Orca (.ref/orca/src/renderer/src/components/tab-bar/RecentTabSwitcher.tsx),
    // MIT License — Copyright (c) 2026 Lovecast Inc.
    pub(super) fn render_recent_tab_switcher(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Deferred> {
        let cursor = self.layout.pane_mru_cursor()?;
        let p = ui::palette(cx);
        let panes = self.recent_panes(cx);
        let all = self.layout.mru_scope() == krill_app_core::layout::MruScope::AllWorkspaces;
        let rows = self
            .layout
            .pane_mru_order()
            .iter()
            .copied()
            .enumerate()
            .filter_map(|(pos, pane)| {
                if !panes.contains(&pane) {
                    return None;
                }
                let tab_idx = (0..self.layout.tabs().len())
                    .find(|&i| self.layout.tab_panes(i).contains(&pane))?;
                let tab = self.layout.tabs().get(tab_idx)?;
                let mut label = if self.layout.tab_panes(tab_idx).len() == 1 {
                    self.tab_display_label(tab_idx, cx)
                } else {
                    self.pane_label(pane, cx)
                };
                if all && let Some(workspace) = self.recent_pane_workspace(pane, cx) {
                    label = format!(
                        "{label} · {} · {}",
                        workspace.host,
                        workspace.path.display()
                    );
                }
                let selected = pos == cursor;
                let is_file = self.layout.file(pane).is_some();
                let host = self.layout.host(pane);
                let session = self
                    .layout
                    .session(pane)
                    .and_then(|id| self.sidebar.read(cx).session_on(host, id));
                let launch_agent = match self.layout.launch(pane).map(|l| &l.program) {
                    Some(Program::Agent { id }) => launch_agent_id(id),
                    _ => "",
                };
                let agent = session.map_or_else(
                    || launch_agent.to_owned(),
                    |s| {
                        let inferred = ui::status::infer_agent_from_status(&s.status, &label);
                        if inferred.is_empty() {
                            launch_agent.to_owned()
                        } else {
                            inferred.to_owned()
                        }
                    },
                );
                Some(
                    div()
                        .id(("recent-tab-item", pane.get()))
                        .debug_selector(move || format!("recent-tab-item-{}", pane.get()))
                        .role(gpui::Role::ListBoxOption)
                        .aria_selected(selected)
                        .when(
                            selected,
                            gpui::StatefulInteractiveElement::aria_active_descendant,
                        )
                        .h(px(32.))
                        .flex_none()
                        .px_3()
                        .flex()
                        .items_center()
                        .gap_2()
                        .cursor_pointer()
                        .text_size(ui::TEXT_SM)
                        .when(selected, |d| d.bg(p.accent).text_color(p.accent_foreground))
                        .when(!selected, |d| {
                            d.text_color(p.foreground).hover(|d| d.bg(p.accent))
                        })
                        .when(tab.pinned, |d| {
                            d.child(ui::icons::svg_box(
                                ui::icons::PIN_SVG,
                                11.,
                                p.muted_foreground,
                            ))
                        })
                        .children(tab.color.map(|color| {
                            div()
                                .flex_none()
                                .size(ui::STATE_DOT)
                                .rounded_full()
                                .bg(ui::tab_tag_color(color))
                        }))
                        .child(if is_file {
                            Icon::new(IconName::FileText).small().into_any_element()
                        } else {
                            // OWE-886: 빈 에이전트도 `status::agent_icon` 하나로 통일(§6.5).
                            ui::status::agent_icon(&agent, ui::ICON_MD, p.foreground)
                        })
                        .child(div().flex_1().min_w_0().truncate().child(label))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.change(true, cx, |l| {
                                l.activate(tab_idx);
                                l.focus(pane);
                            });
                        })),
                )
            })
            .collect::<Vec<_>>();

        let card = div()
            .id("recent-tab-switcher")
            .debug_selector(|| "recent-tab-switcher".into())
            .occlude()
            .w(ui::DIALOG_WIDTH)
            .max_w((window.viewport_size().width - ui::SPACE_4 * 2.).max(px(0.)))
            .max_h((window.viewport_size().height - ui::SPACE_4 * 2.).max(px(0.)))
            .rounded(ui::RADIUS_LG)
            .bg(p.popover)
            .text_color(p.popover_foreground)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .font_family(ui::FONT_UI)
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(p.border)
                    .text_size(ui::TEXT_XS)
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(p.muted_foreground)
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(text::RECENT_TABS_TITLE.get())
                    .child(
                        Checkbox::new("recent-all-workspaces")
                            .label(text::RECENT_ALL_WORKSPACES.get())
                            .checked(all)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.layout.toggle_mru_scope();
                                this.on_recent_tab(0, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .id("recent-tab-list")
                    .debug_selector(|| "recent-tab-list".into())
                    .role(gpui::Role::ListBox)
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.recent_tab_scroll)
                    .py_1()
                    .flex()
                    .flex_col()
                    .children(rows),
            );

        let backdrop = div()
            .id("recent-tab-switcher-backdrop")
            .debug_selector(|| "recent-tab-switcher-backdrop".into())
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.layout.cancel_mru();
                    cx.notify();
                }),
            )
            .child(card.on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            }));

        Some(ui::modal_backdrop(window.viewport_size(), backdrop))
    }
}

fn color_label(color: krill_app_core::layout::TabColor) -> &'static str {
    use krill_app_core::layout::TabColor;
    match color {
        TabColor::Blue => text::COLOR_BLUE.get(),
        TabColor::Purple => text::COLOR_PURPLE.get(),
        TabColor::Pink => text::COLOR_PINK.get(),
        TabColor::Red => text::COLOR_RED.get(),
        TabColor::Orange => text::COLOR_ORANGE.get(),
        TabColor::Yellow => text::COLOR_YELLOW.get(),
        TabColor::Green => text::COLOR_GREEN.get(),
        TabColor::Teal => text::COLOR_TEAL.get(),
        TabColor::Gray => text::COLOR_GRAY.get(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// APP-F01 후속: 닫은 원격 파일 탭을 다시 열 때(⌘⇧T) 포커스 칸 기준으로 같은 경로의 로컬 칸을
    /// 재사용한 뒤 호스트만 바꾸면 로컬에서 읽은 버퍼가 원격 칸이 된다. 원격 호스트의 새 칸으로 열어야 한다.
    #[cfg(unix)]
    #[gpui::test]
    fn reopen_closed_remote_file_tab_never_rebinds_loaded_local_pane(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::shell::tests::{layout_of, open, state_path};
        use krill_app_core::hosts::{HostId, HostStatus, RemoteHostSpec};
        use std::collections::BTreeMap;

        let dir = std::env::temp_dir().join(format!("mk-tabs-reopen-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let wt = dir.join("wt-1");
        std::fs::create_dir_all(&wt).unwrap();
        let readme = wt.join("README.md");
        std::fs::write(&readme, "# local\n").unwrap();
        let (view, cx) = open(cx, state_path("tabs-reopen-remote-file"));
        let host = HostId::Remote("studio".into());
        cx.update(|_, cx| {
            view.update(cx, |s, cx| {
                s.host_manager.sync_specs(&[RemoteHostSpec {
                    id: "studio".into(),
                    label: "Studio".into(),
                    address: "owen@studio.local".into(),
                    port: None,
                    identity_file: None,
                    remote_socket: None,
                }]);
                s.sidebar.update(cx, |sb, cx| {
                    sb.set_remote_snapshot_for_test(
                        "studio",
                        HostStatus::Connected,
                        krill_app_core::sidebar::Snapshot {
                            sessions: Vec::new(),
                            trees: BTreeMap::from([(dir.clone(), vec![wt.clone()])]),
                        },
                        cx,
                    );
                    sb.select_worktree(Some(wt.clone()), cx);
                });
                // 같은 경로를 로컬 칸으로 연다(로컬 내용을 읽은 에디터).
                s.open_file_on(HostId::Local, readme.clone(), cx);
            });
        });
        cx.run_until_parked();
        let local_pane = layout_of(&view, cx).active_tab().focused;
        assert_eq!(layout_of(&view, cx).host(local_pane), &HostId::Local);
        let launch = Create {
            account: None,
            program: Program::Login,
            cwd: wt.as_os_str().as_bytes().to_vec(),
            cols: pane::SIZE.0,
            rows: pane::SIZE.1,
        };
        cx.update(|_, cx| {
            view.update(cx, |s, cx| {
                // 같은 탭에 선택된 원격 작업공간의 칸을 두면 탭의 작업공간이 원격으로 판정되고,
                // 포커스는 로컬 파일 칸에 남는다(분할 탭).
                s.layout.split(Axis::Horizontal);
                let remote_pane = s.layout.focused().unwrap();
                s.layout.set_host(remote_pane, host.clone());
                s.layout.set_launch(remote_pane, launch.clone());
                s.layout.focus(local_pane);
                let active = s.layout.active();
                assert_eq!(
                    s.tab_workspace(active, cx).map(|w| w.host),
                    Some(host.clone())
                );
                s.closed_tabs.push(ClosedTab {
                    workspace: workspaces::Workspace {
                        host: host.clone(),
                        folder: wt.clone(),
                    },
                    position: 0,
                    launch,
                    file: Some(readme.clone()),
                    title: None,
                    color: None,
                });
                s.reopen_closed_tab(cx);
            });
        });
        let l = layout_of(&view, cx);
        assert_eq!(
            l.host(local_pane),
            &HostId::Local,
            "a loaded local editor pane must never be rebound to the remote host"
        );
        assert_eq!(l.file(local_pane), Some(readme.as_path()));
        let reopened = l.active_tab().focused;
        assert_ne!(reopened, local_pane);
        assert_eq!(l.host(reopened), &host);
        assert_eq!(l.file(reopened), Some(readme.as_path()));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[gpui::test]
    fn tabs_leaf_switcher_scope_keeps_remote_workspace_separate(cx: &mut gpui::TestAppContext) {
        use crate::shell::tests::{open, state_path};
        use krill_app_core::hosts::HostId;
        let (view, cx) = open(cx, state_path("leaf-switcher"));
        cx.update(|_, cx| {
            view.update(cx, |shell, cx| {
                let first = shell.layout.focused().unwrap();
                shell.layout.split(Axis::Horizontal);
                let second = shell.layout.focused().unwrap();
                shell.layout.new_tab();
                let remote = shell.layout.focused().unwrap();
                shell.layout.set_host(remote, HostId::Remote("peer".into()));
                shell.layout.activate(0);
                assert_eq!(shell.layout.focused(), Some(second));
                let local = shell.recent_panes(cx);
                assert!(local.contains(&first) && local.contains(&second));
                assert!(!local.contains(&remote));
                shell.on_recent_tab(1, cx);
                assert_eq!(
                    shell.layout.pane_mru_order()[shell.layout.pane_mru_cursor().unwrap()],
                    first
                );
                shell.layout.toggle_mru_scope();
                shell.on_recent_tab(1, cx);
                let all = shell.recent_panes(cx);
                assert!(all.contains(&remote));
                assert_eq!(
                    shell.layout.pane_mru_order()[shell.layout.pane_mru_cursor().unwrap()],
                    remote
                );
                shell.layout.commit_mru();
                assert_eq!(shell.layout.focused(), Some(remote));
                assert_eq!(shell.layout.host(remote), &HostId::Remote("peer".into()));
            });
        });
    }

    /// OWE-886: 탭·패인 헤더 에이전트 아이콘은 브랜드 자산(`agent_icon_bytes`)로 통일하며,
    /// 핀 고정 아이콘(`PIN_SVG`)과 겹치지 않아야 한다.
    #[test]
    fn brand_icons_differ_from_pin() {
        let pin = ui::icons::PIN_SVG;
        let icons = [
            ("claude", ui::icons::agent_icon_bytes("claude")),
            ("codex", ui::icons::agent_icon_bytes("codex")),
            ("agy", ui::icons::agent_icon_bytes("agy")),
            ("cursor", ui::icons::agent_icon_bytes("cursor")),
        ];
        for (name, bytes) in icons {
            assert_ne!(bytes, pin, "{name}가 핀 아이콘과 같음");
        }
        for (i, (a, ba)) in icons.iter().enumerate() {
            for (b, bb) in &icons[i + 1..] {
                assert_ne!(ba, bb, "{a}와 {b} 브랜드 아이콘 중복");
            }
        }
    }

    #[cfg(unix)]
    #[gpui::test]
    fn local_tab_launchers_override_inherited_remote_host_and_cwd(cx: &mut gpui::TestAppContext) {
        use crate::shell::tests::{open, state_path};
        use krill_app_core::hosts::HostId;
        use krill_proto::control::{Create, Program};
        use std::path::Path;

        let (view, cx) = open(cx, state_path("local-tab-overrides-remote-host"));
        let remote = HostId::Remote("studio".into());
        let remote_pane = cx.update(|_, cx| {
            view.update(cx, |shell, _| {
                let pane = shell.layout.focused().unwrap();
                shell.layout.set_host(pane, remote.clone());
                shell.layout.set_launch(
                    pane,
                    Create {
                        account: None,
                        program: Program::Login,
                        cwd: b"/remote/repo".to_vec(),
                        cols: 80,
                        rows: 24,
                    },
                );
                pane
            })
        });

        // 1. Opening a Local folder tab while focused on a Remote pane must target HostId::Local.
        cx.update(|_, cx| {
            view.update(cx, |shell, cx| {
                shell.new_folder_tab_on(HostId::Local, Path::new("/tmp"), Program::Login, cx);
                let pane = shell.layout.focused().unwrap();
                assert_eq!(shell.layout.host(pane), &HostId::Local);
                assert_eq!(
                    shell.layout.launch(pane).map(|c| c.cwd.as_slice()),
                    Some(b"/tmp".as_slice())
                );
            });
        });

        // 2. new_tab_on_launch_host with launch_host = Local from a focused Remote pane
        //    must create a Local pane and must not retain the remote pane's launch.cwd.
        cx.update(|_, cx| {
            view.update(cx, |shell, cx| {
                shell.layout.activate(0);
                shell.layout.focus(remote_pane);
                shell.launch_host = HostId::Local;
                shell.new_tab_on_launch_host(cx);
                let pane = shell.layout.focused().unwrap();
                assert_eq!(shell.layout.host(pane), &HostId::Local);
                assert_ne!(
                    shell.layout.launch(pane).map(|c| c.cwd.as_slice()),
                    Some(b"/remote/repo".as_slice())
                );
            });
        });

        // 3. new_agent_with_optional_account with launch_host = Local from a focused Remote pane
        //    must create a Local pane.
        cx.update(|_, cx| {
            view.update(cx, |shell, cx| {
                shell.layout.activate(0);
                shell.layout.focus(remote_pane);
                shell.launch_host = HostId::Local;
                shell.new_agent_with_optional_account("claude".into(), None, cx);
                let pane = shell.layout.focused().unwrap();
                assert_eq!(shell.layout.host(pane), &HostId::Local);
            });
        });
    }
}
