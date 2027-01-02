// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! One bot in the Bots section (Orca `BotSidebarEntry`/`BotRow`/`BotSidebarRow`): the 32 px
//! picture with its corner badge, name and age, the activity line (`BotRowActivityLine`), the
//! fold strip, the hover card (`BotHoverDetails`/`BotHoverNeedsYou`) and the right-click menu.

use gpui::{AnyElement, Context, FontWeight, SharedString, Window, div, prelude::*, px};
use gpui_component::button::ButtonVariants as _;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_component::{IconName, Sizable as _};
use krill_app_core::i18n::catalog::bots as text;
use krill_app_core::ui;
use krill_bots_ui::bots::SidebarBot;
use krill_bots_ui::bots::sidebar_view::{self as view, LineChat, RowLine};
use krill_proto::SessionId;
use krill_proto::bots::BotId;
use krill_proto::control::AgentState;

use super::{Shell, ShellAction, now_secs};

pub(super) const AVATAR: f32 = 32.;

/// Formats an attention badge count, capping values above 99 as `"99+"`.
pub(super) fn format_attention_count(count: usize) -> String {
    if count > 99 {
        "99+".to_owned()
    } else {
        count.to_string()
    }
}

/// Localized accessible label/tooltip for a needs-you attention badge.
pub(super) fn attention_label(count: usize) -> SharedString {
    if count == 1 {
        text::SB_NEEDS_YOU_ONE.format(&[("n", "1")]).into()
    } else {
        text::SB_NEEDS_YOU_MANY
            .format(&[("n", &count.to_string())])
            .into()
    }
}

/// High-visibility orange pill badge for bots, groups, folders, section header, and scope tab.
/// Uses `p.agent_question` + `p.warning_foreground` so it is immediately distinct from working
/// spinners (`p.warning`), filter count badges (`p.primary`), and suggestion pills.
pub(in crate::shell) fn render_attention_badge(
    elem_id: String,
    dbg_sel: String,
    count: usize,
    compact: bool,
    p: &ui::Palette,
) -> gpui::Stateful<gpui::Div> {
    let label = format_attention_count(count);
    let tip = attention_label(count);
    let tip_tt = tip.clone();
    let height = if compact { px(14.) } else { px(16.) };
    let text_size = if compact { ui::TEXT_3XS } else { ui::TEXT_2XS };
    div()
        .id(SharedString::from(elem_id))
        .debug_selector(move || dbg_sel.clone())
        .role(gpui::Role::Status)
        .aria_label(tip)
        .flex_none()
        .min_w(height)
        .h(height)
        .px_1()
        .rounded_full()
        .bg(p.agent_question)
        .text_color(p.warning_foreground)
        .text_size(text_size)
        .line_height(gpui::relative(1.))
        .font_family(ui::FONT_MONO)
        .font_weight(FontWeight::SEMIBOLD)
        .flex()
        .items_center()
        .justify_center()
        .tooltip(move |window, cx| {
            gpui_component::tooltip::Tooltip::new(tip_tt.clone()).build(window, cx)
        })
        .child(label)
}

/// Compact remote host pill matching the Projects sidebar's remote host badge
/// (`sidebar/view.rs`: `px-1 rounded-xs bg-worktree-sidebar-accent text-2xs text-muted-foreground`)
/// with a server glyph and `"Runs on {host}"` tooltip.
pub(in crate::shell) fn render_remote_host_badge(
    elem_id: String,
    dbg_sel: String,
    host_label: SharedString,
    p: &ui::Palette,
) -> gpui::Stateful<gpui::Div> {
    let tip: SharedString = text::SB_RUNS_ON
        .format(&[("host", host_label.as_ref())])
        .into();
    div()
        .id(SharedString::from(elem_id))
        .debug_selector(move || dbg_sel.clone())
        // DESK-1: the pill gives way before the bot's name does (down to its server glyph).
        .min_w(REMOTE_BADGE_MIN_WIDTH)
        .flex_shrink_1()
        .max_w(REMOTE_BADGE_MAX_WIDTH)
        .overflow_hidden()
        .px_1()
        .rounded(ui::RADIUS_XS)
        .bg(p.worktree_sidebar_accent)
        .flex()
        .items_center()
        .gap_0p5()
        .text_size(ui::TEXT_2XS)
        .line_height(gpui::relative(1.2))
        .text_color(p.muted_foreground)
        .tooltip(move |window, cx| {
            gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
        })
        .child(div().flex_none().child(ui::icons::svg_box(
            ui::icons::SERVER_SVG,
            10.,
            p.muted_foreground,
        )))
        .child(div().min_w_0().truncate().child(host_label))
}

/// The remote host pill's widest and narrowest widths (`F-03`: generous max width so remote host
/// names like `AuditRemote` stay legible instead of truncating to 4 chars).
const REMOTE_BADGE_MAX_WIDTH: gpui::Pixels = px(140.);
const REMOTE_BADGE_MIN_WIDTH: gpui::Pixels = px(18.);
/// The bot name keeps at least this much of a crowded title row (DESK-1).
const BOT_NAME_MIN_WIDTH: f32 = 64.;

/// How much of the title row the bot's name keeps before anything else shrinks it: its own
/// rough width up to [`BOT_NAME_MIN_WIDTH`], so a short name never reserves empty space and a
/// long one is never crushed to two letters next to the host pill and the fold strip.
pub(super) fn bot_name_min_width(name: &str) -> f32 {
    let estimate: f32 = name
        .chars()
        .map(|c| if is_wide_char(c) { 12. } else { 6.5 })
        .sum();
    estimate.min(BOT_NAME_MIN_WIDTH)
}

/// CJK / Hangul / full-width glyphs, drawn about twice as wide as Latin ones.
const fn is_wide_char(c: char) -> bool {
    matches!(c as u32,
        0x1100..=0x115F
        | 0x2E80..=0xA4CF
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE4F
        | 0xFF00..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x1F300..=0x1FAFF
        | 0x20000..=0x3FFFD)
}

/// Orca `--color-worktree-sidebar-divider`: 15% foreground mixed over `--worktree-sidebar-border`.
fn worktree_sidebar_divider(p: &ui::Palette) -> gpui::Hsla {
    p.worktree_sidebar_border
        .blend(p.worktree_sidebar_foreground.opacity(0.15))
}

/// Orca `BotRowStatus`: the avatar shows exceptions; working shows at the row's end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RowStatus {
    Working,
    Permission,
    Active,
    Inactive,
}

/// A chat, worker or run stopped on its usage limit (Orca `BotRowLimit`).
#[derive(Debug, Clone)]
pub(super) struct UsageStop {
    pub place: Option<String>,
    pub auto: bool,
    pub time: Option<String>,
}

impl UsageStop {
    /// Orca `usageLimitStopText`.
    pub fn text(&self) -> String {
        match (&self.time, self.auto) {
            (Some(t), true) => text::SB_LIMIT_CONTINUES.format(&[("time", t)]),
            (Some(t), false) => text::SB_LIMIT_HIT.format(&[("time", t)]),
            (None, _) => text::SB_LIMIT_HIT_NO_TIME.get().to_owned(),
        }
    }

    /// Orca `usageLimitStopTip`.
    pub fn tip(&self, agent: &str) -> String {
        let time = self.time.as_deref().unwrap_or("?");
        if self.auto {
            text::SB_LIMIT_CONTINUES_TIP.format(&[("time", time)])
        } else {
            text::SB_LIMIT_HIT_TIP.format(&[("agent", agent), ("time", time)])
        }
    }
}

/// One of the bot's chats as the sidebar shows it.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent row flags, as Orca's chat"
)]
#[derive(Debug, Clone)]
pub(super) struct ChatFacts {
    pub session: SessionId,
    pub home: bool,
    pub title: SharedString,
    pub working: bool,
    pub needs_you: bool,
    pub unread: bool,
    pub active: bool,
    /// True when the bot session is parked `AtRest` (`pid == 0`, ready to wake on first message).
    #[cfg(all(test, unix))]
    pub at_rest: bool,
    /// Queued target agent display label when an in-place switch is staged mid-turn.
    #[cfg(all(test, unix))]
    pub staged_agent: Option<String>,
    /// When it last moved, ms.
    pub at_ms: u64,
    pub status: Option<String>,
    pub stop: Option<UsageStop>,
    pub workers: Vec<WorkerFacts>,
}

/// A worker one of its chats started (a krill orchestration dispatch).
#[derive(Debug, Clone)]
pub(super) struct WorkerFacts {
    #[cfg(all(test, unix))]
    pub key: String,
    pub session: Option<SessionId>,
    pub title: String,
    #[cfg(all(test, unix))]
    pub repo: Option<String>,
    pub state: AgentState,
    /// Still running (or waiting): not finished.
    pub live: bool,
    pub active: bool,
    pub at_ms: u64,
}

impl WorkerFacts {
    pub fn waiting(&self) -> bool {
        self.live && matches!(self.state, AgentState::Waiting | AgentState::Blocked)
    }
}

/// Everything one bot row reads, gathered once per render.
#[derive(Clone)]
pub(super) struct BotFacts {
    pub chats: Vec<ChatFacts>,
    /// Running workers of chats no longer listed (Orca "from closed chat").
    pub stray: Vec<WorkerFacts>,
    pub unread: bool,
    pub status: RowStatus,
    pub line: Option<RowLine>,
    pub limit: Option<UsageStop>,
    pub needs_you: bool,
    pub attention_count: usize,
    pub activity_ms: u64,
    pub active: bool,
}

/// Memoized computation output for [`Shell::render_bots_section`].
pub(super) struct BotsSectionComputed {
    pub facts: Vec<BotFacts>,
    pub group_facts: Vec<super::group_rows::GroupFacts>,
    pub order: Vec<usize>,
    pub arranged: view::ArrangedSidebar,
}

fn ms_of_ns(ns: u64) -> u64 {
    ns / 1_000_000
}

fn meaningful_worker_title(session: Option<&krill_app_core::sidebar::Session>) -> Option<String> {
    let session = session?;
    let title = session.status.title.as_deref()?.trim();
    if title.is_empty() {
        return None;
    }
    let agent = session.status.agent.trim();
    if is_bare_agent_title(title) || (!agent.is_empty() && title.eq_ignore_ascii_case(agent)) {
        return None;
    }
    Some(title.to_owned())
}

/// Terminal titles that only name the agent or the shell, never what it is doing.
const BARE_AGENTS: &[&str] = &[
    "agy",
    "claude",
    "claude code",
    "codex",
    "opencode",
    "opencode2",
    "pi",
    "cursor",
    "gemini",
    "shell",
    "zsh",
    "bash",
];

pub(super) fn is_bare_agent_title(title: &str) -> bool {
    let title = title.trim();
    BARE_AGENTS.iter().any(|g| title.eq_ignore_ascii_case(g))
}

fn sort_and_dedup_workers(workers: &mut Vec<WorkerFacts>) {
    // Orca: a worker waiting on the owner leads, then running ones, then newest.
    workers.sort_by_key(|w| (!w.waiting(), !w.live, std::cmp::Reverse(w.at_ms)));
    let mut seen = std::collections::HashSet::new();
    workers.retain(|w| w.session.is_none_or(|sid| seen.insert(sid)));
}

impl Shell {
    pub(super) fn bot_facts(
        &self,
        bot: &SidebarBot,
        focused: Option<SessionId>,
        cx: &gpui::App,
    ) -> BotFacts {
        let host = &bot.host;
        let sidebar = self.sidebar.read(cx);
        let hide_sleeping = self.bot_view(cx).hide_sleeping_workers;
        let orch = self.orch_snapshot_for(host);
        let worker_of = |d: &krill_proto::orchestration::Dispatch| -> WorkerFacts {
            let session = d
                .session_id
                .map(SessionId)
                .and_then(|id| sidebar.session_on(host, id));
            let path = session
                .and_then(|s| s.worktree.as_deref().or(s.cwd.as_deref()))
                .map_or_else(
                    || std::path::PathBuf::from(&d.cwd),
                    std::path::Path::to_path_buf,
                );
            let repo_path = sidebar.repo_for_worktree_on(host, &path);
            let path_name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|n| !n.is_empty());
            let meaningful_title = meaningful_worker_title(session);
            let worker_name = (!d.worker_name.trim().is_empty()).then(|| d.worker_name.clone());
            let in_repo_root = repo_path
                .as_deref()
                .is_some_and(|repo| krill_proto::path::equivalent(repo, &path));
            let title = if in_repo_root {
                meaningful_title
                    .or(worker_name)
                    .or(path_name)
                    .unwrap_or_else(|| d.worker_name.clone())
            } else {
                path_name
                    .or(meaningful_title)
                    .or(worker_name)
                    .unwrap_or_else(|| d.worker_name.clone())
            };
            #[cfg(all(test, unix))]
            let repo = repo_path
                .as_deref()
                .and_then(|r| r.file_name().map(|n| n.to_string_lossy().into_owned()));
            let live = session.is_some_and(|s| {
                !s.is_exited()
                    && (d.status == krill_proto::orchestration::DispatchStatus::Active
                        || matches!(
                            s.status.state,
                            AgentState::Working | AgentState::Waiting | AgentState::Blocked
                        ))
            });
            WorkerFacts {
                #[cfg(all(test, unix))]
                key: d.id.clone(),
                session: session.map(|s| s.id),
                title,
                #[cfg(all(test, unix))]
                repo,
                state: session.map_or(AgentState::Unknown, |s| s.status.state),
                live,
                active: session.is_some_and(|s| focused == Some(s.id)),
                at_ms: session
                    .map(|s| ms_of_ns(s.status.since_unix_ns))
                    .filter(|&at| at > 0)
                    .unwrap_or(d.ended_at_ms.unwrap_or(d.started_at_ms)),
            }
        };
        let workers_of = |coordinator: SessionId| -> Vec<WorkerFacts> {
            let Some(orch) = orch else {
                return Vec::new();
            };
            let mut out: Vec<WorkerFacts> = orch
                .runs
                .iter()
                .filter(|r| r.coordinator_session_id == Some(coordinator.0))
                .flat_map(|r| orch.dispatches.iter().filter(move |d| d.run_id == r.id))
                .map(worker_of)
                .filter(|w| !hide_sleeping || w.live || w.active)
                .collect();
            sort_and_dedup_workers(&mut out);
            out
        };
        let chats: Vec<ChatFacts> = bot
            .sessions
            .iter()
            .filter(|s| {
                !self
                    .bot_ui
                    .panel
                    .deleted_chats
                    .contains(&(host.clone(), s.session_id))
            })
            .map(|s| {
                let session = sidebar.session_on(host, s.session_id);
                let state = session.map(|x| x.status.state);
                let chat_key = (host.clone(), s.session_id);
                let live_chat_state = self.chat.bot_chat_states.get(&chat_key);
                // A-08 / v0.5.20: Prefer live structured `BotChatState` or daemon PTY state over
                // cached `s.working` so the sidebar spinner stays accurate for both engines.
                let working = if let Some(st) = live_chat_state {
                    st.working
                } else {
                    match state {
                        Some(AgentState::Working) => true,
                        Some(
                            AgentState::Done
                            | AgentState::Waiting
                            | AgentState::Blocked
                            | AgentState::Exited,
                        ) => false,
                        _ => s.working,
                    }
                };
                let needs_you = live_chat_state.is_some_and(|st| st.pending_prompt.is_some())
                    || matches!(state, Some(AgentState::Waiting | AgentState::Blocked));
                let home = super::is_bot_home_session_record(bot, s.session_id);
                #[cfg(all(test, unix))]
                let at_rest = krill_bots_ui::bots::is_at_rest_bot_session(s, live_chat_state);
                #[cfg(all(test, unix))]
                let staged_agent = krill_bots_ui::bots::sidebar_view::staged_switch_agent_label(
                    live_chat_state
                        .and_then(|st| st.staged_switch.as_ref().map(|sw| sw.agent_id.as_str()))
                        .or(s.staged_agent_id.as_deref()),
                );
                ChatFacts {
                    session: s.session_id,
                    home,
                    title: crate::shell::bot_panel::chat_title(bot, s),
                    working,
                    needs_you,
                    unread: sidebar.is_unread_on(host, s.session_id),
                    active: focused == Some(s.session_id),
                    #[cfg(all(test, unix))]
                    at_rest,
                    #[cfg(all(test, unix))]
                    staged_agent,
                    at_ms: session
                        .map(|x| ms_of_ns(x.status.since_unix_ns))
                        .filter(|&at| at > 0)
                        .unwrap_or(s.created_at_ms)
                        .max(s.last_activity_at_ms),
                    status: s
                        .last_message
                        .as_deref()
                        .map(view::strip_inline_markdown)
                        .filter(|t| !t.is_empty())
                        .or_else(|| session.and_then(|x| status_text(x, &bot.name))),
                    stop: self.chat_usage_stop(&(host.clone(), s.session_id), cx).map(
                        |(auto, time)| UsageStop {
                            place: None,
                            auto,
                            time,
                        },
                    ),
                    workers: workers_of(s.session_id),
                }
            })
            .collect();
        // Workers of this bot's closed chats that still run.
        let listed: std::collections::HashSet<u64> = chats.iter().map(|c| c.session.0).collect();
        let mut stray: Vec<WorkerFacts> = orch.map_or_else(Vec::new, |orch| {
            orch.runs
                .iter()
                .filter_map(|r| r.coordinator_session_id.map(|sid| (r, sid)))
                .filter(|(_, sid)| !listed.contains(sid))
                .filter(|(_, sid)| {
                    sidebar
                        .bot_session_meta_on(host, SessionId(*sid))
                        .is_some_and(|m| m.bot_id == bot.id)
                })
                .flat_map(|(r, _)| orch.dispatches.iter().filter(move |d| d.run_id == r.id))
                .map(worker_of)
                .filter(|w| w.live || w.active)
                .collect()
        });
        sort_and_dedup_workers(&mut stray);
        let workers = chats.iter().flat_map(|c| &c.workers).chain(&stray);
        let waiting_chat_sessions: std::collections::HashSet<SessionId> = chats
            .iter()
            .filter(|c| c.needs_you)
            .map(|c| c.session)
            .collect();
        let waiting_chats = waiting_chat_sessions.len();
        let mut seen_waiting_workers = std::collections::HashSet::new();
        let waiting_workers = workers
            .clone()
            .filter(|w| w.waiting())
            .filter(|w| match w.session {
                Some(sid) => {
                    !waiting_chat_sessions.contains(&sid) && seen_waiting_workers.insert(sid)
                }
                None => true,
            })
            .count();
        let working_workers = workers
            .clone()
            .filter(|w| w.live && !w.waiting() && w.state == AgentState::Working)
            .count();
        let attention_count = bot
            .attention
            .saturating_add(waiting_workers)
            .saturating_add(waiting_chats);
        let line_chats: Vec<LineChat> = chats
            .iter()
            .map(|c| LineChat {
                place: (!c.home).then(|| c.title.to_string()),
                working: c.working,
                needs_you: c.needs_you,
                status: c.status.clone(),
                updated_at: c.at_ms,
            })
            .collect();
        let line = view::select_line(
            bot.paused,
            &line_chats,
            bot.attention.saturating_add(waiting_workers),
            working_workers,
        );
        let busy =
            chats.iter().any(|c| c.working || c.needs_you) || waiting_workers + working_workers > 0;
        let live_line = matches!(
            line,
            Some(
                RowLine::Paused
                    | RowLine::Replying(_)
                    | RowLine::NeedYouElsewhere(_)
                    | RowLine::WorkingElsewhere(_)
            )
        );
        let limit = (!busy && !live_line)
            .then(|| {
                chats.iter().find_map(|c| {
                    c.stop.clone().map(|mut s| {
                        s.place = Some(c.title.to_string());
                        s
                    })
                })
            })
            .flatten();
        let status = if chats.iter().any(|c| c.needs_you) {
            RowStatus::Permission
        } else if chats.iter().any(|c| c.working) {
            RowStatus::Working
        } else if bot.paused {
            RowStatus::Inactive
        } else if waiting_workers > 0 || bot.attention > 0 {
            RowStatus::Permission
        } else {
            RowStatus::Active
        };
        let activity_ms = chats
            .iter()
            .map(|c| c.at_ms)
            .chain(workers.clone().map(|w| w.at_ms))
            .chain(std::iter::once(bot.updated_at_ms))
            .max()
            .unwrap_or(0);
        BotFacts {
            unread: chats.iter().any(|c| c.unread),
            active: chats.iter().any(|c| c.active),
            needs_you: attention_count > 0,
            attention_count,
            status,
            line,
            limit,
            activity_ms,
            chats,
            stray,
        }
    }

    /// Total needs-you count across all sidebar bots (including live waiting workers and chats),
    /// memoized via `compute_bots_section_cached`. Never adds group counts on top of bot counts so
    /// group-bound waiting sessions are never double-counted.
    pub(in crate::shell) fn sidebar_bots_attention_total(&self, cx: &gpui::App) -> usize {
        if self.sidebar_bots.is_empty() {
            return self.bots_attention_count;
        }
        let focused = self.focused_session();
        let view_opts = self.bot_view(cx);
        let computed = self.compute_bots_section_cached(focused.as_ref(), &view_opts, cx);
        let total = computed
            .facts
            .iter()
            .fold(0usize, |acc, f| acc.saturating_add(f.attention_count));
        total.max(self.bots_attention_count)
    }

    fn bots_section_fingerprint(
        &self,
        focused: Option<&(krill_app_core::hosts::HostId, SessionId)>,
        view_opts: &view::BotSidebarView,
        cx: &gpui::App,
    ) -> u64 {
        use std::hash::{Hash as _, Hasher as _};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        std::mem::discriminant(&self.language).hash(&mut h);
        focused.hash(&mut h);
        self.focused_bot_group()
            .map(|g| (&g.host, &g.group.id))
            .hash(&mut h);
        self.bot_ui.query.hash(&mut h);
        std::mem::discriminant(&view_opts.sort).hash(&mut h);
        view_opts.hide_paused.hash(&mut h);
        view_opts.hide_sleeping_workers.hash(&mut h);
        view_opts.selected_bots.hash(&mut h);
        view_opts.collapsed_folders.hash(&mut h);
        self.bot_ui.panel.deleted_chats.len().hash(&mut h);
        for deleted in &self.bot_ui.panel.deleted_chats {
            deleted.hash(&mut h);
        }
        std::sync::Arc::as_ptr(&self.orch_snapshot).hash(&mut h);
        self.remote_orch_snapshots.len().hash(&mut h);
        for (host, snap) in &self.remote_orch_snapshots {
            host.hash(&mut h);
            std::sync::Arc::as_ptr(snap).hash(&mut h);
        }
        self.bot_ui.up_next_unseen.len().hash(&mut h);
        for (k, v) in &self.bot_ui.up_next_unseen {
            k.hash(&mut h);
            v.hash(&mut h);
        }
        self.bot_ui.group_chat.last_seen_ms.len().hash(&mut h);
        for (k, v) in &self.bot_ui.group_chat.last_seen_ms {
            k.hash(&mut h);
            v.hash(&mut h);
        }
        let sidebar = self.sidebar.read(cx);
        let mut distinct_orch_hosts: Vec<&krill_app_core::hosts::HostId> = Vec::new();
        self.sidebar_bots.len().hash(&mut h);
        for b in &self.sidebar_bots {
            if !distinct_orch_hosts.contains(&&b.host) {
                distinct_orch_hosts.push(&b.host);
            }
            b.host.hash(&mut h);
            b.id.hash(&mut h);
            b.name.hash(&mut h);
            b.paused.hash(&mut h);
            b.attention.hash(&mut h);
            b.working().hash(&mut h);
            b.sessions.len().hash(&mut h);
            for s in &b.sessions {
                s.session_id.hash(&mut h);
                s.live.hash(&mut h);
                s.working.hash(&mut h);
                s.label.hash(&mut h);
                s.last_activity_at_ms.hash(&mut h);
                s.last_error.hash(&mut h);
                s.last_message.hash(&mut h);
                s.staged_agent_id.hash(&mut h);
                std::mem::discriminant(&s.lifecycle).hash(&mut h);
                if !self.chat.bot_chat_states.is_empty()
                    && let Some(st) = self
                        .chat
                        .bot_chat_states
                        .get(&(b.host.clone(), s.session_id))
                {
                    st.working.hash(&mut h);
                    st.pending_prompt.is_some().hash(&mut h);
                }
                sidebar.is_unread_on(&b.host, s.session_id).hash(&mut h);
                if let Some(sb_sess) = sidebar.session_on(&b.host, s.session_id) {
                    std::mem::discriminant(&sb_sess.status.state).hash(&mut h);
                    sb_sess.status.title.hash(&mut h);
                    sb_sess.status.agent.hash(&mut h);
                    sb_sess.status.since_unix_ns.hash(&mut h);
                    sb_sess.is_exited().hash(&mut h);
                }
            }
        }
        // Hash orchestration dispatches ONCE per distinct host (and once per unique session_id)
        // instead of O(N_bots × N_dispatches) inside the per-bot loop.
        for host in distinct_orch_hosts {
            if let Some(orch) = self.orch_snapshot_for(host) {
                host.hash(&mut h);
                orch.dispatches.len().hash(&mut h);
                let mut seen_sids = std::collections::HashSet::new();
                for d in &orch.dispatches {
                    if let Some(sid) = d.session_id.map(SessionId)
                        && seen_sids.insert(sid)
                    {
                        sid.hash(&mut h);
                        sidebar.is_unread_on(host, sid).hash(&mut h);
                        if let Some(ws) = sidebar.session_on(host, sid) {
                            std::mem::discriminant(&ws.status.state).hash(&mut h);
                            ws.status.title.hash(&mut h);
                            ws.is_exited().hash(&mut h);
                        }
                    }
                }
            }
        }
        self.sidebar_groups.len().hash(&mut h);
        for g in &self.sidebar_groups {
            g.host.hash(&mut h);
            g.group.id.hash(&mut h);
            g.group.name.hash(&mut h);
            g.group.bot_ids.hash(&mut h);
            g.summary.active_turns.len().hash(&mut h);
            for t in &g.summary.active_turns {
                t.bot_id.hash(&mut h);
                t.session_id.hash(&mut h);
            }
            if let Some(m) = &g.summary.latest_message {
                m.message_id.hash(&mut h);
                m.created_at_ms.hash(&mut h);
                m.in_progress.hash(&mut h);
                m.body.len().hash(&mut h);
            }
        }
        self.sidebar_folders.len().hash(&mut h);
        for sf in &self.sidebar_folders {
            sf.host.hash(&mut h);
            sf.folder.id.hash(&mut h);
            sf.folder.name.hash(&mut h);
            sf.folder.bot_ids.hash(&mut h);
            sf.folder.group_ids.hash(&mut h);
        }
        h.finish()
    }

    pub(super) fn compute_bots_section_cached(
        &self,
        focused: Option<&(krill_app_core::hosts::HostId, SessionId)>,
        view_opts: &view::BotSidebarView,
        cx: &gpui::App,
    ) -> std::sync::Arc<BotsSectionComputed> {
        let sig = self.bots_section_fingerprint(focused, view_opts, cx);
        if let Some((cached_sig, cached)) = self.bot_ui.section_cache.borrow().as_ref()
            && *cached_sig == sig
        {
            return std::sync::Arc::clone(cached);
        }
        #[cfg(test)]
        self.bot_ui.section_cache_computations.set(
            self.bot_ui
                .section_cache_computations
                .get()
                .saturating_add(1),
        );

        let facts: Vec<BotFacts> = self
            .sidebar_bots
            .iter()
            .map(|b| {
                let bot_focused = focused.and_then(|(h, s)| (*h == b.host).then_some(*s));
                self.bot_facts(b, bot_focused, cx)
            })
            .collect();
        let group_facts: Vec<super::group_rows::GroupFacts> = self
            .sidebar_groups
            .iter()
            .map(|g| self.bot_group_facts(g, cx))
            .collect();
        let arrange_bots: Vec<view::ArrangeFacts<'_>> = self
            .sidebar_bots
            .iter()
            .zip(&facts)
            .map(|(b, f)| view::ArrangeFacts {
                name: &b.name,
                paused: b.paused,
                needs_you: f.needs_you,
                activity_at: f.activity_ms,
                excluded: !view_opts.contains_bot(b.host.as_key(), b.id.as_str()),
            })
            .collect();
        let arrange_groups: Vec<view::ArrangeFacts<'_>> = self
            .sidebar_groups
            .iter()
            .zip(&group_facts)
            .map(|(g, f)| view::ArrangeFacts {
                name: &g.group.name,
                paused: f.all_paused,
                needs_you: f.status == RowStatus::Permission,
                activity_at: f.activity_ms,
                excluded: view_opts.has_bot_filter()
                    && !g
                        .group
                        .bot_ids
                        .iter()
                        .any(|bid| view_opts.is_bot_selected(g.host.as_key(), bid.as_str())),
            })
            .collect();
        let order = view::arrange(&arrange_bots, view_opts);
        let folder_bot_items: Vec<view::FolderArrangeItem<'_>> = self
            .sidebar_bots
            .iter()
            .zip(&facts)
            .zip(&arrange_bots)
            .map(|((b, f), &af)| view::FolderArrangeItem {
                facts: af,
                attention: f.attention_count,
                working: b.working(),
                unread: f.unread,
            })
            .collect();
        // Avoid double-counting a group's waiting session in a folder badge when its owning bot
        // is already visible inside the same folder.
        let mut visible_folder_bots: std::collections::HashMap<
            (&krill_app_core::hosts::HostId, &str),
            std::collections::HashSet<&BotId>,
        > = std::collections::HashMap::new();
        for sf in &self.sidebar_folders {
            let folder_key = (&sf.host, sf.folder.id.as_str());
            let mut bots_in_folder = std::collections::HashSet::new();
            for bid in &sf.folder.bot_ids {
                if let Some((b_idx, b)) = self
                    .sidebar_bots
                    .iter()
                    .enumerate()
                    .find(|(_, b)| b.host == sf.host && &b.id == bid)
                {
                    let af = arrange_bots[b_idx];
                    if !(af.excluded || view_opts.hide_paused && af.paused) {
                        bots_in_folder.insert(&b.id);
                    }
                }
            }
            visible_folder_bots.insert(folder_key, bots_in_folder);
        }
        let folder_group_items: Vec<view::FolderArrangeItem<'_>> = self
            .sidebar_groups
            .iter()
            .zip(&group_facts)
            .zip(&arrange_groups)
            .map(|((g, f), &af)| view::FolderArrangeItem {
                facts: af,
                attention: f.attention_count,
                working: usize::from(f.status == RowStatus::Working),
                unread: f.status == RowStatus::Permission
                    || (!f.active && self.group_is_unread(&g.host, &g.group.id, &g.summary)),
            })
            .collect();
        let bot_index: std::collections::HashMap<(&krill_app_core::hosts::HostId, &BotId), usize> =
            self.sidebar_bots
                .iter()
                .enumerate()
                .map(|(idx, b)| ((&b.host, &b.id), idx))
                .collect();
        let group_index: std::collections::HashMap<(&krill_app_core::hosts::HostId, &str), usize> =
            self.sidebar_groups
                .iter()
                .enumerate()
                .map(|(idx, g)| ((&g.host, g.group.id.as_str()), idx))
                .collect();
        let folder_keys: Vec<String> = self
            .sidebar_folders
            .iter()
            .map(|sf| view::BotSidebarView::folder_key(sf.host.as_key(), &sf.folder.id))
            .collect();
        let arrange_folders: Vec<view::ArrangeFolder<'_>> = self
            .sidebar_folders
            .iter()
            .zip(&folder_keys)
            .map(|(sf, key)| view::ArrangeFolder {
                key,
                bot_indices: sf
                    .folder
                    .bot_ids
                    .iter()
                    .filter_map(|bid| bot_index.get(&(&sf.host, bid)).copied())
                    .collect(),
                group_indices: sf
                    .folder
                    .group_ids
                    .iter()
                    .filter_map(|gid| group_index.get(&(&sf.host, gid.as_str())).copied())
                    .collect(),
            })
            .collect();
        let mut arranged = view::arrange_with_folders_for_query(
            &folder_bot_items,
            &folder_group_items,
            &arrange_folders,
            view_opts,
            &self.bot_ui.query,
        );
        // Subtract group waiting sessions whose owning bot is already visible in the same folder
        // so the folder badge never double-counts them while preserving Smart sort order.
        for af in &mut arranged.folders {
            let sf = &self.sidebar_folders[af.index];
            let Some(bots_in_folder) = visible_folder_bots.get(&(&sf.host, sf.folder.id.as_str()))
            else {
                continue;
            };
            let overlap: usize = af
                .entries
                .iter()
                .filter_map(|e| match *e {
                    view::SidebarEntry::Group(g_idx) => Some(&group_facts[g_idx]),
                    view::SidebarEntry::Bot(_) => None,
                })
                .flat_map(|gf| &gf.attention_sessions)
                .filter(|(bid, _)| bots_in_folder.contains(bid))
                .count();
            af.attention_count = af.attention_count.saturating_sub(overlap);
        }
        let computed = std::sync::Arc::new(BotsSectionComputed {
            facts,
            group_facts,
            order,
            arranged,
        });
        *self.bot_ui.section_cache.borrow_mut() = Some((sig, std::sync::Arc::clone(&computed)));
        computed
    }

    /// Fast structural layout signature for `BotsSectionView`'s height cache.
    /// Changes whenever the intrinsic height of `bots-section` may change (viewport/sidebar size,
    /// collapsed/scope state, bot/group/folder counts, folds, search/rename inputs, or view filters).
    pub(in crate::shell) fn bots_section_layout_sig(
        &self,
        sidebar_width: f32,
        viewport_height: gpui::Pixels,
        cx: &gpui::App,
    ) -> u64 {
        use std::hash::{Hash as _, Hasher as _};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        sidebar_width.to_bits().hash(&mut h);
        f32::from(viewport_height).to_bits().hash(&mut h);
        std::mem::discriminant(&self.language).hash(&mut h);
        std::mem::discriminant(&self.sidebar_scope).hash(&mut h);
        self.bot_ui.collapsed.hash(&mut h);
        self.bot_ui.loaded.hash(&mut h);
        self.bot_ui.search.is_some().hash(&mut h);
        self.bot_ui.query.hash(&mut h);
        self.bot_ui.preview_offset.hash(&mut h);
        self.bot_ui.folded_bots.len().hash(&mut h);
        for fb in &self.bot_ui.folded_bots {
            fb.hash(&mut h);
        }
        self.bot_ui.folded_chats.len().hash(&mut h);
        for fc in &self.bot_ui.folded_chats {
            fc.hash(&mut h);
        }
        self.bot_ui.chat_steps.len().hash(&mut h);
        for (k, v) in &self.bot_ui.chat_steps {
            k.hash(&mut h);
            v.hash(&mut h);
        }
        self.bot_ui.renaming.is_some().hash(&mut h);
        self.bot_ui.renaming_group.is_some().hash(&mut h);
        self.bot_ui.renaming_folder.is_some().hash(&mut h);
        self.bot_ui.renaming_chat.is_some().hash(&mut h);
        self.bot_ui.panel.deleted_chats.len().hash(&mut h);
        let view_opts = self.bot_view(cx);
        view_opts.hide_paused.hash(&mut h);
        view_opts.hide_sleeping_workers.hash(&mut h);
        view_opts.selected_bots.hash(&mut h);
        view_opts.collapsed_folders.hash(&mut h);
        self.sidebar_bots.len().hash(&mut h);
        for b in &self.sidebar_bots {
            b.host.hash(&mut h);
            b.id.hash(&mut h);
            b.paused.hash(&mut h);
            b.sessions.len().hash(&mut h);
        }
        self.sidebar_groups.len().hash(&mut h);
        for g in &self.sidebar_groups {
            g.host.hash(&mut h);
            g.group.id.hash(&mut h);
        }
        self.sidebar_folders.len().hash(&mut h);
        for sf in &self.sidebar_folders {
            sf.host.hash(&mut h);
            sf.folder.id.hash(&mut h);
            sf.folder.bot_ids.len().hash(&mut h);
            sf.folder.group_ids.len().hash(&mut h);
        }
        std::sync::Arc::as_ptr(&self.orch_snapshot).hash(&mut h);
        self.remote_orch_snapshots.len().hash(&mut h);
        h.finish()
    }

    /// Renders `bots-section` either filling an already-sized cached sibling view (`fill_container`)
    /// or measuring its natural `max_h(40%)` height on an uncached layout pass.
    pub(in crate::shell) fn render_bots_section_with_probe(
        &self,
        fill_container: bool,
        height_probe: Option<crate::shell::chrome_views::BotsSectionHeightProbe>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = ui::palette(cx);
        self.bot_ui.spinners.clear();
        let expand_full =
            self.sidebar_scope == crate::shell::SidebarScope::Tools && !self.bot_ui.collapsed;
        let mut section = div()
            .id("bots-section")
            .debug_selector(|| "bots-section".into())
            .role(gpui::Role::Group)
            .aria_label(krill_app_core::i18n::catalog::sidebar::NAV_BOTS.get())
            .relative()
            // Orca caps the section at 40% of the sidebar when Projects are also shown;
            // in Tools-only scope, let the bot list fill the available sidebar height.
            // F-01 / F-04: Enforce `.overflow_hidden()` on `bots-section` so scrolled/clipped bot
            // rows never bleed visually or hijack pointer/AX hits over the `프로젝트` section below.
            .when(fill_container, gpui::Styled::size_full)
            .when(!fill_container && expand_full, gpui::Styled::flex_1)
            .when(!fill_container && !expand_full, |d| {
                d.flex_none().max_h(gpui::relative(0.4))
            })
            .overflow_hidden()
            // Orca SidebarBotsSplit: `border-b pb-2` with `worktree-sidebar-divider` tone.
            .border_b_1()
            .border_color(worktree_sidebar_divider(p))
            .pb_2()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .when_some(height_probe, |d, (cell, sig)| {
                d.child(
                    gpui::canvas(
                        move |bounds, _, _| {
                            if bounds.size.height > px(0.) {
                                cell.set(Some((sig, bounds.size.height)));
                            }
                        },
                        |_, (), _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                )
            })
            .child(self.render_bots_header(p, cx));
        if self.bot_ui.collapsed {
            return section.into_any_element();
        }
        if self.sidebar_bots.is_empty()
            && self.sidebar_groups.is_empty()
            && self.sidebar_folders.is_empty()
        {
            // Until the list arrives, show nothing rather than an invitation to make a first bot.
            if self.bot_ui.loaded {
                section = section.child(Self::render_bots_empty(p, cx));
            }
            return section.into_any_element();
        }
        let focused = self.focused_session();
        let view_opts = self.bot_view(cx);
        let computed = self.compute_bots_section_cached(focused.as_ref(), &view_opts, cx);
        let facts = &computed.facts;
        let group_facts = &computed.group_facts;
        let order = &computed.order;
        let arranged = &computed.arranged;
        if let Some(search) = self.render_bot_search(order, facts, p, cx) {
            let searching = !self.bot_ui.query.trim().is_empty();
            section = section.child(search);
            if searching {
                return section.into_any_element();
            }
        }
        let mut list = div()
            .id("bots-section-list")
            .debug_selector(|| "bots-section-list".into())
            .role(gpui::Role::List)
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .overflow_y_scroll()
            // Orca: `pb-1 pl-1`; rows carry their own `ml-1 pr-1.5`.
            .pb_1()
            .pl_1()
            .pr_1()
            .flex()
            .flex_col()
            .gap_0p5();
        let all_empty = arranged.folders.is_empty() && arranged.unfoldered.is_empty();
        if all_empty {
            if view_opts.has_bot_filter() {
                list = list.child(
                    div()
                        .id("bots-filter-empty")
                        .debug_selector(|| "bots-filter-empty".into())
                        .flex_shrink_0()
                        .px_4()
                        .py_1()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_x_1()
                        .text_size(ui::TEXT_SM)
                        .text_color(p.muted_foreground)
                        .child(text::SBO_FILTER_EMPTY.get())
                        .child("·")
                        .child(
                            div()
                                .id("bots-filter-reset")
                                .debug_selector(|| "bots-filter-reset".into())
                                .cursor_pointer()
                                .text_color(p.primary)
                                .hover(gpui::Styled::underline)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.clear_bot_filter(cx);
                                }))
                                .child(text::SBO_SHOW_ALL_BOTS.get()),
                        ),
                );
            } else {
                list = list.child(
                    div()
                        .id("bots-all-hidden")
                        .debug_selector(|| "bots-all-hidden".into())
                        .flex_shrink_0()
                        .px_4()
                        .text_size(ui::TEXT_SM)
                        .text_color(p.muted_foreground)
                        .child(text::SBO_ALL_HIDDEN.get()),
                );
            }
        }
        for af in &arranged.folders {
            let sf = &self.sidebar_folders[af.index];
            let mut folder_block = div()
                .w_full()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(self.render_folder_row(sf, af, p, cx));
            if !af.collapsed {
                let mut members = div()
                    .w_full()
                    .flex_shrink_0()
                    .pl_2()
                    .flex()
                    .flex_col()
                    .gap_0p5();
                if af.entries.is_empty() {
                    members = members.child(
                        div()
                            .flex_shrink_0()
                            .px_2()
                            .py_0p5()
                            .text_size(ui::TEXT_2XS)
                            .text_color(p.muted_foreground)
                            .child(text::SB_FOLDER_EMPTY.get()),
                    );
                } else {
                    for entry in &af.entries {
                        match *entry {
                            view::SidebarEntry::Bot(i) => {
                                members = members.child(self.render_bot_entry(
                                    &self.sidebar_bots[i],
                                    &facts[i],
                                    p,
                                    cx,
                                ));
                            }
                            view::SidebarEntry::Group(i) => {
                                members = members.child(self.render_group_row(
                                    &self.sidebar_groups[i],
                                    &group_facts[i],
                                    p,
                                    cx,
                                ));
                            }
                        }
                    }
                }
                folder_block = folder_block.child(members);
            }
            list = list.child(folder_block);
        }
        for entry in &arranged.unfoldered {
            match *entry {
                view::SidebarEntry::Bot(i) => {
                    list =
                        list.child(self.render_bot_entry(&self.sidebar_bots[i], &facts[i], p, cx));
                }
                view::SidebarEntry::Group(i) => {
                    list = list.child(self.render_group_row(
                        &self.sidebar_groups[i],
                        &group_facts[i],
                        p,
                        cx,
                    ));
                }
            }
        }
        section.child(list).into_any_element()
    }

    /// Spinners for working bot chats (drawn above the section so it isn't re-laid out per tick).
    pub(in crate::shell) fn bots_spinner_overlay(&self) -> impl IntoElement {
        ui::status::spinner_overlay(&self.bot_ui.spinners)
    }

    /// Single-row bot entry: avatar, name, host pill, status/activity line, needs-you badge,
    /// and trailing working spinner — no expandable sub-chat tree.
    fn render_bot_entry(
        &self,
        bot: &SidebarBot,
        facts: &BotFacts,
        p: &'static ui::Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.render_bot_row(bot, facts, p, cx).into_any_element()
    }

    fn render_bot_row(
        &self,
        bot: &SidebarBot,
        facts: &BotFacts,
        p: &'static ui::Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let row_sel = format!("bot-row-{}", bot.id.as_str());
        let row_id = if bot.host.is_local() {
            row_sel.clone()
        } else {
            format!("bot-row-{}-{}", bot.host.as_key(), bot.id.as_str())
        };
        let group = SharedString::from(if bot.host.is_local() {
            format!("bot-row-group-{}", bot.id.as_str())
        } else {
            format!("bot-row-group-{}-{}", bot.host.as_key(), bot.id.as_str())
        });
        let open_host = bot.host.clone();
        let open_id = bot.id.clone();
        let renaming = self
            .bot_ui
            .renaming
            .as_ref()
            .filter(|(host, id, _, _)| *host == bot.host && *id == bot.id)
            .map(|(_, _, input, _)| input.clone());
        let now = now_secs();
        let age = match &facts.line {
            Some(RowLine::Activity { at: Some(at), .. }) => {
                Some(ui::format_short_time_ago_secs_localized(at / 1000, now))
            }
            _ => None,
        };
        let stop_tip = facts.limit.as_ref().map(|l| l.tip(&bot.agent_id));

        let is_renaming = renaming.is_some();
        let remote_host_badge = (!is_renaming && !bot.host.is_local()).then(|| {
            let host_sel = format!("bot-row-host-{}", bot.id.as_str());
            let host_elem_id = format!("bot-row-host-{}-{}", bot.host.as_key(), bot.id.as_str());
            let label = self.host_display_label(&bot.host, cx);
            render_remote_host_badge(host_elem_id, host_sel, label, p)
        });
        // Orca BotSidebarRow title: `text-[13px] leading-5`; unread is semibold, read is 80%.
        let name: AnyElement = match renaming {
            Some(input) => {
                let esc_input = input.clone();
                let rename_sel = format!("bot-row-rename-{}", bot.id.as_str());
                div()
                    .id(SharedString::from(rename_sel.clone()))
                    .debug_selector(move || rename_sel.clone())
                    .flex_1()
                    .min_w_0()
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .capture_key_down(cx.listener(
                        move |this, e: &gpui::KeyDownEvent, window, cx| {
                            if e.keystroke.key == "escape" && !e.keystroke.modifiers.modified() {
                                let composing = esc_input.update(cx, |s, cx| {
                                    gpui::EntityInputHandler::marked_text_range(s, window, cx)
                                        .is_some()
                                });
                                if !composing {
                                    cx.stop_propagation();
                                    window.prevent_default();
                                    this.bot_ui.renaming = None;
                                    this.focus.focus(window, cx);
                                    cx.notify();
                                }
                            }
                        },
                    ))
                    .child(Input::new(&input).xsmall().appearance(false))
                    .into_any_element()
            }
            None => div()
                .min_w(if facts.attention_count > 0 {
                    px(0.)
                } else {
                    px(bot_name_min_width(&bot.name))
                })
                .flex_shrink_1()
                .truncate()
                .text_size(ui::TEXT_MD)
                .line_height(px(20.))
                .when(facts.unread, |d| {
                    d.font_weight(FontWeight::SEMIBOLD).text_color(p.foreground)
                })
                .when(!facts.unread, |d| d.text_color(p.foreground.opacity(0.8)))
                .child(bot.name.clone())
                .into_any_element(),
        };
        let line = self.render_bot_line(bot, facts, p, cx);
        // Single-row bot entries show the live spinner at the trailing edge while responding.
        let bot_working = !bot.paused && facts.status == RowStatus::Working;
        let trailing: Option<AnyElement> = bot_working.then(|| {
            self.render_row_working_mark(&bot.host, bot.id.as_str(), cx)
                .into_any_element()
        });
        let attention_badge = (facts.attention_count > 0).then(|| {
            let sel = format!("bot-row-attention-{}", bot.id.as_str());
            let elem_id = if bot.host.is_local() {
                sel.clone()
            } else {
                format!(
                    "bot-row-attention-{}-{}",
                    bot.host.as_key(),
                    bot.id.as_str()
                )
            };
            render_attention_badge(elem_id, sel, facts.attention_count, false, p)
        });
        let hover = self.bot_hover_card(bot, facts, cx.weak_entity(), cx);
        let badge_bg = if facts.active {
            p.worktree_sidebar_active()
        } else {
            p.worktree_sidebar
        };

        div()
            .id(SharedString::from(row_id))
            .debug_selector(move || row_sel.clone())
            .group(group.clone())
            .role(gpui::Role::Button)
            .tab_index(0)
            .focus_visible(|d| d.border_color(p.ring))
            .aria_label(bot.name.clone())
            // Orca workspace card surface: `ml-1 pr-1.5 rounded-lg (8px) border`, `pt/pb/pl-1.25`.
            .flex_shrink_0()
            .ml_1()
            .pl(px(5.))
            .pr_1p5()
            .py(px(5.))
            .rounded(ui::RADIUS_MD)
            .border_1()
            .overflow_hidden()
            .flex()
            .items_center()
            .cursor_pointer()
            .when(bot.paused, |d| d.opacity(0.6))
            .when(facts.active, |d| {
                d.bg(p.worktree_sidebar_active())
                    .border_color(p.worktree_sidebar_active_border())
            })
            .when(!facts.active, |d| {
                d.border_color(ui::TRANSPARENT)
                    .hover(|d| d.bg(p.worktree_sidebar_accent))
            })
            .on_click(cx.listener(move |this, e: &gpui::ClickEvent, window, cx| {
                if this
                    .bot_ui
                    .renaming
                    .as_ref()
                    .is_some_and(|(h, id, _, _)| *h == open_host && *id == open_id)
                {
                    return;
                }
                // A double click's second click renames, as Orca's.
                if e.click_count() > 1 {
                    this.start_bot_rename_on(&open_host, &open_id, window, cx);
                } else {
                    this.open_bot_home_on(&open_host, open_id.clone(), None, cx);
                }
            }))
            .child(
                div()
                    .relative()
                    .mr_2()
                    .flex_none()
                    .child(self.bot_avatar(bot, AVATAR, ui::RADIUS_SM, p))
                    .children(avatar_badge(
                        &format!("row-{}-{}", bot.host.as_key(), bot.id.as_str()),
                        facts.status,
                        stop_tip,
                        badge_bg,
                        p,
                        cx,
                    )),
            )
            .child(
                div()
                    .id(SharedString::from(if bot.host.is_local() {
                        format!("bot-row-body-{}", bot.id.as_str())
                    } else {
                        format!("bot-row-body-{}-{}", bot.host.as_key(), bot.id.as_str())
                    }))
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .gap_1()
                    .self_stretch()
                    .hoverable_tooltip(hover)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .justify_center()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .min_w_0()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .child(name),
                                    )
                                    .children(attention_badge)
                                    .when_some(age, |d, age| {
                                        let age_sel = format!("bot-row-age-{}", bot.id.as_str());
                                        d.child(
                                            div()
                                                .debug_selector(move || age_sel.clone())
                                                .flex_none()
                                                .text_size(ui::TEXT_3XS)
                                                .line_height(gpui::relative(1.))
                                                .text_color(p.muted_foreground)
                                                .child(age),
                                        )
                                    }),
                            )
                            // F-03: Give the remote host pill its own compact meta line so neither
                            // the bot name nor the remote host name is crushed to 4 characters.
                            .when_some(remote_host_badge, |d, badge| {
                                d.child(
                                    div()
                                        .flex_shrink_0()
                                        .min_w_0()
                                        .mt(px(1.))
                                        .flex()
                                        .items_center()
                                        .child(badge),
                                )
                            })
                            .children(line),
                    )
                    .children(trailing),
            )
            .context_menu(self.bot_row_menu(bot, facts, cx.weak_entity()))
    }

    /// Orca `BotRowLineView` + `BotUpNextCount`: place in foreground + words (or purpose
    /// fallback), and trailing unseen suggestions badge. Remote host identity lives on the title
    /// row badge (`bot-row-host-*`) so activity text always keeps full line width.
    fn render_bot_line(
        &self,
        bot: &SidebarBot,
        facts: &BotFacts,
        p: &'static ui::Palette,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let (place, words): (Option<String>, String) = if let Some(limit) = &facts.limit {
            (limit.place.clone(), limit.text())
        } else {
            facts
                .line
                .as_ref()
                .map_or_else(|| (None, bot.description.clone()), line_words)
        };
        let up_next = if bot.paused {
            0
        } else {
            self.bot_ui
                .up_next_unseen
                .get(&(bot.host.clone(), bot.id.clone()))
                .copied()
                .unwrap_or(0)
        };
        if words.is_empty() && place.is_none() && up_next == 0 {
            return None;
        }
        let up_next_el: Option<gpui::Stateful<gpui::Div>> = (up_next > 0).then(|| {
            let tip: SharedString = if up_next == 1 {
                text::SB_UP_NEXT_NEW_ONE.get().into()
            } else {
                text::SB_UP_NEXT_NEW_MANY
                    .format(&[("n", &up_next.to_string())])
                    .into()
            };
            let tip_tt = tip.clone();
            let bot_host = bot.host.clone();
            let bot_id = bot.id.clone();
            let sel = format!("bot-row-up-next-{}", bot.id.as_str());
            let elem_id = if bot.host.is_local() {
                sel.clone()
            } else {
                format!("bot-row-up-next-{}-{}", bot.host.as_key(), bot.id.as_str())
            };
            div()
                .id(SharedString::from(elem_id))
                .debug_selector(move || sel.clone())
                .role(gpui::Role::Button)
                .aria_label(tip)
                .flex_none()
                .px_1()
                .py(px(1.))
                .mx(px(-2.))
                .rounded(ui::RADIUS_XS)
                .cursor_pointer()
                .flex()
                .items_center()
                .gap_0p5()
                .text_color(p.muted_foreground)
                .hover(|d| d.bg(p.accent.opacity(0.6)).text_color(p.foreground))
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(tip_tt.clone()).build(window, cx)
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.open_bot_home_panel_on(&bot_host, &bot_id, cx);
                }))
                .child(
                    gpui_component::Icon::new(gpui_kit_assets::IconName::Lightbulb)
                        .size(px(12.))
                        .text_color(p.muted_foreground),
                )
                .child(up_next.to_string())
        });
        let is_needs_you_line = !bot.paused
            && (matches!(facts.line, Some(RowLine::NeedYouElsewhere(_)))
                || facts.chats.iter().any(|c| c.needs_you));
        let line_color = if is_needs_you_line {
            p.agent_question
        } else {
            p.muted_foreground
        };
        let text_el: gpui::Div = if let Some(place) = place {
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .flex()
                .items_center()
                .whitespace_nowrap()
                .when(facts.unread && !is_needs_you_line, |d| {
                    d.text_color(p.foreground)
                })
                // DESK-1: a long chat title takes at most about half the line, so what the bot
                // is doing stays readable with an ellipsis on both.
                .child(
                    div()
                        .min_w_0()
                        .flex_shrink_1()
                        .max_w(gpui::relative(0.55))
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.foreground)
                        .child(place),
                )
                .child(div().flex_none().child(" · "))
                .child(div().flex_1().min_w_0().truncate().child(words))
        } else {
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .when(facts.unread && !is_needs_you_line, |d| {
                    d.text_color(p.foreground)
                })
                .child(words)
        };
        Some(
            div()
                .flex_shrink_0()
                .flex()
                .min_w_0()
                .items_center()
                .gap_1p5()
                .text_size(ui::TEXT_SM)
                .line_height(px(16.))
                .when(is_needs_you_line, |d| d.font_weight(FontWeight::MEDIUM))
                .text_color(line_color)
                .child(text_el)
                .children(up_next_el),
        )
    }

    /// Orca `BotRowWorkingMark` (#46717): trailing working spinner on a row without a fold strip,
    /// followed by a chevron-wide spacer so every working spinner in the sidebar sits in one column.
    pub(super) fn render_row_working_mark(
        &self,
        host: &krill_app_core::hosts::HostId,
        id: &str,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let sel = format!("bot-row-working-{id}");
        let elem_id = if host.is_local() {
            sel.clone()
        } else {
            format!("bot-row-working-{}-{id}", host.as_key())
        };
        let mark_sel = format!("bot-row-working-mark-{id}");
        div()
            .id(SharedString::from(elem_id))
            .debug_selector(move || sel.clone())
            .role(gpui::Role::Image)
            .aria_label(text::STATUS_WORKING.get())
            .flex_none()
            .flex()
            .items_center()
            .gap_0p5()
            .child(
                div()
                    .debug_selector(move || mark_sel.clone())
                    .flex()
                    .items_center()
                    .child(ui::status::status_glyph_slot(
                        AgentState::Working,
                        false,
                        ui::status::Size::Md,
                        Some(&self.bot_ui.spinners),
                        cx,
                    )),
            )
            .child(div().size_4())
    }

    /// Orca's row menu: Rename, Bot settings…, Pause, Copy Path, Mark Read/Unread, Delete bot.
    fn bot_row_menu(
        &self,
        bot: &SidebarBot,
        facts: &BotFacts,
        this: gpui::WeakEntity<Self>,
    ) -> impl Fn(
        gpui_component::menu::PopupMenu,
        &mut Window,
        &mut Context<gpui_component::menu::PopupMenu>,
    ) -> gpui_component::menu::PopupMenu
    + 'static {
        let menu_bot = bot.clone();
        let folder = self.bot_folder(bot);
        let host = bot.host.clone();
        let unread = facts.unread;
        let sessions: Vec<SessionId> = facts.chats.iter().map(|c| c.session).collect();
        let member = super::FolderPendingMember::Bot(bot.id.clone());
        let (folders, current_folder_id) = self.host_folders_for_menu(&host, &member);
        move |menu, window, cx| {
            let bot = menu_bot.clone();
            let act = |f: ShellAction| {
                let this = this.clone();
                move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut gpui::App| {
                    this.update(cx, |s, cx| f(s, window, cx)).ok();
                }
            };
            let rename_host = host.clone();
            let id = bot.id.clone();
            let rename = act(Box::new(move |s, window, cx| {
                s.start_bot_rename_on(&rename_host, &id, window, cx);
            }));
            let settings_host = host.clone();
            let id = bot.id.clone();
            let settings = act(Box::new(move |s, window, cx| {
                if !s.open_bot_settings_in_panel_on(&settings_host, &id, cx) {
                    s.open_bot_on(&settings_host, Some(id.clone()), Some(window), cx);
                }
            }));
            let pause_host = host.clone();
            let id = bot.id.clone();
            let paused = bot.paused;
            let pause = act(Box::new(move |s, _, cx| {
                s.set_bot_paused_on(&pause_host, id.clone(), !paused, cx);
            }));
            let restart_host = host.clone();
            let restart_bot_id = bot.id.clone();
            let restart = act(Box::new(move |s, _, cx| {
                s.restart_bot_session_on(&restart_host, &restart_bot_id, None, cx);
            }));
            let read_host = host.clone();
            let ids = sessions.clone();
            let read = act(Box::new(move |s, _, cx| {
                let ids = ids.clone();
                let read_host = read_host.clone();
                s.sidebar.update(cx, |sb, cx| {
                    for id in &ids {
                        if unread {
                            sb.mark_session_read(&read_host, *id, cx);
                        } else {
                            sb.mark_session_unread(&read_host, *id, cx);
                        }
                    }
                });
            }));
            let deleting = bot.clone();
            let delete = act(Box::new(move |s, _, cx| {
                s.bot_ui.delete = Some(deleting.clone());
                cx.notify();
            }));
            let mut menu = menu
                .item(
                    PopupMenuItem::new(text::SB_RENAME.get())
                        .icon(gpui_component::Icon::default().data(ui::icons::PENCIL_SVG))
                        .on_click(rename),
                )
                .item(
                    PopupMenuItem::new(text::SB_BOT_SETTINGS.get())
                        .icon(IconName::Settings)
                        .on_click(settings),
                )
                .item(
                    PopupMenuItem::new(if paused {
                        text::SB_RESUME.get()
                    } else {
                        text::SB_PAUSE.get()
                    })
                    .icon(if paused {
                        IconName::Play
                    } else {
                        IconName::Pause
                    })
                    .on_click(pause),
                )
                .item(
                    PopupMenuItem::new(text::SB_RESTART_SESSION.get())
                        .icon(gpui_component::Icon::default().data(ui::icons::ROTATE_CCW_SVG))
                        .disabled(paused)
                        .on_click(restart),
                );
            if let Some(path) = folder.clone() {
                menu = menu.separator().item(
                    PopupMenuItem::new(text::SB_COPY_PATH.get())
                        .icon(IconName::Copy)
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                path.to_string_lossy().into_owned(),
                            ));
                        }),
                );
            }
            menu = menu
                .item(
                    PopupMenuItem::new(if unread {
                        text::SB_MARK_READ.get()
                    } else {
                        text::SB_MARK_UNREAD.get()
                    })
                    .icon(gpui_component::Icon::new(if unread {
                        gpui_kit_assets::IconName::BellOff
                    } else {
                        gpui_kit_assets::IconName::Bell
                    }))
                    .disabled(sessions.is_empty())
                    .on_click(read),
                )
                .separator()
                .item(Self::move_to_folder_submenu(
                    host.clone(),
                    member.clone(),
                    folders.clone(),
                    current_folder_id.clone(),
                    this.clone(),
                    window,
                    cx,
                ));
            menu.separator().item(
                PopupMenuItem::new(text::SB_DELETE.get())
                    .icon(gpui_component::Icon::default().data(ui::icons::TRASH_SVG))
                    .on_click(delete),
            )
        }
    }

    /// Orca `WorktreeTitleInlineRename` on the bot row: Enter saves, Escape or leaving cancels.
    pub(super) fn start_bot_rename_on(
        &mut self,
        host: &krill_app_core::hosts::HostId,
        bot_id: &BotId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(bot) = self
            .sidebar_bots
            .iter()
            .find(|b| &b.host == host && &b.id == bot_id)
        else {
            return;
        };
        let name = bot.name.clone();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name));
        let host_owned = host.clone();
        let id = bot_id.clone();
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
                    let name = input.read(cx).value().trim().to_owned();
                    this.bot_ui.renaming = None;
                    this.rename_bot_on(&host_owned, id.clone(), name, cx);
                }
                InputEvent::Blur if this.bot_ui.renaming.take().is_some() => {
                    Self::defer_notify(cx);
                }
                _ => {}
            },
        );
        input.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        self.bot_ui.renaming_chat = None;
        self.bot_ui.renaming_group = None;
        self.bot_ui.renaming_folder = None;
        self.bot_ui.renaming = Some((host.clone(), bot_id.clone(), input, sub));
        cx.notify();
    }

    pub(super) fn rename_bot_on(
        &mut self,
        host: &krill_app_core::hosts::HostId,
        bot_id: BotId,
        name: String,
        cx: &mut Context<Self>,
    ) {
        let Some(rpc) = self.bot_rpc_on(host) else {
            self.notice = Some(text::DAEMON_UNAVAILABLE.get().to_owned());
            cx.notify();
            return;
        };
        let host_owned = host.clone();
        let unchanged = self
            .sidebar_bots
            .iter()
            .any(|b| b.host == host_owned && b.id == bot_id && b.name == name);
        if name.is_empty() || unchanged {
            cx.notify();
            return;
        }
        if let Some(b) = self
            .sidebar_bots
            .iter_mut()
            .find(|b| b.host == host_owned && b.id == bot_id)
        {
            b.name.clone_from(&name);
        }
        if let Some(entry) = self.bot_ui.hosts.get_mut(&host_owned)
            && let Some(b) = entry.snapshot.bots.iter_mut().find(|b| b.id == bot_id)
        {
            b.name.clone_from(&name);
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    krill_bots_ui::bots::rpc::call_checked(
                        &rpc,
                        &krill_proto::bots::BotRpcRequest::UpdateBot(Box::new(
                            krill_proto::bots::UpdateBotParams {
                                bot_id,
                                name: Some(name),
                                description: None,
                                emoji: krill_proto::bots::FieldPatch::Unchanged,
                                avatar: krill_proto::bots::FieldPatch::Unchanged,
                                agent_id: None,
                                model: krill_proto::bots::FieldPatch::Unchanged,
                                effort: krill_proto::bots::FieldPatch::Unchanged,
                                permission_mode: None,
                                workspace: krill_proto::bots::FieldPatch::Unchanged,
                                paused: None,
                                first_run_completed: None,
                                notifications: None,
                                schedules: None,
                                look_around: None,
                                memory_tidy: None,
                                mcp_tools: None,
                                can_orchestrate_bots: None,
                            },
                        )),
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                if let Err(err) = res {
                    this.notice = Some(err);
                    cx.notify();
                }
                this.refresh_bots_for_host(&host_owned, true, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Orca `BotHoverDetails` + `BotHoverNeedsYou` (`#47939` compact hover card), opened on
    /// pointer rest: 40 px avatar, inline host icon (`Laptop`/`Server` 12 px) + 13 px semibold
    /// name, status icon + text, top-right `House` 14 px Home button, inline latest line, Needs you.
    pub(super) fn bot_hover_card(
        &self,
        bot: &SidebarBot,
        facts: &BotFacts,
        this: gpui::WeakEntity<Self>,
        cx: &gpui::App,
    ) -> impl Fn(&mut Window, &mut gpui::App) -> gpui::AnyView + 'static {
        let bot = bot.clone();
        let avatar_img = self
            .bot_ui
            .avatars
            .get(&(bot.host.clone(), bot.id.clone()))
            .and_then(|(_, img)| img.clone());
        let is_remote = !bot.host.is_local();
        let host_label = self.host_display_label(&bot.host, cx);
        let state: String = if bot.paused {
            text::PAUSED_BADGE.get().to_owned()
        } else {
            let working = facts.chats.iter().find(|c| c.working);
            match (facts.status, working.and_then(|c| c.status.clone())) {
                (RowStatus::Working, Some(action)) => action,
                (RowStatus::Working, None) => text::SB_REPLYING.get().to_owned(),
                (RowStatus::Permission, _) => text::SB_WAITING_FOR_YOU.get().to_owned(),
                _ => text::BP_IDLE.get().to_owned(),
            }
        };
        let status_kind = facts.status;
        // Orca `BotHoverLatestLine`: the row's line whole with markdown stripped; Needs you names its asks below.
        let latest = match &facts.line {
            None | Some(RowLine::Paused | RowLine::NeedYouElsewhere(_)) => None,
            Some(line) => {
                let age = match line {
                    RowLine::Activity { at: Some(at), .. } => Some(
                        ui::format_short_time_ago_secs_localized(at / 1000, now_secs()),
                    ),
                    _ => None,
                };
                Some(line_words(line)).map(|(place, words)| {
                    let raw = match place {
                        Some(place) => format!("{place} · {words}"),
                        None => words,
                    };
                    (age, view::strip_inline_markdown(&raw))
                })
            }
        };
        // Orca's asks: chats waiting on the owner, workers wanting approval, access requests.
        let mut asks: Vec<(&'static [u8], String, &'static str)> = Vec::new();
        for c in facts.chats.iter().filter(|c| c.needs_you) {
            let title = if c.home {
                text::SB_YOUR_CHAT.format(&[("name", &bot.name)])
            } else {
                c.title.to_string()
            };
            asks.push((
                ui::icons::CIRCLE_HELP_SVG,
                title,
                text::SB_ASKS_QUESTION.get(),
            ));
        }
        for w in facts
            .chats
            .iter()
            .flat_map(|c| &c.workers)
            .chain(&facts.stray)
            .filter(|w| w.waiting())
        {
            asks.push((
                ui::icons::SHIELD_SVG,
                w.title.clone(),
                text::SB_WANTS_APPROVAL.get(),
            ));
        }
        for who in &bot.access_requesters {
            asks.push((
                ui::icons::USER_PLUS_SVG,
                who.clone(),
                text::SB_ASKED_ACCESS.get(),
            ));
        }
        let items = bot.items_need_you;
        let total = asks.len() + items;
        let show_needs = !bot.paused && total > 0;
        let home_host = bot.host.clone();
        let home_id = bot.id.clone();
        move |window, cx| {
            let bot = bot.clone();
            let avatar_img = avatar_img.clone();
            let host_label = host_label.clone();
            let state = state.clone();
            let latest = latest.clone();
            let asks = asks.clone();
            let this = this.clone();
            let home_host = home_host.clone();
            let home_id = home_id.clone();
            gpui_component::tooltip::Tooltip::element(move |_, cx| {
                let p = ui::palette(cx);
                let open_home = {
                    let this = this.clone();
                    let host = home_host.clone();
                    let id = home_id.clone();
                    move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut gpui::App| {
                        this.update(cx, |s, cx| s.open_bot_home_panel_on(&host, &id, cx))
                            .ok();
                    }
                };
                let home_label = text::SB_OPEN_HOME.format(&[("name", &bot.name)]);
                let shown = asks.len().min(3);
                let host_svg = if is_remote {
                    ui::icons::SERVER_SVG
                } else {
                    ui::icons::LAPTOP_SVG
                };
                let host_tip = host_label.clone();
                let status_icon: AnyElement = if bot.paused {
                    gpui_component::Icon::new(IconName::Pause)
                        .size(px(12.))
                        .text_color(p.muted_foreground)
                        .into_any_element()
                } else {
                    match status_kind {
                        RowStatus::Working => ui::status::status_glyph(
                            AgentState::Working,
                            false,
                            ui::status::Size::Md,
                            cx,
                        )
                        .into_any_element(),
                        RowStatus::Permission => ui::status::status_glyph(
                            AgentState::Waiting,
                            false,
                            ui::status::Size::Md,
                            cx,
                        )
                        .into_any_element(),
                        RowStatus::Active | RowStatus::Inactive => div()
                            .size_3()
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(ui::icons::svg_box(
                                ui::icons::CIRCLE_SVG,
                                8.,
                                p.muted_foreground,
                            ))
                            .into_any_element(),
                    }
                };
                div()
                    .id("bot-hover-card")
                    .debug_selector(|| "bot-hover-card".into())
                    .w(px(280.))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap(px(10.))
                            .child(avatar_tile(&bot, avatar_img.clone(), cx))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .self_center()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .flex()
                                            .min_w_0()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                div()
                                                    .id("bot-hover-host-icon")
                                                    .debug_selector(|| "bot-hover-host-icon".into())
                                                    .flex_none()
                                                    .flex()
                                                    .items_center()
                                                    .tooltip(move |window, cx| {
                                                        gpui_component::tooltip::Tooltip::new(
                                                            host_tip.clone(),
                                                        )
                                                        .build(window, cx)
                                                    })
                                                    .child(ui::icons::svg_box(
                                                        host_svg,
                                                        ui::ICON_XS,
                                                        p.muted_foreground,
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_size(ui::TEXT_MD)
                                                    .line_height(px(16.))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(p.foreground)
                                                    .child(bot.name.clone()),
                                            )
                                            .when(is_remote, |d| {
                                                d.child(
                                                    div()
                                                        .flex_none()
                                                        .max_w(px(96.))
                                                        .truncate()
                                                        .px_1()
                                                        .rounded(ui::RADIUS_XS)
                                                        .bg(p.worktree_sidebar_accent)
                                                        .text_size(ui::TEXT_2XS)
                                                        .text_color(p.muted_foreground)
                                                        .child(host_label.clone()),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .min_w_0()
                                            .items_center()
                                            .gap_1p5()
                                            .text_size(ui::TEXT_SM)
                                            .line_height(px(16.))
                                            .text_color(p.muted_foreground)
                                            .child(status_icon)
                                            .child(div().min_w_0().truncate().child(state.clone())),
                                    ),
                            )
                            .child(
                                div().mt(px(-2.)).mr(px(-4.)).flex_none().child(
                                    gpui_component::button::Button::new("bot-hover-open-home")
                                        .ghost()
                                        .xsmall()
                                        .icon(
                                            gpui_component::Icon::default()
                                                .data(ui::icons::HOUSE_SVG)
                                                .size(px(14.)),
                                        )
                                        .accessibility_label(home_label.clone())
                                        .tooltip(home_label)
                                        .on_click(open_home.clone()),
                                ),
                            ),
                    )
                    .when_some(latest.clone(), |d, (age, line)| {
                        let text_line = match age {
                            Some(age) => format!("{age} · {line}"),
                            None => line,
                        };
                        d.child(
                            div()
                                .mt(px(10.))
                                .pt_2()
                                .border_t_1()
                                .border_color(p.border)
                                .text_size(ui::TEXT_SM)
                                .text_color(p.foreground)
                                .line_clamp(3)
                                .child(text_line),
                        )
                    })
                    .when(show_needs, |d| {
                        let heading = if total == 1 {
                            text::SB_NEEDS_HEADING_ONE.get().to_owned()
                        } else {
                            text::SB_NEEDS_HEADING_MANY.format(&[("n", &total.to_string())])
                        };
                        let mut col = div()
                            .mt(px(10.))
                            .pt_2()
                            .border_t_1()
                            .border_color(p.border)
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .child(
                                div()
                                    .id("bot-hover-review")
                                    .debug_selector(|| "bot-hover-review".into())
                                    .group("bot-hover-review")
                                    .mx(px(-4.))
                                    .px_1()
                                    .py_0p5()
                                    .rounded(ui::RADIUS_SM)
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .cursor_pointer()
                                    .hover(|d| d.bg(p.accent))
                                    .on_click(open_home.clone())
                                    .text_size(ui::TEXT_SM)
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.foreground)
                                            .child(heading),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_0p5()
                                            .text_color(p.muted_foreground)
                                            .group_hover("bot-hover-review", |d| {
                                                d.text_color(p.foreground)
                                            })
                                            .child(text::SB_REVIEW.get())
                                            .child(ui::icons::svg_box(
                                                ui::icons::ARROW_RIGHT_SVG,
                                                ui::ICON_XS,
                                                p.muted_foreground,
                                            )),
                                    ),
                            );
                        for (icon, title, detail) in asks.iter().take(shown) {
                            col = col.child(
                                div()
                                    .flex()
                                    .min_w_0()
                                    .items_center()
                                    .gap_1p5()
                                    .text_size(ui::TEXT_SM)
                                    .line_height(px(16.))
                                    .child(ui::icons::svg_box(icon, ui::ICON_XS, p.agent_question))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_color(p.foreground)
                                            .child(title.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_color(p.muted_foreground)
                                            .child(format!("· {detail}")),
                                    ),
                            );
                        }
                        if asks.len() > shown {
                            col = col.child(
                                div()
                                    .pl(px(18.))
                                    .text_size(ui::TEXT_SM)
                                    .text_color(p.muted_foreground)
                                    .child(
                                        text::SB_MORE_ASKS
                                            .format(&[("n", &(asks.len() - shown).to_string())]),
                                    ),
                            );
                        }
                        if items > 0 {
                            col = col.child(
                                div()
                                    .flex()
                                    .min_w_0()
                                    .items_center()
                                    .gap_1p5()
                                    .text_size(ui::TEXT_SM)
                                    .line_height(px(16.))
                                    .child(ui::icons::svg_box(
                                        ui::icons::INBOX_SVG,
                                        ui::ICON_XS,
                                        p.muted_foreground,
                                    ))
                                    .child(
                                        div().min_w_0().truncate().text_color(p.foreground).child(
                                            text::SB_ITEMS_FLAGGED
                                                .format(&[("n", &items.to_string())]),
                                        ),
                                    ),
                            );
                        }
                        d.child(col)
                    })
            })
            .build(window, cx)
        }
    }

    /// Opens the bot's page with its Home tab showing, where Needs you leads (Orca
    /// `openBotHomePanelFromSidebar`).
    pub(super) fn open_bot_home_panel_on(
        &mut self,
        host: &krill_app_core::hosts::HostId,
        bot_id: &BotId,
        cx: &mut Context<Self>,
    ) {
        self.open_bot_home_on(host, bot_id.clone(), None, cx);
        // DESK-6: toggle the right panel only once the bot's page is (or is about to be) on
        // screen; never flip the panel of an unrelated tab when opening the bot failed.
        let key = (host.clone(), bot_id.clone());
        let on_screen = self
            .focused_bot()
            .is_some_and(|b| &b.host == host && &b.id == bot_id);
        if !on_screen && !self.bot_ui.opening.contains(&key) {
            cx.notify();
            return;
        }
        if self.panel_collapsed {
            self.toggle_panel(cx);
        }
        self.bot_ui.panel.tab = crate::shell::bot_panel::BotPanelTab::Home;
        self.bot_ui.panel.settings = None;
        cx.notify();
    }
}

/// The 40 px picture of the compact hover card (`size-10 rounded-lg`, Orca `#47939`).
fn avatar_tile(
    bot: &SidebarBot,
    upload: Option<std::sync::Arc<gpui::Image>>,
    cx: &gpui::App,
) -> AnyElement {
    krill_bots_ui::bots::avatar::render(
        &bot.avatar,
        upload,
        &bot.name,
        px(40.),
        ui::RADIUS_MD,
        ui::palette(cx),
    )
}

/// Orca `BotRowFoldToggle` mark priority (#46717): one mark at most — a folded worker's ask
/// outranks the bot's own work, which outranks folded working workers.
#[cfg(all(test, unix))]
pub(super) const fn bot_fold_mark(
    folded: bool,
    bot_working: bool,
    live_worker: Option<AgentState>,
) -> Option<AgentState> {
    let live = if folded { live_worker } else { None };
    if matches!(live, Some(AgentState::Waiting)) {
        live
    } else if bot_working {
        Some(AgentState::Working)
    } else {
        live
    }
}

/// Orca `BotAvatarStatusBadge`: needs-you, paused or a usage-limit stop on the picture's
/// corner, centred 3 px in from it, on a disc matching the row surface.
pub(super) fn avatar_badge(
    scope: &str,
    status: RowStatus,
    stop_tip: Option<String>,
    surface_bg: gpui::Hsla,
    p: &'static ui::Palette,
    cx: &gpui::App,
) -> Option<gpui::Stateful<gpui::Div>> {
    let (id, dbg, glyph, tip) = if let Some(tip) = stop_tip {
        (
            format!("bot-avatar-badge-limit-{scope}"),
            "bot-avatar-badge-limit",
            ui::icons::svg_box(ui::icons::GAUGE_SVG, ui::ICON_XS, p.warning),
            Some(SharedString::from(tip)),
        )
    } else {
        let g = match status {
            RowStatus::Permission => {
                ui::status::status_glyph(AgentState::Waiting, false, ui::status::Size::Md, cx)
            }
            RowStatus::Inactive => {
                ui::status::status_glyph(AgentState::Exited, false, ui::status::Size::Md, cx)
            }
            RowStatus::Working | RowStatus::Active => return None,
        };
        (
            format!("bot-avatar-badge-status-{scope}"),
            "bot-avatar-badge-status",
            g,
            None,
        )
    };
    Some(
        div()
            .id(SharedString::from(id))
            .debug_selector(move || dbg.into())
            .absolute()
            .right(px(-2.))
            .bottom(px(-2.))
            .size(px(14.))
            .rounded_full()
            .bg(surface_bg)
            .flex()
            .items_center()
            .justify_center()
            .when_some(tip, |d, tip| {
                d.tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                })
            })
            .child(glyph),
    )
}

/// Orca `botRowLineText`: the line's place and words.
pub(super) fn line_words(line: &RowLine) -> (Option<String>, String) {
    match line {
        RowLine::Paused => (None, text::PAUSED_BADGE.get().to_owned()),
        RowLine::Replying(Some(place)) => (None, text::SB_REPLYING_IN.format(&[("place", place)])),
        RowLine::Replying(None) => (None, text::SB_REPLYING.get().to_owned()),
        RowLine::Activity { place, text, .. } => {
            let place = place.clone().filter(|p| p.trim() != text.trim());
            (place, text.clone())
        }
        RowLine::NeedYouElsewhere(n) => (
            None,
            if *n == 1 {
                text::SB_NEEDS_YOU_ONE.format(&[("n", "1")])
            } else {
                text::SB_NEEDS_YOU_MANY.format(&[("n", &n.to_string())])
            },
        ),
        RowLine::WorkingElsewhere(n) => (None, text::SB_WORKING.format(&[("n", &n.to_string())])),
    }
}

/// What the agent last said for the line: its terminal title, unless that only names the agent
/// or the bot.
fn status_text(session: &krill_app_core::sidebar::Session, bot_name: &str) -> Option<String> {
    let title = session.status.title.as_deref()?.trim();
    let agent = session.status.agent.trim();
    // DESK-11: the same bare-agent list as `meaningful_worker_title` (agy, opencode, pi, ...).
    (!title.is_empty()
        && !is_bare_agent_title(title)
        && (agent.is_empty() || !title.eq_ignore_ascii_case(agent))
        && title != bot_name.trim())
    .then(|| title.to_owned())
}

#[cfg(all(test, unix))]
mod fingerprint_tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use gpui::TestAppContext;
    use krill_app_core::sidebar::{Session, Snapshot, Source};
    use krill_proto::SessionId;
    use krill_proto::bots::{BotConfig, BotId};
    use krill_proto::control::{AgentState, AgentStatus};
    use krill_proto::orchestration::{
        Dispatch, DispatchReleaseState, DispatchSessionOrigin, DispatchStatus, OrchestrationStore,
    };

    use super::view::BotSidebarView;
    use crate::shell::tests::{open, state_path};

    struct StaticSource(Snapshot);
    impl Source for StaticSource {
        fn fetch(&self) -> std::io::Result<Snapshot> {
            Ok(self.0.clone())
        }
    }

    #[gpui::test]
    fn bots_section_fingerprint_is_stable_and_tracks_orch_dispatch_updates(
        cx: &mut TestAppContext,
    ) {
        let (view, cx) = open(cx, state_path("bots-section-fingerprint-stability"));
        let make_bot = |id: &str, name: &str| {
            let cfg = BotConfig::new(BotId::new(id).unwrap(), name, "claude", 1_000).unwrap();
            krill_bots_ui::bots::rpc::sidebar_snapshot(&[cfg], &[], &[], &[])
                .bots
                .remove(0)
        };
        let mut orch = OrchestrationStore::default();
        for i in 0..20u64 {
            orch.dispatches.push(Dispatch {
                id: format!("d-{i}"),
                run_id: "r-1".into(),
                task_id: None,
                worker_name: format!("w-{i}"),
                agent: "claude".into(),
                session_id: Some(900 + (i % 4)),
                depth: 0,
                cwd: "/tmp".into(),
                prompt: String::new(),
                status: DispatchStatus::Active,
                summary: None,
                archived_output: None,
                started_at_ms: 1_000,
                ended_at_ms: None,
                release_state: DispatchReleaseState::default(),
                session_origin: DispatchSessionOrigin::default(),
                model: None,
                effort: None,
                retry_of: None,
                request_id: None,
            });
        }

        let view_opts = BotSidebarView::default();
        let (sig1, sig2, comps_after_repeat) = view.update(cx, |s, cx| {
            s.sidebar_bots = (0..10)
                .map(|i| make_bot(&format!("bot-{i}"), &format!("Bot {i}")))
                .collect();
            s.orch_snapshot = Arc::new(orch);
            s.bot_ui.section_cache_computations.set(0);
            let s1 = s.bots_section_fingerprint(None, &view_opts, cx);
            let _ = s.compute_bots_section_cached(None, &view_opts, cx);
            let s2 = s.bots_section_fingerprint(None, &view_opts, cx);
            let _ = s.compute_bots_section_cached(None, &view_opts, cx);
            (s1, s2, s.bot_ui.section_cache_computations.get())
        });
        assert_eq!(
            sig1, sig2,
            "unchanged state must produce stable fingerprint"
        );
        assert_eq!(
            comps_after_repeat, 1,
            "second compute_bots_section_cached call must hit cache"
        );

        // Changing a dispatch worker session's state in the sidebar must invalidate the fingerprint.
        view.update(cx, |s, cx| {
            s.sidebar.update(cx, |sb, cx| {
                sb.connect_source(
                    Arc::new(StaticSource(Snapshot {
                        sessions: vec![Session {
                            id: SessionId(900),
                            status: AgentStatus {
                                state: AgentState::Working,
                                agent: "claude".into(),
                                ..AgentStatus::UNKNOWN
                            },
                            worktree: None,
                            cwd: None,
                            account: None,
                        }],
                        trees: BTreeMap::new(),
                    })),
                    cx,
                );
            });
        });
        cx.run_until_parked();
        let sig3 = view.update(cx, |s, cx| s.bots_section_fingerprint(None, &view_opts, cx));
        assert_ne!(
            sig3, sig1,
            "dispatch worker sidebar state change must update bots_section_fingerprint"
        );
    }
}
