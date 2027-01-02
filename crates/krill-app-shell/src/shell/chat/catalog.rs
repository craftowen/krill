//! OWE-1350 (REQ-2): 데스크톱 컴포저 `@` 워크스페이스 파일 및 `/` 슬래시 명령/스킬 자동완성 카탈로그.

use std::collections::{BTreeSet, HashSet, VecDeque};
use std::fs;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub(super) const MAX_AUTOCOMPLETE_ITEMS: usize = 80;
const MAX_WALK_VISITS: usize = 6_000;
const MAX_SKILL_VISITS: usize = 4_096;
const MAX_SKILL_DEPTH: usize = 4;
const MAX_ANCESTOR_DEPTH: usize = 8;
const MAX_MD_HEAD_BYTES: usize = 8_192;
const WORKSPACE_CACHE_TTL: Duration = Duration::from_secs(10);
const WORKSPACE_CACHE_CAP: usize = 8;
const REMOTE_SLASH_CACHE_TTL: Duration = Duration::from_secs(20);
const REMOTE_SLASH_CACHE_CAP: usize = 16;

#[derive(Clone)]
struct CachedWorkspaceFiles {
    cwd: PathBuf,
    cached_at: Instant,
    files: Vec<String>,
}

fn workspace_file_cache() -> &'static Mutex<Vec<CachedWorkspaceFiles>> {
    static CACHE: OnceLock<Mutex<Vec<CachedWorkspaceFiles>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

pub(super) fn has_fresh_workspace_files_cache(cwd: &Path) -> bool {
    let Ok(guard) = workspace_file_cache().lock() else {
        return false;
    };
    let now = Instant::now();
    guard
        .iter()
        .any(|entry| entry.cwd == cwd && now.duration_since(entry.cached_at) < WORKSPACE_CACHE_TTL)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AutocompleteKind {
    File,
    Slash,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AutocompleteTrigger {
    pub kind: AutocompleteKind,
    pub query: String,
    pub replace_range: Range<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AutocompleteSource {
    Builtin,
    Command,
    Skill,
    File,
    Bot { paused: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AutocompleteCandidate {
    pub label: String,
    pub detail: String,
    pub insert_text: String,
    pub source: AutocompleteSource,
}

#[derive(Default)]
pub(crate) struct AutocompleteState {
    pub trigger: Option<AutocompleteTrigger>,
    pub dismissed: Option<(AutocompleteKind, usize, String)>,
    pub items: Vec<AutocompleteCandidate>,
    pub selected: usize,
    pub loading: bool,
    pub generation: u64,
    pub task: Option<gpui::Task<()>>,
    pub scroll: gpui::ScrollHandle,
}

impl AutocompleteState {
    pub(super) fn is_open(&self) -> bool {
        self.trigger.is_some() && !self.loading && !self.items.is_empty()
    }

    pub(super) fn should_render_popover(&self) -> bool {
        self.trigger.is_some()
    }

    pub(super) fn close(&mut self) {
        self.trigger = None;
        self.items.clear();
        self.selected = 0;
        self.loading = false;
        self.task = None;
    }

    pub(super) fn dismiss_current(&mut self) {
        if let Some(trigger) = &self.trigger {
            self.dismissed = Some((
                trigger.kind,
                trigger.replace_range.start,
                trigger.query.clone(),
            ));
        }
        self.close();
    }

    pub(super) fn step_selection(&mut self, delta: isize) {
        let len = self.items.len();
        if len == 0 {
            self.selected = 0;
            return;
        }
        let cur = self.selected.min(len - 1);
        self.selected = if delta >= 0 {
            (cur + 1) % len
        } else if cur == 0 {
            len - 1
        } else {
            cur - 1
        };
        self.scroll.scroll_to_item(self.selected);
    }
}

/// UTF-8 바이트 오프셋을 안전하게 문자 경계로 내림 보정한다.
pub(super) fn clamp_char_boundary(text: &str, byte_offset: usize) -> usize {
    let mut idx = byte_offset.min(text.len());
    while idx > 0 && !text.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

/// UTF-8 바이트 오프셋을 GPUI `EntityInputHandler`가 요구하는 UTF-16 코드 유닛 오프셋으로 변환한다.
pub(super) fn utf8_to_utf16_offset(text: &str, byte_offset: usize) -> usize {
    let clamped = clamp_char_boundary(text, byte_offset);
    text.get(..clamped).map_or(0, |s| s.encode_utf16().count())
}

/// 첨부 칩에 표시할 사람이 읽기 쉬운 바이트 용량 문자열을 반환한다.
pub(super) fn format_byte_len(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    if bytes >= GB {
        let tenths = (bytes * 10 + GB / 2) / GB;
        format!("{}.{} GB", tenths / 10, tenths % 10)
    } else if bytes >= MB {
        let tenths = (bytes * 10 + MB / 2) / MB;
        format!("{}.{} MB", tenths / 10, tenths % 10)
    } else if bytes >= KB {
        let tenths = (bytes * 10 + KB / 2) / KB;
        format!("{}.{} KB", tenths / 10, tenths % 10)
    } else {
        format!("{bytes} B")
    }
}

/// 커서 위치 기준으로 줄 시작 `/<검색어>` 또는 공백/줄시작 뒤 `@<검색어>` 트리거를 감지한다.
pub(super) fn detect_autocomplete_trigger(
    text: &str,
    cursor_offset: usize,
) -> Option<AutocompleteTrigger> {
    let cursor = clamp_char_boundary(text, cursor_offset);
    let before = text.get(..cursor)?;
    let line_start = before.rfind('\n').map_or(0, |idx| idx + 1);
    let line_before = before.get(line_start..)?;

    if let Some(rest) = line_before.strip_prefix('/')
        && !rest.chars().any(|ch| ch.is_whitespace() || ch.is_control())
        && !rest.contains('/')
    {
        let after_cursor = text.get(cursor..).unwrap_or("");
        let tail_len = after_cursor
            .find(|ch: char| ch.is_whitespace() || ch.is_control() || ch == '/')
            .unwrap_or(after_cursor.len());
        return Some(AutocompleteTrigger {
            kind: AutocompleteKind::Slash,
            query: rest.to_owned(),
            replace_range: line_start..(cursor + tail_len),
        });
    }

    let rel_at = line_before.rfind('@')?;
    let at_line_or_ws = rel_at == 0
        || line_before
            .get(..rel_at)
            .and_then(|prefix| prefix.chars().next_back())
            .is_some_and(char::is_whitespace);
    if !at_line_or_ws {
        return None;
    }
    let query = line_before.get(rel_at + 1..)?;
    if query
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control())
        || query.contains("..")
    {
        return None;
    }
    let after_cursor = text.get(cursor..).unwrap_or("");
    let tail_len = after_cursor
        .find(|ch: char| ch.is_whitespace() || ch.is_control())
        .unwrap_or(after_cursor.len());
    Some(AutocompleteTrigger {
        kind: AutocompleteKind::File,
        query: query.to_owned(),
        replace_range: (line_start + rel_at)..(cursor + tail_len),
    })
}

fn strip_control_chars(input: &str) -> String {
    input
        .chars()
        .filter(|ch| !ch.is_control())
        .collect::<String>()
        .trim()
        .to_owned()
}

fn is_excluded_component(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." {
        return true;
    }
    if name.chars().any(char::is_control) {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        ".git" | "target" | "node_modules" | ".ds_store"
    ) || lower.starts_with(".env")
}

/// 상대 경로가 안전하고 제외 규칙(`.git`, `target`, `node_modules`, `.env*`, `..`, 제어문자)을 통과하는지 검사한다.
pub(super) fn is_allowed_workspace_rel_path(rel: &Path) -> bool {
    if rel.as_os_str().is_empty() || rel.is_absolute() {
        return false;
    }
    let mut has_component = false;
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => {
                let Some(text) = seg.to_str() else {
                    return false;
                };
                if is_excluded_component(text) {
                    return false;
                }
                has_component = true;
            }
            Component::ParentDir
            | Component::RootDir
            | Component::CurDir
            | Component::Prefix(_) => {
                return false;
            }
        }
    }
    has_component
}

fn normalize_rel_display(rel: &Path) -> Option<String> {
    if !is_allowed_workspace_rel_path(rel) {
        return None;
    }
    let mut parts = Vec::new();
    for comp in rel.components() {
        let Component::Normal(seg) = comp else {
            return None;
        };
        parts.push(seg.to_str()?);
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn format_file_insert_text(rel_display: &str) -> String {
    if rel_display.chars().any(char::is_whitespace) {
        let escaped = rel_display.replace('"', "\\\"");
        format!("@\"{escaped}\" ")
    } else {
        format!("@{rel_display} ")
    }
}

fn collect_git_workspace_files(cwd: &Path) -> Option<Vec<String>> {
    let output = krill_proto::os::background_command("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .arg("-C")
        .arg(cwd)
        .args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
            "--",
            ".",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let mut files = Vec::new();
    let mut seen = BTreeSet::new();
    for raw in output.stdout.split(|&b| b == 0) {
        if raw.is_empty() {
            continue;
        }
        let Ok(text) = std::str::from_utf8(raw) else {
            continue;
        };
        let rel = Path::new(text);
        let Some(display) = normalize_rel_display(rel) else {
            continue;
        };
        let full = cwd.join(rel);
        let Ok(meta) = fs::symlink_metadata(&full) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        if seen.insert(display.clone()) {
            files.push(display);
        }
    }
    Some(files)
}

fn collect_walk_workspace_files(cwd: &Path) -> Vec<String> {
    let Ok(root_meta) = fs::symlink_metadata(cwd) else {
        return Vec::new();
    };
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return Vec::new();
    }
    let mut files = Vec::new();
    let mut seen = BTreeSet::new();
    let mut queue = VecDeque::new();
    queue.push_back(PathBuf::new());
    let mut visits = 0usize;

    while let Some(rel_dir) = queue.pop_front() {
        if visits >= MAX_WALK_VISITS {
            break;
        }
        let dir_path = if rel_dir.as_os_str().is_empty() {
            cwd.to_path_buf()
        } else {
            cwd.join(&rel_dir)
        };
        let Ok(entries) = fs::read_dir(&dir_path) else {
            continue;
        };
        let mut subdirs = Vec::new();
        for entry in entries.flatten() {
            if visits >= MAX_WALK_VISITS {
                break;
            }
            visits += 1;
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            if is_excluded_component(name) {
                continue;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let child_rel = if rel_dir.as_os_str().is_empty() {
                PathBuf::from(name)
            } else {
                rel_dir.join(name)
            };
            if ft.is_dir() {
                subdirs.push(child_rel);
            } else if ft.is_file()
                && let Some(display) = normalize_rel_display(&child_rel)
                && seen.insert(display.clone())
            {
                files.push(display);
            }
        }
        subdirs.sort();
        for sub in subdirs {
            queue.push_back(sub);
        }
    }
    files
}

fn file_match_rank(path: &str, query_folded: &str) -> Option<u8> {
    if query_folded.is_empty() {
        return Some(0);
    }
    let folded = krill_app_core::jump::normalize_search_str(path);
    let base = folded.rsplit('/').next().unwrap_or(folded.as_str());
    if base == query_folded {
        Some(0)
    } else if base.starts_with(query_folded) {
        Some(1)
    } else if folded.starts_with(query_folded) {
        Some(2)
    } else if base.contains(query_folded) {
        Some(3)
    } else if folded.contains(query_folded) {
        Some(4)
    } else {
        None
    }
}

fn load_or_collect_workspace_files(cwd: &Path) -> Vec<String> {
    let now = Instant::now();
    if let Ok(mut guard) = workspace_file_cache().lock() {
        guard.retain(|entry| now.duration_since(entry.cached_at) < WORKSPACE_CACHE_TTL);
        if let Some(entry) = guard.iter().find(|entry| entry.cwd == cwd) {
            return entry.files.clone();
        }
    }
    let collected =
        collect_git_workspace_files(cwd).unwrap_or_else(|| collect_walk_workspace_files(cwd));
    if let Ok(mut guard) = workspace_file_cache().lock() {
        guard.retain(|entry| {
            entry.cwd != cwd && now.duration_since(entry.cached_at) < WORKSPACE_CACHE_TTL
        });
        guard.push(CachedWorkspaceFiles {
            cwd: cwd.to_path_buf(),
            cached_at: now,
            files: collected.clone(),
        });
        while guard.len() > WORKSPACE_CACHE_CAP {
            guard.remove(0);
        }
    }
    collected
}

/// 로컬 워크스페이스 `cwd` 기준 `@<검색어>` 상대 경로 파일 자동완성 후보를 최대 80개까지 반환한다.
pub(super) fn scan_workspace_files(cwd: &Path, query: &str) -> Vec<AutocompleteCandidate> {
    let query_clean = strip_control_chars(query);
    if query_clean.contains("..") {
        return Vec::new();
    }
    let raw_files = load_or_collect_workspace_files(cwd);
    let query_folded = krill_app_core::jump::normalize_search_str(&query_clean);
    let mut ranked: Vec<(u8, usize, usize, String)> = raw_files
        .into_iter()
        .filter_map(|path| {
            let rank = file_match_rank(&path, &query_folded)?;
            let depth = path.bytes().filter(|&b| b == b'/').count();
            let len = path.len();
            Some((rank, depth, len, path))
        })
        .collect();
    ranked.sort();
    ranked
        .into_iter()
        .take(MAX_AUTOCOMPLETE_ITEMS)
        .map(|(_, _, _, path)| AutocompleteCandidate {
            insert_text: format_file_insert_text(&path),
            label: path,
            detail: String::new(),
            source: AutocompleteSource::File,
        })
        .collect()
}

/// Builds `@botname` mention candidates for an orchestrator bot chat, excluding `self_bot_id`.
/// Matches case-insensitively on `name` or `slug`, ranking exact/prefix hits ahead of substrings
/// and active bots ahead of paused bots within the same rank.
pub(super) fn build_bot_mention_candidates(
    query: &str,
    self_bot_id: Option<&krill_proto::bots::BotId>,
    bots: &[krill_bots_ui::bots::SidebarBot],
) -> Vec<AutocompleteCandidate> {
    let query_clean = strip_control_chars(query);
    if query_clean.contains("..") {
        return Vec::new();
    }
    let q = krill_app_core::jump::normalize_search_str(&query_clean);
    let paused_word = krill_app_core::i18n::catalog::chat::AUTOCOMPLETE_PAUSED_BADGE.get();
    let mut ranked: Vec<(u8, u8, String, AutocompleteCandidate)> = Vec::new();
    for bot in bots {
        if self_bot_id.is_some_and(|me| me == &bot.id) {
            continue;
        }
        let name_norm = krill_app_core::jump::normalize_search_str(&bot.name);
        let slug_norm = krill_app_core::jump::normalize_search_str(&bot.slug);
        let rank = if q.is_empty() || name_norm == q || slug_norm == q {
            0
        } else if name_norm.starts_with(&q) || slug_norm.starts_with(&q) {
            1
        } else if name_norm.contains(&q) || slug_norm.contains(&q) {
            2
        } else {
            continue;
        };
        let detail = if bot.paused {
            format!("@{} · {paused_word}", bot.slug)
        } else {
            format!("@{}", bot.slug)
        };
        let clean_name = strip_control_chars(&bot.name);
        let insert_name = if clean_name.is_empty() {
            bot.slug.clone()
        } else {
            clean_name
        };
        ranked.push((
            rank,
            u8::from(bot.paused),
            name_norm,
            AutocompleteCandidate {
                label: bot.name.clone(),
                detail,
                insert_text: format!("@{insert_name} "),
                source: AutocompleteSource::Bot { paused: bot.paused },
            },
        ));
    }
    ranked.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));
    ranked
        .into_iter()
        .take(MAX_AUTOCOMPLETE_ITEMS)
        .map(|(_, _, _, cand)| cand)
        .collect()
}

fn normalize_agent_family(agent: &str) -> &'static str {
    krill_proto::agent::infer_provider(agent).unwrap_or("claude")
}

/// Returns true when the payload is a bare `/clear` command (ignoring surrounding whitespace and case).
#[cfg(test)]
pub(super) fn is_clear_slash_command(payload: &str) -> bool {
    payload.trim().eq_ignore_ascii_case("/clear")
}

/// Returns true when the payload resets conversation context for `agent` (`/clear` on all agents,
/// plus `/new` on Codex, `OpenCode`, omp, and Pi).
pub(super) fn is_clear_slash_command_for_agent(agent: &str, payload: &str) -> bool {
    let trimmed = payload.trim();
    if trimmed.eq_ignore_ascii_case("/clear") {
        return true;
    }
    if trimmed.eq_ignore_ascii_case("/new") {
        return matches!(
            normalize_agent_family(agent),
            "codex" | "opencode" | "omp" | "pi"
        );
    }
    false
}

/// Whether krilld clears a bot's chat on this message, which ends the turn that runs.
pub(super) fn clears_bot_chat(payload: &str) -> bool {
    let trimmed = payload.trim();
    trimmed.eq_ignore_ascii_case("/clear") || trimmed.eq_ignore_ascii_case("/new")
}

/// Returns the native CLI slash command that resets conversation context for `agent`.
/// Claude Code, Antigravity (`agy`), and Codex use `/clear` (Codex `/new` opens a git worktree modal);
/// `OpenCode`, omp, and Pi use `/new`.
pub(super) fn provider_clear_command(agent: &str) -> &'static str {
    match normalize_agent_family(agent) {
        "opencode" | "omp" | "pi" => "/new",
        _ => "/clear",
    }
}

/// Normalizes bare local slash commands before PTY delivery (trims trailing whitespace added by
/// autocomplete and translates clear commands to the provider's native clear command).
pub(super) fn normalize_local_slash_payload(agent: &str, payload: &str) -> String {
    if is_clear_slash_command_for_agent(agent, payload) {
        return provider_clear_command(agent).to_owned();
    }
    if slash_command_is_local_non_echoed(agent, payload)
        || slash_command_opens_in_terminal(agent, payload, false)
    {
        return payload.trim().to_owned();
    }
    payload.to_owned()
}

/// Returns true when a bare slash command executes locally inside the CLI
/// without echoing a `ChatItemKind::User` turn in the saved transcript.
pub(super) fn slash_command_is_local_non_echoed(_agent: &str, payload: &str) -> bool {
    let trimmed = payload.trim();
    if !trimmed.starts_with('/') || trimmed.contains(char::is_whitespace) {
        return false;
    }
    let cmd = trimmed.trim_start_matches('/').to_ascii_lowercase();
    matches!(
        cmd.as_str(),
        "clear"
            | "new"
            | "compact"
            | "cost"
            | "doctor"
            | "status"
            | "help"
            | "model"
            | "models"
            | "theme"
            | "themes"
            | "permissions"
            | "mcp"
            | "mcps"
            | "memory"
            | "memories"
            | "undo"
            | "redo"
            | "share"
            | "diff"
            | "plugins"
            | "vim"
            | "hooks"
            | "config"
            | "hotkeys"
            | "agents"
            | "rename"
            | "fork"
            | "branch"
            | "tree"
            | "export"
            | "connect"
    )
}

/// Returns true when a bare slash command opens a TUI dialog that Chat cannot render inline,
/// so the pane should switch to Terminal only after prompt delivery settles.
pub(super) fn slash_command_opens_in_terminal(
    agent: &str,
    payload: &str,
    model_picker_supported: bool,
) -> bool {
    let trimmed = payload.trim();
    if !trimmed.starts_with('/') || trimmed.contains(char::is_whitespace) {
        return false;
    }
    let cmd = trimmed.trim_start_matches('/').to_ascii_lowercase();
    if cmd == "model" && !model_picker_supported {
        return true;
    }
    match normalize_agent_family(agent) {
        "codex" => matches!(
            cmd.as_str(),
            "permissions"
                | "keymap"
                | "experimental"
                | "memories"
                | "skills"
                | "review"
                | "rename"
                | "resume"
                | "title"
                | "statusline"
                | "theme"
                | "pets"
                | "plugins"
                | "feedback"
                | "subagents"
        ),
        "opencode" => matches!(
            cmd.as_str(),
            "models"
                | "agents"
                | "sessions"
                | "skills"
                | "mcps"
                | "mcp"
                | "connect"
                | "status"
                | "themes"
                | "theme"
                | "diff"
                | "editor"
                | "debug"
                | "help"
                | "fork"
                | "rename"
                | "timeline"
                | "export"
        ),
        "omp" | "pi" => matches!(
            cmd.as_str(),
            "model"
                | "switch"
                | "resume"
                | "fork"
                | "branch"
                | "tree"
                | "git"
                | "settings"
                | "extensions"
                | "hotkeys"
                | "login"
                | "logout"
                | "session"
        ),
        _ => matches!(
            cmd.as_str(),
            "resume"
                | "permissions"
                | "login"
                | "logout"
                | "mcp"
                | "hooks"
                | "agents"
                | "config"
                | "theme"
                | "vim"
                | "plugins"
                | "ide"
                | "memory"
                | "status"
                | "doctor"
                | "cost"
        ),
    }
}

fn builtin_slash_commands(family: &str) -> Vec<(&'static str, &'static str)> {
    use krill_app_core::i18n::catalog::chat as ctext;
    let mut base = vec![
        ("model", ctext::SLASH_MODEL_DESC.get()),
        ("btw", ctext::SLASH_BTW_DESC.get()),
        ("side", ctext::SLASH_SIDE_DESC.get()),
        ("compact", ctext::SLASH_COMPACT_DESC.get()),
        ("clear", ctext::SLASH_CLEAR_DESC.get()),
        ("review", ctext::SLASH_REVIEW_DESC.get()),
    ];
    match family {
        "codex" => {
            base.extend([
                ("init", ctext::SLASH_INIT_AGENTS_DESC.get()),
                ("status", ctext::SLASH_STATUS_DESC.get()),
                ("permissions", ctext::SLASH_PERMISSIONS_DESC.get()),
                ("diff", ctext::SLASH_DIFF_DESC.get()),
            ]);
        }
        "agy" => {
            base.extend([
                ("plan", ctext::SLASH_PLAN_DESC.get()),
                ("boost", ctext::SLASH_BOOST_DESC.get()),
                ("goal", ctext::SLASH_GOAL_DESC.get()),
            ]);
        }
        "opencode" | "opencode2" => {
            base.extend([
                ("init", ctext::SLASH_INIT_AGENTS_DESC.get()),
                ("undo", ctext::SLASH_UNDO_DESC.get()),
                ("redo", ctext::SLASH_REDO_DESC.get()),
                ("share", ctext::SLASH_SHARE_DESC.get()),
            ]);
        }
        "pi" | "omp" => {
            base.extend([
                ("thinking", ctext::SLASH_THINKING_DESC.get()),
                ("new", ctext::SLASH_NEW_DESC.get()),
                ("tree", ctext::SLASH_TREE_DESC.get()),
                ("fork", ctext::SLASH_FORK_DESC.get()),
                ("session", ctext::SLASH_SESSION_DESC.get()),
                ("settings", ctext::SLASH_SETTINGS_DESC.get()),
                ("reload", ctext::SLASH_RELOAD_DESC.get()),
            ]);
        }
        "cursor" => {}
        _ => {
            base.extend([
                ("init", ctext::SLASH_INIT_CLAUDE_DESC.get()),
                ("cost", ctext::SLASH_COST_DESC.get()),
                ("doctor", ctext::SLASH_DOCTOR_DESC.get()),
            ]);
        }
    }
    base
}

struct MarkdownMeta {
    description: String,
    /// Frontmatter `name`, which non-Claude CLIs (agy, Codex, ...) use as the slash name.
    name: Option<String>,
    user_invocable: bool,
}

fn read_markdown_meta(path: &Path) -> MarkdownMeta {
    use std::io::Read as _;
    let default_meta = || MarkdownMeta {
        description: String::new(),
        name: None,
        user_invocable: true,
    };
    let Ok(meta) = fs::metadata(path) else {
        return default_meta();
    };
    if !meta.is_file() {
        return default_meta();
    }
    let Ok(file) = fs::File::open(path) else {
        return default_meta();
    };
    let mut buf = Vec::new();
    if file
        .take(MAX_MD_HEAD_BYTES as u64)
        .read_to_end(&mut buf)
        .is_err()
    {
        return default_meta();
    }
    let raw_text = String::from_utf8_lossy(&buf);
    let text = raw_text.strip_prefix('\u{feff}').unwrap_or(&raw_text);
    let mut lines = text.lines().peekable();
    let mut had_frontmatter = false;
    let mut description = String::new();
    let mut name = None;
    let mut user_invocable = true;

    if let Some(first) = lines.peek()
        && first.trim() == "---"
    {
        lines.next();
        had_frontmatter = true;
        while let Some(line) = lines.next() {
            let trimmed = line.trim();
            if trimmed == "---" {
                break;
            }
            if line.starts_with(char::is_whitespace) {
                continue;
            }
            let Some((key, rest)) = line.split_once(':') else {
                continue;
            };
            let key = key.trim();
            let raw_val = rest.trim();
            let flag = raw_val.trim_matches(['\'', '"']);
            if key == "user-invocable" {
                if flag.eq_ignore_ascii_case("false") {
                    user_invocable = false;
                }
            } else if key == "disable-slash-command" {
                // agy hides these from its `/` menu (e.g. swarm_monitor worker skills).
                if flag.eq_ignore_ascii_case("true") {
                    user_invocable = false;
                }
            } else if key == "name" && name.is_none() {
                name = valid_slash_slug(flag);
            } else if key == "description" && description.is_empty() {
                let value = if matches!(raw_val, ">" | "|" | ">-" | "|-") {
                    let mut block = String::new();
                    while lines
                        .peek()
                        .is_some_and(|next| next.starts_with(char::is_whitespace))
                    {
                        if let Some(next) = lines.next() {
                            let part = next.trim();
                            if !part.is_empty() {
                                if !block.is_empty() {
                                    block.push(' ');
                                }
                                block.push_str(part);
                            }
                        }
                    }
                    block
                } else {
                    raw_val.trim_matches(['\'', '"']).to_owned()
                };
                let cleaned = strip_control_chars(&value);
                if !cleaned.is_empty() {
                    description = cleaned.chars().take(100).collect();
                }
            }
        }
    }

    if description.is_empty() {
        let body_lines: Box<dyn Iterator<Item = &str>> = if had_frontmatter {
            Box::new(lines)
        } else {
            Box::new(text.lines())
        };
        for line in body_lines {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed == "---" || trimmed.starts_with('#') {
                continue;
            }
            let cleaned = strip_control_chars(trimmed);
            if !cleaned.is_empty() {
                description = cleaned.chars().take(100).collect();
                break;
            }
        }
    }

    MarkdownMeta {
        description,
        name,
        user_invocable,
    }
}

#[cfg(test)]
fn read_markdown_description(path: &Path) -> String {
    read_markdown_meta(path).description
}

fn valid_slash_slug(slug: &str) -> Option<String> {
    let cleaned = strip_control_chars(slug);
    if cleaned.is_empty()
        || cleaned.starts_with('.')
        || cleaned.chars().any(|ch| ch.is_whitespace() || ch == '/')
    {
        return None;
    }
    Some(cleaned)
}

struct SkillScanBudget {
    visited: HashSet<PathBuf>,
    remaining: usize,
    /// Claude Code names skills by folder; the other CLIs by frontmatter `name`.
    frontmatter_names: bool,
}

impl SkillScanBudget {
    fn new(family: &str) -> Self {
        Self {
            visited: HashSet::new(),
            remaining: MAX_SKILL_VISITS,
            frontmatter_names: family != "claude",
        }
    }

    fn enter(&mut self, path: &Path) -> bool {
        if self.remaining == 0 {
            return false;
        }
        self.remaining -= 1;
        let Ok(canonical) = fs::canonicalize(path) else {
            return false;
        };
        self.visited.insert(canonical)
    }
}

fn walk_command_md_dir(
    root: &Path,
    dir: &Path,
    depth: usize,
    budget: &mut SkillScanBudget,
    found: &mut Vec<(String, String, AutocompleteSource)>,
) {
    if !budget.enter(dir) {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if budget.remaining == 0 {
            break;
        }
        if path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|name| name.starts_with('.') || name == "node_modules")
        {
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) == Some("md") && path.is_file() {
            let rel_slug = path.strip_prefix(root).ok().map(|p| {
                p.with_extension("")
                    .iter()
                    .map(|s| s.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join(":")
            });
            let Some(slug) = rel_slug.as_deref().and_then(valid_slash_slug) else {
                continue;
            };
            let meta = read_markdown_meta(&path);
            found.push((slug, meta.description, AutocompleteSource::Command));
        } else if depth < MAX_SKILL_DEPTH && path.is_dir() {
            walk_command_md_dir(root, &path, depth + 1, budget, found);
        }
    }
}

fn collect_command_md_dir(
    dir: &Path,
    budget: &mut SkillScanBudget,
    out: &mut Vec<(String, String, AutocompleteSource)>,
) {
    let mut found = Vec::new();
    walk_command_md_dir(dir, dir, 0, budget, &mut found);
    found.sort_by(|a, b| a.0.cmp(&b.0));
    out.extend(found);
}

fn walk_skill_dir(
    dir: &Path,
    depth: usize,
    budget: &mut SkillScanBudget,
    found: &mut Vec<(String, String, AutocompleteSource)>,
) {
    if !budget.enter(dir) {
        return;
    }
    let skill_md = dir.join("SKILL.md");
    if depth > 0 && skill_md.is_file() {
        let mut meta = read_markdown_meta(&skill_md);
        let named = meta.name.take().filter(|_| budget.frontmatter_names);
        let Some(slug) = named.or_else(|| {
            dir.file_name()
                .and_then(|s| s.to_str())
                .and_then(valid_slash_slug)
        }) else {
            return;
        };
        if meta.user_invocable {
            found.push((slug, meta.description, AutocompleteSource::Skill));
        }
        return;
    }
    if depth >= MAX_SKILL_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if budget.remaining == 0 {
            break;
        }
        if path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|name| {
                (name.starts_with('.') && name != ".system") || name == "node_modules"
            })
        {
            continue;
        }
        if path.is_dir() {
            walk_skill_dir(&path, depth + 1, budget, found);
        }
    }
}

fn collect_skill_dir(
    dir: &Path,
    budget: &mut SkillScanBudget,
    out: &mut Vec<(String, String, AutocompleteSource)>,
) {
    let mut found = Vec::new();
    walk_skill_dir(dir, 0, budget, &mut found);
    found.sort_by(|a, b| a.0.cmp(&b.0));
    out.extend(found);
}

fn provider_config_env_key(family: &str) -> Option<&'static str> {
    match family {
        "claude" => Some("CLAUDE_CONFIG_DIR"),
        "codex" => Some("CODEX_HOME"),
        "agy" => Some("ANTIGRAVITY_CLI_HOME"),
        "opencode" => Some("OPENCODE_CONFIG_DIR"),
        "pi" | "omp" => Some("PI_CODING_AGENT_DIR"),
        _ => None,
    }
}

fn workspace_ancestors(cwd: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for (depth, anc) in cwd.ancestors().enumerate() {
        if depth >= MAX_ANCESTOR_DEPTH {
            break;
        }
        if home.is_some_and(|h| anc == h) {
            break;
        }
        out.push(anc.to_path_buf());
        if anc.join(".git").exists() {
            break;
        }
    }
    out
}

/// 에이전트 프로필(`claude`, `codex`, `agy`, `cursor`, `opencode`, `pi`, `omp`)별 슬래시 명령/스킬 카탈로그를 최대 80개까지 반환한다.
/// `local == false`(원격 세션 등)일 때는 로컬 파일시스템에 접근하지 않고 기본 명령만 반환한다.
pub(super) fn scan_slash_catalog(
    home: Option<&Path>,
    cwd: Option<&Path>,
    agent: &str,
    local: bool,
    query: &str,
) -> Vec<AutocompleteCandidate> {
    scan_slash_catalog_with_context(home, cwd, agent, None, None, local, query)
}

/// 사용자 정의 프로필(`agents.toml`) 및 프로바이더 설정 디렉터리(`config_dir`)를 포함해
/// 로컬/원격 폴백 슬래시 명령·스킬 카탈로그를 스캔한다.
pub(super) fn scan_slash_catalog_with_context(
    home: Option<&Path>,
    cwd: Option<&Path>,
    agent: &str,
    agents: Option<&krill_proto::agent::Agents>,
    config_dir: Option<&Path>,
    local: bool,
    query: &str,
) -> Vec<AutocompleteCandidate> {
    let profile = agents
        .and_then(|a| a.resolve_by_id_or_name(agent))
        .map(|(_, p)| p);
    let family = krill_proto::agent::resolve_provider(agent, profile).unwrap_or("claude");
    let effective_config = provider_config_env_key(family)
        .and_then(|env_key| profile.and_then(|p| p.env.get(env_key)))
        .filter(|v| !v.is_empty())
        .and_then(|raw| {
            let path = PathBuf::from(raw);
            if path.is_absolute() {
                Some(path)
            } else {
                cwd.map(|dir| dir.join(path))
            }
        })
        .or_else(|| config_dir.map(Path::to_path_buf));
    let mut raw: Vec<(String, String, AutocompleteSource)> = builtin_slash_commands(family)
        .into_iter()
        .map(|(slug, desc)| {
            (
                slug.to_owned(),
                desc.to_owned(),
                AutocompleteSource::Builtin,
            )
        })
        .collect();

    if local {
        let mut budget = SkillScanBudget::new(family);
        if let Some(cwd) = cwd {
            for anc in workspace_ancestors(cwd, home) {
                match family {
                    "codex" => {
                        collect_skill_dir(&anc.join(".codex/skills"), &mut budget, &mut raw);
                        collect_skill_dir(&anc.join(".agents/skills"), &mut budget, &mut raw);
                    }
                    "agy" => {
                        collect_command_md_dir(
                            &anc.join(".agent/workflows"),
                            &mut budget,
                            &mut raw,
                        );
                        collect_command_md_dir(
                            &anc.join(".agents/workflows"),
                            &mut budget,
                            &mut raw,
                        );
                        collect_command_md_dir(&anc.join(".agent/commands"), &mut budget, &mut raw);
                        collect_skill_dir(&anc.join(".agent/skills"), &mut budget, &mut raw);
                        collect_skill_dir(&anc.join(".agents/skills"), &mut budget, &mut raw);
                        collect_skill_dir(&anc.join(".gemini/skills"), &mut budget, &mut raw);
                        collect_skill_dir(
                            &anc.join(".gemini/antigravity-cli/skills"),
                            &mut budget,
                            &mut raw,
                        );
                    }
                    "cursor" => {
                        collect_command_md_dir(
                            &anc.join(".cursor/commands"),
                            &mut budget,
                            &mut raw,
                        );
                        collect_skill_dir(&anc.join(".cursor/skills"), &mut budget, &mut raw);
                        collect_skill_dir(&anc.join(".agents/skills"), &mut budget, &mut raw);
                    }
                    "opencode" => {
                        collect_command_md_dir(
                            &anc.join(".opencode/commands"),
                            &mut budget,
                            &mut raw,
                        );
                        collect_command_md_dir(
                            &anc.join(".opencode/command"),
                            &mut budget,
                            &mut raw,
                        );
                        collect_skill_dir(&anc.join(".opencode/skills"), &mut budget, &mut raw);
                        collect_skill_dir(&anc.join(".agents/skills"), &mut budget, &mut raw);
                    }
                    "pi" | "omp" => {
                        collect_command_md_dir(&anc.join(".pi/prompts"), &mut budget, &mut raw);
                        collect_skill_dir(&anc.join(".pi/skills"), &mut budget, &mut raw);
                        collect_skill_dir(&anc.join(".agents/skills"), &mut budget, &mut raw);
                    }
                    _ => {
                        collect_command_md_dir(
                            &anc.join(".claude/commands"),
                            &mut budget,
                            &mut raw,
                        );
                        collect_skill_dir(&anc.join(".claude/skills"), &mut budget, &mut raw);
                        collect_skill_dir(&anc.join(".agents/skills"), &mut budget, &mut raw);
                    }
                }
            }
        }
        if let Some(cfg) = effective_config.as_deref() {
            match family {
                "codex" => {
                    collect_command_md_dir(&cfg.join("prompts"), &mut budget, &mut raw);
                    collect_skill_dir(&cfg.join("skills"), &mut budget, &mut raw);
                }
                "agy" => {
                    collect_skill_dir(
                        &cfg.join(".gemini/antigravity-cli/skills"),
                        &mut budget,
                        &mut raw,
                    );
                    collect_skill_dir(
                        &cfg.join(".gemini/antigravity-cli/builtin/skills"),
                        &mut budget,
                        &mut raw,
                    );
                    collect_skill_dir(&cfg.join(".gemini/config/skills"), &mut budget, &mut raw);
                    collect_skill_dir(
                        &cfg.join(".gemini/antigravity/skills"),
                        &mut budget,
                        &mut raw,
                    );
                    collect_skill_dir(&cfg.join(".gemini/skills"), &mut budget, &mut raw);
                    collect_skill_dir(&cfg.join("skills"), &mut budget, &mut raw);
                }
                "opencode" => {
                    collect_command_md_dir(&cfg.join("commands"), &mut budget, &mut raw);
                    collect_command_md_dir(&cfg.join("command"), &mut budget, &mut raw);
                    collect_skill_dir(&cfg.join("skills"), &mut budget, &mut raw);
                }
                "pi" | "omp" => {
                    collect_command_md_dir(&cfg.join("agent/prompts"), &mut budget, &mut raw);
                    collect_skill_dir(&cfg.join("agent/skills"), &mut budget, &mut raw);
                    collect_command_md_dir(&cfg.join("prompts"), &mut budget, &mut raw);
                    collect_skill_dir(&cfg.join("skills"), &mut budget, &mut raw);
                }
                _ => {
                    collect_command_md_dir(&cfg.join("commands"), &mut budget, &mut raw);
                    collect_skill_dir(&cfg.join("skills"), &mut budget, &mut raw);
                }
            }
        }
        if let Some(home) = home {
            match family {
                "codex" => {
                    collect_command_md_dir(&home.join(".codex/prompts"), &mut budget, &mut raw);
                    collect_skill_dir(&home.join(".codex/skills"), &mut budget, &mut raw);
                    collect_skill_dir(&home.join(".agents/skills"), &mut budget, &mut raw);
                }
                "agy" => {
                    collect_command_md_dir(
                        &home.join(".gemini/antigravity/global_workflows"),
                        &mut budget,
                        &mut raw,
                    );
                    collect_command_md_dir(&home.join(".agent/commands"), &mut budget, &mut raw);
                    collect_skill_dir(
                        &home.join(".gemini/antigravity-cli/skills"),
                        &mut budget,
                        &mut raw,
                    );
                    collect_skill_dir(
                        &home.join(".gemini/antigravity-cli/builtin/skills"),
                        &mut budget,
                        &mut raw,
                    );
                    collect_skill_dir(&home.join(".gemini/config/skills"), &mut budget, &mut raw);
                    collect_skill_dir(
                        &home.join(".gemini/antigravity/skills"),
                        &mut budget,
                        &mut raw,
                    );
                    collect_skill_dir(&home.join(".gemini/skills"), &mut budget, &mut raw);
                    collect_skill_dir(&home.join(".agent/skills"), &mut budget, &mut raw);
                    collect_skill_dir(&home.join(".agents/skills"), &mut budget, &mut raw);
                }
                "cursor" => {
                    collect_command_md_dir(&home.join(".cursor/commands"), &mut budget, &mut raw);
                    collect_skill_dir(&home.join(".cursor/skills"), &mut budget, &mut raw);
                    collect_skill_dir(&home.join(".agents/skills"), &mut budget, &mut raw);
                }
                "opencode" => {
                    collect_command_md_dir(
                        &home.join(".config/opencode/commands"),
                        &mut budget,
                        &mut raw,
                    );
                    collect_command_md_dir(
                        &home.join(".config/opencode/command"),
                        &mut budget,
                        &mut raw,
                    );
                    collect_skill_dir(&home.join(".config/opencode/skills"), &mut budget, &mut raw);
                    collect_command_md_dir(&home.join(".opencode/commands"), &mut budget, &mut raw);
                    collect_skill_dir(&home.join(".opencode/skills"), &mut budget, &mut raw);
                    collect_skill_dir(&home.join(".agents/skills"), &mut budget, &mut raw);
                }
                "pi" | "omp" => {
                    collect_command_md_dir(&home.join(".pi/agent/prompts"), &mut budget, &mut raw);
                    collect_skill_dir(&home.join(".pi/agent/skills"), &mut budget, &mut raw);
                    collect_command_md_dir(&home.join(".pi/prompts"), &mut budget, &mut raw);
                    collect_skill_dir(&home.join(".pi/skills"), &mut budget, &mut raw);
                    collect_skill_dir(&home.join(".agents/skills"), &mut budget, &mut raw);
                }
                _ => {
                    collect_command_md_dir(&home.join(".claude/commands"), &mut budget, &mut raw);
                    collect_skill_dir(&home.join(".claude/skills"), &mut budget, &mut raw);
                    collect_skill_dir(&home.join(".agents/skills"), &mut budget, &mut raw);
                }
            }
        }
    }

    let query_lower = krill_app_core::jump::normalize_search_str(&strip_control_chars(query));
    let mut seen = BTreeSet::new();
    let mut ranked: Vec<(u8, usize, String, String, AutocompleteSource)> = Vec::new();
    for (idx, (slug, desc, source)) in raw.into_iter().enumerate() {
        let cmd = format_slash_command(family, &slug, source);
        let cmd_norm = krill_app_core::jump::normalize_search_str(&cmd);
        if !seen.insert(cmd_norm.clone()) {
            continue;
        }
        let key_lower = krill_app_core::jump::normalize_search_str(&slug);
        let cmd_trim_lower =
            krill_app_core::jump::normalize_search_str(cmd.trim_start_matches(['/', '$']));
        let desc_clean = strip_control_chars(&desc);
        let desc_norm = krill_app_core::jump::normalize_search_str(&desc_clean);
        let rank = if query_lower.is_empty() {
            match source {
                AutocompleteSource::Builtin => 0,
                AutocompleteSource::Command => 1,
                AutocompleteSource::Skill => 2,
                AutocompleteSource::File | AutocompleteSource::Bot { .. } => 3,
            }
        } else if key_lower == query_lower
            || cmd_trim_lower == query_lower
            || cmd_norm == query_lower
        {
            0
        } else if key_lower.starts_with(&query_lower) || cmd_trim_lower.starts_with(&query_lower) {
            1
        } else if key_lower.contains(&query_lower) || cmd_trim_lower.contains(&query_lower) {
            2
        } else if desc_norm.contains(&query_lower) {
            3
        } else {
            continue;
        };
        ranked.push((rank, idx, cmd, desc_clean, source));
    }

    ranked.sort_by_key(|a| (a.0, a.1));
    ranked
        .into_iter()
        .take(MAX_AUTOCOMPLETE_ITEMS)
        .map(|(_, _, cmd, detail, source)| AutocompleteCandidate {
            insert_text: format!("{cmd} "),
            label: cmd,
            detail,
            source,
        })
        .collect()
}

fn format_slash_command(family: &str, slug: &str, source: AutocompleteSource) -> String {
    match source {
        AutocompleteSource::Builtin | AutocompleteSource::File | AutocompleteSource::Bot { .. } => {
            format!("/{slug}")
        }
        AutocompleteSource::Command => match family {
            "codex" => format!("/prompts:{slug}"),
            _ => format!("/{slug}"),
        },
        AutocompleteSource::Skill => match family {
            "codex" => format!("${slug}"),
            "pi" | "omp" => format!("/skill:{slug}"),
            _ => format!("/{slug}"),
        },
    }
}

pub(super) fn user_home_dir() -> Option<PathBuf> {
    krill_proto::os::home_dir()
}

pub(super) fn load_local_agents_config() -> Option<krill_proto::agent::Agents> {
    if cfg!(test) || krill_proto::daemon::state_dir_isolated() {
        return None;
    }
    let path = krill_proto::daemon::state_dir()?.join(krill_proto::agent::FILE_NAME);
    let body = fs::read_to_string(path).ok();
    krill_proto::agent::Agents::load(body.as_deref()).ok()
}

pub(super) fn inherited_provider_config_dir(
    agent: &str,
    agents: Option<&krill_proto::agent::Agents>,
) -> Option<PathBuf> {
    if cfg!(test) || krill_proto::daemon::state_dir_isolated() {
        return None;
    }
    let profile = agents
        .and_then(|a| a.resolve_by_id_or_name(agent))
        .map(|(_, p)| p);
    let family = krill_proto::agent::resolve_provider(agent, profile).unwrap_or("claude");
    let key = provider_config_env_key(family)?;
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn localized_remote_builtin_desc(slug: &str, raw_desc: &str) -> String {
    use krill_app_core::i18n::catalog::chat as ctext;
    let key = match slug.trim_start_matches('/').to_ascii_lowercase().as_str() {
        "model" => Some(ctext::SLASH_MODEL_DESC),
        "compact" => Some(ctext::SLASH_COMPACT_DESC),
        "clear" => Some(ctext::SLASH_CLEAR_DESC),
        "new" => Some(ctext::SLASH_NEW_DESC),
        "review" => Some(ctext::SLASH_REVIEW_DESC),
        "init" => Some(if raw_desc.contains("CLAUDE.md") {
            ctext::SLASH_INIT_CLAUDE_DESC
        } else {
            ctext::SLASH_INIT_AGENTS_DESC
        }),
        "status" => Some(ctext::SLASH_STATUS_DESC),
        "permissions" => Some(ctext::SLASH_PERMISSIONS_DESC),
        "diff" => Some(ctext::SLASH_DIFF_DESC),
        "plan" => Some(ctext::SLASH_PLAN_DESC),
        "boost" => Some(ctext::SLASH_BOOST_DESC),
        "goal" => Some(ctext::SLASH_GOAL_DESC),
        "undo" => Some(ctext::SLASH_UNDO_DESC),
        "redo" => Some(ctext::SLASH_REDO_DESC),
        "share" => Some(ctext::SLASH_SHARE_DESC),
        "cost" => Some(ctext::SLASH_COST_DESC),
        "doctor" => Some(ctext::SLASH_DOCTOR_DESC),
        "thinking" => Some(ctext::SLASH_THINKING_DESC),
        "tree" => Some(ctext::SLASH_TREE_DESC),
        "fork" => Some(ctext::SLASH_FORK_DESC),
        "session" => Some(ctext::SLASH_SESSION_DESC),
        "settings" => Some(ctext::SLASH_SETTINGS_DESC),
        "reload" => Some(ctext::SLASH_RELOAD_DESC),
        "btw" => Some(ctext::SLASH_BTW_DESC),
        "side" => Some(ctext::SLASH_SIDE_DESC),
        _ => None,
    };
    key.map_or_else(|| raw_desc.to_owned(), |m| m.get().to_owned())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RemoteSlashCacheKey {
    pub host: krill_app_core::hosts::HostId,
    pub session: krill_proto::SessionId,
    pub agent: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RemoteSlashEntry {
    pub label: String,
    pub detail: String,
    pub raw_desc: String,
    pub source: AutocompleteSource,
}

#[derive(Clone)]
struct CachedRemoteSlashCatalog {
    key: RemoteSlashCacheKey,
    cached_at: Instant,
    remote_agent: Option<String>,
    entries: Vec<RemoteSlashEntry>,
}

fn remote_slash_cache() -> &'static Mutex<Vec<CachedRemoteSlashCatalog>> {
    static CACHE: OnceLock<Mutex<Vec<CachedRemoteSlashCatalog>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

fn get_cached_remote_slash_catalog(
    key: &RemoteSlashCacheKey,
) -> Option<(Option<String>, Vec<RemoteSlashEntry>)> {
    let now = Instant::now();
    let mut guard = remote_slash_cache().lock().ok()?;
    guard.retain(|entry| now.duration_since(entry.cached_at) < REMOTE_SLASH_CACHE_TTL);
    guard
        .iter()
        .find(|entry| &entry.key == key)
        .map(|entry| (entry.remote_agent.clone(), entry.entries.clone()))
}

fn store_remote_slash_catalog(
    key: RemoteSlashCacheKey,
    remote_agent: Option<String>,
    entries: Vec<RemoteSlashEntry>,
) {
    // Never cache an empty catalog so transient failures or booting sessions always retry.
    if entries.is_empty() {
        return;
    }
    let now = Instant::now();
    if let Ok(mut guard) = remote_slash_cache().lock() {
        guard.retain(|entry| {
            entry.key != key && now.duration_since(entry.cached_at) < REMOTE_SLASH_CACHE_TTL
        });
        guard.push(CachedRemoteSlashCatalog {
            key,
            cached_at: now,
            remote_agent,
            entries,
        });
        while guard.len() > REMOTE_SLASH_CACHE_CAP {
            guard.remove(0);
        }
    }
}

pub(super) fn invalidate_remote_slash_cache(
    host: &krill_app_core::hosts::HostId,
    session: krill_proto::SessionId,
) {
    if let Ok(mut guard) = remote_slash_cache().lock() {
        guard.retain(|entry| !(&entry.key.host == host && entry.key.session == session));
    }
}

#[cfg(test)]
pub(super) fn clear_remote_slash_cache() {
    if let Ok(mut guard) = remote_slash_cache().lock() {
        guard.clear();
    }
}

/// Parses a daemon `command_catalog` JSON workflow response into raw unfiltered entries.
/// Returns `None` when `ok != true`, `supported == false`, or `items` is missing.
pub(super) fn parse_remote_slash_catalog(
    raw: &str,
) -> Option<(Option<String>, Vec<RemoteSlashEntry>)> {
    let root: serde_json::Value = serde_json::from_str(raw).ok()?;
    if root.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
        return None;
    }
    if root
        .pointer("/data/supported")
        .and_then(serde_json::Value::as_bool)
        == Some(false)
    {
        return None;
    }
    let items = root.pointer("/data/items")?.as_array()?;
    let remote_agent = root
        .pointer("/data/agent")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let mut entries = Vec::with_capacity(items.len());
    for entry in items {
        let raw_name = entry
            .get("text")
            .or_else(|| entry.get("name"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let clean = strip_control_chars(raw_name).trim().to_owned();
        if clean.is_empty() {
            continue;
        }
        let label = if clean.starts_with('/') || clean.starts_with('$') {
            clean
        } else {
            format!("/{clean}")
        };
        let is_builtin = entry.get("scope").and_then(serde_json::Value::as_str) == Some("Built-in");
        let raw_desc = strip_control_chars(
            entry
                .get("description")
                .and_then(serde_json::Value::as_str)
                .unwrap_or(""),
        );
        let detail = if is_builtin {
            localized_remote_builtin_desc(&label, &raw_desc)
        } else {
            raw_desc.clone()
        };
        let source = match entry
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str()
        {
            "skill" => AutocompleteSource::Skill,
            "command" if is_builtin => AutocompleteSource::Builtin,
            _ => AutocompleteSource::Command,
        };
        entries.push(RemoteSlashEntry {
            label,
            detail,
            raw_desc,
            source,
        });
    }
    Some((remote_agent, entries))
}

fn filter_and_rank_slash_entries(
    entries: &[RemoteSlashEntry],
    extra_builtins: &[(&'static str, &'static str)],
    query: &str,
) -> Vec<AutocompleteCandidate> {
    let query_norm = krill_app_core::jump::normalize_search_str(&strip_control_chars(query));
    let mut seen = BTreeSet::new();
    let mut ranked: Vec<(u8, usize, AutocompleteCandidate)> = Vec::new();
    let mut seq = 0usize;

    let mut consider =
        |label: String, detail: String, raw_desc: String, source: AutocompleteSource| {
            let idx = seq;
            seq += 1;
            let slug_norm =
                krill_app_core::jump::normalize_search_str(label.trim_start_matches(['/', '$']));
            if slug_norm.is_empty() || !seen.insert(slug_norm.clone()) {
                return;
            }
            let label_norm = krill_app_core::jump::normalize_search_str(&label);
            let detail_norm = krill_app_core::jump::normalize_search_str(&detail);
            let raw_norm = krill_app_core::jump::normalize_search_str(&raw_desc);
            let rank = if query_norm.is_empty() {
                match source {
                    AutocompleteSource::Builtin => 0,
                    AutocompleteSource::Command => 1,
                    AutocompleteSource::Skill => 2,
                    AutocompleteSource::File | AutocompleteSource::Bot { .. } => 3,
                }
            } else if slug_norm == query_norm || label_norm == query_norm {
                0
            } else if slug_norm.starts_with(&query_norm) {
                1
            } else if slug_norm.contains(&query_norm) {
                2
            } else if detail_norm.contains(&query_norm) || raw_norm.contains(&query_norm) {
                3
            } else {
                return;
            };
            ranked.push((
                rank,
                idx,
                AutocompleteCandidate {
                    insert_text: format!("{label} "),
                    label,
                    detail,
                    source,
                },
            ));
        };

    for entry in entries {
        consider(
            entry.label.clone(),
            entry.detail.clone(),
            entry.raw_desc.clone(),
            entry.source,
        );
    }
    for &(slug, desc) in extra_builtins {
        consider(
            format!("/{slug}"),
            desc.to_owned(),
            desc.to_owned(),
            AutocompleteSource::Builtin,
        );
    }

    ranked.sort_by_key(|(rank, idx, _)| (*rank, *idx));
    ranked
        .into_iter()
        .take(MAX_AUTOCOMPLETE_ITEMS)
        .map(|(_, _, c)| c)
        .collect()
}

/// Fetches (with short-TTL cache that never caches failures/unsupported/empty catalogs) a remote
/// daemon's `command_catalog`, merges provider built-in commands so older/minimal remote daemons
/// never hide `/clear`, `/compact`, `/model`, etc., and filters by `query`.
pub(super) fn resolve_remote_slash_catalog(
    cache_key: &RemoteSlashCacheKey,
    fallback_agent: &str,
    query: &str,
    fetch: impl FnOnce() -> Option<String>,
) -> Vec<AutocompleteCandidate> {
    let cached = get_cached_remote_slash_catalog(cache_key);
    let parsed = if let Some(hit) = cached {
        Some(hit)
    } else {
        let fetched = fetch().and_then(|raw| parse_remote_slash_catalog(&raw));
        if let Some((ref remote_agent, ref entries)) = fetched {
            store_remote_slash_catalog(cache_key.clone(), remote_agent.clone(), entries.clone());
        }
        fetched
    };
    if let Some((remote_agent, entries)) = parsed {
        let family = remote_agent
            .as_deref()
            .and_then(krill_proto::agent::infer_provider)
            .or_else(|| krill_proto::agent::infer_provider(fallback_agent))
            .unwrap_or("claude");
        let builtins = builtin_slash_commands(family);
        filter_and_rank_slash_entries(&entries, &builtins, query)
    } else {
        scan_slash_catalog(None, None, fallback_agent, false, query)
    }
}

/// Parses a daemon `command_catalog` JSON workflow response into filtered `AutocompleteCandidate` items.
#[cfg(test)]
pub(super) fn parse_remote_slash_items(
    raw: &str,
    query: &str,
) -> Option<Vec<AutocompleteCandidate>> {
    let (_, entries) = parse_remote_slash_catalog(raw)?;
    Some(filter_and_rank_slash_entries(&entries, &[], query))
}

/// Parses a daemon `mention_files` JSON workflow response into safe relative `AutocompleteCandidate` items.
pub(super) fn parse_remote_mention_items(
    raw: &str,
    query: &str,
) -> Option<Vec<AutocompleteCandidate>> {
    let root: serde_json::Value = serde_json::from_str(raw).ok()?;
    if root.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
        return None;
    }
    let items = root.pointer("/data/items")?.as_array()?;
    let query_folded = krill_app_core::jump::normalize_search_str(&strip_control_chars(query));
    let mut candidates = Vec::new();
    for entry in items {
        let raw_path = entry
            .get("path")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let clean = strip_control_chars(raw_path).trim().to_owned();
        if clean.is_empty()
            || clean.contains('\\')
            || !is_allowed_workspace_rel_path(Path::new(&clean))
        {
            continue;
        }
        if !query_folded.is_empty()
            && !krill_app_core::jump::normalize_search_str(&clean).contains(&query_folded)
        {
            continue;
        }
        let insert_text = format_file_insert_text(&clean);
        candidates.push(AutocompleteCandidate {
            label: clean,
            detail: String::new(),
            insert_text,
            source: AutocompleteSource::File,
        });
        if candidates.len() >= MAX_AUTOCOMPLETE_ITEMS {
            break;
        }
    }
    Some(candidates)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_test_dir(prefix: &str) -> PathBuf {
        let unique = format!(
            "krill-chat-catalog-{prefix}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        );
        let dir = std::env::temp_dir().join(unique);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn trigger_detection_handles_slash_at_line_start_and_file_mentions_with_utf8() {
        assert_eq!(
            detect_autocomplete_trigger("/comp", 5),
            Some(AutocompleteTrigger {
                kind: AutocompleteKind::Slash,
                query: "comp".into(),
                replace_range: 0..5,
            })
        );
        // Slash on a second line after newline triggers at that line's start.
        let multiline = "첫 줄 안내\n/rev";
        assert_eq!(
            detect_autocomplete_trigger(multiline, multiline.len()),
            Some(AutocompleteTrigger {
                kind: AutocompleteKind::Slash,
                query: "rev".into(),
                replace_range: "첫 줄 안내\n".len()..multiline.len(),
            })
        );
        // Mid-line slash or path does not trigger slash autocomplete.
        assert_eq!(
            detect_autocomplete_trigger("확인해 /usr/bin", "확인해 /usr".len()),
            None
        );
        // Slash followed by space closes slash trigger, allowing subsequent @file trigger.
        let cmd_and_file = "/review @src/ma";
        assert_eq!(
            detect_autocomplete_trigger(cmd_and_file, cmd_and_file.len()),
            Some(AutocompleteTrigger {
                kind: AutocompleteKind::File,
                query: "src/ma".into(),
                replace_range: 8..cmd_and_file.len(),
            })
        );
        // Email address must never trigger @file autocomplete.
        let email = "contact user@example.com";
        assert_eq!(detect_autocomplete_trigger(email, email.len()), None);
        // Mid-character UTF-8 offset is safely clamped without panicking.
        let korean = "한글 @파일";
        let mid_byte = 1;
        assert_eq!(detect_autocomplete_trigger(korean, mid_byte), None);
        assert_eq!(
            detect_autocomplete_trigger(korean, korean.len()),
            Some(AutocompleteTrigger {
                kind: AutocompleteKind::File,
                query: "파일".into(),
                replace_range: "한글 ".len()..korean.len(),
            })
        );
        // Parent traversal in @query is rejected immediately.
        assert_eq!(detect_autocomplete_trigger("@../secret", 10), None);
    }

    #[test]
    fn workspace_file_scanner_excludes_dotenv_git_target_node_modules_and_caps_at_80() {
        let root = temp_test_dir("files");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::create_dir_all(root.join("target/debug")).unwrap();
        fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        fs::write(root.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
        fs::write(root.join(".env"), "SECRET=1\n").unwrap();
        fs::write(root.join(".env.local"), "SECRET=2\n").unwrap();
        fs::write(root.join(".envrc"), "export SECRET=3\n").unwrap();
        fs::write(root.join(".git/config"), "[core]\n").unwrap();
        fs::write(root.join("target/debug/app"), "bin").unwrap();
        fs::write(root.join("node_modules/pkg/index.js"), "module.exports={}").unwrap();

        #[cfg(unix)]
        {
            let outside = temp_test_dir("outside");
            let secret = outside.join("escaped.txt");
            fs::write(&secret, "secret").unwrap();
            std::os::unix::fs::symlink(&secret, root.join("src/escaped_link.txt")).unwrap();
            fs::remove_dir_all(outside).ok();
        }

        for idx in 0..95 {
            fs::write(root.join(format!("src/mod_{idx:03}.rs")), "// ok\n").unwrap();
        }

        let all = scan_workspace_files(&root, "");
        assert_eq!(all.len(), MAX_AUTOCOMPLETE_ITEMS);
        assert!(all.iter().all(|c| !c.label.contains(".env")));
        assert!(all.iter().all(|c| !c.label.contains(".git")));
        assert!(all.iter().all(|c| !c.label.contains("target/")));
        assert!(all.iter().all(|c| !c.label.contains("node_modules")));
        assert!(all.iter().all(|c| !c.label.contains("escaped_link")));

        let env_probe = scan_workspace_files(&root, "env");
        assert!(
            env_probe.is_empty(),
            ".env* files must never appear: {env_probe:?}"
        );

        let lib_probe = scan_workspace_files(&root, "lib.rs");
        assert_eq!(lib_probe.len(), 1);
        assert_eq!(lib_probe[0].label, "src/lib.rs");
        assert_eq!(lib_probe[0].insert_text, "@src/lib.rs ");

        assert!(!is_allowed_workspace_rel_path(Path::new("../Cargo.toml")));
        assert!(!is_allowed_workspace_rel_path(Path::new(
            "src/../../etc/passwd"
        )));
        assert!(!is_allowed_workspace_rel_path(Path::new("/etc/passwd")));
        assert!(!is_allowed_workspace_rel_path(Path::new(".env.production")));

        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn slash_catalog_loads_agent_skills_strips_control_chars_and_guards_remote() {
        let root = temp_test_dir("slash");
        let home = root.join("home");
        let repo = root.join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(repo.join(".claude/commands")).unwrap();
        fs::create_dir_all(repo.join(".claude/skills/krig")).unwrap();
        fs::create_dir_all(home.join(".codex/skills/deploy-check")).unwrap();
        fs::create_dir_all(home.join(".gemini/antigravity-cli/skills/agy-boost")).unwrap();
        fs::create_dir_all(repo.join(".opencode/commands")).unwrap();

        fs::write(
            repo.join(".claude/commands/ship-it.md"),
            "---\ndescription: \"Ship release\x07\x1b safely\"\n---\nBody\n",
        )
        .unwrap();
        fs::write(
            repo.join(".claude/skills/krig/SKILL.md"),
            "---\nname: krig\ndescription: Engineering verification harness\n---\n",
        )
        .unwrap();
        fs::write(
            home.join(".codex/skills/deploy-check/SKILL.md"),
            "# Heading\nVerify deployment invariants\n",
        )
        .unwrap();
        fs::write(
            home.join(".gemini/antigravity-cli/skills/agy-boost/SKILL.md"),
            "---\ndescription: Deep cross-check\n---\n",
        )
        .unwrap();
        fs::write(
            repo.join(".opencode/commands/lint-fix.md"),
            "Fix lint warnings\n",
        )
        .unwrap();

        let claude_items = scan_slash_catalog(Some(&home), Some(&repo), "claude", true, "");
        assert!(claude_items.iter().any(|c| c.label == "/model"));
        assert!(claude_items.iter().any(|c| c.label == "/compact"));
        assert!(claude_items.iter().any(|c| c.label == "/clear"));
        assert!(claude_items.iter().any(|c| c.label == "/review"));
        let ship = claude_items.iter().find(|c| c.label == "/ship-it").unwrap();
        assert_eq!(ship.detail, "Ship release safely");
        assert!(!ship.detail.chars().any(char::is_control));
        assert!(claude_items.iter().any(|c| c.label == "/krig"));

        let codex_items = scan_slash_catalog(Some(&home), Some(&repo), "codex", true, "deploy");
        assert_eq!(codex_items.len(), 1);
        assert_eq!(codex_items[0].label, "$deploy-check");
        assert_eq!(codex_items[0].insert_text, "$deploy-check ");

        let agy_items = scan_slash_catalog(Some(&home), Some(&repo), "agy", true, "agy-boost");
        assert_eq!(agy_items.len(), 1);
        assert_eq!(agy_items[0].label, "/agy-boost");

        let oc_items = scan_slash_catalog(Some(&home), Some(&repo), "opencode", true, "lint");
        assert_eq!(oc_items.len(), 1);
        assert_eq!(oc_items[0].label, "/lint-fix");

        // Remote session (`local == false`) must NOT read local skills/commands.
        let remote_items = scan_slash_catalog(Some(&home), Some(&repo), "claude", false, "");
        assert!(remote_items.iter().any(|c| c.label == "/model"));
        assert!(
            remote_items
                .iter()
                .all(|c| c.label != "/ship-it" && c.label != "/krig")
        );

        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn tui_opening_slash_commands_are_recognized_without_false_positives() {
        assert!(slash_command_opens_in_terminal("claude", "/resume", true));
        assert!(slash_command_opens_in_terminal(
            "claude",
            " /permissions ",
            true
        ));
        assert!(slash_command_opens_in_terminal("claude", "/login", true));
        assert!(!slash_command_opens_in_terminal("claude", "/model", true));
        assert!(slash_command_opens_in_terminal("claude", "/model", false));
        assert!(!slash_command_opens_in_terminal(
            "claude", "/compact", false
        ));
        assert!(!slash_command_opens_in_terminal("claude", "/clear", false));
        assert!(!slash_command_opens_in_terminal("claude", "/review", false));
        assert!(!slash_command_opens_in_terminal(
            "claude",
            "/resume session-123",
            true
        ));
        assert!(slash_command_opens_in_terminal(
            "codex",
            "/permissions",
            true
        ));
        assert!(slash_command_opens_in_terminal("opencode", "/models", true));
        assert!(slash_command_opens_in_terminal("omp", "/model", true));
    }

    #[test]
    fn clear_slash_command_detection_and_provider_normalization() {
        assert!(is_clear_slash_command("/clear"));
        assert!(is_clear_slash_command(" /CLEAR "));
        assert!(!is_clear_slash_command("/clear now"));
        assert!(!is_clear_slash_command("clear"));

        assert_eq!(provider_clear_command("agy"), "/clear");
        assert_eq!(provider_clear_command("antigravity"), "/clear");
        assert_eq!(provider_clear_command("claude"), "/clear");
        assert_eq!(provider_clear_command("codex"), "/clear");
        assert_eq!(provider_clear_command("opencode"), "/new");
        assert_eq!(provider_clear_command("pi"), "/new");
        assert_eq!(provider_clear_command("omp"), "/new");

        assert!(is_clear_slash_command_for_agent("codex", "/new"));
        assert!(is_clear_slash_command_for_agent("opencode", "/new"));
        assert!(!is_clear_slash_command_for_agent("claude", "/new"));
        assert!(slash_command_is_local_non_echoed("codex", "/new"));

        assert_eq!(normalize_local_slash_payload("agy", "/clear "), "/clear");
        assert_eq!(normalize_local_slash_payload("codex", " /CLEAR "), "/clear");
        assert_eq!(
            normalize_local_slash_payload("opencode", " /CLEAR "),
            "/new"
        );
        assert_eq!(
            normalize_local_slash_payload("claude", "/compact "),
            "/compact"
        );
        assert_eq!(
            normalize_local_slash_payload("agy", "hello world "),
            "hello world "
        );
    }

    #[test]
    fn workspace_file_autocomplete_matches_macos_nfd_korean_pdf_and_hwp() {
        let nfd_pdf = "docs/\u{1107}\u{1169}\u{1100}\u{1169}\u{1109}\u{1165}.pdf";
        let nfd_hwp = "docs/\u{1112}\u{1161}\u{11AB}\u{1100}\u{1173}\u{11AF}.hwp";
        let nfd_hwpx = "\u{1100}\u{1169}\u{11BC}\u{1100}\u{1169}\u{1106}\u{116E}\u{11AB}.hwpx";

        assert_eq!(
            file_match_rank(
                nfd_pdf,
                &krill_app_core::jump::normalize_search_str("보고서.pdf")
            ),
            Some(0)
        );
        assert_eq!(
            file_match_rank(nfd_hwp, &krill_app_core::jump::normalize_search_str("한글")),
            Some(1)
        );
        assert_eq!(
            file_match_rank(
                nfd_hwpx,
                &krill_app_core::jump::normalize_search_str("공고문")
            ),
            Some(1)
        );

        let dir = temp_test_dir("nfd-korean");
        fs::create_dir_all(dir.join("docs")).unwrap();
        fs::write(dir.join(nfd_pdf), b"%PDF").unwrap();
        fs::write(dir.join(nfd_hwp), b"HWP").unwrap();
        fs::write(dir.join(nfd_hwpx), b"HWPX").unwrap();

        let has_ext = |path: &str, expected: &str| {
            Path::new(path)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case(expected))
        };

        let pdf_hits = scan_workspace_files(&dir, "보고서");
        assert!(
            pdf_hits.iter().any(|c| has_ext(&c.label, "pdf")),
            "NFC query '보고서' must match NFD PDF: {pdf_hits:?}"
        );
        let hwp_hits = scan_workspace_files(&dir, "한글");
        assert!(
            hwp_hits.iter().any(|c| has_ext(&c.label, "hwp")),
            "NFC query '한글' must match NFD HWP: {hwp_hits:?}"
        );
        let hwpx_hits = scan_workspace_files(&dir, "공고문");
        assert!(
            hwpx_hits.iter().any(|c| has_ext(&c.label, "hwpx")),
            "NFC query '공고문' must match NFD HWPX: {hwpx_hits:?}"
        );

        // Remote daemon mention_files payload with macOS NFD paths must also match NFC queries.
        let remote_json = serde_json::json!({
            "ok": true,
            "data": {
                "items": [
                    { "path": nfd_pdf },
                    { "path": nfd_hwp }
                ]
            }
        })
        .to_string();
        let remote_pdf = parse_remote_mention_items(&remote_json, "보고서").unwrap();
        assert_eq!(remote_pdf.len(), 1);
        assert!(has_ext(&remote_pdf[0].label, "pdf"));
        let remote_hwp = parse_remote_mention_items(&remote_json, "한글.hwp").unwrap();
        assert_eq!(remote_hwp.len(), 1);
        assert!(has_ext(&remote_hwp[0].label, "hwp"));

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn slash_trigger_replaces_full_token_and_frontmatter_body_and_omp_nfd_work() {
        // CHAT-18a: cursor in the middle of `/model` replaces the whole `/model` token.
        let trigger = detect_autocomplete_trigger("/model extra", 3).expect("slash trigger");
        assert_eq!(trigger.kind, AutocompleteKind::Slash);
        assert_eq!(trigger.query, "mo");
        assert_eq!(trigger.replace_range, 0..6);

        // CHAT-11c: frontmatter without `description:` reads the first body line, not `---`.
        let dir = temp_test_dir("slash-omp-nfd");
        let nfd_skill = "\u{1100}\u{1161}\u{1102}\u{1161}"; // NFD "가나"
        let skill_dir = dir.join(".pi/agent/skills").join(nfd_skill);
        fs::create_dir_all(&skill_dir).unwrap();
        let md_path = skill_dir.join("SKILL.md");
        fs::write(
            &md_path,
            "---\nlicense: MIT\n---\n# Heading\nActual body description\n",
        )
        .unwrap();
        assert_eq!(
            read_markdown_description(&md_path),
            "Actual body description"
        );

        // CHAT-11b + CHAT-18b: `omp` scans `.pi/agent/skills` and matches NFC query against NFD skill name.
        let hits = scan_slash_catalog(Some(&dir), None, "omp", true, "가나");
        assert!(
            hits.iter()
                .any(|c| c.detail == "Actual body description" && c.label.starts_with("/skill:")),
            "omp must scan .pi/agent/skills and match NFC '가나' against NFD skill: {hits:?}"
        );

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn agy_slash_names_follow_frontmatter_and_hide_disabled_skills_like_the_cli() {
        let root = temp_test_dir("agy-swarm-names");
        let home = root.join("home");
        let builtin = home.join(".gemini/antigravity-cli/builtin/skills");
        let swarm = "---\nname: swarm\ndescription: >-\n  (Preview) Run a swarm\n---\n";
        for (dir, body) in [
            ("native_swarm", swarm),
            ("native_swarm_coordination", swarm),
            (
                "swarm_monitor",
                "---\nname: swarm_monitor\ndescription: worker\ndisable-slash-command: true\n---\n",
            ),
        ] {
            fs::create_dir_all(builtin.join(dir)).unwrap();
            fs::write(builtin.join(dir).join("SKILL.md"), body).unwrap();
        }
        let labels: Vec<_> = scan_slash_catalog(Some(&home), None, "agy", true, "swarm")
            .into_iter()
            .map(|c| c.label)
            .collect();
        assert_eq!(labels, ["/swarm"]);

        // Claude Code keeps naming skills by folder.
        let skill = home.join(".claude/skills/calendar");
        fs::create_dir_all(&skill).unwrap();
        fs::write(skill.join("SKILL.md"), "---\nname: gws-calendar\n---\n").unwrap();
        let claude = scan_slash_catalog(Some(&home), None, "claude", true, "calendar");
        assert!(claude.iter().any(|c| c.label == "/calendar"), "{claude:?}");
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn custom_agent_name_and_profile_discover_builtins_global_builtin_and_nested_skills() {
        let root = temp_test_dir("custom-agy-skills");
        let home = root.join("home");
        let repo = root.join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(home.join(".gemini/antigravity-cli/skills/my-skill")).unwrap();
        fs::create_dir_all(home.join(".gemini/antigravity-cli/builtin/skills/run-workflow"))
            .unwrap();
        fs::create_dir_all(home.join(".gemini/config/skills/cfg-skill")).unwrap();
        fs::create_dir_all(repo.join(".agent/skills/work-wiki-helper")).unwrap();
        fs::create_dir_all(home.join(".codex/skills/.system/skill-creator")).unwrap();
        fs::create_dir_all(repo.join(".claude/commands/review")).unwrap();
        fs::create_dir_all(repo.join(".agents/skills/hidden-skill")).unwrap();

        fs::write(
            home.join(".gemini/antigravity-cli/skills/my-skill/SKILL.md"),
            "---\nname: my-skill\ndescription: Global user skill\n---\n",
        )
        .unwrap();
        fs::write(
            home.join(".gemini/antigravity-cli/builtin/skills/run-workflow/SKILL.md"),
            "---\nname: run-workflow\ndescription: >-\n  Run a Python workflow\n  orchestrator\n---\n",
        )
        .unwrap();
        fs::write(
            home.join(".gemini/config/skills/cfg-skill/SKILL.md"),
            "---\ndescription: Shared config skill\n---\n",
        )
        .unwrap();
        fs::write(
            repo.join(".agent/skills/work-wiki-helper/SKILL.md"),
            "---\ndescription: Workspace wiki skill\n---\n",
        )
        .unwrap();
        fs::write(
            home.join(".codex/skills/.system/skill-creator/SKILL.md"),
            "---\ndescription: Create codex skills\n---\n",
        )
        .unwrap();
        fs::write(
            repo.join(".claude/commands/review/security.md"),
            "---\ndescription: Security audit\n---\n",
        )
        .unwrap();
        fs::write(
            repo.join(".agents/skills/hidden-skill/SKILL.md"),
            "---\nuser-invocable: false\ndescription: Internal only\n---\n",
        )
        .unwrap();

        #[cfg(unix)]
        {
            let real_dir = root.join("real-linked");
            fs::create_dir_all(&real_dir).unwrap();
            let real_md = real_dir.join("real.md");
            fs::write(&real_md, "---\ndescription: Symlinked skill doc\n---\n").unwrap();
            let linked_skill = home.join(".agents/skills/linked-skill");
            fs::create_dir_all(&linked_skill).unwrap();
            std::os::unix::fs::symlink(&real_md, linked_skill.join("SKILL.md")).unwrap();
            // Symlink cycle must terminate cleanly.
            std::os::unix::fs::symlink(
                home.join(".agents/skills"),
                home.join(".agents/skills/loop"),
            )
            .unwrap();
        }

        // Custom display name `내 agy` resolves to `agy` provider.
        let agy_clear = scan_slash_catalog(Some(&home), Some(&repo), "내 agy", true, "clear");
        assert!(
            agy_clear.iter().any(|c| c.label == "/clear"),
            "custom '내 agy' must include /clear: {agy_clear:?}"
        );
        let agy_all = scan_slash_catalog(Some(&home), Some(&repo), "내 agy", true, "");
        for expected in [
            "/clear",
            "/compact",
            "/plan",
            "/boost",
            "/goal",
            "/my-skill",
            "/run-workflow",
            "/cfg-skill",
            "/work-wiki-helper",
        ] {
            assert!(
                agy_all.iter().any(|c| c.label == expected),
                "expected {expected} for '내 agy': {agy_all:?}"
            );
        }
        assert!(
            !agy_all.iter().any(|c| c.label == "/hidden-skill"),
            "user-invocable: false skills must be excluded"
        );
        let wf = agy_all.iter().find(|c| c.label == "/run-workflow").unwrap();
        assert_eq!(wf.detail, "Run a Python workflow orchestrator");
        #[cfg(unix)]
        {
            let linked = agy_all.iter().find(|c| c.label == "/linked-skill").unwrap();
            assert_eq!(linked.detail, "Symlinked skill doc");
        }

        // Custom agents.toml profile whose ID/name don't mention `agy` still resolves via `launch`.
        let custom_agents = krill_proto::agent::Agents::load(Some(
            "[agent.work-bot]\nname = '업무 분신'\nlaunch = ['/usr/local/bin/antigravity-cli']\n",
        ))
        .unwrap();
        let custom_hits = scan_slash_catalog_with_context(
            Some(&home),
            Some(&repo),
            "업무 분신",
            Some(&custom_agents),
            None,
            true,
            "run-work",
        );
        assert!(
            custom_hits.iter().any(|c| c.label == "/run-workflow"),
            "custom agents.toml profile must resolve provider via launch command: {custom_hits:?}"
        );

        // Codex discovers nested `.system/skill-creator` and partial-matches.
        let codex_hits = scan_slash_catalog(Some(&home), Some(&repo), "codex", true, "creator");
        assert!(
            codex_hits.iter().any(|c| c.label == "$skill-creator"),
            "codex must discover nested .system skills: {codex_hits:?}"
        );

        // Claude discovers nested command `review/security.md` as `/review:security`.
        let claude_hits = scan_slash_catalog(Some(&home), Some(&repo), "claude", true, "security");
        assert!(
            claude_hits.iter().any(|c| c.label == "/review:security"),
            "claude must discover nested commands: {claude_hits:?}"
        );

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn remote_slash_catalog_merges_builtins_and_never_caches_failures_or_empty_responses() {
        clear_remote_slash_cache();
        let key = RemoteSlashCacheKey {
            host: krill_app_core::hosts::HostId::Remote("oci-arm-test".into()),
            session: krill_proto::SessionId(20),
            agent: "내 agy".into(),
        };

        // 1. Transient RPC failure returns built-in fallback (including `/clear`) and is NOT cached.
        let mut calls = 0usize;
        let failed = resolve_remote_slash_catalog(&key, "내 agy", "clear", || {
            calls += 1;
            None
        });
        assert_eq!(calls, 1);
        assert!(
            failed.iter().any(|c| c.label == "/clear"),
            "RPC failure must fall back to built-in /clear: {failed:?}"
        );

        // 2. `supported: false` with empty items is NOT cached and still exposes built-ins.
        let unsupported = resolve_remote_slash_catalog(&key, "내 agy", "plan", || {
            calls += 1;
            Some(
                serde_json::json!({
                    "ok": true,
                    "data": { "agent": "bash", "supported": false, "items": [] }
                })
                .to_string(),
            )
        });
        assert_eq!(calls, 2, "previous failure must not have been cached");
        assert!(
            unsupported.iter().any(|c| c.label == "/plan"),
            "unsupported response must fall back to agy built-in /plan: {unsupported:?}"
        );

        // 3. Empty `supported: true, items: []` is NOT cached and still merges built-ins.
        let empty_ok = resolve_remote_slash_catalog(&key, "내 agy", "clear", || {
            calls += 1;
            Some(
                serde_json::json!({
                    "ok": true,
                    "data": { "agent": "agy", "supported": true, "items": [] }
                })
                .to_string(),
            )
        });
        assert_eq!(calls, 3, "supported:false must not have been cached");
        assert!(empty_ok.iter().any(|c| c.label == "/clear"));

        // 4. Legacy remote daemon (e.g. v0.3.25) returning only skills WITHOUT `/clear`
        //    merges desktop built-ins AND caches the non-empty remote catalog for subsequent queries.
        let legacy_payload = serde_json::json!({
            "ok": true,
            "data": {
                "agent": "agy",
                "supported": true,
                "items": [
                    {"name": "wiki-search", "text": "/wiki-search", "description": "Search work wiki", "kind": "Skill", "scope": "Project"}
                ]
            }
        })
        .to_string();
        let clear_hits = resolve_remote_slash_catalog(&key, "내 agy", "clear", || {
            calls += 1;
            Some(legacy_payload.clone())
        });
        assert_eq!(calls, 4, "empty response must not have been cached");
        assert!(
            clear_hits.iter().any(|c| c.label == "/clear"),
            "legacy remote without /clear must still show /clear: {clear_hits:?}"
        );

        // 5. Subsequent prefix query hits cache (no extra RPC) and returns remote skill!
        let skill_hits = resolve_remote_slash_catalog(&key, "내 agy", "wiki", || {
            calls += 1;
            unreachable!("non-empty remote catalog must be served from cache")
        });
        assert_eq!(calls, 4);
        assert_eq!(skill_hits.len(), 1);
        assert_eq!(skill_hits[0].label, "/wiki-search");
        assert_eq!(skill_hits[0].source, AutocompleteSource::Skill);

        // 6. Invalidating the session cache triggers a fresh remote fetch.
        invalidate_remote_slash_cache(&key.host, key.session);
        let refreshed = resolve_remote_slash_catalog(&key, "내 agy", "boost", || {
            calls += 1;
            Some(legacy_payload)
        });
        assert_eq!(calls, 5);
        assert!(refreshed.iter().any(|c| c.label == "/boost"));
        clear_remote_slash_cache();
    }

    #[test]
    fn profile_config_dir_env_overrides_inherited_config_dir() {
        let root = std::env::temp_dir().join(format!(
            "krill-slash-profile-env-precedence-{}",
            std::process::id()
        ));
        fs::remove_dir_all(&root).ok();
        let home = root.join("home");
        let repo = root.join("repo");
        let inherited_dir = root.join("inherited-claude");
        let profile_dir = root.join("profile-claude");

        fs::create_dir_all(home.join(".claude")).unwrap();
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(inherited_dir.join("commands")).unwrap();
        fs::create_dir_all(inherited_dir.join("skills/inherited-skill")).unwrap();
        fs::create_dir_all(profile_dir.join("commands")).unwrap();
        fs::create_dir_all(profile_dir.join("skills/profile-skill")).unwrap();

        fs::write(
            inherited_dir.join("commands/from-inherited.md"),
            "---\ndescription: Inherited command\n---\n",
        )
        .unwrap();
        fs::write(
            inherited_dir.join("skills/inherited-skill/SKILL.md"),
            "---\ndescription: Inherited skill\n---\n",
        )
        .unwrap();
        fs::write(
            profile_dir.join("commands/from-profile.md"),
            "---\ndescription: Profile command\n---\n",
        )
        .unwrap();
        fs::write(
            profile_dir.join("skills/profile-skill/SKILL.md"),
            "---\ndescription: Profile skill\n---\n",
        )
        .unwrap();

        let escaped_profile_dir = profile_dir
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        let agents = krill_proto::agent::Agents::load(Some(&format!(
            "[agent.work-claude]\nname = 'Work Claude'\nlaunch = ['claude']\n[agent.work-claude.env]\nCLAUDE_CONFIG_DIR = \"{escaped_profile_dir}\"\n"
        )))
        .unwrap();

        let hits = scan_slash_catalog_with_context(
            Some(&home),
            Some(&repo),
            "work-claude",
            Some(&agents),
            Some(&inherited_dir),
            true,
            "",
        );
        assert!(
            hits.iter().any(|c| c.label == "/from-profile"),
            "profile env CLAUDE_CONFIG_DIR command must be discovered: {hits:?}"
        );
        assert!(
            hits.iter().any(|c| c.label == "/profile-skill"),
            "profile env CLAUDE_CONFIG_DIR skill must be discovered: {hits:?}"
        );
        assert!(
            !hits.iter().any(|c| c.label == "/from-inherited"),
            "inherited config_dir command must not override profile env: {hits:?}"
        );
        assert!(
            !hits.iter().any(|c| c.label == "/inherited-skill"),
            "inherited config_dir skill must not override profile env: {hits:?}"
        );

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn user_home_dir_delegates_to_proto_home_dir() {
        assert_eq!(user_home_dir(), krill_proto::os::home_dir());
    }

    #[test]
    fn slash_catalog_skips_dot_trash_dirs_and_uses_true_provider_prefixes() {
        let root = temp_test_dir("provider-prefixes-and-trash");
        let home = root.join("home");
        let repo = root.join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(home.join(".claude/skills/.trash/retired-skill")).unwrap();
        fs::create_dir_all(home.join(".claude/skills/live-skill")).unwrap();
        fs::create_dir_all(home.join(".codex/skills/.trash/trashed-codex")).unwrap();
        fs::create_dir_all(home.join(".codex/skills/.system/sys-helper")).unwrap();
        fs::create_dir_all(home.join(".codex/prompts")).unwrap();
        fs::create_dir_all(home.join(".pi/agent/skills/pi-audit")).unwrap();
        fs::create_dir_all(home.join(".pi/agent/prompts")).unwrap();

        for (path, desc) in [
            (
                home.join(".claude/skills/.trash/retired-skill/SKILL.md"),
                "Trashed claude skill",
            ),
            (
                home.join(".claude/skills/live-skill/SKILL.md"),
                "Live claude skill",
            ),
            (
                home.join(".codex/skills/.trash/trashed-codex/SKILL.md"),
                "Trashed codex skill",
            ),
            (
                home.join(".codex/skills/.system/sys-helper/SKILL.md"),
                "Bundled codex system skill",
            ),
            (
                home.join(".codex/prompts/ship-check.md"),
                "Codex custom prompt",
            ),
            (
                home.join(".pi/agent/skills/pi-audit/SKILL.md"),
                "Pi skill invocation",
            ),
            (home.join(".pi/agent/prompts/pi-prompt.md"), "Pi prompt"),
        ] {
            fs::write(path, format!("---\ndescription: {desc}\n---\n")).unwrap();
        }

        let claude = scan_slash_catalog(Some(&home), Some(&repo), "claude", true, "");
        assert!(claude.iter().any(|c| c.label == "/live-skill"));
        assert!(
            !claude.iter().any(|c| c.label.contains("retired-skill")),
            ".trash skills must never be indexed: {claude:?}"
        );

        let codex = scan_slash_catalog(Some(&home), Some(&repo), "codex", true, "");
        assert!(
            !codex.iter().any(|c| c.label.contains("trashed-codex")),
            "dot-directories other than .system must be skipped: {codex:?}"
        );
        assert!(
            codex
                .iter()
                .any(|c| c.label == "$sys-helper" && c.insert_text == "$sys-helper "),
            "codex skills must use $slug syntax: {codex:?}"
        );
        assert!(
            codex.iter().any(
                |c| c.label == "/prompts:ship-check" && c.insert_text == "/prompts:ship-check "
            ),
            "codex custom prompts must use /prompts:slug syntax: {codex:?}"
        );

        for agent in ["pi", "omp"] {
            let pi = scan_slash_catalog(Some(&home), Some(&repo), agent, true, "");
            assert!(
                pi.iter()
                    .any(|c| c.label == "/skill:pi-audit" && c.insert_text == "/skill:pi-audit "),
                "{agent} skills must use /skill:slug syntax: {pi:?}"
            );
            assert!(
                pi.iter()
                    .any(|c| c.label == "/pi-prompt" && c.insert_text == "/pi-prompt "),
                "{agent} prompts must keep /slug syntax: {pi:?}"
            );
        }

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn bot_mention_candidates_filter_exclude_self_and_rank_active_first() {
        let mk = |id: &str, name: &str, slug: &str, paused: bool| {
            let mut cfg = krill_proto::bots::BotConfig::new(
                krill_proto::bots::BotId::new(id).unwrap(),
                name,
                "claude",
                1,
            )
            .unwrap();
            cfg.slug = krill_proto::bots::BotSlug::new(slug).unwrap();
            cfg.paused = paused;
            cfg.can_orchestrate_bots = id == "b-orch";
            krill_bots_ui::bots::rpc::sidebar_snapshot(&[cfg], &[], &[], &[])
                .bots
                .remove(0)
        };
        let orch = mk("b-orch", "Orchestrator", "orch", false);
        let alpha_paused = mk("b-a-p", "Alpha Archive", "alpha-archive", true);
        let alpha_live = mk("b-a", "Alpha", "alpha", false);
        let beta = mk("b-b", "Beta Helper", "dev-beta", false);
        let bots = vec![orch.clone(), alpha_paused, alpha_live, beta];

        let all = build_bot_mention_candidates("", Some(&orch.id), &bots);
        assert_eq!(all.len(), 3, "self must be excluded: {all:?}");
        assert!(all.iter().all(|c| c.label != "Orchestrator"));
        assert_eq!(all[0].label, "Alpha");
        assert_eq!(all[0].insert_text, "@Alpha ");
        assert_eq!(all[0].source, AutocompleteSource::Bot { paused: false });
        assert_eq!(all[2].label, "Alpha Archive");
        assert_eq!(all[2].source, AutocompleteSource::Bot { paused: true });

        let by_slug = build_bot_mention_candidates("dev-b", Some(&orch.id), &bots);
        assert_eq!(by_slug.len(), 1);
        assert_eq!(by_slug[0].label, "Beta Helper");
        assert_eq!(by_slug[0].insert_text, "@Beta Helper ");

        assert!(build_bot_mention_candidates("../x", Some(&orch.id), &bots).is_empty());
    }
}
