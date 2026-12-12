//! Private HTTPS endpoint. The guard owns exactly one foreground Serve child.
use crate::session::lock;
use serde_json::Value;
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::process::{Child, Command, ExitCode, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
const READY_TIMEOUT: Duration = Duration::from_secs(35);
const PROBE_TIMEOUT: Duration = Duration::from_secs(12);
const HEALTH_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const HEALTH_CHECK_INTERVAL: Duration = Duration::from_secs(90);
const HEALTH_RETRY_DELAY: Duration = Duration::from_secs(2);
const SLEEP_JUMP: Duration = Duration::from_secs(5);
const HANDOVER_WAIT: Duration = Duration::from_secs(4);
const GUARD_LOG_LIMIT: usize = 4096;

#[derive(Debug, Clone)]
enum Progress {
    Preparing(Option<String>),
    Ready(String),
    Failed {
        message: String,
        failed_at: Instant,
        config_error: bool,
    },
}
#[derive(Debug)]
pub(super) struct Serve {
    port: u16,
    progress: Arc<Mutex<Progress>>,
    cancelled: Arc<AtomicBool>,
}
impl Drop for Serve {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}
impl Serve {
    pub(super) fn start(
        port: u16,
        origin: String,
        dir: Option<PathBuf>,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> io::Result<Self> {
        let progress = Arc::new(Mutex::new(Progress::Preparing(None)));
        let cancelled = Arc::new(AtomicBool::new(false));
        let state = Arc::clone(&progress);
        let stop = Arc::clone(&cancelled);
        thread::Builder::new()
            .name("mobile-tailscale".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                if let Err(error) = serve(port, &origin, dir.as_deref(), &state, &stop, &*wake) {
                    let reason = classify_serve_failure_reason(&error);
                    let config_error = is_config_failure(reason);
                    tracing::warn!(
                        reason,
                        config_error,
                        port,
                        "mobile tailscale HTTPS serve failed"
                    );
                    *lock(&state) = Progress::Failed {
                        message: format!(
                            "Tailscale HTTPS setup failed: {error}. Check that Tailscale is running and HTTPS certificates are enabled for your tailnet, then create a new QR code."
                        ),
                        failed_at: Instant::now(),
                        config_error,
                    };
                    wake();
                }
            })?;
        Ok(Self {
            port,
            progress,
            cancelled,
        })
    }
    #[cfg(test)]
    pub(super) fn retry_due(&self) -> bool {
        self.retry_due_after(Duration::from_secs(30))
    }
    pub(super) fn retry_due_after(&self, delay: Duration) -> bool {
        matches!(
            &*lock(&self.progress),
            Progress::Failed { failed_at, .. } if failed_at.elapsed() >= delay
        )
    }
    pub(super) fn is_config_error(&self) -> bool {
        matches!(
            &*lock(&self.progress),
            Progress::Failed {
                config_error: true,
                ..
            }
        )
    }
    pub(super) fn matches_port(&self, port: u16) -> bool {
        self.port == port
    }
    #[cfg(test)]
    pub(super) fn fixture(port: u16, origin: String) -> Self {
        Self {
            port,
            progress: Arc::new(Mutex::new(Progress::Ready(origin))),
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }
    pub(super) fn ready(&self) -> Option<String> {
        match &*lock(&self.progress) {
            Progress::Ready(origin) => Some(origin.clone()),
            _ => None,
        }
    }
    /// 준비 중이거나 완료된 Tailscale Serve 출처(짧은 재시작 동안 기존 PWA의 WS 업그레이드 403 방지).
    pub(super) fn active_origin(&self) -> Option<String> {
        match &*lock(&self.progress) {
            Progress::Ready(origin) => Some(origin.clone()),
            Progress::Preparing(origin) => origin.clone(),
            Progress::Failed { .. } => None,
        }
    }
    pub(super) fn error(&self) -> Option<String> {
        match &*lock(&self.progress) {
            Progress::Failed { message, .. } => Some(message.clone()),
            _ => None,
        }
    }
}
fn drain(reader: &mut impl Read, output: &mut Vec<u8>) -> io::Result<bool> {
    let mut buffer = [0_u8; 8192];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => return Ok(true),
            Ok(n) => {
                output.extend_from_slice(buffer.get(..n).ok_or(io::ErrorKind::InvalidData)?);
                if output.len() > 4 * 1024 * 1024 {
                    return Err(io::Error::other("Tailscale command output exceeded 4 MiB"));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}
fn command_output(command: &mut Command) -> io::Result<Output> {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null())
        .spawn()?;
    let result = (|| {
        let mut stdout =
            crate::child::PipeReader::new(child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?)?;
        let mut stderr =
            crate::child::PipeReader::new(child.stderr.take().ok_or(io::ErrorKind::BrokenPipe)?)?;
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let until = Instant::now() + COMMAND_TIMEOUT;
        loop {
            let stdout_eof = drain(&mut stdout, &mut out)?;
            let stderr_eof = drain(&mut stderr, &mut err)?;
            if let Some(status) = child.try_wait()?
                && stdout_eof
                && stderr_eof
            {
                return Ok(Output {
                    status,
                    stdout: out,
                    stderr: err,
                });
            }
            if Instant::now() >= until {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Tailscale command timed out",
                ));
            }
            thread::sleep(Duration::from_millis(10));
        }
    })();
    if result.is_err() {
        child.kill().ok();
    }
    child.wait().ok();
    result
}
fn tailscale_command(binary: impl AsRef<OsStr>) -> Command {
    // krilld는 콘솔이 없어(DETACHED) 숨기지 않으면 Windows가 호출마다 콘솔 창을 새로 띄운다.
    let mut command = krill_proto::os::background_command(binary);
    command.env("TAILSCALE_BE_CLI", "1");
    command
}
fn json_command(binary: &std::path::Path, args: &[&str]) -> io::Result<Value> {
    let output = command_output(tailscale_command(binary).args(args))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let detail = if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            format!("Tailscale command exited ({})", output.status)
        };
        return Err(io::Error::other(sanitize_cli_detail(&detail)));
    }
    serde_json::from_slice(&output.stdout).map_err(|parse_error| {
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let snippet = if !stdout.is_empty() {
            sanitize_cli_detail(&stdout)
        } else if !stderr.is_empty() {
            sanitize_cli_detail(&stderr)
        } else {
            parse_error.to_string()
        };
        io::Error::other(snippet)
    })
}

fn sanitize_cli_detail(raw: &str) -> String {
    let single_line = raw
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let mut out = String::new();
    for ch in single_line.chars().take(240) {
        if !ch.is_control() {
            out.push(ch);
        }
    }
    if out.is_empty() {
        "Tailscale command failed".to_owned()
    } else {
        out
    }
}

fn candidate_binaries() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut push_unique = |path: PathBuf| {
        if path.is_file() && !out.contains(&path) {
            out.push(path);
        }
    };
    #[cfg(target_os = "macos")]
    {
        for path in [
            "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
            "/opt/homebrew/bin/tailscale",
            "/usr/local/bin/tailscale",
        ] {
            push_unique(PathBuf::from(path));
        }
        if let Some(home) = std::env::var_os("HOME") {
            push_unique(
                PathBuf::from(home).join("Applications/Tailscale.app/Contents/MacOS/Tailscale"),
            );
        }
    }
    #[cfg(windows)]
    {
        for env_key in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
            if let Some(base) = std::env::var_os(env_key) {
                push_unique(PathBuf::from(base).join("Tailscale").join("tailscale.exe"));
            }
        }
    }
    let name = if cfg!(windows) {
        "tailscale.exe"
    } else {
        "tailscale"
    };
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            push_unique(dir.join(name));
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        for path in [
            "/usr/bin/tailscale",
            "/usr/local/bin/tailscale",
            "/usr/sbin/tailscale",
        ] {
            push_unique(PathBuf::from(path));
        }
    }
    out
}

fn binary_and_status() -> io::Result<(PathBuf, Value)> {
    if let Some(path) = std::env::var_os("KRILL_TAILSCALE_BIN") {
        let cli = PathBuf::from(path);
        let status = json_command(&cli, &["status", "--json"])?;
        return Ok((cli, status));
    }
    if cfg!(test) || std::env::var_os("KRILL_TEST_OFFLINE").is_some() {
        return Err(io::Error::other(
            "Tailscale Serve is disabled for offline fixtures",
        ));
    }
    let candidates = candidate_binaries();
    if candidates.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Tailscale CLI was not found",
        ));
    }
    // macOS 등에 앱 버전과 Homebrew 버전이 함께 설치돼 있을 때는 실제로 Running 중인 CLI를 우선 고른다.
    let mut fallback: Option<(PathBuf, Value)> = None;
    let mut last_error: Option<io::Error> = None;
    for cli in candidates {
        match json_command(&cli, &["status", "--json"]) {
            Ok(status) => {
                if status.get("BackendState").and_then(Value::as_str) == Some("Running") {
                    return Ok((cli, status));
                }
                if fallback.is_none() {
                    fallback = Some((cli, status));
                }
            }
            Err(error) => {
                last_error = Some(error);
            }
        }
    }
    if let Some(found) = fallback {
        return Ok(found);
    }
    Err(last_error
        .unwrap_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Tailscale CLI was not found")))
}
fn collect_ports(
    config: &Value,
    persistent: &mut HashSet<u16>,
    foreground: &mut HashSet<u16>,
    in_foreground: bool,
) {
    {
        let target = if in_foreground {
            &mut *foreground
        } else {
            &mut *persistent
        };
        if let Some(tcp) = config.get("TCP").and_then(Value::as_object) {
            target.extend(tcp.keys().filter_map(|port| port.parse::<u16>().ok()));
        }
        for key in ["Web", "AllowFunnel"] {
            if let Some(entries) = config.get(key).and_then(Value::as_object) {
                target.extend(
                    entries
                        .keys()
                        .filter_map(|authority| authority.rsplit_once(':')?.1.parse::<u16>().ok()),
                );
            }
        }
    }
    if let Some(fg) = config.get("Foreground").and_then(Value::as_object) {
        for child in fg.values() {
            collect_ports(child, persistent, foreground, true);
        }
    }
}

/// 포트를 고르고, `preferred`가 영구 설정이 아닌 Foreground 세션에만 일시 점유돼 있는지 함께 반환한다.
fn choose_port_detail(config: &Value, preferred: Option<u16>) -> io::Result<(u16, bool)> {
    let mut persistent = HashSet::new();
    let mut foreground = HashSet::new();
    collect_ports(config, &mut persistent, &mut foreground, false);
    let port = preferred
        .into_iter()
        .chain(18449..18549)
        .find(|port| *port > 1024 && !persistent.contains(port) && !foreground.contains(port))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::AddrInUse,
                "No unused private HTTPS port is available",
            )
        })?;
    let preferred_only_foreground =
        preferred.is_some_and(|p| p > 1024 && !persistent.contains(&p) && foreground.contains(&p));
    Ok((port, preferred_only_foreground))
}

#[cfg(test)]
fn choose_port(config: &Value, preferred: Option<u16>) -> io::Result<u16> {
    choose_port_detail(config, preferred).map(|(port, _)| port)
}

fn sort_tailscale_addrs(addrs: &mut [SocketAddr]) {
    addrs.sort_by_key(|addr| match addr {
        SocketAddr::V4(v4) if super::net::tailscale(*v4.ip()) => 0_u8,
        SocketAddr::V4(v4) if v4.ip().is_loopback() => 1_u8,
        SocketAddr::V4(_) => 2_u8,
        SocketAddr::V6(_) => 3_u8,
    });
}

fn connect_tailscale_addrs(
    host: &str,
    port: u16,
    io_timeout: Duration,
) -> Result<TcpStream, String> {
    let mut addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("DNS resolution failed for {host}: {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("no addresses resolved for {host}"));
    }
    sort_tailscale_addrs(&mut addrs);
    let mut tcp_err = None;
    let mut tcp = None;
    let per_addr = Duration::from_millis(2500).min(io_timeout);
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, per_addr) {
            Ok(stream) => {
                tcp = Some(stream);
                break;
            }
            Err(e) => tcp_err = Some(e),
        }
    }
    let stream = tcp.ok_or_else(|| {
        format!(
            "TCP connect failed: {}",
            tcp_err.map_or_else(|| "unreachable".to_owned(), |e| e.to_string())
        )
    })?;
    stream.set_nodelay(true).ok();
    stream.set_read_timeout(Some(io_timeout)).ok();
    stream.set_write_timeout(Some(io_timeout)).ok();
    Ok(stream)
}

/// 인프로세스 rustls/TCP WebSocket 핸드셰이크로 Tailscale HTTPS 엔드포인트 준비 여부를 검증한다.
/// 외부 `curl`의 2초 제한(최초 Let's Encrypt ACME 발급 중단)과 `CURL_CA_BUNDLE` 환경 오염을 없앤다.
fn probe_websocket(origin: &str, mobile_origin: &str) -> Result<(), String> {
    let (tls, host_header, host, port) =
        super::relay::parse_origin(origin).map_err(|_| "invalid Tailscale origin".to_owned())?;
    let nonce = super::e2ee::random().map_err(|e| format!("rng failed: {e}"))?;
    let key = super::ws::base64(nonce.get(..16).unwrap_or(&nonce), false);
    let stream = connect_tailscale_addrs(&host, port, PROBE_TIMEOUT)?;

    let req = format!(
        "GET /ws HTTP/1.1\r\nHost: {host_header}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {key}\r\nOrigin: {mobile_origin}\r\n\r\n"
    );
    if tls {
        let cfg = super::relay::tls_config().map_err(|e| format!("TLS init failed: {e}"))?;
        let server_name = rustls_pki_types::ServerName::try_from(host)
            .map_err(|_| "invalid TLS server name".to_owned())?;
        let conn = rustls::ClientConnection::new(cfg, server_name)
            .map_err(|e| format!("TLS handshake init failed: {e}"))?;
        let mut tls_stream = rustls::StreamOwned::new(conn, stream);
        read_probe(&mut tls_stream, &req)
    } else {
        let mut plain = stream;
        read_probe(&mut plain, &req)
    }
}

/// 정상 동작 중인 Tailscale Serve의 경량 상태 점검(WS 슬롯·인증 예산을 쓰지 않는 정적 `/manifest.json` 조회).
fn probe_http_health(origin: &str) -> Result<(), String> {
    let (tls, host_header, host, port) =
        super::relay::parse_origin(origin).map_err(|_| "invalid Tailscale origin".to_owned())?;
    let stream = connect_tailscale_addrs(&host, port, HEALTH_PROBE_TIMEOUT)?;
    let req =
        format!("GET /manifest.json HTTP/1.1\r\nHost: {host_header}\r\nConnection: close\r\n\r\n");
    if tls {
        let cfg = super::relay::tls_config().map_err(|e| format!("TLS init failed: {e}"))?;
        let server_name = rustls_pki_types::ServerName::try_from(host)
            .map_err(|_| "invalid TLS server name".to_owned())?;
        let conn = rustls::ClientConnection::new(cfg, server_name)
            .map_err(|e| format!("TLS handshake init failed: {e}"))?;
        let mut tls_stream = rustls::StreamOwned::new(conn, stream);
        read_http_ok(&mut tls_stream, &req)
    } else {
        let mut plain = stream;
        read_http_ok(&mut plain, &req)
    }
}

fn read_http_ok(io: &mut (impl Read + Write), req: &str) -> Result<(), String> {
    io.write_all(req.as_bytes())
        .map_err(|e| format!("HTTP health write failed: {e}"))?;
    io.flush()
        .map_err(|e| format!("HTTP health flush failed: {e}"))?;
    let mut line = Vec::with_capacity(64);
    let mut byte = [0_u8; 1];
    let deadline = Instant::now() + HEALTH_PROBE_TIMEOUT;
    while Instant::now() < deadline && line.len() < 256 {
        match io.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => {
                let [b] = byte;
                if b == b'\n' {
                    break;
                }
                if b != b'\r' {
                    line.push(b);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(format!("HTTP health read failed: {e}")),
        }
    }
    let status_line = String::from_utf8_lossy(&line);
    let mut parts = status_line.split_whitespace();
    let proto = parts.next().unwrap_or("");
    let code = parts.next().unwrap_or("");
    if proto.starts_with("HTTP/1.") && code == "200" {
        Ok(())
    } else {
        Err(format!("unexpected health status: {}", status_line.trim()))
    }
}

fn read_probe(io: &mut (impl Read + Write), req: &str) -> Result<(), String> {
    io.write_all(req.as_bytes())
        .map_err(|e| format!("TLS/WS request write failed: {e}"))?;
    io.flush()
        .map_err(|e| format!("TLS/WS request flush failed: {e}"))?;
    let mut buf = Vec::with_capacity(512);
    let mut chunk = [0_u8; 512];
    let deadline = Instant::now() + PROBE_TIMEOUT;
    while Instant::now() < deadline && buf.len() < 4096 {
        match io.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(chunk.get(..n).unwrap_or_default());
                if buf.starts_with(b"HTTP/1.1 101")
                    && buf
                        .windows(b"\"version\":2".len())
                        .any(|w| w == b"\"version\":2")
                {
                    return Ok(());
                }
                // HTTP 헤더가 끝났는데 101이 아니면 즉시 실패 사유를 반환한다.
                if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    && !buf.starts_with(b"HTTP/1.1 101")
                {
                    let status_line = String::from_utf8_lossy(buf.get(..end).unwrap_or(&buf))
                        .lines()
                        .next()
                        .unwrap_or("non-101 response")
                        .trim()
                        .to_owned();
                    return Err(format!("unexpected HTTP response: {status_line}"));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => {
                return Err(format!("TLS/WS read failed: {e}"));
            }
        }
    }
    Err("WebSocket challenge was not received".to_owned())
}

fn classify_guard_output(raw: &str) -> Option<String> {
    let clean = sanitize_cli_detail(raw);
    let lower = clean.to_ascii_lowercase();
    if lower.contains("serve is not enabled") || lower.contains("login.tailscale.com/f/serve") {
        return Some(format!(
            "Tailscale Serve is not enabled on your tailnet ({clean})"
        ));
    }
    if lower.contains("access denied") || lower.contains("--operator") {
        return Some(format!("Tailscale Serve permission denied ({clean})"));
    }
    if lower.contains("https") && lower.contains("not enabled") {
        return Some(format!(
            "Tailscale HTTPS certificates are not enabled ({clean})"
        ));
    }
    None
}

fn is_config_failure(reason: &str) -> bool {
    matches!(
        reason,
        "cli_not_installed" | "serve_not_enabled" | "https_not_enabled" | "permission_denied"
    )
}

fn classify_serve_failure_reason(error: &io::Error) -> &'static str {
    let lower = error.to_string().to_ascii_lowercase();
    if lower.contains("not installed") || lower.contains("was not found") {
        "cli_not_installed"
    } else if lower.contains("not connected") {
        "not_connected"
    } else if lower.contains("serve is not enabled") {
        "serve_not_enabled"
    } else if lower.contains("permission denied") || lower.contains("access denied") {
        "permission_denied"
    } else if lower.contains("certificate")
        || lower.contains("https") && lower.contains("not enabled")
    {
        "https_not_enabled"
    } else if lower.contains("dns resolution") {
        "dns_failed"
    } else if lower.contains("tls") {
        "tls_failed"
    } else if lower.contains("tcp connect") {
        "tcp_failed"
    } else if lower.contains("websocket") || lower.contains("probe") || lower.contains("status") {
        "ws_probe_failed"
    } else if lower.contains("exited") || lower.contains("stopped") {
        "serve_exited"
    } else {
        "serve_failed"
    }
}

fn serve(
    port: u16,
    mobile_origin: &str,
    dir: Option<&std::path::Path>,
    progress: &Mutex<Progress>,
    stop: &AtomicBool,
    wake: &(dyn Fn() + Send + Sync),
) -> io::Result<()> {
    let (cli, status) = binary_and_status()?;
    if status.get("BackendState").and_then(Value::as_str) != Some("Running") {
        return Err(io::Error::other("Tailscale is not connected"));
    }
    let domain = status
        .get("CertDomains")
        .and_then(Value::as_array)
        .and_then(|domains| domains.first())
        .and_then(Value::as_str)
        .filter(|domain| {
            domain.ends_with(".ts.net")
                && domain
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        })
        .ok_or_else(|| io::Error::other("Tailscale has no trusted HTTPS certificate domain"))?;
    let receipt_path = dir.map(|dir| dir.join("mobile-tailscale-serve.json"));
    let preferred = receipt_path
        .as_deref()
        .and_then(|path| super::devices::read_private(path).ok().flatten())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|receipt| {
            receipt
                .get("https_port")?
                .as_u64()
                .and_then(|port| u16::try_from(port).ok())
        });
    // 데몬 핸드오버·재시작 직후 이전 foreground Serve가 정리되는 동안 preferred 포트가 잠깐 점유될 수 있다.
    // 영구(--bg) 설정이 아닌 Foreground 점유일 때만 최대 4초 기다려 기존 HTTPS 포트를 안정적으로 회수한다.
    let config = json_command(&cli, &["serve", "status", "--json"])?;
    let (mut https_port, mut wait_handover) = choose_port_detail(&config, preferred)?;
    if let Some(pref) = preferred
        && wait_handover
        && https_port != pref
    {
        let wait_until = Instant::now() + HANDOVER_WAIT;
        while Instant::now() < wait_until && !stop.load(Ordering::Acquire) {
            thread::sleep(Duration::from_millis(150));
            if let Ok(next_config) = json_command(&cli, &["serve", "status", "--json"])
                && let Ok((next_port, still_fg)) = choose_port_detail(&next_config, preferred)
            {
                https_port = next_port;
                wait_handover = still_fg;
                if https_port == pref || !wait_handover {
                    break;
                }
            }
        }
    }
    let origin = format!("https://{domain}:{https_port}");
    *lock(progress) = Progress::Preparing(Some(origin.clone()));
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    let executable = std::env::current_exe()?;
    if executable.file_stem().is_none_or(|name| name != "krilld") {
        return Err(io::Error::other(
            "The krilld Serve guard is unavailable in this process",
        ));
    }
    let mut guard = krill_proto::os::background_command(executable)
        .arg("--mobile-tailscale-serve-guard")
        .arg(cli)
        .arg(https_port.to_string())
        .arg(port.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let owner = guard.stdin.take();
    let mut guard_err = guard
        .stderr
        .take()
        .and_then(|pipe| crate::child::PipeReader::new(pipe).ok());
    let mut guard_log = Vec::new();
    let result = (|| {
        let deadline = Instant::now() + READY_TIMEOUT;
        loop {
            if stop.load(Ordering::Acquire) {
                return Ok(());
            }
            if let Some(reader) = guard_err.as_mut() {
                drain_bounded(reader, &mut guard_log, GUARD_LOG_LIMIT);
                if let Some(reason) = classify_guard_output(&String::from_utf8_lossy(&guard_log)) {
                    return Err(io::Error::other(reason));
                }
            }
            if let Some(status) = guard.try_wait()? {
                if let Some(reader) = guard_err.as_mut() {
                    drain_bounded(reader, &mut guard_log, GUARD_LOG_LIMIT);
                }
                let detail = String::from_utf8_lossy(&guard_log).trim().to_owned();
                if let Some(reason) = classify_guard_output(&detail) {
                    return Err(io::Error::other(reason));
                }
                if !detail.is_empty() {
                    return Err(io::Error::other(format!(
                        "Tailscale Serve exited ({status}): {}",
                        sanitize_cli_detail(&detail)
                    )));
                }
                return Err(io::Error::other(format!(
                    "Tailscale Serve exited ({status})"
                )));
            }
            match probe_websocket(&origin, mobile_origin) {
                Ok(()) => {
                    if let Some(path) = receipt_path.as_deref() {
                        super::devices::write_private(
                            path,
                            &serde_json::to_vec(&serde_json::json!({
                                "https_port": https_port, "loopback_port": port, "domain": domain,
                            }))
                            .map_err(io::Error::other)?,
                        )
                        .ok();
                    }
                    *lock(progress) = Progress::Ready(origin.clone());
                    wake();
                    break;
                }
                Err(error) => {
                    if Instant::now() >= deadline {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            format!("The private HTTPS WebSocket did not become ready ({error})"),
                        ));
                    }
                }
            }
            thread::sleep(Duration::from_millis(200));
        }
        let mut last_health_check = Instant::now();
        let mut consecutive_failures = 0_u8;
        let mut last_mono = Instant::now();
        let mut last_wall = SystemTime::now();
        while !stop.load(Ordering::Acquire) {
            if let Some(reader) = guard_err.as_mut() {
                drain_bounded(reader, &mut guard_log, GUARD_LOG_LIMIT);
            }
            if guard.try_wait()?.is_some() {
                let detail = String::from_utf8_lossy(&guard_log).trim().to_owned();
                return Err(io::Error::other(if detail.is_empty() {
                    "Tailscale Serve stopped".to_owned()
                } else {
                    format!("Tailscale Serve stopped: {}", sanitize_cli_detail(&detail))
                }));
            }
            let now_mono = Instant::now();
            let now_wall = SystemTime::now();
            let mono_elapsed = now_mono.saturating_duration_since(last_mono);
            let wall_elapsed = now_wall.duration_since(last_wall).unwrap_or_default();
            last_mono = now_mono;
            last_wall = now_wall;
            let woke_from_sleep = wall_elapsed > mono_elapsed.saturating_add(SLEEP_JUMP);
            let due = if consecutive_failures > 0 {
                last_health_check.elapsed() >= HEALTH_RETRY_DELAY
            } else {
                woke_from_sleep || last_health_check.elapsed() >= HEALTH_CHECK_INTERVAL
            };
            if due {
                last_health_check = Instant::now();
                match probe_http_health(&origin) {
                    Ok(()) => {
                        consecutive_failures = 0;
                    }
                    Err(error) => {
                        consecutive_failures = consecutive_failures.saturating_add(1);
                        if consecutive_failures >= 2 {
                            return Err(io::Error::other(format!(
                                "Tailscale HTTPS health probe failed ({error})"
                            )));
                        }
                    }
                }
            }
            thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    })();
    drop(owner);
    wait_guard(&mut guard);
    result
}

fn drain_bounded(reader: &mut impl Read, out: &mut Vec<u8>, limit: usize) {
    let mut buf = [0_u8; 1024];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let remaining = limit.saturating_sub(out.len());
                if remaining > 0 {
                    out.extend_from_slice(buf.get(..n.min(remaining)).unwrap_or_default());
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
}
fn wait_guard(child: &mut Child) {
    let until = Instant::now() + COMMAND_TIMEOUT;
    while child.try_wait().ok().flatten().is_none() && Instant::now() < until {
        thread::sleep(Duration::from_millis(25));
    }
    if child.try_wait().ok().flatten().is_none() {
        child.kill().ok();
    }
    child.wait().ok();
}
/// Runs before daemon startup. EOF means its owning daemon exited, including SIGKILL.
pub fn run_guard(mut args: impl Iterator<Item = OsString>) -> ExitCode {
    let (Some(cli), Some(https), Some(loopback)) = (args.next(), args.next(), args.next()) else {
        return ExitCode::from(2);
    };
    let ports = https
        .to_str()
        .and_then(|port| port.parse::<u16>().ok())
        .zip(loopback.to_str().and_then(|port| port.parse::<u16>().ok()));
    let Some((https, loopback)) = ports.filter(|(https, loopback)| *https > 1024 && *loopback > 0)
    else {
        return ExitCode::from(2);
    };
    let Ok(child) = tailscale_command(cli)
        .arg("serve")
        .arg(format!("--https={https}"))
        .arg(format!("http://127.0.0.1:{loopback}"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    else {
        return ExitCode::FAILURE;
    };
    guard_child(child, io::stdin())
}
fn forward_pipe(reader: Option<&mut impl Read>, forwarded: &mut usize) {
    let Some(reader) = reader else {
        return;
    };
    let mut buf = [0_u8; 1024];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let remaining = GUARD_LOG_LIMIT.saturating_sub(*forwarded);
                if remaining > 0 {
                    let take = n.min(remaining);
                    if let Some(slice) = buf.get(..take) {
                        io::stderr().write_all(slice).ok();
                        io::stderr().flush().ok();
                        *forwarded = forwarded.saturating_add(take);
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
}
fn terminate_child(child: &mut Child) {
    #[cfg(unix)]
    {
        if let Ok(raw) = i32::try_from(child.id())
            && let Some(pid) = rustix::process::Pid::from_raw(raw)
        {
            rustix::process::kill_process(pid, rustix::process::Signal::TERM).ok();
            let until = Instant::now() + Duration::from_millis(1500);
            while child.try_wait().ok().flatten().is_none() && Instant::now() < until {
                thread::sleep(Duration::from_millis(25));
            }
        }
    }
    if child.try_wait().ok().flatten().is_none() {
        child.kill().ok();
    }
    child.wait().ok();
}
fn guard_child(mut child: Child, mut owner: impl Read + Send + 'static) -> ExitCode {
    let mut child_out = child
        .stdout
        .take()
        .and_then(|pipe| crate::child::PipeReader::new(pipe).ok());
    let mut child_err = child
        .stderr
        .take()
        .and_then(|pipe| crate::child::PipeReader::new(pipe).ok());
    let mut forwarded = 0_usize;
    let (tx, owner_closed) = std::sync::mpsc::channel();
    if thread::Builder::new()
        .name("serve-owner".into())
        .spawn(move || {
            let mut buffer = [0_u8; 32];
            while owner.read(&mut buffer).is_ok_and(|n| n > 0) {}
            tx.send(()).ok();
        })
        .is_err()
    {
        terminate_child(&mut child);
        return ExitCode::FAILURE;
    }
    loop {
        forward_pipe(child_out.as_mut(), &mut forwarded);
        forward_pipe(child_err.as_mut(), &mut forwarded);
        match child.try_wait() {
            Ok(Some(_)) => {
                forward_pipe(child_out.as_mut(), &mut forwarded);
                forward_pipe(child_err.as_mut(), &mut forwarded);
                return ExitCode::FAILURE;
            }
            Ok(None) => {}
            Err(_) => break,
        }
        match owner_closed.recv_timeout(Duration::from_millis(50)) {
            Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    terminate_child(&mut child);
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[cfg(unix)]
    fn status_queries_force_cli_mode_without_terminal_environment() {
        use std::os::unix::fs::PermissionsExt as _;

        const CHILD: &str = "KRILL_TEST_TAILSCALE_STATUS_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let name = std::thread::current().name().unwrap().to_owned();
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &name, "--nocapture"])
                .env(CHILD, "1")
                .env("TAILSCALE_BE_CLI", "0")
                .env_remove("TERM")
                .env_remove("SHLVL")
                .env_remove("TERM_PROGRAM")
                .env_remove("PS1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let directory =
            std::env::temp_dir().join(format!("krill-tailscale-status-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let binary = directory.join("tailscale");
        std::fs::write(
            &binary,
            r"#!/usr/bin/env python3
import json,os,sys
if os.environ.get('TAILSCALE_BE_CLI') != '1':
    print('The Tailscale GUI failed to start.')
else:
    print(json.dumps({'args':sys.argv[1:],'terminal':[k for k in ('TERM','SHLVL','TERM_PROGRAM','PS1') if k in os.environ]}))
",
        )
        .unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        let results = [
            json_command(&binary, &["status", "--json"]),
            json_command(&binary, &["serve", "status", "--json"]),
        ];
        std::fs::remove_dir_all(directory).unwrap();
        for (result, args) in results.into_iter().zip([
            serde_json::json!(["status", "--json"]),
            serde_json::json!(["serve", "status", "--json"]),
        ]) {
            let value = result.unwrap();
            assert_eq!(value["args"], args);
            assert_eq!(value["terminal"], serde_json::json!([]));
        }
    }

    #[test]
    #[cfg(unix)]
    fn guard_kills_and_reaps_its_child_when_owner_pipe_closes() {
        let child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let started = Instant::now();
        assert_eq!(
            guard_child(child, io::Cursor::new(Vec::<u8>::new())),
            ExitCode::SUCCESS
        );
        assert!(started.elapsed() < Duration::from_secs(2));
    }
    #[test]
    #[cfg(unix)]
    fn guard_exits_when_child_dies_with_owner_pipe_still_open() {
        let child = Command::new("/usr/bin/true").spawn().unwrap();
        let (owner, writer) = std::os::unix::net::UnixStream::pair().unwrap();
        let started = Instant::now();
        assert_eq!(guard_child(child, owner), ExitCode::FAILURE);
        assert!(started.elapsed() < Duration::from_secs(2));
        drop(writer);
    }
    #[test]
    fn failed_endpoint_retries_after_bounded_backoff() {
        let serve = Serve::fixture(1234, "https://desktop.tail123.ts.net:18449".into());
        *lock(&serve.progress) = Progress::Failed {
            message: "offline".into(),
            failed_at: Instant::now(),
            config_error: false,
        };
        assert!(!serve.retry_due());
        *lock(&serve.progress) = Progress::Failed {
            message: "offline".into(),
            failed_at: Instant::now().checked_sub(Duration::from_secs(31)).unwrap(),
            config_error: false,
        };
        assert!(serve.retry_due());
    }
    #[test]
    #[cfg(unix)]
    fn status_output_larger_than_the_pipe_capacity_is_drained_before_waiting() {
        let output = command_output(Command::new("python3").args([
            "-c",
            "import json,sys;sys.stderr.write('x'*200000);print(json.dumps({'Peer': 'x'*200000}))",
        ]))
        .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stderr.len(), 200_000);
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap()["Peer"]
                .as_str()
                .unwrap()
                .len(),
            200_000
        );
    }
    #[test]
    fn chooses_only_unused_private_ports_across_background_and_foreground() {
        let config = serde_json::json!({"TCP":{"443":{"HTTPS":true},"18449":{"HTTPS":true}},"AllowFunnel":{"desktop.ts.net:443":true,"desktop.ts.net:18452":true},"Foreground":{"other":{"TCP":{"18450":{"HTTPS":true}},"Web":{"desktop.ts.net:18451":{}}}}});
        let before = config.clone();
        assert_eq!(choose_port(&config, Some(443)).unwrap(), 18453);
        assert_eq!(config, before);
    }
    #[test]
    fn guard_output_classifier_surfaces_tailscale_serve_and_permission_errors() {
        let serve_off = classify_guard_output(
            "Serve is not enabled on your tailnet. To enable, visit:\n  https://login.tailscale.com/f/serve?node=abc\n",
        )
        .unwrap();
        assert!(serve_off.contains("Serve is not enabled"));
        assert!(serve_off.contains("login.tailscale.com/f/serve"));
        let denied = classify_guard_output(
            "Access denied: serve config denied; run tailscale set --operator=$USER",
        )
        .unwrap();
        assert!(denied.contains("permission denied"));
        assert!(classify_guard_output("Available within your tailnet").is_none());
    }
    #[test]
    fn in_process_probe_websocket_succeeds_fast_and_reports_http_failure() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let ok_server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            assert!(
                super::super::ws::upgrade(&mut stream, Some("https://krill-mobile.pages.dev"))
                    .unwrap()
            );
            super::super::ws::write(
                &mut stream,
                super::super::ws::TEXT,
                br#"{"version":2,"challenge":"00"}"#,
            )
            .unwrap();
        });
        let origin = format!("http://127.0.0.1:{port}");
        let started = Instant::now();
        probe_websocket(&origin, "https://krill-mobile.pages.dev").unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "in-process probe must return immediately once challenge arrives"
        );
        ok_server.join().unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let err_server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0_u8; 512];
            assert!(stream.read(&mut buf).unwrap() > 0);
            stream
                .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                .unwrap();
        });
        let err = probe_websocket(
            &format!("http://127.0.0.1:{port}"),
            "https://krill-mobile.pages.dev",
        )
        .unwrap_err();
        assert!(err.contains("502 Bad Gateway"), "got {err}");
        err_server.join().unwrap();
    }
    #[test]
    fn choose_port_detail_distinguishes_persistent_and_foreground_occupancy() {
        let fg_only = serde_json::json!({
            "Foreground": {"prev": {"TCP": {"18449": {"HTTPS": true}}}}
        });
        assert_eq!(
            choose_port_detail(&fg_only, Some(18449)).unwrap(),
            (18450, true)
        );
        assert_eq!(
            choose_port_detail(&fg_only, Some(18451)).unwrap(),
            (18451, false)
        );

        let persistent = serde_json::json!({
            "TCP": {"18449": {"HTTPS": true}}
        });
        assert_eq!(
            choose_port_detail(&persistent, Some(18449)).unwrap(),
            (18450, false)
        );
    }
    #[test]
    fn sort_tailscale_addrs_prefers_tailscale_ipv4_before_ipv6() {
        let v6: SocketAddr = "[fd7a:115c:a1e0::1]:18449".parse().unwrap();
        let lan: SocketAddr = "192.168.1.5:18449".parse().unwrap();
        let lo: SocketAddr = "127.0.0.1:18449".parse().unwrap();
        let ts: SocketAddr = "100.64.10.20:18449".parse().unwrap();
        let mut addrs = [v6, lan, lo, ts];
        sort_tailscale_addrs(&mut addrs);
        assert_eq!(addrs, [ts, lo, lan, v6]);
    }
    #[test]
    fn probe_http_health_accepts_200_and_rejects_502() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let ok_server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req = [0_u8; 256];
            let n = stream.read(&mut req).unwrap();
            assert!(String::from_utf8_lossy(&req[..n]).starts_with("GET /manifest.json "));
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                .unwrap();
        });
        probe_http_health(&format!("http://127.0.0.1:{port}")).unwrap();
        ok_server.join().unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let err_server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req = [0_u8; 256];
            assert!(stream.read(&mut req).unwrap() > 0);
            stream
                .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                .unwrap();
        });
        assert!(probe_http_health(&format!("http://127.0.0.1:{port}")).is_err());
        err_server.join().unwrap();
    }
    #[test]
    fn config_vs_transient_failure_classification() {
        for msg in [
            "Tailscale CLI was not found",
            "Tailscale Serve is not enabled on your tailnet",
            "Tailscale Serve permission denied",
            "Tailscale has no trusted HTTPS certificate domain",
        ] {
            let reason = classify_serve_failure_reason(&io::Error::other(msg));
            assert!(is_config_failure(reason), "{msg} -> {reason}");
        }
        for msg in [
            "Tailscale is not connected",
            "Tailscale Serve stopped",
            "Tailscale HTTPS health probe failed (connection refused)",
            "TCP connect failed: timed out",
        ] {
            let reason = classify_serve_failure_reason(&io::Error::other(msg));
            assert!(!is_config_failure(reason), "{msg} -> {reason}");
        }
    }
}
