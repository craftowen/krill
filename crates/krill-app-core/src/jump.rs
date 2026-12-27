//! MK-057 Jump 팔레트(Cmd+J) + MK-181 AI Vault 통합 검색:
//! Orca `WorktreeJumpPalette` 패리티 레이아웃(배경 스크림, 상단 검색창 + 필터 버튼/칩,
//! `최근 채팅 및 터미널` 섹션, `최근 작업 공간` 섹션, 빠른 액션/명령 섹션, 하단 단축키 푸터)으로
//! 열린 세션·워크트리·AI Vault 대화 기록·명령을 한 화면에서 탐색·실행한다.
//!
//! 검색어는 조합 중인 한글(IME preedit)까지 포함해 즉시 거른다: gpui-component `Input`은 조합 중에 `Change`를 내지
//! 않으므로 입력 상태를 직접 관찰한다.

use std::cmp::Reverse;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{
    Context, Entity, EventEmitter, Focusable as _, FontWeight, Hsla, KeyDownEvent, ScrollHandle,
    Subscription, Window, deferred, div, prelude::*, px,
};
use gpui_component::input::{Enter, Escape, Input, InputState, MoveDown, MoveUp};
use gpui_component::{Icon, Sizable as _};
use gpui_kit_assets::IconName;
use krill_proto::SessionId;
use krill_proto::agent_history::{VaultAgent, VaultHit, VaultScope, VaultTarget};
use krill_proto::control::{AgentState, SessionSearchHit};

use crate::hosts::HostId;
use crate::i18n::catalog::agent_history as vault_text;
use crate::i18n::catalog::jump as text;
use crate::layout::TabColor;

const EMPTY_QUERY_RECENT_TAB_CAP: usize = 6;
const EMPTY_QUERY_WORKTREE_CAP: usize = 5;
const VISIBLE_ROWS: usize = 8;
const EXPAND_PAGE_ROWS: usize = 50;
const ROW_HEIGHT: f32 = 28.;

/// 팔레트 한 줄(열린 세션 또는 빠른 열기 파일). `label`의 소문자 글자를 미리 펼쳐 둬 키 입력마다 할당하지 않는다.
#[expect(
    clippy::struct_excessive_bools,
    reason = "UI row model carries independent display flags (needs_you, unread, current tab/worktree, file)"
)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub id: SessionId,
    pub host: HostId,
    pub cwd: String,
    pub worktree_path: String,
    pub label: String,
    pub needs_you: bool,
    pub title: String,
    pub agent: String,
    pub state: Option<AgentState>,
    pub unread: bool,
    pub age: String,
    pub is_current_tab: bool,
    pub is_current_worktree: bool,
    pub host_label: String,
    pub repo_name: String,
    pub worktree_name: String,
    pub is_file: bool,
    chars: Vec<char>,
    filename_chars: Vec<char>,
}

impl Item {
    pub fn new(id: SessionId, label: String, needs_you: bool) -> Self {
        let agent = label
            .split_whitespace()
            .next()
            .filter(|w| {
                matches!(
                    *w,
                    "claude"
                        | "codex"
                        | "agy"
                        | "antigravity"
                        | "gemini"
                        | "cursor"
                        | "cursor-agent"
                        | "opencode"
                        | "opencode2"
                        | "pi"
                )
            })
            .unwrap_or_default()
            .to_owned();
        let filename_chars = lower_chars(
            Path::new(&label)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&label),
        );
        let chars = lower_chars(&label);
        Self {
            id,
            host: HostId::Local,
            cwd: String::new(),
            worktree_path: String::new(),
            title: label.clone(),
            label,
            needs_you,
            agent,
            state: None,
            unread: false,
            age: String::new(),
            is_current_tab: false,
            is_current_worktree: false,
            host_label: String::new(),
            repo_name: String::new(),
            worktree_name: String::new(),
            is_file: false,
            chars,
            filename_chars,
        }
    }

    pub fn rebuild_search_chars(&mut self) {
        self.filename_chars = lower_chars(
            Path::new(&self.label)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&self.label),
        );
        let combined = format!(
            "{} {} {} {} {} {} {} {} {} {}",
            self.label,
            self.title,
            self.agent,
            self.repo_name,
            self.worktree_name,
            self.id.0,
            self.host_label,
            self.host.as_key(),
            self.cwd,
            self.worktree_path
        );
        self.chars = lower_chars(&combined);
    }
}

/// 최근 작업 공간(워크트리·폴더) 한 줄.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeItem {
    pub path: PathBuf,
    pub host: HostId,
    pub session_id: Option<SessionId>,
    pub name: String,
    pub branch: String,
    pub repo_name: String,
    pub host_label: String,
    pub age: String,
    pub state: Option<AgentState>,
    pub unread: bool,
    pub is_main: bool,
    pub is_current: bool,
    chars: Vec<char>,
}

impl WorktreeItem {
    #[expect(
        clippy::too_many_arguments,
        reason = "WorktreeItem constructor initializes all display fields directly"
    )]
    #[must_use]
    pub fn new(
        path: PathBuf,
        session_id: Option<SessionId>,
        name: String,
        branch: String,
        repo_name: String,
        host_label: String,
        age: String,
        state: Option<AgentState>,
        unread: bool,
        is_main: bool,
        is_current: bool,
    ) -> Self {
        let combined = format!(
            "{name} {branch} {repo_name} {host_label} {}",
            path.display()
        );
        let chars = lower_chars(&combined);
        Self {
            path,
            host: HostId::Local,
            session_id,
            name,
            branch,
            repo_name,
            host_label,
            age,
            state,
            unread,
            is_main,
            is_current,
            chars,
        }
    }
}

/// Jump 팔레트의 워크트리 한 줄(OWE-865): 세션이 열린 워크트리(열기)와
/// 아직 세션이 없는 워크트리·폴더(새 세션 만들기)를 함께 검색한다.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeEntry {
    pub path: PathBuf,
    pub label: String,
    pub detail: Option<String>,
    pub session: Option<SessionId>,
    chars: Vec<char>,
}

impl WorktreeEntry {
    pub fn new(
        path: PathBuf,
        label: String,
        detail: Option<String>,
        session: Option<SessionId>,
    ) -> Self {
        let chars = lower_chars(&format!("{label} {}", path.display()));
        Self {
            path,
            label,
            detail,
            session,
            chars,
        }
    }
}

impl From<WorktreeEntry> for WorktreeItem {
    fn from(entry: WorktreeEntry) -> Self {
        Self::new(
            entry.path,
            entry.session,
            entry.label,
            String::new(),
            entry.detail.unwrap_or_default(),
            String::new(),
            String::new(),
            None,
            false,
            false,
            false,
        )
    }
}

/// 나노초 타임스탬프 차이를 Orca `formatPaletteSessionAge` 규칙(`1분 미만`, `14분`, `1시간`, `2일`)으로 포맷한다.
#[must_use]
pub fn format_age_ns(since_unix_ns: u64, now_unix_ns: u64) -> String {
    if since_unix_ns == 0 || now_unix_ns == 0 {
        return String::new();
    }
    format_elapsed_secs(now_unix_ns.saturating_sub(since_unix_ns) / 1_000_000_000)
}

/// 초 단위 수정 시각을 상대 시간 문자열로 포맷한다.
#[must_use]
pub fn format_age_secs(modified_secs: u64, now_secs: u64) -> String {
    if modified_secs == 0 || now_secs == 0 {
        return String::new();
    }
    format_elapsed_secs(now_secs.saturating_sub(modified_secs))
}

fn format_elapsed_secs(secs: u64) -> String {
    if secs < 60 {
        text::AGE_UNDER_MIN.get().to_owned()
    } else if secs < 3600 {
        text::AGE_MIN.format(&[("n", &(secs / 60).to_string())])
    } else if secs < 48 * 3600 {
        text::AGE_HOUR.format(&[("n", &(secs / 3600).to_string())])
    } else {
        text::AGE_DAY.format(&[("n", &(secs / 86_400).to_string())])
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn repo_badge_color(repo_name: &str) -> Hsla {
    const COLORS: [TabColor; 8] = [
        TabColor::Teal,
        TabColor::Blue,
        TabColor::Red,
        TabColor::Purple,
        TabColor::Green,
        TabColor::Orange,
        TabColor::Pink,
        TabColor::Yellow,
    ];
    let hash = repo_name.bytes().fold(0usize, |acc, b| {
        acc.wrapping_mul(31).wrapping_add(usize::from(b))
    });
    crate::ui::tab_tag_color(COLORS[hash % COLORS.len()])
}

fn cwd_repo_and_worktree(cwd: &str) -> (String, String) {
    let mut trimmed = cwd.trim();
    while let Some(stripped) = trimmed.strip_suffix(['/', '\\']) {
        // Preserve Windows drive roots like `C:\` and POSIX `/`.
        let bytes = trimmed.as_bytes();
        if trimmed.len() <= 1 || (trimmed.len() == 3 && bytes[1] == b':') {
            break;
        }
        trimmed = stripped;
    }
    if trimmed.is_empty() || trimmed == "/" {
        return (String::new(), String::new());
    }
    let bytes = trimmed.as_bytes();
    if trimmed.len() == 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return (String::new(), String::new());
    }
    let segments: Vec<&str> = trimmed
        .split(['/', '\\'])
        .filter(|seg| !seg.is_empty())
        .collect();
    let Some(&leaf) = segments.last() else {
        return (String::new(), String::new());
    };
    let is_drive_prefix = |s: &str| {
        let b = s.as_bytes();
        b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
    };
    if is_drive_prefix(leaf) {
        return (String::new(), String::new());
    }
    let parent = segments
        .len()
        .checked_sub(2)
        .and_then(|idx| segments.get(idx).copied())
        .filter(|p| {
            !p.is_empty()
                && !is_drive_prefix(p)
                && !matches!(
                    *p,
                    "Users" | "home" | "tmp" | "var" | "private" | "Documents" | "wProject"
                )
        });
    if let Some(repo) = parent {
        (repo.to_owned(), leaf.to_owned())
    } else {
        (leaf.to_owned(), String::new())
    }
}

const HANGUL_BASE: u32 = 0xAC00;
const INITIALS: [char; 19] = [
    'ㄱ', 'ㄲ', 'ㄴ', 'ㄷ', 'ㄸ', 'ㄹ', 'ㅁ', 'ㅂ', 'ㅃ', 'ㅅ', 'ㅆ', 'ㅇ', 'ㅈ', 'ㅉ', 'ㅊ', 'ㅋ',
    'ㅌ', 'ㅍ', 'ㅎ',
];

/// 한글 음절의 `0xAC00`부터의 오프셋(초성 × 588 + 중성 × 28 + 종성).
fn syllable(c: char) -> Option<u32> {
    u32::from(c)
        .checked_sub(HANGUL_BASE)
        .filter(|&s| s < 11_172)
}

/// 검색어 글자 `q`가 `c`에 맞는가. 조합 중 글자를 위해 받침 없는 음절은 같은 초성·중성 음절(받침 무관)에,
/// 자음(ㄱ~ㅎ)은 그 초성의 음절에 맞는다(초성 검색 겸용).
// ponytail: 받침이 다음 음절로 넘어가는 순간("한" → "하나")은 한 타 동안 놓친다. 불편하면 자모 분해 비교로.
fn char_matches(q: char, c: char) -> bool {
    if q == c {
        return true;
    }
    let Some(s) = syllable(c) else {
        return false;
    };
    if let Some(qs) = syllable(q) {
        return qs % 28 == 0 && qs / 28 == s / 28;
    }
    INITIALS
        .iter()
        .position(|&i| i == q)
        .and_then(|i| u32::try_from(i).ok())
        .is_some_and(|i| i == s / 588)
}

/// `query`가 `text`의 부분 수열이면 점수(연속 일치·단어 시작에 가점), 아니면 `None`.
// ponytail: 왼쪽부터 탐욕 일치라 뒤쪽의 더 좋은 연속 일치를 놓칠 수 있다. 순위 불만이 나오면 DP(fzf v2식)로.
fn score(query: &[char], text: &[char]) -> Option<u32> {
    let mut total = 0;
    let mut from = 0;
    let mut prev = None;
    for &q in query {
        let i = from + text.get(from..)?.iter().position(|&c| char_matches(q, c))?;
        total += 1;
        if prev.is_some_and(|p: usize| p + 1 == i) {
            total += 4;
        }
        if i.checked_sub(1)
            .and_then(|j| text.get(j))
            .is_none_or(|c| !c.is_alphanumeric())
        {
            total += 2;
        }
        prev = Some(i);
        from = i + 1;
    }
    Some(total)
}

/// 일치하는 항목의 인덱스. 점수 높은 순, 같으면 `boost`가 참인 항목 먼저, 그다음 원래 순서. 공백은 무시한다.
fn rank<'a>(
    all: impl Iterator<Item = (usize, &'a [char], bool)> + Clone,
    query: &[char],
) -> Vec<usize> {
    // 빈 검색은 점수 정렬 없이 원래 순서·우선순위만 보존한다.
    if query.is_empty() {
        return all
            .clone()
            .filter(|(_, _, boost)| *boost)
            .chain(all.filter(|(_, _, boost)| !*boost))
            .map(|(i, _, _)| i)
            .collect();
    }
    let mut hits: Vec<_> = all
        .filter_map(|(i, text, boost)| score(query, text).map(|s| (Reverse(s), !boost, i)))
        .collect();
    hits.sort_unstable();
    hits.into_iter().map(|(_, _, i)| i).collect()
}

fn query_chars(query: &str, files: bool) -> Vec<char> {
    let mut out = Vec::with_capacity(query.len());
    push_normalized_chars(query.trim(), |ch| {
        if files || !ch.is_whitespace() {
            out.push(ch);
        }
    });
    out
}

/// 일치하는 항목의 인덱스. 점수 높은 순, 같으면 입력 대기 세션 먼저, 그다음 원래 순서. 공백은 무시한다.
pub fn search(items: &[Item], query: &str) -> Vec<usize> {
    search_controlled(items, query, &std::sync::atomic::AtomicBool::new(false))
}

struct ItemSearchCancel(std::sync::Arc<std::sync::atomic::AtomicBool>);
impl Drop for ItemSearchCancel {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

fn search_controlled(
    items: &[Item],
    query: &str,
    cancel: &std::sync::atomic::AtomicBool,
) -> Vec<usize> {
    let files = items.iter().any(|item| item.is_file);
    search_items(items, &query_chars(query, files), files, None, cancel)
}

fn search_items(
    items: &[Item],
    query: &[char],
    files: bool,
    project: Option<&str>,
    cancel: &std::sync::atomic::AtomicBool,
) -> Vec<usize> {
    let eligible =
        |item: &Item| project.is_none_or(|p| item.repo_name == p || item.worktree_name == p);
    if query.is_empty() {
        return rank(
            items
                .iter()
                .enumerate()
                .filter(|(_, item)| eligible(item))
                .map(|(i, item)| (i, item.chars.as_slice(), !files && item.needs_you)),
            query,
        );
    }
    let mut hits = Vec::new();
    for (index, item) in items.iter().enumerate() {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Vec::new();
        }
        if !eligible(item) {
            continue;
        }
        if let Some(path_score) = score(query, &item.chars) {
            let bonus = if files {
                score(query, &item.filename_chars).map_or(0, |s| s + 100)
            } else {
                0
            };
            hits.push((Reverse(path_score + bonus), files || !item.needs_you, index));
        }
    }
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Vec::new();
    }
    hits.sort_unstable();
    hits.into_iter().map(|(_, _, index)| index).collect()
}

fn lower_chars(text: &str) -> Vec<char> {
    normalize_search_chars(text)
}

/// macOS APFS/HFS+ NFD 한글 자모(`L` `0x1100..=0x1112`, `V` `0x1161..=0x1175`, 선택 `T` `0x11A8..=0x11C2`)를
/// 완성형 음절(`0xAC00..=0xD7A3`)로 합성하고 유니코드 소문자 폴딩을 적용한다.
pub(crate) fn normalize_search_chars(text: &str) -> Vec<char> {
    let mut out = Vec::with_capacity(text.len());
    push_normalized_chars(text, |ch| out.push(ch));
    out
}

pub fn normalize_search_str(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    push_normalized_chars(text, |ch| out.push(ch));
    out
}

pub(crate) fn normalize_search_chars_with_ranges(
    text: &str,
) -> Vec<(char, std::ops::Range<usize>)> {
    let mut out = Vec::with_capacity(text.len());
    push_normalized_chars_with_ranges(text, |ch, range| out.push((ch, range)));
    out
}

fn push_normalized_chars(text: &str, mut push: impl FnMut(char)) {
    push_normalized_chars_with_ranges(text, |ch, _| push(ch));
}

fn push_normalized_chars_with_ranges(
    text: &str,
    mut push: impl FnMut(char, std::ops::Range<usize>),
) {
    let mut chars = text.chars().enumerate().peekable();
    while let Some((start, ch)) = chars.next() {
        let mut end = start + 1;
        if ch.is_ascii() {
            push(ch.to_ascii_lowercase(), start..end);
            continue;
        }
        let code = u32::from(ch);
        if (0x1100..=0x1112).contains(&code)
            && let Some(&(v_idx, next_v)) = chars.peek()
            && (0x1161..=0x1175).contains(&u32::from(next_v))
        {
            chars.next();
            end = v_idx + 1;
            let l = code - 0x1100;
            let v = u32::from(next_v) - 0x1161;
            let t = chars
                .peek()
                .copied()
                .filter(|&(_, ch_t)| (0x11A8..=0x11C2).contains(&u32::from(ch_t)))
                .map_or(0, |(t_idx, ch_t)| {
                    chars.next();
                    end = t_idx + 1;
                    u32::from(ch_t) - 0x11A7
                });
            if let Some(composed) = char::from_u32(0xAC00 + l * 588 + v * 28 + t) {
                push(composed, start..end);
                continue;
            }
        } else if (0xAC00..0xAC00 + 11_172).contains(&code)
            && (code - 0xAC00) % 28 == 0
            && let Some(&(t_idx, next_t)) = chars.peek()
            && (0x11A8..=0x11C2).contains(&u32::from(next_t))
        {
            chars.next();
            end = t_idx + 1;
            if let Some(composed) = char::from_u32(code + (u32::from(next_t) - 0x11A7)) {
                push(composed, start..end);
                continue;
            }
        }
        for lower in ch.to_lowercase() {
            push(lower, start..end);
        }
    }
}

/// 워크트리 목록에서 `query`와 일치하는 인덱스(점수 높은 순, 원래 순서는 유지).
pub fn worktree_search(entries: &[WorktreeEntry], query: &str) -> Vec<usize> {
    rank(
        entries
            .iter()
            .enumerate()
            .map(|(i, entry)| (i, entry.chars.as_slice(), false)),
        &query_chars(query, false),
    )
}

fn search_worktrees(
    items: &[WorktreeItem],
    query: &[char],
    project_filter: Option<&str>,
) -> Vec<usize> {
    rank(
        items
            .iter()
            .enumerate()
            .filter(|(_, wt)| project_filter.is_none_or(|p| wt.repo_name == p))
            .map(|(i, wt)| (i, wt.chars.as_slice(), wt.is_current)),
        query,
    )
}

/// 팔레트에서 바로 실행하는 빠른 액션(OWE-865). `QuickCommand`는 설정의
/// `quick_commands` 목록 인덱스를 가리킨다(팔레트가 닫히면 무효).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionKind {
    NewWorktree,
    NewTab,
    SplitRight,
    SplitDown,
    OpenSettings,
    ToggleSidebar,
    ToggleExplorer,
    ToggleSearch,
    ToggleChatView,
    ImportTerminalThemes,
    OpenChecks,
    OpenDisk,
    OpenAutomations,
    OpenMobile,
    EditQuickCommands,
    QuickCommand(usize),
    PluginCommand(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionEntry {
    pub kind: ActionKind,
    pub label: String,
    chars: Vec<char>,
}

impl ActionEntry {
    pub fn new(kind: ActionKind, label: String) -> Self {
        let chars = lower_chars(&label);
        Self { kind, label, chars }
    }
}

/// 빠른 액션 목록에서 `query`와 일치하는 인덱스(점수 높은 순, 원래 순서는 유지).
pub fn action_search(actions: &[ActionEntry], query: &str) -> Vec<usize> {
    rank(
        actions
            .iter()
            .enumerate()
            .map(|(i, action)| (i, action.chars.as_slice(), false)),
        &query_chars(query, false),
    )
}

/// 팔레트 진입점별 섹션 순서(OWE-865): ⌘J는 세션부터, ⇧⌘P는 액션부터 보여준다.
/// OWE-862: ⌘P 파일 열기는 세션 목록만 쓰고 파일용 빈 문구·플레이스홀더를 쓴다.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Jump,
    Commands,
    Files,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Sessions,
    Vault,
    Worktrees,
    Actions,
    QuickCommands,
}

impl Mode {
    fn sections(self) -> [Section; 5] {
        match self {
            Mode::Jump | Mode::Files => [
                Section::Sessions,
                Section::Vault,
                Section::Worktrees,
                Section::Actions,
                Section::QuickCommands,
            ],
            Mode::Commands => [
                Section::Actions,
                Section::QuickCommands,
                Section::Sessions,
                Section::Vault,
                Section::Worktrees,
            ],
        }
    }

    fn placeholder(self) -> &'static str {
        match self {
            Mode::Jump => text::PLACEHOLDER.get(),
            Mode::Commands => text::PLACEHOLDER_COMMANDS.get(),
            Mode::Files => text::PLACEHOLDER_FILES.get(),
        }
    }

    fn empty_text(self) -> &'static str {
        match self {
            Mode::Files => text::EMPTY_FILES.get(),
            Mode::Jump | Mode::Commands => text::EMPTY.get(),
        }
    }
}

fn filter_vault(
    hits: &[VaultHit],
    query: &str,
    scope: VaultScope,
    agent_filter: Option<VaultAgent>,
    project_filter: Option<&str>,
    workspace_path: Option<&str>,
    project_paths: &[String],
) -> Vec<usize> {
    if hits.is_empty() {
        return Vec::new();
    }
    let active_paths: Vec<String> = match scope {
        VaultScope::All => Vec::new(),
        VaultScope::Project => {
            if project_paths.is_empty() {
                workspace_path.into_iter().map(str::to_owned).collect()
            } else {
                project_paths.to_vec()
            }
        }
        VaultScope::Workspace => workspace_path.into_iter().map(str::to_owned).collect(),
    };
    let terms: Vec<String> = query
        .split_whitespace()
        .filter(|tok| {
            !tok.starts_with("agent:") && !tok.starts_with("path:") && !tok.starts_with("repo:")
        })
        .map(normalize_search_str)
        .collect();
    hits.iter()
        .enumerate()
        .filter(|(_, hit)| agent_filter.is_none_or(|a| hit.agent == a))
        .filter(|(_, hit)| {
            project_filter.is_none_or(|proj| {
                let (repo, wt) = cwd_repo_and_worktree(&hit.cwd);
                repo == proj || wt == proj
            })
        })
        .filter(|(_, hit)| {
            if active_paths.is_empty() {
                return true;
            }
            active_paths
                .iter()
                .any(|p| krill_proto::agent_history::path_inside_or_equal(&hit.cwd, p))
        })
        .filter(|(_, hit)| {
            if terms.is_empty() {
                return true;
            }
            let hay = format!(
                "{} {} {} {} {}",
                normalize_search_str(&hit.title),
                normalize_search_str(&hit.summary),
                normalize_search_str(&hit.snippet),
                normalize_search_str(&hit.cwd),
                normalize_search_str(&hit.id)
            );
            terms.iter().all(|t| hay.contains(t))
        })
        .map(|(i, _)| i)
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Confirm(SessionId),
    ConfirmOn(HostId, SessionId),
    /// 세션 없는 `worktrees` 목록 인덱스: 새 세션을 만든다.
    /// (세션이 있는 항목은 [`Event::Confirm`]으로 나간다.)
    OpenWorktree(usize),
    /// 빠른 액션 실행(빠른 명령은 설정 목록 인덱스).
    Action(ActionKind),
    ResumeVault {
        target: VaultTarget,
        context: Option<(HostId, u64)>,
    },
    Dismiss,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ItemSelection {
    Session(HostId, SessionId),
    File {
        path: String,
        root: Option<String>,
        host: String,
    },
}

#[cfg(test)]
type SessionSearchCall = std::sync::Arc<
    dyn Fn(
            &str,
            Option<String>,
            Option<String>,
            Option<u16>,
        ) -> Result<Vec<SessionSearchHit>, String>
        + Send
        + Sync,
>;

pub struct Palette {
    language: crate::i18n::Language,
    mode: Mode,
    /// 입력칸에 지금 들어 있는 플레이스홀더의 모드(언어·모드 변경 때 다시 맞춘다).
    placeholder_mode: Mode,
    items: std::sync::Arc<Vec<Item>>,
    item_task: Option<gpui::Task<()>>,
    item_cancel: Option<ItemSearchCancel>,
    item_generation: u64,
    pending_item_selection: Option<(u64, ItemSelection)>,
    selection_epoch: u64,
    matches: Vec<usize>,
    worktrees: Vec<WorktreeItem>,
    worktree_matches: Vec<usize>,
    actions: Vec<ActionEntry>,
    action_matches: Vec<usize>,
    quick_commands: Vec<crate::commands::QuickCommand>,
    quick_chars: Vec<Vec<char>>,
    quick_matches: Vec<usize>,
    base_vault_hits: Vec<VaultHit>,
    vault_hits: Vec<VaultHit>,
    vault_matches: Vec<usize>,
    session_search_hits: Vec<SessionSearchHit>,
    session_search_task: Option<gpui::Task<()>>,
    session_search_generation: u64,
    session_search_enabled: bool,
    #[cfg(test)]
    session_search_call: Option<SessionSearchCall>,
    projects: Vec<String>,
    scope: VaultScope,
    agent_filter: Option<VaultAgent>,
    project_filter: Option<String>,
    workspace_path: Option<String>,
    project_paths: Vec<String>,
    chat_expanded_limit: usize,
    worktree_expanded_limit: usize,
    filter_open: bool,
    selected: usize,
    query: String,
    input: Entity<InputState>,
    scroll: ScrollHandle,
    quick_scroll: ScrollHandle,
    history: Option<Entity<crate::agent_history::Panel>>,
    history_context: Option<(HostId, u64)>,
    history_sub: Option<Subscription>,
    _observe: Subscription,
}

impl EventEmitter<Event> for Palette {}

impl std::fmt::Debug for Palette {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Palette")
            .field("items", &self.items.len())
            .field("matches", &self.matches.len())
            .field("vault_hits", &self.vault_hits.len())
            .field("worktrees", &self.worktrees.len())
            .field("selected", &self.selected)
            .finish_non_exhaustive()
    }
}

impl Palette {
    pub fn new(items: Vec<Item>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(text::PLACEHOLDER.get()));
        // 조합 중 글자도 값에 들어 있다. 커서 깜박임 같은 알림은 값이 같아 건너뛴다.
        let observe = cx.observe(&input, |p, input, cx| {
            let value = input.read(cx).value();
            if *value != p.query {
                p.query = value.to_string();
                p.chat_expanded_limit = 0;
                p.worktree_expanded_limit = 0;
                p.recompute_all_matches(cx);
                p.selected = 0;
                p.scroll_to_top();
                if let Some(history) = p.history.clone() {
                    let query = p.query.clone();
                    history.update(cx, |h, cx| {
                        h.set_query(query, cx);
                        if !h.is_open() {
                            h.search_vault(cx);
                        }
                    });
                }
                p.schedule_session_search(cx);
                cx.notify();
            }
        });
        let mut this = Self {
            language: crate::i18n::language(),
            mode: Mode::Jump,
            placeholder_mode: Mode::Jump,
            matches: search(&items, ""),
            worktrees: Vec::new(),
            worktree_matches: Vec::new(),
            actions: Vec::new(),
            action_matches: Vec::new(),
            quick_commands: Vec::new(),
            quick_chars: Vec::new(),
            quick_matches: Vec::new(),
            items: std::sync::Arc::new(items),
            item_task: None,
            item_cancel: None,
            item_generation: 0,
            pending_item_selection: None,
            selection_epoch: 0,
            base_vault_hits: Vec::new(),
            vault_hits: Vec::new(),
            vault_matches: Vec::new(),
            session_search_hits: Vec::new(),
            session_search_task: None,
            session_search_generation: 0,
            session_search_enabled: false,
            #[cfg(test)]
            session_search_call: None,
            projects: Vec::new(),
            scope: VaultScope::All,
            agent_filter: None,
            project_filter: None,
            workspace_path: None,
            project_paths: Vec::new(),
            chat_expanded_limit: 0,
            worktree_expanded_limit: 0,
            filter_open: false,
            selected: 0,
            query: String::new(),
            input,
            scroll: ScrollHandle::new(),
            quick_scroll: ScrollHandle::new(),
            history: None,
            history_context: None,
            history_sub: None,
            _observe: observe,
        };
        this.rebuild_projects();
        this
    }

    pub fn connect_history(
        &mut self,
        history: &Entity<crate::agent_history::Panel>,
        cx: &mut Context<Self>,
    ) {
        let initial_hits = history.read(cx).loaded_hits();
        let initial_context = history.read(cx).context();
        self.history_context = Some(initial_context.clone());
        self.set_session_search_enabled(initial_context.0.is_local());
        if !initial_hits.is_empty() {
            self.base_vault_hits = initial_hits;
            self.refresh_merged_vault_hits(cx);
        }
        let sub = cx.observe(history, |this, history, cx| {
            let hits = history.read(cx).loaded_hits();
            let next_context = history.read(cx).context();
            this.sync_history_context(next_context, hits, cx);
        });
        self.history = Some(history.clone());
        self.history_sub = Some(sub);
        let query = self.query.clone();
        let scope = self.scope;
        let agent_filter = self.agent_filter;
        history.update(cx, |h, cx| {
            h.set_query(query, cx);
            h.set_scope(scope, cx);
            h.set_agent_filter(agent_filter, cx);
            if !h.is_open() {
                h.scan(cx);
            }
        });
    }

    fn sync_history_context(
        &mut self,
        next_context: (HostId, u64),
        hits: Vec<VaultHit>,
        cx: &mut Context<Self>,
    ) {
        let context_changed = self.history_context.as_ref() != Some(&next_context);
        let host_is_local = next_context.0.is_local();
        self.history_context = Some(next_context);
        if context_changed {
            self.session_search_enabled = host_is_local;
            self.session_search_generation = self.session_search_generation.wrapping_add(1);
            self.session_search_task = None;
            let had_session_hits = !self.session_search_hits.is_empty();
            self.session_search_hits.clear();
            if had_session_hits || self.base_vault_hits != hits {
                self.set_vault_hits(hits, cx);
            }
            if host_is_local && self.mode == Mode::Jump {
                self.schedule_session_search(cx);
            }
            return;
        }
        if !host_is_local && (self.session_search_enabled || !self.session_search_hits.is_empty()) {
            self.set_session_search_enabled(false);
            self.set_vault_hits(hits, cx);
            return;
        }
        if self.base_vault_hits != hits {
            self.set_vault_hits(hits, cx);
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    pub(crate) fn input_is_composing(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        entity_input_is_composing(&self.input, window, cx)
    }

    /// 지금 보이는 순서의 일치 항목.
    pub fn matches(&self) -> impl Iterator<Item = &Item> {
        self.matches.iter().filter_map(|&i| self.items.get(i))
    }

    /// 지금 필터에 일치하는 AI Vault 항목.
    pub fn vault_matches(&self) -> impl Iterator<Item = &VaultHit> {
        self.vault_matches
            .iter()
            .filter_map(|&i| self.vault_hits.get(i))
    }

    /// 지금 필터에 일치하는 작업 공간 항목.
    pub fn worktree_matches(&self) -> impl Iterator<Item = &WorktreeItem> {
        self.worktree_matches
            .iter()
            .filter_map(|&i| self.worktrees.get(i))
    }

    #[must_use]
    pub fn vault_hit(&self, index: usize) -> Option<&VaultHit> {
        self.vault_hits.get(index)
    }

    #[must_use]
    pub fn vault_event(&self, index: usize) -> Option<Event> {
        self.vault_hit(index).map(|hit| Event::ResumeVault {
            target: hit.target(),
            context: self.history_context.clone(),
        })
    }

    #[must_use]
    pub fn worktree_entry(&self, index: usize) -> Option<&WorktreeItem> {
        self.worktrees.get(index)
    }

    #[must_use]
    pub fn selected(&self) -> usize {
        self.selected
    }

    fn refresh_merged_vault_hits(&mut self, cx: &mut Context<Self>) {
        let allow_local_session_hits = self.session_search_enabled
            && self
                .history_context
                .as_ref()
                .is_none_or(|(host, _)| host.is_local());
        if !allow_local_session_hits || self.session_search_hits.is_empty() {
            self.vault_hits.clone_from(&self.base_vault_hits);
        } else {
            self.vault_hits =
                merge_session_search_into_vault(&self.base_vault_hits, &self.session_search_hits);
        }
        self.rebuild_projects();
        self.recompute_all_matches(cx);
        cx.notify();
    }

    pub fn set_vault_hits(&mut self, hits: Vec<VaultHit>, cx: &mut Context<Self>) {
        self.base_vault_hits = hits;
        self.refresh_merged_vault_hits(cx);
    }

    /// Enables or disables non-blocking daemon full-text session search (`Request::SearchSessions`)
    /// while querying in the Jump palette.
    pub fn set_session_search_enabled(&mut self, enabled: bool) {
        self.session_search_enabled = enabled;
        if !enabled {
            self.session_search_generation = self.session_search_generation.wrapping_add(1);
            self.session_search_task = None;
            self.session_search_hits.clear();
            self.vault_hits.clone_from(&self.base_vault_hits);
            self.rebuild_projects();
            if self.vault_hits.is_empty() {
                self.vault_matches.clear();
            } else {
                self.vault_matches = filter_vault(
                    &self.vault_hits,
                    &self.query,
                    self.scope,
                    self.agent_filter,
                    self.project_filter.as_deref(),
                    self.workspace_path.as_deref(),
                    &self.project_paths,
                );
            }
            self.clamp_selected();
        }
    }

    /// Returns the latest full-text past-session search hits delivered for the active Jump query.
    #[must_use]
    pub fn session_search_hits(&self) -> &[SessionSearchHit] {
        &self.session_search_hits
    }

    /// Merges full-text past-session search hits into the Jump palette's past-session matches.
    pub fn set_session_search_hits(&mut self, hits: Vec<SessionSearchHit>, cx: &mut Context<Self>) {
        if !self.session_search_enabled
            || self
                .history_context
                .as_ref()
                .is_some_and(|(host, _)| host.is_remote())
        {
            if !self.session_search_hits.is_empty() {
                self.session_search_hits.clear();
                self.refresh_merged_vault_hits(cx);
            }
            return;
        }
        self.session_search_hits = hits;
        self.refresh_merged_vault_hits(cx);
    }

    fn schedule_session_search(&mut self, cx: &mut Context<Self>) {
        self.session_search_generation = self.session_search_generation.wrapping_add(1);
        self.session_search_task = None;
        if !self.session_search_enabled
            || self.mode != Mode::Jump
            || self
                .history_context
                .as_ref()
                .is_some_and(|(host, _)| host.is_remote())
        {
            if !self.session_search_hits.is_empty() {
                self.session_search_hits.clear();
                self.refresh_merged_vault_hits(cx);
            }
            return;
        }
        let query = self.query.trim().to_owned();
        if query.chars().count() < 2 {
            if !self.session_search_hits.is_empty() {
                self.session_search_hits.clear();
                self.refresh_merged_vault_hits(cx);
            }
            return;
        }
        let generation = self.session_search_generation;
        let agent = self.agent_filter.map(|a| a.profile().to_owned());
        let cwd = match self.scope {
            VaultScope::All => None,
            VaultScope::Workspace => self.workspace_path.clone(),
            VaultScope::Project => match self.project_paths.as_slice() {
                [] => self.workspace_path.clone(),
                [single] => Some(single.clone()),
                _ => None,
            },
        };
        let project_paths_filter =
            if self.scope == VaultScope::Project && self.project_paths.len() > 1 {
                Some(self.project_paths.clone())
            } else {
                None
            };
        #[cfg(test)]
        let search_call = self.session_search_call.clone();
        self.session_search_task = Some(cx.spawn(async move |this, cx| {
            #[cfg(not(test))]
            {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(120))
                    .await;
                let still_current = this
                    .update(cx, |this, _| this.session_search_generation == generation)
                    .unwrap_or(false);
                if !still_current {
                    return;
                }
            }
            let result = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    if let Some(call) = search_call {
                        return call(&query, agent, cwd, Some(20));
                    }
                    query_daemon_session_search(&query, agent, cwd, Some(20))
                })
                .await;
            if let Ok(mut hits) = result {
                if let Some(paths) = project_paths_filter {
                    hits.retain(|hit| {
                        paths
                            .iter()
                            .any(|p| krill_proto::agent_history::path_inside_or_equal(&hit.cwd, p))
                    });
                }
                this.update(cx, |this, cx| {
                    if this.session_search_generation == generation {
                        this.set_session_search_hits(hits, cx);
                    }
                })
                .ok();
            }
        }));
    }

    pub fn set_worktrees<I, T>(&mut self, worktrees: I, cx: &mut Context<Self>)
    where
        I: IntoIterator<Item = T>,
        T: Into<WorktreeItem>,
    {
        let worktrees = worktrees.into_iter().map(Into::into).collect::<Vec<_>>();
        if self.worktrees == worktrees {
            return;
        }
        self.worktrees = worktrees;
        self.rebuild_projects();
        self.recompute_all_matches(cx);
        cx.notify();
    }

    pub fn set_actions(&mut self, actions: Vec<ActionEntry>, cx: &mut Context<Self>) {
        self.actions = actions;
        self.recompute_all_matches(cx);
        cx.notify();
    }

    pub fn set_quick_commands(
        &mut self,
        quick_commands: Vec<crate::commands::QuickCommand>,
        cx: &mut Context<Self>,
    ) {
        self.quick_chars = quick_commands
            .iter()
            .map(|c| lower_chars(&format!("{} {}", c.name, c.text)))
            .collect();
        self.quick_commands = quick_commands;
        self.recompute_all_matches(cx);
        cx.notify();
    }

    pub fn set_scope(&mut self, scope: VaultScope, cx: &mut Context<Self>) {
        if self.scope != scope {
            self.scope = scope;
            self.recompute_all_matches(cx);
            if let Some(history) = self.history.clone() {
                history.update(cx, |h, cx| {
                    h.set_scope(scope, cx);
                    if !h.is_open() {
                        h.search_vault(cx);
                    }
                });
            }
            self.schedule_session_search(cx);
            cx.notify();
        }
    }

    pub fn set_agent_filter(&mut self, agent: Option<VaultAgent>, cx: &mut Context<Self>) {
        if self.agent_filter != agent {
            self.agent_filter = agent;
            self.recompute_all_matches(cx);
            if let Some(history) = self.history.clone() {
                history.update(cx, |h, cx| {
                    h.set_agent_filter(agent, cx);
                    if !h.is_open() {
                        h.search_vault(cx);
                    }
                });
            }
            self.schedule_session_search(cx);
            cx.notify();
        }
    }

    pub fn set_project_filter(&mut self, project: Option<String>, cx: &mut Context<Self>) {
        if self.project_filter != project {
            self.project_filter = project;
            self.recompute_all_matches(cx);
            cx.notify();
        }
    }

    pub fn clear_all_filters(&mut self, cx: &mut Context<Self>) {
        self.project_filter = None;
        self.set_scope(VaultScope::All, cx);
        self.set_agent_filter(None, cx);
        self.recompute_all_matches(cx);
        cx.notify();
    }

    pub fn set_scope_paths(
        &mut self,
        workspace: Option<String>,
        project: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(history) = self.history.clone() {
            let ws = workspace.clone();
            let prj = project.clone();
            history.update(cx, |h, cx| h.update_scope_paths(ws, prj, cx));
        }
        self.workspace_path = workspace;
        self.project_paths = project;
        self.recompute_all_matches(cx);
        if self.scope != VaultScope::All {
            self.schedule_session_search(cx);
        }
        cx.notify();
    }

    pub fn resume_vault_at(&mut self, hit_index: usize, cx: &mut Context<Self>) {
        if let Some(event) = self.vault_event(hit_index) {
            cx.emit(event);
        }
    }

    fn recompute_all_matches(&mut self, cx: &mut Context<Self>) {
        self.recompute_with_selection(None, cx);
    }

    fn recompute_with_selection(&mut self, restore: Option<ItemSelection>, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        let _work = crate::responsiveness::work("jump.project");
        self.item_generation = self.item_generation.wrapping_add(1);
        self.item_task = None;
        self.item_cancel = None;
        let generation = self.item_generation;
        let selection_epoch = self.selection_epoch;
        let background = self.items.len() >= 2_048 && !self.query.trim().is_empty();
        self.pending_item_selection = if background {
            restore.clone().map(|id| (selection_epoch, id))
        } else {
            None
        };
        let proj = self.project_filter.as_deref();
        let files = self.mode == Mode::Files;
        let query = query_chars(&self.query, files);
        self.matches = if background {
            Vec::new()
        } else {
            search_items(
                &self.items,
                &query,
                files,
                proj,
                &std::sync::atomic::AtomicBool::new(false),
            )
        };
        if background {
            let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            self.item_cancel = Some(ItemSearchCancel(std::sync::Arc::clone(&cancel)));
            let items = std::sync::Arc::clone(&self.items);
            let query = query.clone();
            let project = self.project_filter.clone();
            let restore = restore.clone();
            self.item_task = Some(cx.spawn(async move |this, cx| {
                let matches = cx
                    .background_executor()
                    .spawn(async move {
                        let _span =
                            tracing::debug_span!("jump.search", items = items.len()).entered();
                        search_items(&items, &query, files, project.as_deref(), &cancel)
                    })
                    .await;
                this.update(cx, |this, cx| {
                    if this.item_generation == generation {
                        this.matches = matches;
                        this.pending_item_selection = None;
                        if this.selection_epoch == selection_epoch {
                            this.restore_item_selection(restore);
                        }
                        this.clamp_selected();
                        cx.notify();
                    }
                })
                .ok();
            }));
        }
        if self.vault_hits.is_empty() {
            self.vault_matches.clear();
        } else {
            self.vault_matches = filter_vault(
                &self.vault_hits,
                &self.query,
                self.scope,
                self.agent_filter,
                proj,
                self.workspace_path.as_deref(),
                &self.project_paths,
            );
        }
        if self.worktrees.is_empty() {
            self.worktree_matches.clear();
        } else {
            self.worktree_matches = search_worktrees(&self.worktrees, &query, proj);
        }
        self.action_matches = rank(
            self.actions
                .iter()
                .enumerate()
                .map(|(i, action)| (i, action.chars.as_slice(), false)),
            &query,
        );
        self.quick_matches = rank(
            self.quick_chars
                .iter()
                .enumerate()
                .map(|(i, chars)| (i, chars.as_slice(), false)),
            &query,
        );
        if !background {
            self.restore_item_selection(restore);
        }
        self.clamp_selected();
    }

    fn item_selection(&self, item: &Item) -> ItemSelection {
        if item.is_file {
            ItemSelection::File {
                path: item.label.clone(),
                root: self.workspace_path.clone(),
                host: item.host_label.clone(),
            }
        } else {
            ItemSelection::Session(item.host.clone(), item.id)
        }
    }

    fn restore_item_selection(&mut self, selected: Option<ItemSelection>) {
        if let Some(selected) = selected {
            self.selected = self.section_base(Section::Sessions)
                + self
                    .matches
                    .iter()
                    .position(|&index| {
                        self.items.get(index).is_some_and(|item| match &selected {
                            ItemSelection::Session(host, id) => {
                                !item.is_file && item.id == *id && item.host == *host
                            }
                            ItemSelection::File { path, root, host } => {
                                item.is_file
                                    && item.label == *path
                                    && self.workspace_path == *root
                                    && item.host_label == *host
                            }
                        })
                    })
                    .unwrap_or(0);
        }
    }

    fn clamp_selected(&mut self) {
        let total = self.row_count();
        if total == 0 {
            self.selected = 0;
        } else if self.selected >= total {
            self.selected = total - 1;
        }
    }

    pub fn set_items(&mut self, items: Vec<Item>, cx: &mut Context<Self>) {
        if *self.items == items {
            return;
        }
        self.replace_items(items, cx);
    }

    /// 수신 스냅샷의 두 섹션을 한 번에 바꾸어 비동기 검색 중에도 선택을 보존한다.
    pub fn set_snapshot(
        &mut self,
        items: Vec<Item>,
        worktrees: Vec<WorktreeItem>,
        cx: &mut Context<Self>,
    ) {
        if *self.items == items && self.worktrees == worktrees {
            return;
        }
        self.worktrees = worktrees;
        self.replace_items(items, cx);
    }

    fn replace_items(&mut self, items: Vec<Item>, cx: &mut Context<Self>) {
        // 절대 행 번호에서 세션 위치만 살린다(Commands 모드에서는 세션이 뒤에 있다).
        let selected = self
            .row_at(self.selected)
            .filter(|(section, _)| *section == Section::Sessions)
            .and_then(|(_, pos)| self.matches.get(pos))
            .and_then(|&i| self.items.get(i))
            .map(|item| self.item_selection(item))
            .or_else(|| {
                self.pending_item_selection
                    .as_ref()
                    .filter(|(epoch, _)| *epoch == self.selection_epoch)
                    .map(|(_, identity)| identity.clone())
            });
        let previous = std::mem::replace(&mut self.items, std::sync::Arc::new(items));
        cx.background_executor()
            .spawn(async move {
                drop(previous);
            })
            .detach();
        self.rebuild_projects();
        self.recompute_with_selection(selected, cx);
        cx.notify();
    }

    pub fn input(&self) -> &Entity<InputState> {
        &self.input
    }

    #[must_use]
    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        if self.mode != mode {
            self.selection_epoch = self.selection_epoch.wrapping_add(1);
            self.pending_item_selection = None;
            self.mode = mode;
            self.chat_expanded_limit = 0;
            self.worktree_expanded_limit = 0;
            self.selected = 0;
            self.recompute_all_matches(cx);
            self.scroll_to_top();
            cx.notify();
        }
    }

    fn vault_host_badge_label(&self) -> String {
        match self.history_context.as_ref().map(|(host, _)| host) {
            Some(host @ HostId::Remote(id)) => self
                .items
                .iter()
                .find(|item| &item.host == host && !item.host_label.is_empty())
                .map(|item| item.host_label.clone())
                .or_else(|| {
                    self.worktrees
                        .iter()
                        .find(|wt| &wt.host == host && !wt.host_label.is_empty())
                        .map(|wt| wt.host_label.clone())
                })
                .unwrap_or_else(|| id.clone()),
            _ => text::LOCAL_MAC.get().to_owned(),
        }
    }

    /// OWE-862: 빈 상태 문구(⌘P 파일 모드와 그 외를 구분한다).
    #[must_use]
    pub fn empty_text(&self) -> &'static str {
        self.mode.empty_text()
    }

    fn scroll_to_top(&self) {
        self.scroll.scroll_to_item(0);
        self.quick_scroll.scroll_to_item(0);
    }

    fn expand_chats(&mut self, cx: &mut Context<Self>) {
        let (_, end, _) = self.chat_window();
        self.chat_expanded_limit = end.saturating_add(EXPAND_PAGE_ROWS);
        cx.notify();
    }

    fn expand_worktrees(&mut self, cx: &mut Context<Self>) {
        let (_, end, _) = self.worktree_window();
        self.worktree_expanded_limit = end.saturating_add(EXPAND_PAGE_ROWS);
        cx.notify();
    }

    fn chat_window(&self) -> (usize, usize, usize) {
        let has_query = !self.query.trim().is_empty();
        let session_base = self.section_base(Section::Sessions);
        let chat_total = self.matches.len() + self.vault_matches.len();
        let in_chat = self.selected >= session_base && self.selected < session_base + chat_total;
        let rel_sel = if in_chat {
            self.selected - session_base
        } else {
            0
        };
        let (start, end) = if self.chat_expanded_limit > 0 {
            let limit = self.chat_expanded_limit.max(VISIBLE_ROWS);
            if chat_total <= limit {
                (0, chat_total)
            } else if rel_sel < limit {
                (0, limit)
            } else {
                let half = limit / 2;
                let s = rel_sel.saturating_sub(half).min(chat_total - limit);
                (s, s + limit)
            }
        } else if !has_query && rel_sel < EMPTY_QUERY_RECENT_TAB_CAP {
            (0, chat_total.min(EMPTY_QUERY_RECENT_TAB_CAP))
        } else if chat_total <= VISIBLE_ROWS {
            (0, chat_total)
        } else {
            let half = VISIBLE_ROWS / 2;
            let s = rel_sel.saturating_sub(half).min(chat_total - VISIBLE_ROWS);
            (s, s + VISIBLE_ROWS)
        };
        (start, end, chat_total.saturating_sub(end))
    }

    fn worktree_window(&self) -> (usize, usize, usize) {
        let has_query = !self.query.trim().is_empty();
        let wt_base = self.section_base(Section::Worktrees);
        let wt_total = self.worktree_matches.len();
        let in_wt = self.selected >= wt_base && self.selected < wt_base + wt_total;
        let rel_sel = if in_wt { self.selected - wt_base } else { 0 };
        let (start, end) = if self.worktree_expanded_limit > 0 {
            let limit = self.worktree_expanded_limit.max(VISIBLE_ROWS);
            if wt_total <= limit {
                (0, wt_total)
            } else if rel_sel < limit {
                (0, limit)
            } else {
                let half = limit / 2;
                let s = rel_sel.saturating_sub(half).min(wt_total - limit);
                (s, s + limit)
            }
        } else if !has_query && rel_sel < EMPTY_QUERY_WORKTREE_CAP {
            (0, wt_total.min(EMPTY_QUERY_WORKTREE_CAP))
        } else if wt_total <= VISIBLE_ROWS {
            (0, wt_total)
        } else {
            let half = VISIBLE_ROWS / 2;
            let s = rel_sel.saturating_sub(half).min(wt_total - VISIBLE_ROWS);
            (s, s + VISIBLE_ROWS)
        };
        (start, end, wt_total.saturating_sub(end))
    }

    fn selected_list_child_index(&self) -> Option<usize> {
        let (section, pos) = self.row_at(self.selected)?;
        let mut idx = 0usize;
        if self.mode == Mode::Commands {
            if !self.action_matches.is_empty() {
                idx += 1; // section header
                if section == Section::Actions {
                    return Some(idx + pos);
                }
                idx += self.action_matches.len();
            }
            if !self.quick_matches.is_empty() {
                if section == Section::QuickCommands {
                    return Some(idx);
                }
                idx += 1;
            }
        }
        let chat_total = self.matches.len() + self.vault_matches.len();
        if chat_total > 0 {
            let (chat_start, chat_end, chat_overflow) = self.chat_window();
            idx += 1; // section header
            if matches!(section, Section::Sessions | Section::Vault) {
                let chat_pos = self
                    .selected
                    .saturating_sub(self.section_base(Section::Sessions));
                let offset = chat_pos.saturating_sub(chat_start);
                return Some(idx + offset);
            }
            idx += chat_end.saturating_sub(chat_start);
            if chat_overflow > 0 {
                idx += 1;
            }
        }
        let wt_total = self.worktree_matches.len();
        if wt_total > 0 {
            let (wt_start, wt_end, wt_overflow) = self.worktree_window();
            idx += 1; // section header
            if section == Section::Worktrees {
                let offset = pos.saturating_sub(wt_start);
                return Some(idx + offset);
            }
            idx += wt_end.saturating_sub(wt_start);
            if wt_overflow > 0 {
                idx += 1;
            }
        }
        if self.mode != Mode::Commands {
            if !self.action_matches.is_empty() {
                idx += 1; // section header
                if section == Section::Actions {
                    return Some(idx + pos);
                }
                idx += self.action_matches.len();
            }
            if !self.quick_matches.is_empty() && section == Section::QuickCommands {
                return Some(idx);
            }
        }
        None
    }

    fn section_len(&self, section: Section) -> usize {
        match section {
            Section::Sessions => self.matches.len(),
            Section::Vault => self.vault_matches.len(),
            Section::Worktrees => self.worktree_matches.len(),
            Section::Actions => self.action_matches.len(),
            Section::QuickCommands => self.quick_matches.len(),
        }
    }

    /// 볼트까지 합친 전체 행 수(↑↓ 이동·Enter·⌘1~9 즉시 선택 범위).
    #[must_use]
    pub fn row_count(&self) -> usize {
        self.mode
            .sections()
            .iter()
            .map(|s| self.section_len(*s))
            .sum()
    }

    /// 절대 행 번호를 (섹션, 섹션 안 위치)로 푼다.
    fn row_at(&self, mut row: usize) -> Option<(Section, usize)> {
        for section in self.mode.sections() {
            let len = self.section_len(section);
            if row < len {
                return Some((section, row));
            }
            row -= len;
        }
        None
    }

    /// 섹션 시작 행(렌더·클릭에서 절대 행 번호를 구할 때).
    fn section_base(&self, section: Section) -> usize {
        let mut base = 0;
        for s in self.mode.sections() {
            if s == section {
                return base;
            }
            base += self.section_len(s);
        }
        base
    }

    /// OWE-862: ↑↓는 끝에서 반대쪽으로 순환하고, 고른 행이 속한
    /// 목록(세션·워크트리·빠른 명령·볼트)을 함께 스크롤한다.
    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.selection_epoch = self.selection_epoch.wrapping_add(1);
        let total = self.row_count();
        if total == 0 {
            self.selected = 0;
            return;
        }
        let total_isize = isize::try_from(total).unwrap_or(isize::MAX);
        let current = isize::try_from(self.selected).unwrap_or(0);
        let wrapped = current.saturating_add(delta).rem_euclid(total_isize);
        self.selected = usize::try_from(wrapped).unwrap_or(0);
        if let Some(child_idx) = self.selected_list_child_index() {
            self.scroll.scroll_to_item(child_idx);
        }
        if let Some((Section::QuickCommands, pos)) = self.row_at(self.selected) {
            self.quick_scroll.scroll_to_item(pos);
        }
        cx.notify();
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        if self
            .pending_item_selection
            .as_ref()
            .is_some_and(|(epoch, _)| *epoch == self.selection_epoch)
        {
            return;
        }
        match self.row_at(self.selected) {
            Some((Section::Sessions, pos)) => {
                if let Some(item) = self.matches.get(pos).and_then(|&i| self.items.get(i)) {
                    cx.emit(if item.host.is_local() {
                        Event::Confirm(item.id)
                    } else {
                        Event::ConfirmOn(item.host.clone(), item.id)
                    });
                }
            }
            Some((Section::Vault, pos)) => {
                if let Some(&vault_idx) = self.vault_matches.get(pos) {
                    self.resume_vault_at(vault_idx, cx);
                }
            }
            Some((Section::Worktrees, pos)) => {
                if let Some(&index) = self.worktree_matches.get(pos)
                    && let Some(entry) = self.worktrees.get(index)
                {
                    if let Some(id) = entry.session_id {
                        cx.emit(if entry.host.is_local() {
                            Event::Confirm(id)
                        } else {
                            Event::ConfirmOn(entry.host.clone(), id)
                        });
                    } else {
                        cx.emit(Event::OpenWorktree(index));
                    }
                }
            }
            Some((Section::Actions, pos)) => {
                if let Some(kind) = self
                    .action_matches
                    .get(pos)
                    .and_then(|&i| self.actions.get(i))
                    .map(|a| a.kind)
                {
                    cx.emit(Event::Action(kind));
                }
            }
            Some((Section::QuickCommands, pos)) => {
                if let Some(&index) = self.quick_matches.get(pos) {
                    cx.emit(Event::Action(ActionKind::QuickCommand(index)));
                }
            }
            None => {}
        }
    }

    /// OWE-865: ⌘1~9 행 즉시 선택(Orca digitShortcut). 존재하는 행이면
    /// 선택 후 바로 실행하고 true를 돌려준다.
    pub fn jump_to_row(&mut self, row: usize, cx: &mut Context<Self>) -> bool {
        if self.row_at(row).is_none() {
            return false;
        }
        self.selection_epoch = self.selection_epoch.wrapping_add(1);
        self.selected = row;
        self.confirm(cx);
        true
    }

    fn rebuild_projects(&mut self) {
        let mut names = Vec::new();
        for wt in &self.worktrees {
            if !wt.repo_name.is_empty() && !names.contains(&wt.repo_name) {
                names.push(wt.repo_name.clone());
            }
        }
        for item in self.items.iter() {
            if !item.repo_name.is_empty() && !names.contains(&item.repo_name) {
                names.push(item.repo_name.clone());
            }
        }
        for hit in &self.vault_hits {
            let (repo, _) = cwd_repo_and_worktree(&hit.cwd);
            if !repo.is_empty() && !names.contains(&repo) {
                names.push(repo);
            }
        }
        self.projects = names;
    }
}

pub fn entity_input_is_composing(
    input: &Entity<InputState>,
    window: &mut Window,
    cx: &mut gpui::App,
) -> bool {
    input.update(cx, |input, cx| {
        input.focus_handle(cx).is_focused(window)
            && gpui::EntityInputHandler::marked_text_range(input, window, cx).is_some()
    })
}

fn render_vault_highlight(text_str: &str, query: &str, p: &crate::ui::Palette) -> gpui::Div {
    let mut row = div().flex().items_center().overflow_hidden();
    for (seg, is_hit) in crate::agent_history::highlight_spans(text_str, query) {
        if is_hit {
            row = row.child(
                div()
                    .px_0p5()
                    .rounded(crate::ui::RADIUS_XS)
                    .bg(p.accent)
                    .text_color(p.accent_foreground)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(seg),
            );
        } else {
            row = row.child(div().truncate().child(seg));
        }
    }
    row
}

fn render_host_badge(label: &str, pal: &crate::ui::Palette) -> gpui::Div {
    div()
        .flex_none()
        .px_1p5()
        .py(px(1.))
        .rounded(crate::ui::RADIUS_XS)
        .border_1()
        .border_color(pal.border)
        .bg(pal.background)
        .text_size(crate::ui::TEXT_2XS)
        .font_weight(FontWeight::MEDIUM)
        .text_color(pal.muted_foreground)
        .child(label.to_owned())
}

fn render_context_badge(label: &str, pal: &crate::ui::Palette) -> gpui::Div {
    div()
        .flex_none()
        .px_1p5()
        .py(px(1.))
        .rounded(crate::ui::RADIUS_XS)
        .border_1()
        .border_color(pal.border)
        .bg(pal.background.opacity(0.5))
        .text_size(crate::ui::TEXT_2XS)
        .font_weight(FontWeight::MEDIUM)
        .text_color(pal.muted_foreground)
        .child(label.to_owned())
}

fn render_location_chip(
    repo_name: &str,
    worktree_name: &str,
    pal: &crate::ui::Palette,
) -> Option<gpui::Div> {
    let show_repo = !repo_name.trim().is_empty();
    let show_worktree = !worktree_name.trim().is_empty();
    if !show_repo && !show_worktree {
        return None;
    }
    let mark_color = repo_badge_color(if show_repo { repo_name } else { worktree_name });
    Some(
        div()
            .flex_none()
            .max_w(px(260.))
            .px_2()
            .py_1()
            .rounded(crate::ui::RADIUS_SM)
            .border_1()
            .border_color(pal.border)
            .bg(pal.muted)
            .flex()
            .items_center()
            .gap_1p5()
            .overflow_hidden()
            .text_size(crate::ui::TEXT_XS)
            .when(show_repo, |d| {
                d.child(
                    div()
                        .size(px(6.))
                        .rounded(px(1.))
                        .flex_none()
                        .bg(mark_color),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(pal.popover_foreground)
                        .child(repo_name.to_owned()),
                )
            })
            .when(show_repo && show_worktree, |d| {
                d.child(
                    div()
                        .flex_none()
                        .text_color(pal.muted_foreground.opacity(0.5))
                        .child("·"),
                )
            })
            .when(show_worktree, |d| {
                d.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(pal.muted_foreground)
                        .child(worktree_name.to_owned()),
                )
            }),
    )
}

fn row_shortcut_label_for(index: usize, is_macos: bool) -> String {
    if is_macos {
        format!("⌘{}", index + 1)
    } else {
        format!("Ctrl+{}", index + 1)
    }
}

fn row_shortcut_index_for(keystroke: &gpui::Keystroke, is_macos: bool) -> Option<usize> {
    let m = keystroke.modifiers;
    let primary_only = if is_macos {
        m.platform && !m.control
    } else {
        m.control && !m.platform
    };
    if !primary_only || m.alt || m.shift || m.function {
        return None;
    }
    let digit = keystroke.key.parse::<usize>().ok()?;
    (1..=9).contains(&digit).then(|| digit - 1)
}

fn render_shortcut_combo(index: usize, pal: &crate::ui::Palette) -> gpui::Div {
    crate::ui::keycap(
        pal,
        row_shortcut_label_for(index, cfg!(target_os = "macos")),
    )
}

fn render_sliders_glyph(color: Hsla) -> gpui::Div {
    crate::ui::icons::svg_box(
        crate::ui::icons::SLIDERS_HORIZONTAL_SVG,
        crate::ui::ICON_SM,
        color,
    )
}

fn render_footer_key(label: &'static str, pal: &crate::ui::Palette) -> gpui::Div {
    crate::ui::keycap(pal, label).text_color(pal.popover_foreground)
}

fn render_section_header(label: &str, pal: &crate::ui::Palette) -> gpui::Div {
    div()
        .flex_shrink_0()
        .px_3()
        .pt_2()
        .pb_1()
        .text_size(crate::ui::TEXT_XS)
        .font_weight(FontWeight::MEDIUM)
        .text_color(pal.muted_foreground.opacity(0.8))
        .child(label.to_owned())
}

impl Render for Palette {
    #[expect(
        clippy::too_many_lines,
        reason = "Orca WorktreeJumpPalette 패리티 레이아웃(검색창·필터 칩·최근 채팅 및 터미널·최근 작업 공간·빠른 액션/명령·푸터)을 한 뷰에 조립한다"
    )]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.language != crate::i18n::language() || self.placeholder_mode != self.mode {
            self.language = crate::i18n::language();
            self.placeholder_mode = self.mode;
            let holder = self.mode.placeholder();
            self.input.update(cx, |input, cx| {
                input.set_placeholder(holder, window, cx);
            });
        }
        let pal = crate::ui::palette(cx);
        let translucent = crate::settings::chrome_translucent(cx);
        let is_dark = crate::ui::is_dark_palette(pal);
        let (bg, fg, border, accent, accent_fg, muted) = (
            crate::ui::smoked_glass_popover(pal, translucent),
            pal.popover_foreground,
            pal.border,
            pal.accent,
            pal.accent_foreground,
            pal.muted_foreground,
        );
        let has_query = !self.query.trim().is_empty();
        let now_secs = now_unix_secs();

        let projects = &self.projects;
        let active_filter_count = usize::from(self.scope != VaultScope::All)
            + usize::from(self.agent_filter.is_some())
            + usize::from(self.project_filter.is_some());
        let badge_count = if active_filter_count > 0 {
            active_filter_count
        } else {
            projects.len()
        };

        // 1. 상단 검색 입력창 + 우측 필터 버튼 (Orca CommandInput 패리티)
        let filter_btn = div()
            .id("jump-filter-button")
            .debug_selector(|| "jump-filter-button".into())
            .flex_none()
            .px_2()
            .py_1()
            .rounded(crate::ui::RADIUS_SM)
            .border_1()
            .border_color(border)
            .bg(if active_filter_count > 0 || self.filter_open {
                pal.secondary
            } else {
                pal.background.opacity(0.6)
            })
            .flex()
            .items_center()
            .gap_1p5()
            .cursor_pointer()
            .text_size(crate::ui::TEXT_XS)
            .font_weight(FontWeight::MEDIUM)
            .text_color(fg)
            .hover(|d| d.bg(accent))
            .child(render_sliders_glyph(fg))
            .child(text::FILTER.get())
            .when(badge_count > 0, |d| {
                d.child(
                    div()
                        .px_1p5()
                        .rounded_full()
                        .bg(pal.primary)
                        .text_size(crate::ui::TEXT_2XS)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(pal.primary_foreground)
                        .child(badge_count.to_string()),
                )
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.filter_open = !this.filter_open;
                cx.notify();
            }));

        let search_bar = div()
            .mx_3()
            .mt_3()
            .h(px(38.))
            .px_3()
            .rounded(crate::ui::RADIUS_MD)
            .border_1()
            .border_color(border)
            .bg(pal.muted.opacity(0.35))
            .flex()
            .items_center()
            .gap_2()
            .text_size(crate::ui::TEXT_SM)
            .text_color(muted)
            .child(Icon::new(IconName::Search).with_size(crate::ui::ICON_MD))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&self.input).appearance(false)),
            )
            .child(filter_btn);

        // 2. 검색창 바로 아래 필터 칩 바 (Orca PaletteFilterChips 패리티)
        let show_vault_filters = !self.vault_hits.is_empty()
            || self.scope != VaultScope::All
            || self.agent_filter.is_some()
            || self.filter_open;
        let show_project_chips = !projects.is_empty() || self.project_filter.is_some();

        let filter_section = (show_project_chips || show_vault_filters).then(|| {
            let mut container = div()
                .id("jump-filter-section")
                .max_h(window.viewport_size().height * 0.25)
                .overflow_y_scroll()
                .mx_3()
                .mt_2()
                .px_2()
                .flex()
                .flex_col()
                .gap_1()
                .text_size(crate::ui::TEXT_XS)
                .text_color(muted);

            if show_project_chips {
                let mut proj_strip = div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .child(render_sliders_glyph(muted));
                for (idx, proj) in projects.iter().take(8).enumerate() {
                    if idx > 0 {
                        proj_strip =
                            proj_strip.child(div().text_color(muted.opacity(0.5)).child("·"));
                    }
                    let is_active = self.project_filter.as_deref() == Some(proj.as_str());
                    let proj_name = proj.clone();
                    proj_strip = proj_strip.child(
                        div()
                            .id(("jump-project-chip", idx))
                            .debug_selector(move || format!("jump-project-chip-{idx}"))
                            .px_1p5()
                            .py_0p5()
                            .rounded(crate::ui::RADIUS_XS)
                            .cursor_pointer()
                            .when(is_active, |d| d.bg(accent).text_color(fg))
                            .hover(|d| d.text_color(fg))
                            .child(proj.clone())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let next =
                                    if this.project_filter.as_deref() == Some(proj_name.as_str()) {
                                        None
                                    } else {
                                        Some(proj_name.clone())
                                    };
                                this.set_project_filter(next, cx);
                            })),
                    );
                }
                container = container.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(proj_strip)
                        .child(
                            div()
                                .id("jump-filter-clear")
                                .debug_selector(|| "jump-filter-clear".into())
                                .flex_none()
                                .px_1p5()
                                .py_0p5()
                                .rounded(crate::ui::RADIUS_XS)
                                .cursor_pointer()
                                .hover(|d| d.bg(accent).text_color(fg))
                                .child(text::CLEAR_ALL.get())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.clear_all_filters(cx);
                                })),
                        ),
                );
            }

            if show_vault_filters {
                let mut filter_bar = div().flex().flex_wrap().items_center().gap_1();
                if !show_project_chips {
                    filter_bar = filter_bar.child(render_sliders_glyph(muted));
                }
                for (id, scope, label) in [
                    (
                        "jump-scope-all",
                        VaultScope::All,
                        vault_text::SCOPE_ALL.get(),
                    ),
                    (
                        "jump-scope-project",
                        VaultScope::Project,
                        vault_text::SCOPE_PROJECT.get(),
                    ),
                    (
                        "jump-scope-workspace",
                        VaultScope::Workspace,
                        vault_text::SCOPE_WORKSPACE.get(),
                    ),
                ] {
                    let active = self.scope == scope;
                    filter_bar = filter_bar.child(
                        div()
                            .id(id)
                            .debug_selector(move || id.into())
                            .px_1p5()
                            .py_0p5()
                            .rounded(crate::ui::RADIUS_XS)
                            .cursor_pointer()
                            .bg(if active { pal.accent } else { pal.secondary })
                            .text_color(if active {
                                pal.accent_foreground
                            } else {
                                pal.secondary_foreground
                            })
                            .child(label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_scope(scope, cx);
                            })),
                    );
                }
                for (id, agent, label) in [
                    ("jump-agent-all", None, vault_text::AGENT_ALL.get()),
                    ("jump-agent-claude", Some(VaultAgent::Claude), "Claude"),
                    ("jump-agent-codex", Some(VaultAgent::Codex), "Codex"),
                    ("jump-agent-agy", Some(VaultAgent::Agy), "Antigravity"),
                    (
                        "jump-agent-opencode",
                        Some(VaultAgent::OpenCode),
                        "OpenCode",
                    ),
                    ("jump-agent-pi", Some(VaultAgent::Pi), "Pi"),
                ] {
                    let active = self.agent_filter == agent;
                    filter_bar = filter_bar.child(
                        div()
                            .id(id)
                            .debug_selector(move || id.into())
                            .px_1p5()
                            .py_0p5()
                            .rounded(crate::ui::RADIUS_XS)
                            .cursor_pointer()
                            .bg(if active { pal.accent } else { pal.secondary })
                            .text_color(if active {
                                pal.accent_foreground
                            } else {
                                pal.secondary_foreground
                            })
                            .child(label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_agent_filter(agent, cx);
                            })),
                    );
                }
                if !show_project_chips && active_filter_count > 0 {
                    filter_bar = filter_bar.child(
                        div()
                            .id("jump-filter-clear-vault")
                            .ml_auto()
                            .px_1p5()
                            .py_0p5()
                            .rounded(crate::ui::RADIUS_XS)
                            .cursor_pointer()
                            .hover(|d| d.bg(accent).text_color(fg))
                            .child(text::CLEAR_ALL.get())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.clear_all_filters(cx);
                            })),
                    );
                }
                container = container.child(filter_bar);
            }

            container
        });

        let action_base = self.section_base(Section::Actions);
        let action_rows: Vec<gpui::Stateful<gpui::Div>> = self
            .action_matches
            .iter()
            .enumerate()
            .filter_map(|(pos, &index)| {
                let action = self.actions.get(index)?;
                let row_index = action_base + pos;
                let is_selected = self.selected == row_index;
                Some(
                    div()
                        .id(("jump-action", index))
                        .debug_selector(move || format!("jump-action-{index}"))
                        .role(gpui::Role::ListBoxOption)
                        .aria_selected(is_selected)
                        .when(
                            is_selected,
                            gpui::StatefulInteractiveElement::aria_active_descendant,
                        )
                        .h(px(ROW_HEIGHT))
                        .flex_shrink_0()
                        .px_3()
                        .rounded(crate::ui::RADIUS_XS)
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .overflow_hidden()
                        .cursor_pointer()
                        .text_size(crate::ui::TEXT_SM)
                        .text_color(fg)
                        .when(is_selected, |d| d.bg(accent).text_color(accent_fg))
                        .hover(|d| d.bg(accent.opacity(0.6)))
                        .child(div().flex_1().truncate().child(action.label.clone()))
                        .on_click(cx.listener(move |p, _, _, cx| {
                            p.selection_epoch = p.selection_epoch.wrapping_add(1);
                            p.selected = row_index;
                            p.confirm(cx);
                        })),
                )
            })
            .collect();
        let mut action_rows = (!self.action_matches.is_empty()).then_some(action_rows);

        let quick_base = self.section_base(Section::QuickCommands);
        let quick_rows: Vec<gpui::Stateful<gpui::Div>> = self
            .quick_matches
            .iter()
            .enumerate()
            .filter_map(|(pos, &index)| {
                let command = self.quick_commands.get(index)?;
                let row_index = quick_base + pos;
                let is_selected = self.selected == row_index;
                Some(
                    div()
                        .id(("jump-quick-command", index))
                        .debug_selector(move || format!("jump-quick-command-{index}"))
                        .role(gpui::Role::ListBoxOption)
                        .aria_selected(is_selected)
                        .when(
                            is_selected,
                            gpui::StatefulInteractiveElement::aria_active_descendant,
                        )
                        .h(px(ROW_HEIGHT))
                        .flex_shrink_0()
                        .px_3()
                        .rounded(crate::ui::RADIUS_XS)
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .overflow_hidden()
                        .cursor_pointer()
                        .text_size(crate::ui::TEXT_SM)
                        .text_color(fg)
                        .when(is_selected, |d| d.bg(accent).text_color(accent_fg))
                        .hover(|d| d.bg(accent.opacity(0.6)))
                        .child(div().flex_1().truncate().child(command.name.clone()))
                        .on_click(cx.listener(move |p, _, _, cx| {
                            p.selection_epoch = p.selection_epoch.wrapping_add(1);
                            p.selected = row_index;
                            p.confirm(cx);
                        })),
                )
            })
            .collect();
        let mut quick_section = (!self.quick_matches.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .child(render_section_header(
                    text::SECTION_QUICK_COMMANDS.get(),
                    pal,
                ))
                .child(
                    div()
                        .id("jump-quick-command-list")
                        .flex()
                        .flex_col()
                        .max_h(px(ROW_HEIGHT * 6.))
                        .overflow_y_scroll()
                        .track_scroll(&self.quick_scroll)
                        .children(quick_rows),
                )
        });

        // 3. `최근 채팅 및 터미널` (열린 세션 + AI Vault 대화 기록 통합 섹션)
        let session_base = self.section_base(Section::Sessions);
        let sessions_len = self.matches.len();
        let vault_len = self.vault_matches.len();
        let chat_total = sessions_len + vault_len;
        let (chat_start, chat_end, chat_overflow) = self.chat_window();

        let mut list_body = div()
            .id("jump-list")
            .role(gpui::Role::ListBox)
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .px_2p5()
            .pt_1p5()
            .pb_2()
            .flex()
            .flex_col()
            .gap_0p5();

        if self.row_count() == 0 {
            list_body = list_body.child(
                div()
                    .id("jump-empty")
                    .debug_selector(|| "jump-empty".into())
                    .px_5()
                    .py_8()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .text_size(crate::ui::TEXT_MD)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(fg)
                            .child(self.mode.empty_text()),
                    )
                    .child(
                        div()
                            .text_size(crate::ui::TEXT_SM)
                            .text_color(muted)
                            .child(text::EMPTY_SUBTITLE.get()),
                    ),
            );
        }

        if self.mode == Mode::Commands {
            if let Some(rows) = action_rows.take() {
                list_body = list_body
                    .child(render_section_header(text::SECTION_ACTIONS.get(), pal))
                    .children(rows);
            }
            if let Some(sec) = quick_section.take() {
                list_body = list_body.child(sec);
            }
        }

        if chat_total > 0 {
            list_body = list_body.child(render_section_header(
                if has_query {
                    text::OPEN_TABS.get()
                } else {
                    text::RECENT_CHATS_TERMINALS.get()
                },
                pal,
            ));

            for pos in chat_start..chat_end {
                let abs_row = session_base + pos;
                if pos < sessions_len {
                    let match_idx = pos;
                    let Some(&item_idx) = self.matches.get(match_idx) else {
                        continue;
                    };
                    let Some(item) = self.items.get(item_idx) else {
                        continue;
                    };
                    let is_selected = self.selected == abs_row;
                    let icon_slot = if item.is_file {
                        div()
                            .size(px(18.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                Icon::new(IconName::File)
                                    .with_size(crate::ui::ICON_SM)
                                    .text_color(muted),
                            )
                    } else if let Some(pip_state) = item.state {
                        let show_pip = item.unread
                            || item.needs_you
                            || !matches!(pip_state, AgentState::Exited | AgentState::Unknown);
                        div()
                            .relative()
                            .size(px(18.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(crate::ui::status::agent_icon(
                                &item.agent,
                                crate::ui::ICON_SM,
                                muted,
                            ))
                            .when(show_pip, |d| {
                                d.child(
                                    div()
                                        .absolute()
                                        .right(px(-3.))
                                        .bottom(px(-2.))
                                        .rounded_full()
                                        .bg(bg)
                                        .child(crate::ui::status::status_glyph(
                                            pip_state,
                                            item.unread,
                                            crate::ui::status::Size::Sm,
                                            cx,
                                        )),
                                )
                            })
                    } else {
                        div()
                            .size(crate::ui::STATE_DOT)
                            .flex_none()
                            .rounded_full()
                            .bg(pal.agent_question)
                            .when(!item.needs_you, Styled::invisible)
                    };

                    let title_el = div()
                        .truncate()
                        .text_size(crate::ui::TEXT_MD)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(fg)
                        .when(item.is_file, |d| {
                            d.font_family(crate::ui::FONT_MONO)
                                .text_size(crate::ui::TEXT_SM)
                        })
                        .child(item.title.clone());
                    let primary_line = if item.age.is_empty()
                        && !item.is_current_tab
                        && !item.is_current_worktree
                    {
                        title_el.flex_1().min_w_0()
                    } else {
                        let mut line = div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .overflow_hidden()
                            .child(title_el);
                        if !item.age.is_empty() {
                            line = line.child(
                                div()
                                    .flex_none()
                                    .text_size(crate::ui::TEXT_XS)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(muted.opacity(0.75))
                                    .child(item.age.clone()),
                            );
                        }
                        if item.is_current_tab {
                            line = line.child(render_context_badge(text::CURRENT_TAB.get(), pal));
                        } else if item.is_current_worktree {
                            line =
                                line.child(render_context_badge(text::CURRENT_WORKTREE.get(), pal));
                        }
                        line
                    };

                    let mut row = div()
                        .id(("jump-session-row", match_idx))
                        .debug_selector(move || format!("jump-session-row-{match_idx}"))
                        .role(gpui::Role::ListBoxOption)
                        .aria_selected(is_selected)
                        .when(
                            is_selected,
                            gpui::StatefulInteractiveElement::aria_active_descendant,
                        )
                        .px_3()
                        .py_2()
                        .rounded(crate::ui::RADIUS_MD)
                        .border_1()
                        .border_color(if is_selected {
                            border
                        } else {
                            border.opacity(0.)
                        })
                        .when(is_selected, |d| d.bg(accent))
                        .hover(|d| d.bg(accent.opacity(0.6)))
                        .flex()
                        .items_center()
                        .gap_2p5()
                        .cursor_pointer()
                        .child(icon_slot)
                        .child(primary_line);

                    if !item.host_label.is_empty() {
                        row = row.child(render_host_badge(&item.host_label, pal));
                    }
                    if let Some(chip) =
                        render_location_chip(&item.repo_name, &item.worktree_name, pal)
                    {
                        row = row.child(chip);
                    }
                    if !has_query && abs_row < EMPTY_QUERY_RECENT_TAB_CAP && !item.is_file {
                        row = row.child(render_shortcut_combo(abs_row, pal));
                    }

                    list_body = list_body.child(row.on_click(cx.listener(move |p, _, _, cx| {
                        p.selection_epoch = p.selection_epoch.wrapping_add(1);
                        p.selected = abs_row;
                        p.confirm(cx);
                    })));
                } else {
                    let vault_pos = pos - sessions_len;
                    let Some(&hit_idx) = self.vault_matches.get(vault_pos) else {
                        continue;
                    };
                    let Some(hit) = self.vault_hits.get(hit_idx) else {
                        continue;
                    };
                    let is_selected = self.selected == abs_row;
                    let title = if hit.title.is_empty() {
                        hit.id.clone()
                    } else {
                        hit.title.clone()
                    };
                    let age = format_age_secs(hit.modified, now_secs);
                    let (repo_name, worktree_name) = cwd_repo_and_worktree(&hit.cwd);

                    let icon_slot = div()
                        .size(px(18.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(crate::ui::icons::agent_brand_icon(
                            hit.agent.profile(),
                            crate::ui::ICON_SM,
                            muted,
                        ));

                    let mut title_line = div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .overflow_hidden()
                        .text_size(crate::ui::TEXT_MD)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(fg)
                        .child(render_vault_highlight(&title, &self.query, pal));
                    if !age.is_empty() {
                        title_line = title_line.child(
                            div()
                                .flex_none()
                                .text_size(crate::ui::TEXT_XS)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(muted.opacity(0.75))
                                .child(age),
                        );
                    }

                    let mut col = div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .child(title_line);
                    if !hit.snippet.is_empty() && has_query {
                        col = col.child(
                            div()
                                .text_size(crate::ui::TEXT_XS)
                                .text_color(muted)
                                .child(render_vault_highlight(&hit.snippet, &self.query, pal)),
                        );
                    }

                    let host_badge = self.vault_host_badge_label();
                    let host_badge_selector = format!("jump-vault-host-{hit_idx}:{host_badge}");
                    let mut right_meta = div().flex_none().flex().items_center().gap_1p5().child(
                        render_host_badge(&host_badge, pal)
                            .debug_selector(move || host_badge_selector.clone()),
                    );
                    if let Some(chip) = render_location_chip(&repo_name, &worktree_name, pal) {
                        right_meta = right_meta.child(chip);
                    }
                    right_meta = right_meta.child(
                        div()
                            .id(("jump-vault-resume", hit_idx))
                            .debug_selector(move || format!("jump-vault-resume-{hit_idx}"))
                            .px_2()
                            .py_0p5()
                            .rounded(crate::ui::RADIUS_XS)
                            .border_1()
                            .border_color(border)
                            .bg(pal.secondary)
                            .text_size(crate::ui::TEXT_2XS)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(pal.secondary_foreground)
                            .cursor_pointer()
                            .child(vault_text::RESUME.get())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.selection_epoch = this.selection_epoch.wrapping_add(1);
                                this.selected = abs_row;
                                this.resume_vault_at(hit_idx, cx);
                            })),
                    );
                    if !has_query && abs_row < EMPTY_QUERY_RECENT_TAB_CAP {
                        right_meta = right_meta.child(render_shortcut_combo(abs_row, pal));
                    }

                    list_body = list_body.child(
                        div()
                            .id(("jump-vault-row", hit_idx))
                            .debug_selector(move || format!("jump-vault-row-{hit_idx}"))
                            .role(gpui::Role::ListBoxOption)
                            .aria_selected(is_selected)
                            .when(
                                is_selected,
                                gpui::StatefulInteractiveElement::aria_active_descendant,
                            )
                            .px_3()
                            .py_2()
                            .rounded(crate::ui::RADIUS_MD)
                            .border_1()
                            .border_color(if is_selected {
                                border
                            } else {
                                border.opacity(0.)
                            })
                            .when(is_selected, |d| d.bg(accent))
                            .hover(|d| d.bg(accent.opacity(0.6)))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .cursor_pointer()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap_2p5()
                                    .overflow_hidden()
                                    .child(icon_slot)
                                    .child(col),
                            )
                            .child(right_meta)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.selection_epoch = this.selection_epoch.wrapping_add(1);
                                this.selected = abs_row;
                                this.resume_vault_at(hit_idx, cx);
                            })),
                    );
                }
            }

            if chat_overflow > 0 {
                let more_label = text::MORE_COUNT.format(&[("n", &chat_overflow.to_string())]);
                list_body = list_body.child(
                    div()
                        .id("jump-chats-see-more")
                        .debug_selector(|| "jump-chats-see-more".into())
                        .px_3()
                        .py_1p5()
                        .rounded(crate::ui::RADIUS_MD)
                        .flex()
                        .items_center()
                        .gap_2()
                        .cursor_pointer()
                        .text_size(crate::ui::TEXT_SM)
                        .text_color(muted)
                        .hover(|d| d.bg(accent.opacity(0.5)))
                        .child(more_label)
                        .child(
                            div()
                                .px_2()
                                .py_0p5()
                                .rounded(crate::ui::RADIUS_SM)
                                .border_1()
                                .border_color(pal.input)
                                .bg(pal.background)
                                .text_size(crate::ui::TEXT_SM)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(fg)
                                .child(text::SEE_MORE.get()),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.expand_chats(cx);
                        })),
                );
            }
        }

        // 4. `최근 작업 공간` 섹션 (Orca WorktreeJumpPaletteWorktreeRow 패리티)
        let worktree_base = self.section_base(Section::Worktrees);
        let wt_total = self.worktree_matches.len();
        if wt_total > 0 {
            list_body = list_body.child(render_section_header(
                if has_query {
                    text::WORKSPACES.get()
                } else {
                    text::RECENT_WORKSPACES.get()
                },
                pal,
            ));

            let (wt_start, wt_end, wt_overflow) = self.worktree_window();

            for wt_pos in wt_start..wt_end {
                let Some(&wt_idx) = self.worktree_matches.get(wt_pos) else {
                    continue;
                };
                let Some(wt) = self.worktrees.get(wt_idx) else {
                    continue;
                };
                let row_index = worktree_base + wt_pos;
                let is_selected = self.selected == row_index;

                let status_slot = div()
                    .size(px(18.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        if wt.unread
                            || matches!(
                                wt.state,
                                Some(
                                    AgentState::Working | AgentState::Waiting | AgentState::Blocked
                                )
                            )
                        {
                            crate::ui::status::status_glyph(
                                wt.state.unwrap_or(AgentState::Unknown),
                                wt.unread,
                                crate::ui::status::Size::Sm,
                                cx,
                            )
                            .into_any_element()
                        } else if wt.state.is_some() {
                            div()
                                .size(crate::ui::STATE_DOT)
                                .rounded_full()
                                .bg(pal.success)
                                .into_any_element()
                        } else {
                            div().size(crate::ui::STATE_DOT).into_any_element()
                        },
                    );

                let mut left_line = div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .overflow_hidden()
                    .child(
                        div()
                            .truncate()
                            .text_size(crate::ui::TEXT_MD)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(fg)
                            .child(wt.name.clone()),
                    );
                if !wt.age.is_empty() {
                    left_line = left_line.child(
                        div()
                            .flex_none()
                            .text_size(crate::ui::TEXT_XS)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(muted.opacity(0.75))
                            .child(wt.age.clone()),
                    );
                }
                if wt.is_current {
                    left_line =
                        left_line.child(render_context_badge(text::CURRENT_BADGE.get(), pal));
                }
                if wt.is_main {
                    left_line = left_line.child(
                        div()
                            .flex_none()
                            .px_1p5()
                            .py(px(1.))
                            .rounded(crate::ui::RADIUS_XS)
                            .border_1()
                            .border_color(muted.opacity(0.3))
                            .bg(pal.muted.opacity(0.3))
                            .text_size(crate::ui::TEXT_2XS)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(muted)
                            .child(text::PRIMARY_BADGE.get()),
                    );
                }
                if !wt.branch.is_empty() {
                    left_line = left_line
                        .child(div().flex_none().text_color(muted.opacity(0.45)).child("·"))
                        .child(
                            div()
                                .truncate()
                                .text_size(crate::ui::TEXT_SM)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(muted)
                                .child(wt.branch.clone()),
                        );
                }

                let mut right_meta = div().flex_none().flex().items_center().gap_1p5();
                if !wt.host_label.is_empty() {
                    right_meta = right_meta.child(render_host_badge(&wt.host_label, pal));
                }
                if let Some(chip) = render_location_chip(&wt.repo_name, "", pal) {
                    right_meta = right_meta.child(chip);
                }
                if wt.session_id.is_none() {
                    right_meta = right_meta.child(
                        div()
                            .flex_none()
                            .text_size(crate::ui::TEXT_2XS)
                            .text_color(muted)
                            .child(text::WORKTREE_NEW.get()),
                    );
                }

                list_body = list_body.child(
                    div()
                        .id(("jump-worktree-row", wt_idx))
                        .debug_selector(move || format!("jump-worktree-row-{wt_idx}"))
                        .role(gpui::Role::ListBoxOption)
                        .aria_selected(is_selected)
                        .when(
                            is_selected,
                            gpui::StatefulInteractiveElement::aria_active_descendant,
                        )
                        .px_3()
                        .py_2()
                        .rounded(crate::ui::RADIUS_MD)
                        .border_1()
                        .border_color(if is_selected {
                            border
                        } else {
                            border.opacity(0.)
                        })
                        .when(is_selected, |d| d.bg(accent))
                        .hover(|d| d.bg(accent.opacity(0.6)))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .cursor_pointer()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_2p5()
                                .overflow_hidden()
                                .child(status_slot)
                                .child(left_line),
                        )
                        .child(right_meta)
                        .on_click(cx.listener(move |p, _, _, cx| {
                            p.selection_epoch = p.selection_epoch.wrapping_add(1);
                            p.selected = row_index;
                            p.confirm(cx);
                        })),
                );
            }

            if wt_overflow > 0 {
                let more_label = text::MORE_COUNT.format(&[("n", &wt_overflow.to_string())]);
                list_body = list_body.child(
                    div()
                        .id("jump-worktrees-see-more")
                        .debug_selector(|| "jump-worktrees-see-more".into())
                        .px_3()
                        .py_1p5()
                        .rounded(crate::ui::RADIUS_MD)
                        .flex()
                        .items_center()
                        .gap_2()
                        .cursor_pointer()
                        .text_size(crate::ui::TEXT_SM)
                        .text_color(muted)
                        .hover(|d| d.bg(accent.opacity(0.5)))
                        .child(more_label)
                        .child(
                            div()
                                .px_2()
                                .py_0p5()
                                .rounded(crate::ui::RADIUS_SM)
                                .border_1()
                                .border_color(pal.input)
                                .bg(pal.background)
                                .text_size(crate::ui::TEXT_SM)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(fg)
                                .child(text::SEE_MORE.get()),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.expand_worktrees(cx);
                        })),
                );
            }
        }

        if self.mode != Mode::Commands {
            if let Some(rows) = action_rows {
                list_body = list_body
                    .child(render_section_header(text::SECTION_ACTIONS.get(), pal))
                    .children(rows);
            }
            if let Some(sec) = quick_section {
                list_body = list_body.child(sec);
            }
        }

        // 5. 하단 단축키 안내 푸터 (Orca FooterKey 패리티: Enter 열기 / Esc 닫기 / ↑↓ 이동 / Tab 필터)
        let footer = div()
            .id("jump-hint")
            .debug_selector(|| "jump-hint".into())
            .px_3p5()
            .py_2()
            .border_t_1()
            .border_color(border)
            .flex()
            .items_center()
            .justify_end()
            .flex_none()
            .flex_wrap()
            .gap_2()
            .text_size(crate::ui::TEXT_XS)
            .text_color(muted)
            .child(render_footer_key("Enter", pal))
            .child(text::FOOTER_OPEN.get())
            .child(render_footer_key("Esc", pal))
            .child(text::FOOTER_CLOSE.get())
            .child(render_footer_key("↑↓", pal))
            .child(text::FOOTER_MOVE.get())
            .child(render_footer_key("Tab", pal))
            .child(text::FOOTER_FILTER.get());

        let viewport = window.viewport_size();
        let max_w = (viewport.width - crate::ui::SPACE_4 * 2.).max(px(0.));
        let top_offset = px(80.).min(viewport.height * 0.15);
        let max_h = (viewport.height - top_offset - crate::ui::SPACE_4).max(px(0.));
        let entity = cx.entity();

        // 키는 입력칸보다 먼저(capture) 잡아 단일 행 입력의 위·아래·Enter·Esc·Tab/Shift+Tab 처리를 대신한다.
        let dialog_label = self.mode.placeholder();
        let input_focus = self.input.read(cx).focus_handle(cx);
        let entity_tab = entity.clone();
        let focus_tab = input_focus.clone();
        let palette = div()
            .id("jump-palette")
            .debug_selector(|| "jump-palette".into())
            .relative()
            .occlude()
            .role(gpui::Role::Dialog)
            .aria_label(dialog_label)
            .track_focus(&input_focus)
            .tab_group()
            .w(crate::ui::COMMAND_PALETTE_WIDTH)
            .max_w(max_w)
            .max_h(max_h)
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(bg)
            .font_family(crate::ui::FONT_UI)
            .text_size(crate::ui::TEXT_MD)
            .text_color(fg)
            .border_1()
            .border_color(crate::ui::smoked_glass_border(translucent, is_dark, border))
            .rounded(crate::ui::RADIUS_XL)
            .shadow_lg()
            .capture_action(cx.listener(|p, _: &MoveUp, window, cx| {
                if p.input_is_composing(window, cx) {
                    return;
                }
                cx.stop_propagation();
                p.step(-1, cx);
            }))
            .capture_action(cx.listener(|p, _: &MoveDown, window, cx| {
                if p.input_is_composing(window, cx) {
                    return;
                }
                cx.stop_propagation();
                p.step(1, cx);
            }))
            .capture_action(cx.listener(|p, _: &Enter, window, cx| {
                if p.input_is_composing(window, cx) {
                    return;
                }
                cx.stop_propagation();
                p.confirm(cx);
            }))
            .capture_action(cx.listener(|p, _: &Escape, window, cx| {
                if p.input_is_composing(window, cx) {
                    return;
                }
                cx.stop_propagation();
                cx.emit(Event::Dismiss);
            }))
            .capture_key_down(move |e: &KeyDownEvent, window, cx| {
                let m = e.keystroke.modifiers;
                if e.keystroke.key == "tab" && !m.control && !m.alt && !m.platform && !m.function {
                    cx.stop_propagation();
                    window.prevent_default();
                    if !m.shift {
                        entity_tab.update(cx, |p, cx| {
                            p.filter_open = !p.filter_open;
                            cx.notify();
                        });
                    }
                    window.focus(&focus_tab, cx);
                }
            })
            .on_key_down(move |e: &KeyDownEvent, _, cx| {
                if let Some(idx) = row_shortcut_index_for(&e.keystroke, cfg!(target_os = "macos")) {
                    entity.update(cx, |p, cx| {
                        if p.jump_to_row(idx, cx) {
                            cx.stop_propagation();
                        }
                    });
                }
            })
            .child(search_bar)
            .children(filter_section)
            .child(list_body)
            .child(footer)
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(1.))
                    .bg(crate::ui::smoked_glass_bevel(translucent, is_dark)),
            );

        deferred(
            div()
                .id("jump-backdrop")
                .debug_selector(|| "jump-backdrop".into())
                .occlude()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .bg(crate::ui::MODAL_BACKDROP)
                .flex()
                .items_start()
                .justify_center()
                .pt(top_offset)
                .child(
                    div()
                        .id("jump-backdrop-dismiss")
                        .absolute()
                        .inset_0()
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(|_, ev: &gpui::MouseDownEvent, window, cx| {
                                if gpui_component::GlobalState::is_in_deferred_context(cx)
                                    || (ev.modifiers.shift
                                        && gpui_component::TextSelection::has_selection(window, cx))
                                {
                                    return;
                                }
                                cx.emit(Event::Dismiss);
                            }),
                        ),
                )
                .child(palette),
        )
        .with_priority(1)
    }
}

#[cfg(test)]
#[path = "jump/tests.rs"]
mod tests;

/// Converts a daemon [`SessionSearchHit`] for a supported vault agent into a [`VaultHit`].
#[must_use]
pub fn session_search_hit_to_vault_hit(hit: &SessionSearchHit) -> Option<VaultHit> {
    let agent = VaultAgent::parse(&hit.agent)?;
    Some(VaultHit {
        agent,
        id: hit.session_id.clone(),
        cwd: hit.cwd.clone(),
        modified: hit.updated_at_ms / 1_000,
        title: hit.title.clone(),
        summary: String::new(),
        snippet: hit.snippet.clone(),
        role: hit.role.clone(),
        score: hit.score,
    })
}

/// Merges full-text [`SessionSearchHit`] rows into an existing [`VaultHit`] list without
/// duplicating `(agent, id)`, upgrading snippet/score when full-text search found a better match.
#[must_use]
pub fn merge_session_search_into_vault(
    existing: &[VaultHit],
    extra: &[SessionSearchHit],
) -> Vec<VaultHit> {
    let mut merged = existing.to_vec();
    for raw in extra {
        let Some(candidate) = session_search_hit_to_vault_hit(raw) else {
            continue;
        };
        if let Some(slot) = merged
            .iter_mut()
            .find(|h| h.agent == candidate.agent && h.id == candidate.id)
        {
            if candidate.score > slot.score
                || (slot.snippet.is_empty() && !candidate.snippet.is_empty())
            {
                slot.snippet = candidate.snippet;
                slot.role = candidate.role;
                slot.score = slot.score.max(candidate.score);
                if slot.title.is_empty() && !candidate.title.is_empty() {
                    slot.title = candidate.title;
                }
            }
        } else {
            merged.push(candidate);
        }
    }
    merged
}

/// Executes a bounded, non-blocking-friendly `Request::SearchSessions` query against local `krilld`.
#[cfg_attr(
    test,
    expect(
        clippy::unnecessary_wraps,
        reason = "test stub skips daemon connect while matching production Result signature"
    )
)]
fn query_daemon_session_search(
    query: &str,
    agent: Option<String>,
    cwd: Option<String>,
    limit: Option<u16>,
) -> Result<Vec<SessionSearchHit>, String> {
    #[cfg(test)]
    {
        let _ = (query, agent, cwd, limit);
        Ok(Vec::new())
    }
    #[cfg(not(test))]
    {
        use std::io::Write as _;
        use std::time::Duration;

        use krill_proto::control::{FEAT_CONTROL, Reply, Request};
        use krill_proto::daemon::{self, Paths};
        use krill_proto::ipc::{self, ClientRole};
        use krill_proto::screen::Msg as _;

        let paths = Paths::dev().map_err(|e| e.to_string())?;
        let mut hello = daemon::client_hello(ClientRole::App, "krill jump search");
        hello.features |= FEAT_CONTROL;
        let mut conn = daemon::connect(&paths, &hello).map_err(|e| e.to_string())?;
        if conn.negotiated.features & FEAT_CONTROL != FEAT_CONTROL {
            return Ok(Vec::new());
        }
        let timeout = Some(Duration::from_secs(2));
        conn.stream
            .set_read_timeout(timeout)
            .map_err(|e| e.to_string())?;
        conn.stream
            .set_write_timeout(timeout)
            .map_err(|e| e.to_string())?;
        let frame = Request::SearchSessions {
            query: query.to_owned(),
            agent,
            cwd,
            limit,
        }
        .encode()
        .map_err(|e| e.to_string())?;
        conn.stream.write_all(&frame).map_err(|e| e.to_string())?;
        let (kind, body) = ipc::read_frame(&mut conn.stream)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "krilld disconnected".to_owned())?;
        match Reply::decode(kind, &body).map_err(|e| e.to_string())? {
            Reply::SessionSearchResults(hits) => Ok(hits),
            _ => Ok(Vec::new()),
        }
    }
}

#[cfg(test)]
mod session_search_merge_tests {
    use super::*;
    use krill_proto::control::SessionSearchMatchRange;

    #[test]
    fn merges_session_search_hits_and_upgrades_snippets_without_duplicates() {
        let existing = vec![VaultHit {
            agent: VaultAgent::Claude,
            id: "sess-1".into(),
            cwd: "/work/app".into(),
            modified: 100,
            title: "Initial".into(),
            summary: String::new(),
            snippet: String::new(),
            role: String::new(),
            score: 10,
        }];
        let extra = vec![
            SessionSearchHit {
                agent: "claude".into(),
                session_id: "sess-1".into(),
                cwd: "/work/app".into(),
                title: "Initial".into(),
                snippet: "Fixed OAuth refresh race".into(),
                role: "assistant".into(),
                match_ranges: vec![SessionSearchMatchRange { start: 6, end: 11 }],
                updated_at_ms: 100_000,
                score: 95,
                resume_command: "claude --resume sess-1".into(),
            },
            SessionSearchHit {
                agent: "codex".into(),
                session_id: "sess-2".into(),
                cwd: "/work/codex".into(),
                title: "Codex hit".into(),
                snippet: "Shared server ready".into(),
                role: "assistant".into(),
                match_ranges: Vec::new(),
                updated_at_ms: 200_000,
                score: 80,
                resume_command: "codex resume sess-2".into(),
            },
            SessionSearchHit {
                agent: "bot".into(),
                session_id: "krill-bot-log-7".into(),
                cwd: String::new(),
                title: "Bot log".into(),
                snippet: "Bot reply".into(),
                role: "assistant".into(),
                match_ranges: Vec::new(),
                updated_at_ms: 300_000,
                score: 50,
                resume_command: String::new(),
            },
        ];
        let merged = merge_session_search_into_vault(&existing, &extra);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].id, "sess-1");
        assert_eq!(merged[0].snippet, "Fixed OAuth refresh race");
        assert_eq!(merged[0].score, 95);
        assert_eq!(merged[1].agent, VaultAgent::Codex);
        assert_eq!(merged[1].id, "sess-2");
    }

    #[gpui::test]
    fn clearing_query_removes_daemon_session_search_hits_from_vault_and_projects(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::sync::Arc;

        cx.update(gpui_component::init);
        let (view, cx) = cx.add_window_view(|window, cx| Palette::new(Vec::new(), window, cx));
        cx.update(|window, cx| view.update(cx, |p, cx| p.focus(window, cx)));
        cx.run_until_parked();

        let base_hit = VaultHit {
            agent: VaultAgent::Claude,
            id: "base-1".into(),
            cwd: "/tmp/base-repo".into(),
            modified: 100,
            title: "Base session".into(),
            summary: String::new(),
            snippet: String::new(),
            role: String::new(),
            score: 10,
        };
        let mock_search: SessionSearchCall = Arc::new(|query, _, _, _| {
            Ok(vec![SessionSearchHit {
                agent: "claude".into(),
                session_id: "fts-only-1".into(),
                cwd: "/tmp/ephemeral-fts-repo".into(),
                title: format!("FTS {query}"),
                snippet: "oauth token refresh".into(),
                role: "assistant".into(),
                match_ranges: Vec::new(),
                updated_at_ms: 200_000,
                score: 90,
                resume_command: "claude --resume fts-only-1".into(),
            }])
        });

        cx.update(|_, cx| {
            view.update(cx, |p, cx| {
                p.set_session_search_enabled(true);
                p.session_search_call = Some(mock_search);
                p.set_vault_hits(vec![base_hit.clone()], cx);
            });
        });
        cx.run_until_parked();

        cx.simulate_input("oauth");
        cx.run_until_parked();
        cx.update(|_, cx| {
            let p = view.read(cx);
            assert!(p.vault_hits.iter().any(|h| h.id == "fts-only-1"));
            assert!(p.projects.iter().any(|proj| proj == "ephemeral-fts-repo"));
        });

        // Clear the query back to empty: daemon hits and their project chip must vanish.
        let input = cx.update(|_, cx| view.read(cx).input().clone());
        cx.update(|window, cx| {
            input.update(cx, |state, cx| state.set_value("", window, cx));
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            let p = view.read(cx);
            assert!(p.session_search_hits().is_empty());
            assert_eq!(p.vault_hits, vec![base_hit]);
            assert!(
                !p.projects.iter().any(|proj| proj == "ephemeral-fts-repo"),
                "clearing query must purge daemon-only project chips"
            );
            assert!(
                p.vault_matches().all(|h| h.id != "fts-only-1"),
                "clearing query must remove daemon-only hits from vault_matches"
            );
        });
    }

    #[gpui::test]
    fn project_scope_multi_worktree_and_filter_changes_rerun_session_search(
        cx: &mut gpui::TestAppContext,
    ) {
        use std::sync::{Arc, Mutex};
        type RecordedSearchCalls = Vec<(String, Option<String>, Option<String>)>;

        cx.update(gpui_component::init);
        let (view, cx) = cx.add_window_view(|window, cx| Palette::new(Vec::new(), window, cx));
        cx.update(|window, cx| view.update(cx, |p, cx| p.focus(window, cx)));
        cx.run_until_parked();

        let recorded: Arc<Mutex<RecordedSearchCalls>> = Arc::new(Mutex::new(Vec::new()));
        let recorded_bg = Arc::clone(&recorded);
        let mock_search: SessionSearchCall = Arc::new(move |query, agent, cwd, _| {
            recorded_bg
                .lock()
                .unwrap()
                .push((query.to_owned(), agent, cwd));
            Ok(vec![
                SessionSearchHit {
                    agent: "claude".into(),
                    session_id: "wt1-hit".into(),
                    cwd: "/work/repo-wt1".into(),
                    title: "WT1 oauth fix".into(),
                    snippet: "oauth in wt1".into(),
                    role: "assistant".into(),
                    match_ranges: Vec::new(),
                    updated_at_ms: 100_000,
                    score: 80,
                    resume_command: "claude --resume wt1-hit".into(),
                },
                SessionSearchHit {
                    agent: "codex".into(),
                    session_id: "wt2-hit".into(),
                    cwd: "/work/repo-wt2".into(),
                    title: "WT2 oauth fix".into(),
                    snippet: "oauth in wt2".into(),
                    role: "assistant".into(),
                    match_ranges: Vec::new(),
                    updated_at_ms: 200_000,
                    score: 95,
                    resume_command: "codex resume wt2-hit".into(),
                },
                SessionSearchHit {
                    agent: "claude".into(),
                    session_id: "unrelated-hit".into(),
                    cwd: "/work/other-project".into(),
                    title: "Unrelated oauth".into(),
                    snippet: "oauth elsewhere".into(),
                    role: "assistant".into(),
                    match_ranges: Vec::new(),
                    updated_at_ms: 300_000,
                    score: 99,
                    resume_command: "claude --resume unrelated-hit".into(),
                },
            ])
        });

        cx.update(|_, cx| {
            view.update(cx, |p, cx| {
                p.set_session_search_enabled(true);
                p.session_search_call = Some(mock_search);
                p.set_scope_paths(
                    Some("/work/repo-wt1".into()),
                    vec!["/work/repo-wt1".into(), "/work/repo-wt2".into()],
                    cx,
                );
            });
        });
        cx.run_until_parked();

        // Start in All scope, type query, then switch scope to Project and agent filter to Codex.
        cx.simulate_input("oauth");
        cx.run_until_parked();
        assert_eq!(recorded.lock().unwrap().len(), 1);

        cx.update(|_, cx| {
            view.update(cx, |p, cx| p.set_scope(VaultScope::Project, cx));
        });
        cx.run_until_parked();
        {
            let calls = recorded.lock().unwrap();
            assert_eq!(
                calls.len(),
                2,
                "set_scope must immediately re-run daemon session search"
            );
            assert_eq!(
                calls[1].2, None,
                "Project scope with multiple worktrees must omit single-cwd RPC filter"
            );
        }
        cx.update(|_, cx| {
            let p = view.read(cx);
            let matched_ids: Vec<&str> = p.vault_matches().map(|h| h.id.as_str()).collect();
            assert!(
                matched_ids.contains(&"wt1-hit") && matched_ids.contains(&"wt2-hit"),
                "Project scope with multiple worktrees must include hits from the second worktree: {matched_ids:?}"
            );
            assert!(
                !matched_ids.contains(&"unrelated-hit"),
                "Project scope must exclude hits outside project_paths: {matched_ids:?}"
            );
        });

        cx.update(|_, cx| {
            view.update(cx, |p, cx| p.set_agent_filter(Some(VaultAgent::Codex), cx));
        });
        cx.run_until_parked();
        {
            let calls = recorded.lock().unwrap();
            assert_eq!(
                calls.len(),
                3,
                "set_agent_filter must immediately re-run daemon session search"
            );
            assert_eq!(calls[2].1.as_deref(), Some("codex"));
        }
    }
}
