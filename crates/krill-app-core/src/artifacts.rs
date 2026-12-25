//! Artifact library (Orca `ArtifactsPage` UI/UX parity).
//! Fetch only on open, refresh, and pagination; no watcher or polling.
//! UI/design adapted from Orca (src/renderer/src/components/artifacts/ArtifactsPage.tsx).
//! Copyright (c) 2026 Lovecast Inc., MIT License; implemented here in Rust.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use gpui::{
    ClipboardItem, Context, Entity, EventEmitter, FocusHandle, FontWeight, KeyDownEvent,
    SharedString, Subscription, Task, Window, div, prelude::*, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState};
use gpui_component::{Disableable as _, IconName, Sizable as _};
use serde::Deserialize;

use crate::i18n::catalog::artifacts as text;
use crate::ui;

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Artifact {
    pub slug: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub original_file_name: Option<String>,
    #[serde(default)]
    pub source_content_type: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub retention_days: Option<u16>,
    #[serde(default)]
    pub byte_size: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub artifact: Artifact,
    pub share_url: String,
}

impl Item {
    #[must_use]
    pub fn title(&self) -> &str {
        self.artifact
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.artifact
                    .original_file_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or(&self.artifact.slug)
    }

    #[must_use]
    pub fn is_markdown(&self) -> bool {
        if self
            .artifact
            .source_content_type
            .as_deref()
            .is_some_and(|ct| ct.trim().to_ascii_lowercase().starts_with("text/markdown"))
        {
            return true;
        }
        let ext = Path::new(
            self.artifact
                .original_file_name
                .as_deref()
                .or(self.artifact.title.as_deref())
                .unwrap_or_default()
                .trim(),
        )
        .extension()
        .and_then(|e| e.to_str());
        ext.is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
    }

    #[must_use]
    pub fn type_label(&self) -> &'static str {
        if self.is_markdown() {
            "Markdown"
        } else {
            "HTML"
        }
    }

    #[must_use]
    pub fn matches(&self, query: &str) -> bool {
        let haystack = format!(
            "{} {} {} {}",
            self.title(),
            self.artifact
                .original_file_name
                .as_deref()
                .unwrap_or_default(),
            self.artifact.slug,
            self.type_label(),
        )
        .to_lowercase();
        query.split_whitespace().all(|term| haystack.contains(term))
    }

    #[must_use]
    pub fn sanitized_share_url(&self) -> Option<String> {
        crate::terminal::path_link::sanitize_http_url(&self.share_url)
    }

    #[must_use]
    pub fn openable(&self) -> bool {
        self.sanitized_share_url().is_some()
    }
}

/// Format byte sizes in Orca's compact table style (`450 B`, `1.2 KB`, `14 KB`, `2.4 MB`).
#[must_use]
pub fn format_byte_size(byte_size: Option<u64>) -> String {
    let Some(bytes) = byte_size else {
        return "—".into();
    };
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    if bytes < 1024 * 1024 {
        if bytes >= 10 * 1024 {
            let kb = (bytes + 512) / 1024;
            return format!("{kb} KB");
        }
        let tenths = (bytes * 10 + 512) / 1024;
        return format!("{}.{} KB", tenths / 10, tenths % 10);
    }
    let tenths = (bytes * 10 + 512 * 1024) / (1024 * 1024);
    format!("{}.{} MB", tenths / 10, tenths % 10)
}

/// 시간대가 있는 시각은 기기의 현지 날짜·시각으로, 날짜만 있는 값은 그대로 표시한다.
#[must_use]
pub fn format_timestamp_short(value: Option<&str>) -> String {
    let Some(raw) = value.map(str::trim).filter(|s| !s.is_empty()) else {
        return "—".into();
    };
    if let Some(local) =
        krill_proto::time::parse_reset_epoch(raw).and_then(crate::local_time::format_timestamp)
    {
        return local;
    }
    raw.to_owned()
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    pub artifacts: Vec<Item>,
    pub next_cursor: Option<String>,
}

pub type Call = Arc<dyn Fn(Option<String>) -> Result<Page, String> + Send + Sync>;
pub type DeleteCall = Arc<dyn Fn(String) -> Result<(), String> + Send + Sync>;

fn cli_call(state: Option<PathBuf>) -> Call {
    Arc::new(move |cursor| {
        let exe = krill_proto::daemon::sibling_exe("krill").map_err(|e| e.to_string())?;
        list_command(
            &mut crate::platform::background_command(exe),
            state.as_deref(),
            cursor,
        )
    })
}

fn cli_delete_call(state: Option<PathBuf>) -> DeleteCall {
    Arc::new(move |slug| {
        let exe = krill_proto::daemon::sibling_exe("krill").map_err(|e| e.to_string())?;
        delete_command(
            &mut crate::platform::background_command(exe),
            state.as_deref(),
            &slug,
        )
    })
}

fn command_error(prefix: &str, output: &std::process::Output) -> String {
    if let Ok(parsed) =
        serde_json::from_slice::<krill_proto::artifacts::ErrorOutput>(&output.stdout)
    {
        let message = parsed.error.message.trim();
        if !message.is_empty() {
            return message.to_owned();
        }
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if !stderr.is_empty() {
        return stderr;
    }
    format!("{prefix}: {}", output.status)
}

fn list_command(
    command: &mut Command,
    state: Option<&Path>,
    cursor: Option<String>,
) -> Result<Page, String> {
    command.args(["artifacts", "list", "--json"]);
    if let Some(dir) = state {
        command.env("KRILL_STATE_DIR", dir);
    }
    if let Some(cursor) = cursor {
        command.arg("--cursor").arg(cursor);
    }
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(command_error("krill artifacts", &output));
    }
    serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())
}

fn delete_command(command: &mut Command, state: Option<&Path>, slug: &str) -> Result<(), String> {
    command.args(["artifacts", "delete", slug, "--json"]);
    if let Some(dir) = state {
        command.env("KRILL_STATE_DIR", dir);
    }
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(command_error("krill artifacts delete", &output));
    }
    Ok(())
}

#[derive(Debug)]
pub struct Close;

#[derive(Debug, Clone, PartialEq, Eq)]
enum ArmedDelete {
    Row(String),
    Detail(String),
}

#[derive(Clone, Debug)]
struct PresentedRow {
    slug: String,
    title: String,
    type_label: &'static str,
    size_label: String,
    updated_label: String,
    expires_label: String,
    search_haystack: String,
}

const ARTIFACTS_API_URL_ENV: &str = "KRILL_ARTIFACTS_API_URL";

fn load_cached_page(dir: &Path) -> Option<Page> {
    let origin = std::env::var(ARTIFACTS_API_URL_ENV).ok();
    load_cached_page_with_origin(dir, origin.as_deref())
}

fn load_cached_page_with_origin(dir: &Path, api_url_override: Option<&str>) -> Option<Page> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct CachedList {
        #[serde(default)]
        api_origin: String,
        #[serde(default)]
        artifacts: Vec<Item>,
        #[serde(default)]
        next_cursor: Option<String>,
    }

    let raw = std::fs::read(dir.join("artifact-list-cache.json")).ok()?;
    let cached: CachedList = serde_json::from_slice(&raw).ok()?;
    let expected_origin = api_url_override
        .map(|s| s.trim().trim_end_matches('/').to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "https://share.krill.page".to_owned());
    if !cached.api_origin.is_empty() && cached.api_origin.trim_end_matches('/') != expected_origin {
        return None;
    }
    Some(Page {
        artifacts: cached.artifacts,
        next_cursor: cached.next_cursor,
    })
}

/// Always available, including before the first artifact is published.
#[expect(clippy::struct_excessive_bools, reason = "UI view state flags")]
pub struct View {
    focus: FocusHandle,
    state_dir: Option<PathBuf>,
    sharing_enabled: bool,
    input: Option<Entity<InputState>>,
    input_sub: Option<Subscription>,
    query: String,
    items: Vec<Item>,
    rows: Vec<PresentedRow>,
    rows_rev: u64,
    filtered_indices: Vec<usize>,
    filtered_key: (u64, String),
    list_state: gpui::ListState,
    #[cfg(test)]
    rendered_row_count: std::cell::Cell<usize>,
    next: Option<String>,
    selected_slug: Option<String>,
    armed_delete: Option<ArmedDelete>,
    detail: Option<detail::DetailState>,
    detail_task: Option<Task<()>>,
    copied_slug: Option<String>,
    deleting_slug: Option<String>,
    retention_slug: Option<String>,
    default_retention_days: u16,
    retention_call: retention::RetentionCall,
    retention_task: Option<Task<()>>,
    error: Option<String>,
    loading: bool,
    slow_load: bool,
    list_generation: u64,
    call: Call,
    delete_call: DeleteCall,
    task: Option<Task<()>>,
    delete_task: Option<Task<()>>,
    loading_feedback: Option<Task<()>>,
    focus_search: bool,
    language: crate::i18n::Language,
}

impl EventEmitter<Close> for View {}

impl std::fmt::Debug for View {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Artifacts")
            .field("items", &self.items.len())
            .field("selected_slug", &self.selected_slug)
            .field("loading", &self.loading)
            .finish_non_exhaustive()
    }
}

impl View {
    pub fn new(state: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        Self::with_calls(
            cli_call(state.clone()),
            cli_delete_call(state.clone()),
            state,
            cx,
        )
    }

    pub fn with_call(call: Call, cx: &mut Context<Self>) -> Self {
        Self::with_calls(call, Arc::new(|_| Ok(())), None, cx)
    }

    pub fn with_calls(
        call: Call,
        delete_call: DeleteCall,
        state_dir: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Self {
        let sharing_enabled = state_dir
            .as_deref()
            .is_none_or(krill_proto::artifacts::sharing_enabled);
        let cached_page = state_dir.as_deref().and_then(load_cached_page);
        let mut view = Self {
            focus: cx.focus_handle(),
            default_retention_days: state_dir
                .as_deref()
                .and_then(|dir| krill_proto::artifacts::default_retention_days(dir).ok())
                .unwrap_or(krill_proto::artifacts::DEFAULT_RETENTION_DAYS),
            retention_call: retention::cli_retention_call(state_dir.clone()),
            retention_slug: None,
            retention_task: None,
            state_dir,
            sharing_enabled,
            input: None,
            input_sub: None,
            query: String::new(),
            items: cached_page
                .as_ref()
                .map(|p| p.artifacts.clone())
                .unwrap_or_default(),
            rows: Vec::new(),
            rows_rev: 0,
            filtered_indices: Vec::new(),
            filtered_key: (u64::MAX, String::new()),
            list_state: gpui::ListState::new(0, gpui::ListAlignment::Top, px(240.)),
            #[cfg(test)]
            rendered_row_count: std::cell::Cell::new(0),
            next: cached_page.and_then(|p| p.next_cursor),
            selected_slug: None,
            armed_delete: None,
            detail: None,
            detail_task: None,
            copied_slug: None,
            deleting_slug: None,
            error: None,
            loading: false,
            slow_load: false,
            list_generation: 0,
            call,
            delete_call,
            task: None,
            delete_task: None,
            loading_feedback: None,
            focus_search: true,
            language: crate::i18n::language(),
        };
        view.rebuild_rows();
        view.load(false, cx);
        view
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    #[must_use]
    pub fn selected_slug(&self) -> Option<&str> {
        self.selected_slug.as_deref()
    }

    pub(super) fn rebuild_rows(&mut self) {
        self.rows_rev = self.rows_rev.wrapping_add(1);
        self.rows = self
            .items
            .iter()
            .map(|item| {
                let title = item.title().to_owned();
                let type_label = item.type_label();
                let search_haystack = format!(
                    "{} {} {} {}",
                    title,
                    item.artifact
                        .original_file_name
                        .as_deref()
                        .unwrap_or_default(),
                    item.artifact.slug,
                    type_label,
                )
                .to_lowercase();
                PresentedRow {
                    slug: item.artifact.slug.clone(),
                    title,
                    type_label,
                    size_label: format_byte_size(item.artifact.byte_size),
                    updated_label: format_timestamp_short(item.artifact.updated_at.as_deref()),
                    expires_label: retention::expiration_label(&item.artifact),
                    search_haystack,
                }
            })
            .collect();
        self.sync_filtered_rows();
    }

    fn sync_filtered_rows(&mut self) {
        if self.filtered_key.0 == self.rows_rev && self.filtered_key.1 == self.query {
            return;
        }
        let terms: Vec<&str> = self.query.split_whitespace().collect();
        self.filtered_indices.clear();
        for (index, row) in self.rows.iter().enumerate() {
            if terms.iter().all(|term| row.search_haystack.contains(term)) {
                self.filtered_indices.push(index);
            }
        }
        self.filtered_key.0 = self.rows_rev;
        self.filtered_key.1.clone_from(&self.query);
        self.list_state.reset(self.filtered_indices.len());
    }

    fn render_artifact_row(
        &self,
        index: usize,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let Some(row) = self.rows.get(index) else {
            return div().into_any_element();
        };
        let Some(item) = self.items.get(index) else {
            return div().into_any_element();
        };
        #[cfg(test)]
        self.rendered_row_count
            .set(self.rendered_row_count.get().saturating_add(1));
        let open = item.share_url.clone();
        let copy = open.clone();
        let slug = row.slug.clone();
        let slug_select = slug.clone();
        let slug_copy = slug.clone();
        let slug_delete = slug.clone();
        let is_selected = self.selected_slug.as_deref() == Some(slug.as_str());
        let is_copied = self.copied_slug.as_deref() == Some(slug.as_str());
        let is_deleting = self.deleting_slug.as_deref() == Some(slug.as_str());
        let id = format!("artifact-row-{index}");
        let selector = id.clone();

        div()
            .id(id)
            .debug_selector(move || selector.clone())
            .w_full()
            .flex_none()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(p.border)
            .cursor_pointer()
            .when(is_selected, |d| d.bg(p.accent.opacity(0.6)))
            .hover(|s| {
                s.bg(if is_selected {
                    p.accent.opacity(0.6)
                } else {
                    p.muted.opacity(0.25)
                })
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.select_slug(Some(slug_select.clone()), cx);
            }))
            .child(
                div()
                    .flex_1()
                    .min_w(px(120.))
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_size(ui::TEXT_SM)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.foreground)
                            .truncate()
                            .child(row.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(ui::TEXT_XS)
                            .text_color(p.muted_foreground)
                            .truncate()
                            .child(item.share_url.clone()),
                    ),
            )
            .child(
                div()
                    .w(px(84.))
                    .flex_none()
                    .text_size(ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .truncate()
                    .child(row.type_label),
            )
            .child(
                div()
                    .w(px(72.))
                    .flex_none()
                    .text_size(ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .truncate()
                    .child(row.size_label.clone()),
            )
            .child(
                div()
                    .w(px(136.))
                    .flex_none()
                    .text_size(ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .truncate()
                    .child(row.updated_label.clone()),
            )
            .child(
                div()
                    .w(px(136.))
                    .flex_none()
                    .text_size(ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .truncate()
                    .child(row.expires_label.clone()),
            )
            .child(
                div()
                    .w(gpui::rems(13.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_1()
                    .child(
                        ui::button_with_reserved_label(
                            format!("artifact-copy-{index}"),
                            text::COPY.get(),
                            crate::i18n::link_ui::COPIED_LINK.get(),
                            is_copied,
                        )
                        .small()
                        .ghost()
                        .debug_selector(move || format!("artifact-copy-{index}"))
                        .disabled(!item.openable())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.armed_delete = None;
                            cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                            this.copied_slug = Some(slug_copy.clone());
                            cx.notify();
                        })),
                    )
                    .child(
                        ui::secondary(format!("artifact-open-{index}"), text::OPEN.get())
                            .debug_selector(move || format!("artifact-open-{index}"))
                            .disabled(!item.openable())
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                if let Some(clean) =
                                    crate::terminal::path_link::sanitize_http_url(&open)
                                {
                                    cx.open_url(&clean);
                                }
                            }),
                    )
                    .child({
                        let row_delete_armed = self.armed_delete.as_ref()
                            == Some(&ArmedDelete::Row(slug_delete.clone()));
                        let out_slug = slug_delete.clone();
                        ui::button_with_tooltip(
                            (if row_delete_armed {
                                Button::new(format!("artifact-delete-{index}")).danger()
                            } else {
                                Button::new(format!("artifact-delete-{index}")).ghost()
                            })
                            .small()
                            .debug_selector(move || format!("artifact-delete-{index}"))
                            .icon(IconName::Delete)
                            .disabled(is_deleting)
                            .when(row_delete_armed, |btn| {
                                btn.on_mouse_down_out(cx.listener(move |this, _, _, cx| {
                                    if this.armed_delete.as_ref()
                                        == Some(&ArmedDelete::Row(out_slug.clone()))
                                    {
                                        this.armed_delete = None;
                                        cx.notify();
                                    }
                                }))
                            })
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.activate_row_delete(slug_delete.clone(), cx);
                                },
                            )),
                            format!("artifact-delete-{index}"),
                            if row_delete_armed {
                                crate::i18n::catalog::settings::CONFIRM_AGAIN.get()
                            } else {
                                text::DELETE.get()
                            },
                        )
                    }),
            )
            .into_any_element()
    }

    pub fn on_hide(&mut self, cx: &mut Context<Self>) {
        self.armed_delete = None;
        self.copied_slug = None;
        cx.notify();
    }

    pub fn reopen(&mut self, cx: &mut Context<Self>) {
        self.armed_delete = None;
        self.copied_slug = None;
        self.focus_search = self.selected_slug.is_none();
        if let Some(dir) = &self.state_dir {
            self.sharing_enabled = krill_proto::artifacts::sharing_enabled(dir);
            if let Ok(days) = krill_proto::artifacts::default_retention_days(dir) {
                self.default_retention_days = days;
            }
        }
        self.sync_from_disk_cache(cx);
        if self.loading || self.deleting_slug.is_some() {
            cx.notify();
        } else {
            self.load(false, cx);
        }
    }

    pub fn sync_from_disk_cache(&mut self, cx: &mut Context<Self>) {
        if self.deleting_slug.is_some() {
            return;
        }
        let Some(dir) = &self.state_dir else {
            return;
        };
        let Some(cached) = load_cached_page(dir) else {
            return;
        };
        if !cached.artifacts.is_empty() || self.items.is_empty() {
            self.items = cached.artifacts;
            self.next = cached.next_cursor;
            if let Some(sel) = &self.selected_slug
                && !self.items.iter().any(|i| &i.artifact.slug == sel)
            {
                self.selected_slug = None;
                self.detail = None;
                self.detail_task = None;
            }
            self.rebuild_rows();
            cx.notify();
        }
    }

    pub fn select_slug(&mut self, slug: Option<String>, cx: &mut Context<Self>) {
        self.armed_delete = None;
        let Some(slug) = slug else {
            self.selected_slug = None;
            self.detail = None;
            self.detail_task = None;
            cx.notify();
            return;
        };
        let item = self.items.iter().find(|i| i.artifact.slug == slug);
        let is_markdown = item.is_some_and(Item::is_markdown);
        let openable = item.is_some_and(Item::openable);
        let share_url = item.map(|i| i.share_url.clone()).unwrap_or_default();
        let tab = if is_markdown {
            detail::DetailTab::Preview
        } else {
            detail::DetailTab::Source
        };
        self.selected_slug = Some(slug.clone());
        if let Some(dir) = self.state_dir.clone() {
            self.detail = Some(detail::DetailState {
                slug: slug.clone(),
                tab,
                content: detail::DetailContent {
                    loading_remote: openable,
                    ..Default::default()
                },
            });
            self.detail_task = Some(cx.spawn(async move |this, cx| {
                let target_slug = slug.clone();
                let local = cx
                    .background_executor()
                    .spawn(async move { detail::local_source_for_slug(&dir, &target_slug) })
                    .await;
                let has_local_text = local
                    .as_ref()
                    .and_then(|(_, _, text, _)| text.as_ref())
                    .is_some();
                let need_remote = !has_local_text && openable;
                let keep_going = this
                    .update(cx, |this, cx| {
                        if this.selected_slug.as_deref() != Some(slug.as_str()) {
                            return false;
                        }
                        if let Some(state) = &mut this.detail {
                            if let Some((path, exists, text, truncated)) = local {
                                state.content.local_path = Some(path);
                                state.content.local_exists = exists;
                                state.content.text = text;
                                state.content.truncated = truncated;
                            }
                            state.content.loading_remote = need_remote;
                            cx.notify();
                        }
                        need_remote
                    })
                    .unwrap_or(false);
                if !keep_going {
                    return;
                }
                let remote = cx
                    .background_executor()
                    .spawn(async move { detail::fetch_remote_raw(&share_url) })
                    .await;
                this.update(cx, |this, cx| {
                    if this.selected_slug.as_deref() != Some(slug.as_str()) {
                        return;
                    }
                    if let Some(state) = &mut this.detail {
                        if let Some((text, truncated)) = remote {
                            state.content.text = Some(text);
                            state.content.truncated = truncated;
                        }
                        state.content.loading_remote = false;
                        cx.notify();
                    }
                })
                .ok();
            }));
        } else {
            self.detail = Some(detail::DetailState {
                slug,
                tab,
                content: detail::DetailContent::default(),
            });
            self.detail_task = None;
        }
        cx.notify();
    }

    pub fn clear_search(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        self.armed_delete = None;
        self.query.clear();
        if let Some(input) = &self.input
            && let Some(window) = window
        {
            input.update(cx, |input, cx| {
                input.set_value(String::new(), window, cx);
            });
        }
        cx.notify();
    }

    pub fn handle_escape(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        if self.armed_delete.take().is_some() {
            cx.notify();
            return;
        }
        // Detail view replaces the list and hides the search bar, so Escape must leave detail first
        // while keeping the user's search filter intact.
        if self.selected_slug.is_some() {
            self.select_slug(None, cx);
            return;
        }
        if !self.query.is_empty() {
            self.clear_search(window, cx);
            return;
        }
        cx.emit(Close);
    }

    pub fn toggle_sharing(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.armed_delete = None;
        let Some(dir) = self.state_dir.clone() else {
            self.sharing_enabled = enabled;
            cx.notify();
            return;
        };
        let res = if enabled {
            krill_proto::artifacts::enable_sharing(&dir)
        } else {
            krill_proto::artifacts::disable_sharing(&dir)
        };
        match res {
            Ok(()) => {
                self.sharing_enabled = enabled;
                self.error = None;
            }
            Err(err) => {
                self.error = Some(err.to_string());
            }
        }
        cx.notify();
    }

    fn activate_row_delete(&mut self, slug: String, cx: &mut Context<Self>) {
        if self.armed_delete.as_ref() == Some(&ArmedDelete::Row(slug.clone())) {
            self.armed_delete = None;
            self.delete_artifact(slug, cx);
        } else {
            self.armed_delete = Some(ArmedDelete::Row(slug));
            cx.notify();
        }
    }

    fn activate_detail_delete(&mut self, slug: String, cx: &mut Context<Self>) {
        if self.armed_delete.as_ref() == Some(&ArmedDelete::Detail(slug.clone())) {
            self.armed_delete = None;
            self.delete_artifact(slug, cx);
        } else {
            self.armed_delete = Some(ArmedDelete::Detail(slug));
            cx.notify();
        }
    }

    pub(crate) fn input_is_composing(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let app: &mut gpui::App = cx;
        self.input
            .as_ref()
            .is_some_and(|input| crate::jump::entity_input_is_composing(input, window, app))
    }

    pub fn delete_artifact(&mut self, slug: String, cx: &mut Context<Self>) {
        self.armed_delete = None;
        if self.deleting_slug.is_some() || self.retention_slug.is_some() {
            return;
        }
        self.list_generation = self.list_generation.wrapping_add(1);
        let generation = self.list_generation;
        self.task = None;
        self.loading = false;
        self.slow_load = false;
        self.loading_feedback = None;
        let call = self.delete_call.clone();
        self.deleting_slug = Some(slug.clone());
        self.error = None;
        self.delete_task = Some(cx.spawn(async move |this, cx| {
            let slug_for_call = slug.clone();
            let result = cx
                .background_executor()
                .spawn(async move { call(slug_for_call) })
                .await;
            this.update(cx, |this, cx| {
                if this.list_generation != generation {
                    return;
                }
                this.deleting_slug = None;
                match result {
                    Ok(()) => {
                        this.items.retain(|i| i.artifact.slug != slug);
                        this.rebuild_rows();
                        if this.selected_slug.as_deref() == Some(slug.as_str()) {
                            this.selected_slug = None;
                            this.detail = None;
                            this.detail_task = None;
                        }
                    }
                    Err(err) => {
                        this.error = Some(err);
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn load(&mut self, more: bool, cx: &mut Context<Self>) {
        self.armed_delete = None;
        if self.loading
            || self.deleting_slug.is_some()
            || self.retention_slug.is_some()
            || (more && self.next.is_none())
        {
            return;
        }
        if let Some(dir) = &self.state_dir {
            self.sharing_enabled = krill_proto::artifacts::sharing_enabled(dir);
        }
        self.list_generation = self.list_generation.wrapping_add(1);
        let generation = self.list_generation;
        let cursor = more.then(|| self.next.clone()).flatten();
        let requested_cursor = cursor.clone();
        let call = self.call.clone();
        self.loading = true;
        self.slow_load = false;
        self.error = None;
        self.loading_feedback = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(1))
                .await;
            this.update(cx, |this, cx| {
                if this.list_generation == generation {
                    this.slow_load = this.loading;
                    cx.notify();
                }
            })
            .ok();
        }));
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { call(cursor) })
                .await;
            this.update(cx, |this, cx| {
                if this.list_generation != generation {
                    return;
                }
                this.loading = false;
                this.slow_load = false;
                this.loading_feedback = None;
                match result {
                    Ok(page) => {
                        if !more {
                            this.items.clear();
                        }
                        for item in page.artifacts {
                            if let Some(existing) = this
                                .items
                                .iter_mut()
                                .find(|i| i.artifact.slug == item.artifact.slug)
                            {
                                *existing = item;
                            } else {
                                this.items.push(item);
                            }
                        }
                        if let Some(sel) = &this.selected_slug
                            && !this.items.iter().any(|i| &i.artifact.slug == sel)
                        {
                            this.selected_slug = None;
                            this.detail = None;
                            this.detail_task = None;
                        }
                        this.rebuild_rows();
                        // A repeated cursor must not leave a misleading endless Load more button.
                        this.next = page
                            .next_cursor
                            .filter(|c| !c.is_empty() && requested_cursor.as_ref() != Some(c));
                    }
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn render_error_banner(&self, p: &ui::Palette, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let error = self.error.as_ref()?;
        Some(
            div().px_5().pb_3().child(
                div()
                    .id("artifacts-error-banner")
                    .debug_selector(|| "artifacts-error-banner".into())
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .rounded(ui::RADIUS_MD)
                    .border_1()
                    .border_color(p.destructive.opacity(0.35))
                    .bg(p.destructive.opacity(0.1))
                    .px_3()
                    .py_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_size(ui::TEXT_XS)
                            .text_color(p.destructive)
                            .child(error.clone()),
                    )
                    .child(
                        ui::secondary("artifacts-retry", text::RETRY.get())
                            .debug_selector(|| "artifacts-retry".into())
                            .flex_none()
                            .disabled(
                                self.loading
                                    || self.deleting_slug.is_some()
                                    || self.retention_slug.is_some(),
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.load(false, cx))),
                    ),
            ),
        )
    }

    fn render_skeleton(p: &ui::Palette) -> gpui::Stateful<gpui::Div> {
        let skel_row = |idx: usize| {
            div()
                .id(SharedString::from(format!("artifacts-skeleton-row-{idx}")))
                .h(px(40.))
                .w_full()
                .flex()
                .items_center()
                .gap_3()
                .px_3()
                .border_b_1()
                .border_color(p.border.opacity(0.6))
                .child(
                    div()
                        .flex_1()
                        .h(px(12.))
                        .rounded(ui::RADIUS_SM)
                        .bg(p.muted.opacity(0.5)),
                )
                .child(
                    div()
                        .w(px(72.))
                        .h(px(12.))
                        .rounded(ui::RADIUS_SM)
                        .bg(p.muted.opacity(0.4)),
                )
                .child(
                    div()
                        .w(px(56.))
                        .h(px(12.))
                        .rounded(ui::RADIUS_SM)
                        .bg(p.muted.opacity(0.4)),
                )
                .child(
                    div()
                        .w(px(88.))
                        .h(px(12.))
                        .rounded(ui::RADIUS_SM)
                        .bg(p.muted.opacity(0.4)),
                )
                .child(
                    div()
                        .w(px(88.))
                        .h(px(12.))
                        .rounded(ui::RADIUS_SM)
                        .bg(p.muted.opacity(0.4)),
                )
        };
        div()
            .id("artifacts-loading")
            .debug_selector(|| "artifacts-loading".into())
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_3()
            .px_5()
            .pb_5()
            .child(
                div()
                    .text_size(ui::TEXT_XS)
                    .text_color(p.muted_foreground)
                    .child(text::LOADING.get()),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .rounded(ui::RADIUS_MD)
                    .border_1()
                    .border_color(p.border)
                    .bg(p.muted.opacity(0.2))
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .child(Self::render_table_header(p))
                    .child(skel_row(0))
                    .child(skel_row(1))
                    .child(skel_row(2))
                    .child(skel_row(3)),
            )
    }

    fn render_empty_state(
        &self,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let publishing_blocked = !self.sharing_enabled;
        let has_more = self.next.is_some();

        let (heading, description) = if publishing_blocked {
            (
                text::PUBLISHING_OFF_HEADING.get(),
                text::PUBLISHING_OFF_DESC.get(),
            )
        } else if has_more {
            (text::MORE_HEADING.get(), text::MORE_DESC.get())
        } else {
            (text::EMPTY_HEADING.get(), text::EMPTY_DESC.get())
        };

        let mut container = div()
            .id("artifacts-empty")
            .debug_selector(|| "artifacts-empty".into())
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .px_6()
            .text_center()
            .child(ui::icons::svg_box(
                ui::icons::FILES_SVG,
                32.0,
                p.muted_foreground,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .text_size(ui::TEXT_LG)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.foreground)
                            .child(heading),
                    )
                    .child(
                        div()
                            .max_w(px(384.))
                            .text_size(ui::TEXT_XS)
                            .text_color(p.muted_foreground)
                            .child(description),
                    ),
            );

        if publishing_blocked {
            container = container.child(
                ui::secondary("artifacts-enable-sharing", text::ENABLE_SHARING.get())
                    .debug_selector(|| "artifacts-enable-sharing".into())
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_sharing(true, cx))),
            );
        } else if has_more {
            container = container.child(
                ui::secondary("artifacts-more", text::MORE.get())
                    .debug_selector(|| "artifacts-more".into())
                    .disabled(
                        self.loading
                            || self.deleting_slug.is_some()
                            || self.retention_slug.is_some(),
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.load(true, cx))),
            );
        }

        container
    }

    fn render_table_header(p: &ui::Palette) -> gpui::Div {
        div()
            .h(px(32.))
            .w_full()
            .flex_none()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .border_b_1()
            .border_color(p.border)
            .bg(p.muted.opacity(0.4))
            .text_size(ui::TEXT_XS)
            .font_weight(FontWeight::MEDIUM)
            .text_color(p.muted_foreground)
            .child(
                div()
                    .flex_1()
                    .min_w(px(120.))
                    .truncate()
                    .child(text::COL_NAME.get()),
            )
            .child(div().w(px(84.)).flex_none().child(text::COL_TYPE.get()))
            .child(div().w(px(72.)).flex_none().child(text::COL_SIZE.get()))
            .child(div().w(px(136.)).flex_none().child(text::COL_UPDATED.get()))
            .child(div().w(px(136.)).flex_none().child(text::COL_EXPIRES.get()))
            .child(
                div()
                    .w(gpui::rems(13.))
                    .flex_none()
                    .flex()
                    .justify_end()
                    .child(text::COL_ACTIONS.get()),
            )
    }
}

impl Render for View {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = ui::palette(cx);
        if self.input.is_none() && cx.has_global::<gpui_component::Theme>() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(text::SEARCH.get()));
            self.input_sub = Some(cx.subscribe(
                &input,
                |this, input, event: &gpui_component::input::InputEvent, cx| {
                    if matches!(event, gpui_component::input::InputEvent::Change) {
                        this.query = input.read(cx).value().to_lowercase();
                        cx.notify();
                    }
                },
            ));
            self.input = Some(input);
        }
        let language_changed = self.language != crate::i18n::language();
        self.language = crate::i18n::language();
        if language_changed {
            self.rebuild_rows();
        }
        if let Some(input) = &self.input {
            if language_changed || self.focus_search {
                input.update(cx, |input, cx| {
                    if language_changed {
                        input.set_placeholder(text::SEARCH.get(), window, cx);
                    }
                    if self.focus_search {
                        input.focus(window, cx);
                    }
                });
            }
            self.focus_search = false;
        }

        let selected_item = self
            .selected_slug
            .as_deref()
            .and_then(|slug| self.items.iter().find(|i| i.artifact.slug == slug))
            .cloned();

        // Toolbar (ArtifactListToolbar)
        let toolbar = div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .children(self.input.as_ref().map(|input| {
                        div()
                            .id("artifacts-search")
                            .debug_selector(|| "artifacts-search".into())
                            .w(px(224.))
                            .max_w_full()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(div().flex_1().min_w_0().child(Input::new(input).small()))
                            .when(!self.query.is_empty(), |d| {
                                d.child(ui::button_with_tooltip(
                                    Button::new("artifacts-search-clear")
                                        .small()
                                        .ghost()
                                        .debug_selector(|| "artifacts-search-clear".into())
                                        .icon(IconName::Close)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.clear_search(Some(window), cx);
                                        })),
                                    "artifacts-search-clear",
                                    crate::i18n::catalog::settings::SEARCH_CLEAR.get(),
                                ))
                            })
                    }))
                    .child(
                        ui::secondary("artifacts-refresh", text::REFRESH.get())
                            .debug_selector(|| "artifacts-refresh".into())
                            .disabled(
                                self.loading
                                    || self.deleting_slug.is_some()
                                    || self.retention_slug.is_some(),
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.load(false, cx))),
                    ),
            )
            .child(self.render_inline_retention_control(None, p, cx));

        let main_body = if self.slow_load && self.items.is_empty() {
            Self::render_skeleton(p).into_any_element()
        } else if self.items.is_empty() && !self.loading && self.error.is_none() {
            div()
                .id("artifact-list")
                .debug_selector(|| "artifact-list".into())
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .gap_3()
                .px_5()
                .pb_5()
                .child(toolbar)
                .child(self.render_empty_state(p, cx))
                .into_any_element()
        } else {
            self.sync_filtered_rows();
            #[cfg(test)]
            self.rendered_row_count.set(0);
            let visible = self.filtered_indices.len();
            let rows = if visible == 0 {
                div()
                    .id("artifact-list")
                    .debug_selector(|| "artifact-list".into())
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .when(
                        !self.items.is_empty() && !self.loading && self.error.is_none(),
                        |d| {
                            d.child(
                                div()
                                    .id("artifacts-empty")
                                    .debug_selector(|| "artifacts-empty".into())
                                    .px_3()
                                    .py_6()
                                    .text_center()
                                    .text_size(ui::TEXT_XS)
                                    .text_color(p.muted_foreground)
                                    .child(text::NO_MATCHES.get()),
                            )
                        },
                    )
                    .into_any_element()
            } else {
                let list_state = self.list_state.clone();
                div()
                    .id("artifact-list")
                    .debug_selector(|| "artifact-list".into())
                    .flex_1()
                    .min_h_0()
                    .size_full()
                    .child(
                        gpui::list(
                            list_state,
                            cx.processor(|this, vis_ix: usize, _, cx| {
                                let p = ui::palette(cx);
                                let Some(&index) = this.filtered_indices.get(vis_ix) else {
                                    return div().into_any_element();
                                };
                                this.render_artifact_row(index, p, cx)
                            }),
                        )
                        .size_full(),
                    )
                    .into_any_element()
            };

            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .gap_3()
                .px_5()
                .pb_5()
                .child(toolbar)
                .when(self.slow_load, |d| {
                    d.child(
                        div()
                            .id("artifacts-loading")
                            .debug_selector(|| "artifacts-loading".into())
                            .text_size(ui::TEXT_XS)
                            .text_color(p.muted_foreground)
                            .child(text::LOADING.get()),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .flex()
                        .rounded(ui::RADIUS_MD)
                        .border_1()
                        .border_color(p.border)
                        .bg(p.muted.opacity(0.2))
                        .child(
                            div()
                                .id("artifacts-table-scroll")
                                .debug_selector(|| "artifacts-table-scroll".into())
                                .flex_1()
                                .min_w_0()
                                .min_h_0()
                                .overflow_x_scroll()
                                .flex()
                                .child(
                                    div()
                                        .debug_selector(|| "artifacts-table".into())
                                        .flex_1()
                                        // Column widths + five rem-scaled gaps + rem-scaled horizontal padding + zoom-scaled actions column.
                                        .min_w(
                                            px(120. + 84. + 72. + 136. + 136.)
                                                + gpui::rems(13. + 0.75 * 7.)
                                                    .to_pixels(window.rem_size()),
                                        )
                                        .h_full()
                                        .min_h_0()
                                        .flex()
                                        .flex_col()
                                        .child(Self::render_table_header(p))
                                        .child(rows),
                                ),
                        ),
                )
                .when(self.next.is_some(), |d| {
                    d.child(
                        div().flex().justify_center().child(
                            ui::secondary("artifacts-more", text::MORE.get())
                                .debug_selector(|| "artifacts-more".into())
                                .disabled(
                                    self.loading
                                        || self.deleting_slug.is_some()
                                        || self.retention_slug.is_some(),
                                )
                                .on_click(cx.listener(|this, _, _, cx| this.load(true, cx))),
                        ),
                    )
                })
                .into_any_element()
        };

        ui::modal_focus_scope(
            div()
                .id("artifacts-page")
                .relative()
                .debug_selector(|| "artifacts-page".into())
                .capture_action(cx.listener(
                    |this, _: &gpui_component::input::Escape, window, cx| {
                        if this.input_is_composing(window, cx) {
                            window.prevent_default();
                        }
                    },
                ))
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
                        if window.default_prevented() || this.input_is_composing(window, cx) {
                            return;
                        }
                        this.handle_escape(Some(window), cx);
                        cx.stop_propagation();
                    }
                }))
                .size_full()
                .flex()
                .flex_col()
                .bg(p.background)
                .font_family(ui::FONT_UI)
                .text_size(ui::TEXT_MD)
                .text_color(p.foreground)
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_4()
                        .px_5()
                        .pt_4()
                        .pb_3()
                        .border_b_1()
                        .border_color(p.border)
                        .child(
                            div()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_3()
                                .child(
                                    div()
                                        .flex_none()
                                        .text_size(ui::TEXT_LG)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.foreground)
                                        .child(text::TITLE.get()),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .text_size(ui::TEXT_XS)
                                        .text_color(p.muted_foreground)
                                        .truncate()
                                        .child(text::DESCRIPTION.get()),
                                ),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap_2()
                                .when(self.state_dir.is_some(), |d| {
                                    let enabled = self.sharing_enabled;
                                    d.child(
                                        ui::button_with_reserved_label(
                                            "artifacts-sharing-toggle",
                                            text::SHARING_ON.get(),
                                            text::SHARING_OFF.get(),
                                            !enabled,
                                        )
                                        .small()
                                        .ghost()
                                        .debug_selector(|| "artifacts-sharing-toggle".into())
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                this.toggle_sharing(!enabled, cx);
                                            }),
                                        ),
                                    )
                                })
                                .child(ui::button_with_tooltip(
                                    Button::new("artifacts-close")
                                        .icon(IconName::Close)
                                        .ghost()
                                        .small()
                                        .debug_selector(|| "artifacts-close".into())
                                        .on_click(cx.listener(|_, _, _, cx| cx.emit(Close))),
                                    "artifacts-close",
                                    text::CLOSE.get(),
                                )),
                        ),
                )
                .children(self.render_error_banner(p, cx))
                .when_some(selected_item.as_ref(), |d, item| {
                    d.child(self.render_detail_view(item, p, cx))
                })
                .when(selected_item.is_none(), |d| d.child(main_body)),
            &self.focus,
        )
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod regression_tests {
    use super::*;
    use std::sync::Mutex;

    fn sample_page(slugs: &[&str]) -> Page {
        let artifacts: Vec<_> = slugs
            .iter()
            .map(|slug| {
                serde_json::json!({
                    "artifact": {
                        "slug": slug,
                        "originalFileName": format!("{slug}.html"),
                    },
                    "shareUrl": format!("https://share.krill.page/a/{slug}"),
                })
            })
            .collect();
        serde_json::from_value(serde_json::json!({
            "artifacts": artifacts,
            "nextCursor": null,
        }))
        .unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn list_and_delete_commands_parse_json_error_from_stdout_and_fallback_to_stderr() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir =
            std::env::temp_dir().join(format!("krill-artifact-cmd-err-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();

        let write_script = |name: &str, body: &str| {
            let path = dir.join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            path
        };

        let json_err = write_script(
            "json-err",
            r#"printf '%s\n' '{"error":{"code":"unauthorized","message":"token expired"}}'; exit 1"#,
        );
        assert_eq!(
            list_command(&mut Command::new(&json_err), Some(&dir), None).unwrap_err(),
            "token expired"
        );
        assert_eq!(
            delete_command(&mut Command::new(&json_err), Some(&dir), "s1").unwrap_err(),
            "token expired"
        );

        let stderr_err = write_script("stderr-err", "echo 'network unreachable' >&2; exit 1\n");
        assert_eq!(
            list_command(&mut Command::new(&stderr_err), Some(&dir), None).unwrap_err(),
            "network unreachable"
        );
        assert_eq!(
            delete_command(&mut Command::new(&stderr_err), Some(&dir), "s1").unwrap_err(),
            "network unreachable"
        );

        let silent_err = write_script("silent-err", "exit 7\n");
        assert!(
            list_command(&mut Command::new(&silent_err), Some(&dir), None)
                .unwrap_err()
                .starts_with("krill artifacts:")
        );
        assert!(
            delete_command(&mut Command::new(&silent_err), Some(&dir), "s1")
                .unwrap_err()
                .starts_with("krill artifacts delete:")
        );

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cached_page_uses_krill_artifacts_api_url_env_and_filters_origin() {
        assert_eq!(ARTIFACTS_API_URL_ENV, "KRILL_ARTIFACTS_API_URL");
        let dir = std::env::temp_dir().join(format!(
            "krill-artifact-cache-origin-{}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("artifact-list-cache.json"),
            serde_json::json!({
                "apiOrigin": "https://custom.example.com/",
                "artifacts": [{
                    "artifact": { "slug": "custom-1", "title": "Custom" },
                    "shareUrl": "https://custom.example.com/a/custom-1"
                }],
                "nextCursor": null
            })
            .to_string(),
        )
        .unwrap();

        let matched = load_cached_page_with_origin(&dir, Some("https://custom.example.com"))
            .expect("matching custom api origin should load cache");
        assert_eq!(matched.artifacts.len(), 1);
        assert_eq!(matched.artifacts[0].artifact.slug, "custom-1");
        assert!(load_cached_page_with_origin(&dir, Some("https://other.example.com")).is_none());
        assert!(load_cached_page_with_origin(&dir, None).is_none());

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn ime_preedit_escape_does_not_clear_search_or_close_artifacts_page(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::EntityInputHandler as _;

        cx.update(gpui_component::init);
        let closed = Arc::new(Mutex::new(0usize));
        let closed_seen = Arc::clone(&closed);
        let (view, visual) = cx.add_window_view(|_, cx| {
            let v = View::with_call(Arc::new(|_| Ok(sample_page(&["one"]))), cx);
            cx.subscribe(&cx.entity(), move |_, _, _: &Close, _| {
                *closed_seen.lock().unwrap() += 1;
            })
            .detach();
            v
        });
        visual.simulate_resize(gpui::size(px(960.), px(640.)));
        visual.run_until_parked();

        visual.update(|window, cx| {
            view.update(cx, |v, cx| {
                let input = v.input.as_ref().expect("search input").clone();
                input.update(cx, |input, cx| {
                    input.focus(window, cx);
                    input.replace_text_in_range(None, "계획", window, cx);
                    input.replace_and_mark_text_in_range(None, "ㅎ", None, window, cx);
                });
                assert!(v.input_is_composing(window, cx));
            });
        });
        visual.run_until_parked();
        let query_before = view.read_with(visual, |v, _| v.query.clone());
        assert!(!query_before.is_empty());

        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        view.read_with(visual, |v, _| {
            assert_eq!(
                v.query, query_before,
                "IME preedit Escape must not clear the search query"
            );
        });
        assert_eq!(
            *closed.lock().unwrap(),
            0,
            "IME preedit Escape must not close the Artifacts modal"
        );

        // Once composition ends, Escape clears the query normally.
        visual.update(|window, cx| {
            view.update(cx, |v, cx| {
                let input = v.input.as_ref().expect("search input").clone();
                input.update(cx, |input, cx| {
                    input.unmark_text(window, cx);
                });
                assert!(!v.input_is_composing(window, cx));
            });
        });
        visual.run_until_parked();
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        view.read_with(visual, |v, _| {
            assert!(v.query.is_empty());
        });
    }

    #[gpui::test]
    fn load_and_delete_mutually_fence_without_resurrecting_deleted_rows(
        cx: &mut gpui::TestAppContext,
    ) {
        let load_calls = Arc::new(Mutex::new(0usize));
        let load_seen = Arc::clone(&load_calls);
        let call: Call = Arc::new(move |_| {
            *load_seen.lock().unwrap() += 1;
            Ok(sample_page(&["one", "two"]))
        });
        let view = cx.new(|cx| View::with_calls(call, Arc::new(|_| Ok(())), None, cx));
        cx.run_until_parked();
        assert_eq!(*load_calls.lock().unwrap(), 1);
        view.read_with(cx, |v, _| assert_eq!(v.items.len(), 2));

        // In-flight load followed immediately by delete_artifact must not resurrect "one".
        view.update(cx, |v, cx| {
            v.load(false, cx);
            assert!(v.loading);
            v.delete_artifact("one".into(), cx);
            assert!(!v.loading);
            assert_eq!(v.deleting_slug.as_deref(), Some("one"));
        });
        cx.run_until_parked();
        view.read_with(cx, |v, _| {
            let slugs: Vec<_> = v.items.iter().map(|i| i.artifact.slug.as_str()).collect();
            assert_eq!(slugs, vec!["two"]);
            assert!(!v.loading);
            assert!(v.deleting_slug.is_none());
        });

        // A load triggered while delete_artifact is in flight is fenced out.
        let calls_before_delete = *load_calls.lock().unwrap();
        view.update(cx, |v, cx| {
            v.delete_artifact("two".into(), cx);
            assert_eq!(v.deleting_slug.as_deref(), Some("two"));
            v.load(false, cx);
            assert!(!v.loading);
        });
        cx.run_until_parked();
        assert_eq!(*load_calls.lock().unwrap(), calls_before_delete);
        view.read_with(cx, |v, _| {
            assert!(v.items.is_empty());
            assert!(v.deleting_slug.is_none());
        });
    }

    #[gpui::test]
    fn sync_from_disk_cache_clears_selection_when_selected_slug_disappears(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = std::env::temp_dir().join(format!(
            "krill-artifact-sync-clear-sel-{}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&dir).ok();
        krill_proto::artifacts::enable_sharing(&dir).unwrap();
        let cache = dir.join("artifact-list-cache.json");
        std::fs::write(
            &cache,
            serde_json::json!({
                "apiOrigin": "https://share.krill.page",
                "artifacts": [
                    {
                        "artifact": { "slug": "one", "title": "One" },
                        "shareUrl": "https://share.krill.page/a/one"
                    },
                    {
                        "artifact": { "slug": "two", "title": "Two" },
                        "shareUrl": "https://share.krill.page/a/two"
                    }
                ],
                "nextCursor": null
            })
            .to_string(),
        )
        .unwrap();

        let view = cx.new(|cx| {
            View::with_calls(
                Arc::new(|_| Ok(sample_page(&["one", "two"]))),
                Arc::new(|_| Ok(())),
                Some(dir.clone()),
                cx,
            )
        });
        cx.run_until_parked();
        view.update(cx, |v, cx| v.select_slug(Some("one".into()), cx));
        view.read_with(cx, |v, _| {
            assert_eq!(v.selected_slug(), Some("one"));
            assert!(v.detail.is_some());
        });

        // Cache now only has "two"; syncing from disk cache must clear stale selection/detail.
        std::fs::write(
            &cache,
            serde_json::json!({
                "apiOrigin": "https://share.krill.page",
                "artifacts": [
                    {
                        "artifact": { "slug": "two", "title": "Two" },
                        "shareUrl": "https://share.krill.page/a/two"
                    }
                ],
                "nextCursor": null
            })
            .to_string(),
        )
        .unwrap();
        view.update(cx, super::View::sync_from_disk_cache);
        view.read_with(cx, |v, _| {
            assert_eq!(v.selected_slug(), None);
            assert!(v.detail.is_none());
            assert!(v.detail_task.is_none());
            assert_eq!(v.items.len(), 1);
            assert_eq!(v.items[0].artifact.slug, "two");
        });

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn artifacts_table_delete_at_zoom_and_long_error_retry_stay_unclipped(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_component::init(cx);
            ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let (view, vcx) = cx.add_window_view(|_, cx| {
            View::with_calls(
                Arc::new(|_| Ok(sample_page(&["one"]))),
                Arc::new(|_| Ok(())),
                None,
                cx,
            )
        });
        vcx.run_until_parked();

        // UI-19: artifact-delete-0 stays inside artifacts-table bounds at 100% and 200% zoom.
        for zoom in [1.0_f32, 2.0_f32] {
            vcx.update(|window, cx| {
                window.set_rem_size(px(16. * zoom));
                cx.refresh_windows();
            });
            vcx.simulate_resize(gpui::size(px(760.), px(600.)));
            vcx.run_until_parked();
            let table = vcx.debug_bounds("artifacts-table").unwrap();
            let del = vcx.debug_bounds("artifact-delete-0").unwrap();
            assert!(
                f32::from(del.right()) <= f32::from(table.right()) + 1.0,
                "zoom={zoom}: artifact-delete-0 right {} exceeds artifacts-table right {}",
                f32::from(del.right()),
                f32::from(table.right())
            );
        }

        // UI-23: 160-char unbroken error text must not push artifacts-retry outside banner/viewport.
        vcx.update(|window, cx| {
            window.set_rem_size(px(16.));
            view.update(cx, |v, cx| {
                v.error = Some(format!(
                    "https://share.krill.page/error/{}",
                    "x".repeat(160)
                ));
                cx.notify();
            });
        });
        vcx.simulate_resize(gpui::size(px(680.), px(600.)));
        vcx.run_until_parked();
        let banner = vcx.debug_bounds("artifacts-error-banner").unwrap();
        let retry = vcx.debug_bounds("artifacts-retry").unwrap();
        assert!(
            f32::from(retry.right()) <= f32::from(banner.right()) + 1.0
                && f32::from(retry.right()) <= 680.0,
            "artifacts-retry right {} clipped past banner {} / 680px viewport",
            f32::from(retry.right()),
            f32::from(banner.right())
        );
    }

    #[gpui::test]
    fn artifacts_list_virtualizes_200_rows_and_caches_filter(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let items: Vec<Item> = (0..200)
            .map(|i| Item {
                artifact: Artifact {
                    slug: format!("art-{i:03}"),
                    title: Some(format!("Artifact Title {i:03}")),
                    original_file_name: Some(format!("doc-{i:03}.html")),
                    source_content_type: Some("text/html".into()),
                    updated_at: None,
                    expires_at: None,
                    retention_days: Some(30),
                    byte_size: Some(1024),
                },
                share_url: format!("https://share.krill.page/p/art-{i:03}"),
            })
            .collect();
        let page_items = items.clone();
        let (view, vcx) = cx.add_window_view(|_, cx| {
            View::with_calls(
                Arc::new(move |_| {
                    Ok(Page {
                        artifacts: page_items.clone(),
                        next_cursor: None,
                    })
                }),
                Arc::new(|_| Ok(())),
                None,
                cx,
            )
        });
        vcx.simulate_resize(gpui::size(px(960.), px(600.)));
        vcx.run_until_parked();

        let (total_filtered, rendered) = vcx.update(|_, cx| {
            let v = view.read(cx);
            (v.filtered_indices.len(), v.rendered_row_count.get())
        });
        assert_eq!(total_filtered, 200);
        assert!(
            rendered > 0 && rendered < 45,
            "200 artifacts must virtualize via gpui::list (rendered={rendered}, expected < 45)"
        );

        // Filtering updates cached indices cleanly.
        vcx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.query = "art-199".into();
                cx.notify();
            });
        });
        vcx.run_until_parked();
        let filtered_after = vcx.update(|_, cx| view.read(cx).filtered_indices.clone());
        assert_eq!(filtered_after, vec![199]);
    }
}

mod detail;
mod retention;
mod sharing;
pub use sharing::{runner, share_path};
