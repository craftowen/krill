//! MK-076 보안 강화 UI 연결(링크 팝오버, 제목 제어문자 필터, 여러 줄 붙여넣기 경고, Secure Keyboard Entry).
//! `shell.rs` 병합 충돌을 줄이려고 동작·그리기를 이 모듈에 둔다.

use std::time::Duration;

use gpui::{AnyElement, App, Context, Pixels, Point, Window, actions, div, prelude::*, px};
use gpui_component::Sizable as _;
use gpui_component::button::{Button, ButtonVariants as _};
use krill_app_core::keys;
use krill_app_core::layout::PaneId;
use krill_app_core::security::{LinkMenu, PastePlan, PendingPaste, plan_paste, text as sec_text};
use krill_proto::input::Now;
use krill_term::paste::{DropPolicy, ShellFamily};

use super::Shell;

actions!(security, [ToggleSecureInput]);

pub(super) fn bind_keys(cx: &mut App) {
    crate::set_menus(&krill_app_core::security::State::default(), cx);
}

/// 링크 팝오버 최대 폭. 긴 URL은 한 줄로 줄여 보이고 복사·열기는 전체 URL을 쓴다.
const LINK_MENU_WIDTH: Pixels = px(420.);

/// Bound clipboard-owner stalls, image conversion and filesystem preparation together.
const PASTE_PREPARATION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Remote clipboard uploads (TIFF->PNG conversion + chunked SSH / tunnel transfer) need a longer budget.
const REMOTE_PASTE_PREPARATION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

#[derive(Clone)]
pub(crate) struct RemoteUploadTarget {
    pub ssh_host: Option<krill_app_core::ssh_hosts::SshHost>,
    pub host_target: Option<krill_app_core::hosts::HostTarget>,
    /// Remote daemon runs on Windows: no `/bin/sh`, so stage via PowerShell + `RemoteFs`.
    pub windows: bool,
}

#[derive(Default)]
pub(super) struct PasteQueue {
    next: u64,
    entries: std::collections::VecDeque<QueuedInput>,
    /// 진행 중인 원격 파일·이미지 붙여넣기/드롭 업로드 요청 ID 집합(상태바 `Sending` 표시용).
    sending_remote: std::collections::BTreeSet<u64>,
}
impl PasteQueue {
    pub(super) fn has_pending_for(&self, pane: PaneId) -> bool {
        self.entries.iter().any(|entry| entry.pane == pane)
    }

    pub(super) fn pending_panes(&self) -> std::collections::BTreeSet<PaneId> {
        self.entries.iter().map(|entry| entry.pane).collect()
    }

    pub(super) fn sending_remote_count(&self) -> usize {
        self.sending_remote.len()
    }

    /// 칸이 첫 세션을 배정받으면 그 전에 들어온 `session == None` 항목을 모두 그 첫 세션에 묶는다(APP-RUNTIME-003).
    pub(super) fn bind_first_session(&mut self, pane: PaneId, session: krill_proto::SessionId) {
        for entry in &mut self.entries {
            if entry.pane == pane && entry.session.is_none() {
                entry.session = Some(session);
            }
        }
    }
}

struct QueuedInput {
    pane: PaneId,
    host: krill_app_core::hosts::HostId,
    creation: std::sync::Arc<std::sync::Mutex<super::close::Creation>>,
    /// 큐에 넣을 때 칸이 붙어 있던 세션. 첫 세션에 붙기 전이면 `None`이고 그 칸의 첫 세션에 전달된다(APP-RUNTIME-003).
    session: Option<krill_proto::SessionId>,
    kind: QueuedKind,
    attachment: bool,
    files: bool,
    drop_policy: Option<DropPolicy>,
    /// 붙여넣을 로컬 파일 경로. 준비 중 칸의 셸·에이전트가 바뀌면 이 경로를 지금 정책으로 다시 맞춘다.
    paths: Vec<std::path::PathBuf>,
}
impl QueuedInput {
    fn targets(&self, shell: &Shell) -> bool {
        shell.layout.pane_exists(self.pane)
            && shell.layout.host(self.pane) == &self.host
            && shell.live.get(&self.pane).is_some_and(|live| {
                !live.pane.is_cold()
                    && std::sync::Arc::ptr_eq(&self.creation, &live.creation)
                    && self
                        .session
                        .is_none_or(|session| live.pane.session() == Some(session))
            })
    }
}
enum PreparedPaste {
    Pending,
    Ready(Option<Vec<u8>>),
    /// 여러 줄 붙여넣기 경고에 걸려 사용자 확인을 기다린다. 큐 머리에 남아 그 칸의 뒤 입력을 막는다(APP-RUNTIME-002).
    Confirming(PendingPaste),
}
enum QueuedKind {
    Paste(u64, PreparedPaste),
    Bytes(Vec<u8>),
}

impl Shell {
    fn mark_file_paste(&mut self, id: u64, paths: &[std::path::PathBuf]) {
        for entry in &mut self.paste_queue.entries {
            if matches!(entry.kind, QueuedKind::Paste(request, _) if request == id) {
                entry.files = true;
                entry.paths = paths.to_vec();
            }
        }
    }

    pub(super) fn begin_remote_upload(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.paste_queue.sending_remote.insert(id) {
            cx.notify();
        }
    }

    fn end_remote_upload(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        let removed = self.paste_queue.sending_remote.remove(&id);
        if removed {
            cx.notify();
        }
        removed
    }

    pub(super) fn drop_policy_for(&self, pane: PaneId, cx: &App) -> DropPolicy {
        use krill_proto::control::Program;
        let family = |name: &str| {
            let name = name
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(name)
                .to_ascii_lowercase();
            match name.trim_end_matches(".exe") {
                "cmd" => Some(ShellFamily::Cmd),
                "pwsh" | "powershell" => Some(ShellFamily::PowerShell),
                "sh" | "bash" | "zsh" | "fish" => Some(ShellFamily::Posix),
                _ => None,
            }
        };
        let launch = self.layout.launch(pane).map(|launch| &launch.program);
        let custom_shell = match launch {
            Some(Program::Custom { program, .. }) => {
                std::str::from_utf8(program).ok().and_then(family)
            }
            _ => None,
        };
        let status = self.layout.session(pane).and_then(|session| {
            self.sidebar
                .read(cx)
                .session_on(self.layout.host(pane), session)
        });
        let foreground = status.and_then(|session| session.status.foreground.as_deref());
        let observed = status.and_then(|session| session.status.root_shell.as_deref());
        let attachment_agent = |id: &str| {
            let exe = krill_proto::agent::executable_id(id);
            matches!(exe, "claude" | "codex") || exe.to_ascii_lowercase().starts_with("codex-")
        };
        let is_unix_agent = |name: &str| {
            krill_proto::agent::is_known_agent_process(name)
                || krill_proto::agent::executable_id(name).eq_ignore_ascii_case("gemini")
        };
        let is_script_runtime = |name: &str| {
            matches!(
                krill_proto::agent::executable_id(name)
                    .to_ascii_lowercase()
                    .as_str(),
                "node" | "nodejs" | "bun" | "deno"
            )
        };
        let active_agent = status
            .map(|session| session.status.agent.as_str())
            .filter(|agent| !agent.is_empty());
        let runtime_foreground = foreground.is_some_and(is_script_runtime)
            || (foreground.is_none()
                && observed.is_some_and(|root| is_script_runtime(&root.program)));
        let unix_agent = foreground.is_some_and(is_unix_agent)
            || observed.is_some_and(|root| is_unix_agent(&root.program))
            || (runtime_foreground && active_agent.is_some_and(is_unix_agent));
        let shell = foreground
            .and_then(family)
            .or_else(|| observed.and_then(|root| family(&root.program)))
            .or(custom_shell)
            .unwrap_or_else(|| {
                if let Some(root) = observed {
                    match root.os {
                        krill_proto::control::ShellOs::Windows => ShellFamily::WindowsUnknown,
                        krill_proto::control::ShellOs::Unix if unix_agent => ShellFamily::Posix,
                        krill_proto::control::ShellOs::Unix => ShellFamily::Unknown,
                    }
                } else if self.layout.host(pane).is_remote() {
                    ShellFamily::Unknown
                } else if cfg!(windows) {
                    ShellFamily::WindowsUnknown
                } else {
                    ShellFamily::Posix
                }
            });
        let image_attachments = if foreground.and_then(family).is_some() {
            // An interactive tool shell owns the input while the provider waits.
            false
        } else {
            match launch {
                Some(Program::Agent { id }) => krill_proto::agent::decode_agent_program_id(id)
                    .is_ok_and(|(id, _)| attachment_agent(id)),
                _ => {
                    foreground.is_some_and(attachment_agent)
                        || observed.is_some_and(|root| attachment_agent(&root.program))
                        || (runtime_foreground && active_agent.is_some_and(attachment_agent))
                }
            }
        };
        DropPolicy {
            shell,
            image_attachments,
            windows_images: observed.map_or(
                cfg!(windows) && !self.layout.host(pane).is_remote(),
                |root| {
                    root.os == krill_proto::control::ShellOs::Windows
                        && !matches!(
                            krill_proto::agent::executable_id(&root.program)
                                .to_ascii_lowercase()
                                .as_str(),
                            "wsl" | "wslhost" | "ssh"
                        )
                },
            ),
        }
    }

    pub(super) fn input_policy_for(
        &self,
        pane: PaneId,
        cx: &App,
    ) -> krill_term::paste::InputPolicy {
        use krill_proto::control::Program;
        use krill_term::paste::InputPolicy;
        let status = self.layout.session(pane).and_then(|session| {
            self.sidebar
                .read(cx)
                .session_on(self.layout.host(pane), session)
        });
        let windows = status
            .and_then(|session| session.status.root_shell.as_deref())
            .map_or(
                cfg!(windows) && !self.layout.host(pane).is_remote(),
                |root| root.os == krill_proto::control::ShellOs::Windows,
            );
        if !windows {
            return InputPolicy::ByteStream;
        }
        if status
            .and_then(|session| session.status.root_shell.as_deref())
            .is_some_and(|root| {
                matches!(
                    krill_proto::agent::executable_id(&root.program)
                        .to_ascii_lowercase()
                        .as_str(),
                    "wsl" | "wslhost" | "ssh"
                )
            })
        {
            // The daemon's OS does not describe the consumer behind a nested
            // WSL/SSH byte stream. Never apply native console input-record rules.
            return InputPolicy::ByteStream;
        }
        let policy = |name: &str| {
            let name = krill_proto::agent::executable_id(name).to_ascii_lowercase();
            match name.as_str() {
                "codex" => InputPolicy::WindowsCodex,
                "pi" => InputPolicy::WindowsPi,
                _ => InputPolicy::ByteStream,
            }
        };
        if let Some(foreground) = status.and_then(|session| session.status.foreground.as_deref()) {
            let detected = policy(foreground);
            if detected != InputPolicy::ByteStream {
                return detected;
            }
            if matches!(
                krill_proto::agent::executable_id(foreground)
                    .to_ascii_lowercase()
                    .as_str(),
                "cmd" | "pwsh" | "powershell" | "bash" | "zsh" | "sh" | "fish" | "wsl" | "ssh"
            ) {
                return InputPolicy::ByteStream;
            }
        }
        match self.layout.launch(pane).map(|launch| &launch.program) {
            Some(Program::Agent { id }) => {
                let id = krill_proto::agent::decode_agent_program_id(id)
                    .map_or(id.as_str(), |(id, _)| id);
                policy(id)
            }
            Some(Program::Custom { program, .. }) => {
                std::str::from_utf8(program).map_or(InputPolicy::ByteStream, policy)
            }
            _ => InputPolicy::ByteStream,
        }
    }

    pub(super) fn plan_terminal_paste(
        &self,
        pane: PaneId,
        bytes: &[u8],
        modes: krill_proto::term_modes::Modes,
        cx: &App,
    ) -> PastePlan {
        let policy = self.input_policy_for(pane, cx);
        if policy == krill_term::paste::InputPolicy::WindowsCodex {
            PastePlan::Immediate(krill_term::paste::paste_with_policy(bytes, modes, policy))
        } else {
            plan_paste(pane, bytes, modes)
        }
    }

    pub(crate) fn on_toggle_secure_input(
        &mut self,
        _: &ToggleSecureInput,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_secure_keyboard(cx);
    }

    pub(super) fn toggle_secure_keyboard(&mut self, cx: &mut Context<Self>) {
        let enabled = self.security.toggle_secure_keyboard();
        if cx.has_global::<krill_app_core::settings::Config>() {
            krill_app_core::settings::edit(cx, move |s| s.secure_keyboard_entry = enabled);
        }
        crate::set_menus(&self.security, cx);
        cx.notify();
    }

    pub(super) fn on_window_active_changed(&mut self, active: bool, cx: &mut Context<Self>) {
        if active {
            // 같은 데몬에 붙은 다른 앱이 색을 바꿨을 수 있다. 보이는 창의 팔레트로 다시 맞춘다.
            self.push_appearance(cx);
        }
        if !active {
            self.layout.cancel_mru();
            if let Some(pane) = self.layout.focused() {
                self.cancel_pending_paste_for(pane, cx);
            }
        }
        if let Some(settings) = self.settings() {
            let visible = active && self.dashboard.is_none();
            settings.update(cx, |view, cx| view.set_visible(visible, cx));
        }
        let resources_visible = active && !self.page_open() && self.dashboard.is_none();
        self.resources
            .update(cx, |view, cx| view.set_visible(resources_visible, cx));
        self.security.set_window_active(active);
        self.sync_cursor_blink(active && self.terminal_focus_owned, cx);
        krill_app_core::alert::set_active(active, cx);
        self.sidebar.update(cx, |s, cx| s.set_active(active, cx));
        self.diff.update(cx, |d, cx| d.set_active(active, cx));
        cx.notify();
    }

    fn begin_clipboard_paste(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<u64> {
        let pane = self.layout.focused()?;
        // Preserve first-attach buffering and bind every queue entry to the original Live and host.
        let host = self.layout.host(pane).clone();
        let drop_policy = self.drop_policy_for(pane, cx);
        let live = self.ensure_input_live(pane)?;
        if live.pane.is_cold() {
            return None;
        }
        let session = live.pane.session();
        let creation = std::sync::Arc::clone(&live.creation);
        let timeout = if self.layout.host(pane).is_remote() {
            REMOTE_PASTE_PREPARATION_TIMEOUT
        } else {
            PASTE_PREPARATION_TIMEOUT
        };
        // Existing composition precedes the paste; later keystrokes enter slots
        // behind it, so a slow image or clipboard owner cannot reorder input.
        self.commit_ime(pane, Some(window), cx);
        self.paste_queue.next = self.paste_queue.next.wrapping_add(1);
        let id = self.paste_queue.next;
        self.paste_queue.entries.push_back(QueuedInput {
            pane,
            host,
            creation,
            session,
            kind: QueuedKind::Paste(id, PreparedPaste::Pending),
            attachment: false,
            files: false,
            drop_policy: Some(drop_policy),
            paths: Vec::new(),
        });
        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(timeout).await;
            handle
                .update(cx, |_, window, cx| {
                    this.update(cx, |this, cx| {
                        this.complete_clipboard_paste(id, None, window, cx);
                    })
                    .ok();
                })
                .ok();
        })
        .detach();
        Some(id)
    }

    pub(super) fn ssh_host_for_remote_id(
        &self,
        id: &str,
        cx: &App,
    ) -> Option<krill_app_core::ssh_hosts::SshHost> {
        if let Some(h) = self.ssh_hosts.iter().find(|h| h.id == id) {
            return Some(h.clone());
        }
        if let Some(canon) = self.host_aliases.get(id)
            && let Some(h) = self.ssh_hosts.iter().find(|h| h.id == *canon)
        {
            return Some(h.clone());
        }
        if let Some(h) = self
            .ssh_hosts
            .iter()
            .find(|h| self.host_aliases.get(&h.id).is_some_and(|c| c == id))
        {
            return Some(h.clone());
        }
        if let Some(h) = self.ssh_hosts.iter().find(|h| h.destination == id) {
            return Some(h.clone());
        }
        let remote_label = self
            .sidebar
            .read(cx)
            .remote_hosts()
            .iter()
            .find(|h| h.id == id)
            .map(|h| h.label.clone())
            .or_else(|| {
                self.host_statuses
                    .iter()
                    .find(|(s, _)| s.id == id)
                    .map(|(s, _)| s.display_name().to_owned())
            });
        if let Some(label) = remote_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && let Some(h) = self.ssh_hosts.iter().find(|h| {
                h.label.trim().eq_ignore_ascii_case(label)
                    || h.destination.trim().eq_ignore_ascii_case(label)
            })
        {
            return Some(h.clone());
        }
        if !id.starts_with("iroh:")
            && let Some((spec, _)) = self
                .host_statuses
                .iter()
                .find(|(s, _)| s.id == id && !s.address.trim().is_empty())
        {
            return Some(krill_app_core::ssh_hosts::SshHost {
                id: spec.id.clone(),
                label: spec.label.clone(),
                destination: spec.address.clone(),
                port: spec.port,
                identity_file: spec.identity_file.clone(),
                remote_socket: spec.remote_socket.clone(),
                imported: false,
                copy_id_first: false,
            });
        }
        None
    }

    pub(super) fn remote_upload_target_for_pane(
        &self,
        pane: PaneId,
        cx: &App,
    ) -> Option<RemoteUploadTarget> {
        match self.layout.host(pane) {
            krill_app_core::hosts::HostId::Remote(id) => {
                let ssh_host = self.ssh_host_for_remote_id(id, cx);
                let host_target = self.target_for_pane(pane);
                if ssh_host.is_none() && host_target.is_none() {
                    return None;
                }
                let windows = self
                    .layout
                    .session(pane)
                    .and_then(|session| {
                        self.sidebar
                            .read(cx)
                            .session_on(self.layout.host(pane), session)
                    })
                    .and_then(|session| session.status.root_shell.as_deref())
                    .is_some_and(|root| root.os == krill_proto::control::ShellOs::Windows);
                Some(RemoteUploadTarget {
                    ssh_host,
                    host_target,
                    windows,
                })
            }
            krill_app_core::hosts::HostId::Local => None,
        }
    }

    pub(super) fn paste_clipboard(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(id) = self.begin_clipboard_paste(window, cx) else {
            return;
        };
        let policy = self
            .layout
            .focused()
            .map_or_else(DropPolicy::default, |pane| self.drop_policy_for(pane, cx));
        // 원격 칸이면 로컬 경로를 그대로 보내지 않고 SSH 또는 원격 제어 소켓으로 파일을 올려
        // 원격 경로를 붙여넣는다. 앱(맥북)이 가진 클립보드를 원격 데몬(맥미니) PTY가 읽을 수 있게 한다.
        let remote_pane = self
            .layout
            .focused()
            .is_some_and(|pane| self.layout.host(pane).is_remote());
        let remote_target = self
            .layout
            .focused()
            .and_then(|pane| self.remote_upload_target_for_pane(pane, cx));
        let read = cx.read_from_clipboard_async();
        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let item = read.await.ok().flatten();
            #[cfg(not(test))]
            let item = augment_clipboard_item_from_pasteboard(item);
            if let Some(item) = item.as_ref().filter(|item| clipboard_has_files(item)) {
                let paths = if remote_pane {
                    Vec::new()
                } else {
                    clipboard_external_paths(item).unwrap_or_default()
                };
                this.update(cx, |this, cx| {
                    this.mark_file_paste(id, &paths);
                    if remote_pane && remote_target.is_some() {
                        this.begin_remote_upload(id, cx);
                    }
                })
                .ok();
            }
            let attachment = item
                .as_ref()
                .is_some_and(|item| clipboard_is_attachment(item, policy));
            let payload = cx
                .background_executor()
                .spawn(async move {
                    item.as_ref().and_then(|item| {
                        if remote_pane && remote_target.is_none() {
                            remote_text_without_upload(item)
                        } else {
                            clipboard_paste_payload_for_target_with_policy(
                                item,
                                remote_target.as_ref(),
                                policy,
                            )
                        }
                    })
                })
                .await;
            handle
                .update(cx, |_, window, cx| {
                    this.update(cx, |this, cx| {
                        this.complete_attachment_paste(id, payload, attachment, window, cx);
                    })
                    .ok();
                })
                .ok();
        })
        .detach();
    }

    pub(super) fn paste_dropped_paths(
        &mut self,
        paths: &gpui::ExternalPaths,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        use krill_proto::os::ffi::OsStrExt as _;
        let remote_pane = self
            .layout
            .focused()
            .is_some_and(|pane| self.layout.host(pane).is_remote());
        let policy = self
            .layout
            .focused()
            .map_or_else(DropPolicy::default, |pane| self.drop_policy_for(pane, cx));
        if !remote_pane {
            let attachment = policy.image_attachments
                && !paths.paths().is_empty()
                && paths
                    .paths()
                    .iter()
                    .all(|path| krill_term::paste::is_image_path(path.as_os_str().as_bytes()));
            let text = krill_term::paste::dropped_with_policy(
                paths.paths().iter().map(|p| p.as_os_str().as_bytes()),
                policy,
            );
            if let Some(id) = self.begin_clipboard_paste(window, cx) {
                self.mark_file_paste(id, paths.paths());
                self.complete_attachment_paste(id, text, attachment, window, cx);
            }
            return;
        }
        let Some(id) = self.begin_clipboard_paste(window, cx) else {
            return;
        };
        let remote_target = self
            .layout
            .focused()
            .and_then(|pane| self.remote_upload_target_for_pane(pane, cx));
        let item = gpui::ClipboardItem {
            entries: vec![gpui::ClipboardEntry::ExternalPaths(paths.clone())],
        };
        self.mark_file_paste(id, &[]);
        if remote_target.is_some() {
            self.begin_remote_upload(id, cx);
        }
        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let attachment = clipboard_is_attachment(&item, policy);
            let payload = cx
                .background_executor()
                .spawn(async move {
                    if remote_target.is_none() {
                        remote_text_without_upload(&item)
                    } else {
                        clipboard_paste_payload_for_target_with_policy(
                            &item,
                            remote_target.as_ref(),
                            policy,
                        )
                    }
                })
                .await;
            handle
                .update(cx, |_, window, cx| {
                    this.update(cx, |this, cx| {
                        this.complete_attachment_paste(id, payload, attachment, window, cx);
                    })
                    .ok();
                })
                .ok();
        })
        .detach();
    }

    #[cfg(all(test, unix))]
    pub(super) fn paste_clipboard_item(
        &mut self,
        item: &gpui::ClipboardItem,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.begin_clipboard_paste(window, cx) else {
            return;
        };
        let remote_pane = self
            .layout
            .focused()
            .is_some_and(|pane| self.layout.host(pane).is_remote());
        let remote_target = self
            .layout
            .focused()
            .and_then(|pane| self.remote_upload_target_for_pane(pane, cx));
        let policy = self
            .layout
            .focused()
            .map_or_else(DropPolicy::default, |pane| self.drop_policy_for(pane, cx));
        let item = item.clone();
        if clipboard_has_files(&item) {
            let paths = if remote_pane {
                Vec::new()
            } else {
                clipboard_external_paths(&item).unwrap_or_default()
            };
            self.mark_file_paste(id, &paths);
            if remote_pane && remote_target.is_some() {
                self.begin_remote_upload(id, cx);
            }
        }
        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let attachment = clipboard_is_attachment(&item, policy);
            let payload = cx
                .background_executor()
                .spawn(async move {
                    if remote_pane && remote_target.is_none() {
                        remote_text_without_upload(&item)
                    } else {
                        clipboard_paste_payload_for_target_with_policy(
                            &item,
                            remote_target.as_ref(),
                            policy,
                        )
                    }
                })
                .await;
            handle
                .update(cx, |_, window, cx| {
                    this.update(cx, |this, cx| {
                        this.complete_attachment_paste(id, payload, attachment, window, cx);
                    })
                    .ok();
                })
                .ok();
        })
        .detach();
    }

    pub(super) fn queue_input_behind_paste(&mut self, pane: PaneId, bytes: &[u8]) -> bool {
        if !self
            .paste_queue
            .entries
            .iter()
            .any(|entry| entry.pane == pane && entry.targets(self))
        {
            return false;
        }
        let host = self.layout.host(pane).clone();
        let Some(live) = self.ensure_input_live(pane) else {
            return false;
        };
        let session = live.pane.session();
        let creation = std::sync::Arc::clone(&live.creation);
        self.paste_queue.entries.push_back(QueuedInput {
            pane,
            host,
            creation,
            session,
            kind: QueuedKind::Bytes(bytes.to_vec()),
            attachment: false,
            files: false,
            drop_policy: None,
            paths: Vec::new(),
        });
        true
    }

    pub(super) fn cancel_pending_paste_for(&mut self, pane: PaneId, cx: &mut Context<Self>) {
        let exists = self.layout.pane_exists(pane);
        // 확인을 기다리는 붙여넣기(배너)는 사용자가 결정할 때까지 남고, 그 뒤에 친 키는 순서를 지키려 큐에 남는다.
        let confirming = exists
            && self.paste_queue.entries.iter().any(|entry| {
                entry.pane == pane
                    && matches!(
                        entry.kind,
                        QueuedKind::Paste(_, PreparedPaste::Confirming(_))
                    )
            });
        let pending = std::mem::take(&mut self.paste_queue.entries);
        for entry in pending {
            if !entry.targets(self) {
                continue;
            }
            if entry.pane != pane {
                self.paste_queue.entries.push_back(entry);
                continue;
            }
            let keep = match &entry.kind {
                QueuedKind::Paste(_, PreparedPaste::Confirming(_)) => exists,
                QueuedKind::Bytes(_) => confirming,
                QueuedKind::Paste(..) => false,
            };
            if keep {
                self.paste_queue.entries.push_back(entry);
                continue;
            }
            if let QueuedKind::Paste(id, _) = entry.kind {
                self.paste_queue.sending_remote.remove(&id);
            }
            // A focus change cancels clipboard navigation intent. Keystrokes
            // already submitted to the still-existing session keep their order.
            if exists
                && let QueuedKind::Bytes(bytes) = entry.kind
                && let Some(live) = self
                    .live
                    .get_mut(&pane)
                    .filter(|live| entry.session.is_none_or(|s| live.pane.session() == Some(s)))
            {
                let notice = live.pane.input(&bytes, Now::get());
                self.show(notice.as_ref(), cx);
            }
        }
        self.refresh_pending_paste_banner(cx);
    }

    /// 경고 배너(단일 슬롯)는 큐의 투영이다: 보이는 칸에서 그 칸의 첫 항목이 확인 대기인 것 중 가장 앞의 것.
    /// 앞 붙여넣기가 확인되기 전에는 다음 경고를 띄우지 않으므로 페이로드가 덮어써지지 않는다.
    pub(super) fn refresh_pending_paste_banner(&mut self, cx: &mut Context<Self>) {
        let visible = self.layout.visible();
        let mut seen = std::collections::BTreeSet::new();
        let next = self.paste_queue.entries.iter().find_map(|entry| {
            if !entry.targets(self) {
                return None;
            }
            let first = seen.insert(entry.pane);
            match &entry.kind {
                QueuedKind::Paste(_, PreparedPaste::Confirming(pending))
                    if first && visible.contains(&entry.pane) =>
                {
                    Some(pending.clone())
                }
                _ => None,
            }
        });
        if self.security.pending_paste() != next.as_ref() {
            self.security.set_pending_paste(next);
            cx.notify();
        }
    }

    pub(super) fn cancel_closed_pastes(&mut self, cx: &mut Context<Self>) {
        let closed = self
            .paste_queue
            .entries
            .iter()
            .filter(|entry| !self.layout.pane_exists(entry.pane))
            .map(|entry| entry.pane)
            .collect::<std::collections::BTreeSet<_>>();
        for pane in closed {
            self.cancel_pending_paste_for(pane, cx);
        }
    }

    /// 칸이 첫 세션(`session`)에 닿았을 때 아직 세션이 없던 붙여넣기 큐 항목을 그 세션으로 고정한다.
    pub(super) fn bind_paste_queue_first_session(
        &mut self,
        pane: PaneId,
        had_session: bool,
        session: krill_proto::SessionId,
    ) {
        if !had_session {
            self.paste_queue.bind_first_session(pane, session);
        }
    }

    /// 재시작·세션 교체로 칸의 이전 세션이 끝났을 때, 새 세션(`keep`)과 맞지 않는 붙여넣기 큐와 경고 배너를 정리한다.
    pub(super) fn drop_stale_pastes_for_pane(
        &mut self,
        pane: PaneId,
        keep: Option<krill_proto::SessionId>,
        cx: &mut Context<Self>,
    ) {
        let before = self.paste_queue.entries.len();
        self.paste_queue.entries.retain(|entry| {
            let retain = entry.pane != pane || keep.is_some() && entry.session == keep;
            if !retain && let QueuedKind::Paste(id, _) = entry.kind {
                self.paste_queue.sending_remote.remove(&id);
            }
            retain
        });
        if self.paste_queue.entries.len() != before {
            self.refresh_pending_paste_banner(cx);
            cx.notify();
        }
    }

    fn complete_attachment_paste(
        &mut self,
        id: u64,
        payload: Option<Vec<u8>>,
        attachment: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        for entry in &mut self.paste_queue.entries {
            if matches!(entry.kind, QueuedKind::Paste(request, _) if request == id) {
                entry.attachment = attachment;
                if !entry.files && !attachment {
                    entry.drop_policy = None;
                }
            }
        }
        self.complete_clipboard_paste(id, payload, window, cx);
    }

    fn complete_clipboard_paste(
        &mut self,
        id: u64,
        payload: Option<Vec<u8>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let was_sending = self.end_remote_upload(id, cx);
        // Expired/cancelled requests cannot reinsert payloads into the stream.
        let Some(index) = self.paste_queue.entries.iter().position(|entry| {
            matches!(entry.kind, QueuedKind::Paste(request, PreparedPaste::Pending) if request == id)
        }) else {
            return;
        };
        let entry = &self.paste_queue.entries[index];
        if payload.is_none()
            && (entry.files || was_sending)
            && entry.targets(self)
            && self.layout.focused() == Some(entry.pane)
        {
            self.notice = Some(sec_text::FILE_PASTE_FAILED.get().to_owned());
            cx.notify();
        }
        self.paste_queue.entries[index].kind = QueuedKind::Paste(id, PreparedPaste::Ready(payload));
        self.drain_paste_queue(cx);
        let _ = window;
    }

    /// 큐를 머리부터 비운다. 칸마다 준비 중(`Pending`)·확인 대기(`Confirming`) 항목 뒤는 보류한다.
    /// 클립보드 결과는 포커스 칸일 때만 보내고(포커스 이동은 붙여넣기 의도 취소), 이미 제출한 키 입력은 포커스와
    /// 무관하게 순서대로 보낸다. 닫힌 칸·다른 세션으로 바뀐 칸의 항목은 버린다.
    pub(super) fn drain_paste_queue(&mut self, cx: &mut Context<Self>) {
        let pending = std::mem::take(&mut self.paste_queue.entries);
        let mut blocked = std::collections::BTreeSet::new();
        for mut entry in pending {
            if !entry.targets(self) {
                continue;
            }
            entry.session = entry
                .session
                .or_else(|| self.live.get(&entry.pane)?.pane.session());
            let Some(modes) = self
                .live
                .get(&entry.pane)
                .filter(|_| self.layout.pane_exists(entry.pane))
                .filter(|live| entry.session.is_none_or(|s| live.pane.session() == Some(s)))
                .map(|live| live.pane.modes())
            else {
                continue;
            };
            if blocked.contains(&entry.pane)
                || matches!(
                    entry.kind,
                    QueuedKind::Paste(_, PreparedPaste::Pending | PreparedPaste::Confirming(_))
                )
            {
                blocked.insert(entry.pane);
                self.paste_queue.entries.push_back(entry);
                continue;
            }
            let bytes = match entry.kind {
                QueuedKind::Bytes(bytes) => bytes,
                QueuedKind::Paste(id, PreparedPaste::Ready(Some(mut bytes))) => {
                    if self.page_open()
                        || self.dashboard.is_some()
                        || self.layout.focused() != Some(entry.pane)
                    {
                        continue;
                    }
                    if (entry.files || entry.attachment)
                        && let Some(policy) = entry.drop_policy
                    {
                        let current = self.drop_policy_for(entry.pane, cx);
                        if policy != current {
                            // 에이전트가 명령을 돌리면 포그라운드가 잠깐 셸로 바뀐다. 로컬 파일은 지금 정책으로 다시 맞춘다.
                            use krill_proto::os::ffi::OsStrExt as _;
                            let again = (!entry.paths.is_empty())
                                .then(|| {
                                    krill_term::paste::dropped_with_policy(
                                        entry.paths.iter().map(|p| p.as_os_str().as_bytes()),
                                        current,
                                    )
                                })
                                .flatten();
                            let Some(again) = again else {
                                if entry.files {
                                    self.notice =
                                        Some(sec_text::FILE_PASTE_FAILED.get().to_owned());
                                    cx.notify();
                                }
                                continue;
                            };
                            bytes = again;
                            entry.attachment = current.image_attachments
                                && entry.paths.iter().all(|p| {
                                    krill_term::paste::is_image_path(p.as_os_str().as_bytes())
                                });
                        }
                    }
                    let mut modes = modes;
                    if entry.attachment {
                        modes.flags |= krill_proto::term_modes::Modes::BRACKETED_PASTE;
                    }
                    match self.plan_terminal_paste(entry.pane, &bytes, modes, cx) {
                        PastePlan::Immediate(bytes) => bytes,
                        PastePlan::Warn(pending) => {
                            // 확인될 때까지 머리에 남아 뒤 입력을 막는다(APP-RUNTIME-002).
                            entry.kind = QueuedKind::Paste(id, PreparedPaste::Confirming(pending));
                            blocked.insert(entry.pane);
                            self.paste_queue.entries.push_back(entry);
                            continue;
                        }
                    }
                }
                QueuedKind::Paste(
                    _,
                    PreparedPaste::Ready(None)
                    | PreparedPaste::Pending
                    | PreparedPaste::Confirming(_),
                ) => continue,
            };
            self.deliver_queued(entry.pane, &bytes, cx);
        }
        self.refresh_pending_paste_banner(cx);
    }

    // Preserve the initial-attach flush contract introduced on main.
    pub(super) fn flush_clipboard_pastes(&mut self, cx: &mut Context<Self>) {
        self.drain_paste_queue(cx);
    }

    fn deliver_queued(&mut self, pane: PaneId, bytes: &[u8], cx: &mut Context<Self>) {
        let Some(live) = self.live.get_mut(&pane) else {
            return;
        };
        live.clear_selection();
        live.echo.key_sent(std::time::Instant::now());
        let notice = live.pane.input(bytes, Now::get());
        self.show(notice.as_ref(), cx);
        cx.notify();
    }

    /// 포커스 칸에 텍스트를 붙여넣는다(MK-033·MK-076).
    /// bracketed paste가 꺼진 상태에서 줄바꿈이 들어 있으면 바로 보내지 않고 경고 배너를 띄운다(MK-076).
    pub(super) fn paste_bytes(&mut self, text: &[u8], window: &Window, cx: &mut Context<Self>) {
        let Some(pane) = self.layout.focused() else {
            return;
        };
        let host = self.layout.host(pane).clone();
        let drop_policy = self.drop_policy_for(pane, cx);
        let Some(l) = self.ensure_input_live(pane) else {
            return;
        };
        if l.pane.is_cold() {
            return;
        }
        let modes = l.pane.modes();
        let plan = self.plan_terminal_paste(pane, text, modes, cx);
        let Some(l) = self.live.get_mut(&pane) else {
            return;
        };
        match plan {
            PastePlan::Immediate(bytes) => {
                let mut out = l.ime.commit();
                out.pty = keys::tui::text(&out.pty, modes);
                out.pty.extend(bytes);
                self.send(&out, Some(window), cx);
            }
            PastePlan::Warn(pending) => {
                // 확인 대기 항목을 큐 뒤에 둬 그 뒤에 친 키가 앞지르지 않게 한다(APP-RUNTIME-002).
                let session = l.pane.session();
                let creation = std::sync::Arc::clone(&l.creation);
                self.paste_queue.next = self.paste_queue.next.wrapping_add(1);
                let id = self.paste_queue.next;
                self.paste_queue.entries.push_back(QueuedInput {
                    pane,
                    host,
                    creation,
                    session,
                    kind: QueuedKind::Paste(id, PreparedPaste::Confirming(pending)),
                    attachment: false,
                    files: false,
                    drop_policy: Some(drop_policy),
                    paths: Vec::new(),
                });
                self.refresh_pending_paste_banner(cx);
                cx.notify();
            }
        }
    }

    /// 배너의 붙여넣기를 보낸다. 페이로드 → 그 뒤 큐에 쌓인 키 → 지금 조합 중인 IME 글자 순서(제출 순서)로 간다.
    pub(super) fn confirm_pending_paste(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(pending) = self.take_confirming(cx) else {
            self.drain_paste_queue(cx);
            return;
        };
        self.deliver_queued(pending.pane, &pending.payload, cx);
        if self.layout.focused() == Some(pending.pane) {
            self.commit_ime(pending.pane, Some(window), cx);
        }
        self.drain_paste_queue(cx);
    }

    /// 배너의 붙여넣기를 버린다. 그 뒤에 친 키는 순서대로 보낸다.
    pub(super) fn cancel_pending_paste(&mut self, cx: &mut Context<Self>) {
        let _ = self.take_confirming(cx);
        self.drain_paste_queue(cx);
    }

    /// 배너에 보이는 확인 대기 항목을 큐에서 뺀다.
    fn take_confirming(&mut self, cx: &mut Context<Self>) -> Option<PendingPaste> {
        let shown = self.security.take_pending_paste()?;
        cx.notify();
        let index = self.paste_queue.entries.iter().position(|entry| {
            matches!(&entry.kind, QueuedKind::Paste(_, PreparedPaste::Confirming(p)) if *p == shown)
        })?;
        let entry = self.paste_queue.entries.remove(index)?;
        // 배너를 띄운 뒤 같은 칸이 새 세션에 붙을 수 있다. 큐의 원래 세션과 일치할 때만 확인을 보낸다.
        entry.targets(self).then_some(shown)
    }

    /// 맨 클릭한 링크의 팝오버를 클릭한 자리에 연다.
    pub(super) fn open_link_menu(
        &mut self,
        pane: PaneId,
        uri: String,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if self.security.set_link_menu(Some(LinkMenu {
            pane,
            uri,
            position,
        })) {
            cx.notify();
        }
    }

    /// 링크 팝오버를 닫는다. 열려 있었으면 `true`.
    pub(super) fn close_link_menu(&mut self, cx: &mut Context<Self>) -> bool {
        let closed = self.security.set_link_menu(None);
        if closed {
            cx.notify();
        }
        closed
    }

    /// 팝오버의 대상 URL을 클립보드로 복사하고 닫는다.
    pub(super) fn copy_link_menu(&mut self, cx: &mut Context<Self>) {
        if let Some(menu) = self.security.link_menu() {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(menu.uri.clone()));
        }
        self.close_link_menu(cx);
    }

    /// 팝오버의 대상 URL을 브라우저로 열고 닫는다.
    pub(super) fn open_link_menu_in_browser(&mut self, cx: &mut Context<Self>) {
        if let Some((pane, uri)) = self
            .security
            .link_menu()
            .map(|menu| (menu.pane, menu.uri.clone()))
        {
            self.open_terminal_url(pane, &uri, cx);
        }
        self.close_link_menu(cx);
    }

    /// 링크 팝오버(Orca식): 실제 대상 URL과 복사·브라우저 열기. 바깥 클릭·Esc로 닫는다.
    /// 클릭한 줄 바로 아래에 띄우고, 아래 공간이 모자라면 위로 올린다.
    pub(super) fn render_link_menu(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Deferred> {
        let menu = self.security.link_menu()?;
        let p = krill_app_core::ui::palette(cx);
        let viewport = window.viewport_size();
        let gap = px(14.);
        let height = px(76.);
        let width = LINK_MENU_WIDTH.min(viewport.width - px(16.)).max(px(160.));
        let x = menu
            .position
            .x
            .min((viewport.width - width - px(8.)).max(px(8.)))
            .max(px(8.));
        let below = menu.position.y + gap;
        let y = if below + height + px(8.) <= viewport.height {
            below
        } else {
            (menu.position.y - gap - height).max(px(8.))
        };
        let card = div()
            .id("terminal-link-menu")
            .debug_selector(|| "terminal-link-menu".into())
            .occlude()
            .absolute()
            .left(x)
            .top(y)
            .w(width)
            .p_2()
            .rounded(krill_app_core::ui::RADIUS_MD)
            .bg(p.popover)
            .text_color(p.popover_foreground)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .font_family(krill_app_core::ui::FONT_UI)
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .debug_selector(|| "terminal-link-menu-url".into())
                    .w_full()
                    .min_w_0()
                    .truncate()
                    .font_family(krill_app_core::ui::FONT_MONO)
                    .text_size(krill_app_core::ui::TEXT_SM)
                    .child(menu.display_uri()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        krill_app_core::ui::secondary(
                            "terminal-link-copy",
                            sec_text::LINK_COPY.get(),
                        )
                        .xsmall()
                        .debug_selector(|| "terminal-link-copy".into())
                        .on_click(cx.listener(|this, _, _, cx| this.copy_link_menu(cx))),
                    )
                    .child(
                        krill_app_core::ui::primary(
                            "terminal-link-open",
                            sec_text::LINK_OPEN.get(),
                        )
                        .xsmall()
                        .debug_selector(|| "terminal-link-open".into())
                        .on_click(cx.listener(|this, _, _, cx| this.open_link_menu_in_browser(cx))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_right()
                            .text_size(krill_app_core::ui::TEXT_XS)
                            .text_color(p.muted_foreground)
                            .child(sec_text::LINK_HINT.get()),
                    ),
            );
        Some(
            gpui::deferred(
                gpui::anchored()
                    .position(gpui::point(px(0.), px(0.)))
                    .child(
                        div()
                            .id("terminal-link-menu-backdrop")
                            .occlude()
                            .w(viewport.width)
                            .h(viewport.height)
                            .relative()
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.close_link_menu(cx);
                                }),
                            )
                            .on_mouse_down(
                                gpui::MouseButton::Right,
                                cx.listener(|this, _, _, cx| {
                                    this.close_link_menu(cx);
                                }),
                            )
                            .child(card),
                    ),
            )
            .with_priority(2),
        )
    }

    /// Persistent safety confirmation inside the bottom-right toast stack.
    pub(super) fn render_security_notice(
        pending: &krill_app_core::security::PendingPaste,
        shell: gpui::WeakEntity<Self>,
        cx: &App,
    ) -> AnyElement {
        let confirm_shell = shell.clone();
        let confirm = pending.clone();
        let cancel = pending.clone();
        let p = krill_app_core::ui::palette(cx);
        div()
            .id("multiline-paste-warning")
            .debug_selector(|| "multiline-paste-warning".into())
            .w_full()
            .min_w_0()
            .px_3()
            .py_1p5()
            .bg(p.popover)
            .text_color(p.popover_foreground)
            .text_size(krill_app_core::ui::TEXT_XS)
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .child(pending.warning_text()),
            )
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(
                        Button::new("paste-confirm")
                            .label(sec_text::PASTE_CONFIRM.get())
                            .debug_selector(|| "paste-confirm".into())
                            .primary()
                            .xsmall()
                            .on_click(move |_, window, cx| {
                                confirm_shell
                                    .update(cx, |this, cx| {
                                        if this.security.pending_paste() == Some(&confirm) {
                                            this.confirm_pending_paste(window, cx);
                                        }
                                    })
                                    .ok();
                            }),
                    )
                    .child(
                        Button::new("paste-cancel")
                            .label(sec_text::PASTE_CANCEL.get())
                            .debug_selector(|| "paste-cancel".into())
                            .ghost()
                            .xsmall()
                            .on_click(move |_, _, cx| {
                                shell
                                    .update(cx, |this, cx| {
                                        if this.security.pending_paste() == Some(&cancel) {
                                            this.cancel_pending_paste(cx);
                                        }
                                    })
                                    .ok();
                            }),
                    ),
            )
            .into_any_element()
    }

    /// 사이드바 하단 푸터(설정 + 활성 워크트리 이동·보드 대시보드). Secure Keyboard Entry는 앱 메뉴 토글만 둔다.
    pub(super) fn render_sidebar_footer(cx: &mut Context<Self>) -> impl IntoElement {
        use gpui_component::{Icon, IconName, Sizable as _};
        use krill_app_core::ui::icons;
        let p = krill_app_core::ui::palette(cx);
        div()
            .h(krill_app_core::ui::SIDEBAR_HEADER_HEIGHT)
            .px_2()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .border_t_1()
            .border_color(p.worktree_sidebar_border)
            .child(
                div().flex().items_center().gap_0p5().child(
                    krill_app_core::ui::button_with_tooltip(
                        Button::new("sidebar-settings")
                            .icon(IconName::Settings)
                            .ghost()
                            .xsmall()
                            .debug_selector(|| "sidebar-settings".into())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_settings(
                                    krill_app_core::settings::AdminTab::Appearance,
                                    Some(window),
                                    cx,
                                );
                            })),
                        "sidebar-settings",
                        krill_app_core::i18n::catalog::general::SETTINGS_HINT.get(),
                    ),
                ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_0p5()
                    .child(krill_app_core::ui::button_with_tooltip(
                        Button::new("sidebar-reveal-active")
                            .icon(Icon::default().data(icons::CROSSHAIR_SVG))
                            .ghost()
                            .xsmall()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.sidebar
                                    .update(cx, krill_app_core::sidebar::Sidebar::reveal_focused);
                            })),
                        "sidebar-reveal-active",
                        krill_app_core::i18n::catalog::sidebar::REVEAL_ACTIVE.get(),
                    ))
                    .child(krill_app_core::ui::button_with_tooltip(
                        Button::new("sidebar-board-view")
                            .icon(Icon::default().data(icons::KANBAN_SVG))
                            .ghost()
                            .xsmall()
                            .on_click(cx.listener(|this, _, _, cx| this.dashboard(cx))),
                        "sidebar-board-view",
                        krill_app_core::i18n::catalog::sidebar::NAV_AGENT_DASHBOARD.get(),
                    )),
            )
    }
}

fn clipboard_has_files(item: &gpui::ClipboardItem) -> bool {
    item.entries().iter().any(|entry| match entry {
        gpui::ClipboardEntry::ExternalPaths(paths) => !paths.paths().is_empty(),
        gpui::ClipboardEntry::Image(image) => !image.bytes.is_empty(),
        gpui::ClipboardEntry::String(_) => false,
    })
}

fn clipboard_is_attachment(item: &gpui::ClipboardItem, policy: DropPolicy) -> bool {
    use krill_proto::os::ffi::OsStrExt as _;
    if !policy.image_attachments {
        return false;
    }
    let has_image = item.entries().iter().any(|entry| matches!(entry, gpui::ClipboardEntry::Image(img) if !img.bytes.is_empty() && img.bytes.len() <= MAX_CLIPBOARD_IMAGE_BYTES));
    let mut skipped_dead = false;
    for entry in item.entries() {
        if let gpui::ClipboardEntry::ExternalPaths(paths) = entry
            && !paths.paths().is_empty()
        {
            let existing: Vec<_> = paths
                .paths()
                .iter()
                .filter(|path| !has_image || path.exists())
                .collect();
            if !existing.is_empty() {
                return existing
                    .iter()
                    .all(|path| krill_term::paste::is_image_path(path.as_os_str().as_bytes()));
            }
            skipped_dead = true;
        }
    }
    if !skipped_dead && item.text().is_some_and(|text| !text.trim().is_empty()) {
        return false;
    }
    has_image
}

const MAX_CLIPBOARD_PREPARATIONS: usize = 2;
static CLIPBOARD_PREPARATIONS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

struct PreparationPermit<'a>(&'a std::sync::atomic::AtomicUsize);
impl<'a> PreparationPermit<'a> {
    fn acquire(count: &'a std::sync::atomic::AtomicUsize) -> Option<Self> {
        use std::sync::atomic::Ordering;
        count
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |active| {
                (active < MAX_CLIPBOARD_PREPARATIONS).then_some(active + 1)
            })
            .ok()?;
        Some(Self(count))
    }
}
impl Drop for PreparationPermit<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// 클립보드 이미지 최대 허용 크기(64 MiB). 비정상 대용량 버퍼로 인한 UI 지연을 막는다.
const MAX_CLIPBOARD_IMAGE_BYTES: usize = 64 * 1024 * 1024;

/// 클립보드 이미지 바이트의 매직 넘버를 먼저 검사해 실제 포맷 확장자를 판정한다(#27345, #26739).
/// `CleanShot` X 등이 `public.png` 타입으로 JPEG 바이트를 올릴 때 잘못된 `.png` 확장자로 저장되어
/// Claude Code API가 MIME 불일치로 거부하는 문제를 막는다.
#[must_use]
pub(crate) fn sniff_clipboard_image_extension(
    bytes: &[u8],
    declared: gpui::ImageFormat,
) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "png"
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        "jpg"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "gif"
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "webp"
    } else if bytes.starts_with(b"BM") {
        "bmp"
    } else if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
        "tiff"
    } else {
        declared.extension()
    }
}

/// 클립보드 항목에서 붙여넣을 바이트열을 추출한다(MK-111, OWE-927).
/// - Finder 등에서 복사한 파일(`ExternalPaths`)이 있으면(함께 들어오는 단순 파일명 문자열보다 우선)
///   셸 이스케이프된 경로 목록을 반환한다. 단, 이미지 항목이 함께 있는데 `ExternalPaths`가 가리키는
///   파일이 디스크에 존재하지 않는 죽은 스크린샷 임시 경로면(#28245) 경로와 파일명 문자열을 건너뛰고
///   실제 이미지 바이트(`ClipboardEntry::Image`)를 저장해 붙여넣는다.
/// - 비어 있지 않은 문자열 항목이 있으면 텍스트를 그대로 반환한다(이미지가 함께 있을 때는 공백만 있는 문자열은 건너뛴다).
/// - 이미지 항목(`ClipboardEntry::Image`)이 있으면 `$TMPDIR/krill-paste/` 아래에 `0600` 파일로 저장하고
///   셸 이스케이프된 파일 경로를 반환한다.
#[cfg(all(test, unix))]
pub(crate) fn clipboard_paste_payload(item: &gpui::ClipboardItem) -> Option<Vec<u8>> {
    clipboard_paste_payload_with_policy(item, DropPolicy::default())
}

/// 클립보드에서 붙여넣을 로컬 파일 경로. 이미지가 함께 있으면 디스크에 남은 경로만 쓴다(#28245).
fn clipboard_external_paths(item: &gpui::ClipboardItem) -> Option<Vec<std::path::PathBuf>> {
    let has_valid_image = item.entries().iter().any(|entry| {
        matches!(
            entry,
            gpui::ClipboardEntry::Image(img)
                if !img.bytes.is_empty() && img.bytes.len() <= MAX_CLIPBOARD_IMAGE_BYTES
        )
    });
    item.entries().iter().find_map(|entry| {
        let gpui::ClipboardEntry::ExternalPaths(paths) = entry else {
            return None;
        };
        let kept: Vec<_> = paths
            .paths()
            .iter()
            .filter(|p| !has_valid_image || p.exists())
            .cloned()
            .collect();
        (!kept.is_empty()).then_some(kept)
    })
}

fn clipboard_paste_payload_with_policy(
    item: &gpui::ClipboardItem,
    policy: DropPolicy,
) -> Option<Vec<u8>> {
    use krill_proto::os::ffi::OsStrExt as _;
    // Admission is held until native conversion/filesystem work really returns,
    // independently of a UI deadline or the originating window's lifetime.
    let _permit = PreparationPermit::acquire(&CLIPBOARD_PREPARATIONS)?;

    let has_valid_image = item.entries().iter().any(|entry| {
        matches!(
            entry,
            gpui::ClipboardEntry::Image(img)
                if !img.bytes.is_empty() && img.bytes.len() <= MAX_CLIPBOARD_IMAGE_BYTES
        )
    });
    if let Some(paths) = clipboard_external_paths(item) {
        return krill_term::paste::dropped_with_policy(
            paths.iter().map(|p| p.as_os_str().as_bytes()),
            policy,
        );
    }
    // 쓸 경로가 없는데 경로 항목이 있으면 이미지와 함께 온 죽은 임시 경로다.
    let skipped_dead_external_paths = item.entries().iter().any(|entry| {
        matches!(entry, gpui::ClipboardEntry::ExternalPaths(paths) if !paths.paths().is_empty())
    });

    if !skipped_dead_external_paths {
        let has_usable_string = item.entries().iter().any(|entry| match entry {
            gpui::ClipboardEntry::String(s) => {
                if has_valid_image {
                    !s.text().trim().is_empty()
                } else {
                    !s.text().is_empty()
                }
            }
            _ => false,
        });
        if has_usable_string
            && let Some(text) = item.text()
            && !text.is_empty()
        {
            return Some(text.into_bytes());
        }
    }

    for entry in item.entries() {
        if let gpui::ClipboardEntry::Image(img) = entry
            && !img.bytes.is_empty()
            && img.bytes.len() <= MAX_CLIPBOARD_IMAGE_BYTES
            && let Ok(path) = save_clipboard_image(img)
        {
            return krill_term::paste::dropped_with_policy([path.as_os_str().as_bytes()], policy);
        }
    }

    None
}

#[cfg(not(test))]
pub(super) fn augment_clipboard_item_from_pasteboard(
    item: Option<gpui::ClipboardItem>,
) -> Option<gpui::ClipboardItem> {
    if let Some(ref existing) = item {
        let has_image = existing
            .entries()
            .iter()
            .any(|e| matches!(e, gpui::ClipboardEntry::Image(img) if !img.bytes.is_empty()));
        if has_image {
            return item;
        }
        let has_dead_paths = existing.entries().iter().any(|e| {
            matches!(
                e,
                gpui::ClipboardEntry::ExternalPaths(p)
                    if !p.paths().is_empty() && p.paths().iter().all(|path| !path.exists())
            )
        });
        let has_only_blank_text = existing.text().is_some_and(|t| t.trim().is_empty());
        let prefer_over_text = has_dead_paths || has_only_blank_text;
        if let Some((fmt, bytes)) =
            krill_app_core::platform::read_pasteboard_image(prefer_over_text)
        {
            let img = gpui::Image::from_bytes(fmt, bytes);
            if has_dead_paths {
                let mut entries = existing.entries().to_vec();
                entries.push(gpui::ClipboardEntry::Image(img));
                return Some(gpui::ClipboardItem { entries });
            }
            return Some(gpui::ClipboardItem::new_image(&img));
        }
        return item;
    }
    let (fmt, bytes) = krill_app_core::platform::read_pasteboard_image(true)?;
    let img = gpui::Image::from_bytes(fmt, bytes);
    Some(gpui::ClipboardItem::new_image(&img))
}

// A disconnected remote without an upload target cannot read files saved on this computer.
fn remote_text_without_upload(item: &gpui::ClipboardItem) -> Option<Vec<u8>> {
    if item.entries().iter().any(|entry| {
        matches!(
            entry,
            gpui::ClipboardEntry::ExternalPaths(_) | gpui::ClipboardEntry::Image(_)
        )
    }) {
        return None;
    }
    item.text()
        .filter(|text| !text.is_empty())
        .map(String::into_bytes)
}

#[cfg(all(test, unix))]
pub(crate) fn clipboard_paste_payload_for_host(
    item: &gpui::ClipboardItem,
    remote: Option<&krill_app_core::ssh_hosts::SshHost>,
) -> Option<Vec<u8>> {
    let target = remote.cloned().map(|h| RemoteUploadTarget {
        ssh_host: Some(h),
        host_target: None,
        windows: false,
    });
    clipboard_paste_payload_for_target(item, target.as_ref())
}

#[cfg(all(test, unix))]
pub(crate) fn clipboard_paste_payload_for_target(
    item: &gpui::ClipboardItem,
    remote: Option<&RemoteUploadTarget>,
) -> Option<Vec<u8>> {
    clipboard_paste_payload_for_target_with_policy(item, remote, DropPolicy::default())
}

fn clipboard_paste_payload_for_target_with_policy(
    item: &gpui::ClipboardItem,
    remote: Option<&RemoteUploadTarget>,
    policy: DropPolicy,
) -> Option<Vec<u8>> {
    let Some(target) = remote else {
        return clipboard_paste_payload_with_policy(item, policy);
    };
    let has_valid_image = item.entries().iter().any(|entry| {
        matches!(entry, gpui::ClipboardEntry::Image(img) if !img.bytes.is_empty() && img.bytes.len() <= MAX_CLIPBOARD_IMAGE_BYTES)
    });
    let Some(_permit) = PreparationPermit::acquire(&CLIPBOARD_PREPARATIONS) else {
        tracing::warn!("remote clipboard preparation busy");
        return None;
    };
    remote_payload_inner(item, target, has_valid_image, policy)
}

fn remote_payload_inner(
    item: &gpui::ClipboardItem,
    target: &RemoteUploadTarget,
    has_valid_image: bool,
    policy: DropPolicy,
) -> Option<Vec<u8>> {
    let mut skipped_dead = false;
    for entry in item.entries() {
        if let gpui::ClipboardEntry::ExternalPaths(paths) = entry {
            if paths.paths().is_empty() {
                continue;
            }
            let existing: Vec<&std::path::PathBuf> =
                paths.paths().iter().filter(|p| p.exists()).collect();
            if existing.is_empty() {
                if has_valid_image {
                    skipped_dead = true;
                    continue;
                }
                return None;
            }
            return upload_local_paths(target, &existing, policy);
        }
    }
    if !skipped_dead {
        let has_string = item.entries().iter().any(|entry| match entry {
            gpui::ClipboardEntry::String(s) => {
                if has_valid_image {
                    !s.text().trim().is_empty()
                } else {
                    !s.text().is_empty()
                }
            }
            _ => false,
        });
        if has_string
            && let Some(text) = item.text()
            && !text.is_empty()
        {
            return Some(text.into_bytes());
        }
    }
    for entry in item.entries() {
        if let gpui::ClipboardEntry::Image(img) = entry {
            if img.bytes.is_empty() || img.bytes.len() > MAX_CLIPBOARD_IMAGE_BYTES {
                continue;
            }
            if let Some(payload) = upload_clipboard_image(target, img, policy) {
                return Some(payload);
            }
        }
    }
    None
}

fn sanitize_remote_filename(name: &str) -> String {
    const MAX_LEN: usize = 64;
    const MAX_EXT_LEN: usize = 16;
    const FALLBACK_STEM: &str = "pasted-file";

    let trimmed = name.trim();
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed).trim();

    let (raw_stem, raw_ext) = match base.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => (stem, Some(ext)),
        _ => (base, None),
    };

    let mut stem = String::new();
    for ch in raw_stem.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-' | '+') {
            stem.push(ch);
        } else if ch == ' ' {
            stem.push('_');
        }
    }
    let trimmed_stem = stem.trim_matches('.').trim();
    let stem =
        if trimmed_stem.is_empty() || !trimmed_stem.bytes().any(|b| b.is_ascii_alphanumeric()) {
            FALLBACK_STEM
        } else {
            trimmed_stem
        };

    let ext: Option<String> = raw_ext.and_then(|raw| {
        let sanitized: String = raw
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(MAX_EXT_LEN)
            .collect();
        (!sanitized.is_empty()).then_some(sanitized)
    });

    if let Some(ext) = ext {
        let max_stem_len = MAX_LEN.saturating_sub(ext.len() + 1);
        let truncated: String = stem.chars().take(max_stem_len).collect();
        let truncated = truncated.trim_end_matches('.');
        let final_stem =
            if truncated.is_empty() || !truncated.bytes().any(|b| b.is_ascii_alphanumeric()) {
                FALLBACK_STEM
            } else {
                truncated
            };
        format!("{final_stem}.{ext}")
    } else {
        let truncated: String = stem.chars().take(MAX_LEN).collect();
        let truncated = truncated.trim_matches('.');
        if truncated.is_empty() {
            FALLBACK_STEM.to_owned()
        } else {
            truncated.to_owned()
        }
    }
}

fn upload_bytes_to_remote_target(
    target: &RemoteUploadTarget,
    filename: &str,
    bytes: &[u8],
) -> Option<String> {
    if target
        .host_target
        .as_ref()
        .is_some_and(|host| host.host().is_local())
    {
        tracing::warn!("refused local destination for remote clipboard upload");
        return None;
    }
    if target.windows {
        // SSH upload relies on a POSIX shell (`mktemp`/`cat`); only the daemon RPC works here.
        return upload_bytes_via_windows_target(target.host_target.as_ref()?, filename, bytes);
    }
    // The connected daemon identifies the actual session host. Reuse its SSH/iroh tunnel
    // before opening a separate SSH connection (which may not share the tunnel's auth).
    if let Some(ht) = &target.host_target {
        let started = std::time::Instant::now();
        let path = upload_bytes_via_target(ht, filename, bytes, Duration::from_secs(15));
        if path.is_none() {
            tracing::warn!(
                bytes = bytes.len(),
                elapsed_ms = started.elapsed().as_millis(),
                "remote clipboard upload failed on connected host"
            );
        }
        return path;
    }
    target
        .ssh_host
        .as_ref()
        .and_then(|host| upload_bytes_to_remote(host, filename, bytes))
}

fn upload_bytes_to_remote(
    host: &krill_app_core::ssh_hosts::SshHost,
    filename: &str,
    bytes: &[u8],
) -> Option<String> {
    upload_bytes_with_program(
        host,
        filename,
        bytes,
        "ssh".as_ref(),
        Duration::from_secs(15),
    )
}

pub(super) fn base64_encode(input: &[u8]) -> Vec<u8> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::with_capacity(input.len().div_ceil(3).saturating_mul(4));
    for chunk in input.chunks(3) {
        let b0 = chunk.first().copied().unwrap_or(0);
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        let n = (u32::from(b0) << 16) | (u32::from(b1) << 8) | u32::from(b2);
        let i0 = ((n >> 18) & 0x3f) as usize;
        let i1 = ((n >> 12) & 0x3f) as usize;
        let i2 = ((n >> 6) & 0x3f) as usize;
        let i3 = (n & 0x3f) as usize;
        out.push(TABLE.get(i0).copied().unwrap_or(b'A'));
        out.push(TABLE.get(i1).copied().unwrap_or(b'A'));
        out.push(if chunk.len() > 1 {
            TABLE.get(i2).copied().unwrap_or(b'A')
        } else {
            b'='
        });
        out.push(if chunk.len() > 2 {
            TABLE.get(i3).copied().unwrap_or(b'A')
        } else {
            b'='
        });
    }
    out
}

fn run_custom_and_wait_marker(
    stream: &mut krill_proto::os::net::UnixStream,
    program: &[u8],
    cwd: &[u8],
    args: Vec<Vec<u8>>,
    // Script prints `<marker>_OK:<value>:END` on success, `<marker>_ERR` on failure.
    marker: &str,
    deadline: std::time::Instant,
) -> Option<String> {
    use krill_proto::control::{CaptureFormat, Create, Program, Reply, Request};

    let create = Request::Create(Create {
        account: None,
        program: Program::Custom {
            program: program.to_vec(),
            args,
        },
        cwd: cwd.to_vec(),
        cols: 1024,
        rows: 24,
    });
    let Reply::Created { session, .. } = clipboard_request_until(stream, &create, deadline)? else {
        tracing::warn!("remote clipboard destination helper could not start");
        return None;
    };

    let mut result = None;
    while std::time::Instant::now() < deadline {
        let cap_req = Request::Capture {
            session,
            format: CaptureFormat::Plain,
        };
        match clipboard_request_until(stream, &cap_req, deadline) {
            Some(Reply::Captured { bytes: cap, .. }) => {
                let text = String::from_utf8_lossy(&cap);
                let flat: String = text.chars().filter(|&c| c != '\n' && c != '\r').collect();
                if flat.contains(&format!("{marker}_ERR")) {
                    break;
                }
                if let Some((_, after)) = flat.split_once(&format!("{marker}_OK:"))
                    && let Some((inner, _)) = after.split_once(":END")
                {
                    result = Some(inner.trim().to_owned());
                    break;
                }
            }
            Some(Reply::Failed(_)) | None => break,
            Some(_) => {}
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    // Cleanup still needs to be sent when preparation has exhausted its budget.
    // Its short, separate grace period never makes a late paste eligible for delivery.
    let cleanup_deadline = deadline.max(std::time::Instant::now() + Duration::from_millis(100));
    clipboard_request_until(stream, &(Request::Close { session }), cleanup_deadline);

    result
}

pub(crate) fn upload_bytes_via_target(
    target: &krill_app_core::hosts::HostTarget,
    filename: &str,
    bytes: &[u8],
    timeout: Duration,
) -> Option<String> {
    use krill_proto::control::{FEAT_CLI, FEAT_CONTROL};
    use krill_proto::ipc::{self, ClientRole};
    use std::io::Write as _;

    // Keep encoded argv below Linux's 128 KiB MAX_ARG_STRLEN, including its NUL.
    const RAW_CHUNK_BYTES: usize = 48 * 1024;

    if bytes.is_empty() || bytes.len() > MAX_CLIPBOARD_IMAGE_BYTES {
        return None;
    }
    let deadline = std::time::Instant::now() + timeout;
    let filename = sanitize_remote_filename(filename);
    let required = FEAT_CONTROL | FEAT_CLI;
    let hello = krill_proto::daemon::client_hello(ClientRole::App, "krill-app-clipboard");
    let (mut stream, features) = if target.allow_local_launch() {
        let mut s = krill_proto::os::net::UnixStream::connect(target.socket()).ok()?;
        s.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
        s.set_write_timeout(Some(Duration::from_secs(5))).ok()?;
        let (kind, body) = ipc::read_frame(&mut s).ok()??;
        let server = ipc::ServerHello::decode(kind, &body).ok()?;
        let negotiated = ipc::negotiate(&server, &hello)?;
        if negotiated.features & required != required {
            return None;
        }
        s.write_all(&hello.encode().ok()?).ok()?;
        (s, negotiated.features)
    } else {
        let c = target.connect(&hello).ok()?;
        if c.negotiated.features & required != required {
            return None;
        }
        c.stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .ok()?;
        c.stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .ok()?;
        (c.stream, c.negotiated.features)
    };

    if features & krill_proto::control::FEAT_REMOTE_FS != 0 {
        return upload_bytes_via_remote_fs(&mut stream, &filename, bytes, timeout);
    }
    let mut chunks = bytes.chunks(RAW_CHUNK_BYTES);
    let first_chunk = chunks.next()?;
    let first_b64 = base64_encode(first_chunk);
    let create_script = format!(
        "umask 077; \
         d=$(mktemp -d \"${{TMPDIR:-/tmp}}/krill-paste.XXXXXXXX\" 2>/dev/null || mktemp -d /tmp/krill-paste.XXXXXXXX) || exit 1; \
         f=\"$d/{filename}\"; \
         if printf '%s' \"$1\" | (base64 -d 2>/dev/null || base64 -D 2>/dev/null || openssl base64 -d -A 2>/dev/null) > \"$f\" && [ -s \"$f\" ]; then \
           printf 'KRILL_PASTE_OK:%s:END\\n' \"$f\"; \
         else \
           rm -rf \"$d\"; printf 'KRILL_PASTE_ERR\\n'; \
         fi; \
         sleep 3"
    );
    let remote_path = run_custom_and_wait_marker(
        &mut stream,
        b"/bin/sh",
        b"/tmp",
        vec![
            b"-c".to_vec(),
            create_script.into_bytes(),
            b"sh".to_vec(),
            first_b64,
        ],
        "KRILL_PASTE",
        deadline,
    )?;
    if !remote_path.starts_with('/') || remote_path.contains(['\n', '\r', '\0']) {
        return None;
    }

    let append_script = b"umask 077; \
        if printf '%s' \"$2\" | (base64 -d 2>/dev/null || base64 -D 2>/dev/null || openssl base64 -d -A 2>/dev/null) >> \"$1\"; then \
          printf 'KRILL_APPEND_OK:ok:END\\n'; \
        else \
          rm -f \"$1\"; printf 'KRILL_APPEND_ERR\\n'; \
        fi; \
        sleep 3"
        .to_vec();

    for chunk in chunks {
        let chunk_b64 = base64_encode(chunk);
        run_custom_and_wait_marker(
            &mut stream,
            b"/bin/sh",
            b"/tmp",
            vec![
                b"-c".to_vec(),
                append_script.clone(),
                b"sh".to_vec(),
                remote_path.as_bytes().to_vec(),
                chunk_b64,
            ],
            "KRILL_APPEND",
            deadline,
        )?;
    }

    Some(remote_path)
}

/// Reuse the existing bounded binary file protocol. Only the private destination directory
/// allocation needs a helper PTY; image bytes travel in adaptive acknowledged chunks into a
/// real staging file and appear atomically on commit (never creating an empty placeholder
/// upfront or leaving orphaned staging files on abort/error).
fn upload_bytes_via_remote_fs(
    stream: &mut krill_proto::os::net::UnixStream,
    filename: &str,
    bytes: &[u8],
    step_timeout: Duration,
) -> Option<String> {
    use krill_proto::control::{Failure, Reply, Request};
    use krill_proto::remote_fs::{
        MAX_REMOTE_CHUNK, RemoteFsReply, RemoteFsRequest, WireWriteOutcome,
    };

    let alloc_deadline = std::time::Instant::now() + step_timeout;
    let script = format!(
        "umask 077; \
         d=$(mktemp -d \"${{TMPDIR:-/tmp}}/krill-paste.XXXXXXXX\" 2>/dev/null || mktemp -d /tmp/krill-paste.XXXXXXXX) || exit 1; \
         printf 'KRILL_PASTE_OK:%s/{filename}:END\\n' \"$d\"; sleep 3"
    );
    let path = run_custom_and_wait_marker(
        stream,
        b"/bin/sh",
        b"/tmp",
        vec![b"-c".to_vec(), script.into_bytes()],
        "KRILL_PASTE",
        alloc_deadline,
    )?;
    if !path.starts_with('/') || path.contains(['\n', '\r', '\0']) {
        return None;
    }

    let wire_path = path.as_bytes().to_vec();
    let total_u64 = u64::try_from(bytes.len()).unwrap_or(u64::MAX);

    let send_single_shot = |stream: &mut krill_proto::os::net::UnixStream| -> Option<String> {
        let req = Request::RemoteFs(RemoteFsRequest::WriteAtomic {
            path: wire_path.clone(),
            bytes: bytes.to_vec(),
            expected: None,
            stage_id: 0,
            offset: 0,
            commit: true,
        });
        let reply = clipboard_request_until(stream, &req, std::time::Instant::now() + step_timeout);
        match reply {
            Some(Reply::RemoteFs(RemoteFsReply::Written(WireWriteOutcome::Saved(stamp))))
                if stamp.len == total_u64 =>
            {
                Some(path.clone())
            }
            _ => None,
        }
    };

    if bytes.len() <= krill_app_core::remote_fs::FIRST_UPLOAD_CHUNK {
        return send_single_shot(stream);
    }

    let stage_id = krill_app_core::remote_fs::next_stage_id();
    let mut offset = 0usize;
    let mut chunk_size = krill_app_core::remote_fs::FIRST_UPLOAD_CHUNK;
    let mut base_rtt = Duration::MAX;
    let mut staged = false;

    while offset < bytes.len() {
        let end = offset.saturating_add(chunk_size).min(bytes.len());
        let chunk = &bytes[offset..end];
        let commit = end == bytes.len();
        let request = Request::RemoteFs(RemoteFsRequest::WriteAtomic {
            path: wire_path.clone(),
            bytes: chunk.to_vec(),
            expected: None,
            stage_id,
            offset: u64::try_from(offset).unwrap_or(u64::MAX),
            commit,
        });
        let sent_at = std::time::Instant::now();
        let reply = clipboard_request_until(stream, &request, sent_at + step_timeout);
        let elapsed = sent_at.elapsed();
        match reply {
            Some(Reply::RemoteFs(RemoteFsReply::Written(WireWriteOutcome::StageAck)))
                if !commit =>
            {
                staged = true;
                base_rtt = base_rtt.min(elapsed);
                chunk_size = krill_app_core::remote_fs::next_upload_chunk_size(
                    chunk.len(),
                    elapsed,
                    base_rtt,
                );
                offset = end;
            }
            Some(Reply::RemoteFs(RemoteFsReply::Written(WireWriteOutcome::Saved(stamp))))
                if commit && stamp.len == total_u64 =>
            {
                return Some(path);
            }
            Some(Reply::Failed(Failure::BadRequest))
                if !staged && bytes.len() <= MAX_REMOTE_CHUNK =>
            {
                // Older remote daemon without chunked staging: fall back cleanly to single-shot.
                return send_single_shot(stream);
            }
            _ => {
                tracing::warn!(
                    offset,
                    total = bytes.len(),
                    "remote clipboard file write failed"
                );
                if staged {
                    let abort = Request::RemoteFs(RemoteFsRequest::AbortStage {
                        path: wire_path.clone(),
                        stage_id,
                    });
                    drop(clipboard_request_until(
                        stream,
                        &abort,
                        std::time::Instant::now() + Duration::from_secs(2),
                    ));
                }
                // No path is delivered unless the final atomic commit is acknowledged.
                return None;
            }
        }
    }
    None
}

/// Refresh the remaining timeout on every syscall, including partial frame reads.
struct ClipboardIo<'a> {
    stream: &'a mut krill_proto::os::net::UnixStream,
    deadline: std::time::Instant,
}
impl ClipboardIo<'_> {
    fn remaining(&self) -> std::io::Result<Duration> {
        self.deadline
            .checked_duration_since(std::time::Instant::now())
            .filter(|duration| !duration.is_zero())
            .ok_or_else(|| std::io::ErrorKind::TimedOut.into())
    }
}
impl std::io::Read for ClipboardIo<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        self.stream.set_read_timeout(Some(self.remaining()?))?;
        std::io::Read::read(self.stream, bytes)
    }
}
impl std::io::Write for ClipboardIo<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.stream.set_write_timeout(Some(self.remaining()?))?;
        std::io::Write::write(self.stream, bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        std::io::Write::flush(self.stream)
    }
}

fn clipboard_request_until(
    stream: &mut krill_proto::os::net::UnixStream,
    request: &krill_proto::control::Request,
    deadline: std::time::Instant,
) -> Option<krill_proto::control::Reply> {
    use krill_proto::screen::Msg as _;
    use std::io::Write as _;
    let mut io = ClipboardIo { stream, deadline };
    io.write_all(&request.encode().ok()?).ok()?;
    let (kind, body) = krill_proto::ipc::read_frame(&mut io).ok()??;
    io.remaining().ok()?;
    krill_proto::control::Reply::decode(kind, &body).ok()
}

/// Windows daemon: PowerShell creates a private temp folder, then the bytes go through the
/// OS-neutral `RemoteFs` atomic write (chunked), avoiding command-line length limits.
fn upload_bytes_via_windows_target(
    target: &krill_app_core::hosts::HostTarget,
    filename: &str,
    bytes: &[u8],
) -> Option<String> {
    use krill_proto::control::{FEAT_CLI, FEAT_CONTROL};
    use krill_proto::ipc::ClientRole;

    if bytes.is_empty() || bytes.len() > MAX_CLIPBOARD_IMAGE_BYTES {
        return None;
    }
    let filename = sanitize_remote_filename(filename);
    let hello = krill_proto::daemon::client_hello(ClientRole::App, "krill-app-clipboard");
    let conn = target.connect(&hello).ok()?;
    let required = FEAT_CONTROL | FEAT_CLI;
    if conn.negotiated.features & required != required {
        return None;
    }
    let mut stream = conn.stream;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .ok()?;
    let dir = run_custom_and_wait_marker(
        &mut stream,
        b"powershell.exe",
        b"",
        windows_temp_dir_args(),
        "KRILL_PASTE",
        std::time::Instant::now() + Duration::from_secs(15),
    )?;
    let dir = dir.trim_end_matches(['\\', '/']);
    if dir.is_empty() || dir.contains(['\n', '\r', '\0']) {
        return None;
    }
    let path = format!("{dir}\\{filename}");
    krill_app_core::remote_fs::save_atomic_bytes(target, std::path::Path::new(&path), bytes)
        .ok()?;
    Some(path)
}

/// `-EncodedCommand` (UTF-16LE Base64) sidesteps Windows command-line quoting entirely.
fn windows_temp_dir_args() -> Vec<Vec<u8>> {
    const SCRIPT: &str = "try { \
        $d = Join-Path ([IO.Path]::GetTempPath()) ('krill-paste-' + [guid]::NewGuid().ToString('N').Substring(0, 12)); \
        [void](New-Item -ItemType Directory -Path $d -ErrorAction Stop); \
        [Console]::Out.Write('KRILL_PASTE_OK:' + $d + ':END') \
    } catch { [Console]::Out.Write('KRILL_PASTE_ERR') }; Start-Sleep -Seconds 3";
    let utf16: Vec<u8> = SCRIPT.encode_utf16().flat_map(u16::to_le_bytes).collect();
    vec![
        b"-NoProfile".to_vec(),
        b"-NonInteractive".to_vec(),
        b"-ExecutionPolicy".to_vec(),
        b"Bypass".to_vec(),
        b"-EncodedCommand".to_vec(),
        base64_encode(&utf16),
    ]
}

fn upload_bytes_with_program(
    host: &krill_app_core::ssh_hosts::SshHost,
    filename: &str,
    bytes: &[u8],
    program: &std::ffi::OsStr,
    timeout: Duration,
) -> Option<String> {
    use std::io::{Read as _, Write as _};
    use std::process::Stdio;
    if bytes.is_empty() || bytes.len() > MAX_CLIPBOARD_IMAGE_BYTES {
        return None;
    }
    let destination = host.destination.trim();
    if !krill_hosts::ssh::valid_host(destination) {
        return None;
    }
    let filename = sanitize_remote_filename(filename);
    let mut args = host.to_ssh_options().common_args(10);
    args.extend([
        destination.to_owned(),
        // A private, unique directory prevents collisions and follows the remote TMPDIR.
        format!(
            "umask 077; d=$(mktemp -d \"${{TMPDIR:-/tmp}}/krill-paste.XXXXXXXX\" 2>/dev/null || mktemp -d /tmp/krill-paste.XXXXXXXX) || exit 1; \
             if cat > \"$d/{filename}\"; then printf '%s\\n' \"$d/{filename}\"; \
             else rm -rf \"$d\"; exit 1; fi"
        ),
    ]);
    let mut child = krill_app_core::platform::background_command(program)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    // The writer owns stdin and drops it before wait: remote cat needs EOF to finish.
    // Poll on the caller thread so a blocked write or stalled SSH is also bounded.
    let success = std::thread::scope(|scope| {
        let writer = scope.spawn(move || stdin.write_all(bytes).is_ok());
        let deadline = std::time::Instant::now() + timeout;
        let exited = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.success(),
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => {
                    child.kill().ok();
                    child.wait().ok();
                    break false;
                }
            }
        };
        writer.join().unwrap_or(false) && exited
    });
    if !success {
        return None;
    }
    let mut output = Vec::new();
    child
        .stdout
        .take()?
        .take(4097)
        .read_to_end(&mut output)
        .ok()?;
    if output.len() > 4096 {
        return None;
    }
    let path = String::from_utf8(output)
        .ok()?
        .trim_end_matches('\n')
        .to_owned();
    if !path.starts_with('/') || path.contains(['\n', '\r', '\0']) {
        return None;
    }
    Some(path)
}

pub(super) fn upload_local_file_to_remote(
    target: &RemoteUploadTarget,
    path: &std::path::Path,
) -> Option<String> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    let max_bytes = u64::try_from(MAX_CLIPBOARD_IMAGE_BYTES).ok()?;
    if !metadata.is_file() || metadata.len() > max_bytes {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut bytes).ok()?;
    if bytes.is_empty() || bytes.len() > MAX_CLIPBOARD_IMAGE_BYTES {
        return None;
    }
    let filename = path
        .file_name()
        .and_then(|name| name.to_str())
        .map_or_else(|| "pasted-file".to_owned(), sanitize_remote_filename);
    upload_bytes_to_remote_target(target, &filename, &bytes)
}

fn upload_local_paths(
    target: &RemoteUploadTarget,
    paths: &[&std::path::PathBuf],
    policy: DropPolicy,
) -> Option<Vec<u8>> {
    let mut remote_paths: Vec<String> = Vec::new();
    for path in paths {
        remote_paths.push(upload_local_file_to_remote(target, path)?);
    }
    if remote_paths.is_empty() {
        return None;
    }
    krill_term::paste::dropped_with_policy(remote_paths.iter().map(String::as_bytes), policy)
}

fn upload_clipboard_image(
    target: &RemoteUploadTarget,
    img: &gpui::Image,
    policy: DropPolicy,
) -> Option<Vec<u8>> {
    if img.bytes.is_empty() || img.bytes.len() > MAX_CLIPBOARD_IMAGE_BYTES {
        return None;
    }
    let sniffed_ext = sniff_clipboard_image_extension(&img.bytes, img.format);
    let (ext, payload): (&str, Vec<u8>) =
        if sniffed_ext == "tiff" || img.format == gpui::ImageFormat::Tiff {
            if let Some(png) = krill_app_core::platform::tiff_to_png(&img.bytes) {
                ("png", png)
            } else {
                (sniffed_ext, img.bytes.clone())
            }
        } else {
            (sniffed_ext, img.bytes.clone())
        };
    let filename = format!("clipboard-{:016x}.{}", img.id, ext);
    let remote_path = upload_bytes_to_remote_target(target, &filename, &payload)?;
    krill_term::paste::dropped_with_policy([remote_path.as_bytes()], policy)
}

#[cfg(all(test, unix))]
impl Shell {
    pub(super) fn begin_plain_paste_with_policy_for_test(
        &mut self,
        policy: DropPolicy,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let id = self.begin_clipboard_paste(window, cx)?;
        if let Some(entry) = self.paste_queue.entries.back_mut() {
            entry.drop_policy = Some(policy);
        }
        Some(id)
    }

    pub(super) fn complete_attachment_paste_for_test(
        &mut self,
        id: u64,
        payload: Option<Vec<u8>>,
        attachment: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.complete_attachment_paste(id, payload, attachment, window, cx);
    }
}

pub(crate) fn save_clipboard_image(img: &gpui::Image) -> std::io::Result<std::path::PathBuf> {
    use std::borrow::Cow;
    use std::io::{self, Write as _};

    if img.bytes.is_empty() || img.bytes.len() > MAX_CLIPBOARD_IMAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "clipboard image size out of bounds",
        ));
    }
    let dir = std::env::temp_dir().join("krill-paste");
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).ok();
    }
    let sniffed_ext = sniff_clipboard_image_extension(&img.bytes, img.format);
    let (ext, payload): (&str, Cow<'_, [u8]>) =
        if sniffed_ext == "tiff" || img.format == gpui::ImageFormat::Tiff {
            if let Some(png) = krill_app_core::platform::tiff_to_png(&img.bytes) {
                ("png", Cow::Owned(png))
            } else {
                (sniffed_ext, Cow::Borrowed(img.bytes.as_slice()))
            }
        } else {
            (sniffed_ext, Cow::Borrowed(img.bytes.as_slice()))
        };
    let filename = format!("clipboard-{:016x}.{ext}", img.id);
    let path = dir.join(filename);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use krill_proto::os::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut file = opts.open(&path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(&payload)?;
    file.sync_all()?;
    Ok(path)
}

pub(crate) fn save_clipboard_text(text: &str) -> std::io::Result<std::path::PathBuf> {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};

    static PASTE_SEQ: AtomicU64 = AtomicU64::new(1);

    let dir = std::env::temp_dir().join("krill-paste");
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).ok();
    }
    let filename = format!(
        "paste-{}-{}.txt",
        std::process::id(),
        PASTE_SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let path = dir.join(filename);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use krill_proto::os::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut file = opts.open(&path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    Ok(path)
}

#[cfg(all(test, unix))]
mod tests;
