//! MK-099 · MK-131: 원격 krilld + SSH Unix 소켓 포워딩(M6).
//!
//! `krill` CLI와 `krill-app`의 Connection Manager(`HostManager`)가 공유하는 SSH 터널 계층.
//! UI 계층에는 이 모듈의 타입을 직접 노출하지 않고 [`crate::HostTarget`]과 [`crate::HostManager`]만
//! 노출해 추후 MK-130(iroh QUIC)이 같은 타깃 추상화에 로컬 포워딩 소켓만 꽂을 수 있게 한다.

use std::ffi::OsString;
#[cfg(unix)]
use std::hash::{Hash as _, Hasher as _};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
#[cfg(unix)]
use std::process::{Child, Command, Stdio};
#[cfg(unix)]
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use krill_proto::daemon::{self, Connection};
use krill_proto::ipc::ClientHello;
use krill_proto::os::fs::DirBuilderExt as _;
use krill_proto::os::net::{UnixListener, UnixStream};
use serde::{Deserialize, Serialize};

/// A path belongs to one host namespace. Never canonicalize remote paths locally.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HostPath {
    pub host: crate::HostId,
    pub path: PathBuf,
}

impl HostPath {
    pub fn new(host: crate::HostId, path: impl Into<PathBuf>) -> Self {
        Self {
            host,
            path: path.into(),
        }
    }

    /// Preflight an operation requiring two endpoint transports before doing IO.
    pub fn validate_transfer_to(&self, destination: &Self) -> io::Result<()> {
        reject_double_remote(&self.host, &destination.host)
    }

    /// Operations backed by the local filesystem must refuse remote paths up front.
    pub fn local_path(&self) -> io::Result<&Path> {
        if self.host.is_remote() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "this operation requires a local workspace",
            ));
        }
        Ok(&self.path)
    }
}

/// Two remote endpoints need a relay protocol that is not implemented yet.
pub fn reject_double_remote(origin: &crate::HostId, destination: &crate::HostId) -> io::Result<()> {
    if origin.is_remote() && destination.is_remote() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "operations between two remote hosts are not supported",
        ));
    }
    Ok(())
}

/// 포워더(ssh 또는 `KRILL_SSH_BIN`)가 local 소켓을 열 때까지 기다리는 상한.
#[cfg(unix)]
const READY_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(unix)]
const READY_POLL: Duration = Duration::from_millis(20);
/// 이보다 오래된 포워딩 소켓만 잔재로 본다. 다른 프로세스가 막 bind한(아직 listen 전) 소켓을 지우지 않게.
#[cfg(unix)]
const STALE_FORWARD_AGE: Duration = Duration::from_secs(60);
/// 터널 소켓 Hello 읽기·쓰기 상한. 바쁜 원격 호스트나 Windows 브리지에서도
/// 일시 지연으로 끊기지 않도록 로컬 `daemon::HELLO_TIMEOUT`(5초)보다 넉넉하게 둔다.
pub const HELLO_TIMEOUT: Duration = Duration::from_secs(12);
/// 파일명에 쓸 호스트명 상한(UDS 104바이트 제한 여유).
const HOST_SLUG_MAX: usize = 24;
const HOSTS_FILE: &str = "hosts.toml";
/// 터널 ssh의 원격 명령. stdin(부모가 쥔 파이프)이 닫힐 때까지 기다린다.
const TUNNEL_KEEPALIVE: &str = "cat >/dev/null";
/// [`remote_query`] 둘째 줄 표식: 원격에 krill이 없다.
const MISSING_MARK: &str = "__KRILL_MISSING__";
/// [`remote_query`] 둘째 줄 표식: 원격 `krill ls`가 실패했다(뒤에 오류 첫 줄).
const WAKE_FAILED_MARK: &str = "__KRILL_WAKE_FAILED__";

static TUNNEL_SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// SSH 접속 옵션(목적지, 포트, 키 파일, 원격 소켓).
///
/// `Tunnel`·연결 테스트·접속 명령·원격 `$HOME` 조회가 같은 argv 빌더를 공유한다.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshOptions {
    pub destination: String,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub identity_file: Option<String>,
    #[serde(default)]
    pub remote_socket: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct HostsFile {
    #[serde(default)]
    hosts: Vec<HostEntry>,
}

#[derive(Debug, Clone, Deserialize)]
struct HostEntry {
    #[serde(default)]
    id: String,
    #[serde(default)]
    label: String,
    destination: String,
    #[serde(default)]
    port: Option<u16>,
    #[serde(default)]
    identity_file: Option<String>,
    #[serde(default)]
    remote_socket: Option<String>,
}

impl SshOptions {
    pub fn new(destination: impl Into<String>) -> Self {
        Self {
            destination: destination.into(),
            port: None,
            identity_file: None,
            remote_socket: None,
        }
    }

    /// 목적지·포트·키 파일·원격 소켓 값의 인젝션 및 형식 유효성을 검사한다.
    pub fn validate(&self) -> io::Result<()> {
        if !valid_host(&self.destination) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid SSH destination: {}", self.destination),
            ));
        }
        if self.port == Some(0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid SSH port: 0",
            ));
        }
        if let Some(id_file) = &self.identity_file {
            let trimmed = id_file.trim();
            if !trimmed.is_empty() && !valid_identity_file(trimmed) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid SSH identity_file: {trimmed}"),
                ));
            }
        }
        if let Some(sock) = &self.remote_socket {
            let trimmed = sock.trim();
            if !trimmed.is_empty() && !valid_remote_socket(trimmed) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid remote_socket: {trimmed}"),
                ));
            }
        }
        Ok(())
    }

    /// 안정성용 기본 옵션(`ServerAliveInterval=15`, `ServerAliveCountMax=3`, `ConnectTimeout`)과
    /// 포트(`-p`)·키 파일(`-i`)을 조립하는 공통 argv 빌더.
    pub fn common_args(&self, connect_timeout_secs: u16) -> Vec<String> {
        let effective = effective_config(&self.destination, self.port);
        self.common_args_with_config(connect_timeout_secs, effective.as_deref())
    }

    fn common_args_with_config(
        &self,
        connect_timeout_secs: u16,
        effective: Option<&str>,
    ) -> Vec<String> {
        // 모든 호출이 비대화형이다: 비밀번호·ASKPASS 창을 띄우지 않고 바로 실패한다.
        let mut args = vec!["-o".to_owned(), "BatchMode=yes".to_owned()];
        // 사용자가 StrictHostKeyChecking을 정하지 않았음을 `ssh -G`로 확인했을 때만 accept-new를 붙인다.
        // `ssh -G`가 실패하면 fail-closed로 두어 `~/.ssh/config`의 명시 설정을 CLI 플래그로 덮어쓰지 않는다.
        if effective.is_some_and(|cfg| !user_sets_host_key_checking(cfg)) {
            args.extend([
                "-o".to_owned(),
                "StrictHostKeyChecking=accept-new".to_owned(),
            ]);
        }
        args.extend([
            "-o".to_owned(),
            "SendEnv=-*".to_owned(),
            "-o".to_owned(),
            "ServerAliveInterval=15".to_owned(),
            "-o".to_owned(),
            "ServerAliveCountMax=3".to_owned(),
            "-o".to_owned(),
            format!("ConnectTimeout={connect_timeout_secs}"),
        ]);
        if let Some(port) = self.port {
            args.push("-p".to_owned());
            args.push(port.to_string());
        }
        if let Some(id_file) = &self.identity_file {
            let trimmed = id_file.trim();
            if !trimmed.is_empty() {
                args.push("-i".to_owned());
                args.push(trimmed.to_owned());
            }
        }
        args
    }

    /// 소켓 포워딩 터널(`Tunnel::start`)용 ssh 인자 목록.
    pub fn tunnel_args(&self, local: &Path, remote: &Path) -> Vec<String> {
        self.tunnel_args_with_timeout(local, remote, 10)
    }

    /// 소켓 포워딩 터널(`Tunnel::start`)용 ssh 인자 목록(커스텀 `ConnectTimeout` 지정).
    pub fn tunnel_args_with_timeout(
        &self,
        local: &Path,
        remote: &Path,
        connect_timeout_secs: u16,
    ) -> Vec<String> {
        let effective = effective_config(&self.destination, self.port);
        self.tunnel_args_with_config_and_timeout(
            local,
            remote,
            effective.as_deref(),
            connect_timeout_secs,
        )
    }

    #[cfg(test)]
    fn tunnel_args_with_config(
        &self,
        local: &Path,
        remote: &Path,
        effective: Option<&str>,
    ) -> Vec<String> {
        self.tunnel_args_with_config_and_timeout(local, remote, effective, 10)
    }

    fn tunnel_args_with_config_and_timeout(
        &self,
        local: &Path,
        remote: &Path,
        effective: Option<&str>,
        connect_timeout_secs: u16,
    ) -> Vec<String> {
        let mut args = self.common_args_with_config(connect_timeout_secs, effective);
        let forward = format!("{}:{}", local.display(), remote.display());
        args.extend([
            "-o".to_owned(),
            "ControlMaster=no".to_owned(),
            "-o".to_owned(),
            "ControlPath=none".to_owned(),
            "-o".to_owned(),
            "ExitOnForwardFailure=yes".to_owned(),
            "-o".to_owned(),
            "StreamLocalBindUnlink=yes".to_owned(),
            "-T".to_owned(),
            "-L".to_owned(),
            forward,
            self.destination.clone(),
            // `-N` 대신 stdin을 읽는 원격 명령: 부모(앱·CLI)가 어떻게 죽든 stdin 파이프가 닫히면 ssh가 끝난다.
            // `-N`이면 ssh가 부모 사망을 알 길이 없어 고아로 남았다(ppid 1 터널 누적 실측).
            TUNNEL_KEEPALIVE.to_owned(),
        ]);
        args
    }

    /// 원격 `$HOME`·소켓 번들 조회([`remote_query`])용 ssh 인자 목록.
    pub fn remote_home_args(&self) -> Vec<String> {
        self.remote_home_args_with_timeout(5)
    }

    /// 원격 `$HOME`·소켓 번들 조회([`remote_query`])용 ssh 인자 목록(커스텀 `ConnectTimeout` 지정).
    pub fn remote_home_args_with_timeout(&self, connect_timeout_secs: u16) -> Vec<String> {
        let effective = effective_config(&self.destination, self.port);
        self.remote_home_args_with_config_and_timeout(effective.as_deref(), connect_timeout_secs)
    }

    #[cfg(test)]
    fn remote_home_args_with_config(&self, effective: Option<&str>) -> Vec<String> {
        self.remote_home_args_with_config_and_timeout(effective, 5)
    }

    fn remote_home_args_with_config_and_timeout(
        &self,
        effective: Option<&str>,
        connect_timeout_secs: u16,
    ) -> Vec<String> {
        let mut args = self.common_args_with_config(connect_timeout_secs, effective);
        args.extend([self.destination.clone(), remote_query()]);
        args
    }

    /// 관리형 원격 프로브(OS·아키·홈·버전·소켓 번들, OWE-897)용 ssh 인자 목록.
    pub fn probe_args(&self) -> Vec<String> {
        let mut args = self.common_args(5);
        args.extend([self.destination.clone(), crate::managed::probe_command()]);
        args
    }

    /// 연결 테스트용 ssh 인자 목록.
    #[cfg(test)]
    pub fn test_args(&self) -> Vec<String> {
        let effective = effective_config(&self.destination, self.port);
        self.test_args_with_config(effective.as_deref())
    }

    #[cfg(test)]
    fn test_args_with_config(&self, effective: Option<&str>) -> Vec<String> {
        let mut args = self.common_args_with_config(4, effective);
        args.extend([
            self.destination.clone(),
            "uname -sr && ([ -x \"$HOME/.local/bin/krill\" ] || command -v krill >/dev/null 2>&1) && echo 'krill: ready' || echo 'krill: not installed'".to_owned(),
        ]);
        args
    }

    /// 대화형 터미널 접속 명령용 ssh 인자 목록.
    #[cfg(test)]
    pub fn connect_args(&self) -> Vec<String> {
        let mut args = vec!["-t".to_owned()];
        args.extend(self.common_args(10));
        args.push(self.destination.clone());
        args
    }
}

/// `hosts.toml`에서 `destination`·`label`·`id`가 일치하는 항목을 찾아 포트·키·원격 소켓 옵션을 채운다.
pub fn resolve_host_options(host: &str, state_dir: Option<&Path>) -> io::Result<SshOptions> {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid SSH destination: empty host",
        ));
    }
    if let Some(dir) = state_dir
        && let Ok(text) = std::fs::read_to_string(dir.join(HOSTS_FILE))
        && let Ok(parsed) = toml::from_str::<HostsFile>(&text)
        && let Some(entry) = parsed.hosts.into_iter().find(|h| {
            (!h.destination.is_empty() && h.destination == trimmed)
                || (!h.label.is_empty() && h.label == trimmed)
                || (!h.id.is_empty() && h.id == trimmed)
        })
    {
        let opts = SshOptions {
            destination: entry.destination,
            port: entry.port,
            identity_file: entry.identity_file.filter(|s| !s.trim().is_empty()),
            remote_socket: entry.remote_socket.filter(|s| !s.trim().is_empty()),
        };
        opts.validate()?;
        return Ok(opts);
    }
    let opts = SshOptions::new(trimmed);
    opts.validate()?;
    Ok(opts)
}

/// `ssh` 대신 쓸 프로그램. 테스트에서 가짜 포워더를 주입한다.
pub fn ssh_program() -> OsString {
    std::env::var_os("KRILL_SSH_BIN").unwrap_or_else(|| OsString::from("ssh"))
}

/// 원격 상태 디렉터리 후보(`$HOME` 기준, 탐색 순서): macOS → Linux.
fn remote_state_dirs() -> [String; 2] {
    [
        format!("Library/Application Support/{}", daemon::BUNDLE_ID),
        format!("{}/{}", daemon::LINUX_STATE_PARENT, daemon::BUNDLE_ID),
    ]
}

/// SSH 오류 문자열이 인증 실패(잠긴 `ssh-agent`, 패스프레이즈 미로드 키, `Permission denied (publickey/password)`,
/// 호스트 키 불일치 등)인지 일시적 네트워크 단절과 구분한다.
///
/// 인증 실패 시 빠른 재시도를 반복하면 원격 `fail2ban`/`CrowdSec`이 사용자 IP를 차단하므로
/// [`crate::HostManager`]가 별도 느린 백오프(2분 → 5분 → 10분)로 전환한다.
#[must_use]
pub fn is_ssh_auth_failure(message: &str) -> bool {
    const AUTH_MARKERS: &[&str] = &[
        "permission denied (publickey",
        "permission denied (password",
        "permission denied (keyboard-interactive",
        "permission denied (gssapi",
        "permission denied, please try again",
        "authentication failed",
        "too many authentication failures",
        "no more authentication methods to try",
        "host key verification failed",
        "agent refused operation",
        "sign_and_send_pubkey",
        "the agent has no identities",
        "could not open a connection to your authentication agent",
        "enter passphrase for key",
        "passphrase",
        "load key",
        "no identities",
        "publickey",
    ];
    let lower = message.to_ascii_lowercase();
    // 원격 명령(mkdir/chmod 등)의 파일 권한 오류나 네트워크/데몬 오류와 혼동하지 않도록
    // 일시적 네트워크 오류만 있는 문자열은 제외하고 SSH 인증 패턴을 검사한다.
    let is_remote_fs_perm = lower.contains("permission denied")
        && (lower.contains("mkdir:") || lower.contains("chmod:"));
    if is_remote_fs_perm {
        return false;
    }
    if AUTH_MARKERS.iter().any(|m| lower.contains(m)) {
        return true;
    }
    // `ssh: ... Permission denied` 또는 `user@host: Permission denied.` 형태.
    lower.contains("permission denied")
        && (lower.contains("ssh")
            || lower.contains('@')
            || lower.contains("authenticat")
            || lower.contains("key"))
}

/// 현재 프로세스 환경의 `ssh-agent` 신원 지문을 가볍게 계산한다(잠금 해제·키 추가 감지용).
///
/// `SSH_AUTH_SOCK`이 없거나 `ssh-add -l`을 실행할 수 없으면 `None`. UI 스레드에서 호출하지 않는다.
#[must_use]
pub fn ssh_agent_fingerprint() -> Option<u64> {
    #[cfg(unix)]
    {
        let sock = std::env::var_os("SSH_AUTH_SOCK")?;
        if sock.is_empty() {
            return None;
        }
        let prog =
            std::env::var_os("KRILL_SSH_ADD_BIN").unwrap_or_else(|| OsString::from("ssh-add"));
        let args = vec!["-l".to_owned()];
        let out = crate::managed::run_piped_command_with_timeout(
            &prog,
            &args,
            None,
            Duration::from_millis(500),
        )
        .ok()?;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        sock.hash(&mut h);
        out.status.code().hash(&mut h);
        out.stdout.hash(&mut h);
        Some(h.finish())
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// 원격 `$HOME`과 krilld 소켓이 있는 상태 디렉터리를 한 번에 묻는 명령(MK-170). 후보는 [`remote_state_dirs`] 순서로
/// 찾는다(macOS·Linux). 로그인 셸이 fish·tcsh여도 같게 돌도록 `/bin/sh -c '…'`로 감싼다.
///
/// Linux 원격은 찾기 전에 항상 원격 `krill ls`(`~/.local/bin/krill` → `PATH`)를 한 번 돌린다. 데몬이 없으면 띄우고
/// (재부팅한 VM), holder만 죽었으면 새 holder로 재결합한다(ARCHITECTURE §4.1). krill이 없거나 실행이 실패하면
/// 둘째 줄에 표식을 남겨 원인을 알린다. macOS 원격은 깨우지 않는다 — ssh 세션 안에서 띄운 데몬은 GUI·키체인 밖이다.
/// Linux에서는 셋째 줄 이후에 `krill-user=`·`krill-linger=`를 함께 출력해 추가 SSH 왕복 없이 systemd linger 상태를 확인한다.
pub fn remote_query() -> String {
    let dirs = remote_state_dirs().map(|d| format!("\"{d}\"")).join(" ");
    let [.., linux] = remote_state_dirs();
    let linger = crate::managed::LINGER_PROBE_SNIPPET;
    format!(
        "/bin/sh -c 'printf \"%s\\n\" \"$HOME\"; \
         l() {{ {linger}; }}; \
         f() {{ for d in {dirs}; do if [ -S \"$HOME/$d/run/krilld.sock\" ]; then printf \"%s\\n\" \"$d\"; l; exit 0; fi; done; }}; \
         if [ \"$(uname -s)\" != Linux ]; then f; exit 0; fi; \
         [ \"${{LC_CTYPE-}}\" = UTF-8 ] && unset LC_CTYPE; \
         if [ -z \"${{XDG_RUNTIME_DIR-}}\" ] && [ -d \"/run/user/$(id -u)\" ]; then XDG_RUNTIME_DIR=\"/run/user/$(id -u)\"; export XDG_RUNTIME_DIR; fi; \
         if [ -z \"${{DBUS_SESSION_BUS_ADDRESS-}}\" ] && [ -n \"${{XDG_RUNTIME_DIR-}}\" ] && [ -S \"$XDG_RUNTIME_DIR/bus\" ]; then DBUS_SESSION_BUS_ADDRESS=\"unix:path=$XDG_RUNTIME_DIR/bus\"; export DBUS_SESSION_BUS_ADDRESS; fi; \
         for p in \"$HOME/.local/bin\" \"$HOME/.cargo/bin\" /usr/local/bin; do case \":$PATH:\" in *\":$p:\"*) ;; *) [ -d \"$p\" ] && PATH=\"$PATH:$p\" ;; esac; done; export PATH; \
         k=\"\"; for c in \"$HOME/.local/bin/krill\" \"$HOME/.cargo/bin/krill\"; do if [ -x \"$c\" ]; then k=\"$c\"; break; fi; done; \
         [ -n \"$k\" ] || k=$(command -v krill 2>/dev/null) || {{ [ -x /usr/local/bin/krill ] && k=/usr/local/bin/krill; }}; \
         if [ -z \"$k\" ]; then f; printf \"%s\\n\" {MISSING_MARK}; l; exit 0; fi; \
         if ! e=$(\"$k\" ls </dev/null 2>&1 >/dev/null); then f; printf \"%s %s\\n\" {WAKE_FAILED_MARK} \"$(printf %s \"$e\" | head -n 1)\"; l; exit 0; fi; \
         f; printf \"%s\\n\" \"{linux}\"; l'"
    )
}

/// Removes local `LANG` and `LC_*` variables from a local `ssh` child command so
/// macOS `/etc/ssh/ssh_config.d/100-macos.conf`'s `SendEnv LANG LC_*` cannot leak
/// local macOS locale settings (such as `LC_CTYPE=UTF-8` or `en_KR.UTF-8`) onto
/// remote hosts while preserving `SSH_AUTH_SOCK` and other local SSH client state.
#[cfg(unix)]
fn scrub_local_locale_env(cmd: &mut Command) {
    for key in [
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "LC_COLLATE",
        "LC_MESSAGES",
        "LC_MONETARY",
        "LC_NUMERIC",
        "LC_TIME",
    ] {
        cmd.env_remove(key);
    }
    for (key, _) in std::env::vars_os() {
        let Some(name) = key.to_str() else { continue };
        if name == "LANG" || name.starts_with("LC_") {
            cmd.env_remove(&key);
        }
    }
}

/// [`remote_query`] 출력에서 Linux systemd linger 상태를 읽는다(macOS·비systemd·출력 없음이면 `NotApplicable`).
#[must_use]
pub fn parse_remote_query_linger(output: &str) -> crate::managed::LingerStatus {
    let mut user: Option<&str> = None;
    let mut linger: Option<&str> = None;
    for line in output.lines().skip(2) {
        if let Some((key, value)) = line.split_once('=') {
            match key {
                "krill-user" => user = Some(value),
                "krill-linger" => linger = Some(value),
                _ => {}
            }
        }
    }
    if linger.is_none() {
        return crate::managed::LingerStatus::NotApplicable;
    }
    crate::managed::parse_linger_status(&crate::managed::RemoteOs::Linux, linger, user)
}

/// [`remote_query`] 답(첫 줄 `$HOME`, 있으면 둘째 줄에 상태 디렉터리)으로 원격 krilld 소켓 경로를 계산한다.
/// 둘째 줄이 없거나 후보가 아니면 macOS 새 번들 경로다.
pub fn remote_socket_for_home(remote_home: &str) -> io::Result<PathBuf> {
    let mut lines = remote_home.lines();
    let home = lines.next().unwrap_or_default().trim();
    if !valid_remote_socket(home) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid remote HOME path: {remote_home:?}"),
        ));
    }
    let dirs = remote_state_dirs();
    let found = lines.next().map(str::trim);
    if found == Some(MISSING_MARK) {
        return Err(io::Error::other(
            "krill is not installed on the remote host; Linux hosts are no longer supported",
        ));
    }
    if let Some(detail) = found.and_then(|l| l.strip_prefix(WAKE_FAILED_MARK)) {
        return Err(io::Error::other(format!(
            "failed to start krill on the remote host: {}",
            detail.trim()
        )));
    }
    let [default, ..] = &dirs;
    let dir = dirs
        .iter()
        .find(|d| Some(d.as_str()) == found)
        .unwrap_or(default);
    // 원격 경로는 로컬 OS가 Windows여도 POSIX 구분자를 보존한다.
    Ok(PathBuf::from(format!("{home}/{dir}/run/krilld.sock")))
}

/// `ssh <opts> <host> <remote_query>`를 실행해 원격 맥의 `$HOME`과 소켓이 있는 번들 id를 조회한다.
pub fn query_remote_home(opts: &SshOptions) -> io::Result<String> {
    query_remote_home_with_program(opts, &ssh_program())
}

fn query_remote_home_with_program(
    opts: &SshOptions,
    ssh_bin: &std::ffi::OsStr,
) -> io::Result<String> {
    opts.validate()?;
    let out = run_ssh_output(ssh_bin, &opts.remote_home_args(), Duration::from_secs(30))?;
    if !out.status.success() {
        return Err(home_query_failed(opts, &out));
    }
    String::from_utf8(out.stdout).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn home_query_failed(opts: &SshOptions, out: &std::process::Output) -> io::Error {
    let stderr = String::from_utf8_lossy(&out.stderr);
    let detail = stderr.trim();
    io::Error::other(if detail.is_empty() {
        format!(
            "ssh remote HOME query to {} failed ({})",
            opts.destination, out.status
        )
    } else {
        format!(
            "ssh remote HOME query to {} failed: {detail}",
            opts.destination
        )
    })
}

/// stdin 없이 `ssh`를 한 번 실행해 출력을 모은다(시간 상한 포함).
pub(crate) fn run_ssh_output(
    ssh_bin: &std::ffi::OsStr,
    args: &[String],
    timeout: Duration,
) -> io::Result<std::process::Output> {
    #[cfg(windows)]
    return windows::stdio::output(ssh_bin, args, None, timeout);
    #[cfg(unix)]
    crate::managed::run_piped_ssh_with_timeout(ssh_bin, args, None, timeout)
}

/// 원격 krilld 소켓 경로 결정:
/// 1) `KRILL_REMOTE_SOCK` 환경변수
/// 2) `SshOptions::remote_socket`(`hosts.toml`의 `remote_socket`)
/// 3) 원격 `HOME`·소켓 번들 질의([`remote_query`], 새 번들 → 옛 번들) 기반 계산
pub fn resolve_remote_socket(opts: &SshOptions) -> io::Result<PathBuf> {
    resolve_remote_socket_with_program(opts, &ssh_program())
}

/// HOME 조회와 터널 시작에 같은 SSH 실행 파일을 사용한다. 명시한 소켓은 HOME 조회 없이 반환한다.
pub fn resolve_remote_socket_with_program(
    opts: &SshOptions,
    ssh_bin: &std::ffi::OsStr,
) -> io::Result<PathBuf> {
    if let Some(sock) = explicit_remote_socket(opts)? {
        return Ok(sock);
    }
    let remote_home = query_remote_home_with_program(opts, ssh_bin)?;
    remote_socket_for_home(&remote_home)
}

/// 원격 krilld에 닿는 방법을 정한다. 소켓 경로를 정할 수 있으면 [`RemoteEndpoint::Socket`]이다.
/// 원격까지 닿았는데 POSIX 질의가 실패하면(Windows의 cmd.exe 등) `krill __bridge --probe`로 중계 가능 여부를 묻는다.
pub fn resolve_remote_endpoint(opts: &SshOptions) -> io::Result<RemoteEndpoint> {
    resolve_remote_endpoint_with_program(opts, &ssh_program())
}

/// [`resolve_remote_endpoint`]를 주어진 ssh 실행 파일로 수행한다.
pub fn resolve_remote_endpoint_with_program(
    opts: &SshOptions,
    ssh_bin: &std::ffi::OsStr,
) -> io::Result<RemoteEndpoint> {
    resolve_remote_endpoint_with_linger_and_program(opts, ssh_bin).map(|(endpoint, _)| endpoint)
}

/// [`resolve_remote_endpoint_with_program`]과 함께 Linux systemd linger 상태도 돌려준다.
pub fn resolve_remote_endpoint_with_linger_and_program(
    opts: &SshOptions,
    ssh_bin: &std::ffi::OsStr,
) -> io::Result<(RemoteEndpoint, crate::managed::LingerStatus)> {
    resolve_remote_endpoint_with_linger_program_and_timeouts(
        opts,
        ssh_bin,
        5,
        Duration::from_secs(30),
    )
}

/// 커스텀 `ConnectTimeout`·명령 상한으로 원격 엔드포인트와 Linux linger 상태를 조회한다.
/// 오프라인 서킷 브레이커 프로브에서는 짧은 타임아웃을 써서 백그라운드 워커 점유를 줄인다.
pub fn resolve_remote_endpoint_with_linger_program_and_timeouts(
    opts: &SshOptions,
    ssh_bin: &std::ffi::OsStr,
    connect_timeout_secs: u16,
    query_timeout: Duration,
) -> io::Result<(RemoteEndpoint, crate::managed::LingerStatus)> {
    if let Some(sock) = explicit_remote_socket(opts)? {
        return Ok((
            RemoteEndpoint::Socket(sock),
            crate::managed::LingerStatus::NotApplicable,
        ));
    }
    opts.validate()?;
    let out = run_ssh_output(
        ssh_bin,
        &opts.remote_home_args_with_timeout(connect_timeout_secs),
        query_timeout,
    )?;
    if out.status.success() {
        let home = String::from_utf8(out.stdout)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let linger = parse_remote_query_linger(&home);
        return remote_socket_for_home(&home).map(|sock| (RemoteEndpoint::Socket(sock), linger));
    }
    if bridge::reached_remote(out.status)
        && bridge::probe_with_timeouts(opts, ssh_bin, connect_timeout_secs, query_timeout)?
            .is_some()
    {
        return Ok((
            RemoteEndpoint::Bridge,
            crate::managed::LingerStatus::NotApplicable,
        ));
    }
    Err(home_query_failed(opts, &out))
}

/// `KRILL_REMOTE_SOCK` 또는 `hosts.toml`의 `remote_socket`으로 명시한 원격 소켓.
fn explicit_remote_socket(opts: &SshOptions) -> io::Result<Option<PathBuf>> {
    if let Some(sock) = std::env::var_os("KRILL_REMOTE_SOCK") {
        let Some(s) = sock.to_str().map(str::trim).filter(|s| !s.is_empty()) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "KRILL_REMOTE_SOCK is empty or non-UTF-8",
            ));
        };
        if !valid_remote_socket(s) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid KRILL_REMOTE_SOCK: {s}"),
            ));
        }
        return Ok(Some(PathBuf::from(s)));
    }
    if let Some(sock) = opts
        .remote_socket
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !valid_remote_socket(sock) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid remote_socket: {sock}"),
            ));
        }
        return Ok(Some(PathBuf::from(sock)));
    }
    Ok(None)
}

/// `ssh -G` 결과를 다시 쓰는 시간. 앱은 호스트 동기화마다(1초 주기) 호스트별로 부르므로, 캐시가 없으면 그때마다
/// `ssh` 프로세스를 띄운다. `~/.ssh/config` 수정 시각이 바뀌면 기한 전이라도 다시 묻는다. `Include`된 파일이나
/// `/etc/ssh/ssh_config` 변경은 최대 이 시간만큼 늦게 반영된다.
const MACHINE_KEY_TTL: Duration = Duration::from_secs(60);

type SshConfigCacheKey = (OsString, String, Option<u16>);
type SshConfigCacheEntry = (Instant, Option<std::time::SystemTime>, Option<String>);

static SSH_CONFIGS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::BTreeMap<SshConfigCacheKey, SshConfigCacheEntry>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::BTreeMap::new()));

fn ssh_config_mtime() -> Option<std::time::SystemTime> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    std::fs::metadata(Path::new(&home).join(".ssh").join("config"))
        .and_then(|m| m.modified())
        .ok()
}

/// 접속 대상에 실제로 적용되는 설정(`ssh -G` 출력). 네트워크에 붙지 않는다. 실패하면 `None`.
/// 결과는 [`MACHINE_KEY_TTL`] 동안 캐시한다.
fn effective_config(destination: &str, port: Option<u16>) -> Option<String> {
    let key = (ssh_program(), destination.to_owned(), port);
    let mtime = ssh_config_mtime();
    if let Ok(cache) = SSH_CONFIGS.lock()
        && let Some((at, seen, Some(value))) = cache.get(&key)
        && at.elapsed() < MACHINE_KEY_TTL
        && *seen == mtime
    {
        return Some(value.clone());
    }
    let value = effective_config_with_program(destination, port, &ssh_program());
    if let Some(ref resolved) = value
        && let Ok(mut cache) = SSH_CONFIGS.lock()
    {
        cache.retain(|_, (at, _, _)| at.elapsed() < MACHINE_KEY_TTL);
        cache.insert(key, (Instant::now(), mtime, Some(resolved.clone())));
    }
    value
}

fn effective_config_with_program(
    destination: &str,
    port: Option<u16>,
    program: &std::ffi::OsStr,
) -> Option<String> {
    if !valid_host(destination) {
        return None;
    }
    let mut args = vec!["-G".to_owned()];
    if let Some(p) = port {
        args.extend(["-p".to_owned(), p.to_string()]);
    }
    args.push(destination.to_owned());
    #[cfg(windows)]
    let out = windows::stdio::output(program, &args, None, Duration::from_secs(5));
    #[cfg(unix)]
    let out = crate::managed::run_piped_command_with_timeout(
        program,
        &args,
        None,
        Duration::from_secs(5),
    );
    match out {
        Ok(o) if o.status.success() => Some(String::from_utf8_lossy(&o.stdout).into_owned()),
        _ => None,
    }
}

/// 접속 대상이 실제로 가리키는 기기(`user@hostname:port`, `ssh -G` 기준). `~/.ssh/config` 별칭과 IP로 따로 등록한
/// 같은 기기를 하나로 묶는 데 쓴다. `ssh -G`가 실패하면 입력을 그대로 쓴다.
pub fn machine_key(destination: &str, port: Option<u16>) -> String {
    machine_key_or_input(
        effective_config(destination, port).as_deref(),
        destination,
        port,
    )
}

#[cfg(all(test, unix))]
fn machine_key_with_program(
    destination: &str,
    port: Option<u16>,
    program: &std::ffi::OsStr,
) -> String {
    let config = effective_config_with_program(destination, port, program);
    machine_key_or_input(config.as_deref(), destination, port)
}

fn machine_key_or_input(config: Option<&str>, destination: &str, port: Option<u16>) -> String {
    config
        .and_then(machine_key_from_config)
        .unwrap_or_else(|| match port {
            Some(p) => format!("{}:{p}", destination.to_ascii_lowercase()),
            None => destination.to_ascii_lowercase(),
        })
}

/// 사용자 ssh 설정이 `StrictHostKeyChecking`을 정했는지. `ssh -G`는 `yes`·`no`를 `true`·`false`로,
/// 설정이 없으면 기본값 `ask`로 보여 준다.
fn user_sets_host_key_checking(config: &str) -> bool {
    config.lines().any(|l| {
        l.split_once(' ').is_some_and(|(k, v)| {
            k == "stricthostkeychecking"
                && matches!(v.trim(), "true" | "false" | "yes" | "no" | "off")
        })
    })
}

/// `ssh -G` 출력에서 `user`·`hostname`·`port`를 뽑아 [`machine_key`] 형태로 만든다.
fn machine_key_from_config(config: &str) -> Option<String> {
    let field = |name: &str| {
        config.lines().find_map(|l| {
            let (k, v) = l.split_once(' ')?;
            (k == name).then(|| v.trim().to_ascii_lowercase())
        })
    };
    let host = field("hostname")?;
    Some(format!(
        "{}@{host}:{}",
        field("user").unwrap_or_default(),
        field("port").unwrap_or_else(|| "22".to_owned())
    ))
}

/// 호스트 문자열 검사: `[user@]host`, 각 부분은 `[A-Za-z0-9._-]`이고 `-`로 시작하지 않는다.
/// ssh 마지막 인자로 그대로 가고 사용자 `ProxyCommand`의 `%h`·`%r`로 셸에 들어갈 수 있으므로
/// 셸 메타문자와 `%`를 거부하고, `-`로 시작하는 옵션 주입을 막는다.
pub fn valid_host(host: &str) -> bool {
    let part = |s: &str| {
        !s.is_empty()
            && !s.starts_with('-')
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    };
    match host.split_once('@') {
        Some((user, h)) => part(user) && part(h),
        None => part(host),
    }
}

/// 키 파일 경로 검사. 플래그 인젝션(`-`로 시작)과 제어문자를 거부한다.
pub fn valid_identity_file(path: &str) -> bool {
    let s = path.trim();
    !s.is_empty() && !s.starts_with('-') && !s.chars().any(char::is_control)
}

/// 원격 소켓(또는 원격 HOME) 경로 검사. 앞뒤 공백 없는 절대 경로(`/`)여야 하며 `-L` 구분자(`:`)와 제어문자를 거부한다.
pub fn valid_remote_socket(path: &str) -> bool {
    path.trim() == path
        && path.starts_with('/')
        && !path.contains(':')
        && !path.chars().any(char::is_control)
}

/// 로컬 포워딩 소켓 경로 검사. Unix `-L` 구분자(`:`)와 제어문자를 거부한다.
pub fn valid_local_socket(path: &Path) -> bool {
    path.to_str().is_some_and(|s| {
        #[cfg(unix)]
        let no_colon = !s.contains(':');
        #[cfg(not(unix))]
        let no_colon = true;
        !s.is_empty() && no_colon && !s.chars().any(char::is_control)
    })
}

/// 파일명에 쓸 호스트 별명. `@`는 살리고 나머지는 영숫자·`.-`_ 로 바꾼다.
pub fn slug(host: &str) -> String {
    let mut out = String::with_capacity(host.len());
    for c in host.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '@') {
            out.push(c);
        } else {
            out.push('_');
        }
    }
    if out.len() > HOST_SLUG_MAX {
        out.truncate(HOST_SLUG_MAX);
    }
    out
}

/// 이 터널 인스턴스 전용 로컬 포워딩 소켓(`<상태>/run/fwd-<slug>-<pid>-<seq>.sock`).
/// 동시 실행 중인 다른 `krill --host` 프로세스의 터널 소켓과 충돌하지 않는다.
pub fn local_socket(host: &str) -> io::Result<PathBuf> {
    let state = daemon::state_dir()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))?;
    local_socket_in(&state, host)
}

/// 지정한 상태 디렉터리 아래에 이 터널 인스턴스 전용 로컬 포워딩 소켓 경로를 만든다.
pub fn local_socket_in(state: &Path, host: &str) -> io::Result<PathBuf> {
    let pid = std::process::id();
    let seq = TUNNEL_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut path = state.join(format!("run/fwd-{}-{pid}-{seq}.sock", slug(host)));
    if path.as_os_str().len() >= daemon::SUN_PATH_MAX {
        path = state.join(format!("run/f-{pid}-{seq}.sock"));
    }
    if path.as_os_str().len() >= daemon::SUN_PATH_MAX {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("forward socket path too long for {}", path.display()),
        ));
    }
    if !valid_local_socket(&path) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid local forward socket path",
        ));
    }
    Ok(path)
}

/// 인자에서 `--host <값>`을 꺼낸다. `--` 뒤(리터럴 프로그램·전송 텍스트)는 건드리지 않는다.
pub fn extract_host(args: &[OsString]) -> Result<(Option<String>, Vec<OsString>), String> {
    let mut host = None;
    let mut rest = Vec::with_capacity(args.len());
    let mut it = args.iter();
    let state = daemon::state_dir();
    while let Some(arg) = it.next() {
        if arg == "--" {
            rest.push(arg.clone());
            rest.extend(it.cloned());
            break;
        }
        if arg == "--host" {
            if host.is_some() {
                return Err("duplicate --host".to_owned());
            }
            let value = it.next().ok_or("missing --host value")?;
            let value = value
                .to_str()
                .filter(|s| valid_host(s) || resolve_host_options(s, state.as_deref()).is_ok())
                .ok_or("invalid --host value (expected user@host or host)")?;
            host = Some(value.to_owned());
        } else {
            rest.push(arg.clone());
        }
    }
    Ok((host, rest))
}

/// 살아 있는 SSH(또는 모의) 포워더. Drop 시 자식을 죽이고 소켓 파일을 치운다.
///
/// Windows는 아직 미지원이다(`windows.rs`). 공개 API는 같다.
#[cfg(unix)]
#[derive(Debug)]
pub struct Tunnel {
    child: Child,
    socket: PathBuf,
    control: Option<PathBuf>,
    /// Windows 원격 중계([`RemoteEndpoint::Bridge`])일 때만 있다.
    relay: Option<bridge::Relay>,
}

impl Tunnel {
    pub fn start(host: &str) -> io::Result<Self> {
        let state = daemon::state_dir();
        let opts = resolve_host_options(host, state.as_deref())?;
        Self::start_with_options(&opts)
    }

    pub fn start_with_options(opts: &SshOptions) -> io::Result<Self> {
        opts.validate()?;
        let remote = resolve_remote_endpoint(opts)?;
        let local = local_socket(&opts.destination)?;
        Self::start_endpoint_with_program(opts, local, &remote, &ssh_program())
    }

    /// [`resolve_remote_endpoint`] 결과대로 소켓 포워딩 또는 원격 중계 터널을 연다.
    pub fn start_endpoint_with_program(
        opts: &SshOptions,
        local: PathBuf,
        remote: &RemoteEndpoint,
        ssh_bin: &std::ffi::OsStr,
    ) -> io::Result<Self> {
        #[cfg(unix)]
        let ready_timeout = match remote {
            RemoteEndpoint::Socket(_) => READY_TIMEOUT,
            RemoteEndpoint::Bridge => bridge::READY_TIMEOUT,
        };
        #[cfg(not(unix))]
        let ready_timeout = Duration::from_secs(10);
        Self::start_endpoint_with_program_and_timeouts(
            opts,
            local,
            remote,
            ssh_bin,
            10,
            ready_timeout,
        )
    }

    /// 커스텀 `ConnectTimeout`·준비 대기 상한으로 소켓 포워딩 또는 원격 중계 터널을 연다.
    pub fn start_endpoint_with_program_and_timeouts(
        opts: &SshOptions,
        local: PathBuf,
        remote: &RemoteEndpoint,
        ssh_bin: &std::ffi::OsStr,
        connect_timeout_secs: u16,
        ready_timeout: Duration,
    ) -> io::Result<Self> {
        match remote {
            RemoteEndpoint::Socket(path) => {
                #[cfg(unix)]
                {
                    Self::start_at_with_program_and_timeouts(
                        opts,
                        local,
                        path,
                        ssh_bin,
                        connect_timeout_secs,
                        ready_timeout,
                    )
                }
                #[cfg(not(unix))]
                {
                    let _ = (connect_timeout_secs, ready_timeout);
                    Self::start_at_with_program(opts, local, path, ssh_bin)
                }
            }
            #[cfg(unix)]
            RemoteEndpoint::Bridge => Self::start_bridge_with_program_and_timeouts(
                opts,
                local,
                ssh_bin,
                connect_timeout_secs,
                ready_timeout,
            ),
            #[cfg(windows)]
            RemoteEndpoint::Bridge => {
                let _ = (connect_timeout_secs, ready_timeout);
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "connecting to a Windows remote host from Windows is not supported yet",
                ))
            }
        }
    }

    pub fn start_at(opts: &SshOptions, local: PathBuf, remote: &Path) -> io::Result<Self> {
        let prog = ssh_program();
        Self::start_at_with_program(opts, local, remote, &prog)
    }
}

#[cfg(unix)]
impl Tunnel {
    pub fn start_at_with_program(
        opts: &SshOptions,
        local: PathBuf,
        remote: &Path,
        ssh_bin: &std::ffi::OsStr,
    ) -> io::Result<Self> {
        Self::start_at_with_program_and_timeouts(opts, local, remote, ssh_bin, 10, READY_TIMEOUT)
    }

    pub fn start_at_with_program_and_timeouts(
        opts: &SshOptions,
        local: PathBuf,
        remote: &Path,
        ssh_bin: &std::ffi::OsStr,
        connect_timeout_secs: u16,
        ready_timeout: Duration,
    ) -> io::Result<Self> {
        opts.validate()?;
        if !valid_local_socket(&local) || !remote.to_str().is_some_and(valid_remote_socket) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid forward socket path for ssh -L",
            ));
        }
        prepare_local(&local)?;
        let host = &opts.destination;
        // stdin 파이프의 쓰기 쪽은 `child`가 쥔다. 이 프로세스가 죽으면 닫혀 원격 `cat`과 ssh가 끝난다.
        // stderr는 파이프로 받아 초반 16KiB만 수집하고 나머지는 즉시 비워, 인증 실패(`Permission denied`·잠긴 에이전트)
        // 원인을 잃지 않으면서도 장기 실행 터널의 stderr 파이프가 막히지 않게 한다.
        let mut cmd = Command::new(ssh_bin);
        scrub_local_locale_env(&mut cmd);
        let mut child = cmd
            .args(opts.tunnel_args_with_timeout(&local, remote, connect_timeout_secs))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        let stderr_tail = Arc::new(Mutex::new(Vec::<u8>::new()));
        let stderr_reader = child.stderr.take().and_then(|mut stderr| {
            let sink = Arc::clone(&stderr_tail);
            thread::Builder::new()
                .name("ssh-tunnel-stderr".into())
                .spawn(move || {
                    use std::io::Read as _;
                    const CAP: usize = 16 * 1024;
                    let mut buf = [0u8; 4096];
                    while let Ok(n) = stderr.read(&mut buf) {
                        if n == 0 {
                            break;
                        }
                        if let Ok(mut collected) = sink.lock()
                            && collected.len() < CAP
                        {
                            let room = CAP - collected.len();
                            collected.extend_from_slice(&buf[..n.min(room)]);
                        }
                    }
                })
                .ok()
        });
        let format_failure = |status: std::process::ExitStatus,
                              reader: Option<thread::JoinHandle<()>>,
                              buf: &Arc<Mutex<Vec<u8>>>| {
            if let Some(handle) = reader {
                handle.join().ok();
            }
            let detail = buf
                .lock()
                .ok()
                .map(|raw| String::from_utf8_lossy(&raw).trim().to_owned())
                .filter(|s| !s.is_empty());
            match detail {
                Some(detail) => format!("ssh forwarding to {host} failed ({status}): {detail}"),
                None => format!(
                    "ssh forwarding to {host} failed ({status}); check the host and KRILL_REMOTE_SOCK"
                ),
            }
        };
        let deadline = Instant::now() + ready_timeout;
        loop {
            if local.exists() {
                if let Some(status) = child.try_wait()? {
                    std::fs::remove_file(&local).ok();
                    return Err(io::Error::other(format_failure(
                        status,
                        stderr_reader,
                        &stderr_tail,
                    )));
                }
                return Ok(Self {
                    child,
                    socket: local,
                    control: None,
                    relay: None,
                });
            }
            if let Some(status) = child.try_wait()? {
                std::fs::remove_file(&local).ok();
                return Err(io::Error::other(format_failure(
                    status,
                    stderr_reader,
                    &stderr_tail,
                )));
            }
            if Instant::now() >= deadline {
                child.kill().ok();
                child.wait().ok();
                std::fs::remove_file(&local).ok();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("ssh forwarding to {host} timed out"),
                ));
            }
            thread::sleep(READY_POLL);
        }
    }

    /// 원격 중계 터널: 로컬 소켓 연결마다 원격 `krill __bridge`를 실행한다([`RemoteEndpoint::Bridge`]).
    #[cfg(test)]
    pub fn start_bridge_with_program(
        opts: &SshOptions,
        local: PathBuf,
        ssh_bin: &std::ffi::OsStr,
    ) -> io::Result<Self> {
        Self::start_bridge_with_program_and_timeouts(
            opts,
            local,
            ssh_bin,
            10,
            bridge::READY_TIMEOUT,
        )
    }

    pub fn start_bridge_with_program_and_timeouts(
        opts: &SshOptions,
        local: PathBuf,
        ssh_bin: &std::ffi::OsStr,
        connect_timeout_secs: u16,
        ready_timeout: Duration,
    ) -> io::Result<Self> {
        opts.validate()?;
        prepare_local(&local)?;
        let listener = UnixListener::bind(&local)?;
        let control = bridge::control_path(&local);
        match bridge::Relay::start_with_timeout(
            opts,
            listener,
            control.as_deref(),
            ssh_bin,
            connect_timeout_secs,
            ready_timeout,
        ) {
            Ok((child, relay)) => Ok(Self {
                child,
                socket: local,
                control,
                relay: Some(relay),
            }),
            Err(e) => {
                if let Some(control) = &control {
                    remove_control_socket(control);
                }
                std::fs::remove_file(&local).ok();
                Err(e)
            }
        }
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// 자식 포워더 프로세스(중계면 accept 스레드도)가 아직 살아 있는지 확인한다.
    pub fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
            && self.relay.as_ref().is_none_or(bridge::Relay::is_alive)
    }

    /// 원격 중계([`RemoteEndpoint::Bridge`])로 붙은 호스트가 `krill __bridge --probe`로 보고한 OS 이름
    /// (`windows` 등). 소켓 포워딩(POSIX 원격)이면 `None`.
    pub fn remote_os(&self) -> Option<&str> {
        self.relay.as_ref().map(bridge::Relay::os)
    }
}

/// 로컬 포워딩 소켓 자리를 비운다(디렉터리 0700 생성, 죽은 터널 소켓 정리).
#[cfg(unix)]
fn prepare_local(local: &Path) -> io::Result<()> {
    if let Some(dir) = local.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        sweep_stale_forwards(dir, STALE_FORWARD_AGE);
    }
    std::fs::remove_file(local).ok();
    Ok(())
}

#[cfg(unix)]
impl Drop for Tunnel {
    fn drop(&mut self) {
        // 중계 accept 루프가 새 연결을 받지 않게 먼저 멈춘 뒤 ControlMaster(keepalive)를 종료해야
        // ControlMaster가 SCM_RIGHTS로 물려받은 중계 자식의 stdout/stderr fd가 즉시 닫혀
        // Relay::drop의 스레드 조인이 교착하지 않는다.
        if let Some(relay) = &self.relay {
            relay.signal_stop();
        }
        drop(self.child.stdin.take());
        self.child.kill().ok();
        self.child.wait().ok();
        self.relay.take();
        std::fs::remove_file(&self.socket).ok();
        if let Some(control) = &self.control {
            remove_control_socket(control);
        }
    }
}

#[cfg(unix)]
pub(crate) fn remove_control_socket(control: &Path) {
    std::fs::remove_file(control).ok();
    let (Some(dir), Some(stem)) = (
        control.parent(),
        control.file_name().and_then(|n| n.to_str()),
    ) else {
        return;
    };
    let prefix = format!("{stem}.");
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(&prefix))
            {
                std::fs::remove_file(entry.path()).ok();
            }
        }
    }
}

#[cfg(unix)]
fn is_control_socket_name(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("c-")?;
    let (pid, tail) = rest.split_once('-')?;
    let seq = tail.split('.').next().unwrap_or_default();
    if seq.is_empty() || !seq.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    pid.parse::<u32>().ok().filter(|&p| p > 0)
}

#[cfg(unix)]
fn forward_socket_pid(name: &str) -> Option<u32> {
    let stem = name.strip_suffix(".sock")?;
    if let Some(rest) = stem.strip_prefix("f-") {
        let (pid, seq) = rest.split_once('-')?;
        if seq.is_empty() || !seq.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        return pid.parse::<u32>().ok().filter(|&p| p > 0);
    }
    let rest = stem.strip_prefix("fwd-")?;
    // `fwd-<slug>-<pid>-<seq>.sock`: `<slug>` may itself contain `-`, so parse from the right.
    let (prefix, seq) = rest.rsplit_once('-')?;
    if seq.is_empty() || !seq.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (slug, pid) = prefix.rsplit_once('-')?;
    if slug.is_empty() {
        return None;
    }
    pid.parse::<u32>().ok().filter(|&p| p > 0)
}

#[cfg(unix)]
fn unix_pid_is_alive(pid: u32) -> bool {
    if pid == 0 || i32::try_from(pid).is_err() {
        return false;
    }
    if pid == std::process::id() {
        return true;
    }
    #[cfg(target_os = "linux")]
    {
        if std::path::Path::new(&format!("/proc/{pid}")).exists() {
            return true;
        }
        if std::path::Path::new("/proc/self").exists() {
            return false;
        }
    }
    // `krill-hosts` forbids `unsafe`, so probe liveness via POSIX `/bin/kill -0 <pid>`
    // with `LC_ALL=C` (same semantics as `kill(pid, 0)`: exit 0 or EPERM => alive; ESRCH => dead).
    let Ok(output) = std::process::Command::new("/bin/kill")
        .args(["-0", &pid.to_string()])
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .output()
    else {
        return false;
    };
    if output.status.success() {
        return true;
    }
    let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    stderr.contains("operation not permitted") || stderr.contains("not owner")
}

/// 소유 프로세스가 SIGKILL로 죽어 `Drop`이 못 지운 포워딩 소켓(`fwd-*`·`f-*`)과
/// `ControlMaster` 소켓(`c-<pid>-*`)을 지운다. 소유 PID가 살아 있는 소켓은 연결 프로브를 생략해
/// 다른 창·자신의 활성 터널에 불필요한 연결을 열지 않고, PID가 죽었거나 파싱할 수 없을 때만 연결 거부 여부를 확인해 지운다.
#[cfg(unix)]
fn sweep_stale_forwards(dir: &Path, min_age: Duration) {
    use std::os::unix::fs::FileTypeExt as _;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let self_pid = std::process::id();
    let mut pid_alive = std::collections::HashMap::<u32, bool>::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let is_forward =
            (name.starts_with("fwd-") || name.starts_with("f-")) && name.ends_with(".sock");
        let control_pid = is_control_socket_name(&name);
        if !is_forward && control_pid.is_none() {
            continue;
        }
        let owner_pid = control_pid.or_else(|| forward_socket_pid(&name));
        if owner_pid == Some(self_pid) {
            continue;
        }
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().is_ok_and(|age| age >= min_age));
        if !old {
            continue;
        }
        if let Some(pid) = owner_pid {
            let alive = *pid_alive
                .entry(pid)
                .or_insert_with(|| unix_pid_is_alive(pid));
            if alive {
                continue;
            }
        }
        let path = entry.path();
        let is_dead = match entry.file_type() {
            Ok(ft) if ft.is_socket() => UnixStream::connect(&path)
                .is_err_and(|e| e.kind() == io::ErrorKind::ConnectionRefused),
            Ok(ft) if control_pid.is_some() && ft.is_file() => true,
            _ => false,
        };
        if is_dead {
            std::fs::remove_file(&path).ok();
        }
    }
}

/// 로컬/원격 접속 대상. 원격은 호출당 터널 하나를 들고 모든 연결이 그 소켓으로 간다.
/// 로컬 데몬 자동 기동은 로컬 대상에서만 일어난다(원격 실패가 로컬 세션을 건드리지 않는다).
#[derive(Debug)]
pub struct Target {
    host: Option<String>,
    tunnel: Option<Tunnel>,
}

impl Target {
    /// `None`이면 로컬, `Some`이면 터널을 맺고 원격.
    ///
    /// # Errors
    /// 원격 터널 기동 실패(ssh 오류·타임아웃·소켓 경로 오류).
    pub fn establish(host: Option<String>) -> io::Result<Self> {
        Self::establish_from(&crate::HostId::Local, host)
    }

    /// Preflight nested remote work before resolving a host or starting SSH.
    pub fn establish_from(origin: &crate::HostId, host: Option<String>) -> io::Result<Self> {
        let destination = host
            .as_ref()
            .map_or(crate::HostId::Local, |id| crate::HostId::Remote(id.clone()));
        reject_double_remote(origin, &destination)?;
        let tunnel = host.as_deref().map(Tunnel::start).transpose()?;
        Ok(Self { host, tunnel })
    }

    pub fn is_remote(&self) -> bool {
        self.host.is_some()
    }

    pub fn host(&self) -> Option<&str> {
        self.host.as_deref()
    }

    /// 이미 떠 있는 데몬에 붙는다(어느 쪽도 새로 띄우지 않는다).
    ///
    /// # Errors
    /// 소켓 연결·Hello 협상 실패.
    pub fn dial(&self, hello: &ClientHello, timeout: Duration) -> io::Result<Connection> {
        if let Some(t) = &self.tunnel {
            return dial_tunnel(t.socket(), hello, timeout);
        }
        let paths = daemon::Paths::dev()?;
        daemon::handshake(&paths.socket, hello, timeout)
    }

    /// 붙는다. 로컬은 없으면 holder를 띄우고, 원격은 터널 소켓에만 붙는다.
    ///
    /// # Errors
    /// 로컬 기동 실패 또는 원격 Hello 협상 실패.
    pub fn connect(&self, hello: &ClientHello) -> Result<Connection, daemon::Error> {
        if let Some(t) = &self.tunnel {
            return dial_tunnel(t.socket(), hello, HELLO_TIMEOUT).map_err(daemon::Error::Io);
        }
        let paths = daemon::Paths::dev().map_err(daemon::Error::Io)?;
        daemon::connect(&paths, hello)
    }
}

pub fn dial_tunnel(
    socket: &Path,
    hello: &ClientHello,
    timeout: Duration,
) -> io::Result<Connection> {
    let deadline = Instant::now() + Duration::from_millis(200);
    loop {
        match daemon::handshake(socket, hello, timeout) {
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(5));
            }
            other => return other,
        }
    }
}

/// `krill __forward <local> <remote>`: 한 소켓에서 받아 다른 소켓으로 그대로 흘린다.
/// 실제 ssh 대신 테스트(`KRILL_SSH_BIN`)에서 쓰는 숨은 하위 명령. 영원히 돌다 죽는다.
pub fn forward_main(args: &[OsString]) -> ExitCode {
    let paths: Vec<PathBuf> = args.iter().skip(1).map(PathBuf::from).collect();
    let [local, remote] = paths.as_slice() else {
        writeln!(
            io::stderr(),
            "usage: krill __forward <local-sock> <remote-sock>"
        )
        .ok();
        return ExitCode::from(2);
    };
    match serve(local, remote) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            writeln!(io::stderr(), "__forward: {e}").ok();
            ExitCode::FAILURE
        }
    }
}

fn serve(local: &Path, remote: &Path) -> io::Result<()> {
    if let Some(dir) = local.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    std::fs::remove_file(local).ok();
    let listener = UnixListener::bind(local)?;
    for down in listener.incoming() {
        let Ok(down) = down else { break };
        let Ok(up) = UnixStream::connect(remote) else {
            continue;
        };
        thread::spawn(move || proxy(down, up));
    }
    Ok(())
}

fn proxy(down: UnixStream, up: UnixStream) {
    let Ok(down_back) = down.try_clone() else {
        return;
    };
    let Ok(up_back) = up.try_clone() else { return };
    let one = thread::spawn(move || {
        let mut from = down;
        let mut to = up_back;
        io::copy(&mut from, &mut to).ok();
        to.shutdown(std::net::Shutdown::Write).ok();
    });
    let mut from = up;
    let mut to = down_back;
    io::copy(&mut from, &mut to).ok();
    to.shutdown(std::net::Shutdown::Write).ok();
    one.join().ok();
}

pub(crate) mod bridge;
pub use bridge::{Probe, RemoteEndpoint, bridge_main};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::Tunnel;
#[cfg(windows)]
pub(crate) use windows::stdio::output as windows_output;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod identity_tests {
    use super::*;
    use crate::HostId;

    #[test]
    fn ssh_host_path_namespaces_and_preflight() {
        let local = HostPath::new(HostId::Local, "/same/path");
        let a = HostPath::new(HostId::Remote("a".into()), "/same/path");
        let b = HostPath::new(HostId::Remote("b".into()), "/same/path");
        assert_ne!(local, a);
        assert_ne!(a, b);
        assert_eq!(a, HostPath::new(a.host.clone(), "/same/path"));
        assert!(local.validate_transfer_to(&a).is_ok());
        assert!(a.validate_transfer_to(&local).is_ok());
        assert_eq!(
            a.validate_transfer_to(&b).err().map(|e| e.kind()),
            Some(io::ErrorKind::Unsupported)
        );
        assert!(a.local_path().is_err());
        assert_eq!(local.local_path().ok(), Some(Path::new("/same/path")));
        // Invalid destination proves the unsupported route is refused before SSH validation/IO.
        assert_eq!(
            Target::establish_from(&a.host, Some("-invalid".into()))
                .err()
                .map(|e| e.kind()),
            Some(io::ErrorKind::Unsupported)
        );
    }
}
