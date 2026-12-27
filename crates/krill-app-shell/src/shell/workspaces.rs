//! 탭 표시는 활성 워크스페이스(호스트 + 워크트리/폴더)에 한정한다.
//! 전체 레이아웃은 그대로 보관하므로 다른 워크스페이스의 세션·분할·탭 속성도 유지된다.

use super::*;
use krill_app_core::hosts::HostId;
use std::path::Path;

#[cfg(all(test, unix))]
mod tests;

const MAX_STARTUP_WORKSPACES: usize = 64;

#[derive(Clone, Debug, Eq)]
pub(super) struct Workspace {
    pub(super) host: HostId,
    pub(super) folder: PathBuf,
}

impl PartialEq for Workspace {
    fn eq(&self, other: &Self) -> bool {
        self.host == other.host && krill_proto::path::equivalent(&self.folder, &other.folder)
    }
}

impl Shell {
    /// Reconcile daemon IDs, never launches. Appending inactive tabs preserves
    /// existing indices, split trees, focused panes and custom tab properties.
    /// 에이전트가 끝나고 셸이 남은 칸은 이제 일반 터미널이다. 탭 이름·아이콘과 복원이 에이전트를 따르지 않게 한다.
    fn forget_ended_agent_launches(&mut self, cx: &App) {
        let ended: Vec<PaneId> = (0..self.layout.tabs().len())
            .flat_map(|i| self.layout.tab_panes(i))
            .filter(|&pane| {
                matches!(
                    self.layout.launch(pane).map(|launch| &launch.program),
                    Some(Program::Agent { .. })
                ) && self.layout.session(pane).is_some_and(|session| {
                    self.sidebar
                        .read(cx)
                        .session_on(self.layout.host(pane), session)
                        .is_some_and(sidebar::Session::agent_ended)
                })
            })
            .collect();
        for &pane in &ended {
            if let Some(mut launch) = self.layout.launch(pane).cloned() {
                launch.program = Program::Login;
                launch.account = None;
                self.layout.set_launch(pane, launch);
            }
        }
        if !ended.is_empty() {
            self.save();
        }
    }

    pub(super) fn reconcile_workspace_sessions(&mut self, cx: &mut Context<Self>) {
        if self.layout_loading || self.role != WindowRole::Main {
            return;
        }
        let connected: Vec<_> = self.sidebar.read(cx).connected_sessions().collect();
        for (host, session) in connected {
            self.observed_sessions.insert((host, session));
        }
        self.forget_ended_agent_launches(cx);
        let stale_panes: Vec<PaneId> = (0..self.layout.tabs().len())
            .flat_map(|i| self.layout.tab_panes(i))
            .filter(|&pane| {
                let Some(session) = self.layout.session(pane) else {
                    return false;
                };
                let host = self.layout.host(pane);
                let sidebar = self.sidebar.read(cx);
                sidebar.host_connected(host)
                    && (sidebar
                        .session_on(host, session)
                        .is_some_and(sidebar::Session::is_exited)
                        || sidebar.is_session_closed_on(host, session)
                            && sidebar
                                .session_on(host, session)
                                .is_none_or(sidebar::Session::is_exited)
                        // krilld가 닫힘·이미 재개됨(`NoSession`)으로 확정한 세션: 목록 부재와 달리 증거가 있다.
                        || self.gone_sessions.contains(&(host.clone(), session))
                            && sidebar
                                .session_on(host, session)
                                .is_none_or(sidebar::Session::is_exited)
                        // A local daemon restarting for an update may briefly
                        // publish an incomplete list. Absence is not proof of
                        // PTY exit; keep saved tabs until an explicit exit.
                        || host.is_remote()
                            && sidebar.host_has_trees(host)
                            && self.observed_sessions.contains(&(host.clone(), session))
                            && sidebar.session_on(host, session).is_none())
                    && !self.restoring_sessions.contains(&session)
                    && !self.restarting_panes.contains(&pane)
                    && !self.blocks_session_prune(pane, host, session, cx)
            })
            .collect();
        if !stale_panes.is_empty() {
            for &pane in &stale_panes {
                if let Some(session) = self.layout.session(pane) {
                    let host = self.layout.host(pane).clone();
                    self.workspace_closing.insert((host.clone(), session));
                    self.gone_sessions.remove(&(host.clone(), session));
                    self.observed_sessions.remove(&(host, session));
                }
            }
            self.close_with_policy_and_focus(close::Policy::Preserve, None, false, cx, |layout| {
                for index in (0..layout.tabs().len()).rev() {
                    for pane in layout.tab_panes(index) {
                        if stale_panes.contains(&pane) {
                            layout.activate(index);
                            layout.focus(pane);
                            layout.close_pane();
                        }
                    }
                }
            });
        }
        self.startup_reconcile_panes
            .retain(|pane| self.layout.pane_exists(*pane));
        let primary = self.active_project_workspace_opt(cx).or_else(|| {
            // A restored layout can be ready before sidebar selection is
            // restored (or selection can be empty). Reconcile the workspace
            // already on screen without requiring a sidebar click first.
            self.tab_workspace(self.layout.active(), cx)
        });
        let mut targets = Vec::new();
        if let Some(ws) = &primary {
            targets.push(ws.clone());
        }
        for &pane in &self.startup_reconcile_panes {
            if let Some(ws) = self.pane_workspace(pane, cx)
                && !targets.contains(&ws)
            {
                targets.push(ws);
            }
        }
        if targets.is_empty() {
            return;
        }
        let active = self.layout.active();
        let focused = self.layout.focused();
        let mut imported = false;
        let mut imported_primary_tab = None;
        for workspace in &targets {
            let added = self.import_missing_workspace_sessions(workspace, cx);
            if added && primary.as_ref() == Some(workspace) {
                imported_primary_tab = Some(self.layout.active());
            }
            imported |= added;
        }
        if !self.startup_reconcile_panes.is_empty() {
            let pending = std::mem::take(&mut self.startup_reconcile_panes);
            for pane in pending {
                if !self.startup_pane_settled(pane, cx) {
                    self.startup_reconcile_panes.push(pane);
                }
            }
        }
        if !imported {
            return;
        }
        if let Some(focused) = focused {
            self.layout.activate(active);
            self.layout.focus(focused);
        } else if let Some(tab) = imported_primary_tab
            && self
                .active_workspace
                .as_ref()
                .is_none_or(|ws| primary.as_ref() == Some(ws))
        {
            self.layout.activate(tab);
            self.sync(cx);
        } else {
            self.layout.deactivate();
        }
        self.sync_sidebar_tab_state(cx);
        self.save();
        self.refresh_detached(cx);
        cx.notify();
    }

    pub(super) fn enqueue_startup_workspaces(
        &mut self,
        saved_tab_count: usize,
        saved_active: usize,
    ) {
        self.startup_reconcile_panes.clear();
        let order = (saved_active < saved_tab_count)
            .then_some(saved_active)
            .into_iter()
            .chain((0..saved_tab_count).filter(|&i| i != saved_active));
        for index in order {
            for pane in self.layout.tab_panes(index) {
                if self.layout.file(pane).is_some() || self.startup_reconcile_panes.contains(&pane)
                {
                    continue;
                }
                if self.startup_reconcile_panes.len() >= MAX_STARTUP_WORKSPACES {
                    return;
                }
                self.startup_reconcile_panes.push(pane);
            }
        }
    }

    fn workspace_awaiting_create(&self, workspace: &Workspace, cx: &App) -> bool {
        if self.split_launcher_awaiting_launch(workspace, cx) {
            return true;
        }
        // Create can appear in the daemon list before its reply reaches the
        // launching pane. Wait for that pane's ID before importing missing IDs.
        // A pane whose Create reply was lost never receives it, so import instead.
        self.live.keys().any(|pane| {
            self.layout.session(*pane).is_none()
                && !self.outcome_unknown.contains_key(pane)
                && self.layout.file(*pane).is_none()
                && self.pane_workspace(*pane, cx).as_ref() == Some(workspace)
        })
    }

    fn import_missing_workspace_sessions(&mut self, workspace: &Workspace, cx: &App) -> bool {
        if self.workspace_awaiting_create(workspace, cx) {
            return false;
        }
        // S-07: Bot home folders (`<state>/bots/<slug>`) host interactive chats opened via
        // `bot_section` plus background `Group` / `Schedule` / `LookAround` / `Connector` PTYs
        // that must never be auto-imported as raw terminal tabs.
        let is_bot_home_folder = self.sidebar_bots.iter().any(|bot| {
            bot.host == workspace.host
                && Self::bot_folder_on(&workspace.host, bot).as_deref()
                    == Some(workspace.folder.as_path())
        });
        if is_bot_home_folder {
            return false;
        }
        let existing = self.layout.sessions_for_host(&workspace.host);
        let missing: Vec<_> = self
            .sidebar
            .read(cx)
            .live_sessions_in_workspace(&workspace.host, &workspace.folder)
            .into_iter()
            .filter(|session| {
                !existing.contains(session)
                    && !self
                        .workspace_closing
                        .contains(&(workspace.host.clone(), *session))
                    && !self.is_bot_bound_session(&workspace.host, *session, cx)
            })
            .collect();
        if missing.is_empty() {
            return false;
        }
        let mut represented = existing;
        let mut imported = false;
        for session in missing {
            if represented.contains(&session) {
                continue;
            }
            self.layout
                .new_tab_after(self.layout.tabs().len().saturating_sub(1));
            if let Some(pane) = self.layout.focused() {
                self.layout.set_host(pane, workspace.host.clone());
                self.layout.set_session(pane, session);
                self.layout.set_launch(
                    pane,
                    Create {
                        account: None,
                        program: Program::Login,
                        cwd: workspace.folder.as_os_str().as_bytes().to_vec(),
                        cols: pane::SIZE.0,
                        rows: pane::SIZE.1,
                    },
                );
            }
            represented.push(session);
            imported = true;
        }
        imported
    }

    fn startup_pane_settled(&self, pane: PaneId, cx: &App) -> bool {
        let Some(workspace) = self.pane_workspace(pane, cx) else {
            return true;
        };
        if self.workspace_awaiting_create(&workspace, cx) {
            return false;
        }
        let sidebar = self.sidebar.read(cx);
        if !sidebar.host_connected(&workspace.host) || !sidebar.host_has_trees(&workspace.host) {
            return false;
        }
        if workspace.host.is_remote()
            || !sidebar
                .live_sessions_in_workspace(&workspace.host, &workspace.folder)
                .is_empty()
        {
            return true;
        }
        self.layout
            .session(pane)
            .is_none_or(|sid| sidebar.session_on(&workspace.host, sid).is_some())
    }

    pub(super) fn open_saved_workspace(
        &mut self,
        host: HostId,
        folder: &Path,
        cx: &mut Context<Self>,
    ) {
        let cleaned = host
            .is_local()
            .then(|| folder.to_str())
            .flatten()
            .and_then(|s| {
                krill_proto::orchestration::strip_workspace_instance(s).filter(|_| !folder.exists())
            })
            .map(PathBuf::from);
        let folder = cleaned.as_deref().unwrap_or(folder);
        if self.layout_loading {
            self.restore_workspace = Some((host, folder.to_path_buf()));
            return;
        }
        self.dashboard = None;
        self.sync_sidebar_visibility(cx);
        self.close_settings(None, cx);
        let folder = self
            .sidebar
            .read(cx)
            .workspace_for_path_on(&host, folder)
            .unwrap_or_else(|| folder.to_path_buf());
        let workspace = Workspace {
            host: host.clone(),
            folder: folder.clone(),
        };
        if let Some(index) =
            (0..self.layout.tabs().len()).find(|&i| self.tab_contains_workspace(i, &workspace, cx))
        {
            self.launch_host.clone_from(&host);
            self.active_workspace = Some(workspace);
            self.change(true, cx, |l| {
                l.activate(index);
            });
        } else if let Some(session) = self.live_openable_session_for_workspace(&host, &folder, cx) {
            self.launch_host.clone_from(&host);
            self.active_workspace = Some(workspace);
            self.open_session_on(host, session, cx);
        } else {
            self.enter_empty_workspace_on(host, folder, cx);
        }
    }

    /// 숨은 로컬 칸도 재부팅 복원 대상이다. 화면 스트림은 열지 않아 MK-035 예산을 유지한다.
    pub(super) fn restore_hidden_sessions(&mut self, visible: &[PaneId], cx: &mut Context<Self>) {
        // 재부팅 직후엔 앱이 krilld보다 먼저 떠서 이른 재개가 연결 실패로 끝나고 다시 시도되지 않았다
        // (2026-10-28: 앱 기동 뒤 데몬 수신까지 약 8초). 감시 연결이 붙으면(`set_link`) 다시 불린다.
        if self.role != WindowRole::Main || self.link != Link::Up {
            return;
        }
        let Some(target) = self.local_target() else {
            return;
        };
        // 원격 호스트의 SessionId는 로컬과 독립이라, 보이는 로컬 칸만 견준다.
        let visible_sessions: Vec<_> = visible
            .iter()
            .filter(|p| self.layout.host(**p).is_local())
            .filter_map(|p| self.layout.session(*p))
            .collect();
        let candidates: Vec<_> = (0..self.layout.tabs().len())
            .flat_map(|i| self.layout.tab_panes(i))
            .filter(|p| self.layout.host(*p).is_local() && self.layout.file(*p).is_none())
            .filter_map(|p| self.layout.session(p).map(|id| (p, id)))
            .filter(|(p, id)| {
                !visible_sessions.contains(id)
                    && !self.observed_sessions.contains(&(HostId::Local, *id))
                    && !self.workspace_closing.contains(&(HostId::Local, *id))
                    && !self.restore_attempted.contains(id)
                    && !self.is_bot_bound_session(&HostId::Local, *id, cx)
                    && !self.layout.is_bot_pane(*p)
                    && !self.is_bot_home_pane(*p)
                    && !self.restored_chat_panes_awaiting_bot_probe.contains(p)
                    && self.bot_for_pane(*p).is_none()
                    && self
                        .sidebar
                        .read(cx)
                        .session_on(&HostId::Local, *id)
                        .is_none()
            })
            .collect();
        let generation = self.restore_generation;
        for (pane_id, old) in candidates {
            if !self.restoring_sessions.insert(old) {
                continue;
            }
            self.restore_attempted.insert(old);
            let mut launch = self.launch_for(pane_id);
            if let Some(cwd) = self.layout.respawn_cwd(pane_id) {
                super::apply_respawn_cwd(&mut launch.cwd, cwd, false);
            }
            let target = target.clone();
            let creation = Arc::clone(self.creations.entry(pane_id).or_default());
            cx.spawn(async move |this, cx| {
                let got = cx
                    .background_executor()
                    .spawn(async move {
                        if !pane::supports_resume_history(&target)? {
                            return Ok(None);
                        }
                        let (session, created) = pane::ensure_live_session_in(
                            &target,
                            Some(old),
                            &launch,
                        )
                        .inspect_err(|error| {
                            let attempt = pane::StartAttempt {
                                pane: pane_id.get(),
                                wanted_session: Some(old),
                                attempt: 0,
                                remote: false,
                            };
                            pane::record_start_failure("restore_hidden", error, Some(attempt));
                        })?;
                        if created && !close::Creation::publish(&creation, session) {
                            close::send(
                                &krill_app_core::resources::daemon_call_for(Some(target)),
                                session,
                            )?;
                            return Err(std::io::ErrorKind::Interrupted.into());
                        }
                        Ok::<_, std::io::Error>(Some(session))
                    })
                    .await;
                this.update(cx, |this, cx| {
                    this.restoring_sessions.remove(&old);
                    // 재개 요청이 닿았는지 모르면, 보이게 된 칸도 다시 재개하지 않고 아는 세션만 찾는다.
                    let unknown = got.as_ref().is_err_and(pane::is_unknown_outcome);
                    // 재개 요청 전에 끊겼거나(조회 EOF·연결 실패) 구 데몬이었으면 다음 재접속에서 한 번 다시 시도한다.
                    // 같은 Up 상태의 sync마다 다시 시도하면 끊김이 이어질 때 I/O가 쉼 없이 반복된다.
                    // 결과를 모르는 재개, 데몬의 확정 거부(closed 등), 복원 중 닫힌 칸은 다시 시도하지 않는다.
                    let retry = match &got {
                        Ok(found) => found.is_none(),
                        Err(e) => {
                            !unknown
                                && !matches!(
                                    e.kind(),
                                    std::io::ErrorKind::InvalidInput
                                        | std::io::ErrorKind::Interrupted
                                )
                        }
                    };
                    // 시도 중에 재접속이 지나갔으면 그 재접속은 이 칸을 못 봤다. 지금 세대에서 한 번 다시 시도한다.
                    let reconnected = retry && this.restore_generation != generation;
                    if reconnected {
                        this.restore_attempted.remove(&old);
                    } else if retry {
                        this.restore_on_reconnect.insert(old);
                    }
                    if let Err(e) = &got
                        && unknown
                    {
                        this.outcome_unknown
                            .insert(pane_id, super::start_error_text(e));
                    }
                    // 정상 종료(closed)된 세션은 데몬이 재개를 거부하므로 그 워크트리는 계속 숨는다.
                    if (unknown || matches!(got, Ok(Some(_))))
                        && let Some(workspace) = this.pane_workspace(pane_id, cx)
                    {
                        this.sidebar.update(cx, |s, cx| {
                            s.reveal_restored_worktree(workspace.folder, cx);
                        });
                    }
                    let session = match got {
                        Ok(Some(new)) => {
                            this.observed_sessions.insert((HostId::Local, new));
                            if new != old {
                                let _ = this.sidebar.update(cx, |sidebar, cx| {
                                    sidebar.rebind_bot_session(&HostId::Local, old, new, cx)
                                });
                                this.rebind_bot_session_ui(&HostId::Local, old, new);
                                let rebound_panes =
                                    this.layout.rebind_session(&HostId::Local, old, new);
                                if !rebound_panes.is_empty() {
                                    // CHAT-5: Migrate chat logs, drafts, cutoffs, and pending
                                    // prompts so hidden chat tabs never wipe on re-entry.
                                    this.rebind_chat_session(
                                        &HostId::Local,
                                        old,
                                        new,
                                        &rebound_panes,
                                    );
                                    this.on_chat_session_rebound(&HostId::Local, old, new, cx);
                                }
                                for rebound in rebound_panes {
                                    this.drop_stale_pastes_for_pane(rebound, Some(new), cx);
                                    if this
                                        .live
                                        .get(&rebound)
                                        .is_some_and(|l| !l.pane.keep_account_input())
                                        && let Some(rebound_target) = this.target_for_pane(rebound)
                                    {
                                        let task =
                                            Self::spawn_pane(rebound, rebound_target, None, cx);
                                        if let Some(live) = this.live.get_mut(&rebound) {
                                            live.cut();
                                            live.pane.unlink();
                                            live.task = task;
                                            live.error = None;
                                        }
                                    }
                                }
                                this.sync_sidebar_tab_state(cx);
                                this.save();
                            }
                            new
                        }
                        Err(ref e) if pane::is_session_gone(e) => {
                            this.restore_attempted.insert(old);
                            if this.layout.pane_exists(pane_id)
                                && this.layout.session(pane_id) == Some(old)
                            {
                                this.gone_sessions.insert((HostId::Local, old));
                                if this
                                    .sidebar
                                    .read(cx)
                                    .session_on(&HostId::Local, old)
                                    .is_some_and(|s| !s.is_exited())
                                    || this.sidebar.read(cx).is_unread(old)
                                {
                                    this.sidebar.update(cx, |s, cx| {
                                        s.mark_session_exited_on(&HostId::Local, old, cx);
                                    });
                                }
                                if this.sidebar.read(cx).has_source(&HostId::Local) {
                                    this.reconcile_workspace_sessions(cx);
                                }
                            }
                            old
                        }
                        // 실패·구 데몬이면 옛 ID를 유지한다. 선택돼 있었다면 콜드 폴백을 보여준다.
                        _ => old,
                    };
                    if this.layout.visible().iter().any(|p| {
                        this.layout.host(*p).is_local() && this.layout.session(*p) == Some(session)
                    }) {
                        this.sync(cx);
                    }
                    if reconnected {
                        let visible = this.layout.visible();
                        this.restore_hidden_sessions(&visible, cx);
                    }
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }

    pub(super) fn tab_workspace(&self, index: usize, cx: &App) -> Option<Workspace> {
        let selected = self
            .sidebar
            .read(cx)
            .selected_workspace()
            .map(|(host, folder)| Workspace { host, folder });
        if let Some(selected) =
            selected.filter(|workspace| self.tab_contains_workspace(index, workspace, cx))
        {
            return Some(selected);
        }
        // Without an explicit matching selection, split focus alone must not
        // change the workspace shown in the tab bar.
        self.pane_workspace(*self.layout.tab_panes(index).first()?, cx)
    }

    fn tab_contains_workspace(&self, index: usize, workspace: &Workspace, cx: &App) -> bool {
        self.layout
            .tab_panes(index)
            .into_iter()
            .any(|pane| self.pane_workspace(pane, cx).as_ref() == Some(workspace))
    }

    pub(super) fn active_workspace(&self, cx: &App) -> Workspace {
        if self.layout.focused().is_some()
            && let Some(ws) = self.tab_workspace(self.layout.active(), cx)
        {
            return ws;
        }
        if let Some(ws) = self.active_workspace_opt(cx) {
            return ws;
        }
        Workspace {
            host: self.launch_host.clone(),
            folder: self.folder(),
        }
    }

    pub(super) fn is_synthetic_workspace(ws: &Workspace) -> bool {
        ws.folder
            .to_str()
            .is_some_and(|s| s.starts_with("/.krill-group/") || s.starts_with("/.krill-bot/"))
    }

    pub(super) fn is_bot_home_workspace(&self, ws: &Workspace) -> bool {
        self.sidebar_bots.iter().any(|bot| {
            bot.host == ws.host
                && Self::bot_folder_on(&ws.host, bot)
                    .is_some_and(|f| krill_proto::path::equivalent(&f, &ws.folder))
        })
    }

    /// 명시적인 워크스페이스 컨텍스트(활성 탭의 명시 워크스페이스 -> `self.active_workspace` -> 사이드바 선택).
    /// 기본 빈 시작 탭(launch/session/file 없음)이나 삭제된 봇·그룹에서는 `None`을 반환한다.
    pub(super) fn active_workspace_opt(&self, cx: &App) -> Option<Workspace> {
        if self.layout.focused().is_some() {
            return self
                .explicit_tab_workspace(self.layout.active(), cx)
                .or_else(|| self.active_workspace.clone())
                .or_else(|| {
                    self.sidebar
                        .read(cx)
                        .selected_workspace()
                        .map(|(host, folder)| Workspace { host, folder })
                });
        }
        self.active_workspace.clone().or_else(|| {
            self.sidebar
                .read(cx)
                .selected_workspace()
                .map(|(host, folder)| Workspace { host, folder })
        })
    }

    /// 프로젝트/워크트리/폴더 기준 활성 워크스페이스(그룹·봇 홈 제외).
    pub(super) fn active_project_workspace_opt(&self, cx: &App) -> Option<Workspace> {
        self.active_workspace_opt(cx)
            .filter(|ws| !Self::is_synthetic_workspace(ws) && !self.is_bot_home_workspace(ws))
    }

    pub(super) fn explicit_tab_workspace(&self, index: usize, cx: &App) -> Option<Workspace> {
        let selected = self
            .sidebar
            .read(cx)
            .selected_workspace()
            .map(|(host, folder)| Workspace { host, folder });
        if let Some(selected) = selected.filter(|workspace| {
            self.layout
                .tab_panes(index)
                .into_iter()
                .any(|pane| self.explicit_pane_workspace(pane, cx).as_ref() == Some(workspace))
        }) {
            return Some(selected);
        }
        self.explicit_pane_workspace(*self.layout.tab_panes(index).first()?, cx)
    }

    pub(super) fn explicit_pane_workspace(&self, pane: PaneId, cx: &App) -> Option<Workspace> {
        if !self.layout.pane_exists(pane) {
            return None;
        }
        let host = self.layout.host(pane).clone();
        if let Some(target) = self.layout.group_pane(pane) {
            return Some(Workspace {
                host,
                folder: PathBuf::from(format!("/.krill-group/{}", target.group_id)),
            });
        }
        if let Some(bot) = self.bot_for_pane(pane)
            && let Some(folder) = self.bot_folder(bot)
        {
            return Some(Workspace { host, folder });
        }
        if self.layout.is_bot_pane(pane) {
            let tag = self.layout.session(pane).map_or_else(
                || format!("pane-{pane:?}"),
                |sid| format!("session-{}", sid.0),
            );
            return Some(Workspace {
                host,
                folder: PathBuf::from(format!("/.krill-bot/{tag}")),
            });
        }
        let folder = self
            .layout
            .launch(pane)
            .filter(|launch| !launch.cwd.is_empty())
            .map(|launch| PathBuf::from(std::ffi::OsString::from_vec(launch.cwd.clone())))
            .or_else(|| {
                self.layout
                    .session(pane)
                    .and_then(|sid| self.sidebar.read(cx).folder_on(&host, sid))
                    .map(ToOwned::to_owned)
            })
            .or_else(|| {
                self.layout
                    .file(pane)
                    .and_then(|file| self.sidebar.read(cx).workspace_for_path_on(&host, file))
            })?;
        let folder = self
            .sidebar
            .read(cx)
            .workspace_for_path_on(&host, &folder)
            .unwrap_or(folder);
        Some(Workspace { host, folder })
    }

    pub(super) fn pane_workspace(&self, pane: PaneId, cx: &App) -> Option<Workspace> {
        if let Some(explicit) = self.explicit_pane_workspace(pane, cx) {
            return Some(explicit);
        }
        if !self.layout.pane_exists(pane) {
            return None;
        }
        let host = self.layout.host(pane).clone();
        let folder = PathBuf::from(std::ffi::OsString::from_vec(self.launch_for(pane).cwd));
        let folder = self
            .sidebar
            .read(cx)
            .workspace_for_path_on(&host, &folder)
            .unwrap_or(folder);
        Some(Workspace { host, folder })
    }

    fn live_openable_session_for_workspace(
        &self,
        host: &HostId,
        folder: &Path,
        cx: &App,
    ) -> Option<krill_proto::SessionId> {
        let sidebar = self.sidebar.read(cx);
        if let Some(session) = sidebar.session_for_workspace(host, folder)
            && !self.workspace_closing.contains(&(host.clone(), session))
            && !self.is_bot_bound_session(host, session, cx)
        {
            return Some(session);
        }
        sidebar
            .live_sessions_in_workspace(host, folder)
            .into_iter()
            .find(|&session| {
                !self.workspace_closing.contains(&(host.clone(), session))
                    && !self.is_bot_bound_session(host, session, cx)
            })
    }

    pub(super) fn enter_empty_workspace_on(
        &mut self,
        host: HostId,
        folder: PathBuf,
        cx: &mut Context<Self>,
    ) {
        self.dashboard = None;
        self.sync_sidebar_visibility(cx);
        self.close_settings(None, cx);
        let ws = Workspace {
            host: host.clone(),
            folder: folder.clone(),
        };
        self.launch_host.clone_from(&host);
        self.active_workspace = Some(ws);
        self.last_synced_selection = Some((host.clone(), folder.clone()));
        self.sidebar
            .update(cx, |s, cx| s.select_workspace(Some((host, folder)), cx));
        if self.layout.focused().is_some() {
            self.change(true, cx, Layout::deactivate);
        } else {
            self.sync_empty_workspace_chrome(cx);
        }
    }

    pub(super) fn sync_empty_workspace_chrome(&mut self, cx: &mut Context<Self>) {
        if let Some(ws) = self.active_project_workspace_opt(cx) {
            self.launch_host.clone_from(&ws.host);
            self.last_synced_selection = Some((ws.host.clone(), ws.folder.clone()));
            self.sidebar.update(cx, |s, cx| {
                s.select_workspace(Some((ws.host, ws.folder)), cx);
            });
            self.sync_diff_workspace(cx);
        } else {
            let _ = self.sync_history_host(cx);
        }
        cx.notify();
    }

    pub(super) fn handle_removed_workspaces(
        &mut self,
        host: &HostId,
        paths: &[PathBuf],
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let matches_removed = |ws: &Workspace| {
            &ws.host == host
                && paths
                    .iter()
                    .any(|p| krill_proto::path::equivalent(&ws.folder, p))
        };
        if self.active_workspace.as_ref().is_some_and(matches_removed) {
            self.active_workspace = None;
        }
        if self.last_synced_selection.as_ref().is_some_and(|(h, f)| {
            h == host && paths.iter().any(|p| krill_proto::path::equivalent(f, p))
        }) {
            self.last_synced_selection = None;
        }
        let matching_panes: Vec<PaneId> = (0..self.layout.tabs().len())
            .flat_map(|i| self.layout.tab_panes(i))
            .filter(|&pane| {
                self.explicit_pane_workspace(pane, cx)
                    .as_ref()
                    .is_some_and(matches_removed)
            })
            .collect();
        if matching_panes.is_empty() {
            cx.notify();
        } else {
            self.close_with_policy_clearing_workspace(
                close::Policy::Preserve,
                false,
                cx,
                |layout| {
                    for index in (0..layout.tabs().len()).rev() {
                        for pane in layout.tab_panes(index) {
                            if matching_panes.contains(&pane) {
                                layout.activate(index);
                                layout.focus(pane);
                                layout.close_pane();
                            }
                        }
                    }
                },
            );
        }
    }

    pub(super) fn open_workspace_on(
        &mut self,
        host: HostId,
        folder: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let folder = self
            .sidebar
            .read(cx)
            .workspace_for_path_on(&host, &folder)
            .unwrap_or(folder);
        let workspace = Workspace {
            host: host.clone(),
            folder: folder.clone(),
        };
        self.launch_host = host.clone();
        let target = self.layout.mru_order().into_iter().find(|&index| {
            self.tab_workspace(index, cx).is_some_and(|w| {
                w.host == host && krill_proto::path::equivalent(&w.folder, &folder)
            })
        });
        if let Some(index) = target {
            self.dashboard = None;
            self.close_settings(None, cx);
            self.launch_host = host;
            self.active_workspace = Some(workspace);
            self.change(true, cx, |l| l.activate(index));
            return;
        }
        if let Some(session) = self.live_openable_session_for_workspace(&host, &folder, cx) {
            self.active_workspace = Some(workspace);
            self.open_session_on(host, session, cx);
        } else {
            self.enter_empty_workspace_on(host, folder, cx);
        }
    }

    pub(super) fn workspace_tabs(&self, cx: &App) -> Vec<usize> {
        self.tabs_in_workspace(self.layout.active(), cx)
    }

    pub(super) fn tabs_in_workspace(&self, index: usize, cx: &App) -> Vec<usize> {
        let Some(workspace) = self.tab_workspace(index, cx) else {
            return Vec::new();
        };
        (0..self.layout.tabs().len())
            .filter(|&i| self.tab_contains_workspace(i, &workspace, cx))
            .collect()
    }

    pub(super) fn cycle_workspace_tab(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.cycle_workspace_tab_matching(delta, None, cx);
    }

    pub(super) fn cycle_workspace_tab_matching(
        &mut self,
        delta: isize,
        editor: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        let tabs: Vec<_> = self
            .workspace_tabs(cx)
            .into_iter()
            .filter(|&i| editor.is_none_or(|editor| self.layout.is_editor_tab(i) == editor))
            .collect();
        if tabs.is_empty() {
            return;
        }
        if let Some(pos) = tabs.iter().position(|&i| i == self.layout.active()) {
            let next = (pos.cast_signed() + delta)
                .rem_euclid(tabs.len().cast_signed())
                .cast_unsigned();
            self.change(true, cx, |l| l.activate(tabs[next]));
        } else {
            let active = self.layout.active();
            let next = if delta > 0 {
                tabs.iter().find(|&&i| i > active).or_else(|| tabs.first())
            } else {
                tabs.iter()
                    .rev()
                    .find(|&&i| i < active)
                    .or_else(|| tabs.last())
            };
            if let Some(&next) = next {
                self.change(true, cx, |l| l.activate(next));
            }
        }
    }

    fn workspace_tab_labels_fingerprint(&self, cx: &App) -> u64 {
        use std::hash::{Hash as _, Hasher as _};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        std::mem::discriminant(&self.language).hash(&mut h);
        self.layout.active().hash(&mut h);
        self.layout.focused().hash(&mut h);
        if let Some(ws) = &self.active_workspace {
            ws.host.hash(&mut h);
            ws.folder.hash(&mut h);
        }
        let sidebar = self.sidebar.read(cx);
        sidebar.selected_workspace().hash(&mut h);
        self.agents.as_ref().map(|a| a.profiles.len()).hash(&mut h);
        if let Some(agents) = &self.agents {
            for profile in &agents.profiles {
                profile.id.hash(&mut h);
                profile.name.hash(&mut h);
            }
        }
        self.sidebar_bots.len().hash(&mut h);
        for bot in &self.sidebar_bots {
            bot.host.hash(&mut h);
            bot.id.hash(&mut h);
            bot.name.hash(&mut h);
            bot.sessions.len().hash(&mut h);
            for s in &bot.sessions {
                s.session_id.hash(&mut h);
                s.label.hash(&mut h);
                s.live.hash(&mut h);
                s.link_id.hash(&mut h);
                std::mem::discriminant(&s.kind).hash(&mut h);
            }
        }
        self.sidebar_groups.len().hash(&mut h);
        for g in &self.sidebar_groups {
            g.host.hash(&mut h);
            g.group.id.hash(&mut h);
            g.group.name.hash(&mut h);
        }
        let tabs = self.layout.tabs();
        tabs.len().hash(&mut h);
        for (i, tab) in tabs.iter().enumerate() {
            tab.focused.hash(&mut h);
            self.layout.tab_title(i).hash(&mut h);
            let panes = self.layout.tab_panes(i);
            panes.len().hash(&mut h);
            for pane in panes {
                pane.hash(&mut h);
                let host = self.layout.host(pane);
                host.hash(&mut h);
                let session = self.layout.session(pane);
                session.hash(&mut h);
                self.layout.file(pane).hash(&mut h);
                self.layout.is_bot_pane(pane).hash(&mut h);
                self.layout
                    .group_pane(pane)
                    .map(|g| &g.group_id)
                    .hash(&mut h);
                if let Some(launch) = self.layout.launch(pane) {
                    launch.cwd.hash(&mut h);
                    std::mem::discriminant(&launch.program).hash(&mut h);
                    if let Program::Agent { id } = &launch.program {
                        id.hash(&mut h);
                    }
                }
                self.titles.get(&pane).hash(&mut h);
                self.split_launchers
                    .get(&pane)
                    .map(|l| &l.bot_id)
                    .hash(&mut h);
                if let Some(sid) = session {
                    sidebar.folder_on(host, sid).hash(&mut h);
                    if let Some(sess) = sidebar.session_on(host, sid) {
                        sess.cwd.hash(&mut h);
                        sess.worktree.hash(&mut h);
                        sess.status.title.hash(&mut h);
                        sess.status.agent.hash(&mut h);
                        sess.status.foreground.hash(&mut h);
                    }
                }
            }
        }
        h.finish()
    }

    /// 전체 인덱스를 유지해 닫기·드래그 등 기존 액션과 같은 탭을 가리킨다.
    /// 매 렌더마다 전체 탭 × 패인 × 워크스페이스 스캔을 반복하지 않도록 입력 지문으로 메모이즈한다.
    pub(super) fn workspace_tab_labels(&self, cx: &App) -> Vec<(usize, String)> {
        let sig = self.workspace_tab_labels_fingerprint(cx);
        if let Some((cached_sig, cached)) = self.workspace_tab_labels_cache.borrow().as_ref()
            && *cached_sig == sig
        {
            return cached.clone();
        }
        #[cfg(test)]
        self.workspace_tab_labels_computations.set(
            self.workspace_tab_labels_computations
                .get()
                .saturating_add(1),
        );
        let indices = self.workspace_tabs(cx);
        let mut labels: Vec<_> = indices
            .iter()
            .map(|&i| self.tab_display_label(i, cx))
            .collect();
        tabs::number_duplicates(&mut labels);
        let result: Vec<(usize, String)> = indices.into_iter().zip(labels).collect();
        *self.workspace_tab_labels_cache.borrow_mut() = Some((sig, result.clone()));
        result
    }

    /// Hash of the active tab and last rendered `(tab_index, label)` list from the memoized cache.
    pub(super) fn tab_bar_labels_hash(&self) -> u64 {
        use std::hash::{Hash as _, Hasher as _};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.layout.active().hash(&mut h);
        if let Some((_, labels)) = self.workspace_tab_labels_cache.borrow().as_ref() {
            labels.hash(&mut h);
        }
        h.finish()
    }

    pub(super) fn close_workspace_tabs(
        &mut self,
        mut closing: Vec<usize>,
        prefer: usize,
        cx: &mut Context<Self>,
    ) {
        closing.sort_unstable();
        closing.dedup();
        let target_index = closing.first().copied().unwrap_or(prefer);
        let target_tabs = self.tabs_in_workspace(target_index, cx);
        let explicit_focus = if !closing.contains(&prefer)
            && prefer != self.layout.active()
            && target_tabs.contains(&prefer)
        {
            self.layout.tabs().get(prefer).map(|t| t.focused)
        } else {
            None
        };
        for &i in &closing {
            self.record_closed_tab(i, cx);
        }
        self.close_with_policy_and_focus(close::Policy::Terminate, explicit_focus, true, cx, |l| {
            for i in closing.into_iter().rev() {
                l.close_tab(i);
            }
        });
    }
}

#[cfg(all(test, unix))]
mod restore_hidden_and_cache_tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use gpui::TestAppContext;
    use krill_app_core::hosts::HostId;
    use krill_app_core::sidebar::{Snapshot, Source};
    use krill_proto::SessionId;
    use krill_proto::bots::{
        BotConfig, BotEngineMode, BotId, BotSessionKind, BotSessionLifecycle, BotSessionSummary,
    };

    use crate::shell::Link;
    use crate::shell::tests::{open, state_path};

    struct StaticSource(Snapshot);
    impl Source for StaticSource {
        fn fetch(&self) -> std::io::Result<Snapshot> {
            Ok(self.0.clone())
        }
    }

    #[gpui::test]
    fn restore_hidden_skips_bot_and_unprobed_panes_and_prunes_dead_hidden_side_chat(
        cx: &mut TestAppContext,
    ) {
        let (view, cx) = open(cx, state_path("restore-hidden-skips-bot-panes"));
        let bot_id = BotId::new("bot-8").unwrap();
        let home_sid = SessionId(43082);
        let dead_side_sid = SessionId(43108);
        let unprobed_sid = SessionId(43109);

        let (home_pane, dead_side_pane, unprobed_pane) = view.update(cx, |s, cx| {
            s.link = Link::Up;
            s.paths = Some(krill_proto::daemon::Paths {
                socket: std::env::temp_dir().join("krill-nonexistent-restore-hidden.sock"),
                holder: std::path::PathBuf::from("/bin/echo"),
                krilld: std::path::PathBuf::from("/bin/echo"),
            });
            // Tab 0 stays active/visible.
            // Tab 1: hidden bot home pane (`is_bot_pane=true`, `AtRest`)
            s.layout.new_tab();
            let home_pane = s.layout.focused().unwrap();
            s.layout.set_session(home_pane, home_sid);
            s.layout.set_bot_pane(home_pane, true);
            // Tab 2: hidden dead bot side-chat pane (`is_bot_pane=true`)
            s.layout.new_tab();
            let dead_side_pane = s.layout.focused().unwrap();
            s.layout.set_session(dead_side_pane, dead_side_sid);
            s.layout.set_bot_pane(dead_side_pane, true);
            // Tab 3: hidden unprobed chat pane awaiting bot probe
            s.layout.new_tab();
            let unprobed_pane = s.layout.focused().unwrap();
            s.layout.set_session(unprobed_pane, unprobed_sid);
            s.restored_chat_panes_awaiting_bot_probe
                .insert(unprobed_pane);
            // Switch back to Tab 0 so Tabs 1..3 are hidden.
            s.layout.activate(0);

            let visible = s.layout.visible();
            s.restore_hidden_sessions(&visible, cx);
            assert!(
                !s.restore_attempted.contains(&home_sid),
                "restore_hidden must skip persisted bot pane (Home AtRest)"
            );
            assert!(
                !s.restore_attempted.contains(&dead_side_sid),
                "restore_hidden must skip persisted dead bot pane"
            );
            assert!(
                !s.restore_attempted.contains(&unprobed_sid),
                "restore_hidden must skip unprobed chat panes awaiting bot probe"
            );
            (home_pane, dead_side_pane, unprobed_pane)
        });

        // Once local bots are loaded and cleanly probed, dead hidden side-chat panes are prunable
        // while Home AtRest panes stay protected.
        view.update(cx, |s, cx| {
            s.sidebar.update(cx, |sb, cx| {
                sb.connect_source(
                    Arc::new(StaticSource(Snapshot {
                        sessions: Vec::new(),
                        trees: BTreeMap::new(),
                    })),
                    cx,
                );
            });
            s.bot_ui.loaded = true;
            let host_state = s.bot_ui.hosts.entry(HostId::Local).or_default();
            host_state.probed = true;
            host_state.last_error = None;
            host_state.unsupported = None;
            let sessions = vec![
                BotSessionSummary {
                    session_id: home_sid,
                    bot_id: bot_id.clone(),
                    link_id: None,
                    pid: 0,
                    live: false,
                    working: false,
                    label: "Krill".into(),
                    created_at_ms: 1_000,
                    kind: BotSessionKind::Home,
                    last_error: None,
                    last_message: None,
                    last_activity_at_ms: 0,
                    engine_mode: BotEngineMode::Structured,
                    lifecycle: BotSessionLifecycle::AtRest,
                    active_agent_id: None,
                    staged_agent_id: None,
                },
                BotSessionSummary {
                    session_id: dead_side_sid,
                    bot_id: bot_id.clone(),
                    link_id: None,
                    pid: 0,
                    live: false,
                    working: false,
                    label: "Old Side Chat".into(),
                    created_at_ms: 1_000,
                    kind: BotSessionKind::Chat,
                    last_error: None,
                    last_message: None,
                    last_activity_at_ms: 0,
                    engine_mode: BotEngineMode::Structured,
                    lifecycle: BotSessionLifecycle::Closed,
                    active_agent_id: None,
                    staged_agent_id: None,
                },
            ];
            let cfg = BotConfig::new(bot_id, "Krill", "claude", 1_000).unwrap();
            let mut bot_row =
                krill_bots_ui::bots::rpc::sidebar_snapshot(&[cfg], &[], &[], &sessions)
                    .bots
                    .remove(0);
            bot_row.sessions = sessions;
            s.sidebar_bots = vec![bot_row];

            assert!(
                s.blocks_session_prune(home_pane, &HostId::Local, home_sid, cx),
                "Home AtRest bot pane must remain protected from prune"
            );
            assert!(
                !s.blocks_session_prune(dead_side_pane, &HostId::Local, dead_side_sid, cx),
                "hidden dead bot side-chat pane must be prunable once local bots are probed"
            );
            s.reconcile_restored_bot_panes_after_probe(cx);
            assert!(
                s.layout.pane_exists(home_pane),
                "Home AtRest bot pane must survive reconcile_restored_bot_panes_after_probe"
            );
            assert!(
                !s.layout.pane_exists(dead_side_pane),
                "hidden dead bot side-chat pane must be pruned after probe"
            );
            assert!(
                s.layout.pane_exists(unprobed_pane),
                "non-bot unprobed pane must not be pruned as a dead bot pane"
            );
        });
    }

    #[gpui::test]
    fn workspace_tab_labels_memoizes_and_invalidates_on_title_change(cx: &mut TestAppContext) {
        let (view, cx) = open(cx, state_path("workspace-tab-labels-cache"));
        view.update(cx, |s, cx| {
            *s.workspace_tab_labels_cache.borrow_mut() = None;
            s.workspace_tab_labels_computations.set(0);
            let first = s.workspace_tab_labels(cx);
            let second = s.workspace_tab_labels(cx);
            assert_eq!(first, second);
            assert_eq!(
                s.workspace_tab_labels_computations.get(),
                1,
                "repeated workspace_tab_labels calls with unchanged state must hit cache"
            );

            let pane = s.layout.focused().unwrap();
            s.titles.insert(pane, "renamed-shell".into());
            let third = s.workspace_tab_labels(cx);
            assert_eq!(
                s.workspace_tab_labels_computations.get(),
                2,
                "pane title change must invalidate workspace_tab_labels cache"
            );
            assert!(
                third.iter().any(|(_, label)| label == "renamed-shell"),
                "updated title must appear in cached labels: {third:?}"
            );
        });
    }
}
