//! `krill agent` CLI — profile inspection, live/offline state explanation, and MK-091 signed rules.

use std::ffi::OsString;
use std::io::{self, Read as _, Write as _};
use std::path::Path;
use std::process::{ExitCode, Stdio};
use std::time::Duration;

use krill_proto::SessionId;
use krill_proto::agent::rules::{
    DEFAULT_RULES_URL, MAX_SIGNED_BYTES, PUBLIC_KEY_FILE_NAME, RULES_FILE_NAME, ScreenRules,
    decode_public_key, load_signed,
};
use krill_proto::agent::{self, Agents, Permission};
use krill_proto::control::{
    AgentExplainReport, AgentRulesReply, AgentRulesRequest, AgentRulesStatus, AgentState,
    Confidence, FEAT_AGENTS, FEAT_CONTROL, Reply, Request, RulesSourceKind, Source,
};
use krill_proto::daemon;
use krill_proto::ipc::{self, ClientRole};
use krill_proto::screen::Msg as _;

use crate::remote::Target;

const IO_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_OFFLINE_EXPLAIN_BYTES: u64 = 512 * 1024;

const USAGE: &str = "\
usage: krill [--host <user@host>] agent <subcommand> [options]
  list
  explain <session-id> [--json]
  explain --file <path|-> [--title <title>] [--agent <id>] [--json]
  rules status [--json]
  rules reload [--json]
  rules update [--file <path> | --url <https-url>] [--json]";

pub fn run(args: &[OsString]) -> ExitCode {
    let (target, rest) = match parse_target(args) {
        Ok(v) => v,
        Err(msg) => {
            eprintln!("agent: {msg}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let Some(sub) = rest.first().and_then(|s| s.to_str()) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    match sub {
        "-h" | "--help" | "help" => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        "list" => {
            if rest.len() > 1 {
                if matches!(
                    rest.get(1).and_then(|s| s.to_str()),
                    Some("-h" | "--help" | "help")
                ) {
                    println!("usage: krill agent list");
                    return ExitCode::SUCCESS;
                }
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
            agent_list()
        }
        "explain" => run_explain(&target, &rest[1..]),
        "rules" => run_rules(&target, &rest[1..]),
        other => {
            eprintln!("unknown agent subcommand '{other}'\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn parse_target(args: &[OsString]) -> Result<(Target, &[OsString]), String> {
    if args.first().and_then(|s| s.to_str()) == Some("--host") {
        let host = args
            .get(1)
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "--host requires a host name".to_owned())?;
        let target = Target::establish(Some(host.to_owned())).map_err(|e| e.to_string())?;
        Ok((target, &args[2..]))
    } else {
        let target = Target::establish(None).map_err(|e| e.to_string())?;
        Ok((target, args))
    }
}

fn send_request(target: &Target, req: &Request) -> Result<Reply, String> {
    let mut conn = target
        .connect(&daemon::client_hello(ClientRole::Cli, "krill"))
        .map_err(|e| e.to_string())?;
    let required = FEAT_CONTROL | FEAT_AGENTS;
    if conn.negotiated.features & required != required {
        return Err("krilld does not support this command; update the daemon".to_owned());
    }
    conn.stream
        .set_read_timeout(Some(IO_TIMEOUT))
        .map_err(|e| e.to_string())?;
    conn.stream
        .set_write_timeout(Some(IO_TIMEOUT))
        .map_err(|e| e.to_string())?;
    let frame = req.encode().map_err(|e| e.to_string())?;
    conn.stream.write_all(&frame).map_err(|e| e.to_string())?;
    let (kind, body) = ipc::read_frame(&mut conn.stream)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "krilld disconnected".to_owned())?;
    let reply = Reply::decode(kind, &body).map_err(|e| e.to_string())?;
    match reply {
        Reply::Failed(err) => Err(format!("krilld failed: {err:?}")),
        other => Ok(other),
    }
}

fn run_explain(target: &Target, args: &[OsString]) -> ExitCode {
    let mut json = false;
    let mut file: Option<OsString> = None;
    let mut title = String::new();
    let mut agent_hint: Option<String> = None;
    let mut session: Option<SessionId> = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.to_str() {
            Some("-h" | "--help" | "help") => {
                println!(
                    "usage: krill [--host <user@host>] agent explain <session-id> [--json]\n       krill agent explain --file <path|-> [--title <title>] [--agent <id>] [--json]"
                );
                return ExitCode::SUCCESS;
            }
            Some("--json") => json = true,
            Some("--file") => {
                let Some(path) = it.next() else {
                    eprintln!("agent explain: --file requires a path or '-'");
                    return ExitCode::from(2);
                };
                file = Some(path.clone());
            }
            Some("--title") => {
                let Some(val) = it.next().and_then(|s| s.to_str()) else {
                    eprintln!("agent explain: --title requires UTF-8 text");
                    return ExitCode::from(2);
                };
                val.clone_into(&mut title);
            }
            Some("--agent") => {
                let Some(val) = it.next().and_then(|s| s.to_str()) else {
                    eprintln!("agent explain: --agent requires an agent id");
                    return ExitCode::from(2);
                };
                agent_hint = Some(val.to_owned());
            }
            Some(raw) if !raw.starts_with('-') && session.is_none() => {
                let digits = raw.strip_prefix('s').unwrap_or(raw);
                let Ok(id) = digits.parse::<u64>() else {
                    eprintln!("agent explain: invalid session id '{raw}'");
                    return ExitCode::from(2);
                };
                session = Some(SessionId(id));
            }
            _ => {
                eprintln!("agent explain: unexpected argument\n{USAGE}");
                return ExitCode::from(2);
            }
        }
    }

    if let Some(path) = file {
        if session.is_some() {
            eprintln!("agent explain: specify either <session-id> or --file, not both");
            return ExitCode::from(2);
        }
        return run_explain_offline(&path, &title, agent_hint.as_deref(), json);
    }

    let Some(session_id) = session else {
        eprintln!("agent explain: missing <session-id> or --file <path|->\n{USAGE}");
        return ExitCode::from(2);
    };
    match send_request(
        target,
        &Request::AgentExplain {
            session: session_id,
        },
    ) {
        Ok(Reply::AgentExplain(report)) => {
            if json {
                let out = serde_json::json!({
                    "mode": "live",
                    "session": report.session.0,
                    "state": state_label(report.state),
                    "source": report.source.map(source_label),
                    "confidence": confidence_label(report.confidence),
                    "agent": report.agent,
                    "since_unix_ns": report.since_unix_ns,
                    "turn_error": report.turn_error,
                    "title": report.title,
                    "foreground": report.foreground,
                    "last_hook_event": report.last_hook_event,
                    "last_hook_unix_ns": report.last_hook_unix_ns,
                    "osc_status": report.osc_status,
                    "osc_status_detail": report.osc_status_detail,
                    "osc_resume_argv": report.osc_resume_argv,
                    "rules": rules_status_json(&report.rules),
                    "screen": report.screen,
                    "notes": report.notes,
                });
                match serde_json::to_string_pretty(&out) {
                    Ok(text) => println!("{text}"),
                    Err(e) => {
                        eprintln!("agent explain: {e}");
                        return ExitCode::FAILURE;
                    }
                }
            } else {
                print_explain_human(&report);
            }
            ExitCode::SUCCESS
        }
        Ok(_) => {
            eprintln!("agent explain: unexpected daemon reply");
            ExitCode::FAILURE
        }
        Err(err) => {
            eprintln!("agent explain: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run_explain_offline(
    path: &OsString,
    title: &str,
    agent_hint: Option<&str>,
    json: bool,
) -> ExitCode {
    let raw = match read_offline_input(path) {
        Ok(text) => text,
        Err(err) => {
            eprintln!("agent explain: {err}");
            return ExitCode::FAILURE;
        }
    };
    let (rules, rules_status) = load_local_screen_rules();
    let screen_explain = rules.explain(title, &raw);
    let inferred_state = screen_explain
        .menu_hit
        .as_deref()
        .or(if screen_explain.has_pending_question {
            Some("waiting")
        } else {
            None
        })
        .or(screen_explain.title_state.as_deref())
        .or(if screen_explain.is_prompt {
            Some("done")
        } else {
            None
        })
        .unwrap_or("unknown");

    if json {
        let out = serde_json::json!({
            "mode": "offline",
            "agent": agent_hint,
            "title": if title.is_empty() { None } else { Some(title) },
            "inferred_state": inferred_state,
            "rules": rules_status_json(&rules_status),
            "screen": screen_explain,
        });
        match serde_json::to_string_pretty(&out) {
            Ok(text) => println!("{text}"),
            Err(e) => {
                eprintln!("agent explain: {e}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        println!("mode            offline");
        if let Some(a) = agent_hint {
            println!("agent           {a}");
        }
        println!("inferred_state  {inferred_state}");
        println!(
            "rules           {} (serial {})",
            rules_status.source.as_str(),
            rules_status.serial
        );
        if !title.is_empty() {
            println!("title           {title}");
        }
        print_screen_explain_human(&screen_explain);
    }
    ExitCode::SUCCESS
}

fn read_offline_input(path: &OsString) -> io::Result<String> {
    let mut buf = Vec::new();
    if path.to_str() == Some("-") {
        io::stdin()
            .take(MAX_OFFLINE_EXPLAIN_BYTES.saturating_add(1))
            .read_to_end(&mut buf)?;
    } else {
        let file = std::fs::File::open(Path::new(path))?;
        file.take(MAX_OFFLINE_EXPLAIN_BYTES.saturating_add(1))
            .read_to_end(&mut buf)?;
    }
    if buf.len() as u64 > MAX_OFFLINE_EXPLAIN_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "input exceeds 512 KiB limit",
        ));
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn load_local_screen_rules() -> (ScreenRules, AgentRulesStatus) {
    let Some(dir) = daemon::state_dir() else {
        return (
            ScreenRules::default(),
            AgentRulesStatus {
                source: RulesSourceKind::Builtin,
                serial: 0,
                published_at: None,
                has_public_key: false,
                signed_profiles: 0,
                last_error: None,
            },
        );
    };
    let key_text = std::fs::read_to_string(dir.join(PUBLIC_KEY_FILE_NAME)).ok();
    let public = key_text.as_deref().and_then(decode_public_key);
    let has_public_key = public.is_some();
    if let Some(pub_key) = public
        && let Ok(bytes) = std::fs::read(dir.join(RULES_FILE_NAME))
    {
        match load_signed(&pub_key, &bytes) {
            Ok(parsed) => {
                let status = AgentRulesStatus {
                    source: RulesSourceKind::Signed,
                    serial: parsed.serial,
                    published_at: parsed.published_at,
                    has_public_key: true,
                    signed_profiles: u32::try_from(parsed.profiles.len()).unwrap_or(u32::MAX),
                    last_error: None,
                };
                return (parsed.screen, status);
            }
            Err(err) => {
                return (
                    ScreenRules::default(),
                    AgentRulesStatus {
                        source: RulesSourceKind::Builtin,
                        serial: 0,
                        published_at: None,
                        has_public_key: true,
                        signed_profiles: 0,
                        last_error: Some(err.to_string()),
                    },
                );
            }
        }
    }
    (
        ScreenRules::default(),
        AgentRulesStatus {
            source: RulesSourceKind::Builtin,
            serial: 0,
            published_at: None,
            has_public_key,
            signed_profiles: 0,
            last_error: None,
        },
    )
}

fn run_rules(target: &Target, args: &[OsString]) -> ExitCode {
    let Some(sub) = args.first().and_then(|s| s.to_str()) else {
        eprintln!("usage: krill [--host <user@host>] agent rules <status|reload|update> [options]");
        return ExitCode::from(2);
    };
    match sub {
        "-h" | "--help" | "help" => {
            println!(
                "usage: krill [--host <user@host>] agent rules status [--json]\n       krill [--host <user@host>] agent rules reload [--json]\n       krill [--host <user@host>] agent rules update [--file <path> | --url <https-url>] [--json]"
            );
            ExitCode::SUCCESS
        }
        "status" => {
            let mut json = false;
            for arg in &args[1..] {
                if arg.to_str() == Some("--json") {
                    json = true;
                } else {
                    eprintln!("usage: krill agent rules status [--json]");
                    return ExitCode::from(2);
                }
            }
            send_rules_action(target, AgentRulesRequest::Status, json)
        }
        "reload" => {
            let mut json = false;
            for arg in &args[1..] {
                if arg.to_str() == Some("--json") {
                    json = true;
                } else {
                    eprintln!("usage: krill agent rules reload [--json]");
                    return ExitCode::from(2);
                }
            }
            send_rules_action(target, AgentRulesRequest::Reload, json)
        }
        "update" => run_rules_update(target, &args[1..]),
        other => {
            eprintln!(
                "unknown agent rules subcommand '{other}'\nusage: krill agent rules <status|reload|update>"
            );
            ExitCode::from(2)
        }
    }
}

fn run_rules_update(target: &Target, args: &[OsString]) -> ExitCode {
    let mut json = false;
    let mut file: Option<OsString> = None;
    let mut url: Option<String> = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.to_str() {
            Some("-h" | "--help" | "help") => {
                println!(
                    "usage: krill [--host <user@host>] agent rules update [--file <path> | --url <https-url>] [--json]"
                );
                return ExitCode::SUCCESS;
            }
            Some("--json") => json = true,
            Some("--file") => {
                let Some(path) = it.next() else {
                    eprintln!("agent rules update: --file requires a path");
                    return ExitCode::from(2);
                };
                file = Some(path.clone());
            }
            Some("--url") => {
                let Some(val) = it.next().and_then(|s| s.to_str()) else {
                    eprintln!("agent rules update: --url requires an HTTPS URL");
                    return ExitCode::from(2);
                };
                url = Some(val.to_owned());
            }
            _ => {
                eprintln!(
                    "usage: krill agent rules update [--file <path> | --url <https-url>] [--json]"
                );
                return ExitCode::from(2);
            }
        }
    }
    if file.is_some() && url.is_some() {
        eprintln!("agent rules update: specify either --file or --url, not both");
        return ExitCode::from(2);
    }
    let bytes = if let Some(path) = file {
        match read_signed_file(Path::new(&path)) {
            Ok(b) => b,
            Err(err) => {
                eprintln!("agent rules update: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        let target_url = url.as_deref().unwrap_or(DEFAULT_RULES_URL);
        match fetch_signed_url(target_url) {
            Ok(b) => b,
            Err(err) => {
                eprintln!("agent rules update: {err}");
                return ExitCode::FAILURE;
            }
        }
    };
    send_rules_action(target, AgentRulesRequest::Install { bytes }, json)
}

fn read_signed_file(path: &Path) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    std::fs::File::open(path)?
        .take(
            u64::try_from(MAX_SIGNED_BYTES)
                .unwrap_or(u64::MAX)
                .saturating_add(1),
        )
        .read_to_end(&mut buf)?;
    if buf.len() > MAX_SIGNED_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "signed rules file exceeds 64 KiB limit",
        ));
    }
    Ok(buf)
}

fn valid_rules_port(port: &str) -> bool {
    !port.is_empty()
        && port.bytes().all(|b| b.is_ascii_digit())
        && matches!(port.parse::<u16>(), Ok(1..=u16::MAX))
}

fn split_authority_host_port(authority: &str) -> Option<(&str, Option<&str>)> {
    if authority.is_empty()
        || authority.contains('@')
        || authority.contains('\\')
        || authority.chars().any(char::is_whitespace)
    {
        return None;
    }
    if let Some(inside_and_rest) = authority.strip_prefix('[') {
        let (inside, rest) = inside_and_rest.split_once(']')?;
        if inside.is_empty() || inside.contains(['[', ']']) {
            return None;
        }
        let host = authority.get(..inside.len().saturating_add(2))?;
        let port = if rest.is_empty() {
            None
        } else {
            let p = rest.strip_prefix(':')?;
            if !valid_rules_port(p) {
                return None;
            }
            Some(p)
        };
        Some((host, port))
    } else {
        if authority.contains(['[', ']']) {
            return None;
        }
        match authority.split_once(':') {
            Some((host, port)) => {
                if host.is_empty() || port.contains(':') || !valid_rules_port(port) {
                    return None;
                }
                Some((host, Some(port)))
            }
            None => Some((authority, None)),
        }
    }
}

fn allowed_rules_url(url: &str) -> bool {
    if url.is_empty()
        || url.trim() != url
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return false;
    }
    if let Some(rest) = url.strip_prefix("https://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        return split_authority_host_port(authority).is_some();
    }
    if let Some(rest) = url.strip_prefix("http://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        let Some((host, _port)) = split_authority_host_port(authority) else {
            return false;
        };
        return matches!(host, "127.0.0.1" | "localhost" | "[::1]");
    }
    false
}

#[cfg(any(windows, test))]
fn is_windows_or_native_abs(path: &Path) -> bool {
    path.is_absolute()
        || path.to_str().is_some_and(|s| {
            let b = s.as_bytes();
            b.first().is_some_and(u8::is_ascii_alphabetic)
                && b.get(1) == Some(&b':')
                && matches!(b.get(2), Some(b'\\' | b'/'))
        })
}

#[cfg(any(windows, test))]
fn resolve_windows_system_curl(
    system_root: Option<&std::ffi::OsStr>,
    is_file: impl Fn(&Path) -> bool,
) -> std::path::PathBuf {
    if let Some(root) =
        system_root.filter(|v| !v.is_empty() && is_windows_or_native_abs(Path::new(v)))
    {
        let candidate = std::path::PathBuf::from(root)
            .join("System32")
            .join("curl.exe");
        if is_file(&candidate) {
            return candidate;
        }
    }
    std::path::PathBuf::from(r"C:\Windows\System32\curl.exe")
}

#[cfg(windows)]
fn rules_curl_program() -> OsString {
    resolve_windows_system_curl(std::env::var_os("SystemRoot").as_deref(), Path::is_file)
        .into_os_string()
}

#[cfg(not(windows))]
fn rules_curl_program() -> OsString {
    std::env::var_os("KRILL_CURL_BIN")
        .filter(|p| !p.is_empty() && Path::new(p).is_absolute())
        .unwrap_or_else(|| {
            if Path::new("/usr/bin/curl").exists() {
                "/usr/bin/curl".into()
            } else {
                "curl".into()
            }
        })
}

fn rules_curl_args<'a>(url: &'a str, max_filesize: &'a str) -> [&'a str; 15] {
    let proto_redir = if url.starts_with("https://") {
        "=https"
    } else {
        "=https,http"
    };
    [
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--globoff",
        "--proto",
        "=https,http",
        "--proto-redir",
        proto_redir,
        "--max-time",
        "15",
        "--max-filesize",
        max_filesize,
        "--",
        url,
    ]
}

fn fetch_signed_url(url: &str) -> io::Result<Vec<u8>> {
    if !allowed_rules_url(url) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "rules URL must use https:// (or loopback http://127.0.0.1 for local tests)",
        ));
    }
    let curl = rules_curl_program();
    let max_bytes = MAX_SIGNED_BYTES.to_string();
    let mut cmd = krill_proto::os::background_command(&curl);
    cmd.args(rules_curl_args(url, &max_bytes))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = cmd.output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(io::Error::other(if stderr.is_empty() {
            format!("curl failed with {}", output.status)
        } else {
            stderr
        }));
    }
    if output.stdout.len() > MAX_SIGNED_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "downloaded signed rules exceed 64 KiB limit",
        ));
    }
    Ok(output.stdout)
}

fn send_rules_action(target: &Target, action: AgentRulesRequest, json: bool) -> ExitCode {
    match send_request(target, &Request::AgentRules(action)) {
        Ok(Reply::AgentRules(reply)) => {
            print_rules_reply(&reply, json);
            ExitCode::SUCCESS
        }
        Ok(_) => {
            eprintln!("agent rules: unexpected daemon reply");
            ExitCode::FAILURE
        }
        Err(err) => {
            eprintln!("agent rules: {err}");
            ExitCode::FAILURE
        }
    }
}

fn rules_status_json(s: &AgentRulesStatus) -> serde_json::Value {
    serde_json::json!({
        "source": s.source.as_str(),
        "serial": s.serial,
        "published_at": s.published_at,
        "has_public_key": s.has_public_key,
        "signed_profiles": s.signed_profiles,
        "last_error": s.last_error,
    })
}

fn print_rules_reply(reply: &AgentRulesReply, json: bool) {
    if json {
        let out = serde_json::json!({
            "updated": reply.updated,
            "status": rules_status_json(&reply.status),
        });
        if let Ok(text) = serde_json::to_string_pretty(&out) {
            println!("{text}");
        }
        return;
    }
    println!("source          {}", reply.status.source.as_str());
    println!("serial          {}", reply.status.serial);
    if let Some(at) = &reply.status.published_at {
        println!("published_at    {at}");
    }
    println!(
        "public_key      {}",
        if reply.status.has_public_key {
            "configured"
        } else {
            "missing"
        }
    );
    println!("signed_profiles {}", reply.status.signed_profiles);
    if reply.updated {
        println!("updated         true");
    }
    if let Some(err) = &reply.status.last_error {
        println!("last_error      {err}");
    }
}

fn print_explain_human(r: &AgentExplainReport) {
    println!("session         {}", r.session.0);
    println!("state           {}", state_label(r.state));
    println!("source          {}", r.source.map_or("none", source_label));
    println!("confidence      {}", confidence_label(r.confidence));
    if !r.agent.is_empty() {
        println!("agent           {}", r.agent);
    }
    if let Some(fg) = &r.foreground {
        println!("foreground      {fg}");
    }
    if let Some(title) = &r.title {
        println!("title           {title}");
    }
    if let Some(hook) = &r.last_hook_event {
        println!("last_hook       {hook} (ns={})", r.last_hook_unix_ns);
    }
    if let Some(osc) = &r.osc_status {
        match &r.osc_status_detail {
            Some(detail) => println!("osc_7501        {osc} ({detail})"),
            None => println!("osc_7501        {osc}"),
        }
    }
    if !r.osc_resume_argv.is_empty() {
        println!("osc_7577        {}", r.osc_resume_argv.join(" "));
    }
    if let Some(err) = &r.turn_error {
        println!("turn_error      {err}");
    }
    println!(
        "rules           {} (serial {})",
        r.rules.source.as_str(),
        r.rules.serial
    );
    print_screen_explain_human(&r.screen);
    for note in &r.notes {
        println!("note            {note}");
    }
}

fn print_screen_explain_human(s: &krill_proto::control::ScreenExplain) {
    if let Some(hit) = &s.menu_hit {
        println!("menu_hit        {hit}");
    }
    if !s.matched_select_prefixes.is_empty() {
        println!("select_prefixes {}", s.matched_select_prefixes.join(", "));
    }
    if !s.matched_blocked_phrases.is_empty() {
        println!("blocked_phrases {}", s.matched_blocked_phrases.join(", "));
    }
    if !s.matched_waiting_phrases.is_empty() {
        println!("waiting_phrases {}", s.matched_waiting_phrases.join(", "));
    }
    if s.matched_waiting_combo {
        println!("waiting_combo   matched");
    }
    if s.has_pending_question {
        println!("pending_q       true");
    }
    if s.is_prompt {
        println!("prompt_line     true");
    }
    if let Some(ts) = &s.title_state {
        match &s.title_glyph {
            Some(g) => println!("title_rule      {ts} (glyph {g})"),
            None => println!("title_rule      {ts}"),
        }
    }
}

const fn state_label(state: AgentState) -> &'static str {
    match state {
        AgentState::Unknown => "unknown",
        AgentState::Working => "working",
        AgentState::Waiting => "waiting",
        AgentState::Blocked => "blocked",
        AgentState::Done => "done",
        AgentState::Exited => "exited",
    }
}

const fn source_label(source: Source) -> &'static str {
    match source {
        Source::Hook => "hook",
        Source::Process => "process",
        Source::Title => "title",
        Source::Screen => "screen",
    }
}

const fn confidence_label(conf: Confidence) -> &'static str {
    match conf {
        Confidence::Low => "low",
        Confidence::Medium => "medium",
        Confidence::High => "high",
    }
}

/// 프로필마다 PATH 감지·버전을 보이고, 없으면 설치 명령을 안내한다. 미설치는 실패가 아니다.
pub fn agent_list() -> ExitCode {
    let file = daemon::state_dir().map(|d| d.join(agent::FILE_NAME));
    let user = match file.as_deref().map(std::fs::read_to_string) {
        Some(Ok(text)) => Some(text),
        Some(Err(e)) if e.kind() != std::io::ErrorKind::NotFound => {
            println!("profiles   FAIL: {e}");
            return ExitCode::FAILURE;
        }
        _ => None,
    };
    let agents = match Agents::load(user.as_deref()) {
        Ok(a) => a,
        Err(e) => {
            println!("profiles   FAIL: {e}");
            return ExitCode::FAILURE;
        }
    };
    if let Some(f) = &file {
        let state = if user.is_some() {
            ""
        } else {
            " (none, built-in only)"
        };
        println!("profiles   {}{state}", f.display());
    }
    let yolo = agents.permission == Permission::Yolo;
    println!(
        "permission {}",
        if yolo {
            "[YOLO] permission checks bypassed where supported"
        } else {
            "manual (agent default)"
        }
    );
    let path = std::env::var_os("PATH").unwrap_or_default();
    #[cfg(windows)]
    let path = krill_proto::os::augment_windows_path(Some(&path)).unwrap_or(path);
    let all_profiles = agents.all_profiles_with_presets();
    let mut rows: Vec<_> = all_profiles.iter().collect();
    rows.sort_by(|(a, _), (b, _)| {
        agent::profile_rank(a)
            .cmp(&agent::profile_rank(b))
            .then_with(|| a.cmp(b))
    });
    for (id, p) in rows {
        let exe = p.program().and_then(|prog| agent::which(prog, &path));
        let status = match &exe {
            Some(exe) => format!(
                "{}  {}",
                agent::version(exe).as_deref().unwrap_or("version unknown"),
                exe.display()
            ),
            None => {
                if !p.install_command().trim().is_empty() {
                    format!("not installed. install: {}", p.install_command())
                } else if let Some(url) = agent::agent_homepage(id) {
                    format!("not installed. docs: {url}")
                } else {
                    "not installed".to_owned()
                }
            }
        };
        let badge = match (yolo, p.yolo_args.is_empty()) {
            (false, _) => "",
            (true, false) => " [YOLO]",
            (true, true) => " (no YOLO flag)",
        };
        println!("{id:<10} {:<12} {status}{badge}", p.name);
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::path::PathBuf;

    #[test]
    fn allowed_rules_url_enforces_strict_authority_and_loopback_hosts() {
        // Valid HTTPS and loopback HTTP URLs.
        assert!(allowed_rules_url(
            "https://github.com/craftowen/krill/releases/latest/download/agent-rules.signed"
        ));
        assert!(allowed_rules_url(
            "https://rules.krill.page:8443/v1/agent-rules.signed?channel=stable"
        ));
        assert!(allowed_rules_url(
            "http://127.0.0.1:8080/agent-rules.signed"
        ));
        assert!(allowed_rules_url("http://127.0.0.1/agent-rules.signed"));
        assert!(allowed_rules_url("http://localhost:9000/rules"));
        assert!(allowed_rules_url("http://localhost/rules"));
        assert!(allowed_rules_url("http://[::1]:8080/rules"));
        assert!(allowed_rules_url("http://[::1]/rules"));

        // Reject userinfo (`@`) SSRF/host-spoofing bypasses, non-loopback HTTP, bad ports,
        // leading/trailing/embedded whitespace, control chars, and non-HTTP(S) schemes.
        for bad in [
            "",
            "http://127.0.0.1:80@attacker.tld/agent-rules.signed",
            "http://localhost@attacker.tld/agent-rules.signed",
            "http://[::1]:80@attacker.tld/agent-rules.signed",
            "https://user@github.com/agent-rules.signed",
            "https://user:pass@github.com/agent-rules.signed",
            "https:///agent-rules.signed",
            "https://:443/agent-rules.signed",
            "http://127.0.0.1.attacker.tld/rules",
            "http://localhost.attacker.tld/rules",
            "http://127.0.0.2:8080/rules",
            "http://0.0.0.0:8080/rules",
            "http://127.0.0.1:0/rules",
            "http://127.0.0.1:65536/rules",
            "http://127.0.0.1:abc/rules",
            "http://127.0.0.1:/rules",
            "http://[::1]:0/rules",
            "http://127.0.0.1\\@attacker.tld/rules",
            " https://github.com/rules",
            "https://github.com/rules ",
            "https://github.com/rules\n",
            "https://github.com/bad path/rules",
            "file:///etc/passwd",
            "smb://127.0.0.1/share/rules",
        ] {
            assert!(
                !allowed_rules_url(bad),
                "expected rejected rules URL: {bad:?}"
            );
        }
    }

    #[test]
    fn rules_curl_args_and_windows_system32_resolution_prevent_downgrade_and_cwd_hijack() {
        let https_args = rules_curl_args("https://krill.page/agent-rules.signed", "65536");
        assert!(https_args.contains(&"--globoff"));
        let proto_pos = https_args.iter().position(|&a| a == "--proto").unwrap();
        assert_eq!(https_args[proto_pos + 1], "=https,http");
        let redir_pos = https_args
            .iter()
            .position(|&a| a == "--proto-redir")
            .unwrap();
        assert_eq!(https_args[redir_pos + 1], "=https");

        let http_args = rules_curl_args("http://[::1]:8080/agent-rules.signed", "65536");
        let http_redir_pos = http_args
            .iter()
            .position(|&a| a == "--proto-redir")
            .unwrap();
        assert_eq!(http_args[http_redir_pos + 1], "=https,http");

        let custom_root = resolve_windows_system_curl(Some(OsStr::new(r"D:\Windows")), |p| {
            p == Path::new(r"D:\Windows").join("System32").join("curl.exe")
        });
        assert_eq!(
            custom_root,
            Path::new(r"D:\Windows").join("System32").join("curl.exe")
        );
        let fallback_root = resolve_windows_system_curl(None, |_| false);
        assert_eq!(
            fallback_root,
            PathBuf::from(r"C:\Windows\System32\curl.exe")
        );
    }
}
