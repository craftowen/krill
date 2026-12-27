use super::*;
use gpui::{Modifiers, MouseButton};
use std::io;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Repo(PathBuf);
impl Repo {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "mk054-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        let repo = Self(path);
        repo.git(&["init", "-q"]);
        repo
    }
    fn plain() -> Self {
        let path = std::env::temp_dir().join(format!(
            "mk054-plain-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn git(&self, args: &[&str]) {
        assert!(
            Command::new("git")
                .current_dir(&self.0)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
}
impl Drop for Repo {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

#[gpui::test]
fn explorer_operations_run_after_ui_callback_and_preserve_order(cx: &mut gpui::TestAppContext) {
    let repo = Repo::new();
    let root = repo.0.clone();
    cx.update(gpui_component::init);
    let (view, vcx) = cx.add_window_view(|_, cx| Panel::unconnected(root.clone(), cx));
    let first = root.join("queued.txt");
    let renamed = root.join("renamed.txt");
    view.update(vcx, |panel, cx| {
        panel.explorer_create_file(&root, "queued.txt", cx);
        panel.explorer_rename(&first, "renamed.txt", cx);
        assert!(
            !first.exists(),
            "filesystem work must not run inside the UI callback"
        );
        assert!(!renamed.exists());
        panel.explorer.show_dotfiles = false;
        assert!(
            !panel.explorer.show_dotfiles,
            "UI state remains available while work is pending"
        );
    });
    vcx.run_until_parked();
    assert!(!first.exists());
    assert!(renamed.is_file(), "rename must run after create");
    assert!(!vcx.read(|cx| view.read(cx).explorer.show_dotfiles));
}

#[gpui::test]
fn explorer_repository_switch_discards_queued_old_mutations(cx: &mut gpui::TestAppContext) {
    let old = Repo::new();
    let new = Repo::new();
    let root = old.0.clone();
    cx.update(gpui_component::init);
    let (view, vcx) = cx.add_window_view(|_, cx| Panel::unconnected(root.clone(), cx));
    view.update(vcx, |panel, cx| {
        panel.explorer_create_file(&root, "cancelled.txt", cx);
        panel.set_repo(new.0.clone(), cx);
    });
    vcx.run_until_parked();
    assert!(!root.join("cancelled.txt").exists());
    assert!(!new.0.join("cancelled.txt").exists());
    assert_eq!(vcx.read(|cx| view.read(cx).explorer.repo.clone()), new.0);
}

#[gpui::test]
fn expanding_a_second_folder_during_scan_keeps_both_user_intents(cx: &mut gpui::TestAppContext) {
    let repo = Repo::new();
    let root = repo.0.clone();
    for name in ["first", "second"] {
        std::fs::create_dir(root.join(name)).unwrap();
        std::fs::write(root.join(name).join("child.txt"), "visible").unwrap();
    }
    cx.update(gpui_component::init);
    let (view, vcx) = cx.add_window_view(|_, cx| Panel::unconnected(root.clone(), cx));
    view.update(vcx, |panel, cx| {
        panel.explorer.loaded_root = true;
        panel.explorer.expanded.insert(root.join("first"));
        panel.refresh_explorer_async(cx);
        // This directory was not in the worker's captured request.
        panel.toggle_explorer_dir(&root.join("second"), cx);
        assert!(panel.explorer.loading);
    });
    vcx.run_until_parked();
    vcx.read(|cx| {
        let explorer = &view.read(cx).explorer;
        for name in ["first", "second"] {
            assert!(explorer.expanded.contains(&root.join(name)));
            assert!(
                explorer
                    .rows
                    .iter()
                    .any(|row| row.path == root.join(name).join("child.txt"))
            );
        }
    });
}

#[gpui::test]
fn collapse_button_emits_toggle_collapse(cx: &mut gpui::TestAppContext) {
    use std::cell::Cell;
    use std::rc::Rc;

    let repo = Repo::plain();
    cx.update(gpui_component::init);
    let path = repo.0.clone();
    let (view, cx) = cx.add_window_view(|_, cx| Panel::unconnected(path, cx));
    cx.run_until_parked();

    let collapsed = Rc::new(Cell::new(false));
    let flag = collapsed.clone();
    let _sub =
        cx.update(|_, cx| cx.subscribe(&view, move |_, _: &ToggleCollapse, _| flag.set(true)));
    let btn = cx.debug_bounds("diff-collapse").unwrap();
    cx.simulate_mouse_down(btn.center(), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(btn.center(), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    assert!(collapsed.get());
}

#[test]
fn explorer_lazy_tree_filter_toggles_and_crud() {
    let repo = Repo::new();
    std::fs::write(repo.0.join(".gitignore"), "ignored.log\n").unwrap();
    std::fs::write(repo.0.join(".env"), "SECRET=1\n").unwrap();
    std::fs::write(repo.0.join("ignored.log"), "log\n").unwrap();
    std::fs::create_dir_all(repo.0.join("src/nested")).unwrap();
    std::fs::write(repo.0.join("src/lib.rs"), "pub mod nested;\n").unwrap();
    std::fs::write(repo.0.join("src/nested/deep.rs"), "pub fn ok() {}\n").unwrap();

    let mut ex = Explorer::new(repo.0.clone());
    let tmp_home = std::env::temp_dir().join(format!(
        "krill-explorer-trash-home-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::remove_dir_all(&tmp_home).ok();
    std::fs::create_dir_all(&tmp_home).unwrap();
    ex.set_home(tmp_home.clone());

    assert!(ex.dir_cache.is_empty(), "lazy before ensure_loaded");
    ex.ensure_loaded();
    assert!(ex.dir_cache.contains_key(&repo.0));
    assert!(
        !ex.dir_cache.contains_key(&repo.0.join("src")),
        "unexpanded subfolder must not be loaded eagerly"
    );

    // Folders come first, then files alphabetically.
    assert_eq!(ex.rows[0].relative_path, "src");
    assert!(ex.rows[0].is_dir);
    assert!(ex.rows.iter().any(|r| r.relative_path == ".env"));
    assert!(
        ex.rows
            .iter()
            .any(|r| r.relative_path == "ignored.log" && r.ignored)
    );

    // Toggle dotfiles and gitignored files.
    ex.toggle_dotfiles();
    assert!(!ex.rows.iter().any(|r| r.relative_path == ".env"));
    ex.toggle_dotfiles();
    assert!(ex.rows.iter().any(|r| r.relative_path == ".env"));

    ex.toggle_ignored();
    assert!(!ex.rows.iter().any(|r| r.relative_path == "ignored.log"));
    ex.toggle_ignored();
    assert!(ex.rows.iter().any(|r| r.relative_path == "ignored.log"));

    // Expanding `src` lazily loads `src` children.
    ex.toggle_dir(&repo.0.join("src"));
    assert!(ex.dir_cache.contains_key(&repo.0.join("src")));
    assert!(ex.rows.iter().any(|r| r.relative_path == "src/lib.rs"));

    // Real-time filter finds `deep.rs` and projects ancestor chain `src` -> `src/nested` -> `src/nested/deep.rs`.
    ex.set_filter_query("deep");
    let rels: Vec<&str> = ex.rows.iter().map(|r| r.relative_path.as_str()).collect();
    assert_eq!(rels, vec!["src", "src/nested", "src/nested/deep.rs"]);
    ex.set_filter_query("");

    // CRUD: create file, create folder, rename, move to trash (~/.Trash).
    let created_file = ex.create_file(&repo.0.join("src"), "created.rs").unwrap();
    std::fs::write(&created_file, "// keep me\n").unwrap();
    assert!(created_file.is_file());
    assert!(ex.rows.iter().any(|r| r.relative_path == "src/created.rs"));

    let created_dir = ex.create_folder(&repo.0.join("src"), "new_mod").unwrap();
    std::fs::write(created_dir.join("mod.rs"), "pub const X: u8 = 1;\n").unwrap();
    assert!(created_dir.is_dir());
    assert!(ex.rows.iter().any(|r| r.relative_path == "src/new_mod"));

    let renamed = ex.rename_path(&created_file, "renamed.rs").unwrap();
    assert!(!created_file.exists());
    assert!(renamed.is_file());
    assert!(ex.rows.iter().any(|r| r.relative_path == "src/renamed.rs"));

    let trashed_file = ex.delete_path(&renamed).unwrap();
    assert!(!renamed.exists());
    assert_eq!(trashed_file, tmp_home.join(".Trash").join("renamed.rs"));
    assert_eq!(
        std::fs::read_to_string(&trashed_file).unwrap(),
        "// keep me\n"
    );
    assert!(!ex.rows.iter().any(|r| r.relative_path == "src/renamed.rs"));

    // Name collision in ~/.Trash appends ` 2`.
    let again = ex.create_file(&repo.0.join("src"), "renamed.rs").unwrap();
    let trashed_again = ex.delete_path(&again).unwrap();
    assert!(!again.exists());
    assert_eq!(trashed_again, tmp_home.join(".Trash").join("renamed.rs 2"));

    let trashed_dir = ex.delete_path(&created_dir).unwrap();
    assert!(!created_dir.exists());
    assert_eq!(trashed_dir, tmp_home.join(".Trash").join("new_mod"));
    assert!(trashed_dir.join("mod.rs").is_file());

    // Security: worktree root and outside paths are rejected.
    assert_eq!(
        ex.delete_path(&repo.0).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(
        ex.delete_path(&tmp_home).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert!(ex.create_file(&repo.0, "../escape.rs").is_err());
    assert!(
        ex.rename_path(&repo.0.join("src/lib.rs"), "../escape.rs")
            .is_err()
    );

    // Security (OWE-762): symlink directories pointing outside the worktree cannot be escaped via
    // create_file, create_folder, or rename_path, and circular/external symlinks do not explode filter scan.
    let outside = tmp_home.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), "secret\n").unwrap();
    let ext_link = repo.0.join("ext_link");
    std::os::unix::fs::symlink(&outside, &ext_link).unwrap();
    let loop_link = repo.0.join("loop");
    std::os::unix::fs::symlink(&repo.0, &loop_link).unwrap();

    assert_eq!(
        ex.create_file(&ext_link, "escape.txt").unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(
        ex.create_file(&repo.0, "ext_link/escape.txt")
            .unwrap_err()
            .kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(
        ex.create_file(&repo.0, "ext_link/sub/escape.txt")
            .unwrap_err()
            .kind(),
        io::ErrorKind::PermissionDenied
    );
    assert!(!outside.join("escape.txt").exists());
    assert!(!outside.join("sub").exists());

    assert_eq!(
        ex.create_folder(&ext_link, "escape_dir")
            .unwrap_err()
            .kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(
        ex.create_folder(&repo.0, "ext_link/escape_dir")
            .unwrap_err()
            .kind(),
        io::ErrorKind::PermissionDenied
    );
    assert!(!outside.join("escape_dir").exists());

    assert_eq!(
        ex.rename_path(&ext_link.join("secret.txt"), "pwned.txt")
            .unwrap_err()
            .kind(),
        io::ErrorKind::PermissionDenied
    );
    assert!(outside.join("secret.txt").is_file());
    assert!(!outside.join("pwned.txt").exists());

    ex.refresh();
    let root_entries = ex.dir_cache.get(&repo.0).unwrap();
    assert!(
        root_entries
            .iter()
            .any(|e| e.relative_path == "ext_link" && e.is_symlink)
    );
    assert!(
        root_entries
            .iter()
            .any(|e| e.relative_path == "loop" && e.is_symlink)
    );

    ex.set_filter_query("deep");
    let filtered_rels: Vec<&str> = ex.rows.iter().map(|r| r.relative_path.as_str()).collect();
    assert_eq!(
        filtered_rels,
        vec!["src", "src/nested", "src/nested/deep.rs"]
    );
    let cached = ex.filter_files_cache.as_ref().unwrap();
    assert!(
        !cached.iter().any(|e| e.relative_path.starts_with("loop/")),
        "recursive filter scan must not descend into self-referential symlink"
    );
    assert!(
        !cached
            .iter()
            .any(|e| e.relative_path.starts_with("ext_link/")),
        "recursive filter scan must not descend into external symlink directory"
    );
    ex.set_filter_query("");

    // If moving to ~/.Trash fails, never fall back to permanent deletion and record error.
    let bad_home = tmp_home.join("bad-home");
    std::fs::create_dir_all(&bad_home).unwrap();
    std::fs::write(bad_home.join(".Trash"), "not a directory").unwrap();
    ex.set_home(bad_home);
    let keep_path = repo.0.join("src/lib.rs");
    assert!(ex.delete_path(&keep_path).is_err());
    assert!(
        keep_path.is_file(),
        "must not permanently delete on trash failure"
    );
    assert!(ex.error.is_some());

    std::fs::remove_dir_all(&tmp_home).ok();
}

#[gpui::test]
fn file_explorer_virtualized_tree_and_editor_open_work(cx: &mut gpui::TestAppContext) {
    use std::cell::RefCell;
    use std::rc::Rc;

    let repo = Repo::new();
    let tmp_home = std::env::temp_dir().join(format!(
        "krill-explorer-ui-trash-home-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::remove_dir_all(&tmp_home).ok();
    std::fs::create_dir_all(&tmp_home).unwrap();

    std::fs::create_dir_all(repo.0.join("src")).unwrap();
    std::fs::write(repo.0.join("src/alpha.rs"), "pub fn alpha() {}\n").unwrap();
    for i in 0..200 {
        std::fs::write(repo.0.join(format!("file_{i:03}.txt")), "x\n").unwrap();
    }

    cx.update(gpui_component::init);
    let repo_path = repo.0.clone();
    let home_for_panel = tmp_home.clone();
    let (view, cx) = cx.add_window_view(|_, cx| {
        let mut p = Panel::unconnected(repo_path, cx);
        p.set_explorer_home(home_for_panel);
        p
    });
    cx.run_until_parked();

    let opened: Rc<RefCell<Vec<PathBuf>>> = Rc::new(RefCell::new(Vec::new()));
    let opened_hook = opened.clone();
    let _sub = cx.update(|_, cx| {
        cx.subscribe(&view, move |_, e: &OpenFile, _| {
            opened_hook.borrow_mut().push(e.0.clone());
        })
    });

    // Click `diff-tab-files` to switch to File Explorer tab.
    let files_tab = cx.debug_bounds("diff-tab-files").unwrap();
    cx.simulate_mouse_down(files_tab.center(), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(files_tab.center(), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();

    assert_eq!(
        cx.update(|_, cx| view.read(cx).active_tab()),
        PanelTab::Files
    );
    assert!(cx.debug_bounds("explorer-pane").is_some());
    assert!(cx.debug_bounds("explorer-toolbar").is_some());
    assert_eq!(cx.update(|_, cx| view.read(cx).explorer_rows().len()), 201);
    // 파일 탭이 기본이라 클릭 전에도 그린다. 누적이 아니라 한 프레임에 그린 행 수로 가상화를 본다.
    view.update(cx, |p, cx| {
        p.explorer.rendered_rows = 0;
        cx.notify();
    });
    cx.run_until_parked();
    assert!(
        cx.update(|_, cx| view.read(cx).explorer.rendered_rows) < 60,
        "uniform_list must virtualize 200+ explorer rows"
    );
    // 가만히 둔 파일 탭은 다시 그리지 않는다.
    let renders = cx.update(|_, cx| view.read(cx).renders);
    cx.executor().advance_clock(Duration::from_secs(10));
    cx.run_until_parked();
    assert_eq!(cx.update(|_, cx| view.read(cx).renders), renders);

    // Click row 0 (`src` directory) to expand it, then click `src/alpha.rs` to open in editor.
    let src_row = cx.debug_bounds("explorer-row-0").unwrap();
    cx.simulate_mouse_down(src_row.center(), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(src_row.center(), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();

    let alpha_row = cx.debug_bounds("explorer-item-src/alpha.rs").unwrap();
    cx.simulate_mouse_down(alpha_row.center(), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(alpha_row.center(), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();

    assert_eq!(opened.borrow().as_slice(), &[repo.0.join("src/alpha.rs")]);

    // Requesting delete opens the confirmation dialog with default focus on Cancel.
    let alpha_path = repo.0.join("src/alpha.rs");
    cx.update(|window, cx| {
        view.update(cx, |p, cx| {
            p.request_explorer_delete(&alpha_path, window, cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("explorer-delete-dialog").is_some());
    let (pending_name, pending_is_dir, cancel_focused) = cx.update(|window, cx| {
        let p = view.read(cx);
        let d = p.pending_explorer_delete().unwrap();
        (d.name.clone(), d.is_dir, d.cancel_focus.is_focused(window))
    });
    assert_eq!(pending_name, "alpha.rs");
    assert!(!pending_is_dir);
    assert!(cancel_focused, "Cancel button must hold default focus");

    // Clicking Cancel closes the dialog and leaves `src/alpha.rs` untouched.
    let cancel_btn = cx.debug_bounds("explorer-delete-cancel").unwrap();
    cx.simulate_click(cancel_btn.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("explorer-delete-dialog").is_none());
    assert!(alpha_path.is_file());

    // Requesting delete again and clicking '휴지통으로 이동' moves `src/alpha.rs` to HOME/.Trash.
    cx.update(|window, cx| {
        view.update(cx, |p, cx| {
            p.request_explorer_delete(&alpha_path, window, cx);
        });
    });
    cx.run_until_parked();
    let confirm_btn = cx.debug_bounds("explorer-delete-confirm").unwrap();
    cx.simulate_click(confirm_btn.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("explorer-delete-dialog").is_none());
    assert!(!alpha_path.exists());
    assert!(tmp_home.join(".Trash").join("alpha.rs").is_file());

    // Requesting delete on folder `src` shows folder dialog (`is_dir == true`) and moves folder to HOME/.Trash.
    let src_dir = repo.0.join("src");
    cx.update(|window, cx| {
        view.update(cx, |p, cx| p.request_explorer_delete(&src_dir, window, cx));
    });
    cx.run_until_parked();
    let (dir_name, dir_is_dir, dir_cancel_focused) = cx.update(|window, cx| {
        let p = view.read(cx);
        let d = p.pending_explorer_delete().unwrap();
        (d.name.clone(), d.is_dir, d.cancel_focus.is_focused(window))
    });
    assert_eq!(dir_name, "src");
    assert!(dir_is_dir);
    assert!(dir_cancel_focused);
    let confirm_dir_btn = cx.debug_bounds("explorer-delete-confirm").unwrap();
    cx.simulate_click(confirm_dir_btn.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(!src_dir.exists());
    assert!(tmp_home.join(".Trash").join("src").is_dir());

    std::fs::remove_dir_all(&tmp_home).ok();
}

/// OWE-849: 탐색기 이름 필터는 키 입력마다 동기 스캔하지 않고 디바운스 후
/// 백그라운드에서 적용되며, 대기 중 빈 행에는 로딩 표시가 뜬다.
#[gpui::test]
fn explorer_filter_debounces_then_applies_async(cx: &mut gpui::TestAppContext) {
    let repo = Repo::new();
    std::fs::create_dir_all(repo.0.join("src")).unwrap();
    std::fs::write(repo.0.join("src/alpha.rs"), "pub fn alpha() {}\n").unwrap();
    std::fs::write(repo.0.join("src/beta.rs"), "pub fn beta() {}\n").unwrap();
    std::fs::write(repo.0.join("notes.txt"), "notes\n").unwrap();
    let tmp_home = std::env::temp_dir().join(format!(
        "krill-explorer-filter-home-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::remove_dir_all(&tmp_home).ok();
    std::fs::create_dir_all(&tmp_home).unwrap();

    cx.update(gpui_component::init);
    let repo_path = repo.0.clone();
    let home_for_panel = tmp_home.clone();
    let (view, cx) = cx.add_window_view(|_, cx| {
        let mut p = Panel::unconnected(repo_path, cx);
        p.set_explorer_home(home_for_panel);
        p
    });
    cx.run_until_parked();

    // `show_files`는 비동기 로드를 킥하고 필터 입력에 포커스를 둔다.
    cx.update(|window, cx| {
        view.update(cx, |p, cx| p.show_files(window, cx));
    });
    cx.run_until_parked();
    let initial_rows = cx.update(|_, cx| view.read(cx).explorer_rows().len());
    // 최상위: `notes.txt` + `src/` (접힘).
    assert_eq!(initial_rows, 2);

    // 필터 입력: 쿼리는 즉시 반영되지만 전체 스캔은 디바운스 대기한다.
    cx.simulate_keystrokes("a l p h a");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| view.read(cx).explorer.filter_query.clone()),
        "alpha"
    );
    assert!(
        cx.update(|_, cx| view.read(cx).explorer.filter_task.is_some()),
        "filter scan must wait for debounce instead of blocking the UI thread"
    );
    assert!(
        cx.update(|_, cx| view.read(cx).explorer.filter_files_cache.is_none()),
        "no synchronous full scan per keystroke"
    );
    assert_eq!(
        cx.update(|_, cx| view.read(cx).explorer_rows().len()),
        initial_rows,
        "stale rows stay visible until the debounced scan completes"
    );

    cx.executor()
        .advance_clock(super::explorer::EXPLORER_FILTER_DEBOUNCE + Duration::from_millis(50));
    cx.run_until_parked();
    let rels: Vec<String> = cx.update(|_, cx| {
        view.read(cx)
            .explorer_rows()
            .iter()
            .map(|r| r.relative_path.clone())
            .collect()
    });
    assert_eq!(rels, vec!["src".to_owned(), "src/alpha.rs".to_owned()]);

    // 일치 없음 필터는 정착 후 빈 메시지를 보이고 로딩 표시가 아니다.
    cx.update(|_, cx| {
        view.update(cx, |p, cx| {
            p.apply_explorer_filter_now("zzz-no-match".to_owned(), cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(cx.update(|_, cx| view.read(cx).explorer_rows().len()), 0);
    assert!(cx.debug_bounds("explorer-empty").is_some());
    assert!(cx.debug_bounds("explorer-loading").is_none());

    // 새로고침은 필터 캐시를 무효화하고 디바운스 경로로 다시 스캔한다.
    // 대기 중(행 비어 있음 + 스캔 진행 중)에는 로딩 표시가 뜬다.
    cx.update(|_, cx| {
        view.update(cx, Panel::refresh_explorer_async);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("explorer-loading").is_some());
    cx.executor()
        .advance_clock(super::explorer::EXPLORER_FILTER_DEBOUNCE + Duration::from_millis(50));
    cx.run_until_parked();
    assert!(cx.debug_bounds("explorer-loading").is_none());
    assert_eq!(cx.update(|_, cx| view.read(cx).explorer_rows().len()), 0);

    // 인라인 이름 입력은 트리 안에 그려지고(상단 바 아님) 취소된다.
    cx.update(|window, cx| {
        view.update(cx, |p, cx| {
            p.start_explorer_edit(
                EditKind::NewFile {
                    parent: repo.0.clone(),
                },
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("explorer-edit-inline").is_some());
    assert!(cx.debug_bounds("explorer-edit-bar").is_none());
    cx.update(|_, cx| {
        view.update(cx, Panel::cancel_explorer_edit);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("explorer-edit-inline").is_none());

    std::fs::remove_dir_all(&tmp_home).ok();
}

/// OWE-849: 화살표 키 탐색 헬퍼는 클램프되고 부모 행을 찾는다.
#[test]
fn explorer_keyboard_navigation_clamps_and_finds_parent() {
    let repo = Repo::plain();
    let mut ex = Explorer::new(repo.0.clone());
    ex.rows = vec![
        TreeRow {
            name: "src".to_owned(),
            path: repo.0.join("src"),
            relative_path: "src".to_owned(),
            is_symlink: false,
            is_dir: true,
            depth: 0,
            expanded: true,
            ignored: false,
        },
        TreeRow {
            name: "a.rs".to_owned(),
            path: repo.0.join("src/a.rs"),
            relative_path: "src/a.rs".to_owned(),
            is_symlink: false,
            is_dir: false,
            depth: 1,
            expanded: false,
            ignored: false,
        },
        TreeRow {
            name: "b.txt".to_owned(),
            path: repo.0.join("b.txt"),
            relative_path: "b.txt".to_owned(),
            is_symlink: false,
            is_dir: false,
            depth: 0,
            expanded: false,
            ignored: false,
        },
    ];

    assert_eq!(ex.selected_index(), None);
    ex.move_selection(1);
    assert_eq!(ex.selected_index(), Some(0));
    ex.move_selection(1);
    assert_eq!(ex.selected_index(), Some(1));
    ex.move_selection(10);
    assert_eq!(ex.selected_index(), Some(2));
    ex.move_selection(-10);
    assert_eq!(ex.selected_index(), Some(0));
    // 깊이 0 행에서는 부모가 없다.
    assert!(!ex.select_parent());
    ex.move_selection(1);
    assert!(ex.select_parent());
    assert_eq!(ex.selected_index(), Some(0));
}

#[test]
fn workspace_search_engine_options_and_globs_work() {
    let repo = Repo::new();
    std::fs::create_dir_all(repo.0.join("src")).unwrap();
    std::fs::create_dir_all(repo.0.join("dist")).unwrap();

    std::fs::write(
        repo.0.join("src/alpha.rs"),
        "pub fn alpha_helper() {}\npub fn Alpha() {\n    // 한글 주석 alpha TargetToken 끝\n}\n",
    )
    .unwrap();
    std::fs::write(
        repo.0.join("src/alpha.test.rs"),
        "#[test]\nfn test_alpha() {\n    alpha();\n}\n",
    )
    .unwrap();
    std::fs::write(
        repo.0.join("dist/bundle.js"),
        "function alpha() { return 'alpha'; }\n",
    )
    .unwrap();
    std::fs::write(repo.0.join("src/binary.bin"), b"alpha\0binary\n").unwrap();

    for run_fn in [search_worktree, search_worktree_fallback] {
        // 1. Default case-insensitive substring search finds matches in text files and skips binary/.git.
        let base_opts = SearchOptions {
            query: "alpha".to_owned(),
            ..SearchOptions::default()
        };
        let res = run_fn(&repo.0, &base_opts).unwrap();
        assert_eq!(res.files.len(), 3);
        assert!(
            res.files
                .iter()
                .all(|f| f.relative_path != "src/binary.bin")
        );

        // 2. Case-sensitive (`Aa`): `"Alpha"` only matches line 2 of `src/alpha.rs`.
        let case_opts = SearchOptions {
            query: "Alpha".to_owned(),
            case_sensitive: true,
            ..SearchOptions::default()
        };
        let case_res = run_fn(&repo.0, &case_opts).unwrap();
        assert_eq!(case_res.files.len(), 1);
        assert_eq!(case_res.files[0].relative_path, "src/alpha.rs");
        assert_eq!(case_res.files[0].matches.len(), 1);
        assert_eq!(case_res.files[0].matches[0].line, 2);
        assert_eq!(case_res.files[0].matches[0].column, 8);

        // 3. Whole-word (`ab`): `"alpha"` + case_sensitive matches standalone `alpha`, not `alpha_helper` or `Alpha`.
        let word_opts = SearchOptions {
            query: "alpha".to_owned(),
            case_sensitive: true,
            whole_word: true,
            ..SearchOptions::default()
        };
        let word_res = run_fn(&repo.0, &word_opts).unwrap();
        let alpha_file = word_res
            .files
            .iter()
            .find(|f| f.relative_path == "src/alpha.rs")
            .unwrap();
        assert_eq!(alpha_file.matches.len(), 1);
        assert_eq!(alpha_file.matches[0].line, 3);

        // 4. Regex (`.*`): `pub fn [A-Za-z_]+` matches lines 1 and 2 of `src/alpha.rs`.
        let regex_opts = SearchOptions {
            query: r"pub fn [A-Za-z_]+".to_owned(),
            use_regex: true,
            ..SearchOptions::default()
        };
        let regex_res = run_fn(&repo.0, &regex_opts).unwrap();
        assert_eq!(regex_res.files.len(), 1);
        assert_eq!(regex_res.files[0].matches.len(), 2);

        // Invalid regex returns Err.
        let bad_regex = SearchOptions {
            query: "[unclosed".to_owned(),
            use_regex: true,
            ..SearchOptions::default()
        };
        assert!(run_fn(&repo.0, &bad_regex).is_err());

        // 5. Include & Exclude globs (`*.rs` include, `*.test.rs, dist/**` exclude).
        let glob_opts = SearchOptions {
            query: "alpha".to_owned(),
            include_pattern: "*.rs".to_owned(),
            exclude_pattern: "*.test.rs, dist/**".to_owned(),
            ..SearchOptions::default()
        };
        let glob_res = run_fn(&repo.0, &glob_opts).unwrap();
        assert_eq!(glob_res.files.len(), 1);
        assert_eq!(glob_res.files[0].relative_path, "src/alpha.rs");

        // 6. Multi-byte UTF-8 column & highlight split accuracy.
        let utf8_opts = SearchOptions {
            query: "TargetToken".to_owned(),
            case_sensitive: true,
            ..SearchOptions::default()
        };
        let utf8_res = run_fn(&repo.0, &utf8_opts).unwrap();
        assert_eq!(utf8_res.files.len(), 1);
        let hit = &utf8_res.files[0].matches[0];
        assert_eq!(hit.line, 3);
        // "    // 한글 주석 alpha " is 19 chars -> TargetToken starts at 1-based char column 20.
        assert_eq!(hit.column, 20);
        assert_eq!(hit.match_length, 11);
        let (before, matched, after) =
            split_highlighted_preview(&hit.line_content, hit.column, hit.match_length);
        assert_eq!(before, "// 한글 주석 alpha ");
        assert_eq!(matched, "TargetToken");
        assert_eq!(after, " 끝");

        // 7. Max results truncation.
        let trunc_opts = SearchOptions {
            query: "alpha".to_owned(),
            max_results: 2,
            ..SearchOptions::default()
        };
        let trunc_res = run_fn(&repo.0, &trunc_opts).unwrap();
        assert_eq!(trunc_res.total_matches, 2);
        assert!(trunc_res.truncated);
    }
}

/// APP-F06: 폴백 정규식 엔진은 `rg`(Rust regex 문법)와 같은 의미여야 한다. 인라인 플래그·교대·
/// 반복 횟수·그룹 반복이 `rg` 유무와 무관하게 같은 줄을 찾고, 잘못된 패턴은 명시적 오류다.
#[test]
fn workspace_search_regex_semantics_match_ripgrep_on_both_engines() {
    let repo = Repo::new();
    std::fs::write(
        repo.0.join("words.txt"),
        "needle\nNEEDLE\nfoo\nbar\nbaz\nabab\nabbb\na\naa\naaa\nfoo bar\n",
    )
    .unwrap();

    for run_fn in [search_worktree, search_worktree_fallback] {
        let lines = |query: &str, whole_word: bool| -> Vec<u32> {
            let res = run_fn(
                &repo.0,
                &SearchOptions {
                    query: query.to_owned(),
                    use_regex: true,
                    case_sensitive: true,
                    whole_word,
                    ..SearchOptions::default()
                },
            )
            .unwrap();
            res.files
                .iter()
                .flat_map(|f| f.matches.iter().map(|m| m.line))
                .collect()
        };
        assert_eq!(lines("(?i)needle", false), [1, 2]);
        assert_eq!(lines("foo|bar", false), [3, 4, 11, 11]);
        assert_eq!(lines("^(ab)+$", false), [6]);
        assert_eq!(lines("^a{2,3}$", false), [9, 10]);
        assert_eq!(lines("ba.", true), [4, 5, 11]);
        assert!(
            run_fn(
                &repo.0,
                &SearchOptions {
                    query: "(".to_owned(),
                    use_regex: true,
                    ..SearchOptions::default()
                },
            )
            .is_err()
        );
    }
}

/// APP-F05: 원격 호스트 작업공간 검색은 같은 절대 경로의 로컬 디렉터리를 뒤지지 않고 명시적 미지원
/// 상태를 보여 준다. 호스트 전환은 이전 호스트의 검색 결과를 지운다.
#[gpui::test]
fn remote_workspace_search_fails_closed_and_host_switch_clears_results(
    cx: &mut gpui::TestAppContext,
) {
    let repo = Repo::new();
    std::fs::write(repo.0.join("local.txt"), "SECRET_LOCAL_TOKEN\n").unwrap();

    cx.update(gpui_component::init);
    let repo_path = repo.0.clone();
    let (view, cx) = cx.add_window_view(|_, cx| {
        let mut p = Panel::unconnected(repo_path, cx);
        p.visible = false;
        p
    });
    cx.run_until_parked();

    // 로컬 작업공간: 검색이 로컬 파일을 찾는다.
    cx.update(|window, cx| {
        view.update(cx, |p, cx| {
            p.show_search(window, cx);
            p.set_search_query("SECRET_LOCAL_TOKEN", cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| view.read(cx).search_result().total_matches),
        1
    );
    assert!(cx.debug_bounds("search-remote-unsupported").is_none());

    // 같은 경로의 원격 호스트로 전환: 이전 결과가 지워지고 로컬을 검색하지 않는다.
    let sock = repo.0.join("missing.sock");
    cx.update(|_, cx| {
        view.update(cx, |p, cx| {
            p.connect(HostTarget::remote("fixture", sock), cx);
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        let p = view.read(cx);
        assert!(p.remote_host());
        assert!(p.search.remote);
        assert_eq!(p.search_result().total_matches, 0);
        assert!(p.search_rows().is_empty());
        assert!(!p.search.searching);
        assert!(p.search.error.is_none());
        assert_eq!(p.search_options().query, "SECRET_LOCAL_TOKEN");
    });
    assert!(cx.debug_bounds("search-remote-unsupported").is_some());
    assert!(cx.debug_bounds("search-empty-no-results").is_none());
    assert!(cx.debug_bounds("search-loading").is_none());

    // 원격 상태에서 다시 검색을 요청해도 로컬 결과는 나오지 않는다.
    cx.update(|_, cx| {
        view.update(cx, |p, cx| p.set_search_query("SECRET_LOCAL_TOKEN", cx));
    });
    cx.executor()
        .advance_clock(search::SEARCH_DEBOUNCE + Duration::from_millis(50));
    cx.run_until_parked();
    cx.update(|_, cx| {
        let p = view.read(cx);
        assert_eq!(p.search_result().total_matches, 0);
        assert!(p.search_rows().is_empty());
        assert!(!p.search.searching);
    });
    assert!(cx.debug_bounds("search-remote-unsupported").is_some());
}

/// APP-F06: 단어 단위(`-w`) 검색은 `rg`의 반쪽 경계 의미를 따른다 — 패턴이 비단어 문자로 시작·끝나도
/// (`foo()`·`--flag`·`$VAR`·`.env`·`@user`) 매치 앞뒤가 단어 문자가 아니면 찾고, 교대는 경계에 맞는
/// 더 긴 대안(`foobar`)을 고르며, 위치·길이(하이라이트)가 두 엔진에서 같다. 기대값은 설치된
/// `rg 15.2 --json -w`의 실측이다.
#[test]
fn workspace_search_whole_word_matches_ripgrep_half_boundaries() {
    let repo = Repo::new();
    std::fs::write(
        repo.0.join("words.txt"),
        "call foo() here\nfoo()x\nxfoo()\n--flag and --flagged\n$VAR $VARIANT\nfoo foobar foo\nfoofoo\nCafé café CAFÉ\n한글 한글날\nbar_foo foo_bar\n.env .envrc\n@user @username\n",
    )
    .unwrap();

    for run_fn in [search_worktree, search_worktree_fallback] {
        let hits = |query: &str, use_regex: bool, case_sensitive: bool| -> Vec<(u32, u32, u32)> {
            let res = run_fn(
                &repo.0,
                &SearchOptions {
                    query: query.to_owned(),
                    use_regex,
                    case_sensitive,
                    whole_word: true,
                    ..SearchOptions::default()
                },
            )
            .unwrap();
            res.files
                .iter()
                .flat_map(|f| f.matches.iter().map(|m| (m.line, m.column, m.match_length)))
                .collect()
        };
        assert_eq!(hits(r"foo\(\)", true, true), [(1, 6, 5)]);
        assert_eq!(hits("foo()", false, true), [(1, 6, 5)]);
        assert_eq!(hits("--flag", false, true), [(4, 1, 6)]);
        assert_eq!(hits("$VAR", false, true), [(5, 1, 4)]);
        assert_eq!(
            hits("foo|foobar", true, true),
            [(1, 6, 3), (2, 1, 3), (6, 1, 3), (6, 5, 6), (6, 12, 3)]
        );
        assert_eq!(
            hits("foo", false, true),
            [(1, 6, 3), (2, 1, 3), (6, 1, 3), (6, 12, 3)]
        );
        assert_eq!(
            hits("café", false, false),
            [(8, 1, 4), (8, 6, 4), (8, 11, 4)]
        );
        assert_eq!(
            hits("(?i)café", true, true),
            [(8, 1, 4), (8, 6, 4), (8, 11, 4)]
        );
        assert_eq!(hits("café", false, true), [(8, 6, 4)]);
        assert_eq!(hits("한글", false, true), [(9, 1, 2)]);
        assert!(
            hits("bar", false, true).is_empty(),
            "underscore is a word char"
        );
        assert_eq!(hits(".env", false, true), [(11, 1, 4)]);
        assert_eq!(hits("@user", false, true), [(12, 1, 5)]);
    }
}

/// APP-F01·F05: 원격 호스트 작업공간인데 전송이 없으면(시작 중·호스트 제거) 같은 절대 경로의 로컬
/// 저장소에 붙은 채로 두지 않는다. 검색·기록 범위가 원격 호스트로 바뀌고, 전송이 생겨 실제 원격 타깃이
/// 오면 원격 모드를 유지하며, 로컬로 돌아오면 로컬 모드로 돌아온다.
#[gpui::test]
fn remote_workspace_without_transport_never_touches_colliding_local_repo(
    cx: &mut gpui::TestAppContext,
) {
    use krill_proto::agent_history::VaultScope;
    use krill_proto::daemon::Paths;

    let repo = Repo::new();
    cx.update(gpui_component::init);
    let history = cx.update(|cx| {
        cx.new(|_| {
            crate::agent_history::Panel::new(std::sync::Arc::new(|_| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::NotConnected,
                    "no daemon in tests",
                ))
            }))
        })
    });
    let repo_path = repo.0.clone();
    let hist = history.clone();
    let (view, cx) = cx.add_window_view(|_, cx| {
        let mut p = Panel::unconnected(repo_path, cx);
        p.set_history(hist, cx);
        p
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        history.update(cx, |h, cx| h.set_scope(VaultScope::Workspace, cx));
    });
    assert!(!cx.update(|_, cx| view.read(cx).remote_host()));
    let scope_path = repo.0.display().to_string();
    assert_eq!(
        cx.update(|_, cx| history.read(cx).build_search_query().paths),
        [scope_path.as_str()]
    );

    // 전송 없는 원격 호스트로 전환: 검색은 원격 모드로 닫고 기록은 같은 경로의 원격 호스트에 묶는다.
    cx.update(|_, cx| {
        view.update(cx, |p, cx| {
            p.disconnect_remote(&HostId::Remote("studio".into()), cx);
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        let p = view.read(cx);
        assert!(p.remote_host());
        assert!(p.search.remote);
        assert_eq!(history.read(cx).host(), &HostId::Remote("studio".into()));
        assert_eq!(
            history.read(cx).build_search_query().paths,
            [scope_path.as_str()]
        );
    });

    // 다른 폴더로 바꾸거나(셸의 `set_repo` 순서) 같은 경로를 다시 지정해도 원격 모드를 유지한다.
    let repo_path = repo.0.clone();
    let other = repo.0.join("other");
    cx.update(|_, cx| {
        view.update(cx, |p, cx| {
            p.set_repo(other, cx);
            p.set_repo(repo_path, cx);
            p.disconnect_remote(&HostId::Remote("studio".into()), cx);
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        let p = view.read(cx);
        assert!(p.remote_host());
        assert!(p.search.remote);
    });

    // 로컬 호스트는 `disconnect_remote`의 대상이 아니다(전송 없는 로컬은 그대로 둔다).
    cx.update(|_, cx| {
        view.update(cx, |p, cx| p.disconnect_remote(&HostId::Local, cx));
    });
    assert!(cx.update(|_, cx| view.read(cx).remote_host()));

    // 전송이 생기면 같은 호스트의 실제 타깃으로 바꾸되 원격 모드는 유지한다.
    let sock = repo.0.join("missing.sock");
    cx.update(|_, cx| {
        view.update(cx, |p, cx| {
            p.connect(HostTarget::remote("studio", sock), cx);
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        let p = view.read(cx);
        assert!(p.remote_host());
        assert!(p.search.remote);
    });

    // 로컬 호스트로 돌아오면 검색·기록이 이 Mac으로 돌아온다.
    let paths = Paths {
        socket: repo.0.join("local.sock"),
        holder: PathBuf::new(),
        krilld: PathBuf::new(),
    };
    cx.update(|_, cx| {
        view.update(cx, |p, cx| p.connect(HostTarget::local(paths), cx));
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        let p = view.read(cx);
        assert!(!p.remote_host());
        assert!(!p.search.remote);
        assert_eq!(history.read(cx).host(), &HostId::Local);
        assert_eq!(
            history.read(cx).build_search_query().paths,
            [scope_path.as_str()]
        );
    });
}

#[gpui::test]
fn workspace_search_panel_tab_virtualized_rows_and_open_file_at_work(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::Focusable as _;
    use std::cell::RefCell;
    use std::fmt::Write as _;
    use std::rc::Rc;

    let repo = Repo::new();
    std::fs::create_dir_all(repo.0.join("src")).unwrap();
    // Put 80 matches in `src/many_0.rs` (capped at DEFAULT_MAX_MATCHES_PER_FILE = 50 + FileTruncated row)
    // and 40 matches each in `src/many_1.rs..=src/many_3.rs` so 150+ virtualized rows stay exercised.
    let mut capped_source = String::new();
    for i in 0..80 {
        writeln!(capped_source, "pub fn needle_item_{i:03}() {{}}").unwrap();
    }
    std::fs::write(repo.0.join("src/many_0.rs"), &capped_source).unwrap();
    let mut uncapped_source = String::new();
    for i in 0..40 {
        writeln!(uncapped_source, "pub fn needle_item_{i:03}() {{}}").unwrap();
    }
    for idx in 1..=3 {
        std::fs::write(repo.0.join(format!("src/many_{idx}.rs")), &uncapped_source).unwrap();
    }
    std::fs::write(
        repo.0.join("src/other.rs"),
        "fn main() {\n    let NEEDLE_ITEM = 1;\n}\n",
    )
    .unwrap();

    cx.update(gpui_component::init);
    let repo_path = repo.0.clone();
    let (view, cx) = cx.add_window_view(|_, cx| Panel::unconnected(repo_path, cx));
    cx.run_until_parked();

    let opened_at: Rc<RefCell<Vec<OpenFileAt>>> = Rc::new(RefCell::new(Vec::new()));
    let opened_hook = opened_at.clone();
    let _sub = cx.update(|_, cx| {
        cx.subscribe(&view, move |_, e: &OpenFileAt, _| {
            opened_hook.borrow_mut().push(e.clone());
        })
    });

    // Click `diff-tab-search` to switch to Search tab and focus the query input.
    let search_tab = cx.debug_bounds("diff-tab-search").unwrap();
    cx.simulate_mouse_down(search_tab.center(), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(search_tab.center(), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();

    assert_eq!(
        cx.update(|_, cx| view.read(cx).active_tab()),
        PanelTab::Search
    );
    assert!(
        cx.update(|window, cx| {
            view.read(cx)
                .search
                .query_input
                .as_ref()
                .unwrap()
                .focus_handle(cx)
                .is_focused(window)
        }),
        "clicking diff-tab-search must focus the search query input"
    );
    assert!(cx.debug_bounds("search-pane").is_some());
    assert!(cx.debug_bounds("search-toolbar").is_some());
    assert!(cx.debug_bounds("search-filters").is_some());
    assert!(cx.debug_bounds("search-empty-idle").is_some());

    // OWE-777: Type "needle_ite", switch to Files tab via `show_files` (⇧⌘E),
    // then click `diff-tab-search` with the mouse and immediately type "m".
    cx.simulate_keystrokes("n e e d l e _ i t e");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| view.read(cx).search_options().query.clone()),
        "needle_ite"
    );
    // OWE-849: 디바운스 대기 중에는 로딩 표시만 뜨고 결과 없음/요약이 먼저 뜨지 않는다.
    assert!(cx.debug_bounds("search-loading").is_some());
    assert!(cx.debug_bounds("search-summary").is_none());
    assert!(cx.debug_bounds("search-empty-no-results").is_none());
    cx.executor()
        .advance_clock(search::SEARCH_DEBOUNCE + Duration::from_millis(50));
    cx.run_until_parked();

    cx.update(|window, cx| {
        view.update(cx, |p, cx| p.show_files(window, cx));
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| view.read(cx).active_tab()),
        PanelTab::Files
    );

    let search_tab = cx.debug_bounds("diff-tab-search").unwrap();
    cx.simulate_mouse_down(search_tab.center(), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(search_tab.center(), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    cx.simulate_keystrokes("m");
    cx.run_until_parked();
    // OWE-849: 디바운스 대기(150ms)가 끝나야 새 검색이 실행된다.
    cx.executor()
        .advance_clock(search::SEARCH_DEBOUNCE + Duration::from_millis(50));
    cx.run_until_parked();

    assert_eq!(
        cx.update(|_, cx| view.read(cx).search_options().query.clone()),
        "needle_item"
    );
    assert_eq!(
        cx.update(|_, cx| view.read(cx).explorer.filter_query.clone()),
        ""
    );

    assert!(cx.debug_bounds("search-summary").is_some());
    // 50 (capped `many_0.rs`) + 3 * 40 (`many_1..3.rs`) + 1 (`other.rs`) = 171 matches.
    assert_eq!(
        cx.update(|_, cx| view.read(cx).search_result().total_matches),
        171
    );
    assert!(
        cx.update(|_, cx| {
            let res = view.read(cx).search_result();
            res.files[0].capped
                && res.files[0].matches.len() == search::DEFAULT_MAX_MATCHES_PER_FILE
        }),
        "src/many_0.rs must be capped at DEFAULT_MAX_MATCHES_PER_FILE"
    );
    assert!(
        cx.update(|_, cx| {
            view.read(cx).search_rows().iter().any(|row| {
                matches!(
                    row,
                    search::SearchRow::FileTruncated {
                        file_idx: 0,
                        omitted,
                    } if *omitted >= 1
                )
            })
        }),
        "capped file must emit a FileTruncated row"
    );
    // 5 headers + 171 matches + 1 FileTruncated row = 177 rows.
    assert_eq!(cx.update(|_, cx| view.read(cx).search_rows().len()), 177);
    assert!(
        cx.update(|_, cx| view.read(cx).search.rendered_rows) < 60,
        "uniform_list must virtualize 150+ search result rows"
    );

    // Click `search-toggle-case` (`Aa`) -> excludes `NEEDLE_ITEM` in `src/other.rs`.
    let case_btn = cx.debug_bounds("search-toggle-case").unwrap();
    cx.simulate_click(case_btn.center(), Modifiers::default());
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| view.read(cx).search_result().total_matches),
        170
    );
    assert_eq!(
        cx.update(|_, cx| view.read(cx).search_result().files.len()),
        4
    );

    // Click match row 1 (line 1, column 8 of `src/many_0.rs`) -> emits `OpenFileAt`.
    let match_row = cx.debug_bounds("search-row-1").unwrap();
    cx.simulate_mouse_down(match_row.center(), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(match_row.center(), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();

    assert_eq!(
        opened_at.borrow().as_slice(),
        &[OpenFileAt {
            path: repo.0.join("src/many_0.rs"),
            line: 1,
            column: 8,
        }]
    );

    // Click file header row 0 -> collapses `src/many_0.rs` (50 matches + 1 FileTruncated row hidden).
    let header_row = cx.debug_bounds("search-row-0").unwrap();
    cx.simulate_mouse_down(header_row.center(), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(header_row.center(), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    // 4 headers + 3 * 40 matches = 124 rows remain after collapsing file 0.
    assert_eq!(cx.update(|_, cx| view.read(cx).search_rows().len()), 124);
}

#[test]
fn workspace_search_long_line_highlight_regex_step_cap_and_rg_truncation_work() {
    use std::os::unix::fs::PermissionsExt as _;

    let repo = Repo::new();
    std::fs::create_dir_all(repo.0.join("src")).unwrap();

    // 1. Long line (> 300 chars) match windowing and relative highlight splitting.
    let prefix = "x".repeat(350);
    let suffix = "y".repeat(60);
    let long_line = format!("{prefix}LongLineNeedle{suffix}\n");
    std::fs::write(repo.0.join("src/minified.js"), &long_line).unwrap();

    for run_fn in [search_worktree, search_worktree_fallback] {
        let opts = SearchOptions {
            query: "LongLineNeedle".to_owned(),
            case_sensitive: true,
            ..SearchOptions::default()
        };
        let res = run_fn(&repo.0, &opts).unwrap();
        assert_eq!(res.files.len(), 1);
        let hit = &res.files[0].matches[0];
        assert_eq!(hit.line, 1);
        assert_eq!(hit.column, 351);
        assert_eq!(hit.match_length, 14);
        assert!(hit.line_content.chars().count() <= 300);
        let (before, matched, after) =
            split_highlighted_preview(&hit.line_content, hit.column, hit.match_length);
        assert_eq!(matched, "LongLineNeedle");
        assert!(!before.is_empty());
        assert_eq!(after, suffix);
    }

    // 2. Patterns that explode in a backtracking engine stay bounded (the fallback compiles the
    //    same linear-time `regex` engine `rg` uses, APP-F06).
    std::fs::write(
        repo.0.join("src/backtrack.txt"),
        format!("{}!\naaaaaab\n", "a".repeat(60)),
    )
    .unwrap();
    for pattern in ["(a+)+b", "a+a+a+a+a+a+b"] {
        let started = std::time::Instant::now();
        let res = search_worktree_fallback(
            &repo.0,
            &SearchOptions {
                query: pattern.to_owned(),
                use_regex: true,
                case_sensitive: true,
                ..SearchOptions::default()
            },
        )
        .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "fallback regex {pattern} must be bounded by step cap"
        );
        let bt_file = res
            .files
            .iter()
            .find(|f| f.relative_path == "src/backtrack.txt")
            .unwrap();
        assert_eq!(bt_file.matches.len(), 1);
        assert_eq!(bt_file.matches[0].line, 2);
    }

    // 3. `search_with_rg_limits` sets `truncated = true` when stdout cap or timeout is hit
    // even when parsed matches < max_results.
    let bin_dir = repo.0.join("mock_bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let mock_rg_cap = bin_dir.join("rg_cap");
    std::fs::write(
        &mock_rg_cap,
        "#!/bin/sh\nprintf '{\"type\":\"match\",\"data\":{\"path\":{\"text\":\"src/minified.js\"},\"lines\":{\"text\":\"LongLineNeedle\\\\n\"},\"line_number\":1,\"submatches\":[{\"start\":0,\"end\":14}]}}\\n'\nprintf '{\"type\":\"match\",\"data\":{\"path\":{\"text\":\"src/minified.js\"},\"lines\":{\"text\":\"truncated_line'\n",
    )
    .unwrap();
    std::fs::set_permissions(&mock_rg_cap, std::fs::Permissions::from_mode(0o755)).unwrap();

    let cap_res = super::search::search_with_rg_limits(
        &mock_rg_cap,
        &repo.0,
        &SearchOptions {
            query: "LongLineNeedle".to_owned(),
            max_results: 100,
            ..SearchOptions::default()
        },
        Duration::from_secs(2),
        180,
    )
    .unwrap();
    assert_eq!(cap_res.total_matches, 1);
    assert!(
        cap_res.truncated,
        "stdout byte cap must mark result as truncated even when total_matches < max_results"
    );

    let mock_rg_slow = bin_dir.join("rg_slow");
    std::fs::write(
        &mock_rg_slow,
        "#!/bin/sh\nprintf '{\"type\":\"match\",\"data\":{\"path\":{\"text\":\"src/minified.js\"},\"lines\":{\"text\":\"LongLineNeedle\\\\n\"},\"line_number\":1,\"submatches\":[{\"start\":0,\"end\":14}]}}\\n'\nsleep 2\n",
    )
    .unwrap();
    std::fs::set_permissions(&mock_rg_slow, std::fs::Permissions::from_mode(0o755)).unwrap();

    let slow_res = super::search::search_with_rg_limits(
        &mock_rg_slow,
        &repo.0,
        &SearchOptions {
            query: "LongLineNeedle".to_owned(),
            max_results: 100,
            ..SearchOptions::default()
        },
        Duration::from_millis(40),
        1024 * 1024,
    )
    .unwrap();
    assert!(
        slow_res.truncated,
        "rg timeout must mark result as truncated even when total_matches < max_results"
    );

    // 4. `query_git_ignored_set_with_limits` respects stdout byte cap and drops incomplete trailing entry.
    std::fs::write(repo.0.join(".gitignore"), "*.ignored\n").unwrap();
    let paths: Vec<String> = (0..20).map(|i| format!("file_{i:02}.ignored")).collect();
    let ignored = super::search::query_git_ignored_set_with_limits(
        &repo.0,
        &paths,
        Duration::from_secs(2),
        40,
    );
    assert!(ignored.contains("file_00.ignored"));
    assert!(ignored.iter().all(|entry| entry.ends_with(".ignored")));
}

#[test]
fn fit_highlighted_preview_for_cols_elides_leading_context_and_adapts_to_panel_width() {
    let repo = Repo::new();
    let long_line = format!("{}NEEDLE\n", "x".repeat(320));
    std::fs::write(repo.0.join("long.txt"), &long_line).unwrap();
    std::fs::write(
        repo.0.join("source.rs"),
        "fn main() { println!(\"CHANGED NEEDLE\"); }\n",
    )
    .unwrap();

    let res = search_worktree_fallback(
        &repo.0,
        &SearchOptions {
            query: "NEEDLE".to_owned(),
            case_sensitive: true,
            ..SearchOptions::default()
        },
    )
    .unwrap();
    let long_hit = &res
        .files
        .iter()
        .find(|f| f.relative_path == "long.txt")
        .unwrap()
        .matches[0];
    let source_hit = &res
        .files
        .iter()
        .find(|f| f.relative_path == "source.rs")
        .unwrap()
        .matches[0];

    let default_cols = max_cols_for_row_width(280.0, 6.6);
    assert_eq!(default_cols, 30);

    let (long_before_narrow, long_matched_narrow, long_after_narrow) =
        fit_highlighted_preview_for_cols(
            &long_hit.line_content,
            long_hit.column,
            long_hit.match_length,
            default_cols,
        );
    assert_eq!(long_matched_narrow, "NEEDLE");
    assert!(long_before_narrow.starts_with('…'));
    assert!(
        long_before_narrow.chars().count() + long_matched_narrow.chars().count() <= default_cols,
        "elided before + matched must fit inside default 280pt panel column budget"
    );
    assert!(long_after_narrow.is_empty());

    let (src_before_narrow, src_matched_narrow, src_after_narrow) =
        fit_highlighted_preview_for_cols(
            &source_hit.line_content,
            source_hit.column,
            source_hit.match_length,
            default_cols,
        );
    assert_eq!(src_matched_narrow, "NEEDLE");
    assert!(src_before_narrow.starts_with('…'));
    assert!(src_before_narrow.ends_with("println!(\"CHANGED "));
    assert_eq!(src_after_narrow, "\"); }");

    let wide_cols = max_cols_for_row_width(500.0, 6.6);
    let (long_before_wide, long_matched_wide, _) = fit_highlighted_preview_for_cols(
        &long_hit.line_content,
        long_hit.column,
        long_hit.match_length,
        wide_cols,
    );
    assert_eq!(long_matched_wide, "NEEDLE");
    assert!(
        long_before_wide.chars().count() > long_before_narrow.chars().count(),
        "wider panel must expose more leading context before the match"
    );

    let (src_before_wide, src_matched_wide, _) = fit_highlighted_preview_for_cols(
        &source_hit.line_content,
        source_hit.column,
        source_hit.match_length,
        wide_cols,
    );
    assert_eq!(src_matched_wide, "NEEDLE");
    assert_eq!(src_before_wide, "fn main() { println!(\"CHANGED ");
}

#[gpui::test]
fn workspace_search_default_width_panel_keeps_long_line_highlight_visible(
    cx: &mut gpui::TestAppContext,
) {
    struct NarrowHost(Entity<Panel>);
    impl Render for NarrowHost {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().w(px(280.)).h(px(600.)).flex().flex_col().child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(self.0.clone()),
            )
        }
    }

    let repo = Repo::new();
    std::fs::write(
        repo.0.join("long.txt"),
        format!("{}NEEDLE\n", "x".repeat(320)),
    )
    .unwrap();
    std::fs::write(
        repo.0.join("source.rs"),
        "fn main() { println!(\"CHANGED NEEDLE\"); }\n",
    )
    .unwrap();

    cx.update(gpui_component::init);
    let repo_path = repo.0.clone();
    let mut panel_handle: Option<Entity<Panel>> = None;
    let (_, cx) = cx.add_window_view(|_, cx| {
        let p = cx.new(|cx| Panel::unconnected(repo_path, cx));
        panel_handle = Some(p.clone());
        NarrowHost(p)
    });
    let view = panel_handle.unwrap();
    cx.run_until_parked();

    let search_tab = cx.debug_bounds("diff-tab-search").unwrap();
    cx.simulate_mouse_down(search_tab.center(), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(search_tab.center(), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();

    cx.update(|_, cx| {
        view.update(cx, |p, cx| p.set_search_query("NEEDLE", cx));
    });
    cx.run_until_parked();

    let long_match = cx.debug_bounds("search-match-long.txt-1-321").unwrap();
    let long_highlight = cx.debug_bounds("search-highlight-long.txt-1-321").unwrap();
    assert!(
        long_highlight.size.width > px(0.),
        "long.txt NEEDLE highlight must have non-zero width"
    );
    assert!(
        long_highlight.origin.x >= long_match.origin.x
            && long_highlight.right() <= long_match.right(),
        "long.txt NEEDLE highlight ({long_highlight:?}) must stay inside 280pt match row ({long_match:?})"
    );

    let src_match = cx.debug_bounds("search-match-source.rs-1-31").unwrap();
    let src_highlight = cx.debug_bounds("search-highlight-source.rs-1-31").unwrap();
    assert!(
        src_highlight.size.width > px(0.),
        "source.rs NEEDLE highlight must have non-zero width"
    );
    assert!(
        src_highlight.origin.x >= src_match.origin.x && src_highlight.right() <= src_match.right(),
        "source.rs NEEDLE highlight ({src_highlight:?}) must stay inside 280pt match row ({src_match:?})"
    );
}

#[gpui::test]
fn right_panel_icon_only_tabs_switch_on_click_show_tooltips_and_fit_default_width(
    cx: &mut gpui::TestAppContext,
) {
    use crate::i18n::Language;

    struct NarrowHost(Entity<Panel>);
    impl Render for NarrowHost {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().w(px(280.)).h(px(600.)).flex().flex_col().child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(self.0.clone()),
            )
        }
    }

    cx.update(gpui_component::init);
    cx.update(|cx| crate::i18n::set_language(Language::Ko, cx));
    assert_eq!(PanelTab::Files.label(), "파일");
    assert_eq!(PanelTab::Search.label(), "검색");
    assert_eq!(PanelTab::Files.tooltip(), "파일 탐색기 (⇧⌘E)");
    assert_eq!(PanelTab::Search.tooltip(), "워크스페이스 검색 (⇧⌘F)");

    cx.update(|cx| crate::i18n::set_language(Language::En, cx));
    assert_eq!(PanelTab::Files.label(), "Files");
    assert_eq!(PanelTab::Search.label(), "Search");
    assert_eq!(PanelTab::Files.tooltip(), "File Explorer (⇧⌘E)");
    assert_eq!(PanelTab::Search.tooltip(), "Search in Workspace (⇧⌘F)");
    cx.update(|cx| crate::i18n::set_language(Language::Ko, cx));

    let repo = Repo::new();
    let repo_path = repo.0.clone();
    let mut panel_handle: Option<Entity<Panel>> = None;
    let (_, cx) = cx.add_window_view(|_, cx| {
        let p = cx.new(|cx| Panel::unconnected(repo_path, cx));
        panel_handle = Some(p.clone());
        NarrowHost(p)
    });
    let view = panel_handle.unwrap();
    cx.run_until_parked();

    // Default tab is Files; only its active indicator bar is rendered.
    assert_eq!(
        cx.update(|_, cx| view.read(cx).active_tab()),
        PanelTab::Files
    );
    for candidate in PanelTab::ALL {
        assert_eq!(
            cx.debug_bounds(candidate.active_selector()).is_some(),
            candidate == PanelTab::Files,
            "{candidate:?}"
        );
    }

    // Icon-only tabs stay compact and every tab fits before the refresh button in a 280pt panel.
    let files_bounds = cx.debug_bounds("diff-tab-files").unwrap();
    let search_bounds = cx.debug_bounds("diff-tab-search").unwrap();
    let history_bounds = cx.debug_bounds("diff-tab-history").unwrap();
    let refresh_bounds = cx.debug_bounds("diff-refresh").unwrap();
    assert!(
        files_bounds.size.width <= px(36.) && search_bounds.size.width <= px(36.),
        "icon-only tabs must not include inline text labels: files={files_bounds:?}, search={search_bounds:?}"
    );
    assert!(
        history_bounds.right() <= refresh_bounds.origin.x,
        "all icon tabs must fit left of refresh button inside 280pt panel: history={history_bounds:?}, refresh={refresh_bounds:?}"
    );

    let click = |selector: &'static str, cx: &mut gpui::VisualTestContext| {
        let bounds = cx.debug_bounds(selector).unwrap();
        cx.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
    };

    // Click each tab and verify active_tab() + active bottom indicator bar transition.
    for tab in [PanelTab::Search, PanelTab::History, PanelTab::Files] {
        click(tab.selector(), cx);
        assert_eq!(cx.update(|_, cx| view.read(cx).active_tab()), tab);
        for candidate in PanelTab::ALL {
            assert_eq!(
                cx.debug_bounds(candidate.active_selector()).is_some(),
                candidate == tab,
                "active indicator mismatch for {candidate:?} when active tab is {tab:?}"
            );
        }
    }

    // Hovering each tab icon opens its specific tooltip popup.
    for tab in PanelTab::ALL {
        cx.simulate_mouse_move(gpui::point(px(275.), px(595.)), None, Modifiers::default());
        cx.run_until_parked();
        let bounds = cx.debug_bounds(tab.selector()).unwrap();
        cx.simulate_mouse_move(bounds.center(), None, Modifiers::default());
        cx.executor().advance_clock(Duration::from_millis(600));
        cx.run_until_parked();
        assert!(
            cx.debug_bounds(tab.tooltip_selector()).is_some(),
            "hovering {} must display tooltip '{}' ({})",
            tab.selector(),
            tab.tooltip(),
            tab.tooltip_selector()
        );
    }
}

/// OWE-856: 우측 패널 상단 탭은 역할·라벨·선택 상태를 노출한다.
/// 2026-12-07: 레이아웃 파일(postcard)에 남은 옛 변경 사항·Checks 탭은 파일 탭으로 읽고,
/// 남은 탭은 옛 순번 그대로 쓴다(옛 앱도 새 파일을 읽는다).
#[test]
fn stored_panel_tab_keeps_old_postcard_indices() {
    #[derive(serde::Serialize)]
    enum OldTab {
        Changes,
        Files,
        Search,
        Checks,
        History,
    }
    let read = |old: OldTab| {
        postcard::from_bytes::<PanelTab>(&postcard::to_allocvec(&old).unwrap()).unwrap()
    };
    assert_eq!(read(OldTab::Changes), PanelTab::Files);
    assert_eq!(read(OldTab::Files), PanelTab::Files);
    assert_eq!(read(OldTab::Search), PanelTab::Search);
    assert_eq!(read(OldTab::Checks), PanelTab::Files);
    assert_eq!(read(OldTab::History), PanelTab::History);
    for (tab, old) in [
        (PanelTab::Files, OldTab::Files),
        (PanelTab::Search, OldTab::Search),
        (PanelTab::History, OldTab::History),
    ] {
        assert_eq!(
            postcard::to_allocvec(&tab).unwrap(),
            postcard::to_allocvec(&old).unwrap()
        );
    }
}

#[gpui::test]
fn panel_tab_buttons_expose_role_label_and_selected(cx: &mut gpui::TestAppContext) {
    let p = cx.update(|cx| crate::ui::palette(cx));
    for tab in PanelTab::ALL {
        for active in [false, true] {
            let el = Panel::render_tab_button(tab, active, p);
            let mut node = gpui::accesskit::Node::new(gpui::Role::Unknown);
            gpui::Element::write_a11y_info(&el, &mut node);
            assert_eq!(
                gpui::Element::a11y_role(&el),
                Some(gpui::Role::Tab),
                "{tab:?}"
            );
            assert_eq!(node.label(), Some(tab.tooltip()), "{tab:?}");
            assert_eq!(node.is_selected(), Some(active), "{tab:?}");
        }
    }
}

#[gpui::test]
fn panel_tab_arrows_move_focus_and_native_space_keeps_selection(cx: &mut gpui::TestAppContext) {
    cx.update(gpui_component::init);
    let (view, cx) = cx.add_window_view(|_, cx| {
        Panel::unconnected(PathBuf::from("/tmp/krill-panel-tab-probe"), cx)
    });
    view.update(cx, |p, cx| {
        p.explorer.loaded_root = true;
        cx.notify();
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        let focus = view.read(cx).tab_focus[0].clone();
        focus.focus(window, cx);
    });
    // Left from the first tab wraps to the last one and moves focus with the selection.
    cx.simulate_keystrokes("left");
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert_eq!(view.read(cx).tab, PanelTab::History);
        assert!(view.read(cx).tab_focus[2].is_focused(window));
    });
    cx.simulate_keystrokes("space");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("space").unwrap(),
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert_eq!(view.read(cx).tab, PanelTab::History);
        assert!(view.read(cx).tab_focus[2].is_focused(window));
    });
    // Right from the last tab wraps back to the first one.
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert_eq!(view.read(cx).tab, PanelTab::Files);
        assert!(view.read(cx).tab_focus[0].is_focused(window));
    });
}

#[gpui::test]
fn explorer_range_drag_and_os_drop_use_local_transfer_queue(cx: &mut gpui::TestAppContext) {
    let repo = Repo::plain();
    std::fs::create_dir(repo.0.join("dest")).unwrap();
    std::fs::write(repo.0.join("b.txt"), "b").unwrap();
    std::fs::write(repo.0.join("c.txt"), "c").unwrap();
    cx.update(gpui_component::init);
    let (panel, cx) = cx.add_window_view(|_, cx| Panel::unconnected(repo.0.clone(), cx));
    panel.update(cx, |panel, cx| panel.set_tab(PanelTab::Files, cx));
    cx.run_until_parked();
    let b = cx.debug_bounds("explorer-item-b.txt").unwrap().center();
    let c = cx.debug_bounds("explorer-item-c.txt").unwrap().center();
    cx.simulate_click(b, Modifiers::default());
    cx.simulate_click(
        c,
        Modifiers {
            shift: true,
            ..Modifiers::default()
        },
    );
    cx.run_until_parked();
    let dest = cx.debug_bounds("explorer-item-dest").unwrap().center();
    cx.simulate_mouse_down(b, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(
        gpui::point(b.x + px(20.), b.y),
        MouseButton::Left,
        Modifiers::default(),
    );
    cx.run_until_parked();
    cx.simulate_mouse_move(dest, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(dest, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    assert!(repo.0.join("dest/b.txt").is_file());
    assert!(repo.0.join("dest/c.txt").is_file());
    assert!(!repo.0.join("b.txt").exists());
    assert!(!repo.0.join("c.txt").exists());
    let external = Repo::plain();
    let source = external.0.join("import.txt");
    std::fs::write(&source, "import").unwrap();
    let dest = cx.debug_bounds("explorer-item-dest").unwrap().center();
    cx.simulate_event(gpui::FileDropEvent::Entered {
        position: dest,
        paths: gpui::ExternalPaths(vec![source.clone()].into()),
    });
    cx.run_until_parked();
    cx.simulate_event(gpui::FileDropEvent::Submit { position: dest });
    cx.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(repo.0.join("dest/import.txt")).unwrap(),
        "import"
    );
    assert!(
        source.is_file(),
        "OS drop imports without deleting its source"
    );
    let second = external.0.join("second.txt");
    std::fs::write(&second, "second").unwrap();
    cx.simulate_event(gpui::FileDropEvent::Entered {
        position: dest,
        paths: gpui::ExternalPaths(vec![source.clone(), second.clone()].into()),
    });
    cx.run_until_parked();
    cx.simulate_event(gpui::FileDropEvent::Submit { position: dest });
    cx.run_until_parked();
    assert!(
        !repo.0.join("dest/second.txt").exists(),
        "a conflicting batch stops and keeps later sources"
    );
    assert!(second.is_file());
    assert!(
        cx.update(|_, cx| panel.read(cx).explorer.error.is_some()),
        "a later success must not erase a batch failure"
    );
}

#[cfg(unix)]
#[gpui::test]
fn explorer_link_row_drop_is_rejected_without_bubbling_to_root(cx: &mut gpui::TestAppContext) {
    let repo = Repo::plain();
    std::fs::create_dir(repo.0.join(".git")).unwrap();
    std::os::unix::fs::symlink(repo.0.join(".git"), repo.0.join("alias")).unwrap();
    let external = Repo::plain();
    let source = external.0.join("never-import.txt");
    std::fs::write(&source, "original").unwrap();
    cx.update(gpui_component::init);
    let (panel, cx) = cx.add_window_view(|_, cx| Panel::unconnected(repo.0.clone(), cx));
    panel.update(cx, |panel, cx| panel.set_tab(PanelTab::Files, cx));
    cx.run_until_parked();
    let alias = cx.debug_bounds("explorer-item-alias").unwrap().center();
    cx.simulate_event(gpui::FileDropEvent::Entered {
        position: alias,
        paths: gpui::ExternalPaths(vec![source.clone()].into()),
    });
    cx.run_until_parked();
    cx.simulate_event(gpui::FileDropEvent::Submit { position: alias });
    cx.run_until_parked();
    assert!(!repo.0.join(".git/never-import.txt").exists());
    assert!(!repo.0.join("never-import.txt").exists());
    assert_eq!(std::fs::read_to_string(source).unwrap(), "original");
}
