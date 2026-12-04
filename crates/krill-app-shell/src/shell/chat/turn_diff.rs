//! Per-turn diff summary card extracted from completed assistant turn tool items.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, div, px,
};
use gpui_component::Sizable as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_kit_assets::IconName;
use krill_app_core::i18n::catalog::chat as ctext;
use krill_app_core::ui;
use krill_proto::agent_history::{ChatItem, ChatItemKind};

use super::super::{PaneId, Shell};
use super::{ChatKey, work_run};

pub(super) const MAX_TOOL_PARSE_BYTES: usize = 64 * 1024;
const MAX_TURN_DIFF_CACHE_ENTRIES: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TurnDiffFile {
    pub path: String,
    pub added: usize,
    pub deleted: usize,
    pub is_new: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct TurnDiffSummary {
    pub files: Vec<TurnDiffFile>,
    pub total_added: usize,
    pub total_deleted: usize,
}

impl TurnDiffSummary {
    pub(super) fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

/// Returns the normalized leaf tool name (e.g. `mcp__fs__edit_file` -> `edit_file`).
fn normalize_tool_name(raw: &str) -> String {
    let trimmed = raw.trim();
    let leaf = trimmed
        .rsplit(['.', ':', '/'])
        .next()
        .unwrap_or(trimmed)
        .trim();
    let leaf = leaf.rsplit("__").next().unwrap_or(leaf).trim();
    leaf.to_ascii_lowercase()
}

fn is_file_edit_tool(tool_name: &str) -> bool {
    matches!(
        normalize_tool_name(tool_name).as_str(),
        "edit"
            | "write"
            | "multiedit"
            | "multi_edit"
            | "notebookedit"
            | "notebook_edit"
            | "apply_patch"
            | "applypatch"
            | "patch"
            | "patch_file"
            | "replace_file_content"
            | "multi_replace_file_content"
            | "write_to_file"
            | "create_file"
            | "edit_file"
            | "str_replace"
            | "str_replace_editor"
            | "str_replace_based_edit_tool"
            | "insert_edit_into_file"
            | "update_file"
            | "delete_file"
            | "file_edit"
            | "file_write"
    )
}

fn is_file_write_tool(tool_name: &str) -> bool {
    matches!(
        normalize_tool_name(tool_name).as_str(),
        "write" | "write_to_file" | "create_file" | "file_write"
    )
}

fn is_dev_null(raw: &str) -> bool {
    raw.split_once('\t')
        .map_or(raw, |(path, _)| path)
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        == "/dev/null"
}

fn clean_diff_path(raw: &str) -> Option<String> {
    let without_ts = raw.split_once('\t').map_or(raw, |(path, _)| path);
    let trimmed = without_ts.trim().trim_matches('"').trim_matches('\'');
    let trimmed = trimmed
        .strip_prefix("b/")
        .or_else(|| trimmed.strip_prefix("a/"))
        .unwrap_or(trimmed)
        .trim();
    if trimmed.is_empty() || trimmed == "/dev/null" || trimmed == "file" {
        return None;
    }
    Some(trimmed.to_owned())
}

#[derive(Default)]
struct DiffAccumulator {
    order: Vec<String>,
    by_path: HashMap<String, TurnDiffFile>,
}

impl DiffAccumulator {
    fn record(&mut self, path: &str, added: usize, deleted: usize, is_new: bool) {
        let Some(clean) = clean_diff_path(path) else {
            return;
        };
        if let Some(entry) = self.by_path.get_mut(&clean) {
            entry.added = entry.added.saturating_add(added);
            entry.deleted = entry.deleted.saturating_add(deleted);
            if is_new && entry.deleted == 0 {
                entry.is_new = true;
            }
        } else {
            self.order.push(clean.clone());
            self.by_path.insert(
                clean.clone(),
                TurnDiffFile {
                    path: clean,
                    added,
                    deleted,
                    is_new,
                },
            );
        }
    }

    fn finish(mut self) -> Option<TurnDiffSummary> {
        if self.order.is_empty() {
            return None;
        }
        let mut files = Vec::with_capacity(self.order.len());
        let mut total_added = 0usize;
        let mut total_deleted = 0usize;
        for path in self.order {
            if let Some(file) = self.by_path.remove(&path) {
                total_added = total_added.saturating_add(file.added);
                total_deleted = total_deleted.saturating_add(file.deleted);
                files.push(file);
            }
        }
        if files.is_empty() {
            None
        } else {
            Some(TurnDiffSummary {
                files,
                total_added,
                total_deleted,
            })
        }
    }
}

fn parse_unified_diff_into(
    text: &str,
    fallback_path: &str,
    default_new: bool,
    acc: &mut DiffAccumulator,
) -> bool {
    if text.len() > MAX_TOOL_PARSE_BYTES || !work_run::is_unified_diff(text) {
        return false;
    }
    let mut current_path: Option<String> = clean_diff_path(fallback_path);
    let mut pending_old_path: Option<String> = None;
    let mut current_is_new = default_new;
    let mut current_added = 0usize;
    let mut current_deleted = 0usize;
    let mut saw_file_header = false;
    let mut saw_any = false;

    let flush = |path: &Option<String>,
                 added: &mut usize,
                 deleted: &mut usize,
                 is_new: &mut bool,
                 seen_header: &mut bool,
                 acc: &mut DiffAccumulator| {
        if let Some(p) = path
            && (*added > 0 || *deleted > 0 || *seen_header)
        {
            acc.record(p, *added, *deleted, *is_new);
        }
        *added = 0;
        *deleted = 0;
        *is_new = false;
        *seen_header = false;
    };

    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("--- ") {
            if is_dev_null(rest) {
                flush(
                    &current_path,
                    &mut current_added,
                    &mut current_deleted,
                    &mut current_is_new,
                    &mut saw_file_header,
                    acc,
                );
                current_path = None;
                pending_old_path = None;
                current_is_new = true;
            } else {
                pending_old_path = clean_diff_path(rest);
            }
        } else if let Some(rest) = line.strip_prefix("+++ ") {
            if is_dev_null(rest) {
                if let Some(old_path) = pending_old_path.take() {
                    if current_path.is_some() && current_path.as_deref() != Some(old_path.as_str())
                    {
                        flush(
                            &current_path,
                            &mut current_added,
                            &mut current_deleted,
                            &mut current_is_new,
                            &mut saw_file_header,
                            acc,
                        );
                    }
                    current_path = Some(old_path);
                    current_is_new = false;
                    saw_file_header = true;
                    saw_any = true;
                }
            } else if let Some(next_path) = clean_diff_path(rest) {
                pending_old_path = None;
                if current_path.is_some() && current_path.as_deref() != Some(next_path.as_str()) {
                    flush(
                        &current_path,
                        &mut current_added,
                        &mut current_deleted,
                        &mut current_is_new,
                        &mut saw_file_header,
                        acc,
                    );
                }
                current_path = Some(next_path);
                saw_file_header = true;
                saw_any = true;
            }
        } else if let Some(rest) = line.strip_prefix("*** Update File: ") {
            flush(
                &current_path,
                &mut current_added,
                &mut current_deleted,
                &mut current_is_new,
                &mut saw_file_header,
                acc,
            );
            current_path = clean_diff_path(rest);
            pending_old_path = None;
            current_is_new = false;
            saw_file_header = current_path.is_some();
            saw_any |= saw_file_header;
        } else if let Some(rest) = line.strip_prefix("*** Add File: ") {
            flush(
                &current_path,
                &mut current_added,
                &mut current_deleted,
                &mut current_is_new,
                &mut saw_file_header,
                acc,
            );
            current_path = clean_diff_path(rest);
            pending_old_path = None;
            current_is_new = true;
            saw_file_header = current_path.is_some();
            saw_any |= saw_file_header;
        } else if let Some(rest) = line.strip_prefix("*** Delete File: ") {
            flush(
                &current_path,
                &mut current_added,
                &mut current_deleted,
                &mut current_is_new,
                &mut saw_file_header,
                acc,
            );
            current_path = clean_diff_path(rest);
            pending_old_path = None;
            current_is_new = false;
            saw_file_header = current_path.is_some();
            saw_any |= saw_file_header;
        } else if line.starts_with('+') && !line.starts_with("+++") {
            current_added = current_added.saturating_add(1);
            saw_any = true;
        } else if line.starts_with('-') && !line.starts_with("---") {
            current_deleted = current_deleted.saturating_add(1);
            saw_any = true;
        }
    }

    flush(
        &current_path,
        &mut current_added,
        &mut current_deleted,
        &mut current_is_new,
        &mut saw_file_header,
        acc,
    );
    saw_any
}

fn line_count(text: &str) -> usize {
    if text.is_empty() {
        0
    } else {
        text.lines().count()
    }
}

fn parse_json_edit_into(
    text: &str,
    fallback_path: &str,
    is_write: bool,
    acc: &mut DiffAccumulator,
) -> bool {
    if text.len() > MAX_TOOL_PARSE_BYTES {
        return false;
    }
    let trimmed = text.trim();
    if !trimmed.starts_with('{') {
        return false;
    }
    let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        return false;
    };
    let path = val
        .get("file_path")
        .or_else(|| val.get("path"))
        .or_else(|| val.get("TargetFile"))
        .or_else(|| val.get("notebook_path"))
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(fallback_path);

    if let Some(patch) = val
        .get("patch")
        .or_else(|| val.get("diff"))
        .or_else(|| val.get("Patch"))
        .and_then(serde_json::Value::as_str)
        && parse_unified_diff_into(patch, path, is_write, acc)
    {
        return true;
    }

    if let Some(chunks) = val
        .get("edits")
        .or_else(|| val.get("ReplacementChunks"))
        .and_then(serde_json::Value::as_array)
    {
        let mut added = 0usize;
        let mut deleted = 0usize;
        for chunk in chunks {
            let old = chunk
                .get("old_string")
                .or_else(|| chunk.get("oldString"))
                .or_else(|| chunk.get("TargetContent"))
                .or_else(|| chunk.get("old"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let new = chunk
                .get("new_string")
                .or_else(|| chunk.get("newString"))
                .or_else(|| chunk.get("ReplacementContent"))
                .or_else(|| chunk.get("new"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            deleted = deleted.saturating_add(line_count(old));
            added = added.saturating_add(line_count(new));
        }
        acc.record(path, added, deleted, false);
        return clean_diff_path(path).is_some();
    }

    let old = val
        .get("old_string")
        .or_else(|| val.get("oldString"))
        .or_else(|| val.get("TargetContent"))
        .and_then(serde_json::Value::as_str);
    let new = val
        .get("new_string")
        .or_else(|| val.get("newString"))
        .or_else(|| val.get("ReplacementContent"))
        .and_then(serde_json::Value::as_str);
    if old.is_some() || new.is_some() {
        acc.record(
            path,
            new.map_or(0, line_count),
            old.map_or(0, line_count),
            false,
        );
        return clean_diff_path(path).is_some();
    }

    if let Some(content) = val
        .get("content")
        .or_else(|| val.get("CodeContent"))
        .or_else(|| val.get("new_source"))
        .and_then(serde_json::Value::as_str)
    {
        acc.record(path, line_count(content), 0, is_write);
        return clean_diff_path(path).is_some();
    }

    false
}

/// Returns the slice of items belonging to the assistant turn ending at `assistant_abs_idx`.
/// Walks backwards until the preceding `User` or earlier `Assistant` item so each file edit
/// is attributed to exactly one completed assistant response.
pub(super) fn turn_slice_for_assistant(
    base_index: usize,
    items: &[Arc<ChatItem>],
    assistant_abs_idx: usize,
) -> Option<&[Arc<ChatItem>]> {
    let rel_end = assistant_abs_idx.checked_sub(base_index)?;
    if rel_end >= items.len() {
        return None;
    }
    let mut start = rel_end;
    while start > 0 {
        let prev = items.get(start - 1)?;
        if matches!(prev.kind, ChatItemKind::User | ChatItemKind::Assistant) {
            break;
        }
        start -= 1;
    }
    items.get(start..=rel_end)
}

/// Extracts edited/written files and `+added / -deleted` line deltas for the assistant turn
/// ending at `assistant_abs_idx`.
pub(super) fn extract_turn_diff(
    base_index: usize,
    items: &[Arc<ChatItem>],
    assistant_abs_idx: usize,
) -> Option<TurnDiffSummary> {
    let slice = turn_slice_for_assistant(base_index, items, assistant_abs_idx)?;
    extract_turn_diff_from_slice(slice)
}

pub(super) fn extract_turn_diff_from_slice(slice: &[Arc<ChatItem>]) -> Option<TurnDiffSummary> {
    let mut acc = DiffAccumulator::default();
    for item in slice {
        if item.kind != ChatItemKind::ToolCall {
            continue;
        }
        let is_edit = is_file_edit_tool(&item.tool_name);
        let is_write = is_file_write_tool(&item.tool_name);

        if parse_unified_diff_into(&item.text, &item.file_path, is_write, &mut acc) {
            continue;
        }
        if !is_edit {
            continue;
        }
        if parse_json_edit_into(&item.text, &item.file_path, is_write, &mut acc) {
            continue;
        }
        if clean_diff_path(&item.file_path).is_some() {
            let added = if is_write && item.text.len() <= MAX_TOOL_PARSE_BYTES {
                let trimmed_text = item.text.trim();
                if !trimmed_text.is_empty() && trimmed_text != item.file_path {
                    line_count(trimmed_text)
                } else {
                    0
                }
            } else {
                0
            };
            acc.record(&item.file_path, added, 0, is_write);
        }
    }
    acc.finish()
}

fn display_relative_path(path: &str, cwd: Option<&Path>) -> String {
    if let Some(base) = cwd
        && let Ok(rel) = Path::new(path).strip_prefix(base)
    {
        let rel_str = rel.to_string_lossy();
        if !rel_str.is_empty() {
            return rel_str.into_owned();
        }
    }
    path.to_owned()
}

fn resolve_file_path(path: &str, cwd: Option<&Path>) -> PathBuf {
    let p = Path::new(path);
    if p.is_absolute() {
        p.to_path_buf()
    } else if let Some(base) = cwd {
        base.join(p)
    } else {
        p.to_path_buf()
    }
}

fn relative_path_for_diff(path: &str, cwd: Option<&Path>) -> Option<(PathBuf, String)> {
    let base = cwd?;
    let candidate = Path::new(path);
    if candidate.is_absolute() {
        let rel = candidate.strip_prefix(base).ok()?;
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if rel_str.is_empty() {
            return None;
        }
        Some((base.to_path_buf(), rel_str))
    } else {
        let clean = path.trim_start_matches("./").replace('\\', "/");
        if clean.is_empty() || clean.starts_with("..") {
            return None;
        }
        Some((base.to_path_buf(), clean))
    }
}

impl Shell {
    /// Memoizes turn diff extraction per `(key, abs_idx)` while `log.content_stamp()` stays
    /// unchanged so scroll/timer re-renders do not re-parse tool payloads every frame.
    pub(super) fn cached_turn_diff(
        &mut self,
        key: &ChatKey,
        abs_idx: usize,
    ) -> Option<Arc<TurnDiffSummary>> {
        let stamp = self.chat.logs.get(key)?.content_stamp();
        if let Some((cached_stamp, map)) = self.chat.turn_diff_cache.get(key)
            && *cached_stamp == stamp
            && let Some(hit) = map.get(&abs_idx)
        {
            return hit.clone();
        }
        let parsed = self
            .chat
            .logs
            .get(key)
            .and_then(|log| extract_turn_diff(log.base_index, &log.items, abs_idx))
            .map(Arc::new);
        let entry = self
            .chat
            .turn_diff_cache
            .entry(key.clone())
            .or_insert_with(|| (stamp, HashMap::new()));
        if entry.0 != stamp {
            entry.0 = stamp;
            entry.1.clear();
        }
        if entry.1.len() >= MAX_TURN_DIFF_CACHE_ENTRIES {
            entry.1.clear();
        }
        entry.1.insert(abs_idx, parsed.clone());
        parsed
    }

    pub(super) fn open_turn_diff_file(
        &mut self,
        worktree: PathBuf,
        relative_path: &str,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        self.close_settings(Some(window), cx);
        if self.panel_collapsed {
            self.panel_collapsed = false;
            self.layout.panel_collapsed = false;
            self.save();
        }
        let local_target = self.local_target();
        self.diff.update(cx, |d, cx| {
            if let Some(target) = local_target {
                d.connect(target, cx);
            }
            d.set_visible(true, cx);
            d.open_diff_file(worktree, relative_path, false, cx);
        });
        cx.notify();
    }

    pub(super) fn render_turn_diff_card(
        &mut self,
        pane: PaneId,
        key: &ChatKey,
        abs_idx: usize,
        palette: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let summary = self.cached_turn_diff(key, abs_idx)?;
        if summary.is_empty() {
            return None;
        }

        let expanded = self
            .chat
            .logs
            .get(key)
            .is_some_and(|log| log.is_turn_diff_expanded(abs_idx));
        let file_count = summary.files.len();
        let header_title = if file_count == 1 {
            ctext::TURN_DIFF_FILES_CHANGED_ONE.get().to_owned()
        } else {
            ctext::TURN_DIFF_FILES_CHANGED_MANY.format(&[("n", &file_count.to_string())])
        };
        let toggle_tip = if expanded {
            ctext::TURN_DIFF_COLLAPSE_TIP.get()
        } else {
            ctext::TURN_DIFF_EXPAND_TIP.get()
        };

        let border = palette.border;
        let card_bg = palette.card;
        let fg = palette.foreground;
        let muted_fg = palette.muted_foreground;
        let success = palette.success;
        let destructive = palette.destructive;
        let accent = palette.accent;
        let muted = palette.muted;

        let toggle_key = key.clone();
        let mut header_right = div()
            .flex_none()
            .flex()
            .items_center()
            .gap_1p5()
            .font_family(ui::FONT_MONO)
            .text_size(ui::TEXT_XS);
        if summary.total_added > 0 {
            header_right = header_right.child(
                div()
                    .text_color(success)
                    .child(format!("+{}", summary.total_added)),
            );
        }
        if summary.total_deleted > 0 {
            header_right = header_right.child(
                div()
                    .text_color(destructive)
                    .child(format!("-{}", summary.total_deleted)),
            );
        }

        let header = div()
            .id(SharedString::from(format!(
                "chat-turn-diff-toggle-{}-{abs_idx}",
                pane.get()
            )))
            .debug_selector(|| "chat-turn-diff-toggle".into())
            .role(gpui::Role::Button)
            .aria_label(toggle_tip)
            .aria_expanded(expanded)
            .tab_index(0)
            .cursor_pointer()
            .w_full()
            .min_w_0()
            .px_2p5()
            .py_1p5()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .hover(move |s| s.bg(accent.opacity(0.6)))
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                if let Some(log) = this.chat.logs.get_mut(&toggle_key) {
                    log.toggle_turn_diff(abs_idx);
                }
                cx.notify();
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        gpui_component::Icon::new(if expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size(px(ui::ICON_XS))
                        .text_color(muted_fg),
                    )
                    .child(
                        gpui_component::Icon::new(IconName::GitCompare)
                            .size(px(ui::ICON_XS))
                            .text_color(muted_fg),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(ui::TEXT_XS)
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(fg)
                            .child(header_title),
                    ),
            )
            .child(header_right);

        let mut card = div()
            .id(SharedString::from(format!(
                "chat-turn-diff-card-{}-{abs_idx}",
                pane.get()
            )))
            .debug_selector(|| "chat-turn-diff-card".into())
            .mt_2()
            .w_full()
            .min_w_0()
            .rounded(ui::RADIUS_MD)
            .border_1()
            .border_color(border)
            .bg(card_bg)
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(header);

        if expanded {
            let cwd = self.pane_cwd(pane, cx).or_else(|| {
                self.chat_bot(key)
                    .and_then(|bot| Self::bot_folder_on(&key.0, bot))
            });
            let is_local = key.0 == krill_app_core::hosts::HostId::Local;
            let mut file_rows = Vec::with_capacity(summary.files.len());
            for (file_idx, file) in summary.files.iter().enumerate() {
                let display_path = display_relative_path(&file.path, cwd.as_deref());
                let full_path = resolve_file_path(&file.path, cwd.as_deref());
                let open_host = key.0.clone();
                let diff_target = if is_local {
                    relative_path_for_diff(&file.path, cwd.as_deref())
                } else {
                    None
                };

                let mut counts = div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .font_family(ui::FONT_MONO)
                    .text_size(ui::TEXT_2XS);
                if file.added > 0 {
                    counts =
                        counts.child(div().text_color(success).child(format!("+{}", file.added)));
                }
                if file.deleted > 0 {
                    counts = counts.child(
                        div()
                            .text_color(destructive)
                            .child(format!("-{}", file.deleted)),
                    );
                }

                let diff_btn = diff_target.map(|(wt, rel)| {
                    Button::new(SharedString::from(format!(
                        "chat-turn-diff-open-diff-{}-{abs_idx}-{file_idx}",
                        pane.get()
                    )))
                    .debug_selector(|| "chat-turn-diff-open-diff".into())
                    .icon(IconName::GitCompare)
                    .tooltip(ctext::TURN_DIFF_OPEN_DIFF_TIP.get())
                    .accessibility_label(ctext::TURN_DIFF_OPEN_DIFF_TIP.get())
                    .ghost()
                    .xsmall()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.open_turn_diff_file(wt.clone(), &rel, window, cx);
                    }))
                });

                let mut left = div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        gpui_component::Icon::new(if file.is_new {
                            IconName::FilePlus
                        } else {
                            IconName::FilePen
                        })
                        .size(px(ui::ICON_XS))
                        .text_color(if file.is_new {
                            success
                        } else {
                            muted_fg
                        }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(ui::FONT_MONO)
                            .text_size(ui::TEXT_XS)
                            .text_color(fg)
                            .child(display_path),
                    );
                if file.is_new {
                    left = left.child(
                        div()
                            .flex_none()
                            .px_1()
                            .rounded(ui::RADIUS_XS)
                            .bg(muted)
                            .text_size(ui::TEXT_2XS)
                            .text_color(success)
                            .child(ctext::TURN_DIFF_CREATED_BADGE.get()),
                    );
                }

                let row = div()
                    .id(SharedString::from(format!(
                        "chat-turn-diff-file-{}-{abs_idx}-{file_idx}",
                        pane.get()
                    )))
                    .debug_selector(|| "chat-turn-diff-file".into())
                    .role(gpui::Role::Button)
                    .aria_label(ctext::TURN_DIFF_OPEN_FILE_TIP.get())
                    .cursor_pointer()
                    .w_full()
                    .min_w_0()
                    .px_2p5()
                    .py_1()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .hover(move |s| s.bg(accent.opacity(0.5)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.open_file_on_at(open_host.clone(), full_path.clone(), 1, 1, cx);
                    }))
                    .child(left)
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(counts)
                            .children(diff_btn),
                    );
                file_rows.push(row);
            }

            card = card.child(
                div()
                    .w_full()
                    .min_w_0()
                    .border_t_1()
                    .border_color(border)
                    .py_0p5()
                    .flex()
                    .flex_col()
                    .children(file_rows),
            );
        }

        Some(card.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool_call(tool_name: &str, file_path: &str, text: &str) -> Arc<ChatItem> {
        Arc::new(ChatItem {
            kind: ChatItemKind::ToolCall,
            tool_name: tool_name.to_owned(),
            file_path: file_path.to_owned(),
            text: text.to_owned(),
            ..ChatItem::default()
        })
    }

    fn user_item(text: &str) -> Arc<ChatItem> {
        Arc::new(ChatItem {
            kind: ChatItemKind::User,
            text: text.to_owned(),
            ..ChatItem::default()
        })
    }

    fn assistant_item(text: &str) -> Arc<ChatItem> {
        Arc::new(ChatItem {
            kind: ChatItemKind::Assistant,
            text: text.to_owned(),
            ..ChatItem::default()
        })
    }

    #[test]
    fn extracts_unified_diff_and_aggregates_duplicate_file_edits() {
        let items = vec![
            user_item("fix bug"),
            tool_call(
                "Edit",
                "src/lib.rs",
                "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,3 @@\n-old\n+new1\n+new2",
            ),
            tool_call(
                "MultiEdit",
                "src/lib.rs",
                "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -10,1 +10,2 @@\n+extra",
            ),
            tool_call(
                "Write",
                "src/new_mod.rs",
                "--- /dev/null\n+++ b/src/new_mod.rs\n@@ -0,0 +1,2 @@\n+pub fn hi() {}\n+// ok",
            ),
            assistant_item("Done editing."),
        ];

        let summary = extract_turn_diff(10, &items, 14).expect("summary should exist");
        assert_eq!(summary.files.len(), 2);
        assert_eq!(summary.total_added, 5);
        assert_eq!(summary.total_deleted, 1);
        assert_eq!(
            summary.files[0],
            TurnDiffFile {
                path: "src/lib.rs".into(),
                added: 3,
                deleted: 1,
                is_new: false,
            }
        );
        assert_eq!(
            summary.files[1],
            TurnDiffFile {
                path: "src/new_mod.rs".into(),
                added: 2,
                deleted: 0,
                is_new: true,
            }
        );
    }

    #[test]
    fn extracts_apply_patch_multi_file_and_json_edit_tools() {
        let patch = "\
*** Begin Patch
*** Update File: crates/a/src/main.rs
@@
-let x = 1;
+let x = 2;
+let y = 3;
*** Add File: crates/a/src/helper.rs
+pub fn help() {}
*** End Patch";
        let items = vec![
            user_item("update files"),
            tool_call("apply_patch", "", patch),
            tool_call(
                "replace_file_content",
                "crates/b/lib.rs",
                r#"{"old_string":"a\nb","new_string":"c"}"#,
            ),
            tool_call("write_to_file", "notes.txt", "line 1\nline 2\nline 3"),
            tool_call("Read", "README.md", "README.md"),
            assistant_item("Updated."),
        ];

        let summary = extract_turn_diff(0, &items, 5).expect("summary should exist");
        assert_eq!(summary.files.len(), 4);
        assert_eq!(summary.files[0].path, "crates/a/src/main.rs");
        assert_eq!((summary.files[0].added, summary.files[0].deleted), (2, 1));
        assert_eq!(summary.files[1].path, "crates/a/src/helper.rs");
        assert!(summary.files[1].is_new);
        assert_eq!(summary.files[1].added, 1);
        assert_eq!(summary.files[2].path, "crates/b/lib.rs");
        assert_eq!((summary.files[2].added, summary.files[2].deleted), (1, 2));
        assert_eq!(summary.files[3].path, "notes.txt");
        assert!(summary.files[3].is_new);
        assert_eq!(summary.files[3].added, 3);
        assert_eq!(summary.total_added, 7);
        assert_eq!(summary.total_deleted, 3);
    }

    #[test]
    fn ignores_read_only_turns_and_previous_turns() {
        let items = vec![
            user_item("turn 1"),
            tool_call(
                "Edit",
                "old.rs",
                "--- a/old.rs\n+++ b/old.rs\n@@ -1 +1 @@\n-a\n+b",
            ),
            assistant_item("turn 1 done"),
            user_item("turn 2"),
            tool_call("Read", "old.rs", "old.rs"),
            assistant_item("turn 2 read only"),
        ];

        assert!(extract_turn_diff(0, &items, 2).is_some());
        assert!(extract_turn_diff(0, &items, 5).is_none());
    }

    #[test]
    fn recognizes_notebook_and_namespaced_edit_tools() {
        assert!(is_file_edit_tool("NotebookEdit"));
        assert!(is_file_edit_tool("mcp__fs__edit_file"));
        assert!(is_file_edit_tool("functions.apply_patch"));
        assert!(!is_file_edit_tool("Bash"));
        assert!(!is_file_edit_tool("Read"));
    }

    #[test]
    fn skips_oversized_tool_payloads_above_64kib_cap() {
        let big_body = "x\n".repeat(MAX_TOOL_PARSE_BYTES / 2 + 16);
        let big_diff = format!("--- a/big.rs\n+++ b/big.rs\n@@ -1 +1 @@\n+{big_body}");
        let big_json = format!(r#"{{"file_path":"big_json.rs","new_string":"{big_body}"}}"#);
        let items = vec![
            user_item("giant edit"),
            tool_call("apply_patch", "", &big_diff),
            tool_call("Edit", "", &big_json),
            assistant_item("done"),
        ];
        assert!(extract_turn_diff(0, &items, 3).is_none());
    }

    #[cfg(unix)]
    #[gpui::test]
    fn turn_diff_card_renders_collapsed_and_expands_to_file_list(cx: &mut gpui::TestAppContext) {
        use crate::shell::tests::{open, state_path};
        use gpui::{Modifiers, px, size};
        use krill_proto::SessionId;
        use krill_proto::agent_history::ChatPollSnapshot;

        const SESSION: SessionId = SessionId(881);
        let (shell, cx) = open(cx, state_path("turn-diff-card-ui"));
        shell.update(cx, |shell, cx| {
            shell.sidebar_collapsed = true;
            shell.panel_collapsed = true;
            let pane = shell.layout.focused().unwrap();
            shell.layout.set_session(pane, SESSION);
            shell.layout.set_chat_view(pane, true);
            shell.apply_chat_poll(
                SESSION,
                ChatPollSnapshot {
                    agent: "claude".into(),
                    bound: true,
                    items: vec![
                        ChatItem {
                            kind: ChatItemKind::User,
                            text: "edit lib".into(),
                            ..Default::default()
                        },
                        ChatItem {
                            kind: ChatItemKind::ToolCall,
                            tool_name: "Edit".into(),
                            file_path: "src/lib.rs".into(),
                            text: "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1,2 @@\n-old\n+new\n+more"
                                .into(),
                            ..Default::default()
                        },
                        ChatItem {
                            kind: ChatItemKind::Assistant,
                            text: "Updated src/lib.rs.".into(),
                            ..Default::default()
                        },
                    ],
                    session_id: "turn-diff-ui".into(),
                    transcript_path: "/fake/turn-diff.jsonl".into(),
                    ..Default::default()
                },
            );
            cx.notify();
        });
        cx.simulate_resize(size(px(800.), px(700.)));
        cx.run_until_parked();

        assert!(cx.debug_bounds("chat-turn-diff-card").is_some());
        assert!(cx.debug_bounds("chat-turn-diff-file").is_none());

        let toggle = cx.debug_bounds("chat-turn-diff-toggle").unwrap();
        cx.simulate_click(toggle.center(), Modifiers::default());
        cx.run_until_parked();

        assert!(cx.debug_bounds("chat-turn-diff-file").is_some());

        // Respect setting native_chat_turn_diff_summary = false.
        cx.update(|_, cx| {
            krill_app_core::settings::edit(cx, |s| s.native_chat_turn_diff_summary = false);
        });
        shell.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert!(cx.debug_bounds("chat-turn-diff-card").is_none());
    }

    #[test]
    fn native_chat_rich_settings_default_on_and_roundtrip_toml_and_json() {
        use krill_app_core::settings::Settings;

        let mut settings = Settings::default();
        assert!(settings.native_chat_turn_diff_summary);
        assert!(settings.native_chat_prompt_suggestions);
        assert!(settings.native_chat_inline_visuals);

        let parsed_empty: Settings = toml::from_str("").unwrap();
        assert!(parsed_empty.native_chat_turn_diff_summary);
        assert!(parsed_empty.native_chat_prompt_suggestions);
        assert!(parsed_empty.native_chat_inline_visuals);

        let parsed_off: Settings = toml::from_str(
            "native_chat_turn_diff_summary = false\nnative_chat_prompt_suggestions = false\nnative_chat_inline_visuals = false\n",
        )
        .unwrap();
        assert!(!parsed_off.native_chat_turn_diff_summary);
        assert!(!parsed_off.native_chat_prompt_suggestions);
        assert!(!parsed_off.native_chat_inline_visuals);

        let json_omitted: Settings = serde_json::from_str("{}").unwrap();
        assert!(json_omitted.native_chat_turn_diff_summary);
        assert!(json_omitted.native_chat_prompt_suggestions);
        assert!(json_omitted.native_chat_inline_visuals);

        settings.native_chat_turn_diff_summary = false;
        settings.native_chat_prompt_suggestions = false;
        settings.native_chat_inline_visuals = false;
        let encoded = toml::to_string(&settings).unwrap();
        assert!(encoded.contains("native_chat_turn_diff_summary = false"));
        assert!(encoded.contains("native_chat_prompt_suggestions = false"));
        assert!(encoded.contains("native_chat_inline_visuals = false"));
    }

    #[test]
    fn chat_log_rebase_preserves_turn_diff_and_visual_source_state() {
        let mut log = super::super::SessionChatLog::default();
        log.toggle_turn_diff(3);
        log.toggle_visual_source_mode(5, 1);
        assert!(log.is_turn_diff_expanded(3));
        assert!(log.is_visual_source_mode(5, 1));

        log.rebase_by(100);
        assert!(!log.is_turn_diff_expanded(3));
        assert!(log.is_turn_diff_expanded(103));
        assert!(!log.is_visual_source_mode(5, 1));
        assert!(log.is_visual_source_mode(105, 1));
    }

    #[test]
    fn multi_file_unified_diff_modified_then_new_preserves_is_new_flags() {
        let diff = "\
--- a/src/existing.rs
+++ b/src/existing.rs
@@ -1 +1,2 @@
-old
+new
+extra
--- /dev/null
+++ b/src/new.rs
@@ -0,0 +1,2 @@
+pub fn fresh() {}
+pub fn second() {}";
        let items = vec![
            user_item("modify existing and add new"),
            tool_call("apply_patch", "", diff),
            assistant_item("done"),
        ];
        let summary = extract_turn_diff(0, &items, 2).expect("summary should exist");
        assert_eq!(summary.files.len(), 2);
        assert_eq!(
            summary.files[0],
            TurnDiffFile {
                path: "src/existing.rs".into(),
                added: 2,
                deleted: 1,
                is_new: false,
            }
        );
        assert_eq!(
            summary.files[1],
            TurnDiffFile {
                path: "src/new.rs".into(),
                added: 2,
                deleted: 0,
                is_new: true,
            }
        );
        assert_eq!(summary.total_added, 4);
        assert_eq!(summary.total_deleted, 1);
    }

    #[test]
    fn multi_file_unified_diff_attributes_deleted_files_first_and_after_other_files() {
        // Case A: deleted file as the first file, followed by a modified file.
        let diff_first = "\
--- a/src/old.rs
+++ /dev/null
@@ -1,2 +0,0 @@
-line1
-line2
--- a/src/keep.rs
+++ b/src/keep.rs
@@ -1 +1 @@
-a
+b";
        let items_first = vec![
            user_item("delete old and edit keep"),
            tool_call("apply_patch", "", diff_first),
            assistant_item("done"),
        ];
        let summary_first = extract_turn_diff(0, &items_first, 2).expect("summary should exist");
        assert_eq!(summary_first.files.len(), 2);
        assert_eq!(
            summary_first.files[0],
            TurnDiffFile {
                path: "src/old.rs".into(),
                added: 0,
                deleted: 2,
                is_new: false,
            }
        );
        assert_eq!(
            summary_first.files[1],
            TurnDiffFile {
                path: "src/keep.rs".into(),
                added: 1,
                deleted: 1,
                is_new: false,
            }
        );

        // Case B: modified file followed by a deleted file (must not merge deletions into prior file).
        let diff_second = "\
--- a/src/keep.rs
+++ b/src/keep.rs
@@ -1 +1 @@
-a
+b
--- a/src/old.rs
+++ /dev/null
@@ -1,3 +0,0 @@
-x
-y
-z";
        let items_second = vec![
            user_item("edit keep then delete old"),
            tool_call("apply_patch", "", diff_second),
            assistant_item("done"),
        ];
        let summary_second = extract_turn_diff(0, &items_second, 2).expect("summary should exist");
        assert_eq!(summary_second.files.len(), 2);
        assert_eq!(
            summary_second.files[0],
            TurnDiffFile {
                path: "src/keep.rs".into(),
                added: 1,
                deleted: 1,
                is_new: false,
            }
        );
        assert_eq!(
            summary_second.files[1],
            TurnDiffFile {
                path: "src/old.rs".into(),
                added: 0,
                deleted: 3,
                is_new: false,
            }
        );
        assert_eq!(summary_second.total_added, 1);
        assert_eq!(summary_second.total_deleted, 4);
    }

    #[test]
    fn unified_diff_strips_tab_timestamp_suffixes_from_paths_and_dev_null() {
        let diff = "\
--- a/src/existing.rs\t2026-12-04 10:00:00.000000000 +0900
+++ b/src/existing.rs\t2026-12-04 10:01:00.000000000 +0900
@@ -1 +1 @@
-old
+new
--- /dev/null\t1970-01-01 00:00:00 +0000
+++ b/src/created.rs\t2026-12-04 10:02:00 +0900
@@ -0,0 +1 @@
+pub fn created() {}
--- a/src/removed.rs\t2026-12-04 10:00:00 +0900
+++ /dev/null\t1970-01-01 00:00:00 +0000
@@ -1 +0,0 @@
-gone";
        let items = vec![
            user_item("timestamped diff headers"),
            tool_call("apply_patch", "", diff),
            assistant_item("done"),
        ];
        let summary = extract_turn_diff(0, &items, 2).expect("summary should exist");
        assert_eq!(summary.files.len(), 3);
        assert_eq!(
            summary.files[0],
            TurnDiffFile {
                path: "src/existing.rs".into(),
                added: 1,
                deleted: 1,
                is_new: false,
            }
        );
        assert_eq!(
            summary.files[1],
            TurnDiffFile {
                path: "src/created.rs".into(),
                added: 1,
                deleted: 0,
                is_new: true,
            }
        );
        assert_eq!(
            summary.files[2],
            TurnDiffFile {
                path: "src/removed.rs".into(),
                added: 0,
                deleted: 1,
                is_new: false,
            }
        );
        assert_eq!(summary.total_added, 2);
        assert_eq!(summary.total_deleted, 2);
    }
}
