//! OWE-733(MK-179): 오른쪽 사이드바 `Search` 탭(`⌘⇧F`) — 워크스페이스 코드 전문 검색 엔진,
//! 옵션 토글(대소문자·단어 단위·정규식·포함/제외 glob), 파일별 그룹화 가상 리스트(`uniform_list`),
//! 결과 행 클릭 시 중앙 코드 에디터(`MK-119`)의 해당 줄·열로 즉시 이동하는 통합 모듈.
//!
//! - UI 배치 및 검색 결과 트리 동작 참고:
//!   `.ref/orca/src/renderer/src/components/right-sidebar/SearchResultsPane.tsx`,
//!   `.ref/orca/src/renderer/src/components/right-sidebar/SearchQueryRow.tsx`,
//!   `.ref/orca/src/renderer/src/components/right-sidebar/SearchFilters.tsx`,
//!   `.ref/orca/src/renderer/src/components/right-sidebar/SearchResultItems.tsx`,
//!   `.ref/orca/src/main/ipc/text-search.ts`
//!   (Copyright (c) 2026 Lovecast Inc., MIT License, `.ref/orca/LICENSE`).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui::{
    ClipboardItem, Context, ElementId, Entity, FontWeight, MouseButton, SharedString, Subscription,
    Task, UniformListScrollHandle, Window, div, prelude::*, px, uniform_list,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_component::{Icon, IconName, Selectable as _, Sizable as _};

use super::{OpenFile, OpenFileAt, Panel, Reap, text};
use crate::ui;

const MAX_TOTAL_READ_BYTES: u64 = 64 * 1024 * 1024;

struct SearchCancel(Arc<AtomicBool>);
impl Drop for SearchCancel {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

struct SearchBudget {
    deadline: Instant,
    cancel: Arc<AtomicBool>,
    nodes: usize,
    bytes: u64,
    truncated: bool,
}
impl SearchBudget {
    fn new(cancel: Arc<AtomicBool>) -> Self {
        Self {
            deadline: Instant::now() + RG_TIMEOUT,
            cancel,
            nodes: 0,
            bytes: 0,
            truncated: false,
        }
    }
    fn stopped(&mut self) -> bool {
        let stopped = self.cancel.load(Ordering::Relaxed) || Instant::now() >= self.deadline;
        self.truncated |= stopped;
        stopped
    }
    fn node(&mut self) -> bool {
        self.nodes = self.nodes.saturating_add(1);
        self.truncated |= self.nodes > 50_000;
        self.stopped() || self.nodes > 50_000
    }
}

/// 검색 결과 최대 매치 수(상한 도달 시 `truncated = true`).
pub const DEFAULT_MAX_RESULTS: usize = 2_000;

/// 단일 파일당 표시할 최대 매치 수. lockfile·로그 등 노이즈 파일 하나가 전체 예산을
/// 독점해 다른 파일 결과를 굶기지 않게 파일별로 상한을 둔다.
pub const DEFAULT_MAX_MATCHES_PER_FILE: usize = 50;

/// `rg --max-columns` 열 상한(minified 단일 줄 폭주 방지).
const RG_MAX_COLUMNS: usize = 2_048;

/// 폴백 검색기가 정규식에 넘기는 단일 줄 최대 바이트 수(16 KiB).
const MAX_LINE_BYTES: usize = 16 * 1024;

/// 검색 대상 단일 파일 최대 크기(에디터 한도와 동일한 4 MiB).
const MAX_SEARCH_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// 폴백 워커가 스캔할 최대 파일 수.
const MAX_FALLBACK_FILES: usize = 10_000;
const MAX_FALLBACK_READ_BYTES: u64 = MAX_TOTAL_READ_BYTES;

/// `rg --json` 표준 출력 최대 바이트 상한(16 MiB).
const MAX_RG_STDOUT_BYTES: usize = 16 * 1024 * 1024;

/// `rg` 프로세스 실행 제한 시간.
const RG_TIMEOUT: Duration = Duration::from_secs(5);

/// 워크스페이스 검색 입력 디바운스 지연 시간(키 입력마다 `rg`/스캔 중복 스폰 방지).
pub const SEARCH_DEBOUNCE: Duration = Duration::from_millis(150);

/// `git check-ignore` 프로세스 실행 제한 시간.
const GIT_IGNORE_TIMEOUT: Duration = Duration::from_secs(2);

/// `git check-ignore` 표준 출력 최대 바이트 상한(2 MiB).
const MAX_GIT_IGNORE_STDOUT_BYTES: usize = 2 * 1024 * 1024;

/// 결과 줄 미리보기 최대 문자 수.
const MAX_PREVIEW_CHARS: usize = 300;

/// 긴 줄에서 매치 시작 위치 앞쪽에 유지할 문맥 문자 수(패널 확대 시 노출 가능한 앞 문맥 상한).
const PREVIEW_CONTEXT_BEFORE: usize = 120;

/// 스크롤 뷰포트 폭 측정 전 기본 검색 패널 행 폭(우측 사이드바 기본 폭 `280pt`).
const DEFAULT_SEARCH_ROW_WIDTH_PX: f32 = 280.0;

/// 매치 행의 좌우 여백·줄 번호 열·간격·하이라이트 패딩 합계(여유 마진 포함, px).
const MATCH_ROW_CHROME_PX: f32 = 76.0;

/// 매우 좁은 패널에서도 보장할 최소 미리보기 열 수.
const MIN_MATCH_PREVIEW_COLS: usize = 12;

/// 앞 문맥 생략 시 뒤 문맥(`after`) 노출을 위해 예약할 최대 열 수.
const AFTER_CONTEXT_RESERVE_COLS: usize = 6;

/// 가상 리스트 행 높이(px).
const ROW_HEIGHT: f32 = 24.0;

/// 워크스페이스 전문 검색 옵션.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchOptions {
    pub query: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub use_regex: bool,
    pub include_pattern: String,
    pub exclude_pattern: String,
    pub max_results: usize,
    pub max_matches_per_file: usize,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            query: String::new(),
            case_sensitive: false,
            whole_word: false,
            use_regex: false,
            include_pattern: String::new(),
            exclude_pattern: String::new(),
            max_results: DEFAULT_MAX_RESULTS,
            max_matches_per_file: DEFAULT_MAX_MATCHES_PER_FILE,
        }
    }
}

/// 단일 검색 일치 항목.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchMatch {
    /// 1-based 줄 번호.
    pub line: u32,
    /// 1-based 문자(char) 열 번호.
    pub column: u32,
    /// 일치 구간의 문자(char) 길이.
    pub match_length: u32,
    /// 줄 텍스트 미리보기(제어 문자 공백 치환, 최대 300자).
    pub line_content: String,
}

/// 파일별 검색 결과 그룹.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchFileResult {
    pub path: PathBuf,
    pub relative_path: String,
    pub matches: Vec<SearchMatch>,
    /// 파일별 상한을 넘어 생략된 매치 수(정확한 개수 또는 조기 중단 시 최소 하한 `>= 1`).
    pub omitted_matches: usize,
    /// 이 파일이 파일별 매치 상한에 도달했는지 여부.
    pub capped: bool,
}

/// 전체 워크스페이스 검색 결과.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchResult {
    pub files: Vec<SearchFileResult>,
    pub total_matches: usize,
    pub truncated: bool,
}

/// `uniform_list` 가상화를 위한 평탄화된 검색 결과 행.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchRow {
    FileHeader {
        file_idx: usize,
        path: PathBuf,
        relative_path: String,
        file_name: String,
        dir_path: String,
        match_count: usize,
        capped: bool,
        collapsed: bool,
    },
    Match {
        file_idx: usize,
        match_idx: usize,
        path: PathBuf,
        relative_path: String,
        hit: SearchMatch,
    },
    FileTruncated {
        file_idx: usize,
        omitted: usize,
    },
}

/// 우측 패널 내 워크스페이스 검색 상태.
pub struct WorkspaceSearch {
    pub(crate) repo: PathBuf,
    /// 원격 호스트 작업공간이면 `true`: 로컬 `rg`·디렉터리 워크를 돌리지 않는다(APP-F05).
    pub(crate) remote: bool,
    pub(crate) options: SearchOptions,
    pub(crate) result: SearchResult,
    pub(crate) collapsed_files: BTreeSet<String>,
    pub(crate) rows: Vec<SearchRow>,
    pub(crate) selected_row: Option<usize>,
    pub(crate) error: Option<String>,
    pub(crate) searching: bool,
    pub(crate) generation: u64,
    pub(crate) search_task: Option<Task<()>>,
    cancel: Option<SearchCancel>,
    pub(crate) scroll: UniformListScrollHandle,
    pub(crate) query_input: Option<Entity<InputState>>,
    pub(crate) query_sub: Option<Subscription>,
    pub(crate) include_input: Option<Entity<InputState>>,
    pub(crate) include_sub: Option<Subscription>,
    pub(crate) exclude_input: Option<Entity<InputState>>,
    pub(crate) exclude_sub: Option<Subscription>,
    #[cfg(test)]
    pub(crate) rendered_rows: usize,
}

impl std::fmt::Debug for WorkspaceSearch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceSearch")
            .field("repo", &self.repo)
            .field("options", &self.options)
            .field("result", &self.result)
            .field("selected_row", &self.selected_row)
            .field("searching", &self.searching)
            .finish_non_exhaustive()
    }
}

impl WorkspaceSearch {
    #[must_use]
    pub fn new(repo: PathBuf) -> Self {
        Self {
            repo,
            remote: false,
            options: SearchOptions::default(),
            result: SearchResult::default(),
            collapsed_files: BTreeSet::new(),
            rows: Vec::new(),
            selected_row: None,
            error: None,
            searching: false,
            generation: 0,
            search_task: None,
            cancel: None,
            scroll: UniformListScrollHandle::new(),
            query_input: None,
            query_sub: None,
            include_input: None,
            include_sub: None,
            exclude_input: None,
            exclude_sub: None,
            #[cfg(test)]
            rendered_rows: 0,
        }
    }

    pub fn set_repo(&mut self, repo: PathBuf, active: bool) {
        if self.repo == repo {
            return;
        }
        self.repo = repo;
        self.reset_results(active);
    }

    /// 같은 경로라도 호스트가 바뀌면 다른 저장소다. 이전 호스트의 결과를 버린다.
    pub(crate) fn set_remote(&mut self, remote: bool, active: bool) {
        if self.remote == remote {
            return;
        }
        self.remote = remote;
        self.reset_results(active);
    }

    fn reset_results(&mut self, active: bool) {
        self.collapsed_files.clear();
        self.selected_row = None;
        self.error = None;
        self.generation = self.generation.wrapping_add(1);
        self.cancel = None;
        self.search_task = None;
        self.searching = active && !self.remote && !self.options.query.trim().is_empty();
        self.result = SearchResult::default();
        self.rows.clear();
    }

    pub fn toggle_file_collapse(&mut self, relative_path: &str) {
        if !self.collapsed_files.remove(relative_path) {
            self.collapsed_files.insert(relative_path.to_owned());
        }
        self.rebuild_rows();
    }

    pub fn collapse_all(&mut self) {
        let all_collapsed = !self.result.files.is_empty()
            && self
                .result
                .files
                .iter()
                .all(|file| self.collapsed_files.contains(&file.relative_path));
        if all_collapsed {
            self.collapsed_files.clear();
        } else {
            for file in &self.result.files {
                self.collapsed_files.insert(file.relative_path.clone());
            }
        }
        self.rebuild_rows();
    }

    pub(crate) fn rebuild_rows(&mut self) {
        let prev_selection = self.selected_row.and_then(|ix| match self.rows.get(ix) {
            Some(
                SearchRow::FileHeader { file_idx, .. } | SearchRow::FileTruncated { file_idx, .. },
            ) => Some((*file_idx, None)),
            Some(SearchRow::Match {
                file_idx,
                match_idx,
                ..
            }) => Some((*file_idx, Some(*match_idx))),
            None => None,
        });
        self.rows.clear();
        for (file_idx, file) in self.result.files.iter().enumerate() {
            let collapsed = self.collapsed_files.contains(&file.relative_path);
            let (file_name, dir_path) = split_file_and_dir(&file.relative_path);
            self.rows.push(SearchRow::FileHeader {
                file_idx,
                path: file.path.clone(),
                relative_path: file.relative_path.clone(),
                file_name,
                dir_path,
                match_count: file.matches.len(),
                capped: file.capped,
                collapsed,
            });
            if !collapsed {
                for (match_idx, hit) in file.matches.iter().enumerate() {
                    self.rows.push(SearchRow::Match {
                        file_idx,
                        match_idx,
                        path: file.path.clone(),
                        relative_path: file.relative_path.clone(),
                        hit: hit.clone(),
                    });
                }
                if file.capped {
                    self.rows.push(SearchRow::FileTruncated {
                        file_idx,
                        omitted: file.omitted_matches,
                    });
                }
            }
        }
        self.selected_row = prev_selection.and_then(|(target_file, target_match)| {
            if let Some(target_match) = target_match
                && let Some(ix) = self.rows.iter().position(|row| {
                    matches!(
                        row,
                        SearchRow::Match {
                            file_idx,
                            match_idx,
                            ..
                        } if *file_idx == target_file && *match_idx == target_match
                    )
                })
            {
                return Some(ix);
            }
            self.rows.iter().position(|row| {
                matches!(
                    row,
                    SearchRow::FileHeader { file_idx, .. } if *file_idx == target_file
                )
            })
        });
    }
}

fn split_file_and_dir(relative_path: &str) -> (String, String) {
    match relative_path.rsplit_once('/') {
        Some((dir, name)) => (name.to_owned(), dir.to_owned()),
        None => (relative_path.to_owned(), String::new()),
    }
}

/// 쉼표(`,`)로 구분된 glob 필터 문자열을 정규화된 패턴 목록으로 파싱한다.
#[must_use]
pub fn parse_glob_patterns(raw: &str) -> Vec<String> {
    raw.split(',')
        .filter_map(|part| {
            let normalized = part.trim().replace('\\', "/");
            let trimmed = normalized
                .trim_start_matches("./")
                .trim_start_matches('/')
                .trim();
            if trimmed.is_empty() {
                return None;
            }
            if let Some(prefix) = trimmed.strip_suffix('/') {
                if prefix.is_empty() {
                    None
                } else {
                    Some(format!("{prefix}/**"))
                }
            } else {
                Some(trimmed.to_owned())
            }
        })
        .collect()
}

/// 워크트리 루트에서 옵션을 적용해 전문 검색을 수행한다.
/// `rg`(`ripgrep`)를 우선 사용하며, 바이너리를 찾을 수 없으면 순수 Rust 폴백 검색기를 실행한다.
///
/// # Errors
/// 정규식 구문 오류 등으로 검색 자체가 실패한 경우 오류 메시지를 반환한다.
pub fn search_worktree(root: &Path, options: &SearchOptions) -> Result<SearchResult, String> {
    search_worktree_control(root, options, Arc::new(AtomicBool::new(false)))
}

fn search_worktree_control(
    root: &Path,
    options: &SearchOptions,
    cancel: Arc<AtomicBool>,
) -> Result<SearchResult, String> {
    let mut budget = SearchBudget::new(cancel);
    if options.query.is_empty() {
        return Ok(SearchResult::default());
    }
    if !root.exists() {
        return Ok(SearchResult::default());
    }
    let matcher = LineMatcher::compile(options)?;
    if let Some(rg_bin) = find_rg_binary() {
        match search_with_rg_control(
            &rg_bin,
            root,
            options,
            RG_TIMEOUT,
            MAX_RG_STDOUT_BYTES,
            &budget.cancel,
        ) {
            Ok(result) => return Ok(result),
            Err(RgError::Unavailable) => {}
            Err(RgError::Execution(msg)) => return Err(msg),
        }
    }
    Ok(search_worktree_fallback_with_matcher(
        root,
        options,
        &matcher,
        &mut budget,
    ))
}

/// 순수 Rust 파일 워커 기반 전문 검색(테스트 및 `rg` 미설치 환경용).
///
/// # Errors
/// 정규식 구문 오류 시 오류 메시지를 반환한다.
pub fn search_worktree_fallback(
    root: &Path,
    options: &SearchOptions,
) -> Result<SearchResult, String> {
    if options.query.is_empty() || !root.exists() {
        return Ok(SearchResult::default());
    }
    let matcher = LineMatcher::compile(options)?;
    let mut budget = SearchBudget::new(Arc::new(AtomicBool::new(false)));
    Ok(search_worktree_fallback_with_matcher(
        root,
        options,
        &matcher,
        &mut budget,
    ))
}

/// 폴백 검색의 줄 매처. `rg`의 기본 엔진과 같은 Rust `regex` 문법으로 컴파일해 `rg` 유무와 무관하게
/// 같은 의미로 매칭한다(APP-F06: `(?i)`·`|`·`{m,n}`·그룹 반복). 선형 시간 엔진이라 줄 길이에 비례한
/// 시간만 쓰고, 컴파일 크기 상한으로 메모리를 묶는다.
struct LineMatcher(regex::Regex);

/// 컴파일된 정규식·DFA 캐시 상한(바이트). 넘는 패턴은 컴파일 오류로 거부한다.
const MAX_REGEX_COMPILED_BYTES: usize = 1 << 20;

impl LineMatcher {
    fn compile(options: &SearchOptions) -> Result<Self, String> {
        let mut pattern = if options.use_regex {
            options.query.clone()
        } else {
            regex::escape(&options.query)
        };
        if options.whole_word {
            // `rg -w`와 같은 반쪽 단어 경계: 매치 앞 글자가 단어 문자가 아니고(또는 줄 시작) 뒤 글자가 단어
            // 문자가 아니면(또는 줄 끝) 된다. `\b`는 패턴이 비단어 문자로 시작·끝나면(`foo()`·`--flag`·`$VAR`)
            // 거꾸로 단어 문자를 요구해 rg와 어긋났다(APP-F06). 교대(`foo|foobar`)는 엔진이 경계까지 맞춰 고른다.
            pattern = format!(r"\b{{start-half}}(?:{pattern})\b{{end-half}}");
        }
        regex::RegexBuilder::new(&pattern)
            .case_insensitive(!options.case_sensitive)
            .size_limit(MAX_REGEX_COMPILED_BYTES)
            .dfa_size_limit(MAX_REGEX_COMPILED_BYTES)
            .build()
            .map(Self)
            .map_err(|e| e.to_string())
    }

    fn find_spans(
        &self,
        raw_line: &str,
        budget: &mut SearchBudget,
        limit: usize,
    ) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        if budget.stopped() {
            return out;
        }
        for (i, m) in self.0.find_iter(raw_line).enumerate() {
            if out.len() >= limit || (i.is_multiple_of(64) && budget.stopped()) {
                break;
            }
            if m.start() < m.end() {
                out.push((m.start(), m.end()));
            }
        }
        out
    }
}

#[derive(Debug)]
pub(crate) enum RgError {
    Unavailable,
    Execution(String),
}

fn find_rg_binary() -> Option<PathBuf> {
    find_rg_binary_in(
        std::env::var_os("PATH").as_deref(),
        if cfg!(windows) {
            &[]
        } else {
            &[
                "/opt/homebrew/bin/rg",
                "/usr/local/bin/rg",
                "/usr/bin/rg",
                "/opt/local/bin/rg",
            ]
        },
    )
}

// Windows는 PATHEXT의 셸 래퍼 대신 네이티브 실행파일을 직접 실행한다.
// 환경을 인자로 받아 테스트가 프로세스 전역 환경을 바꾸지 않게 한다.
fn find_rg_binary_in(path: Option<&std::ffi::OsStr>, fallbacks: &[&str]) -> Option<PathBuf> {
    let name = if cfg!(windows) { "rg.exe" } else { "rg" };
    path.into_iter()
        .flat_map(std::env::split_paths)
        .map(|dir| dir.join(name))
        .chain(fallbacks.iter().map(PathBuf::from))
        .find(|candidate| rg_executable(candidate))
}

fn rg_executable(path: &Path) -> bool {
    path.metadata().is_ok_and(|metadata| {
        if !metadata.is_file() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            metadata.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        {
            true
        }
    })
}

#[cfg(test)]
mod rg_discovery_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "krill-rg-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }
        fn binary(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, b"fixture").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            path
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    #[test]
    fn rg_discovery_native_name_and_path_precedence() {
        let first = Fixture::new();
        let second = Fixture::new();
        let native = if cfg!(windows) { "rg.exe" } else { "rg" };
        first.binary(if cfg!(windows) { "rg" } else { "rg.exe" });
        first.binary("rg.cmd");
        let selected = second.binary(native);
        let path = std::env::join_paths([&first.0, &second.0]).unwrap();
        assert_eq!(find_rg_binary_in(Some(&path), &[]), Some(selected));
        let preferred = first.binary(native);
        assert_eq!(find_rg_binary_in(Some(&path), &[]), Some(preferred));
    }

    #[test]
    fn rg_discovery_missing_directory_and_explicit_fallback() {
        let fixture = Fixture::new();
        let native = if cfg!(windows) { "rg.exe" } else { "rg" };
        fs::create_dir(fixture.0.join(native)).unwrap();
        let path = std::env::join_paths([&fixture.0]).unwrap();
        assert_eq!(find_rg_binary_in(Some(&path), &[]), None);
        assert_eq!(find_rg_binary_in(None, &[]), None);
        let fallback = fixture.binary("fallback-rg");
        assert_eq!(
            find_rg_binary_in(Some(&path), &[fallback.to_str().unwrap()]),
            Some(fallback)
        );
    }

    #[cfg(unix)]
    #[test]
    fn rg_discovery_skips_non_executable_files() {
        use std::os::unix::fs::PermissionsExt as _;
        let fixture = Fixture::new();
        let binary = fixture.binary("rg");
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o644)).unwrap();
        let path = std::env::join_paths([&fixture.0]).unwrap();
        assert_eq!(find_rg_binary_in(Some(&path), &[]), None);
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "Owning the task cancels its pipe IO on every return path via Drop"
)]
fn finish_search_pipe<T: Send + 'static>(
    task: crate::process_io::PipeTask<T>,
    deadline: Instant,
    cancel: &AtomicBool,
) -> std::io::Result<T> {
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        if let Some(result) = task.try_finish() {
            return result;
        }
        if Instant::now() >= deadline {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[cfg(all(test, unix))]
pub(crate) fn search_with_rg_limits(
    rg_bin: &Path,
    root: &Path,
    options: &SearchOptions,
    timeout: Duration,
    max_stdout_bytes: usize,
) -> Result<SearchResult, RgError> {
    search_with_rg_control(
        rg_bin,
        root,
        options,
        timeout,
        max_stdout_bytes,
        &AtomicBool::new(false),
    )
}

fn search_with_rg_control(
    rg_bin: &Path,
    root: &Path,
    options: &SearchOptions,
    timeout: Duration,
    max_stdout_bytes: usize,
    cancel: &AtomicBool,
) -> Result<SearchResult, RgError> {
    if cancel.load(Ordering::Relaxed) {
        return Ok(SearchResult {
            truncated: true,
            ..SearchResult::default()
        });
    }
    let max_results = if options.max_results == 0 {
        DEFAULT_MAX_RESULTS
    } else {
        options.max_results
    };
    let max_per_file = if options.max_matches_per_file == 0 {
        DEFAULT_MAX_MATCHES_PER_FILE
    } else {
        options.max_matches_per_file
    };
    let max_count = max_per_file.min(max_results).saturating_add(1).to_string();
    let max_columns = RG_MAX_COLUMNS.to_string();
    let include_globs = parse_glob_patterns(&options.include_pattern);
    let exclude_globs = parse_glob_patterns(&options.exclude_pattern);

    let mut cmd = crate::platform::background_command(rg_bin);
    cmd.current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .args([
            "--no-config",
            "--json",
            "--line-number",
            "--column",
            "--hidden",
            "--max-filesize",
            "4M",
            "--max-columns",
            &max_columns,
            "--max-columns-preview",
            "--max-count",
            &max_count,
            "--color",
            "never",
            "--glob",
            "!.git",
            "--glob",
            "!.git/**",
        ]);

    if options.case_sensitive {
        cmd.arg("--case-sensitive");
    } else {
        cmd.arg("--ignore-case");
    }
    if options.whole_word {
        cmd.arg("--word-regexp");
    }
    if !options.use_regex {
        cmd.arg("--fixed-strings");
    }
    for glob in &include_globs {
        cmd.arg("--glob").arg(glob);
        if !glob.contains('/') && !glob.contains('*') && !glob.contains('?') {
            cmd.arg("--glob").arg(format!("**/{glob}/**"));
        }
    }
    for glob in &exclude_globs {
        cmd.arg("--glob").arg(format!("!{glob}"));
        if !glob.contains('/') && !glob.contains('*') && !glob.contains('?') {
            cmd.arg("--glob").arg(format!("!**/{glob}/**"));
        }
    }
    cmd.arg("--").arg(&options.query).arg(".");

    let spawned = cmd.spawn().map_err(|_| RgError::Unavailable)?;
    let mut child = Reap(spawned);
    let stdout = child
        .0
        .stdout
        .take()
        .ok_or_else(|| RgError::Execution("missing rg stdout".to_owned()))?;

    let cap = u64::try_from(max_stdout_bytes)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let deadline = Instant::now() + timeout;
    let reader = crate::process_io::read(stdout, cap, deadline)
        .map_err(|error| RgError::Execution(error.to_string()))?;
    let mut exit_code = None;
    let mut timed_out = false;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(SearchResult {
                truncated: true,
                ..SearchResult::default()
            });
        }
        match child.0.try_wait() {
            Ok(Some(status)) => {
                exit_code = status.code();
                break;
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            Ok(None) => {
                timed_out = true;
                child.0.kill().ok();
                child.0.wait().ok();
                break;
            }
            Err(e) => return Err(RgError::Execution(e.to_string())),
        }
    }
    child.0.kill().ok();
    child.0.wait().ok();

    let captured = finish_search_pipe(reader, deadline + Duration::from_millis(50), cancel)
        .map_err(|error| RgError::Execution(error.to_string()))?;
    timed_out |= captured.timed_out;
    let mut output = captured.bytes;

    if exit_code == Some(2) && output.is_empty() && !timed_out {
        return Err(RgError::Execution("invalid search pattern".to_owned()));
    }

    let stdout_capped = output.len() >= max_stdout_bytes;
    if output.len() > max_stdout_bytes {
        output.truncate(max_stdout_bytes);
    }

    let mut result = parse_rg_json_lines(root, &output, max_results, max_per_file);
    if timed_out || stdout_capped {
        result.truncated = true;
    }
    Ok(result)
}

#[derive(serde::Deserialize)]
struct RgEnvelope<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(borrow)]
    data: Option<RgMatchData<'a>>,
}

#[derive(serde::Deserialize)]
struct RgMatchData<'a> {
    #[serde(borrow)]
    path: Option<RgText<'a>>,
    #[serde(borrow)]
    lines: Option<RgText<'a>>,
    line_number: Option<u32>,
    #[serde(default)]
    submatches: Vec<RgSubmatch>,
}

#[derive(serde::Deserialize)]
struct RgText<'a> {
    #[serde(borrow)]
    text: Option<std::borrow::Cow<'a, str>>,
}

#[derive(serde::Deserialize)]
struct RgSubmatch {
    start: usize,
    end: usize,
}

#[derive(Default)]
struct RgFileGroup {
    matches: Vec<SearchMatch>,
    omitted_matches: usize,
    capped: bool,
}

fn parse_rg_json_lines(
    root: &Path,
    stdout: &[u8],
    max_results: usize,
    max_per_file: usize,
) -> SearchResult {
    let mut grouped: BTreeMap<String, RgFileGroup> = BTreeMap::new();
    let mut total_matches = 0usize;
    let mut global_truncated = false;
    let mut parse_truncated = false;

    for raw_line in stdout.split(|&b| b == b'\n') {
        if raw_line.is_empty() {
            continue;
        }
        let Ok(envelope) = serde_json::from_slice::<RgEnvelope<'_>>(raw_line) else {
            parse_truncated = true;
            continue;
        };
        if envelope.kind != "match" {
            continue;
        }
        let Some(data) = envelope.data else {
            continue;
        };
        let Some(rel_raw) = data.path.and_then(|p| p.text) else {
            continue;
        };
        let Some(line_text) = data.lines.and_then(|l| l.text) else {
            continue;
        };
        let line_number = data.line_number.unwrap_or(1);
        let rel = normalize_rel_path(&rel_raw);
        if rel.is_empty() {
            continue;
        }
        let clean_line = line_text.trim_end_matches(['\r', '\n']);
        let mut cursor = (clean_line.len() <= MAX_LINE_BYTES).then(LineColCursor::default);
        let entry = grouped.entry(rel).or_default();
        for sub in data.submatches {
            if entry.matches.len() >= max_per_file {
                entry.capped = true;
                entry.omitted_matches = entry.omitted_matches.saturating_add(1);
                continue;
            }
            if total_matches >= max_results {
                global_truncated = true;
                break;
            }
            let exact_col0 = cursor.as_mut().map(|c| c.col_at(clean_line, sub.start));
            let hit = match_from_byte_span_with_col(
                clean_line,
                line_number,
                sub.start,
                sub.end,
                exact_col0,
            );
            entry.matches.push(hit);
            total_matches = total_matches.saturating_add(1);
        }
        if global_truncated {
            break;
        }
    }

    let mut any_capped = false;
    let files = grouped
        .into_iter()
        .filter(|(_, group)| !group.matches.is_empty())
        .map(|(relative_path, mut group)| {
            group.matches.sort_by_key(|m| (m.line, m.column));
            any_capped |= group.capped;
            SearchFileResult {
                path: root.join(&relative_path),
                relative_path,
                matches: group.matches,
                omitted_matches: group.omitted_matches,
                capped: group.capped,
            }
        })
        .collect();

    SearchResult {
        files,
        total_matches,
        truncated: global_truncated || parse_truncated || any_capped,
    }
}

fn normalize_rel_path(raw: &str) -> String {
    let replaced = raw.replace('\\', "/");
    replaced
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_owned()
}

fn floor_char_boundary_idx(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn ceil_char_boundary_idx(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// Advances across sorted byte offsets on a single bounded line in `O(line_len)` total time.
#[derive(Default)]
struct LineColCursor {
    byte_idx: usize,
    char_col: usize,
}

impl LineColCursor {
    fn col_at(&mut self, clean_line: &str, target_byte: usize) -> usize {
        let clamped = floor_char_boundary_idx(clean_line, target_byte);
        if clamped < self.byte_idx {
            self.byte_idx = 0;
            self.char_col = 0;
        }
        if clamped > self.byte_idx {
            let segment = clean_line.get(self.byte_idx..clamped).unwrap_or("");
            self.char_col = self.char_col.saturating_add(segment.chars().count());
            self.byte_idx = clamped;
        }
        self.char_col
    }
}

fn preview_window_start(col0: usize, len_chars: usize) -> usize {
    if col0.saturating_add(len_chars) <= MAX_PREVIEW_CHARS {
        0
    } else {
        col0.saturating_sub(PREVIEW_CONTEXT_BEFORE)
    }
}

/// Guaranteed O(1) per-match preview extraction using a bounded UTF-8 window around
/// `byte_start..byte_end` instead of scanning the entire line from byte 0.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "used by unit tests and internal wrapper")
)]
fn match_from_byte_span(
    raw_line: &str,
    line_number: u32,
    byte_start: usize,
    byte_end: usize,
) -> SearchMatch {
    let clean_line = raw_line.trim_end_matches(['\r', '\n']);
    match_from_byte_span_with_col(clean_line, line_number, byte_start, byte_end, None)
}

fn match_from_byte_span_with_col(
    clean_line: &str,
    line_number: u32,
    byte_start: usize,
    byte_end: usize,
    exact_col0: Option<usize>,
) -> SearchMatch {
    let clamped_start = floor_char_boundary_idx(clean_line, byte_start);
    let clamped_end = ceil_char_boundary_idx(clean_line, byte_end.max(clamped_start));
    let len_chars = clean_line
        .get(clamped_start..clamped_end)
        .map_or(0, |s| s.chars().count());

    let col0 = if let Some(exact) = exact_col0 {
        exact
    } else if clamped_start <= MAX_PREVIEW_CHARS * 4 {
        clean_line
            .get(..clamped_start)
            .map_or(0, |s| s.chars().count())
    } else {
        // Beyond 4 * MAX_PREVIEW_CHARS bytes, col0 >= MAX_PREVIEW_CHARS is guaranteed, so
        // preview_window_start(col0, len_chars) == col0 - PREVIEW_CONTEXT_BEFORE and
        // split_highlighted_preview aligns the match at char index PREVIEW_CONTEXT_BEFORE.
        clamped_start
    };

    let window_start = preview_window_start(col0, len_chars);
    let window_byte_start = if window_start == 0 {
        0
    } else {
        let chars_before = col0.saturating_sub(window_start);
        if chars_before == 0 {
            clamped_start
        } else {
            clean_line
                .get(..clamped_start)
                .unwrap_or("")
                .char_indices()
                .rev()
                .nth(chars_before - 1)
                .map_or(0, |(idx, _)| idx)
        }
    };

    let preview: String = clean_line
        .get(window_byte_start..)
        .unwrap_or("")
        .chars()
        .take(MAX_PREVIEW_CHARS)
        .map(|c| if c == '\t' || c.is_control() { ' ' } else { c })
        .collect();

    SearchMatch {
        line: line_number.max(1),
        column: u32::try_from(col0.saturating_add(1)).unwrap_or(u32::MAX),
        match_length: u32::try_from(len_chars).unwrap_or(u32::MAX),
        line_content: preview,
    }
}

fn search_worktree_fallback_with_matcher(
    root: &Path,
    options: &SearchOptions,
    matcher: &LineMatcher,
    budget: &mut SearchBudget,
) -> SearchResult {
    let max_results = if options.max_results == 0 {
        DEFAULT_MAX_RESULTS
    } else {
        options.max_results
    };
    let max_per_file = if options.max_matches_per_file == 0 {
        DEFAULT_MAX_MATCHES_PER_FILE
    } else {
        options.max_matches_per_file
    };
    let include_globs = parse_glob_patterns(&options.include_pattern);
    let exclude_globs = parse_glob_patterns(&options.exclude_pattern);

    let candidates = collect_candidate_files(root, MAX_FALLBACK_FILES, budget);
    let rels: Vec<String> = candidates.iter().map(|(_, rel)| rel.clone()).collect();
    let ignored_set = query_git_ignored_set_control(
        root,
        &rels,
        GIT_IGNORE_TIMEOUT.min(budget.deadline.saturating_duration_since(Instant::now())),
        MAX_GIT_IGNORE_STDOUT_BYTES,
        &budget.cancel,
    );

    let mut files = Vec::new();
    let mut total_matches = 0usize;
    let mut global_truncated = false;
    let mut any_capped = false;

    for (path, relative_path) in candidates {
        if budget.stopped() || budget.bytes >= MAX_FALLBACK_READ_BYTES {
            global_truncated = true;
            break;
        }
        if is_rel_ignored(&ignored_set, &relative_path) {
            continue;
        }
        if !include_globs.is_empty()
            && !include_globs
                .iter()
                .any(|g| glob_matches_path(g, &relative_path))
        {
            continue;
        }
        if exclude_globs
            .iter()
            .any(|g| glob_matches_path(g, &relative_path))
        {
            continue;
        }
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_SEARCH_FILE_BYTES {
            continue;
        }
        if budget.bytes.saturating_add(meta.len()) > MAX_FALLBACK_READ_BYTES {
            global_truncated = true;
            break;
        }
        let Ok(file) = fs::File::open(&path) else {
            continue;
        };
        let mut bytes = Vec::new();
        if file
            .take(
                (MAX_SEARCH_FILE_BYTES + 1)
                    .min(MAX_FALLBACK_READ_BYTES.saturating_sub(budget.bytes)),
            )
            .read_to_end(&mut bytes)
            .is_err()
        {
            continue;
        }
        budget.bytes = budget
            .bytes
            .saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
        if bytes.len() > usize::try_from(MAX_SEARCH_FILE_BYTES).unwrap_or(usize::MAX) {
            global_truncated = true;
            continue;
        }
        if bytes.iter().take(8_192).any(|&b| b == 0) {
            continue;
        }
        let Ok(content) = std::str::from_utf8(&bytes) else {
            continue;
        };

        let mut file_matches = Vec::new();
        let mut file_omitted = 0usize;
        let mut file_capped = false;
        for (line_idx, raw_line) in content.lines().enumerate() {
            if budget.stopped() {
                global_truncated = true;
                break;
            }
            // Clamp oversized lines BEFORE invoking regex so minified bundles stay bounded.
            let clean_line = raw_line.trim_end_matches(['\r', '\n']);
            let search_line = if clean_line.len() > MAX_LINE_BYTES {
                let limit = floor_char_boundary_idx(clean_line, MAX_LINE_BYTES);
                clean_line.get(..limit).unwrap_or(clean_line)
            } else {
                clean_line
            };
            let line_number = u32::try_from(line_idx.saturating_add(1)).unwrap_or(u32::MAX);
            let per_file_left = max_per_file.saturating_sub(file_matches.len());
            let global_left = max_results.saturating_sub(total_matches);
            let span_limit = per_file_left.min(global_left).saturating_add(1);
            let mut cursor = LineColCursor::default();
            for (byte_start, byte_end) in matcher.find_spans(search_line, budget, span_limit) {
                if file_matches.len() >= max_per_file {
                    file_capped = true;
                    file_omitted = file_omitted.saturating_add(1);
                    break;
                }
                if total_matches >= max_results {
                    global_truncated = true;
                    break;
                }
                let exact_col0 = cursor.col_at(search_line, byte_start);
                file_matches.push(match_from_byte_span_with_col(
                    search_line,
                    line_number,
                    byte_start,
                    byte_end,
                    Some(exact_col0),
                ));
                total_matches = total_matches.saturating_add(1);
            }
            if global_truncated || file_capped {
                break;
            }
        }
        if !file_matches.is_empty() {
            any_capped |= file_capped;
            files.push(SearchFileResult {
                path,
                relative_path,
                matches: file_matches,
                omitted_matches: file_omitted,
                capped: file_capped,
            });
        }
        if global_truncated {
            break;
        }
    }

    tracing::debug!(
        nodes = budget.nodes,
        read_bytes = budget.bytes,
        total_matches,
        truncated = global_truncated || any_capped || budget.truncated,
        "fallback search budget"
    );
    SearchResult {
        files,
        total_matches,
        truncated: global_truncated
            || any_capped
            || budget.truncated
            || budget.bytes >= MAX_FALLBACK_READ_BYTES,
    }
}

fn collect_candidate_files(
    root: &Path,
    limit: usize,
    budget: &mut SearchBudget,
) -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    let mut queue = VecDeque::new();
    queue.push_back(root.to_path_buf());

    while let Some(dir) = queue.pop_front() {
        if budget.stopped() || out.len() >= limit {
            budget.truncated = true;
            break;
        }
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<(String, PathBuf, bool)> = Vec::new();
        for entry in rd.flatten() {
            if budget.node() {
                break;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == ".git" || name == "node_modules" || name == "target" {
                continue;
            }
            let path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            entries.push((name, path, ft.is_dir()));
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, path, is_dir) in entries {
            if budget.stopped() || budget.truncated || out.len() >= limit {
                budget.truncated = true;
                break;
            }
            if is_dir {
                queue.push_back(path);
            } else if let Ok(rel) = path.strip_prefix(root) {
                let rel_str = rel.to_string_lossy().replace('\\', "/");
                if !rel_str.is_empty() {
                    out.push((path, rel_str));
                }
            }
        }
    }
    out.sort_by(|a, b| a.1.cmp(&b.1));
    out
}

pub(crate) fn query_git_ignored_set_with_limits(
    repo: &Path,
    relative_paths: &[String],
    timeout: Duration,
    max_stdout_bytes: usize,
) -> BTreeSet<String> {
    query_git_ignored_set_control(
        repo,
        relative_paths,
        timeout,
        max_stdout_bytes,
        &AtomicBool::new(false),
    )
}

fn query_git_ignored_set_control(
    repo: &Path,
    relative_paths: &[String],
    timeout: Duration,
    max_stdout_bytes: usize,
    cancel: &AtomicBool,
) -> BTreeSet<String> {
    if cancel.load(Ordering::Relaxed) || timeout.is_zero() {
        return BTreeSet::new();
    }
    if relative_paths.is_empty() || !repo.join(".git").exists() {
        return BTreeSet::new();
    }
    let Ok(spawned) = crate::platform::background_command("git")
        .current_dir(repo)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["check-ignore", "--stdin", "-z"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return BTreeSet::new();
    };
    let mut child = Reap(spawned);
    let Some(stdout) = child.0.stdout.take() else {
        return BTreeSet::new();
    };
    let deadline = Instant::now() + timeout;
    let writer = child.0.stdin.take().and_then(|stdin| {
        let mut payload = Vec::new();
        for rel in relative_paths {
            payload.extend_from_slice(rel.as_bytes());
            payload.push(0);
        }
        crate::process_io::write(stdin, payload, deadline).ok()
    });
    let cap = u64::try_from(max_stdout_bytes)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let Ok(reader) = crate::process_io::read(stdout, cap, deadline) else {
        return BTreeSet::new();
    };
    loop {
        if cancel.load(Ordering::Relaxed) {
            return BTreeSet::new();
        }
        match child.0.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            Ok(None) | Err(_) => {
                child.0.kill().ok();
                child.0.wait().ok();
                break;
            }
        }
    }
    child.0.kill().ok();
    child.0.wait().ok();
    if let Some(w) = writer {
        finish_search_pipe(w, deadline + Duration::from_millis(50), cancel).ok();
    }
    let Ok(captured) = finish_search_pipe(reader, deadline + Duration::from_millis(50), cancel)
    else {
        return BTreeSet::new();
    };
    let mut stdout_bytes = captured.bytes;
    if stdout_bytes.len() > max_stdout_bytes {
        stdout_bytes.truncate(max_stdout_bytes);
        let valid_len = stdout_bytes
            .iter()
            .rposition(|&b| b == 0)
            .map_or(0, |idx| idx + 1);
        stdout_bytes.truncate(valid_len);
    }
    stdout_bytes
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).trim_end_matches('/').to_owned())
        .collect()
}

fn is_rel_ignored(ignored: &BTreeSet<String>, relative_path: &str) -> bool {
    if ignored.contains(relative_path) {
        return true;
    }
    let mut prefix = String::new();
    for seg in relative_path.split('/') {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(seg);
        if ignored.contains(&prefix) {
            return true;
        }
    }
    false
}

/// 단일 glob 패턴이 상대 경로(`src/lib.rs`)와 일치하는지 검사한다.
#[must_use]
pub fn glob_matches_path(pattern: &str, relative_path: &str) -> bool {
    let pat_chars: Vec<char> = pattern.chars().collect();
    let rel_chars: Vec<char> = relative_path.chars().collect();
    if glob_chars_match(&pat_chars, &rel_chars) {
        return true;
    }
    if !pattern.contains('/') {
        let basename = relative_path.rsplit('/').next().unwrap_or(relative_path);
        let base_chars: Vec<char> = basename.chars().collect();
        if glob_chars_match(&pat_chars, &base_chars) {
            return true;
        }
        for seg in relative_path.split('/') {
            let seg_chars: Vec<char> = seg.chars().collect();
            if glob_chars_match(&pat_chars, &seg_chars) {
                return true;
            }
        }
    } else if !pattern.contains('*') && !pattern.contains('?') {
        let dir_prefix = format!("{pattern}/");
        if relative_path.starts_with(&dir_prefix) {
            return true;
        }
    }
    false
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GlobToken {
    /// `**/` — zero or more directory prefixes (empty or any span ending at `/`).
    DoubleStarSlash,
    /// `**` — zero or more arbitrary characters including `/`.
    DoubleStar,
    /// `*` — zero or more non-`/` characters.
    Star,
    /// `?` — one non-`/` character.
    AnyNonSlash,
    /// Exact literal character.
    Literal(char),
}

fn compile_glob_tokens(pat: &[char]) -> Vec<GlobToken> {
    let mut tokens = Vec::with_capacity(pat.len());
    let mut i = 0usize;
    while i < pat.len() {
        match pat[i] {
            '*' => {
                let mut run = 1usize;
                while pat.get(i + run) == Some(&'*') {
                    run += 1;
                }
                if run == 1 {
                    if tokens.last() != Some(&GlobToken::Star) {
                        tokens.push(GlobToken::Star);
                    }
                    i += 1;
                } else if run == 2 && pat.get(i + 2) == Some(&'/') {
                    if tokens.last() != Some(&GlobToken::DoubleStarSlash) {
                        tokens.push(GlobToken::DoubleStarSlash);
                    }
                    i += 3;
                } else {
                    if tokens.last() != Some(&GlobToken::DoubleStar) {
                        tokens.push(GlobToken::DoubleStar);
                    }
                    i += run;
                }
            }
            '?' => {
                tokens.push(GlobToken::AnyNonSlash);
                i += 1;
            }
            c => {
                tokens.push(GlobToken::Literal(c));
                i += 1;
            }
        }
    }
    tokens
}

fn glob_chars_match(pat: &[char], text: &[char]) -> bool {
    let tokens = compile_glob_tokens(pat);
    let n = text.len();
    let mut curr = vec![false; n + 1];
    let mut next = vec![false; n + 1];
    curr[0] = true;

    for token in tokens {
        next.fill(false);
        match token {
            GlobToken::Literal(c) => {
                for ((&reachable, &ch), dst) in
                    curr.iter().zip(text.iter()).zip(next[1..].iter_mut())
                {
                    if reachable && ch == c {
                        *dst = true;
                    }
                }
            }
            GlobToken::AnyNonSlash => {
                for ((&reachable, &ch), dst) in
                    curr.iter().zip(text.iter()).zip(next[1..].iter_mut())
                {
                    if reachable && ch != '/' {
                        *dst = true;
                    }
                }
            }
            GlobToken::Star => {
                let mut active = false;
                for (j, (&reachable, dst)) in curr.iter().zip(next.iter_mut()).enumerate() {
                    if reachable {
                        active = true;
                    }
                    if active {
                        *dst = true;
                    }
                    if text.get(j) == Some(&'/') {
                        active = false;
                    }
                }
            }
            GlobToken::DoubleStar => {
                let mut active = false;
                for (&reachable, dst) in curr.iter().zip(next.iter_mut()) {
                    if reachable {
                        active = true;
                    }
                    if active {
                        *dst = true;
                    }
                }
            }
            GlobToken::DoubleStarSlash => {
                let mut seen_start = false;
                for (j, &reachable) in curr.iter().enumerate() {
                    if reachable {
                        next[j] = true;
                        seen_start = true;
                    }
                    if seen_start && text.get(j) == Some(&'/') {
                        next[j + 1] = true;
                    }
                }
            }
        }
        std::mem::swap(&mut curr, &mut next);
        if !curr.iter().any(|&reachable| reachable) {
            return false;
        }
    }
    curr[n]
}

/// 줄 미리보기 텍스트를 `(앞부분, 일치 부분, 뒷부분)`으로 문자(char) 인덱스 기준으로 분리한다.
#[must_use]
pub fn split_highlighted_preview(
    line_content: &str,
    column: u32,
    match_length: u32,
) -> (String, String, String) {
    let col0 = usize::try_from(column.saturating_sub(1)).unwrap_or(0);
    let len_chars = usize::try_from(match_length).unwrap_or(0);
    let line_char_count = line_content.chars().count();
    let window_start = if line_char_count <= MAX_PREVIEW_CHARS {
        preview_window_start(col0, len_chars)
    } else {
        0
    };
    let start_char = col0.saturating_sub(window_start);
    let end_char = start_char.saturating_add(len_chars);

    let mut before = String::new();
    let mut matched = String::new();
    let mut after = String::new();

    for (idx, ch) in line_content.chars().enumerate() {
        if idx < start_char {
            before.push(ch);
        } else if idx < end_char {
            matched.push(ch);
        } else {
            after.push(ch);
        }
    }
    let trimmed_before = before.trim_start().to_owned();
    (trimmed_before, matched, after)
}

fn char_display_cols(ch: char) -> usize {
    if ch.is_ascii() { 1 } else { 2 }
}

fn str_display_cols(s: &str) -> usize {
    s.chars().map(char_display_cols).sum()
}

fn elide_start_to_cols(s: &str, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    if max_cols == 1 {
        return "…".to_owned();
    }
    let tail_budget = max_cols.saturating_sub(1);
    let mut used = 0usize;
    let mut tail_chars: Vec<char> = Vec::new();
    for ch in s.chars().rev() {
        let w = char_display_cols(ch);
        if used.saturating_add(w) > tail_budget {
            break;
        }
        used = used.saturating_add(w);
        tail_chars.push(ch);
    }
    tail_chars.reverse();
    let mut out = String::with_capacity(tail_chars.len().saturating_add('…'.len_utf8()));
    out.push('…');
    for ch in tail_chars {
        out.push(ch);
    }
    out
}

fn truncate_end_to_cols(s: &str, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    if str_display_cols(s) <= max_cols {
        return s.to_owned();
    }
    if max_cols == 1 {
        return "…".to_owned();
    }
    let head_budget = max_cols.saturating_sub(1);
    let mut used = 0usize;
    let mut out = String::new();
    for ch in s.chars() {
        let w = char_display_cols(ch);
        if used.saturating_add(w) > head_budget {
            break;
        }
        used = used.saturating_add(w);
        out.push(ch);
    }
    out.push('…');
    out
}

/// 현재 행 폭(`row_width_px`)과 고정폭 글꼴 문자 폭(`cell_width_px`)으로 매치 미리보기에
/// 사용할 수 있는 최대 고정폭 열 수를 계산한다.
#[must_use]
pub fn max_cols_for_row_width(row_width_px: f32, cell_width_px: f32) -> usize {
    let effective_cell = if cell_width_px.is_finite() && cell_width_px > 1.0 {
        cell_width_px
    } else {
        7.0
    };
    let text_px = (row_width_px - MATCH_ROW_CHROME_PX).max(0.0);
    let raw_cols = (text_px / effective_cell).floor();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "0 이상 유한 부동소수점을 usize로 변환"
    )]
    let cols = if raw_cols.is_finite() && raw_cols >= 0.0 {
        raw_cols as usize
    } else {
        MIN_MATCH_PREVIEW_COLS
    };
    cols.max(MIN_MATCH_PREVIEW_COLS)
}

/// 현재 행에서 사용 가능한 고정폭 열(`max_cols`) 예산에 맞춰 `(앞 문맥, 일치 구간, 뒤 문맥)`을
/// 조정한다. 앞 문맥이 예산을 넘거나 원본 줄에서 앞부분이 이미 잘린 경우(`window_start > 0`)
/// 앞부분을 `…`로 생략해 일치 강조(`matched`)가 항상 패널 폭 안에 노출되도록 보장한다.
#[must_use]
pub fn fit_highlighted_preview_for_cols(
    line_content: &str,
    column: u32,
    match_length: u32,
    max_cols: usize,
) -> (String, String, String) {
    let budget = max_cols.max(MIN_MATCH_PREVIEW_COLS);
    let (before, matched, after) = split_highlighted_preview(line_content, column, match_length);
    let col0 = usize::try_from(column.saturating_sub(1)).unwrap_or(0);
    let len_chars = usize::try_from(match_length).unwrap_or(0);
    let pre_windowed = line_content.chars().count() <= MAX_PREVIEW_CHARS
        && preview_window_start(col0, len_chars) > 0;

    let before_cols = str_display_cols(&before);
    let matched_cols = str_display_cols(&matched);
    let after_cols = str_display_cols(&after);

    if !pre_windowed
        && before_cols
            .saturating_add(matched_cols)
            .saturating_add(after_cols.min(AFTER_CONTEXT_RESERVE_COLS))
            <= budget
    {
        return (before, matched, after);
    }

    if matched_cols >= budget {
        if !before.is_empty() && budget > 6 {
            let fitted_matched = truncate_end_to_cols(&matched, budget.saturating_sub(1));
            return ("…".to_owned(), fitted_matched, String::new());
        }
        let fitted_matched = truncate_end_to_cols(&matched, budget);
        return (String::new(), fitted_matched, String::new());
    }

    if before.is_empty() {
        return (before, matched, after);
    }

    let remaining = budget.saturating_sub(matched_cols);
    let right_reserve = after_cols
        .clamp(2, AFTER_CONTEXT_RESERVE_COLS)
        .min(remaining / 2);
    let before_budget = remaining.saturating_sub(right_reserve);

    let fitted_before = if before_cols > before_budget {
        elide_start_to_cols(&before, before_budget)
    } else if pre_windowed {
        if before_cols.saturating_add(1) <= before_budget {
            format!("…{before}")
        } else {
            elide_start_to_cols(&before, before_budget)
        }
    } else {
        before
    };

    (fitted_before, matched, after)
}

impl Panel {
    /// `Search` 탭으로 전환하고 검색어 입력창에 포커스를 준다.
    pub fn show_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_tab(super::PanelTab::Search, cx);
        let input = self.ensure_search_query_input(window, cx);
        let _ = self.ensure_search_include_input(window, cx);
        let _ = self.ensure_search_exclude_input(window, cx);
        input.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    /// 현재 워크스페이스 검색 옵션.
    #[must_use]
    pub fn search_options(&self) -> &SearchOptions {
        &self.search.options
    }

    /// 현재 워크스페이스 검색 결과.
    #[must_use]
    pub fn search_result(&self) -> &SearchResult {
        &self.search.result
    }

    /// 현재 워크스페이스 검색 평탄화 행 목록(`uniform_list` 모델).
    #[must_use]
    pub fn search_rows(&self) -> &[SearchRow] {
        &self.search.rows
    }

    /// 검색어를 설정하고 비동기 검색을 갱신한다.
    pub fn set_search_query(&mut self, query: impl Into<String>, cx: &mut Context<Self>) {
        self.search.options.query = query.into();
        self.spawn_async_search(cx);
    }

    /// 대소문자 구분(`Aa`) 옵션을 토글하고 비동기 검색을 갱신한다.
    pub fn toggle_search_case_sensitive(&mut self, cx: &mut Context<Self>) {
        self.search.options.case_sensitive = !self.search.options.case_sensitive;
        self.spawn_async_search(cx);
    }

    /// 단어 단위 일치(`ab`) 옵션을 토글하고 비동기 검색을 갱신한다.
    pub fn toggle_search_whole_word(&mut self, cx: &mut Context<Self>) {
        self.search.options.whole_word = !self.search.options.whole_word;
        self.spawn_async_search(cx);
    }

    /// 정규식(`.*`) 옵션을 토글하고 비동기 검색을 갱신한다.
    pub fn toggle_search_regex(&mut self, cx: &mut Context<Self>) {
        self.search.options.use_regex = !self.search.options.use_regex;
        self.spawn_async_search(cx);
    }

    /// 특정 파일 그룹의 접기/펼치기를 토글한다.
    pub fn toggle_search_file_collapse(&mut self, relative_path: &str, cx: &mut Context<Self>) {
        self.search.toggle_file_collapse(relative_path);
        cx.notify();
    }

    /// 모든 검색 결과 파일 그룹을 접거나 펼친다.
    pub fn collapse_all_search_files(&mut self, cx: &mut Context<Self>) {
        self.search.collapse_all();
        cx.notify();
    }

    pub(crate) fn spawn_async_search(&mut self, cx: &mut Context<Self>) {
        self.schedule_async_search(false, cx);
    }

    pub(crate) fn schedule_async_search(&mut self, debounce: bool, cx: &mut Context<Self>) {
        self.search.cancel = None;
        self.search.generation = self.search.generation.wrapping_add(1);
        let generation = self.search.generation;
        // 원격 작업공간은 로컬 `rg`·디렉터리 워크로 검색할 수 없다. 로컬을 뒤지지 않고 미지원 상태만 보여 준다.
        if self.search.options.query.is_empty() || self.search.remote {
            self.search.searching = false;
            self.search.search_task = None;
            self.search.result = SearchResult::default();
            self.search.collapsed_files.clear();
            self.search.rows.clear();
            self.search.selected_row = None;
            self.search.error = None;
            cx.notify();
            return;
        }
        self.search.searching = true;
        self.search.error = None;
        let cancel = Arc::new(AtomicBool::new(false));
        self.search.cancel = Some(SearchCancel(Arc::clone(&cancel)));
        let repo = self.search.repo.clone();
        let options = self.search.options.clone();
        self.search.search_task = Some(cx.spawn(async move |this, cx| {
            if debounce {
                cx.background_executor().timer(SEARCH_DEBOUNCE).await;
                // 대기 중 새 입력이 들어왔으면 `rg`를 스폰하지 않고 조용히 끝낸다.
                let current = this.update(cx, |this, _| this.search.generation).ok();
                if current != Some(generation) {
                    return;
                }
            }
            let outcome = cx
                .background_executor()
                .spawn(async move { search_worktree_control(&repo, &options, cancel) })
                .await;
            this.update(cx, |this, cx| {
                if this.search.generation != generation {
                    return;
                }
                this.search.searching = false;
                match outcome {
                    Ok(res) => {
                        this.search.error = None;
                        this.search.result = res;
                        this.search.collapsed_files.retain(|rel| {
                            this.search
                                .result
                                .files
                                .iter()
                                .any(|f| &f.relative_path == rel)
                        });
                        this.search.selected_row = None;
                        this.search.rebuild_rows();
                    }
                    Err(err) => {
                        this.search.error = Some(err);
                        this.search.result = SearchResult::default();
                        this.search.rows.clear();
                        this.search.selected_row = None;
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn ensure_search_query_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(input) = &self.search.query_input {
            let input = input.clone();
            crate::i18n::sync_input_placeholder(&input, text::SEARCH_PLACEHOLDER.get(), window, cx);
            return input;
        }
        let initial = self.search.options.query.clone();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(text::SEARCH_PLACEHOLDER.get())
                .default_value(initial)
                .clean_on_escape()
        });
        let sub = cx.subscribe(&input, |this, state, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                let val = state.read(cx).value().to_string();
                if this.search.options.query != val {
                    this.search.options.query = val;
                    this.schedule_async_search(true, cx);
                }
            }
            InputEvent::PressEnter {
                secondary: false, ..
            } => {
                let val = state.read(cx).value().to_string();
                this.search.options.query = val;
                this.schedule_async_search(false, cx);
            }
            _ => {}
        });
        self.search.query_input = Some(input.clone());
        self.search.query_sub = Some(sub);
        input
    }

    fn ensure_search_include_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(input) = &self.search.include_input {
            let input = input.clone();
            crate::i18n::sync_input_placeholder(
                &input,
                text::SEARCH_INCLUDE_PLACEHOLDER.get(),
                window,
                cx,
            );
            return input;
        }
        let initial = self.search.options.include_pattern.clone();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(text::SEARCH_INCLUDE_PLACEHOLDER.get())
                .default_value(initial)
                .clean_on_escape()
        });
        let sub = cx.subscribe(&input, |this, state, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                let val = state.read(cx).value().to_string();
                if this.search.options.include_pattern != val {
                    this.search.options.include_pattern = val;
                    this.schedule_async_search(true, cx);
                }
            }
            InputEvent::PressEnter {
                secondary: false, ..
            } => {
                let val = state.read(cx).value().to_string();
                this.search.options.include_pattern = val;
                this.schedule_async_search(false, cx);
            }
            _ => {}
        });
        self.search.include_input = Some(input.clone());
        self.search.include_sub = Some(sub);
        input
    }

    fn ensure_search_exclude_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(input) = &self.search.exclude_input {
            let input = input.clone();
            crate::i18n::sync_input_placeholder(
                &input,
                text::SEARCH_EXCLUDE_PLACEHOLDER.get(),
                window,
                cx,
            );
            return input;
        }
        let initial = self.search.options.exclude_pattern.clone();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(text::SEARCH_EXCLUDE_PLACEHOLDER.get())
                .default_value(initial)
                .clean_on_escape()
        });
        let sub = cx.subscribe(&input, |this, state, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                let val = state.read(cx).value().to_string();
                if this.search.options.exclude_pattern != val {
                    this.search.options.exclude_pattern = val;
                    this.schedule_async_search(true, cx);
                }
            }
            InputEvent::PressEnter {
                secondary: false, ..
            } => {
                let val = state.read(cx).value().to_string();
                this.search.options.exclude_pattern = val;
                this.schedule_async_search(false, cx);
            }
            _ => {}
        });
        self.search.exclude_input = Some(input.clone());
        self.search.exclude_sub = Some(sub);
        input
    }

    pub(crate) fn render_search_pane(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let query_input = self.ensure_search_query_input(window, cx);
        let include_input = self.ensure_search_include_input(window, cx);
        let exclude_input = self.ensure_search_exclude_input(window, cx);

        let p = ui::palette(cx);
        let case_sensitive = self.search.options.case_sensitive;
        let whole_word = self.search.options.whole_word;
        let use_regex = self.search.options.use_regex;
        let has_query = !self.search.options.query.is_empty();
        let file_count = self.search.result.files.len();
        let match_count = self.search.result.total_matches;
        let truncated = self.search.result.truncated;
        let row_count = self.search.rows.len();

        let query_row = div()
            .id("search-toolbar")
            .debug_selector(|| "search-toolbar".into())
            .flex_none()
            .px_2()
            .pt_1p5()
            .pb_1()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(
                div().flex_1().min_w(px(112.)).child(
                    Input::new(&query_input)
                        .xsmall()
                        .prefix(Icon::new(IconName::Search).xsmall())
                        .cleanable(true),
                ),
            )
            .child(
                Button::new("search-toggle-case")
                    .debug_selector(|| "search-toggle-case".into())
                    .label(text::SEARCH_CASE_LABEL.get())
                    .ghost()
                    .xsmall()
                    .selected(case_sensitive)
                    .tooltip(text::SEARCH_CASE_SENSITIVE.get())
                    .accessibility_label(text::SEARCH_CASE_SENSITIVE.get())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_search_case_sensitive(cx);
                    })),
            )
            .child(
                Button::new("search-toggle-word")
                    .debug_selector(|| "search-toggle-word".into())
                    .label(text::SEARCH_WORD_LABEL.get())
                    .ghost()
                    .xsmall()
                    .selected(whole_word)
                    .tooltip(text::SEARCH_WHOLE_WORD.get())
                    .accessibility_label(text::SEARCH_WHOLE_WORD.get())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_search_whole_word(cx);
                    })),
            )
            .child(
                Button::new("search-toggle-regex")
                    .debug_selector(|| "search-toggle-regex".into())
                    .label(".*")
                    .ghost()
                    .xsmall()
                    .selected(use_regex)
                    .tooltip(text::SEARCH_REGEX.get())
                    .accessibility_label(text::SEARCH_REGEX.get())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_search_regex(cx);
                    })),
            )
            .child(
                Button::new("search-collapse-all")
                    .debug_selector(|| "search-collapse-all".into())
                    .icon(IconName::ChevronRight)
                    .ghost()
                    .xsmall()
                    .tooltip(text::EXPLORER_COLLAPSE_ALL.get())
                    .accessibility_label(text::EXPLORER_COLLAPSE_ALL.get())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.collapse_all_search_files(cx);
                    })),
            );

        let filters_box = div()
            .id("search-filters")
            .debug_selector(|| "search-filters".into())
            .flex_none()
            .px_2()
            .pb_1p5()
            .flex()
            .flex_col()
            .gap_1()
            .border_b_1()
            .border_color(p.sidebar_border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .w(gpui::rems(4.5))
                            .flex_none()
                            .truncate()
                            .text_size(ui::TEXT_2XS)
                            .text_color(p.muted_foreground)
                            .child(text::SEARCH_INCLUDE_LABEL.get()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&include_input).xsmall().cleanable(true)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .w(gpui::rems(4.5))
                            .flex_none()
                            .truncate()
                            .text_size(ui::TEXT_2XS)
                            .text_color(p.muted_foreground)
                            .child(text::SEARCH_EXCLUDE_LABEL.get()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&exclude_input).xsmall().cleanable(true)),
                    ),
            );

        let summary_bar = (has_query && (file_count > 0 || truncated)).then(|| {
            let msg = if truncated {
                text::SEARCH_TRUNCATED.format(&[
                    ("files", &file_count.to_string()),
                    ("matches", &match_count.to_string()),
                ])
            } else {
                text::SEARCH_SUMMARY.format(&[
                    ("files", &file_count.to_string()),
                    ("matches", &match_count.to_string()),
                ])
            };
            div()
                .id("search-summary")
                .debug_selector(|| "search-summary".into())
                .flex_none()
                .px_2p5()
                .py_1()
                .border_b_1()
                .border_color(p.sidebar_border)
                .text_size(ui::TEXT_2XS)
                .text_color(if truncated {
                    p.warning
                } else {
                    p.muted_foreground
                })
                .child(msg)
        });

        let error_bar = self.search.error.as_ref().map(|msg| {
            div()
                .flex_none()
                .p_2()
                .child(ui::error_banner(p, crate::i18n::cached_notice(msg)))
        });

        let body = if self.search.remote {
            Self::render_empty_state(
                "search-remote-unsupported",
                IconName::Search,
                text::SEARCH_REMOTE_UNSUPPORTED.get(),
                "",
                cx,
            )
            .into_any_element()
        } else if !has_query {
            Self::render_empty_state(
                "search-empty-idle",
                IconName::Search,
                text::SEARCH_IDLE.get(),
                "",
                cx,
            )
            .into_any_element()
        } else if self.search.searching && row_count == 0 {
            Self::render_empty_state(
                "search-loading",
                IconName::Search,
                text::SEARCH_LOADING.get(),
                "",
                cx,
            )
            .into_any_element()
        } else if row_count == 0 {
            Self::render_empty_state(
                "search-empty-no-results",
                IconName::Search,
                text::SEARCH_NO_RESULTS.get(),
                "",
                cx,
            )
            .into_any_element()
        } else {
            let scroll = self.search.scroll.clone();
            uniform_list(
                "search-results",
                row_count,
                cx.processor(Self::render_search_rows),
            )
            .track_scroll(&scroll)
            .size_full()
            .into_any_element()
        };

        div()
            .id("search-pane")
            .debug_selector(|| "search-pane".into())
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(query_row)
            .child(filters_box)
            .children(summary_bar)
            .children(error_bar)
            .child(
                div()
                    .id("search-results-container")
                    .flex_1()
                    .min_h_0()
                    .child(body),
            )
    }

    fn search_row_max_cols(&self, window: &Window) -> usize {
        let list_width_px = self
            .search
            .scroll
            .0
            .borrow()
            .last_item_size
            .map(|sz| f32::from(sz.item.width))
            .filter(|&w| w.is_finite() && w > 0.0)
            .unwrap_or(DEFAULT_SEARCH_ROW_WIDTH_PX);
        let font_size = ui::TEXT_XS.to_pixels(window.rem_size());
        let font_id = window
            .text_system()
            .resolve_font(&gpui::font(ui::FONT_MONO));
        let cell_width_px = window
            .text_system()
            .advance(font_id, font_size, 'm')
            .map_or(f32::from(font_size) * 0.62, |s| f32::from(s.width))
            .max(4.0);
        max_cols_for_row_width(list_width_px, cell_width_px)
    }

    fn render_search_rows(
        &mut self,
        range: std::ops::Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        #[cfg(test)]
        {
            self.search.rendered_rows = range.len();
        }
        let max_cols = self.search_row_max_cols(window);
        let p = ui::palette(cx);
        let selected_bg = p.sidebar_accent;
        let hover_bg = p.sidebar_accent;
        let highlight_bg = p.warning.opacity(0.3);
        let fg = p.sidebar_foreground;
        let muted = p.muted_foreground;

        range
            .filter_map(|ix| {
                let row = self.search.rows.get(ix)?.clone();
                let is_selected = self.search.selected_row == Some(ix);
                let weak = cx.weak_entity();
                let row_selector = format!("search-row-{ix}");

                match row {
                    SearchRow::FileHeader {
                        path,
                        relative_path,
                        file_name,
                        dir_path,
                        match_count,
                        capped,
                        collapsed,
                        ..
                    } => {
                        let file_selector = format!("search-file-{relative_path}");
                        let rel_for_click = relative_path.clone();
                        let menu_path = path.clone();
                        let menu_rel = relative_path.clone();
                        let count_label = if capped {
                            format!("{match_count}+")
                        } else {
                            match_count.to_string()
                        };

                        Some(
                            div()
                                .id(ElementId::Name(SharedString::from(row_selector.clone())))
                                .debug_selector(move || row_selector.clone())
                                .h(px(ROW_HEIGHT))
                                .w_full()
                                .px_2()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .overflow_hidden()
                                .cursor_pointer()
                                .text_color(if is_selected {
                                    p.sidebar_accent_foreground
                                } else {
                                    fg
                                })
                                .when(is_selected, |d| d.bg(selected_bg))
                                .when(!is_selected, |d| {
                                    d.hover(move |s| {
                                        s.bg(hover_bg).text_color(p.sidebar_accent_foreground)
                                    })
                                })
                                .child(
                                    Icon::new(if collapsed {
                                        IconName::ChevronRight
                                    } else {
                                        IconName::ChevronDown
                                    })
                                    .xsmall()
                                    .text_color(muted),
                                )
                                .child(Icon::new(IconName::File).xsmall().text_color(muted))
                                .child(
                                    div()
                                        .id(ElementId::Name(SharedString::from(
                                            file_selector.clone(),
                                        )))
                                        .debug_selector(move || file_selector.clone())
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(ui::TEXT_SM)
                                                .font_weight(FontWeight::MEDIUM)
                                                .font_family(ui::FONT_MONO)
                                                .text_color(if is_selected {
                                                    p.sidebar_accent_foreground
                                                } else {
                                                    fg
                                                })
                                                .child(file_name),
                                        )
                                        .when(!dir_path.is_empty(), |d| {
                                            d.child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .font_family(ui::FONT_MONO)
                                                    .text_size(ui::TEXT_SM)
                                                    .text_color(muted)
                                                    .child(dir_path),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .px_1()
                                        .rounded(ui::RADIUS_XS)
                                        .bg(p.muted)
                                        .font_family(ui::FONT_MONO)
                                        .text_size(ui::TEXT_2XS)
                                        .text_color(if capped { p.warning } else { muted })
                                        .child(count_label),
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.toggle_search_file_collapse(&rel_for_click, cx);
                                    }),
                                )
                                .context_menu(move |menu, _, cx| {
                                    file_header_context_menu(menu, &weak, &menu_path, &menu_rel, cx)
                                })
                                .into_any_element(),
                        )
                    }
                    SearchRow::Match {
                        path,
                        relative_path,
                        hit,
                        ..
                    } => {
                        let match_selector =
                            format!("search-match-{relative_path}-{}-{}", hit.line, hit.column);
                        let highlight_selector = format!(
                            "search-highlight-{relative_path}-{}-{}",
                            hit.line, hit.column
                        );
                        let (before, matched, after) = fit_highlighted_preview_for_cols(
                            &hit.line_content,
                            hit.column,
                            hit.match_length,
                            max_cols,
                        );
                        let open_path = path.clone();
                        let line = hit.line;
                        let column = hit.column;
                        let menu_path = path.clone();
                        let menu_rel = relative_path.clone();

                        Some(
                            div()
                                .id(ElementId::Name(SharedString::from(row_selector.clone())))
                                .debug_selector(move || row_selector.clone())
                                .h(px(ROW_HEIGHT))
                                .w_full()
                                .pl(px(22.))
                                .pr_2()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .cursor_pointer()
                                .overflow_hidden()
                                .text_color(if is_selected {
                                    p.sidebar_accent_foreground
                                } else {
                                    fg
                                })
                                .when(is_selected, |d| d.bg(selected_bg))
                                .when(!is_selected, |d| {
                                    d.hover(move |s| {
                                        s.bg(hover_bg).text_color(p.sidebar_accent_foreground)
                                    })
                                })
                                .child(
                                    div()
                                        .w(px(28.))
                                        .flex_none()
                                        .text_right()
                                        .font_family(ui::FONT_MONO)
                                        .text_size(ui::TEXT_2XS)
                                        .text_color(muted)
                                        .child(line.to_string()),
                                )
                                .child(
                                    div()
                                        .id(ElementId::Name(SharedString::from(
                                            match_selector.clone(),
                                        )))
                                        .debug_selector(move || match_selector.clone())
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .items_center()
                                        .overflow_hidden()
                                        .font_family(ui::FONT_MONO)
                                        .text_size(ui::TEXT_SM)
                                        .text_color(if is_selected {
                                            p.sidebar_accent_foreground
                                        } else {
                                            fg
                                        })
                                        .when(!before.is_empty(), |d| {
                                            d.child(div().flex_none().child(before))
                                        })
                                        .when(!matched.is_empty(), |d| {
                                            d.child(
                                                div()
                                                    .id(ElementId::Name(SharedString::from(
                                                        highlight_selector.clone(),
                                                    )))
                                                    .debug_selector(move || {
                                                        highlight_selector.clone()
                                                    })
                                                    .flex_none()
                                                    .px_0p5()
                                                    .rounded(ui::RADIUS_XS)
                                                    .bg(highlight_bg)
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(matched),
                                            )
                                        })
                                        .when(!after.is_empty(), |d| {
                                            d.child(
                                                div().flex_1().min_w_0().truncate().child(after),
                                            )
                                        }),
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.search.selected_row = Some(ix);
                                        cx.emit(OpenFileAt {
                                            path: open_path.clone(),
                                            line,
                                            column,
                                        });
                                        cx.notify();
                                    }),
                                )
                                .context_menu(move |menu, _, _| {
                                    match_row_context_menu(
                                        menu, &weak, &menu_path, &menu_rel, line, column,
                                    )
                                })
                                .into_any_element(),
                        )
                    }
                    SearchRow::FileTruncated { file_idx, omitted } => {
                        let truncated_selector = format!("search-file-truncated-{file_idx}");
                        let label = file_truncated_label(omitted);
                        Some(
                            div()
                                .id(ElementId::Name(SharedString::from(row_selector.clone())))
                                .debug_selector(move || row_selector.clone())
                                .h(px(ROW_HEIGHT))
                                .w_full()
                                .pl(px(54.))
                                .pr_2()
                                .flex()
                                .items_center()
                                .overflow_hidden()
                                .child(
                                    div()
                                        .id(ElementId::Name(SharedString::from(
                                            truncated_selector.clone(),
                                        )))
                                        .debug_selector(move || truncated_selector.clone())
                                        .min_w_0()
                                        .truncate()
                                        .text_size(ui::TEXT_2XS)
                                        .text_color(muted)
                                        .child(label),
                                )
                                .into_any_element(),
                        )
                    }
                }
            })
            .collect()
    }
}

fn file_truncated_label(omitted: usize) -> String {
    match crate::i18n::language() {
        crate::i18n::Language::Ko => {
            if omitted > 1 {
                format!("이 파일에 +{omitted}개 이상 일치 항목 생략")
            } else {
                "이 파일에 추가 일치 항목 더 있음".to_owned()
            }
        }
        crate::i18n::Language::En => {
            if omitted > 1 {
                format!("+{omitted} more matches in this file")
            } else {
                "More matches in this file".to_owned()
            }
        }
    }
}

fn file_header_context_menu(
    menu: PopupMenu,
    weak: &gpui::WeakEntity<Panel>,
    path: &Path,
    relative_path: &str,
    cx: &gpui::App,
) -> PopupMenu {
    let (w_open, open_path) = (weak.clone(), path.to_path_buf());
    let abs_str = path.to_string_lossy().into_owned();
    let rel_str = relative_path.to_owned();
    let reveal_path = path.to_path_buf();
    let is_remote = weak
        .read_with(cx, |panel, _| panel.remote_host())
        .unwrap_or(false);
    let w_reveal = weak.clone();

    menu.item(
        PopupMenuItem::new(text::OPEN_IN_EDITOR.get())
            .icon(IconName::FileText)
            .on_click(move |_, _, cx| {
                w_open
                    .update(cx, |_, cx| cx.emit(OpenFile(open_path.clone())))
                    .ok();
            }),
    )
    .separator()
    .item(
        PopupMenuItem::new(text::EXPLORER_COPY_PATH.get())
            .icon(IconName::Copy)
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(abs_str.clone()));
            }),
    )
    .item(
        PopupMenuItem::new(text::EXPLORER_COPY_REL_PATH.get())
            .icon(IconName::Copy)
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(rel_str.clone()));
            }),
    )
    .separator()
    .item(
        PopupMenuItem::new(crate::file_format::view::reveal_action_label(is_remote))
            .icon(IconName::FolderOpen)
            .on_click(move |_, _, cx| {
                super::explorer::reveal_panel_path(
                    &w_reveal,
                    reveal_path.clone(),
                    |panel, msg| panel.search.error = Some(msg),
                    cx,
                );
            }),
    )
}

fn match_row_context_menu(
    menu: PopupMenu,
    weak: &gpui::WeakEntity<Panel>,
    path: &Path,
    relative_path: &str,
    line: u32,
    column: u32,
) -> PopupMenu {
    let (w_open, open_path) = (weak.clone(), path.to_path_buf());
    let line_path = format!("{relative_path}:{line}");
    let abs_str = path.to_string_lossy().into_owned();
    let rel_str = relative_path.to_owned();

    menu.item(
        PopupMenuItem::new(text::OPEN_IN_EDITOR.get())
            .icon(IconName::FileText)
            .on_click(move |_, _, cx| {
                w_open
                    .update(cx, |_, cx| {
                        cx.emit(OpenFileAt {
                            path: open_path.clone(),
                            line,
                            column,
                        });
                    })
                    .ok();
            }),
    )
    .separator()
    .item(
        PopupMenuItem::new(text::SEARCH_COPY_LINE_PATH.get())
            .icon(IconName::Copy)
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(line_path.clone()));
            }),
    )
    .item(
        PopupMenuItem::new(text::EXPLORER_COPY_PATH.get())
            .icon(IconName::Copy)
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(abs_str.clone()));
            }),
    )
    .item(
        PopupMenuItem::new(text::EXPLORER_COPY_REL_PATH.get())
            .icon(IconName::Copy)
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(rel_str.clone()));
            }),
    )
}

#[cfg(test)]
mod performance_tests {
    use super::*;

    #[test]
    fn cancelled_rg_does_not_spawn_even_a_missing_binary() {
        let result = search_with_rg_control(
            Path::new("/missing-rg"),
            Path::new("/repo"),
            &SearchOptions {
                query: "needle".into(),
                ..SearchOptions::default()
            },
            Duration::from_secs(5),
            1_024,
            &AtomicBool::new(true),
        )
        .unwrap();
        assert!(result.truncated);
        assert!(result.files.is_empty());
    }

    #[test]
    fn fallback_node_and_deadline_budgets_stop_before_more_io() {
        let mut budget = SearchBudget::new(Arc::new(AtomicBool::new(false)));
        budget.nodes = 50_000;
        assert!(budget.node());
        assert!(budget.truncated);
        let mut budget = SearchBudget::new(Arc::new(AtomicBool::new(false)));
        budget.deadline = Instant::now();
        assert!(
            collect_candidate_files(Path::new("/missing-root"), 10_000, &mut budget).is_empty()
        );
        assert!(budget.truncated);
    }

    #[test]
    fn cancellation_stops_matching_inside_a_long_line() {
        let matcher = LineMatcher::compile(&SearchOptions {
            query: "needle".into(),
            ..SearchOptions::default()
        })
        .unwrap();
        let mut budget = SearchBudget::new(Arc::new(AtomicBool::new(true)));
        assert!(
            matcher
                .find_spans(&"a".repeat(100_000), &mut budget, 100)
                .is_empty()
        );
        assert!(budget.truncated);
    }

    #[test]
    fn glob_matcher_preserves_semantics_and_avoids_exponential_backtracking() {
        assert!(glob_matches_path("*.rs", "src/lib.rs"));
        assert!(glob_matches_path("src/**/*.rs", "src/lib.rs"));
        assert!(glob_matches_path("src/**/*.rs", "src/a/b/lib.rs"));
        assert!(!glob_matches_path("src/*.rs", "src/a/lib.rs"));
        assert!(!glob_matches_path("**/foo.rs", "xfoo.rs"));
        assert!(glob_matches_path("**/foo.rs", "foo.rs"));
        assert!(glob_matches_path("**/foo.rs", "a/b/foo.rs"));
        assert!(glob_matches_path("a/?/c", "a/b/c"));
        assert!(!glob_matches_path("a/?/c", "a///c"));
        assert!(glob_matches_path("src/**", "src/a/b/c.rs"));

        // Pathological patterns that would blow up unmemoized backtracking finish immediately.
        let started = Instant::now();
        let evil_star = "*a".repeat(30) + "*b";
        let target_star = "a".repeat(60) + "c";
        assert!(!glob_matches_path(&evil_star, &target_star));

        let evil_double = "**/".repeat(30) + "target.rs";
        let target_dirs = "a/".repeat(40) + "other.rs";
        assert!(!glob_matches_path(&evil_double, &target_dirs));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "glob matching took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn collapse_all_handles_stale_entries_and_preserves_selected_row() {
        let mut search = WorkspaceSearch::new(PathBuf::from("/repo"));
        let hit = |line| SearchMatch {
            line,
            column: 1,
            match_length: 4,
            line_content: format!("line {line}"),
        };
        search.result = SearchResult {
            files: vec![
                SearchFileResult {
                    path: PathBuf::from("/repo/src/a.rs"),
                    relative_path: "src/a.rs".into(),
                    matches: vec![hit(1), hit(2)],
                    omitted_matches: 0,
                    capped: false,
                },
                SearchFileResult {
                    path: PathBuf::from("/repo/src/b.rs"),
                    relative_path: "src/b.rs".into(),
                    matches: vec![hit(10), hit(20)],
                    omitted_matches: 0,
                    capped: false,
                },
            ],
            total_matches: 4,
            truncated: false,
        };
        search.rebuild_rows();
        assert_eq!(search.rows.len(), 6);

        // Select the 2nd match of src/b.rs (row 5).
        search.selected_row = Some(5);

        // Collapsing src/a.rs shifts rows: selected_row must track the same match (now row 3), not go OOB.
        search.toggle_file_collapse("src/a.rs");
        assert_eq!(search.rows.len(), 4);
        assert_eq!(search.selected_row, Some(3));
        assert!(matches!(
            search.rows.get(3),
            Some(SearchRow::Match {
                file_idx: 1,
                match_idx: 1,
                ..
            })
        ));

        // Inject a stale entry so collapsed_files.len() == result.files.len() even though src/b.rs is expanded.
        search.collapsed_files.insert("src/stale.rs".into());
        assert_eq!(search.collapsed_files.len(), search.result.files.len());

        // collapse_all must collapse src/b.rs (not expand everything) and fall back selection to src/b.rs's header.
        search.collapse_all();
        assert!(search.collapsed_files.contains("src/a.rs"));
        assert!(search.collapsed_files.contains("src/b.rs"));
        assert_eq!(search.rows.len(), 2);
        assert_eq!(search.selected_row, Some(1));
        assert!(matches!(
            search.rows.get(1),
            Some(SearchRow::FileHeader { file_idx: 1, .. })
        ));

        // Now that every current result file is collapsed, calling collapse_all again expands all of them.
        search.collapse_all();
        assert!(search.collapsed_files.is_empty());
        assert_eq!(search.rows.len(), 6);
        assert_eq!(search.selected_row, Some(3));
    }

    #[test]
    fn single_noisy_file_capped_does_not_starve_other_files_and_emits_truncated_row() {
        let root =
            std::env::temp_dir().join(format!("krill-search-per-file-cap-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        fs::create_dir_all(root.join("src")).unwrap();

        // File 1 sorts alphabetically first and has 500 matches.
        let mut noisy = String::new();
        for i in 0..500 {
            use std::fmt::Write as _;
            writeln!(noisy, "line {i} NEEDLE_TOKEN value").unwrap();
        }
        fs::write(root.join("src/a_noisy.log"), &noisy).unwrap();
        // File 2 sorts after File 1 and has 3 matches.
        fs::write(
            root.join("src/z_clean.rs"),
            "let a = NEEDLE_TOKEN;\nlet b = NEEDLE_TOKEN;\nlet c = NEEDLE_TOKEN;\n",
        )
        .unwrap();

        let opts = SearchOptions {
            query: "NEEDLE_TOKEN".into(),
            case_sensitive: true,
            ..SearchOptions::default()
        };

        for run_fn in [search_worktree, search_worktree_fallback] {
            let res = run_fn(&root, &opts).unwrap();
            assert_eq!(res.files.len(), 2, "second file must not be starved");
            let noisy_res = res
                .files
                .iter()
                .find(|f| f.relative_path == "src/a_noisy.log")
                .unwrap();
            let clean_res = res
                .files
                .iter()
                .find(|f| f.relative_path == "src/z_clean.rs")
                .unwrap();

            assert_eq!(noisy_res.matches.len(), DEFAULT_MAX_MATCHES_PER_FILE);
            assert!(noisy_res.capped);
            assert!(noisy_res.omitted_matches >= 1);

            assert_eq!(clean_res.matches.len(), 3);
            assert!(!clean_res.capped);
            assert_eq!(clean_res.omitted_matches, 0);
            assert_eq!(res.total_matches, DEFAULT_MAX_MATCHES_PER_FILE + 3);
            assert!(res.truncated);

            let mut ws = WorkspaceSearch::new(root.clone());
            ws.result = res;
            ws.rebuild_rows();
            assert!(ws.rows.iter().any(|row| matches!(
                row,
                SearchRow::FileHeader {
                    file_idx: 0,
                    match_count,
                    capped: true,
                    ..
                } if *match_count == DEFAULT_MAX_MATCHES_PER_FILE
            )));
            assert!(ws.rows.iter().any(|row| matches!(
                row,
                SearchRow::FileTruncated {
                    file_idx: 0,
                    omitted,
                } if *omitted >= 1
            )));
            assert!(
                !ws.rows
                    .iter()
                    .any(|row| matches!(row, SearchRow::FileTruncated { file_idx: 1, .. }))
            );
        }

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn minified_long_line_is_guarded_and_o1_preview_stays_aligned() {
        // 1. Direct O(1) preview test on a 2 MiB single line with 1,000 matches near the end.
        let mut huge = "a".repeat(2 * 1024 * 1024);
        let base_offset = huge.len();
        for _ in 0..1_000 {
            huge.push_str("xxNEEDLEyy");
        }
        let started = Instant::now();
        for i in 0..1_000 {
            let start = base_offset + i * 10 + 2;
            let end = start + 6;
            let hit = match_from_byte_span(&huge, 1, start, end);
            let (_, matched, _) =
                split_highlighted_preview(&hit.line_content, hit.column, hit.match_length);
            assert_eq!(matched, "NEEDLE");
        }
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "1,000 previews on a 2 MiB line must be O(1), took {:?}",
            started.elapsed()
        );

        // 2. Fallback search clamps > MAX_LINE_BYTES lines before regex and still caps matches per file.
        let root =
            std::env::temp_dir().join(format!("krill-search-minified-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        fs::create_dir_all(&root).unwrap();
        let minified = format!(
            "{}{}{}\n",
            "x".repeat(50),
            "MIN_HIT ".repeat(200),
            "z".repeat(256 * 1024)
        );
        fs::write(root.join("bundle.min.js"), &minified).unwrap();
        fs::write(root.join("normal.rs"), "let v = MIN_HIT;\n").unwrap();

        let t0 = Instant::now();
        let res = search_worktree_fallback(
            &root,
            &SearchOptions {
                query: "MIN_HIT".into(),
                case_sensitive: true,
                ..SearchOptions::default()
            },
        )
        .unwrap();
        assert!(
            t0.elapsed() < Duration::from_secs(1),
            "minified fallback search took {:?}",
            t0.elapsed()
        );
        let min_file = res
            .files
            .iter()
            .find(|f| f.relative_path == "bundle.min.js")
            .unwrap();
        assert_eq!(min_file.matches.len(), DEFAULT_MAX_MATCHES_PER_FILE);
        assert!(min_file.capped);
        let normal_file = res
            .files
            .iter()
            .find(|f| f.relative_path == "normal.rs")
            .unwrap();
        assert_eq!(normal_file.matches.len(), 1);
        assert!(!normal_file.capped);

        fs::remove_dir_all(&root).ok();
    }
}

#[cfg(all(test, unix))]
mod cancelled_pipe_tests {
    use super::*;
    #[test]
    fn cancellation_after_leader_exit_does_not_wait_for_an_inherited_pipe_deadline() {
        let (read, _held_writer) = std::os::unix::net::UnixStream::pair().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let task = crate::process_io::read(read, 1024, deadline).unwrap();
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancelled);
        let trigger = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            flag.store(true, Ordering::Release);
        });
        let started = Instant::now();
        let result = finish_search_pipe(task, deadline, &cancelled);
        trigger.join().unwrap();
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::Interrupted);
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
