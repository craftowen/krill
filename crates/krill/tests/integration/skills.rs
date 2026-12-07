//! Automatic bundled skill discovery/update without a GUI or provider/model call.
#![expect(clippy::unwrap_used, reason = "isolated integration test helpers")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const CLI: &str = env!("CARGO_BIN_EXE_krill");

fn home(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("krill-skill-cli-{tag}-{}", std::process::id()));
    fs::remove_dir_all(&root).ok();
    fs::create_dir_all(&root).unwrap();
    root
}

fn command(home: &Path) -> Command {
    let mut cmd = Command::new(CLI);
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("KRILL_") || name.starts_with("MK_") {
            cmd.env_remove(key);
        }
    }
    cmd.env("HOME", home)
        .env("USERPROFILE", home)
        .env("LOCALAPPDATA", home.join("local"))
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("CODEX_HOME", home.join(".codex"))
        .stdin(Stdio::null());
    cmd
}

fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn reference_search_preserves_text_json_order_and_empty_results() {
    let root = home("reference-search");
    let state = root.join("state");
    let mut store = krill_proto::orchestration::WorktreeStore::default();
    store
        .add_reference("/repo/Zebra", "https://example.com/First")
        .unwrap();
    store
        .add_reference("/repo/Zebra", "https://example.com/second")
        .unwrap();
    store
        .add_reference("/repo/Alpha", "https://elsewhere.test/First")
        .unwrap();
    store.save(&state).unwrap();
    let run = |args: &[&str]| {
        success(
            command(&root)
                .env("KRILL_STATE_DIR", &state)
                .args(args)
                .output()
                .unwrap(),
        )
    };
    assert_eq!(
        run(&["reference", "find", " FIRST "]),
        "/repo/Alpha\thttps://elsewhere.test/First\n/repo/Zebra\thttps://example.com/First\n"
    );
    let json: serde_json::Value =
        serde_json::from_str(&run(&["reference", "find", " zebra ", "--json"])).unwrap();
    assert_eq!(
        json,
        serde_json::json!([
            {"worktree": "/repo/Zebra", "url": "https://example.com/First"},
            {"worktree": "/repo/Zebra", "url": "https://example.com/second"}
        ])
    );
    assert_eq!(run(&["reference", "search", "missing"]), "");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&run(&[
            "reference",
            "search",
            "missing",
            "--json"
        ]))
        .unwrap(),
        serde_json::json!([])
    );
    assert_eq!(run(&["reference", "find"]).lines().count(), 3);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn cli_start_automatically_installs_and_updates_owned_skills_and_keeps_orca() {
    let home = home("auto");
    let orca = home.join(".gemini/config/skills/orchestration");
    fs::create_dir_all(&orca).unwrap();
    fs::write(orca.join("SKILL.md"), "external Orca discovery stub").unwrap();
    success(
        command(&home)
            .args(["skills", "list", "--json"])
            .output()
            .unwrap(),
    );
    for root in krill_proto::orchestration::skill_directories(&home, "all") {
        assert!(
            root.join("artifacts/SKILL.md").is_file(),
            "{}",
            root.display()
        );
        assert!(
            root.join("krill-orchestration/references/worker-contract.md")
                .is_file()
        );
        assert!(root.join("krig/SKILL.md").is_file(), "{}", root.display());
        assert!(root.join("krig/scripts/route.mjs").is_file());
    }
    let installed = home.join(".gemini/antigravity-cli/skills/krill-orchestration/SKILL.md");
    fs::write(&installed, "old version\n<!-- krill-managed-skill -->\n").unwrap();
    let canonical = success(
        command(&home)
            .args(["skills", "get", "krill-orchestration"])
            .output()
            .unwrap(),
    );
    let current = fs::read_to_string(installed).unwrap();
    assert!(current.contains("name: krill-orchestration\n"));
    assert!(current.contains("# Krill orchestration"));
    assert!(canonical.contains("# Krill orchestration"));
    assert_eq!(
        fs::read_to_string(orca.join("SKILL.md")).unwrap(),
        "external Orca discovery stub"
    );
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn isolated_state_and_hot_hook_do_not_trigger_host_skill_installation() {
    let home = home("isolated");
    success(
        command(&home)
            .env("KRILL_STATE_DIR", home.join("state"))
            .args(["skills", "list", "--json"])
            .output()
            .unwrap(),
    );
    assert!(!home.join(".claude/skills").exists());
    success(
        command(&home)
            .args(["hook", "agy", "Stop"])
            .output()
            .unwrap(),
    );
    assert!(!home.join(".gemini/config/skills").exists());
    success(
        command(&home)
            .env("KRILL_STATE_DIR", home.join("state"))
            .args([
                "skills",
                "install",
                "krill-orchestration",
                "--target",
                "antigravity",
                "--global",
                "--json",
            ])
            .output()
            .unwrap(),
    );
    for root in krill_proto::orchestration::skill_directories(&home, "agy") {
        assert!(root.join("krill-orchestration/SKILL.md").is_file());
    }
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn relative_manual_install_refuses_a_symlink_directory() {
    use std::os::unix::fs::symlink;
    let home = home("relative-symlink");
    let outside = home.join("outside");
    fs::create_dir_all(&outside).unwrap();
    symlink(&outside, home.join("redirect")).unwrap();
    let output = command(&home)
        .current_dir(&home)
        .env("KRILL_STATE_DIR", home.join("state"))
        .args([
            "skills",
            "install",
            "orchestration",
            "--dir",
            "redirect",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(1),
        "runtime symlink rejection must exit 1 (not usage exit 2)"
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("symlink"));
    assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
    fs::remove_dir_all(home).unwrap();
}

#[cfg(unix)]
#[test]
fn install_all_targets_skips_symlinked_cursor_root_and_installs_remaining_roots() {
    use std::os::unix::fs::symlink;

    let home = home("all-targets-symlink");
    let shared_skills = home.join(".agents/skills");
    let cursor_dir = home.join(".cursor");
    fs::create_dir_all(&shared_skills).unwrap();
    fs::create_dir_all(&cursor_dir).unwrap();
    symlink(&shared_skills, cursor_dir.join("skills")).unwrap();

    let output = command(&home)
        .env("KRILL_STATE_DIR", home.join("state"))
        .args(["skills", "install", "krill", "--target", "all", "--json"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "install --target all should succeed across writable roots (stderr={stderr})"
    );
    let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let installed = parsed["installed"].as_array().unwrap();
    assert!(
        installed
            .iter()
            .any(|p| p.as_str().is_some_and(|s| s.contains(".claude/skills"))),
        "expected writable roots installed: {installed:?}"
    );
    assert!(
        stderr.contains(".cursor/skills"),
        "expected skip notice: {stderr}"
    );
    fs::remove_dir_all(home).unwrap();
}
