use super::*;
use krill_proto::screen::{Cell, Color, Cursor, Flags};
use std::collections::BTreeMap as Env;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;

const MODELS: &str = "Fetching available models...
gemini-4-argon-medium\tGemini 4 Argon (Medium)
gemini-4-argon-high\tGemini 4 Argon (High)
gemini-4-argon-low\tGemini 4 Argon (Low)
gemini-pro-orchestrator-neon\tOrchestrator (Neon)
gemini-pro-orchestrator\tOrchestrator (Carbon)
gemini-pro-orchestrator-argon\tOrchestrator (Argon)
gemini-3.8-flash-high\tGemini 3.8 Flash (High)
gemini-3.8-flash-medium\tGemini 3.8 Flash (Medium)
gemini-3.8-flash-low\tGemini 3.8 Flash (Low)
claude-opus-5-5-low\tClaude Opus 5.5 (Low)
claude-opus-5-5-medium\tClaude Opus 5.5 (Medium)
claude-opus-5-5-high\tClaude Opus 5.5 (High)
gpt-oss-120b-medium\tGPT-OSS 120B (Medium)
";
const RULE: &str = "────────────────────────────────────────";
const STATUS: &str =
    "Gemini 4 Argon (Medium) (1.0M) │ 미니멀리즘* │ 0/1.0M │ 5h 22% (3h 34m) │ 7d 15% (6d 16h)";

fn screen(lines: &[&str], cursor: (u16, u16)) -> Screen {
    Screen {
        cols: 100,
        lines: 32,
        rows: lines
            .iter()
            .map(|line| {
                line.chars()
                    .map(|ch| Cell {
                        ch,
                        ..Cell::default()
                    })
                    .collect()
            })
            .collect(),
        cursor: Cursor {
            line: cursor.0,
            column: cursor.1,
            visible: true,
        },
        ..Screen::default()
    }
}

fn idle(footer: &str) -> Screen {
    screen(
        &["   Antigravity CLI 1.4.12", RULE, ">", RULE, footer, "", ""],
        (2, 2),
    )
}

#[test]
fn rows_group_by_model_with_ordered_efforts() {
    let families = parse(MODELS);
    let summary: Vec<_> = families
        .iter()
        .map(|family| {
            let efforts: Vec<_> = family
                .levels
                .iter()
                .filter_map(|l| l.effort.as_deref())
                .collect();
            (family.id.as_str(), family.label.as_str(), efforts)
        })
        .collect();
    assert_eq!(
        summary,
        [
            (
                "gemini-4-argon",
                "Gemini 4 Argon",
                vec!["low", "medium", "high"]
            ),
            (
                "gemini-pro-orchestrator-neon",
                "Orchestrator (Neon)",
                vec![]
            ),
            ("gemini-pro-orchestrator", "Orchestrator (Carbon)", vec![]),
            (
                "gemini-pro-orchestrator-argon",
                "Orchestrator (Argon)",
                vec![]
            ),
            (
                "gemini-3.8-flash",
                "Gemini 3.8 Flash",
                vec!["low", "medium", "high"]
            ),
            (
                "claude-opus-5-5",
                "Claude Opus 5.5",
                vec!["low", "medium", "high"]
            ),
            ("gpt-oss-120b", "GPT-OSS 120B", vec!["medium"]),
        ]
    );
    assert_eq!(
        families[4].level(Some("low")).unwrap().id,
        "gemini-3.8-flash-low"
    );
    assert_eq!(
        families[1].level(None).unwrap().id,
        "gemini-pro-orchestrator-neon"
    );
    assert!(families[1].level(Some("high")).is_none());
    assert_eq!(
        families[0].item(),
        json!({"id":"gemini-4-argon","label":"Gemini 4 Argon","efforts":["low","medium","high"]})
    );
    assert_eq!(
        families[1].item(),
        json!({"id":"gemini-pro-orchestrator-neon","label":"Orchestrator (Neon)","efforts":[]})
    );
}

#[test]
fn invalid_rows_and_mismatched_efforts_are_rejected_while_standalone_models_parse() {
    for row in [
        "gemini-x-low\tGemini X (High)",
        "bad id-low\tBad (Low)",
        "../x-low\tEscape (Low)",
        "x-low\tRm <rf> (Low)",
        "nested\tBad ((Inner))",
        "bad-url\tBad (http://x)",
    ] {
        assert!(parse(row).is_empty(), "{row}");
    }
    let parsed =
        parse("plain-model\tPlain Model\ngemini-pro-orchestrator-neon\tOrchestrator (Neon)");
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].id, "plain-model");
    assert_eq!(parsed[1].label, "Orchestrator (Neon)");
    assert!(parsed[1].levels[0].effort.is_none());
}

#[test]
fn both_footer_layouts_and_standalone_orchestrator_models_parse() {
    let pair = |label: &str, effort: &str| Some((label.to_owned(), Some(effort.to_owned())));
    let bare = |label: &str| Some((label.to_owned(), None));
    let families = parse(MODELS);
    assert_eq!(
        footer(&idle(STATUS)),
        pair("Gemini 4 Argon", "medium"),
        "status line"
    );
    assert_eq!(
        footer(&idle(&format!("{}Gemini 4 Argon · medium", " ".repeat(60)))),
        pair("Gemini 4 Argon", "medium"),
        "default right-aligned footer"
    );
    assert_eq!(
        footer(&idle("Gemini 3.8 Flash (High)")),
        pair("Gemini 3.8 Flash", "high")
    );
    assert_eq!(
        footer(&idle("Gemini 4 Argon (Medium) (1.0M) │ 미니멀리즘*")),
        pair("Gemini 4 Argon", "medium"),
        "cut by a narrow terminal"
    );
    assert_eq!(
        footer(&idle("GPT-OSS 120B · medium")),
        pair("GPT-OSS 120B", "medium")
    );
    assert_eq!(
        footer(&idle(
            "Orchestrator (Neon) (1.0M) │ main* │ 245.7k/1.0M │ 5h 2% (4h 49m)"
        )),
        bare("Orchestrator (Neon)"),
        "standalone orchestrator in default status line"
    );
    assert_eq!(
        footer_with(
            &idle("Orchestrator (Neon) (1M) │ 993.6k/1.0M"),
            Some(&families)
        ),
        bare("Orchestrator (Neon)"),
        "1M context window suffix stripped"
    );
    assert_eq!(
        footer_with(
            &idle(&format!("{}Orchestrator (Neon)", " ".repeat(60))),
            Some(&families)
        ),
        bare("Orchestrator (Neon)"),
        "right-aligned standalone model with known catalog"
    );
    assert_eq!(
        footer_with(
            &idle("? for shortcuts    auto  · Gemini 3.8 Flash · low"),
            Some(&families)
        ),
        pair("Gemini 3.8 Flash", "low"),
        "default footer without custom statusLine"
    );
    assert_eq!(
        footer_with(
            &idle("esc to cancel    auto  · Gemini 4 Argon · xhigh"),
            Some(&families)
        ),
        pair("Gemini 4 Argon", "xhigh"),
        "active generation footer without custom statusLine"
    );
    assert_eq!(
        footer_with(
            &idle("? for shortcuts    auto  · Orchestrator (Neon)"),
            Some(&families)
        ),
        bare("Orchestrator (Neon)"),
        "default footer with standalone orchestrator"
    );
    assert!(composer_ready(&idle(
        "? for shortcuts    auto  · Gemini 3.8 Flash · low"
    )));
    assert!(!composer_ready(&screen(&["Signing in..."], (0, 13))));
    for other in [
        "  ↑/↓ Navigate · enter Select",
        "assistant text (not an effort)",
        "> Gemini 3.8 Flash (Low)  gemini-3.8-flash-low",
        "",
    ] {
        assert_eq!(
            footer_with(&screen(&[other], (0, 0)), Some(&families)),
            None,
            "{other}"
        );
    }
}

#[test]
fn footer_stays_readable_above_an_open_completion_row() {
    let open = screen(
        &[
            RULE,
            "> /model gemini-3.8-flash-low",
            RULE,
            "> Gemini 3.8 Flash (Low)  gemini-3.8-flash-low",
            "",
            "  ↑/↓ Navigate · enter Select · tab Complete",
            STATUS,
            "",
        ],
        (1, 29),
    );
    assert_eq!(
        footer(&open),
        Some(("Gemini 4 Argon".to_owned(), Some("medium".to_owned())))
    );
}

#[test]
fn footer_stays_readable_while_the_agent_generates() {
    let working = screen(
        &[
            "> /model",
            "  ⎿  Model set to Gemini 3.8 Flash (High)",
            "⣷  Generating...",
            RULE,
            ">",
            RULE,
            "Gemini 3.8 Flash (High) (1.0M) │ 미니멀리즘* │ 0/1.0M │ 5h 24% (3h 7m) │ 7d 16% (6d 15h)",
            "",
        ],
        (4, 2),
    );
    assert_eq!(
        footer(&working),
        Some(("Gemini 3.8 Flash".to_owned(), Some("high".to_owned())))
    );
}

#[test]
fn only_an_empty_composer_or_mode_placeholder_between_borders_is_idle() {
    assert!(composer(&idle(STATUS), None));

    let prompt_fg = Color::Rgb(krill_proto::theme::Rgb {
        r: 122,
        g: 162,
        b: 247,
    });
    let hint_fg = Color::Rgb(krill_proto::theme::Rgb {
        r: 154,
        g: 165,
        b: 206,
    });
    let mut hinted = idle(STATUS);
    hinted.rows[2] = "> Auto mode: edits & safe commands auto-approved (shift+tab to cycle)"
        .chars()
        .enumerate()
        .map(|(idx, ch)| Cell {
            ch,
            fg: if idx == 0 {
                prompt_fg
            } else if idx >= 2 {
                hint_fg
            } else {
                Color::Default
            },
            ..Cell::default()
        })
        .collect();
    assert!(
        composer(&hinted, None),
        "agy 1.5.13 themed mode placeholder at column 2 is idle"
    );

    let mut truncated_40col = idle(STATUS);
    truncated_40col.rows[2] = "> Auto mode: edits & safe commands a..."
        .chars()
        .enumerate()
        .map(|(idx, ch)| Cell {
            ch,
            fg: if idx == 0 {
                prompt_fg
            } else if idx >= 2 {
                hint_fg
            } else {
                Color::Default
            },
            ..Cell::default()
        })
        .collect();
    assert!(composer(&truncated_40col, None));

    let mut dim_placeholder = idle(STATUS);
    dim_placeholder.rows[2] = "> Type your message..."
        .chars()
        .enumerate()
        .map(|(idx, ch)| Cell {
            ch,
            flags: if idx >= 2 {
                Flags::DIM
            } else {
                Flags::default()
            },
            ..Cell::default()
        })
        .collect();
    assert!(composer(&dim_placeholder, None));

    let mut slash_accent = idle(STATUS);
    slash_accent.rows[2] = "> /help"
        .chars()
        .enumerate()
        .map(|(idx, ch)| Cell {
            ch,
            fg: if idx == 0 || idx >= 2 {
                prompt_fg
            } else {
                Color::Default
            },
            ..Cell::default()
        })
        .collect();
    assert!(
        !composer(&slash_accent, None),
        "slash command is not placeholder"
    );

    let mut hidden = idle(STATUS);
    hidden.cursor.visible = false;
    assert!(
        composer(&hidden, None),
        "agy 1.5.13+ hides the hardware cursor and draws a fake inverse cursor"
    );
    hidden.rows[2] = "> Type a message"
        .chars()
        .enumerate()
        .map(|(idx, ch)| Cell {
            ch,
            flags: match idx.cmp(&2) {
                std::cmp::Ordering::Equal => Flags::INVERSE,
                std::cmp::Ordering::Greater => Flags::DIM,
                std::cmp::Ordering::Less => Flags::default(),
            },
            ..Cell::default()
        })
        .collect();
    assert!(
        composer(&hidden, None),
        "fake inverse cursor on dimmed placeholder"
    );
    let mut auth_login = idle(STATUS);
    auth_login.cursor.visible = false;
    auth_login.rows[0] = "You are not logged into Antigravity"
        .chars()
        .map(|ch| Cell {
            ch,
            ..Cell::default()
        })
        .collect();
    assert!(
        !composer(&auth_login, None),
        "auth login screen must be rejected"
    );
    assert!(
        !has_native_ui(&auth_login, &[]),
        "auth login screen must not authorize Antigravity model control"
    );
    assert!(
        !has_native_ui(&screen(&["READY"], (0, 0)), &[]),
        "plain mock shell screen must not authorize Antigravity model control"
    );
    assert!(
        has_native_ui(&screen(&[RULE, "> draft", RULE, STATUS], (1, 2)), &[]),
        "Antigravity composer with draft still authorizes queued model selection"
    );
    let mut moved = idle(STATUS);
    moved.cursor.column = 3;
    assert!(!composer(&moved, None), "cursor off the prompt");
    for row in ["> draft", "! sleep 7", "> Yes, I trust this folder"] {
        let busy = screen(&[RULE, row, RULE, STATUS], (1, 2));
        assert!(!composer(&busy, None), "{row}");
    }
    let unbounded = screen(&["text", ">", RULE, STATUS], (1, 2));
    assert!(!composer(&unbounded, None), "missing top border");
    let picker = screen(&["> Yes, I trust this folder", "  No, exit"], (0, 2));
    assert!(!composer(&picker, None), "consent screen");
}

#[test]
fn enter_needs_the_echo_and_the_exact_completion_row() {
    let families = parse(MODELS);
    let target = families[4].level(Some("low")).unwrap();
    let command = "/model gemini-3.8-flash-low";
    let with = |completion: &str| {
        screen(
            &[RULE, &format!("> {command}"), RULE, completion, "", STATUS],
            (1, 29),
        )
    };
    assert!(echoed(
        &with("> Gemini 3.8 Flash (Low)  gemini-3.8-flash-low"),
        command,
        target
    ));
    assert!(
        echoed(
            &with("> Gemini 3.8 Flash (Low)      gemini-3.8-flash-low"),
            command,
            target
        ),
        "agy 1.5.13 column-aligned 6-space padding"
    );
    assert!(
        echoed(
            &with("> Gemini 3.8 Flash (Low)  gemini-3.8-fla..."),
            command,
            target
        ),
        "44-column terminal"
    );
    assert!(
        echoed(&with("> Gemini 3.8 Flash (Low)"), command, target),
        "40-column terminal omitting id column"
    );
    let orch_carbon = families[2].level(None).unwrap();
    let orch_cmd = "/model gemini-pro-orchestrator";
    let multi_row = screen(
        &[
            RULE,
            &format!("> {orch_cmd}"),
            RULE,
            "  Orchestrator (Neon)         gemini-pro-orchestrator-neon",
            "> Orchestrator (Carbon)       gemini-pro-orchestrator",
            "  Orchestrator (Argon)        gemini-pro-orchestrator-argon",
            "",
            "  ↑/↓ Navigate · enter Select · tab Complete",
            STATUS,
        ],
        (1, 32),
    );
    assert!(
        echoed(&multi_row, orch_cmd, orch_carbon),
        "exact Orchestrator (Carbon) highlighted on second row"
    );
    for wrong in [
        "> Gemini 3.8 Flash (High)  gemini-3.8-flash-high",
        "> Gemini 3.8 Flash (Low)  gemini-4-arg...",
        "> Gemini 3.8 Flash (Low) extra",
        "> /model  Set a model, or run a single prompt on another model",
        "",
    ] {
        assert!(!echoed(&with(wrong), command, target), "{wrong}");
    }
    let other_draft = screen(
        &[
            RULE,
            "> /model gemini-4-argon-low",
            RULE,
            "> Gemini 3.8 Flash (Low)  gemini-3.8-flash-low",
        ],
        (1, 28),
    );
    assert!(!echoed(&other_draft, command, target));
}

#[test]
fn only_the_latest_native_line_confirms() {
    let after = |line: &str| screen(&[line, "", RULE, ">", RULE, STATUS], (3, 2));
    let label = "Gemini 3.8 Flash (Low)";
    assert!(confirmed(
        &after("  ⎿  Model set to Gemini 3.8 Flash (Low)"),
        label
    ));
    assert!(confirmed(
        &after("  ⎿  Model already set to Gemini 3.8 Flash (Low)"),
        label
    ));
    for line in [
        "  ⎿  Model set to Gemini 4 Argon (Medium)",
        "Model set to Gemini 3.8 Flash (Low)",
        "  ⎿  Effort set to high",
        "",
    ] {
        assert!(!confirmed(&after(line), label), "{line}");
    }
    let stale = screen(
        &[
            "  ⎿  Model set to Gemini 3.8 Flash (Low)",
            "newer output",
            RULE,
            ">",
            RULE,
        ],
        (3, 2),
    );
    assert!(!confirmed(&stale, label));
    let callout_and_wrap = screen(
        &[
            "> /model",
            "  ⎿  Model set to Gemini 4 Carbon",
            "     (Medium)",
            " ┃ Introducing Gemini 4 Carbon",
            " ┃ Our most advanced model yet!",
            " ┃ esc to dismiss",
            RULE,
            ">",
            RULE,
            "Gemini 4 Carbon (Medium) (1.0M) │ 0/1.0M",
        ],
        (7, 2),
    );
    assert!(
        confirmed(&callout_and_wrap, "Gemini 4 Carbon (Medium)"),
        "narrow wrapped acknowledgment above sticky callout banner confirms"
    );
    assert!(!confirmed(&callout_and_wrap, "Gemini 4 Carbon (High)"));
    let stale_behind_callout = screen(
        &[
            "  ⎿  Model set to Gemini 4 Carbon (Medium)",
            "> /help",
            " ┃ Introducing Gemini 4 Carbon",
            " ┃ esc to dismiss",
            RULE,
            ">",
            RULE,
        ],
        (5, 2),
    );
    assert!(!confirmed(
        &stale_behind_callout,
        "Gemini 4 Carbon (Medium)"
    ));
}

#[test]
fn a_visible_banner_outranks_the_installed_version() {
    assert!(verified(&idle(STATUS)));
    let scrolled = screen(&[RULE, ">", RULE, STATUS], (1, 2));
    assert!(
        verified(&scrolled),
        "banner gone: installed version decides"
    );
    let older = screen(
        &["   Antigravity CLI 1.4.11", RULE, ">", RULE, STATUS],
        (2, 2),
    );
    assert!(!verified(&older));
    let newer = screen(
        &["   Antigravity CLI 1.5.0", RULE, ">", RULE, STATUS],
        (2, 2),
    );
    assert!(verified(&newer));
    let prose = screen(
        &["Antigravity CLI understands your codebase", RULE, ">"],
        (2, 2),
    );
    assert!(verified(&prose), "prose is not a version banner");
}

fn fixture(tag: &str, version: &str, delay: &str) -> io::Result<(PathBuf, Context)> {
    let root = std::env::temp_dir().join(format!("krill-agy-{tag}-{}", std::process::id()));
    fs::remove_dir_all(&root).ok();
    let bin = root.join("home/.local/bin");
    fs::create_dir_all(&bin)?;
    let exe = bin.join("agy");
    let script = format!(
        "#!/bin/sh\nif [ \"$1\" = --version ]; then echo {version}; exit 0; fi\n\
         test \"$SSH_CONNECTION\" = krill && test \"$AGY_CLI_FORCE_FILE_TOKEN_STORAGE\" = 1 && test \"$1\" = \"--gemini_dir={}/account/.gemini\" && \
         test \"$2\" = models || exit 1\nsleep {delay}\ncat <<'ROWS'\n{MODELS}ROWS\n",
        root.display()
    );
    fs::write(&exe, script)?;
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o755))?;
    let context = Context {
        home: root.join("home"),
        cwd: root.clone(),
        agent: "agy".into(),
        config: Some(root.join("account")),
        env: Env::new(),
    };
    Ok((root, context))
}

#[test]
fn listing_uses_the_session_profile_and_the_home_install() {
    let (root, context) = fixture("fetch", "1.4.12", "0").unwrap();
    let families = fetch(context.config.as_deref(), &context.home).unwrap();
    assert_eq!(families.len(), 7);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_version_below_the_floor_never_lists_and_says_why() {
    let (root, context) = fixture("version", "1.4.11", "0").unwrap();
    assert!(matches!(
        fetch(context.config.as_deref(), &context.home),
        Err(UNVERIFIED)
    ));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_future_version_lists() {
    let (root, context) = fixture("future", "1.5.0", "0").unwrap();
    assert!(fetch(context.config.as_deref(), &context.home).is_ok());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_missing_install_says_why() {
    let root = std::env::temp_dir().join(format!("krill-agy-none-{}", std::process::id()));
    assert!(matches!(fetch(None, &root), Err(NOT_INSTALLED)));
}

#[test]
fn a_new_bot_gets_every_row_with_the_effort_in_its_id() {
    let (root, context) = fixture("bot", "1.4.12", "0").unwrap();
    Agy.settle(&context);
    let listed = launch_models(&context);
    assert_eq!(listed.reason, None);
    assert_eq!(listed.models.len(), 13, "{listed:?}");
    assert_eq!(
        listed.models[0],
        BotAgentModel {
            id: "gemini-4-argon-low".into(),
            label: "Gemini 4 Argon (Low)".into(),
        }
    );
    assert!(
        listed
            .models
            .iter()
            .any(|m| m.id == "gemini-pro-orchestrator")
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_poll_never_waits_for_the_listing() {
    let (root, context) = fixture("poll", "1.4.12", "1").unwrap();
    let first = Agy.catalog(&context);
    assert_eq!(first["items"], json!([]));
    assert_eq!(first["reason"], LOADING);
    Agy.settle(&context);
    let ready = Agy.catalog(&context);
    assert_eq!(ready["items"].as_array().unwrap().len(), 7, "{ready}");
    assert_eq!(ready["supported"], false, "listing alone grants no control");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn stops_waiting_listing_server_before_launch_gate_changes_account() {
    // Mirrors Orca `acp-listing-session-models.test.ts` (#46647): an in-flight listing must be
    // stopped before an account sign-in/switch mutates credentials, concurrent listings during
    // the op must fail as Stopped (not cached as probe failure), and subsequent listings succeed.
    let root = std::env::temp_dir().join(format!("krill-agy-gate-{}", std::process::id()));
    fs::remove_dir_all(&root).ok();
    let bin = root.join("home/.local/bin");
    fs::create_dir_all(&bin).unwrap();
    let started_flag = root.join("started");
    let exe = bin.join("agy");
    let script = format!(
        "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 1.5.14; exit 0; fi\n\
         touch '{}'\n\
         sleep 30\n",
        started_flag.display()
    );
    fs::write(&exe, script).unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    let cfg = root.join("account");
    let home = root.join("home");

    let cfg_bg = cfg.clone();
    let home_bg = home.clone();
    let handle = std::thread::spawn(move || fetch_gated(Some(&cfg_bg), &home_bg));

    let wait_deadline = Instant::now() + Duration::from_secs(5);
    while !started_flag.exists() && Instant::now() < wait_deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(started_flag.exists(), "listing process should have started");

    let mut refused = None;
    direct::agy::run_account_op(|| {
        // New listing while gate is held must be refused as Stopped, never a probe failure.
        refused = Some(fetch_gated(Some(&cfg), &home));
    });
    assert_eq!(refused, Some(Err(FetchError::Stopped)));

    let stopped = handle.join().unwrap();
    assert_eq!(
        stopped,
        Err(FetchError::Stopped),
        "in-flight listing must be stopped cleanly by the gate"
    );

    // Refresh via gate-stopped error must not cache a probe failure.
    let cfg_opt = Some(cfg.clone());
    lock(&CACHE).remove(&cfg_opt);
    direct::agy::run_account_op(|| {
        refresh(cfg_opt.as_deref(), &home);
    });
    {
        let cache = lock(&CACHE);
        let slot = cache.get(&cfg_opt);
        assert!(
            slot.and_then(|s| s.failure).is_none(),
            "gate refusal must not be cached as a probe failure"
        );
    }
    fs::remove_dir_all(root).ok();
}

#[test]
fn fold_listed_family_maps_multi_level_ids_and_keeps_standalone_ids() {
    // Mirrors Orca `antigravity-model-listing.test.ts` (#46941).
    let families = parse(MODELS);
    let listed = to_listed_models(&families);
    assert_eq!(
        krill_proto::agent::antigravity_listed_family_selection(
            "gemini-4-argon-medium",
            Some("medium"),
            &listed
        ),
        Some(("gemini-4-argon".to_owned(), "medium".to_owned()))
    );
    assert_eq!(
        krill_proto::agent::antigravity_listed_family_selection(
            "gemini-4-argon-medium",
            None,
            &listed
        ),
        Some(("gemini-4-argon".to_owned(), "medium".to_owned()))
    );
    assert_eq!(
        krill_proto::agent::antigravity_listed_family_selection(
            "gemini-4-argon-medium",
            Some("high"),
            &listed
        ),
        Some(("gemini-4-argon".to_owned(), "high".to_owned()))
    );
    assert_eq!(
        krill_proto::agent::antigravity_listed_family_selection(
            "gemini-4-argon-medium",
            Some("xhigh"),
            &listed
        ),
        None
    );
    assert_eq!(
        krill_proto::agent::antigravity_listed_family_selection(
            "gpt-oss-120b-medium",
            Some("medium"),
            &listed
        ),
        None
    );
    assert_eq!(
        krill_proto::agent::antigravity_listed_family_selection(
            "gemini-pro-orchestrator-neon",
            None,
            &listed
        ),
        None
    );
}

#[test]
fn classify_version_output_handles_leading_v_and_ignores_filenames() {
    assert_eq!(classify_version_output("agy v1.4.12\n"), VerifiedExe::Ok);
    assert_eq!(
        classify_version_output("Antigravity CLI V1.5.14\n"),
        VerifiedExe::Ok
    );
    assert_eq!(
        classify_version_output("agy.exe (flow.google.com) v1.5.0\n"),
        VerifiedExe::Ok
    );
    assert_eq!(
        classify_version_output("agy v1.3.9\n"),
        VerifiedExe::TooOld("1.3.9".to_owned())
    );
    assert_eq!(
        classify_version_output("agy.exe flow.google.com\n"),
        VerifiedExe::Failed(UNVERIFIED)
    );
}

#[test]
fn effort_supported_is_false_when_session_control_is_unsupported() {
    let families = parse(MODELS);
    let multi = &families[0]; // Gemini 4 Argon (low/medium/high)
    let standalone = &families[1]; // Orchestrator (Neon) (no efforts)
    assert!(!agy_effort_supported(false, Some(multi), Some("medium")));
    assert!(!agy_effort_supported(false, None, Some("high")));
    assert!(!agy_effort_supported(false, Some(standalone), Some("low")));
    assert!(agy_effort_supported(true, Some(multi), None));
    assert!(agy_effort_supported(true, Some(standalone), Some("medium")));
    assert!(!agy_effort_supported(true, Some(standalone), None));
}

#[test]
fn wrapped_footer_rows_reconstruct_model_and_effort_and_reject_time_fragments() {
    let families = parse(MODELS);
    let pair = |label: &str, effort: &str| Some((label.to_owned(), Some(effort.to_owned())));

    // Custom statusLine wrapped onto 2 rows (hard wrap without WRAPLINE).
    let wrapped_status = screen(
        &[
            "   Antigravity CLI 1.5.14",
            RULE,
            ">",
            RULE,
            "Gemini 4 Argon (High) (1.0M) │ 292k/1.0M │ 5h 25%",
            "(1h 48m) │ 7d 25% (6d 5h)",
            "",
        ],
        (2, 2),
    );
    assert_eq!(
        footer_with(&wrapped_status, Some(&families)),
        pair("Gemini 4 Argon", "high"),
        "wrapped statusLine must reconstruct full row rather than parsing (1h 48m)"
    );

    // Wrapped long branch/worktree segment must not be misparsed as standalone model.
    let wrapped_branch = screen(
        &[
            "   Antigravity CLI 1.5.14",
            RULE,
            ">",
            RULE,
            "Gemini 4 Argon (Medium) (1.0M) │ very-long-worktree-",
            "fix-branch │ 292k/1.0M │ 5h 25% (1h 48m)",
        ],
        (2, 2),
    );
    assert_eq!(
        footer_with(&wrapped_branch, Some(&families)),
        pair("Gemini 4 Argon", "medium"),
        "wrapped branch continuation row must not overshadow model label on first row"
    );

    // Default footer wrapped onto 2 rows.
    let wrapped_default = screen(
        &[
            "   Antigravity CLI 1.5.14",
            RULE,
            ">",
            RULE,
            "? for shortcuts    auto  · Gemini 3.8 Flash",
            "· low",
        ],
        (2, 2),
    );
    assert_eq!(
        footer_with(&wrapped_default, Some(&families)),
        pair("Gemini 3.8 Flash", "low"),
        "wrapped default footer reconstructs effort on second row"
    );

    // Soft-wrapped (WRAPLINE) mid-token split across rows.
    let mut soft_wrapped = screen(
        &[
            "   Antigravity CLI 1.5.14",
            RULE,
            ">",
            RULE,
            "Gemini 4 Argon (Me",
            "dium) (1.0M) │ 292k/1.0M",
        ],
        (2, 2),
    );
    if let Some(last) = soft_wrapped.rows[4].last_mut() {
        last.flags = Flags(last.flags.0 | Flags::WRAPLINE.0);
    }
    assert_eq!(
        footer_with(&soft_wrapped, Some(&families)),
        pair("Gemini 4 Argon", "medium"),
        "WRAPLINE soft-wrapped footer concatenates without inserting a space"
    );

    // Orphaned time/token fragments alone on screen must never parse as a model label.
    for junk in [
        "(1h 48m) │ 7d 25% (6d 5h)",
        "1h 48m │ 7d 25% (6d 5h)",
        "6d 5h │ 292k/1.0M",
        "292k │ 5h 25%",
    ] {
        assert_eq!(
            footer_with(&screen(&[junk], (0, 0)), Some(&families)),
            None,
            "time/token fragment must be rejected: {junk}"
        );
    }
}

#[test]
fn observe_folds_raw_transcript_model_and_effort_when_footer_is_unavailable() {
    let families = parse(MODELS);

    // Warm catalog, no screen footer -> folds level id to family + label + effort.
    let mut warm_status = json!({
        "agent": "agy",
        "model": "gemini-4-argon-high",
        "effort": null,
        "supported": true,
    });
    observe_screen_into(None, Some(&families), true, &mut warm_status);
    assert_eq!(warm_status["model"], "gemini-4-argon");
    assert_eq!(warm_status["model_label"], "Gemini 4 Argon");
    assert_eq!(warm_status["effort"], "high");
    assert_eq!(warm_status["effort_supported"], true);

    // Warm catalog, standalone model without effort -> sets label, keeps effort null & effort_supported false.
    let mut standalone_status = json!({
        "agent": "agy",
        "model": "gemini-pro-orchestrator-neon",
        "effort": null,
        "supported": true,
    });
    observe_screen_into(None, Some(&families), true, &mut standalone_status);
    assert_eq!(standalone_status["model"], "gemini-pro-orchestrator-neon");
    assert_eq!(standalone_status["model_label"], "Orchestrator (Neon)");
    assert!(standalone_status["effort"].is_null());
    assert_eq!(standalone_status["effort_supported"], false);

    // Cold catalog (families = None), no screen footer -> strips known effort suffix as fallback.
    let mut cold_status = json!({
        "agent": "agy",
        "model": "gemini-4-neon-high",
        "effort": null,
        "supported": false,
    });
    observe_screen_into(None, None, false, &mut cold_status);
    assert_eq!(cold_status["model"], "gemini-4-neon");
    assert_eq!(cold_status["effort"], "high");
    assert_eq!(cold_status["effort_supported"], false);

    // Cold catalog, standalone model -> suffix not stripped because "neon" is not an effort.
    let mut cold_standalone = json!({
        "agent": "agy",
        "model": "gemini-pro-orchestrator-neon",
        "effort": null,
        "supported": false,
    });
    observe_screen_into(None, None, false, &mut cold_standalone);
    assert_eq!(cold_standalone["model"], "gemini-pro-orchestrator-neon");
    assert!(cold_standalone["effort"].is_null());
}

#[test]
fn model_5_has_native_ui_accepts_banner_and_refresh_preserves_cache_and_settle_retries_failure() {
    let families = parse(MODELS);
    // Banner-only screen (e.g. while generating and footer/composer scrolled off) must still
    // prove native Agy UI when verified and not on the OAuth sign-in screen.
    let banner_only = screen(
        &["Antigravity CLI 1.4.12", "Generating response..."],
        (0, 1),
    );
    assert!(has_native_ui(&banner_only, &families));
    let auth_banner = screen(
        &[
            "Antigravity CLI 1.4.12",
            "Log in with Google",
            "Click here to authenticate",
        ],
        (0, 1),
    );
    assert!(!has_native_ui(&auth_banner, &families));

    // Transient refresh failure preserves existing cached families instead of wiping them.
    let (root, context) = fixture("transient-preserve", "1.4.12", "0").unwrap();
    Agy.settle(&context);
    let initial = cached(&context);
    assert!(initial.0.is_some());
    assert_eq!(initial.1, None);
    // Break the agy binary to simulate a transient refresh failure.
    let exe = root.join("home/.local/bin/agy");
    fs::write(&exe, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    refresh(context.config.as_deref(), &context.home);
    let after_transient = cached(&context);
    assert!(
        after_transient.0.is_some(),
        "transient refresh failure must preserve previously cached families"
    );
    assert_eq!(
        after_transient.1, None,
        "transient failure must not set failure while cached families exist"
    );
    fs::remove_dir_all(&root).ok();

    // Explicit settle() must immediately retry a cold cached failure once the binary recovers.
    let (root2, context2) = fixture("settle-retry", "1.4.12", "0").unwrap();
    let exe2 = root2.join("home/.local/bin/agy");
    let good_script = fs::read_to_string(&exe2).unwrap();
    fs::write(
        &exe2,
        "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 1.4.12; exit 0; fi\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&exe2, fs::Permissions::from_mode(0o755)).unwrap();
    Agy.settle(&context2);
    assert!(cached(&context2).0.is_none());
    assert!(cached(&context2).1.is_some());

    // Restore working script; explicit settle() must retry without waiting 30s RETRY cooldown.
    fs::write(&exe2, good_script).unwrap();
    fs::set_permissions(&exe2, fs::Permissions::from_mode(0o755)).unwrap();
    Agy.settle(&context2);
    assert!(
        cached(&context2).0.is_some(),
        "explicit settle() must retry immediately after transient cold failure"
    );
    assert_eq!(cached(&context2).1, None);
    fs::remove_dir_all(&root2).ok();
}

#[test]
fn model_6_resolve_model_selection_preserves_live_footer_effort_before_default() {
    use std::io::Write as _;
    use std::sync::Arc;

    let (root, context) = fixture("effort-preserve", "1.4.12", "0").unwrap();
    Agy.settle(&context);

    let reg = Arc::new(crate::registry::Registry::new(None, Some(&root)));
    let sid = krill_proto::SessionId(9201);
    let mut peer = reg
        .insert_mock_live_session_for_test(sid, root.clone())
        .unwrap();
    let footer = "\x1b[2J\x1b[HAntigravity CLI 1.4.12\r\n? for shortcuts    auto  · Gemini 4 Argon · high\r\n";
    peer.write_all(footer.as_bytes()).unwrap();
    let tap = reg.session_tap(sid).unwrap();
    tap.wait_timeout(Duration::from_secs(1), |p| p.end > 0);
    std::thread::sleep(Duration::from_millis(30));

    let weak = Arc::downgrade(&reg);
    let live = Live {
        registry: &weak,
        dir: Some(&root),
        session: sid,
        screen_cache: std::sync::OnceLock::new(),
    };
    let resolved = Agy
        .resolve_model_selection(&context, &live, "gemini-3.8-flash", None)
        .expect("resolve_model_selection must succeed");
    assert_eq!(resolved.model.as_deref(), Some("gemini-3.8-flash"));
    assert_eq!(
        resolved.effort.as_deref(),
        Some("high"),
        "switching model without explicit effort must preserve live footer effort"
    );

    drop(peer);
    fs::remove_dir_all(&root).ok();
}

#[test]
fn narrow_mobile_wrapped_model_command_and_truncated_menu_label_match() {
    let families = parse(MODELS);
    let orch_neon = families[1].level(None).unwrap();
    let cmd = "/model gemini-pro-orchestrator-neon";

    // 1) Word-wrapped 2-line `/model` command inside bordered 36-col mobile composer,
    //    menu row right below `bottom_border + 1`, with `...`-truncated narrow label.
    let wrapped_word = screen(
        &[
            RULE,
            "> /model",
            "  gemini-pro-orchestrator-neon",
            RULE,
            "> Orchestrator (Ne...",
            "",
            STATUS,
        ],
        (2, 30),
    );
    assert!(composer(&wrapped_word, Some(cmd)));
    assert_eq!(composer_bounds(&wrapped_word, Some(cmd)), Some((1, 3)));
    assert!(
        echoed(&wrapped_word, cmd, orch_neon),
        "wrapped 2-line command with narrow truncated label below bottom border must match"
    );

    // 2) Mid-word wrapped 2-line `/model` command (hidden Ink cursor) + `...` label with id column.
    let mut wrapped_mid = screen(
        &[
            RULE,
            "> /model gemini-pro-orchestra",
            "  tor-neon",
            RULE,
            "> Orchestrator (Ne...  gemini-pro-...",
            STATUS,
        ],
        (0, 0),
    );
    wrapped_mid.cursor.visible = false;
    assert!(composer(&wrapped_mid, Some(cmd)));
    assert!(echoed(&wrapped_mid, cmd, orch_neon));

    // 3) Narrow truncated label matching `> Gemini Pro Orch...` against a long label.
    let long_level = Level {
        effort: None,
        id: "gemini-pro-orchestrator-neon".to_owned(),
        label: "Gemini Pro Orchestrator (Neon)".to_owned(),
    };
    let narrow_trunc = screen(
        &[
            RULE,
            "> /model gemini-pro-",
            "  orchestrator-neon",
            RULE,
            "> Gemini Pro Orch...",
            STATUS,
        ],
        (2, 19),
    );
    assert!(echoed(&narrow_trunc, cmd, &long_level));

    // 4) Wrong label or forged command must still fail closed.
    let wrong_label = screen(
        &[
            RULE,
            "> /model",
            "  gemini-pro-orchestrator-neon",
            RULE,
            "> Gemini 4 Argon...",
            STATUS,
        ],
        (2, 30),
    );
    assert!(!echoed(&wrong_label, cmd, orch_neon));

    let wrong_cmd = screen(
        &[
            RULE,
            "> /model",
            "  gemini-pro-orchestrator-argon",
            RULE,
            "> Orchestrator (Ne...",
            STATUS,
        ],
        (2, 31),
    );
    assert!(!echoed(&wrong_cmd, cmd, orch_neon));
}

#[test]
fn normalize_agy_target_prevents_double_nesting_and_unifies_host_default() {
    let home = Path::new("/Users/u");

    // Host default paths always normalize to native keyring (ssh=false, cache_key=None).
    for cfg in [
        None,
        Some(Path::new("")),
        Some(Path::new("/Users/u")),
        Some(Path::new("/Users/u/")),
        Some(Path::new("/Users/u/.gemini")),
        Some(Path::new("/Users/u/.gemini/")),
        Some(Path::new("/Users/u/.gemini/antigravity-cli")),
        Some(Path::new("/Users/u/.gemini/antigravity-cli/")),
    ] {
        let target = normalize_agy_target(home, cfg);
        assert_eq!(target.cache_key, None, "host config={cfg:?}");
        assert_eq!(
            target.gemini_dir,
            Some(PathBuf::from("/Users/u/.gemini")),
            "host config={cfg:?}"
        );
        assert!(!target.ssh, "host config={cfg:?} must use native keyring");
    }

    // Isolated profile paths keep ssh=true, share one cache key, and never double-nest `.gemini`.
    let expected_isolated = PathBuf::from("/tmp/prof/.gemini");
    for cfg in [
        Path::new("/tmp/prof"),
        Path::new("/tmp/prof/.gemini"),
        Path::new("/tmp/prof/.gemini/antigravity-cli"),
        Path::new("/tmp/prof/.gemini/antigravity-cli/"),
    ] {
        let target = normalize_agy_target(home, Some(cfg));
        assert_eq!(
            target.cache_key.as_ref(),
            Some(&expected_isolated),
            "isolated config={cfg:?}"
        );
        assert_eq!(
            target.gemini_dir.as_ref(),
            Some(&expected_isolated),
            "isolated config={cfg:?}"
        );
        assert!(
            target.ssh,
            "isolated config={cfg:?} must force file storage"
        );
    }
}

#[test]
fn fetch_with_host_account_home_uses_native_keyring_without_double_gemini_dir() {
    let root = std::env::temp_dir().join(format!(
        "krill-agy-host-default-normalize-{}",
        std::process::id()
    ));
    fs::remove_dir_all(&root).ok();
    let home = root.join("home");
    let bin = home.join(".local/bin");
    fs::create_dir_all(&bin).unwrap();
    let exe = bin.join("agy");
    let expected_gemini = home.join(".gemini");
    let script = format!(
        "#!/bin/sh\n\
         if [ \"$1\" = --version ]; then echo 1.5.17; exit 0; fi\n\
         test -z \"$SSH_CONNECTION\" && test -z \"$AGY_CLI_FORCE_FILE_TOKEN_STORAGE\" || exit 2\n\
         test \"$1\" = \"--gemini_dir={}\" && test \"$2\" = models || exit 3\n\
         cat <<'ROWS'\n{MODELS}ROWS\n",
        expected_gemini.display()
    );
    fs::write(&exe, script).unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();

    for cfg in [
        home.join(".gemini/antigravity-cli"),
        home.join(".gemini"),
        home.clone(),
    ] {
        let families =
            fetch(Some(&cfg), &home).unwrap_or_else(|e| panic!("host config {cfg:?} failed: {e}"));
        assert_eq!(families.len(), 7);
        assert!(
            !home.join(".gemini/antigravity-cli/.gemini").exists(),
            "must never create nested .gemini under antigravity-cli"
        );
    }

    // Isolated profile `<prof>/.gemini/antigravity-cli` must pass `--gemini_dir=<prof>/.gemini` with ssh=true.
    let prof = root.join("prof");
    let prof_gemini = prof.join(".gemini");
    let script_iso = format!(
        "#!/bin/sh\n\
         if [ \"$1\" = --version ]; then echo 1.5.17; exit 0; fi\n\
         test \"$SSH_CONNECTION\" = krill && test \"$AGY_CLI_FORCE_FILE_TOKEN_STORAGE\" = 1 || exit 2\n\
         test \"$1\" = \"--gemini_dir={}\" && test \"$2\" = models || exit 3\n\
         cat <<'ROWS'\n{MODELS}ROWS\n",
        prof_gemini.display()
    );
    fs::write(&exe, script_iso).unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    for cfg in [
        prof.clone(),
        prof.join(".gemini"),
        prof.join(".gemini/antigravity-cli"),
    ] {
        let families = fetch(Some(&cfg), &home)
            .unwrap_or_else(|e| panic!("isolated config {cfg:?} failed: {e}"));
        assert_eq!(families.len(), 7);
        assert!(!prof.join(".gemini/antigravity-cli/.gemini").exists());
        assert!(!prof.join(".gemini/.gemini").exists());
    }
    fs::remove_dir_all(&root).ok();
}
