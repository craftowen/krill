//! Windows agent trampoline: Rust quotes argv, including npm batch launchers, without PowerShell parsing.
//! The holder owns its ConPTY/Job; this process waits for the agent and shares that lifetime.

use std::ffi::{OsStr, OsString};
#[cfg(windows)]
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::process::Command;
#[cfg(windows)]
use std::process::ExitCode;

use krill_proto::os::ffi::OsStrExt as _;
use krill_proto::usage::ProviderKind;

use crate::shell::Launch;

/// Batch files need Rust's `Command` batch quoting rather than the holder's CRT argv encoding.
pub(crate) fn wrap_shell(mut login: Launch) -> Launch {
    let batch = login.argv.first().is_some_and(|program| {
        std::path::Path::new(OsStr::from_bytes(program))
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
    });
    if !batch {
        return login;
    }
    let args = std::mem::take(&mut login.argv);
    let mut launch = wrap(login, "command not found", Vec::new(), false);
    launch.argv.extend(args);
    launch
}

/// `then_shell`: 에이전트가 끝나면 같은 `ConPTY`에서 로그인 셸을 띄운다(Unix `PREFLIGHT`와 같은 약속).
/// 사용자 지정 배치 셸([`wrap_shell`])은 그 자체가 셸이라 끄고 쓴다.
pub(super) fn wrap(login: Launch, hint: &str, args: Vec<String>, then_shell: bool) -> Launch {
    // The running daemon is also the helper, so upgrades cannot select a different installation.
    let executable = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("krilld.exe"));
    let flag: &[u8] = if then_shell {
        AGENT_THEN_SHELL
    } else {
        b"--agent-exec"
    };
    let mut argv = vec![
        executable.into_os_string().as_encoded_bytes().to_vec(),
        flag.to_vec(),
        hint.as_bytes().to_vec(),
    ];
    argv.extend(args.into_iter().map(String::into_bytes));
    Launch {
        argv,
        env: login.env,
    }
}

/// [`wrap`]의 `then_shell` 진입 플래그. 인자 모양은 `--agent-exec`와 같다.
pub const AGENT_THEN_SHELL: &[u8] = b"--agent-exec-then-shell";

/// Internal `krilld --agent-exec <hint> <program> [args...]` entry point.
/// Inherit terminal handles and the holder's Job; never open another console or daemon socket.
/// `then_shell`이면 에이전트가 끝난 뒤(설치 안 됨 127은 제외) 로그인 셸을 띄우고 그 종료 코드를 돌려준다.
#[cfg(windows)]
pub fn run(mut args: impl Iterator<Item = OsString>, then_shell: bool) -> ExitCode {
    crate::sys::set_hard_error_dialogs(true);
    let Some(hint) = args.next() else {
        return ExitCode::from(2);
    };
    let Some(program) = args.next() else {
        return ExitCode::from(2);
    };
    let env = std::env::vars_os()
        .map(|(k, v)| (k.as_encoded_bytes().to_vec(), v.as_encoded_bytes().to_vec()))
        .collect();
    let Some(mut command) = command(&program, env) else {
        writeln!(io::stderr().lock(), "{}", hint.to_string_lossy()).ok();
        return ExitCode::from(127);
    };
    let mut args: Vec<_> = args.collect();
    if is_agy_program(&program) {
        let host_gemini = std::env::var_os("USERPROFILE")
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_absolute())
            .map(|p| p.join(".gemini"));
        let explicit_gemini = args.iter().find_map(|arg| {
            let lossy = arg.to_string_lossy();
            lossy
                .strip_prefix("--gemini_dir=")
                .map(std::path::PathBuf::from)
        });
        let has_split_gemini = args.iter().any(|arg| arg == "--gemini_dir");
        if let Some(explicit) = explicit_gemini {
            if host_gemini.as_ref().is_none_or(|hg| hg != &explicit)
                && needs_agy_ssh_mode(&program, &args)
            {
                // Only legacy isolated non-host --gemini_dir forces file storage.
                command.env("SSH_CONNECTION", "krill");
                command.env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1");
            }
        } else if !has_split_gemini && let Some(hg) = host_gemini {
            let mut flag = OsString::from("--gemini_dir=");
            flag.push(hg.as_os_str());
            args.insert(0, flag);
        }
    }
    crate::sys::console_utf8();
    if let Err(error) = crate::sys::protect_agent_launcher() {
        writeln!(io::stderr().lock(), "agent console setup failed: {error}").ok();
        return ExitCode::FAILURE;
    }
    let code = match command.args(args).status() {
        Ok(status) => ExitCode::from(u8::try_from(status.code().unwrap_or(1)).unwrap_or(1)),
        Err(error) => {
            writeln!(io::stderr().lock(), "agent launch failed: {error}").ok();
            ExitCode::FAILURE
        }
    };
    if !then_shell {
        return code;
    }
    // 셸은 에이전트 계정 env 없이, 세션 env(`MK_PANE_ID` 등)는 그대로 받는다.
    let login = crate::shell::Shell::Login.launch();
    let Some(mut shell) = fallback_shell_command(&login) else {
        return code;
    };
    match shell.status() {
        Ok(status) => ExitCode::from(u8::try_from(status.code().unwrap_or(1)).unwrap_or(1)),
        Err(error) => {
            writeln!(io::stderr().lock(), "shell launch failed: {error}").ok();
            ExitCode::FAILURE
        }
    }
}

#[cfg(any(windows, test))]
fn is_agy_program(program: &OsStr) -> bool {
    std::path::Path::new(program)
        .file_stem()
        .and_then(OsStr::to_str)
        .is_some_and(|name| {
            name.eq_ignore_ascii_case("agy") || name.eq_ignore_ascii_case("antigravity")
        })
}

#[cfg(any(windows, test))]
fn needs_agy_ssh_mode(program: &OsStr, args: &[OsString]) -> bool {
    is_agy_program(program)
        && args
            .iter()
            .any(|arg| arg.to_string_lossy().starts_with("--gemini_dir="))
}

/// Windows 폴백 셸(`then_shell`)에 에이전트 계정 격리 변수가 누수되지 않도록 제거할 목록.
#[cfg(any(windows, test))]
const FALLBACK_SHELL_REMOVED_ENVS: &[&str] = &[
    "KRILL_ACCOUNT_PROVIDER",
    "KRILL_ACCOUNT_DIR",
    "KRILL_OPENCODE_INSTRUCTIONS_DIR",
    "KRILL_OPENCODE_CONFIG_CONTENT",
    "KRILL_PI_MCP_SERVERS",
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "OPENCODE_CONFIG_DIR",
    "OPENCODE_CONFIG_CONTENT",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "OPENCODE_DB",
    "AGY_CLI_FORCE_FILE_TOKEN_STORAGE",
];

#[cfg(any(windows, test))]
fn fallback_shell_command(login: &Launch) -> Option<Command> {
    let (program, shell_args) = login.argv.split_first()?;
    let mut shell = Command::new(OsStr::from_bytes(program));
    shell.args(shell_args.iter().map(|a| OsStr::from_bytes(a)));
    for key in FALLBACK_SHELL_REMOVED_ENVS {
        shell.env_remove(key);
    }
    Some(shell)
}

fn dedupe_env_ci(env: &mut Vec<(Vec<u8>, Vec<u8>)>) {
    let mut seen = std::collections::HashSet::new();
    env.reverse();
    env.retain(|(k, _)| seen.insert(k.to_ascii_uppercase()));
    env.reverse();
}

pub(super) fn command(program: &OsStr, mut env: Vec<(Vec<u8>, Vec<u8>)>) -> Option<Command> {
    // Windows env keys are case-insensitive; normalize to last-wins before reading markers or PATH.
    dedupe_env_ci(&mut env);
    let value = |key: &[u8]| {
        env.iter()
            .rev()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    let provider =
        ProviderKind::parse(std::str::from_utf8(&value(b"KRILL_ACCOUNT_PROVIDER")).ok()?);
    let dir = value(b"KRILL_ACCOUNT_DIR");
    let opencode_instructions_dir = value(b"KRILL_OPENCODE_INSTRUCTIONS_DIR");
    let opencode_config_content = value(b"KRILL_OPENCODE_CONFIG_CONTENT");
    if let Some(provider) = provider {
        env.retain(|(key, _)| {
            !key.eq_ignore_ascii_case(provider.env_var().as_bytes())
                && !provider
                    .credential_overrides()
                    .iter()
                    .any(|name| key.eq_ignore_ascii_case(name.as_bytes()))
        });
        if provider == ProviderKind::Antigravity {
            env.retain(|(key, _)| {
                !key.eq_ignore_ascii_case(b"SSH_CONNECTION")
                    && !key.eq_ignore_ascii_case(b"AGY_CLI_FORCE_FILE_TOKEN_STORAGE")
            });
        }
        if !dir.is_empty() {
            match provider {
                ProviderKind::OpenCode => {
                    env.retain(|(key, _)| {
                        !key.eq_ignore_ascii_case(b"XDG_DATA_HOME")
                            && !key.eq_ignore_ascii_case(b"XDG_STATE_HOME")
                            && !key.eq_ignore_ascii_case(b"OPENCODE_DB")
                    });
                    for (key, suffix) in [
                        (b"XDG_DATA_HOME".as_slice(), "data"),
                        (b"XDG_STATE_HOME", "state"),
                    ] {
                        let path = PathBuf::from(OsStr::from_bytes(&dir)).join(suffix);
                        env.push((
                            key.to_vec(),
                            path.into_os_string().as_encoded_bytes().to_vec(),
                        ));
                    }
                    env.push((b"OPENCODE_DB".to_vec(), b"opencode.db".to_vec()));
                }
                ProviderKind::Antigravity => {
                    env.retain(|(key, _)| {
                        !key.eq_ignore_ascii_case(b"SSH_CONNECTION")
                            && !key.eq_ignore_ascii_case(b"AGY_CLI_FORCE_FILE_TOKEN_STORAGE")
                    });
                    env.push((b"SSH_CONNECTION".to_vec(), b"krill".to_vec()));
                    env.push((b"AGY_CLI_FORCE_FILE_TOKEN_STORAGE".to_vec(), b"1".to_vec()));
                }
                _ => env.push((provider.env_var().as_bytes().to_vec(), dir)),
            }
        }
    }
    if !opencode_instructions_dir.is_empty()
        && provider.is_none_or(|kind| kind == ProviderKind::OpenCode)
    {
        env.retain(|(key, _)| !key.eq_ignore_ascii_case(b"OPENCODE_CONFIG_DIR"));
        env.push((b"OPENCODE_CONFIG_DIR".to_vec(), opencode_instructions_dir));
    }
    if !opencode_config_content.is_empty()
        && provider.is_none_or(|kind| kind == ProviderKind::OpenCode)
    {
        env.retain(|(key, _)| !key.eq_ignore_ascii_case(b"OPENCODE_CONFIG_CONTENT"));
        env.push((b"OPENCODE_CONFIG_CONTENT".to_vec(), opencode_config_content));
    }
    env.retain(|(key, _)| {
        !key.eq_ignore_ascii_case(b"KRILL_ACCOUNT_PROVIDER")
            && !key.eq_ignore_ascii_case(b"KRILL_ACCOUNT_DIR")
            && !key.eq_ignore_ascii_case(b"KRILL_OPENCODE_INSTRUCTIONS_DIR")
            && !key.eq_ignore_ascii_case(b"KRILL_OPENCODE_CONFIG_CONTENT")
    });
    dedupe_env_ci(&mut env);
    let path = env
        .iter()
        .rev()
        .find(|(key, _)| key.eq_ignore_ascii_case(b"PATH"))
        .map(|(_, v)| OsStr::from_bytes(v))?;
    let executable = krill_proto::agent::which(program.to_str()?, path)?;
    let mut command = Command::new(executable);
    command.env_clear().envs(
        env.iter()
            .map(|(k, v)| (OsStr::from_bytes(k), OsStr::from_bytes(v))),
    );
    Some(command)
}

#[cfg(test)]
mod tests;
