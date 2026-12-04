//! 모바일 페어링·조회·회수. 게이트웨이·터널은 krilld가 소유하므로 CLI가 끝나도 유지된다.
use krill_proto::mobile::{self, ConnectMode, MobileReply, MobileRequest};
use std::ffi::OsString;
use std::io;
use std::process::ExitCode;
use std::thread;
use std::time::Duration;

const HELP: &str = "usage: krill mobile pair [--tunnel|--tailscale] [--address <ip:port>] [--json]\n       krill mobile devices [--json]\n       krill mobile revoke <device_id|--all> [--json]\n       krill mobile serve [--tunnel]\n       krill mobile login|logout|status [--json]";
#[derive(Debug, PartialEq, Eq)]
enum Command {
    Pair {
        mode: ConnectMode,
        address: Option<String>,
        json: bool,
    },
    Devices {
        json: bool,
    },
    Revoke {
        id: Option<String>,
        all: bool,
        json: bool,
    },
    Serve {
        tunnel: bool,
    },
    Account {
        action: String,
        json: bool,
    },
    Help,
}
/// `--address` 값 위치를 제외하고 도움말 플래그가 있으면 true.
/// `pair --address --help`의 `--help`는 주소 값으로 보고 도움말로 오인하지 않는다.
/// 베어 `help`는 첫 토큰일 때만 허용한다(`revoke help`처럼 기기 ID 자리의 `help`는 제외).
fn has_help_flag(args: &[OsString]) -> bool {
    let mut it = args.iter().enumerate();
    while let Some((pos, v)) = it.next() {
        let Some(s) = v.to_str() else {
            continue;
        };
        if s == "--address" {
            let _ = it.next();
            continue;
        }
        if matches!(s, "-h" | "--help") || (pos == 0 && s == "help") {
            return true;
        }
    }
    false
}
fn parse(args: &[OsString]) -> Result<Command, &'static str> {
    if has_help_flag(args) {
        return Ok(Command::Help);
    }
    let mut a = args
        .iter()
        .map(|v| v.to_str().ok_or("arguments must be UTF-8"));
    let command = a.next().transpose()?.unwrap_or("--help");
    let mut tunnel = false;
    let mut tailscale = false;
    let mut address = None;
    let mut json = false;
    let mut all = false;
    let mut id = None;
    while let Some(arg) = a.next() {
        match arg? {
            "--json" if !json => json = true,
            "--tunnel" if !tunnel && !tailscale => tunnel = true,
            "--tailscale" if !tailscale && !tunnel => tailscale = true,
            "--address" if address.is_none() => {
                address = Some(
                    a.next()
                        .transpose()?
                        .ok_or("--address requires IPv4:port")?
                        .to_owned(),
                );
            }
            "--all" if !all => all = true,
            arg if !arg.starts_with('-') && id.is_none() => id = Some(arg.to_owned()),
            _ => return Err(HELP),
        }
    }
    match command {
        "login" | "logout" | "status"
            if !tailscale && !tunnel && !all && id.is_none() && address.is_none() =>
        {
            Ok(Command::Account {
                action: command.to_owned(),
                json,
            })
        }
        "--help" | "-h"
            if !tailscale && !tunnel && !json && !all && id.is_none() && address.is_none() =>
        {
            Ok(Command::Help)
        }
        "pair" if !all && id.is_none() => {
            let loopback = address
                .as_deref()
                .and_then(|value| value.parse::<std::net::SocketAddrV4>().ok())
                .is_some_and(|address| address.ip().is_loopback());
            if !tailscale && !tunnel && address.is_some() && !loopback {
                return Err(
                    "LAN pairing has been retired; use --tailscale for a tailnet address or Relay server without --address",
                );
            }
            Ok(Command::Pair {
                mode: if tailscale {
                    ConnectMode::Tailscale
                } else if !tunnel && loopback {
                    ConnectMode::Lan
                } else {
                    ConnectMode::Tunnel
                },
                address,
                json,
            })
        }
        "devices" if !tailscale && !all && !tunnel && id.is_none() && address.is_none() => {
            Ok(Command::Devices { json })
        }
        "revoke" if !tailscale && !tunnel && address.is_none() && (all != id.is_some()) => {
            Ok(Command::Revoke { id, all, json })
        }
        "serve" if !tailscale && !all && !json && id.is_none() && address.is_none() => {
            Ok(Command::Serve { tunnel })
        }
        _ => Err(HELP),
    }
}
pub fn run(args: &[OsString]) -> ExitCode {
    match parse(args) {
        Ok(command) => match execute(command) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("mobile: {e}");
                ExitCode::FAILURE
            }
        },
        Err(message) => {
            eprintln!("{message}");
            ExitCode::from(2)
        }
    }
}
fn call(request: &MobileRequest) -> io::Result<MobileReply> {
    mobile::client::request(
        &krill_proto::daemon::Paths::dev()?,
        request,
        krill_proto::ipc::ClientRole::Cli,
    )
}
fn execute(command: Command) -> io::Result<()> {
    match command {
        Command::Help => println!("{HELP}"),
        Command::Account { action, json } => account(&action, json)?,
        Command::Pair {
            mode,
            address,
            json,
        } => {
            let before = match call(&MobileRequest::ListDevices)? {
                MobileReply::Devices(devices) => devices
                    .into_iter()
                    .map(|d| d.device_id)
                    .collect::<std::collections::BTreeSet<_>>(),
                _ => std::collections::BTreeSet::new(),
            };
            let reply = call(&MobileRequest::MintPairingTicket {
                mode,
                custom_address: address,
                rotate: true,
            })?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string(&reply).map_err(io::Error::other)?
                );
                return Ok(());
            }
            let MobileReply::PairingOffer {
                url, expires_at_ms, ..
            } = reply
            else {
                return Err(io::Error::other("expected pairing offer"));
            };
            let qr = mobile::qr::Qr::encode(&url).map_err(io::Error::other)?;
            println!(
                "{}{url}\nWaiting for pairing (5 minutes)…",
                qr.terminal_ansi()
            );
            loop {
                if mobile::client::now_ms() >= expires_at_ms {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "pairing offer expired",
                    ));
                }
                if let MobileReply::GatewayStatus {
                    devices,
                    active_offer,
                    ..
                } = call(&MobileRequest::Status)?
                {
                    if devices
                        .iter()
                        .any(|d| d.revoked_at_ms.is_none() && !before.contains(&d.device_id))
                    {
                        println!("Pairing completed");
                        break;
                    }
                    if !active_offer {
                        return Err(io::Error::new(
                            io::ErrorKind::Interrupted,
                            "pairing offer cancelled",
                        ));
                    }
                }
                if let MobileReply::PairingOffer { url: current, .. } =
                    call(&MobileRequest::CurrentPairingOffer)?
                    && current != url
                {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "pairing offer replaced",
                    ));
                }
                thread::sleep(Duration::from_millis(500));
            }
        }
        Command::Devices { json } => {
            let MobileReply::Devices(devices) = call(&MobileRequest::ListDevices)? else {
                return Err(io::Error::other("expected device list"));
            };
            if json {
                println!(
                    "{}",
                    serde_json::to_string(&devices).map_err(io::Error::other)?
                );
            } else {
                for device in devices {
                    println!(
                        "{}\t{}\t{}",
                        device.device_id,
                        device.label,
                        if device.revoked_at_ms.is_some() {
                            "revoked"
                        } else {
                            "paired"
                        }
                    );
                }
            }
        }
        Command::Revoke { id, all, json } => {
            let reply = call(&MobileRequest::RevokeDevice { device_id: id, all })?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string(&reply).map_err(io::Error::other)?
                );
            } else if let MobileReply::Revoked { count } = reply {
                println!("Revoked {count} device(s)");
            }
        }
        Command::Serve { tunnel } => {
            if tunnel {
                let reply = call(&MobileRequest::MintPairingTicket {
                    mode: ConnectMode::Tunnel,
                    custom_address: None,
                    rotate: false,
                })?;
                if let MobileReply::PairingOffer { url, .. } = reply {
                    println!("{url}");
                }
                loop {
                    thread::sleep(Duration::from_secs(30));
                    call(&MobileRequest::MintPairingTicket {
                        mode: ConnectMode::Tunnel,
                        custom_address: None,
                        rotate: false,
                    })?;
                }
            } else {
                println!(
                    "{}",
                    serde_json::to_string(&call(&MobileRequest::Status)?)
                        .map_err(io::Error::other)?
                );
            }
        }
    }
    Ok(())
}

fn account_request(action: &str) -> io::Result<serde_json::Value> {
    let MobileReply::Workflow(reply) = call(&MobileRequest::Workflow(
        serde_json::json!({"action":action}).to_string(),
    ))?
    else {
        return Err(io::Error::other("unexpected relay account response"));
    };
    let reply: serde_json::Value = serde_json::from_str(&reply).map_err(io::Error::other)?;
    if reply.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
        return Err(io::Error::other(
            reply
                .get("error")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("relay account request failed")
                .to_owned(),
        ));
    }
    Ok(reply.get("data").cloned().unwrap_or_default())
}
fn validate_approval_url(raw: &str) -> io::Result<&str> {
    let rest = if raw
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
    {
        raw.get(8..)
    } else if raw
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
    {
        raw.get(7..)
    } else {
        None
    };
    let Some(rest) = rest else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid approval URL",
        ));
    };
    if raw.chars().any(|c| {
        c.is_whitespace()
            || c.is_control()
            || krill_proto::screen::is_bidi_control(c)
            || matches!(c, '"' | '\'' | '<' | '>')
    }) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid approval URL",
        ));
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.starts_with(':') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid approval URL",
        ));
    }
    Ok(raw)
}

fn account(action: &str, json: bool) -> io::Result<()> {
    let data = account_request(match action {
        "login" => "relay_auth_start",
        "logout" => "relay_auth_logout",
        _ => "relay_auth_status",
    })?;
    if action == "login" {
        let url = validate_approval_url(
            data.get("verification_uri_complete")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| io::Error::other("missing approval URL"))?,
        )?;
        if json {
            println!("{data}");
        } else {
            println!("Approve this device in your browser:\n{url}");
        }
        let mut browser = krill_proto::os::background_command(if cfg!(target_os = "macos") {
            "open"
        } else if cfg!(windows) {
            "rundll32.exe"
        } else {
            "xdg-open"
        });
        #[cfg(windows)]
        browser.arg("url.dll,FileProtocolHandler");
        browser
            .arg(url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .ok();
        let deadline = std::time::Instant::now() + Duration::from_secs(600);
        let mut consecutive_errors = 0_u32;
        while std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_secs(5));
            let data = match account_request("relay_auth_poll") {
                Ok(data) => {
                    consecutive_errors = 0;
                    data
                }
                Err(error) => {
                    consecutive_errors = consecutive_errors.saturating_add(1);
                    if consecutive_errors >= 6 || std::time::Instant::now() >= deadline {
                        return Err(error);
                    }
                    continue;
                }
            };
            if data.get("signed_in").and_then(serde_json::Value::as_bool) == Some(true) {
                if json {
                    println!("{data}");
                } else {
                    println!(
                        "Signed in: {}",
                        data.get("email")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("")
                    );
                }
                return Ok(());
            }
            if data.get("pending").and_then(serde_json::Value::as_bool) != Some(true) {
                return Err(io::Error::other("sign-in was cancelled"));
            }
        }
        return Err(io::Error::new(io::ErrorKind::TimedOut, "sign-in expired"));
    }
    if json {
        println!("{data}");
    } else if action == "logout" {
        println!("Signed out on this device");
        if data.get("revoked").and_then(serde_json::Value::as_bool) == Some(false) {
            eprintln!("Server session revocation could not be confirmed");
        }
    } else if data.get("signed_in").and_then(serde_json::Value::as_bool) == Some(true) {
        println!(
            "Signed in: {}",
            data.get("email")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
        );
    } else {
        println!("Sign in with Google using `krill mobile login` to use the relay");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn args(a: &[&str]) -> Vec<OsString> {
        a.iter().map(OsString::from).collect()
    }
    #[test]
    fn help_flag_before_literal_returns_help() {
        assert!(has_help_flag(&[OsString::from("--help")]));
        assert!(has_help_flag(&[
            OsString::from("pair"),
            OsString::from("--help")
        ]));
        assert!(has_help_flag(&[
            OsString::from("devices"),
            OsString::from("-h")
        ]));
        // `--address --help`: --help는 주소 값이므로 도움말이 아니다.
        assert!(!has_help_flag(&[
            OsString::from("pair"),
            OsString::from("--address"),
            OsString::from("--help")
        ]));
        assert!(matches!(parse(&[OsString::from("-h")]), Ok(Command::Help)));
        assert!(matches!(
            parse(&[OsString::from("--help")]),
            Ok(Command::Help)
        ));
        // Help flags after subcommand options must still display help and exit 0.
        for sub_args in [
            vec!["pair", "--tunnel", "--help"],
            vec!["devices", "--json", "-h"],
            vec!["revoke", "phone-1", "--help"],
            vec!["serve", "--tunnel", "-h"],
            vec!["login", "--json", "--help"],
            vec!["pair", "--address", "--help", "--help"],
        ] {
            assert_eq!(run(&args(&sub_args)), ExitCode::SUCCESS, "{sub_args:?}");
        }
        assert!(!has_help_flag(&args(&["revoke", "help"])));
    }

    #[test]
    fn command_validation() {
        for action in ["login", "logout", "status"] {
            assert_eq!(
                parse(&args(&[action, "--json"])).unwrap(),
                Command::Account {
                    action: action.to_owned(),
                    json: true
                }
            );
            assert!(parse(&args(&[action, "--tunnel"])).is_err());
        }
        assert_eq!(
            parse(&args(&["devices", "--json"])).unwrap(),
            Command::Devices { json: true }
        );
        assert!(matches!(
            parse(&args(&["pair", "--tunnel", "--address", "127.0.0.1:1234"])),
            Ok(Command::Pair {
                mode: ConnectMode::Tunnel,
                ..
            })
        ));
        assert!(matches!(
            parse(&args(&["pair"])),
            Ok(Command::Pair {
                mode: ConnectMode::Tunnel,
                ..
            })
        ));
        assert!(matches!(
            parse(&args(&["pair", "--tailscale"])),
            Ok(Command::Pair {
                mode: ConnectMode::Tailscale,
                ..
            })
        ));
        assert!(matches!(
            parse(&args(&["pair", "--address", "127.0.0.1:0", "--json"])),
            Ok(Command::Pair {
                mode: ConnectMode::Lan,
                ..
            })
        ));
        for a in [
            vec!["pair", "--address", "192.168.1.2:0"],
            vec!["pair", "--tunnel", "--tailscale"],
            vec!["revoke"],
            vec!["revoke", "phone", "--all"],
            vec!["pair", "--address"],
            vec!["devices", "--tunnel"],
            vec!["serve", "--json"],
        ] {
            assert!(parse(&args(&a)).is_err());
        }
    }

    #[test]
    fn validate_approval_url_accepts_clean_http_and_rejects_unsanitized_urls() {
        for good in [
            "https://relay.krill.sh/auth/device?user_code=ABCD-1234",
            "http://127.0.0.1:8787/auth/device?code=abc_123&next=%2Fok",
            "HTTPS://relay.krill.sh/auth/device?code=1",
        ] {
            assert_eq!(validate_approval_url(good).unwrap(), good);
        }
        for bad in [
            "",
            "https://relay.krill.sh/auth/device?code=1\r\nfoo",
            "https://relay.krill.sh/auth/device?code=\x1b[31mred",
            "https://relay.krill.sh/auth/device?code=1 two",
            " https://relay.krill.sh/auth/device?code=1",
            "https://relay.krill.sh/auth/device?code=\"quoted\"",
            "https://relay.krill.sh/auth/device?code='quoted'",
            "https://relay.krill.sh/auth/device?code=\u{202e}spoof",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "https://",
            "https:///path",
            "https://:8080/auth/device?code=1",
        ] {
            let err = validate_approval_url(bad).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData, "url={bad:?}");
        }
    }
}
