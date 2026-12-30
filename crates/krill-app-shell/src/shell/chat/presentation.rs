//! Conservative, local presentation of completed replies. Never alter transcript text.
use super::{ChatItemKind, SessionChatLog, body::ChatBodySegment, keywords, ui};
use gpui::{
    AnyElement, InteractiveElement as _, IntoElement as _, ParentElement as _, Styled as _, div,
    relative,
};

pub(super) fn code_requested(prompt: &str) -> bool {
    let prompt = prompt.to_ascii_lowercase();
    keywords::CODE_REQUEST_KEYWORDS
        .iter()
        .any(|needle| prompt.contains(needle))
}

/// Keep the complete lead section. Only fold at a heading boundary, never inside a
/// fence, a short reply, or a reply with an explicit warning or outstanding question.
pub(super) fn summary(text: &str) -> Option<&str> {
    if text.lines().count() < 12
        || text.contains("```")
        || text.contains("~~~")
        || text.contains('?')
    {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    if keywords::SUMMARY_CAVEAT_KEYWORDS
        .iter()
        .any(|s| lower.contains(s))
    {
        return None;
    }
    let mut offset = 0;
    let mut prose = 0;
    for line in text.split_inclusive('\n') {
        if prose >= 2 && (line.starts_with("## ") || line.starts_with("### ")) {
            return (text.get(offset..)?.lines().take(5).count() == 5)
                .then_some(text.get(..offset)?.trim_end());
        }
        if !line.trim().is_empty() && !line.starts_with(['#', '|']) && line.trim() != "---" {
            prose += 1;
        }
        offset += line.len();
    }
    None
}

#[derive(Debug, PartialEq)]
struct Metric<'a> {
    label: &'a str,
    raw: &'a str,
    value: f64,
}

fn cells(line: &str) -> Option<(&str, &str)> {
    let (a, b) = line
        .trim()
        .strip_prefix('|')?
        .strip_suffix('|')?
        .split_once('|')?;
    (!b.contains('|') && !a.trim().is_empty() && !b.trim().is_empty()).then(|| (a.trim(), b.trim()))
}

/// Require a complete two-column Markdown table, explicit identical units, and a
/// shared sign. Keep the original amounts, precision, labels and order on screen.
fn metrics(text: &str) -> Option<(String, Vec<Metric<'_>>)> {
    let mut lines = text.lines();
    let (name, unit_name) = cells(lines.next()?)?;
    if name.contains(['[', '*', '`', '<']) || unit_name.contains(['[', '*', '`', '<']) {
        return None;
    }
    let (a, b) = cells(lines.next()?)?;
    for sep in [a, b] {
        let dashes = sep.trim_matches(':');
        if dashes.len() < 3 || !dashes.bytes().all(|c| c == b'-') {
            return None;
        }
    }
    let mut rows = Vec::new();
    let mut unit = None;
    let mut negative = None;
    for line in lines {
        let (label, raw) = cells(line)?;
        if rows.len() >= 8 || label.contains(['[', '*', '`', '<']) || raw.len() > 24 {
            return None;
        }
        let unsigned = raw.strip_prefix(['-', '−', '+']).unwrap_or(raw);
        let (u, digits) = if let Some(rest) = unsigned.strip_prefix(['$', '€', '₩', '£']) {
            (unsigned.get(..unsigned.len() - rest.len())?, rest)
        } else {
            let split = unsigned.find(|c: char| !c.is_ascii_digit() && c != '.')?;
            let u = unsigned.get(split..)?.trim();
            if !keywords::METRIC_SUFFIX_UNITS.contains(&u) {
                return None;
            }
            (u, unsigned.get(..split)?)
        };
        if digits.is_empty()
            || !digits.bytes().all(|c| c.is_ascii_digit() || c == b'.')
            || *unit.get_or_insert(u) != u
        {
            return None;
        }
        let value = digits.parse::<f64>().ok()?;
        let neg = raw.starts_with(['-', '−']);
        if !value.is_finite() || (value != 0. && *negative.get_or_insert(neg) != neg) {
            return None;
        }
        rows.push(Metric {
            label,
            raw,
            value: if neg { -value } else { value },
        });
    }
    (rows.len() >= 2 && negative.is_some()).then(|| (format!("{name} / {unit_name}"), rows))
}

/// Only split a table at paragraph boundaries so Markdown around it keeps its semantics.
pub(super) fn split_comparisons(segments: &[ChatBodySegment]) -> Option<Vec<ChatBodySegment>> {
    let mut out = Vec::new();
    for (index, segment) in segments.iter().enumerate() {
        if let ChatBodySegment::Text(text) = segment
            && text.contains('|')
            && text.contains("\n\n")
        {
            let mut start = 0;
            let mut offset = 0;
            for paragraph in text.split("\n\n") {
                let end = offset + paragraph.len();
                if metrics(paragraph).is_some() {
                    if out.is_empty() {
                        out.extend_from_slice(&segments[..index]);
                    }
                    let prefix = text.get(start..offset)?.trim_end_matches('\n');
                    if !prefix.is_empty() {
                        out.push(ChatBodySegment::Text(prefix.to_owned().into()));
                    }
                    out.push(ChatBodySegment::Text(paragraph.to_owned().into()));
                    start = end;
                }
                offset = end + 2;
            }
            if start > 0 {
                let suffix = text.get(start..)?.trim_start_matches('\n');
                if !suffix.is_empty() {
                    out.push(ChatBodySegment::Text(suffix.to_owned().into()));
                }
                continue;
            }
        }
        if !out.is_empty() {
            out.push(segment.clone());
        }
    }
    (!out.is_empty()).then_some(out)
}

#[inline(never)]
pub(super) fn comparison(text: &str, palette: &ui::Palette) -> Option<AnyElement> {
    let (title, rows) = metrics(text)?;
    let max = rows.iter().map(|r| r.value.abs()).fold(0.0, f64::max);
    let negative = rows.iter().any(|r| r.value < 0.);
    let mut chart = div()
        .debug_selector(|| "chat-comparison".into())
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .rounded(ui::RADIUS_MD)
        .border_1()
        .border_color(palette.border)
        .child(
            div()
                .text_size(ui::TEXT_SM)
                .text_color(palette.muted_foreground)
                .child(title),
        );
    for row in rows {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "normalized layout fraction in [0,1]"
        )]
        let width = (row.value.abs() / max) as f32;
        let mut track = div()
            .w_full()
            .flex()
            .rounded_full()
            .bg(palette.muted)
            .h_1p5();
        if negative {
            track = track.justify_end();
        }
        chart = chart.child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .text_size(ui::TEXT_SM)
                        .child(div().flex_1().min_w_0().child(row.label.to_owned()))
                        .child(div().flex_none().child(row.raw.to_owned())),
                )
                .child(
                    track.child(
                        div()
                            .rounded_full()
                            .h_full()
                            .w(relative(width))
                            .bg(palette.muted_foreground),
                    ),
                ),
        );
    }
    Some(chart.into_any_element())
}

#[derive(serde::Deserialize)]
pub(super) struct PlanStep {
    #[serde(alias = "content")]
    pub step: String,
    pub status: String,
}

pub(super) fn active_plan(log: &SessionChatLog) -> Option<Vec<PlanStep>> {
    #[derive(serde::Deserialize)]
    struct Plan {
        #[serde(alias = "todos")]
        plan: Vec<PlanStep>,
    }
    let (index, call) = log
        .items
        .iter()
        .enumerate()
        .rev()
        .take_while(|(_, i)| i.kind != ChatItemKind::User || super::work_run::is_task_row(i))
        .find(|(_, i)| {
            i.kind == ChatItemKind::ToolCall
                && (i.tool_name == "update_plan" || i.tool_name.eq_ignore_ascii_case("TodoWrite"))
        })?;
    if call.is_error
        || log.items[index + 1..].iter().any(|item| {
            item.kind == ChatItemKind::ToolResult && item.is_error && item.tool_id == call.tool_id
        })
    {
        return None;
    }
    let plan = serde_json::from_str::<Plan>(&call.text).ok()?.plan;
    if plan.is_empty()
        || plan.len() > 32
        || plan.iter().any(|s| {
            s.step.trim().is_empty()
                || !matches!(s.status.as_str(), "completed" | "pending" | "in_progress")
        })
    {
        return None;
    }
    Some(plan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::chat::ChatItem;
    use std::sync::Arc;

    #[test]
    fn comparisons_require_consistent_units_signs_and_whole_rows() {
        let table = "|구분|손익|\n|---|---:|\n|거래|−$12.40|\n|보유|-$20|";
        let (title, rows) = metrics(table).unwrap();
        assert_eq!(title, "구분 / 손익");
        assert_eq!(rows[0].raw, "−$12.40");
        assert!((rows[1].value + 20.).abs() < f64::EPSILON);
        for bad in ["-$1,2", "$20", "-20원", "-20", "-$NaN", "-$20 | 5", "-$20%"] {
            assert!(metrics(&table.replace("-$20", bad)).is_none(), "{bad}");
        }
        assert!(metrics(&format!("{table}\n설명")).is_none());
    }

    #[test]
    fn summary_keeps_first_section_and_does_not_hide_caveats() {
        let report = format!("결론\n근거\n\n## 상세\n{}", "내역\n".repeat(10));
        assert_eq!(summary(&report), Some("결론\n근거"));
        for suffix in ["주의", "확인 필요", "Failed", "질문?", "```"] {
            assert_eq!(summary(&format!("{report}{suffix}")), None);
        }
        assert!(code_requested("파이썬 코드를 보여줘"));
        assert!(!code_requested("이 문장을 고쳐줘"));
    }

    #[test]
    fn plans_are_scoped_to_one_request_and_never_invented() {
        let mut log = SessionChatLog::default();
        let item = |kind, name: &str, text: &str| {
            Arc::new(ChatItem {
                kind,
                tool_name: name.into(),
                text: text.into(),
                ..Default::default()
            })
        };
        log.items.push(item(
            ChatItemKind::ToolCall,
            "TodoWrite",
            r#"{"todos":[{"content":"확인","status":"completed"}]}"#,
        ));
        assert_eq!(active_plan(&log).unwrap()[0].step, "확인");
        log.items.push(item(ChatItemKind::User, "", "new"));
        assert!(active_plan(&log).is_none());
        log.items.push(item(
            ChatItemKind::ToolCall,
            "update_plan",
            r#"{"plan":[{"step":"Review","status":"in_progress"}]}"#,
        ));
        assert_eq!(active_plan(&log).unwrap()[0].step, "Review");
        log.items
            .push(item(ChatItemKind::ToolCall, "update_plan", "truncated"));
        assert!(active_plan(&log).is_none());
    }

    #[gpui::test]
    fn comparison_row_label_flex_1_keeps_value_within_narrow_card_bounds(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{IntoElement, Render, Window, px};

        struct Probe(&'static str);
        impl Render for Probe {
            fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
                let palette = ui::palette(cx);
                div()
                    .w(px(220.))
                    .flex()
                    .flex_col()
                    .children(comparison(self.0, palette))
            }
        }

        cx.update(|cx| {
            gpui_component::init(cx);
            ui::apply(gpui_component::ThemeMode::Dark, cx);
        });
        let table = "|항목|금액|\n|---|---:|\n|매우 긴 비교 항목 라벨 텍스트로 우측 금액을 밀어내지 않아야 함|$1240|\n|보유|$320|";
        let (_, vcx) = cx.add_window_view(|_, _| Probe(table));
        vcx.refresh().unwrap();
        let bounds = vcx
            .debug_bounds("chat-comparison")
            .expect("comparison card rendered");
        assert!(
            bounds.size.width <= px(220.5),
            "comparison card must stay within narrow parent width: {:?}",
            bounds.size
        );
    }
}
