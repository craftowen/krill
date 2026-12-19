//! `krill plugin` CLI: community plugin lifecycle, validation, consent gating, and audit logs.

use std::ffi::OsString;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use krill_proto::daemon::{self, Paths};
use krill_proto::ipc::{self, ClientRole};
use krill_proto::plugins::consent::PluginConsentState;
use krill_proto::plugins::hash::compute_plugin_tree_hash;
use krill_proto::plugins::manifest::{MANIFEST_FILE_NAME, parse_and_validate_manifest};
use krill_proto::plugins::rpc::{
    PluginInstallSource, PluginRpcReply, PluginRpcRequest, PluginSnapshot,
};
use krill_proto::plugins::{decode_reply, encode_request};

const USAGE: &str = "\
usage: krill plugin <command> [options]

Commands:
  krill plugin ls [--json]
  krill plugin validate <path> [--json]
  krill plugin inspect <path-or-git-url> [--ref <tag-or-sha>] [--subpath <dir>] [--json]
  krill plugin install <path-or-git-url> [--ref <tag-or-sha>] [--subpath <dir>] [--approve] [--json]
  krill plugin enable <plugin-key> [--approve] [--json]
  krill plugin disable <plugin-key> [--json]
  krill plugin rollback <plugin-key> [--json]
  krill plugin remove|rm <plugin-key> [--json]
  krill plugin reload [--json]
  krill plugin set-master <on|off> [--json]
  krill plugin dev add <path> [--json]
  krill plugin dev rm <path> [--json]
  krill plugin logs [<plugin-key>] [--limit <n>] [--json]";

const RPC_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug)]
struct UsageError(String);

impl std::fmt::Display for UsageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UsageError {}

fn usage_err(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, UsageError(msg.into()))
}

pub fn run(raw: &[OsString]) -> ExitCode {
    let Ok(args) = raw
        .iter()
        .cloned()
        .map(OsString::into_string)
        .collect::<Result<Vec<_>, _>>()
    else {
        eprintln!("plugin: arguments must be UTF-8");
        return ExitCode::from(2);
    };
    if args.is_empty()
        || matches!(
            args.first().map(String::as_str),
            Some("-h" | "--help" | "help")
        )
        || matches!(args.as_slice(), [_, flag] if matches!(flag.as_str(), "-h" | "--help"))
    {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    match dispatch(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e)
            if e.get_ref()
                .is_some_and(<dyn std::error::Error + Send + Sync>::is::<UsageError>) =>
        {
            eprintln!("plugin: {e}");
            ExitCode::from(2)
        }
        Err(e) => {
            eprintln!("plugin: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Sends a single plugin RPC request to the local daemon (launching it if needed).
pub(crate) fn rpc(req: &PluginRpcRequest) -> io::Result<PluginRpcReply> {
    let paths = Paths::dev().map_err(io::Error::other)?;
    let hello = daemon::client_hello(ClientRole::Cli, "krill-plugin");
    let mut conn = daemon::connect(&paths, &hello).map_err(io::Error::other)?;
    if conn.negotiated.ext_features & ipc::EXT_FEAT_PLUGINS == 0 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "connected krilld does not support plugins (upgrade or restart daemon)",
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
    let reply = decode_reply(kind, &body).map_err(io::Error::other)?;
    if let PluginRpcReply::Error { code, message } = reply {
        return Err(io::Error::other(format!("{code}: {message}")));
    }
    Ok(reply)
}

/// Best-effort read of active plugin snapshot without launching the daemon.
pub(crate) fn try_list_active_snapshot() -> Option<PluginSnapshot> {
    let paths = Paths::dev().ok()?;
    let hello = daemon::client_hello(ClientRole::Cli, "krill-skills");
    let mut conn = daemon::handshake(&paths.socket, &hello, Duration::from_secs(2)).ok()?;
    if conn.negotiated.ext_features & ipc::EXT_FEAT_PLUGINS == 0 {
        return None;
    }
    conn.stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .ok();
    conn.stream
        .set_write_timeout(Some(Duration::from_secs(3)))
        .ok();
    let frame = encode_request(&PluginRpcRequest::List).ok()?;
    conn.stream.write_all(&frame).ok()?;
    let (kind, body) = ipc::read_frame(&mut conn.stream).ok()??;
    match decode_reply(kind, &body).ok()? {
        PluginRpcReply::Snapshot(snap) => Some(snap),
        _ => None,
    }
}

/// Reads one plugin skill markdown document from the running daemon.
pub(crate) fn try_read_plugin_skill(plugin_key: &str, skill_id: &str) -> Option<String> {
    let paths = Paths::dev().ok()?;
    let hello = daemon::client_hello(ClientRole::Cli, "krill-skills");
    let mut conn = daemon::handshake(&paths.socket, &hello, Duration::from_secs(2)).ok()?;
    if conn.negotiated.ext_features & ipc::EXT_FEAT_PLUGINS == 0 {
        return None;
    }
    conn.stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .ok();
    conn.stream
        .set_write_timeout(Some(Duration::from_secs(3)))
        .ok();
    let frame = encode_request(&PluginRpcRequest::ReadSkill {
        plugin_key: plugin_key.to_owned(),
        skill_id: skill_id.to_owned(),
    })
    .ok()?;
    conn.stream.write_all(&frame).ok()?;
    let (kind, body) = ipc::read_frame(&mut conn.stream).ok()??;
    match decode_reply(kind, &body).ok()? {
        PluginRpcReply::Skill { content, .. } => Some(content),
        _ => None,
    }
}

fn dispatch(args: &[String]) -> io::Result<()> {
    let Some((sub, rest)) = args.split_first() else {
        return Err(usage_err(USAGE));
    };
    match sub.as_str() {
        "ls" | "list" => cmd_list(rest),
        "validate" => cmd_validate(rest),
        "inspect" => cmd_inspect(rest),
        "install" => cmd_install(rest),
        "enable" => cmd_enable(rest),
        "disable" => cmd_disable(rest),
        "rollback" => cmd_rollback(rest),
        "remove" | "rm" | "uninstall" => cmd_remove(rest),
        "reload" => cmd_reload(rest),
        "set-master" => cmd_set_master(rest),
        "dev" => cmd_dev(rest),
        "logs" => cmd_logs(rest),
        other => Err(usage_err(format!("unknown subcommand '{other}'\n{USAGE}"))),
    }
}

fn cmd_list(args: &[String]) -> io::Result<()> {
    let json = parse_only_json(args)?;
    let PluginRpcReply::Snapshot(snap) = rpc(&PluginRpcRequest::List)? else {
        return Err(io::Error::other("unexpected daemon reply"));
    };
    print_snapshot(&snap, json)
}

fn cmd_validate(args: &[String]) -> io::Result<()> {
    let mut path = None;
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            a if !a.starts_with('-') && path.is_none() => path = Some(a.to_owned()),
            other => return Err(usage_err(format!("unexpected argument '{other}'"))),
        }
    }
    let path = path.ok_or_else(|| usage_err("usage: krill plugin validate <path> [--json]"))?;
    let abs = absolutize_path(&path)?;
    let manifest_bytes = std::fs::read(abs.join(MANIFEST_FILE_NAME))
        .map_err(|e| io::Error::other(format!("cannot read {MANIFEST_FILE_NAME}: {e}")))?;
    let manifest = parse_and_validate_manifest(&manifest_bytes, Some(krill_version::VERSION))
        .map_err(|e| io::Error::other(format!("manifest invalid: {e}")))?;
    let hash = compute_plugin_tree_hash(&abs, true)
        .map_err(|e| io::Error::other(format!("tree hash failed: {e}")))?;
    if json {
        print_json(&serde_json::json!({
            "valid": true,
            "id": manifest.id,
            "name": manifest.name,
            "version": manifest.version,
            "execution": manifest.execution,
            "treeHash": hash.content_hash,
            "fileCount": hash.file_count,
            "totalBytes": hash.total_bytes,
            "contributes": {
                "themes": manifest.contributes.themes.len(),
                "terminalThemes": manifest.contributes.terminal_themes.len(),
                "languagePacks": manifest.contributes.language_packs.len(),
                "agentPresets": manifest.contributes.agent_presets.len(),
                "screenRules": manifest.contributes.screen_rules.len(),
                "skills": manifest.contributes.skills.len(),
                "commands": manifest.contributes.commands.len(),
                "keybindings": manifest.contributes.keybindings.len(),
                "quickCommands": manifest.contributes.quick_commands.len(),
                "statusBarItems": manifest.contributes.status_bar_items.len(),
            },
        }))?;
    } else {
        let short_hash = hash.content_hash.get(..16).unwrap_or(&hash.content_hash);
        println!(
            "valid\t{}\t{}\t{}\tfiles={}\tbytes={}\thash={short_hash}",
            manifest.id,
            manifest.version,
            manifest.execution.as_str(),
            hash.file_count,
            hash.total_bytes,
        );
    }
    Ok(())
}

fn cmd_inspect(args: &[String]) -> io::Result<()> {
    let (source, _approve, json) = parse_source_args(args, false)?;
    let PluginRpcReply::Preview(preview) = rpc(&PluginRpcRequest::InspectSource { source })? else {
        return Err(io::Error::other("unexpected daemon reply"));
    };
    if json {
        print_json(&preview)?;
    } else {
        println!(
            "key={}\nname={}\nversion={}\nexecution={}\ntrust={:?}\nneeds_consent={}\nfiles={}\nbytes={}\nhash={}\nconsent_fingerprint={}",
            preview.key,
            preview.name,
            preview.version,
            preview.execution.as_str(),
            preview.trust,
            preview.needs_consent,
            preview.file_count,
            preview.total_bytes,
            preview.content_hash,
            preview.consent_fingerprint,
        );
        if !preview.keybinding_conflicts.is_empty() {
            println!(
                "keybinding_conflicts={}",
                preview.keybinding_conflicts.join(", ")
            );
        }
        if !preview.warnings.is_empty() {
            println!("warnings={}", preview.warnings.join(" | "));
        }
    }
    Ok(())
}

fn cmd_install(args: &[String]) -> io::Result<()> {
    let (source, approve, json) = parse_source_args(args, true)?;
    let PluginRpcReply::Snapshot(snap) = rpc(&PluginRpcRequest::Install { source, approve })?
    else {
        return Err(io::Error::other("unexpected daemon reply"));
    };
    print_snapshot(&snap, json)
}

fn cmd_enable(args: &[String]) -> io::Result<()> {
    let mut key = None;
    let mut approve = false;
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "--approve" => approve = true,
            "--json" => json = true,
            a if !a.starts_with('-') && key.is_none() => key = Some(a.to_owned()),
            other => return Err(usage_err(format!("unexpected argument '{other}'"))),
        }
    }
    let plugin_key = key
        .ok_or_else(|| usage_err("usage: krill plugin enable <plugin-key> [--approve] [--json]"))?;
    let approve_fingerprint = if approve {
        let PluginRpcReply::Snapshot(current) = rpc(&PluginRpcRequest::List)? else {
            return Err(io::Error::other("unexpected daemon reply"));
        };
        current
            .plugins
            .into_iter()
            .find(|p| p.key == plugin_key)
            .map(|p| p.consent_fingerprint)
    } else {
        None
    };
    let PluginRpcReply::Snapshot(snap) = rpc(&PluginRpcRequest::SetEnabled {
        plugin_key,
        enabled: true,
        approve_fingerprint,
    })?
    else {
        return Err(io::Error::other("unexpected daemon reply"));
    };
    print_snapshot(&snap, json)
}

fn cmd_disable(args: &[String]) -> io::Result<()> {
    let (plugin_key, json) = parse_key_and_json(args, "disable")?;
    let PluginRpcReply::Snapshot(snap) = rpc(&PluginRpcRequest::SetEnabled {
        plugin_key,
        enabled: false,
        approve_fingerprint: None,
    })?
    else {
        return Err(io::Error::other("unexpected daemon reply"));
    };
    print_snapshot(&snap, json)
}

fn cmd_rollback(args: &[String]) -> io::Result<()> {
    let (plugin_key, json) = parse_key_and_json(args, "rollback")?;
    let PluginRpcReply::Snapshot(snap) = rpc(&PluginRpcRequest::Rollback { plugin_key })? else {
        return Err(io::Error::other("unexpected daemon reply"));
    };
    print_snapshot(&snap, json)
}

fn cmd_remove(args: &[String]) -> io::Result<()> {
    let (plugin_key, json) = parse_key_and_json(args, "remove")?;
    let PluginRpcReply::Snapshot(snap) = rpc(&PluginRpcRequest::Remove { plugin_key })? else {
        return Err(io::Error::other("unexpected daemon reply"));
    };
    print_snapshot(&snap, json)
}

fn cmd_reload(args: &[String]) -> io::Result<()> {
    let json = parse_only_json(args)?;
    let PluginRpcReply::Snapshot(snap) = rpc(&PluginRpcRequest::Reload)? else {
        return Err(io::Error::other("unexpected daemon reply"));
    };
    print_snapshot(&snap, json)
}

fn cmd_set_master(args: &[String]) -> io::Result<()> {
    let mut state = None;
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            "on" | "true" | "enable" if state.is_none() => state = Some(true),
            "off" | "false" | "disable" if state.is_none() => state = Some(false),
            other => return Err(usage_err(format!("unexpected argument '{other}'"))),
        }
    }
    let enabled =
        state.ok_or_else(|| usage_err("usage: krill plugin set-master <on|off> [--json]"))?;
    let PluginRpcReply::Snapshot(snap) = rpc(&PluginRpcRequest::SetSystemEnabled { enabled })?
    else {
        return Err(io::Error::other("unexpected daemon reply"));
    };
    print_snapshot(&snap, json)
}

fn cmd_dev(args: &[String]) -> io::Result<()> {
    let Some((action, rest)) = args.split_first() else {
        return Err(usage_err(
            "usage: krill plugin dev add <path> [--json] | krill plugin dev rm <path> [--json]",
        ));
    };
    let mut path = None;
    let mut json = false;
    for arg in rest {
        match arg.as_str() {
            "--json" => json = true,
            a if !a.starts_with('-') && path.is_none() => path = Some(a.to_owned()),
            other => return Err(usage_err(format!("unexpected argument '{other}'"))),
        }
    }
    let path = path.ok_or_else(|| {
        usage_err(
            "usage: krill plugin dev add <path> [--json] | krill plugin dev rm <path> [--json]",
        )
    })?;
    let abs = absolutize_path(&path)?;
    let abs_str = abs.to_string_lossy().into_owned();
    let req = match action.as_str() {
        "add" => PluginRpcRequest::AddDevFolder { path: abs_str },
        "rm" | "remove" => PluginRpcRequest::RemoveDevFolder { path: abs_str },
        other => return Err(usage_err(format!("unknown dev subcommand '{other}'"))),
    };
    let PluginRpcReply::Snapshot(snap) = rpc(&req)? else {
        return Err(io::Error::other("unexpected daemon reply"));
    };
    print_snapshot(&snap, json)
}

fn cmd_logs(args: &[String]) -> io::Result<()> {
    let mut plugin_key = None;
    let mut limit: u16 = 50;
    let mut json = false;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--json" => json = true,
            "--limit" => {
                let raw = it
                    .next()
                    .ok_or_else(|| usage_err("missing value for --limit"))?;
                limit = raw
                    .parse::<u16>()
                    .map_err(|_| usage_err(format!("invalid --limit '{raw}'")))?;
            }
            a if !a.starts_with('-') && plugin_key.is_none() => plugin_key = Some(a.to_owned()),
            other => return Err(usage_err(format!("unexpected argument '{other}'"))),
        }
    }
    let PluginRpcReply::Logs(entries) = rpc(&PluginRpcRequest::GetLogs { plugin_key, limit })?
    else {
        return Err(io::Error::other("unexpected daemon reply"));
    };
    if json {
        print_json(&entries)?;
    } else {
        for e in entries {
            println!(
                "{}\t{}\t{}\t{}\t{}",
                e.timestamp_ms, e.level, e.plugin_key, e.event, e.detail
            );
        }
    }
    Ok(())
}

fn parse_only_json(args: &[String]) -> io::Result<bool> {
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            other => return Err(usage_err(format!("unexpected argument '{other}'"))),
        }
    }
    Ok(json)
}

fn parse_key_and_json(args: &[String], cmd: &str) -> io::Result<(String, bool)> {
    let mut key = None;
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            a if !a.starts_with('-') && key.is_none() => key = Some(a.to_owned()),
            other => return Err(usage_err(format!("unexpected argument '{other}'"))),
        }
    }
    let key =
        key.ok_or_else(|| usage_err(format!("usage: krill plugin {cmd} <plugin-key> [--json]")))?;
    Ok((key, json))
}

fn parse_source_args(
    args: &[String],
    allow_approve: bool,
) -> io::Result<(PluginInstallSource, bool, bool)> {
    let mut target = None;
    let mut ref_name = None;
    let mut subpath = None;
    let mut approve = false;
    let mut json = false;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--ref" => {
                ref_name = Some(
                    it.next()
                        .ok_or_else(|| usage_err("missing value for --ref"))?
                        .clone(),
                );
            }
            "--subpath" => {
                subpath = Some(
                    it.next()
                        .ok_or_else(|| usage_err("missing value for --subpath"))?
                        .clone(),
                );
            }
            "--approve" if allow_approve => approve = true,
            "--json" => json = true,
            a if !a.starts_with('-') && target.is_none() => target = Some(a.to_owned()),
            other => return Err(usage_err(format!("unexpected argument '{other}'"))),
        }
    }
    let target = target.ok_or_else(|| usage_err("missing <path-or-git-url> argument"))?;
    let source = if is_git_url(&target) {
        PluginInstallSource::Git {
            url: target,
            ref_name,
            subpath,
        }
    } else {
        if ref_name.is_some() || subpath.is_some() {
            return Err(usage_err("--ref and --subpath are only valid for Git URLs"));
        }
        let abs = absolutize_path(&target)?;
        PluginInstallSource::LocalFolder {
            path: abs.to_string_lossy().into_owned(),
        }
    };
    Ok((source, approve, json))
}

fn is_git_url(s: &str) -> bool {
    let trimmed = s.trim();
    trimmed.starts_with("https://")
        || trimmed.starts_with("ssh://")
        || trimmed.starts_with("git@")
        || trimmed.starts_with("http://")
        || trimmed.starts_with("file://")
}

fn absolutize_path(raw: &str) -> io::Result<PathBuf> {
    let p = Path::new(raw);
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()?.join(p)
    };
    Ok(std::fs::canonicalize(&joined).unwrap_or(joined))
}

fn print_snapshot(snap: &PluginSnapshot, json: bool) -> io::Result<()> {
    if json {
        return print_json(snap);
    }
    if !snap.system_enabled {
        println!("(plugins master switch is OFF)");
    }
    if snap.plugins.is_empty() {
        println!("no plugins installed");
        return Ok(());
    }
    println!("KEY\tVERSION\tTIER\tSTATUS\tNAME");
    for p in &snap.plugins {
        let status = if let Some(err) = &p.load_error {
            format!("error({err})")
        } else if !p.enabled {
            match p.consent_state {
                PluginConsentState::Pending => "pending-consent".to_owned(),
                _ => "disabled".to_owned(),
            }
        } else if !snap.system_enabled {
            "paused".to_owned()
        } else {
            "enabled".to_owned()
        };
        println!(
            "{}\t{}\t{}\t{}\t{}",
            p.key,
            p.version,
            p.execution.as_str(),
            status,
            p.name
        );
    }
    Ok(())
}

fn print_json<T: serde::Serialize>(v: &T) -> io::Result<()> {
    let s = serde_json::to_string_pretty(v).map_err(io::Error::other)?;
    println!("{s}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_and_argument_parsing_work() {
        assert_eq!(run(&[OsString::from("--help")]), ExitCode::SUCCESS);
        assert_eq!(
            run(&[OsString::from("ls"), OsString::from("--help")]),
            ExitCode::SUCCESS
        );
        assert_eq!(run(&[OsString::from("unknown-subcmd")]), ExitCode::from(2));
        assert!(is_git_url("https://github.com/alice/repo.git"));
        assert!(is_git_url("git@github.com:alice/repo.git"));
        assert!(!is_git_url("./examples/plugins/example-ocean-theme"));
    }
}
