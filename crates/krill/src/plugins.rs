//! Plugin registry CLI (`krill plugins`): list, enable and disable discovered plugins.
//!
//! 상태·발견 로직은 `krill_proto::plugins`에 있고, 이 모듈은 인자 파싱·출력만 담당한다.
//! 비테스트 코드에서 `unwrap`/`expect`/`panic`을 쓰지 않는다.

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::process::ExitCode;

use krill_proto::daemon;
use krill_proto::plugins::{
    default_plugins_state_path, disable_plugin, discover_plugins, enable_plugin,
    load_plugins_state, save_plugins_state,
};

const PLUGINS_USAGE: &str =
    "usage: krill plugins list [--json] | krill plugins enable <id> | krill plugins disable <id>";

pub fn run_plugins(raw: &[OsString]) -> ExitCode {
    let Ok(args) = raw
        .iter()
        .cloned()
        .map(OsString::into_string)
        .collect::<Result<Vec<_>, _>>()
    else {
        eprintln!("plugins: arguments must be UTF-8");
        return ExitCode::from(2);
    };
    // `krill plugins --help`와 `krill plugins list --help` 모두 도움말이다.
    let second_is_help = matches!(args.as_slice(), [sub, flag]
        if matches!(flag.as_str(), "-h" | "--help") && sub != "--text");
    let help_here = matches!(
        args.first().map(String::as_str),
        Some("-h" | "--help" | "help")
    ) || second_is_help;
    if help_here {
        println!("{PLUGINS_USAGE}");
        return ExitCode::SUCCESS;
    }
    match dispatch_plugins(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e)
            if e.get_ref()
                .is_some_and(<dyn std::error::Error + Send + Sync>::is::<UsageError>) =>
        {
            eprintln!("plugins: {e}");
            ExitCode::from(2)
        }
        Err(e) => {
            eprintln!("plugins: {e}");
            ExitCode::FAILURE
        }
    }
}

/// 사용법 오류(종료 2)와 실행 중 오류(종료 1)를 구분한다.
#[derive(Debug)]
struct UsageError(String);

impl std::fmt::Display for UsageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UsageError {}

fn bad_arg(msg: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, UsageError(msg.to_string()))
}

fn state_dir() -> io::Result<PathBuf> {
    daemon::state_dir().ok_or_else(|| io::Error::other("HOME is not set"))
}

fn dispatch_plugins(args: &[String]) -> io::Result<()> {
    let Some((sub, rest)) = args.split_first() else {
        return Err(bad_arg(PLUGINS_USAGE));
    };
    match sub.as_str() {
        "list" | "ls" => cmd_list(rest),
        "enable" => cmd_enable(rest),
        "disable" => cmd_disable(rest),
        _ => Err(bad_arg(format!("unknown plugins subcommand: {sub}"))),
    }
}

fn cmd_list(args: &[String]) -> io::Result<()> {
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            _ => return Err(bad_arg(format!("unexpected argument {arg}"))),
        }
    }

    let state_dir = state_dir()?;
    // `discover_plugins`는 상태 파일을 내부에서 읽어 enabled 여부를 채운다.
    let discovered = discover_plugins(&state_dir);

    if json {
        let items: Vec<_> = discovered
            .iter()
            .map(|p| {
                let (name, version, author, tier, permissions) = match p.manifest.as_ref() {
                    Some(m) => (
                        m.name.as_str(),
                        m.version.as_str(),
                        m.author.as_str(),
                        m.tier.as_str(),
                        m.permissions
                            .iter()
                            .map(|perm| perm.as_str())
                            .collect::<Vec<_>>(),
                    ),
                    None => ("", "", "", "", Vec::new()),
                };
                serde_json::json!({
                    "id": p.id,
                    "name": name,
                    "version": version,
                    "author": author,
                    "tier": tier,
                    "permissions": permissions,
                    "enabled": p.enabled,
                    "error": p.error.as_deref(),
                })
            })
            .collect();
        print_json(&items)?;
    } else {
        println!("ID\tNAME\tVERSION\tAUTHOR\tTIER\tPERMISSIONS\tENABLED\tERROR");
        for p in &discovered {
            let (name, version, author, tier, permissions) = match p.manifest.as_ref() {
                Some(m) => (
                    m.name.as_str(),
                    m.version.as_str(),
                    m.author.as_str(),
                    m.tier.as_str(),
                    m.permissions
                        .iter()
                        .map(|perm| perm.as_str())
                        .collect::<Vec<_>>()
                        .join(","),
                ),
                None => ("", "", "", "", String::new()),
            };
            println!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                p.id,
                name,
                version,
                author,
                tier,
                permissions,
                if p.enabled { "yes" } else { "no" },
                p.error.as_deref().unwrap_or("-")
            );
        }
    }
    Ok(())
}

fn cmd_enable(args: &[String]) -> io::Result<()> {
    let Some(id) = args.first() else {
        return Err(bad_arg("missing plugin <id>"));
    };
    if args.len() != 1 {
        return Err(bad_arg(format!("unexpected argument {}", args[1])));
    }

    let state_dir = state_dir()?;
    let path = default_plugins_state_path(&state_dir);
    let mut state = load_plugins_state(&path);
    let discovered = discover_plugins(&state_dir);
    let Some(plugin) = discovered
        .iter()
        .find(|p| p.manifest.as_ref().is_some_and(|m| m.id == *id))
    else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("plugin not found: {id}"),
        ));
    };
    let Some(manifest) = plugin.manifest.as_ref() else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("plugin not found: {id}"),
        ));
    };
    enable_plugin(&mut state, manifest);
    save_plugins_state(&path, &state)?;

    println!("enabled {id}");
    if !manifest.permissions.is_empty() {
        let approved = manifest
            .permissions
            .iter()
            .map(|perm| perm.as_str())
            .collect::<Vec<_>>()
            .join(",");
        println!("approved permissions: {approved}");
    }
    Ok(())
}

fn cmd_disable(args: &[String]) -> io::Result<()> {
    let Some(id) = args.first() else {
        return Err(bad_arg("missing plugin <id>"));
    };
    if args.len() != 1 {
        return Err(bad_arg(format!("unexpected argument {}", args[1])));
    }

    let state_dir = state_dir()?;
    let path = default_plugins_state_path(&state_dir);
    let mut state = load_plugins_state(&path);
    disable_plugin(&mut state, id);
    save_plugins_state(&path, &state)?;
    println!("disabled {id}");
    Ok(())
}

fn print_json<T: serde::Serialize>(val: &T) -> io::Result<()> {
    let text = serde_json::to_string_pretty(val).map_err(io::Error::other)?;
    println!("{text}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(raw: &[&str]) -> Vec<String> {
        raw.iter().map(|arg| (*arg).to_owned()).collect()
    }

    #[test]
    fn help_returns_zero_and_usage_errors_return_two() {
        assert_eq!(run_plugins(&[OsString::from("--help")]), ExitCode::SUCCESS);
        assert_eq!(run_plugins(&[OsString::from("help")]), ExitCode::SUCCESS);
        assert_eq!(
            run_plugins(&[OsString::from("list"), OsString::from("-h")]),
            ExitCode::SUCCESS
        );
        assert_eq!(run_plugins(&[OsString::from("nope")]), ExitCode::from(2));
        assert_eq!(run_plugins(Vec::new().as_slice()), ExitCode::from(2));
        assert!(dispatch_plugins(&args(&["enable"])).is_err());
        assert!(dispatch_plugins(&args(&["disable"])).is_err());
        assert!(dispatch_plugins(&args(&["list", "--unknown"])).is_err());
    }

    #[test]
    fn list_reads_isolated_state_dir_without_panic() {
        let dir = std::env::temp_dir().join(format!("krill-plugins-cli-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let plugin_dir = dir.join("plugins").join("demo");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        let manifest = serde_json::json!({
            "schema_version": 1,
            "id": "demo",
            "name": "Demo",
            "version": "1.0.0",
            "author": "tester",
            "tier": "data",
        });
        std::fs::write(
            plugin_dir.join(krill_proto::plugins::PLUGIN_MANIFEST_FILE),
            manifest.to_string(),
        )
        .unwrap();

        // 직접 status_file 경로로 상태를 만들어 discover/enable/disable 왕복을 검증한다.
        let state_path = default_plugins_state_path(&dir);
        let mut state = load_plugins_state(&state_path);
        let discovered = discover_plugins(&dir);
        assert_eq!(discovered.len(), 1);
        assert_eq!(discovered[0].id, "demo");
        let manifest_ref = discovered[0].manifest.as_ref().unwrap();
        enable_plugin(&mut state, manifest_ref);
        save_plugins_state(&state_path, &state).unwrap();
        assert_eq!(load_plugins_state(&state_path), state);
        disable_plugin(&mut state, "demo");
        save_plugins_state(&state_path, &state).unwrap();
        assert!(!load_plugins_state(&state_path).enabled.contains_key("demo"));
        std::fs::remove_dir_all(dir).ok();
    }
}
