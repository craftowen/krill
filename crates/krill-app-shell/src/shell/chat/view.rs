// UI patterns adapted from Orca native-chat (MIT).
// Copyright (c) 2026 Lovecast Inc.
// NativeChatMessageRow.tsx, NativeChatReasoningRow.tsx, NativeChatComposerField.tsx,
// native-chat-autoscroll.ts; rendered with Krill design tokens and GPUI.

use super::body::{ChatBodySegment, normalize_code_language, parse_chat_segments_cached};
use super::work_run::is_other_option_label;
use super::*;
use super::{presentation, work_run};
use gpui::StatefulInteractiveElement as _;
use gpui::Styled;
use gpui::prelude::FluentBuilder as _;
use gpui_component::menu::ContextMenuExt as _;
use gpui_kit_assets::IconName;

const CHAT_TOP_CONTROLS_GROUP: &str = "chat-top-controls";
const MAX_RENDERED_DIFF_LINES: usize = 200;
const MAX_RENDERED_DIFF_LINE_BYTES: usize = krill_app_core::editor::syntax::MAX_SYNTAX_LINE_BYTES;
/// Shared by the pending and the confirmed bubble, so confirming a prompt never moves the feed.
const USER_BUBBLE_MAX_WIDTH: f32 = 0.85;
const USER_BUBBLE_FOLDED_HEIGHT: gpui::Pixels = gpui::px(176.);

struct StreamingPreview {
    reasoning: String,
    reasoning_translated: Option<String>,
    /// Only what the transcript does not hold yet.
    text: String,
}

/// What a live turn's one status line says.
#[derive(Clone)]
struct LiveTurn {
    /// `None` while the turn waits on the user: it neither works nor is it done.
    elapsed: Option<String>,
    phase: Option<String>,
}

impl LiveTurn {
    /// "Working for 11s · Thinking", with the time quiet and the current step readable.
    fn label(&self, palette: &ui::Palette) -> gpui::Div {
        let state = match &self.elapsed {
            Some(time) => ctext::WORKING_FOR.format(&[("time", time)]),
            None => ctext::STATE_WAITING.get().to_owned(),
        };
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap_1()
            .child(
                div()
                    .flex_none()
                    .text_color(palette.muted_foreground)
                    .child(state),
            )
            .children(self.phase.as_ref().map(|phase| {
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(palette.foreground)
                    .child(format!("· {phase}"))
            }))
    }
}

/// What the feed's rows need to know about the live turn they belong to.
struct LiveRows {
    turn: LiveTurn,
    header: std::rc::Rc<super::LiveHeaderProbe>,
    /// The thoughts the live row at the end of the turn already shows.
    thoughts: Option<Arc<StreamingPreview>>,
}

fn truncate_diff_display_line(line: &str) -> std::borrow::Cow<'_, str> {
    if line.len() <= MAX_RENDERED_DIFF_LINE_BYTES {
        return std::borrow::Cow::Borrowed(line);
    }
    let mut cut = MAX_RENDERED_DIFF_LINE_BYTES;
    while cut > 0 && !line.is_char_boundary(cut) {
        cut -= 1;
    }
    let prefix = line.get(..cut).unwrap_or(line);
    let omitted = line.len().saturating_sub(prefix.len());
    std::borrow::Cow::Owned(format!("{prefix} … (+{omitted} bytes)"))
}

fn render_diff_block(palette: &ui::Palette, text: &str) -> AnyElement {
    let mut rows = Vec::new();
    let total_lines = text.lines().count();
    for line in text.lines().take(MAX_RENDERED_DIFF_LINES) {
        let (bg, fg) = if line.starts_with('+') && !line.starts_with("+++") {
            (palette.success.opacity(0.14), palette.foreground)
        } else if line.starts_with('-') && !line.starts_with("---") {
            (palette.destructive.opacity(0.14), palette.foreground)
        } else if line.starts_with("@@") {
            (palette.accent.opacity(0.25), palette.foreground)
        } else if line.starts_with("+++") || line.starts_with("---") || line.starts_with("***") {
            (ui::transparent(), palette.foreground)
        } else {
            (ui::transparent(), palette.muted_foreground)
        };
        let display_line = truncate_diff_display_line(line).into_owned();
        rows.push(
            div()
                .w_full()
                .min_w_0()
                .px_1p5()
                .py_0p5()
                .bg(bg)
                .font_family(ui::FONT_MONO)
                .text_size(ui::TEXT_XS)
                .text_color(fg)
                .child(display_line),
        );
    }
    if total_lines > MAX_RENDERED_DIFF_LINES {
        rows.push(
            div()
                .w_full()
                .px_1p5()
                .py_0p5()
                .text_size(ui::TEXT_2XS)
                .text_color(palette.muted_foreground)
                .child(
                    ctext::DIFF_MORE_LINES
                        .format(&[("n", &(total_lines - MAX_RENDERED_DIFF_LINES).to_string())]),
                ),
        );
    }
    div()
        .w_full()
        .min_w_0()
        .rounded(ui::RADIUS_SM)
        .border_1()
        .border_color(palette.border)
        .bg(palette.muted.opacity(0.35))
        .py_1()
        .flex()
        .flex_col()
        .children(rows)
        .into_any_element()
}

pub(super) struct SegmentStyle<'a> {
    pub(super) pane: super::super::PaneId,
    pub(super) session: SessionId,
    pub(super) key: &'a ChatKey,
    pub(super) abs_idx: usize,
    pub(super) markdown: bool,
    pub(super) stream_fade: bool,
    pub(super) full_width: bool,
    pub(super) text_size: gpui::Rems,
    pub(super) text_color: gpui::Hsla,
    pub(super) epoch: u64,
    pub(super) palette: &'a ui::Palette,
}

#[derive(Clone, Copy)]
struct BotHeaderTasks {
    open: usize,
    needs_you: usize,
    drawer_open: bool,
    compact: bool,
}

impl Shell {
    pub(crate) fn open_chat_markdown_link(
        &mut self,
        pane: Option<super::super::PaneId>,
        host: krill_app_core::hosts::HostId,
        base_dir: Option<&std::path::Path>,
        url: &str,
        event: &gpui::ClickEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        use krill_app_core::terminal::path_link::{
            MarkdownLinkTarget, prefers_system_open, resolve_markdown_link,
            resolve_markdown_link_remote, should_open_link_click,
        };
        if !should_open_link_click(event) {
            return false;
        }
        let target = if host.is_remote() {
            resolve_markdown_link_remote(url, base_dir)
        } else {
            resolve_markdown_link(url, base_dir)
        };
        let Some(target) = target else {
            tracing::warn!(url, "ignoring invalid or disallowed chat markdown link");
            return false;
        };
        match target {
            MarkdownLinkTarget::ExternalUrl(clean) => {
                if let Some(pane) = pane {
                    self.open_terminal_url(pane, &clean, cx);
                } else {
                    cx.open_url(&clean);
                }
                true
            }
            MarkdownLinkTarget::LocalPath {
                path,
                line,
                column,
                dangerous_executable,
                text_script,
            } => {
                if host.is_remote() {
                    self.open_file_on_at(host, path, line.unwrap_or(1), column.unwrap_or(1), cx);
                    return true;
                }
                if !path.exists() {
                    tracing::warn!(
                        path = %path.display(),
                        "chat markdown link target does not exist"
                    );
                    return false;
                }
                if path.is_dir() {
                    if dangerous_executable {
                        #[cfg(test)]
                        self.chat.revealed_paths.push(path);
                        #[cfg(not(test))]
                        krill_app_core::file_format::reveal_local_path(&path, cx);
                    } else {
                        #[cfg(test)]
                        self.chat.opened_system_paths.push(path);
                        #[cfg(not(test))]
                        krill_app_core::file_format::open_local_with_system(&path, cx);
                    }
                    return true;
                }
                if dangerous_executable {
                    if text_script {
                        self.open_file_on_at(
                            host,
                            path,
                            line.unwrap_or(1),
                            column.unwrap_or(1),
                            cx,
                        );
                    } else {
                        #[cfg(test)]
                        self.chat.revealed_paths.push(path);
                        #[cfg(not(test))]
                        krill_app_core::file_format::reveal_local_path(&path, cx);
                    }
                    return true;
                }
                if prefers_system_open(&path) {
                    #[cfg(test)]
                    self.chat.opened_system_paths.push(path);
                    #[cfg(not(test))]
                    krill_app_core::file_format::open_local_with_system(&path, cx);
                    return true;
                }
                if let Some(line) = line {
                    self.open_file_on_at(host, path, line, column.unwrap_or(1), cx);
                } else {
                    self.open_file_on(host, path, cx);
                }
                true
            }
        }
    }

    #[inline(never)]
    pub(super) fn append_chat_segments<T: gpui::ParentElement>(
        &mut self,
        mut container: T,
        text: &str,
        style: &SegmentStyle<'_>,
        cx: &mut Context<Self>,
    ) -> T {
        let pane = style.pane;
        let session = style.session;
        let abs_idx = style.abs_idx;
        let epoch = style.epoch;
        let border = style.palette.border;
        let fg = style.palette.foreground;
        let muted_fg = style.palette.muted_foreground;
        let mut next_code_idx = 0usize;
        let link_host = style.key.0.clone();
        let link_base_dir = self.pane_cwd(pane, cx).or_else(|| {
            self.chat_bot(style.key)
                .and_then(|bot| Self::bot_folder_on(&link_host, bot))
        });
        let log = self.chat.logs.get(style.key);
        let compact = style.markdown
            && !style.stream_fade
            && self.chat_bot(style.key).is_none()
            && !self.chat.finds.contains_key(style.key)
            && log.is_some_and(|l| {
                !l.detailed_view
                    && !abs_idx
                        .checked_sub(l.base_index)
                        .and_then(|rel| l.items.get(rel))
                        .is_some_and(|item| item.is_error)
                    && !l
                        .request_before(abs_idx)
                        .is_some_and(presentation::code_requested)
            });
        let expanded = log.is_some_and(|l| l.expanded_replies.contains(&abs_idx));
        let lead = (compact && !style.stream_fade)
            .then(|| presentation::summary(text))
            .flatten();
        let visible = if expanded { text } else { lead.unwrap_or(text) };
        // The live preview has no transcript item yet and changes on every poll: caching each
        // version would hold them all and push the settled answers out.
        let growing = style.stream_fade
            && log.is_none_or(|l| abs_idx >= l.base_index.saturating_add(l.items.len()));
        let segments: Arc<[ChatBodySegment]> = if growing {
            Arc::from(super::body::parse_chat_segments_uncached(visible))
        } else {
            parse_chat_segments_cached(visible)
        };
        let auto_chart = compact
            && !style.stream_fade
            && krill_app_core::settings::native_chat_inline_visuals(cx);
        let split = auto_chart
            .then(|| presentation::split_comparisons(&segments))
            .flatten();
        let segments = split.as_deref().unwrap_or(&segments);
        let mut has_code = false;
        let has_prose = compact
            && segments
                .iter()
                .any(|s| matches!(s, ChatBodySegment::Text(t) if !t.trim().is_empty()));
        let mut has_chart = false;
        for (seg_idx, segment) in segments.iter().enumerate() {
            container = match segment {
                ChatBodySegment::Text(text) => {
                    if auto_chart && let Some(chart) = presentation::comparison(text, style.palette)
                    {
                        has_chart = true;
                        if !expanded {
                            container = container.child(chart);
                            continue;
                        }
                    }
                    let holder = if style.full_width {
                        div().w_full()
                    } else {
                        div()
                    };
                    container.child(
                        holder
                            .min_w_0()
                            .text_size(style.text_size)
                            .text_color(style.text_color)
                            .child(if style.markdown {
                                let shell = cx.weak_entity();
                                let link_host = link_host.clone();
                                let link_base_dir = link_base_dir.clone();
                                gpui_component::text::TextView::markdown(
                                    SharedString::from(format!(
                                        "chat-markdown-{}-{}-{epoch}-{abs_idx}-{seg_idx}",
                                        pane.get(),
                                        session.0,
                                    )),
                                    text.clone(),
                                )
                                .scrollable(false)
                                .selectable(true)
                                .stream_fade(style.stream_fade)
                                .on_link_click(move |url, event, _, cx| {
                                    if shell
                                        .update(cx, |this, cx| {
                                            this.open_chat_markdown_link(
                                                Some(pane),
                                                link_host.clone(),
                                                link_base_dir.as_deref(),
                                                url,
                                                event,
                                                cx,
                                            );
                                        })
                                        .is_err()
                                        && krill_app_core::terminal::path_link::should_open_link_click(event)
                                    {
                                        krill_app_core::terminal::path_link::open_markdown_link_with_app(
                                            url,
                                            link_base_dir.as_deref(),
                                            cx,
                                        );
                                    }
                                })
                                .into_any_element()
                            } else {
                                gpui_component::SelectableText::new(
                                    SharedString::from(format!(
                                        "chat-text-{}-{}-{epoch}-{abs_idx}-{seg_idx}",
                                        pane.get(),
                                        session.0,
                                    )),
                                    text.clone(),
                                )
                                .into_any_element()
                            }),
                    )
                }
                ChatBodySegment::Code { lang, code } => {
                    let code_idx = next_code_idx;
                    next_code_idx += 1;
                    if krill_app_core::settings::native_chat_inline_visuals(cx)
                        && let Some(visual) = self.cached_inline_visual(
                            style.key,
                            abs_idx,
                            code_idx,
                            lang.as_ref(),
                            code.as_ref(),
                        )
                    {
                        let visual_el = self.render_inline_visual_block(
                            &visual,
                            &super::inline_visual::VisualBlockCtx {
                                pane,
                                session,
                                key: style.key,
                                abs_idx,
                                code_idx,
                                epoch,
                                lang: lang.as_ref(),
                                code,
                                palette: style.palette,
                            },
                            cx,
                        );
                        container = container.child(visual_el);
                        continue;
                    }
                    if compact && should_hide_compact_code_block(has_prose, lang.as_ref()) {
                        has_code = true;
                        if !expanded {
                            continue;
                        }
                    }
                    let display_lang = normalize_code_language(lang.as_ref());
                    let is_copied = self.chat.copied_code.as_ref().is_some_and(|(k, target)| {
                        k == style.key && target.abs_idx == abs_idx && target.block_idx == code_idx
                    });
                    let is_wrapped = self
                        .chat
                        .logs
                        .get(style.key)
                        .is_some_and(|log| log.is_code_wrapped(abs_idx, code_idx));

                    let wrap_button = Button::new(SharedString::from(format!(
                        "chat-wrap-code-{}-{abs_idx}-{code_idx}",
                        pane.get()
                    )))
                    .debug_selector(|| "chat-wrap-code".into())
                    .icon(IconName::TextWrap)
                    .tooltip(if is_wrapped {
                        ctext::DISABLE_LINE_WRAP.get()
                    } else {
                        ctext::WRAP_LINES.get()
                    })
                    .accessibility_label(if is_wrapped {
                        ctext::DISABLE_LINE_WRAP.get()
                    } else {
                        ctext::WRAP_LINES.get()
                    })
                    .toggled(is_wrapped)
                    .ghost()
                    .xsmall()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        let key = (this.layout.host(pane).clone(), session);
                        if let Some(log) = this.chat.logs.get_mut(&key) {
                            log.toggle_code_wrap(abs_idx, code_idx);
                        }
                        cx.notify();
                    }));

                    // The block being written stays plain; it is colored once, when it ends.
                    let syntax = if growing && seg_idx + 1 == segments.len() {
                        ""
                    } else {
                        lang.as_ref()
                    };
                    let copy_key = style.key.clone();
                    let code_for_copy = code.clone();
                    let code_content = div()
                        .id(SharedString::from(format!(
                            "chat-code-{}-{abs_idx}-{code_idx}",
                            pane.get()
                        )))
                        .debug_selector(|| "chat-code-content".into())
                        .w_full()
                        .min_w_0()
                        .when(is_wrapped, |d| d.overflow_hidden().whitespace_normal())
                        .when(!is_wrapped, |d| d.overflow_x_scroll().whitespace_nowrap())
                        .p_3()
                        .when(display_lang.is_none(), |d| d.pr(gpui::px(64.)))
                        .font_family(ui::FONT_MONO)
                        .text_size(ui::TEXT_SM)
                        .text_color(fg)
                        .child(super::code_view::SelectableHighlightedText::new(
                            SharedString::from(format!(
                                "chat-code-text-{}-{}-{epoch}-{abs_idx}-{code_idx}",
                                pane.get(),
                                session.0,
                            )),
                            syntax,
                            code.clone(),
                            cx,
                        ));

                    let mut block = div()
                        .relative()
                        .w_full()
                        .min_w_0()
                        .rounded(ui::RADIUS_MD)
                        .border_1()
                        .border_color(border)
                        .bg(style.palette.muted)
                        .overflow_hidden()
                        .flex()
                        .flex_col();

                    if let Some(label) = display_lang {
                        let copy_btn = ui::button_with_reserved_label(
                            SharedString::from(format!(
                                "chat-copy-code-{}-{abs_idx}-{code_idx}",
                                pane.get()
                            )),
                            ctext::COPY_CODE.get(),
                            ctext::COPIED.get(),
                            is_copied,
                        )
                        .debug_selector(|| "chat-copy-code".into())
                        .icon(if is_copied {
                            IconName::Check
                        } else {
                            IconName::Copy
                        })
                        .ghost()
                        .xsmall()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.copy_chat_code_block(
                                copy_key.clone(),
                                abs_idx,
                                code_idx,
                                &code_for_copy,
                                cx,
                            );
                        }));

                        block = block
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "chat-code-header-{}-{abs_idx}-{code_idx}",
                                        pane.get()
                                    )))
                                    .debug_selector(|| "chat-code-header".into())
                                    .h(gpui::px(30.))
                                    .w_full()
                                    .min_w_0()
                                    .px_3()
                                    .border_b_1()
                                    .border_color(border)
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .font_family(ui::FONT_MONO)
                                            .text_size(ui::TEXT_XS)
                                            .text_color(muted_fg)
                                            .child(label),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .child(wrap_button)
                                            .child(copy_btn),
                                    ),
                            )
                            .child(code_content);
                    } else {
                        let copy_btn = Button::new(SharedString::from(format!(
                            "chat-copy-code-{}-{abs_idx}-{code_idx}",
                            pane.get()
                        )))
                        .debug_selector(|| "chat-copy-code".into())
                        .icon(if is_copied {
                            IconName::Check
                        } else {
                            IconName::Copy
                        })
                        .tooltip(if is_copied {
                            ctext::COPIED.get()
                        } else {
                            ctext::COPY_CODE.get()
                        })
                        .accessibility_label(if is_copied {
                            ctext::COPIED.get()
                        } else {
                            ctext::COPY_CODE.get()
                        })
                        .ghost()
                        .xsmall()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.copy_chat_code_block(
                                copy_key.clone(),
                                abs_idx,
                                code_idx,
                                &code_for_copy,
                                cx,
                            );
                        }));

                        // CHAT-20: Reserve top-right clearance and place floating wrap/copy controls
                        // on a subtle pill surface so wide/scrolled headerless code is never occluded.
                        let pill_bg = ui::palette(cx).muted.opacity(0.92);
                        block = block.child(code_content.pr(gpui::px(64.))).child(
                            div()
                                .absolute()
                                .top_2()
                                .right_2()
                                .rounded(ui::RADIUS_SM)
                                .bg(pill_bg)
                                .px_0p5()
                                .py_0p5()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(wrap_button)
                                .child(copy_btn),
                        );
                    }

                    container.child(block)
                }
            };
        }
        if lead.is_some() || has_code || has_chart {
            let label = if has_chart && !has_code && lead.is_none() {
                if expanded {
                    ctext::SHOW_COMPARISON.get()
                } else {
                    ctext::SHOW_TABLE.get()
                }
            } else {
                match (has_code, expanded) {
                    (true, false) => ctext::SHOW_CODE.get(),
                    (true, true) => ctext::HIDE_CODE.get(),
                    (false, false) => ctext::SHOW_REPLY.get(),
                    (false, true) => ctext::HIDE_REPLY.get(),
                }
            };
            let key = style.key.clone();
            container = container.child(
                div().flex().child(
                    Button::new(SharedString::from(format!(
                        "chat-reply-expand-{}-{abs_idx}",
                        pane.get()
                    )))
                    .debug_selector(|| "chat-reply-expand".into())
                    .ghost()
                    .small()
                    .icon(if expanded {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .label(label)
                    .accessibility_label(label)
                    .text_color(muted_fg)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(log) = this.chat.logs.get_mut(&key)
                            && log.epoch == epoch
                        {
                            if !log.expanded_replies.remove(&abs_idx) {
                                log.expanded_replies.insert(abs_idx);
                            }
                            log.mark_row_layout_dirty(abs_idx);
                            cx.notify();
                        }
                    })),
                ),
            );
        }
        container
    }
}

impl Shell {
    #[expect(
        clippy::too_many_arguments,
        reason = "display row rendering needs list coordinates and agent state"
    )]
    fn render_display_row(
        &mut self,
        pane: super::super::PaneId,
        session: SessionId,
        row: &work_run::DisplayRow,
        row_ix: usize,
        row_count: usize,
        has_unmerged_new_turn: bool,
        joins_activity_below: bool,
        list_state: &gpui::ListState,
        agent_state: krill_proto::control::AgentState,
        live: Option<&LiveRows>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_last_row = row_ix + 1 == row_count && !has_unmerged_new_turn;
        let key = (self.layout.host(pane).clone(), session);
        let is_find_match = self.active_chat_find_row(&key) == Some(row_ix);
        let row_el = match row {
            work_run::DisplayRow::Item { item, .. }
                if live
                    .and_then(|live| live.thoughts.as_ref())
                    .is_some_and(|live| work_run::is_live_thought(item, &live.reasoning)) =>
            {
                return div().into_any_element();
            }
            work_run::DisplayRow::Item { abs_idx, item } => self.render_chat_item(
                pane,
                session,
                *abs_idx,
                item,
                row_ix,
                is_last_row,
                list_state,
                agent_state,
                cx,
            ),
            work_run::DisplayRow::QuestionBatch { items } => {
                self.render_question_batch(pane, session, items, cx)
            }
            work_run::DisplayRow::WorkRun(run) => {
                self.render_work_run(pane, session, run, is_last_row, agent_state, cx)
            }
            work_run::DisplayRow::ItemNote { note, .. } => match &note.action {
                work_run::NoteAction::Memory(receipt) => {
                    self.render_memory_note(pane, session, row_ix, note.at_ms, receipt, cx)
                }
                work_run::NoteAction::CreateOffer(offer) => {
                    self.render_create_offer(pane, session, offer, cx)
                }
                _ => self.render_item_note(pane, row_ix, note, joins_activity_below, cx),
            },
            work_run::DisplayRow::TimeDivider { at_ms, .. } => self.render_time_divider(*at_ms, cx),
            work_run::DisplayRow::BotCard { abs_idx, card } => {
                self.render_bot_chat_card(pane, session, *abs_idx, card, joins_activity_below, cx)
            }
            work_run::DisplayRow::TurnBar {
                user_abs_idx,
                worked_secs,
                folds,
                expanded,
                ..
            } => match live {
                Some(live) if row.is_live_turn_bar() => {
                    self.render_live_turn_header(pane, &key, Some(*user_abs_idx), live, cx)
                }
                _ => self.render_turn_bar(
                    pane,
                    session,
                    *user_abs_idx,
                    *worked_secs,
                    *folds,
                    *expanded,
                    cx,
                ),
            },
            work_run::DisplayRow::Notice { abs_idx, notice } => self.render_inbound_notice(
                pane,
                session,
                *abs_idx,
                row_ix,
                notice,
                joins_activity_below,
                cx,
            ),
            work_run::DisplayRow::ContextCleared { abs_idx } => Self::render_divider_row(
                SharedString::from(format!("chat-context-cleared-{}-{abs_idx}", pane.get())),
                "chat-context-cleared-divider",
                ctext::CONTEXT_CLEARED.get(),
                cx,
            ),
            work_run::DisplayRow::HarnessSwitch { abs_idx, label } => Self::render_divider_row(
                SharedString::from(format!("chat-harness-switch-{}-{abs_idx}", pane.get())),
                "chat-harness-switch-divider",
                label.clone(),
                cx,
            ),
            work_run::DisplayRow::ContextRollover {
                abs_idx,
                label,
                summary,
            } => {
                self.render_rollover_divider_row(pane, &key, *abs_idx, label, summary.as_ref(), cx)
            }
            work_run::DisplayRow::UnreadDivider { first_abs_idx } => Self::render_divider_row(
                SharedString::from(format!(
                    "chat-unread-divider-{}-{first_abs_idx}",
                    pane.get()
                )),
                "chat-unread-divider",
                ctext::UNREAD_DIVIDER.get(),
                cx,
            ),
        };
        if is_find_match {
            let palette = ui::palette(cx);
            div()
                .w_full()
                .min_w_0()
                .rounded(ui::RADIUS_MD)
                .border_l_2()
                .border_color(palette.ring)
                .bg(palette.accent.opacity(0.25))
                .child(row_el)
                .into_any_element()
        } else {
            row_el
        }
    }

    #[inline(never)]
    fn render_work_run(
        &mut self,
        pane: super::super::PaneId,
        session: SessionId,
        run: &work_run::WorkRun,
        is_last_row: bool,
        agent_state: krill_proto::control::AgentState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = (self.layout.host(pane).clone(), session);
        let palette = ui::palette(cx);
        let fg = palette.foreground;
        let muted_fg = palette.muted_foreground;
        let run_span = run.span;
        let run_is_live = is_last_row && agent_state == krill_proto::control::AgentState::Working;
        let run_expanded = self
            .chat
            .logs
            .get(&key)
            .is_some_and(|log| log.is_run_expanded(run_span));
        let simple = !run_expanded && !self.chat.logs.get(&key).is_some_and(|l| l.detailed_view);
        let collapsed_label = if simple {
            ctext::WORK_HISTORY.get().to_owned()
        } else {
            let summary = run.header_label(run_is_live);
            let active_detail = run.active_detail_with(|abs_idx| {
                self.chat.is_showing_original_thinking_item(&key, abs_idx)
            });
            if run_is_live && !active_detail.is_empty() {
                format!("{summary} · {active_detail}")
            } else {
                summary
            }
        };
        let progress = run.progress_label(run_is_live);
        let failed = if simple {
            (run.counts.errors > 0)
                .then(|| ctext::WORK_ERRORS.format(&[("n", &run.counts.errors.to_string())]))
        } else {
            run.failed_count_label()
        };
        let diff_summary = if simple && run.counts.errors > 0 {
            None
        } else {
            run.diff_summary_label()
        };
        let run_elapsed_secs = self
            .chat
            .logs
            .get(&key)
            .and_then(|log| log.run_elapsed_secs(run_span.start(), std::time::Instant::now()));
        let elapsed = run_elapsed_secs.map(work_run::format_elapsed_secs);
        let item_selector = format!("chat-item-{}-{}", pane.get(), run_span.start());
        let debug_selector = item_selector.clone();
        let mut container = div()
            .id(SharedString::from(item_selector))
            .debug_selector(move || debug_selector.clone())
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .id(SharedString::from(format!(
                        "chat-work-run-{}-{}",
                        pane.get(),
                        run_span.start()
                    )))
                    .debug_selector(|| "chat-work-run-toggle".into())
                    .role(gpui::Role::Button)
                    .aria_label(if run_expanded {
                        ctext::RUN_HIDE.get()
                    } else {
                        ctext::RUN_SHOW.get()
                    })
                    .aria_expanded(run_expanded)
                    .tab_index(0)
                    .cursor_pointer()
                    .rounded(ui::RADIUS_SM)
                    .hover(|s| s.bg(palette.muted.opacity(0.6)))
                    .focus_visible(|s| s.bg(palette.muted.opacity(0.6)))
                    .w_full()
                    .min_w_0()
                    .min_h(gpui::px(26.))
                    .px_1p5()
                    .py_0p5()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(log) = this
                            .chat
                            .logs
                            .get_mut(&(this.layout.host(pane).clone(), session))
                        {
                            log.toggle_run(run_span);
                        }
                        cx.notify();
                    }))
                    .when(!simple, |row| {
                        row.child(
                            div().flex_none().flex().items_center().child(
                                gpui_component::Icon::new(run.header_icon())
                                    .with_size(ui::ICON_MD)
                                    .text_color(if run.counts.errors > 0 {
                                        palette.warning
                                    } else {
                                        muted_fg
                                    }),
                            ),
                        )
                    })
                    .child(
                        div()
                            .when(simple && diff_summary.is_none(), |d| d.min_w_0().truncate())
                            .when(!simple || diff_summary.is_some(), |d| {
                                d.flex_1().min_w_0().truncate()
                            })
                            .text_size(if simple { ui::TEXT_SM } else { ui::TEXT_XS })
                            .font_weight(if simple {
                                gpui::FontWeight::NORMAL
                            } else {
                                gpui::FontWeight::MEDIUM
                            })
                            .text_color(if run_is_live { fg } else { muted_fg })
                            .child(collapsed_label),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .children(failed.map(|label| {
                                div()
                                    .text_size(ui::TEXT_XS)
                                    .debug_selector(|| "chat-intermediate-errors".into())
                                    .text_color(palette.warning)
                                    .child(label)
                            }))
                            .children(diff_summary.map(|label| {
                                div()
                                    .id(SharedString::from(format!(
                                        "chat-work-run-diff-{}-{}",
                                        pane.get(),
                                        run_span.start()
                                    )))
                                    .debug_selector(|| "chat-work-run-diff-summary".into())
                                    .text_size(ui::TEXT_XS)
                                    .text_color(muted_fg)
                                    .child(label)
                            }))
                            .when(!simple, |d| {
                                d.children(progress.map(|label| {
                                    div()
                                        .font_family(ui::FONT_MONO)
                                        .text_size(ui::TEXT_XS)
                                        .text_color(muted_fg)
                                        .child(label)
                                }))
                                .children(elapsed.map(|label| {
                                    div()
                                        .font_family(ui::FONT_MONO)
                                        .text_size(ui::TEXT_XS)
                                        .text_color(muted_fg)
                                        .child(label)
                                }))
                            })
                            .child(
                                gpui_component::Icon::new(if run_expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .with_size(ui::ICON_XS)
                                .text_color(muted_fg),
                            ),
                    ),
            );
        if run_is_live
            && let Some(steps) = self.chat.logs.get(&key).and_then(presentation::active_plan)
        {
            let current = steps
                .iter()
                .position(|s| s.status == "in_progress")
                .or_else(|| steps.iter().position(|s| s.status == "pending"))
                .unwrap_or(steps.len());
            let start = current.saturating_sub(1).min(steps.len().saturating_sub(3));
            let mut plan = div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .mt_1()
                .debug_selector(|| "chat-work-plan".into());
            for step in steps.into_iter().skip(start).take(3) {
                let (icon, color) = match step.status.as_str() {
                    "completed" => (IconName::Check, palette.success),
                    "in_progress" => (IconName::ChevronRight, palette.warning),
                    _ => (IconName::Circle, muted_fg),
                };
                plan = plan.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .child(
                            gpui_component::Icon::new(icon)
                                .with_size(ui::ICON_SM)
                                .text_color(color),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(ui::TEXT_SM)
                                .text_color(if step.status == "in_progress" {
                                    fg
                                } else {
                                    muted_fg
                                })
                                .child(step.step),
                        ),
                );
            }
            container = container.child(plan);
        }
        if run_expanded {
            let mut body_col = div()
                .ml(gpui::px(7.))
                .pl(gpui::px(13.))
                .mt_0p5()
                .min_w_0()
                .border_l_1()
                .border_color(palette.border)
                .flex()
                .flex_col()
                .gap_0p5();
            for step in &run.steps {
                body_col =
                    body_col.child(self.render_work_step(pane, session, step, run_is_live, cx));
            }
            container = container.child(body_col);
        }
        div()
            .w_full()
            .min_w_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                    .pb_3()
                    .flex()
                    .child(container),
            )
            .into_any_element()
    }

    #[inline(never)]
    fn render_work_step(
        &mut self,
        pane: super::super::PaneId,
        session: SessionId,
        step: &work_run::WorkStep,
        run_is_live: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = (self.layout.host(pane).clone(), session);
        let palette = ui::palette(cx);
        let fg = palette.foreground;
        let muted_fg = palette.muted_foreground;
        let step_abs_idx = step.primary_abs_idx();

        if let work_run::WorkStep::Note { item, .. } = step {
            return div()
                .id(SharedString::from(format!(
                    "chat-work-note-{}-{step_abs_idx}",
                    pane.get()
                )))
                .debug_selector(|| "chat-work-note".into())
                .w_full()
                .min_w_0()
                .min_h(gpui::px(24.))
                .px_1()
                .py_0p5()
                .flex()
                .items_start()
                .gap_1p5()
                .child(
                    div().flex_none().pt_0p5().child(
                        gpui_component::Icon::new(step.icon())
                            .with_size(ui::ICON_SM)
                            .text_color(muted_fg),
                    ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(ui::TEXT_XS)
                        .text_color(muted_fg)
                        .child(gpui_component::SelectableText::new(
                            SharedString::from(format!(
                                "chat-work-note-text-{}-{}-{}-{step_abs_idx}",
                                pane.get(),
                                session.0,
                                self.chat.logs.get(&key).map_or(0, |log| log.epoch),
                            )),
                            item.text.trim().to_owned(),
                        )),
                )
                .into_any_element();
        }

        let step_expanded = self
            .chat
            .logs
            .get(&key)
            .is_some_and(|log| log.is_step_expanded(step_abs_idx));
        let epoch = self.chat.logs.get(&key).map_or(0, |log| log.epoch);
        let is_copied = self
            .chat
            .copied_item
            .as_ref()
            .is_some_and(|(copied_key, idx, at)| {
                *copied_key == key && *idx == step_abs_idx && at.elapsed() < Duration::from_secs(2)
            });
        let is_reasoning_step = matches!(step, work_run::WorkStep::Reasoning { .. });
        let has_reasoning_translation = step.has_reasoning_translation();
        let show_original = is_reasoning_step
            && self
                .chat
                .is_showing_original_thinking_item(&key, step_abs_idx);
        let showing_translation = has_reasoning_translation && !show_original;
        let headline = step.headline_for(show_original);
        let verb = step.verb(run_is_live);
        let step_is_live = run_is_live && step.is_pending_call();
        let file_path = step.file_path();
        let copy_text = step.copy_text_for(show_original);
        let sections = step.body_sections_for(show_original);

        let toggle = div()
            .id(SharedString::from(format!(
                "chat-disclosure-{}-{step_abs_idx}",
                pane.get()
            )))
            .debug_selector(|| "chat-disclosure".into())
            .role(gpui::Role::Button)
            .aria_label(if step_expanded {
                ctext::HIDE_DETAILS.get()
            } else {
                ctext::SHOW_DETAILS.get()
            })
            .aria_expanded(step_expanded)
            .tab_index(0)
            .cursor_pointer()
            .hover(|s| s.bg(palette.muted.opacity(0.6)))
            .focus_visible(|s| s.bg(palette.muted.opacity(0.6)))
            .flex_1()
            .min_w_0()
            .rounded(ui::RADIUS_XS)
            .px_1()
            .py_0p5()
            .flex()
            .items_center()
            .gap_1p5()
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(log) = this
                    .chat
                    .logs
                    .get_mut(&(this.layout.host(pane).clone(), session))
                {
                    log.toggle_step(step_abs_idx);
                }
                cx.notify();
            }))
            .child(
                div().flex_none().flex().items_center().child(
                    gpui_component::Icon::new(step.icon())
                        .with_size(ui::ICON_SM)
                        .text_color(if step.is_error() {
                            palette.destructive
                        } else if step_is_live {
                            palette.agent_working()
                        } else {
                            muted_fg
                        }),
                ),
            )
            .child(
                div()
                    .flex_none()
                    .max_w(gpui::rems(7.5))
                    .truncate()
                    .text_size(ui::TEXT_XS)
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(if step.is_error() {
                        palette.destructive
                    } else {
                        muted_fg
                    })
                    .child(verb),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(ui::TEXT_XS)
                    .text_color(if step.is_error() {
                        palette.destructive
                    } else {
                        fg
                    })
                    .child(headline),
            )
            .children(showing_translation.then(|| {
                div()
                    .flex_none()
                    .debug_selector(|| "chat-work-step-reasoning-translated-badge".into())
                    .child(ui::badge(
                        palette,
                        ui::BadgeTone::Muted,
                        ctext::THINKING_TRANSLATED_BADGE.get(),
                    ))
            }))
            .child(
                div().flex_none().flex().items_center().child(
                    gpui_component::Icon::new(if step_expanded {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .with_size(ui::ICON_XS)
                    .text_color(muted_fg),
                ),
            );

        let header = div()
            .w_full()
            .min_w_0()
            .min_h(gpui::px(26.))
            .px_1()
            .py_0p5()
            .flex()
            .items_center()
            .gap_1p5()
            .child(toggle)
            .children((!file_path.is_empty()).then(|| {
                let open_host = self.layout.host(pane).clone();
                let file_path_owned = file_path.to_owned();
                let raw_path = std::path::PathBuf::from(&file_path_owned);
                let path = if raw_path.is_relative() {
                    self.pane_cwd(pane, cx)
                        .map_or_else(|| raw_path.clone(), |cwd| cwd.join(&raw_path))
                } else {
                    raw_path
                };
                let file_label = std::path::Path::new(&file_path_owned)
                    .file_name()
                    .map_or_else(
                        || file_path_owned.clone(),
                        |name| name.to_string_lossy().into_owned(),
                    );
                div()
                    .flex_none()
                    .max_w(gpui::rems(5.5))
                    .overflow_hidden()
                    .child(
                        Button::new(SharedString::from(format!(
                            "chat-open-file-{}-{step_abs_idx}",
                            pane.get()
                        )))
                        .debug_selector(|| "chat-open-file".into())
                        .label(file_label)
                        .max_w_full()
                        .overflow_hidden()
                        .tooltip(file_path_owned.clone())
                        .accessibility_label(file_path_owned)
                        .ghost()
                        .xsmall()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_file_on_at(open_host.clone(), path.clone(), 1, 1, cx);
                        })),
                    )
            }))
            .children(has_reasoning_translation.then(|| {
                let toggle_label = if show_original {
                    ctext::SHOW_TRANSLATED_THINKING.get()
                } else {
                    ctext::SHOW_ORIGINAL_THINKING.get()
                };
                let toggle_key = key.clone();
                div().flex_none().child(
                    Button::new(SharedString::from(format!(
                        "chat-work-step-reasoning-toggle-orig-{}-{step_abs_idx}",
                        pane.get()
                    )))
                    .debug_selector(|| "chat-reasoning-toggle-orig".into())
                    .label(toggle_label)
                    .accessibility_label(toggle_label)
                    .ghost()
                    .xsmall()
                    .text_color(muted_fg)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.chat
                            .toggle_original_thinking_item(&toggle_key, step_abs_idx);
                        cx.notify();
                    })),
                )
            }))
            .children((!copy_text.is_empty()).then(|| {
                let copy_key = key.clone();
                div().flex_none().child(
                    Button::new(SharedString::from(format!(
                        "chat-copy-{}-{step_abs_idx}",
                        pane.get()
                    )))
                    .debug_selector(|| "chat-copy-item".into())
                    .icon(if is_copied {
                        IconName::Check
                    } else {
                        IconName::Copy
                    })
                    .tooltip(if is_copied {
                        ctext::COPIED.get()
                    } else {
                        ctext::COPY.get()
                    })
                    .accessibility_label(if is_copied {
                        ctext::COPIED.get()
                    } else {
                        ctext::COPY.get()
                    })
                    .ghost()
                    .xsmall()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy_text.clone()));
                        this.mark_chat_item_copied(copy_key.clone(), step_abs_idx, cx);
                        cx.notify();
                    })),
                )
            }));

        let mut step_el = div().w_full().min_w_0().flex().flex_col().child(header);
        if step_expanded && !sections.is_empty() {
            let mut body = div()
                .id(SharedString::from(format!(
                    "chat-body-{}-{step_abs_idx}",
                    pane.get()
                )))
                .debug_selector(|| "chat-message-body".into())
                .w_full()
                .min_w_0()
                .max_h(gpui::px(360.))
                .overflow_y_scroll()
                .pl(gpui::px(22.))
                .pr_1()
                .pb_2()
                .pt_1()
                .flex()
                .flex_col()
                .gap_2();
            for section in sections {
                let mut section_el = div().w_full().min_w_0().flex().flex_col().gap_1();
                if let Some(label) = section.label {
                    section_el = section_el.child(
                        div()
                            .text_size(ui::TEXT_2XS)
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(muted_fg)
                            .child(label),
                    );
                }
                if work_run::is_unified_diff(section.text) {
                    section_el = section_el.child(render_diff_block(palette, section.text));
                } else {
                    section_el = self.append_chat_segments(
                        section_el,
                        section.text,
                        &SegmentStyle {
                            pane,
                            session,
                            key: &key,
                            abs_idx: section.abs_idx,
                            markdown: false,
                            stream_fade: false,
                            full_width: true,
                            text_size: ui::TEXT_SM,
                            text_color: muted_fg,
                            epoch,
                            palette,
                        },
                        cx,
                    );
                }
                body = body.child(section_el);
            }
            step_el = step_el.child(body);
        }
        step_el.into_any_element()
    }
    #[expect(
        clippy::too_many_arguments,
        reason = "chat item rendering needs list scroll handle and agent state"
    )]
    #[inline(never)]
    fn render_chat_item(
        &mut self,
        pane: super::super::PaneId,
        session: SessionId,
        abs_idx: usize,
        item: &Arc<ChatItem>,
        row_ix: usize,
        is_last_row: bool,
        list_state: &gpui::ListState,
        agent_state: krill_proto::control::AgentState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if item.kind == ChatItemKind::Assistant {
            if super::bot_rows::is_delegation_row(item) {
                let key = (self.layout.host(pane).clone(), session);
                return self.render_delegation_card(pane, &key, abs_idx, item, cx);
            }
            self.render_assistant_chat_item(
                pane,
                session,
                abs_idx,
                item,
                row_ix,
                is_last_row,
                list_state,
                agent_state,
                cx,
            )
        } else {
            self.render_other_chat_item(pane, session, abs_idx, item, cx)
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "assistant item rendering needs list scroll handle and agent state"
    )]
    #[inline(never)]
    fn render_assistant_chat_item(
        &mut self,
        pane: super::super::PaneId,
        session: SessionId,
        abs_idx: usize,
        item: &Arc<ChatItem>,
        row_ix: usize,
        is_last_row: bool,
        list_state: &gpui::ListState,
        agent_state: krill_proto::control::AgentState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = (self.layout.host(pane).clone(), session);
        let palette = ui::palette(cx);
        let fg = palette.foreground;
        let muted_fg = palette.muted_foreground;
        let epoch = self.chat.logs.get(&key).map_or(0, |log| log.epoch);
        let is_copied = self
            .chat
            .copied_item
            .as_ref()
            .is_some_and(|(copied_key, idx, at)| {
                *copied_key == key && *idx == abs_idx && at.elapsed() < Duration::from_secs(2)
            });
        let open_file_button = (!item.file_path.is_empty()).then(|| {
            let open_host = self.layout.host(pane).clone();
            let raw_path = std::path::PathBuf::from(&item.file_path);
            let path = if raw_path.is_relative() {
                self.pane_cwd(pane, cx)
                    .map_or_else(|| raw_path.clone(), |cwd| cwd.join(&raw_path))
            } else {
                raw_path
            };
            Button::new(SharedString::from(format!(
                "chat-open-file-{}-{abs_idx}",
                pane.get()
            )))
            .debug_selector(|| "chat-open-file".into())
            .label(
                std::path::Path::new(&item.file_path)
                    .file_name()
                    .map_or_else(
                        || item.file_path.clone(),
                        |name| name.to_string_lossy().into_owned(),
                    ),
            )
            .max_w(gpui::rems(5.5))
            .overflow_hidden()
            .tooltip(item.file_path.clone())
            .accessibility_label(item.file_path.clone())
            .ghost()
            .xsmall()
            .on_click(cx.listener(move |this, _, _, cx| {
                this.open_file_on_at(open_host.clone(), path.clone(), 1, 1, cx);
            }))
        });
        let copy_button = (!item.text.trim().is_empty()).then(|| {
            // Defer `krill_term::select::clean_text` into the click handler via `Arc<ChatItem>`
            // so visible assistant cards do zero text-cleaning allocations per render frame.
            let copy_item = Arc::clone(item);
            let copy_key = key.clone();
            Button::new(SharedString::from(format!(
                "chat-copy-{}-{abs_idx}",
                pane.get()
            )))
            .debug_selector(|| "chat-copy-item".into())
            .icon(if is_copied {
                IconName::Check
            } else {
                IconName::Copy
            })
            .tooltip(if is_copied {
                ctext::COPIED.get()
            } else {
                ctext::COPY_MESSAGE.get()
            })
            .accessibility_label(if is_copied {
                ctext::COPIED.get()
            } else {
                ctext::COPY_MESSAGE.get()
            })
            .ghost()
            .small()
            .text_color(if is_copied { palette.success } else { muted_fg })
            .on_click(cx.listener(move |this, _, _, cx| {
                let copy_text = krill_term::select::clean_text(&copy_item.text);
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy_text));
                this.mark_chat_item_copied(copy_key.clone(), abs_idx, cx);
                cx.notify();
            }))
        });
        let is_bot_chat_msg = self.chat_bot(&key).is_some();
        let reply_button = (is_bot_chat_msg && !item.text.trim().is_empty()).then(|| {
            let reply_item = Arc::clone(item);
            let reply_key = key.clone();
            let label = krill_bots_ui::bots::i18n::CHAT_REPLY_ACTION.get();
            Button::new(SharedString::from(format!(
                "chat-reply-{}-{abs_idx}",
                pane.get()
            )))
            .debug_selector(|| "chat-reply-item".into())
            .icon(IconName::Reply)
            .label(label)
            .tooltip(label)
            .accessibility_label(label)
            .ghost()
            .small()
            .text_color(muted_fg)
            .on_click(cx.listener(move |this, _, window, cx| {
                let reply_text = krill_term::select::clean_text(&reply_item.text);
                this.set_chat_reply_target(&reply_key, &reply_text, None, window, cx);
            }))
        });
        let quote_button = (!item.text.trim().is_empty()).then(|| {
            let quote_item = Arc::clone(item);
            let quote_key = key.clone();
            Button::new(SharedString::from(format!(
                "chat-quote-{}-{abs_idx}",
                pane.get()
            )))
            .debug_selector(|| "chat-quote-item".into())
            .icon(IconName::Quote)
            .tooltip(ctext::QUOTE_MESSAGE.get())
            .accessibility_label(ctext::QUOTE_MESSAGE.get())
            .ghost()
            .small()
            .text_color(muted_fg)
            .on_click(cx.listener(move |this, _, window, cx| {
                let quote_text = krill_term::select::clean_text(&quote_item.text);
                this.quote_text_into_chat_composer(&quote_key, &quote_text, window, cx);
            }))
        });
        let item_selector = format!("chat-item-{}-{abs_idx}", pane.get());
        let debug_selector = item_selector.clone();
        let body = self.append_chat_segments(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_3()
                .id(SharedString::from(format!(
                    "chat-body-{}-{abs_idx}",
                    pane.get()
                )))
                .debug_selector(|| "chat-message-body".into()),
            &item.text,
            &SegmentStyle {
                pane,
                session,
                key: &key,
                abs_idx,
                markdown: true,
                stream_fade: is_last_row
                    && agent_state == krill_proto::control::AgentState::Working,
                full_width: true,
                text_size: ui::TEXT_MD,
                text_color: fg,
                epoch,
                palette,
            },
            cx,
        );
        let marks = self
            .chat
            .logs
            .get(&key)
            .and_then(|log| log.cached_feed.as_ref())
            .and_then(|feed| feed.marks(abs_idx))
            .cloned()
            .unwrap_or_default();
        let tags = self.render_item_tags(pane, &key, &abs_idx.to_string(), &marks.items, cx);
        let task_card = self.render_task_card(pane, &key, abs_idx, item, cx);
        let artifact_cards = self.render_reply_artifacts(pane, &key, abs_idx, &marks.artifacts, cx);
        let time_badge = Self::chat_message_time(pane, abs_idx, &item.at, muted_fg);
        let latest_response = self
            .chat
            .logs
            .get(&key)
            .and_then(|log| log.cached_feed.as_ref())
            .and_then(|feed| feed.latest_assistant_abs_idx())
            == Some(abs_idx);
        let show_footer = (!is_last_row
            || agent_state != krill_proto::control::AgentState::Working)
            && (time_badge.is_some() || !item.text.trim().is_empty() || !item.file_path.is_empty());
        let scroll_list = list_state.clone();
        let scroll_top_btn = Button::new(SharedString::from(format!(
            "chat-scroll-top-{}-{abs_idx}",
            pane.get()
        )))
        .debug_selector(|| "chat-scroll-top".into())
        .icon(IconName::ArrowUp)
        .tooltip(ctext::SCROLL_MESSAGE_TO_TOP.get())
        .accessibility_label(ctext::SCROLL_MESSAGE_TO_TOP.get())
        .ghost()
        .small()
        .text_color(muted_fg)
        .on_click(cx.listener(move |_, _, _, cx| {
            scroll_list.scroll_to(gpui::ListOffset {
                item_ix: row_ix,
                offset_in_item: gpui::px(0.),
            });
            cx.notify();
        }));
        let fork_rewind_busy = self.chat.fork_rewind_tasks.contains_key(&key);
        let can_fork = self.layout.session(pane).is_some()
            && self.layout.file(pane).is_none()
            && self
                .chat
                .logs
                .get(&key)
                .is_some_and(|log| log.turn_index_for_abs_idx(abs_idx).is_some());
        let supports_rewind =
            krill_proto::agent::canonical_id(&self.chat_agent_id(&key, cx)) == "claude";
        let fork_button = can_fork.then(|| {
            Button::new(SharedString::from(format!(
                "chat-fork-{}-{abs_idx}",
                pane.get()
            )))
            .debug_selector(|| "chat-fork-item".into())
            .icon(IconName::GitFork)
            .tooltip(ctext::FORK_FROM_RESPONSE_TIP.get())
            .accessibility_label(ctext::FORK_FROM_RESPONSE.get())
            .ghost()
            .small()
            .disabled(fork_rewind_busy)
            .text_color(muted_fg)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.fork_chat_from_turn(pane, abs_idx, cx);
            }))
        });
        let rewind_button = (can_fork && supports_rewind).then(|| {
            Button::new(SharedString::from(format!(
                "chat-assistant-rewind-{}-{abs_idx}",
                pane.get()
            )))
            .debug_selector(|| "chat-rewind-item".into())
            .icon(IconName::Undo2)
            .tooltip(ctext::REWIND_TO_HERE_TIP.get())
            .accessibility_label(ctext::REWIND_TO_HERE.get())
            .ghost()
            .small()
            .disabled(fork_rewind_busy)
            .text_color(muted_fg)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.rewind_chat_to_turn(pane, abs_idx, cx);
            }))
        });
        let retry_key = key.clone();
        let retry_button = Button::new(SharedString::from(format!(
            "chat-retry-{}-{abs_idx}",
            pane.get()
        )))
        .debug_selector(|| "chat-retry-item".into())
        .icon(IconName::RotateCcw)
        .tooltip(ctext::RETRY_TURN.get())
        .accessibility_label(ctext::RETRY_TURN.get())
        .ghost()
        .small()
        .text_color(muted_fg)
        .on_click(cx.listener(move |this, _, window, cx| {
            this.retry_assistant_turn(&retry_key, abs_idx, window, cx);
        }));
        let meta_group = SharedString::from(format!("chat-assistant-row-{}-{abs_idx}", pane.get()));
        let turn_settled = !is_last_row || agent_state != krill_proto::control::AgentState::Working;
        let turn_diff_card = (turn_settled
            && !work_run::is_task_row(item)
            && krill_app_core::settings::native_chat_turn_diff_summary(cx))
        .then(|| self.render_turn_diff_card(pane, &key, abs_idx, palette, cx))
        .flatten();
        let has_pending_prompts = self
            .chat
            .pending_prompts
            .get(&key)
            .is_some_and(|pending| !pending.is_empty());
        let idle = matches!(
            agent_state,
            krill_proto::control::AgentState::Done | krill_proto::control::AgentState::Unknown
        );
        let empty_draft = self
            .chat
            .inputs
            .get(&key)
            .is_none_or(|(input, _)| input.read(cx).value().is_empty())
            && self
                .chat
                .draft_attachments
                .get(&key)
                .is_none_or(Vec::is_empty)
            && !self.chat.editing_queued.contains(&key)
            && !self.chat.side_chat_mode.contains_key(&key);
        let suggestion_chips = (latest_response
            && is_last_row
            && idle
            && empty_draft
            && turn_settled
            && !has_pending_prompts
            && self.chat_bot(&key).is_none()
            && krill_app_core::settings::native_chat_prompt_suggestions(cx))
        .then(|| self.render_suggestion_chips(pane, &key, abs_idx, palette, cx))
        .flatten();
        let pinned = self
            .chat
            .logs
            .get(&key)
            .is_some_and(|log| log.more_actions == Some(abs_idx));
        let extra = pinned
            || item.is_error
            || self
                .chat
                .logs
                .get(&key)
                .is_some_and(|log| log.detailed_view);
        let more_key = key.clone();
        let more = Button::new(SharedString::from(format!(
            "chat-more-{}-{abs_idx}",
            pane.get()
        )))
        .debug_selector(|| "chat-reply-actions".into())
        .icon(IconName::Ellipsis)
        .ghost()
        .small()
        .toggled(pinned)
        .text_color(muted_fg)
        .tooltip(ctext::REPLY_ACTIONS.get())
        .accessibility_label(ctext::REPLY_ACTIONS.get())
        .on_click(cx.listener(move |this, _, _, cx| {
            if let Some(log) = this.chat.logs.get_mut(&more_key)
                && log.epoch == epoch
            {
                log.more_actions = (!pinned).then_some(abs_idx);
                cx.notify();
            }
        }));
        let assistant_el = div()
            .id(SharedString::from(item_selector))
            .debug_selector(move || debug_selector.clone())
            .group(meta_group.clone())
            .w_full()
            .min_w_0()
            .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
            .pb_4()
            .flex()
            .flex_col()
            .children(task_card.map(|card| div().w_full().min_w_0().mb_2().child(card)))
            .when(item.is_error, |d| {
                d.child(
                    div()
                        .debug_selector(|| "chat-reply-failed".into())
                        .text_size(ui::TEXT_SM)
                        .text_color(palette.destructive)
                        .mb_1()
                        .child(ctext::REPLY_FAILED.get()),
                )
            })
            .map(|d| {
                if item.text.trim().is_empty() {
                    d.child(body)
                } else {
                    d.child(message_card(palette, tags, body))
                }
            })
            .children(artifact_cards)
            .children(turn_diff_card)
            .children(show_footer.then(|| {
                div()
                    .mt_1()
                    .flex()
                    .items_center()
                    .gap_1()
                    .flex_wrap()
                    .children(copy_button)
                    .children(reply_button)
                    .when(!extra || pinned, |d| d.child(more))
                    .children(open_file_button)
                    .children(time_badge)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .when(!extra, |d| {
                                d.invisible()
                                    .group_hover(meta_group.clone(), Styled::visible)
                            })
                            .children(quote_button)
                            .child(retry_button)
                            .children(fork_button)
                            .children(rewind_button)
                            .child(scroll_top_btn),
                    )
            }))
            .children(suggestion_chips);
        div()
            .w_full()
            .min_w_0()
            .flex()
            .justify_center()
            .child(assistant_el)
            .into_any_element()
    }

    #[inline(never)]
    fn render_other_chat_item(
        &mut self,
        pane: super::super::PaneId,
        session: SessionId,
        abs_idx: usize,
        item: &ChatItem,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = (self.layout.host(pane).clone(), session);
        let palette = ui::palette(cx);
        let border = palette.border;
        let fg = palette.foreground;
        let muted_fg = palette.muted_foreground;
        let epoch = self.chat.logs.get(&key).map_or(0, |log| log.epoch);
        let is_copied = self
            .chat
            .copied_item
            .as_ref()
            .is_some_and(|(copied_key, idx, at)| {
                *copied_key == key && *idx == abs_idx && at.elapsed() < Duration::from_secs(2)
            });

        // A user prompt's `file_path` lists its images; they draw as tiles, not a file link.
        let open_file_button = (!item.file_path.is_empty() && item.kind != ChatItemKind::User)
            .then(|| {
                let open_host = self.layout.host(pane).clone();
                let raw_path = std::path::PathBuf::from(&item.file_path);
                let path = if raw_path.is_relative() {
                    self.pane_cwd(pane, cx)
                        .map_or_else(|| raw_path.clone(), |cwd| cwd.join(&raw_path))
                } else {
                    raw_path
                };
                Button::new(SharedString::from(format!(
                    "chat-open-file-{}-{abs_idx}",
                    pane.get()
                )))
                .debug_selector(|| "chat-open-file".into())
                .label(
                    std::path::Path::new(&item.file_path)
                        .file_name()
                        .map_or_else(
                            || item.file_path.clone(),
                            |name| name.to_string_lossy().into_owned(),
                        ),
                )
                .max_w(gpui::rems(5.5))
                .overflow_hidden()
                .tooltip(item.file_path.clone())
                .accessibility_label(item.file_path.clone())
                .ghost()
                .xsmall()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open_file_on_at(open_host.clone(), path.clone(), 1, 1, cx);
                }))
            });

        let is_reasoning = matches!(item.kind, ChatItemKind::Reasoning);
        let message_row = matches!(item.kind, ChatItemKind::User | ChatItemKind::Assistant);
        let show_original_reasoning =
            is_reasoning && self.chat.is_showing_original_thinking_item(&key, abs_idx);
        let (reasoning_display_text, reasoning_showing_translation) = if is_reasoning {
            work_run::display_reasoning_text(
                &item.text,
                item.translated_text.as_deref(),
                show_original_reasoning,
            )
        } else {
            (item.text.as_str(), false)
        };
        let action_raw_text = if item.kind == ChatItemKind::User {
            user_action_raw_text(&item.text)
        } else if is_reasoning {
            reasoning_display_text
        } else {
            item.text.as_str()
        };
        let copy_button = (!action_raw_text.trim().is_empty()).then(|| {
            let copy_text = krill_term::select::clean_text(action_raw_text);
            let copy_key = key.clone();
            let debug_name: &'static str = if is_reasoning {
                "chat-reasoning-copy"
            } else {
                "chat-copy-item"
            };
            Button::new(SharedString::from(format!(
                "chat-copy-{}-{abs_idx}",
                pane.get()
            )))
            .debug_selector(move || debug_name.into())
            .icon(if is_copied {
                IconName::Check
            } else {
                IconName::Copy
            })
            .tooltip(if is_copied {
                ctext::COPIED.get()
            } else {
                ctext::COPY_MESSAGE.get()
            })
            .accessibility_label(if is_copied {
                ctext::COPIED.get()
            } else {
                ctext::COPY_MESSAGE.get()
            })
            .ghost()
            // Orca's message rows: a 24px icon button; a thought keeps its labelled one.
            .map(|b| {
                if message_row {
                    b.small()
                        .text_color(if is_copied { palette.success } else { muted_fg })
                } else {
                    b.label(if is_copied {
                        ctext::COPIED.get()
                    } else {
                        ctext::COPY.get()
                    })
                    .xsmall()
                }
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy_text.clone()));
                this.mark_chat_item_copied(copy_key.clone(), abs_idx, cx);
                cx.notify();
            }))
        });

        let reply_button = (self.chat_bot(&key).is_some()
            && !action_raw_text.trim().is_empty()
            && matches!(item.kind, ChatItemKind::User | ChatItemKind::Assistant))
        .then(|| {
            let reply_text = krill_term::select::clean_text(action_raw_text);
            let reply_key = key.clone();
            let label = krill_bots_ui::bots::i18n::CHAT_REPLY_ACTION.get();
            Button::new(SharedString::from(format!(
                "chat-reply-{}-{abs_idx}",
                pane.get()
            )))
            .debug_selector(|| "chat-reply-item".into())
            .icon(IconName::Reply)
            .tooltip(label)
            .accessibility_label(label)
            .ghost()
            .small()
            .text_color(muted_fg)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.set_chat_reply_target(&reply_key, &reply_text, None, window, cx);
            }))
        });

        let quote_button = (!action_raw_text.trim().is_empty()
            && matches!(item.kind, ChatItemKind::User | ChatItemKind::Assistant))
        .then(|| {
            let quote_text = krill_term::select::clean_text(action_raw_text);
            let quote_key = key.clone();
            Button::new(SharedString::from(format!(
                "chat-quote-{}-{abs_idx}",
                pane.get()
            )))
            .debug_selector(|| "chat-quote-item".into())
            .icon(IconName::Quote)
            .tooltip(ctext::QUOTE_MESSAGE.get())
            .accessibility_label(ctext::QUOTE_MESSAGE.get())
            .ghost()
            .small()
            .text_color(muted_fg)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.quote_text_into_chat_composer(&quote_key, &quote_text, window, cx);
            }))
        });

        let item_selector = format!("chat-item-{}-{abs_idx}", pane.get());
        let debug_selector = item_selector.clone();

        match item.kind {
            ChatItemKind::User => {
                // Automation result / wait inline rows and bot-created receipts.
                if let Some(inline) = super::bot_rows::parse_automation_inline_row(&item.text) {
                    return Self::render_automation_inline_row(
                        pane, abs_idx, &inline, &item.at, cx,
                    );
                }
                if let Some((bot_name, bot_id)) = super::bot_rows::parse_bot_created_row(&item.text)
                {
                    return Self::render_bot_created_row(pane, abs_idx, &bot_name, bot_id, cx);
                }
                if let Some(orch) = super::bot_rows::parse_orchestration_mail_row(&item.text) {
                    return self.render_orchestration_mail_row(
                        pane, session, abs_idx, &orch, &item.at, cx,
                    );
                }
                // A turn one of the bot's schedules started reads as Orca's automation run row.
                if let Some(name) = self.chat_bot(&key).and_then(|bot| {
                    super::bot_rows::scheduled_run(&item.text, &bot.schedules).map(str::to_owned)
                }) {
                    return self.render_scheduled_run(pane, session, abs_idx, &name, item, cx);
                }
                let (sender_tag, item_text) = super::bot_rows::parse_prompt_sender_tag(&item.text);
                let (reply, item_text) =
                    match super::selection_quote::ActiveReplyTarget::split(item_text) {
                        Some((reply, words)) => (Some(reply), words),
                        None => (None, item_text),
                    };
                let image_paths = super::images::item_image_paths(item);
                let image_numbers = super::images::image_numbers(&item.text, image_paths.len());
                let host = self.layout.host(pane).clone();
                let is_remote = host.is_remote();
                let resolved_paths: Vec<Option<std::path::PathBuf>> = image_paths
                    .into_iter()
                    .map(|path| {
                        if is_remote {
                            self.resolve_or_fetch_remote_chat_image(&host, &path, cx)
                        } else {
                            Some(path)
                        }
                    })
                    .collect();
                let images = self
                    .chat_message_images_for_item(
                        &format!("chat-item-{}-{abs_idx}", pane.get()),
                        Some((&key, abs_idx)),
                        &resolved_paths,
                        &image_numbers,
                        cx,
                    )
                    .map(gpui::Styled::mb_0p5);
                let sender_tag_el =
                    sender_tag.map(|tag| Self::render_prompt_sender_tag(&tag, palette));
                let has_text = !item_text.trim().is_empty();
                let foldable = is_user_prompt_foldable(item_text);
                let prompt_expanded = self
                    .chat
                    .logs
                    .get(&key)
                    .is_some_and(|log| log.is_user_message_expanded(abs_idx));
                let body = self.append_chat_segments(
                    div()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .id(SharedString::from(format!(
                            "chat-body-{}-{abs_idx}",
                            pane.get()
                        )))
                        .debug_selector(|| "chat-message-body".into()),
                    item_text,
                    &SegmentStyle {
                        pane,
                        session,
                        key: &key,
                        abs_idx,
                        markdown: false,
                        stream_fade: false,
                        full_width: false,
                        text_size: ui::TEXT_MD,
                        text_color: fg,
                        epoch,
                        palette,
                    },
                    cx,
                );
                let bubble = div()
                    .id(SharedString::from(item_selector))
                    .debug_selector(move || debug_selector.clone())
                    .min_w_0()
                    .max_w(gpui::relative(USER_BUBBLE_MAX_WIDTH))
                    .overflow_hidden()
                    .rounded(ui::RADIUS_XL)
                    .border_1()
                    .border_color(border)
                    .bg(palette.muted)
                    .px_3p5()
                    .py_2p5()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .children(
                        reply.map(|r| super::selection_quote::render_reply_quote(&r, palette)),
                    )
                    .children(images)
                    .when(has_text, |d| {
                        d.child(
                            div()
                                .min_w_0()
                                .when(foldable && !prompt_expanded, |d| {
                                    d.max_h(USER_BUBBLE_FOLDED_HEIGHT).overflow_hidden()
                                })
                                .child(body),
                        )
                    })
                    .children(foldable.then(|| {
                        div().flex().justify_start().child(
                            Button::new(SharedString::from(format!(
                                "chat-user-fold-{}-{abs_idx}",
                                pane.get()
                            )))
                            .debug_selector(|| "chat-user-fold".into())
                            .label(if prompt_expanded {
                                ctext::SHOW_LESS.get()
                            } else {
                                ctext::SHOW_FULL_MESSAGE.get()
                            })
                            .ghost()
                            .xsmall()
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if let Some(log) = this
                                        .chat
                                        .logs
                                        .get_mut(&(this.layout.host(pane).clone(), session))
                                    {
                                        log.toggle_user_message(abs_idx);
                                    }
                                    cx.notify();
                                },
                            )),
                        )
                    }));

                let time_badge = Self::chat_message_time(pane, abs_idx, &item.at, muted_fg);
                let reuse_button = (!action_raw_text.trim().is_empty()).then(|| {
                    let reuse_text = krill_term::select::clean_text(action_raw_text);
                    let reuse_key = key.clone();
                    Button::new(SharedString::from(format!(
                        "chat-reuse-{}-{abs_idx}",
                        pane.get()
                    )))
                    .debug_selector(|| "chat-reuse-item".into())
                    .icon(IconName::Pencil)
                    .tooltip(ctext::REUSE_PROMPT.get())
                    .accessibility_label(ctext::REUSE_PROMPT.get())
                    .ghost()
                    .small()
                    .text_color(muted_fg)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.reuse_chat_prompt(&reuse_key, &reuse_text, window, cx);
                    }))
                });
                let fork_rewind_busy = self.chat.fork_rewind_tasks.contains_key(&key);
                let supports_rewind =
                    krill_proto::agent::canonical_id(&self.chat_agent_id(&key, cx)) == "claude";
                let rewind_button = (supports_rewind
                    && self.layout.session(pane).is_some()
                    && self.layout.file(pane).is_none()
                    && self
                        .chat
                        .logs
                        .get(&key)
                        .is_some_and(|log| log.turn_index_for_abs_idx(abs_idx).is_some()))
                .then(|| {
                    Button::new(SharedString::from(format!(
                        "chat-user-rewind-{}-{abs_idx}",
                        pane.get()
                    )))
                    .debug_selector(|| "chat-rewind-item".into())
                    .icon(IconName::Undo2)
                    .tooltip(ctext::REWIND_TO_HERE_TIP.get())
                    .accessibility_label(ctext::REWIND_TO_HERE.get())
                    .ghost()
                    .small()
                    .disabled(fork_rewind_busy)
                    .text_color(muted_fg)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.rewind_chat_to_turn(pane, abs_idx, cx);
                    }))
                });
                let has_meta = time_badge.is_some()
                    || open_file_button.is_some()
                    || copy_button.is_some()
                    || quote_button.is_some()
                    || reuse_button.is_some()
                    || rewind_button.is_some();
                let meta_group =
                    SharedString::from(format!("chat-user-row-{}-{abs_idx}", pane.get()));
                let task_card = self.render_task_card(pane, &key, abs_idx, item, cx);
                // Orca's `UserMessageMeta`: Copy, the time, then its own action, shown on hover.
                let user_col = div()
                    .group(meta_group.clone())
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap_0p5()
                    .children(sender_tag_el)
                    .child(bubble)
                    .children(has_meta.then(|| {
                        div()
                            .id(SharedString::from(format!(
                                "chat-user-meta-{}-{abs_idx}",
                                pane.get()
                            )))
                            .debug_selector(|| "chat-user-meta".into())
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_1()
                            .opacity(0.)
                            .group_hover(meta_group.clone(), |s| s.opacity(1.))
                            .children(copy_button)
                            .children(reply_button)
                            .children(quote_button)
                            .children(time_badge)
                            .children(open_file_button)
                            .children(reuse_button)
                            .children(rewind_button)
                    }))
                    .children(task_card);

                return div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                            .pb_4()
                            .flex()
                            .justify_end()
                            .child(user_col),
                    )
                    .into_any_element();
            }
            ChatItemKind::Assistant => return div().into_any_element(),
            ChatItemKind::Reasoning => {
                let expanded = self
                    .chat
                    .logs
                    .get(&key)
                    .is_some_and(|log| log.is_step_expanded(abs_idx));
                let has_translation =
                    work_run::has_reasoning_translation(item.translated_text.as_deref());
                let summary = reasoning_display_text
                    .lines()
                    .find(|line| !line.trim().is_empty())
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .map_or_else(|| ctext::REASONING.get().to_owned(), str::to_owned);

                let toggle = div()
                    .id(SharedString::from(format!(
                        "chat-disclosure-{}-{abs_idx}",
                        pane.get()
                    )))
                    .debug_selector(|| "chat-disclosure".into())
                    .role(gpui::Role::Button)
                    .aria_label(if expanded {
                        ctext::HIDE_DETAILS.get()
                    } else {
                        ctext::SHOW_DETAILS.get()
                    })
                    .aria_expanded(expanded)
                    .tab_index(0)
                    .cursor_pointer()
                    .rounded(ui::RADIUS_XS)
                    .hover(|s| s.bg(palette.muted.opacity(0.6)))
                    .focus_visible(|s| s.bg(palette.muted.opacity(0.6)))
                    .flex_1()
                    .min_w_0()
                    .px_1()
                    .py_1()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(log) = this
                            .chat
                            .logs
                            .get_mut(&(this.layout.host(pane).clone(), session))
                        {
                            log.toggle_step(abs_idx);
                        }
                        cx.notify();
                    }))
                    .child(
                        div().flex_none().flex().items_center().child(
                            gpui_component::Icon::new(IconName::Brain)
                                .with_size(ui::ICON_SM)
                                .text_color(muted_fg),
                        ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(ui::TEXT_XS)
                            .text_color(muted_fg)
                            .child(summary),
                    )
                    .children(reasoning_showing_translation.then(|| {
                        div()
                            .flex_none()
                            .debug_selector(|| "chat-reasoning-translated-badge".into())
                            .child(ui::badge(
                                palette,
                                ui::BadgeTone::Muted,
                                ctext::THINKING_TRANSLATED_BADGE.get(),
                            ))
                    }))
                    .child(
                        div().flex_none().flex().items_center().child(
                            gpui_component::Icon::new(if expanded {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .with_size(ui::ICON_XS)
                            .text_color(muted_fg),
                        ),
                    );

                let orig_toggle_btn = has_translation.then(|| {
                    let toggle_label = if show_original_reasoning {
                        ctext::SHOW_TRANSLATED_THINKING.get()
                    } else {
                        ctext::SHOW_ORIGINAL_THINKING.get()
                    };
                    let toggle_key = key.clone();
                    div().flex_none().child(
                        Button::new(SharedString::from(format!(
                            "chat-reasoning-toggle-orig-{}-{abs_idx}",
                            pane.get()
                        )))
                        .debug_selector(|| "chat-reasoning-toggle-orig".into())
                        .label(toggle_label)
                        .accessibility_label(toggle_label)
                        .ghost()
                        .xsmall()
                        .text_color(muted_fg)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.chat
                                .toggle_original_thinking_item(&toggle_key, abs_idx);
                            cx.notify();
                        })),
                    )
                });

                let header_row = div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(toggle)
                    .children(orig_toggle_btn);

                let mut reasoning_el = div()
                    .id(SharedString::from(item_selector))
                    .debug_selector(move || debug_selector.clone())
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(header_row);

                if expanded {
                    let body = self.append_chat_segments(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .id(SharedString::from(format!(
                                "chat-body-{}-{abs_idx}",
                                pane.get()
                            )))
                            .debug_selector(|| "chat-message-body".into()),
                        reasoning_display_text,
                        &SegmentStyle {
                            pane,
                            session,
                            key: &key,
                            abs_idx,
                            markdown: false,
                            stream_fade: false,
                            full_width: true,
                            text_size: ui::TEXT_SM,
                            text_color: muted_fg,
                            epoch,
                            palette,
                        },
                        cx,
                    );
                    reasoning_el = reasoning_el
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "chat-reasoning-scroll-{}-{abs_idx}",
                                    pane.get()
                                )))
                                .w_full()
                                .min_w_0()
                                .pl(gpui::px(22.))
                                .max_h(gpui::px(320.))
                                .overflow_y_scroll()
                                .child(body),
                        )
                        .children(copy_button.map(|btn| {
                            div()
                                .pl(gpui::px(22.))
                                .pt_1()
                                .flex()
                                .items_center()
                                .child(btn)
                        }));
                }

                return div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                            .pb_3()
                            .flex()
                            .child(reasoning_el),
                    )
                    .into_any_element();
            }
            _ => {}
        }

        let is_request = matches!(item.kind, ChatItemKind::Question | ChatItemKind::Permission);
        let is_question = item.kind == ChatItemKind::Question;
        let role_label = match item.kind {
            ChatItemKind::Question => ctext::QUESTION.get(),
            ChatItemKind::Permission => ctext::PERMISSION.get(),
            ChatItemKind::ToolCall => ctext::TOOL_CALL.get(),
            ChatItemKind::ToolResult => ctext::TOOL_RESULT.get(),
            _ => ctext::ASSISTANT.get(),
        };
        let request = self.chat_request_identity(pane, session, abs_idx, item);
        let answer_key = request.key.clone();
        let submission = self
            .chat
            .logs
            .get(&key)
            .and_then(|log| log.submissions.get(&answer_key))
            .cloned();
        let current = self.chat_request_is_current(&request, cx);
        let disabled = !current
            || submission.as_ref().is_some_and(Submission::blocks_input)
            || self.chat.prompt_tasks.contains_key(&key);
        // Orca `#47564`: a pending question reads as waiting (orange `agent_question`), never red blocked.
        let card_border = if is_question && current {
            palette.agent_question.opacity(0.65)
        } else if is_request && current {
            palette.primary.opacity(0.32)
        } else {
            border
        };

        let is_plan_approval = item.kind == ChatItemKind::Permission
            && item.tool_name.eq_ignore_ascii_case("ExitPlanMode");
        // Orca `#47117`: Bash/shell approval renders the command cleanly without duplicating description.
        let shell_approval = (item.kind == ChatItemKind::Permission)
            .then(|| {
                work_run::parse_shell_approval_detail(&item.text, &item.tool_name, &item.title)
            })
            .flatten();
        // Orca `#47164` & `#47222`: active permission card gets a focus handle so Enter approves the
        // default answer while ignoring held-key auto-repeat (`e.is_held`).
        let approval_focus =
            (item.kind == ChatItemKind::Permission && current && !disabled).then(|| {
                self.chat
                    .approval_focus
                    .entry((key.clone(), answer_key.clone()))
                    .or_insert_with(|| cx.focus_handle())
                    .clone()
            });
        let header_icon = if is_question {
            IconName::MessageCircleQuestionMark
        } else if item.kind == ChatItemKind::Permission {
            IconName::ShieldQuestionMark
        } else {
            IconName::Terminal
        };
        let header_icon_color = if is_question {
            palette.agent_question
        } else if item.kind == ChatItemKind::Permission && current {
            palette.warning
        } else {
            muted_fg
        };

        let mut card = div()
            .id(SharedString::from(item_selector))
            .debug_selector(move || debug_selector.clone())
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .rounded(ui::RADIUS_XL)
            .border_1()
            .border_color(card_border)
            .bg(if is_request {
                palette.chat_composer_surface()
            } else {
                palette.card
            })
            .flex()
            .flex_col()
            .when_some(approval_focus.clone(), |d, handle| {
                let enter_req = request.clone();
                let esc_req = request.clone();
                let focus_handle = handle.clone();
                let click_focus = handle.clone();
                d.track_focus(&handle)
                    .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                        window.focus(&click_focus, cx);
                        cx.stop_propagation();
                    })
                    .on_key_down(
                        cx.listener(move |this, e: &gpui::KeyDownEvent, window, cx| {
                            // `#47222`: ignore held Enter or Space auto-repeat on prompt card buttons.
                            if e.is_held && matches!(e.keystroke.key.as_str(), "enter" | "space") {
                                cx.stop_propagation();
                                return;
                            }
                            if e.keystroke.modifiers.modified() {
                                return;
                            }
                            match e.keystroke.key.as_str() {
                                "enter" if focus_handle.is_focused(window) => {
                                    this.approve_chat_permission(enter_req.clone(), true, cx);
                                    cx.stop_propagation();
                                }
                                "escape" => {
                                    this.approve_chat_permission(esc_req.clone(), false, cx);
                                    cx.stop_propagation();
                                }
                                _ => {}
                            }
                        }),
                    )
            })
            .child(
                // Orca `NativeChatQuestionCardHeader` / approval header band (no top step bar `#47959`).
                div()
                    .debug_selector(|| "chat-prompt-card-header".into())
                    .min_h(gpui::px(36.))
                    .px_3p5()
                    .py_1()
                    .bg(if is_question {
                        palette.agent_question.opacity(0.09)
                    } else if is_request {
                        palette.primary.opacity(0.07)
                    } else {
                        ui::transparent()
                    })
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .min_w_0()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                gpui_component::Icon::new(header_icon)
                                    .with_size(ui::ICON_MD)
                                    .text_color(header_icon_color),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(ui::TEXT_SM)
                                    .text_color(fg)
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(if item.title.is_empty() {
                                        SharedString::from(role_label)
                                    } else {
                                        SharedString::from(format!("{role_label} · {}", item.title))
                                    }),
                            ),
                    )
                    .children(is_plan_approval.then(|| {
                        div()
                            .id(SharedString::from(format!(
                                "chat-plan-badge-{}-{abs_idx}",
                                pane.get()
                            )))
                            .debug_selector(|| "chat-plan-approval-badge".into())
                            .flex_none()
                            .px_1p5()
                            .py_0p5()
                            .rounded(ui::RADIUS_SM)
                            .bg(palette.primary.opacity(0.14))
                            .text_size(ui::TEXT_2XS)
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(palette.primary)
                            .child(ctext::PLAN_APPROVAL_BADGE.get())
                    }))
                    .children(open_file_button)
                    .children(copy_button),
            );

        let mut scroll_body = div()
            .id(SharedString::from(format!(
                "chat-request-scroll-{}-{abs_idx}",
                pane.get()
            )))
            .w_full()
            .min_w_0()
            .max_h(gpui::px(300.))
            .overflow_y_scroll()
            .px_3p5()
            .pt_3()
            .pb_3()
            .flex()
            .flex_col()
            .gap_2p5();

        if let Some(shell_detail) = shell_approval {
            scroll_body = scroll_body
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "chat-shell-approval-cmd-{}-{abs_idx}",
                            pane.get()
                        )))
                        .debug_selector(|| "chat-shell-approval-cmd".into())
                        .w_full()
                        .min_w_0()
                        .rounded(ui::RADIUS_SM)
                        .border_1()
                        .border_color(border)
                        .bg(palette.muted.opacity(0.5))
                        .px_2p5()
                        .py_2()
                        .font_family(ui::FONT_MONO)
                        .text_size(ui::TEXT_SM)
                        .text_color(fg)
                        .whitespace_normal()
                        .child(shell_detail.command),
                )
                .children(shell_detail.other_arguments.map(|other| {
                    div()
                        .debug_selector(|| "chat-shell-approval-args".into())
                        .w_full()
                        .min_w_0()
                        .font_family(ui::FONT_MONO)
                        .text_size(ui::TEXT_XS)
                        .text_color(muted_fg)
                        .whitespace_normal()
                        .child(other)
                }));
        } else if !item.text.trim().is_empty() {
            let body = self.append_chat_segments(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .id(SharedString::from(format!(
                        "chat-body-{}-{abs_idx}",
                        pane.get()
                    )))
                    .debug_selector(|| "chat-message-body".into()),
                &item.text,
                &SegmentStyle {
                    pane,
                    session,
                    key: &key,
                    abs_idx,
                    markdown: false,
                    stream_fade: false,
                    full_width: true,
                    text_size: if is_question {
                        ui::TEXT_HEADING
                    } else {
                        ui::TEXT_MD
                    },
                    text_color: fg,
                    epoch,
                    palette,
                },
                cx,
            );
            scroll_body = scroll_body
                .child(body.when(is_question, |d| d.font_weight(gpui::FontWeight::SEMIBOLD)));
        }

        if is_request {
            let status = if !current
                && !matches!(
                    submission,
                    Some(Submission::Confirmed | Submission::ReviewRequired)
                ) {
                ctext::REQUEST_UNVERIFIED.get()
            } else {
                submission
                    .as_ref()
                    .map_or(ctext::REQUEST_READY.get(), Submission::label)
            };
            scroll_body = scroll_body.child(
                div()
                    .id(SharedString::from(format!(
                        "chat-request-status-{}-{abs_idx}",
                        pane.get()
                    )))
                    .debug_selector(|| "chat-request-status".into())
                    .text_size(ui::TEXT_XS)
                    .text_color(muted_fg)
                    .child(status),
            );
        }

        if item.kind == ChatItemKind::Question && !item.options.is_empty() {
            let multi_select = item.multi_select;
            let selected_set = self
                .chat
                .logs
                .get(&key)
                .and_then(|l| l.multi_selected.get(&answer_key))
                .cloned()
                .unwrap_or_default();
            let mut opts_row = div().w_full().min_w_0().flex().flex_col().gap_1p5();
            for (opt_idx, opt) in item.options.iter().enumerate() {
                let request_clone = request.clone();
                let is_checked = selected_set.contains(&opt_idx);
                let prefix = if multi_select {
                    if is_checked { "[✓] " } else { "[ ] " }
                } else if is_checked {
                    "✓ "
                } else {
                    ""
                };
                let label = if opt.description.is_empty() {
                    format!("{prefix}{}", opt.label)
                } else {
                    format!("{prefix}{} — {}", opt.label, opt.description)
                };
                opts_row = opts_row.child(
                    Button::new(SharedString::from(format!(
                        "chat-q-{}-{abs_idx}-{opt_idx}",
                        pane.get()
                    )))
                    .debug_selector(|| "chat-question-option".into())
                    .w_full()
                    .max_w_full()
                    .overflow_hidden()
                    .tooltip(label.clone())
                    .accessibility_label(label)
                    .small()
                    .ghost()
                    .h_auto()
                    .py_2()
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .items_start()
                            .gap_2()
                            .whitespace_normal()
                            .text_align(gpui::TextAlign::Left)
                            .child(
                                div()
                                    .w(ui::SPACE_4)
                                    .flex_none()
                                    .text_size(ui::TEXT_SM)
                                    .child(if multi_select {
                                        if is_checked {
                                            "✓".to_owned()
                                        } else {
                                            "□".to_owned()
                                        }
                                    } else {
                                        (opt_idx + 1).to_string()
                                    }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .items_start()
                                    .gap_1()
                                    .child(
                                        div()
                                            .w_full()
                                            .text_size(ui::TEXT_SM)
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .child(opt.label.clone()),
                                    )
                                    .children((!opt.description.is_empty()).then(|| {
                                        div()
                                            .w_full()
                                            .id(SharedString::from(format!(
                                                "chat-option-description-{}-{abs_idx}-{opt_idx}",
                                                pane.get()
                                            )))
                                            .debug_selector(|| "chat-option-description".into())
                                            .text_size(ui::TEXT_XS)
                                            .text_color(muted_fg)
                                            .child(opt.description.clone())
                                    })),
                            ),
                    )
                    .disabled(disabled)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if multi_select {
                            this.toggle_chat_multi_option(&request_clone, opt_idx, cx);
                        } else {
                            this.answer_chat_question(
                                request_clone.clone(),
                                vec![opt_idx],
                                false,
                                cx,
                            );
                        }
                    })),
                );
            }
            if multi_select {
                let request_submit = request.clone();
                let picks: Vec<usize> = selected_set.into_iter().collect();
                opts_row = opts_row.child(
                    Button::new(SharedString::from(format!(
                        "chat-q-submit-{}-{abs_idx}",
                        pane.get()
                    )))
                    .debug_selector(|| "chat-question-submit".into())
                    .label(ctext::SUBMIT.format(&[("n", &picks.len().to_string())]))
                    .small()
                    .primary()
                    .disabled(disabled || picks.is_empty())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.answer_chat_question(request_submit.clone(), picks.clone(), true, cx);
                    })),
                );
            }
            scroll_body = scroll_body.child(opts_row);
            if let Some(other_idx) = item
                .options
                .iter()
                .position(|opt| is_other_option_label(&opt.label))
                && let Some(other_input) = self
                    .chat
                    .question_other_inputs
                    .get(&(key.clone(), answer_key.clone()))
                    .cloned()
            {
                let req_other = request.clone();
                let req_other_enter = request.clone();
                let send_input = other_input.clone();
                let enter_input = other_input.clone();
                let click_input = other_input.clone();
                let esc_input = other_input.clone();
                let other_empty = other_input.read(cx).value().trim().is_empty();
                scroll_body = scroll_body.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "chat-q-other-input-{}-{abs_idx}",
                                    pane.get()
                                )))
                                .debug_selector(|| "chat-question-other-input".into())
                                .flex_1()
                                .min_w_0()
                                .on_mouse_down(
                                    gpui::MouseButton::Left,
                                    cx.listener(move |this, _, window, cx| {
                                        if this.layout.focused() != Some(pane) {
                                            this.change(false, cx, |l| l.focus(pane));
                                            this.files.refocus = false;
                                        }
                                        if !gpui::Focusable::focus_handle(click_input.read(cx), cx)
                                            .is_focused(window)
                                        {
                                            click_input
                                                .update(cx, |state, cx| state.focus(window, cx));
                                        }
                                        cx.stop_propagation();
                                    }),
                                )
                                .on_key_down(cx.listener(
                                    move |_, e: &gpui::KeyDownEvent, window, cx| {
                                        if e.keystroke.key == "escape"
                                            && !e.keystroke.modifiers.modified()
                                            && krill_app_core::jump::entity_input_is_composing(
                                                &esc_input, window, cx,
                                            )
                                        {
                                            cx.stop_propagation();
                                        }
                                    },
                                ))
                                .on_action(cx.listener(
                                    move |this,
                                          action: &gpui_component::input::Enter,
                                          window,
                                          cx| {
                                        if disabled
                                            || action.secondary
                                            || action.shift
                                            || krill_app_core::jump::entity_input_is_composing(
                                                &enter_input,
                                                window,
                                                cx,
                                            )
                                        {
                                            return;
                                        }
                                        let text = enter_input.read(cx).value().to_string();
                                        if text.trim().is_empty() {
                                            return;
                                        }
                                        cx.stop_propagation();
                                        this.answer_chat_question_other(
                                            req_other_enter.clone(),
                                            other_idx,
                                            &text,
                                            cx,
                                        );
                                    },
                                ))
                                .child({
                                    let is_primary_pane =
                                        self.is_primary_chat_pane_for_key(pane, &key, cx);
                                    if is_primary_pane {
                                        gpui_component::input::Input::new(&other_input)
                                            .into_any_element()
                                    } else {
                                        let (other_val, other_placeholder) = {
                                            let state = other_input.read(cx);
                                            (
                                                state.value().to_string(),
                                                state.presentation().placeholder().clone(),
                                            )
                                        };
                                        let val_empty = other_val.is_empty();
                                        let slot_down = other_input.clone();
                                        let slot_click = other_input.clone();
                                        div()
                                            .id(SharedString::from(format!(
                                                "chat-q-other-slot-{}-{abs_idx}",
                                                pane.get()
                                            )))
                                            .debug_selector(|| "chat-question-other-slot".into())
                                            .role(gpui::Role::Button)
                                            .w_full()
                                            .min_w_0()
                                            .h_8()
                                            .px_2p5()
                                            .rounded(ui::RADIUS_MD)
                                            .border_1()
                                            .border_color(palette.border)
                                            .bg(palette.background)
                                            .flex()
                                            .items_center()
                                            .cursor_text()
                                            .text_size(ui::TEXT_SM)
                                            .text_color(if val_empty { muted_fg } else { fg })
                                            .on_mouse_down(
                                                gpui::MouseButton::Left,
                                                cx.listener(move |this, _, window, cx| {
                                                    this.focus_chat_pane_for_input(pane, cx);
                                                    slot_down.update(cx, |state, cx| {
                                                        state.focus(window, cx);
                                                    });
                                                    cx.notify();
                                                    cx.stop_propagation();
                                                }),
                                            )
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.focus_chat_pane_for_input(pane, cx);
                                                slot_click.update(cx, |state, cx| {
                                                    state.focus(window, cx);
                                                });
                                                cx.notify();
                                                cx.stop_propagation();
                                            }))
                                            .child(div().min_w_0().truncate().child(if val_empty {
                                                other_placeholder
                                            } else {
                                                SharedString::from(other_val)
                                            }))
                                            .into_any_element()
                                    }
                                }),
                        )
                        .child(
                            Button::new(SharedString::from(format!(
                                "chat-q-other-submit-{}-{abs_idx}",
                                pane.get()
                            )))
                            .debug_selector(|| "chat-question-other-submit".into())
                            .label(ctext::OTHER_SUBMIT.get())
                            .small()
                            .primary()
                            .disabled(disabled || other_empty)
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    let text = send_input.read(cx).value().to_string();
                                    this.answer_chat_question_other(
                                        req_other.clone(),
                                        other_idx,
                                        &text,
                                        cx,
                                    );
                                },
                            )),
                        ),
                );
            }
        } else if item.kind == ChatItemKind::Permission {
            let live_menu = current
                .then(|| {
                    self.live
                        .get(&pane)
                        .and_then(|live| {
                            krill_proto::screen::prompt::detect(&live.pane.screen().rows)
                        })
                        .or_else(|| {
                            self.chat
                                .logs
                                .get(&key)
                                .and_then(|log| log.meta.live_prompt.clone())
                        })
                })
                .flatten();
            if let Some(krill_proto::screen::prompt::PromptKind::NumberedMenu { options, .. }) =
                live_menu
                && !options.is_empty()
                && options.len() <= 6
            {
                let mut btns = div().w_full().min_w_0().flex().flex_wrap().gap_1p5();
                for (opt_idx, opt) in options.into_iter().enumerate() {
                    let choice_req = request.clone();
                    let label = format!("{}. {}", opt.number.unwrap_or(opt_idx + 1), opt.label);
                    let mut btn = Button::new(SharedString::from(format!(
                        "chat-perm-choice-{}-{abs_idx}-{opt_idx}",
                        pane.get()
                    )))
                    .debug_selector(move || format!("chat-permission-choice-{opt_idx}"))
                    .disabled(disabled)
                    .label(label)
                    .small();
                    btn = if opt_idx == 0 {
                        btn.primary()
                    } else {
                        btn.ghost()
                    };
                    btns = btns.child(btn.on_click(cx.listener(move |this, _, _, cx| {
                        this.approve_chat_permission_choice(choice_req.clone(), opt_idx, cx);
                    })));
                }
                scroll_body = scroll_body.child(btns);
            } else {
                let yes_request = request.clone();
                scroll_body = scroll_body.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Button::new(SharedString::from(format!(
                                "chat-perm-yes-{}-{abs_idx}",
                                pane.get()
                            )))
                            .debug_selector(|| "chat-permission-approve".into())
                            .disabled(disabled)
                            .label(ctext::APPROVE.get())
                            .small()
                            .primary()
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.approve_chat_permission(yes_request.clone(), true, cx);
                                },
                            )),
                        )
                        .child(
                            Button::new(SharedString::from(format!(
                                "chat-perm-no-{}-{abs_idx}",
                                pane.get()
                            )))
                            .debug_selector(|| "chat-permission-deny".into())
                            .disabled(disabled)
                            .label(ctext::DENY.get())
                            .small()
                            .ghost()
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.approve_chat_permission(request.clone(), false, cx);
                                },
                            )),
                        ),
                );
            }
        }

        card = card.child(scroll_body);

        div()
            .w_full()
            .min_w_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                    .pb_4()
                    .flex()
                    .child(card),
            )
            .into_any_element()
    }

    /// Orca's `NativeChatAgentMessageRow` (`dcde358a` / `#46739`, `028100ad` / `#47084`,
    /// `6edf9f05` / `#46659`): plain medium sender name (`+N` if multiple), first-line plain
    /// preview, always-visible chevron when expandable, and a quiet details box on click.
    #[inline(never)]
    #[expect(
        clippy::too_many_arguments,
        reason = "notice rendering needs pane/session/row coordinates and adjacency spacing"
    )]
    fn render_inbound_notice(
        &mut self,
        pane: super::super::PaneId,
        session: SessionId,
        abs_idx: usize,
        row_ix: usize,
        notice: &work_run::InboundNotice,
        joins_activity_below: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = ui::palette(cx);
        let muted = palette.muted_foreground;
        let key = (self.layout.host(pane).clone(), session);
        let icon = match notice.kind {
            work_run::NoticeKind::Update => ui::icons::ACTIVITY_SVG,
            work_run::NoticeKind::Message => ui::icons::MESSAGE_SQUARE_SVG,
        };
        let preview = work_run::agent_message_preview_line(&notice.detail);
        let has_body = !notice.detail.trim().is_empty();
        let expandable = has_body || notice.from.len() > 1;
        let open = expandable
            && self
                .chat
                .logs
                .get(&key)
                .is_some_and(|log| log.is_notice_expanded(abs_idx));
        let toggles = expandable
            && (preview.more
                || preview.line.is_empty()
                || preview.line.chars().count() > 48
                || notice.from.len() > 1
                || open);

        let first_sender = notice
            .from
            .first()
            .map_or_else(|| ctext::ASSISTANT.get().to_owned(), Clone::clone);
        let extra_senders = notice.from.len().saturating_sub(1);
        let sender_summary = if extra_senders > 0 {
            format!("{first_sender} +{extra_senders}")
        } else {
            first_sender.clone()
        };
        let aria_line = match notice.kind {
            work_run::NoticeKind::Update => ctext::NOTICE_UPDATE
                .get()
                .replace("{name}", &sender_summary),
            work_run::NoticeKind::Message => ctext::NOTICE_MESSAGE
                .get()
                .replace("{name}", &sender_summary),
        };

        let sender_el = div()
            .debug_selector(|| "chat-notice-sender".into())
            .when(first_sender.chars().count() <= 10, gpui::Styled::flex_none)
            .when(first_sender.chars().count() > 10, |d| {
                d.flex_shrink(1.).min_w(gpui::px(96.))
            })
            .flex()
            .items_center()
            .gap_1()
            .overflow_hidden()
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(palette.foreground)
                    .child(first_sender),
            )
            .when(extra_senders > 0, |d| {
                d.child(
                    div()
                        .flex_none()
                        .font_weight(gpui::FontWeight::NORMAL)
                        .text_color(muted)
                        .child(format!("+{extra_senders}")),
                )
            });

        let chevron: AnyElement = if toggles {
            div()
                .debug_selector(|| "chat-notice-chevron".into())
                .flex_none()
                .flex()
                .items_center()
                .child(
                    gpui_component::Icon::new(if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .with_size(ui::ICON_SM)
                    .text_color(muted),
                )
                .into_any_element()
        } else {
            div()
                .flex_none()
                .size(gpui::px(ui::ICON_SM))
                .into_any_element()
        };

        let has_preview = !open && !preview.line.is_empty();
        let preview_line = preview.line;

        let header = div()
            .id(SharedString::from(format!(
                "chat-notice-toggle-{}-{abs_idx}",
                pane.get()
            )))
            .debug_selector(|| "chat-notice-toggle".into())
            .w_full()
            .min_w_0()
            .min_h(gpui::px(24.))
            .overflow_hidden()
            .flex()
            .items_center()
            .gap_1p5()
            .text_size(ui::TEXT_SM)
            .text_color(muted)
            .when(toggles, |d| {
                d.role(gpui::Role::Button)
                    .aria_label(aria_line)
                    .aria_expanded(open)
                    .tab_index(0)
                    .cursor_pointer()
                    .rounded(ui::RADIUS_XS)
                    .hover(|s| s.text_color(palette.foreground))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(log) = this
                            .chat
                            .logs
                            .get_mut(&(this.layout.host(pane).clone(), session))
                        {
                            log.toggle_notice(abs_idx);
                        }
                        cx.notify();
                    }))
            })
            .child(
                div().flex_none().flex().items_center().child(
                    gpui_component::Icon::default()
                        .data(icon)
                        .with_size(ui::ICON_MD)
                        .text_color(muted),
                ),
            )
            .child(sender_el)
            .when(has_preview, |d| {
                d.child(
                    div()
                        .debug_selector(|| "chat-notice-preview".into())
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(muted)
                        .child(preview_line),
                )
            })
            .when(!has_preview, |d| d.child(div().flex_1().min_w_0()))
            .child(chevron);

        let is_copied = self
            .chat
            .copied_item
            .as_ref()
            .is_some_and(|(copied_key, idx, at)| {
                *copied_key == key && *idx == abs_idx && at.elapsed() < Duration::from_secs(2)
            });
        let detail_for_copy = notice.detail.clone();
        let copy_key = key.clone();

        let details = open.then(|| {
            div()
                .debug_selector(|| "chat-notice-details".into())
                .ml_5()
                .mt_1()
                .rounded(ui::RADIUS_MD)
                .bg(palette.muted.opacity(0.6))
                .px_3()
                .py_2()
                .flex()
                .flex_col()
                .gap_1p5()
                .when(notice.from.len() > 1, |d| {
                    d.child(
                        div()
                            .text_size(ui::TEXT_XS)
                            .text_color(muted)
                            .child(notice.from.join(", ")),
                    )
                })
                .when(has_body, |d| {
                    d.child(
                        div()
                            .min_w_0()
                            .text_size(ui::TEXT_SM)
                            .text_color(palette.foreground)
                            .child(gpui_component::SelectableText::new(
                                SharedString::from(format!(
                                    "chat-notice-body-{}-{}-{}-{abs_idx}",
                                    pane.get(),
                                    session.0,
                                    self.chat.logs.get(&key).map_or(0, |log| log.epoch),
                                )),
                                notice.detail.clone(),
                            )),
                    )
                    .child(
                        div().flex().justify_end().child(
                            Button::new(SharedString::from(format!(
                                "chat-notice-copy-{}-{abs_idx}",
                                pane.get()
                            )))
                            .ghost()
                            .xsmall()
                            .label(if is_copied {
                                ctext::COPIED.get()
                            } else {
                                ctext::COPY.get()
                            })
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                        detail_for_copy.clone(),
                                    ));
                                    this.mark_chat_item_copied(copy_key.clone(), abs_idx, cx);
                                    cx.notify();
                                },
                            )),
                        ),
                    )
                })
        });

        div()
            .id(SharedString::from(format!(
                "chat-notice-{}-{row_ix}",
                pane.get()
            )))
            .debug_selector(|| "chat-notice".into())
            // Orca `#46806` / `#46659`: fixed 6px gap between adjacent 1-line activity/message rows.
            .when(joins_activity_below, |d| d.pb(gpui::px(6.)))
            .when(!joins_activity_below, gpui::Styled::pb_4)
            .w_full()
            .min_w_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                    .flex()
                    .flex_col()
                    .child(header)
                    .children(details),
            )
            .into_any_element()
    }

    /// Orca's bot item note row (`6edf9f05`, `c9e22e23`, `028100ad`): a list mark, then the
    /// change with the item chip using full available row width before truncating while keeping
    /// at least `6rem` (`96px`) readable on narrow rows, and any comment/detail yielding first.
    #[inline(never)]
    fn render_item_note(
        &mut self,
        pane: super::super::PaneId,
        row_ix: usize,
        note: &work_run::ItemNote,
        joins_activity_below: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let card = if note.card {
            Some(self.render_work_card(pane, &row_ix.to_string(), note, cx))
        } else {
            self.render_linked_card(pane, row_ix, note, cx)
        };
        let is_card = card.is_some();
        let content = card.unwrap_or_else(|| Self::render_item_note_line(pane, row_ix, note, cx));
        let muted = ui::palette(cx).muted_foreground;
        div()
            .id(SharedString::from(format!(
                "chat-item-note-{}-{row_ix}",
                pane.get()
            )))
            .debug_selector(|| "chat-item-note".into())
            // Orca `#46806` / `#46659`: fixed 6px gap between adjacent 1-line activity rows.
            .when(joins_activity_below, |d| d.pb(gpui::px(6.)))
            .when(!joins_activity_below, gpui::Styled::pb_4)
            .w_full()
            .min_w_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                    .min_h(gpui::px(24.))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .text_size(ui::TEXT_SM)
                    .text_color(muted)
                    .when(!is_card, |d| {
                        d.child(
                            div().flex_none().flex().items_center().child(
                                gpui_component::Icon::default()
                                    .data(ui::icons::LIST_TODO_SVG)
                                    .with_size(ui::ICON_MD)
                                    .text_color(muted),
                            ),
                        )
                    })
                    .child(content)
                    .child({
                        let reply_label =
                            (!note.title.trim().is_empty()).then(|| note.title.clone());
                        let reply_text = if note.detail.trim().is_empty() {
                            note.title.clone()
                        } else {
                            note.detail.clone()
                        };
                        let action_label = krill_bots_ui::bots::i18n::CHAT_REPLY_TO_TASK.get();
                        Button::new(SharedString::from(format!(
                            "chat-item-note-reply-{}-{row_ix}",
                            pane.get()
                        )))
                        .debug_selector(|| "chat-item-note-reply".into())
                        .icon(IconName::Reply)
                        .tooltip(action_label)
                        .accessibility_label(action_label)
                        .ghost()
                        .xsmall()
                        .text_color(muted)
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                cx.stop_propagation();
                                if let Some(key) = this.chat_key(pane) {
                                    this.set_chat_reply_target(
                                        &key,
                                        &reply_text,
                                        reply_label.clone(),
                                        window,
                                        cx,
                                    );
                                }
                            },
                        ))
                    }),
            )
            .into_any_element()
    }

    /// What changed, in words around a chip that opens the item.
    #[inline(never)]
    fn render_item_note_line(
        pane: super::super::PaneId,
        row_ix: usize,
        note: &work_run::ItemNote,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use super::bot_work::{status_glyph, status_name};
        use krill_proto::bots::BotItemStatus;
        use work_run::{NoteAction, NoteActor};
        let palette = ui::palette(cx);
        let owner = note.actor == NoteActor::Owner;
        let line = match (&note.action, owner) {
            (NoteAction::Added, false) => ctext::NOTE_ADDED.get().to_owned(),
            (NoteAction::Added, true) => ctext::NOTE_YOU_ADDED.get().to_owned(),
            (NoteAction::Commented, false) => ctext::NOTE_COMMENTED.get().to_owned(),
            (NoteAction::Commented, true) => ctext::NOTE_YOU_COMMENTED.get().to_owned(),
            (NoteAction::Linked(link), _) => ctext::NOTE_LINKED
                .get()
                .replace("{link}", super::feed_marks::target_of(link)),
            (NoteAction::Updated, false) => ctext::NOTE_UPDATED.get().to_owned(),
            (NoteAction::Updated, true) => ctext::NOTE_YOU_CHANGED.get().to_owned(),
            // Drawn by `render_memory_note` and `render_create_offer`.
            (NoteAction::Memory(receipt), _) => receipt.summary(),
            (NoteAction::CreateOffer(offer), _) => offer.name.clone(),
            (NoteAction::Status(BotItemStatus::Working), false) => {
                ctext::NOTE_STARTED.get().to_owned()
            }
            (NoteAction::Status(BotItemStatus::Done), false) => ctext::NOTE_MARKED.get().to_owned(),
            (NoteAction::Status(BotItemStatus::Done), true) => {
                ctext::NOTE_YOU_MARKED.get().to_owned()
            }
            (NoteAction::Status(BotItemStatus::Canceled), false) => {
                ctext::NOTE_CANCELED.get().to_owned()
            }
            (NoteAction::Status(BotItemStatus::Canceled), true) => {
                ctext::NOTE_YOU_CANCELED.get().to_owned()
            }
            (NoteAction::Status(BotItemStatus::NeedsYou), false) => {
                ctext::NOTE_ASKED.get().to_owned()
            }
            (NoteAction::Status(status), false) => ctext::NOTE_MOVED
                .get()
                .replace("{status}", status_name(*status)),
            (NoteAction::Status(status), true) => ctext::NOTE_YOU_MOVED
                .get()
                .replace("{status}", status_name(*status)),
        };
        let (lead, tail) = line.split_once("{item}").unwrap_or((line.as_str(), ""));
        let muted = palette.muted_foreground;
        let short_chip = note.title.chars().count() <= 10;
        let item_uid = note.item_uid.clone();
        let chip_label = ctext::NOTE_OPEN_ITEM.format(&[("title", note.title.as_str())]);
        let chip = div()
            .id(SharedString::from(format!(
                "chat-item-note-chip-{}-{row_ix}",
                pane.get()
            )))
            .debug_selector(|| "chat-item-note-chip".into())
            .role(gpui::Role::Button)
            .aria_label(chip_label)
            .tab_index(0)
            .when(short_chip, gpui::Styled::flex_none)
            .when(!short_chip, |d| d.flex_shrink(1.).min_w(gpui::px(96.)))
            .overflow_hidden()
            .px_1p5()
            .rounded(ui::RADIUS_SM)
            .bg(palette.foreground.opacity(0.07))
            .hover(|d| d.bg(palette.foreground.opacity(0.12)))
            .cursor_pointer()
            .flex()
            .items_center()
            .gap_1()
            .text_size(ui::TEXT_XS)
            .text_color(palette.foreground)
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .child(status_glyph(note.status, palette)),
            )
            .children(
                note.number
                    .map(|n| div().flex_none().text_color(muted).child(format!("#{n}"))),
            )
            .child(div().min_w_0().truncate().child(note.title.clone()))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(uid) = item_uid.clone() {
                    this.open_workroom(pane, super::bot_work::Workroom::Item(uid), cx);
                }
            }));
        div()
            .flex_1()
            .min_w_0()
            .min_h(gpui::px(24.))
            .overflow_hidden()
            .flex()
            .items_center()
            .gap_1()
            .when(!lead.trim().is_empty(), |d| {
                d.child(div().flex_none().child(lead.trim().to_owned()))
            })
            .child(chip)
            .when(!tail.trim().is_empty(), |d| {
                let text = if note.detail.is_empty() {
                    tail.trim().to_owned()
                } else {
                    format!("{}:", tail.trim())
                };
                d.child(div().flex_none().child(text))
            })
            .when(!note.detail.is_empty(), |d| {
                let detail_text = if tail.trim().is_empty() {
                    format!(": {}", note.detail)
                } else {
                    note.detail.clone()
                };
                d.child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_color(palette.foreground)
                        .child(detail_text),
                )
            })
            .into_any_element()
    }

    /// Orca's `BotServerOutageCard` (the remote terminal's recovery card) for a bot on a remote host
    /// that is down: retrying first, then Reconnect once retries stop. The chat stays as last read.
    fn render_bot_outage_card(
        &mut self,
        pane: super::super::PaneId,
        key: &ChatKey,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pid = pane.get();
        let krill_app_core::hosts::HostId::Remote(host_id) = &key.0 else {
            return None;
        };
        self.chat_bot(key)?;
        let host_id = host_id.clone();
        let (label, status) = self
            .sidebar
            .read(cx)
            .remote_hosts()
            .iter()
            .find(|h| h.id == host_id)
            .map(|h| (h.label.clone(), h.status))?;
        if status == krill_app_core::hosts::HostStatus::Connected {
            self.chat.outage_since.remove(&host_id);
            return None;
        }
        let since = *self
            .chat
            .outage_since
            .entry(host_id.clone())
            .or_insert_with(std::time::Instant::now);
        let stopped = status == krill_app_core::hosts::HostStatus::Disconnected;
        let palette = ui::palette(cx);
        let host = [("host", label.as_str())];
        let (title, body) = if stopped {
            (
                ctext::SERVER_DOWN_TITLE.format(&host),
                ctext::SERVER_DOWN_BODY.format(&host),
            )
        } else {
            (
                ctext::SERVER_RECONNECTING_TITLE.format(&host),
                ctext::SERVER_RECONNECTING_BODY.get().to_owned(),
            )
        };
        let secs = since.elapsed().as_secs();
        let down_for = if secs < 60 {
            ctext::SERVER_DOWN_SECS.format(&[("n", &secs.to_string())])
        } else {
            ctext::SERVER_DOWN_MINS.format(&[("n", &(secs / 60).to_string())])
        };
        let reconnect_host = key.0.clone();
        Some(
            div()
                .flex_none()
                .w_full()
                .min_h(gpui::px(80.))
                .px_3()
                .pb_3()
                .flex()
                .items_end()
                .justify_center()
                .child(
                    div()
                        .id(SharedString::from(format!("chat-bot-server-outage-{pid}")))
                        .debug_selector(|| "chat-bot-server-outage".into())
                        .w_full()
                        .min_w_0()
                        .max_w(gpui::px(576.))
                        .flex()
                        .items_center()
                        .gap_3()
                        .rounded(ui::RADIUS_MD)
                        .border_1()
                        .border_color(palette.border)
                        .bg(palette.card.opacity(0.95))
                        .px_3()
                        .py_3()
                        .child(
                            div()
                                .size_8()
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(ui::RADIUS_MD)
                                .border_1()
                                .border_color(palette.border)
                                .bg(palette.muted)
                                .text_color(palette.muted_foreground)
                                .child(
                                    gpui_component::Icon::new(if stopped {
                                        IconName::ServerOff
                                    } else {
                                        IconName::LoaderCircle
                                    })
                                    .with_size(ui::ICON_LG),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .flex()
                                        .items_baseline()
                                        .gap_2()
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(ui::TEXT_LG)
                                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                                .text_color(palette.card_foreground)
                                                .child(title),
                                        )
                                        .child(
                                            div()
                                                .ml_auto()
                                                .flex_none()
                                                .text_size(ui::TEXT_SM)
                                                .text_color(palette.muted_foreground)
                                                .child(down_for),
                                        ),
                                )
                                .child(
                                    div()
                                        .mt_0p5()
                                        .text_size(ui::TEXT_SM)
                                        .text_color(palette.muted_foreground)
                                        .child(body),
                                ),
                        )
                        .when(stopped, |card| {
                            card.child(
                                Button::new(SharedString::from(format!(
                                    "chat-bot-server-reconnect-{pid}"
                                )))
                                .debug_selector(|| "chat-bot-server-reconnect".into())
                                .flex_none()
                                .label(ctext::SERVER_RECONNECT.get())
                                .primary()
                                .small()
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        let host = reconnect_host.clone();
                                        this.sidebar.update(cx, |sidebar, cx| {
                                            sidebar.reconnect_host(host, cx);
                                        });
                                    },
                                )),
                            )
                        }),
                )
                .into_any_element(),
        )
    }

    /// Orca's `BotPausedBanner`: across the top of a paused bot's page until it is resumed.
    fn render_bot_paused_banner(
        &self,
        pane: super::super::PaneId,
        key: &ChatKey,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let bot = self.chat_bot(key).filter(|bot| bot.paused)?;
        let pid = pane.get();
        let bot_host = bot.host.clone();
        let bot_id = bot.id.clone();
        let palette = ui::palette(cx);
        Some(
            div()
                .id(SharedString::from(format!("chat-bot-paused-banner-{pid}")))
                .debug_selector(|| "chat-bot-paused-banner".into())
                .role(gpui::Role::Status)
                .flex_none()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap_2p5()
                .border_b_1()
                .border_color(palette.warning.opacity(0.3))
                .bg(palette.warning.opacity(0.1))
                .py_1p5()
                .pr_2()
                .pl_3()
                .text_size(ui::TEXT_SM)
                .child(
                    gpui_component::Icon::new(IconName::Pause)
                        .flex_none()
                        .with_size(ui::ICON_LG)
                        .text_color(palette.warning),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(palette.foreground)
                        .child(ctext::PAUSED_BANNER.get()),
                )
                .child(
                    Button::new(SharedString::from(format!("chat-bot-paused-resume-{pid}")))
                        .debug_selector(|| "chat-bot-paused-resume".into())
                        .flex_none()
                        .label(ctext::PAUSED_RESUME.get())
                        .outline()
                        .xsmall()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.set_bot_paused_on(&bot_host, bot_id.clone(), false, cx);
                        })),
                )
                .into_any_element(),
        )
    }

    /// Resume banner shown on an exited bot chat session so the user can restart/resume cleanly
    /// via `StartBotSession` (`DAEMON-10` / `CHAT-8`) while the composer stays guarded.
    fn render_bot_exited_banner(
        &self,
        pane: super::super::PaneId,
        key: &ChatKey,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let bot = self.chat_bot(key).filter(|bot| !bot.paused)?;
        let live_bot = self
            .sidebar_bots
            .iter()
            .find(|b| b.host == bot.host && b.id == bot.id);
        let active_bot = live_bot.unwrap_or(bot);
        if active_bot.paused {
            return None;
        }
        // v0.5.20: AtRest (`pid == 0`) and Structured bot sessions are ready without a PTY and
        // must never show a "session exited/dead" banner unless explicitly `Closed`.
        if self.effective_bot_lifecycle(key) != Some(krill_proto::bots::BotSessionLifecycle::Closed)
            && (self.is_bot_session_at_rest(key) || self.is_bot_session_structured(key))
        {
            return None;
        }
        let exited = self.effective_chat_agent_state(key, cx)
            == krill_proto::control::AgentState::Exited
            || active_bot
                .sessions
                .iter()
                .find(|s| s.session_id == key.1)
                .is_some_and(|s| {
                    !krill_bots_ui::bots::is_ready_bot_session(s, self.bot_chat_state(key))
                })
            || (live_bot.is_none()
                && bot
                    .sessions
                    .iter()
                    .find(|s| s.session_id == key.1)
                    .is_some_and(|s| {
                        !krill_bots_ui::bots::is_ready_bot_session(s, self.bot_chat_state(key))
                    }));
        if !exited {
            return None;
        }
        let pid = pane.get();
        let bot_host = active_bot.host.clone();
        let bot_id = active_bot.id.clone();
        let session_id = key.1;
        let is_home = is_exited_banner_home_session(active_bot, Some(bot), session_id);
        let starting = self
            .bot_ui
            .opening
            .contains(&(bot_host.clone(), bot_id.clone()));
        let palette = ui::palette(cx);
        let status_label = krill_app_core::i18n::catalog::detached::SESSION_EXITED.format(&[
            ("id", &key.1.0.to_string()),
            (
                "state",
                krill_app_core::i18n::catalog::detached::EXITED.get(),
            ),
        ]);
        Some(
            div()
                .id(SharedString::from(format!("chat-bot-exited-banner-{pid}")))
                .debug_selector(|| "chat-bot-exited-banner".into())
                .role(gpui::Role::Status)
                .flex_none()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap_2p5()
                .border_b_1()
                .border_color(palette.border)
                .bg(palette.muted.opacity(0.45))
                .py_1p5()
                .pr_2()
                .pl_3()
                .text_size(ui::TEXT_SM)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(palette.foreground)
                        .child(status_label),
                )
                .child(
                    Button::new(SharedString::from(format!("chat-bot-exited-resume-{pid}")))
                        .debug_selector(|| "chat-bot-exited-resume".into())
                        .flex_none()
                        .label(if starting {
                            krill_app_core::i18n::catalog::bots::GRP_STARTING.get()
                        } else {
                            ctext::RESUME_TOAST_BTN.get()
                        })
                        .disabled(starting)
                        .outline()
                        .xsmall()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            // S-02: Resume Home via `StartBotSession`, and resume secondary chats
                            // via specific-session `Request::Resume` so Resume never hijacks Home
                            // or overwrites the secondary transcript with an unrelated fresh chat.
                            if is_home {
                                this.start_bot_session_in_on(
                                    &bot_host,
                                    bot_id.clone(),
                                    None,
                                    Some(pane),
                                    cx,
                                );
                            } else {
                                this.resume_bot_chat_session_in_pane_on(
                                    &bot_host, &bot_id, session_id, pane, cx,
                                );
                            }
                        })),
                )
                .into_any_element(),
        )
    }

    /// Orca `NativeChatPaneHeader`: 봇 채팅 패인 우상단 A안 `[작업 N]`/`[작업 N · 확인 M]`
    /// 토글 버튼과 분할·설정 아이콘.
    #[inline(never)]
    fn render_bot_chat_top_controls(
        pane: super::super::PaneId,
        bot_id: krill_proto::bots::BotId,
        can_close_pane: bool,
        tasks: BotHeaderTasks,
        palette: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let BotHeaderTasks {
            open: open_items_count,
            needs_you: needs_you_count,
            drawer_open,
            compact,
        } = tasks;
        let settings_bot = bot_id;
        let muted_fg = palette.muted_foreground;
        let tasks_label = if needs_you_count > 0 {
            format!(
                "{} {} · {} {}",
                krill_bots_ui::bots::i18n::BOT_HEADER_TASKS.get(),
                open_items_count,
                krill_bots_ui::bots::i18n::BOT_HEADER_TASKS_NEEDS_YOU.get(),
                needs_you_count
            )
        } else if open_items_count > 0 {
            format!(
                "{} {}",
                krill_bots_ui::bots::i18n::BOT_HEADER_TASKS.get(),
                open_items_count
            )
        } else {
            krill_bots_ui::bots::i18n::BOT_HEADER_TASKS.get().to_owned()
        };
        let tasks_display = if !compact {
            tasks_label.clone()
        } else if needs_you_count > 0 {
            format!("{open_items_count} · {needs_you_count}")
        } else if open_items_count > 0 {
            open_items_count.to_string()
        } else {
            String::new()
        };
        let tasks_tip: SharedString = tasks_label.clone().into();
        let tasks_tip_id = format!("chat-bot-items-{}", pane.get());
        let (btn_bg, btn_border, btn_fg) = if needs_you_count > 0 {
            (
                palette.agent_question.opacity(0.16),
                palette.agent_question.opacity(0.55),
                palette.agent_question,
            )
        } else if drawer_open {
            (
                palette.accent,
                palette.ring.opacity(0.6),
                palette.accent_foreground,
            )
        } else {
            (palette.secondary, palette.border, palette.foreground)
        };
        let tasks_btn = div()
            .id(SharedString::from(format!("chat-bot-items-{}", pane.get())))
            .debug_selector(move || format!("chat-bot-items-{}", pane.get()))
            .role(gpui::Role::Button)
            .aria_label(tasks_label.clone())
            .tab_index(0)
            .cursor_pointer()
            .flex_none()
            .h(gpui::px(24.))
            .relative()
            .px_2()
            .rounded(ui::RADIUS_SM)
            .border_1()
            .border_color(btn_border)
            .bg(btn_bg)
            .hover(|d| d.bg(btn_bg.opacity(0.85)))
            .flex()
            .items_center()
            .gap_1()
            .text_size(ui::TEXT_XS)
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(btn_fg)
            .child(
                gpui_component::Icon::new(gpui_kit_assets::IconName::ListChecks)
                    .size(gpui::px(ui::ICON_XS))
                    .flex_none()
                    .text_color(btn_fg),
            )
            .when(!tasks_display.is_empty(), |d| {
                d.child(div().whitespace_nowrap().child(tasks_display))
            })
            .when(compact, |d| {
                d.tooltip(move |w, cx| {
                    ui::tooltip_view(tasks_tip_id.clone(), tasks_tip.clone(), w, cx)
                })
            })
            .child(
                div()
                    .debug_selector(|| "bot-header-tasks-btn".into())
                    .absolute()
                    .inset_0(),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.show_chat_items(pane, cx);
            }));
        div()
            .id(SharedString::from(format!(
                "chat-top-controls-{}",
                pane.get()
            )))
            .debug_selector(move || format!("chat-top-controls-{}", pane.get()))
            .group(CHAT_TOP_CONTROLS_GROUP)
            .flex_none()
            .flex()
            .items_center()
            .gap_1()
            .text_color(muted_fg)
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(tasks_btn)
            .child(ui::button_with_tooltip(
                Button::new(("chat-split-right", pane.get()))
                    .debug_selector(move || format!("chat-split-right-{}", pane.get()))
                    .icon(gpui_component::Icon::new(
                        gpui_kit_assets::IconName::SquareSplitHorizontal,
                    ))
                    .ghost()
                    .xsmall()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.split_pane(pane, krill_app_core::layout::Axis::Horizontal, cx);
                    })),
                format!("chat-split-right-{}", pane.get()),
                krill_app_core::i18n::catalog::shell::SPLIT_RIGHT.get(),
            ))
            .child(ui::button_with_tooltip(
                Button::new(("chat-bot-settings", pane.get()))
                    .debug_selector(move || format!("chat-bot-settings-{}", pane.get()))
                    .icon(IconName::Settings)
                    .ghost()
                    .xsmall()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        let host = this.layout.host(pane).clone();
                        if !this.open_bot_settings_in_panel_on(&host, &settings_bot, cx) {
                            this.open_settings(
                                krill_app_core::settings::AdminTab::Appearance,
                                Some(window),
                                cx,
                            );
                        }
                    })),
                format!("chat-bot-settings-{}", pane.get()),
                krill_app_core::i18n::catalog::bots::SB_BOT_SETTINGS.get(),
            ))
            .when(can_close_pane, |d| {
                d.child(
                    div()
                        .flex_none()
                        .invisible()
                        .group_hover(CHAT_TOP_CONTROLS_GROUP, Styled::visible)
                        .child(ui::button_with_tooltip(
                            Button::new(("chat-pane-close", pane.get()))
                                .debug_selector(move || format!("chat-pane-close-{}", pane.get()))
                                .icon(IconName::Close)
                                .ghost()
                                .xsmall()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.maybe_close_pane(pane, cx);
                                })),
                            format!("chat-pane-close-{}", pane.get()),
                            krill_app_core::i18n::catalog::shell::CLOSE_PANE.get(),
                        )),
                )
            })
    }

    /// 일반 하이브리드 채팅 패인 우상단 컨트롤(분할 + 터미널 전환 알약).
    #[inline(never)]
    fn render_standard_chat_top_controls(
        pane: super::super::PaneId,
        can_close_pane: bool,
        focused: bool,
        palette: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let border = palette.border;
        let split_right_btn = ui::button_with_tooltip(
            Button::new(("chat-split-right", pane.get()))
                .debug_selector(move || format!("chat-split-right-{}", pane.get()))
                .icon(gpui_component::Icon::default().data(ui::icons::SPLIT_HORIZONTAL_SVG))
                .rounded_full()
                .ghost()
                .xsmall()
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.split_pane(pane, krill_app_core::layout::Axis::Horizontal, cx);
                })),
            format!("chat-split-right-{}", pane.get()),
            krill_app_core::i18n::catalog::shell::SPLIT_RIGHT.get(),
        );
        let split_down_btn = ui::button_with_tooltip(
            Button::new(("chat-split-down", pane.get()))
                .debug_selector(move || format!("chat-split-down-{}", pane.get()))
                .icon(gpui_component::Icon::default().data(ui::icons::SPLIT_VERTICAL_SVG))
                .rounded_full()
                .ghost()
                .xsmall()
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.split_pane(pane, krill_app_core::layout::Axis::Vertical, cx);
                })),
            format!("chat-split-down-{}", pane.get()),
            krill_app_core::i18n::catalog::shell::SPLIT_DOWN.get(),
        );
        let hover_bg = palette.popover.opacity(0.92);
        let hover_controls = div()
            .flex_none()
            .rounded_full()
            .border_1()
            .border_color(ui::transparent())
            .bg(ui::transparent())
            .px_1()
            .py_0p5()
            .flex()
            .items_center()
            .gap_0p5()
            .group_hover(CHAT_TOP_CONTROLS_GROUP, move |d| {
                d.bg(hover_bg).border_color(border).shadow_lg()
            })
            .child(
                div()
                    .flex_none()
                    .invisible()
                    .group_hover(CHAT_TOP_CONTROLS_GROUP, Styled::visible)
                    .child(split_down_btn),
            )
            .child(
                div()
                    .flex_none()
                    .when(!focused, |d| {
                        d.invisible()
                            .group_hover(CHAT_TOP_CONTROLS_GROUP, Styled::visible)
                    })
                    .when(focused, |d| {
                        d.rounded_full()
                            .border_1()
                            .border_color(border)
                            .bg(hover_bg)
                            .shadow_lg()
                            .opacity(0.85)
                            .group_hover(CHAT_TOP_CONTROLS_GROUP, |s| {
                                s.opacity(1.0)
                                    .bg(ui::transparent())
                                    .border_color(ui::transparent())
                            })
                    })
                    .child(split_right_btn),
            )
            .when(can_close_pane, |d| {
                d.child(
                    div()
                        .flex_none()
                        .invisible()
                        .group_hover(CHAT_TOP_CONTROLS_GROUP, Styled::visible)
                        .child(ui::button_with_tooltip(
                            Button::new(("chat-pane-close", pane.get()))
                                .debug_selector(move || format!("chat-pane-close-{}", pane.get()))
                                .icon(IconName::Close)
                                .rounded_full()
                                .ghost()
                                .xsmall()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.maybe_close_pane(pane, cx);
                                })),
                            format!("chat-pane-close-{}", pane.get()),
                            krill_app_core::i18n::catalog::shell::CLOSE_PANE.get(),
                        )),
                )
            });
        let primary_pill = div()
            .flex_none()
            .rounded_full()
            .border_1()
            .border_color(border)
            .bg(hover_bg)
            .shadow_lg()
            .px_1()
            .py_0p5()
            .flex()
            .items_center()
            .gap_0p5()
            .when(focused, |d| {
                d.opacity(0.85)
                    .group_hover(CHAT_TOP_CONTROLS_GROUP, |s| s.opacity(1.0))
            })
            .child(
                Button::new(SharedString::from(format!(
                    "desktop-chat-switch-term-{}",
                    pane.get()
                )))
                .debug_selector(|| "chat-switch-terminal".into())
                .icon(IconName::SquareTerminal)
                .label(ctext::TERM.get())
                .tooltip(krill_app_core::i18n::catalog::shell::TOGGLE_CHAT_VIEW.get())
                .rounded_full()
                .ghost()
                .xsmall()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.switch_pane_to_terminal(pane, window, cx);
                })),
            );
        div()
            .id(SharedString::from(format!(
                "chat-top-controls-{}",
                pane.get()
            )))
            .debug_selector(move || format!("chat-top-controls-{}", pane.get()))
            .group(CHAT_TOP_CONTROLS_GROUP)
            .flex_none()
            .flex()
            .items_center()
            .gap_1()
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(hover_controls)
            .child(primary_pill)
    }

    /// Shared minimum pane width for showing the floating Bot Home banner AND reserving its
    /// `48px` top feed clearance (`CHAT-16`).
    pub(super) const HOME_BANNER_MIN_WIDTH: gpui::Pixels = gpui::px(360.);

    /// Orca's `BotHomeBanner`: the bot's face and name in a pill over its Home chat; it opens the
    /// bot's page in the right panel. Hidden on panes narrower than [`Self::HOME_BANNER_MIN_WIDTH`].
    fn render_bot_home_banner(
        &self,
        pane: super::super::PaneId,
        key: &ChatKey,
        agent_state: krill_proto::control::AgentState,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self
            .chat
            .pane_widths
            .get(&pane)
            .is_some_and(|w| *w <= Self::HOME_BANNER_MIN_WIDTH)
        {
            return None;
        }
        let bot = self
            .chat_bot(key)
            .filter(|bot| super::super::bot_section::is_bot_home_session_record(bot, key.1))?;
        let palette = ui::palette(cx);
        let label: SharedString = ctext::HOME_BANNER_LABEL
            .format(&[("name", bot.name.as_str())])
            .into();
        let tip = label.clone();
        let log = self.chat.logs.get(key);
        let context_usage = log.and_then(|l| l.context_usage.as_ref());
        let fallback_pct = log.and_then(|l| l.meta.context_percent);
        let context_badge =
            super::composer::format_context_badge_label(context_usage, fallback_pct);
        let live_state = self.chat.bot_chat_states.get(key);
        let is_waiting = live_state.is_some_and(|st| st.pending_prompt.is_some())
            || matches!(
                agent_state,
                krill_proto::control::AgentState::Waiting
                    | krill_proto::control::AgentState::Blocked
            );
        let is_working = !is_waiting
            && (live_state.is_some_and(|st| st.working)
                || agent_state == krill_proto::control::AgentState::Working);
        let (status_label, status_color) = if bot.paused {
            (
                krill_bots_ui::bots::i18n::BOT_HEADER_PAUSED.get(),
                palette.muted_foreground,
            )
        } else if is_waiting {
            (
                krill_bots_ui::bots::i18n::BOT_HEADER_WAITING.get(),
                palette.agent_question,
            )
        } else if is_working {
            (
                krill_bots_ui::bots::i18n::BOT_HEADER_WORKING.get(),
                palette.warning,
            )
        } else {
            (
                krill_bots_ui::bots::i18n::BOT_HEADER_AT_REST.get(),
                palette.muted_foreground,
            )
        };
        // Still, not spinning: the live turn below owns the chat's one spinner.
        let status_dot = ((is_working || is_waiting) && !bot.paused).then(|| {
            div()
                .flex_none()
                .size(gpui::px(6.))
                .rounded_full()
                .bg(status_color)
        });
        // The avatar with its padding and border: as short as the pill gets.
        let face = gpui::px(34.);
        let banner_btn = div()
            .id(SharedString::from(format!(
                "chat-bot-home-banner-{}",
                pane.get()
            )))
            .debug_selector(|| "chat-bot-home-banner".into())
            .role(gpui::Role::Button)
            .aria_label(label)
            // The name can shorten to nothing, so pointing at the pill still says whose it is.
            .tooltip(move |window, cx| {
                ui::tooltip_view("chat-bot-home-banner", tip.clone(), window, cx)
            })
            .tab_index(0)
            .cursor_pointer()
            .min_w(face)
            .h_8()
            .max_w(gpui::px(240.))
            .pl_1()
            .pr_3()
            .rounded_full()
            .border_1()
            .border_color(palette.foreground.opacity(0.06))
            .bg(palette.notice_surface())
            .flex()
            .items_center()
            .gap_2()
            .text_size(ui::TEXT_LG)
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(palette.foreground)
            .child(self.bot_avatar(bot, 24., gpui::px(12.), palette))
            .child(
                div()
                    .min_w_0()
                    .max_w(gpui::px(180.))
                    .truncate()
                    .child(bot.name.clone()),
            )
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, _, cx| {
                // Focus this pane first so its bot panel opens even in split view.
                this.change(false, cx, |l| l.focus(pane));
                if this.panel_collapsed {
                    this.toggle_panel(cx);
                }
                this.bot_ui.panel.tab = super::super::bot_panel::BotPanelTab::Home;
                this.bot_ui.panel.settings = None;
                cx.notify();
            }));
        // One visible line that wraps out of sight: when the header runs short, the context badge
        // drops first, then the status, and only then does the name shorten.
        let mut row = div()
            .min_w(face)
            .h_8()
            .overflow_hidden()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_center()
            .gap_x_2()
            .child(banner_btn)
            .child(
                div()
                    .debug_selector(|| "bot-header-status".into())
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_size(ui::TEXT_XS)
                    .text_color(status_color)
                    .children(status_dot)
                    .child(status_label),
            );
        if let Some((pct, badge_text, tip_text)) = context_badge {
            let ctx_color = if pct >= 90 {
                palette.destructive
            } else if pct >= 75 {
                palette.warning
            } else {
                palette.muted_foreground
            };
            let tip: SharedString = tip_text.into();
            row = row.child(
                div()
                    .id(SharedString::from(format!(
                        "bot-header-context-{}",
                        pane.get()
                    )))
                    .debug_selector(|| "bot-header-context".into())
                    .flex_none()
                    .px_1p5()
                    .py_0p5()
                    .rounded(ui::RADIUS_XS)
                    .bg(palette.muted.opacity(0.6))
                    .font_family(ui::FONT_MONO)
                    .text_size(ui::TEXT_2XS)
                    .text_color(ctx_color)
                    .tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                    })
                    .child(badge_text),
            );
        }
        Some(row.into_any_element())
    }

    /// Orca's `NativeChatAutomationRunRow` for a turn a schedule started: "🕒 Scheduled · name",
    /// the time on hover, and pressed, its instructions with Copy instructions.
    fn render_scheduled_run(
        &mut self,
        pane: super::super::PaneId,
        session: SessionId,
        abs_idx: usize,
        name: &str,
        item: &ChatItem,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = ui::palette(cx);
        let muted = palette.muted_foreground;
        let key = (self.layout.host(pane).clone(), session);
        let open = self
            .chat
            .logs
            .get(&key)
            .is_some_and(|log| log.is_user_message_expanded(abs_idx));
        let group = SharedString::from(format!("chat-scheduled-{}-{abs_idx}", pane.get()));
        let time = Self::chat_message_time(pane, abs_idx, &item.at, muted);
        let header = div()
            .id(SharedString::from(format!(
                "chat-scheduled-run-{}-{abs_idx}",
                pane.get()
            )))
            .debug_selector(|| "chat-scheduled-run".into())
            .group(group.clone())
            .role(gpui::Role::Button)
            .aria_expanded(open)
            .tab_index(0)
            .cursor_pointer()
            .w_full()
            .min_w_0()
            .min_h(gpui::px(24.))
            .flex()
            .items_center()
            .gap_1p5()
            .text_size(ui::TEXT_LG)
            .child(
                gpui_component::Icon::new(IconName::Clock)
                    .with_size(ui::ICON_LG)
                    .text_color(muted),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex_none()
                            .text_color(muted)
                            .child(format!("{} · ", ctext::SCHEDULED_RUN.get())),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(palette.foreground)
                            .child(name.to_owned()),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .when(!open, |d| {
                        d.opacity(0.).group_hover(group.clone(), |s| s.opacity(1.))
                    })
                    .child(
                        gpui_component::Icon::new(if open {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        })
                        .with_size(ui::ICON_MD)
                        .text_color(muted),
                    )
                    .children(time),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(log) = this
                    .chat
                    .logs
                    .get_mut(&(this.layout.host(pane).clone(), session))
                {
                    log.toggle_user_message(abs_idx);
                }
                cx.notify();
            }));
        let prompt = item.text.trim().to_owned();
        let card = open.then(|| {
            let copy = prompt.clone();
            div()
                .ml_6()
                .mt_1()
                .rounded(ui::RADIUS_LG)
                .border_1()
                .border_color(palette.border)
                .bg(palette.card)
                .px_2()
                .py_2()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(ui::TEXT_SM)
                        .text_color(muted)
                        .child(ctext::RUN_INSTRUCTIONS.get()),
                )
                .child(
                    div()
                        .text_size(ui::TEXT_LG)
                        .text_color(palette.foreground)
                        .child(prompt),
                )
                .child({
                    let copy_key = (self.layout.host(pane).clone(), session);
                    let is_copied = self
                        .chat
                        .copied_scheduled
                        .as_ref()
                        .is_some_and(|(k, idx)| k == &copy_key && *idx == abs_idx);
                    div().mt_2().flex().child(
                        div()
                            .id(SharedString::from(format!(
                                "chat-scheduled-copy-{}-{abs_idx}",
                                pane.get()
                            )))
                            .debug_selector(|| "chat-scheduled-copy".into())
                            .cursor_pointer()
                            .text_size(ui::TEXT_SM)
                            .text_color(if is_copied { palette.foreground } else { muted })
                            .underline()
                            .hover(|s| s.text_color(palette.foreground))
                            .child(if is_copied {
                                ctext::COPIED.get()
                            } else {
                                ctext::COPY_INSTRUCTIONS.get()
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.copy_chat_scheduled_instructions(
                                    copy_key.clone(),
                                    abs_idx,
                                    &copy,
                                    cx,
                                );
                            })),
                    )
                })
        });
        div()
            .w_full()
            .min_w_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                    .pb_4()
                    .flex()
                    .flex_col()
                    .child(header)
                    .children(card),
            )
            .into_any_element()
    }

    /// Orca's `NativeChatMessageTimestamp`: `오후 5:07` (yesterday, this year and older carry their
    /// date), the full date and time on hover.
    fn chat_message_time(
        pane: super::super::PaneId,
        abs_idx: usize,
        at: &str,
        color: gpui::Hsla,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        let epoch = krill_proto::time::parse_reset_epoch(at.trim())?;
        let epoch = if epoch > 10_000_000_000 {
            epoch / 1_000
        } else {
            epoch
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|d| i64::try_from(d.as_secs()).ok())?;
        let (short, full) = krill_app_core::chat_message_time(epoch, now)?;
        let tip_id = format!("chat-time-{}-{abs_idx}", pane.get());
        Some(
            div()
                .id(SharedString::from(tip_id.clone()))
                .debug_selector(|| "chat-message-time".into())
                .flex_none()
                .whitespace_nowrap()
                .text_size(ui::TEXT_SM)
                .text_color(color)
                .tooltip(move |window, cx| {
                    ui::tooltip_view(tip_id.clone(), full.clone(), window, cx)
                })
                .child(short),
        )
    }

    pub(super) fn live_turn_elapsed_secs(
        &self,
        key: &ChatKey,
        started_at_secs: Option<u64>,
        cx: &gpui::App,
    ) -> u64 {
        let now_epoch_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|d| d.as_secs());
        if let (Some(now_secs), Some(start_secs)) = (now_epoch_secs, started_at_secs)
            && now_secs >= start_secs
        {
            return now_secs - start_secs;
        }
        if let Some((state, since_ns)) = self.session_status(key, cx)
            && state == krill_proto::control::AgentState::Working
            && since_ns > 0
            && let Some(now_secs) = now_epoch_secs
        {
            let since_secs = since_ns / 1_000_000_000;
            if now_secs >= since_secs {
                return now_secs - since_secs;
            }
        }
        if let Some(now_secs) = now_epoch_secs
            && let Some(submitted_ms) = self.chat.pending_prompts.get(key).and_then(|items| {
                items
                    .iter()
                    .rev()
                    .find(|item| self.opens_turn(key, item) && item.submitted_at_ms > 0)
                    .map(|item| item.submitted_at_ms)
            })
        {
            let submitted_secs = submitted_ms / 1_000;
            if now_secs >= submitted_secs {
                return now_secs - submitted_secs;
            }
        }
        self.chat
            .logs
            .get(key)
            .and_then(|log| log.turn_elapsed_secs(std::time::Instant::now()))
            .unwrap_or(0)
    }

    /// The ruled line under a prompt that a live turn's status and its settled "Worked for" form
    /// share, so the rows below keep their place when the turn settles.
    fn turn_line(
        &self,
        id: String,
        selector: String,
        key: &ChatKey,
        palette: &ui::Palette,
    ) -> gpui::Stateful<gpui::Div> {
        let face = self
            .chat_bot(key)
            .map(|bot| self.bot_avatar(bot, 24., ui::RADIUS_SM, palette));
        div()
            .id(SharedString::from(id))
            .debug_selector(move || selector.clone())
            .w_full()
            .min_w_0()
            .min_h(gpui::px(32.))
            .flex()
            .items_center()
            .gap_1()
            .border_b_1()
            .border_color(palette.border)
            .text_size(ui::TEXT_SM)
            .text_color(palette.muted_foreground)
            .children(face.map(|face| div().flex_none().mr_1().child(face)))
    }

    fn turn_line_row(line: impl gpui::IntoElement) -> AnyElement {
        div()
            .w_full()
            .min_w_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                    .pb_4()
                    .child(line),
            )
            .into_any_element()
    }

    /// The one status line of a live turn (Orca's `NativeChatWorkingStatus`): avatar, spinner,
    /// elapsed time and the step it is on. Everything under it is content, so nothing else in the
    /// chat spins or repeats the state. `prompt` is `None` until the transcript has the prompt.
    fn render_live_turn_header(
        &self,
        pane: super::super::PaneId,
        key: &ChatKey,
        prompt: Option<usize>,
        live: &LiveRows,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = ui::palette(cx);
        let (id, selector) = match prompt {
            Some(ix) => (
                format!("chat-turn-bar-{}-{ix}", pane.get()),
                format!("chat-turn-bar-{ix}"),
            ),
            None => (
                format!("chat-live-turn-bar-{}", pane.get()),
                "chat-live-turn-bar".to_owned(),
            ),
        };
        let aria = match self.chat_bot(key).map(|bot| bot.name.as_str()) {
            Some(name) if !name.is_empty() => {
                format!("{name}, {}", ctext::AGENT_RESPONDING.get())
            }
            _ => ctext::AGENT_RESPONDING.get().to_owned(),
        };
        let owns_status = !live.header.off_screen.get();
        let probe = std::rc::Rc::clone(&live.header);
        let status = div()
            .when(owns_status, |d| {
                d.debug_selector(|| "chat-turn-status".into())
            })
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap_1p5()
            .child(
                div()
                    .flex_none()
                    .size(gpui::px(14.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .map(|slot| {
                        if live.turn.elapsed.is_none() {
                            slot.child(
                                div()
                                    .size(gpui::px(8.))
                                    .rounded_full()
                                    .bg(palette.agent_question),
                            )
                        } else {
                            slot.children(owns_status.then(|| {
                                ui::status::working_spinner(14., palette.foreground.opacity(0.72))
                            }))
                        }
                    }),
            )
            .child(live.turn.label(palette));
        Self::turn_line_row(
            self.turn_line(id, selector, key, palette)
                .relative()
                .aria_label(aria)
                .child(status)
                .child(
                    gpui::canvas(
                        move |bounds, _, _| probe.painted.set(Some(bounds)),
                        |_, (), _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                ),
        )
    }

    /// A settled turn's "Worked for {time}", with a chevron that opens the work folded behind the
    /// answer.
    #[expect(clippy::too_many_arguments, reason = "turn bar row coordinates")]
    fn render_turn_bar(
        &mut self,
        pane: super::super::PaneId,
        session: SessionId,
        user_abs_idx: usize,
        worked_secs: Option<u64>,
        folds: bool,
        expanded: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = ui::palette(cx);
        let key = (self.layout.host(pane).clone(), session);
        let label = worked_secs.map_or_else(
            || ctext::WORK_HISTORY.get().to_owned(),
            |secs| ctext::WORKED_FOR.format(&[("time", &work_run::format_turn_duration(secs))]),
        );
        let line = self
            .turn_line(
                format!("chat-turn-bar-{}-{user_abs_idx}", pane.get()),
                format!("chat-turn-bar-{user_abs_idx}"),
                &key,
                palette,
            )
            .child(div().min_w_0().truncate().child(label))
            .when(folds, |line| {
                line.role(gpui::Role::Button)
                    .aria_label(ctext::TOGGLE_TURN_DETAILS.get())
                    .aria_expanded(expanded)
                    .tab_index(0)
                    .cursor_pointer()
                    .hover(|s| s.text_color(palette.foreground))
                    .child(
                        gpui_component::Icon::new(if expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .with_size(ui::ICON_MD),
                    )
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let key = (this.layout.host(pane).clone(), session);
                        if this
                            .chat
                            .logs
                            .get_mut(&key)
                            .is_some_and(|log| log.toggle_turn(user_abs_idx))
                        {
                            this.recompute_chat_find(&key);
                        }
                        cx.notify();
                    }))
            });
        Self::turn_line_row(line)
    }

    /// Orca's `NativeChatBotCreateOfferCard`: "New bot", the name and its purpose, then Not now and
    /// Create bot. Created, it says so and opens the new bot.
    fn render_create_offer(
        &mut self,
        pane: super::super::PaneId,
        session: SessionId,
        offer: &krill_proto::bots::BotOffer,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = ui::palette(cx);
        let muted = palette.muted_foreground;
        let key = (self.layout.host(pane).clone(), session);
        let created = offer.created.as_ref().and_then(|id| {
            self.sidebar_bots
                .iter()
                .find(|b| b.host == key.0 && &b.id == id)
        });
        let face = match created {
            Some(bot) => self.bot_avatar(bot, 32., ui::RADIUS_LG, palette),
            None => krill_bots_ui::bots::avatar::render(
                &offer_avatar(offer),
                None,
                &offer.name,
                gpui::px(32.),
                ui::RADIUS_LG,
                palette,
            ),
        };
        let status = if offer.created.is_some() {
            Some((ctext::OFFER_CREATED.get(), palette.success))
        } else if offer.dismissed {
            Some((ctext::OFFER_DISMISSED.get(), muted))
        } else {
            None
        };
        let offer_id = offer.offer_id.clone();
        let footer = if let Some(bot_id) = offer.created.clone() {
            let open_host = key.0.clone();
            Some(
                div().flex().justify_end().child(
                    Button::new(SharedString::from(format!(
                        "chat-offer-open-{}-{offer_id}",
                        pane.get()
                    )))
                    .debug_selector(|| "chat-offer-open".into())
                    .label(ctext::OFFER_OPEN.get())
                    .outline()
                    .small()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_bot_home_on(&open_host, bot_id.clone(), None, cx);
                    })),
                ),
            )
        } else if offer.dismissed {
            None
        } else {
            let creating = self.chat.creating_offers.contains(&offer.offer_id);
            let (create_offer, dismiss_id, dismiss_key, create_key) =
                (offer.clone(), offer_id.clone(), key.clone(), key.clone());
            Some(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new(SharedString::from(format!(
                            "chat-offer-not-now-{}-{offer_id}",
                            pane.get()
                        )))
                        .debug_selector(|| "chat-offer-not-now".into())
                        .label(ctext::OFFER_NOT_NOW.get())
                        .outline()
                        .small()
                        .disabled(creating)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.resolve_bot_offer(&dismiss_key, &dismiss_id, None, cx);
                        })),
                    )
                    .child(
                        Button::new(SharedString::from(format!(
                            "chat-offer-create-{}-{offer_id}",
                            pane.get()
                        )))
                        .debug_selector(|| "chat-offer-create".into())
                        .label(ctext::OFFER_CREATE.get())
                        .primary()
                        .small()
                        .disabled(creating)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.create_offered_bot(&create_key, &create_offer, cx);
                        })),
                    ),
            )
        };
        div()
            .w_full()
            .min_w_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                    .pb_4()
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "chat-offer-{}-{}",
                                pane.get(),
                                offer.offer_id
                            )))
                            .debug_selector(|| "chat-create-offer".into())
                            .w_full()
                            .min_w_0()
                            .rounded(ui::RADIUS_XL)
                            .border_1()
                            .border_color(palette.border)
                            .bg(palette.card)
                            .text_size(ui::TEXT_LG)
                            .child(
                                div()
                                    .flex()
                                    .gap_3()
                                    .p_3()
                                    .child(div().flex_none().mt_0p5().child(face))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_baseline()
                                                    .gap_x_2()
                                                    .text_size(ui::TEXT_SM)
                                                    .text_color(muted)
                                                    .child(ctext::OFFER_HEADING.get())
                                                    .children(status.map(|(text, color)| {
                                                        div()
                                                            .ml_auto()
                                                            .flex()
                                                            .items_center()
                                                            .gap_1p5()
                                                            .text_color(color)
                                                            .child(
                                                                div()
                                                                    .size_1p5()
                                                                    .rounded_full()
                                                                    .bg(color),
                                                            )
                                                            .child(text)
                                                    })),
                                            )
                                            .child(
                                                div()
                                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                                    .text_color(palette.foreground)
                                                    .child(offer.name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .text_size(ui::TEXT_SM)
                                                    .text_color(muted)
                                                    .child(offer.purpose.clone()),
                                            ),
                                    ),
                            )
                            .children(footer.map(|footer| {
                                div()
                                    .border_t_1()
                                    .border_color(palette.border)
                                    .px_3()
                                    .py_2()
                                    .child(footer)
                            })),
                    ),
            )
            .into_any_element()
    }

    /// Orca's `NativeChatMemoryUpdatedRow`: "Memory updated · 1 added >" and, opened, each change
    /// with an Open memory link to the bot's Soul and memory settings.
    fn render_memory_note(
        &mut self,
        pane: super::super::PaneId,
        session: SessionId,
        row_ix: usize,
        at_ms: u64,
        receipt: &work_run::MemoryReceipt,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = ui::palette(cx);
        let muted = palette.muted_foreground;
        let note_key = (self.layout.host(pane).clone(), session);
        let open = self
            .chat
            .open_memory_notes
            .contains(&(note_key.clone(), at_ms));
        let label = |text: &'static str| {
            div()
                .flex_none()
                .mr_2()
                .text_size(ui::TEXT_SM)
                .text_color(muted)
                .child(text)
        };
        let fact_row = |lead: &'static str, text: &str, struck: bool| {
            div()
                .min_w_0()
                .flex()
                .flex_wrap()
                .items_baseline()
                .child(label(lead))
                .child(
                    div()
                        .min_w_0()
                        .text_color(palette.foreground)
                        .when(struck, gpui::Styled::line_through)
                        .child(text.to_owned()),
                )
        };
        let summary = receipt.summary();
        let trigger = div()
            .id(SharedString::from(format!(
                "chat-memory-note-{}-{row_ix}",
                pane.get()
            )))
            .debug_selector(|| "chat-memory-note".into())
            .role(gpui::Role::Button)
            .aria_label(summary.clone())
            .aria_expanded(open)
            .tab_index(0)
            .cursor_pointer()
            .max_w_full()
            .py_0p5()
            .flex()
            .items_start()
            .gap_1()
            .text_size(ui::TEXT_LG)
            .text_color(muted)
            .hover(|s| s.text_color(palette.foreground))
            .child(div().min_w_0().child(summary))
            .child(
                div().flex_none().mt_1().child(
                    gpui_component::Icon::new(if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .with_size(ui::ICON_MD),
                ),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                let key = (this.layout.host(pane).clone(), session);
                if !this.chat.open_memory_notes.remove(&(key.clone(), at_ms)) {
                    this.chat.open_memory_notes.insert((key.clone(), at_ms));
                }
                if let Some(log) = this.chat.logs.get_mut(&key) {
                    log.bump_layout_revision();
                }
                cx.notify();
            }));
        let receipt_body = open.then(|| {
            div()
                .mt_1()
                .py_1()
                .pl_3()
                .border_l_2()
                .border_color(palette.border)
                .flex()
                .flex_col()
                .gap_2()
                .text_size(ui::TEXT_LG)
                .children(
                    receipt
                        .added
                        .iter()
                        .map(|fact| fact_row(ctext::MEMORY_ROW_ADDED.get(), fact, false)),
                )
                .children(
                    receipt
                        .removed
                        .iter()
                        .map(|fact| fact_row(ctext::MEMORY_ROW_REMOVED.get(), fact, true)),
                )
                .when(receipt.other_changes, |d| {
                    d.child(
                        div()
                            .text_color(palette.foreground)
                            .child(ctext::MEMORY_INDEX_CHANGED.get()),
                    )
                })
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "chat-memory-open-{}-{row_ix}",
                            pane.get()
                        )))
                        .debug_selector(|| "chat-memory-open".into())
                        .cursor_pointer()
                        .text_size(ui::TEXT_SM)
                        .text_color(muted)
                        .underline()
                        .hover(|s| s.text_color(palette.foreground))
                        .child(ctext::MEMORY_OPEN.get())
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            // Focus this pane first so its bot panel opens even in split view.
                            this.change(false, cx, |l| l.focus(pane));
                            // The chat is on its bot's page, so its panel shows this bot.
                            if this.panel_collapsed {
                                this.toggle_panel(cx);
                            }
                            this.open_bot_settings_page(
                                krill_bots_ui::bots::DetailTab::SoulMemory,
                                cx,
                            );
                        })),
                )
        });
        div()
            .w_full()
            .min_w_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                    .pb_2()
                    .flex()
                    .flex_col()
                    .items_start()
                    .child(trigger)
                    .children(receipt_body),
            )
            .into_any_element()
    }

    #[inline(never)]
    fn render_pending_chat_card(
        &mut self,
        key: ChatKey,
        pane: PaneId,
        pending: &super::PendingChatPrompt,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let palette = ui::palette(cx);
        let pending_id = pending.id;
        let is_review = matches!(pending.status, super::PendingStatus::ReviewRequired);
        let is_copied =
            self.chat
                .copied_pending
                .as_ref()
                .is_some_and(|(copied_key, copied_id, _)| {
                    *copied_key == key && *copied_id == pending_id
                });

        let host = self.layout.host(pane).clone();
        let is_remote = host.is_remote();
        let mut pending_images: Vec<Option<std::path::PathBuf>> = pending
            .attachments
            .iter()
            .filter(|a| a.is_image)
            .map(|a| Some(a.preview_path().to_path_buf()))
            .collect();
        // Same reading as the confirmed bubble, so nothing moves when it takes this card's place.
        let (reply, words) =
            match super::selection_quote::ActiveReplyTarget::split(&pending.display_text) {
                Some((reply, words)) => (Some(reply), words),
                None => (None, pending.display_text.as_str()),
            };
        let display_text = match super::images::lift_attached_images(words) {
            Some((lifted, words)) => {
                for path in lifted {
                    if pending.attachments.iter().any(|a| a.path == path) {
                        continue;
                    }
                    pending_images.push(if is_remote {
                        self.resolve_or_fetch_remote_chat_image(&host, &path, cx)
                    } else {
                        Some(path)
                    });
                }
                words
            }
            None => words.to_owned(),
        };
        let pending_numbers: Vec<usize> = (1..=pending_images.len()).collect();
        let gallery =
            (!pending_images.is_empty()).then(|| self.collect_chat_gallery_images(&key, is_remote));
        let image_strip = self
            .chat_message_images(
                &format!("chat-pending-{pending_id}-{}", pane.get()),
                &pending_images,
                &pending_numbers,
                gallery.as_ref(),
                cx,
            )
            .map(gpui::Styled::mb_0p5);
        let file_attachments: Vec<&super::DraftAttachment> =
            pending.attachments.iter().filter(|a| !a.is_image).collect();
        let attachment_strip = (!file_attachments.is_empty()).then(|| {
            div().flex().flex_wrap().items_center().gap_1().children(
                file_attachments.into_iter().map(|attachment| {
                    let badge = format!(
                        "{} ({})",
                        attachment.display_name,
                        super::catalog::format_byte_len(attachment.byte_len)
                    );
                    div()
                        .max_w(gpui::px(260.))
                        .rounded(ui::RADIUS_SM)
                        .border_1()
                        .border_color(palette.border)
                        .bg(palette.card)
                        .px_2()
                        .py_0p5()
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_size(ui::TEXT_XS)
                        .text_color(palette.muted_foreground)
                        .child(
                            gpui_component::Icon::new(IconName::File)
                                .size(gpui::px(ui::ICON_SM))
                                .text_color(palette.muted_foreground),
                        )
                        .child(div().min_w_0().truncate().child(badge))
                }),
            )
        });

        let trimmed_text = display_text.trim();
        let text_block = (!trimmed_text.is_empty()).then(|| {
            div()
                .min_w_0()
                .text_size(ui::TEXT_MD)
                .text_color(palette.foreground)
                .whitespace_normal()
                // The confirmed bubble folds a long prompt; an undelivered one stays whole to read.
                .when(
                    !is_review && super::is_user_prompt_foldable(&display_text),
                    |d| d.max_h(USER_BUBBLE_FOLDED_HEIGHT).overflow_hidden(),
                )
                .child(display_text.clone())
        });

        let bubble = div()
            .id(SharedString::from(format!(
                "chat-pending-card-{pending_id}-{}",
                pane.get()
            )))
            .debug_selector(|| "chat-pending-card".into())
            .min_w_0()
            .max_w(gpui::relative(USER_BUBBLE_MAX_WIDTH))
            .overflow_hidden()
            .rounded(ui::RADIUS_XL)
            .border_1()
            .border_color(palette.border)
            .bg(palette.muted)
            .px_3p5()
            .py_2p5()
            .flex()
            .flex_col()
            .gap_1p5()
            .children(reply.map(|r| super::selection_quote::render_reply_quote(&r, palette)))
            .children(image_strip)
            .children(attachment_strip)
            .children(text_block);

        let waits_below = matches!(pending.status, super::PendingStatus::Submitted)
            && self.waits_below_turn(&key, pending_id);
        let is_cancelling = waits_below
            && self
                .chat
                .cancelling_pending_prompts
                .contains(&(key.clone(), pending_id));
        let is_promoting = waits_below
            && self
                .chat
                .promoting_pending_prompts
                .contains(&(key.clone(), pending_id));
        let is_queued_action_busy = is_cancelling || is_promoting;
        let retry_key = key.clone();
        let dismiss_key = key.clone();
        let cancel_key = key.clone();
        let promote_key = key.clone();
        let copy_key = key;
        let copy_text = pending.display_text.clone();
        let status_row: Option<gpui::Div> = if is_review {
            Some(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .child(
                        div()
                            .text_size(ui::TEXT_XS)
                            .text_color(palette.destructive)
                            .child(ctext::PENDING_REVIEW_REQUIRED.get()),
                    )
                    .child(
                        Button::new(SharedString::from(format!(
                            "chat-pending-retry-{pending_id}-{}",
                            pane.get()
                        )))
                        .debug_selector(|| "chat-pending-retry".into())
                        .label(ctext::PENDING_RETRY.get())
                        .xsmall()
                        .outline()
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.retry_pending_chat_prompt(&retry_key, pending_id, window, cx);
                            },
                        )),
                    )
                    .child(
                        Button::new(SharedString::from(format!(
                            "chat-pending-copy-{pending_id}-{}",
                            pane.get()
                        )))
                        .debug_selector(|| "chat-pending-copy".into())
                        .label(if is_copied {
                            ctext::COPIED.get()
                        } else {
                            ctext::COPY.get()
                        })
                        .xsmall()
                        .outline()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                copy_text.clone(),
                            ));
                            this.mark_chat_pending_copied(copy_key.clone(), pending_id, cx);
                        })),
                    )
                    .child(
                        Button::new(SharedString::from(format!(
                            "chat-pending-dismiss-{pending_id}-{}",
                            pane.get()
                        )))
                        .debug_selector(|| "chat-pending-dismiss".into())
                        .icon(IconName::Close)
                        .tooltip(ctext::PENDING_DISMISS.get())
                        .accessibility_label(ctext::PENDING_DISMISS.get())
                        .xsmall()
                        .ghost()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.dismiss_pending_chat_prompt(&dismiss_key, pending_id, cx);
                        })),
                    ),
            )
        } else if matches!(pending.status, super::PendingStatus::Submitted) {
            if waits_below {
                Some(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_end()
                        .gap_1()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(ui::TEXT_XS)
                                .text_color(palette.muted_foreground)
                                .child(ctext::PENDING_QUEUED_BEHIND_TURN.get()),
                        )
                        .child(
                            div().flex_none().child(
                                Button::new(SharedString::from(format!(
                                    "chat-pending-promote-queued-{pending_id}-{}",
                                    pane.get()
                                )))
                                .debug_selector(|| "chat-pending-promote-queued".into())
                                .icon(IconName::GitFork)
                                .label(ctext::PENDING_PROMOTE_PARALLEL.get())
                                .tooltip(ctext::PENDING_PROMOTE_PARALLEL.get())
                                .accessibility_label(ctext::PENDING_PROMOTE_PARALLEL.get())
                                .xsmall()
                                .outline()
                                .disabled(is_queued_action_busy)
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.promote_queued_bot_prompt(
                                            &promote_key,
                                            pending_id,
                                            cx,
                                        );
                                    },
                                )),
                            ),
                        )
                        .child(
                            div().flex_none().child(
                                Button::new(SharedString::from(format!(
                                    "chat-pending-cancel-queued-{pending_id}-{}",
                                    pane.get()
                                )))
                                .debug_selector(|| "chat-pending-cancel-queued".into())
                                .icon(IconName::Close)
                                .tooltip(ctext::PENDING_CANCEL_QUEUED.get())
                                .accessibility_label(ctext::PENDING_CANCEL_QUEUED.get())
                                .xsmall()
                                .ghost()
                                .disabled(is_queued_action_busy)
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.cancel_queued_bot_prompt(&cancel_key, pending_id, cx);
                                    },
                                )),
                            ),
                        ),
                )
            } else {
                // P0-1: Already accepted and delivered by daemon; render as a clean optimistic user
                // bubble without `"대기열에 등록됨 X"`.
                None
            }
        } else {
            let is_queued = matches!(pending.status, super::PendingStatus::Queued);
            let status_label = match pending.status {
                super::PendingStatus::Queued => ctext::PENDING_QUEUED.get(),
                super::PendingStatus::Sending
                | super::PendingStatus::Submitted
                | super::PendingStatus::ReviewRequired => ctext::PENDING_SENDING.get(),
            };
            Some(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_1()
                    .child(
                        div()
                            .text_size(ui::TEXT_XS)
                            .text_color(palette.muted_foreground)
                            .child(status_label),
                    )
                    .when(is_queued, |row| {
                        row.child(
                            Button::new(SharedString::from(format!(
                                "chat-pending-dismiss-{pending_id}-{}",
                                pane.get()
                            )))
                            .debug_selector(|| "chat-pending-dismiss".into())
                            .icon(IconName::Close)
                            .tooltip(ctext::PENDING_DISMISS.get())
                            .accessibility_label(ctext::PENDING_DISMISS.get())
                            .xsmall()
                            .ghost()
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.dismiss_pending_chat_prompt(&dismiss_key, pending_id, cx);
                                },
                            )),
                        )
                    }),
            )
        };

        div()
            .w_full()
            .min_w_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                    .pb_4()
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap_1()
                    .child(bubble)
                    .children(status_row),
            )
            .into_any_element()
    }

    /// Zero-allocation ASCII case-insensitive substring scan over a terminal screen row.
    pub(in crate::shell) fn screen_row_contains_ascii_icase(
        row: &[krill_term::grid::Cell],
        needle: &[u8],
    ) -> bool {
        if needle.is_empty() || row.len() < needle.len() {
            return false;
        }
        let last_start = row.len() - needle.len();
        'outer: for start in 0..=last_start {
            for (offset, &expected) in needle.iter().enumerate() {
                let ch = row[start + offset].ch;
                if !ch.is_ascii() || (ch as u8).to_ascii_lowercase() != expected {
                    continue 'outer;
                }
            }
            return true;
        }
        false
    }

    /// A-10: Displays a clear login-required guidance banner when an agent session reports
    /// auth-required / `Blocked` login state instead of looking ready-to-chat.
    fn render_auth_required_banner(
        &self,
        pane: super::super::PaneId,
        key: &ChatKey,
        agent_state: krill_proto::control::AgentState,
        has_active_permission: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let session = self.sidebar.read(cx).session_on(&key.0, key.1);
        let title = session
            .and_then(|s| s.status.title.as_deref())
            .unwrap_or_default();
        let bot_err = self
            .chat_bot(key)
            .and_then(|b| b.sessions.iter().find(|s| s.session_id == key.1))
            .and_then(|s| s.last_error.as_deref())
            .unwrap_or_default();
        let screen_has_auth_prompt = self.live.get(&pane).is_some_and(|live| {
            let shown = live.pane.shown();
            let mut cache = self.chat.auth_prompt_screen_cache.borrow_mut();
            if let Some((prev_screen, cached_hit)) = cache.get(&pane)
                && prev_screen
                    .upgrade()
                    .is_some_and(|prev| std::rc::Rc::ptr_eq(&prev, &shown))
            {
                return *cached_hit;
            }
            let hit = live.pane.screen().rows.iter().any(|row| {
                Self::screen_row_contains_ascii_icase(row, b"sign in with chatgpt")
                    || Self::screen_row_contains_ascii_icase(row, b"sign in to continue")
                    || Self::screen_row_contains_ascii_icase(row, b"not logged in")
                    || Self::screen_row_contains_ascii_icase(row, b"please login")
            });
            cache.insert(pane, (std::rc::Rc::downgrade(&shown), hit));
            hit
        });
        let has_auth_hint = screen_has_auth_prompt
            || [title, bot_err].iter().any(|text| {
                let lower = text.to_ascii_lowercase();
                lower.contains("sign in")
                    || lower.contains("login")
                    || lower.contains("log in")
                    || lower.contains("authenticate")
                    || lower.contains("oauth")
                    || lower.contains("not logged in")
                    || text.contains(ctext::AUTH_REQUIRED_TITLE.get())
            });
        let agent_id = self.chat_agent_id(key, cx);
        let canon = krill_proto::agent::canonical_id(&agent_id);
        let blocked_without_permission =
            agent_state == krill_proto::control::AgentState::Blocked && !has_active_permission;
        if !(has_auth_hint || (blocked_without_permission && canon == "codex")) {
            return None;
        }
        let palette = ui::palette(cx);
        let pid = pane.get();
        let agent_label = super::composer::agent_display_name(canon);
        let body = ctext::AUTH_REQUIRED_BODY.format(&[("agent", agent_label.as_str())]);
        Some(
            div()
                .id(SharedString::from(format!(
                    "chat-auth-required-banner-{pid}"
                )))
                .debug_selector(|| "chat-auth-required-banner".into())
                .role(gpui::Role::Alert)
                .flex_none()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap_2p5()
                .border_b_1()
                .border_color(palette.warning.opacity(0.4))
                .bg(palette.warning.opacity(0.10))
                .py_1p5()
                .pr_2()
                .pl_3()
                .text_size(ui::TEXT_SM)
                .child(
                    gpui_component::Icon::default()
                        .data(ui::icons::TRIANGLE_ALERT_SVG)
                        .flex_none()
                        .with_size(ui::ICON_SM)
                        .text_color(palette.warning),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(palette.foreground)
                                .child(ctext::AUTH_REQUIRED_TITLE.get()),
                        )
                        .child(
                            div()
                                .text_size(ui::TEXT_XS)
                                .text_color(palette.muted_foreground)
                                .child(body),
                        ),
                )
                .child(
                    Button::new(SharedString::from(format!("chat-auth-open-term-{pid}")))
                        .debug_selector(|| "chat-auth-open-term".into())
                        .flex_none()
                        .label(ctext::APPROVAL_OPEN_TERM.get())
                        .outline()
                        .xsmall()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.switch_pane_to_terminal(pane, window, cx);
                        })),
                )
                .into_any_element(),
        )
    }

    /// Include every loaded question, including those omitted from the sampled minimap.
    #[inline(never)]
    fn question_outline_button(
        pane: PaneId,
        key: &ChatKey,
        feed: &Arc<work_run::DisplayFeed>,
        epoch: u64,
        muted: gpui::Hsla,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};

        let feed = Arc::clone(feed);
        let owner = cx.weak_entity();
        let outline_key = key.clone();
        Button::new(("chat-outline", pane.get()))
            .debug_selector(|| "chat-outline".into())
            .icon(IconName::ListEnd)
            .tooltip(ctext::QUESTION_OUTLINE.get())
            .accessibility_label(ctext::QUESTION_OUTLINE.get())
            .ghost()
            .small()
            .text_color(muted)
            .dropdown_menu(move |menu, _, _| {
                let mut menu = menu
                    .max_w(gpui::px(280.))
                    .max_h(gpui::px(320.))
                    .scrollable(true);
                for (num, row, preview) in feed.user_turns() {
                    let Some(work_run::DisplayRow::Item { item, .. }) = feed.rows().get(*row)
                    else {
                        continue;
                    };
                    let target = Arc::clone(item);
                    let shell = owner.clone();
                    let key = outline_key.clone();
                    let entry = PopupMenuItem::new(format!("{num}. {preview}"));
                    menu = menu.item(entry.on_click(move |_, _, cx| {
                        shell
                            .update(cx, |this, cx| {
                                this.jump_to_question(pane, &key, epoch, &target, cx);
                            })
                            .ok();
                    }));
                }
                menu
            })
            .into_any_element()
    }

    pub(super) fn jump_to_question(
        &self,
        pane: PaneId,
        key: &ChatKey,
        epoch: u64,
        target: &Arc<ChatItem>,
        cx: &mut Context<Self>,
    ) {
        // Older pages can prepend while the menu is open. Resolve the row on click.
        let Some(list) = self.chat.lists.get(&(pane, key.1)) else {
            return;
        };
        if list.host != key.0 || list.epoch != epoch {
            return;
        }
        if let Some(item_ix) = list.feed.rows().iter().position(
            |row| matches!(row, work_run::DisplayRow::Item {item, ..} if Arc::ptr_eq(item, target)),
        ) {
            list.state.scroll_to(gpui::ListOffset {
                item_ix,
                offset_in_item: gpui::px(0.),
            });
            cx.notify();
        }
    }

    #[inline(never)]
    pub(in crate::shell) fn render_pane_chat_overlay(
        &mut self,
        pane: super::super::PaneId,
        has_sticky_bar: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.prune_chat_lists();
        if self.layout.file(pane).is_some() {
            return None;
        }
        let session = self.layout.session(pane)?;
        let key = (self.layout.host(pane).clone(), session);
        let focus_blocked = self.chat_focus_blocked(window, cx);
        if !focus_blocked
            && self.layout.focused() == Some(pane)
            && matches!(&self.chat.focus_pending, Some(ChatFocus::Terminal(id)) if *id == key)
        {
            window.focus(&self.focus, cx);
            self.chat.focus_pending = None;
        }
        if !self.is_pane_chat_view(pane, cx) {
            return None;
        }
        self.ensure_chat_poll_timer(cx);
        if !self.chat.logs.contains_key(&key)
            && !self.chat.poll_failed.contains(&key)
            && self.target_for_host(self.layout.host(pane)).is_some()
        {
            self.poll_session_chat(pane, session, cx);
        }
        let input_state = self.ensure_chat_input(key.clone(), window, cx);
        if let Some((draft_text, draft_atts)) = self.chat.carried_drafts.remove(&pane) {
            if !draft_atts.is_empty() {
                self.chat.draft_attachments.insert(key.clone(), draft_atts);
            }
            if !draft_text.is_empty() {
                input_state.update(cx, |state, cx| {
                    state.set_value(draft_text, window, cx);
                });
            }
            if self.chat.draft_attachments.contains_key(&key) {
                self.sync_chat_image_tokens(&key, &input_state, window, cx);
            }
        }
        if self.layout.focused() == Some(pane) {
            self.apply_pending_draft(window, cx);
            if !focus_blocked
                && matches!(&self.chat.focus_pending, Some(ChatFocus::Composer(id)) if *id == key)
            {
                input_state.update(cx, |state, cx| state.focus(window, cx));
                self.chat.focus_pending = None;
            }
        }
        self.sync_bot_item_notes(&key, cx);
        let palette = ui::palette(cx);
        let bg = palette.chat_canvas();
        let border = palette.border;
        let muted_fg = palette.muted_foreground;

        let host = self.layout.host(pane).clone();
        let agent_state = self.effective_chat_agent_state(&key, cx);
        let detailed = self.chat.logs.get(&key).is_some_and(|l| l.detailed_view);
        let has_sending_pending = self.chat.prompt_tasks.contains_key(&key)
            || self
                .chat
                .pending_prompts
                .get(&key)
                .is_some_and(|items| items.iter().any(|item| self.opens_turn(&key, item)));
        // CHAT-2: When a new turn has been dispatched (`Sending`, or a freshly `Queued` prompt
        // positioned after an already-answered turn) and hasn't appeared in the polled transcript
        // yet, keep the previous settled turn folded instead of reopening its `TurnBar`/`WorkRun`.
        let (log_end_abs, last_turn_settled) = self.chat.logs.get(&key).map_or((0, false), |log| {
            let end_abs = log.base_index.saturating_add(log.items.len());
            let last_user_pos = log.items.iter().rposition(|item| {
                item.kind == ChatItemKind::User
                    && !work_run::is_task_row(item)
                    && work_run::parse_inbound_notice(&item.text).is_none()
                    && !super::bot_rows::is_orchestration_mail_prompt(&item.text)
                    && !work_run::is_context_cleared_marker(&item.text)
            });
            let settled = last_user_pos.is_some_and(|pos| {
                log.items[pos + 1..].iter().any(|item| {
                    item.kind == ChatItemKind::Assistant
                        && !work_run::is_divider_item(item)
                        && !work_run::is_task_row(item)
                        && !super::bot_rows::is_delegation_row(item)
                        && !item.text.trim().is_empty()
                })
            });
            (end_abs, settled)
        });
        let has_unmerged_new_turn = has_sending_pending
            || (last_turn_settled
                && self.chat.pending_prompts.get(&key).is_some_and(|items| {
                    items.iter().any(|item| {
                        matches!(
                            item.status,
                            super::PendingStatus::Submitted | super::PendingStatus::Queued
                        ) && item.origin_item >= log_end_abs
                            && !self.waits_below_turn(&key, item.id)
                    })
                }));
        let show_live_tail =
            agent_state == krill_proto::control::AgentState::Working || has_sending_pending;
        // A turn asking for approval or an answer is still open, so it must not fold as done.
        let waits_on_user = !show_live_tail
            && matches!(
                agent_state,
                krill_proto::control::AgentState::Waiting
                    | krill_proto::control::AgentState::Blocked
            );
        let stop_cooling_down = self.is_chat_stop_cooldown(&key, cx);
        let fold_live = (show_live_tail || waits_on_user) && !has_unmerged_new_turn;
        let (is_screen_heuristic_done, is_explicit_hook_done) = self
            .sidebar
            .read(cx)
            .session_on(&key.0, key.1)
            .map_or((false, false), |s| {
                let is_done = s.status.state == krill_proto::control::AgentState::Done;
                (
                    is_done && s.status.source == Some(krill_proto::control::Source::Screen),
                    is_done && s.status.source == Some(krill_proto::control::Source::Hook),
                )
            });
        // P0-2: Hold `fold.live == true` briefly across transient `Working -> Done` blips
        // (screen-heuristic dips or settled-turn flickers) without delaying explicit hook
        // completions, Stops, exits, or newly submitted turns.
        let allow_fold_hysteresis = agent_state == krill_proto::control::AgentState::Done
            && !has_unmerged_new_turn
            && !stop_cooling_down
            && !is_explicit_hook_done
            && (is_screen_heuristic_done || (last_turn_settled && !detailed));
        let now = std::time::Instant::now();
        let (fold_changed, wake_after) =
            self.chat.logs.get_mut(&key).map_or((false, None), |log| {
                let (changed, wake_after) = log.set_turn_fold_with_hysteresis(
                    fold_live,
                    !detailed,
                    allow_fold_hysteresis,
                    now,
                );
                log.sync_timing(agent_state, now);
                (changed, wake_after)
            });
        if let Some(delay) = wake_after {
            if !self.chat.fold_live_grace_timers.contains_key(&key) {
                let grace_key = key.clone();
                let timer = cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(delay).await;
                    this.update(cx, |this, cx| {
                        this.chat.fold_live_grace_timers.remove(&grace_key);
                        if let Some(log) = this.chat.logs.get_mut(&grace_key) {
                            log.expire_fold_live_grace();
                        }
                        cx.notify();
                    })
                    .ok();
                });
                self.chat.fold_live_grace_timers.insert(key.clone(), timer);
            }
        } else {
            self.chat.fold_live_grace_timers.remove(&key);
        }
        if fold_changed {
            self.recompute_chat_find(&key);
        }

        let (bound, layout_revision, epoch, binding_epoch, display_feed) =
            match self.chat.logs.get_mut(&key) {
                Some(log) => (
                    log.bound,
                    log.layout_revision,
                    log.epoch,
                    log.binding_epoch,
                    log.display_feed(),
                ),
                None => (false, 0, 0, 0, work_run::DisplayFeed::empty()),
            };
        let live_turn_bar = display_feed
            .rows()
            .iter()
            .rev()
            .find(|row| row.is_live_turn_bar());
        let has_live_turn_bar = live_turn_bar.is_some();
        let live_started_at = match live_turn_bar {
            Some(work_run::DisplayRow::TurnBar {
                started_at_secs, ..
            }) => *started_at_secs,
            _ => None,
        };

        for answer_key in display_feed.question_other_keys() {
            self.ensure_question_other_input(&key, answer_key, window, cx);
        }
        if let Some(prompt) = self
            .bot_chat_state(&key)
            .and_then(|st| st.pending_prompt.clone())
            && Self::structured_prompt_is_question(&prompt)
        {
            self.ensure_structured_prompt_input(
                &key,
                &prompt.request_id,
                !prompt.options.is_empty(),
                window,
                cx,
            );
        }

        let pending_slice = self
            .chat
            .pending_prompts
            .get(&key)
            .map_or(&[][..], Vec::as_slice);
        // CHAT-3: Only pending prompts that initiate an unmerged new turn (when no live `TurnBar`
        // is in `display_feed`) appear before the live turn header; all queued follow-ups and
        // `ReviewRequired` cards appear below the active turn.
        let mut pre_activity = Vec::new();
        let mut post_activity = Vec::new();
        for item in pending_slice {
            let belongs_before_activity = !has_live_turn_bar
                && (self.opens_turn(&key, item)
                    || (has_unmerged_new_turn
                        && item.status == super::PendingStatus::Queued
                        && item.origin_item >= log_end_abs));
            if belongs_before_activity {
                pre_activity.push(item.clone());
            } else {
                post_activity.push(item.clone());
            }
        }
        let mut live_stream = work_run::LiveStream::default();
        let streaming_preview: Option<Arc<StreamingPreview>> = self
            .bot_chat_state(&key)
            .filter(|st| st.working)
            .and_then(|st| {
                let items = self
                    .chat
                    .logs
                    .get(&key)
                    .map_or(&[][..], |log| log.items.as_slice());
                let text = work_run::uncommitted_stream(
                    &st.streaming_text,
                    items,
                    ChatItemKind::Assistant,
                );
                live_stream = work_run::LiveStream {
                    replying: !text.is_empty(),
                    thinking: !work_run::uncommitted_stream(
                        &st.streaming_reasoning,
                        items,
                        ChatItemKind::Reasoning,
                    )
                    .is_empty(),
                };
                let has_thoughts = !st.streaming_reasoning.trim().is_empty()
                    || work_run::has_reasoning_translation(
                        st.streaming_reasoning_translated.as_deref(),
                    );
                (has_thoughts || !text.is_empty()).then(|| {
                    Arc::new(StreamingPreview {
                        reasoning: st.streaming_reasoning.clone(),
                        reasoning_translated: st.streaming_reasoning_translated.clone(),
                        text: text.to_owned(),
                    })
                })
            });
        let live_turn = (show_live_tail || has_live_turn_bar).then(|| LiveTurn {
            elapsed: (!waits_on_user).then(|| {
                work_run::format_turn_duration(self.live_turn_elapsed_secs(
                    &key,
                    live_started_at,
                    cx,
                ))
            }),
            // Until the transcript has the prompt, its last rows belong to the turn before.
            phase: if waits_on_user || (has_unmerged_new_turn && !stop_cooling_down) {
                None
            } else {
                work_run::live_phase(&display_feed, live_stream, detailed, stop_cooling_down)
            },
        });
        // The header sits under its prompt. Before the prompt lands it follows the pending card.
        let live_header_in_tail = live_turn.is_some() && !has_live_turn_bar;
        let pre_activity_cards: Arc<[super::PendingChatPrompt]> = Arc::from(pre_activity);
        let post_activity_cards: Arc<[super::PendingChatPrompt]> = Arc::from(post_activity);
        let pending_len = pre_activity_cards.len() + post_activity_cards.len();
        // A prompt sent after a pause has the time above it at once, as the transcript will.
        let prompt_time = pre_activity_cards
            .first()
            .map(|prompt| prompt.submitted_at_ms)
            .filter(|at_ms| display_feed.pauses_before(*at_ms));
        let decision = self.chat_decision(&key);
        let feed_is_empty = display_feed.is_empty()
            && pending_len == 0
            && streaming_preview.is_none()
            && decision.is_none();
        let show_minimap = !feed_is_empty && display_feed.user_turns().len() >= 4;
        // P0-3: Top header bar sits ABOVE `feed`, so `feed` needs no overlaid `pt(48.)`.
        // A-01: Reserve right padding for `chat-turn-minimap` when visible so it never overlaps
        // user bubbles or long assistant lines.
        let mut feed = div()
            .id(SharedString::from(format!(
                "desktop-chat-feed-{}",
                pane.get()
            )))
            .debug_selector(|| "desktop-chat-feed".into())
            .relative()
            .w_full()
            .min_w_0()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .p_3()
            .when(show_minimap, |d| d.pr(gpui::px(36.)))
            .flex()
            .flex_col()
            .gap_2()
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener({
                    let sel_key = key.clone();
                    move |_, e: &gpui::MouseUpEvent, window, cx| {
                        let sel_key = sel_key.clone();
                        let pos = e.position;
                        let weak = cx.weak_entity();
                        window.defer(cx, move |window, cx| {
                            weak.update(cx, |this, cx| {
                                this.sync_chat_selection_quote(&sel_key, Some(pos), window, cx);
                            })
                            .ok();
                        });
                    }
                }),
            );
        let tail_len = pending_len
            + usize::from(live_header_in_tail)
            + usize::from(streaming_preview.is_some())
            + usize::from(decision.is_some());
        let tail_rev = {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            pre_activity_cards.len().hash(&mut hasher);
            prompt_time.hash(&mut hasher);
            for item in pending_slice {
                item.id.hash(&mut hasher);
                item.status.hash(&mut hasher);
                let copied = self
                    .chat
                    .copied_pending
                    .as_ref()
                    .is_some_and(|(ck, cid, _)| *ck == key && *cid == item.id);
                copied.hash(&mut hasher);
            }
            live_header_in_tail.hash(&mut hasher);
            self.chat
                .is_showing_original_thinking_live(&key)
                .hash(&mut hasher);
            self.chat
                .is_streaming_reasoning_expanded(&key)
                .hash(&mut hasher);
            if let Some(stream) = streaming_preview.as_ref() {
                stream.reasoning.hash(&mut hasher);
                stream.reasoning_translated.hash(&mut hasher);
                stream.text.hash(&mut hasher);
            }
            if let Some((asked, more)) = &decision {
                (asked, more, self.decision_draft(&key, asked)).hash(&mut hasher);
            }
            hasher.finish()
        };

        let first_setup = !bound
            && agent_state == krill_proto::control::AgentState::Working
            && self.chat_bot(&key).is_some();
        let persona = self.chat_bot(&key).map(|bot| {
            let avatar = self.bot_avatar(bot, 56., ui::RADIUS_XL, palette);
            let name = [("name", bot.name.as_str())];
            // Orca `BotHomeChat` / `BotFirstScreen`: avatar + bot name only (no greeting suffix)
            // + SOUL.md first paragraph in muted_foreground.
            let subtitle = self
                .chat
                .bot_souls
                .get(&(host.clone(), bot.id.clone()))
                .cloned()
                .unwrap_or_else(|| ctext::BOT_EMPTY_SUBTITLE.format(&name));
            let agent_label = super::composer::agent_display_name(
                krill_proto::agent::canonical_id(&bot.agent_id),
            );
            (avatar, bot.name.clone(), subtitle, agent_label)
        });
        let no_agent = persona.is_none() && self.is_chat_without_agent(&key, cx);
        let available_providers = if no_agent {
            self.available_chat_providers(&key.0, cx)
        } else {
            Vec::new()
        };
        let mut live_header_off_screen = false;
        if feed_is_empty {
            feed = feed.child(
                div()
                    .id(SharedString::from(format!("chat-empty-{}", pane.get())))
                    .debug_selector(|| "chat-empty".into())
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            if this.layout.focused() != Some(pane) {
                                this.change(false, cx, |l| l.focus(pane));
                                this.files.refocus = false;
                            }
                            if let Some(chat_key) = this.chat_key(pane) {
                                let input = this.ensure_chat_input(chat_key, window, cx);
                                input.update(cx, |state, cx| state.focus(window, cx));
                            }
                            cx.stop_propagation();
                        }),
                    )
                    .flex_1()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .items_center()
                    .gap_3()
                    .p_6()
                    .map(|empty| match persona {
                        // Orca `BotHomeChat` / `BotFirstScreen` / `BotHowToAsk`: 56px avatar,
                        // bot name only, SOUL.md first paragraph, and optional first-run steps.
                        Some((avatar, title, subtitle, agent_label)) => empty
                            .child(avatar)
                            .child(
                                div()
                                    .debug_selector(|| "chat-bot-empty-name".into())
                                    .text_align(gpui::TextAlign::Center)
                                    .text_size(ui::TEXT_XL)
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(palette.foreground)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .max_w(gpui::px(384.))
                                    .text_align(gpui::TextAlign::Center)
                                    .text_size(ui::TEXT_SM)
                                    .text_color(muted_fg)
                                    .child(if first_setup {
                                        ctext::BOT_FIRST_SUBTITLE
                                            .format(&[("agent", agent_label.as_str())])
                                    } else {
                                        subtitle
                                    }),
                            )
                            .when(first_setup, |d| {
                                d.child(Self::render_bot_first_screen_steps(
                                    pane,
                                    &agent_label,
                                    palette,
                                    cx,
                                ))
                            })
                            .when(!first_setup, |d| {
                                d.child(
                                    div()
                                        .debug_selector(|| "chat-bot-how-to-ask".into())
                                        .mt_1()
                                        .max_w(gpui::px(384.))
                                        .rounded(ui::RADIUS_MD)
                                        .border_1()
                                        .border_color(border)
                                        .bg(palette.muted.opacity(0.35))
                                        .px_3()
                                        .py_2()
                                        .text_align(gpui::TextAlign::Center)
                                        .text_size(ui::TEXT_XS)
                                        .text_color(muted_fg)
                                        .child(ctext::BOT_HOW_TO_ASK_HINT.get()),
                                )
                            }),
                        None if no_agent => {
                            let has_providers = !available_providers.is_empty();
                            empty
                                .child(
                                    div()
                                        .size_10()
                                        .rounded_full()
                                        .bg(palette.accent)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(ui::icons::svg_icon(
                                            ui::icons::BOT_SVG,
                                            ui::ICON_LG,
                                            muted_fg,
                                        )),
                                )
                                .child(
                                    div()
                                        .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                                        .flex()
                                        .flex_col()
                                        .items_center()
                                        .gap_1()
                                        .child(
                                            div()
                                                .debug_selector(|| "chat-empty-no-agent".into())
                                                .text_align(gpui::TextAlign::Center)
                                                .text_size(ui::TEXT_LG)
                                                .font_weight(gpui::FontWeight::MEDIUM)
                                                .text_color(palette.foreground)
                                                .child(ctext::NO_AGENT_TITLE.get()),
                                        )
                                        .child(
                                            div()
                                                .text_align(gpui::TextAlign::Center)
                                                .text_size(ui::TEXT_SM)
                                                .text_color(muted_fg)
                                                .child(if has_providers {
                                                    ctext::NO_AGENT_SUBTITLE.get()
                                                } else {
                                                    ctext::NO_AGENT_NONE_INSTALLED.get()
                                                }),
                                        ),
                                )
                                .when(has_providers, |d| {
                                    d.child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "chat-empty-providers-{}",
                                                pane.get()
                                            )))
                                            .debug_selector(|| "chat-empty-providers".into())
                                            .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                                            .flex()
                                            .flex_wrap()
                                            .items_center()
                                            .justify_center()
                                            .gap_2()
                                            .children(available_providers.into_iter().map(
                                                |(prov_id, prov_name)| {
                                                    let selector_id = prov_id.clone();
                                                    let click_id = prov_id.clone();
                                                    let hover_bg = palette.accent;
                                                    let hover_fg = palette.accent_foreground;
                                                    div()
                                                        .id(SharedString::from(format!(
                                                            "chat-empty-provider-{prov_id}-{}",
                                                            pane.get()
                                                        )))
                                                        .debug_selector(move || {
                                                            format!(
                                                                "chat-empty-provider-{selector_id}"
                                                            )
                                                        })
                                                        .role(gpui::Role::Button)
                                                        .tab_index(0)
                                                        .aria_label(prov_name.clone())
                                                        .cursor_pointer()
                                                        .h(gpui::px(32.))
                                                        .px_3()
                                                        .rounded(ui::RADIUS_MD)
                                                        .border_1()
                                                        .border_color(border)
                                                        .bg(palette.secondary)
                                                        .text_color(palette.secondary_foreground)
                                                        .hover(move |s| {
                                                            s.bg(hover_bg).text_color(hover_fg)
                                                        })
                                                        .flex()
                                                        .items_center()
                                                        .gap_2()
                                                        .text_size(ui::TEXT_SM)
                                                        .font_weight(gpui::FontWeight::MEDIUM)
                                                        .on_mouse_down(
                                                            gpui::MouseButton::Left,
                                                            |_, _, cx| cx.stop_propagation(),
                                                        )
                                                        .on_click(cx.listener(
                                                            move |this, _, window, cx| {
                                                                cx.stop_propagation();
                                                                this.launch_chat_provider_in_pane(
                                                                    pane,
                                                                    &click_id,
                                                                    None,
                                                                    Some(window.window_handle()),
                                                                    cx,
                                                                );
                                                            },
                                                        ))
                                                        .child(ui::icons::agent_brand_icon(
                                                            &prov_id,
                                                            ui::ICON_MD,
                                                            palette.secondary_foreground,
                                                        ))
                                                        .child(prov_name)
                                                },
                                            )),
                                    )
                                    .child(
                                        ui::secondary(
                                            SharedString::from(format!(
                                                "chat-empty-switch-terminal-{}",
                                                pane.get()
                                            )),
                                            ctext::SWITCH_TO_TERMINAL.get(),
                                        )
                                        .small()
                                        .debug_selector(|| "chat-empty-switch-terminal".into())
                                        .icon(IconName::SquareTerminal)
                                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                cx.stop_propagation();
                                                if this.layout.focused() != Some(pane) {
                                                    this.change(false, cx, |l| l.focus(pane));
                                                }
                                                this.switch_pane_to_terminal(pane, window, cx);
                                            }),
                                        ),
                                    )
                                })
                        }
                        None => empty
                            .child(
                                div()
                                    .size(gpui::px(48.))
                                    .rounded_full()
                                    .bg(palette.accent)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        gpui_component::Icon::new(IconName::MessageSquare)
                                            .with_size(ui::ICON_XL)
                                            .text_color(muted_fg),
                                    ),
                            )
                            .child(
                                div()
                                    .text_align(gpui::TextAlign::Center)
                                    .text_size(ui::TEXT_LG)
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(palette.foreground)
                                    .child(ctext::EMPTY_TITLE.get()),
                            )
                            .child(
                                div()
                                    .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                                    .text_align(gpui::TextAlign::Center)
                                    .text_size(ui::TEXT_SM)
                                    .text_color(muted_fg)
                                    .child(if bound {
                                        ctext::EMPTY_BOUND.get()
                                    } else {
                                        ctext::EMPTY_UNBOUND.get()
                                    }),
                            ),
                    }),
            );
        } else {
            let at_history_cap = self.chat.logs.get(&key).is_some_and(|log| {
                log.items.len() >= super::MAX_CHAT_KEPT && log.earlier.is_some()
            });
            if at_history_cap {
                feed = feed.child(
                    div()
                        .id(SharedString::from(format!(
                            "chat-history-cap-{}",
                            pane.get()
                        )))
                        .debug_selector(|| "chat-history-cap".into())
                        .w_full()
                        .flex_none()
                        .py_1()
                        .px_3()
                        .flex()
                        .justify_center()
                        .child(
                            div().text_size(ui::TEXT_XS).text_color(muted_fg).child(
                                ctext::EARLIER_HISTORY_CAP
                                    .get()
                                    .replace("{n}", &super::MAX_CHAT_KEPT.to_string()),
                            ),
                        ),
                );
            }
            let base_index = self.chat.logs.get(&key).map_or(0, |log| log.base_index);
            let owner = cx.weak_entity();
            let list = self.chat.lists.entry((pane, session)).or_insert_with(|| {
                ChatList::new(
                    host,
                    session,
                    &display_feed,
                    tail_len,
                    tail_rev,
                    layout_revision,
                    epoch,
                    binding_epoch,
                    owner,
                )
            });
            let list_state = list.sync(
                &display_feed,
                tail_len,
                tail_rev,
                layout_revision,
                epoch,
                binding_epoch,
            );
            if let Some(log) = self.chat.logs.get_mut(&key)
                && !log.dirty_layout_rows.is_empty()
            {
                let dirty = std::mem::take(&mut log.dirty_layout_rows);
                list.remeasure_dirty_rows(&display_feed, &dirty);
            }
            list.set_base_index(base_index);
            let live_header = std::rc::Rc::clone(&list.live_header);
            if live_turn.is_none() {
                live_header.off_screen.set(false);
            }
            live_header_off_screen = live_header.off_screen.get();
            self.trigger_load_earlier_if_near_top(pane, &key, cx);
            let owner = cx.weak_entity();
            let rows = Arc::clone(&display_feed);
            let pre_rows = Arc::clone(&pre_activity_cards);
            let post_rows = Arc::clone(&post_activity_cards);
            let row_count = rows.own_len();
            let list_state_for_rows = list_state.clone();
            let pending_key = key.clone();
            let live_rows = live_turn.clone().map(|turn| LiveRows {
                turn,
                header: std::rc::Rc::clone(&live_header),
                thoughts: streaming_preview.clone(),
            });
            let streaming_for_rows = streaming_preview.clone();
            feed = feed.child(
                gpui::list(list_state.clone(), move |row_ix, _, cx| {
                    if row_ix >= rows.len() {
                        let tail_ix = row_ix - rows.len();
                        if let Some(pending_item) = pre_rows.get(tail_ix) {
                            let key_for_row = pending_key.clone();
                            let begins_at = prompt_time.filter(|_| tail_ix == 0);
                            return owner
                                .update(cx, |this, cx| {
                                    let time = begins_at.map(|at| this.render_time_divider(at, cx));
                                    let card = this.render_pending_chat_card(
                                        key_for_row,
                                        pane,
                                        pending_item,
                                        cx,
                                    );
                                    div().w_full().children(time).child(card).into_any_element()
                                })
                                .unwrap_or_else(|_| div().into_any_element());
                        }
                        let after_pre = tail_ix - pre_rows.len();
                        if live_header_in_tail
                            && after_pre == 0
                            && let Some(live) = live_rows.as_ref()
                        {
                            return owner
                                .update(cx, |this, cx| {
                                    this.render_live_turn_header(pane, &pending_key, None, live, cx)
                                })
                                .unwrap_or_else(|_| div().into_any_element());
                        }
                        let after_header =
                            after_pre.saturating_sub(usize::from(live_header_in_tail));
                        let has_stream = streaming_for_rows.is_some();
                        if after_header == 0
                            && let Some(stream) = streaming_for_rows.as_ref()
                        {
                            let key_for_row = pending_key.clone();
                            return owner
                                .update(cx, |this, cx| {
                                    this.render_streaming_preview_row(
                                        pane,
                                        &key_for_row,
                                        stream,
                                        cx,
                                    )
                                })
                                .unwrap_or_else(|_| div().into_any_element());
                        }
                        let post_ix = after_header.saturating_sub(usize::from(has_stream));
                        if let Some(pending_item) = post_rows.get(post_ix) {
                            let key_for_row = pending_key.clone();
                            return owner
                                .update(cx, |this, cx| {
                                    this.render_pending_chat_card(
                                        key_for_row,
                                        pane,
                                        pending_item,
                                        cx,
                                    )
                                })
                                .unwrap_or_else(|_| div().into_any_element());
                        }
                        // What waits on the owner comes last, right above where they type.
                        if post_ix == post_rows.len()
                            && let Some((asked, more)) = &decision
                        {
                            return owner
                                .update(cx, |this, cx| {
                                    this.render_decision_card(pane, &pending_key, asked, *more, cx)
                                })
                                .unwrap_or_else(|_| div().into_any_element());
                        }
                        return div().into_any_element();
                    }
                    let Some(row) = rows.get(row_ix) else {
                        return div().into_any_element();
                    };
                    let joins_activity_below = rows
                        .get(row_ix + 1)
                        .is_some_and(|next| next.activity_edges().0);
                    owner
                        .update(cx, |this, cx| {
                            this.render_display_row(
                                pane,
                                session,
                                row,
                                row_ix,
                                row_count,
                                has_unmerged_new_turn,
                                joins_activity_below,
                                &list_state_for_rows,
                                agent_state,
                                live_rows.as_ref(),
                                cx,
                            )
                        })
                        .unwrap_or_else(|_| div().into_any_element())
                })
                .size_full(),
            );
            if live_turn.is_some() {
                let list_state = list_state.clone();
                let shell = cx.entity_id();
                feed = feed.child(
                    gpui::canvas(
                        move |_, _, cx| {
                            let viewport = list_state.viewport_bounds();
                            let off_screen = !live_header
                                .painted
                                .take()
                                .is_some_and(|header| viewport.contains(&header.center()));
                            if live_header.off_screen.replace(off_screen) != off_screen {
                                // A notify inside a draw schedules no frame.
                                cx.defer(move |cx| cx.notify(shell));
                            }
                        },
                        |_, (), _, _| {},
                    )
                    .absolute(),
                );
            }
            // Vertical turn minimap rail when there are >= 4 user turns (precomputed on DisplayFeed).
            let user_turns = display_feed.user_turns();
            if user_turns.len() >= 4 {
                // Orca `NativeChatMessageRail` (`#47553`): light the sampled turn pip whose row is
                // at or immediately above the viewport top so >16-turn chats always highlight a pip.
                let scroll_top_row = list_state.logical_scroll_top().item_ix;
                let sampled = super::sampled_minimap_turns(user_turns);
                let active_turn_num =
                    super::active_minimap_turn_for_scroll(user_turns, scroll_top_row);
                let roomy = sampled.len() <= 10;
                feed = feed.child(
                    div()
                        .absolute()
                        .right_2()
                        .top_4()
                        .bottom_4()
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "chat-turn-minimap-{}",
                                    pane.get()
                                )))
                                .debug_selector(|| "chat-turn-minimap".into())
                                .w_6()
                                .flex()
                                .flex_col()
                                .items_center()
                                .opacity(0.45)
                                .hover(|s| s.opacity(1.0))
                                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .children(sampled.into_iter().map(
                                    |(turn_num, row_ix, preview)| {
                                        let jump_list = list_state.clone();
                                        let turn_label = ctext::MINIMAP_TURN
                                            .get()
                                            .replace("{n}", &turn_num.to_string());
                                        let tip = if preview.is_empty() {
                                            turn_label
                                        } else {
                                            format!("{turn_label}: {preview}")
                                        };
                                        let id =
                                            format!("chat-minimap-turn-{}-{turn_num}", pane.get());
                                        let lit = active_turn_num == Some(turn_num);
                                        // Contiguous vertical padding (no gap) so the pointer never
                                        // falls between two ticks (`NativeChatMessageRail.tsx`).
                                        div()
                                            .id(SharedString::from(id.clone()))
                                            .debug_selector(move || {
                                                format!("chat-minimap-turn-{turn_num}")
                                            })
                                            .w_full()
                                            .when(roomy, gpui::Styled::py_1)
                                            .when(!roomy, gpui::Styled::py_0p5)
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .tooltip(move |window, cx| {
                                                ui::tooltip_view(
                                                    id.clone(),
                                                    tip.clone(),
                                                    window,
                                                    cx,
                                                )
                                            })
                                            .on_click(cx.listener(move |_, _, _, cx| {
                                                jump_list.scroll_to(gpui::ListOffset {
                                                    item_ix: row_ix,
                                                    offset_in_item: gpui::px(0.),
                                                });
                                                cx.notify();
                                            }))
                                            .child(
                                                div()
                                                    .h(gpui::px(3.))
                                                    .rounded_full()
                                                    .when(lit, |b| b.w_5().bg(palette.foreground))
                                                    .when(!lit, |b| {
                                                        b.w_3().bg(palette.foreground.opacity(0.5))
                                                    }),
                                            )
                                    },
                                )),
                        ),
                );
            }

            // Floating affordance occupies no feed space, so it cannot move the composer.
            if !list_state.is_following_tail() {
                feed = feed.child(
                    div()
                        .absolute()
                        .bottom_3()
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .rounded_full()
                                .border_1()
                                .border_color(border)
                                .bg(palette.popover)
                                .shadow_lg()
                                .child({
                                    let jump_key = key.clone();
                                    Button::new(SharedString::from(format!(
                                        "chat-jump-latest-{}",
                                        pane.get()
                                    )))
                                    .debug_selector(|| "chat-jump-latest".into())
                                    .label(ctext::JUMP_LATEST.get())
                                    .icon(IconName::ArrowDown)
                                    .rounded_full()
                                    .small()
                                    .ghost()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.mark_chat_read(&jump_key);
                                        list_state.set_follow_mode(gpui::FollowMode::Tail);
                                        cx.notify();
                                    }))
                                }),
                        ),
                );
            }
        }

        // Orca `#47164`: when an active permission card appears and the composer isn't already
        // focused with user typing, focus the permission card once so Enter picks its default answer.
        // CHAT-9: Never steal focus from modals, composer popovers, sidebar/bot-panel inputs, or
        // any non-shell focused element.
        let focus_is_idle_or_shell = window.focused(cx).is_none() || self.focus.is_focused(window);
        if self.layout.focused() == Some(pane)
            && focus_is_idle_or_shell
            && !self.has_blocking_overlay()
            && !self.chat.composer_popover.contains_key(&key)
            && !self.chat.quick_menu.contains(&key)
            && !self.chat.permission_picker.contains(&key)
            && !self.chat.agy_auth_picker.contains(&key)
            && !self.chat.resume_search.contains_key(&key)
            && !gpui::Focusable::focus_handle(input_state.read(cx), cx).is_focused(window)
            && input_state.read(cx).value().trim().is_empty()
            && !self.chat.finds.contains_key(&key)
        {
            for row in display_feed.rows().iter().rev() {
                if let work_run::DisplayRow::Item { abs_idx, item } = row
                    && item.kind == ChatItemKind::Permission
                {
                    let req = self.chat_request_identity(pane, session, *abs_idx, item);
                    if self.chat_request_is_current(&req, cx) {
                        let focus_key = (key.clone(), req.key.clone());
                        if self.chat.approval_auto_focused.insert(focus_key.clone()) {
                            let handle = self
                                .chat
                                .approval_focus
                                .entry(focus_key)
                                .or_insert_with(|| cx.focus_handle())
                                .clone();
                            window.focus(&handle, cx);
                        }
                    }
                    break;
                }
            }
        }

        // Orca's `BotServerOutageCard` stands where the composer was while its server is down.
        self.sync_chat_image_tokens(&key, &input_state, window, cx);
        self.sync_side_chat_pill(&key, window, cx);
        self.ensure_agy_version(cx);
        let composer = match self.render_bot_outage_card(pane, &key, cx) {
            Some(card) => card,
            None => self.render_chat_composer(pane, key.clone(), &input_state, window, cx),
        };
        let paused_banner = self.render_bot_paused_banner(pane, &key, cx);
        let exited_banner = self.render_bot_exited_banner(pane, &key, cx);
        let has_active_permission = display_feed.rows().iter().rev().any(|row| {
            matches!(
                row,
                work_run::DisplayRow::Item { item, .. } if item.kind == ChatItemKind::Permission
            )
        });
        let auth_required_banner =
            self.render_auth_required_banner(pane, &key, agent_state, has_active_permission, cx);
        let worker_auto_close_banner = self.render_worker_auto_close_banner(pane, &key, cx);
        let resume_toast = self.render_resume_toast(pane, &key, cx);
        let home_banner = self.render_bot_home_banner(pane, &key, agent_state, cx);

        // Orca #47157: floating `Add to chat` pill when text is selected in chat replies.
        let selection_quote_btn = if self.layout.focused() == Some(pane)
            && !self.chat_pane_has_focus(pane, window, cx)
            && !self.chat_find_is_open(cx)
        {
            let live_selected = gpui_component::TextSelection::selected_text(window, cx);
            let active_text = if live_selected.trim().is_empty() {
                self.chat.selection_quote_dismissed = None;
                self.chat
                    .selection_quote
                    .as_ref()
                    .filter(|sq| sq.key == key && !sq.text.trim().is_empty())
                    .map(|sq| sq.text.clone())
            } else if self.chat.selection_quote_dismissed.as_deref() == Some(live_selected.as_str())
            {
                None
            } else {
                Some(live_selected)
            };
            active_text.map(|selected| {
                super::selection_quote::render_add_to_chat_floating_button(
                    pane,
                    key.clone(),
                    selected,
                    cx,
                )
            })
        } else {
            None
        };
        if let Some(btn) = selection_quote_btn {
            feed = feed.child(btn);
        }

        // The live turn's status line, docked above the composer while its header in the feed is
        // out of view. An empty feed has no header; a new bot's setup card stands in for both, and
        // a turn waiting on the user has its question docked there already.
        let turn_status_line = live_turn
            .as_ref()
            .filter(|live| live.elapsed.is_some())
            .filter(|_| live_header_off_screen || (feed_is_empty && !first_setup))
            .map(|live| {
                div()
                    .id(SharedString::from(format!(
                        "chat-turn-status-{}",
                        pane.get()
                    )))
                    .debug_selector(|| "chat-turn-status".into())
                    .flex_none()
                    .w_full()
                    .min_w_0()
                    .px_3()
                    .pt_1()
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .text_size(ui::TEXT_XS)
                            .child(ui::status::working_spinner(
                                12.,
                                palette.foreground.opacity(0.72),
                            ))
                            .child(live.label(palette)),
                    )
            });

        let is_split = self.layout.visible().len() > 1;
        let focused = self.layout.focused() == Some(pane);
        let chat_bot_id = self.chat_bot(&key).map(|b| b.id.clone());
        let outline = show_minimap
            .then(|| Self::question_outline_button(pane, &key, &display_feed, epoch, muted_fg, cx));
        let mode_key = key.clone();
        let mode_label = if detailed {
            ctext::SHOW_SIMPLE_MODE.get()
        } else {
            ctext::SHOW_DETAILS_MODE.get()
        };
        let mode = Button::new(("chat-mode", pane.get()))
            .debug_selector(|| "chat-detail-mode".into())
            .icon(IconName::ListFilter)
            .tooltip(mode_label)
            .accessibility_label(mode_label)
            .toggled(detailed)
            .ghost()
            .small()
            .text_color(muted_fg)
            .on_click(cx.listener(move |this, _, _, cx| {
                let log = this.chat.logs.entry(mode_key.clone()).or_default();
                log.detailed_view = !log.detailed_view;
                log.more_actions = None;
                log.bump_layout_revision();
                cx.notify();
            }));
        let can_close_pane = is_split && !self.is_bot_home_pane(pane);
        let top_controls = match chat_bot_id {
            Some(bot_id) => {
                // Must-Fix #4: drive header task counts from the authoritative sidebar summary
                // (`SidebarBot::items_open` / `items_need_you`) so counts stay accurate before the
                // drawer opens and for remote bots.
                let (open_items_count, needs_you_count) = self.chat_bot(&key).map_or((0, 0), |b| {
                    (b.items_open.max(b.items_need_you), b.items_need_you)
                });
                let drawer_open = !self.panel_collapsed
                    && self.layout.focused() == Some(pane)
                    && self.bot_ui.panel.tab == super::super::bot_panel::BotPanelTab::Home
                    && self.bot_ui.panel.settings.is_none();
                let compact_top_controls = window.viewport_size().width <= gpui::px(460.)
                    || self
                        .chat
                        .pane_widths
                        .get(&pane)
                        .is_some_and(|w| *w <= gpui::px(460.));
                Self::render_bot_chat_top_controls(
                    pane,
                    bot_id,
                    can_close_pane,
                    BotHeaderTasks {
                        open: open_items_count,
                        needs_you: needs_you_count,
                        drawer_open,
                        compact: compact_top_controls,
                    },
                    palette,
                    cx,
                )
            }
            None => {
                Self::render_standard_chat_top_controls(pane, can_close_pane, focused, palette, cx)
            }
        };

        let mission_strip = self.render_mission_strip(pane, &key, cx);
        // Below the header, and below the strip while there is one.
        let find_top = gpui::px(if mission_strip.is_some() { 76. } else { 48. });
        let find_bar = self.chat.finds.get(&key).map(|find| {
            let find_key = key.clone();
            let count_text = if find.query.trim().is_empty() {
                String::new()
            } else if find.matches.is_empty() {
                ctext::FIND_NO_MATCH.get().to_owned()
            } else {
                ctext::FIND_COUNT
                    .get()
                    .replace("{cur}", &(find.active + 1).to_string())
                    .replace("{total}", &find.matches.len().to_string())
            };
            let has_matches = !find.matches.is_empty();
            let prev_key = key.clone();
            let next_key = key.clone();
            let close_key = key.clone();
            div()
                .id(SharedString::from(format!("chat-find-bar-{}", pane.get())))
                .debug_selector(|| "chat-find-bar".into())
                .key_context(krill_app_core::search::CONTEXT)
                .occlude()
                .absolute()
                .top(find_top)
                .right_3()
                .w(gpui::px(320.))
                .max_w(gpui::relative(0.9))
                .p_1()
                .rounded(ui::RADIUS_MD)
                .border_1()
                .border_color(border)
                .bg(palette.popover)
                .shadow_lg()
                .flex()
                .items_center()
                .gap_1()
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .capture_action(cx.listener({
                    let key = find_key.clone();
                    let find_input = find.input.clone();
                    move |this, action: &gpui_component::input::Enter, window, cx| {
                        if action.secondary
                            || krill_app_core::jump::entity_input_is_composing(
                                &find_input,
                                window,
                                cx,
                            )
                        {
                            return;
                        }
                        let dir = if action.shift || window.modifiers().shift {
                            krill_proto::search::Direction::Previous
                        } else {
                            krill_proto::search::Direction::Next
                        };
                        cx.stop_propagation();
                        this.step_chat_find_for_key(&key, dir, cx);
                    }
                }))
                .capture_action(cx.listener({
                    let key = find_key.clone();
                    let find_input = find.input.clone();
                    move |this, _: &gpui_component::input::Escape, window, cx| {
                        if krill_app_core::jump::entity_input_is_composing(&find_input, window, cx)
                        {
                            return;
                        }
                        window.prevent_default();
                        cx.stop_propagation();
                        this.close_chat_find(&key, window, cx);
                    }
                }))
                .on_key_down(cx.listener({
                    let key = find_key.clone();
                    let find_input = find.input.clone();
                    move |this, e: &gpui::KeyDownEvent, window, cx| {
                        if e.keystroke.key == "escape"
                            && !e.keystroke.modifiers.modified()
                            && !window.default_prevented()
                        {
                            if krill_app_core::jump::entity_input_is_composing(
                                &find_input,
                                window,
                                cx,
                            ) {
                                cx.stop_propagation();
                                return;
                            }
                            window.prevent_default();
                            cx.stop_propagation();
                            this.close_chat_find(&key, window, cx);
                        }
                    }
                }))
                .child({
                    // CHAT-17: Keep Chat Find placeholder in sync across live language switches.
                    krill_app_core::i18n::sync_input_placeholder(
                        &find.input,
                        ctext::FIND_PLACEHOLDER.get(),
                        window,
                        cx,
                    );
                    let is_primary_pane = self.is_primary_chat_pane_for_key(pane, &find_key, cx);
                    div().flex_1().min_w_0().child(if is_primary_pane {
                        gpui_component::input::Input::new(&find.input).into_any_element()
                    } else {
                        let query_text = find.query.clone();
                        let query_empty = query_text.is_empty();
                        let slot_down = find.input.clone();
                        let slot_click = find.input.clone();
                        div()
                            .id(SharedString::from(format!(
                                "chat-find-input-slot-{}",
                                pane.get()
                            )))
                            .debug_selector(|| "chat-find-input-slot".into())
                            .role(gpui::Role::Button)
                            .w_full()
                            .min_w_0()
                            .h_7()
                            .px_2()
                            .rounded(ui::RADIUS_SM)
                            .border_1()
                            .border_color(border)
                            .bg(palette.background)
                            .flex()
                            .items_center()
                            .cursor_text()
                            .text_size(ui::TEXT_SM)
                            .text_color(if query_empty {
                                muted_fg
                            } else {
                                palette.foreground
                            })
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    this.focus_chat_pane_for_input(pane, cx);
                                    slot_down.update(cx, |state, cx| state.focus(window, cx));
                                    cx.notify();
                                    cx.stop_propagation();
                                }),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.focus_chat_pane_for_input(pane, cx);
                                slot_click.update(cx, |state, cx| state.focus(window, cx));
                                cx.notify();
                                cx.stop_propagation();
                            }))
                            .child(div().min_w_0().truncate().child(if query_empty {
                                SharedString::from(ctext::FIND_PLACEHOLDER.get())
                            } else {
                                SharedString::from(query_text)
                            }))
                            .into_any_element()
                    })
                })
                .child(
                    div()
                        .flex_none()
                        .px_1()
                        .font_family(ui::FONT_MONO)
                        .text_size(ui::TEXT_XS)
                        .text_color(muted_fg)
                        .child(count_text),
                )
                .child(
                    Button::new(SharedString::from(format!("chat-find-prev-{}", pane.get())))
                        .debug_selector(|| "chat-find-prev".into())
                        .icon(IconName::ChevronUp)
                        .tooltip(ctext::FIND_PREV.get())
                        .accessibility_label(ctext::FIND_PREV.get())
                        .ghost()
                        .xsmall()
                        .disabled(!has_matches)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.step_chat_find_for_key(
                                &prev_key,
                                krill_proto::search::Direction::Previous,
                                cx,
                            );
                        })),
                )
                .child(
                    Button::new(SharedString::from(format!("chat-find-next-{}", pane.get())))
                        .debug_selector(|| "chat-find-next".into())
                        .icon(IconName::ChevronDown)
                        .tooltip(ctext::FIND_NEXT.get())
                        .accessibility_label(ctext::FIND_NEXT.get())
                        .ghost()
                        .xsmall()
                        .disabled(!has_matches)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.step_chat_find_for_key(
                                &next_key,
                                krill_proto::search::Direction::Next,
                                cx,
                            );
                        })),
                )
                .child(
                    Button::new(SharedString::from(format!(
                        "chat-find-close-{}",
                        pane.get()
                    )))
                    .debug_selector(|| "chat-find-close".into())
                    .icon(IconName::Close)
                    .tooltip(ctext::FIND_CLOSE.get())
                    .accessibility_label(ctext::FIND_CLOSE.get())
                    .ghost()
                    .xsmall()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.close_chat_find(&close_key, window, cx);
                    })),
                )
        });

        let in_card = self.workspace_stage() == super::super::pane_frame::WorkspaceStage::CardStage;
        let overlay_weak = cx.weak_entity();
        let width_tracker = {
            let weak = cx.weak_entity();
            gpui::canvas(
                move |bounds, _, cx| {
                    let w = bounds.size.width;
                    weak.update(cx, |this, cx| {
                        let prev = this.chat.pane_widths.get(&pane).copied();
                        let crossed = prev.is_none_or(|p| {
                            (p <= gpui::px(360.)) != (w <= gpui::px(360.))
                                || (p <= gpui::px(460.)) != (w <= gpui::px(460.))
                        });
                        if prev != Some(w) {
                            this.chat.pane_widths.insert(pane, w);
                            if crossed {
                                // A notify while drawing schedules no frame, and the compact
                                // layout would wait for the next unrelated one.
                                let id = cx.entity_id();
                                cx.defer(move |cx| cx.notify(id));
                            }
                        }
                    })
                    .ok();
                },
                |_, (), _, _| {},
            )
            .absolute()
            .inset_0()
        };

        let is_single_bot_chat = self.is_single_bot_chat_focused() && self.is_bot_home_pane(pane);
        let top_header_left_pad = if is_single_bot_chat && self.sidebar_collapsed {
            Some(super::super::traffic_light_pad(window))
        } else {
            None
        };
        let header_sidebar_toggle = (is_single_bot_chat && self.sidebar_collapsed).then(|| {
            ui::button_with_tooltip(
                Button::new("toggle-sidebar")
                    .icon(IconName::PanelLeft)
                    .ghost()
                    .xsmall()
                    .toggled(false)
                    .debug_selector(|| "toggle-sidebar".into())
                    .on_click(cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_sidebar(cx);
                    })),
                "toggle-sidebar",
                krill_app_core::i18n::catalog::shell::TOGGLE_SIDEBAR.get(),
            )
        });
        let header_panel_toggle = is_single_bot_chat.then(|| {
            ui::button_with_tooltip(
                Button::new("toggle-panel")
                    .icon(IconName::PanelRight)
                    .ghost()
                    .xsmall()
                    .toggled(!self.panel_collapsed)
                    .debug_selector(|| "toggle-panel".into())
                    .on_click(cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_panel(cx);
                    })),
                "toggle-panel",
                krill_app_core::i18n::catalog::shell::TOGGLE_PANEL.get(),
            )
        });
        let inner = div()
            .id(SharedString::from(format!(
                "desktop-chat-overlay-surface-{}",
                pane.get()
            )))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |this, _, window, cx| {
                    if this.layout.focused() != Some(pane) {
                        this.change(false, cx, |l| l.focus(pane));
                        this.files.refocus = false;
                    }
                    if !this.chat_pane_has_focus(pane, window, cx) && !this.focus.is_focused(window)
                    {
                        window.focus(&this.focus, cx);
                    }
                }),
            )
            .on_drop(cx.listener({
                let drop_key = key.clone();
                move |this, paths: &gpui::ExternalPaths, window, cx| {
                    cx.stop_propagation();
                    if this.layout.focused() != Some(pane) {
                        this.change(true, cx, |l| l.focus(pane));
                    }
                    this.attach_dropped_paths_to_chat(&drop_key, paths, window, cx);
                }
            }))
            .on_key_down(cx.listener({
                let esc_key = key.clone();
                move |this, e: &gpui::KeyDownEvent, window, cx| {
                    if e.keystroke.key == "escape"
                        && !e.keystroke.modifiers.modified()
                        && !window.default_prevented()
                    {
                        if this.dismiss_chat_selection_quote(&esc_key, window, cx)
                            || this.dismiss_chat_reply_target(&esc_key, cx)
                        {
                            cx.stop_propagation();
                        } else if this.dismiss_open_composer_popover(&esc_key) {
                            cx.stop_propagation();
                            cx.notify();
                        } else if this.chat.finds.contains_key(&esc_key) {
                            this.close_chat_find(&esc_key, window, cx);
                            cx.stop_propagation();
                        } else if (this.effective_chat_agent_state(&esc_key, cx)
                            == krill_proto::control::AgentState::Working
                            || (this.bound_bot_id_for_chat(&esc_key, cx).is_some()
                                && this.bot_prompt_in_flight(&esc_key)))
                            && this.interrupt_chat_turn(&esc_key, cx)
                        {
                            cx.stop_propagation();
                        }
                    }
                }
            }))
            .context_menu(move |menu, _, cx| {
                super::super::terminal_menu::build_chat_overlay(menu, &overlay_weak, pane, cx)
            })
            .child(width_tracker)
            // Orca: paused banner, exited/auth banners, and temporary worker auto-close banner sit above the chat.
            .children(paused_banner)
            .children(exited_banner)
            .children(auth_required_banner)
            .children(worker_auto_close_banner)
            // P0-3: Dedicated fixed-height (40px) non-overlapping top header bar above the
            // scroll feed so `home_banner` and `top_controls` have 0px overlap at every
            // scroll position, split width, and theme.
            .child(
                div()
                    .id(SharedString::from(format!(
                        "chat-top-header-{}",
                        pane.get()
                    )))
                    .debug_selector(|| "chat-top-header".into())
                    .flex_none()
                    .w_full()
                    .h_10()
                    .when_some(top_header_left_pad, |d, pad| d.pl(pad).pr_3())
                    .when(top_header_left_pad.is_none(), gpui::Styled::px_3)
                    .when(is_single_bot_chat, |d| {
                        d.border_b_1()
                            .border_color(border)
                            .window_control_area(gpui::WindowControlArea::Drag)
                    })
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .gap_2()
                    // Both groups of buttons keep their width, so only the banner gives way.
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .items_center()
                            .gap_1()
                            .block_mouse_except_scroll()
                            .children(header_sidebar_toggle)
                            .child(mode)
                            .children(outline),
                    )
                    .children(home_banner)
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_0p5()
                            .block_mouse_except_scroll()
                            .child(top_controls)
                            .children(header_panel_toggle),
                    ),
            )
            .children(mission_strip)
            .child(feed)
            .children(find_bar)
            .children(self.render_chat_prompt_notices(pane, &key, cx))
            .children(resume_toast)
            .children(turn_status_line)
            .child(composer);

        Some(
            div()
                .id(SharedString::from(format!(
                    "desktop-chat-overlay-{}",
                    pane.get()
                )))
                .debug_selector(|| "desktop-chat-overlay".into())
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .when(in_card && !has_sticky_bar, |d| {
                    d.rounded(ui::PANE_CARD_INNER_RADIUS)
                })
                .when(in_card && has_sticky_bar, |d| {
                    d.rounded_b(ui::PANE_CARD_INNER_RADIUS)
                })
                .occlude()
                .bg(bg)
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        if this.layout.focused() != Some(pane) {
                            this.change(false, cx, |l| l.focus(pane));
                            this.files.refocus = false;
                        }
                        if !this.focus.is_focused(window) {
                            window.focus(&this.focus, cx);
                        }
                    }),
                )
                .child(inner)
                .into_any_element(),
        )
    }

    /// Live streaming preview row rendered in the feed tail from `BotChatStateSnapshot`'s
    /// `streaming_reasoning`, `streaming_reasoning_translated`, and `streaming_text` while a
    /// structured turn is actively running.
    fn render_streaming_preview_row(
        &mut self,
        pane: super::super::PaneId,
        key: &ChatKey,
        stream: &StreamingPreview,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = ui::palette(cx);
        let expanded = self.chat.is_streaming_reasoning_expanded(key);
        let show_original = self.chat.is_showing_original_thinking_live(key);
        let has_translation =
            work_run::has_reasoning_translation(stream.reasoning_translated.as_deref());
        let (display_reasoning, showing_translation) = work_run::display_reasoning_text(
            &stream.reasoning,
            stream.reasoning_translated.as_deref(),
            show_original,
        );
        let reasoning_trimmed = display_reasoning.trim();
        let text_trimmed = stream.text.trim();
        let mut inner = div()
            .w_full()
            .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1p5();
        if reasoning_trimmed.is_empty() {
            #[cfg(test)]
            self.chat.rendered_streaming_reasoning.remove(key);
        } else {
            #[cfg(test)]
            if expanded {
                self.chat
                    .rendered_streaming_reasoning
                    .insert(key.clone(), reasoning_trimmed.to_owned());
            } else {
                self.chat.rendered_streaming_reasoning.remove(key);
            }
            let toggle_btn = (expanded && has_translation).then(|| {
                let toggle_label = if show_original {
                    ctext::SHOW_TRANSLATED_THINKING.get()
                } else {
                    ctext::SHOW_ORIGINAL_THINKING.get()
                };
                let toggle_key = key.clone();
                Button::new(SharedString::from(format!(
                    "chat-streaming-reasoning-toggle-orig-{}",
                    pane.get()
                )))
                .debug_selector(|| "chat-streaming-reasoning-toggle-orig".into())
                .label(toggle_label)
                .accessibility_label(toggle_label)
                .ghost()
                .xsmall()
                .text_color(palette.muted_foreground)
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.chat.toggle_original_thinking_live(&toggle_key);
                    cx.notify();
                }))
            });
            let toggle_expand_key = key.clone();
            let header = div()
                .id(SharedString::from(format!(
                    "chat-streaming-reasoning-toggle-{}",
                    pane.get()
                )))
                .debug_selector(|| "chat-streaming-reasoning-toggle".into())
                .role(gpui::Role::Button)
                .aria_label(if expanded {
                    ctext::HIDE_DETAILS.get()
                } else {
                    ctext::SHOW_DETAILS.get()
                })
                .aria_expanded(expanded)
                .tab_index(0)
                .w_full()
                .min_w_0()
                .py_0p5()
                .px_1()
                .rounded(ui::RADIUS_SM)
                .cursor_pointer()
                .hover(|s| s.bg(palette.muted.opacity(0.5)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.chat
                        .toggle_streaming_reasoning_expanded(&toggle_expand_key);
                    cx.notify();
                }))
                .flex()
                .items_center()
                .justify_between()
                .gap_1p5()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .text_size(ui::TEXT_XS)
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(palette.muted_foreground)
                        .child(
                            gpui_component::Icon::new(IconName::Brain)
                                .with_size(ui::ICON_SM)
                                .text_color(palette.muted_foreground),
                        )
                        .child(div().min_w_0().truncate().child(ctext::REASONING.get()))
                        .children(showing_translation.then(|| {
                            div()
                                .flex_none()
                                .debug_selector(|| {
                                    "chat-streaming-reasoning-translated-badge".into()
                                })
                                .child(ui::badge(
                                    palette,
                                    ui::BadgeTone::Muted,
                                    ctext::THINKING_TRANSLATED_BADGE.get(),
                                ))
                        })),
                )
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .children(toggle_btn)
                        .child(
                            gpui_component::Icon::new(if expanded {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .with_size(ui::ICON_XS)
                            .text_color(palette.muted_foreground),
                        ),
                );
            let body = expanded.then(|| {
                div()
                    .id(SharedString::from(format!(
                        "chat-streaming-reasoning-body-{}",
                        pane.get()
                    )))
                    .debug_selector(|| "chat-streaming-reasoning-body".into())
                    .ml_2()
                    .mt_0p5()
                    .pl_3()
                    .py_1()
                    .border_l_2()
                    .border_color(palette.border)
                    .max_h(gpui::px(220.))
                    .overflow_y_scroll()
                    .text_size(ui::TEXT_SM)
                    .text_color(palette.muted_foreground)
                    .whitespace_normal()
                    .child(reasoning_trimmed.to_owned())
            });
            inner = inner.child(
                div()
                    .id(SharedString::from(format!(
                        "chat-streaming-reasoning-{}",
                        pane.get()
                    )))
                    .debug_selector(|| "chat-streaming-reasoning".into())
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(header)
                    .children(body),
            );
        }
        if !text_trimmed.is_empty() {
            // Drawn by the settled answer's renderer at the index it will land on, so Markdown
            // never shows raw and nothing reflows when the answer settles.
            let (abs_idx, epoch) = self.chat.logs.get(key).map_or((0, 0), |log| {
                (log.base_index.saturating_add(log.items.len()), log.epoch)
            });
            let items = self
                .chat
                .logs
                .get(key)
                .and_then(|log| {
                    let about = log.cached_feed.as_ref()?.about();
                    Some(about.of_reply(text_trimmed, log.item_names.as_ref()?))
                })
                .unwrap_or_default();
            let tags = self.render_item_tags(pane, key, &abs_idx.to_string(), &items, cx);
            let body = self.append_chat_segments(
                div()
                    .id(SharedString::from(format!(
                        "chat-streaming-text-{}",
                        pane.get()
                    )))
                    .debug_selector(|| "chat-streaming-text".into())
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_3(),
                text_trimmed,
                &SegmentStyle {
                    pane,
                    session: key.1,
                    key,
                    abs_idx,
                    markdown: true,
                    stream_fade: true,
                    full_width: true,
                    text_size: ui::TEXT_MD,
                    text_color: palette.foreground,
                    epoch,
                    palette,
                },
                cx,
            );
            inner = inner.child(message_card(palette, tags, body));
        }
        div()
            .id(SharedString::from(format!(
                "chat-streaming-preview-{}",
                pane.get()
            )))
            .debug_selector(|| "chat-streaming-preview".into())
            .w_full()
            .min_w_0()
            .flex()
            .justify_center()
            .map(|d| {
                if text_trimmed.is_empty() {
                    d.py_1()
                } else {
                    // The settled answer's own spacing.
                    d.pb_4()
                }
            })
            .child(inner)
            .into_any_element()
    }

    pub(super) fn structured_prompt_is_question(
        prompt: &krill_proto::bots::BotPendingPromptRequest,
    ) -> bool {
        prompt.kind.eq_ignore_ascii_case("question")
            || prompt.kind.eq_ignore_ascii_case("ask")
            || (!prompt.options.is_empty() && !prompt.kind.eq_ignore_ascii_case("permission"))
    }

    /// Inline structured permission/question prompt card rendered from
    /// `BotChatStateSnapshot.pending_prompt` (`RespondBotStructuredPrompt`, `v0.5.20`).
    #[inline(never)]
    pub(super) fn render_structured_pending_prompt_card(
        &self,
        pane: super::super::PaneId,
        key: &ChatKey,
        prompt: &krill_proto::bots::BotPendingPromptRequest,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = ui::palette(cx);
        let pid = pane.get();
        let is_question = Self::structured_prompt_is_question(prompt);
        let border_color = if is_question {
            palette.agent_question.opacity(0.65)
        } else {
            palette.primary.opacity(0.32)
        };
        let header_icon = if is_question {
            IconName::MessageCircleQuestionMark
        } else {
            IconName::ShieldQuestionMark
        };
        let header_icon_color = if is_question {
            palette.agent_question
        } else {
            palette.warning
        };
        let heading = if !prompt.title.trim().is_empty() {
            prompt.title.trim().to_owned()
        } else if is_question {
            ctext::QUESTION.get().to_owned()
        } else {
            ctext::PERMISSION.get().to_owned()
        };
        let pending = self
            .chat
            .bot_structured_prompt_pending
            .get(key)
            .is_some_and(|id| id == &prompt.request_id);

        let mut card = div()
            .id(SharedString::from(format!(
                "chat-structured-prompt-card-{pid}"
            )))
            .debug_selector(|| "chat-structured-prompt-card".into())
            .w_full()
            .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
            .min_w_0()
            .rounded(ui::RADIUS_XL)
            .border_1()
            .border_color(border_color)
            .bg(palette.chat_composer_surface())
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        gpui_component::Icon::new(header_icon)
                            .flex_none()
                            .with_size(ui::ICON_MD)
                            .text_color(header_icon_color),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(ui::TEXT_SM)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.foreground)
                            .child(heading),
                    )
                    .when(!prompt.tool_name.trim().is_empty(), |d| {
                        d.child(ui::badge(
                            palette,
                            ui::BadgeTone::Muted,
                            prompt.tool_name.trim(),
                        ))
                    }),
            );

        if !prompt.text.trim().is_empty() {
            let is_command = !is_question && work_run::is_command_tool_name(&prompt.tool_name);
            card = card.child(
                div()
                    .id(SharedString::from(format!(
                        "chat-structured-prompt-text-{pid}"
                    )))
                    .debug_selector(|| "chat-structured-prompt-text".into())
                    .w_full()
                    .min_w_0()
                    // This card sits outside the scrolling feed, so a long command scrolls in
                    // place instead of pushing the answer buttons and composer off screen.
                    .max_h(gpui::px(220.))
                    .overflow_y_scroll()
                    .text_size(ui::TEXT_SM)
                    .text_color(palette.foreground)
                    .when(is_command, |d| d.font_family(ui::FONT_MONO))
                    .whitespace_normal()
                    .child(prompt.text.trim().to_owned()),
            );
        }

        let answer_input = is_question
            .then(|| {
                self.chat
                    .bot_structured_prompt_inputs
                    .get(&(key.clone(), prompt.request_id.clone()))
                    .cloned()
            })
            .flatten();
        let answer_empty = answer_input
            .as_ref()
            .is_none_or(|input| input.read(cx).value().trim().is_empty());

        let actions = if prompt.options.is_empty() && is_question {
            self.render_structured_prompt_freeform_actions(
                pane,
                key,
                &prompt.request_id,
                answer_input.as_ref(),
                answer_empty,
                pending,
                cx,
            )
        } else if prompt.options.is_empty() {
            Self::render_structured_prompt_approval_actions(
                pane,
                key,
                &prompt.request_id,
                pending,
                cx,
            )
        } else if prompt.multi_select {
            self.render_structured_prompt_multi_select_actions(
                pane,
                key,
                prompt,
                answer_input.as_ref(),
                answer_empty,
                pending,
                cx,
            )
        } else {
            self.render_structured_prompt_single_select_actions(
                pane,
                key,
                prompt,
                answer_input.as_ref(),
                answer_empty,
                pending,
                cx,
            )
        };
        card = card.child(actions);

        div()
            .w_full()
            .min_w_0()
            .flex()
            .justify_center()
            .px_3()
            .pb_1()
            .child(card)
            .into_any_element()
    }

    #[inline(never)]
    #[expect(
        clippy::too_many_arguments,
        reason = "shared input widget helper extracted with #[inline(never)] to keep GPUI render stack frames small"
    )]
    fn render_structured_prompt_answer_input(
        &self,
        pane: super::super::PaneId,
        key: &ChatKey,
        request_id: &str,
        input: &gpui::Entity<gpui_component::input::InputState>,
        selector: &'static str,
        submit_selected: Vec<String>,
        pending: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = ui::palette(cx);
        let pid = pane.get();
        let click_input = input.clone();
        let esc_input = input.clone();
        let enter_input = input.clone();
        let enter_key = key.clone();
        let enter_req_id = request_id.to_owned();
        let is_primary_pane = self.is_primary_chat_pane_for_key(pane, key, cx);
        let input_inner = if is_primary_pane {
            gpui_component::input::Input::new(input)
                .small()
                .into_any_element()
        } else {
            let (val, placeholder) = {
                let state = input.read(cx);
                (
                    state.value().to_string(),
                    state.presentation().placeholder().clone(),
                )
            };
            let val_empty = val.is_empty();
            let slot_down = input.clone();
            let slot_click = input.clone();
            div()
                .id(SharedString::from(format!(
                    "chat-structured-prompt-slot-{pid}"
                )))
                .debug_selector(|| "chat-structured-prompt-slot".into())
                .role(gpui::Role::Button)
                .w_full()
                .min_w_0()
                .h_7()
                .px_2()
                .rounded(ui::RADIUS_SM)
                .border_1()
                .border_color(palette.border)
                .bg(palette.background)
                .flex()
                .items_center()
                .cursor_text()
                .text_size(ui::TEXT_SM)
                .text_color(if val_empty {
                    palette.muted_foreground
                } else {
                    palette.foreground
                })
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        this.focus_chat_pane_for_input(pane, cx);
                        slot_down.update(cx, |state, cx| state.focus(window, cx));
                        cx.notify();
                        cx.stop_propagation();
                    }),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.focus_chat_pane_for_input(pane, cx);
                    slot_click.update(cx, |state, cx| state.focus(window, cx));
                    cx.notify();
                    cx.stop_propagation();
                }))
                .child(div().min_w_0().truncate().child(if val_empty {
                    placeholder
                } else {
                    SharedString::from(val)
                }))
                .into_any_element()
        };
        div()
            .id(SharedString::from(format!(
                "chat-structured-prompt-input-wrap-{pid}"
            )))
            .debug_selector(move || selector.into())
            .flex_1()
            .min_w_0()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    if this.layout.focused() != Some(pane) {
                        this.change(false, cx, |l| l.focus(pane));
                        this.files.refocus = false;
                    }
                    if !gpui::Focusable::focus_handle(click_input.read(cx), cx).is_focused(window) {
                        click_input.update(cx, |state, cx| state.focus(window, cx));
                    }
                    cx.stop_propagation();
                }),
            )
            .on_key_down(cx.listener(move |_, e: &gpui::KeyDownEvent, window, cx| {
                if e.keystroke.key == "escape"
                    && !e.keystroke.modifiers.modified()
                    && krill_app_core::jump::entity_input_is_composing(&esc_input, window, cx)
                {
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(
                move |this, action: &gpui_component::input::Enter, window, cx| {
                    if pending
                        || action.secondary
                        || action.shift
                        || krill_app_core::jump::entity_input_is_composing(&enter_input, window, cx)
                    {
                        return;
                    }
                    let raw = enter_input.read(cx).value().to_string();
                    let trimmed = raw.trim().to_owned();
                    if trimmed.is_empty() && submit_selected.is_empty() {
                        return;
                    }
                    cx.stop_propagation();
                    let (answer, options) = if submit_selected.is_empty() {
                        (Some(trimmed), Vec::new())
                    } else if trimmed.is_empty() {
                        (Some(submit_selected.join(", ")), submit_selected.clone())
                    } else {
                        let mut combined = submit_selected.clone();
                        combined.push(trimmed);
                        (Some(combined.join(", ")), submit_selected.clone())
                    };
                    this.respond_bot_structured_prompt(
                        &enter_key,
                        enter_req_id.clone(),
                        true,
                        answer,
                        options,
                        cx,
                    );
                },
            ))
            .child(input_inner)
            .into_any_element()
    }

    #[inline(never)]
    #[expect(
        clippy::too_many_arguments,
        reason = "free-form action row extracted with #[inline(never)] to keep GPUI render stack frames small"
    )]
    fn render_structured_prompt_freeform_actions(
        &self,
        pane: super::super::PaneId,
        key: &ChatKey,
        request_id: &str,
        answer_input: Option<&gpui::Entity<gpui_component::input::InputState>>,
        answer_empty: bool,
        pending: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pid = pane.get();
        let submit_key = key.clone();
        let submit_req_id = request_id.to_owned();
        let submit_input = answer_input.cloned();
        let deny_key = key.clone();
        let deny_req_id = request_id.to_owned();
        let mut row = div().w_full().min_w_0().flex().items_center().gap_1p5();
        if let Some(input) = answer_input {
            row = row.child(self.render_structured_prompt_answer_input(
                pane,
                key,
                request_id,
                input,
                "chat-structured-prompt-input",
                Vec::new(),
                pending,
                cx,
            ));
        }
        row.child(
            Button::new(SharedString::from(format!(
                "chat-structured-prompt-submit-{pid}"
            )))
            .debug_selector(|| "chat-structured-prompt-submit".into())
            .label(ctext::STRUCTURED_PROMPT_SUBMIT.get())
            .primary()
            .small()
            .disabled(pending || answer_empty)
            .on_click(cx.listener(move |this, _, window, cx| {
                let text = submit_input
                    .as_ref()
                    .map(|inp| {
                        inp.update(cx, |state, cx| {
                            gpui::EntityInputHandler::unmark_text(state, window, cx);
                        });
                        inp.read(cx).value().trim().to_owned()
                    })
                    .unwrap_or_default();
                if text.is_empty() {
                    return;
                }
                this.respond_bot_structured_prompt(
                    &submit_key,
                    submit_req_id.clone(),
                    true,
                    Some(text),
                    Vec::new(),
                    cx,
                );
            })),
        )
        .child(
            Button::new(SharedString::from(format!(
                "chat-structured-prompt-deny-{pid}"
            )))
            .debug_selector(|| "chat-structured-prompt-deny".into())
            .label(ctext::STRUCTURED_PROMPT_DENY.get())
            .ghost()
            .small()
            .disabled(pending)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.respond_bot_structured_prompt(
                    &deny_key,
                    deny_req_id.clone(),
                    false,
                    None,
                    Vec::new(),
                    cx,
                );
            })),
        )
        .into_any_element()
    }

    #[inline(never)]
    fn render_structured_prompt_approval_actions(
        pane: super::super::PaneId,
        key: &ChatKey,
        request_id: &str,
        pending: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pid = pane.get();
        let approve_key = key.clone();
        let approve_req_id = request_id.to_owned();
        let deny_key = key.clone();
        let deny_req_id = request_id.to_owned();
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                Button::new(SharedString::from(format!(
                    "chat-structured-prompt-approve-{pid}"
                )))
                .debug_selector(|| "chat-structured-prompt-approve".into())
                .label(ctext::STRUCTURED_PROMPT_APPROVE.get())
                .primary()
                .small()
                .disabled(pending)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.respond_bot_structured_prompt(
                        &approve_key,
                        approve_req_id.clone(),
                        true,
                        None,
                        Vec::new(),
                        cx,
                    );
                })),
            )
            .child(
                Button::new(SharedString::from(format!(
                    "chat-structured-prompt-deny-{pid}"
                )))
                .debug_selector(|| "chat-structured-prompt-deny".into())
                .label(ctext::STRUCTURED_PROMPT_DENY.get())
                .ghost()
                .small()
                .disabled(pending)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.respond_bot_structured_prompt(
                        &deny_key,
                        deny_req_id.clone(),
                        false,
                        None,
                        Vec::new(),
                        cx,
                    );
                })),
            )
            .into_any_element()
    }

    #[inline(never)]
    #[expect(
        clippy::too_many_arguments,
        reason = "multi-select action row extracted with #[inline(never)] to keep GPUI render stack frames small"
    )]
    fn render_structured_prompt_multi_select_actions(
        &self,
        pane: super::super::PaneId,
        key: &ChatKey,
        prompt: &krill_proto::bots::BotPendingPromptRequest,
        answer_input: Option<&gpui::Entity<gpui_component::input::InputState>>,
        answer_empty: bool,
        pending: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pid = pane.get();
        let selected_set = self
            .chat
            .bot_structured_prompt_selected
            .get(&(key.clone(), prompt.request_id.clone()))
            .cloned()
            .unwrap_or_default();
        let rows = structured_options_need_rows(&prompt.options);
        let mut opts_row = structured_prompt_options(pid, rows);
        for (idx, opt) in prompt.options.iter().enumerate() {
            let is_checked = selected_set.contains(&idx);
            let toggle_key = key.clone();
            let req_id = prompt.request_id.clone();
            let mut btn = structured_prompt_option(pid, idx, opt, rows).disabled(pending);
            btn = if is_checked {
                btn.primary()
            } else {
                btn.outline()
            };
            opts_row = opts_row.child(btn.on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_bot_structured_prompt_option(&toggle_key, &req_id, idx, cx);
            })));
        }
        let selected_labels: Vec<String> = prompt
            .options
            .iter()
            .enumerate()
            .filter(|(idx, _)| selected_set.contains(idx))
            .map(|(_, opt)| opt.label.clone())
            .collect();
        let submit_key = key.clone();
        let submit_req_id = prompt.request_id.clone();
        let submit_input = answer_input.cloned();
        let deny_key = key.clone();
        let deny_req_id = prompt.request_id.clone();
        let mut col = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(opts_row);
        if let Some(input) = answer_input {
            col = col.child(div().w_full().min_w_0().flex().items_center().child(
                self.render_structured_prompt_answer_input(
                    pane,
                    key,
                    &prompt.request_id,
                    input,
                    "chat-structured-prompt-custom-input",
                    selected_labels.clone(),
                    pending,
                    cx,
                ),
            ));
        }
        col.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    Button::new(SharedString::from(format!(
                        "chat-structured-prompt-submit-{pid}"
                    )))
                    .debug_selector(|| "chat-structured-prompt-submit".into())
                    .label(ctext::STRUCTURED_PROMPT_SUBMIT.get())
                    .primary()
                    .small()
                    .disabled(pending || (selected_labels.is_empty() && answer_empty))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let custom = submit_input
                            .as_ref()
                            .map(|inp| {
                                inp.update(cx, |state, cx| {
                                    gpui::EntityInputHandler::unmark_text(state, window, cx);
                                });
                                inp.read(cx).value().trim().to_owned()
                            })
                            .unwrap_or_default();
                        if selected_labels.is_empty() && custom.is_empty() {
                            return;
                        }
                        let joined = if custom.is_empty() {
                            selected_labels.join(", ")
                        } else if selected_labels.is_empty() {
                            custom
                        } else {
                            let mut all = selected_labels.clone();
                            all.push(custom);
                            all.join(", ")
                        };
                        this.respond_bot_structured_prompt(
                            &submit_key,
                            submit_req_id.clone(),
                            true,
                            Some(joined),
                            selected_labels.clone(),
                            cx,
                        );
                    })),
                )
                .child(
                    Button::new(SharedString::from(format!(
                        "chat-structured-prompt-deny-{pid}"
                    )))
                    .debug_selector(|| "chat-structured-prompt-deny".into())
                    .label(ctext::STRUCTURED_PROMPT_DENY.get())
                    .ghost()
                    .small()
                    .disabled(pending)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.respond_bot_structured_prompt(
                            &deny_key,
                            deny_req_id.clone(),
                            false,
                            None,
                            Vec::new(),
                            cx,
                        );
                    })),
                ),
        )
        .into_any_element()
    }

    #[inline(never)]
    #[expect(
        clippy::too_many_arguments,
        reason = "single-select action row extracted with #[inline(never)] to keep GPUI render stack frames small"
    )]
    fn render_structured_prompt_single_select_actions(
        &self,
        pane: super::super::PaneId,
        key: &ChatKey,
        prompt: &krill_proto::bots::BotPendingPromptRequest,
        answer_input: Option<&gpui::Entity<gpui_component::input::InputState>>,
        answer_empty: bool,
        pending: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pid = pane.get();
        let rows = structured_options_need_rows(&prompt.options);
        let mut opts_row = structured_prompt_options(pid, rows);
        for (idx, opt) in prompt.options.iter().enumerate() {
            let answer_key = key.clone();
            let req_id = prompt.request_id.clone();
            let label = opt.label.clone();
            let mut btn = structured_prompt_option(pid, idx, opt, rows).disabled(pending);
            btn = if idx == 0 && !rows {
                btn.primary()
            } else {
                btn.outline()
            };
            opts_row = opts_row.child(btn.on_click(cx.listener(move |this, _, _, cx| {
                this.respond_bot_structured_prompt(
                    &answer_key,
                    req_id.clone(),
                    true,
                    Some(label.clone()),
                    vec![label.clone()],
                    cx,
                );
            })));
        }
        let deny_key = key.clone();
        let deny_req_id = prompt.request_id.clone();
        let deny = Button::new(SharedString::from(format!(
            "chat-structured-prompt-deny-{pid}"
        )))
        .debug_selector(|| "chat-structured-prompt-deny".into())
        .label(ctext::STRUCTURED_PROMPT_DENY.get())
        .ghost()
        .small()
        .disabled(pending)
        .on_click(cx.listener(move |this, _, _, cx| {
            this.respond_bot_structured_prompt(
                &deny_key,
                deny_req_id.clone(),
                false,
                None,
                Vec::new(),
                cx,
            );
        }));
        let mut col = div().w_full().min_w_0().flex().flex_col().gap_2();
        col = if rows {
            col.child(opts_row).child(div().flex().child(deny))
        } else {
            col.child(opts_row.child(deny))
        };
        if let Some(input) = answer_input {
            let custom_key = key.clone();
            let custom_req_id = prompt.request_id.clone();
            let custom_input = input.clone();
            col = col.child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(self.render_structured_prompt_answer_input(
                        pane,
                        key,
                        &prompt.request_id,
                        input,
                        "chat-structured-prompt-custom-input",
                        Vec::new(),
                        pending,
                        cx,
                    ))
                    .child(
                        Button::new(SharedString::from(format!(
                            "chat-structured-prompt-custom-submit-{pid}"
                        )))
                        .debug_selector(|| "chat-structured-prompt-custom-submit".into())
                        .label(ctext::STRUCTURED_PROMPT_SUBMIT.get())
                        .outline()
                        .small()
                        .disabled(pending || answer_empty)
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                custom_input.update(cx, |state, cx| {
                                    gpui::EntityInputHandler::unmark_text(state, window, cx);
                                });
                                let text = custom_input.read(cx).value().trim().to_owned();
                                if text.is_empty() {
                                    return;
                                }
                                this.respond_bot_structured_prompt(
                                    &custom_key,
                                    custom_req_id.clone(),
                                    true,
                                    Some(text),
                                    Vec::new(),
                                    cx,
                                );
                            },
                        )),
                    ),
            );
        }
        col.into_any_element()
    }

    /// Orca `NativeChatDividerRow.tsx`: thin 1px `border` rules on both sides + quiet `12px`
    /// `muted_foreground` plain text centered with no pill background.
    fn render_divider_row(
        id: SharedString,
        selector: &'static str,
        label: impl Into<SharedString>,
        cx: &gpui::App,
    ) -> AnyElement {
        let palette = ui::palette(cx);
        let label: SharedString = label.into();
        div()
            .id(id)
            .debug_selector(move || selector.into())
            .aria_label(label.clone())
            .w_full()
            .min_w_0()
            .flex()
            .justify_center()
            .py_2()
            .child(
                div()
                    .w_full()
                    .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(div().flex_1().h_px().bg(palette.border))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(ui::TEXT_SM)
                            .text_color(palette.muted_foreground)
                            .child(label),
                    )
                    .child(div().flex_1().h_px().bg(palette.border)),
            )
            .into_any_element()
    }

    /// Automatic context rollover divider (`krill:divider:context_rollover`):
    /// thin 1px rules on both sides with a concise single-line label; when a rollover summary or
    /// reason is attached, clicking toggles a quiet collapsible note underneath.
    fn render_rollover_divider_row(
        &self,
        pane: super::super::PaneId,
        key: &ChatKey,
        abs_idx: usize,
        label: &SharedString,
        summary: Option<&SharedString>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = ui::palette(cx);
        let Some(summary_text) = summary.cloned() else {
            return Self::render_divider_row(
                SharedString::from(format!("chat-context-rollover-{}-{abs_idx}", pane.get())),
                "chat-context-rollover-divider",
                label.clone(),
                cx,
            );
        };
        let open = self
            .chat
            .logs
            .get(key)
            .is_some_and(|log| log.is_user_message_expanded(abs_idx));
        let toggle_key = key.clone();
        let toggle_tip: SharedString = if open {
            krill_bots_ui::bots::i18n::DIVIDER_ROLLOVER_HIDE_DETAILS.get()
        } else {
            krill_bots_ui::bots::i18n::DIVIDER_ROLLOVER_SHOW_DETAILS.get()
        }
        .into();
        let header = div()
            .id(SharedString::from(format!(
                "chat-context-rollover-{}-{abs_idx}",
                pane.get()
            )))
            .debug_selector(|| "chat-context-rollover-divider".into())
            .role(gpui::Role::Button)
            .aria_label(label.clone())
            .aria_expanded(open)
            .tab_index(0)
            .cursor_pointer()
            .w_full()
            .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
            .flex()
            .items_center()
            .gap_3()
            .text_color(palette.muted_foreground)
            .hover(|s| s.text_color(palette.foreground))
            .focus_visible(|s| s.text_color(palette.foreground))
            .tooltip(move |window, cx| {
                gpui_component::tooltip::Tooltip::new(toggle_tip.clone()).build(window, cx)
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                let log = this.chat.logs.entry(toggle_key.clone()).or_default();
                if !log.expanded_user_messages.remove(&abs_idx) {
                    log.expanded_user_messages.insert(abs_idx);
                }
                log.mark_row_layout_dirty(abs_idx);
                cx.notify();
            }))
            .child(div().flex_1().h_px().bg(palette.border))
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_size(ui::TEXT_SM)
                    .child(div().min_w_0().truncate().child(label.clone()))
                    .child(
                        gpui_component::Icon::new(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .with_size(ui::ICON_XS)
                        .flex_none(),
                    ),
            )
            .child(div().flex_1().h_px().bg(palette.border));
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .items_center()
            .py_2()
            .gap_1()
            .child(header)
            .when(open, |d| {
                d.child(
                    div()
                        .id(SharedString::from(format!(
                            "chat-context-rollover-summary-{}-{abs_idx}",
                            pane.get()
                        )))
                        .debug_selector(|| "chat-context-rollover-summary".into())
                        .w_full()
                        .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                        .px_3()
                        .py_1p5()
                        .rounded(ui::RADIUS_SM)
                        .border_1()
                        .border_color(palette.border)
                        .bg(palette.muted.opacity(0.4))
                        .text_size(ui::TEXT_XS)
                        .text_color(palette.muted_foreground)
                        .child(summary_text),
                )
            })
            .into_any_element()
    }

    /// Orca `BotFirstScreen.tsx` setup steps card shown while a new bot starts its first session.
    fn render_bot_first_screen_steps(
        pane: super::super::PaneId,
        agent_label: &str,
        palette: &ui::Palette,
        cx: &gpui::App,
    ) -> gpui::Stateful<gpui::Div> {
        let muted = palette.muted_foreground;
        div()
            .id(SharedString::from(format!(
                "chat-bot-first-screen-{}",
                pane.get()
            )))
            .debug_selector(|| "chat-bot-first-screen".into())
            .mt_3()
            .w(gpui::px(384.))
            .max_w_full()
            .rounded(ui::RADIUS_MD)
            .border_1()
            .border_color(palette.border)
            .bg(palette.card)
            .px_3()
            .py_2()
            .flex()
            .flex_col()
            .gap_1p5()
            .text_size(ui::TEXT_LG)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        gpui_component::Icon::new(IconName::Check)
                            .with_size(ui::ICON_MD)
                            .text_color(palette.success),
                    )
                    .child(
                        div()
                            .text_color(palette.foreground)
                            .child(ctext::BOT_FIRST_STEP_CREATE.get()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(ui::status::status_glyph(
                        krill_proto::control::AgentState::Working,
                        false,
                        ui::status::Size::Sm,
                        cx,
                    ))
                    .child(
                        div()
                            .text_color(palette.foreground)
                            .child(ctext::BOT_FIRST_STEP_START.format(&[("agent", agent_label)])),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        gpui_component::Icon::new(IconName::Circle)
                            .with_size(ui::ICON_MD)
                            .text_color(muted),
                    )
                    .child(
                        div()
                            .text_color(muted)
                            .child(ctext::BOT_FIRST_STEP_REPLY.get()),
                    ),
            )
    }

    /// Orca `#47859`: resume toast whose primary Resume button is filled with `theme_accent`.
    fn render_resume_toast(
        &self,
        pane: super::super::PaneId,
        key: &ChatKey,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (toast_key, detail) = self.chat.resume_toast.as_ref()?;
        if toast_key != key {
            return None;
        }
        let pid = pane.get();
        let palette = ui::palette(cx);
        let accent = palette.theme_accent();
        let text = if detail.is_empty() {
            ctext::RESUME_TOAST_TITLE.get().to_owned()
        } else {
            detail.clone()
        };
        let resume_key = key.clone();
        Some(
            div()
                .w_full()
                .min_w_0()
                .px_3()
                .pt_1()
                .flex()
                .justify_center()
                .child(
                    div()
                        .id(SharedString::from(format!("chat-resume-toast-{pid}")))
                        .debug_selector(|| "chat-resume-toast".into())
                        .w_full()
                        .min_w_0()
                        .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                        .rounded(ui::RADIUS_MD)
                        .border_1()
                        .border_color(palette.border)
                        .bg(palette.popover)
                        .px_3()
                        .py_2()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(ui::TEXT_SM)
                                .text_color(palette.foreground)
                                .child(text),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("chat-resume-toast-btn-{pid}")))
                                .debug_selector(|| "chat-resume-toast-btn".into())
                                .flex_none()
                                .whitespace_nowrap()
                                .role(gpui::Role::Button)
                                .aria_label(ctext::RESUME_TOAST_BTN.get())
                                .tab_index(0)
                                .focus_visible(|d| d.border_1().border_color(palette.ring))
                                .cursor_pointer()
                                .rounded(ui::RADIUS_SM)
                                .bg(accent)
                                .hover(|s| s.opacity(0.9))
                                .px_2p5()
                                .py_1()
                                .text_size(ui::TEXT_XS)
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(palette.primary_foreground)
                                .child(ctext::RESUME_TOAST_BTN.get())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.chat.resume_toast = None;
                                    this.continue_after_rate_limit(&resume_key, cx);
                                })),
                        )
                        .child(
                            Button::new(SharedString::from(format!(
                                "chat-resume-toast-dismiss-{pid}"
                            )))
                            .debug_selector(|| "chat-resume-toast-dismiss".into())
                            .flex_none()
                            .icon(IconName::Close)
                            .tooltip(ctext::DISMISS_ERROR.get())
                            .accessibility_label(ctext::DISMISS_ERROR.get())
                            .ghost()
                            .xsmall()
                            .on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.chat.resume_toast = None;
                                    cx.notify();
                                },
                            )),
                        ),
                )
                .into_any_element(),
        )
    }

    /// Orca `NativeChatTypedByTag` / `NativeChatConnectorAskerTag` above a user bubble.
    fn render_prompt_sender_tag(
        tag: &super::bot_rows::PromptSenderTag,
        palette: &ui::Palette,
    ) -> gpui::Div {
        let (icon, label) = match tag {
            super::bot_rows::PromptSenderTag::TypedBy(name) => (
                IconName::UserRound,
                ctext::TYPED_BY_LABEL.format(&[("name", name.as_str())]),
            ),
            super::bot_rows::PromptSenderTag::ConnectorAsker { source, name } => (
                IconName::Plug,
                ctext::CONNECTOR_ASKER_LABEL
                    .format(&[("source", source.as_str()), ("name", name.as_str())]),
            ),
        };
        div()
            .debug_selector(|| "chat-prompt-sender-tag".into())
            .flex()
            .items_center()
            .gap_1()
            .px_1()
            .text_size(ui::TEXT_2XS)
            .text_color(palette.muted_foreground)
            .child(
                gpui_component::Icon::new(icon)
                    .with_size(ui::ICON_XS)
                    .text_color(palette.muted_foreground),
            )
            .child(label)
    }

    /// Orca `NativeChatAutomationResultRow` & `NativeChatWaitRow`.
    fn render_automation_inline_row(
        pane: super::super::PaneId,
        abs_idx: usize,
        row: &super::bot_rows::AutomationInlineRow,
        at: &str,
        cx: &gpui::App,
    ) -> AnyElement {
        let palette = ui::palette(cx);
        let muted = palette.muted_foreground;
        let time = Self::chat_message_time(pane, abs_idx, at, muted);
        let (icon, lead, detail) = match row {
            super::bot_rows::AutomationInlineRow::Result { name, summary } => (
                IconName::CircleCheck,
                format!("{} · {name}", ctext::AUTOMATION_RESULT_LABEL.get()),
                summary.clone(),
            ),
            super::bot_rows::AutomationInlineRow::Wait { label } => (
                IconName::Hourglass,
                ctext::AUTOMATION_WAIT_LABEL.get().to_owned(),
                label.clone(),
            ),
        };
        div()
            .id(SharedString::from(format!(
                "chat-automation-inline-{}-{abs_idx}",
                pane.get()
            )))
            .debug_selector(|| "chat-automation-inline".into())
            .w_full()
            .min_w_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                    .pb(gpui::px(6.))
                    .min_h(gpui::px(24.))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .text_size(ui::TEXT_SM)
                    .text_color(muted)
                    .child(
                        gpui_component::Icon::new(icon)
                            .with_size(ui::ICON_MD)
                            .text_color(muted),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .when(!detail.is_empty(), |d| d.max_w(gpui::relative(0.6)))
                            .truncate()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(palette.foreground)
                            .child(lead),
                    )
                    .when(!detail.is_empty(), |d| {
                        d.child(div().flex_1().min_w_0().truncate().child(detail))
                    })
                    .children(time),
            )
            .into_any_element()
    }

    /// Quiet, single-line collapsible system row for `[Krill orchestration]` worker wake prompts.
    /// Collapsed by default with localized summary only (no machine tokens, no owner bubble, no reply).
    fn render_orchestration_mail_row(
        &mut self,
        pane: super::super::PaneId,
        session: SessionId,
        abs_idx: usize,
        row: &super::bot_rows::OrchestrationMailRow,
        at: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = ui::palette(cx);
        let muted = palette.muted_foreground;
        let key = (self.layout.host(pane).clone(), session);
        let open = self
            .chat
            .logs
            .get(&key)
            .is_some_and(|log| log.is_notice_expanded(abs_idx));
        let summary = super::bot_rows::format_orchestration_mail_summary(row);
        let time = Self::chat_message_time(pane, abs_idx, at, muted);
        let is_copied = self
            .chat
            .copied_item
            .as_ref()
            .is_some_and(|(copied_key, idx, at)| {
                *copied_key == key && *idx == abs_idx && at.elapsed() < Duration::from_secs(2)
            });
        let raw_for_copy = row.raw.clone();
        let copy_key = key.clone();
        let epoch = self.chat.logs.get(&key).map_or(0, |log| log.epoch);

        let header = div()
            .id(SharedString::from(format!(
                "chat-orch-mail-toggle-{}-{abs_idx}",
                pane.get()
            )))
            .debug_selector(|| "chat-orch-mail-toggle".into())
            .role(gpui::Role::Button)
            .aria_label(summary.clone())
            .aria_expanded(open)
            .tab_index(0)
            .cursor_pointer()
            .w_full()
            .min_w_0()
            .min_h(gpui::px(24.))
            .overflow_hidden()
            .rounded(ui::RADIUS_XS)
            .flex()
            .items_center()
            .gap_1p5()
            .text_size(ui::TEXT_SM)
            .text_color(muted)
            .hover(|s| s.text_color(palette.foreground))
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(log) = this
                    .chat
                    .logs
                    .get_mut(&(this.layout.host(pane).clone(), session))
                {
                    log.toggle_notice(abs_idx);
                }
                cx.notify();
            }))
            .child(
                div().flex_none().flex().items_center().child(
                    gpui_component::Icon::default()
                        .data(ui::icons::ACTIVITY_SVG)
                        .with_size(ui::ICON_MD)
                        .text_color(muted),
                ),
            )
            .child(
                div()
                    .debug_selector(|| "chat-orch-mail-summary".into())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .child(summary),
            )
            .children(time)
            .child(
                div()
                    .debug_selector(|| "chat-orch-mail-chevron".into())
                    .flex_none()
                    .flex()
                    .items_center()
                    .child(
                        gpui_component::Icon::new(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .with_size(ui::ICON_SM)
                        .text_color(muted),
                    ),
            );

        let details = open.then(|| {
            div()
                .debug_selector(|| "chat-orch-mail-details".into())
                .ml_5()
                .mt_1()
                .rounded(ui::RADIUS_MD)
                .bg(palette.muted.opacity(0.6))
                .px_3()
                .py_2()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(
                    div()
                        .min_w_0()
                        .text_size(ui::TEXT_SM)
                        .text_color(palette.foreground)
                        .child(gpui_component::SelectableText::new(
                            SharedString::from(format!(
                                "chat-orch-mail-body-{}-{}-{epoch}-{abs_idx}",
                                pane.get(),
                                session.0,
                            )),
                            row.raw.clone(),
                        )),
                )
                .child(
                    div().flex().justify_end().child(
                        Button::new(SharedString::from(format!(
                            "chat-orch-mail-copy-{}-{abs_idx}",
                            pane.get()
                        )))
                        .ghost()
                        .xsmall()
                        .label(if is_copied {
                            ctext::COPIED.get()
                        } else {
                            ctext::COPY.get()
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                raw_for_copy.clone(),
                            ));
                            this.mark_chat_item_copied(copy_key.clone(), abs_idx, cx);
                            cx.notify();
                        })),
                    ),
                )
        });

        div()
            .id(SharedString::from(format!(
                "chat-orch-mail-{}-{abs_idx}",
                pane.get()
            )))
            .debug_selector(|| "chat-orch-mail".into())
            .w_full()
            .min_w_0()
            .pb(gpui::px(6.))
            .flex()
            .justify_center()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                    .flex()
                    .flex_col()
                    .child(header)
                    .children(details),
            )
            .into_any_element()
    }

    /// Orca `NativeChatBotCreatedRow`: quiet event row naming a newly created bot.
    fn render_bot_created_row(
        pane: super::super::PaneId,
        abs_idx: usize,
        bot_name: &str,
        bot_id: Option<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = ui::palette(cx);
        let muted = palette.muted_foreground;
        div()
            .id(SharedString::from(format!(
                "chat-bot-created-{}-{abs_idx}",
                pane.get()
            )))
            .debug_selector(|| "chat-bot-created".into())
            .w_full()
            .min_w_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                    .pb(gpui::px(6.))
                    .min_h(gpui::px(24.))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .text_size(ui::TEXT_SM)
                    .text_color(muted)
                    .child(
                        gpui_component::Icon::new(IconName::Bot)
                            .with_size(ui::ICON_MD)
                            .text_color(muted),
                    )
                    .child(div().flex_none().child(ctext::BOT_CREATED_LABEL.get()))
                    .child(
                        div()
                            .px_1p5()
                            .rounded(ui::RADIUS_SM)
                            .bg(palette.foreground.opacity(0.07))
                            .text_size(ui::TEXT_XS)
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(palette.foreground)
                            .child(bot_name.to_owned()),
                    )
                    .children(bot_id.map(|id| {
                        Button::new(SharedString::from(format!(
                            "chat-bot-created-open-{}-{abs_idx}",
                            pane.get()
                        )))
                        .label(ctext::OFFER_OPEN.get())
                        .ghost()
                        .xsmall()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Ok(bot_id) = krill_proto::bots::BotId::new(&id) {
                                let host = this.layout.host(pane).clone();
                                this.open_bot_home_on(&host, bot_id, None, cx);
                            }
                        }))
                    })),
            )
            .into_any_element()
    }

    /// Orca `NativeChatQuestionCard` for multi-question batches (`#46963`, `#47959`, `#42789`,
    /// `#47564`, `#42515`): shows 1 question at a time with ONLY header title + `· N of M` + `‹ ›`
    /// arrows (no top step bar), orange waiting tone, and `Skip` submitting already-answered steps.
    #[inline(never)]
    fn render_question_batch(
        &mut self,
        pane: super::super::PaneId,
        session: SessionId,
        items: &[(usize, Arc<ChatItem>)],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some((first_abs_idx, _)) = items.first() else {
            return div().into_any_element();
        };
        let first_abs_idx = *first_abs_idx;
        let total = items.len();
        let key = (self.layout.host(pane).clone(), session);
        let batch_key = (key.clone(), first_abs_idx);
        let step_idx = self
            .chat
            .question_batch_step
            .get(&batch_key)
            .copied()
            .unwrap_or(0)
            .min(total.saturating_sub(1));
        let (_, item) = &items[step_idx];
        let palette = ui::palette(cx);
        let fg = palette.foreground;
        let muted = palette.muted_foreground;
        let current = items.iter().any(|(idx, it)| {
            let req = self.chat_request_identity(pane, session, *idx, it);
            self.chat_request_is_current(&req, cx)
        });
        let batch_busy = items.iter().any(|(idx, it)| {
            let req = self.chat_request_identity(pane, session, *idx, it);
            self.chat.logs.get(&key).is_some_and(|log| {
                log.submissions
                    .get(&req.key)
                    .is_some_and(super::Submission::blocks_input)
            })
        });
        let interactive = current && !batch_busy && !self.chat.prompt_tasks.contains_key(&key);
        let saved_answers = self
            .chat
            .question_batch_answers
            .get(&batch_key)
            .cloned()
            .unwrap_or_default();
        let current_picks = saved_answers.get(&step_idx).cloned().unwrap_or_default();
        let current_answered = !current_picks.is_empty();
        let answered_count = saved_answers.values().filter(|v| !v.is_empty()).count();
        let any_answered = answered_count > 0;
        let is_last = step_idx + 1 >= total;
        let header_title = if item.title.trim().is_empty() {
            ctext::QUESTION.get().to_owned()
        } else {
            item.title.clone()
        };
        let count_text = format!(
            "· {}",
            ctext::QUESTION_STEP_OF.format(&[
                ("cur", &(step_idx + 1).to_string()),
                ("total", &total.to_string()),
            ])
        );

        let prev_key = batch_key.clone();
        let next_key = batch_key.clone();
        // Header band: NO segmented top step bar (`#47959`) — only icon, title, `· N of M`, check, `‹ ›`.
        let header = div()
            .debug_selector(|| "chat-question-batch-header".into())
            .min_h(gpui::px(36.))
            .py_1()
            .pr_1p5()
            .pl_3p5()
            .bg(palette.agent_question.opacity(0.09))
            .flex()
            .items_center()
            .gap_1p5()
            .text_size(ui::TEXT_SM)
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(fg)
            .child(
                gpui_component::Icon::new(IconName::MessageCircleQuestionMark)
                    .with_size(ui::ICON_MD)
                    .text_color(palette.agent_question),
            )
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .items_baseline()
                    .gap_1()
                    .child(div().min_w_0().truncate().child(header_title))
                    .child(
                        div()
                            .flex_none()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(muted)
                            .child(count_text),
                    ),
            )
            .when(current_answered, |d| {
                d.child(
                    gpui_component::Icon::new(IconName::Check)
                        .with_size(ui::ICON_XS)
                        .text_color(palette.success),
                )
            })
            .child(div().flex_1())
            .child(
                Button::new(SharedString::from(format!(
                    "chat-qbatch-prev-{}-{first_abs_idx}",
                    pane.get()
                )))
                .debug_selector(|| "chat-question-step-prev".into())
                .icon(IconName::ChevronLeft)
                .tooltip(ctext::QUESTION_PREV.get())
                .ghost()
                .xsmall()
                .disabled(step_idx == 0)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.chat
                        .question_batch_step
                        .insert(prev_key.clone(), step_idx.saturating_sub(1));
                    if let Some(log) = this.chat.logs.get_mut(&prev_key.0) {
                        log.bump_layout_revision();
                    }
                    cx.notify();
                })),
            )
            .child(
                Button::new(SharedString::from(format!(
                    "chat-qbatch-next-{}-{first_abs_idx}",
                    pane.get()
                )))
                .debug_selector(|| "chat-question-step-next".into())
                .icon(IconName::ChevronRight)
                .tooltip(ctext::QUESTION_NEXT.get())
                .ghost()
                .xsmall()
                .disabled(is_last)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.chat
                        .question_batch_step
                        .insert(next_key.clone(), (step_idx + 1).min(total - 1));
                    if let Some(log) = this.chat.logs.get_mut(&next_key.0) {
                        log.bump_layout_revision();
                    }
                    cx.notify();
                })),
            );

        let mut opts_col = div().w_full().min_w_0().flex().flex_col().gap_1p5();
        for (opt_idx, opt) in item.options.iter().enumerate() {
            let selected = current_picks.contains(&opt_idx);
            let pick_key = batch_key.clone();
            let multi = item.multi_select;
            let opt_border = if selected {
                palette.agent_question
            } else {
                palette.border
            };
            let opt_bg = if selected {
                palette.agent_question.opacity(0.10)
            } else {
                palette.muted.opacity(0.35)
            };
            opts_col = opts_col.child(
                div()
                    .id(SharedString::from(format!(
                        "chat-qbatch-opt-{}-{first_abs_idx}-{step_idx}-{opt_idx}",
                        pane.get()
                    )))
                    .debug_selector(move || format!("chat-question-batch-option-{opt_idx}"))
                    .w_full()
                    .min_w_0()
                    .rounded(ui::RADIUS_MD)
                    .border_1()
                    .border_color(opt_border)
                    .bg(opt_bg)
                    .px_3()
                    .py_2()
                    .flex()
                    .items_start()
                    .gap_2()
                    .when(interactive, |d| {
                        d.cursor_pointer()
                            .hover(|s| s.bg(palette.muted.opacity(0.65)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let batch_map = this
                                    .chat
                                    .question_batch_answers
                                    .entry(pick_key.clone())
                                    .or_default();
                                if multi {
                                    let entry = batch_map.entry(step_idx).or_default();
                                    if let Some(pos) = entry.iter().position(|&v| v == opt_idx) {
                                        entry.remove(pos);
                                    } else {
                                        entry.push(opt_idx);
                                    }
                                    if entry.is_empty() {
                                        batch_map.remove(&step_idx);
                                    }
                                    if batch_map.is_empty() {
                                        this.chat.question_batch_answers.remove(&pick_key);
                                    }
                                } else {
                                    batch_map.insert(step_idx, vec![opt_idx]);
                                    if step_idx + 1 < total {
                                        this.chat
                                            .question_batch_step
                                            .insert(pick_key.clone(), step_idx + 1);
                                        if let Some(log) = this.chat.logs.get_mut(&pick_key.0) {
                                            log.bump_layout_revision();
                                        }
                                    }
                                }
                                cx.notify();
                            }))
                    })
                    .child(
                        div()
                            .w(ui::SPACE_4)
                            .flex_none()
                            .text_size(ui::TEXT_SM)
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(if selected {
                                palette.agent_question
                            } else {
                                muted
                            })
                            .child(if multi {
                                if selected {
                                    "✓".to_owned()
                                } else {
                                    "□".to_owned()
                                }
                            } else {
                                (opt_idx + 1).to_string()
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_size(ui::TEXT_SM)
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(fg)
                                    .child(opt.label.clone()),
                            )
                            .when(!opt.description.is_empty(), |d| {
                                d.child(
                                    div()
                                        .text_size(ui::TEXT_XS)
                                        .text_color(muted)
                                        .child(opt.description.clone()),
                                )
                            }),
                    ),
            );
        }

        let skip_key = batch_key.clone();
        let submit_key = batch_key.clone();
        let submit_items = items.to_vec();
        let skip_items = items.to_vec();
        // `#42789`: Skipping on the last step sends any already-answered steps instead of dropping them.
        let other_answered_count = saved_answers
            .iter()
            .filter(|(s, v)| **s != step_idx && !v.is_empty())
            .count();
        let skip_label = if is_last && any_answered && !current_answered {
            ctext::SUBMIT.format(&[("n", &answered_count.to_string())])
        } else {
            ctext::QUESTION_SKIP.get().to_owned()
        };
        let footer = div()
            .border_t_1()
            .border_color(palette.border)
            .px_3p5()
            .py_2()
            .flex()
            .items_center()
            .justify_end()
            .gap_2()
            .child(
                Button::new(SharedString::from(format!(
                    "chat-qbatch-skip-{}-{first_abs_idx}",
                    pane.get()
                )))
                .debug_selector(|| "chat-question-batch-skip".into())
                .label(skip_label)
                .outline()
                .small()
                .disabled(!interactive || (is_last && other_answered_count == 0))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !is_last {
                        this.chat
                            .question_batch_step
                            .insert(skip_key.clone(), step_idx + 1);
                        if let Some(log) = this.chat.logs.get_mut(&skip_key.0) {
                            log.bump_layout_revision();
                        }
                        cx.notify();
                    } else if let Some(answers) =
                        this.chat.question_batch_answers.get(&skip_key).cloned()
                    {
                        // Submit all previously answered steps in ascending order (`#42789`).
                        let batch: Vec<_> = answers
                            .into_iter()
                            .filter(|(s, picks)| *s != step_idx && !picks.is_empty())
                            .filter_map(|(ans_step, picks)| {
                                let (ans_abs, ans_item) = skip_items.get(ans_step)?;
                                let req =
                                    this.chat_request_identity(pane, session, *ans_abs, ans_item);
                                Some((req, picks, ans_item.multi_select))
                            })
                            .collect();
                        if !batch.is_empty() {
                            this.answer_chat_question_batch(batch, cx);
                        }
                    }
                })),
            )
            .child(
                Button::new(SharedString::from(format!(
                    "chat-qbatch-confirm-{}-{first_abs_idx}",
                    pane.get()
                )))
                .debug_selector(|| "chat-question-batch-confirm".into())
                .label(if is_last {
                    ctext::OTHER_SUBMIT.get()
                } else {
                    ctext::QUESTION_NEXT_BTN.get()
                })
                .primary()
                .small()
                .disabled(!interactive || !current_answered)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !is_last {
                        this.chat
                            .question_batch_step
                            .insert(submit_key.clone(), step_idx + 1);
                        if let Some(log) = this.chat.logs.get_mut(&submit_key.0) {
                            log.bump_layout_revision();
                        }
                        cx.notify();
                    } else if let Some(answers) =
                        this.chat.question_batch_answers.get(&submit_key).cloned()
                    {
                        let batch: Vec<_> = answers
                            .into_iter()
                            .filter(|(_, picks)| !picks.is_empty())
                            .filter_map(|(ans_step, picks)| {
                                let (ans_abs, ans_item) = submit_items.get(ans_step)?;
                                let req =
                                    this.chat_request_identity(pane, session, *ans_abs, ans_item);
                                Some((req, picks, ans_item.multi_select))
                            })
                            .collect();
                        if !batch.is_empty() {
                            this.answer_chat_question_batch(batch, cx);
                        }
                    }
                })),
            );

        div()
            .w_full()
            .min_w_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                    .pb_4()
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "chat-question-batch-{}-{first_abs_idx}",
                                pane.get()
                            )))
                            .debug_selector(|| "chat-question-batch".into())
                            .w_full()
                            .min_w_0()
                            .overflow_hidden()
                            .rounded(ui::RADIUS_XL)
                            .border_1()
                            .border_color(if current {
                                palette.agent_question.opacity(0.65)
                            } else {
                                palette.border
                            })
                            .bg(palette.chat_composer_surface())
                            .flex()
                            .flex_col()
                            .child(header)
                            .child(
                                // Unified `pt_3()` top padding matching single-question cards (`#47959`).
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .px_3p5()
                                    .pt_3()
                                    .pb_3()
                                    .flex()
                                    .flex_col()
                                    .gap_2p5()
                                    .child(
                                        div()
                                            .text_size(ui::TEXT_HEADING)
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(fg)
                                            .child(item.text.clone()),
                                    )
                                    .child(opts_col),
                            )
                            .child(footer),
                    ),
            )
            .into_any_element()
    }

    /// Orca `NativeChatCardFrame.tsx`: shared rounded-xl card frame used by all bot offer & setup cards.
    #[expect(
        clippy::too_many_arguments,
        reason = "card frame slots mirror NativeChatCardFrame.tsx"
    )]
    fn render_chat_card_frame(
        id: SharedString,
        selector: &'static str,
        avatar: Option<AnyElement>,
        heading: &str,
        status: Option<(&'static str, gpui::Hsla)>,
        title: &str,
        body: Option<AnyElement>,
        footer: Option<AnyElement>,
        palette: &ui::Palette,
    ) -> AnyElement {
        let muted = palette.muted_foreground;
        div()
            .w_full()
            .min_w_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                    .pb_4()
                    .child(
                        div()
                            .id(id)
                            .debug_selector(move || selector.into())
                            .w_full()
                            .min_w_0()
                            .rounded(ui::RADIUS_XL)
                            .border_1()
                            .border_color(palette.border)
                            .bg(palette.muted)
                            .text_size(ui::TEXT_LG)
                            .child(
                                div()
                                    .flex()
                                    .gap_3()
                                    .p_3()
                                    .children(avatar.map(|a| div().flex_none().mt_0p5().child(a)))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_wrap()
                                                    .items_baseline()
                                                    .gap_x_2()
                                                    .text_size(ui::TEXT_SM)
                                                    .text_color(muted)
                                                    .child(heading.to_owned())
                                                    .children(status.map(|(text, color)| {
                                                        div()
                                                            .ml_auto()
                                                            .flex()
                                                            .items_center()
                                                            .gap_1p5()
                                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                                            .text_color(color)
                                                            .child(
                                                                div()
                                                                    .size_1p5()
                                                                    .rounded_full()
                                                                    .bg(color),
                                                            )
                                                            .child(text)
                                                    })),
                                            )
                                            .when(!title.is_empty(), |d| {
                                                d.child(
                                                    div()
                                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                                        .text_color(palette.foreground)
                                                        .child(title.to_owned()),
                                                )
                                            })
                                            .children(body),
                                    ),
                            )
                            .children(footer.map(|footer| {
                                div()
                                    .border_t_1()
                                    .border_color(palette.border)
                                    .px_3()
                                    .py_2()
                                    .child(footer)
                            })),
                    ),
            )
            .into_any_element()
    }

    /// Renders Orca bot offer/setup cards (`ConnectorOfferCard`, `GoogleOfferCard`, `ToolAddedCard`,
    /// `WebhookSetupCard`, `ImportPlanCard`/`ImportDoneCard`, `SignInOffer`).
    #[inline(never)]
    fn render_bot_chat_card(
        &mut self,
        pane: super::super::PaneId,
        session: SessionId,
        abs_idx: usize,
        card: &work_run::BotChatCard,
        joins_activity_below: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = ui::palette(cx);
        let muted = palette.muted_foreground;
        let key = (self.layout.host(pane).clone(), session);
        let card_key = (key.clone(), abs_idx);
        let pane_id = pane.get();
        let resolution = self.chat.resolved_bot_cards.get(&card_key).copied();
        let card_avatar = |icon: IconName, color: gpui::Hsla| {
            div()
                .size_8()
                .rounded_full()
                .border_1()
                .border_color(palette.border)
                .bg(palette.card)
                .flex()
                .items_center()
                .justify_center()
                .child(
                    gpui_component::Icon::new(icon)
                        .with_size(ui::ICON_LG)
                        .text_color(color),
                )
                .into_any_element()
        };

        match card {
            work_run::BotChatCard::ToolAdded {
                card_id,
                tool_name,
                subtitle,
            } => {
                let removed = resolution == Some(super::BotCardResolution::Removed);
                let removable_bot =
                    (!removed && !tool_name.trim().is_empty() && self.bot_rpc_on(&key.0).is_some())
                        .then(|| self.chat_bot(&key).map(|b| b.id.clone()))
                        .flatten();
                div()
                    .id(SharedString::from(format!(
                        "chat-tool-added-{pane_id}-{abs_idx}-{card_id}"
                    )))
                    .debug_selector(|| "chat-tool-added-card".into())
                    .when(joins_activity_below, |d| d.pb(gpui::px(6.)))
                    .when(!joins_activity_below, gpui::Styled::pb_4)
                    .w_full()
                    .min_w_0()
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .max_w(ui::CHAT_CONTENT_MAX_WIDTH)
                            .min_h(gpui::px(24.))
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .text_size(ui::TEXT_SM)
                            .text_color(muted)
                            .child(
                                gpui_component::Icon::new(IconName::Wrench)
                                    .with_size(ui::ICON_MD)
                                    .text_color(muted),
                            )
                            .child(div().flex_none().child(if removed {
                                ctext::CARD_TOOL_REMOVED.get()
                            } else {
                                ctext::CARD_TOOL_ADDED.get()
                            }))
                            .child(
                                div()
                                    .px_1p5()
                                    .rounded(ui::RADIUS_SM)
                                    .bg(palette.foreground.opacity(0.07))
                                    .text_size(ui::TEXT_XS)
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(palette.foreground)
                                    .child(tool_name.clone()),
                            )
                            .when(!subtitle.is_empty(), |d| {
                                d.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .child(format!("· {subtitle}")),
                                )
                            })
                            .when_some(removable_bot, |d, bot_id| {
                                let rm_key = key.clone();
                                let rm_tool = tool_name.clone();
                                d.child(
                                    Button::new(SharedString::from(format!(
                                        "chat-tool-remove-{pane_id}-{abs_idx}"
                                    )))
                                    .debug_selector(|| "chat-tool-remove-btn".into())
                                    .label(ctext::CARD_TOOL_REMOVE.get())
                                    .ghost()
                                    .xsmall()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.remove_bot_tool_from_card(
                                            rm_key.clone(),
                                            abs_idx,
                                            bot_id.clone(),
                                            &rm_tool,
                                            cx,
                                        );
                                    })),
                                )
                            }),
                    )
                    .into_any_element()
            }
            work_run::BotChatCard::ConnectorOffer {
                card_id,
                service,
                title,
                description,
            } => {
                let status = (resolution == Some(super::BotCardResolution::Dismissed))
                    .then_some((ctext::OFFER_DISMISSED.get(), muted));
                let footer = resolution.is_none().then(|| {
                    let dismiss_key = card_key.clone();
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new(SharedString::from(format!(
                                "chat-conn-dismiss-{pane_id}-{abs_idx}-{card_id}"
                            )))
                            .debug_selector(|| "chat-connector-offer-dismiss".into())
                            .label(ctext::OFFER_NOT_NOW.get())
                            .outline()
                            .small()
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.chat.resolved_bot_cards.insert(
                                        dismiss_key.clone(),
                                        super::BotCardResolution::Dismissed,
                                    );
                                    if let Some(log) = this.chat.logs.get_mut(&dismiss_key.0) {
                                        log.bump_layout_revision();
                                    }
                                    cx.notify();
                                },
                            )),
                        )
                        .child(
                            Button::new(SharedString::from(format!(
                                "chat-conn-accept-{pane_id}-{abs_idx}-{card_id}"
                            )))
                            .debug_selector(|| "chat-connector-offer-connect".into())
                            .label(
                                ctext::CARD_CONNECTOR_CONNECT
                                    .format(&[("service", service.as_str())]),
                            )
                            .primary()
                            .small()
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if this.layout.focused() != Some(pane) {
                                        this.change(false, cx, |l| l.focus(pane));
                                    }
                                    if this.panel_collapsed {
                                        this.toggle_panel(cx);
                                    }
                                    this.bot_ui.panel.tab =
                                        super::super::bot_panel::BotPanelTab::Connectors;
                                    this.bot_ui.panel.settings = None;
                                    cx.notify();
                                },
                            )),
                        )
                        .into_any_element()
                });
                let body = (!description.is_empty()).then(|| {
                    div()
                        .mt_0p5()
                        .text_size(ui::TEXT_SM)
                        .text_color(muted)
                        .child(description.clone())
                        .into_any_element()
                });
                let shown_title = if title.is_empty() { service } else { title };
                Self::render_chat_card_frame(
                    SharedString::from(format!(
                        "chat-connector-offer-{pane_id}-{abs_idx}-{card_id}"
                    )),
                    "chat-connector-offer-card",
                    Some(card_avatar(IconName::Plug, palette.foreground)),
                    ctext::CARD_CONNECTOR_HEADING.get(),
                    status,
                    shown_title,
                    body,
                    footer,
                    palette,
                )
            }
            work_run::BotChatCard::GoogleOffer {
                card_id,
                title,
                description,
            } => {
                let status = (resolution == Some(super::BotCardResolution::Dismissed))
                    .then_some((ctext::OFFER_DISMISSED.get(), muted));
                let footer = resolution.is_none().then(|| {
                    let dismiss_key = card_key.clone();
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new(SharedString::from(format!(
                                "chat-google-dismiss-{pane_id}-{abs_idx}-{card_id}"
                            )))
                            .debug_selector(|| "chat-google-offer-dismiss".into())
                            .label(ctext::OFFER_NOT_NOW.get())
                            .outline()
                            .small()
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.chat.resolved_bot_cards.insert(
                                        dismiss_key.clone(),
                                        super::BotCardResolution::Dismissed,
                                    );
                                    if let Some(log) = this.chat.logs.get_mut(&dismiss_key.0) {
                                        log.bump_layout_revision();
                                    }
                                    cx.notify();
                                },
                            )),
                        )
                        .child(
                            Button::new(SharedString::from(format!(
                                "chat-google-connect-{pane_id}-{abs_idx}-{card_id}"
                            )))
                            .debug_selector(|| "chat-google-offer-connect".into())
                            .label(ctext::CARD_GOOGLE_CONNECT.get())
                            .primary()
                            .small()
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if this.layout.focused() != Some(pane) {
                                        this.change(false, cx, |l| l.focus(pane));
                                    }
                                    if this.panel_collapsed {
                                        this.toggle_panel(cx);
                                    }
                                    this.bot_ui.panel.tab =
                                        super::super::bot_panel::BotPanelTab::Connectors;
                                    this.bot_ui.panel.settings = None;
                                    cx.notify();
                                },
                            )),
                        )
                        .into_any_element()
                });
                let body = (!description.is_empty()).then(|| {
                    div()
                        .mt_0p5()
                        .text_size(ui::TEXT_SM)
                        .text_color(muted)
                        .child(description.clone())
                        .into_any_element()
                });
                Self::render_chat_card_frame(
                    SharedString::from(format!("chat-google-offer-{pane_id}-{abs_idx}-{card_id}")),
                    "chat-google-offer-card",
                    Some(card_avatar(IconName::Mail, palette.foreground)),
                    ctext::CARD_GOOGLE_HEADING.get(),
                    status,
                    title,
                    body,
                    footer,
                    palette,
                )
            }
            work_run::BotChatCard::WebhookSetup {
                card_id,
                title,
                url,
                description,
            } => {
                let copied = resolution == Some(super::BotCardResolution::Copied);
                let copy_key = card_key.clone();
                let copy_url = url.clone();
                let body = div()
                    .w_full()
                    .min_w_0()
                    .mt_1()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .when(!description.is_empty(), |d| {
                        d.child(
                            div()
                                .text_size(ui::TEXT_SM)
                                .text_color(muted)
                                .child(description.clone()),
                        )
                    })
                    .when(!url.is_empty(), |d| {
                        d.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .rounded(ui::RADIUS_SM)
                                .border_1()
                                .border_color(palette.border)
                                .bg(palette.card)
                                .px_2()
                                .py_1()
                                .font_family(ui::FONT_MONO)
                                .text_size(ui::TEXT_XS)
                                .text_color(palette.foreground)
                                .truncate()
                                .child(url.clone()),
                        )
                    })
                    .into_any_element();
                let footer = (!url.is_empty()).then(|| {
                    div()
                        .flex()
                        .justify_end()
                        .child(
                            Button::new(SharedString::from(format!(
                                "chat-webhook-copy-{pane_id}-{abs_idx}-{card_id}"
                            )))
                            .icon(if copied {
                                IconName::Check
                            } else {
                                IconName::Copy
                            })
                            .label(if copied {
                                ctext::COPIED.get()
                            } else {
                                ctext::CARD_WEBHOOK_COPY_URL.get()
                            })
                            .outline()
                            .small()
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                        copy_url.clone(),
                                    ));
                                    this.chat
                                        .resolved_bot_cards
                                        .insert(copy_key.clone(), super::BotCardResolution::Copied);
                                    cx.notify();
                                },
                            )),
                        )
                        .into_any_element()
                });
                Self::render_chat_card_frame(
                    SharedString::from(format!("chat-webhook-setup-{pane_id}-{abs_idx}-{card_id}")),
                    "chat-webhook-setup-card",
                    Some(card_avatar(IconName::Webhook, palette.foreground)),
                    ctext::CARD_WEBHOOK_HEADING.get(),
                    Some((ctext::CARD_WEBHOOK_READY.get(), palette.success)),
                    title,
                    Some(body),
                    footer,
                    palette,
                )
            }
            work_run::BotChatCard::ImportPlan {
                card_id,
                source,
                bot_name,
                summary,
            } => {
                let status = (resolution == Some(super::BotCardResolution::Dismissed))
                    .then_some((ctext::OFFER_DISMISSED.get(), muted));
                let footer = resolution.is_none().then(|| {
                    let dismiss_key = card_key.clone();
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new(SharedString::from(format!(
                                "chat-import-cancel-{pane_id}-{abs_idx}-{card_id}"
                            )))
                            .debug_selector(|| "chat-import-plan-dismiss".into())
                            .label(ctext::OFFER_NOT_NOW.get())
                            .outline()
                            .small()
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.chat.resolved_bot_cards.insert(
                                        dismiss_key.clone(),
                                        super::BotCardResolution::Dismissed,
                                    );
                                    if let Some(log) = this.chat.logs.get_mut(&dismiss_key.0) {
                                        log.bump_layout_revision();
                                    }
                                    cx.notify();
                                },
                            )),
                        )
                        .child(
                            Button::new(SharedString::from(format!(
                                "chat-import-confirm-{pane_id}-{abs_idx}-{card_id}"
                            )))
                            .debug_selector(|| "chat-import-plan-confirm".into())
                            .label(ctext::CARD_IMPORT_CONFIRM.get())
                            .primary()
                            .small()
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    if this.layout.focused() != Some(pane) {
                                        this.change(false, cx, |l| l.focus(pane));
                                    }
                                    this.open_bots_screen(
                                        super::super::bot_section::BotsScreen::Import,
                                        Some(window),
                                        cx,
                                    );
                                },
                            )),
                        )
                        .into_any_element()
                });
                let body = (!summary.is_empty()).then(|| {
                    div()
                        .mt_0p5()
                        .text_size(ui::TEXT_SM)
                        .text_color(muted)
                        .child(summary.clone())
                        .into_any_element()
                });
                let heading = if source.is_empty() {
                    ctext::CARD_IMPORT_PLAN_HEADING.get().to_owned()
                } else {
                    format!("{} · {source}", ctext::CARD_IMPORT_PLAN_HEADING.get())
                };
                Self::render_chat_card_frame(
                    SharedString::from(format!("chat-import-plan-{pane_id}-{abs_idx}-{card_id}")),
                    "chat-import-plan-card",
                    Some(card_avatar(IconName::Download, palette.foreground)),
                    &heading,
                    status,
                    bot_name,
                    body,
                    footer,
                    palette,
                )
            }
            work_run::BotChatCard::ImportDone {
                card_id,
                bot_name,
                summary,
            } => {
                let body = (!summary.is_empty()).then(|| {
                    div()
                        .mt_0p5()
                        .text_size(ui::TEXT_SM)
                        .text_color(muted)
                        .child(summary.clone())
                        .into_any_element()
                });
                Self::render_chat_card_frame(
                    SharedString::from(format!("chat-import-done-{pane_id}-{abs_idx}-{card_id}")),
                    "chat-import-done-card",
                    Some(card_avatar(IconName::BadgeCheck, palette.success)),
                    ctext::CARD_IMPORT_DONE_HEADING.get(),
                    Some((ctext::OFFER_CREATED.get(), palette.success)),
                    bot_name,
                    body,
                    None,
                    palette,
                )
            }
            work_run::BotChatCard::SignInOffer {
                card_id,
                provider,
                description,
            } => {
                let footer = div()
                    .flex()
                    .justify_end()
                    .child(
                        Button::new(SharedString::from(format!(
                            "chat-signin-offer-{pane_id}-{abs_idx}-{card_id}"
                        )))
                        .icon(IconName::LogIn)
                        .label(ctext::CARD_SIGNIN_BTN.get())
                        .primary()
                        .small()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_settings(
                                krill_app_core::settings::AdminTab::Accounts,
                                Some(window),
                                cx,
                            );
                        })),
                    )
                    .into_any_element();
                let body = (!description.is_empty()).then(|| {
                    div()
                        .mt_0p5()
                        .text_size(ui::TEXT_SM)
                        .text_color(muted)
                        .child(description.clone())
                        .into_any_element()
                });
                Self::render_chat_card_frame(
                    SharedString::from(format!("chat-signin-card-{pane_id}-{abs_idx}-{card_id}")),
                    "chat-sign-in-offer-card",
                    Some(card_avatar(IconName::KeyRound, palette.warning)),
                    ctext::CARD_SIGNIN_HEADING.get(),
                    None,
                    provider,
                    body,
                    Some(footer),
                    palette,
                )
            }
        }
    }
}

/// Answers that explain themselves (or run long) get a full row each, so what a choice means is
/// read before it is picked. Bare labels stay compact buttons on one wrapping line.
fn structured_options_need_rows(
    options: &[krill_proto::agent_history::ChatQuestionOption],
) -> bool {
    options
        .iter()
        .any(|o| !o.description.trim().is_empty() || o.label.chars().count() > 32)
}

/// Holds a structured prompt's answers. A long list scrolls so the card's own buttons stay put.
fn structured_prompt_options(pid: u32, rows: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(SharedString::from(format!(
            "chat-structured-prompt-options-{pid}"
        )))
        .w_full()
        .min_w_0()
        .flex()
        .gap_1p5()
        .map(|d| {
            if rows {
                d.flex_col().max_h(gpui::px(260.)).overflow_y_scroll()
            } else {
                d.flex_wrap()
            }
        })
}

/// The surface one reply stands on, apart from the canvas and its neighbours. It is the same
/// while the reply streams and once it has settled, so nothing moves when the turn ends.
fn message_card(
    palette: &ui::Palette,
    tags: Option<AnyElement>,
    body: impl gpui::IntoElement,
) -> gpui::Div {
    div()
        .debug_selector(|| "chat-message-card".into())
        .w_full()
        .min_w_0()
        .rounded(ui::RADIUS_LG)
        .border_1()
        .border_color(palette.chat_composer_border())
        .bg(palette.chat_composer_surface())
        .px_4()
        .py_3()
        .flex()
        .flex_col()
        .gap_2()
        .children(tags)
        .child(body)
}

fn structured_prompt_option(
    pid: u32,
    idx: usize,
    opt: &krill_proto::agent_history::ChatQuestionOption,
    rows: bool,
) -> Button {
    let btn = Button::new(SharedString::from(format!(
        "chat-structured-prompt-opt-{pid}-{idx}"
    )))
    .debug_selector(move || format!("chat-structured-prompt-option-{idx}"))
    .small();
    if !rows {
        return btn.label(opt.label.clone());
    }
    let description = opt.description.trim();
    let spoken = if description.is_empty() {
        opt.label.clone()
    } else {
        format!("{}, {description}", opt.label)
    };
    btn.accessibility_label(spoken)
        .flex_none()
        .w_full()
        .h_auto()
        .py_1p5()
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .items_start()
                .gap_0p5()
                .whitespace_normal()
                .text_align(gpui::TextAlign::Left)
                .child(
                    div()
                        .w_full()
                        .text_size(ui::TEXT_SM)
                        .child(opt.label.clone()),
                )
                .children((!description.is_empty()).then(|| {
                    div()
                        .debug_selector(move || {
                            format!("chat-structured-prompt-option-description-{idx}")
                        })
                        .w_full()
                        .text_size(ui::TEXT_XS)
                        .opacity(0.75)
                        .child(description.to_owned())
                })),
        )
}

/// A proposed bot's picture: one of the mascots, the same for the same proposal (Orca draws a
/// random mascot for it), which the bot keeps if it is created.
fn offer_avatar(offer: &krill_proto::bots::BotOffer) -> krill_bots_ui::bots::avatar::Avatar {
    use krill_bots_ui::bots::avatar::{Avatar, MASCOT_IDS};
    let seed = offer.offer_id.bytes().fold(0usize, |acc, b| {
        acc.wrapping_mul(31).wrapping_add(usize::from(b))
    });
    Avatar::from_fields(
        MASCOT_IDS.get(seed % MASCOT_IDS.len()).copied(),
        None,
        None,
        &offer.name,
    )
}

/// The mascot `offer_avatar` draws, as the avatar field a created bot stores.
pub(super) fn offer_mascot(offer: &krill_proto::bots::BotOffer) -> Option<String> {
    match offer_avatar(offer) {
        krill_bots_ui::bots::avatar::Avatar::Mascot { id, .. } => Some(id.to_owned()),
        _ => None,
    }
}

/// Normalizes a fenced code block info string and returns whether result-first compact mode should
/// collapse the block behind the "Show code" pill.
///
/// Standalone code replies (`has_prose == false`) and plain prose/markdown fences (`text`, `txt`,
/// `plaintext`, `markdown`, `md`, case-insensitive and tolerant of trailing attributes/commas) are
/// never hidden.
pub(super) fn should_hide_compact_code_block(has_prose: bool, lang: &str) -> bool {
    if !has_prose {
        return false;
    }
    let norm = lang
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_matches(',')
        .to_ascii_lowercase();
    !matches!(
        norm.as_str(),
        "text" | "txt" | "plaintext" | "markdown" | "md"
    )
}

/// Determines whether an exited bot chat session banner should resume via `StartBotSession` (Home)
/// rather than specific-session `Request::Resume` (secondary chat).
///
/// When `session_id` has already been removed from `active_bot.sessions` (e.g. after `ResetBotChat`),
/// treats it as `Home` unless `cached_bot` explicitly recorded it as a non-Home `Chat` session.
pub(super) fn is_exited_banner_home_session(
    active_bot: &krill_bots_ui::bots::SidebarBot,
    cached_bot: Option<&krill_bots_ui::bots::SidebarBot>,
    session_id: SessionId,
) -> bool {
    if active_bot
        .sessions
        .iter()
        .any(|s| s.session_id == session_id)
    {
        super::super::bot_section::is_bot_home_session_record(active_bot, session_id)
    } else {
        cached_bot
            .and_then(|b| b.sessions.iter().find(|s| s.session_id == session_id))
            .is_none_or(krill_bots_ui::bots::rpc::is_home_chat_session)
    }
}

/// Returns the owner's copyable/quotable words for a user chat item after stripping launch
/// preamble, onboarding kickoff instructions, sender tags, and quote wrappers.
pub(super) fn user_action_raw_text(text: &str) -> &str {
    let unwrapped = krill_proto::bots::strip_bot_prompt_wrappers(text).unwrap_or(text);
    super::selection_quote::typed_words(super::bot_rows::parse_prompt_sender_tag(unwrapped).1)
}

#[cfg(test)]
mod view_regression_tests {
    use super::*;
    use krill_app_core::hosts::HostId;
    use krill_bots_ui::bots::SidebarBot;
    use krill_proto::bots::{BotConfig, BotId, BotSessionKind, BotSessionSummary};

    fn sample_sidebar_bot(sessions: Vec<BotSessionSummary>) -> SidebarBot {
        let cfg = BotConfig::new(
            BotId::new("bot-home").unwrap(),
            "Home Bot",
            "claude",
            1_700_000_000_000,
        )
        .unwrap();
        let mut row = krill_bots_ui::bots::rpc::sidebar_snapshot(&[cfg], &[], &[], &sessions)
            .bots
            .remove(0);
        row.host = HostId::Local;
        row.sessions = sessions;
        row
    }

    fn summary(sid: u64, kind: BotSessionKind, live: bool) -> BotSessionSummary {
        BotSessionSummary {
            session_id: SessionId(sid),
            bot_id: BotId::new("bot-home").unwrap(),
            link_id: None,
            pid: 1000,
            live,
            working: false,
            label: String::new(),
            created_at_ms: 1_700_000_000_000,
            kind,
            last_error: None,
            last_message: None,
            last_activity_at_ms: 0,
            engine_mode: krill_proto::bots::BotEngineMode::Pty,
            lifecycle: krill_proto::bots::BotSessionLifecycle::Live,
            active_agent_id: None,
            staged_agent_id: None,
        }
    }

    #[test]
    fn compact_code_block_never_hides_standalone_shell_or_uppercase_text_markdown_fences() {
        for shell_lang in [
            "sh",
            "bash",
            "zsh",
            "shell",
            "powershell",
            "console",
            "rust",
            "",
        ] {
            assert!(
                !should_hide_compact_code_block(false, shell_lang),
                "standalone code reply ({shell_lang}) without prose must never be hidden"
            );
        }
        for prose_fence in [
            "text",
            "Text",
            "TEXT,",
            "txt",
            "PlainText",
            "markdown",
            "MARKDOWN",
            "MARKDOWN, title=note",
            "Md",
        ] {
            assert!(
                !should_hide_compact_code_block(true, prose_fence),
                "plain text / markdown fence ({prose_fence}) must stay visible even with prose"
            );
        }
        assert!(should_hide_compact_code_block(true, "bash"));
        assert!(should_hide_compact_code_block(true, "Rust"));
    }

    #[test]
    fn exited_banner_treats_removed_session_as_home_unless_cached_secondary_chat() {
        let reset_active = sample_sidebar_bot(Vec::new());
        let cached_home = sample_sidebar_bot(vec![summary(41, BotSessionKind::Home, true)]);
        assert!(
            is_exited_banner_home_session(&reset_active, Some(&cached_home), SessionId(41)),
            "session removed from bot.sessions after ResetBotChat must resume as Home"
        );
        assert!(
            is_exited_banner_home_session(&reset_active, None, SessionId(41)),
            "unknown removed session must default to Home StartBotSession recovery"
        );

        let cached_secondary = sample_sidebar_bot(vec![summary(42, BotSessionKind::Chat, false)]);
        assert!(
            !is_exited_banner_home_session(&reset_active, Some(&cached_secondary), SessionId(42)),
            "explicit secondary Chat record must still resume via specific-session Resume"
        );

        let active_with_both = sample_sidebar_bot(vec![
            summary(50, BotSessionKind::Home, true),
            summary(51, BotSessionKind::Chat, false),
        ]);
        assert!(is_exited_banner_home_session(
            &active_with_both,
            None,
            SessionId(50)
        ));
        assert!(!is_exited_banner_home_session(
            &active_with_both,
            None,
            SessionId(51)
        ));
    }

    #[cfg(unix)]
    #[gpui::test]
    fn streaming_and_standalone_shell_replies_keep_code_blocks_visible_in_chat_overlay(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::shell::chat::{ChatItem, ChatItemKind, ChatPollSnapshot};
        use krill_app_core::sidebar;
        use krill_proto::control::{AgentState, AgentStatus};

        struct MemSource(sidebar::Snapshot);
        impl sidebar::Source for MemSource {
            fn fetch(&self) -> std::io::Result<sidebar::Snapshot> {
                Ok(self.0.clone())
            }
        }

        let (shell, cx) = crate::shell::tests::open(
            cx,
            crate::shell::tests::state_path("chat-streaming-and-standalone-shell"),
        );
        let sid = SessionId(733);
        let now = std::time::Instant::now();
        let set_state =
            |shell: &gpui::Entity<Shell>, state: AgentState, cx: &mut gpui::VisualTestContext| {
                let snap = sidebar::Snapshot {
                    sessions: vec![sidebar::Session {
                        id: sid,
                        status: AgentStatus {
                            state,
                            agent: "claude".into(),
                            ..AgentStatus::UNKNOWN
                        },
                        worktree: None,
                        cwd: None,
                        account: None,
                    }],
                    ..sidebar::Snapshot::default()
                };
                cx.update(|_, cx| {
                    shell.update(cx, |s, cx| {
                        s.sidebar.update(cx, |b, cx| {
                            b.connect_source(std::sync::Arc::new(MemSource(snap)), cx);
                        });
                    });
                });
                cx.run_until_parked();
            };

        // 1. Streaming reply with prose + code block (`AgentState::Working` -> `stream_fade == true`)
        // must NOT hide the code block mid-stream.
        set_state(&shell, AgentState::Working, cx);
        cx.update(|_, cx| {
            shell.update(cx, |s, cx| {
                let pane = s.layout.focused().unwrap();
                s.layout.set_session(pane, sid);
                s.layout.set_chat_view(pane, true);
                s.apply_chat_poll_for_host_with_state(
                    sid,
                    HostId::Local,
                    ChatPollSnapshot {
                        agent: "claude".into(),
                        session_id: "sess-stream".into(),
                        transcript_path: "/tmp/stream.jsonl".into(),
                        bound: true,
                        reset: true,
                        items: vec![
                            ChatItem {
                                kind: ChatItemKind::User,
                                text: "상태 알려줘".into(),
                                ..Default::default()
                            },
                            ChatItem {
                                kind: ChatItemKind::Assistant,
                                text: "확인 중입니다.\n```bash\ngit status --short\n```".into(),
                                ..Default::default()
                            },
                        ],
                        next_offset: 2,
                        context_usage: None,
                    },
                    None,
                    AgentState::Working,
                    now,
                );
                cx.notify();
            });
        });
        cx.refresh().unwrap();
        assert!(
            cx.debug_bounds("chat-wrap-code").is_some(),
            "streaming assistant reply must keep code block visible instead of freezing it hidden"
        );

        // 2. Completed standalone shell block (`has_prose == false`, `AgentState::Done`) must NOT evaporate.
        set_state(&shell, AgentState::Done, cx);
        cx.update(|_, cx| {
            shell.update(cx, |s, cx| {
                s.apply_chat_poll_for_host_with_state(
                    sid,
                    HostId::Local,
                    ChatPollSnapshot {
                        agent: "claude".into(),
                        session_id: "sess-stream".into(),
                        transcript_path: "/tmp/stream.jsonl".into(),
                        bound: true,
                        reset: true,
                        items: vec![
                            ChatItem {
                                kind: ChatItemKind::User,
                                text: "실행할 명령만 줘".into(),
                                ..Default::default()
                            },
                            ChatItem {
                                kind: ChatItemKind::Assistant,
                                text: "```bash\ngit status --short\n```".into(),
                                ..Default::default()
                            },
                        ],
                        next_offset: 3,
                        context_usage: None,
                    },
                    None,
                    AgentState::Done,
                    now,
                );
                cx.notify();
            });
        });
        cx.refresh().unwrap();
        assert!(
            cx.debug_bounds("chat-wrap-code").is_some(),
            "completed standalone bash code reply without prose must remain visible"
        );
    }

    #[test]
    fn truncate_diff_display_line_caps_overlong_utf8_lines() {
        let short = "+let x = 1;";
        assert!(matches!(
            truncate_diff_display_line(short),
            std::borrow::Cow::Borrowed("+let x = 1;")
        ));

        let ascii_huge = format!("+{}", "a".repeat(50_000));
        let ascii_out = truncate_diff_display_line(&ascii_huge);
        assert!(ascii_out.len() < MAX_RENDERED_DIFF_LINE_BYTES + 64);
        assert!(ascii_out.contains("… (+"));

        let ko_huge = format!("+{}", "한글".repeat(10_000));
        let ko_out = truncate_diff_display_line(&ko_huge);
        assert!(ko_out.len() < MAX_RENDERED_DIFF_LINE_BYTES + 64);
        assert!(ko_out.starts_with("+한글"));
        assert!(ko_out.contains("bytes)"));
    }
}
