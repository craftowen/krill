//! Frozen logical coordinates with bounded decoded rows; the shown viewport is always pinned.
use krill_proto::SessionId;
use krill_proto::screen::{
    Cell, HistoryScreen, HistoryViewRequest, HistoryViewRows, HistoryViewStatus,
};
use std::collections::BTreeMap;
const MAX_ROWS: usize = 4000;
const MAX_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug)]
pub(super) struct Accepted {
    pub(super) redraw: bool,
    pub(super) screen: Option<HistoryScreen>,
}

impl Accepted {
    const REJECTED: Self = Self {
        redraw: false,
        screen: None,
    };
}

#[derive(Debug, Clone)]
pub(super) struct Cache {
    session: SessionId,
    view: u64,
    epoch: Option<[u64; 3]>,
    rows: BTreeMap<usize, Vec<Cell>>,
    known: usize,
    complete: Option<usize>,
    shown: usize,
    wanted: usize,
    lines: usize,
    pending: Option<u32>,
    stopped: bool,
    notice: Option<String>,
}
impl Cache {
    pub(super) fn new(session: SessionId) -> Self {
        Self {
            session,
            view: 0,
            epoch: None,
            rows: BTreeMap::new(),
            known: 0,
            complete: None,
            shown: 0,
            wanted: 0,
            lines: 0,
            pending: None,
            stopped: false,
            notice: None,
        }
    }
    pub(super) fn visible(&self) -> usize {
        self.shown
    }
    pub(super) fn total(&self) -> usize {
        self.complete.unwrap_or(self.known)
    }
    pub(super) fn is_stopped(&self) -> bool {
        self.stopped
    }
    pub(super) fn is_pending(&self) -> bool {
        self.pending.is_some()
    }
    pub(super) fn complete_total(&self) -> Option<usize> {
        self.complete
    }
    pub(super) fn can_compose(&self, lines: usize) -> bool {
        self.shown == 0
            || (lines > 0
                && (self.shown.saturating_sub(lines)..self.shown)
                    .all(|i| self.rows.contains_key(&i)))
    }
    pub(super) fn can_compose_at(&self, wanted: usize) -> bool {
        self.can_compose_with(wanted, self.lines)
    }
    pub(super) fn can_compose_with(&self, wanted: usize, lines: usize) -> bool {
        let wanted = self.complete.map_or(wanted, |total| wanted.min(total));
        lines > 0 && (wanted.saturating_sub(lines)..wanted).all(|i| self.rows.contains_key(&i))
    }
    pub(super) fn row(&self, index: usize) -> Option<&Vec<Cell>> {
        self.rows.get(&index)
    }
    pub(super) fn expire(&mut self) {
        self.stop(HistoryViewStatus::Invalidated);
        self.pending = None;
    }
    /// Freeze the cache when its session closes so no more fetches run, without emitting an error notice.
    pub(super) fn close(&mut self) {
        self.stopped = true;
        self.pending = None;
    }
    pub(super) fn reset_shown(&mut self) {
        self.wanted = 0;
        self.shown = 0;
    }
    /// Clamp a stopped cache to the closest composable offset <= `self.shown` when
    /// the viewport grows taller than the cached slice, falling back to `0` so the
    /// pane never freezes at stale dimensions (`TERM-UI-11`).
    pub(super) fn fit_stopped_lines(&mut self, lines: usize) {
        self.lines = lines;
        if self.can_compose(lines) {
            return;
        }
        let mut best = 0;
        if lines > 0 {
            for (&row, _) in self.rows.range(..self.shown).rev() {
                let candidate = row.saturating_add(1);
                if self.can_compose_with(candidate, lines) {
                    best = candidate;
                    break;
                }
            }
        }
        self.shown = best;
        self.wanted = best;
    }
    fn stop(&mut self, status: HistoryViewStatus) {
        use crate::i18n::catalog::link as text;
        self.stopped = true;
        self.notice = Some(
            match status {
                HistoryViewStatus::Capacity => text::HISTORY_LIMIT.get(),
                HistoryViewStatus::Missing => text::HISTORY_MISSING.get(),
                _ => text::HISTORY_EXPIRED.get(),
            }
            .to_owned(),
        );
    }
    pub(super) fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }
    pub(super) fn show(&mut self, wanted: usize, lines: usize) {
        self.wanted = self.complete.map_or(wanted, |total| wanted.min(total));
        self.lines = lines;
        if self.wanted == 0
            || (lines > 0
                && (self.wanted.saturating_sub(lines)..self.wanted)
                    .all(|i| self.rows.contains_key(&i)))
        {
            self.shown = self.wanted;
        } else if lines > 0
            && self.wanted > self.shown
            && self.wanted.saturating_sub(self.shown) <= 128usize.saturating_add(lines)
            && self.can_compose(lines)
        {
            let contiguous = (self.shown..self.wanted)
                .take_while(|i| self.rows.contains_key(i))
                .count();
            if contiguous > 0 {
                self.shown = self.shown.saturating_add(contiguous);
            }
        }
    }
    pub(super) fn next(
        &mut self,
        wanted: usize,
        lines: usize,
        req: u32,
    ) -> Option<HistoryViewRequest> {
        self.show(wanted, lines);
        if self.stopped || self.pending.is_some() || wanted == 0 || lines == 0 {
            return None;
        }
        let target_start = self.wanted.saturating_sub(lines);
        let start = if self.wanted > self.shown
            && target_start.saturating_sub(self.shown) <= 128
            && !self.rows.keys().any(|&k| k >= target_start)
        {
            target_start.min(self.shown)
        } else {
            target_start
        };
        let missing = (start..self.wanted).find(|i| !self.rows.contains_key(i))?;
        // Keep adjacent scrolling in memory. A source/frame can end before
        // the target, so resume after the closest cached prefix on each reply.
        let prefetch_start = if self.wanted < self.shown {
            missing.saturating_sub(128)
        } else {
            // A distant older target must make pinned progress even when wide
            // prefetched rows exceed the byte budget before a source boundary.
            missing
        };
        let start = (prefetch_start..missing)
            .rev()
            .find(|i| self.rows.contains_key(i))
            .map_or(prefetch_start, |i| i.saturating_add(1));
        self.pending = Some(req);
        Some(HistoryViewRequest {
            req,
            view: self.view,
            skip: u64::try_from(start).unwrap_or(u64::MAX),
            count: u16::try_from(
                self.wanted
                    .saturating_add(128)
                    .saturating_sub(start)
                    .min(usize::from(krill_proto::screen::MAX_HISTORY_ROWS)),
            )
            .unwrap_or(krill_proto::screen::MAX_HISTORY_ROWS)
            .max(1),
        })
    }
    pub(super) fn accept(&mut self, reply: HistoryViewRows) -> Accepted {
        if self.pending != Some(reply.req) {
            return Accepted::REJECTED;
        }
        self.pending = None;
        if reply.session != self.session
            || self.view != 0 && self.view != reply.view
            || self.epoch.is_some_and(|epoch| epoch != reply.epoch)
        {
            self.stop(HistoryViewStatus::Invalidated);
            return Accepted::REJECTED;
        }
        if reply.status != HistoryViewStatus::Ready {
            self.stop(reply.status);
            return Accepted::REJECTED;
        }
        if reply.view == 0 {
            self.stop(HistoryViewStatus::Invalidated);
            return Accepted::REJECTED;
        }
        let (Ok(skip), Ok(total)) = (usize::try_from(reply.skip), usize::try_from(reply.total))
        else {
            self.stop(HistoryViewStatus::Capacity);
            return Accepted::REJECTED;
        };
        if reply
            .identity
            .as_ref()
            .is_none_or(|id| id.session != self.session)
            || skip.saturating_add(reply.rows.len()) > total
            || reply.rows.is_empty() && skip < total
        {
            self.stop(HistoryViewStatus::Missing);
            return Accepted::REJECTED;
        }
        let wanted = if reply.complete {
            self.wanted.min(total)
        } else {
            self.wanted
        };
        let shown = self.shown;
        let lines = self.lines;
        let is_pinned = |i: usize| {
            (shown.saturating_sub(lines)..shown).contains(&i)
                || (wanted.saturating_sub(lines)..wanted).contains(&i)
        };
        let incoming = skip..skip.saturating_add(reply.rows.len());
        let mut pinned_bytes = self
            .rows
            .iter()
            .filter(|(i, _)| is_pinned(**i) && !incoming.contains(*i))
            .map(|(_, row)| Self::weight(row))
            .sum::<usize>();
        for (n, row) in reply.rows.iter().enumerate() {
            let i = skip.saturating_add(n);
            if self.rows.get(&i).is_some_and(|old| old != row) {
                self.stop(HistoryViewStatus::Invalidated);
                return Accepted::REJECTED;
            }
            if is_pinned(i) {
                pinned_bytes = pinned_bytes.saturating_add(Self::weight(row));
            }
        }
        if pinned_bytes > MAX_BYTES {
            self.stop(HistoryViewStatus::Capacity);
            return Accepted::REJECTED;
        }
        self.view = reply.view;
        self.epoch = Some(reply.epoch);
        self.known = self.known.max(total);
        if reply.complete {
            self.complete = Some(total);
        }
        let incoming_end = incoming.end;
        for (n, row) in reply.rows.into_iter().enumerate() {
            self.rows.insert(skip.saturating_add(n), row);
        }
        let before = self.shown;
        self.show(self.wanted, self.lines);
        if self.lines > 0 && self.shown < self.wanted && skip <= self.shown {
            let partial = incoming_end.min(self.wanted);
            if partial > self.shown
                && (partial.saturating_sub(self.lines)..partial).all(|i| self.rows.contains_key(&i))
            {
                self.shown = partial;
            }
        }
        self.prune();
        Accepted {
            redraw: self.can_compose(self.lines)
                && (self.shown != before || self.shown == self.wanted),
            screen: reply.screen,
        }
    }
    fn weight(row: &Vec<Cell>) -> usize {
        row.capacity()
            .saturating_mul(std::mem::size_of::<Cell>())
            .saturating_add(
                row.iter()
                    .map(|c| {
                        c.zerowidth
                            .capacity()
                            .saturating_mul(std::mem::size_of::<char>())
                    })
                    .sum::<usize>(),
            )
    }
    fn prune(&mut self) {
        let mut bytes = self.rows.values().map(Self::weight).sum::<usize>();
        let mut candidates = self
            .rows
            .keys()
            .copied()
            .filter(|i| {
                !((self.shown.saturating_sub(self.lines)..self.shown).contains(i)
                    || (self.wanted.saturating_sub(self.lines)..self.wanted).contains(i))
            })
            .collect::<Vec<_>>();
        candidates.sort_unstable_by_key(|i| std::cmp::Reverse(i.abs_diff(self.shown)));
        for i in candidates {
            if self.rows.len() <= MAX_ROWS && bytes <= MAX_BYTES {
                break;
            }
            if let Some(row) = self.rows.remove(&i) {
                bytes = bytes.saturating_sub(Self::weight(&row));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use krill_proto::screen::{HistoryIdentity, Seq, Source};
    fn reply(req: HistoryViewRequest) -> HistoryViewRows {
        HistoryViewRows {
            req: req.req,
            view: 7,
            session: SessionId(1),
            epoch: [0; 3],
            status: HistoryViewStatus::Ready,
            identity: Some(HistoryIdentity {
                session: SessionId(1),
                source: Source::Hot,
                start_seq: Seq(1),
                end_seq: Seq(2),
                digest: [0; 32],
            }),
            skip: req.skip,
            total: 100_000,
            complete: false,
            rows: (0..req.count)
                .map(|n| {
                    format!("row-{}", req.skip + u64::from(n))
                        .chars()
                        .map(|ch| Cell {
                            ch,
                            ..Cell::default()
                        })
                        .collect()
                })
                .collect(),
            screen: None,
        }
    }
    #[test]
    fn deep_cache_evicts_only_offscreen_and_reloads_exact_coordinates() {
        let mut cache = Cache::new(SessionId(1));
        for n in 1u32..=600 {
            let offset = usize::try_from(n).unwrap() * 24;
            if let Some(request) = cache.next(offset, 24, n) {
                assert!(cache.accept(reply(request)).redraw);
            }
            assert_eq!(cache.visible(), offset);
            assert!(cache.rows.len() <= MAX_ROWS);
            assert!(cache.row(offset - 1).is_some());
        }
        let old = cache.visible();
        let anchor = cache.row(old - 1).unwrap().clone();
        assert!(cache.row(0).is_none());
        let request = cache.next(24, 24, 601).unwrap();
        assert_eq!(request.view, 7);
        assert_eq!(request.skip, 0);
        assert_eq!(
            cache.visible(),
            old,
            "a cache miss cannot move the shown viewport/selection"
        );
        assert_eq!(cache.row(old - 1), Some(&anchor));
        assert!(cache.accept(reply(request)).redraw);
        assert_eq!(cache.visible(), 24);
        assert_eq!(
            cache
                .row(23)
                .unwrap()
                .iter()
                .map(|c| c.ch)
                .collect::<String>(),
            "row-23"
        );
    }
    #[test]
    fn missing_clear_scope_capacity_and_reconnect_keep_the_shown_anchor() {
        for status in [
            HistoryViewStatus::Missing,
            HistoryViewStatus::Invalidated,
            HistoryViewStatus::Capacity,
        ] {
            let mut cache = Cache::new(SessionId(1));
            let initial = cache.next(24, 24, 1).unwrap();
            cache.accept(reply(initial));
            let shown = cache.row(23).unwrap().clone();
            let next = cache.next(512, 24, 2).unwrap();
            let mut missing = reply(next);
            missing.status = status;
            missing.rows.clear();
            let accepted = cache.accept(missing);
            assert!(!accepted.redraw);
            assert!(accepted.screen.is_none());
            assert_eq!(cache.visible(), 24);
            assert_eq!(cache.row(23), Some(&shown));
            assert!(cache.take_notice().is_some());
            assert!(cache.next(512, 24, 3).is_none());
        }
        let mut cache = Cache::new(SessionId(1));
        let first = cache.next(24, 24, 1).unwrap();
        cache.accept(reply(first));
        let next = cache.next(512, 24, 2).unwrap();
        let mut changed = reply(next);
        changed.epoch[0] = 1;
        assert!(!cache.accept(changed).redraw);
        assert_eq!(cache.visible(), 24);
        cache.expire();
        assert_eq!(cache.visible(), 24);
        assert!(cache.take_notice().is_some());
        let mut empty = Cache::new(SessionId(1));
        let next = empty.next(24, 24, 1).unwrap();
        let mut other = reply(next);
        other.session = SessionId(2);
        assert!(!empty.accept(other).redraw);
        assert_eq!(empty.visible(), 0);
    }

    #[test]
    fn accept_returns_screen_only_for_validated_ready_replies() {
        let sample_screen = HistoryScreen {
            rows: vec![vec![Cell {
                ch: 's',
                ..Cell::default()
            }]],
            links: vec![Vec::new()],
        };
        let mut cache = Cache::new(SessionId(1));
        let req = cache.next(24, 24, 1).unwrap();

        // Stale req is ignored without consuming pending or returning screen.
        let mut stale = reply(req);
        stale.req = 999;
        stale.screen = Some(sample_screen.clone());
        let accepted = cache.accept(stale);
        assert!(!accepted.redraw);
        assert!(accepted.screen.is_none());

        // Valid Ready reply returns screen.
        let mut ok = reply(req);
        ok.screen = Some(sample_screen.clone());
        let accepted = cache.accept(ok);
        assert!(accepted.redraw);
        assert_eq!(accepted.screen, Some(sample_screen.clone()));

        // Non-Ready or mismatched reply never returns screen.
        let req2 = cache.next(512, 24, 2).unwrap();
        let mut bad = reply(req2);
        bad.status = HistoryViewStatus::Invalidated;
        bad.rows.clear();
        bad.screen = Some(sample_screen);
        let accepted = cache.accept(bad);
        assert!(!accepted.redraw);
        assert!(accepted.screen.is_none());
    }

    #[test]
    fn adjacent_scrolls_reuse_prefetch_and_short_source_replies_advance() {
        let mut cache = Cache::new(SessionId(1));
        let request = cache.next(512, 24, 1).unwrap();
        assert!(cache.accept(reply(request)).redraw);
        let reverse = cache.next(511, 24, 2).unwrap();
        assert!(cache.accept(reply(reverse)).redraw);
        for offset in (400..511).rev() {
            assert!(cache.next(offset, 24, 2).is_none());
            assert_eq!(cache.visible(), offset);
        }
        let mut split = Cache::new(SessionId(1));
        let initial = split.next(512, 24, 1).unwrap();
        assert!(split.accept(reply(initial)).redraw);
        let first = split.next(511, 24, 2).unwrap();
        let mut short = reply(first);
        short.rows.truncate(64);
        assert!(!split.accept(short).redraw);
        let second = split.next(511, 24, 3).unwrap();
        assert_eq!(second.skip, first.skip + 64);
        assert!(split.accept(reply(second)).redraw);
        assert_eq!(split.visible(), 511);
    }

    #[test]
    fn distant_wide_miss_advances_pinned_rows_without_refetching_evicted_prefetch() {
        let mut cache = Cache::new(SessionId(1));
        let initial = cache.next(24, 24, 1).unwrap();
        assert!(cache.accept(reply(initial)).redraw);
        for (req, expected) in [(2, 9976), (3, 9992)] {
            let request = cache.next(10_000, 24, req).unwrap();
            assert_eq!(request.skip, expected);
            let mut chunk = reply(request);
            chunk.rows = vec![
                vec![Cell::default(); usize::from(krill_proto::screen::MAX_COLS)];
                if req == 2 { 16 } else { 8 }
            ];
            cache.accept(chunk);
            assert!(cache.rows.values().map(Cache::weight).sum::<usize>() <= MAX_BYTES);
        }
        assert_eq!(cache.visible(), 10_000);
        assert!(!cache.stopped);
    }

    #[test]
    fn over_budget_wide_target_is_rejected_before_replacing_shown_rows() {
        let mut cache = Cache::new(SessionId(1));
        let first = cache.next(24, 24, 1).unwrap();
        cache.accept(reply(first));
        let shown = cache.row(23).unwrap().clone();
        for n in 2..100 {
            let Some(request) = cache.next(2048, 1024, n) else {
                break;
            };
            let mut chunk = reply(request);
            chunk.rows =
                vec![vec![Cell::default(); usize::from(krill_proto::screen::MAX_COLS)]; 16];
            cache.accept(chunk);
            assert_eq!(cache.visible(), 24);
            assert_eq!(cache.row(23), Some(&shown));
            assert!(cache.rows.values().map(Cache::weight).sum::<usize>() <= MAX_BYTES);
        }
        assert!(cache.stopped);
        assert_eq!(
            cache.take_notice().as_deref(),
            Some(crate::i18n::catalog::link::HISTORY_LIMIT.get())
        );
        assert_eq!(cache.visible(), 24);
    }

    #[test]
    fn progressive_upward_scroll_across_short_sources_advances_on_each_reply() {
        let mut cache = Cache::new(SessionId(1));
        let first = cache.next(3, 35, 1).unwrap();
        assert_eq!(first.skip, 0);
        // Simulate rapid trackpad scroll events accumulating wanted > lines while first is in flight.
        assert!(cache.next(60, 35, 2).is_none());
        assert_eq!(cache.visible(), 0);

        let mut short0 = reply(first);
        short0.total = 9;
        short0.rows.truncate(9);
        assert!(cache.accept(short0).redraw);
        assert_eq!(cache.visible(), 9);

        let second = cache.next(60, 35, 2).unwrap();
        assert_eq!(second.skip, 9);
        let mut short1 = reply(second);
        short1.total = 29;
        short1.rows.truncate(20);
        assert!(cache.accept(short1).redraw);
        assert_eq!(cache.visible(), 29);

        let third = cache.next(60, 35, 3).unwrap();
        assert_eq!(third.skip, 29);
        let mut short2 = reply(third);
        short2.total = 68;
        short2.rows.truncate(39);
        assert!(cache.accept(short2).redraw);
        assert_eq!(cache.visible(), 60);
    }

    #[test]
    fn nearby_wide_miss_converges_when_unpinned_bridge_rows_are_evicted() {
        let mut cache = Cache::new(SessionId(1));
        let initial = cache.next(24, 24, 1).unwrap();
        let mut first = reply(initial);
        first.rows = vec![vec![Cell::default(); usize::from(krill_proto::screen::MAX_COLS)]; 24];
        assert!(cache.accept(first).redraw);
        assert_eq!(cache.visible(), 24);

        // target_start = 100 - 24 = 76, so target_start - shown = 52 (<= 128).
        // Even if MAX_BYTES evicts unpinned bridge rows in 24..76, requests must reach 100.
        for req in 2..20 {
            let Some(request) = cache.next(100, 24, req) else {
                break;
            };
            let mut chunk = reply(request);
            chunk.rows =
                vec![vec![Cell::default(); usize::from(krill_proto::screen::MAX_COLS)]; 16];
            cache.accept(chunk);
            assert!(cache.rows.values().map(Cache::weight).sum::<usize>() <= MAX_BYTES);
        }
        assert_eq!(cache.visible(), 100);
        assert!(!cache.stopped);
    }

    #[test]
    fn zero_lines_before_initial_screen_does_not_corrupt_shown_or_issue_premature_request() {
        let mut cache = Cache::new(SessionId(1));
        assert!(cache.can_compose(0));
        assert!(cache.next(5, 0, 1).is_none());
        assert_eq!(cache.visible(), 0);
        assert!(!cache.is_pending());
        assert!(cache.can_compose(24));

        let req = cache.next(5, 24, 1).unwrap();
        assert_eq!(req.view, 0);
        assert_eq!(req.skip, 0);
        assert!(cache.accept(reply(req)).redraw);
        assert_eq!(cache.visible(), 5);
        assert!(!cache.can_compose(0));
        assert!(cache.can_compose(24));
    }
}
