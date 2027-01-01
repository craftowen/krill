//! Sidebar Bots section, Orca parity: the fold strip, chats with their workers, collapse all,
//! Bot options, search results and the row's line.

use std::sync::Arc;

use gpui::{Modifiers, TestAppContext, VisualTestContext, px};
use krill_app_core::sidebar;
use krill_proto::SessionId;
use krill_proto::bots::{BotId, BotSessionSummary};
use krill_proto::control::{AgentState, AgentStatus};

use crate::shell::Shell;
use crate::shell::tests::{open, state_path};

struct Memory(sidebar::Snapshot);
impl sidebar::Source for Memory {
    fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
        Ok(self.0.clone())
    }
}

fn bot(
    id: &str,
    name: &str,
    desc: &str,
    sessions: Vec<BotSessionSummary>,
) -> krill_bots_ui::bots::SidebarBot {
    let mut cfg = krill_proto::bots::BotConfig::new(
        BotId::new(id).unwrap(),
        name,
        "claude",
        1_700_000_000_000,
    )
    .unwrap();
    cfg.avatar = Some("B1".to_owned());
    desc.clone_into(&mut cfg.description);
    let mut row = krill_bots_ui::bots::rpc::sidebar_snapshot(&[cfg], &[], &[], &sessions)
        .bots
        .remove(0);
    row.sessions = sessions;
    row
}

fn chat(bot: &str, sid: u64, label: &str) -> BotSessionSummary {
    BotSessionSummary {
        session_id: SessionId(sid),
        bot_id: BotId::new(bot).unwrap(),
        link_id: None,
        pid: 1,
        live: true,
        working: false,
        label: label.to_owned(),
        created_at_ms: 1_700_000_000_000,
        kind: krill_proto::bots::BotSessionKind::Home,
        last_error: None,
        last_message: None,
        last_activity_at_ms: 0,
        engine_mode: krill_proto::bots::BotEngineMode::Pty,
        lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
        active_agent_id: None,
        staged_agent_id: None,
    }
}

fn session(
    id: u64,
    state: AgentState,
    title: Option<&str>,
    worktree: Option<&str>,
) -> sidebar::Session {
    sidebar::Session {
        id: SessionId(id),
        status: AgentStatus {
            state,
            agent: "claude".into(),
            title: title.map(str::to_owned),
            ..AgentStatus::UNKNOWN
        },
        worktree: worktree.map(std::path::PathBuf::from),
        cwd: None,
        account: None,
    }
}

fn worker_store(
    coordinator: u64,
    worker: u64,
    cwd: &str,
) -> krill_proto::orchestration::OrchestrationStore {
    use krill_proto::orchestration::{
        Dispatch, DispatchStatus, OrchestrationStore, Run, RunStatus,
    };
    OrchestrationStore {
        runs: vec![Run {
            id: "r1".into(),
            title: "release".into(),
            coordinator_session_id: Some(coordinator),
            status: RunStatus::Active,
            created_at_ms: 0,
            updated_at_ms: 0,
        }],
        dispatches: vec![Dispatch {
            id: "d1".into(),
            run_id: "r1".into(),
            task_id: None,
            worker_name: "release".into(),
            agent: "claude".into(),
            session_id: Some(worker),
            depth: 1,
            cwd: cwd.into(),
            prompt: String::new(),
            status: DispatchStatus::Active,
            summary: None,
            archived_output: None,
            started_at_ms: 0,
            ended_at_ms: None,
            release_state: krill_proto::orchestration::DispatchReleaseState::default(),
            session_origin: krill_proto::orchestration::DispatchSessionOrigin::default(),
            model: None,
            effort: None,
            retry_of: None,
            request_id: None,
        }],
        ..OrchestrationStore::default()
    }
}

fn setup<'a>(
    cx: &'a mut TestAppContext,
    name: &str,
) -> (gpui::Entity<Shell>, &'a mut VisualTestContext) {
    let (view, cx) = open(cx, state_path(name));
    cx.simulate_resize(gpui::size(px(1400.), px(1000.)));
    let wt = "/repo/krill/.worktrees/release";
    let snapshot = sidebar::Snapshot {
        sessions: vec![
            session(21, AgentState::Done, Some("Fixed the search"), None),
            session(22, AgentState::Waiting, None, None),
            session(31, AgentState::Working, None, Some(wt)),
            session(41, AgentState::Done, None, None),
        ],
        trees: std::collections::BTreeMap::from([(
            std::path::PathBuf::from("/repo/krill"),
            vec![std::path::PathBuf::from(wt)],
        )]),
    };
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.orch_snapshot = Arc::new(worker_store(21, 31, wt));
            s.sidebar
                .update(cx, |b, cx| b.connect_source(Arc::new(Memory(snapshot)), cx));
            let krill = bot(
                "krill",
                "Krill bot",
                "Ships releases",
                vec![chat("krill", 21, ""), chat("krill", 22, "Claude Chat")],
            );
            let mut paused = bot(
                "zed",
                "Alpha shop",
                "Finds prices",
                vec![chat("zed", 41, "")],
            );
            paused.paused = true;
            s.apply_sidebar_bots(0, vec![krill, paused], cx);
        });
    });
    cx.run_until_parked();
    (view, cx)
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let at = cx.debug_bounds(selector).expect(selector).center();
    cx.simulate_click(at, Modifiers::default());
    cx.run_until_parked();
}

#[gpui::test]
fn bot_chats_fold_their_workers_and_rows_say_what_needs_you(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, "bot-sidebar-orca-tree");
    // Single-chat-per-bot: sidebar bots render as a single row with no expanded sub-chat tree.
    assert!(cx.debug_bounds("bot-row-krill").is_some());
    assert!(
        cx.debug_bounds("bot-chat-21").is_none(),
        "Home chat must not expand under sidebar bot row"
    );
    assert!(
        cx.debug_bounds("bot-chat-22").is_none(),
        "side chat must not expand under sidebar bot row"
    );
    assert!(
        cx.debug_bounds("bot-fold-krill").is_none(),
        "sidebar bot row must not expose a fold toggle"
    );
    assert!(
        cx.debug_bounds("bot-worker-d1").is_none(),
        "workers must not expand as a sub-tree under sidebar bot row"
    );
    // Row facts still aggregate replying status and worker counts for the single row summary.
    cx.update(|_, cx| {
        let s = view.read(cx);
        let facts = s.bot_facts(&s.sidebar_bots[0], None, cx);
        assert_eq!(
            facts.line,
            Some(krill_bots_ui::bots::sidebar_view::RowLine::Replying(Some(
                "Claude Chat".to_owned()
            )))
        );
        assert_eq!(
            facts.chats[0].workers.len(),
            1,
            "Home Chat started the worker"
        );
    });
    // Clicking the bot row always opens its single Home chat without showing the top tab bar.
    click(cx, "bot-row-krill");
    cx.update(|_, cx| {
        let s = view.read(cx);
        assert!(s.is_single_bot_chat_focused());
        assert_eq!(
            s.focused_session(),
            Some((krill_app_core::hosts::HostId::Local, SessionId(21)))
        );
    });
    assert!(
        cx.debug_bounds("titlebar").is_none(),
        "single bot Home chat must hide the top tab bar"
    );
}

#[gpui::test]
fn bot_options_sort_and_hide_and_search_lists_matches(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, "bot-sidebar-orca-options");
    let top = |cx: &mut VisualTestContext, id: &'static str| cx.debug_bounds(id).map(|b| b.top());
    // Manual keeps krilld's order; Name puts Alpha first.
    assert!(top(cx, "bot-row-krill") < top(cx, "bot-row-zed"));
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let mut v = s.bot_view(cx);
            v.sort = krill_bots_ui::bots::sidebar_view::BotSidebarSort::Name;
            s.set_bot_view(v, cx);
        });
    });
    cx.run_until_parked();
    assert!(top(cx, "bot-row-zed") < top(cx, "bot-row-krill"));
    // Hide paused bots, with the options badge counting it.
    assert!(cx.debug_bounds("bots-options-badge").is_none());
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let mut v = s.bot_view(cx);
            v.hide_paused = true;
            s.set_bot_view(v, cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("bot-row-zed").is_none());
    assert!(cx.debug_bounds("bots-options-badge").is_some());
    // Search: a hidden paused bot matching by name is counted, with "Show", which lists it.
    click(cx, "bots-section-search");
    cx.simulate_input("alpha");
    cx.run_until_parked();
    assert!(cx.debug_bounds("bot-search-result-zed").is_none());
    assert!(cx.debug_bounds("bots-search-paused").is_some());
    click(cx, "bots-search-show-paused");
    assert!(cx.debug_bounds("bot-search-result-zed").is_some());
    assert!(
        cx.debug_bounds("bot-row-krill").is_none(),
        "results replace the list"
    );
    click(cx, "bot-search-result-zed");
    assert!(cx.debug_bounds("bots-search-results").is_none());
}

fn group_rpc(
    recorded: Arc<std::sync::Mutex<Vec<String>>>,
    room_view: krill_proto::bots::BotGroupRoomView,
    items: Vec<krill_proto::bots::BotItem>,
) -> krill_bots_ui::bots::BotRpcCall {
    use krill_proto::bots::{BotGroupThread, BotGroupView, BotRpcRequest, BotRpcResponse};
    let base_view = room_view.clone();
    Arc::new(move |req| match req {
        BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(vec![])),
        BotRpcRequest::ListGroupSummaries => Ok(BotRpcResponse::GroupSummaries(vec![])),
        BotRpcRequest::ReadGroupRoom { .. } => Ok(BotRpcResponse::GroupRoom(room_view.clone())),
        BotRpcRequest::ListItems { .. } => Ok(BotRpcResponse::Items(items.clone())),
        BotRpcRequest::CreateGroup { name, bot_ids, .. } => {
            recorded
                .lock()
                .expect("record lock")
                .push(format!("create:{name}:{}", bot_ids.len()));
            let created = krill_proto::bots::BotGroupChat {
                id: "grp-new".to_owned(),
                name: name.clone(),
                bot_ids: bot_ids.clone(),
                description: String::new(),
                created_at_ms: 1_700_000_000_100,
                updated_at_ms: 1_700_000_000_100,
            };
            Ok(BotRpcResponse::Group(created))
        }
        BotRpcRequest::NewGroupThread { group_id, title } => {
            recorded
                .lock()
                .expect("record lock")
                .push(format!("thread:{group_id}:{title:?}"));
            let mut g = base_view.group.clone();
            g.id.clone_from(group_id);
            Ok(BotRpcResponse::GroupView(BotGroupView {
                group: g,
                threads: vec![BotGroupThread {
                    thread_id: "thr-new".to_owned(),
                    group_id: group_id.clone(),
                    title: title.clone().unwrap_or_else(|| "Follow-up".to_owned()),
                    created_at_ms: 1_700_000_000_200,
                    updated_at_ms: 1_700_000_000_200,
                }],
                messages: Vec::new(),
                active_run: false,
            }))
        }
        BotRpcRequest::SetGroupReplyAudience { group_id, audience } => {
            recorded
                .lock()
                .expect("record lock")
                .push(format!("audience:{group_id}:{audience:?}"));
            Ok(BotRpcResponse::GroupReplyAudienceUpdated {
                group_id: group_id.clone(),
                audience: audience.clone(),
            })
        }
        BotRpcRequest::SendGroupMessageWithAudience {
            group_id,
            text,
            audience,
            ..
        } => {
            recorded
                .lock()
                .expect("record lock")
                .push(format!("send:{group_id}:{text}:{audience:?}"));
            Ok(BotRpcResponse::GroupMessagePosted {
                message: krill_proto::bots::BotGroupMessage {
                    message_id: "m-sent".to_owned(),
                    group_id: group_id.clone(),
                    thread_id: "thr-main".to_owned(),
                    sender_id: "owner".to_owned(),
                    sender_name: "You".to_owned(),
                    body: text.clone(),
                    mentions: Vec::new(),
                    created_at_ms: 1_700_000_000_300,
                    in_progress: false,
                },
                dispatched_bots: Vec::new(),
            })
        }
        BotRpcRequest::StopGroupMember {
            group_id, bot_id, ..
        } => {
            recorded
                .lock()
                .expect("record lock")
                .push(format!("stop:{group_id}:{bot_id:?}"));
            Ok(BotRpcResponse::Ok)
        }
        BotRpcRequest::DeleteGroup { group_id } => {
            recorded
                .lock()
                .expect("record lock")
                .push(format!("delete:{group_id}"));
            Ok(BotRpcResponse::Ok)
        }
        _ => Ok(BotRpcResponse::Ok),
    })
}

#[gpui::test]
fn group_sidebar_row_create_dialog_search_and_open_page(cx: &mut TestAppContext) {
    use krill_proto::bots::{
        BotGroupChat, BotGroupMessage, BotGroupReplyAudience, BotGroupRoomView, BotGroupSummary,
        BotGroupThread,
    };

    let (view, cx) = setup(cx, "bot-group-create-and-search");
    let group = BotGroupChat {
        id: "grp-1".to_owned(),
        name: "Release Crew".to_owned(),
        bot_ids: vec![BotId::new("krill").unwrap(), BotId::new("zed").unwrap()],
        description: String::new(),
        created_at_ms: 1_700_000_000_010,
        updated_at_ms: 1_700_000_000_010,
    };
    let summary = BotGroupSummary {
        group: group.clone(),
        reply_audience: BotGroupReplyAudience::Mentions,
        threads: vec![BotGroupThread {
            thread_id: "thr-main".to_owned(),
            group_id: "grp-1".to_owned(),
            title: "Main thread".to_owned(),
            created_at_ms: 1_700_000_000_010,
            updated_at_ms: 1_700_000_000_010,
        }],
        latest_message: Some(BotGroupMessage {
            message_id: "m0".to_owned(),
            group_id: "grp-1".to_owned(),
            thread_id: "thr-main".to_owned(),
            sender_id: "krill".to_owned(),
            sender_name: "Krill bot".to_owned(),
            body: "Standing by".to_owned(),
            mentions: Vec::new(),
            created_at_ms: 1_700_000_000_020,
            in_progress: false,
        }),
        active_turns: Vec::new(),
    };
    let room_view = BotGroupRoomView {
        group,
        reply_audience: BotGroupReplyAudience::Mentions,
        threads: summary.threads.clone(),
        active_thread_id: Some("thr-main".to_owned()),
        messages: summary.latest_message.iter().cloned().collect(),
        has_earlier: false,
        active_turns: Vec::new(),
    };
    let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
    let rpc = group_rpc(recorded.clone(), room_view, Vec::new());

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let bots = s.sidebar_bots.clone();
            s.bot_rpc_override = Some(rpc);
            s.apply_sidebar_state(0, bots, vec![summary], cx);
        });
    });
    cx.run_until_parked();

    assert!(cx.debug_bounds("bot-group-row-grp-1").is_some());

    // Group search hit opens the Bot Group Page & BotGroupItemsPanel.
    click(cx, "bots-section-search");
    cx.simulate_input("Release");
    cx.run_until_parked();
    assert!(cx.debug_bounds("bot-group-search-result-grp-1").is_some());
    click(cx, "bot-group-search-result-grp-1");
    assert!(cx.debug_bounds("bot-group-page").is_some());
    assert!(cx.debug_bounds("group-composer-card").is_some());
    assert!(cx.debug_bounds("group-reply-picker").is_some());
    assert!(cx.debug_bounds("bot-group-panel").is_some());
    assert!(cx.debug_bounds("bot-group-panel-header").is_some());
    assert!(cx.debug_bounds("bot-group-panel-members-btn").is_some());
    assert!(cx.debug_bounds("bot-group-panel-filter").is_some());

    // Open BotGroupMembersDialog (`New group`), pick 2 bots, accept suggested name, and submit.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| s.open_new_group_dialog(window, cx));
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("bot-group-members-dialog").is_some());
    click(cx, "group-member-pick-krill");
    click(cx, "group-member-pick-zed");
    assert!(cx.debug_bounds("group-name-suggestion").is_some());
    click(cx, "group-name-suggestion");
    click(cx, "group-dialog-submit");
    assert!(cx.debug_bounds("bot-group-members-dialog").is_none());

    let log = recorded.lock().expect("log lock");
    assert!(
        log.iter().any(|e| e == "create:Krill bot & Alpha shop:2"),
        "expected CreateGroup RPC in log, got {log:?}"
    );
}

#[gpui::test]
fn group_page_turns_peer_handoff_reply_picker_and_panel_filters(cx: &mut TestAppContext) {
    use krill_proto::bots::{
        BotGroupChat, BotGroupMessage, BotGroupReplyAudience, BotGroupRoomView, BotGroupSummary,
        BotGroupThread, BotGroupTurnInfo, BotItem, BotItemEvent, BotItemEventKind, BotItemLink,
        BotItemStatus,
    };

    let (view, cx) = setup(cx, "bot-group-page-features");
    let krill_id = BotId::new("krill").unwrap();
    let zed_id = BotId::new("zed").unwrap();
    let group = BotGroupChat {
        id: "grp-release".to_owned(),
        name: "Ops Team".to_owned(),
        bot_ids: vec![krill_id.clone(), zed_id.clone()],
        description: String::new(),
        created_at_ms: 1_700_000_000_010,
        updated_at_ms: 1_700_000_000_050,
    };
    let summary = BotGroupSummary {
        group: group.clone(),
        reply_audience: BotGroupReplyAudience::Mentions,
        threads: vec![BotGroupThread {
            thread_id: "thr-main".to_owned(),
            group_id: "grp-release".to_owned(),
            title: "Main thread".to_owned(),
            created_at_ms: 1_700_000_000_010,
            updated_at_ms: 1_700_000_000_050,
        }],
        latest_message: None,
        active_turns: vec![BotGroupTurnInfo {
            group_id: "grp-release".to_owned(),
            thread_id: "thr-main".to_owned(),
            bot_id: zed_id.clone(),
            session_id: SessionId(41),
            message_id: "m3".to_owned(),
            started_at_ms: 1_700_000_000_045,
        }],
    };
    let room_view = BotGroupRoomView {
        group: group.clone(),
        reply_audience: BotGroupReplyAudience::Mentions,
        threads: summary.threads.clone(),
        active_thread_id: Some("thr-main".to_owned()),
        messages: vec![
            BotGroupMessage {
                message_id: "m1".to_owned(),
                group_id: "grp-release".to_owned(),
                thread_id: "thr-main".to_owned(),
                sender_id: "owner".to_owned(),
                sender_name: "You".to_owned(),
                body: "Verify deploy @krill".to_owned(),
                mentions: vec![krill_id.clone()],
                created_at_ms: 1_700_000_000_020,
                in_progress: false,
            },
            BotGroupMessage {
                message_id: "m2".to_owned(),
                group_id: "grp-release".to_owned(),
                thread_id: "thr-main".to_owned(),
                sender_id: "krill".to_owned(),
                sender_name: "Krill bot".to_owned(),
                body: "Passed unit checks; @zed please deploy.".to_owned(),
                mentions: vec![zed_id.clone()],
                created_at_ms: 1_700_000_000_030,
                in_progress: false,
            },
            BotGroupMessage {
                message_id: "m3".to_owned(),
                group_id: "grp-release".to_owned(),
                thread_id: "thr-main".to_owned(),
                sender_id: "zed".to_owned(),
                sender_name: "Alpha shop".to_owned(),
                body: "Deploying package…".to_owned(),
                mentions: Vec::new(),
                created_at_ms: 1_700_000_000_045,
                in_progress: true,
            },
        ],
        has_earlier: true,
        active_turns: summary.active_turns.clone(),
    };
    let group_item = BotItem {
        uid: "item-group-1".to_owned(),
        number: 1,
        owner_bot_id: krill_id,
        title: "Release notes check".to_owned(),
        description: Some("Tracked from grp-release".to_owned()),
        done_means: None,
        status: BotItemStatus::NeedsYou,
        close_note: None,
        links: vec![BotItemLink::Url("krill://group/grp-release".to_owned())],
        events: vec![BotItemEvent {
            id: 1,
            item_uid: "item-group-1".to_owned(),
            actor: krill_proto::bots::BotItemActor::Owner { device: None },
            kind: BotItemEventKind::Made,
            text: "Created in grp-release".to_owned(),
            decisions: Vec::new(),
            created_at_ms: 1_700_000_000_025,
        }],
        snoozed_until_ms: None,
        version: 1,
        last_activity_at_ms: 1_700_000_000_025,
        created_at_ms: 1_700_000_000_025,
        updated_at_ms: 1_700_000_000_025,
        closed_at_ms: None,
        waiting_reason: None,
        waiting_since_ms: None,
    };
    let external_item = BotItem {
        uid: "item-other-2".to_owned(),
        number: 2,
        owner_bot_id: zed_id,
        title: "Price watch scan".to_owned(),
        description: Some("Separate schedule".to_owned()),
        done_means: None,
        status: BotItemStatus::Working,
        close_note: None,
        links: Vec::new(),
        events: Vec::new(),
        snoozed_until_ms: None,
        version: 1,
        last_activity_at_ms: 1_700_000_000_020,
        created_at_ms: 1_700_000_000_020,
        updated_at_ms: 1_700_000_000_020,
        closed_at_ms: None,
        waiting_reason: None,
        waiting_since_ms: None,
    };

    let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
    let rpc = group_rpc(recorded.clone(), room_view, vec![group_item, external_item]);

    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let bots = s.sidebar_bots.clone();
            s.bot_rpc_override = Some(rpc);
            s.apply_sidebar_state(0, bots, vec![summary], cx);
            s.open_bot_group("grp-release", None, Some(window), cx);
        });
    });
    cx.run_until_parked();

    assert!(cx.debug_bounds("bot-group-page").is_some());
    assert!(cx.debug_bounds("group-load-earlier").is_some());
    assert!(cx.debug_bounds("group-peer-request").is_some());
    assert!(cx.debug_bounds("grp-turn-krill").is_some());
    assert!(cx.debug_bounds("grp-turn-zed").is_some());
    assert!(cx.debug_bounds("grp-turn-stop").is_some());
    assert!(cx.debug_bounds("group-composer-stop").is_some());

    // Clicking Reply on krill inserts `@krill `, and typing `@kr` keeps mention popup reachable.
    click(cx, "grp-turn-reply");
    assert!(cx.debug_bounds("group-composer-send").is_some());
    click(cx, "group-composer-send");

    // Scope starts at `ThisGroup` (`item-group-1` only) and expands on `AllTheirWork`.
    assert!(cx.debug_bounds("bot-group-items-list").is_some());
    cx.update(|_, cx| {
        let panel_view = view.update(cx, Shell::bot_panel_view).unwrap();
        assert_eq!(panel_view.read(cx).group_filter_counts().0[0].1, 1);
        panel_view.update(cx, |v, cx| {
            v.set_group_chat_scope(
                krill_bots_ui::bots::group_panel::GroupChatScope::AllTheirWork,
                cx,
            );
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        let panel_view = view.update(cx, Shell::bot_panel_view).unwrap();
        let total: usize = panel_view
            .read(cx)
            .group_filter_counts()
            .0
            .iter()
            .map(|(_, c)| *c)
            .sum();
        assert_eq!(total, 2, "AllTheirWork shows both member bots' items");
    });

    // Delete confirmation modal sends `DeleteGroup`.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.bot_ui.delete_group = Some((krill_app_core::hosts::HostId::Local, group));
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("bot-group-delete-dialog").is_some());
    click(cx, "bot-group-delete-confirm");
    assert!(cx.debug_bounds("bot-group-delete-dialog").is_none());

    let log = recorded.lock().expect("log lock");
    assert!(log.iter().any(|e| e.starts_with("send:grp-release:")));
    assert!(log.iter().any(|e| e == "delete:grp-release"));
}

#[test]
fn bot_fold_mark_priority_matches_orca() {
    use super::rows::bot_fold_mark;
    // Unfolded: only the bot's own work shows a spinner on the fold strip.
    assert_eq!(bot_fold_mark(false, false, None), None);
    assert_eq!(bot_fold_mark(false, false, Some(AgentState::Waiting)), None);
    assert_eq!(bot_fold_mark(false, false, Some(AgentState::Working)), None);
    assert_eq!(bot_fold_mark(false, true, None), Some(AgentState::Working));
    assert_eq!(
        bot_fold_mark(false, true, Some(AgentState::Waiting)),
        Some(AgentState::Working)
    );
    // Folded: waiting worker outranks bot working, which outranks folded working worker.
    assert_eq!(
        bot_fold_mark(true, true, Some(AgentState::Waiting)),
        Some(AgentState::Waiting)
    );
    assert_eq!(
        bot_fold_mark(true, true, Some(AgentState::Working)),
        Some(AgentState::Working)
    );
    assert_eq!(
        bot_fold_mark(true, false, Some(AgentState::Working)),
        Some(AgentState::Working)
    );
    assert_eq!(bot_fold_mark(true, false, None), None);
}

#[test]
fn bot_row_name_keeps_room_and_bare_agent_titles_never_show() {
    use super::rows::{bot_name_min_width, is_bare_agent_title};
    // DESK-1: a long name keeps 64px next to the host pill; a short one reserves no slack.
    assert!((bot_name_min_width("AI오웬 서버 봇 이름이 아주 김") - 64.).abs() < f32::EPSILON);
    assert!(bot_name_min_width("Al") < 20.);
    assert!(bot_name_min_width("봇") > bot_name_min_width("b"));
    // DESK-11: every agent's bare name is a non-title, the same list for both activity lines.
    for bare in [
        "agy",
        "Claude",
        "codex",
        "opencode",
        "opencode2",
        "pi",
        "cursor",
        "gemini",
    ] {
        assert!(is_bare_agent_title(bare), "{bare}");
    }
    assert!(!is_bare_agent_title("Fix the login page"));
}

#[test]
fn collapsed_preview_fits_faces_beside_only_the_edges_shown() {
    use super::header::compute_collapsed_track_window as track;
    // 240pt sidebar: 152px for the track. Five faces fit outright.
    let all = track(5, 0, 152.);
    assert!(!all.overflow);
    assert_eq!((all.first_full, all.end_full), (0, 5));
    // Six overflow: the start keeps room for the right edge only.
    let start = track(6, 0, 152.);
    assert_eq!((start.before, start.end_full, start.after), (0, 3, 3));
    // The middle shows both edges, so fewer whole faces.
    let mid = track(6, 1, 152.);
    assert_eq!(
        (mid.before, mid.first_full, mid.end_full, mid.after),
        (1, 1, 2, 4)
    );
    // The end clamps to the last page, left edge only.
    let end = track(6, 99, 152.);
    assert_eq!(
        (end.offset, end.end_full, end.after, end.before),
        (3, 6, 0, 3)
    );
    // However narrow, one face shows.
    let tiny = track(6, 0, 20.);
    assert_eq!(tiny.end_full - tiny.first_full, 1);
    assert_eq!(track(0, 0, 152.).end_visible, 0);
}

#[test]
fn bot_panel_tabs_step_and_chats_age_by_activity() {
    use crate::shell::bot_panel::{
        BotPanelTab, chat_activity_secs, chat_allows_rerun_or_takeover, compact_panel_tabs,
    };
    // DESK-8: arrows wrap along Home / Connectors / Chats / Files; narrow panels go icon-only.
    assert_eq!(BotPanelTab::Home.step(1), BotPanelTab::Connectors);
    assert_eq!(BotPanelTab::Home.step(-1), BotPanelTab::Files);
    assert_eq!(BotPanelTab::Files.step(1), BotPanelTab::Home);
    assert!(compact_panel_tabs(240.));
    assert!(!compact_panel_tabs(320.));
    // DESK-24: the last activity wins over creation, as in the sidebar.
    assert_eq!(chat_activity_secs(Some(5_000_000_000), 1_000), 5);
    assert_eq!(chat_activity_secs(Some(0), 7_000), 7);
    assert_eq!(chat_activity_secs(None, 7_000), 7);
    assert!(chat_allows_rerun_or_takeover(false, false));
    assert!(!chat_allows_rerun_or_takeover(true, false));
    assert!(!chat_allows_rerun_or_takeover(false, true));
}

#[gpui::test]
fn working_bot_row_shows_one_spinner_at_row_end_and_aligns_with_group_row(cx: &mut TestAppContext) {
    use krill_proto::bots::{
        BotGroupChat, BotGroupReplyAudience, BotGroupSummary, BotGroupTurnInfo,
    };

    let (view, cx) = open(cx, state_path("bot-sidebar-one-spinner"));
    cx.simulate_resize(gpui::size(px(1400.), px(1000.)));
    let wt = "/repo/krill/.worktrees/release";
    let snapshot = sidebar::Snapshot {
        sessions: vec![
            session(21, AgentState::Working, None, None),
            session(31, AgentState::Working, None, Some(wt)),
            session(41, AgentState::Done, None, None),
            session(51, AgentState::Working, None, Some(wt)),
        ],
        trees: std::collections::BTreeMap::from([(
            std::path::PathBuf::from("/repo/krill"),
            vec![std::path::PathBuf::from(wt)],
        )]),
    };
    let group = BotGroupChat {
        id: "grp-work".to_owned(),
        name: "Release Crew".to_owned(),
        bot_ids: vec![BotId::new("scout").unwrap(), BotId::new("idle").unwrap()],
        description: String::new(),
        created_at_ms: 1_700_000_000_010,
        updated_at_ms: 1_700_000_000_010,
    };
    let group_summary = BotGroupSummary {
        group,
        reply_audience: BotGroupReplyAudience::Mentions,
        threads: Vec::new(),
        latest_message: None,
        active_turns: vec![BotGroupTurnInfo {
            group_id: "grp-work".to_owned(),
            thread_id: "thr-main".to_owned(),
            bot_id: BotId::new("scout").unwrap(),
            session_id: SessionId(21),
            message_id: "m1".to_owned(),
            started_at_ms: 1_700_000_000_020,
        }],
    };
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let mut store = worker_store(21, 31, wt);
            // Idle bot's folded worker (session 51) is working.
            store.runs.push(krill_proto::orchestration::Run {
                id: "r2".into(),
                title: "check".into(),
                coordinator_session_id: Some(41),
                status: krill_proto::orchestration::RunStatus::Active,
                created_at_ms: 0,
                updated_at_ms: 0,
            });
            store.dispatches.push(krill_proto::orchestration::Dispatch {
                id: "d2".into(),
                run_id: "r2".into(),
                task_id: None,
                worker_name: "check".into(),
                agent: "claude".into(),
                session_id: Some(51),
                depth: 1,
                cwd: wt.into(),
                prompt: String::new(),
                status: krill_proto::orchestration::DispatchStatus::Active,
                summary: None,
                archived_output: None,
                started_at_ms: 0,
                ended_at_ms: None,
                release_state: krill_proto::orchestration::DispatchReleaseState::default(),
                session_origin: krill_proto::orchestration::DispatchSessionOrigin::default(),
                model: None,
                effort: None,
                retry_of: None,
                request_id: None,
            });
            s.orch_snapshot = Arc::new(store);
            s.sidebar
                .update(cx, |b, cx| b.connect_source(Arc::new(Memory(snapshot)), cx));
            let mut scout_chat = chat("scout", 21, "");
            scout_chat.working = true;
            let scout = bot("scout", "Scout", "Checks nightly", vec![scout_chat]);
            let idle = bot(
                "idle",
                "Idle",
                "Has working worker",
                vec![chat("idle", 41, "")],
            );
            let bare = bot("bare", "Bare", "No chats yet", vec![]);
            s.apply_sidebar_state(0, vec![scout, idle, bare], vec![group_summary], cx);
        });
    });
    cx.run_until_parked();

    // Single-chat-per-bot: sidebar bots have no fold toggle/fold marks, while group rows
    // and working bots keep their trailing working spinner column.
    assert!(cx.debug_bounds("bot-row-scout").is_some());
    assert!(cx.debug_bounds("bot-fold-idle").is_none());
    assert!(cx.debug_bounds("bot-fold-scout").is_none());
    assert!(cx.debug_bounds("bot-fold-bare").is_none());
    assert!(
        cx.debug_bounds("bot-row-working-mark-scout").is_some(),
        "working bot must keep trailing spinner mark"
    );
    assert!(
        cx.debug_bounds("bot-row-working-mark-group-grp-work")
            .is_some(),
        "working group row must keep trailing spinner mark"
    );
    let scout_mark = cx
        .debug_bounds("bot-row-working-mark-scout")
        .expect("scout working mark");
    let group_mark = cx
        .debug_bounds("bot-row-working-mark-group-grp-work")
        .expect("group working mark");
    let delta = (f32::from(scout_mark.left()) - f32::from(group_mark.left())).abs();
    assert!(
        delta <= 2.0,
        "trailing working mark should align between bot and group rows: bot={} group={}",
        scout_mark.left(),
        group_mark.left()
    );
}

#[gpui::test]
fn collapsed_bot_preview_stays_next_to_bots_label(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, "bot-sidebar-collapsed-left");
    // Leave only one bot so centering vs left-alignment is unmistakable.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let one = s.sidebar_bots[0].clone();
            s.apply_sidebar_bots(0, vec![one], cx);
            s.bot_ui.collapsed = true;
            cx.notify();
        });
    });
    cx.run_until_parked();

    let title = cx.debug_bounds("bots-section-title").expect("Bots label");
    let preview = cx
        .debug_bounds("bots-collapsed-preview")
        .expect("collapsed preview container");
    let face = cx
        .debug_bounds("bots-collapsed-krill")
        .expect("collapsed bot face");
    assert!(
        preview.size.width > px(80.),
        "preview fills remaining header width"
    );
    assert!(
        face.left() >= title.right(),
        "collapsed bot sits to the right of the Bots label"
    );
    assert!(
        face.left() - title.right() <= px(16.),
        "collapsed bot stays flush next to the Bots label, not centered: title_right={} face_left={} preview_width={}",
        title.right(),
        face.left(),
        preview.size.width
    );
}

#[gpui::test]
fn bot_sidebar_times_match_projects_size_and_folded_avatars_show_blue_unread_dot(
    cx: &mut TestAppContext,
) {
    use krill_proto::bots::{
        BotGroupChat, BotGroupMessage, BotGroupReplyAudience, BotGroupSummary,
    };

    let (view, cx) = setup(cx, "bot-sidebar-time-and-unread-dot");
    let now_ms = u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX);
    let activity_ms = now_ms.saturating_sub(60_000);
    let group_summary = BotGroupSummary {
        group: BotGroupChat {
            id: "grp-time".into(),
            name: "Ops Team".into(),
            bot_ids: vec![BotId::new("krill").unwrap()],
            description: String::new(),
            created_at_ms: now_ms.saturating_sub(120_000),
            updated_at_ms: activity_ms,
        },
        reply_audience: BotGroupReplyAudience::Mentions,
        threads: Vec::new(),
        latest_message: Some(BotGroupMessage {
            message_id: "m-time-1".into(),
            group_id: "grp-time".into(),
            thread_id: "thr-main".into(),
            sender_id: "owner".into(),
            sender_name: "Owner".into(),
            body: "Checking status".into(),
            mentions: Vec::new(),
            created_at_ms: activity_ms,
            in_progress: false,
        }),
        active_turns: Vec::new(),
    };
    let mut sess = session(
        10,
        AgentState::Done,
        Some("Checked nightly"),
        Some("/repo/krill"),
    );
    sess.status.since_unix_ns = activity_ms.saturating_mul(1_000_000);
    let snapshot = sidebar::Snapshot {
        sessions: vec![sess],
        trees: std::collections::BTreeMap::new(),
    };
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.sidebar.update(cx, |sb, cx| {
                sb.connect_source(Arc::new(Memory(snapshot)), cx);
            });
            let mut c = chat("krill", 10, "");
            c.created_at_ms = activity_ms;
            let mut b = bot("krill", "Krill", "Watches builds", vec![c]);
            b.updated_at_ms = activity_ms;
            s.apply_sidebar_state(0, vec![b], vec![group_summary], cx);
            // Mark session 10 unread via Sidebar unread state.
            s.sidebar.update(cx, |sb, cx| {
                sb.mark_session_unread(&krill_app_core::hosts::HostId::Local, SessionId(10), cx);
            });
            cx.notify();
        });
    });
    cx.run_until_parked();

    // Bot row and group row times render at TEXT_2XS (<= 14px tall); chat tree is no longer shown.
    let bot_age = cx.debug_bounds("bot-row-age-krill").expect("bot row age");
    let group_age = cx
        .debug_bounds("bot-group-row-age-grp-time")
        .expect("group row age");
    assert!(cx.debug_bounds("bot-chat-age-10").is_none());
    assert!(
        bot_age.size.height <= px(14.),
        "bot row age should use TEXT_2XS height, got {:?}",
        bot_age.size.height
    );
    assert!(
        group_age.size.height <= px(14.),
        "group row age should use TEXT_2XS height, got {:?}",
        group_age.size.height
    );

    // Commit 9 (490ec49b): collapsing Bots shows the blue unread alert dot on the unread avatar.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.bot_ui.collapsed = true;
            cx.notify();
        });
    });
    cx.run_until_parked();
    let dot = cx
        .debug_bounds("bots-collapsed-unread-krill")
        .expect("folded bot avatar must display unread dot");
    assert_eq!(dot.size.width, px(10.), "6px dot + 2px ring on each side");
    assert_eq!(dot.size.height, px(10.), "6px dot + 2px ring on each side");
}

#[gpui::test]
fn remote_host_bot_chat_workers_render_open_by_default_and_fold_cleanly(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("bot-sidebar-remote-workers"));
    cx.simulate_resize(gpui::size(px(1400.), px(1000.)));
    let remote_host = krill_app_core::hosts::HostId::Remote("studio".into());
    let wt = "/remote/krill/.worktrees/fix-ui";
    let remote_snapshot = sidebar::Snapshot {
        sessions: vec![
            session(21, AgentState::Done, Some("Checked remote PR"), None),
            session(31, AgentState::Working, None, Some(wt)),
        ],
        trees: std::collections::BTreeMap::from([(
            std::path::PathBuf::from("/remote/krill"),
            vec![std::path::PathBuf::from(wt)],
        )]),
    };
    let store = Arc::new(worker_store(21, 31, wt));
    let remote_bot = bot(
        "remote-krill",
        "Remote Krill",
        "Runs on studio",
        vec![chat("remote-krill", 21, "")],
    );
    let remote_bot_meta = remote_bot.session_meta();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.launch_host = remote_host.clone();
            s.remote_orch_snapshots
                .insert(remote_host.clone(), store.clone());
            s.sidebar.update(cx, |sb, cx| {
                sb.set_remote_snapshot_for_test(
                    "studio",
                    krill_app_core::hosts::HostStatus::Connected,
                    remote_snapshot,
                    cx,
                );
                sb.set_bot_sessions(
                    remote_host.clone(),
                    std::collections::BTreeMap::from([(SessionId(21), remote_bot_meta)]),
                    cx,
                );
                let rows_before = sb.row_count();
                sb.set_remote_orchestration(remote_host.clone(), store, cx);
                assert!(
                    sb.row_count() < rows_before,
                    "remote bot worker worktree should be hidden from Projects ({} -> {})",
                    rows_before,
                    sb.row_count()
                );
            });
            s.apply_sidebar_bots(0, vec![remote_bot], cx);
        });
    });
    cx.run_until_parked();

    // Single-chat-per-bot: remote bot row stays one row without expanding sub-chats or workers,
    // while `bot_facts` keeps the remote worker summary intact.
    assert!(cx.debug_bounds("bot-chat-21").is_none());
    assert!(cx.debug_bounds("bot-worker-d1").is_none());

    cx.update(|_, cx| {
        let s = view.read(cx);
        let facts = s.bot_facts(&s.sidebar_bots[0], None, cx);
        assert_eq!(facts.chats[0].workers.len(), 1);
        assert_eq!(facts.chats[0].workers[0].title, "fix-ui");
        assert_eq!(facts.chats[0].workers[0].repo.as_deref(), Some("krill"));
        assert!(facts.chats[0].workers[0].live);
    });
}

#[gpui::test]
fn bot_workers_dedup_by_session_keep_resumed_live_and_avoid_repo_root_duplicate_title(
    cx: &mut TestAppContext,
) {
    use krill_proto::orchestration::{
        Dispatch, DispatchStatus, OrchestrationStore, Run, RunStatus,
    };

    let (view, cx) = open(cx, state_path("bot-sidebar-worker-facts"));
    cx.simulate_resize(gpui::size(px(1400.), px(1000.)));
    let repo_root = "/repo/krill";
    let child_wt = "/repo/krill/.worktrees/feature-a";
    let snapshot = sidebar::Snapshot {
        sessions: vec![
            session(21, AgentState::Done, None, None),
            // Resumed worker after previous dispatch succeeded: still actively Working in repo root
            // with a bare agent title ("claude"), so title must fall back to worker_name, not "krill".
            session(31, AgentState::Working, Some("claude"), Some(repo_root)),
            // Worker in repo root with a meaningful session title.
            session(
                32,
                AgentState::Done,
                Some("Refactor auth flow"),
                Some(repo_root),
            ),
            // Worker in distinct child worktree: keeps worktree directory basename.
            session(
                33,
                AgentState::Working,
                Some("Ignored for child wt"),
                Some(child_wt),
            ),
        ],
        trees: std::collections::BTreeMap::from([(
            std::path::PathBuf::from(repo_root),
            vec![
                std::path::PathBuf::from(repo_root),
                std::path::PathBuf::from(child_wt),
            ],
        )]),
    };
    let make_dispatch =
        |id: &str, worker_name: &str, sid: u64, cwd: &str, status, at_ms| Dispatch {
            id: id.into(),
            run_id: "r1".into(),
            task_id: None,
            worker_name: worker_name.into(),
            agent: "claude".into(),
            session_id: Some(sid),
            depth: 1,
            cwd: cwd.into(),
            prompt: String::new(),
            status,
            summary: None,
            archived_output: None,
            started_at_ms: at_ms,
            ended_at_ms: (status != DispatchStatus::Active).then_some(at_ms),
            release_state: krill_proto::orchestration::DispatchReleaseState::default(),
            session_origin: krill_proto::orchestration::DispatchSessionOrigin::default(),
            model: None,
            effort: None,
            retry_of: None,
            request_id: None,
        };
    let store = OrchestrationStore {
        runs: vec![Run {
            id: "r1".into(),
            title: "run".into(),
            coordinator_session_id: Some(21),
            status: RunStatus::Active,
            created_at_ms: 0,
            updated_at_ms: 0,
        }],
        dispatches: vec![
            // Two dispatches sharing session 31 (older succeeded + newer succeeded while session is Working).
            make_dispatch(
                "d-old",
                "old-name",
                31,
                repo_root,
                DispatchStatus::Succeeded,
                1000,
            ),
            make_dispatch(
                "d-new",
                "fix-login",
                31,
                repo_root,
                DispatchStatus::Succeeded,
                2000,
            ),
            make_dispatch(
                "d-titled",
                "auth-worker",
                32,
                repo_root,
                DispatchStatus::Succeeded,
                1500,
            ),
            make_dispatch(
                "d-child",
                "child-worker",
                33,
                child_wt,
                DispatchStatus::Active,
                1800,
            ),
        ],
        ..OrchestrationStore::default()
    };

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.orch_snapshot = Arc::new(store);
            s.sidebar
                .update(cx, |b, cx| b.connect_source(Arc::new(Memory(snapshot)), cx));
            let krill = bot("krill", "Krill bot", "Ships", vec![chat("krill", 21, "")]);
            s.apply_sidebar_bots(0, vec![krill], cx);
        });
    });
    cx.run_until_parked();

    cx.update(|_, cx| {
        let s = view.read(cx);
        let facts = s.bot_facts(&s.sidebar_bots[0], None, cx);
        let workers = &facts.chats[0].workers;
        assert_eq!(workers.len(), 3, "duplicate session 31 must be deduplicated");

        let w31 = workers
            .iter()
            .find(|w| w.session == Some(SessionId(31)))
            .expect("session 31");
        assert_eq!(w31.key, "d-new", "newest dispatch for session 31 wins");
        assert!(
            w31.live,
            "resumed Working session must be live even after DispatchStatus::Succeeded"
        );
        assert_eq!(
            w31.title, "fix-login",
            "repo-root worker with bare agent title must fall back to worker_name, not repo basename"
        );
        assert_eq!(w31.repo.as_deref(), Some("krill"));

        let w32 = workers
            .iter()
            .find(|w| w.session == Some(SessionId(32)))
            .expect("session 32");
        assert!(!w32.live);
        assert_eq!(
            w32.title, "Refactor auth flow",
            "repo-root worker prefers meaningful session title"
        );
        assert_eq!(w32.repo.as_deref(), Some("krill"));

        let w33 = workers
            .iter()
            .find(|w| w.session == Some(SessionId(33)))
            .expect("session 33");
        assert!(w33.live);
        assert_eq!(
            w33.title, "feature-a",
            "distinct child worktree keeps worktree directory name"
        );
        assert_eq!(w33.repo.as_deref(), Some("krill"));
    });
}

#[gpui::test]
fn bot_panel_chats_tab_shows_orch_and_linked_dispatch_workers_open_by_default(
    cx: &mut TestAppContext,
) {
    use krill_proto::bots::{
        BotConfig, BotItem, BotItemActor, BotItemEvent, BotItemEventKind, BotItemStatus,
        BotRpcRequest, BotRpcResponse,
    };
    use krill_proto::orchestration::{Dispatch, DispatchStatus, Run, RunStatus};

    let (view, cx) = open(cx, state_path("bot-panel-chats-workers"));
    cx.simulate_resize(gpui::size(px(1400.), px(1000.)));
    let wt1 = "/repo/krill/.worktrees/release";
    let wt2 = "/repo/krill/.worktrees/linked-fix";
    let snapshot = sidebar::Snapshot {
        sessions: vec![
            session(21, AgentState::Done, Some("Home"), None),
            session(31, AgentState::Working, Some("Release build"), Some(wt1)),
            session(32, AgentState::Done, Some("Linked dispatch fix"), Some(wt2)),
        ],
        trees: std::collections::BTreeMap::from([(
            std::path::PathBuf::from("/repo/krill"),
            vec![std::path::PathBuf::from(wt1), std::path::PathBuf::from(wt2)],
        )]),
    };
    let krill_id = BotId::new("krill").unwrap();
    let cfg = BotConfig::new(krill_id.clone(), "Krill bot", "claude", 1_700_000_000_000).unwrap();
    let item = BotItem {
        uid: "item-1".to_owned(),
        number: 1,
        owner_bot_id: krill_id.clone(),
        title: "Track linked dispatch".to_owned(),
        description: None,
        done_means: None,
        status: BotItemStatus::Working,
        close_note: None,
        links: Vec::new(),
        events: vec![BotItemEvent {
            id: 1,
            item_uid: "item-1".to_owned(),
            actor: BotItemActor::Bot {
                bot_id: krill_id,
                session_id: Some(SessionId(21)),
            },
            kind: BotItemEventKind::Linked,
            text: "dispatch:disp-7182".to_owned(),
            decisions: Vec::new(),
            created_at_ms: 1_700_000_050_000,
        }],
        snoozed_until_ms: None,
        version: 1,
        last_activity_at_ms: 1_700_000_050_000,
        created_at_ms: 1_700_000_050_000,
        updated_at_ms: 1_700_000_050_000,
        closed_at_ms: None,
        waiting_reason: None,
        waiting_since_ms: None,
    };
    let chats = vec![chat("krill", 21, "")];
    let listed = chats.clone();
    let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| {
        Ok(match req {
            BotRpcRequest::ListBots => BotRpcResponse::Bots(vec![cfg.clone()]),
            BotRpcRequest::ListItems { .. } => BotRpcResponse::Items(vec![item.clone()]),
            BotRpcRequest::ListBotSessions { .. } => BotRpcResponse::BotSessions(listed.clone()),
            BotRpcRequest::ConnectorStatus { .. } => BotRpcResponse::ConnectorStatuses(Vec::new()),
            BotRpcRequest::ListAccessRequests { .. } => BotRpcResponse::AccessRequests(Vec::new()),
            BotRpcRequest::ToolRelayStatus => {
                BotRpcResponse::ToolRelayStatus(krill_proto::bots::BotToolRelayStatus::default())
            }
            _ => BotRpcResponse::Ok,
        })
    });
    let mut store = worker_store(21, 31, wt1);
    store.runs.push(Run {
        id: "r-linked".into(),
        title: "linked".into(),
        coordinator_session_id: None,
        status: RunStatus::Active,
        created_at_ms: 0,
        updated_at_ms: 0,
    });
    store.dispatches.push(Dispatch {
        id: "disp-7182".into(),
        run_id: "r-linked".into(),
        task_id: None,
        worker_name: "linked-fix".into(),
        agent: "claude".into(),
        session_id: Some(32),
        depth: 1,
        cwd: wt2.into(),
        prompt: String::new(),
        status: DispatchStatus::Succeeded,
        summary: None,
        archived_output: None,
        started_at_ms: 1_700_000_040_000,
        ended_at_ms: Some(1_700_000_045_000),
        release_state: krill_proto::orchestration::DispatchReleaseState::default(),
        session_origin: krill_proto::orchestration::DispatchSessionOrigin::default(),
        model: None,
        effort: None,
        retry_of: None,
        request_id: None,
    });

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.bot_rpc_override = Some(rpc);
            s.orch_snapshot = Arc::new(store);
            s.sidebar
                .update(cx, |b, cx| b.connect_source(Arc::new(Memory(snapshot)), cx));
            let krill = bot("krill", "Krill bot", "Ships releases", chats);
            s.apply_sidebar_bots(0, vec![krill], cx);
        });
    });
    cx.run_until_parked();

    // Open the bot's Home Chat so the right-hand BotPanel appears, then switch to Chats tab.
    click(cx, "bot-row-krill");
    assert!(cx.debug_bounds("bot-panel").is_some());
    click(cx, "bot-panel-tab-chats");
    assert!(cx.debug_bounds("bot-panel-chat-21").is_some());
    assert!(
        cx.debug_bounds("bot-chat-worker-31").is_some(),
        "orchestration worker must appear open by default in Chats tab"
    );
    assert!(
        cx.debug_bounds("bot-chat-worker-32").is_some(),
        "dispatch:disp-7182 item-linked worker must resolve via orch_snapshot and appear open by default"
    );

    // Clicking the panel's fold button collapses/expands the worker list.
    click(cx, "bot-panel-chat-fold-21");
    assert!(cx.debug_bounds("bot-chat-worker-31").is_none());
    assert!(cx.debug_bounds("bot-chat-worker-32").is_none());
    click(cx, "bot-panel-chat-fold-21");
    assert!(cx.debug_bounds("bot-chat-worker-31").is_some());
    assert!(cx.debug_bounds("bot-chat-worker-32").is_some());

    // Clicking a worker opens it as a regular session (NOT a bot chat session).
    click(cx, "bot-chat-worker-31");
    cx.update(|_, cx| {
        let s = view.read(cx);
        assert_eq!(
            s.focused_session(),
            Some((krill_app_core::hosts::HostId::Local, SessionId(31)))
        );
        assert!(
            s.sidebar
                .read(cx)
                .bot_session_meta_on(&krill_app_core::hosts::HostId::Local, SessionId(31))
                .is_none(),
            "opening a worker must not register it as a bot chat session"
        );
    });
}

#[test]
fn sidebar_snapshot_drops_stale_pre_creation_chats_from_reused_bot_id() {
    let mut cfg_new = krill_proto::bots::BotConfig::new(
        BotId::new("bot-bot-5").unwrap(),
        "크릴 에러 수정봇",
        "agy",
        1_795_438_259_549,
    )
    .unwrap();
    cfg_new.slug = krill_proto::bots::BotSlug::new("bot-5").unwrap();
    cfg_new.folder = "bot-5".to_owned();

    let mut cfg_other = krill_proto::bots::BotConfig::new(
        BotId::new("bot-bot-4").unwrap(),
        "리서치봇",
        "agy",
        1_795_324_030_205,
    )
    .unwrap();
    cfg_other.slug = krill_proto::bots::BotSlug::new("bot-4").unwrap();
    cfg_other.folder = "bot-4".to_owned();

    let sessions = vec![
        BotSessionSummary {
            session_id: SessionId(41764),
            bot_id: cfg_new.id.clone(),
            link_id: None,
            pid: 36865,
            live: true,
            working: false,
            label: "리서치봇".to_owned(),
            created_at_ms: 1_795_340_556_317, // 27h before cfg_new was created
            kind: krill_proto::bots::BotSessionKind::Home,
            last_error: None,
            last_message: None,
            last_activity_at_ms: 0,
            engine_mode: krill_proto::bots::BotEngineMode::Pty,
            lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
            active_agent_id: None,
            staged_agent_id: None,
        },
        BotSessionSummary {
            session_id: SessionId(41801),
            bot_id: cfg_new.id.clone(),
            link_id: None,
            pid: 78853,
            live: true,
            working: false,
            label: "크릴 에러 수정봇".to_owned(),
            created_at_ms: 1_795_438_259_692,
            kind: krill_proto::bots::BotSessionKind::Home,
            last_error: None,
            last_message: None,
            last_activity_at_ms: 0,
            engine_mode: krill_proto::bots::BotEngineMode::Pty,
            lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
            active_agent_id: None,
            staged_agent_id: None,
        },
        BotSessionSummary {
            session_id: SessionId(41774),
            bot_id: cfg_other.id.clone(),
            link_id: None,
            pid: 6994,
            live: true,
            working: false,
            label: "리서치봇".to_owned(),
            created_at_ms: 1_795_388_014_183,
            kind: krill_proto::bots::BotSessionKind::Home,
            last_error: None,
            last_message: None,
            last_activity_at_ms: 0,
            engine_mode: krill_proto::bots::BotEngineMode::Pty,
            lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
            active_agent_id: None,
            staged_agent_id: None,
        },
    ];

    let snap = krill_bots_ui::bots::rpc::sidebar_snapshot(
        &[cfg_other.clone(), cfg_new.clone()],
        &[],
        &[],
        &sessions,
    );
    let err_bot = snap.bots.iter().find(|b| b.id == cfg_new.id).unwrap();
    assert_eq!(err_bot.sessions.len(), 1);
    assert_eq!(err_bot.sessions[0].session_id, SessionId(41801));

    let other_bot = snap.bots.iter().find(|b| b.id == cfg_other.id).unwrap();
    assert_eq!(other_bot.sessions.len(), 1);
    assert_eq!(other_bot.sessions[0].session_id, SessionId(41774));

    // Also verify `fetch_sidebar_state` excludes the stale session from `sessions` metadata map.
    let bots_for_rpc = vec![cfg_other, cfg_new];
    let sessions_for_rpc = sessions;
    let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| match req {
        krill_proto::bots::BotRpcRequest::ListBots => Ok(krill_proto::bots::BotRpcResponse::Bots(
            bots_for_rpc.clone(),
        )),
        krill_proto::bots::BotRpcRequest::ListBotSessions { .. } => Ok(
            krill_proto::bots::BotRpcResponse::BotSessions(sessions_for_rpc.clone()),
        ),
        krill_proto::bots::BotRpcRequest::ListItems { .. } => {
            Ok(krill_proto::bots::BotRpcResponse::Items(Vec::new()))
        }
        krill_proto::bots::BotRpcRequest::ListAccessRequests { .. } => {
            Ok(krill_proto::bots::BotRpcResponse::AccessRequests(Vec::new()))
        }
        krill_proto::bots::BotRpcRequest::ListGroupSummaries => {
            Ok(krill_proto::bots::BotRpcResponse::GroupSummaries(Vec::new()))
        }
        _ => Ok(krill_proto::bots::BotRpcResponse::Ok),
    });
    let state = krill_bots_ui::bots::fetch_sidebar_state(&rpc, &std::collections::HashMap::new())
        .expect("sidebar state");
    assert!(!state.sessions.contains_key(&SessionId(41764)));
    assert!(state.sessions.contains_key(&SessionId(41801)));
    assert!(state.sessions.contains_key(&SessionId(41774)));
}

#[gpui::test]
fn opening_new_bot_from_existing_bot_tab_switches_right_panel_and_folder(cx: &mut TestAppContext) {
    use krill_proto::bots::{BotConfig, BotRpcRequest, BotRpcResponse, BotSlug};
    use krill_proto::os::ffi::OsStrExt as _;

    let (view, cx) = open(cx, state_path("bot-panel-new-bot-switch"));
    cx.simulate_resize(gpui::size(px(1400.), px(900.)));

    let mut cfg_krill = BotConfig::new(
        BotId::new("bot-krill").unwrap(),
        "크릴",
        "agy",
        1_795_312_744_127,
    )
    .unwrap();
    cfg_krill.slug = BotSlug::new("bot-3").unwrap();
    cfg_krill.folder = "bot-3".to_owned();

    let mut cfg_fixer = BotConfig::new(
        BotId::new("bot-fixer").unwrap(),
        "크릴 에러 수정봇",
        "agy",
        1_795_438_259_549,
    )
    .unwrap();
    cfg_fixer.slug = BotSlug::new("bot-5").unwrap();
    cfg_fixer.folder = "bot-5".to_owned();

    let bots_rpc = vec![cfg_krill.clone(), cfg_fixer.clone()];
    let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| match req {
        BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(bots_rpc.clone())),
        BotRpcRequest::ListItems { .. } => Ok(BotRpcResponse::Items(Vec::new())),
        BotRpcRequest::ListAccessRequests { .. } => Ok(BotRpcResponse::AccessRequests(Vec::new())),
        BotRpcRequest::ConnectorStatus { .. } => Ok(BotRpcResponse::ConnectorStatuses(Vec::new())),
        BotRpcRequest::ListBotSessions { .. } => Ok(BotRpcResponse::BotSessions(Vec::new())),
        BotRpcRequest::ListSuggestions { .. } => Ok(BotRpcResponse::Suggestions(Vec::new())),
        BotRpcRequest::GetMemoryHistory { .. } => Ok(BotRpcResponse::MemoryHistory(Vec::new())),
        BotRpcRequest::ListMemoryTopics { .. } => Ok(BotRpcResponse::MemoryTopics(Vec::new())),
        BotRpcRequest::GetSoul { .. } | BotRpcRequest::GetMemory { .. } => {
            Ok(BotRpcResponse::Text(String::new()))
        }
        _ => Ok(BotRpcResponse::Ok),
    });

    let sess_krill = BotSessionSummary {
        session_id: SessionId(41788),
        bot_id: cfg_krill.id.clone(),
        link_id: None,
        pid: 100,
        live: true,
        working: false,
        label: "크릴".to_owned(),
        created_at_ms: 1_795_409_209_582,
        kind: krill_proto::bots::BotSessionKind::Home,
        last_error: None,
        last_message: None,
        last_activity_at_ms: 0,
        engine_mode: krill_proto::bots::BotEngineMode::Pty,
        lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
        active_agent_id: None,
        staged_agent_id: None,
    };
    let sess_fixer = BotSessionSummary {
        session_id: SessionId(41801),
        bot_id: cfg_fixer.id.clone(),
        link_id: None,
        pid: 200,
        live: true,
        working: false,
        label: "크릴 에러 수정봇".to_owned(),
        created_at_ms: 1_795_438_259_692,
        kind: krill_proto::bots::BotSessionKind::Home,
        last_error: None,
        last_message: None,
        last_activity_at_ms: 0,
        engine_mode: krill_proto::bots::BotEngineMode::Pty,
        lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
        active_agent_id: None,
        staged_agent_id: None,
    };

    let sb_bots = krill_bots_ui::bots::rpc::sidebar_snapshot(
        &[cfg_krill.clone(), cfg_fixer.clone()],
        &[],
        &[],
        &[sess_krill.clone(), sess_fixer.clone()],
    )
    .bots;
    assert_eq!(
        sb_bots[0].id, cfg_krill.id,
        "크릴 precedes 크릴 에러 수정봇"
    );
    assert_eq!(sb_bots[1].id, cfg_fixer.id);

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.bot_rpc_override = Some(rpc);
            s.panel_collapsed = false;
            s.apply_sidebar_bots(0, sb_bots, cx);
            // Open 크릴's tab first with its folder `bot-3` as `launch.cwd`.
            s.open_bot_session(&cfg_krill.id, SessionId(41788), cx);
        });
    });
    cx.run_until_parked();

    cx.update(|_, cx| {
        let s = view.read(cx);
        assert_eq!(s.focused_bot().map(|b| &b.id), Some(&cfg_krill.id));
        let panel = s.bot_ui.panel.view.clone().expect("panel view");
        assert_eq!(
            panel.read(cx).selected_bot().map(|b| &b.id),
            Some(&cfg_krill.id)
        );
    });

    // Now open the newly created bot's session (not yet known to sidebar `folder_on`),
    // while `크릴`'s tab (`cwd = .../bots/bot-3`) is active.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.open_bot_session(&cfg_fixer.id, SessionId(41801), cx);
        });
    });
    cx.run_until_parked();

    cx.update(|_, cx| {
        let s = view.read(cx);
        let pane = s.layout.focused().expect("focused pane");
        assert_eq!(s.layout.session(pane), Some(SessionId(41801)));
        assert_eq!(
            s.focused_bot().map(|b| &b.id),
            Some(&cfg_fixer.id),
            "right panel target must switch to the new bot, not stay on 크릴"
        );
        let expected_folder = s.bot_folder(&s.sidebar_bots[1]).expect("bot-5 folder");
        let actual_cwd = {
            use krill_proto::os::ffi::OsStringExt as _;
            std::path::PathBuf::from(std::ffi::OsString::from_vec(s.launch_for(pane).cwd))
        };
        assert_eq!(
            actual_cwd, expected_folder,
            "new bot tab must not keep the previous bot's inherited cwd"
        );
        let panel = s.bot_ui.panel.view.clone().expect("panel view");
        assert_eq!(
            panel.read(cx).selected_bot().map(|b| &b.id),
            Some(&cfg_fixer.id),
            "right panel view must select the new bot"
        );
    });

    // Even if a pane's `launch.cwd` explicitly points to another bot's folder (`bot-3`) while
    // running `bot-fixer`'s session (`41801`), session ownership still wins over `cwd`.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let pane = s.layout.focused().expect("focused pane");
            let krill_folder = s.bot_folder(&s.sidebar_bots[0]).expect("bot-3 folder");
            let mut launch = s.launch_for(pane);
            launch.cwd = krill_folder.as_os_str().as_bytes().to_vec();
            s.layout.set_launch(pane, launch);
            assert_eq!(s.bot_for_pane(pane).map(|b| &b.id), Some(&cfg_fixer.id));
            cx.notify();
        });
    });
}

#[gpui::test]
fn remote_bots_load_and_open_while_launch_host_is_local_with_zero_local_bots(
    cx: &mut TestAppContext,
) {
    use krill_app_core::hosts::{HostId, HostStatus};
    use krill_proto::bots::{BotConfig, BotRpcRequest, BotRpcResponse};

    let (view, cx) = open(cx, state_path("remote-bots-load-with-empty-local"));
    cx.simulate_resize(gpui::size(px(1400.), px(900.)));

    let remote_host = HostId::Remote("iroh:macmini".to_owned());
    let mut remote_cfg = BotConfig::new(
        BotId::new("bot-shop").unwrap(),
        "쇼핑봇",
        "claude",
        1_700_000_000_000,
    )
    .unwrap();
    remote_cfg.avatar = Some("B1".to_owned());
    let remote_session = BotSessionSummary {
        session_id: SessionId(901),
        bot_id: remote_cfg.id.clone(),
        link_id: None,
        pid: 42,
        live: true,
        working: false,
        label: "쇼핑봇".to_owned(),
        created_at_ms: 1_700_000_001_000,
        kind: krill_proto::bots::BotSessionKind::Home,
        last_error: None,
        last_message: None,
        last_activity_at_ms: 0,
        engine_mode: krill_proto::bots::BotEngineMode::Pty,
        lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
        active_agent_id: None,
        staged_agent_id: None,
    };

    let local_rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(|req| match req {
        BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(Vec::new())),
        BotRpcRequest::ListItems { .. } => Ok(BotRpcResponse::Items(Vec::new())),
        BotRpcRequest::ListAccessRequests { .. } => Ok(BotRpcResponse::AccessRequests(Vec::new())),
        BotRpcRequest::ListBotSessions { .. } => Ok(BotRpcResponse::BotSessions(Vec::new())),
        BotRpcRequest::ListGroupSummaries => Ok(BotRpcResponse::GroupSummaries(Vec::new())),
        _ => Ok(BotRpcResponse::Ok),
    });

    let remote_bots_rpc = vec![remote_cfg.clone()];
    let remote_sessions_rpc = vec![remote_session];
    let remote_rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| match req {
        BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(remote_bots_rpc.clone())),
        BotRpcRequest::ListItems { .. } => Ok(BotRpcResponse::Items(Vec::new())),
        BotRpcRequest::ListAccessRequests { .. } => Ok(BotRpcResponse::AccessRequests(Vec::new())),
        BotRpcRequest::ListBotSessions { .. } => {
            Ok(BotRpcResponse::BotSessions(remote_sessions_rpc.clone()))
        }
        BotRpcRequest::ListGroupSummaries => Ok(BotRpcResponse::GroupSummaries(Vec::new())),
        BotRpcRequest::ConnectorStatus { .. } => Ok(BotRpcResponse::ConnectorStatuses(Vec::new())),
        BotRpcRequest::ListSuggestions { .. } => Ok(BotRpcResponse::Suggestions(Vec::new())),
        BotRpcRequest::GetMemoryHistory { .. } => Ok(BotRpcResponse::MemoryHistory(Vec::new())),
        BotRpcRequest::ListMemoryTopics { .. } => Ok(BotRpcResponse::MemoryTopics(Vec::new())),
        BotRpcRequest::GetSoul { .. } | BotRpcRequest::GetMemory { .. } => {
            Ok(BotRpcResponse::Text(String::new()))
        }
        _ => Ok(BotRpcResponse::Ok),
    });

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.link = crate::shell::Link::Up;
            s.launch_host = HostId::Local;
            s.panel_collapsed = false;
            s.bot_rpc_overrides.insert(HostId::Local, local_rpc);
            s.bot_rpc_overrides.insert(remote_host.clone(), remote_rpc);
            s.sidebar.update(cx, |sb, cx| {
                sb.set_remote_snapshot_for_test(
                    "iroh:macmini",
                    HostStatus::Connected,
                    sidebar::Snapshot::default(),
                    cx,
                );
            });
            s.refresh_bots_badge(cx);
        });
    });
    cx.run_until_parked();

    // Must render the remote bot instead of the empty onboarding card while launch_host == Local.
    assert!(
        cx.debug_bounds("bots-empty-card").is_none(),
        "must not show empty onboarding card when a connected remote host has bots"
    );
    assert!(
        cx.debug_bounds("bot-row-bot-shop").is_some(),
        "remote bot row must appear in sidebar even while launch_host is Local"
    );
    cx.update(|_, cx| {
        let s = view.read(cx);
        assert_eq!(s.launch_host, HostId::Local);
        assert_eq!(s.sidebar_bots.len(), 1);
        assert_eq!(s.sidebar_bots[0].host, remote_host);
        assert_eq!(s.sidebar_bots[0].name, "쇼핑봇");
    });

    // Clicking the remote bot row opens its session on the remote host and shows its right panel.
    click(cx, "bot-row-bot-shop");
    assert!(
        cx.debug_bounds("bot-panel").is_some(),
        "right-hand BotPanel must appear for remote bot even while launch_host is Local"
    );
    cx.update(|_, cx| {
        let s = view.read(cx);
        let pane = s.layout.focused().expect("focused pane");
        assert_eq!(s.layout.host(pane), &remote_host);
        assert_eq!(s.layout.session(pane), Some(SessionId(901)));
        assert_eq!(
            s.focused_bot().map(|b| (&b.host, &b.id)),
            Some((&remote_host, &remote_cfg.id))
        );
        let panel = s.bot_ui.panel.view.clone().expect("remote panel view");
        assert_eq!(panel.read(cx).host(), &remote_host);
        assert_eq!(
            panel.read(cx).selected_bot().map(|b| &b.id),
            Some(&remote_cfg.id)
        );
    });
}

#[gpui::test]
fn transient_remote_error_preserves_bots_and_unsupported_host_is_cached(cx: &mut TestAppContext) {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use krill_app_core::hosts::{HostId, HostStatus};
    use krill_proto::bots::{BotConfig, BotRpcRequest, BotRpcResponse};

    let (view, cx) = open(
        cx,
        state_path("remote-bots-error-preserve-and-unsupported-cache"),
    );
    cx.simulate_resize(gpui::size(px(1400.), px(900.)));

    let good_host = HostId::Remote("iroh:macmini".to_owned());
    let old_host = HostId::Remote("iroh:old-mini".to_owned());
    let fail_good = Arc::new(AtomicBool::new(false));
    let fail_good_bg = Arc::clone(&fail_good);
    let old_calls = Arc::new(AtomicUsize::new(0));
    let old_calls_bg = Arc::clone(&old_calls);

    let cfg = BotConfig::new(BotId::new("bot-shop").unwrap(), "쇼핑봇", "claude", 1_000).unwrap();
    let good_rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| {
        if fail_good_bg.load(Ordering::Acquire) {
            return Err("transient stream reset".to_owned());
        }
        match req {
            BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(vec![cfg.clone()])),
            BotRpcRequest::ListItems { .. } => Ok(BotRpcResponse::Items(Vec::new())),
            BotRpcRequest::ListAccessRequests { .. } => {
                Ok(BotRpcResponse::AccessRequests(Vec::new()))
            }
            BotRpcRequest::ListBotSessions { .. } => Ok(BotRpcResponse::BotSessions(Vec::new())),
            BotRpcRequest::ListGroupSummaries => Ok(BotRpcResponse::GroupSummaries(Vec::new())),
            _ => Ok(BotRpcResponse::Ok),
        }
    });
    let old_rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |_| {
        old_calls_bg.fetch_add(1, Ordering::AcqRel);
        Err("krilld does not support FEAT_BOTS (krilld 0.3.6)".to_owned())
    });

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.bot_rpc_overrides.insert(good_host.clone(), good_rpc);
            s.bot_rpc_overrides.insert(old_host.clone(), old_rpc);
            s.sidebar.update(cx, |sb, cx| {
                sb.set_remote_snapshot_for_test(
                    "iroh:macmini",
                    HostStatus::Connected,
                    sidebar::Snapshot::default(),
                    cx,
                );
                sb.set_remote_snapshot_for_test(
                    "iroh:old-mini",
                    HostStatus::Connected,
                    sidebar::Snapshot::default(),
                    cx,
                );
            });
            s.refresh_bots_badge(cx);
        });
    });
    cx.run_until_parked();

    assert!(cx.debug_bounds("bot-row-bot-shop").is_some());
    assert_eq!(old_calls.load(Ordering::Acquire), 1);

    // Flip macmini into transient failure and force another refresh:
    // - macmini's previously loaded bot must be preserved (never wiped)
    // - old-mini (cached unsupported) must NOT be polled again
    fail_good.store(true, Ordering::Release);
    cx.update(|_, cx| {
        view.update(cx, Shell::refresh_bots_badge);
    });
    cx.run_until_parked();

    assert!(
        cx.debug_bounds("bot-row-bot-shop").is_some(),
        "transient RPC error must preserve last-known remote bots"
    );
    assert_eq!(
        old_calls.load(Ordering::Acquire),
        1,
        "host lacking FEAT_BOTS must stay cached and skip subsequent polls"
    );
    cx.update(|_, cx| {
        let s = view.read(cx);
        assert_eq!(s.sidebar_bots.len(), 1);
        assert_eq!(s.sidebar_bots[0].host, good_host);
        assert!(s.bot_ui.hosts[&good_host].consecutive_failures >= 1);
        assert!(s.bot_ui.hosts[&old_host].unsupported.is_some());
    });
}

#[gpui::test]
fn same_bot_id_across_hosts_coexists_and_badge_update_is_host_scoped(cx: &mut TestAppContext) {
    use krill_app_core::hosts::{HostId, HostStatus};

    let (view, cx) = open(cx, state_path("multi-host-same-bot-id-isolation"));
    cx.simulate_resize(gpui::size(px(1400.), px(900.)));

    let remote_host = HostId::Remote("iroh:macmini".to_owned());
    let local_bot = bot(
        "shared",
        "Local Shared",
        "Local copy",
        vec![chat("shared", 10, "Local")],
    );
    let mut remote_bot = bot(
        "shared",
        "Remote Shared",
        "Remote copy",
        vec![chat("shared", 20, "Remote")],
    );
    remote_bot.host = remote_host.clone();

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.sidebar.update(cx, |sb, cx| {
                sb.set_remote_snapshot_for_test(
                    "iroh:macmini",
                    HostStatus::Connected,
                    sidebar::Snapshot::default(),
                    cx,
                );
            });
            s.apply_sidebar_bots_for_host(&HostId::Local, 1, vec![local_bot], cx);
            s.apply_sidebar_bots_for_host(&remote_host, 2, vec![remote_bot], cx);
        });
    });
    cx.run_until_parked();

    cx.update(|_, cx| {
        let s = view.read(cx);
        assert_eq!(s.sidebar_bots.len(), 2);
        assert_eq!(s.bots_attention_count, 3);
    });

    // Updating Local's bots (e.g. via BadgeChanged from the modal) must NOT wipe Remote's bots.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.apply_sidebar_bots_for_host(&HostId::Local, 0, Vec::new(), cx);
        });
    });
    cx.run_until_parked();

    cx.update(|_, cx| {
        let s = view.read(cx);
        assert_eq!(s.sidebar_bots.len(), 1);
        assert_eq!(s.sidebar_bots[0].host, remote_host);
        assert_eq!(s.sidebar_bots[0].name, "Remote Shared");
        assert_eq!(s.bots_attention_count, 2);
    });
}

#[gpui::test]
fn domain_a_parity_collapsed_edges_up_next_chat_controls_and_chat_search(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, "bot-sidebar-domain-a-parity");

    // 1. Avatar constant is 32px, worker shows right-aligned age, and BotUpNextCount renders & clicks.
    assert!((super::rows::AVATAR - 32.).abs() < f32::EPSILON);
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.bot_ui.up_next_unseen.insert(
                (
                    krill_app_core::hosts::HostId::Local,
                    BotId::new("krill").unwrap(),
                ),
                3,
            );
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("bot-row-up-next-krill").is_some(),
        "BotUpNextCount badge must render on active bot row"
    );
    // Single-chat-per-bot: no sub-chat tree rows render under the bot row.
    assert!(
        cx.debug_bounds("bot-chat-21").is_none(),
        "sub-chat tree must remain hidden in single-chat sidebar"
    );
    assert!(cx.debug_bounds("bot-chat-more-21").is_none());

    // 2. Search matches chat titles & bodies and keeps result cards inside the scroll list (#46830).
    click(cx, "bots-section-search");
    cx.simulate_input("Claude");
    cx.run_until_parked();
    let list_bounds = cx
        .debug_bounds("bots-search-results")
        .expect("search results list");
    let hit = cx
        .debug_bounds("bot-search-result-krill")
        .expect("chat title hit resolves to owning bot");
    assert!(
        hit.left() >= list_bounds.left() && hit.right() <= list_bounds.right(),
        "search result focus border must stay inside list bounds: hit={hit:?} list={list_bounds:?}"
    );
    // Close search before testing collapsed preview.
    click(cx, "bots-section-search");

    // 3. Collapsed preview virtualized track + left/right overflow edges (#47622, #47884).
    let many: Vec<_> = (0..10)
        .map(|i| {
            bot(
                &format!("bot-{i}"),
                &format!("Bot {i}"),
                "Automation worker",
                Vec::new(),
            )
        })
        .collect();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.apply_sidebar_bots(0, many, cx);
            s.bot_ui.collapsed = true;
            s.bot_ui.preview_offset = 0;
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("bots-collapsed-edge-left").is_none(),
        "at offset 0 there are no hidden bots on the left"
    );
    assert!(
        cx.debug_bounds("bots-collapsed-edge-right").is_some(),
        "10 bots must overflow and show the right BotPreviewEdge"
    );
    // Paging right advances preview_offset and reveals the left BotPreviewEdge.
    click(cx, "bots-collapsed-edge-right");
    assert!(
        cx.debug_bounds("bots-collapsed-edge-left").is_some(),
        "after paging right, left BotPreviewEdge must appear"
    );
    click(cx, "bots-collapsed-edge-left");
    assert!(
        cx.debug_bounds("bots-collapsed-edge-left").is_none(),
        "paging back left returns to offset 0"
    );
}

#[gpui::test]
fn s2_07_08_11_15_bot_section_errors_delete_cleanup_offline_dialogs_and_up_next(
    cx: &mut TestAppContext,
) {
    use krill_app_core::hosts::HostId;
    use krill_proto::bots::{BotGroupChat, BotGroupSummary, BotRpcRequest, BotRpcResponse};

    let (view, cx) = setup(cx, "bot-section-wave2a-fixes");
    let krill_id = BotId::new("krill").unwrap();
    let zed_id = BotId::new("zed").unwrap();

    // S2-07: RPC errors across pause/delete/stop-chat/rename/delete-group all set notice + notify.
    let err_rpc: krill_bots_ui::bots::BotRpcCall =
        Arc::new(|_req| Err("simulated rpc failure".to_owned()));
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.bot_rpc_override = Some(err_rpc.clone());
            s.set_bot_paused_on(&HostId::Local, krill_id.clone(), true, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |s, _| s.notice.clone()).as_deref(),
        Some("simulated rpc failure")
    );

    for action in ["stop_chat", "rename", "delete_group", "delete_bot"] {
        cx.update(|_, cx| {
            view.update(cx, |s, cx| {
                s.notice = None;
                match action {
                    "stop_chat" => {
                        s.stop_bot_chat_on(&HostId::Local, krill_id.clone(), SessionId(21), cx);
                    }
                    "rename" => {
                        s.rename_bot_on(&HostId::Local, krill_id.clone(), "Renamed".into(), cx);
                    }
                    "delete_group" => {
                        s.confirm_delete_group_on(&HostId::Local, "grp-1".into(), cx);
                    }
                    "delete_bot" => {
                        s.delete_bot_keep_folder_on(&HostId::Local, zed_id.clone(), cx);
                    }
                    _ => {}
                }
            });
        });
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |s, _| s.notice.clone()).as_deref(),
            Some("simulated rpc failure"),
            "S2-07 action `{action}` must surface RPC error via notice"
        );
    }
    // DESK-30: a failed delete keeps the bot in the sidebar.
    view.read_with(cx, |s, _| {
        assert!(s.sidebar_bots.iter().any(|b| b.id == zed_id));
    });

    // S2-08: delete_bot_keep_folder_on clears panel state and closes open tabs for the deleted bot.
    let ok_rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(|req| match req {
        BotRpcRequest::DeleteBot { bot_id, .. } => Ok(BotRpcResponse::Deleted {
            bot_id: bot_id.clone(),
        }),
        _ => Ok(BotRpcResponse::Ok),
    });
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.bot_rpc_override = Some(ok_rpc.clone());
            s.open_bot_session_on(&HostId::Local, &krill_id, SessionId(21), cx);
            s.bot_ui.panel.shown = Some((
                HostId::Local,
                krill_id.clone(),
                krill_bots_ui::bots::DetailTab::Items,
            ));
            s.bot_ui.panel.settings = Some(krill_bots_ui::bots::DetailTab::Settings);
            s.bot_ui.panel.pending_draft = Some((HostId::Local, krill_id.clone(), "draft".into()));
            s.bot_ui.panel.stale = false;
            s.delete_bot_keep_folder_on(&HostId::Local, krill_id.clone(), cx);
        });
    });
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert!(s.bot_ui.panel.shown.is_none());
        assert!(s.bot_ui.panel.settings.is_none());
        assert!(s.bot_ui.panel.pending_draft.is_none());
        assert!(s.bot_ui.panel.stale);
        let open_21 = (0..s.layout.tabs().len())
            .flat_map(|i| s.layout.tab_panes(i))
            .any(|p| s.layout.session(p) == Some(SessionId(21)));
        assert!(!open_21, "deleted bot's open session tab must be closed");
    });

    // S2-11: offline remote launch_host must not drop Templates or NewBot when Local is available.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.bot_rpc_override = None;
            s.bot_rpc_overrides.clear();
            s.bot_rpc_overrides.insert(HostId::Local, ok_rpc.clone());
            s.launch_host = HostId::Remote("offline-host".into());
            assert!(
                s.bot_rpc().is_none(),
                "offline remote launch_host has no direct bot_rpc"
            );
            s.request_bot_templates(cx);
            s.open_pending_bot_dialogs(window, cx);
            assert!(
                s.bot_ui.templates.is_some(),
                "Templates dialog must open even when launch_host is offline"
            );
            s.bot_ui.templates = None;
            s.request_new_bot(None, None, cx);
            s.open_pending_bot_dialogs(window, cx);
            assert!(
                s.bot_ui.new_bot.is_some(),
                "NewBot dialog must open using Local when remote launch_host is offline"
            );
            s.bot_ui.new_bot = None;
            s.launch_host = HostId::Local;
        });
    });

    // S2-15: up_next_unseen refreshes when a paused bot unpauses and clears after up_next_seen_ms advances.
    let seen_ms = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let seen_ms_rpc = seen_ms.clone();
    let up_next_rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| match req {
        BotRpcRequest::GetBotUpcoming { .. } => {
            Ok(BotRpcResponse::Upcoming(krill_proto::bots::BotUpcoming {
                up_next_seen_ms: seen_ms_rpc.load(std::sync::atomic::Ordering::SeqCst),
                ..Default::default()
            }))
        }
        BotRpcRequest::ListSuggestions { bot_id, .. } => {
            let bid = bot_id.clone().unwrap_or_else(|| BotId::new("zed").unwrap());
            Ok(BotRpcResponse::Suggestions(vec![
                krill_proto::bots::BotSuggestion {
                    id: "sug-1".into(),
                    bot_id: bid,
                    title: "Triage alert".into(),
                    why: String::new(),
                    ask: String::new(),
                    link: None,
                    source: None,
                    dismissed: false,
                    created_at_ms: 500,
                },
            ]))
        }
        _ => Ok(BotRpcResponse::Ok),
    });
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.bot_rpc_overrides.clear();
            s.bot_rpc_override = Some(up_next_rpc.clone());
            let mut paused_bot = bot("zed", "Alpha shop", "Finds prices", vec![]);
            paused_bot.paused = true;
            s.apply_sidebar_bots(0, vec![paused_bot], cx);
            s.sync_bot_sidebar_ephemeral(window, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |s, _| s
            .bot_ui
            .up_next_unseen
            .get(&(HostId::Local, zed_id.clone()))
            .copied()),
        None,
        "paused bot must have no up_next_unseen count"
    );
    // Unpause the same bot (same (HostId, BotId) list, only paused changed!).
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let unpaused_bot = bot("zed", "Alpha shop", "Finds prices", vec![]);
            s.apply_sidebar_bots(0, vec![unpaused_bot], cx);
            s.sync_bot_sidebar_ephemeral(window, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |s, _| s
            .bot_ui
            .up_next_unseen
            .get(&(HostId::Local, zed_id.clone()))
            .copied()),
        Some(1),
        "unpausing bot must refresh up_next_unseen"
    );
    // Simulate MarkUpNextSeen advancing up_next_seen_ms + BadgeChanged refreshing counts.
    seen_ms.store(1000, std::sync::atomic::Ordering::SeqCst);
    cx.update(|_, cx| {
        view.update(cx, Shell::refresh_bot_up_next);
    });
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |s, _| s
            .bot_ui
            .up_next_unseen
            .get(&(HostId::Local, zed_id.clone()))
            .copied()),
        None,
        "refresh_bot_up_next must clear stale badge once seen_ms passes suggestion timestamp"
    );

    // S2-09: poll_group_room retains only active sessions in RoomState::member_items.
    let grp = BotGroupChat {
        id: "grp-prune".into(),
        name: "Ops".into(),
        bot_ids: vec![zed_id.clone()],
        description: String::new(),
        created_at_ms: 1,
        updated_at_ms: 1,
    };
    let room_rpc: krill_bots_ui::bots::BotRpcCall = Arc::new({
        let grp = grp.clone();
        move |req| match req {
            BotRpcRequest::ReadGroupRoom { .. } => Ok(BotRpcResponse::GroupRoom(
                krill_proto::bots::BotGroupRoomView {
                    group: grp.clone(),
                    reply_audience: krill_proto::bots::BotGroupReplyAudience::All,
                    threads: Vec::new(),
                    active_thread_id: None,
                    messages: Vec::new(),
                    has_earlier: false,
                    active_turns: Vec::new(),
                },
            )),
            _ => Ok(BotRpcResponse::Ok),
        }
    });
    let room_key = crate::shell::bot_group_chat::GroupRoomKey {
        host: HostId::Local,
        group_id: "grp-prune".into(),
        thread_id: None,
    };
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.bot_rpc_override = Some(room_rpc.clone());
            s.apply_sidebar_state(
                0,
                vec![bot(
                    "zed",
                    "Alpha shop",
                    "Finds prices",
                    vec![chat("zed", 41, "")],
                )],
                vec![BotGroupSummary {
                    group: grp.clone(),
                    reply_audience: krill_proto::bots::BotGroupReplyAudience::All,
                    threads: Vec::new(),
                    latest_message: None,
                    active_turns: Vec::new(),
                }],
                cx,
            );
            let room = s
                .bot_ui
                .group_chat
                .rooms
                .entry(room_key.clone())
                .or_default();
            room.member_items.insert(
                SessionId(999),
                vec![krill_proto::agent_history::ChatItem::default()],
            );
            s.poll_group_room(room_key.clone(), cx);
        });
    });
    cx.run_until_parked();
    assert!(
        view.read_with(cx, |s, _| s
            .bot_ui
            .group_chat
            .rooms
            .get(&room_key)
            .is_some_and(|r| r.member_items.is_empty())),
        "S2-09: completed sessions must be pruned from RoomState::member_items"
    );
}

#[gpui::test]
fn offline_remote_host_returns_none_for_bot_rpc_and_blocks_group_approval(cx: &mut TestAppContext) {
    use crate::shell::bot_group_chat::{GroupRoomKey, RoomState};
    use krill_app_core::hosts::HostId;
    use krill_proto::bots::BotRpcResponse;

    let (view, cx) = open(cx, state_path("bot-ub01-offline-remote"));
    let local_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let local_calls_ref = Arc::clone(&local_calls);
    let offline_remote = HostId::Remote("iroh:offline-box".into());
    let key = GroupRoomKey {
        host: offline_remote.clone(),
        group_id: "grp-remote".into(),
        thread_id: None,
    };
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.bot_rpc_override = Some(Arc::new(move |_| {
                local_calls_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(BotRpcResponse::Ok)
            }));
            assert!(s.bot_rpc_on(&HostId::Local).is_some());
            assert!(
                s.bot_rpc_on(&offline_remote).is_none(),
                "offline remote host must not fall back to local bot_rpc_override"
            );
            assert!(matches!(
                s.resolved_target_for_host(&offline_remote),
                crate::shell::bot_section::ResolvedHostTarget::Offline
            ));
            s.bot_ui
                .group_chat
                .rooms
                .insert(key.clone(), RoomState::default());
            s.send_group_approval_input(key.clone(), SessionId(99), "y\r", cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(local_calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    view.read_with(cx, |s, _| {
        assert!(
            s.bot_ui.group_chat.rooms[&key].action_error.is_some(),
            "offline remote approval input must surface disconnect error instead of hitting local daemon"
        );
    });
}

#[gpui::test]
fn close_panes_for_group_closes_background_split_without_touching_active_tab_or_other_host(
    cx: &mut TestAppContext,
) {
    use crate::shell::bot_group_chat::{GroupRoomKey, RoomState};
    use krill_app_core::hosts::HostId;
    use krill_app_core::layout::{Axis, GroupPaneTarget};

    let (view, cx) = open(cx, state_path("bot-ub02-close-panes-group"));
    let remote = HostId::Remote("iroh:studio".into());
    let (p_active, p_bg_regular, p_bg_group, p_remote_group) = view.update(cx, |s, cx| {
        // Tab 0 (active): regular pane.
        let p_active = s.layout.focused().unwrap();
        s.layout.set_session(p_active, SessionId(1));

        // Tab 1 (background): split with regular pane + local group "grp-x".
        s.layout.new_tab();
        let p_bg_regular = s.layout.focused().unwrap();
        s.layout.set_session(p_bg_regular, SessionId(2));
        s.layout.split(Axis::Horizontal);
        let p_bg_group = s.layout.focused().unwrap();
        s.layout.set_host(p_bg_group, HostId::Local);
        s.layout.set_group_pane(
            p_bg_group,
            Some(GroupPaneTarget {
                group_id: "grp-x".into(),
                thread_id: None,
            }),
        );

        // Tab 2 (background): remote group with the same id "grp-x".
        s.layout.new_tab();
        let p_remote_group = s.layout.focused().unwrap();
        s.layout.set_host(p_remote_group, remote.clone());
        s.layout.set_group_pane(
            p_remote_group,
            Some(GroupPaneTarget {
                group_id: "grp-x".into(),
                thread_id: None,
            }),
        );

        // Return focus to Tab 0's regular pane before closing the local group.
        s.layout.activate(0);
        s.layout.focus(p_active);

        s.bot_ui.group_chat.rooms.insert(
            GroupRoomKey {
                host: HostId::Local,
                group_id: "grp-x".into(),
                thread_id: None,
            },
            RoomState::default(),
        );
        s.bot_ui.group_chat.rooms.insert(
            GroupRoomKey {
                host: remote.clone(),
                group_id: "grp-x".into(),
                thread_id: None,
            },
            RoomState::default(),
        );

        s.close_panes_for_group(&HostId::Local, "grp-x", cx);
        (p_active, p_bg_regular, p_bg_group, p_remote_group)
    });
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert!(
            s.layout.pane_exists(p_active),
            "active tab pane must stay open"
        );
        assert_eq!(s.layout.focused(), Some(p_active));
        assert!(s.layout.pane_exists(p_bg_regular));
        assert!(
            !s.layout.pane_exists(p_bg_group),
            "background split group pane on Local must be closed"
        );
        assert!(
            s.layout.pane_exists(p_remote_group),
            "same-id group pane on remote host must stay open"
        );
        assert!(
            !s.bot_ui.group_chat.rooms.contains_key(&GroupRoomKey {
                host: HostId::Local,
                group_id: "grp-x".into(),
                thread_id: None,
            }),
            "Local room state must be pruned"
        );
        assert!(
            s.bot_ui.group_chat.rooms.contains_key(&GroupRoomKey {
                host: remote,
                group_id: "grp-x".into(),
                thread_id: None,
            }),
            "Remote room state must remain"
        );
    });
}

#[gpui::test]
fn group_room_uses_active_thread_prunes_member_items_and_discards_stale_polls(
    cx: &mut TestAppContext,
) {
    use crate::shell::bot_group_chat::{GroupRoomKey, RoomState};
    use krill_app_core::hosts::HostId;
    use krill_proto::agent_history::{ChatItem, ChatItemKind};
    use krill_proto::bots::{
        BotGroupChat, BotGroupMessage, BotGroupReplyAudience, BotGroupRoomView, BotRpcRequest,
        BotRpcResponse,
    };

    let (view, cx) = setup(cx, "bot-ub11-ub12-group-poll");
    let seen_threads = Arc::new(std::sync::Mutex::new(Vec::<(String, Option<String>)>::new()));
    let seen_ref = Arc::clone(&seen_threads);
    let key = GroupRoomKey {
        host: HostId::Local,
        group_id: "grp-sync".into(),
        thread_id: None,
    };
    let room_view = BotGroupRoomView {
        group: BotGroupChat {
            id: "grp-sync".into(),
            name: "Sync Crew".into(),
            bot_ids: vec![BotId::new("krill").unwrap()],
            description: String::new(),
            created_at_ms: 1,
            updated_at_ms: 1,
        },
        reply_audience: BotGroupReplyAudience::Mentions,
        threads: Vec::new(),
        active_thread_id: Some("thr-resolved".into()),
        messages: vec![BotGroupMessage {
            message_id: "m1".into(),
            group_id: "grp-sync".into(),
            thread_id: "thr-resolved".into(),
            sender_id: "owner".into(),
            sender_name: "You".into(),
            body: "hi".into(),
            mentions: Vec::new(),
            created_at_ms: 10,
            in_progress: false,
        }],
        has_earlier: true,
        active_turns: Vec::new(),
    };
    let room_for_rpc = room_view.clone();
    let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| match req {
        BotRpcRequest::ReadGroupRoom {
            thread_id,
            before_message_id,
            ..
        } => {
            let tag = if before_message_id.is_some() {
                "earlier"
            } else {
                "poll"
            };
            seen_ref
                .lock()
                .unwrap()
                .push((tag.to_owned(), thread_id.clone()));
            Ok(BotRpcResponse::GroupRoom(room_for_rpc.clone()))
        }
        BotRpcRequest::SendGroupMessageWithAudience { thread_id, .. } => {
            seen_ref
                .lock()
                .unwrap()
                .push(("send".to_owned(), thread_id.clone()));
            Ok(BotRpcResponse::Ok)
        }
        BotRpcRequest::StopGroupMember { thread_id, .. } => {
            seen_ref
                .lock()
                .unwrap()
                .push(("stop".to_owned(), thread_id.clone()));
            Ok(BotRpcResponse::Ok)
        }
        BotRpcRequest::SetGroupReplyAudience { group_id, audience } => {
            Ok(BotRpcResponse::GroupReplyAudienceUpdated {
                group_id: group_id.clone(),
                audience: audience.clone(),
            })
        }
        _ => Ok(BotRpcResponse::Ok),
    });

    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.bot_rpc_override = Some(rpc);
            let mut state = RoomState {
                room: Some(room_view),
                draft: "follow up".into(),
                ..Default::default()
            };
            // Seed a stale member_items entry for an exited/finished session (41 = Done in setup).
            state.member_items.insert(
                SessionId(41),
                vec![ChatItem {
                    kind: ChatItemKind::Question,
                    text: "old prompt".into(),
                    ..Default::default()
                }],
            );
            s.bot_ui.group_chat.rooms.insert(key.clone(), state);

            // Calling poll while loading sets repoll_needed rather than silently dropping.
            s.bot_ui.group_chat.rooms.get_mut(&key).unwrap().loading = true;
            s.poll_group_room(key.clone(), cx);
            assert!(s.bot_ui.group_chat.rooms[&key].repoll_needed);
            s.bot_ui.group_chat.rooms.get_mut(&key).unwrap().loading = false;

            // Poll, load earlier, send, and stop all forward resolved `active_thread_id`.
            s.poll_group_room(key.clone(), cx);
            s.load_earlier_group_messages(key.clone(), cx);
            s.send_group_composer_message(key.clone(), window, cx);
            s.stop_group_turn(key.clone(), None, cx);
        });
    });
    cx.run_until_parked();

    let log = seen_threads.lock().unwrap().clone();
    for tag in ["poll", "earlier", "send", "stop"] {
        assert!(
            log.iter()
                .any(|(t, tid)| t == tag && tid.as_deref() == Some("thr-resolved")),
            "expected {tag} to forward active_thread_id thr-resolved, got {log:?}"
        );
    }

    // Finished turn's stale member_items must be pruned after poll applies snapshot.
    view.read_with(cx, |s, _| {
        assert!(
            s.bot_ui.group_chat.rooms[&key].member_items.is_empty(),
            "stale member_items must be pruned when active_turns is empty"
        );
    });

    // Optimistic reply_audience bumps poll_gen so an older in-flight poll cannot revert it.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.poll_group_room(key.clone(), cx);
            s.set_group_reply_audience(key.clone(), BotGroupReplyAudience::All, cx);
        });
    });
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert_eq!(
            s.bot_ui.group_chat.rooms[&key].reply_audience,
            BotGroupReplyAudience::All
        );
    });
}

#[gpui::test]
fn inline_bot_and_group_rename_stop_click_propagation_and_cancel_on_escape(
    cx: &mut TestAppContext,
) {
    use krill_app_core::hosts::HostId;
    use krill_proto::bots::{BotGroupChat, BotGroupReplyAudience, BotGroupSummary};

    let (view, cx) = setup(cx, "bot-ub14-inline-rename");
    let group_summary = BotGroupSummary {
        group: BotGroupChat {
            id: "grp-ren".into(),
            name: "Ops".into(),
            bot_ids: vec![BotId::new("krill").unwrap()],
            description: String::new(),
            created_at_ms: 1,
            updated_at_ms: 1,
        },
        reply_audience: BotGroupReplyAudience::Mentions,
        threads: Vec::new(),
        latest_message: None,
        active_turns: Vec::new(),
    };
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let bots = s.sidebar_bots.clone();
            s.apply_sidebar_state(0, bots, vec![group_summary], cx);
            let id = BotId::new("krill").unwrap();
            s.start_bot_rename_on(&HostId::Local, &id, window, cx);
        });
    });
    cx.run_until_parked();

    let tabs_before = view.read_with(cx, |s, _| s.layout.tabs().len());
    // Clicking inside the bot rename input must not bubble to row on_click (open_bot_home).
    click(cx, "bot-row-rename-krill");
    view.read_with(cx, |s, _| {
        assert!(s.bot_ui.renaming.is_some());
        assert_eq!(s.layout.tabs().len(), tabs_before);
    });
    // Pressing Escape cancels bot rename.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    view.read_with(cx, |s, _| assert!(s.bot_ui.renaming.is_none()));

    // Same for group inline rename.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.start_group_rename_on(&HostId::Local, "grp-ren", window, cx);
        });
    });
    cx.run_until_parked();
    click(cx, "bot-group-row-rename-grp-ren");
    view.read_with(cx, |s, _| {
        assert!(s.bot_ui.renaming_group.is_some());
        assert_eq!(s.layout.tabs().len(), tabs_before);
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    view.read_with(cx, |s, _| assert!(s.bot_ui.renaming_group.is_none()));
}

#[gpui::test]
fn inline_bot_and_group_rename_guard_ime_escape_and_modified_enter(cx: &mut TestAppContext) {
    use gpui::EntityInputHandler as _;
    use krill_app_core::hosts::HostId;
    use krill_proto::bots::{BotGroupChat, BotGroupReplyAudience, BotGroupSummary};

    let (view, cx) = setup(cx, "bot-r3a02-r3a05-inline-rename");
    let group_summary = BotGroupSummary {
        group: BotGroupChat {
            id: "grp-ime".into(),
            name: "Ops".into(),
            bot_ids: vec![BotId::new("krill").unwrap()],
            description: String::new(),
            created_at_ms: 1,
            updated_at_ms: 1,
        },
        reply_audience: BotGroupReplyAudience::Mentions,
        threads: Vec::new(),
        latest_message: None,
        active_turns: Vec::new(),
    };
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let bots = s.sidebar_bots.clone();
            s.apply_sidebar_state(0, bots, vec![group_summary], cx);
            let id = BotId::new("krill").unwrap();
            s.start_bot_rename_on(&HostId::Local, &id, window, cx);
        });
    });
    cx.run_until_parked();

    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let input = s.bot_ui.renaming.as_ref().unwrap().2.clone();
            input.update(cx, |st, cx| {
                st.focus(window, cx);
                st.set_value("Renamed".to_owned(), window, cx);
                st.replace_and_mark_text_in_range(None, "한", None, window, cx);
            });
        });
    });
    cx.run_until_parked();

    // First Escape cancels IME preedit only, keeping inline bot rename open.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert!(
            s.bot_ui.renaming.is_some(),
            "Escape during IME composition must not cancel bot inline rename"
        );
    });

    // Modified Enter (Cmd+Shift+Enter / Shift+Enter) must not commit bot rename.
    for key in ["secondary-shift-enter", "shift-enter", "secondary-enter"] {
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        view.read_with(cx, |s, _| {
            assert!(
                s.bot_ui.renaming.is_some(),
                "{key} must not commit bot inline rename"
            );
        });
    }

    // Second Escape (no IME composition) cancels bot rename.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    view.read_with(cx, |s, _| assert!(s.bot_ui.renaming.is_none()));

    // Same for group inline rename.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.start_group_rename_on(&HostId::Local, "grp-ime", window, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let input = s.bot_ui.renaming_group.as_ref().unwrap().2.clone();
            input.update(cx, |st, cx| {
                st.focus(window, cx);
                st.set_value("RenamedGrp".to_owned(), window, cx);
                st.replace_and_mark_text_in_range(None, "한", None, window, cx);
            });
        });
    });
    cx.run_until_parked();

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert!(
            s.bot_ui.renaming_group.is_some(),
            "Escape during IME composition must not cancel group inline rename"
        );
    });
    for key in ["secondary-shift-enter", "shift-enter", "secondary-enter"] {
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        view.read_with(cx, |s, _| {
            assert!(
                s.bot_ui.renaming_group.is_some(),
                "{key} must not commit group inline rename"
            );
        });
    }
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    view.read_with(cx, |s, _| assert!(s.bot_ui.renaming_group.is_none()));
}

#[gpui::test]
fn bot_attention_facts_and_lifecycle_panel_reset_dedup_and_group_rename_rollback(
    cx: &mut TestAppContext,
) {
    use crate::shell::bot_panel::HomeChrome;
    use krill_app_core::hosts::HostId;
    use krill_bots_ui::bots::DetailTab;
    use krill_proto::bots::{
        BotConfig, BotGroupChat, BotGroupReplyAudience, BotGroupSummary, BotRpcRequest,
        BotRpcResponse,
    };

    let (view, cx) = setup(cx, "bot-ub13-ub16-ub43-ub44-ub45");
    let group_summary = BotGroupSummary {
        group: BotGroupChat {
            id: "grp-rb".into(),
            name: "Original Name".into(),
            bot_ids: vec![BotId::new("krill").unwrap()],
            description: String::new(),
            created_at_ms: 1,
            updated_at_ms: 1,
        },
        reply_audience: BotGroupReplyAudience::Mentions,
        threads: Vec::new(),
        latest_message: None,
        active_turns: Vec::new(),
    };
    let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(|req| match req {
        BotRpcRequest::StartBotSession { bot_id, .. } => Ok(BotRpcResponse::SessionStarted {
            bot_id: bot_id.clone(),
            session_id: SessionId(21), // Already in krill's sessions!
            pid: 123,
        }),
        BotRpcRequest::UpdateGroup { .. } => Ok(BotRpcResponse::Error("rename refused".into())),
        _ => Ok(BotRpcResponse::Ok),
    });

    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            // UB-16: bot with attention > 0 and idle sessions must have needs_you == true.
            let mut attn_bot = bot(
                "attn",
                "Attn Bot",
                "Needs review",
                vec![chat("attn", 41, "")],
            );
            attn_bot.attention = 2;
            let facts = s.bot_facts(&attn_bot, None, cx);
            assert!(facts.needs_you);

            let bots = s.sidebar_bots.clone();
            s.bot_rpc_override = Some(rpc);
            s.apply_sidebar_state(0, bots, vec![group_summary], cx);

            // UB-43: SessionStarted with existing session_id must not duplicate row.sessions.
            let krill_id = BotId::new("krill").unwrap();
            s.start_bot_session_in_on(&HostId::Local, krill_id.clone(), None, None, cx);

            // UB-44: rename_group_rpc_on rolls back optimistic name on Err.
            s.rename_group_rpc_on(&HostId::Local, "grp-rb", "Optimistic Name", cx);
            assert_eq!(s.sidebar_groups[0].group.name, "Optimistic Name");

            // UB-13 & UB-45: delete_bot_keep_folder_on clears panel shown/settings/pending_draft/home_chrome.
            let zed_id = BotId::new("zed").unwrap();
            s.bot_ui.panel.shown = Some((HostId::Local, zed_id.clone(), DetailTab::SoulMemory));
            s.bot_ui.panel.settings = Some(DetailTab::SoulMemory);
            s.bot_ui.panel.pending_draft = Some((HostId::Local, zed_id.clone(), "draft".into()));
            s.bot_ui.panel.home_chrome = HomeChrome {
                host: Some(HostId::Local),
                bot_id: Some(zed_id.clone()),
                quiet_line: Some(("Running".into(), None, true)),
                ..Default::default()
            };
            s.bot_ui.panel.stale = false;
            // DESK-30: the cleanup runs once `DeleteBot` succeeds; S2-08 covers that path.
            s.cleanup_deleted_bot_on(&HostId::Local, &zed_id, cx);
            assert!(s.bot_ui.panel.shown.is_none());
            assert!(s.bot_ui.panel.settings.is_none());
            assert!(s.bot_ui.panel.pending_draft.is_none());
            assert!(s.bot_ui.panel.home_chrome.bot_id.is_none());
            assert!(s.bot_ui.panel.stale);

            // UB-13: same-host Created event clears panel shown/settings/pending_draft and marks stale.
            s.bot_ui.panel.shown = Some((HostId::Local, krill_id.clone(), DetailTab::Items));
            s.bot_ui.panel.settings = Some(DetailTab::Settings);
            s.bot_ui.panel.pending_draft = Some((HostId::Local, krill_id, "old".into()));
            s.bot_ui.panel.stale = false;
            let created_cfg =
                BotConfig::new(BotId::new("fresh").unwrap(), "Fresh", "claude", 1).unwrap();
            s.on_new_bot_event(
                &krill_bots_ui::bots::new_bot::Event::Created {
                    bot: Box::new(created_cfg),
                    warning: None,
                    host: HostId::Local,
                    kickoff: None,
                },
                window,
                cx,
            );
            assert!(s.bot_ui.panel.shown.is_none());
            assert!(s.bot_ui.panel.settings.is_none());
            assert!(s.bot_ui.panel.pending_draft.is_none());
            assert!(s.bot_ui.panel.stale);
        });
    });
    cx.run_until_parked();

    view.read_with(cx, |s, _| {
        let krill_row = s
            .sidebar_bots
            .iter()
            .find(|b| b.id.as_str() == "krill")
            .unwrap();
        assert_eq!(
            krill_row
                .sessions
                .iter()
                .filter(|x| x.session_id == SessionId(21))
                .count(),
            1,
            "duplicate session_id must not be inserted into row.sessions"
        );
        assert_eq!(
            s.sidebar_groups[0].group.name, "Original Name",
            "failed group rename must roll back optimistic name"
        );
    });
}

#[gpui::test]
fn refresh_bot_up_next_batches_suggestions_once_for_multiple_bots(cx: &mut TestAppContext) {
    use krill_app_core::hosts::HostId;
    use krill_proto::bots::{BotRpcRequest, BotRpcResponse};
    cx.update(gpui_component::init);
    let (view, cx) = cx.add_window_view(|_, cx| Shell::new(None, cx));
    cx.run_until_parked();

    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let calls_bg = calls.clone();
    let rpc: krill_bots_ui::bots::BotRpcCall = std::sync::Arc::new(move |req| match req {
        BotRpcRequest::ListSuggestions { bot_id, .. } => {
            calls_bg
                .lock()
                .unwrap()
                .push(format!("suggestions:{bot_id:?}"));
            let mut rows = Vec::new();
            for i in 0..4 {
                rows.push(krill_proto::bots::BotSuggestion {
                    id: format!("sug-{i}"),
                    bot_id: BotId::new(format!("bot-{i}")).unwrap(),
                    title: format!("Task {i}"),
                    why: String::new(),
                    ask: String::new(),
                    link: None,
                    source: None,
                    created_at_ms: 500,
                    dismissed: false,
                });
            }
            Ok(BotRpcResponse::Suggestions(rows))
        }
        BotRpcRequest::GetBotUpcoming { bot_id } => {
            calls_bg.lock().unwrap().push(format!("upcoming:{bot_id}"));
            let seen_ms = if bot_id.as_str() == "bot-0" { 600 } else { 100 };
            Ok(BotRpcResponse::Upcoming(krill_proto::bots::BotUpcoming {
                up_next_seen_ms: seen_ms,
                ..krill_proto::bots::BotUpcoming::default()
            }))
        }
        _ => Ok(BotRpcResponse::Ok),
    });

    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.bot_rpc_overrides.clear();
            s.bot_rpc_override = Some(rpc.clone());
            let bots: Vec<_> = (0..4)
                .map(|i| bot(&format!("bot-{i}"), &format!("Bot {i}"), "desc", vec![]))
                .collect();
            s.apply_sidebar_bots(0, bots, cx);
            s.sync_bot_sidebar_ephemeral(window, cx);
        });
    });
    cx.run_until_parked();

    let recorded = calls.lock().unwrap().clone();
    assert_eq!(
        recorded
            .iter()
            .filter(|c| c.starts_with("suggestions:"))
            .count(),
        1,
        "4 bots must issue exactly 1 ListSuggestions(None) call, not 4: {recorded:?}"
    );
    assert_eq!(
        recorded[0], "suggestions:None",
        "first request in batch must be global ListSuggestions(None)"
    );
    assert_eq!(
        recorded.len(),
        5,
        "expected N+1=5 RPCs instead of 2N=8: {recorded:?}"
    );
    view.read_with(cx, |s, _| {
        assert_eq!(
            s.bot_ui
                .up_next_unseen
                .get(&(HostId::Local, BotId::new("bot-0").unwrap()))
                .copied(),
            None
        );
        for i in 1..4 {
            assert_eq!(
                s.bot_ui
                    .up_next_unseen
                    .get(&(HostId::Local, BotId::new(format!("bot-{i}")).unwrap()))
                    .copied(),
                Some(1)
            );
        }
    });
}

#[gpui::test]
fn multi_host_bots_show_host_badge_route_actions_isolate_same_id_and_prune_on_disconnect(
    cx: &mut TestAppContext,
) {
    use std::sync::Mutex;

    use crate::shell::bot_panel::HomeChrome;
    use krill_app_core::hosts::{HostId, HostStatus, RemoteHostSpec};
    use krill_bots_ui::bots::DetailTab;
    use krill_proto::bots::{
        BotConfig, BotGroupChat, BotGroupReplyAudience, BotGroupSummary, BotRpcRequest,
        BotRpcResponse,
    };

    let (view, cx) = open(cx, state_path("multi-host-bots-badge-routing-prune"));
    cx.simulate_resize(gpui::size(px(1400.), px(1000.)));

    let remote_host = HostId::Remote("oci-yd-bot".to_owned());
    let shared_id = BotId::new("ai-owen").unwrap();
    let local_only_id = BotId::new("local-helper").unwrap();

    let mut local_shared_cfg = BotConfig::new(
        shared_id.clone(),
        "AI오웬 (로컬)",
        "claude",
        1_700_000_000_000,
    )
    .unwrap();
    local_shared_cfg.description = "로컬 어시스턴트".to_owned();
    local_shared_cfg.avatar = Some("A1".to_owned());

    let mut local_only_cfg = BotConfig::new(
        local_only_id.clone(),
        "로컬 도우미",
        "claude",
        1_700_000_000_000,
    )
    .unwrap();
    local_only_cfg.description = "로컬 전용".to_owned();
    local_only_cfg.avatar = Some("B1".to_owned());

    let mut remote_shared_cfg =
        BotConfig::new(shared_id.clone(), "AI오웬", "claude", 1_700_000_000_000).unwrap();
    remote_shared_cfg.description = "윤자동 원격 봇".to_owned();
    remote_shared_cfg.avatar = Some("E1".to_owned());

    let local_session = BotSessionSummary {
        session_id: SessionId(501),
        bot_id: shared_id.clone(),
        link_id: None,
        pid: 10,
        live: true,
        working: false,
        label: "AI오웬 (로컬)".to_owned(),
        created_at_ms: 1_700_000_001_000,
        kind: krill_proto::bots::BotSessionKind::Home,
        last_error: None,
        last_message: None,
        last_activity_at_ms: 0,
        engine_mode: krill_proto::bots::BotEngineMode::Pty,
        lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
        active_agent_id: None,
        staged_agent_id: None,
    };
    let remote_session = BotSessionSummary {
        session_id: SessionId(501),
        bot_id: shared_id.clone(),
        link_id: None,
        pid: 20,
        live: true,
        working: false,
        label: "AI오웬".to_owned(),
        created_at_ms: 1_700_000_001_000,
        kind: krill_proto::bots::BotSessionKind::Home,
        last_error: None,
        last_message: None,
        last_activity_at_ms: 0,
        engine_mode: krill_proto::bots::BotEngineMode::Pty,
        lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
        active_agent_id: None,
        staged_agent_id: None,
    };
    let remote_group = BotGroupSummary {
        group: BotGroupChat {
            id: "grp-shared".into(),
            name: "윤자동 팀".into(),
            bot_ids: vec![shared_id.clone()],
            description: "원격 그룹".into(),
            created_at_ms: 1_700_000_000_000,
            updated_at_ms: 1_700_000_000_000,
        },
        reply_audience: BotGroupReplyAudience::Mentions,
        threads: Vec::new(),
        latest_message: None,
        active_turns: Vec::new(),
    };

    let local_mutations: Arc<Mutex<Vec<String>>> = Arc::default();
    let remote_mutations: Arc<Mutex<Vec<String>>> = Arc::default();
    let local_mut_bg = Arc::clone(&local_mutations);
    let remote_mut_bg = Arc::clone(&remote_mutations);

    let local_bots_rpc = vec![local_shared_cfg.clone(), local_only_cfg.clone()];
    let local_sessions_rpc = vec![local_session];
    let local_rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| match req {
        BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(local_bots_rpc.clone())),
        BotRpcRequest::ListItems { .. } => Ok(BotRpcResponse::Items(Vec::new())),
        BotRpcRequest::ListAccessRequests { .. } => Ok(BotRpcResponse::AccessRequests(Vec::new())),
        BotRpcRequest::ListBotSessions { .. } => {
            Ok(BotRpcResponse::BotSessions(local_sessions_rpc.clone()))
        }
        BotRpcRequest::ListGroupSummaries => Ok(BotRpcResponse::GroupSummaries(Vec::new())),
        BotRpcRequest::ListSuggestions { .. } => Ok(BotRpcResponse::Suggestions(Vec::new())),
        BotRpcRequest::GetBotUpcoming { .. } => Ok(BotRpcResponse::Upcoming(
            krill_proto::bots::BotUpcoming::default(),
        )),
        BotRpcRequest::UpdateBot(p) => {
            local_mut_bg
                .lock()
                .unwrap()
                .push(format!("update:{}:{:?}:{:?}", p.bot_id, p.name, p.paused));
            let mut updated = local_shared_cfg.clone();
            if let Some(paused) = p.paused {
                updated.paused = paused;
            }
            if let Some(name) = &p.name {
                updated.name.clone_from(name);
            }
            Ok(BotRpcResponse::Bot(Box::new(updated)))
        }
        BotRpcRequest::WithCapabilities { request, .. } => match request.as_ref() {
            BotRpcRequest::StartBotSession { bot_id, .. } => {
                local_mut_bg.lock().unwrap().push(format!("start:{bot_id}"));
                Ok(BotRpcResponse::SessionStarted {
                    bot_id: bot_id.clone(),
                    session_id: SessionId(701),
                    pid: 9001,
                })
            }
            _ => Ok(BotRpcResponse::Ok),
        },
        BotRpcRequest::StartBotSession { bot_id, .. } => {
            local_mut_bg.lock().unwrap().push(format!("start:{bot_id}"));
            Ok(BotRpcResponse::SessionStarted {
                bot_id: bot_id.clone(),
                session_id: SessionId(701),
                pid: 701,
            })
        }
        BotRpcRequest::StopBotSession { bot_id, session_id } => {
            local_mut_bg
                .lock()
                .unwrap()
                .push(format!("stop:{bot_id}:{}", session_id.0));
            Ok(BotRpcResponse::Ok)
        }
        BotRpcRequest::DeleteBot { bot_id, .. } => {
            local_mut_bg
                .lock()
                .unwrap()
                .push(format!("delete:{bot_id}"));
            Ok(BotRpcResponse::Deleted {
                bot_id: bot_id.clone(),
            })
        }
        _ => Ok(BotRpcResponse::Ok),
    });

    let remote_bots_rpc = vec![remote_shared_cfg.clone()];
    let remote_sessions_rpc = vec![remote_session];
    let remote_groups_rpc = vec![remote_group];
    let remote_rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| match req {
        BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(remote_bots_rpc.clone())),
        BotRpcRequest::ListItems { .. } => Ok(BotRpcResponse::Items(Vec::new())),
        BotRpcRequest::ListAccessRequests { .. } => Ok(BotRpcResponse::AccessRequests(Vec::new())),
        BotRpcRequest::ListBotSessions { .. } => {
            Ok(BotRpcResponse::BotSessions(remote_sessions_rpc.clone()))
        }
        BotRpcRequest::ListGroupSummaries => {
            Ok(BotRpcResponse::GroupSummaries(remote_groups_rpc.clone()))
        }
        BotRpcRequest::ListSuggestions { .. } => Ok(BotRpcResponse::Suggestions(Vec::new())),
        BotRpcRequest::GetBotUpcoming { .. } => Ok(BotRpcResponse::Upcoming(
            krill_proto::bots::BotUpcoming::default(),
        )),
        BotRpcRequest::UpdateBot(p) => {
            remote_mut_bg
                .lock()
                .unwrap()
                .push(format!("update:{}:{:?}:{:?}", p.bot_id, p.name, p.paused));
            let mut updated = remote_shared_cfg.clone();
            if let Some(paused) = p.paused {
                updated.paused = paused;
            }
            if let Some(name) = &p.name {
                updated.name.clone_from(name);
            }
            Ok(BotRpcResponse::Bot(Box::new(updated)))
        }
        BotRpcRequest::WithCapabilities { request, .. } => match request.as_ref() {
            BotRpcRequest::StartBotSession { bot_id, .. } => {
                remote_mut_bg
                    .lock()
                    .unwrap()
                    .push(format!("start:{bot_id}"));
                Ok(BotRpcResponse::SessionStarted {
                    bot_id: bot_id.clone(),
                    session_id: SessionId(702),
                    pid: 9002,
                })
            }
            _ => Ok(BotRpcResponse::Ok),
        },
        BotRpcRequest::StartBotSession { bot_id, .. } => {
            remote_mut_bg
                .lock()
                .unwrap()
                .push(format!("start:{bot_id}"));
            Ok(BotRpcResponse::SessionStarted {
                bot_id: bot_id.clone(),
                session_id: SessionId(801),
                pid: 801,
            })
        }
        BotRpcRequest::StopBotSession { bot_id, session_id } => {
            remote_mut_bg
                .lock()
                .unwrap()
                .push(format!("stop:{bot_id}:{}", session_id.0));
            Ok(BotRpcResponse::Ok)
        }
        BotRpcRequest::DeleteBot { bot_id, .. } => {
            remote_mut_bg
                .lock()
                .unwrap()
                .push(format!("delete:{bot_id}"));
            Ok(BotRpcResponse::Deleted {
                bot_id: bot_id.clone(),
            })
        }
        _ => Ok(BotRpcResponse::Ok),
    });

    let remote_spec = RemoteHostSpec {
        id: "oci-yd-bot".to_owned(),
        label: "윤자동-봇".to_owned(),
        address: "ubuntu@oci-yd-bot".to_owned(),
        port: None,
        identity_file: None,
        remote_socket: None,
    };

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.link = crate::shell::Link::Up;
            s.launch_host = HostId::Local;
            s.panel_collapsed = false;
            s.host_statuses = vec![(remote_spec.clone(), HostStatus::Connected)];
            s.bot_rpc_overrides.insert(HostId::Local, local_rpc);
            s.bot_rpc_overrides.insert(remote_host.clone(), remote_rpc);
            s.sidebar.update(cx, |sb, cx| {
                sb.set_remote_snapshot_for_test(
                    "oci-yd-bot",
                    HostStatus::Connected,
                    sidebar::Snapshot::default(),
                    cx,
                );
            });
            s.refresh_bots_badge(cx);
        });
    });
    cx.run_until_parked();

    // 1. Both local and remote bots (including duplicate BotId) and remote group appear,
    //    with visible host badges on remote rows only.
    assert!(
        cx.debug_bounds("bot-row-host-ai-owen").is_some(),
        "remote bot row must render visible host badge"
    );
    assert!(
        cx.debug_bounds("bot-row-host-local-helper").is_none(),
        "local bot row must not render remote host badge"
    );
    assert!(
        cx.debug_bounds("bot-group-row-host-grp-shared").is_some(),
        "remote group row must render visible host badge"
    );
    view.read_with(cx, |s, _| {
        assert_eq!(s.sidebar_bots.len(), 3);
        assert!(
            s.sidebar_bots
                .iter()
                .any(|b| b.host == HostId::Local && b.id == shared_id)
        );
        assert!(
            s.sidebar_bots
                .iter()
                .any(|b| b.host == remote_host && b.id == shared_id)
        );
    });

    // Search results also show the remote host badge for remote bots.
    click(cx, "bots-section-search");
    cx.simulate_input("AI오웬");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("bot-search-host-ai-owen").is_some(),
        "remote bot search result must render visible host badge"
    );
    click(cx, "bots-section-search");

    // 2. All remote bot actions route to `remote_host` RPC even while `launch_host == HostId::Local`.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            assert_eq!(s.launch_host, HostId::Local);
            s.set_bot_paused_on(&remote_host, shared_id.clone(), true, cx);
            s.rename_bot_on(&remote_host, shared_id.clone(), "AI오웬-수정".into(), cx);
            s.stop_bot_chat_on(&remote_host, shared_id.clone(), SessionId(501), cx);
            // Unpause before starting a new remote session.
            s.set_bot_paused_on(&remote_host, shared_id.clone(), false, cx);
            s.start_bot_session_in_on(&remote_host, shared_id.clone(), None, None, cx);
        });
    });
    cx.run_until_parked();

    assert!(
        local_mutations.lock().unwrap().is_empty(),
        "remote bot actions must never leak to local launch_host RPC: {:?}",
        local_mutations.lock().unwrap()
    );
    {
        let ops = remote_mutations.lock().unwrap();
        assert!(ops.iter().any(|op| op == "update:ai-owen:None:Some(true)"));
        assert!(
            ops.iter()
                .any(|op| op == "update:ai-owen:Some(\"AI오웬-수정\"):None")
        );
        assert!(ops.iter().any(|op| op == "stop:ai-owen:501"));
        assert!(ops.iter().any(|op| op == "start:ai-owen"));
    }

    // 3. HomeChrome and worker-lineage isolation across hosts sharing BotId / SessionId.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let wt = "/remote/yd/.worktrees/worker-1";
            s.orch_snapshot = Arc::new(worker_store(999, 1001, "/local/repo"));
            s.remote_orch_snapshots
                .insert(remote_host.clone(), Arc::new(worker_store(501, 1002, wt)));
            assert!(
                s.is_bot_chat_worker_session(&remote_host, SessionId(1002), cx),
                "remote bot chat worker must be recognized on remote host"
            );
            // A local orchestration run whose coordinator has session_id 801 (remote-only bot chat)
            // must NOT match the remote bot when queried on HostId::Local.
            s.orch_snapshot = Arc::new(worker_store(801, 1003, "/local/repo"));
            assert!(
                !s.is_bot_chat_worker_session(&HostId::Local, SessionId(1003), cx),
                "remote bot session_id must not falsely classify a local worker as a bot worker"
            );

            s.bot_ui.panel.home_chrome = HomeChrome {
                host: Some(remote_host.clone()),
                bot_id: Some(shared_id.clone()),
                quiet_line: Some(("Remote running".into(), None, true)),
                ..Default::default()
            };
            s.delete_bot_keep_folder_on(&HostId::Local, shared_id.clone(), cx);
            assert_eq!(
                s.bot_ui.panel.home_chrome.host.as_ref(),
                Some(&remote_host),
                "deleting local ai-owen must not clear remote ai-owen's HomeChrome"
            );
            assert_eq!(s.bot_ui.panel.home_chrome.bot_id.as_ref(), Some(&shared_id));
        });
    });
    cx.run_until_parked();

    // 4. BOT-18: Transient disconnect preserves cached remote bots, up_next, and panel state;
    //    only removing the remote host from config prunes them while keeping local bots intact.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let remote_bot = s
                .sidebar_bots
                .iter()
                .find(|b| b.host == remote_host && b.id == shared_id)
                .cloned()
                .expect("remote bot present before disconnect");
            s.bot_ui
                .up_next_unseen
                .insert((remote_host.clone(), shared_id.clone()), 2);
            s.bot_ui.delete = Some(remote_bot);
            s.bot_ui.panel.shown = Some((remote_host.clone(), shared_id.clone(), DetailTab::Items));
            let _ = s.bot_panel_view_on(&remote_host, cx);
            assert!(s.bot_ui.panel.view.is_some());

            // Transient disconnect while host remains configured: cache & panel MUST survive (`BOT-18`).
            s.host_statuses = vec![(remote_spec.clone(), HostStatus::Disconnected)];
            s.bot_rpc_overrides.remove(&remote_host);
            s.refresh_bots_badge(cx);
        });
    });
    cx.run_until_parked();

    view.read_with(cx, |s, _| {
        assert!(
            s.sidebar_bots.iter().any(|b| b.host == remote_host),
            "transient disconnect must preserve cached remote bots (`BOT-18`)"
        );
        assert!(
            s.bot_ui.panel.view.is_some(),
            "transient disconnect must preserve active BotPanel view (`BOT-18`)"
        );
    });

    // Removing the remote host from config prunes its bots, up_next, delete dialog, and panel.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.host_statuses.clear();
            s.host_targets.remove(&remote_host);
            s.sidebar.update(cx, |sb, cx| {
                sb.remove_remote_host_for_test("oci-yd-bot", cx);
            });
            s.refresh_bots_badge(cx);
        });
    });
    cx.run_until_parked();

    view.read_with(cx, |s, _| {
        assert!(
            !s.sidebar_bots.iter().any(|b| b.host == remote_host),
            "removed remote host's bots must be pruned from sidebar"
        );
        assert!(
            s.sidebar_bots
                .iter()
                .any(|b| b.host == HostId::Local && b.id == local_only_id),
            "local bots must remain after remote host removal"
        );
        assert!(
            !s.bot_ui
                .up_next_unseen
                .contains_key(&(remote_host.clone(), shared_id.clone())),
            "removed remote host's up_next_unseen must be pruned"
        );
        assert!(
            s.bot_ui.delete.is_none(),
            "pending delete dialog for removed remote host must be cleared"
        );
        assert!(
            s.bot_ui.panel.shown.is_none(),
            "panel.shown for removed remote host must be cleared"
        );
        assert!(
            s.bot_ui.panel.view.is_none(),
            "panel.view for removed remote host must be cleared"
        );
    });
}

#[gpui::test]
fn bot_sidebar_filter_selects_by_host_and_bot_id_and_persists(cx: &mut gpui::TestAppContext) {
    use krill_app_core::hosts::HostId;

    let (view, cx) = open(cx, state_path("bot-sidebar-filter"));
    let shared_id = BotId::new("shared-bot-id").unwrap();
    let local_only_id = BotId::new("local-only-bot").unwrap();
    let remote_host = HostId::Remote("oci-filter-host".into());

    let local_shared = bot(shared_id.as_str(), "Local Shared", "", Vec::new());
    let local_only = bot(local_only_id.as_str(), "Local Only", "", Vec::new());
    let mut remote_shared = bot(shared_id.as_str(), "Remote Shared", "", Vec::new());
    remote_shared.host = remote_host.clone();

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.bot_ui.loaded = true;
            s.sidebar_bots = vec![local_shared, local_only, remote_shared];
            cx.notify();
        });
    });
    cx.run_until_parked();

    // Initially no filter: summary is All bots, active_filters == 0.
    view.read_with(cx, |s, cx| {
        let v = s.bot_view(cx);
        assert_eq!(v.active_filters(), 0);
        assert_eq!(
            super::header::bot_visibility_summary(&v, &s.sidebar_bots),
            krill_app_core::i18n::catalog::bots::SBO_ALL_BOTS.get()
        );
    });

    // Select only the remote bot with shared_id: local bot with same BotId must NOT be selected.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.toggle_bot_filter(remote_host.as_key(), shared_id.as_str(), cx);
        });
    });
    cx.run_until_parked();

    view.read_with(cx, |s, cx| {
        let v = s.bot_view(cx);
        assert_eq!(v.active_filters(), 1);
        assert!(v.is_bot_selected(remote_host.as_key(), shared_id.as_str()));
        assert!(!v.is_bot_selected(HostId::Local.as_key(), shared_id.as_str()));
        assert!(v.contains_bot(remote_host.as_key(), shared_id.as_str()));
        assert!(!v.contains_bot(HostId::Local.as_key(), shared_id.as_str()));
        assert_eq!(
            super::header::bot_visibility_summary(&v, &s.sidebar_bots),
            "Remote Shared"
        );
    });

    // Adding a second bot updates the summary to "{n} selected" and keeps active_filters == 1.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.toggle_bot_filter(HostId::Local.as_key(), local_only_id.as_str(), cx);
        });
    });
    cx.run_until_parked();

    view.read_with(cx, |s, cx| {
        let v = s.bot_view(cx);
        assert_eq!(v.active_filters(), 1);
        assert_eq!(
            super::header::bot_visibility_summary(&v, &s.sidebar_bots),
            krill_app_core::i18n::catalog::bots::SBO_BOTS_SELECTED_COUNT.format(&[("n", "2")])
        );
    });

    // Clearing the filter resets active_filters to 0 and shows all bots again.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.clear_bot_filter(cx);
        });
    });
    cx.run_until_parked();

    view.read_with(cx, |s, cx| {
        let v = s.bot_view(cx);
        assert_eq!(v.active_filters(), 0);
        assert!(!v.has_bot_filter());
        assert!(v.contains_bot(HostId::Local.as_key(), shared_id.as_str()));
        assert!(v.contains_bot(remote_host.as_key(), shared_id.as_str()));
    });
}

/// SHELL-2: Deleting a bot that has a split pane in a background tab must close only the bot pane
/// without touching the user's unrelated active tab/pane.
#[gpui::test]
fn close_panes_for_bot_closes_background_split_without_touching_active_tab(
    cx: &mut TestAppContext,
) {
    use krill_app_core::hosts::HostId;
    use krill_app_core::layout::Axis;
    use std::collections::HashSet;

    let (view, cx) = open(cx, state_path("bot-shell2-close-panes-bot"));
    let (p_bot, p_sibling, p_active) = view.update(cx, |s, cx| {
        // Tab 0 (background): split [bot_pane, sibling_pane].
        let p_bot = s.layout.focused().unwrap();
        s.layout.set_session(p_bot, SessionId(101));
        s.layout.split(Axis::Horizontal);
        let p_sibling = s.layout.focused().unwrap();
        s.layout.set_session(p_sibling, SessionId(102));

        // Tab 1 (active): [unrelated_pane].
        s.layout.new_tab();
        let p_active = s.layout.focused().unwrap();
        s.layout.set_session(p_active, SessionId(103));
        assert_eq!(s.layout.active(), 1);

        let sessions: HashSet<SessionId> = [SessionId(101)].into_iter().collect();
        s.close_panes_for_bot(&HostId::Local, &sessions, cx);
        (p_bot, p_sibling, p_active)
    });
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert_eq!(
            s.layout.active(),
            1,
            "active unrelated tab must stay active"
        );
        assert_eq!(
            s.layout.focused(),
            Some(p_active),
            "unrelated active pane must stay focused"
        );
        assert!(s.layout.pane_exists(p_active));
        assert!(
            s.layout.pane_exists(p_sibling),
            "sibling pane in background tab must stay open"
        );
        assert!(
            !s.layout.pane_exists(p_bot),
            "deleted bot's split pane in background tab must be closed"
        );
    });
}

/// SHELL-5b: Group chat `@mention` menu syncs on arrow-key cursor movement into/out of `@al`,
/// applies cleanly when clicking a mention row, and dismisses when clicking outside.
#[gpui::test]
fn group_mention_menu_syncs_on_cursor_arrows_and_dismisses_on_outside_click(
    cx: &mut TestAppContext,
) {
    use crate::shell::bot_group_chat::{GroupRoomKey, RoomState};
    use krill_app_core::hosts::HostId;
    use krill_proto::bots::{
        BotGroupChat, BotGroupReplyAudience, BotGroupRoomView, BotGroupSummary, BotRpcResponse,
    };

    let (view, cx) = open(cx, state_path("bot-shell5b-mention-cursor-sync"));
    let grp = BotGroupChat {
        id: "grp-mention".into(),
        name: "Mention Crew".into(),
        bot_ids: vec![BotId::new("alice").unwrap(), BotId::new("bob").unwrap()],
        description: String::new(),
        created_at_ms: 1,
        updated_at_ms: 1,
    };
    let room_view = BotGroupRoomView {
        group: grp.clone(),
        reply_audience: BotGroupReplyAudience::All,
        threads: Vec::new(),
        active_thread_id: None,
        messages: Vec::new(),
        has_earlier: false,
        active_turns: Vec::new(),
    };
    let rv_clone = room_view.clone();
    let rpc: krill_bots_ui::bots::BotRpcCall =
        Arc::new(move |_| Ok(BotRpcResponse::GroupRoom(rv_clone.clone())));
    let room_key = GroupRoomKey {
        host: HostId::Local,
        group_id: grp.id.clone(),
        thread_id: None,
    };

    cx.update(|window, cx| {
        window.activate_window();
        view.update(cx, |s, cx| {
            s.bot_rpc_override = Some(rpc.clone());
            s.apply_sidebar_state(
                0,
                vec![
                    bot("alice", "Alice", "", vec![chat("alice", 51, "")]),
                    bot("bob", "Bob", "", vec![chat("bob", 52, "")]),
                ],
                vec![BotGroupSummary {
                    group: grp.clone(),
                    reply_audience: BotGroupReplyAudience::All,
                    threads: Vec::new(),
                    latest_message: None,
                    active_turns: Vec::new(),
                }],
                cx,
            );
            s.bot_ui.group_chat.rooms.insert(
                room_key.clone(),
                RoomState {
                    room: Some(room_view),
                    last_poll_ms: 1,
                    ..RoomState::default()
                },
            );
            s.open_bot_group(&grp.id, None, Some(window), cx);
        });
    });
    cx.run_until_parked();

    // Put "@al tail" in the composer with cursor at end ("tail") — menu must be closed.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let input = s.bot_ui.group_chat.rooms[&room_key]
                .composer
                .as_ref()
                .unwrap()
                .0
                .clone();
            input.update(cx, |st, cx| {
                st.focus(window, cx);
                st.set_value("@al tail", window, cx);
                st.set_cursor_position(gpui_component::input::Position::new(0, 8), window, cx);
            });
            s.bot_ui.group_chat.rooms.get_mut(&room_key).unwrap().draft = "@al tail".into();
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("group-mention-menu").is_none(),
        "cursor at end of 'tail' must not show mention menu"
    );

    let press_key = |cx: &mut VisualTestContext, key: &str| {
        let keystroke = gpui::Keystroke::parse(key).unwrap();
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(gpui::KeyUpEvent { keystroke });
        cx.run_until_parked();
    };

    // Move left 5 times ("t","a","i","l"," ") back onto "@al" -> menu opens via arrow key sync.
    for _ in 0..5 {
        press_key(cx, "left");
    }
    assert!(
        cx.debug_bounds("group-mention-menu").is_some(),
        "arrowing back into '@al' must open group-mention-menu"
    );

    // Clicking outside (`bot-group-empty-state`) dismisses the menu cleanly via `on_mouse_down_out`.
    let outside = cx
        .debug_bounds("bot-group-empty-state")
        .expect("bot-group-empty-state must render");
    cx.simulate_click(outside.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("group-mention-menu").is_none(),
        "clicking outside must dismiss group-mention-menu"
    );

    // Refocus composer, arrow right off `@al` (clears stale mention_dismissed_at) then left back in.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let input = s.bot_ui.group_chat.rooms[&room_key]
                .composer
                .as_ref()
                .unwrap()
                .0
                .clone();
            input.update(cx, |st, cx| st.focus(window, cx));
        });
    });
    cx.run_until_parked();
    press_key(cx, "right");
    press_key(cx, "left");
    assert!(
        cx.debug_bounds("group-mention-menu").is_some(),
        "moving off and back onto '@al' must clear stale dismissal and reopen menu"
    );

    // Clicking a mention row button inside the menu must apply cleanly before blur dismisses it.
    let row = cx
        .debug_bounds("grp-mention-alice")
        .expect("alice mention row must render");
    cx.simulate_click(row.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    view.read_with(cx, |s, cx| {
        let draft = s.bot_ui.group_chat.rooms[&room_key]
            .composer
            .as_ref()
            .unwrap()
            .0
            .read(cx)
            .value()
            .to_string();
        assert_eq!(draft, "@alice tail");
    });
    assert!(cx.debug_bounds("group-mention-menu").is_none());
}

#[gpui::test]
fn left_sidebar_delete_chat_closes_open_tab_hides_row_and_panel_more_stops_propagation(
    cx: &mut TestAppContext,
) {
    use krill_app_core::hosts::HostId;
    use krill_proto::bots::{BotRpcRequest, BotRpcResponse};
    use std::sync::{Arc, Mutex};

    let (view, cx) = open(cx, state_path("bot-delete-chat-unified-and-panel-more"));
    let krill_id = BotId::new("krill").unwrap();
    let calls: Arc<Mutex<Vec<SessionId>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_ref = Arc::clone(&calls);
    let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| match req {
        BotRpcRequest::StopBotSession { session_id, .. } => {
            calls_ref.lock().unwrap().push(*session_id);
            if *session_id == SessionId(23) {
                Err("cannot delete 23".to_owned())
            } else {
                Ok(BotRpcResponse::Ok)
            }
        }
        _ => Ok(BotRpcResponse::Ok),
    });

    cx.update(|window, cx| {
        window.activate_window();
        view.update(cx, |s, cx| {
            s.bot_rpc_override = Some(rpc.clone());
            let c21 = chat("krill", 21, "");
            let c22 = chat("krill", 22, "");
            let c23 = chat("krill", 23, "");
            let krill = bot("krill", "Krill", "Helper", vec![c21, c22, c23]);
            s.apply_sidebar_bots(0, vec![krill], cx);
            // Open chat 22 in a tab so deleting it from left sidebar must close that tab.
            s.open_bot_session_on(&HostId::Local, &krill_id, SessionId(22), cx);
        });
    });
    cx.run_until_parked();

    view.read_with(cx, |s, _| {
        let open_22 = (0..s.layout.tabs().len())
            .flat_map(|i| s.layout.tab_panes(i))
            .any(|p| s.layout.session(p) == Some(SessionId(22)));
        assert!(open_22, "chat 22 tab must be open before deletion");
    });

    // 1. Left-sidebar delete (`stop_bot_chat_on`) closes the open tab, optimistically hides the row
    //    in `bot_facts`, and sends `StopBotSession`.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.stop_bot_chat_on(&HostId::Local, krill_id.clone(), SessionId(22), cx);
            assert!(
                s.bot_ui
                    .panel
                    .deleted_chats
                    .contains(&(HostId::Local, SessionId(22))),
                "deleted_chats must optimistically record deleted chat"
            );
            let facts = s.bot_facts(&s.sidebar_bots[0], None, cx);
            assert!(
                facts.chats.iter().all(|c| c.session != SessionId(22)),
                "bot_facts must immediately hide deleted chat from left sidebar"
            );
        });
    });
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        let open_22 = (0..s.layout.tabs().len())
            .flat_map(|i| s.layout.tab_panes(i))
            .any(|p| s.layout.session(p) == Some(SessionId(22)));
        assert!(
            !open_22,
            "left-sidebar delete chat must close open tab for the deleted chat"
        );
    });
    assert!(calls.lock().unwrap().contains(&SessionId(22)));

    // 2. Failed RPC rolls back optimistic `deleted_chats` and sets notice.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.stop_bot_chat_on(&HostId::Local, krill_id.clone(), SessionId(23), cx);
        });
    });
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert!(
            !s.bot_ui
                .panel
                .deleted_chats
                .contains(&(HostId::Local, SessionId(23))),
            "failed delete RPC must roll back deleted_chats"
        );
        assert_eq!(s.notice.as_deref(), Some("cannot delete 23"));
    });

    // 3. Offline remote host (`bot_rpc_on == None`) must not optimistically mutate `deleted_chats`.
    let offline_host = HostId::Remote("offline-box".into());
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.delete_bot_chat_on(&offline_host, krill_id.clone(), SessionId(99), cx);
        });
    });
    view.read_with(cx, |s, _| {
        assert!(
            !s.bot_ui
                .panel
                .deleted_chats
                .contains(&(offline_host.clone(), SessionId(99))),
            "delete_bot_chat_on must not mutate deleted_chats when host RPC is unavailable"
        );
    });

    // 4. Right-panel `⋯` button stops propagation and does not click through to open that chat.
    // Clear the error notice toast from step 2 and advance past its exit timer so its TopRight
    // slide animation cannot intercept clicks on `bot-panel-tab-chats` under slower CI timing.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.notice = None;
            s.open_bot_session_on(&HostId::Local, &krill_id, SessionId(21), cx);
            s.panel_collapsed = false;
            s.layout.panel_collapsed = false;
            cx.notify();
        });
    });
    cx.run_until_parked();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("notice").is_none(),
        "cleared error notice toast must be dismissed before clicking top-right panel tabs"
    );
    click(cx, "bot-panel-tab-chats");
    let row_23 = cx
        .debug_bounds("bot-panel-chat-23")
        .expect("chat 23 row in right panel Chats tab");
    cx.simulate_mouse_move(row_23.center(), None, Modifiers::default());
    cx.run_until_parked();
    let more_23 = cx
        .debug_bounds("bot-panel-chat-more-23")
        .expect("hovering right-panel chat row reveals more button");
    cx.simulate_click(more_23.center(), Modifiers::default());
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert_eq!(
            s.focused_session(),
            Some((HostId::Local, SessionId(21))),
            "clicking right-panel ⋯ button must not bubble through and switch focus to chat 23"
        );
    });
}

#[gpui::test]
fn bot_delete_dialogs_clamp_narrow_viewport_restore_focus_and_search_handles_escape(
    cx: &mut TestAppContext,
) {
    use gpui::{px, size};
    use krill_app_core::hosts::HostId;
    use krill_proto::bots::{BotGroupChat, BotGroupReplyAudience, BotGroupSummary};

    let (view, cx) = setup(cx, "bot-dialogs-clamp-focus-and-search-esc");
    let grp = BotGroupChat {
        id: "grp-clamp".into(),
        name: "Clamp Group".into(),
        bot_ids: vec![BotId::new("krill").unwrap()],
        description: String::new(),
        created_at_ms: 1,
        updated_at_ms: 1,
    };
    cx.update(|window, cx| {
        window.activate_window();
        view.update(cx, |s, cx| {
            s.sidebar_groups = vec![super::SidebarGroup {
                host: HostId::Local,
                summary: BotGroupSummary {
                    group: grp.clone(),
                    reply_audience: BotGroupReplyAudience::All,
                    threads: Vec::new(),
                    latest_message: None,
                    active_turns: Vec::new(),
                },
            }];
            s.focus.focus(window, cx);
            cx.notify();
        });
    });
    cx.simulate_resize(size(px(360.), px(640.)));
    cx.run_until_parked();

    // 1. Bot delete dialog clamps to narrow viewport and restores focus on Escape.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.bot_ui.delete = Some(s.sidebar_bots[0].clone());
            cx.notify();
        });
    });
    cx.run_until_parked();
    let del_bounds = cx
        .debug_bounds("bot-delete-dialog")
        .expect("bot-delete-dialog must render");
    assert!(
        del_bounds.left() >= px(0.) && del_bounds.right() <= px(360.),
        "bot-delete-dialog must clamp within narrow 360px viewport: {del_bounds:?}"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("bot-delete-dialog").is_none());
    cx.update(|window, cx| {
        assert!(
            view.read(cx).focus.is_focused(window),
            "closing bot-delete-dialog must restore focus to shell"
        );
    });

    // 2. Group delete dialog clamps to narrow viewport and restores focus on Escape.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.bot_ui.delete_group = Some((HostId::Local, grp.clone()));
            cx.notify();
        });
    });
    cx.run_until_parked();
    let gdel_bounds = cx
        .debug_bounds("bot-group-delete-dialog")
        .expect("bot-group-delete-dialog must render");
    assert!(
        gdel_bounds.left() >= px(0.) && gdel_bounds.right() <= px(360.),
        "bot-group-delete-dialog must clamp within narrow 360px viewport: {gdel_bounds:?}"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("bot-group-delete-dialog").is_none());
    cx.update(|window, cx| {
        assert!(
            view.read(cx).focus.is_focused(window),
            "closing bot-group-delete-dialog must restore focus to shell"
        );
    });

    // 3. Bots sidebar search closes on Escape and restores shell focus (rather than stranding focus).
    cx.simulate_resize(size(px(1200.), px(800.)));
    cx.run_until_parked();
    click(cx, "bots-section-search");
    cx.simulate_input("krill");
    cx.run_until_parked();
    assert!(view.read_with(cx, |s, _| s.bot_ui.search.is_some()));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.update(|window, cx| {
        let s = view.read(cx);
        assert!(
            s.bot_ui.search.is_none(),
            "Escape inside Bots search must close the search input"
        );
        assert!(
            s.bot_ui.query.is_empty(),
            "Escape inside Bots search must clear the search query"
        );
        assert!(
            s.focus.is_focused(window),
            "closing Bots search via Escape must restore focus to shell"
        );
    });
}

#[gpui::test]
fn group_chat_clear_thread_rotation_migrates_state_and_split_click_focuses_pane(
    cx: &mut TestAppContext,
) {
    use crate::shell::bot_group_chat::{GroupRoomKey, RoomState};
    use crate::shell::voice::{VoiceComposerTarget, VoicePhase};
    use gpui::Focusable as _;
    use krill_app_core::hosts::HostId;
    use krill_proto::bots::{
        BotGroupChat, BotGroupReplyAudience, BotGroupRoomView, BotGroupSummary, BotRpcRequest,
        BotRpcResponse,
    };

    let (view, cx) = open(cx, state_path("bot-group-clear-rotation-and-split-focus"));
    let grp = BotGroupChat {
        id: "grp-rot".into(),
        name: "Rotate Crew".into(),
        bot_ids: vec![BotId::new("alice").unwrap()],
        description: String::new(),
        created_at_ms: 1,
        updated_at_ms: 1,
    };
    let old_view = BotGroupRoomView {
        group: grp.clone(),
        reply_audience: BotGroupReplyAudience::All,
        threads: Vec::new(),
        active_thread_id: Some("thr-1".into()),
        messages: Vec::new(),
        has_earlier: false,
        active_turns: Vec::new(),
    };
    let new_view = BotGroupRoomView {
        group: grp.clone(),
        reply_audience: BotGroupReplyAudience::All,
        threads: Vec::new(),
        active_thread_id: Some("thr-2".into()),
        messages: Vec::new(),
        has_earlier: false,
        active_turns: Vec::new(),
    };
    let nv_for_rpc = new_view.clone();
    let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| match req {
        BotRpcRequest::ClearGroupThread { .. } | BotRpcRequest::ReadGroupRoom { .. } => {
            Ok(BotRpcResponse::GroupRoom(nv_for_rpc.clone()))
        }
        _ => Ok(BotRpcResponse::Ok),
    });

    let old_key = GroupRoomKey {
        host: HostId::Local,
        group_id: grp.id.clone(),
        thread_id: Some("thr-1".into()),
    };
    let new_key = GroupRoomKey {
        host: HostId::Local,
        group_id: grp.id.clone(),
        thread_id: Some("thr-2".into()),
    };

    cx.update(|window, cx| {
        window.activate_window();
        view.update(cx, |s, cx| {
            s.bot_rpc_override = Some(rpc.clone());
            s.apply_sidebar_state(
                0,
                vec![bot("alice", "Alice", "", vec![chat("alice", 61, "")])],
                vec![BotGroupSummary {
                    group: grp.clone(),
                    reply_audience: BotGroupReplyAudience::All,
                    threads: Vec::new(),
                    latest_message: None,
                    active_turns: Vec::new(),
                }],
                cx,
            );
            s.bot_ui.group_chat.rooms.insert(
                old_key.clone(),
                RoomState {
                    room: Some(old_view),
                    last_poll_ms: 1,
                    ..RoomState::default()
                },
            );
            s.open_bot_group(&grp.id, Some("thr-1"), Some(window), cx);
        });
    });
    cx.run_until_parked();

    // Part A: Submit `/clear` while composer is focused, then simulate user typing a new draft
    // before the async `/clear` RPC resolves to rotated thread `thr-2`.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let input = s.bot_ui.group_chat.rooms[&old_key]
                .composer
                .as_ref()
                .unwrap()
                .0
                .clone();
            input.update(cx, |st, cx| {
                st.focus(window, cx);
                st.set_value("/clear", window, cx);
            });
            s.bot_ui.group_chat.rooms.get_mut(&old_key).unwrap().draft = "/clear".into();
            s.voice.phase = VoicePhase::Transcribing {
                session_id: 42,
                target: VoiceComposerTarget::Group(old_key.clone()),
            };

            s.send_group_composer_message(old_key.clone(), window, cx);

            // Simulate user starting a new message while `/clear` RPC is in flight.
            s.bot_ui.group_chat.rooms.get_mut(&old_key).unwrap().draft = "next question".into();
            input.update(cx, |st, cx| st.set_value("next question", window, cx));
        });
    });
    cx.run_until_parked();

    cx.update(|window, cx| {
        let s = view.read(cx);
        let group_pane = s.layout.focused().unwrap();
        assert_eq!(
            s.layout
                .group_pane(group_pane)
                .and_then(|g| g.thread_id.as_deref()),
            Some("thr-2"),
            "pane must rebind to rotated active_thread_id thr-2"
        );
        assert!(
            !s.bot_ui.group_chat.rooms.contains_key(&old_key),
            "stale pre-rotation room entry must be cleaned up once no pane references it"
        );
        let migrated = s
            .bot_ui
            .group_chat
            .rooms
            .get(&new_key)
            .expect("new_key room state must be populated immediately on rotation");
        assert!(migrated.room.is_some());
        assert_eq!(migrated.draft, "next question");
        let new_composer = migrated
            .composer
            .as_ref()
            .expect("rotated room must have rendered composer");
        assert_eq!(
            new_composer.0.read(cx).value().as_ref(),
            "next question",
            "in-flight user draft must survive thread rotation into the new composer"
        );
        assert!(
            new_composer.0.read(cx).focus_handle(cx).is_focused(window),
            "composer keyboard focus must survive /clear thread rotation"
        );
        assert!(
            matches!(
                &s.voice.phase,
                VoicePhase::Transcribing {
                    target: VoiceComposerTarget::Group(k),
                    ..
                } if k == &new_key
            ),
            "active voice dictation target must rebind to the rotated group thread key"
        );
    });

    // Part B: Unfocused split group-chat pane focuses on mouse click.
    let (group_pane, sibling_pane) = cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let group_pane = s.layout.focused().unwrap();
            s.layout.split(krill_app_core::layout::Axis::Horizontal);
            let sibling_pane = s.layout.focused().unwrap();
            s.layout.focus(sibling_pane);
            cx.notify();
            (group_pane, sibling_pane)
        })
    });
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |s, _| s.layout.focused()),
        Some(sibling_pane)
    );

    let group_bounds = cx
        .debug_bounds("bot-group-page")
        .expect("split group chat page must render");
    cx.simulate_click(group_bounds.center(), Modifiers::default());
    cx.run_until_parked();

    view.read_with(cx, |s, _| {
        assert_eq!(
            s.layout.focused(),
            Some(group_pane),
            "clicking inside an unfocused split group-chat pane must focus that pane"
        );
        assert!(
            s.focused_bot_group().is_some(),
            "focused_bot_group must resolve after clicking split group-chat pane"
        );
    });
}

/// CHAT-1: Opening an exited (`live: false`) Home Chat must route through `StartBotSession`
/// (never cold-resuming a bare login shell), and must refuse starting a paused bot.
#[gpui::test]
fn chat1_opening_exited_home_chat_routes_through_start_bot_session_and_respects_paused(
    cx: &mut TestAppContext,
) {
    use krill_app_core::hosts::HostId;
    use krill_proto::bots::{BotRpcRequest, BotRpcResponse, BotSessionKind};
    use std::sync::Mutex;

    let (view, cx) = open(cx, state_path("chat1-exited-home-open"));
    let rpc_calls: Arc<Mutex<Vec<BotRpcRequest>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_ref = Arc::clone(&rpc_calls);
    let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| {
        calls_ref.lock().unwrap().push(req.clone());
        let inner = match req {
            BotRpcRequest::WithCapabilities { request, .. } => request.as_ref(),
            other => other,
        };
        match inner {
            BotRpcRequest::StartBotSession { bot_id, .. } => Ok(BotRpcResponse::SessionStarted {
                bot_id: bot_id.clone(),
                session_id: SessionId(701),
                pid: 9901,
            }),
            _ => Ok(BotRpcResponse::Ok),
        }
    });

    let mut exited_home = chat("alice", 700, "Home");
    exited_home.live = false;
    exited_home.pid = 0;
    exited_home.kind = BotSessionKind::Home;

    let mut paused_bot = bot("bob", "Bob", "", {
        let mut s = chat("bob", 710, "Home");
        s.live = false;
        s.pid = 0;
        vec![s]
    });
    paused_bot.paused = true;

    let alice_row = bot("alice", "Alice", "", vec![exited_home.clone()]);
    // Dormant Home Chat must preserve Home UI classification (title + non-deletable Home flag)
    // while `live_bot_home_session` remains `None` so opening routes via `StartBotSession`.
    assert_eq!(
        crate::shell::bot_panel::chat_title(&alice_row, &exited_home),
        krill_app_core::i18n::catalog::bot_home::CHAT_HOME_TITLE.get(),
        "dormant Home Chat must retain Home Chat title"
    );
    assert!(
        krill_bots_ui::bots::rpc::is_home_chat_session(&exited_home),
        "dormant Home Chat must stay classified as Home so Delete chat stays hidden"
    );
    assert!(
        crate::shell::bot_section::live_bot_home_session(&alice_row).is_none(),
        "live_bot_home_session must remain None for dormant Home Chat"
    );

    view.update(cx, |s, cx| {
        s.bot_rpc_override = Some(rpc);
        s.apply_sidebar_state(0, vec![alice_row, paused_bot], Vec::new(), cx);
        let pane = s.layout.focused().unwrap();
        s.layout.set_session(pane, SessionId(700));
        assert!(
            s.is_bot_home_tab(0),
            "tab showing a dormant/exited Home Chat must retain Bot Home tab identity"
        );
        assert_eq!(
            s.tab_display_label(0, cx),
            krill_ui::i18n::catalog::bots::BP_HOME.get(),
            "tab showing a dormant/exited Home Chat must keep localized BP_HOME label"
        );
        // Opening exited Home Chat of an active bot routes through StartBotSession.
        s.open_bot_session_on(
            &HostId::Local,
            &BotId::new("alice").unwrap(),
            SessionId(700),
            cx,
        );
        // Opening exited Home Chat of a paused bot must NOT call StartBotSession.
        s.open_bot_home_on(&HostId::Local, BotId::new("bob").unwrap(), None, cx);
    });
    cx.run_until_parked();

    let calls = rpc_calls.lock().unwrap();
    let started: Vec<_> = calls
        .iter()
        .filter_map(|r| {
            match match r {
                BotRpcRequest::WithCapabilities { request, .. } => request.as_ref(),
                other => other,
            } {
                BotRpcRequest::StartBotSession { bot_id, .. } => Some(bot_id.as_str().to_owned()),
                _ => None,
            }
        })
        .collect();
    assert_eq!(
        started,
        vec!["alice".to_owned()],
        "exited active Home Chat must route via StartBotSession while paused bot must not start"
    );
}

/// CHAT-10: Left sidebar `stop_bot_chat_on` delegates to `delete_bot_chat_on`, closes open panes
/// for that session, marks it in `deleted_chats`, sends `StopBotSession`, and hides it immediately.
#[gpui::test]
fn chat10_sidebar_stop_bot_chat_unifies_delete_closes_panes_and_filters_row(
    cx: &mut TestAppContext,
) {
    use krill_app_core::hosts::HostId;
    use krill_proto::bots::{BotRpcRequest, BotRpcResponse, BotSessionKind};
    use std::sync::Mutex;

    let (view, cx) = open(cx, state_path("chat10-sidebar-delete-unified"));
    let stopped: Arc<Mutex<Vec<SessionId>>> = Arc::new(Mutex::new(Vec::new()));
    let stopped_ref = Arc::clone(&stopped);
    let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| {
        if let BotRpcRequest::StopBotSession { session_id, .. } = req {
            stopped_ref.lock().unwrap().push(*session_id);
        }
        Ok(BotRpcResponse::Ok)
    });

    let home = chat("alice", 801, "Home");
    let mut secondary = chat("alice", 802, "Secondary");
    secondary.kind = BotSessionKind::Chat;

    let secondary_pane = view.update(cx, |s, cx| {
        s.bot_rpc_override = Some(rpc);
        s.apply_sidebar_state(
            0,
            vec![bot("alice", "Alice", "", vec![home, secondary])],
            Vec::new(),
            cx,
        );
        s.layout.new_tab();
        let pane = s.layout.focused().unwrap();
        s.layout.set_session(pane, SessionId(802));
        s.stop_bot_chat_on(
            &HostId::Local,
            BotId::new("alice").unwrap(),
            SessionId(802),
            cx,
        );
        pane
    });
    cx.run_until_parked();

    view.read_with(cx, |s, _| {
        assert!(
            !s.layout.pane_exists(secondary_pane),
            "open pane for deleted bot chat must be closed"
        );
        assert!(
            s.bot_ui
                .panel
                .deleted_chats
                .contains(&(HostId::Local, SessionId(802))),
            "deleted session must be recorded in deleted_chats so sidebar filters it immediately"
        );
    });
    assert_eq!(*stopped.lock().unwrap(), vec![SessionId(802)]);
}

/// BOTS-2: `prepare_sidebar_for_bot`, `insert_optimistic_bot`, and `open_bot_home_with_options_on`
/// expand collapsed bots section, update active bot filter, mark panel stale, insert optimistic
/// `BotConfig`, and stage `as_draft` prompts as editable composer drafts instead of auto-executing.
#[gpui::test]
fn bots2_open_bot_home_optimistic_insert_expands_sidebar_and_stages_draft(cx: &mut TestAppContext) {
    use krill_app_core::hosts::HostId;
    use krill_proto::bots::{BotConfig, BotRpcRequest, BotRpcResponse};
    use std::sync::Mutex;

    let (view, cx) = open(cx, state_path("bots2-open-bot-home-handoff"));
    let started_kickoffs: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let kickoffs_ref = Arc::clone(&started_kickoffs);
    let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| {
        match match req {
            BotRpcRequest::WithCapabilities { request, .. } => request.as_ref(),
            other => other,
        } {
            BotRpcRequest::StartBotSession { bot_id, prompt, .. } => {
                kickoffs_ref.lock().unwrap().push(prompt.clone());
                Ok(BotRpcResponse::SessionStarted {
                    bot_id: bot_id.clone(),
                    session_id: SessionId(820),
                    pid: 4420,
                })
            }
            _ => Ok(BotRpcResponse::Ok),
        }
    });

    let cfg = BotConfig::new(
        BotId::new("imported-fresh").unwrap(),
        "Imported Fresh",
        "claude",
        1_700_000_000_500,
    )
    .unwrap();

    view.update(cx, |s, cx| {
        s.bot_rpc_override = Some(rpc);
        s.sidebar_scope = super::super::SidebarScope::Projects;
        s.bot_ui.collapsed = true;
        let mut bv = s.bot_view(cx);
        bv.toggle_bot(HostId::Local.as_key(), "other");
        s.set_bot_view(bv, cx);
        s.bot_ui.panel.stale = false;

        s.prepare_sidebar_for_bot(&HostId::Local, &cfg.id, cx);
        assert_eq!(
            s.sidebar_scope,
            super::super::SidebarScope::All,
            "prepare_sidebar_for_bot must reveal the Bots section when Projects scope is active"
        );
        assert!(
            s.bot_ui.panel.stale,
            "prepare_sidebar_for_bot must mark bot panel stale before async refresh"
        );
        s.insert_optimistic_bot(&HostId::Local, &cfg);
        s.open_bot_home_with_options_on(
            &HostId::Local,
            cfg.id.clone(),
            Some("Review imported memory".into()),
            true,
            cx,
        );
    });
    cx.run_until_parked();

    view.read_with(cx, |s, cx| {
        assert!(
            !s.bot_ui.collapsed,
            "Bots section must expand automatically"
        );
        assert!(
            s.bot_view(cx)
                .is_bot_selected(HostId::Local.as_key(), cfg.id.as_str()),
            "active bot filter must include the new/imported bot"
        );
        assert!(
            s.sidebar_bots.iter().any(|b| b.id == cfg.id),
            "optimistic BotConfig must be inserted into sidebar_bots"
        );
    });
    assert_eq!(
        *started_kickoffs.lock().unwrap(),
        vec![None],
        "as_draft: true must start session without auto-executing kickoff"
    );
}

/// CHAT-15: Bot Home tab label uses localized `BP_HOME` and disables Pin in the tab context menu.
#[gpui::test]
fn chat15_bot_home_tab_localizes_label_and_disables_pin_in_context_menu(cx: &mut TestAppContext) {
    use krill_ui::i18n::{self, Language};

    let (view, cx) = open(cx, state_path("chat15-bot-home-tab-pin"));
    let prev = i18n::language();
    cx.update(|_, cx| i18n::set_language(Language::Ko, cx));

    let home_sid = SessionId(830);
    let _home_pane = cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.apply_sidebar_state(
                0,
                vec![bot("alice", "Alice", "", vec![chat("alice", 830, "Home")])],
                Vec::new(),
                cx,
            );
            let pane = s.layout.focused().unwrap();
            s.layout.set_session(pane, home_sid);
            s.open_tab_context_menu(0, gpui::point(px(40.), px(20.)), cx);
            pane
        })
    });
    cx.run_until_parked();

    view.read_with(cx, |s, cx| {
        let display_label = s.tab_display_label(0, cx);
        assert_eq!(
            display_label,
            krill_ui::i18n::catalog::bots::BP_HOME.get(),
            "Korean locale Bot Home tab must use localized BP_HOME label"
        );
        assert_eq!(display_label, "홈");
        assert!(
            s.is_bot_home_tab(0),
            "tab 0 bound to live Home Chat must be recognized as bot home"
        );
    });
    // Clicking disabled `tab-menu-pin` in the Bot Home tab context menu must NOT pin the tab.
    let pin_item = cx
        .debug_bounds("tab-menu-pin")
        .expect("tab-menu-pin must render in tab context menu");
    cx.simulate_click(pin_item.center(), Modifiers::default());
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert!(
            !s.layout.is_tab_pinned(0),
            "Bot Home tab must not become pinned when clicking disabled tab-menu-pin"
        );
    });

    cx.update(|_, cx| i18n::set_language(prev, cx));
}

/// CHAT-12: Group chat `/clear` on a named thread migrates `RoomState` to the new thread key with
/// composer focus queued, and sending before the first `ReadGroupRoom` poll buffers and renders
/// optimistically until reconciled by the subsequent poll.
#[gpui::test]
fn chat12_group_chat_clear_migrates_room_and_pre_poll_send_shows_optimistic_message(
    cx: &mut TestAppContext,
) {
    use crate::shell::bot_group_chat::{GroupRoomKey, RoomState};
    use krill_app_core::hosts::HostId;
    use krill_proto::bots::{
        BotGroupChat, BotGroupMessage, BotGroupReplyAudience, BotGroupRoomView, BotGroupSummary,
        BotRpcRequest, BotRpcResponse,
    };

    let (view, cx) = open(cx, state_path("chat12-group-clear-and-prepoll-send"));
    let grp = BotGroupChat {
        id: "grp-chat12".into(),
        name: "Chat12 Crew".into(),
        bot_ids: vec![BotId::new("alice").unwrap()],
        description: String::new(),
        created_at_ms: 1,
        updated_at_ms: 1,
    };
    let cleared_room = BotGroupRoomView {
        group: grp.clone(),
        reply_audience: BotGroupReplyAudience::All,
        threads: Vec::new(),
        active_thread_id: Some("thr-new".into()),
        messages: Vec::new(),
        has_earlier: false,
        active_turns: Vec::new(),
    };
    let sent_msg = BotGroupMessage {
        message_id: "msg-prepoll-1".into(),
        group_id: grp.id.clone(),
        thread_id: "thr-new".into(),
        sender_id: "owner".into(),
        sender_name: "You".into(),
        body: "Hello before poll".into(),
        created_at_ms: 100,
        mentions: Vec::new(),
        in_progress: false,
    };

    let cleared_for_rpc = cleared_room.clone();
    let msg_for_rpc = sent_msg.clone();
    let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| match req {
        BotRpcRequest::ClearGroupThread { .. } => {
            Ok(BotRpcResponse::GroupRoom(cleared_for_rpc.clone()))
        }
        BotRpcRequest::SendGroupMessage { .. }
        | BotRpcRequest::SendGroupMessageWithAudience { .. } => {
            Ok(BotRpcResponse::GroupMessagePosted {
                message: msg_for_rpc.clone(),
                dispatched_bots: Vec::new(),
            })
        }
        BotRpcRequest::ReadGroupRoom { .. } => Ok(BotRpcResponse::GroupRoom(BotGroupRoomView {
            messages: vec![msg_for_rpc.clone()],
            ..cleared_for_rpc.clone()
        })),
        _ => Ok(BotRpcResponse::Ok),
    });

    let old_key = GroupRoomKey {
        host: HostId::Local,
        group_id: grp.id.clone(),
        thread_id: Some("thr-old".into()),
    };
    let new_key = GroupRoomKey {
        host: HostId::Local,
        group_id: grp.id.clone(),
        thread_id: Some("thr-new".into()),
    };

    cx.update(|window, cx| {
        window.activate_window();
        view.update(cx, |s, cx| {
            s.bot_rpc_override = Some(rpc.clone());
            s.apply_sidebar_state(
                0,
                vec![bot("alice", "Alice", "", vec![chat("alice", 840, "")])],
                vec![BotGroupSummary {
                    group: grp.clone(),
                    reply_audience: BotGroupReplyAudience::All,
                    threads: Vec::new(),
                    latest_message: None,
                    active_turns: Vec::new(),
                }],
                cx,
            );
            s.bot_ui.group_chat.rooms.insert(
                old_key.clone(),
                RoomState {
                    room: Some(BotGroupRoomView {
                        active_thread_id: Some("thr-old".into()),
                        ..cleared_room.clone()
                    }),
                    last_poll_ms: 1,
                    ..RoomState::default()
                },
            );
            s.open_bot_group(&grp.id, Some("thr-old"), Some(window), cx);
        });
    });
    cx.run_until_parked();

    // 1. Send `/clear`: room migrates from `old_key` to `new_key` with no orphaned `old_key`.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let input = s.bot_ui.group_chat.rooms[&old_key]
                .composer
                .as_ref()
                .unwrap()
                .0
                .clone();
            input.update(cx, |st, cx| st.set_value("/clear", window, cx));
            s.send_group_composer_message(old_key.clone(), window, cx);
        });
    });
    cx.run_until_parked();

    view.read_with(cx, |s, _| {
        assert!(
            !s.bot_ui.group_chat.rooms.contains_key(&old_key),
            "old thread key must be migrated out on /clear"
        );
        assert!(
            s.bot_ui.group_chat.rooms.contains_key(&new_key),
            "new thread key must hold migrated RoomState"
        );
    });

    // 2. Simulate pre-poll room (`room: None`) and send a message: must buffer in
    //    `pending_optimistic_messages` so it is never silently dropped.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let state = s.bot_ui.group_chat.rooms.get_mut(&new_key).unwrap();
            state.room = None;
            let input = state.composer.as_ref().unwrap().0.clone();
            input.update(cx, |st, cx| st.set_value("Hello before poll", window, cx));
            s.send_group_composer_message(new_key.clone(), window, cx);
        });
    });
    cx.run_until_parked();

    view.read_with(cx, |s, _| {
        let state = &s.bot_ui.group_chat.rooms[&new_key];
        let visible_in_room = state
            .room
            .as_ref()
            .is_some_and(|r| r.messages.iter().any(|m| m.message_id == "msg-prepoll-1"));
        let buffered = state
            .pending_optimistic_messages
            .iter()
            .any(|m| m.message_id == "msg-prepoll-1");
        assert!(
            visible_in_room || buffered,
            "pre-poll sent message must be preserved optimistically or merged into room"
        );
    });
}

/// CHAT-13: Clicking the group chat Send button commits Korean IME marked text (`unmark_text`)
/// before reading `TextareaState::value()` so the trailing Hangul syllable is never dropped.
#[gpui::test]
fn chat13_group_chat_send_click_commits_korean_ime_marked_text(cx: &mut TestAppContext) {
    use crate::shell::bot_group_chat::{GroupRoomKey, RoomState};
    use gpui::EntityInputHandler as _;
    use krill_app_core::hosts::HostId;
    use krill_proto::bots::{
        BotGroupChat, BotGroupMessage, BotGroupReplyAudience, BotGroupRoomView, BotGroupSummary,
        BotRpcRequest, BotRpcResponse,
    };
    use std::sync::Mutex;

    let (view, cx) = open(cx, state_path("chat13-group-ime-send"));
    let grp = BotGroupChat {
        id: "grp-ime".into(),
        name: "IME Crew".into(),
        bot_ids: vec![BotId::new("alice").unwrap()],
        description: String::new(),
        created_at_ms: 1,
        updated_at_ms: 1,
    };
    let room_view = BotGroupRoomView {
        group: grp.clone(),
        reply_audience: BotGroupReplyAudience::All,
        threads: Vec::new(),
        active_thread_id: None,
        messages: Vec::new(),
        has_earlier: false,
        active_turns: Vec::new(),
    };
    let sent_bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let bodies_ref = Arc::clone(&sent_bodies);
    let rv_for_rpc = room_view.clone();
    let gid_for_rpc = grp.id.clone();
    let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| match req {
        BotRpcRequest::SendGroupMessage { text, .. }
        | BotRpcRequest::SendGroupMessageWithAudience { text, .. } => {
            bodies_ref.lock().unwrap().push(text.clone());
            Ok(BotRpcResponse::GroupMessagePosted {
                message: BotGroupMessage {
                    message_id: "m-ime-1".into(),
                    group_id: gid_for_rpc.clone(),
                    thread_id: "default".into(),
                    sender_id: "owner".into(),
                    sender_name: "You".into(),
                    body: text.clone(),
                    created_at_ms: 10,
                    mentions: Vec::new(),
                    in_progress: false,
                },
                dispatched_bots: Vec::new(),
            })
        }
        BotRpcRequest::ReadGroupRoom { .. } => Ok(BotRpcResponse::GroupRoom(rv_for_rpc.clone())),
        _ => Ok(BotRpcResponse::Ok),
    });

    let room_key = GroupRoomKey {
        host: HostId::Local,
        group_id: grp.id.clone(),
        thread_id: None,
    };

    cx.update(|window, cx| {
        window.activate_window();
        view.update(cx, |s, cx| {
            s.bot_rpc_override = Some(rpc);
            s.apply_sidebar_state(
                0,
                vec![bot("alice", "Alice", "", vec![chat("alice", 850, "")])],
                vec![BotGroupSummary {
                    group: grp.clone(),
                    reply_audience: BotGroupReplyAudience::All,
                    threads: Vec::new(),
                    latest_message: None,
                    active_turns: Vec::new(),
                }],
                cx,
            );
            s.bot_ui.group_chat.rooms.insert(
                room_key.clone(),
                RoomState {
                    room: Some(room_view),
                    last_poll_ms: 1,
                    ..RoomState::default()
                },
            );
            s.open_bot_group(&grp.id, None, Some(window), cx);
        });
    });
    cx.run_until_parked();

    // Compose "안" + marked "녕" (active Korean IME composition), then click Send.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let input = s.bot_ui.group_chat.rooms[&room_key]
                .composer
                .as_ref()
                .unwrap()
                .0
                .clone();
            input.update(cx, |st, cx| {
                st.focus(window, cx);
                st.replace_text_in_range(None, "안", window, cx);
                st.replace_and_mark_text_in_range(None, "녕", None, window, cx);
            });
            s.send_group_composer_message_from_click(room_key.clone(), window, cx);
        });
    });
    cx.run_until_parked();

    assert_eq!(
        *sent_bodies.lock().unwrap(),
        vec!["안녕".to_owned()],
        "Send button click must unmark and include trailing Korean IME syllable"
    );
}

/// CHAT-14 & CHAT-18: Rendering two split panes of bot group chat must succeed cleanly with
/// pane-scoped GPUI element IDs (no duplicate element ID collisions) while keeping empty-state
/// rendering intact in both light and dark themes.
#[gpui::test]
fn chat14_and_chat18_split_pane_group_chat_renders_without_id_collisions(cx: &mut TestAppContext) {
    use crate::shell::bot_group_chat::{GroupRoomKey, RoomState};
    use krill_app_core::hosts::HostId;
    use krill_app_core::layout::{Axis, GroupPaneTarget};
    use krill_proto::bots::{
        BotGroupChat, BotGroupReplyAudience, BotGroupRoomView, BotGroupSummary, BotRpcResponse,
    };

    let (view, cx) = open(cx, state_path("chat14-split-group-chat"));
    let grp = BotGroupChat {
        id: "grp-split".into(),
        name: "Split Crew".into(),
        bot_ids: vec![BotId::new("alice").unwrap(), BotId::new("bob").unwrap()],
        description: String::new(),
        created_at_ms: 1,
        updated_at_ms: 1,
    };
    let room_view = BotGroupRoomView {
        group: grp.clone(),
        reply_audience: BotGroupReplyAudience::All,
        threads: Vec::new(),
        active_thread_id: None,
        messages: Vec::new(),
        has_earlier: false,
        active_turns: Vec::new(),
    };
    let rv_clone = room_view.clone();
    let rpc: krill_bots_ui::bots::BotRpcCall =
        Arc::new(move |_| Ok(BotRpcResponse::GroupRoom(rv_clone.clone())));
    let room_key = GroupRoomKey {
        host: HostId::Local,
        group_id: grp.id.clone(),
        thread_id: None,
    };

    cx.update(|window, cx| {
        window.activate_window();
        view.update(cx, |s, cx| {
            s.bot_rpc_override = Some(rpc);
            s.apply_sidebar_state(
                0,
                vec![
                    bot("alice", "Alice", "", vec![chat("alice", 860, "")]),
                    bot("bob", "Bob", "", vec![chat("bob", 861, "")]),
                ],
                vec![BotGroupSummary {
                    group: grp.clone(),
                    reply_audience: BotGroupReplyAudience::All,
                    threads: Vec::new(),
                    latest_message: None,
                    active_turns: Vec::new(),
                }],
                cx,
            );
            s.bot_ui.group_chat.rooms.insert(
                room_key.clone(),
                RoomState {
                    room: Some(room_view),
                    last_poll_ms: 1,
                    ..RoomState::default()
                },
            );
            let target = GroupPaneTarget {
                group_id: grp.id.clone(),
                thread_id: None,
            };
            let p1 = s.layout.focused().unwrap();
            s.layout.set_group_pane(p1, Some(target.clone()));
            s.layout.split(Axis::Horizontal);
            let p2 = s.layout.focused().unwrap();
            s.layout.set_group_pane(p2, Some(target));
            cx.notify();
        });
    });
    cx.run_until_parked();

    assert!(cx.debug_bounds("bot-group-empty-state").is_some());
    assert!(cx.debug_bounds("group-composer-card").is_some());
    assert!(cx.debug_bounds("group-composer-send").is_some());
}

#[gpui::test]
fn bot_chat_titles_menu_inline_rename_and_regenerate_flow(cx: &mut TestAppContext) {
    use krill_app_core::hosts::HostId;
    use krill_proto::bots::{BotRpcRequest, BotRpcResponse, BotSessionKind, BotSessionSummary};

    let (view, cx) = open(cx, state_path("bot-chat-title-gen-ui"));
    let bot_id = BotId::new("krill").unwrap();
    let home_sid = SessionId(910);
    let side_sid = SessionId(911);

    let sent_reqs: Arc<std::sync::Mutex<Vec<BotRpcRequest>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let sent_clone = Arc::clone(&sent_reqs);
    let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req: &BotRpcRequest| {
        sent_clone.lock().unwrap().push(req.clone());
        match req {
            BotRpcRequest::RenameBotChat { title, .. } => {
                Ok(BotRpcResponse::Text(title.trim().to_owned()))
            }
            BotRpcRequest::RegenerateBotChatTitle { .. } => {
                Ok(BotRpcResponse::Text("자동 생성 제목".to_owned()))
            }
            _ => Ok(BotRpcResponse::Ok),
        }
    });

    let sessions = vec![
        BotSessionSummary {
            session_id: home_sid,
            bot_id: bot_id.clone(),
            link_id: None,
            pid: 1,
            live: true,
            working: false,
            label: "Krill".to_owned(),
            created_at_ms: 100,
            kind: BotSessionKind::Home,
            last_error: None,
            last_message: None,
            last_activity_at_ms: 0,
            engine_mode: krill_proto::bots::BotEngineMode::Pty,
            lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
            active_agent_id: None,
            staged_agent_id: None,
        },
        BotSessionSummary {
            session_id: side_sid,
            bot_id: bot_id.clone(),
            link_id: None,
            pid: 2,
            live: true,
            working: false,
            label: "배포 파이프라인 점검".to_owned(),
            created_at_ms: 200,
            kind: BotSessionKind::Chat,
            last_error: None,
            last_message: None,
            last_activity_at_ms: 0,
            engine_mode: krill_proto::bots::BotEngineMode::Pty,
            lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
            active_agent_id: None,
            staged_agent_id: None,
        },
    ];

    cx.update(|window, cx| {
        window.activate_window();
        view.update(cx, |s, cx| {
            s.bot_rpc_override = Some(rpc);
            s.apply_sidebar_state(0, vec![bot("krill", "Krill", "", sessions)], Vec::new(), cx);
            // Open Home Chat in tab 0 and secondary Chat in tab 1.
            let p0 = s.layout.focused().unwrap();
            s.layout.set_session(p0, home_sid);
            s.layout.new_tab();
            let p1 = s.layout.focused().unwrap();
            s.layout.set_session(p1, side_sid);
            s.bot_ui.panel.tab = crate::shell::bot_panel::BotPanelTab::Chats;
            s.panel_collapsed = false;
            cx.notify();
        });
    });
    cx.run_until_parked();

    // 1. Sidebar, right panel, and tab bar show generated title for non-home chat while Home stays Home.
    view.read_with(cx, |s, cx| {
        let bot_ref = s
            .sidebar_bots
            .iter()
            .find(|b| b.id == bot_id)
            .expect("krill bot");
        let facts = s.bot_facts(bot_ref, Some(side_sid), cx);
        let home_fact = facts.chats.iter().find(|c| c.session == home_sid).unwrap();
        let side_fact = facts.chats.iter().find(|c| c.session == side_sid).unwrap();
        assert!(home_fact.home);
        assert!(!side_fact.home);
        assert_eq!(side_fact.title.as_ref(), "배포 파이프라인 점검");
        assert_eq!(
            crate::shell::bot_panel::chat_title(bot_ref, &bot_ref.sessions[1]).as_ref(),
            "배포 파이프라인 점검"
        );
        assert_eq!(
            s.tab_display_label(0, cx),
            krill_app_core::i18n::catalog::bots::BP_HOME.get()
        );
        assert_eq!(s.tab_display_label(1, cx), "배포 파이프라인 점검");
    });

    // 2. Non-home bot chat menu contains Rename + Regenerate (and Home Chat menu does NOT;
    //    external/non-Chat sessions expose Rename without Regenerate). All three expose Restart.
    let home_actions = super::chats::bot_chat_menu_actions(true, false);
    assert!(home_actions.contains(&super::chats::BotChatMenuAction::Restart));
    assert!(!home_actions.contains(&super::chats::BotChatMenuAction::Rename));
    assert!(!home_actions.contains(&super::chats::BotChatMenuAction::RegenerateTitle));
    let side_actions = super::chats::bot_chat_menu_actions(false, true);
    assert!(side_actions.contains(&super::chats::BotChatMenuAction::Restart));
    assert!(side_actions.contains(&super::chats::BotChatMenuAction::Rename));
    assert!(side_actions.contains(&super::chats::BotChatMenuAction::RegenerateTitle));
    let external_actions = super::chats::bot_chat_menu_actions(false, false);
    assert!(external_actions.contains(&super::chats::BotChatMenuAction::Restart));
    assert!(external_actions.contains(&super::chats::BotChatMenuAction::Rename));
    assert!(!external_actions.contains(&super::chats::BotChatMenuAction::RegenerateTitle));

    // 3. Inline rename flow (right panel archive): renders input, commits via RenameBotChat, updates label & tab!
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.begin_rename_bot_chat(
                &HostId::Local,
                bot_id.clone(),
                side_sid,
                "배포 파이프라인 점검",
                true,
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("bot-panel-chat-rename-911").is_some(),
        "right panel inline chat rename input must render"
    );
    // Clicking inside the inline rename input must not cancel or bubble.
    click(cx, "bot-panel-chat-rename-911");
    view.read_with(cx, |s, _| assert!(s.bot_ui.renaming_chat.is_some()));

    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let input = s.bot_ui.renaming_chat.as_ref().unwrap().3.clone();
            input.update(cx, |st, cx| {
                st.set_value("릴리스 체크리스트".to_owned(), window, cx);
            });
            s.commit_rename_bot_chat(cx);
        });
    });
    cx.run_until_parked();

    view.read_with(cx, |s, cx| {
        assert!(s.bot_ui.renaming_chat.is_none());
        assert_eq!(s.tab_display_label(1, cx), "릴리스 체크리스트");
    });
    assert!(
        sent_reqs.lock().unwrap().iter().any(|r| matches!(
            r,
            BotRpcRequest::RenameBotChat {
                bot_id: bid,
                session_id,
                title,
            } if *bid == bot_id && *session_id == side_sid && title == "릴리스 체크리스트"
        )),
        "RenameBotChat RPC must be dispatched with committed title"
    );

    // 4. Right panel inline rename renders & Escape cancels cleanly.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.begin_rename_bot_chat(
                &HostId::Local,
                bot_id.clone(),
                side_sid,
                "릴리스 체크리스트",
                true,
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("bot-panel-chat-rename-911").is_some(),
        "right panel inline chat rename input must render"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    view.read_with(cx, |s, _| assert!(s.bot_ui.renaming_chat.is_none()));

    // 5. Regenerate title dispatches RegenerateBotChatTitle and updates displayed title!
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.regenerate_bot_chat_title(&HostId::Local, bot_id.clone(), side_sid, cx);
        });
    });
    cx.run_until_parked();

    view.read_with(cx, |s, cx| {
        assert_eq!(s.tab_display_label(1, cx), "자동 생성 제목");
    });
    cx.update(|_, cx| {
        view.update(cx, |s, _| {
            // Drop follow-up timer task cleanly so TestAppContext doesn't hold pending timers.
            s.bot_ui.title_refresh_tasks.clear();
        });
    });
    assert!(
        sent_reqs.lock().unwrap().iter().any(|r| matches!(
            r,
            BotRpcRequest::RegenerateBotChatTitle {
                bot_id: bid,
                session_id,
            } if *bid == bot_id && *session_id == side_sid
        )),
        "RegenerateBotChatTitle RPC must be dispatched"
    );
}

#[gpui::test]
fn group_chat_mention_autocomplete_handles_up_down_and_tab_actions(cx: &mut TestAppContext) {
    use crate::shell::bot_group_chat::{GroupRoomKey, RoomState};
    use krill_app_core::hosts::HostId;
    use krill_proto::bots::{
        BotGroupChat, BotGroupReplyAudience, BotGroupRoomView, BotGroupSummary, BotRpcResponse,
    };

    let (view, cx) = open(cx, state_path("bot-group-mention-arrows-tab"));
    let grp = BotGroupChat {
        id: "grp-mention-nav".into(),
        name: "Mention Nav Crew".into(),
        bot_ids: vec![BotId::new("alice").unwrap(), BotId::new("bob").unwrap()],
        description: String::new(),
        created_at_ms: 1,
        updated_at_ms: 1,
    };
    let room_view = BotGroupRoomView {
        group: grp.clone(),
        reply_audience: BotGroupReplyAudience::All,
        threads: Vec::new(),
        active_thread_id: None,
        messages: Vec::new(),
        has_earlier: false,
        active_turns: Vec::new(),
    };
    let rv_clone = room_view.clone();
    let rpc: krill_bots_ui::bots::BotRpcCall =
        Arc::new(move |_| Ok(BotRpcResponse::GroupRoom(rv_clone.clone())));
    let room_key = GroupRoomKey {
        host: HostId::Local,
        group_id: grp.id.clone(),
        thread_id: None,
    };

    cx.update(|window, cx| {
        window.activate_window();
        view.update(cx, |s, cx| {
            s.bot_rpc_override = Some(rpc.clone());
            s.apply_sidebar_state(
                0,
                vec![
                    bot("alice", "Alice", "", vec![chat("alice", 61, "")]),
                    bot("bob", "Bob", "", vec![chat("bob", 62, "")]),
                ],
                vec![BotGroupSummary {
                    group: grp.clone(),
                    reply_audience: BotGroupReplyAudience::All,
                    threads: Vec::new(),
                    latest_message: None,
                    active_turns: Vec::new(),
                }],
                cx,
            );
            s.bot_ui.group_chat.rooms.insert(
                room_key.clone(),
                RoomState {
                    room: Some(room_view),
                    last_poll_ms: 1,
                    ..RoomState::default()
                },
            );
            s.open_bot_group(&grp.id, None, Some(window), cx);
        });
    });
    cx.run_until_parked();

    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let input = s.bot_ui.group_chat.rooms[&room_key]
                .composer
                .as_ref()
                .unwrap()
                .0
                .clone();
            input.update(cx, |st, cx| {
                st.focus(window, cx);
                st.set_value("@", window, cx);
                st.set_cursor_position(gpui_component::input::Position::new(0, 1), window, cx);
            });
            s.bot_ui.group_chat.rooms.get_mut(&room_key).unwrap().draft = "@".into();
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("group-mention-menu").is_some(),
        "typing '@' in group composer must open group-mention-menu"
    );

    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert_eq!(
            s.bot_ui.group_chat.rooms[&room_key].mention_selected, 1,
            "Down must advance group mention selection via capture_action(MoveDown)"
        );
    });

    cx.simulate_keystrokes("up");
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert_eq!(
            s.bot_ui.group_chat.rooms[&room_key].mention_selected, 0,
            "Up must move group mention selection back via capture_action(MoveUp)"
        );
    });

    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    view.read_with(cx, |s, cx| {
        let val = s.bot_ui.group_chat.rooms[&room_key]
            .composer
            .as_ref()
            .unwrap()
            .0
            .read(cx)
            .value()
            .to_string();
        assert!(
            val.starts_with('@')
                && val.ends_with(' ')
                && !val.contains('\t')
                && val.trim().len() > 1,
            "Tab must accept the highlighted mention instead of indenting, got: {val:?}"
        );
    });

    // When the @mention popup is NOT open, Up/Down must still perform normal multiline cursor editing.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let input = s.bot_ui.group_chat.rooms[&room_key]
                .composer
                .as_ref()
                .unwrap()
                .0
                .clone();
            input.update(cx, |st, cx| {
                st.focus(window, cx);
                st.set_value("first line\nsecond line", window, cx);
                st.set_cursor_position(gpui_component::input::Position::new(1, 3), window, cx);
            });
            s.bot_ui.group_chat.rooms.get_mut(&room_key).unwrap().draft =
                "first line\nsecond line".into();
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("group-mention-menu").is_none(),
        "plain multiline text must not open group-mention-menu"
    );
    cx.simulate_keystrokes("up");
    cx.run_until_parked();
    view.read_with(cx, |s, cx| {
        let pos = s.bot_ui.group_chat.rooms[&room_key]
            .composer
            .as_ref()
            .unwrap()
            .0
            .read(cx)
            .cursor_position();
        assert_eq!(
            pos.line, 0,
            "Up without mention popup must move cursor to previous line"
        );
    });
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    view.read_with(cx, |s, cx| {
        let pos = s.bot_ui.group_chat.rooms[&room_key]
            .composer
            .as_ref()
            .unwrap()
            .0
            .read(cx)
            .cursor_position();
        assert_eq!(
            pos.line, 1,
            "Down without mention popup must move cursor to next line"
        );
    });
}

#[gpui::test]
fn opening_bot_home_with_exited_agent_state_resumes_in_place_even_if_summary_live_stale(
    cx: &mut TestAppContext,
) {
    use krill_app_core::hosts::HostId;
    use krill_proto::bots::{BotRpcRequest, BotRpcResponse, BotSessionKind};
    use krill_proto::control::{AgentState, AgentStatus};
    use std::sync::Mutex;

    let (view, cx) = open(cx, state_path("exited-agent-stale-live-home"));
    let rpc_calls: Arc<Mutex<Vec<BotRpcRequest>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_ref = Arc::clone(&rpc_calls);
    let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| {
        calls_ref.lock().unwrap().push(req.clone());
        let inner = match req {
            BotRpcRequest::WithCapabilities { request, .. } => request.as_ref(),
            other => other,
        };
        match inner {
            BotRpcRequest::StartBotSession { bot_id, .. } => Ok(BotRpcResponse::SessionStarted {
                bot_id: bot_id.clone(),
                session_id: SessionId(701),
                pid: 9901,
            }),
            _ => Ok(BotRpcResponse::Ok),
        }
    });

    // Simulate a stale bot snapshot where `live` is still `true` while sidebar already reports
    // `AgentState::Exited` (bare fallback zsh PTY).
    let mut stale_live_home = chat("fixer", 700, "크릴 에러 수정봇");
    stale_live_home.live = true;
    stale_live_home.kind = BotSessionKind::Home;
    let fixer_row = bot("fixer", "크릴 에러 수정봇", "", vec![stale_live_home]);
    let snap = sidebar::Snapshot {
        sessions: vec![sidebar::Session {
            id: SessionId(700),
            status: AgentStatus {
                state: AgentState::Exited,
                agent: "agy".into(),
                ..AgentStatus::UNKNOWN
            },
            worktree: None,
            cwd: None,
            account: None,
        }],
        trees: std::collections::BTreeMap::new(),
    };

    let initial_pane = view.update(cx, |s, cx| {
        s.bot_rpc_override = Some(rpc);
        s.apply_sidebar_state(0, vec![fixer_row], Vec::new(), cx);
        s.sidebar
            .update(cx, |sb, cx| sb.connect_source(Arc::new(Memory(snap)), cx));
        let pane = s.layout.focused().unwrap();
        s.layout.set_session(pane, SessionId(700));
        pane
    });
    cx.run_until_parked();

    view.update(cx, |s, cx| {
        s.open_bot_home_on(&HostId::Local, BotId::new("fixer").unwrap(), None, cx);
    });
    cx.run_until_parked();

    let calls = rpc_calls.lock().unwrap();
    let started: Vec<_> = calls
        .iter()
        .filter_map(|r| {
            match match r {
                BotRpcRequest::WithCapabilities { request, .. } => request.as_ref(),
                other => other,
            } {
                BotRpcRequest::StartBotSession { bot_id, .. } => Some(bot_id.as_str().to_owned()),
                _ => None,
            }
        })
        .collect();
    assert_eq!(
        started,
        vec!["fixer".to_owned()],
        "clicking a bot whose Home Chat agent exited must route through StartBotSession even before s.live refreshes"
    );

    view.read_with(cx, |s, _| {
        assert_eq!(
            s.layout.session(initial_pane),
            Some(SessionId(701)),
            "existing Home Chat pane must be rebound in place to the resumed session"
        );
        let fixer = s
            .sidebar_bots
            .iter()
            .find(|b| b.id.as_str() == "fixer")
            .unwrap();
        let resumed = fixer
            .sessions
            .iter()
            .find(|sess| sess.session_id == SessionId(701))
            .unwrap();
        assert_eq!(
            resumed.kind,
            BotSessionKind::Home,
            "resumed replacement must be tagged Home rather than secondary Chat"
        );
    });
}

#[test]
fn line_words_deduplicates_matching_chat_title_and_activity_text() {
    use krill_bots_ui::bots::sidebar_view::RowLine;

    let same = RowLine::Activity {
        place: Some("국내 데이터센터 보유 기업 리스트".to_owned()),
        text: "국내 데이터센터 보유 기업 리스트".to_owned(),
        at: Some(1_000),
    };
    assert_eq!(
        super::rows::line_words(&same),
        (None, "국내 데이터센터 보유 기업 리스트".to_owned()),
        "identical place and status text must not duplicate as `title · title`"
    );

    let distinct = RowLine::Activity {
        place: Some("세무회계 일정 등록".to_owned()),
        text: "캘린더 확인 중".to_owned(),
        at: Some(1_000),
    };
    assert_eq!(
        super::rows::line_words(&distinct),
        (
            Some("세무회계 일정 등록".to_owned()),
            "캘린더 확인 중".to_owned()
        )
    );
}

#[gpui::test]
fn bui_3_5_and_17_group_ime_reply_caret_and_offline_notices(cx: &mut TestAppContext) {
    use crate::shell::bot_group_chat::GroupRoomKey;
    use gpui::EntityInputHandler as _;
    use krill_app_core::hosts::HostId;
    use krill_proto::bots::{BotGroupChat, BotGroupReplyAudience, BotGroupSummary};

    let (view, cx) = open(cx, state_path("bui-3-5-17"));
    let grp = BotGroupChat {
        id: "grp-ime-test".into(),
        name: "Team".into(),
        bot_ids: vec![BotId::new("alice").unwrap()],
        description: String::new(),
        created_at_ms: 1,
        updated_at_ms: 1,
    };
    let key = GroupRoomKey {
        host: HostId::Local,
        group_id: grp.id.clone(),
        thread_id: None,
    };

    // BUI-3 & BUI-5: Group composer Korean IME preedit + Reply caret at end of inserted mention.
    view.update(cx, |s, cx| {
        s.apply_sidebar_state(
            0,
            vec![bot("alice", "Alice", "", Vec::new())],
            vec![BotGroupSummary {
                group: grp.clone(),
                reply_audience: BotGroupReplyAudience::Mentions,
                threads: Vec::new(),
                latest_message: None,
                active_turns: Vec::new(),
            }],
            cx,
        );
    });
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let input = s.ensure_group_composer(&key, window, cx);
            input.update(cx, |st, cx| {
                st.replace_and_mark_text_in_range(None, "안", None, window, cx);
            });
            assert_eq!(input.read(cx).value().as_ref(), "안");

            // Reply mention should put cursor at the end of "@alice 안" rather than 0.
            s.prepend_reply_mention(&key, "alice", window, cx);
            let after = input.read(cx).value().to_string();
            assert_eq!(after, "@alice 안");
            assert_eq!(
                input.read(cx).cursor(),
                after.len(),
                "Reply mention must move caret to end of inserted text instead of index 0 (BUI-5)"
            );
        });
    });

    // BUI-17: Offline host actions surface DAEMON_UNAVAILABLE and clear delete modals.
    let offline = HostId::Remote("offline-box".to_owned());
    let remote_bot = bot("remote-bot", "Remote Bot", "", Vec::new());
    view.update(cx, |s, cx| {
        s.bot_ui.delete = Some(remote_bot.clone());
        s.delete_bot_keep_folder_on(&offline, remote_bot.id.clone(), cx);
        assert!(
            s.bot_ui.delete.is_none(),
            "offline delete_bot must clear confirmation modal (BUI-17)"
        );
        assert_eq!(
            s.notice.as_deref(),
            Some(krill_ui::i18n::catalog::bots::DAEMON_UNAVAILABLE.get()),
            "offline delete_bot must surface DAEMON_UNAVAILABLE notice (BUI-17)"
        );

        s.notice = None;
        s.bot_ui.delete_group = Some((offline.clone(), grp.clone()));
        s.confirm_delete_group_on(&offline, grp.id.clone(), cx);
        assert!(s.bot_ui.delete_group.is_none());
        assert_eq!(
            s.notice.as_deref(),
            Some(krill_ui::i18n::catalog::bots::DAEMON_UNAVAILABLE.get()),
            "offline confirm_delete_group must surface DAEMON_UNAVAILABLE notice (BUI-17)"
        );
    });
}

#[gpui::test]
fn bui_7_deleted_chats_retained_while_other_bot_renders(cx: &mut TestAppContext) {
    use krill_app_core::hosts::HostId;

    let (view, cx) = open(cx, state_path("bui-7-deleted-chats"));
    let sid_a = SessionId(901);
    let sid_b = SessionId(902);
    let bot_a = bot("alpha", "Alpha", "", vec![chat("alpha", 901, "Old chat")]);
    let bot_b = bot("beta", "Beta", "", vec![chat("beta", 902, "Beta home")]);

    view.update(cx, |s, cx| {
        s.apply_sidebar_state(0, vec![bot_a, bot_b.clone()], Vec::new(), cx);
        s.bot_ui.panel.deleted_chats.insert((HostId::Local, sid_a));
        let pane = s.layout.focused().unwrap();
        s.layout.set_session(pane, sid_b);
    });
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let b = s
                .sidebar_bots
                .iter()
                .find(|b| b.id.as_str() == "beta")
                .cloned()
                .unwrap();
            let _ = s.render_bot_panel(&b, 320.0, window, cx);
        });
    });
    view.read_with(cx, |s, _| {
        assert!(
            s.bot_ui.panel.deleted_chats.contains(&(HostId::Local, sid_a)),
            "rendering Bot B must not prune Bot A's optimistic deleted chat while Bot A still lists it (BUI-7)"
        );
    });
}

#[gpui::test]
fn store_bot_avatars_for_host_caches_uploads_and_prunes_switched_to_mascot(
    cx: &mut TestAppContext,
) {
    use krill_app_core::hosts::HostId;
    use krill_bots_ui::bots::avatar::Avatar;

    let (view, cx) = open(cx, state_path("bot-avatar-cache-prune"));
    let mut upload_bot = bot("alpha", "Alpha", "", vec![]);
    upload_bot.avatar = Avatar::Upload;
    upload_bot.updated_at_ms = 5_000;
    let bot_id = upload_bot.id.clone();

    let mut png = Vec::new();
    image::RgbaImage::from_pixel(4, 4, image::Rgba([0, 180, 255, 255]))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();

    view.update(cx, |s, cx| {
        s.apply_sidebar_state(0, vec![upload_bot.clone()], Vec::new(), cx);
        s.store_bot_avatars_for_host(&HostId::Local, vec![(bot_id.clone(), 5_000, png.clone())]);
    });
    view.read_with(cx, |s, _| {
        let entry = s
            .bot_ui
            .avatars
            .get(&(HostId::Local, bot_id.clone()))
            .expect("uploaded PNG should be cached");
        assert_eq!(entry.0, 5_000);
        assert!(entry.1.is_some());
    });

    // Switching the bot back to a mascot and syncing an empty avatar delta must prune the stale upload entry.
    let mut mascot_bot = upload_bot;
    mascot_bot.avatar = Avatar::from_fields(Some("B1"), None, None, "Alpha");
    mascot_bot.updated_at_ms = 6_000;
    view.update(cx, |s, cx| {
        s.apply_sidebar_state(0, vec![mascot_bot], Vec::new(), cx);
        s.store_bot_avatars_for_host(&HostId::Local, Vec::new());
    });
    view.read_with(cx, |s, _| {
        assert!(
            !s.bot_ui
                .avatars
                .contains_key(&(HostId::Local, bot_id.clone())),
            "switching a bot from Upload to Mascot must prune its stale PNG cache entry"
        );
    });
}

#[gpui::test]
fn s01_s05_s07_s13_s14_s17_s19_u19_bot_section_and_lifecycle_regressions(cx: &mut TestAppContext) {
    use krill_app_core::hosts::HostId;
    use krill_proto::SessionId;
    use krill_proto::bots::{
        BotGroupChat, BotGroupReplyAudience, BotGroupSummary, BotRpcRequest, BotRpcResponse,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    struct StaticSource(krill_app_core::sidebar::Snapshot);
    impl krill_app_core::sidebar::Source for StaticSource {
        fn fetch(&self) -> std::io::Result<krill_app_core::sidebar::Snapshot> {
            Ok(self.0.clone())
        }
    }

    let (view, cx) = open(cx, state_path("s01-s19-bot-section-regressions"));
    let bot_a = bot("alpha", "Alpha", "", vec![chat("alpha", 701, "")]);
    let bot_a_id = bot_a.id.clone();

    // S-01 & S-07: Bot home/bound panes are protected from automatic prune on Exited, and
    // background bot sessions are never auto-imported as raw terminal tabs.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let bg_sid = SessionId(702);
            let mut b = bot_a.clone();
            b.sessions.push(krill_proto::bots::BotSessionSummary {
                session_id: bg_sid,
                bot_id: bot_a_id.clone(),
                link_id: None,
                pid: 42,
                live: true,
                working: false,
                label: "Alpha (group:grp-bg:thr-1)".into(),
                created_at_ms: 2_000,
                kind: krill_proto::bots::BotSessionKind::Group,
                last_error: None,
                last_message: None,
                last_activity_at_ms: 0,
                engine_mode: krill_proto::bots::BotEngineMode::Pty,
                lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
                active_agent_id: None,
                staged_agent_id: None,
            });
            s.apply_sidebar_state(0, vec![b], Vec::new(), cx);
            let pane = s.layout.focused().unwrap();
            s.change(true, cx, |l| l.set_session(pane, SessionId(701)));
            assert!(
                s.blocks_session_prune(pane, &HostId::Local, SessionId(701), cx),
                "S-01: bot-bound/home panes must block automatic reconcile prune"
            );
            let repo_dir = std::path::PathBuf::from("/tmp/s07-shared-repo");
            let snap = krill_app_core::sidebar::Snapshot {
                sessions: vec![
                    krill_app_core::sidebar::Session {
                        id: SessionId(701),
                        status: krill_proto::control::AgentStatus {
                            state: krill_proto::control::AgentState::Exited,
                            source: Some(krill_proto::control::Source::Process),
                            agent: "claude".into(),
                            ..krill_proto::control::AgentStatus::UNKNOWN
                        },
                        worktree: None,
                        cwd: Some(repo_dir.clone()),
                        account: None,
                    },
                    krill_app_core::sidebar::Session {
                        id: bg_sid,
                        status: krill_proto::control::AgentStatus {
                            state: krill_proto::control::AgentState::Working,
                            agent: "claude".into(),
                            ..krill_proto::control::AgentStatus::UNKNOWN
                        },
                        worktree: None,
                        cwd: Some(repo_dir.clone()),
                        account: None,
                    },
                ],
                trees: std::collections::BTreeMap::new(),
            };
            s.sidebar.update(cx, |sb, cx| {
                sb.connect_source(Arc::new(StaticSource(snap)), cx);
            });
            s.reconcile_workspace_sessions(cx);
            assert!(
                s.layout.pane_exists(pane),
                "S-01: Exited bot Home tab must stay open after reconcile_workspace_sessions"
            );
            assert!(
                !s.layout.sessions_for_host(&HostId::Local).contains(&bg_sid),
                "S-07: background Group bot session must never be auto-imported as a terminal tab"
            );
            let _ = window;
        });
    });

    // S-19: `start_bot_session_in_on` rejects paused bots even when `kickoff.is_some()`.
    let rpc_calls = Arc::new(AtomicUsize::new(0));
    let rpc_calls_ref = Arc::clone(&rpc_calls);
    view.update(cx, |s, cx| {
        let mut paused_bot = bot_a.clone();
        paused_bot.paused = true;
        s.apply_sidebar_state(0, vec![paused_bot], Vec::new(), cx);
        s.bot_rpc_override = Some(Arc::new(move |req| {
            if matches!(req, BotRpcRequest::StartBotSession { .. }) {
                rpc_calls_ref.fetch_add(1, Ordering::SeqCst);
            }
            Ok(BotRpcResponse::Ok)
        }));
        s.start_bot_session_in_on(
            &HostId::Local,
            bot_a_id.clone(),
            Some("kickoff text".into()),
            None,
            cx,
        );
        assert_eq!(
            s.notice.as_deref(),
            Some(krill_app_core::i18n::catalog::bots::OPEN_CHAT_PAUSED_TOOLTIP.get())
        );
    });
    cx.run_until_parked();
    assert_eq!(
        rpc_calls.load(Ordering::SeqCst),
        0,
        "S-19: paused bot kickoff must be guarded locally without hitting StartBotSession RPC"
    );

    // S-17: `set_bot_paused_on` error rolls back `sidebar_bots` and `bot_ui.hosts`.
    view.update(cx, |s, cx| {
        s.apply_sidebar_state(0, vec![bot_a.clone()], Vec::new(), cx);
        s.bot_rpc_override = Some(Arc::new(|req| match req {
            BotRpcRequest::UpdateBot(_) => Err("daemon write failed".into()),
            _ => Err("transient".into()),
        }));
        s.set_bot_paused_on(&HostId::Local, bot_a_id.clone(), true, cx);
        assert!(s.sidebar_bots[0].paused);
    });
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert!(
            !s.sidebar_bots[0].paused,
            "S-17: failed set_bot_paused_on must roll back sidebar_bots.paused"
        );
        assert!(
            !s.bot_ui.hosts[&HostId::Local].snapshot.bots[0].paused,
            "S-17: failed set_bot_paused_on must roll back bot_ui.hosts snapshot paused"
        );
    });

    // S-05: `insert_optimistic_bot` bumps host generation and clears in-flight state so a stale
    // pre-create fetch cannot overwrite the new bot.
    view.update(cx, |s, _| {
        let entry = s.bot_ui.hosts.entry(HostId::Local).or_default();
        entry.in_flight = true;
        entry.dirty = true;
        let gen_before = entry.generation;
        let cfg = krill_proto::bots::BotConfig::new(
            krill_proto::bots::BotId::new("fresh-bot").unwrap(),
            "Fresh Bot",
            "claude",
            1_000,
        )
        .unwrap();
        s.insert_optimistic_bot(&HostId::Local, &cfg);
        let entry_after = &s.bot_ui.hosts[&HostId::Local];
        assert_ne!(
            entry_after.generation, gen_before,
            "S-05: insert_optimistic_bot must bump host generation to invalidate stale fetches"
        );
        assert!(!entry_after.in_flight);
    });

    // S-13: `cleanup_deleted_bot_on` purges bot_notes/bot_souls, removes emptied groups & closes
    // their panes, and `rebuild_merged_sidebar_bots` closes orphaned group panes when synced.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let solo_grp = BotGroupChat {
                id: "grp-solo".into(),
                name: "Solo".into(),
                bot_ids: vec![bot_a_id.clone()],
                description: String::new(),
                created_at_ms: 1,
                updated_at_ms: 1,
            };
            let orphan_grp = BotGroupChat {
                id: "grp-orphan".into(),
                name: "Orphan".into(),
                bot_ids: vec![krill_proto::bots::BotId::new("other").unwrap()],
                description: String::new(),
                created_at_ms: 1,
                updated_at_ms: 1,
            };
            s.apply_sidebar_state(
                0,
                vec![bot_a.clone()],
                vec![
                    BotGroupSummary {
                        group: solo_grp.clone(),
                        reply_audience: BotGroupReplyAudience::All,
                        threads: Vec::new(),
                        latest_message: None,
                        active_turns: Vec::new(),
                    },
                    BotGroupSummary {
                        group: orphan_grp.clone(),
                        reply_audience: BotGroupReplyAudience::All,
                        threads: Vec::new(),
                        latest_message: None,
                        active_turns: Vec::new(),
                    },
                ],
                cx,
            );
            s.chat
                .bot_souls
                .insert((HostId::Local, bot_a_id.clone()), "persona".into());
            s.chat.bot_notes.insert(
                (HostId::Local, bot_a_id.clone()),
                (std::time::Instant::now(), Vec::new()),
            );
            s.open_bot_group(&solo_grp.id, None, Some(window), cx);
            s.open_bot_group(&orphan_grp.id, None, Some(window), cx);
            s.cleanup_deleted_bot_on(&HostId::Local, &bot_a_id, cx);
            assert!(
                !s.chat
                    .bot_souls
                    .contains_key(&(HostId::Local, bot_a_id.clone())),
                "S-13: cleanup_deleted_bot_on must remove bot_souls"
            );
            assert!(
                !s.chat
                    .bot_notes
                    .contains_key(&(HostId::Local, bot_a_id.clone())),
                "S-13: cleanup_deleted_bot_on must remove bot_notes"
            );
            assert!(
                !s.sidebar_groups.iter().any(|g| g.group.id == "grp-solo"),
                "S-13: emptied group must be pruned when its last member bot is deleted"
            );
            // Simulate daemon refresh confirming `grp-orphan` was deleted elsewhere.
            if let Some(h) = s.bot_ui.hosts.get_mut(&HostId::Local) {
                h.groups.clear();
                h.groups_synced = true;
                h.last_error = None;
                h.unsupported = None;
            }
            s.rebuild_merged_sidebar_bots(&[HostId::Local], true, cx);
            assert!(
                !s.bot_ui
                    .group_chat
                    .rooms
                    .keys()
                    .any(|k| k.group_id == "grp-orphan"),
                "S-13: orphaned group chat room must close once synced refresh confirms deletion"
            );
        });
    });

    // S-14: `refresh_bot_hosts_after_sync` clears failure backoff for reconnected hosts.
    view.update(cx, |s, cx| {
        let entry = s.bot_ui.hosts.entry(HostId::Local).or_default();
        entry.consecutive_failures = 5;
        entry.next_retry_at = Some(std::time::Instant::now() + std::time::Duration::from_secs(60));
        s.refresh_bot_hosts_after_sync(&[HostId::Local], cx);
        let entry = &s.bot_ui.hosts[&HostId::Local];
        assert_eq!(entry.consecutive_failures, 0);
        assert!(entry.next_retry_at.is_none());
    });

    // U-19: unexpected `CreateGroup` response surfaces `ERR_UNEXPECTED_DAEMON_RESPONSE`.
    cx.update(|window, cx| {
        use gpui::AppContext as _;
        let dialog = cx.new(|cx| {
            krill_bots_ui::bots::BotGroupMembersDialog::new_group(
                vec![bot_a.clone()],
                std::collections::HashMap::new(),
                window,
                cx,
            )
        });
        view.update(cx, |s, cx| {
            s.bot_ui.group_dialog_host = Some(HostId::Local);
            s.notice = None;
            s.bot_rpc_override = Some(Arc::new(|_| Ok(BotRpcResponse::Ok)));
            s.on_group_dialog_event(
                dialog,
                &krill_bots_ui::bots::group_dialog::Event::Create {
                    name: "Bad Reply".into(),
                    bot_ids: vec![bot_a_id.clone()],
                },
                cx,
            );
        });
    });
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert_eq!(
            s.notice.as_deref(),
            Some(krill_app_core::i18n::catalog::bots::ERR_UNEXPECTED_DAEMON_RESPONSE.get()),
            "U-19: unexpected Ok(_) on CreateGroup must surface ERR_UNEXPECTED_DAEMON_RESPONSE"
        );
    });
}

#[gpui::test]
fn s03_s04_s11_s15_group_chat_ui_and_rpc_regressions(cx: &mut TestAppContext) {
    use super::super::bot_group_chat::GroupRoomKey;
    use krill_app_core::hosts::HostId;
    use krill_app_core::i18n::catalog::bots as text;
    use krill_proto::bots::{
        BotGroupChat, BotGroupMessage, BotGroupReplyAudience, BotGroupRoomView, BotId,
        BotRpcRequest, BotRpcResponse,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let (view, cx) = open(cx, state_path("s03-s15-group-ui-regressions"));
    let grp = BotGroupChat {
        id: "grp-reg".into(),
        name: "Reg Crew".into(),
        bot_ids: vec![BotId::new("alice").unwrap(), BotId::new("bob").unwrap()],
        description: String::new(),
        created_at_ms: 1,
        updated_at_ms: 1,
    };
    let key = GroupRoomKey {
        host: HostId::Local,
        group_id: grp.id.clone(),
        thread_id: None,
    };

    // S-11: Unavailable daemon (`bot_rpc_on == None`) sets `error = DAEMON_UNAVAILABLE` and
    // renders `bot-group-error-state` instead of misleading `bot-group-empty-state`.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.bot_rpc_override = None;
            s.open_bot_group(&grp.id, None, Some(window), cx);
        });
    });
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert_eq!(
            s.bot_ui.group_chat.rooms[&key].error.as_deref(),
            Some(text::DAEMON_UNAVAILABLE.get()),
            "S-11: unavailable daemon must set room.error = DAEMON_UNAVAILABLE"
        );
    });
    assert!(
        cx.debug_bounds("bot-group-error-state").is_some(),
        "S-11: unavailable daemon must render bot-group-error-state"
    );
    assert!(
        cx.debug_bounds("bot-group-empty-state").is_none(),
        "S-11: unavailable daemon must NOT render misleading bot-group-empty-state"
    );

    // S-03, S-04, S-15:
    let clear_calls = Arc::new(AtomicUsize::new(0));
    let clear_calls_ref = Arc::clone(&clear_calls);
    let send_mode = Arc::new(AtomicUsize::new(0));
    let send_mode_ref = Arc::clone(&send_mode);
    let grp_rpc = grp.clone();
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| match req {
        BotRpcRequest::SendGroupMessageWithAudience { text, .. } => {
            if send_mode_ref.load(Ordering::SeqCst) == 1 {
                return Err("cannot talk to krilld: timed out".into());
            }
            Ok(BotRpcResponse::GroupMessagePosted {
                message: BotGroupMessage {
                    message_id: "m-no-dispatch".into(),
                    group_id: grp_rpc.id.clone(),
                    thread_id: "thr-1".into(),
                    sender_id: "owner".into(),
                    sender_name: "You".into(),
                    body: text.clone(),
                    mentions: Vec::new(),
                    created_at_ms: now_ms,
                    in_progress: false,
                },
                dispatched_bots: Vec::new(),
            })
        }
        BotRpcRequest::ReadGroupRoom { .. } => {
            let msgs = if send_mode_ref.load(Ordering::SeqCst) == 1 {
                vec![BotGroupMessage {
                    message_id: "m-persisted-timeout".into(),
                    group_id: grp_rpc.id.clone(),
                    thread_id: "thr-1".into(),
                    sender_id: "owner".into(),
                    sender_name: "You".into(),
                    body: "timed out but saved".into(),
                    mentions: Vec::new(),
                    created_at_ms: now_ms,
                    in_progress: false,
                }]
            } else {
                Vec::new()
            };
            Ok(BotRpcResponse::GroupRoom(BotGroupRoomView {
                group: grp_rpc.clone(),
                reply_audience: BotGroupReplyAudience::Mentions,
                threads: Vec::new(),
                active_thread_id: Some("thr-1".into()),
                messages: msgs,
                has_earlier: false,
                active_turns: Vec::new(),
            }))
        }
        BotRpcRequest::ClearGroupThread { .. } => {
            clear_calls_ref.fetch_add(1, Ordering::SeqCst);
            Ok(BotRpcResponse::GroupRoom(BotGroupRoomView {
                group: grp_rpc.clone(),
                reply_audience: BotGroupReplyAudience::Mentions,
                threads: Vec::new(),
                active_thread_id: Some("thr-1".into()),
                messages: Vec::new(),
                has_earlier: false,
                active_turns: Vec::new(),
            }))
        }
        _ => Ok(BotRpcResponse::Ok),
    });

    let pane = cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.bot_rpc_override = Some(rpc);
            s.sidebar_bots = vec![
                bot("alice", "Alice", "", vec![]),
                bot("bob", "Bob", "", vec![]),
            ];
            let pane = s.layout.focused().unwrap();
            let inp = s.bot_ui.group_chat.rooms[&key]
                .composer
                .as_ref()
                .unwrap()
                .0
                .clone();
            inp.update(cx, |st, cx| {
                st.set_value("hello without mention", window, cx);
            });
            s.send_group_composer_message(key.clone(), window, cx);
            assert!(
                s.bot_ui.group_chat.rooms[&key]
                    .pending_optimistic_messages
                    .iter()
                    .any(|m| m.message_id.starts_with("local-optimistic-")),
                "S-04: send must push an optimistic owner bubble BEFORE RPC resolves"
            );
            pane
        })
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("group-no-reply-hint").is_some(),
        "S-03: empty dispatched_bots must render actionable group-no-reply-hint banner"
    );

    // S-04: Timeout where daemon persisted message reconciles cleanly without error/draft restore.
    send_mode.store(1, Ordering::SeqCst);
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            let inp = s.bot_ui.group_chat.rooms[&key]
                .composer
                .as_ref()
                .unwrap()
                .0
                .clone();
            inp.update(cx, |st, cx| {
                st.set_value("timed out but saved", window, cx);
            });
            s.send_group_composer_message(key.clone(), window, cx);
        });
    });
    cx.run_until_parked();
    view.read_with(cx, |s, cx| {
        let room_st = &s.bot_ui.group_chat.rooms[&key];
        assert!(
            room_st.action_error.is_none(),
            "S-04: timeout reconciled against persisted message must not show GRP_SEND_FAILED"
        );
        assert!(
            room_st.draft.is_empty()
                && room_st
                    .composer
                    .as_ref()
                    .unwrap()
                    .0
                    .read(cx)
                    .value()
                    .is_empty(),
            "S-04: reconciled timeout must not restore draft and trigger duplicate send"
        );
    });

    // S-15: `clear_group_pane_thread` (`Cmd+K`) invokes `ClearGroupThread`.
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.clear_group_pane_thread(pane, window, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(
        clear_calls.load(Ordering::SeqCst),
        1,
        "S-15: Cmd+K clear_group_pane_thread must invoke ClearGroupThread RPC"
    );
}

#[gpui::test]
fn bot_row_line_shows_latest_message_instead_of_stale_terminal_title(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, "bot-row-latest-message-preview");
    let sess_with_msg = session(10, AgentState::Done, Some("ㅎㅇ"), Some("/repo/krill"));
    let sess_legacy = session(11, AgentState::Done, Some("ㅎㅇㅎㅇ"), Some("/repo/remote"));
    let snapshot = sidebar::Snapshot {
        sessions: vec![sess_with_msg, sess_legacy],
        trees: std::collections::BTreeMap::new(),
    };
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.sidebar.update(cx, |sb, cx| {
                sb.connect_source(Arc::new(Memory(snapshot)), cx);
            });
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let mut c1 = chat("krill", 10, "");
            c1.last_message = Some("**배포 완료**: v0.5.7 릴리스 끝났습니다.".to_owned());
            c1.last_activity_at_ms = 1_700_000_099_000;
            let b1 = bot("krill", "크릴", "개발 봇", vec![c1]);

            let c2 = chat("legacy", 11, "");
            let b2 = bot("legacy", "구버전봇", "원격 봇", vec![c2]);

            let f1 = s.bot_facts(&b1, None, cx);
            assert_eq!(
                f1.line,
                Some(krill_bots_ui::bots::sidebar_view::RowLine::Activity {
                    place: None,
                    text: "배포 완료: v0.5.7 릴리스 끝났습니다.".to_owned(),
                    at: Some(1_700_000_099_000),
                }),
                "bot sidebar must prefer latest message over stale terminal title 'ㅎㅇ'"
            );
            let f2 = s.bot_facts(&b2, None, cx);
            assert_eq!(
                f2.line,
                Some(krill_bots_ui::bots::sidebar_view::RowLine::Activity {
                    place: None,
                    text: "ㅎㅇㅎㅇ".to_owned(),
                    at: Some(1_700_000_000_000),
                }),
                "legacy daemon without last_message must still fall back to session title"
            );
        });
    });
}

#[gpui::test]
fn bot_sidebar_facts_surface_at_rest_ready_and_staged_switch_agent(cx: &mut TestAppContext) {
    let (view, cx) = open(cx, state_path("bot-sidebar-at-rest-staged"));
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            let mut at_rest = chat("atrest", 951, "Home");
            at_rest.pid = 0;
            at_rest.live = false;
            at_rest.engine_mode = krill_proto::bots::BotEngineMode::Structured;
            at_rest.lifecycle = krill_proto::bots::BotSessionLifecycle::AtRest;
            at_rest.staged_agent_id = Some("codex".to_owned());

            let b = bot("atrest", "StructBot", "Structured", vec![at_rest]);
            let facts = s.bot_facts(&b, Some(SessionId(951)), cx);
            assert_eq!(facts.chats.len(), 1);
            assert!(
                facts.chats[0].at_rest,
                "AtRest structured bot row must surface at_rest ready state"
            );
            assert_eq!(
                facts.chats[0].staged_agent.as_deref(),
                Some("Codex"),
                "staged_agent_id must surface formatted target agent label"
            );
        });
    });
}

#[gpui::test]
fn single_bot_home_hides_top_tab_bar_while_project_and_group_keep_tabs(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, "bot-single-chat-tabbar-visibility");
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));

    let (proj_tab, bot_sid, group_id) = cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            // Tab 0 is the project workspace tab with a second tab to confirm multi-tab survives.
            let p0 = s.layout.focused().unwrap();
            s.layout.set_session(p0, SessionId(1001));
            s.layout.new_tab();
            let p1 = s.layout.focused().unwrap();
            s.layout.set_session(p1, SessionId(1002));
            let proj_tab = s.layout.active();
            let group = krill_proto::bots::BotGroupSummary {
                group: krill_proto::bots::BotGroupChat {
                    id: "grp-keep".into(),
                    name: "Team Room".into(),
                    description: String::new(),
                    bot_ids: vec![
                        krill_proto::bots::BotId::new("krill").unwrap(),
                        krill_proto::bots::BotId::new("zed").unwrap(),
                    ],
                    created_at_ms: 1_000,
                    updated_at_ms: 1_000,
                },
                reply_audience: krill_proto::bots::BotGroupReplyAudience::default(),
                threads: Vec::new(),
                latest_message: None,
                active_turns: Vec::new(),
            };
            s.sidebar_groups = vec![super::SidebarGroup {
                host: krill_app_core::hosts::HostId::Local,
                summary: group,
            }];
            cx.notify();
            (proj_tab, SessionId(21), "grp-keep".to_owned())
        })
    });
    cx.run_until_parked();

    // Project workspace keeps the top tab bar and "+" new-tab control.
    assert!(
        cx.debug_bounds("titlebar").is_some(),
        "project workspace must keep top tab bar"
    );
    assert!(
        cx.debug_bounds("new-tab").is_some(),
        "project workspace must keep '+' new tab button"
    );

    // Clicking the bot row opens its single Home chat and hides the top tab bar.
    click(cx, "bot-row-krill");
    cx.update(|_, cx| {
        let s = view.read(cx);
        assert!(s.is_single_bot_chat_focused());
        assert_eq!(
            s.focused_session(),
            Some((krill_app_core::hosts::HostId::Local, bot_sid))
        );
    });
    assert!(
        cx.debug_bounds("titlebar").is_none(),
        "bot Home single chat must hide the top tab bar"
    );
    assert!(
        cx.debug_bounds("new-tab").is_none(),
        "bot Home single chat must hide the tab bar '+' button"
    );
    assert!(
        cx.debug_bounds("chat-top-header").is_some(),
        "bot Home single chat must show its clean header toolbar"
    );
    assert!(
        cx.debug_bounds("toggle-panel").is_some(),
        "bot Home header must provide right drawer toggle"
    );

    // Collapsing the left sidebar moves its reopen toggle into the bot chat header.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.sidebar_collapsed = true;
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("toggle-sidebar").is_some(),
        "bot Home header must expose sidebar reopen toggle when sidebar is collapsed"
    );

    // Switching to a group chat keeps the top tab bar intact.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.sidebar_collapsed = false;
            s.open_bot_group_on(
                &krill_app_core::hosts::HostId::Local,
                &group_id,
                None,
                None,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("titlebar").is_some(),
        "group chat must keep the top tab bar"
    );

    // Switching back to the project tab restores the multi-tab bar and '+' control.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.change(true, cx, |l| l.activate(proj_tab));
        });
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("titlebar").is_some(),
        "returning to project workspace must show top tab bar"
    );
    assert!(cx.debug_bounds("new-tab").is_some());
}

#[gpui::test]
fn archived_side_chat_renders_read_only_messages_without_new_chat_entry(cx: &mut TestAppContext) {
    let (view, cx) = setup(cx, "bot-side-chat-archive-readonly");
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.open_bot_home_on(
                &krill_app_core::hosts::HostId::Local,
                krill_proto::bots::BotId::new("krill").unwrap(),
                None,
                cx,
            );
            // Seed transcript for the secondary side chat (SessionId(22)) without deleting it.
            s.apply_chat_poll_for_host(
                SessionId(22),
                krill_app_core::hosts::HostId::Local,
                krill_proto::agent_history::ChatPollSnapshot {
                    items: vec![
                        krill_proto::agent_history::ChatItem {
                            kind: krill_proto::agent_history::ChatItemKind::User,
                            text: "Archived question".into(),
                            ..Default::default()
                        },
                        krill_proto::agent_history::ChatItem {
                            kind: krill_proto::agent_history::ChatItemKind::Assistant,
                            text: "Archived answer".into(),
                            ..Default::default()
                        },
                    ],
                    next_offset: 2,
                    bound: true,
                    ..Default::default()
                },
                None,
            );
            s.panel_collapsed = false;
            s.bot_ui.panel.tab = crate::shell::bot_panel::BotPanelTab::Chats;
            cx.notify();
        });
    });
    cx.run_until_parked();

    assert!(cx.debug_bounds("bot-chats-new").is_none());
    assert!(cx.debug_bounds("bot-chats-archive-heading").is_some());
    assert!(cx.debug_bounds("bot-panel-chat-22").is_some());

    // Open the archived side chat in the read-only panel viewer.
    click(cx, "bot-panel-chat-22");
    cx.update(|_, cx| {
        let s = view.read(cx);
        let log = s
            .chat
            .logs
            .get(&(krill_app_core::hosts::HostId::Local, SessionId(22)))
            .expect("archive log must exist");
        assert_eq!(
            log.items.len(),
            2,
            "archive log items must contain seeded messages: bound={} offset={}",
            log.bound,
            log.offset
        );
    });
    assert!(cx.debug_bounds("bot-chat-archive-viewer").is_some());
    assert!(cx.debug_bounds("bot-chat-archive-badge").is_some());
    assert!(
        cx.debug_bounds("bot-chat-archive-body").is_some(),
        "archive body bounds={:?}",
        cx.debug_bounds("bot-chat-archive-viewer")
    );
    assert!(
        cx.debug_bounds("bot-chat-archive-msg-0").is_some(),
        "archive viewer={:?} body={:?}",
        cx.debug_bounds("bot-chat-archive-viewer"),
        cx.debug_bounds("bot-chat-archive-body")
    );
    assert!(cx.debug_bounds("bot-chat-archive-msg-1").is_some());

    // The main pane stays on Home Chat (SessionId(21)); archive viewing opens no new tab.
    cx.update(|_, cx| {
        let s = view.read(cx);
        assert_eq!(
            s.focused_session(),
            Some((krill_app_core::hosts::HostId::Local, SessionId(21)))
        );
    });

    click(cx, "bot-chat-archive-back");
    assert!(cx.debug_bounds("bot-chat-archive-viewer").is_none());
    assert!(cx.debug_bounds("bot-panel-chat-22").is_some());
}

#[gpui::test]
fn persisted_secondary_bot_chat_tabs_auto_close_preserving_daemon_group_and_project_tabs(
    cx: &mut TestAppContext,
) {
    let (view, cx) = open(cx, state_path("bot-legacy-secondary-chat-cleanup"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));

    let rpc_calls = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let rpc_calls_bg = Arc::clone(&rpc_calls);
    let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| {
        rpc_calls_bg.lock().unwrap().push(format!("{req:?}"));
        Ok(krill_proto::bots::BotRpcResponse::Ok)
    });

    let home_sid = SessionId(21);
    let secondary_sid = SessionId(22);
    let linked_sid = SessionId(23);
    let draft_sid = SessionId(24);
    let fresh_sid = SessionId(25);
    let proj_sid = SessionId(1001);
    let group_id = "grp-safe".to_owned();

    let mut secondary = chat("krill", secondary_sid.0, "Old side chat");
    secondary.kind = krill_proto::bots::BotSessionKind::Chat;
    secondary.link_id = None;

    let mut linked = chat("krill", linked_sid.0, "PR #42");
    linked.kind = krill_proto::bots::BotSessionKind::Chat;
    linked.link_id = Some("github:pr/42".to_owned());

    let mut draft_secondary = chat("krill", draft_sid.0, "Unsent draft chat");
    draft_secondary.kind = krill_proto::bots::BotSessionKind::Chat;
    draft_secondary.link_id = None;

    let krill_row = bot(
        "krill",
        "Krill bot",
        "Ships releases",
        vec![
            chat("krill", home_sid.0, ""),
            secondary.clone(),
            linked.clone(),
            draft_secondary.clone(),
        ],
    );
    let group = krill_proto::bots::BotGroupSummary {
        group: krill_proto::bots::BotGroupChat {
            id: group_id.clone(),
            name: "Team Room".into(),
            description: String::new(),
            bot_ids: vec![BotId::new("krill").unwrap()],
            created_at_ms: 1_000,
            updated_at_ms: 1_000,
        },
        reply_audience: krill_proto::bots::BotGroupReplyAudience::default(),
        threads: Vec::new(),
        latest_message: None,
        active_turns: Vec::new(),
    };

    let (group_pane, proj_pane, linked_pane, draft_pane) = cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.bot_rpc_override = Some(rpc);
            s.sidebar_groups = vec![super::SidebarGroup {
                host: krill_app_core::hosts::HostId::Local,
                summary: group,
            }];

            // Tab 0: project workspace tab
            let proj_pane = s.layout.focused().unwrap();
            s.layout.set_session(proj_pane, proj_sid);

            // Tab 1: bot Home chat tab
            s.layout.new_tab();
            let home_pane = s.layout.focused().unwrap();
            s.layout.set_session(home_pane, home_sid);

            // Tab 2: linked external chat tab (must NOT be closed)
            s.layout.new_tab();
            let linked_pane = s.layout.focused().unwrap();
            s.layout.set_session(linked_pane, linked_sid);

            // Tab 3: restored secondary chat with unsent draft (must NOT be closed)
            s.layout.new_tab();
            let draft_pane = s.layout.focused().unwrap();
            s.layout.set_session(draft_pane, draft_sid);
            s.restored_chat_panes_awaiting_bot_probe.insert(draft_pane);
            let draft_input = s.ensure_chat_input(
                (krill_app_core::hosts::HostId::Local, draft_sid),
                window,
                cx,
            );
            draft_input.update(cx, |st, cx| {
                st.set_value("keep this unsent draft", window, cx);
            });

            // Tab 4: group chat tab (must NOT be closed)
            s.open_bot_group_on(
                &krill_app_core::hosts::HostId::Local,
                &group_id,
                None,
                None,
                cx,
            );
            let group_pane = s.layout.focused().unwrap();

            // Tab 5: legacy restored secondary chat tab (focused on restore, clean -> auto-closed)
            s.layout.new_tab();
            let secondary_pane = s.layout.focused().unwrap();
            s.layout.set_session(secondary_pane, secondary_sid);
            s.restored_chat_panes_awaiting_bot_probe
                .insert(secondary_pane);
            s.restored_chat_panes_awaiting_bot_probe.insert(linked_pane);
            assert_eq!(s.layout.focused(), Some(secondary_pane));

            // Receiving ListBots / sidebar bots triggers automatic one-shot cleanup.
            s.apply_sidebar_bots(0, vec![krill_row], cx);
            (group_pane, proj_pane, linked_pane, draft_pane)
        })
    });
    cx.run_until_parked();

    cx.update(|_, cx| {
        let s = view.read(cx);
        let open_sessions: Vec<_> = (0..s.layout.tabs().len())
            .flat_map(|i| s.layout.tab_panes(i))
            .filter_map(|p| s.layout.session(p))
            .collect();
        assert!(
            !open_sessions.contains(&secondary_sid),
            "legacy secondary BotSessionKind::Chat pane must close from local layout: {open_sessions:?}"
        );
        assert!(open_sessions.contains(&home_sid));
        assert!(open_sessions.contains(&proj_sid));
        assert!(open_sessions.contains(&linked_sid));
        assert!(
            open_sessions.contains(&draft_sid),
            "secondary chat with unsent draft must NOT be closed"
        );
        assert!(s.layout.pane_exists(proj_pane));
        assert!(s.layout.pane_exists(linked_pane));
        assert!(s.layout.pane_exists(draft_pane));
        assert!(s.layout.pane_exists(group_pane));

        // Focus must move smoothly from closed secondary chat to that bot's Home chat.
        assert_eq!(
            s.focused_session(),
            Some((krill_app_core::hosts::HostId::Local, home_sid)),
            "focus must redirect to the bot's single Home chat"
        );

        // Secondary chat record remains in sidebar_bots for read-only archive preservation.
        assert!(
            s.sidebar_bots
                .iter()
                .any(|b| b.sessions.iter().any(|x| x.session_id == secondary_sid)),
            "secondary chat must remain preserved for the archive drawer"
        );
    });

    // Must-Fix #1: newly opened secondary chats AFTER restore must never be closed on later polls.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.layout.new_tab();
            let fresh_pane = s.layout.focused().unwrap();
            s.layout.set_session(fresh_pane, fresh_sid);
            let mut fresh = chat("krill", fresh_sid.0, "Fresh chat");
            fresh.kind = krill_proto::bots::BotSessionKind::Chat;
            fresh.link_id = None;
            let krill_later = bot(
                "krill",
                "Krill bot",
                "Ships releases",
                vec![
                    chat("krill", home_sid.0, ""),
                    secondary,
                    linked,
                    draft_secondary,
                    fresh,
                ],
            );
            s.apply_sidebar_bots(0, vec![krill_later], cx);
        });
    });
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        let open_sessions: Vec<_> = (0..s.layout.tabs().len())
            .flat_map(|i| s.layout.tab_panes(i))
            .filter_map(|p| s.layout.session(p))
            .collect();
        assert!(
            open_sessions.contains(&fresh_sid),
            "newly opened secondary chat after restore must NOT be closed on later sidebar updates"
        );
    });

    // Zero daemon delete/stop/reset RPCs may be called.
    let calls = rpc_calls.lock().unwrap();
    for call in calls.iter() {
        assert!(
            !call.contains("DeleteBotSession")
                && !call.contains("StopBotSession")
                && !call.contains("ResetBotChat"),
            "cleanup must NOT call daemon delete/stop/reset RPC: {call}"
        );
    }
}

#[gpui::test]
fn header_tasks_button_shows_needs_you_badge_toggles_drawer_and_workroom_detail(
    cx: &mut TestAppContext,
) {
    use krill_proto::bots::{BotConfig, BotItem, BotItemStatus, BotRpcRequest, BotRpcResponse};

    let (view, cx) = open(cx, state_path("bot-header-tasks-workroom-a"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));

    let krill_id = BotId::new("krill").unwrap();
    let cfg = BotConfig::new(krill_id.clone(), "Krill bot", "claude", 1_700_000_000_000).unwrap();
    let make_item = |uid: &str, number: u64, title: &str, status: BotItemStatus| BotItem {
        uid: uid.to_owned(),
        number,
        owner_bot_id: krill_id.clone(),
        title: title.to_owned(),
        description: Some("Workroom detail description".to_owned()),
        done_means: None,
        status,
        close_note: None,
        links: Vec::new(),
        events: Vec::new(),
        snoozed_until_ms: None,
        version: 1,
        last_activity_at_ms: 1_700_000_050_000,
        created_at_ms: 1_700_000_050_000,
        updated_at_ms: 1_700_000_050_000,
        closed_at_ms: None,
        waiting_reason: None,
        waiting_since_ms: None,
    };
    let items = vec![
        make_item("item-41", 41, "Refresh auth token", BotItemStatus::NeedsYou),
        make_item("item-42", 42, "Swipe reply gesture", BotItemStatus::Working),
    ];
    let items_bg = items.clone();
    let cfg_bg = cfg.clone();
    let home_sid = SessionId(21);
    let chats = vec![chat("krill", home_sid.0, "")];
    let chats_bg = chats.clone();
    let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| {
        Ok(match req {
            BotRpcRequest::ListBots => BotRpcResponse::Bots(vec![cfg_bg.clone()]),
            BotRpcRequest::ListItems { .. } => BotRpcResponse::Items(items_bg.clone()),
            BotRpcRequest::ListBotSessions { .. } => BotRpcResponse::BotSessions(chats_bg.clone()),
            BotRpcRequest::ConnectorStatus { .. } => BotRpcResponse::ConnectorStatuses(Vec::new()),
            BotRpcRequest::ListAccessRequests { .. } => BotRpcResponse::AccessRequests(Vec::new()),
            BotRpcRequest::ToolRelayStatus => {
                BotRpcResponse::ToolRelayStatus(krill_proto::bots::BotToolRelayStatus::default())
            }
            _ => BotRpcResponse::Ok,
        })
    });

    let pane_id = cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.bot_rpc_override = Some(rpc);
            s.panel_collapsed = true;
            let mut krill = bot("krill", "Krill bot", "Ships releases", chats);
            krill.items_open = 2;
            krill.items_need_you = 1;
            krill.attention = 1;
            s.apply_sidebar_bots(0, vec![krill], cx);
            s.open_bot_home_on(
                &krill_app_core::hosts::HostId::Local,
                krill_id.clone(),
                None,
                cx,
            );
            s.layout.focused().unwrap()
        })
    });
    cx.run_until_parked();

    let _ = pane_id;
    let btn_bounds = cx
        .debug_bounds("bot-header-tasks-btn")
        .expect("bot Home header must render tasks button");
    assert!(
        view.read_with(cx, |s, _| s.panel_collapsed),
        "right panel starts collapsed"
    );

    // Click 1: opens right drawer on Home (Items) tab.
    cx.simulate_click(btn_bounds.center(), Modifiers::default());
    cx.run_until_parked();
    view.read_with(cx, |s, _| {
        assert!(!s.panel_collapsed, "tasks button must open right drawer");
        assert_eq!(
            s.bot_ui.panel.tab,
            crate::shell::bot_panel::BotPanelTab::Home
        );
    });
    assert!(cx.debug_bounds("bot-panel").is_some());

    // Open workroom detail for item #41 and verify back + close controls.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            if let Some(panel_view) = s.bot_ui.panel.view.clone() {
                panel_view.update(cx, |v, cx| {
                    v.open_home_item("item-41".to_owned(), cx);
                });
            }
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("bot-item-pane").is_some());
    assert!(cx.debug_bounds("bot-item-top-bar").is_some());
    assert!(cx.debug_bounds("bot-item-back").is_some());
    assert!(cx.debug_bounds("bot-item-close").is_some());

    // Back returns to list without closing the drawer.
    click(cx, "bot-item-back");
    assert!(cx.debug_bounds("bot-item-pane").is_none());
    assert!(!view.read_with(cx, |s, _| s.panel_collapsed));

    // Re-open detail and click × to close the drawer in one click.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            if let Some(panel_view) = s.bot_ui.panel.view.clone() {
                panel_view.update(cx, |v, cx| {
                    v.open_home_item("item-41".to_owned(), cx);
                });
            }
            cx.notify();
        });
    });
    cx.run_until_parked();
    click(cx, "bot-item-close");
    assert!(
        view.read_with(cx, |s, _| s.panel_collapsed),
        "workroom × button must collapse the right drawer"
    );

    // Clicking the header tasks button opens then toggles the drawer closed.
    let btn_bounds = cx
        .debug_bounds("bot-header-tasks-btn")
        .expect("tasks button still mounted");
    cx.simulate_click(btn_bounds.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(!view.read_with(cx, |s, _| s.panel_collapsed));
    let btn_bounds = cx
        .debug_bounds("bot-header-tasks-btn")
        .expect("tasks button still mounted");
    cx.simulate_click(btn_bounds.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(
        view.read_with(cx, |s, _| s.panel_collapsed),
        "clicking tasks button while open on Home/Items must toggle drawer closed"
    );
}

#[gpui::test]
fn many_local_and_remote_bot_rows_keep_natural_height_without_overlap(cx: &mut TestAppContext) {
    use krill_app_core::hosts::HostId;
    use krill_proto::bots::{BotGroupChat, BotGroupReplyAudience, BotGroupSummary};

    let (view, cx) = open(cx, state_path("bot-sidebar-no-compression"));
    // Realistic laptop window height so bots-section max_h(40%) (~288px) forces scrolling.
    cx.simulate_resize(gpui::size(px(1280.), px(720.)));
    let remote_host = HostId::Remote("studio-remote".to_owned());
    let mut local_bots = Vec::new();
    let mut remote_bots = Vec::new();
    let mut all_sessions = Vec::new();
    for i in 0..10usize {
        let sid = 100 + i as u64;
        let mut s = chat(&format!("local-{i}"), sid, "");
        s.last_message = Some(format!("최근 활동 요약 메시지 {i}"));
        s.last_activity_at_ms = 1_700_000_000_000 + i as u64 * 1_000;
        let b = bot(
            &format!("local-{i}"),
            &format!("로컬 봇 {i}"),
            "Local helper",
            vec![s],
        );
        local_bots.push(b);
        all_sessions.push(session(sid, AgentState::Done, Some("Idle"), None));
    }
    for i in 0..8usize {
        let sid = 200 + i as u64;
        let mut s = chat(&format!("remote-{i}"), sid, "");
        s.last_message = Some(format!("원격 호스트에서 작업 중 {i}"));
        s.last_activity_at_ms = 1_700_000_000_000 + i as u64 * 1_000;
        let mut b = bot(
            &format!("remote-{i}"),
            &format!("원격 봇 이름이 긴 항목 {i}"),
            "Remote helper",
            vec![s],
        );
        b.host = remote_host.clone();
        remote_bots.push(b);
    }
    let group = BotGroupChat {
        id: "grp-many".to_owned(),
        name: "Many Bots Group".to_owned(),
        bot_ids: vec![
            BotId::new("local-0").unwrap(),
            BotId::new("local-1").unwrap(),
        ],
        description: "Group description".to_owned(),
        created_at_ms: 1_700_000_000_010,
        updated_at_ms: 1_700_000_000_010,
    };
    let group_summary = BotGroupSummary {
        group,
        reply_audience: BotGroupReplyAudience::Mentions,
        threads: Vec::new(),
        latest_message: None,
        active_turns: Vec::new(),
    };
    let snapshot = sidebar::Snapshot {
        sessions: all_sessions,
        trees: std::collections::BTreeMap::new(),
    };
    let folder = krill_proto::bots::BotFolder {
        id: "fld-many".to_owned(),
        name: "Folder A".to_owned(),
        color: None,
        collapsed: false,
        bot_ids: vec![
            BotId::new("local-0").unwrap(),
            BotId::new("local-1").unwrap(),
        ],
        group_ids: Vec::new(),
        created_at_ms: 1_700_000_000_000,
        updated_at_ms: 1_700_000_000_000,
    };

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.sidebar.update(cx, |sb, cx| {
                sb.connect_source(Arc::new(Memory(snapshot)), cx);
            });
            s.apply_sidebar_state(0, local_bots, vec![group_summary], cx);
            s.bot_ui.hosts.entry(HostId::Local).or_default().folders = vec![folder];
            s.apply_sidebar_bots_for_host(&remote_host, 1, remote_bots, cx);
        });
    });
    cx.run_until_parked();

    let section = cx
        .debug_bounds("bots-section")
        .expect("bots-section bounds");
    assert!(
        section.size.height <= px(720. * 0.4 + 2.),
        "bots-section must stay capped at 40% height, got {:?}",
        section.size.height
    );

    let mut rows: Vec<(String, gpui::Bounds<gpui::Pixels>)> = Vec::new();
    let folder_bounds = cx
        .debug_bounds("bot-folder-row-fld-many")
        .expect("folder header bounds");
    assert!(
        folder_bounds.size.height >= px(24.),
        "folder row compressed: {:?}",
        folder_bounds.size.height
    );
    rows.push(("bot-folder-row-fld-many".to_owned(), folder_bounds));

    let local_sels = [
        "bot-row-local-0",
        "bot-row-local-1",
        "bot-row-local-2",
        "bot-row-local-3",
        "bot-row-local-4",
        "bot-row-local-5",
        "bot-row-local-6",
        "bot-row-local-7",
        "bot-row-local-8",
        "bot-row-local-9",
    ];
    for sel in local_sels {
        let b = cx
            .debug_bounds(sel)
            .unwrap_or_else(|| panic!("missing {sel}"));
        assert!(
            b.size.height >= px(42.),
            "local bot row {sel} vertically compressed: {:?}",
            b.size.height
        );
        rows.push((sel.to_owned(), b));
    }
    let remote_sels = [
        "bot-row-remote-0",
        "bot-row-remote-1",
        "bot-row-remote-2",
        "bot-row-remote-3",
        "bot-row-remote-4",
        "bot-row-remote-5",
        "bot-row-remote-6",
        "bot-row-remote-7",
    ];
    for sel in remote_sels {
        let b = cx
            .debug_bounds(sel)
            .unwrap_or_else(|| panic!("missing {sel}"));
        assert!(
            b.size.height >= px(52.),
            "remote bot row {sel} (3 lines) vertically compressed: {:?}",
            b.size.height
        );
        rows.push((sel.to_owned(), b));
    }
    let grp_bounds = cx
        .debug_bounds("bot-group-row-grp-many")
        .expect("group row bounds");
    assert!(
        grp_bounds.size.height >= px(42.),
        "group row compressed: {:?}",
        grp_bounds.size.height
    );
    rows.push(("bot-group-row-grp-many".to_owned(), grp_bounds));

    rows.sort_by(|a, b| a.1.top().partial_cmp(&b.1.top()).unwrap());
    for pair in rows.windows(2) {
        let (prev_id, prev) = &pair[0];
        let (curr_id, curr) = &pair[1];
        assert!(
            prev.bottom() <= curr.top() + px(0.5),
            "sidebar rows overlap: {prev_id} bottom={:?} > {curr_id} top={:?}",
            prev.bottom(),
            curr.top()
        );
    }
}

#[gpui::test]
fn new_bot_created_event_forwards_onboarding_kickoff_to_start_bot_session(cx: &mut TestAppContext) {
    use krill_app_core::hosts::HostId;
    use krill_proto::bots::{BotConfig, BotRpcRequest, BotRpcResponse};
    use std::sync::Mutex;

    let (view, cx) = open(cx, state_path("bots-new-soul-kickoff"));
    let captured_prompts: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let prompts_ref = Arc::clone(&captured_prompts);
    let rpc: krill_bots_ui::bots::BotRpcCall = Arc::new(move |req| {
        let inner = match req {
            BotRpcRequest::WithCapabilities { request, .. } => request.as_ref(),
            other => other,
        };
        match inner {
            BotRpcRequest::StartBotSession { bot_id, prompt, .. } => {
                prompts_ref.lock().unwrap().push(prompt.clone());
                Ok(BotRpcResponse::SessionStarted {
                    bot_id: bot_id.clone(),
                    session_id: SessionId(701),
                    pid: 11,
                })
            }
            BotRpcRequest::ListBots => Ok(BotRpcResponse::Bots(Vec::new())),
            _ => Ok(BotRpcResponse::Ok),
        }
    });
    let purpose = "매일 아침 홈택스 매입·매출을 점검하고 요약한다";
    let kickoff = krill_proto::bots::soul_onboarding_kickoff("세무비서", purpose);
    let mut bot = BotConfig::new(
        BotId::new("bot-tax").unwrap(),
        "세무비서",
        "claude",
        1_700_000_000_000,
    )
    .unwrap();
    bot.description = purpose.to_owned();
    let expected_kickoff = kickoff.clone();
    cx.update(|window, cx| {
        view.update(cx, |s, cx| {
            s.bot_rpc_override = Some(rpc);
            s.on_new_bot_event(
                &krill_bots_ui::bots::new_bot::Event::Created {
                    bot: Box::new(bot),
                    warning: None,
                    host: HostId::Local,
                    kickoff: Some(kickoff),
                },
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert_eq!(
        *captured_prompts.lock().unwrap(),
        vec![Some(expected_kickoff)],
        "Event::Created kickoff must flow through open_bot_home_on into StartBotSession.prompt"
    );
}

#[test]
fn attention_count_format_caps_above_99() {
    assert_eq!(super::rows::format_attention_count(0), "0");
    assert_eq!(super::rows::format_attention_count(1), "1");
    assert_eq!(super::rows::format_attention_count(99), "99");
    assert_eq!(super::rows::format_attention_count(100), "99+");
    assert_eq!(super::rows::format_attention_count(1500), "99+");
}

#[gpui::test]
fn bot_sidebar_attention_badges_render_narrow_without_overlap_and_cover_header_scope(
    cx: &mut TestAppContext,
) {
    let (view, cx) = open(cx, state_path("bot-sidebar-attention-narrow"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));

    let now_ns = u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
    )
    .unwrap_or(u64::MAX);
    let mut hub_session = session(501, AgentState::Working, Some("Running deploy check"), None);
    hub_session.status.since_unix_ns = now_ns.saturating_sub(60 * 1_000_000_000);
    let quiet_session = session(502, AgentState::Done, Some("All clear"), None);
    let snapshot = sidebar::Snapshot {
        sessions: vec![hub_session, quiet_session],
        trees: std::collections::BTreeMap::new(),
    };

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.layout.sidebar_width = 220.;
            s.sidebar.update(cx, |sb, cx| {
                sb.connect_source(Arc::new(Memory(snapshot)), cx);
            });
            let mut hub_chat = chat("hub", 501, "");
            hub_chat.working = true;
            hub_chat.last_message = Some("Checking deploy".to_owned());
            let mut hub = bot(
                "hub",
                "API 허브 아주 긴 봇 이름 테스트",
                "API hub",
                vec![hub_chat],
            );
            hub.attention = 120;
            let quiet = bot("quiet", "Quiet bot", "Idle", vec![chat("quiet", 502, "")]);
            s.apply_sidebar_bots(120, vec![hub, quiet], cx);
        });
    });
    cx.run_until_parked();

    let row = cx.debug_bounds("bot-row-hub").expect("bot-row-hub bounds");
    let badge = cx
        .debug_bounds("bot-row-attention-hub")
        .expect("bot-row-attention-hub bounds");
    let spinner = cx
        .debug_bounds("bot-row-working-mark-hub")
        .expect("bot-row-working-mark-hub bounds");

    assert!(
        cx.debug_bounds("bot-row-attention-quiet").is_none(),
        "bot with 0 attention must not render attention badge"
    );
    assert!(
        badge.left() >= row.left()
            && badge.right() <= row.right()
            && badge.top() >= row.top()
            && badge.bottom() <= row.bottom(),
        "attention badge {badge:?} must stay inside row {row:?} at 220px sidebar width"
    );
    assert!(
        badge.right() <= spinner.left() + px(0.5),
        "attention badge {badge:?} must not overlap working spinner {spinner:?}"
    );

    // Waiting chat with activity timestamp renders both attention badge ("99+") and age ("1m")
    // inside the 220px row with no overlap.
    let mut waiting_session = session(501, AgentState::Waiting, Some("Need approval"), None);
    waiting_session.status.since_unix_ns = now_ns.saturating_sub(60 * 1_000_000_000);
    let waiting_snapshot = sidebar::Snapshot {
        sessions: vec![
            waiting_session,
            session(502, AgentState::Done, Some("All clear"), None),
        ],
        trees: std::collections::BTreeMap::new(),
    };
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.sidebar.update(cx, |sb, cx| {
                sb.connect_source(Arc::new(Memory(waiting_snapshot)), cx);
            });
            cx.notify();
        });
    });
    cx.run_until_parked();
    let row = cx.debug_bounds("bot-row-hub").expect("bot-row-hub bounds");
    let badge = cx
        .debug_bounds("bot-row-attention-hub")
        .expect("bot-row-attention-hub bounds");
    let age = cx
        .debug_bounds("bot-row-age-hub")
        .expect("bot-row-age-hub bounds");
    assert!(
        badge.left() >= row.left()
            && badge.right() <= row.right()
            && badge.top() >= row.top()
            && badge.bottom() <= row.bottom(),
        "attention badge {badge:?} must stay inside row {row:?} with age present"
    );
    assert!(
        badge.right() <= age.left() + px(0.5),
        "attention badge {badge:?} must not overlap age {age:?}"
    );

    // Header badge visible when expanded.
    assert!(cx.debug_bounds("bots-section-attention-badge").is_some());

    // Scope tab badge visible and fits inside `sidebar-scope-tools` even at 220px.
    let tools_tab = cx
        .debug_bounds("sidebar-scope-tools")
        .expect("sidebar-scope-tools bounds");
    let scope_badge = cx
        .debug_bounds("sidebar-scope-tools-attention-badge")
        .expect("sidebar-scope-tools-attention-badge bounds");
    assert!(
        scope_badge.left() >= tools_tab.left() && scope_badge.right() <= tools_tab.right(),
        "scope tab badge {scope_badge:?} must stay inside tools tab {tools_tab:?}"
    );

    // Header badge stays visible when Bots section is collapsed.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.bot_ui.collapsed = true;
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("bots-section-attention-badge").is_some());
    assert!(
        cx.debug_bounds("sidebar-scope-tools-attention-badge")
            .is_some()
    );

    // Scope tab badge stays visible even when viewing the Projects tab.
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.bot_ui.collapsed = false;
            s.sidebar_scope = crate::shell::SidebarScope::Projects;
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("bots-section-header").is_none());
    assert!(
        cx.debug_bounds("sidebar-scope-tools-attention-badge")
            .is_some(),
        "scope tab badge must remain visible on Projects tab"
    );

    // Clearing attention and live waiting state hides every attention badge.
    let done_snapshot = sidebar::Snapshot {
        sessions: vec![
            session(501, AgentState::Done, Some("All clear"), None),
            session(502, AgentState::Done, Some("All clear"), None),
        ],
        trees: std::collections::BTreeMap::new(),
    };
    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.sidebar_scope = crate::shell::SidebarScope::All;
            s.sidebar.update(cx, |sb, cx| {
                sb.connect_source(Arc::new(Memory(done_snapshot)), cx);
            });
            let mut cleared = s.sidebar_bots.clone();
            for b in &mut cleared {
                b.attention = 0;
            }
            s.apply_sidebar_bots(0, cleared, cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("bot-row-attention-hub").is_none());
    assert!(cx.debug_bounds("bots-section-attention-badge").is_none());
    assert!(
        cx.debug_bounds("sidebar-scope-tools-attention-badge")
            .is_none()
    );
}

#[gpui::test]
fn bot_sidebar_attention_dedup_folder_and_group_scope_isolation(cx: &mut TestAppContext) {
    use krill_app_core::hosts::HostId;
    use krill_proto::bots::{BotFolder, BotGroupChat, BotGroupReplyAudience, BotGroupSummary};
    use krill_proto::orchestration::{
        Dispatch, DispatchReleaseState, DispatchSessionOrigin, DispatchStatus, OrchestrationStore,
        Run, RunStatus,
    };

    let (view, cx) = open(cx, state_path("bot-sidebar-attention-dedup-group-folder"));
    cx.simulate_resize(gpui::size(px(1200.), px(900.)));

    let snapshot = sidebar::Snapshot {
        sessions: vec![
            session(101, AgentState::Waiting, Some("Home question"), None),
            session(102, AgentState::Waiting, Some("Group question"), None),
            session(103, AgentState::Done, Some("Idle"), None),
            session(201, AgentState::Waiting, Some("Worker approval"), None),
        ],
        trees: std::collections::BTreeMap::new(),
    };

    // Duplicate dispatches pointing to worker 201 plus a dispatch pointing to waiting chat 101.
    let make_dispatch = |id: &str, sid: u64| Dispatch {
        id: id.to_owned(),
        run_id: "r-attn".to_owned(),
        task_id: None,
        worker_name: id.to_owned(),
        agent: "claude".to_owned(),
        session_id: Some(sid),
        depth: 1,
        cwd: "/tmp".to_owned(),
        prompt: String::new(),
        status: DispatchStatus::Active,
        summary: None,
        archived_output: None,
        started_at_ms: 1,
        ended_at_ms: None,
        release_state: DispatchReleaseState::default(),
        session_origin: DispatchSessionOrigin::default(),
        model: None,
        effort: None,
        retry_of: None,
        request_id: None,
    };
    let orch = OrchestrationStore {
        runs: vec![Run {
            id: "r-attn".to_owned(),
            title: "attn".to_owned(),
            coordinator_session_id: Some(101),
            status: RunStatus::Active,
            created_at_ms: 1,
            updated_at_ms: 1,
        }],
        dispatches: vec![
            make_dispatch("d-dup-a", 201),
            make_dispatch("d-dup-b", 201),
            make_dispatch("d-self", 101),
        ],
        ..OrchestrationStore::default()
    };

    let grp_ops = BotGroupSummary {
        group: BotGroupChat {
            id: "grp-ops".to_owned(),
            name: "Ops Group".to_owned(),
            bot_ids: vec![BotId::new("alpha").unwrap(), BotId::new("beta").unwrap()],
            description: String::new(),
            created_at_ms: 1,
            updated_at_ms: 1,
        },
        reply_audience: BotGroupReplyAudience::Mentions,
        threads: Vec::new(),
        latest_message: None,
        active_turns: Vec::new(),
    };
    let grp_quiet = BotGroupSummary {
        group: BotGroupChat {
            id: "grp-quiet".to_owned(),
            name: "Quiet Group".to_owned(),
            bot_ids: vec![BotId::new("alpha").unwrap(), BotId::new("beta").unwrap()],
            description: String::new(),
            created_at_ms: 1,
            updated_at_ms: 1,
        },
        reply_audience: BotGroupReplyAudience::Mentions,
        threads: Vec::new(),
        latest_message: None,
        active_turns: Vec::new(),
    };
    let folder = BotFolder {
        id: "fld-ops".to_owned(),
        name: "Ops Folder".to_owned(),
        color: None,
        collapsed: false,
        bot_ids: vec![BotId::new("alpha").unwrap()],
        group_ids: vec!["grp-ops".to_owned()],
        created_at_ms: 1,
        updated_at_ms: 1,
    };

    cx.update(|_, cx| {
        view.update(cx, |s, cx| {
            s.orch_snapshot = Arc::new(orch);
            s.sidebar.update(cx, |sb, cx| {
                sb.connect_source(Arc::new(Memory(snapshot)), cx);
            });
            let mut alpha = bot(
                "alpha",
                "Alpha",
                "Lead",
                vec![chat("alpha", 101, ""), {
                    let mut gc = chat("alpha", 102, "Ops (group:grp-ops)");
                    gc.kind = krill_proto::bots::BotSessionKind::Group;
                    gc
                }],
            );
            alpha.attention = 1;
            let beta = bot("beta", "Beta", "Idle", vec![chat("beta", 103, "")]);
            s.apply_sidebar_state(0, vec![alpha, beta], vec![grp_ops, grp_quiet], cx);
            s.sidebar_folders = vec![crate::shell::bot_section::SidebarFolder {
                host: HostId::Local,
                folder,
            }];
            cx.notify();
        });
    });
    cx.run_until_parked();

    cx.update(|_, cx| {
        let s = view.read(cx);
        let alpha_facts = s.bot_facts(&s.sidebar_bots[0], None, cx);
        let beta_facts = s.bot_facts(&s.sidebar_bots[1], None, cx);
        // 1 (bot.attention) + 2 (waiting chats 101, 102) + 1 (deduped waiting worker 201; 101 skipped).
        assert_eq!(alpha_facts.attention_count, 4);
        assert!(alpha_facts.needs_you);
        assert_eq!(alpha_facts.status, super::rows::RowStatus::Permission);
        assert_eq!(beta_facts.attention_count, 0);
        assert!(!beta_facts.needs_you);

        // BOT-06: grp-ops sees only session 102; grp-quiet sees nothing from private Home Chat 101.
        let ops_facts = s.bot_group_facts(&s.sidebar_groups[0], cx);
        let quiet_facts = s.bot_group_facts(&s.sidebar_groups[1], cx);
        assert_eq!(ops_facts.attention_count, 1);
        assert_eq!(ops_facts.status, super::rows::RowStatus::Permission);
        assert_eq!(quiet_facts.attention_count, 0);
        assert_ne!(quiet_facts.status, super::rows::RowStatus::Permission);

        // Folder and global totals must NOT double-count group-bound session 102.
        let view_opts = s.bot_view(cx);
        let computed = s.compute_bots_section_cached(None, &view_opts, cx);
        assert_eq!(computed.arranged.folders.len(), 1);
        assert_eq!(computed.arranged.folders[0].attention_count, 4);
        assert_eq!(s.sidebar_bots_attention_total(cx), 4);
    });

    assert!(cx.debug_bounds("bot-row-attention-alpha").is_some());
    assert!(cx.debug_bounds("bot-row-attention-beta").is_none());
    assert!(cx.debug_bounds("bot-group-row-attention-grp-ops").is_some());
    assert!(
        cx.debug_bounds("bot-group-row-attention-grp-quiet")
            .is_none()
    );
    assert!(cx.debug_bounds("bot-folder-attention-fld-ops").is_some());
}
