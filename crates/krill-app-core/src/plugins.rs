//! Desktop plugin runtime state, daemon IPC client, GPUI actions, and keybinding sync.

use std::io::{self, Write as _};
use std::path::Path;
use std::time::Duration;

use gpui::{Action, App, Global, KeyBinding};
use krill_proto::daemon::{self, Paths};
use krill_proto::ipc::{self, ClientRole};
use krill_proto::plugins::manifest::CommandScope;
use krill_proto::plugins::rpc::{
    PluginActiveCommand, PluginActiveQuickCommand, PluginActiveStatusBarItem, PluginInstallPreview,
    PluginInstallSource, PluginLogEntry, PluginRpcReply, PluginRpcRequest, PluginSnapshot,
};
use krill_proto::plugins::{decode_reply, encode_request};

const RPC_TIMEOUT: Duration = Duration::from_secs(30);

/// Parameterized GPUI action executed when a user invokes a `declarative` plugin
/// command via keybinding, command palette, or status bar button.
#[derive(Action, Clone, Debug, PartialEq, Eq)]
#[action(namespace = krill_plugins, no_json)]
pub struct RunPluginCommand {
    pub plugin_key: String,
    pub command_id: String,
}

/// Global cached plugin snapshot + transient UI preview/logs state.
#[derive(Debug, Default)]
pub struct PluginState {
    pub snapshot: PluginSnapshot,
    pub loaded: bool,
    pub busy: bool,
    pub last_error: Option<String>,
    pub pending_preview: Option<(PluginInstallSource, PluginInstallPreview)>,
    pub logs: Vec<PluginLogEntry>,
    pub applied_language_pack: Option<(String, String)>,
}

impl Global for PluginState {}

pub fn ensure_global(cx: &mut App) {
    if !cx.has_global::<PluginState>() {
        cx.set_global(PluginState::default());
    }
}

pub fn snapshot(cx: &App) -> PluginSnapshot {
    cx.try_global::<PluginState>()
        .map(|s| s.snapshot.clone())
        .unwrap_or_default()
}

pub fn active_commands(cx: &App) -> Vec<PluginActiveCommand> {
    cx.try_global::<PluginState>()
        .map(|s| s.snapshot.active_commands.clone())
        .unwrap_or_default()
}

pub fn active_quick_commands(cx: &App) -> Vec<PluginActiveQuickCommand> {
    cx.try_global::<PluginState>()
        .map(|s| s.snapshot.active_quick_commands.clone())
        .unwrap_or_default()
}

pub fn active_status_bar_items(cx: &App) -> Vec<PluginActiveStatusBarItem> {
    cx.try_global::<PluginState>()
        .map(|s| s.snapshot.active_status_bar_items.clone())
        .unwrap_or_default()
}

pub fn find_active_command(
    cx: &App,
    plugin_key: &str,
    command_id: &str,
) -> Option<PluginActiveCommand> {
    cx.try_global::<PluginState>().and_then(|s| {
        s.snapshot
            .active_commands
            .iter()
            .find(|c| c.plugin_key == plugin_key && c.command_id == command_id)
            .cloned()
    })
}

/// Converts active declarative plugin keybindings into GPUI [`KeyBinding`]s.
///
/// Built-in and user `keys.toml` bindings are bound AFTER plugin bindings in
/// `settings::bindings`, ensuring built-in and user overrides always win.
pub fn plugin_key_bindings(cx: &App) -> Vec<KeyBinding> {
    let Some(state) = cx.try_global::<PluginState>() else {
        return Vec::new();
    };
    if !state.snapshot.system_enabled {
        return Vec::new();
    }
    state
        .snapshot
        .active_keybindings
        .iter()
        .map(|kb| {
            let mac_chord = normalize_chord_to_gpui(&kb.chord);
            let ctx = match kb.scope {
                CommandScope::Global => None,
                CommandScope::Workspace => Some("Shell"),
            };
            crate::keys::bind(
                &mac_chord,
                RunPluginCommand {
                    plugin_key: kb.plugin_key.clone(),
                    command_id: kb.command_id.clone(),
                },
                ctx,
            )
        })
        .collect()
}

/// Translates canonical manifest chord syntax (`mod+shift+k`) into GPUI macOS chord
/// syntax (`cmd-shift-k`), which [`crate::keys::bind`] maps to `ctrl-shift-k` on non-macOS.
#[must_use]
pub fn normalize_chord_to_gpui(chord: &str) -> String {
    chord
        .split('+')
        .map(|part| match part.trim().to_ascii_lowercase().as_str() {
            "mod" | "cmd" | "meta" | "super" => "cmd".to_owned(),
            "ctrl" | "control" => "ctrl".to_owned(),
            "alt" | "option" | "opt" => "alt".to_owned(),
            "shift" => "shift".to_owned(),
            other => other.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("-")
}

/// Synchronous single-request RPC to `krilld` (run on background executor only).
pub fn rpc_sync(state_dir: Option<&Path>, req: &PluginRpcRequest) -> io::Result<PluginRpcReply> {
    let paths = if let Some(dir) = state_dir {
        Paths::with_state_dir(dir)?
    } else {
        if cfg!(test) || krill_log::is_test_process() {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "plugins daemon disabled in unit tests without explicit state_dir",
            ));
        }
        Paths::dev()?
    };
    let hello = daemon::client_hello(ClientRole::App, "krill-app-plugins");
    let mut conn = daemon::connect(&paths, &hello).map_err(io::Error::other)?;
    if conn.negotiated.ext_features & ipc::EXT_FEAT_PLUGINS == 0 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "connected krilld does not support plugins",
        ));
    }
    conn.stream.set_read_timeout(Some(RPC_TIMEOUT))?;
    conn.stream.set_write_timeout(Some(RPC_TIMEOUT))?;
    let frame = encode_request(req).map_err(io::Error::other)?;
    conn.stream.write_all(&frame)?;
    let Some((kind, body)) = ipc::read_frame(&mut conn.stream)? else {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "daemon closed connection before replying",
        ));
    };
    decode_reply(kind, &body).map_err(io::Error::other)
}

/// Applies a fresh [`PluginSnapshot`] to `PluginState`, `krill-ui` dynamic app/terminal
/// theme registries, language pack overlay, and desktop keybindings.
pub fn apply_snapshot(snapshot: PluginSnapshot, cx: &mut App) {
    ensure_global(cx);
    crate::ui::set_plugin_app_themes(&snapshot.active_app_themes);
    crate::ui::set_plugin_terminal_themes(&snapshot.active_terminal_themes);

    let desired_lp = crate::settings::current(cx).plugin_language_pack.clone();
    let should_load_lp = desired_lp.as_deref().and_then(|sel| {
        let (key, locale) = sel.split_once(':')?;
        snapshot
            .active_language_packs
            .iter()
            .any(|lp| lp.plugin_key == key && lp.locale == locale)
            .then(|| (key.to_owned(), locale.to_owned()))
    });

    let state = cx.global_mut::<PluginState>();
    let prev_lp = state.applied_language_pack.clone();
    state.snapshot = snapshot;
    state.loaded = true;
    state.busy = false;

    if let Some((key, locale)) = should_load_lp {
        if prev_lp.as_ref() != Some(&(key.clone(), locale.clone())) {
            load_language_pack_async(key, locale, cx);
        }
    } else if prev_lp.is_some() || crate::i18n::active_plugin_language_pack().is_some() {
        cx.global_mut::<PluginState>().applied_language_pack = None;
        crate::i18n::set_plugin_language_pack(None);
    }

    crate::settings::refresh_plugin_runtime(cx);
    cx.refresh_windows();
}

/// Fetches the latest plugin snapshot in the background and applies it.
pub fn refresh_async(cx: &mut App) {
    ensure_global(cx);
    let state_dir = crate::settings::state_dir(cx);
    if (cfg!(test) || krill_log::is_test_process()) && state_dir.is_none() {
        return;
    }
    cx.spawn(async move |cx| {
        let reply = cx
            .background_executor()
            .spawn(async move { rpc_sync(state_dir.as_deref(), &PluginRpcRequest::List) })
            .await;
        cx.update(|cx| {
            ensure_global(cx);
            match reply {
                Ok(PluginRpcReply::Snapshot(snap)) => {
                    cx.global_mut::<PluginState>().last_error = None;
                    apply_snapshot(snap, cx);
                }
                Ok(PluginRpcReply::Error { code, message }) => {
                    tracing::warn!(code = %code, message = %message, "plugin refresh RPC failed");
                    let s = cx.global_mut::<PluginState>();
                    s.busy = false;
                    s.last_error = Some(crate::i18n::cached_notice(&message));
                    cx.refresh_windows();
                }
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotConnected => {}
                Err(_) => {
                    // Best-effort startup/poll refresh: keep previous state.
                    cx.global_mut::<PluginState>().busy = false;
                }
            }
        });
    })
    .detach();
}

/// Fetches and activates a specific plugin language pack from `krilld`.
pub fn load_language_pack_async(plugin_key: String, locale: String, cx: &mut App) {
    ensure_global(cx);
    let state_dir = crate::settings::state_dir(cx);
    if (cfg!(test) || krill_log::is_test_process()) && state_dir.is_none() {
        return;
    }
    cx.spawn(async move |cx| {
        let req = PluginRpcRequest::ReadLanguagePack {
            plugin_key: plugin_key.clone(),
            locale: locale.clone(),
        };
        let reply = cx
            .background_executor()
            .spawn(async move { rpc_sync(state_dir.as_deref(), &req) })
            .await;
        cx.update(|cx| {
            ensure_global(cx);
            if let Ok(PluginRpcReply::LanguagePack(pack)) = reply {
                crate::i18n::set_plugin_language_pack(Some(&pack));
                cx.global_mut::<PluginState>().applied_language_pack = Some((plugin_key, locale));
                crate::menu_bar::refresh_language(cx);
                cx.refresh_windows();
            } else {
                crate::i18n::set_plugin_language_pack(None);
                cx.global_mut::<PluginState>().applied_language_pack = None;
                cx.refresh_windows();
            }
        });
    })
    .detach();
}

/// Syncs `settings.plugin_language_pack` with the live i18n overlay.
pub fn sync_selected_language_pack(selection: Option<&str>, cx: &mut App) {
    ensure_global(cx);
    let Some(sel) = selection else {
        if crate::i18n::active_plugin_language_pack().is_some()
            || cx.global::<PluginState>().applied_language_pack.is_some()
        {
            cx.global_mut::<PluginState>().applied_language_pack = None;
            crate::i18n::set_plugin_language_pack(None);
            crate::menu_bar::refresh_language(cx);
        }
        return;
    };
    let Some((key, locale)) = sel.split_once(':') else {
        return;
    };
    let state = cx.global::<PluginState>();
    let matches_active = state
        .snapshot
        .active_language_packs
        .iter()
        .any(|lp| lp.plugin_key == key && lp.locale == locale);
    if !matches_active {
        if crate::i18n::active_plugin_language_pack().is_some() {
            cx.global_mut::<PluginState>().applied_language_pack = None;
            crate::i18n::set_plugin_language_pack(None);
            crate::menu_bar::refresh_language(cx);
        }
        return;
    }
    if state.applied_language_pack.as_ref() != Some(&(key.to_owned(), locale.to_owned())) {
        load_language_pack_async(key.to_owned(), locale.to_owned(), cx);
    }
}

/// Runs a mutating or inspect/logs plugin RPC on the background executor and updates
/// [`PluginState`] when done.
pub fn run_rpc_async(
    req: PluginRpcRequest,
    preview_source: Option<PluginInstallSource>,
    cx: &mut App,
) {
    ensure_global(cx);
    cx.global_mut::<PluginState>().busy = true;
    cx.global_mut::<PluginState>().last_error = None;
    cx.refresh_windows();
    let state_dir = crate::settings::state_dir(cx);
    cx.spawn(async move |cx| {
        let reply = cx
            .background_executor()
            .spawn(async move { rpc_sync(state_dir.as_deref(), &req) })
            .await;
        cx.update(|cx| {
            ensure_global(cx);
            match reply {
                Ok(PluginRpcReply::Snapshot(snap)) => {
                    let s = cx.global_mut::<PluginState>();
                    s.pending_preview = None;
                    s.last_error = None;
                    apply_snapshot(snap, cx);
                }
                Ok(PluginRpcReply::Preview(preview)) => {
                    let s = cx.global_mut::<PluginState>();
                    s.busy = false;
                    s.last_error = None;
                    if let Some(src) = preview_source {
                        s.pending_preview = Some((src, preview));
                    }
                    cx.refresh_windows();
                }
                Ok(PluginRpcReply::Logs(logs)) => {
                    let s = cx.global_mut::<PluginState>();
                    s.busy = false;
                    s.logs = logs;
                    cx.refresh_windows();
                }
                Ok(PluginRpcReply::Error { code, message }) => {
                    tracing::warn!(code = %code, message = %message, "plugin RPC returned error");
                    let s = cx.global_mut::<PluginState>();
                    s.busy = false;
                    s.last_error = Some(crate::i18n::cached_notice(&message));
                    cx.refresh_windows();
                }
                Ok(_) => {
                    cx.global_mut::<PluginState>().busy = false;
                    cx.refresh_windows();
                }
                Err(e) => {
                    tracing::warn!(error = %e, "plugin RPC transport failed");
                    let s = cx.global_mut::<PluginState>();
                    s.busy = false;
                    s.last_error =
                        Some(crate::i18n::catalog::settings::IO_GENERIC.get().to_owned());
                    cx.refresh_windows();
                }
            }
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_manifest_chords_to_gpui() {
        assert_eq!(normalize_chord_to_gpui("mod+shift+k"), "cmd-shift-k");
        assert_eq!(normalize_chord_to_gpui("ctrl+alt+p"), "ctrl-alt-p");
        assert_eq!(normalize_chord_to_gpui("cmd+option+1"), "cmd-alt-1");
    }
}
