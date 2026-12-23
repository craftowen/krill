//! Agentless empty-shell chat view, provider picker, in-place replacement, and first-prompt delivery tests.
#![cfg(unix)]

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext, px, size};
use krill_app_core::accounts::installed::InstalledAgents;
use krill_app_core::i18n::Language;
use krill_app_core::settings::{self, DefaultViewMode};
use krill_proto::SessionId;
use krill_proto::bots::{BotConfig, BotId, BotSessionKind, BotSessionSummary};
use krill_proto::control::{
    AgentProfile, AgentSettings, AgentState, AgentStatus, Create, Program, Reply, Request,
};
use krill_proto::os::ffi::OsStrExt as _;
use krill_proto::term_modes::Modes;

use super::*;
use crate::shell::handoff::FailKind;
use crate::shell::tests::{open, state_path};

const LOGIN_SESSION: SessionId = SessionId(881);
const AGENT_SESSION: SessionId = SessionId(882);

struct MemorySidebar(krill_app_core::sidebar::Snapshot);
impl krill_app_core::sidebar::Source for MemorySidebar {
    fn fetch(&self) -> std::io::Result<krill_app_core::sidebar::Snapshot> {
        Ok(self.0.clone())
    }
}

struct TempSettingsDir(PathBuf);

impl TempSettingsDir {
    fn new(name: &str) -> Self {
        let dir = state_path(&format!("{name}-settings-dir"));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempSettingsDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn sample_agent_settings() -> AgentSettings {
    AgentSettings {
        permission: krill_proto::agent::Permission::Yolo,
        profiles: vec![
            AgentProfile {
                id: "claude".into(),
                name: "Claude Code".into(),
            },
            AgentProfile {
                id: "codex".into(),
                name: "Codex".into(),
            },
            AgentProfile {
                id: "agy".into(),
                name: "Antigravity".into(),
            },
            AgentProfile {
                id: "opencode".into(),
                name: "OpenCode".into(),
            },
            AgentProfile {
                id: "cursor".into(),
                name: "Cursor CLI".into(),
            },
            AgentProfile {
                id: "my-agent".into(),
                name: "My Custom Agent".into(),
            },
        ],
    }
}

fn open_default_chat_login_shell<'a>(
    cx: &'a mut TestAppContext,
    name: &str,
    installed: &[&str],
    default_agent: &str,
    cwd: Option<&str>,
) -> (
    Entity<Shell>,
    &'a mut VisualTestContext,
    TempSettingsDir,
    PaneId,
) {
    let settings_dir = TempSettingsDir::new(name);
    let dir_path = settings_dir.0.clone();
    let default_agent_owned = default_agent.to_owned();
    let (shell, cx) = open(cx, state_path(name));
    let pane = cx.update(|_, cx| {
        settings::init_at(Some(dir_path), cx);
        settings::edit(cx, move |s| {
            s.default_view_mode = DefaultViewMode::Chat;
            s.default_agent.clone_from(&default_agent_owned);
        });
        let found: BTreeSet<String> = installed.iter().map(|s| (*s).to_owned()).collect();
        cx.set_global(InstalledAgents(Some(found)));
        shell.update(cx, |shell, cx| {
            shell.sidebar_collapsed = true;
            shell.panel_collapsed = true;
            shell.paths = None;
            shell.agents = Some(sample_agent_settings());
            let pane = shell.layout.focused().unwrap();
            let (ours, theirs) = UnixStream::pair().unwrap();
            shell.attach_test(pane, LOGIN_SESSION, ours, cx);
            shell.live.get_mut(&pane).unwrap().sock = Some(theirs);
            shell.layout.set_session(pane, LOGIN_SESSION);
            shell.layout.set_launch(
                pane,
                Create {
                    account: None,
                    program: Program::Login,
                    cwd: cwd
                        .map(|p| std::path::Path::new(p).as_os_str().as_bytes().to_vec())
                        .unwrap_or_default(),
                    cols: 80,
                    rows: 24,
                },
            );
            cx.notify();
            pane
        })
    });
    cx.simulate_resize(size(px(900.), px(680.)));
    cx.run_until_parked();
    (shell, cx, settings_dir, pane)
}

#[gpui::test]
fn chat_without_agent_detection_distinguishes_plain_shell_agents_and_bots(cx: &mut TestAppContext) {
    let (shell, cx, _dir, pane) = open_default_chat_login_shell(
        cx,
        "chat-empty-detect",
        &["claude", "codex"],
        "claude",
        None,
    );
    let key = local_key(LOGIN_SESSION);

    shell.read_with(cx, |shell, cx| {
        assert!(shell.is_pane_chat_view(pane, cx));
        assert!(
            shell.is_chat_without_agent(&key, cx),
            "plain login shell under DefaultViewMode::Chat must be detected as agentless"
        );
    });

    // Even under DefaultViewMode::Terminal, an explicit Program::Login shell switched to Chat
    // is still detected as agentless.
    cx.update(|_, cx| {
        settings::edit(cx, |s| {
            s.default_view_mode = DefaultViewMode::Terminal;
        });
        shell.update(cx, |shell, cx| {
            shell.layout.set_chat_view(pane, true);
            assert!(shell.is_pane_chat_view(pane, cx));
            assert!(shell.is_chat_without_agent(&key, cx));
        });
        settings::edit(cx, |s| {
            s.default_view_mode = DefaultViewMode::Chat;
        });
    });

    // Program::Agent on pane launch marks the session as an agent session even before transcript binds.
    shell.update(cx, |shell, cx| {
        shell.layout.set_launch(
            pane,
            Create {
                account: None,
                program: Program::Agent {
                    id: "claude".into(),
                },
                cwd: Vec::new(),
                cols: 80,
                rows: 24,
            },
        );
        assert!(!shell.is_chat_without_agent(&key, cx));
        shell.layout.set_launch(
            pane,
            Create {
                account: None,
                program: Program::Login,
                cwd: Vec::new(),
                cols: 80,
                rows: 24,
            },
        );
        assert!(shell.is_chat_without_agent(&key, cx));
    });

    // Sidebar agent status marks it as having an active agent even when unbound.
    shell.update(cx, |shell, cx| {
        shell.sidebar.update(cx, |sidebar, cx| {
            sidebar.connect_source(
                Arc::new(MemorySidebar(krill_app_core::sidebar::Snapshot {
                    sessions: vec![krill_app_core::sidebar::Session {
                        id: LOGIN_SESSION,
                        status: AgentStatus {
                            state: AgentState::Waiting,
                            agent: "codex".into(),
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
    shell.read_with(cx, |shell, cx| {
        assert!(!shell.is_chat_without_agent(&key, cx));
    });

    // Clear sidebar status, verify bound transcript also excludes agentless mode.
    shell.update(cx, |shell, cx| {
        shell.sidebar.update(cx, |sidebar, cx| {
            sidebar.connect_source(
                Arc::new(MemorySidebar(krill_app_core::sidebar::Snapshot::default())),
                cx,
            );
        });
    });
    cx.run_until_parked();
    shell.update(cx, |shell, cx| {
        shell.apply_chat_poll(
            LOGIN_SESSION,
            ChatPollSnapshot {
                bound: true,
                ..Default::default()
            },
        );
        assert!(!shell.is_chat_without_agent(&key, cx));
    });

    // Bot session is never treated as an agentless plain shell.
    shell.update(cx, |shell, cx| {
        shell.chat.logs.remove(&key);
        assert!(shell.is_chat_without_agent(&key, cx));
        let cfg = BotConfig::new(
            BotId::new("bot-empty-check").unwrap(),
            "Bot Empty Check",
            "claude",
            1_700_000_000_000,
        )
        .unwrap();
        let home_summary = BotSessionSummary {
            session_id: LOGIN_SESSION,
            bot_id: cfg.id.clone(),
            link_id: None,
            pid: 4200,
            live: true,
            working: false,
            label: "Bot Empty Check".into(),
            created_at_ms: 1_700_000_000_001,
            kind: BotSessionKind::Home,
            last_error: None,
            last_message: None,
            last_activity_at_ms: 0,
            engine_mode: krill_proto::bots::BotEngineMode::Pty,
            lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
            active_agent_id: None,
            staged_agent_id: None,
        };
        let row = krill_bots_ui::bots::rpc::sidebar_snapshot(&[cfg], &[], &[], &[home_summary])
            .bots
            .remove(0);
        shell.apply_sidebar_state(0, vec![row], Vec::new(), cx);
        assert!(
            !shell.is_chat_without_agent(&key, cx),
            "bot sessions must never be classified as agentless plain shells"
        );
    });
}

#[gpui::test]
fn chat_empty_no_agent_lists_installed_providers_and_switches_to_terminal(cx: &mut TestAppContext) {
    let (shell, cx, _dir, pane) = open_default_chat_login_shell(
        cx,
        "chat-empty-ui-list",
        &["claude", "codex", "opencode"],
        "claude",
        Some("/tmp/krill-empty-ui"),
    );

    assert!(cx.debug_bounds("desktop-chat-overlay").is_some());
    assert!(cx.debug_bounds("chat-empty").is_some());
    assert!(cx.debug_bounds("chat-empty-no-agent").is_some());
    assert!(cx.debug_bounds("chat-empty-providers").is_some());
    assert!(cx.debug_bounds("chat-empty-provider-claude").is_some());
    assert!(cx.debug_bounds("chat-empty-provider-codex").is_some());
    assert!(cx.debug_bounds("chat-empty-provider-opencode").is_some());
    assert!(
        cx.debug_bounds("chat-empty-provider-my-agent").is_some(),
        "custom user profiles in self.agents must stay listed"
    );
    assert!(
        cx.debug_bounds("chat-empty-provider-agy").is_none(),
        "uninstalled built-in providers must be filtered out"
    );
    assert!(cx.debug_bounds("chat-empty-provider-cursor").is_none());

    // Clicking the central "Switch to Terminal" button switches the pane to Terminal.
    let switch_btn = cx.debug_bounds("chat-empty-switch-terminal").unwrap();
    cx.simulate_click(switch_btn.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("desktop-chat-overlay").is_none());
    shell.read_with(cx, |shell, cx| {
        assert!(!shell.is_pane_chat_view(pane, cx));
    });

    // Returning to Chat with an agent configured hides the no-agent empty state.
    shell.update(cx, |shell, cx| {
        shell.layout.set_chat_view(pane, true);
        shell.apply_chat_poll(
            LOGIN_SESSION,
            ChatPollSnapshot {
                agent: "claude".into(),
                bound: false,
                ..Default::default()
            },
        );
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-empty").is_some());
    assert!(cx.debug_bounds("chat-empty-no-agent").is_none());
    assert!(cx.debug_bounds("chat-empty-providers").is_none());
}

#[gpui::test]
fn chat_empty_provider_button_replaces_pane_in_place_preserving_cwd_chat_view_and_draft(
    cx: &mut TestAppContext,
) {
    let cwd = "/tmp/krill-chat-empty-cwd";
    let (shell, cx, _dir, pane) = open_default_chat_login_shell(
        cx,
        "chat-empty-click-launch",
        &["claude", "codex"],
        "claude",
        Some(cwd),
    );
    let closed_ids = Arc::new(Mutex::new(Vec::<SessionId>::new()));
    let closed_rec = closed_ids.clone();
    let initial_tabs = shell.read_with(cx, |shell, _| shell.layout.tabs().len());

    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.close_call = Some(Arc::new(move |req| {
                if let Request::Close { session } = req {
                    closed_rec.lock().unwrap().push(*session);
                }
                Ok(Reply::Closed)
            }));
            let input = shell.ensure_chat_input(local_key(LOGIN_SESSION), window, cx);
            input.update(cx, |state, cx| {
                state.set_value("keep my unsent draft", window, cx);
            });
            cx.notify();
        });
    });
    cx.run_until_parked();

    let codex_btn = cx.debug_bounds("chat-empty-provider-codex").unwrap();
    cx.simulate_click(codex_btn.center(), Modifiers::default());
    cx.run_until_parked();

    shell.read_with(cx, |shell, _| {
        assert_eq!(
            shell.layout.tabs().len(),
            initial_tabs,
            "launching provider from empty chat must replace pane in place, not open a new tab"
        );
        assert_eq!(shell.layout.focused(), Some(pane));
        assert_eq!(shell.layout.session(pane), None);
        assert_eq!(shell.layout.chat_view(pane), Some(true));
        let launch = shell.layout.launch(pane).expect("pane launch must be set");
        assert_eq!(launch.program, Program::Agent { id: "codex".into() });
        assert_eq!(launch.cwd, std::path::Path::new(cwd).as_os_str().as_bytes());
    });
    assert_eq!(*closed_ids.lock().unwrap(), vec![LOGIN_SESSION]);

    // Simulate daemon attaching the newly created agent session; carried draft must appear in its composer.
    shell.update(cx, |shell, cx| {
        let (ours, theirs) = UnixStream::pair().unwrap();
        shell.attach_test(pane, AGENT_SESSION, ours, cx);
        shell.live.get_mut(&pane).unwrap().sock = Some(theirs);
        shell.layout.set_session(pane, AGENT_SESSION);
        cx.notify();
    });
    cx.run_until_parked();

    shell.read_with(cx, |shell, cx| {
        assert!(shell.is_pane_chat_view(pane, cx));
        assert_eq!(shell.layout.chat_view(pane), Some(true));
        assert!(!shell.is_chat_without_agent(&local_key(AGENT_SESSION), cx));
        let restored = shell
            .chat
            .inputs
            .get(&local_key(AGENT_SESSION))
            .map(|(inp, _)| inp.read(cx).value().to_string());
        assert_eq!(restored.as_deref(), Some("keep my unsent draft"));
    });
}

#[gpui::test]
fn chat_composer_provider_picker_selects_provider_and_launches_with_first_prompt(
    cx: &mut TestAppContext,
) {
    let cwd = "/tmp/krill-chat-first-prompt";
    let (shell, cx, _dir, pane) = open_default_chat_login_shell(
        cx,
        "chat-composer-provider-first-prompt",
        &["claude", "codex", "agy"],
        "codex",
        Some(cwd),
    );
    let key = local_key(LOGIN_SESSION);

    // Default provider pre-selects settings.default_agent ("codex") when installed.
    shell.read_with(cx, |shell, cx| {
        let resolved = shell.resolved_selected_chat_provider(&key, cx);
        assert_eq!(
            resolved.as_ref().map(|(id, _)| id.as_str()),
            Some("codex"),
            "default_agent must be pre-selected"
        );
        assert_eq!(shell.chat_submit_blocked_reason(&key, cx), None);
    });
    assert!(
        cx.debug_bounds("chat-composer-effort").is_none(),
        "effort chip must stay hidden when no agent is running"
    );

    // Click bottom model/provider chip -> opens provider picker (not model picker).
    let chip = cx.debug_bounds("chat-composer-model").unwrap();
    cx.simulate_click(chip.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-provider-picker").is_some());
    assert!(cx.debug_bounds("chat-model-picker").is_none());

    // Keyboard stepping inside provider picker selects next provider and accepts it.
    shell.update(cx, |shell, cx| {
        assert!(shell.step_chat_model_picker(&key, 1, cx));
        assert!(shell.accept_chat_model_picker(&key, cx));
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-provider-picker").is_none());
    shell.read_with(cx, |shell, cx| {
        assert_eq!(
            shell
                .resolved_selected_chat_provider(&key, cx)
                .map(|(id, _)| id),
            Some("agy".to_owned())
        );
    });

    // Re-open and pick via click as well (choose "claude", then back to "agy").
    let chip = cx.debug_bounds("chat-composer-model").unwrap();
    cx.simulate_click(chip.center(), Modifiers::default());
    cx.run_until_parked();
    let agy_opt = cx.debug_bounds("chat-provider-option-agy").unwrap();
    cx.simulate_click(agy_opt.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-provider-picker").is_none());

    // Type a multiline first prompt and submit.
    let sent = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let sent_cap = sent.clone();
    let ready_seen = Arc::new(Mutex::new(Vec::<SessionId>::new()));
    let ready_cap = ready_seen.clone();
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.chat.send_input = Some(Box::new(move |bytes| {
                sent_cap.lock().unwrap().push(bytes);
                true
            }));
            shell.chat.launch_ready_hook = Some(Arc::new(move |sid| {
                ready_cap.lock().unwrap().push(sid);
                Ok(())
            }));
            let input = shell.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |state, cx| {
                state.set_value("첫 줄 요청\nsecond line prompt", window, cx);
            });
            shell.submit_chat_prompt(&key, window, cx);
        });
    });
    cx.run_until_parked();

    // Nothing was written into the old login shell PTY; pane is now launching Program::Agent("agy").
    assert!(
        sent.lock().unwrap().is_empty(),
        "plain shell PTY must never receive prompt text"
    );
    shell.read_with(cx, |shell, _| {
        assert_eq!(shell.layout.session(pane), None);
        assert_eq!(shell.layout.chat_view(pane), Some(true));
        let launch = shell.layout.launch(pane).unwrap();
        assert_eq!(launch.program, Program::Agent { id: "agy".into() });
        assert_eq!(launch.cwd, std::path::Path::new(cwd).as_os_str().as_bytes());
        assert!(shell.chat.launch_prompt_tasks.contains_key(&pane));
    });

    // Simulate daemon attaching the newly launched agent session with bracketed paste enabled.
    shell.update(cx, |shell, cx| {
        let (ours, theirs) = UnixStream::pair().unwrap();
        shell.attach_test(pane, AGENT_SESSION, ours, cx);
        let live = shell.live.get_mut(&pane).unwrap();
        live.sock = Some(theirs);
        live.target = Some(krill_app_core::hosts::HostTarget::local(
            krill_proto::daemon::Paths {
                socket: "/fake/socket".into(),
                holder: "/fake/holder".into(),
                krilld: "/fake/krilld".into(),
            },
        ));
        shell.on_frame(
            pane,
            krill_proto::term_modes::TERM_MODES,
            &postcard::to_stdvec(&Modes {
                flags: Modes::BRACKETED_PASTE,
                kitty: 0,
            })
            .unwrap(),
            cx,
        );
        shell.layout.set_session(pane, AGENT_SESSION);
        cx.notify();
    });
    cx.executor().advance_clock(Duration::from_millis(60));
    cx.run_until_parked();

    assert_eq!(*ready_seen.lock().unwrap(), vec![AGENT_SESSION]);
    assert_eq!(
        *sent.lock().unwrap(),
        vec![
            "\x1b[200~첫 줄 요청\nsecond line prompt\x1b[201~"
                .as_bytes()
                .to_vec()
        ]
    );
    shell.read_with(cx, |shell, _| {
        assert_eq!(
            shell
                .chat
                .pending_prompts
                .get(&local_key(AGENT_SESSION))
                .map(Vec::len),
            Some(1),
            "optimistic pending card must be visible while delivering first prompt"
        );
    });

    // After PASTE_SUBMIT_DELAY, Enter (\r) is sent and confirmed.
    cx.executor().advance_clock(Duration::from_millis(260));
    cx.run_until_parked();
    assert_eq!(
        *sent.lock().unwrap(),
        vec![
            "\x1b[200~첫 줄 요청\nsecond line prompt\x1b[201~"
                .as_bytes()
                .to_vec(),
            b"\r".to_vec(),
        ]
    );
    shell.read_with(cx, |shell, _| {
        let new_key = local_key(AGENT_SESSION);
        assert!(!shell.chat.launch_prompt_tasks.contains_key(&pane));
        assert!(!shell.chat.prompt_failed.contains(&new_key));
        assert!(
            shell
                .chat
                .pending_prompts
                .get(&new_key)
                .is_none_or(Vec::is_empty),
            "pending prompt must be confirmed and cleared once delivery finishes"
        );
    });
}

#[gpui::test]
fn chat_composer_first_prompt_boot_failure_restores_draft_without_writing_pty(
    cx: &mut TestAppContext,
) {
    let (shell, cx, _dir, pane) = open_default_chat_login_shell(
        cx,
        "chat-first-prompt-boot-fail",
        &["claude"],
        "claude",
        Some("/tmp/krill-boot-fail"),
    );
    let key = local_key(LOGIN_SESSION);
    let sent = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let sent_cap = sent.clone();

    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.chat.send_input = Some(Box::new(move |bytes| {
                sent_cap.lock().unwrap().push(bytes);
                true
            }));
            shell.chat.launch_ready_hook = Some(Arc::new(|_| Err(FailKind::Blocked)));
            let input = shell.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |state, cx| {
                state.set_value("restore me on trust prompt", window, cx);
            });
            shell.submit_chat_prompt(&key, window, cx);
        });
    });
    cx.run_until_parked();

    shell.update(cx, |shell, cx| {
        let (ours, theirs) = UnixStream::pair().unwrap();
        shell.attach_test(pane, AGENT_SESSION, ours, cx);
        shell.live.get_mut(&pane).unwrap().sock = Some(theirs);
        shell.layout.set_session(pane, AGENT_SESSION);
        cx.notify();
    });
    cx.executor().advance_clock(Duration::from_millis(60));
    cx.run_until_parked();

    assert!(
        sent.lock().unwrap().is_empty(),
        "blocked boot must never write first prompt into PTY"
    );
    shell.read_with(cx, |shell, cx| {
        let new_key = local_key(AGENT_SESSION);
        assert!(!shell.chat.launch_prompt_tasks.contains_key(&pane));
        assert!(
            shell
                .chat
                .pending_prompts
                .get(&new_key)
                .is_none_or(Vec::is_empty),
            "unsent pending prompt card must be removed on boot failure"
        );
        assert!(shell.chat.prompt_failed.contains(&new_key));
        assert!(shell.chat.prompt_error_messages.contains_key(&new_key));
        let restored = shell
            .chat
            .inputs
            .get(&new_key)
            .map(|(inp, _)| inp.read(cx).value().to_string());
        assert_eq!(restored.as_deref(), Some("restore me on trust prompt"));
    });
    assert!(cx.debug_bounds("chat-prompt-error").is_some());
}

#[gpui::test]
fn chat_composer_blocks_submit_when_no_provider_available_or_selected(cx: &mut TestAppContext) {
    let (shell, cx, _dir, pane) = open_default_chat_login_shell(
        cx,
        "chat-no-provider-blocked",
        &[],
        "",
        Some("/tmp/krill-no-provider"),
    );
    let key = local_key(LOGIN_SESSION);
    let sent = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let sent_cap = sent.clone();

    // Remove custom profile so zero providers are available.
    shell.update(cx, |shell, cx| {
        if let Some(agents) = &mut shell.agents {
            agents.profiles.retain(|p| p.id != "my-agent");
        }
        shell.chat.send_input = Some(Box::new(move |bytes| {
            sent_cap.lock().unwrap().push(bytes);
            true
        }));
        cx.notify();
    });
    cx.run_until_parked();

    shell.read_with(cx, |shell, cx| {
        assert!(shell.available_chat_providers(&key.0, cx).is_empty());
        assert_eq!(
            shell.chat_submit_blocked_reason(&key, cx),
            Some(ChatSubmitBlock::NoAgent)
        );
    });
    assert!(cx.debug_bounds("chat-empty-no-agent").is_some());
    assert!(cx.debug_bounds("chat-empty-providers").is_none());
    assert!(cx.debug_bounds("chat-no-agent-block").is_some());
    assert!(cx.debug_bounds("chat-no-agent-switch-terminal").is_some());

    // Opening provider picker shows empty-providers notice instead of model picker; clicking chip again closes it.
    let chip = cx.debug_bounds("chat-composer-model").unwrap();
    cx.simulate_click(chip.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-provider-picker").is_some());
    assert!(cx.debug_bounds("chat-provider-picker-empty").is_some());
    cx.simulate_click(chip.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-provider-picker").is_none());

    // Submitting text or `/clear` must be blocked and never write to zsh PTY.
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            let input = shell.ensure_chat_input(key.clone(), window, cx);
            input.update(cx, |state, cx| {
                state.set_value("rm -rf /tmp/must-not-run", window, cx);
            });
            shell.submit_chat_prompt(&key, window, cx);
            shell.execute_chat_clear(&key, pane, Some(window), cx);
        });
    });
    cx.run_until_parked();

    assert!(
        sent.lock().unwrap().is_empty(),
        "blocked agentless composer must write zero bytes to login shell"
    );
    shell.read_with(cx, |shell, cx| {
        assert_eq!(shell.layout.session(pane), Some(LOGIN_SESSION));
        let draft = shell.chat.inputs[&key].0.read(cx).value().to_string();
        assert_eq!(draft, "rm -rf /tmp/must-not-run");
    });

    // Even if providers exist, explicit empty selection (`""`) also blocks submit and keeps PTY silent.
    cx.update(|window, cx| {
        cx.set_global(InstalledAgents(Some(
            ["claude"].into_iter().map(str::to_owned).collect(),
        )));
        shell.update(cx, |shell, cx| {
            shell
                .chat
                .selected_providers
                .insert(key.clone(), String::new());
            assert_eq!(
                shell.chat_submit_blocked_reason(&key, cx),
                Some(ChatSubmitBlock::NoAgent)
            );
            shell.submit_chat_prompt(&key, window, cx);
        });
    });
    cx.run_until_parked();
    assert!(sent.lock().unwrap().is_empty());
    shell.read_with(cx, |shell, _| {
        assert_eq!(shell.layout.session(pane), Some(LOGIN_SESSION));
    });

    // Clicking the blocked strip's "Switch to Terminal" button switches to Terminal.
    let switch = cx.debug_bounds("chat-no-agent-switch-terminal").unwrap();
    cx.simulate_click(switch.center(), Modifiers::default());
    cx.run_until_parked();
    shell.read_with(cx, |shell, cx| {
        assert!(!shell.is_pane_chat_view(pane, cx));
    });
}

#[gpui::test]
fn chat_empty_overlay_center_click_focuses_pane_without_switching_terminal_in_en_and_ko(
    cx: &mut TestAppContext,
) {
    for (idx, lang) in [Language::En, Language::Ko].into_iter().enumerate() {
        let (view, cx) = open(cx, state_path(&format!("chat-empty-center-focus-{idx}")));
        cx.update(|window, cx| {
            krill_app_core::settings::set_language(lang, cx);
            window.activate_window();
        });
        cx.run_until_parked();

        let p0 = view.read_with(cx, |s, _| s.layout.active_tab().focused);
        cx.simulate_keystrokes("cmd-d");
        cx.run_until_parked();
        let term_pane = view.read_with(cx, |s, _| s.layout.active_tab().focused);
        assert_ne!(p0, term_pane);

        let (ours, _theirs) = UnixStream::pair().unwrap();
        cx.update(|_, cx| {
            view.update(cx, |s, cx| {
                s.attach_test(term_pane, SessionId(770 + idx as u64), ours, cx);
                s.layout.set_session(term_pane, SessionId(770 + idx as u64));
                s.layout.set_chat_view(term_pane, true);
                s.layout.focus(p0);
                cx.notify();
            });
        });
        cx.run_until_parked();

        let overlay = cx.debug_bounds("desktop-chat-overlay").unwrap();
        cx.simulate_click(overlay.center(), Modifiers::default());
        cx.run_until_parked();

        assert_eq!(
            view.read_with(cx, |s, _| s.layout.focused()),
            Some(term_pane),
            "clicking center of inactive empty chat pane must focus it ({lang:?})"
        );
        assert!(
            view.read_with(cx, |s, cx| s.is_pane_chat_view(term_pane, cx)),
            "clicking center of empty chat pane must not hit Switch to Terminal ({lang:?})"
        );
        assert!(
            cx.update(|window, cx| view.read(cx).chat_pane_has_focus(term_pane, window, cx)),
            "chat composer must receive focus when clicking empty chat center ({lang:?})"
        );
    }
}

#[test]
fn chat_empty_provider_i18n_ko_and_en_messages_are_present() {
    for msg in [
        ctext::NO_AGENT_TITLE,
        ctext::NO_AGENT_SUBTITLE,
        ctext::NO_AGENT_NONE_INSTALLED,
        ctext::NO_AGENT_NONE_INSTALLED_SHORT,
        ctext::NO_AGENT_SUBMIT_BLOCKED,
        ctext::SWITCH_TO_TERMINAL,
        ctext::PROVIDER_PICKER_TITLE,
        ctext::PROVIDER_CHIP_LABEL,
        ctext::START_AND_SEND,
    ] {
        let ko = msg.in_language(Language::Ko);
        let en = msg.in_language(Language::En);
        assert!(!ko.trim().is_empty(), "empty Ko message");
        assert!(!en.trim().is_empty(), "empty En message");
        assert_ne!(ko, en, "Ko and En copy must both be localized: {ko}");
    }
}
