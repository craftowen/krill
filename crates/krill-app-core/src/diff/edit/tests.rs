use super::*;
use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext};
use std::process::Command;
use std::sync::Mutex;

#[derive(Default)]
struct Fake {
    edits: Mutex<Vec<Edit>>,
    discards: Mutex<Vec<Vec<u8>>>,
    fail: Mutex<bool>,
    no_sync_feature: Mutex<bool>,
    no_remote: Mutex<bool>,
    sync: Mutex<(u64, u64)>,
    generated: Mutex<Option<Result<String, String>>>,
}
impl EditSource for Fake {
    fn edit(&self, _: &Path, edit: Edit) -> io::Result<()> {
        self.edits.lock().unwrap().push(edit);
        if *self.fail.lock().unwrap() {
            Err(io::Error::other("hook rejected"))
        } else {
            Ok(())
        }
    }

    fn discard(&self, _: &Path, _: &Path, file: &ChangedFile) -> io::Result<()> {
        self.discards.lock().unwrap().push(file.path.clone());
        if *self.fail.lock().unwrap() {
            Err(io::Error::other("discard failed"))
        } else {
            Ok(())
        }
    }

    fn supports_sync(&self) -> bool {
        !*self.no_sync_feature.lock().unwrap()
    }

    fn has_remote(&self, _: &Path) -> bool {
        !*self.no_remote.lock().unwrap()
    }

    fn branch_sync(&self, _: &Path) -> (u64, u64) {
        *self.sync.lock().unwrap()
    }

    fn generate_commit_message(&self, _: &Path) -> io::Result<String> {
        match self.generated.lock().unwrap().clone() {
            Some(Ok(msg)) => Ok(msg),
            Some(Err(err)) => Err(io::Error::other(err)),
            None => Ok("feat: auto generated commit".into()),
        }
    }
}

#[gpui::test]
fn stage_unstage_discard_multiline_commit_cmd_enter_failure_and_retry(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let fake = Arc::new(Fake::default());
    let (panel, cx) = cx.add_window_view(|window, cx| {
        let mut p = Panel::unconnected("/repo".into(), cx);
        p.visible = false;
        p.editing.source = fake.clone();
        p.changes = Changes {
            files: vec![ChangedFile {
                path: b"file".into(),
                old_path: None,
                status: *b"MM",
                staged: None,
                unstaged: None,
            }],
            limited: false,
        };
        drop(p.render_editor(window, cx));
        p
    });
    cx.run_until_parked();

    // Worktree tab shows Discard + Stage buttons and hides Unstage button.
    assert!(cx.debug_bounds("git-discard-0").is_some());
    assert!(cx.debug_bounds("git-stage-0").is_some());
    assert!(cx.debug_bounds("git-unstage-0").is_none());

    // Discard opens confirmation prompt; Cancel leaves discards empty, Confirm runs discard.
    click("git-discard-0", cx);
    assert!(cx.pending_prompt().is_some());
    cx.simulate_prompt_answer(text::CANCEL.get());
    cx.run_until_parked();
    assert!(fake.discards.lock().unwrap().is_empty());

    click("git-discard-0", cx);
    assert!(cx.pending_prompt().is_some());
    cx.simulate_prompt_answer(text::DISCARD.get());
    cx.run_until_parked();
    assert_eq!(*fake.discards.lock().unwrap(), [b"file".to_vec()]);

    click("git-stage-0", cx);
    cx.run_until_parked();

    // Switching to Staged (`comparison-1`) shows Unstage button and hides Stage + Discard buttons.
    click("comparison-1", cx);
    cx.run_until_parked();
    assert!(cx.debug_bounds("git-unstage-0").is_some());
    assert!(cx.debug_bounds("git-stage-0").is_none());
    assert!(cx.debug_bounds("git-discard-0").is_none());

    click("git-unstage-0", cx);
    cx.run_until_parked();
    assert_eq!(
        *fake.edits.lock().unwrap(),
        [
            Edit::Stage {
                path: b"file".into(),
                old_path: None
            },
            Edit::Unstage {
                path: b"file".into(),
                old_path: None
            }
        ]
    );

    // Empty commit message shows validation note without OS prompt.
    click("git-commit", cx);
    cx.run_until_parked();
    assert!(cx.pending_prompt().is_none());
    assert_eq!(fake.edits.lock().unwrap().len(), 2);

    // Multiline commit message submits directly without an OS warning prompt.
    let multiline_msg = "한글 커밋 제목\n\n- 본문 첫 줄\n- 본문 둘째 줄";
    panel.update_in(cx, |p, window, cx| {
        p.editing.input.as_ref().unwrap().update(cx, |input, cx| {
            input.set_value(multiline_msg, window, cx);
            input.focus(window, cx);
        });
    });
    cx.run_until_parked();
    *fake.fail.lock().unwrap() = true;
    click("git-commit", cx);
    assert!(
        cx.pending_prompt().is_none(),
        "normal commit must not pop up an OS warning confirmation dialog"
    );
    cx.run_until_parked();
    panel.read_with(cx, |p, cx| {
        assert_eq!(p.editing.note, "hook rejected");
        assert!(!p.editing.busy);
        assert_eq!(
            p.editing.input.as_ref().unwrap().read(cx).value(),
            multiline_msg
        );
    });

    // Pressing Cmd+Enter inside the commit textarea submits the multiline commit directly.
    *fake.fail.lock().unwrap() = false;
    panel.update_in(cx, |p, window, cx| {
        p.editing
            .input
            .as_ref()
            .unwrap()
            .update(cx, |input, cx| input.focus(window, cx));
    });
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-enter"
    } else {
        "ctrl-enter"
    });
    cx.run_until_parked();
    panel.read_with(cx, |p, cx| {
        assert!(
            p.editing
                .input
                .as_ref()
                .is_none_or(|input| input.read(cx).value().is_empty())
        );
    });
    assert_eq!(
        fake.edits.lock().unwrap().last(),
        Some(&Edit::Commit {
            message: multiline_msg.into()
        })
    );
}

#[gpui::test]
fn commit_textarea_plain_enter_inserts_newline(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let fake = Arc::new(Fake::default());
    let (panel, cx) = cx.add_window_view(|window, cx| {
        let mut p = Panel::unconnected("/repo".into(), cx);
        p.visible = false;
        p.editing.source = fake.clone();
        p.changes = Changes {
            files: vec![ChangedFile {
                path: b"file".into(),
                old_path: None,
                status: *b"MM",
                staged: None,
                unstaged: None,
            }],
            limited: false,
        };
        drop(p.render_editor(window, cx));
        p
    });
    cx.run_until_parked();
    panel.update_in(cx, |p, window, cx| {
        p.editing.input.as_ref().unwrap().update(cx, |input, cx| {
            input.focus(window, cx);
        });
    });
    cx.run_until_parked();
    // Type "hi" then plain Enter: inserts exactly one newline natively and
    // must not submit (no staged-commit edit recorded).
    cx.simulate_keystrokes("h i");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    panel.read_with(cx, |p, cx| {
        assert_eq!(
            p.editing
                .input
                .as_ref()
                .unwrap()
                .read(cx)
                .value()
                .to_string(),
            "hi\n"
        );
    });
    assert!(fake.edits.lock().unwrap().is_empty());
}

#[test]
fn unsupported_daemon_receives_no_mutation_bytes() {
    let mut wire = io::Cursor::new(Vec::new());
    let req = Request::GitEdit {
        repo: b"/repo".into(),
        edit: Edit::Commit {
            message: "m".into(),
        },
    };
    assert_eq!(
        exchange(FEAT_CONTROL, &mut wire, &req).unwrap_err().kind(),
        io::ErrorKind::Unsupported
    );
    assert!(wire.get_ref().is_empty());

    // A peer that negotiated FEAT_GIT_EDIT (1<<48) without FEAT_GIT_SYNC (1<<41)
    // must never receive Push, Pull, Sync, or CommitAndPush bytes on the wire.
    let legacy_edit_features = FEAT_CONTROL | FEAT_GIT_EDIT;
    for sync_edit in [
        Edit::Push,
        Edit::Pull,
        Edit::Sync,
        Edit::CommitAndPush {
            message: "feat: sync".into(),
        },
    ] {
        let mut sync_wire = io::Cursor::new(Vec::new());
        let sync_req = Request::GitEdit {
            repo: b"/repo".into(),
            edit: sync_edit,
        };
        assert_eq!(
            exchange(legacy_edit_features, &mut sync_wire, &sync_req)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Unsupported
        );
        assert!(sync_wire.get_ref().is_empty());
    }
}

#[gpui::test]
fn peer_without_feat_git_sync_disables_sync_buttons_and_never_sends_sync_edits(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_component::init);
    let fake = Arc::new(Fake::default());
    *fake.no_sync_feature.lock().unwrap() = true;
    let (panel, cx) = cx.add_window_view(|window, cx| {
        let mut p = Panel::unconnected("/repo".into(), cx);
        p.visible = false;
        p.editing.source = fake.clone();
        p.changes = Changes {
            files: vec![ChangedFile {
                path: b"src/lib.rs".into(),
                old_path: None,
                status: *b"MM",
                staged: None,
                unstaged: None,
            }],
            limited: false,
        };
        p.refresh_branch_sync(cx);
        drop(p.render_editor(window, cx));
        p
    });
    cx.run_until_parked();
    panel.read_with(cx, |p, _| {
        assert!(!p.editing.sync_supported());
    });

    panel.update_in(cx, |p, window, cx| {
        p.editing.input.as_ref().unwrap().update(cx, |input, cx| {
            input.set_value("feat: local commit only", window, cx);
        });
    });
    cx.run_until_parked();

    // Clicking disabled sync buttons or invoking sync actions directly must never send sync Edits.
    click("git-pull", cx);
    cx.run_until_parked();
    click("git-push", cx);
    cx.run_until_parked();
    click("git-sync", cx);
    cx.run_until_parked();
    click("git-commit-push", cx);
    cx.run_until_parked();
    assert!(cx.pending_prompt().is_none());
    panel.update(cx, |p, cx| {
        p.run_git_action(Edit::Pull, cx);
        p.run_git_action(Edit::Push, cx);
        p.run_git_action(Edit::Sync, cx);
    });
    cx.run_until_parked();
    assert!(fake.edits.lock().unwrap().is_empty());

    // Stage and Commit remain available with FEAT_GIT_EDIT alone.
    click("git-stage-0", cx);
    cx.run_until_parked();
    click("git-commit", cx);
    assert!(cx.pending_prompt().is_none());
    cx.run_until_parked();
    assert_eq!(
        *fake.edits.lock().unwrap(),
        [
            Edit::Stage {
                path: b"src/lib.rs".into(),
                old_path: None,
            },
            Edit::Commit {
                message: "feat: local commit only".into(),
            },
        ]
    );
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let bounds = cx.debug_bounds(selector).unwrap();
    cx.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());
}

#[gpui::test]
fn hunk_and_line_discard_ask_before_applying(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (panel, cx) = cx.add_window_view(|_, cx| {
        let mut p = Panel::unconnected("/repo-that-does-not-exist".into(), cx);
        p.visible = false;
        p.raw_patch = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1 +1 @@\n-a\n+b\n".into();
        p
    });
    panel.update_in(cx, |p, window, cx| p.discard_hunk(0, window, cx));
    assert!(cx.pending_prompt().is_some());
    panel.read_with(cx, |p, _| assert!(p.editing.busy));
    cx.simulate_prompt_answer(text::CANCEL.get());
    cx.run_until_parked();
    panel.read_with(cx, |p, _| {
        assert!(!p.editing.busy);
        assert!(p.editing.note.is_empty());
    });
}

#[gpui::test]
fn repository_switch_cancels_pending_discard_confirmation(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let fake = Arc::new(Fake::default());
    let (panel, cx) = cx.add_window_view(|window, cx| {
        let mut p = Panel::unconnected("/old".into(), cx);
        p.visible = false;
        p.editing.source = fake.clone();
        p.changes.files.push(ChangedFile {
            path: b"file".into(),
            old_path: None,
            status: *b".M",
            staged: None,
            unstaged: None,
        });
        drop(p.render_editor(window, cx));
        p
    });
    panel.update_in(cx, |p, window, cx| {
        p.confirm_discard_file(0, window, cx);
    });
    assert!(cx.pending_prompt().is_some());
    panel.update(cx, |p, cx| p.set_repo("/new".into(), cx));
    cx.simulate_prompt_answer(text::DISCARD.get());
    cx.run_until_parked();
    assert!(fake.discards.lock().unwrap().is_empty());
    panel.read_with(cx, |p, _| assert!(!p.editing.busy));
}

#[gpui::test]
fn push_pull_sync_commit_and_push_and_sync_count_badges(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let fake = Arc::new(Fake::default());
    *fake.sync.lock().unwrap() = (3, 2);
    let (panel, cx) = cx.add_window_view(|window, cx| {
        let mut p = Panel::unconnected("/repo".into(), cx);
        p.visible = false;
        p.editing.source = fake.clone();
        p.changes = Changes {
            files: vec![ChangedFile {
                path: b"src/main.rs".into(),
                old_path: None,
                status: *b"M.",
                staged: None,
                unstaged: None,
            }],
            limited: false,
        };
        p.refresh_branch_sync(cx);
        drop(p.render_editor(window, cx));
        p
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("git-sync-counts").is_some());
    panel.read_with(cx, |p, _| {
        assert_eq!((p.editing.ahead, p.editing.behind), (3, 2));
    });

    click("git-pull", cx);
    cx.run_until_parked();
    click("git-push", cx);
    cx.run_until_parked();
    click("git-sync", cx);
    cx.run_until_parked();

    panel.update_in(cx, |p, window, cx| {
        p.editing.input.as_ref().unwrap().update(cx, |input, cx| {
            input.set_value("feat: sync all", window, cx);
        });
    });
    cx.run_until_parked();
    click("git-commit-push", cx);
    assert!(cx.pending_prompt().is_none());
    cx.run_until_parked();

    assert_eq!(
        *fake.edits.lock().unwrap(),
        [
            Edit::Pull,
            Edit::Push,
            Edit::Sync,
            Edit::CommitAndPush {
                message: "feat: sync all".into()
            }
        ]
    );
}

#[gpui::test]
fn ai_commit_message_generation_and_recovery_banner_prompt_injection(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let fake = Arc::new(Fake::default());
    *fake.generated.lock().unwrap() = Some(Ok("feat(git): add recovery banner".into()));
    let sent_prompts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sent_clone = Arc::clone(&sent_prompts);

    let (panel, cx) = cx.add_window_view(|window, cx| {
        let mut p = Panel::unconnected("/repo/wt".into(), cx);
        p.visible = false;
        p.editing.source = fake.clone();
        p.changes = Changes {
            files: vec![ChangedFile {
                path: b"src/diff/edit.rs".into(),
                old_path: None,
                status: *b"M.",
                staged: None,
                unstaged: None,
            }],
            limited: false,
        };
        drop(p.render_editor(window, cx));
        p
    });
    cx.update(|_, cx| {
        cx.subscribe(&panel, move |_, event: &SendComments, _| {
            sent_clone.lock().unwrap().push(event.0.clone());
        })
        .detach();
    });
    cx.run_until_parked();

    // 1. Click AI sparkle button to auto-generate commit message.
    click("git-ai-commit", cx);
    cx.run_until_parked();
    panel.read_with(cx, |p, cx| {
        assert_eq!(
            p.editing.input.as_ref().unwrap().read(cx).value(),
            "feat(git): add recovery banner"
        );
    });

    // 2. Trigger a failed commit (e.g. pre-commit hook failure) and verify recovery banner appears.
    *fake.fail.lock().unwrap() = true;
    click("git-commit", cx);
    assert!(cx.pending_prompt().is_none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("git-recovery-banner").is_some());
    assert!(cx.debug_bounds("git-recovery-fix").is_some());

    // 3. Click "Ask AI agent to fix" and verify recovery prompt is emitted via SendComments.
    click("git-recovery-fix", cx);
    cx.run_until_parked();
    let prompts = sent_prompts.lock().unwrap();
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].contains("git commit"));
    assert!(prompts[0].contains("/repo/wt"));
    assert!(prompts[0].contains("hook rejected"));
    assert!(prompts[0].contains("src/diff/edit.rs"));
    drop(prompts);

    // 4. Simulate Shell confirming prompt delivery -> banner clears and status note updates.
    panel.update(cx, |p, cx| {
        p.comments_sent(crate::diff::CommentSource::GitRecovery, true, cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("git-recovery-banner").is_none());
    panel.read_with(cx, |p, _| {
        assert_eq!(p.editing.note, text::RECOVERY_SENT.get());
    });
}

#[test]
fn discard_worktree_file_restores_tracked_changes_and_trashes_untracked_files() {
    let dir = std::env::temp_dir().join(format!(
        "krill-discard-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let repo = dir.join("repo");
    let home = dir.join("home");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&home).unwrap();

    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(&repo)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .args(["config", "core.autocrlf", "false"])
            .current_dir(&repo)
            .status()
            .unwrap()
            .success()
    );
    Command::new("git")
        .args(["config", "user.email", "test@example.com"])
        .current_dir(&repo)
        .status()
        .unwrap();
    Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(&repo)
        .status()
        .unwrap();

    std::fs::write(repo.join("tracked.rs"), "pub fn v1() {}\n").unwrap();
    Command::new("git")
        .args(["add", "tracked.rs"])
        .current_dir(&repo)
        .status()
        .unwrap();
    Command::new("git")
        .args(["commit", "-q", "-m", "init"])
        .current_dir(&repo)
        .status()
        .unwrap();

    // Modify tracked file and create untracked file.
    std::fs::write(repo.join("tracked.rs"), "pub fn dirty() {}\n").unwrap();
    std::fs::write(repo.join("untracked.txt"), "scratch\n").unwrap();

    discard_worktree_file(
        &repo,
        &home,
        &ChangedFile {
            path: b"tracked.rs".to_vec(),
            old_path: None,
            status: *b".M",
            staged: None,
            unstaged: None,
        },
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(repo.join("tracked.rs")).unwrap(),
        "pub fn v1() {}\n"
    );

    discard_worktree_file(
        &repo,
        &home,
        &ChangedFile {
            path: b"untracked.txt".to_vec(),
            old_path: None,
            status: *b"??",
            staged: None,
            unstaged: None,
        },
    )
    .unwrap();
    assert!(!repo.join("untracked.txt").exists());
    // macOS는 `~/.Trash`로 옮기고, Windows는 시스템 휴지통(Recycle Bin)으로 보낸다(`move_path_to_trash`).
    #[cfg(not(windows))]
    assert_eq!(
        std::fs::read_to_string(home.join(".Trash/untracked.txt")).unwrap(),
        "scratch\n"
    );
    #[cfg(windows)]
    assert!(!home.join(".Trash").exists());

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn parse_helpers_and_offline_repo_commit_message_synthesis() {
    assert_eq!(parse_branch_sync("4\t7\n"), (4, 7));
    assert_eq!(parse_branch_sync(""), (0, 0));
    assert_eq!(
        parse_commit_message("```text\nSUBJECT: fix: handle hook error\n```"),
        "fix: handle hook error"
    );
    assert_eq!(
        synthesize_commit_message("", "M  crates/krill-app/src/diff.rs\n"),
        "Update crates/krill-app/src/diff.rs"
    );
}

#[test]
fn hunk_and_line_stage_unstage_discard_on_real_repo() {
    let dir = std::env::temp_dir().join(format!(
        "krill-hunk-line-test-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    Command::new("git")
        .args(["init", "-q"])
        .current_dir(&dir)
        .status()
        .unwrap();
    assert!(
        Command::new("git")
            .args(["config", "core.autocrlf", "false"])
            .current_dir(&dir)
            .status()
            .unwrap()
            .success()
    );
    Command::new("git")
        .args(["config", "user.email", "test@example.com"])
        .current_dir(&dir)
        .status()
        .unwrap();
    Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(&dir)
        .status()
        .unwrap();

    let initial =
        "line1\nline2\nline3\nline4\nline5\nline6\nline7\nline8\nline9\nline10\nline11\nline12\n";
    std::fs::write(dir.join("file.txt"), initial).unwrap();
    Command::new("git")
        .args(["add", "file.txt"])
        .current_dir(&dir)
        .status()
        .unwrap();
    Command::new("git")
        .args(["commit", "-q", "-m", "init"])
        .current_dir(&dir)
        .status()
        .unwrap();

    // Modify line 1, line 2 (hunk 0) and line 12 (hunk 1).
    let mut lines: Vec<String> = (1..=12).map(|i| format!("line{i}")).collect();
    lines[0] = "line1_mod".into();
    lines[1] = "line2_mod".into();
    lines[11] = "line12_mod".into();
    std::fs::write(dir.join("file.txt"), format!("{}\n", lines.join("\n"))).unwrap();

    let file = ChangedFile {
        path: b"file.txt".to_vec(),
        old_path: None,
        status: *b".M",
        staged: None,
        unstaged: None,
    };
    let wt_patch = super::super::raw_patch(&dir, &file, Comparison::Worktree).unwrap();
    let (_, hunks) = extract_patch_header_and_hunks(&wt_patch);
    assert_eq!(hunks.len(), 2);
    assert_eq!(hunk_index_for_line(&wt_patch, 2, true), Some(0));
    assert_eq!(hunk_index_for_line(&wt_patch, 12, true), Some(1));

    // 1. Stage only line 2 from hunk 0.
    let stage_line2 = build_line_patch(&wt_patch, false, 2, 2, true).unwrap();
    apply_git_patch(&dir, &stage_line2, true, false).unwrap();

    let staged_patch = super::super::raw_patch(&dir, &file, Comparison::Index).unwrap();
    assert!(staged_patch.contains("+line2_mod"));
    assert!(!staged_patch.contains("+line1_mod"));
    assert!(!staged_patch.contains("+line12_mod"));

    // 2. Unstage line 2 from Index.
    let unstage_line2 = build_line_patch(&staged_patch, true, 2, 2, true).unwrap();
    apply_git_patch(&dir, &unstage_line2, true, true).unwrap();
    let staged_after_unstage = super::super::raw_patch(&dir, &file, Comparison::Index).unwrap();
    assert!(staged_after_unstage.trim().is_empty());

    // 3. Stage hunk 0, discard hunk 1.
    let hunk0 = build_hunk_patch(&wt_patch, 0).unwrap();
    apply_git_patch(&dir, &hunk0, true, false).unwrap();
    let hunk1 = build_hunk_patch(&wt_patch, 1).unwrap();
    apply_git_patch(&dir, &hunk1, false, true).unwrap();

    let disk_after = std::fs::read_to_string(dir.join("file.txt")).unwrap();
    assert!(disk_after.contains("line1_mod\nline2_mod\n"));
    assert!(disk_after.contains("line12\n"));
    assert!(!disk_after.contains("line12_mod"));

    std::fs::remove_dir_all(&dir).ok();
}

/// APP-F04: 부분 패치 빌더는 줄 종결자를 바이트 그대로 보존해야 한다(`\r\n` 포함). 종결자 없는
/// 마지막 줄만 `\n`을 보충한다(기존 LF 동작 유지).
#[test]
fn partial_patch_builders_preserve_crlf_bytes() {
    let raw = "diff --git a/f b/f\nindex 1..2 100644\n--- a/f\n+++ b/f\n@@ -1,3 +1,3 @@\n one\r\n-two\r\n+TWO\r\n three\r\n";
    let (header, hunks) = extract_patch_header_and_hunks(raw);
    assert_eq!(
        header,
        "diff --git a/f b/f\nindex 1..2 100644\n--- a/f\n+++ b/f\n"
    );
    assert_eq!(
        hunks,
        ["@@ -1,3 +1,3 @@\n one\r\n-two\r\n+TWO\r\n three\r\n".to_owned()]
    );
    assert_eq!(build_hunk_patch(raw, 0).unwrap(), raw);
    assert_eq!(build_line_patch(raw, false, 2, 2, true).unwrap(), raw);
    assert_eq!(hunk_index_for_line(raw, 2, true), Some(0));

    let no_trailing = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1 +1 @@\n-a\n+b";
    assert_eq!(
        build_hunk_patch(no_trailing, 0).unwrap(),
        format!("{no_trailing}\n")
    );
}

/// APP-F04: `core.autocrlf=false` 저장소의 CRLF 파일은 hunk·줄 단위 stage/unstage/discard가
/// `git apply`에 그대로 받아들여져야 한다(`\r`을 잃으면 "patch does not apply").
#[test]
fn crlf_hunk_and_line_patches_apply_on_real_repo() {
    /// 12줄 CRLF 문서. `edits`의 (줄 번호, 내용)만 바꾼다.
    fn crlf_doc(edits: &[(usize, &str)]) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        for i in 1..=12 {
            match edits.iter().find(|(line, _)| *line == i) {
                Some((_, text)) => out.push_str(text),
                None => write!(out, "line{i}").unwrap(),
            }
            out.push_str("\r\n");
        }
        out
    }
    let dir = std::env::temp_dir().join(format!(
        "krill-crlf-patch-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&dir)
                .status()
                .unwrap()
                .success(),
            "git {args:?}"
        );
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test"]);
    git(&["config", "core.autocrlf", "false"]);

    let original = crlf_doc(&[]);
    std::fs::write(dir.join("crlf.txt"), &original).unwrap();
    git(&["add", "crlf.txt"]);
    git(&["commit", "-q", "-m", "init"]);
    let modified = crlf_doc(&[(2, "LINE2"), (12, "LINE12")]);
    std::fs::write(dir.join("crlf.txt"), &modified).unwrap();

    let file = ChangedFile {
        path: b"crlf.txt".to_vec(),
        old_path: None,
        status: *b".M",
        staged: None,
        unstaged: None,
    };
    let wt_patch = super::super::raw_patch(&dir, &file, Comparison::Worktree).unwrap();
    assert!(wt_patch.contains("+LINE2\r\n"), "{wt_patch:?}");
    let hunk0 = build_hunk_patch(&wt_patch, 0).unwrap();
    assert!(hunk0.contains("-line2\r\n") && hunk0.contains("+LINE2\r\n"));
    assert!(!hunk0.contains("LINE12"));

    // 1. Stage hunk 0 only.
    apply_git_patch(&dir, &hunk0, true, false).unwrap();
    let staged = super::super::raw_patch(&dir, &file, Comparison::Index).unwrap();
    assert!(staged.contains("+LINE2\r\n"));
    assert!(!staged.contains("LINE12"));

    // 2. Unstage line 2 with a line patch on the index.
    let unstage_line2 = build_line_patch(&staged, true, 2, 2, true).unwrap();
    apply_git_patch(&dir, &unstage_line2, true, true).unwrap();
    assert!(
        super::super::raw_patch(&dir, &file, Comparison::Index)
            .unwrap()
            .trim()
            .is_empty()
    );

    // 3. Stage line 12 (hunk 1) with a line patch.
    let stage_line12 = build_line_patch(&wt_patch, false, 12, 12, true).unwrap();
    apply_git_patch(&dir, &stage_line12, true, false).unwrap();
    let staged = super::super::raw_patch(&dir, &file, Comparison::Index).unwrap();
    assert!(staged.contains("+LINE12\r\n"));
    assert!(!staged.contains("LINE2\r"));

    // 4. Discard hunk 0 in the worktree: line 2 restored, line 12 keeps its edit, CRLF intact.
    apply_git_patch(&dir, &hunk0, false, true).unwrap();
    let expected = crlf_doc(&[(12, "LINE12")]);
    assert_eq!(
        std::fs::read(dir.join("crlf.txt")).unwrap(),
        expected.as_bytes()
    );

    std::fs::remove_dir_all(&dir).ok();
}

/// APP-F01: 원격 호스트 타깃의 `Daemon` 소스는 같은 절대 경로에 로컬 저장소가 있어도 로컬 git·휴지통을
/// 건드리지 않고 실패로 닫힌다. 원격 krilld가 실행하는 Push/Pull/Sync 게이트(`has_remote`)는 열어 둔다.
#[test]
fn remote_daemon_source_fails_closed_without_touching_local_repo() {
    let dir = std::env::temp_dir().join(format!(
        "krill-remote-source-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let repo = dir.join("repo");
    let home = dir.join("home");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let git = |args: &[&str]| -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test"]);
    std::fs::write(repo.join("tracked.txt"), "original\n").unwrap();
    git(&["add", "tracked.txt"]);
    git(&["commit", "-q", "-m", "init"]);
    std::fs::write(repo.join("tracked.txt"), "modified\n").unwrap();
    std::fs::write(repo.join("untracked.txt"), "scratch\n").unwrap();

    let tracked = ChangedFile {
        path: b"tracked.txt".to_vec(),
        old_path: None,
        status: *b".M",
        staged: None,
        unstaged: None,
    };
    let untracked = ChangedFile {
        path: b"untracked.txt".to_vec(),
        old_path: None,
        status: *b"??",
        staged: None,
        unstaged: None,
    };
    let hunk = build_hunk_patch(
        &super::super::raw_patch(&repo, &tracked, Comparison::Worktree).unwrap(),
        0,
    )
    .unwrap();

    let remote = Daemon(Some(HostTarget::remote(
        "fixture",
        dir.join("missing.sock"),
    )));
    assert!(remote.remote());
    for err in [
        remote.discard(&repo, &home, &tracked).unwrap_err(),
        remote.discard(&repo, &home, &untracked).unwrap_err(),
        remote.apply_patch(&repo, &hunk, true, false).unwrap_err(),
        remote.apply_patch(&repo, &hunk, false, true).unwrap_err(),
        remote.generate_commit_message(&repo).unwrap_err(),
    ] {
        assert_eq!(err.kind(), io::ErrorKind::Unsupported, "{err}");
    }
    assert_eq!(remote.branch_sync(&repo), (0, 0));
    assert!(remote.has_remote(&repo));

    assert_eq!(
        std::fs::read_to_string(repo.join("tracked.txt")).unwrap(),
        "modified\n"
    );
    assert!(repo.join("untracked.txt").is_file());
    assert!(git(&["diff", "--cached", "--name-only"]).trim().is_empty());

    // 같은 경로의 로컬 타깃은 기본 구현(로컬 git)을 그대로 쓴다.
    let local = Daemon(None);
    assert!(!local.remote());
    local.apply_patch(&repo, &hunk, true, false).unwrap();
    assert_eq!(
        git(&["diff", "--cached", "--name-only"]).trim(),
        "tracked.txt"
    );

    std::fs::remove_dir_all(&dir).ok();
}

/// APP-F01: 원격 호스트 작업공간에서는 로컬 git을 쓰는 Discard·AI 커밋·PR 버튼을 그리지 않고,
/// 파일을 선택해도 같은 경로의 로컬 저장소에서 `git diff`를 읽지 않는다. 전체 파일 Stage(원격 IPC)는 남는다.
#[gpui::test]
fn remote_workspace_hides_local_only_actions_and_skips_local_patch(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let dir = std::env::temp_dir().join(format!(
        "krill-remote-panel-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&dir)
                .status()
                .unwrap()
                .success(),
            "git {args:?}"
        );
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test"]);
    std::fs::write(dir.join("file"), "a\n").unwrap();
    git(&["add", "file"]);
    git(&["commit", "-q", "-m", "init"]);
    std::fs::write(dir.join("file"), "b\n").unwrap();

    let remote = HostTarget::remote("fixture", dir.join("missing.sock"));
    let repo = dir.clone();
    let (panel, cx) = cx.add_window_view(|window, cx| {
        let mut p = Panel::unconnected(repo, cx);
        p.visible = false;
        p.connect(remote, cx);
        p.changes = Changes {
            files: vec![ChangedFile {
                path: b"file".into(),
                old_path: None,
                status: *b".M",
                staged: None,
                unstaged: None,
            }],
            limited: false,
        };
        drop(p.render_editor(window, cx));
        p
    });
    cx.run_until_parked();

    assert!(cx.update(|_, cx| panel.read(cx).remote_host()));
    assert!(cx.debug_bounds("git-discard-0").is_none());
    assert!(cx.debug_bounds("git-stage-0").is_some());
    assert!(cx.debug_bounds("git-ai-commit").is_none());
    assert!(cx.debug_bounds("git-create-pr").is_none());
    assert!(cx.debug_bounds("git-commit").is_some());

    cx.update(|_, cx| panel.update(cx, |p, cx| p.select(0, cx)));
    cx.run_until_parked();
    cx.update(|_, cx| {
        let p = panel.read(cx);
        assert!(p.raw_patch.is_empty(), "{:?}", p.raw_patch);
        assert_eq!(
            p.message,
            crate::i18n::catalog::diff::PATCH_REMOTE_UNSUPPORTED.get()
        );
        assert_eq!(p.hunk_count(), 0);
    });
    assert!(cx.debug_bounds("diff-stage-hunk").is_none());
    assert!(cx.debug_bounds("diff-discard-hunk").is_none());
    assert_eq!(std::fs::read_to_string(dir.join("file")).unwrap(), "b\n");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn line_patch_handles_no_newline_at_end_of_file_on_real_repo() {
    let dir = std::env::temp_dir().join(format!(
        "krill-no-nl-test-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "test@example.com"],
        &["config", "user.name", "Test"],
    ] {
        Command::new("git")
            .args(args)
            .current_dir(&dir)
            .status()
            .unwrap();
    }
    // Initial file WITHOUT trailing newline
    std::fs::write(dir.join("no_nl.txt"), "first\nmiddle\nlast").unwrap();
    Command::new("git")
        .args(["add", "no_nl.txt"])
        .current_dir(&dir)
        .status()
        .unwrap();
    Command::new("git")
        .args(["commit", "-q", "-m", "init"])
        .current_dir(&dir)
        .status()
        .unwrap();

    // Modify line 1 and line 3 (still no trailing newline)
    std::fs::write(dir.join("no_nl.txt"), "first_mod\nmiddle\nlast_mod").unwrap();
    let file = ChangedFile {
        path: b"no_nl.txt".to_vec(),
        old_path: None,
        status: *b".M",
        staged: None,
        unstaged: None,
    };
    let wt_patch = super::super::raw_patch(&dir, &file, Comparison::Worktree).unwrap();
    assert!(wt_patch.contains("\\ No newline at end of file"));

    // Stage only line 1 (leaving the no-newline line 3 unstaged)
    let stage_line1 = build_line_patch(&wt_patch, false, 1, 1, true).unwrap();
    apply_git_patch(&dir, &stage_line1, true, false).unwrap();

    // Now stage line 3 (which has \ No newline at end of file on both old and new)
    let wt_patch2 = super::super::raw_patch(&dir, &file, Comparison::Worktree).unwrap();
    let stage_line3 = build_line_patch(&wt_patch2, false, 3, 3, true).unwrap();
    apply_git_patch(&dir, &stage_line3, true, false).unwrap();

    let remaining = super::super::raw_patch(&dir, &file, Comparison::Worktree).unwrap();
    assert!(remaining.trim().is_empty());

    std::fs::remove_dir_all(&dir).ok();
}

#[gpui::test]
fn repo_without_remote_disables_sync_buttons_and_blocks_sync_edits(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let fake = Arc::new(Fake::default());
    *fake.no_remote.lock().unwrap() = true;
    let (panel, cx) = cx.add_window_view(|window, cx| {
        let mut p = Panel::unconnected("/repo".into(), cx);
        p.visible = false;
        p.editing.source = fake.clone();
        p.changes = Changes {
            files: vec![ChangedFile {
                path: b"src/lib.rs".into(),
                old_path: None,
                status: *b"M.",
                staged: None,
                unstaged: None,
            }],
            limited: false,
        };
        p.refresh_branch_sync(cx);
        drop(p.render_editor(window, cx));
        p
    });
    cx.run_until_parked();
    panel.read_with(cx, |p, _| {
        assert!(p.editing.sync_supported());
        assert_eq!(p.editing.has_remote, Some(false));
    });

    panel.update_in(cx, |p, window, cx| {
        p.editing.input.as_ref().unwrap().update(cx, |input, cx| {
            input.set_value("feat: local only", window, cx);
        });
    });
    cx.run_until_parked();

    click("git-pull", cx);
    cx.run_until_parked();
    click("git-push", cx);
    cx.run_until_parked();
    click("git-sync", cx);
    cx.run_until_parked();
    click("git-commit-push", cx);
    cx.run_until_parked();
    panel.update(cx, |p, cx| {
        p.run_git_action(Edit::Pull, cx);
        p.run_git_action(Edit::Push, cx);
        p.run_git_action(Edit::Sync, cx);
    });
    cx.run_until_parked();
    assert!(fake.edits.lock().unwrap().is_empty());
    panel.read_with(cx, |p, _| {
        assert_eq!(p.editing.note, text::NO_REMOTE.get());
    });

    click("git-commit", cx);
    cx.run_until_parked();
    assert_eq!(
        *fake.edits.lock().unwrap(),
        [Edit::Commit {
            message: "feat: local only".into(),
        }]
    );
}

#[gpui::test]
fn unknown_remote_blocks_sync_until_background_probe_and_repo_reset(cx: &mut TestAppContext) {
    let fake = Arc::new(Fake::default());
    let panel = cx.new(|cx| {
        let mut panel = Panel::unconnected("/old".into(), cx);
        panel.visible = false;
        panel.editing.source = fake.clone();
        assert_eq!(panel.editing.has_remote, None);
        panel.run_git_action(Edit::Push, cx);
        panel.refresh_branch_sync(cx);
        panel
    });
    assert!(fake.edits.lock().unwrap().is_empty());
    cx.run_until_parked();
    panel.update(cx, |panel, cx| {
        assert_eq!(panel.editing.has_remote, Some(true));
        let generation = panel.editing.sync_generation;
        panel.set_repo("/new".into(), cx);
        assert_ne!(panel.editing.sync_generation, generation);
        assert_eq!(panel.editing.has_remote, None);
        panel.run_git_action(Edit::Push, cx);
    });
    cx.run_until_parked();
    assert!(fake.edits.lock().unwrap().is_empty());
}

#[test]
fn hunk_and_line_patches_refuse_lossy_text() {
    let head = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1 +1 @@\n";
    assert!(build_hunk_patch(&format!("{head}-a\n+b\n"), 0).is_some());
    let raw = format!("{head}-a\n+\u{FFFD}\n");
    assert!(build_hunk_patch(&raw, 0).is_none());
    assert!(build_line_patch(&raw, false, 1, 1, true).is_none());
}

#[test]
fn lossy_hunk_does_not_block_clean_hunks_of_the_same_file() {
    let head = "diff --git a/f b/f\n--- a/f\n+++ b/f\n";
    let raw = format!("{head}@@ -1 +1 @@\n-a\n+\u{FFFD}\n@@ -10 +10 @@\n-c\n+d\n");
    assert!(build_hunk_patch(&raw, 0).is_none());
    assert!(build_hunk_patch(&raw, 1).is_some());
    assert!(build_line_patch(&raw, false, 10, 10, true).is_some());
    assert!(build_line_patch(&raw, false, 1, 1, true).is_none());
}

#[gpui::test]
fn create_pr_click_runs_git_off_the_ui_thread(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let dir = std::env::temp_dir().join(format!("krill-pr-dialog-test-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&dir)
                .status()
                .unwrap()
                .success(),
            "git {args:?}"
        );
    };
    git(&["init", "-q", "-b", "feature-x"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test"]);
    git(&["commit", "-q", "--allow-empty", "-m", "init"]);
    let repo = dir.clone();
    let (panel, cx) = cx.add_window_view(|_, cx| Panel::unconnected(repo, cx));
    cx.run_until_parked();
    cx.update(|window, cx| panel.update(cx, |p, cx| p.open_pr_dialog(window, cx)));
    assert!(
        cx.update(|_, cx| panel.read(cx).editing.pr_dialog.is_none()),
        "the click handler must not wait for git"
    );
    cx.run_until_parked();
    assert!(cx.update(|_, cx| panel.read(cx).editing.pr_dialog.is_some()));
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn partial_unstage_on_staged_new_file_applies_cleanly() {
    let dir = std::env::temp_dir().join(format!(
        "krill-partial-unstage-new-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "test@example.com"],
        &["config", "user.name", "Test"],
        &["commit", "-q", "--allow-empty", "-m", "init"],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&dir)
                .status()
                .unwrap()
                .success()
        );
    }
    std::fs::write(dir.join("added.txt"), "one\ntwo\nthree\n").unwrap();
    assert!(
        Command::new("git")
            .args(["add", "added.txt"])
            .current_dir(&dir)
            .status()
            .unwrap()
            .success()
    );
    let file = ChangedFile {
        path: b"added.txt".to_vec(),
        old_path: None,
        status: *b"A.",
        staged: None,
        unstaged: None,
    };
    let idx_patch = super::super::raw_patch(&dir, &file, Comparison::Index).unwrap();
    assert!(idx_patch.contains("new file mode "));

    // Unstage only line 2 from the newly staged file.
    let unstage_line2 = build_line_patch(&idx_patch, true, 2, 2, true).unwrap();
    assert!(!unstage_line2.contains("new file mode "));
    assert!(unstage_line2.contains("--- a/added.txt"));
    apply_git_patch(&dir, &unstage_line2, true, true).unwrap();

    let staged = Command::new("git")
        .args(["show", ":added.txt"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(staged.status.success());
    assert_eq!(String::from_utf8_lossy(&staged.stdout), "one\nthree\n");
    assert_eq!(
        std::fs::read_to_string(dir.join("added.txt")).unwrap(),
        "one\ntwo\nthree\n"
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn partial_stage_on_deleted_file_applies_cleanly() {
    let dir = std::env::temp_dir().join(format!(
        "krill-partial-stage-del-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "test@example.com"],
        &["config", "user.name", "Test"],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&dir)
                .status()
                .unwrap()
                .success()
        );
    }
    std::fs::write(dir.join("removed.txt"), "one\ntwo\nthree\n").unwrap();
    for args in [&["add", "removed.txt"][..], &["commit", "-q", "-m", "init"]] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&dir)
                .status()
                .unwrap()
                .success()
        );
    }
    std::fs::remove_file(dir.join("removed.txt")).unwrap();
    let file = ChangedFile {
        path: b"removed.txt".to_vec(),
        old_path: None,
        status: *b".D",
        staged: None,
        unstaged: None,
    };
    let wt_patch = super::super::raw_patch(&dir, &file, Comparison::Worktree).unwrap();
    assert!(wt_patch.contains("deleted file mode "));

    // Stage deletion of line 2 only, keeping lines 1 and 3 in the index.
    let stage_line2 = build_line_patch(&wt_patch, false, 2, 2, false).unwrap();
    assert!(!stage_line2.contains("deleted file mode "));
    assert!(stage_line2.contains("+++ b/removed.txt"));
    apply_git_patch(&dir, &stage_line2, true, false).unwrap();

    let staged = Command::new("git")
        .args(["show", ":removed.txt"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(staged.status.success());
    assert_eq!(String::from_utf8_lossy(&staged.stdout), "one\nthree\n");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn line_patch_never_cross_matches_old_and_new_line_numbers_and_supports_cross_side_ranges() {
    use gpui_component::diff::DiffSide;

    // Pure deletion at old line 2 (no Modified line) + pure insertion at new line 2 (no Original line).
    let raw = "\
diff --git a/f.txt b/f.txt
--- a/f.txt
+++ b/f.txt
@@ -1,4 +1,3 @@
 a
-deleted_at_old_2
 b
 c
@@ -10,2 +9,3 @@
 x
+added_at_new_10
 y
";
    // Selecting Modified line 2 must NOT pick up the pure deletion at Original line 2.
    assert!(build_line_patch(raw, false, 2, 2, true).is_none());
    // Selecting Original line 10 must NOT pick up the pure insertion at Modified line 10.
    assert!(build_line_patch(raw, false, 10, 10, false).is_none());
    // Selecting Original line 2 picks only the deletion.
    let del_only = build_line_patch(raw, false, 2, 2, false).unwrap();
    assert!(del_only.contains("-deleted_at_old_2"));
    assert!(!del_only.contains("+added_at_new_10"));
    // Selecting Modified line 10 picks only the addition.
    let add_only = build_line_patch(raw, false, 10, 10, true).unwrap();
    assert!(add_only.contains("+added_at_new_10"));
    assert!(!add_only.contains("-deleted_at_old_2"));

    // Real git repo test for cross-side Unified diff selection (Original -> Modified and reversed).
    let dir = std::env::temp_dir().join(format!(
        "krill-cross-side-patch-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    for args in [
        &["init", "-q"][..],
        &["config", "core.autocrlf", "false"],
        &["config", "user.email", "test@example.com"],
        &["config", "user.name", "Test"],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&dir)
                .status()
                .unwrap()
                .success()
        );
    }
    std::fs::write(dir.join("u.txt"), "keep1\nold1\nold2\nkeep2\n").unwrap();
    for args in [&["add", "u.txt"][..], &["commit", "-q", "-m", "init"]] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&dir)
                .status()
                .unwrap()
                .success()
        );
    }
    std::fs::write(dir.join("u.txt"), "keep1\nnew1\nnew2\nkeep2\n").unwrap();
    let file = ChangedFile {
        path: b"u.txt".to_vec(),
        old_path: None,
        status: *b".M",
        staged: None,
        unstaged: None,
    };
    let wt_patch = super::super::raw_patch(&dir, &file, Comparison::Worktree).unwrap();

    // Select Unified span from `-old2` (Original line 3) to `+new1` (Modified line 2).
    // Forward order and reversed drag order must produce the exact same patch.
    let forward = build_line_patch_for_sides(
        &wt_patch,
        false,
        DiffSide::Original,
        3,
        DiffSide::Modified,
        2,
    )
    .unwrap();
    let reversed = build_line_patch_for_sides(
        &wt_patch,
        false,
        DiffSide::Modified,
        2,
        DiffSide::Original,
        3,
    )
    .unwrap();
    assert_eq!(forward, reversed);
    apply_git_patch(&dir, &forward, true, false).unwrap();
    let staged = Command::new("git")
        .args(["show", ":u.txt"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(staged.status.success());
    assert_eq!(
        String::from_utf8_lossy(&staged.stdout),
        "keep1\nold1\nnew1\nkeep2\n"
    );

    // Reverse discard of the same cross-side span on worktree restores old2 and drops new1 while keeping new2.
    let discard = build_line_patch_for_sides(
        &wt_patch,
        true,
        DiffSide::Original,
        3,
        DiffSide::Modified,
        2,
    )
    .unwrap();
    apply_git_patch(&dir, &discard, false, true).unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("u.txt")).unwrap(),
        "keep1\nold2\nnew2\nkeep2\n"
    );

    std::fs::remove_dir_all(&dir).ok();
}

gpui::actions!(commit_shortcut_regression_test, [ParentZoom]);

struct CommitShortcutHost {
    panel: Entity<Panel>,
    zoomed: Arc<std::sync::atomic::AtomicBool>,
}

impl gpui::Render for CommitShortcutHost {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        let zoomed = Arc::clone(&self.zoomed);
        div()
            .size_full()
            .key_context("Shell")
            .on_action(cx.listener(move |_, _: &ParentZoom, _, _| {
                zoomed.store(true, std::sync::atomic::Ordering::SeqCst);
            }))
            .child(self.panel.clone())
    }
}

#[gpui::test]
fn commit_textarea_secondary_shift_enter_commits_and_pushes_without_newline_or_parent_zoom(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_component::init);
    let commit_push_keys = if cfg!(target_os = "macos") {
        "cmd-shift-enter"
    } else {
        "ctrl-shift-enter"
    };
    cx.update(|cx| {
        cx.bind_keys([gpui::KeyBinding::new(
            commit_push_keys,
            ParentZoom,
            Some("Shell"),
        )]);
    });
    let fake = Arc::new(Fake::default());
    let parent_zoomed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let zoomed_flag = Arc::clone(&parent_zoomed);

    let panel_slot: Arc<Mutex<Option<Entity<Panel>>>> = Arc::new(Mutex::new(None));
    let panel_slot_init = Arc::clone(&panel_slot);
    let (_, cx) = cx.add_window_view(|window, cx| {
        let panel = cx.new(|cx| {
            let mut p = Panel::unconnected("/repo".into(), cx);
            p.visible = false;
            p.editing.source = fake.clone();
            p.changes = Changes {
                files: vec![ChangedFile {
                    path: b"file.rs".into(),
                    old_path: None,
                    status: *b"M.",
                    staged: None,
                    unstaged: None,
                }],
                limited: false,
            };
            p.refresh_branch_sync(cx);
            drop(p.render_editor(window, cx));
            p
        });
        *panel_slot_init.lock().unwrap() = Some(panel.clone());
        CommitShortcutHost {
            panel,
            zoomed: zoomed_flag,
        }
    });
    let panel = panel_slot.lock().unwrap().clone().unwrap();
    cx.run_until_parked();

    // Commit textarea must NOT have submit_on_enter enabled; plain Enter inserts newline natively.
    panel.update_in(cx, |p, window, cx| {
        let input = p.editing.input.as_ref().unwrap().clone();
        input.update(cx, |state, cx| {
            state.set_value("subject", window, cx);
            state.focus(window, cx);
        });
    });
    cx.run_until_parked();

    // Even when commit fails, Cmd+Enter must not leave a stray newline in the textarea.
    *fake.fail.lock().unwrap() = true;
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-enter"
    } else {
        "ctrl-enter"
    });
    cx.run_until_parked();
    panel.read_with(cx, |p, cx| {
        assert_eq!(
            p.editing.input.as_ref().unwrap().read(cx).value(),
            "subject"
        );
    });

    // Cmd+Shift+Enter submits CommitAndPush directly and stops propagation before ParentZoom.
    *fake.fail.lock().unwrap() = false;
    cx.simulate_keystrokes(commit_push_keys);
    cx.run_until_parked();
    assert!(
        !parent_zoomed.load(std::sync::atomic::Ordering::SeqCst),
        "secondary-shift-enter inside commit input must not trigger ancestor ToggleZoomPane"
    );
    assert_eq!(
        fake.edits.lock().unwrap().last(),
        Some(&Edit::CommitAndPush {
            message: "subject".into(),
        })
    );
}

#[test]
fn apply_git_patch_handles_large_valid_and_rejected_patches_without_pipe_deadlock() {
    use std::fmt::Write as _;

    let dir = std::env::temp_dir().join(format!(
        "krill-large-patch-io-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    for args in [
        &["init", "-q"][..],
        &["config", "core.autocrlf", "false"],
        &["config", "user.email", "test@example.com"],
        &["config", "user.name", "Test"],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&dir)
                .status()
                .unwrap()
                .success()
        );
    }
    let line_count = 4_000usize;
    let mut initial = String::new();
    let mut updated = String::new();
    for i in 0..line_count {
        writeln!(initial, "old_line_{i:05}_0123456789abcdef0123456789abcdef").unwrap();
        writeln!(updated, "new_line_{i:05}_fedcba9876543210fedcba9876543210").unwrap();
    }
    std::fs::write(dir.join("big.txt"), &initial).unwrap();
    for args in [&["add", "big.txt"][..], &["commit", "-q", "-m", "init"]] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&dir)
                .status()
                .unwrap()
                .success()
        );
    }
    std::fs::write(dir.join("big.txt"), &updated).unwrap();
    let file = ChangedFile {
        path: b"big.txt".to_vec(),
        old_path: None,
        status: *b".M",
        staged: None,
        unstaged: None,
    };
    let big_patch = super::super::raw_patch(&dir, &file, Comparison::Worktree).unwrap();
    assert!(
        big_patch.len() > 256 * 1024,
        "patch should exceed OS pipe buffer: {} bytes",
        big_patch.len()
    );

    // 1. Valid large patch streams stdin and applies cleanly.
    apply_git_patch(&dir, &big_patch, true, false).unwrap();

    // 2. Large invalid patch where git exits early must ignore BrokenPipe and surface git's stderr.
    let mut bogus = String::from("not a valid patch header\n");
    for _ in 0..8_000 {
        bogus.push_str("+0123456789abcdef0123456789abcdef0123456789abcdef\n");
    }
    let err = apply_git_patch(&dir, &bogus, true, false).unwrap_err();
    assert_ne!(
        err.kind(),
        io::ErrorKind::BrokenPipe,
        "must report git apply error rather than BrokenPipe: {err}"
    );
    assert!(
        err.to_string().contains("unrecognized input")
            || err.to_string().contains("error:")
            || err.to_string().contains("git apply failed"),
        "unexpected error: {err}"
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[gpui::test]
fn file_row_context_menu_resolves_path_after_index_shift_and_omits_discard_on_remote(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::apply(gpui_component::ThemeMode::Dark, cx);
    });
    let fake = Arc::new(Fake::default());
    let (panel, cx) = cx.add_window_view(|_, cx| {
        let mut p = Panel::unconnected("/repo".into(), cx);
        p.visible = true;
        p.loaded = true;
        p.comparison = Comparison::Worktree;
        p.editing.source = fake.clone();
        p.changes = Changes {
            files: vec![
                ChangedFile {
                    path: b"b.rs".into(),
                    old_path: None,
                    status: *b".M",
                    staged: None,
                    unstaged: None,
                },
                ChangedFile {
                    path: b"c.rs".into(),
                    old_path: None,
                    status: *b".M",
                    staged: None,
                    unstaged: None,
                },
            ],
            ..Changes::default()
        };
        p
    });
    cx.run_until_parked();

    // Right-click row 0 (`b.rs`) to open its context menu.
    let row0 = cx.debug_bounds("changed-file-0").expect("row 0 bounds");
    cx.simulate_mouse_down(row0.center(), MouseButton::Right, Modifiers::default());
    cx.simulate_mouse_up(row0.center(), MouseButton::Right, Modifiers::default());
    cx.run_until_parked();

    // Refresh inserts `a.rs` at index 0, shifting `b.rs` from index 0 to index 1 while menu is open.
    panel.update(cx, |p, cx| {
        p.changes.files.insert(
            0,
            ChangedFile {
                path: b"a.rs".into(),
                old_path: None,
                status: *b".M",
                staged: None,
                unstaged: None,
            },
        );
        cx.notify();
    });
    cx.run_until_parked();

    // Move to the second item (Stage: index 0 is Open in Editor, index 1 is Stage) and activate.
    cx.simulate_keystrokes("down down enter");
    cx.run_until_parked();
    assert_eq!(
        *fake.edits.lock().unwrap(),
        vec![Edit::Stage {
            path: b"b.rs".into(),
            old_path: None,
        }],
        "Stage from context menu must resolve b.rs by path after index shift, not stale index 0 (a.rs)"
    );

    // On a remote host, DISCARD must be omitted from the Worktree file-row context menu.
    fake.edits.lock().unwrap().clear();
    let opened: std::rc::Rc<std::cell::RefCell<Vec<PathBuf>>> =
        std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let opened_rx = opened.clone();
    cx.update(|_, cx| {
        cx.subscribe(&panel, move |_, ev: &super::super::OpenFile, _| {
            opened_rx.borrow_mut().push(ev.0.clone());
        })
        .detach();
    });
    panel.update(cx, |p, cx| {
        p.explorer.connect(crate::hosts::HostTarget::remote(
            "studio",
            "/tmp/studio.sock".into(),
        ));
        p.editing.busy = false;
        cx.notify();
    });
    cx.run_until_parked();

    let row0 = cx.debug_bounds("changed-file-0").expect("remote row 0");
    cx.simulate_mouse_down(row0.center(), MouseButton::Right, Modifiers::default());
    cx.simulate_mouse_up(row0.center(), MouseButton::Right, Modifiers::default());
    cx.run_until_parked();

    // Menu has only 2 items on remote (Open in Editor, Stage — no Discard).
    // Pressing down three times wraps from Open -> Stage -> Open, activating Open in Editor
    // without triggering any discard prompt or edit.
    cx.simulate_keystrokes("down down down enter");
    cx.run_until_parked();
    assert!(
        !cx.has_pending_prompt(),
        "remote file-row context menu must omit Discard and never open a discard prompt"
    );
    assert_eq!(
        opened.borrow().as_slice(),
        &[PathBuf::from("/repo/a.rs")],
        "3rd down must wrap back to Open in Editor when Discard is omitted on remote"
    );
}
