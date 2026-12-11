use super::app_host::*;
use super::shell;
use gpui::{App, AppContext as _, Bounds, WindowBounds, WindowOptions, px, size};

#[gpui::test]
fn app_menu_is_available_without_windows(cx: &mut gpui::TestAppContext) {
    use krill_app_core::i18n::catalog::general as gtext;
    cx.update(|cx| {
        init(cx);
        let menus = cx
            .get_menus()
            .expect("app menu must exist even with no windows");
        assert!(menus.iter().any(|m| m.name.as_ref() == "Krill"));
        assert!(menus.iter().any(|m| m.name.as_ref() == gtext::FILE.get()));
        assert!(menus.iter().any(|m| m.name.as_ref() == gtext::VIEW.get()));
        let labels: Vec<_> = menus
            .iter()
            .flat_map(|menu| &menu.items)
            .filter_map(|item| {
                if let gpui::OwnedMenuItem::Action { name, .. } = item {
                    Some(name.as_str())
                } else {
                    None
                }
            })
            .collect();
        for expected in [
            gtext::SETTINGS_MENU.get(),
            gtext::QUIT.get(),
            gtext::NEW_WINDOW.get(),
            gtext::CLOSE_WINDOW.get(),
            // OWE-864: 보기 메뉴의 확대/축소 항목은 `ZOOM_*_ITEM` 라벨을 쓴다.
            gtext::ZOOM_IN_ITEM.get(),
            gtext::ZOOM_OUT_ITEM.get(),
            gtext::ZOOM_RESET_ITEM.get(),
        ] {
            assert!(labels.contains(&expected), "missing {expected}");
        }
        assert!(cx.is_action_available(&NewWindow));
        assert!(cx.is_action_available(&shell::Quit));
    });
}

/// OWE-864: 편집·보기·윈도우·도움말 메뉴와 ⌘M·⌃⌘F·⌘H·⇧⌘W 동작이 실제로 등록되어 있다.
#[gpui::test]
fn owe864_native_menus_cover_edit_view_window_help(cx: &mut gpui::TestAppContext) {
    use krill_app_core::i18n::catalog::general as gtext;
    cx.update(|cx| {
        init(cx);
        let menus = cx.get_menus().expect("menus must exist");
        for name in [
            gtext::EDIT.get(),
            gtext::VIEW.get(),
            gtext::WINDOW_MENU.get(),
            gtext::HELP.get(),
        ] {
            assert!(
                menus.iter().any(|m| m.name.as_ref() == name),
                "missing menu {name}"
            );
        }
        let labels: Vec<_> = menus
            .iter()
            .flat_map(|menu| &menu.items)
            .filter_map(|item| {
                if let gpui::OwnedMenuItem::Action { name, .. } = item {
                    Some(name.as_str())
                } else {
                    None
                }
            })
            .collect();
        for expected in [
            gtext::CLOSE_TAB.get(),
            gtext::CLOSE_PANE.get(),
            gtext::UNDO.get(),
            gtext::REDO.get(),
            gtext::CUT.get(),
            gtext::COPY_ITEM.get(),
            gtext::PASTE_ITEM.get(),
            gtext::SELECT_ALL_ITEM.get(),
            gtext::SIDEBAR_TOGGLE.get(),
            gtext::PANEL_TOGGLE.get(),
            gtext::ZOOM_IN_ITEM.get(),
            gtext::ZOOM_OUT_ITEM.get(),
            gtext::ZOOM_RESET_ITEM.get(),
            gtext::FULLSCREEN_TOGGLE.get(),
            gtext::MINIMIZE.get(),
            gtext::ZOOM_WINDOW.get(),
            gtext::BRING_ALL_FRONT.get(),
            gtext::SHORTCUTS_HELP.get(),
        ] {
            assert!(labels.contains(&expected), "missing {expected}");
        }
        for (label, action) in [
            (gtext::HIDE_APP.get(), &HideApp as &dyn gpui::Action),
            (gtext::HIDE_OTHERS.get(), &HideOthers),
            (gtext::SHOW_ALL.get(), &ShowAll),
        ] {
            assert_eq!(labels.contains(&label), cfg!(target_os = "macos"));
            assert_eq!(cx.is_action_available(action), cfg!(target_os = "macos"));
        }
        // 창이 없어도 액션은 전역에 등록되어 있고, 창 동작은 조용히 무시된다.
        for action in [
            &MinimizeWindow as &dyn gpui::Action,
            &ZoomWindow,
            &ToggleFullscreen,
            &BringAllToFront,
            &ShowShortcuts,
        ] {
            assert!(cx.is_action_available(action));
        }
        let bound = |action: &dyn gpui::Action| {
            cx.key_bindings()
                .borrow()
                .bindings_for_action(action)
                .flat_map(|b| {
                    b.keystrokes()
                        .iter()
                        .map(|k| k.inner().unparse())
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>()
        };
        if cfg!(target_os = "macos") {
            assert!(bound(&HideApp).contains(&"cmd-h".to_owned()));
            // `unparse`는 fn-ctrl-alt-cmd-shift- 순이라 `cmd-alt-h`는 `alt-cmd-h`가 된다.
            assert!(bound(&HideOthers).contains(&"alt-cmd-h".to_owned()));
            assert!(bound(&MinimizeWindow).contains(&"cmd-m".to_owned()));
            assert!(bound(&ToggleFullscreen).contains(&"ctrl-cmd-f".to_owned()));
        } else {
            assert!(bound(&HideApp).is_empty());
            assert!(bound(&HideOthers).is_empty());
            assert!(bound(&MinimizeWindow).contains(&"ctrl-shift-m".to_owned()));
            assert!(bound(&ToggleFullscreen).contains(&"f11".to_owned()));
        }
    });
}

#[gpui::test]
fn closing_last_window_then_reopening_restores_layout(cx: &mut gpui::TestAppContext) {
    let path = std::env::temp_dir().join(format!("owe-583-reopen-{}.bin", std::process::id()));
    let mut layout = krill_app_core::layout::Layout::default();
    layout.set_session(layout.active_tab().focused, krill_proto::SessionId(583));
    layout.save(&path).unwrap();
    cx.update(|cx| {
        init(cx);
        let window = open_shell(cx, Some(path.clone())).unwrap();
        reopen(cx, |_| panic!("existing shell should be activated"));
        assert_eq!(cx.windows().len(), 1);
        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(cx.windows().is_empty());
        reopen(cx, |cx| {
            open_shell(cx, Some(path.clone())).unwrap();
        });
        assert_eq!(cx.windows().len(), 1);
        // 창을 다시 열어도 저장된 세션 연결은 지워지지 않는다.
        assert_eq!(krill_app_core::layout::Layout::load(&path).unwrap(), layout);
    });
    // The restored shell installs its action tree after the background load.
    cx.run_until_parked();
    cx.update(|cx| {
        let window = cx.windows()[0];
        window
            .update(cx, |_, window, cx| {
                window.dispatch_action(Box::new(shell::NewTab), cx);
            })
            .unwrap();
    });
    cx.run_until_parked();
    // Normal close waits for the asynchronous durable save barrier.
    cx.update(|cx| {
        cx.windows()[0]
            .downcast::<shell::Shell>()
            .unwrap()
            .update(cx, shell::Shell::request_close)
            .unwrap();
    });
    cx.run_until_parked();
    cx.update(|cx| assert!(cx.windows().is_empty()));
    let restored = krill_app_core::layout::Layout::load(&path).unwrap();
    assert_eq!(restored.tabs().len(), 2);
    assert_eq!(restored.sessions(), [krill_proto::SessionId(583)]);
    std::fs::remove_file(path).unwrap();
}

#[gpui::test]
fn settings_only_does_not_prevent_reopening_shell(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        init(cx);
        cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| gpui::Empty))
            .unwrap();
        reopen(cx, |cx| {
            open_shell(cx, None).unwrap();
        });
        assert_eq!(cx.windows().len(), 2);
    });
}

#[gpui::test]
fn close_window_action_keeps_app_available_for_reopen(cx: &mut gpui::TestAppContext) {
    let window = cx.update(|cx| {
        init(cx);
        let window = open_shell(cx, None).unwrap();
        window
            .update(cx, |_, window, _| window.activate_window())
            .unwrap();
        window.into()
    });
    cx.run_until_parked();
    cx.dispatch_action(window, CloseWindow);
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(cx.windows().is_empty());
        assert!(cx.is_action_available(&NewWindow));
        reopen(cx, |cx| {
            open_shell(cx, None).unwrap();
        });
        assert_eq!(cx.windows().len(), 1);
    });
}

#[gpui::test]
fn secure_keyboard_toggle_preserves_app_and_file_menus(cx: &mut gpui::TestAppContext) {
    use krill_app_core::i18n::catalog::general as gtext;
    cx.update(|cx| {
        init(cx);
        let window = open_shell(cx, None).unwrap();
        window
            .update(cx, |s, window, cx| {
                s.on_toggle_secure_input(&shell::security::ToggleSecureInput, window, cx);
            })
            .unwrap();
        let menus = cx.get_menus().expect("menus must exist after toggle");
        assert!(menus.iter().any(|m| m.name.as_ref() == "Krill"));
        assert!(menus.iter().any(|m| m.name.as_ref() == gtext::FILE.get()));
        let items: Vec<_> = menus
            .iter()
            .flat_map(|menu| &menu.items)
            .filter_map(|item| {
                if let gpui::OwnedMenuItem::Action { name, checked, .. } = item {
                    Some((name.as_str(), *checked))
                } else {
                    None
                }
            })
            .collect();
        for expected in [
            (gtext::SETTINGS_MENU.get(), false),
            #[cfg(target_os = "macos")]
            (
                krill_app_core::security::text::SECURE_KEYBOARD_MENU.get(),
                true,
            ),
            (gtext::QUIT.get(), false),
            (gtext::NEW_WINDOW.get(), false),
            (gtext::NEW_TERMINAL.get(), false),
            (gtext::CLOSE_PANE.get(), false),
            (gtext::CLOSE_WINDOW.get(), false),
        ] {
            assert!(
                items.contains(&expected),
                "missing {expected:?} in {items:?}"
            );
        }
    });
}

#[gpui::test]
fn menu_notification_reopens_saved_shell_and_selects_requested_session(
    cx: &mut gpui::TestAppContext,
) {
    use krill_proto::SessionId;
    let path = std::env::temp_dir().join(format!("owe-452-reopen-{}.bin", std::process::id()));
    let mut layout = krill_app_core::layout::Layout::default();
    layout.set_session(layout.active_tab().focused, SessionId(4521));
    layout.new_tab();
    layout.set_session(layout.active_tab().focused, SessionId(4522));
    layout.activate(0);
    layout.save(&path).unwrap();
    cx.update(|cx| {
        init(cx);
        let window = open_shell(cx, Some(path.clone())).unwrap();
        window
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(cx.windows().is_empty());
        open_from_menu(Some(SessionId(4522)), cx, |cx| {
            open_shell(cx, Some(path.clone())).unwrap();
        });
        open_from_menu(None, cx, |_| {
            panic!("메뉴 클릭은 기존 창을 활성화해야 한다")
        });
        assert_eq!(cx.windows().len(), 1);
    });
    cx.run_until_parked();
    // 디바운스 저장은 백그라운드 작업자라 디스크 읽기 전 플러시한다.
    cx.update(|cx| {
        let shell_window = cx
            .windows()
            .into_iter()
            .find_map(|w| w.downcast::<shell::Shell>())
            .expect("shell window must exist");
        shell_window
            .update(cx, |shell, _, _| shell.flush_layout())
            .unwrap();
    });
    let selected = krill_app_core::layout::Layout::load(&path).unwrap();
    assert_eq!(
        selected.session(selected.active_tab().focused),
        Some(SessionId(4522))
    );
    assert_eq!(
        selected.tabs().len(),
        2,
        "기존 세션에 중복 탭을 만들지 않는다"
    );
    std::fs::remove_file(path).unwrap();
}

#[gpui::test]
fn language_switch_rebuilds_native_menus_and_keeps_the_security_check(
    cx: &mut gpui::TestAppContext,
) {
    use krill_app_core::i18n::{Language, catalog};
    let dir = std::env::temp_dir().join(format!("mk-menu-i18n-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    cx.update(|cx| {
        init(cx);
        krill_app_core::settings::init_at(Some(dir.clone()), cx);
        cx.set_global(MenuSecurity(true));
    });
    // Start with the opposite of the startup locale so every iteration triggers a real
    // `i18n::Locale` change and menu rebuild regardless of host OS language.
    let order = if krill_app_core::i18n::language() == Language::En {
        [Language::Ko, Language::En]
    } else {
        [Language::En, Language::Ko]
    };
    for language in order {
        cx.update(|cx| krill_app_core::settings::set_language(language, cx));
        cx.run_until_parked();
        cx.update(|cx| {
            let menus = cx.get_menus().unwrap();
            assert!(
                menus
                    .iter()
                    .any(|menu| menu.name.as_ref() == catalog::general::FILE.get())
            );
            let items: Vec<_> = menus.iter().flat_map(|menu| &menu.items).collect();
            let secure_checked = items.iter().any(|item| {
                matches!(item,
                    gpui::OwnedMenuItem::Action { name, checked: true, .. }
                    if name.as_str() == catalog::security::SECURE_KEYBOARD_MENU.get()
                )
            });
            assert_eq!(secure_checked, cfg!(target_os = "macos"));
            for key in [
                catalog::general::SETTINGS_MENU,
                catalog::general::QUIT,
                catalog::general::NEW_WINDOW,
            ] {
                assert!(items.iter().any(|item| matches!(item,
                    gpui::OwnedMenuItem::Action { name, .. } if name.as_str() == key.get()
                )));
            }
        });
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// OWE-859: `⌘N`은 `shell::NewWorktree` 하나에만, `⇧⌘N`은 `NewWindow` 하나에만 묶인다(메뉴 표기·단축키 탭과
/// 실제 동작이 같다). `NewWindow` 액션은 이미 열린 메인 `Shell` 창을 재사용해 레이아웃 저장 경로 유실을 막는다.
#[gpui::test]
fn cmd_n_belongs_to_new_worktree_and_new_window_reuses_persisted_shell(
    cx: &mut gpui::TestAppContext,
) {
    let path = std::env::temp_dir().join(format!("owe-859-layout-{}.bin", std::process::id()));
    std::fs::remove_file(&path).ok();
    cx.update(|cx| {
        init(cx);
        let actions_for = |key: &str, cx: &App| -> Vec<&'static str> {
            let typed = [gpui::Keystroke::parse(key).unwrap()];
            cx.all_bindings_for_input(&typed)
                .into_iter()
                .map(|b| b.action().name())
                .collect()
        };
        assert_eq!(
            actions_for(
                if cfg!(target_os = "macos") {
                    "cmd-n"
                } else {
                    "ctrl-shift-n"
                },
                cx
            ),
            ["shell::NewWorktree"]
        );
        assert_eq!(
            actions_for(
                if cfg!(target_os = "macos") {
                    "cmd-shift-n"
                } else {
                    "ctrl-alt-shift-n"
                },
                cx
            ),
            ["shell::NewWorktree"]
        );

        let first = open_shell(cx, Some(path.clone())).unwrap();
        let second = new_window(cx).unwrap();
        assert_eq!(
            first, second,
            "NewWindow reuses existing persisted Shell window"
        );
        assert_eq!(cx.windows().len(), 1);
        second
            .update(cx, |_, window, cx| {
                window.dispatch_action(Box::new(shell::NewTab), cx);
            })
            .unwrap();
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let shell_window = cx
            .windows()
            .into_iter()
            .find_map(|w| w.downcast::<shell::Shell>())
            .unwrap();
        shell_window
            .update(cx, |shell, _, _| shell.flush_layout())
            .unwrap();
    });
    let restored = krill_app_core::layout::Layout::load(&path).unwrap();
    assert_eq!(restored.tabs().len(), 2);
    std::fs::remove_file(path).ok();
}

/// OWE-842: 어느 화면과도 겹치지 않는 저장 위치는 저장 크기로 주 화면 가운데에 연다. 화면 안이면 그대로 둔다.
#[gpui::test]
fn saved_window_bounds_off_every_display_open_centered(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let display = cx.primary_display().unwrap().bounds();
        let inside = WindowBounds::Windowed(Bounds::new(
            gpui::point(px(100.), px(80.)),
            size(px(900.), px(600.)),
        ));
        assert_eq!(on_screen(inside, cx), inside);

        let off = WindowBounds::Maximized(Bounds::new(
            gpui::point(px(-90_000.), px(5_000.)),
            size(px(900.), px(600.)),
        ));
        let WindowBounds::Maximized(b) = on_screen(off, cx) else {
            panic!("window mode must be kept");
        };
        assert_eq!(b.size, size(px(900.), px(600.)));
        assert!(display.intersects(&b));

        // 저장 크기가 화면보다 크면 화면 크기로 줄인다.
        let huge = WindowBounds::Windowed(Bounds::new(
            gpui::point(px(-90_000.), px(0.)),
            size(px(9_000.), px(9_000.)),
        ));
        let b = on_screen(huge, cx).get_bounds();
        assert!(b.size.width <= display.size.width && b.size.height <= display.size.height);
    });
}

#[test]
fn saved_window_needs_a_reachable_title_bar_on_one_display() {
    let display = Bounds::new(gpui::point(px(0.), px(0.)), size(px(1200.), px(800.)));
    let at = |x, y| Bounds::new(gpui::point(px(x), px(y)), size(px(900.), px(600.)));
    assert!(!has_visible_title_area(at(1199., 50.), display));
    assert!(!has_visible_title_area(at(-899., 50.), display));
    assert!(!has_visible_title_area(at(50., -20.), display));
    assert!(!has_visible_title_area(at(50., 799.), display));
    assert!(has_visible_title_area(at(50., 50.), display));
    assert!(has_visible_title_area(at(960., 50.), display));
    let left_monitor = Bounds::new(gpui::point(px(-1200.), px(-100.)), display.size);
    assert!(has_visible_title_area(at(-1000., -50.), left_monitor));
}

#[gpui::test]
fn view_menu_show_mobile_button_tracks_state_toggle_and_language(cx: &mut gpui::TestAppContext) {
    use krill_app_core::i18n::{Language, catalog};
    let dir = std::env::temp_dir().join(format!("mk-menu-mobile-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    cx.update(|cx| {
        init(cx);
        krill_app_core::settings::init_at(Some(dir.clone()), cx);
    });
    cx.run_until_parked();

    let mobile_menu_checked = |cx: &App| -> Option<bool> {
        let menus = cx.get_menus()?;
        let view = menus
            .iter()
            .find(|menu| menu.name.as_ref() == catalog::general::VIEW.get())?;
        view.items.iter().find_map(|item| {
            if let gpui::OwnedMenuItem::Action { name, checked, .. } = item
                && name.as_str() == catalog::general::SHOW_MOBILE_BUTTON.get()
            {
                Some(*checked)
            } else {
                None
            }
        })
    };

    cx.update(|cx| {
        assert!(cx.is_action_available(&krill_app_core::settings::ToggleMobileButton));
        assert_eq!(mobile_menu_checked(cx), Some(true));
        cx.dispatch_action(&krill_app_core::settings::ToggleMobileButton);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(!krill_app_core::settings::current(cx).show_mobile_button);
        assert_eq!(mobile_menu_checked(cx), Some(false));
    });

    // 한·영 전환 시 라벨이 새 언어로 바뀌고 체크 상태(false)가 유지된다.
    for language in [Language::En, Language::Ko] {
        cx.update(|cx| krill_app_core::settings::set_language(language, cx));
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(mobile_menu_checked(cx), Some(false));
        });
    }

    // 다시 토글하면 true로 돌아오고 메뉴 체크도 복원된다.
    cx.update(|cx| cx.dispatch_action(&krill_app_core::settings::ToggleMobileButton));
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(krill_app_core::settings::current(cx).show_mobile_button);
        assert_eq!(mobile_menu_checked(cx), Some(true));
    });
    std::fs::remove_dir_all(dir).ok();
}

#[gpui::test]
fn close_window_and_cmd_w_close_standalone_settings_window(cx: &mut gpui::TestAppContext) {
    let dir = std::env::temp_dir().join(format!(
        "mk-settings-close-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    cx.update(|cx| {
        init(cx);
        krill_app_core::settings::init_at(Some(dir.clone()), cx);
        krill_app_core::settings::open_window_at_tab(
            krill_app_core::settings::AdminTab::Appearance,
            cx,
        );
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let win = cx
            .windows()
            .into_iter()
            .find_map(|w| w.downcast::<krill_app_core::settings::SettingsView>())
            .expect("standalone SettingsView window must be open");
        win.update(cx, |_, window, _| window.activate_window())
            .unwrap();
        cx.dispatch_action(&CloseWindow);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(
            cx.windows().is_empty(),
            "File -> Close Window must close an active standalone SettingsView window"
        );
        // Reopen standalone SettingsView and verify macOS cmd-w (CloseSettingsWindow) closes it.
        krill_app_core::settings::open_window_at_tab(
            krill_app_core::settings::AdminTab::Appearance,
            cx,
        );
    });
    cx.run_until_parked();
    let settings_window = cx.update(|cx| {
        cx.windows()
            .into_iter()
            .find_map(|w| w.downcast::<krill_app_core::settings::SettingsView>())
            .expect("standalone SettingsView window must reopen")
    });
    cx.update_window(settings_window.into(), |_, window, cx| {
        window.dispatch_action(Box::new(krill_app_core::settings::CloseSettingsWindow), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(
            cx.windows().is_empty(),
            "CloseSettingsWindow (cmd-w) must close standalone SettingsView window"
        );
    });
    std::fs::remove_dir_all(dir).ok();
}

#[gpui::test]
fn open_checks_and_pairing_queue_shell_reopen_when_no_shell_window_exists(
    cx: &mut gpui::TestAppContext,
) {
    let dir = std::env::temp_dir().join(format!(
        "mk-overlay-fallback-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    cx.update(|cx| {
        init(cx);
        krill_app_core::settings::init_at(Some(dir.clone()), cx);
        // Mark window-open as in-flight so fallback hosts queue the overlays without
        // invoking `new_window`/`connect_daemon` against a live host daemon in unit tests.
        cx.set_global(OpeningWindow {
            pending: true,
            ..OpeningWindow::default()
        });
        assert!(cx.windows().is_empty());
        let env = krill_app_core::onboarding::Env {
            shell: "/bin/sh".into(),
            krill: dir.join("krill"),
            state: dir.clone(),
            default_state: Some(dir.clone()),
            home: dir.clone(),
            state_overridden: true,
        };
        krill_app_core::onboarding::open_checks(&env, cx);
        krill_app_core::link_ui::open_pairing(cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let opening = cx.global_mut::<OpeningWindow>();
        let onboarding = opening.onboarding.take();
        let open_pairing = std::mem::take(&mut opening.open_pairing);
        opening.pending = false;
        assert!(
            onboarding.is_some(),
            "open_checks fallback must queue onboarding when no Shell window exists"
        );
        assert!(
            open_pairing,
            "open_pairing fallback must queue pairing when no Shell window exists"
        );
        let shell_win = open_shell(cx, None).expect("isolated test shell must open");
        deliver_pending_overlays(onboarding, open_pairing, cx);
        shell_win
            .update(cx, |shell, _, _| {
                assert!(
                    shell.has_open_settings(),
                    "deliver_pending_overlays must open Machines/Pairing settings in the reopened Shell"
                );
                assert!(
                    shell.has_onboarding_modal_or_pending(),
                    "deliver_pending_overlays must queue onboarding checks in the reopened Shell"
                );
            })
            .unwrap();
    });
    std::fs::remove_dir_all(dir).ok();
}

#[gpui::test]
fn toggle_fullscreen_action_defers_past_window_borrow_and_updates_active_window(
    cx: &mut gpui::TestAppContext,
) {
    cx.update(init);
    let win = cx.update(|cx| open_shell(cx, None).expect("isolated test shell must open"));
    cx.run_until_parked();
    let before = cx.update(|cx| {
        win.update(cx, |_, window, _| window.is_fullscreen())
            .unwrap()
    });
    assert!(!before);

    // Activate the window in TestPlatform, then dispatch ToggleFullscreen while `win` is borrowed
    // out of `cx.windows`. The global handler must defer `window.update` so it succeeds instead
    // of hitting `window not found`.
    cx.update(|cx| {
        win.update(cx, |_, window, cx| {
            window.activate_window();
            window.dispatch_action(Box::new(ToggleFullscreen), cx);
        })
        .unwrap();
    });
    cx.run_until_parked();

    let after = cx.update(|cx| {
        win.update(cx, |_, window, _| window.is_fullscreen())
            .unwrap()
    });
    assert!(
        after,
        "ToggleFullscreen action dispatched on active window must toggle fullscreen state"
    );
}
