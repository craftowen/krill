//! OWE-739(MK-185): 오른쪽 사이드바 `PR · CI` 탭 — PR CI 체크 상태·실패 로그 핵심 꼬리·미해결 리뷰 코멘트 조회 및
//! 선택 항목을 묶어 활성 에이전트 세션에 수정 프롬프트로 즉시 전송(`Fix with AI`)하는 UI.
//!
//! - UI 배치 및 선택 큐 동작 참고:
//!   `.ref/orca/src/renderer/src/components/right-sidebar/ChecksPanel.tsx`,
//!   `.ref/orca/src/renderer/src/components/right-sidebar/use-checks-panel-ai-queue.tsx`,
//!   `.ref/orca/src/renderer/src/components/right-sidebar/use-checks-panel-check-and-review-actions.tsx`
//!   (Copyright (c) 2026 Lovecast Inc., MIT License, `.ref/orca/LICENSE`).

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use gpui::{AnyElement, Context, FontWeight, Stateful, Task, Window, div, prelude::*, px};
use gpui_component::Disableable as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::checkbox::Checkbox;
use gpui_component::{Icon, IconName, Sizable as _};

use super::{Panel, SendComments};
use crate::i18n::catalog::pull_request as text;
use crate::pull_request::{
    CheckItem, CheckState, GitOperation, PrInspection, ReviewComment, Status,
    build_fix_with_ai_prompt, detect_git_operation, is_default_branch,
};

mod merge;

/// 오른쪽 사이드바 상단 탭.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PanelTab {
    #[default]
    Changes,
    Files,
    Search,
    Checks,
    History,
}

impl PanelTab {
    pub const ALL: [Self; 5] = [
        Self::Changes,
        Self::Files,
        Self::Search,
        Self::Checks,
        Self::History,
    ];

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Changes => crate::i18n::catalog::diff::TITLE.get(),
            Self::Files => crate::i18n::catalog::diff::FILES.get(),
            Self::Search => crate::i18n::catalog::diff::SEARCH.get(),
            Self::Checks => text::CHECKS_TAB.get(),
            Self::History => crate::i18n::catalog::agent_history::TITLE.get(),
        }
    }

    #[must_use]
    pub fn tooltip(self) -> &'static str {
        match self {
            Self::Changes => crate::i18n::catalog::diff::CHANGES_TOOLTIP.get(),
            Self::Files => crate::i18n::catalog::diff::FILES_TOOLTIP.get(),
            Self::Search => crate::i18n::catalog::diff::SEARCH_TOOLTIP.get(),
            Self::Checks => text::CHECKS_TAB.get(),
            Self::History => crate::i18n::catalog::agent_history::TITLE.get(),
        }
    }

    #[must_use]
    pub const fn selector(self) -> &'static str {
        match self {
            Self::Changes => "diff-tab-changes",
            Self::Files => "diff-tab-files",
            Self::Search => "diff-tab-search",
            Self::Checks => "diff-tab-checks",
            Self::History => "diff-tab-history",
        }
    }

    #[must_use]
    pub const fn active_selector(self) -> &'static str {
        match self {
            Self::Changes => "diff-tab-changes-active",
            Self::Files => "diff-tab-files-active",
            Self::Search => "diff-tab-search-active",
            Self::Checks => "diff-tab-checks-active",
            Self::History => "diff-tab-history-active",
        }
    }

    #[must_use]
    pub const fn tooltip_selector(self) -> &'static str {
        match self {
            Self::Changes => "diff-tab-changes-tooltip",
            Self::Files => "diff-tab-files-tooltip",
            Self::Search => "diff-tab-search-tooltip",
            Self::Checks => "diff-tab-checks-tooltip",
            Self::History => "diff-tab-history-tooltip",
        }
    }

    #[must_use]
    pub fn icon(self) -> Icon {
        match self {
            Self::Changes => Icon::new(IconName::FileText),
            Self::Files => Icon::new(IconName::Folder),
            Self::Search => Icon::new(IconName::Search),
            Self::Checks => Icon::new(IconName::CircleCheck),
            Self::History => Icon::default().data(crate::ui::icons::HISTORY_SVG),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ChecksEmptyState {
    OperationInProgress(GitOperation),
    DetachedHead,
    DefaultBranch,
    #[default]
    NoPr,
}

impl ChecksEmptyState {
    #[must_use]
    pub fn selector(&self) -> &'static str {
        match self {
            Self::OperationInProgress(_) => "pr-checks-operation-in-progress",
            Self::DetachedHead => "pr-checks-detached-head",
            Self::DefaultBranch => "pr-checks-default-branch",
            Self::NoPr => "pr-checks-no-pr",
        }
    }

    #[must_use]
    pub fn title(&self) -> String {
        match self {
            Self::OperationInProgress(op) => {
                text::OP_IN_PROGRESS_TITLE.format(&[("op", op.label())])
            }
            Self::DetachedHead => text::DETACHED_HEAD_TITLE.get().to_owned(),
            Self::DefaultBranch => text::DEFAULT_BRANCH_TITLE.get().to_owned(),
            Self::NoPr => text::NO_PR_TITLE.get().to_owned(),
        }
    }

    #[must_use]
    pub fn description(&self) -> &'static str {
        match self {
            Self::OperationInProgress(_) => text::OP_IN_PROGRESS_DESC.get(),
            Self::DetachedHead => text::DETACHED_HEAD_DESC.get(),
            Self::DefaultBranch => text::DEFAULT_BRANCH_DESC.get(),
            Self::NoPr => text::NO_PR_DESC.get(),
        }
    }

    #[must_use]
    pub const fn can_create_pr(&self) -> bool {
        matches!(self, Self::NoPr)
    }
}

#[derive(Default)]
pub(super) struct State {
    pub branch_override: Option<String>,
    pending_merge: Option<merge::Confirmation>,
    pub(super) merge_return_focus: Option<gpui::FocusHandle>,
    pub merging: bool,
    merge_task: Option<Task<()>>,
    pub action_error: Option<String>,
    pub branch: String,
    pub empty: ChecksEmptyState,
    pub inspection: Option<PrInspection>,
    pub loading: bool,
    pub error: Option<String>,
    pub selected_checks: BTreeSet<usize>,
    pub expanded_logs: BTreeSet<usize>,
    pub selected_comments: BTreeSet<usize>,
    pub fix_status: Option<crate::i18n::Message>,
    pub generation: u64,
    pub task: Option<Task<()>>,
}

impl State {
    pub fn reset(&mut self) {
        let branch_override = self.branch_override.clone();
        let generation = self.generation.wrapping_add(1);
        // Changing repositories cannot cancel an already running synchronous mutation.
        let merge_task = self.merge_task.take();
        let merging = self.merging;
        let merge_return_focus = self.merge_return_focus.take();
        *self = Self {
            branch_override,
            merge_return_focus,
            generation,
            merge_task,
            merging,
            loading: merging,
            ..Self::default()
        };
    }

    pub fn selected_total(&self) -> usize {
        self.selected_checks.len() + self.selected_comments.len()
    }

    pub fn has_pending_merge(&self) -> bool {
        self.pending_merge.is_some()
    }
}

fn resolve_branch_and_empty_state(
    repo: &Path,
    branch_override: Option<&str>,
) -> (Option<String>, ChecksEmptyState) {
    if let Some(op) = detect_git_operation(repo) {
        return (None, ChecksEmptyState::OperationInProgress(op));
    }
    let resolved = if let Some(custom) = branch_override {
        let trimmed = custom.trim();
        (!trimmed.is_empty() && trimmed != "HEAD").then(|| trimmed.to_owned())
    } else {
        crate::pull_request::git_output(repo, &["rev-parse", "--abbrev-ref", "HEAD"])
            .map(|s| s.trim().to_owned())
            .ok()
            .filter(|s| !s.is_empty() && s != "HEAD")
    };
    let Some(branch) = resolved else {
        return (None, ChecksEmptyState::DetachedHead);
    };
    if is_default_branch(repo, &branch) {
        return (Some(branch), ChecksEmptyState::DefaultBranch);
    }
    (Some(branch), ChecksEmptyState::NoPr)
}

impl Panel {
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
        self.tab_scroll.scroll_to_item(match tab {
            PanelTab::Changes => 0,
            PanelTab::Files => 1,
            PanelTab::Search => 2,
            PanelTab::History => 3,
            PanelTab::Checks => 4,
        });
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
        if tab == PanelTab::Checks && self.checks.inspection.is_none() && !self.checks.loading {
            self.refresh_checks(cx);
        }
        cx.notify();
    }

    /// 테스트 또는 외부 주입용 PR 서비스 설정.
    pub fn set_pr_service(&mut self, service: Arc<crate::pull_request::Service>) {
        self.editing.pr_service = service;
    }

    /// 테스트에서 실제 git 저장소 없이 브랜치 이름을 지정할 때 사용한다.
    pub fn set_checks_branch(&mut self, branch: impl Into<String>) {
        self.checks.pending_merge = None;
        let branch = branch.into();
        self.checks.branch_override = Some(branch.clone());
        self.checks.branch = branch;
    }

    pub fn refresh_checks(&mut self, cx: &mut Context<Self>) {
        if self.checks.merging {
            return;
        }
        if self.remote_host() {
            // 원격 저장소의 브랜치·PR은 로컬 git·gh로 조회할 수 없다(같은 경로의 로컬 저장소는 다른
            // 저장소다). 진행 중이던 로컬 조회 결과도 세대 번호로 버리고 빈 미지원 상태만 보여 준다(APP-F01).
            self.checks.reset();
            cx.notify();
            return;
        }
        self.checks.pending_merge = None;
        self.checks.loading = true;
        self.checks.error = None;
        self.checks.generation = self.checks.generation.wrapping_add(1);
        let generation = self.checks.generation;
        let repo = self.repo.clone();
        let branch_override = self.checks.branch_override.clone();
        let service = Arc::clone(&self.editing.pr_service);

        self.checks.task = Some(cx.spawn(async move |this, cx| {
            let (branch, empty_state, result) = cx
                .background_executor()
                .spawn(async move {
                    let (branch, empty_state) =
                        resolve_branch_and_empty_state(&repo, branch_override.as_deref());
                    let res = match (&branch, &empty_state) {
                        (Some(branch), ChecksEmptyState::NoPr) => service.inspect(&repo, branch),
                        _ => Ok(PrInspection::default()),
                    };
                    (branch.unwrap_or_default(), empty_state, res)
                })
                .await;
            this.update(cx, |this, cx| {
                if this.checks.generation != generation {
                    return;
                }
                this.checks.loading = false;
                this.checks.branch = branch;
                this.checks.empty = empty_state;
                match result {
                    Ok(inspection) => {
                        this.checks.selected_checks.clear();
                        this.checks.selected_comments.clear();
                        this.checks.expanded_logs = inspection
                            .checks
                            .iter()
                            .enumerate()
                            .filter(|(_, c)| c.state == CheckState::Failed && c.log_tail.is_some())
                            .map(|(idx, _)| idx)
                            .collect();
                        this.checks.inspection = Some(inspection);
                        this.checks.error = None;
                    }
                    Err(err) => {
                        this.checks.error = Some(err.to_owned());
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    pub fn toggle_pr_draft(&mut self, cx: &mut Context<Self>) {
        if self.checks.loading
            || self.checks.merging
            || self.checks.pending_merge.is_some()
            || self.remote_host()
        {
            return;
        }
        let Some(pr) = &self.checks.inspection else {
            return;
        };
        let to_draft = match pr.status {
            Status::Open => true,
            Status::Draft => false,
            _ => return,
        };
        self.checks.loading = true;
        self.checks.merging = true;
        self.checks.fix_status = None;
        self.checks.action_error = None;
        let repo = self.repo.clone();
        let bg_repo = repo.clone();
        let generation = self.checks.generation;
        let branch_override = self.checks.branch_override.clone();
        let service = Arc::clone(&self.editing.pr_service);
        self.checks.merge_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let (branch, _) =
                        resolve_branch_and_empty_state(&bg_repo, branch_override.as_deref());
                    let Some(branch) = branch else {
                        return Err(text::GH_FAILED.get());
                    };
                    service.set_draft(&bg_repo, &branch, to_draft)
                })
                .await;
            this.update(cx, |this, cx| {
                // The retained mutation task owns the busy state even across hide or repo switch.
                this.checks.loading = false;
                this.checks.merging = false;
                if this.repo != repo || this.checks.generation != generation {
                    if this.visible && this.tab == PanelTab::Checks {
                        this.refresh_checks(cx);
                    }
                    cx.notify();
                    return;
                }
                match result {
                    Ok(()) => {
                        this.checks.action_error = None;
                        this.checks.fix_status = Some(text::ACTION_SUCCESS);
                        if this.visible && this.tab == PanelTab::Checks {
                            this.refresh_checks(cx);
                        } else {
                            this.checks.inspection = None;
                        }
                    }
                    Err(reason) => {
                        this.checks.action_error =
                            Some(text::ACTION_FAILED.format(&[("reason", reason)]));
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    pub(super) fn toggle_check_selection(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(pr) = &self.checks.inspection else {
            return;
        };
        let Some(check) = pr.checks.get(idx) else {
            return;
        };
        if check.state != CheckState::Failed {
            return;
        }
        if !self.checks.selected_checks.remove(&idx) {
            self.checks.selected_checks.insert(idx);
        }
        self.checks.fix_status = None;
        cx.notify();
    }

    pub(super) fn open_external_url(url: &str, cx: &mut Context<Self>) {
        let Some(clean) = sanitized_external_url(url) else {
            return;
        };
        cx.open_url(&clean);
    }

    pub(super) fn open_review_comment_location(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(pr) = &self.checks.inspection else {
            return;
        };
        let Some(comment) = pr.review_comments.get(idx) else {
            return;
        };
        let Some(path) = resolve_review_comment_path(&self.repo, &comment.path) else {
            return;
        };
        let line = comment.display_line().unwrap_or(1).max(1);
        cx.emit(super::OpenFileAt {
            path,
            line,
            column: 1,
        });
    }

    pub(super) fn toggle_check_log(&mut self, idx: usize, cx: &mut Context<Self>) {
        if !self.checks.expanded_logs.remove(&idx) {
            self.checks.expanded_logs.insert(idx);
        }
        cx.notify();
    }

    pub(super) fn toggle_comment_selection(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(pr) = &self.checks.inspection else {
            return;
        };
        if idx >= pr.review_comments.len() {
            return;
        }
        if !self.checks.selected_comments.remove(&idx) {
            self.checks.selected_comments.insert(idx);
        }
        self.checks.fix_status = None;
        cx.notify();
    }

    pub(super) fn select_all_failed_checks(&mut self, cx: &mut Context<Self>) {
        let Some(pr) = &self.checks.inspection else {
            return;
        };
        let failed_indices: Vec<usize> = pr
            .checks
            .iter()
            .enumerate()
            .filter(|(_, c)| c.state == CheckState::Failed)
            .map(|(i, _)| i)
            .collect();
        if failed_indices.is_empty() {
            return;
        }
        let all_selected = failed_indices
            .iter()
            .all(|idx| self.checks.selected_checks.contains(idx));
        if all_selected {
            for idx in failed_indices {
                self.checks.selected_checks.remove(&idx);
            }
        } else {
            for idx in failed_indices {
                self.checks.selected_checks.insert(idx);
            }
        }
        self.checks.fix_status = None;
        cx.notify();
    }

    pub(super) fn select_all_unresolved_comments(&mut self, cx: &mut Context<Self>) {
        let Some(pr) = &self.checks.inspection else {
            return;
        };
        let total = pr.review_comments.len();
        if total == 0 {
            return;
        }
        if self.checks.selected_comments.len() == total {
            self.checks.selected_comments.clear();
        } else {
            self.checks.selected_comments = (0..total).collect();
        }
        self.checks.fix_status = None;
        cx.notify();
    }

    pub(super) fn send_selected_pr_fixes(&mut self, cx: &mut Context<Self>) {
        let Some(pr) = &self.checks.inspection else {
            return;
        };
        let selected_checks: Vec<&CheckItem> = self
            .checks
            .selected_checks
            .iter()
            .filter_map(|&idx| pr.checks.get(idx))
            .collect();
        let selected_comments: Vec<&ReviewComment> = self
            .checks
            .selected_comments
            .iter()
            .filter_map(|&idx| pr.review_comments.get(idx))
            .collect();
        if selected_checks.is_empty() && selected_comments.is_empty() {
            return;
        }
        let prompt = build_fix_with_ai_prompt(&self.repo, pr, &selected_checks, &selected_comments);
        self.checks.fix_status = None;
        cx.emit(SendComments::checks_fix(prompt));
        cx.notify();
    }

    pub(super) fn checks_badge_count(&self) -> Option<usize> {
        let pr = self.checks.inspection.as_ref()?;
        if pr.status == Status::NoPr {
            return None;
        }
        let actionable = pr.count(CheckState::Failed) + pr.review_comments.len();
        Some(actionable)
    }

    pub(super) fn checks_status_color(&self, p: &crate::ui::Palette) -> Option<gpui::Hsla> {
        let pr = self.checks.inspection.as_ref()?;
        if pr.status == Status::NoPr {
            return None;
        }
        if pr.count(CheckState::Failed) > 0 || !pr.review_comments.is_empty() {
            Some(p.destructive)
        } else if pr.count(CheckState::Pending) > 0 {
            Some(p.warning)
        } else if pr.count(CheckState::Passed) > 0 {
            Some(p.success)
        } else {
            None
        }
    }

    fn render_check_row(
        &self,
        idx: usize,
        check: &CheckItem,
        cx: &mut Context<Self>,
    ) -> Stateful<gpui::Div> {
        let p = crate::ui::palette(cx);
        let is_failed = check.state == CheckState::Failed;
        let selected = is_failed && self.checks.selected_checks.contains(&idx);
        let expanded = self.checks.expanded_logs.contains(&idx);
        let is_pending = check.state == CheckState::Pending;
        let (icon_name, status_color) = match check.state {
            CheckState::Passed => (IconName::CircleCheck, p.success),
            CheckState::Failed => (IconName::CircleX, p.destructive),
            CheckState::Pending => (IconName::Loader, p.warning),
            CheckState::Skipped => (IconName::Minus, p.muted_foreground),
        };
        let card_fg = if selected {
            p.sidebar_accent_foreground
        } else {
            p.card_foreground
        };
        let details_url = check
            .details_url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(str::to_owned);

        let mut card = div()
            .id(("pr-check-row", idx))
            .debug_selector(move || format!("pr-check-row-{idx}"))
            .px_2()
            .py_1p5()
            .rounded(crate::ui::RADIUS_XS)
            .border_1()
            .border_color(if selected { p.ring } else { p.sidebar_border })
            .bg(if selected { p.sidebar_accent } else { p.card })
            .flex()
            .flex_col()
            .gap_1();

        if let Some(url) = details_url.clone() {
            card = card
                .cursor_pointer()
                .hover(|s| s.border_color(p.ring))
                .on_click(cx.listener(move |_, _, _, cx| {
                    Self::open_external_url(&url, cx);
                }));
        }

        let mut name_el = div()
            .id(("pr-check-link", idx))
            .debug_selector(move || format!("pr-check-link-{idx}"))
            .flex_1()
            .min_w_0()
            .truncate()
            .text_size(crate::ui::TEXT_XS)
            .font_weight(FontWeight::MEDIUM)
            .text_color(card_fg)
            .child(check.name.clone());
        if let Some(url) = details_url {
            name_el = name_el
                .cursor_pointer()
                .hover(|s| s.text_color(p.primary))
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.stop_propagation();
                    Self::open_external_url(&url, cx);
                }));
        }

        let top_row = div()
            .flex()
            .items_center()
            .gap_1p5()
            .min_w_0()
            .when(is_failed, |d| {
                d.child(
                    div()
                        .id(("pr-check-select", idx))
                        .debug_selector(move || format!("pr-check-select-{idx}"))
                        .px_1()
                        .child(
                            Checkbox::new(("pr-check-select-box", idx))
                                .checked(selected)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_check_selection(idx, cx);
                                })),
                        ),
                )
            })
            .child(if is_pending {
                crate::ui::status::status_glyph(
                    krill_proto::control::AgentState::Working,
                    false,
                    crate::ui::status::Size::Md,
                    cx,
                )
                .into_any_element()
            } else {
                Icon::new(icon_name)
                    .size(px(13.))
                    .text_color(status_color)
                    .into_any_element()
            })
            .child(name_el)
            .child(crate::ui::badge(
                p,
                match check.state {
                    CheckState::Passed => crate::ui::BadgeTone::Success,
                    CheckState::Failed => crate::ui::BadgeTone::Destructive,
                    CheckState::Pending => crate::ui::BadgeTone::Warning,
                    CheckState::Skipped => crate::ui::BadgeTone::Muted,
                },
                check.state.label(),
            ))
            .when(check.log_tail.is_some(), |d| {
                let label = if expanded {
                    text::LOG_HIDE.get()
                } else {
                    text::LOG_SHOW.get()
                };
                d.child(
                    Button::new(("pr-check-log", idx))
                        .debug_selector(move || format!("pr-check-log-{idx}"))
                        .ghost()
                        .xsmall()
                        .label(label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_check_log(idx, cx);
                        })),
                )
            });

        card = card.child(top_row);

        if let Some(desc) = &check.description
            && !desc.trim().is_empty()
        {
            card = card.child(
                div()
                    .pl_5()
                    .text_size(crate::ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .child(desc.clone()),
            );
        }

        if expanded && let Some(log_tail) = &check.log_tail {
            card = card.child(
                div()
                    .id(("pr-check-log-tail", idx))
                    .debug_selector(move || format!("pr-check-log-tail-{idx}"))
                    .max_h(px(160.))
                    .min_h_0()
                    .overflow_scroll()
                    .mt_1()
                    .p_2()
                    .rounded(crate::ui::RADIUS_XS)
                    .bg(p.background)
                    .border_1()
                    .border_color(p.border)
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(crate::ui::TEXT_XS)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.destructive)
                            .child(text::LOGS_HEADER.get()),
                    )
                    .child(
                        div()
                            .font_family(crate::ui::FONT_MONO)
                            .text_size(crate::ui::TEXT_SM)
                            .text_color(p.foreground)
                            .child(log_tail.clone()),
                    ),
            );
        }

        card
    }

    fn render_review_comment_row(
        &self,
        idx: usize,
        comment: &ReviewComment,
        cx: &mut Context<Self>,
    ) -> Stateful<gpui::Div> {
        let p = crate::ui::palette(cx);
        let selected = self.checks.selected_comments.contains(&idx);
        let card_fg = if selected {
            p.sidebar_accent_foreground
        } else {
            p.card_foreground
        };
        let has_path = !comment.path.trim().is_empty();

        let mut card = div()
            .id(("pr-comment-row", idx))
            .debug_selector(move || format!("pr-comment-row-{idx}"))
            .px_2()
            .py_1p5()
            .rounded(crate::ui::RADIUS_XS)
            .border_1()
            .border_color(if selected { p.ring } else { p.sidebar_border })
            .bg(if selected { p.sidebar_accent } else { p.card })
            .flex()
            .flex_col()
            .gap_1();

        if has_path {
            card = card
                .cursor_pointer()
                .hover(|s| s.border_color(p.ring))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open_review_comment_location(idx, cx);
                }));
        }

        let mut location_el = div()
            .id(("pr-comment-location", idx))
            .debug_selector(move || format!("pr-comment-location-{idx}"))
            .flex_1()
            .min_w_0()
            .truncate()
            .font_family(crate::ui::FONT_MONO)
            .text_size(crate::ui::TEXT_SM)
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(card_fg)
            .child(comment.location());
        if has_path {
            location_el = location_el
                .cursor_pointer()
                .hover(|s| s.text_color(p.primary))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.open_review_comment_location(idx, cx);
                }));
        }

        let header = div()
            .flex()
            .items_center()
            .gap_1p5()
            .min_w_0()
            .child(
                div()
                    .id(("pr-comment-select", idx))
                    .debug_selector(move || format!("pr-comment-select-{idx}"))
                    .px_1()
                    .child(
                        Checkbox::new(("pr-comment-select-box", idx))
                            .checked(selected)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_comment_selection(idx, cx);
                            })),
                    ),
            )
            .child(location_el)
            .child(
                div()
                    .flex_none()
                    .text_size(crate::ui::TEXT_2XS)
                    .text_color(p.muted_foreground)
                    .child(format!("@{}", comment.author)),
            )
            .when(comment.is_bot, |d| {
                d.child(crate::ui::badge(
                    p,
                    crate::ui::BadgeTone::Muted,
                    text::BOT_BADGE.get(),
                ))
            })
            .when(comment.is_outdated, |d| {
                d.child(crate::ui::badge(
                    p,
                    crate::ui::BadgeTone::Warning,
                    text::OUTDATED_BADGE.get(),
                ))
            });

        card = card.child(header).child(
            div()
                .pl_5()
                .text_size(crate::ui::TEXT_SM)
                .text_color(card_fg)
                .child(comment.body.clone()),
        );

        if !comment.replies.is_empty() {
            let replies = comment.replies.iter().map(|reply| {
                div()
                    .pl_5()
                    .pt_0p5()
                    .text_size(crate::ui::TEXT_SM)
                    .text_color(p.muted_foreground)
                    .child(format!("@{}: {}", reply.author, reply.body))
            });
            card = card.children(replies);
        }

        card
    }

    pub(super) fn render_checks_tab(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = crate::ui::palette(cx);

        if self.remote_host() {
            return Self::render_empty_state(
                "pr-checks-remote-unsupported",
                IconName::CircleCheck,
                text::CHECKS_REMOTE_UNSUPPORTED.get(),
                "",
                cx,
            )
            .into_any_element();
        }

        if self.checks.loading && self.checks.inspection.is_none() {
            return div()
                .id("pr-checks-loading")
                .debug_selector(|| "pr-checks-loading".into())
                .flex_1()
                .min_h_0()
                .px_4()
                .py(crate::ui::SIDEBAR_EMPTY_PY)
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .bg(p.sidebar)
                .child(crate::ui::status::status_glyph(
                    krill_proto::control::AgentState::Working,
                    false,
                    crate::ui::status::Size::Md,
                    cx,
                ))
                .child(
                    div()
                        .text_size(crate::ui::TEXT_SM)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.sidebar_foreground)
                        .child(text::LOADING_CHECKS.get()),
                )
                .into_any_element();
        }

        if let Some(err) = &self.checks.error {
            return div()
                .flex_1()
                .min_h_0()
                .px_4()
                .py(crate::ui::SIDEBAR_EMPTY_PY)
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .bg(p.sidebar)
                .child(
                    div()
                        .debug_selector(|| "pr-checks-error".into())
                        .w_full()
                        .min_w_0()
                        .child(crate::ui::error_banner(p, err.clone())),
                )
                .into_any_element();
        }

        let Some(pr) = &self.checks.inspection else {
            return Self::render_empty_state(
                "pr-checks-empty",
                IconName::CircleCheck,
                &self.checks.empty.title(),
                self.checks.empty.description(),
                cx,
            )
            .into_any_element();
        };

        if pr.status == Status::NoPr {
            let empty_state = &self.checks.empty;
            let selector = empty_state.selector();
            let title = empty_state.title();
            let desc = empty_state.description();
            let can_create = empty_state.can_create_pr();
            return div()
                .id(selector)
                .debug_selector(move || selector.into())
                .flex_1()
                .min_h_0()
                .px_4()
                .py(crate::ui::SIDEBAR_EMPTY_PY)
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .bg(p.sidebar)
                .child(
                    Icon::new(IconName::CircleCheck)
                        .size(px(22.))
                        .text_color(p.muted_foreground),
                )
                .child(
                    div()
                        .text_size(crate::ui::TEXT_SM)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.sidebar_foreground)
                        .child(title),
                )
                .child(
                    div()
                        .text_size(crate::ui::TEXT_XS)
                        .text_color(p.muted_foreground)
                        .child(desc),
                )
                .when(can_create, |d| {
                    d.child(
                        Button::new("pr-checks-create")
                            .debug_selector(|| "pr-checks-create".into())
                            .small()
                            .outline()
                            .label(text::CREATE.get())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_pr_dialog(window, cx);
                            })),
                    )
                })
                .into_any_element();
        }

        let passed = pr.count(CheckState::Passed);
        let failed = pr.count(CheckState::Failed);
        let pending = pr.count(CheckState::Pending);
        let skipped = pr.count(CheckState::Skipped);
        let badge_text = pr.status.badge().unwrap_or(text::OPEN.get());
        let pr_url = pr.url.trim().to_owned();

        let mut pr_header = div()
            .id("pr-checks-header")
            .debug_selector(|| "pr-checks-header".into())
            .px_2p5()
            .py_2()
            .flex_none()
            .flex()
            .flex_col()
            .gap_1()
            .border_b_1()
            .border_color(p.sidebar_border);

        if !pr_url.is_empty() {
            let url = pr_url.clone();
            pr_header = pr_header
                .cursor_pointer()
                .hover(|s| s.bg(p.sidebar_accent))
                .on_click(cx.listener(move |_, _, _, cx| {
                    Self::open_external_url(&url, cx);
                }));
        }

        let mut title_row = div()
            .id("pr-checks-title-link")
            .debug_selector(|| "pr-checks-title-link".into())
            .flex()
            .items_center()
            .gap_1p5()
            .min_w_0()
            .child(
                div()
                    .flex_none()
                    .px_1p5()
                    .py_0p5()
                    .rounded(crate::ui::RADIUS_XS)
                    .bg(p.sidebar_accent)
                    .font_family(crate::ui::FONT_MONO)
                    .text_size(crate::ui::TEXT_2XS)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.sidebar_accent_foreground)
                    .child(badge_text),
            )
            .when_some(pr.number, |d, num| {
                d.child(
                    div()
                        .flex_none()
                        .font_family(crate::ui::FONT_MONO)
                        .text_size(crate::ui::TEXT_XS)
                        .text_color(p.muted_foreground)
                        .child(format!("#{num}")),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(crate::ui::TEXT_XS)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.sidebar_foreground)
                    .child(if pr.title.is_empty() {
                        self.checks.branch.clone()
                    } else {
                        pr.title.clone()
                    }),
            );

        if !pr_url.is_empty() {
            title_row = title_row
                .cursor_pointer()
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.stop_propagation();
                    Self::open_external_url(&pr_url, cx);
                }));
        }

        let pr_status = pr.status.clone();
        let pr_busy =
            self.checks.loading || self.checks.merging || self.checks.pending_merge.is_some();
        let pr_header =
            pr_header
                .child(title_row)
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .text_size(crate::ui::TEXT_2XS)
                        .child(
                            div()
                                .text_color(p.destructive)
                                .child(text::SUMMARY_FAILED.format(&[("n", &failed.to_string())])),
                        )
                        .child(
                            div().text_color(p.warning).child(
                                text::SUMMARY_PENDING.format(&[("n", &pending.to_string())]),
                            ),
                        )
                        .child(
                            div()
                                .text_color(p.success)
                                .child(text::SUMMARY_PASSED.format(&[("n", &passed.to_string())])),
                        )
                        .when(skipped > 0, |d| {
                            d.child(div().text_color(p.muted_foreground).child(
                                text::SUMMARY_SKIPPED.format(&[("n", &skipped.to_string())]),
                            ))
                        }),
                )
                .when(matches!(pr_status, Status::Open | Status::Draft), |d| {
                    d.child(
                        div()
                            .id("pr-checks-actions")
                            .debug_selector(|| "pr-checks-actions".into())
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .pt_1()
                            .when(pr_status == Status::Open, |row| {
                                row.child(
                                    Button::new("pr-merge-squash")
                                        .debug_selector(|| "pr-merge-squash".into())
                                        .xsmall()
                                        .primary()
                                        .disabled(pr_busy)
                                        .label(text::MERGE_SQUASH.get())
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.merge_pr(
                                                crate::pull_request::PrMergeMethod::Squash,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new("pr-merge-rebase")
                                        .debug_selector(|| "pr-merge-rebase".into())
                                        .xsmall()
                                        .outline()
                                        .disabled(pr_busy)
                                        .label(text::MERGE_REBASE.get())
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.merge_pr(
                                                crate::pull_request::PrMergeMethod::Rebase,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new("pr-merge-commit")
                                        .debug_selector(|| "pr-merge-commit".into())
                                        .xsmall()
                                        .outline()
                                        .disabled(pr_busy)
                                        .label(text::MERGE_COMMIT.get())
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.merge_pr(
                                                crate::pull_request::PrMergeMethod::Merge,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new("pr-convert-draft")
                                        .debug_selector(|| "pr-convert-draft".into())
                                        .xsmall()
                                        .ghost()
                                        .disabled(pr_busy)
                                        .label(text::CONVERT_DRAFT.get())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.toggle_pr_draft(cx);
                                        })),
                                )
                            })
                            .when(pr_status == Status::Draft, |row| {
                                row.child(
                                    Button::new("pr-mark-ready")
                                        .debug_selector(|| "pr-mark-ready".into())
                                        .xsmall()
                                        .primary()
                                        .disabled(pr_busy)
                                        .label(text::MARK_READY.get())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.toggle_pr_draft(cx);
                                        })),
                                )
                            }),
                    )
                });

        let check_rows: Vec<AnyElement> = pr
            .checks
            .iter()
            .enumerate()
            .map(|(i, check)| self.render_check_row(i, check, cx).into_any_element())
            .collect();

        let comment_rows: Vec<AnyElement> = pr
            .review_comments
            .iter()
            .enumerate()
            .map(|(i, comment)| {
                self.render_review_comment_row(i, comment, cx)
                    .into_any_element()
            })
            .collect();

        let checks_section = div()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_size(crate::ui::TEXT_XS)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.sidebar_foreground)
                                    .child(text::CHECKS_SECTION.get()),
                            )
                            .child(crate::ui::badge(
                                p,
                                crate::ui::BadgeTone::Muted,
                                pr.checks.len().to_string(),
                            )),
                    )
                    .when(failed > 0, |d| {
                        d.child(
                            Button::new("pr-select-all-checks")
                                .debug_selector(|| "pr-select-all-checks".into())
                                .ghost()
                                .xsmall()
                                .label(text::SELECT_ALL_FAILED.get())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.select_all_failed_checks(cx);
                                })),
                        )
                    }),
            )
            .when(check_rows.is_empty(), |d| {
                d.child(
                    div()
                        .py_2()
                        .text_size(crate::ui::TEXT_XS)
                        .text_color(p.muted_foreground)
                        .child(text::CHECKS_EMPTY.get()),
                )
            })
            .children(check_rows);

        let comments_section = div()
            .flex()
            .flex_col()
            .gap_1p5()
            .pt_2()
            .border_t_1()
            .border_color(p.sidebar_border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_size(crate::ui::TEXT_XS)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.sidebar_foreground)
                                    .child(text::COMMENTS_SECTION.get()),
                            )
                            .child(crate::ui::badge(
                                p,
                                crate::ui::BadgeTone::Muted,
                                pr.review_comments.len().to_string(),
                            )),
                    )
                    .when(!pr.review_comments.is_empty(), |d| {
                        d.child(
                            Button::new("pr-select-all-comments")
                                .debug_selector(|| "pr-select-all-comments".into())
                                .ghost()
                                .xsmall()
                                .label(text::SELECT_ALL_COMMENTS.get())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.select_all_unresolved_comments(cx);
                                })),
                        )
                    }),
            )
            .when(comment_rows.is_empty(), |d| {
                d.child(
                    div()
                        .py_2()
                        .text_size(crate::ui::TEXT_XS)
                        .text_color(p.muted_foreground)
                        .child(text::COMMENTS_EMPTY.get()),
                )
            })
            .children(comment_rows);

        let selected_total = self.checks.selected_total();
        let fix_label = if selected_total > 0 {
            format!("{} ({selected_total})", text::FIX_WITH_AI.get())
        } else {
            text::FIX_WITH_AI.get().to_owned()
        };
        let no_agent = self.checks.fix_status == Some(text::FIX_NO_AGENT);
        let is_error = no_agent || self.checks.fix_status == Some(text::FIX_FAILED);

        let footer = div()
            .id("pr-fix-footer")
            .debug_selector(|| "pr-fix-footer".into())
            .flex_none()
            .p_2()
            .flex()
            .flex_col()
            .gap_1p5()
            .border_t_1()
            .border_color(p.sidebar_border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_size(crate::ui::TEXT_2XS)
                    .text_color(p.muted_foreground)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(if selected_total > 0 {
                                text::SELECTED_COUNT.format(&[("n", &selected_total.to_string())])
                            } else {
                                text::FIX_QUEUE_HINT.get().to_owned()
                            }),
                    )
                    .when(selected_total > 0, |d| {
                        d.child(
                            div().flex_none().child(
                                Button::new("pr-clear-selection")
                                    .debug_selector(|| "pr-clear-selection".into())
                                    .ghost()
                                    .xsmall()
                                    .label(text::CLEAR_SELECTION.get())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.checks.selected_checks.clear();
                                        this.checks.selected_comments.clear();
                                        this.checks.fix_status = None;
                                        cx.notify();
                                    })),
                            ),
                        )
                    }),
            )
            .child(
                Button::new("pr-fix-with-ai")
                    .debug_selector(|| "pr-fix-with-ai".into())
                    .small()
                    .primary()
                    .icon(Icon::default().data(crate::ui::icons::SPARKLES_SVG))
                    .label(fix_label)
                    .disabled(selected_total == 0)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.send_selected_pr_fixes(cx);
                    })),
            )
            .when_some(self.checks.action_error.as_ref(), |d, error| {
                d.child(
                    div()
                        .debug_selector(|| "pr-merge-error".into())
                        .child(crate::ui::error_banner(p, error.clone())),
                )
            })
            .when_some(self.checks.fix_status, |d, status| {
                d.child(
                    div()
                        .debug_selector(move || {
                            if no_agent {
                                "pr-fix-no-agent".into()
                            } else {
                                "pr-fix-status".into()
                            }
                        })
                        .text_size(crate::ui::TEXT_XS)
                        .text_color(if is_error {
                            p.destructive
                        } else {
                            p.muted_foreground
                        })
                        .child(status.get()),
                )
            });

        div()
            .id("pr-checks-panel")
            .debug_selector(|| "pr-checks-panel".into())
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(pr_header)
            .child(
                div()
                    .id("pr-checks-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(checks_section)
                    .child(comments_section),
            )
            .child(footer)
            .children(self.render_merge_confirmation(window, cx))
            .into_any_element()
    }
}

fn resolve_review_comment_path(repo: &Path, raw: &str) -> Option<std::path::PathBuf> {
    let rel = raw.trim();
    if rel.is_empty()
        || rel.contains('\0')
        || rel.starts_with('/')
        || rel.starts_with('\\')
        || Path::new(rel).is_absolute()
    {
        return None;
    }
    // Reject Windows drive-prefixed paths (e.g. `C:\foo` or `C:foo`) even on Unix hosts.
    if rel.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && rel.as_bytes().get(1) == Some(&b':')
    {
        return None;
    }
    let mut clean_rel = std::path::PathBuf::new();
    for component in Path::new(rel).components() {
        match component {
            std::path::Component::Normal(part) => {
                if part.to_str().is_some_and(|s| s.contains('\\')) {
                    return None;
                }
                clean_rel.push(part);
            }
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => return None,
        }
    }
    if clean_rel.as_os_str().is_empty() {
        return None;
    }
    let joined = repo.join(&clean_rel);
    if let Ok(repo_canon) = krill_proto::os::canonicalize(repo) {
        if joined.symlink_metadata().is_ok() {
            let joined_canon = krill_proto::os::canonicalize(&joined).ok()?;
            if !joined_canon.starts_with(&repo_canon) || joined_canon == repo_canon {
                return None;
            }
        } else {
            for ancestor in joined.ancestors().skip(1) {
                if ancestor.symlink_metadata().is_ok() {
                    let anc_canon = krill_proto::os::canonicalize(ancestor).ok()?;
                    if !anc_canon.starts_with(&repo_canon) {
                        return None;
                    }
                    break;
                }
            }
        }
    }
    Some(joined)
}

fn sanitized_external_url(url: &str) -> Option<String> {
    let clean = crate::terminal::path_link::sanitize_external_url(url)?;
    let is_http = clean
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
        || clean
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"));
    is_http.then_some(clean)
}

#[cfg(test)]
mod checks_tests {
    use super::*;

    #[test]
    fn resolve_review_comment_path_rejects_traversal_absolute_and_escaping_symlinks() {
        let base =
            std::env::temp_dir().join(format!("krill-review-path-test-{}", std::process::id()));
        let repo = base.join("repo");
        let outside = base.join("outside");
        std::fs::remove_dir_all(&base).ok();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(repo.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(outside.join("secret.txt"), "secret\n").unwrap();

        assert_eq!(
            resolve_review_comment_path(&repo, "src/main.rs"),
            Some(repo.join("src/main.rs"))
        );
        assert_eq!(
            resolve_review_comment_path(&repo, "./src/deleted.rs"),
            Some(repo.join("src/deleted.rs"))
        );
        for blocked in [
            "",
            "   ",
            ".",
            "/etc/passwd",
            "../../outside/secret.txt",
            "src/../../outside/secret.txt",
            "C:\\Windows\\win.ini",
            "\\etc\\passwd",
            "src\\..\\secret.txt",
            "src/main.rs\0.txt",
        ] {
            assert_eq!(
                resolve_review_comment_path(&repo, blocked),
                None,
                "blocked review path must be rejected: {blocked:?}"
            );
        }

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.join("secret.txt"), repo.join("escape_file"))
                .unwrap();
            std::os::unix::fs::symlink(&outside, repo.join("escape_dir")).unwrap();
            assert_eq!(resolve_review_comment_path(&repo, "escape_file"), None);
            assert_eq!(
                resolve_review_comment_path(&repo, "escape_dir/secret.txt"),
                None
            );
            assert_eq!(
                resolve_review_comment_path(&repo, "escape_dir/nonexistent.txt"),
                None
            );
        }

        std::fs::remove_dir_all(&base).ok();
    }

    use crate::pull_request::{Action, Runner, Service};
    use std::io;
    use std::path::PathBuf;
    use std::sync::Mutex;

    struct DraftRunner {
        fail: Mutex<bool>,
    }

    impl Runner for DraftRunner {
        fn run(&self, _: &Path, _: &str, _: Action) -> io::Result<Status> {
            Ok(Status::Open)
        }

        fn inspect_pr(&self, _: &Path, _: &str) -> io::Result<PrInspection> {
            Ok(PrInspection {
                status: Status::Draft,
                number: Some(7),
                title: "Draft toggle".into(),
                url: "https://github.com/acme/krill/pull/7".into(),
                ..PrInspection::default()
            })
        }

        fn set_pr_draft(&self, _: &Path, _: &str, _: bool) -> io::Result<()> {
            if *self.fail.lock().unwrap() {
                Err(io::Error::new(io::ErrorKind::TimedOut, "timed out"))
            } else {
                Ok(())
            }
        }
    }

    #[gpui::test]
    fn toggle_pr_draft_formats_action_error_and_clears_on_retry(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.update(|cx| crate::i18n::set_language(crate::i18n::Language::En, cx));
        let runner = Arc::new(DraftRunner {
            fail: Mutex::new(true),
        });
        let service = Arc::new(Service::new(runner.clone()));
        let (view, cx) = cx.add_window_view(|_, cx| {
            let mut panel = Panel::unconnected(PathBuf::from("/fake/worktree"), cx);
            panel.set_pr_service(service);
            panel.set_checks_branch("feature/draft");
            panel.checks.inspection = Some(PrInspection {
                status: Status::Open,
                number: Some(7),
                title: "Draft toggle".into(),
                url: "https://github.com/acme/krill/pull/7".into(),
                ..PrInspection::default()
            });
            panel.tab = PanelTab::Checks;
            panel
        });
        cx.run_until_parked();

        cx.update(|_, cx| view.update(cx, Panel::toggle_pr_draft));
        cx.run_until_parked();
        view.read_with(cx, |panel, _| {
            assert!(panel.checks.fix_status.is_none());
            let err = panel.checks.action_error.as_deref().unwrap();
            assert!(
                !err.contains("{reason}"),
                "placeholder must be formatted: {err}"
            );
            assert!(err.contains(text::TIMED_OUT.get()), "{err}");
        });

        *runner.fail.lock().unwrap() = false;
        cx.update(|_, cx| view.update(cx, Panel::toggle_pr_draft));
        view.read_with(cx, |panel, _| {
            assert!(
                panel.checks.action_error.is_none(),
                "starting a retry must clear the stale action error immediately"
            );
        });
        cx.run_until_parked();
        view.read_with(cx, |panel, _| {
            assert!(panel.checks.action_error.is_none());
            assert_eq!(panel.checks.fix_status, Some(text::ACTION_SUCCESS));
        });
    }

    #[test]
    fn sanitized_external_url_allows_only_safe_http_urls() {
        assert_eq!(
            sanitized_external_url("  https://github.com/acme/krill/pull/42  ").as_deref(),
            Some("https://github.com/acme/krill/pull/42")
        );
        assert_eq!(
            sanitized_external_url("http://example.com/checks/1").as_deref(),
            Some("http://example.com/checks/1")
        );
        for blocked in [
            "",
            "   ",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,<script>alert(1)</script>",
            "mailto:attacker@example.com",
            "https://github.com/acme/krill\nnewline",
            "https://github.com/acme/\u{202E}krill",
        ] {
            assert_eq!(sanitized_external_url(blocked), None, "{blocked:?}");
        }
    }
}
