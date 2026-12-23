//! Agent Skills Registry (`krill skills`), Context Handoff (`krill handoff`, MK-115),
//! Worktree References (`krill reference`, MK-116), and Local Ports Scanner (`krill ports`, MK-117).

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use krill_proto::daemon;
use krill_proto::orchestration::{
    PortEntry, WorktreeStore, builtin_skills, canonical_skill_name, ensure_agent_desktop_installed,
    extract_local_urls, install_skill, is_external_skill_conflict, is_unwritable_error,
    skill_references,
};

pub fn run_skills(raw: &[OsString]) -> ExitCode {
    run_inner("skills", raw, dispatch_skills)
}

pub fn run_handoff(raw: &[OsString]) -> ExitCode {
    run_inner("handoff", raw, dispatch_handoff)
}

pub fn run_reference(raw: &[OsString]) -> ExitCode {
    run_inner("reference", raw, dispatch_reference)
}

pub fn run_ports(raw: &[OsString]) -> ExitCode {
    run_inner("ports", raw, dispatch_ports)
}

const SKILLS_USAGE: &str = "usage: krill skills list [--json] | krill skills get <name> [--full] [--references] [--reference <path>] [--json] | krill skills install <name>|--skill <name> [--agent|--target claude|codex|agy|antigravity|opencode|cursor|pi|all] [--global|--local <dir>|--dir <dir>] [--json]";
const HANDOFF_USAGE: &str = "usage: krill handoff --from <session-id> [--to-agent <agent>] [--to-session <id>] [--prompt <text>] [--lines <N>] [--json]";
const REFERENCE_USAGE: &str = "usage: krill reference list [--session <id>] [--worktree <path>] [--json] | krill reference add <url> [url...] [--session <id>] [--worktree <path>] [--json] | krill reference remove <url> [--session <id>] [--worktree <path>] [--json] | krill reference find [query] [--json]";
const PORTS_USAGE: &str =
    "usage: krill ports [--session <id>] [--no-probe] [--text <text>] [--json]";

fn run_inner(label: &str, raw: &[OsString], f: fn(&[String]) -> io::Result<()>) -> ExitCode {
    let Ok(args) = raw
        .iter()
        .cloned()
        .map(OsString::into_string)
        .collect::<Result<Vec<_>, _>>()
    else {
        eprintln!("{label}: arguments must be UTF-8");
        return ExitCode::from(2);
    };
    // 첫 인자(`krill skills --help`)는 `-h`/`--help`/베어 `help`를, 서브커맨드 직후
    // (`krill skills get --help`)는 `-h`/`--help`만 도움말로 본다. 쿼리·검색어 자리인
    // 베어 `help`(`reference find help`)와 옵션값 자리(`ports --text --help`)는
    // 각 dispatch가 판단한다.
    // `get --help`는 이름 없이 온 도움말이다. `--text --help`는 `--text`의 값이다.
    let second_is_help = matches!(args.as_slice(), [sub, flag]
        if matches!(flag.as_str(), "-h" | "--help") && sub != "--text");
    let help_here = matches!(
        args.first().map(String::as_str),
        Some("-h" | "--help" | "help")
    ) || second_is_help;
    if help_here {
        let usage = match label {
            "skills" => SKILLS_USAGE,
            "handoff" => HANDOFF_USAGE,
            "reference" => REFERENCE_USAGE,
            "ports" => PORTS_USAGE,
            _ => {
                return {
                    eprintln!("{label}: unknown command");
                    ExitCode::from(2)
                };
            }
        };
        println!("{usage}");
        return ExitCode::SUCCESS;
    }
    match f(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e)
            if e.get_ref()
                .is_some_and(<dyn std::error::Error + Send + Sync>::is::<UsageError>) =>
        {
            eprintln!("{label}: {e}");
            ExitCode::from(2)
        }
        Err(e) => {
            eprintln!("{label}: {e}");
            ExitCode::FAILURE
        }
    }
}

fn dispatch_skills(args: &[String]) -> io::Result<()> {
    let Some((sub, rest)) = args.split_first() else {
        return Err(bad_arg(
            "usage: krill skills list [--json] | krill skills get <name> [--full] [--references] [--reference <path>] [--json] | krill skills install <name>|--skill <name> [--agent|--target claude|codex|agy|antigravity|opencode|cursor|pi|all] [--global|--local <dir>|--dir <dir>] [--json]",
        ));
    };
    match sub.as_str() {
        "list" | "ls" => {
            let mut json = false;
            for arg in rest {
                match arg.as_str() {
                    "--json" => json = true,
                    _ => return Err(bad_arg(format!("unexpected argument {arg}"))),
                }
            }
            let skills = builtin_skills();
            let plugin_skills = crate::plugins::try_list_active_snapshot()
                .map(|snap| snap.active_skills)
                .unwrap_or_default();
            if json {
                let mut entries: Vec<serde_json::Value> = skills
                    .iter()
                    .filter_map(|s| serde_json::to_value(s).ok())
                    .collect();
                for ps in &plugin_skills {
                    entries.push(serde_json::json!({
                        "name": format!("{}:{}", ps.plugin_key, ps.skill_id),
                        "description": format!("[plugin: {}] {}", ps.plugin_key, ps.title),
                        "source": "plugin",
                        "pluginKey": ps.plugin_key,
                        "skillId": ps.skill_id,
                    }));
                }
                print_json(&entries)?;
            } else {
                println!("NAME\tDESCRIPTION");
                for s in skills {
                    println!("{}\t{}", s.name, s.description);
                }
                for ps in &plugin_skills {
                    println!("{}:{}\t[plugin] {}", ps.plugin_key, ps.skill_id, ps.title);
                }
            }
            Ok(())
        }
        "get" | "show" => {
            let mut name = None;
            let mut json = false;
            let mut full = false;
            let mut list_refs = false;
            let mut ref_path = None;
            let mut it = rest.iter();
            while let Some(arg) = it.next() {
                match arg.as_str() {
                    "--skill" => {
                        if name.is_some() {
                            return Err(bad_arg("skill name specified more than once"));
                        }
                        name = Some(it.next().ok_or_else(|| bad_arg("missing --skill"))?);
                    }
                    "--json" => json = true,
                    "--full" => full = true,
                    "--references" => list_refs = true,
                    "--reference" => {
                        ref_path = Some(
                            it.next()
                                .ok_or_else(|| bad_arg("missing --reference"))?
                                .clone(),
                        );
                    }
                    _ if !arg.starts_with('-') && name.is_none() => name = Some(arg),
                    _ => return Err(bad_arg(format!("unexpected argument {arg}"))),
                }
            }
            let name = name.ok_or_else(|| bad_arg("missing skill <name>"))?;
            let canonical = canonical_skill_name(name);
            let Some(skill) = builtin_skills().iter().find(|s| s.name == canonical) else {
                if let Some((plugin_key, skill_id)) = name.split_once(':')
                    && let Some(content) =
                        crate::plugins::try_read_plugin_skill(plugin_key, skill_id)
                {
                    if json {
                        print_json(&serde_json::json!({
                            "name": name,
                            "pluginKey": plugin_key,
                            "skillId": skill_id,
                            "content": content,
                        }))?;
                    } else {
                        println!("{}", content.trim_end());
                    }
                    return Ok(());
                }
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("skill not found: {name}"),
                ));
            };
            if list_refs {
                let refs = skill_references(skill.name);
                if json {
                    print_json(&serde_json::json!({
                        "name": skill.name,
                        "references": refs.iter().map(|(p, _)| *p).collect::<Vec<_>>(),
                    }))?;
                } else {
                    for (path, _) in refs {
                        println!("{path}");
                    }
                }
            } else if let Some(req_ref) = ref_path {
                let req = req_ref.trim();
                let candidates = [
                    req.to_owned(),
                    format!("{req}.md"),
                    format!("references/{req}"),
                    format!("references/{req}.md"),
                ];
                let Some((matched_path, content)) = skill_references(skill.name)
                    .iter()
                    .find(|(path, _)| candidates.iter().any(|c| c == path))
                else {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("reference not found for skill {}: {req_ref}", skill.name),
                    ));
                };
                if json {
                    print_json(&serde_json::json!({
                        "name": skill.name,
                        "reference": matched_path,
                        "content": content,
                    }))?;
                } else {
                    println!("{}", content.trim_end());
                }
            } else if full {
                let mut full_content = skill.content.trim_end().to_owned();
                for (path, ref_content) in skill_references(skill.name) {
                    full_content.push_str("\n\n---\n<!-- ");
                    full_content.push_str(path);
                    full_content.push_str(" -->\n\n");
                    full_content.push_str(ref_content.trim_end());
                }
                if json {
                    print_json(&serde_json::json!({
                        "name": skill.name,
                        "description": skill.description,
                        "content": full_content,
                    }))?;
                } else {
                    println!("{full_content}");
                }
            } else if json {
                print_json(skill)?;
            } else {
                println!("{}", skill.content.trim_end());
            }
            Ok(())
        }
        "install" => {
            let mut name = None;
            let mut target = "all".to_owned();
            let mut custom_dir = None;
            let mut json = false;
            let mut it = rest.iter();
            while let Some(arg) = it.next() {
                match arg.as_str() {
                    "--skill" => {
                        if name.is_some() {
                            return Err(bad_arg("skill name specified more than once"));
                        }
                        name = Some(it.next().ok_or_else(|| bad_arg("missing --skill"))?);
                    }
                    "--target" | "--agent" => {
                        target.clone_from(it.next().ok_or_else(|| bad_arg("missing --target"))?);
                    }
                    "--dir" | "--local" => {
                        custom_dir = Some(PathBuf::from(
                            it.next().ok_or_else(|| bad_arg("missing --dir"))?,
                        ));
                    }
                    "--global" => {}
                    "--json" => json = true,
                    _ if !arg.starts_with('-') && name.is_none() => name = Some(arg),
                    _ => return Err(bad_arg(format!("unexpected argument {arg}"))),
                }
            }
            let name = name.ok_or_else(|| bad_arg("missing skill <name> or --skill <name>"))?;
            if !matches!(
                target.as_str(),
                "claude" | "codex" | "opencode" | "cursor" | "agy" | "antigravity" | "pi" | "all"
            ) {
                return Err(bad_arg(
                    "--agent/--target must be claude|codex|opencode|cursor|agy|antigravity|pi|all",
                ));
            }
            let explicit_dir = custom_dir.is_some();
            let dirs = if let Some(dir) = custom_dir {
                vec![dir]
            } else {
                let home = krill_proto::os::home_dir()
                    .ok_or_else(|| io::Error::other("home directory unavailable"))?;
                if canonical_skill_name(name) == "computer-use" {
                    ensure_agent_desktop_installed(&home, None)?;
                }
                krill_proto::orchestration::skill_directories(&home, &target)
            };
            let mut installed = Vec::new();
            let mut skipped = None;
            for d in dirs {
                match install_skill(name, &d) {
                    Ok(path) => installed.push(path.to_string_lossy().into_owned()),
                    // 여러 루트에 깔 때 남의 심볼릭 링크·쓸 수 없는 루트 하나가 나머지를 막지 않는다.
                    Err(err)
                        if !explicit_dir
                            && (is_external_skill_conflict(&err) || is_unwritable_error(&err)) =>
                    {
                        eprintln!("skills: skipped {}: {err}", d.display());
                        skipped = Some(err);
                    }
                    Err(err) => return Err(err),
                }
            }
            if installed.is_empty()
                && let Some(err) = skipped
            {
                return Err(err);
            }
            if json {
                print_json(&serde_json::json!({
                    "skill": name,
                    "installed": installed,
                }))?;
            } else {
                for p in installed {
                    println!("installed\t{name}\t{p}");
                }
            }
            Ok(())
        }
        _ => Err(bad_arg(format!("unknown skills subcommand: {sub}"))),
    }
}

#[derive(Debug, PartialEq, Eq)]
struct HandoffArgs {
    from_id: u64,
    to_agent: String,
    to_session: Option<u64>,
    prompt: String,
    lines: usize,
    cwd: Option<PathBuf>,
    json: bool,
}

fn parse_handoff_args(args: &[String]) -> io::Result<HandoffArgs> {
    let mut from_session = None;
    let mut to_agent = "codex".to_owned();
    let mut to_session = None;
    let mut prompt = "Continue work from the previous agent session.".to_owned();
    let mut lines = 60_usize;
    let mut cwd = None;
    let mut json = false;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--from" => {
                let raw = it.next().ok_or_else(|| bad_arg("missing --from"))?;
                from_session = Some(parse_session_id(raw, "--from session")?);
            }
            "--to-agent" | "--agent" => {
                to_agent.clone_from(it.next().ok_or_else(|| bad_arg("missing --to-agent"))?);
            }
            "--to-session" => {
                let raw = it.next().ok_or_else(|| bad_arg("missing --to-session"))?;
                to_session = Some(parse_session_id(raw, "--to-session")?);
            }
            "--prompt" => {
                prompt.clone_from(it.next().ok_or_else(|| bad_arg("missing --prompt"))?);
            }
            "--lines" => {
                let raw = it.next().ok_or_else(|| bad_arg("missing --lines"))?;
                lines = raw
                    .parse::<usize>()
                    .map_err(|_| bad_arg("invalid --lines"))?;
            }
            "--cwd" | "--worktree" => {
                cwd = Some(PathBuf::from(
                    it.next().ok_or_else(|| bad_arg("missing --cwd"))?,
                ));
            }
            "--json" => json = true,
            _ => return Err(bad_arg(format!("unexpected argument {arg}"))),
        }
    }
    let from_id = from_session.ok_or_else(|| {
        bad_arg("usage: krill handoff --from <session-id> [--to-agent <agent>] [--to-session <id>] [--prompt <text>] [--lines <N>] [--json]")
    })?;
    Ok(HandoffArgs {
        from_id,
        to_agent,
        to_session,
        prompt,
        lines,
        cwd,
        json,
    })
}

fn dispatch_handoff(args: &[String]) -> io::Result<()> {
    let HandoffArgs {
        from_id,
        to_agent,
        to_session,
        prompt,
        lines,
        cwd,
        json,
    } = parse_handoff_args(args)?;

    // 원본 세션을 못 읽으면 빈 맥락으로 새 에이전트를 띄우지 않는다.
    let captured = crate::session::capture_session_text(from_id)
        .map_err(|e| io::Error::other(format!("read session {from_id}: {e}")))?;
    let all_lines: Vec<&str> = captured
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.is_empty())
        .collect();
    let start = all_lines.len().saturating_sub(lines);
    let context_tail = all_lines.get(start..).unwrap_or_default().join("\n");

    let work_cwd = match cwd {
        Some(c) => c,
        None => std::env::current_dir()?,
    };
    let wt_root = crate::set::resolve_worktree(&work_cwd);
    let wt_key = wt_root.to_string_lossy().into_owned();
    let checkpoint = daemon::state_dir()
        .and_then(|d| WorktreeStore::load(&d).ok())
        .map(|s| s.checkpoint(&wt_key))
        .unwrap_or_default();

    let newly_spawned = to_session.is_none();
    let target_session = match to_session {
        Some(sid) => Some(sid),
        None => Some(
            crate::session::spawn_agent_session(&to_agent, &wt_root).map_err(io::Error::other)?,
        ),
    };

    let packet = format!(
        "[KRILL HANDOFF from session #{from_id} -> {to_agent}] Worktree: {wt_key} | Status: {} | Note: {}\nPrompt:\n{prompt}\nRecent terminal context:\n{}",
        checkpoint.workspace_status.as_deref().unwrap_or("none"),
        checkpoint.comment.as_deref().unwrap_or("-"),
        if context_tail.is_empty() {
            "(empty)"
        } else {
            &context_tail
        }
    );

    let delivered = target_session.map_or(Ok(()), |sid| {
        let target = crate::remote::Target::establish(None).map_err(|e| e.to_string())?;
        if newly_spawned {
            crate::session::wait_for_spawned_agent_ready(
                &target,
                sid,
                crate::session::BOOT_TIMEOUT,
            )?;
        }
        crate::session::send_session_line(&target, sid, &packet)
    });

    finish_handoff_delivery(
        delivered,
        newly_spawned,
        target_session,
        &to_agent,
        |sid| crate::session::close_session(sid).is_ok(),
        || {
            if json {
                print_json(&serde_json::json!({
                    "from_session": from_id,
                    "to_agent": to_agent,
                    "to_session": target_session,
                    "worktree": wt_key,
                    "prompt": prompt,
                    "captured_lines": all_lines.len().saturating_sub(start),
                    "packet": packet,
                }))
            } else {
                println!(
                    "handoff\tfrom={from_id}\tto_agent={to_agent}\tto_session={}\tlines={}",
                    target_session.map_or_else(|| "-".to_owned(), |n| n.to_string()),
                    all_lines.len().saturating_sub(start)
                );
                Ok(())
            }
        },
    )
}

fn finish_handoff_delivery<F, P>(
    delivered: std::result::Result<(), String>,
    newly_spawned: bool,
    target_session: Option<u64>,
    to_agent: &str,
    close_session: F,
    emit_output: P,
) -> io::Result<()>
where
    F: FnOnce(u64) -> bool,
    P: FnOnce() -> io::Result<()>,
{
    match delivered {
        Ok(()) => emit_output(),
        Err(e) => {
            // 새로 띄운 세션으로 전달이 안 되면 고아 에이전트 세션을 남기지 않는다(C6).
            // 방금 만든 세션이라 정리해도 사용자 작업 손실이 없다. 남의 세션(`--to-session`)은 절대 닫지 않는다.
            if newly_spawned && let Some(sid) = target_session {
                let closed = close_session(sid);
                return Err(handoff_delivery_error(to_agent, &e, Some((sid, closed))));
            }
            Err(handoff_delivery_error(to_agent, &e, None))
        }
    }
}

/// 전달 실패 오류에 세션 안내를 붙인다. 새로 띄운 세션이면 정리 결과까지 명시한다.
fn handoff_delivery_error(agent: &str, err: &str, spawned: Option<(u64, bool)>) -> io::Error {
    match spawned {
        Some((sid, true)) => io::Error::other(format!(
            "handoff to {agent}: {err} (spawned session {sid} closed)"
        )),
        Some((sid, false)) => io::Error::other(format!(
            "handoff to {agent}: {err} (spawned session {sid} kept; resend with krill send {sid} -- <text>)"
        )),
        None => io::Error::other(format!("handoff to {agent}: {err}")),
    }
}

fn dispatch_reference(args: &[String]) -> io::Result<()> {
    let state_dir = daemon::state_dir().ok_or_else(|| io::Error::other("HOME is not set"))?;
    cmd_reference(&state_dir, args)
}

fn cmd_reference(state_dir: &Path, args: &[String]) -> io::Result<()> {
    let Some((sub, rest)) = args.split_first() else {
        return Err(bad_arg(
            "usage: krill reference list [--session <id>] [--worktree <path>] [--json] | krill reference add <url> [url...] [--session <id>] [--worktree <path>] [--json] | krill reference remove <url> [--session <id>] [--worktree <path>] [--json] | krill reference find [query] [--json]",
        ));
    };

    match sub.as_str() {
        "list" | "ls" => {
            let (wt_opt, json, urls) = parse_reference_args(rest)?;
            if !urls.is_empty() {
                return Err(bad_arg("reference list does not accept URLs"));
            }
            let key = resolve_wt_key(wt_opt)?;
            let store = WorktreeStore::load(state_dir)?;
            let refs = store.references.get(&key).cloned().unwrap_or_default();
            if json {
                print_json(&serde_json::json!({
                    "worktree": key,
                    "references": refs,
                }))?;
            } else {
                for r in refs {
                    println!("{key}\t{r}");
                }
            }
            Ok(())
        }
        "add" => {
            let (wt_opt, json, urls) = parse_reference_args(rest)?;
            if urls.is_empty() {
                return Err(bad_arg("missing <url>"));
            }
            let key = resolve_wt_key(wt_opt)?;
            let refs = WorktreeStore::mutate(state_dir, |s| {
                let mut refs = Vec::new();
                for url in &urls {
                    refs = s.add_reference(&key, url)?;
                }
                Ok(refs)
            })?;
            if json {
                print_json(&serde_json::json!({
                    "worktree": key,
                    "references": refs,
                }))?;
            } else {
                for url in urls {
                    println!("added\t{key}\t{url}");
                }
            }
            Ok(())
        }
        "remove" | "rm" => {
            let (wt_opt, json, urls) = parse_reference_args(rest)?;
            let Some(url) = urls.first() else {
                return Err(bad_arg("missing <url>"));
            };
            if urls.len() != 1 {
                return Err(bad_arg("reference remove accepts one URL"));
            }
            let key = resolve_wt_key(wt_opt)?;
            let refs = WorktreeStore::mutate(state_dir, |s| Ok(s.remove_reference(&key, url)))?;
            if json {
                print_json(&serde_json::json!({
                    "worktree": key,
                    "references": refs,
                }))?;
            } else {
                println!("removed\t{key}\t{url}");
            }
            Ok(())
        }
        "find" | "search" => {
            let mut query = String::new();
            let mut json = false;
            for arg in rest {
                if arg == "--json" {
                    json = true;
                } else if query.is_empty() {
                    query.clone_from(arg);
                } else {
                    return Err(bad_arg(format!("unexpected argument {arg}")));
                }
            }
            let store = WorktreeStore::load(state_dir)?;
            let found = store.reference_matches(&query);
            if json {
                let items: Vec<_> = found
                    .map(|(w, u)| serde_json::json!({ "worktree": w, "url": u }))
                    .collect();
                print_json(&items)?;
            } else {
                for (w, u) in found {
                    println!("{w}\t{u}");
                }
            }
            Ok(())
        }
        _ => Err(bad_arg(format!("unknown reference subcommand: {sub}"))),
    }
}

fn dispatch_ports(args: &[String]) -> io::Result<()> {
    let (entries, json) = collect_ports_parsed(args)?;
    if json {
        print_json(&entries)?;
    } else {
        println!("SESSION\tPORT\tREACHABLE\tURL");
        for e in entries {
            println!(
                "{}\t{}\t{}\t{}",
                e.session_id,
                e.port,
                if e.reachable { "open" } else { "closed" },
                e.url
            );
        }
    }
    Ok(())
}

#[cfg(test)]
fn collect_ports(args: &[String]) -> io::Result<Vec<PortEntry>> {
    collect_ports_parsed(args).map(|(entries, _)| entries)
}

fn collect_ports_parsed(args: &[String]) -> io::Result<(Vec<PortEntry>, bool)> {
    collect_ports_with_mode(
        args,
        crate::session::capture_session_text,
        crate::session::list_session_ids,
    )
}

#[cfg(test)]
fn collect_ports_with(
    args: &[String],
    capture: impl Fn(u64) -> std::result::Result<String, String>,
    list: impl Fn() -> std::result::Result<Vec<u64>, String>,
) -> io::Result<Vec<PortEntry>> {
    collect_ports_with_mode(args, capture, list).map(|(entries, _)| entries)
}

fn collect_ports_with_mode(
    args: &[String],
    capture: impl Fn(u64) -> std::result::Result<String, String>,
    list: impl Fn() -> std::result::Result<Vec<u64>, String>,
) -> io::Result<(Vec<PortEntry>, bool)> {
    let mut session_filter = None;
    let mut probe = true;
    let mut sample_text = None;
    let mut json = false;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--session" => {
                let raw = it.next().ok_or_else(|| bad_arg("missing --session"))?;
                session_filter = Some(parse_session_id(raw, "--session")?);
            }
            "--no-probe" => probe = false,
            "--text" => {
                sample_text = Some(it.next().ok_or_else(|| bad_arg("missing --text"))?);
            }
            "--json" => json = true,
            _ => return Err(bad_arg(format!("unexpected argument {arg}"))),
        }
    }

    let mut entries: Vec<PortEntry> = Vec::new();
    if let Some(text) = sample_text {
        entries.extend(extract_local_urls(session_filter.unwrap_or(0), text, probe));
    } else if let Some(sid) = session_filter {
        // 세션을 지정했는데 못 읽으면 빈 표+성공으로 넘기지 않는다(C2).
        // `reference`·`set`과 같은 NotFound 계열 오류(종료 1)로 끝낸다.
        match capture(sid) {
            Ok(text) => entries.extend(extract_local_urls(sid, &text, probe)),
            Err(e) => {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("session {sid} not found: {e}"),
                ));
            }
        }
    } else {
        let sessions =
            list().map_err(|e| io::Error::other(format!("cannot list sessions: {e}")))?;
        for sid in sessions {
            let text = capture(sid).map_err(|e| {
                io::Error::other(format!(
                    "cannot scan ports: session {sid} capture failed: {e}"
                ))
            })?;
            entries.extend(extract_local_urls(sid, &text, probe));
        }
    }

    Ok((entries, json))
}

fn parse_reference_args(args: &[String]) -> io::Result<(Option<PathBuf>, bool, Vec<String>)> {
    let mut wt = None;
    let mut session = None;
    let mut json = false;
    let mut urls = Vec::new();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--worktree" | "--cwd" => {
                let raw = it.next().ok_or_else(|| bad_arg("missing --worktree"))?;
                if !matches!(raw.as_str(), "" | "." | "active") {
                    wt = Some(PathBuf::from(raw));
                }
            }
            "--json" => json = true,
            "--session" => {
                let raw = it.next().ok_or_else(|| bad_arg("missing --session"))?;
                session = Some(parse_session_id(raw, "--session")?);
            }
            _ if arg.starts_with('-') => {
                return Err(bad_arg(format!("unexpected argument {arg}")));
            }
            _ => urls.push(arg.clone()),
        }
    }
    if wt.is_none()
        && let Some(sid) = session
    {
        wt = Some(crate::session::resolve_session_cwd(sid)?);
    }
    Ok((wt, json, urls))
}

fn parse_session_id(raw: &str, label: &str) -> io::Result<u64> {
    raw.strip_prefix('s')
        .unwrap_or(raw)
        .parse::<u64>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| bad_arg(format!("invalid {label} id")))
}

fn resolve_wt_key(wt_opt: Option<PathBuf>) -> io::Result<String> {
    let dir = match wt_opt {
        Some(p) => p,
        None => std::env::current_dir()?,
    };
    Ok(crate::set::resolve_worktree(&dir)
        .to_string_lossy()
        .into_owned())
}

fn print_json<T: serde::Serialize>(val: &T) -> io::Result<()> {
    let text = serde_json::to_string_pretty(val).map_err(io::Error::other)?;
    println!("{text}");
    Ok(())
}

/// 사용법 오류(종료 2)를 실행 중 `InvalidInput`(심볼릭 링크 거부 등, 종료 1)과 구분한다.
#[derive(Debug)]
struct UsageError(String);

impl std::fmt::Display for UsageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UsageError {}

fn bad_arg(msg: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, UsageError(msg.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(raw: &[&str]) -> Vec<String> {
        raw.iter().map(|arg| (*arg).to_owned()).collect()
    }

    #[test]
    fn help_returns_zero_for_all_dispatches() {
        use std::ffi::OsString;
        assert_eq!(run_skills(&[OsString::from("--help")]), ExitCode::SUCCESS);
        assert_eq!(run_handoff(&[OsString::from("-h")]), ExitCode::SUCCESS);
        assert_eq!(run_reference(&[OsString::from("help")]), ExitCode::SUCCESS);
        assert_eq!(run_ports(&[OsString::from("--help")]), ExitCode::SUCCESS);
        // unknown subcommand 에러 메시지는 유지(exit2).
        assert_eq!(run_skills(&[OsString::from("nope")]), ExitCode::from(2));
        assert_eq!(run_ports(&[OsString::from("--bogus")]), ExitCode::from(2));
    }

    #[test]
    fn install_skills_with_positional_and_option_names() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("mk-cli-skills-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        for (name, name_flag, target_flag, dir_flag, target) in [
            ("krill", None, "--target", "--dir", "claude"),
            (
                "orchestration",
                Some("--skill"),
                "--agent",
                "--local",
                "opencode",
            ),
            (
                "worktree-checkpoints",
                Some("--skill"),
                "--agent",
                "--local",
                "all",
            ),
            ("computer-use", None, "--agent", "--dir", "agy"),
        ] {
            let mut raw = args(&["install"]);
            if let Some(flag) = name_flag {
                raw.push(flag.to_owned());
            }
            raw.extend(args(&[name, target_flag, target, dir_flag]));
            raw.push(dir.to_string_lossy().into_owned());
            raw.extend(args(&["--global", "--json"]));
            dispatch_skills(&raw)?;
            let skill = builtin_skills()
                .iter()
                .find(|skill| skill.name == name)
                .unwrap();
            // Orca와 이름이 겹치는 스킬은 `krill-<name>`으로 설치된다.
            let (folder, content) = if matches!(name, "orchestration" | "computer-use") {
                (
                    format!("krill-{name}"),
                    skill.content.replacen(
                        &format!("name: {name}\n"),
                        &format!("name: krill-{name}\n"),
                        1,
                    ),
                )
            } else {
                (name.to_owned(), skill.content.to_owned())
            };
            assert_eq!(
                std::fs::read_to_string(dir.join(folder).join("SKILL.md"))?,
                format!("{}\n<!-- krill-managed-skill -->\n", content.trim_end())
            );
        }
        dispatch_skills(&args(&["get", "krill", "--full"]))?;
        dispatch_skills(&args(&["get", "krill", "--full", "--json"]))?;
        dispatch_skills(&args(&["get", "computer-use", "--full"]))?;
        dispatch_skills(&args(&["get", "agent-desktop", "--json"]))?;
        dispatch_skills(&args(&["get", "orchestration", "--references"]))?;
        dispatch_skills(&args(&["get", "orchestration", "--references", "--json"]))?;
        dispatch_skills(&args(&[
            "get",
            "orchestration",
            "--reference",
            "references/worker-contract.md",
        ]))?;
        dispatch_skills(&args(&[
            "get",
            "orchestration",
            "--reference",
            "worker-contract",
            "--json",
        ]))?;
        dispatch_skills(&args(&["get", "orchestration", "--full"]))?;
        dispatch_skills(&args(&["get", "orchestration", "--full", "--json"]))?;
        dispatch_skills(&args(&["get", "krill-orchestration"]))?;
        dispatch_skills(&args(&["get", "--skill", "krill-orchestration", "--json"]))?;
        let missing_ref = dispatch_skills(&args(&[
            "get",
            "orchestration",
            "--reference",
            "nonexistent-ref",
        ]))
        .unwrap_err();
        assert_eq!(missing_ref.kind(), io::ErrorKind::NotFound);
        assert!(dispatch_skills(&args(&["install", "--skill"])).is_err());
        assert!(dispatch_skills(&args(&["install", "krill", "--agent", "unknown"])).is_err());
        std::fs::remove_dir_all(dir)
    }

    #[test]
    fn reference_commands_round_trip_in_isolated_state() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("mk-cli-reference-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let worktree = dir.join("worktree");
        std::fs::create_dir_all(&worktree)?;
        let wt_arg = worktree.to_string_lossy().into_owned();
        let key = resolve_wt_key(Some(worktree))?;
        let state = dir.join("state");
        cmd_reference(
            &state,
            &args(&[
                "add",
                "https://example.com/one",
                "OWE-626",
                "https://example.com/two",
                "--worktree",
                &wt_arg,
                "--session",
                "1",
                "--json",
            ]),
        )?;
        cmd_reference(
            &state,
            &args(&[
                "add",
                "--session",
                "1",
                "https://example.com/one",
                "--worktree",
                &wt_arg,
            ]),
        )?;
        let store = WorktreeStore::load(&state)?;
        assert_eq!(store.references.get(&key).map(Vec::len), Some(3));
        assert_eq!(
            store.find_references("owe-626"),
            vec![(key.clone(), "OWE-626".to_owned())]
        );
        cmd_reference(
            &state,
            &args(&["list", "--worktree", &wt_arg, "--session", "1", "--json"]),
        )?;
        cmd_reference(&state, &args(&["find", "owe-626", "--json"]))?;
        cmd_reference(
            &state,
            &args(&[
                "remove",
                "--session",
                "1",
                "OWE-626",
                "--worktree",
                &wt_arg,
                "--json",
            ]),
        )?;
        assert!(
            WorktreeStore::load(&state)?
                .find_references("OWE-626")
                .is_empty()
        );
        for url in ["https://example.com/one", "https://example.com/two"] {
            cmd_reference(
                &state,
                &args(&["rm", url, "--worktree", &wt_arg, "--session", "1"]),
            )?;
        }
        assert!(!WorktreeStore::load(&state)?.references.contains_key(&key));
        std::fs::remove_dir_all(dir)
    }

    #[test]
    fn reference_add_rejects_invalid_batch_without_saving() -> io::Result<()> {
        let dir =
            std::env::temp_dir().join(format!("mk-cli-reference-invalid-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        assert!(cmd_reference(&dir, &args(&["add", "https://example.com/valid", ""])).is_err());
        assert!(WorktreeStore::load(&dir)?.references.is_empty());
        assert!(parse_reference_args(&args(&["--session"])).is_err());
        assert!(parse_reference_args(&args(&["--session", "invalid"])).is_err());
        std::fs::remove_dir_all(dir)
    }

    #[test]
    fn ports_session_filter_reports_missing_session() {
        let raw = args(&["--session", "999", "--no-probe"]);
        let err = collect_ports_with(&raw, |_| Err("no such session".to_owned()), || Ok(vec![]))
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(err.to_string().contains("999"), "{err}");
        // A partial scan must not appear to be a complete successful inventory.
        let scan = args(&["--no-probe"]);
        let error = collect_ports_with(
            &scan,
            |sid| {
                if sid == 1 {
                    Ok("ready http://localhost:3000/x".to_owned())
                } else {
                    Err("gone".to_owned())
                }
            },
            || Ok(vec![1, 2]),
        )
        .unwrap_err();
        assert!(error.to_string().contains("session 2"));
        let error = collect_ports_with(&scan, |_| unreachable!(), || Err("daemon offline".into()))
            .unwrap_err();
        assert!(error.to_string().contains("daemon offline"));
    }

    #[test]
    fn handoff_delivery_error_names_spawned_session() {
        let closed = handoff_delivery_error("codex", "boom", Some((7, true)));
        assert!(closed.to_string().contains('7'), "{closed}");
        assert!(closed.to_string().contains("closed"), "{closed}");
        let kept = handoff_delivery_error("codex", "boom", Some((7, false)));
        assert!(kept.to_string().contains("krill send 7"), "{kept}");
        let foreign = handoff_delivery_error("codex", "boom", None);
        assert!(!foreign.to_string().contains("session"), "{foreign}");
    }

    #[test]
    fn ports_text_extracts_urls_without_daemon_or_probe() -> io::Result<()> {
        let raw = args(&[
            "--text",
            "Ready: http://localhost:3000/api http://127.0.0.1:5173 http://localhost:3000/api",
            "--session",
            "42",
            "--no-probe",
            "--json",
        ]);
        let entries = collect_ports(&raw)?;
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().all(|entry| entry.session_id == 42));
        assert!(entries.iter().any(|entry| entry.port == 3000));
        assert!(entries.iter().any(|entry| entry.port == 5173));
        dispatch_ports(&raw)?;
        assert!(collect_ports(&args(&["--text"])).is_err());
        Ok(())
    }

    #[test]
    fn finish_handoff_delivery_does_not_emit_output_when_delivery_fails() {
        let mut emitted = false;
        let mut closed_sid = None;
        let err = finish_handoff_delivery(
            Err("pane not ready".into()),
            true,
            Some(99),
            "codex",
            |sid| {
                closed_sid = Some(sid);
                true
            },
            || {
                emitted = true;
                Ok(())
            },
        )
        .unwrap_err();
        assert!(
            !emitted,
            "must not print success JSON/TSV when delivery fails"
        );
        assert_eq!(closed_sid, Some(99));
        assert!(err.to_string().contains("closed"), "{err}");

        let mut ok_emitted = false;
        finish_handoff_delivery(
            Ok(()),
            true,
            Some(99),
            "codex",
            |_| panic!("must not close on success"),
            || {
                ok_emitted = true;
                Ok(())
            },
        )
        .unwrap();
        assert!(ok_emitted);
    }

    #[test]
    fn handoff_and_ports_accept_s_prefixed_session_ids_and_reject_zero() -> io::Result<()> {
        let parsed = parse_handoff_args(&args(&["--from", "s12", "--to-session", "s34"]))?;
        assert_eq!(parsed.from_id, 12);
        assert_eq!(parsed.to_session, Some(34));
        assert!(parse_handoff_args(&args(&["--from", "0"])).is_err());
        assert!(parse_handoff_args(&args(&["--from", "s0"])).is_err());
        assert!(parse_handoff_args(&args(&["--from", "1", "--to-session", "0"])).is_err());

        let entries = collect_ports(&args(&[
            "--text",
            "http://127.0.0.1:4173",
            "--session",
            "s42",
            "--no-probe",
        ]))?;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].session_id, 42);
        assert!(collect_ports(&args(&["--session", "0", "--no-probe"])).is_err());
        assert!(collect_ports(&args(&["--session", "s0", "--no-probe"])).is_err());
        Ok(())
    }

    #[test]
    fn skills_list_rejects_unknown_flags_and_ports_honors_parsed_json_flag() -> io::Result<()> {
        let err = dispatch_skills(&args(&["list", "--unknown"])).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        dispatch_skills(&args(&["list", "--json"]))?;

        // `--text --json` passes "--json" as the text payload, NOT as JSON mode.
        let (entries, json) = collect_ports_parsed(&args(&["--text", "--json", "--no-probe"]))?;
        assert!(entries.is_empty());
        assert!(!json);

        let (entries, json) = collect_ports_parsed(&args(&[
            "--text",
            "http://127.0.0.1:4173",
            "--no-probe",
            "--json",
        ]))?;
        assert_eq!(entries.len(), 1);
        assert!(json);
        Ok(())
    }
}
