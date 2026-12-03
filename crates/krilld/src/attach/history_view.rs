//! One bounded frozen view per attach worker. Relative cold ordinals never escape this token.
use super::Tap;
use crate::store::stable::Manifest;
use krill_proto::screen::{
    HistoryIdentity, HistoryViewRequest, HistoryViewRows, HistoryViewStatus, Seq, Source,
};
use sha2::{Digest, Sha256};
use std::io;

#[derive(Default)]
pub(super) struct Service {
    serial: u64,
    view: Option<View>,
}
enum SourceKind {
    Hot,
    Cold { gen_idx: usize, page: usize },
    PriorScreen { rows: Vec<Box<[u8]>> },
}
struct SourceInfo {
    total: usize,
    covered: usize,
    identity: HistoryIdentity,
    kind: SourceKind,
}
struct View {
    token: u64,
    epoch: [u64; 3],
    hot: Vec<Box<[u8]>>,
    manifests: Vec<Manifest>,
    info: Vec<Option<SourceInfo>>,
    indexed: bool,
}

impl Service {
    pub(super) fn clear(&mut self) {
        self.view = None;
    }

    pub(super) fn load(
        &mut self,
        tap: &Tap,
        req: &HistoryViewRequest,
        cancelled: &dyn Fn() -> bool,
    ) -> HistoryViewRows {
        let mut reply = HistoryViewRows {
            req: req.req,
            view: req.view,
            session: tap.id(),
            epoch: [0; 3],
            status: HistoryViewStatus::Invalidated,
            identity: None,
            skip: req.skip,
            total: 0,
            complete: false,
            rows: Vec::new(),
            screen: None,
        };
        let mut initial_screen = None;
        if req.view == 0 {
            let Ok(snapshot) = tap.history_snapshot(cancelled) else {
                reply.status = HistoryViewStatus::Missing;
                return reply;
            };
            let (epoch, cutoff, hot) = (snapshot.stamp, snapshot.seq, snapshot.rows);
            initial_screen = Some(snapshot.screen);
            reply.epoch = epoch;
            let result = (|| -> io::Result<View> {
                // Retain exact compact rows, not capture_row's spare capacity for
                // every terminal column. Decode only a requested hot window.
                let hot = hot
                    .into_iter()
                    .map(|row| {
                        postcard::to_stdvec(&row)
                            .map(Vec::into_boxed_slice)
                            .map_err(io::Error::other)
                    })
                    .collect::<io::Result<Vec<_>>>()?;
                let weight = hot
                    .iter()
                    .map(|row| row.len())
                    .sum::<usize>()
                    .saturating_add(
                        hot.capacity()
                            .saturating_mul(std::mem::size_of::<Box<[u8]>>()),
                    );
                if weight > 4 * 1024 * 1024 {
                    return Err(io::ErrorKind::OutOfMemory.into());
                }
                let mut digest = Sha256::new();
                for row in &hot {
                    digest.update(u64::try_from(row.len()).unwrap_or(u64::MAX).to_le_bytes());
                    digest.update(row);
                }
                let manifests = tap
                    .store()
                    .map(|store| store.stable_manifests(tap.id(), cutoff, cancelled))
                    .transpose()?
                    .unwrap_or_default();
                self.serial = self
                    .serial
                    .checked_add(1)
                    .ok_or(io::ErrorKind::OutOfMemory)?;
                let pages = manifests.iter().map(Manifest::len).sum::<usize>();
                let hot_id = HistoryIdentity {
                    session: tap.id(),
                    source: Source::Hot,
                    start_seq: Seq(cutoff),
                    end_seq: Seq(cutoff),
                    digest: digest.finalize().into(),
                };
                let mut info = Vec::with_capacity(pages + 1);
                info.push(Some(SourceInfo {
                    total: hot.len(),
                    covered: 0,
                    identity: hot_id,
                    kind: SourceKind::Hot,
                }));
                info.extend((0..pages).map(|_| None));
                Ok(View {
                    token: self.serial,
                    epoch,
                    hot,
                    manifests,
                    info,
                    indexed: false,
                })
            })();
            if let Err(error) = result.as_ref() {
                self.view = None;
                reply.status = if error.kind() == io::ErrorKind::OutOfMemory {
                    HistoryViewStatus::Capacity
                } else {
                    HistoryViewStatus::Missing
                };
                return reply;
            }
            self.view = result.ok();
        }
        let Some(view) = self.view.as_mut() else {
            return reply;
        };
        reply.view = view.token;
        reply.epoch = view.epoch;
        if req.view != 0 && req.view != view.token {
            return reply;
        }
        let count = usize::from(req.count.clamp(1, krill_proto::screen::MAX_HISTORY_ROWS));
        if let Ok(()) = view.range(req.skip, count, &mut reply, cancelled) {
            reply.status = HistoryViewStatus::Ready;
            reply.screen = initial_screen;
        } else {
            reply.status = HistoryViewStatus::Missing;
            reply.rows.clear();
            reply.identity = None;
            reply.screen = None;
        }
        reply.fit();
        reply
    }
}
impl View {
    fn cold(
        &self,
        index: usize,
        skip: usize,
        count: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<crate::store::stable::Range> {
        let info = self
            .info
            .get(index)
            .and_then(Option::as_ref)
            .ok_or(io::ErrorKind::NotFound)?;
        let SourceKind::Cold { gen_idx, page } = info.kind else {
            return Err(io::ErrorKind::NotFound.into());
        };
        let manifest = self.manifests.get(gen_idx).ok_or(io::ErrorKind::NotFound)?;
        let hot = if gen_idx == 0 {
            let covered = self
                .info
                .iter()
                .skip(1)
                .take(index.saturating_sub(1))
                .filter_map(Option::as_ref)
                .map(|info| info.covered)
                .sum::<usize>();
            self.hot
                .get(covered..covered.saturating_add(info.covered))
                .filter(|rows| !rows.is_empty())
        } else {
            None
        };
        manifest.range(page, skip, count, hot, cancelled)
    }
    fn range(
        &mut self,
        requested: u64,
        count: usize,
        reply: &mut HistoryViewRows,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<()> {
        if !self.indexed && requested >= u64::try_from(self.hot.len()).unwrap_or(u64::MAX) {
            let mut cold = Vec::with_capacity(self.info.len().saturating_sub(1));
            for (gen_idx, manifest) in self.manifests.iter().enumerate() {
                let hot_ref: &[Box<[u8]>] = if gen_idx == 0 { &self.hot } else { &[] };
                let (index, prior_screen) =
                    manifest.index_with_screen(hot_ref, gen_idx > 0, cancelled)?;
                if let Some(screen) = prior_screen
                    && !screen.rows.is_empty()
                {
                    cold.push(Some(SourceInfo {
                        identity: screen.entry.identity,
                        total: screen.entry.total,
                        covered: screen.entry.covered,
                        kind: SourceKind::PriorScreen { rows: screen.rows },
                    }));
                }
                for (page, entry) in index.into_iter().enumerate().rev() {
                    cold.push(Some(SourceInfo {
                        identity: entry.identity,
                        total: entry.total,
                        covered: entry.covered,
                        kind: SourceKind::Cold { gen_idx, page },
                    }));
                }
            }
            self.info.truncate(1);
            self.info.extend(cold);
            self.indexed = true;
        }
        let mut base = 0u64;
        let mut target = requested;
        for index in 0..self.info.len() {
            if cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if self.info.get(index).is_some_and(Option::is_none) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let info = self
                .info
                .get(index)
                .and_then(Option::as_ref)
                .ok_or(io::ErrorKind::InvalidData)?;
            let total = u64::try_from(info.total).map_err(io::Error::other)?;
            let end = base.saturating_add(total);
            let oldest = self.info.get(index + 1..).is_none_or(|rest| {
                rest.iter()
                    .all(|slot| slot.as_ref().is_some_and(|next| next.total == 0))
            });
            if oldest && target >= end {
                target = end
                    .saturating_sub(u64::try_from(count).unwrap_or(u64::MAX))
                    .max(base);
            }
            if target < end || oldest {
                let skip =
                    usize::try_from(target.saturating_sub(base)).map_err(io::Error::other)?;
                reply.skip = target;
                reply.total = end;
                reply.complete = oldest;
                reply.identity = Some(info.identity.clone());
                match &info.kind {
                    SourceKind::Hot => {
                        reply.rows = self
                            .hot
                            .iter()
                            .skip(skip)
                            .take(count)
                            .map(|row| postcard::from_bytes(row).map_err(io::Error::other))
                            .collect::<io::Result<Vec<_>>>()?;
                    }
                    SourceKind::PriorScreen { rows } => {
                        reply.rows = rows
                            .iter()
                            .skip(skip)
                            .take(count)
                            .map(|row| postcard::from_bytes(row).map_err(io::Error::other))
                            .collect::<io::Result<Vec<_>>>()?;
                    }
                    SourceKind::Cold { .. } => {
                        let expected = info.identity.clone();
                        let loaded = self.cold(index, skip, count, cancelled)?;
                        if loaded.identity != expected
                            || loaded.total != info.total
                            || loaded.covered != info.covered
                        {
                            return Err(io::ErrorKind::InvalidData.into());
                        }
                        reply.rows = loaded.rows;
                    }
                }
                return Ok(());
            }
            base = end;
        }
        Err(io::ErrorKind::InvalidData.into())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::appearance::Appearance;
    use crate::session::Session;
    use crate::store::{Limits, Store};
    use krill_proto::SessionId;
    use krill_proto::holder::WinSize;
    use std::io::Write as _;
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn failed_cold_indexing_preserves_cold_placeholders_for_hot_requests() {
        let root = std::env::temp_dir().join(format!("krill-hv-dc02-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let store = Store::open(
            &root,
            Limits {
                seal_bytes: 2048,
                ..Limits::default()
            },
        )
        .unwrap();
        let id = SessionId(9702);
        let size = WinSize { cols: 80, rows: 10 };
        let pty = rustix_openpty::openpty(None, None).unwrap();
        let mut mode = rustix::termios::tcgetattr(&pty.user).unwrap();
        mode.make_raw();
        rustix::termios::tcsetattr(&pty.user, rustix::termios::OptionalActions::Now, &mode)
            .unwrap();
        let session = Session::start(
            id,
            pty.controller,
            size,
            Arc::new(Appearance::load(std::path::PathBuf::new())),
            Some(store.recorder(id, size).unwrap()),
        )
        .unwrap();
        let mut output = std::fs::File::from(pty.user);
        let tap = session.tap();

        let mut chunk1 = Vec::new();
        for i in 0..525_u32 {
            chunk1.extend_from_slice(format!("hv-{i:04}\r\n").as_bytes());
        }
        let mut chunk2 = Vec::new();
        for i in 525..1050_u32 {
            chunk2.extend_from_slice(format!("hv-{i:04}\r\n").as_bytes());
        }
        let total_len = (chunk1.len() + chunk2.len()) as u64;
        output.write_all(&chunk1).unwrap();
        let first_pulse =
            tap.wait_timeout(Duration::from_secs(5), |p| p.end >= chunk1.len() as u64);
        assert_eq!(first_pulse.end, chunk1.len() as u64);
        let first_segs = store.history(id).unwrap().len();
        assert!(first_segs > 0);
        output.write_all(&chunk2).unwrap();
        let pulse = tap.wait_timeout(Duration::from_secs(5), |p| p.end >= total_len);
        assert_eq!(pulse.end, total_len);
        assert!(store.history(id).unwrap().len() >= 2);

        let mut service = Service::default();
        let initial = service.load(
            &tap,
            &HistoryViewRequest {
                req: 1,
                view: 0,
                skip: 0,
                count: 10,
            },
            &|| false,
        );
        assert_eq!(initial.status, HistoryViewStatus::Ready);
        assert!(!initial.complete, "initial hot page must report cold pages");
        let view = initial.view;
        let hot_total = initial.total;
        assert!(hot_total > 0);

        // Cancel during cold indexing: info placeholders must remain intact.
        let cancelled = service.load(
            &tap,
            &HistoryViewRequest {
                req: 2,
                view,
                skip: hot_total,
                count: 10,
            },
            &|| true,
        );
        assert_eq!(cancelled.status, HistoryViewStatus::Missing);

        // Follow-up hot request on the same view must still report complete == false.
        let hot_again = service.load(
            &tap,
            &HistoryViewRequest {
                req: 3,
                view,
                skip: 0,
                count: 10,
            },
            &|| false,
        );
        assert_eq!(hot_again.status, HistoryViewStatus::Ready);
        assert!(
            !hot_again.complete,
            "failed cold indexing must not drop cold placeholders"
        );

        // Retrying cold indexing on the same view must now succeed and return cold rows.
        let cold = service.load(
            &tap,
            &HistoryViewRequest {
                req: 4,
                view,
                skip: hot_total,
                count: 10,
            },
            &|| false,
        );
        assert_eq!(cold.status, HistoryViewStatus::Ready);
        assert!(!cold.rows.is_empty());

        drop(output);
        session.wait().unwrap();
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn service_load_returns_ready_across_segment_with_gap() {
        let root = std::env::temp_dir().join(format!("krill-hv-gap-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let store = Store::open(
            &root,
            Limits {
                seal_bytes: 2048,
                ..Limits::default()
            },
        )
        .unwrap();
        let id = SessionId(9703);
        let size = WinSize { cols: 80, rows: 10 };
        let pty = rustix_openpty::openpty(None, None).unwrap();
        let mut mode = rustix::termios::tcgetattr(&pty.user).unwrap();
        mode.make_raw();
        rustix::termios::tcsetattr(&pty.user, rustix::termios::OptionalActions::Now, &mode)
            .unwrap();
        let session = Session::start(
            id,
            pty.controller,
            size,
            Arc::new(Appearance::load(std::path::PathBuf::new())),
            Some(store.recorder(id, size).unwrap()),
        )
        .unwrap();
        let mut output = std::fs::File::from(pty.user);
        let tap = session.tap();

        let mut chunk1 = Vec::new();
        for i in 0..600_u32 {
            chunk1.extend_from_slice(format!("before-gap-{i:04}\r\n").as_bytes());
        }
        output.write_all(&chunk1).unwrap();
        tap.wait_timeout(Duration::from_secs(5), |p| p.end >= chunk1.len() as u64);

        // Trigger a real pause/resume Record::Gap in the middle of cold history.
        store.set_paused(true);
        let paused = b"secret-during-pause\r\n";
        output.write_all(paused).unwrap();
        let after_paused = chunk1.len() as u64 + paused.len() as u64;
        tap.wait_timeout(Duration::from_secs(5), |p| p.end >= after_paused);
        store.set_paused(false);

        let mut chunk2 = Vec::new();
        for i in 0..1050_u32 {
            chunk2.extend_from_slice(format!("after-gap-{i:04}\r\n").as_bytes());
        }
        output.write_all(&chunk2).unwrap();
        let total_len = after_paused + chunk2.len() as u64;
        tap.wait_timeout(Duration::from_secs(5), |p| p.end >= total_len);

        let mut service = Service::default();
        let hot = service.load(
            &tap,
            &HistoryViewRequest {
                req: 1,
                view: 0,
                skip: 0,
                count: 10,
            },
            &|| false,
        );
        assert_eq!(hot.status, HistoryViewStatus::Ready);
        assert!(!hot.complete);

        let cold = service.load(
            &tap,
            &HistoryViewRequest {
                req: 2,
                view: hot.view,
                skip: hot.total,
                count: 20,
            },
            &|| false,
        );
        assert_eq!(
            cold.status,
            HistoryViewStatus::Ready,
            "cold history must remain Ready across a segment with Record::Gap"
        );
        assert!(!cold.rows.is_empty());

        service.clear();
        assert!(service.view.is_none());

        drop(output);
        session.wait().unwrap();
        std::fs::remove_dir_all(&root).ok();
    }
}
