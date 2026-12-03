//! 0ms 포커스 세션 경량 문맥 캐시.
//!
//! 받아쓰기 종료 핫 패스에서는 절대 디스크 스캔이나 `git` 서브프로세스를 동기 실행하지 않는다.
//! 세션·봇·그룹·항목이 포커스되거나 폴링/메시지 전송될 때 비동기적으로 캐시를 갱신하고,
//! `transcribe` 시점에는 메모리 스냅샷만 <1ms로 읽는다.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use krill_proto::voice::VoiceTargetKind;

use super::vocab::extract_vocab_tokens;

/// 캐시에 유지하는 최대 대상 수(메모리 상한).
const MAX_CACHED_TARGETS: usize = 64;
/// 대상당 보관하는 최근 대화 턴 수.
const MAX_STORED_TURNS: usize = 6;
/// `surrounding` 최대 UTF-16 코드 유닛 길이(Pipito 릴레이 `PROMPT_SURROUNDING = 200`과 정렬).
pub const MAX_SURROUNDING_UTF16: usize = 200;
/// `session_vocab` 최대 단어 수.
pub const MAX_SESSION_VOCAB: usize = 40;
/// 워크스페이스 Git 브랜치·변경 파일 비동기 갱신 최소 주기(TTL >= 60초).
pub const GIT_REFRESH_TTL: Duration = Duration::from_secs(60);
/// Git 변경 파일명 최대 보관 수.
const MAX_GIT_FILES: usize = 24;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ContextKey {
    pub kind: VoiceTargetKind,
    pub id: String,
}

#[derive(Debug, Clone)]
pub struct ContextSnapshot {
    pub surrounding: String,
    pub session_vocab: Vec<String>,
    pub app_category: &'static str,
}

#[derive(Debug, Clone)]
struct TargetEntry {
    turns: VecDeque<(String, String)>,
    surrounding: String,
    turn_vocab: Vec<String>,
    cwd: Option<PathBuf>,
    git_vocab: Vec<String>,
    git_refreshed_at: Option<Instant>,
    git_refreshing: bool,
    last_touched: Instant,
}

impl TargetEntry {
    fn new(now: Instant) -> Self {
        Self {
            turns: VecDeque::new(),
            surrounding: String::new(),
            turn_vocab: Vec::new(),
            cwd: None,
            git_vocab: Vec::new(),
            git_refreshed_at: None,
            git_refreshing: false,
            last_touched: now,
        }
    }

    fn update_cwd(&mut self, cwd: Option<PathBuf>) {
        if let Some(dir) = cwd
            && self.cwd.as_ref() != Some(&dir)
        {
            self.cwd = Some(dir);
            self.git_vocab.clear();
            self.git_refreshed_at = None;
        }
    }

    fn rebuild_derived(&mut self) {
        self.surrounding = format_surrounding(&self.turns);
        let mut vocab = Vec::new();
        let mut seen = HashSet::new();
        // 최신 턴부터 토큰을 우선 추출한다.
        for (_, text) in self.turns.iter().rev() {
            for tok in extract_vocab_tokens(text) {
                if vocab.len() >= MAX_SESSION_VOCAB {
                    break;
                }
                if seen.insert(tok.to_lowercase()) {
                    vocab.push(tok);
                }
            }
            if vocab.len() >= MAX_SESSION_VOCAB {
                break;
            }
        }
        self.turn_vocab = vocab;
    }

    fn merged_session_vocab(&self) -> Vec<String> {
        let mut out = Vec::with_capacity(MAX_SESSION_VOCAB);
        let mut seen = HashSet::new();
        for tok in self.git_vocab.iter().chain(self.turn_vocab.iter()) {
            if out.len() >= MAX_SESSION_VOCAB {
                break;
            }
            if seen.insert(tok.to_lowercase()) {
                out.push(tok.clone());
            }
        }
        out
    }
}

#[derive(Debug, Default)]
pub struct ContextCache {
    entries: RwLock<HashMap<ContextKey, TargetEntry>>,
}

impl ContextCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 0ms 핫 패스 조회: 디스크·서브프로세스 없이 메모리 스냅샷만 반환한다.
    #[must_use]
    pub fn snapshot(&self, kind: Option<VoiceTargetKind>, id: Option<&str>) -> ContextSnapshot {
        let resolved_kind = kind.unwrap_or(VoiceTargetKind::Session);
        let app_category = resolved_kind.app_category();
        let Some(target_id) = id.map(str::trim).filter(|s| !s.is_empty()) else {
            return ContextSnapshot {
                surrounding: String::new(),
                session_vocab: Vec::new(),
                app_category,
            };
        };
        let key = ContextKey {
            kind: resolved_kind,
            id: target_id.to_owned(),
        };
        let guard = self
            .entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match guard.get(&key) {
            Some(entry) => ContextSnapshot {
                surrounding: entry.surrounding.clone(),
                session_vocab: entry.merged_session_vocab(),
                app_category,
            },
            None => ContextSnapshot {
                surrounding: String::new(),
                session_vocab: Vec::new(),
                app_category,
            },
        }
    }

    /// 대화 턴 하나를 기록하고 `surrounding`과 `turn_vocab`을 즉시 갱신한다.
    pub fn push_turn(
        &self,
        kind: VoiceTargetKind,
        id: &str,
        role: &str,
        raw_text: &str,
        cwd: Option<PathBuf>,
    ) {
        let cleaned = clean_turn_text(raw_text);
        if cleaned.is_empty() && cwd.is_none() {
            return;
        }
        let key = ContextKey {
            kind,
            id: id.trim().to_owned(),
        };
        if key.id.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut guard = self
            .entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        evict_if_full(&mut guard, &key);
        let entry = guard.entry(key).or_insert_with(|| TargetEntry::new(now));
        entry.last_touched = now;
        entry.update_cwd(cwd);
        if !cleaned.is_empty() {
            let duplicate = entry
                .turns
                .back()
                .is_some_and(|(r, t)| r == role && t == &cleaned);
            if !duplicate {
                entry.turns.push_back((role.to_owned(), cleaned));
                while entry.turns.len() > MAX_STORED_TURNS {
                    entry.turns.pop_front();
                }
                entry.rebuild_derived();
            }
        }
    }

    /// 최근 턴 목록 전체를 교체한다(예: `chat_poll` 직후 백그라운드 갱신).
    pub fn replace_turns(
        &self,
        kind: VoiceTargetKind,
        id: &str,
        turns: &[(String, String)],
        cwd: Option<PathBuf>,
    ) {
        let key = ContextKey {
            kind,
            id: id.trim().to_owned(),
        };
        if key.id.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut guard = self
            .entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        evict_if_full(&mut guard, &key);
        let entry = guard.entry(key).or_insert_with(|| TargetEntry::new(now));
        entry.last_touched = now;
        entry.update_cwd(cwd);
        entry.turns.clear();
        let start = turns.len().saturating_sub(MAX_STORED_TURNS);
        for (role, text) in turns.iter().skip(start) {
            let cleaned = clean_turn_text(text);
            if !cleaned.is_empty() {
                entry.turns.push_back((role.clone(), cleaned));
            }
        }
        entry.rebuild_derived();
    }

    /// 대상의 `cwd`를 갱신하고, Git 캐시 TTL(>= 60초)이 지났으면 백그라운드 스레드에서 브랜치·변경 파일을 읽는다.
    pub fn schedule_git_refresh(
        self: &Arc<Self>,
        kind: VoiceTargetKind,
        id: &str,
        cwd: Option<PathBuf>,
    ) {
        self.schedule_git_refresh_with(kind, id, cwd, collect_git_vocab);
    }

    pub(super) fn schedule_git_refresh_with<F>(
        self: &Arc<Self>,
        kind: VoiceTargetKind,
        id: &str,
        cwd: Option<PathBuf>,
        collector: F,
    ) where
        F: Fn(&Path) -> Vec<String> + Send + 'static,
    {
        const MAX_CWD_RESCANS: usize = 4;

        struct RefreshGuard {
            cache: Arc<ContextCache>,
            key: ContextKey,
            armed: bool,
        }

        impl Drop for RefreshGuard {
            fn drop(&mut self) {
                if self.armed {
                    let mut guard = self
                        .cache
                        .entries
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(entry) = guard.get_mut(&self.key) {
                        entry.git_refreshing = false;
                    }
                }
            }
        }

        let key = ContextKey {
            kind,
            id: id.trim().to_owned(),
        };
        if key.id.is_empty() {
            return;
        }
        let now = Instant::now();
        let dir_to_scan = {
            let mut guard = self
                .entries
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            evict_if_full(&mut guard, &key);
            let entry = guard
                .entry(key.clone())
                .or_insert_with(|| TargetEntry::new(now));
            entry.last_touched = now;
            entry.update_cwd(cwd);
            let stale = entry
                .git_refreshed_at
                .is_none_or(|t| now.duration_since(t) >= GIT_REFRESH_TTL);
            if stale && !entry.git_refreshing {
                if let Some(dir) = entry.cwd.clone() {
                    entry.git_refreshing = true;
                    Some(dir)
                } else {
                    None
                }
            } else {
                None
            }
        };

        let Some(mut dir) = dir_to_scan else {
            return;
        };
        let cache = Arc::clone(self);
        let key_for_spawn = key.clone();
        let spawn_result = thread::Builder::new()
            .name("krill-voice-git".to_owned())
            .stack_size(128 * 1024)
            .spawn(move || {
                let mut reset_guard = RefreshGuard {
                    cache: Arc::clone(&cache),
                    key: key_for_spawn.clone(),
                    armed: true,
                };
                for _ in 0..MAX_CWD_RESCANS {
                    let vocab = collector(&dir);
                    let mut guard = cache
                        .entries
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let Some(entry) = guard.get_mut(&key_for_spawn) else {
                        reset_guard.armed = false;
                        return;
                    };
                    if entry.cwd.as_deref() == Some(dir.as_path()) {
                        entry.git_vocab = vocab;
                        entry.git_refreshed_at = Some(Instant::now());
                        entry.git_refreshing = false;
                        reset_guard.armed = false;
                        return;
                    }
                    // Target cwd changed while scan was in flight: discard stale vocab and
                    // rescan the latest cwd if present (up to MAX_CWD_RESCANS).
                    if let Some(next_dir) = entry.cwd.clone() {
                        dir = next_dir;
                    } else {
                        entry.git_refreshing = false;
                        reset_guard.armed = false;
                        return;
                    }
                }
                let mut guard = cache
                    .entries
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(entry) = guard.get_mut(&key_for_spawn) {
                    entry.git_refreshing = false;
                }
                reset_guard.armed = false;
            });
        if spawn_result.is_err() {
            let mut guard = self
                .entries
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = guard.get_mut(&key) {
                entry.git_refreshing = false;
            }
        }
    }
}

fn evict_if_full(map: &mut HashMap<ContextKey, TargetEntry>, incoming: &ContextKey) {
    if map.len() < MAX_CACHED_TARGETS || map.contains_key(incoming) {
        return;
    }
    if let Some(oldest_key) = map
        .iter()
        .min_by_key(|(_, entry)| entry.last_touched)
        .map(|(k, _)| k.clone())
    {
        map.remove(&oldest_key);
    }
}

fn find_git_dir(dir: &Path) -> Option<PathBuf> {
    for root in dir.ancestors() {
        let dot = root.join(".git");
        if dot.is_dir() {
            return Some(dot);
        }
        if dot.is_file() {
            let mut text = String::new();
            std::fs::File::open(&dot)
                .ok()?
                .take(4096)
                .read_to_string(&mut text)
                .ok()?;
            let gitdir = text.strip_prefix("gitdir:")?.trim();
            if !gitdir.is_empty() {
                return Some(root.join(gitdir));
            }
        }
    }
    None
}

fn read_git_head_branch(git_dir: &Path) -> Option<String> {
    let mut head = String::new();
    std::fs::File::open(git_dir.join("HEAD"))
        .ok()?
        .take(4096)
        .read_to_string(&mut head)
        .ok()?;
    let branch = head.trim().strip_prefix("ref: refs/heads/")?.trim();
    (!branch.is_empty() && branch != "HEAD").then(|| branch.to_owned())
}

pub(super) fn collect_git_vocab(dir: &Path) -> Vec<String> {
    let Some(git_dir) = find_git_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    if let Some(branch) = read_git_head_branch(&git_dir) {
        if seen.insert(branch.to_lowercase()) {
            out.push(branch.clone());
        }
        for seg in branch.split('/') {
            if seg.len() >= 2 && seen.insert(seg.to_lowercase()) {
                out.push(seg.to_owned());
            }
        }
    }

    if let Ok(status_out) = krill_proto::os::background_command("git")
        .args(["--no-optional-locks", "status", "--porcelain"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .current_dir(dir)
        .output()
        && status_out.status.success()
    {
        let text = String::from_utf8_lossy(&status_out.stdout);
        for line in text.lines().take(MAX_GIT_FILES) {
            let path_part = line.get(3..).unwrap_or("").trim();
            let actual = path_part
                .rsplit_once(" -> ")
                .map_or(path_part, |(_, rhs)| rhs)
                .trim_matches('"');
            if let Some(file_name) = Path::new(actual).file_name().and_then(|s| s.to_str())
                && !file_name.is_empty()
                && seen.insert(file_name.to_lowercase())
            {
                out.push(file_name.to_owned());
            }
        }
    }
    out.truncate(MAX_SESSION_VOCAB / 2);
    out
}

/// ANSI 시퀀스, 대형 코드 펜스, 도구 원시 JSON을 정리해 컴팩트 텍스트로 만든다.
#[must_use]
pub fn clean_turn_text(raw: &str) -> String {
    let no_ansi = strip_ansi(raw);
    let mut out = String::with_capacity(no_ansi.len().min(512));
    let mut in_fence = false;
    let mut fence_added = false;

    for line in no_ansi.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            if in_fence {
                in_fence = false;
            } else {
                in_fence = true;
                fence_added = false;
            }
            continue;
        }
        if in_fence {
            if !fence_added {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str("[code]");
                fence_added = true;
            }
            continue;
        }
        if trimmed.is_empty() {
            continue;
        }
        // 도구 원시 JSON 줄 제거
        if (trimmed.starts_with("{\"") && trimmed.ends_with('}'))
            || (trimmed.starts_with("[{\"") && trimmed.ends_with("}]"))
        {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(trimmed);
        if out.len() > 1024 {
            break;
        }
    }
    collapse_whitespace(&out)
}

fn format_surrounding(turns: &VecDeque<(String, String)>) -> String {
    if turns.is_empty() {
        return String::new();
    }
    // 최근 2턴을 골라 가장 최신 발화가 200 UTF-16자 창에 남도록 뒤쪽을 보존한다.
    let take_count = turns.len().min(2);
    let start = turns.len().saturating_sub(take_count);
    let mut lines = Vec::with_capacity(take_count);
    for (role, text) in turns.iter().skip(start) {
        let label = match role.to_ascii_lowercase().as_str() {
            "user" | "human" => "U",
            "assistant" | "bot" | "agent" => "A",
            _ => role.as_str(),
        };
        let snippet = truncate_utf16(text, 120);
        lines.push(format!("{label}: {snippet}"));
    }
    let joined = lines.join("\n");
    truncate_utf16_tail(&joined, MAX_SURROUNDING_UTF16)
}

fn truncate_utf16_tail(s: &str, max_units: usize) -> String {
    let total: usize = s.chars().map(char::len_utf16).sum();
    if total <= max_units {
        return s.to_owned();
    }
    let mut skip_units = total.saturating_sub(max_units);
    let mut start_byte = 0;
    for (idx, ch) in s.char_indices() {
        if skip_units == 0 {
            start_byte = idx;
            break;
        }
        skip_units = skip_units.saturating_sub(ch.len_utf16());
        start_byte = idx + ch.len_utf8();
    }
    s.get(start_byte..).unwrap_or("").to_owned()
}

#[must_use]
pub fn truncate_utf16(s: &str, max_units: usize) -> String {
    let mut out = String::new();
    let mut units = 0usize;
    for ch in s.chars() {
        let len = ch.len_utf16();
        if units.saturating_add(len) > max_units {
            break;
        }
        out.push(ch);
        units = units.saturating_add(len);
    }
    out
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    let _ = chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    let _ = chars.next();
                    let mut prev_esc = false;
                    for c in chars.by_ref() {
                        if c == '\x07' || (prev_esc && c == '\\') {
                            break;
                        }
                        prev_esc = c == '\x1b';
                    }
                }
                Some(_) => {
                    let _ = chars.next();
                }
                None => {}
            }
            continue;
        }
        if !ch.is_control() || matches!(ch, '\n' | '\t') {
            out.push(ch);
        }
    }
    out
}

fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
            }
            prev_space = true;
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}
