//! 명시적인 칸·탭 닫기만 데몬 세션을 종료한다. 탭 전환·창 종료는 연결만 놓는다.

use krill_proto::control::{Failure, Reply, Request};

use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Policy {
    Preserve,
    Terminate,
}

/// Create가 UI의 칸 제거보다 늦게 끝나는 경우에도 종료 의도를 전달한다.
#[derive(Default)]
pub(super) struct Creation {
    closed: bool,
    session: Option<krill_proto::SessionId>,
}

impl Creation {
    pub(super) fn publish(state: &std::sync::Mutex<Self>, session: krill_proto::SessionId) -> bool {
        let mut state = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.closed {
            return false;
        }
        state.session = Some(session);
        true
    }

    /// 닫히지 않은 생성이 발행한 세션 ID. Create가 끝난 뒤 숨겨져 `settled`가 취소된 칸은 다시 보일 때 이 ID로
    /// 같은 세션에 붙는다 — 레이아웃에 ID가 없다고 두 번째 PTY를 만들지 않는다(APP-RUNTIME-001).
    pub(super) fn published(state: &std::sync::Mutex<Self>) -> Option<krill_proto::SessionId> {
        let state = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.closed { None } else { state.session }
    }

    fn close(&mut self) -> Option<krill_proto::SessionId> {
        self.closed = true;
        self.session.take()
    }
}

pub(super) fn send(
    call: &krill_app_core::resources::Call,
    session: krill_proto::SessionId,
) -> std::io::Result<()> {
    match call(&Request::Close { session })? {
        Reply::Closed | Reply::Failed(Failure::NoSession) => Ok(()),
        Reply::Failed(f) => Err(std::io::Error::other(f.to_string())),
        _ => Err(std::io::ErrorKind::InvalidData.into()),
    }
}

impl Shell {
    /// Returns whether `(host, session)` is bound to a bot (Home Chat, secondary chat, or
    /// cached bot session). Closing a tab/pane for a bound bot session detaches the UI pane
    /// without sending `Request::Close` so `krilld` preserves the live bot session (`DAEMON-5`);
    /// explicit `delete_bot_chat_on` / `StopBotSession` / `ResetBotChat` / `DeleteBot` still
    /// terminate sessions through Bot RPC.
    pub(super) fn is_bot_bound_session(
        &self,
        host: &krill_app_core::hosts::HostId,
        session: krill_proto::SessionId,
        cx: &gpui::App,
    ) -> bool {
        self.sidebar_bots
            .iter()
            .any(|b| &b.host == host && b.sessions.iter().any(|s| s.session_id == session))
            || self
                .sidebar
                .read(cx)
                .bot_session_meta_on(host, session)
                .is_some()
            || self.chat.cached_bots.contains_key(&(host.clone(), session))
    }

    pub(super) fn close_layout(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Layout)) {
        self.close_with_policy(Policy::Terminate, cx, f);
    }

    /// 보이던 워크스페이스의 탭이 모두 닫히면 다른 워크스페이스로 넘어가지 않고 빈 화면으로 남는다(Orca 패리티).
    /// 4가지 불변식을 모든 닫기 경로에서 강제한다:
    /// (a) 비활성 상태(`before_focused == None`)에서 백그라운드 칸이 닫혀도 다른 프로젝트 탭을 활성화하지 않는다.
    /// (b) `before_focused`가 살아남으면 그 탭과 칸을 그대로 복원한다.
    /// (c) `before_focused`가 닫히면 같은 워크스페이스 내 생존 탭(분할 형제 -> MRU -> 오른쪽 -> 왼쪽)만 고른다.
    /// (d) 같은 워크스페이스에 남은 탭이 0개면 `layout.deactivate()`하고 `active_workspace`를 유지한다.
    pub(super) fn close_with_policy(
        &mut self,
        policy: Policy,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Layout),
    ) {
        self.close_with_policy_inner(policy, None, true, false, cx, f);
    }

    pub(super) fn close_with_policy_and_focus(
        &mut self,
        policy: Policy,
        explicit_focus: Option<PaneId>,
        close_overlays: bool,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Layout),
    ) {
        self.close_with_policy_inner(policy, explicit_focus, close_overlays, false, cx, f);
    }

    pub(super) fn close_with_policy_clearing_workspace(
        &mut self,
        policy: Policy,
        close_overlays: bool,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Layout),
    ) {
        self.close_with_policy_inner(policy, None, close_overlays, true, cx, f);
    }

    fn close_with_policy_inner(
        &mut self,
        policy: Policy,
        explicit_focus: Option<PaneId>,
        close_overlays: bool,
        clear_workspace_if_emptied: bool,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Layout),
    ) {
        let before_focused = self.layout.focused();
        let before_active = self.layout.active();
        let before_explicit_ws = before_focused
            .and_then(|_| self.explicit_tab_workspace(before_active, cx))
            .or_else(|| self.active_workspace.clone());
        let before_ws_tabs = if before_focused.is_some() {
            self.tabs_in_workspace(before_active, cx)
        } else {
            Vec::new()
        };
        let mut fallback_candidates: Vec<PaneId> = Vec::new();
        if let Some(prev) = before_focused {
            if let Some(tab_idx) = self.layout.tab_of_pane(prev) {
                for pane in self.layout.tab_panes(tab_idx) {
                    if pane != prev && !fallback_candidates.contains(&pane) {
                        fallback_candidates.push(pane);
                    }
                }
            }
            let ordered_tabs = self
                .layout
                .mru_order()
                .into_iter()
                .filter(|i| before_ws_tabs.contains(i))
                .chain(
                    before_ws_tabs
                        .iter()
                        .copied()
                        .filter(|&i| i > before_active),
                )
                .chain(
                    before_ws_tabs
                        .iter()
                        .rev()
                        .copied()
                        .filter(|&i| i < before_active),
                );
            for tab_idx in ordered_tabs {
                if let Some(tab) = self.layout.tabs().get(tab_idx) {
                    if !fallback_candidates.contains(&tab.focused) {
                        fallback_candidates.push(tab.focused);
                    }
                    for pane in self.layout.tab_panes(tab_idx) {
                        if !fallback_candidates.contains(&pane) {
                            fallback_candidates.push(pane);
                        }
                    }
                }
            }
        }
        let mut emptied_before_workspace = false;
        self.change_with_policy_options(true, policy, close_overlays, cx, |layout| {
            f(layout);
            if let Some(target) = explicit_focus
                && let Some(tab_idx) = layout.tab_of_pane(target)
            {
                layout.activate(tab_idx);
                layout.focus(target);
                return;
            }
            let Some(prev) = before_focused else {
                layout.deactivate();
                return;
            };
            if let Some(tab_idx) = layout.tab_of_pane(prev) {
                layout.activate(tab_idx);
                layout.focus(prev);
                return;
            }
            if let Some(next) = fallback_candidates
                .iter()
                .copied()
                .find(|pane| layout.pane_exists(*pane))
                && let Some(tab_idx) = layout.tab_of_pane(next)
            {
                layout.activate(tab_idx);
                layout.focus(next);
                return;
            }
            layout.deactivate();
            emptied_before_workspace = true;
        });
        if emptied_before_workspace {
            if clear_workspace_if_emptied {
                self.active_workspace = None;
                self.sidebar
                    .update(cx, |s, cx| s.select_workspace(None, cx));
            } else {
                self.active_workspace = before_explicit_ws;
            }
            self.sync_empty_workspace_chrome(cx);
        }
    }

    /// 미저장 파일 확인이 끝나 실제로 제거된 칸만 종료한다. 같은 세션을 보는 다른 칸은 보존한다.
    pub(super) fn close_removed_sessions(&mut self, before: &Layout, cx: &mut Context<Self>) {
        let mut closing = Vec::new();
        let mut contended = Vec::new();
        for index in 0..before.tabs().len() {
            for pane in before.tab_panes(index) {
                if self.layout.pane_exists(pane) {
                    continue;
                }
                let host = before.host(pane).clone();
                if before
                    .session(pane)
                    .is_some_and(|session| self.layout.sessions_for_host(&host).contains(&session))
                {
                    continue;
                }
                let pending = self
                    .live
                    .get(&pane)
                    .map(|live| &live.creation)
                    .or_else(|| self.creations.get(&pane))
                    .and_then(|creation| match creation.try_lock() {
                        Ok(mut state) => state.close(),
                        Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner().close(),
                        Err(std::sync::TryLockError::WouldBlock) => {
                            contended.push((host.clone(), Arc::clone(creation)));
                            None
                        }
                    });
                for session in before.session(pane).into_iter().chain(pending) {
                    if self.layout.sessions_for_host(&host).contains(&session)
                        || closing.contains(&(host.clone(), session))
                        || self.is_bot_bound_session(&host, session, cx)
                    {
                        continue;
                    }
                    closing.push((host.clone(), session));
                }
            }
        }
        for (host, creation) in contended {
            let call = self
                .target_for_host(&host)
                .map(|target| krill_app_core::resources::daemon_call_for(Some(target)));
            #[cfg(test)]
            let call = self.close_call.clone().or(call);
            let mut remaining = self.layout.sessions_for_host(&host);
            remaining.extend(
                closing
                    .iter()
                    .filter(|(closing_host, _)| *closing_host == host)
                    .map(|(_, session)| *session),
            );
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        // A create in flight owns this short critical section. Wait
                        // off-thread and retain cleanup even when the view is gone.
                        let session = creation
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .close();
                        if let Some(session) =
                            session.filter(|session| !remaining.contains(session))
                        {
                            let call = call.ok_or_else(|| {
                                std::io::Error::new(
                                    std::io::ErrorKind::NotConnected,
                                    "daemon unavailable for pending close",
                                )
                            })?;
                            send(&call, session)?;
                        }
                        Ok::<_, std::io::Error>(())
                    })
                    .await;
                this.update(cx, |this, cx| {
                    if let Err(error) = result {
                        tracing::warn!(error = %error, "pending session close failed");
                        this.notice = Some(text::SESSION_CLOSE_FAILED.get().to_owned());
                    }
                    this.refresh_detached(cx);
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        for (host, session) in closing {
            self.close_daemon_session(&host, session, cx);
        }
    }

    pub(super) fn close_daemon_session(
        &mut self,
        host: &krill_app_core::hosts::HostId,
        session: krill_proto::SessionId,
        cx: &mut Context<Self>,
    ) {
        // Also cover a Create result published before the pane received its ID, and retain
        // while disconnected so stale offline snapshots cannot resurrect the closed tab until
        // the host reconnects or the user explicitly reopens the session.
        self.workspace_closing.insert((host.clone(), session));
        let call = self
            .target_for_host(host)
            .map(|target| krill_app_core::resources::daemon_call_for(Some(target)));
        #[cfg(test)]
        let call = self.close_call.clone().or(call);
        let Some(call) = call else {
            self.notice = Some(text::DAEMON_FAILED.get().to_owned());
            cx.notify();
            return;
        };
        let host = host.clone();
        cx.spawn(async move |this, cx| {
            if cx.update(|cx| super::session_shown(&host, session, cx)) {
                this.update(cx, |this, _| {
                    this.workspace_closing.remove(&(host, session));
                })
                .ok();
                return;
            }
            let bg = cx.background_executor().clone();
            let timer = bg.clone();
            let result = bg
                .spawn(async move {
                    send(&call, session)?;
                    // Closed는 종료 요청의 수락이다. 실제 목록에서 빠진 뒤 UI를 갱신한다.
                    let deadline = Instant::now() + Duration::from_secs(10);
                    loop {
                        match call(&Request::List)? {
                            Reply::Sessions(sessions)
                                if !sessions.iter().any(|s| s.session == session) =>
                            {
                                return Ok(());
                            }
                            Reply::Sessions(_) => {}
                            Reply::Failed(f) => return Err(std::io::Error::other(f.to_string())),
                            _ => return Err(std::io::ErrorKind::InvalidData.into()),
                        }
                        if Instant::now() >= deadline {
                            return Err(std::io::ErrorKind::TimedOut.into());
                        }
                        timer.timer(Duration::from_millis(100)).await;
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                if let Err(error) = result {
                    tracing::warn!(
                        host = %host,
                        session = session.0,
                        error = %error,
                        "daemon session close failed"
                    );
                    this.workspace_closing.remove(&(host.clone(), session));
                    this.notice = Some(text::SESSION_CLOSE_FAILED.get().to_owned());
                }
                this.refresh_detached(cx);
                this.sidebar.update(cx, |s, cx| s.refresh_host(&host, cx));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 세션 종료 후 재연결 루프가 같은 칸에 새 셸을 만들지 않도록 열린 칸도 제거한다.
    pub(super) fn close_sidebar_session(
        &mut self,
        host: &krill_app_core::hosts::HostId,
        session: krill_proto::SessionId,
        cx: &mut Context<Self>,
    ) {
        if !self.layout.sessions_for_host(host).contains(&session) {
            self.close_daemon_session(host, session, cx);
            return;
        }
        self.close_session_panes(host, session, Policy::Terminate, cx);
    }

    /// 같은 호스트·세션을 표시하는 모든 칸을 닫고 다른 세션의 포커스는 유지한다.
    pub(super) fn close_session_panes(
        &mut self,
        host: &krill_app_core::hosts::HostId,
        session: krill_proto::SessionId,
        policy: Policy,
        cx: &mut Context<Self>,
    ) {
        self.close_session_panes_with_overlays(host, session, policy, true, cx);
    }

    pub(super) fn close_session_panes_with_overlays(
        &mut self,
        host: &krill_app_core::hosts::HostId,
        session: krill_proto::SessionId,
        policy: Policy,
        close_overlays: bool,
        cx: &mut Context<Self>,
    ) {
        self.close_with_policy_and_focus(policy, None, close_overlays, cx, |layout| {
            for index in (0..layout.tabs().len()).rev() {
                for pane in layout.tab_panes(index) {
                    if layout.host(pane) == host && layout.session(pane) == Some(session) {
                        layout.activate(index);
                        layout.focus(pane);
                        layout.close_pane();
                    }
                }
            }
        });
    }
}

#[cfg(all(test, unix))]
mod tests;
