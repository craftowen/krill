//! 앱 셸 레이아웃 모델(MK-030): 탭·분할 트리·열 너비·칸마다 붙은 세션(OWE-490)과 디스크 저장.
//!
//! gpui에 의존하지 않는다. UI 프레임워크가 바뀌어도(MK-002 잠정 결정) 이 모듈과 저장 파일은 그대로 쓴다.

use krill_proto::os::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};

use krill_proto::SessionId;
use krill_proto::control::{Create, Program};
use serde::{Deserialize, Serialize};

use crate::hosts::HostId;

/// 분할 칸·옆 열의 최소 크기(pt). T3 #11 기준.
pub const MIN_PANE_PX: f32 = 50.0;
/// 분할 트리 최대 깊이. 칸 렌더가 깊이만큼 재귀하므로 이보다 깊으면 앱 스택이 넘친다
/// (2 MiB 테스트 스레드에서 40단이 넘쳤다).
pub const MAX_SPLIT_DEPTH: usize = 16;

const FILE_NAME: &str = "layout.bin";
/// 파일 첫 바이트. 형식을 바꾸면 올리고, 모르는 버전은 기본 레이아웃으로 시작한다.
/// 2: 칸 ↔ 세션(OWE-490). 3: 칸별 폴더·실행 프로그램(MK-055), v2는 세션을 보존해 읽는다.
/// 4: 파일 칸(MK-119 에디터 탭), v2·v3은 파일 칸 없이 읽는다.
/// 5: 실행 정보의 계정(OWE-712 `Create.account`), v2~v4는 [`LegacyLayout`]으로 읽는다.
/// 6: 탭 핀 고정·9색 태그(OWE-734 `Tab.pinned`, `Tab.color`), v2~v5는 [`LegacyLayout`]으로 읽는다.
/// 7: 탭 사용자 지정 제목(OWE-870 `Tab.custom_title`), v6은 [`LegacyLayoutV6`]으로 읽는다.
const FORMAT_VERSION: u8 = 7;
/// Optional preferences after `FocusTail`; old readers ignore this suffix.
const CHAT_VIEWS_TAG: &[u8] = b"KCV1";
/// Optional group-pane bindings after `chat_views`; old readers ignore this suffix.
const GROUP_PANES_TAG: &[u8] = b"KGP1";
/// Optional per-pane custom titles after `group_panes`; old readers ignore this suffix.
const PANE_TITLES_TAG: &[u8] = b"KPT1";
/// Proportional split ratio step when pixel dimensions are unavailable.
pub const DEFAULT_RESIZE_RATIO_STEP: f32 = 0.05;
/// Default keyboard pane resize step in logical pixels (scaled by UI zoom in shell).
pub const KEYBOARD_RESIZE_STEP_PX: f32 = 40.0;

/// Group chat room/thread binding attached to a layout pane.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupPaneTarget {
    pub group_id: String,
    #[serde(default)]
    pub thread_id: Option<String>,
}
/// 레이아웃 파일 크기 상한(256 KiB). 분할 트리 재귀 깊이는 [`PaneTree`] 역직렬화에서
/// [`MAX_SPLIT_DEPTH`]로 따로 제한한다.
const MAX_FILE_BYTES: u64 = 256 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PaneId(u32);

impl PaneId {
    pub fn get(self) -> u32 {
        self.0
    }
}

/// 분할 방향. `Horizontal`은 좌우로 나란히, `Vertical`은 위아래.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Axis {
    Horizontal,
    Vertical,
}

/// 루트에서 분할 노드까지의 경로 한 단계.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Branch {
    First,
    Second,
}

/// OWE-871: 기하 방향 포커스 이동(⌘⌥⇧+화살표)에 쓰는 4방향.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

/// `[x, y, w, h]` 사각형의 중심점.
fn center(rect: [f32; 4]) -> (f32, f32) {
    (rect[0] + rect[2] / 2., rect[1] + rect[3] / 2.)
}

pub use krill_ui::tab_color::TabColor;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub enum PaneTree {
    Leaf(PaneId),
    Split {
        axis: Axis,
        /// 첫 칸이 차지하는 비율(0~1 사이, 양 끝 제외).
        ratio: f32,
        first: Box<PaneTree>,
        second: Box<PaneTree>,
    },
}

#[derive(Clone, Copy)]
struct PaneTreeSeed {
    depth: usize,
}

#[derive(Deserialize)]
#[serde(variant_identifier)]
enum PaneTreeVariant {
    Leaf,
    Split,
}

#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "lowercase")]
enum PaneTreeSplitField {
    Axis,
    Ratio,
    First,
    Second,
}

struct PaneTreeSplitVisitor {
    depth: usize,
}

impl<'de> serde::de::Visitor<'de> for PaneTreeSplitVisitor {
    type Value = PaneTree;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("struct variant PaneTree::Split")
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: serde::de::SeqAccess<'de>,
    {
        let axis: Axis = seq
            .next_element()?
            .ok_or_else(|| serde::de::Error::invalid_length(0, &self))?;
        let ratio: f32 = seq
            .next_element()?
            .ok_or_else(|| serde::de::Error::invalid_length(1, &self))?;
        let next = PaneTreeSeed {
            depth: self.depth + 1,
        };
        let first: PaneTree = seq
            .next_element_seed(next)?
            .ok_or_else(|| serde::de::Error::invalid_length(2, &self))?;
        let second: PaneTree = seq
            .next_element_seed(next)?
            .ok_or_else(|| serde::de::Error::invalid_length(3, &self))?;
        Ok(PaneTree::Split {
            axis,
            ratio,
            first: Box::new(first),
            second: Box::new(second),
        })
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: serde::de::MapAccess<'de>,
    {
        let mut axis: Option<Axis> = None;
        let mut ratio: Option<f32> = None;
        let mut first: Option<PaneTree> = None;
        let mut second: Option<PaneTree> = None;
        let next = PaneTreeSeed {
            depth: self.depth + 1,
        };
        while let Some(key) = map.next_key::<PaneTreeSplitField>()? {
            match key {
                PaneTreeSplitField::Axis => {
                    if axis.is_some() {
                        return Err(serde::de::Error::duplicate_field("axis"));
                    }
                    axis = Some(map.next_value()?);
                }
                PaneTreeSplitField::Ratio => {
                    if ratio.is_some() {
                        return Err(serde::de::Error::duplicate_field("ratio"));
                    }
                    ratio = Some(map.next_value()?);
                }
                PaneTreeSplitField::First => {
                    if first.is_some() {
                        return Err(serde::de::Error::duplicate_field("first"));
                    }
                    first = Some(map.next_value_seed(next)?);
                }
                PaneTreeSplitField::Second => {
                    if second.is_some() {
                        return Err(serde::de::Error::duplicate_field("second"));
                    }
                    second = Some(map.next_value_seed(next)?);
                }
            }
        }
        let axis = axis.ok_or_else(|| serde::de::Error::missing_field("axis"))?;
        let ratio = ratio.ok_or_else(|| serde::de::Error::missing_field("ratio"))?;
        let first = first.ok_or_else(|| serde::de::Error::missing_field("first"))?;
        let second = second.ok_or_else(|| serde::de::Error::missing_field("second"))?;
        Ok(PaneTree::Split {
            axis,
            ratio,
            first: Box::new(first),
            second: Box::new(second),
        })
    }
}

struct PaneTreeVisitor {
    depth: usize,
}

impl<'de> serde::de::Visitor<'de> for PaneTreeVisitor {
    type Value = PaneTree;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("enum PaneTree")
    }

    fn visit_enum<A>(self, data: A) -> Result<Self::Value, A::Error>
    where
        A: serde::de::EnumAccess<'de>,
    {
        use serde::de::VariantAccess as _;
        let (variant, access) = data.variant::<PaneTreeVariant>()?;
        match variant {
            PaneTreeVariant::Leaf => access.newtype_variant::<PaneId>().map(PaneTree::Leaf),
            PaneTreeVariant::Split => {
                if self.depth >= MAX_SPLIT_DEPTH {
                    return Err(serde::de::Error::custom("pane split depth exceeds maximum"));
                }
                access.struct_variant(
                    &["axis", "ratio", "first", "second"],
                    PaneTreeSplitVisitor { depth: self.depth },
                )
            }
        }
    }
}

impl<'de> serde::de::DeserializeSeed<'de> for PaneTreeSeed {
    type Value = PaneTree;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        if self.depth > MAX_SPLIT_DEPTH {
            return Err(serde::de::Error::custom("pane split depth exceeds maximum"));
        }
        deserializer.deserialize_enum(
            "PaneTree",
            &["Leaf", "Split"],
            PaneTreeVisitor { depth: self.depth },
        )
    }
}

impl<'de> Deserialize<'de> for PaneTree {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        serde::de::DeserializeSeed::deserialize(PaneTreeSeed { depth: 0 }, deserializer)
    }
}

impl PaneTree {
    fn first_leaf(&self) -> PaneId {
        match self {
            Self::Leaf(id) => *id,
            Self::Split { first, .. } => first.first_leaf(),
        }
    }

    pub fn contains(&self, target: PaneId) -> bool {
        match self {
            Self::Leaf(id) => *id == target,
            Self::Split { first, second, .. } => first.contains(target) || second.contains(target),
        }
    }

    /// Collects every leaf pane ID inside this split tree.
    pub fn leaves(&self, out: &mut Vec<PaneId>) {
        match self {
            Self::Leaf(id) => out.push(*id),
            Self::Split { first, second, .. } => {
                first.leaves(out);
                second.leaves(out);
            }
        }
    }

    /// 잎의 칸 번호를 `map`대로 바꾼다(없는 번호는 그대로).
    fn remap(&mut self, map: &BTreeMap<PaneId, PaneId>) {
        match self {
            Self::Leaf(id) => {
                if let Some(new) = map.get(id) {
                    *id = *new;
                }
            }
            Self::Split { first, second, .. } => {
                first.remap(map);
                second.remap(map);
            }
        }
    }

    /// `target` 잎을 `f`의 결과로 바꾼다. 찾았으면 true.
    fn replace_leaf(&mut self, target: PaneId, f: &mut dyn FnMut(PaneId) -> PaneTree) -> bool {
        match self {
            Self::Leaf(id) if *id == target => {
                *self = f(*id);
                true
            }
            Self::Leaf(_) => false,
            Self::Split { first, second, .. } => {
                first.replace_leaf(target, f) || second.replace_leaf(target, f)
            }
        }
    }

    fn last_leaf(&self) -> PaneId {
        match self {
            Self::Leaf(id) => *id,
            Self::Split { second, .. } => second.last_leaf(),
        }
    }

    /// `target` 잎을 지우고 그 부모 분할을 형제로 바꾼다. 닫힌 잎과 맞닿은 형제 쪽 이웃 잎을 돌려준다(#30326).
    fn remove_leaf(&mut self, target: PaneId) -> Option<PaneId> {
        let Self::Split { first, second, .. } = self else {
            return None;
        };
        let (sibling, choose_last) = if **first == Self::Leaf(target) {
            (second, false)
        } else if **second == Self::Leaf(target) {
            (first, true)
        } else {
            return first
                .remove_leaf(target)
                .or_else(|| second.remove_leaf(target));
        };
        let sibling = std::mem::replace(&mut **sibling, Self::Leaf(target));
        *self = sibling;
        Some(if choose_last {
            self.last_leaf()
        } else {
            self.first_leaf()
        })
    }

    fn node_mut(&mut self, path: &[Branch]) -> Option<&mut Self> {
        let Some((step, rest)) = path.split_first() else {
            return Some(self);
        };
        match self {
            Self::Leaf(_) => None,
            Self::Split { first, second, .. } => match step {
                Branch::First => first.node_mut(rest),
                Branch::Second => second.node_mut(rest),
            },
        }
    }

    /// Finds the path of branches from this node down to `target`, if present.
    fn path_to(&self, target: PaneId, out: &mut Vec<Branch>) -> bool {
        match self {
            Self::Leaf(id) => *id == target,
            Self::Split { first, second, .. } => {
                out.push(Branch::First);
                if first.path_to(target, out) {
                    return true;
                }
                out.pop();
                out.push(Branch::Second);
                if second.path_to(target, out) {
                    return true;
                }
                out.pop();
                false
            }
        }
    }

    fn within_depth_and_valid_ratios(&self) -> bool {
        let mut stack = vec![(self, 0usize)];
        while let Some((node, depth)) = stack.pop() {
            if depth > MAX_SPLIT_DEPTH {
                return false;
            }
            if let Self::Split {
                ratio,
                first,
                second,
                ..
            } = node
            {
                if !(*ratio > 0.0 && *ratio < 1.0) {
                    return false;
                }
                stack.push((first, depth + 1));
                stack.push((second, depth + 1));
            }
        }
        true
    }

    fn leaf_depth(&self, target: PaneId) -> Option<usize> {
        let mut stack = vec![(self, 0usize)];
        while let Some((node, depth)) = stack.pop() {
            match node {
                Self::Leaf(id) if *id == target => return Some(depth),
                Self::Leaf(_) => {}
                Self::Split { first, second, .. } => {
                    stack.push((first, depth + 1));
                    stack.push((second, depth + 1));
                }
            }
        }
        None
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tab {
    pub root: PaneTree,
    pub focused: PaneId,
    pub pinned: bool,
    pub color: Option<TabColor>,
    /// 탭 더블클릭·우클릭 메뉴로 정한 사용자 지정 제목(OWE-870). `None`이면 자동 제목을 쓴다.
    #[serde(default)]
    pub custom_title: Option<String>,
}

impl Tab {
    fn single(pane: PaneId) -> Self {
        Self {
            root: PaneTree::Leaf(pane),
            focused: pane,
            pinned: false,
            color: None,
            custom_title: None,
        }
    }
}

/// 최근 포커스 탭 순서(MRU, MK-180). 순서는 확장 꼬리에 저장하고 미리보기 커서는 런타임에만 둔다.
#[derive(Clone, Debug, Default)]
struct MruState {
    order: Vec<usize>,
    cursor: Option<usize>,
    panes: Vec<PaneId>,
    pane_cursor: Option<usize>,
    scope: MruScope,
}

/// Runtime switcher scope. Workspace membership is supplied by the shell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MruScope {
    #[default]
    Workspace,
    AllWorkspaces,
}

impl PartialEq for MruState {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

/// 창 위치·크기·전체화면 상태(OWE-842).
pub const MIN_WINDOW_WIDTH: f32 = 360.0;
pub const MIN_WINDOW_HEIGHT: f32 = 240.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SavedWindowMode {
    #[default]
    Windowed,
    Maximized,
    Fullscreen,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedWindowBounds {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub mode: SavedWindowMode,
}

impl SavedWindowBounds {
    #[must_use]
    pub fn is_valid(self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.width >= MIN_WINDOW_WIDTH
            && self.height >= MIN_WINDOW_HEIGHT
    }
}

/// 파일(에디터) 칸의 커서 위치와 미리보기/편집 모드 상태(OWE-842).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedFileState {
    pub line: u32,
    pub column: u32,
    pub preview: bool,
}

/// OWE-842: v6 본문(`hosts` 뒤)에 붙는 확장 상태(창 크기·위치·전체화면, 좌·우 사이드바 열림/탭,
/// 파일 커서·미리보기, 시나리오 B 재스폰용 최신 cwd).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct LayoutTail {
    window_bounds: Option<SavedWindowBounds>,
    sidebar_collapsed: bool,
    panel_collapsed: bool,
    panel_tab: crate::diff::PanelTab,
    file_states: BTreeMap<PaneId, SavedFileState>,
    /// 셸 내부 `cd` 포함 최신 라이브 cwd(칸별). `launches`의 폴더(워크트리 루트·Open in 기준)와 분리 보관한다.
    respawn_cwds: BTreeMap<PaneId, Vec<u8>>,
    /// 앱이 마지막으로 살아 있던 시각(UNIX ns, 0 = 모름). 정상 종료 때와 주기적으로 갱신한다.
    /// 끝에 붙인 필드라 구버전 앱은 이 꼬리를 읽고 남는 바이트를 무시한다.
    last_seen_unix_ns: u64,
}

/// 기존 꼬리 뒤 선택적으로 덧붙인다. 구버전은 남은 바이트를 무시한다.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct FocusTail {
    order: Vec<usize>,
    zoomed: Vec<PaneId>,
}

/// `last_seen_unix_ns`가 붙기 전 6-필드 꼬리.
#[derive(Deserialize)]
struct TailV6 {
    window_bounds: Option<SavedWindowBounds>,
    sidebar_collapsed: bool,
    panel_collapsed: bool,
    panel_tab: crate::diff::PanelTab,
    file_states: BTreeMap<PaneId, SavedFileState>,
    respawn_cwds: BTreeMap<PaneId, Vec<u8>>,
}

impl From<TailV6> for LayoutTail {
    fn from(old: TailV6) -> Self {
        Self {
            window_bounds: old.window_bounds,
            sidebar_collapsed: old.sidebar_collapsed,
            panel_collapsed: old.panel_collapsed,
            panel_tab: old.panel_tab,
            file_states: old.file_states,
            respawn_cwds: old.respawn_cwds,
            last_seen_unix_ns: 0,
        }
    }
}

/// `respawn_cwds`가 붙기 전 OWE-842 중간 형식의 5-필드 꼬리. 새 꼬리 디코딩에 실패할 때만 구 꼬리로 읽는다.
#[derive(Deserialize)]
struct LegacyTail {
    window_bounds: Option<SavedWindowBounds>,
    sidebar_collapsed: bool,
    panel_collapsed: bool,
    panel_tab: crate::diff::PanelTab,
    file_states: BTreeMap<PaneId, SavedFileState>,
}

impl From<LegacyTail> for LayoutTail {
    fn from(old: LegacyTail) -> Self {
        Self {
            window_bounds: old.window_bounds,
            sidebar_collapsed: old.sidebar_collapsed,
            panel_collapsed: old.panel_collapsed,
            panel_tab: old.panel_tab,
            file_states: old.file_states,
            respawn_cwds: BTreeMap::new(),
            last_seen_unix_ns: 0,
        }
    }
}

/// 창 하나의 레이아웃. 불변식: `active <= tabs.len()`이고 `active == tabs.len()`이면 보이는 탭이 없다
/// (현재 워크스페이스의 탭을 모두 닫은 빈 화면). 각 탭의 `focused`는 그 탭의 잎.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    tabs: Vec<Tab>,
    active: usize,
    pub sidebar_width: f32,
    pub panel_width: f32,
    next_pane: u32,
    /// 칸에 붙은 krilld 세션. 앱을 다시 띄우면 같은 세션에 붙는다. 닫힌 칸의 항목은 지운다(세션 자체는 닫지 않는다).
    sessions: BTreeMap<PaneId, SessionId>,
    launches: BTreeMap<PaneId, Create>,
    /// 칸이 속한 호스트(`HostId::Remote`만 저장하며 기본값은 `HostId::Local`).
    #[serde(skip)]
    hosts: BTreeMap<PaneId, HostId>,
    /// 파일 칸(MK-119): 세션 대신 이 파일을 에디터로 보인다. 세션을 붙이지 않는다.
    files: BTreeMap<PaneId, PathBuf>,
    /// 단일 클릭 미리보기 탭 슬롯(OWE-849): 다음 단일 클릭이 같은 칸을 재사용한다.
    /// 고정 열기·칸 닫기로 무효화된다. 런타임 전용이라 저장하지 않는다.
    #[serde(skip)]
    preview: Option<(PaneId, PathBuf)>,
    #[serde(skip)]
    window_bounds: Option<SavedWindowBounds>,
    #[serde(skip)]
    pub sidebar_collapsed: bool,
    #[serde(skip)]
    pub panel_collapsed: bool,
    #[serde(skip)]
    pub panel_tab: crate::diff::PanelTab,
    #[serde(skip)]
    file_states: BTreeMap<PaneId, SavedFileState>,
    /// 시나리오 B 재스폰용 최신 라이브 cwd(칸별, 디스크에는 꼬리로 영속). `launches`와 분리.
    #[serde(skip)]
    respawn_cwds: BTreeMap<PaneId, Vec<u8>>,
    /// [`LayoutTail::last_seen_unix_ns`]. 디스크에는 꼬리로만 영속한다.
    #[serde(skip)]
    last_seen_unix_ns: u64,
    #[serde(skip)]
    mru: MruState,
    #[serde(skip)]
    zoomed: Vec<PaneId>,
    /// Explicit Chat/Terminal choices survive app updates, scoped to the saved pane/host.
    #[serde(skip)]
    chat_views: BTreeMap<PaneId, bool>,
    /// Multi-bot group room/thread panes (Orca Group Page tabs).
    #[serde(skip)]
    group_panes: BTreeMap<PaneId, GroupPaneTarget>,
    /// Per-pane custom names (distinct from `Tab.custom_title`), persisted via `PANE_TITLES_TAG`.
    #[serde(skip)]
    pane_titles: BTreeMap<PaneId, String>,
}

/// v5까지의 디스크 `Tab`(OWE-734 `pinned`·`color` 이전).
#[derive(Deserialize)]
struct LegacyTab {
    root: PaneTree,
    focused: PaneId,
}

/// v6 디스크 `Tab`(`pinned`·`color`는 있고 OWE-870 `custom_title`은 없음).
#[derive(Deserialize)]
struct LegacyTabV6 {
    root: PaneTree,
    focused: PaneId,
    pinned: bool,
    color: Option<TabColor>,
}

/// v4까지의 디스크 `Create`(OWE-712 `account` 이전). postcard는 `#[serde(default)]`를 모르므로 따로 읽는다.
#[derive(Deserialize)]
struct LegacyCreate {
    program: Program,
    cwd: Vec<u8>,
    cols: u16,
    rows: u16,
}

impl From<LegacyCreate> for Create {
    fn from(c: LegacyCreate) -> Self {
        Self {
            program: c.program,
            cwd: c.cwd,
            cols: c.cols,
            rows: c.rows,
            account: None,
        }
    }
}

/// v2~v5 디스크 레이아웃. 필드 순서는 [`Layout`]과 같고 `tabs`는 [`LegacyTab`], `launches`는 버전별 실행 정보다.
#[derive(Deserialize)]
struct LegacyLayout<C> {
    tabs: Vec<LegacyTab>,
    active: usize,
    sidebar_width: f32,
    panel_width: f32,
    next_pane: u32,
    sessions: BTreeMap<PaneId, SessionId>,
    launches: BTreeMap<PaneId, C>,
    files: BTreeMap<PaneId, PathBuf>,
}

/// v6 디스크 레이아웃. `tabs`만[`LegacyTabV6`], 실행 정보는 v5와 같은 `Create`다.
#[derive(Deserialize)]
struct LegacyLayoutV6 {
    tabs: Vec<LegacyTabV6>,
    active: usize,
    sidebar_width: f32,
    panel_width: f32,
    next_pane: u32,
    sessions: BTreeMap<PaneId, SessionId>,
    launches: BTreeMap<PaneId, Create>,
    files: BTreeMap<PaneId, PathBuf>,
}

impl From<LegacyLayoutV6> for Layout {
    fn from(old: LegacyLayoutV6) -> Self {
        let tabs = old
            .tabs
            .into_iter()
            .map(|t| Tab {
                root: t.root,
                focused: t.focused,
                pinned: t.pinned,
                color: t.color,
                custom_title: None,
            })
            .collect();
        let mut layout = Self {
            tabs,
            active: old.active,
            sidebar_width: old.sidebar_width,
            panel_width: old.panel_width,
            next_pane: old.next_pane,
            sessions: old.sessions,
            launches: old.launches,
            hosts: BTreeMap::new(),
            files: old.files,
            preview: None,
            window_bounds: None,
            sidebar_collapsed: false,
            panel_collapsed: false,
            panel_tab: crate::diff::PanelTab::default(),
            file_states: BTreeMap::new(),
            respawn_cwds: BTreeMap::new(),
            last_seen_unix_ns: 0,
            mru: MruState::default(),
            zoomed: Vec::new(),
            chat_views: BTreeMap::new(),
            group_panes: BTreeMap::new(),
            pane_titles: BTreeMap::new(),
        };
        layout.record_mru(layout.active);
        layout
    }
}

impl<C: Into<Create>> From<LegacyLayout<C>> for Layout {
    fn from(old: LegacyLayout<C>) -> Self {
        let tabs = old
            .tabs
            .into_iter()
            .map(|t| Tab {
                root: t.root,
                focused: t.focused,
                pinned: false,
                color: None,
                custom_title: None,
            })
            .collect();
        let launches = old
            .launches
            .into_iter()
            .map(|(pane, c)| (pane, c.into()))
            .collect();
        let mut layout = Self {
            tabs,
            active: old.active,
            sidebar_width: old.sidebar_width,
            panel_width: old.panel_width,
            next_pane: old.next_pane,
            sessions: old.sessions,
            launches,
            hosts: BTreeMap::new(),
            files: old.files,
            preview: None,
            window_bounds: None,
            sidebar_collapsed: false,
            panel_collapsed: false,
            panel_tab: crate::diff::PanelTab::default(),
            file_states: BTreeMap::new(),
            respawn_cwds: BTreeMap::new(),
            last_seen_unix_ns: 0,
            mru: MruState::default(),
            zoomed: Vec::new(),
            chat_views: BTreeMap::new(),
            group_panes: BTreeMap::new(),
            pane_titles: BTreeMap::new(),
        };
        layout.record_mru(layout.active);
        layout
    }
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            tabs: vec![Tab::single(PaneId(0))],
            active: 0,
            sidebar_width: 240.0,
            panel_width: 280.0,
            next_pane: 1,
            sessions: BTreeMap::new(),
            launches: BTreeMap::new(),
            hosts: BTreeMap::new(),
            files: BTreeMap::new(),
            preview: None,
            window_bounds: None,
            sidebar_collapsed: false,
            panel_collapsed: false,
            panel_tab: crate::diff::PanelTab::default(),
            file_states: BTreeMap::new(),
            respawn_cwds: BTreeMap::new(),
            last_seen_unix_ns: 0,
            mru: MruState {
                order: vec![0],
                cursor: None,
                ..MruState::default()
            },
            zoomed: Vec::new(),
            chat_views: BTreeMap::new(),
            group_panes: BTreeMap::new(),
            pane_titles: BTreeMap::new(),
        }
    }
}

impl Layout {
    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    /// None follows the global default; Some(false) explicitly keeps Terminal.
    pub fn chat_view(&self, pane: PaneId) -> Option<bool> {
        self.chat_views.get(&pane).copied()
    }

    pub fn set_chat_view(&mut self, pane: PaneId, chat: bool) {
        if self.pane_exists(pane) && !self.files.contains_key(&pane) {
            self.chat_views.insert(pane, chat);
        }
    }

    /// Multi-bot group room/thread attached to `pane`, if any.
    #[must_use]
    pub fn group_pane(&self, pane: PaneId) -> Option<&GroupPaneTarget> {
        self.group_panes.get(&pane)
    }

    /// Marks `pane` as a multi-bot group chat page (removing any conflicting session/file).
    pub fn set_group_pane(&mut self, pane: PaneId, target: Option<GroupPaneTarget>) {
        if !self.pane_exists(pane) {
            return;
        }
        match target {
            Some(target) => {
                self.sessions.remove(&pane);
                self.files.remove(&pane);
                self.file_states.remove(&pane);
                self.clear_stale_preview();
                self.chat_views.remove(&pane);
                self.group_panes.insert(pane, target);
            }
            None => {
                self.group_panes.remove(&pane);
            }
        }
    }

    pub fn active(&self) -> usize {
        self.active
    }

    pub fn active_tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    /// 보이는 탭 없이 빈 화면을 띄운다. 다른 워크스페이스의 탭은 그대로 남는다(Orca 패리티).
    pub fn deactivate(&mut self) {
        self.mru.pane_cursor = None;
        self.active = self.tabs.len();
        self.mru.cursor = None;
    }

    /// 활성 탭의 포커스 칸. 보이는 탭이 없으면 `None`.
    pub fn focused(&self) -> Option<PaneId> {
        self.tabs.get(self.active).map(|t| t.focused)
    }

    /// 탭별 확대 칸. 다른 탭으로 전환해도 그 탭의 확대 상태를 유지한다.
    pub fn zoomed_pane(&self) -> Option<PaneId> {
        let tab = self.tabs.get(self.active)?;
        self.zoomed.iter().copied().find(|p| tab.root.contains(*p))
    }

    pub fn set_zoomed_pane(&mut self, pane: Option<PaneId>) {
        let visible = self.visible();
        self.zoomed.retain(|p| !visible.contains(p));
        if let Some(pane) = pane.filter(|p| visible.len() > 1 && visible.contains(p)) {
            self.zoomed.push(pane);
            if let Some(tab) = self.tabs.get_mut(self.active) {
                tab.focused = pane;
                self.record_pane_mru();
            }
        }
    }

    /// Toggles zoom for `pane`. Zooming also focuses `pane` so keyboard input and `Cmd+W`
    /// always target the visible zoomed pane rather than a hidden sibling.
    pub fn toggle_zoom_pane(&mut self, pane: PaneId) -> bool {
        if self.zoomed_pane() == Some(pane) {
            self.set_zoomed_pane(None);
            false
        } else {
            self.set_zoomed_pane(Some(pane));
            self.zoomed_pane() == Some(pane)
        }
    }

    /// Custom title assigned to an individual pane (distinct from `Tab.custom_title`).
    #[must_use]
    pub fn pane_title(&self, pane: PaneId) -> Option<&str> {
        self.pane_titles
            .get(&pane)
            .map(String::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
    }

    /// Sets or clears an individual pane's custom title. Control characters are stripped
    /// and the title is capped at 128 characters.
    pub fn set_pane_title(&mut self, pane: PaneId, title: Option<&str>) {
        if !self.pane_exists(pane) {
            return;
        }
        let cleaned: String = title
            .unwrap_or_default()
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(128)
            .collect();
        if cleaned.is_empty() {
            self.pane_titles.remove(&pane);
        } else {
            self.pane_titles.insert(pane, cleaned);
        }
    }

    /// 보이는 칸(활성 탭의 잎).
    pub fn visible(&self) -> Vec<PaneId> {
        self.tab_panes(self.active)
    }

    /// 지정한 탭의 모든 잎 칸을 순서대로 돌려준다.
    pub fn tab_panes(&self, index: usize) -> Vec<PaneId> {
        let mut out = Vec::new();
        if let Some(tab) = self.tabs.get(index) {
            tab.root.leaves(&mut out);
        }
        out
    }

    /// 지정한 칸(`pane`)이 현재 열린 탭 중 하나의 분할 트리에 살아 있는지 돌려준다.
    #[must_use]
    pub fn pane_exists(&self, pane: PaneId) -> bool {
        self.tabs.iter().any(|t| t.root.contains(pane))
    }

    /// `pane`을 담은 탭의 현재 번호. 탭 번호는 앞 탭이 닫히면 당겨지므로 오래 들고 있는 UI 상태는 칸으로 기억한다.
    #[must_use]
    pub fn tab_of_pane(&self, pane: PaneId) -> Option<usize> {
        self.tabs.iter().position(|t| t.root.contains(pane))
    }

    pub fn is_tab_pinned(&self, index: usize) -> bool {
        self.tabs.get(index).is_some_and(|t| t.pinned)
    }

    pub fn toggle_pin_tab(&mut self, index: usize) -> bool {
        let Some(tab) = self.tabs.get_mut(index) else {
            return false;
        };
        tab.pinned = !tab.pinned;
        tab.pinned
    }

    pub fn tab_color(&self, index: usize) -> Option<TabColor> {
        self.tabs.get(index).and_then(|t| t.color)
    }

    pub fn set_tab_color(&mut self, index: usize, color: Option<TabColor>) {
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.color = color;
        }
    }

    /// OWE-870: 탭의 사용자 지정 제목. 없거나 비어 있으면 `None`(자동 제목을 쓴다).
    pub fn tab_title(&self, index: usize) -> Option<&str> {
        self.tabs
            .get(index)
            .and_then(|t| t.custom_title.as_deref())
            .map(str::trim)
            .filter(|t| !t.is_empty())
    }

    /// OWE-870: 탭의 사용자 지정 제목을 정한다. 비어 있으면 지운다(자동 제목으로 복귀).
    /// 제어 문자는 빼고 128자로 자른다(사이드바 이름 변경과 같은 규칙).
    pub fn set_tab_title(&mut self, index: usize, title: Option<&str>) {
        if let Some(tab) = self.tabs.get_mut(index) {
            let cleaned: String = title
                .unwrap_or_default()
                .trim()
                .chars()
                .filter(|c| !c.is_control())
                .take(128)
                .collect();
            tab.custom_title = (!cleaned.is_empty()).then_some(cleaned);
        }
    }

    /// 지정한 탭의 모든 잎이 에디터(파일) 칸이면 `true`.
    pub fn is_editor_tab(&self, index: usize) -> bool {
        let leaves = self.tab_panes(index);
        !leaves.is_empty() && leaves.iter().all(|p| self.files.contains_key(p))
    }

    pub fn session(&self, pane: PaneId) -> Option<SessionId> {
        self.sessions.get(&pane).copied()
    }

    /// 칸들이 가진 로컬 호스트 세션(OWE-492: 이 밖의 로컬 krilld 세션은 분리된 세션).
    pub fn sessions(&self) -> Vec<SessionId> {
        self.sessions
            .iter()
            .filter(|(p, _)| self.host(**p).is_local())
            .map(|(_, s)| *s)
            .collect()
    }

    /// 지정한 호스트의 칸들이 가진 세션 목록.
    pub fn sessions_for_host(&self, host: &HostId) -> Vec<SessionId> {
        self.sessions
            .iter()
            .filter(|(p, _)| self.host(**p) == host)
            .map(|(_, s)| *s)
            .collect()
    }

    /// 칸이 속한 호스트(지정되지 않았으면 `HostId::Local`).
    pub fn host(&self, pane: PaneId) -> &HostId {
        self.hosts.get(&pane).unwrap_or(&HostId::Local)
    }

    /// 칸의 호스트를 지정한다. 닫힌 칸이면 무시한다.
    pub fn set_host(&mut self, pane: PaneId, host: HostId) {
        if self.panes().contains(&pane) {
            if host.is_local() {
                self.hosts.remove(&pane);
            } else {
                self.hosts.insert(pane, host);
            }
        }
    }

    /// 칸에 세션을 붙인다. 닫힌 칸·파일 칸이면 무시한다.
    pub fn set_session(&mut self, pane: PaneId, session: SessionId) {
        if self.panes().contains(&pane)
            && !self.files.contains_key(&pane)
            && !self.group_panes.contains_key(&pane)
            && self
                .sessions
                .insert(pane, session)
                .is_some_and(|old| old != session)
        {
            // A different terminal gets its own default. Explicit account handoff uses rebind_session.
            self.chat_views.remove(&pane);
        }
    }

    /// Rebind every pane on this host, including panes in background tabs.
    pub fn rebind_session(&mut self, host: &HostId, from: SessionId, to: SessionId) -> Vec<PaneId> {
        let panes: Vec<_> = self
            .sessions
            .iter()
            .filter_map(|(&pane, &session)| {
                (session == from && self.host(pane) == host).then_some(pane)
            })
            .collect();
        for &pane in &panes {
            self.sessions.insert(pane, to);
            if let Some(launch) = self.launches.get_mut(&pane) {
                launch.account = None;
            }
        }
        panes
    }

    /// 폴더·실행 프로그램. 기존 세션에 재접속할 때도 Open in의 폴더를 유지한다.
    pub fn launch(&self, pane: PaneId) -> Option<&Create> {
        self.launches.get(&pane)
    }

    pub fn set_launch(&mut self, pane: PaneId, launch: Create) {
        if self.panes().contains(&pane) {
            self.launches.insert(pane, launch);
        }
    }

    pub fn clear_launch(&mut self, pane: PaneId) {
        self.launches.remove(&pane);
    }

    /// 파일 칸이면 그 파일.
    pub fn file(&self, pane: PaneId) -> Option<&Path> {
        self.files.get(&pane).map(PathBuf::as_path)
    }

    /// 앱이 마지막으로 살아 있던 시각(UNIX ns). 저장된 적 없으면(구버전 파일 포함) `None`.
    #[must_use]
    pub const fn last_seen_unix_ns(&self) -> Option<u64> {
        if self.last_seen_unix_ns == 0 {
            None
        } else {
            Some(self.last_seen_unix_ns)
        }
    }

    pub const fn set_last_seen_unix_ns(&mut self, ns: u64) {
        self.last_seen_unix_ns = ns;
    }

    /// 시나리오 B 재스폰용 최신 라이브 cwd(셸 내부 `cd` 반영). 없으면 `launches`의 폴더를 쓴다.
    /// `launches`의 cwd(워크트리 루트 유지)와 분리 보관하므로 `folder()`·Open in에 영향을 주지 않는다.
    #[must_use]
    pub fn respawn_cwd(&self, pane: PaneId) -> Option<&[u8]> {
        self.respawn_cwds.get(&pane).map(Vec::as_slice)
    }

    /// 재스폰용 최신 cwd를 갱신한다. 값이 바뀌었을 때만 `true`를 돌려준다.
    pub fn set_respawn_cwd(&mut self, pane: PaneId, cwd: Vec<u8>) -> bool {
        if cwd.is_empty() || !self.panes().contains(&pane) {
            return false;
        }
        if self.respawn_cwds.get(&pane) == Some(&cwd) {
            return false;
        }
        self.respawn_cwds.insert(pane, cwd);
        true
    }

    /// 파일 칸들(모든 탭).
    pub fn files(&self) -> impl Iterator<Item = (PaneId, &Path)> {
        self.files.iter().map(|(p, f)| (*p, f.as_path()))
    }

    /// 파일 칸의 에디터 상태(커서 위치·미리보기 모드, OWE-842).
    #[must_use]
    pub fn file_state(&self, pane: PaneId) -> Option<SavedFileState> {
        self.file_states.get(&pane).copied()
    }

    /// 파일 칸의 에디터 상태를 갱신한다. 값이 바뀌었을 때만 `true`를 돌려준다.
    pub fn set_file_state(&mut self, pane: PaneId, state: SavedFileState) -> bool {
        if !self.files.contains_key(&pane) {
            return false;
        }
        if state == SavedFileState::default() {
            return self.file_states.remove(&pane).is_some();
        }
        if self.file_states.get(&pane) == Some(&state) {
            return false;
        }
        self.file_states.insert(pane, state);
        true
    }

    /// 마지막으로 저장된 창 위치·크기·전체화면 상태(OWE-842).
    #[must_use]
    pub fn window_bounds(&self) -> Option<SavedWindowBounds> {
        self.window_bounds
    }

    /// 창 위치·크기·전체화면 상태를 갱신한다. 유효하고 값이 바뀌었을 때만 `true`.
    pub fn set_window_bounds(&mut self, bounds: SavedWindowBounds) -> bool {
        if !bounds.is_valid() || self.window_bounds == Some(bounds) {
            return false;
        }
        self.window_bounds = Some(bounds);
        true
    }

    #[must_use]
    pub fn panel_tab(&self) -> crate::diff::PanelTab {
        self.panel_tab
    }

    /// 우측 패널의 활성 탭을 갱신한다. 값이 바뀌었을 때만 `true`.
    pub fn set_panel_tab(&mut self, tab: crate::diff::PanelTab) -> bool {
        if self.panel_tab == tab {
            return false;
        }
        self.panel_tab = tab;
        true
    }

    /// 파일을 연다: 이미 어느 탭의 칸에 열려 있으면 그 탭·칸으로, 아니면 새 탭(폴더·호스트는 지금 칸을 물려받는다).
    pub fn open_file(&mut self, path: PathBuf) -> PaneId {
        let host = self
            .focused()
            .map_or(HostId::Local, |p| self.host(p).clone());
        self.open_file_on(host, path)
    }

    /// 지정한 호스트의 파일을 연다: 같은 호스트·경로 칸이 이미 열려 있으면 그 탭·칸으로, 아니면 새 탭에 연다.
    pub fn open_file_on(&mut self, host: HostId, path: PathBuf) -> PaneId {
        if let Some((tab, pane)) = self.find_file_pane_on(&host, &path) {
            self.active = tab;
            self.tabs[tab].focused = pane;
            self.record_mru(tab);
            // 미리보기로 열려 있던 파일을 고정으로 여는 것이므로 슬롯을 비운다.
            if self.preview == Some((pane, path)) {
                self.preview = None;
            }
            return pane;
        }
        self.clear_stale_preview();
        self.new_tab();
        let pane = self.active_tab().focused;
        if self.host(pane) != &host {
            self.launches.remove(&pane);
        }
        self.set_host(pane, host);
        self.files.insert(pane, path);
        pane
    }

    /// 지정한 칸을 파일 칸으로 바꾼다(빈 분할 런처에서 파일을 골랐을 때 같은 칸에 연다).
    pub fn open_file_in_pane(
        &mut self,
        pane: PaneId,
        host: HostId,
        path: PathBuf,
    ) -> Option<PaneId> {
        let tab = self.tab_of_pane(pane)?;
        self.active = tab;
        self.tabs[tab].focused = pane;
        self.record_mru(tab);
        self.sessions.remove(&pane);
        self.chat_views.remove(&pane);
        self.group_panes.remove(&pane);
        if self.files.get(&pane) != Some(&path) || self.host(pane) != &host {
            self.file_states.remove(&pane);
        }
        if self.host(pane) != &host {
            self.launches.remove(&pane);
        }
        self.set_host(pane, host);
        self.files.insert(pane, path);
        self.clear_stale_preview();
        Some(pane)
    }

    /// 파일을 미리보기로 연다(OWE-849): 이미 열려 있으면 그 탭·칸으로 포커스만 옮기고,
    /// 살아 있는 미리보기 칸이 있으면 그 칸을 재사용하며, 아니면 새 탭을 열어 슬롯에 기록한다.
    pub fn open_file_preview(&mut self, path: PathBuf) -> PaneId {
        let tabs: Vec<_> = (0..self.tabs.len()).collect();
        self.open_file_preview_in(path, &tabs)
    }

    /// 다른 워크스페이스의 미리보기 칸은 교체하지 않는다.
    pub fn open_file_preview_in(&mut self, path: PathBuf, tabs: &[usize]) -> PaneId {
        let host = self
            .focused()
            .map_or(HostId::Local, |p| self.host(p).clone());
        self.open_file_preview_on(host, path, tabs)
    }

    /// 지정한 호스트의 파일을 미리보기로 연다.
    pub fn open_file_preview_on(&mut self, host: HostId, path: PathBuf, tabs: &[usize]) -> PaneId {
        if let Some((tab, pane)) = self.find_file_pane_on(&host, &path) {
            self.active = tab;
            self.tabs[tab].focused = pane;
            self.record_mru(tab);
            return pane;
        }
        if let Some((pane, _)) = self.preview.clone()
            && self.preview_is_live()
            && self.host(pane) == &host
            && let Some(tab) = self.tab_with(pane)
            && tabs.contains(&tab)
        {
            self.files.insert(pane, path.clone());
            self.file_states.remove(&pane);
            self.preview = Some((pane, path));
            self.active = tab;
            self.tabs[tab].focused = pane;
            self.record_mru(tab);
            return pane;
        }
        let pane = self.open_file_on(host, path.clone());
        self.preview = Some((pane, path));
        pane
    }

    /// 미리보기 슬롯이 가리키는 칸이 아직 같은 파일을 보이고 있으면 `true`를 반환한다.
    fn preview_is_live(&self) -> bool {
        self.preview
            .as_ref()
            .is_some_and(|(pane, old)| self.files.get(pane) == Some(old))
    }

    /// 기록과 달라진 미리보기 슬롯을 비운다. `prune`에서도 호출된다.
    fn clear_stale_preview(&mut self) {
        if !self.preview_is_live() {
            self.preview = None;
        }
    }

    /// 지정한 `host`에서 `path`가 열린 (탭 인덱스, 칸)을 찾는다.
    pub fn find_file_pane_on(&self, host: &HostId, path: &Path) -> Option<(usize, PaneId)> {
        self.tabs.iter().enumerate().find_map(|(i, t)| {
            let mut leaves = Vec::new();
            t.root.leaves(&mut leaves);
            leaves
                .into_iter()
                .find(|p| self.files.get(p).is_some_and(|f| f == path) && self.host(*p) == host)
                .map(|p| (i, p))
        })
    }

    /// `pane`을 포함한 탭 인덱스를 찾는다.
    fn tab_with(&self, pane: PaneId) -> Option<usize> {
        self.tabs.iter().position(|t| {
            let mut leaves = Vec::new();
            t.root.leaves(&mut leaves);
            leaves.contains(&pane)
        })
    }

    fn inherited_launch(&self) -> Option<Create> {
        self.focused()
            .and_then(|pane| {
                self.launch(pane).cloned().map(|mut launch| {
                    if let Some(cwd) = self.respawn_cwd(pane) {
                        launch.cwd = cwd.to_vec();
                    }
                    launch
                })
            })
            .map(|mut c| {
                c.account = None;
                c.program = Program::Login;
                c
            })
    }

    /// 칸의 세션을 뗀다(콜드 화면의 "다시 시작", MK-032). 다음에 붙을 때 새 세션을 만든다.
    pub fn clear_session(&mut self, pane: PaneId) {
        self.sessions.remove(&pane);
    }

    fn panes(&self) -> Vec<PaneId> {
        let mut out = Vec::new();
        for tab in &self.tabs {
            tab.root.leaves(&mut out);
        }
        out
    }

    /// 닫힌 칸의 세션 항목을 지운다. 미리보기 슬롯이 가리킨 칸이 사라졌으면 함께 비운다.
    fn prune(&mut self) {
        let live = self.panes();
        self.sessions.retain(|p, _| live.contains(p));
        self.launches.retain(|p, _| live.contains(p));
        self.hosts.retain(|p, _| live.contains(p));
        self.files.retain(|p, _| live.contains(p));
        self.clear_stale_preview();
        self.file_states.retain(|p, _| self.files.contains_key(p));
        self.respawn_cwds.retain(|p, _| live.contains(p));
        self.zoomed.retain(|p| {
            live.contains(p)
                && self
                    .tabs
                    .iter()
                    .any(|tab| tab.root.contains(*p) && !matches!(tab.root, PaneTree::Leaf(_)))
        });
        self.chat_views
            .retain(|p, _| live.contains(p) && !self.files.contains_key(p));
        self.group_panes.retain(|p, _| {
            live.contains(p) && !self.files.contains_key(p) && !self.sessions.contains_key(p)
        });
        self.pane_titles
            .retain(|p, t| live.contains(p) && !t.trim().is_empty());
    }

    fn alloc_pane(&mut self) -> PaneId {
        let id = PaneId(self.next_pane);
        self.next_pane = self.next_pane.saturating_add(1);
        id
    }

    fn is_untouched_startup_tab(
        &self,
        tab: &Tab,
        baseline: &Self,
        retained_panes: &BTreeSet<PaneId>,
    ) -> bool {
        if !baseline.tabs.contains(tab) {
            return false;
        }
        let mut leaves = Vec::new();
        tab.root.leaves(&mut leaves);
        leaves.into_iter().all(|pane| {
            !retained_panes.contains(&pane)
                && self.sessions.get(&pane) == baseline.sessions.get(&pane)
                && self.launches.get(&pane) == baseline.launches.get(&pane)
                && self.hosts.get(&pane) == baseline.hosts.get(&pane)
                && self.files.get(&pane) == baseline.files.get(&pane)
                && self.file_states.get(&pane) == baseline.file_states.get(&pane)
                && self.respawn_cwds.get(&pane) == baseline.respawn_cwds.get(&pane)
                && self.pane_titles.get(&pane) == baseline.pane_titles.get(&pane)
                && self.chat_views.get(&pane) == baseline.chat_views.get(&pane)
                && self.group_panes.get(&pane) == baseline.group_panes.get(&pane)
                && !self.zoomed.contains(&pane)
                && self.preview.as_ref().is_none_or(|(p, _)| *p != pane)
        })
    }

    /// 시작 복원이 끝나기 전 임시 기본 레이아웃(`baseline`) 위에서 사용자가 만든 변경을 복원한 레이아웃(`self`)에
    /// 합친다. 로딩 중 열린 에디터 구독·탭 이름 편집·입력 큐가 원래 `PaneId`를 붙잡고 있으므로 초기 칸 번호는
    /// 그대로 두고, 새로 붙일 저장본(`self`)의 칸 번호를 `edited.next_pane` 위로 옮겨 충돌을 막는다.
    /// 아무 입력·런타임 의도도 없는 시작 placeholder 탭은 빼고, 유지된 임시 탭의 `옛 탭 번호 -> 새 탭 번호` 매핑을 돌려준다.
    pub fn absorb_startup_edits(
        &mut self,
        baseline: &Self,
        edited: &Self,
        retained_panes: &BTreeSet<PaneId>,
    ) -> BTreeMap<usize, usize> {
        let saved_no_active = self.active >= self.tabs.len();
        let kept: Vec<(usize, &Tab)> = edited
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, tab)| !edited.is_untouched_startup_tab(tab, baseline, retained_panes))
            .collect();
        if !kept.is_empty() {
            let mut next_pane = edited.next_pane;
            let mut saved_map = BTreeMap::new();
            for old in self.panes() {
                let new = PaneId(next_pane);
                next_pane = next_pane.saturating_add(1);
                saved_map.insert(old, new);
            }
            for tab in &mut self.tabs {
                tab.root.remap(&saved_map);
                if let Some(&focused) = saved_map.get(&tab.focused) {
                    tab.focused = focused;
                }
            }
            self.sessions = remap_pane_map(std::mem::take(&mut self.sessions), &saved_map);
            self.launches = remap_pane_map(std::mem::take(&mut self.launches), &saved_map);
            self.hosts = remap_pane_map(std::mem::take(&mut self.hosts), &saved_map);
            self.files = remap_pane_map(std::mem::take(&mut self.files), &saved_map);
            self.file_states = remap_pane_map(std::mem::take(&mut self.file_states), &saved_map);
            self.respawn_cwds = remap_pane_map(std::mem::take(&mut self.respawn_cwds), &saved_map);
            self.pane_titles = remap_pane_map(std::mem::take(&mut self.pane_titles), &saved_map);
            self.chat_views = remap_pane_map(std::mem::take(&mut self.chat_views), &saved_map);
            self.group_panes = remap_pane_map(std::mem::take(&mut self.group_panes), &saved_map);
            self.preview = self
                .preview
                .take()
                .and_then(|(p, path)| saved_map.get(&p).map(|&np| (np, path)));
            self.zoomed = std::mem::take(&mut self.zoomed)
                .into_iter()
                .filter_map(|p| saved_map.get(&p).copied())
                .collect();
            self.mru.panes = std::mem::take(&mut self.mru.panes)
                .into_iter()
                .filter_map(|p| saved_map.get(&p).copied())
                .collect();
            self.next_pane = next_pane;
        }

        let mut tab_map = BTreeMap::new();
        let mut kept_panes = BTreeSet::new();
        for (old_index, tab) in kept {
            let new_index = self.tabs.len();
            tab_map.insert(old_index, new_index);
            let mut leaves = Vec::new();
            tab.root.leaves(&mut leaves);
            for pane in leaves {
                kept_panes.insert(pane);
                if let Some(&v) = edited.sessions.get(&pane) {
                    self.sessions.insert(pane, v);
                }
                if let Some(v) = edited.launches.get(&pane) {
                    self.launches.insert(pane, v.clone());
                }
                if let Some(v) = edited.hosts.get(&pane) {
                    self.hosts.insert(pane, v.clone());
                }
                if let Some(v) = edited.files.get(&pane) {
                    self.files.insert(pane, v.clone());
                }
                if let Some(&v) = edited.file_states.get(&pane) {
                    self.file_states.insert(pane, v);
                }
                if let Some(v) = edited.respawn_cwds.get(&pane) {
                    self.respawn_cwds.insert(pane, v.clone());
                }
                if let Some(v) = edited.pane_titles.get(&pane) {
                    self.pane_titles.insert(pane, v.clone());
                }
                if let Some(&v) = edited.chat_views.get(&pane) {
                    self.chat_views.insert(pane, v);
                }
                if let Some(v) = edited.group_panes.get(&pane) {
                    self.group_panes.insert(pane, v.clone());
                }
            }
            self.tabs.push(tab.clone());
        }
        for &pane in &edited.zoomed {
            if kept_panes.contains(&pane) && !self.zoomed.contains(&pane) {
                self.zoomed.push(pane);
            }
        }
        if let Some((pane, path)) = &edited.preview
            && kept_panes.contains(pane)
        {
            self.preview = Some((*pane, path.clone()));
        }
        if !kept_panes.is_empty() {
            let mut panes = Vec::new();
            for &pane in &edited.mru.panes {
                if kept_panes.contains(&pane) && !panes.contains(&pane) {
                    panes.push(pane);
                }
            }
            for &pane in &self.mru.panes {
                if !panes.contains(&pane) {
                    panes.push(pane);
                }
            }
            self.mru.panes = panes;
        }
        if (edited.sidebar_width - baseline.sidebar_width).abs() > f32::EPSILON {
            self.sidebar_width = edited.sidebar_width;
        }
        if (edited.panel_width - baseline.panel_width).abs() > f32::EPSILON {
            self.panel_width = edited.panel_width;
        }
        if edited.sidebar_collapsed != baseline.sidebar_collapsed {
            self.sidebar_collapsed = edited.sidebar_collapsed;
        }
        if edited.panel_collapsed != baseline.panel_collapsed {
            self.panel_collapsed = edited.panel_collapsed;
        }
        if edited.panel_tab != baseline.panel_tab {
            self.panel_tab = edited.panel_tab;
        }
        if edited.mru.scope != baseline.mru.scope {
            self.mru.scope = edited.mru.scope;
        }
        if edited.window_bounds != baseline.window_bounds && edited.window_bounds.is_some() {
            self.window_bounds = edited.window_bounds;
        }
        if !tab_map.is_empty() {
            let mut order = Vec::with_capacity(self.tabs.len());
            for &old_idx in &edited.mru.order {
                if let Some(&new_idx) = tab_map.get(&old_idx)
                    && !order.contains(&new_idx)
                {
                    order.push(new_idx);
                }
            }
            for &saved_idx in &self.mru.order {
                if !order.contains(&saved_idx) {
                    order.push(saved_idx);
                }
            }
            self.mru.order = order;
        }
        self.prune();
        if let Some(&index) = tab_map.get(&edited.active) {
            self.active = index;
            self.record_mru(index);
        } else if saved_no_active {
            if let Some(&first_kept) = tab_map.values().next() {
                self.active = first_kept;
                self.record_mru(first_kept);
            } else {
                self.active = self.tabs.len();
                self.sync_mru();
            }
        } else {
            self.sync_mru();
        }
        tab_map
    }

    fn sync_mru(&mut self) {
        if self.tabs.is_empty() {
            self.mru.order.clear();
            self.mru.cursor = None;
            return;
        }
        let len = self.tabs.len();
        let mut deduped = Vec::with_capacity(len);
        for &idx in &self.mru.order {
            if idx < len && !deduped.contains(&idx) {
                deduped.push(idx);
            }
        }
        for idx in 0..len {
            if !deduped.contains(&idx) {
                deduped.push(idx);
            }
        }
        self.mru.order = deduped;
        if self.mru.cursor.is_some_and(|c| c >= self.mru.order.len()) {
            self.mru.cursor = None;
        }
    }

    fn record_mru(&mut self, index: usize) {
        self.record_pane_mru();
        self.mru.cursor = None;
        if self.tabs.is_empty() {
            self.mru.order.clear();
            return;
        }
        self.sync_mru();
        if index < self.tabs.len() {
            self.mru.order.retain(|&i| i != index);
            self.mru.order.insert(0, index);
        }
    }

    fn record_pane_mru(&mut self) {
        self.mru.pane_cursor = None;
        if let Some(pane) = self.focused() {
            let existing = self.panes();
            self.mru
                .panes
                .retain(|&p| p != pane && existing.contains(&p));
            self.mru.panes.insert(0, pane);
        }
    }

    pub fn mru_scope(&self) -> MruScope {
        self.mru.scope
    }

    pub fn toggle_mru_scope(&mut self) {
        self.mru.scope = match self.mru.scope {
            MruScope::Workspace => MruScope::AllWorkspaces,
            MruScope::AllWorkspaces => MruScope::Workspace,
        };
        self.mru.pane_cursor = None;
    }

    /// Stable leaf IDs survive tab reordering; closed leaves are omitted.
    pub fn pane_mru_order(&self) -> Vec<PaneId> {
        let mut order = Vec::new();
        if self.mru.pane_cursor.is_none() {
            order.extend(self.focused());
        }
        let fallback = self
            .mru_order()
            .into_iter()
            .flat_map(|tab| self.tab_panes(tab));
        for pane in self.mru.panes.iter().copied().chain(fallback) {
            if self.pane_exists(pane) && !order.contains(&pane) {
                order.push(pane);
            }
        }
        order
    }

    pub fn pane_mru_cursor(&self) -> Option<usize> {
        self.mru.pane_cursor
    }

    /// Preview leaf MRU without changing focus or MRU order until commit.
    pub fn cycle_pane_mru_in(&mut self, step: isize, panes: &[PaneId]) {
        let order = self.pane_mru_order();
        let eligible: Vec<_> = order
            .iter()
            .enumerate()
            .filter_map(|(i, p)| panes.contains(p).then_some(i))
            .collect();
        if eligible.is_empty() {
            self.mru.pane_cursor = None;
            return;
        }
        self.mru.panes = order;
        let current = self
            .mru
            .pane_cursor
            .and_then(|i| eligible.iter().position(|&p| p == i))
            .unwrap_or(0);
        let next = (current.cast_signed() + step.rem_euclid(eligible.len().cast_signed()))
            .rem_euclid(eligible.len().cast_signed())
            .cast_unsigned();
        self.mru.pane_cursor = eligible.get(next).copied();
    }

    /// 현재 MRU 순서(0번째가 가장 최근 포커스된 탭 인덱스).
    pub fn mru_order(&self) -> Vec<usize> {
        let len = self.tabs.len();
        let mut out = Vec::with_capacity(len);
        if self.active < len && self.mru.cursor.is_none() {
            out.push(self.active);
        }
        for &idx in &self.mru.order {
            if idx < len && !out.contains(&idx) {
                out.push(idx);
            }
        }
        for idx in 0..len {
            if !out.contains(&idx) {
                out.push(idx);
            }
        }
        out
    }

    /// `Ctrl+Tab` 최근 탭 스위처가 열려 있으면 현재 가리키는 `mru_order` 내 인덱스.
    pub fn mru_cursor(&self) -> Option<usize> {
        self.mru.cursor.or_else(|| {
            let pane = self.mru.panes.get(self.mru.pane_cursor?)?;
            let tab = self.tab_with(*pane)?;
            self.mru_order().iter().position(|&index| index == tab)
        })
    }

    pub fn mru_switching(&self) -> bool {
        self.mru.cursor.is_some() || self.mru.pane_cursor.is_some()
    }

    /// `Ctrl+Tab` / `Ctrl+Shift+Tab`: 최근 사용한 탭 순서(MRU)대로 활성 탭을 옮긴다.
    pub fn cycle_mru(&mut self, step: isize) {
        let tabs: Vec<_> = (0..self.tabs.len()).collect();
        self.cycle_mru_in(step, &tabs);
    }

    /// 지정된 워크스페이스 탭 안에서만 MRU를 순환한다. 커서는 전체 MRU 순서의 위치다.
    pub fn cycle_mru_in(&mut self, step: isize, tabs: &[usize]) {
        if tabs.len() <= 1 {
            self.mru.cursor = None;
            return;
        }
        self.sync_mru();
        if self.mru.cursor.is_none() && self.mru.order.first().copied() != Some(self.active) {
            self.record_mru(self.active);
        }
        let eligible: Vec<_> = self
            .mru
            .order
            .iter()
            .enumerate()
            .filter_map(|(pos, i)| tabs.contains(i).then_some(pos))
            .collect();
        if eligible.is_empty() {
            return;
        }
        let cur = self
            .mru
            .cursor
            .and_then(|cursor| eligible.iter().position(|&pos| pos == cursor))
            .unwrap_or_else(|| {
                eligible
                    .iter()
                    .position(|&pos| self.mru.order[pos] == self.active)
                    .unwrap_or(0)
            });
        let next = (cur.cast_signed() + step)
            .rem_euclid(eligible.len().cast_signed())
            .cast_unsigned();
        let cursor = eligible[next];
        self.mru.cursor = Some(cursor);
    }

    /// `Ctrl` 키를 놓거나 스위처 선택을 확정할 때 현재 활성 탭을 MRU 맨 앞으로 올린다.
    pub fn commit_mru(&mut self) -> bool {
        if let Some(cursor) = self.mru.pane_cursor.take() {
            if let Some(pane) = self.mru.panes.get(cursor).copied()
                && let Some(tab) = self.tab_with(pane)
            {
                self.activate(tab);
                self.focus(pane);
                return true;
            }
            return false;
        }
        if let Some(cursor) = self.mru.cursor.take() {
            self.active = self.mru.order[cursor];
            self.record_mru(self.active);
            true
        } else {
            false
        }
    }

    /// 미리보기 취소는 활성 탭과 MRU 순서를 바꾸지 않는다.
    pub fn cancel_mru(&mut self) {
        self.mru.pane_cursor = None;
        self.mru.cursor = None;
    }

    /// 새 탭은 탭 줄 맨 끝에 연다. 명시적인 포크 위치는 `new_tab_after`를 쓴다.
    pub fn new_tab(&mut self) {
        self.new_tab_after(self.tabs.len().saturating_sub(1));
    }

    /// `index` 탭 바로 오른쪽(`index + 1`)에 새 탭을 만들고 활성화한다(OWE-736).
    pub fn new_tab_after(&mut self, index: usize) {
        let launch = self.inherited_launch();
        let host = self.focused().map(|p| self.host(p).clone());
        let pane = self.alloc_pane();
        let insert_at = index.saturating_add(1).min(self.tabs.len());
        self.tabs.insert(insert_at, Tab::single(pane));
        if let Some(launch) = launch {
            self.launches.insert(pane, launch);
        }
        if let Some(host) = host
            && !host.is_local()
        {
            self.hosts.insert(pane, host);
        }
        // OWE-734 MRU는 탭 인덱스를 담으므로 삽입 위치 뒤 인덱스를 민다.
        for idx in &mut self.mru.order {
            if *idx >= insert_at {
                *idx += 1;
            }
        }
        self.active = insert_at;
        self.record_mru(insert_at);
    }

    /// 탭을 닫는다. 마지막 탭도 닫혀 탭이 없는 빈 상태가 될 수 있다(Orca 패리티).
    pub fn close_tab(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        self.tabs.remove(index);
        self.mru.order.retain_mut(|i| {
            if *i == index {
                false
            } else {
                if *i > index {
                    *i -= 1;
                }
                true
            }
        });
        self.mru.cursor = None;
        if self.tabs.is_empty() {
            self.active = 0;
        } else if self.active > index || self.active == self.tabs.len() {
            self.active -= 1;
        }
        self.prune();
        self.record_mru(self.active);
    }

    fn retain_tabs(&mut self, prefer_active: usize, keep: impl Fn(usize, &Tab) -> bool) {
        let mut new_tabs = Vec::with_capacity(self.tabs.len());
        let mut old_to_new = vec![None; self.tabs.len()];
        for (i, tab) in self.tabs.drain(..).enumerate() {
            if keep(i, &tab) {
                old_to_new[i] = Some(new_tabs.len());
                new_tabs.push(tab);
            }
        }
        self.tabs = new_tabs;
        self.mru.order = self
            .mru
            .order
            .iter()
            .filter_map(|&old| old_to_new.get(old).copied().flatten())
            .collect();
        self.mru.cursor = None;
        if self.tabs.is_empty() {
            self.active = 0;
        } else if let Some(mapped) = old_to_new.get(prefer_active).copied().flatten() {
            self.active = mapped;
        } else if let Some(mapped) = old_to_new.get(self.active).copied().flatten() {
            self.active = mapped;
        } else if let Some(&mru_first) = self.mru.order.first() {
            self.active = mru_first;
        } else {
            self.active = self.tabs.len() - 1;
        }
        self.prune();
        self.record_mru(self.active);
    }

    /// 지정한 탭을 제외한 나머지 비고정 탭을 모두 닫는다(핀 고정 탭은 유지).
    pub fn close_other_tabs(&mut self, keep_index: usize) {
        if keep_index >= self.tabs.len() {
            return;
        }
        self.retain_tabs(keep_index, |i, tab| i == keep_index || tab.pinned);
    }

    /// 지정한 탭의 오른쪽에 있는 비고정 탭을 모두 닫는다(핀 고정 탭은 유지).
    pub fn close_tabs_to_right(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        let prefer = if self.active <= index {
            self.active
        } else {
            index
        };
        self.retain_tabs(prefer, |i, tab| i <= index || tab.pinned);
    }

    /// OWE-870: 지정한 탭의 왼쪽에 있는 비고정 탭을 모두 닫는다(핀 고정 탭은 유지).
    pub fn close_tabs_to_left(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        let prefer = if self.active >= index {
            self.active
        } else {
            index
        };
        self.retain_tabs(prefer, |i, tab| i >= index || tab.pinned);
    }

    /// 비고정 에디터(파일) 탭을 모두 닫는다(핀 고정 탭과 터미널 탭은 유지).
    pub fn close_all_editor_tabs(&mut self) {
        let editor_flags: Vec<bool> = (0..self.tabs.len())
            .map(|i| self.is_editor_tab(i))
            .collect();
        let active = self.active;
        self.retain_tabs(active, |i, tab| !editor_flags[i] || tab.pinned);
    }

    /// 탭을 최종 위치 `to`로 옮긴다. 활성 탭·세션·분할 포커스는 그대로 보존한다.
    pub fn reorder_tab(&mut self, from: usize, to: usize) {
        if from >= self.tabs.len() || to >= self.tabs.len() || from == to {
            return;
        }
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        let remap = |idx: usize| -> usize {
            if idx == from {
                to
            } else if from < idx && idx <= to {
                idx - 1
            } else if to <= idx && idx < from {
                idx + 1
            } else {
                idx
            }
        };
        self.active = remap(self.active);
        for idx in &mut self.mru.order {
            *idx = remap(*idx);
        }
        self.mru.cursor = None;
        self.sync_mru();
    }

    pub fn activate(&mut self, index: usize) {
        if index < self.tabs.len() {
            self.active = index;
            self.record_mru(index);
        }
    }

    /// `step`만큼 탭을 순환 이동한다(1 = 다음, -1 = 이전).
    pub fn cycle(&mut self, step: isize) {
        if self.tabs.is_empty() {
            return;
        }
        let len = self.tabs.len().cast_signed();
        self.active = (self.active.cast_signed() + step)
            .rem_euclid(len)
            .cast_unsigned();
        self.record_mru(self.active);
    }

    /// 활성 탭의 포커스 칸을 반으로 나누고 새 칸에 포커스한다. 모든 탭이 닫혀 있으면 첫 탭을 만든다(OWE-869).
    pub fn split(&mut self, axis: Axis) {
        let Some(focused) = self.focused() else {
            self.new_tab();
            return;
        };
        if self.tabs[self.active]
            .root
            .leaf_depth(focused)
            .is_none_or(|depth| depth >= MAX_SPLIT_DEPTH)
        {
            return;
        }
        let launch = self.inherited_launch();
        let host = self.host(focused).clone();
        let new = self.alloc_pane();
        let tab = &mut self.tabs[self.active];
        let target = tab.focused;
        if tab.root.replace_leaf(target, &mut |old| PaneTree::Split {
            axis,
            ratio: 0.5,
            first: Box::new(PaneTree::Leaf(old)),
            second: Box::new(PaneTree::Leaf(new)),
        }) {
            tab.focused = new;
            if let Some(launch) = launch {
                self.launches.insert(new, launch);
            }
            if !host.is_local() {
                self.hosts.insert(new, host);
            }
            let active = self.active;
            self.zoomed.retain(|p| !self.tabs[active].root.contains(*p));
            self.record_pane_mru();
        }
    }

    /// 활성 탭의 포커스 칸을 닫는다. 탭의 마지막 칸이면 탭을 닫는다.
    pub fn close_pane(&mut self) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        match tab.root.remove_leaf(tab.focused) {
            Some(next) => tab.focused = next,
            None => self.close_tab(self.active),
        }
        self.prune();
        self.record_pane_mru();
    }

    pub fn focus(&mut self, pane: PaneId) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        if tab.root.contains(pane) {
            tab.focused = pane;
            self.record_pane_mru();
        }
    }

    /// Focuses `pane` within the active tab and, when the tab is currently zoomed, transfers
    /// zoom to `pane` so keyboard pane navigation stays zoomed on the newly focused pane.
    fn focus_transferring_zoom(&mut self, pane: PaneId) {
        let was_zoomed = self.zoomed_pane().is_some();
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        let mut leaves = Vec::new();
        tab.root.leaves(&mut leaves);
        if leaves.contains(&pane) {
            tab.focused = pane;
            if was_zoomed && leaves.len() > 1 {
                self.zoomed.retain(|p| !leaves.contains(p));
                self.zoomed.push(pane);
            }
            self.record_pane_mru();
        }
    }

    /// 활성 탭 안에서 분할 칸 포커스를 `step`만큼 순환 이동한다(1 = 다음 칸, -1 = 이전 칸, MK-110).
    pub fn cycle_pane(&mut self, step: isize) {
        let leaves = self.visible();
        if leaves.len() <= 1 {
            return;
        }
        let cur = leaves
            .iter()
            .position(|&p| p == self.tabs[self.active].focused)
            .unwrap_or(0);
        let len = leaves.len().cast_signed();
        let next = (cur.cast_signed() + step).rem_euclid(len).cast_unsigned();
        self.focus_transferring_zoom(leaves[next]);
    }

    /// OWE-871: 활성 탭 안에서 `dir` 쪽에 가장 가까운 칸으로 포커스를 옮긴다.
    /// 칸 배치는 분할 트리의 비율로 0~1 정사각형에 펼쳐 중심점으로 견준다.
    /// 같은 쪽에 칸이 없으면 그대로 둔다.
    pub fn focus_direction(&mut self, dir: Direction) {
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let mut rects = Vec::new();
        Self::leaf_rects(&tab.root, [0., 0., 1., 1.], &mut rects);
        let cur = rects
            .iter()
            .find(|(p, _)| *p == tab.focused)
            .map(|(_, r)| center(*r));
        let Some((cur_x, cur_y)) = cur else {
            return;
        };
        let mut best: Option<(PaneId, f32)> = None;
        for (pane, rect) in &rects {
            if *pane == tab.focused {
                continue;
            }
            let (cand_x, cand_y) = center(*rect);
            let (primary, perp) = match dir {
                Direction::Left => (cur_x - cand_x, (cur_y - cand_y).abs()),
                Direction::Right => (cand_x - cur_x, (cur_y - cand_y).abs()),
                Direction::Up => (cur_y - cand_y, (cur_x - cand_x).abs()),
                Direction::Down => (cand_y - cur_y, (cur_x - cand_x).abs()),
            };
            if primary <= f32::EPSILON {
                continue;
            }
            let score = primary + perp * 2.;
            if best.is_none_or(|(_, s)| score < s) {
                best = Some((*pane, score));
            }
        }
        if let Some((pane, _)) = best {
            self.focus_transferring_zoom(pane);
        }
    }

    /// 분할 트리를 0~1 정사각형에 펼쳐 잎마다 `[x, y, w, h]`를 모은다.
    fn leaf_rects(node: &PaneTree, rect: [f32; 4], out: &mut Vec<(PaneId, [f32; 4])>) {
        match node {
            PaneTree::Leaf(id) => out.push((*id, rect)),
            PaneTree::Split {
                axis,
                ratio,
                first,
                second,
            } => {
                let [left, top, width, height] = rect;
                let clamped = ratio.clamp(0., 1.);
                let (first_rect, second_rect) = match axis {
                    Axis::Horizontal => (
                        [left, top, width * clamped, height],
                        [left + width * clamped, top, width * (1. - clamped), height],
                    ),
                    Axis::Vertical => (
                        [left, top, width, height * clamped],
                        [left, top + height * clamped, width, height * (1. - clamped)],
                    ),
                };
                Self::leaf_rects(first, first_rect, out);
                Self::leaf_rects(second, second_rect, out);
            }
        }
    }

    /// 활성 탭에서 `path`의 분할 비율을 바꾼다. 범위 밖 값은 무시한다.
    pub fn set_ratio(&mut self, path: &[Branch], value: f32) {
        if !(value > 0.0 && value < 1.0) {
            return;
        }
        if let Some(PaneTree::Split { ratio, .. }) = self
            .tabs
            .get_mut(self.active)
            .and_then(|t| t.root.node_mut(path))
        {
            *ratio = value;
        }
    }

    /// Moves the nearest ancestor split divider of the focused pane along `dir`'s axis.
    /// When `surface_size` (`[width, height]` in logical pixels) is provided, moves by
    /// `step_px` respecting `MIN_PANE_PX` bounds; otherwise moves by `DEFAULT_RESIZE_RATIO_STEP`
    /// clamped to `0.1..=0.9`. Returns `true` if a split ratio changed.
    pub fn resize_focused_pane(
        &mut self,
        dir: Direction,
        step_px: f32,
        surface_size: Option<[f32; 2]>,
    ) -> bool {
        if self.zoomed_pane().is_some() {
            return false;
        }
        let Some(tab) = self.tabs.get(self.active) else {
            return false;
        };
        let focused = tab.focused;
        let target_axis = match dir {
            Direction::Left | Direction::Right => Axis::Horizontal,
            Direction::Up | Direction::Down => Axis::Vertical,
        };
        let sign: f32 = match dir {
            Direction::Left | Direction::Up => -1.0,
            Direction::Right | Direction::Down => 1.0,
        };
        let mut full_path = Vec::new();
        if !tab.root.path_to(focused, &mut full_path) || full_path.is_empty() {
            return false;
        }

        // Walk from root along `full_path`, tracking container width/height and recording
        // the deepest (nearest) split matching `target_axis`.
        let mut node = &tab.root;
        let mut span = surface_size.map(|[w, h]| [w.max(0.0), h.max(0.0)]);
        let mut matched: Option<(usize, f32, Option<f32>)> = None;
        for (depth, &branch) in full_path.iter().enumerate() {
            let PaneTree::Split {
                axis,
                ratio,
                first,
                second,
            } = node
            else {
                break;
            };
            if *axis == target_axis {
                let axis_span = span.map(|[w, h]| match target_axis {
                    Axis::Horizontal => w,
                    Axis::Vertical => h,
                });
                matched = Some((depth, *ratio, axis_span));
            }
            if let Some([w, h]) = span {
                let factor = match branch {
                    Branch::First => *ratio,
                    Branch::Second => 1.0 - *ratio,
                };
                span = Some(match axis {
                    Axis::Horizontal => [w * factor, h],
                    Axis::Vertical => [w, h * factor],
                });
            }
            node = match branch {
                Branch::First => first,
                Branch::Second => second,
            };
        }

        let Some((depth, old_ratio, axis_span)) = matched else {
            return false;
        };
        let next_ratio = match axis_span {
            Some(total) if total.is_finite() && total > 2.0 * MIN_PANE_PX => {
                let delta = if step_px.is_finite() && step_px > 0.0 {
                    step_px
                } else {
                    KEYBOARD_RESIZE_STEP_PX
                };
                drag_ratio(old_ratio * total + sign * delta, 0.0, total)
            }
            _ => (old_ratio + sign * DEFAULT_RESIZE_RATIO_STEP).clamp(0.1, 0.9),
        };
        if (next_ratio - old_ratio).abs() <= f32::EPSILON {
            return false;
        }
        self.set_ratio(&full_path[..depth], next_ratio);
        true
    }

    fn tail(&self) -> LayoutTail {
        LayoutTail {
            window_bounds: self.window_bounds,
            sidebar_collapsed: self.sidebar_collapsed,
            panel_collapsed: self.panel_collapsed,
            panel_tab: self.panel_tab,
            file_states: self.file_states.clone(),
            respawn_cwds: self.respawn_cwds.clone(),
            last_seen_unix_ns: self.last_seen_unix_ns,
        }
    }

    fn apply_tail(&mut self, tail: LayoutTail) {
        self.window_bounds = tail.window_bounds;
        self.sidebar_collapsed = tail.sidebar_collapsed;
        self.panel_collapsed = tail.panel_collapsed;
        self.panel_tab = tail.panel_tab;
        self.file_states = tail.file_states;
        self.respawn_cwds = tail.respawn_cwds;
        self.last_seen_unix_ns = tail.last_seen_unix_ns;
    }

    fn is_valid(&self) -> bool {
        let widths_ok = [self.sidebar_width, self.panel_width]
            .iter()
            .all(|w| w.is_finite() && *w >= 0.0);
        let mut seen = Vec::new();
        let tabs_ok = self.tabs.iter().all(|tab| {
            let start = seen.len();
            tab.root.leaves(&mut seen);
            tab.root.within_depth_and_valid_ratios() && seen[start..].contains(&tab.focused)
        });
        let ids_ok = seen.iter().all(|id| id.0 < self.next_pane) && {
            let mut sorted: Vec<u32> = seen.iter().map(|id| id.0).collect();
            sorted.sort_unstable();
            sorted.windows(2).all(|w| w[0] != w[1])
        };
        let sessions_ok = self.sessions.keys().all(|p| seen.contains(p));
        self.active <= self.tabs.len()
            && widths_ok
            && tabs_ok
            && ids_ok
            && sessions_ok
            && self.launches.keys().all(|p| seen.contains(p))
            && self
                .hosts
                .iter()
                .all(|(p, h)| seen.contains(p) && !h.is_local())
            && self.window_bounds.is_none_or(SavedWindowBounds::is_valid)
            && self.file_states.keys().all(|p| self.files.contains_key(p))
            && self.respawn_cwds.keys().all(|p| seen.contains(p))
            && self
                .chat_views
                .keys()
                .all(|p| seen.contains(p) && !self.files.contains_key(p))
            && self.group_panes.keys().all(|p| {
                seen.contains(p) && !self.files.contains_key(p) && !self.sessions.contains_key(p)
            })
            && self.pane_titles.keys().all(|p| seen.contains(p))
    }

    /// 손상 백업(`.corrupt`)을 만들지 않고 저장 파일에서 창 위치·크기만 미리 읽는다.
    #[must_use]
    pub fn peek_window_bounds(path: &Path) -> Option<SavedWindowBounds> {
        let mut bytes = Vec::new();
        fs::File::open(path)
            .ok()?
            .take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        Self::decode(&bytes).ok()?.window_bounds
    }

    /// 저장 파일을 읽는다. 손상·미지원 버전은 덮어쓰지 않도록 `.corrupt`로 보존한 뒤 오류를 돌려준다.
    pub fn load(path: &Path) -> io::Result<Self> {
        let mut bytes = Vec::new();
        fs::File::open(path)?
            .take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)?;
        let result = Self::decode(&bytes);
        if result
            .as_ref()
            .is_err_and(|e| e.kind() == io::ErrorKind::InvalidData)
        {
            preserve_corrupt(path)?;
        }
        result
    }

    fn decode(bytes: &[u8]) -> io::Result<Self> {
        let invalid = |msg: &str| io::Error::new(io::ErrorKind::InvalidData, msg.to_owned());
        if u64::try_from(bytes.len()).map_or(true, |n| n > MAX_FILE_BYTES) {
            return Err(invalid("layout file too large"));
        }
        let Some((&version, body)) = bytes.split_first() else {
            return Err(invalid("empty layout file"));
        };
        // 뒤에 추가된 map 필드(v3 launches, v4 files)는 빈 map(postcard 길이 0)으로 채운다.
        let missing = match version {
            2 => 2,
            3 => 1,
            4 | 5 | 6 | FORMAT_VERSION => 0,
            _ => return Err(invalid("unknown layout format version")),
        };
        let mut migrated;
        let body = if missing > 0 {
            migrated = body.to_vec();
            migrated.extend(std::iter::repeat_n(0, missing));
            migrated.as_slice()
        } else {
            body
        };
        let mut layout = match version {
            FORMAT_VERSION => {
                let (mut l, rest) =
                    postcard::take_from_bytes::<Self>(body).map_err(|e| invalid(&e.to_string()))?;
                if !rest.is_empty() {
                    let (hosts, rest) = postcard::take_from_bytes::<BTreeMap<PaneId, HostId>>(rest)
                        .map_err(|e| invalid(&e.to_string()))?;
                    l.hosts = hosts;
                    if !rest.is_empty() {
                        // 7-필드 꼬리가 아니면 6-필드(`last_seen` 이전), 그다음 중간 커밋의 5-필드 꼬리로 읽는다.
                        let tail_and_focus = postcard::take_from_bytes::<LayoutTail>(rest);
                        if let Ok((_, focus_bytes)) = &tail_and_focus
                            && let Ok((focus, preferences)) =
                                postcard::take_from_bytes::<FocusTail>(focus_bytes)
                        {
                            // A bad optional preference must not discard live tabs or sessions.
                            let mut rest_prefs = preferences;
                            if let Some(bytes) = rest_prefs.strip_prefix(CHAT_VIEWS_TAG)
                                && let Ok((views, next)) =
                                    postcard::take_from_bytes::<BTreeMap<PaneId, bool>>(bytes)
                            {
                                l.chat_views = views
                                    .into_iter()
                                    .filter(|(pane, _)| {
                                        l.pane_exists(*pane) && !l.files.contains_key(pane)
                                    })
                                    .collect();
                                rest_prefs = next;
                            }
                            if let Some(bytes) = rest_prefs.strip_prefix(GROUP_PANES_TAG)
                                && let Ok((groups, next)) = postcard::take_from_bytes::<
                                    BTreeMap<PaneId, GroupPaneTarget>,
                                >(bytes)
                            {
                                l.group_panes = groups
                                    .into_iter()
                                    .filter(|(pane, _)| {
                                        l.pane_exists(*pane)
                                            && !l.files.contains_key(pane)
                                            && !l.sessions.contains_key(pane)
                                    })
                                    .collect();
                                rest_prefs = next;
                            }
                            if let Some(bytes) = rest_prefs.strip_prefix(PANE_TITLES_TAG)
                                && let Ok((titles, _)) =
                                    postcard::take_from_bytes::<BTreeMap<PaneId, String>>(bytes)
                            {
                                l.pane_titles = titles
                                    .into_iter()
                                    .filter_map(|(pane, title)| {
                                        if !l.pane_exists(pane) {
                                            return None;
                                        }
                                        let cleaned: String = title
                                            .trim()
                                            .chars()
                                            .filter(|c| !c.is_control())
                                            .take(128)
                                            .collect();
                                        (!cleaned.is_empty()).then_some((pane, cleaned))
                                    })
                                    .collect();
                            }
                            l.mru.order = focus.order;
                            // 불일치하는 선택 상태 때문에 세션 레이아웃을 버리지 않는다.
                            for tab in &l.tabs {
                                if let Some(pane) =
                                    focus.zoomed.iter().copied().find(|p| tab.root.contains(*p))
                                {
                                    let mut leaves = Vec::new();
                                    tab.root.leaves(&mut leaves);
                                    if leaves.len() > 1 {
                                        l.zoomed.push(pane);
                                    }
                                }
                            }
                        }
                        let tail = tail_and_focus
                            .map(|(tail, _)| tail)
                            .or_else(|_| postcard::from_bytes::<TailV6>(rest).map(LayoutTail::from))
                            .or_else(|_| {
                                postcard::from_bytes::<LegacyTail>(rest).map(LayoutTail::from)
                            })
                            .map_err(|e| invalid(&e.to_string()))?;
                        l.apply_tail(tail);
                    }
                }
                Ok(l)
            }
            // v6: 탭 핀·색상은 있고 OWE-870 `custom_title`은 없음.
            6 => postcard::from_bytes::<LegacyLayoutV6>(body).map(Self::from),
            5 => postcard::from_bytes::<LegacyLayout<Create>>(body).map(Self::from),
            _ => postcard::from_bytes::<LegacyLayout<LegacyCreate>>(body).map(Self::from),
        }
        .map_err(|e: postcard::Error| invalid(&e.to_string()))?;
        if !layout.is_valid() {
            return Err(invalid("layout violates invariants"));
        }
        layout.record_mru(layout.active);
        Ok(layout)
    }

    /// 임시 파일(0600)에 쓰고 fsync한 뒤 rename한다. 중간에 죽어도 이전 파일이나 새 파일 중 하나가 남는다.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let mut body = postcard::to_stdvec(self).map_err(io::Error::other)?;
        let tail = self.tail();
        let focus = (self.tabs.len() > 1
            || !self.zoomed.is_empty()
            || !self.chat_views.is_empty()
            || !self.group_panes.is_empty()
            || !self.pane_titles.is_empty())
        .then(|| FocusTail {
            order: self.mru_order(),
            zoomed: self.zoomed.clone(),
        });
        if !self.hosts.is_empty() || tail != LayoutTail::default() || focus.is_some() {
            body.extend(postcard::to_stdvec(&self.hosts).map_err(io::Error::other)?);
            if tail != LayoutTail::default() || focus.is_some() {
                body.extend(postcard::to_stdvec(&tail).map_err(io::Error::other)?);
                if let Some(focus) = focus {
                    body.extend(postcard::to_stdvec(&focus).map_err(io::Error::other)?);
                    if !self.chat_views.is_empty() {
                        body.extend(CHAT_VIEWS_TAG);
                        body.extend(
                            postcard::to_stdvec(&self.chat_views).map_err(io::Error::other)?,
                        );
                    }
                    if !self.group_panes.is_empty() {
                        body.extend(GROUP_PANES_TAG);
                        body.extend(
                            postcard::to_stdvec(&self.group_panes).map_err(io::Error::other)?,
                        );
                    }
                    if !self.pane_titles.is_empty() {
                        body.extend(PANE_TITLES_TAG);
                        body.extend(
                            postcard::to_stdvec(&self.pane_titles).map_err(io::Error::other)?,
                        );
                    }
                }
            }
        }
        if u64::try_from(body.len()).map_or(true, |n| n >= MAX_FILE_BYTES) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "layout file too large",
            ));
        }
        if let Some(dir) = path.parent() {
            DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        }
        let tmp = path.with_extension("tmp");
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(&[FORMAT_VERSION])?;
        file.write_all(&body)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)?;
        sync_parent(path)
    }
}

/// 기존 백업을 교체하지 않는 hard link로 원본 바이트를 먼저 확보한다.
/// 보존 실패 시 원본 경로는 남고 호출자는 저장을 중단한다.
pub(crate) fn preserve_corrupt(path: &Path) -> io::Result<()> {
    let mut suffix = 0u32;
    loop {
        let backup = path.with_extension(if suffix == 0 {
            "corrupt".to_owned()
        } else {
            format!("{suffix}.corrupt")
        });
        match fs::hard_link(path, &backup) {
            Ok(()) => {
                sync_parent(path)?;
                fs::remove_file(path)?;
                return sync_parent(path);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                suffix = suffix
                    .checked_add(1)
                    .ok_or_else(|| io::Error::other("too many corrupt layout backups"))?;
            }
            Err(e) => return Err(e),
        }
    }
}

/// 이름 바꾸기·삭제를 디스크에 남기려고 부모 디렉터리를 fsync한다. Windows는 디렉터리를 `File::open`으로
/// 열 수 없어(os error 5, OWE-835 실측) 건너뛴다. 모든 호출처(레이아웃·사이드바·편집기 저장)가 이 함수를 지난다.
pub(crate) fn sync_parent(path: &Path) -> io::Result<()> {
    if cfg!(not(unix)) {
        return Ok(());
    }
    fs::File::open(
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )?
    .sync_all()
}

/// 레이아웃 파일 경로: [`krill_proto::daemon::state_dir`] 아래.
pub fn default_path() -> Option<PathBuf> {
    krill_proto::daemon::state_dir().map(|d| d.join(FILE_NAME))
}

/// 드래그 위치를 분할 비율로 바꾼다. 양쪽 칸이 `MIN_PANE_PX`보다 작아지지 않게 자른다.
pub fn drag_ratio(pos: f32, start: f32, len: f32) -> f32 {
    if len.is_nan() || len <= 2.0 * MIN_PANE_PX {
        return 0.5;
    }
    let min = MIN_PANE_PX / len;
    ((pos - start) / len).clamp(min, 1.0 - min)
}

/// 옆 열 너비를 자른다. 최소 `MIN_PANE_PX`, 가운데 열도 `MIN_PANE_PX` 이상 남긴다.
pub fn clamp_column(width: f32, total: f32, other: f32) -> f32 {
    let max = (total - other - MIN_PANE_PX).max(MIN_PANE_PX);
    width.clamp(MIN_PANE_PX, max)
}

fn remap_pane_map<V>(
    map: BTreeMap<PaneId, V>,
    ids: &BTreeMap<PaneId, PaneId>,
) -> BTreeMap<PaneId, V> {
    map.into_iter()
        .filter_map(|(old, value)| ids.get(&old).map(|&new| (new, value)))
        .collect()
}

#[cfg(test)]
#[cfg(unix)]
mod tests;

#[cfg(test)]
mod leaf_mru_tests {
    use super::*;

    #[test]
    fn layout_leaf_mru_previews_commits_and_prunes() {
        let mut layout = Layout::default();
        let first = layout.focused();
        layout.split(Axis::Horizontal);
        let second = layout.focused();
        layout.new_tab();
        let third = layout.focused();
        let order = layout.pane_mru_order();
        assert_eq!(
            order,
            [third, second, first]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
        );
        layout.cycle_pane_mru_in(1, &order);
        assert_eq!(layout.focused(), third);
        assert!(layout.commit_mru());
        assert_eq!(layout.focused(), second);
        layout.cycle_pane_mru_in(1, &order);
        layout.cancel_mru();
        assert_eq!(layout.focused(), second);
        layout.close_pane();
        assert!(!layout.pane_mru_order().iter().any(|p| Some(*p) == second));
    }

    #[test]
    fn layout_leaf_mru_scope_reverse_and_reorder() {
        let mut layout = Layout::default();
        layout.split(Axis::Horizontal);
        let local = layout.visible();
        layout.new_tab();
        layout.activate(0);
        layout.cycle_pane_mru_in(-1, &local);
        assert!(layout.commit_mru());
        assert_eq!(layout.focused(), local.first().copied());
        layout.toggle_mru_scope();
        assert_eq!(layout.mru_scope(), MruScope::AllWorkspaces);
        let before = layout.pane_mru_order();
        layout.reorder_tab(0, 1);
        assert_eq!(layout.pane_mru_order(), before);
        layout.toggle_mru_scope();
        assert_eq!(layout.mru_scope(), MruScope::Workspace);
    }

    #[test]
    fn startup_merge_preserves_early_pane_identity_across_platforms() {
        let mut saved = Layout::default();
        saved.set_session(PaneId(0), SessionId(11));
        let saved_file_pane = saved.open_file(PathBuf::from("saved.md"));
        let baseline = Layout::default();
        let mut edited = baseline.clone();
        let file_pane = edited.open_file(PathBuf::from("README.md"));
        assert_eq!(file_pane, saved_file_pane);

        let mut merged = saved;
        let map = merged.absorb_startup_edits(&baseline, &edited, &BTreeSet::from([file_pane]));
        assert!(merged.is_valid());
        assert_eq!(map.get(&1).copied(), Some(2));
        assert_eq!(merged.file(file_pane), Some(Path::new("README.md")));
        let restored = merged.tab_panes(0)[0];
        let restored_file = merged.tab_panes(1)[0];
        assert_ne!(restored, file_pane);
        assert_ne!(restored_file, file_pane);
        assert_eq!(merged.session(restored), Some(SessionId(11)));
        assert_eq!(merged.file(restored_file), Some(Path::new("saved.md")));
    }

    #[test]
    fn group_pane_binding_roundtrips_and_cleans_conflicts() {
        let dir = std::env::temp_dir().join(format!("krill-layout-grp-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        let path = dir.join(FILE_NAME);
        let mut layout = Layout::default();
        layout.new_tab();
        let grp_pane = layout.focused().unwrap();
        layout.set_session(grp_pane, SessionId(5));
        layout.set_group_pane(
            grp_pane,
            Some(GroupPaneTarget {
                group_id: "grp-triage".to_owned(),
                thread_id: Some("thr-1".to_owned()),
            }),
        );
        assert!(layout.session(grp_pane).is_none());
        assert!(layout.is_valid());
        layout.save(&path).unwrap();

        let reloaded = Layout::load(&path).unwrap();
        assert_eq!(
            reloaded.group_pane(grp_pane),
            Some(&GroupPaneTarget {
                group_id: "grp-triage".to_owned(),
                thread_id: Some("thr-1".to_owned()),
            })
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn startup_merge_preserves_and_remaps_chat_views_and_group_panes() {
        let mut saved = Layout::default();
        saved.set_session(PaneId(0), SessionId(11));
        saved.set_chat_view(PaneId(0), true);
        saved.new_tab();
        let saved_group_pane = saved.focused().unwrap();
        saved.set_group_pane(
            saved_group_pane,
            Some(GroupPaneTarget {
                group_id: "grp-saved".to_owned(),
                thread_id: Some("thr-saved".to_owned()),
            }),
        );

        let baseline = Layout::default();
        let mut edited = baseline.clone();
        edited.set_chat_view(PaneId(0), false);
        edited.new_tab();
        let startup_group_pane = edited.focused().unwrap();
        edited.set_group_pane(
            startup_group_pane,
            Some(GroupPaneTarget {
                group_id: "grp-startup".to_owned(),
                thread_id: None,
            }),
        );

        let mut merged = saved;
        let map = merged.absorb_startup_edits(&baseline, &edited, &BTreeSet::new());
        assert!(merged.is_valid());
        assert_eq!(map.get(&0).copied(), Some(2));
        assert_eq!(map.get(&1).copied(), Some(3));
        assert_eq!(merged.chat_view(PaneId(0)), Some(false));
        assert_eq!(
            merged.group_pane(startup_group_pane),
            Some(&GroupPaneTarget {
                group_id: "grp-startup".to_owned(),
                thread_id: None,
            })
        );
        let remapped_saved_chat = merged.tab_panes(0)[0];
        let remapped_saved_group = merged.tab_panes(1)[0];
        assert_eq!(merged.chat_view(remapped_saved_chat), Some(true));
        assert_eq!(
            merged.group_pane(remapped_saved_group),
            Some(&GroupPaneTarget {
                group_id: "grp-saved".to_owned(),
                thread_id: Some("thr-saved".to_owned()),
            })
        );
    }

    #[test]
    fn replacing_file_preview_or_pane_clears_stale_file_state() {
        let mut layout = Layout::default();
        let p_a = layout.open_file_preview(PathBuf::from("a.md"));
        let state = SavedFileState {
            line: 12,
            column: 4,
            preview: true,
        };
        assert!(layout.set_file_state(p_a, state));
        assert_eq!(layout.file_state(p_a), Some(state));

        let p_b = layout.open_file_preview(PathBuf::from("b.md"));
        assert_eq!(p_b, p_a);
        assert_eq!(layout.file_state(p_b), None);
        assert!(layout.is_valid());

        assert!(layout.set_file_state(p_b, state));
        assert_eq!(
            layout.open_file_in_pane(p_b, HostId::Local, PathBuf::from("c.md")),
            Some(p_b)
        );
        assert_eq!(layout.file_state(p_b), None);
        assert!(layout.is_valid());

        assert!(layout.set_file_state(p_b, state));
        layout.set_group_pane(
            p_b,
            Some(GroupPaneTarget {
                group_id: "grp-1".to_owned(),
                thread_id: None,
            }),
        );
        assert_eq!(layout.file_state(p_b), None);
        assert!(layout.is_valid());
    }

    #[test]
    fn split_caps_depth_at_max_split_depth_and_validation_rejects_deeper_trees() {
        let mut layout = Layout::default();
        for _ in 0..(MAX_SPLIT_DEPTH + 4) {
            layout.split(Axis::Horizontal);
        }
        assert_eq!(
            layout.visible().len(),
            MAX_SPLIT_DEPTH + 1,
            "splitting repeatedly must stop once leaf reaches MAX_SPLIT_DEPTH={MAX_SPLIT_DEPTH}"
        );
        assert!(layout.is_valid());

        // Construct a deeper tree than MAX_SPLIT_DEPTH iteratively and verify validation rejects it
        // cleanly without relying on unbounded recursion.
        let mut deep = PaneTree::Leaf(PaneId(0));
        let limit = MAX_SPLIT_DEPTH + 8;
        for next_id in 1..=limit {
            let leaf = PaneId(u32::try_from(next_id).unwrap());
            deep = PaneTree::Split {
                axis: Axis::Vertical,
                ratio: 0.5,
                first: Box::new(deep),
                second: Box::new(PaneTree::Leaf(leaf)),
            };
        }
        assert!(!deep.within_depth_and_valid_ratios());
        let mut malformed = Layout::default();
        malformed.tabs[0].root = deep;
        malformed.tabs[0].focused = PaneId(0);
        malformed.next_pane = u32::try_from(limit + 1).unwrap();
        assert!(!malformed.is_valid());
    }
}

#[cfg(test)]
mod view_tests;
