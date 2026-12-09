//! 세션별 Claude `--settings`와 `UUIDv4`. 사용자 설정은 열지 않는다.
//! 파일은 launch 뒤에도 보존한다(holder와 Claude는 krilld보다 오래 산다).
//! 파일 이름은 `<세션 id>-<uuid>.json`이라 세션이 끝나면(Exited·생성 실패·닫기)
//! 그 세션의 파일만 지우고, krilld 재기동 때는 살아남은 세션의 파일만 남긴다.

use krill_proto::os::ffi::OsStrExt as _;
use krill_proto::os::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt::Write as _;
#[cfg(not(windows))]
use std::fs::File;
use std::fs::{DirBuilder, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;
use std::process::Stdio;
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use krill_proto::SessionId;
use krill_proto::agent::{Permission, Profile, claude};

use super::wrap;
use crate::shell::Launch;

/// 주입 settings 디렉터리(상태 디렉터리 아래). 0700, 파일은 0600.
const DIR: &str = "claude-settings";

#[derive(Debug)]
pub(crate) struct Settings {
    pub id: String,
    pub path: PathBuf,
}

impl Settings {
    pub(crate) fn create(
        state: &Path,
        krill: &Path,
        session: SessionId,
        version: Option<&str>,
    ) -> io::Result<Self> {
        Self::create_named(state, krill, session, version, None)
    }

    /// `--session-id`를 주입하지 않는 실행(`--fork-session`)용 설정 파일.
    /// 파일 이름을 `<세션 id>-fork-<uuid>.json`으로 두어 [`discard`]·[`sweep`]은 세션 소유로 정리하되
    /// [`session_id`] 폴백은 미주입 UUID를 반환하지 않는다(OWE-752).
    pub(crate) fn create_for_fork(
        state: &Path,
        krill: &Path,
        session: SessionId,
        version: Option<&str>,
    ) -> io::Result<Self> {
        Self::create_named(state, krill, session, version, Some("fork"))
    }

    /// `--session-id`를 주입하지 않는 `--resume` 실행용 설정 파일.
    /// 파일 이름을 `<세션 id>-resume-<uuid>.json`으로 두어 [`discard`]·[`sweep`]은 세션 소유로 정리하되
    /// [`session_id`] 폴백은 미주입 UUID를 반환하지 않는다.
    pub(crate) fn create_for_resume(
        state: &Path,
        krill: &Path,
        session: SessionId,
        version: Option<&str>,
    ) -> io::Result<Self> {
        Self::create_named(state, krill, session, version, Some("resume"))
    }

    fn create_named(
        state: &Path,
        krill: &Path,
        session: SessionId,
        version: Option<&str>,
        kind_tag: Option<&str>,
    ) -> io::Result<Self> {
        let dir = state.join(DIR);
        DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        let state = state.canonicalize()?;
        // Windows statusLine은 Git Bash가 실행한다: `\\?\` 접두 없는 경로를 넘긴다(전역 설치와 같은 모양).
        let krill = krill_proto::os::canonicalize(krill)?;
        #[cfg(not(windows))]
        let command = format!(
            "env KRILL_STATE_DIR={} {} hook claude",
            quote(&state)?,
            quote(&krill)?
        );
        #[cfg(windows)]
        let command = krill
            .to_str()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "hook path is not utf-8"))?
            .to_owned();
        let handler = krill_proto::agent::hooks::claude_hook(&command, version);
        let hooks: serde_json::Map<String, serde_json::Value> = claude::events(version)
            .into_iter()
            .map(|event| {
                (
                    event.to_owned(),
                    serde_json::json!([{
                        "matcher": "*", "hooks": [handler]
                    }]),
                )
            })
            .collect();
        let mut root = serde_json::Map::new();
        root.insert("hooks".to_owned(), serde_json::Value::Object(hooks));
        // OWE-701: 프로필별 사용량 기록. 사용자 statusLine은 건드리지 않고(사용자 설정 무변경)
        // 세션별 `--settings`에만 둔다. 실행된 `krill statusline`이 `settings.json`의 사용자
        // 명령을 체인으로 보존한다. `statusLine` 키를 모르는 구버전에는 넣지 않는다.
        if krill_proto::statusline::supports_status_line(version) {
            root.insert(
                "statusLine".to_owned(),
                serde_json::json!({
                    "type": "command",
                    "command": statusline_command(&krill)?,
                }),
            );
        }
        let bytes = serde_json::to_vec(&serde_json::Value::Object(root))?;
        let id = uuid()?;
        let filename = match kind_tag {
            Some(tag) => format!("{}-{tag}-{id}.json", session.0),
            None => format!("{}-{id}.json", session.0),
        };
        let path = state.join(DIR).join(filename);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        if let Err(e) = file.write_all(&bytes) {
            std::fs::remove_file(&path).ok();
            return Err(e);
        }
        Ok(Self { id, path })
    }

    /// 추가 작업 폴더를 `--add-dir` 대신 이 세션 설정의 `permissions.additionalDirectories`로 연다.
    /// Claude Code 2.1.330은 `--add-dir`로 받은 신뢰 안 된 폴더(예: `~/Library/Application Support`
    /// 아래 봇 홈)에 첫 메시지 때 신뢰 확인 창을 띄운다. 설정 파일로 준 폴더에는 묻지 않는다.
    pub(crate) fn add_directories(&self, dirs: &[&Path]) -> io::Result<()> {
        let mut root: serde_json::Map<String, serde_json::Value> =
            serde_json::from_slice(&std::fs::read(&self.path)?)?;
        let list = dirs
            .iter()
            .map(|d| {
                d.to_str().map(serde_json::Value::from).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "directory is not utf-8")
                })
            })
            .collect::<io::Result<Vec<_>>>()?;
        root.insert(
            "permissions".to_owned(),
            serde_json::json!({ "additionalDirectories": list }),
        );
        std::fs::write(&self.path, serde_json::to_vec(&root)?)
    }

    pub(crate) fn launch(
        self,
        profile: &Profile,
        permission: Permission,
        login: Launch,
    ) -> io::Result<Launch> {
        self.check_profile(profile, permission)?;
        let mut launch = wrap(profile, permission, login);
        launch.argv.extend([
            b"--settings".to_vec(),
            self.path.as_os_str().as_bytes().to_vec(),
            b"--session-id".to_vec(),
            self.id.into_bytes(),
        ]);
        Ok(launch)
    }

    pub(crate) fn resume(
        mut self,
        profile: &Profile,
        permission: Permission,
        login: Launch,
        session_id: Option<&str>,
    ) -> io::Result<Launch> {
        self.check_profile(profile, permission)?;
        if let Some(name) = self.path.file_name().and_then(OsStr::to_str)
            && let Some((sid, rest)) = name.strip_suffix(".json").and_then(|s| s.split_once('-'))
            && is_uuid(rest)
            && let Some(parent) = self.path.parent()
        {
            let resume_path = parent.join(format!("{sid}-resume-{rest}.json"));
            if std::fs::rename(&self.path, &resume_path).is_ok() {
                self.path = resume_path;
            }
        }
        let mut launch = wrap(profile, permission, login);
        launch.argv.extend([
            b"--settings".to_vec(),
            self.path.as_os_str().as_bytes().to_vec(),
        ]);
        if let Some(id) = session_id.filter(|s| !s.is_empty()) {
            launch.argv.push(format!("--resume={id}").into_bytes());
        } else {
            // DAEMON-4: bare `--resume` opens an interactive picker TUI; `--continue` resumes the
            // most recent conversation in this cwd non-interactively.
            launch.argv.push(b"--continue".to_vec());
        }
        Ok(launch)
    }

    pub(crate) fn fork(
        mut self,
        profile: &Profile,
        permission: Permission,
        login: Launch,
        session_id: Option<&str>,
    ) -> io::Result<Launch> {
        self.check_profile(profile, permission)?;
        if let Some(name) = self.path.file_name().and_then(OsStr::to_str)
            && let Some((sid, rest)) = name.strip_suffix(".json").and_then(|s| s.split_once('-'))
            && is_uuid(rest)
            && let Some(parent) = self.path.parent()
        {
            let fork_path = parent.join(format!("{sid}-fork-{rest}.json"));
            if std::fs::rename(&self.path, &fork_path).is_ok() {
                self.path = fork_path;
            }
        }
        let mut launch = wrap(profile, permission, login);
        launch.argv.extend([
            b"--settings".to_vec(),
            self.path.as_os_str().as_bytes().to_vec(),
        ]);
        if let Some(id) = session_id.filter(|s| !s.is_empty()) {
            launch.argv.push(format!("--resume={id}").into_bytes());
        } else {
            launch.argv.push(b"--continue".to_vec());
        }
        launch.argv.push(b"--fork-session".to_vec());
        Ok(launch)
    }

    fn check_profile(&self, profile: &Profile, permission: Permission) -> io::Result<()> {
        // 중복 ID·resume은 세션 계약과 충돌한다. 기존 --settings도 조용히 덮어쓰지 않는다.
        if profile.argv(permission).iter().any(|arg| {
            matches!(
                arg.split('=').next(),
                Some(
                    "--settings"
                        | "--session-id"
                        | "--resume"
                        | "--continue"
                        | "--fork-session"
                        | "-r"
                        | "-c"
                )
            )
        }) {
            std::fs::remove_file(&self.path).ok();
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "claude profile conflicts with session settings",
            ));
        }
        Ok(())
    }
}

/// Returns `true` when Claude CLI has persisted a non-empty conversation JSONL file for
/// `session_id` (either at `transcript_path` or under `<config_dir>/projects/*/<session_id>.jsonl`).
///
/// Used before passing `--resume=<session_id>` so 0-turn dormant sessions launch fresh instead of
/// crashing with `No conversation found with session ID` and falling through to a raw shell (`B-04`).
pub(crate) fn conversation_jsonl_exists(
    session_id: &str,
    transcript_path: Option<&str>,
    config_dir: Option<&Path>,
) -> bool {
    let trimmed_id = session_id.trim();
    if let Some(tp) = transcript_path.map(str::trim).filter(|s| !s.is_empty())
        && std::fs::metadata(tp).is_ok_and(|m| m.is_file() && m.len() > 0)
    {
        return true;
    }
    if trimmed_id.is_empty()
        || trimmed_id.contains('/')
        || trimmed_id.contains('\\')
        || trimmed_id.contains("..")
    {
        return false;
    }
    let resolved_dir = config_dir
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .or_else(|| {
            std::env::var_os("CLAUDE_CONFIG_DIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| Some(crate::usage::accounts::default_home().join(".claude")));
    let Some(base) = resolved_dir else {
        return false;
    };
    let projects_dir = base.join("projects");
    let Ok(entries) = std::fs::read_dir(&projects_dir) else {
        return false;
    };
    let filename = format!("{trimmed_id}.jsonl");
    for entry in entries.flatten() {
        let candidate = entry.path().join(&filename);
        if std::fs::metadata(&candidate).is_ok_and(|m| m.is_file() && m.len() > 0) {
            return true;
        }
    }
    false
}

/// 세션 `id`의 settings 파일 이름에서 사전 발급한 `<uuid>`를 찾는다.
/// `--session-id`를 주입하지 않은 `<id>-fork-<uuid>.json`은 제외한다(OWE-752).
pub(crate) fn session_id(state: &Path, id: SessionId) -> Option<String> {
    let dir = std::fs::read_dir(state.join(DIR)).ok()?;
    for entry in dir.flatten() {
        let name = entry.file_name();
        if owner(&name) == Some(id)
            && let Some((_, uuid)) = name
                .to_str()
                .and_then(|s| s.strip_suffix(".json"))
                .and_then(|s| s.split_once('-'))
            && is_uuid(uuid)
        {
            return Some(uuid.to_owned());
        }
    }
    None
}

/// 세션 `id`의 settings 파일을 지운다. 살아 있는 세션의 파일은 호출자가 지우지 않는다.
/// 파일이 없어도 성공이다. 디렉터리가 없거나 못 읽어도 성공이다(정리 실패가 세션 닫기를 막지 않는다).
pub(crate) fn discard(state: &Path, id: SessionId) {
    let Ok(dir) = std::fs::read_dir(state.join(DIR)) else {
        return;
    };
    for entry in dir.flatten() {
        if owner(&entry.file_name()) == Some(id) {
            remove_entry(&entry.path()).ok();
        }
    }
}

/// 살아 있는 세션(`live`)에 속하지 않은 `<id>-<uuid>.json`을 지운다.
/// 이름이 형식에 맞지 않으면 남긴다(다른 파일·구버전 `<uuid>.json`은 건드리지 않는다).
/// 디렉터리가 없거나 못 읽으면 0을 돌려준다.
pub(crate) fn sweep(state: &Path, live: &[SessionId]) -> usize {
    let Ok(dir) = std::fs::read_dir(state.join(DIR)) else {
        return 0;
    };
    let mut removed = 0;
    for entry in dir.flatten() {
        let Some(sid) = owner(&entry.file_name()) else {
            continue;
        };
        if live.contains(&sid) {
            continue;
        }
        if remove_entry(&entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// 파일은 지우고, 봇 지침 폴더는 안의 링크를 따라가지 않고 통째로 지운다.
fn remove_entry(path: &Path) -> io::Result<()> {
    if std::fs::symlink_metadata(path)?.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

/// 봇 지침을 `claude-settings/<세션 id>-instructions-<uuid>.md`(`0o600`)에 쓴다. 세션이 끝나면
/// [`discard`]·[`sweep`]이 지운다. 경로로 넘겨 프로세스 목록과 인자 길이 제한을 피한다(Orca `acp-instructions`).
pub(crate) fn create_instructions_file(
    state: &Path,
    session: SessionId,
    text: &str,
) -> io::Result<PathBuf> {
    let dir = state.join(DIR);
    DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    let path = dir.join(format!("{}-instructions-{}.md", session.0, uuid()?));
    write_new_0600(&path, text.as_bytes())?;
    Ok(path)
}

/// 봇 지침용 빈 폴더 `claude-settings/<세션 id>-instructions-<uuid>/`(`0o700`). 세션이 끝나면 지운다.
pub(crate) fn create_instructions_dir(state: &Path, session: SessionId) -> io::Result<PathBuf> {
    let dir = state.join(DIR);
    DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    let path = dir.join(format!("{}-instructions-{}", session.0, uuid()?));
    DirBuilder::new().mode(0o700).create(&path)?;
    Ok(path)
}

pub(crate) fn write_new_0600(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    if let Err(e) = file.write_all(bytes) {
        std::fs::remove_file(path).ok();
        return Err(e);
    }
    Ok(())
}

/// Creates a `0o600` per-session Pi extension `<session_id>-pi-mcp-<uuid>.ts` that registers
/// bot MCP servers via `pi.registerMcpServer()` using `KRILL_PI_MCP_SERVERS` from process env
/// (immediately deleting the env var so child shell tools never inherit bearer tokens).
/// Cleaned up automatically by `discard`/`sweep`.
pub(crate) fn create_pi_mcp_extension(state: &Path, session: SessionId) -> io::Result<PathBuf> {
    const SCRIPT: &str = r#"// Krill managed per-session Pi MCP registration extension.
const KEPT = Symbol.for("krill.pi.mcp.servers");
export default function (pi) {
  if (process.env.KRILL_PI_MCP_SERVERS) {
    globalThis[KEPT] = process.env.KRILL_PI_MCP_SERVERS;
    delete process.env.KRILL_PI_MCP_SERVERS;
  }
  const raw = globalThis[KEPT];
  if (!raw || typeof pi?.registerMcpServer !== "function") return;
  let servers;
  try {
    servers = JSON.parse(raw);
  } catch {
    return;
  }
  for (const [name, config] of Object.entries(servers)) {
    try {
      pi.registerMcpServer(name, config);
    } catch (error) {
      console.error(`Krill could not register MCP server ${name}:`, error);
    }
  }
}
"#;
    let dir = state.join(DIR);
    DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    let path = dir.join(format!("{}-pi-mcp-{}.ts", session.0, uuid()?));
    write_new_0600(&path, SCRIPT.as_bytes())?;
    Ok(path)
}

/// Creates a `0o600` per-session `--mcp-config <path>` file inside `claude-settings/` named
/// `<session_id>-mcp-<uuid>.json` so `discard`/`sweep` automatically clean it up on exit.
pub(crate) fn create_mcp_config(
    state: &Path,
    session: SessionId,
    http_servers: &[crate::agent::BotMcpHttpServer],
    stdio_servers: &[crate::agent::BotMcpStdioServer],
) -> io::Result<PathBuf> {
    let dir = state.join(DIR);
    DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    let mut servers = serde_json::Map::new();
    for srv in http_servers {
        let mut obj = serde_json::Map::new();
        obj.insert("type".to_owned(), serde_json::json!("http"));
        obj.insert("url".to_owned(), serde_json::json!(srv.url));
        if !srv.bearer_token.is_empty() {
            obj.insert(
                "headers".to_owned(),
                serde_json::json!({
                    "Authorization": format!("Bearer {}", srv.bearer_token)
                }),
            );
        }
        servers.insert(srv.id.clone(), serde_json::Value::Object(obj));
    }
    for srv in stdio_servers {
        let Some((prog, args)) = srv.command.split_first() else {
            continue;
        };
        let mut obj = serde_json::Map::new();
        obj.insert("type".to_owned(), serde_json::json!("stdio"));
        obj.insert("command".to_owned(), serde_json::json!(prog));
        if !args.is_empty() {
            obj.insert("args".to_owned(), serde_json::json!(args));
        }
        if !srv.env.is_empty() {
            let env_map: serde_json::Map<String, serde_json::Value> = srv
                .env
                .iter()
                .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
                .collect();
            obj.insert("env".to_owned(), serde_json::Value::Object(env_map));
        }
        servers.insert(srv.id.clone(), serde_json::Value::Object(obj));
    }
    let payload = serde_json::json!({ "mcpServers": servers });
    let bytes = serde_json::to_vec(&payload)?;
    let id = uuid()?;
    let path = state.join(DIR).join(format!("{}-mcp-{id}.json", session.0));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    if let Err(e) = file.write_all(&bytes) {
        std::fs::remove_file(&path).ok();
        return Err(e);
    }
    Ok(path)
}

fn is_uuid(uuid: &str) -> bool {
    uuid.len() == 36
        && uuid.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

/// `<세션 id>-<uuid>.json`, `<세션 id>-fork-<uuid>.json`, `<세션 id>-mcp-<uuid>.json`,
/// 또는 `<세션 id>-pi-mcp-<uuid>.ts`의 세션 id.
/// uuid 자리가 36자 `8-4-4-4-12` 16진이 아니면 `None`이라
/// 첫 덩어리가 전부 숫자인 구버전 `<uuid>.json`을 세션 파일로 오인하지 않는다.
/// 봇 지침 파일(`<세션 id>-instructions-<uuid>.md`)과 폴더(`<세션 id>-instructions-<uuid>`)도 같은 세션 것이다.
fn owner(name: &OsStr) -> Option<SessionId> {
    let name = name.to_str()?;
    let (sid, uuid) = if let Some(stem) = name.strip_suffix(".json") {
        let (sid, rest) = stem.split_once('-')?;
        let uuid = rest
            .strip_prefix("fork-")
            .or_else(|| rest.strip_prefix("resume-"))
            .or_else(|| rest.strip_prefix("mcp-"))
            .unwrap_or(rest);
        (sid, uuid)
    } else if let Some(stem) = name.strip_suffix(".ts") {
        let (sid, rest) = stem.split_once('-')?;
        (sid, rest.strip_prefix("pi-mcp-")?)
    } else {
        let stem = name.strip_suffix(".md").unwrap_or(name);
        let (sid, rest) = stem.split_once('-')?;
        (sid, rest.strip_prefix("instructions-")?)
    };
    if !is_uuid(uuid) || !sid.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    sid.parse().ok().map(SessionId)
}

#[cfg(not(windows))]
fn quote(path: &Path) -> io::Result<String> {
    let text = path
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "hook path is not utf-8"))?;
    Ok(format!("'{}'", text.replace('\'', "'\\''")))
}

/// 데몬 세션용 statusline 명령. 체인 없음(프로필 폴더에 사용자 설정이 없다).
/// 실행된 `krill statusline`이 사용자 슬롯을 보면 체인으로 보존한다.
fn statusline_command(krill: &Path) -> io::Result<String> {
    Ok(krill_proto::statusline::install_command(
        krill
            .to_str()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "hook path is not utf-8"))?,
    ))
}

fn uuid() -> io::Result<String> {
    let mut bytes = [0_u8; 16];
    #[cfg(not(windows))]
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    #[cfg(windows)]
    {
        use ring::rand::SecureRandom as _;
        ring::rand::SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| io::Error::other("OS random source unavailable"))?;
    }
    let version = bytes.get_mut(6).ok_or(io::ErrorKind::InvalidData)?;
    *version = (*version & 0x0f) | 0x40;
    let variant = bytes.get_mut(8).ok_or(io::ErrorKind::InvalidData)?;
    *variant = (*variant & 0x3f) | 0x80;
    let mut id = String::new();
    for (i, b) in bytes.into_iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            id.push('-');
        }
        write!(id, "{b:02x}").map_err(io::Error::other)?;
    }
    Ok(id)
}

type VersionKey = (PathBuf, super::codex::Stamp);
static VERSIONS: Mutex<BTreeMap<VersionKey, (Instant, String)>> = Mutex::new(BTreeMap::new());
const VERSION_TTL: Duration = Duration::from_hours(1);

/// 로그인 셸로 `--version`을 묻는 데 세션 생성마다 100ms 넘게 들어, 같은 실행 파일(경로·도장)이면
/// [`VERSION_TTL`] 동안 다시 묻지 않는다. 경로를 못 찾으면(별칭·함수) 매번 묻는다.
// ponytail: 파일은 그대로인데 가리키는 버전만 바뀌는 shim(mise·asdf)은 최대 TTL 동안 이전 버전 기준 settings를 받는다.
pub(crate) fn probe(profile: &Profile, login: &Launch) -> Option<String> {
    let program = profile.program()?;
    let key = krill_proto::agent::which(
        program,
        &super::codex::search_path(Some(Path::new(program))),
    )
    .map(|exe| {
        let stamp = super::codex::stamp(&exe);
        (exe, stamp)
    });
    if let Some(key) = &key
        && let Some((at, version)) = crate::session::lock(&VERSIONS).get(key)
        && at.elapsed() < VERSION_TTL
    {
        return Some(version.clone());
    }
    let version = probe_now(profile, login)?;
    if let Some(key) = key {
        let mut cache = crate::session::lock(&VERSIONS);
        if cache.len() >= 64 {
            cache.pop_first();
        }
        cache.insert(key, (Instant::now(), version.clone()));
    }
    Some(version)
}

/// 실제와 같은 login/interactive 셸의 PATH·환경에서 버전을 읽는다. 5초 안에 못 읽으면 보수적 집합.
fn probe_now(profile: &Profile, login: &Launch) -> Option<String> {
    probe_now_with_timeout(profile, login, Duration::from_secs(5))
}

fn probe_now_with_timeout(profile: &Profile, login: &Launch, timeout: Duration) -> Option<String> {
    let mut profile = profile.clone();
    profile.launch = vec![profile.program()?.to_owned(), "--version".into()];
    #[cfg(unix)]
    let launch = super::wrap_probe(&profile, login.clone());
    #[cfg(unix)]
    let (program, args) = launch.argv.split_first()?;
    #[cfg(unix)]
    let mut command = Command::new(OsStr::from_bytes(program));
    #[cfg(windows)]
    let mut command = super::windows::command(OsStr::new(profile.program()?), login.env.clone())?;
    #[cfg(windows)]
    command.arg("--version");
    #[cfg(unix)]
    command
        .args(args.iter().map(|a| OsStr::from_bytes(a)))
        .env_clear()
        .envs(
            launch
                .env
                .iter()
                .map(|(k, v)| (OsStr::from_bytes(k), OsStr::from_bytes(v))),
        );
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let deadline = Instant::now() + timeout;
    let mut child = crate::child::spawn(crate::child::own_group(&mut command)).ok()?;
    let stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut text = String::new();
        tx.send(stdout.take(4096).read_to_string(&mut text).map(|_| text))
            .ok();
    });
    let out = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    let Ok(Ok(text)) = out else {
        return None;
    };
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            _ => break None,
        }
    };
    drop(child);
    if !status.is_some_and(|s| s.success()) {
        return None;
    }
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
#[cfg(unix)]
mod tests;

#[cfg(all(test, windows))]
mod windows_tests {
    #[test]
    fn session_settings_use_native_exec_hook_and_os_random_uuid() {
        let state = std::env::temp_dir().join(format!("owe917-settings-{}", std::process::id()));
        std::fs::create_dir_all(&state).unwrap();
        let exe = state.join("krill 한글 '$`.exe");
        std::fs::write(&exe, b"MZ").unwrap();
        let settings =
            super::Settings::create(&state, &exe, krill_proto::SessionId(17), None).unwrap();
        assert!(super::is_uuid(&settings.id));
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&settings.path).unwrap()).unwrap();
        let handler = &value["hooks"]["PreToolUse"][0]["hooks"][0];
        assert_eq!(
            std::path::Path::new(handler["command"].as_str().unwrap()),
            krill_proto::os::canonicalize(&exe).unwrap()
        );
        // statusLine은 Git Bash가 실행하므로 `\\?\` 접두 없는 경로를 쓴다.
        let status_line = value["statusLine"]["command"].as_str().unwrap_or_default();
        assert!(!status_line.contains(r"\\?\"), "{status_line}");
        assert_eq!(handler["args"], serde_json::json!(["hook", "claude"]));
        let statusline = value["statusLine"]["command"].as_str().unwrap();
        assert!(
            !statusline.contains(r"\\?\"),
            "Git Bash cannot run a verbatim path"
        );
        assert_eq!(
            krill_proto::statusline::classify_command(
                statusline,
                krill_proto::os::canonicalize(&exe)
                    .unwrap()
                    .to_str()
                    .unwrap()
            ),
            krill_proto::statusline::OwnCommand::Bare
        );
        std::fs::remove_dir_all(state).ok();
    }
}
