// Adapted from Orca (Copyright (c) 2026 Lovecast Inc., MIT License).
//! Orca-parity bot chat conversation title generation, sanitization, fallback naming,
//! and bounded subprocess execution.

use std::ffi::OsStr;
use std::fs::{self, DirBuilder};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use krill_proto::os::ffi::OsStrExt as _;
use krill_proto::os::fs::DirBuilderExt as _;

use crate::bots::secrets::ensure_no_symlink_path;

/// Maximum normalized Unicode scalar count for any user or generated conversation name.
pub const MAX_CONVERSATION_NAME_CHARS: usize = 200;
/// Maximum Unicode scalar count for an auto-generated or fallback chat title.
pub const MAX_GENERATED_TITLE_CHARS: usize = 48;
/// Maximum Unicode scalar count of the first prompt sent to the naming CLI.
pub const MAX_FIRST_PROMPT_CHARS: usize = 4_000;
/// Maximum number of concurrent background title generation subprocesses.
pub const MAX_CONCURRENT_TITLE_GENS: usize = 2;

#[cfg(not(test))]
pub const TITLE_GEN_TIMEOUT: Duration = Duration::from_secs(25);
#[cfg(test)]
pub const TITLE_GEN_TIMEOUT: Duration = Duration::from_secs(5);

const MAX_STDOUT_BYTES: usize = 32 * 1024;
const POLL_SLEEP: Duration = Duration::from_millis(25);
const SLOT_WAIT_SLEEP: Duration = Duration::from_millis(50);

static ACTIVE_TITLE_GENS: AtomicUsize = AtomicUsize::new(0);

/// RAII drop guard bounding concurrent title generation subprocesses to [`MAX_CONCURRENT_TITLE_GENS`].
#[derive(Debug)]
pub struct TitleGenSlotGuard(());

impl Drop for TitleGenSlotGuard {
    fn drop(&mut self) {
        ACTIVE_TITLE_GENS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Returns the number of currently free background title generation slots.
#[must_use]
pub fn available_title_gen_slots() -> usize {
    MAX_CONCURRENT_TITLE_GENS.saturating_sub(ACTIVE_TITLE_GENS.load(Ordering::Acquire))
}

/// Attempts to acquire a concurrency slot without blocking.
#[must_use]
pub fn try_acquire_title_gen_slot() -> Option<TitleGenSlotGuard> {
    let mut cur = ACTIVE_TITLE_GENS.load(Ordering::Acquire);
    loop {
        if cur >= MAX_CONCURRENT_TITLE_GENS {
            return None;
        }
        match ACTIVE_TITLE_GENS.compare_exchange_weak(
            cur,
            cur + 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return Some(TitleGenSlotGuard(())),
            Err(actual) => cur = actual,
        }
    }
}

/// Attempts to acquire a concurrency slot, waiting up to `max_wait` for an active job to finish.
#[must_use]
pub fn acquire_title_gen_slot_with_wait(max_wait: Duration) -> Option<TitleGenSlotGuard> {
    let deadline = Instant::now() + max_wait;
    loop {
        if let Some(guard) = try_acquire_title_gen_slot() {
            return Some(guard);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(SLOT_WAIT_SLEEP);
    }
}

fn is_joiner(c: char) -> bool {
    matches!(c, '\u{200C}' | '\u{200D}')
}

fn is_invisible_format_char(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}' // soft hyphen
            | '\u{034F}' // combining grapheme joiner
            | '\u{061C}' // Arabic letter mark
            | '\u{180E}' // Mongolian vowel separator
            | '\u{200B}' // zero-width space
            | '\u{200E}'..='\u{200F}' // LRM, RLM
            | '\u{202A}'..='\u{202E}' // bidi embeddings/overrides
            | '\u{2060}'..='\u{2064}' // word joiner & invisible operators
            | '\u{2066}'..='\u{206F}' // bidi isolates & deprecated format chars
            | '\u{FEFF}' // BOM / ZWNBSP
            | '\u{FFF9}'..='\u{FFFB}' // interlinear annotation anchors
    )
}

/// Normalizes a conversation name by stripping control/bidi/invisible format chars (while
/// preserving ZWJ/ZWNJ inside grapheme clusters), collapsing whitespace to single `' '`,
/// trimming outer whitespace and dangling joiners, and capping to [`MAX_CONVERSATION_NAME_CHARS`].
#[must_use]
pub fn normalize_conversation_name(raw: &str) -> Option<String> {
    let mut collapsed = String::with_capacity(raw.len().min(MAX_CONVERSATION_NAME_CHARS * 4));
    let mut last_was_space = true;
    for c in raw.chars() {
        if matches!(c, '\r' | '\n' | '\t' | '\u{2028}' | '\u{2029}') || c.is_whitespace() {
            if !last_was_space {
                collapsed.push(' ');
                last_was_space = true;
            }
        } else if is_joiner(c) {
            collapsed.push(c);
        } else if c.is_control() || is_invisible_format_char(c) {
            // Strip control and invisible bidi/format characters.
        } else {
            collapsed.push(c);
            last_was_space = false;
        }
    }
    let trimmed = collapsed.trim_matches(|c: char| c.is_whitespace() || is_joiner(c));
    if trimmed.is_empty() {
        return None;
    }
    let capped: String = trimmed.chars().take(MAX_CONVERSATION_NAME_CHARS).collect();
    let final_str = capped.trim_end_matches(|c: char| c.is_whitespace() || is_joiner(c));
    if final_str.is_empty() {
        None
    } else {
        Some(final_str.to_owned())
    }
}

/// Truncates `text` to at most `max_chars` Unicode scalar values, preferring an ASCII space
/// word boundary at char index `>= max_chars / 2` (matching Orca's `r >= Math.floor(o / 2)`).
#[must_use]
pub fn truncate_title_to_limit(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if text.chars().count() <= max_chars {
        return text
            .trim_end_matches(|c: char| c.is_whitespace() || is_joiner(c))
            .to_owned();
    }
    let prefix: Vec<char> = text.chars().take(max_chars).collect();
    let min_boundary = max_chars / 2;
    let cut = prefix
        .iter()
        .rposition(|&c| c == ' ')
        .filter(|&idx| idx >= min_boundary)
        .unwrap_or(prefix.len());
    let truncated: String = prefix.into_iter().take(cut).collect();
    truncated
        .trim_end_matches(|c: char| c.is_whitespace() || is_joiner(c))
        .to_owned()
}

/// Computes an immediate deterministic fallback title from a user's first prompt.
#[must_use]
pub fn fallback_title_from_prompt(prompt: &str) -> Option<String> {
    let normalized = normalize_conversation_name(prompt)?;
    let truncated = truncate_title_to_limit(&normalized, MAX_GENERATED_TITLE_CHARS);
    if truncated == normalized {
        Some(truncated)
    } else {
        normalize_conversation_name(&format!("{truncated}\u{2026}"))
    }
}

/// Builds the naming-only prompt sent to the local CLI to synthesize a concise chat title.
#[must_use]
pub fn build_title_generation_prompt(first_prompt: &str) -> String {
    let truncated_prompt: String = first_prompt
        .trim()
        .chars()
        .take(MAX_FIRST_PROMPT_CHARS)
        .collect();
    format!(
        "Write a short, specific title of at most {MAX_GENERATED_TITLE_CHARS} characters in the same language as the first request.\n\
Output only the title, with no heading, quotes, or explanation.\n\n\
First request:\n\
{truncated_prompt}\n\n\
This is a naming-only task. Do not edit files, run commands, use tools, or perform the first request."
    )
}

fn strip_closed_ascii_tag_blocks(input: &str, open_lower: &str, close_lower: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0_usize;
    while cursor < input.len() {
        let Some(rest_lower) = lower.get(cursor..) else {
            break;
        };
        let Some(rel_open) = rest_lower.find(open_lower) else {
            if let Some(tail) = input.get(cursor..) {
                out.push_str(tail);
            }
            break;
        };
        let abs_open = cursor + rel_open;
        let after_open = abs_open + open_lower.len();
        let Some(after_open_lower) = lower.get(after_open..) else {
            if let Some(tail) = input.get(cursor..) {
                out.push_str(tail);
            }
            break;
        };
        let Some(rel_close) = after_open_lower.find(close_lower) else {
            // Unclosed block: leave it intact so the caller's unclosed-think guard can reject it.
            if let Some(tail) = input.get(cursor..) {
                out.push_str(tail);
            }
            break;
        };
        if let Some(before) = input.get(cursor..abs_open) {
            out.push_str(before);
        }
        cursor = after_open + rel_close + close_lower.len();
    }
    out
}

fn strip_closed_exact_blocks(input: &str, open: &str, close: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0_usize;
    while cursor < input.len() {
        let Some(rest) = input.get(cursor..) else {
            break;
        };
        let Some(rel_open) = rest.find(open) else {
            out.push_str(rest);
            break;
        };
        let abs_open = cursor + rel_open;
        let after_open = abs_open + open.len();
        let Some(after_open_str) = input.get(after_open..) else {
            out.push_str(rest);
            break;
        };
        let Some(rel_close) = after_open_str.find(close) else {
            out.push_str(rest);
            break;
        };
        if let Some(before) = input.get(cursor..abs_open) {
            out.push_str(before);
        }
        cursor = after_open + rel_close + close.len();
    }
    out
}

/// Sanitizes raw model output into a single clean conversation title of at most
/// [`MAX_GENERATED_TITLE_CHARS`] characters, rejecting unclosed reasoning blocks.
#[must_use]
pub fn sanitize_generated_title(raw: &str) -> Option<String> {
    const WRAPPERS: [(&str, &str); 7] = [
        ("**", "**"),
        ("__", "__"),
        ("\"", "\""),
        ("'", "'"),
        ("`", "`"),
        ("\u{201C}", "\u{201D}"),
        ("\u{2018}", "\u{2019}"),
    ];
    let without_xml_think = strip_closed_ascii_tag_blocks(raw, "<think>", "</think>");
    let without_think = strip_closed_exact_blocks(
        &without_xml_think,
        "\u{25C1}think\u{25B7}",
        "\u{25C1}/think\u{25B7}",
    );
    let trimmed = without_think.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Exact Orca guard: reject unclosed reasoning output.
    if trimmed
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("<think>"))
        || trimmed.starts_with("\u{25C1}think\u{25B7}")
    {
        return None;
    }

    let first_line = trimmed
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;

    // Strip leading markdown heading prefix (`^#{1,6}\s*`).
    let mut candidate = {
        let hashes = first_line
            .bytes()
            .take(6)
            .take_while(|&b| b == b'#')
            .count();
        if hashes > 0 {
            first_line.get(hashes..).map_or(first_line, str::trim_start)
        } else {
            first_line
        }
    };

    // Peel balanced wrappers and leading `Title:` prefix until fixed point.
    loop {
        let next = candidate.trim();
        let mut updated = next;
        if updated
            .get(..6)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("title:"))
            && let Some(rest) = updated.get(6..)
        {
            updated = rest.trim_start();
        }
        for (open, close) in WRAPPERS {
            if updated.len() >= open.len() + close.len()
                && updated.starts_with(open)
                && updated.ends_with(close)
                && let Some(inner) = updated.get(open.len()..updated.len() - close.len())
            {
                updated = inner.trim();
            }
        }
        if updated == candidate {
            break;
        }
        candidate = updated;
    }

    let normalized = normalize_conversation_name(candidate)?;
    let truncated = truncate_title_to_limit(&normalized, MAX_GENERATED_TITLE_CHARS);
    normalize_conversation_name(&truncated)
}

fn unwrap_user_request_tag(text: &str) -> &str {
    const OPENER: &str = "<USER_REQUEST>";
    const CLOSER: &str = "</USER_REQUEST>";
    let Some(start) = text.find(OPENER) else {
        return text;
    };
    let after = start.saturating_add(OPENER.len());
    let Some(tail) = text.get(after..) else {
        return text;
    };
    let inner = match tail.find(CLOSER) {
        Some(end) => tail.get(..end).unwrap_or(tail),
        None => tail,
    };
    inner.trim()
}

/// Strips Krill's bot launch preamble, `<USER_REQUEST>` wrapper, and leading attached image paths
/// from a user prompt so conversation titles reflect the owner's actual request.
#[must_use]
pub fn strip_launch_preamble_from_prompt(raw: &str) -> Option<String> {
    let trimmed = krill_proto::bots::strip_recent_chats_block(raw.trim()).trim();
    if trimmed.is_empty() {
        return None;
    }
    let after_preamble = match krill_proto::bots::strip_launch_preamble(trimmed) {
        Some("") => return None,
        Some(rest) => unwrap_user_request_tag(rest),
        None => {
            let unwrapped = unwrap_user_request_tag(trimmed);
            match krill_proto::bots::strip_launch_preamble(unwrapped) {
                Some("") => return None,
                Some(rest) => rest,
                None => unwrapped,
            }
        }
    };
    let after_recent = krill_proto::bots::strip_recent_chats_block(after_preamble.trim());
    let cleaned = after_recent.trim();
    if cleaned.is_empty() {
        return None;
    }
    let cleaned = krill_proto::bots::parse_soul_onboarding_purpose(cleaned).unwrap_or(cleaned);
    let (_, without_images) = crate::agent_history::chat::strip_leading_image_paths(cleaned);
    let final_prompt = without_images.trim();
    (!final_prompt.is_empty()).then(|| final_prompt.to_owned())
}

pub(crate) fn isolated_temp_dir(subdir_name: &str) -> io::Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!("{subdir_name}-{}", crate::os::euid()));
    ensure_no_symlink_path(&dir)?;
    DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    let meta = fs::symlink_metadata(&dir)?;
    if meta.file_type().is_symlink() || !meta.is_dir() || !crate::os::private_to_me(&meta, 0o077) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "temp directory is not a safe private directory",
        ));
    }
    Ok(dir)
}

fn isolated_title_gen_dir() -> io::Result<PathBuf> {
    isolated_temp_dir("krill-bot-title-gen")
}

pub(crate) fn resolve_cli_binary(program: &str) -> Option<PathBuf> {
    if program.contains(std::path::is_separator) {
        return krill_proto::agent::which(program, OsStr::new(""));
    }
    if let Some(env_path) = std::env::var_os("PATH")
        && let Some(found) = krill_proto::agent::which(program, &env_path)
    {
        return Some(found);
    }
    let login_path = OsStr::from_bytes(crate::shell::login_path());
    if let Some(found) = krill_proto::agent::which(program, login_path) {
        return Some(found);
    }
    if let Some(home) = krill_proto::os::home_dir() {
        #[cfg(unix)]
        {
            let fallback = crate::shell::fallback_agent_path(Some(home.as_os_str().as_bytes()));
            if let Some(found) = krill_proto::agent::which(program, OsStr::from_bytes(&fallback)) {
                return Some(found);
            }
        }
        #[cfg(not(unix))]
        {
            if let Some(found) =
                krill_proto::agent::which(program, home.join(".local/bin").as_os_str())
            {
                return Some(found);
            }
        }
    }
    #[cfg(unix)]
    {
        for dir in [Path::new("/opt/homebrew/bin"), Path::new("/usr/local/bin")] {
            if let Some(found) = krill_proto::agent::which(program, dir.as_os_str()) {
                return Some(found);
            }
        }
    }
    #[cfg(windows)]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            let npm_dir = PathBuf::from(appdata).join("npm");
            if let Some(found) = krill_proto::agent::which(program, npm_dir.as_os_str()) {
                return Some(found);
            }
        }
    }
    None
}

fn candidate_clis(preferred_agent_id: &str) -> Vec<&'static str> {
    const SUPPORTED: [&str; 4] = ["agy", "claude", "codex", "gemini"];
    let canonical = krill_proto::agent::canonical_id(preferred_agent_id.trim());
    let mut list = Vec::with_capacity(SUPPORTED.len());
    if let Some(&preferred) = SUPPORTED.iter().find(|&&cli| cli == canonical) {
        list.push(preferred);
    }
    for cli in SUPPORTED {
        if !list.contains(&cli) {
            list.push(cli);
        }
    }
    list
}

fn is_batch_script(program: &Path) -> bool {
    program
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

fn collapse_newlines_to_single_spaces(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_newline = false;
    for ch in text.chars() {
        if matches!(ch, '\r' | '\n') {
            if !prev_newline {
                out.push(' ');
                prev_newline = true;
            }
        } else {
            out.push(ch);
            prev_newline = false;
        }
    }
    out
}

/// Builds CLI arguments and whether `prompt` should be piped via stdin (`true`) or passed via
/// argv (`false`). `agy` requires `-p=<prompt>` (Go flag parsing rejects bare `-p` with stdin),
/// and Windows `.cmd`/`.bat` shims reject `\r`/`\n` in argv (CVE-2024-24576).
pub(crate) fn build_cli_invocation(cli: &str, program: &Path, prompt: &str) -> (Vec<String>, bool) {
    match cli {
        "agy" => {
            let prompt_arg = if is_batch_script(program) {
                collapse_newlines_to_single_spaces(prompt)
            } else {
                prompt.to_owned()
            };
            (
                vec![
                    "--output-format".to_owned(),
                    "text".to_owned(),
                    "--disable-slash-commands".to_owned(),
                    "--print-timeout".to_owned(),
                    "20s".to_owned(),
                    "--effort".to_owned(),
                    "low".to_owned(),
                    format!("-p={prompt_arg}"),
                ],
                false,
            )
        }
        "claude" => (
            vec![
                "-p".to_owned(),
                "--output-format".to_owned(),
                "text".to_owned(),
                "--no-session-persistence".to_owned(),
                "--tools".to_owned(),
                String::new(),
            ],
            true,
        ),
        "codex" => (
            vec![
                "exec".to_owned(),
                "--skip-git-repo-check".to_owned(),
                "--sandbox".to_owned(),
                "read-only".to_owned(),
                "-".to_owned(),
            ],
            true,
        ),
        "gemini" => (vec!["-p".to_owned(), String::new()], true),
        _ => (Vec::new(), true),
    }
}

pub(crate) fn effective_title_path() -> Option<std::ffi::OsString> {
    let login = OsStr::from_bytes(crate::shell::login_path());
    match (std::env::var_os("PATH"), !login.is_empty()) {
        (Some(existing), true) => {
            let mut dirs: Vec<PathBuf> = std::env::split_paths(&existing).collect();
            for entry in std::env::split_paths(login) {
                if !entry.as_os_str().is_empty() && !dirs.iter().any(|d| d == &entry) {
                    dirs.push(entry);
                }
            }
            std::env::join_paths(dirs)
                .ok()
                .or_else(|| Some(login.to_os_string()))
        }
        (None, true) => Some(login.to_os_string()),
        (Some(existing), false) => Some(existing),
        (None, false) => None,
    }
}

/// Executes a hardened single-shot CLI command inside `cwd` with `background_command`,
/// bounded stdout capture, empty/isolated environment flags, and process-group kill on timeout.
pub(crate) fn run_oneshot_cli(
    program: &Path,
    args: &[String],
    stdin_prompt: Option<&str>,
    cwd: &Path,
    timeout: Duration,
    max_stdout_bytes: usize,
) -> io::Result<String> {
    let mut cmd = krill_proto::os::background_command(program);
    cmd.args(args)
        .current_dir(cwd)
        .env("CI", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("CLAUDECODE")
        .stdin(if stdin_prompt.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(path) = effective_title_path() {
        cmd.env("PATH", path);
    }

    let mut child = crate::child::spawn(crate::child::own_group(&mut cmd))?;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();

    // Write stdin on a helper thread so large prompts (>4 KB Windows pipe buffer) cannot stall
    // the timeout deadline loop if a hung child stops draining stdin.
    let _writer_handle = match (stdin, stdin_prompt) {
        (Some(mut stdin), Some(prompt)) => {
            let bytes = prompt.as_bytes().to_vec();
            Some(std::thread::spawn(move || {
                stdin.write_all(&bytes).ok();
                stdin.flush().ok();
            }))
        }
        _ => None,
    };

    let reader_handle = stdout.map(|out| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            out.take(max_stdout_bytes as u64).read_to_end(&mut buf).ok();
            buf
        })
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            // Drop `Process` immediately to terminate the entire process group / Windows Job Object
            // so grandchildren holding stdout/stdin open are killed and helper threads exit promptly.
            drop(child);
            drop(reader_handle);
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "one-shot CLI command timed out",
            ));
        }
        std::thread::sleep(POLL_SLEEP);
    };

    // Terminate any lingering descendants holding stdout open so `reader_handle.join()` cannot stall.
    drop(child);

    let output_bytes = reader_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    if !status.success() {
        return Err(io::Error::other(format!(
            "one-shot CLI exited with status {status}"
        )));
    }
    Ok(String::from_utf8_lossy(&output_bytes).into_owned())
}

fn run_title_command(
    program: &Path,
    args: &[String],
    stdin_prompt: Option<&str>,
    cwd: &Path,
    timeout: Duration,
) -> io::Result<String> {
    let raw = run_oneshot_cli(program, args, stdin_prompt, cwd, timeout, MAX_STDOUT_BYTES)?;
    sanitize_generated_title(&raw).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "title generator produced empty or unusable output",
        )
    })
}

/// Generates a concise conversation title via a local agent CLI (or `KRILL_BOT_TITLE_CLI` test hook).
pub fn generate_title_via_cli(preferred_agent_id: &str, first_prompt: &str) -> io::Result<String> {
    generate_title_via_cli_with_override(preferred_agent_id, first_prompt, None)
}

pub(crate) fn generate_title_via_cli_with_override(
    preferred_agent_id: &str,
    first_prompt: &str,
    binary_override: Option<&Path>,
) -> io::Result<String> {
    let prompt = build_title_generation_prompt(first_prompt);
    let cwd = isolated_title_gen_dir()?;

    if let Some(override_path) = binary_override {
        return run_title_command(override_path, &[], Some(&prompt), &cwd, TITLE_GEN_TIMEOUT);
    }

    if let Some(override_bin) = std::env::var_os("KRILL_BOT_TITLE_CLI")
        && !override_bin.is_empty()
    {
        return run_title_command(
            Path::new(&override_bin),
            &[],
            Some(&prompt),
            &cwd,
            TITLE_GEN_TIMEOUT,
        );
    }

    if cfg!(test)
        || krill_log::is_test_process()
        || std::env::var_os("KRILL_TEST_OFFLINE").is_some_and(|v| !v.is_empty() && v != "0")
    {
        return Err(io::Error::new(io::ErrorKind::NotFound, "offline mode"));
    }

    let mut last_err = io::Error::new(
        io::ErrorKind::NotFound,
        "no supported local CLI available for title generation",
    );
    for cli in candidate_clis(preferred_agent_id) {
        let Some(binary) = resolve_cli_binary(cli) else {
            continue;
        };
        let (args, pipe_stdin) = build_cli_invocation(cli, &binary, &prompt);
        let stdin_prompt = pipe_stdin.then_some(prompt.as_str());
        match run_title_command(&binary, &args, stdin_prompt, &cwd, TITLE_GEN_TIMEOUT) {
            Ok(title) => return Ok(title),
            Err(err) => {
                last_err = err;
            }
        }
    }
    Err(last_err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_conversation_name_strips_controls_bidi_and_preserves_zwj() {
        assert_eq!(
            normalize_conversation_name("   \t\n\r\u{200B}\u{202E}  "),
            None
        );
        assert_eq!(
            normalize_conversation_name("  Fix\t\n\u{2028}auth\u{200E}  bug\x00!  "),
            Some("Fix auth bug!".to_owned())
        );
        // Preserves ZWJ inside emoji sequences while trimming dangling outer joiners.
        assert_eq!(
            normalize_conversation_name("\u{200D}👨‍👩‍👧‍👦 family plan\u{200C}"),
            Some("👨‍👩‍👧‍👦 family plan".to_owned())
        );
        // UTF-8 safe 200-char cap on Korean multi-byte text.
        let long_ko = "가".repeat(250);
        let capped = normalize_conversation_name(&long_ko).unwrap();
        assert_eq!(capped.chars().count(), MAX_CONVERSATION_NAME_CHARS);
        assert!(capped.chars().all(|c| c == '가'));
    }

    #[test]
    fn fallback_title_from_prompt_handles_short_english_and_korean() {
        assert_eq!(
            fallback_title_from_prompt("Fix login timeout"),
            Some("Fix login timeout".to_owned())
        );
        // Word-boundary truncation in English.
        let long_en =
            "Please investigate why the production deployment pipeline keeps failing after merging";
        let fb_en = fallback_title_from_prompt(long_en).unwrap();
        assert!(fb_en.ends_with('\u{2026}'));
        assert!(fb_en.chars().count() <= MAX_GENERATED_TITLE_CHARS + 1);
        assert!(
            fb_en.starts_with("Please investigate why the production"),
            "unexpected English fallback: {fb_en}"
        );
        // Korean multi-byte truncation without splitting chars.
        let long_ko = "프로덕션배포파이프라인이머지이후계속실패하는원인을조사하고수정방법을정리해줘요정말길게작성한요청입니다";
        let fb_ko = fallback_title_from_prompt(long_ko).unwrap();
        assert!(fb_ko.ends_with('\u{2026}'));
        assert_eq!(fb_ko.chars().count(), MAX_GENERATED_TITLE_CHARS + 1);
    }

    #[test]
    fn sanitize_generated_title_strips_think_headings_wrappers_and_rejects_unclosed() {
        assert_eq!(
            sanitize_generated_title(
                "<think>internal reasoning\nstill thinking</think>\n## \"Title: **Fix CI build**\"\nExtra line"
            ),
            Some("Fix CI build".to_owned())
        );
        assert_eq!(
            sanitize_generated_title("<THINK>caps</THINK>\n\u{201C}배포 점검\u{201D}"),
            Some("배포 점검".to_owned())
        );
        assert_eq!(
            sanitize_generated_title(
                "\u{25C1}think\u{25B7}hmm\u{25C1}/think\u{25B7}\n`Cache invalidation`"
            ),
            Some("Cache invalidation".to_owned())
        );
        // Unclosed reasoning must be rejected cleanly.
        assert_eq!(sanitize_generated_title("<think>never closed"), None);
        assert_eq!(
            sanitize_generated_title("\u{25C1}think\u{25B7}never closed"),
            None
        );
        // Over-limit output is truncated cleanly to <= 48 chars.
        let long = format!("Title: {}", "word ".repeat(30));
        let sanitized = sanitize_generated_title(&long).unwrap();
        assert!(sanitized.chars().count() <= MAX_GENERATED_TITLE_CHARS);
    }

    #[test]
    fn strip_launch_preamble_from_prompt_extracts_user_request() {
        let cfg = krill_proto::bots::BotConfig::new(
            krill_proto::bots::BotId::new("bot-title-test").unwrap(),
            "Krill",
            "claude",
            1_000,
        )
        .unwrap();
        let preamble_with_hr = krill_proto::bots::build_launch_preamble(
            &cfg,
            Some("# Soul\n\n---\n\nKeep answers brief."),
            Some("- 2026-01-01 note\n\n---\n\nsecond section"),
        );
        let with_sep = format!("{preamble_with_hr}\n\n---\n\nCheck deploy logs");
        assert_eq!(
            strip_launch_preamble_from_prompt(&with_sep),
            Some("Check deploy logs".to_owned()),
            "horizontal rules inside SOUL.md/MEMORY.md must not corrupt preamble stripping"
        );
        assert_eq!(strip_launch_preamble_from_prompt(&preamble_with_hr), None);

        // Genuine user prompts starting with "You are " that mention SOUL.md/MEMORY.md must be kept.
        let genuine_prompt = "You are reviewing SOUL.md and MEMORY.md for typos.";
        assert_eq!(
            strip_launch_preamble_from_prompt(genuine_prompt),
            Some(genuine_prompt.to_owned())
        );

        // Antigravity `<USER_REQUEST>` wrappers (standalone, with metadata, or wrapping a preamble).
        assert_eq!(
            strip_launch_preamble_from_prompt(
                "<USER_REQUEST>\nFix CI flaky test\n</USER_REQUEST>\n<ADDITIONAL_METADATA>{}</ADDITIONAL_METADATA>"
            ),
            Some("Fix CI flaky test".to_owned())
        );
        let wrapped_preamble = format!("<USER_REQUEST>\n{with_sep}\n</USER_REQUEST>");
        assert_eq!(
            strip_launch_preamble_from_prompt(&wrapped_preamble),
            Some("Check deploy logs".to_owned())
        );
        assert_eq!(
            strip_launch_preamble_from_prompt("<USER_REQUEST>   </USER_REQUEST>"),
            None
        );

        // Leading attached image paths are stripped before titling; attachment-only returns None.
        assert_eq!(
            strip_launch_preamble_from_prompt(
                "/Users/macmini/Downloads/IMG_6269.PNG Check this layout bug"
            ),
            Some("Check this layout bug".to_owned())
        );
        assert_eq!(
            strip_launch_preamble_from_prompt(
                "<USER_REQUEST>'/Users/macmini/Downloads/my shot.png' Compare spacing</USER_REQUEST>"
            ),
            Some("Compare spacing".to_owned())
        );
        assert_eq!(
            strip_launch_preamble_from_prompt("/Users/macmini/Downloads/IMG_6269.PNG"),
            None
        );

        assert_eq!(
            strip_launch_preamble_from_prompt("  Investigate flaky test  "),
            Some("Investigate flaky test".to_owned())
        );
        assert_eq!(strip_launch_preamble_from_prompt("   "), None);
    }

    #[cfg(unix)]
    #[test]
    fn generate_title_via_cli_happy_path_and_timeout_kill() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = std::env::temp_dir().join(format!("krill-title-gen-test-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();

        // 1. Happy path + sanitization via `run_title_command` (avoids mutating process env across parallel tests).
        let ok_script = dir.join("fake-title-ok.sh");
        fs::write(
            &ok_script,
            "#!/bin/sh\ncat >/dev/null\nprintf '<think>plan</think>\\n## \"Title: **배포 파이프라인 수정**\"\\nignored second line\\n'\n",
        )
        .unwrap();
        let mut perms = fs::metadata(&ok_script).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&ok_script, perms).unwrap();

        let title = generate_title_via_cli_with_override(
            "claude",
            "배포 파이프라인 고쳐줘",
            Some(&ok_script),
        )
        .unwrap();
        assert_eq!(title, "배포 파이프라인 수정");

        // 2. Timeout kills runaway child process cleanly.
        let slow_script = dir.join("fake-title-slow.sh");
        fs::write(&slow_script, "#!/bin/sh\nexec sleep 30\n").unwrap();
        let mut perms2 = fs::metadata(&slow_script).unwrap().permissions();
        perms2.set_mode(0o755);
        fs::set_permissions(&slow_script, perms2).unwrap();

        let prompt = build_title_generation_prompt("배포 파이프라인 고쳐줘");
        let started = Instant::now();
        let err = run_title_command(
            &slow_script,
            &[],
            Some(&prompt),
            &dir,
            Duration::from_millis(200),
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "timeout must kill child quickly, elapsed={:?}",
            started.elapsed()
        );

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn build_cli_invocation_uses_attached_prompt_flag_for_agy_and_stdin_for_others() {
        let (agy_args, agy_stdin) =
            build_cli_invocation("agy", Path::new("/usr/local/bin/agy"), "hello\nworld");
        assert!(
            !agy_stdin,
            "agy must receive prompt via -p=<prompt>, not stdin"
        );
        assert_eq!(agy_args.last().map(String::as_str), Some("-p=hello\nworld"));
        assert!(agy_args.iter().all(|a| a != "-p"));

        // Windows `.cmd`/`.bat` shims reject `\r`/`\n` in argv; verify newlines collapse to single spaces.
        let multiline_prompt = build_title_generation_prompt("line 1\r\nline 2\n\nline 3");
        for shim in [
            Path::new(r"C:\Users\dev\AppData\Roaming\npm\agy.cmd"),
            Path::new(r"C:\tools\AGY.BAT"),
        ] {
            let (shim_args, shim_stdin) = build_cli_invocation("agy", shim, &multiline_prompt);
            assert!(!shim_stdin);
            assert!(
                shim_args.iter().all(|a| !a.contains(['\r', '\n'])),
                "batch shim args must never contain CR/LF: {shim_args:?}"
            );
            let p_arg = shim_args.last().unwrap();
            assert!(p_arg.starts_with("-p="));
            assert!(p_arg.contains("line 1 line 2 line 3"), "{p_arg}");
        }

        for cli in ["claude", "codex", "gemini"] {
            let (args, pipe_stdin) =
                build_cli_invocation(cli, Path::new("/usr/local/bin/cli"), "hello world");
            assert!(pipe_stdin, "{cli} must pipe prompt via stdin");
            assert!(!args.is_empty());
        }
    }

    #[cfg(unix)]
    #[test]
    fn run_title_command_timeout_kills_grandchild_holding_stdout() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir =
            std::env::temp_dir().join(format!("krill-title-gen-grandchild-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();

        let pid_file = dir.join("grandchild.pid");
        let script = dir.join("spawn-grandchild.sh");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nsleep 30 &\necho $! > \"{}\"\nwait\n",
                pid_file.display()
            ),
        )
        .unwrap();
        let mut perms = fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script, perms).unwrap();

        let err =
            run_title_command(&script, &[], None, &dir, Duration::from_millis(800)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);

        let raw_pid = fs::read_to_string(&pid_file)
            .expect("grandchild pid should be recorded before timeout");
        let gpid_raw: i32 = raw_pid.trim().parse().expect("valid grandchild pid");
        let gpid = rustix::process::Pid::from_raw(gpid_raw).expect("non-zero pid");

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut dead = false;
        while Instant::now() < deadline {
            match rustix::process::test_kill_process(gpid) {
                Err(rustix::io::Errno::SRCH) => {
                    dead = true;
                    break;
                }
                _ => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        assert!(
            dead,
            "grandchild pid {gpid_raw} must be terminated when run_title_command times out"
        );

        fs::remove_dir_all(&dir).ok();
    }
}
