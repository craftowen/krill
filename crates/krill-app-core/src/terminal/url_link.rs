//! 여러 화면 행에 걸친 평문 URL. 자동 줄바꿈은 WRAPLINE으로, TUI가 직접 나눈
//! 독립 URL은 같은 들여쓰기·오른쪽 끝·문자 스타일로 이어 붙인다.
//! UX 참고: Orca terminal link provider (Copyright (c) 2026 Lovecast Inc., MIT).
//! wrapped/hard-wrapped URL 및 전체 주소 복사 동작만 참고했으며 코드 차용 없음.

use krill_proto::screen::{Cell, Flags, Screen};

use super::{Highlight, path_link};

// 포인터 이동 때 검사할 행 수·셀 수를 제한한다.
const MAX_CELLS: usize = 16_384;
const MAX_ROWS: usize = 128;

struct Part<'a> {
    line: usize,
    column: usize,
    cells: &'a [Cell],
}

struct SoftParts<'a> {
    parts: Vec<Part<'a>>,
    clipped_top: bool,
    clipped_bottom: bool,
}

fn parse(
    parts: &[Part<'_>],
    line: u16,
    column: u16,
    clipped_top: bool,
    clipped_bottom: bool,
) -> Option<(Highlight, String)> {
    let mut cells = Vec::new();
    let mut hit = None;
    let mut row_offset = 0;
    for part in parts {
        if cells.len().checked_add(part.cells.len())? > MAX_CELLS {
            return None;
        }
        if part.line == usize::from(line) {
            let local = usize::from(column).checked_sub(part.column)?;
            if local >= part.cells.len() {
                return None;
            }
            row_offset = cells.len();
            hit = Some(u16::try_from(row_offset + local).ok()?);
        }
        cells.extend_from_slice(part.cells);
    }
    let link = path_link::url_at(&cells, hit?)?;
    let link_start = usize::from(link.column);
    let link_end = link_start.checked_add(usize::from(link.cols))?;
    let touches_top = clipped_top && link_start == 0;
    let touches_bottom = clipped_bottom
        && (link_end >= cells.len()
            || cells
                .get(link_end..)
                .is_some_and(|tail| tail.iter().all(|c| !c.ch.is_whitespace() && c.ch != '\0')));
    if touches_top || touches_bottom {
        return None;
    }
    let part = parts.iter().find(|p| p.line == usize::from(line))?;
    let start = link_start.max(row_offset);
    let end = link_end.min(row_offset + part.cells.len());
    Some((
        Highlight {
            line,
            column: u16::try_from(part.column + start.checked_sub(row_offset)?).ok()?,
            cols: u16::try_from(end.checked_sub(start)?).ok()?,
        },
        link.uri,
    ))
}

fn wraps(screen: &Screen, line: usize) -> bool {
    screen.rows.get(line).is_some_and(|row| {
        row.get(usize::from(screen.cols).saturating_sub(1))
            .is_some_and(|cell| cell.flags.contains(Flags::WRAPLINE))
    })
}

fn soft_parts(screen: &Screen, line: usize) -> Option<SoftParts<'_>> {
    let mut total_cells = screen.rows.get(line)?.len();
    if total_cells > MAX_CELLS {
        return None;
    }
    let mut first = line;
    let mut last = line;
    loop {
        let mut grew = false;
        if last - first + 1 < MAX_ROWS
            && first > 0
            && wraps(screen, first - 1)
            && let Some(row) = screen.rows.get(first - 1)
            && total_cells.saturating_add(row.len()) <= MAX_CELLS
        {
            first -= 1;
            total_cells += row.len();
            grew = true;
        }
        if last - first + 1 < MAX_ROWS
            && last + 1 < screen.rows.len()
            && wraps(screen, last)
            && let Some(row) = screen.rows.get(last + 1)
            && total_cells.saturating_add(row.len()) <= MAX_CELLS
        {
            last += 1;
            total_cells += row.len();
            grew = true;
        }
        if !grew {
            break;
        }
    }
    let parts = (first..=last)
        .map(|line| {
            Some(Part {
                line,
                column: 0,
                cells: screen.rows.get(line)?,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let clipped_top = first > 0 && wraps(screen, first - 1);
    let clipped_bottom = wraps(screen, last);
    Some(SoftParts {
        parts,
        clipped_top,
        clipped_bottom,
    })
}

/// 들여쓰기 뒤 공백 없는 URL 문자만 남긴다. 일반 문장·숨긴 글자·OSC 8은 합치지 않는다.
fn standalone(row: &[Cell]) -> Option<(usize, &[Cell])> {
    let start = row.iter().position(|c| c.ch != ' ')?;
    let end = row.iter().rposition(|c| c.ch != ' ')? + 1;
    let cells = row.get(start..end)?;
    cells
        .iter()
        .all(|c| {
            c.ch.is_ascii()
                && !c.ch.is_whitespace()
                && !c.ch.is_control()
                && !matches!(
                    c.ch,
                    '"' | '\'' | '`' | '<' | '>' | '{' | '}' | '|' | '\\' | '^'
                )
                && c.zerowidth.is_empty()
                && !c.flags.contains(Flags::HIDDEN)
                && !c.flags.contains(Flags::SPACER)
                && !c.flags.contains(Flags::LINK)
        })
        .then_some((start, cells))
}

fn starts_url(cells: &[Cell]) -> bool {
    krill_proto::screen::url::url_scheme_len(cells, |c| c.ch) > 0
}

fn hard_parts(screen: &Screen, first: usize, hit: usize) -> Option<Vec<Part<'_>>> {
    let (indent, head) = standalone(screen.rows.get(first)?)?;
    if !starts_url(head) {
        return None;
    }
    let mut parts = vec![Part {
        line: first,
        column: indent,
        cells: head,
    }];
    let mut total = head.len();
    loop {
        let previous = parts.last()?;
        // Claude의 출력처럼 좌우 여백을 남기고 직접 개행한 행도 허용한다.
        if previous.column + previous.cells.len() + 3 < usize::from(screen.cols) {
            break;
        }
        let line = previous.line + 1;
        let Some((column, cells)) = screen.rows.get(line).and_then(|row| standalone(row)) else {
            break;
        };
        if column != indent || starts_url(cells) {
            break;
        }
        let style = head.first()?;
        if cells.iter().any(|c| c.fg != style.fg || c.bg != style.bg) {
            break;
        }
        total = total.checked_add(cells.len())?;
        if total > MAX_CELLS || parts.len() >= MAX_ROWS {
            return None;
        }
        parts.push(Part {
            line,
            column,
            cells,
        });
    }
    (parts.len() > 1 && parts.last()?.line >= hit).then_some(parts)
}

pub(super) fn at(screen: &Screen, line: u16, column: u16) -> Option<(Highlight, String)> {
    let hit = usize::from(line);
    let soft = soft_parts(screen, hit)?;
    if soft.parts.len() > 1 {
        return parse(
            &soft.parts,
            line,
            column,
            soft.clipped_top,
            soft.clipped_bottom,
        );
    }
    for first in (hit.saturating_sub(MAX_ROWS - 1)..=hit).rev() {
        if let Some(parts) = hard_parts(screen, first, hit) {
            let clipped_bottom = parts.last().is_some_and(|p| wraps(screen, p.line));
            if let Some(link) = parse(&parts, line, column, false, clipped_bottom) {
                return Some(link);
            }
        }
        if first < hit
            && screen
                .rows
                .get(first)
                .is_none_or(|row| standalone(row).is_none())
        {
            break;
        }
    }
    parse(
        &soft.parts,
        line,
        column,
        soft.clipped_top,
        soft.clipped_bottom,
    )
}

#[cfg(test)]
mod tests;
