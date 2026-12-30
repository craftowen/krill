use super::*;

impl Shell {
    /// An open modal suspends terminal input without closing sessions.
    pub(super) fn page_open(&self) -> bool {
        self.modal.is_some()
    }

    pub(super) fn settings(&self) -> Option<&gpui::Entity<krill_app_core::settings::SettingsView>> {
        match &self.modal {
            Some(Modal::Settings(view)) => Some(view),
            _ => None,
        }
    }

    pub(super) fn replace_modal(&mut self, next: Option<Modal>, cx: &mut Context<Self>) -> bool {
        let previous = std::mem::replace(&mut self.modal, next);
        if let Some(Modal::Settings(settings)) = &previous {
            let settings = settings.clone();
            // Back/Escape can invoke this host while SettingsView itself is
            // borrowed by its handler; stop hidden polling after that borrow ends.
            cx.defer(move |cx| settings.update(cx, |view, cx| view.set_visible(false, cx)));
        } else if let Some(Modal::Artifacts(view)) = &previous {
            let view = view.clone();
            cx.defer(move |cx| view.update(cx, krill_app_core::artifacts::View::on_hide));
        } else if let Some(Modal::Bots(view)) = &previous {
            let view = view.clone();
            cx.defer(move |cx| view.update(cx, krill_bots_ui::bots::View::on_hide));
        }
        previous.is_some()
    }

    pub(super) fn focus_modal_or_workspace(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if let Some(window) = window {
            let focus = self
                .modal
                .as_ref()
                .map_or_else(|| self.focus.clone(), |modal| modal.focus_handle(cx));
            window.focus(&focus, cx);
            self.pending_focus = PendingFocus::None;
        } else if self.modal.is_some() {
            self.pending_focus = PendingFocus::Modal;
        } else {
            self.pending_focus = PendingFocus::Workspace;
        }
    }

    pub(super) fn open_artifacts(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        if self.role == WindowRole::Floating {
            return;
        }
        if let Some(pane) = self.layout.focused() {
            self.cancel_pending_paste_for(pane, cx);
            self.commit_ime(pane, window.as_deref(), cx);
        }
        self.record_workspace_nav(cx);
        self.jump = None;
        self.add_project = None;
        self.continue_session = None;
        self.dashboard = None;
        self.sync_sidebar_visibility(cx);
        self.files.close_quick_open();
        if self.search.take().is_some() {
            self.clear_all_pane_searches(cx);
        }
        if !matches!(self.modal, Some(Modal::Artifacts(_))) {
            let view = if let Some(cached) = self.artifacts_cache.clone() {
                cached.update(cx, krill_app_core::artifacts::View::reopen);
                cached
            } else {
                #[cfg(not(test))]
                let state = self.state_dir(cx);
                #[cfg(not(test))]
                let created = cx.new(|cx| krill_app_core::artifacts::View::new(state, cx));
                #[cfg(test)]
                let created = cx.new(|cx| {
                    krill_app_core::artifacts::View::with_call(
                        Arc::new(|_| Ok(krill_app_core::artifacts::Page::default())),
                        cx,
                    )
                });
                cx.subscribe(
                    &created,
                    |this, _, _: &krill_app_core::artifacts::Close, cx| {
                        this.close_settings(None, cx);
                    },
                )
                .detach();
                self.artifacts_cache = Some(created.clone());
                created
            };
            self.replace_modal(Some(Modal::Artifacts(view)), cx);
        }
        self.nav_history.push(NavEntry::Artifacts);
        self.sync_focused_session(cx);
        self.focus_modal_or_workspace(window, cx);
        cx.notify();
    }

    pub(super) fn open_automations(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        if self.role == WindowRole::Floating {
            return;
        }
        if let Some(pane) = self.layout.focused() {
            self.cancel_pending_paste_for(pane, cx);
            self.commit_ime(pane, window.as_deref(), cx);
        }
        self.record_workspace_nav(cx);
        self.jump = None;
        self.add_project = None;
        self.continue_session = None;
        self.dashboard = None;
        self.sync_sidebar_visibility(cx);
        self.files.close_quick_open();
        if self.search.take().is_some() {
            self.clear_all_pane_searches(cx);
        }
        if let Some(Modal::Automations(view)) = &self.modal {
            view.update(cx, krill_app_core::automations::View::reload);
        } else {
            let state = self.state_dir(cx);
            let default_cwd = self
                .sidebar
                .read(cx)
                .selected_workspace()
                .map(|(_, path)| path)
                .or_else(|| {
                    self.layout
                        .focused()
                        .and_then(|p| self.worktree_for_pane(p, cx))
                });
            let view = cx.new(|cx| krill_app_core::automations::View::new(state, default_cwd, cx));
            cx.subscribe(
                &view,
                |this, _, _: &krill_app_core::automations::Close, cx| {
                    this.close_settings(None, cx);
                },
            )
            .detach();
            self.replace_modal(Some(Modal::Automations(view)), cx);
        }
        self.nav_history.push(NavEntry::Automations);
        self.sync_focused_session(cx);
        self.focus_modal_or_workspace(window, cx);
        cx.notify();
    }

    pub(super) fn open_bots(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        self.open_bots_on(None, window, cx);
    }

    pub(super) fn open_bots_on(
        &mut self,
        preferred_host: Option<krill_app_core::hosts::HostId>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if self.role == WindowRole::Floating {
            return;
        }
        if let Some(pane) = self.layout.focused() {
            self.cancel_pending_paste_for(pane, cx);
            self.commit_ime(pane, window.as_deref(), cx);
        }
        self.record_workspace_nav(cx);
        self.jump = None;
        self.add_project = None;
        self.continue_session = None;
        self.dashboard = None;
        self.sync_sidebar_visibility(cx);
        self.files.close_quick_open();
        if self.search.take().is_some() {
            self.clear_all_pane_searches(cx);
        }
        let host = preferred_host.unwrap_or_else(|| {
            if self.sidebar_bots.iter().any(|b| b.host == self.launch_host) {
                self.launch_host.clone()
            } else {
                self.sidebar_bots
                    .first()
                    .map_or_else(|| self.launch_host.clone(), |b| b.host.clone())
            }
        });
        let target = self.target_for_host(&host);
        let host_choices = self.bots_modal_host_choices(Some(&host), cx);
        let projects = self.project_choices_on(&host, cx);
        if let Some(Modal::Bots(view)) = &self.modal {
            view.update(cx, |v, cx| {
                v.set_host_target(host.clone(), target.clone(), host_choices, cx);
                v.set_available_projects(projects, cx);
            });
        } else {
            let view = if let Some(cached) = self.bots_cache.clone() {
                cached.update(cx, |v, cx| {
                    v.set_host_target(host.clone(), target.clone(), host_choices, cx);
                    v.set_available_projects(projects, cx);
                    v.reopen(cx);
                });
                cached
            } else {
                let default_cwd = self
                    .sidebar
                    .read(cx)
                    .selected_workspace()
                    .map(|(_, path)| path)
                    .or_else(|| {
                        self.layout
                            .focused()
                            .and_then(|p| self.worktree_for_pane(p, cx))
                    });
                #[cfg(not(test))]
                let created = cx.new(|cx| {
                    let mut v = krill_bots_ui::bots::View::new_on_host(
                        host.clone(),
                        target.clone(),
                        default_cwd,
                        cx,
                    );
                    v.set_host_target(host.clone(), target.clone(), host_choices, cx);
                    v.set_available_projects(projects, cx);
                    v
                });
                #[cfg(test)]
                let created = cx.new(|cx| {
                    let _ = &target;
                    let mut v =
                        krill_bots_ui::bots::View::with_rpc_on_host(
                            host.clone(),
                            self.bot_rpc_on(&host).unwrap_or_else(|| {
                                Arc::new(|req| match req {
                                    krill_proto::bots::BotRpcRequest::ListBots => {
                                        Ok(krill_proto::bots::BotRpcResponse::Bots(Vec::new()))
                                    }
                                    krill_proto::bots::BotRpcRequest::ListItems { .. } => {
                                        Ok(krill_proto::bots::BotRpcResponse::Items(Vec::new()))
                                    }
                                    krill_proto::bots::BotRpcRequest::ConnectorStatus {
                                        ..
                                    } => Ok(krill_proto::bots::BotRpcResponse::ConnectorStatuses(
                                        Vec::new(),
                                    )),
                                    krill_proto::bots::BotRpcRequest::ListAccessRequests {
                                        ..
                                    } => Ok(krill_proto::bots::BotRpcResponse::AccessRequests(
                                        Vec::new(),
                                    )),
                                    krill_proto::bots::BotRpcRequest::ToolRelayStatus => {
                                        Ok(krill_proto::bots::BotRpcResponse::ToolRelayStatus(
                                            krill_proto::bots::BotToolRelayStatus::default(),
                                        ))
                                    }
                                    _ => Ok(krill_proto::bots::BotRpcResponse::Ok),
                                })
                            }),
                            default_cwd,
                            cx,
                        );
                    v.set_host_target(host.clone(), target.clone(), host_choices, cx);
                    v.set_available_projects(projects, cx);
                    v
                });
                Self::subscribe_bots_view(&created, true, cx);
                cx.subscribe(&created, |this, _, _: &krill_bots_ui::bots::Close, cx| {
                    this.close_settings(None, cx);
                })
                .detach();
                self.bots_cache = Some(created.clone());
                created
            };
            self.replace_modal(Some(Modal::Bots(view)), cx);
        }
        self.nav_history.push(NavEntry::Bots);
        self.sync_focused_session(cx);
        self.focus_modal_or_workspace(window, cx);
        cx.notify();
    }

    /// Events every Bots view sends the Shell (the modal and a bot page's right sidebar).
    /// A view that doesn't `feed_sidebar` keeps an older bot list, so its changes only prompt a
    /// fresh read from krilld instead of replacing the sidebar's bots.
    pub(super) fn subscribe_bots_view(
        view: &gpui::Entity<krill_bots_ui::bots::View>,
        feed_sidebar: bool,
        cx: &mut Context<Self>,
    ) {
        cx.subscribe(
            view,
            |this, _, ev: &krill_bots_ui::bots::OpenSettingsPage, cx| {
                this.open_bot_settings_page(ev.0, cx);
            },
        )
        .detach();
        cx.subscribe(
            view,
            |this, view, ev: &krill_bots_ui::bots::RequestDeleteBot, cx| {
                let host = view.read(cx).host().clone();
                if let Some(bot) = this
                    .sidebar_bots
                    .iter()
                    .find(|b| b.host == host && b.id == ev.0)
                    .cloned()
                {
                    this.bot_ui.delete = Some(bot);
                    cx.notify();
                }
            },
        )
        .detach();
        cx.subscribe(view, |this, _, ev: &krill_bots_ui::bots::BotDeleted, cx| {
            this.cleanup_deleted_bot_on(&ev.host, &ev.bot_id, cx);
            this.refresh_bots_for_host(&ev.host, true, cx);
        })
        .detach();
        cx.subscribe(
            view,
            |this, _, ev: &krill_bots_ui::bots::OpenBotHome, cx| {
                this.close_settings(None, cx);
                if ev.host != this.launch_host {
                    this.set_launch_host(ev.host.clone(), cx);
                }
                if let Some(err) = &ev.warning {
                    this.notice = Some(err.clone());
                }
                this.prepare_sidebar_for_bot(&ev.host, &ev.bot_id, cx);
                if let Some(bot) = &ev.bot {
                    this.insert_optimistic_bot(&ev.host, bot.as_ref());
                }
                this.open_bot_home_with_options_on(
                    &ev.host,
                    ev.bot_id.clone(),
                    ev.kickoff.clone(),
                    ev.as_draft,
                    cx,
                );
                // S-05: When `start_bot_session_in_on` is already in flight, wait for its
                // post-`SessionStarted` refresh so a pre-start fetch cannot overwrite the new
                // session binding.
                if !this
                    .bot_ui
                    .opening
                    .contains(&(ev.host.clone(), ev.bot_id.clone()))
                {
                    this.refresh_bots_for_host(&ev.host, true, cx);
                }
            },
        )
        .detach();
        cx.subscribe(
            view,
            |this, _, _: &krill_bots_ui::bots::RequestImport, cx| {
                this.open_bots_screen(bot_section::BotsScreen::Import, None, cx);
            },
        )
        .detach();
        cx.subscribe(
            view,
            |this, view, ev: &krill_bots_ui::bots::OpenBotConnectors, cx| {
                let host = view.read(cx).host().clone();
                this.open_bot_home_on(&host, ev.0.clone(), None, cx);
                this.bot_ui.panel.tab = bot_panel::BotPanelTab::Connectors;
                this.bot_ui.panel.settings = None;
                if this.panel_collapsed {
                    this.toggle_panel(cx);
                }
                cx.notify();
            },
        )
        .detach();
        cx.subscribe(
            view,
            |this, _, _: &krill_bots_ui::bots::RequestNewBot, cx| {
                this.request_new_bot(None, None, cx);
            },
        )
        .detach();
        cx.subscribe(
            view,
            |this, _, _: &krill_bots_ui::bots::OpenRemoteSettings, cx| {
                this.open_settings(krill_app_core::settings::AdminTab::Machines, None, cx);
            },
        )
        .detach();
        cx.subscribe(
            view,
            |this, view, ev: &krill_bots_ui::bots::OpenSession, cx| {
                let host = view.read(cx).host().clone();
                if let Some(meta) = view.read(cx).session_meta_for(&ev.bot_id) {
                    this.sidebar.update(cx, |sb, cx| {
                        sb.register_bot_session(host.clone(), ev.session_id, meta, cx);
                    });
                }
                if let Some(old_sid) = ev.replaced_session_id {
                    this.rebind_bot_session_in_place_on(
                        &host,
                        &ev.bot_id,
                        old_sid,
                        ev.session_id,
                        cx,
                    );
                } else {
                    this.open_bot_session_on(&host, &ev.bot_id, ev.session_id, cx);
                }
            },
        )
        .detach();
        cx.subscribe(
            view,
            move |this, view, ev: &krill_bots_ui::bots::BadgeChanged, cx| {
                if feed_sidebar {
                    this.apply_sidebar_bots_for_host(
                        &ev.host,
                        ev.attention_count,
                        ev.bots.clone(),
                        cx,
                    );
                    let known = this.known_bot_avatars_for_host(&ev.host);
                    let needs_avatar_sync = ev.bots.iter().any(|b| {
                        b.avatar == krill_bots_ui::bots::avatar::Avatar::Upload
                            && known.get(&b.id) != Some(&b.updated_at_ms)
                    });
                    if needs_avatar_sync {
                        this.refresh_bots_for_host(&ev.host, true, cx);
                    }
                } else {
                    let host = view.read(cx).host().clone();
                    // The chat shows the same items: an answer given here leaves it at once.
                    this.reread_bot_items(&host);
                    this.refresh_bots_for_host(&host, true, cx);
                }
                this.refresh_bot_up_next(cx);
            },
        )
        .detach();
        cx.subscribe(
            view,
            |this, _, ev: &krill_bots_ui::bots::BotProviderSwitching, cx| {
                this.detach_live_bot_panes_for_provider_switch(&ev.host, &ev.bot_id, cx);
            },
        )
        .detach();
        if feed_sidebar {
            cx.subscribe(
                view,
                |this, _, ev: &krill_bots_ui::bots::SessionsChanged, cx| {
                    this.sidebar.update(cx, |sb, cx| {
                        sb.set_bot_sessions(ev.host.clone(), ev.sessions.clone(), cx);
                    });
                },
            )
            .detach();
        }
    }

    /// Proactively detaches any legacy `Shell::live` PTY handles on open panes of `(host, bot_id)`
    /// before/during a provider switch without touching `self.layout` via `change_with_policy`, so
    /// neither open bot tabs nor the Settings modal can close.
    pub(super) fn detach_live_bot_panes_for_provider_switch(
        &mut self,
        host: &krill_app_core::hosts::HostId,
        bot_id: &krill_proto::bots::BotId,
        cx: &mut Context<Self>,
    ) {
        let matching_panes: Vec<PaneId> = (0..self.layout.tabs().len())
            .flat_map(|idx| self.layout.tab_panes(idx))
            .filter(|&pane| {
                if self.layout.host(pane) != host {
                    return false;
                }
                if self.bot_for_pane(pane).is_some_and(|b| &b.id == bot_id) {
                    return true;
                }
                let Some(sid) = self.layout.session(pane) else {
                    return false;
                };
                self.bound_bot_id_for_chat(&(host.clone(), sid), cx)
                    .as_ref()
                    == Some(bot_id)
            })
            .collect();
        let mut changed = false;
        for pane in matching_panes {
            if self.live.remove(&pane).is_some() {
                changed = true;
            }
            if !self.is_pane_chat_view(pane, cx) {
                self.layout.set_chat_view(pane, true);
                changed = true;
            }
        }
        if changed {
            self.save();
            cx.notify();
        }
    }

    #[cfg(all(test, unix))]
    pub(super) fn apply_sidebar_bots(
        &mut self,
        attention: usize,
        bots: Vec<krill_bots_ui::bots::SidebarBot>,
        cx: &mut Context<Self>,
    ) {
        let host = self.launch_host.clone();
        self.apply_sidebar_bots_for_host(&host, attention, bots, cx);
    }

    pub(super) fn apply_sidebar_bots_for_host(
        &mut self,
        host: &krill_app_core::hosts::HostId,
        attention: usize,
        bots: Vec<krill_bots_ui::bots::SidebarBot>,
        cx: &mut Context<Self>,
    ) {
        let groups = self.bot_ui.hosts.get(host).map_or_else(
            || {
                self.sidebar_groups
                    .iter()
                    .filter(|g| &g.host == host)
                    .map(|g| g.summary.clone())
                    .collect()
            },
            |h| h.groups.clone(),
        );
        self.apply_sidebar_state_for_host(host, attention, bots, groups, cx);
    }

    #[cfg(all(test, unix))]
    pub(super) fn apply_sidebar_state(
        &mut self,
        attention: usize,
        bots: Vec<krill_bots_ui::bots::SidebarBot>,
        groups: Vec<krill_proto::bots::BotGroupSummary>,
        cx: &mut Context<Self>,
    ) {
        let host = self.launch_host.clone();
        self.apply_sidebar_state_for_host(&host, attention, bots, groups, cx);
    }

    pub(super) fn apply_sidebar_state_for_host(
        &mut self,
        host: &krill_app_core::hosts::HostId,
        attention: usize,
        mut bots: Vec<krill_bots_ui::bots::SidebarBot>,
        groups: Vec<krill_proto::bots::BotGroupSummary>,
        cx: &mut Context<Self>,
    ) {
        for bot in &mut bots {
            bot.host = host.clone();
        }
        let entry = self.bot_ui.hosts.entry(host.clone()).or_default();
        entry.probed = true;
        entry.snapshot = krill_bots_ui::bots::SidebarSnapshot { bots, attention };
        entry.groups = groups;
        let active = self.active_bot_hosts(cx);
        self.rebuild_merged_sidebar_bots(&active, true, cx);
    }

    /// Sidebar Bots section: a bot row opens that bot on `host`, `None` opens New bot.
    pub(super) fn open_bot_on(
        &mut self,
        host: &krill_app_core::hosts::HostId,
        bot_id: Option<krill_proto::bots::BotId>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.open_bots_on(Some(host.clone()), window, cx);
        if let Some(view) = self.bots_cache.clone()
            && let Some(id) = bot_id
        {
            view.update(cx, |v, cx| v.select_bot(id, cx));
        }
    }

    /// Active hosts eligible for sidebar bots: Local (when `Link::Up`) plus every connected,
    /// non-suppressed remote host, ordered deterministically with Local first.
    pub(super) fn active_bot_hosts(&self, cx: &App) -> Vec<krill_app_core::hosts::HostId> {
        let mut hosts = Vec::new();
        if self.link == Link::Up {
            hosts.push(krill_app_core::hosts::HostId::Local);
        }
        let sidebar = self.sidebar.read(cx);
        for remote in sidebar.connected_remote_hosts() {
            let id = krill_app_core::hosts::HostId::Remote(remote.id.clone());
            if !hosts.contains(&id) && self.can_query_remote_bot_host(&id) {
                hosts.push(id);
            }
        }
        for (spec, status) in &self.host_statuses {
            let id = krill_app_core::hosts::HostId::Remote(spec.id.clone());
            if *status == krill_app_core::hosts::HostStatus::Connected
                && !hosts.contains(&id)
                && !sidebar.is_suppressed_remote_host(&id)
                && self.can_query_remote_bot_host(&id)
            {
                hosts.push(id);
            }
        }
        hosts
    }

    fn can_query_remote_bot_host(&self, host: &krill_app_core::hosts::HostId) -> bool {
        #[cfg(test)]
        if self.bot_rpc_overrides.contains_key(host)
            || (self.bot_rpc_override.is_some() && *host == self.launch_host)
        {
            return true;
        }
        self.host_targets.contains_key(host)
    }

    pub(super) fn is_remote_host_live(
        &self,
        host: &krill_app_core::hosts::HostId,
        cx: &App,
    ) -> bool {
        let Some(remote_id) = host.remote_id() else {
            return self.link == Link::Up;
        };
        let sidebar = self.sidebar.read(cx);
        if sidebar.is_suppressed_remote_host(host) {
            return false;
        }
        if let Some((_, status)) = self.host_statuses.iter().find(|(s, _)| s.id == remote_id) {
            return *status == krill_app_core::hosts::HostStatus::Connected;
        }
        sidebar
            .remote_hosts()
            .iter()
            .find(|r| r.id == remote_id)
            .is_some_and(|r| r.status == krill_app_core::hosts::HostStatus::Connected)
    }

    fn bots_modal_host_choices(
        &self,
        ensure_host: Option<&krill_app_core::hosts::HostId>,
        cx: &gpui::App,
    ) -> Vec<(
        krill_app_core::hosts::HostId,
        String,
        Option<krill_app_core::hosts::HostTarget>,
    )> {
        let mut host_choices: Vec<(
            krill_app_core::hosts::HostId,
            String,
            Option<krill_app_core::hosts::HostTarget>,
        )> = self
            .execution_locations(cx)
            .into_iter()
            .map(|(hid, label)| {
                let tgt = self.target_for_host(&hid);
                (hid, label, tgt)
            })
            .collect();
        if let Some(host) = ensure_host
            && !host_choices.iter().any(|(hid, _, _)| hid == host)
        {
            host_choices.push((
                host.clone(),
                self.host_display_label(host, cx).to_string(),
                self.target_for_host(host),
            ));
        }
        host_choices
    }

    /// Refreshes the open/cached Bots modal's host list and active target when remote hosts
    /// connect, reconnect, re-pair, or get removed (`BOT-20`).
    pub(super) fn sync_bots_modal_hosts(&mut self, cx: &mut Context<Self>) {
        let modal_view = match &self.modal {
            Some(Modal::Bots(view)) => Some(view.clone()),
            _ => None,
        };
        let cached_view = self
            .bots_cache
            .clone()
            .filter(|cached| modal_view.as_ref() != Some(cached));
        for view in modal_view.into_iter().chain(cached_view) {
            let current_host = view.read(cx).host().clone();
            let host_choices = self.bots_modal_host_choices(None, cx);
            let next_host = if current_host.is_local()
                || host_choices.iter().any(|(hid, _, _)| hid == &current_host)
            {
                current_host
            } else {
                krill_app_core::hosts::HostId::Local
            };
            let next_target = self.target_for_host(&next_host);
            let choices = self.bots_modal_host_choices(Some(&next_host), cx);
            view.update(cx, |v, cx| {
                v.set_host_target(next_host, next_target, choices, cx);
            });
        }
    }

    fn is_remote_host_configured(
        &self,
        host: &krill_app_core::hosts::HostId,
        cx: &gpui::App,
    ) -> bool {
        let krill_app_core::hosts::HostId::Remote(remote_id) = host else {
            return true;
        };
        let sidebar = self.sidebar.read(cx);
        if sidebar.is_suppressed_remote_host(host) {
            return false;
        }
        self.host_statuses
            .iter()
            .any(|(spec, _)| spec.id == *remote_id)
            || self.host_targets.contains_key(host)
            || sidebar.remote_hosts().iter().any(|r| r.id == *remote_id)
    }

    fn prune_inactive_bot_hosts(
        &mut self,
        active: &[krill_app_core::hosts::HostId],
        cx: &mut Context<Self>,
    ) {
        // Keep cached remote bots/groups/avatars/panel alive across transient disconnects
        // (`BOT-18`); only prune once a remote host is suppressed or removed from config.
        let stale: Vec<krill_app_core::hosts::HostId> = self
            .bot_ui
            .hosts
            .keys()
            .filter(|host| {
                !active.contains(host)
                    && host.is_remote()
                    && !self.is_remote_host_configured(host, cx)
            })
            .cloned()
            .collect();
        if stale.is_empty() {
            return;
        }
        for host in &stale {
            self.bot_ui.hosts.remove(host);
            self.bot_ui.host_tasks.remove(host);
            krill_bots_ui::bots::invalidate_host_connections(host);
            krill_app_core::agent_history::invalidate_host_connections(host);
            self.sidebar.update(cx, |sb, cx| {
                sb.set_bot_sessions(host.clone(), std::collections::BTreeMap::new(), cx);
            });
        }
        self.bot_ui
            .avatars
            .retain(|(host, _), _| !stale.contains(host));
        self.bot_ui
            .up_next_unseen
            .retain(|(host, _), _| !stale.contains(host));
        self.bot_ui
            .opening
            .retain(|(host, _)| !stale.contains(host));
        if self
            .bot_ui
            .delete
            .as_ref()
            .is_some_and(|b| stale.contains(&b.host))
        {
            self.bot_ui.delete = None;
        }
        if self
            .bot_ui
            .delete_group
            .as_ref()
            .is_some_and(|(h, _)| stale.contains(h))
        {
            self.bot_ui.delete_group = None;
        }
        if self
            .bot_ui
            .delete_folder
            .as_ref()
            .is_some_and(|(h, _)| stale.contains(h))
        {
            self.bot_ui.delete_folder = None;
        }
        if self
            .bot_ui
            .create_folder
            .as_ref()
            .is_some_and(|(h, ..)| stale.contains(h))
        {
            self.bot_ui.create_folder = None;
        }
        if self
            .bot_ui
            .renaming
            .as_ref()
            .is_some_and(|(h, ..)| stale.contains(h))
        {
            self.bot_ui.renaming = None;
        }
        if self
            .bot_ui
            .renaming_group
            .as_ref()
            .is_some_and(|(h, ..)| stale.contains(h))
        {
            self.bot_ui.renaming_group = None;
        }
        if self
            .bot_ui
            .renaming_folder
            .as_ref()
            .is_some_and(|(h, ..)| stale.contains(h))
        {
            self.bot_ui.renaming_folder = None;
        }
        if self
            .bot_ui
            .panel
            .shown
            .as_ref()
            .is_some_and(|(h, ..)| stale.contains(h))
        {
            self.bot_ui.panel.shown = None;
        }
        if self
            .bot_ui
            .panel
            .view
            .as_ref()
            .is_some_and(|v| stale.contains(v.read(cx).host()))
        {
            self.bot_ui.panel.view = None;
            self.bot_ui.panel.home_chrome = super::bot_panel::HomeChrome::default();
        }
        self.rebuild_merged_sidebar_bots(active, false, cx);
    }

    pub(super) fn rebuild_merged_sidebar_bots(
        &mut self,
        active: &[krill_app_core::hosts::HostId],
        force_loaded: bool,
        cx: &mut Context<Self>,
    ) {
        let mut ordered_hosts: Vec<krill_app_core::hosts::HostId> = Vec::new();
        if self
            .bot_ui
            .hosts
            .contains_key(&krill_app_core::hosts::HostId::Local)
        {
            ordered_hosts.push(krill_app_core::hosts::HostId::Local);
        }
        for host in active {
            if !ordered_hosts.contains(host) && self.bot_ui.hosts.contains_key(host) {
                ordered_hosts.push(host.clone());
            }
        }
        for host in self.bot_ui.hosts.keys() {
            if !ordered_hosts.contains(host) {
                ordered_hosts.push(host.clone());
            }
        }

        let mut bots = Vec::new();
        let mut groups = Vec::new();
        let mut folders = Vec::new();
        let mut attention = 0usize;
        for host in &ordered_hosts {
            if let Some(state) = self.bot_ui.hosts.get(host) {
                attention = attention.saturating_add(state.snapshot.attention);
                bots.extend(state.snapshot.bots.iter().cloned());
                groups.extend(state.groups.iter().cloned().map(|summary| {
                    bot_section::SidebarGroup {
                        host: host.clone(),
                        summary,
                    }
                }));
                folders.extend(state.folders.iter().cloned().map(|folder| {
                    bot_section::SidebarFolder {
                        host: host.clone(),
                        folder,
                    }
                }));
            }
        }

        let all_active_probed = !active.is_empty()
            && active
                .iter()
                .all(|host| self.bot_ui.hosts.get(host).is_some_and(|h| h.probed));
        let next_loaded = self.bot_ui.loaded
            || force_loaded
            || !bots.is_empty()
            || !groups.is_empty()
            || !folders.is_empty()
            || all_active_probed;
        if next_loaded {
            self.bot_ui.loaded_fallback_task = None;
        }
        if self.bots_attention_count != attention
            || self.sidebar_bots != bots
            || self.sidebar_groups != groups
            || self.sidebar_folders != folders
            || self.bot_ui.loaded != next_loaded
        {
            self.bots_attention_count = attention;
            self.sidebar_bots = bots;
            self.sidebar_groups = groups;
            self.sidebar_folders = folders;
            self.bot_ui.loaded = next_loaded;
            self.bot_ui.panel.stale = true;
            // Pre-canonicalize local bot folders off the render path so `Shell::render`
            // never calls synchronous `std::fs::canonicalize`.
            let local_folders: Vec<std::path::PathBuf> = self
                .sidebar_bots
                .iter()
                .filter(|b| b.host.is_local())
                .filter_map(|b| self.bot_folder(b))
                .collect();
            if !local_folders.is_empty() {
                cx.spawn(async move |_, cx| {
                    let resolved = cx
                        .background_executor()
                        .spawn(
                            async move { super::bot_panel::pre_canonicalize_paths(local_folders) },
                        )
                        .await;
                    super::bot_panel::register_canonical_paths(resolved);
                })
                .detach();
            }
            self.deduplicate_bot_home_panes(cx);
            self.close_persisted_secondary_bot_chat_panes(cx);
            // A restored chat may only now turn out to be a bot's: root its Files there.
            self.sync_diff_workspace(cx);
            cx.notify();
        }
        self.reconcile_restored_bot_panes_after_probe(cx);
        // S-13: Close orphaned open group chat panes once a healthy daemon refresh confirms the
        // group no longer exists, stopping endless `"group not found"` room polling.
        let mut orphaned_groups: Vec<(krill_app_core::hosts::HostId, String)> = Vec::new();
        for tab_idx in 0..self.layout.tabs().len() {
            for pane in self.layout.tab_panes(tab_idx) {
                let Some(target) = self.layout.group_pane(pane) else {
                    continue;
                };
                let host = self.layout.host(pane);
                let host_confirmed = self.bot_ui.hosts.get(host).is_some_and(|h| {
                    h.groups_synced && h.last_error.is_none() && h.unsupported.is_none()
                });
                if !host_confirmed {
                    continue;
                }
                let exists = self
                    .sidebar_groups
                    .iter()
                    .any(|g| &g.host == host && g.group.id == target.group_id);
                if !exists {
                    let pair = (host.clone(), target.group_id.clone());
                    if !orphaned_groups.contains(&pair) {
                        orphaned_groups.push(pair);
                    }
                }
            }
        }
        for (host, group_id) in orphaned_groups {
            self.close_panes_for_group(&host, &group_id, cx);
        }
    }

    /// In-app bot changes arrive as `BadgeChanged`; this slow loop only catches the rest.
    #[cfg(not(test))]
    pub(super) fn poll_sidebar_bots(cx: &mut Context<Self>) -> Task<()> {
        const INTERVAL: std::time::Duration = std::time::Duration::from_secs(15);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(INTERVAL).await;
                let polled = this.update(cx, |s, cx| {
                    // Floating windows hide the sidebar, so they have nothing to refresh.
                    if s.role != WindowRole::Floating {
                        s.refresh_all_bot_hosts(false, cx);
                    }
                });
                if polled.is_err() {
                    return;
                }
            }
        })
    }

    #[cfg(all(test, unix))]
    pub(super) fn refresh_bots_badge(&mut self, cx: &mut Context<Self>) {
        self.refresh_all_bot_hosts(true, cx);
    }

    pub(super) fn refresh_all_bot_hosts(&mut self, force: bool, cx: &mut Context<Self>) {
        self.refresh_bot_hosts_with_force(cx, |_| force);
    }

    pub(super) fn refresh_bot_hosts_after_sync(
        &mut self,
        reconnected_hosts: &[krill_app_core::hosts::HostId],
        cx: &mut Context<Self>,
    ) {
        // S-14 / L-02: Trigger an immediate forced probe when a host reconnects by clearing
        // its retry timer, while preserving `consecutive_failures` during an active error streak
        // (`last_error.is_some()`) so flapping SSH hosts don't spin at the 2s base delay.
        // Recovery (`Ok(_)`) resets `consecutive_failures` to 0.
        for host in reconnected_hosts {
            self.chat.bot_state_unsupported.remove(host);
            super::invalidate_remote_orch_connections(host);
            if let Some(state) = self.bot_ui.hosts.get_mut(host) {
                if state.last_error.is_none() {
                    state.consecutive_failures = 0;
                }
                state.next_retry_at = None;
                state.retry_task = None;
            }
        }
        self.refresh_bot_hosts_with_force(cx, |host| reconnected_hosts.contains(host));
    }

    fn refresh_bot_hosts_with_force(
        &mut self,
        cx: &mut Context<Self>,
        should_force: impl Fn(&krill_app_core::hosts::HostId) -> bool,
    ) {
        let active = self.active_bot_hosts(cx);
        self.prune_inactive_bot_hosts(&active, cx);
        if active.is_empty() {
            return;
        }
        #[cfg(not(test))]
        if !self.bot_ui.loaded && self.bot_ui.loaded_fallback_task.is_none() {
            self.bot_ui.loaded_fallback_task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(2500))
                    .await;
                this.update(cx, |this, cx| {
                    this.bot_ui.loaded_fallback_task = None;
                    if !this.bot_ui.loaded {
                        this.bot_ui.loaded = true;
                        this.reconcile_restored_bot_panes_after_probe(cx);
                        cx.notify();
                    }
                })
                .ok();
            }));
        }
        for host in active {
            let force = should_force(&host);
            self.refresh_bots_for_host(&host, force, cx);
        }
    }

    pub(super) fn refresh_bots_for_host(
        &mut self,
        host: &krill_app_core::hosts::HostId,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        const UNSUPPORTED_RECHECK: std::time::Duration = std::time::Duration::from_secs(300);

        if host.is_local() {
            if self.link != Link::Up {
                return;
            }
        } else if !self.can_query_remote_bot_host(host)
            || (!force && !self.is_remote_host_live(host, cx))
        {
            return;
        }

        #[cfg(test)]
        let test_rpc = self.bot_rpc_on(host);
        #[cfg(test)]
        let Some(test_rpc) = test_rpc else {
            return;
        };

        let target_opt = self.target_for_host(host).or_else(|| {
            #[cfg(not(test))]
            if host.is_local() {
                return krill_app_core::hosts::HostTarget::local_dev().ok();
            }
            None
        });
        #[cfg(not(test))]
        let Some(target) = target_opt.clone() else {
            // Never fall back to local_dev() for a remote host without a target.
            return;
        };
        let transport_epoch = target_opt
            .as_ref()
            .map_or(0, krill_app_core::hosts::HostTarget::transport_epoch);
        let now = std::time::Instant::now();

        let state = self.bot_ui.hosts.entry(host.clone()).or_default();
        let target_changed = state.target != target_opt;
        let epoch_changed = state.transport_epoch != transport_epoch;
        if target_changed {
            let had_target = state.target.is_some();
            state.target.clone_from(&target_opt);
            state.transport_epoch = transport_epoch;
            state.unsupported = None;
            // Only reset failure backoff when transitioning from disconnected/no-target or after
            // a clean state; rotating a live remote connector during an active error streak must
            // preserve exponential backoff so failed RPCs don't spin at the 2s base delay.
            if !had_target || state.last_error.is_none() {
                state.consecutive_failures = 0;
                state.next_retry_at = None;
                state.retry_task = None;
                state.in_flight = false;
                state.dirty = false;
            }
            krill_bots_ui::bots::invalidate_host_connections(host);
            krill_app_core::agent_history::invalidate_host_connections(host);
            super::invalidate_remote_orch_connections(host);
            self.chat.bot_state_unsupported.remove(host);
        } else if epoch_changed {
            // Transport epoch bumps on failed RPCs (record_outcome(false)) as well as reconnects.
            // Drop stale pooled sockets without wiping active retry backoff, which would otherwise
            // reset retry_secs back to 2s in a tight failure loop.
            state.transport_epoch = transport_epoch;
            krill_bots_ui::bots::invalidate_host_connections(host);
            krill_app_core::agent_history::invalidate_host_connections(host);
            super::invalidate_remote_orch_connections(host);
            self.chat.bot_state_unsupported.remove(host);
        }

        if !force {
            if let Some((_, checked_at)) = &state.unsupported
                && now.saturating_duration_since(*checked_at) < UNSUPPORTED_RECHECK
            {
                return;
            }
            if let Some(until) = state.next_retry_at
                && now < until
            {
                return;
            }
        } else if let Some((_, checked_at)) = &state.unsupported
            && !target_changed
            && now.saturating_duration_since(*checked_at) < UNSUPPORTED_RECHECK
        {
            // Even forced sidebar refreshes skip hosts already verified to lack FEAT_BOTS until
            // their connection/epoch changes or the recheck window elapses.
            return;
        }

        if state.in_flight {
            state.dirty = true;
            return;
        }

        state.in_flight = true;
        state.dirty = false;
        state.retry_task = None;
        state.generation = state.generation.wrapping_add(1);
        let generation = state.generation;
        let host_owned = host.clone();
        let known = self.known_bot_avatars_for_host(host);

        let task = cx.spawn(async move |this, cx| {
            let fetch_host = host_owned.clone();
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    {
                        let _ = target_opt;
                        krill_bots_ui::bots::fetch_sidebar_state_detailed_with_rpc(
                            &fetch_host,
                            &test_rpc,
                            &known,
                        )
                    }
                    #[cfg(not(test))]
                    {
                        krill_bots_ui::bots::fetch_sidebar_state_for_target(
                            &fetch_host,
                            &target,
                            &known,
                        )
                    }
                })
                .await;

            this.update(cx, |this, cx| {
                let mut should_retry_again = false;
                let mut fetch_orch = false;
                let mut refresh_up_next = false;
                let mut should_rebuild = true;
                let mut retry_delay = None;
                let host_online =
                    host_owned.is_local() || this.is_remote_host_live(&host_owned, cx);
                let now = std::time::Instant::now();
                {
                    let Some(state) = this.bot_ui.hosts.get_mut(&host_owned) else {
                        return;
                    };
                    if state.generation != generation {
                        return;
                    }
                    state.in_flight = false;
                    let dirty = std::mem::take(&mut state.dirty);
                    match outcome {
                        Ok(sidebar_state) => {
                            let window_failures = this
                                .bot_refresh_failures
                                .get(&host_owned)
                                .filter(|(since, _)| {
                                    now.saturating_duration_since(*since)
                                        <= BOT_REFRESH_FAILURE_WINDOW
                                })
                                .map_or(0, |(_, count)| *count);
                            if state.consecutive_failures >= 2 || window_failures >= 2 {
                                tracing::info!(
                                    host = %host_owned,
                                    failures = state.consecutive_failures.max(window_failures),
                                    "bot list refresh recovered"
                                );
                            } else if state.consecutive_failures > 0 {
                                tracing::debug!(
                                    host = %host_owned,
                                    failures = state.consecutive_failures,
                                    "bot list refresh recovered after transient error"
                                );
                            }
                            if this.bot_refresh_failures.get(&host_owned).is_some_and(
                                |(since, _)| {
                                    now.saturating_duration_since(*since)
                                        > BOT_REFRESH_FAILURE_WINDOW
                                },
                            ) {
                                this.bot_refresh_failures.remove(&host_owned);
                            }
                            state.probed = true;
                            state.groups_synced = true;
                            state.folders_synced = true;
                            state.unsupported = None;
                            state.consecutive_failures = 0;
                            state.next_retry_at = None;
                            state.last_error = None;
                            state.retry_task = None;
                            let has_bots = !sidebar_state.snapshot.bots.is_empty();
                            state.snapshot = sidebar_state.snapshot;
                            state.groups = sidebar_state.groups;
                            state.folders = sidebar_state.folders;
                            let sessions = sidebar_state.sessions;
                            let avatars = sidebar_state.avatars;
                            fetch_orch = host_owned.is_remote() && has_bots;
                            refresh_up_next = true;
                            should_retry_again = dirty;
                            this.sidebar.update(cx, |sb, cx| {
                                sb.set_bot_sessions(host_owned.clone(), sessions, cx);
                            });
                            this.store_bot_avatars_for_host(&host_owned, avatars);
                        }
                        Err(krill_bots_ui::bots::SidebarFetchError::Unsupported(version)) => {
                            this.bot_refresh_failures.remove(&host_owned);
                            state.probed = true;
                            state.unsupported = Some((version, now));
                            state.consecutive_failures = 0;
                            state.next_retry_at = None;
                            state.last_error = None;
                            state.retry_task = None;
                            state.snapshot = krill_bots_ui::bots::SidebarSnapshot::default();
                            state.groups.clear();
                            state.folders.clear();
                            this.sidebar.update(cx, |sb, cx| {
                                sb.set_bot_sessions(
                                    host_owned.clone(),
                                    std::collections::BTreeMap::new(),
                                    cx,
                                );
                            });
                        }
                        Err(krill_bots_ui::bots::SidebarFetchError::Transient(err)) => {
                            let was_probed = state.probed;
                            state.probed = true;
                            state.consecutive_failures =
                                state.consecutive_failures.saturating_add(1);
                            if was_probed && state.consecutive_failures > 1 {
                                should_rebuild = false;
                            }
                            let window_failures = {
                                let entry = this
                                    .bot_refresh_failures
                                    .entry(host_owned.clone())
                                    .or_insert((now, 0));
                                if now.saturating_duration_since(entry.0)
                                    > BOT_REFRESH_FAILURE_WINDOW
                                {
                                    *entry = (now, 1);
                                } else {
                                    entry.1 = entry.1.saturating_add(1);
                                }
                                entry.1
                            };
                            let effective_failures =
                                state.consecutive_failures.max(window_failures);
                            let delay = bot_retry_backoff(effective_failures);
                            state.next_retry_at = Some(now + delay);
                            if !host_online {
                                tracing::debug!(
                                    host = %host_owned,
                                    error = %err,
                                    "bot list refresh skipped for offline remote host; preserving cached bots"
                                );
                            } else if effective_failures == 1 {
                                tracing::debug!(
                                    host = %host_owned,
                                    error = %err,
                                    retry_secs = delay.as_secs(),
                                    "bot list refresh transiently failed; preserving cached bots"
                                );
                            } else if effective_failures == 2 {
                                tracing::warn!(
                                    host = %host_owned,
                                    error = %err,
                                    failures = effective_failures,
                                    retry_secs = delay.as_secs(),
                                    "bot list refresh failed repeatedly; preserving cached bots"
                                );
                            }
                            state.last_error = Some(err);
                            // S-14 / L-02: Keep retrying online hosts on capped exponential
                            // backoff (up to 60s) instead of stopping permanently after 3 tries.
                            if host_online {
                                retry_delay = Some(delay);
                            }
                        }
                    }
                }
                if should_rebuild {
                    let active = this.active_bot_hosts(cx);
                    this.rebuild_merged_sidebar_bots(&active, false, cx);
                }
                if refresh_up_next {
                    this.refresh_bot_up_next(cx);
                }
                if fetch_orch && !this.remote_orch_snapshots.contains_key(&host_owned) {
                    this.fetch_remote_orchestration(host_owned.clone(), cx);
                }
                #[cfg(not(test))]
                if let Some(delay) = retry_delay {
                    let retry_host = host_owned.clone();
                    let retry_task = cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(delay).await;
                        this.update(cx, |this, cx| {
                            this.refresh_bots_for_host(&retry_host, false, cx);
                        })
                        .ok();
                    });
                    if let Some(state) = this.bot_ui.hosts.get_mut(&host_owned) {
                        state.retry_task = Some(retry_task);
                    }
                }
                #[cfg(test)]
                let _ = retry_delay;
                if should_retry_again {
                    this.refresh_bots_for_host(&host_owned, true, cx);
                }
            })
            .ok();
        });
        self.bot_ui.host_tasks.insert(host.clone(), task);
    }
}

/// Rolling window over which intermittent transient bot refresh failures accumulate backoff
/// even if a single retry succeeds in between (prevents endless 2s WARN churn).
const BOT_REFRESH_FAILURE_WINDOW: std::time::Duration = std::time::Duration::from_secs(120);

fn bot_retry_backoff(consecutive_failures: u32) -> std::time::Duration {
    let secs = match consecutive_failures {
        0 | 1 => 2,
        2 => 4,
        3 => 8,
        4 => 15,
        5 => 30,
        _ => 60,
    };
    std::time::Duration::from_secs(secs)
}

#[cfg(all(test, unix))]
mod retry_backoff_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    use crate::shell::Link;
    use crate::shell::tests::{open, state_path};
    use krill_app_core::hosts::{HostId, HostStatus, RemoteHostSpec};
    use krill_proto::bots::{BotRpcRequest, BotRpcResponse};

    #[gpui::test]
    fn starting_fetch_clears_retry_task_and_sync_without_reconnect_respects_backoff(
        cx: &mut gpui::TestAppContext,
    ) {
        let (shell, cx) = open(cx, state_path("bot-retry-backoff-guard"));
        let remote_host = HostId::Remote("ssh-retry-host".into());
        let remote_spec = RemoteHostSpec {
            id: "ssh-retry-host".into(),
            label: "SSH Retry".into(),
            address: "ubuntu@ssh-retry-host".into(),
            port: None,
            identity_file: None,
            remote_socket: None,
        };
        let list_calls = Arc::new(AtomicUsize::new(0));
        let fail_rpc = Arc::new(AtomicBool::new(true));
        let list_calls_bg = Arc::clone(&list_calls);
        let fail_rpc_bg = Arc::clone(&fail_rpc);
        let remote_rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| {
            if matches!(req, BotRpcRequest::ListBots) {
                list_calls_bg.fetch_add(1, Ordering::SeqCst);
            }
            if fail_rpc_bg.load(Ordering::SeqCst) {
                return Err("transient ssh timeout".to_owned());
            }
            match req {
                BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(Vec::new())),
                BotRpcRequest::ListItems { .. } => Ok(BotRpcResponse::Items(Vec::new())),
                BotRpcRequest::ListAccessRequests { .. } => {
                    Ok(BotRpcResponse::AccessRequests(Vec::new()))
                }
                BotRpcRequest::ListBotSessions { .. } => {
                    Ok(BotRpcResponse::BotSessions(Vec::new()))
                }
                BotRpcRequest::ListGroupSummaries => Ok(BotRpcResponse::GroupSummaries(Vec::new())),
                BotRpcRequest::ListSuggestions { .. } => {
                    Ok(BotRpcResponse::Suggestions(Vec::new()))
                }
                BotRpcRequest::GetBotUpcoming { .. } => Ok(BotRpcResponse::Upcoming(
                    krill_proto::bots::BotUpcoming::default(),
                )),
                _ => Ok(BotRpcResponse::Ok),
            }
        });

        let remote_host_setup = remote_host.clone();
        shell.update(cx, |s, cx| {
            s.link = Link::Up;
            s.host_statuses = vec![(remote_spec, HostStatus::Connected)];
            s.bot_rpc_overrides
                .insert(remote_host_setup.clone(), remote_rpc);
            s.refresh_bots_for_host(&remote_host_setup, true, cx);
        });
        cx.run_until_parked();
        assert_eq!(list_calls.load(Ordering::SeqCst), 1);

        // Host is now in backoff (`next_retry_at` in the future). A host-sync refresh with no
        // reconnected/invalidated hosts must NOT bypass backoff or fire another RPC.
        let remote_host_check = remote_host.clone();
        shell.update(cx, |s, cx| {
            let state = s.bot_ui.hosts.get_mut(&remote_host_check).unwrap();
            assert!(state.next_retry_at.is_some());
            // Arm a dummy pending retry_task to verify starting a real fetch clears it.
            state.retry_task = Some(cx.spawn(async move |_, cx| {
                cx.background_executor()
                    .timer(Duration::from_secs(60))
                    .await;
            }));
            s.refresh_bot_hosts_after_sync(&[], cx);
        });
        cx.run_until_parked();
        assert_eq!(
            list_calls.load(Ordering::SeqCst),
            1,
            "sync with no reconnected hosts must respect per-host retry backoff"
        );
        shell.read_with(cx, |s, _| {
            assert!(
                s.bot_ui
                    .hosts
                    .get(&remote_host)
                    .is_some_and(|st| st.retry_task.is_some()),
                "skipped backoff refresh should leave pending retry_task untouched"
            );
        });

        // Once the host actually reconnects (`reconnected_hosts` contains it), the forced fetch
        // starts immediately and clears the previously armed retry_task before completion.
        fail_rpc.store(false, Ordering::SeqCst);
        let remote_host_reconnect = remote_host.clone();
        shell.update(cx, |s, cx| {
            s.refresh_bot_hosts_after_sync(std::slice::from_ref(&remote_host_reconnect), cx);
            let state = s.bot_ui.hosts.get(&remote_host_reconnect).unwrap();
            assert!(state.in_flight);
            assert!(
                state.retry_task.is_none(),
                "starting a new fetch must cancel any prior scheduled retry_task"
            );
        });
        cx.run_until_parked();
        assert_eq!(
            list_calls.load(Ordering::SeqCst),
            2,
            "reconnected host must be force-refreshed once without a mid-flight duplicate"
        );
    }

    #[gpui::test]
    fn repeated_transient_bot_refresh_failures_skip_redundant_shell_rebuilds(
        cx: &mut gpui::TestAppContext,
    ) {
        let (shell, cx) = open(cx, state_path("bot-transient-skip-rebuild"));
        let remote_host = HostId::Remote("ssh-flaky-host".into());
        let remote_spec = RemoteHostSpec {
            id: "ssh-flaky-host".into(),
            label: "SSH Flaky".into(),
            address: "ubuntu@ssh-flaky-host".into(),
            port: None,
            identity_file: None,
            remote_socket: None,
        };
        let remote_rpc: krill_bots_ui::bots::BotRpcCall =
            Arc::new(|_| Err("transient ssh timeout".to_owned()));

        let remote_host_setup = remote_host.clone();
        shell.update(cx, |s, cx| {
            s.link = Link::Up;
            s.host_statuses = vec![(remote_spec, HostStatus::Connected)];
            s.bot_rpc_overrides
                .insert(remote_host_setup.clone(), remote_rpc);
            s.refresh_bots_for_host(&remote_host_setup, true, cx);
        });
        cx.run_until_parked();
        assert_eq!(
            shell.read_with(cx, |s, _| {
                s.bot_ui.hosts[&remote_host].consecutive_failures
            }),
            1
        );

        let shell_notifications = Arc::new(AtomicUsize::new(0));
        cx.update(|_, cx| {
            let count = Arc::clone(&shell_notifications);
            cx.observe(&shell, move |_, _| {
                count.fetch_add(1, Ordering::SeqCst);
            })
            .detach();
        });
        // Simulate the scheduled retry firing (`force = false` with expired `next_retry_at`).
        shell.update(cx, |s, _| {
            s.bot_ui.hosts.get_mut(&remote_host).unwrap().next_retry_at = None;
        });
        shell_notifications.store(0, Ordering::SeqCst);
        let retry_host = remote_host.clone();
        shell.update(cx, |s, cx| {
            s.refresh_bots_for_host(&retry_host, false, cx);
        });
        cx.run_until_parked();
        assert_eq!(
            shell.read_with(cx, |s, _| {
                s.bot_ui.hosts[&remote_host].consecutive_failures
            }),
            2
        );
        assert_eq!(
            shell_notifications.load(Ordering::SeqCst),
            0,
            "consecutive transient failures with unchanged snapshot must not re-notify Shell"
        );
    }

    #[gpui::test]
    fn flapping_reconnect_preserves_failure_backoff_and_skips_connecting_retries(
        cx: &mut gpui::TestAppContext,
    ) {
        let (shell, cx) = open(cx, state_path("bot-flapping-backoff"));
        let remote_host = HostId::Remote("ssh-flap".into());
        let remote_spec = RemoteHostSpec {
            id: "ssh-flap".into(),
            label: "SSH Flap".into(),
            address: "ubuntu@ssh-flap".into(),
            port: None,
            identity_file: None,
            remote_socket: None,
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = Arc::clone(&calls);
        let remote_rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |_| {
            calls_ref.fetch_add(1, Ordering::SeqCst);
            Err("cannot talk to krilld: timed out".to_owned())
        });

        let rh = remote_host.clone();
        shell.update(cx, |s, cx| {
            s.link = Link::Up;
            s.host_statuses = vec![(remote_spec.clone(), HostStatus::Connected)];
            s.bot_rpc_overrides.insert(rh.clone(), remote_rpc);
            s.refresh_bots_for_host(&rh, true, cx);
        });
        cx.run_until_parked();
        assert_eq!(
            shell.read_with(cx, |s, _| s.bot_ui.hosts[&remote_host].consecutive_failures),
            1
        );

        // A flapping reconnect while `last_error.is_some()` fires one immediate probe without
        // wiping `consecutive_failures` back to 0, so a second failure advances backoff to 2.
        let rh2 = remote_host.clone();
        shell.update(cx, |s, cx| {
            s.refresh_bot_hosts_after_sync(std::slice::from_ref(&rh2), cx);
        });
        cx.run_until_parked();
        assert_eq!(
            shell.read_with(cx, |s, _| s.bot_ui.hosts[&remote_host].consecutive_failures),
            2,
            "flapping reconnect during active failure streak must not reset consecutive_failures"
        );

        // When the remote host is only `Connecting` (not `Connected`), scheduled retries (`force=false`)
        // must not fire RPCs.
        let calls_before = calls.load(Ordering::SeqCst);
        let rh3 = remote_host.clone();
        shell.update(cx, |s, cx| {
            s.host_statuses = vec![(remote_spec, HostStatus::Connecting)];
            s.bot_ui.hosts.get_mut(&rh3).unwrap().next_retry_at = None;
            s.refresh_bots_for_host(&rh3, false, cx);
        });
        cx.run_until_parked();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            calls_before,
            "scheduled retry must not query remote host while status is Connecting"
        );
    }

    #[gpui::test]
    fn intermittent_bot_refresh_failures_accumulate_rolling_backoff(cx: &mut gpui::TestAppContext) {
        let (shell, cx) = open(cx, state_path("bot-rolling-failure-backoff"));
        let remote_host = HostId::Remote("ssh-intermittent".into());
        let remote_spec = RemoteHostSpec {
            id: "ssh-intermittent".into(),
            label: "SSH Intermittent".into(),
            address: "ubuntu@ssh-intermittent".into(),
            port: None,
            identity_file: None,
            remote_socket: None,
        };
        let fail_flag = Arc::new(AtomicBool::new(true));
        let fail_bg = Arc::clone(&fail_flag);
        let remote_rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| {
            if fail_bg.load(Ordering::SeqCst) {
                return Err("unexpected end of file".to_owned());
            }
            match req {
                BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(Vec::new())),
                BotRpcRequest::ListItems { .. } => Ok(BotRpcResponse::Items(Vec::new())),
                BotRpcRequest::ListAccessRequests { .. } => {
                    Ok(BotRpcResponse::AccessRequests(Vec::new()))
                }
                BotRpcRequest::ListBotSessions { .. } => {
                    Ok(BotRpcResponse::BotSessions(Vec::new()))
                }
                BotRpcRequest::ListGroupSummaries => Ok(BotRpcResponse::GroupSummaries(Vec::new())),
                BotRpcRequest::ListSuggestions { .. } => {
                    Ok(BotRpcResponse::Suggestions(Vec::new()))
                }
                BotRpcRequest::ListBotFolders => Ok(BotRpcResponse::BotFolders(Vec::new())),
                _ => Ok(BotRpcResponse::Ok),
            }
        });

        let rh = remote_host.clone();
        shell.update(cx, |s, cx| {
            s.link = Link::Up;
            s.host_statuses = vec![(remote_spec, HostStatus::Connected)];
            s.bot_rpc_overrides.insert(rh.clone(), remote_rpc);
            s.refresh_bots_for_host(&rh, true, cx);
        });
        cx.run_until_parked();
        assert_eq!(
            shell.read_with(cx, |s, _| s.bot_refresh_failures[&remote_host].1),
            1
        );

        // Intervening success resets consecutive_failures to 0, but rolling window keeps count=1.
        fail_flag.store(false, Ordering::SeqCst);
        let rh2 = remote_host.clone();
        shell.update(cx, |s, cx| {
            s.refresh_bots_for_host(&rh2, true, cx);
        });
        cx.run_until_parked();
        assert_eq!(
            shell.read_with(cx, |s, _| s.bot_ui.hosts[&remote_host].consecutive_failures),
            0
        );

        // Second intermittent failure inside window escalates backoff beyond 2s (to 4s).
        fail_flag.store(true, Ordering::SeqCst);
        let rh3 = remote_host.clone();
        let before = std::time::Instant::now();
        shell.update(cx, |s, cx| {
            s.refresh_bots_for_host(&rh3, true, cx);
        });
        cx.run_until_parked();
        let (consec, window_count, retry_at) = shell.read_with(cx, |s, _| {
            (
                s.bot_ui.hosts[&remote_host].consecutive_failures,
                s.bot_refresh_failures[&remote_host].1,
                s.bot_ui.hosts[&remote_host].next_retry_at,
            )
        });
        assert_eq!(consec, 1);
        assert_eq!(window_count, 2);
        let delay = retry_at
            .expect("retry backoff must be armed")
            .saturating_duration_since(before);
        assert!(
            delay >= Duration::from_secs(3),
            "intermittent failure inside rolling window must back off to >= 4s, got {delay:?}"
        );
    }
}
