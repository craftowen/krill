//! MK-093: 워크트리 코멘트(`krill set --comment`) 조회와 외부 `.claude/worktrees` 감지·숨김 분류·표시.
//! 선행 MK-046(`sidebar.rs`)에 대한 의존과 UI 표시 헬퍼는 이 모듈로 격리한다.
//! UI/design adapted from Orca (src/main/repo-icon-file-detection.ts).
//! Copyright (c) 2026 Lovecast Inc., MIT License; implemented here in Rust.

use krill_proto::os::fs::DirBuilderExt as _;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::SystemTime;

/// Cross-platform metadata stamp (`modified`, `len`, plus Unix `ino`/`ctime`) for cheap file caches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
}

impl FileStamp {
    /// Reads the current metadata stamp for `path`, or `None` if inaccessible/missing.
    #[must_use]
    pub fn of(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        Some(Self::from_metadata(&meta))
    }

    #[must_use]
    pub fn from_metadata(meta: &fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        Self {
            modified: meta.modified().ok(),
            len: meta.len(),
            #[cfg(unix)]
            ino: meta.ino(),
            #[cfg(unix)]
            ctime: meta.ctime(),
            #[cfg(unix)]
            ctime_nsec: meta.ctime_nsec(),
        }
    }
}

use gpui::{Context, Div, Hsla, Stateful, div, prelude::*, px};
use serde::Deserialize;

use super::Sidebar;

mod location;
pub use location::{project_worktree_locations, save_project_worktree_location};

pub const COMMENTS_FILE: &str = krill_proto::orchestration::COMMENTS_FILE;

const MAX_FILE_BYTES: u64 = 256 * 1024;
const MAX_COMMENTS: usize = 1_024;
const MAX_COMMENT_CHARS: usize = 256;
const MAX_CLAUDE_WORKTREES: usize = 64;

type Store = krill_proto::orchestration::WorktreeStore;

/// 워크트리 경로의 체크포인트 배지(`REVIEW #128 OWE-626 links 2`)를 구성한다(MK-116, MK-118).
///
/// 미확인 여부·참조 수 같은 도형 정보는 문자열에 유니코드 글리프(`●`·`🔗`)로 넣지 않고
/// [`CheckpointParts`]와 [`checkpoint_badge_element`]에서 `ui::status::unread_dot()`·
/// Lucide 아이콘(`IconName::Link`)+`ui::badge`로 그린다(`docs/STYLEGUIDE.md` §6.4).
pub fn checkpoint_badge_for(sidebar_path: Option<&Path>, worktree: &Path) -> Option<String> {
    checkpoint_badge_for_card(sidebar_path, worktree, false)
}

/// 체크포인트 배지의 구조화된 내용(문자열 뱃지와 그래픽 뱃지가 공유).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointParts {
    pub unread: bool,
    pub status: Option<String>,
    pub pr: Option<u64>,
    pub issue: Option<String>,
    pub refs_len: usize,
}

impl CheckpointParts {
    /// 카드·행에 그리는 라벨 텍스트. 미확인 점과 참조 수는 아이콘으로 그리므로
    /// 문자열에는 상태·PR·이슈·참조 수(`links {n}`)만 남긴다. 미확인은
    /// 행 상태 묶음의 `UNREAD`와 미확인 점이 이미 알리므로 여기서 덧붙이지 않는다.
    #[must_use]
    pub fn label(&self, omit_issue: bool) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(st) = &self.status {
            parts.push(st.clone());
        }
        if let Some(n) = self.pr {
            parts.push(format!("#{n}"));
        }
        if !omit_issue && let Some(iss) = &self.issue {
            parts.push(iss.clone());
        }
        if self.refs_len > 0 {
            parts.push(format!("links {}", self.refs_len));
        }
        if parts.is_empty() {
            return None;
        }
        Some(parts.join(" "))
    }
}

/// 카드 렌더링용 체크포인트 배지. 별도 `issue_badge`가 이미 표시될 때(`omit_issue == true`)는
/// 이슈 키 중복 출력을 생략해 배지가 길어져 잘리는 현상을 막는다(OWE-846).
pub fn checkpoint_badge_for_card(
    sidebar_path: Option<&Path>,
    worktree: &Path,
    omit_issue: bool,
) -> Option<String> {
    checkpoint_badge_parts(sidebar_path, worktree).and_then(|p| p.label(omit_issue))
}

/// 체크포인트 배지의 구조화된 내용을 읽는다. 표시할 정보가 하나도 없으면 `None`.
pub fn checkpoint_badge_parts(
    sidebar_path: Option<&Path>,
    worktree: &Path,
) -> Option<CheckpointParts> {
    let dir = sidebar_path
        .and_then(Path::parent)
        .filter(|p| !p.as_os_str().is_empty())?;
    let store = krill_proto::orchestration::WorktreeStore::load_cached(dir);
    checkpoint_parts_from_store(&store, worktree)
}

pub(super) fn checkpoint_parts_from_store(
    store: &Store,
    worktree: &Path,
) -> Option<CheckpointParts> {
    let candidates = path_aliases(worktree);
    for key in candidates {
        let unread = store.unread.get(&key).copied().unwrap_or(false);
        let status = store
            .statuses
            .get(&key)
            .and_then(|s| krill_proto::orchestration::WorkspaceStatus::parse(s).ok())
            // 진행 상태는 그룹화·보드·저장소에 유지하고 카드의 WIP 장식만 생략한다.
            .filter(|s| *s != krill_proto::orchestration::WorkspaceStatus::InProgress)
            .map(krill_proto::orchestration::WorkspaceStatus::badge_label)
            .map(str::to_owned);
        let pr = store.prs.get(&key).copied();
        let issue = store.issues.get(&key).map(String::as_str);
        let refs_len = store.references.get(&key).map_or(0, Vec::len);
        if !unread && status.is_none() && pr.is_none() && issue.is_none() && refs_len == 0 {
            continue;
        }
        return Some(CheckpointParts {
            unread,
            status,
            pr,
            issue: issue.map(str::to_owned),
            refs_len,
        });
    }
    None
}

/// 체크포인트 배지 그래픽 요소: [미확인 점][라벨 텍스트][링크 아이콘 + 참조 수].
/// 워크트리 카드(`p.worktree_sidebar`) 위에서는 카드보다 밝은 `p.worktree_sidebar_accent`
/// 배경과 `p.muted_foreground` 전경을 쓴다(다크 모드 `#262626` 역전 방지, STYLEGUIDE §3.1).
pub fn checkpoint_badge_element(parts: &CheckpointParts, p: &crate::ui::Palette) -> Div {
    use gpui_component::{Icon, Sizable as _};
    let mut row = div()
        .flex_none()
        .flex()
        .items_center()
        .gap_1()
        .font_family(crate::ui::FONT_UI)
        .text_size(crate::ui::TEXT_XS)
        .text_color(p.muted_foreground);
    if parts.unread {
        row = row.child(crate::ui::status::unread_dot());
    }
    row = row.children(parts.status.iter().map(|st| div().child(st.clone())));
    row = row.children(parts.pr.map(|n| {
        div()
            .font_family(crate::ui::FONT_MONO)
            .child(format!("#{n}"))
    }));
    row = row.children(parts.issue.iter().map(|iss| div().child(iss.clone())));
    if parts.refs_len > 0 {
        row = row.child(
            div()
                .flex()
                .items_center()
                .gap_0p5()
                .child(
                    Icon::new(gpui_kit_assets::IconName::Link)
                        .with_size(crate::ui::ICON_XS)
                        .text_color(p.muted_foreground),
                )
                .child(
                    div()
                        .font_family(crate::ui::FONT_MONO)
                        .child(parts.refs_len.to_string()),
                ),
        );
    }
    row
}

/// 세션 오케스트레이션 배지의 구조화된 내용(워커 이름 또는 지휘자).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrchBadge {
    Worker(String),
    Coordinator,
}

/// 세션이 오케스트레이션 워커 또는 지휘자로 등록되어 있으면 배지를 돌려준다(MK-114, MK-118).
pub fn session_orch_parts(sidebar_path: Option<&Path>, session_id: u64) -> Option<OrchBadge> {
    let dir = sidebar_path
        .and_then(Path::parent)
        .filter(|p| !p.as_os_str().is_empty())?;
    let orch = krill_proto::orchestration::OrchestrationStore::load_cached(dir);
    orch_parts_from_store(&orch, session_id)
}

pub(super) fn orch_parts_from_store(
    orch: &krill_proto::orchestration::OrchestrationStore,
    session_id: u64,
) -> Option<OrchBadge> {
    if let Some(disp) = orch
        .dispatches
        .iter()
        .rev()
        .find(|d| d.session_id == Some(session_id))
    {
        return Some(OrchBadge::Worker(disp.worker_name.clone()));
    }
    if orch
        .runs
        .iter()
        .any(|r| r.coordinator_session_id == Some(session_id))
    {
        return Some(OrchBadge::Coordinator);
    }
    None
}

/// 세션이 오케스트레이션 워커 또는 지휘자로 등록되어 있으면 배지 라벨을 돌려준다(MK-114, MK-118).
///
/// 행 그래픽은 [`session_orch_element`]가 Lucide 워크플로 아이콘(`WORKFLOW_SVG`) +
/// `ui::badge`로 그리며, 이 함수는 스크린 리더·테스트용 텍스트만 돌려준다.
pub fn session_orch_badge(sidebar_path: Option<&Path>, session_id: u64) -> Option<String> {
    match session_orch_parts(sidebar_path, session_id)? {
        OrchBadge::Worker(name) => Some(name),
        // AS-26: 사용자 노출 배지는 카탈로그 키로(한국어 UI에서 영어 노출 금지).
        OrchBadge::Coordinator => Some(crate::i18n::catalog::sidebar::COORD_BADGE.get().to_owned()),
    }
}

/// 세션 오케스트레이션 배지 그래픽 요소: [워크플로 아이콘][워커 이름 또는 지휘자].
/// `ui::badge` 톤(`BadgeTone::Muted`)과 같은 배경·테두리·전경을 써서
/// 사이드바 표면 위에서도 명도 대비를 유지한다(STYLEGUIDE §3.1·§6.2).
pub fn session_orch_element(badge: &OrchBadge, p: &crate::ui::Palette) -> Div {
    let (bg, border, fg) = crate::ui::BadgeTone::Muted.colors(p);
    let label = match badge {
        OrchBadge::Worker(name) => name.clone(),
        OrchBadge::Coordinator => crate::i18n::catalog::sidebar::COORD_BADGE.get().to_owned(),
    };
    div()
        .flex_none()
        .max_w(px(80.))
        .overflow_hidden()
        .flex()
        .items_center()
        .gap_1()
        .px_1p5()
        .py_0p5()
        .rounded_full()
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_size(crate::ui::TEXT_2XS)
        .text_color(fg)
        .child(crate::ui::icons::svg_icon(
            crate::ui::icons::WORKFLOW_SVG,
            crate::ui::ICON_XS,
            fg,
        ))
        .child(div().min_w_0().truncate().child(label))
}

pub(super) fn path_aliases(worktree: &Path) -> Vec<String> {
    let mut out = vec![worktree.to_string_lossy().into_owned()];
    if let Ok(rest) = worktree.strip_prefix("/private") {
        out.push(Path::new("/").join(rest).to_string_lossy().into_owned());
    } else if let Ok(rest) = worktree.strip_prefix("/") {
        out.push(
            Path::new("/private")
                .join(rest)
                .to_string_lossy()
                .into_owned(),
        );
    }
    out
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// 상한 도달 시 가장 오래된 기록(시각 없음은 0, 동점은 경로 사전순)의 키를 고른다.
fn oldest_key(store: &Store) -> Option<String> {
    store
        .comments
        .keys()
        .min_by(|a, b| {
            let ta = store.updated_at.get(*a).copied().unwrap_or(0);
            let tb = store.updated_at.get(*b).copied().unwrap_or(0);
            ta.cmp(&tb).then_with(|| a.cmp(b))
        })
        .cloned()
}

/// 사이드바 설정 파일이나 데몬 소켓 경로에서 상태 디렉터리를 찾는다.
pub fn state_dir_from(sidebar_path: Option<&Path>, socket_path: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = sidebar_path
        .and_then(Path::parent)
        .filter(|p| !p.as_os_str().is_empty())
    {
        return Some(dir.to_path_buf());
    }
    if let Some(dir) = socket_path
        .and_then(Path::parent)
        .and_then(Path::parent)
        .filter(|p| !p.as_os_str().is_empty())
    {
        return Some(dir.to_path_buf());
    }
    krill_proto::daemon::state_dir()
}

/// 사이드바 설정 파일(`sidebar.bin`)이 있는 디렉터리에서 워크트리 코멘트를 읽는다.
pub fn load_comments_from_sidebar_path(sidebar_path: Option<&Path>) -> BTreeMap<PathBuf, String> {
    sidebar_path
        .and_then(Path::parent)
        .filter(|p| !p.as_os_str().is_empty())
        .map(load_comments)
        .unwrap_or_default()
}

/// 이미 로드된 `WorktreeStore`에서 워크트리별 코멘트를 추출한다(`worktree-comments.toml` 재파싱 방지).
pub(super) fn comments_from_store(store: &Store) -> BTreeMap<PathBuf, String> {
    store
        .comments
        .iter()
        .filter_map(|(k, v)| {
            let clean = sanitize(v);
            (!clean.is_empty()).then(|| (PathBuf::from(k), clean))
        })
        .take(MAX_COMMENTS)
        .collect()
}

/// 상태 디렉터리의 `worktree-comments.toml`에서 워크트리별 코멘트를 읽는다.
pub fn load_comments(state_dir: &Path) -> BTreeMap<PathBuf, String> {
    let mut bytes = Vec::new();
    let Ok(file) = fs::File::open(state_dir.join(COMMENTS_FILE)) else {
        return BTreeMap::new();
    };
    if file
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || u64::try_from(bytes.len()).map_or(true, |n| n > MAX_FILE_BYTES)
    {
        return BTreeMap::new();
    }
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return BTreeMap::new();
    };
    let store: Store = toml::from_str(text).unwrap_or_default();
    comments_from_store(&store)
}

/// 테스트·내부 호출에서 워크트리 코멘트를 상태 디렉터리에 기록한다.
/// 시각 기록(`updated_at`)을 함께 읽어 상한 도달 시 가장 오래된 항목을 지운다.
pub fn save_comment(state_dir: &Path, worktree: &Path, comment: &str) -> io::Result<()> {
    let key = krill_proto::orchestration::worktree_key(worktree);
    let clean = sanitize(comment);
    Store::mutate(state_dir, |store| {
        // 손상된 코멘트 값을 정리한다(표시 경로와 같은 sanitize 기준).
        store.comments.retain(|_, v| !sanitize(v).is_empty());
        if clean.is_empty() {
            store.comments.remove(&key);
            store.updated_at.remove(&key);
        } else {
            if store.comments.len() >= MAX_COMMENTS
                && !store.comments.contains_key(&key)
                && let Some(oldest) = oldest_key(store)
            {
                store.comments.remove(&oldest);
                store.updated_at.remove(&oldest);
            }
            store.comments.insert(key.clone(), clean);
            store.updated_at.insert(key, now_secs());
        }
        Ok(())
    })
}

/// 워크트리 경로로 등록된 코멘트를 찾는다.
/// 부모 저장소(`/repo`)와 중첩 워크트리(`/repo/.claude/worktrees/...`) 간에 코멘트가 섞이지 않도록
/// 조상·자손 접두사 매칭은 하지 않고, 정확히 같은 경로(macOS `/private` 심링크 별칭 포함)만 매칭한다.
pub fn comment_for<'a>(
    comments: &'a BTreeMap<PathBuf, String>,
    worktree: &Path,
) -> Option<&'a str> {
    if let Some(exact) = comments.get(worktree).filter(|s| !s.is_empty()) {
        return Some(exact.as_str());
    }
    if let Ok(rest) = worktree.strip_prefix("/private") {
        let alias = Path::new("/").join(rest);
        if let Some(found) = comments.get(&alias).filter(|s| !s.is_empty()) {
            return Some(found.as_str());
        }
    } else if let Ok(rest) = worktree.strip_prefix("/") {
        let alias = Path::new("/private").join(rest);
        if let Some(found) = comments.get(&alias).filter(|s| !s.is_empty()) {
            return Some(found.as_str());
        }
    }
    None
}

fn sanitize(raw: &str) -> String {
    let mapped: String = raw
        .chars()
        .map(|c| {
            if matches!(c, '\n' | '\r' | '\t') {
                ' '
            } else {
                c
            }
        })
        .filter(|c| !c.is_control())
        .collect();
    mapped
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_COMMENT_CHARS)
        .collect()
}

/// 경로 구성 요소에 `.claude/worktrees`가 들어 있는지 판정한다.
pub fn is_claude_worktree(path: &Path) -> bool {
    let mut comps = path.components().peekable();
    while let Some(c) = comps.next() {
        if c.as_os_str() == ".claude"
            && comps
                .peek()
                .is_some_and(|next| next.as_os_str() == "worktrees")
        {
            return true;
        }
    }
    false
}

/// 정렬된 워크트리 목록을 일반 워크트리와 `.claude/worktrees` 외부 워크트리로 가른다.
/// 주 저장소 루트(`repo`) 자신은 숨기지 않는다.
pub fn partition_trees<'a>(
    repo: &Path,
    trees: Vec<&'a PathBuf>,
) -> (Vec<&'a PathBuf>, Vec<&'a PathBuf>) {
    trees
        .into_iter()
        .partition(|tree| tree.as_path() == repo || !is_claude_worktree(tree))
}

/// `<repo>/.claude/worktrees` 아래에 있는 디렉터리도 스냅샷에 보탠다(이미 있으면 중복 추가하지 않음).
/// AS-09: 디렉터리 자체의 mtime이 그대로면 재스캔하지 않는다. `apply`가 0.5초마다 UI 스레드에서
/// 부르고 백그라운드 조회가 같은 함수를 이미 실행하므로, 매번 `read_dir`+`canonicalize`(최대 64개)를
/// 반복하면 네트워크·외장 볼륨에서 UI가 멈춘다. 새 워크트리는 부모 mtime을 바꾸므로 발견이 늦어지지 않는다.
pub fn include_claude_worktrees(trees: &mut BTreeMap<PathBuf, Vec<PathBuf>>) {
    for (repo, list) in trees.iter_mut() {
        for path in discover_claude_worktrees(repo) {
            if !list.contains(&path) {
                list.push(path);
            }
        }
    }
}

pub const PROJECTS_FILE: &str = "projects.toml";
const MAX_PROJECTS_BYTES: u64 = 512 * 1024;

/// OWE-852: `프로젝트 추가`로 연 폴더를 `<state_dir>/projects.toml`에 영속 등록한다.
/// 이미 등록(동일 경로, 미보관)돼 있으면 `Ok(false)`로 아무것도 쓰지 않는다.
/// 보관(`archived`)된 동일 경로는 보관 해제하고 `Ok(true)`를 돌려준다.
/// 파싱 실패·상한 초과 등에서는 폴더 열기를 막지 않도록 `Ok(false)`로 조용히 넘어간다.
pub fn register_project(state_dir: &Path, path: &Path) -> io::Result<bool> {
    // Opening a tab from a bot chat starts in the bot's home; that folder belongs to the bot.
    if super::options::is_bot_home(path) {
        return Ok(false);
    }
    let cleaned = path
        .to_str()
        .and_then(|s| {
            krill_proto::orchestration::strip_workspace_instance(s).filter(|_| !path.exists())
        })
        .map(PathBuf::from);
    let path = cleaned.as_deref().unwrap_or(path);
    // linked 워크트리(⌘N으로 만든 탭 등)는 독립 프로젝트가 아니라 주 워크트리(저장소)로 등록한다.
    let main = main_worktree(path);
    let path = main.as_deref().unwrap_or(path);
    let normalized = normalize_project_path(path);
    if normalized.is_empty() || !Path::new(&normalized).is_dir() {
        return Ok(false);
    }
    let file_path = state_dir.join(PROJECTS_FILE);
    let _guard = krill_proto::config_document::lock_toml(&file_path)?;
    let mut raw = String::new();
    if let Ok(file) = fs::File::open(&file_path) {
        let mut bytes = Vec::new();
        if file
            .take(MAX_PROJECTS_BYTES.saturating_add(1))
            .read_to_end(&mut bytes)
            .is_err()
            || u64::try_from(bytes.len()).map_or(true, |n| n > MAX_PROJECTS_BYTES)
        {
            return Ok(false);
        }
        if !bytes.is_empty() {
            match std::str::from_utf8(&bytes) {
                Ok(text) => raw.push_str(text),
                Err(_) => return Ok(false),
            }
        }
    }
    let mut value: toml::Value = if raw.trim().is_empty() {
        toml::Value::Table(toml::map::Map::new())
    } else {
        match toml::from_str(&raw) {
            Ok(v) => v,
            Err(_) => return Ok(false),
        }
    };
    let Some(table) = value.as_table_mut() else {
        return Ok(false);
    };
    let projects = table
        .entry("projects".to_owned())
        .or_insert(toml::Value::Array(Vec::new()));
    let Some(list) = projects.as_array_mut() else {
        return Ok(false);
    };
    for entry in list.iter_mut() {
        let Some(item) = entry.as_table_mut() else {
            continue;
        };
        let entry_path = item
            .get("path")
            .and_then(toml::Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned();
        if !same_project_path(&entry_path, &normalized) {
            continue;
        }
        let archived = item
            .get("archived")
            .and_then(toml::Value::as_bool)
            .unwrap_or(false);
        if archived {
            item.insert("archived".to_owned(), toml::Value::Boolean(false));
            write_projects_file(&file_path, &value)?;
            return Ok(true);
        }
        return Ok(false);
    }
    let basename = Path::new(&normalized)
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("project")
        .to_owned();
    let kind = if Path::new(&normalized).join(".git").exists() {
        "git"
    } else {
        "folder"
    };
    let mut used: Vec<String> = list
        .iter()
        .filter_map(|e| {
            e.as_table()?
                .get("id")
                .and_then(toml::Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    let mut id = slugify_project_id(&basename);
    if used.iter().any(|u| u == &id) {
        let mut n: u32 = 2;
        loop {
            let candidate = format!("{id}-{n}");
            if !used.iter().any(|u| u == &candidate) {
                id = candidate;
                break;
            }
            n = n.saturating_add(1);
            if n > 9999 {
                return Ok(false);
            }
        }
    }
    used.push(id.clone());
    let mut item = toml::map::Map::new();
    item.insert("id".to_owned(), toml::Value::String(id));
    item.insert("path".to_owned(), toml::Value::String(normalized.clone()));
    item.insert("display_name".to_owned(), toml::Value::String(basename));
    item.insert("kind".to_owned(), toml::Value::String(kind.to_owned()));
    item.insert("pinned".to_owned(), toml::Value::Boolean(false));
    item.insert("archived".to_owned(), toml::Value::Boolean(false));
    list.push(toml::Value::Table(item));
    write_projects_file(&file_path, &value)?;
    Ok(true)
}

/// Resolve `(repo_root, worktree_or_folder_path, branch)` on a worker thread and
/// persist `repo_root` to `<state_dir>/projects.toml` when `path` is an existing directory.
/// Returns `Ok(Some(...))` even if the project was already registered in `projects.toml`.
pub fn register_project_resolved(
    state_dir: &Path,
    path: &Path,
) -> io::Result<Option<(PathBuf, PathBuf, Option<String>)>> {
    let cleaned = path
        .to_str()
        .and_then(|s| {
            krill_proto::orchestration::strip_workspace_instance(s).filter(|_| !path.exists())
        })
        .map(PathBuf::from);
    let path = cleaned.as_deref().unwrap_or(path);
    let wt_norm = normalize_project_path(path);
    if wt_norm.is_empty() || !Path::new(&wt_norm).is_dir() {
        return Ok(None);
    }
    let wt = PathBuf::from(&wt_norm);
    let repo = main_worktree(&wt)
        .map(|m| PathBuf::from(normalize_project_path(&m)))
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| wt.clone());
    let _ = register_project(state_dir, &wt)?;
    let branch = super::ipc::branch(&wt);
    Ok(Some((repo, wt, branch)))
}

/// linked git 워크트리면 주 워크트리 경로. `.git` 파일 → `gitdir` → `commondir`를 따라간다.
/// 주 워크트리(`.git` 디렉터리)·서브모듈(`commondir` 없음)·git 아님은 `None`.
fn main_worktree(path: &Path) -> Option<PathBuf> {
    let link = fs::read_to_string(path.join(".git")).ok()?;
    let gitdir = path.join(link.strip_prefix("gitdir:")?.trim());
    let common = fs::read_to_string(gitdir.join("commondir")).ok()?;
    let common = krill_proto::os::canonicalize(&gitdir.join(common.trim())).ok()?;
    if common.file_name()? != ".git" {
        return None;
    }
    common.parent().map(Path::to_path_buf)
}

fn normalize_project_path(path: &Path) -> String {
    if path.as_os_str().is_empty() {
        return String::new();
    }
    let canonical = krill_proto::os::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    canonical.to_string_lossy().trim().to_owned()
}

/// 저장된 경로를 정리한다. 예전 Windows 앱은 `\\?\C:\…`로 등록해 셸이 알린 cwd(`C:\…`)와 맞지 않았다.
fn clean_stored_path(raw: &str) -> String {
    let clean = krill_proto::orchestration::clean_workspace_path_str(raw);
    krill_proto::os::shell_path(Path::new(&clean))
        .to_string_lossy()
        .into_owned()
}

fn strip_private_prefix(s: &str) -> &str {
    s.strip_prefix("/private").unwrap_or(s)
}

fn same_project_path(a: &str, b: &str) -> bool {
    let a = a.trim();
    let b = b.trim();
    if a == b {
        return true;
    }
    strip_private_prefix(a) == strip_private_prefix(b)
}

fn slugify_project_id(name: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = true;
    for c in name.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 64 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_owned();
    if trimmed.is_empty() {
        "project".to_owned()
    } else {
        trimmed
    }
}

fn write_projects_file(path: &Path, value: &toml::Value) -> io::Result<()> {
    let body = toml::to_string(value).map_err(io::Error::other)?;
    write_projects_body(path, &body)
}

fn write_projects_body(path: &Path, body: &str) -> io::Result<()> {
    if u64::try_from(body.len()).map_or(true, |n| n > MAX_PROJECTS_BYTES) {
        return Err(io::Error::new(
            io::ErrorKind::QuotaExceeded,
            "projects.toml exceeds size limit",
        ));
    }
    let Some(parent) = path.parent() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "projects path has no parent",
        ));
    };
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    builder.mode(0o700);
    builder.create(parent)?;
    let tmp = parent.join(format!(".{}.tmp.{}", PROJECTS_FILE, std::process::id()));
    let result = (|| -> io::Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp)?;
        file.write_all(body.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        fs::remove_file(&tmp).ok();
    }
    result
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ImportedProjectsFile {
    #[serde(default)]
    projects: Vec<ImportedProject>,
    #[serde(default)]
    worktrees: BTreeMap<String, ImportedWorktreeMeta>,
    #[serde(default)]
    lineage: BTreeMap<String, ImportedWorktreeLineage>,
}

/// `projects.toml`에 저장된 프로젝트 아이콘 명세(Orca `RepoIcon` 패리티).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, Deserialize)]
pub struct ImportedRepoIcon {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub value: String,
}

#[derive(Debug, Default, Deserialize)]
struct ImportedProject {
    #[serde(default)]
    id: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    badge_color: Option<String>,
    #[serde(default)]
    repo_icon: Option<ImportedRepoIcon>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    host_id: Option<String>,
    #[serde(default)]
    worktree_base_path: Option<String>,
    #[serde(default)]
    pinned: bool,
    #[serde(default)]
    archived: bool,
}

#[derive(Debug, Default, Deserialize)]
struct ImportedWorktreeMeta {
    #[serde(default)]
    repo_id: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    comment: Option<String>,
    #[serde(default)]
    workspace_status: Option<String>,
    #[serde(default)]
    pinned: bool,
    #[serde(default)]
    archived: bool,
    #[serde(default)]
    issue: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct ImportedWorktreeLineage {
    #[serde(default)]
    repo_id: Option<String>,
    #[serde(default)]
    worktree_path: String,
    #[serde(default)]
    branch: Option<String>,
}

/// `<state_dir>/projects.toml`에 등록된 이관 프로젝트 경로 집합(OWE-900 자동 접힘 판정용).
/// 보관·원격 프로젝트를 제외한 로컬 프로젝트의 다듬은 경로만 담는다.
pub(super) fn imported_repo_paths_from(file: Option<&ImportedProjectsFile>) -> BTreeSet<String> {
    let Some(file) = file else {
        return BTreeSet::new();
    };
    file.projects
        .iter()
        .filter(|p| !p.archived && p.host_id.is_none())
        .map(|p| p.path.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

type ProjectsCacheEntry = (Option<FileStamp>, Option<Arc<ImportedProjectsFile>>);

static PROJECTS_FILE_CACHE: LazyLock<Mutex<BTreeMap<PathBuf, ProjectsCacheEntry>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

#[cfg(test)]
pub(super) static IMPORTED_PROJECTS_PARSES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// `(mtime, len, ino/ctime)` 캐시를 거쳐 `<state_dir>/projects.toml`을 1회만 파싱한다.
pub(super) fn load_imported_projects_cached(state_dir: &Path) -> Option<Arc<ImportedProjectsFile>> {
    let path = state_dir.join(PROJECTS_FILE);
    let stamp = FileStamp::of(&path);
    if let Ok(guard) = PROJECTS_FILE_CACHE.lock()
        && let Some((cached_stamp, cached_file)) = guard.get(&path)
        && *cached_stamp == stamp
    {
        return cached_file.clone();
    }
    let parsed = load_imported_projects_uncached(state_dir).map(Arc::new);
    // repair_projects_file_on_disk may have rewritten the file, so re-stat before caching.
    let final_stamp = FileStamp::of(&path);
    if let Ok(mut guard) = PROJECTS_FILE_CACHE.lock() {
        if guard.len() >= 64 && !guard.contains_key(&path) {
            guard.clear();
        }
        guard.insert(path, (final_stamp, parsed.clone()));
    }
    parsed
}

fn load_imported_projects(state_dir: &Path) -> Option<Arc<ImportedProjectsFile>> {
    load_imported_projects_cached(state_dir)
}

fn load_imported_projects_uncached(state_dir: &Path) -> Option<ImportedProjectsFile> {
    let mut bytes = Vec::new();
    let file = fs::File::open(state_dir.join(PROJECTS_FILE)).ok()?;
    if file
        .take(MAX_PROJECTS_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || u64::try_from(bytes.len()).map_or(true, |n| n > MAX_PROJECTS_BYTES)
    {
        return None;
    }
    let text = std::str::from_utf8(&bytes).ok()?;
    #[cfg(test)]
    IMPORTED_PROJECTS_PARSES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut parsed: ImportedProjectsFile = toml::from_str(text).ok()?;
    if sanitize_imported_projects(&mut parsed) {
        repair_projects_file_on_disk(state_dir, text);
    }
    Some(parsed)
}

fn sanitize_imported_projects(file: &mut ImportedProjectsFile) -> bool {
    let mut changed = false;
    let mut cleaned_projects: Vec<ImportedProject> = Vec::with_capacity(file.projects.len());
    for mut proj in std::mem::take(&mut file.projects) {
        if proj.host_id.is_none() {
            let clean_path = clean_stored_path(&proj.path);
            if clean_path != proj.path.trim() {
                changed = true;
                if krill_proto::orchestration::strip_workspace_instance(&proj.display_name)
                    .is_some()
                {
                    Path::new(&clean_path)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&clean_path)
                        .clone_into(&mut proj.display_name);
                }
                proj.path = clean_path;
            }
            if cleaned_projects
                .iter()
                .any(|p| p.host_id.is_none() && same_project_path(&p.path, &proj.path))
            {
                changed = true;
                continue;
            }
        }
        cleaned_projects.push(proj);
    }
    file.projects = cleaned_projects;

    let mut worktrees = BTreeMap::new();
    for (k, v) in std::mem::take(&mut file.worktrees) {
        let clean_k = clean_stored_path(&k);
        if clean_k != k.trim() {
            changed = true;
        }
        worktrees.entry(clean_k).or_insert(v);
    }
    file.worktrees = worktrees;

    let mut lineage = BTreeMap::new();
    for (k, mut v) in std::mem::take(&mut file.lineage) {
        let clean_k = clean_stored_path(&k);
        let clean_wt = clean_stored_path(&v.worktree_path);
        if clean_k != k.trim() || clean_wt != v.worktree_path.trim() {
            changed = true;
        }
        v.worktree_path = clean_wt;
        lineage.entry(clean_k).or_insert(v);
    }
    file.lineage = lineage;
    changed
}

fn repair_projects_file_on_disk(state_dir: &Path, raw: &str) {
    let path = state_dir.join(PROJECTS_FILE);
    let Ok(_guard) = krill_proto::config_document::lock_toml(&path) else {
        return;
    };
    // The snapshot was read before taking the lock. A newer edit must win.
    if !fs::read_to_string(&path).is_ok_and(|current| current == raw) {
        return;
    }
    let Ok(mut doc) = toml::from_str::<toml::Value>(raw) else {
        return;
    };
    let Some(root) = doc.as_table_mut() else {
        return;
    };
    let mut changed = false;
    if let Some(toml::Value::Array(projects)) = root.get_mut("projects") {
        let mut kept: Vec<toml::Value> = Vec::with_capacity(projects.len());
        let mut canonical_id_by_path: Vec<(String, String)> = Vec::new();
        for item in projects.iter() {
            let Some(tbl) = item.as_table() else {
                continue;
            };
            if tbl.get("host_id").is_some() {
                continue;
            }
            let p = tbl.get("path").and_then(toml::Value::as_str).unwrap_or("");
            let id = tbl.get("id").and_then(toml::Value::as_str).unwrap_or("");
            if krill_proto::orchestration::strip_workspace_instance(p).is_none()
                && !p.trim().is_empty()
                && !id.trim().is_empty()
            {
                canonical_id_by_path.push((p.trim().to_owned(), id.trim().to_owned()));
            }
        }
        for mut item in std::mem::take(projects) {
            let Some(tbl) = item.as_table_mut() else {
                kept.push(item);
                continue;
            };
            if tbl.get("host_id").is_some() {
                kept.push(item);
                continue;
            }
            let p = tbl
                .get("path")
                .and_then(toml::Value::as_str)
                .unwrap_or("")
                .to_owned();
            let clean_p = clean_stored_path(&p);
            if clean_p != p.trim() {
                changed = true;
                if canonical_id_by_path
                    .iter()
                    .any(|(cp, _)| same_project_path(cp, &clean_p))
                    || kept.iter().any(|existing| {
                        existing
                            .as_table()
                            .and_then(|t| t.get("path"))
                            .and_then(toml::Value::as_str)
                            .is_some_and(|ep| same_project_path(ep, &clean_p))
                    })
                {
                    continue;
                }
                tbl.insert("path".to_owned(), toml::Value::String(clean_p.clone()));
                if let Some(dn) = tbl.get("display_name").and_then(toml::Value::as_str)
                    && krill_proto::orchestration::strip_workspace_instance(dn).is_some()
                {
                    let base = Path::new(&clean_p)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&clean_p)
                        .to_owned();
                    tbl.insert("display_name".to_owned(), toml::Value::String(base));
                }
            }
            kept.push(item);
        }
        *projects = kept;
    }
    for table_name in ["worktrees", "lineage"] {
        if let Some(toml::Value::Table(tbl)) = root.get_mut(table_name) {
            let mut next = toml::map::Map::new();
            for (k, mut v) in std::mem::take(tbl) {
                let clean_k = clean_stored_path(&k);
                if clean_k != k.trim() {
                    changed = true;
                }
                if table_name == "lineage"
                    && let Some(vt) = v.as_table_mut()
                    && let Some(wp) = vt
                        .get("worktree_path")
                        .and_then(toml::Value::as_str)
                        .map(str::to_owned)
                {
                    let clean_wp = clean_stored_path(&wp);
                    if clean_wp != wp.trim() {
                        changed = true;
                        vt.insert("worktree_path".to_owned(), toml::Value::String(clean_wp));
                    }
                }
                next.entry(clean_k).or_insert(v);
            }
            *tbl = next;
        }
    }
    if changed {
        write_projects_file(&state_dir.join(PROJECTS_FILE), &doc).ok();
    }
}

fn resolve_repo_for_worktree(
    projects: &[ImportedProject],
    repo_id: Option<&str>,
    wt_path: &Path,
) -> PathBuf {
    let wt_norm = normalize_imported_path(wt_path);
    if let Some(id) = repo_id
        && let Some(proj) = projects
            .iter()
            .find(|p| !p.archived && p.host_id.is_none() && p.id == id)
    {
        return normalize_imported_path(Path::new(proj.path.trim()));
    }
    if let Some(proj) = projects.iter().find(|p| {
        !p.archived
            && p.host_id.is_none()
            && !p.path.trim().is_empty()
            && ({
                let repo_norm = normalize_imported_path(Path::new(p.path.trim()));
                wt_norm == repo_norm || wt_norm.starts_with(&repo_norm)
            })
    }) {
        return normalize_imported_path(Path::new(proj.path.trim()));
    }
    wt_norm
}

/// 이관 경로 정규화(OWE-803). 존재하면 `fs::canonicalize`로 풀고,
/// 없으면 macOS 기본 별칭(`/tmp`·`/var`·`/etc` → `/private/...`)만 어휘적으로 맞춘다.
/// 과거 이관분(`[[projects]]` 원본 경로 vs `[worktrees]` 정규 경로)이 섞인 파일도
/// 사이드바에서 하나의 저장소로 합쳐지도록 읽는 쪽에서도 정규화한다.
/// 별칭 후보가 아니면 시스템 콜 없이 그대로 둔다(스냅샷 폴링 부하 방지).
fn normalize_imported_path(path: &Path) -> PathBuf {
    let cleaned = path
        .to_str()
        .and_then(|s| {
            krill_proto::orchestration::strip_workspace_instance(s).filter(|_| !path.exists())
        })
        .map(PathBuf::from);
    let path = cleaned.as_deref().unwrap_or(path);
    if !["/tmp", "/var", "/etc", "/private"]
        .iter()
        .any(|prefix| path.starts_with(prefix))
    {
        return path.to_path_buf();
    }
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    for base in ["tmp", "var", "etc"] {
        let prefix = Path::new("/").join(base);
        if let Ok(rest) = path.strip_prefix(&prefix) {
            let aliased = Path::new("/private").join(base).join(rest);
            if let Ok(canon) = fs::canonicalize(&aliased) {
                return canon;
            }
            return aliased;
        }
    }
    path.to_path_buf()
}

/// 로컬 원본 저장소(`repo`)가 실제로 존재할 때 삭제된 하위 워크트리(`wt_path != repo`)는 유령 행으로 넣지 않는다.
fn is_missing_local_worktree(repo: &Path, wt_path: &Path) -> bool {
    repo != wt_path
        && repo.is_dir()
        && fs::metadata(wt_path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
}

/// `<state_dir>/projects.toml`(Orca 이관 프로젝트·워크트리·계보)을 사이드바 스냅샷 트리와 브랜치 메타에 병합한다.
pub fn include_imported_projects(
    state_dir: &Path,
    trees: &mut BTreeMap<PathBuf, Vec<PathBuf>>,
    meta: &mut super::Meta,
) {
    let file = load_imported_projects_cached(state_dir);
    include_imported_projects_from(file.as_deref(), trees, meta);
}

pub(super) fn include_imported_projects_from(
    file: Option<&ImportedProjectsFile>,
    trees: &mut BTreeMap<PathBuf, Vec<PathBuf>>,
    meta: &mut super::Meta,
) {
    let Some(file) = file else {
        return;
    };
    for proj in &file.projects {
        if proj.archived || proj.host_id.is_some() || proj.path.trim().is_empty() {
            continue;
        }
        let repo = normalize_imported_path(Path::new(proj.path.trim()));
        // v0.1.8이 linked 워크트리를 프로젝트로 등록했다. 주 저장소 그룹 안에 넣어 중복 그룹을 막는다.
        let key =
            main_worktree(&repo).map_or_else(|| repo.clone(), |m| normalize_imported_path(&m));
        if is_missing_local_worktree(&key, &repo) {
            continue;
        }
        let list = trees.entry(key).or_default();
        if !list.contains(&repo) {
            list.push(repo);
        }
    }
    for (wt_key, wt) in &file.worktrees {
        if wt.archived || wt_key.trim().is_empty() {
            continue;
        }
        let wt_path = normalize_imported_path(Path::new(wt_key.trim()));
        let repo = resolve_repo_for_worktree(&file.projects, wt.repo_id.as_deref(), &wt_path);
        if is_missing_local_worktree(&repo, &wt_path) {
            continue;
        }
        let list = trees.entry(repo).or_default();
        if !list.contains(&wt_path) {
            list.push(wt_path);
        }
    }
    for (lin_key, lin) in &file.lineage {
        let wt_str = if lin.worktree_path.trim().is_empty() {
            lin_key.trim()
        } else {
            lin.worktree_path.trim()
        };
        if wt_str.is_empty() {
            continue;
        }
        let wt_path = normalize_imported_path(Path::new(wt_str));
        let repo = resolve_repo_for_worktree(&file.projects, lin.repo_id.as_deref(), &wt_path);
        if is_missing_local_worktree(&repo, &wt_path) {
            continue;
        }
        let list = trees.entry(repo).or_default();
        if !list.contains(&wt_path) {
            list.push(wt_path.clone());
        }
        if let Some(ref branch) = lin.branch
            && !branch.trim().is_empty()
        {
            let entry = meta.entry(wt_path).or_default();
            if entry.branch.is_none() {
                entry.branch = Some(branch.trim().to_owned());
            }
        }
    }
    for wt_path in trees.values().flatten() {
        if let Some(live) = super::ipc::branch(wt_path) {
            meta.entry(wt_path.clone()).or_default().branch = Some(live);
        }
    }
}

/// `<state_dir>/projects.toml`에서 지정한 저장소·폴더 프로젝트와 소속 워크트리·계보 항목을 제거한다(OWE-845).
pub fn remove_imported_project(state_dir: &Path, project_path: &Path) {
    let path = state_dir.join(PROJECTS_FILE);
    let Ok(_guard) = krill_proto::config_document::lock_toml(&path) else {
        return;
    };
    let mut bytes = Vec::new();
    let Ok(file) = fs::File::open(&path) else {
        return;
    };
    if file
        .take(MAX_PROJECTS_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || u64::try_from(bytes.len()).map_or(true, |n| n > MAX_PROJECTS_BYTES)
    {
        return;
    }
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return;
    };
    let Ok(mut doc) = toml::from_str::<toml::Value>(text) else {
        return;
    };
    let Some(root) = doc.as_table_mut() else {
        return;
    };
    let aliases = path_aliases(project_path);
    let matches_project = |candidate: &str| {
        let trimmed = candidate.trim();
        !trimmed.is_empty()
            && aliases
                .iter()
                .any(|a| trimmed == a || Path::new(trimmed).starts_with(a))
    };
    let mut removed_ids = Vec::new();
    let mut changed = false;
    if let Some(toml::Value::Array(projects)) = root.get_mut("projects") {
        let before = projects.len();
        projects.retain(|item| {
            let Some(tbl) = item.as_table() else {
                return true;
            };
            let p = tbl.get("path").and_then(toml::Value::as_str).unwrap_or("");
            if aliases.iter().any(|a| p.trim() == a) {
                if let Some(id) = tbl.get("id").and_then(toml::Value::as_str)
                    && !id.trim().is_empty()
                {
                    removed_ids.push(id.trim().to_owned());
                }
                false
            } else {
                true
            }
        });
        changed |= projects.len() != before;
    }
    if let Some(toml::Value::Table(worktrees)) = root.get_mut("worktrees") {
        let before = worktrees.len();
        worktrees.retain(|wt_key, val| {
            let repo_id = val
                .as_table()
                .and_then(|t| t.get("repo_id"))
                .and_then(toml::Value::as_str)
                .map(str::trim);
            let by_id = repo_id.is_some_and(|id| removed_ids.iter().any(|r| r == id));
            !(by_id || matches_project(wt_key))
        });
        changed |= worktrees.len() != before;
    }
    if let Some(toml::Value::Table(lineage)) = root.get_mut("lineage") {
        let before = lineage.len();
        lineage.retain(|lin_key, val| {
            let tbl = val.as_table();
            let repo_id = tbl
                .and_then(|t| t.get("repo_id"))
                .and_then(toml::Value::as_str)
                .map(str::trim);
            let wt_path = tbl
                .and_then(|t| t.get("worktree_path"))
                .and_then(toml::Value::as_str)
                .unwrap_or(lin_key);
            let by_id = repo_id.is_some_and(|id| removed_ids.iter().any(|r| r == id));
            !(by_id || matches_project(lin_key) || matches_project(wt_path))
        });
        changed |= lineage.len() != before;
    }
    if !changed {
        return;
    }
    let Ok(serialized) = toml::to_string_pretty(&doc) else {
        return;
    };
    let tmp = path.with_extension("toml.tmp");
    if fs::write(&tmp, serialized.as_bytes()).is_err() {
        return;
    }
    fs::rename(&tmp, &path).ok();
}

/// Resolve occupied aliases before inserting imported defaults.
pub(super) fn imported_entry<'a, T>(
    map: &'a mut BTreeMap<PathBuf, T>,
    path: &Path,
) -> std::collections::btree_map::Entry<'a, PathBuf, T> {
    let key = if map.contains_key(path) {
        path.to_path_buf()
    } else {
        map.keys()
            .find(|key| krill_proto::path::equivalent(key, path))
            .cloned()
            .unwrap_or_else(|| path.to_path_buf())
    };
    map.entry(key)
}

/// `<state_dir>/projects.toml` 표시 설정을 읽는다. 동등한 경로의 설정이 있으면
/// 사용자가 해제한 핀·비운 이름도 그대로 보존한다(`OWE-767`).
#[cfg(test)]
pub(super) fn apply_imported_project_prefs(
    state_dir: &Path,
    prefs: &mut super::Preferences,
    comments: &mut BTreeMap<PathBuf, String>,
    issues: &mut BTreeMap<PathBuf, String>,
    statuses: &mut BTreeMap<PathBuf, krill_proto::orchestration::WorkspaceStatus>,
) {
    let file = load_imported_projects_cached(state_dir);
    apply_imported_project_prefs_from(file.as_deref(), prefs, comments, issues, statuses);
}

pub(super) fn apply_imported_project_prefs_from(
    file: Option<&ImportedProjectsFile>,
    prefs: &mut super::Preferences,
    comments: &mut BTreeMap<PathBuf, String>,
    issues: &mut BTreeMap<PathBuf, String>,
    statuses: &mut BTreeMap<PathBuf, krill_proto::orchestration::WorkspaceStatus>,
) {
    let Some(file) = file else {
        return;
    };
    for proj in &file.projects {
        if proj.archived || proj.host_id.is_some() || proj.path.trim().is_empty() {
            continue;
        }
        let repo = normalize_imported_path(Path::new(proj.path.trim()));
        let dn = proj.display_name.trim();
        if (!dn.is_empty() || proj.pinned)
            && let std::collections::btree_map::Entry::Vacant(vacant) = imported_entry(prefs, &repo)
        {
            vacant.insert(super::Preference {
                pinned: proj.pinned,
                name: dn.to_owned(),
            });
        }
    }
    for (wt_key, wt) in &file.worktrees {
        if wt.archived || wt_key.trim().is_empty() {
            continue;
        }
        let wt_path = normalize_imported_path(Path::new(wt_key.trim()));
        let dn = wt
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if (dn.is_some() || wt.pinned)
            && let std::collections::btree_map::Entry::Vacant(vacant) =
                imported_entry(prefs, &wt_path)
        {
            vacant.insert(super::Preference {
                pinned: wt.pinned,
                name: dn.unwrap_or_default().to_owned(),
            });
        }
        if let Some(ref c) = wt.comment {
            let clean = sanitize(c);
            if !clean.is_empty() {
                imported_entry(comments, &wt_path).or_insert(clean);
            }
        }
        if let Some(ref iss) = wt.issue
            && !iss.trim().is_empty()
        {
            imported_entry(issues, &wt_path).or_insert_with(|| iss.trim().to_owned());
        }
        if let Some(ref st_str) = wt.workspace_status
            && let Ok(st) = krill_proto::orchestration::WorkspaceStatus::parse(st_str)
        {
            imported_entry(statuses, &wt_path).or_insert(st);
        }
    }
}

/// 사이드바 프로젝트 헤더에 그릴 이름·배지 색·아이콘 정보.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectVisualMeta {
    pub display_name: Option<String>,
    pub badge_color: Option<String>,
    pub icon: Option<crate::ui::icons::ProjectIcon>,
}

pub use krill_proto::project_icon::{
    MAX_ICON_IMAGE_BYTES, MAX_ICON_SOURCE_BYTES, REPO_ICON_DIR, REPO_ICON_FILE_STEMS,
    REPO_ICON_RASTER_EXTS, REPO_ICON_SOURCE_FILES, cache_data_url_icon, cached_icon_path_for_url,
    detect_cargo_homepage_favicon_url, detect_github_avatar_url, detect_local_file_icon,
    detect_package_homepage_favicon_url, favicon_url_from_website, github_avatar_slug,
    has_valid_icon_bytes, write_cached_icon_bytes,
};
use krill_proto::project_icon::{
    ProbedIconSource as CachedIconOutcome, extract_icon_link_hrefs, has_valid_icon_magic,
    is_valid_svg_bytes, parse_git_config_remotes, probe_project_icon_source, short_sha256_hex,
};

#[cfg(not(test))]
static IN_FLIGHT_ICON_URLS: LazyLock<Mutex<BTreeSet<String>>> =
    LazyLock::new(|| Mutex::new(BTreeSet::new()));

/// 받기에 실패한 URL과 다시 시도할 시각. 사이드바 스냅샷은 2초마다 아이콘을 다시 풀므로, 이게 없으면 실패한 URL마다
/// 2초 주기로 `curl`을 띄운다. 네트워크 오류는 곧 풀릴 수 있어 짧게, 이미지가 아닌 응답은 길게 쉰다.
#[cfg(not(test))]
static FAILED_ICON_URLS: LazyLock<Mutex<BTreeMap<String, std::time::Instant>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

#[cfg(not(test))]
const ICON_RETRY_AFTER_NETWORK_ERROR: std::time::Duration = std::time::Duration::from_secs(60);

#[cfg(not(test))]
const ICON_RETRY_AFTER_INVALID_IMAGE: std::time::Duration = std::time::Duration::from_secs(600);

const REMOTE_ICON_CURL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(7);

fn remote_icon_curl_args(clean_url: &str) -> [&str; 12] {
    [
        "-fsSL",
        "--globoff",
        "--proto",
        "=http,https",
        "--proto-redir",
        "=http,https",
        "--max-time",
        "5",
        "--max-filesize",
        "262144",
        "--",
        clean_url,
    ]
}

fn build_remote_icon_command(
    tool: impl AsRef<OsStr>,
    url: &str,
) -> Option<(String, std::process::Command)> {
    let clean_url = crate::terminal::path_link::sanitize_http_url(url)?;
    let mut cmd = crate::platform::background_command(tool);
    cmd.args(remote_icon_curl_args(&clean_url));
    Some((clean_url, cmd))
}

fn fetch_remote_icon_bytes_with_tool(tool: impl AsRef<OsStr>, url: &str) -> io::Result<Vec<u8>> {
    let Some((_, mut cmd)) = build_remote_icon_command(tool, url) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid remote icon URL",
        ));
    };
    let out = crate::settings::child::output(
        &mut cmd,
        REMOTE_ICON_CURL_TIMEOUT,
        u64::try_from(MAX_ICON_IMAGE_BYTES).unwrap_or(u64::MAX),
    )?;
    if !out.status.success() {
        return Err(io::Error::other("remote icon fetch failed"));
    }
    Ok(out.stdout)
}

#[cfg(not(test))]
fn fetch_remote_icon_bytes(url: &str) -> io::Result<Vec<u8>> {
    fetch_remote_icon_bytes_with_tool(crate::updater::system_tool("curl"), url)
}
fn resolve_or_fetch_remote_icon(
    url: &str,
    cache_dir: &Path,
) -> Option<crate::ui::icons::ProjectIcon> {
    let clean_url = crate::terminal::path_link::sanitize_http_url(url)?;
    let target = cached_icon_path_for_url(cache_dir, &clean_url);
    if has_valid_icon_magic(&target) {
        return Some(crate::ui::icons::ProjectIcon::Image(target));
    }
    #[cfg(not(test))]
    if !krill_log::is_test_process() && std::env::var_os("KRILL_TEST_OFFLINE").is_none() {
        let recently_failed = FAILED_ICON_URLS.lock().is_ok_and(|mut failed| {
            let now = std::time::Instant::now();
            failed.retain(|_, retry_at| *retry_at > now);
            failed.contains_key(&clean_url)
        });
        let should_spawn = !recently_failed
            && IN_FLIGHT_ICON_URLS
                .lock()
                .is_ok_and(|mut set| set.insert(clean_url.clone()));
        if should_spawn {
            std::thread::spawn(move || {
                let retry_after = match fetch_remote_icon_bytes(&clean_url) {
                    Ok(bytes) => write_cached_icon_bytes(&target, &bytes)
                        .err()
                        .map(|_| ICON_RETRY_AFTER_INVALID_IMAGE),
                    Err(_) => Some(ICON_RETRY_AFTER_NETWORK_ERROR),
                };
                if let Some(wait) = retry_after
                    && let Ok(mut failed) = FAILED_ICON_URLS.lock()
                {
                    failed.insert(clean_url.clone(), std::time::Instant::now() + wait);
                }
                if let Ok(mut set) = IN_FLIGHT_ICON_URLS.lock() {
                    set.remove(clean_url.as_str());
                }
            });
        }
    }
    None
}

#[cfg(test)]
#[path = "project_icon_tests.rs"]
mod project_icon_tests;

fn resolve_explicit_repo_icon(
    spec: &ImportedRepoIcon,
    repo_path: &Path,
    cache_dir: Option<&Path>,
) -> Option<crate::ui::icons::ProjectIcon> {
    match krill_proto::project_icon::resolve_explicit_icon_source(
        &spec.kind,
        &spec.value,
        repo_path,
        cache_dir,
    )? {
        krill_proto::project_icon::ResolvedIconSource::Lucide(name) => {
            Some(crate::ui::icons::ProjectIcon::Lucide(name))
        }
        krill_proto::project_icon::ResolvedIconSource::Emoji(emoji) => {
            Some(crate::ui::icons::ProjectIcon::Emoji(emoji))
        }
        krill_proto::project_icon::ResolvedIconSource::LocalFile(path) => {
            Some(crate::ui::icons::ProjectIcon::Image(path))
        }
        krill_proto::project_icon::ResolvedIconSource::RemoteUrl(url) => {
            resolve_or_fetch_remote_icon(&url, cache_dir?)
        }
    }
}

// 이전 Orca 이관은 자동 GitHub 아바타의 source를 보존하지 않았다. 이 URL 형태는
// 서비스 아이콘이 없을 때만 쓰는 폴백으로 취급한다.
fn is_imported_github_avatar(spec: &ImportedRepoIcon) -> bool {
    krill_proto::project_icon::is_imported_github_avatar(&spec.kind, &spec.value)
}

/// 지정 아이콘을 우선하되, 이관된 GitHub 아바타보다 서비스 파비콘을 우선한다.
#[must_use]
pub fn resolve_project_icon(
    repo_path: &Path,
    is_git: bool,
    cache_dir: Option<&Path>,
    explicit: Option<&ImportedRepoIcon>,
) -> Option<crate::ui::icons::ProjectIcon> {
    if let Some(spec) = explicit
        && !is_imported_github_avatar(spec)
        && let Some(resolved) = resolve_explicit_repo_icon(spec, repo_path, cache_dir)
    {
        return Some(resolved);
    }
    match probe_project_icon_source(repo_path, is_git) {
        CachedIconOutcome::LocalFile(path) => Some(crate::ui::icons::ProjectIcon::Image(path)),
        CachedIconOutcome::RemoteUrl(url) => resolve_or_fetch_remote_icon(&url, cache_dir?),
        CachedIconOutcome::None => {
            explicit.and_then(|spec| resolve_explicit_repo_icon(spec, repo_path, cache_dir))
        }
    }
}

#[derive(Clone)]
struct ImportedVisualEntry {
    display_name: Option<String>,
    badge_color: Option<String>,
    repo_icon: Option<ImportedRepoIcon>,
    is_git: bool,
}

fn default_icon_cache_dir() -> Option<PathBuf> {
    #[cfg(not(test))]
    {
        krill_proto::daemon::state_dir().map(|d| d.join(REPO_ICON_DIR))
    }
    #[cfg(test)]
    {
        None
    }
}

/// 사이드바에 표시할 프로젝트별(`repo_paths` + `folder_paths`) 표시 이름·배지 색·아이콘 맵을 계산한다.
#[cfg(test)]
pub(super) fn resolve_project_visuals(
    state_dir: Option<&Path>,
    repo_paths: &[PathBuf],
    folder_paths: &[PathBuf],
) -> BTreeMap<PathBuf, ProjectVisualMeta> {
    let file = state_dir.and_then(load_imported_projects_cached);
    resolve_project_visuals_from(state_dir, file.as_deref(), repo_paths, folder_paths)
}

pub(super) fn resolve_project_visuals_from(
    state_dir: Option<&Path>,
    file: Option<&ImportedProjectsFile>,
    repo_paths: &[PathBuf],
    folder_paths: &[PathBuf],
) -> BTreeMap<PathBuf, ProjectVisualMeta> {
    let cache_dir = state_dir
        .map(|d| d.join(REPO_ICON_DIR))
        .or_else(default_icon_cache_dir);
    let mut imported_map: BTreeMap<PathBuf, ImportedVisualEntry> = BTreeMap::new();
    let mut imported_by_key: BTreeMap<String, ImportedVisualEntry> = BTreeMap::new();
    if let Some(file) = file {
        for proj in &file.projects {
            if proj.archived || proj.path.trim().is_empty() {
                continue;
            }
            let norm = normalize_imported_path(Path::new(proj.path.trim()));
            let key =
                main_worktree(&norm).map_or_else(|| norm.clone(), |m| normalize_imported_path(&m));
            let display_name = Some(proj.display_name.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let badge_color = proj
                .badge_color
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let is_git = proj.kind.as_deref() != Some("folder");
            let entry = ImportedVisualEntry {
                display_name,
                badge_color,
                repo_icon: proj.repo_icon.clone(),
                is_git,
            };
            let proj_key = super::basename(&key).to_lowercase();
            if !proj_key.is_empty() {
                imported_by_key
                    .entry(proj_key)
                    .or_insert_with(|| entry.clone());
            }
            if norm != key {
                imported_map.insert(norm, entry.clone());
            }
            imported_map.insert(key, entry);
        }
    }

    let mut out = BTreeMap::new();
    for (path, default_is_git) in repo_paths
        .iter()
        .map(|p| (p, true))
        .chain(folder_paths.iter().map(|p| (p, false)))
    {
        let norm_path = normalize_imported_path(path);
        let proj_key = super::basename(path).to_lowercase();
        let imported = imported_map
            .get(path)
            .or_else(|| imported_map.get(&norm_path))
            .or_else(|| {
                (!proj_key.is_empty())
                    .then(|| imported_by_key.get(&proj_key))
                    .flatten()
            });
        let display_name = imported.and_then(|e| e.display_name.clone());
        let badge_color = imported.and_then(|e| e.badge_color.clone());
        let explicit_icon = imported.and_then(|e| e.repo_icon.as_ref());
        let is_git = imported.map_or(default_is_git, |e| e.is_git) || path.join(".git").exists();
        let icon = resolve_project_icon(path, is_git, cache_dir.as_deref(), explicit_icon);
        if display_name.is_some() || badge_color.is_some() || icon.is_some() {
            out.insert(
                path.clone(),
                ProjectVisualMeta {
                    display_name,
                    badge_color,
                    icon,
                },
            );
        }
    }
    for (path, entry) in &imported_map {
        if out.contains_key(path) {
            continue;
        }
        let icon = resolve_project_icon(
            path,
            entry.is_git,
            cache_dir.as_deref(),
            entry.repo_icon.as_ref(),
        );
        if entry.display_name.is_some() || entry.badge_color.is_some() || icon.is_some() {
            out.insert(
                path.clone(),
                ProjectVisualMeta {
                    display_name: entry.display_name.clone(),
                    badge_color: entry.badge_color.clone(),
                    icon,
                },
            );
        }
    }
    out
}

fn cache_remote_repo_icon_file(
    repo: &Path,
    remote_file: &Path,
    bytes: &[u8],
    cache_dir: &Path,
) -> Option<PathBuf> {
    if !has_valid_icon_bytes(bytes) || bytes.len() > MAX_ICON_IMAGE_BYTES {
        return None;
    }
    let ext = if is_valid_svg_bytes(bytes) {
        "svg"
    } else {
        remote_file
            .extension()
            .and_then(|e| e.to_str())
            .and_then(|e| {
                REPO_ICON_RASTER_EXTS
                    .iter()
                    .copied()
                    .find(|cand| *cand != "svg" && e.eq_ignore_ascii_case(cand))
            })
            .unwrap_or("png")
    };
    let hash_input = format!(
        "{}::{}",
        repo.to_string_lossy(),
        remote_file.to_string_lossy()
    );
    let target = cache_dir.join(format!(
        "remote-{}.{ext}",
        short_sha256_hex(hash_input.as_bytes())
    ));
    write_cached_icon_bytes(&target, bytes).ok()?;
    Some(target)
}

fn fetch_remote_icon_sync(url: &str, cache_dir: &Path) -> Option<crate::ui::icons::ProjectIcon> {
    let clean_url = crate::terminal::path_link::sanitize_http_url(url)?;
    let target = cached_icon_path_for_url(cache_dir, &clean_url);
    if has_valid_icon_magic(&target) {
        return Some(crate::ui::icons::ProjectIcon::Image(target));
    }
    #[cfg(not(test))]
    if !krill_log::is_test_process() && std::env::var_os("KRILL_TEST_OFFLINE").is_none() {
        let recently_failed = FAILED_ICON_URLS.lock().is_ok_and(|mut failed| {
            let now = std::time::Instant::now();
            failed.retain(|_, retry_at| *retry_at > now);
            failed.contains_key(&clean_url)
        });
        if !recently_failed {
            match fetch_remote_icon_bytes(&clean_url) {
                Ok(bytes) => {
                    if write_cached_icon_bytes(&target, &bytes).is_ok() {
                        return Some(crate::ui::icons::ProjectIcon::Image(target));
                    }
                    if let Ok(mut failed) = FAILED_ICON_URLS.lock() {
                        failed.insert(
                            clean_url,
                            std::time::Instant::now() + ICON_RETRY_AFTER_INVALID_IMAGE,
                        );
                    }
                }
                Err(_) => {
                    if let Ok(mut failed) = FAILED_ICON_URLS.lock() {
                        failed.insert(
                            clean_url,
                            std::time::Instant::now() + ICON_RETRY_AFTER_NETWORK_ERROR,
                        );
                    }
                }
            }
        }
    }
    None
}

fn remote_icon_href_candidates(rel_source: &str, raw_href: &str) -> Vec<String> {
    let Some(href) = raw_href
        .trim()
        .split('#')
        .next()
        .and_then(|s| s.split('?').next())
        .map(str::trim)
    else {
        return Vec::new();
    };
    if href.is_empty()
        || href.starts_with("http://")
        || href.starts_with("https://")
        || href.starts_with("data:")
        || href.starts_with("//")
        || href.contains("..")
    {
        return Vec::new();
    }
    let ext_ok = Path::new(href)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| {
            REPO_ICON_RASTER_EXTS
                .iter()
                .any(|ext| e.eq_ignore_ascii_case(ext))
        });
    if !ext_ok {
        return Vec::new();
    }
    let parent_prefix = Path::new(rel_source)
        .parent()
        .and_then(|p| p.to_str())
        .filter(|s| !s.is_empty());
    let mut out = Vec::new();
    let mut push_unique = |cand: String| {
        if !cand.is_empty() && !out.contains(&cand) {
            out.push(cand);
        }
    };
    if let Some(stripped) = href.strip_prefix('/') {
        if let Some(prefix) = parent_prefix {
            push_unique(format!("{prefix}/public/{stripped}"));
            push_unique(format!("{prefix}/{stripped}"));
        }
        push_unique(format!("public/{stripped}"));
        push_unique(stripped.to_owned());
    } else {
        if let Some(prefix) = parent_prefix {
            push_unique(format!("{prefix}/{href}"));
            push_unique(format!("{prefix}/public/{href}"));
        }
        push_unique(format!("public/{href}"));
        push_unique(href.to_owned());
    }
    out
}

/// 원격 저장소 하나에 대해 로컬 탐지(`probe_project_icon_source`)와 같은 우선순위
/// (파비콘·로고 파일 → HTML `<link rel="icon">` → `package.json`/`Cargo.toml` homepage → GitHub 아바타)로
/// 아이콘을 조회해 로컬 캐시 아이콘으로 돌려준다.
pub(super) fn probe_single_remote_repo_icon<S>(
    repo: &Path,
    cache_dir: &Path,
    state: &mut S,
    mut probe_paths: impl FnMut(&mut S, &Path, &[String]) -> Option<Vec<Option<PathBuf>>>,
    mut read_file: impl FnMut(&mut S, &Path, usize) -> Option<Vec<u8>>,
) -> Option<crate::ui::icons::ProjectIcon> {
    let max_source_bytes = usize::try_from(MAX_ICON_SOURCE_BYTES).unwrap_or(usize::MAX);
    let mut stem_candidates =
        Vec::with_capacity(REPO_ICON_FILE_STEMS.len() * REPO_ICON_RASTER_EXTS.len());
    for stem in REPO_ICON_FILE_STEMS {
        for ext in REPO_ICON_RASTER_EXTS {
            stem_candidates.push(format!("{stem}.{ext}"));
        }
    }
    for chunk in stem_candidates.chunks(krill_proto::remote_fs::MAX_PROBE_PATHS) {
        let probed = probe_paths(state, repo, chunk)?;
        for found in probed.into_iter().flatten() {
            if let Some(bytes) = read_file(state, &found, MAX_ICON_IMAGE_BYTES)
                && let Some(target) = cache_remote_repo_icon_file(repo, &found, &bytes, cache_dir)
            {
                return Some(crate::ui::icons::ProjectIcon::Image(target));
            }
        }
    }

    let mut meta_candidates: Vec<String> = REPO_ICON_SOURCE_FILES
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    meta_candidates.push("package.json".to_owned());
    meta_candidates.push("Cargo.toml".to_owned());
    meta_candidates.push(".git/config".to_owned());
    let meta_probed = probe_paths(state, repo, &meta_candidates)?;

    for (idx, rel_source) in REPO_ICON_SOURCE_FILES.iter().enumerate() {
        let Some(Some(source_path)) = meta_probed.get(idx) else {
            continue;
        };
        let Some(bytes) = read_file(state, source_path, max_source_bytes) else {
            continue;
        };
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };
        let mut href_cands = Vec::new();
        for href in extract_icon_link_hrefs(text) {
            for cand in remote_icon_href_candidates(rel_source, &href) {
                if !href_cands.contains(&cand)
                    && href_cands.len() < krill_proto::remote_fs::MAX_PROBE_PATHS
                {
                    href_cands.push(cand);
                }
            }
        }
        if href_cands.is_empty() {
            continue;
        }
        if let Some(probed_hrefs) = probe_paths(state, repo, &href_cands) {
            for found in probed_hrefs.into_iter().flatten() {
                if let Some(icon_bytes) = read_file(state, &found, MAX_ICON_IMAGE_BYTES)
                    && let Some(target) =
                        cache_remote_repo_icon_file(repo, &found, &icon_bytes, cache_dir)
                {
                    return Some(crate::ui::icons::ProjectIcon::Image(target));
                }
            }
        }
    }

    let pkg_idx = REPO_ICON_SOURCE_FILES.len();
    if let Some(Some(pkg_path)) = meta_probed.get(pkg_idx)
        && let Some(bytes) = read_file(state, pkg_path, max_source_bytes)
        && let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes)
        && let Some(homepage) = val.get("homepage").and_then(serde_json::Value::as_str)
        && let Some(url) = favicon_url_from_website(homepage)
        && let Some(icon) = fetch_remote_icon_sync(&url, cache_dir)
    {
        return Some(icon);
    }

    if let Some(Some(cargo_path)) = meta_probed.get(pkg_idx + 1)
        && let Some(bytes) = read_file(state, cargo_path, max_source_bytes)
        && let Ok(text) = std::str::from_utf8(&bytes)
        && let Ok(manifest) = toml::from_str::<toml::Value>(text)
    {
        let homepage = manifest
            .get("package")
            .and_then(|p| p.get("homepage"))
            .and_then(toml::Value::as_str)
            .or_else(|| {
                manifest
                    .get("workspace")?
                    .get("package")?
                    .get("homepage")?
                    .as_str()
            });
        if let Some(raw_url) = homepage
            && let Some(url) = favicon_url_from_website(raw_url)
            && let Some(icon) = fetch_remote_icon_sync(&url, cache_dir)
        {
            return Some(icon);
        }
    }

    if let Some(Some(git_cfg_path)) = meta_probed.get(pkg_idx + 2)
        && let Some(bytes) = read_file(state, git_cfg_path, max_source_bytes)
        && let Ok(text) = std::str::from_utf8(&bytes)
    {
        let (origin, upstream) = parse_git_config_remotes(text);
        for remote_url in [upstream.as_deref(), origin.as_deref()]
            .into_iter()
            .flatten()
        {
            if let Some(slug) = github_avatar_slug(remote_url) {
                let avatar_url = format!("https://github.com/{slug}.png?size=64");
                if let Some(icon) = fetch_remote_icon_sync(&avatar_url, cache_dir) {
                    return Some(icon);
                }
            }
        }
    }

    None
}

/// 원격 호스트의 저장소 목록에 대해 파비콘·로고 파일을 최우선으로 조회하고, 없을 때만
/// `package.json`/`Cargo.toml` homepage 파비콘 → `.git/config` GitHub 소유자 아바타 순으로 폴백한다.
pub(super) fn probe_remote_project_visuals(
    target: &crate::hosts::HostTarget,
    state_dir: Option<&Path>,
    repos: &[PathBuf],
) -> BTreeMap<PathBuf, ProjectVisualMeta> {
    #[cfg(test)]
    {
        let _ = (target, state_dir, repos);
        BTreeMap::new()
    }
    #[cfg(not(test))]
    {
        use krill_proto::control::{
            CaptureFormat, Create, FEAT_CLI, FEAT_CONTROL, FEAT_REMOTE_FS, Program, Reply, Request,
        };
        use krill_proto::ipc::{self, ClientRole};
        use krill_proto::os::ffi::{OsStrExt as _, OsStringExt as _};
        use krill_proto::remote_fs::{RemoteFsReply, RemoteFsRequest};
        use krill_proto::screen::Msg as _;
        use std::ffi::OsString;
        use std::io::Write as _;
        use std::time::Duration;

        if repos.is_empty() {
            return BTreeMap::new();
        }
        let Some(cache_dir) = state_dir
            .map(|d| d.join(REPO_ICON_DIR))
            .or_else(default_icon_cache_dir)
        else {
            return BTreeMap::new();
        };
        let hello = krill_proto::daemon::client_hello(ClientRole::App, "krill-app-remote-icons");
        let Ok(conn) = target.connect(&hello) else {
            return BTreeMap::new();
        };
        let features = conn.negotiated.features;
        let mut stream = conn.stream;
        stream.set_read_timeout(Some(Duration::from_secs(4))).ok();
        stream.set_write_timeout(Some(Duration::from_secs(4))).ok();

        if features & (FEAT_CONTROL | FEAT_REMOTE_FS) == (FEAT_CONTROL | FEAT_REMOTE_FS) {
            let mut out = BTreeMap::new();
            for repo in repos.iter().take(64) {
                let icon = probe_single_remote_repo_icon(
                    repo,
                    &cache_dir,
                    &mut stream,
                    |sock, cwd, candidates| {
                        let req = Request::RemoteFs(RemoteFsRequest::ProbePaths {
                            cwd: Some(cwd.as_os_str().as_bytes().to_vec()),
                            paths: candidates.iter().map(|c| c.as_bytes().to_vec()).collect(),
                        });
                        sock.write_all(&req.encode().ok()?).ok()?;
                        let (kind, body) = ipc::read_frame(sock).ok()??;
                        match Reply::decode(kind, &body).ok()? {
                            Reply::RemoteFs(RemoteFsReply::ProbedPaths(list)) => Some(
                                list.into_iter()
                                    .map(|opt| opt.map(|b| PathBuf::from(OsString::from_vec(b))))
                                    .collect(),
                            ),
                            _ => None,
                        }
                    },
                    |sock, path, max_bytes| {
                        let req = Request::RemoteFs(RemoteFsRequest::ReadFile {
                            path: path.as_os_str().as_bytes().to_vec(),
                            offset: 0,
                            max_bytes: u32::try_from(max_bytes).unwrap_or(u32::MAX),
                        });
                        sock.write_all(&req.encode().ok()?).ok()?;
                        let (kind, body) = ipc::read_frame(sock).ok()??;
                        match Reply::decode(kind, &body).ok()? {
                            Reply::RemoteFs(RemoteFsReply::FileChunk(Ok(chunk))) => {
                                Some(chunk.bytes)
                            }
                            _ => None,
                        }
                    },
                );
                if let Some(icon) = icon {
                    out.insert(
                        repo.clone(),
                        ProjectVisualMeta {
                            display_name: None,
                            badge_color: None,
                            icon: Some(icon),
                        },
                    );
                }
            }
            return out;
        }

        let required = FEAT_CONTROL | FEAT_CLI;
        if features & required != required {
            return BTreeMap::new();
        }

        let script = b"for r in \"$@\"; do \
            u=$(git -C \"$r\" config --get remote.upstream.url 2>/dev/null || git -C \"$r\" config --get remote.origin.url 2>/dev/null); \
            if [ -n \"$u\" ]; then printf 'KRILL_RVIS|%s|%s|END\\n' \"$r\" \"$u\"; fi; \
          done; \
          printf 'KRILL_RVIS_DONE\\n'; \
          sleep 2"
            .to_vec();
        let mut args = vec![b"-c".to_vec(), script, b"sh".to_vec()];
        for repo in repos.iter().take(64) {
            args.push(repo.as_os_str().as_bytes().to_vec());
        }
        let create = Request::Create(Create {
            account: None,
            program: Program::Custom {
                program: b"/bin/sh".to_vec(),
                args,
            },
            cwd: b"/tmp".to_vec(),
            cols: 1024,
            rows: 100,
        });
        let Ok(encoded) = create.encode() else {
            return BTreeMap::new();
        };
        if stream.write_all(&encoded).is_err() {
            return BTreeMap::new();
        }
        let Ok(Some((kind, body))) = ipc::read_frame(&mut stream) else {
            return BTreeMap::new();
        };
        let Ok(Reply::Created { session, .. }) = Reply::decode(kind, &body) else {
            return BTreeMap::new();
        };

        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let mut captured_text = String::new();
        while std::time::Instant::now() < deadline {
            let cap_req = Request::Capture {
                session,
                format: CaptureFormat::Plain,
            };
            if stream
                .write_all(&cap_req.encode().unwrap_or_default())
                .is_err()
            {
                break;
            }
            let Ok(Some((k, b))) = ipc::read_frame(&mut stream) else {
                break;
            };
            match Reply::decode(k, &b) {
                Ok(Reply::Captured { bytes: cap, .. }) => {
                    let text = String::from_utf8_lossy(&cap).into_owned();
                    if text.contains("KRILL_RVIS_DONE") {
                        captured_text = text;
                        break;
                    }
                    captured_text = text;
                }
                Ok(Reply::Failed(_)) | Err(_) => break,
                Ok(_) => {}
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if let Ok(close_bytes) = (Request::Close { session }).encode()
            && stream.write_all(&close_bytes).is_ok()
        {
            ipc::read_frame(&mut stream).ok();
        }

        let mut out = BTreeMap::new();
        for line in captured_text.lines() {
            let trimmed = line.trim();
            let Some(rest) = trimmed.strip_prefix("KRILL_RVIS|") else {
                continue;
            };
            let Some(inner) = rest.strip_suffix("|END") else {
                continue;
            };
            let Some((repo_str, url_str)) = inner.split_once('|') else {
                continue;
            };
            let Some(owner) = github_avatar_slug(url_str.trim()) else {
                continue;
            };
            let avatar_url = format!("https://github.com/{owner}.png?size=64");
            if let Some(icon) = resolve_or_fetch_remote_icon(&avatar_url, &cache_dir) {
                out.insert(
                    PathBuf::from(repo_str),
                    ProjectVisualMeta {
                        display_name: None,
                        badge_color: None,
                        icon: Some(icon),
                    },
                );
            }
        }
        out
    }
}

/// 디렉터리 mtime별 발견 목록 캐시(스냅샷 폴링마다 디렉터리 IO를 반복하지 않기 위해).
type WorktreeDiscovery = (Option<SystemTime>, Vec<PathBuf>);
static WORKTREE_CACHE: LazyLock<Mutex<BTreeMap<PathBuf, WorktreeDiscovery>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

fn discover_claude_worktrees(repo: &Path) -> Vec<PathBuf> {
    let dir = repo.join(".claude/worktrees");
    let mtime = fs::metadata(&dir).ok().and_then(|m| m.modified().ok());
    if let Ok(cache) = WORKTREE_CACHE.lock()
        && let Some((cached_mtime, cached)) = cache.get(repo)
        && *cached_mtime == mtime
    {
        return cached.clone();
    }
    let mut discovered: Vec<PathBuf> = fs::read_dir(&dir).map_or(Vec::new(), |entries| {
        entries
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .take(MAX_CLAUDE_WORKTREES)
            .map(|e| {
                let p = e.path();
                krill_proto::os::canonicalize(&p).unwrap_or(p)
            })
            .collect()
    });
    discovered.sort();
    if let Ok(mut cache) = WORKTREE_CACHE.lock() {
        cache.insert(repo.to_path_buf(), (mtime, discovered.clone()));
    }
    discovered
}

/// 외부 에이전트 한 줄: 사이드바 표시 상태 + 프로세스 id(AS-08 계보 판정용).
/// pid가 없으면 `stop` 뒤 잔류형이라 계보를 확인할 수 없다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExternalHit {
    pub state: krill_proto::control::AgentState,
    pub pid: Option<u32>,
}

/// AS-07: Finder·Dock 실행(launchd 기본 PATH)에서도 외부 `claude`를 찾는다.
/// `KRILL_CLAUDE_BIN` 지정 > 사용자 PATH(`krill_proto::agent::which`) > 설치 위치
/// (`~/.local/bin` 실측, Homebrew) 순이다. 없으면 `"claude"`를 그대로 돌려줘
/// 기존처럼 조용히 fail-open한다.
pub fn resolve_claude_bin(explicit: Option<&str>, path_env: &OsStr, home: &Path) -> PathBuf {
    if let Some(bin) = explicit.filter(|s| !s.is_empty()) {
        return PathBuf::from(bin);
    }
    if let Some(found) = krill_proto::agent::which("claude", path_env) {
        return found;
    }
    for dir in [
        home.join(".local/bin"),
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ] {
        let candidate = dir.join("claude");
        if is_executable(&candidate) {
            return candidate;
        }
    }
    PathBuf::from("claude")
}

fn is_executable(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|m| m.is_file() && crate::platform::has_exec_bits(&m))
}

/// `ps -eo pid,ppid` 출력 파서(pid → ppid). 헤더·깨진 행은 건너뛴다.
pub fn parse_ps_parents(text: &str) -> BTreeMap<u32, u32> {
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let pid: u32 = parts.next()?.parse().ok()?;
            let ppid: u32 = parts.next()?.parse().ok()?;
            (pid != 0).then_some((pid, ppid))
        })
        .collect()
}

/// 현재 프로세스 표(pid → ppid). 실패하면 `None`(호출자는 기존 cwd 동작으로 fail-open).
type ParentMapCache = (Option<BTreeMap<u32, u32>>, Option<std::time::Instant>);

pub fn parent_map() -> Option<BTreeMap<u32, u32>> {
    static CACHE: LazyLock<Mutex<ParentMapCache>> = LazyLock::new(|| Mutex::new((None, None)));
    const TTL: std::time::Duration = std::time::Duration::from_secs(2);
    if let Ok(cache) = CACHE.lock()
        && let (Some(map), Some(at)) = (&cache.0, &cache.1)
        && at.elapsed() < TTL
    {
        return Some(map.clone());
    }
    let out = crate::platform::background_command("ps")
        .args(["-eo", "pid,ppid"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let map = std::str::from_utf8(&out.stdout).ok().map(parse_ps_parents);
    if let Ok(mut cache) = CACHE.lock()
        && let Some(ref m) = map
    {
        cache.0 = Some(m.clone());
        cache.1 = Some(std::time::Instant::now());
    }
    map
}

/// AS-08: 외부 에이전트 pid가 세션 루트 pid 자신이거나 후손이면 참.
/// 외부에서(다른 터미널·웹) 띄운 에이전트를 cwd만 같다고 무관한 셸에 덮어씌우지 않는다.
/// pid가 없으면(잔류형) 계보를 확인할 수 없어 참으로 둔다(기존 cwd 동작).
/// 프로세스 표가 없으면(`ps` 실패) 조용히 fail-open한다.
pub fn linked_to_session(
    ext_pid: Option<u32>,
    session_pid: u32,
    parents: Option<&BTreeMap<u32, u32>>,
) -> bool {
    let Some(pid) = ext_pid else {
        return true;
    };
    if pid == session_pid {
        return true;
    }
    let Some(parents) = parents else {
        return true;
    };
    let mut current = pid;
    for _ in 0..64 {
        let Some(&parent) = parents.get(&current) else {
            return false;
        };
        if parent == session_pid {
            return true;
        }
        if parent == current || parent == 0 {
            return false;
        }
        current = parent;
    }
    false
}

/// 스크린 리더용 워크트리 행 레이블을 조합한다.
pub fn worktree_a11y_label(title: &str, name: &str, comment: Option<&str>) -> String {
    match comment {
        Some(c) => format!("{title} {name}, {c}"),
        None => format!("{title} {name}"),
    }
}

/// 워크트리 행의 코멘트 배지 요소를 만든다(UI-2 사이드바 재설계 대비 단일 호출 지점).
pub fn render_comment(comment: Option<&str>, color: Hsla) -> Option<Div> {
    comment.map(|c| {
        div()
            .w_full()
            .min_w_0()
            .truncate()
            .text_size(crate::ui::TEXT_XS)
            .text_color(color)
            .child(c.to_owned())
    })
}

/// `.claude/worktrees 숨김 (N)` 접기/펼치기 카드 행을 렌더링한다.
pub fn render_hidden_row(
    base: Stateful<Div>,
    repo: &Path,
    count: usize,
    expanded: bool,
    cx: &mut Context<Sidebar>,
) -> Stateful<Div> {
    use gpui_component::{Icon, IconName, Sizable as _};
    let p = crate::ui::palette(cx);
    let repo = repo.to_path_buf();
    let a11y_label = format!(
        "{} ({count})",
        crate::i18n::catalog::general::HIDDEN_WORKTREES.get()
    );
    let display_text =
        match (expanded, count) {
            (true, 1) => crate::i18n::catalog::sidebar::SHOWING_DISCOVERED_ONE
                .get()
                .to_owned(),
            (true, _) => crate::i18n::catalog::sidebar::SHOWING_DISCOVERED
                .format(&[("n", &count.to_string())]),
            (false, 1) => crate::i18n::catalog::sidebar::HIDING_DISCOVERED_ONE
                .get()
                .to_owned(),
            (false, _) => crate::i18n::catalog::sidebar::HIDING_DISCOVERED
                .format(&[("n", &count.to_string())]),
        };
    base.aria_label(a11y_label)
        .aria_expanded(expanded)
        .h(px(26.))
        .px_2p5()
        .mx_1p5()
        .cursor_pointer()
        .rounded(crate::ui::RADIUS_SM)
        .flex()
        .items_center()
        .gap_1p5()
        .text_size(crate::ui::TEXT_XS)
        .text_color(p.muted_foreground.opacity(0.75))
        .hover(|d| {
            d.bg(p.sidebar_accent.opacity(0.35))
                .text_color(p.sidebar_foreground)
        })
        .child(
            Icon::new(if expanded {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            })
            .with_size(crate::ui::ICON_XS)
            .text_color(p.muted_foreground.opacity(0.65)),
        )
        .child(div().flex_1().min_w_0().truncate().child(display_text))
        .on_click(cx.listener(move |s, _, _, cx| s.toggle_external(&repo, cx)))
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use krill_proto::orchestration::{OrchestrationStore, WorktreeStore};

    /// AS-07: Finder·Dock 실행처럼 PATH에 `~/.local/bin`이 없어도 외부 `claude`를 찾는다.
    #[test]
    fn resolve_claude_bin_prefers_override_then_path_then_known_spots() {
        use std::os::unix::fs::PermissionsExt as _;
        let home = std::env::temp_dir().join(format!("mk-claude-bin-{}", std::process::id()));
        std::fs::remove_dir_all(&home).ok();
        let local_bin = home.join(".local/bin");
        std::fs::create_dir_all(&local_bin).unwrap();
        let local_claude = local_bin.join("claude");
        std::fs::write(&local_claude, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&local_claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        let empty_path = std::ffi::OsStr::new("/nonexistent");

        // 명시 지정이 최우선.
        assert_eq!(
            resolve_claude_bin(Some("/custom/claude"), empty_path, &home),
            PathBuf::from("/custom/claude")
        );
        // PATH에 없어도 `~/.local/bin`을 찾는다(launchd 기본 PATH 대응).
        assert_eq!(resolve_claude_bin(None, empty_path, &home), local_claude);
        // PATH에 있으면 그걸 쓴다.
        let path_with = std::env::join_paths([local_bin.as_os_str(), empty_path]).unwrap();
        assert_eq!(
            resolve_claude_bin(None, &path_with, Path::new("/nonexistent-home")),
            local_claude
        );
        // 아무 데도 없으면 기존처럼 `"claude"`로 조용히 fail-open.
        assert_eq!(
            resolve_claude_bin(None, empty_path, Path::new("/nonexistent-home")),
            PathBuf::from("claude")
        );
        std::fs::remove_dir_all(&home).ok();
    }

    /// AS-08: pid 계보 판정. 외부에서 띄운 에이전트는 무관한 세션에 묶지 않는다.
    #[test]
    fn linked_to_session_checks_process_kinship() {
        let parents: BTreeMap<u32, u32> = BTreeMap::from([(10, 5), (5, 1), (20, 1), (1, 0)]);
        // pid가 없으면(잔류형) 기존 cwd 동작 유지.
        assert!(linked_to_session(None, 999, Some(&parents)));
        // 세션 루트 자신이거나 후손이면 연결.
        assert!(linked_to_session(Some(5), 5, Some(&parents)));
        assert!(linked_to_session(Some(10), 5, Some(&parents)));
        // 같은 조상(1)을 공유해도 세션(5)의 자손이 아니면 끊는다.
        assert!(!linked_to_session(Some(20), 5, Some(&parents)));
        assert!(!linked_to_session(Some(999), 5, Some(&parents)));
        // 프로세스 표가 없으면 조용히 fail-open.
        assert!(linked_to_session(Some(20), 5, None));
    }

    /// AS-08: `ps` 출력 파서(헤더·깨진 행 무시).
    #[test]
    fn parse_ps_parents_skips_header_and_broken_rows() {
        let parsed = parse_ps_parents("  PID  PPID\n    1     0\n  424     1\nbroken\n  777\n");
        assert_eq!(parsed, BTreeMap::from([(1, 0), (424, 1)]));
    }

    /// AS-09: mtime이 그대로면 재스캔하지 않고, 새 디렉터리는 mtime이 바뀌어 발견된다.
    #[test]
    fn claude_worktrees_cached_by_mtime() -> io::Result<()> {
        let repo = std::env::temp_dir().join(format!("mk-claude-wt-{}", std::process::id()));
        std::fs::remove_dir_all(&repo).ok();
        let dir = repo.join(".claude/worktrees");
        std::fs::create_dir_all(&dir)?;
        let mut trees: BTreeMap<PathBuf, Vec<PathBuf>> =
            BTreeMap::from([(repo.clone(), Vec::new())]);
        include_claude_worktrees(&mut trees);
        assert!(trees[&repo].is_empty());
        // 새 워크트리를 만들면 다음 폴링에 보인다.
        std::fs::create_dir_all(dir.join("wt-1"))?;
        include_claude_worktrees(&mut trees);
        assert_eq!(trees[&repo].len(), 1, "{trees:?}");
        // mtime이 그대로면 캐시로 같은 결과가 나온다.
        include_claude_worktrees(&mut trees);
        assert_eq!(trees[&repo].len(), 1, "{trees:?}");
        std::fs::remove_dir_all(&repo).ok();
        Ok(())
    }

    #[test]
    fn checkpoint_badge_reads_persisted_fields_and_private_path_aliases() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "mk-sidebar-checkpoint-badge-{}",
            std::process::id()
        ));
        let sidebar = dir.join("sidebar.bin");
        let full = "/tmp/krill-review";
        let store = WorktreeStore {
            comments: BTreeMap::from([("/repo/comment-only".to_owned(), "Review me".to_owned())]),
            statuses: BTreeMap::from([
                (full.to_owned(), "in-review".to_owned()),
                ("/repo/todo".to_owned(), "todo".to_owned()),
                ("/repo/wip".to_owned(), "in-progress".to_owned()),
                ("/repo/done".to_owned(), "completed".to_owned()),
                ("/repo/invalid".to_owned(), "unknown".to_owned()),
                ("/repo/linked".to_owned(), "unknown".to_owned()),
            ]),
            unread: BTreeMap::from([
                (full.to_owned(), true),
                ("/repo/unread".to_owned(), true),
                ("/repo/read".to_owned(), false),
            ]),
            prs: BTreeMap::from([(full.to_owned(), 128)]),
            issues: BTreeMap::from([
                (full.to_owned(), "OWE-626".to_owned()),
                ("/repo/linked".to_owned(), "OWE-627".to_owned()),
            ]),
            references: BTreeMap::from([(
                full.to_owned(),
                vec![
                    "https://example.com/design".to_owned(),
                    "https://example.com/review".to_owned(),
                ],
            )]),
            ..WorktreeStore::default()
        };
        store.save(&dir)?;
        assert!(dir.join(COMMENTS_FILE).is_file());

        assert_eq!(
            checkpoint_badge_for(Some(&sidebar), Path::new(full)).as_deref(),
            Some("REVIEW #128 OWE-626 links 2")
        );
        assert_eq!(
            checkpoint_badge_for(Some(&sidebar), Path::new("/private/tmp/krill-review")).as_deref(),
            Some("REVIEW #128 OWE-626 links 2")
        );
        for (path, badge) in [
            ("/repo/todo", "TODO"),
            ("/repo/done", "DONE"),
            ("/repo/linked", "OWE-627"),
        ] {
            assert_eq!(
                checkpoint_badge_for(Some(&sidebar), Path::new(path)).as_deref(),
                Some(badge)
            );
        }
        for path in [
            "/repo/missing",
            "/repo/read",
            "/repo/comment-only",
            "/repo/invalid",
            "/repo/unread",
            "/repo/wip",
            "/tmp/krill-review/child",
        ] {
            assert_eq!(checkpoint_badge_for(Some(&sidebar), Path::new(path)), None);
        }
        assert_eq!(checkpoint_badge_for(None, Path::new(full)), None);
        assert_eq!(
            WorktreeStore::load_cached(&dir).statuses.get("/repo/wip"),
            Some(&"in-progress".to_owned()),
            "hiding the WIP decoration must preserve the saved workspace status"
        );
        assert_eq!(
            checkpoint_badge_for(Some(Path::new("sidebar.bin")), Path::new(full)),
            None
        );
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn session_orch_badge_reads_latest_worker_and_coordinator_from_disk() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "mk-sidebar-orchestration-badge-{}",
            std::process::id()
        ));
        let sidebar = dir.join("sidebar.bin");
        let mut store = OrchestrationStore::default();
        let run = store.create_run("Badge run", Some(1))?;
        store.create_run("Coordinator only", Some(2))?;
        store.start_worker(
            &run.id,
            None,
            "older-worker",
            "claude",
            Some(10),
            "/tmp",
            "First dispatch",
        )?;
        store.start_worker(
            &run.id,
            None,
            "latest-worker",
            "codex",
            Some(10),
            "/tmp",
            "Latest dispatch",
        )?;
        store.start_worker(
            &run.id,
            None,
            "coordinator-worker",
            "claude",
            Some(1),
            "/tmp",
            "Worker badge takes precedence",
        )?;
        store.save(&dir)?;
        assert!(dir.join(krill_proto::orchestration::ORCH_FILE).is_file());

        assert_eq!(
            session_orch_badge(Some(&sidebar), 10).as_deref(),
            Some("latest-worker")
        );
        assert_eq!(
            session_orch_badge(Some(&sidebar), 1).as_deref(),
            Some("coordinator-worker")
        );
        assert_eq!(
            session_orch_badge(Some(&sidebar), 2).as_deref(),
            Some(crate::i18n::catalog::sidebar::COORD_BADGE.get()),
            "지휘자 배지도 카탈로그 키로 보인다(AS-26)"
        );
        assert_eq!(session_orch_badge(Some(&sidebar), 999), None);
        assert_eq!(session_orch_badge(None, 10), None);
        assert_eq!(session_orch_badge(Some(Path::new("sidebar.bin")), 10), None);
        assert_eq!(
            session_orch_badge(Some(&dir.join("missing/sidebar.bin")), 10),
            None
        );
        fs::remove_dir_all(dir)?;
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn as12_sidebar_comment_save_preserves_future_fields() {
    let dir = std::env::temp_dir().join(format!("as12-sidebar-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(COMMENTS_FILE);
    fs::write(
        &path,
        "# keep\nfuture = { mode = 'v2' }\n[comments]\n'/work' = 'old'\n",
    )
    .unwrap();
    save_comment(&dir, Path::new("/work"), "edited").unwrap();
    let body = fs::read_to_string(&path).unwrap();
    assert!(body.contains("# keep"));
    let value: toml::Value = toml::from_str(&body).unwrap();
    assert_eq!(value["future"]["mode"].as_str(), Some("v2"));
    assert_eq!(value["comments"]["/work"].as_str(), Some("edited"));
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(test)]
#[test]
fn owe767_imported_prefs_do_not_clobber_unpin_or_cleared_name() {
    let dir = std::env::temp_dir().join(format!("owe767-sidebar-prefs-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join(PROJECTS_FILE),
        r#"
[[projects]]
id = "repo-1"
path = "/Users/test/repo"
display_name = "Imported Repo"
kind = "git"
pinned = true

[worktrees."/Users/test/repo-wt-1"]
repo_id = "repo-1"
display_name = "Imported Worktree"
pinned = true

[lineage."/Users/test/repo-wt-1"]
repo_id = "repo-1"
worktree_path = "/Users/test/repo-wt-1"
branch = "feat/owe-767"
parent_worktree_path = "/Users/test/repo"
"#,
    )
    .unwrap();

    let repo = PathBuf::from("/Users/test/repo");
    let wt = PathBuf::from("/Users/test/repo-wt-1");
    let mut prefs = super::Preferences::default();
    let mut comments = BTreeMap::new();
    let mut issues = BTreeMap::new();
    let mut statuses = BTreeMap::new();

    // First sync seeds vacant prefs
    apply_imported_project_prefs(&dir, &mut prefs, &mut comments, &mut issues, &mut statuses);
    assert_eq!(
        prefs.get(&repo),
        Some(&super::Preference {
            pinned: true,
            name: "Imported Repo".to_owned(),
        })
    );
    assert_eq!(
        prefs.get(&wt),
        Some(&super::Preference {
            pinned: true,
            name: "Imported Worktree".to_owned(),
        })
    );

    // User unpins and clears custom names (as Sidebar::toggle_pin and Sidebar::finish_rename do),
    prefs.get_mut(&repo).unwrap().pinned = false;
    prefs.get_mut(&repo).unwrap().name.clear();
    prefs.get_mut(&wt).unwrap().pinned = false;
    prefs.get_mut(&wt).unwrap().name.clear();

    // Subsequent polling sync must NOT overwrite the occupied prefs
    apply_imported_project_prefs(&dir, &mut prefs, &mut comments, &mut issues, &mut statuses);
    assert_eq!(
        prefs.get(&repo),
        Some(&super::Preference {
            pinned: false,
            name: String::new(),
        })
    );
    assert_eq!(
        prefs.get(&wt),
        Some(&super::Preference {
            pinned: false,
            name: String::new(),
        })
    );

    fs::remove_dir_all(dir).unwrap();
}

#[cfg(test)]
#[test]
fn windows_imported_alias_does_not_revive_cleared_user_preferences() {
    let dir = std::env::temp_dir().join(format!("krill-imported-alias-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join(PROJECTS_FILE),
        r#"
[[projects]]
id = "repo"
path = '\\?\C:\Work'
display_name = "Imported Repo"
pinned = true

[worktrees.'\\?\C:\Work\간단작업']
repo_id = "repo"
display_name = "Imported Worktree"
pinned = true
comment = "Imported comment"
issue = "OLD-1"
workspace_status = "completed"
"#,
    )
    .unwrap();
    let repo = PathBuf::from("c:/work");
    let tree = PathBuf::from("c:/work/간단작업");
    // After reconciliation the user clears the imported name and pin. A later
    // disk refresh must recognize these occupied entries despite their spelling.
    let mut prefs = BTreeMap::from([
        (repo, super::Preference::default()),
        (tree.clone(), super::Preference::default()),
    ]);
    let mut comments = BTreeMap::from([(tree.clone(), "My comment".into())]);
    let mut issues = BTreeMap::from([(tree.clone(), "NEW-2".into())]);
    let mut statuses = BTreeMap::from([(
        tree,
        krill_proto::orchestration::WorkspaceStatus::InProgress,
    )]);
    for _ in 0..2 {
        apply_imported_project_prefs(&dir, &mut prefs, &mut comments, &mut issues, &mut statuses);
        assert_eq!(prefs.len(), 2);
        assert!(
            prefs
                .values()
                .all(|pref| !pref.pinned && pref.name.is_empty())
        );
        assert_eq!(
            comments.values().collect::<Vec<_>>(),
            [&"My comment".to_owned()]
        );
        assert_eq!(issues.values().collect::<Vec<_>>(), [&"NEW-2".to_owned()]);
        assert_eq!(
            statuses.values().copied().collect::<Vec<_>>(),
            [krill_proto::orchestration::WorkspaceStatus::InProgress]
        );
    }
    fs::remove_dir_all(dir).unwrap();
}

/// OWE-803: 과거 이관분(`[[projects]]` 원본 경로 vs `[worktrees]` 정규 경로)이 섞여도
/// 사이드바 트리는 하나의 저장소로 합쳐진다.
#[cfg(unix)]
#[test]
fn owe803_symlink_alias_imports_merge_into_single_repo() {
    let root = std::env::temp_dir().join(format!("owe803-sidebar-{}", std::process::id()));
    fs::remove_dir_all(&root).ok();
    let real = root.join("real");
    fs::create_dir_all(&real).unwrap();
    let link = root.join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let canon = fs::canonicalize(&real).unwrap();
    fs::write(
        root.join(PROJECTS_FILE),
        format!(
            "[[projects]]\nid = \"r1\"\npath = \"{}\"\ndisplay_name = \"Link Repo\"\nkind = \"git\"\n\n\
             [worktrees.\"{}\"]\nrepo_id = \"r1\"\ndisplay_name = \"Link Repo\"\n",
            link.display(),
            canon.display(),
        ),
    )
    .unwrap();

    let mut trees: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    let mut meta: super::Meta = BTreeMap::new();
    include_imported_projects(&root, &mut trees, &mut meta);
    assert_eq!(trees.len(), 1, "{trees:?}");
    assert_eq!(trees.keys().next(), Some(&canon));
    assert_eq!(trees.get(&canon), Some(&vec![canon.clone()]));

    let mut prefs = super::Preferences::default();
    let mut comments = BTreeMap::new();
    let mut issues = BTreeMap::new();
    let mut statuses = BTreeMap::new();
    apply_imported_project_prefs(&root, &mut prefs, &mut comments, &mut issues, &mut statuses);
    assert!(prefs.contains_key(&canon));

    fs::remove_dir_all(root).unwrap();
}

/// 설 실기(v0.1.8): ⌘N으로 만든 linked 워크트리가 독립 프로젝트로 등록돼 "저장소 wt1" 그룹이 하나 더 생겼다.
/// 등록은 주 워크트리로, 이미 잘못 등록된 항목은 주 저장소 그룹 안으로 들어가야 한다.
#[cfg(test)]
#[test]
fn linked_worktree_registers_and_groups_under_main_repo() {
    let base = std::env::temp_dir().join(format!("mk-linked-wt-{}", std::process::id()));
    fs::remove_dir_all(&base).ok();
    let (state, demo, wt) = (base.join("state"), base.join("demo"), base.join("wt1"));
    let gitdir = demo.join(".git/worktrees/wt1");
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(&gitdir).unwrap();
    fs::create_dir_all(&wt).unwrap();
    fs::write(gitdir.join("commondir"), "../..\n").unwrap();
    fs::write(wt.join(".git"), format!("gitdir: {}\n", gitdir.display())).unwrap();
    let canon = |p: &Path| krill_proto::os::canonicalize(p).unwrap();

    assert_eq!(main_worktree(&wt), Some(canon(&demo)));
    assert_eq!(main_worktree(&demo), None);
    assert!(register_project(&state, &wt).unwrap());
    assert!(
        !register_project(&state, &demo).unwrap(),
        "same repo as the worktree"
    );
    let body = fs::read_to_string(state.join(PROJECTS_FILE)).unwrap();
    let value: toml::Value = toml::from_str(&body).unwrap();
    let projects = value["projects"].as_array().unwrap();
    assert_eq!(projects.len(), 1);
    assert_eq!(
        projects[0]["path"].as_str().unwrap(),
        canon(&demo).to_string_lossy()
    );

    // v0.1.8이 남긴 잘못된 항목(linked 워크트리 경로)도 주 저장소 그룹으로 합친다.
    fs::write(
        state.join(PROJECTS_FILE),
        format!(
            "[[projects]]\npath = \"{}\"\n",
            canon(&wt).display().to_string().replace('\\', "\\\\")
        ),
    )
    .unwrap();
    let mut trees = BTreeMap::new();
    let mut meta = super::Meta::default();
    include_imported_projects(&state, &mut trees, &mut meta);
    assert_eq!(trees.keys().collect::<Vec<_>>(), vec![&canon(&demo)]);
    assert_eq!(trees[&canon(&demo)], vec![canon(&wt)]);
    fs::remove_dir_all(&base).ok();
}

#[cfg(test)]
#[test]
fn owe852_register_project_persists_and_dedupes() {
    let dir = std::env::temp_dir().join(format!("owe852-register-{}", std::process::id()));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    let repo = std::env::temp_dir().join(format!("owe852-repo-{}", std::process::id()));
    fs::remove_dir_all(&repo).ok();
    fs::create_dir_all(repo.join(".git")).unwrap();

    assert!(register_project(&dir, &repo).unwrap());
    assert!(
        !register_project(&dir, &repo).unwrap(),
        "duplicate registers nothing"
    );
    let body = fs::read_to_string(dir.join(PROJECTS_FILE)).unwrap();
    let value: toml::Value = toml::from_str(&body).unwrap();
    let projects = value["projects"].as_array().unwrap();
    assert_eq!(projects.len(), 1);
    let expected = krill_proto::os::canonicalize(&repo)
        .unwrap_or_else(|_| repo.clone())
        .to_string_lossy()
        .trim()
        .to_owned();
    assert_eq!(projects[0]["path"].as_str().unwrap(), expected);
    assert_eq!(projects[0]["kind"].as_str(), Some("git"));

    let other = repo.join("sibling");
    fs::create_dir_all(&other).unwrap();
    assert!(register_project(&dir, &other).unwrap());
    let body = fs::read_to_string(dir.join(PROJECTS_FILE)).unwrap();
    let value: toml::Value = toml::from_str(&body).unwrap();
    assert_eq!(value["projects"].as_array().unwrap().len(), 2);

    fs::remove_dir_all(&dir).ok();
    fs::remove_dir_all(&repo).ok();
}

#[cfg(test)]
#[test]
fn orca_project_icon_detection_and_visual_meta_resolution() {
    use crate::ui::icons::ProjectIcon;

    let base = std::env::temp_dir().join(format!("mk-proj-icons-{}", std::process::id()));
    fs::remove_dir_all(&base).ok();
    let state_dir = base.join("state");
    let repo_local_icon = base.join("aasoft-client");
    let repo_github = base.join("krill");
    let folder_drive = base.join("gdrive");
    fs::create_dir_all(&state_dir).unwrap();
    fs::create_dir_all(repo_local_icon.join("public")).unwrap();
    fs::create_dir_all(repo_github.join(".git")).unwrap();
    fs::create_dir_all(&folder_drive).unwrap();

    // 1. Local file icon (`public/logo.png` with valid PNG header)
    let png_bytes: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0, 0, 0, 0, 0,
    ];
    let logo_path = repo_local_icon.join("public/logo.png");
    fs::write(&logo_path, png_bytes).unwrap();
    assert_eq!(
        detect_local_file_icon(&repo_local_icon),
        Some(logo_path.clone())
    );

    // 2. GitHub avatar URL from `.git/config` (`upstream` preferred over `origin`)
    fs::write(
        repo_github.join(".git/config"),
        r#"[remote "origin"]
	url = git@github.com:craftowen/krill.git
"#,
    )
    .unwrap();
    let gh_url = detect_github_avatar_url(&repo_github).unwrap();
    assert_eq!(gh_url, "https://github.com/craftowen.png?size=64");

    // Pre-seed cached GitHub avatar on disk so `resolve_project_visuals` resolves immediately without network
    let cached_gh = cached_icon_path_for_url(&state_dir.join(REPO_ICON_DIR), &gh_url);
    fs::create_dir_all(cached_gh.parent().unwrap()).unwrap();
    fs::write(&cached_gh, png_bytes).unwrap();

    // 3. `package.json` homepage favicon URL (skips github.com, accepts custom domain)
    fs::write(
        repo_local_icon.join("package.json"),
        r#"{"homepage": "https://aasoft.kr/docs"}"#,
    )
    .unwrap();
    assert_eq!(
        detect_package_homepage_favicon_url(&repo_local_icon).as_deref(),
        Some("https://www.google.com/s2/favicons?domain=aasoft.kr&sz=64")
    );

    // 4. `projects.toml` with badge_color, display_name, and explicit repo_icon
    fs::write(
        state_dir.join(PROJECTS_FILE),
        format!(
            r##"[[projects]]
id = "p-local"
path = "{}"
display_name = "AAsoft Client"
badge_color = "#3b82f6"
kind = "git"

[[projects]]
id = "p-gh"
path = "{}"
display_name = "krill"
kind = "git"

[[projects]]
id = "p-folder"
path = "{}"
display_name = "구글드라이브"
badge_color = "#ef4444"
kind = "folder"
"##,
            repo_local_icon.display().to_string().replace('\\', "\\\\"),
            repo_github.display().to_string().replace('\\', "\\\\"),
            folder_drive.display().to_string().replace('\\', "\\\\"),
        ),
    )
    .unwrap();

    let visuals = resolve_project_visuals(
        Some(&state_dir),
        &[repo_local_icon.clone(), repo_github.clone()],
        std::slice::from_ref(&folder_drive),
    );

    let v_local = visuals.get(&repo_local_icon).unwrap();
    assert_eq!(v_local.display_name.as_deref(), Some("AAsoft Client"));
    assert_eq!(v_local.badge_color.as_deref(), Some("#3b82f6"));
    assert_eq!(v_local.icon, Some(ProjectIcon::Image(logo_path)));

    let v_gh = visuals.get(&repo_github).unwrap();
    assert_eq!(v_gh.display_name.as_deref(), Some("krill"));
    assert_eq!(v_gh.icon, Some(ProjectIcon::Image(cached_gh)));

    let v_folder = visuals.get(&folder_drive).unwrap();
    assert_eq!(v_folder.display_name.as_deref(), Some("구글드라이브"));
    assert_eq!(v_folder.badge_color.as_deref(), Some("#ef4444"));
    assert_eq!(v_folder.icon, None);

    fs::remove_dir_all(&base).ok();
}

#[cfg(test)]
#[test]
fn workspace_suffix_and_missing_worktrees_are_repaired_and_filtered() {
    let base = std::env::temp_dir().join(format!("mk-workspace-repair-{}", std::process::id()));
    fs::remove_dir_all(&base).ok();
    let state_dir = base.join("state");
    let drive = base.join("내 드라이브");
    fs::create_dir_all(&state_dir).unwrap();
    fs::create_dir_all(&drive).unwrap();
    let drive_canon = krill_proto::os::canonicalize(&drive).unwrap();
    let polluted = format!(
        "{}::workspace:2de7222e-4069-4b91-bb07-3e05a9808a9f",
        drive_canon.display()
    );
    let deleted_wt = drive_canon.join("deleted-wt");

    // 존재하지 않는 디렉터리는 projects.toml에 등록되지 않는다.
    assert!(!register_project(&state_dir, &deleted_wt).unwrap());

    fs::write(
        state_dir.join(PROJECTS_FILE),
        format!(
            r#"[[projects]]
id = "gdrive"
path = "{drive}"
display_name = "구글드라이브"
kind = "folder"

[[projects]]
id = "workspace-2de7222e-4069-4b91-bb07-3e05a9808a9f"
path = "{polluted}"
display_name = "내 드라이브::workspace:2de7222e-4069-4b91-bb07-3e05a9808a9f"
kind = "folder"

[worktrees."{drive}"]
repo_id = "gdrive"
display_name = "내 드라이브"

[worktrees."{polluted}"]
repo_id = "gdrive"
display_name = "가상 세션"

[worktrees."{deleted}"]
repo_id = "gdrive"
display_name = "지워진 워크트리"
"#,
            drive = drive_canon.display().to_string().replace('\\', "\\\\"),
            polluted = polluted.replace('\\', "\\\\"),
            deleted = deleted_wt.display().to_string().replace('\\', "\\\\"),
        ),
    )
    .unwrap();

    let mut trees = BTreeMap::new();
    let mut meta = super::Meta::default();
    include_imported_projects(&state_dir, &mut trees, &mut meta);

    assert_eq!(trees.len(), 1, "{trees:?}");
    assert_eq!(
        trees.get(&drive_canon),
        Some(&vec![drive_canon.clone()]),
        "오염된 ::workspace: 항목과 삭제된 하위 워크트리는 트리에 남지 않는다"
    );

    let repaired = fs::read_to_string(state_dir.join(PROJECTS_FILE)).unwrap();
    assert!(
        !repaired.contains("::workspace:"),
        "디스크의 projects.toml도 자동 치유되어야 한다: {repaired}"
    );

    fs::remove_dir_all(&base).ok();
}

#[test]
fn projects_repair_preserves_edits_newer_than_its_snapshot() {
    let dir = std::env::temp_dir().join(format!(
        "krill-projects-stale-repair-{}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(PROJECTS_FILE);
    let stale = "[[projects]]\nid = 'stale'\npath = '/missing::workspace:2de7222e-4069-4b91-bb07-3e05a9808a9f'\n";
    let newer = "[[projects]]\nid = 'new-project'\npath = '/new-project'\nfuture = 'keep'\n";
    fs::write(&path, newer).unwrap();
    repair_projects_file_on_disk(&dir, stale);
    assert_eq!(fs::read_to_string(&path).unwrap(), newer);
    fs::remove_dir_all(dir).unwrap();
}

/// Windows `fs::canonicalize`는 `\\?\C:\…`를 돌려준다. 그대로 저장하면 셸 cwd(`C:\…`)와 다른 프로젝트가 되어
/// 그 아래 세션이 사이드바·탭 이름에서 빠졌다. 새 등록은 접두 없이 쓰고, 예전 파일은 읽을 때 고친다.
#[cfg(test)]
#[cfg(windows)]
#[test]
fn windows_projects_are_stored_without_the_verbatim_prefix() {
    let state =
        std::env::temp_dir().join(format!("krill-verbatim-projects-{}", std::process::id()));
    let project = state.join("proj");
    fs::create_dir_all(&project).unwrap();
    let plain = krill_proto::os::canonicalize(&project)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(!plain.starts_with(r"\\?\"));

    assert!(register_project(&state, &project).unwrap());
    let stored = fs::read_to_string(state.join(PROJECTS_FILE)).unwrap();
    assert!(!stored.contains(r"\\?\"), "{stored}");

    let old = format!(
        "[[projects]]\nid = \"proj\"\ndisplay_name = \"proj\"\nkind = \"folder\"\npath = '\\\\?\\{plain}'\n"
    );
    fs::write(state.join(PROJECTS_FILE), &old).unwrap();
    let loaded = load_imported_projects(&state).unwrap();
    assert_eq!(loaded.projects[0].path, plain);
    assert!(
        !fs::read_to_string(state.join(PROJECTS_FILE))
            .unwrap()
            .contains(r"\\?\")
    );
    // 이미 정리된 경로로 다시 등록해도 중복이 생기지 않는다.
    assert!(!register_project(&state, &project).unwrap());
    fs::remove_dir_all(&state).ok();
}

#[cfg(test)]
#[test]
fn favicon_url_from_website_validates_strict_dns_hostname() {
    assert_eq!(
        favicon_url_from_website("https://aasoft.kr/docs").as_deref(),
        Some("https://www.google.com/s2/favicons?domain=aasoft.kr&sz=64")
    );
    assert_eq!(
        favicon_url_from_website("http://www.Sub-1.Example.co.uk:8443/app?a=1#h").as_deref(),
        Some("https://www.google.com/s2/favicons?domain=sub-1.example.co.uk&sz=64")
    );
    assert_eq!(
        favicon_url_from_website("example.org").as_deref(),
        Some("https://www.google.com/s2/favicons?domain=example.org&sz=64")
    );

    // Reject curl globbing, query/parameter injection, control/whitespace, non-ASCII, and invalid DNS labels.
    let long_label = format!("{}.example.com", "a".repeat(64));
    let too_long_host = format!(
        "{}.{}.{}.{}.com",
        "a".repeat(63),
        "b".repeat(63),
        "c".repeat(63),
        "d".repeat(63)
    );
    for bad in [
        "https://a.b[1-100000]",
        "https://a.b{x,y}",
        "https://a[0-9].example.com",
        "https://a.b&sz=999",
        "https://a.b=1",
        "https://a.b%26sz=999",
        "https://a.b\r\n",
        "https://a.b\r\nc",
        "https://a.b\x1bc",
        "https://a.b\0c",
        "https://a b.com",
        "https://한글.kr",
        "https://-bad.example.com",
        "https://bad-.example.com",
        "https://a..b.com",
        "https://.example.com",
        "https://example.com.",
        "https://www.",
        "https://localhost",
        "https://127.0.0.1",
        "https://0.0.0.0",
        "https://[::1]",
        "https://github.com/craftowen/krill",
        "https://gitlab.com/org/repo",
        "https://bitbucket.org/org/repo",
        long_label.as_str(),
        too_long_host.as_str(),
    ] {
        assert_eq!(
            favicon_url_from_website(bad),
            None,
            "hostname must be rejected: {bad:?}"
        );
    }
}

#[cfg(test)]
#[test]
fn remote_icon_fetch_uses_hardened_curl_args_and_bounds_output() {
    let url = "https://www.google.com/s2/favicons?domain=example.com&sz=64";
    assert_eq!(
        remote_icon_curl_args(url),
        [
            "-fsSL",
            "--globoff",
            "--proto",
            "=http,https",
            "--proto-redir",
            "=http,https",
            "--max-time",
            "5",
            "--max-filesize",
            "262144",
            "--",
            url,
        ]
    );

    assert!(build_remote_icon_command("curl", "file:///etc/passwd").is_none());
    assert!(build_remote_icon_command("curl", "ftp://example.com/icon.png").is_none());
    assert!(build_remote_icon_command("curl", "javascript:alert(1)").is_none());
    assert!(build_remote_icon_command("curl", "https://example.com/a b.png").is_none());
    assert_eq!(
        fetch_remote_icon_bytes_with_tool("curl", "file:///etc/passwd")
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidInput
    );

    let (clean, cmd) = build_remote_icon_command("curl", url).unwrap();
    assert_eq!(clean, url);
    let args: Vec<_> = cmd
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        args,
        remote_icon_curl_args(url)
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!("krill-icon-curl-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();

        let fake_curl = dir.join("fake-curl");
        fs::write(
            &fake_curl,
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$(dirname \"$0\")/argv\"\nprintf '\\211PNG\\r\\n\\032\\n'\n",
        )
        .unwrap();
        fs::set_permissions(&fake_curl, fs::Permissions::from_mode(0o700)).unwrap();

        let bytes = fetch_remote_icon_bytes_with_tool(fake_curl.to_str().unwrap(), url).unwrap();
        assert_eq!(bytes, b"\x89PNG\r\n\x1a\n");
        let argv = fs::read_to_string(dir.join("argv")).unwrap();
        let recorded: Vec<&str> = argv.lines().collect();
        assert_eq!(recorded, remote_icon_curl_args(url));

        // Exceeding MAX_ICON_IMAGE_BYTES must be rejected by settings::child::output even if curl ignores --max-filesize.
        let flood_curl = dir.join("flood-curl");
        fs::write(
            &flood_curl,
            format!(
                "#!/bin/sh\n/usr/bin/perl -e 'print \"A\" x {}'\n",
                MAX_ICON_IMAGE_BYTES + 64
            ),
        )
        .unwrap();
        fs::set_permissions(&flood_curl, fs::Permissions::from_mode(0o700)).unwrap();
        let err = fetch_remote_icon_bytes_with_tool(flood_curl.to_str().unwrap(), url).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        fs::remove_dir_all(&dir).ok();
    }
}
