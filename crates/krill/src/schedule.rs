// Automation design reference: Orca (MIT, Copyright (c) 2026 Lovecast Inc.).
// Shared schedule/preset and automation control behavior; independently implemented for Krill.
//! MK-101: atomically edit daemon schedule configuration and inspect launch history.

use std::ffi::OsString;
use std::io::{self, Read as _, Write as _};
use std::path::Path;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use krill_proto::control::{FEAT_CONTROL, Reply, Request};
use krill_proto::daemon::{self, Paths};
use krill_proto::ipc::{self, ClientRole};
use krill_proto::schedule::{
    AutomationEventTrigger, AutomationIncomingEvent, EVENT_ONLY_SCHEDULE, FireEventRequest,
    FireEventResponse, Schedule, ScheduleOnce, SchedulePreset, Schedules, WAIT_MAX_DEADLINE_MS,
    WebhookFilter, WebhookFilterOp, WebhookSecrets, WebhookWhere, WorkspaceMode, build_preset_cron,
    hash_webhook_secret, is_valid_hook_id, matches_event, request_run_now, slugify_schedule_id,
};
use krill_proto::screen::Msg as _;

const MAX_SECRET_INPUT_BYTES: u64 = 4096;

const USAGE: &str = "usage: krill schedule|automations create|add [<id>|--id <id>] [--name <name>] [--cron|--schedule <expr> | --trigger <hourly|daily|weekdays|weekly|cron|rrule> [--time HH:MM] [--day 0..6]] [--once] [--by <unix-ms|iso8601|+duration>] [--on-event <kind:spec>] [--webhook-secret-env <var>|--webhook-secret-stdin] [--clear-events] [--clear-once] [--cwd|--workdir|--repo|--workspace <path>] [--agent|--provider <profile> | -- <executable> [args...]] [--prompt <text>] [--extra-agent-args <args>|--clear-extra-agent-args] [--precheck <cmd>|--clear-precheck] [--precheck-timeout <seconds>] [--workspace-mode <reuse|isolate>] [--base-branch <branch>|--clear-base-branch] [--reuse-session|--fresh-session] [--missed-run-grace-minutes <minutes>] [--enabled|--disabled] [--json]; edit <id>|--id <id> accepts the same flags; set-webhook-secret <hook-id> --env <var>|--stdin [--json]; fire-event <kind> [--repo <owner/repo>] [--branch <branch>] [--hook-id <id>] [--from <actor>] [--channel <ch>] [--subject <text>] [--text <text>] [--key <id>] [--payload <json>] [--signature-env <var>] [--token-env <var>|--token-stdin] [--json]; show|enable|disable|run|remove|rm <id> [--json]; list|ls [--json]; runs [--id <id>] [--json]. Schedules use UTC.";

pub fn run(raw: &[OsString]) -> ExitCode {
    match execute(raw) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.kind() == io::ErrorKind::InvalidInput => {
            eprintln!("schedule: {e}");
            ExitCode::from(2)
        }
        Err(e) => {
            eprintln!("schedule: {e}");
            ExitCode::FAILURE
        }
    }
}

fn execute(raw: &[OsString]) -> io::Result<()> {
    let args = raw
        .iter()
        .map(|s| {
            s.to_str()
                .ok_or_else(|| usage_error("arguments must be UTF-8"))
        })
        .collect::<io::Result<Vec<_>>>()?;
    let dir = daemon::state_dir().ok_or_else(|| error("state directory unavailable"))?;
    execute_in(&dir, &args, true)
}

fn is_schedule_subcommand(arg: &str) -> bool {
    matches!(
        arg,
        "ls" | "list"
            | "runs"
            | "show"
            | "add"
            | "create"
            | "edit"
            | "rm"
            | "remove"
            | "enable"
            | "disable"
            | "run"
            | "fire-event"
            | "set-webhook-secret"
    )
}

fn execute_in(dir: &std::path::Path, args: &[&str], connect_daemon: bool) -> io::Result<()> {
    let mut stdin = io::stdin().lock();
    execute_in_with_io(
        dir,
        args,
        connect_daemon,
        &|name| std::env::var(name).ok(),
        &mut stdin,
    )
}

fn execute_in_with_io(
    dir: &std::path::Path,
    args: &[&str],
    connect_daemon: bool,
    env_lookup: &dyn Fn(&str) -> Option<String>,
    stdin: &mut dyn io::Read,
) -> io::Result<()> {
    // `--` 뒤 `<executable> [args...]`의 `--help`는 검색어가 아니라 해당 명령의 도움말 요청이 아니라
    // 스케줄 실행 대상의 인자이므로 도움말로 삼키지 않는다. `"help"`는 첫 인자일 때만, `-h`/`--help`는
    // 첫 인자이거나 유효한 서브커맨드의 두 번째 인자일 때만 도움말로 본다(예: `show help`는 ID `help`).
    let head = args.split(|a| *a == "--").next().unwrap_or(&[]);
    let wants_help = match head {
        [first] => matches!(*first, "-h" | "--help" | "help"),
        [first, second] => {
            matches!(*first, "-h" | "--help" | "help")
                || (is_schedule_subcommand(first) && matches!(*second, "-h" | "--help"))
        }
        _ => false,
    };
    if wants_help {
        println!("{USAGE}");
        return Ok(());
    }
    match args {
        ["list" | "ls"] => {
            let schedules = Schedules::load(dir)?;
            println!("{}", toml::to_string(&schedules).map_err(error)?);
        }
        ["list" | "ls", "--json"] => {
            let schedules = Schedules::load(dir)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&schedules.schedule).map_err(error)?
            );
        }
        ["show", id] | ["show", id, "--json"] | ["show", "--json", id] if *id != "--json" => {
            let json = args.contains(&"--json");
            let schedules = Schedules::load(dir)?;
            let Some(target) = schedules.schedule.iter().find(|s| s.id == *id) else {
                return Err(error("unknown schedule ID"));
            };
            if json {
                println!("{}", serde_json::to_string_pretty(target).map_err(error)?);
            } else {
                println!("{}", toml::to_string(target).map_err(error)?);
            }
        }
        ["enable", id] | ["enable", id, "--json"] | ["enable", "--json", id] if *id != "--json" => {
            let json = args.contains(&"--json");
            set_enabled(dir, id, true, json)?;
        }
        ["disable", id] | ["disable", id, "--json"] | ["disable", "--json", id]
            if *id != "--json" =>
        {
            let json = args.contains(&"--json");
            set_enabled(dir, id, false, json)?;
        }
        ["runs", rest @ ..] => {
            let mut id = None;
            let mut json = false;
            let mut flags = rest.iter();
            while let Some(flag) = flags.next() {
                match *flag {
                    "--id" => id = Some(*flags.next().ok_or_else(|| usage_error(USAGE))?),
                    "--json" => json = true,
                    _ => return Err(usage_error(USAGE)),
                }
            }
            let mut runs = if json {
                krill_proto::schedule::load_coalesced_runs(dir)?
            } else {
                krill_proto::schedule::load_runs(dir)?
            };
            runs.retain(|run| id.is_none_or(|id| run.id == id));
            if json {
                println!("{}", serde_json::to_string_pretty(&runs).map_err(error)?);
            } else {
                for run in runs {
                    println!("{}", serde_json::to_string(&run).map_err(error)?);
                }
            }
        }
        ["add" | "create", rest @ ..] => {
            let _guard = Schedules::exclusive_edit(dir)?;
            let mut schedules = Schedules::load(dir)?;
            let (id, flags) = extract_id(rest)?;
            let (mut entry, parsed) = add(id.unwrap_or("automation"), &flags, env_lookup, stdin)?;
            if id.is_none() {
                let name = entry
                    .name
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| usage_error("create requires an ID or --name"))?;
                entry.id = slugify_schedule_id(
                    name,
                    &schedules
                        .schedule
                        .iter()
                        .map(|s| s.id.clone())
                        .collect::<Vec<_>>(),
                );
            }
            let id = &entry.id;
            if schedules.schedule.iter().any(|s| s.id == *id) {
                return Err(error(
                    "schedule ID already exists; remove it before replacing",
                ));
            }
            if let Some((hook_id, secret)) = parsed.webhook_secret {
                let mut secrets = WebhookSecrets::load(dir)?;
                secrets.insert(hook_id, secret);
                secrets.save(dir)?;
            }
            schedules.schedule.push(entry.clone());
            schedules.save(dir)?;
            if connect_daemon {
                // Activate the daemon so reservations work with the app closed.
                let paths = Paths::dev().map_err(error)?;
                daemon::connect(
                    &paths,
                    &daemon::client_hello(ClientRole::Cli, "mk-schedule"),
                )
                .map_err(|e| error(format!("schedule saved, daemon startup failed: {e}")))?;
            }
            if parsed.json {
                println!("{}", serde_json::to_string_pretty(&entry).map_err(error)?);
            } else {
                println!("saved {id} (UTC)");
            }
        }
        ["edit", rest @ ..] => {
            let (id, flags) = extract_id(rest)?;
            let id = id.ok_or_else(|| usage_error("edit requires an ID"))?;
            let _guard = Schedules::exclusive_edit(dir)?;
            let mut schedules = Schedules::load(dir)?;
            let Some(target) = schedules.schedule.iter_mut().find(|s| s.id == id) else {
                return Err(error("unknown schedule ID"));
            };
            let parsed = apply_edit(target, &flags, env_lookup, stdin)?;
            let updated = target.clone();
            if let Some((hook_id, secret)) = parsed.webhook_secret {
                let mut secrets = WebhookSecrets::load(dir)?;
                secrets.insert(hook_id, secret);
                secrets.save(dir)?;
            }
            schedules.save(dir)?;
            if parsed.json {
                println!("{}", serde_json::to_string_pretty(&updated).map_err(error)?);
            } else {
                println!("updated {id} (UTC)");
            }
        }
        ["set-webhook-secret", rest @ ..] => {
            set_webhook_secret(dir, rest, env_lookup, stdin)?;
        }
        ["run", id] | ["run", id, "--json"] | ["run", "--json", id] if *id != "--json" => {
            let json = args.contains(&"--json");
            let schedules = Schedules::load(dir)?;
            if !schedules.schedule.iter().any(|s| s.id == *id) {
                return Err(usage_error("unknown schedule ID"));
            }
            if connect_daemon {
                let paths = Paths::dev().map_err(|e| error(format!("daemon required: {e}")))?;
                daemon::connect(
                    &paths,
                    &daemon::client_hello(ClientRole::Cli, "mk-schedule"),
                )
                .map_err(|e| error(format!("daemon required: {e}")))?;
            }
            request_run_now(dir, id)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "id": id,
                        "triggered": true,
                    }))
                    .map_err(error)?
                );
            } else {
                println!("triggered {id}");
            }
        }
        ["fire-event", rest @ ..] => {
            let (req, json) = parse_fire_event_args(rest, env_lookup, stdin)?;
            let resp = if connect_daemon {
                send_fire_event_ipc(&req)?
            } else {
                evaluate_fire_event_local(dir, &req)?
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&resp).map_err(error)?);
            } else {
                println!(
                    "event {}:{} matched={} triggered={} skipped={} rejected_auth={}",
                    req.event.source,
                    req.event.event,
                    resp.matched_ids.len(),
                    resp.triggered_ids.len(),
                    resp.skipped_ids.len(),
                    resp.rejected_auth_ids.len(),
                );
            }
        }
        ["rm" | "remove", id]
        | ["rm" | "remove", id, "--json"]
        | ["rm" | "remove", "--json", id]
            if *id != "--json" =>
        {
            let json = args.contains(&"--json");
            let _guard = Schedules::exclusive_edit(dir)?;
            let mut schedules = Schedules::load(dir)?;
            let before = schedules.schedule.len();
            schedules.schedule.retain(|s| s.id != *id);
            if before == schedules.schedule.len() {
                return Err(error("unknown schedule ID"));
            }
            schedules.save(dir)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "id": id,
                        "removed": true,
                    }))
                    .map_err(error)?
                );
            } else {
                println!("removed {id}");
            }
        }
        _ => return Err(usage_error(USAGE)),
    }
    Ok(())
}

fn set_enabled(dir: &std::path::Path, id: &str, enabled: bool, json: bool) -> io::Result<()> {
    let _guard = Schedules::exclusive_edit(dir)?;
    let mut schedules = Schedules::load(dir)?;
    let Some(target) = schedules.schedule.iter_mut().find(|s| s.id == id) else {
        return Err(error("unknown schedule ID"));
    };
    target.enabled = enabled;
    let updated = target.clone();
    schedules.save(dir)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&updated).map_err(error)?);
    } else if enabled {
        println!("enabled {id}");
    } else {
        println!("disabled {id}");
    }
    Ok(())
}

fn extract_id<'a>(args: &[&'a str]) -> io::Result<(Option<&'a str>, Vec<&'a str>)> {
    let mut id = None;
    let mut flags = Vec::new();
    let mut args = args.iter().copied().peekable();
    if args.peek().is_some_and(|arg| !arg.starts_with('-')) {
        id = args.next();
    }
    while let Some(arg) = args.next() {
        if arg == "--" {
            flags.push(arg);
            flags.extend(args);
            break;
        }
        if arg == "--id" {
            if id.is_some() {
                return Err(usage_error("ID supplied more than once"));
            }
            id = Some(args.next().ok_or_else(|| usage_error(USAGE))?);
        } else {
            flags.push(arg);
            if matches!(
                arg,
                "--name"
                    | "--cron"
                    | "--schedule"
                    | "--trigger"
                    | "--time"
                    | "--day"
                    | "--cwd"
                    | "--workdir"
                    | "--repo"
                    | "--workspace"
                    | "--prompt"
                    | "--precheck"
                    | "--workspace-mode"
                    | "--agent"
                    | "--provider"
                    | "--extra-agent-args"
                    | "--precheck-timeout"
                    | "--base-branch"
                    | "--missed-run-grace-minutes"
                    | "--by"
                    | "--on-event"
                    | "--webhook-secret-env"
            ) {
                flags.push(args.next().ok_or_else(|| usage_error(USAGE))?);
            }
        }
    }
    Ok((id, flags))
}

struct ParsedEntryFlags {
    json: bool,
    webhook_secret: Option<(String, String)>,
}

fn read_secret_from_env(
    var_name: &str,
    flag: &str,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> io::Result<String> {
    if var_name.trim().is_empty() {
        return Err(usage_error(format!(
            "{flag} requires an environment variable name"
        )));
    }
    let raw = env_lookup(var_name)
        .ok_or_else(|| usage_error(format!("environment variable '{var_name}' is not set")))?;
    let trimmed = raw.trim_end_matches(['\r', '\n']);
    if trimmed.trim().is_empty() {
        return Err(usage_error(format!(
            "environment variable '{var_name}' is empty"
        )));
    }
    if u64::try_from(trimmed.len()).unwrap_or(u64::MAX) > MAX_SECRET_INPUT_BYTES {
        return Err(usage_error(format!(
            "secret from '{var_name}' exceeds maximum length"
        )));
    }
    Ok(trimmed.to_owned())
}

fn read_secret_from_stdin(stdin: &mut dyn io::Read, flag: &str) -> io::Result<String> {
    let mut raw = String::new();
    stdin
        .take(MAX_SECRET_INPUT_BYTES.saturating_add(1))
        .read_to_string(&mut raw)?;
    if u64::try_from(raw.len()).unwrap_or(u64::MAX) > MAX_SECRET_INPUT_BYTES {
        return Err(usage_error(format!("{flag} input exceeds maximum length")));
    }
    let trimmed = raw.trim_end_matches(['\r', '\n']);
    if trimmed.trim().is_empty() {
        return Err(usage_error(format!(
            "{flag} received empty secret on stdin"
        )));
    }
    Ok(trimmed.to_owned())
}

fn set_webhook_secret(
    dir: &std::path::Path,
    args: &[&str],
    env_lookup: &dyn Fn(&str) -> Option<String>,
    stdin: &mut dyn io::Read,
) -> io::Result<()> {
    let mut it = args.iter().copied();
    let hook_id = it.next().filter(|s| !s.starts_with('-')).ok_or_else(|| {
        usage_error("set-webhook-secret requires <hook-id> --env <VAR> | --stdin")
    })?;
    if !is_valid_hook_id(hook_id) {
        return Err(usage_error("invalid webhook hook_id"));
    }
    let mut env_var: Option<&str> = None;
    let mut from_stdin = false;
    let mut json = false;
    while let Some(arg) = it.next() {
        match arg {
            "--json" => json = true,
            "--stdin" | "--webhook-secret-stdin" => from_stdin = true,
            "--env" | "--webhook-secret-env" => {
                let var = it
                    .next()
                    .ok_or_else(|| usage_error(format!("{arg} requires a variable name")))?;
                if env_var.is_some() {
                    return Err(usage_error("webhook secret source supplied more than once"));
                }
                env_var = Some(var);
            }
            _ => {
                return Err(usage_error(format!(
                    "unknown set-webhook-secret option '{arg}'"
                )));
            }
        }
    }
    let secret = match (env_var, from_stdin) {
        (Some(var), false) => read_secret_from_env(var, "--env", env_lookup)?,
        (None, true) => read_secret_from_stdin(stdin, "--stdin")?,
        (Some(_), true) => {
            return Err(usage_error("--env and --stdin are mutually exclusive"));
        }
        (None, false) => {
            return Err(usage_error(
                "set-webhook-secret requires --env <VAR> or --stdin",
            ));
        }
    };
    let secret_hash = hash_webhook_secret(&secret);
    let _guard = Schedules::exclusive_edit(dir)?;
    let mut schedules = Schedules::load(dir)?;
    let mut updated_ids = Vec::new();
    for entry in &mut schedules.schedule {
        let mut changed = false;
        for trigger in &mut entry.triggers {
            if let AutomationEventTrigger::Webhook {
                hook_id: trigger_hook_id,
                secret_hash: slot,
                ..
            } = trigger
                && trigger_hook_id == hook_id
            {
                *slot = Some(secret_hash.clone());
                changed = true;
            }
        }
        if changed {
            updated_ids.push(entry.id.clone());
        }
    }
    let mut secrets = WebhookSecrets::load(dir)?;
    secrets.insert(hook_id.to_owned(), secret);
    secrets.save(dir)?;
    if !updated_ids.is_empty() {
        schedules.save(dir)?;
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "hook_id": hook_id,
                "secret_hash": secret_hash,
                "updated_schedules": updated_ids,
            }))
            .map_err(error)?
        );
    } else {
        println!(
            "saved webhook secret for {hook_id} (updated {} schedule(s))",
            updated_ids.len()
        );
    }
    Ok(())
}

fn add(
    id: &str,
    args: &[&str],
    env_lookup: &dyn Fn(&str) -> Option<String>,
    stdin: &mut dyn io::Read,
) -> io::Result<(Schedule, ParsedEntryFlags)> {
    let mut entry = Schedule {
        id: id.into(),
        cwd: std::env::current_dir()?
            .into_os_string()
            .into_string()
            .map_err(|_| error("cwd must be UTF-8"))?,
        ..Default::default()
    };
    let parsed = parse_entry_flags(&mut entry, args, env_lookup, stdin)?;
    entry.validate().map_err(usage_error)?;
    Ok((entry, parsed))
}

fn apply_edit(
    entry: &mut Schedule,
    args: &[&str],
    env_lookup: &dyn Fn(&str) -> Option<String>,
    stdin: &mut dyn io::Read,
) -> io::Result<ParsedEntryFlags> {
    if args.is_empty() || args.iter().all(|a| *a == "--json") {
        return Err(usage_error(USAGE));
    }
    let parsed = parse_entry_flags(entry, args, env_lookup, stdin)?;
    entry.validate().map_err(usage_error)?;
    Ok(parsed)
}

fn parse_entry_flags(
    entry: &mut Schedule,
    args: &[&str],
    env_lookup: &dyn Fn(&str) -> Option<String>,
    stdin: &mut dyn io::Read,
) -> io::Result<ParsedEntryFlags> {
    let mut json = false;
    let mut trigger = None;
    let mut time = None;
    let mut day = None;
    let mut expression = None;
    let mut saw_once = false;
    let mut by_raw: Option<&str> = None;
    let mut saw_on_event = false;
    let mut webhook_secret_raw: Option<String> = None;
    let mut args = args.iter().copied();
    while let Some(arg) = args.next() {
        match arg {
            "--" => {
                entry.command = args.map(str::to_owned).collect();
                entry.agent = None;
                break;
            }
            "--json" => json = true,
            "--isolate" | "--new-worktree" => entry.workspace_mode = WorkspaceMode::Isolate,
            "--no-new-worktree" | "--reuse" => entry.workspace_mode = WorkspaceMode::Reuse,
            "--enable" | "--enabled" => entry.enabled = true,
            "--disable" | "--disabled" => entry.enabled = false,
            "--reuse-session" => entry.reuse_session = true,
            "--fresh-session" => entry.reuse_session = false,
            "--clear-precheck" => entry.precheck = None,
            "--clear-extra-agent-args" => entry.extra_agent_args = None,
            "--clear-base-branch" => entry.base_branch = None,
            "--clear-events" => entry.triggers.clear(),
            "--clear-once" => {
                entry.once = None;
                saw_once = false;
                by_raw = None;
            }
            "--once" => saw_once = true,
            "--webhook-secret-stdin" => {
                if webhook_secret_raw.is_some() {
                    return Err(usage_error(
                        "--webhook-secret-env and --webhook-secret-stdin are mutually exclusive",
                    ));
                }
                webhook_secret_raw = Some(read_secret_from_stdin(stdin, "--webhook-secret-stdin")?);
            }
            flag @ ("--name"
            | "--cron"
            | "--schedule"
            | "--trigger"
            | "--time"
            | "--day"
            | "--cwd"
            | "--workdir"
            | "--repo"
            | "--workspace"
            | "--prompt"
            | "--precheck"
            | "--workspace-mode"
            | "--agent"
            | "--provider"
            | "--extra-agent-args"
            | "--precheck-timeout"
            | "--base-branch"
            | "--missed-run-grace-minutes"
            | "--by"
            | "--on-event"
            | "--webhook-secret-env") => {
                let value = args.next().ok_or_else(|| usage_error(USAGE))?;
                let optional = || (!value.trim().is_empty()).then(|| value.to_owned());
                match flag {
                    "--name" => entry.name = optional(),
                    "--cron" | "--schedule" => expression = Some(value),
                    "--trigger" => trigger = Some(value),
                    "--time" => time = Some(value),
                    "--day" => day = Some(value),
                    "--cwd" | "--workdir" | "--repo" | "--workspace" => {
                        entry.cwd = krill_proto::os::canonicalize(Path::new(value))?
                            .into_os_string()
                            .into_string()
                            .map_err(|_| error("cwd must be UTF-8"))?;
                    }
                    "--prompt" => entry.prompt = value.into(),
                    "--precheck" => {
                        if value.trim().is_empty() {
                            return Err(usage_error("empty precheck; use --clear-precheck"));
                        }
                        entry.precheck = optional();
                    }
                    "--workspace-mode" => {
                        entry.workspace_mode = match value {
                            "reuse" | "existing" => WorkspaceMode::Reuse,
                            "isolate" | "isolated" | "new_worktree" | "new_per_run" => {
                                WorkspaceMode::Isolate
                            }
                            _ => return Err(usage_error(USAGE)),
                        }
                    }
                    "--agent" | "--provider" => {
                        entry.agent = Some(value.into());
                        entry.command = vec![value.into()];
                    }
                    "--extra-agent-args" => entry.extra_agent_args = optional(),
                    "--base-branch" => entry.base_branch = optional(),
                    "--precheck-timeout" => {
                        entry.precheck_timeout_secs = Some(value.parse().map_err(usage_error)?);
                    }
                    "--missed-run-grace-minutes" => {
                        entry.missed_run_grace_minutes = Some(value.parse().map_err(usage_error)?);
                    }
                    "--by" => {
                        saw_once = true;
                        by_raw = Some(value);
                    }
                    "--on-event" => {
                        let parsed = parse_event_trigger_spec(value)?;
                        entry.triggers.push(parsed);
                        saw_on_event = true;
                    }
                    "--webhook-secret-env" => {
                        if webhook_secret_raw.is_some() {
                            return Err(usage_error(
                                "--webhook-secret-env and --webhook-secret-stdin are mutually exclusive",
                            ));
                        }
                        webhook_secret_raw = Some(read_secret_from_env(
                            value,
                            "--webhook-secret-env",
                            env_lookup,
                        )?);
                    }
                    _ => return Err(usage_error(USAGE)),
                }
            }
            _ => return Err(usage_error(USAGE)),
        }
    }
    let webhook_secret = if let Some(secret) = webhook_secret_raw {
        let hash = hash_webhook_secret(&secret);
        let mut bound_hook_id = None;
        for trig in &mut entry.triggers {
            if let AutomationEventTrigger::Webhook {
                hook_id,
                secret_hash,
                ..
            } = trig
            {
                *secret_hash = Some(hash.clone());
                bound_hook_id = Some(hook_id.clone());
            }
        }
        let hook_id = bound_hook_id.ok_or_else(|| {
            usage_error(
                "--webhook-secret-env/--webhook-secret-stdin requires a webhook trigger (--on-event webhook:<id>)",
            )
        })?;
        Some((hook_id, secret))
    } else {
        None
    };
    let explicit_schedule = trigger.is_some() || expression.is_some();
    if let Some(trigger) = trigger {
        let preset = match trigger {
            "hourly" => SchedulePreset::Hourly,
            "daily" => SchedulePreset::Daily,
            "weekdays" => SchedulePreset::Weekdays,
            "weekly" => SchedulePreset::Weekly,
            "cron" | "rrule" => SchedulePreset::Custom,
            _ => return Err(usage_error("invalid trigger")),
        };
        if (time.is_some() && matches!(preset, SchedulePreset::Hourly | SchedulePreset::Custom))
            || (day.is_some() && preset != SchedulePreset::Weekly)
        {
            return Err(usage_error(
                "--time requires daily/weekdays/weekly; --day requires weekly",
            ));
        }
        if preset == SchedulePreset::Custom {
            entry.cron = expression
                .ok_or_else(|| usage_error("cron/rrule trigger requires --schedule"))?
                .into();
        } else {
            if expression.is_some() {
                return Err(usage_error(
                    "preset trigger and explicit schedule are mutually exclusive",
                ));
            }
            let (hour, minute) = time
                .unwrap_or("09:00")
                .split_once(':')
                .ok_or_else(|| usage_error("time must be HH:MM"))?;
            let hour = hour.parse::<u8>().map_err(usage_error)?;
            let minute = if preset == SchedulePreset::Hourly {
                0
            } else {
                minute.parse::<u8>().map_err(usage_error)?
            };
            let weekday = match day.unwrap_or("1").to_ascii_lowercase().as_str() {
                "sun" | "sunday" => 0,
                "mon" | "monday" => 1,
                "tue" | "tuesday" => 2,
                "wed" | "wednesday" => 3,
                "thu" | "thursday" => 4,
                "fri" | "friday" => 5,
                "sat" | "saturday" => 6,
                n => n.parse().map_err(usage_error)?,
            };
            entry.cron = build_preset_cron(preset, hour, minute, weekday).map_err(usage_error)?;
        }
    } else {
        if time.is_some() || day.is_some() {
            return Err(usage_error("--time/--day requires --trigger"));
        }
        if let Some(expr) = expression {
            entry.cron = expr.into();
        }
    }
    if saw_once {
        let now_ms = current_time_ms()?;
        if entry.created_at_ms.is_none() {
            entry.created_at_ms = Some(now_ms);
        }
        let by_ms = match by_raw {
            Some(raw) => Some(parse_by_timestamp(raw, now_ms)?),
            None => entry.once.as_ref().and_then(|o| o.by_ms),
        };
        entry.once = Some(ScheduleOnce { by_ms });
        if !explicit_schedule {
            entry.cron = EVENT_ONLY_SCHEDULE.into();
        }
    } else if saw_on_event && !explicit_schedule && entry.cron.is_empty() {
        entry.cron = EVENT_ONLY_SCHEDULE.into();
    }
    Ok(ParsedEntryFlags {
        json,
        webhook_secret,
    })
}

fn current_time_ms() -> io::Result<u64> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(error)?
        .as_millis();
    u64::try_from(millis).map_err(error)
}

/// Parses `--by <unix-ms|iso8601|+duration>` into a future UTC Unix millisecond timestamp.
pub(crate) fn parse_by_timestamp(raw: &str, now_ms: u64) -> io::Result<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(usage_error("--by requires a timestamp or +duration"));
    }
    let ts_ms = if let Some(dur) = trimmed.strip_prefix('+') {
        let delta = parse_duration_ms(dur)?;
        now_ms
            .checked_add(delta)
            .ok_or_else(|| usage_error("--by duration overflow"))?
    } else if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        trimmed
            .parse::<u64>()
            .map_err(|_| usage_error("invalid unix-ms timestamp for --by"))?
    } else {
        parse_iso8601_utc_ms(trimmed)?
    };
    if ts_ms <= now_ms {
        return Err(usage_error("--by time must be in the future"));
    }
    if ts_ms > now_ms.saturating_add(WAIT_MAX_DEADLINE_MS) {
        return Err(usage_error("--by must be within 365 days"));
    }
    Ok(ts_ms)
}

fn parse_duration_ms(raw: &str) -> io::Result<u64> {
    if raw.is_empty() {
        return Err(usage_error("empty duration; expected e.g. +30m, +2h, +7d"));
    }
    let mut total: u64 = 0;
    let mut rest = raw;
    while !rest.is_empty() {
        let num_end = rest
            .find(|c: char| !c.is_ascii_digit())
            .ok_or_else(|| usage_error("duration requires a unit (ms, s, m, h, d, w)"))?;
        if num_end == 0 {
            return Err(usage_error("invalid duration format"));
        }
        let (num_str, after_num) = rest
            .split_at_checked(num_end)
            .ok_or_else(|| usage_error("invalid duration format"))?;
        let num = num_str
            .parse::<u64>()
            .map_err(|_| usage_error("invalid duration value"))?;
        let unit_end = after_num
            .find(|c: char| c.is_ascii_digit())
            .unwrap_or(after_num.len());
        let (unit, tail) = after_num
            .split_at_checked(unit_end)
            .ok_or_else(|| usage_error("invalid duration format"))?;
        rest = tail;
        let mult: u64 = match unit {
            "ms" => 1,
            "s" => 1_000,
            "m" => 60 * 1_000,
            "h" => 60 * 60 * 1_000,
            "d" => 24 * 60 * 60 * 1_000,
            "w" => 7 * 24 * 60 * 60 * 1_000,
            _ => {
                return Err(usage_error(format!(
                    "unsupported duration unit '{unit}' (use ms, s, m, h, d, w)"
                )));
            }
        };
        let add = num
            .checked_mul(mult)
            .ok_or_else(|| usage_error("duration overflow"))?;
        total = total
            .checked_add(add)
            .ok_or_else(|| usage_error("duration overflow"))?;
    }
    if total == 0 {
        return Err(usage_error("duration must be positive"));
    }
    Ok(total)
}

/// Parses ISO-8601 UTC/offset timestamps (`YYYY-MM-DD`, `YYYY-MM-DDTHH:MMZ`,
/// `YYYY-MM-DDTHH:MM:SSZ`, `YYYY-MM-DDTHH:MM:SS.sssZ`, or `+HH:MM`/`-HH:MM`).
fn parse_iso8601_utc_ms(raw: &str) -> io::Result<u64> {
    let invalid_iso =
        || usage_error("invalid --by timestamp (use unix-ms, ISO-8601, or +duration)");
    let (date_part, time_part) = match raw.split_once('T').or_else(|| raw.split_once('t')) {
        Some((d, t)) => (d, Some(t)),
        None => (raw, None),
    };
    let mut date_it = date_part.split('-');
    let year: i64 = date_it
        .next()
        .ok_or_else(invalid_iso)?
        .parse()
        .map_err(|_| invalid_iso())?;
    let month: u32 = date_it
        .next()
        .ok_or_else(invalid_iso)?
        .parse()
        .map_err(|_| invalid_iso())?;
    let day: u32 = date_it
        .next()
        .ok_or_else(invalid_iso)?
        .parse()
        .map_err(|_| invalid_iso())?;
    if date_it.next().is_some()
        || !(1970..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
    {
        return Err(invalid_iso());
    }
    let max_day = days_in_month(year, month);
    if day > max_day {
        return Err(invalid_iso());
    }
    let (hour, minute, second, millis, tz_offset_secs): (u32, u32, u32, u64, i64) =
        if let Some(t) = time_part {
            let (clock, tz_secs) =
                if let Some(stripped) = t.strip_suffix('Z').or_else(|| t.strip_suffix('z')) {
                    (stripped, 0_i64)
                } else if let Some((c, off)) = t.rsplit_once('+') {
                    (c, parse_tz_offset_secs(off, 1)?)
                } else if let Some((c, off)) = t.rsplit_once('-') {
                    (c, parse_tz_offset_secs(off, -1)?)
                } else {
                    return Err(invalid_iso());
                };
            let (hms, frac_ms) = match clock.split_once('.') {
                Some((hms, frac)) => {
                    if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
                        return Err(invalid_iso());
                    }
                    let mut padded = frac.chars().take(3).collect::<String>();
                    while padded.len() < 3 {
                        padded.push('0');
                    }
                    let ms = padded.parse::<u64>().map_err(|_| invalid_iso())?;
                    (hms, ms)
                }
                None => (clock, 0),
            };
            let mut hms_it = hms.split(':');
            let h: u32 = hms_it
                .next()
                .ok_or_else(invalid_iso)?
                .parse()
                .map_err(|_| invalid_iso())?;
            let m: u32 = hms_it
                .next()
                .ok_or_else(invalid_iso)?
                .parse()
                .map_err(|_| invalid_iso())?;
            let s: u32 = match hms_it.next() {
                Some(sec) => sec.parse().map_err(|_| invalid_iso())?,
                None => 0,
            };
            if hms_it.next().is_some() || h > 23 || m > 59 || s > 59 {
                return Err(invalid_iso());
            }
            (h, m, s, frac_ms, tz_secs)
        } else {
            (0, 0, 0, 0, 0)
        };

    let days = days_from_civil(year, month, day);
    let secs = days
        .checked_mul(86_400)
        .and_then(|v| {
            v.checked_add(i64::from(hour) * 3_600 + i64::from(minute) * 60 + i64::from(second))
        })
        .and_then(|v| v.checked_sub(tz_offset_secs))
        .ok_or_else(invalid_iso)?;
    if secs < 0 {
        return Err(invalid_iso());
    }
    let secs_u64 = u64::try_from(secs).map_err(|_| invalid_iso())?;
    secs_u64
        .checked_mul(1_000)
        .and_then(|v| v.checked_add(millis))
        .ok_or_else(invalid_iso)
}

fn parse_tz_offset_secs(raw: &str, sign: i64) -> io::Result<i64> {
    let invalid_tz = || usage_error("invalid timezone offset in --by");
    let (h_str, m_str) = raw.split_once(':').ok_or_else(invalid_tz)?;
    let h: i64 = h_str.parse().map_err(|_| invalid_tz())?;
    let m: i64 = m_str.parse().map_err(|_| invalid_tz())?;
    if !(0..=23).contains(&h) || !(0..=59).contains(&m) {
        return Err(invalid_tz());
    }
    Ok(sign * (h * 3_600 + m * 60))
}

const fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

const fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Howard Hinnant's civil-date-to-days-since-Unix-epoch algorithm.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Parses `--on-event <kind:spec>` (with optional `,key=value` filter qualifiers) into an [`AutomationEventTrigger`].
pub(crate) fn parse_event_trigger_spec(raw: &str) -> io::Result<AutomationEventTrigger> {
    let trimmed = raw.trim();
    let mut parts = trimmed.split(',');
    let head = parts
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| usage_error("--on-event requires <kind:spec>"))?;
    let (kind_raw, spec_raw) = head.split_once(':').ok_or_else(|| {
        usage_error(
            "--on-event expects <kind:spec>, e.g. github:pr_merged, webhook:my-hook, slack:ops",
        )
    })?;
    let kind = kind_raw.trim().to_ascii_lowercase();
    let spec = spec_raw.trim();
    if spec.is_empty() {
        return Err(usage_error("--on-event spec cannot be empty"));
    }

    let mut kv: Vec<(&str, &str)> = Vec::new();
    for pair in parts {
        let pair = pair.trim();
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').ok_or_else(|| {
            usage_error(format!(
                "invalid --on-event filter '{pair}' (expected key=value)"
            ))
        })?;
        kv.push((k.trim(), v.trim()));
    }

    match kind.as_str() {
        "github" => {
            let mut repo = None;
            let mut branch = None;
            let mut from = None;
            for (k, v) in kv {
                match k {
                    "repo" => repo = Some(v.to_owned()),
                    "branch" => branch = Some(v.to_owned()),
                    "from" => from = Some(v.to_owned()),
                    _ => return Err(usage_error(format!("unknown github trigger filter '{k}'"))),
                }
            }
            Ok(AutomationEventTrigger::Github {
                event: spec.to_owned(),
                repo,
                branch,
                from,
            })
        }
        "google" | "gmail" | "calendar" => {
            let mut from = None;
            let mut subject = None;
            for (k, v) in kv {
                match k {
                    "from" => from = Some(v.to_owned()),
                    "subject" => subject = Some(v.to_owned()),
                    _ => return Err(usage_error(format!("unknown google trigger filter '{k}'"))),
                }
            }
            let event = if kind == "gmail" && !spec.contains('.') {
                format!("gmail.{spec}")
            } else if kind == "calendar" && !spec.contains('.') {
                format!("calendar.{spec}")
            } else {
                spec.to_owned()
            };
            Ok(AutomationEventTrigger::Google {
                event,
                from,
                subject,
            })
        }
        "webhook" => {
            let mut secret_hash = None;
            let mut contains = None;
            let mut clauses = Vec::new();
            for (k, v) in kv {
                match k {
                    "secret-hash" | "secret_hash" => secret_hash = Some(v.to_owned()),
                    "contains" => contains = Some(v.to_owned()),
                    "where" => {
                        let (path, expected) = v.split_once('=').ok_or_else(|| {
                            usage_error("webhook where filter expects path=value")
                        })?;
                        clauses.push(WebhookWhere {
                            path: path.trim().to_owned(),
                            op: WebhookFilterOp::Eq,
                            value: Some(expected.trim().to_owned()),
                            values: Vec::new(),
                        });
                    }
                    _ => return Err(usage_error(format!("unknown webhook trigger filter '{k}'"))),
                }
            }
            let filter = if contains.is_some() || !clauses.is_empty() {
                Some(WebhookFilter { contains, clauses })
            } else {
                None
            };
            Ok(AutomationEventTrigger::Webhook {
                hook_id: spec.to_owned(),
                secret_hash,
                filter,
            })
        }
        other => {
            let mut channel = Some(spec.trim_start_matches('#').to_owned());
            let mut from = None;
            let mut contains = None;
            for (k, v) in kv {
                match k {
                    "channel" => channel = Some(v.trim_start_matches('#').to_owned()),
                    "from" => from = Some(v.to_owned()),
                    "contains" => contains = Some(v.to_owned()),
                    _ => {
                        return Err(usage_error(format!(
                            "unknown connector trigger filter '{k}'"
                        )));
                    }
                }
            }
            Ok(AutomationEventTrigger::Connector {
                source: other.to_owned(),
                channel,
                from,
                contains,
            })
        }
    }
}

fn parse_fire_event_args(
    args: &[&str],
    env_lookup: &dyn Fn(&str) -> Option<String>,
    stdin: &mut dyn io::Read,
) -> io::Result<(FireEventRequest, bool)> {
    let mut it = args.iter().copied();
    let kind_arg = it.next().filter(|s| !s.starts_with('-')).ok_or_else(|| {
        usage_error("fire-event requires <kind>, e.g. github:pr_merged or webhook:<id>")
    })?;
    let mut repo = None;
    let mut branch = None;
    let mut hook_id = None;
    let mut actor = None;
    let mut channel = None;
    let mut subject = None;
    let mut text = None;
    let mut key = None;
    let mut explicit_event = None;
    let mut payload_json = None;
    let mut signature = None;
    let mut bearer_token = None;
    let mut json = false;

    while let Some(arg) = it.next() {
        match arg {
            "--json" => json = true,
            "--token-stdin" => {
                if bearer_token.is_some() {
                    return Err(usage_error(
                        "bearer token supplied more than once (use one of --token-env, --token-stdin, or --token)",
                    ));
                }
                bearer_token = Some(read_secret_from_stdin(stdin, "--token-stdin")?);
            }
            flag @ ("--repo" | "--branch" | "--hook-id" | "--from" | "--actor" | "--channel"
            | "--subject" | "--text" | "--key" | "--event" | "--payload"
            | "--signature" | "--signature-env" | "--token" | "--bearer"
            | "--token-env") => {
                let val = it
                    .next()
                    .ok_or_else(|| usage_error(format!("{flag} requires a value")))?;
                match flag {
                    "--repo" => repo = Some(val.to_owned()),
                    "--branch" => branch = Some(val.to_owned()),
                    "--hook-id" => hook_id = Some(val.to_owned()),
                    "--from" | "--actor" => actor = Some(val.to_owned()),
                    "--channel" => channel = Some(val.trim_start_matches('#').to_owned()),
                    "--subject" => subject = Some(val.to_owned()),
                    "--text" => text = Some(val.to_owned()),
                    "--key" => key = Some(val.to_owned()),
                    "--event" => explicit_event = Some(val.to_owned()),
                    "--payload" => {
                        serde_json::from_str::<serde_json::Value>(val)
                            .map_err(|e| usage_error(format!("invalid JSON for --payload: {e}")))?;
                        payload_json = Some(val.to_owned());
                    }
                    "--signature" => {
                        if signature.is_some() {
                            return Err(usage_error(
                                "signature supplied more than once (use --signature-env or --signature)",
                            ));
                        }
                        signature = Some(val.to_owned());
                    }
                    "--signature-env" => {
                        if signature.is_some() {
                            return Err(usage_error(
                                "signature supplied more than once (use --signature-env or --signature)",
                            ));
                        }
                        signature = Some(read_secret_from_env(val, "--signature-env", env_lookup)?);
                    }
                    "--token" | "--bearer" => {
                        if bearer_token.is_some() {
                            return Err(usage_error(
                                "bearer token supplied more than once (use one of --token-env, --token-stdin, or --token)",
                            ));
                        }
                        bearer_token = Some(val.to_owned());
                    }
                    "--token-env" => {
                        if bearer_token.is_some() {
                            return Err(usage_error(
                                "bearer token supplied more than once (use one of --token-env, --token-stdin, or --token)",
                            ));
                        }
                        bearer_token = Some(read_secret_from_env(val, "--token-env", env_lookup)?);
                    }
                    _ => return Err(usage_error(USAGE)),
                }
            }
            _ => return Err(usage_error(format!("unknown fire-event option '{arg}'"))),
        }
    }

    let (source, event) = if let Some((src, ev)) = kind_arg.split_once(':') {
        let src_lower = src.trim().to_ascii_lowercase();
        let ev_trim = ev.trim();
        if src_lower.is_empty() || ev_trim.is_empty() {
            return Err(usage_error(
                "fire-event <kind> cannot have empty source or event",
            ));
        }
        if src_lower == "webhook" {
            if hook_id.is_none() {
                hook_id = Some(ev_trim.to_owned());
            }
            (
                src_lower,
                explicit_event.unwrap_or_else(|| "call".to_owned()),
            )
        } else {
            (
                src_lower,
                explicit_event.unwrap_or_else(|| ev_trim.to_owned()),
            )
        }
    } else {
        let src_lower = kind_arg.trim().to_ascii_lowercase();
        if src_lower == "webhook" {
            if hook_id.is_none() {
                return Err(usage_error(
                    "webhook fire-event requires webhook:<id> or --hook-id <id>",
                ));
            }
            (
                src_lower,
                explicit_event.unwrap_or_else(|| "call".to_owned()),
            )
        } else {
            let ev = explicit_event.unwrap_or_else(|| "message".to_owned());
            (src_lower, ev)
        }
    };

    let raw_body = payload_json.as_ref().map(|s| s.as_bytes().to_vec());
    let req = FireEventRequest {
        event: AutomationIncomingEvent {
            key,
            source,
            event,
            occurred_at_ms: current_time_ms()?,
            repo,
            branch,
            channel,
            actor,
            subject,
            hook_id,
            text,
            payload_json,
        },
        raw_body,
        signature,
        bearer_token,
    };
    Ok((req, json))
}

fn send_fire_event_ipc(req: &FireEventRequest) -> io::Result<FireEventResponse> {
    let paths = Paths::dev().map_err(|e| error(format!("daemon required: {e}")))?;
    let mut hello = daemon::client_hello(ClientRole::Cli, "mk-schedule-event");
    hello.features = FEAT_CONTROL;
    let mut conn =
        daemon::connect(&paths, &hello).map_err(|e| error(format!("daemon required: {e}")))?;
    let frame = Request::FireAutomationEvent(req.clone())
        .encode()
        .map_err(error)?;
    conn.stream.write_all(&frame)?;
    let (kind, body) = ipc::read_frame(&mut conn.stream)
        .map_err(error)?
        .ok_or_else(|| error("daemon closed connection before replying"))?;
    match Reply::decode(kind, &body).map_err(error)? {
        Reply::AutomationEventFired(resp) => Ok(resp),
        Reply::Failed(failure) => Err(error(failure)),
        _ => Err(error("unexpected reply from daemon")),
    }
}

fn evaluate_fire_event_local(
    dir: &std::path::Path,
    req: &FireEventRequest,
) -> io::Result<FireEventResponse> {
    let schedules = Schedules::load(dir)?;
    let mut resp = FireEventResponse::default();
    for entry in schedules.schedule {
        if !entry.enabled || entry.triggers.is_empty() {
            continue;
        }
        if entry
            .triggers
            .iter()
            .any(|trigger| matches_event(trigger, &req.event))
        {
            resp.matched_ids.push(entry.id.clone());
            resp.triggered_ids.push(entry.id);
        }
    }
    Ok(resp)
}

fn error(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

fn usage_error(e: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn automation_aliases_name_ids_presets_and_new_flags_roundtrip() {
        let dir = std::env::temp_dir().join(format!("r504-cli-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let flags = [
            "create",
            "--name",
            "Daily Audit",
            "--provider",
            "claude",
            "--trigger",
            "weekly",
            "--time",
            "08:35",
            "--day",
            "friday",
            "--extra-agent-args",
            "--model 'two words'",
            "--base-branch",
            "dev",
            "--precheck-timeout",
            "123",
            "--missed-run-grace-minutes",
            "720",
            "--disabled",
            "--json",
        ];
        execute_in(&dir, &flags, false).unwrap();
        execute_in(&dir, &flags, false).unwrap();
        let saved = Schedules::load(&dir).unwrap();
        assert_eq!(saved.schedule[0].id, "daily-audit");
        assert_eq!(saved.schedule[1].id, "daily-audit-2");
        let entry = &saved.schedule[0];
        assert_eq!(entry.name.as_deref(), Some("Daily Audit"));
        assert_eq!(entry.cron, "35 8 * * 5");
        assert_eq!(entry.agent.as_deref(), Some("claude"));
        assert_eq!(entry.precheck_timeout_secs, Some(123));
        assert_eq!(entry.missed_run_grace_minutes, Some(720));
        assert!(!entry.enabled);
        execute_in(
            &dir,
            &[
                "edit",
                "--id",
                "daily-audit",
                "--clear-extra-agent-args",
                "--clear-base-branch",
                "--reuse-session",
            ],
            false,
        )
        .unwrap();
        let saved = Schedules::load(&dir).unwrap();
        assert!(saved.schedule[0].reuse_session);
        assert!(saved.schedule[0].extra_agent_args.is_none());
        assert!(saved.schedule[0].base_branch.is_none());
        execute_in(&dir, &["ls", "--json"], false).unwrap();
        execute_in(&dir, &["runs", "--id", "daily-audit", "--json"], false).unwrap();
        execute_in(&dir, &["runs", "--id", "daily-audit"], false).unwrap();
        execute_in(&dir, &["remove", "daily-audit-2"], false).unwrap();
        assert!(
            execute_in(
                &dir,
                &[
                    "create",
                    "--name",
                    "bad",
                    "--agent",
                    "claude",
                    "--trigger",
                    "hourly",
                    "--time",
                    "09:00"
                ],
                false
            )
            .is_err()
        );
        assert!(
            execute_in(
                &dir,
                &[
                    "create",
                    "--name",
                    "bad",
                    "--agent",
                    "claude",
                    "--trigger",
                    "daily",
                    "--schedule",
                    "0 9 * * *"
                ],
                false
            )
            .is_err()
        );
        assert!(
            execute_in(
                &dir,
                &[
                    "create",
                    "--id",
                    "explicit",
                    "--agent",
                    "codex",
                    "--trigger",
                    "rrule",
                    "--schedule",
                    "FREQ=DAILY;BYHOUR=9",
                    "--fresh-session"
                ],
                false
            )
            .is_ok()
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn help_returns_usage_without_daemon() {
        let dir = std::env::temp_dir().join(format!("krill-sched-help-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        fs::create_dir_all(&dir).unwrap();
        assert!(execute_in(&dir, &["--help"], false).is_ok());
        assert!(execute_in(&dir, &["-h"], false).is_ok());
        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn schedule_add_edit_show_enable_disable_run_and_rm_preserve_fields() {
        let dir = std::env::temp_dir().join(format!("krill-sched-cli-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        fs::create_dir_all(&dir).unwrap();

        execute_in(
            &dir,
            &[
                "add",
                "nightly",
                "--cron",
                "0 2 * * *",
                "--workdir",
                dir.to_str().unwrap(),
                "--prompt",
                "check status",
                "--agent",
                "claude",
                "--json",
            ],
            false,
        )
        .unwrap();

        let loaded = Schedules::load(&dir).unwrap();
        assert_eq!(loaded.schedule.len(), 1);
        assert_eq!(loaded.schedule[0].id, "nightly");
        assert_eq!(loaded.schedule[0].command, vec!["claude"]);
        assert!(loaded.schedule[0].enabled);

        execute_in(&dir, &["show", "nightly", "--json"], false).unwrap();

        execute_in(
            &dir,
            &[
                "edit",
                "nightly",
                "--cron",
                "15 3 * * *",
                "--prompt",
                "updated prompt",
                "--precheck",
                "git status",
                "--new-worktree",
                "--disabled",
                "--json",
            ],
            false,
        )
        .unwrap();

        let edited = Schedules::load(&dir).unwrap();
        assert_eq!(edited.schedule[0].cron, "15 3 * * *");
        assert_eq!(edited.schedule[0].prompt, "updated prompt");
        assert_eq!(edited.schedule[0].precheck.as_deref(), Some("git status"));
        assert_eq!(edited.schedule[0].workspace_mode, WorkspaceMode::Isolate);
        assert!(!edited.schedule[0].enabled);

        execute_in(
            &dir,
            &[
                "edit",
                "nightly",
                "--clear-precheck",
                "--no-new-worktree",
                "--enabled",
            ],
            false,
        )
        .unwrap();
        let cleared = Schedules::load(&dir).unwrap();
        assert!(cleared.schedule[0].precheck.is_none());
        assert_eq!(cleared.schedule[0].workspace_mode, WorkspaceMode::Reuse);
        assert!(cleared.schedule[0].enabled);

        execute_in(&dir, &["disable", "nightly", "--json"], false).unwrap();
        assert!(!Schedules::load(&dir).unwrap().schedule[0].enabled);
        execute_in(&dir, &["enable", "nightly", "--json"], false).unwrap();
        assert!(Schedules::load(&dir).unwrap().schedule[0].enabled);

        execute_in(&dir, &["run", "nightly", "--json"], false).unwrap();
        assert_eq!(
            krill_proto::schedule::take_run_now(&dir).unwrap(),
            vec!["nightly"]
        );

        execute_in(&dir, &["rm", "nightly", "--json"], false).unwrap();
        assert!(Schedules::load(&dir).unwrap().schedule.is_empty());

        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn schedule_named_help_works_across_subcommands_and_unknown_subcommand_help_errors() {
        let dir = std::env::temp_dir().join(format!("krill-sched-id-help-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        fs::create_dir_all(&dir).unwrap();

        execute_in(
            &dir,
            &[
                "add",
                "help",
                "--cron",
                "0 9 * * *",
                "--workdir",
                dir.to_str().unwrap(),
                "--prompt",
                "check",
                "--agent",
                "claude",
            ],
            false,
        )
        .unwrap();
        execute_in(&dir, &["show", "help"], false).unwrap();
        execute_in(&dir, &["disable", "help"], false).unwrap();
        assert!(!Schedules::load(&dir).unwrap().schedule[0].enabled);
        execute_in(&dir, &["enable", "help"], false).unwrap();
        assert!(Schedules::load(&dir).unwrap().schedule[0].enabled);
        execute_in(&dir, &["remove", "help"], false).unwrap();
        assert!(Schedules::load(&dir).unwrap().schedule.is_empty());

        assert!(execute_in(&dir, &["bogus", "help"], false).is_err());
        assert!(execute_in(&dir, &["bogus", "--help"], false).is_err());
        assert!(execute_in(&dir, &["show", "--help"], false).is_ok());

        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn schedule_add_canonicalizes_cwd_without_verbatim_prefix() {
        let dir =
            std::env::temp_dir().join(format!("krill-sched-canon-cwd-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        fs::create_dir_all(&dir).unwrap();

        execute_in(
            &dir,
            &[
                "add",
                "canon",
                "--cron",
                "0 9 * * *",
                "--cwd",
                dir.to_str().unwrap(),
                "--prompt",
                "check",
                "--agent",
                "claude",
            ],
            false,
        )
        .unwrap();
        let saved = Schedules::load(&dir).unwrap();
        let cwd = &saved.schedule[0].cwd;
        assert!(
            !cwd.starts_with(r"\\?\"),
            "saved schedule cwd must never carry Windows verbatim prefix: {cwd}"
        );
        assert_eq!(
            Path::new(cwd),
            krill_proto::os::canonicalize(&dir).unwrap().as_path()
        );

        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn cli_once_by_on_event_clear_and_fire_event_flags() {
        let dir = std::env::temp_dir().join(format!("krill-sched-events-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        fs::create_dir_all(&dir).unwrap();

        // 1. Parse --by variants: +duration, unix-ms, ISO-8601, and reject past / >365d.
        let now_ms = 1_760_000_000_000_u64;
        assert_eq!(
            parse_by_timestamp("+2h30m", now_ms).unwrap(),
            now_ms + 150 * 60 * 1_000
        );
        assert_eq!(
            parse_by_timestamp(&(now_ms + 60_000).to_string(), now_ms).unwrap(),
            now_ms + 60_000
        );
        assert!(parse_by_timestamp(&now_ms.to_string(), now_ms).is_err());
        assert!(parse_by_timestamp("+400d", now_ms).is_err());
        // 2025-10-10T00:00:00Z = 1_760_054_400_000 ms (after now_ms = 1_760_000_000_000)
        assert_eq!(
            parse_by_timestamp("2025-10-10T00:00:00Z", now_ms).unwrap(),
            1_760_054_400_000
        );

        // 2. Create one-shot wait automation with --once, --by, and --on-event.
        execute_in(
            &dir,
            &[
                "create",
                "wait-pr",
                "--once",
                "--by",
                "+2h",
                "--on-event",
                "github:pr_merged,repo=craftowen/krill,branch=dev",
                "--agent",
                "claude",
                "--prompt",
                "deploy release",
                "--json",
            ],
            false,
        )
        .unwrap();
        let saved = Schedules::load(&dir).unwrap();
        assert_eq!(saved.schedule.len(), 1);
        let wait = &saved.schedule[0];
        assert_eq!(wait.id, "wait-pr");
        assert_eq!(wait.cron, EVENT_ONLY_SCHEDULE);
        assert!(wait.once.as_ref().and_then(|o| o.by_ms).is_some());
        assert_eq!(
            wait.triggers,
            vec![AutomationEventTrigger::Github {
                event: "pr_merged".into(),
                repo: Some("craftowen/krill".into()),
                branch: Some("dev".into()),
                from: None,
            }]
        );

        // 3. Secretless webhook schedule is rejected; supplying --webhook-secret-env saves hash + secret.
        assert!(
            execute_in(
                &dir,
                &[
                    "add",
                    "ops-hook-unauth",
                    "--on-event",
                    "webhook:deploy-prod,contains=release",
                    "--agent",
                    "codex",
                ],
                false,
            )
            .is_err(),
            "webhook trigger without secret must be rejected"
        );
        let mut empty_stdin = io::Cursor::new(Vec::<u8>::new());
        execute_in_with_io(
            &dir,
            &[
                "add",
                "ops-hook",
                "--on-event",
                "webhook:deploy-prod,contains=release",
                "--webhook-secret-env",
                "OPS_HOOK_SECRET",
                "--on-event",
                "slack:#ops,from=owen",
                "--agent",
                "codex",
                "--prompt",
                "check deploy",
            ],
            false,
            &|var| (var == "OPS_HOOK_SECRET").then(|| "ops-secret-123".to_owned()),
            &mut empty_stdin,
        )
        .unwrap();
        let saved_secrets = WebhookSecrets::load(&dir).unwrap();
        assert_eq!(saved_secrets.get("deploy-prod"), Some("ops-secret-123"));

        // 4. fire-event subcommand matches both github and webhook triggers cleanly.
        execute_in(
            &dir,
            &[
                "fire-event",
                "github:pr_merged",
                "--repo",
                "craftowen/krill",
                "--branch",
                "dev",
                "--payload",
                r#"{"merged":true}"#,
                "--json",
            ],
            false,
        )
        .unwrap();
        execute_in(
            &dir,
            &[
                "fire-event",
                "webhook:deploy-prod",
                "--payload",
                r#"{"stage":"release"}"#,
                "--json",
            ],
            false,
        )
        .unwrap();
        // Invalid JSON payload is rejected.
        assert!(
            execute_in(
                &dir,
                &[
                    "fire-event",
                    "webhook:deploy-prod",
                    "--payload",
                    "{bad-json"
                ],
                false,
            )
            .is_err()
        );

        // 5. Edit with --clear-once + --cron and --clear-events.
        execute_in(
            &dir,
            &[
                "edit",
                "wait-pr",
                "--clear-once",
                "--clear-events",
                "--cron",
                "0 9 * * *",
            ],
            false,
        )
        .unwrap();
        let edited = Schedules::load(&dir).unwrap();
        let wait_edited = edited.schedule.iter().find(|s| s.id == "wait-pr").unwrap();
        assert!(wait_edited.once.is_none());
        assert!(wait_edited.triggers.is_empty());
        assert_eq!(wait_edited.cron, "0 9 * * *");

        // 6. Conflicting --once + --cron is rejected.
        assert!(
            execute_in(
                &dir,
                &[
                    "create",
                    "conflict",
                    "--once",
                    "--by",
                    "+1h",
                    "--cron",
                    "0 9 * * *",
                    "--agent",
                    "claude",
                ],
                false,
            )
            .is_err()
        );

        drop(fs::remove_dir_all(&dir));
    }

    #[test]
    fn webhook_secret_cli_write_paths_and_fire_event_env_stdin_flags() {
        let dir =
            std::env::temp_dir().join(format!("krill-sched-wh-secrets-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        fs::create_dir_all(&dir).unwrap();

        // 1. create --webhook-secret-stdin persists secret_hash in schedules.toml and plaintext secret in 0600 store.
        let mut create_stdin = io::Cursor::new(b"stdin-hook-secret-1\n".to_vec());
        execute_in_with_io(
            &dir,
            &[
                "create",
                "wh-stdin",
                "--on-event",
                "webhook:deploy_hook",
                "--webhook-secret-stdin",
                "--agent",
                "claude",
                "--prompt",
                "handle webhook",
            ],
            false,
            &|_| None,
            &mut create_stdin,
        )
        .unwrap();
        let loaded = Schedules::load(&dir).unwrap();
        assert_eq!(
            loaded.schedule[0].triggers,
            vec![AutomationEventTrigger::Webhook {
                hook_id: "deploy_hook".into(),
                secret_hash: Some(hash_webhook_secret("stdin-hook-secret-1")),
                filter: None,
            }]
        );
        assert_eq!(
            WebhookSecrets::load(&dir).unwrap().get("deploy_hook"),
            Some("stdin-hook-secret-1")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(dir.join(krill_proto::schedule::WEBHOOK_SECRETS_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        // 2. edit --webhook-secret-env rotates both secret_hash and stored secret.
        let mut empty = io::Cursor::new(Vec::<u8>::new());
        execute_in_with_io(
            &dir,
            &["edit", "wh-stdin", "--webhook-secret-env", "ROTATED_SECRET"],
            false,
            &|var| (var == "ROTATED_SECRET").then(|| "env-rotated-secret-2".to_owned()),
            &mut empty,
        )
        .unwrap();
        let rotated = Schedules::load(&dir).unwrap();
        assert_eq!(
            rotated.schedule[0].triggers,
            vec![AutomationEventTrigger::Webhook {
                hook_id: "deploy_hook".into(),
                secret_hash: Some(hash_webhook_secret("env-rotated-secret-2")),
                filter: None,
            }]
        );
        assert_eq!(
            WebhookSecrets::load(&dir).unwrap().get("deploy_hook"),
            Some("env-rotated-secret-2")
        );

        // 3. set-webhook-secret subcommand updates matching triggers via --env and --stdin.
        execute_in_with_io(
            &dir,
            &[
                "set-webhook-secret",
                "deploy_hook",
                "--env",
                "SUBCMD_SECRET",
                "--json",
            ],
            false,
            &|var| (var == "SUBCMD_SECRET").then(|| "subcmd-secret-3".to_owned()),
            &mut empty,
        )
        .unwrap();
        assert_eq!(
            WebhookSecrets::load(&dir).unwrap().get("deploy_hook"),
            Some("subcmd-secret-3")
        );
        assert_eq!(
            Schedules::load(&dir).unwrap().schedule[0].triggers,
            vec![AutomationEventTrigger::Webhook {
                hook_id: "deploy_hook".into(),
                secret_hash: Some(hash_webhook_secret("subcmd-secret-3")),
                filter: None,
            }]
        );

        let mut rotate_stdin = io::Cursor::new(b"subcmd-stdin-4\r\n".to_vec());
        execute_in_with_io(
            &dir,
            &["set-webhook-secret", "deploy_hook", "--stdin"],
            false,
            &|_| None,
            &mut rotate_stdin,
        )
        .unwrap();
        assert_eq!(
            WebhookSecrets::load(&dir).unwrap().get("deploy_hook"),
            Some("subcmd-stdin-4")
        );

        // 4. fire-event reads credentials from --token-env, --token-stdin, and --signature-env.
        let (req_env, json) = parse_fire_event_args(
            &[
                "webhook:deploy_hook",
                "--token-env",
                "HOOK_TOKEN",
                "--signature-env",
                "HOOK_SIG",
                "--json",
            ],
            &|var| match var {
                "HOOK_TOKEN" => Some("secret-bearer-from-env".to_owned()),
                "HOOK_SIG" => Some("sha256=deadbeef".to_owned()),
                _ => None,
            },
            &mut empty,
        )
        .unwrap();
        assert!(json);
        assert_eq!(
            req_env.bearer_token.as_deref(),
            Some("secret-bearer-from-env")
        );
        assert_eq!(req_env.signature.as_deref(), Some("sha256=deadbeef"));

        let mut tok_stdin = io::Cursor::new(b"secret-bearer-from-stdin\n".to_vec());
        let (req_stdin, _) = parse_fire_event_args(
            &["webhook:deploy_hook", "--token-stdin"],
            &|_| None,
            &mut tok_stdin,
        )
        .unwrap();
        assert_eq!(
            req_stdin.bearer_token.as_deref(),
            Some("secret-bearer-from-stdin")
        );

        // Conflicting token sources are rejected.
        let mut dup_stdin = io::Cursor::new(b"dup\n".to_vec());
        assert!(
            parse_fire_event_args(
                &[
                    "webhook:deploy_hook",
                    "--token-env",
                    "HOOK_TOKEN",
                    "--token-stdin",
                ],
                &|var| (var == "HOOK_TOKEN").then(|| "tok".to_owned()),
                &mut dup_stdin,
            )
            .is_err()
        );

        drop(fs::remove_dir_all(&dir));
    }
}
