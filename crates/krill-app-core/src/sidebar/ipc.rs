//! 사이드바 스냅샷을 krilld에서 읽는다(백그라운드 스레드에서만 호출).

use krill_proto::os::ffi::{OsStrExt as _, OsStringExt as _};
use krill_proto::os::net::UnixStream;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak, mpsc};
use std::time::{Duration, Instant};

use krill_proto::control::{
    AgentState, AgentStatus, FEAT_CONTROL, FEAT_GIT_WATCH, FEAT_SIDEBAR, FEAT_WORKTREE,
    NewWorktree, Reply, Request,
};
use krill_proto::git::{GitWatchReply, GitWatchRequest};
use krill_proto::hook::FEAT_HOOK;
use krill_proto::screen::Msg as _;

use crate::hosts::{HostId, HostTarget};

use super::{
    IdentifiedSnapshot, Meta, PolledSnapshot, RepoLoadState, Session, Snapshot, Source, Tree,
};

/// 한 번의 `GitWatch` 파이프라인 배치에 실을 최대 활성 감시 수.
/// 워크트리가 이를 넘으면 활성 세션 워크트리를 우선하고 나머지를 라운드로빈 페이징한다.
const MAX_WATCHES: usize = 16;
/// `MAX_WATCHES`를 넘는 워크트리 목록에서 `page_cursor`를 다음 페이지로 넘기기 전 최소 유지 시간.
/// 500ms 폴링마다 페이지를 돌리면 `krilld`의 `FSEvents` + `git-watch-stat` 스레드가 초당 2회 생성·파괴된다.
const PAGE_ROTATE_DWELL: Duration = Duration::from_secs(45);
/// 단일 느린 워크트리가 타임아웃·실패했을 때 재시도 전까지 건너뛰는 백오프.
const SLOW_WATCH_BACKOFF: Duration = Duration::from_secs(10);
/// `Unchanged { pending: true }`가 이 시간 이상 이어지면 `RepoLoadState::Loading`으로 표시한다.
const LOADING_STATE_DELAY: Duration = Duration::from_millis(500);
/// 배치 내 단일 `GitWatch` 응답 대기 상한(전체 배치 시한보다 짧아 남은 정상 저장소를 같은 주기에 이어 폴링한다).
const PER_WATCH_REPLY_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Default)]
struct WatchState {
    generation: u64,
    dirty: Option<usize>,
    load_state: RepoLoadState,
    backoff_until: Option<Instant>,
    pending_since: Option<Instant>,
}

/// 워크트리별 `GitWatch` 세대·미커밋 파일 수·로드 상태 캐시(N19).
/// `FSEvents` 변화가 없으면 krilld가 `Unchanged`를 즉시 돌려줘 10초 주기 `git status` 폴링 없이 결과를 재사용한다.
/// 한 워크트리가 느리거나 실패해도 다른 정상 워크트리의 세대·`dirty`를 지우지 않는다.
#[derive(Default)]
pub(super) struct WatchCache {
    entries: BTreeMap<PathBuf, WatchState>,
    repo_states: BTreeMap<PathBuf, RepoLoadState>,
    /// 데몬에 `visible=true`로 등록해 둔 워크트리 집합(페이징·제거 시 정리 대상 추적).
    active_watches: BTreeSet<PathBuf>,
    /// `MAX_WATCHES`를 초과한 워크트리 목록을 라운드로빈으로 순회하는 커서.
    page_cursor: usize,
    /// 현재 페이지에 머무르기 시작한 시각. [`PAGE_ROTATE_DWELL`]이 지나기 전에는 커서를 옮기지 않는다.
    last_page_advance: Option<Instant>,
}

struct PartialBatchOutcome {
    replies: Vec<GitWatchReply>,
    error: Option<io::Error>,
}

struct WatchPlan {
    removed: Vec<PathBuf>,
    healthy: Vec<PathBuf>,
    probation: Vec<PathBuf>,
}

impl WatchCache {
    fn matches_trees(&self, trees: &BTreeMap<PathBuf, Vec<PathBuf>>, now: Instant) -> bool {
        let mut unique = BTreeSet::new();
        for tree in trees.values().flatten() {
            unique.insert(tree);
        }
        let same_set = unique.len() == self.entries.len()
            && unique.iter().all(|tree| self.entries.contains_key(*tree));
        if unique.len() > MAX_WATCHES {
            // Keep remote cooldown intact while the current page is still within its dwell window.
            return same_set
                && self
                    .last_page_advance
                    .is_some_and(|since| now.saturating_duration_since(since) < PAGE_ROTATE_DWELL);
        }
        same_set
    }

    fn cached_dirty(&self) -> BTreeMap<PathBuf, usize> {
        self.entries
            .iter()
            .filter_map(|(k, v)| Some((k.clone(), v.dirty?)))
            .collect()
    }

    fn repo_load_states(&self) -> BTreeMap<PathBuf, RepoLoadState> {
        self.repo_states.clone()
    }

    fn recompute_repo_states(&mut self, trees: &BTreeMap<PathBuf, Vec<PathBuf>>) {
        self.repo_states.clear();
        for (repo, worktrees) in trees {
            let mut state = RepoLoadState::Ready;
            for wt in worktrees {
                match self.entries.get(wt).map(|e| &e.load_state) {
                    Some(RepoLoadState::TimedOut(msg)) => {
                        state = RepoLoadState::TimedOut(msg.clone());
                        break;
                    }
                    Some(RepoLoadState::Loading) => {
                        state = RepoLoadState::Loading;
                    }
                    _ => {}
                }
            }
            if state != RepoLoadState::Ready {
                self.repo_states.insert(repo.clone(), state);
            }
        }
    }

    /// 현재 스냅샷의 전체 워크트리에서 제거 대상·정상 배치·타임아웃 복구 프로브(probation) 배치를 분리한다.
    /// `priority`에 포함된(활성 세션 보유) 워크트리를 먼저 채우고, 남은 슬롯은 `page_cursor`로 라운드로빈 순회한다.
    fn plan_poll(
        &mut self,
        trees: &BTreeMap<PathBuf, Vec<PathBuf>>,
        priority: &BTreeSet<PathBuf>,
        now: Instant,
    ) -> WatchPlan {
        let mut all: Vec<PathBuf> = Vec::new();
        let mut all_set: BTreeSet<PathBuf> = BTreeSet::new();
        for tree in trees.values().flatten() {
            if all_set.insert(tree.clone()) {
                all.push(tree.clone());
            }
        }

        // 스냅샷에서 실제로 사라진 워크트리만 항목과 데몬 감시에서 제거한다(페이징으로 밀린 항목은 dirty 유지).
        let mut removed: Vec<PathBuf> = self
            .entries
            .keys()
            .filter(|k| !all_set.contains(*k))
            .cloned()
            .collect();
        for old in &removed {
            self.entries.remove(old);
            self.active_watches.remove(old);
        }

        let mut eligible_priority: Vec<PathBuf> = Vec::new();
        let mut eligible_rest: Vec<PathBuf> = Vec::new();
        for tree in &all {
            let state = self.entries.entry(tree.clone()).or_default();
            if state.backoff_until.is_some_and(|until| now < until) {
                continue;
            }
            if priority.contains(tree) {
                eligible_priority.push(tree.clone());
            } else {
                eligible_rest.push(tree.clone());
            }
        }

        let mut selected: Vec<PathBuf> = Vec::with_capacity(MAX_WATCHES);
        for tree in eligible_priority {
            if selected.len() >= MAX_WATCHES {
                break;
            }
            selected.push(tree);
        }
        let rest_slots = MAX_WATCHES.saturating_sub(selected.len());
        if rest_slots > 0 && !eligible_rest.is_empty() {
            if eligible_rest.len() <= rest_slots {
                selected.extend(eligible_rest);
                self.last_page_advance = None;
            } else {
                match self.last_page_advance {
                    None => {
                        self.last_page_advance = Some(now);
                    }
                    Some(since) if now.saturating_duration_since(since) >= PAGE_ROTATE_DWELL => {
                        self.page_cursor = (self.page_cursor % eligible_rest.len() + rest_slots)
                            % eligible_rest.len();
                        self.last_page_advance = Some(now);
                    }
                    Some(_) => {}
                }
                let start = self.page_cursor % eligible_rest.len();
                for offset in 0..rest_slots {
                    let idx = (start + offset) % eligible_rest.len();
                    selected.push(eligible_rest[idx].clone());
                }
            }
        } else {
            self.last_page_advance = None;
        }

        // 데몬 활성 슬롯 상한을 넘지 않게 회전 아웃된 유휴 감시만 정리한다(캐시된 dirty는 그대로 보존).
        let selected_set: BTreeSet<&PathBuf> = selected.iter().collect();
        let new_count = selected
            .iter()
            .filter(|t| !self.active_watches.contains(*t))
            .count();
        let overflow = self
            .active_watches
            .len()
            .saturating_add(new_count)
            .saturating_sub(MAX_WATCHES);
        if overflow > 0 {
            let evict: Vec<PathBuf> = self
                .active_watches
                .iter()
                .filter(|t| !selected_set.contains(t))
                .take(overflow)
                .cloned()
                .collect();
            for old in evict {
                self.active_watches.remove(&old);
                if !removed.contains(&old) {
                    removed.push(old);
                }
            }
        }

        let mut healthy = Vec::new();
        let mut probation = Vec::new();
        for tree in selected {
            let is_probation = self
                .entries
                .get(&tree)
                .is_some_and(|s| matches!(s.load_state, RepoLoadState::TimedOut(_)));
            if is_probation {
                probation.push(tree);
            } else {
                healthy.push(tree);
            }
        }

        WatchPlan {
            removed,
            healthy,
            probation,
        }
    }

    fn build_requests(&mut self, removed: &[PathBuf], polled: &[PathBuf]) -> Vec<GitWatchRequest> {
        let mut requests = Vec::with_capacity(removed.len() + polled.len());
        for old in removed {
            requests.push(GitWatchRequest {
                repo: old.as_os_str().as_bytes().to_vec(),
                visible: false,
                since: 0,
                force: false,
            });
        }
        for tree in polled {
            let state = self.entries.entry(tree.clone()).or_default();
            requests.push(GitWatchRequest {
                repo: tree.as_os_str().as_bytes().to_vec(),
                visible: true,
                since: state.generation,
                force: false,
            });
        }
        requests
    }

    /// 부분 응답을 먼저 모두 반영하고, 타임아웃 시 문제가 된 단일 워크트리만 백오프·`TimedOut` 처리하며
    /// 아직 응답을 못 받은 나머지 정상 워크트리 목록을 돌려준다.
    fn apply_partial_batch(
        &mut self,
        removed_count: usize,
        polled: &[PathBuf],
        outcome: PartialBatchOutcome,
        now: Instant,
    ) -> (Vec<PathBuf>, Option<io::Error>) {
        let answered = outcome.replies.len().saturating_sub(removed_count);
        for (tree, reply) in polled
            .iter()
            .zip(outcome.replies.into_iter().skip(removed_count))
        {
            self.active_watches.insert(tree.clone());
            let state = self.entries.entry(tree.clone()).or_default();
            apply_watch_reply(state, reply, now);
        }
        let Some(error) = outcome.error else {
            return (Vec::new(), None);
        };
        if is_timeout_error(&error) {
            if let Some(culprit) = polled.get(answered) {
                let state = self.entries.entry(culprit.clone()).or_default();
                state.load_state = RepoLoadState::TimedOut(error.to_string());
                state.backoff_until = Some(now + SLOW_WATCH_BACKOFF);
                state.pending_since = None;
            }
            let remaining = polled
                .get(answered.saturating_add(1)..)
                .map_or_else(Vec::new, <[PathBuf]>::to_vec);
            return (remaining, Some(error));
        }
        (Vec::new(), Some(error))
    }

    #[cfg(all(test, unix))]
    pub(super) fn poll(
        &mut self,
        trees: &BTreeMap<PathBuf, Vec<PathBuf>>,
        mut call: impl FnMut(GitWatchRequest) -> io::Result<GitWatchReply>,
    ) -> BTreeMap<PathBuf, usize> {
        let now = Instant::now();
        let plan = self.plan_poll(trees, &BTreeSet::new(), now);
        for old in &plan.removed {
            call(GitWatchRequest {
                repo: old.as_os_str().as_bytes().to_vec(),
                visible: false,
                since: 0,
                force: false,
            })
            .ok();
        }
        for tree in plan.healthy.into_iter().chain(plan.probation) {
            let state = self.entries.entry(tree.clone()).or_default();
            let req = GitWatchRequest {
                repo: tree.as_os_str().as_bytes().to_vec(),
                visible: true,
                since: state.generation,
                force: false,
            };
            match call(req) {
                Ok(reply) => {
                    self.active_watches.insert(tree);
                    apply_watch_reply(state, reply, now);
                }
                Err(err) if is_timeout_error(&err) => {
                    state.load_state = RepoLoadState::TimedOut(err.to_string());
                    state.backoff_until = Some(now + SLOW_WATCH_BACKOFF);
                    state.pending_since = None;
                }
                Err(_) => break,
            }
        }
        self.recompute_repo_states(trees);
        self.cached_dirty()
    }

    /// 모든 제거·감시 `GitWatchRequest`를 한 배치로 묶어 단일 파이프라인 왕복으로 처리한다.
    #[cfg(all(test, unix))]
    pub(super) fn poll_batch(
        &mut self,
        trees: &BTreeMap<PathBuf, Vec<PathBuf>>,
        call_batch: impl FnOnce(&[GitWatchRequest]) -> io::Result<Vec<GitWatchReply>>,
    ) -> io::Result<BTreeMap<PathBuf, usize>> {
        let now = Instant::now();
        let plan = self.plan_poll(trees, &BTreeSet::new(), now);
        let polled: Vec<PathBuf> = plan.healthy.into_iter().chain(plan.probation).collect();
        let requests = self.build_requests(&plan.removed, &polled);
        if !requests.is_empty() {
            let replies = call_batch(&requests)?;
            if replies.len() != requests.len() {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let _ = self.apply_partial_batch(
                plan.removed.len(),
                &polled,
                PartialBatchOutcome {
                    replies,
                    error: None,
                },
                now,
            );
        }
        self.recompute_repo_states(trees);
        Ok(self.cached_dirty())
    }

    #[cfg(all(test, unix))]
    pub(super) fn clear(
        &mut self,
        mut call: impl FnMut(GitWatchRequest) -> io::Result<GitWatchReply>,
    ) {
        let prev = std::mem::take(&mut self.entries);
        self.repo_states.clear();
        self.active_watches.clear();
        self.last_page_advance = None;
        for tree in prev.into_keys() {
            call(GitWatchRequest {
                repo: tree.as_os_str().as_bytes().to_vec(),
                visible: false,
                since: 0,
                force: false,
            })
            .ok();
        }
    }

    pub(super) fn clear_batch(
        &mut self,
        call_batch: impl FnOnce(&[GitWatchRequest]) -> io::Result<Vec<GitWatchReply>>,
    ) -> io::Result<()> {
        let prev = std::mem::take(&mut self.entries);
        self.repo_states.clear();
        self.active_watches.clear();
        self.last_page_advance = None;
        if prev.is_empty() {
            return Ok(());
        }
        let requests: Vec<GitWatchRequest> = prev
            .into_keys()
            .map(|tree| GitWatchRequest {
                repo: tree.as_os_str().as_bytes().to_vec(),
                visible: false,
                since: 0,
                force: false,
            })
            .collect();
        let _ = call_batch(&requests)?;
        Ok(())
    }
}

fn is_timeout_error(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

fn apply_watch_reply(state: &mut WatchState, reply: GitWatchReply, now: Instant) {
    match reply {
        GitWatchReply::Changed {
            generation,
            changes,
        } => {
            state.generation = generation;
            state.dirty = Some(changes.files.len());
            state.load_state = RepoLoadState::Ready;
            state.backoff_until = None;
            state.pending_since = None;
        }
        GitWatchReply::Unchanged { pending } => {
            state.backoff_until = None;
            if pending && state.dirty.is_none() {
                let since = *state.pending_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= LOADING_STATE_DELAY {
                    state.load_state = RepoLoadState::Loading;
                } else {
                    state.load_state = RepoLoadState::Ready;
                }
            } else {
                state.pending_since = None;
                state.load_state = RepoLoadState::Ready;
            }
        }
        GitWatchReply::Failed { generation, error } => {
            state.generation = generation;
            state.dirty = None;
            state.pending_since = None;
            state.load_state = RepoLoadState::TimedOut(error);
            state.backoff_until = Some(now + SLOW_WATCH_BACKOFF);
        }
        GitWatchReply::Hidden => {
            state.dirty = None;
            state.pending_since = None;
            state.load_state = RepoLoadState::Ready;
        }
    }
}

/// 여러 `GitWatchRequest` 프레임을 한 버퍼에 인코딩해 단일 `write_all`로 파이프라이닝한다.
/// 중간에 타임아웃·오류가 나더라도 그 전까지 도착한 정상 응답을 버리지 않고 돌려준다.
fn watch_exchange_batch_partial_io<S: io::Read + io::Write>(
    stream: &mut S,
    reqs: &[GitWatchRequest],
    mut set_read_timeout: impl FnMut(&mut S, Duration) -> io::Result<()>,
    deadline: Option<Instant>,
    per_reply_timeout: Option<Duration>,
) -> PartialBatchOutcome {
    if reqs.is_empty() {
        return PartialBatchOutcome {
            replies: Vec::new(),
            error: None,
        };
    }
    let mut batch = Vec::with_capacity(reqs.len().saturating_mul(64));
    for req in reqs {
        match Request::GitWatch(req.clone()).encode() {
            Ok(frame) => batch.extend_from_slice(&frame),
            Err(err) => {
                return PartialBatchOutcome {
                    replies: Vec::new(),
                    error: Some(err.into()),
                };
            }
        }
    }
    if let Err(err) = stream.write_all(&batch) {
        return PartialBatchOutcome {
            replies: Vec::new(),
            error: Some(err),
        };
    }
    let mut replies = Vec::with_capacity(reqs.len());
    for _ in 0..reqs.len() {
        let mut timeout = deadline.map(|limit| limit.saturating_duration_since(Instant::now()));
        if let Some(cap) = per_reply_timeout {
            timeout = Some(timeout.map_or(cap, |rem| rem.min(cap)));
        }
        if let Some(remaining) = timeout {
            if remaining.is_zero() {
                return PartialBatchOutcome {
                    replies,
                    error: Some(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "git watch batch deadline exceeded",
                    )),
                };
            }
            if let Err(err) = set_read_timeout(stream, remaining) {
                return PartialBatchOutcome {
                    replies,
                    error: Some(err),
                };
            }
        }
        let frame = match krill_proto::ipc::read_frame(stream) {
            Ok(Some(frame)) => frame,
            Ok(None) => {
                return PartialBatchOutcome {
                    replies,
                    error: Some(io::ErrorKind::UnexpectedEof.into()),
                };
            }
            Err(err) => {
                let err = if err.kind() == io::ErrorKind::WouldBlock {
                    io::Error::from(io::ErrorKind::TimedOut)
                } else {
                    err
                };
                return PartialBatchOutcome {
                    replies,
                    error: Some(err),
                };
            }
        };
        let (kind, bytes) = frame;
        let reply = match Reply::decode(kind, &bytes).map_err(io::Error::other) {
            Ok(Reply::GitWatch(reply)) => reply,
            Ok(Reply::Failed(f)) => GitWatchReply::Failed {
                generation: 0,
                error: f.to_string(),
            },
            Ok(_) => {
                return PartialBatchOutcome {
                    replies,
                    error: Some(io::ErrorKind::InvalidData.into()),
                };
            }
            Err(err) => {
                return PartialBatchOutcome {
                    replies,
                    error: Some(err),
                };
            }
        };
        replies.push(reply);
    }
    PartialBatchOutcome {
        replies,
        error: None,
    }
}

/// 여러 `GitWatchRequest` 프레임을 한 버퍼에 인코딩해 단일 `write_all`로 파이프라이닝한다.
/// 전체 배치 데드라인을 넘기면 남은 응답을 기다리지 않고 `TimedOut`으로 종료한다.
fn watch_exchange_batch_io<S: io::Read + io::Write>(
    stream: &mut S,
    reqs: &[GitWatchRequest],
    set_read_timeout: impl FnMut(&mut S, Duration) -> io::Result<()>,
    deadline: Option<Instant>,
) -> io::Result<Vec<GitWatchReply>> {
    let outcome = watch_exchange_batch_partial_io(stream, reqs, set_read_timeout, deadline, None);
    match outcome.error {
        Some(err) => Err(err),
        None => Ok(outcome.replies),
    }
}

fn watch_exchange_batch(
    stream: &mut UnixStream,
    reqs: &[GitWatchRequest],
    deadline: Option<Instant>,
) -> io::Result<Vec<GitWatchReply>> {
    watch_exchange_batch_io(stream, reqs, |s, d| s.set_read_timeout(Some(d)), deadline)
}

fn watch_exchange_batch_partial(
    stream: &mut UnixStream,
    reqs: &[GitWatchRequest],
    deadline: Option<Instant>,
    per_reply_timeout: Option<Duration>,
) -> PartialBatchOutcome {
    watch_exchange_batch_partial_io(
        stream,
        reqs,
        |s, d| s.set_read_timeout(Some(d)),
        deadline,
        per_reply_timeout,
    )
}

struct Conn {
    stream: UnixStream,
    features: u64,
    epoch: u64,
    daemon_identity: Option<krill_proto::ipc::DaemonIdentity>,
    machine_identity: Option<krill_proto::ipc::MachineIdentity>,
    sidebar_since_supported: bool,
}

#[derive(Clone, Copy)]
struct ConnectionIdentities {
    daemon: Option<krill_proto::ipc::DaemonIdentity>,
    machine: Option<krill_proto::ipc::MachineIdentity>,
}

type Job = Box<dyn FnOnce() + Send>;

/// 이보다 오래 걸린 호스트 폴링은 운영 로그에 남긴다.
const SLOW_POLL: Duration = Duration::from_secs(1);
/// `ok=true` 느린 폴링의 호스트별 로그 재출력 최소 간격.
const SLOW_OK_LOG_COOLDOWN: Duration = Duration::from_secs(60);
/// `ok=false` 장애 상태가 계속될 때 호스트별 요약 로그 재출력 최소 간격.
const SLOW_FAILURE_RELOG_COOLDOWN: Duration = Duration::from_mins(30);
/// 일시적인 단발 `ok=true` 한 번으로 장애 로그 억제를 풀지 않고 연속 성공 횟수를 요구한다.
const FAILURE_RECOVERY_POLLS: u8 = 2;
/// 원격 호스트의 `GitWatch` 폴링 최소 간격(로컬 Unix 소켓은 제한 없음).
/// `macstudio`처럼 저장소가 많은 원격 호스트에서 5초 주기 배치 감시가 1초+ 슬로우 폴링으로
/// 고착되는 현상을 완화하기 위해 10초로 둔다.
const REMOTE_GIT_WATCH_INTERVAL: Duration = Duration::from_secs(10);
const REMOTE_GIT_WATCH_DEADLINE: Duration = Duration::from_secs(4);
const LOCAL_GIT_WATCH_DEADLINE: Duration = Duration::from_secs(5);
const CLEAR_GIT_WATCH_DEADLINE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SlowPollDecision {
    log: bool,
    suppressed_repeats: u64,
}

#[derive(Clone, Debug, Default)]
struct SlowPollTracker {
    in_failure_outage: bool,
    recovery_streak: u8,
    last_failure_log_at: Option<Instant>,
    suppressed_failure_repeats: u64,
    last_slow_ok_log_at: Option<Instant>,
    suppressed_ok_repeats: u64,
}

impl SlowPollTracker {
    fn record(&mut self, ok: bool, elapsed: Duration, now: Instant) -> SlowPollDecision {
        if ok {
            if self.in_failure_outage {
                self.recovery_streak = self.recovery_streak.saturating_add(1);
                if self.recovery_streak >= FAILURE_RECOVERY_POLLS {
                    self.in_failure_outage = false;
                    self.recovery_streak = 0;
                    self.last_failure_log_at = None;
                    self.suppressed_failure_repeats = 0;
                }
            }
            if elapsed < SLOW_POLL {
                return SlowPollDecision {
                    log: false,
                    suppressed_repeats: 0,
                };
            }
            let due = self
                .last_slow_ok_log_at
                .is_none_or(|prev| now.saturating_duration_since(prev) >= SLOW_OK_LOG_COOLDOWN);
            if due {
                self.last_slow_ok_log_at = Some(now);
                return SlowPollDecision {
                    log: true,
                    suppressed_repeats: std::mem::take(&mut self.suppressed_ok_repeats),
                };
            }
            self.suppressed_ok_repeats = self.suppressed_ok_repeats.saturating_add(1);
            return SlowPollDecision {
                log: false,
                suppressed_repeats: 0,
            };
        }

        self.recovery_streak = 0;
        if elapsed < SLOW_POLL {
            return SlowPollDecision {
                log: false,
                suppressed_repeats: 0,
            };
        }
        if !self.in_failure_outage {
            self.in_failure_outage = true;
            self.last_failure_log_at = Some(now);
            self.suppressed_failure_repeats = 0;
            return SlowPollDecision {
                log: true,
                suppressed_repeats: 0,
            };
        }
        let due = self
            .last_failure_log_at
            .is_some_and(|prev| now.saturating_duration_since(prev) >= SLOW_FAILURE_RELOG_COOLDOWN);
        if due {
            self.last_failure_log_at = Some(now);
            return SlowPollDecision {
                log: true,
                suppressed_repeats: std::mem::take(&mut self.suppressed_failure_repeats),
            };
        }
        self.suppressed_failure_repeats = self.suppressed_failure_repeats.saturating_add(1);
        SlowPollDecision {
            log: false,
            suppressed_repeats: 0,
        }
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct SlowPollKey {
    host: HostId,
    allow_local_launch: bool,
}

fn slow_poll_decision(
    target: &HostTarget,
    ok: bool,
    elapsed: Duration,
    now: Instant,
) -> SlowPollDecision {
    static TRACKERS: OnceLock<Mutex<BTreeMap<SlowPollKey, SlowPollTracker>>> = OnceLock::new();
    let key = SlowPollKey {
        host: target.host().clone(),
        allow_local_launch: target.allow_local_launch(),
    };
    let Ok(mut map) = TRACKERS.get_or_init(Mutex::default).lock() else {
        return SlowPollTracker::default().record(ok, elapsed, now);
    };
    map.entry(key).or_default().record(ok, elapsed, now)
}

fn host_kind(target: &HostTarget) -> &'static str {
    if target.allow_local_launch() {
        "local"
    } else if matches!(target.host(), HostId::Remote(id) if id.starts_with("iroh:")) {
        "iroh"
    } else {
        "ssh"
    }
}

fn host_hash(host: &HostId) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let bytes = match host {
        HostId::Local => b"local".as_slice(),
        HostId::Remote(id) => id.as_bytes(),
    };
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{:08x}", ((hash >> 32) ^ hash) & 0xffff_ffff)
}

struct CachedSnapshot {
    at: Instant,
    epoch: u64,
    sidebar_revision: u64,
    dirs: BTreeMap<krill_proto::SessionId, PathBuf>,
    raw_trees: BTreeMap<PathBuf, Vec<PathBuf>>,
    branches: BTreeMap<PathBuf, String>,
    raw_histories: Vec<(
        krill_proto::SessionId,
        krill_proto::git::SessionPromptHistory,
    )>,
    raw_closed: krill_proto::control::ClosedSessionRanges,
    observed: IdentifiedSnapshot,
    histories: super::PromptHistories,
    closed: krill_proto::control::ClosedSessionRanges,
    target: HostTarget,
}

type SharedSnapshot = Mutex<Option<CachedSnapshot>>;
type SnapshotRegistry = Mutex<Vec<(SnapshotSource, Weak<SharedSnapshot>)>>;

// A registry key must not retain RemoteConnector or its transport resources.
#[derive(PartialEq, Eq)]
struct SnapshotSource {
    host: HostId,
    socket: PathBuf,
    allow_launch: bool,
    local_paths: Option<krill_proto::daemon::Paths>,
}

// Sources retain independent connections/git visibility; only immutable status
// snapshots are shared across windows and the window-independent menu monitor.
fn shared_snapshot(target: &HostTarget) -> Arc<SharedSnapshot> {
    static SOURCES: OnceLock<SnapshotRegistry> = OnceLock::new();
    let target = SnapshotSource {
        host: target.host().clone(),
        socket: target.socket().to_owned(),
        allow_launch: target.allow_local_launch(),
        local_paths: target.local_paths().cloned(),
    };
    let Ok(mut sources) = SOURCES.get_or_init(Mutex::default).lock() else {
        return Arc::new(Mutex::new(None));
    };
    sources.retain(|(_, source)| source.strong_count() != 0);
    if let Some(source) = sources
        .iter()
        .find_map(|(key, source)| (key == &target).then(|| source.upgrade()).flatten())
    {
        return source;
    }
    let source = Arc::new(Mutex::new(None));
    sources.push((target, Arc::downgrade(&source)));
    source
}

pub(super) struct Socket {
    shared: Arc<Shared>,
    /// 호스트 전용 작업 스레드. 폴링·숨김 정리를 여기서 차례로 돌려, 원격 ssh(`resolve_remote_socket`)나
    /// IPC 대기가 공유 실행기(GCD) 스레드를 붙잡거나 연결 뮤텍스 앞에 줄 세우지 않는다.
    worker: Mutex<Option<mpsc::Sender<Job>>>,
    /// gpui 테스트 스케줄러는 다른 스레드의 깨우기를 비결정으로 보고 실패시킨다. 단위 테스트 빌드는
    /// 기본으로 호출 스레드에서 바로 돌리고(종전 동작), 전용 스레드 경로는 [`Socket::threaded`]로 검증한다.
    threaded: std::sync::atomic::AtomicBool,
}

struct Shared {
    target: HostTarget,
    conn: Mutex<Option<Conn>>,
    /// 타임아웃 이력이 있는 느린 저장소(probation)를 메인 IPC 스트림(`conn`)과 격리해 프로브하는 보조 연결.
    watch_conn: Mutex<Option<Conn>>,
    watches: Mutex<WatchCache>,
    branches: Mutex<BTreeMap<PathBuf, String>>,
    external: Mutex<ExternalCache>,
    snapshot: Arc<SharedSnapshot>,
    /// 마지막 원격 `GitWatch` 폴링 시각(슬러기시 원격 호스트의 연속 타임아웃 방지).
    last_remote_watch: Mutex<Option<Instant>>,
}

impl Socket {
    pub(super) fn new(target: impl Into<HostTarget>) -> Self {
        Self::build(target.into(), !cfg!(test))
    }

    #[cfg(all(test, unix))]
    pub(super) fn threaded(target: impl Into<HostTarget>) -> Self {
        Self::build(target.into(), true)
    }

    fn build(target: HostTarget, threaded: bool) -> Self {
        let snapshot = shared_snapshot(&target);
        Self {
            shared: Arc::new(Shared {
                target,
                snapshot,
                conn: Mutex::new(None),
                watch_conn: Mutex::new(None),
                watches: Mutex::new(WatchCache::default()),
                branches: Mutex::new(BTreeMap::new()),
                external: Mutex::new(ExternalCache::default()),
                last_remote_watch: Mutex::new(None),
            }),
            worker: Mutex::new(None),
            threaded: std::sync::atomic::AtomicBool::new(threaded),
        }
    }

    /// 작업을 전용 스레드에 넣는다. 스레드는 처음 쓸 때 띄우고, 소켓이 사라지면 남은 작업을 마친 뒤 끝난다.
    fn enqueue(&self, job: Job) -> bool {
        if !self.threaded.load(std::sync::atomic::Ordering::Relaxed) {
            job();
            return true;
        }
        let Ok(mut worker) = self.worker.lock() else {
            return false;
        };
        if worker.is_none() {
            let (send, recv) = mpsc::channel::<Job>();
            let spawned = std::thread::Builder::new()
                .name("sidebar-host".into())
                .spawn(move || recv.into_iter().for_each(|job| job()));
            if let Err(error) = spawned {
                tracing::warn!(%error, "sidebar host worker could not start");
                return false;
            }
            *worker = Some(send);
        }
        worker.as_ref().is_some_and(|send| send.send(job).is_ok())
    }

    /// 테스트: 이미 넣은 작업이 모두 끝날 때까지 기다린다.
    #[cfg(all(test, unix))]
    pub(super) fn settle(&self) {
        let (done, wait) = mpsc::channel();
        if self.enqueue(Box::new(move || {
            done.send(()).ok();
        })) {
            wait.recv_timeout(Duration::from_secs(10)).ok();
        }
    }
}

impl Shared {
    fn with_conn<T>(
        &self,
        required: u64,
        read: Duration,
        f: impl FnOnce(&mut UnixStream) -> io::Result<T>,
    ) -> io::Result<T> {
        self.with_identified_conn(required, read, f)
            .map(|(value, _, _)| value)
    }

    fn with_identified_conn<T>(
        &self,
        required: u64,
        read: Duration,
        f: impl FnOnce(&mut UnixStream) -> io::Result<T>,
    ) -> io::Result<(T, ConnectionIdentities, u64)> {
        self.with_identified_conn_flags(required, read, |stream, _| f(stream))
    }

    fn with_identified_conn_flags<T>(
        &self,
        required: u64,
        read: Duration,
        f: impl FnOnce(&mut UnixStream, &mut bool) -> io::Result<T>,
    ) -> io::Result<(T, ConnectionIdentities, u64)> {
        self.with_identified_conn_context(required, read, |stream, supported, _, _| {
            f(stream, supported)
        })
    }

    fn with_identified_conn_context<T>(
        &self,
        required: u64,
        read: Duration,
        f: impl FnOnce(&mut UnixStream, &mut bool, ConnectionIdentities, u64) -> io::Result<T>,
    ) -> io::Result<(T, ConnectionIdentities, u64)> {
        let mut guard = self
            .conn
            .lock()
            .map_err(|_| io::Error::other("sidebar socket mutex poisoned"))?;
        if !self.target.is_current() {
            *guard = None;
            return Err(io::ErrorKind::Interrupted.into());
        }
        let current_epoch = self.target.transport_epoch();
        if guard
            .as_ref()
            .is_none_or(|c| c.features & required != required || c.epoch != current_epoch)
        {
            *guard = Some(connect(&self.target, required, read)?);
        }
        let Some(conn) = guard.as_mut() else {
            return Err(io::Error::other("sidebar socket missing"));
        };
        if let Err(e) = conn.stream.set_read_timeout(Some(read)) {
            *guard = None;
            return Err(e);
        }
        let epoch = conn.epoch;
        let identity = ConnectionIdentities {
            daemon: conn.daemon_identity,
            machine: conn.machine_identity,
        };
        let res = f(
            &mut conn.stream,
            &mut conn.sidebar_since_supported,
            identity,
            epoch,
        )
        .map_err(|e| {
            if e.kind() == io::ErrorKind::WouldBlock {
                io::Error::from(io::ErrorKind::TimedOut)
            } else {
                e
            }
        });
        if !self.target.is_current() {
            *guard = None;
            return Err(io::ErrorKind::Interrupted.into());
        }
        match &res {
            Ok(_) => {
                if self.target.transport_epoch() != epoch {
                    *guard = None;
                }
                self.target.record_outcome_for_epoch(epoch, true, None);
            }
            Err(e) => {
                *guard = None;
                self.target.record_outcome_for_epoch(epoch, false, Some(e));
            }
        }
        res.map(|value| (value, identity, epoch))
    }

    /// `GitWatch` 전용 연결 실행기. `slot`은 정상 배치의 경우 `self.conn`,
    /// 타임아웃 이력이 있는 probation 프로브의 경우 `self.watch_conn`을 쓴다.
    /// 타임아웃으로는 `HostTarget` 연결 상태를 장애로 기록하지 않아 정상 호스트·저장소를 보호한다.
    fn run_watch_exchange(
        &self,
        slot: &Mutex<Option<Conn>>,
        read: Duration,
        reqs: &[GitWatchRequest],
        deadline: Instant,
        per_reply_timeout: Duration,
    ) -> io::Result<PartialBatchOutcome> {
        let mut guard = slot
            .lock()
            .map_err(|_| io::Error::other("sidebar watch socket mutex poisoned"))?;
        if !self.target.is_current() {
            *guard = None;
            return Err(io::ErrorKind::Interrupted.into());
        }
        let current_epoch = self.target.transport_epoch();
        let required = FEAT_CONTROL | FEAT_GIT_WATCH;
        if guard
            .as_ref()
            .is_none_or(|c| c.features & required != required || c.epoch != current_epoch)
        {
            *guard = Some(connect(&self.target, required, read)?);
        }
        let Some(conn) = guard.as_mut() else {
            return Err(io::Error::other("sidebar watch socket missing"));
        };
        if let Err(e) = conn.stream.set_read_timeout(Some(read)) {
            *guard = None;
            return Err(e);
        }
        let epoch = conn.epoch;
        let outcome = watch_exchange_batch_partial(
            &mut conn.stream,
            reqs,
            Some(deadline),
            Some(per_reply_timeout),
        );
        if !self.target.is_current() {
            *guard = None;
            return Err(io::ErrorKind::Interrupted.into());
        }
        match &outcome.error {
            None => {
                if self.target.transport_epoch() != epoch {
                    *guard = None;
                }
                self.target.record_outcome_for_epoch(epoch, true, None);
            }
            Some(err) if is_timeout_error(err) => {
                // 타임아웃으로 미수신 프레임이 소켓에 남을 수 있어 해당 슬롯만 닫되,
                // 호스트 전체 연결 장애(`record_outcome_for_epoch(false)`)로는 전파하지 않는다.
                *guard = None;
            }
            Some(err) => {
                *guard = None;
                self.target
                    .record_outcome_for_epoch(epoch, false, Some(err));
            }
        }
        Ok(outcome)
    }

    /// 워크트리별 미커밋 파일 수(`Request::GitWatch` 재사용).
    /// 한 저장소가 타임아웃·실패해도 이미 도착한 정상 저장소 응답과 `WatchCache` 세대를 유지하며,
    /// 타임아웃된 저장소만 백오프·격리하고 남은 정상 저장소는 이어서 조회한다.
    fn try_dirty(
        &self,
        trees: &BTreeMap<PathBuf, Vec<PathBuf>>,
        priority: &BTreeSet<PathBuf>,
        skip_remote_poll: bool,
    ) -> io::Result<BTreeMap<PathBuf, usize>> {
        let is_local = self.target.allow_local_launch();
        let batch_timeout = if is_local {
            LOCAL_GIT_WATCH_DEADLINE
        } else {
            REMOTE_GIT_WATCH_DEADLINE
        };
        self.try_dirty_with_timeouts(
            trees,
            priority,
            skip_remote_poll,
            batch_timeout,
            PER_WATCH_REPLY_TIMEOUT,
        )
    }

    fn try_dirty_with_timeouts(
        &self,
        trees: &BTreeMap<PathBuf, Vec<PathBuf>>,
        priority: &BTreeSet<PathBuf>,
        skip_remote_poll: bool,
        batch_timeout: Duration,
        per_reply_timeout: Duration,
    ) -> io::Result<BTreeMap<PathBuf, usize>> {
        let Ok(mut cache) = self.watches.lock() else {
            return Ok(BTreeMap::new());
        };
        if trees.values().flatten().next().is_none() {
            if !cache.entries.is_empty() {
                self.with_conn(
                    FEAT_CONTROL | FEAT_GIT_WATCH,
                    CLEAR_GIT_WATCH_DEADLINE,
                    |stream| {
                        let deadline = Instant::now() + CLEAR_GIT_WATCH_DEADLINE;
                        cache.clear_batch(|reqs| watch_exchange_batch(stream, reqs, Some(deadline)))
                    },
                )
                .ok();
            }
            if let Ok(mut guard) = self.last_remote_watch.lock() {
                *guard = None;
            }
            return Ok(BTreeMap::new());
        }
        let now = Instant::now();
        let is_local = self.target.allow_local_launch();
        if !is_local {
            let cooldown_hit = self
                .last_remote_watch
                .lock()
                .ok()
                .and_then(|guard| *guard)
                .is_some_and(|at| at.elapsed() < REMOTE_GIT_WATCH_INTERVAL)
                && cache.matches_trees(trees, now);
            if skip_remote_poll || cooldown_hit {
                return Ok(cache.cached_dirty());
            }
        }

        let deadline = now + batch_timeout;
        let plan = cache.plan_poll(trees, priority, now);

        let mut transport_error: Option<io::Error> = None;
        let mut any_success = false;

        // 1) 정상 저장소 배치: 기존 `self.conn`을 재사용해 단일 UDS·단일 파이프라인 왕복 유지.
        // 한 저장소가 타임아웃돼도 이미 받은 응답을 보존하고 남은 정상 저장소는 즉시 이어서 조회한다.
        let mut pending_removed = plan.removed;
        let mut pending_healthy = plan.healthy;
        while !pending_removed.is_empty() || !pending_healthy.is_empty() {
            let remaining_budget = deadline.saturating_duration_since(Instant::now());
            if remaining_budget.is_zero() {
                break;
            }
            let reqs = cache.build_requests(&pending_removed, &pending_healthy);
            let removed_count = pending_removed.len();
            let outcome = match self.run_watch_exchange(
                &self.conn,
                remaining_budget,
                &reqs,
                deadline,
                per_reply_timeout,
            ) {
                Ok(outcome) => outcome,
                Err(err) if err.kind() == io::ErrorKind::Unsupported => {
                    cache.recompute_repo_states(trees);
                    return Ok(cache.cached_dirty());
                }
                Err(err) => {
                    transport_error = Some(err);
                    break;
                }
            };
            let had_error = outcome.error.is_some();
            if !outcome.replies.is_empty() || !had_error {
                any_success = true;
            }
            let (rest, err) =
                cache.apply_partial_batch(removed_count, &pending_healthy, outcome, Instant::now());
            pending_removed.clear();
            match err {
                None => break,
                Some(err) if is_timeout_error(&err) => {
                    pending_healthy = rest;
                }
                Some(err) => {
                    transport_error = Some(err);
                    break;
                }
            }
        }

        // 2) 타임아웃 이력이 있는 probation 저장소: 전용 `self.watch_conn`으로 격리해 개별 프로브하므로
        // 다시 타임아웃돼도 메인 `self.conn` 스트림을 절대 끊지 않는다.
        if transport_error.is_none() {
            for tree in plan.probation {
                let remaining_budget = deadline.saturating_duration_since(Instant::now());
                if remaining_budget.is_zero() {
                    break;
                }
                let slice = [tree];
                let reqs = cache.build_requests(&[], &slice);
                match self.run_watch_exchange(
                    &self.watch_conn,
                    remaining_budget.min(per_reply_timeout),
                    &reqs,
                    deadline,
                    per_reply_timeout,
                ) {
                    Ok(outcome) => {
                        if outcome.error.is_none() {
                            any_success = true;
                        }
                        let _ = cache.apply_partial_batch(0, &slice, outcome, Instant::now());
                    }
                    Err(err) if err.kind() == io::ErrorKind::Unsupported => break,
                    Err(_) => {}
                }
            }
        }

        cache.recompute_repo_states(trees);
        if any_success
            && !is_local
            && let Ok(mut guard) = self.last_remote_watch.lock()
        {
            *guard = Some(Instant::now());
        }
        if let Some(err) = transport_error
            && !any_success
            && !is_timeout_error(&err)
        {
            return Err(err);
        }
        Ok(cache.cached_dirty())
    }

    fn cached_dirty(&self) -> BTreeMap<PathBuf, usize> {
        self.watches
            .lock()
            .map(|cache| cache.cached_dirty())
            .unwrap_or_default()
    }

    fn repo_load_states(&self) -> BTreeMap<PathBuf, RepoLoadState> {
        self.watches
            .lock()
            .map(|cache| cache.repo_load_states())
            .unwrap_or_default()
    }

    fn fetch(&self) -> io::Result<Snapshot> {
        self.fetch_shared().map(|snapshot| (*snapshot).clone())
    }

    fn fetch_shared(&self) -> io::Result<Arc<Snapshot>> {
        self.fetch_identified().map(|observed| observed.snapshot)
    }

    fn fetch_identified(&self) -> io::Result<IdentifiedSnapshot> {
        self.fetch_identified_with_source()
            .map(|(observed, _)| observed)
    }

    fn fetch_identified_with_source(&self) -> io::Result<(IdentifiedSnapshot, bool)> {
        if !self.target.is_current() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let mut cached = self
            .snapshot
            .lock()
            .map_err(|_| io::Error::other("sidebar snapshot mutex poisoned"))?;
        let current_epoch = self.target.transport_epoch();
        if let Some(snapshot) = cached.as_ref()
            && snapshot.target == self.target
            && snapshot.epoch == current_epoch
            && snapshot.at.elapsed() < Duration::from_millis(450)
        {
            return Ok((snapshot.observed.clone(), false));
        }
        let base_cache = cached
            .as_ref()
            .filter(|snapshot| {
                snapshot.target == self.target
                    && snapshot.epoch == current_epoch
                    && snapshot.sidebar_revision != 0
            })
            .map(|snapshot| SidebarReuse {
                revision: snapshot.sidebar_revision,
                epoch: snapshot.epoch,
                daemon_identity: snapshot.observed.daemon_identity,
                machine_identity: snapshot.observed.machine_identity,
                trees: snapshot.raw_trees.clone(),
                dirs: snapshot.dirs.clone(),
                branches: snapshot.branches.clone(),
                raw_histories: snapshot.raw_histories.clone(),
                raw_closed: snapshot.raw_closed.clone(),
            });
        let is_local = self.target.allow_local_launch();
        // 외부 에이전트 상태는 로컬 호스트에서만 TTL 캐시에서 읽는다. 실패해도 krilld 스냅샷은 그대로 돌려준다.
        let external = if is_local {
            self.external
                .lock()
                .map(|mut cache| cache.get())
                .unwrap_or_default()
        } else {
            BTreeMap::new()
        };
        let result = self.with_identified_conn_context(
            FEAT_CONTROL | FEAT_HOOK | FEAT_SIDEBAR,
            Duration::from_secs(5),
            |stream, sidebar_since_supported, identity, epoch| {
                let matching_base = base_cache.as_ref().filter(|base| {
                    base.epoch == epoch
                        && identity.daemon.is_some()
                        && base.daemon_identity == identity.daemon
                        && base.machine_identity == identity.machine
                });
                fetch_from_versioned(
                    stream,
                    &external,
                    is_local,
                    matching_base,
                    sidebar_since_supported,
                )
            },
        );
        match result {
            Ok((
                VersionedFetch {
                    fetched: (snapshot, branches, histories, closed),
                    dirs,
                    raw_trees,
                    raw_histories,
                    raw_closed,
                    revision,
                    stream_aligned,
                },
                identities,
                epoch,
            )) => {
                if !stream_aligned
                    && let Ok(mut guard) = self.conn.lock()
                    && guard.as_ref().is_some_and(|c| c.epoch == epoch)
                {
                    *guard = None;
                }
                if let Ok(mut guard) = self.branches.lock() {
                    *guard = branches.clone();
                }
                let snapshot = IdentifiedSnapshot {
                    snapshot: Arc::new(snapshot),
                    daemon_identity: identities.daemon,
                    machine_identity: identities.machine,
                };
                *cached = Some(CachedSnapshot {
                    at: Instant::now(),
                    epoch,
                    sidebar_revision: revision,
                    dirs,
                    raw_trees,
                    branches,
                    raw_histories,
                    raw_closed,
                    observed: snapshot.clone(),
                    histories,
                    closed,
                    target: self.target.clone(),
                });
                Ok((snapshot, true))
            }
            Err(error) => {
                *cached = None;
                Err(error)
            }
        }
    }

    fn meta_from_dirty(
        &self,
        trees: &BTreeMap<PathBuf, Vec<PathBuf>>,
        dirty: &BTreeMap<PathBuf, usize>,
    ) -> Meta {
        let is_local = self.target.allow_local_launch();
        let known = self.branches.lock().map(|g| g.clone()).unwrap_or_default();
        let timed_out_repos = self.repo_load_states();
        let mut out = BTreeMap::new();
        for (repo, worktrees) in trees {
            let repo_timed_out =
                matches!(timed_out_repos.get(repo), Some(RepoLoadState::TimedOut(_)));
            for tree in worktrees {
                let meta = Tree {
                    branch: (is_local && !repo_timed_out)
                        .then(|| branch(tree))
                        .flatten()
                        .or_else(|| known.get(tree).cloned()),
                    dirty: dirty.get(tree).copied(),
                };
                out.insert(tree.clone(), meta);
            }
        }
        out
    }

    fn meta(&self, trees: &BTreeMap<PathBuf, Vec<PathBuf>>) -> Meta {
        self.meta_prioritized(trees, &BTreeSet::new())
    }

    fn meta_prioritized(
        &self,
        trees: &BTreeMap<PathBuf, Vec<PathBuf>>,
        priority: &BTreeSet<PathBuf>,
    ) -> Meta {
        let dirty = self
            .try_dirty(trees, priority, false)
            .unwrap_or_else(|_| self.cached_dirty());
        self.meta_from_dirty(trees, &dirty)
    }

    fn try_meta_prioritized(
        &self,
        trees: &BTreeMap<PathBuf, Vec<PathBuf>>,
        priority: &BTreeSet<PathBuf>,
        fetch_elapsed: Duration,
    ) -> io::Result<Meta> {
        let skip_remote_poll = !self.target.allow_local_launch() && fetch_elapsed >= SLOW_POLL;
        let dirty = self.try_dirty(trees, priority, skip_remote_poll)?;
        Ok(self.meta_from_dirty(trees, &dirty))
    }

    fn poll(&self) -> io::Result<PolledSnapshot> {
        let fetch_started = Instant::now();
        let (observed, fetched_live) = self.fetch_identified_with_source()?;
        let fetch_elapsed = fetch_started.elapsed();
        let priority: BTreeSet<PathBuf> = observed
            .snapshot
            .sessions
            .iter()
            .filter_map(|s| s.worktree.clone())
            .collect();
        let meta =
            match self.try_meta_prioritized(&observed.snapshot.trees, &priority, fetch_elapsed) {
                Ok(meta) => meta,
                Err(err) if !fetched_live && !is_timeout_error(&err) => return Err(err),
                Err(_) => self.meta_from_dirty(&observed.snapshot.trees, &self.cached_dirty()),
            };
        Ok(PolledSnapshot { observed, meta })
    }

    fn hide(&self) {
        let Ok(mut cache) = self.watches.lock() else {
            return;
        };
        let Ok(mut connection) = self.conn.lock() else {
            return;
        };
        // 숨김 정리는 이미 열린 연결만 사용한다. 새 터널·연결을 시작하지 않는다.
        if let Some(conn) = connection.as_mut() {
            conn.stream
                .set_read_timeout(Some(CLEAR_GIT_WATCH_DEADLINE))
                .ok();
            let deadline = Instant::now() + CLEAR_GIT_WATCH_DEADLINE;
            cache
                .clear_batch(|reqs| watch_exchange_batch(&mut conn.stream, reqs, Some(deadline)))
                .ok();
        }
        cache.entries.clear();
        cache.repo_states.clear();
        cache.active_watches.clear();
        if let Ok(mut guard) = self.last_remote_watch.lock() {
            *guard = None;
        }
        *connection = None;
        if let Ok(mut wconn) = self.watch_conn.lock() {
            *wconn = None;
        }
    }
}

impl Source for Socket {
    fn target(&self) -> Option<&HostTarget> {
        Some(&self.shared.target)
    }

    fn fetch(&self) -> io::Result<Snapshot> {
        self.shared.fetch()
    }

    fn fetch_shared(&self) -> io::Result<Arc<Snapshot>> {
        self.shared.fetch_shared()
    }

    fn fetch_identified(&self) -> io::Result<IdentifiedSnapshot> {
        self.shared.fetch_identified()
    }

    fn forget_snapshot(&self) {
        if let Ok(mut cached) = self.shared.snapshot.lock() {
            *cached = None;
        }
    }

    fn prompt_histories(&self) -> super::PromptHistories {
        self.shared
            .snapshot
            .lock()
            .ok()
            .and_then(|cached| cached.as_ref().map(|cached| cached.histories.clone()))
            .unwrap_or_default()
    }

    fn closed_sessions(&self) -> krill_proto::control::ClosedSessionRanges {
        self.shared
            .snapshot
            .lock()
            .ok()
            .and_then(|cached| cached.as_ref().map(|cached| cached.closed.clone()))
            .unwrap_or_default()
    }

    fn disable_background_worker(&self) {
        self.threaded
            .store(false, std::sync::atomic::Ordering::Relaxed);
    }

    fn meta(&self, trees: &BTreeMap<PathBuf, Vec<PathBuf>>) -> Meta {
        self.shared.meta(trees)
    }

    fn meta_prioritized(
        &self,
        trees: &BTreeMap<PathBuf, Vec<PathBuf>>,
        priority: &BTreeSet<PathBuf>,
    ) -> Meta {
        self.shared.meta_prioritized(trees, priority)
    }

    fn repo_load_states(&self) -> BTreeMap<PathBuf, RepoLoadState> {
        self.shared.repo_load_states()
    }

    fn poll_snapshot(&self) -> super::PollSnapshot {
        let (send, recv) = tokio::sync::oneshot::channel();
        let shared = Arc::clone(&self.shared);
        self.enqueue(Box::new(move || {
            // 폴링 루프가 바뀌어 기다리는 쪽이 없으면 ssh·IPC를 새로 시작하지 않는다.
            if send.is_closed() {
                return;
            }
            let started = Instant::now();
            let polled = shared.poll();
            // 꺼진 원격 호스트 재시도(ssh) 같은 긴 폴링을 운영 로그에 남겨 UI 멈춤 시각과 대조할 수 있게 한다.
            let elapsed = started.elapsed();
            let decision =
                slow_poll_decision(&shared.target, polled.is_ok(), elapsed, Instant::now());
            if decision.log {
                tracing::info!(
                    remote = !shared.target.allow_local_launch(),
                    host_kind = host_kind(&shared.target),
                    host_hash = %host_hash(shared.target.host()),
                    ok = polled.is_ok(),
                    elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
                    suppressed_repeats = decision.suppressed_repeats,
                    "sidebar host poll slow"
                );
            }
            send.send(polled).ok();
        }));
        Box::pin(async move {
            recv.await
                .unwrap_or_else(|_| Err(io::Error::other("sidebar host worker stopped")))
        })
    }

    fn set_visible(&self, visible: bool) {
        if visible {
            return;
        }
        // 진행 중인 폴링(원격 ssh 포함) 뒤에 차례로 정리한다. 호출자는 연결 뮤텍스를 기다리지 않는다.
        let shared = Arc::clone(&self.shared);
        if !self.enqueue(Box::new(move || shared.hide())) {
            self.shared.hide();
        }
    }

    fn new_worktree(&self, req: NewWorktree) -> io::Result<Reply> {
        // ponytail: 큰 레포의 생성·include 복사를 기다리는 고정 상한. 넘으면 오류로 보이고 결과는 다음 폴링에 나타난다.
        let mut stream = control(
            &self.shared.target,
            FEAT_CONTROL | FEAT_WORKTREE,
            Duration::from_secs(300),
        )?;
        stream.write_all(&Request::NewWorktree(req).encode()?)?;
        let (kind, bytes) =
            krill_proto::ipc::read_frame(&mut stream)?.ok_or(io::ErrorKind::UnexpectedEof)?;
        Reply::decode(kind, &bytes).map_err(io::Error::other)
    }

    fn remove_worktree(&self, req: krill_proto::control::RemoveWorktree) -> io::Result<Reply> {
        let mut stream = control(
            &self.shared.target,
            FEAT_CONTROL | krill_proto::control::FEAT_WORKTREE_REMOVE,
            Duration::from_secs(60),
        )?;
        stream.write_all(&Request::RemoveWorktree(req).encode()?)?;
        let (kind, bytes) =
            krill_proto::ipc::read_frame(&mut stream)?.ok_or(io::ErrorKind::UnexpectedEof)?;
        Reply::decode(kind, &bytes).map_err(io::Error::other)
    }

    fn worktree_refs(&self, repo: &Path) -> io::Result<Vec<String>> {
        let mut stream = control(
            &self.shared.target,
            FEAT_CONTROL | krill_proto::control::FEAT_WORKTREE_REFS,
            Duration::from_secs(8),
        )?;
        stream.write_all(
            &Request::WorktreeRefs {
                repo: repo.as_os_str().as_bytes().to_vec(),
            }
            .encode()?,
        )?;
        let (kind, bytes) =
            krill_proto::ipc::read_frame(&mut stream)?.ok_or(io::ErrorKind::UnexpectedEof)?;
        match Reply::decode(kind, &bytes).map_err(io::Error::other)? {
            Reply::WorktreeRefs(refs) => Ok(refs),
            Reply::WorktreeFailed(error) => Err(io::Error::other(error)),
            Reply::Failed(error) => Err(io::Error::other(error.to_string())),
            _ => Err(io::ErrorKind::InvalidData.into()),
        }
    }

    fn prepare_worktree(&self, req: krill_proto::control::PrepareWorktree) -> io::Result<Reply> {
        let mut stream = control(
            &self.shared.target,
            FEAT_CONTROL | krill_proto::control::FEAT_WORKTREE_PREPARE,
            Duration::from_secs(2),
        )?;
        stream.write_all(&Request::PrepareWorktree(req).encode()?)?;
        let (kind, bytes) =
            krill_proto::ipc::read_frame(&mut stream)?.ok_or(io::ErrorKind::UnexpectedEof)?;
        Reply::decode(kind, &bytes).map_err(io::Error::other)
    }

    fn comments(&self) -> BTreeMap<PathBuf, String> {
        if !self.shared.target.allow_local_launch() {
            return BTreeMap::new();
        }
        super::external::state_dir_from(None, Some(self.shared.target.socket()))
            .map(|d| super::external::load_comments(&d))
            .unwrap_or_default()
    }
}

/// 작은 git 메타 파일 하나(HEAD, `.git` 링크)를 읽는다.
fn small(path: &Path) -> Option<String> {
    let mut text = String::new();
    fs::File::open(path)
        .ok()?
        .take(4096)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

/// 워크트리의 현재 브랜치. `.git` 디렉터리(주 워크트리)와 `gitdir:` 링크 파일(추가 워크트리)을 둘 다 따른다.
/// detached HEAD·읽기 실패는 `None`.
pub(super) fn branch(tree: &Path) -> Option<String> {
    let git = tree.join(".git");
    let dir = if git.is_dir() {
        git
    } else {
        let link = small(&git)?;
        let dir = PathBuf::from(link.strip_prefix("gitdir:")?.trim());
        tree.join(dir)
    };
    let head = small(&dir.join("HEAD"))?;
    head.trim()
        .strip_prefix("ref: refs/heads/")
        .filter(|b| !b.is_empty())
        .map(str::to_owned)
}

/// Hello 협상을 마친 제어 연결. `required` 비트를 모두 협상하지 못하면 `Unsupported`.
fn connect(target: &HostTarget, required: u64, read: Duration) -> io::Result<Conn> {
    use krill_proto::ipc::{self, ClientRole};
    let hello = krill_proto::daemon::client_hello(ClientRole::App, "krill-app-sidebar");
    // Never launch a second local daemon from the sidebar; Shell owns local daemon reconnection.
    // For remote hosts (`!allow_local_launch`), `target.connect` ensures the shared tunnel socket
    // and handshakes without ever spawning a local daemon.
    if target.allow_local_launch() {
        let mut stream = UnixStream::connect(target.socket())?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        let (kind, body) = ipc::read_frame(&mut stream)?.ok_or(io::ErrorKind::UnexpectedEof)?;
        let (server, daemon_identity, machine_identity) =
            ipc::ServerHello::decode_with_identities(kind, &body)?;
        let negotiated = ipc::negotiate(&server, &hello).ok_or(io::ErrorKind::Unsupported)?;
        if negotiated.features & required != required {
            return Err(io::ErrorKind::Unsupported.into());
        }
        stream.write_all(&hello.encode()?)?;
        stream.set_read_timeout(Some(read))?;
        Ok(Conn {
            stream,
            features: negotiated.features,
            epoch: target.transport_epoch(),
            daemon_identity,
            machine_identity,
            sidebar_since_supported: true,
        })
    } else {
        let (c, epoch) = target.connect_with_epoch(&hello).map_err(|e| match e {
            krill_proto::daemon::Error::Io(io_err) => io_err,
            other => io::Error::other(other.to_string()),
        })?;
        if c.negotiated.features & required != required {
            return Err(io::ErrorKind::Unsupported.into());
        }
        c.stream.set_read_timeout(Some(read))?;
        c.stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        Ok(Conn {
            stream: c.stream,
            features: c.negotiated.features,
            epoch,
            daemon_identity: c.daemon_identity,
            machine_identity: c.machine_identity,
            sidebar_since_supported: true,
        })
    }
}

fn control(target: &HostTarget, required: u64, read: Duration) -> io::Result<UnixStream> {
    connect(target, required, read).map(|c| c.stream)
}

/// 외부 에이전트(`claude agents --json`) 상태의 TTL 캐시(MK-083).
/// `fetch`는 백그라운드 스레드에서 500ms마다 도는데 CLI 실측 p50이 279ms라
/// (docs/spikes/MK-083.md) 매번 실행할 수 없어 결과를 묶어 재사용한다.
#[derive(Default)]
pub(super) struct ExternalCache {
    fetched_at: Option<Instant>,
    states: BTreeMap<PathBuf, super::external::ExternalHit>,
}

/// `claude agents --json` 재조회 최소 간격.
const EXTERNAL_TTL: Duration = Duration::from_secs(30);
/// `claude agents --json` 실행 상한. 넘기면 빈 목록으로 fail-open한다.
const EXTERNAL_TIMEOUT: Duration = Duration::from_secs(20);
/// `claude agents --json` stdout 상한(`krill_proto::agent::external::MAX_INPUT` 준수).
const EXTERNAL_MAX_BYTES: u64 = 8 * 1024 * 1024;

impl ExternalCache {
    fn get(&mut self) -> BTreeMap<PathBuf, super::external::ExternalHit> {
        // AS-07: launchd 기본 PATH에서도 찾도록 실행 파일을 미리 결정한다.
        let claude_bin = std::env::var_os("KRILL_CLAUDE_BIN");
        let bin = super::external::resolve_claude_bin(
            claude_bin.as_deref().and_then(|s| s.to_str()),
            &std::env::var_os("PATH").unwrap_or_default(),
            &crate::accounts::default_home(),
        );
        let agents_json = std::env::var_os("KRILL_EXTERNAL_AGENTS_JSON");
        self.get_with(agents_json.as_deref().and_then(|s| s.to_str()), &bin)
    }

    /// 외부 상태 조회의 본체. 주입 JSON·CLI 경로를 인자로 받아 환경변수 없이 검증한다.
    /// 주입 JSON이 최우선이고 TTL을 무시한다.
    fn get_with(
        &mut self,
        json_override: Option<&str>,
        cli_bin: &Path,
    ) -> BTreeMap<PathBuf, super::external::ExternalHit> {
        if let Some(raw) = json_override {
            self.states = states_from_json(raw);
            self.fetched_at = Some(Instant::now());
            return self.states.clone();
        }
        let fresh = self
            .fetched_at
            .is_some_and(|at| at.elapsed() < EXTERNAL_TTL);
        if !fresh {
            self.states = read_cli_states_with(cli_bin);
            self.fetched_at = Some(Instant::now());
        }
        self.states.clone()
    }
}

/// `claude agents --json` stdout(JSON 배열)에서 cwd → 표시 상태·pid를 만든다.
/// 배열이 아니면 빈 목록, 깨진 원소·빈 cwd는 건너뛴다.
fn states_from_json(raw: &str) -> BTreeMap<PathBuf, super::external::ExternalHit> {
    krill_proto::agent::external::parse(raw)
        .into_iter()
        .filter(|ext| !ext.cwd.is_empty())
        .map(|ext| {
            let hit = super::external::ExternalHit {
                state: ext.agent_state(),
                pid: ext.pid,
            };
            (PathBuf::from(ext.cwd), hit)
        })
        .collect()
}

/// `claude agents --json`을 bounded 실행한다. CLI 경로는 인자로 받는다.
/// `KRILL_CLAUDE_BIN` 환경변수로 실행 파일을 바꿀 수 있다(테스트 주입·수동 지정용).
/// 바이너리가 없거나·시간을 넘기거나·실패하면 빈 목록으로 fail-open해 사이드바 폴링을 막지 않는다.
fn read_cli_states_with(cli_bin: &Path) -> BTreeMap<PathBuf, super::external::ExternalHit> {
    use std::process::Stdio;
    let Ok(mut child) = crate::platform::background_command(cli_bin)
        .args(["agents", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return BTreeMap::new();
    };
    let Some(stdout) = child.stdout.take() else {
        child.kill().ok();
        child.wait().ok();
        return BTreeMap::new();
    };
    let deadline = Instant::now() + EXTERNAL_TIMEOUT;
    let Ok(reader) = crate::process_io::read(stdout, EXTERNAL_MAX_BYTES + 1, deadline) else {
        child.kill().ok();
        child.wait().ok();
        return BTreeMap::new();
    };
    let exited_ok = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Err(_) => break false,
            Ok(None) => {
                if Instant::now() >= deadline {
                    break false;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    };
    // 자손이 파이프를 상속해도 직접 자식의 종료 후 무기한 join하지 않는다.
    child.kill().ok();
    child.wait().ok();
    let Ok(captured) = reader.finish(deadline + Duration::from_millis(50)) else {
        return BTreeMap::new();
    };
    if captured.timed_out {
        return BTreeMap::new();
    }
    let bytes = captured.bytes;
    if !exited_ok || u64::try_from(bytes.len()).is_ok_and(|n| n > EXTERNAL_MAX_BYTES) {
        return BTreeMap::new();
    }
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return BTreeMap::new();
    };
    states_from_json(text)
}

/// 예전 Windows 데몬은 `canonicalize`한 워크트리를 `\\?\C:\x`로 보냈다. 셸 cwd(`C:\x`)와 맞추고 이름도
/// 읽히게 접두사를 뗀다. 다른 장치 이름공간(`\\?\Volume{..}`)은 뜻이 바뀌므로 그대로 둔다.
fn strip_verbatim(bytes: Vec<u8>) -> Vec<u8> {
    if let Some(share) = bytes.strip_prefix(b"\\\\?\\UNC\\") {
        return [b"\\\\", share].concat();
    }
    match bytes.strip_prefix(b"\\\\?\\") {
        Some(rest @ [drive, b':', ..]) if drive.is_ascii_alphabetic() => rest.to_vec(),
        _ => bytes,
    }
}

type FetchedSnapshot = (
    Snapshot,
    BTreeMap<PathBuf, String>,
    super::PromptHistories,
    krill_proto::control::ClosedSessionRanges,
);

struct SidebarReuse {
    revision: u64,
    epoch: u64,
    daemon_identity: Option<krill_proto::ipc::DaemonIdentity>,
    machine_identity: Option<krill_proto::ipc::MachineIdentity>,
    trees: BTreeMap<PathBuf, Vec<PathBuf>>,
    dirs: BTreeMap<krill_proto::SessionId, PathBuf>,
    branches: BTreeMap<PathBuf, String>,
    raw_histories: Vec<(
        krill_proto::SessionId,
        krill_proto::git::SessionPromptHistory,
    )>,
    raw_closed: krill_proto::control::ClosedSessionRanges,
}

struct VersionedFetch {
    fetched: FetchedSnapshot,
    dirs: BTreeMap<krill_proto::SessionId, PathBuf>,
    raw_trees: BTreeMap<PathBuf, Vec<PathBuf>>,
    raw_histories: Vec<(
        krill_proto::SessionId,
        krill_proto::git::SessionPromptHistory,
    )>,
    raw_closed: krill_proto::control::ClosedSessionRanges,
    revision: u64,
    stream_aligned: bool,
}

#[cfg(all(test, unix))]
fn fetch_from<S: io::Read + io::Write>(
    stream: &mut S,
    external: &BTreeMap<PathBuf, super::external::ExternalHit>,
    is_local: bool,
) -> io::Result<FetchedSnapshot> {
    fetch_from_tracked(stream, external, is_local).map(|(fetched, _)| fetched)
}

#[cfg(all(test, unix))]
fn fetch_from_tracked<S: io::Read + io::Write>(
    stream: &mut S,
    external: &BTreeMap<PathBuf, super::external::ExternalHit>,
    is_local: bool,
) -> io::Result<(FetchedSnapshot, bool)> {
    let mut use_since = false;
    fetch_from_versioned(stream, external, is_local, None, &mut use_since)
        .map(|vf| (vf.fetched, vf.stream_aligned))
}

fn fetch_from_versioned<S: io::Read + io::Write>(
    stream: &mut S,
    external: &BTreeMap<PathBuf, super::external::ExternalHit>,
    is_local: bool,
    reuse: Option<&SidebarReuse>,
    sidebar_since_supported: &mut bool,
) -> io::Result<VersionedFetch> {
    use krill_proto::ipc;
    let since_req = if *sidebar_since_supported {
        let since = reuse.map_or(0, |r| r.revision);
        Request::SidebarSince { since }
    } else {
        Request::Sidebar
    };
    // 네 요청을 한 번에 써서 왕복을 줄이고, 같은 연결에서 차례로 읽어 세션 목록과 어긋나지 않게 한다.
    let mut batch = Vec::with_capacity(64);
    for request in [
        Request::List,
        Request::States,
        since_req,
        Request::SessionAccounts,
    ] {
        batch.extend_from_slice(&request.encode()?);
    }
    stream.write_all(&batch)?;
    let read_reply = |s: &mut S| -> io::Result<Reply> {
        let (kind, bytes) = ipc::read_frame(s)?.ok_or(io::ErrorKind::UnexpectedEof)?;
        Reply::decode(kind, &bytes).map_err(io::Error::other)
    };
    let Reply::Sessions(sessions) = read_reply(stream)? else {
        return Err(io::ErrorKind::InvalidData.into());
    };
    let Reply::States(states) = read_reply(stream)? else {
        return Err(io::ErrorKind::InvalidData.into());
    };
    let sidebar_reply = read_reply(stream)?;
    // OWE-707: 실행 당시 계정 표시용. 구 데몬(`BadRequest`·`Failed`·읽기 오류)이면 비워 배지를 숨긴다.
    // 같은 연결에서 이어서 읽어 세션 목록과 어긋나지 않게 한다. PTY에는 손대지 않는다.
    let (accounts, stream_aligned): (BTreeMap<_, _>, bool) = match read_reply(stream) {
        Ok(Reply::SessionAccounts(list)) => {
            (list.into_iter().map(|a| (a.session, a)).collect(), true)
        }
        Ok(_) => (BTreeMap::new(), true),
        Err(_) => (BTreeMap::new(), false),
    };
    let path = |bytes: Vec<u8>| PathBuf::from(std::ffi::OsString::from_vec(strip_verbatim(bytes)));
    let (raw_trees, dirs, branches, raw_histories, raw_closed, revision) = match sidebar_reply {
        Reply::Sidebar(data) => {
            let branches = data
                .branches
                .into_iter()
                .map(|(wt, branch)| (path(wt), branch))
                .collect();
            let trees = data
                .repositories
                .into_iter()
                .map(|r| {
                    (
                        path(r.repo),
                        r.worktrees.into_iter().map(path).collect::<Vec<_>>(),
                    )
                })
                .collect();
            let dirs = data
                .sessions
                .into_iter()
                .map(|s| (s.session, path(s.cwd)))
                .collect();
            (
                trees,
                dirs,
                branches,
                data.prompt_histories,
                data.closed_sessions,
                0,
            )
        }
        Reply::SidebarSince {
            revision,
            data: Some(data),
        } => {
            let branches = data
                .branches
                .into_iter()
                .map(|(wt, branch)| (path(wt), branch))
                .collect();
            let trees = data
                .repositories
                .into_iter()
                .map(|r| {
                    (
                        path(r.repo),
                        r.worktrees.into_iter().map(path).collect::<Vec<_>>(),
                    )
                })
                .collect();
            let dirs = data
                .sessions
                .into_iter()
                .map(|s| (s.session, path(s.cwd)))
                .collect();
            (
                trees,
                dirs,
                branches,
                data.prompt_histories,
                data.closed_sessions,
                revision,
            )
        }
        Reply::SidebarSince {
            revision,
            data: None,
        } => {
            let covers_sessions = reuse.is_some_and(|prev| {
                prev.revision == revision
                    && sessions.iter().all(|s| prev.dirs.contains_key(&s.session))
            });
            if covers_sessions && let Some(prev) = reuse {
                (
                    prev.trees.clone(),
                    prev.dirs.clone(),
                    prev.branches.clone(),
                    prev.raw_histories.clone(),
                    prev.raw_closed.clone(),
                    revision,
                )
            } else {
                // Defensive fallback if revision matches no local cache (e.g. concurrent reset).
                if !stream_aligned {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                stream.write_all(&Request::Sidebar.encode()?)?;
                let Reply::Sidebar(data) = read_reply(stream)? else {
                    return Err(io::ErrorKind::InvalidData.into());
                };
                let branches = data
                    .branches
                    .into_iter()
                    .map(|(wt, branch)| (path(wt), branch))
                    .collect();
                let trees = data
                    .repositories
                    .into_iter()
                    .map(|r| {
                        (
                            path(r.repo),
                            r.worktrees.into_iter().map(path).collect::<Vec<_>>(),
                        )
                    })
                    .collect();
                let dirs = data
                    .sessions
                    .into_iter()
                    .map(|s| (s.session, path(s.cwd)))
                    .collect();
                (
                    trees,
                    dirs,
                    branches,
                    data.prompt_histories,
                    data.closed_sessions,
                    0,
                )
            }
        }
        Reply::Failed(krill_proto::control::Failure::BadRequest) if *sidebar_since_supported => {
            // Old daemon does not understand `Request::SidebarSince`: disable permanently on this
            // connection and fall back seamlessly to `Request::Sidebar`.
            *sidebar_since_supported = false;
            if !stream_aligned {
                return Err(io::ErrorKind::InvalidData.into());
            }
            stream.write_all(&Request::Sidebar.encode()?)?;
            let Reply::Sidebar(data) = read_reply(stream)? else {
                return Err(io::ErrorKind::InvalidData.into());
            };
            let branches = data
                .branches
                .into_iter()
                .map(|(wt, branch)| (path(wt), branch))
                .collect();
            let trees = data
                .repositories
                .into_iter()
                .map(|r| {
                    (
                        path(r.repo),
                        r.worktrees.into_iter().map(path).collect::<Vec<_>>(),
                    )
                })
                .collect();
            let dirs = data
                .sessions
                .into_iter()
                .map(|s| (s.session, path(s.cwd)))
                .collect();
            (
                trees,
                dirs,
                branches,
                data.prompt_histories,
                data.closed_sessions,
                0,
            )
        }
        _ => return Err(io::ErrorKind::InvalidData.into()),
    };
    let mut trees = raw_trees.clone();
    if is_local {
        super::external::include_claude_worktrees(&mut trees);
    }
    let external_states = external;
    let mut states: BTreeMap<_, _> = states.into_iter().map(|s| (s.session, s.status)).collect();
    // 데몬의 `Exited`+`Process`는 PTY 종료와 "에이전트만 끝나고 로그인 셸이 남음"을 함께 뜻한다.
    // PTY가 살아 있으면 일반 터미널이다. 전경 프로세스·제목·셸 정보는 터미널의 것이라 남긴다.
    for s in sessions.iter().filter(|s| s.status.is_none()) {
        if let Some(status) = states.get_mut(&s.session)
            && status.state == AgentState::Exited
            && status.source == Some(krill_proto::control::Source::Process)
        {
            status.state = AgentState::Unknown;
            status.confidence = krill_proto::control::Confidence::Low;
            status.agent.clear();
            status.subagents.clear();
        }
    }
    // AS-08: 외부 pid가 있는 후보가 있을 때만 프로세스 표를 한 번 읽는다.
    let want_parents = sessions.iter().any(|s| {
        s.status.is_none()
            && states
                .get(&s.session)
                .is_none_or(|st| st.state == AgentState::Unknown)
            && dirs.get(&s.session).is_some_and(|cwd| {
                external_states
                    .get(cwd)
                    .is_some_and(|hit| hit.pid.is_some())
            })
    });
    let parents = want_parents.then(super::external::parent_map).flatten();
    let mut sessions: Vec<_> = sessions
        .into_iter()
        .map(|s| {
            let mut status = states.remove(&s.session).unwrap_or(AgentStatus::UNKNOWN);
            if s.status.is_some() {
                status.state = AgentState::Exited;
                status.source = Some(krill_proto::control::Source::Process);
                status.foreground = None;
            } else if status.state == AgentState::Unknown
                && let Some(cwd) = dirs.get(&s.session)
                && let Some(&hit) = external_states.get(cwd)
                // AS-08: cwd만 같다고 무관한 셸에 덮어씌우지 않는다. 외부 에이전트 pid가
                // 세션 루트 자신이거나 후손일 때만 외부 상태를 쓴다.
                && super::external::linked_to_session(hit.pid, s.pid, parents.as_ref())
            {
                status.state = hit.state;
            }
            let worktree = dirs.get(&s.session).and_then(|cwd| {
                trees
                    .values()
                    .flatten()
                    .filter(|p| super::path_within(cwd, p))
                    // Windows 호스트 경로는 이 OS에서 한 덩어리라 구성 요소 수 대신 길이로 가장 깊은 것을 고른다.
                    .max_by_key(|p| p.as_os_str().len())
                    .cloned()
            });
            let mut session = Session {
                id: s.session,
                status,
                worktree,
                cwd: dirs
                    .get(&s.session)
                    .filter(|p| !p.as_os_str().is_empty())
                    .cloned(),
                account: accounts.get(&s.session).cloned(),
            };
            if session.agent_ended() {
                session.account = None;
            }
            session
        })
        .collect();
    sessions.sort_by_key(|s| s.id);
    let mut closed = raw_closed.clone();
    for s in &sessions {
        closed.remove(s.id);
    }
    let histories = raw_histories
        .iter()
        .filter(|(id, _)| sessions.iter().any(|s| s.id == *id))
        .cloned()
        .collect();
    Ok(VersionedFetch {
        fetched: (Snapshot { sessions, trees }, branches, histories, closed),
        dirs,
        raw_trees,
        raw_histories,
        raw_closed,
        revision,
        stream_aligned,
    })
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;

    #[test]
    fn unreachable_host_logs_one_slow_failure_per_outage() {
        let mut tracker = SlowPollTracker::default();
        let slow = SLOW_POLL * 3;
        let t0 = Instant::now();
        let polls = [
            (0, false, slow),
            (2, false, slow),
            (4, false, Duration::ZERO),
            (6, false, slow),
            // A single quick response does not end an outage.
            (8, true, Duration::ZERO),
            (10, false, slow),
            // Two consecutive successes clear the outage so a new outage logs again.
            (12, true, Duration::ZERO),
            (14, true, Duration::ZERO),
            (16, false, slow),
            // Slow ok=true polls are rate-limited by SLOW_OK_LOG_COOLDOWN.
            (18, true, slow),
            (20, true, slow),
            (20 + SLOW_OK_LOG_COOLDOWN.as_secs() + 1, true, slow),
        ];
        let lines: Vec<_> = polls
            .into_iter()
            .map(|(secs, ok, elapsed)| {
                let d = tracker.record(ok, elapsed, t0 + Duration::from_secs(secs));
                (d.log, d.suppressed_repeats)
            })
            .collect();
        assert_eq!(
            lines,
            [
                (true, 0),
                (false, 0),
                (false, 0),
                (false, 0),
                (false, 0),
                (false, 0),
                (false, 0),
                (false, 0),
                (true, 0),
                (true, 0),
                (false, 0),
                (true, 1),
            ]
        );
    }

    #[test]
    fn slow_failure_relogs_after_cooldown_and_persists_across_socket_recreation() {
        let mut tracker = SlowPollTracker::default();
        let slow = SLOW_POLL * 2;
        let t0 = Instant::now();
        assert!(tracker.record(false, slow, t0).log);
        assert!(
            !tracker
                .record(false, slow, t0 + Duration::from_secs(10))
                .log
        );
        assert!(
            !tracker
                .record(false, slow, t0 + Duration::from_secs(20))
                .log
        );
        let relog = tracker.record(false, slow, t0 + SLOW_FAILURE_RELOG_COOLDOWN);
        assert!(relog.log);
        assert_eq!(relog.suppressed_repeats, 2);

        // Recreating Socket (e.g. sidebar hide/unhide) preserves host slow-poll suppression.
        let target_a =
            HostTarget::remote("slow-poll-persist-test", "/tmp/unused-slow-a.sock".into());
        let target_b =
            HostTarget::remote("slow-poll-persist-test", "/tmp/unused-slow-b.sock".into());
        assert!(slow_poll_decision(&target_a, false, slow, t0).log);
        drop(target_a);
        assert!(
            !slow_poll_decision(&target_b, false, slow, t0 + Duration::from_secs(2)).log,
            "recreating HostTarget/Socket for the same host must keep outage cooldown"
        );
    }

    #[test]
    fn host_discriminator_never_leaks_destination_or_raw_id() {
        let ssh = HostTarget::remote("ssh-owen@secret.example.com", "/tmp/unused-ssh.sock".into());
        let iroh = HostTarget::remote("iroh:studio-node", "/tmp/unused-iroh.sock".into());
        assert_eq!(host_kind(&ssh), "ssh");
        assert_eq!(host_kind(&iroh), "iroh");
        let hash = host_hash(ssh.host());
        assert_eq!(hash.len(), 8);
        assert!(!hash.contains("owen"));
        assert!(!hash.contains("secret"));
    }

    #[test]
    fn remote_dirty_propagates_transport_eof_and_throttles_watch_polls() {
        use krill_proto::ipc::{self as wire, DaemonIdentity, ServerHello};
        use std::os::unix::net::UnixListener;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let root = PathBuf::from(format!("/tmp/krill-dirty-err-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        fs::create_dir_all(&root).unwrap();
        let path = root.join("daemon.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let watch_count = Arc::new(AtomicUsize::new(0));
        let watch_seen = Arc::clone(&watch_count);

        let worker = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let hello = ServerHello {
                proto_min: wire::PROTO_MIN,
                proto_max: wire::PROTO_MAX,
                features: wire::FEATURES,
                build: "fixture".into(),
                instance_id: 1,
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            stream
                .write_all(&hello.encode_with_identity(DaemonIdentity([9; 16])).unwrap())
                .unwrap();
            wire::read_frame(&mut stream).unwrap().unwrap();
            // 1. First poll: GitWatch succeeds once.
            let (kind, body) = wire::read_frame(&mut stream).unwrap().unwrap();
            assert!(matches!(
                Request::decode(kind, &body).unwrap(),
                Request::GitWatch(_)
            ));
            watch_seen.fetch_add(1, Ordering::SeqCst);
            stream
                .write_all(
                    &Reply::GitWatch(GitWatchReply::Unchanged { pending: false })
                        .encode()
                        .unwrap(),
                )
                .unwrap();
            // Drop socket so a forced unthrottled second GitWatch fails with UnexpectedEof.
            drop(stream);
        });

        let socket = Socket::new(HostTarget::remote("dirty-err-test", path));
        let trees = BTreeMap::from([("/repo".into(), vec!["/repo".into()])]);
        *socket.shared.snapshot.lock().unwrap() = Some(CachedSnapshot {
            at: Instant::now(),
            epoch: socket.shared.target.transport_epoch(),
            sidebar_revision: 0,
            dirs: BTreeMap::new(),
            raw_trees: trees.clone(),
            branches: BTreeMap::new(),
            raw_histories: Vec::new(),
            raw_closed: krill_proto::control::ClosedSessionRanges::default(),
            observed: IdentifiedSnapshot {
                snapshot: Arc::new(Snapshot {
                    trees: trees.clone(),
                    ..Snapshot::default()
                }),
                daemon_identity: Some(DaemonIdentity([9; 16])),
                machine_identity: None,
            },
            histories: BTreeMap::new(),
            closed: krill_proto::control::ClosedSessionRanges::default(),
            target: socket.shared.target.clone(),
        });

        // First poll executes GitWatch and seeds remote watch cooldown.
        assert!(socket.shared.poll().is_ok());
        assert_eq!(watch_count.load(Ordering::SeqCst), 1);

        // Second poll within REMOTE_GIT_WATCH_INTERVAL reuses cache without hitting socket.
        assert!(socket.shared.poll().is_ok());
        assert_eq!(watch_count.load(Ordering::SeqCst), 1);

        // Once cooldown expires, transport EOF during GitWatch propagates Err from poll().
        *socket.shared.last_remote_watch.lock().unwrap() =
            Instant::now().checked_sub(REMOTE_GIT_WATCH_INTERVAL + Duration::from_secs(1));
        assert!(
            socket.shared.poll().is_err(),
            "transport disconnect in dirty() must fail poll() instead of masking Disconnected"
        );
        worker.join().unwrap();
        drop(socket);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn snapshot_is_shared_across_sources_but_git_watch_state_is_independent() {
        let paths = krill_proto::daemon::Paths {
            socket: "/unused/shared-sidebar-snapshot.sock".into(),
            holder: "/unused/holder".into(),
            krilld: "/unused/daemon".into(),
        };
        let first = Socket::new(&paths);
        let second = Socket::new(&paths);
        assert!(Arc::ptr_eq(&first.shared.snapshot, &second.shared.snapshot));
        let snapshot = Arc::new(Snapshot::default());
        let identity = Some(krill_proto::ipc::DaemonIdentity([7; 16]));
        *first.shared.snapshot.lock().unwrap() = Some(CachedSnapshot {
            at: Instant::now(),
            epoch: first.shared.target.transport_epoch(),
            sidebar_revision: 0,
            dirs: BTreeMap::new(),
            raw_trees: BTreeMap::new(),
            branches: BTreeMap::new(),
            raw_histories: Vec::new(),
            raw_closed: krill_proto::control::ClosedSessionRanges::default(),
            observed: IdentifiedSnapshot {
                snapshot: snapshot.clone(),
                daemon_identity: identity,
                machine_identity: Some(krill_proto::ipc::MachineIdentity([8; 16])),
            },
            histories: BTreeMap::new(),
            closed: krill_proto::control::ClosedSessionRanges::default(),
            target: first.shared.target.clone(),
        });
        assert_eq!(first.fetch_identified().unwrap().daemon_identity, identity);
        assert_eq!(second.fetch_identified().unwrap().daemon_identity, identity);
        assert_eq!(
            second.fetch_identified().unwrap().machine_identity,
            Some(krill_proto::ipc::MachineIdentity([8; 16]))
        );
        assert!(
            second.shared.conn.lock().unwrap().is_none(),
            "cache hit carries identity without opening another stream"
        );
        assert!(Arc::ptr_eq(&first.fetch_shared().unwrap(), &snapshot));
        assert!(Arc::ptr_eq(&second.fetch_shared().unwrap(), &snapshot));
        first
            .shared
            .watches
            .lock()
            .unwrap()
            .entries
            .insert("/repo".into(), WatchState::default());
        assert!(second.shared.watches.lock().unwrap().entries.is_empty());
        let other = Socket::new(krill_proto::daemon::Paths {
            socket: "/unused/other-sidebar.sock".into(),
            ..paths
        });
        assert!(!Arc::ptr_eq(&first.shared.snapshot, &other.shared.snapshot));
    }

    #[test]
    fn remote_snapshot_receives_prompt_tail_and_old_daemons_remain_supported() {
        for include_prompts in [false, true] {
            let (mut client, mut server) = UnixStream::pair().unwrap();
            let worker = std::thread::spawn(move || {
                let mut history = krill_proto::git::SessionPromptHistory::default();
                history.record_turn("Request entered on remote host", 1);
                for expected in [
                    Request::List,
                    Request::States,
                    Request::Sidebar,
                    Request::SessionAccounts,
                ] {
                    let (kind, bytes) = krill_proto::ipc::read_frame(&mut server).unwrap().unwrap();
                    let request = Request::decode(kind, &bytes).unwrap();
                    assert_eq!(request, expected);
                    let reply = match request {
                        Request::List => Reply::Sessions(vec![krill_proto::control::Info {
                            session: krill_proto::SessionId(7),
                            pid: 0,
                            status: None,
                        }]),
                        Request::States => Reply::States(vec![]),
                        Request::Sidebar => Reply::Sidebar(krill_proto::control::SidebarData {
                            prompt_histories: if include_prompts {
                                vec![
                                    (krill_proto::SessionId(7), history.clone()),
                                    (krill_proto::SessionId(99), history.clone()),
                                ]
                            } else {
                                vec![]
                            },
                            ..Default::default()
                        }),
                        Request::SessionAccounts => Reply::SessionAccounts(vec![]),
                        _ => unreachable!(),
                    };
                    server.write_all(&reply.encode().unwrap()).unwrap();
                }
            });
            let (snapshot, _, histories, closed) =
                fetch_from(&mut client, &BTreeMap::new(), false).unwrap();
            worker.join().unwrap();
            assert_eq!(snapshot.sessions.len(), 1);
            assert!(closed.is_empty());
            assert_eq!(histories.len(), usize::from(include_prompts));
            if include_prompts {
                assert_eq!(histories[&krill_proto::SessionId(7)].total_turns, 1);
            }
        }
    }

    #[test]
    fn agent_exit_on_a_live_pty_is_a_plain_terminal() {
        use krill_proto::SessionId;
        use krill_proto::control::{AgentStatus, Info, SessionAccount, SessionStatus, Source};
        let (mut client, mut server) = UnixStream::pair().unwrap();
        let worker = std::thread::spawn(move || {
            let ended = AgentStatus {
                state: AgentState::Exited,
                source: Some(Source::Process),
                agent: "claude".into(),
                title: Some("~/repo".into()),
                ..AgentStatus::UNKNOWN
            };
            let replies = [
                Reply::Sessions(vec![
                    Info {
                        session: SessionId(7),
                        pid: 1,
                        status: None,
                    },
                    Info {
                        session: SessionId(8),
                        pid: 2,
                        status: Some(0),
                    },
                ]),
                Reply::States(vec![
                    SessionStatus {
                        session: SessionId(7),
                        status: ended.clone(),
                    },
                    SessionStatus {
                        session: SessionId(8),
                        status: ended,
                    },
                ]),
                Reply::Sidebar(krill_proto::control::SidebarData::default()),
                Reply::SessionAccounts(vec![SessionAccount {
                    session: SessionId(7),
                    account_id: "claude-work".into(),
                    label: "work".into(),
                }]),
            ];
            for reply in replies {
                krill_proto::ipc::read_frame(&mut server).unwrap().unwrap();
                server.write_all(&reply.encode().unwrap()).unwrap();
            }
        });
        let (snapshot, ..) = fetch_from(&mut client, &BTreeMap::new(), false).unwrap();
        worker.join().unwrap();
        let shell = &snapshot.sessions[0];
        assert!(!shell.is_exited(), "{shell:?}");
        assert!(shell.agent_ended(), "{shell:?}");
        assert_eq!(shell.status.state, AgentState::Unknown);
        assert_eq!(shell.status.agent, "");
        assert_eq!(shell.status.title.as_deref(), Some("~/repo"));
        assert_eq!(shell.account, None);
        let closed = &snapshot.sessions[1];
        assert!(closed.is_exited(), "{closed:?}");
        assert!(!closed.agent_ended(), "{closed:?}");
    }

    #[test]
    fn worktree_refs_source_roundtrips_through_real_registry() {
        use krill_proto::ipc::{self, ServerHello};
        use std::os::unix::net::UnixListener;
        let dir = PathBuf::from("/tmp").join(format!("krill-source-refs-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        let repo = dir.join("레포");
        fs::create_dir_all(&repo).unwrap();
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec!["commit", "-q", "--allow-empty", "-m", "init"],
            vec!["branch", "한글-브랜치"],
            vec!["tag", "v1"],
            vec!["update-ref", "refs/remotes/upstream/release", "HEAD"],
        ] {
            let output = std::process::Command::new("git")
                .args([
                    "-c",
                    "user.name=test",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "tag.gpgSign=false",
                    "-c",
                    "commit.gpgSign=false",
                    "-c",
                    "core.hooksPath=/dev/null",
                ])
                .args(args)
                .current_dir(&repo)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
        }
        for (supported, remote) in [(true, false), (false, false), (true, true), (false, true)] {
            let path = dir.join(format!("{supported}-{remote}.sock"));
            let listener = UnixListener::bind(&path).unwrap();
            let thread = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(10)))
                    .unwrap();
                let hello = ServerHello {
                    proto_min: ipc::PROTO_MIN,
                    proto_max: ipc::PROTO_MAX,
                    features: if supported {
                        ipc::FEATURES
                    } else {
                        ipc::FEATURES & !krill_proto::control::FEAT_WORKTREE_REFS
                    },
                    build: "test".into(),
                    instance_id: 1,
                };
                if supported {
                    krilld::registry::Registry::new(None, None)
                        .serve(stream, &hello)
                        .unwrap();
                } else {
                    stream.write_all(&hello.encode().unwrap()).unwrap();
                    // The forwarded transport sends ClientHello before Source checks its required bits.
                    if remote {
                        let (kind, body) = ipc::read_frame(&mut stream).unwrap().unwrap();
                        ipc::ClientHello::decode(kind, &body).unwrap();
                    }
                    // N-1: the new request is never sent, and there is no local Git fallback here.
                    assert!(ipc::read_frame(&mut stream).unwrap().is_none());
                }
            });
            let target = if remote {
                HostTarget::remote("remote-test", path)
            } else {
                HostTarget::local(krill_proto::daemon::Paths {
                    socket: path,
                    holder: "/unused/holder".into(),
                    krilld: "/unused/daemon".into(),
                })
            };
            let source: Arc<dyn Source> = Arc::new(Socket::new(target));
            let result = source.worktree_refs(&repo);
            if supported {
                assert_eq!(
                    result.unwrap(),
                    ["main", "upstream/release", "v1", "한글-브랜치"]
                );
            } else {
                assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Unsupported);
            }
            thread.join().unwrap();
        }
        fs::remove_dir_all(dir).unwrap();
    }

    const FIXTURE: &str = r#"[
        {"kind":"background","id":"a1","sessionId":"s-a1","name":"build","cwd":"/repo/a","pid":11,"startedAt":1000,"state":"working","status":"busy","waitingFor":""},
        {"kind":"background","id":"b2","sessionId":"s-b2","name":"review","cwd":"/repo/b","pid":12,"startedAt":1001,"state":"","status":"idle","waitingFor":""},
        {"kind":"background","id":"c3","sessionId":"s-c3","name":"blocked","cwd":"/repo/c","pid":13,"startedAt":1002,"state":"blocked","status":"busy","waitingFor":"permission prompt"},
        {"kind":"background","id":"d4","sessionId":"s-d4","name":"weird","cwd":"/repo/d","pid":14,"startedAt":1003,"state":"mystery","status":"odd","waitingFor":""},
        {"kind":"background","id":"e5","sessionId":"s-e5","name":"nocwd","cwd":"","pid":15,"startedAt":1004,"state":"working","status":"busy","waitingFor":""},
        {"kind":"interactive","id":"f6","sessionId":"s-f6","name":"fg","cwd":"/repo/f","pid":16,"startedAt":1005,"state":"working","status":"busy","waitingFor":""},
        {"kind":"background","name":"noid","cwd":"/repo/g","state":"working","status":"busy"}
    ]"#;

    #[test]
    fn windows_verbatim_prefix_is_dropped_only_for_drives_and_shares() {
        assert_eq!(strip_verbatim(br"\\?\C:\Users\x".to_vec()), br"C:\Users\x");
        assert_eq!(
            strip_verbatim(br"\\?\UNC\srv\share\x".to_vec()),
            br"\\srv\share\x"
        );
        assert_eq!(
            strip_verbatim(br"\\?\Volume{1}\x".to_vec()),
            br"\\?\Volume{1}\x"
        );
        assert_eq!(strip_verbatim(b"/repo".to_vec()), b"/repo");
    }

    #[test]
    fn states_from_json_maps_cli_stdout_and_skips_unusable_rows() {
        let states = states_from_json(FIXTURE);
        let state = |cwd: &str| states.get(Path::new(cwd)).map(|hit| hit.state);
        assert_eq!(state("/repo/a"), Some(AgentState::Working));
        // 백그라운드 idle은 턴 종료 후이므로 Done이다.
        assert_eq!(state("/repo/b"), Some(AgentState::Done));
        assert_eq!(state("/repo/c"), Some(AgentState::Blocked));
        assert_eq!(state("/repo/d"), Some(AgentState::Unknown));
        // AS-08: pid도 함께 들고 온다.
        assert_eq!(
            states.get(Path::new("/repo/a")).and_then(|hit| hit.pid),
            Some(11)
        );
        assert_eq!(states.len(), 4, "{states:?}");
        assert!(states_from_json("not json").is_empty());
        assert!(states_from_json("{}").is_empty());
    }

    /// 원격 폴링은 호스트 전용 스레드에서 돈다. 응답이 늦어도 호출자(공유 실행기 스레드)는 바로 돌아오고,
    /// 숨김 정리도 진행 중인 폴링이 쥔 연결 뮤텍스를 기다리지 않는다.
    #[test]
    fn slow_host_does_not_hold_caller_thread() -> io::Result<()> {
        use std::os::unix::net::UnixListener;
        let dir = std::env::temp_dir().join(format!("mk-sidebar-host-{}", std::process::id()));
        fs::create_dir_all(&dir)?;
        let path = dir.join("d.sock");
        fs::remove_file(&path).ok();
        let listener = UnixListener::bind(&path)?;
        let (release, released) = mpsc::channel::<()>();
        // 연결은 받되 Hello를 보내지 않고 붙잡아 둔다(느린 ssh·응답 없는 원격 호스트 흉내).
        let server = std::thread::spawn(move || {
            let held = listener.accept();
            released.recv().ok();
            drop(held);
        });
        let socket = Socket::threaded(krill_proto::daemon::Paths {
            socket: path,
            holder: PathBuf::new(),
            krilld: PathBuf::new(),
        });
        let started = Instant::now();
        let polled = socket.poll_snapshot();
        socket.set_visible(false);
        // 고치기 전에는 두 호출 모두 호출 스레드에서 읽기 상한(5초)까지 막혔다.
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        release.send(()).ok();
        let result = tokio::runtime::Builder::new_current_thread()
            .build()?
            .block_on(polled);
        assert!(result.is_err());
        socket.settle();
        assert!(socket.shared.conn.lock().is_ok_and(|conn| conn.is_none()));
        server.join().ok();
        fs::remove_dir_all(&dir).ok();
        Ok(())
    }

    /// 외부 상태 읽기 전체 경로(주입 JSON·가짜 CLI 실행·TTL 캐시·fail-open)를 검증한다.
    /// 환경변수를 만지지 않아 병렬 실행에 안전하다.
    #[test]
    fn external_cli_wiring_prefers_injected_json_and_caches_cli_results() -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt as _;
        let missing = Path::new("/nonexistent/mk-test-claude");
        // 1) 주입 JSON이 최우선이다(CLI를 실행하지 않는다).
        let mut cache = ExternalCache::default();
        assert_eq!(cache.get_with(Some(FIXTURE), missing).len(), 4);

        // 2) TTL 안에는 CLI를 다시 실행하지 않고 캐시를 돌려준다.
        assert_eq!(cache.get_with(None, missing).len(), 4);

        // 3) 바이너리가 없으면 빈 목록으로 fail-open한다.
        assert!(read_cli_states_with(missing).is_empty());

        // 4) 가짜 `claude` 스크립트로 실행·bounded 읽기·파싱 전체 경로를 검증한다.
        let dir = std::env::temp_dir().join(format!("mk-external-{}", std::process::id()));
        fs::create_dir_all(&dir)?;
        let script = dir.join("claude");
        let mut body = "#!/bin/sh\nprintf '%s' '".to_owned();
        body.push_str(FIXTURE);
        body.push_str("'\n");
        fs::write(&script, body)?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
        let states = read_cli_states_with(&script);
        assert_eq!(states.len(), 4, "{states:?}");
        assert_eq!(
            states
                .get(Path::new("/repo/a"))
                .map(|hit| (hit.state, hit.pid)),
            Some((AgentState::Working, Some(11)))
        );
        fs::remove_dir_all(&dir).ok();
        Ok(())
    }
    #[test]
    fn replaced_registration_does_not_reuse_previous_identity_from_shared_cache() {
        use krill_hosts::RemoteConnector;
        let target = |key| {
            HostTarget::remote_with_connector(
                "iroh:replaced",
                "/unused/replaced-identity.sock".into(),
                RemoteConnector::new(|| Err(io::ErrorKind::NotConnected.into()), |_, _| {})
                    .with_lifetime(key, || true),
            )
        };
        let old = Socket::new(target(Arc::new(())));
        let new = Socket::new(target(Arc::new(())));
        assert!(Arc::ptr_eq(&old.shared.snapshot, &new.shared.snapshot));
        *old.shared.snapshot.lock().unwrap() = Some(CachedSnapshot {
            at: Instant::now(),
            epoch: old.shared.target.transport_epoch(),
            sidebar_revision: 0,
            dirs: BTreeMap::new(),
            raw_trees: BTreeMap::new(),
            branches: BTreeMap::new(),
            raw_histories: Vec::new(),
            raw_closed: krill_proto::control::ClosedSessionRanges::default(),
            observed: IdentifiedSnapshot {
                snapshot: Arc::new(Snapshot::default()),
                daemon_identity: Some(krill_proto::ipc::DaemonIdentity([1; 16])),
                machine_identity: Some(krill_proto::ipc::MachineIdentity([8; 16])),
            },
            histories: BTreeMap::new(),
            closed: krill_proto::control::ClosedSessionRanges::default(),
            target: old.shared.target.clone(),
        });
        assert!(
            new.fetch_identified().is_err(),
            "a new registration must handshake before reporting an identity"
        );
    }
    #[test]
    fn metadata_reconnect_cannot_change_the_identity_of_a_cached_snapshot() {
        use krill_proto::ipc::{self as wire, DaemonIdentity, ServerHello};
        use std::os::unix::net::UnixListener;
        let root = PathBuf::from(format!("/tmp/krill-di-meta-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("daemon.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let worker = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let hello = ServerHello {
                proto_min: wire::PROTO_MIN,
                proto_max: wire::PROTO_MAX,
                features: wire::FEATURES,
                build: "fixture".into(),
                instance_id: 1,
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            stream
                .write_all(&hello.encode_with_identity(DaemonIdentity([2; 16])).unwrap())
                .unwrap();
            wire::read_frame(&mut stream).unwrap().unwrap();
            let (kind, body) = wire::read_frame(&mut stream).unwrap().unwrap();
            assert!(matches!(
                Request::decode(kind, &body).unwrap(),
                Request::GitWatch(_)
            ));
            stream
                .write_all(
                    &Reply::GitWatch(GitWatchReply::Unchanged { pending: false })
                        .encode()
                        .unwrap(),
                )
                .unwrap();
        });
        let socket = Socket::new(HostTarget::remote("metadata", path));
        *socket.shared.snapshot.lock().unwrap() = Some(CachedSnapshot {
            at: Instant::now(),
            epoch: socket.shared.target.transport_epoch(),
            sidebar_revision: 0,
            dirs: BTreeMap::new(),
            raw_trees: BTreeMap::new(),
            branches: BTreeMap::new(),
            raw_histories: Vec::new(),
            raw_closed: krill_proto::control::ClosedSessionRanges::default(),
            observed: IdentifiedSnapshot {
                snapshot: Arc::new(Snapshot {
                    trees: BTreeMap::from([("/repo".into(), vec!["/repo".into()])]),
                    ..Snapshot::default()
                }),
                daemon_identity: Some(DaemonIdentity([1; 16])),
                machine_identity: Some(krill_proto::ipc::MachineIdentity([8; 16])),
            },
            histories: BTreeMap::new(),
            closed: krill_proto::control::ClosedSessionRanges::default(),
            target: socket.shared.target.clone(),
        });
        let polled = socket.shared.poll().unwrap();
        assert_eq!(
            polled.observed.machine_identity,
            Some(krill_proto::ipc::MachineIdentity([8; 16]))
        );
        assert_eq!(
            polled.observed.daemon_identity,
            Some(DaemonIdentity([1; 16]))
        );
        assert_eq!(
            socket
                .shared
                .conn
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .daemon_identity,
            Some(DaemonIdentity([2; 16]))
        );
        worker.join().unwrap();
        drop(socket);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cached_conn_discards_stream_and_fences_outcome_on_epoch_advance() {
        use krill_hosts::RemoteConnector;
        use krill_proto::ipc::{self as wire, ServerHello};
        use std::os::unix::net::UnixListener;
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

        let root = std::env::temp_dir().join(format!("krill-sb-epoch-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        fs::create_dir_all(&root).unwrap();
        let sock1 = root.join("t1.sock");
        let sock2 = root.join("t2.sock");
        let l1 = UnixListener::bind(&sock1).unwrap();
        let l2 = UnixListener::bind(&sock2).unwrap();

        let keep_open = Arc::new(AtomicBool::new(true));
        let spawn_echo = |listener: UnixListener, reply: u8, hold: Arc<AtomicBool>| {
            std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let hello = ServerHello {
                    proto_min: wire::PROTO_MIN,
                    proto_max: wire::PROTO_MAX,
                    features: wire::FEATURES,
                    build: "fixture".into(),
                    instance_id: 1,
                };
                stream.write_all(&hello.encode().unwrap()).unwrap();
                wire::read_frame(&mut stream).unwrap().unwrap();
                let mut buf = [0u8; 1];
                stream.read_exact(&mut buf).unwrap();
                stream.write_all(&[reply]).unwrap();
                let deadline = Instant::now() + Duration::from_secs(2);
                while hold.load(Ordering::Acquire) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(10));
                }
            })
        };
        let t1 = spawn_echo(l1, b'1', Arc::clone(&keep_open));
        let t2 = spawn_echo(l2, b'2', Arc::clone(&keep_open));

        let epoch = Arc::new(AtomicU64::new(0));
        let outcomes: Arc<Mutex<Vec<(u64, bool)>>> = Arc::new(Mutex::new(Vec::new()));
        let ensure_epoch = Arc::clone(&epoch);
        let p1 = sock1.clone();
        let p2 = sock2.clone();
        let read_epoch = Arc::clone(&epoch);
        let rec_outcomes = Arc::clone(&outcomes);
        let target = HostTarget::remote_with_connector(
            "studio",
            sock1,
            RemoteConnector::new(
                move || {
                    Ok(if ensure_epoch.load(Ordering::Acquire) == 0 {
                        p1.clone()
                    } else {
                        p2.clone()
                    })
                },
                |_, _| {},
            )
            .with_transport_epoch(move || read_epoch.load(Ordering::Acquire))
            .with_epoch_outcome(move |ep, ok, _| {
                rec_outcomes.lock().unwrap().push((ep, ok));
            }),
        );

        let socket = Socket::new(target);
        let first = socket
            .shared
            .with_conn(FEAT_CONTROL, Duration::from_secs(2), |stream| {
                stream.write_all(b"a")?;
                let mut out = [0u8; 1];
                stream.read_exact(&mut out)?;
                Ok(out[0])
            })
            .unwrap();
        assert_eq!(first, b'1');

        // Advance transport_epoch while t1 is still open; with_conn must discard cached t1 and dial t2.
        epoch.store(1, Ordering::Release);
        let epoch_mid = Arc::clone(&epoch);
        let second = socket
            .shared
            .with_conn(FEAT_CONTROL, Duration::from_secs(2), |stream| {
                stream.write_all(b"b")?;
                let mut out = [0u8; 1];
                stream.read_exact(&mut out)?;
                // Advance epoch mid-request: outcome must still be fenced to epoch 1 and cached stream dropped.
                epoch_mid.store(2, Ordering::Release);
                Ok(out[0])
            })
            .unwrap();
        assert_eq!(second, b'2');
        assert_eq!(*outcomes.lock().unwrap(), vec![(0, true), (1, true)]);
        assert!(
            socket.shared.conn.lock().unwrap().is_none(),
            "stream whose epoch advanced mid-request must be evicted"
        );

        keep_open.store(false, Ordering::Release);
        t1.join().unwrap();
        t2.join().unwrap();
        drop(socket);
        fs::remove_dir_all(&root).ok();
    }

    struct FakeSnapshotStream {
        writes: Vec<Vec<u8>>,
        replies: std::collections::VecDeque<Vec<u8>>,
        current: Option<(Vec<u8>, usize)>,
        reply_frames_read: usize,
        eof_reads: usize,
        writes_before_first_read: Option<usize>,
    }

    impl FakeSnapshotStream {
        fn new(replies: Vec<Reply>) -> Self {
            Self {
                writes: Vec::new(),
                replies: replies
                    .into_iter()
                    .map(|reply| reply.encode().unwrap())
                    .collect(),
                current: None,
                reply_frames_read: 0,
                eof_reads: 0,
                writes_before_first_read: None,
            }
        }

        fn decoded_requests(&self) -> Vec<Request> {
            let mut combined = Vec::new();
            for chunk in &self.writes {
                combined.extend_from_slice(chunk);
            }
            let mut cursor = io::Cursor::new(combined);
            let mut out = Vec::new();
            while let Some((kind, body)) = krill_proto::ipc::read_frame(&mut cursor).unwrap() {
                out.push(Request::decode(kind, &body).unwrap());
            }
            out
        }
    }

    impl io::Write for FakeSnapshotStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.writes.push(buf.to_vec());
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl io::Read for FakeSnapshotStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.writes_before_first_read.is_none() {
                self.writes_before_first_read = Some(self.writes.len());
            }
            if self.current.is_none() {
                if let Some(next) = self.replies.pop_front() {
                    self.reply_frames_read += 1;
                    self.current = Some((next, 0));
                } else {
                    self.eof_reads += 1;
                    return Ok(0);
                }
            }
            let Some((frame, offset)) = self.current.as_mut() else {
                return Ok(0);
            };
            let remaining = &frame[*offset..];
            let n = remaining.len().min(buf.len());
            buf[..n].copy_from_slice(&remaining[..n]);
            *offset += n;
            if *offset >= frame.len() {
                self.current = None;
            }
            Ok(n)
        }
    }

    fn base_snapshot_replies() -> [Reply; 3] {
        use krill_proto::SessionId;
        use krill_proto::control::{AgentStatus, Info, SessionStatus, SidebarData};
        [
            Reply::Sessions(vec![Info {
                session: SessionId(7),
                pid: 42,
                status: None,
            }]),
            Reply::States(vec![SessionStatus {
                session: SessionId(7),
                status: AgentStatus {
                    state: AgentState::Working,
                    agent: "claude".into(),
                    ..AgentStatus::UNKNOWN
                },
            }]),
            Reply::Sidebar(SidebarData::default()),
        ]
    }

    #[test]
    fn pipelined_snapshot_writes_four_requests_once_and_reads_four_replies() {
        use krill_proto::SessionId;
        use krill_proto::control::SessionAccount;

        let [sessions, states, sidebar] = base_snapshot_replies();
        let expected_account = SessionAccount {
            session: SessionId(7),
            account_id: "claude-work".into(),
            label: "Work Max".into(),
        };
        let mut stream = FakeSnapshotStream::new(vec![
            sessions,
            states,
            sidebar,
            Reply::SessionAccounts(vec![expected_account.clone()]),
        ]);
        let ((snapshot, ..), stream_aligned) =
            fetch_from_tracked(&mut stream, &BTreeMap::new(), false).unwrap();

        assert_eq!(
            stream.writes.len(),
            1,
            "all 4 requests must be sent in a single write"
        );
        assert_eq!(
            stream.writes_before_first_read,
            Some(1),
            "pipelined write must complete before the first reply read"
        );
        assert_eq!(
            stream.decoded_requests(),
            vec![
                Request::List,
                Request::States,
                Request::Sidebar,
                Request::SessionAccounts,
            ]
        );
        assert_eq!(stream.reply_frames_read, 4);
        assert!(stream.replies.is_empty());
        assert!(stream.current.is_none());
        assert!(stream_aligned);
        assert_eq!(snapshot.sessions.len(), 1);
        assert_eq!(snapshot.sessions[0].id, SessionId(7));
        assert_eq!(snapshot.sessions[0].account, Some(expected_account));
    }

    #[test]
    fn pipelined_snapshot_tolerates_legacy_session_accounts_failures_and_eof() {
        use krill_proto::control::Failure;

        for fourth in [
            Some(Reply::Failed(Failure::BadRequest)),
            Some(Reply::Failed(Failure::Denied)),
            None,
        ] {
            let [sessions, states, sidebar] = base_snapshot_replies();
            let mut replies = vec![sessions, states, sidebar];
            let expect_aligned = fourth.is_some();
            if let Some(reply) = fourth {
                replies.push(reply);
            }
            let mut stream = FakeSnapshotStream::new(replies);
            let ((snapshot, ..), stream_aligned) =
                fetch_from_tracked(&mut stream, &BTreeMap::new(), false).unwrap();

            assert_eq!(stream.writes.len(), 1);
            assert_eq!(
                stream.decoded_requests(),
                vec![
                    Request::List,
                    Request::States,
                    Request::Sidebar,
                    Request::SessionAccounts,
                ]
            );
            assert_eq!(stream_aligned, expect_aligned);
            if expect_aligned {
                assert_eq!(stream.reply_frames_read, 4);
                assert_eq!(stream.eof_reads, 0);
            } else {
                assert_eq!(stream.reply_frames_read, 3);
                assert_eq!(stream.eof_reads, 1);
            }
            assert_eq!(snapshot.sessions.len(), 1);
            assert_eq!(snapshot.sessions[0].account, None);
        }
    }

    #[test]
    fn pipelined_snapshot_rejects_errors_in_first_three_replies_and_drops_conn() {
        use krill_proto::control::Failure;
        use krill_proto::ipc::{self as wire, ServerHello};
        use std::os::unix::net::UnixListener;

        let [s, st, sb] = base_snapshot_replies();
        let error_cases: [(Vec<Reply>, io::ErrorKind, usize); 7] = [
            (
                vec![Reply::Failed(Failure::BadRequest)],
                io::ErrorKind::InvalidData,
                1,
            ),
            (vec![Reply::States(vec![])], io::ErrorKind::InvalidData, 1),
            (vec![], io::ErrorKind::UnexpectedEof, 0),
            (
                vec![s.clone(), Reply::Failed(Failure::Denied)],
                io::ErrorKind::InvalidData,
                2,
            ),
            (vec![s.clone()], io::ErrorKind::UnexpectedEof, 1),
            (
                vec![s.clone(), st.clone(), Reply::Failed(Failure::BadRequest)],
                io::ErrorKind::InvalidData,
                3,
            ),
            (vec![s, st], io::ErrorKind::UnexpectedEof, 2),
        ];
        for (replies, expected_kind, expected_frames) in error_cases {
            let mut stream = FakeSnapshotStream::new(replies);
            let err = fetch_from_tracked(&mut stream, &BTreeMap::new(), false).unwrap_err();
            assert_eq!(err.kind(), expected_kind);
            assert_eq!(stream.writes.len(), 1);
            assert_eq!(stream.reply_frames_read, expected_frames);
        }
        let _ = sb;

        // Real socket check: error in first 3 replies fails and drops the cached connection;
        // EOF on the 4th reply succeeds with empty accounts and also drops the dead stream.
        let root = std::env::temp_dir().join(format!("krill-sb-pipe-drop-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        fs::create_dir_all(&root).unwrap();
        for (name, fail_second) in [("fail-second", true), ("eof-fourth", false)] {
            let path = root.join(format!("{name}.sock"));
            let listener = UnixListener::bind(&path).unwrap();
            let worker = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let hello = ServerHello {
                    proto_min: wire::PROTO_MIN,
                    proto_max: wire::PROTO_MAX,
                    features: wire::FEATURES,
                    build: "fixture".into(),
                    instance_id: 1,
                };
                stream.write_all(&hello.encode().unwrap()).unwrap();
                wire::read_frame(&mut stream).unwrap().unwrap();
                for expected in [
                    Request::List,
                    Request::States,
                    Request::SidebarSince { since: 0 },
                    Request::SessionAccounts,
                ] {
                    let (kind, body) = wire::read_frame(&mut stream).unwrap().unwrap();
                    assert_eq!(Request::decode(kind, &body).unwrap(), expected);
                }
                let [s, st, sb] = base_snapshot_replies();
                if fail_second {
                    stream.write_all(&s.encode().unwrap()).unwrap();
                    stream
                        .write_all(&Reply::Failed(Failure::BadRequest).encode().unwrap())
                        .unwrap();
                } else {
                    for reply in [s, st, sb] {
                        stream.write_all(&reply.encode().unwrap()).unwrap();
                    }
                    // Close before sending 4th reply to simulate legacy daemon EOF.
                }
            });
            let socket = Socket::new(HostTarget::remote(format!("pipe-{name}"), path));
            let res = socket.fetch_identified();
            if fail_second {
                assert!(res.is_err());
            } else {
                let observed = res.unwrap();
                assert_eq!(observed.snapshot.sessions.len(), 1);
                assert_eq!(observed.snapshot.sessions[0].account, None);
            }
            assert!(
                socket.shared.conn.lock().unwrap().is_none(),
                "{name}: cached connection must be discarded"
            );
            worker.join().unwrap();
        }
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn watch_cache_poll_batch_pipelines_eight_worktrees_into_single_write() {
        use krill_proto::git::{ChangedFile, Changes, Numstat};
        use std::io::Cursor;

        struct CountingWatchStream {
            writes: Vec<Vec<u8>>,
            read: Cursor<Vec<u8>>,
            timeouts_set: Vec<Duration>,
        }

        impl io::Write for CountingWatchStream {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.writes.push(buf.to_vec());
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        impl io::Read for CountingWatchStream {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.read.read(buf)
            }
        }

        let mut trees = BTreeMap::new();
        let paths: Vec<PathBuf> = (0..MAX_WATCHES)
            .map(|i| PathBuf::from(format!("/repo/wt-{i}")))
            .collect();
        trees.insert(PathBuf::from("/repo"), paths.clone());

        let mut encoded_replies = Vec::new();
        for i in 0..MAX_WATCHES {
            let mut status = Changes::default();
            for f in 0..=i {
                status.files.push(ChangedFile {
                    path: format!("f{f}.rs").into_bytes(),
                    old_path: None,
                    status: *b"M ",
                    staged: Some(Numstat {
                        added: Some(1),
                        deleted: Some(0),
                    }),
                    unstaged: None,
                });
            }
            let reply = Reply::GitWatch(GitWatchReply::Changed {
                generation: u64::try_from(i + 1).unwrap(),
                changes: status,
            });
            encoded_replies.extend_from_slice(&reply.encode().unwrap());
        }

        let mut stream = CountingWatchStream {
            writes: Vec::new(),
            read: Cursor::new(encoded_replies),
            timeouts_set: Vec::new(),
        };
        let mut cache = WatchCache::default();
        let deadline = Instant::now() + REMOTE_GIT_WATCH_DEADLINE;
        let dirty = cache
            .poll_batch(&trees, |reqs| {
                watch_exchange_batch_io(
                    &mut stream,
                    reqs,
                    |s, d| {
                        s.timeouts_set.push(d);
                        Ok(())
                    },
                    Some(deadline),
                )
            })
            .expect("pipelined 8-worktree GitWatch batch must succeed");

        assert_eq!(
            stream.writes.len(),
            1,
            "all 8 GitWatch requests must be pipelined into 1 write_all (was 8 sequential RTTs)"
        );
        assert_eq!(stream.timeouts_set.len(), MAX_WATCHES);
        for (i, p) in paths.iter().enumerate() {
            assert_eq!(dirty.get(p), Some(&(i + 1)));
        }

        // Expired total deadline must abort immediately with TimedOut without blocking.
        let mut expired_stream = CountingWatchStream {
            writes: Vec::new(),
            read: Cursor::new(Vec::new()),
            timeouts_set: Vec::new(),
        };
        let expired = Instant::now()
            .checked_sub(Duration::from_millis(1))
            .unwrap();
        let err = cache
            .poll_batch(&trees, |reqs| {
                watch_exchange_batch_io(
                    &mut expired_stream,
                    reqs,
                    |s, d| {
                        s.timeouts_set.push(d);
                        Ok(())
                    },
                    Some(expired),
                )
            })
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn git_watch_timeout_on_one_repo_preserves_observed_snapshot_and_healthy_siblings() {
        use krill_proto::control::{Info, RepositoryTrees, SidebarData};
        use krill_proto::git::{ChangedFile, Changes};
        use krill_proto::ipc::{self as wire, ServerHello};
        use std::os::unix::net::UnixListener;
        use std::sync::atomic::{AtomicBool, Ordering};

        let root =
            std::env::temp_dir().join(format!("krill-sidebar-watch-iso-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        fs::create_dir_all(&root).unwrap();
        let sock_path = root.join("daemon.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let server_stop = Arc::clone(&stop);

        let slow_repo = PathBuf::from("/a-slow-repo");
        let fast_repo = PathBuf::from("/z-fast-repo");
        let slow_bytes = slow_repo.as_os_str().as_bytes().to_vec();
        let fast_bytes = fast_repo.as_os_str().as_bytes().to_vec();

        // Mock daemon: serves snapshot (both repos) fast, hangs on `/a-slow-repo` GitWatch,
        // and replies immediately with 2 dirty files for `/z-fast-repo`.
        let server = std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let mut conns = Vec::new();
            while !server_stop.load(Ordering::Acquire) {
                if let Ok((mut stream, _)) = listener.accept() {
                    let s_stop = Arc::clone(&server_stop);
                    let slow_b = slow_bytes.clone();
                    let fast_b = fast_bytes.clone();
                    conns.push(std::thread::spawn(move || {
                        stream.set_nonblocking(false).unwrap();
                        stream
                            .set_read_timeout(Some(Duration::from_secs(5)))
                            .unwrap();
                        let hello = ServerHello {
                            proto_min: wire::PROTO_MIN,
                            proto_max: wire::PROTO_MAX,
                            features: wire::FEATURES,
                            build: "fixture".into(),
                            instance_id: 1,
                        };
                        if stream.write_all(&hello.encode().unwrap()).is_err() {
                            return;
                        }
                        if wire::read_frame(&mut stream).ok().flatten().is_none() {
                            return;
                        }
                        while !s_stop.load(Ordering::Acquire) {
                            let Ok(Some((kind, body))) = wire::read_frame(&mut stream) else {
                                break;
                            };
                            let Ok(req) = Request::decode(kind, &body) else {
                                break;
                            };
                            match req {
                                Request::List => {
                                    if stream
                                        .write_all(
                                            &Reply::Sessions(vec![Info {
                                                session: krill_proto::SessionId(1),
                                                pid: 100,
                                                status: None,
                                            }])
                                            .encode()
                                            .unwrap(),
                                        )
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                                Request::States => {
                                    if stream
                                        .write_all(&Reply::States(vec![]).encode().unwrap())
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                                Request::Sidebar | Request::SidebarSince { .. } => {
                                    let data = SidebarData {
                                        repositories: vec![
                                            RepositoryTrees {
                                                repo: slow_b.clone(),
                                                worktrees: vec![slow_b.clone()],
                                            },
                                            RepositoryTrees {
                                                repo: fast_b.clone(),
                                                worktrees: vec![fast_b.clone()],
                                            },
                                        ],
                                        ..Default::default()
                                    };
                                    let reply = if matches!(req, Request::SidebarSince { .. }) {
                                        Reply::SidebarSince {
                                            revision: 1,
                                            data: Some(Box::new(data)),
                                        }
                                    } else {
                                        Reply::Sidebar(data)
                                    };
                                    if stream.write_all(&reply.encode().unwrap()).is_err() {
                                        break;
                                    }
                                }
                                Request::SessionAccounts => {
                                    if stream
                                        .write_all(
                                            &Reply::SessionAccounts(vec![]).encode().unwrap(),
                                        )
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                                Request::GitWatch(w) if w.repo == slow_b && w.visible => {
                                    // Stall past client per-reply timeout.
                                    while !s_stop.load(Ordering::Acquire) {
                                        std::thread::sleep(Duration::from_millis(20));
                                    }
                                    break;
                                }
                                Request::GitWatch(w) if w.repo == fast_b && w.visible => {
                                    let reply = if w.since >= 4 {
                                        GitWatchReply::Unchanged { pending: false }
                                    } else {
                                        GitWatchReply::Changed {
                                            generation: 4,
                                            changes: Changes {
                                                files: vec![
                                                    ChangedFile {
                                                        path: b"a.rs".to_vec(),
                                                        old_path: None,
                                                        status: *b" M",
                                                        staged: None,
                                                        unstaged: None,
                                                    },
                                                    ChangedFile {
                                                        path: b"b.rs".to_vec(),
                                                        old_path: None,
                                                        status: *b" M",
                                                        staged: None,
                                                        unstaged: None,
                                                    },
                                                ],
                                                limited: false,
                                            },
                                        }
                                    };
                                    if stream
                                        .write_all(&Reply::GitWatch(reply).encode().unwrap())
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                                Request::GitWatch(_) => {
                                    let frame =
                                        Reply::GitWatch(GitWatchReply::Hidden).encode().unwrap();
                                    if stream.write_all(&frame).is_err() {
                                        break;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }));
                } else {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            for c in conns {
                c.join().ok();
            }
        });

        let socket = Socket::new(HostTarget::remote("iso-test", sock_path));
        // Fetch snapshot first, then run try_dirty_with_timeouts with short timeouts so the test is fast.
        let (observed, fetched_live) = socket.shared.fetch_identified_with_source().unwrap();
        assert!(fetched_live);
        assert_eq!(observed.snapshot.trees.len(), 2);

        let dirty = socket
            .shared
            .try_dirty_with_timeouts(
                &observed.snapshot.trees,
                &BTreeSet::new(),
                false,
                Duration::from_millis(400),
                Duration::from_millis(80),
            )
            .expect("single-repo GitWatch timeout must not fail poll");
        assert_eq!(
            dirty.get(&fast_repo),
            Some(&2),
            "healthy sibling after slow repo must still receive its dirty count"
        );
        let states = socket.repo_load_states();
        assert!(
            matches!(states.get(&slow_repo), Some(RepoLoadState::TimedOut(_))),
            "slow repo must be marked TimedOut: {states:?}"
        );
        assert!(
            !states.contains_key(&fast_repo),
            "healthy sibling must remain Ready: {states:?}"
        );
        assert_eq!(
            socket.shared.watches.lock().unwrap().entries[&fast_repo].generation,
            4,
            "healthy sibling WatchCache generation must never be wiped"
        );

        // Expire slow repo backoff -> probation retry uses isolated `watch_conn`, leaving main `self.conn` intact!
        socket
            .shared
            .watches
            .lock()
            .unwrap()
            .entries
            .get_mut(&slow_repo)
            .unwrap()
            .backoff_until = Instant::now().checked_sub(Duration::from_secs(1));
        *socket.shared.last_remote_watch.lock().unwrap() = None;
        assert!(socket.shared.conn.lock().unwrap().is_some());
        let dirty2 = socket
            .shared
            .try_dirty_with_timeouts(
                &observed.snapshot.trees,
                &BTreeSet::new(),
                false,
                Duration::from_millis(300),
                Duration::from_millis(60),
            )
            .unwrap();
        assert_eq!(dirty2.get(&fast_repo), Some(&2));
        assert!(
            socket.shared.conn.lock().unwrap().is_some(),
            "probation timeout on slow repo must NOT drop main IPC stream `self.conn`"
        );
        assert_eq!(
            socket.shared.watches.lock().unwrap().entries[&fast_repo].generation,
            4,
            "healthy sibling generation remains intact across probation retry timeout"
        );

        stop.store(true, Ordering::Release);
        server.join().unwrap();
        drop(socket);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn watch_cache_supports_over_eight_worktrees_and_pages_beyond_window() {
        use krill_proto::git::{ChangedFile, Changes};

        // 20 worktrees across 2 repos (> old MAX_WATCHES=8 and > new MAX_WATCHES=16).
        let mut trees = BTreeMap::new();
        let mut all_paths = Vec::new();
        for r in 0..2 {
            let repo = PathBuf::from(format!("/repo-{r}"));
            let mut wts = Vec::new();
            for i in 0..10 {
                let wt = PathBuf::from(format!("/repo-{r}/wt-{i:02}"));
                wts.push(wt.clone());
                all_paths.push(wt);
            }
            trees.insert(repo, wts);
        }
        // Mark the last worktree (index 19) as having an active session so it is prioritized on poll 1.
        let priority = BTreeSet::from([all_paths[19].clone()]);
        let mut cache = WatchCache::default();

        let run_round = |cache: &mut WatchCache,
                         now: Instant|
         -> (Vec<PathBuf>, Vec<PathBuf>, BTreeMap<PathBuf, usize>) {
            let plan = cache.plan_poll(&trees, &priority, now);
            let removed = plan.removed.clone();
            let polled: Vec<PathBuf> = plan.healthy.into_iter().chain(plan.probation).collect();
            let reqs = cache.build_requests(&plan.removed, &polled);
            let mut replies = Vec::with_capacity(reqs.len());
            for req in &reqs {
                if req.visible {
                    replies.push(GitWatchReply::Changed {
                        generation: 1,
                        changes: Changes {
                            files: vec![ChangedFile {
                                path: b"dirty.rs".to_vec(),
                                old_path: None,
                                status: *b" M",
                                staged: None,
                                unstaged: None,
                            }],
                            limited: false,
                        },
                    });
                } else {
                    replies.push(GitWatchReply::Hidden);
                }
            }
            let _ = cache.apply_partial_batch(
                plan.removed.len(),
                &polled,
                PartialBatchOutcome {
                    replies,
                    error: None,
                },
                now,
            );
            cache.recompute_repo_states(&trees);
            (removed, polled, cache.cached_dirty())
        };

        let t0 = Instant::now();
        let (removed1, polled1, first) = run_round(&mut cache, t0);
        assert!(removed1.is_empty());
        assert_eq!(first.len(), MAX_WATCHES);
        assert_eq!(
            first.get(&all_paths[19]),
            Some(&1),
            "active-session worktree past index 8 must be prioritized on the first poll"
        );
        assert_eq!(
            first.get(&all_paths[9]),
            Some(&1),
            "worktree at index 9 must not be dropped by old MAX_WATCHES=8 cap"
        );

        // Rapid 500ms polls inside PAGE_ROTATE_DWELL must keep page_cursor pinned with zero evictions.
        for step in [
            Duration::from_millis(500),
            Duration::from_secs(10),
            PAGE_ROTATE_DWELL.saturating_sub(Duration::from_secs(1)),
        ] {
            let (removed_dwell, polled_dwell, _) = run_round(&mut cache, t0 + step);
            assert!(
                removed_dwell.is_empty(),
                "500ms/dwell polls must not evict watches before PAGE_ROTATE_DWELL ({step:?})"
            );
            assert_eq!(
                polled_dwell, polled1,
                "page_cursor must stay pinned during dwell ({step:?})"
            );
        }

        // Once PAGE_ROTATE_DWELL elapses, rotation advances cleanly to cover remaining worktrees.
        let (_, _, second) = run_round(&mut cache, t0 + PAGE_ROTATE_DWELL);
        for wt in &all_paths {
            assert_eq!(
                second.get(wt),
                Some(&1),
                "paging must cover every worktree ({}) after dwell without silent drop",
                wt.display()
            );
        }
    }

    #[test]
    fn sidebar_since_reuses_unchanged_snapshot_and_falls_back_on_old_daemon() {
        use krill_proto::SessionId;
        use krill_proto::control::{
            AgentStatus, Failure, Info, RepositoryTrees, SessionDirectory, SessionStatus,
            SidebarData,
        };

        // 1) New daemon supporting SidebarSince: first poll returns full data, second returns data: None.
        let (mut client, mut server) = UnixStream::pair().unwrap();
        let worker = std::thread::spawn(move || {
            for round in 0..2 {
                let mut seen = Vec::new();
                for _ in 0..4 {
                    let (kind, bytes) = krill_proto::ipc::read_frame(&mut server).unwrap().unwrap();
                    seen.push(Request::decode(kind, &bytes).unwrap());
                }
                let expected_since = if round == 0 { 0 } else { 77 };
                assert_eq!(
                    seen,
                    vec![
                        Request::List,
                        Request::States,
                        Request::SidebarSince {
                            since: expected_since
                        },
                        Request::SessionAccounts,
                    ]
                );
                let state = if round == 0 {
                    AgentState::Working
                } else {
                    AgentState::Done
                };
                let sidebar_reply = if round == 0 {
                    Reply::SidebarSince {
                        revision: 77,
                        data: Some(Box::new(SidebarData {
                            sessions: vec![SessionDirectory {
                                session: SessionId(5),
                                cwd: b"/repo".to_vec(),
                            }],
                            repositories: vec![RepositoryTrees {
                                repo: b"/repo".to_vec(),
                                worktrees: vec![b"/repo".to_vec()],
                            }],
                            branches: vec![(b"/repo".to_vec(), "main".to_owned())],
                            prompt_histories: vec![],
                            closed_sessions: krill_proto::control::ClosedSessionRanges::default(),
                        })),
                    }
                } else {
                    Reply::SidebarSince {
                        revision: 77,
                        data: None,
                    }
                };
                for reply in [
                    Reply::Sessions(vec![Info {
                        session: SessionId(5),
                        pid: 100,
                        status: None,
                    }]),
                    Reply::States(vec![SessionStatus {
                        session: SessionId(5),
                        status: AgentStatus {
                            state,
                            ..AgentStatus::UNKNOWN
                        },
                    }]),
                    sidebar_reply,
                    Reply::SessionAccounts(vec![]),
                ] {
                    server.write_all(&reply.encode().unwrap()).unwrap();
                }
            }
        });
        let mut supported = true;
        let vf1 = fetch_from_versioned(&mut client, &BTreeMap::new(), false, None, &mut supported)
            .unwrap();
        let (snap1, branches1, _, _) = vf1.fetched;
        assert!(supported && vf1.stream_aligned);
        assert_eq!(vf1.revision, 77);
        assert_eq!(snap1.sessions[0].status.state, AgentState::Working);
        let reuse = SidebarReuse {
            revision: vf1.revision,
            epoch: 0,
            daemon_identity: None,
            machine_identity: None,
            trees: vf1.raw_trees,
            dirs: vf1.dirs,
            branches: branches1,
            raw_histories: vf1.raw_histories,
            raw_closed: vf1.raw_closed,
        };
        let vf2 = fetch_from_versioned(
            &mut client,
            &BTreeMap::new(),
            false,
            Some(&reuse),
            &mut supported,
        )
        .unwrap();
        let (snap2, branches2, _, _) = vf2.fetched;
        worker.join().unwrap();
        assert!(supported && vf2.stream_aligned);
        assert_eq!(vf2.revision, 77);
        assert_eq!(snap2.sessions[0].status.state, AgentState::Done);
        assert_eq!(snap2.sessions[0].worktree, Some(PathBuf::from("/repo")));
        assert_eq!(
            branches2.get(&PathBuf::from("/repo")).map(String::as_str),
            Some("main")
        );

        // 2) Old daemon returning BadRequest for SidebarSince: disables flag and falls back to Sidebar.
        let (mut client2, mut server2) = UnixStream::pair().unwrap();
        let worker2 = std::thread::spawn(move || {
            for _ in 0..4 {
                let (kind, bytes) = krill_proto::ipc::read_frame(&mut server2).unwrap().unwrap();
                let req = Request::decode(kind, &bytes).unwrap();
                let reply = match req {
                    Request::List => Reply::Sessions(vec![]),
                    Request::States => Reply::States(vec![]),
                    Request::SidebarSince { .. } => Reply::Failed(Failure::BadRequest),
                    Request::SessionAccounts => Reply::SessionAccounts(vec![]),
                    other => panic!("unexpected {other:?}"),
                };
                server2.write_all(&reply.encode().unwrap()).unwrap();
            }
            let (kind, bytes) = krill_proto::ipc::read_frame(&mut server2).unwrap().unwrap();
            assert_eq!(Request::decode(kind, &bytes).unwrap(), Request::Sidebar);
            server2
                .write_all(
                    &Reply::Sidebar(SidebarData {
                        repositories: vec![RepositoryTrees {
                            repo: b"/legacy".to_vec(),
                            worktrees: vec![b"/legacy".to_vec()],
                        }],
                        ..SidebarData::default()
                    })
                    .encode()
                    .unwrap(),
                )
                .unwrap();
        });
        let mut supported2 = true;
        let vf_legacy =
            fetch_from_versioned(&mut client2, &BTreeMap::new(), false, None, &mut supported2)
                .unwrap();
        worker2.join().unwrap();
        assert!(
            !supported2,
            "old daemon must disable SidebarSince on this connection"
        );
        assert!(vf_legacy.stream_aligned);
        assert_eq!(vf_legacy.revision, 0);
        assert!(
            vf_legacy
                .fetched
                .0
                .trees
                .contains_key(&PathBuf::from("/legacy"))
        );
    }

    #[test]
    fn sidebar_since_preserves_unfiltered_histories_and_closed_across_list_race() {
        use krill_proto::SessionId;
        use krill_proto::control::{
            ClosedSessionRanges, Info, RepositoryTrees, SessionDirectory, SessionStatus,
            SidebarData,
        };
        use krill_proto::git::SessionPromptHistory;

        let (mut client, mut server) = UnixStream::pair().unwrap();
        let worker = std::thread::spawn(move || {
            let mut prompt = SessionPromptHistory::default();
            prompt.record_turn("new session prompt", 2);
            let mut raw_closed = ClosedSessionRanges::default();
            raw_closed.insert(SessionId(1));

            for round in 0..2 {
                for _ in 0..4 {
                    let (kind, bytes) = krill_proto::ipc::read_frame(&mut server).unwrap().unwrap();
                    let req = Request::decode(kind, &bytes).unwrap();
                    if let Request::SidebarSince { since } = req {
                        assert_eq!(since, if round == 0 { 0 } else { 99 });
                    }
                }
                let list = if round == 0 {
                    // Race: session 2 is not in List yet, session 1 is still in List.
                    vec![Info {
                        session: SessionId(1),
                        pid: 100,
                        status: None,
                    }]
                } else {
                    // Next poll: session 2 appears, session 1 is gone.
                    vec![Info {
                        session: SessionId(2),
                        pid: 200,
                        status: None,
                    }]
                };
                let sidebar_reply = if round == 0 {
                    Reply::SidebarSince {
                        revision: 99,
                        data: Some(Box::new(SidebarData {
                            sessions: vec![
                                SessionDirectory {
                                    session: SessionId(1),
                                    cwd: b"/repo".to_vec(),
                                },
                                SessionDirectory {
                                    session: SessionId(2),
                                    cwd: b"/repo".to_vec(),
                                },
                            ],
                            repositories: vec![RepositoryTrees {
                                repo: b"/repo".to_vec(),
                                worktrees: vec![b"/repo".to_vec()],
                            }],
                            branches: vec![(b"/repo".to_vec(), "main".to_owned())],
                            prompt_histories: vec![(SessionId(2), prompt.clone())],
                            closed_sessions: raw_closed.clone(),
                        })),
                    }
                } else {
                    // Daemon reports unchanged revision 99.
                    Reply::SidebarSince {
                        revision: 99,
                        data: None,
                    }
                };
                for reply in [
                    Reply::Sessions(list),
                    Reply::States(vec![SessionStatus {
                        session: SessionId(if round == 0 { 1 } else { 2 }),
                        status: AgentStatus::UNKNOWN,
                    }]),
                    sidebar_reply,
                    Reply::SessionAccounts(vec![]),
                ] {
                    server.write_all(&reply.encode().unwrap()).unwrap();
                }
            }
        });

        let mut supported = true;
        let vf1 = fetch_from_versioned(&mut client, &BTreeMap::new(), false, None, &mut supported)
            .unwrap();
        // Filtered view for round 0 hides session 2's history and session 1's closed marker.
        assert!(!vf1.fetched.2.contains_key(&SessionId(2)));
        assert!(!vf1.fetched.3.contains(SessionId(1)));
        // Raw cache retains both for the next poll.
        assert!(vf1.raw_histories.iter().any(|(id, _)| *id == SessionId(2)));
        assert!(vf1.raw_closed.contains(SessionId(1)));

        let reuse = SidebarReuse {
            revision: vf1.revision,
            epoch: 0,
            daemon_identity: None,
            machine_identity: None,
            trees: vf1.raw_trees,
            dirs: vf1.dirs,
            branches: vf1.fetched.1,
            raw_histories: vf1.raw_histories,
            raw_closed: vf1.raw_closed,
        };
        let vf2 = fetch_from_versioned(
            &mut client,
            &BTreeMap::new(),
            false,
            Some(&reuse),
            &mut supported,
        )
        .unwrap();
        worker.join().unwrap();
        assert_eq!(vf2.revision, 99);
        assert!(
            vf2.fetched.2.contains_key(&SessionId(2)),
            "session 2 prompt history must be restored when revision is unchanged"
        );
        assert!(
            vf2.fetched.3.contains(SessionId(1)),
            "session 1 closed range must be restored when revision is unchanged"
        );
    }

    #[test]
    fn sidebar_since_base_cache_invalidated_when_daemon_identity_changes() {
        use krill_proto::SessionId;
        use krill_proto::control::{Info, RepositoryTrees, SessionDirectory, SidebarData};
        use krill_proto::ipc::{self as wire, DaemonIdentity, ServerHello};
        use std::os::unix::net::UnixListener;

        let root = PathBuf::from(format!("/tmp/krill-di-since-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        fs::create_dir_all(&root).unwrap();
        let path = root.join("daemon.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (since_tx, since_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let hello = ServerHello {
                proto_min: wire::PROTO_MIN,
                proto_max: wire::PROTO_MAX,
                features: wire::FEATURES,
                build: "fixture".into(),
                instance_id: 2,
            };
            // Different daemon identity than the cached snapshot below ([1; 16]).
            stream
                .write_all(&hello.encode_with_identity(DaemonIdentity([2; 16])).unwrap())
                .unwrap();
            let _ = wire::read_frame(&mut stream).unwrap().unwrap();
            for _ in 0..4 {
                let (kind, body) = wire::read_frame(&mut stream).unwrap().unwrap();
                if let Request::SidebarSince { since } = Request::decode(kind, &body).unwrap() {
                    since_tx.send(since).unwrap();
                }
            }
            for reply in [
                Reply::Sessions(vec![Info {
                    session: SessionId(1),
                    pid: 100,
                    status: None,
                }]),
                Reply::States(vec![]),
                Reply::SidebarSince {
                    revision: 5,
                    data: Some(Box::new(SidebarData {
                        sessions: vec![SessionDirectory {
                            session: SessionId(1),
                            cwd: b"/repo".to_vec(),
                        }],
                        repositories: vec![RepositoryTrees {
                            repo: b"/repo".to_vec(),
                            worktrees: vec![b"/repo".to_vec()],
                        }],
                        branches: vec![(b"/repo".to_vec(), "main".to_owned())],
                        ..SidebarData::default()
                    })),
                },
                Reply::SessionAccounts(vec![]),
            ] {
                stream.write_all(&reply.encode().unwrap()).unwrap();
            }
        });

        let socket = Socket::new(HostTarget::remote("di-since", path));
        *socket.shared.snapshot.lock().unwrap() = Some(CachedSnapshot {
            at: Instant::now()
                .checked_sub(Duration::from_secs(2))
                .unwrap_or_else(Instant::now),
            epoch: socket.shared.target.transport_epoch(),
            sidebar_revision: 55,
            dirs: BTreeMap::new(),
            raw_trees: BTreeMap::new(),
            branches: BTreeMap::new(),
            raw_histories: Vec::new(),
            raw_closed: krill_proto::control::ClosedSessionRanges::default(),
            observed: IdentifiedSnapshot {
                snapshot: Arc::new(Snapshot::default()),
                daemon_identity: Some(DaemonIdentity([1; 16])),
                machine_identity: None,
            },
            histories: BTreeMap::new(),
            closed: krill_proto::control::ClosedSessionRanges::default(),
            target: socket.shared.target.clone(),
        });
        let (observed, _) = socket.shared.fetch_identified_with_source().unwrap();
        worker.join().unwrap();
        assert_eq!(
            since_rx.recv().unwrap(),
            0,
            "mismatched daemon_identity must not reuse cached sidebar_revision"
        );
        assert_eq!(observed.daemon_identity, Some(DaemonIdentity([2; 16])));
        drop(socket);
        fs::remove_dir_all(&root).ok();
    }
}
