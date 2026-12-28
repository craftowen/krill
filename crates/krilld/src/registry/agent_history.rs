//! MK-082의 외부 transcript → MK-052 재개 경계.
//! 잠정 결정 의존: OWE-417의 `agent::resume_in`. 거부 시 이 모듈의 재개 분기만 제거한다.
use super::{Failure, Launch, Path, Peer, Registry, Reply, control, lock, os};
use crate::bots::native_import::{MAX_NATIVE_ROWS, NativeHistory, is_carried};
use krill_proto::SessionId;
use krill_proto::agent_history::{Action, ChatItem, Response, VaultAgent, VaultTarget};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Condvar, Mutex, PoisonError};

/// Transcript pages (512 KiB each) read at most when carrying a legacy bot conversation over.
const MAX_NATIVE_HISTORY_PAGES: usize = 8;

struct ConversationResumeGuard<'a> {
    gate: &'a (Mutex<HashSet<(VaultAgent, String)>>, Condvar),
    key: (VaultAgent, String),
}

impl Drop for ConversationResumeGuard<'_> {
    fn drop(&mut self) {
        let (mtx, cvar) = self.gate;
        lock(mtx).remove(&self.key);
        cvar.notify_all();
    }
}

impl Registry {
    pub(super) fn agent_history(&self, peer: &Peer, action: Action) -> Result<Reply, Failure> {
        if !peer.scope.full() {
            peer.deny("agent-history", &self.audit);
            return Err(Failure::Denied);
        }
        let target = match action {
            Action::Scan => {
                return Ok(Reply::AgentHistory(Response::Scanned(
                    crate::agent_history::scan(self.state_dir().as_deref()),
                )));
            }
            Action::Search(query) => {
                return Ok(Reply::AgentHistory(Response::Searched(
                    crate::agent_history::vault::search(self.state_dir().as_deref(), &query),
                )));
            }
            Action::ChatPoll { session, offset } => {
                return Ok(Reply::AgentHistory(Response::ChatPolled(
                    self.chat_poll(session, offset),
                )));
            }
            Action::Resume(entry) => {
                if !crate::agent_history::valid(&entry) || !Path::new(&entry.cwd).is_dir() {
                    return Err(Failure::BadRequest);
                }
                VaultTarget::from(&entry)
            }
            Action::ResumeVault(target) => {
                if !crate::agent_history::vault::valid_target(&target)
                    || !Path::new(&target.cwd).is_dir()
                {
                    return Err(Failure::BadRequest);
                }
                target
            }
        };
        // Serialize concurrent Resume/ResumeVault for the same conversation so two agents
        // never spawn as simultaneous writers to the same transcript or SQLite DB.
        let _claim = {
            let key = (target.agent, target.id.clone());
            let (mtx, cvar) = &self.resuming_conversations;
            let mut active = lock(mtx);
            while active.contains(&key) {
                active = cvar.wait(active).unwrap_or_else(PoisonError::into_inner);
            }
            active.insert(key.clone());
            ConversationResumeGuard {
                gate: &self.resuming_conversations,
                key,
            }
        };
        let live: Vec<SessionId> = {
            let st = lock(&self.state);
            st.sessions
                .keys()
                .filter(|session| !st.exited.contains_key(session))
                .copied()
                .collect()
        };
        let stored = |session| self.agents.stored(session).ok().flatten();
        if let Some(session) = conversation_owner(live, stored, &target) {
            return Ok(Reply::AgentHistory(Response::Resumed { session }));
        }
        let holder = self.holder.as_ref().ok_or(Failure::NoHolder)?;
        let agents = self.agents.agents().map_err(|_| Failure::UnknownAgent)?;
        let id = target.agent.profile();
        let profile = agents.profiles.get(id).ok_or(Failure::UnknownAgent)?;
        // 기본 프로필이 다른 프로그램이면 그 프로그램에 대화 ID를 넘기지 않는다.
        if profile
            .program()
            .is_none_or(|p| krill_proto::agent::executable_id(p) != id)
        {
            return Err(Failure::UnknownAgent);
        }
        let session = self.reserve_session_id(None).map_err(|error| os(&error))?;
        let state = self.state_dir();
        let cwd_bytes = target.cwd.clone().into_bytes();
        // K-13·OWE-698: 비활성 계정 대화를 활성 계정 프로필에서 `--resume`하면 "No conversation found"가 난다.
        // transcript가 실제로 든 프로필(스캔한 데몬 env 저장소 포함)로 띄우고 그 계정을 실행 기록에 남긴다.
        // 못 찾으면 스캔한 저장소(데몬 env)와 맞추고, 그것도 없으면 지금 활성 계정이다.
        let config_var = match target.agent {
            VaultAgent::Claude => Some("CLAUDE_CONFIG_DIR"),
            VaultAgent::Codex => Some("CODEX_HOME"),
            VaultAgent::Agy => None,
            VaultAgent::OpenCode => Some("OPENCODE_CONFIG_DIR"),
            VaultAgent::Pi => Some("PI_CODING_AGENT_DIR"),
        };
        let account =
            crate::agent::resume_account(profile, state.as_deref(), None, Some(&target.id))
                .or_else(|| {
                    let home = crate::usage::accounts::default_home();
                    let file = crate::usage::accounts::load_file(&home, state.as_deref());
                    let dir = crate::agent_history::vault::profile_dir_for_vault_target_in(
                        &file,
                        &target,
                        None,
                        state.as_deref(),
                    )?;
                    let env_key = config_var.unwrap_or("ANTIGRAVITY_CLI_HOME");
                    Some(crate::agent::control::LaunchAccount {
                        id: String::new(),
                        env_key: env_key.to_owned(),
                        dir: dir.into_os_string().into_string().ok()?,
                    })
                })
                .or_else(|| {
                    let var = config_var?;
                    let dir = std::env::var(var).ok().filter(|s| !s.is_empty())?;
                    Some(crate::agent::control::LaunchAccount {
                        id: String::new(),
                        env_key: var.to_owned(),
                        dir,
                    })
                });
        crate::agent::pre_trust_workspace_with_state(
            profile,
            &cwd_bytes,
            account.as_ref(),
            state.as_deref(),
            false,
        );
        let (Launch { argv, env }, session_id, account) = crate::agent::resume_in(
            profile,
            agents.permission,
            session,
            state.as_deref(),
            Some(&target.id),
            account.as_ref(),
        )
        .map_err(|e| os(&e))?;
        let metadata = control::AgentLaunch {
            profile: id.to_owned(),
            permission: agents.permission,
        };
        self.agents
            .remember_session(session, &metadata, session_id, cwd_bytes.clone(), account)
            .map_err(|e| {
                self.discard_settings(session);
                os(&e)
            })?;
        let (session, _) = self.spawn_holder(holder, session, argv, env, cwd_bytes, 80, 24)?;
        Ok(Reply::AgentHistory(Response::Resumed { session }))
    }
}

impl Registry {
    /// Reads the tail of the conversation `id`'s launch record names, bypassing the bot journal.
    ///
    /// Only an exact id counts: a cwd or recency guess could belong to another bot that shares
    /// the workspace.
    pub(crate) fn native_bot_history(&self, id: SessionId) -> NativeHistory {
        use crate::agent_history::chat;

        let Ok(stored) = self.agents.stored(id) else {
            return NativeHistory::Unreadable;
        };
        let Some(stored) = stored else {
            return NativeHistory::Unbound;
        };
        let native = VaultAgent::parse(&stored.profile);
        let bound_id = stored.session_id.as_deref().map_or("", str::trim);
        if native.is_some()
            && (bound_id.is_empty()
                || self.agents.is_fallback_binding(id, Some(bound_id))
                || self
                    .agents
                    .cleared_bindings(id)
                    .contains(Some(bound_id), None))
        {
            return NativeHistory::Unbound;
        }
        let (snapshot, _) = chat::resolve_session_bounded_for(
            self.state_dir().as_deref(),
            Some(id),
            Some(&stored),
            &[],
            None,
            &(BTreeSet::new(), BTreeSet::new()),
        );
        if !snapshot.bound {
            return if native.is_some() {
                NativeHistory::Unreadable
            } else {
                NativeHistory::Unbound
            };
        }
        let path = Path::new(&snapshot.transcript_path);
        if native.is_some()
            && (snapshot.session_id != bound_id
                || (native == Some(VaultAgent::Agy)
                    && crate::agent::control::is_agy_system_only_transcript(path)))
        {
            return NativeHistory::Unreadable;
        }

        // Pages arrive newest first; each is chronological inside.
        let mut pages: Vec<Vec<(String, ChatItem)>> = Vec::new();
        let mut total = 0usize;
        let mut before = None;
        let mut repeats: HashMap<String, usize> = HashMap::new();
        for _ in 0..MAX_NATIVE_HISTORY_PAGES {
            let Ok((page, start, origins)) =
                chat::latest_page_with_origins(snapshot.clone(), before)
            else {
                if pages.is_empty() {
                    return NativeHistory::Unreadable;
                }
                break;
            };
            let rows: Vec<_> = page
                .items
                .into_iter()
                .enumerate()
                .filter(|(_, item)| is_carried(item))
                .map(|(idx, item)| {
                    // SQLite-backed transcripts expose no per-row origin; key those by content.
                    let position = origins.get(idx).map_or_else(
                        || {
                            let digest = content_digest(&item);
                            let nth = repeats.entry(digest.clone()).or_default();
                            *nth += 1;
                            format!("{digest}:{nth}")
                        },
                        |origin| origin.id.clone(),
                    );
                    (format!("{}:{position}", snapshot.session_id), item)
                })
                .collect();
            total = total.saturating_add(rows.len());
            pages.push(rows);
            if start == 0 || before == Some(start) || total >= MAX_NATIVE_ROWS {
                break;
            }
            before = Some(start);
        }
        let mut rows: Vec<_> = pages.into_iter().rev().flatten().collect();
        rows.drain(..rows.len().saturating_sub(MAX_NATIVE_ROWS));
        NativeHistory::Found {
            resume_id: native.map(|agent| {
                // Pi resumes by session file, every other provider by id.
                if agent == VaultAgent::Pi {
                    snapshot.transcript_path.clone()
                } else {
                    bound_id.to_owned()
                }
            }),
            provider: stored.profile,
            rows,
        }
    }
}

fn content_digest(item: &ChatItem) -> String {
    use sha2::Digest as _;
    let mut hasher = sha2::Sha256::new();
    for part in [
        item.tool_name.as_str(),
        &item.tool_id,
        &item.title,
        &item.text,
    ] {
        hasher.update(part.as_bytes());
        hasher.update([0]);
    }
    hasher.update(format!("{:?}", item.kind));
    let hash = hasher.finalize();
    hash.iter().take(12).fold(String::new(), |mut out, byte| {
        use std::fmt::Write as _;
        write!(out, "{byte:02x}").ok();
        out
    })
}

/// A conversation has one live writer. Two agents resuming it append to the same transcript.
fn conversation_owner(
    live: impl IntoIterator<Item = SessionId>,
    stored: impl Fn(SessionId) -> Option<crate::agent::control::StoredLaunch>,
    target: &VaultTarget,
) -> Option<SessionId> {
    live.into_iter().find(|session| {
        stored(*session).is_some_and(|launch| {
            launch.profile == target.agent.profile()
                && launch.session_id.as_deref() == Some(target.id.as_str())
        })
    })
}

#[cfg(test)]
mod owner_tests {
    use super::*;

    fn launch(profile: &str, session_id: &str) -> crate::agent::control::StoredLaunch {
        crate::agent::control::StoredLaunch {
            profile: profile.to_owned(),
            permission: krill_proto::agent::Permission::Manual,
            session_id: Some(session_id.to_owned()),
            transcript_path: None,
            cwd: Vec::new(),
            hibernation_blocked: false,
            account: None,
            bot_instructions: None,
            launched_at: None,
        }
    }

    #[test]
    fn opening_a_live_conversation_finds_its_session() {
        let target = VaultTarget {
            agent: VaultAgent::Claude,
            id: "conversation".into(),
            cwd: "/tmp".into(),
            modified: 1,
        };
        let stored = |session: SessionId| match session.0 {
            1 => Some(launch("claude", "other")),
            2 => Some(launch("codex", "conversation")),
            3 => Some(launch("claude", "conversation")),
            _ => None,
        };
        let owner =
            |live: &[u64]| conversation_owner(live.iter().copied().map(SessionId), stored, &target);
        assert_eq!(owner(&[1, 2, 3, 4]), Some(SessionId(3)));
        assert_eq!(owner(&[1, 2, 4]), None, "a closed session does not own it");
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::scope::Scope;
    use krill_proto::agent_history::{Agent, Entry, SearchQuery};
    use krill_proto::control::{FEAT_CONTROL, Request};
    use krill_proto::os::net::UnixStream;
    use krill_proto::screen::Msg as _;
    use krill_proto::{
        SessionId,
        ipc::{self, ServerHello},
        roles::{self, Ack, Role},
    };
    use std::io::Write as _;

    fn entry() -> Entry {
        Entry {
            agent: Agent::Codex,
            id: "11111111-2222-4333-8444-555555555555".into(),
            cwd: "/tmp".into(),
            modified: 0,
        }
    }

    #[test]
    fn history_denies_unverified_peers_and_scan_is_the_only_read_only_action() {
        let reg = Registry::new(None, None);
        {
            let peer = Peer {
                pid: None,
                scope: Scope::Restricted,
            };
            for action in [
                Action::Scan,
                Action::Search(SearchQuery::default()),
                Action::Resume(entry()),
                Action::ResumeVault(VaultTarget::from(&entry())),
                Action::ChatPoll {
                    session: SessionId(1),
                    offset: 0,
                },
            ] {
                assert_eq!(reg.agent_history(&peer, action), Err(Failure::Denied));
            }
        }
        assert!(super::super::read_only(&Request::AgentHistory(
            Action::Scan
        )));
        assert!(super::super::read_only(&Request::AgentHistory(
            Action::Search(SearchQuery::default())
        )));
        assert!(super::super::read_only(&Request::AgentHistory(
            Action::ChatPoll {
                session: SessionId(1),
                offset: 0,
            }
        )));
        assert!(!super::super::read_only(&Request::AgentHistory(
            Action::Resume(entry())
        )));
        assert!(!super::super::read_only(&Request::AgentHistory(
            Action::ResumeVault(VaultTarget::from(&entry()))
        )));
        let peer = Peer {
            pid: None,
            scope: Scope::Full,
        };
        let mut invalid = entry();
        invalid.id = "--help".into();
        assert_eq!(
            reg.agent_history(&peer, Action::Resume(invalid.clone())),
            Err(Failure::BadRequest)
        );
        assert_eq!(
            reg.agent_history(&peer, Action::ResumeVault(VaultTarget::from(&invalid))),
            Err(Failure::BadRequest)
        );
        assert_eq!(
            reg.agent_history(&peer, Action::Resume(entry())),
            Err(Failure::NoHolder)
        );
        assert_eq!(
            reg.agent_history(
                &peer,
                Action::ResumeVault(VaultTarget {
                    agent: VaultAgent::OpenCode,
                    id: "ses_12345abc".into(),
                    cwd: "/tmp".into(),
                    modified: 0,
                })
            ),
            Err(Failure::NoHolder)
        );
    }

    #[test]
    fn unnegotiated_scan_and_observer_resume_are_rejected_on_wire() {
        use std::time::Duration;
        for observer in [false, true] {
            let (mut client, server) = UnixStream::pair().unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let server_thread = std::thread::spawn(move || {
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
            let mut hello = krill_proto::daemon::client_hello(ipc::ClientRole::App, "history-test");
            hello.features = if observer {
                ipc::FEATURES
            } else {
                FEAT_CONTROL
            };
            client.write_all(&hello.encode().unwrap()).unwrap();
            if observer {
                client
                    .write_all(&roles::Request::Set(Role::Observer).encode().unwrap())
                    .unwrap();
                let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
                assert_eq!(Ack::decode(kind, &body).unwrap(), Ack::Applied);
            }
            let action = if observer {
                Action::Resume(entry())
            } else {
                Action::Scan
            };
            client
                .write_all(&Request::AgentHistory(action).encode().unwrap())
                .unwrap();
            let (kind, body) = ipc::read_frame(&mut client).unwrap().unwrap();
            assert_eq!(
                Reply::decode(kind, &body).unwrap(),
                Reply::Failed(if observer {
                    Failure::Denied
                } else {
                    Failure::BadRequest
                })
            );
            drop(client);
            server_thread.join().unwrap();
        }
    }

    #[test]
    fn resume_vault_agy_preserves_isolated_account_profile_and_records_launch_account() {
        use crate::os::{AsFd as _, OwnedFd};
        use std::sync::Arc;

        use crate::holder::Holder;
        use crate::holder::link::Link;
        use krill_proto::holder::{FromHolder, ToHolder, VERSION};

        let dir = std::env::temp_dir().join(format!("owe753-reg-vault-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let ws = dir.join("workspace");
        let agy_profile = dir.join("profiles/agy/work-slot");
        let conv_id = "55555555-2222-4333-8444-555555555555";
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(
            agy_profile
                .join(".gemini/antigravity-cli/brain")
                .join(conv_id),
        )
        .unwrap();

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
        let (holder, link, _, _) = Holder::connect(OwnedFd::from(krilld_end)).unwrap();
        let reg = Arc::new(Registry::new(Some((holder, Vec::new())), Some(&dir)));
        let reg_reader = Arc::clone(&reg);
        let reader_worker = std::thread::spawn(move || {
            reg_reader.holder.as_ref().unwrap().run(link, |_, _| {});
        });

        let holder_worker = std::thread::spawn(move || {
            let pkt = holder_link.recv().unwrap().unwrap();
            let ToHolder::Spawn { req, id, argv, .. } = ToHolder::decode(pkt.frame()).unwrap()
            else {
                panic!("expected Spawn");
            };
            let args: Vec<_> = argv
                .iter()
                .map(|a| String::from_utf8_lossy(a).into_owned())
                .collect();
            assert!(
                !args.iter().any(|a| a.starts_with("--gemini_dir=")),
                "unexpected --gemini_dir in {args:?}"
            );
            assert_eq!(
                &args[args.len() - 2..],
                ["--conversation", conv_id],
                "args={args:?}"
            );
            let (master, _pty) = UnixStream::pair().unwrap();
            holder_link
                .send(
                    &FromHolder::Spawned { req, id, pid: 900 }.encode().unwrap(),
                    &[master.as_fd()],
                )
                .unwrap();
            id
        });

        let full = Peer {
            pid: None,
            scope: Scope::Full,
        };
        let reply = reg
            .agent_history(
                &full,
                Action::ResumeVault(VaultTarget {
                    agent: VaultAgent::Agy,
                    id: conv_id.into(),
                    cwd: ws.display().to_string(),
                    modified: 1,
                }),
            )
            .unwrap();
        let spawned_id = holder_worker.join().unwrap();
        reader_worker.join().unwrap();
        assert_eq!(
            reply,
            Reply::AgentHistory(Response::Resumed {
                session: spawned_id
            })
        );
        let stored = reg.agents.stored(spawned_id).unwrap().unwrap();
        assert_eq!(stored.profile, "agy");
        assert_eq!(stored.session_id.as_deref(), Some(conv_id));
        let recorded_acc = stored.account.unwrap();
        assert_eq!(recorded_acc.env_key, "ANTIGRAVITY_CLI_HOME");
        assert_eq!(recorded_acc.dir, agy_profile.display().to_string());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn concurrent_resume_vault_for_same_conversation_spawns_only_once() {
        use crate::holder::Holder;
        use crate::holder::link::Link;
        use crate::os::{AsFd as _, OwnedFd};
        use krill_proto::holder::{FromHolder, ToHolder, VERSION};
        use std::sync::{
            Arc, Barrier,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        };
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!(
            "dc23-concurrent-resume-vault-{}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&dir).ok();
        let ws = dir.join("workspace");
        let agy_profile = dir.join("profiles/agy/work-slot");
        let conv_id = "66666666-2222-4333-8444-555555555555";
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(
            agy_profile
                .join(".gemini/antigravity-cli/brain")
                .join(conv_id),
        )
        .unwrap();

        let (krilld_end, holder_end) = UnixStream::pair().unwrap();
        holder_end
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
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
        let (holder, link, _, _) = Holder::connect(OwnedFd::from(krilld_end)).unwrap();
        let reg = Arc::new(Registry::new(Some((holder, Vec::new())), Some(&dir)));
        let reg_reader = Arc::clone(&reg);
        let reader_worker = std::thread::spawn(move || {
            reg_reader.holder.as_ref().unwrap().run(link, |_, _| {});
        });

        let spawn_count = Arc::new(AtomicUsize::new(0));
        let spawn_count_holder = Arc::clone(&spawn_count);
        let done = Arc::new(AtomicBool::new(false));
        let done_holder = Arc::clone(&done);
        let holder_worker = std::thread::spawn(move || {
            let mut keep_ptys = Vec::new();
            while !done_holder.load(Ordering::Acquire) {
                match holder_link.recv() {
                    Ok(Some(pkt)) => {
                        if let Ok(ToHolder::Spawn { req, id, .. }) = ToHolder::decode(pkt.frame()) {
                            spawn_count_holder.fetch_add(1, Ordering::SeqCst);
                            // Hold the first spawn open so the concurrent caller definitely races on the claim.
                            std::thread::sleep(Duration::from_millis(120));
                            let (master, pty) = UnixStream::pair().unwrap();
                            keep_ptys.push(pty);
                            holder_link
                                .send(
                                    &FromHolder::Spawned { req, id, pid: 901 }.encode().unwrap(),
                                    &[master.as_fd()],
                                )
                                .unwrap();
                        }
                    }
                    Err(err)
                        if matches!(
                            err.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) => {}
                    Ok(None) | Err(_) => break,
                }
            }
            keep_ptys
        });

        let start = Arc::new(Barrier::new(2));
        let handles: Vec<_> = (0..2)
            .map(|_| {
                let reg = Arc::clone(&reg);
                let start = Arc::clone(&start);
                let ws_str = ws.display().to_string();
                std::thread::spawn(move || {
                    let full = Peer {
                        pid: None,
                        scope: Scope::Full,
                    };
                    start.wait();
                    reg.agent_history(
                        &full,
                        Action::ResumeVault(VaultTarget {
                            agent: VaultAgent::Agy,
                            id: conv_id.into(),
                            cwd: ws_str,
                            modified: 1,
                        }),
                    )
                })
            })
            .collect();
        let mut results = Vec::new();
        for h in handles {
            results.push(h.join().unwrap().unwrap());
        }
        assert_eq!(results.len(), 2);
        assert_eq!(results[0], results[1]);
        assert_eq!(
            spawn_count.load(Ordering::SeqCst),
            1,
            "concurrent ResumeVault calls must spawn at most one live writer"
        );

        done.store(true, Ordering::Release);
        let _ptys = holder_worker.join().unwrap();
        reader_worker.join().unwrap();
        drop(reg);
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(all(test, target_os = "macos"))]
mod chat_process_tests {
    use super::super::*;
    use krill_proto::agent::Permission;
    use krill_proto::agent_history::ChatItemKind;
    use std::fs::{self, File};
    use std::process::{Child, Command, Stdio};

    struct HeldTranscript(Child);
    impl Drop for HeldTranscript {
        fn drop(&mut self) {
            self.0.kill().ok();
            self.0.wait().ok();
        }
    }

    #[test]
    fn chat_binds_process_owned_transcripts_outside_daemon_account_roots() {
        for profile in ["codex", "claude"] {
            for known_id in [false, true] {
                let dir = std::env::temp_dir().join(format!(
                    "desktop-chat-process-{}-{profile}-{known_id}",
                    std::process::id()
                ));
                fs::remove_dir_all(&dir).ok();
                let path = dir.join("external-account").join(if profile == "codex" {
                    "sessions/2026/10/24/rollout-owned.jsonl"
                } else {
                    "projects/project/owned.jsonl"
                });
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                let sid = "11111111-2222-4333-8444-555555555555";
                let data = if profile == "codex" {
                    format!(
                        "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{sid}\",\"cwd\":\"/same/project\"}}}}\n{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{{\"type\":\"output_text\",\"text\":\"Process owned reply\"}}]}}}}\n"
                    )
                } else {
                    format!(
                        "{{\"sessionId\":\"{sid}\",\"cwd\":\"/same/project\",\"type\":\"assistant\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"Process owned reply\"}}]}}}}\n"
                    )
                };
                fs::write(&path, data).unwrap();
                let path = fs::canonicalize(path).unwrap();
                let child = HeldTranscript(
                    Command::new("/bin/sleep")
                        .arg("30")
                        .stdin(Stdio::from(File::open(&path).unwrap()))
                        .spawn()
                        .unwrap(),
                );
                let state = dir.join("state");
                let reg = Registry::new(None, Some(&state));
                let id = SessionId(993);
                reg.agents
                    .remember_session(
                        id,
                        &control::AgentLaunch {
                            profile: profile.into(),
                            permission: Permission::Manual,
                        },
                        known_id.then(|| sid.into()),
                        b"/same/project".to_vec(),
                        None,
                    )
                    .unwrap();
                let (master, _writer) = UnixStream::pair().unwrap();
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
                        pid: child.0.id(),
                        cwd: "/same/project".into(),
                        wrapped: false,
                    },
                );
                let snap = reg.chat_poll(id, 0);
                assert!(snap.bound, "{profile} known_id={known_id}: {snap:?}");
                assert_eq!(snap.session_id, sid);
                assert_eq!(Path::new(&snap.transcript_path), path);
                assert_eq!(snap.items.len(), 1);
                assert_eq!(snap.items[0].kind, ChatItemKind::Assistant);
                assert_eq!(snap.items[0].text, "Process owned reply");
                let stored = reg.agents.stored(id).unwrap().unwrap();
                assert_eq!(stored.session_id.as_deref(), Some(sid));
                assert_eq!(
                    stored.transcript_path.as_deref().map(Path::new),
                    Some(path.as_path())
                );
                assert!(reg.chat_poll(id, snap.next_offset).items.is_empty());
                // An existing hook identity cannot be overwritten by a different open transcript.
                reg.agents
                    .remember_session(
                        id,
                        &control::AgentLaunch {
                            profile: profile.into(),
                            permission: Permission::Manual,
                        },
                        Some("different-conversation".into()),
                        b"/same/project".to_vec(),
                        None,
                    )
                    .unwrap();
                let mismatch = reg.chat_poll(id, snap.next_offset);
                assert!(!mismatch.bound);
                assert!(mismatch.reset);
                assert!(mismatch.items.is_empty());
                assert_eq!(
                    reg.agents
                        .stored(id)
                        .unwrap()
                        .unwrap()
                        .session_id
                        .as_deref(),
                    Some("different-conversation")
                );
                drop(child);
                drop(reg);
                fs::remove_dir_all(dir).unwrap();
            }
        }
    }
}
