// Automation design reference: Orca (MIT, Copyright (c) 2026 Lovecast Inc.).
// Shared schedule/preset and automation control behavior; independently implemented for Krill.
//! MK-101 daemon-owned scheduling. A durable claim precedes holder spawn; uncertain
//! attempts are never automatically replayed. Catch-up is opt-in and only claims the latest due occurrence.

use krill_proto::os::ffi::OsStrExt as _;
use krill_proto::os::fs::OpenOptionsExt as _;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use krill_proto::control::CaptureFormat;
use krill_proto::schedule::{
    Cron, MAX_OUTPUT_BYTES, MAX_PRECHECK_TIMEOUT_SECS, MAX_RUNS, PREVIOUS_RUNS, RUN_NOW, RUNS,
    Schedule, ScheduleRun as Run, Schedules, WorkspaceMode, coalesce_runs, has_automation_schedule,
    load_runs, once_claimed_since, once_due_at, once_run_finished_since, record_run_started_at_ms,
    run_belongs_to_creation, take_run_now, tokenize_command_line, truncate_output,
};

pub mod triggers;
pub use triggers::{
    LoopbackWebhookServer, WEBHOOK_SECRETS_FILE, WebhookSecrets, compute_hmac_sha256_header,
    format_event_prompt, format_event_summary, handle_webhook_http, verify_webhook_auth,
};

use crate::child::{PipeReader, own_group, spawn};

use super::{Create, Failure, Peer, Program, Registry, Reply, Scope, lock};

/// Default execution timeout for schedule `precheck` shell commands.
#[cfg(not(test))]
pub const PRECHECK_TIMEOUT: Duration =
    Duration::from_secs(krill_proto::schedule::DEFAULT_PRECHECK_TIMEOUT_SECS);
#[cfg(test)]
pub const PRECHECK_TIMEOUT: Duration = Duration::from_millis(500);

/// Maximum wait for a newly spawned scheduled agent TUI to render its interactive composer.
#[cfg(not(test))]
const SCHEDULE_AGENT_READY_WAIT: Duration = Duration::from_secs(30);
#[cfg(test)]
const SCHEDULE_AGENT_READY_WAIT: Duration = Duration::from_secs(2);

const PRECHECK_STREAM_LIMIT: usize = MAX_OUTPUT_BYTES.saturating_add(64);

#[derive(Clone, PartialEq, Eq)]
struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    Some(FileStamp {
        modified: meta.modified().ok(),
        len: meta.len(),
    })
}

#[derive(Clone)]
struct CachedScheduleMeta {
    sched_stamp: Option<FileStamp>,
    runs_stamp: Option<FileStamp>,
    has_once: bool,
    earliest_once_due_ms: Option<u64>,
    polled_once_at_stamp: bool,
}

static SCHEDULE_FILE_CACHE: LazyLock<Mutex<HashMap<PathBuf, CachedScheduleMeta>>> =
    LazyLock::new(Mutex::default);

const MAX_SCHEDULE_FILE_CACHE: usize = 64;

fn summarize_schedules(loaded: &Schedules, now_ms: u64) -> (bool, Option<u64>) {
    let mut has_once = false;
    let mut earliest_once_due_ms: Option<u64> = None;
    let mut all_have_fixed_due = true;
    for entry in &loaded.schedule {
        if entry.once.is_some() {
            has_once = true;
            if entry.created_at_ms.is_some()
                && let Some(due) = once_due_at(entry, now_ms)
            {
                earliest_once_due_ms = Some(earliest_once_due_ms.map_or(due, |cur| cur.min(due)));
            } else {
                all_have_fixed_due = false;
            }
        }
    }
    (
        has_once,
        all_have_fixed_due.then_some(earliest_once_due_ms).flatten(),
    )
}

fn schedules_need_once_poll(dir: &Path, now_ms: u64) -> bool {
    let sched_stamp = file_stamp(&dir.join(krill_proto::schedule::FILE));
    let runs_stamp = file_stamp(&dir.join(RUNS));
    {
        let cache = lock(&SCHEDULE_FILE_CACHE);
        if let Some(entry) = cache.get(dir)
            && entry.sched_stamp == sched_stamp
            && entry.runs_stamp == runs_stamp
        {
            if !entry.has_once {
                return false;
            }
            if entry.polled_once_at_stamp
                && entry.earliest_once_due_ms.is_some_and(|due| now_ms < due)
            {
                return false;
            }
            return true;
        }
    }
    let Ok(loaded) = Schedules::load(dir) else {
        return false;
    };
    let (has_once, earliest_once_due_ms) = summarize_schedules(&loaded, now_ms);
    let meta = CachedScheduleMeta {
        sched_stamp,
        runs_stamp,
        has_once,
        earliest_once_due_ms,
        polled_once_at_stamp: false,
    };
    let mut cache = lock(&SCHEDULE_FILE_CACHE);
    if cache.len() >= MAX_SCHEDULE_FILE_CACHE && !cache.contains_key(dir) {
        cache.clear();
    }
    cache.insert(dir.to_path_buf(), meta);
    has_once
}

fn mark_schedule_polled(dir: &Path, schedules: &Schedules, now_ms: u64) {
    let sched_stamp = file_stamp(&dir.join(krill_proto::schedule::FILE));
    let runs_stamp = file_stamp(&dir.join(RUNS));
    let (has_once, earliest_once_due_ms) = summarize_schedules(schedules, now_ms);
    let mut cache = lock(&SCHEDULE_FILE_CACHE);
    if cache.len() >= MAX_SCHEDULE_FILE_CACHE && !cache.contains_key(dir) {
        cache.clear();
    }
    cache.insert(
        dir.to_path_buf(),
        CachedScheduleMeta {
            sched_stamp,
            runs_stamp,
            has_once,
            earliest_once_due_ms,
            polled_once_at_stamp: true,
        },
    );
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrecheckResult {
    pub passed: bool,
    pub status: Option<i32>,
    pub output: Option<String>,
    pub error: Option<String>,
    pub duration_ms: u64,
    pub timed_out: bool,
}

/// Runs `sh -c <command>` in `cwd` as a precheck gate (MK-186): Unix `/bin/sh`, Windows the Git for
/// Windows `sh.exe` (`git var GIT_SHELL_PATH`, daemon-03).
/// Exit code `0` passes; any non-zero exit, timeout, or spawn error marks the run as skipped.
#[must_use]
pub fn run_precheck(cwd: &Path, command: &str, timeout_override: Option<u64>) -> PrecheckResult {
    run_precheck_with_timeout(cwd, command, precheck_timeout(timeout_override))
}

/// The shell that runs precheck commands. Windows needs Git for Windows (`sh.exe`); `cmd.exe` would give the
/// same command text different semantics, so a missing Git fails the precheck explicitly instead.
#[cfg_attr(
    unix,
    expect(
        clippy::unnecessary_wraps,
        reason = "Windows resolves the Git shell and can fail"
    )
)]
fn precheck_shell() -> io::Result<PathBuf> {
    #[cfg(unix)]
    {
        Ok(PathBuf::from("/bin/sh"))
    }
    #[cfg(windows)]
    {
        let mut git = krill_proto::os::background_command("git");
        let out = git
            .args(["var", "GIT_SHELL_PATH"])
            .stdin(Stdio::null())
            .output()
            .map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("precheck requires Git for Windows sh: {e}"),
                )
            })?;
        let mut path = out.stdout;
        while path.last().is_some_and(|b| matches!(b, b'\n' | b'\r')) {
            path.pop();
        }
        if !out.status.success() || path.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "precheck requires Git for Windows sh (git var GIT_SHELL_PATH)",
            ));
        }
        Ok(PathBuf::from(String::from_utf8_lossy(&path).into_owned()))
    }
}

#[must_use]
pub fn run_precheck_with_timeout(cwd: &Path, command: &str, timeout: Duration) -> PrecheckResult {
    let started = Instant::now();
    let failed = |error: String| PrecheckResult {
        duration_ms: elapsed_ms(started),
        timed_out: false,
        passed: false,
        status: None,
        output: None,
        error: Some(error),
    };
    let shell = match precheck_shell() {
        Ok(shell) => shell,
        Err(e) => return failed(format!("precheck failed: {e}")),
    };
    let mut process = krill_proto::os::background_command(&shell);
    #[cfg(windows)]
    if let Some(bin) = shell.parent() {
        // Git's `cmd` PATH entry does not expose sh utilities such as sleep and grep.
        let mut paths = vec![bin.to_owned()];
        paths.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        let path = match std::env::join_paths(paths) {
            Ok(path) => path,
            Err(e) => return failed(format!("precheck PATH failed: {e}")),
        };
        process.env("PATH", path);
    }
    // `spawn` kills descendants on drop (Unix process group, Windows Job) on every exit path below.
    let mut child = match spawn(
        own_group(&mut process)
            .arg("-c")
            .arg(command)
            .current_dir(krill_proto::os::shell_path(cwd))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    ) {
        Ok(child) => child,
        Err(e) => return failed(format!("precheck failed: {e}")),
    };
    // `PipeReader` gives both platforms `WouldBlock` reads (Unix O_NONBLOCK, Windows PeekNamedPipe).
    let pipes = child
        .stdout
        .take()
        .zip(child.stderr.take())
        .ok_or_else(|| io::Error::other("missing stdout/stderr pipe"))
        .and_then(|(out, err)| Ok((PipeReader::new(out)?, PipeReader::new(err)?)));
    let (mut stdout, mut stderr) = match pipes {
        Ok(pipes) => pipes,
        Err(e) => return failed(format!("precheck failed: {e}")),
    };

    let mut out_bytes = Vec::new();
    let mut err_bytes = Vec::new();
    let deadline = Instant::now() + timeout;
    loop {
        if let Err(e) = drain_pipe(&mut stdout, &mut out_bytes, PRECHECK_STREAM_LIMIT, deadline)
            .and_then(|()| drain_pipe(&mut stderr, &mut err_bytes, PRECHECK_STREAM_LIMIT, deadline))
        {
            return PrecheckResult {
                duration_ms: elapsed_ms(started),
                timed_out: false,
                passed: false,
                status: None,
                output: combine_precheck_output(&out_bytes, &err_bytes),
                error: Some(format!("precheck failed: {e}")),
            };
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                let post_deadline = Instant::now() + Duration::from_millis(50);
                drain_pipe(
                    &mut stdout,
                    &mut out_bytes,
                    PRECHECK_STREAM_LIMIT,
                    post_deadline,
                )
                .ok();
                drain_pipe(
                    &mut stderr,
                    &mut err_bytes,
                    PRECHECK_STREAM_LIMIT,
                    post_deadline,
                )
                .ok();
                let code = status.code();
                let passed = status.success();
                return PrecheckResult {
                    duration_ms: elapsed_ms(started),
                    timed_out: false,
                    passed,
                    status: code,
                    output: combine_precheck_output(&out_bytes, &err_bytes),
                    error: (!passed)
                        .then(|| format!("precheck exited with status {}", code.unwrap_or(-1))),
                };
            }
            Ok(None) => {}
            Err(e) => {
                return PrecheckResult {
                    duration_ms: elapsed_ms(started),
                    timed_out: false,
                    passed: false,
                    status: None,
                    output: combine_precheck_output(&out_bytes, &err_bytes),
                    error: Some(format!("precheck failed: {e}")),
                };
            }
        }
        if Instant::now() >= deadline {
            return PrecheckResult {
                duration_ms: elapsed_ms(started),
                timed_out: true,
                passed: false,
                status: None,
                output: combine_precheck_output(&out_bytes, &err_bytes),
                error: Some("precheck timed out".into()),
            };
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn precheck_timeout(override_secs: Option<u64>) -> Duration {
    override_secs.map_or(PRECHECK_TIMEOUT, |secs| {
        Duration::from_secs(secs.clamp(1, MAX_PRECHECK_TIMEOUT_SECS))
    })
}

fn combine_precheck_output(stdout: &[u8], stderr: &[u8]) -> Option<String> {
    let mut combined = String::from_utf8_lossy(stdout).into_owned();
    let err = String::from_utf8_lossy(stderr);
    if !err.is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str(&err);
    }
    let out = truncate_output(&combined);
    (!out.is_empty()).then_some(out)
}

fn drain_pipe(
    pipe: &mut impl io::Read,
    dst: &mut Vec<u8>,
    limit: usize,
    deadline: Instant,
) -> io::Result<()> {
    let mut discard = [0_u8; 4096];
    loop {
        let remaining = u64::try_from(limit.saturating_sub(dst.len())).unwrap_or(0);
        let res = if remaining > 0 {
            pipe.by_ref().take(remaining).read_to_end(dst)
        } else {
            pipe.read(&mut discard)
        };
        match res {
            Ok(0) => return Ok(()),
            Ok(_) => {
                if Instant::now() >= deadline {
                    return Ok(());
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                return Ok(());
            }
            Err(e) => return Err(e),
        }
    }
}

impl Registry {
    /// Evaluate the current UTC minute at most once per daemon lifetime (plus any explicit
    /// `RUN_NOW` triggers). Restart deduplication comes from the journal under a cross-process
    /// scheduler lock. Errors leave sessions untouched and suppress this minute rather than retrying.
    pub fn poll_schedules(&self, now: SystemTime) -> io::Result<()> {
        let Some(dir) = self.dir.as_deref() else {
            return Ok(());
        };
        // Fast check without holding `self.upgrading` across slow prechecks or git worktrees;
        // handover serialization is re-checked and held only around session spawn.
        if *lock(&self.upgrading) {
            return Ok(());
        }
        if self
            .holder
            .as_ref()
            .is_some_and(|holder| !holder.is_connected())
        {
            return Ok(());
        }
        let now_duration = now.duration_since(UNIX_EPOCH).map_err(io::Error::other)?;
        let seconds = now_duration.as_secs();
        let now_ms = u64::try_from(now_duration.as_millis()).unwrap_or(u64::MAX);
        let minute = seconds / 60;
        let has_run_now = dir.join(RUN_NOW).exists();
        if !has_run_now
            && lock(&self.schedule_minute).is_some_and(|previous| previous >= minute)
            && !schedules_need_once_poll(dir, now_ms)
        {
            return Ok(());
        }
        let calendar = crate::sys::cron_calendar(seconds)?;
        let _guard = exclusive(dir)?;
        let (schedules, cron_due) = {
            let mut last = lock(&self.schedule_minute);
            let cron_already_polled = last.is_some_and(|previous| previous >= minute);
            if !has_run_now && cron_already_polled {
                let Ok(loaded) = Schedules::load(dir) else {
                    return Ok(());
                };
                if !loaded.schedule.iter().any(|entry| entry.once.is_some()) {
                    mark_schedule_polled(dir, &loaded, now_ms);
                    return Ok(());
                }
                (loaded, false)
            } else {
                let due = !cron_already_polled;
                *last = Some(minute);
                (Schedules::load(dir)?, due)
            }
        };
        mark_schedule_polled(dir, &schedules, now_ms);
        if schedules.schedule.is_empty() && !dir.join(RUNS).exists() {
            if dir.join(RUN_NOW).exists() {
                take_run_now(dir)?;
            }
            return Ok(());
        }
        let mut journal = Journal::open(dir)?;
        let forced_ids = take_run_now(dir)?;
        if schedules.schedule.is_empty() && journal.sessions.is_empty() && forced_ids.is_empty() {
            return Ok(());
        }
        if !schedules.schedule.is_empty() && !dir.join(RUNS).exists() {
            journal.ensure_runs_file()?;
        }
        let mut history = load_runs(dir)?;
        // Reap only processes whose exit the holder has already reported. Live
        // PTYs are never closed by scheduling. Segment output remains on disk.
        for (session, runs) in journal.sessions.clone() {
            let id = krill_proto::SessionId(session);
            // 세션도 종료 기록도 없이 사라진 옛 실행 기록은 여기서 tombstone을 남긴다.
            // 두지 않으면 id가 재사용됐을 때 무관한 새 세션을 close한다(K-30).
            // 종료 기록이 남은 경우는 아래 수거 경로가 상태와 함께 마무리한다.
            let gone = {
                let state = lock(&self.state);
                !state.sessions.contains_key(&id) && !state.exited.contains_key(&id)
            };
            if gone {
                for mut run in runs {
                    run.phase = "finished".into();
                    history.push(run.clone());
                    journal.append(&run)?;
                }
                continue;
            }
            let (status, closed_tap) = {
                let state = lock(&self.state);
                // An exited root can leave background children holding the PTY.
                // Wait for reader EOF before releasing that session's fds.
                if state
                    .sessions
                    .get(&id)
                    .is_none_or(|entry| entry.session.is_closed())
                {
                    (
                        state.exited.get(&id).copied(),
                        state.sessions.get(&id).map(|entry| entry.session.tap()),
                    )
                } else {
                    (None, None)
                }
            };
            let captured = closed_tap
                .and_then(|tap| tap.capture_cli(CaptureFormat::Plain).ok())
                .map(|(_, bytes)| truncate_output(&String::from_utf8_lossy(&bytes)))
                .filter(|s| !s.is_empty());
            if let Some(status) = status {
                for mut run in runs {
                    run.phase = "finished".into();
                    run.status = Some(status);
                    if let Some(out) = &captured {
                        run.output = Some(out.clone());
                    }
                    history.push(run.clone());
                    journal.append(&run)?;
                }
                self.close(
                    &Peer {
                        pid: None,
                        scope: Scope::Full,
                    },
                    id,
                )
                .ok();
            }
        }
        let mut completed_once: Vec<(String, Option<u64>)> = Vec::new();
        for entry in schedules.schedule {
            let forced = forced_ids.iter().any(|id| id == &entry.id);
            let entry_history: Vec<Run> = history
                .iter()
                .filter(|r| {
                    r.id == entry.id
                        && (entry.once.is_none() || run_belongs_to_creation(r, entry.created_at_ms))
                })
                .cloned()
                .collect();
            if entry.once.is_some() && once_run_finished_since(&entry_history, entry.created_at_ms)
            {
                completed_once.push((entry.id.clone(), entry.created_at_ms));
                continue;
            }
            if !forced && !entry.enabled {
                continue;
            }
            let target_minute = if forced {
                Some(minute)
            } else if entry.once.is_some() {
                let already_attempted_this_minute = entry_history
                    .iter()
                    .any(|r| r.trigger.as_deref() != Some("manual") && r.minute >= minute);
                if once_claimed_since(&entry_history, entry.created_at_ms)
                    || already_attempted_this_minute
                {
                    None
                } else if let Some(due_ms) = once_due_at(&entry, now_ms)
                    && now_ms >= due_ms
                {
                    Some(minute)
                } else {
                    None
                }
            } else if !has_automation_schedule(&entry) {
                // Event-only automation: starts only on incoming events (or explicit run-now).
                None
            } else if cron_due {
                let cron = match Cron::parse(&entry.cron) {
                    Ok(cron) => cron,
                    Err(err) => {
                        if !journal.claimed(&entry.id, minute) {
                            journal.append(&Run {
                                id: entry.id,
                                minute,
                                phase: "failed".into(),
                                session: None,
                                error: Some(err.to_string()),
                                status: None,
                                cwd: None,
                                output: None,
                                ..Default::default()
                            })?;
                        }
                        tracing::warn!("skipping schedule entry with invalid cron");
                        continue;
                    }
                };
                if cron.matches(calendar) && !journal.claimed(&entry.id, minute) {
                    Some(minute)
                } else if entry.effective_grace_minutes() > 0 {
                    cron.latest_minute_at_or_before(minute, entry.effective_grace_minutes())
                        .filter(|due| !journal.claimed(&entry.id, *due))
                } else {
                    None
                }
            } else {
                None
            };
            let Some(target_minute) = target_minute else {
                continue;
            };
            let entry_id = entry.id.clone();
            let entry_created_at_ms = entry.created_at_ms;
            let is_once = entry.once.is_some();
            let outcome = self.execute_schedule_entry(
                entry,
                RunExecutionContext {
                    dir,
                    target_minute,
                    started_at_ms: now_ms,
                    trigger: if forced { "manual" } else { "scheduled" },
                    event_key: None,
                    event_summary: None,
                    prompt_override: None,
                },
                &mut journal,
                &mut history,
            )?;
            if outcome == RunOutcomeRecord::UpgradeStop {
                break;
            }
            if is_once && !forced {
                let updated_history: Vec<Run> = history
                    .iter()
                    .filter(|r| r.id == entry_id && run_belongs_to_creation(r, entry_created_at_ms))
                    .cloned()
                    .collect();
                if once_run_finished_since(&updated_history, entry_created_at_ms) {
                    completed_once.push((entry_id, entry_created_at_ms));
                }
            }
        }
        if !completed_once.is_empty() {
            triggers::cleanup_finished_once_schedules(dir, &completed_once)?;
        }
        Ok(())
    }

    pub(super) fn execute_schedule_entry(
        &self,
        entry: Schedule,
        ctx: RunExecutionContext<'_>,
        journal: &mut Journal<'_>,
        history: &mut Vec<Run>,
    ) -> io::Result<RunOutcomeRecord> {
        let dir = ctx.dir;
        let target_minute = ctx.target_minute;
        let prompt = ctx.prompt_override.unwrap_or_else(|| entry.prompt.clone());
        let summaries = coalesce_runs(history);
        let previous = summaries
            .iter()
            .filter(|r| r.id == entry.id)
            .collect::<Vec<_>>();
        let run_number = previous
            .iter()
            .filter_map(|r| r.run_number)
            .max()
            .unwrap_or(0)
            .max(u64::try_from(previous.len()).unwrap_or(u64::MAX))
            .saturating_add(1);
        let mut run = Run {
            id: entry.id.clone(),
            minute: target_minute,
            phase: "started".into(),
            trigger: Some(ctx.trigger.into()),
            run_number: Some(run_number),
            event_key: ctx.event_key,
            event_summary: ctx.event_summary,
            ..Default::default()
        };
        record_run_started_at_ms(&mut run, ctx.started_at_ms);
        history.push(run.clone());
        journal.append(&run)?;
        if let Some(precheck) = entry.precheck.as_deref().filter(|s| !s.trim().is_empty()) {
            let res = run_precheck(Path::new(&entry.cwd), precheck, entry.precheck_timeout_secs);
            if !res.passed {
                run.phase = "skipped".into();
                run.duration_ms = Some(res.duration_ms);
                run.timed_out = Some(res.timed_out);
                run.status = res.status;
                run.output = res.output;
                run.error = res.error;
                history.push(run.clone());
                journal.append(&run)?;
                return Ok(RunOutcomeRecord::Skipped);
            }
        }
        if entry.workspace_mode == WorkspaceMode::Reuse && entry.reuse_session && !prompt.is_empty()
        {
            let prior = previous.iter().find_map(|r| r.session);
            if let Some(id) = prior.map(krill_proto::SessionId) {
                let peer = Peer {
                    pid: None,
                    scope: Scope::Full,
                };
                let alive = !self.is_agent_exited(id) && {
                    let state = lock(&self.state);
                    !state.exited.contains_key(&id)
                        && state
                            .sessions
                            .get(&id)
                            .is_some_and(|e| !e.session.is_closed())
                };
                if alive
                    && let Some(tap) = self.tap(&peer, id).filter(|tap| {
                        !krill_proto::screen::agy::auth_login_screen(&tap.capture().0)
                    })
                {
                    let upgrading = lock(&self.upgrading);
                    if *upgrading {
                        run.phase = "failed".into();
                        run.error = Some("daemon upgrade in progress".into());
                        history.push(run.clone());
                        journal.append(&run)?;
                        return Ok(RunOutcomeRecord::UpgradeStop);
                    }
                    let canonical = self
                        .agents
                        .stored(id)
                        .ok()
                        .flatten()
                        .map(|stored| krill_proto::agent::canonical_id(&stored.profile).to_owned())
                        .or_else(|| {
                            entry
                                .resolved_agent()
                                .map(|a| krill_proto::agent::canonical_id(a).to_owned())
                        });
                    let agy_baseline = if canonical.as_deref() == Some("agy") {
                        krill_proto::screen::agy::count_queued_matches(&tap.capture().0, &prompt)
                            .count
                    } else {
                        0
                    };
                    let outcome = if let Err(e) =
                        Registry::deliver_input_to_tap(&tap, prompt.as_bytes(), true)
                    {
                        run.phase = "failed".into();
                        run.error = Some(format!("session input failed: {e}"));
                        RunOutcomeRecord::Failed
                    } else {
                        let after_ns = tap.last_input_ns();
                        if canonical
                            .as_deref()
                            .is_some_and(super::prompt_delivery::has_structured_composer)
                        {
                            let confirm_tap = tap.clone();
                            let confirm_prompt = prompt.clone();
                            std::thread::Builder::new()
                                .name(format!("sched-confirm-{}", id.0))
                                .spawn(move || {
                                    let _ = super::prompt_delivery::confirm_submit_or_nudge(
                                        &confirm_tap,
                                        canonical.as_deref(),
                                        &confirm_prompt,
                                        after_ns,
                                        agy_baseline,
                                        &|| false,
                                    );
                                })
                                .ok();
                        }
                        run.phase = "spawned".into();
                        run.session = Some(id.0);
                        run.cwd = Some(entry.cwd.clone());
                        RunOutcomeRecord::Spawned
                    };
                    drop(upgrading);
                    history.push(run.clone());
                    journal.append(&run)?;
                    return Ok(outcome);
                }
            }
        }
        let run_cwd = match entry.workspace_mode {
            WorkspaceMode::Reuse => PathBuf::from(&entry.cwd),
            WorkspaceMode::Isolate => {
                let wt_name = if ctx.trigger == "scheduled" {
                    format!("schedule-{}-{target_minute}", entry.id)
                } else {
                    format!("schedule-{}-{target_minute}-{run_number}", entry.id)
                };
                match create_isolated(
                    &entry.cwd,
                    &wt_name,
                    dir,
                    entry
                        .base_branch
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty()),
                ) {
                    Ok(path) => {
                        run.cwd = Some(path.to_string_lossy().into_owned());
                        path
                    }
                    Err(err) => {
                        run.phase = "failed".into();
                        run.error = Some(err);
                        history.push(run.clone());
                        journal.append(&run)?;
                        return Ok(RunOutcomeRecord::Failed);
                    }
                }
            }
        };
        run.cwd = Some(run_cwd.to_string_lossy().into_owned());
        let launch_as_agent =
            entry.agent.is_some() || (entry.command.len() == 1 && entry.resolved_agent().is_some());
        let extra_tokens = match entry
            .extra_agent_args
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(tokenize_command_line)
            .transpose()
        {
            Ok(tokens) => tokens.unwrap_or_default(),
            Err(err) => {
                run.phase = "failed".into();
                run.error = Some(err.to_string());
                history.push(run.clone());
                journal.append(&run)?;
                tracing::warn!("skipping schedule entry with invalid extra_agent_args");
                return Ok(RunOutcomeRecord::Failed);
            }
        };
        let mut command = entry.command.into_iter();
        let Some(program) = command.next() else {
            run.phase = "failed".into();
            run.error = Some("schedule command is empty".into());
            history.push(run.clone());
            journal.append(&run)?;
            return Ok(RunOutcomeRecord::Failed);
        };
        let mut extra_args: Vec<String> = command.collect();
        if launch_as_agent {
            extra_args.extend(extra_tokens);
        }
        let resolved_agent = self
            .agents
            .agents()
            .ok()
            .and_then(|a| a.resolve(&program).map(|(c, p)| (c.to_owned(), p.clone())));
        let cwd_bytes = run_cwd.as_os_str().as_bytes().to_vec();
        let is_agent_launch = launch_as_agent;
        let target = schedule_target(
            &program,
            extra_args,
            &prompt,
            is_agent_launch,
            resolved_agent.as_ref(),
        );
        let peer = Peer {
            pid: None,
            scope: Scope::Full,
        };
        let created = {
            // Acquire `self.upgrading` only around session creation, never during precheck/worktree.
            let upgrading = lock(&self.upgrading);
            if *upgrading {
                run.phase = "failed".into();
                run.error = Some("daemon upgrade in progress".into());
                history.push(run.clone());
                journal.append(&run)?;
                return Ok(RunOutcomeRecord::UpgradeStop);
            }
            if self
                .holder
                .as_ref()
                .is_some_and(|holder| !holder.is_connected())
            {
                run.phase = "failed".into();
                run.error = Some("session holder disconnected".into());
                history.push(run.clone());
                journal.append(&run)?;
                return Ok(RunOutcomeRecord::UpgradeStop);
            }
            self.create_schedule_session(&peer, target, cwd_bytes)
        };
        let outcome = if let Ok(Reply::Created { session, .. }) = created {
            run.phase = "spawned".into();
            run.session = Some(session.0);
            if is_agent_launch
                && !prompt.is_empty()
                && let Some(tap) = self.tap(&peer, session)
            {
                let prompt_bytes = prompt.into_bytes();
                let canonical_agent = resolved_agent
                    .as_ref()
                    .map(|(canon, _)| krill_proto::agent::canonical_id(canon).to_owned());
                let is_agy = canonical_agent.as_deref() == Some("agy");
                std::thread::Builder::new()
                    .name(format!("sched-prompt-{}", session.0))
                    .spawn(move || {
                        use super::prompt_delivery::{
                            ReadyWaitOutcome, blocking_or_loading_screen,
                            deliver_and_confirm_submit, screen_plain_text, wait_for_agent_ready,
                        };
                        let outcome = wait_for_agent_ready(
                            &tap,
                            canonical_agent.as_deref(),
                            SCHEDULE_AGENT_READY_WAIT,
                        );
                        match outcome {
                            ReadyWaitOutcome::AuthRequired => {
                                tracing::warn!(
                                    session = session.0,
                                    "aborted scheduled prompt delivery: Antigravity sign-in screen detected (auth_required)"
                                );
                            }
                            ReadyWaitOutcome::Closed => {}
                            ReadyWaitOutcome::TimedOut if is_agy => {
                                tracing::warn!(
                                    session = session.0,
                                    "aborted scheduled agy prompt delivery: composer did not become ready within timeout"
                                );
                            }
                            ReadyWaitOutcome::TimedOut | ReadyWaitOutcome::Ready => {
                                let canonical_str = canonical_agent.as_deref().unwrap_or("");
                                let screen = tap.capture().0;
                                if krill_proto::screen::agy::auth_login_screen(&screen)
                                    || (outcome == ReadyWaitOutcome::TimedOut
                                        && blocking_or_loading_screen(
                                            canonical_str,
                                            &screen_plain_text(&screen),
                                        ))
                                {
                                    tracing::warn!(
                                        session = session.0,
                                        agent = canonical_str,
                                        "aborted scheduled prompt delivery: blocking/auth screen active"
                                    );
                                    return;
                                }
                                if outcome == ReadyWaitOutcome::TimedOut {
                                    tracing::warn!(
                                        session = session.0,
                                        agent = canonical_str,
                                        "scheduled agent composer not detected before timeout; falling back to input delivery"
                                    );
                                }
                                if let Err(err) = deliver_and_confirm_submit(
                                    &tap,
                                    canonical_agent.as_deref(),
                                    &prompt_bytes,
                                    &|| false,
                                ) {
                                    tracing::warn!(
                                        session = session.0,
                                        agent = canonical_str,
                                        error = %err,
                                        "scheduled prompt delivery failed"
                                    );
                                }
                            }
                        }
                    })
                    .ok();
            }
            RunOutcomeRecord::Spawned
        } else {
            run.phase = "failed".into();
            run.error = Some("session creation failed".into());
            RunOutcomeRecord::Failed
        };
        history.push(run.clone());
        journal.append(&run)?;
        Ok(outcome)
    }

    fn create_schedule_session(
        &self,
        peer: &Peer,
        target: ScheduleTarget,
        mut cwd: Vec<u8>,
    ) -> Result<Reply, Failure> {
        match target {
            ScheduleTarget::Custom(program) => self.create(
                peer,
                Create {
                    account: None,
                    program,
                    cwd,
                    cols: 80,
                    rows: 24,
                },
            ),
            ScheduleTarget::Agent { canonical, profile } => {
                super::sanitize_spawn_cwd(&mut cwd);
                let holder = self.holder.as_ref().ok_or(Failure::NoHolder)?;
                let agents = self.agents.agents().map_err(|_| Failure::UnknownAgent)?;
                let session = self.reserve_session_id(None).map_err(|e| super::os(&e))?;
                let state = self.state_dir();
                let (launch, session_id, account) = crate::agent::launch_selected_in(
                    &profile,
                    agents.permission,
                    session,
                    state.as_deref(),
                    None,
                )
                .map_err(|e| {
                    self.discard_settings(session);
                    super::os(&e)
                })?;
                if canonical == "agy" && account.as_ref().is_none_or(|a| a.dir.is_empty()) {
                    super::preflight_agy_background_launch(&launch.env).map_err(|e| {
                        self.discard_settings(session);
                        super::os(&e)
                    })?;
                }
                crate::agent::pre_trust_workspace_with_state(
                    &profile,
                    &cwd,
                    account.as_ref(),
                    state.as_deref(),
                    false,
                );
                let agy_prewarm = if !cfg!(test) && canonical == "agy" {
                    Some(
                        account
                            .as_ref()
                            .filter(|a| !a.dir.is_empty())
                            .map(|a| PathBuf::from(&a.dir))
                            .or_else(|| {
                                profile
                                    .env
                                    .get("ANTIGRAVITY_CLI_HOME")
                                    .filter(|p| !p.is_empty())
                                    .map(PathBuf::from)
                            }),
                    )
                } else {
                    None
                };
                let metadata = krill_proto::control::AgentLaunch {
                    profile: canonical,
                    permission: agents.permission,
                };
                self.agents
                    .remember_session(session, &metadata, session_id, cwd.clone(), account)
                    .map_err(|e| {
                        self.discard_settings(session);
                        super::os(&e)
                    })?;
                let (session, pid) =
                    self.spawn_holder(holder, session, launch.argv, launch.env, cwd, 80, 24)?;
                if let Some(config) = agy_prewarm
                    && let Some(home) = krill_proto::os::home_dir()
                {
                    crate::mobile::prewarm_agy_launch(&home, config);
                }
                Ok(Reply::Created { session, pid })
            }
        }
    }
}

pub(super) struct RunExecutionContext<'a> {
    pub(super) dir: &'a Path,
    pub(super) target_minute: u64,
    pub(super) started_at_ms: u64,
    pub(super) trigger: &'a str,
    pub(super) event_key: Option<String>,
    pub(super) event_summary: Option<String>,
    pub(super) prompt_override: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RunOutcomeRecord {
    Spawned,
    Skipped,
    Failed,
    UpgradeStop,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ScheduleTarget {
    Agent {
        canonical: String,
        profile: krill_proto::agent::Profile,
    },
    Custom(Program),
}

fn schedule_target(
    program: &str,
    extra_args: Vec<String>,
    prompt: &str,
    is_agent: bool,
    resolved: Option<&(String, krill_proto::agent::Profile)>,
) -> ScheduleTarget {
    if is_agent && let Some((canonical, base_profile)) = resolved {
        let mut profile = base_profile.clone();
        profile.launch.extend(extra_args);
        if canonical == "agy" {
            normalize_agy_schedule_args(&mut profile.launch);
        }
        return ScheduleTarget::Agent {
            canonical: canonical.clone(),
            profile,
        };
    }
    let mut args = extra_args;
    if !is_agent && !prompt.is_empty() {
        args.push(prompt.into());
    }
    ScheduleTarget::Custom(Program::Custom {
        program: program.as_bytes().to_vec(),
        args: args.into_iter().map(String::into_bytes).collect(),
    })
}

/// Folds an Antigravity level model ID in schedule `--model` / `--effort` (and `--model=` /
/// `--effort=`) flags onto its listed family + effort so effort stays adjustable after launch
/// (Orca `c5de2672` / `#46941`).
fn normalize_agy_schedule_args(args: &mut Vec<String>) {
    normalize_agy_schedule_args_with(args, |model, effort| {
        crate::mobile::fold_agy_model_selection(None, model, effort)
    });
}

fn normalize_agy_schedule_args_with(
    args: &mut Vec<String>,
    fold: impl FnOnce(&str, Option<&str>) -> Option<(String, String)>,
) {
    #[derive(Clone, Copy)]
    enum FlagSlot {
        Separate(usize),
        Inline(usize),
    }

    let mut model_slot: Option<FlagSlot> = None;
    let mut effort_slot: Option<FlagSlot> = None;
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        if arg == "--model" && i + 1 < args.len() {
            model_slot = Some(FlagSlot::Separate(i + 1));
            i += 2;
        } else if arg.starts_with("--model=") {
            model_slot = Some(FlagSlot::Inline(i));
            i += 1;
        } else if arg == "--effort" && i + 1 < args.len() {
            effort_slot = Some(FlagSlot::Separate(i + 1));
            i += 2;
        } else if arg.starts_with("--effort=") {
            effort_slot = Some(FlagSlot::Inline(i));
            i += 1;
        } else {
            i += 1;
        }
    }
    let Some(m_slot) = model_slot else {
        return;
    };
    let current_model = match m_slot {
        FlagSlot::Separate(idx) => args.get(idx).map(String::as_str),
        FlagSlot::Inline(idx) => args.get(idx).and_then(|s| s.strip_prefix("--model=")),
    };
    let Some(current_model) = current_model.filter(|s| !s.is_empty()) else {
        return;
    };
    let current_effort = match effort_slot {
        Some(FlagSlot::Separate(idx)) => args.get(idx).map(String::as_str),
        Some(FlagSlot::Inline(idx)) => args.get(idx).and_then(|s| s.strip_prefix("--effort=")),
        None => None,
    }
    .filter(|s| !s.is_empty());
    if let Some((family, eff)) = fold(current_model, current_effort) {
        match m_slot {
            FlagSlot::Separate(idx) => {
                if let Some(slot) = args.get_mut(idx) {
                    *slot = family;
                }
            }
            FlagSlot::Inline(idx) => {
                if let Some(slot) = args.get_mut(idx) {
                    *slot = format!("--model={family}");
                }
            }
        }
        match effort_slot {
            Some(FlagSlot::Separate(idx)) => {
                if let Some(slot) = args.get_mut(idx) {
                    *slot = eff;
                }
            }
            Some(FlagSlot::Inline(idx)) => {
                if let Some(slot) = args.get_mut(idx) {
                    *slot = format!("--effort={eff}");
                }
            }
            None => {
                args.push("--effort".to_owned());
                args.push(eff);
            }
        }
    }
}

fn create_isolated(
    cwd: &str,
    name: &str,
    dir: &Path,
    base: Option<&str>,
) -> Result<PathBuf, String> {
    use krill_proto::control::{NewWorktree, Setup};
    use krill_proto::os::ffi::OsStringExt as _;
    let root = std::env::var_os("KRILL_WORKTREES_DIR")
        .map_or_else(|| dir.join("worktrees"), PathBuf::from);
    let req = NewWorktree {
        repo: cwd.as_bytes().to_vec(),
        name: name.into(),
        base: base.map(str::to_owned),
        setup: Setup::Skip,
    };
    let outcome = crate::git::worktree::create(
        crate::git::queue()?,
        &req,
        &root,
        &dir.join(crate::git::worktree::TRUST_FILE),
    )?;
    match outcome {
        crate::git::worktree::Outcome::Created { worktree, .. } => {
            Ok(PathBuf::from(std::ffi::OsString::from_vec(worktree.path)))
        }
        crate::git::worktree::Outcome::Untrusted { .. } => Err("worktree setup untrusted".into()),
    }
}

pub(super) fn exclusive(dir: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(dir.join("scheduler.lock"))?;
    file.try_lock()?;
    Ok(file)
}

pub(super) fn exclusive_wait(
    dir: &Path,
    timeout: Duration,
    poll_interval: Duration,
) -> io::Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(dir.join("scheduler.lock"))?;
    let deadline = Instant::now() + timeout;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(fs::TryLockError::WouldBlock) => {
                let now = Instant::now();
                if now >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "scheduler lock timed out",
                    ));
                }
                let sleep_for = poll_interval.min(deadline.saturating_duration_since(now));
                std::thread::sleep(sleep_for);
            }
            Err(fs::TryLockError::Error(e)) => return Err(e),
        }
    }
}

pub(super) struct Journal<'a> {
    dir: &'a Path,
    file: Option<File>,
    latest: HashMap<String, u64>,
    sessions: HashMap<u64, Vec<Run>>,
}

fn track_session_run(sessions: &mut HashMap<u64, Vec<Run>>, run: &Run) {
    let Some(session) = run.session else {
        return;
    };
    if run.phase == "spawned" {
        let active = sessions.entry(session).or_default();
        if let Some(existing) = active
            .iter_mut()
            .find(|r| r.id == run.id && r.run_number == run.run_number && r.minute == run.minute)
        {
            *existing = run.clone();
        } else {
            active.push(run.clone());
        }
    } else if run.run_number.is_some() {
        let remove_key = if let Some(active) = sessions.get_mut(&session) {
            active.retain(|r| !(r.id == run.id && r.run_number == run.run_number));
            active.is_empty()
        } else {
            false
        };
        if remove_key {
            sessions.remove(&session);
        }
    } else {
        sessions.remove(&session);
    }
}

impl<'a> Journal<'a> {
    pub(super) fn open(dir: &'a Path) -> io::Result<Self> {
        let mut latest = HashMap::<String, u64>::new();
        let mut sessions = HashMap::new();
        for name in [PREVIOUS_RUNS, RUNS] {
            let file = match File::open(dir.join(name)) {
                Ok(file) => file,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            let mut bytes = Vec::new();
            file.take(MAX_RUNS.saturating_add(128 * 1024))
                .read_to_end(&mut bytes)?;
            if u64::try_from(bytes.len()).unwrap_or(u64::MAX) >= MAX_RUNS.saturating_add(128 * 1024)
            {
                return Err(io::Error::other("schedule journal too large"));
            }
            let mut valid = 0_u64;
            for line in bytes.split_inclusive(|b| *b == b'\n') {
                if line.last() != Some(&b'\n') {
                    break;
                }
                valid = valid.saturating_add(u64::try_from(line.len()).map_err(io::Error::other)?);
                let run: Run = match serde_json::from_slice(line) {
                    Ok(run) => run,
                    Err(error) => {
                        tracing::warn!(
                            file = name,
                            classify = ?error.classify(),
                            line = error.line(),
                            column = error.column(),
                            "skipping corrupted schedule journal line"
                        );
                        continue;
                    }
                };
                if run.trigger.as_deref() != Some("event") {
                    latest
                        .entry(run.id.clone())
                        .and_modify(|m| *m = (*m).max(run.minute))
                        .or_insert(run.minute);
                }
                track_session_run(&mut sessions, &run);
            }
            // Discard a SIGKILL-truncated final record before the next append.
            if name == RUNS && valid < u64::try_from(bytes.len()).unwrap_or(u64::MAX) {
                OpenOptions::new()
                    .write(true)
                    .open(dir.join(name))?
                    .set_len(valid)?;
            }
        }
        Ok(Self {
            dir,
            file: None,
            latest,
            sessions,
        })
    }

    fn writer(dir: &Path) -> io::Result<File> {
        OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(dir.join(RUNS))
    }

    fn ensure_runs_file(&mut self) -> io::Result<()> {
        if self.file.is_none() {
            self.file = Some(Self::writer(self.dir)?);
        }
        Ok(())
    }

    fn claimed(&self, id: &str, minute: u64) -> bool {
        self.latest.get(id).is_some_and(|last| *last >= minute)
    }

    fn append(&mut self, run: &Run) -> io::Result<()> {
        track_session_run(&mut self.sessions, run);
        let mut bytes = serde_json::to_vec(run).map_err(io::Error::other)?;
        bytes.push(b'\n');
        let file = match self.file.as_mut() {
            Some(file) => file,
            None => self.file.insert(Self::writer(self.dir)?),
        };
        let current_len = file.metadata()?.len();
        let add_len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if current_len >= MAX_RUNS
            || (current_len > 0 && current_len.saturating_add(add_len) > MAX_RUNS)
        {
            fs::rename(self.dir.join(RUNS), self.dir.join(PREVIOUS_RUNS))?;
            let rotated = self.file.insert(Self::writer(self.dir)?);
            for active in self.sessions.values().flatten() {
                let same_as_current = run.phase == "spawned"
                    && active.session == run.session
                    && active.id == run.id
                    && active.run_number == run.run_number
                    && active.minute == run.minute;
                if !same_as_current {
                    let mut line = serde_json::to_vec(active).map_err(io::Error::other)?;
                    line.push(b'\n');
                    rotated.write_all(&line)?;
                }
            }
            rotated.write_all(&bytes)?;
            rotated.sync_data()?;
        } else {
            file.write_all(&bytes)?;
            file.sync_data()?;
        }
        if run.trigger.as_deref() != Some("event") {
            self.latest
                .entry(run.id.clone())
                .and_modify(|minute| *minute = (*minute).max(run.minute))
                .or_insert(run.minute);
        }
        Ok(())
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests;
#[cfg(all(test, windows))]
#[path = "schedule/windows_tests.rs"]
mod windows_tests;
