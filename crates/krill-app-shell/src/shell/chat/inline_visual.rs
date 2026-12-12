//! Chat inline visuals: charts (`chart`/`krill-chart`/`xychart-beta`),
//! Mermaid diagrams (`mermaid`), and HTML/SVG previews (`svg`/`html-visual`/`krill-visual`)
//! with a Visual/Source toggle and local-only browser open.

use std::collections::HashMap;
use std::hash::{Hash as _, Hasher as _};
use std::sync::Arc;

use gpui::{
    AnyElement, Context, Hsla, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, div, px, relative,
};
use gpui_component::Sizable as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_kit_assets::IconName;
use krill_app_core::i18n::catalog::{chat as ctext, editor as etext};
use krill_app_core::ui;
use krill_proto::SessionId;

use super::super::{PaneId, Shell};
use super::{ChatKey, code_view};

pub(super) const MAX_INLINE_VISUAL_BYTES: usize = 64 * 1024;
const MAX_LOCAL_VISUAL_EXPORT_BYTES: usize = 256 * 1024;
const MAX_INLINE_VISUAL_CACHE_ENTRIES: usize = 256;
const MAX_MERMAID_LABEL_CHARS: usize = 80;
const MAX_CHART_ITEMS: usize = 24;
const MAX_MERMAID_NODES: usize = 32;
const MAX_MERMAID_EDGES: usize = 40;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ChartOrientation {
    Horizontal,
    Vertical,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct ChartDatum {
    pub label: String,
    pub value: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct ChartVisual {
    pub title: Option<String>,
    pub orientation: ChartOrientation,
    pub unit: Option<String>,
    pub items: Vec<ChartDatum>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MermaidKind {
    Flowchart,
    Sequence,
    State,
    Generic,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MermaidNode {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MermaidEdge {
    pub from: String,
    pub to: String,
    pub label: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MermaidVisual {
    pub kind: MermaidKind,
    pub title: Option<String>,
    pub nodes: Vec<MermaidNode>,
    pub edges: Vec<MermaidEdge>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HtmlVisualKind {
    Svg,
    Html,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct HtmlVisual {
    pub kind: HtmlVisualKind,
    pub title: Option<String>,
    pub summary: String,
    pub line_count: usize,
    pub element_tags: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum InlineVisual {
    Chart(ChartVisual),
    Mermaid(MermaidVisual),
    Html(HtmlVisual),
}

fn normalized_fence_tag(lang: &str) -> String {
    lang.split(|c: char| c.is_whitespace() || c == ',' || c == ';')
        .next()
        .unwrap_or("")
        .trim_matches(|c: char| matches!(c, '{' | '}' | '`' | '"' | '\''))
        .trim()
        .to_ascii_lowercase()
}

fn truncate_label(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if max_chars == 0 {
        return String::new();
    }
    let mut chars = trimmed.chars();
    let mut out = String::new();
    for _ in 0..max_chars {
        match chars.next() {
            Some(ch) => out.push(ch),
            None => return out,
        }
    }
    if chars.next().is_some() {
        out.pop();
        out.push('…');
    }
    out
}

/// Parses a fenced code block into an inline visual card if the fence tag matches a supported
/// visual type (`chart`, `krill-chart`, `xychart-beta`, `mermaid`, `svg`, `html-visual`, `krill-visual`).
pub(super) fn parse_inline_visual(lang: &str, code: &str) -> Option<InlineVisual> {
    if code.len() > MAX_INLINE_VISUAL_BYTES {
        return None;
    }
    let tag = normalized_fence_tag(lang);
    let trimmed = code.trim();
    if trimmed.is_empty() {
        return None;
    }
    match tag.as_str() {
        "chart" | "krill-chart" | "xychart-beta" | "xychart" => {
            parse_chart(trimmed).map(InlineVisual::Chart)
        }
        "mermaid" => {
            // Support xychart-beta blocks authored inside ```mermaid fences as native charts too.
            let first = trimmed
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with("%%"))
                .unwrap_or("");
            if first.to_ascii_lowercase().starts_with("xychart")
                && let Some(chart) = parse_chart(trimmed)
            {
                return Some(InlineVisual::Chart(chart));
            }
            parse_mermaid(trimmed).map(InlineVisual::Mermaid)
        }
        "svg" => parse_html_visual(trimmed, HtmlVisualKind::Svg).map(InlineVisual::Html),
        "html-visual" | "krill-visual" => {
            parse_html_visual(trimmed, HtmlVisualKind::Html).map(InlineVisual::Html)
        }
        _ => None,
    }
}

fn parse_number_and_unit(raw: &str) -> Option<(f64, Option<String>)> {
    let trimmed = raw.trim().trim_matches(',');
    if trimmed.is_empty() {
        return None;
    }
    let mut num_end = 0usize;
    let mut saw_digit = false;
    for (idx, ch) in trimmed.char_indices() {
        if ch.is_ascii_digit() {
            saw_digit = true;
            num_end = idx + ch.len_utf8();
        } else if ch == '.' || (ch == '-' && idx == 0) || ch == ',' || ch == '_' {
            num_end = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    if !saw_digit {
        return None;
    }
    let num_part = trimmed.get(..num_end)?.replace([',', '_'], "");
    let value: f64 = num_part.parse().ok()?;
    if !value.is_finite() {
        return None;
    }
    let unit = trimmed
        .get(num_end..)
        .map(str::trim)
        .filter(|u| !u.is_empty() && u.len() <= 12)
        .map(str::to_owned);
    Some((value, unit))
}

fn parse_bracket_list(raw: &str) -> Vec<String> {
    let Some(open) = raw.find('[') else {
        return Vec::new();
    };
    let Some(close) = raw.rfind(']') else {
        return Vec::new();
    };
    if close <= open {
        return Vec::new();
    }
    let inner = raw.get(open + 1..close).unwrap_or("");
    inner
        .split(',')
        .map(|part| part.trim().trim_matches('"').trim_matches('\'').trim())
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

fn parse_chart_json(code: &str) -> Option<ChartVisual> {
    let val = serde_json::from_str::<serde_json::Value>(code).ok()?;
    let mut title = None;
    let mut unit = None;
    let mut orientation = ChartOrientation::Horizontal;
    let mut items = Vec::new();

    if let Some(arr) = val.as_array() {
        for entry in arr.iter().take(MAX_CHART_ITEMS) {
            if let Some((label, value)) = json_datum(entry) {
                items.push(ChartDatum { label, value });
            }
        }
    } else if let Some(obj) = val.as_object() {
        title = obj
            .get("title")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        unit = obj
            .get("unit")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if let Some(kind) = obj
            .get("orientation")
            .or_else(|| obj.get("type"))
            .and_then(serde_json::Value::as_str)
        {
            let lower = kind.to_ascii_lowercase();
            if lower == "vertical" || lower == "column" || lower == "columns" {
                orientation = ChartOrientation::Vertical;
            }
        }
        if let Some(series) = obj
            .get("data")
            .or_else(|| obj.get("series"))
            .or_else(|| obj.get("items"))
            .and_then(serde_json::Value::as_array)
        {
            for entry in series.iter().take(MAX_CHART_ITEMS) {
                if let Some((label, value)) = json_datum(entry) {
                    items.push(ChartDatum { label, value });
                }
            }
        } else if let (Some(labels), Some(values)) = (
            obj.get("labels").and_then(serde_json::Value::as_array),
            obj.get("values").and_then(serde_json::Value::as_array),
        ) {
            for (l, v) in labels.iter().zip(values.iter()).take(MAX_CHART_ITEMS) {
                let label = l
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let value = v.as_f64().filter(|n| n.is_finite());
                if let (Some(label), Some(value)) = (label, value) {
                    items.push(ChartDatum { label, value });
                }
            }
        }
    }

    if items.is_empty() {
        return None;
    }
    Some(ChartVisual {
        title,
        orientation,
        unit,
        items,
    })
}

fn json_datum(entry: &serde_json::Value) -> Option<(String, f64)> {
    let obj = entry.as_object()?;
    let label = obj
        .get("label")
        .or_else(|| obj.get("name"))
        .or_else(|| obj.get("x"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_owned();
    let value = obj
        .get("value")
        .or_else(|| obj.get("y"))
        .or_else(|| obj.get("count"))
        .and_then(serde_json::Value::as_f64)
        .filter(|n| n.is_finite())?;
    Some((label, value))
}

fn parse_xychart(code: &str) -> Option<ChartVisual> {
    let mut title = None;
    let mut labels = Vec::new();
    let mut values = Vec::new();
    let mut orientation = ChartOrientation::Vertical;

    for raw in code.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("%%") {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("xychart") {
            if lower.contains("horizontal") {
                orientation = ChartOrientation::Horizontal;
            }
            continue;
        }
        if let Some(rest) = line
            .strip_prefix("title ")
            .or_else(|| line.strip_prefix("Title "))
        {
            let cleaned = rest.trim().trim_matches('"').trim_matches('\'').trim();
            if !cleaned.is_empty() {
                title = Some(cleaned.to_owned());
            }
        } else if lower.starts_with("x-axis") {
            let parsed = parse_bracket_list(line);
            if !parsed.is_empty() {
                labels = parsed;
            }
        } else if lower.starts_with("bar ") || lower.starts_with("line ") {
            let parsed = parse_bracket_list(line);
            for item in parsed {
                if let Some((v, _)) = parse_number_and_unit(&item) {
                    values.push(v);
                }
            }
        }
    }

    if values.is_empty() {
        return None;
    }
    let mut items = Vec::with_capacity(values.len().min(MAX_CHART_ITEMS));
    for (idx, value) in values.into_iter().take(MAX_CHART_ITEMS).enumerate() {
        let label = labels
            .get(idx)
            .cloned()
            .unwrap_or_else(|| format!("#{}", idx + 1));
        items.push(ChartDatum { label, value });
    }
    Some(ChartVisual {
        title,
        orientation,
        unit: None,
        items,
    })
}

fn parse_chart(code: &str) -> Option<ChartVisual> {
    if code.starts_with('{') || code.starts_with('[') {
        return parse_chart_json(code);
    }
    let lower_code = code.to_ascii_lowercase();
    if (lower_code.contains("xychart") || lower_code.contains("x-axis"))
        && let Some(chart) = parse_xychart(code)
    {
        return Some(chart);
    }

    let mut title = None;
    let mut unit = None;
    let mut orientation = ChartOrientation::Horizontal;
    let mut items = Vec::new();

    for raw in code.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("//") || line.starts_with("%%") {
            continue;
        }
        if let Some(heading) = line.strip_prefix('#') {
            let clean = heading.trim_start_matches('#').trim();
            if !clean.is_empty() && title.is_none() {
                title = Some(clean.to_owned());
            }
            continue;
        }
        let cleaned = line.trim_start_matches(['-', '*', '•']).trim();
        let Some((left, right)) = cleaned.split_once(':') else {
            continue;
        };
        let key = left.trim().trim_matches('"').trim_matches('\'');
        let val_str = right.trim();
        if key.eq_ignore_ascii_case("title") {
            let t = val_str.trim_matches('"').trim_matches('\'').trim();
            if !t.is_empty() {
                title = Some(t.to_owned());
            }
            continue;
        }
        if key.eq_ignore_ascii_case("unit") {
            let u = val_str.trim_matches('"').trim_matches('\'').trim();
            if !u.is_empty() {
                unit = Some(u.to_owned());
            }
            continue;
        }
        if key.eq_ignore_ascii_case("orientation") || key.eq_ignore_ascii_case("type") {
            let lower = val_str.to_ascii_lowercase();
            if lower.contains("vertical") || lower.contains("column") {
                orientation = ChartOrientation::Vertical;
            }
            continue;
        }
        if !key.is_empty()
            && items.len() < MAX_CHART_ITEMS
            && let Some((value, parsed_unit)) = parse_number_and_unit(val_str)
        {
            if unit.is_none() {
                unit = parsed_unit;
            }
            items.push(ChartDatum {
                label: key.to_owned(),
                value,
            });
        }
    }

    if items.is_empty() {
        None
    } else {
        Some(ChartVisual {
            title,
            orientation,
            unit,
            items,
        })
    }
}

fn parse_node_token(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim().trim_end_matches(';').trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed == "[*]" {
        return Some(("[*]".to_owned(), "[*]".to_owned()));
    }
    for (open, close) in [
        ("([", "])"),
        ("((", "))"),
        ("[[", "]]"),
        ("{{", "}}"),
        ("(", ")"),
        ("[", "]"),
        ("{", "}"),
    ] {
        if let Some(open_idx) = trimmed.find(open)
            && trimmed.ends_with(close)
            && trimmed.len() > open_idx + open.len() + close.len()
        {
            let id = trimmed.get(..open_idx)?.trim();
            let inner = trimmed
                .get(open_idx + open.len()..trimmed.len() - close.len())?
                .trim()
                .trim_matches('"')
                .trim_matches('\'')
                .trim();
            if !id.is_empty() {
                let label = if inner.is_empty() { id } else { inner };
                return Some((id.to_owned(), label.to_owned()));
            }
        }
    }
    let clean_id = trimmed.trim_matches('"').trim_matches('\'').trim();
    if clean_id.is_empty() {
        None
    } else {
        Some((clean_id.to_owned(), clean_id.to_owned()))
    }
}

fn register_mermaid_node(
    nodes: &mut Vec<MermaidNode>,
    index: &mut HashMap<String, usize>,
    id: String,
    label: &str,
) -> String {
    let label = truncate_label(label, MAX_MERMAID_LABEL_CHARS);
    let fallback_id_label = truncate_label(&id, MAX_MERMAID_LABEL_CHARS);
    if let Some(&pos) = index.get(&id) {
        if let Some(existing) = nodes.get_mut(pos)
            && existing.label == fallback_id_label
            && label != fallback_id_label
        {
            existing.label = label;
        }
        return id;
    }
    if nodes.len() < MAX_MERMAID_NODES {
        let pos = nodes.len();
        index.insert(id.clone(), pos);
        nodes.push(MermaidNode {
            id: id.clone(),
            label,
        });
    }
    id
}

fn split_mermaid_edge(line: &str) -> Option<(&str, Option<String>, &str)> {
    // Pattern 1: `A -- label --> B` or `A -. label .-> B` or `A == label ==> B`
    for (prefix, suffix) in [(" -- ", " --> "), (" -. ", " .-> "), (" == ", " ==> ")] {
        if let Some(start) = line.find(prefix)
            && let Some(rel_end) = line
                .get(start + prefix.len()..)
                .and_then(|s| s.find(suffix))
        {
            let left = line.get(..start)?;
            let label = line
                .get(start + prefix.len()..start + prefix.len() + rel_end)?
                .trim();
            let right = line.get(start + prefix.len() + rel_end + suffix.len()..)?;
            return Some((left, (!label.is_empty()).then(|| label.to_owned()), right));
        }
    }

    // Pattern 2: Standard connectors (longest first) with optional `|label|` on the right.
    for connector in ["-->>", "->>", "-.->", "==>", "-->", "->", "---"] {
        if let Some(pos) = line.find(connector) {
            let left = line.get(..pos)?;
            let mut right = line.get(pos + connector.len()..)?.trim();
            let mut label = None;
            if let Some(rest) = right.strip_prefix('|')
                && let Some(end_pipe) = rest.find('|')
            {
                let lbl = rest.get(..end_pipe)?.trim();
                if !lbl.is_empty() {
                    label = Some(lbl.to_owned());
                }
                right = rest.get(end_pipe + 1..)?.trim();
            }
            return Some((left, label, right));
        }
    }
    None
}

fn parse_mermaid(code: &str) -> Option<MermaidVisual> {
    let mut kind = MermaidKind::Generic;
    let mut title = None;
    let mut nodes: Vec<MermaidNode> = Vec::new();
    let mut node_index: HashMap<String, usize> = HashMap::new();
    let mut edges: Vec<MermaidEdge> = Vec::new();

    for raw in code.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("%%") {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("flowchart") || lower.starts_with("graph") {
            kind = MermaidKind::Flowchart;
            continue;
        }
        if lower.starts_with("sequencediagram") {
            kind = MermaidKind::Sequence;
            continue;
        }
        if lower.starts_with("statediagram") {
            kind = MermaidKind::State;
            continue;
        }
        if let Some(rest) = line.strip_prefix("title:") {
            let t = rest.trim();
            if !t.is_empty() {
                title = Some(truncate_label(t, MAX_MERMAID_LABEL_CHARS));
            }
            continue;
        }
        if lower.starts_with("subgraph ")
            || lower == "end"
            || lower.starts_with("style ")
            || lower.starts_with("classdef ")
            || lower.starts_with("class ")
            || lower.starts_with("linkstyle ")
            || lower.starts_with("direction ")
            || lower.starts_with("note ")
            || lower.starts_with("activate ")
            || lower.starts_with("deactivate ")
        {
            continue;
        }

        // Sequence participant/actor declarations: `participant A as Client`
        if lower.starts_with("participant ") || lower.starts_with("actor ") {
            let rest = line.split_once(' ').map_or("", |(_, r)| r).trim();
            if let Some((id_part, label_part)) = rest.split_once(" as ") {
                register_mermaid_node(
                    &mut nodes,
                    &mut node_index,
                    id_part.trim().to_owned(),
                    label_part.trim(),
                );
            } else if !rest.is_empty() {
                register_mermaid_node(&mut nodes, &mut node_index, rest.to_owned(), rest);
            }
            continue;
        }

        // State alias: `state "Waiting" as wait`
        if lower.starts_with("state ")
            && let Some((lhs, rhs)) = line.split_once(" as ")
        {
            let label = lhs
                .trim_start_matches("state ")
                .trim()
                .trim_matches('"')
                .trim();
            let id = rhs.trim();
            if !id.is_empty() && !label.is_empty() {
                register_mermaid_node(&mut nodes, &mut node_index, id.to_owned(), label);
                continue;
            }
        }

        // Sequence / State message edge: `A ->> B: message` or `A --> B: trigger`
        if let Some((left_raw, inline_label, right_raw)) = split_mermaid_edge(line) {
            let (right_node_raw, trailing_label) =
                if let Some((target, msg)) = right_raw.split_once(':') {
                    let msg_clean = msg.trim();
                    (
                        target.trim(),
                        (!msg_clean.is_empty()).then(|| msg_clean.to_owned()),
                    )
                } else {
                    (right_raw.trim(), None)
                };
            if let (Some((from_id, from_label)), Some((to_id, to_label))) =
                (parse_node_token(left_raw), parse_node_token(right_node_raw))
            {
                let from = register_mermaid_node(&mut nodes, &mut node_index, from_id, &from_label);
                let to = register_mermaid_node(&mut nodes, &mut node_index, to_id, &to_label);
                if edges.len() < MAX_MERMAID_EDGES {
                    edges.push(MermaidEdge {
                        from,
                        to,
                        label: inline_label
                            .or(trailing_label)
                            .map(|l| truncate_label(&l, MAX_MERMAID_LABEL_CHARS)),
                    });
                }
            }
            continue;
        }

        // Standalone node declaration: `A[Start]`
        if (line.contains('[') || line.contains('(') || line.contains('{'))
            && let Some((id, label)) = parse_node_token(line)
        {
            register_mermaid_node(&mut nodes, &mut node_index, id, &label);
        }
    }

    if nodes.is_empty() && edges.is_empty() {
        return None;
    }
    Some(MermaidVisual {
        kind,
        title,
        nodes,
        edges,
    })
}

fn extract_tag_text(code: &str, tag: &str) -> Option<String> {
    let lower = code.to_ascii_lowercase();
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let open_pos = lower.find(&open)?;
    let after_open = code.get(open_pos + open.len()..)?;
    let gt_rel = after_open.find('>')?;
    let content_start = open_pos + open.len() + gt_rel + 1;
    let close_rel = lower.get(content_start..)?.find(&close)?;
    let inner = code.get(content_start..content_start + close_rel)?.trim();
    let cleaned = strip_html_tags(inner);
    let collapsed = collapse_whitespace(&cleaned);
    (!collapsed.is_empty()).then_some(collapsed)
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        if ch == '<' {
            in_tag = true;
            out.push(' ');
        } else if ch == '>' {
            in_tag = false;
        } else if !in_tag {
            out.push(ch);
        }
    }
    out
}

fn collapse_whitespace(input: &str) -> String {
    let mut out = String::new();
    let mut prev_ws = true;
    for ch in input.chars() {
        if ch.is_whitespace() {
            prev_ws = true;
            continue;
        }
        if prev_ws && !out.is_empty() {
            out.push(' ');
        }
        out.push(ch);
        prev_ws = false;
    }
    out
}

fn parse_html_visual(code: &str, kind: HtmlVisualKind) -> Option<HtmlVisual> {
    let trimmed = code.trim();
    if trimmed.is_empty() {
        return None;
    }
    let title = extract_tag_text(trimmed, "title")
        .or_else(|| extract_tag_text(trimmed, "h1"))
        .or_else(|| extract_tag_text(trimmed, "h2"));

    let lower = trimmed.to_ascii_lowercase();
    let mut element_tags = Vec::new();
    for tag in [
        "svg", "canvas", "table", "chart", "style", "script", "path", "rect", "circle",
    ] {
        if lower.contains(&format!("<{tag}")) {
            element_tags.push(tag.to_owned());
        }
    }

    let stripped = collapse_whitespace(&strip_html_tags(trimmed));
    let mut summary = String::new();
    for (idx, ch) in stripped.chars().enumerate() {
        if idx >= 140 {
            summary.push('…');
            break;
        }
        summary.push(ch);
    }

    Some(HtmlVisual {
        kind,
        title,
        summary,
        line_count: trimmed.lines().count(),
        element_tags,
    })
}

fn format_metric_value(value: f64, unit: Option<&str>) -> String {
    let formatted = if (value - value.round()).abs() < 1e-6 {
        format!("{:.0}", value.round())
    } else {
        format!("{value:.1}")
    };
    match unit {
        Some(u) if !u.is_empty() => format!("{formatted}{u}"),
        _ => formatted,
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "Normalized chart bar ratio in [0.0, 1.0] fits cleanly in f32."
)]
fn normalized_bar_ratio(value: f64, max_val: f64, min_ratio: f32) -> f32 {
    ((value.max(0.0) / max_val) as f32).clamp(min_ratio, 1.0)
}

fn chart_bar_palette(palette: &ui::Palette, idx: usize) -> Hsla {
    let tones = [
        palette.sidebar_primary,
        palette.preserve,
        palette.success,
        palette.warning,
        palette.agent_question,
    ];
    tones[idx % tones.len()]
}

fn escape_html_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn wrap_visual_html(kind: HtmlVisualKind, raw: &str, title: Option<&str>) -> String {
    if kind == HtmlVisualKind::Html && raw.to_ascii_lowercase().contains("<html") {
        return raw.to_owned();
    }
    let page_title = escape_html_text(title.unwrap_or("Krill Visual"));
    format!(
        "<!doctype html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n<title>{page_title}</title>\n<style>body{{margin:24px;font-family:-apple-system,BlinkMacSystemFont,sans-serif;background:#0b0d13;color:#fafafa;display:flex;justify-content:center;}}</style>\n</head>\n<body>\n{raw}\n</body>\n</html>\n"
    )
}

pub(super) struct VisualBlockCtx<'a> {
    pub pane: PaneId,
    pub session: SessionId,
    pub key: &'a ChatKey,
    pub abs_idx: usize,
    pub code_idx: usize,
    pub epoch: u64,
    pub lang: &'a str,
    pub code: &'a SharedString,
    pub palette: &'a ui::Palette,
}

impl Shell {
    /// Memoizes inline visual parsing per `(key, abs_idx, code_idx)` while `log.content_stamp()`
    /// stays unchanged so scrolling and timer ticks never re-parse JSON/mermaid/HTML blocks.
    pub(super) fn cached_inline_visual(
        &mut self,
        key: &ChatKey,
        abs_idx: usize,
        code_idx: usize,
        lang: &str,
        code: &str,
    ) -> Option<Arc<InlineVisual>> {
        let Some(stamp) = self
            .chat
            .logs
            .get(key)
            .map(super::SessionChatLog::content_stamp)
        else {
            return parse_inline_visual(lang, code).map(Arc::new);
        };
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        code.hash(&mut hasher);
        let code_hash = hasher.finish();
        let cache_entry = self
            .chat
            .inline_visual_cache
            .entry(key.clone())
            .or_insert_with(|| (stamp, HashMap::new()));
        if cache_entry.0 != stamp {
            cache_entry.0 = stamp;
            cache_entry.1.clear();
        }
        if let Some((cached_lang, cached_len, cached_hash, cached_visual)) =
            cache_entry.1.get(&(abs_idx, code_idx))
            && cached_lang == lang
            && *cached_len == code.len()
            && *cached_hash == code_hash
        {
            return cached_visual.clone();
        }
        let parsed = parse_inline_visual(lang, code).map(Arc::new);
        if cache_entry.1.len() >= MAX_INLINE_VISUAL_CACHE_ENTRIES {
            cache_entry.1.clear();
        }
        cache_entry.1.insert(
            (abs_idx, code_idx),
            (lang.to_owned(), code.len(), code_hash, parsed.clone()),
        );
        parsed
    }

    /// Writes the HTML/SVG visual to a local file on the background executor (capped at 256 KiB)
    /// and opens it locally with the system viewer/browser. Never publicly uploads to Artifacts.
    fn open_inline_visual_locally(
        &mut self,
        kind: HtmlVisualKind,
        title: Option<&str>,
        code: &str,
        cx: &mut Context<Self>,
    ) {
        if code.len() > MAX_LOCAL_VISUAL_EXPORT_BYTES {
            return;
        }
        let html = wrap_visual_html(kind, code, title);
        if html.len() > MAX_LOCAL_VISUAL_EXPORT_BYTES {
            return;
        }
        let Some(state_dir) = self.state_dir(cx) else {
            return;
        };
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        html.hash(&mut hasher);
        let hash = hasher.finish();
        let visuals_dir = state_dir.join("chat-visuals");
        let file_path = visuals_dir.join(format!("visual-{hash:016x}.html"));
        cx.spawn(async move |this, cx| {
            let wrote = cx
                .background_executor()
                .spawn(async move {
                    std::fs::create_dir_all(&visuals_dir)?;
                    std::fs::write(&file_path, html.as_bytes())?;
                    Ok::<std::path::PathBuf, std::io::Error>(file_path)
                })
                .await;
            if let Ok(path) = wrote {
                this.update(cx, |this, cx| {
                    #[cfg(test)]
                    {
                        this.chat.opened_system_paths.push(path);
                        let _ = cx;
                    }
                    #[cfg(not(test))]
                    {
                        let _ = this;
                        krill_app_core::file_format::open_local_with_system(&path, cx);
                    }
                })
                .ok();
            }
        })
        .detach();
    }

    #[inline(never)]
    pub(super) fn render_inline_visual_block(
        &self,
        visual: &InlineVisual,
        ctx: &VisualBlockCtx<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pane = ctx.pane;
        let session = ctx.session;
        let key = ctx.key;
        let abs_idx = ctx.abs_idx;
        let code_idx = ctx.code_idx;
        let epoch = ctx.epoch;
        let lang = ctx.lang;
        let code = ctx.code;
        let palette = ctx.palette;
        let source_mode = self
            .chat
            .logs
            .get(key)
            .is_some_and(|log| log.is_visual_source_mode(abs_idx, code_idx));
        let is_copied = self.chat.copied_code.as_ref().is_some_and(|(k, target)| {
            k == key && target.abs_idx == abs_idx && target.block_idx == code_idx
        });

        let (header_icon, title_text, meta_text) = match visual {
            InlineVisual::Chart(chart) => (
                IconName::Activity,
                chart
                    .title
                    .clone()
                    .unwrap_or_else(|| ctext::VISUAL_CHART_LABEL.get().to_owned()),
                ctext::VISUAL_SERIES_ITEMS.format(&[("n", &chart.items.len().to_string())]),
            ),
            InlineVisual::Mermaid(mermaid) => (
                IconName::GitGraph,
                mermaid
                    .title
                    .clone()
                    .unwrap_or_else(|| ctext::VISUAL_DIAGRAM_LABEL.get().to_owned()),
                ctext::VISUAL_NODES_EDGES.format(&[
                    ("nodes", &mermaid.nodes.len().to_string()),
                    ("edges", &mermaid.edges.len().to_string()),
                ]),
            ),
            InlineVisual::Html(html) => (
                IconName::LayoutGrid,
                html.title
                    .clone()
                    .unwrap_or_else(|| ctext::VISUAL_PREVIEW_LABEL.get().to_owned()),
                ctext::VISUAL_HTML_SUMMARY.format(&[("lines", &html.line_count.to_string())]),
            ),
        };

        let toggle_btn = Button::new(SharedString::from(format!(
            "chat-visual-toggle-{}-{abs_idx}-{code_idx}",
            pane.get()
        )))
        .debug_selector(|| "chat-visual-toggle".into())
        .icon(if source_mode {
            IconName::Eye
        } else {
            IconName::Braces
        })
        .label(if source_mode {
            ctext::VISUAL_VIEW_VISUAL.get()
        } else {
            ctext::VISUAL_VIEW_SOURCE.get()
        })
        .ghost()
        .xsmall()
        .on_click(cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            let toggle_key = (this.layout.host(pane).clone(), session);
            if let Some(log) = this.chat.logs.get_mut(&toggle_key) {
                log.toggle_visual_source_mode(abs_idx, code_idx);
            }
            cx.notify();
        }));

        let copy_key = key.clone();
        let code_for_copy = code.clone();
        let copy_btn = ui::button_with_reserved_label(
            SharedString::from(format!(
                "chat-visual-copy-{}-{abs_idx}-{code_idx}",
                pane.get()
            )),
            ctext::VISUAL_COPY_SOURCE.get(),
            ctext::COPIED.get(),
            is_copied,
        )
        .debug_selector(|| "chat-visual-copy".into())
        .icon(if is_copied {
            IconName::Check
        } else {
            IconName::Copy
        })
        .ghost()
        .xsmall()
        .on_click(cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            this.copy_chat_code_block(copy_key.clone(), abs_idx, code_idx, &code_for_copy, cx);
        }));

        let open_local_btn = if let InlineVisual::Html(html) = visual {
            let html_kind = html.kind;
            let html_title = html.title.clone();
            let html_code = code.clone();
            Some(
                Button::new(SharedString::from(format!(
                    "chat-visual-open-local-{}-{abs_idx}-{code_idx}",
                    pane.get()
                )))
                .debug_selector(|| "chat-visual-open-local".into())
                .icon(IconName::ExternalLink)
                .label(etext::OPEN_BROWSER.get())
                .tooltip(etext::OPEN_BROWSER_TOOLTIP.get())
                .outline()
                .xsmall()
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.open_inline_visual_locally(
                        html_kind,
                        html_title.as_deref(),
                        html_code.as_ref(),
                        cx,
                    );
                })),
            )
        } else {
            None
        };

        let header = div()
            .id(SharedString::from(format!(
                "chat-visual-header-{}-{abs_idx}-{code_idx}",
                pane.get()
            )))
            .h(px(32.))
            .w_full()
            .min_w_0()
            .px_3()
            .border_b_1()
            .border_color(palette.border)
            .bg(palette.muted.opacity(0.45))
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        gpui_component::Icon::new(header_icon)
                            .size(px(ui::ICON_XS))
                            .text_color(palette.muted_foreground),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(ui::TEXT_XS)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.foreground)
                            .child(title_text),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(ui::TEXT_2XS)
                            .text_color(palette.muted_foreground)
                            .child(meta_text),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .children(open_local_btn)
                    .child(toggle_btn)
                    .child(copy_btn),
            );

        let body = if source_mode {
            div()
                .id(SharedString::from(format!(
                    "chat-visual-source-{}-{abs_idx}-{code_idx}",
                    pane.get()
                )))
                .debug_selector(|| "chat-visual-source".into())
                .w_full()
                .min_w_0()
                .overflow_x_scroll()
                .whitespace_nowrap()
                .bg(palette.muted)
                .p_3()
                .font_family(ui::FONT_MONO)
                .text_size(ui::TEXT_SM)
                .text_color(palette.foreground)
                .child(code_view::SelectableHighlightedText::new(
                    SharedString::from(format!(
                        "chat-visual-code-text-{}-{epoch}-{abs_idx}-{code_idx}",
                        pane.get()
                    )),
                    lang,
                    code.clone(),
                    cx,
                ))
                .into_any_element()
        } else {
            match visual {
                InlineVisual::Chart(chart) => render_chart_body(chart, palette),
                InlineVisual::Mermaid(mermaid) => render_mermaid_body(mermaid, palette),
                InlineVisual::Html(html) => render_html_preview_body(html, palette),
            }
        };

        div()
            .id(SharedString::from(format!(
                "chat-inline-visual-{}-{abs_idx}-{code_idx}",
                pane.get()
            )))
            .debug_selector(|| "chat-inline-visual".into())
            .w_full()
            .min_w_0()
            .rounded(ui::RADIUS_MD)
            .border_1()
            .border_color(palette.border)
            .bg(palette.card)
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(header)
            .child(body)
            .into_any_element()
    }
}

fn render_chart_body(chart: &ChartVisual, palette: &ui::Palette) -> AnyElement {
    let max_val = chart
        .items
        .iter()
        .map(|d| d.value.abs())
        .fold(0.0_f64, f64::max)
        .max(1e-9);

    if chart.orientation == ChartOrientation::Vertical && chart.items.len() <= 12 {
        let mut cols = Vec::with_capacity(chart.items.len());
        for (idx, datum) in chart.items.iter().enumerate() {
            let ratio = normalized_bar_ratio(datum.value, max_val, 0.04);
            let bar_color = chart_bar_palette(palette, idx);
            let val_text = format_metric_value(datum.value, chart.unit.as_deref());
            cols.push(
                div()
                    .flex_1()
                    .min_w(px(36.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .font_family(ui::FONT_MONO)
                            .text_size(ui::TEXT_2XS)
                            .text_color(palette.muted_foreground)
                            .child(val_text),
                    )
                    .child(
                        div()
                            .w_full()
                            .max_w(px(36.))
                            .h(px(100.))
                            .rounded(ui::RADIUS_XS)
                            .bg(palette.muted)
                            .flex()
                            .flex_col()
                            .justify_end()
                            .overflow_hidden()
                            .child(
                                div()
                                    .w_full()
                                    .h(relative(ratio))
                                    .rounded_t(ui::RADIUS_XS)
                                    .bg(bar_color),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .truncate()
                            .text_center()
                            .text_size(ui::TEXT_2XS)
                            .text_color(palette.foreground)
                            .child(datum.label.clone()),
                    ),
            );
        }
        return div()
            .debug_selector(|| "chat-visual-chart".into())
            .w_full()
            .min_w_0()
            .p_3()
            .flex()
            .items_end()
            .gap_2()
            .children(cols)
            .into_any_element();
    }

    let mut rows = Vec::with_capacity(chart.items.len());
    for (idx, datum) in chart.items.iter().enumerate() {
        let ratio = normalized_bar_ratio(datum.value, max_val, 0.03);
        let bar_color = chart_bar_palette(palette, idx);
        let val_text = format_metric_value(datum.value, chart.unit.as_deref());
        rows.push(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .w(px(120.))
                        .flex_none()
                        .truncate()
                        .text_size(ui::TEXT_XS)
                        .text_color(palette.foreground)
                        .child(datum.label.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h(px(14.))
                        .rounded(ui::RADIUS_XS)
                        .bg(palette.muted)
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(relative(ratio))
                                .rounded(ui::RADIUS_XS)
                                .bg(bar_color),
                        ),
                )
                .child(
                    div()
                        .w(px(64.))
                        .flex_none()
                        .text_right()
                        .font_family(ui::FONT_MONO)
                        .text_size(ui::TEXT_XS)
                        .text_color(palette.muted_foreground)
                        .child(val_text),
                ),
        );
    }

    div()
        .debug_selector(|| "chat-visual-chart".into())
        .w_full()
        .min_w_0()
        .p_3()
        .flex()
        .flex_col()
        .gap_1p5()
        .children(rows)
        .into_any_element()
}

fn render_mermaid_body(mermaid: &MermaidVisual, palette: &ui::Palette) -> AnyElement {
    let label_for = |id: &str| -> String {
        mermaid.nodes.iter().find(|n| n.id == id).map_or_else(
            || truncate_label(id, MAX_MERMAID_LABEL_CHARS),
            |n| n.label.clone(),
        )
    };

    let mut container = div()
        .debug_selector(|| "chat-visual-mermaid".into())
        .w_full()
        .min_w_0()
        .p_3()
        .flex()
        .flex_col()
        .gap_2();

    if !mermaid.nodes.is_empty() {
        let node_badges = mermaid.nodes.iter().map(|node| {
            div()
                .px_2()
                .py_0p5()
                .rounded(ui::RADIUS_SM)
                .border_1()
                .border_color(palette.border)
                .bg(palette.secondary)
                .text_size(ui::TEXT_XS)
                .text_color(palette.secondary_foreground)
                .child(node.label.clone())
        });
        container = container.child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1p5()
                .children(node_badges),
        );
    }

    if !mermaid.edges.is_empty() {
        let mut edge_rows = Vec::with_capacity(mermaid.edges.len());
        for edge in &mermaid.edges {
            let mut row = div()
                .w_full()
                .min_w_0()
                .px_2()
                .py_1()
                .rounded(ui::RADIUS_SM)
                .bg(palette.muted.opacity(0.45))
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1p5()
                .child(
                    div()
                        .px_1p5()
                        .py_0p5()
                        .rounded(ui::RADIUS_XS)
                        .border_1()
                        .border_color(palette.preserve.opacity(0.35))
                        .bg(palette.preserve.opacity(0.12))
                        .text_size(ui::TEXT_XS)
                        .text_color(palette.foreground)
                        .child(label_for(&edge.from)),
                )
                .child(
                    gpui_component::Icon::new(IconName::ArrowRight)
                        .size(px(ui::ICON_XS))
                        .text_color(palette.muted_foreground),
                );
            if let Some(edge_label) = &edge.label {
                row = row
                    .child(
                        div()
                            .px_1p5()
                            .py_0p5()
                            .rounded(ui::RADIUS_XS)
                            .bg(palette.accent)
                            .text_size(ui::TEXT_2XS)
                            .text_color(palette.accent_foreground)
                            .child(edge_label.clone()),
                    )
                    .child(
                        gpui_component::Icon::new(IconName::ArrowRight)
                            .size(px(ui::ICON_XS))
                            .text_color(palette.muted_foreground),
                    );
            }
            row = row.child(
                div()
                    .px_1p5()
                    .py_0p5()
                    .rounded(ui::RADIUS_XS)
                    .border_1()
                    .border_color(palette.border)
                    .bg(palette.card)
                    .text_size(ui::TEXT_XS)
                    .text_color(palette.foreground)
                    .child(label_for(&edge.to)),
            );
            edge_rows.push(row);
        }
        container = container.child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .children(edge_rows),
        );
    }

    container.into_any_element()
}

fn render_html_preview_body(html: &HtmlVisual, palette: &ui::Palette) -> AnyElement {
    let mut body = div()
        .debug_selector(|| "chat-visual-html".into())
        .w_full()
        .min_w_0()
        .p_3()
        .flex()
        .flex_col()
        .gap_2();

    if !html.element_tags.is_empty() {
        let pills = html.element_tags.iter().map(|tag| {
            div()
                .px_1p5()
                .py_0p5()
                .rounded(ui::RADIUS_XS)
                .border_1()
                .border_color(palette.border)
                .bg(palette.muted)
                .font_family(ui::FONT_MONO)
                .text_size(ui::TEXT_2XS)
                .text_color(palette.muted_foreground)
                .child(format!("<{tag}>"))
        });
        body = body.child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1()
                .children(pills),
        );
    }

    let summary_text = if html.summary.is_empty() {
        ctext::VISUAL_EMPTY_PREVIEW.get().to_owned()
    } else {
        html.summary.clone()
    };
    body = body.child(
        div()
            .w_full()
            .min_w_0()
            .text_size(ui::TEXT_XS)
            .text_color(palette.muted_foreground)
            .child(summary_text),
    );

    body.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_json_xychart_and_key_value_charts() {
        let json_chart = r#"{
            "title": "Build Times",
            "unit": "s",
            "orientation": "vertical",
            "data": [
                {"label": "krill-proto", "value": 2.4},
                {"label": "krill-app", "value": 8.5}
            ]
        }"#;
        let InlineVisual::Chart(chart) = parse_inline_visual("chart", json_chart).unwrap() else {
            panic!("expected chart");
        };
        assert_eq!(chart.title.as_deref(), Some("Build Times"));
        assert_eq!(chart.unit.as_deref(), Some("s"));
        assert_eq!(chart.orientation, ChartOrientation::Vertical);
        assert_eq!(chart.items.len(), 2);
        assert_eq!(chart.items[0].label, "krill-proto");
        assert!((chart.items[0].value - 2.4).abs() < 1e-6);

        let kv = "title: Language Share\nRust: 75%\nTypeScript: 25%\n";
        let InlineVisual::Chart(chart) = parse_inline_visual("krill-chart", kv).unwrap() else {
            panic!("expected kv chart");
        };
        assert_eq!(chart.title.as_deref(), Some("Language Share"));
        assert_eq!(chart.unit.as_deref(), Some("%"));
        assert_eq!(chart.items.len(), 2);
        assert!((chart.items[0].value - 75.0).abs() < 1e-6);

        let xy = "xychart-beta\n  title \"Latency\"\n  x-axis [US, EU, APAC]\n  bar [12, 34, 56]";
        let InlineVisual::Chart(chart) = parse_inline_visual("xychart-beta", xy).unwrap() else {
            panic!("expected xychart");
        };
        assert_eq!(chart.title.as_deref(), Some("Latency"));
        assert_eq!(chart.items.len(), 3);
        assert_eq!(chart.items[2].label, "APAC");
        assert!((chart.items[2].value - 56.0).abs() < 1e-6);
    }

    #[test]
    fn parses_mermaid_flowchart_sequence_and_state() {
        let flow = "\
flowchart LR
  A[User Prompt] -->|parse| B(Agent Loop)
  B -- tool call --> C{Result}
  C --> D((Done))";
        let InlineVisual::Mermaid(m) = parse_inline_visual("mermaid", flow).unwrap() else {
            panic!("expected mermaid");
        };
        assert_eq!(m.kind, MermaidKind::Flowchart);
        assert_eq!(m.nodes.len(), 4);
        assert_eq!(m.nodes[0].label, "User Prompt");
        assert_eq!(m.edges.len(), 3);
        assert_eq!(m.edges[0].label.as_deref(), Some("parse"));
        assert_eq!(m.edges[1].label.as_deref(), Some("tool call"));

        let seq = "\
sequenceDiagram
  participant U as User
  participant D as krilld
  U->>D: Send prompt
  D-->>U: Stream reply";
        let InlineVisual::Mermaid(m) = parse_inline_visual("mermaid", seq).unwrap() else {
            panic!("expected sequence mermaid");
        };
        assert_eq!(m.kind, MermaidKind::Sequence);
        assert_eq!(m.nodes.len(), 2);
        assert_eq!(m.edges.len(), 2);
        assert_eq!(m.edges[0].label.as_deref(), Some("Send prompt"));

        let state = "\
stateDiagram-v2
  state \"Waiting\" as wait
  [*] --> wait
  wait --> Done: approved";
        let InlineVisual::Mermaid(m) = parse_inline_visual("mermaid", state).unwrap() else {
            panic!("expected state mermaid");
        };
        assert_eq!(m.kind, MermaidKind::State);
        assert_eq!(m.edges.len(), 2);
        assert_eq!(m.edges[1].label.as_deref(), Some("approved"));

        let mermaid_xy = "xychart-beta\n  x-axis [Q1, Q2]\n  bar [10, 20]";
        assert!(matches!(
            parse_inline_visual("mermaid", mermaid_xy),
            Some(InlineVisual::Chart(_))
        ));
    }

    #[test]
    fn parses_svg_and_html_visual_blocks() {
        let html = "<html><head><title>Latency Dashboard</title></head><body><h1>Latency</h1><table><tr><td>12ms</td></tr></table></body></html>";
        let InlineVisual::Html(v) = parse_inline_visual("html-visual", html).unwrap() else {
            panic!("expected html visual");
        };
        assert_eq!(v.kind, HtmlVisualKind::Html);
        assert_eq!(v.title.as_deref(), Some("Latency Dashboard"));
        assert!(v.element_tags.contains(&"table".to_owned()));

        let svg = "<svg viewBox=\"0 0 100 100\"><title>Gauge</title><circle cx=\"50\" cy=\"50\" r=\"40\"/></svg>";
        let InlineVisual::Html(v) = parse_inline_visual("svg", svg).unwrap() else {
            panic!("expected svg visual");
        };
        assert_eq!(v.kind, HtmlVisualKind::Svg);
        assert_eq!(v.title.as_deref(), Some("Gauge"));
        assert!(v.element_tags.contains(&"svg".to_owned()));
        assert!(v.element_tags.contains(&"circle".to_owned()));

        assert!(parse_inline_visual("rust", "fn main() {}").is_none());
    }

    #[test]
    fn enforces_64kib_cap_and_truncates_mermaid_labels_char_safely() {
        let oversized = "x".repeat(MAX_INLINE_VISUAL_BYTES + 1);
        assert!(parse_inline_visual("chart", &oversized).is_none());
        assert!(parse_inline_visual("mermaid", &oversized).is_none());
        assert!(parse_inline_visual("svg", &oversized).is_none());

        let long_kr = "가".repeat(120);
        let long_edge = "연결".repeat(60);
        let long_title = "제목".repeat(60);
        let mermaid =
            format!("flowchart LR\n  title: {long_title}\n  A[{long_kr}] -->|{long_edge}| B[Done]");
        let InlineVisual::Mermaid(m) = parse_inline_visual("mermaid", &mermaid).unwrap() else {
            panic!("expected mermaid");
        };
        let title = m.title.as_deref().unwrap();
        assert_eq!(title.chars().count(), MAX_MERMAID_LABEL_CHARS);
        assert!(title.ends_with('…'));
        assert_eq!(m.nodes[0].label.chars().count(), MAX_MERMAID_LABEL_CHARS);
        assert!(m.nodes[0].label.ends_with('…'));
        let edge_lbl = m.edges[0].label.as_deref().unwrap();
        assert_eq!(edge_lbl.chars().count(), MAX_MERMAID_LABEL_CHARS);
        assert!(edge_lbl.ends_with('…'));
    }

    #[cfg(unix)]
    #[gpui::test]
    fn inline_visual_renders_and_toggles_between_visual_and_source_view(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::shell::tests::{open, state_path};
        use gpui::{Modifiers, px, size};
        use krill_proto::agent_history::{ChatItem, ChatItemKind, ChatPollSnapshot};

        const SESSION: SessionId = SessionId(883);
        let markdown = "\
Here are the results:

```chart
title: Throughput
Rust: 92
Go: 64
```

```mermaid
flowchart LR
  A[Input] -->|parse| B[Render]
```

```html-visual
<title>Report</title>
<svg><rect width=\"10\" height=\"10\"/></svg>
<p>Summary text</p>
```";
        let (shell, cx) = open(cx, state_path("inline-visual-ui"));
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
                    items: vec![ChatItem {
                        kind: ChatItemKind::Assistant,
                        text: markdown.into(),
                        ..Default::default()
                    }],
                    session_id: "inline-visual-ui".into(),
                    transcript_path: "/fake/inline-visual.jsonl".into(),
                    ..Default::default()
                },
            );
            cx.notify();
        });
        cx.simulate_resize(size(px(820.), px(900.)));
        cx.run_until_parked();

        assert!(cx.debug_bounds("chat-inline-visual").is_some());
        assert!(cx.debug_bounds("chat-visual-chart").is_some());
        assert!(cx.debug_bounds("chat-visual-mermaid").is_some());
        assert!(cx.debug_bounds("chat-visual-html").is_some());
        assert!(cx.debug_bounds("chat-visual-open-local").is_some());
        assert!(cx.debug_bounds("chat-visual-source").is_none());

        // Toggle first visual (chart) to Source mode.
        let toggle = cx.debug_bounds("chat-visual-toggle").unwrap();
        cx.simulate_click(toggle.center(), Modifiers::default());
        cx.run_until_parked();

        assert!(cx.debug_bounds("chat-visual-source").is_some());

        // Toggle back to Visual mode.
        let toggle = cx.debug_bounds("chat-visual-toggle").unwrap();
        cx.simulate_click(toggle.center(), Modifiers::default());
        cx.run_until_parked();

        assert!(cx.debug_bounds("chat-visual-source").is_none());
        assert!(cx.debug_bounds("chat-visual-chart").is_some());

        // Clicking "Open in Browser" opens the written local HTML file WITHOUT opening/uploading Artifacts.
        let open_local_btn = cx.debug_bounds("chat-visual-open-local").unwrap();
        cx.simulate_click(open_local_btn.center(), Modifiers::default());
        cx.run_until_parked();
        assert!(!shell.read_with(cx, |shell, _| shell.page_open()));
        let opened = shell.read_with(cx, |shell, _| shell.chat.opened_system_paths.clone());
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].extension().and_then(|e| e.to_str()), Some("html"));
        let written = std::fs::read_to_string(&opened[0]).unwrap();
        assert!(written.contains("<svg><rect"));

        // Oversized (> 256 KiB) HTML export is rejected cleanly without writing or opening.
        shell.update(cx, |shell, cx| {
            let huge = "a".repeat(MAX_LOCAL_VISUAL_EXPORT_BYTES + 1);
            shell.open_inline_visual_locally(HtmlVisualKind::Html, Some("Too Big"), &huge, cx);
        });
        cx.run_until_parked();
        assert_eq!(
            shell.read_with(cx, |shell, _| shell.chat.opened_system_paths.len()),
            1
        );

        // Respect setting native_chat_inline_visuals = false.
        cx.update(|_, cx| {
            krill_app_core::settings::edit(cx, |s| s.native_chat_inline_visuals = false);
        });
        shell.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert!(cx.debug_bounds("chat-inline-visual").is_none());
    }
}
