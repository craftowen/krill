use super::*;

use std::fs;

use krill_proto::agent::Permission;

#[test]
fn legacy_auto_switch_ipc_requests_are_safe_no_ops() {
    use krill_proto::usage::{
        AdvancedPolicy, AutoSwitchMetric, AutoSwitchPolicy, AutoSwitchRule, ProviderKind,
        UsageReply, UsageRequest,
    };

    let root = std::env::temp_dir().join(format!("legacy-autoswitch-ipc-{}", std::process::id()));
    fs::remove_dir_all(&root).ok();
    fs::create_dir_all(&root).unwrap();
    let path = root.join("accounts.toml");
    let raw = "[auto_switch]\nenabled = true\nthreshold_percent = 70\n";
    fs::write(&path, raw).unwrap();
    let reg = Registry::new(None, Some(&root));
    let peer = Peer {
        pid: None,
        scope: Scope::Full,
    };
    let requests = [
        UsageRequest::SetAutoSwitch(AutoSwitchPolicy {
            enabled: true,
            threshold_percent: 50,
            switch_on_rate_limit: true,
            rules: Vec::new(),
        }),
        UsageRequest::UpsertAutoSwitchRule(AutoSwitchRule {
            provider: ProviderKind::Claude,
            from_account_id: "claude-host".into(),
            enabled: true,
            threshold_percent: 60,
            metric: AutoSwitchMetric::FiveHour,
            target_account_id: None,
        }),
        UsageRequest::RemoveAutoSwitchRule {
            provider: ProviderKind::Claude,
            from_account_id: "claude-host".into(),
        },
        UsageRequest::SetAdvancedPolicy(AdvancedPolicy {
            predict_exhaustion: true,
            prefer_soonest_reset: true,
            cooldown_secs: 600,
        }),
    ];
    for req in requests {
        let reply = reg.on_usage(&peer, Role::Interactive, req);
        let UsageReply::Accounts(snapshot) = reply else {
            panic!("expected accounts snapshot, got {reply:?}");
        };
        assert!(!snapshot.auto_switch.enabled);
        assert!(snapshot.auto_switch.rules.is_empty());
        assert!(snapshot.switched.is_empty());
        assert_eq!(fs::read_to_string(&path).unwrap(), raw);
    }
    drop(reg);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn sidebar_uses_launch_and_persisted_hook_cwd_without_shell_reports() {
    use krill_proto::os::ffi::OsStrExt as _;

    let dir = std::env::temp_dir().join(format!("sidebar-cwd-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    let work = dir.join("project");
    fs::create_dir_all(&work).unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(&work)
            .status()
            .unwrap()
            .success()
    );
    let work = krill_proto::os::canonicalize(&work).unwrap();
    let id = SessionId(41);
    let peer = Peer {
        pid: None,
        scope: Scope::Session(id),
    };
    // A reader with no usable process cwd and no OSC report reproduces Windows on macOS too.
    let insert = |reg: &Registry, cwd: PathBuf| {
        let (master, writer) = UnixStream::pair().unwrap();
        let session = Session::start(
            id,
            OwnedFd::from(master),
            WinSize { cols: 80, rows: 24 },
            Arc::clone(&reg.look),
            None,
        )
        .unwrap();
        lock(&reg.state).sessions.insert(
            id,
            Entry {
                session,
                pid: 0,
                cwd,
                wrapped: false,
            },
        );
        let dir = reg.state_dir().unwrap();
        krill_proto::git::record_session_prompt(&dir, id, "Visible scoped prompt", 1).unwrap();
        krill_proto::git::record_session_prompt(&dir, SessionId(9999), "Private other session", 1)
            .unwrap();
        writer
    };
    let check = |reg: &Registry, expected: &[u8]| {
        let Reply::Sidebar(data) = reg.handle(&peer, Request::Sidebar, &mut HashMap::new()) else {
            panic!("expected sidebar reply");
        };
        assert_eq!(data.sessions.len(), 1);
        assert_eq!(data.prompt_histories.len(), 1);
        assert_eq!(data.prompt_histories[0].0, id);
        assert_eq!(data.prompt_histories[0].1.total_turns, 1);
        assert_eq!(data.sessions[0].session, id);
        assert_eq!(data.sessions[0].cwd, expected);
        // 세션 피어는 전체 권한이라 등록된 프로젝트도 함께 받는다. 이 세션의 저장소만 확인한다.
        if !expected.is_empty() {
            assert!(
                data.repositories
                    .iter()
                    .any(|repo| repo.worktrees == [expected])
            );
        }
    };
    let reg = Registry::new(None, Some(&dir));
    let writer = insert(&reg, work.clone());
    check(&reg, work.as_os_str().as_bytes());
    // Login-shell agents persist the hook workspace, even if the initial shell directory differs.
    assert!(
        !reg.agents.record_hook_session_with_context(
            id,
            &serde_json::to_vec(&serde_json::json!({
                "hook_event_name": "SessionStart",
                "session_id": "sidebar-cwd-conversation",
                "cwd": work,
            }))
            .unwrap(),
            Some("claude"),
            None,
        )
    );
    drop(writer);
    drop(reg);

    // Daemon replacement starts with empty Entry::cwd and an empty terminal cwd parser.
    let reg = Registry::new(None, Some(&dir));
    let writer = insert(&reg, PathBuf::new());
    check(&reg, work.as_os_str().as_bytes());
    assert_eq!(reg.session_cwd(id), Some(work.clone()));
    lock(&reg.state).sessions.get_mut(&id).unwrap().cwd = dir.clone();
    assert_eq!(reg.session_cwd(id), Some(work.clone()));
    // A later observed directory must survive loss of the live cwd, ahead of stale launch data.
    let latest = work.join("latest");
    fs::create_dir_all(&latest).unwrap();
    sidebar::snapshot(&reg.sidebar, &[(id, Some(latest.clone()))]).unwrap();
    assert_eq!(reg.session_cwd(id), Some(latest));
    drop(writer);
    drop(reg);

    // With no cwd evidence, leave the session unclassified rather than selecting another project.
    // A fresh state dir, not `None`: that falls back to the real Krill state dir and evicts its prompts.
    let empty = dir.join("no-evidence");
    fs::create_dir_all(&empty).unwrap();
    let reg = Registry::new(None, Some(&empty));
    let writer = insert(&reg, PathBuf::new());
    check(&reg, b"");
    drop(writer);
    drop(reg);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn sidebar_request_reuses_canonicalize_worktree_stamps_and_populates_branches_once() {
    let dir = std::env::temp_dir().join(format!(
        "krilld-sidebar-request-reuse-{}",
        std::process::id()
    ));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    let base = krill_proto::os::canonicalize(&dir).unwrap();
    let repo = base.join("repo");
    let wt = base.join("wt-1");
    let extra = base.join("extra-repo");
    let git = |args: &[&str]| {
        let ok = krill_proto::os::background_command("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    };
    git(&["init", "-q", "-b", "main", repo.to_str().unwrap()]);
    git(&[
        "-C",
        repo.to_str().unwrap(),
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "init",
    ]);
    git(&[
        "-C",
        repo.to_str().unwrap(),
        "worktree",
        "add",
        "-q",
        "-b",
        "feature",
        wt.to_str().unwrap(),
    ]);
    git(&["init", "-q", "-b", "dev", extra.to_str().unwrap()]);
    fs::write(
        base.join("projects.toml"),
        format!(
            "[[projects]]\npath = \"{}\"\n",
            extra.to_string_lossy().replace('\\', "\\\\")
        ),
    )
    .unwrap();

    let reg = Registry::new(None, Some(&base));
    let mut writers = Vec::new();
    // 4 sessions across only 2 distinct raw cwd paths (3 share `wt`, 1 uses `repo`).
    for (sid, cwd) in [
        (SessionId(1), wt.clone()),
        (SessionId(2), wt.clone()),
        (SessionId(3), wt.clone()),
        (SessionId(4), repo.clone()),
    ] {
        let (master, writer) = UnixStream::pair().unwrap();
        let session = Session::start(
            sid,
            OwnedFd::from(master),
            WinSize { cols: 80, rows: 24 },
            Arc::clone(&reg.look),
            None,
        )
        .unwrap();
        lock(&reg.state).sessions.insert(
            sid,
            Entry {
                session,
                pid: 0,
                cwd,
                wrapped: false,
            },
        );
        writers.push(writer);
    }

    let peer = Peer {
        pid: None,
        scope: Scope::Full,
    };

    // First request populates sidebar directories: canonicalize runs once per unique raw path (2, not 4),
    // and populate_branches runs once (not twice despite projects.toml).
    reset_sidebar_canonicalize_calls();
    sidebar::reset_test_counters();
    let Reply::Sidebar(first) = reg.handle(&peer, Request::Sidebar, &mut HashMap::new()) else {
        panic!("expected sidebar reply");
    };
    assert_eq!(sidebar_canonicalize_calls(), 2);
    assert_eq!(sidebar::populate_branches_calls(), 1);
    assert_eq!(first.sessions.len(), 4);
    assert_eq!(first.repositories.len(), 2);

    // Warm steady-state request: worktrees_stamp runs once for the 4 sessions in `repo`,
    // populate_branches runs once, and output matches the first response.
    sidebar::reset_test_counters();
    let Reply::Sidebar(second) = reg.handle(&peer, Request::Sidebar, &mut HashMap::new()) else {
        panic!("expected sidebar reply");
    };
    assert_eq!(sidebar::worktrees_stamp_calls(), 1);
    assert_eq!(sidebar::populate_branches_calls(), 1);
    assert_eq!(second, first);

    drop(writers);
    drop(reg);
    fs::remove_dir_all(&dir).ok();
}

/// 상태 폴더 없이 만든 레지스트리(단독 테스트)가 `KRILL_STATE_DIR`·운영 기본 폴더로 넘어가 사용자 파일
/// (Claude 주입 settings 삭제, 프롬프트 기록, 오케스트레이션 저장소)을 건드리지 않는다.
#[test]
fn registry_without_state_dir_has_no_state_folder() {
    assert!(krill_proto::daemon::state_dir().is_some());
    assert_eq!(Registry::new(None, None).state_dir(), None);
}

#[test]
fn agent_settings_and_metadata_obey_peer_scope() {
    let reg = Registry::new(None, None);
    let mut clients = HashMap::new();
    {
        // 세션 피어는 전체 권한이므로 계보를 확인하지 못한 피어만 거부된다.
        let scope = Scope::Restricted;
        let peer = Peer { pid: None, scope };
        for permission in [None, Some(Permission::Yolo)] {
            assert_eq!(
                reg.handle(&peer, Request::AgentSettings { permission }, &mut clients),
                Reply::Failed(Failure::Denied)
            );
        }
        assert_eq!(
            reg.handle(
                &peer,
                Request::AgentLaunch {
                    session: SessionId(9)
                },
                &mut clients
            ),
            Reply::Failed(Failure::Denied)
        );
    }
    let full = Peer {
        pid: None,
        scope: Scope::Session(SessionId(7)),
    };
    assert!(matches!(
        reg.handle(
            &full,
            Request::AgentSettings { permission: None },
            &mut clients
        ),
        Reply::AgentSettings(control::AgentSettings {
            permission: Permission::Yolo,
            ..
        })
    ));
    assert_eq!(
        reg.handle(
            &full,
            Request::AgentLaunch {
                session: SessionId(9)
            },
            &mut clients
        ),
        Reply::Failed(Failure::NoSession)
    );
    assert!(read_only(&Request::AgentSettings { permission: None }));
    assert!(!read_only(&Request::AgentSettings {
        permission: Some(Permission::Yolo)
    }));
}

#[test]
fn capture_since_hides_out_of_scope_sessions_and_remains_read_only() {
    let reg = Registry::new(None, None);
    let mut clients = HashMap::new();
    for scope in [Scope::Restricted, Scope::Session(SessionId(7))] {
        let peer = Peer { pid: None, scope };
        let request = Request::CaptureSince {
            session: SessionId(9),
            since: Some(control::CaptureStamp {
                session: SessionId(9),
                revision: screen::Revision(1),
                seq: screen::Seq(2),
            }),
        };
        assert!(read_only(&request));
        assert_eq!(
            reg.handle(&peer, request, &mut clients),
            Reply::Failed(Failure::NoSession)
        );
    }
}

#[test]
fn unnegotiated_agent_requests_and_observer_mutations_are_rejected() {
    for (features, observer, expected) in [
        (FEAT_CONTROL, false, Failure::BadRequest),
        (
            FEAT_CONTROL | control::FEAT_AGENTS | control::FEAT_GIT_EDIT | FEAT_ROLES,
            true,
            Failure::Denied,
        ),
    ] {
        let (mut client, server) = UnixStream::pair().unwrap();
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        let thread = std::thread::spawn(move || {
            let hello = ServerHello {
                proto_min: ipc::PROTO_MIN,
                proto_max: ipc::PROTO_MAX,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            };
            Registry::new(None, None).serve(server, &hello).unwrap();
        });
        let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
        ServerHello::decode(kind, &body).unwrap();
        let mut hello = krill_proto::daemon::client_hello(ipc::ClientRole::App, "test");
        hello.features = features;
        client.write_all(&hello.encode().unwrap()).unwrap();
        if observer {
            client
                .write_all(&roles::Request::Set(Role::Observer).encode().unwrap())
                .unwrap();
            let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
            assert_eq!(Ack::decode(kind, &body).unwrap(), Ack::Applied);
        }
        let requests = if observer {
            vec![
                Request::AgentSettings {
                    permission: Some(Permission::Yolo),
                },
                Request::GitEdit {
                    repo: b"/repo".into(),
                    edit: krill_proto::git::Edit::Commit {
                        message: "m".into(),
                    },
                },
            ]
        } else {
            vec![
                Request::CaptureSince {
                    session: SessionId(9),
                    since: None,
                },
                Request::AgentSettings { permission: None },
                Request::AgentLaunch {
                    session: SessionId(9),
                },
                Request::GitEdit {
                    repo: b"/repo".into(),
                    edit: krill_proto::git::Edit::Commit {
                        message: "m".into(),
                    },
                },
                Request::Create(Create {
                    account: None,
                    program: Program::Agent {
                        id: "fork:9".into(),
                    },
                    cwd: Vec::new(),
                    cols: 80,
                    rows: 24,
                }),
            ]
        };
        for request in requests {
            client.write_all(&request.encode().unwrap()).unwrap();
            let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
            assert_eq!(Reply::decode(kind, &body).unwrap(), Reply::Failed(expected));
        }
        drop(client);
        thread.join().unwrap();
    }

    // OWE-738: FEAT_GIT_EDIT만 협상하고 FEAT_GIT_SYNC를 협상하지 않은 피어가 동기화 변형을 보내면 거부한다.
    let (mut client, server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    let thread = std::thread::spawn(move || {
        let hello = ServerHello {
            proto_min: ipc::PROTO_MIN,
            proto_max: ipc::PROTO_MAX,
            features: ipc::FEATURES,
            build: "test".into(),
            instance_id: 1,
        };
        Registry::new(None, None).serve(server, &hello).unwrap();
    });
    let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
    ServerHello::decode(kind, &body).unwrap();
    let mut hello = krill_proto::daemon::client_hello(ipc::ClientRole::App, "test");
    hello.features = FEAT_CONTROL | control::FEAT_GIT_EDIT;
    client.write_all(&hello.encode().unwrap()).unwrap();
    for edit in [
        krill_proto::git::Edit::Push,
        krill_proto::git::Edit::Pull,
        krill_proto::git::Edit::Sync,
        krill_proto::git::Edit::CommitAndPush {
            message: "m".into(),
        },
    ] {
        let req = Request::GitEdit {
            repo: b"/repo".into(),
            edit,
        };
        client.write_all(&req.encode().unwrap()).unwrap();
        let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
        assert_eq!(
            Reply::decode(kind, &body).unwrap(),
            Reply::Failed(Failure::BadRequest)
        );
    }
    drop(client);
    thread.join().unwrap();
}

/// OWE-502: 닫은 세션이 목록에서 사라졌으면 holder에 `Release`가 이미 가 있어야 한다. 그렇지 않으면 그 틈에
/// krilld가 죽을 때 holder가 끝난 세션을 다음 krilld에 다시 넘긴다. holder 쪽 버퍼를 가득 채워 `Release` 전송을
/// 붙잡아 두고, 그동안 세션이 목록에 남아 있는지 본다.
#[test]
fn closed_session_leaves_list_only_after_release_reaches_holder() {
    use krill_proto::os::net::UnixStream;
    use std::io::Read;
    use std::time::Duration;

    use krill_proto::holder::{FromHolder, VERSION};

    let reservation_dir = std::env::temp_dir().join(format!(
        "krill-reservation-closed_session_l-{}",
        std::process::id()
    ));
    fs::remove_dir_all(&reservation_dir).ok();
    fs::create_dir_all(&reservation_dir).unwrap();

    let (krilld_end, mut holder_end) = UnixStream::pair().unwrap();
    for m in [
        FromHolder::Hello {
            version: VERSION,
            holder_pid: 1,
            inbox: false,
        },
        FromHolder::Ready,
    ] {
        holder_end.write_all(&m.encode().unwrap()).unwrap();
    }
    let filler = krilld_end.try_clone().unwrap();
    let (holder, _link, _, _) = Holder::connect(OwnedFd::from(krilld_end)).unwrap();
    let (master, _pty) = UnixStream::pair().unwrap();
    let id = SessionId(3);
    let kept = Kept {
        id,
        pid: 1,
        status: None,
        size: None,
        master: OwnedFd::from(master),
    };
    let reg = Registry::new(Some((holder, vec![kept])), Some(&reservation_dir));
    lock(&reg.state).closing.insert(id);

    // krilld → holder 방향을 가득 채운다: 다음 전송(`Release`)은 holder가 읽을 때까지 막힌다.
    filler.set_nonblocking(true).unwrap();
    let mut filled = 0;
    while let Ok(n) = (&filler).write(&[0; 4096]) {
        filled += n;
    }
    filler.set_nonblocking(false).unwrap();

    let listed = || lock(&reg.state).sessions.contains_key(&id);
    std::thread::scope(|s| {
        let exited = s.spawn(|| reg.on_exited(id, 0));
        std::thread::sleep(Duration::from_millis(200));
        let held = listed();
        let mut rest = vec![0; filled];
        holder_end.read_exact(&mut rest).unwrap();
        exited.join().unwrap();
        assert!(
            held,
            "closed session left the list before Release reached the holder"
        );
    });
    assert!(!listed());
    let release = ToHolder::Release { req: 1, id }.encode().unwrap();
    let mut got = vec![0; release.len()];
    holder_end.read_exact(&mut got).unwrap();
    assert_eq!(got, release);
    fs::remove_dir_all(reservation_dir).unwrap();
}

#[test]
fn restart_daemon_needs_full_scope_and_holder() {
    let reg = Registry::new(None, None);
    let mut clients = HashMap::new();
    let restart = Request::Resources(Action::RestartDaemon);
    {
        // 세션 피어는 전체 권한이므로 계보를 확인하지 못한 피어만 거부된다.
        let scope = Scope::Restricted;
        let peer = Peer { pid: None, scope };
        assert_eq!(
            reg.handle(&peer, restart.clone(), &mut clients),
            Reply::Failed(Failure::Denied)
        );
    }
    let full = Peer {
        pid: None,
        scope: Scope::Session(SessionId(7)),
    };
    assert_eq!(
        reg.handle(&full, restart.clone(), &mut clients),
        Reply::Failed(Failure::NoHolder)
    );
    assert!(matches!(
        reg.handle(&full, Request::Resources(Action::Query), &mut clients),
        Reply::Resources(r) if r.daemon > 0 && r.sessions.is_empty()
    ));
    assert!(read_only(&Request::Resources(Action::Query)));
    assert!(!read_only(&restart));
}

#[test]
fn worktree_requests_obey_peer_scope_and_write_audit() {
    let dir = std::env::temp_dir().join(format!(
        "mk-reg-wt-scope-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let reg = Registry::new(None, Some(&dir));
    let mut clients = HashMap::new();
    {
        // 세션 피어는 전체 권한이므로 계보를 확인하지 못한 피어만 거부된다.
        let scope = Scope::Restricted;
        let peer = Peer {
            pid: Some(42),
            scope,
        };
        assert_eq!(
            reg.handle(
                &peer,
                Request::NewWorktree(control::NewWorktree {
                    repo: dir.as_os_str().as_encoded_bytes().to_vec(),
                    name: "feat".into(),
                    base: None,
                    setup: control::Setup::Skip,
                }),
                &mut clients
            ),
            Reply::Failed(Failure::Denied)
        );
        assert_eq!(
            reg.handle(
                &peer,
                Request::PrepareWorktree(control::PrepareWorktree {
                    token: 1,
                    repo: dir.as_os_str().as_encoded_bytes().to_vec(),
                    base: None,
                    cancel: false,
                }),
                &mut clients
            ),
            Reply::Failed(Failure::Denied)
        );
        assert_eq!(
            reg.handle(
                &peer,
                Request::RemoveWorktree(control::RemoveWorktree {
                    repo: dir.as_os_str().as_encoded_bytes().to_vec(),
                    path: dir.join("wt").as_os_str().as_encoded_bytes().to_vec(),
                    force: false,
                }),
                &mut clients
            ),
            Reply::Failed(Failure::Denied)
        );
    }
    let audit = std::fs::read_to_string(dir.join("audit.log")).unwrap();
    assert!(audit.contains("deny op=worktree-new target=0 peer_pid=42 scope=restricted\n"));
    assert!(audit.contains("deny op=worktree-rm target=0 peer_pid=42 scope=restricted\n"));
    assert!(
        !audit.contains("scope=session:"),
        "session peers are not denied: {audit}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// OWE-590: 실제 IPC 핸드셰이크로 테마를 두 번 푸시하고, 연결을 닫은 뒤에도 질의·디스크 값이 같다.
#[test]
fn theme_ipc_updates_queries_and_survives_reconnect_and_restart() {
    use crate::term::{Engine, Feed};
    use krill_proto::theme::{CellSize, DEFAULT, FEAT_THEME, Push, Rgb};

    let dir = std::env::temp_dir().join(format!("mk590-theme-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let reg = Arc::new(Registry::new(None, Some(&dir)));
    // 세션 작업을 실제 리더에 넣어 IPC 경로가 모드 2031 알림도 보내는지 검사한다.
    let (master, mut pty) = UnixStream::pair().unwrap();
    pty.set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    let session = Session::start(
        SessionId(1),
        OwnedFd::from(master),
        WinSize { cols: 80, rows: 24 },
        Arc::clone(&reg.look),
        None,
    )
    .unwrap();
    pty.write_all(b"\x1b[?2031hREADY").unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !session.screen_text().contains("READY") {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    lock(&reg.state).sessions.insert(
        SessionId(1),
        Entry {
            session,
            pid: 0,
            cwd: dir.clone(),
            wrapped: false,
        },
    );
    let mut light = DEFAULT;
    light.background = Rgb {
        r: 255,
        g: 255,
        b: 255,
    };
    light.foreground = Rgb { r: 0, g: 0, b: 0 };
    let push = Push {
        theme: light,
        cell: Some(CellSize {
            width: 9,
            height: 18,
        }),
    };
    for reconnect in 0..2 {
        let (mut client, server) = UnixStream::pair().unwrap();
        let r = Arc::clone(&reg);
        let serving = std::thread::spawn(move || {
            r.serve(
                server,
                &ServerHello {
                    proto_min: ipc::PROTO_MIN,
                    proto_max: ipc::PROTO_MAX,
                    features: ipc::FEATURES,
                    build: "test".into(),
                    instance_id: 1,
                },
            )
            .unwrap();
        });
        ipc::read_frame(&mut client).unwrap().unwrap();
        let mut hello = krill_proto::daemon::client_hello(ipc::ClientRole::App, "test");
        hello.features = FEAT_THEME;
        client.write_all(&hello.encode().unwrap()).unwrap();
        for theme in [DEFAULT, light] {
            client
                .write_all(&Push { theme, ..push }.encode().unwrap())
                .unwrap();
        }
        client.shutdown(std::net::Shutdown::Write).unwrap();
        serving.join().unwrap();
        let expected = if reconnect == 0 {
            "\x1b[?997;2n"
        } else {
            "\x1b[?997;1n\x1b[?997;2n"
        };
        let mut notice = vec![0; expected.len()];
        std::io::Read::read_exact(&mut pty, &mut notice).unwrap();
        assert_eq!(notice, expected.as_bytes());
        let mut engine = Engine::new(WinSize { cols: 80, rows: 24 });
        assert_eq!(
            engine.feed(b"\x1b]10;?\x07\x1b]11;?\x07\x1b[14t", Feed::Live, &reg.look),
            "\x1b]10;rgb:0000/0000/0000\x07\x1b]11;rgb:ffff/ffff/ffff\x07\x1b[4;432;720t"
        );
    }
    drop(pty);
    drop(reg);
    let restarted = Registry::new(None, Some(&dir));
    assert_eq!(restarted.look.theme(), light);
    assert_eq!(restarted.look.cell_size(), None);
    let mut engine = Engine::new(WinSize { cols: 80, rows: 24 });
    assert_eq!(
        engine.feed(b"\x1b]11;?\x07", Feed::Live, &restarted.look),
        "\x1b]11;rgb:ffff/ffff/ffff\x07"
    );
    drop(restarted);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn theme_push_requires_negotiation_and_interactive_app() {
    use krill_proto::theme::{DEFAULT, FEAT_THEME, Push};
    for (features, role, observer) in [
        (FEAT_CONTROL, ipc::ClientRole::App, false),
        (FEAT_THEME, ipc::ClientRole::Cli, false),
        (FEAT_THEME | FEAT_ROLES, ipc::ClientRole::App, true),
    ] {
        let reg = Arc::new(Registry::new(None, None));
        let (mut client, server) = UnixStream::pair().unwrap();
        let r = Arc::clone(&reg);
        let serving = std::thread::spawn(move || {
            r.serve(
                server,
                &ServerHello {
                    proto_min: ipc::PROTO_MIN,
                    proto_max: ipc::PROTO_MAX,
                    features: ipc::FEATURES,
                    build: "test".into(),
                    instance_id: 1,
                },
            )
        });
        ipc::read_frame(&mut client).unwrap().unwrap();
        let mut hello = krill_proto::daemon::client_hello(role, "test");
        hello.features = features;
        client.write_all(&hello.encode().unwrap()).unwrap();
        if observer {
            client
                .write_all(&roles::Request::Set(Role::Observer).encode().unwrap())
                .unwrap();
            ipc::read_frame(&mut client).unwrap().unwrap();
        }
        let mut theme = DEFAULT;
        theme.background.r = 255;
        client
            .write_all(&Push { theme, cell: None }.encode().unwrap())
            .unwrap();
        client.shutdown(std::net::Shutdown::Write).unwrap();
        serving.join().unwrap().unwrap();
        assert_eq!(reg.look.theme(), DEFAULT);
    }
}

/// OWE-605: 기록 저장소를 열지 못하면 조용히 넘기지 않고 상태 디렉터리에 경고를 남긴다.
#[test]
fn store_open_failure_leaves_warning() {
    let dir = std::env::temp_dir().join(format!(
        "mk-reg-store-warn-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    // 기록 설정을 깨뜨려 `Store::open`을 실패시킨다.
    std::fs::write(dir.join("history.toml"), "recording = \"yes\"\n").unwrap();
    let _reg = Registry::new(None, Some(&dir));
    let warnings =
        std::fs::read_to_string(dir.join(krill_proto::diag::RECORD_WARNINGS_FILE)).unwrap();
    assert!(
        warnings.contains("store open failed"),
        "기록 실패 경고가 없음: {warnings:?}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn preparation_requires_feature_and_rejects_observer() {
    for (features, expected) in [
        (FEAT_CONTROL, Failure::BadRequest),
        (
            FEAT_CONTROL | control::FEAT_WORKTREE_PREPARE | FEAT_ROLES,
            Failure::Denied,
        ),
    ] {
        let (mut client, server) = UnixStream::pair().unwrap();
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        let server = std::thread::spawn(move || {
            let hello = ServerHello {
                proto_min: ipc::PROTO_MIN,
                proto_max: ipc::PROTO_MAX,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            };
            Registry::new(None, None).serve(server, &hello).unwrap();
        });
        ipc::read_frame(&mut client).unwrap().unwrap();
        let mut hello = krill_proto::daemon::client_hello(ipc::ClientRole::App, "test");
        hello.features = features;
        client.write_all(&hello.encode().unwrap()).unwrap();
        if features & FEAT_ROLES != 0 {
            client
                .write_all(&roles::Request::Set(Role::Observer).encode().unwrap())
                .unwrap();
            ipc::read_frame(&mut client).unwrap().unwrap();
        }
        client
            .write_all(
                &Request::PrepareWorktree(control::PrepareWorktree {
                    token: 1,
                    repo: b"/not-a-repo".to_vec(),
                    base: None,
                    cancel: false,
                })
                .encode()
                .unwrap(),
            )
            .unwrap();
        let (kind, bytes) = ipc::read_frame(&mut client).unwrap().unwrap();
        assert_eq!(
            Reply::decode(kind, &bytes).unwrap(),
            Reply::Failed(expected)
        );
        drop(client);
        server.join().unwrap();
    }
}

/// MK-096: `serve()`는 핸드셰이크 전에 서명 정책을 강제한다. 테스트 바이너리 자신(ad-hoc 서명)의 식별자와
/// 같으면 이어지고, 다르면 `ServerHello`도 보내지 않고 닫는다. 정책 파일이 없으면 기존처럼 이어진다.
#[test]
#[cfg_attr(
    not(target_os = "macos"),
    ignore = "macOS 전용: 코드서명(LOCAL_PEERTOKEN)"
)]
fn serve_enforces_peer_signing_policy() {
    let dir = std::env::temp_dir().join(format!("mksign-serve-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    // 이 테스트 프로세스 자신의 식별자를 읽는다(socketpair 피어 = 자기).
    let me = {
        let (probe_client, probe_server) = UnixStream::pair().unwrap();
        let token = crate::sys::peer_token(probe_server.as_fd()).unwrap();
        let sign = crate::sys::verify_audit_token(&token);
        assert!(sign.valid, "test binary must be ad-hoc signed");
        drop(probe_client);
        drop(probe_server);
        sign.identifier.unwrap()
    };
    for (tag, policy, expect_open) in [
        (
            "match",
            Some(format!("require_identifier = \"{me}\"\n")),
            true,
        ),
        (
            "mismatch",
            Some("require_identifier = \"com.example.definitely-not-me\"\n".to_owned()),
            false,
        ),
        ("off", None, true),
    ] {
        let path = dir.join(scope::SIGNING_POLICY_FILE);
        match policy {
            Some(text) => std::fs::write(&path, text).unwrap(),
            None => {
                std::fs::remove_file(&path).ok();
            }
        }
        let reg = Registry::new(None, Some(&dir));
        let (mut client, server) = UnixStream::pair().unwrap();
        client
            // Security.framework 검증이 ServerHello보다 먼저 실행되며 로컬 실측에서 2초를 넘긴다.
            // IPC 왕복 상한과 코드서명 IO 시간을 혼동하지 않는다.
            .set_read_timeout(Some(std::time::Duration::from_secs(30)))
            .unwrap();
        let thread = std::thread::spawn(move || {
            let hello = ServerHello {
                proto_min: ipc::PROTO_MIN,
                proto_max: ipc::PROTO_MAX,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            };
            reg.serve(server, &hello).unwrap();
        });
        let first = ipc::read_frame(&mut client).unwrap();
        if expect_open {
            let (kind, body) = first.unwrap();
            ServerHello::decode(kind, &body).unwrap();
            let mut hello = krill_proto::daemon::client_hello(ipc::ClientRole::App, "test");
            hello.features = FEAT_CONTROL;
            client.write_all(&hello.encode().unwrap()).unwrap();
            client.write_all(&Request::List.encode().unwrap()).unwrap();
            let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
            assert!(
                matches!(Reply::decode(kind, &body).unwrap(), Reply::Sessions(_)),
                "{tag}"
            );
        } else {
            assert!(
                first.is_none(),
                "{tag}: unsigned peer must be closed before hello"
            );
        }
        drop(client);
        thread.join().unwrap();
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn telemetry_publisher_defaults_on_and_respects_opt_out_and_environment_vetoes() {
    use krill_proto::telemetry::{self, Env, Event};
    let dir = std::env::temp_dir().join(format!("mk089-publish-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    let registry = Registry::new(None, Some(&dir));
    let event = Event::AppOpened(telemetry::AppOpened {});
    let mut transport = telemetry::Recorder::default();
    assert!(registry.emit_telemetry_to(&Env::default(), event.clone(), &mut transport));
    assert_eq!(transport.sent.len(), 1);
    transport.sent.clear();
    telemetry::disable(&dir).unwrap();
    assert!(!registry.emit_telemetry_to(&Env::default(), event.clone(), &mut transport));
    assert!(transport.sent.is_empty());
    telemetry::enable(&dir).unwrap();
    for key in [telemetry::DO_NOT_TRACK, telemetry::KRILL_DISABLED, "CI"] {
        assert!(!registry.emit_telemetry_to(
            &Env::stub(&[(key, "1")]),
            event.clone(),
            &mut transport,
        ));
        assert!(transport.sent.is_empty());
    }
    assert!(registry.emit_telemetry_to(&Env::default(), event.clone(), &mut transport));
    assert_eq!(transport.sent.len(), 1);
    let envelope: telemetry::Envelope = serde_json::from_str(&transport.sent[0]).unwrap();
    assert_eq!(envelope.event, event);
    assert!(!transport.sent[0].contains(&dir.display().to_string()));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn daemon_startup_collects_expired_orphan_launch_metadata() {
    let dir = std::env::temp_dir().join(format!("startup-launch-gc-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    let agents = crate::agent::control::Control::new(Some(&dir));
    let id = SessionId(42);
    agents
        .remember(
            id,
            &control::AgentLaunch {
                profile: "codex".into(),
                permission: Permission::Manual,
            },
        )
        .unwrap();
    let old = SystemTime::now() - Duration::from_hours(8 * 24);
    fs::File::options()
        .write(true)
        .open(dir.join("agent-launches/42.json"))
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(old))
        .unwrap();
    let reg = Registry::new(None, Some(&dir));
    assert!(!reg.agents.has(id));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn startup_history_gc_waits_for_first_monitor_tick() {
    let dir = std::env::temp_dir().join(format!("startup-history-gc-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    let store = Store::open(&dir, crate::store::Limits::default()).unwrap();
    let mut rec = store.recorder(SessionId(42), FALLBACK_SIZE).unwrap();
    rec.append(b"expired");
    rec.seal();
    drop(rec);
    let session = store.session_dir(SessionId(42));
    drop(store);
    let old = SystemTime::now() - Duration::from_hours(8 * 24);
    for segment in fs::read_dir(&session).unwrap() {
        fs::File::options()
            .write(true)
            .open(segment.unwrap().path())
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(old))
            .unwrap();
    }
    let reg = Registry::new(None, Some(&dir));
    assert!(
        session.exists(),
        "startup must not scan history before accepting clients"
    );
    let last = *lock(&reg.last_gc);
    reg.gc_due(last, SystemTime::now());
    assert!(
        !session.exists(),
        "the first monitor tick collects expired history"
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn monitor_tick_collects_history_on_interval_without_restart() {
    let dir = std::env::temp_dir().join(format!("mk587-gc-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    let reg = Registry::new(None, Some(&dir));
    let store = reg.store.as_ref().unwrap();
    let mut rec = store.recorder(SessionId(42), FALLBACK_SIZE).unwrap();
    rec.append(b"expired");
    rec.seal();
    let last = *lock(&reg.last_gc);
    reg.gc_due(last, SystemTime::now());
    assert!(store.session_dir(SessionId(42)).exists());
    let later = SystemTime::now() + Duration::from_hours(8 * 24);
    reg.gc_due(last + GC_INTERVAL / 2, later);
    assert!(store.session_dir(SessionId(42)).exists());
    reg.gc_due(last + GC_INTERVAL, later);
    assert!(!store.session_dir(SessionId(42)).exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn git_mutations_reject_scoped_peers_and_are_never_read_only() {
    let reg = Registry::new(None, None);
    {
        // 세션 피어는 전체 권한이므로 계보를 확인하지 못한 피어만 거부된다.
        let scope = Scope::Restricted;
        let peer = Peer { pid: None, scope };
        for edit in [
            krill_proto::git::Edit::Stage {
                path: b"file".into(),
                old_path: None,
            },
            krill_proto::git::Edit::Unstage {
                path: b"file".into(),
                old_path: None,
            },
            krill_proto::git::Edit::Commit {
                message: "message".into(),
            },
        ] {
            let request = Request::GitEdit {
                repo: b"/repo".into(),
                edit,
            };
            assert!(!read_only(&request));
            assert_eq!(
                reg.handle(&peer, request, &mut HashMap::new()),
                Reply::Failed(Failure::Denied)
            );
        }
    }
}

/// K-25: 같은 세션의 동시 `Resume`는 먼저 잡은 쪽만 진행한다.
/// 두 번째 표시는 기다리지 않고 거부되고, 첫 표시를 놓으면 다시 잡힌다.
#[test]
fn concurrent_resume_claims_serialize() {
    use krill_proto::SessionId;
    use std::sync::Arc;
    let reg = Arc::new(Registry::new(None, None));
    let first = reg.claim_resume(SessionId(7));
    assert!(first.is_some());
    // 진행 중인 표시는 다른 스레드에서 기다리지 않고 바로 거부된다.
    let (tx, rx) = std::sync::mpsc::channel();
    let busy = Arc::clone(&reg);
    std::thread::spawn(move || {
        tx.send(busy.claim_resume(SessionId(7)).is_none()).unwrap();
    });
    assert!(
        rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap(),
        "second claim must fail fast instead of blocking"
    );
    drop(first);
    assert!(reg.claim_resume(SessionId(7)).is_some());
}

#[test]
fn cross_review_resume_claims_are_per_session() {
    let reg = Registry::new(None, None);
    let first = reg.claim_resume(SessionId(7)).unwrap();
    let other = reg.claim_resume(SessionId(8));
    assert!(
        other.is_some(),
        "a slow resume must not reject unrelated sessions"
    );
    assert!(reg.claim_resume(SessionId(7)).is_none());
    drop(first);
    assert!(reg.claim_resume(SessionId(7)).is_some());
    assert!(reg.claim_resume(SessionId(8)).is_none());
}

/// OWE-707: `SessionAccounts`는 실행 당시 계정만 담는다(실패 우선).
/// 셸·구 기록·라벨 없는 세션은 빠져 배지를 숨기고, 원 세션 PTY는 절대 닫지 않는다.
#[test]
fn session_accounts_returns_launch_account_with_label() {
    use krill_proto::os::net::UnixStream;
    use std::io::Write as _;

    use krill_proto::control::SessionAccount;
    use krill_proto::holder::{FromHolder, VERSION};

    let dir = std::env::temp_dir().join(format!("owe707-accounts-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    // `session_accounts`가 읽는 `<state_dir>/accounts.toml`에 표시용 라벨을 둔다.
    fs::write(
        dir.join("accounts.toml"),
        "[[accounts]]\nid = \"claude-work\"\nprovider = \"claude\"\nlabel = \"Work Max\"\nprofile_dir = \"/tmp/owe707-work\"\n",
    )
    .unwrap();

    // holder 핸드셰이크(Hello·Ready)를 먼저 보내야 `Holder::connect`가 돌아온다.
    let (krilld_end, mut holder_end) = UnixStream::pair().unwrap();
    for m in [
        FromHolder::Hello {
            version: VERSION,
            holder_pid: 1,
            inbox: false,
        },
        FromHolder::Ready,
    ] {
        holder_end.write_all(&m.encode().unwrap()).unwrap();
    }
    let (master_a, _pty_a) = UnixStream::pair().unwrap();
    let (master_b, _pty_b) = UnixStream::pair().unwrap();
    let (holder, _link, _, _) = Holder::connect(OwnedFd::from(krilld_end)).unwrap();
    let reg = Registry::new(
        Some((
            holder,
            vec![
                Kept {
                    id: SessionId(7),
                    pid: 1,
                    status: None,
                    size: None,
                    master: OwnedFd::from(master_a),
                },
                Kept {
                    id: SessionId(8),
                    pid: 2,
                    status: None,
                    size: None,
                    master: OwnedFd::from(master_b),
                },
            ],
        )),
        Some(&dir),
    );
    // 세션 7만 실행 당시 계정을 기록한다. 세션 8(셸·구 기록)은 빠져야 한다.
    reg.agents
        .remember_session(
            SessionId(7),
            &control::AgentLaunch {
                profile: "claude".into(),
                permission: Permission::Manual,
            },
            None,
            vec![],
            Some(crate::agent::control::LaunchAccount {
                id: "claude-work".into(),
                env_key: "CLAUDE_CONFIG_DIR".into(),
                dir: "/tmp/owe707-work".into(),
            }),
        )
        .unwrap();

    let full = Peer {
        pid: None,
        scope: Scope::Full,
    };
    assert!(read_only(&Request::SessionAccounts));
    assert_eq!(
        reg.handle(&full, Request::SessionAccounts, &mut HashMap::new()),
        Reply::SessionAccounts(vec![SessionAccount {
            session: SessionId(7),
            account_id: "claude-work".into(),
            label: "Work Max".into(),
        }])
    );
    // 세션 범위 피어는 자기 것만 본다.
    let peer7 = Peer {
        pid: None,
        scope: Scope::Session(SessionId(7)),
    };
    assert_eq!(
        reg.handle(&peer7, Request::SessionAccounts, &mut HashMap::new()),
        Reply::SessionAccounts(vec![SessionAccount {
            session: SessionId(7),
            account_id: "claude-work".into(),
            label: "Work Max".into(),
        }])
    );
    let peer8 = Peer {
        pid: None,
        scope: Scope::Session(SessionId(8)),
    };
    // 세션 피어도 전체 권한이라 다른 세션의 계정 배지를 본다.
    assert_eq!(
        reg.handle(&peer8, Request::SessionAccounts, &mut HashMap::new()),
        reg.handle(&peer7, Request::SessionAccounts, &mut HashMap::new())
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn session_accounts_caches_by_file_stamp_and_reloads_on_change() {
    use krill_proto::control::SessionAccount;

    let dir = std::env::temp_dir().join(format!(
        "krilld-session-accounts-stamp-{}",
        std::process::id()
    ));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    let accounts_path = dir.join("accounts.toml");
    fs::write(
        &accounts_path,
        concat!(
            "[[accounts]]\nid = \"claude-work\"\nprovider = \"claude\"\nlabel = \"Work Max\"\nprofile_dir = \"/tmp/sacc-work\"\n\n",
            "[[accounts]]\nid = \"codex-empty\"\nprovider = \"codex\"\nlabel = \"\"\nprofile_dir = \"/tmp/sacc-codex\"\n\n",
            "[[accounts]]\nid = \"codex-empty\"\nprovider = \"codex\"\nlabel = \"Ignored Duplicate\"\nprofile_dir = \"/tmp/sacc-codex-2\"\n",
        ),
    )
    .unwrap();

    let reg = Registry::new(None, Some(&dir));
    let mut writers = Vec::new();
    for sid in [SessionId(7), SessionId(8), SessionId(9)] {
        let (master, writer) = UnixStream::pair().unwrap();
        let session = Session::start(
            sid,
            OwnedFd::from(master),
            WinSize { cols: 80, rows: 24 },
            Arc::clone(&reg.look),
            None,
        )
        .unwrap();
        lock(&reg.state).sessions.insert(
            sid,
            Entry {
                session,
                pid: 0,
                cwd: PathBuf::new(),
                wrapped: false,
            },
        );
        writers.push(writer);
    }
    reg.agents
        .remember_session(
            SessionId(7),
            &control::AgentLaunch {
                profile: "claude".into(),
                permission: Permission::Manual,
            },
            None,
            vec![],
            Some(crate::agent::control::LaunchAccount {
                id: "claude-work".into(),
                env_key: "CLAUDE_CONFIG_DIR".into(),
                dir: "/tmp/sacc-work".into(),
            }),
        )
        .unwrap();
    reg.agents
        .remember_session(
            SessionId(8),
            &control::AgentLaunch {
                profile: "codex".into(),
                permission: Permission::Manual,
            },
            None,
            vec![],
            Some(crate::agent::control::LaunchAccount {
                id: "codex-empty".into(),
                env_key: "CODEX_HOME".into(),
                dir: "/tmp/sacc-codex".into(),
            }),
        )
        .unwrap();

    let peer = Peer {
        pid: None,
        scope: Scope::Full,
    };
    let expected_initial = Reply::SessionAccounts(vec![
        SessionAccount {
            session: SessionId(7),
            account_id: "claude-work".into(),
            label: "Work Max".into(),
        },
        SessionAccount {
            session: SessionId(8),
            account_id: "codex-empty".into(),
            label: "codex-empty".into(),
        },
    ]);

    for _ in 0..4 {
        assert_eq!(
            reg.handle(&peer, Request::SessionAccounts, &mut HashMap::new()),
            expected_initial
        );
    }
    assert_eq!(
        lock(&reg.session_accounts_cache).loads,
        1,
        "unchanged accounts.toml must be read and parsed only once across repeated requests"
    );

    // Updating accounts.toml changes its metadata stamp and the next request returns the new labels.
    fs::write(
        &accounts_path,
        concat!(
            "[[accounts]]\nid = \"claude-work\"\nprovider = \"claude\"\nlabel = \"Work Pro Updated\"\nprofile_dir = \"/tmp/sacc-work\"\n\n",
            "[[accounts]]\nid = \"codex-empty\"\nprovider = \"codex\"\nlabel = \"Codex Team\"\nprofile_dir = \"/tmp/sacc-codex\"\n",
        ),
    )
    .unwrap();
    let expected_updated = Reply::SessionAccounts(vec![
        SessionAccount {
            session: SessionId(7),
            account_id: "claude-work".into(),
            label: "Work Pro Updated".into(),
        },
        SessionAccount {
            session: SessionId(8),
            account_id: "codex-empty".into(),
            label: "Codex Team".into(),
        },
    ]);
    for _ in 0..3 {
        assert_eq!(
            reg.handle(&peer, Request::SessionAccounts, &mut HashMap::new()),
            expected_updated
        );
    }
    assert_eq!(lock(&reg.session_accounts_cache).loads, 2);

    // Removing accounts.toml invalidates the cache and falls back to account_id.
    fs::remove_file(&accounts_path).unwrap();
    assert_eq!(
        reg.handle(&peer, Request::SessionAccounts, &mut HashMap::new()),
        Reply::SessionAccounts(vec![
            SessionAccount {
                session: SessionId(7),
                account_id: "claude-work".into(),
                label: "claude-work".into(),
            },
            SessionAccount {
                session: SessionId(8),
                account_id: "codex-empty".into(),
                label: "codex-empty".into(),
            },
        ])
    );
    assert!(lock(&reg.session_accounts_cache).cached.is_none());

    // Recreating accounts.toml loads the fresh label again.
    fs::write(
        &accounts_path,
        "[[accounts]]\nid = \"claude-work\"\nprovider = \"claude\"\nlabel = \"Restored Label\"\nprofile_dir = \"/tmp/sacc-work\"\n",
    )
    .unwrap();
    assert_eq!(
        reg.handle(&peer, Request::SessionAccounts, &mut HashMap::new()),
        Reply::SessionAccounts(vec![
            SessionAccount {
                session: SessionId(7),
                account_id: "claude-work".into(),
                label: "Restored Label".into(),
            },
            SessionAccount {
                session: SessionId(8),
                account_id: "codex-empty".into(),
                label: "codex-empty".into(),
            },
        ])
    );
    assert_eq!(lock(&reg.session_accounts_cache).loads, 3);

    drop(writers);
    drop(reg);
    fs::remove_dir_all(&dir).ok();
}

/// 구버전 앱이 끄기 요청을 보내도 자동 수집을 멈추거나 설정 파일을 덮어쓰지 않는다.
#[test]
fn legacy_direct_usage_request_cannot_disable_collection() {
    use krill_proto::usage::{UsageReply, UsageRequest};

    let root = std::env::temp_dir().join(format!("auto-usage-dispatch-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let path = root.join("accounts.toml");
    let raw = "direct_usage = false\n[auto_switch]\nenabled = false\n";
    fs::write(&path, raw).unwrap();
    let reg = Registry::new(None, Some(&root));
    let peer = Peer {
        pid: None,
        scope: Scope::Full,
    };
    for enabled in [false, true] {
        let reply = reg.on_usage(
            &peer,
            Role::Interactive,
            UsageRequest::SetDirectUsage(enabled),
        );
        let UsageReply::Accounts(snapshot) = reply else {
            panic!("expected accounts snapshot, got {reply:?}");
        };
        assert!(snapshot.connections.direct_usage);
        assert_eq!(fs::read_to_string(&path).unwrap(), raw);
    }
    drop(reg);
    fs::remove_dir_all(root).unwrap();
}

/// OWE-722: 실제 usage 분기에서 저장·조회·권한·협상 거부를 확인한다.
#[test]
fn provisioning_usage_dispatch_and_access_control() {
    use krill_proto::usage::{UsageReply, UsageRequest};
    let root = std::env::temp_dir().join(format!("owe722-dispatch-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let reg = Registry::new(None, Some(&root));
    let full = Peer {
        pid: None,
        scope: Scope::Full,
    };
    assert_eq!(
        reg.on_usage(&full, Role::Interactive, UsageRequest::GetProvisioning),
        UsageReply::Provisioning(true),
        "설정 파일이 없으면 기본 켜짐"
    );
    for enabled in [false, true] {
        assert_eq!(
            reg.on_usage(
                &full,
                Role::Interactive,
                UsageRequest::SetProvisioning(enabled)
            ),
            UsageReply::Provisioning(enabled)
        );
        assert_eq!(
            reg.on_usage(&full, Role::Observer, UsageRequest::GetProvisioning),
            UsageReply::Provisioning(enabled)
        );
    }
    assert_eq!(
        reg.on_usage(&full, Role::Observer, UsageRequest::SetProvisioning(true)),
        UsageReply::Failed(Failure::Denied)
    );
    {
        // 세션 피어는 전체 권한이므로 계보를 확인하지 못한 피어만 거부된다.
        let scope = Scope::Restricted;
        let peer = Peer { pid: None, scope };
        for request in [
            UsageRequest::GetProvisioning,
            UsageRequest::SetProvisioning(true),
        ] {
            assert_eq!(
                reg.on_usage(&peer, Role::Interactive, request),
                UsageReply::Failed(Failure::Denied)
            );
        }
    }
    let raw = "provisioning = [broken";
    fs::write(root.join("accounts.toml"), raw).unwrap();
    for request in [
        UsageRequest::GetProvisioning,
        UsageRequest::SetProvisioning(true),
    ] {
        assert!(matches!(
            reg.on_usage(&full, Role::Interactive, request),
            UsageReply::Failed(Failure::Os(_))
        ));
    }
    assert_eq!(fs::read_to_string(root.join("accounts.toml")).unwrap(), raw);
    drop(reg);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn provisioning_requests_without_management_bit_are_rejected_by_daemon() {
    use krill_proto::usage::{FEAT_USAGE, UsageReply, UsageRequest};
    for request in [
        UsageRequest::GetProvisioning,
        UsageRequest::SetProvisioning(true),
    ] {
        let (mut client, server) = UnixStream::pair().unwrap();
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let worker = std::thread::spawn(move || {
            let hello = ServerHello {
                proto_min: ipc::PROTO_MIN,
                proto_max: ipc::PROTO_MAX,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            };
            Registry::new(None, None).serve(server, &hello).unwrap();
        });
        let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
        ServerHello::decode(kind, &body).unwrap();
        let mut hello =
            krill_proto::daemon::client_hello(ipc::ClientRole::Cli, "provisioning-test");
        hello.features = FEAT_USAGE;
        client.write_all(&hello.encode().unwrap()).unwrap();
        client.write_all(&request.encode().unwrap()).unwrap();
        let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
        assert_eq!(
            UsageReply::decode(kind, &body).unwrap(),
            UsageReply::Failed(Failure::BadRequest)
        );
        drop(client);
        worker.join().unwrap();
    }
}

/// OWE-736: `Program::Agent { id: "fork:<sid>" }`는 원 세션을 닫지 않고 같은 cwd·프로필·권한으로
/// 포크된 새 에이전트 세션을 띄운다.
#[test]
fn fork_creates_new_session_and_keeps_original_session_alive() {
    use crate::os::AsFd as _;
    use krill_proto::os::net::UnixStream;

    use crate::holder::link::Link;
    use krill_proto::holder::{FromHolder, ToHolder, VERSION};

    let dir = std::env::temp_dir().join(format!("owe736-reg-fork-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();

    let (krilld_end, holder_end) = UnixStream::pair().unwrap();
    let mut holder_link = Link::new(OwnedFd::from(holder_end));
    for m in [
        FromHolder::Hello {
            version: VERSION,
            holder_pid: 1,
            inbox: false,
        },
        FromHolder::Ready,
    ] {
        holder_link.send(&m.encode().unwrap(), &[]).unwrap();
    }
    let (master_orig, _pty_orig) = UnixStream::pair().unwrap();
    let (holder, link, _, _) = Holder::connect(OwnedFd::from(krilld_end)).unwrap();
    let reg = Arc::new(Registry::new(
        Some((
            holder,
            vec![Kept {
                id: SessionId(7),
                pid: 700,
                status: None,
                size: None,
                master: OwnedFd::from(master_orig),
            }],
        )),
        Some(&dir),
    ));
    let reg_reader = Arc::clone(&reg);
    let reader_worker = std::thread::spawn(move || {
        reg_reader.holder.as_ref().unwrap().run(link, |_, _| {});
    });
    reg.agents
        .remember_session(
            SessionId(7),
            &control::AgentLaunch {
                profile: "claude".into(),
                permission: Permission::Yolo,
            },
            Some("11111111-2222-4333-8444-555555555555".into()),
            b"/tmp/owe736-cwd".to_vec(),
            None,
        )
        .unwrap();

    // 가짜 holder 스레드: Spawn 요청을 받으면 argv를 검증하고 Spawned 응답 + 새 PTY fd를 돌려준다.
    let holder_worker = std::thread::spawn(move || {
        let pkt = holder_link.recv().unwrap().unwrap();
        let msg = ToHolder::decode(pkt.frame()).unwrap();
        let ToHolder::Spawn {
            req, id, argv, cwd, ..
        } = msg
        else {
            panic!("expected Spawn, got {msg:?}");
        };
        let args: Vec<_> = argv
            .iter()
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect();
        assert!(
            args.iter()
                .any(|a| a == "--resume=11111111-2222-4333-8444-555555555555"),
            "fork args={args:?}"
        );
        assert_eq!(args.last().map(String::as_str), Some("--fork-session"));
        assert_eq!(cwd, b"/tmp/owe736-cwd");
        let (master_new, pty_new) = UnixStream::pair().unwrap();
        holder_link
            .send(
                &FromHolder::Spawned { req, id, pid: 800 }.encode().unwrap(),
                &[master_new.as_fd()],
            )
            .unwrap();
        // 2번째 Spawn: 포크된 세션(spawned_id)을 hook 수신 전에 다시 포크할 때 미주입 UUID가 아니라 `--continue --fork-session`이 넘어간다(OWE-752).
        let pkt2 = holder_link.recv().unwrap().unwrap();
        let ToHolder::Spawn {
            req: req2,
            id: id2,
            argv: argv2,
            ..
        } = ToHolder::decode(pkt2.frame()).unwrap()
        else {
            panic!("expected second Spawn");
        };
        let args2: Vec<_> = argv2
            .iter()
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect();
        assert!(
            args2.iter().any(|a| a == "--continue"),
            "re-fork before hook must use --continue, got {args2:?}"
        );
        assert!(
            !args2.iter().any(|a| a.starts_with("--resume=")),
            "re-fork before hook must not pass uninjected UUID: {args2:?}"
        );
        assert_eq!(args2.last().map(String::as_str), Some("--fork-session"));
        let (master2, pty2) = UnixStream::pair().unwrap();
        holder_link
            .send(
                &FromHolder::Spawned {
                    req: req2,
                    id: id2,
                    pid: 801,
                }
                .encode()
                .unwrap(),
                &[master2.as_fd()],
            )
            .unwrap();

        // 3번째 Spawn: 포크된 세션(spawned_id)이 hook 수신 전에 종료된 뒤 Resume할 때 `--resume`만 넘어간다(OWE-752).
        let pkt3 = holder_link.recv().unwrap().unwrap();
        let ToHolder::Spawn {
            req: req3,
            id: id3,
            argv: argv3,
            ..
        } = ToHolder::decode(pkt3.frame()).unwrap()
        else {
            panic!("expected third Spawn");
        };
        let args3: Vec<_> = argv3
            .iter()
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect();
        assert_eq!(
            args3.last().map(String::as_str),
            Some("--continue"),
            "resume before hook must use --continue, got {args3:?}"
        );
        assert!(
            !args3.iter().any(|a| a.starts_with("--resume=")),
            "resume before hook must not pass uninjected UUID: {args3:?}"
        );
        let (master3, pty3) = UnixStream::pair().unwrap();
        holder_link
            .send(
                &FromHolder::Spawned {
                    req: req3,
                    id: id3,
                    pid: 802,
                }
                .encode()
                .unwrap(),
                &[master3.as_fd()],
            )
            .unwrap();
        (
            id,
            id2,
            id3,
            [(master_new, pty_new), (master2, pty2), (master3, pty3)],
        )
    });

    let full = Peer {
        pid: None,
        scope: Scope::Full,
    };
    let reply = reg.handle(
        &full,
        Request::Create(Create {
            account: None,
            program: Program::Agent {
                id: "fork:7".into(),
            },
            cwd: Vec::new(),
            cols: 80,
            rows: 24,
        }),
        &mut HashMap::new(),
    );
    let spawned_id = match reply {
        Reply::Created { session, pid: 800 } => session,
        other => panic!("unexpected reply: {other:?}"),
    };
    // OWE-752: 포크된 세션의 settings 파일에서 미주입 UUID가 폴백으로 읽히지 않아야 한다.
    assert_eq!(crate::agent::claude::session_id(&dir, spawned_id), None);
    let refork_reply = reg.handle(
        &full,
        Request::Create(Create {
            account: None,
            program: Program::Agent {
                id: format!("fork:{}", spawned_id.0),
            },
            cwd: Vec::new(),
            cols: 80,
            rows: 24,
        }),
        &mut HashMap::new(),
    );
    let refork_id = match refork_reply {
        Reply::Created { session, pid: 801 } => session,
        other => panic!("unexpected refork reply: {other:?}"),
    };

    // 포크된 세션(refork_id)이 hook 수신 전에 콜드 상태가 된 뒤 Resume해도 미주입 UUID가 넘어가지 않는다.
    lock(&reg.state).sessions.remove(&refork_id);
    let resume_reply = reg.handle(
        &full,
        Request::Resume {
            session: refork_id,
            create: Create {
                account: None,
                program: Program::Login,
                cwd: Vec::new(),
                cols: 80,
                rows: 24,
            },
        },
        &mut HashMap::new(),
    );
    assert!(matches!(resume_reply, Reply::Resumed { pid: 802, .. }));

    let (joined_id, _, _, _held_ptys) = holder_worker.join().unwrap();
    reader_worker.join().unwrap();
    assert_eq!(joined_id, spawned_id);
    // 원 세션(7)과 포크된 세션(spawned_id) 모두 살아 있어야 한다(세션 불멸).
    let st = lock(&reg.state);
    assert!(st.sessions.contains_key(&SessionId(7)));
    assert!(st.sessions.contains_key(&spawned_id));
    drop(st);
    let stored_fork = reg.agents.stored(spawned_id).unwrap().unwrap();
    assert_eq!(stored_fork.profile, "claude");
    assert_eq!(stored_fork.permission, Permission::Yolo);
    assert_eq!(stored_fork.session_id, None);
    assert_eq!(stored_fork.cwd, b"/tmp/owe736-cwd");

    fs::remove_dir_all(&dir).ok();
}

/// OWE-755: 여러 연결 스레드·spool 수거 스레드가 동시에 `maybe_rename_from_hook`을 호출해도
/// `session-titles.json` 임시 파일 충돌이나 RMW 유실 없이 모든 세션 제목이 기록된다.
#[test]
fn owe755_concurrent_hook_auto_rename_preserves_all_session_titles() {
    use std::sync::Barrier;

    let dir = std::env::temp_dir().join(format!("owe755-reg-hook-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();

    let reg = Arc::new(Registry::new(None, Some(&dir)));
    let n = 10_u64;
    let barrier = Arc::new(Barrier::new(usize::try_from(n).unwrap()));
    let handles: Vec<_> = (1..=n)
        .map(|i| {
            let r = Arc::clone(&reg);
            let b = Arc::clone(&barrier);
            std::thread::spawn(move || {
                let payload = format!(
                    r#"{{"hook_event_name":"UserPromptSubmit","prompt":"Fix hook bug {i}"}}"#
                );
                b.wait();
                r.maybe_rename_from_hook(
                    SessionId(i),
                    payload.as_bytes(),
                    hook::EventId {
                        pid: 1,
                        unix_ns: status::now_ns(),
                    },
                );
                // 같은 세션에 두 번째 프롬프트 훅이 와도 첫 제목이 유지되어야 한다.
                let second =
                    r#"{"hook_event_name":"UserPromptSubmit","prompt":"Second prompt ignored"}"#;
                r.maybe_rename_from_hook(
                    SessionId(i),
                    second.as_bytes(),
                    hook::EventId {
                        pid: 1,
                        unix_ns: status::now_ns(),
                    },
                );
            })
        })
        .collect();

    for h in handles {
        h.join().unwrap();
    }

    let titles = krill_proto::git::load_session_auto_titles(&dir);
    assert_eq!(titles.len(), usize::try_from(n).unwrap());
    for i in 1..=n {
        let expected = format!("fix-hook-bug-{i}");
        assert_eq!(
            titles.get(&SessionId(i)).map(String::as_str),
            Some(expected.as_str())
        );
    }

    drop(reg);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn orchestration_ipc_wakes_check_messages_and_enforces_worker_depth() {
    use krill_proto::orchestration::{MessageType, OrchAction, OrchResponse, SendParams};

    let dir = std::env::temp_dir().join(format!("owe922-reg-orch-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();

    let reg = Arc::new(Registry::new(None, Some(&dir)));
    let peer = Peer {
        pid: None,
        scope: Scope::Full,
    };

    let Reply::Orchestration(OrchResponse::Run(run)) = reg.handle(
        &peer,
        Request::Orchestration(OrchAction::CreateRun {
            title: "ipc-run".into(),
            coordinator_session_id: Some(1),
        }),
        &mut HashMap::new(),
    ) else {
        panic!("expected Run response");
    };

    // StartWorker with depth 1 <= max_depth 2 succeeds and persists depth = 1
    let Reply::Orchestration(OrchResponse::Dispatch(disp)) = reg.handle(
        &peer,
        Request::Orchestration(OrchAction::StartWorker {
            run_id: run.id.clone(),
            task_id: None,
            worker_name: "w1".into(),
            agent: "claude".into(),
            session_id: Some(42),
            cwd: "/tmp".into(),
            prompt: "work".into(),
            depth: 1,
            max_depth: 2,
        }),
        &mut HashMap::new(),
    ) else {
        panic!("expected Dispatch response");
    };
    assert_eq!(disp.depth, 1);

    // StartWorker with depth 3 > max_depth 2 fails
    let over_depth = reg.handle(
        &peer,
        Request::Orchestration(OrchAction::StartWorker {
            run_id: run.id.clone(),
            task_id: None,
            worker_name: "w2".into(),
            agent: "claude".into(),
            session_id: Some(43),
            cwd: "/tmp".into(),
            prompt: "work".into(),
            depth: 3,
            max_depth: 2,
        }),
        &mut HashMap::new(),
    );
    assert!(matches!(
        over_depth,
        Reply::Orchestration(OrchResponse::Error(_))
    ));

    // Blocking CheckMessages with 5s timeout wakes up immediately when SendMessage fires
    let reg_waiter = Arc::clone(&reg);
    let waiter = std::thread::spawn(move || {
        let start = Instant::now();
        let reply = reg_waiter.handle(
            &Peer {
                pid: None,
                scope: Scope::Full,
            },
            Request::Orchestration(OrchAction::CheckMessages {
                recipient: Some("coordinator".into()),
                types: vec![MessageType::WorkerDone],
                unread_only: true,
                ack: true,
                wait_ms: 5000,
                run_id: None,
                delivery_id: None,
            }),
            &mut HashMap::new(),
        );
        (start.elapsed(), reply)
    });

    std::thread::sleep(Duration::from_millis(60));
    let send_reply = reg.handle(
        &peer,
        Request::Orchestration(OrchAction::SendMessage(SendParams {
            run_id: Some(run.id),
            task_id: None,
            dispatch_id: Some(disp.id),
            from: "w1".into(),
            to: "coordinator".into(),
            msg_type: MessageType::WorkerDone,
            summary: "done".into(),
            body: "completed".into(),
            outcome: Some("succeeded".into()),
            reply_to: None,
        })),
        &mut HashMap::new(),
    );
    assert!(matches!(
        send_reply,
        Reply::Orchestration(OrchResponse::Messages(_))
    ));

    let (elapsed, wait_reply) = waiter.join().unwrap();
    assert!(
        elapsed < Duration::from_secs(2),
        "condvar wakeup took too long: {elapsed:?}"
    );
    let Reply::Orchestration(OrchResponse::Delivery {
        delivery: Some(delivery),
        messages: msgs,
    }) = wait_reply
    else {
        panic!("expected Delivery response with acked batch, got {wait_reply:?}");
    };
    assert!(delivery.acked);
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].summary, "done");

    drop(reg);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn states_resolve_launched_pi_without_hooks_and_preserve_hook_identity() {
    let dir = std::env::temp_dir().join(format!("krill-pi-identity-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    let reg = Registry::new(None, Some(&dir));
    let id = SessionId(1);
    let (master, _output) = UnixStream::pair().unwrap();
    let session = Session::start(
        id,
        OwnedFd::from(master),
        WinSize { cols: 80, rows: 24 },
        Arc::clone(&reg.look),
        None,
    )
    .unwrap();
    lock(&reg.state).sessions.insert(
        id,
        Entry {
            session,
            pid: 0,
            cwd: dir.clone(),
            wrapped: false,
        },
    );
    reg.agents
        .remember(
            id,
            &control::AgentLaunch {
                profile: "pi".into(),
                permission: Permission::Manual,
            },
        )
        .unwrap();
    let full = Peer {
        pid: None,
        scope: Scope::Full,
    };
    let Reply::States(states) = reg.states(&full) else {
        panic!("states reply")
    };
    let status = &states.first().unwrap().status;
    assert_eq!(
        status.agent, "pi",
        "a Pi launch must have runtime identity without a title or hook"
    );
    assert_eq!(status.state, control::AgentState::Unknown);
    assert_eq!(
        status.source, None,
        "identity must not invent evidence of working/waiting state"
    );
    let restricted = Peer {
        pid: None,
        scope: Scope::Restricted,
    };
    assert_eq!(reg.states(&restricted), Reply::States(Vec::new()));
    let hook = HookEvent {
        id: krill_proto::hook::EventId {
            pid: 123,
            unix_ns: 1,
        },
        agent: "claude".into(),
        ppid: 1,
        input: krill_proto::hook::Input::Complete,
        payload: br#"{"hook_event_name":"SessionStart","source":"startup"}"#.to_vec(),
    };
    reg.status.hook(&[(id, &hook)]).unwrap();
    let Reply::States(states) = reg.states(&full) else {
        panic!("states reply")
    };
    assert_eq!(
        states.first().unwrap().status.agent,
        "claude",
        "hook identity takes precedence over a launch hint"
    );

    let agy_id = SessionId(2);
    let (agy_master, _agy_output) = UnixStream::pair().unwrap();
    let agy_session = Session::start(
        agy_id,
        OwnedFd::from(agy_master),
        WinSize { cols: 80, rows: 24 },
        Arc::clone(&reg.look),
        None,
    )
    .unwrap();
    lock(&reg.state).sessions.insert(
        agy_id,
        Entry {
            session: agy_session,
            pid: 0,
            cwd: dir.clone(),
            wrapped: false,
        },
    );
    reg.agents
        .remember_session(
            agy_id,
            &control::AgentLaunch {
                profile: "agy".into(),
                permission: Permission::Manual,
            },
            Some("c93bbb42-1866-4949-bc9a-493495f6cc94".into()),
            Vec::new(),
            None,
        )
        .unwrap();
    let Reply::States(states) = reg.states(&full) else {
        panic!("states reply")
    };
    let agy_status = &states.iter().find(|s| s.session == agy_id).unwrap().status;
    assert_eq!(agy_status.agent, "agy");
    assert_eq!(agy_status.state, control::AgentState::Done);

    drop(reg);
    fs::remove_dir_all(dir).unwrap();
}

/// A hook sent before the holder's Spawned reply must wait for root/session registration,
/// both on the socket and when the CLI has already fallen back to its spool.
#[test]
fn first_hook_waits_for_spawn_registration_on_socket_and_spool() {
    use crate::holder::link::Link;
    use crate::os::AsFd as _;
    use krill_proto::holder::{FromHolder, ToHolder, VERSION};
    use krill_proto::hook::{EventId, Input};
    use std::sync::mpsc;
    use std::time::Duration;

    for spooled in [false, true] {
        let dir =
            std::env::temp_dir().join(format!("krill-first-hook-{}-{spooled}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let (daemon_end, holder_end) = UnixStream::pair().unwrap();
        let mut holder_link = Link::new(OwnedFd::from(holder_end));
        for message in [
            FromHolder::Hello {
                version: VERSION,
                holder_pid: 1,
                inbox: false,
            },
            FromHolder::Ready,
        ] {
            holder_link.send(&message.encode().unwrap(), &[]).unwrap();
        }
        let (holder, link, _, _) = Holder::connect(OwnedFd::from(daemon_end)).unwrap();
        let reg = Arc::new(Registry::new(Some((holder, vec![])), Some(&dir)));
        let reader_reg = Arc::clone(&reg);
        let reader = std::thread::spawn(move || reader_reg.run_holder(link));
        let id = SessionId(1);
        let spawn_reg = Arc::clone(&reg);
        let spawning = std::thread::spawn(move || {
            spawn_reg
                .spawn_holder(
                    spawn_reg.holder.as_ref().unwrap(),
                    id,
                    vec![b"/bin/sh".to_vec()],
                    vec![],
                    b"/tmp".to_vec(),
                    80,
                    24,
                )
                .unwrap()
        });
        let packet = holder_link.recv().unwrap().unwrap();
        let ToHolder::Spawn { req, .. } = ToHolder::decode(packet.frame()).unwrap() else {
            panic!("expected Spawn");
        };
        // The fake holder deliberately withholds Spawned, leaving the child unregistered.
        let event = HookEvent {
            id: EventId {
                pid: std::process::id(),
                unix_ns: 1,
            },
            agent: "claude".into(),
            ppid: std::process::id(),
            input: Input::Complete,
            payload: br#"{"hook_event_name":"UserPromptSubmit"}"#.to_vec(),
        };
        let (started_tx, started_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let hook_reg = Arc::clone(&reg);
        let (mut client, server) = UnixStream::pair().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        if spooled {
            hook::append_spool(
                &dir.join(hook::SPOOL_FILE),
                &event.encode().unwrap(),
                Instant::now() + Duration::from_secs(2),
            )
            .unwrap();
        } else {
            let hello = krill_proto::daemon::client_hello(ipc::ClientRole::App, "test");
            client.write_all(&hello.encode().unwrap()).unwrap();
            client.write_all(&event.encode().unwrap()).unwrap();
        }
        let applying = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            if spooled {
                hook_reg.drain_spool();
            } else {
                let hello = ServerHello {
                    proto_min: ipc::PROTO_MIN,
                    proto_max: ipc::PROTO_MAX,
                    features: ipc::FEATURES,
                    build: "test".into(),
                    instance_id: 1,
                };
                hook_reg.serve(server, &hello).unwrap();
            }
            done_tx.send(()).unwrap();
        });
        started_rx.recv().unwrap();
        assert!(
            matches!(
                done_rx.recv_timeout(Duration::from_millis(100)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ),
            "unregistered hook was consumed"
        );
        if spooled {
            // A blocked drain must leave the spool unlocked so another CLI can append.
            let mut next = event.clone();
            next.id.unix_ns = 2;
            hook::append_spool(
                &dir.join(hook::SPOOL_FILE),
                &next.encode().unwrap(),
                Instant::now() + Duration::from_millis(50),
            )
            .unwrap();
        }
        let (master, _pty) = UnixStream::pair().unwrap();
        holder_link
            .send(
                &FromHolder::Spawned {
                    req,
                    id,
                    pid: std::process::id(),
                }
                .encode()
                .unwrap(),
                &[master.as_fd()],
            )
            .unwrap();
        assert_eq!(spawning.join().unwrap(), (id, std::process::id()));
        done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        applying.join().unwrap();
        assert_eq!(reg.status.get(id).state, control::AgentState::Working);
        if !spooled {
            let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
            ServerHello::decode(kind, &body).unwrap();
            let (kind, _) = ipc::read_frame(&mut client).unwrap().unwrap();
            assert_eq!(kind, hook::kind::ACK);
        }
        drop(holder_link);
        reader.join().unwrap();
        drop(reg);
        fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn late_hook_cannot_resurrect_a_deleted_session_or_launch_metadata() {
    let dir = std::env::temp_dir().join(format!("hook-delete-commit-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let reg = Registry::new(None, Some(&dir));
    let id = SessionId(991);
    let (master, user) = UnixStream::pair().unwrap();
    let session = Session::start(
        id,
        OwnedFd::from(master),
        WinSize { cols: 80, rows: 24 },
        Arc::clone(&reg.look),
        None,
    )
    .unwrap();
    lock(&reg.state).sessions.insert(
        id,
        Entry {
            session,
            pid: 0,
            cwd: dir.clone(),
            wrapped: false,
        },
    );
    reg.agents
        .remember(
            id,
            &control::AgentLaunch {
                profile: "codex".into(),
                permission: Permission::Manual,
            },
        )
        .unwrap();
    reg.remove(id);
    let event = krill_proto::hook::HookEvent {
        id: krill_proto::hook::EventId {
            pid: 1,
            unix_ns: 10,
        },
        agent: "codex".into(),
        ppid: 0,
        input: krill_proto::hook::Input::Complete,
        payload: br#"{"hook_event_name":"UserPromptSubmit","session_id":"late-conversation"}"#
            .to_vec(),
    };
    let peer = Peer {
        pid: None,
        scope: Scope::Session(id),
    };
    assert_eq!(reg.on_hook(&peer, &event).unwrap(), None);
    assert_eq!(reg.status.get(id), control::AgentStatus::UNKNOWN);
    assert!(!reg.agents.has(id));
    drop(user);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn unnegotiated_remote_fs_requests_are_rejected_without_filesystem_access() {
    use krill_proto::remote_fs::RemoteFsRequest;
    assert_ne!(ipc::FEATURES & control::FEAT_REMOTE_FS, 0);
    let (mut client, server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    let thread = std::thread::spawn(move || {
        let hello = ServerHello {
            proto_min: ipc::PROTO_MIN,
            proto_max: ipc::PROTO_MAX,
            features: ipc::FEATURES,
            build: "test".into(),
            instance_id: 1,
        };
        Registry::new(None, None).serve(server, &hello).unwrap();
    });
    let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
    assert_ne!(
        ServerHello::decode(kind, &body).unwrap().features & control::FEAT_REMOTE_FS,
        0
    );
    let mut hello = krill_proto::daemon::client_hello(ipc::ClientRole::App, "test");
    hello.features = FEAT_CONTROL;
    client.write_all(&hello.encode().unwrap()).unwrap();
    for request in [
        RemoteFsRequest::Stat {
            path: b"/reserved".to_vec(),
        },
        RemoteFsRequest::WriteAtomic {
            path: b"/reserved".to_vec(),
            bytes: b"blocked".to_vec(),
            expected: None,
            stage_id: 0,
            offset: 0,
            commit: true,
        },
        RemoteFsRequest::PortForward { port: 8080 },
    ] {
        client
            .write_all(&Request::RemoteFs(request).encode().unwrap())
            .unwrap();
        let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
        assert_eq!(
            Reply::decode(kind, &body).unwrap(),
            Reply::Failed(Failure::BadRequest)
        );
    }
    drop(client);
    thread.join().unwrap();
}

#[test]
fn negotiated_remote_fs_enforces_scope_and_observer_permissions() {
    use krill_proto::os::ffi::OsStrExt as _;
    use krill_proto::remote_fs::{RemoteFsReply, RemoteFsRequest, WireWriteOutcome};
    let dir = std::env::temp_dir().join(format!("registry-remote-fs-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("document.txt");
    fs::write(&path, b"original").unwrap();
    let raw = path.as_os_str().as_bytes().to_vec();
    let stat = RemoteFsRequest::Stat { path: raw.clone() };
    let write = RemoteFsRequest::WriteAtomic {
        path: raw.clone(),
        bytes: b"updated".to_vec(),
        expected: None,
        stage_id: 0,
        offset: 0,
        commit: true,
    };
    let reg = Registry::new(None, None);
    {
        // 세션 피어는 전체 권한이므로 계보를 확인하지 못한 피어만 거부된다.
        let scope = Scope::Restricted;
        for request in [stat.clone(), write.clone()] {
            assert_eq!(
                reg.handle(
                    &Peer { pid: None, scope },
                    Request::RemoteFs(request),
                    &mut HashMap::new()
                ),
                Reply::Failed(Failure::Denied)
            );
        }
    }
    for observer in [true, false] {
        let (mut client, server) = UnixStream::pair().unwrap();
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        let thread = std::thread::spawn(move || {
            let hello = ServerHello {
                proto_min: ipc::PROTO_MIN,
                proto_max: ipc::PROTO_MAX,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            };
            Registry::new(None, None)
                .serve_mobile(server, &hello)
                .unwrap();
        });
        let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
        ServerHello::decode(kind, &body).unwrap();
        let mut hello = krill_proto::daemon::client_hello(ipc::ClientRole::App, "test");
        hello.features = FEAT_CONTROL | control::FEAT_REMOTE_FS | FEAT_ROLES;
        client.write_all(&hello.encode().unwrap()).unwrap();
        if observer {
            client
                .write_all(&roles::Request::Set(Role::Observer).encode().unwrap())
                .unwrap();
            let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
            assert_eq!(Ack::decode(kind, &body).unwrap(), Ack::Applied);
        }
        client
            .write_all(&Request::RemoteFs(stat.clone()).encode().unwrap())
            .unwrap();
        let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
        assert!(
            matches!(Reply::decode(kind, &body).unwrap(), Reply::RemoteFs(RemoteFsReply::Stat(Ok(s))) if s.is_file)
        );
        client
            .write_all(&Request::RemoteFs(write.clone()).encode().unwrap())
            .unwrap();
        let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
        let reply = Reply::decode(kind, &body).unwrap();
        if observer {
            assert_eq!(reply, Reply::Failed(Failure::Denied));
            assert_eq!(fs::read(&path).unwrap(), b"original");
            client
                .write_all(
                    &Request::RemoteFs(RemoteFsRequest::PortForward { port: 8080 })
                        .encode()
                        .unwrap(),
                )
                .unwrap();
            let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
            assert_eq!(
                Reply::decode(kind, &body).unwrap(),
                Reply::Failed(Failure::Denied)
            );
        } else {
            assert!(matches!(
                reply,
                Reply::RemoteFs(RemoteFsReply::Written(WireWriteOutcome::Saved(_)))
            ));
            assert_eq!(fs::read(&path).unwrap(), b"updated");
        }
        drop(client);
        thread.join().unwrap();
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn explicit_close_marks_session_closed_and_blocks_cold_or_resume_resurrection() {
    use crate::holder::link::Link;
    use krill_proto::holder::{FromHolder, ToHolder, VERSION};
    use krill_proto::os::net::UnixStream;
    use std::io::Write as _;

    let dir = std::env::temp_dir().join(format!("close-blocks-resume-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();

    let (krilld_end, holder_end) = UnixStream::pair().unwrap();
    let mut holder_link = Link::new(OwnedFd::from(holder_end));
    for m in [
        FromHolder::Hello {
            version: VERSION,
            holder_pid: 1,
            inbox: false,
        },
        FromHolder::Ready,
    ] {
        holder_link.send(&m.encode().unwrap(), &[]).unwrap();
    }
    let (holder, link, kept, _) =
        crate::holder::Holder::connect(OwnedFd::from(krilld_end)).unwrap();

    let reg = Arc::new(Registry::new(Some((holder, kept)), Some(&dir)));
    let reg_for_reader = Arc::clone(&reg);
    let reader_worker = std::thread::spawn(move || {
        reg_for_reader.holder.as_ref().unwrap().run(link, |_, _| {});
    });
    let holder_worker = std::thread::spawn(move || {
        let pkt = holder_link.recv().unwrap().unwrap();
        match ToHolder::decode(pkt.frame()).unwrap() {
            ToHolder::Release { req, .. } | ToHolder::Terminate { req, .. } => {
                holder_link
                    .send(&FromHolder::Done { req }.encode().unwrap(), &[])
                    .unwrap();
            }
            other => panic!("unexpected holder request across Close/Resume: {other:?}"),
        }
    });

    let id = SessionId(42);
    let (master, mut pty_child) = UnixStream::pair().unwrap();
    let session = reg
        .start(id, OwnedFd::from(master), WinSize { cols: 80, rows: 24 })
        .unwrap();
    pty_child.write_all(b"closed session output\r\n").unwrap();
    drop(pty_child);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !session.is_closed() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    {
        let mut st = lock(&reg.state);
        st.sessions.insert(
            id,
            Entry {
                session,
                pid: 1234,
                cwd: dir.clone(),
                wrapped: false,
            },
        );
        st.exited.insert(id, 0);
    }

    reg.agents
        .remember(
            id,
            &control::AgentLaunch {
                profile: "codex".into(),
                permission: Permission::Manual,
            },
        )
        .unwrap();
    reg.on_exited(id, 0);
    assert!(
        reg.agents.has(id),
        "natural exit must preserve resume metadata"
    );
    let full = Peer {
        pid: None,
        scope: Scope::Full,
    };
    assert_eq!(
        reg.handle(&full, Request::Close { session: id }, &mut HashMap::new()),
        Reply::Closed
    );
    assert!(dir.join("sessions/42.noindex/closed").is_file());
    assert!(
        !reg.agents.has(id),
        "explicit close must forget launch metadata"
    );
    assert_eq!(
        reg.handle(&full, Request::Cold { session: id }, &mut HashMap::new()),
        Reply::Failed(Failure::NoSession)
    );
    assert_eq!(
        reg.handle(
            &full,
            Request::Resume {
                session: id,
                create: Create {
                    account: None,
                    program: Program::Login,
                    cwd: Vec::new(),
                    cols: 80,
                    rows: 24,
                },
            },
            &mut HashMap::new()
        ),
        Reply::Failed(Failure::NoSession)
    );

    drop(reg);
    holder_worker.join().unwrap();
    reader_worker.join().unwrap();

    // 데몬 재기동 뒤에도 디스크의 closed 표식이 남아 Cold/Resume 부활을 막는다.
    let reloaded = Registry::new(None, Some(&dir));
    assert_eq!(
        reloaded.handle(&full, Request::Cold { session: id }, &mut HashMap::new()),
        Reply::Failed(Failure::NoSession)
    );
    assert_eq!(
        reloaded.handle(
            &full,
            Request::Resume {
                session: id,
                create: Create {
                    account: None,
                    program: Program::Login,
                    cwd: Vec::new(),
                    cols: 80,
                    rows: 24,
                },
            },
            &mut HashMap::new()
        ),
        Reply::Failed(Failure::NoSession)
    );
    std::fs::remove_dir_all(dir).ok();
}

/// K-26: 앱이 목록에서 못 찾아도 살아 있는 PTY의 대화를 새 에이전트로 다시 띄우지 않는다.
#[test]
fn resume_refuses_a_kept_session_that_failed_to_register() {
    let reg = Registry::new(None, None);
    let full = Peer {
        pid: None,
        scope: Scope::Session(SessionId(7)),
    };
    let id = SessionId(46);
    lock(&reg.state).unregistered_kept.insert(id);
    let create = Create {
        account: None,
        program: Program::Login,
        cwd: Vec::new(),
        cols: 80,
        rows: 24,
    };
    assert_eq!(
        reg.handle(
            &full,
            Request::Resume {
                session: id,
                create,
            },
            &mut HashMap::new()
        ),
        Reply::Failed(Failure::BadRequest)
    );
}

#[test]
fn spawn_strips_workspace_suffix_and_falls_back_when_cwd_is_missing() {
    use crate::holder::link::Link;
    use krill_proto::holder::{FromHolder, ToHolder, VERSION};
    use krill_proto::os::net::UnixStream;
    use std::os::fd::AsFd as _;
    use std::os::unix::ffi::OsStrExt as _;

    // The fake holder has no OS process. Low fake PIDs can name real CI processes,
    // whose live cwd would override the initial fallback being tested here.
    const FIRST_FAKE_PID: u32 = u32::MAX - 1;
    const SECOND_FAKE_PID: u32 = u32::MAX;

    let dir = std::env::temp_dir().join(format!("mk-spawn-fallback-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let parent_dir = dir.join("workspace-parent");
    std::fs::create_dir_all(&parent_dir).unwrap();
    let missing_child = parent_dir.join("deleted-worktree");
    let polluted_cwd = format!(
        "{}::workspace:2de7222e-4069-4b91-bb07-3e05a9808a9f",
        parent_dir.display()
    );

    let (daemon_end, holder_end) = UnixStream::pair().unwrap();
    let mut holder_link = Link::new(OwnedFd::from(holder_end));
    for m in [
        FromHolder::Hello {
            version: VERSION,
            holder_pid: 1,
            inbox: false,
        },
        FromHolder::Ready,
    ] {
        holder_link.send(&m.encode().unwrap(), &[]).unwrap();
    }
    let (holder, link_for_reader, kept, _) =
        crate::holder::Holder::connect(OwnedFd::from(daemon_end)).unwrap();
    let reg = std::sync::Arc::new(Registry::new(Some((holder, kept)), Some(&dir)));
    let reg_reader = std::sync::Arc::clone(&reg);
    let reader_worker = std::thread::spawn(move || {
        reg_reader
            .holder
            .as_ref()
            .unwrap()
            .run(link_for_reader, |_, _| {});
    });

    let expected_parent = parent_dir.as_os_str().as_bytes().to_vec();
    let expected_missing = missing_child.as_os_str().as_bytes().to_vec();
    let holder_worker = std::thread::spawn(move || {
        // 1) ::workspace:<uuid> 오염 경로는 첫 Spawn 전에 정규 폴더로 벗겨진다.
        let pkt1 = holder_link.recv().unwrap().unwrap();
        let ToHolder::Spawn {
            req: req1,
            id: id1,
            cwd: cwd1,
            ..
        } = ToHolder::decode(pkt1.frame()).unwrap()
        else {
            panic!("expected first Spawn");
        };
        assert_eq!(cwd1, expected_parent);
        let (m1, p1) = UnixStream::pair().unwrap();
        holder_link
            .send(
                &FromHolder::Spawned {
                    req: req1,
                    id: id1,
                    pid: FIRST_FAKE_PID,
                }
                .encode()
                .unwrap(),
                &[m1.as_fd()],
            )
            .unwrap();

        // 2) 삭제된 하위 폴더가 ENOENT를 내면 존재하는 상위 폴더(parent_dir)로 즉시 재시도한다.
        let pkt2 = holder_link.recv().unwrap().unwrap();
        let ToHolder::Spawn {
            req: req2,
            cwd: cwd2,
            ..
        } = ToHolder::decode(pkt2.frame()).unwrap()
        else {
            panic!("expected second Spawn");
        };
        assert_eq!(cwd2, expected_missing);
        holder_link
            .send(
                &FromHolder::Failed {
                    req: req2,
                    errno: libc::ENOENT,
                }
                .encode()
                .unwrap(),
                &[],
            )
            .unwrap();

        let pkt3 = holder_link.recv().unwrap().unwrap();
        let ToHolder::Spawn {
            req: req3,
            id: id3,
            cwd: cwd3,
            ..
        } = ToHolder::decode(pkt3.frame()).unwrap()
        else {
            panic!("expected retry Spawn");
        };
        assert_eq!(cwd3, expected_parent);
        let (m3, p3) = UnixStream::pair().unwrap();
        holder_link
            .send(
                &FromHolder::Spawned {
                    req: req3,
                    id: id3,
                    pid: SECOND_FAKE_PID,
                }
                .encode()
                .unwrap(),
                &[m3.as_fd()],
            )
            .unwrap();
        [(m1, p1), (m3, p3)]
    });

    let full = Peer {
        pid: None,
        scope: Scope::Full,
    };
    let r1 = reg.handle(
        &full,
        Request::Create(Create {
            account: None,
            program: Program::Login,
            cwd: polluted_cwd.into_bytes(),
            cols: 80,
            rows: 24,
        }),
        &mut HashMap::new(),
    );
    assert!(
        matches!(
            r1,
            Reply::Created {
                pid: FIRST_FAKE_PID,
                ..
            }
        ),
        "{r1:?}"
    );

    let r2 = reg.handle(
        &full,
        Request::Create(Create {
            account: None,
            program: Program::Login,
            cwd: missing_child.as_os_str().as_bytes().to_vec(),
            cols: 80,
            rows: 24,
        }),
        &mut HashMap::new(),
    );
    let Reply::Created {
        session: s2,
        pid: SECOND_FAKE_PID,
    } = r2
    else {
        panic!("expected Created on fallback retry, got {r2:?}");
    };
    assert_eq!(
        reg.session_cwd(s2)
            .and_then(|p| std::fs::canonicalize(p).ok()),
        std::fs::canonicalize(&parent_dir).ok()
    );

    drop(reg);
    holder_worker.join().unwrap();
    reader_worker.join().unwrap();
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn close_succeeds_when_exited_races_with_failed_terminate_and_preserves_inflight_closing() {
    use krill_holder::link::Link;
    use krill_proto::holder::{FromHolder, VERSION};
    use krill_proto::os::net::UnixStream;

    let reservation_dir = std::env::temp_dir().join(format!(
        "krill-reservation-close_succeeds_w-{}",
        std::process::id()
    ));
    fs::remove_dir_all(&reservation_dir).ok();
    fs::create_dir_all(&reservation_dir).unwrap();

    let (daemon_end, holder_end) = UnixStream::pair().unwrap();
    let mut holder_link = Link::new(OwnedFd::from(holder_end));
    for m in [
        FromHolder::Hello {
            version: VERSION,
            holder_pid: 1,
            inbox: false,
        },
        FromHolder::Ready,
    ] {
        holder_link.send(&m.encode().unwrap(), &[]).unwrap();
    }
    let (holder, link_for_reader, _, _) = Holder::connect(OwnedFd::from(daemon_end)).unwrap();
    let (m1, _p1) = UnixStream::pair().unwrap();
    let (m2, _p2) = UnixStream::pair().unwrap();
    let s1 = SessionId(11);
    let s2 = SessionId(12);
    let reg = Arc::new(Registry::new(
        Some((
            holder,
            vec![
                Kept {
                    id: s1,
                    pid: 101,
                    status: None,
                    size: None,
                    master: OwnedFd::from(m1),
                },
                Kept {
                    id: s2,
                    pid: 102,
                    status: None,
                    size: None,
                    master: OwnedFd::from(m2),
                },
            ],
        )),
        Some(&reservation_dir),
    ));
    let reg_reader = Arc::clone(&reg);
    let reader_worker = std::thread::spawn(move || {
        reg_reader
            .holder
            .as_ref()
            .unwrap()
            .run(link_for_reader, |id, status| {
                reg_reader.on_exited(id, status);
            });
    });

    let full = Peer {
        pid: None,
        scope: Scope::Full,
    };

    // 1) Terminate 왕복 도중 세션이 이미 종료되어 holder가 오류(예: Windows conhost 종료 뒤 errno=5)를 돌려줘도,
    //    그사이 exited가 기록됐으면 Release·정리 후 Closed로 끝난다.
    let reg_exited = Arc::clone(&reg);
    let holder_worker = std::thread::spawn(move || {
        let pkt1 = holder_link.recv().unwrap().unwrap();
        let ToHolder::Terminate { req: req1, id: id1 } = ToHolder::decode(pkt1.frame()).unwrap()
        else {
            panic!("expected first Terminate");
        };
        assert_eq!(id1, s1);
        reg_exited.on_exited(s1, 0);
        // on_exited가 notify로 보낸 Release를 읽는다.
        let rel1 = holder_link.recv().unwrap().unwrap();
        let ToHolder::Release {
            req: rel_req1,
            id: rel_id1,
        } = ToHolder::decode(rel1.frame()).unwrap()
        else {
            panic!("expected Release from on_exited");
        };
        assert_eq!(rel_id1, s1);
        holder_link
            .send(&FromHolder::Done { req: rel_req1 }.encode().unwrap(), &[])
            .unwrap();
        holder_link
            .send(
                &FromHolder::Failed {
                    req: req1,
                    errno: 5,
                }
                .encode()
                .unwrap(),
                &[],
            )
            .unwrap();

        // 2) 이미 closing 중인 세션(s2)에 중복 Close가 들어와 실패하더라도 기존 closing 표시는 지우지 않는다.
        let pkt2 = holder_link.recv().unwrap().unwrap();
        let ToHolder::Terminate { req: req2, id: id2 } = ToHolder::decode(pkt2.frame()).unwrap()
        else {
            panic!("expected second Terminate");
        };
        assert_eq!(id2, s2);
        holder_link
            .send(
                &FromHolder::Failed {
                    req: req2,
                    errno: 5,
                }
                .encode()
                .unwrap(),
                &[],
            )
            .unwrap();
        // 뒤이어 s2가 실제로 종료되면 on_exited가 Release를 보낸다.
        let rel3 = holder_link.recv().unwrap().unwrap();
        let ToHolder::Release {
            req: rel_req3,
            id: rel_id3,
        } = ToHolder::decode(rel3.frame()).unwrap()
        else {
            panic!("expected Release for s2");
        };
        assert_eq!(rel_id3, s2);
        holder_link
            .send(&FromHolder::Done { req: rel_req3 }.encode().unwrap(), &[])
            .unwrap();
    });

    assert_eq!(
        reg.handle(&full, Request::Close { session: s1 }, &mut HashMap::new()),
        Reply::Closed
    );
    assert!(!lock(&reg.state).sessions.contains_key(&s1));

    lock(&reg.state).closing.insert(s2);
    assert_eq!(
        reg.handle(&full, Request::Close { session: s2 }, &mut HashMap::new()),
        Reply::Failed(Failure::Os(5))
    );
    assert!(
        lock(&reg.state).closing.contains(&s2),
        "duplicate failed close must not clear existing closing mark"
    );
    reg.on_exited(s2, 0);
    assert!(!lock(&reg.state).sessions.contains_key(&s2));

    drop(reg);
    holder_worker.join().unwrap();
    reader_worker.join().unwrap();
    fs::remove_dir_all(reservation_dir).unwrap();
}

#[test]
fn maybe_rename_from_hook_records_every_prompt_turn_while_preserving_first_title() {
    let dir = std::env::temp_dir().join(format!("hook-prompts-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    let reg = Registry::new(None, Some(&dir));
    let id = SessionId(77);

    reg.maybe_rename_from_hook(
        id,
        br#"{"hook_event_name":"UserPromptSubmit","prompt":"Fix auth token expiry bug"}"#,
        hook::EventId {
            pid: 1,
            unix_ns: status::now_ns(),
        },
    );
    reg.maybe_rename_from_hook(
        id,
        br#"{"hook_event_name":"UserPromptSubmit","prompt":"Add regression test for expired cookie"}"#,
        hook::EventId { pid: 1, unix_ns: status::now_ns() },
    );
    reg.maybe_rename_from_hook(
        id,
        br#"{"hook_event_name":"UserPromptSubmit","prompt":"ok proceed"}"#,
        hook::EventId {
            pid: 1,
            unix_ns: status::now_ns(),
        },
    );

    let titles = krill_proto::git::load_session_auto_titles(&dir);
    assert_eq!(
        titles.get(&id).map(String::as_str),
        Some("fix-auth-token-expiry-bug"),
        "first prompt auto-title must remain intact across subsequent turns"
    );

    let histories = krill_proto::git::load_session_prompt_histories(&dir);
    let hist = histories.get(&id).expect("prompt history must be recorded");
    assert_eq!(hist.total_turns, 3);
    assert_eq!(hist.turns.len(), 3);
    assert_eq!(
        hist.display_last_prompt().as_deref(),
        Some("Add regression test for expired cookie (→ ok proceed)")
    );
    assert_eq!(
        hist.previous_turn().map(|t| (t.turn, t.text.as_str())),
        Some((1, "Fix auth token expiry bug"))
    );

    fs::remove_dir_all(&dir).ok();
}

/// foundation-02: 1MiB 프레임을 넘는 스냅샷(활성 task 12개 × 100KB)은 EOF가 아니라 명시 오류로 답하고
/// 연결은 살아 있으며, 페이지 스냅샷은 같은 연결에서 디스크와 같은 저장소를 무손실로 돌려준다. 기능을
/// 협상하지 않은(N-1) 피어의 페이지 요청은 `BadRequest`다.
#[test]
fn oversized_orchestration_snapshot_answers_explicitly_and_pages_losslessly() {
    use krill_proto::orchestration::{
        FEAT_ORCH_SNAPSHOT_PAGE, FRAME_LIMIT_ERROR, OrchAction, OrchResponse, OrchestrationStore,
    };
    let dir = std::env::temp_dir().join(format!("krill-orch-paged-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    let mut store = OrchestrationStore::default();
    let run = store
        .create_run("verify_core independent synthetic snapshot", None)
        .unwrap();
    for i in 0..12_u8 {
        let description = String::from_utf8(vec![b'A' + i; 100_000]).unwrap();
        store
            .create_task(&run.id, &format!("fixture-{i}"), &description, vec![])
            .unwrap();
    }
    store.save(&dir).unwrap();
    assert!(fs::metadata(dir.join("orchestration.json")).unwrap().len() > 1 << 20);
    let serve = |features: u64| {
        let (mut client, server) = UnixStream::pair().unwrap();
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(10)))
            .unwrap();
        let dir = dir.clone();
        let thread = std::thread::spawn(move || {
            let hello = ServerHello {
                proto_min: ipc::PROTO_MIN,
                proto_max: ipc::PROTO_MAX,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            };
            Registry::new(None, Some(&dir))
                .serve(server, &hello)
                .unwrap();
        });
        let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
        ServerHello::decode(kind, &body).unwrap();
        let mut hello = krill_proto::daemon::client_hello(ipc::ClientRole::Cli, "test");
        hello.features = features;
        client.write_all(&hello.encode().unwrap()).unwrap();
        (client, thread)
    };
    let request = |client: &mut UnixStream, action: OrchAction| -> Reply {
        client
            .write_all(&Request::Orchestration(action).encode().unwrap())
            .unwrap();
        let (kind, body) = ipc::read_frame(client)
            .unwrap()
            .expect("daemon closed the stream instead of replying");
        Reply::decode(kind, &body).unwrap()
    };

    let (mut client, thread) = serve(ipc::FEATURES);
    // 구 CLI 경로: 단일 프레임 SnapshotV2는 EOF 대신 명시 오류이고 연결은 살아 있다.
    match request(&mut client, OrchAction::SnapshotV2) {
        Reply::Orchestration(OrchResponse::Error(msg)) => {
            assert!(msg.contains(FRAME_LIMIT_ERROR), "{msg}");
        }
        other => panic!("{other:?}"),
    }
    // 새 CLI 경로: 같은 연결에서 페이지로 읽어 디스크와 같다.
    let fetched = OrchestrationStore::fetch_paged(|generation, offset| {
        match request(&mut client, OrchAction::SnapshotPage { generation, offset }) {
            Reply::Orchestration(response) => Ok(response),
            other => Err(io::Error::other(format!("{other:?}"))),
        }
    })
    .unwrap();
    assert_eq!(fetched, OrchestrationStore::load(&dir).unwrap());
    assert_eq!(fetched.tasks.len(), 12);
    assert!(fetched.tasks.iter().all(|t| t.description.len() == 100_000));
    let check = OrchAction::CheckMessages {
        recipient: Some("nobody".into()),
        types: vec![],
        unread_only: true,
        ack: false,
        wait_ms: 0,
        run_id: None,
        delivery_id: None,
    };
    assert!(matches!(
        request(&mut client, check),
        Reply::Orchestration(OrchResponse::Delivery { delivery: None, messages }) if messages.is_empty()
    ));
    drop(client);
    thread.join().unwrap();

    let (mut old, thread) = serve(ipc::FEATURES & !FEAT_ORCH_SNAPSHOT_PAGE);
    let page = OrchAction::SnapshotPage {
        generation: None,
        offset: 0,
    };
    assert_eq!(request(&mut old, page), Reply::Failed(Failure::BadRequest));
    drop(old);
    thread.join().unwrap();
    fs::remove_dir_all(dir).ok();
}

#[cfg(windows)]
#[test]
fn spawn_cwd_uses_shell_compatible_paths_without_requiring_them_to_exist() {
    for (input, expected) in [
        (r"\\?\C:\Users\한글 QA\project", r"C:\Users\한글 QA\project"),
        (r"\\?\UNC\server\share\project", r"\\server\share\project"),
        (r"C:\Users\한글 QA\project", r"C:\Users\한글 QA\project"),
        (r"\\?\C:\special.\project", r"\\?\C:\special.\project"),
        (r"\\?\C:\special \project", r"\\?\C:\special \project"),
        (r"\\?\C:\CON\project", r"\\?\C:\CON\project"),
        (r"\\.\pipe\krill", r"\\.\pipe\krill"),
        (
            r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\",
            r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\",
        ),
    ] {
        let mut cwd = input.as_bytes().to_vec();
        sanitize_spawn_cwd(&mut cwd);
        assert_eq!(cwd, expected.as_bytes(), "{input}");
    }
}

#[cfg(windows)]
#[test]
fn spawn_cwd_preserves_long_verbatim_paths() {
    let path = format!(r"\\?\C:\{}", "long-directory\\".repeat(30));
    let mut cwd = path.as_bytes().to_vec();
    sanitize_spawn_cwd(&mut cwd);
    assert_eq!(cwd, path.as_bytes());
}

#[test]
fn worktree_refs_are_read_only_but_enforce_scope_and_negotiation() {
    let request = Request::WorktreeRefs {
        repo: b"/reserved".to_vec(),
    };
    assert!(read_only(&request));
    let registry = Registry::new(None, None);
    assert_eq!(
        registry.handle(
            &Peer {
                pid: None,
                scope: Scope::Restricted
            },
            request.clone(),
            &mut HashMap::new()
        ),
        Reply::Failed(Failure::Denied)
    );
    // Verified session peers share the same owner permissions as external shells.
    assert!(matches!(
        registry.handle(
            &Peer {
                pid: None,
                scope: Scope::Session(SessionId(999))
            },
            request.clone(),
            &mut HashMap::new()
        ),
        Reply::WorktreeFailed(_)
    ));
    let (mut client, server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(std::time::Duration::from_secs(3)))
        .unwrap();
    let thread = std::thread::spawn(move || {
        let hello = ServerHello {
            proto_min: ipc::PROTO_MIN,
            proto_max: ipc::PROTO_MAX,
            features: ipc::FEATURES,
            build: "test".into(),
            instance_id: 1,
        };
        Registry::new(None, None).serve(server, &hello).unwrap();
    });
    ipc::read_frame(&mut client).unwrap().unwrap();
    let mut hello = krill_proto::daemon::client_hello(ipc::ClientRole::App, "test");
    hello.features = FEAT_CONTROL;
    client.write_all(&hello.encode().unwrap()).unwrap();
    client.write_all(&request.encode().unwrap()).unwrap();
    let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
    assert_eq!(
        Reply::decode(kind, &body).unwrap(),
        Reply::Failed(Failure::BadRequest)
    );
    // Legacy clients remain usable on the same connection after the feature-gated rejection.
    client.write_all(&Request::List.encode().unwrap()).unwrap();
    let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
    assert_eq!(Reply::decode(kind, &body).unwrap(), Reply::Sessions(vec![]));
    drop(client);
    thread.join().unwrap();
}

#[test]
fn negotiated_worktree_refs_allow_observers_and_preserve_sessions() {
    use krill_proto::os::ffi::OsStrExt as _;
    let dir = PathBuf::from("/tmp").join(format!("registry-refs-observer-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(&dir)
            .status()
            .unwrap()
            .success()
    );
    let (mut client, server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(std::time::Duration::from_secs(8)))
        .unwrap();
    let thread = std::thread::spawn(move || {
        let hello = ServerHello {
            proto_min: ipc::PROTO_MIN,
            proto_max: ipc::PROTO_MAX,
            features: ipc::FEATURES,
            build: "test".into(),
            instance_id: 1,
        };
        Registry::new(None, None)
            .serve_mobile(server, &hello)
            .unwrap();
    });
    ipc::read_frame(&mut client).unwrap().unwrap();
    let mut hello = krill_proto::daemon::client_hello(ipc::ClientRole::App, "test");
    hello.features = FEAT_CONTROL | control::FEAT_WORKTREE_REFS | FEAT_ROLES;
    client.write_all(&hello.encode().unwrap()).unwrap();
    client
        .write_all(&roles::Request::Set(Role::Observer).encode().unwrap())
        .unwrap();
    let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
    assert_eq!(Ack::decode(kind, &body).unwrap(), Ack::Applied);
    client
        .write_all(
            &Request::WorktreeRefs {
                repo: dir.as_os_str().as_bytes().to_vec(),
            }
            .encode()
            .unwrap(),
        )
        .unwrap();
    let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
    assert_eq!(
        Reply::decode(kind, &body).unwrap(),
        Reply::WorktreeRefs(vec![])
    );
    client.write_all(&Request::List.encode().unwrap()).unwrap();
    let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
    assert_eq!(Reply::decode(kind, &body).unwrap(), Reply::Sessions(vec![]));
    drop(client);
    thread.join().unwrap();
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn wrapper_argv_is_recognized_only_for_agent_launches() {
    let agent = [
        "/bin/zsh", "-l", "-i", "-c", "script", "mk-agent", "hint", "claude",
    ];
    assert!(is_wrapper_argv(&agent));
    assert!(!is_wrapper_argv(&["/bin/zsh", "-l"]));
    assert!(!is_wrapper_argv(&[
        "/bin/sh", "-c", "x", "y", "z", "mk-agent"
    ]));
}

#[cfg(unix)]
struct FakeHolderGuard {
    stop: Arc<std::sync::atomic::AtomicBool>,
    holder_worker: Option<std::thread::JoinHandle<()>>,
    reader_worker: Option<std::thread::JoinHandle<()>>,
    /// 가짜 holder가 받은 세션 요청과 루프를 끝낸 이유.
    events: Arc<Mutex<Vec<String>>>,
}

#[cfg(unix)]
impl FakeHolderGuard {
    /// 세션 PTY가 EOF로 닫힌 이유를 가린다: holder 요청(Terminate·Release)인지, 링크가 끊겨
    /// 가짜 holder가 모든 PTY를 놓았는지, 둘 다 아닌지.
    fn diagnose(&self) -> String {
        let alive =
            |w: &Option<std::thread::JoinHandle<()>>| w.as_ref().is_some_and(|h| !h.is_finished());
        format!(
            "holder_events={:?} fake_holder_alive={} holder_reader_alive={}",
            lock(&self.events),
            alive(&self.holder_worker),
            alive(&self.reader_worker),
        )
    }
}

#[cfg(unix)]
impl Drop for FakeHolderGuard {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(worker) = self.holder_worker.take() {
            worker.join().ok();
        }
        if let Some(worker) = self.reader_worker.take() {
            worker.join().ok();
        }
    }
}

#[cfg(unix)]
fn fake_holder_registry(
    dir: Option<&Path>,
) -> (
    Arc<Registry>,
    Arc<std::sync::atomic::AtomicUsize>,
    FakeHolderGuard,
) {
    use crate::holder::link::Link;
    use krill_proto::holder::{FromHolder, ToHolder, VERSION};
    use krill_proto::os::net::UnixStream;
    use std::os::fd::AsFd as _;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let (krilld_end, holder_end) = UnixStream::pair().unwrap();
    holder_end
        .set_read_timeout(Some(Duration::from_millis(25)))
        .unwrap();
    let holder_link = Link::new(OwnedFd::from(holder_end));
    for m in [
        FromHolder::Hello {
            version: VERSION,
            holder_pid: 1,
            inbox: false,
        },
        FromHolder::Ready,
    ] {
        holder_link.send(&m.encode().unwrap(), &[]).unwrap();
    }
    let (holder, link, kept, _) =
        crate::holder::Holder::connect(OwnedFd::from(krilld_end)).unwrap();
    let reg = Arc::new(Registry::new(Some((holder, kept)), dir));
    let reg_for_reader = Arc::clone(&reg);
    let reader_worker = std::thread::spawn(move || {
        reg_for_reader.run_holder(link);
    });
    let spawn_calls = Arc::new(AtomicUsize::new(0));
    let spawn_calls_bg = Arc::clone(&spawn_calls);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let events = Arc::new(Mutex::new(Vec::new()));
    let events_bg = Arc::clone(&events);
    let holder_worker = std::thread::spawn(move || {
        let mut holder_link = holder_link;
        let mut sessions: HashMap<SessionId, (UnixStream, UnixStream)> = HashMap::new();
        while !stop_bg.load(Ordering::SeqCst) {
            let pkt = match holder_link.recv() {
                Ok(Some(pkt)) => pkt,
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
                Ok(None) => {
                    lock(&events_bg).push("exit eof".to_owned());
                    break;
                }
                Err(e) => {
                    lock(&events_bg).push(format!("exit {e}"));
                    break;
                }
            };
            let msg = ToHolder::decode(pkt.frame()).unwrap();
            let seen = match &msg {
                ToHolder::Spawn { id, .. } => Some(("Spawn", id.0)),
                ToHolder::Terminate { id, .. } => Some(("Terminate", id.0)),
                ToHolder::Kill { id, .. } => Some(("Kill", id.0)),
                ToHolder::Release { id, .. } => Some(("Release", id.0)),
                _ => None,
            };
            if let Some((kind, id)) = seen {
                lock(&events_bg).push(format!("{kind} {id}"));
            }
            match msg {
                ToHolder::Spawn { req, id, .. } => {
                    spawn_calls_bg.fetch_add(1, Ordering::SeqCst);
                    let (master, child) = UnixStream::pair().unwrap();
                    holder_link
                        .send(
                            &FromHolder::Spawned {
                                req,
                                id,
                                pid: u32::MAX,
                            }
                            .encode()
                            .unwrap(),
                            &[master.as_fd()],
                        )
                        .unwrap();
                    // Keep `master` alongside `child` until Terminate/Kill/Release (mirroring
                    // real `krill-holder`): on macOS XNU, closing an `AF_UNIX` socket while it is
                    // still in flight in `SCM_RIGHTS` lets `unp_gc()` disconnect it (`POLLIN |
                    // POLLHUP` EOF) even while `child` stays open.
                    sessions.insert(id, (master, child));
                }
                ToHolder::Terminate { req, id } | ToHolder::Kill { req, id, .. } => {
                    sessions.remove(&id);
                    holder_link
                        .send(&FromHolder::Done { req }.encode().unwrap(), &[])
                        .unwrap();
                    holder_link
                        .send(&FromHolder::Exited { id, status: 0 }.encode().unwrap(), &[])
                        .unwrap();
                }
                ToHolder::Release { req, id } => {
                    sessions.remove(&id);
                    holder_link
                        .send(&FromHolder::Done { req }.encode().unwrap(), &[])
                        .unwrap();
                }
                _ => {}
            }
        }
    });
    let guard = FakeHolderGuard {
        stop,
        holder_worker: Some(holder_worker),
        reader_worker: Some(reader_worker),
        events,
    };
    (reg, spawn_calls, guard)
}

#[cfg(unix)]
#[test]
fn explicit_close_tombstone_survives_zero_segment_gc_and_store_clear() {
    use std::os::unix::ffi::OsStrExt as _;

    let dir = std::env::temp_dir().join(format!("close-tombstone-gc-clear-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();

    let (reg, _, guard_first) = fake_holder_registry(Some(&dir));
    let full = Peer {
        pid: None,
        scope: Scope::Full,
    };
    let create = Create {
        account: None,
        program: Program::Login,
        cwd: dir.as_os_str().as_bytes().to_vec(),
        cols: 80,
        rows: 24,
    };

    let Reply::Created {
        session: session_a, ..
    } = reg.handle(&full, Request::Create(create.clone()), &mut HashMap::new())
    else {
        panic!("expected Created for session A");
    };
    assert_eq!(
        reg.handle(
            &full,
            Request::Close { session: session_a },
            &mut HashMap::new()
        ),
        Reply::Closed
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    while !lock(&reg.state).sessions.is_empty() {
        assert!(Instant::now() < deadline, "session A should be removed");
        std::thread::sleep(Duration::from_millis(10));
    }
    reg.store
        .as_ref()
        .unwrap()
        .gc(&[], SystemTime::now() + Duration::from_hours(720))
        .unwrap();

    let Reply::Created {
        session: session_b, ..
    } = reg.handle(&full, Request::Create(create.clone()), &mut HashMap::new())
    else {
        panic!("expected Created for session B");
    };
    assert_eq!(
        reg.handle(
            &full,
            Request::Close { session: session_b },
            &mut HashMap::new()
        ),
        Reply::Closed
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    while !lock(&reg.state).sessions.is_empty() {
        assert!(Instant::now() < deadline, "session B should be removed");
        std::thread::sleep(Duration::from_millis(10));
    }
    reg.store.as_ref().unwrap().clear().unwrap();

    drop(reg);
    drop(guard_first);

    let (reloaded, _, _guard_reloaded) = fake_holder_registry(Some(&dir));
    assert!(
        matches!(
            reloaded.handle(
                &full,
                Request::Resume {
                    session: SessionId(999),
                    create: create.clone(),
                },
                &mut HashMap::new(),
            ),
            Reply::Resumed { .. }
        ),
        "unclosed session must resume on reloaded registry with live holder"
    );
    for closed_id in [session_a, session_b] {
        assert_eq!(
            reloaded.handle(
                &full,
                Request::Cold { session: closed_id },
                &mut HashMap::new()
            ),
            Reply::Failed(Failure::NoSession),
            "closed session {closed_id:?} must reject Cold after reload"
        );
        assert_eq!(
            reloaded.handle(
                &full,
                Request::Resume {
                    session: closed_id,
                    create: create.clone(),
                },
                &mut HashMap::new(),
            ),
            Reply::Failed(Failure::NoSession),
            "closed session {closed_id:?} must reject Resume after gc/clear and reload"
        );
    }

    drop(reloaded);
    std::fs::remove_dir_all(dir).ok();
}

#[cfg(unix)]
fn screen_row(screen: &krill_proto::screen::Screen, row: usize) -> String {
    screen.rows[row]
        .iter()
        .filter(|c| !c.flags.contains(krill_proto::screen::Flags::SPACER))
        .map(|c| c.ch)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

#[cfg(unix)]
#[test]
fn kept_session_restart_hidden_tab_preserves_size_without_overprint_or_clipped_rows() {
    use krill_holder::link::Link;
    use krill_proto::holder::{FromHolder, VERSION};
    use std::io::Write;
    use std::os::fd::AsFd;

    let dir = std::env::temp_dir().join(format!("krill-kept-hidden-size-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();

    let id = SessionId(77);
    let size = WinSize {
        cols: 160,
        rows: 45,
    };
    let store = Store::open(&dir, Limits::default()).unwrap();
    let mut rec = store.recorder(id, size).unwrap();
    rec.append_at(b"boot\r\n", Instant::now());
    rec.seal();
    drop(rec);
    drop(store);

    let (daemon_end, holder_end) = UnixStream::pair().unwrap();
    let (master, mut writer) = UnixStream::pair().unwrap();
    let holder_link = Link::new(OwnedFd::from(holder_end));
    holder_link
        .send(
            &FromHolder::Hello {
                version: VERSION,
                holder_pid: 1,
                inbox: false,
            }
            .encode()
            .unwrap(),
            &[],
        )
        .unwrap();
    holder_link
        .send(
            &FromHolder::Session {
                id,
                pid: 1,
                status: None,
                size: None,
            }
            .encode()
            .unwrap(),
            &[master.as_fd()],
        )
        .unwrap();
    holder_link
        .send(&FromHolder::Ready.encode().unwrap(), &[])
        .unwrap();

    let (holder, _reader, kept, _) = Holder::connect(OwnedFd::from(daemon_end)).unwrap();
    // Only after receipt: macOS can disconnect a socket whose last reference is in flight.
    drop(master);
    let reg = Registry::new(Some((holder, kept)), Some(&dir));
    let tap = lock(&reg.state).sessions.get(&id).unwrap().session.tap();

    let update = "\x1b[2J\x1b[Hh1\r\nh2\r\nh3\r\nh4\r\n• Added D:\\OneTabStorage\\Artifacts\\session-supervision-20261103\\storage-owner-r2252\\report.md\r\n\x1b[6;6H1\x1b[2C# 저장 공간 후속 확인 결과\x1b[40;1Hstatus-row-40";
    writer.write_all(update.as_bytes()).unwrap();
    let expected_end = 6 + update.len() as u64;
    tap.wait_timeout(Duration::from_secs(5), |p| {
        p.end >= expected_end || p.closed
    });

    let screen = tap.capture().0;
    drop(writer);
    drop(reg);
    fs::remove_dir_all(&dir).ok();

    assert_eq!(
        (
            screen.cols,
            screen.lines,
            screen_row(&screen, 4).as_str(),
            screen_row(&screen, 5).as_str(),
            screen.rows.get(39).map(|_| screen_row(&screen, 39)),
        ),
        (
            160,
            45,
            "• Added D:\\OneTabStorage\\Artifacts\\session-supervision-20261103\\storage-owner-r2252\\report.md",
            "     1  # 저장 공간 후속 확인 결과",
            Some(String::from("status-row-40")),
        )
    );
}

#[cfg(unix)]
#[test]
fn unregistered_kept_session_rejects_resume_and_cold_without_spawning() {
    use std::os::unix::ffi::OsStrExt as _;
    use std::sync::atomic::Ordering;

    let dir = std::env::temp_dir().join(format!("unregistered-kept-guard-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();

    let (reg, spawn_calls, _guard_holder) = fake_holder_registry(Some(&dir));
    let kept_id = SessionId(77);
    lock(&reg.state).unregistered_kept.insert(kept_id);

    let full = Peer {
        pid: None,
        scope: Scope::Full,
    };
    let create = Create {
        account: None,
        program: Program::Login,
        cwd: dir.as_os_str().as_bytes().to_vec(),
        cols: 80,
        rows: 24,
    };
    assert_eq!(
        reg.handle(
            &full,
            Request::Resume {
                session: kept_id,
                create,
            },
            &mut HashMap::new(),
        ),
        Reply::Failed(Failure::BadRequest)
    );
    assert_eq!(
        reg.handle(
            &full,
            Request::Cold { session: kept_id },
            &mut HashMap::new()
        ),
        Reply::Failed(Failure::BadRequest)
    );
    assert_eq!(spawn_calls.load(Ordering::SeqCst), 0);

    drop(reg);
    std::fs::remove_dir_all(dir).ok();
}

#[cfg(unix)]
#[test]
fn kept_session_restart_active_tab_does_not_reflow_into_two_columns() {
    use krill_holder::link::Link;
    use krill_proto::holder::{FromHolder, VERSION};
    use std::io::Write;
    use std::os::fd::AsFd;

    let dir = std::env::temp_dir().join(format!("krill-kept-active-reflow-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();

    let id = SessionId(78);
    let size = WinSize {
        cols: 160,
        rows: 45,
    };
    let store = Store::open(&dir, Limits::default()).unwrap();
    let mut rec = store.recorder(id, size).unwrap();
    rec.append_at(b"boot\r\n", Instant::now());
    rec.seal();
    drop(rec);
    drop(store);

    let (daemon_end, holder_end) = UnixStream::pair().unwrap();
    let (master, mut writer) = UnixStream::pair().unwrap();
    let holder_link = Link::new(OwnedFd::from(holder_end));
    holder_link
        .send(
            &FromHolder::Hello {
                version: VERSION,
                holder_pid: 1,
                inbox: false,
            }
            .encode()
            .unwrap(),
            &[],
        )
        .unwrap();
    holder_link
        .send(
            &FromHolder::Session {
                id,
                pid: 1,
                status: None,
                size: None,
            }
            .encode()
            .unwrap(),
            &[master.as_fd()],
        )
        .unwrap();
    holder_link
        .send(&FromHolder::Ready.encode().unwrap(), &[])
        .unwrap();

    let (holder, _reader, kept, _) = Holder::connect(OwnedFd::from(daemon_end)).unwrap();
    // Only after receipt: macOS can disconnect a socket whose last reference is in flight.
    drop(master);
    let reg = Registry::new(Some((holder, kept)), Some(&dir));
    let tap = lock(&reg.state).sessions.get(&id).unwrap().session.tap();

    let update = format!(
        "\x1b[2J\x1b[1;1H• 기존{}\x1b[2;1H  작업들에게{}\x1b[3;1H\x1b[48;5;238m> 크릴 연결됐어/\x1b[K\x1b[0m\r\n",
        " ".repeat(154),
        " ".repeat(148),
    );
    writer.write_all(update.as_bytes()).unwrap();
    let expected_end = 6 + update.len() as u64;
    tap.wait_timeout(Duration::from_secs(5), |p| {
        p.end >= expected_end || p.closed
    });
    let restarted_screen = tap.capture().0;
    let restarted_size = WinSize {
        cols: restarted_screen.cols,
        rows: restarted_screen.lines,
    };
    drop(writer);
    tap.wait_timeout(Duration::from_secs(5), |p| p.closed);
    drop(reg);

    let pty = rustix_openpty::openpty(None, None).unwrap();
    let store = Store::open(&dir, Limits::default()).unwrap();
    let session = Session::start(
        id,
        pty.controller,
        restarted_size,
        Arc::new(Appearance::load(PathBuf::new())),
        Some(store.recorder(id, size).unwrap()),
    )
    .unwrap();
    session
        .tap()
        .wait_timeout(Duration::from_secs(5), |p| p.revision >= 1 || p.closed);
    session.tap().resize(size).unwrap();
    let screen = session.tap().capture().0;
    drop(pty.user);
    session.wait().unwrap();
    fs::remove_dir_all(&dir).ok();

    assert_eq!(
        (
            screen.cols,
            screen.lines,
            screen_row(&screen, 0).as_str(),
            screen_row(&screen, 1).as_str(),
            screen_row(&screen, 2).as_str(),
        ),
        (160, 45, "• 기존", "  작업들에게", "> 크릴 연결됐어/")
    );
}

#[cfg(unix)]
#[test]
fn kept_quiet_session_wire_size_prevents_two_column_reflow() {
    use krill_holder::link::Link;
    use krill_proto::holder::{FromHolder, VERSION};
    use std::io::Write;
    use std::os::fd::AsFd;

    let dir = std::env::temp_dir().join(format!("krill-kept-quiet-wire-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();

    let id = SessionId(79);
    let size = WinSize {
        cols: 160,
        rows: 45,
    };

    let (daemon_end, holder_end) = UnixStream::pair().unwrap();
    let (master, mut writer) = UnixStream::pair().unwrap();
    let holder_link = Link::new(OwnedFd::from(holder_end));
    holder_link
        .send(
            &FromHolder::Hello {
                version: VERSION,
                holder_pid: 1,
                inbox: false,
            }
            .encode()
            .unwrap(),
            &[],
        )
        .unwrap();
    holder_link
        .send(
            &FromHolder::Session {
                id,
                pid: 1,
                status: None,
                size: Some(size),
            }
            .encode()
            .unwrap(),
            &[master.as_fd()],
        )
        .unwrap();
    holder_link
        .send(&FromHolder::Ready.encode().unwrap(), &[])
        .unwrap();

    let (holder, _reader, kept, _) = Holder::connect(OwnedFd::from(daemon_end)).unwrap();
    // Only after receipt: macOS can disconnect a socket whose last reference is in flight.
    drop(master);
    let reg = Registry::new(Some((holder, kept)), Some(&dir));
    let tap = lock(&reg.state).sessions.get(&id).unwrap().session.tap();

    let update = format!(
        "\x1b[2J\x1b[1;1H• 기존{}\x1b[2;1H  작업들에게{}\x1b[3;1H\x1b[48;5;238m> 크릴 연결됐어/\x1b[K\x1b[0m\r\n",
        " ".repeat(154),
        " ".repeat(148),
    );
    writer.write_all(update.as_bytes()).unwrap();
    let expected_end = update.len() as u64;
    tap.wait_timeout(Duration::from_secs(5), |p| {
        p.end >= expected_end || p.closed
    });
    let live_screen = tap.capture().0;
    let restarted_size = WinSize {
        cols: live_screen.cols,
        rows: live_screen.lines,
    };
    drop(writer);
    tap.wait_timeout(Duration::from_secs(5), |p| p.closed);
    drop(reg);

    let pty = rustix_openpty::openpty(None, None).unwrap();
    let store = Store::open(&dir, Limits::default()).unwrap();
    let session = Session::start(
        id,
        pty.controller,
        restarted_size,
        Arc::new(Appearance::load(PathBuf::new())),
        Some(store.recorder(id, size).unwrap()),
    )
    .unwrap();
    session
        .tap()
        .wait_timeout(Duration::from_secs(5), |p| p.revision >= 1 || p.closed);
    session.tap().resize(size).unwrap();
    let replayed_screen = session.tap().capture().0;
    drop(pty.user);
    session.wait().unwrap();
    fs::remove_dir_all(&dir).ok();

    for screen in [live_screen, replayed_screen] {
        assert_eq!(
            (
                screen.cols,
                screen.lines,
                screen_row(&screen, 0).as_str(),
                screen_row(&screen, 1).as_str(),
                screen_row(&screen, 2).as_str(),
            ),
            (160, 45, "• 기존", "  작업들에게", "> 크릴 연결됐어/")
        );
    }
}

#[test]
fn kept_session_size_reconciles_only_when_holder_size_diverges() {
    use krill_proto::screen::{MAX_COLS, MAX_LINES};

    let size = WinSize {
        cols: 160,
        rows: 45,
    };
    assert_eq!(kept_session_size(None, Some(size), None), (size, false));
    assert_eq!(kept_session_size(None, None, Some(size)), (size, true));
    assert_eq!(
        kept_session_size(
            None,
            Some(WinSize {
                cols: 9999,
                rows: 9999,
            }),
            None,
        ),
        (
            WinSize {
                cols: MAX_COLS,
                rows: MAX_LINES,
            },
            true,
        )
    );
}

/// 셸 보고(OSC 7·9;9)도 프로세스 cwd도 없는 세션(Windows `krill new --cwd X -- powershell.exe`)은
/// krilld를 바꿔도 띄운 디렉터리를 잃지 않는다.
#[test]
fn kept_session_without_shell_reports_keeps_launch_cwd_after_daemon_restart() {
    use krill_proto::holder::{FromHolder, VERSION};
    use krill_proto::os::net::UnixStream;

    let dir = std::env::temp_dir().join(format!("krill-launch-cwd-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    let work = dir.join("project");
    fs::create_dir_all(&work).unwrap();
    let work = krill_proto::os::canonicalize(&work).unwrap();
    let id = SessionId(7);
    {
        let reg = Registry::new(None, Some(&dir));
        let store = reg.store.as_ref().unwrap();
        // 녹화기를 연 세션처럼 기록 디렉터리가 있어야 남긴다.
        drop(store.recorder(id, WinSize { cols: 80, rows: 24 }).unwrap());
        store.remember_cwd(id, &work);
    }

    let (krilld_end, mut holder_end) = UnixStream::pair().unwrap();
    for m in [
        FromHolder::Hello {
            version: VERSION,
            holder_pid: 1,
            inbox: false,
        },
        FromHolder::Ready,
    ] {
        holder_end.write_all(&m.encode().unwrap()).unwrap();
    }
    let (holder, _link, _, _) = Holder::connect(OwnedFd::from(krilld_end)).unwrap();
    let (master, _pty) = UnixStream::pair().unwrap();
    let kept = Kept {
        id,
        // 없는 pid: 프로세스 cwd를 못 읽는 Windows와 같다.
        pid: u32::MAX - 1,
        status: None,
        size: None,
        master: OwnedFd::from(master),
    };
    let reg = Registry::new(Some((holder, vec![kept])), Some(&dir));
    assert_eq!(reg.session_cwd(id), Some(work));
    drop(reg);
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn input_sent_after_the_agent_exits_is_not_a_prompt_turn() {
    let dir = std::env::temp_dir().join(format!("krill-ended-turn-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    let reg = Registry::new(None, Some(&dir));
    let id = SessionId(78);
    let (master, _terminal) = UnixStream::pair().unwrap();
    let session = Session::start(
        id,
        OwnedFd::from(master),
        WinSize { cols: 80, rows: 24 },
        Arc::clone(&reg.look),
        None,
    )
    .unwrap();
    lock(&reg.state).sessions.insert(
        id,
        Entry {
            session,
            pid: 0,
            cwd: dir.clone(),
            wrapped: false,
        },
    );
    let peer = Peer {
        pid: None,
        scope: Scope::Session(id),
    };
    let send = |text: &str| {
        let request = Request::SendInput {
            session: id,
            bytes: text.as_bytes().to_vec(),
            submit: true,
            wait_submit: false,
        };
        reg.handle(&peer, request, &mut HashMap::new());
    };
    let started = HookEvent {
        id: hook::EventId {
            pid: 1,
            unix_ns: status::now_ns(),
        },
        agent: "claude".into(),
        ppid: 1,
        input: hook::Input::Complete,
        payload: br#"{"hook_event_name":"SessionStart","source":"startup"}"#.to_vec(),
    };
    reg.with_status(id, |s| s.hook(&[(id, &started)]))
        .unwrap()
        .unwrap();

    send("fix the bug");
    reg.with_status(id, |s| s.exited(id));
    send("codex");

    let history = krill_proto::git::load_session_prompt_histories(&dir)
        .remove(&id)
        .expect("the running agent's prompt is recorded");
    drop(reg);
    fs::remove_dir_all(&dir).ok();
    assert_eq!(history.total_turns, 1);
    assert_eq!(history.turns[0].text, "fix the bug");
}

#[cfg(unix)]
#[test]
fn agent_exit_hides_its_prompts_from_the_next_agent() {
    let dir = std::env::temp_dir().join(format!("krill-agent-exit-prompts-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    let reg = Registry::new(None, Some(&dir));
    let id = SessionId(79);
    let (master, _terminal) = UnixStream::pair().unwrap();
    let session = Session::start(
        id,
        OwnedFd::from(master),
        WinSize { cols: 80, rows: 24 },
        Arc::clone(&reg.look),
        None,
    )
    .unwrap();
    lock(&reg.state).sessions.insert(
        id,
        Entry {
            session,
            pid: 0,
            cwd: dir.clone(),
            wrapped: false,
        },
    );
    krill_proto::git::record_session_prompt(&dir, id, "fix the bug", status::now_ns()).unwrap();

    reg.agent_exited(id);

    let histories = krill_proto::git::load_session_prompt_histories(&dir);
    let state = reg.status.get(id).state;
    drop(reg);
    fs::remove_dir_all(&dir).ok();
    assert_eq!(state, control::AgentState::Exited);
    assert!(!histories.contains_key(&id), "{histories:?}");
}

#[test]
fn session_list_hides_an_unconfirmed_account_replacement() {
    let reg = Registry::new(None, None);
    let mut writers = Vec::new();
    for id in [SessionId(51), SessionId(52)] {
        let (master, writer) = UnixStream::pair().unwrap();
        let session = Session::start(
            id,
            OwnedFd::from(master),
            WinSize { cols: 80, rows: 24 },
            Arc::clone(&reg.look),
            None,
        )
        .unwrap();
        lock(&reg.state).sessions.insert(
            id,
            Entry {
                session,
                pid: 0,
                cwd: PathBuf::new(),
                wrapped: false,
            },
        );
        writers.push(writer);
    }
    let peer = Peer {
        pid: None,
        scope: Scope::Session(SessionId(51)),
    };
    let listed = |reg: &Registry| match reg.list(&peer) {
        Reply::Sessions(list) => list.into_iter().map(|i| i.session).collect::<Vec<_>>(),
        _ => panic!("expected session list"),
    };
    lock(&reg.account_replacements).insert(SessionId(52));
    assert_eq!(listed(&reg), [SessionId(51)]);
    lock(&reg.account_replacements).remove(&SessionId(52));
    assert_eq!(listed(&reg), [SessionId(51), SessionId(52)]);
}

#[test]
fn check_messages_wait_timeout_keeps_legacy_and_unidentified_ack_wire_shape() {
    use krill_proto::orchestration::{OrchAction, OrchResponse, OrchestrationStore};

    let dir =
        std::env::temp_dir().join(format!("krill-check-timeout-shape-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    OrchestrationStore::default().save(&dir).unwrap();
    let reg = Registry::new(None, Some(&dir));
    let peer = Peer {
        pid: None,
        scope: Scope::Full,
    };

    // Legacy CheckMessages timing out must still reply with Messages(vec![]).
    let legacy = reg.orchestration(
        &peer,
        OrchAction::CheckMessagesLegacy {
            recipient: Some("nobody".into()),
            types: vec![],
            unread_only: true,
            ack: false,
            wait_ms: 5,
        },
    );
    assert!(
        matches!(
            legacy,
            Ok(Reply::Orchestration(OrchResponse::Messages(ref m))) if m.is_empty()
        ),
        "expected empty Messages for legacy timeout, got {legacy:?}"
    );

    // CheckMessages with ack=true and delivery_id=None timing out must also reply with Messages(vec![]).
    let ack_without_id = reg.orchestration(
        &peer,
        OrchAction::CheckMessages {
            recipient: Some("nobody".into()),
            types: vec![],
            unread_only: true,
            ack: true,
            wait_ms: 5,
            run_id: None,
            delivery_id: None,
        },
    );
    assert!(
        matches!(
            ack_without_id,
            Ok(Reply::Orchestration(OrchResponse::Messages(ref m))) if m.is_empty()
        ),
        "expected empty Messages for ack without delivery_id timeout, got {ack_without_id:?}"
    );

    drop(reg);
    fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn spawn_holder_failure_cleans_up_staged_settings_and_launch_record() {
    let dir = std::env::temp_dir().join(format!("krill-spawn-cleanup-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    let (reg, _, guard) = fake_holder_registry(Some(&dir));
    let sid = SessionId(19);
    let settings =
        crate::agent::claude::Settings::create(&dir, Path::new("/usr/bin/true"), sid, None)
            .unwrap();
    assert!(settings.path.is_file());
    reg.agents
        .remember_session(
            sid,
            &control::AgentLaunch {
                profile: "claude".into(),
                permission: Permission::Manual,
            },
            Some("sid-19".into()),
            Vec::new(),
            None,
        )
        .unwrap();
    assert!(dir.join("agent-launches/19.json").is_file());

    // Stop the fake holder so spawn_holder fails on closed IPC channel.
    drop(guard);
    let holder = reg.holder.as_ref().unwrap();
    let res = reg.spawn_holder(
        holder,
        sid,
        vec![b"/usr/bin/true".to_vec()],
        vec![],
        dir.to_string_lossy().as_bytes().to_vec(),
        80,
        24,
    );
    assert_eq!(res, Err(Failure::NoHolder));
    assert!(
        !settings.path.exists(),
        "claude-settings should be discarded on spawn_holder failure"
    );
    assert!(
        !dir.join("agent-launches/19.json").exists(),
        "agent-launches/19.json should be forgotten on spawn_holder failure"
    );

    drop(reg);
    fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn bots_watcher_mask_observer_audit_oversized_and_auto_boot() {
    use krill_proto::bots::{BotRpcRequest, BotRpcResponse, CreateBotParams};
    use krill_proto::ipc::{self, FEAT_BOTS, PROTO_MAX, PROTO_MIN, ServerHello};
    use krill_proto::roles::{self, FEAT_ROLES, Role};
    use krill_proto::screen::Msg as _;

    // 1. oversized_reply maps Reply::Bot to BotRpcResponse::Error instead of EMSGSIZE.
    let err_reply = oversized_reply(&Reply::Bot(BotRpcResponse::Ok), 20_000_000);
    assert!(matches!(err_reply, Reply::Bot(BotRpcResponse::Error(_))));

    let dir = std::env::temp_dir().join(format!("krill-bots-reg-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();

    // 2. Observer Request::Bot mutation records `deny op=bots` in audit.log, and standalone FEAT_BOTS works without FEAT_CONTROL.
    let reg = Arc::new(Registry::new(None, Some(&dir)));
    reg.bind_self_arc();

    let hello = ServerHello {
        proto_min: PROTO_MIN,
        proto_max: PROTO_MAX,
        features: FEAT_CONTROL | FEAT_BOTS | FEAT_ROLES,
        build: "test".into(),
        instance_id: 1,
    };

    // Standalone FEAT_BOTS-only client (must not be treated as watch-only!).
    let (mut bots_only_client, bots_only_server) = UnixStream::pair().unwrap();
    bots_only_client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let reg_b = Arc::clone(&reg);
    let h_b = hello.clone();
    let srv_b = std::thread::spawn(move || reg_b.serve(bots_only_server, &h_b));
    let _ = ipc::read_frame(&mut bots_only_client).unwrap().unwrap();
    let mut hello_bots = krill_proto::daemon::client_hello(ipc::ClientRole::Cli, "bots-only");
    hello_bots.features = FEAT_BOTS;
    bots_only_client
        .write_all(&hello_bots.encode().unwrap())
        .unwrap();
    bots_only_client
        .write_all(&BotRpcRequest::ListBots.encode().unwrap())
        .unwrap();
    let (k, body) = ipc::read_frame(&mut bots_only_client).unwrap().unwrap();
    assert_eq!(k, krill_proto::bots::BOT_REPLY);
    assert!(matches!(
        BotRpcResponse::decode(k, &body).unwrap(),
        BotRpcResponse::Bots(ref list) if list.is_empty()
    ));
    drop(bots_only_client);
    srv_b.join().ok();

    // Observer write denial writes audit `op=bots`.
    let (mut obs_client, obs_server) = UnixStream::pair().unwrap();
    obs_client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let reg_o = Arc::clone(&reg);
    let h_o = hello;
    let srv_o = std::thread::spawn(move || reg_o.serve(obs_server, &h_o));
    let _ = ipc::read_frame(&mut obs_client).unwrap().unwrap();
    let mut hello_ctrl = krill_proto::daemon::client_hello(ipc::ClientRole::App, "obs-bots");
    hello_ctrl.features = FEAT_CONTROL | FEAT_BOTS | FEAT_ROLES;
    obs_client.write_all(&hello_ctrl.encode().unwrap()).unwrap();
    obs_client
        .write_all(&roles::Request::Set(Role::Observer).encode().unwrap())
        .unwrap();
    let _ = ipc::read_frame(&mut obs_client).unwrap().unwrap();

    let create_req = Request::Bot(BotRpcRequest::CreateBot(Box::new(CreateBotParams {
        name: "Denied Bot".into(),
        agent_id: "claude".into(),
        description: String::new(),
        emoji: None,
        avatar: None,
        model: None,
        effort: None,
        permission_mode: None,
        workspace: None,
        template_id: None,
        initial_soul: None,
        can_orchestrate_bots: None,
    })));
    obs_client.write_all(&create_req.encode().unwrap()).unwrap();
    let (k, body) = ipc::read_frame(&mut obs_client).unwrap().unwrap();
    assert!(matches!(
        Reply::decode(k, &body).unwrap(),
        Reply::Failed(Failure::Denied)
    ));
    drop(obs_client);
    srv_o.join().ok();

    let audit = fs::read_to_string(dir.join("audit.log")).unwrap();
    assert!(audit.contains("deny op=bots "), "{audit}");

    // 3. Create a bot on disk so bots.json exists, then verify fresh Registry auto-boots BotsManager on bind_self_arc!
    let created = reg
        .bots()
        .unwrap()
        .store()
        .create_bot(
            CreateBotParams {
                name: "Auto Boot Bot".into(),
                agent_id: "claude".into(),
                description: String::new(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            },
            1_000,
        )
        .unwrap();
    assert!(!created.id.as_str().is_empty());
    if let Some(b) = reg.bots_if_initialized() {
        b.shutdown();
    }
    drop(reg);

    let reg2 = Arc::new(Registry::new(None, Some(&dir)));
    reg2.bind_self_arc();
    let deadline = Instant::now() + Duration::from_secs(3);
    while reg2.bots_if_initialized().is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        reg2.bots_if_initialized().is_some(),
        "BotsManager should auto-boot when bots.json exists"
    );
    if let Some(b) = reg2.bots_if_initialized() {
        b.shutdown();
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn resuming_dormant_bot_session_after_reboot_rebinds_and_preserves_bot_identity() {
    use krill_proto::bots::{BotRpcRequest, BotRpcResponse, CreateBotParams, ExternalSource};
    use std::os::unix::ffi::OsStrExt as _;

    let dir = std::env::temp_dir().join(format!("bot-reboot-resume-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    let bots_root = dir.join("bots");
    fs::create_dir_all(&bots_root).unwrap();
    fs::create_dir_all(dir.join("agent-launches")).unwrap();

    // 1. Create a bot and persist a pre-reboot runtime binding + external link + launch file.
    let store = crate::bots::store::BotStore::new(bots_root.clone());
    let bot = store
        .create_bot(
            CreateBotParams {
                name: "크릴".to_owned(),
                agent_id: "claude".to_owned(),
                description: "Reboot test bot".to_owned(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            },
            1_700_000_000_000,
        )
        .unwrap();
    let bot_home = store.bot_home(&bot);
    fs::create_dir_all(&bot_home).unwrap();
    let old_sid = SessionId(41_800);
    let link = store
        .lookup_or_create_link(
            &bot.id,
            ExternalSource::Slack,
            Some("T1"),
            "C1",
            Some("ts1"),
            krill_proto::bots::ActsFor::Owner,
            1_700_000_000_500,
        )
        .unwrap();
    store
        .bind_link_session(&link.id, old_sid, 1_700_000_000_600)
        .unwrap();

    fs::write(
        dir.join(format!("agent-launches/{}.json", old_sid.0)),
        serde_json::json!({
            "profile": "claude",
            "permission": "yolo",
            "session_id": "22222222-2222-2222-2222-222222222222",
            "cwd": bot_home.as_os_str().as_bytes(),
            "hibernation_blocked": false,
            "bot_instructions": "You are 크릴, a bot that runs in Krill.",
            "launched_at": 1_700_000_001_u64
        })
        .to_string(),
    )
    .unwrap();

    fs::write(
        bots_root.join("runtime-bindings.json"),
        serde_json::json!([{
            "session_id": old_sid.0,
            "bot_id": bot.id.as_str(),
            "link_id": link.id,
            "chat_offset": 7,
            "pid": 54321,
            "label": "크릴",
            "created_at_ms": 1_700_000_001_000_u64,
            "owner_turn_pending": true,
            "last_prompt": "before reboot",
            "group_key": null,
            "turn_seq": 3,
            "active_turn_seq": 3
        }])
        .to_string(),
    )
    .unwrap();

    // 2. Cold post-reboot Registry with fake holder (0 kept live PTYs).
    let (reg, _, holder) = fake_holder_registry(Some(&dir));
    reg.bind_self_arc();

    // Even before Request::Resume runs, ListBotSessions must preserve the dormant session.
    let full = Peer {
        pid: None,
        scope: Scope::Full,
    };
    let listed = reg.handle(
        &full,
        Request::Bot(BotRpcRequest::ListBotSessions {
            bot_id: Some(bot.id.clone()),
        }),
        &mut HashMap::new(),
    );
    let Reply::Bot(BotRpcResponse::BotSessions(before_sessions)) = listed else {
        panic!("expected BotSessions before resume, got {listed:?}");
    };
    assert_eq!(before_sessions.len(), 1);
    assert_eq!(before_sessions[0].session_id, old_sid);
    assert!(!before_sessions[0].live);
    assert!(!before_sessions[0].working);

    // 3. Desktop app resumes the cold pane via Request::Resume.
    let create = Create {
        account: None,
        program: Program::Login,
        cwd: bot_home.as_os_str().as_bytes().to_vec(),
        cols: 80,
        rows: 24,
    };
    let resumed = reg.handle(
        &full,
        Request::Resume {
            session: old_sid,
            create,
        },
        &mut HashMap::new(),
    );
    let Reply::Resumed {
        session: new_sid, ..
    } = resumed
    else {
        panic!("expected Resumed reply, got {resumed:?}");
    };
    assert_ne!(new_sid, old_sid);

    // 4. BotRuntime & runtime-bindings.json must now point to new_sid (live: true), and the
    //    external conversation link must be updated to new_sid.
    let listed_after = reg.handle(
        &full,
        Request::Bot(BotRpcRequest::ListBotSessions {
            bot_id: Some(bot.id.clone()),
        }),
        &mut HashMap::new(),
    );
    let Reply::Bot(BotRpcResponse::BotSessions(after_sessions)) = listed_after else {
        panic!("expected BotSessions after resume, got {listed_after:?}");
    };
    assert_eq!(after_sessions.len(), 1);
    assert_eq!(after_sessions[0].session_id, new_sid);
    // `live` folds three conditions. Name the one that broke: this has failed only on
    // macos-15 CI and has not reproduced locally under load.
    if !after_sessions[0].live {
        let agent_state = reg.status.get(new_sid).state;
        let (exited, closed, detail) = {
            let st = lock(&reg.state);
            (
                st.exited.get(&new_sid).copied(),
                st.sessions.get(&new_sid).map(|e| e.session.is_closed()),
                st.sessions
                    .get(&new_sid)
                    .map(|e| e.session.diagnose_close()),
            )
        };
        panic!(
            "resumed session not live: exited={exited:?} closed={closed:?} detail={detail:?} agent={agent_state:?} {}",
            holder.diagnose()
        );
    }
    assert_eq!(
        after_sessions[0].link_id.as_deref(),
        Some(link.id.as_str()),
        "external link_id must survive reboot resume"
    );

    let bindings_raw = fs::read_to_string(bots_root.join("runtime-bindings.json")).unwrap();
    assert!(
        bindings_raw.contains(&new_sid.0.to_string()),
        "runtime-bindings.json must persist rebound new_sid: {bindings_raw}"
    );
    assert!(
        !bindings_raw.contains(&old_sid.0.to_string()),
        "runtime-bindings.json must retire old_sid after rebind: {bindings_raw}"
    );

    let updated_link = store.get_link(&link.id).unwrap().unwrap();
    assert_eq!(updated_link.session_id, Some(new_sid));

    // 5. Verify self-healing adoption: wipe runtime-bindings.json and simulate krilld restart
    //    where the live session's agent-launch still carries bot_instructions.
    fs::write(bots_root.join("runtime-bindings.json"), b"[]").unwrap();
    let fresh_rt = crate::bots::runtime::BotRuntime::with_root(bots_root.clone());
    let adopted = fresh_rt.rehydrate_from_disk(&store, &reg);
    assert_eq!(
        adopted, 1,
        "orphaned live bot session must self-heal on rehydrate"
    );
    assert_eq!(fresh_rt.bot_for_session(new_sid), Some(bot.id.clone()));

    if let Some(b) = reg.bots_if_initialized() {
        b.shutdown();
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn restricted_peer_cannot_create_sessions_or_bypass_enforced_signing_policy() {
    let dir = std::env::temp_dir().join(format!(
        "krill-dc15-restricted-create-sign-{}",
        std::process::id()
    ));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join(scope::SIGNING_POLICY_FILE),
        "require_signed = true\n",
    )
    .unwrap();
    let reg = Registry::new(None, Some(&dir));
    let mut clients = HashMap::new();
    let mut restricted = Peer {
        pid: Some(4242),
        scope: Scope::Restricted,
    };

    for program in [
        Program::Login,
        Program::Custom {
            program: b"/bin/sh".to_vec(),
            args: vec![b"-c".to_vec(), b"true".to_vec()],
        },
        Program::Agent {
            id: "claude".into(),
        },
        Program::Agent {
            id: "fork:s1".into(),
        },
    ] {
        let req = Request::Create(Create {
            program,
            cwd: b"/tmp".to_vec(),
            cols: 80,
            rows: 24,
            account: None,
        });
        assert_eq!(
            reg.handle(&restricted, req, &mut clients),
            Reply::Failed(Failure::Denied)
        );
    }

    assert!(
        reg.gate_connection_signing(&mut restricted, || None),
        "Scope::Restricted must be rejected when peer-signing.toml is enforced"
    );

    let audit = fs::read_to_string(dir.join("audit.log")).unwrap();
    assert!(
        audit.contains("deny op=create target=0 peer_pid=4242 scope=restricted"),
        "{audit}"
    );
    assert!(
        audit.contains("deny op=peer-sign target=0 peer_pid=4242 scope=restricted"),
        "{audit}"
    );
    drop(reg);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn discover_hook_identity_skips_exited_sessions_without_resurrecting_binding() {
    let dir = std::env::temp_dir().join(format!(
        "krill-dc21-hook-discovery-exited-{}",
        std::process::id()
    ));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    let home = dir.join("home");
    fs::create_dir_all(&home).unwrap();
    let reg = Registry::new(None, Some(&dir));
    let id = SessionId(701);
    reg.agents
        .remember_session(
            id,
            &control::AgentLaunch {
                profile: "claude".into(),
                permission: Permission::Manual,
            },
            None,
            b"/tmp".to_vec(),
            None,
        )
        .unwrap();
    let (master, _peer_end) = UnixStream::pair().unwrap();
    let session = Session::start(
        id,
        OwnedFd::from(master),
        WinSize { cols: 80, rows: 24 },
        Arc::clone(&reg.look),
        None,
    )
    .unwrap();
    {
        let mut st = lock(&reg.state);
        st.sessions.insert(
            id,
            Entry {
                session,
                pid: std::process::id(),
                cwd: PathBuf::from("/tmp"),
                wrapped: false,
            },
        );
        st.exited.insert(id, 0);
    }
    let event = HookEvent {
        id: hook::EventId {
            pid: std::process::id(),
            unix_ns: status::now_ns(),
        },
        agent: "claude".into(),
        ppid: std::process::id(),
        input: hook::Input::Complete,
        payload: br#"{"hook_event_name":"Stop"}"#.to_vec(),
    };
    reg.discover_hook_identity_in(&home, id, &event);
    let stored = reg.agents.stored(id).unwrap().unwrap();
    assert_eq!(stored.session_id, None);
    assert_eq!(stored.transcript_path, None);
    drop(reg);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn check_messages_v2_all_ack_returns_delivery_for_newly_acked_and_messages_for_history() {
    use krill_proto::orchestration::{
        MessageType, OrchAction, OrchResponse, OrchestrationStore, SendParams,
    };

    let dir = std::env::temp_dir().join(format!("krill-r2d02-all-ack-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    let run = OrchestrationStore::mutate(&dir, |s| s.create_run("r2d02", None)).unwrap();
    let reg = Registry::new(None, Some(&dir));
    let peer = Peer {
        pid: None,
        scope: Scope::Full,
    };

    let Reply::Orchestration(OrchResponse::Dispatch(disp1)) = reg
        .orchestration(
            &peer,
            OrchAction::StartWorker {
                run_id: run.id.clone(),
                task_id: None,
                worker_name: "worker-1".into(),
                agent: "claude".into(),
                session_id: Some(101),
                cwd: "/tmp".into(),
                prompt: "work-1".into(),
                depth: 1,
                max_depth: 2,
            },
        )
        .unwrap()
    else {
        panic!("expected Dispatch response for worker-1");
    };
    let Reply::Orchestration(OrchResponse::Dispatch(disp2)) = reg
        .orchestration(
            &peer,
            OrchAction::StartWorker {
                run_id: run.id.clone(),
                task_id: None,
                worker_name: "worker-2".into(),
                agent: "claude".into(),
                session_id: Some(102),
                cwd: "/tmp".into(),
                prompt: "work-2".into(),
                depth: 1,
                max_depth: 2,
            },
        )
        .unwrap()
    else {
        panic!("expected Dispatch response for worker-2");
    };

    let sent = reg
        .orchestration(
            &peer,
            OrchAction::SendMessage(SendParams {
                from: "worker-1".into(),
                to: "coordinator".into(),
                msg_type: MessageType::WorkerDone,
                task_id: None,
                dispatch_id: Some(disp1.id),
                run_id: Some(run.id.clone()),
                summary: "finished".into(),
                body: "ok".into(),
                outcome: Some("succeeded".into()),
                reply_to: None,
            }),
        )
        .unwrap();
    assert!(
        matches!(sent, Reply::Orchestration(OrchResponse::Messages(ref m)) if m.len() == 1),
        "expected SendMessage to succeed, got {sent:?}"
    );

    // First --all --ack acknowledges the unread message and must preserve Some(delivery).
    let first = reg
        .orchestration(
            &peer,
            OrchAction::CheckMessages {
                recipient: Some("coordinator".into()),
                types: vec![],
                unread_only: false,
                ack: true,
                wait_ms: 0,
                run_id: None,
                delivery_id: None,
            },
        )
        .unwrap();
    let Reply::Orchestration(OrchResponse::Delivery {
        delivery: Some(delivery),
        messages,
    }) = first
    else {
        panic!("expected Delivery with Some(delivery) for newly acked --all --ack, got {first:?}");
    };
    assert!(delivery.acked);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].summary, "finished");

    // Second --all --ack returns only already-acked history (delivery = None) as Messages.
    let second = reg
        .orchestration(
            &peer,
            OrchAction::CheckMessages {
                recipient: Some("coordinator".into()),
                types: vec![],
                unread_only: false,
                ack: true,
                wait_ms: 0,
                run_id: None,
                delivery_id: None,
            },
        )
        .unwrap();
    let Reply::Orchestration(OrchResponse::Messages(history)) = second else {
        panic!("expected Messages for already-acked history with delivery=None, got {second:?}");
    };
    assert_eq!(history.len(), 1);

    // Legacy CheckMessagesLegacy always returns Messages even when unread mail is delivered.
    let legacy_sent = reg
        .orchestration(
            &peer,
            OrchAction::SendMessage(SendParams {
                from: "worker-2".into(),
                to: "coordinator".into(),
                msg_type: MessageType::WorkerDone,
                task_id: None,
                dispatch_id: Some(disp2.id),
                run_id: Some(run.id),
                summary: "legacy".into(),
                body: "ok".into(),
                outcome: Some("succeeded".into()),
                reply_to: None,
            }),
        )
        .unwrap();
    assert!(
        matches!(legacy_sent, Reply::Orchestration(OrchResponse::Messages(ref m)) if m.len() == 1),
        "expected legacy SendMessage to succeed, got {legacy_sent:?}"
    );
    let legacy = reg
        .orchestration(
            &peer,
            OrchAction::CheckMessagesLegacy {
                recipient: Some("coordinator".into()),
                types: vec![],
                unread_only: true,
                ack: true,
                wait_ms: 0,
            },
        )
        .unwrap();
    assert!(matches!(
        legacy,
        Reply::Orchestration(OrchResponse::Messages(ref m)) if m.len() == 1
    ));

    drop(reg);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn strip_bracketed_paste_end_removes_nested_escape_sequences_to_fixed_point() {
    for payload in [
        b"hello \x1b[201~world".as_slice(),
        b"\x1b[\x1b[201~201~\r/cmd",
        b"\x1b[\x1b[\x1b[201~201~201~injected",
        b"a\x1b[2\x1b[201~01~b",
    ] {
        let mut framed = Vec::new();
        framed.extend_from_slice(b"\x1b[200~");
        Registry::strip_bracketed_paste_end(payload, &mut framed);
        let body = &framed[6..];
        assert!(
            !body.windows(6).any(|w| w == b"\x1b[201~"),
            "stripped paste body still contains ESC[201~: {:?}",
            String::from_utf8_lossy(body)
        );
    }
    let mut nested = Vec::new();
    Registry::strip_bracketed_paste_end(b"\x1b[\x1b[201~201~\r/cmd", &mut nested);
    assert_eq!(nested, b"\r/cmd");
}

#[test]
fn clear_chat_session_stops_chat_poll_resurrection_and_binds_new_agy_conversation() {
    let dir = std::env::temp_dir().join(format!(
        "krill-registry-chat-clear-agy-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let state_dir = dir.join("state");
    let agy_home = dir.join("agy-profile");
    let work_cwd = dir.join("bot-7-work");
    fs::create_dir_all(&state_dir).unwrap();
    fs::create_dir_all(&work_cwd).unwrap();

    let old_id = "conv-old-clear-1111";
    let old_logs = agy_home
        .join(".gemini/antigravity-cli/brain")
        .join(old_id)
        .join(".system_generated/logs");
    fs::create_dir_all(&old_logs).unwrap();
    let old_transcript = old_logs.join("transcript_full.jsonl");
    fs::write(
        &old_transcript,
        format!(
            "{{\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\",\"cwd\":{},\"content\":\"old question\"}}\n",
            serde_json::to_string(&work_cwd.to_string_lossy()).unwrap()
        ),
    )
    .unwrap();

    let reg = Registry::new(None, Some(&state_dir));
    let session = SessionId(77);
    reg.agents
        .remember_session(
            session,
            &krill_proto::control::AgentLaunch {
                profile: "agy".into(),
                permission: krill_proto::agent::Permission::Yolo,
            },
            Some(old_id.into()),
            work_cwd.to_string_lossy().as_bytes().to_vec(),
            Some(crate::agent::control::LaunchAccount {
                id: "my-agy".into(),
                env_key: "ANTIGRAVITY_CLI_HOME".into(),
                dir: agy_home.to_string_lossy().into_owned(),
            }),
        )
        .unwrap();
    reg.agents
        .bind_discovered_session(session, old_id, Some(&old_transcript));

    // Before `/clear`, chat_poll returns the old transcript items.
    let before = reg.chat_poll(session, 0);
    assert!(before.bound, "pre-clear session must be bound: {before:?}");
    assert_eq!(before.session_id, old_id);
    assert!(!before.items.is_empty());

    // Run `/clear`: daemon retires old conversation & clears session binding.
    let cleared_at_ms = reg.clear_chat_session(session).expect("clear_chat_session");
    assert!(
        cleared_at_ms.is_some(),
        "clear_chat_session must return cleared_at_ms"
    );
    assert_eq!(reg.chat_cleared_at_ms(session), cleared_at_ms);

    // Repeated polls (including offset=0 reload) must stay unbound & empty — NEVER resurrect old_id.
    let after_clear = reg.chat_poll(session, before.next_offset);
    assert!(
        !after_clear.bound && after_clear.items.is_empty(),
        "post-clear poll must not resurrect old conversation: {after_clear:?}"
    );
    let after_reload = reg.chat_poll(session, 0);
    assert!(
        !after_reload.bound && after_reload.items.is_empty(),
        "offset=0 reload after /clear must stay empty: {after_reload:?}"
    );

    // Next turn creates a brand-new agy conversation and fires PreInvocation hook.
    let new_id = "conv-new-clear-2222";
    let new_logs = agy_home
        .join(".gemini/antigravity-cli/brain")
        .join(new_id)
        .join(".system_generated/logs");
    fs::create_dir_all(&new_logs).unwrap();
    let new_transcript = new_logs.join("transcript_full.jsonl");
    fs::write(
        &new_transcript,
        format!(
            "{{\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\",\"cwd\":{},\"content\":\"fresh question\"}}\n",
            serde_json::to_string(&work_cwd.to_string_lossy()).unwrap()
        ),
    )
    .unwrap();
    let hook_payload = serde_json::json!({
        "hook_event_name": "PreInvocation",
        "conversation_id": new_id,
        "transcript_path": new_transcript.to_string_lossy(),
    })
    .to_string();
    assert!(!reg.agents.record_hook_session_with_context(
        session,
        hook_payload.as_bytes(),
        Some("agy"),
        None,
    ));

    let after_next_turn = reg.chat_poll(session, 0);
    assert!(
        after_next_turn.bound,
        "new conversation must bind cleanly: {after_next_turn:?}"
    );
    assert_eq!(after_next_turn.session_id, new_id);
    assert_eq!(after_next_turn.items.len(), 1);
    assert_eq!(after_next_turn.items[0].text, "fresh question");

    drop(reg);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn daemon8_registry_new_rehydrates_bots_before_draining_spooled_stop_hook() {
    use krill_proto::bots::CreateBotParams;
    use krill_proto::holder::{FromHolder, VERSION};
    use krill_proto::hook::{EventId, HookEvent, Input};
    use std::os::fd::OwnedFd;

    let dir = std::env::temp_dir().join(format!("daemon8-spool-rehydrate-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();

    // 1. Seed a bot + persisted live binding with `owner_turn_pending: true` in `runtime-bindings.json`.
    let bots_root = dir.join("bots");
    let store = crate::bots::store::BotStore::new(bots_root.clone());
    let bot = store
        .create_bot(
            CreateBotParams {
                name: "Spool Bot".to_owned(),
                agent_id: "claude".to_owned(),
                description: String::new(),
                emoji: None,
                avatar: None,
                model: None,
                effort: None,
                permission_mode: None,
                workspace: None,
                template_id: None,
                initial_soul: None,
                can_orchestrate_bots: None,
            },
            1_000,
        )
        .unwrap();
    let sid = SessionId(808);
    let pid = std::process::id();
    let bindings_json = serde_json::json!([{
        "session_id": sid.0,
        "bot_id": bot.id.as_str(),
        "link_id": null,
        "kind": "home",
        "chat_offset": 0,
        "explicit_reply_posted": false,
        "pid": pid,
        "label": "Spool Bot",
        "created_at_ms": 2_000,
        "owner_turn_pending": true,
        "last_prompt": "finish task",
        "turn_seq": 1,
        "active_turn_seq": 1
    }]);
    fs::write(
        bots_root.join("runtime-bindings.json"),
        serde_json::to_vec(&bindings_json).unwrap(),
    )
    .unwrap();

    // 2. Append a spooled `Stop` hook for that live session before daemon startup.
    let stop_event = HookEvent {
        id: EventId {
            pid,
            unix_ns: 9_000_000_000,
        },
        ppid: pid,
        agent: "claude".to_owned(),
        input: Input::Complete,
        payload: br#"{"hook_event_name":"Stop"}"#.to_vec(),
    };
    hook::append_spool(
        &dir.join(hook::SPOOL_FILE),
        &stop_event.encode().unwrap(),
        Instant::now() + Duration::from_secs(2),
    )
    .unwrap();

    // 3. Construct Registry::new with the kept live session: BotsManager MUST rehydrate
    //    synchronously BEFORE drain_spool() runs so the spooled Stop clears owner_turn_pending!
    let (krilld_end, mut holder_end) = UnixStream::pair().unwrap();
    for m in [
        FromHolder::Hello {
            version: VERSION,
            holder_pid: 1,
            inbox: false,
        },
        FromHolder::Ready,
    ] {
        holder_end.write_all(&m.encode().unwrap()).unwrap();
    }
    let (holder, _link, _, _) = Holder::connect(OwnedFd::from(krilld_end)).unwrap();
    let (master, _pty) = UnixStream::pair().unwrap();
    let kept = Kept {
        id: sid,
        pid,
        status: None,
        size: None,
        master: OwnedFd::from(master),
    };
    let reg = Registry::new(Some((holder, vec![kept])), Some(&dir));

    let bots = reg.bots_if_initialized().expect(
        "BotsManager must initialize synchronously before drain_spool when bots.json exists",
    );
    assert!(
        !bots.runtime_for_test().turn_running(sid),
        "spooled Stop hook must finalize bot turn and clear owner_turn_pending during Registry::new"
    );
    assert!(
        bots.store()
            .get_bot(&bot.id)
            .unwrap()
            .unwrap()
            .first_run_completed,
        "spooled Stop hook must mark first_run_completed"
    );

    bots.shutdown();
    drop(reg);
    fs::remove_dir_all(&dir).ok();
}

#[test]
#[cfg(target_os = "macos")]
fn chat_poll_self_heals_agy_session_hijacked_by_swarm_worker() {
    use krill_proto::holder::{FromHolder, VERSION};
    use std::os::fd::OwnedFd;

    let dir = std::env::temp_dir().join(format!(
        "krill-registry-agy-self-heal-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let state_dir = dir.join("state");
    let agy_root = dir.join("agy-home/.gemini/antigravity-cli");
    let work_cwd = dir.join("bot-3");
    fs::create_dir_all(&state_dir).unwrap();
    fs::create_dir_all(&work_cwd).unwrap();
    fs::create_dir_all(agy_root.join("presence")).unwrap();

    let parent_id = "conv-parent-live-1111";
    let worker_id = "conv-swarm-worker-2222";
    let parent_tp = agy_root
        .join("brain")
        .join(parent_id)
        .join(".system_generated/logs/transcript_full.jsonl");
    let worker_tp = agy_root
        .join("brain")
        .join(worker_id)
        .join(".system_generated/logs/transcript_full.jsonl");
    fs::create_dir_all(parent_tp.parent().unwrap()).unwrap();
    fs::create_dir_all(worker_tp.parent().unwrap()).unwrap();
    fs::write(
        &parent_tp,
        format!(
            "{{\"step_index\":0,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\",\"cwd\":{},\"content\":\"daily audit schedule please\"}}\n\
             {{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"content\":\"scheduled at 02:00 KST\"}}\n",
            serde_json::to_string(&work_cwd.to_string_lossy()).unwrap()
        ),
    )
    .unwrap();
    fs::write(
        &worker_tp,
        r#"{"step_index":0,"source":"SYSTEM","type":"SYSTEM_MESSAGE","content":"<SYSTEM_MESSAGE>swarm worker brief</SYSTEM_MESSAGE>"}
{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","content":"worker output"}
"#,
    )
    .unwrap();

    let presence_lock = agy_root.join("presence").join(format!("{parent_id}.lock"));
    fs::write(&presence_lock, b"").unwrap();
    let mut holder_proc = std::process::Command::new("/bin/sh")
        .args(["-c", "exec 3<\"$1\"; exec /bin/sleep 30", "--"])
        .arg(&presence_lock)
        .spawn()
        .expect("spawn presence lock holder");
    let pid = holder_proc.id();
    // Wait briefly until the child opens fd 3 on `presence_lock`.
    for _ in 0..50 {
        if crate::agent_history::vault::agy_presence_id_for_ancestry(pid, None).as_deref()
            == Some(parent_id)
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    let (krilld_end, mut holder_end) = UnixStream::pair().unwrap();
    for m in [
        FromHolder::Hello {
            version: VERSION,
            holder_pid: 1,
            inbox: false,
        },
        FromHolder::Ready,
    ] {
        holder_end.write_all(&m.encode().unwrap()).unwrap();
    }
    let (holder, _link, _, _) = Holder::connect(OwnedFd::from(krilld_end)).unwrap();
    let (master, _pty) = UnixStream::pair().unwrap();
    let session = SessionId(42104);
    let kept = Kept {
        id: session,
        pid,
        status: None,
        size: None,
        master: OwnedFd::from(master),
    };
    let reg = Registry::new(Some((holder, vec![kept])), Some(&state_dir));
    reg.agents
        .remember_session(
            session,
            &krill_proto::control::AgentLaunch {
                profile: "agy".into(),
                permission: krill_proto::agent::Permission::Yolo,
            },
            Some(worker_id.into()),
            work_cwd.to_string_lossy().as_bytes().to_vec(),
            None,
        )
        .unwrap();
    reg.agents
        .bind_discovered_session(session, worker_id, Some(&worker_tp));

    // Poison `<id>.cleared.json` with the real parent conversation, mirroring the pre-fix bug.
    fs::write(
        state_dir.join("agent-launches/42104.cleared.json"),
        serde_json::json!({
            "session_ids": [parent_id],
            "transcript_paths": [parent_tp.to_string_lossy()],
            "cleared_at": 1_796_103_722u64,
            "cleared_at_ms": 1_796_103_722_680u64,
        })
        .to_string(),
    )
    .unwrap();

    // First chat_poll detects the SYSTEM-only worker binding, checks the live presence lock,
    // repairs stored identity & cleared sidecar, resets offset, and returns the parent items.
    let healed = reg.chat_poll(session, 128);
    assert!(healed.bound, "repaired session must be bound: {healed:?}");
    assert!(
        healed.reset,
        "repaired incremental poll with offset > 0 must signal reset"
    );
    assert_eq!(healed.session_id, parent_id);
    assert!(
        healed
            .items
            .iter()
            .any(|item| item.text.contains("daily audit schedule please")),
        "repaired poll must return real parent user turn: {:?}",
        healed.items
    );
    assert!(
        reg.agents.cleared_bindings(session).is_empty(),
        "poisoned cleared sidecar must be removed after self-heal"
    );

    holder_proc.kill().ok();
    holder_proc.wait().ok();
    drop(reg);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn session_accounts_resolves_native_antigravity_vault_email_and_caches_by_vault_stamp() {
    use crate::usage::accounts::agy_native::store::{
        AntigravityAccountStore as _, AntigravityAccountVault, EncryptedAntigravityAccountStore,
        StoredAntigravityAccount,
    };
    use crate::usage::accounts::agy_native::vault_path;
    use zeroize::Zeroizing;

    let dir = std::env::temp_dir().join(format!(
        "krill-sacc-agy-vault-labels-{}",
        std::process::id()
    ));
    fs::remove_dir_all(&dir).ok();
    let home = dir.join("home");
    let state = dir.join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();

    let reg = Registry::new(None, Some(&state));
    let path = vault_path(&home, Some(&state));
    let store = EncryptedAntigravityAccountStore::new(path.clone());
    let cred = |email: &str, tok: &str| {
        Zeroizing::new(
            serde_json::json!({
                "auth_method": "consumer",
                "id_token_email": email,
                "token": {
                    "access_token": tok,
                    "refresh_token": format!("ref-{tok}"),
                    "token_type": "Bearer",
                }
            })
            .to_string(),
        )
    };
    let mut vault = AntigravityAccountVault {
        accounts: vec![StoredAntigravityAccount {
            id: "bc123456-7890-4abc-8def-0123456789ab".into(),
            email: Some("owen@example.test".into()),
            subject: Some("sub-bc".into()),
            auth_method: "consumer".into(),
            created_at: 1,
            updated_at: 1,
            credentials: cred("owen@example.test", "tok-bc"),
            usage: None,
        }],
        selected_account_id: Some("bc123456-7890-4abc-8def-0123456789ab".into()),
    };
    store.write(&vault).unwrap();

    // No accounts.toml exists; label must still resolve from the native Antigravity vault.
    let labels = reg.cached_account_labels_in(&home);
    assert_eq!(
        labels
            .get("bc123456-7890-4abc-8def-0123456789ab")
            .map(String::as_str),
        Some("owen@example.test")
    );
    assert_eq!(lock(&reg.session_accounts_cache).loads, 1);

    // Repeated lookups with unchanged vault stamp hit cache without reloading.
    for _ in 0..3 {
        let cached = reg.cached_account_labels_in(&home);
        assert_eq!(
            cached
                .get("bc123456-7890-4abc-8def-0123456789ab")
                .map(String::as_str),
            Some("owen@example.test")
        );
    }
    assert_eq!(lock(&reg.session_accounts_cache).loads, 1);

    // Updating the vault invalidates the stamp cache and reloads updated email labels.
    vault.accounts.push(StoredAntigravityAccount {
        id: "92abcdef-1234-4567-89ab-cdef01234567".into(),
        email: Some("team@example.test".into()),
        subject: Some("sub-92".into()),
        auth_method: "consumer".into(),
        created_at: 2,
        updated_at: 2,
        credentials: cred("team@example.test", "tok-92"),
        usage: None,
    });
    store.write(&vault).unwrap();
    let updated = reg.cached_account_labels_in(&home);
    assert_eq!(
        updated
            .get("92abcdef-1234-4567-89ab-cdef01234567")
            .map(String::as_str),
        Some("team@example.test")
    );
    assert_eq!(lock(&reg.session_accounts_cache).loads, 2);

    // A transient vault read/decrypt error must NOT poison the cache under the current stamp.
    let saved_bytes = fs::read(&path).unwrap();
    fs::write(&path, b"corrupted-vault-ciphertext").unwrap();
    let failed = reg.cached_account_labels_in(&home);
    assert!(failed.is_empty());
    assert!(
        lock(&reg.session_accounts_cache).cached.is_none(),
        "failed vault read must not cache an empty label map"
    );
    assert_eq!(lock(&reg.session_accounts_cache).loads, 2);
    fs::write(&path, &saved_bytes).unwrap();
    let recovered = reg.cached_account_labels_in(&home);
    assert_eq!(
        recovered
            .get("bc123456-7890-4abc-8def-0123456789ab")
            .map(String::as_str),
        Some("owen@example.test")
    );
    assert_eq!(lock(&reg.session_accounts_cache).loads, 3);

    drop(reg);
    fs::remove_dir_all(&dir).ok();
}

/// Resuming a bot session whose inner agent exited to a bare login shell (`AgentState::Exited`)
/// succeeds via `resume_bot_session`, spawns the replacement session, and terminates the leftover
/// shell PTY — while refusing when the agent is still running and preserving K-26 on normal IPC
/// `Request::Resume`.
#[test]
fn resume_bot_session_replaces_live_pty_when_agent_exited_and_refuses_when_agent_running() {
    use crate::holder::link::Link;
    use krill_proto::holder::{FromHolder, ToHolder, VERSION};
    use krill_proto::os::net::UnixStream;
    use std::os::fd::AsFd as _;

    let dir = std::env::temp_dir().join(format!("mk-resume-exited-bot-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(dir.join("agent-launches")).unwrap();

    let (daemon_end, holder_end) = UnixStream::pair().unwrap();
    let mut holder_link = Link::new(OwnedFd::from(holder_end));
    for m in [
        FromHolder::Hello {
            version: VERSION,
            holder_pid: 1,
            inbox: false,
        },
        FromHolder::Ready,
    ] {
        holder_link.send(&m.encode().unwrap(), &[]).unwrap();
    }
    let (holder, link_for_reader, kept, _) =
        crate::holder::Holder::connect(OwnedFd::from(daemon_end)).unwrap();
    let reg = std::sync::Arc::new(Registry::new(Some((holder, kept)), Some(&dir)));
    let reg_reader = std::sync::Arc::clone(&reg);
    let reader_worker = std::thread::spawn(move || {
        reg_reader
            .holder
            .as_ref()
            .unwrap()
            .run(link_for_reader, |_, _| {});
    });

    let old = SessionId(700);
    let _old_peer = reg
        .insert_mock_live_session_for_test(old, dir.clone())
        .unwrap();
    std::fs::write(
        dir.join(format!("agent-launches/{}.json", old.0)),
        serde_json::json!({
            "profile": "claude",
            "permission": "yolo",
            "session_id": "conv-exited-bot-700",
            "cwd": dir.to_string_lossy().as_bytes(),
            "hibernation_blocked": false,
            "launched_at": 1_700_000_000_u64
        })
        .to_string(),
    )
    .unwrap();

    // 1) While the agent is still running (Done), `resume_bot_session` refuses with BadRequest.
    reg.set_agent_state_for_test(old, control::AgentState::Done);
    let err = reg
        .resume_bot_session(old)
        .expect_err("live non-exited agent must refuse bot resume");
    assert!(err.contains("BadRequest"), "unexpected error: {err}");

    // 2) Once the agent exits to bare zsh, normal IPC `Request::Resume` STILL enforces K-26.
    reg.set_agent_state_for_test(old, control::AgentState::Exited);
    let full = Peer {
        pid: None,
        scope: Scope::Full,
    };
    assert_eq!(
        reg.handle(
            &full,
            Request::Resume {
                session: old,
                create: Create {
                    account: None,
                    program: Program::Login,
                    cwd: Vec::new(),
                    cols: 80,
                    rows: 24,
                },
            },
            &mut HashMap::new(),
        ),
        Reply::Failed(Failure::BadRequest)
    );

    // 3) `resume_bot_session` spawns a replacement and terminates the leftover bare-shell PTY.
    let holder_worker = std::thread::spawn(move || {
        let pkt_spawn = holder_link.recv().unwrap().unwrap();
        let ToHolder::Spawn {
            req: req_spawn,
            id: new_id,
            ..
        } = ToHolder::decode(pkt_spawn.frame()).unwrap()
        else {
            panic!("expected Spawn for resumed bot session");
        };
        assert_ne!(new_id, old);
        let (master, peer) = UnixStream::pair().unwrap();
        holder_link
            .send(
                &FromHolder::Spawned {
                    req: req_spawn,
                    id: new_id,
                    pid: u32::MAX - 2,
                }
                .encode()
                .unwrap(),
                &[master.as_fd()],
            )
            .unwrap();

        let pkt_term = holder_link.recv().unwrap().unwrap();
        let ToHolder::Terminate {
            req: req_term,
            id: term_id,
        } = ToHolder::decode(pkt_term.frame()).unwrap()
        else {
            panic!("expected Terminate for leftover bare-shell PTY");
        };
        assert_eq!(term_id, old);
        holder_link
            .send(&FromHolder::Done { req: req_term }.encode().unwrap(), &[])
            .unwrap();
        drop(holder_link);
        (new_id, master, peer)
    });

    let (resumed_id, pid) = reg
        .resume_bot_session(old)
        .expect("resume_bot_session must succeed when agent exited inside live PTY");
    assert_eq!(pid, u32::MAX - 2);
    let (expected_new, _master, _peer) = holder_worker.join().unwrap();
    assert_eq!(resumed_id, expected_new);
    assert!(
        lock(&reg.state).resumed.contains(&old),
        "old bare-shell session must be recorded as resumed"
    );
    assert!(
        lock(&reg.state).closing.contains(&old),
        "old bare-shell session must be marked closing while terminating"
    );

    drop(reg);
    reader_worker.join().ok();
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn exit_with_does_not_deadlock_before_holder_reader_and_start_boot_recovery_resumes_worker() {
    use krill_proto::holder::{FromHolder, ToHolder};
    use krill_proto::orchestration::{
        Dispatch, DispatchReleaseState, DispatchSessionOrigin, DispatchStatus, ORCH_FILE,
        OrchestrationStore,
    };
    use std::os::fd::{AsFd as _, OwnedFd};
    use std::os::unix::net::UnixStream;

    let dir = std::env::temp_dir().join(format!("krill-reboot-worker-boot-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(dir.join("agent-launches")).unwrap();
    std::fs::write(
        dir.join("history.toml"),
        b"recording = true\nencryption = false\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("settings.toml"),
        b"resume_work_on_restart = true\n",
    )
    .unwrap();

    let lost_sid = SessionId(9001);
    std::fs::create_dir_all(dir.join(format!("sessions/{}.noindex", lost_sid.0))).unwrap();
    std::fs::write(
        dir.join(format!("agent-launches/{}.json", lost_sid.0)),
        serde_json::json!({
            "profile": "claude",
            "permission": "yolo",
            "session_id": "conv-lost-worker-9001",
            "cwd": dir.to_string_lossy().as_bytes(),
            "hibernation_blocked": false,
            "launched_at": 1_700_000_000_u64
        })
        .to_string(),
    )
    .unwrap();
    let store = OrchestrationStore {
        dispatches: vec![Dispatch {
            id: "disp-reboot-1".into(),
            run_id: "run-reboot-1".into(),
            task_id: None,
            worker_name: "worker-reboot".into(),
            agent: "claude".into(),
            session_id: Some(lost_sid.0),
            depth: 0,
            cwd: dir.to_string_lossy().into_owned(),
            prompt: "reboot test".into(),
            status: DispatchStatus::Active,
            summary: None,
            archived_output: None,
            started_at_ms: 1_000,
            ended_at_ms: None,
            release_state: DispatchReleaseState::Active,
            session_origin: DispatchSessionOrigin::default(),
            model: None,
            effort: None,
            retry_of: None,
            request_id: None,
        }],
        ..OrchestrationStore::default()
    };
    std::fs::write(dir.join(ORCH_FILE), serde_json::to_vec(&store).unwrap()).unwrap();

    let (holder_end, daemon_end) = UnixStream::pair().unwrap();
    holder_end
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut holder_link = crate::holder::link::Link::new(OwnedFd::from(holder_end));
    for m in [
        FromHolder::Hello {
            version: krill_proto::holder::VERSION,
            holder_pid: std::process::id(),
            inbox: false,
        },
        FromHolder::Ready,
    ] {
        holder_link.send(&m.encode().unwrap(), &[]).unwrap();
    }
    let (holder, link_for_reader, kept, _) =
        crate::holder::Holder::connect(OwnedFd::from(daemon_end)).unwrap();
    let reg = std::sync::Arc::new(Registry::new(Some((holder, kept)), Some(&dir)));

    // 1) Calling `exit_with` BEFORE spawning the `holder` reader thread must return immediately
    //    without issuing `ToHolder::Spawn` or mutating `restart-recovery.json`.
    let (done_tx, _done_rx) = std::sync::mpsc::channel();
    let started = Instant::now();
    reg.exit_with(done_tx);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "exit_with must not block before holder reader starts"
    );
    assert!(
        !dir.join("restart-recovery.json").exists(),
        "exit_with must not trigger worker boot recovery before holder reader starts"
    );

    // 2) Start the `holder` reader thread + mock holder responder, then run `start_boot_recovery`.
    let holder_worker = std::thread::spawn(move || {
        let pkt = holder_link.recv().unwrap().unwrap();
        let ToHolder::Spawn { req, id, .. } = ToHolder::decode(pkt.frame()).unwrap() else {
            panic!("expected ToHolder::Spawn for resumed worker");
        };
        let (master, peer) = UnixStream::pair().unwrap();
        holder_link
            .send(
                &FromHolder::Spawned {
                    req,
                    id,
                    pid: u32::MAX - 3,
                }
                .encode()
                .unwrap(),
                &[master.as_fd()],
            )
            .unwrap();
        drop(holder_link);
        (id, master, peer)
    });

    let reg_reader = std::sync::Arc::clone(&reg);
    let reader_worker = std::thread::spawn(move || {
        reg_reader.run_holder(link_for_reader);
    });

    reg.start_boot_recovery();
    let (resumed_sid, _master, _peer) = holder_worker.join().unwrap();
    assert_ne!(resumed_sid, lost_sid);

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let reloaded = OrchestrationStore::load(&dir).unwrap();
        let ledger_ready = crate::rejoin::recovery::RestartRecoveryLedger::load(&dir)
            .find_by_dispatch("disp-reboot-1")
            .and_then(|o| o.resumed_session_id)
            == Some(resumed_sid);
        if reloaded.dispatches.first().and_then(|d| d.session_id) == Some(resumed_sid.0)
            && ledger_ready
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "orchestration dispatch was not rebound to resumed session {resumed_sid:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    let ledger = crate::rejoin::recovery::RestartRecoveryLedger::load(&dir);
    let offer = ledger
        .find_by_dispatch("disp-reboot-1")
        .expect("restart-recovery offer recorded");
    assert_eq!(
        offer.stage,
        crate::rejoin::recovery::RestartOfferStage::Resumed
    );
    assert_eq!(offer.resumed_session_id, Some(resumed_sid));

    drop(reg);
    reader_worker.join().ok();
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn idle_control_keepalive_releases_admission_permit_between_requests() {
    let reg = Arc::new(Registry::new(None, None));
    let mut held = Vec::new();
    while let Some(permit) = admission::control() {
        held.push(permit);
    }
    assert!(!held.is_empty());
    held.pop(); // Leave exactly one control admission slot free.

    let spawn_ctrl = |name: &str| {
        let (mut client, server) = UnixStream::pair().unwrap();
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        let reg = Arc::clone(&reg);
        let thread = std::thread::spawn(move || {
            let hello = ServerHello {
                proto_min: ipc::PROTO_MIN,
                proto_max: ipc::PROTO_MAX,
                features: ipc::FEATURES,
                build: "test".into(),
                instance_id: 1,
            };
            reg.serve(server, &hello).unwrap();
        });
        let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
        ServerHello::decode(kind, &body).unwrap();
        let mut ch = krill_proto::daemon::client_hello(ipc::ClientRole::Cli, name);
        ch.features = FEAT_CONTROL;
        client.write_all(&ch.encode().unwrap()).unwrap();
        client.write_all(&Request::List.encode().unwrap()).unwrap();
        let (rk, rb) = ipc::read_frame(&mut client)
            .unwrap()
            .expect("control request should succeed");
        assert!(matches!(
            Reply::decode(rk, &rb).unwrap(),
            Reply::Sessions(_)
        ));
        (client, thread)
    };

    // Keep client A open and idle in read_frame(); client B must still acquire the sole slot.
    let (client_a, thread_a) = spawn_ctrl("idle-a");
    let (client_b, thread_b) = spawn_ctrl("idle-b");

    drop(client_a);
    drop(client_b);
    thread_a.join().unwrap();
    thread_b.join().unwrap();
    drop(held);
}

#[test]
fn control_connection_transitions_directly_to_screen_attach_stream() {
    use krill_proto::holder::VERSION;
    use krill_proto::screen::{Attached, Stream};

    let (a, b) = UnixStream::pair().unwrap();
    let peer = Link::new(OwnedFd::from(b));
    for message in [
        FromHolder::Hello {
            version: VERSION,
            holder_pid: 1,
            inbox: false,
        },
        FromHolder::Ready,
    ] {
        peer.send(&message.encode().unwrap(), &[]).unwrap();
    }
    let (holder, _link, _, _) = Holder::connect(OwnedFd::from(a)).unwrap();
    let pty = rustix_openpty::openpty(None, None).unwrap();
    let _user = pty.user;
    let reg = Arc::new(Registry::new(
        Some((
            holder,
            vec![Kept {
                id: SessionId(7),
                pid: std::process::id(),
                status: None,
                size: None,
                master: pty.controller,
            }],
        )),
        None,
    ));

    let (mut client, server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(std::time::Duration::from_secs(3)))
        .unwrap();
    let reg_bg = Arc::clone(&reg);
    let thread = std::thread::spawn(move || {
        let hello = ServerHello {
            proto_min: ipc::PROTO_MIN,
            proto_max: ipc::PROTO_MAX,
            features: ipc::FEATURES,
            build: "test".into(),
            instance_id: 42,
        };
        reg_bg.serve(server, &hello).ok();
    });

    let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
    ServerHello::decode(kind, &body).unwrap();
    let ch = krill_proto::daemon::client_hello(ipc::ClientRole::App, "single-stream-test");
    client.write_all(&ch.encode().unwrap()).unwrap();

    // First run a control request, then upgrade the exact same stream into screen::Attach.
    client.write_all(&Request::List.encode().unwrap()).unwrap();
    let (rk, rb) = ipc::read_frame(&mut client).unwrap().unwrap();
    assert!(matches!(
        Reply::decode(rk, &rb).unwrap(),
        Reply::Sessions(list) if list.len() == 1 && list[0].session == SessionId(7)
    ));

    client
        .write_all(
            &Attach {
                session: SessionId(7),
                stream: Stream::Screen { known: None },
            }
            .encode()
            .unwrap(),
        )
        .unwrap();
    let (ak, ab) = ipc::read_frame(&mut client).unwrap().unwrap();
    Attached::decode(ak, &ab).expect("control stream must transition cleanly to Attached");
    let mut saw_update = false;
    for _ in 0..8 {
        let (uk, _ub) = ipc::read_frame(&mut client).unwrap().unwrap();
        if uk == screen::kind::UPDATE {
            saw_update = true;
            break;
        }
    }
    assert!(saw_update, "attached stream must deliver screen UPDATE");

    drop(client);
    thread.join().unwrap();
}

#[test]
fn tier1_enospc_history_clear_succeeds_when_ids_unready_and_merge_scrolled_pages() {
    use krill_proto::history::{HistoryReply, HistoryRequest};
    use std::os::unix::net::UnixStream;

    // 1. merge_scrolled_pages deduplicates overlapping alt-screen scroll snapshots.
    let pages = vec![
        vec!["l3".into(), "l4".into(), "l5".into()],
        vec!["l1".into(), "l2".into(), "l3".into(), "l4".into()],
    ];
    assert_eq!(
        merge_scrolled_pages(&pages),
        vec!["l1", "l2", "l3", "l4", "l5"]
    );

    // 2. HistoryRequest::Clear still succeeds and reclaims sessions/ files when SessionIds
    //    cannot bootstrap/write (simulating ENOSPC / unwritable ID journal).
    let root = std::env::temp_dir().join(format!("tier1-enospc-clear-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    std::fs::create_dir_all(root.join("sessions/99.noindex")).unwrap();
    let rec_file = root.join("sessions/99.noindex/00000000000000000000.zst");
    std::fs::write(&rec_file, vec![0xab; 4096]).unwrap();

    let reg = Arc::new(Registry::new(None, Some(&root)));
    let bad_root = root.join("not-a-dir");
    std::fs::write(&bad_root, b"occupied").unwrap();
    *lock(&reg.ids) =
        crate::registry::session_ids::SessionIds::open(Some(&bad_root), std::iter::empty());
    assert!(!lock(&reg.ids).ensure_ready());

    let (server, mut client) = UnixStream::pair().unwrap();
    let reg_bg = Arc::clone(&reg);
    let thread = std::thread::spawn(move || {
        let hello = ServerHello {
            proto_min: ipc::PROTO_MIN,
            proto_max: ipc::PROTO_MAX,
            features: ipc::FEATURES,
            build: "test".into(),
            instance_id: 42,
        };
        reg_bg.serve(server, &hello).ok();
    });

    let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
    ServerHello::decode(kind, &body).unwrap();
    let ch = krill_proto::daemon::client_hello(ipc::ClientRole::Cli, "enospc-clear-test");
    client.write_all(&ch.encode().unwrap()).unwrap();

    client
        .write_all(&HistoryRequest::Clear.encode().unwrap())
        .unwrap();
    let (rk, rb) = ipc::read_frame(&mut client).unwrap().unwrap();
    assert_eq!(
        HistoryReply::decode(rk, &rb).unwrap(),
        HistoryReply::Cleared
    );
    assert!(
        !rec_file.exists(),
        "HistoryRequest::Clear must reclaim recording files even when ids journal is unready"
    );

    drop(client);
    thread.join().unwrap();
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn scroll_history_capture_requires_sgr_mouse_and_preserves_hibernation_idle_state() {
    use std::io::Read as _;

    let pty = rustix_openpty::openpty(None, None).unwrap();
    let mut slave = std::fs::File::from(pty.user);
    let mut termios = rustix::termios::tcgetattr(&slave).unwrap();
    termios.make_raw();
    rustix::termios::tcsetattr(&slave, rustix::termios::OptionalActions::Now, &termios).unwrap();
    rustix::fs::fcntl_setfl(&slave, rustix::fs::OFlags::NONBLOCK).unwrap();

    let id = SessionId(88);
    let reg = Registry::new(None, None);
    let session = Session::start(
        id,
        pty.controller,
        WinSize { cols: 80, rows: 24 },
        Arc::new(Appearance::load(PathBuf::new())),
        None,
    )
    .unwrap();
    let tap = session.tap();
    lock(&reg.state).sessions.insert(
        id,
        Entry {
            session,
            pid: std::process::id(),
            cwd: PathBuf::from("/tmp"),
            wrapped: false,
        },
    );

    let peer = Peer {
        pid: None,
        scope: Scope::Full,
    };

    // 1. Enter ALT_SCREEN without mouse tracking (like vim/less/nano): scroll_history must NOT
    //    inject synthetic SGR wheel escape bytes into the application's stdin.
    let alt_only = b"\x1b[?1049hvim-buffer-line\r\n";
    slave.write_all(alt_only).unwrap();
    tap.wait_timeout(Duration::from_secs(3), |p| p.end >= alt_only.len() as u64);
    let done_ns = crate::status::now_ns().saturating_add(1_000_000);
    tap.agent_done(done_ns);
    assert!(tap.try_hibernation_guard(done_ns, Duration::ZERO).is_some());

    let reply = reg
        .handle_capture_ex(
            &peer,
            Role::Interactive,
            id,
            control::CaptureFormat::Plain,
            true,
            true,
            0,
        )
        .unwrap();
    assert!(matches!(reply, Reply::CapturedEx { .. }));
    let mut injected = [0_u8; 128];
    let err = slave.read(&mut injected).unwrap_err();
    assert_eq!(
        err.kind(),
        io::ErrorKind::WouldBlock,
        "ALT_SCREEN without SGR mouse tracking must receive zero synthetic wheel bytes"
    );

    // 2. Enable SGR_MOUSE + MOUSE_CLICK (`?1000h` + `?1006h`): scroll_history sends synthetic
    //    wheel probes via `write_probe_input` WITHOUT polluting `input_since_done` / `last_input_ns`.
    let enable_sgr_mouse = b"\x1b[?1000h\x1b[?1006hready\r\n";
    let want_end = tap.pulse().end + enable_sgr_mouse.len() as u64;
    slave.write_all(enable_sgr_mouse).unwrap();
    tap.wait_timeout(Duration::from_secs(3), |p| p.end >= want_end);
    let done_ns2 = crate::status::now_ns().saturating_add(1_000_000);
    tap.agent_done(done_ns2);
    let last_input_before = tap.last_input_ns();

    let reply2 = reg
        .handle_capture_ex(
            &peer,
            Role::Interactive,
            id,
            control::CaptureFormat::Plain,
            true,
            true,
            0,
        )
        .unwrap();
    assert!(matches!(reply2, Reply::CapturedEx { .. }));
    let n = slave.read(&mut injected).unwrap();
    let seen = std::str::from_utf8(&injected[..n]).unwrap();
    assert!(
        seen.contains("\x1b[<64;1;1M"),
        "SGR mouse alt-screen must receive synthetic wheel-up probe, got {seen:?}"
    );
    assert_eq!(
        tap.last_input_ns(),
        last_input_before,
        "synthetic scroll probe must not mutate last_input_ns"
    );
    assert!(
        tap.try_hibernation_guard(done_ns2, Duration::ZERO)
            .is_some(),
        "synthetic scroll probe must not set input_since_done or block idle hibernation"
    );
}

#[test]
fn resume_login_session_rejects_unconfigured_osc_resume_binary_and_falls_back_to_login_shell() {
    use krill_proto::holder::VERSION;
    use std::os::unix::net::UnixStream;

    let root =
        std::env::temp_dir().join(format!("krill-osc-resume-whitelist-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    std::fs::create_dir_all(root.join("sessions/41.noindex")).unwrap();
    std::fs::write(
        root.join("sessions/41.noindex/00000000000000000000.zst"),
        b"cold",
    )
    .unwrap();

    let (a, b) = UnixStream::pair().unwrap();
    let mut holder_peer = Link::new(OwnedFd::from(b));
    for msg in [
        FromHolder::Hello {
            version: VERSION,
            holder_pid: 1,
            inbox: false,
        },
        FromHolder::Ready,
    ] {
        holder_peer.send(&msg.encode().unwrap(), &[]).unwrap();
    }
    let (holder, link, _, _) = Holder::connect(OwnedFd::from(a)).unwrap();
    let reg = Arc::new(Registry::new(Some((holder, Vec::new())), Some(&root)));
    let reg_reader = Arc::clone(&reg);
    let reader_thread = std::thread::spawn(move || reg_reader.run_holder(link));

    // Persist an OSC 7577 argv pointing to an unregistered binary on cold session 41.
    reg.agents
        .remember_osc_resume_argv(
            SessionId(41),
            Some(vec!["unregistered-arbitrary-bin".into(), "--arg".into()]),
        )
        .unwrap();
    assert!(reg.agents.osc_resume_argv(SessionId(41)).is_some());

    let spawned_argv = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let spawned_argv_bg = Arc::clone(&spawned_argv);
    let holder_thread = std::thread::spawn(move || {
        let packet = holder_peer.recv().unwrap().unwrap();
        let msg = ToHolder::decode(packet.frame()).unwrap();
        let ToHolder::Spawn { req, id, argv, .. } = msg else {
            panic!("expected Spawn, got {msg:?}");
        };
        *lock(&spawned_argv_bg) = argv;
        let pty = rustix_openpty::openpty(None, None).unwrap();
        let _keep_user = pty.user;
        let spawned = FromHolder::Spawned {
            req,
            id,
            pid: std::process::id(),
        };
        holder_peer
            .send(&spawned.encode().unwrap(), &[pty.controller.as_fd()])
            .unwrap();
        std::thread::sleep(Duration::from_millis(50));
    });

    let peer = Peer {
        pid: None,
        scope: Scope::Full,
    };
    let reply = reg
        .resume(
            &peer,
            SessionId(41),
            Create {
                program: Program::Login,
                cwd: b"/tmp".to_vec(),
                cols: 80,
                rows: 24,
                account: None,
            },
        )
        .unwrap();
    assert!(matches!(reply, Reply::Resumed { .. }));
    holder_thread.join().unwrap();
    reader_thread.join().unwrap();

    let argv = lock(&spawned_argv).clone();
    assert_ne!(
        argv.first().map(Vec::as_slice),
        Some(b"unregistered-arbitrary-bin".as_slice()),
        "unconfigured OSC 7577 binary must never be launched on Program::Login resume"
    );
    assert_eq!(
        reg.agents.osc_resume_argv(SessionId(41)),
        None,
        "unconfigured OSC 7577 resume file must be cleared on fallback"
    );

    drop(reg);
    std::fs::remove_dir_all(&root).ok();
}
