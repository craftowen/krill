//! MK-047: daemon-backed wait conditions. idle is derived, never an agent state.

use super::{Error, Result, fail, id, request, state_name, usage};
use std::ffi::OsString;
use std::time::{Duration, Instant};

use crate::remote::Target;
use krill_proto::control::{
    AgentState, CaptureFormat, CaptureStamp, FEAT_CAPTURE_SINCE, FEAT_CLI, FEAT_CONTROL,
    FEAT_WAIT_STATUS, Reply, Request, WaitChildrenMode, WaitChildrenRequest,
};
use krill_proto::daemon::{self, Connection};
use krill_proto::hook::FEAT_HOOK;
use krill_proto::ipc::{ClientHello, ClientRole};
use regex::Regex;

const POLL: Duration = Duration::from_millis(100);
const DEFAULT_QUIET: Duration = Duration::from_secs(3);

#[derive(Debug)]
enum Condition {
    State(AgentState),
    Idle,
    Quiet,
    Pattern,
}

impl Condition {
    fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "idle" => Self::Idle,
            "quiet" => Self::Quiet,
            "pattern" => Self::Pattern,
            "working" => Self::State(AgentState::Working),
            "waiting" => Self::State(AgentState::Waiting),
            "blocked" => Self::State(AgentState::Blocked),
            "done" => Self::State(AgentState::Done),
            "exited" => Self::State(AgentState::Exited),
            "unknown" => Self::State(AgentState::Unknown),
            _ => return None,
        })
    }

    fn name(&self) -> &'static str {
        match self {
            Self::State(s) => state_name(*s),
            Self::Idle => "idle",
            Self::Quiet => "quiet",
            Self::Pattern => "pattern",
        }
    }
}

#[derive(Debug)]
struct Options {
    condition: Condition,
    quiet: Duration,
    pattern: Option<Regex>,
    timeout: Option<Duration>,
}

impl Options {
    fn parse(mut args: &[OsString]) -> Result<Self> {
        let mut condition = Condition::State(AgentState::Exited);
        let mut quiet = None;
        let mut pattern = None;
        let mut timeout = None;
        let mut for_seen = false;
        while !args.is_empty() {
            let [flag, value, rest @ ..] = args else {
                return Err(usage());
            };
            let value = value.to_str().ok_or_else(usage)?;
            match flag.to_str() {
                Some("--for") if !for_seen => {
                    for_seen = true;
                    if let Some(text) = value.strip_prefix("pattern:") {
                        if pattern.replace(text.to_owned()).is_some() {
                            return Err(usage());
                        }
                        condition = Condition::Pattern;
                    } else if let Some(ms) = value.strip_prefix("quiet:") {
                        if quiet.replace(milliseconds(ms)?).is_some() {
                            return Err(usage());
                        }
                        condition = Condition::Quiet;
                    } else {
                        condition = Condition::parse(value).ok_or_else(usage)?;
                    }
                }
                Some("--pattern") if pattern.is_none() => pattern = Some(value.to_owned()),
                Some("--quiet-ms" | "--idle-ms") if quiet.is_none() => {
                    quiet = Some(milliseconds(value)?);
                }
                Some("--timeout") if timeout.is_none() => {
                    let seconds = value
                        .strip_suffix('s')
                        .unwrap_or(value)
                        .parse::<f64>()
                        .map_err(|_| usage())?;
                    timeout = Some(Duration::try_from_secs_f64(seconds).map_err(|_| usage())?);
                }
                _ => return Err(usage()),
            }
            args = rest;
        }
        if !for_seen {
            if pattern.is_some() && quiet.is_none() {
                condition = Condition::Pattern;
            } else if quiet.is_some() && pattern.is_none() {
                condition = Condition::Quiet;
            }
        }
        if matches!(condition, Condition::Pattern) != pattern.is_some()
            || (quiet.is_some() && !matches!(condition, Condition::Quiet | Condition::Idle))
        {
            return Err(usage());
        }
        let pattern = pattern
            .map(|text| {
                if text.is_empty() {
                    return Err(usage());
                }
                Regex::new(&text).map_err(|e| Error {
                    code: 2,
                    text: format!("invalid wait pattern: {e}"),
                })
            })
            .transpose()?;
        Ok(Self {
            condition,
            quiet: quiet.unwrap_or(DEFAULT_QUIET),
            pattern,
            timeout,
        })
    }
}

fn milliseconds(value: &str) -> Result<Duration> {
    value
        .parse::<u64>()
        .map(Duration::from_millis)
        .map_err(|_| usage())
}

fn timed_out() -> Error {
    Error {
        code: 2,
        text: "wait timed out".to_owned(),
    }
}

/// Bound Hello for an already running daemon as well as the later status reads.
/// Remote targets never launch a local daemon; a failed dial stays failed.
fn assured(target: &Target, hello: &ClientHello, required: u64) -> Result<Connection> {
    let c = target.connect(hello).map_err(fail)?;
    if c.negotiated.features & required != required {
        return Err(fail(
            "krilld does not support this command; update the daemon",
        ));
    }
    c.stream
        .set_read_timeout(Some(super::IO_TIMEOUT))
        .map_err(fail)?;
    c.stream
        .set_write_timeout(Some(super::IO_TIMEOUT))
        .map_err(fail)?;
    Ok(c)
}

fn connection(
    target: &Target,
    required: u64,
    start: Instant,
    limit: Option<Duration>,
) -> Result<Connection> {
    let hello = daemon::client_hello(ClientRole::Cli, "krill wait");
    let result = if let Some(limit) = limit {
        match target.dial(&hello, limit.min(super::IO_TIMEOUT)) {
            Ok(c) if c.negotiated.features & required == required => Ok(c),
            Ok(_) => Err(fail(
                "krilld does not support this command; update the daemon",
            )),
            Err(e) if daemon::is_absent(&e) => assured(target, &hello, required),
            Err(e) => Err(fail(e)),
        }
    } else {
        assured(target, &hello, required)
    };
    if limit.is_some_and(|t| start.elapsed() >= t) {
        return Err(timed_out());
    }
    result
}

fn done_since(
    stream: &mut krill_proto::os::net::UnixStream,
    session: krill_proto::SessionId,
) -> Result<Option<u64>> {
    let Reply::States(states) = request(stream, &Request::States)? else {
        return Err(fail("unexpected states reply"));
    };
    Ok(states
        .into_iter()
        .find(|s| s.session == session && s.status.state == AgentState::Done)
        .map(|s| s.status.since_unix_ns))
}

fn pattern_probe(
    session: krill_proto::SessionId,
    features: u64,
    pattern: &Regex,
    seen: &mut Option<CaptureStamp>,
    mut send: impl FnMut(&Request) -> Result<Reply>,
) -> Result<bool> {
    let bytes = if features & FEAT_CAPTURE_SINCE != 0 {
        let Reply::CaptureSince { stamp, bytes } = send(&Request::CaptureSince {
            session,
            since: *seen,
        })?
        else {
            return Err(fail("unexpected capture-since reply"));
        };
        if stamp.session != session || (bytes.is_none() && *seen != Some(stamp)) {
            return Err(fail("invalid capture-since stamp"));
        }
        *seen = Some(stamp);
        bytes
    } else {
        let Reply::Captured { bytes, .. } = send(&Request::Capture {
            session,
            format: CaptureFormat::Plain,
        })?
        else {
            return Err(fail("unexpected capture reply"));
        };
        Some(bytes)
    };
    // An unchanged screen could only repeat the preceding unsuccessful match.
    Ok(bytes.is_some_and(|bytes| pattern.is_match(&String::from_utf8_lossy(&bytes))))
}

#[derive(Debug, Default)]
enum DoneBaseline {
    #[default]
    Uninitialized,
    SawNonDone,
    InitialDone(Option<u64>),
}

/// Tracks `--for done` completion strictly in daemon-clock space so remote host clock skew
/// or local NTP adjustments can never prevent a real turn completion from matching.
#[derive(Debug, Default)]
struct DoneTracker {
    baseline: DoneBaseline,
}

impl DoneTracker {
    fn needs_timestamp(&self, state: AgentState) -> bool {
        state == AgentState::Done && !matches!(self.baseline, DoneBaseline::SawNonDone)
    }

    fn observe(&mut self, state: AgentState, since: Option<u64>) -> bool {
        if state != AgentState::Done {
            self.baseline = DoneBaseline::SawNonDone;
            return false;
        }
        match self.baseline {
            DoneBaseline::Uninitialized => {
                self.baseline = DoneBaseline::InitialDone(since);
                false
            }
            DoneBaseline::SawNonDone => true,
            DoneBaseline::InitialDone(Some(initial_ns)) => since.is_some_and(|ns| ns != initial_ns),
            DoneBaseline::InitialDone(None) => since.is_some(),
        }
    }
}

fn required_features(options: &Options) -> u64 {
    FEAT_CONTROL
        | FEAT_WAIT_STATUS
        | if options.pattern.is_some() {
            FEAT_CLI
        } else {
            0
        }
        | if matches!(options.condition, Condition::State(AgentState::Done)) {
            FEAT_HOOK
        } else {
            0
        }
}

pub(super) fn run(args: &[OsString], target: &Target) -> Result<()> {
    if args.iter().any(|a| a == "--children") {
        return run_children(args, target);
    }
    let (session, args) = args.split_first().ok_or_else(usage)?;
    let session = id(session)?;
    let options = Options::parse(args)?;
    let start = Instant::now();
    let mut done_tracker = DoneTracker::default();
    // A zero timeout is an immediate condition probe, preserving MK-045 behavior.
    let limit = options.timeout.filter(|t| !t.is_zero());
    let mut c = connection(target, required_features(&options), start, limit)?;
    let mut capture_stamp = None;
    loop {
        if let Some(t) = limit {
            let remaining = t.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                return Err(timed_out());
            }
            let io = remaining.min(super::IO_TIMEOUT);
            c.stream.set_read_timeout(Some(io)).map_err(fail)?;
            c.stream.set_write_timeout(Some(io)).map_err(fail)?;
        }
        let matched = (|| {
            if let Some(pattern) = &options.pattern {
                return pattern_probe(
                    session,
                    c.negotiated.features,
                    pattern,
                    &mut capture_stamp,
                    |req| request(&mut c.stream, req),
                );
            }
            let Reply::WaitStatus { state, quiet_ms } =
                request(&mut c.stream, &Request::WaitStatus { session })?
            else {
                return Err(fail("unexpected wait status reply"));
            };
            let quiet = Duration::from_millis(quiet_ms) >= options.quiet;
            Ok(match options.condition {
                Condition::State(AgentState::Done) => {
                    let since = if done_tracker.needs_timestamp(state) {
                        done_since(&mut c.stream, session)?
                    } else {
                        None
                    };
                    done_tracker.observe(state, since)
                }
                Condition::State(target) => state == target,
                Condition::Idle => {
                    quiet && !matches!(state, AgentState::Working | AgentState::Unknown)
                }
                Condition::Quiet => quiet,
                Condition::Pattern => false, // handled by the capture path above
            })
        })();
        if limit.is_some_and(|t| start.elapsed() >= t) {
            return Err(timed_out());
        }
        if matched? {
            println!("{}\t{}", session.0, options.condition.name());
            return Ok(());
        }
        if options.timeout.is_some_and(|t| start.elapsed() >= t) {
            return Err(timed_out());
        }
        std::thread::sleep(
            options
                .timeout
                .map_or(POLL, |t| POLL.min(t.saturating_sub(start.elapsed()))),
        );
    }
}

fn run_children(args: &[OsString], target: &Target) -> Result<()> {
    let mut parent = None;
    let mut mode = None;
    let mut timeout = None;
    let mut json = false;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.to_str() {
            Some("--children") if mode.is_none() => {
                let val = it.next().and_then(|v| v.to_str()).ok_or_else(usage)?;
                mode = Some(match val {
                    "all" => WaitChildrenMode::All,
                    "any" => WaitChildrenMode::Any,
                    _ => return Err(usage()),
                });
            }
            Some("--parent") if parent.is_none() => {
                parent = Some(id(it.next().ok_or_else(usage)?)?);
            }
            Some("--timeout") if timeout.is_none() => {
                let raw = it.next().and_then(|v| v.to_str()).ok_or_else(usage)?;
                let secs = raw
                    .strip_suffix('s')
                    .unwrap_or(raw)
                    .parse::<f64>()
                    .map_err(|_| usage())?;
                timeout = Some(Duration::try_from_secs_f64(secs).map_err(|_| usage())?);
            }
            Some("--json") => json = true,
            Some(flag) if flag.starts_with("--") => return Err(usage()),
            _ if parent.is_none() => parent = Some(id(arg)?),
            _ => return Err(usage()),
        }
    }
    let mode = mode.ok_or_else(usage)?;
    let start = Instant::now();
    let limit = timeout.filter(|t| !t.is_zero());
    let mut c = connection(
        target,
        FEAT_CONTROL | FEAT_CLI | FEAT_WAIT_STATUS,
        start,
        limit,
    )?;
    loop {
        if let Some(t) = limit {
            let remaining = t.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                return Err(timed_out());
            }
            let io = remaining.min(super::IO_TIMEOUT);
            c.stream.set_read_timeout(Some(io)).map_err(fail)?;
            c.stream.set_write_timeout(Some(io)).map_err(fail)?;
        }
        let Reply::ChildrenStatus(reply) = request(
            &mut c.stream,
            &Request::WaitChildren(WaitChildrenRequest { parent, mode }),
        )?
        else {
            return Err(fail("unexpected wait-children reply"));
        };
        if reply.settled {
            if json {
                let rows: Vec<_> = reply
                    .children
                    .iter()
                    .map(|ch| {
                        serde_json::json!({
                            "session": ch.session.0,
                            "state": state_name(ch.state),
                            "exited": ch.exited,
                            "outlive_parent": ch.outlive_parent,
                            "quiet_ms": ch.quiet_ms,
                        })
                    })
                    .collect();
                let out = serde_json::to_string_pretty(&serde_json::json!({
                    "parent": reply.parent.0,
                    "settled": reply.settled,
                    "children": rows,
                }))
                .map_err(fail)?;
                println!("{out}");
            } else {
                println!(
                    "{}\tchildren:{}\tsettled",
                    reply.parent.0,
                    reply.children.len()
                );
            }
            return Ok(());
        }
        if timeout.is_some_and(|t| start.elapsed() >= t) {
            return Err(timed_out());
        }
        std::thread::sleep(timeout.map_or(POLL, |t| POLL.min(t.saturating_sub(start.elapsed()))));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use krill_proto::{
        SessionId,
        screen::{Revision, Seq},
    };

    #[test]
    fn pattern_stamp_is_negotiated_and_scope_checked() {
        let session = SessionId(7);
        let stamp = CaptureStamp {
            session,
            revision: Revision(1),
            seq: Seq(8),
        };
        let pattern = Regex::new("ready").unwrap();
        let mut seen = None;
        assert!(
            !pattern_probe(session, FEAT_CAPTURE_SINCE, &pattern, &mut seen, |req| {
                assert_eq!(
                    req,
                    &Request::CaptureSince {
                        session,
                        since: None
                    }
                );
                Ok(Reply::CaptureSince {
                    stamp,
                    bytes: Some(b"waiting".to_vec()),
                })
            })
            .unwrap()
        );
        assert!(
            !pattern_probe(session, FEAT_CAPTURE_SINCE, &pattern, &mut seen, |req| {
                assert_eq!(
                    req,
                    &Request::CaptureSince {
                        session,
                        since: Some(stamp)
                    }
                );
                Ok(Reply::CaptureSince { stamp, bytes: None })
            })
            .unwrap()
        );
        assert!(
            pattern_probe(session, FEAT_CAPTURE_SINCE, &pattern, &mut seen, |_| {
                Ok(Reply::CaptureSince {
                    stamp: CaptureStamp {
                        session: SessionId(8),
                        ..stamp
                    },
                    bytes: None,
                })
            })
            .is_err()
        );
        assert!(
            pattern_probe(session, 0, &pattern, &mut seen, |req| {
                assert_eq!(
                    req,
                    &Request::Capture {
                        session,
                        format: CaptureFormat::Plain
                    }
                );
                Ok(Reply::Captured {
                    seq: Seq(9),
                    bytes: b"ready".to_vec(),
                })
            })
            .unwrap()
        );
    }

    #[test]
    fn same_seq_resize_or_sync_revision_is_not_unchanged() {
        let session = SessionId(7);
        let mut seen = Some(CaptureStamp {
            session,
            revision: Revision(1),
            seq: Seq(8),
        });
        let stamp = CaptureStamp {
            session,
            revision: Revision(2),
            seq: Seq(8),
        };
        assert!(
            pattern_probe(
                session,
                FEAT_CAPTURE_SINCE,
                &Regex::new("ready").unwrap(),
                &mut seen,
                |_| {
                    Ok(Reply::CaptureSince {
                        stamp,
                        bytes: Some(b"ready".to_vec()),
                    })
                }
            )
            .unwrap()
        );
        assert_eq!(seen, Some(stamp));
    }

    #[test]
    fn parse_infers_pattern_and_quiet_when_for_is_omitted() {
        let os = |items: &[&str]| items.iter().map(OsString::from).collect::<Vec<_>>();

        let pat = Options::parse(&os(&["--pattern", "READY", "--timeout", "2s"])).unwrap();
        assert!(matches!(pat.condition, Condition::Pattern));
        assert_eq!(pat.pattern.as_ref().map(Regex::as_str), Some("READY"));
        assert_eq!(pat.timeout, Some(Duration::from_secs(2)));

        let quiet = Options::parse(&os(&["--quiet-ms", "500"])).unwrap();
        assert!(matches!(quiet.condition, Condition::Quiet));
        assert_eq!(quiet.quiet, Duration::from_millis(500));

        assert!(Options::parse(&os(&["--pattern", "READY", "--quiet-ms", "500"])).is_err());
        assert!(Options::parse(&os(&["--for", "done", "--pattern", "READY"])).is_err());
    }

    #[test]
    fn done_tracker_works_under_remote_clock_skew_and_requires_hook_feature() {
        let os = |items: &[&str]| items.iter().map(OsString::from).collect::<Vec<_>>();
        let done_opts = Options::parse(&os(&["--for", "done"])).unwrap();
        assert_ne!(required_features(&done_opts) & FEAT_HOOK, 0);
        let idle_opts = Options::parse(&os(&["--for", "idle"])).unwrap();
        assert_eq!(required_features(&idle_opts) & FEAT_HOOK, 0);

        // Remote daemon clock far behind local wall clock (e.g. 1_000ns vs 1e18ns):
        // 1. Working -> Done must match immediately without comparing to local SystemTime.
        let mut tracker = DoneTracker::default();
        assert!(!tracker.needs_timestamp(AgentState::Working));
        assert!(!tracker.observe(AgentState::Working, None));
        assert!(!tracker.needs_timestamp(AgentState::Done));
        assert!(tracker.observe(AgentState::Done, None));

        // 2. Initially Done(1_000) ignores stale Done(1_000), then matches on new Done(2_000).
        let mut tracker = DoneTracker::default();
        assert!(tracker.needs_timestamp(AgentState::Done));
        assert!(!tracker.observe(AgentState::Done, Some(1_000)));
        assert!(tracker.needs_timestamp(AgentState::Done));
        assert!(!tracker.observe(AgentState::Done, Some(1_000)));
        assert!(tracker.observe(AgentState::Done, Some(2_000)));

        // 3. Initially Done(1_000) -> Working -> Done(1_000) still matches via state transition.
        let mut tracker = DoneTracker::default();
        assert!(!tracker.observe(AgentState::Done, Some(1_000)));
        assert!(!tracker.observe(AgentState::Working, None));
        assert!(tracker.observe(AgentState::Done, Some(1_000)));
    }
}
