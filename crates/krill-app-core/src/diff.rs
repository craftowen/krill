//! 오른쪽 패널: 파일 탐색기(`⌘⇧E`, MK-178)·워크스페이스 검색(`⌘⇧F`, MK-179)·에이전트 대화 기록 탭(OWE-578).
//!
//! - 모듈 이름은 2026-12-07에 없앤 변경 사항(diff) 탭에서 왔다. 그때 변경 사항·diff·스테이징·커밋과
//!   PR·CI(Checks) 탭을 함께 없앴다. 레이아웃 파일에 남은 옛 탭 값은 [`PanelTab`]이 파일 탭으로 읽는다.
//! - 전송이 없는 원격 작업공간이면 같은 경로의 로컬 저장소를 읽지 않는다(APP-F01·F05).
//! - UI 배치 참고: `.ref/orca/src/renderer/src/components/right-sidebar/`
//!   (Copyright (c) 2026 Lovecast Inc., MIT License, `.ref/orca/LICENSE`).

use std::path::{Path, PathBuf};
use std::process::Child;

use gpui::{Context, Entity, EventEmitter, FontWeight, Window, div, prelude::*, px};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{Icon, IconName, Sizable as _};

use crate::hosts::{HostId, HostTarget};

mod explorer;
pub use explorer::{DirEntry, EditKind, Explorer, TreeRow};
pub mod search;
pub use search::{
    DEFAULT_MAX_RESULTS, SearchFileResult, SearchMatch, SearchOptions, SearchResult, SearchRow,
    WorkspaceSearch, fit_highlighted_preview_for_cols, glob_matches_path, max_cols_for_row_width,
    parse_glob_patterns, search_worktree, search_worktree_fallback, split_highlighted_preview,
};

pub use crate::i18n::catalog::diff as text;

/// 패널 상단 접기 버튼을 눌렀을 때 셸에 알리는 이벤트(`⌥⌘B`와 동일 동작).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToggleCollapse;

/// 파일 행 더블클릭·메뉴의 '에디터로 열기'(MK-119). 셸이 가운데 영역에 파일 탭으로 연다.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenFile(pub PathBuf);

/// 검색 결과 행 클릭 시 중앙 에디터로 파일을 열고 1-based `(line, column)`으로 커서를 이동시키는 이벤트(OWE-733).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenFileAt {
    pub path: PathBuf,
    pub line: u32,
    pub column: u32,
}

/// 오른쪽 사이드바 상단 탭.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(from = "StoredTab", into = "StoredTab")]
pub enum PanelTab {
    #[default]
    Files,
    Search,
    History,
}

/// 레이아웃 파일(postcard)에 쓰는 탭 값. postcard는 변형 순번을 저장하므로 순서를 바꾸거나 지우지 않는다.
/// 없앤 변경 사항·Checks 탭(2026-12-07)은 파일 탭으로 읽는다.
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
enum StoredTab {
    Changes,
    Files,
    Search,
    Checks,
    History,
}

impl From<StoredTab> for PanelTab {
    fn from(tab: StoredTab) -> Self {
        match tab {
            StoredTab::Changes | StoredTab::Files | StoredTab::Checks => Self::Files,
            StoredTab::Search => Self::Search,
            StoredTab::History => Self::History,
        }
    }
}

impl From<PanelTab> for StoredTab {
    fn from(tab: PanelTab) -> Self {
        match tab {
            PanelTab::Files => Self::Files,
            PanelTab::Search => Self::Search,
            PanelTab::History => Self::History,
        }
    }
}

impl PanelTab {
    /// 탭 막대 순서.
    pub const ALL: [Self; 3] = [Self::Files, Self::Search, Self::History];

    const fn index(self) -> usize {
        match self {
            Self::Files => 0,
            Self::Search => 1,
            Self::History => 2,
        }
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Files => text::FILES.get(),
            Self::Search => text::SEARCH.get(),
            Self::History => crate::i18n::catalog::agent_history::TITLE.get(),
        }
    }

    #[must_use]
    pub fn tooltip(self) -> &'static str {
        match self {
            Self::Files => text::FILES_TOOLTIP.get(),
            Self::Search => text::SEARCH_TOOLTIP.get(),
            Self::History => crate::i18n::catalog::agent_history::TITLE.get(),
        }
    }

    #[must_use]
    pub const fn selector(self) -> &'static str {
        match self {
            Self::Files => "diff-tab-files",
            Self::Search => "diff-tab-search",
            Self::History => "diff-tab-history",
        }
    }

    #[must_use]
    pub const fn active_selector(self) -> &'static str {
        match self {
            Self::Files => "diff-tab-files-active",
            Self::Search => "diff-tab-search-active",
            Self::History => "diff-tab-history-active",
        }
    }

    #[must_use]
    pub const fn tooltip_selector(self) -> &'static str {
        match self {
            Self::Files => "diff-tab-files-tooltip",
            Self::Search => "diff-tab-search-tooltip",
            Self::History => "diff-tab-history-tooltip",
        }
    }

    #[must_use]
    pub fn icon(self) -> Icon {
        match self {
            Self::Files => Icon::new(IconName::Folder),
            Self::Search => Icon::new(IconName::Search),
            Self::History => Icon::default().data(crate::ui::icons::HISTORY_SVG),
        }
    }
}

struct Reap(Child);
impl Drop for Reap {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

pub struct Panel {
    repo: PathBuf,
    tab: PanelTab,
    history: Option<Entity<crate::agent_history::Panel>>,
    explorer: Explorer,
    open_file_preview: bool,
    search: WorkspaceSearch,
    tab_scroll: gpui::ScrollHandle,
    tab_focus: [gpui::FocusHandle; 3],
    visible: bool,
    /// A bot page draws its own tab bar (Home, Connectors, Chats, Files) above this panel.
    embedded: bool,
    #[cfg(test)]
    pub(crate) renders: usize,
}

impl EventEmitter<ToggleCollapse> for Panel {}
impl EventEmitter<OpenFile> for Panel {}
impl EventEmitter<OpenFileAt> for Panel {}

impl std::fmt::Debug for Panel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Panel")
            .field("tab", &self.tab)
            .field("visible", &self.visible)
            .finish_non_exhaustive()
    }
}

impl Panel {
    /// 셸이 만드는 초기 상태. 호스트는 [`Self::connect`]로 붙인다.
    pub fn unconnected(repo: PathBuf, cx: &mut Context<Self>) -> Self {
        Self {
            explorer: Explorer::new(repo.clone()),
            search: WorkspaceSearch::new(repo.clone()),
            repo,
            tab: PanelTab::default(),
            history: None,
            open_file_preview: false,
            tab_scroll: gpui::ScrollHandle::new(),
            tab_focus: std::array::from_fn(|_| cx.focus_handle()),
            visible: true,
            embedded: false,
            #[cfg(test)]
            renders: 0,
        }
    }

    /// The folder the panel shows (files and search).
    #[must_use]
    pub fn repo(&self) -> &Path {
        &self.repo
    }

    /// Hides this panel's tab bar while a bot page shows it as its Files tab.
    pub fn set_embedded(&mut self, embedded: bool, cx: &mut Context<Self>) {
        if self.embedded != embedded {
            self.embedded = embedded;
            cx.notify();
        }
    }

    #[must_use]
    pub const fn is_embedded(&self) -> bool {
        self.embedded
    }

    /// 직전 `OpenFile` 이벤트의 미리보기(preview) 플래그를 꺼내고 `false`로 초기화한다.
    pub fn take_open_file_preview(&mut self) -> bool {
        std::mem::replace(&mut self.open_file_preview, false)
    }

    pub fn set_history(
        &mut self,
        history: Entity<crate::agent_history::Panel>,
        cx: &mut Context<Self>,
    ) {
        history.update(cx, |h, cx| {
            h.update_scope_paths(Some(self.repo.display().to_string()), Vec::new(), cx);
        });
        self.history = Some(history);
        self.bind_history_target(cx);
        self.sync_history(cx);
    }

    fn bind_history_target(&self, cx: &mut Context<Self>) {
        if let Some(history) = &self.history
            && let Some(target) = self.explorer.target.clone()
        {
            let host = target.host().clone();
            let connected = !target.socket().as_os_str().is_empty();
            history.update(cx, |h, cx| {
                h.set_host(host, connected.then_some(target), cx);
            });
        }
    }

    fn sync_history(&self, cx: &mut Context<Self>) {
        if let Some(history) = &self.history {
            let open = self.visible && self.tab == PanelTab::History;
            history.update(cx, |h, cx| {
                if open != h.is_open() {
                    h.toggle(cx);
                }
            });
        }
    }

    pub fn connect(&mut self, target: impl Into<HostTarget>, cx: &mut Context<Self>) {
        self.connect_target(target.into(), cx);
    }

    /// 원격 호스트 작업공간인데 전송(SSH·iroh)이 아직 없거나 끊겼을 때. 로컬 저장소로 되돌아가지 않고
    /// 원격 모드로 닫아 둔다: 같은 절대 경로의 로컬 저장소는 다른 저장소라 탐색·검색·기록이 로컬을
    /// 읽지 않는다. 전송이 생기면 [`Self::connect`]가 실제 타깃으로 바꾼다(APP-F01·F05).
    /// 로컬 호스트에는 아무것도 하지 않는다.
    pub fn disconnect_remote(&mut self, host: &HostId, cx: &mut Context<Self>) {
        let Some(id) = host.remote_id() else {
            return;
        };
        self.connect_target(HostTarget::remote(id, PathBuf::new()), cx);
    }

    fn connect_target(&mut self, target: HostTarget, cx: &mut Context<Self>) {
        if self.explorer.target.as_ref() == Some(&target) {
            return;
        }
        let previous_host = self.explorer.target.as_ref().map(HostTarget::host).cloned();
        let host_changed = previous_host.as_ref() != Some(target.host());
        self.explorer.connect(target);
        self.bind_history_target(cx);
        if host_changed {
            // 같은 경로라도 호스트가 다르면 다른 저장소다. 이전 호스트의 검색 결과·기록 범위를 남기지 않는다.
            let remote = self.remote_host();
            self.search.set_remote(remote, self.tab == PanelTab::Search);
            if self.tab == PanelTab::Search && !self.search.options.query.trim().is_empty() {
                self.spawn_async_search(cx);
            }
            self.sync_history(cx);
        }
        if self.explorer.loaded_root {
            let repo = self.explorer.repo.clone();
            self.explorer.set_repo(repo, false);
            if self.tab == PanelTab::Files {
                self.ensure_explorer_loaded_async(cx);
            }
        }
        cx.notify();
    }

    /// 원격 호스트 작업공간이면 `true`. 로컬 파일시스템을 읽거나 바꾸는 동작은 이때 실행하지
    /// 않는다(IPC로 같은 동작을 보낼 수 없으면 명시적으로 지원하지 않는다고 표시한다, APP-F01·F05).
    #[must_use]
    pub fn remote_host(&self) -> bool {
        self.explorer.remote_target().is_some()
    }

    /// 활성 워크트리·폴더를 바꾼다.
    pub fn set_repo(&mut self, repo: PathBuf, cx: &mut Context<Self>) {
        if self.repo == repo {
            return;
        }
        self.explorer.set_repo(repo.clone(), false);
        if self.tab == PanelTab::Files {
            self.ensure_explorer_loaded_async(cx);
        }
        self.search
            .set_repo(repo.clone(), self.tab == PanelTab::Search);
        if self.tab == PanelTab::Search && !self.search.options.query.trim().is_empty() {
            self.spawn_async_search(cx);
        }
        self.repo = repo;
        if let Some(history) = &self.history {
            history.update(cx, |h, cx| {
                h.update_scope_paths(Some(self.repo.display().to_string()), Vec::new(), cx);
            });
        }
        self.sync_history(cx);
        cx.notify();
    }

    /// 오른쪽 패널 가시성을 바꾼다.
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        self.sync_history(cx);
        cx.notify();
    }

    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// 파일 칸 헤더에 보여줄 경로(OWE-849): 워크트리 상대 경로를 우선하고,
    /// 홈 아래면 `~`로 축약하며, 그 외에만 절대 경로를 그대로 보인다.
    #[must_use]
    pub fn display_path(&self, path: &Path) -> String {
        if let Ok(rel) = path.strip_prefix(&self.repo) {
            let text = rel.to_string_lossy().replace('\\', "/");
            if !text.is_empty() {
                return text;
            }
        }
        let home = crate::accounts::default_home();
        if let Ok(rel) = path.strip_prefix(&home) {
            let text = rel.to_string_lossy().replace('\\', "/");
            if !text.is_empty() {
                return format!("~/{text}");
            }
            return String::from("~");
        }
        path.display().to_string()
    }

    #[must_use]
    pub fn active_tab(&self) -> PanelTab {
        self.tab
    }

    /// 우측 패널 탭을 전환한다. `Files` 탭으로 처음 들어가면 루트 폴더를 백그라운드에서 지연 로드한다.
    pub fn set_tab(&mut self, tab: PanelTab, cx: &mut Context<Self>) {
        if self.tab == tab && (tab != PanelTab::Files || self.explorer.loaded_root) {
            return;
        }
        self.tab = tab;
        self.tab_scroll.scroll_to_item(tab.index());
        self.sync_history(cx);
        if tab == PanelTab::Files {
            self.ensure_explorer_loaded_async(cx);
        }
        if tab == PanelTab::Search
            && !self.search.options.query.is_empty()
            && self.search.result.files.is_empty()
            && self.search.error.is_none()
            && !self.search.searching
        {
            self.spawn_async_search(cx);
        }
        cx.notify();
    }

    /// 파일·검색 탭이 함께 쓰는 빈 상태(아이콘·제목·설명).
    fn render_empty_state(
        id: &'static str,
        icon: IconName,
        title: &str,
        desc: &str,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let p = crate::ui::palette(cx);
        div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .flex_1()
            .min_h_0()
            .px_4()
            .py(crate::ui::SIDEBAR_EMPTY_PY)
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .bg(crate::ui::transparent())
            .child(Icon::new(icon).size(px(22.)).text_color(p.muted_foreground))
            .child(
                div()
                    .text_size(crate::ui::TEXT_SM)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.sidebar_foreground)
                    .child(title.to_owned()),
            )
            .when(!desc.is_empty(), |d| {
                d.child(
                    div()
                        .text_size(crate::ui::TEXT_XS)
                        .text_color(p.muted_foreground)
                        .child(desc.to_owned()),
                )
            })
    }

    fn render_tab_button(
        tab: PanelTab,
        active: bool,
        p: &crate::ui::Palette,
    ) -> gpui::Stateful<gpui::Div> {
        let selector = tab.selector();
        let active_selector = tab.active_selector();
        let tooltip_selector = tab.tooltip_selector();
        let tip = tab.tooltip();
        div()
            .id(selector)
            .debug_selector(move || selector.into())
            .role(gpui::Role::Tab)
            .aria_label(tip)
            // OWE-856: 활성 탭을 `aria_selected`로 알린다(VALUE 0 보고 수정).
            .aria_selected(active)
            .tab_index(0)
            .tab_stop(active)
            .block_mouse_except_scroll()
            .focus_visible(|d| d.border_1().border_color(p.ring))
            .relative()
            .h(px(24.))
            .min_w(px(26.))
            .px_1p5()
            .flex_shrink_0()
            .rounded(crate::ui::RADIUS_XS)
            .cursor_pointer()
            .when(active, |d| d.bg(p.sidebar_accent))
            .hover(|d| d.bg(p.sidebar_accent))
            .flex()
            .items_center()
            .justify_center()
            .gap_1()
            .child(
                tab.icon()
                    .size(px(crate::ui::ICON_MD))
                    .text_color(if active {
                        p.sidebar_accent_foreground
                    } else {
                        p.muted_foreground
                    }),
            )
            .when(active, |d| {
                d.child(
                    div()
                        .id(active_selector)
                        .debug_selector(move || active_selector.into())
                        .absolute()
                        .bottom_0()
                        .left_1()
                        .right_1()
                        .h(px(2.))
                        .rounded_full()
                        .bg(p.sidebar_foreground),
                )
            })
            .tooltip(move |window, cx| {
                gpui_component::tooltip::Tooltip::element(move |_, _| {
                    div()
                        .debug_selector(move || tooltip_selector.into())
                        .child(tip)
                })
                .build(window, cx)
            })
    }

    fn render_top_bar(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let p = crate::ui::palette(cx);
        let translucent = crate::settings::chrome_translucent(cx);
        let is_dark = crate::ui::is_dark_palette(p);
        let top_bar_bg = if translucent {
            crate::ui::transparent()
        } else {
            p.sidebar
        };
        let top_bar = div()
            .id("diff-panel-top-bar")
            .debug_selector(|| "diff-panel-top-bar".into())
            .relative()
            .h(crate::ui::TAB_BAR_HEIGHT)
            .px_1p5()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .bg(top_bar_bg)
            .border_b_1()
            .border_color(p.sidebar_border)
            .window_control_area(gpui::WindowControlArea::Drag)
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .bg(crate::ui::smoked_glass_header_sheen(translucent, is_dark)),
            )
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(1.))
                    .bg(crate::ui::smoked_glass_bevel(translucent, is_dark)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_0p5()
                    .min_w_0()
                    .id("diff-panel-tabs")
                    .role(gpui::Role::TabList)
                    .tab_group()
                    .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                        let backwards = match event.keystroke.key.as_str() {
                            "left" => true,
                            "right" => false,
                            _ => return,
                        };
                        let tabs = PanelTab::ALL;
                        let index = this.tab.index();
                        let next = if backwards {
                            (index + tabs.len() - 1) % tabs.len()
                        } else {
                            (index + 1) % tabs.len()
                        };
                        if tabs[next] == PanelTab::Search {
                            this.show_search(window, cx);
                        } else {
                            this.set_tab(tabs[next], cx);
                        }
                        this.tab_focus[next].focus(window, cx);
                        cx.stop_propagation();
                    }))
                    .flex_1()
                    .overflow_x_scroll()
                    .track_scroll(&self.tab_scroll)
                    .children(PanelTab::ALL.into_iter().map(|tab| {
                        let active = self.tab == tab;
                        Self::render_tab_button(tab, active, p)
                            .track_focus(&self.tab_focus[tab.index()].clone().tab_stop(active))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if tab == PanelTab::Search {
                                    this.show_search(window, cx);
                                } else {
                                    this.set_tab(tab, cx);
                                }
                            }))
                    })),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_0p5()
                    .flex_shrink_0()
                    .block_mouse_except_scroll()
                    .child(
                        div().debug_selector(|| "diff-refresh".into()).child(
                            Button::new("diff-refresh")
                                .ghost()
                                .xsmall()
                                .icon(IconName::RefreshCw)
                                .tooltip(text::REFRESH.get())
                                .accessibility_label(text::REFRESH.get())
                                .on_click(cx.listener(|this, _, _, cx| match this.tab {
                                    PanelTab::History => {
                                        if let Some(history) = &this.history {
                                            history.update(cx, crate::agent_history::Panel::scan);
                                        }
                                    }
                                    PanelTab::Files => this.refresh_explorer_async(cx),
                                    PanelTab::Search => this.spawn_async_search(cx),
                                })),
                        ),
                    )
                    .child(
                        div().debug_selector(|| "diff-collapse".into()).child(
                            Button::new("diff-collapse")
                                .ghost()
                                .xsmall()
                                .icon(IconName::PanelRightClose)
                                .tooltip(text::COLLAPSE.get())
                                .accessibility_label(text::COLLAPSE.get())
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(ToggleCollapse))),
                        ),
                    ),
            );
        crate::ui::titlebar_chrome(top_bar, "diff-panel-titlebar-chrome", window, cx)
    }
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let p = crate::ui::palette(cx);
        let panel_bg = if crate::settings::chrome_translucent(cx) {
            crate::ui::transparent()
        } else {
            p.sidebar
        };
        let fg = p.sidebar_foreground;
        let top_bar = self.render_top_bar(window, cx);
        let panel = div()
            .size_full()
            .flex()
            .flex_col()
            .min_w_0()
            .min_h_0()
            .font_family(crate::ui::FONT_UI)
            .text_size(crate::ui::TEXT_SM)
            .bg(panel_bg)
            .text_color(fg);
        if self.tab == PanelTab::Files && self.embedded {
            return panel.child(self.render_explorer_pane(window, cx));
        }
        let body = match self.tab {
            PanelTab::Files => self.render_explorer_pane(window, cx).into_any_element(),
            PanelTab::Search => self.render_search_pane(window, cx).into_any_element(),
            PanelTab::History => div()
                .flex_1()
                .min_h_0()
                .children(self.history.clone())
                .into_any_element(),
        };
        panel.child(top_bar).child(body)
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests;
