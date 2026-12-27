//! 에이전트 런처(MK-037). 프로필을 holder `Spawn`의 argv·env로 바꾼다.
//!
//! - 에이전트는 로그인·대화형 셸(`-l -i -c`)을 거쳐 띄운다. rc 파일이 만드는 PATH(nvm·mise·`~/.local/bin`)에서
//!   찾아야 Terminal.app에서 친 것과 같은 바이너리가 뜬다.
//!   Windows는 셸 문법을 거치지 않는 내부 런처가 `Command`로 실행한다(npm `.cmd` 포함).
//! - preflight: 셸 안에서 `command -v`로 설치를 먼저 확인하고, 없으면 설치 안내를 pane에 찍고 127로 끝난다.
//! - 환경은 [`Shell`]의 launchd 기준 환경 그대로다(allowlist). krilld의 내부 값이 자식에게 가지 않는다.
//!   프로필의 `env`(OWE-657)는 그 위에 덮어쓴다.
//!   Claude의 세션별 0600 `--settings`만 hook 호출에 `KRILL_STATE_DIR`를 지정한다(사용자 설정 무변경).
//!   모든 세션에는 [`pane_env`]만 새로 넣는다(전역 hook 가드와 `krill hook`의 상태 디렉터리).
//! - Codex는 `krill hook install codex`가 trust까지 끝낸 receipt가 있을 때만 그 고정 명령으로 `-c` hook을 붙인다
//!   (MK-012: trust 해시가 명령 바이트에 묶여 있어 다른 명령은 실행되지 않는다).
//! - `yolo_args`는 [`Permission::Yolo`]일 때만 붙는다([`Profile::argv`]). 배지는 같은 값을 쓰는 UI가 단다.

use krill_proto::agent::hooks::{self, Agent};
use krill_proto::agent::{Permission, Profile};
use krill_proto::os::ffi::OsStrExt as _;
use krill_proto::usage::ProviderKind;
use std::io;
use std::path::{Path, PathBuf};
#[cfg(all(test, unix))]
use std::process::{Command, Stdio};
#[cfg(all(test, unix))]
use std::time::{Duration, Instant};

use crate::shell::{Launch, Shell};
use crate::usage::accounts;
use control::LaunchAccount;

pub(crate) mod claude;
pub(crate) mod codex;
pub mod codex_server;
pub(crate) mod control;
mod skills;
#[cfg(any(windows, test))]
mod windows;
#[cfg(windows)]
pub(crate) use windows::wrap_shell as wrap_windows_shell;
#[cfg(windows)]
pub use windows::{AGENT_THEN_SHELL, run as run_windows_agent};

/// 래퍼 셸의 `$0`. 상태 모니터는 루트 인자에서 이 값이 사라지면 에이전트가 끝나 로그인 셸로 넘어간 것으로 본다.
#[cfg(unix)]
pub(crate) const WRAPPER_ARG0: &str = "mk-agent";

/// `$0`=`mk-agent`, `$1`=설치 안내, 나머지=에이전트 argv.
/// 에이전트가 끝나면 같은 PTY에서 로그인 셸로 돌아간다(Orca처럼 종료 화면·세션 id가 남고 다른 CLI를 바로 띄운다).
/// 설치 안 됨(127)과 종료 신호(HUP·TERM — 탭 닫기·동면)는 셸 없이 끝난다. 계정 env는 서브셸 안에서만 에이전트에 준다.
/// `set +m`: 에이전트를 루트와 같은 프로세스 그룹에 둬 holder의 `killpg`(종료·신호)가 에이전트까지 닿게 한다.
// ponytail: POSIX 문법이라 fish·nu 같은 로그인 셸에서는 깨진다. 지원하려면 그때 `/bin/zsh -l -i -c`로 감싼다.
#[cfg(unix)]
const PREFLIGHT: &str = r#"
hint=$1; shift; command -v "$1" >/dev/null 2>&1 || { printf '%s\n' "$hint" >&2; exit 127; }
set +m; trap : INT QUIT; trap 'exit 129' HUP; trap 'exit 143' TERM
(
if [ -n "${MK_PANE_ID-}" ]; then export HERDR_ENV=1 PI_CLIPBOARD_OSC52=1; fi
if [ -n "${KRILL_ORIG_ZDOTDIR+x}" ]; then
  if [ -n "$KRILL_ORIG_ZDOTDIR" ]; then export ZDOTDIR="$KRILL_ORIG_ZDOTDIR"; else unset ZDOTDIR; fi
  unset KRILL_ORIG_ZDOTDIR
fi
case "${KRILL_ACCOUNT_PROVIDER-}" in
  claude) unset CLAUDE_CONFIG_DIR ANTHROPIC_API_KEY ANTHROPIC_AUTH_TOKEN ANTHROPIC_BASE_URL CLAUDE_CODE_USE_BEDROCK CLAUDE_CODE_USE_VERTEX CLAUDE_CODE_USE_FOUNDRY CLAUDECODE CLAUDE_CODE_ENTRYPOINT; if [ -n "${KRILL_ACCOUNT_DIR-}" ]; then export CLAUDE_CONFIG_DIR="$KRILL_ACCOUNT_DIR"; fi;;
  codex) unset CODEX_HOME OPENAI_API_KEY CODEX_API_KEY OPENAI_BASE_URL; if [ -n "${KRILL_ACCOUNT_DIR-}" ]; then export CODEX_HOME="$KRILL_ACCOUNT_DIR"; fi;;
  opencode) unset OPENCODE_CONFIG_DIR OPENCODE_AUTH_CONTENT OPENCODE_DB OPENCODE_API_KEY OPENAI_API_KEY ANTHROPIC_API_KEY GOOGLE_API_KEY GEMINI_API_KEY; if [ -n "${KRILL_ACCOUNT_DIR-}" ]; then export XDG_DATA_HOME="$KRILL_ACCOUNT_DIR/data" XDG_STATE_HOME="$KRILL_ACCOUNT_DIR/state" OPENCODE_DB=opencode.db; fi; if [ -n "${KRILL_OPENCODE_INSTRUCTIONS_DIR-}" ]; then export OPENCODE_CONFIG_DIR="$KRILL_OPENCODE_INSTRUCTIONS_DIR"; fi;;
  agy) if [ -n "${KRILL_ACCOUNT_DIR-}" ]; then export SSH_CONNECTION=krill AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1; elif [ "${SSH_CONNECTION-}" = krill ]; then unset SSH_CONNECTION AGY_CLI_FORCE_FILE_TOKEN_STORAGE; fi;;
esac
if [ -n "${KRILL_OPENCODE_INSTRUCTIONS_DIR-}" ]; then export OPENCODE_CONFIG_DIR="$KRILL_OPENCODE_INSTRUCTIONS_DIR"; fi
if [ -n "${KRILL_OPENCODE_CONFIG_CONTENT-}" ]; then export OPENCODE_CONFIG_CONTENT="$KRILL_OPENCODE_CONFIG_CONTENT"; fi
unset KRILL_ACCOUNT_PROVIDER KRILL_ACCOUNT_DIR KRILL_OPENCODE_INSTRUCTIONS_DIR KRILL_OPENCODE_CONFIG_CONTENT
if [ "$(basename "$1")" = agy ] || [ "$(basename "$1")" = antigravity ]; then
  _krill_agy_gd=""
  for _krill_a in "$@"; do
    case "$_krill_a" in --gemini_dir=*) _krill_agy_gd="${_krill_a#--gemini_dir=}"; break;; --gemini_dir) _krill_agy_gd="__split__"; break;; esac
  done
  if [ -z "$_krill_agy_gd" ]; then
    if [ -n "${HOME-}" ] && [ "${HOME#/}" != "$HOME" ]; then
      _krill_agy_cmd=$1; shift; exec "$_krill_agy_cmd" "--gemini_dir=$HOME/.gemini" "$@"
    fi
  elif [ "$_krill_agy_gd" != "__split__" ] && [ "$_krill_agy_gd" != "${HOME-}/.gemini" ]; then
    SSH_CONNECTION=krill AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1 exec "$@"
  fi
fi
exec "$@"
)
unset KRILL_ACCOUNT_PROVIDER KRILL_ACCOUNT_DIR KRILL_OPENCODE_INSTRUCTIONS_DIR KRILL_OPENCODE_CONFIG_CONTENT KRILL_PI_MCP_SERVERS
exec "${SHELL:-/bin/zsh}" -l
"#;

#[cfg(unix)]
const PROBE_PREFLIGHT: &str = r#"
command -v "$1" >/dev/null 2>&1 || exit 127
unset KRILL_ACCOUNT_PROVIDER KRILL_ACCOUNT_DIR KRILL_OPENCODE_INSTRUCTIONS_DIR KRILL_OPENCODE_CONFIG_CONTENT KRILL_PI_MCP_SERVERS
exec "$@"
"#;

pub(super) fn env_key_eq(a: &[u8], b: &[u8]) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// 이 프로세스의 환경과 passwd로 에이전트 실행 argv·env를 만든다.
/// 프로그램 파일명이 `claude`면 `UUIDv4`를 사전 발급하고 버전 게이트된 세션별 설정을 주입한다.
/// 파일 준비에 실패하면 holder spawn 전에 오류를 반환한다.
/// 파일 이름은 `<세션 id>-<uuid>.json`이라 세션이 끝나면 호출자가 [`claude::discard`]로 지운다.
pub fn launch(
    profile: &Profile,
    permission: Permission,
    session: krill_proto::SessionId,
) -> io::Result<Launch> {
    launch_in(
        profile,
        permission,
        session,
        krill_proto::daemon::state_dir().as_deref(),
    )
    .map(|(l, _, _)| l)
}

/// [`launch`]와 같되 상태 디렉터리를 지정하고 사전 발급한 대화 ID(Claude `UUIDv4`)와
/// 적용한 계정(OWE-698, 실행 기록용)을 함께 돌려준다.
pub(crate) fn launch_in(
    profile: &Profile,
    permission: Permission,
    session: krill_proto::SessionId,
    state: Option<&Path>,
) -> io::Result<(Launch, Option<String>, Option<LaunchAccount>)> {
    launch_selected_in(profile, permission, session, state, None)
}

const ZSH_ACCOUNT_SYNC_ENV: &str = r#"# Managed by Krill — syncs active AI provider account profiles into login shells.
_krill_self_zdotdir="${ZDOTDIR-}"
if [ -n "${KRILL_ORIG_ZDOTDIR+x}" ]; then
  if [ -n "$KRILL_ORIG_ZDOTDIR" ] && [ "$KRILL_ORIG_ZDOTDIR" != "$_krill_self_zdotdir" ]; then
    export ZDOTDIR="$KRILL_ORIG_ZDOTDIR"
  else
    unset ZDOTDIR
  fi
  unset KRILL_ORIG_ZDOTDIR
else
  unset ZDOTDIR
fi
if [[ -o interactive ]] && ! (( $+functions[compdef] )); then
  typeset -ga __krill_compdef_queue=()
  compdef() {
    builtin emulate -L zsh
    __krill_compdef_queue+=("${(pj:\0:)@}")
  }
fi
if [ "${ZDOTDIR:-$HOME}" != "$_krill_self_zdotdir" ] && [ -f "${ZDOTDIR:-$HOME}/.zshenv" ]; then
  . "${ZDOTDIR:-$HOME}/.zshenv"
fi
unset _krill_self_zdotdir
if [ -n "${MK_PANE_ID-}" ]; then
  export HERDR_ENV=1 PI_CLIPBOARD_OSC52=1
fi
if [ -z "${KRILL_ACCOUNT_PROVIDER+x}" ]; then
  # Only isolated OpenCode profiles override XDG_DATA_HOME/XDG_STATE_HOME. Remember original
  # values (including unset) before overriding, restore on host account/entry removal, and
  # preserve values changed directly by the user in the meantime (daemon-01).
  __krill_opencode_xdg() {
    if [ -n "${1-}" ]; then
      if [ -z "${__krill_xdg_dir-}" ] || [ "${XDG_DATA_HOME-}" != "$__krill_xdg_dir/data" ]; then
        if [ -n "${XDG_DATA_HOME+x}" ]; then typeset -g __krill_xdg_data="$XDG_DATA_HOME"; else unset __krill_xdg_data; fi
        if [ -n "${XDG_STATE_HOME+x}" ]; then typeset -g __krill_xdg_state="$XDG_STATE_HOME"; else unset __krill_xdg_state; fi
      fi
      typeset -g __krill_xdg_dir="$1"
      export XDG_DATA_HOME="$1/data" XDG_STATE_HOME="$1/state"
    elif [ -n "${__krill_xdg_dir-}" ]; then
      if [ "${XDG_DATA_HOME-}" = "$__krill_xdg_dir/data" ]; then
        if [ -n "${__krill_xdg_data+x}" ]; then export XDG_DATA_HOME="$__krill_xdg_data"; else unset XDG_DATA_HOME; fi
      fi
      if [ "${XDG_STATE_HOME-}" = "$__krill_xdg_dir/state" ]; then
        if [ -n "${__krill_xdg_state+x}" ]; then export XDG_STATE_HOME="$__krill_xdg_state"; else unset XDG_STATE_HOME; fi
      fi
      unset __krill_xdg_dir __krill_xdg_data __krill_xdg_state
    fi
  }
  __krill_sync_accounts() {
    if (( $+functions[__krill_flush_compdef] )); then
      __krill_flush_compdef
    fi
    if [ -n "${MK_PANE_ID-}" ]; then
      export HERDR_ENV=1 PI_CLIPBOARD_OSC52=1
    fi
    local _krill_env="${KRILL_STATE_DIR:-$HOME/.config/krill}/active-accounts.env"
    if [ ! -f "$_krill_env" ] && [ -f "$HOME/Library/Application Support/dev.krill.app/active-accounts.env" ]; then
      _krill_env="$HOME/Library/Application Support/dev.krill.app/active-accounts.env"
    fi
    if [ -f "$_krill_env" ]; then
      unset CLAUDE_CONFIG_DIR CODEX_HOME OPENCODE_CONFIG_DIR OPENCODE_DB ANTIGRAVITY_CLI_HOME GEMINI_CLI_HOME
      . "$_krill_env"
      if [ "${CLAUDE_CONFIG_DIR-}" = "$HOME/.claude" ]; then unset CLAUDE_CONFIG_DIR; fi
      if [ "${CODEX_HOME-}" = "$HOME/.codex" ]; then unset CODEX_HOME; fi
      unset ANTIGRAVITY_CLI_HOME
      # Host default account uses `host_default_dir` (`$HOME/.config/opencode`); legacy `.local/share` counts as host too.
      if [ -n "${OPENCODE_CONFIG_DIR-}" ] && [ "$OPENCODE_CONFIG_DIR" != "$HOME/.config/opencode" ] && [ "$OPENCODE_CONFIG_DIR" != "$HOME/.local/share/opencode" ]; then
        __krill_opencode_xdg "$OPENCODE_CONFIG_DIR"
        export OPENCODE_DB=opencode.db
        unset OPENCODE_CONFIG_DIR
      else
        __krill_opencode_xdg
        unset OPENCODE_CONFIG_DIR OPENCODE_DB
      fi
    fi
  }
  __krill_sync_accounts
  typeset -ga precmd_functions preexec_functions
  if (( ! ${precmd_functions[(I)__krill_sync_accounts]} )); then
    precmd_functions+=(__krill_sync_accounts)
  fi
  if (( ! ${preexec_functions[(I)__krill_sync_accounts]} )); then
    preexec_functions+=(__krill_sync_accounts)
  fi
  codex() {
    __krill_sync_accounts
    if [ "${KRILL_CODEX_ISOLATE-1}" = "0" ]; then
      command codex "$@"
      return
    fi
    local _arg
    for _arg in "$@"; do
      case "$_arg" in
        agents|queue|--no-daemon|--remote|--remote=*)
          command codex "$@"
          return
          ;;
      esac
    done
    case "$(command codex --help 2>/dev/null </dev/null)" in
      *--no-daemon*)
        command codex --no-daemon "$@"
        ;;
      *)
        command codex "$@"
        ;;
    esac
  }
fi
if [[ -o interactive ]] && [[ "${functions[compdef]-}" == *__krill_compdef_queue* ]]; then
  __krill_flush_compdef() {
    builtin emulate -L zsh
    typeset -ga precmd_functions
    precmd_functions=(${precmd_functions:#__krill_flush_compdef})
    if (( ${#__krill_compdef_queue} )); then
      if [[ "${functions[compdef]-}" == *__krill_compdef_queue* ]]; then
        unfunction compdef 2>/dev/null
        autoload -Uz compinit && compinit -u
      fi
      if (( $+functions[compdef] )) && [[ "${functions[compdef]-}" != *__krill_compdef_queue* ]]; then
        local _krill_compdef_entry
        for _krill_compdef_entry in "${__krill_compdef_queue[@]}"; do
          compdef "${(@0)_krill_compdef_entry}"
        done
      fi
    elif [[ "${functions[compdef]-}" == *__krill_compdef_queue* ]]; then
      compdef() {
        builtin emulate -L zsh
        unfunction compdef 2>/dev/null
        autoload -Uz compinit && compinit -u
        (( $+functions[compdef] )) && compdef "$@"
      }
    fi
    unset __krill_compdef_queue
    unfunction __krill_flush_compdef 2>/dev/null
  }
  typeset -ga precmd_functions
  if (( ! ${precmd_functions[(I)__krill_flush_compdef]} )); then
    precmd_functions+=(__krill_flush_compdef)
  fi
fi
"#;

/// zsh 세션(`Program::Login` 및 에이전트 `-l -i -c` 런처)에 관리형 `.zshenv`를 주입해
/// 계정 프로필 동기화와 `compinit` 이전 `compdef` 호출 호환을 보장한다.
fn inject_zsh_env(login: &mut Launch, state: &Path) {
    let is_zsh = login
        .argv
        .first()
        .and_then(|a| Path::new(std::ffi::OsStr::from_bytes(a)).file_name())
        .is_some_and(|n| n == "zsh");
    if !is_zsh {
        return;
    }
    let zdotdir = state.join("shell").join("zsh");
    let zshenv = zdotdir.join(".zshenv");
    let ok = {
        use krill_proto::os::fs::DirBuilderExt as _;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&zdotdir)
            .and_then(|()| accounts::write_atomic_0600(&zshenv, ZSH_ACCOUNT_SYNC_ENV.as_bytes()))
            .is_ok()
    };
    if ok {
        let zdotdir_bytes = zdotdir.into_os_string().as_encoded_bytes().to_vec();
        let orig = login
            .env
            .iter()
            .rev()
            .find(|(k, _)| k.as_slice() == b"ZDOTDIR")
            .map(|(_, v)| v.clone())
            .filter(|v| !v.is_empty() && v != &zdotdir_bytes)
            .or_else(|| {
                login
                    .env
                    .iter()
                    .rev()
                    .find(|(k, _)| k.as_slice() == b"KRILL_ORIG_ZDOTDIR")
                    .map(|(_, v)| v.clone())
                    .filter(|v| !v.is_empty() && v != &zdotdir_bytes)
            });
        #[cfg(unix)]
        let orig = orig.or_else(|| {
            if cfg!(test) {
                None
            } else {
                crate::shell::login_env().and_then(|probed| {
                    probed
                        .into_iter()
                        .rev()
                        .find(|(k, _)| k.as_slice() == b"ZDOTDIR")
                        .map(|(_, v)| v)
                        .filter(|v| !v.is_empty() && v != &zdotdir_bytes)
                })
            }
        });
        let orig = orig.unwrap_or_default();
        login
            .env
            .retain(|(k, _)| k.as_slice() != b"ZDOTDIR" && k.as_slice() != b"KRILL_ORIG_ZDOTDIR");
        login.env.push((b"KRILL_ORIG_ZDOTDIR".to_vec(), orig));
        login.env.push((b"ZDOTDIR".to_vec(), zdotdir_bytes));
    }
}

/// 로그인 셸(`Program::Login`) 실행 시 활성 계정 프로필 환경 변수와 셸 동기화 훅(`active-accounts.env`)을 주입한다.
pub(crate) fn login_in(state: Option<&Path>) -> Launch {
    let mut login = Shell::Login.launch();
    let Some(state) = state else {
        skills::prepare(None, &login, None);
        return login;
    };
    if cfg!(test)
        && !state.join("accounts.toml").exists()
        && !state.join("active-accounts.env").exists()
    {
        inject_zsh_env(&mut login, state);
        return login;
    }
    let home = accounts::default_home();
    let active_accounts = accounts::active_accounts(&home, Some(state));
    for provider in [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::OpenCode,
        ProviderKind::Antigravity,
        ProviderKind::Gemini,
    ] {
        let Some((_, active)) = active_accounts.iter().find(|(p, _)| *p == provider) else {
            continue;
        };
        let dir = &active.profile_dir;
        if dir.is_empty() {
            continue;
        }
        if provider == ProviderKind::Antigravity
            && Path::new(dir) == accounts::host_default_dir(&home, provider)
        {
            continue;
        }
        if let Some(host_home) = trust_home_for_runtime() {
            match provider {
                ProviderKind::Antigravity => {
                    sync_agy_profile_hooks_in(&host_home, Path::new(dir)).ok();
                }
                ProviderKind::Claude => {
                    sync_claude_profile_hooks_in(&host_home, Path::new(dir)).ok();
                }
                _ => {}
            }
            crate::usage::accounts::agy_native::sync_provider_account_dir(
                &host_home,
                Some(state),
                provider,
                Path::new(dir),
            );
        }
        login.env.retain(|(key, _)| {
            !provider
                .credential_overrides()
                .iter()
                .any(|name| env_key_eq(key, name.as_bytes()))
        });
        if provider == ProviderKind::OpenCode {
            login.env.retain(|(k, _)| {
                !env_key_eq(k, b"OPENCODE_DB")
                    && !env_key_eq(k, b"XDG_DATA_HOME")
                    && !env_key_eq(k, b"XDG_STATE_HOME")
                    && !env_key_eq(k, b"OPENCODE_CONFIG_DIR")
            });
            login
                .env
                .push((b"OPENCODE_DB".to_vec(), b"opencode.db".to_vec()));
            for (key, suffix) in [("XDG_DATA_HOME", "data"), ("XDG_STATE_HOME", "state")] {
                login.env.push((
                    key.as_bytes().to_vec(),
                    Path::new(dir)
                        .join(suffix)
                        .into_os_string()
                        .as_encoded_bytes()
                        .to_vec(),
                ));
            }
        } else {
            let key = provider.env_var().as_bytes();
            login.env.retain(|(k, _)| !env_key_eq(k, key));
            login.env.push((key.to_vec(), dir.as_bytes().to_vec()));
        }
    }
    inject_zsh_env(&mut login, state);
    skills::prepare(None, &login, None);
    login
}

fn zshenv_is_current(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if meta.permissions().mode() & 0o777 != 0o600 {
            return false;
        }
    }
    std::fs::read(path).is_ok_and(|cur| cur == ZSH_ACCOUNT_SYNC_ENV.as_bytes())
}

fn write_zsh_sync_env(state: &Path) -> Option<PathBuf> {
    use krill_proto::os::fs::DirBuilderExt as _;
    let zdotdir = state.join("shell").join("zsh");
    let zshenv = zdotdir.join(".zshenv");
    if zshenv_is_current(&zshenv) {
        return Some(zdotdir);
    }
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&zdotdir)
        .and_then(|()| accounts::write_atomic_0600(&zshenv, ZSH_ACCOUNT_SYNC_ENV.as_bytes()))
        .ok()
        .map(|()| zdotdir)
}

/// 기동 시 기존 zsh 동기화 스크립트가 있으면 최신 버전으로 갱신한다.
pub(crate) fn refresh_zsh_sync_env(state: &Path) {
    if state.join("shell").join("zsh").join(".zshenv").exists() {
        write_zsh_sync_env(state);
    }
}

/// One loopback HTTP MCP endpoint injected for a bot agent launch.
#[derive(Debug, Clone, Default)]
pub(crate) struct BotMcpHttpServer {
    pub id: String,
    pub url: String,
    pub bearer_token: String,
}

/// One local stdio MCP command server injected for a bot agent launch.
#[derive(Debug, Clone, Default)]
pub(crate) struct BotMcpStdioServer {
    pub id: String,
    pub command: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// MCP and workspace directory configuration passed into agent launch for Krill Bots.
#[derive(Debug, Clone, Default)]
pub(crate) struct BotMcpLaunchConfig {
    pub bot_home: Option<PathBuf>,
    pub http_servers: Vec<BotMcpHttpServer>,
    pub stdio_servers: Vec<BotMcpStdioServer>,
    /// 봇 지침(Tools·SOUL·MEMORY·Rules). [`takes_bot_instructions`]인 에이전트는 첫 사용자 메시지가 아니라
    /// 자기 시스템 프롬프트로 받는다(Orca `bot-session-instructions`).
    pub instructions: Option<String>,
}

/// 봇 지침을 시스템 프롬프트로 받을 길이 있는 에이전트인지. 아니면 호출자가 첫 입력으로 보낸다.
/// Claude `--append-system-prompt-file`, Codex `developer_instructions`, Pi·OMP `--append-system-prompt`,
/// Antigravity `--add-dir`한 폴더의 `AGENTS.md`, `OpenCode` 2.x 전용 설정 폴더의 `AGENTS.md`(Orca `acp-instructions`).
pub(crate) fn takes_bot_instructions(profile: &Profile) -> bool {
    [
        "claude",
        "codex",
        "pi",
        "omp",
        "agy",
        "opencode",
        "opencode2",
    ]
    .into_iter()
    .any(|name| is(profile, name))
}

fn is_opencode(profile: &Profile) -> bool {
    is(profile, "opencode") || is(profile, "opencode2")
}

fn opencode_version_supports_standalone(version: &str) -> bool {
    let token = version
        .split_whitespace()
        .find(|part| part.bytes().any(|b| b.is_ascii_digit()))
        .unwrap_or(version)
        .trim_start_matches(['v', 'V']);
    token
        .split('.')
        .next()
        .and_then(|major| major.parse::<u64>().ok())
        .is_some_and(|major| major >= 2)
}

fn opencode_supports_standalone(profile: &Profile, login: &Launch) -> bool {
    if is(profile, "opencode2") {
        return true;
    }
    if cfg!(test) {
        return false;
    }
    claude::probe(profile, login)
        .as_deref()
        .is_some_and(opencode_version_supports_standalone)
}

fn prepare_opencode_runtime(
    profile: &mut std::borrow::Cow<'_, Profile>,
    login: &mut Launch,
    account: Option<&LaunchAccount>,
    bot_mcp: Option<&BotMcpLaunchConfig>,
    has_instructions: bool,
) -> io::Result<()> {
    let has_mcp =
        bot_mcp.is_some_and(|m| !m.http_servers.is_empty() || !m.stdio_servers.is_empty());
    let existing_content = login
        .env
        .iter()
        .rev()
        .find(|(k, _)| env_key_eq(k, b"OPENCODE_CONFIG_CONTENT"))
        .and_then(|(_, v)| std::str::from_utf8(v).ok().map(str::to_owned))
        .filter(|s| !s.trim().is_empty());

    let mut needs_standalone =
        has_instructions || has_mcp || account.is_some_and(|a| !a.dir.is_empty());

    if has_mcp {
        let mut root = match existing_content.as_deref() {
            Some(raw) => match serde_json::from_str::<serde_json::Value>(raw) {
                Ok(serde_json::Value::Object(map)) => map,
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "OPENCODE_CONFIG_CONTENT must be a JSON object",
                    ));
                }
                Err(err) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("invalid OPENCODE_CONFIG_CONTENT JSON: {err}"),
                    ));
                }
            },
            None => serde_json::Map::new(),
        };
        let mcp_entry = root
            .entry("mcp".to_owned())
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
        let Some(mcp_map) = mcp_entry.as_object_mut() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "OPENCODE_CONFIG_CONTENT.mcp must be a JSON object",
            ));
        };
        if let Some(mcp) = bot_mcp {
            for srv in &mcp.http_servers {
                let mut entry = serde_json::Map::new();
                entry.insert("type".to_owned(), serde_json::json!("remote"));
                entry.insert("url".to_owned(), serde_json::json!(srv.url));
                if !srv.bearer_token.is_empty() {
                    entry.insert(
                        "headers".to_owned(),
                        serde_json::json!({
                            "Authorization": format!("Bearer {}", srv.bearer_token)
                        }),
                    );
                }
                entry.insert("enabled".to_owned(), serde_json::json!(true));
                mcp_map.insert(srv.id.clone(), serde_json::Value::Object(entry));
            }
            for srv in &mcp.stdio_servers {
                if srv.command.is_empty() {
                    continue;
                }
                let mut entry = serde_json::Map::new();
                entry.insert("type".to_owned(), serde_json::json!("local"));
                entry.insert("command".to_owned(), serde_json::json!(srv.command));
                if !srv.env.is_empty() {
                    let env_map: serde_json::Map<String, serde_json::Value> = srv
                        .env
                        .iter()
                        .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
                        .collect();
                    entry.insert("environment".to_owned(), serde_json::Value::Object(env_map));
                }
                entry.insert("enabled".to_owned(), serde_json::json!(true));
                mcp_map.insert(srv.id.clone(), serde_json::Value::Object(entry));
            }
        }
        let encoded = serde_json::to_vec(&serde_json::Value::Object(root))?;
        login.env.retain(|(k, _)| {
            !env_key_eq(k, b"OPENCODE_CONFIG_CONTENT")
                && !env_key_eq(k, b"KRILL_OPENCODE_CONFIG_CONTENT")
        });
        login
            .env
            .push((b"KRILL_OPENCODE_CONFIG_CONTENT".to_vec(), encoded));
    } else if let Some(content) = existing_content {
        needs_standalone = true;
        login.env.retain(|(k, _)| {
            !env_key_eq(k, b"OPENCODE_CONFIG_CONTENT")
                && !env_key_eq(k, b"KRILL_OPENCODE_CONFIG_CONTENT")
        });
        login.env.push((
            b"KRILL_OPENCODE_CONFIG_CONTENT".to_vec(),
            content.into_bytes(),
        ));
    }

    if needs_standalone
        && !profile.launch.is_empty()
        && !profile
            .launch
            .iter()
            .skip(1)
            .any(|arg| arg == "--standalone" || arg == "--server" || arg.starts_with("--server="))
        && opencode_supports_standalone(profile, login)
    {
        profile.to_mut().launch.insert(1, "--standalone".to_owned());
    }
    Ok(())
}

fn inject_pi_bot_mcp(
    profile: &mut std::borrow::Cow<'_, Profile>,
    env: &mut Vec<(Vec<u8>, Vec<u8>)>,
    state: Option<&Path>,
    session: krill_proto::SessionId,
    bot_mcp: Option<&BotMcpLaunchConfig>,
) -> io::Result<()> {
    let Some(mcp) = bot_mcp else {
        return Ok(());
    };
    if mcp.http_servers.is_empty() && mcp.stdio_servers.is_empty() {
        return Ok(());
    }
    let state = state.ok_or(io::ErrorKind::NotFound)?;
    let mut servers = serde_json::Map::new();
    for srv in &mcp.http_servers {
        let mut entry = serde_json::Map::new();
        entry.insert("url".to_owned(), serde_json::json!(srv.url));
        if !srv.bearer_token.is_empty() {
            entry.insert(
                "headers".to_owned(),
                serde_json::json!({
                    "Authorization": format!("Bearer {}", srv.bearer_token)
                }),
            );
        }
        servers.insert(srv.id.clone(), serde_json::Value::Object(entry));
    }
    for srv in &mcp.stdio_servers {
        let Some((prog, args)) = srv.command.split_first() else {
            continue;
        };
        let mut entry = serde_json::Map::new();
        entry.insert("command".to_owned(), serde_json::json!(prog));
        if !args.is_empty() {
            entry.insert("args".to_owned(), serde_json::json!(args));
        }
        if !srv.env.is_empty() {
            let env_map: serde_json::Map<String, serde_json::Value> = srv
                .env
                .iter()
                .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
                .collect();
            entry.insert("env".to_owned(), serde_json::Value::Object(env_map));
        }
        servers.insert(srv.id.clone(), serde_json::Value::Object(entry));
    }
    if servers.is_empty() {
        return Ok(());
    }
    let ext_path = claude::create_pi_mcp_extension(state, session)?;
    let ext_str = ext_path.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "pi mcp extension path is not utf-8",
        )
    })?;
    if !profile.launch.is_empty() {
        profile
            .to_mut()
            .launch
            .splice(1..1, ["--extension".to_owned(), ext_str.to_owned()]);
    }
    let encoded = serde_json::to_vec(&serde_json::Value::Object(servers))?;
    env.retain(|(k, _)| !env_key_eq(k, b"KRILL_PI_MCP_SERVERS"));
    env.push((b"KRILL_PI_MCP_SERVERS".to_vec(), encoded));
    Ok(())
}

/// OWE-712: 새 세션 하나에만 선택 계정을 적용한다. 전역 활성 계정은 바꾸지 않는다.
pub(crate) fn launch_selected_in(
    profile: &Profile,
    permission: Permission,
    session: krill_proto::SessionId,
    state: Option<&Path>,
    selected: Option<&str>,
) -> io::Result<(Launch, Option<String>, Option<LaunchAccount>)> {
    launch_selected_in_with_bot_mcp(profile, permission, session, state, selected, None, None)
}

/// 중간 실패 시 이 세션용 임시 settings·MCP·지침 파일을 자동 정리하는 RAII 가드.
struct SessionFilesGuard<'a> {
    state: Option<&'a Path>,
    session: krill_proto::SessionId,
    armed: bool,
}

impl<'a> SessionFilesGuard<'a> {
    fn new(state: Option<&'a Path>, session: krill_proto::SessionId) -> Self {
        Self {
            state,
            session,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for SessionFilesGuard<'_> {
    fn drop(&mut self) {
        if self.armed
            && let Some(state) = self.state
        {
            claude::discard(state, self.session);
        }
    }
}

/// Bot-aware extension of [`launch_selected_in`] that injects MCP servers, the separated bot home
/// (Claude: settings `additionalDirectories`, no trust prompt), and loopback entries in `NO_PROXY`/`no_proxy`.
pub(crate) fn launch_selected_in_with_bot_mcp(
    profile: &Profile,
    permission: Permission,
    session: krill_proto::SessionId,
    state: Option<&Path>,
    selected: Option<&str>,
    cwd: Option<&Path>,
    bot_mcp: Option<&BotMcpLaunchConfig>,
) -> io::Result<(Launch, Option<String>, Option<LaunchAccount>)> {
    let mut files_guard = SessionFilesGuard::new(state, session);
    let selected = selected
        .map(|id| selected_account(profile, state, id))
        .transpose()?;
    let mut login = Shell::Login.launch();
    let account = apply_account_env(&mut login, profile, state, selected.as_ref());
    if (is(profile, "agy") || is(profile, "antigravity"))
        && let Some(host_home) = trust_home_for_runtime()
        && account.as_ref().is_none_or(|a| {
            a.dir.is_empty()
                || crate::usage::accounts::agy_native::is_host_agy_dir(
                    Path::new(&a.dir),
                    &crate::usage::accounts::host_default_dir(
                        &host_home,
                        krill_proto::usage::ProviderKind::Antigravity,
                    ),
                )
        })
    {
        let launch_env: std::collections::BTreeMap<String, String> = login
            .env
            .iter()
            .filter_map(|(k, v)| {
                Some((
                    std::str::from_utf8(k).ok()?.to_owned(),
                    std::str::from_utf8(v).ok()?.to_owned(),
                ))
            })
            .collect();
        crate::usage::accounts::agy_native::prepare_antigravity_account_for_launch(
            &host_home,
            state,
            &launch_env,
        )
        .map_err(io::Error::other)?;
    }
    if bot_mcp.is_some() {
        merge_loopback_no_proxy(&mut login.env);
    }
    let instructions = bot_mcp
        .and_then(|m| m.instructions.as_deref())
        .filter(|text| !text.trim().is_empty() && takes_bot_instructions(profile));

    if is(profile, "codex") {
        let hooked = codex_hooks(profile, state, &login.env)?;
        let mut effective = hooked.unwrap_or_else(|| profile.clone());
        if let Some(mcp) = bot_mcp {
            let (mcp_args, mcp_env) = codex::mcp_args_and_env(mcp);
            if !mcp_args.is_empty() && !effective.launch.is_empty() {
                effective.launch.splice(1..1, mcp_args);
            }
            for (k, v) in mcp_env {
                login.env.retain(|(ek, _)| ek != &k);
                login.env.push((k, v));
            }
        }
        if let Some(text) = instructions
            && !effective.launch.is_empty()
        {
            let state = state.ok_or(io::ErrorKind::NotFound)?;
            let args = instruction_args(&effective, &mut login.env, state, session, text)?;
            effective.launch.splice(1..1, args);
        }
        let launch = wrap_account(&effective, permission, login, account.as_ref());
        files_guard.disarm();
        return Ok((launch, None, account));
    }

    if is(profile, "claude") {
        let state = state.ok_or(io::ErrorKind::NotFound)?;
        let krill = mk_bin()?;
        let version = claude::probe(profile, &login);
        let settings = claude::Settings::create(state, &krill, session, version.as_deref())?;
        let id = settings.id.clone();
        if let Some(home) = bot_mcp.and_then(|m| m.bot_home.as_deref())
            && cwd.is_none_or(|c| !same_workspace_dir(c, home))
        {
            settings.add_directories(&[home])?;
        }
        let mut launch = settings.launch(profile, permission, login)?;
        if let Some(mcp) = bot_mcp
            && (!mcp.http_servers.is_empty() || !mcp.stdio_servers.is_empty())
        {
            let mcp_path =
                claude::create_mcp_config(state, session, &mcp.http_servers, &mcp.stdio_servers)?;
            launch.argv.extend([
                b"--mcp-config".to_vec(),
                mcp_path.as_os_str().as_bytes().to_vec(),
            ]);
        }
        if let Some(text) = instructions {
            let args = instruction_args(profile, &mut launch.env, state, session, text)?;
            launch.argv.extend(args.into_iter().map(String::into_bytes));
        }
        files_guard.disarm();
        return Ok((launch, Some(id), account));
    }

    let mut profile = std::borrow::Cow::Borrowed(profile);
    if is(&profile, "agy")
        && let Some(home) = bot_mcp.and_then(|m| m.bot_home.as_deref())
        && cwd.is_none_or(|c| !same_workspace_dir(c, home))
        && let Some(home_str) = home.to_str()
        && !profile.launch.is_empty()
    {
        profile
            .to_mut()
            .launch
            .splice(1..1, ["--add-dir".to_owned(), home_str.to_owned()]);
    }
    if let Some(text) = instructions {
        let state = state.ok_or(io::ErrorKind::NotFound)?;
        let args = instruction_args(&profile, &mut login.env, state, session, text)?;
        if !args.is_empty() && !profile.launch.is_empty() {
            profile.to_mut().launch.splice(1..1, args);
        }
    }
    if is_opencode(&profile) {
        prepare_opencode_runtime(
            &mut profile,
            &mut login,
            account.as_ref(),
            bot_mcp,
            instructions.is_some(),
        )?;
    } else if is(&profile, "pi") {
        inject_pi_bot_mcp(&mut profile, &mut login.env, state, session, bot_mcp)?;
    }
    let profile = profile.as_ref();

    if let Some(mcp) = bot_mcp {
        for srv in &mcp.stdio_servers {
            for (k, v) in &srv.env {
                login.env.retain(|(ek, _)| ek.as_slice() != k.as_bytes());
                login
                    .env
                    .push((k.as_bytes().to_vec(), v.as_bytes().to_vec()));
            }
        }
    }
    let launch = wrap_account(profile, permission, login, account.as_ref());
    files_guard.disarm();
    Ok((launch, None, account))
}

/// 각 에이전트가 봇 지침을 시스템 프롬프트로 받는 인자(프로그램 바로 뒤에 넣는다)와 env.
fn instruction_args(
    profile: &Profile,
    env: &mut Vec<(Vec<u8>, Vec<u8>)>,
    state: &Path,
    session: krill_proto::SessionId,
    text: &str,
) -> io::Result<Vec<String>> {
    let path_text = |p: &Path| {
        p.to_str()
            .map(ToOwned::to_owned)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "state path is not utf-8"))
    };
    if is(profile, "claude") {
        let file = claude::create_instructions_file(state, session, text)?;
        return Ok(vec![
            "--append-system-prompt-file".to_owned(),
            path_text(&file)?,
        ]);
    }
    if is(profile, "codex") {
        // TOML 기본 문자열: JSON 문자열 이스케이프는 TOML에서도 그대로 유효하다.
        let value = serde_json::to_string(text).map_err(io::Error::other)?;
        return Ok(vec![
            "-c".to_owned(),
            format!("developer_instructions={value}"),
        ]);
    }
    if is(profile, "pi") {
        let file = claude::create_instructions_file(state, session, text)?;
        return Ok(vec!["--append-system-prompt".to_owned(), path_text(&file)?]);
    }
    if is(profile, "omp") {
        let file = claude::create_instructions_file(state, session, text)?;
        return Ok(vec![format!(
            "--append-system-prompt={}",
            path_text(&file)?
        )]);
    }
    if is(profile, "agy") {
        // Antigravity CLI는 시스템 프롬프트 인자가 없고, 작업 폴더와 `--add-dir` 폴더의 AGENTS.md를 규칙으로 읽는다.
        let dir = claude::create_instructions_dir(state, session)?;
        claude::write_new_0600(&dir.join("AGENTS.md"), text.as_bytes())?;
        return Ok(vec!["--add-dir".to_owned(), path_text(&dir)?]);
    }
    if is_opencode(profile) {
        // OpenCode 2.x는 설정의 instructions를 읽지 않고 설정 폴더의 AGENTS.md만 읽는다. 사용자 설정 폴더의
        // 항목을 링크한 전용 폴더에 사용자 AGENTS.md + 지침을 둔다(Orca `opencode-instructions-config-dir`).
        let source = opencode_config_dir(profile, env);
        let dir = claude::create_instructions_dir(state, session)?;
        let own = std::fs::read_to_string(source.join("AGENTS.md")).ok();
        let combined = [own.as_deref().map(str::trim), Some(text)]
            .into_iter()
            .flatten()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        claude::write_new_0600(&dir.join("AGENTS.md"), format!("{combined}\n").as_bytes())?;
        if let Ok(entries) = std::fs::read_dir(&source) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if name == "AGENTS.md" {
                    continue;
                }
                #[cfg(unix)]
                std::os::unix::fs::symlink(entry.path(), dir.join(&name)).ok();
                #[cfg(windows)]
                {
                    let target = entry.path();
                    if target.is_dir() {
                        std::os::windows::fs::symlink_dir(&target, dir.join(&name)).ok();
                    } else {
                        std::fs::hard_link(&target, dir.join(&name)).ok();
                    }
                }
            }
        }
        env.retain(|(k, _)| {
            !k.eq_ignore_ascii_case(b"OPENCODE_CONFIG_DIR")
                && !k.eq_ignore_ascii_case(b"KRILL_OPENCODE_INSTRUCTIONS_DIR")
        });
        // Preflight/Windows account isolation strips inherited OPENCODE_CONFIG_DIR; pass the
        // Krill-generated bot instructions dir through an explicit marker so it is restored only
        // for the agent subshell and never leaks into the fallback login shell (DC-24).
        env.push((
            b"KRILL_OPENCODE_INSTRUCTIONS_DIR".to_vec(),
            dir.as_os_str().as_bytes().to_vec(),
        ));
        return Ok(Vec::new());
    }
    Ok(Vec::new())
}

/// 이 실행이 Krill 없이 읽을 `OpenCode` 설정 폴더: `OPENCODE_CONFIG_DIR`, 아니면 XDG 폴더.
fn opencode_config_dir(profile: &Profile, env: &[(Vec<u8>, Vec<u8>)]) -> PathBuf {
    let var = |key: &str| {
        profile
            .env
            .get(key)
            .cloned()
            .or_else(|| {
                env.iter()
                    .rev()
                    .find(|(k, _)| k.as_slice() == key.as_bytes())
                    .and_then(|(_, v)| std::str::from_utf8(v).ok().map(ToOwned::to_owned))
            })
            .or_else(|| std::env::var(key).ok())
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    if let Some(dir) = var("OPENCODE_CONFIG_DIR") {
        return PathBuf::from(dir);
    }
    let base = var("XDG_CONFIG_HOME").map_or_else(
        || {
            krill_proto::os::home_dir()
                .unwrap_or_default()
                .join(".config")
        },
        PathBuf::from,
    );
    base.join("opencode")
}

fn merge_loopback_no_proxy(env: &mut Vec<(Vec<u8>, Vec<u8>)>) {
    let mut parts: Vec<String> = Vec::new();
    for (k, v) in env.iter() {
        if (k.as_slice() == b"NO_PROXY" || k.as_slice() == b"no_proxy")
            && let Ok(text) = std::str::from_utf8(v)
        {
            for item in text.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                if !parts.iter().any(|existing| existing == item) {
                    parts.push(item.to_owned());
                }
            }
        }
    }
    for required in ["127.0.0.1", "localhost", "::1"] {
        if !parts.iter().any(|existing| existing == required) {
            parts.push(required.to_owned());
        }
    }
    let merged = parts.join(",").into_bytes();
    env.retain(|(k, _)| k.as_slice() != b"NO_PROXY" && k.as_slice() != b"no_proxy");
    env.push((b"NO_PROXY".to_vec(), merged.clone()));
    env.push((b"no_proxy".to_vec(), merged));
}

pub(crate) fn same_workspace_dir(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

/// 재개에 쓸 계정(OWE-699). 요청이 계정을 지정하면(다른 계정으로 이어가기) 그 계정을 검증해 쓰고,
/// 아니면 실행 당시 계정([`resume_account`])이다.
pub(crate) fn resume_target(
    profile: &Profile,
    state: Option<&Path>,
    requested: Option<&str>,
    recorded: Option<&LaunchAccount>,
    session_id: Option<&str>,
) -> io::Result<Option<LaunchAccount>> {
    match requested {
        Some(id) => selected_account(profile, state, id).map(Some),
        None => Ok(resume_account(profile, state, recorded, session_id)),
    }
}

/// 선택한 계정의 프로바이더·실행 경로를 검증한다(Orca 미지원 경로는 거부).
fn selected_account(
    profile: &Profile,
    state: Option<&Path>,
    id: &str,
) -> io::Result<LaunchAccount> {
    let provider = profile
        .program()
        .and_then(|p| Path::new(p).file_name())
        .and_then(|p| p.to_str())
        .and_then(ProviderKind::parse)
        .ok_or(io::ErrorKind::InvalidInput)?;
    let home = accounts::default_home();
    if provider == ProviderKind::Antigravity
        && crate::usage::accounts::agy_native::vault_has_account(&home, state, id)
    {
        crate::usage::accounts::agy_native::handle_op(
            &home,
            state,
            &krill_proto::usage::AntigravityAccountOp::Select {
                account_id: id.to_owned(),
            },
        )
        .map_err(io::Error::other)?;
        return Ok(LaunchAccount {
            id: id.to_owned(),
            env_key: provider.env_var().into(),
            dir: String::new(),
        });
    }
    let snap = accounts::refresh_accounts(&home, state);
    let host_agy = accounts::host_default_dir(&home, ProviderKind::Antigravity);
    let a = snap
        .accounts
        .iter()
        .find(|a| a.provider == provider && a.id == id)
        .filter(|a| {
            a.host_default || (!a.profile_dir.is_empty() && Path::new(&a.profile_dir).is_dir())
        })
        .ok_or(io::ErrorKind::NotFound)?;
    let use_host_native = a.host_default
        || (provider == ProviderKind::Antigravity && Path::new(&a.profile_dir) == host_agy);
    Ok(LaunchAccount {
        id: a.id.clone(),
        env_key: provider.env_var().into(),
        dir: if use_host_native {
            String::new()
        } else {
            a.profile_dir.clone()
        },
    })
}

/// 이전 에이전트 세션의 대화를 이어받는 실행 argv·env를 만든다(MK-052).
///
/// - Claude: 새 세션별 `--settings`를 만들고 `--resume [<session_id>]`로 이어받는다.
/// - Codex: 완료된 receipt의 `-c` hook과 권한 인자를 유지하고 `resume [<session_id>]`로 이어받는다.
/// - Antigravity(`agy`): `<session_id>`가 있으면 `--conversation <session_id>`, 없으면 `-c`로 이어받는다.
/// - 그 밖의 프로필: 같은 프로필·권한으로 새로 띄운다.
///
/// `account`가 있으면 그 계정 프로필로, 없으면 지금 활성 계정으로 띄운다([`resume_account`], OWE-698).
pub(crate) fn resume_in(
    profile: &Profile,
    permission: Permission,
    session: krill_proto::SessionId,
    state: Option<&Path>,
    session_id: Option<&str>,
    account: Option<&LaunchAccount>,
) -> io::Result<(Launch, Option<String>, Option<LaunchAccount>)> {
    resume_in_with_bot_instructions(
        profile, permission, session, state, session_id, account, None,
    )
}

/// [`resume_in`]에 봇 지침을 다시 붙인다. 지침은 대화 기록이 아니라 시스템 프롬프트에 있어서
/// 재개(holder까지 죽은 뒤 cold resume 등) 때 다시 넘기지 않으면 봇 정체성을 잃는다.
/// `login.env` 구성 이후에 `instruction_args`를 호출해 로그인 셸/프로필의 `OPENCODE_CONFIG_DIR`·
/// `XDG_CONFIG_HOME`을 그대로 읽도록 한다.
pub(crate) fn resume_in_with_bot_instructions(
    profile: &Profile,
    permission: Permission,
    session: krill_proto::SessionId,
    state: Option<&Path>,
    session_id: Option<&str>,
    account: Option<&LaunchAccount>,
    instructions: Option<&str>,
) -> io::Result<(Launch, Option<String>, Option<LaunchAccount>)> {
    resume_in_with_bot_mcp(
        profile,
        permission,
        session,
        state,
        session_id,
        account,
        None,
        None,
        instructions,
    )
}

/// Bot-aware extension of [`resume_in`] that preserves MCP servers, bot home directories,
/// loopback `NO_PROXY`, and system-prompt instructions across all providers on resume/switch.
#[expect(clippy::too_many_arguments, reason = "bot resume launch configuration")]
pub(crate) fn resume_in_with_bot_mcp(
    profile: &Profile,
    permission: Permission,
    session: krill_proto::SessionId,
    state: Option<&Path>,
    session_id: Option<&str>,
    account: Option<&LaunchAccount>,
    cwd: Option<&Path>,
    bot_mcp: Option<&BotMcpLaunchConfig>,
    instructions: Option<&str>,
) -> io::Result<(Launch, Option<String>, Option<LaunchAccount>)> {
    if session_id.is_some_and(|id| !control::valid_session_id(id)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid agent session id",
        ));
    }
    let mut files_guard = SessionFilesGuard::new(state, session);
    let mut login = Shell::Login.launch();
    let account = apply_account_env(&mut login, profile, state, account);
    if (is(profile, "agy") || is(profile, "antigravity"))
        && let Some(host_home) = trust_home_for_runtime()
        && account.as_ref().is_none_or(|a| {
            a.dir.is_empty()
                || crate::usage::accounts::agy_native::is_host_agy_dir(
                    Path::new(&a.dir),
                    &crate::usage::accounts::host_default_dir(
                        &host_home,
                        krill_proto::usage::ProviderKind::Antigravity,
                    ),
                )
        })
    {
        let launch_env: std::collections::BTreeMap<String, String> = login
            .env
            .iter()
            .filter_map(|(k, v)| {
                Some((
                    std::str::from_utf8(k).ok()?.to_owned(),
                    std::str::from_utf8(v).ok()?.to_owned(),
                ))
            })
            .collect();
        crate::usage::accounts::agy_native::prepare_antigravity_account_for_launch(
            &host_home,
            state,
            &launch_env,
        )
        .map_err(io::Error::other)?;
    }
    if bot_mcp.is_some() {
        merge_loopback_no_proxy(&mut login.env);
    }
    let instructions = instructions
        .or_else(|| bot_mcp.and_then(|m| m.instructions.as_deref()))
        .filter(|text| !text.trim().is_empty() && takes_bot_instructions(profile));
    let kept_id = session_id.filter(|s| !s.is_empty()).map(str::to_owned);

    if is(profile, "codex") {
        let hooked = codex_hooks(profile, state, &login.env)?;
        let mut effective = hooked.unwrap_or_else(|| profile.clone());
        if let Some(mcp) = bot_mcp {
            let (mcp_args, mcp_env) = codex::mcp_args_and_env(mcp);
            if !mcp_args.is_empty() && !effective.launch.is_empty() {
                effective.launch.splice(1..1, mcp_args);
            }
            for (k, v) in mcp_env {
                login.env.retain(|(ek, _)| ek != &k);
                login.env.push((k, v));
            }
        }
        if let Some(text) = instructions
            && !effective.launch.is_empty()
        {
            let state_dir = state.ok_or(io::ErrorKind::NotFound)?;
            let args = instruction_args(&effective, &mut login.env, state_dir, session, text)?;
            effective.launch.splice(1..1, args);
        }
        let mut launch = wrap_account(&effective, permission, login, account.as_ref());
        launch.argv.push(b"resume".to_vec());
        if let Some(id) = &kept_id {
            launch.argv.push(id.as_bytes().to_vec());
        } else {
            // DAEMON-4: bare `codex resume` opens an interactive picker TUI that stalls bot/chat
            // resumes; `--last` resumes the most recent conversation in this cwd non-interactively.
            launch.argv.push(b"--last".to_vec());
        }
        files_guard.disarm();
        return Ok((launch, kept_id, account));
    }
    if is(profile, "claude") {
        let state = state.ok_or(io::ErrorKind::NotFound)?;
        let krill = mk_bin()?;
        let version = claude::probe(profile, &login);
        let settings =
            claude::Settings::create_for_resume(state, &krill, session, version.as_deref())?;
        if let Some(home) = bot_mcp.and_then(|m| m.bot_home.as_deref())
            && cwd.is_none_or(|c| !same_workspace_dir(c, home))
        {
            settings.add_directories(&[home])?;
        }
        let mut effective = std::borrow::Cow::Borrowed(profile);
        if let Some(mcp) = bot_mcp
            && (!mcp.http_servers.is_empty() || !mcp.stdio_servers.is_empty())
            && !effective.launch.is_empty()
        {
            let mcp_path =
                claude::create_mcp_config(state, session, &mcp.http_servers, &mcp.stdio_servers)?;
            let mcp_str = mcp_path.to_str().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "mcp config path is not utf-8")
            })?;
            effective
                .to_mut()
                .launch
                .splice(1..1, ["--mcp-config".to_owned(), mcp_str.to_owned()]);
        }
        if let Some(text) = instructions
            && !effective.launch.is_empty()
        {
            let args = instruction_args(&effective, &mut login.env, state, session, text)?;
            if !args.is_empty() {
                effective.to_mut().launch.splice(1..1, args);
            }
        }
        let launch = settings.resume(effective.as_ref(), permission, login, kept_id.as_deref())?;
        files_guard.disarm();
        return Ok((launch, kept_id, account));
    }

    let mut effective_profile = std::borrow::Cow::Borrowed(profile);
    if (is(&effective_profile, "agy") || is(&effective_profile, "antigravity"))
        && let Some(home) = bot_mcp.and_then(|m| m.bot_home.as_deref())
        && cwd.is_none_or(|c| !same_workspace_dir(c, home))
        && let Some(home_str) = home.to_str()
        && !effective_profile.launch.is_empty()
    {
        effective_profile
            .to_mut()
            .launch
            .splice(1..1, ["--add-dir".to_owned(), home_str.to_owned()]);
    }
    if let Some(text) = instructions {
        let state_dir = state.ok_or(io::ErrorKind::NotFound)?;
        let args = instruction_args(&effective_profile, &mut login.env, state_dir, session, text)?;
        if !args.is_empty() && !effective_profile.launch.is_empty() {
            effective_profile.to_mut().launch.splice(1..1, args);
        }
    }
    if is_opencode(&effective_profile) {
        prepare_opencode_runtime(
            &mut effective_profile,
            &mut login,
            account.as_ref(),
            bot_mcp,
            instructions.is_some(),
        )?;
    } else if is(&effective_profile, "pi") {
        inject_pi_bot_mcp(
            &mut effective_profile,
            &mut login.env,
            state,
            session,
            bot_mcp,
        )?;
    }
    let profile = effective_profile.as_ref();
    if let Some(mcp) = bot_mcp {
        for srv in &mcp.stdio_servers {
            for (k, v) in &srv.env {
                login.env.retain(|(ek, _)| ek.as_slice() != k.as_bytes());
                login
                    .env
                    .push((k.as_bytes().to_vec(), v.as_bytes().to_vec()));
            }
        }
    }
    if is(profile, "agy") || is(profile, "antigravity") {
        let mut launch = wrap_account(profile, permission, login, account.as_ref());
        if let Some(id) = &kept_id {
            launch.argv.push(b"--conversation".to_vec());
            launch.argv.push(id.as_bytes().to_vec());
        } else {
            launch.argv.push(b"-c".to_vec());
        }
        files_guard.disarm();
        return Ok((launch, kept_id, account));
    }
    if is_opencode(profile) {
        let mut launch = wrap_account(profile, permission, login, account.as_ref());
        if let Some(id) = &kept_id {
            launch.argv.push(b"--session".to_vec());
            launch.argv.push(id.as_bytes().to_vec());
        } else {
            launch.argv.push(b"--continue".to_vec());
        }
        files_guard.disarm();
        return Ok((launch, kept_id, account));
    }
    if is(profile, "pi") {
        let mut launch = wrap_account(profile, permission, login, account.as_ref());
        if let Some(id) = &kept_id {
            launch.argv.push(b"--session".to_vec());
            launch.argv.push(id.as_bytes().to_vec());
        } else {
            launch.argv.push(b"--continue".to_vec());
        }
        files_guard.disarm();
        return Ok((launch, kept_id, account));
    }
    let launch = wrap_account(profile, permission, login, account.as_ref());
    files_guard.disarm();
    Ok((launch, kept_id, account))
}

/// 실행 중이거나 기록이 남은 에이전트 세션의 대화를 포크해 새 세션으로 띄우는 실행 argv·env를 만든다(OWE-736, MK-182).
///
/// - Claude: 새 세션별 `--settings`를 만들고 `--resume=<session_id> --fork-session`(ID가 없으면 `--continue --fork-session`)으로 포크한다.
/// - Codex: 완료된 receipt의 `-c` hook과 권한 인자를 유지하고 `fork <session_id>`(ID가 없으면 `fork --last`)로 포크한다.
/// - 그 밖의 프로필: 같은 프로필·권한·계정으로 새 세션을 띄운다.
pub(crate) fn fork_in(
    profile: &Profile,
    permission: Permission,
    session: krill_proto::SessionId,
    state: Option<&Path>,
    session_id: Option<&str>,
    account: Option<&LaunchAccount>,
) -> io::Result<(Launch, Option<String>, Option<LaunchAccount>)> {
    if session_id.is_some_and(|id| !control::valid_session_id(id)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid agent session id",
        ));
    }
    let mut files_guard = SessionFilesGuard::new(state, session);
    let mut login = Shell::Login.launch();
    let account = apply_account_env(&mut login, profile, state, account);
    let kept_id = session_id.filter(|s| !s.is_empty()).map(str::to_owned);
    if is(profile, "codex") {
        let hooked = codex_hooks(profile, state, &login.env)?;
        let profile = hooked.as_ref().unwrap_or(profile);
        let mut launch = wrap_account(profile, permission, login, account.as_ref());
        launch.argv.push(b"fork".to_vec());
        if let Some(id) = &kept_id {
            launch.argv.push(id.as_bytes().to_vec());
        } else {
            launch.argv.push(b"--last".to_vec());
        }
        files_guard.disarm();
        return Ok((launch, None, account));
    }
    if is(profile, "claude") {
        let state = state.ok_or(io::ErrorKind::NotFound)?;
        let krill = mk_bin()?;
        let version = claude::probe(profile, &login);
        let settings =
            claude::Settings::create_for_fork(state, &krill, session, version.as_deref())?;
        let launch = settings.fork(profile, permission, login, kept_id.as_deref())?;
        files_guard.disarm();
        return Ok((launch, None, account));
    }
    if is(profile, "pi")
        && let Some(id) = &kept_id
    {
        let mut launch = wrap_account(profile, permission, login, account.as_ref());
        launch.argv.push(b"--fork".to_vec());
        launch.argv.push(id.as_bytes().to_vec());
        files_guard.disarm();
        return Ok((launch, None, account));
    }
    let launch = wrap_account(profile, permission, login, account.as_ref());
    files_guard.disarm();
    Ok((launch, None, account))
}

/// 재개·휴면 깨우기에 쓸 계정(OWE-698, OWE-753). 기록된 계정은 프로필 폴더가 남아 있으면 그대로 쓴다(계정을
/// 바꾼 뒤에도 원래 프로필로 이어 간다). 폴더가 없거나 구 기록이면 대화가 실제로 든 프로필(K-13
/// `profile_dir_for_vault_target_in`)을 찾고, 그래도 없으면 `None`(지금 활성 계정)이다.
pub(crate) fn resume_account(
    profile: &Profile,
    state: Option<&Path>,
    recorded: Option<&LaunchAccount>,
    session_id: Option<&str>,
) -> Option<LaunchAccount> {
    resume_account_in(
        &accounts::default_home(),
        profile,
        state,
        recorded,
        session_id,
    )
}

pub(crate) fn resume_account_in(
    home: &Path,
    profile: &Profile,
    state: Option<&Path>,
    recorded: Option<&LaunchAccount>,
    session_id: Option<&str>,
) -> Option<LaunchAccount> {
    use krill_proto::agent_history::{VaultAgent, VaultTarget};
    let program = krill_proto::agent::executable_id(profile.program()?);
    let provider = ProviderKind::parse(program)?;
    let file = accounts::load_file(home, state);
    // 프로필의 프로그램이 바뀌었으면(다른 프로바이더) 기록을 쓰지 않는다.
    if let Some(account) = recorded.filter(|a| {
        (a.env_key == provider.env_var()
            || (provider == ProviderKind::Antigravity && a.env_key.is_empty()))
            && (a.dir.is_empty() || Path::new(&a.dir).is_dir())
    }) {
        let mut account = account.clone();
        if account.id.is_empty() {
            account.id = account_id_in(home, &file, provider, &account.dir);
        }
        return Some(account);
    }
    let agent = match provider {
        ProviderKind::Claude => VaultAgent::Claude,
        ProviderKind::Codex => VaultAgent::Codex,
        ProviderKind::Antigravity => VaultAgent::Agy,
        ProviderKind::OpenCode => VaultAgent::OpenCode,
        ProviderKind::Gemini => return None,
    };
    let id = session_id.filter(|id| control::valid_session_id(id))?;
    let key = provider.env_var();
    let inherited = (provider != ProviderKind::Antigravity)
        .then(|| std::env::var_os(key))
        .flatten()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let host = inherited
        .clone()
        .unwrap_or_else(|| accounts::host_default_dir(home, provider));
    let target = VaultTarget {
        agent,
        id: id.to_owned(),
        cwd: String::new(),
        modified: 0,
    };
    let dir = crate::agent_history::vault::profile_dir_for_vault_target_in(
        &file,
        &target,
        Some(&host),
        state,
    )?;
    // 기본 프로필이면 새 실행처럼 env를 덮어쓰지 않는다.
    let dir = if inherited.is_none() && dir == host {
        String::new()
    } else {
        dir.into_os_string().into_string().ok()?
    };
    Some(keep_active_when_shared(
        home,
        state,
        provider,
        LaunchAccount {
            id: account_id_in(home, &file, provider, &dir),
            env_key: key.to_owned(),
            dir,
        },
    ))
}

/// 저장된 실행 기록(`account` → `transcript_path` → `session_id` 볼트 탐색)에서 세션이 속한 계정을 찾는다.
pub(crate) fn account_for_stored_in(
    home: &Path,
    profile: &Profile,
    state: Option<&Path>,
    stored: &control::StoredLaunch,
) -> Option<LaunchAccount> {
    let program = krill_proto::agent::executable_id(profile.program()?);
    let provider = ProviderKind::parse(program)?;
    let file = accounts::load_file(home, state);
    if let Some(account) = stored.account.as_ref().filter(|a| {
        (a.env_key == provider.env_var()
            || (provider == ProviderKind::Antigravity && a.env_key.is_empty()))
            && (a.dir.is_empty() || Path::new(&a.dir).is_dir())
    }) {
        let mut account = account.clone();
        if account.id.is_empty() {
            account.id = account_id_in(home, &file, provider, &account.dir);
        }
        return Some(account);
    }
    if let Some(path) = stored.transcript_path.as_deref().filter(|p| !p.is_empty()) {
        let transcript = Path::new(path);
        let transcript_canon = transcript.canonicalize().ok();
        let sub = match provider {
            ProviderKind::Codex => Some("sessions"),
            ProviderKind::Claude => Some("projects"),
            _ => None,
        };
        for a in &file.accounts {
            if ProviderKind::parse(&a.provider) != Some(provider) {
                continue;
            }
            let cfg = a.config_dir();
            if cfg.as_os_str().is_empty() {
                continue;
            }
            let resolved = if provider == ProviderKind::Codex {
                accounts::resolve_codex_dir(home, &a.id, cfg)
            } else {
                cfg.to_path_buf()
            };
            let canon_match = transcript_canon.as_ref().is_some_and(|tc| {
                resolved.canonicalize().is_ok_and(|rc| tc.starts_with(&rc))
                    || cfg.canonicalize().is_ok_and(|cc| tc.starts_with(&cc))
                    || sub.is_some_and(|s| {
                        resolved
                            .join(s)
                            .canonicalize()
                            .is_ok_and(|sc| tc.starts_with(&sc))
                            || cfg
                                .join(s)
                                .canonicalize()
                                .is_ok_and(|sc| tc.starts_with(&sc))
                    })
            });
            if transcript.starts_with(&resolved) || transcript.starts_with(cfg) || canon_match {
                return Some(keep_active_when_shared(
                    home,
                    state,
                    provider,
                    LaunchAccount {
                        id: a.id.clone(),
                        env_key: provider.env_var().to_owned(),
                        dir: resolved.to_string_lossy().into_owned(),
                    },
                ));
            }
        }
        let host = accounts::host_default_dir(home, provider);
        let host_canon_match = transcript_canon.as_ref().is_some_and(|tc| {
            host.canonicalize().is_ok_and(|hc| tc.starts_with(&hc))
                || sub.is_some_and(|s| {
                    host.join(s)
                        .canonicalize()
                        .is_ok_and(|sc| tc.starts_with(&sc))
                })
        });
        if !host.as_os_str().is_empty() && (transcript.starts_with(&host) || host_canon_match) {
            return Some(keep_active_when_shared(
                home,
                state,
                provider,
                LaunchAccount {
                    id: accounts::host_default_id(provider),
                    env_key: provider.env_var().to_owned(),
                    dir: String::new(),
                },
            ));
        }
    }
    resume_account_in(
        home,
        profile,
        state,
        stored.account.as_ref(),
        stored.session_id.as_deref(),
    )
}

/// 대화 저장소를 공유하는 Claude 계정은 어느 쪽으로든 재개된다. 사용자가 고른 활성 계정을 유지한다.
fn keep_active_when_shared(
    home: &Path,
    state: Option<&Path>,
    provider: ProviderKind,
    found: LaunchAccount,
) -> LaunchAccount {
    if provider != ProviderKind::Claude {
        return found;
    }
    let history = |dir: &str| {
        let root = if dir.is_empty() {
            accounts::host_default_dir(home, provider)
        } else {
            PathBuf::from(dir)
        };
        root.join("projects").canonicalize().ok()
    };
    match active_account_in(home, state, provider.as_str()) {
        Some(active)
            if history(&active.dir).is_some() && history(&active.dir) == history(&found.dir) =>
        {
            active
        }
        _ => found,
    }
}

/// 지금 활성 계정. 호스트 기본이면 `dir`이 빈 기록이라 이후 계정을 바꿔도 재개는 기본 프로필로 간다.
fn active_account(state: Option<&Path>, program: &str) -> Option<LaunchAccount> {
    active_account_in(&accounts::default_home(), state, program)
}

fn active_account_in(home: &Path, state: Option<&Path>, program: &str) -> Option<LaunchAccount> {
    let provider = ProviderKind::parse(program)?;
    let (id, dir) = if provider == ProviderKind::Antigravity {
        if let Some(active_id) =
            crate::usage::accounts::agy_native::active_account_for_launch(home, state)
        {
            (active_id, String::new())
        } else {
            (accounts::host_default_id(provider), String::new())
        }
    } else {
        match accounts::active_account_info(home, state, program) {
            Some((_, active)) => (active.id, active.profile_dir),
            None => (accounts::host_default_id(provider), String::new()),
        }
    };
    Some(LaunchAccount {
        id,
        env_key: provider.env_var().to_owned(),
        dir,
    })
}

/// `accounts.toml`에서 프로필 폴더로 계정 id를 찾는다. 기본 프로필은 호스트 id, 없으면 빈 값.
fn account_id_in(
    home: &Path,
    file: &accounts::AccountsFile,
    provider: ProviderKind,
    dir: &str,
) -> String {
    if dir.is_empty() {
        return accounts::host_default_id(provider);
    }
    file.accounts
        .iter()
        .find(|a| {
            if ProviderKind::parse(&a.provider) != Some(provider) {
                return false;
            }
            let cfg = a.config_dir();
            if cfg == Path::new(dir) {
                return true;
            }
            provider == ProviderKind::Codex
                && accounts::resolve_codex_dir(home, &a.id, cfg) == Path::new(dir)
        })
        .map(|a| a.id.clone())
        .unwrap_or_default()
}

/// 워크스페이스 신뢰 프리셋이 상태 디렉터리에서 명시적으로 활성화됐는지 확인한다(기본값 `false`, OWE-737).
pub(crate) fn is_trust_preset_enabled_in(state_dir: Option<&Path>) -> bool {
    krill_proto::git::is_workspace_trust_preset_enabled(state_dir)
}

/// Returns `true` when `cwd` is a Krill-owned bot home directory under `<state_dir>/bots/<slug>`.
fn is_krill_managed_bot_home(state_dir: Option<&Path>, cwd: &Path) -> bool {
    let Some(state) = state_dir else {
        return false;
    };
    let bots_dir = state.join("bots");
    let norm_bots = std::fs::canonicalize(&bots_dir).unwrap_or(bots_dir);
    let norm_cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    norm_cwd != norm_bots && norm_cwd.starts_with(&norm_bots)
}

/// Ensures Krill's async Antigravity (`agy`) hook bundle is installed in `<target_home>/.gemini/config/hooks.json`
/// when missing or outdated (`DAEMON-7`). Existing user hooks in the same file are preserved.
/// Skipped on Windows: `agy`'s hook shell is POSIX-only (`/bin/sh -c`) and fail-closed `PreToolUse`
/// would break `agy` globally on Windows (matching `hook_install::Plan`).
pub(crate) fn ensure_agy_hooks_installed_in(
    target_home: &Path,
    krill_exe: &Path,
) -> io::Result<bool> {
    if cfg!(windows) || target_home.as_os_str().is_empty() || krill_exe.as_os_str().is_empty() {
        return Ok(false);
    }
    let Some(command) =
        krill_proto::agent::hooks::command(krill_exe, krill_proto::agent::hooks::Agent::Agy)
    else {
        return Ok(false);
    };
    let _guard = crate::session::lock(&TRUST_LOCK);
    let target = target_home.join(".gemini/config/hooks.json");
    let orig_bytes = read_trust_file_snapshot(&target)?;
    let orig_str = match orig_bytes.as_deref() {
        Some(b) if !b.iter().all(u8::is_ascii_whitespace) => {
            Some(std::str::from_utf8(b).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "hooks.json is not utf-8")
            })?)
        }
        _ => None,
    };
    if let Some(text) = orig_str
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(text)
        && let Some(krill_bundle) = val.as_object().and_then(|o| o.get("krill"))
        && krill_bundle
            .to_string()
            .contains(krill_proto::agent::hooks::AGY_ASYNC_HOOK_MARKER)
    {
        return Ok(false);
    }
    let next = krill_proto::agent::hooks::install_agent_json(
        orig_str,
        krill_proto::agent::hooks::Agent::Agy,
        &command,
    )?;
    write_trust_file_cas(&target, orig_bytes.as_deref(), next.as_bytes(), None)
}

/// 에이전트 실행 전에 작업 디렉터리를 각 CLI의 로컬 trust 설정에 사전 등록해 첫 실행 trust
/// 대화상자로 워커가 멈추지 않게 한다. Antigravity CLI(`agy`)와 Krill 소유 봇 홈 디렉터리
/// (`<state_dir>/bots/<slug>/`)는 항상 사전 신뢰하고(OWE-706, `DAEMON-1`),
/// 외부 사용자 워크스페이스의 Claude·Codex·Cursor는 사용자 동의(설정 토글
/// `workspace-trust-preset.enabled`, 기본 꺼짐)가 켜져 있을 때만 등록한다(OWE-737).
///
/// 참고: `.ref/orca/src/main/providers/claude.ts`, `codex.ts`, `cursor.ts`
/// (Copyright (c) 2026 Lovecast Inc., MIT License, `.ref/orca/LICENSE`).
#[cfg(all(test, unix))]
pub(crate) fn pre_trust_workspace(profile: &Profile, cwd: &[u8], account: Option<&LaunchAccount>) {
    pre_trust_workspace_with_state(
        profile,
        cwd,
        account,
        krill_proto::daemon::state_dir().as_deref(),
        false,
    );
}

/// Explicit-state variant of [`pre_trust_workspace`] used by [`crate::registry::Registry`] so
/// bot home directories (`<state_dir>/bots/<slug>/`) are unconditionally pre-trusted for
/// `claude`, `codex`, `cursor`, and `agy` while external workspaces remain consent-gated (`DAEMON-1`).
pub(crate) fn pre_trust_workspace_with_state(
    profile: &Profile,
    cwd: &[u8],
    account: Option<&LaunchAccount>,
    state_dir: Option<&Path>,
    is_bot_home: bool,
) {
    let host_home = trust_home_for_runtime();
    let krill_exe = if host_home.is_some() {
        mk_bin().ok()
    } else {
        None
    };
    let _ = pre_trust_workspace_for_home(
        host_home.as_deref(),
        krill_exe.as_deref(),
        profile,
        cwd,
        account,
        state_dir,
        is_bot_home,
    );
}

pub(crate) fn pre_trust_workspace_for_home(
    host_home: Option<&Path>,
    krill_exe: Option<&Path>,
    profile: &Profile,
    cwd: &[u8],
    account: Option<&LaunchAccount>,
    state_dir: Option<&Path>,
    is_bot_home: bool,
) -> bool {
    let agy = is(profile, "agy") || is(profile, "antigravity");
    let claude = is(profile, "claude");
    let codex = is(profile, "codex");
    let cursor = is(profile, "cursor") || is(profile, "cursor-agent");
    if !agy && !claude && !codex && !cursor {
        return false;
    }
    let account_dir = account
        .filter(|account| !account.dir.is_empty())
        .map(|account| PathBuf::from(&account.dir));
    let path = if cwd.is_empty() {
        match std::env::current_dir() {
            Ok(p) => p,
            Err(_) => return false,
        }
    } else {
        PathBuf::from(std::ffi::OsStr::from_bytes(cwd))
    };
    let effective_bot_home = is_bot_home || is_krill_managed_bot_home(state_dir, &path);
    if !agy && !effective_bot_home && !is_trust_preset_enabled_in(state_dir) {
        return false;
    }
    if agy {
        if effective_bot_home && let Some(exe) = krill_exe {
            if let Some(home) = host_home {
                ensure_agy_hooks_installed_in(home, exe).ok();
            }
            if let Some(acc_home) = account_dir.as_deref() {
                ensure_agy_hooks_installed_in(acc_home, exe).ok();
            }
        }
        if let (Some(home), Some(acc_home)) = (host_home, account_dir.as_deref()) {
            sync_agy_profile_hooks_in(home, acc_home).ok();
        }
        if let Some(acc_home) = account_dir.as_deref() {
            pre_trust_workspace_in(acc_home, &path).ok();
        }
        if let Some(home) = host_home {
            pre_trust_workspace_in(home, &path).ok();
        }
        return host_home.is_some() || account_dir.is_some();
    }
    let Some(home) = host_home else {
        return false;
    };
    // 계정 프로필 폴더(CLAUDE_CONFIG_DIR·CODEX_HOME) → 프로필 env → 프로세스 env 순.
    let config_dir = |key: &str| {
        account_dir
            .clone()
            .or_else(|| {
                profile
                    .env
                    .get(key)
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
            })
            .or_else(|| {
                std::env::var_os(key)
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
            })
    };
    if claude {
        pre_trust_claude_in(home, config_dir("CLAUDE_CONFIG_DIR").as_deref(), &path).ok();
    } else if codex {
        pre_trust_codex_in(home, config_dir("CODEX_HOME").as_deref(), &path).ok();
    } else {
        pre_trust_cursor_in(home, &path).ok();
    }
    true
}

/// 새 워크트리 생성 시 동의 플래그가 켜져 있으면 Claude·Codex·Cursor·Antigravity 모두에 신뢰를 등록한다(OWE-737).
/// 동의는 워크트리를 만든 레지스트리의 상태 폴더에서 읽는다. 프로세스 환경의 `KRILL_STATE_DIR`는
/// 같은 프로세스 안의 다른 레지스트리(테스트)에서는 운영 폴더일 수 있다.
pub(crate) fn pre_trust_all_agents(state_dir: Option<&Path>, cwd: &Path) {
    let Some(home) = trust_home_for_runtime() else {
        return;
    };
    let claude_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let codex_dir = std::env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    pre_trust_all_agents_if_enabled(
        state_dir,
        &home,
        claude_dir.as_deref(),
        codex_dir.as_deref(),
        cwd,
    );
}

/// 상태 디렉터리의 `workspace-trust-preset.enabled` 플래그가 켜져 있을 때만 신뢰 프리셋을 기록한다(OWE-737).
pub(crate) fn pre_trust_all_agents_if_enabled(
    state_dir: Option<&Path>,
    home: &Path,
    claude_config_dir: Option<&Path>,
    codex_home: Option<&Path>,
    cwd: &Path,
) -> bool {
    if !is_trust_preset_enabled_in(state_dir) {
        return false;
    }
    pre_trust_all_agents_in(home, claude_config_dir, codex_home, cwd);
    true
}

/// 테스트·내부 호출에서 명시적 `home`·프로필 경로로 모든 에이전트의 워크스페이스 신뢰를 등록한다(OWE-737).
pub(crate) fn pre_trust_all_agents_in(
    home: &Path,
    claude_config_dir: Option<&Path>,
    codex_home: Option<&Path>,
    cwd: &Path,
) {
    pre_trust_claude_in(home, claude_config_dir, cwd).ok();
    pre_trust_codex_in(home, codex_home, cwd).ok();
    pre_trust_cursor_in(home, cwd).ok();
    pre_trust_workspace_in(home, cwd).ok();
}

fn trust_home_for_runtime() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    let home = crate::usage::accounts::default_home();
    if std::env::var_os("KRILL_TEST_OFFLINE").is_some_and(|v| !v.is_empty() && v != "0") {
        let tmp = std::env::temp_dir();
        let tmp_canon = std::fs::canonicalize(&tmp).unwrap_or_else(|_| tmp.clone());
        let home_canon = std::fs::canonicalize(&home).unwrap_or_else(|_| home.clone());
        if !home.starts_with(&tmp)
            && !home_canon.starts_with(&tmp_canon)
            && !home.starts_with("/tmp")
            && !home.starts_with("/private/tmp")
            && !home.starts_with("/var/folders")
            && !home.starts_with("/private/var/folders")
        {
            return None;
        }
    }
    Some(home)
}

/// 루트(`/`, `C:\` 등)나 홈 디렉터리 자체는 신뢰 범위를 넓히지 않도록 거부한다.
pub(crate) fn is_too_broad_to_pre_trust(home: &Path, cwd: &Path) -> bool {
    if cwd.as_os_str().is_empty() || cwd.parent().is_none() || cwd == home {
        return true;
    }
    let cwd_canon = krill_proto::os::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let home_canon = krill_proto::os::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    cwd_canon.parent().is_none() || (!home.as_os_str().is_empty() && cwd_canon == home_canon)
}

fn trust_candidates(cwd: &Path) -> Vec<String> {
    let mut candidates = Vec::new();
    if let Some(s) = cwd.to_str().filter(|s| !s.is_empty()) {
        candidates.push(s.to_owned());
    }
    if let Ok(canon) = krill_proto::os::canonicalize(cwd)
        && let Some(s) = canon.to_str().filter(|s| !s.is_empty())
        && !candidates.iter().any(|c| c == s)
    {
        candidates.push(s.to_owned());
    }
    candidates
}

/// K-09: 설정 파일 읽기-수정-쓰기를 프로세스 전역에서 직렬화한다.
/// 병렬 워커 기동 때 trust 추가분이 유실되던 결함을 막는다. 파일 IO만 안에서 해 리프 잠금이다.
static TRUST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static TRUST_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn read_trust_file_snapshot(target: &Path) -> io::Result<Option<Vec<u8>>> {
    match std::fs::symlink_metadata(target) {
        Ok(meta) if meta.file_type().is_symlink() => {
            tracing::warn!("refusing to read symlink trust config");
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "symlink trust config refused",
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    }
    match std::fs::read(target) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// 임시 파일에 먼저 기록한 뒤 `rename` 직전 원본 바이트(CAS)를 다시 대조해,
/// 외부 프로세스(실행 중인 Claude Code·Codex 등)가 동시에 수정했으면 덮어쓰지 않고 건너뛴다(OWE-737).
pub(crate) fn write_trust_file_cas(
    target: &Path,
    expected_original: Option<&[u8]>,
    bytes: &[u8],
    before_rename: Option<&dyn Fn(&Path)>,
) -> io::Result<bool> {
    use krill_proto::os::fs::{DirBuilderExt as _, OpenOptionsExt as _};
    use std::fs::{DirBuilder, OpenOptions};
    use std::io::Write as _;
    use std::sync::atomic::Ordering;

    if let Some(dir) = target.parent() {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    if std::fs::symlink_metadata(target).is_ok_and(|m| m.file_type().is_symlink()) {
        tracing::warn!("refusing to write symlink trust config");
        return Ok(false);
    }
    #[cfg(unix)]
    let mode = std::fs::metadata(target).map_or(0o600, |m| {
        std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o777
    });
    #[cfg(windows)]
    let mode = 0o600;
    let seq = TRUST_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = target.with_extension(format!("tmp.{}.{}", std::process::id(), seq));
    let write_res = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(mode)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all().ok();
        Ok(())
    })();
    if let Err(e) = write_res {
        std::fs::remove_file(&tmp).ok();
        return Err(e);
    }
    if let Some(hook) = before_rename {
        hook(target);
    }
    if std::fs::symlink_metadata(target).is_ok_and(|m| m.file_type().is_symlink()) {
        std::fs::remove_file(&tmp).ok();
        tracing::warn!("trust config became symlink before rename; skipping");
        return Ok(false);
    }
    let unchanged = match (expected_original, std::fs::read(target)) {
        (None, Err(e)) if e.kind() == io::ErrorKind::NotFound => true,
        (Some(orig), Ok(cur)) => cur.as_slice() == orig,
        _ => false,
    };
    if !unchanged {
        std::fs::remove_file(&tmp).ok();
        tracing::warn!("trust config modified concurrently by another process; skipping write");
        return Ok(false);
    }
    if let Err(e) = std::fs::rename(&tmp, target) {
        std::fs::remove_file(&tmp).ok();
        return Err(e);
    }
    Ok(true)
}

#[derive(Debug, Clone)]
struct JsonMemberSpan {
    key: String,
    val_start: usize,
    val_end: usize,
}

#[derive(Debug, Clone)]
struct JsonObjectSpan {
    open: usize,
    close: usize,
    members: Vec<JsonMemberSpan>,
}

fn skip_json_ws(b: &[u8], mut i: usize) -> usize {
    while let Some(&ch) = b.get(i) {
        if matches!(ch, b' ' | b'\t' | b'\r' | b'\n') {
            i += 1;
        } else {
            break;
        }
    }
    i
}

fn scan_json_string(s: &str, start: usize) -> Option<(String, usize)> {
    let b = s.as_bytes();
    if b.get(start).copied() != Some(b'"') {
        return None;
    }
    let mut i = start + 1;
    while let Some(&ch) = b.get(i) {
        if ch == b'\\' {
            i += 2;
        } else if ch == b'"' {
            let raw = s.get(start..=i)?;
            let decoded: String = serde_json::from_str(raw).ok()?;
            return Some((decoded, i + 1));
        } else {
            i += 1;
        }
    }
    None
}

fn scan_json_value_end(s: &str, start: usize) -> Option<usize> {
    let b = s.as_bytes();
    let i = skip_json_ws(b, start);
    match b.get(i).copied()? {
        b'"' => scan_json_string(s, i).map(|(_, end)| end),
        b'{' => scan_json_object(s, i).map(|obj| obj.close + 1),
        b'[' => scan_json_array_end(s, i),
        _ => {
            let mut j = i;
            while let Some(&ch) = b.get(j) {
                if matches!(ch, b' ' | b'\t' | b'\r' | b'\n' | b',' | b'}' | b']') {
                    break;
                }
                j += 1;
            }
            (j > i).then_some(j)
        }
    }
}

fn scan_json_array_end(s: &str, start: usize) -> Option<usize> {
    let b = s.as_bytes();
    if b.get(start).copied() != Some(b'[') {
        return None;
    }
    let mut i = skip_json_ws(b, start + 1);
    if b.get(i).copied() == Some(b']') {
        return Some(i + 1);
    }
    loop {
        i = scan_json_value_end(s, i)?;
        i = skip_json_ws(b, i);
        match b.get(i).copied()? {
            b',' => i = skip_json_ws(b, i + 1),
            b']' => return Some(i + 1),
            _ => return None,
        }
    }
}

fn scan_json_object(s: &str, start: usize) -> Option<JsonObjectSpan> {
    let b = s.as_bytes();
    let open = skip_json_ws(b, start);
    if b.get(open).copied() != Some(b'{') {
        return None;
    }
    let mut i = skip_json_ws(b, open + 1);
    let mut members = Vec::new();
    if b.get(i).copied() == Some(b'}') {
        return Some(JsonObjectSpan {
            open,
            close: i,
            members,
        });
    }
    loop {
        let (key, after_key) = scan_json_string(s, i)?;
        i = skip_json_ws(b, after_key);
        if b.get(i).copied() != Some(b':') {
            return None;
        }
        let val_start = skip_json_ws(b, i + 1);
        let val_end = scan_json_value_end(s, val_start)?;
        members.push(JsonMemberSpan {
            key,
            val_start,
            val_end,
        });
        i = skip_json_ws(b, val_end);
        match b.get(i).copied()? {
            b',' => i = skip_json_ws(b, i + 1),
            b'}' => {
                return Some(JsonObjectSpan {
                    open,
                    close: i,
                    members,
                });
            }
            _ => return None,
        }
    }
}

fn upsert_json_object_member(
    s: &str,
    obj: &JsonObjectSpan,
    key: &str,
    raw_value_json: &str,
    indent: &str,
) -> Option<String> {
    if let Some(existing) = obj.members.iter().rfind(|m| m.key == key) {
        let prefix = s.get(..existing.val_start)?;
        let suffix = s.get(existing.val_end..)?;
        return Some(format!("{prefix}{raw_value_json}{suffix}"));
    }
    let key_json = serde_json::to_string(key).ok()?;
    let multiline = s
        .get(obj.open..=obj.close)
        .is_some_and(|slice| slice.contains('\n'));
    if let Some(last) = obj.members.last() {
        let prefix = s.get(..last.val_end)?;
        let suffix = s.get(last.val_end..)?;
        if multiline {
            Some(format!(
                "{prefix},\n{indent}{key_json}: {raw_value_json}{suffix}"
            ))
        } else {
            Some(format!("{prefix}, {key_json}: {raw_value_json}{suffix}"))
        }
    } else {
        let prefix = s.get(..obj.open)?;
        let suffix = s.get((obj.close + 1)..)?;
        let parent_indent = indent.strip_suffix("  ").unwrap_or("");
        Some(format!(
            "{prefix}{{\n{indent}{key_json}: {raw_value_json}\n{parent_indent}}}{suffix}"
        ))
    }
}

fn patch_claude_trust_json(
    existing: Option<&str>,
    candidates: &[String],
) -> Option<(String, bool)> {
    let Some(text) = existing else {
        let mut entries = Vec::with_capacity(candidates.len());
        for cand in candidates {
            let key_json = serde_json::to_string(cand).ok()?;
            entries.push(format!(
                "    {key_json}: {{\n      \"hasTrustDialogAccepted\": true\n    }}"
            ));
        }
        let out = format!(
            "{{\n  \"projects\": {{\n{}\n  }}\n}}\n",
            entries.join(",\n")
        );
        serde_json::from_str::<serde_json::Value>(&out).ok()?;
        return Some((out, true));
    };

    let val: serde_json::Value = serde_json::from_str(text).ok()?;
    let root_map = val.as_object()?;
    if let Some(projects_val) = root_map.get("projects") {
        let projects_map = projects_val.as_object()?;
        for cand in candidates {
            if let Some(entry_val) = projects_map.get(cand)
                && !entry_val.is_object()
            {
                return None;
            }
        }
    }

    let mut cur = text.to_owned();
    let mut changed = false;
    for cand in candidates {
        let root_span = scan_json_object(&cur, 0)?;
        if let Some(proj_member) = root_span.members.iter().rfind(|m| m.key == "projects") {
            let projects_span = scan_json_object(&cur, proj_member.val_start)?;
            if let Some(cand_member) = projects_span.members.iter().rfind(|m| m.key == *cand) {
                let cand_span = scan_json_object(&cur, cand_member.val_start)?;
                let already_trusted = cand_span
                    .members
                    .iter()
                    .rfind(|m| m.key == "hasTrustDialogAccepted")
                    .and_then(|m| cur.get(m.val_start..m.val_end))
                    .is_some_and(|raw| raw.trim() == "true");
                if !already_trusted {
                    cur = upsert_json_object_member(
                        &cur,
                        &cand_span,
                        "hasTrustDialogAccepted",
                        "true",
                        "      ",
                    )?;
                    changed = true;
                }
            } else {
                let entry_raw = "{\n      \"hasTrustDialogAccepted\": true\n    }";
                cur = upsert_json_object_member(&cur, &projects_span, cand, entry_raw, "    ")?;
                changed = true;
            }
        } else {
            let cand_key = serde_json::to_string(cand).ok()?;
            let projects_raw = format!(
                "{{\n    {cand_key}: {{\n      \"hasTrustDialogAccepted\": true\n    }}\n  }}"
            );
            cur = upsert_json_object_member(&cur, &root_span, "projects", &projects_raw, "  ")?;
            changed = true;
        }
    }

    if !changed {
        return Some((cur, false));
    }
    if !cur.ends_with('\n') {
        cur.push('\n');
    }
    serde_json::from_str::<serde_json::Value>(&cur).ok()?;
    Some((cur, true))
}

fn patch_antigravity_settings_json(
    existing: Option<&str>,
    candidates: &[String],
) -> Option<(String, bool)> {
    let Some(text) = existing else {
        let mut elems = Vec::with_capacity(candidates.len());
        for cand in candidates {
            elems.push(format!("    {}", serde_json::to_string(cand).ok()?));
        }
        let out = format!(
            "{{\n  \"trustedWorkspaces\": [\n{}\n  ]\n}}\n",
            elems.join(",\n")
        );
        serde_json::from_str::<serde_json::Value>(&out).ok()?;
        return Some((out, true));
    };

    let val: serde_json::Value = serde_json::from_str(text).ok()?;
    let root_map = val.as_object()?;
    let root_span = scan_json_object(text, 0)?;

    let mut out = if let Some(tw_val) = root_map.get("trustedWorkspaces") {
        let arr = tw_val.as_array()?;
        let mut missing = Vec::new();
        for cand in candidates {
            if !arr.iter().any(|v| v.as_str() == Some(cand.as_str())) && !missing.contains(cand) {
                missing.push(cand.clone());
            }
        }
        if missing.is_empty() {
            return Some((text.to_owned(), false));
        }
        let tw_member = root_span
            .members
            .iter()
            .rfind(|m| m.key == "trustedWorkspaces")?;
        let arr_raw = text.get(tw_member.val_start..tw_member.val_end)?;
        let close_rel = arr_raw.rfind(']')?;
        let before_close = arr_raw
            .get(..close_rel)?
            .trim_end_matches([' ', '\t', '\r', '\n']);
        let mut encoded = Vec::with_capacity(missing.len());
        for m in &missing {
            encoded.push(serde_json::to_string(m).ok()?);
        }
        let new_arr_raw = if arr.is_empty() {
            format!("[\n    {}\n  ]", encoded.join(",\n    "))
        } else if arr_raw.contains('\n') {
            let tail = arr_raw.get(before_close.len()..)?;
            format!("{before_close},\n    {}{tail}", encoded.join(",\n    "))
        } else {
            let tail = arr_raw.get(before_close.len()..)?;
            format!("{before_close}, {}{tail}", encoded.join(", "))
        };
        let prefix = text.get(..tw_member.val_start)?;
        let suffix = text.get(tw_member.val_end..)?;
        format!("{prefix}{new_arr_raw}{suffix}")
    } else {
        let mut encoded = Vec::with_capacity(candidates.len());
        for cand in candidates {
            encoded.push(serde_json::to_string(cand).ok()?);
        }
        let arr_raw = format!("[\n    {}\n  ]", encoded.join(",\n    "));
        upsert_json_object_member(text, &root_span, "trustedWorkspaces", &arr_raw, "  ")?
    };

    if !out.ends_with('\n') {
        out.push('\n');
    }
    serde_json::from_str::<serde_json::Value>(&out).ok()?;
    Some((out, true))
}

/// Claude Code 로컬 설정(`<CLAUDE_CONFIG_DIR>/.claude.json` 또는 `~/.claude.json`)의
/// `projects[path].hasTrustDialogAccepted = true`를 설정한다(OWE-737).
/// 기존 JSON의 키 순서·알 수 없는 필드를 보존하며, 손상됐거나 예상 밖 타입이면 건드리지 않고 `Ok(false)`를 돌려준다.
pub(crate) fn pre_trust_claude_in(
    home: &Path,
    claude_config_dir: Option<&Path>,
    cwd: &Path,
) -> io::Result<bool> {
    pre_trust_claude_in_with_hook(home, claude_config_dir, cwd, None)
}

pub(crate) fn pre_trust_claude_in_with_hook(
    home: &Path,
    claude_config_dir: Option<&Path>,
    cwd: &Path,
    before_rename: Option<&dyn Fn(&Path)>,
) -> io::Result<bool> {
    if is_too_broad_to_pre_trust(home, cwd) {
        return Ok(false);
    }
    let candidates = trust_candidates(cwd);
    if candidates.is_empty() {
        return Ok(false);
    }
    let _guard = crate::session::lock(&TRUST_LOCK);
    let config_path = if let Some(dir) = claude_config_dir.filter(|d| !d.as_os_str().is_empty()) {
        dir.join(".claude.json")
    } else {
        let primary = home.join(".claude.json");
        let legacy = home.join(".claude/.config.json");
        if primary.exists() || !legacy.exists() {
            primary
        } else {
            legacy
        }
    };
    let Ok(orig_bytes) = read_trust_file_snapshot(&config_path) else {
        return Ok(false);
    };
    let existing_str = match orig_bytes.as_deref() {
        Some(b) => {
            if let Ok(s) = std::str::from_utf8(b) {
                Some(s)
            } else {
                tracing::warn!("claude config is not valid UTF-8; skipping");
                return Ok(false);
            }
        }
        None => None,
    };
    let Some((next, changed)) = patch_claude_trust_json(existing_str, &candidates) else {
        tracing::warn!("skipping claude trust preset due to malformed JSON or unexpected schema");
        return Ok(false);
    };
    if !changed {
        return Ok(false);
    }
    write_trust_file_cas(
        &config_path,
        orig_bytes.as_deref(),
        next.as_bytes(),
        before_rename,
    )
}

/// Codex CLI 설정(`<CODEX_HOME>/config.toml` 또는 `~/.codex/config.toml`)에
/// `[projects."<canonical_path>"] trust_level = "trusted"`를 등록한다(OWE-737).
pub(crate) fn pre_trust_codex_in(
    home: &Path,
    codex_home: Option<&Path>,
    cwd: &Path,
) -> io::Result<bool> {
    pre_trust_codex_in_with_hook(home, codex_home, cwd, None)
}

pub(crate) fn pre_trust_codex_in_with_hook(
    home: &Path,
    codex_home: Option<&Path>,
    cwd: &Path,
    before_rename: Option<&dyn Fn(&Path)>,
) -> io::Result<bool> {
    if is_too_broad_to_pre_trust(home, cwd) {
        return Ok(false);
    }
    // Codex uses ordinary Windows paths as trust lookup keys, without `\\?\`.
    let canon = krill_proto::os::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let Some(project_path) = canon.to_str().filter(|s| !s.is_empty()) else {
        return Ok(false);
    };
    let _guard = crate::session::lock(&TRUST_LOCK);
    let config_path = if let Some(dir) = codex_home.filter(|d| !d.as_os_str().is_empty()) {
        dir.join("config.toml")
    } else {
        home.join(".codex/config.toml")
    };
    let Ok(orig_bytes) = read_trust_file_snapshot(&config_path) else {
        return Ok(false);
    };
    let existing = match orig_bytes.as_deref() {
        Some(b) => {
            if let Ok(s) = std::str::from_utf8(b) {
                s
            } else {
                tracing::warn!("codex config.toml is not valid UTF-8; skipping");
                return Ok(false);
            }
        }
        None => "",
    };
    let Some((next, changed)) = upsert_codex_project_trust_checked(existing, project_path) else {
        tracing::warn!("skipping codex trust preset due to malformed TOML or unexpected schema");
        return Ok(false);
    };
    if !changed {
        return Ok(false);
    }
    write_trust_file_cas(
        &config_path,
        orig_bytes.as_deref(),
        next.as_bytes(),
        before_rename,
    )
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '#' => return line.get(..idx).unwrap_or(line),
                _ => {}
            }
        }
    }
    line
}

pub(crate) fn upsert_codex_project_trust_checked(
    existing: &str,
    project_path: &str,
) -> Option<(String, bool)> {
    let mut expected: toml::Table = if existing.trim().is_empty() {
        toml::Table::new()
    } else {
        let parsed: toml::Value = toml::from_str(existing).ok()?;
        let root_tbl = parsed.as_table()?;
        if let Some(projects_val) = root_tbl.get("projects") {
            let projects_tbl = projects_val.as_table()?;
            if let Some(proj_val) = projects_tbl.get(project_path)
                && !proj_val.is_table()
            {
                return None;
            }
        }
        root_tbl.clone()
    };
    let (next, changed) = upsert_codex_project_trust(existing, project_path);
    if changed {
        let after: toml::Value = toml::from_str(&next).ok()?;
        let projects_tbl = expected
            .entry("projects".to_owned())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()))
            .as_table_mut()?;
        let proj_tbl = projects_tbl
            .entry(project_path.to_owned())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()))
            .as_table_mut()?;
        if proj_tbl.contains_key("trust_level") {
            return None;
        }
        proj_tbl.insert(
            "trust_level".to_owned(),
            toml::Value::String("trusted".to_owned()),
        );
        if after != toml::Value::Table(expected) {
            return None;
        }
    }
    Some((next, changed))
}

pub(crate) fn upsert_codex_project_trust(existing: &str, project_path: &str) -> (String, bool) {
    let escaped = project_path.replace('\\', "\\\\").replace('"', "\\\"");
    let header_dq = format!("projects.\"{escaped}\"");
    let header_sq = format!("projects.'{project_path}'");
    let target_header = format!("[{header_dq}]");
    let trust_line = "trust_level = \"trusted\"";

    let mut lines: Vec<String> = if existing.is_empty() {
        Vec::new()
    } else {
        existing.lines().map(str::to_owned).collect()
    };

    let section_idx = lines.iter().position(|line| {
        let trimmed = strip_toml_comment(line).trim();
        let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
            return false;
        };
        let inner = inner.trim();
        inner == header_dq || inner == header_sq
    });

    if let Some(start) = section_idx {
        let mut end = lines.len();
        for (i, line) in lines.iter().enumerate().skip(start + 1) {
            let trimmed = strip_toml_comment(line).trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                end = i;
                break;
            }
        }
        if let Some(slice) = lines.get_mut((start + 1)..end) {
            for line in slice {
                let without_comment = strip_toml_comment(line).trim();
                if let Some((key, _)) = without_comment.split_once('=')
                    && key.trim() == "trust_level"
                {
                    // "untrusted" 같은 기존 값은 사용자의 명시적 선택이라 뒤집지 않는다.
                    return (existing.to_owned(), false);
                }
            }
        }
        let mut insert_at = start + 1;
        for (i, line) in lines.iter().enumerate().take(end).skip(start + 1) {
            if !line.trim().is_empty() {
                insert_at = i + 1;
            }
        }
        lines.insert(insert_at, trust_line.to_owned());
        let mut out = lines.join("\n");
        out.push('\n');
        return (out, true);
    }

    let trimmed = existing.trim_end_matches(['\r', '\n']);
    let next = if trimmed.is_empty() {
        format!("{target_header}\n{trust_line}\n")
    } else {
        format!("{trimmed}\n\n{target_header}\n{trust_line}\n")
    };
    (next, true)
}

/// Cursor 프로젝트 슬러그: 선행 `/`를 떼고 `/` 및 파일시스템 예약 문자를 `-`로 바꾼다.
pub(crate) fn cursor_project_slug(canonical_path: &str) -> String {
    canonical_path
        .trim_start_matches('/')
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '-'
            } else {
                c
            }
        })
        .collect()
}

/// Cursor CLI 워크스페이스 신뢰 마커(`~/.cursor/projects/<slug>/.workspace-trusted`)를 생성한다(OWE-737).
pub(crate) fn pre_trust_cursor_in(home: &Path, cwd: &Path) -> io::Result<bool> {
    if is_too_broad_to_pre_trust(home, cwd) {
        return Ok(false);
    }
    let canon = krill_proto::os::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let Some(canon_str) = canon.to_str().filter(|s| !s.is_empty()) else {
        return Ok(false);
    };
    let slug = cursor_project_slug(canon_str);
    if slug.is_empty() {
        return Ok(false);
    }
    let _guard = crate::session::lock(&TRUST_LOCK);
    let marker = home
        .join(".cursor/projects")
        .join(slug)
        .join(".workspace-trusted");
    if marker.exists() {
        return Ok(false);
    }
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let payload = serde_json::json!({
        "trustedAt": now_secs,
        "workspacePath": canon_str,
    });
    let mut bytes = serde_json::to_vec(&payload).map_err(io::Error::other)?;
    bytes.push(b'\n');
    write_trust_file_cas(&marker, None, &bytes, None)
}

pub(crate) fn pre_trust_workspace_in(home: &Path, cwd: &Path) -> io::Result<()> {
    if is_too_broad_to_pre_trust(home, cwd) {
        return Ok(());
    }
    let candidates = trust_candidates(cwd);
    if candidates.is_empty() {
        return Ok(());
    }
    let _guard = crate::session::lock(&TRUST_LOCK);
    let settings_path = home.join(".gemini/antigravity-cli/settings.json");
    let Ok(orig_bytes) = read_trust_file_snapshot(&settings_path) else {
        return Ok(());
    };
    let existing_str = match orig_bytes.as_deref() {
        Some(b) => {
            if let Ok(s) = std::str::from_utf8(b) {
                Some(s)
            } else {
                tracing::warn!("antigravity settings.json is not valid UTF-8; skipping");
                return Ok(());
            }
        }
        None => None,
    };
    let Some((next, changed)) = patch_antigravity_settings_json(existing_str, &candidates) else {
        tracing::warn!(
            "skipping antigravity trust preset due to malformed JSON or unexpected schema"
        );
        return Ok(());
    };
    if !changed {
        return Ok(());
    }
    write_trust_file_cas(&settings_path, orig_bytes.as_deref(), next.as_bytes(), None).map(|_| ())
}

/// 호스트 `~/.gemini/config/hooks.json`에 `"krill"` 훅 번들이 설치돼 있으면
/// 격리된 Antigravity 계정 프로필(`<account_home>/.gemini/config/hooks.json`)에도 `"krill"` 항목만 동기화한다.
pub(crate) fn sync_agy_profile_hooks_in(host_home: &Path, account_home: &Path) -> io::Result<bool> {
    if host_home.as_os_str().is_empty()
        || account_home.as_os_str().is_empty()
        || host_home == account_home
    {
        return Ok(false);
    }
    let host_canon = std::fs::canonicalize(host_home).unwrap_or_else(|_| host_home.to_path_buf());
    let acc_canon =
        std::fs::canonicalize(account_home).unwrap_or_else(|_| account_home.to_path_buf());
    if host_canon == acc_canon {
        return Ok(false);
    }
    let host_hooks_path = host_home.join(".gemini/config/hooks.json");
    let Ok(Some(host_bytes)) = read_trust_file_snapshot(&host_hooks_path) else {
        return Ok(false);
    };
    let Ok(host_val) = serde_json::from_slice::<serde_json::Value>(&host_bytes) else {
        return Ok(false);
    };
    let Some(krill_bundle) = host_val
        .as_object()
        .and_then(|o| o.get("krill"))
        .filter(|v| v.is_object())
    else {
        return Ok(false);
    };
    let _guard = crate::session::lock(&TRUST_LOCK);
    let target = account_home.join(".gemini/config/hooks.json");
    let Ok(orig_bytes) = read_trust_file_snapshot(&target) else {
        return Ok(false);
    };
    let mut target_val = match orig_bytes.as_deref() {
        Some(b) if !b.iter().all(u8::is_ascii_whitespace) => {
            let Ok(v) = serde_json::from_slice::<serde_json::Value>(b) else {
                return Ok(false);
            };
            v
        }
        _ => serde_json::json!({}),
    };
    let Some(target_obj) = target_val.as_object_mut() else {
        return Ok(false);
    };
    if target_obj.get("krill") == Some(krill_bundle) {
        return Ok(false);
    }
    target_obj.insert("krill".to_owned(), krill_bundle.clone());
    let next = krill_proto::agent::hooks::encode_hook_json(&target_val)?;
    write_trust_file_cas(&target, orig_bytes.as_deref(), next.as_bytes(), None)
}

/// 호스트 `~/.claude/settings.json`에 `"name": "krill"` 훅이 설치돼 있으면
/// 격리된 Claude 계정 프로필(`<claude_config_dir>/settings.json`)에도 Krill 훅을 동기화한다.
pub(crate) fn sync_claude_profile_hooks_in(
    host_home: &Path,
    claude_config_dir: &Path,
) -> io::Result<bool> {
    if host_home.as_os_str().is_empty() || claude_config_dir.as_os_str().is_empty() {
        return Ok(false);
    }
    let default_claude_dir = host_home.join(".claude");
    if claude_config_dir == host_home || claude_config_dir == default_claude_dir {
        return Ok(false);
    }
    let host_canon = std::fs::canonicalize(&default_claude_dir).unwrap_or(default_claude_dir);
    let acc_canon = std::fs::canonicalize(claude_config_dir)
        .unwrap_or_else(|_| claude_config_dir.to_path_buf());
    if host_canon == acc_canon {
        return Ok(false);
    }
    let host_settings_path = host_home.join(".claude/settings.json");
    let Ok(Some(host_bytes)) = read_trust_file_snapshot(&host_settings_path) else {
        return Ok(false);
    };
    let Ok(host_val) = serde_json::from_slice::<serde_json::Value>(&host_bytes) else {
        return Ok(false);
    };
    let Some(command) = host_val
        .get("hooks")
        .and_then(serde_json::Value::as_object)
        .and_then(|hooks_map| {
            hooks_map.values().find_map(|entries| {
                entries.as_array()?.iter().find_map(|entry| {
                    entry
                        .get("hooks")?
                        .as_array()?
                        .iter()
                        .find(|h| {
                            h.get("name").and_then(serde_json::Value::as_str) == Some("krill")
                        })
                        .and_then(|h| h.get("command").and_then(serde_json::Value::as_str))
                })
            })
        })
        .filter(|s| !s.is_empty())
    else {
        return Ok(false);
    };
    let _guard = crate::session::lock(&TRUST_LOCK);
    let target = claude_config_dir.join("settings.json");
    let Ok(orig_bytes) = read_trust_file_snapshot(&target) else {
        return Ok(false);
    };
    let existing = match orig_bytes.as_deref() {
        Some(b) if !b.iter().all(u8::is_ascii_whitespace) => {
            let Ok(s) = std::str::from_utf8(b) else {
                return Ok(false);
            };
            Some(s)
        }
        _ => None,
    };
    let Ok(next) = krill_proto::agent::hooks::install_claude_json(existing, command) else {
        return Ok(false);
    };
    if let (Some(prev), Ok(prev_val), Ok(next_val)) = (
        existing,
        serde_json::from_str::<serde_json::Value>(existing.unwrap_or("{}")),
        serde_json::from_str::<serde_json::Value>(&next),
    ) && (prev == next || prev_val == next_val)
    {
        return Ok(false);
    }
    write_trust_file_cas(&target, orig_bytes.as_deref(), next.as_bytes(), None)
}

/// 계정 프로필 env를 넣고 넣은 계정을 돌려준다(실행 기록에 남긴다, OWE-698).
/// `pinned`가 있으면 그 계정, 없으면 지금 활성 계정이다.
fn apply_account_env(
    login: &mut Launch,
    profile: &Profile,
    state: Option<&Path>,
    pinned: Option<&LaunchAccount>,
) -> Option<LaunchAccount> {
    login
        .env
        .retain(|(key, _)| !key.eq_ignore_ascii_case(b"KRILL_OPENCODE_INSTRUCTIONS_DIR"));
    let prog = profile.program()?;
    let mut account = pinned.cloned().or_else(|| active_account(state, prog));
    // agy keychain accounts live in the host dir. Records written before the switch fix
    // carry it as `dir`, which forces file token storage and shows a sign-in screen.
    if let Some(a) = account.as_mut()
        && (is(profile, "agy") || is(profile, "antigravity"))
        && Path::new(&a.dir)
            == accounts::host_default_dir(&accounts::default_home(), ProviderKind::Antigravity)
    {
        a.dir.clear();
    }
    if let Some(account) = &account {
        if !account.dir.is_empty()
            && let Some(host_home) = trust_home_for_runtime()
        {
            if is(profile, "agy") || is(profile, "antigravity") {
                sync_agy_profile_hooks_in(&host_home, Path::new(&account.dir)).ok();
                crate::usage::accounts::agy_native::sync_account_dir(
                    &host_home,
                    state,
                    Path::new(&account.dir),
                );
            } else if is(profile, "claude") {
                sync_claude_profile_hooks_in(&host_home, Path::new(&account.dir)).ok();
            }
        }
        if let Some(provider) = ProviderKind::from_env_var(&account.env_key) {
            login.env.retain(|(key, _)| {
                !env_key_eq(key, b"KRILL_ACCOUNT_PROVIDER")
                    && !env_key_eq(key, b"KRILL_ACCOUNT_DIR")
            });
            login.env.push((
                b"KRILL_ACCOUNT_PROVIDER".to_vec(),
                provider.as_str().as_bytes().to_vec(),
            ));
            login.env.push((
                b"KRILL_ACCOUNT_DIR".to_vec(),
                account.dir.as_bytes().to_vec(),
            ));
            login.env.retain(|(key, _)| {
                !provider
                    .credential_overrides()
                    .iter()
                    .any(|name| env_key_eq(key, name.as_bytes()))
            });
        }
        // OWE-699: 켜져 있을 때만 실행 전 멱등 프로비저닝. 실패해도 실행은 그대로 간다(경고만).
        if let Some(provider) = Path::new(prog)
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(ProviderKind::parse)
        {
            crate::usage::provision::provision_if_enabled(
                &accounts::default_home(),
                state,
                provider,
                &account.dir,
            );
        }
        if is_opencode(profile) && !account.dir.is_empty() {
            login.env.retain(|(k, _)| !env_key_eq(k, b"OPENCODE_DB"));
            login
                .env
                .push((b"OPENCODE_DB".to_vec(), b"opencode.db".to_vec()));
            for (key, suffix) in [("XDG_DATA_HOME", "data"), ("XDG_STATE_HOME", "state")] {
                login.env.retain(|(k, _)| !env_key_eq(k, key.as_bytes()));
                login.env.push((
                    key.as_bytes().to_vec(),
                    Path::new(&account.dir)
                        .join(suffix)
                        .into_os_string()
                        .as_encoded_bytes()
                        .to_vec(),
                ));
            }
            login
                .env
                .retain(|(k, _)| !env_key_eq(k, b"OPENCODE_CONFIG_DIR"));
        } else if !is(profile, "agy") && !is(profile, "antigravity") {
            let key = account.env_key.as_bytes();
            login.env.retain(|(k, _)| !env_key_eq(k, key));
            if !account.dir.is_empty() {
                login
                    .env
                    .push((key.to_vec(), account.dir.as_bytes().to_vec()));
            }
        }
    }
    // User environment remains customizable; credential authority belongs to the selected account.
    for (key, value) in &profile.env {
        if key.eq_ignore_ascii_case("KRILL_OPENCODE_INSTRUCTIONS_DIR")
            || key.eq_ignore_ascii_case("KRILL_OPENCODE_CONFIG_CONTENT")
            || key.eq_ignore_ascii_case("KRILL_PI_MCP_SERVERS")
        {
            continue;
        }
        let key_bytes = key.as_bytes();
        if let Some(provider) = account
            .as_ref()
            .and_then(|a| ProviderKind::from_env_var(&a.env_key))
            && (env_key_eq(key_bytes, provider.env_var().as_bytes())
                || env_key_eq(key_bytes, b"KRILL_ACCOUNT_PROVIDER")
                || env_key_eq(key_bytes, b"KRILL_ACCOUNT_DIR")
                || provider
                    .credential_overrides()
                    .iter()
                    .any(|name| env_key_eq(key_bytes, name.as_bytes()))
                || account.as_ref().is_some_and(|a| !a.dir.is_empty())
                    && provider == ProviderKind::OpenCode
                    && (env_key_eq(key_bytes, b"XDG_DATA_HOME")
                        || env_key_eq(key_bytes, b"XDG_STATE_HOME")
                        || env_key_eq(key_bytes, b"OPENCODE_DB")))
        {
            continue;
        }
        login.env.retain(|(k, _)| !env_key_eq(k, key_bytes));
        login
            .env
            .push((key_bytes.to_vec(), value.as_bytes().to_vec()));
    }
    if let Some(state) = state {
        inject_zsh_env(login, state);
    }
    account
}

#[cfg(test)]
#[cfg(unix)]
pub(crate) fn agy_guard_cache_len_for_tests() -> usize {
    crate::session::lock(&AGY_GUARD_CACHE).len()
}

#[cfg(test)]
#[cfg(unix)]
pub(crate) fn clear_agy_guard_cache_for_tests() {
    crate::session::lock(&AGY_GUARD_CACHE).clear();
}

#[cfg(test)]
#[cfg(unix)]
fn agy_gemini_dir_supported_cached(exe: &Path) -> bool {
    let (mtime, len) = std::fs::symlink_metadata(exe)
        .and_then(|m| {
            m.modified().map(|t| {
                (
                    t.duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs()),
                    m.len(),
                )
            })
        })
        .unwrap_or((0, 0));
    let version = crate::usage::direct::agy::version_text_for_guard(exe);
    let key = (exe.to_path_buf(), mtime, len, version);
    if let Some(supported) = crate::session::lock(&AGY_GUARD_CACHE)
        .get(&key)
        .filter(|(at, _)| at.elapsed() < AGY_GUARD_TTL)
        .map(|(_, supported)| *supported)
    {
        return supported;
    }
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let root = std::env::temp_dir().join(format!("krill-agy-guard-{}-{nonce}", std::process::id()));
    let supported = agy_gemini_dir_supported_with(exe, &root);
    let mut cache = crate::session::lock(&AGY_GUARD_CACHE);
    if cache.len() >= 64 {
        cache.pop_first();
    }
    cache.insert(key, (Instant::now(), supported));
    supported
}

/// agy 가드 결과 캐시(OWE-901). 키는 (실행 경로, mtime, 길이, 버전 문자열).
#[cfg(test)]
#[cfg(unix)]
type AgyGuardKey = (PathBuf, u64, u64, String);
#[cfg(test)]
#[cfg(unix)]
static AGY_GUARD_CACHE: std::sync::Mutex<std::collections::BTreeMap<AgyGuardKey, (Instant, bool)>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());
/// 가드 결과 기억 상한. 키가 바뀌면(업그레이드) 그 전에 다시 본다.
#[cfg(test)]
#[cfg(unix)]
const AGY_GUARD_TTL: Duration = Duration::from_hours(1);
/// 가드 프로브(`agy --gemini_dir=… mcp list`) 대기 상한. 테스트는 전체 검사의 병렬 부하에서 갓 만든 가짜 스크립트
/// 실행이 5초를 넘겨(2026-10-20 실측 5.1·9.6초) 지원 안 함으로 잘못 판정해 30초로 둔다.
#[cfg(test)]
#[cfg(unix)]
const AGY_GUARD_PROBE_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_secs(30)
} else {
    Duration::from_secs(5)
};

#[cfg(test)]
#[cfg(unix)]
fn agy_gemini_dir_supported_with(exe: &Path, root: &Path) -> bool {
    use krill_proto::os::fs::DirBuilderExt as _;
    if std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(root.join("home"))
        .is_err()
    {
        return false;
    }
    let profile = root.join("profile/.gemini");
    let mut cmd = Command::new(exe);
    cmd.arg(format!("--gemini_dir={}", profile.display()))
        .args(["mcp", "list"])
        .env("HOME", root.join("home"))
        .env("SSH_CONNECTION", "krill")
        .env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1")
        .env(
            "PATH",
            std::ffi::OsStr::from_bytes(crate::shell::login_path()),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let Ok(mut child) = crate::child::spawn(crate::child::own_group(&mut cmd)) else {
        std::fs::remove_dir_all(root).ok();
        return false;
    };
    let deadline = Instant::now() + AGY_GUARD_PROBE_TIMEOUT;
    let supported = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => break false,
        }
    };
    drop(child);
    std::fs::remove_dir_all(root).ok();
    supported
}

fn mk_bin() -> io::Result<PathBuf> {
    let sibling = krill_proto::daemon::sibling_exe("krill")?;
    if sibling.exists() {
        return Ok(sibling);
    }
    let exe = std::env::current_exe()?;
    if let Some(parent) = exe
        .parent()
        .and_then(Path::parent)
        .map(|p| p.join("krill"))
        .filter(|p| p.exists())
    {
        return Ok(parent);
    }
    // 통합·단위 테스트 바이너리(`target/debug/deps/...`)에서 `krill`가 아직 없을 때도 canonicalize가 성공하게 한다.
    Ok(exe)
}

/// 모든 세션(셸·에이전트)의 자식 환경에 더하는 값. 설치한 전역 hook은 `MK_PANE_ID`가 있을 때만 `krill hook`을 부르고
/// (그 밖에서는 no-op), `krill hook`은 `KRILL_STATE_DIR`의 소켓·spool을 쓴다. 세션 귀속은 값이 아니라 PID 계보로 한다.
pub fn pane_env(session: krill_proto::SessionId) -> Vec<(Vec<u8>, Vec<u8>)> {
    pane_env_in(session, krill_proto::daemon::state_dir().as_deref())
}

pub(crate) fn pane_env_in(
    session: krill_proto::SessionId,
    state: Option<&Path>,
) -> Vec<(Vec<u8>, Vec<u8>)> {
    pane_env_with_socket(
        session,
        state,
        std::env::var_os("KRILL_SOCKET_DIR").as_deref(),
    )
}

fn pane_env_with_socket(
    session: krill_proto::SessionId,
    state: Option<&Path>,
    socket_dir: Option<&std::ffi::OsStr>,
) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut env = vec![
        (b"MK_PANE_ID".to_vec(), session.0.to_string().into_bytes()),
        // Codex(HERDR_ENV=1)와 Pi(PI_CLIPBOARD_OSC52=1)가 호스트 클립보드 성공 뒤에도 OSC 52를 내보내
        // 원격 krill-app 클라이언트가 Event::ClipboardStore -> Clipboard 프레임을 받게 한다.
        (b"HERDR_ENV".to_vec(), b"1".to_vec()),
        (b"PI_CLIPBOARD_OSC52".to_vec(), b"1".to_vec()),
    ];
    if let Some(socket_dir) = socket_dir {
        env.push((b"KRILL_SOCKET_DIR".to_vec(), socket_dir.as_bytes().to_vec()));
    }
    if let Ok(executable) = mk_bin() {
        env.push((
            b"KRILL_CLI".to_vec(),
            executable.as_os_str().as_bytes().to_vec(),
        ));
    }
    if let Some(state) = state {
        env.push((
            b"KRILL_STATE_DIR".to_vec(),
            state.as_os_str().as_bytes().to_vec(),
        ));
    }
    env
}

/// 프로그램 실행 파일 식별자가 `name`인가(`/opt/bin/codex`, `agy.exe`, `antigravity` 등 정규화 포함).
fn is(profile: &Profile, name: &str) -> bool {
    profile
        .program()
        .is_some_and(|p| krill_proto::agent::executable_id(p) == name)
}

/// Codex 프로필이면 프로그램 바로 뒤에 `-c` hook을 넣은 사본. 명령은 설치가 끝난(`complete`, trust 등록 포함)
/// receipt의 것 그대로다. Codex가 아니거나 receipt가 없거나 깨졌으면 `None`(hook 없이 띄운다).
/// trust는 `CODEX_HOME`마다 따로라 `env`(계정 적용 뒤 실행 env)가 가리키는 계정 홈에도 그 명령을 신뢰시킨다.
fn codex_hooks(
    profile: &Profile,
    state: Option<&Path>,
    env: &[(Vec<u8>, Vec<u8>)],
) -> io::Result<Option<Profile>> {
    if !is(profile, "codex") {
        return Ok(None);
    }
    let receipt = state
        .and_then(|state| std::fs::read(hooks::receipt(state, Agent::Codex)).ok())
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
    let Some(receipt) =
        receipt.filter(|r| r.get("complete").and_then(serde_json::Value::as_bool) == Some(true))
    else {
        return Ok(None);
    };
    let Some(command) = receipt
        .pointer("/codex/command")
        .and_then(serde_json::Value::as_str)
    else {
        return Ok(None);
    };
    if command.starts_with(hooks::POWERSHELL_CODEX_PREFIX) && batch_launcher(profile, env) {
        // Receipts from before the direct Windows command: npm's codex.cmd cannot carry its eight
        // flags through cmd.exe (8191 characters). Launch without hooks until it is reinstalled.
        tracing::warn!("codex hooks skipped: reinstall them with `krill hook install codex`");
        return Ok(None);
    }
    codex::ensure_trust(
        profile.program(),
        receipt
            .pointer("/codex/path")
            .and_then(serde_json::Value::as_str),
        command,
        env,
    )?;
    let added = receipt
        .pointer("/codex/added")
        .and_then(serde_json::Value::as_object)
        .filter(|m| !m.is_empty());
    let args = if let Some(added) = added {
        let quoted = serde_json::Value::String(command.to_owned()).to_string();
        Agent::Codex
            .events()
            .iter()
            .filter(|event| {
                let mut snake = String::new();
                for (i, ch) in event.chars().enumerate() {
                    if ch.is_ascii_uppercase() && i > 0 {
                        snake.push('_');
                    }
                    snake.push(ch.to_ascii_lowercase());
                }
                added
                    .keys()
                    .any(|key| hooks::codex_session_event(key).is_some_and(|event| event == snake))
            })
            .flat_map(|event| {
                [
                    "-c".to_owned(),
                    format!("hooks.{event}=[{{hooks=[{{type=\"command\",command={quoted}}}]}}]"),
                ]
            })
            .collect()
    } else {
        hooks::codex_args(command)
    };
    let mut profile = profile.clone();
    profile.launch.splice(1..1, args);
    Ok(Some(profile))
}

/// Whether Windows starts this profile's program through cmd.exe (an npm `.cmd`/`.bat` shim).
fn batch_launcher(profile: &Profile, env: &[(Vec<u8>, Vec<u8>)]) -> bool {
    if !cfg!(windows) {
        return false;
    }
    let path = env
        .iter()
        .rev()
        .find(|(key, _)| key.eq_ignore_ascii_case(b"PATH"))
        .map(|(_, value)| std::ffi::OsStr::from_bytes(value).to_owned())
        .or_else(|| std::env::var_os("PATH"))
        .unwrap_or_default();
    profile
        .program()
        .and_then(|program| krill_proto::agent::which(program, &path))
        .and_then(|exe| exe.extension().map(std::ffi::OsStr::to_ascii_lowercase))
        .is_some_and(|ext| ext == "cmd" || ext == "bat")
}

/// 로그인 셸 실행([`Shell::Login`])을 에이전트 실행으로 바꾼다. env는 건드리지 않는다.
fn wrap(profile: &Profile, permission: Permission, login: Launch) -> Launch {
    wrap_account(profile, permission, login, None)
}

#[cfg(unix)]
enum ProbedLoginEnv {
    /// Keep legacy `-l -i -c` launch without probing (used by unit tests with synthetic shells).
    Skip,
    /// Login shell environment probe succeeded.
    Ready(Vec<(Vec<u8>, Vec<u8>)>),
    /// Login shell environment probe failed or timed out; try standard fallback PATH before `-l -i -c`.
    Unavailable,
}

/// Runs a short probe command (`--version`) in the user's login/interactive shell PATH without
/// `PREFLIGHT`'s fallback `exec "$SHELL" -l`, so non-zero exit statuses propagate directly.
#[cfg(unix)]
fn wrap_probe(profile: &Profile, login: Launch) -> Launch {
    let Launch { mut argv, env } = login;
    argv.truncate(1);
    // `+m` disables interactive job control so `zsh -l -i` running in its own process group
    // (`own_group`) does not call `tcsetpgrp` and stop on `SIGTTOU` when a controlling TTY exists.
    argv.extend(
        ["-l", "-i", "+m", "-c", PROBE_PREFLIGHT, WRAPPER_ARG0]
            .into_iter()
            .map(|s| s.as_bytes().to_vec()),
    );
    argv.extend(
        profile
            .argv(Permission::Manual)
            .into_iter()
            .map(String::into_bytes),
    );
    Launch { argv, env }
}

fn wrap_account(
    profile: &Profile,
    permission: Permission,
    login: Launch,
    account: Option<&LaunchAccount>,
) -> Launch {
    #[cfg(unix)]
    let fast_env = if cfg!(test) {
        ProbedLoginEnv::Skip
    } else {
        match crate::shell::login_env() {
            Some(env) => ProbedLoginEnv::Ready(env),
            None => ProbedLoginEnv::Unavailable,
        }
    };
    #[cfg(unix)]
    return wrap_account_with_probed_env(profile, permission, login, account, fast_env);
    #[cfg(not(unix))]
    wrap_account_inner(profile, permission, login, account)
}

#[cfg(unix)]
fn wrap_account_with_probed_env(
    profile: &Profile,
    permission: Permission,
    mut login: Launch,
    account: Option<&LaunchAccount>,
    probed_env: ProbedLoginEnv,
) -> Launch {
    skills::prepare(Some(profile), &login, account);
    let hint = format!(
        "{}: not installed. install: {}",
        profile.program().unwrap_or_default(),
        profile.install_command()
    );
    let mut agent_argv = profile.argv(permission);
    if is(profile, "codex")
        && std::env::var_os("KRILL_CODEX_ISOLATE").is_none_or(|v| v != "0")
        && !agent_argv.iter().skip(1).any(|a| {
            matches!(a.as_str(), "--no-daemon" | "agents" | "queue" | "--remote")
                || a.starts_with("--remote=")
        })
        && codex::no_daemon_supported(profile.program())
    {
        agent_argv.insert(1, "--no-daemon".to_owned());
    }
    let fast_flags = match probed_env {
        ProbedLoginEnv::Skip => None,
        ProbedLoginEnv::Ready(env) => prepare_fast_shell(&mut login, profile, Some(env)),
        ProbedLoginEnv::Unavailable => prepare_fast_shell(&mut login, profile, None),
    };
    let Launch { mut argv, env } = login;
    argv.truncate(1);
    let (flag1, flag2) = fast_flags.unwrap_or(("-l", "-i"));
    argv.extend(
        [flag1, flag2, "-c", PREFLIGHT, WRAPPER_ARG0, &hint]
            .into_iter()
            .map(|s| s.as_bytes().to_vec()),
    );
    argv.extend(agent_argv.into_iter().map(String::into_bytes));
    Launch { argv, env }
}

/// 캐시된 로그인 셸 환경(또는 폴백 표준 `PATH`에서 에이전트가 바로 확인될 때)을 `login.env`에 병합하고,
/// 에이전트 시작 시 `.zprofile`·`.zshrc`(`brew shellenv` 등)를 건너뛸 수 있는 2-인자 셸 플래그를 돌려준다.
/// `argv` 인덱스(`-c`=3, `mk-agent`=5, agent=7..)는 `-l -i -c`와 동일하게 유지된다.
#[cfg(unix)]
fn prepare_fast_shell(
    login: &mut Launch,
    profile: &Profile,
    probed: Option<Vec<(Vec<u8>, Vec<u8>)>>,
) -> Option<(&'static str, &'static str)> {
    let shell_name = login
        .argv
        .first()
        .and_then(|a| Path::new(std::ffi::OsStr::from_bytes(a)).file_name())
        .and_then(|n| n.to_str())?;
    let flags = match shell_name {
        "zsh" => ("-f", "+i"),
        "bash" => ("--noprofile", "--norc"),
        _ => return None,
    };
    if let Some(probed_env) = probed {
        crate::shell::merge_login_env(&mut login.env, &probed_env);
        return Some(flags);
    }
    // 로그인 셸 탐침이 실패·타임아웃한 경우(예: 깨진 .zprofile 또는 극심한 syspolicyd 부하):
    // 표준 경로에서 에이전트 실행 파일이 이미 보이면 rc 파일 없이 바로 기동한다.
    let program = profile.program()?;
    let home = login
        .env
        .iter()
        .rev()
        .find(|(k, _)| k.as_slice() == b"HOME")
        .map(|(_, v)| v.as_slice());
    let fallback = crate::shell::fallback_agent_path(home);
    let found = Path::new(program).is_file()
        || krill_proto::agent::which(program, std::ffi::OsStr::from_bytes(&fallback)).is_some();
    if found {
        if let Some((_, v)) = login.env.iter_mut().find(|(k, _)| k.as_slice() == b"PATH") {
            *v = fallback;
        } else {
            login.env.push((b"PATH".to_vec(), fallback));
        }
        return Some(flags);
    }
    None
}

#[cfg(not(unix))]
fn wrap_account_inner(
    profile: &Profile,
    permission: Permission,
    login: Launch,
    account: Option<&LaunchAccount>,
) -> Launch {
    skills::prepare(Some(profile), &login, account);
    let hint = format!(
        "{}: not installed. install: {}",
        profile.program().unwrap_or_default(),
        profile.install_command()
    );
    let mut agent_argv = profile.argv(permission);
    if is(profile, "codex")
        && std::env::var_os("KRILL_CODEX_ISOLATE").is_none_or(|v| v != "0")
        && !agent_argv.iter().skip(1).any(|a| {
            matches!(a.as_str(), "--no-daemon" | "agents" | "queue" | "--remote")
                || a.starts_with("--remote=")
        })
        && codex::no_daemon_supported(profile.program())
    {
        agent_argv.insert(1, "--no-daemon".to_owned());
    }
    windows::wrap(login, &hint, agent_argv, true)
}

#[cfg(test)]
#[cfg(unix)]
mod tests;

#[cfg(test)]
mod executable_account_regressions {
    use super::*;
    #[test]
    fn windows_executable_profiles_keep_recorded_resume_account() {
        let mut profile = krill_proto::agent::Agents::load(None)
            .unwrap()
            .profiles
            .get("claude")
            .unwrap()
            .clone();
        let recorded = LaunchAccount {
            id: "claude-selected".into(),
            env_key: "CLAUDE_CONFIG_DIR".into(),
            dir: String::new(),
        };
        for program in [r"C:\Tools\Claude.EXE", r"C:\Tools\claude.cmd"] {
            profile.launch = vec![program.into()];
            assert_eq!(
                resume_account_in(
                    Path::new("/nonexistent-krill-fixture"),
                    &profile,
                    None,
                    Some(&recorded),
                    None
                ),
                Some(recorded.clone())
            );
        }
    }

    /// An old Windows PowerShell hook receipt would push npm's codex.cmd past cmd.exe's line
    /// limit; launch it without hooks. A native codex.exe keeps them.
    #[cfg(windows)]
    #[test]
    fn codex_hooks_skip_legacy_powershell_command_for_batch_shim() {
        let dir = std::env::temp_dir().join(format!("krill-codex-shim-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(dir.join("hooks")).unwrap();
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let agents = krill_proto::agent::Agents::load(None).unwrap();
        let codex = &agents.profiles["codex"];
        let legacy = format!("{}AAAA", hooks::POWERSHELL_CODEX_PREFIX);
        let r = serde_json::json!({"agent": "codex", "complete": true, "changes": [],
            "codex": {"path": "C:/x/config.toml", "command": legacy, "added": {}}});
        std::fs::write(hooks::receipt(&dir, Agent::Codex), r.to_string()).unwrap();
        let env = [(b"PATH".to_vec(), bin.to_str().unwrap().as_bytes().to_vec())];
        std::fs::write(bin.join("codex.exe"), b"").unwrap();
        assert!(codex_hooks(codex, Some(&dir), &env).unwrap().is_some());
        std::fs::remove_file(bin.join("codex.exe")).unwrap();
        std::fs::write(bin.join("codex.cmd"), b"@echo off\r\n").unwrap();
        assert!(codex_hooks(codex, Some(&dir), &env).unwrap().is_none());
        std::fs::remove_dir_all(dir).ok();
    }
}

#[cfg(all(test, unix))]
mod independent_state_verifier {
    use super::*;
    #[test]
    fn independent_codex_executable_resume_uses_requested_state_not_other_active_account() {
        let root =
            std::env::temp_dir().join(format!("independent-codex-state-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let home = root.join("home");
        let sid = "12345678-1234-4234-8234-123456789abc";
        let mut profile = krill_proto::agent::Agents::load(None)
            .unwrap()
            .profiles
            .get("codex")
            .unwrap()
            .clone();
        profile.launch = vec![r"C:\Tools\Codex.EXE".into()];
        for name in ["state-a", "state-b"] {
            let state = root.join(name);
            let data = state.join("profiles/codex/private");
            std::fs::create_dir_all(data.join("sessions/2026/10/28")).unwrap();
            std::fs::write(
                data.join("sessions/2026/10/28/rollout-only.jsonl"),
                format!(
                    r#"{{"type":"session_meta","payload":{{"id":"{sid}","cwd":"/independent"}}}}"#
                ),
            )
            .unwrap();
            let file = accounts::AccountsFile {
                accounts: vec![accounts::StoredAccount {
                    id: format!("codex-{name}"),
                    provider: "codex".into(),
                    label: name.into(),
                    email: None,
                    profile_dir: data.display().to_string(),
                }],
                ..Default::default()
            };
            let path = accounts::config_path(&home, Some(&state));
            std::fs::write(&path, toml::to_string(&file).unwrap()).unwrap();
        }
        for name in ["state-a", "state-b"] {
            let state = root.join(name);
            let data = state.join("profiles/codex/private");
            let path = accounts::config_path(&home, Some(&state));
            let before = std::fs::read(&path).unwrap();
            let actual = resume_account_in(&home, &profile, Some(&state), None, Some(sid)).unwrap();
            assert_eq!(actual.dir, data.display().to_string());
            assert_eq!(actual.id, format!("codex-{name}"));
            assert_eq!(actual.env_key, "CODEX_HOME");
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn resume_keeps_the_active_account_when_history_is_shared() {
        let root = std::env::temp_dir().join(format!("krill-shared-resume-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let home = root.join("home");
        let state = root.join("state");
        let host = home.join(".claude");
        let session = "11111111-2222-4333-8444-555555555555";
        std::fs::create_dir_all(host.join("projects/repo")).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(host.join(format!("projects/repo/{session}.jsonl")), "{}\n").unwrap();
        let profile_dir = |name: &str| {
            let dir = root.join(name);
            std::fs::create_dir(&dir).unwrap();
            std::os::unix::fs::symlink(host.join("projects"), dir.join("projects")).unwrap();
            dir.display().to_string()
        };
        let stored = |name: &str, dir: String| accounts::StoredAccount {
            id: format!("claude-{name}"),
            provider: "claude".into(),
            label: name.into(),
            email: None,
            profile_dir: dir,
        };
        let first = profile_dir("first");
        let active = profile_dir("active");
        let mut file = accounts::AccountsFile {
            accounts: vec![stored("first", first), stored("active", active.clone())],
            ..Default::default()
        };
        file.active.insert("claude".into(), "claude-active".into());
        std::fs::write(
            accounts::config_path(&home, Some(&state)),
            toml::to_string(&file).unwrap(),
        )
        .unwrap();
        let profile = krill_proto::agent::Agents::load(None)
            .unwrap()
            .profiles
            .get("claude")
            .unwrap()
            .clone();
        let actual = resume_account_in(&home, &profile, Some(&state), None, Some(session)).unwrap();
        assert_eq!(actual.id, "claude-active");
        assert_eq!(actual.dir, active);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn agy_bot_launch_adds_separate_bot_home_and_normalizes_aliases() {
        let root = std::env::temp_dir().join(format!("krilld-agy-bot-home-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let state = root.join("state");
        let bot_home = root.join("bot-home");
        let workspace = root.join("project-ws");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::create_dir_all(&bot_home).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();

        let alias_profile = Profile {
            name: "Antigravity".to_owned(),
            launch: vec!["/usr/local/bin/antigravity".to_owned()],
            yolo_args: vec!["--dangerously-skip-permissions".to_owned()],
            install: String::new(),
            install_windows: String::new(),
            env: std::collections::BTreeMap::new(),
        };
        assert!(is(&alias_profile, "agy"));
        assert!(takes_bot_instructions(&alias_profile));

        let win_profile = Profile {
            launch: vec![r"C:\Tools\agy.exe".to_owned()],
            ..alias_profile.clone()
        };
        assert!(is(&win_profile, "agy"));
        assert!(takes_bot_instructions(&win_profile));

        let mcp = BotMcpLaunchConfig {
            bot_home: Some(bot_home.clone()),
            http_servers: Vec::new(),
            stdio_servers: Vec::new(),
            instructions: Some("# Bot Instructions\n".to_owned()),
        };
        let (launch, _, _) = launch_selected_in_with_bot_mcp(
            &alias_profile,
            Permission::Yolo,
            krill_proto::SessionId(42),
            Some(&state),
            None,
            Some(&workspace),
            Some(&mcp),
        )
        .unwrap();
        let argv: Vec<String> = launch
            .argv
            .iter()
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect();
        let joined = argv.join(" ");
        assert!(
            joined.contains(&format!("--add-dir {}", bot_home.display())),
            "expected separate bot_home --add-dir in agy launch argv: {joined}"
        );
        assert!(
            joined.contains("42-instructions-"),
            "expected instructions dir --add-dir in agy launch argv: {joined}"
        );

        // When cwd == bot_home, do not emit duplicate --add-dir for bot_home.
        let (same_launch, _, _) = launch_selected_in_with_bot_mcp(
            &alias_profile,
            Permission::Yolo,
            krill_proto::SessionId(43),
            Some(&state),
            None,
            Some(&bot_home),
            Some(&mcp),
        )
        .unwrap();
        let same_joined = same_launch
            .argv
            .iter()
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            !same_joined.contains(&format!("--add-dir {}", bot_home.display())),
            "same cwd should not duplicate bot_home --add-dir: {same_joined}"
        );

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn ensure_agy_hooks_installed_respects_platform_guard() {
        let root =
            std::env::temp_dir().join(format!("krill-agy-hooks-platform-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        std::fs::create_dir_all(&root).unwrap();
        let installed =
            ensure_agy_hooks_installed_in(&root, Path::new("/usr/local/bin/krill")).unwrap();
        let hooks_file = root.join(".gemini/config/hooks.json");
        if cfg!(windows) {
            assert!(
                !installed,
                "agy POSIX hooks must never be written on Windows"
            );
            assert!(!hooks_file.exists());
        } else {
            assert!(installed);
            assert!(hooks_file.exists());
        }
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn inject_zsh_env_preserves_custom_zdotdir() {
        let root = std::env::temp_dir().join(format!("krill-zdotdir-keep-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let state = root.join("state");
        std::fs::create_dir_all(&state).unwrap();

        let custom_zdot = b"/home/remote/.config/zsh".to_vec();
        let mut launch = Launch {
            argv: vec![b"/bin/zsh".to_vec(), b"-l".to_vec()],
            env: vec![
                (b"HOME".to_vec(), b"/home/remote".to_vec()),
                (b"ZDOTDIR".to_vec(), custom_zdot.clone()),
            ],
        };
        inject_zsh_env(&mut launch, &state);

        let orig = launch
            .env
            .iter()
            .rev()
            .find(|(k, _)| k == b"KRILL_ORIG_ZDOTDIR")
            .map(|(_, v)| v.as_slice());
        assert_eq!(orig, Some(custom_zdot.as_slice()));

        // Re-injecting onto an already-injected launch must preserve KRILL_ORIG_ZDOTDIR instead of wiping it.
        inject_zsh_env(&mut launch, &state);
        let orig_again = launch
            .env
            .iter()
            .rev()
            .find(|(k, _)| k == b"KRILL_ORIG_ZDOTDIR")
            .map(|(_, v)| v.as_slice());
        assert_eq!(orig_again, Some(custom_zdot.as_slice()));

        std::fs::remove_dir_all(&root).ok();
    }
}
