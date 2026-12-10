// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! Outbound GitHub issue/PR comment [`PlatformSender`] for Krill Bots external conversations.
//!
//! Enables immediate reply delivery while helper workers run (Orca #47532) and restart-cut
//! interruption notices (Orca #47898) on GitHub-linked bot conversations.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use krill_proto::bots::ExternalSource;
use krill_proto::os::ffi::OsStrExt as _;
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::bots::connectors::policy_for_api_base;
use crate::bots::connectors::router::{DeliveryTarget, PlatformSender, sanitize_error_for_status};
use crate::bots::http_client::{self, HttpMethod, HttpRequest, SsrfPolicy};

/// Production GitHub REST API base URL.
pub const DEFAULT_GITHUB_API_BASE: &str = "https://api.github.com";
/// Safe single-comment length for GitHub issue/PR comments (GitHub hard cap is 65,536 chars).
pub const GITHUB_MAX_COMMENT_CHARS: usize = 60_000;
const API_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const GH_TOKEN_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_GH_TOKEN_BYTES: usize = 16 * 1024;

enum GitHubAuth {
    Token(Zeroizing<String>),
    GhCli { bin_override: Option<PathBuf> },
}

/// GitHub REST API v3 client implementing [`PlatformSender`] for issue/PR comments.
pub struct GitHubSender {
    api_base: String,
    auth: GitHubAuth,
    ssrf_policy: SsrfPolicy,
}

impl std::fmt::Debug for GitHubSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitHubSender")
            .field("api_base", &self.api_base)
            .field(
                "uses_gh_cli",
                &matches!(self.auth, GitHubAuth::GhCli { .. }),
            )
            .finish_non_exhaustive()
    }
}

impl GitHubSender {
    #[must_use]
    pub fn new(api_base: &str, token: Zeroizing<String>) -> Self {
        let base = api_base.trim_end_matches('/').to_owned();
        let ssrf_policy = policy_for_api_base(&base);
        Self {
            api_base: base,
            auth: GitHubAuth::Token(token),
            ssrf_policy,
        }
    }

    /// Creates a [`GitHubSender`] that resolves its bearer token dynamically via `gh auth token`
    /// when `use_gh_cli` is enabled without a vault token.
    #[must_use]
    pub fn new_with_gh_cli(api_base: &str) -> Self {
        let base = api_base.trim_end_matches('/').to_owned();
        let ssrf_policy = policy_for_api_base(&base);
        Self {
            api_base: base,
            auth: GitHubAuth::GhCli { bin_override: None },
            ssrf_policy,
        }
    }

    #[cfg(all(test, unix))]
    pub(crate) fn new_with_gh_cli_bin(api_base: &str, gh_bin: PathBuf) -> Self {
        let base = api_base.trim_end_matches('/').to_owned();
        let ssrf_policy = policy_for_api_base(&base);
        Self {
            api_base: base,
            auth: GitHubAuth::GhCli {
                bin_override: Some(gh_bin),
            },
            ssrf_policy,
        }
    }

    fn resolve_token(&self) -> io::Result<Zeroizing<String>> {
        match &self.auth {
            GitHubAuth::Token(tok) => Ok(tok.clone()),
            GitHubAuth::GhCli { bin_override } => resolve_gh_cli_token(bin_override.as_deref()),
        }
    }

    fn send_json(&self, method: HttpMethod, path: &str, payload: &Value) -> io::Result<Value> {
        let token = self.resolve_token()?;
        let body = serde_json::to_vec(payload).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "failed to encode GitHub API payload",
            )
        })?;
        let url = format!("{}{path}", self.api_base);
        let req = HttpRequest::new(method, url)
            .with_header("Authorization", format!("Bearer {}", token.as_str()))
            .with_header("Accept", "application/vnd.github+json")
            .with_header("X-GitHub-Api-Version", "2022-11-28")
            .with_header("Content-Type", "application/json")
            .with_body(body)
            .with_timeout(API_REQUEST_TIMEOUT)
            .with_ssrf_policy(self.ssrf_policy);
        let resp = http_client::send(&req)
            .map_err(|err| io::Error::new(err.kind(), "GitHub REST transport error"))?;
        if resp.is_success() {
            if resp.body.is_empty() {
                return Ok(Value::Null);
            }
            resp.json().map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "GitHub REST API returned invalid JSON",
                )
            })
        } else {
            let parsed: Value = resp.json().unwrap_or(Value::Null);
            let msg = parsed
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("github_api_error");
            Err(io::Error::other(format!(
                "HTTP {}: {}",
                resp.status,
                sanitize_error_for_status(msg)
            )))
        }
    }
}

fn drain_bounded_gh_pipe<R: io::Read + Send + 'static>(
    pipe: Option<R>,
) -> io::Result<JoinHandle<Vec<u8>>> {
    thread::Builder::new()
        .name("bot-gh-tok".to_owned())
        .stack_size(64 * 1024)
        .spawn(move || {
            let Some(mut reader) = pipe else {
                return Vec::new();
            };
            let mut out = Vec::new();
            let mut buf = [0u8; 2048];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let remain = MAX_GH_TOKEN_BYTES.saturating_sub(out.len());
                        if remain > 0 {
                            out.extend_from_slice(buf.get(..n.min(remain)).unwrap_or_default());
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            out
        })
}

fn resolve_gh_binary(login_path: &OsStr) -> PathBuf {
    if let Some(found) = krill_proto::agent::which("gh", login_path) {
        return found;
    }
    if let Some(env_path) = std::env::var_os("PATH")
        && let Some(found) = krill_proto::agent::which("gh", &env_path)
    {
        return found;
    }
    #[cfg(unix)]
    {
        if let Some(home) = krill_proto::os::home_dir() {
            let fallback = crate::shell::fallback_agent_path(Some(home.as_os_str().as_bytes()));
            if let Some(found) = krill_proto::agent::which("gh", OsStr::from_bytes(&fallback)) {
                return found;
            }
        }
        for dir in [Path::new("/opt/homebrew/bin"), Path::new("/usr/local/bin")] {
            if let Some(found) = krill_proto::agent::which("gh", dir.as_os_str()) {
                return found;
            }
        }
    }
    PathBuf::from("gh")
}

fn resolve_gh_cli_token(bin_override: Option<&Path>) -> io::Result<Zeroizing<String>> {
    let login_path = OsStr::from_bytes(crate::shell::login_path());
    let gh_bin = bin_override.map_or_else(|| resolve_gh_binary(login_path), Path::to_path_buf);
    let mut cmd = krill_proto::os::background_command(&gh_bin);
    if bin_override.is_none() && !login_path.is_empty() {
        cmd.env("PATH", login_path);
    }
    let mut child = cmd
        .args(["auth", "token"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("failed to launch gh CLI: {}", err.kind()),
            )
        })?;
    let stdout_handle = match drain_bounded_gh_pipe(child.stdout.take()) {
        Ok(h) => h,
        Err(err) => {
            krill_proto::os::kill_tree(&mut child);
            return Err(err);
        }
    };
    let stderr_handle = match drain_bounded_gh_pipe(child.stderr.take()) {
        Ok(h) => h,
        Err(err) => {
            krill_proto::os::kill_tree(&mut child);
            stdout_handle.join().ok();
            return Err(err);
        }
    };
    let deadline = Instant::now() + GH_TOKEN_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if Instant::now() >= deadline => {
                krill_proto::os::kill_tree(&mut child);
                stdout_handle.join().ok();
                stderr_handle.join().ok();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "gh auth token timed out",
                ));
            }
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(err) => {
                krill_proto::os::kill_tree(&mut child);
                stdout_handle.join().ok();
                stderr_handle.join().ok();
                return Err(err);
            }
        }
    };
    let stdout_bytes = stdout_handle.join().unwrap_or_default();
    let _stderr_bytes = stderr_handle.join().unwrap_or_default();
    if !status.success() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "gh auth token failed (check `gh auth status`)",
        ));
    }
    let raw = Zeroizing::new(String::from_utf8_lossy(&stdout_bytes).into_owned());
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "gh auth token returned empty token",
        ));
    }
    Ok(Zeroizing::new(trimmed.to_owned()))
}

/// Parses `(owner, repo, issue_number)` from a GitHub [`DeliveryTarget`].
///
/// Accepts either `channel_id = "owner/repo#42"` or `channel_id = "owner/repo"` with
/// `thread_id = Some("42")` / `Some("#42")`.
pub(crate) fn parse_github_target(target: &DeliveryTarget) -> io::Result<(&str, &str, u64)> {
    let channel = target.channel_id.trim();
    let (repo_part, raw_num) = if let Some((repo, num)) = channel.split_once('#') {
        (repo.trim(), num.trim())
    } else if let Some(tid) = target.thread_id.as_deref() {
        (channel, tid.trim().trim_start_matches('#'))
    } else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "GitHub target requires owner/repo#number or thread_id",
        ));
    };
    let (owner, repo) = repo_part.split_once('/').ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "GitHub target channel must be owner/repo",
        )
    })?;
    let valid_ident = |s: &str| {
        !s.is_empty()
            && !s.contains("..")
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    if !valid_ident(owner) || !valid_ident(repo) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid GitHub owner/repo identifier",
        ));
    }
    let number = raw_num
        .parse::<u64>()
        .ok()
        .filter(|&n| n > 0)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid GitHub issue/PR number",
            )
        })?;
    Ok((owner, repo, number))
}

impl PlatformSender for GitHubSender {
    fn source(&self) -> ExternalSource {
        ExternalSource::GitHub
    }

    fn max_chunk_chars(&self) -> usize {
        GITHUB_MAX_COMMENT_CHARS
    }

    fn send_message(&self, target: &DeliveryTarget, text: &str) -> io::Result<String> {
        let (owner, repo, number) = parse_github_target(target)?;
        let path = format!("/repos/{owner}/{repo}/issues/{number}/comments");
        let parsed = self.send_json(HttpMethod::Post, &path, &json!({ "body": text }))?;
        let id = parsed
            .get("id")
            .and_then(|v| {
                v.as_u64().map(|n| n.to_string()).or_else(|| {
                    v.as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                })
            })
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "GitHub comment response omitted id",
                )
            })?;
        Ok(id)
    }

    fn edit_message(
        &self,
        target: &DeliveryTarget,
        message_id: &str,
        text: &str,
    ) -> io::Result<()> {
        let (owner, repo, _number) = parse_github_target(target)?;
        let comment_id = message_id.trim();
        if comment_id.is_empty() || !comment_id.bytes().all(|b| b.is_ascii_digit()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid GitHub comment id",
            ));
        }
        let path = format!("/repos/{owner}/{repo}/issues/comments/{comment_id}");
        self.send_json(HttpMethod::Patch, &path, &json!({ "body": text }))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn github_sender_posts_and_edits_issue_comments_and_rejects_bad_targets() {
        let bad = DeliveryTarget {
            source: ExternalSource::GitHub,
            workspace_id: None,
            channel_id: "../evil/repo#1".to_owned(),
            thread_id: None,
            reply_to_message_id: None,
        };
        assert!(parse_github_target(&bad).is_err());

        let t1 = DeliveryTarget {
            source: ExternalSource::GitHub,
            workspace_id: None,
            channel_id: "craftowen/krill#42".to_owned(),
            thread_id: None,
            reply_to_message_id: None,
        };
        assert_eq!(
            parse_github_target(&t1).unwrap(),
            ("craftowen", "krill", 42)
        );

        let t2 = DeliveryTarget {
            source: ExternalSource::GitHub,
            workspace_id: None,
            channel_id: "craftowen/krill".to_owned(),
            thread_id: Some("99".to_owned()),
            reply_to_message_id: None,
        };
        assert_eq!(
            parse_github_target(&t2).unwrap(),
            ("craftowen", "krill", 99)
        );

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = thread::spawn(move || {
            let mut seen = Vec::new();
            for idx in 0..2 {
                let (mut sock, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                seen.push(req);
                let body = if idx == 0 {
                    r#"{"id":55501}"#
                } else {
                    r#"{"id":55501,"body":"updated"}"#
                };
                let wire = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(wire.as_bytes()).unwrap();
            }
            seen
        });

        let sender = GitHubSender::new(
            &format!("http://{addr}"),
            Zeroizing::new("ghp_test".to_owned()),
        );
        let id = sender.send_message(&t1, "Started helper worker.").unwrap();
        assert_eq!(id, "55501");
        sender.edit_message(&t1, &id, "Updated note.").unwrap();

        let seen = srv.join().unwrap();
        assert!(seen[0].starts_with("POST /repos/craftowen/krill/issues/42/comments "));
        assert!(seen[0].contains("Started helper worker."));
        assert!(seen[1].starts_with("PATCH /repos/craftowen/krill/issues/comments/55501 "));
    }

    #[test]
    fn github_sender_rejects_non_json_and_missing_id_on_200() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = thread::spawn(move || {
            for body in ["<html>proxy error</html>", "{}"] {
                let (mut sock, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let _n = sock.read(&mut buf).unwrap_or(0);
                let wire = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(wire.as_bytes()).unwrap();
            }
        });
        let sender = GitHubSender::new(
            &format!("http://{addr}"),
            Zeroizing::new("ghp_test".to_owned()),
        );
        let target = DeliveryTarget {
            source: ExternalSource::GitHub,
            workspace_id: None,
            channel_id: "craftowen/krill#42".to_owned(),
            thread_id: None,
            reply_to_message_id: None,
        };
        assert_eq!(
            sender.send_message(&target, "hi").unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            sender.send_message(&target, "hi").unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        srv.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn github_sender_resolves_bearer_token_via_gh_cli_when_configured() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = std::env::temp_dir().join(format!("krill-gh-cli-sender-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let stub = dir.join("gh");
        std::fs::write(&stub, "#!/bin/sh\necho gho_cli_stub_token\n").unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = sock.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let body = r#"{"id":77701}"#;
            let wire = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(wire.as_bytes()).unwrap();
            req
        });

        let sender = GitHubSender::new_with_gh_cli_bin(&format!("http://{addr}"), stub);
        let target = DeliveryTarget {
            source: ExternalSource::GitHub,
            workspace_id: None,
            channel_id: "craftowen/krill#7".to_owned(),
            thread_id: None,
            reply_to_message_id: None,
        };
        let cid = sender.send_message(&target, "gh cli reply").unwrap();
        assert_eq!(cid, "77701");
        let req = srv.join().unwrap();
        assert!(req.contains("Authorization: Bearer gho_cli_stub_token"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
