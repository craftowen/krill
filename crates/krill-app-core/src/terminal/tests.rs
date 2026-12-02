use gpui::{TestAppContext, point};
use krill_proto::theme::DEFAULT;
use krill_term::grid::{Cell, Color, Flags};

use super::*;

/// 한글·truecolor 배경·굵게·커서가 섞인 화면.
fn sample(tag: char) -> Screen {
    let mut screen = Screen::blank(20, 3);
    screen.rows[0] = "$ ls"
        .chars()
        .map(|ch| Cell {
            ch,
            ..Cell::default()
        })
        .collect();
    screen.rows[1] = vec![
        Cell {
            ch: '한',
            bg: Color::Rgb(Rgb { r: 200, g: 0, b: 0 }),
            flags: Flags::WIDE | Flags::BOLD,
            ..Cell::default()
        },
        Cell {
            flags: Flags::SPACER,
            ..Cell::default()
        },
        Cell {
            ch: tag,
            fg: Color::Indexed(196),
            ..Cell::default()
        },
    ];
    // 밑줄(색 지정)·링크·취소선·흐림·숨김(OWE-481)
    screen.rows[2] = [
        Flags::UNDERLINE,
        Flags::LINK,
        Flags::STRIKEOUT,
        Flags::DIM,
        Flags::HIDDEN,
    ]
    .into_iter()
    .map(|flags| Cell {
        ch: 'z',
        underline: Color::Indexed(4),
        flags,
        ..Cell::default()
    })
    .collect();
    screen.cursor.line = 1;
    screen
}

#[gpui::test]
fn paints_and_sizes_to_grid(cx: &mut TestAppContext) {
    let (_, cx) = cx.add_window_view(|_, _| Terminal::new(Screen::blank(1, 1), DEFAULT));
    let screen = Rc::new(sample('x'));
    let (cell, ()) = cx.draw(point(px(0.), px(0.)), size(px(800.), px(600.)), |_, _| {
        TerminalElement::new(screen.clone(), DEFAULT)
    });
    // 기본 글꼴 13pt × 1.25줄 높이 = 16px(반올림).
    assert!(cell.width > px(0.) && cell.height == px(18.));
}

#[gpui::test]
fn latest_screen_wins_between_frames(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_, _| Terminal::new(Screen::blank(20, 3), DEFAULT));
    view.update(cx, |t, cx| {
        for tag in ['a', 'b', 'c'] {
            t.set_screen(sample(tag), cx);
        }
    });
    cx.run_until_parked();
    view.read_with(cx, |t, _| assert_eq!(t.screen().rows[1][2].ch, 'c'));
}

#[gpui::test]
fn link_hit_testing_excludes_padding_and_unsafe_schemes(_cx: &mut TestAppContext) {
    let painted: Painted = Rc::new(std::cell::Cell::new((
        Bounds::new(point(px(10.), px(20.)), size(px(40.), px(36.))),
        size(px(10.), px(18.)),
    )));
    let mut s = Screen::blank(4, 2);
    s.links[0].push(krill_proto::screen::Link {
        column: 1,
        cols: 2,
        uri: "https://example.com/".into(),
    });
    assert_eq!(
        link_target(&s, &painted, point(px(25.), px(25.))),
        Some("https://example.com/")
    );
    assert_eq!(link_target(&s, &painted, point(px(9.), px(25.))), None);
    assert_eq!(cell_at(&painted, &s, point(px(50.), px(25.))), None);
    assert_eq!(cell_at(&painted, &s, point(px(25.), px(56.))), None);
    s.links[0][0].uri = "javascript:alert(1)".into();
    assert_eq!(link_target(&s, &painted, point(px(25.), px(25.))), None);
    s.links[0][0].uri = "file:///tmp/evil.command".into();
    assert_eq!(link_target(&s, &painted, point(px(25.), px(25.))), None);
    // MK-076: 양방향(bidi) 재정의 문자가 섞인 스푸핑 URL도 거부한다.
    s.links[0][0].uri = "https://example.com/\u{202e}gpj.exe".into();
    assert_eq!(link_target(&s, &painted, point(px(25.), px(25.))), None);
    assert_eq!(
        osc_link_highlight(&s, &painted, point(px(25.), px(25.))),
        None
    );
    // Unparseable OSC 8 http(s) URL (such as over-captured trailing delimiter + Hangul) is rejected.
    s.links[0][0].uri = "http://127.0.0.1:8787)하면".into();
    assert_eq!(link_target(&s, &painted, point(px(25.), px(25.))), None);
    assert_eq!(
        osc_link_highlight(&s, &painted, point(px(25.), px(25.))),
        None
    );
    // Valid mailto: and http(s):// links remain accepted.
    s.links[0][0].uri = "mailto:user@example.com".into();
    assert_eq!(
        link_target(&s, &painted, point(px(25.), px(25.))),
        Some("mailto:user@example.com")
    );
    // cursor:// and vscode:// OSC 8 links are accepted while empty/dot hosts are rejected.
    s.links[0][0].uri = "cursor://vscode-remote/ssh-remote+dev/home/app".into();
    assert_eq!(
        link_target(&s, &painted, point(px(25.), px(25.))),
        Some("cursor://vscode-remote/ssh-remote+dev/home/app")
    );
    s.links[0][0].uri = "vscode://vscode-remote/wsl+Ubuntu/workspace".into();
    assert_eq!(
        link_target(&s, &painted, point(px(25.), px(25.))),
        Some("vscode://vscode-remote/wsl+Ubuntu/workspace")
    );
    s.links[0][0].uri = "cursor://...".into();
    assert_eq!(link_target(&s, &painted, point(px(25.), px(25.))), None);
    s.links[0][0].uri = "mailto:user@example.com".into();
    assert_eq!(
        osc_link_highlight(&s, &painted, point(px(25.), px(25.))),
        Some(Highlight {
            line: 0,
            column: 1,
            cols: 2,
        })
    );
}

#[test]
fn plaintext_url_and_osc8_highlight_hit_testing() {
    let painted: Painted = Rc::new(std::cell::Cell::new((
        Bounds::new(point(px(0.), px(0.)), size(px(300.), px(36.))),
        size(px(10.), px(18.)),
    )));
    let mut s = Screen::blank(30, 2);
    s.rows[0] = "go https://example.com/a now"
        .chars()
        .map(|ch| Cell {
            ch,
            ..Cell::default()
        })
        .collect();
    assert_eq!(
        url_link_target(&s, &painted, point(px(55.), px(5.))),
        Some((
            Highlight {
                line: 0,
                column: 3,
                cols: 21,
            },
            "https://example.com/a".to_owned(),
        ))
    );
    assert_eq!(url_link_target(&s, &painted, point(px(15.), px(5.))), None);

    // OSC 8 링크가 있는 칸은 OSC 8이 우선한다.
    s.links[1].push(krill_proto::screen::Link {
        column: 2,
        cols: 4,
        uri: "https://osc8.example/".into(),
    });
    assert_eq!(
        osc_link_highlight(&s, &painted, point(px(35.), px(25.))),
        Some(Highlight {
            line: 1,
            column: 2,
            cols: 4,
        })
    );
}

#[test]
fn file_links_only_produce_local_reveal_paths() {
    let painted: Painted = Rc::new(std::cell::Cell::new((
        Bounds::new(point(px(0.), px(0.)), size(px(40.), px(18.))),
        size(px(10.), px(18.)),
    )));
    let mut screen = Screen::blank(4, 1);
    screen.links[0].push(krill_proto::screen::Link {
        column: 0,
        cols: 4,
        uri: String::new(),
    });
    #[cfg(windows)]
    for uri in [
        "file:///C:/Users/test%20app.txt",
        "file://localhost/C:/Users/test%20app.txt",
    ] {
        screen.links[0][0].uri = uri.into();
        assert_eq!(link_target(&screen, &painted, point(px(5.), px(5.))), None);
        assert_eq!(
            file_link_target(&screen, &painted, point(px(5.), px(5.))),
            Some(std::path::PathBuf::from(r"C:\Users\test app.txt"))
        );
    }
    #[cfg(unix)]
    for uri in [
        "file:///tmp/test%20app.command",
        "file://localhost/tmp/test%20app.command",
    ] {
        screen.links[0][0].uri = uri.into();
        assert_eq!(link_target(&screen, &painted, point(px(5.), px(5.))), None);
        assert_eq!(
            file_link_target(&screen, &painted, point(px(5.), px(5.))),
            Some(std::path::PathBuf::from("/tmp/test app.command"))
        );
    }
    for uri in [
        "file://evil.example/tmp/app",
        "https://example.com/app",
        "file:///tmp/%00app",
        "file:///tmp/%E2%80%AEapp",
    ] {
        screen.links[0][0].uri = uri.into();
        assert_eq!(
            file_link_target(&screen, &painted, point(px(5.), px(5.))),
            None,
            "{uri}"
        );
    }
}

/// MK-058: 이모지·ZWJ·VS16 행을 그린다(겹침 없이 한 요소로 배치되는지만 본다, 픽셀 판정은 사람 확인).
#[gpui::test]
fn paints_emoji_zwj_vs16_rows(cx: &mut TestAppContext) {
    use krill_term::grid::plan_row;
    let mut screen = Screen::blank(20, 3);
    // 👨‍👩‍👧‍👦(엔진 8칸) + 글자: 한 묶음으로 왼쪽 2칸에 그린다.
    let mut family: Vec<Cell> = Vec::new();
    for (ch, zw) in [
        ('👨', vec!['\u{200D}']),
        ('👩', vec!['\u{200D}']),
        ('👧', vec!['\u{200D}']),
        ('👦', vec![]),
    ] {
        family.push(Cell {
            ch,
            zerowidth: zw,
            flags: Flags::WIDE,
            ..Cell::default()
        });
        family.push(Cell {
            flags: Flags::SPACER,
            ..Cell::default()
        });
    }
    family.push(Cell {
        ch: 'x',
        ..Cell::default()
    });
    screen.rows[0] = family;
    let plan = plan_row(&screen.rows[0], &DEFAULT);
    assert_eq!(plan.segments.len(), 2);
    assert_eq!((plan.segments[0].wide, plan.segments[0].column), (true, 0));
    // ❤️(엔진 1칸) + 빈칸: 넘쳐 그린다.
    screen.rows[1] = vec![
        Cell {
            ch: '❤',
            zerowidth: vec!['\u{FE0F}'],
            ..Cell::default()
        },
        Cell::default(),
    ];
    let plan = plan_row(&screen.rows[1], &DEFAULT);
    assert_eq!(plan.segments.len(), 1);
    assert!(plan.segments[0].overflow);
    let screen = Rc::new(screen);
    let (_, cx) = cx.add_window_view(|_, _| Terminal::new(Screen::blank(1, 1), DEFAULT));
    let (cell, ()) = cx.draw(point(px(0.), px(0.)), size(px(800.), px(600.)), |_, _| {
        TerminalElement::new(screen.clone(), DEFAULT)
    });
    assert!(cell.width > px(0.) && cell.height == px(18.));
}

#[test]
fn grid_floors_and_never_reaches_zero() {
    let cell = size(px(8.), px(16.));
    assert_eq!(grid(size(px(803.), px(479.)), cell), (100, 29));
    assert_eq!(grid(size(px(3.), px(0.)), cell), (1, 1));
    assert_eq!(
        grid(size(px(100.), px(100.)), size(px(0.), px(f32::NAN))),
        (1, 1)
    );
}

#[gpui::test]
fn terminal_cell_size_scales_with_window_zoom(cx: &mut TestAppContext) {
    // 설정 전(기본값)은 Menlo(OWE-658).
    cx.update(|cx| {
        assert_eq!(
            crate::settings::terminal_font_family(cx),
            crate::ui::FONT_MONO
        );
    });
    let (_, cx) = cx.add_window_view(|_, _| Terminal::new(Screen::blank(1, 1), DEFAULT));
    let base = cx.update(|window, cx| cell_size(window, cx));
    cx.update(|window, _| window.set_rem_size(px(32.)));
    let zoomed = cx.update(|window, cx| cell_size(window, cx));
    assert!(
        zoomed.height > base.height && zoomed.width > base.width,
        "base={base:?} zoomed={zoomed:?}"
    );
    // 14pt × 2배 줌 = 28px; NoopTextSystem ascent(1.025) + |descent|(0.275) = 1.3 → 36.4 → 36px.
    assert_eq!(zoomed.height, px(36.));
}

/// OWE-615 원인 3: preedit 묶음은 확정 셀과 같은 칸 단위로 나뉜다(2칸 글자는 2칸 강제 폭).
#[test]
fn preedit_groups_split_by_cell_for_forced_width() {
    let at = CellPoint { line: 0, column: 2 };
    let p = Preedit {
        origin: at,
        text: "한ㄱ".into(),
        columns: 4,
        selected: None,
    };
    assert_eq!(
        p.groups(),
        vec![(0, "한".to_owned(), 2), (2, "ㄱ".to_owned(), 2)]
    );
    // NFD 자모(U+1112 U+1161 U+11AB): 폭 0 글자는 앞 칸에 붙는다.
    let p = Preedit {
        origin: at,
        text: "\u{1112}\u{1161}\u{11ab}a".into(),
        columns: 3,
        selected: None,
    };
    assert_eq!(
        p.groups(),
        vec![
            (0, "\u{1112}\u{1161}\u{11ab}".to_owned(), 2),
            (2, "a".to_owned(), 1)
        ]
    );
}

#[test]
fn preedit_tracks_multiclause_caret_and_scrolls_long_cjk_in_narrow_panes() {
    let at = CellPoint { line: 0, column: 0 };
    // Japanese multi-clause conversion: active clause at columns 0..4, inactive 4..10.
    let p = Preedit {
        origin: at,
        text: "日本語テスト".into(),
        columns: 12,
        selected: Some(0..4),
    };
    assert_eq!(p.caret_offset(), 4);
    assert_eq!(p.visible_scroll_columns(20), 0);

    // Mid-preedit editing caret at column 6 inside a 20-col preedit in a 10-col split pane.
    let mid = Preedit {
        origin: at,
        text: "あいうえおかきくけこ".into(),
        columns: 20,
        selected: Some(6..6),
    };
    assert_eq!(mid.caret_offset(), 6);
    assert_eq!(mid.visible_scroll_columns(10), 0);

    // Tail typing in a 10-col split pane scrolls horizontally so the active tail remains visible.
    let tail = Preedit {
        origin: at,
        text: "あいうえおかきくけこ".into(),
        columns: 20,
        selected: None,
    };
    assert_eq!(tail.caret_offset(), 20);
    assert_eq!(tail.visible_scroll_columns(10), 10);
}

/// OWE-655: 배경 알파는 배경 quad에만 곱하고 글자색은 그대로 둔다.
#[test]
fn terminal_background_alpha_applies_only_to_background() {
    let mut element = TerminalElement::new(Screen::blank(1, 1).into(), DEFAULT);
    assert!((element.opacity - 1.).abs() < f32::EPSILON);
    element.opacity = 0.5;
    let dimmed = element.background();
    let opaque = hsla(DEFAULT.background);
    assert!((dimmed.a - opaque.a * 0.5).abs() < 1e-6);
    assert!((dimmed.h - opaque.h).abs() < 1e-6);
    assert!((dimmed.s - opaque.s).abs() < 1e-6);
}

/// OWE-655: 설정 글꼴 크기 → 칸 크기 → PTY 그리드까지 이어진다.
#[gpui::test]
fn terminal_font_size_setting_flows_to_cell_and_pty_grid(cx: &mut TestAppContext) {
    let d = std::env::temp_dir().join(format!("mk-terminal-font-{}", std::process::id()));
    std::fs::remove_dir_all(&d).ok();
    std::fs::create_dir_all(&d).unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::settings::init_at(Some(d.clone()), cx);
    });
    let mut cells = Vec::new();
    for pt in [10u8, 13, 24] {
        std::fs::write(
            d.join("settings.toml"),
            format!("terminal_font_size = {pt}\n"),
        )
        .unwrap();
        cx.update(crate::settings::reload);
        let (_, vcx) = cx.add_window_view(|_, _| Terminal::new(Screen::blank(1, 1), DEFAULT));
        cells.push(vcx.update(|window, cx| cell_size(window, cx)));
    }
    let (small, medium, large) = (cells[0], cells[1], cells[2]);
    assert!(small.height < medium.height && medium.height < large.height);
    assert!(small.width < large.width);
    // 같은 면적에 작은 칸이 더 많은 열·행을 만든다(PTY 리사이즈 방향).
    let area = size(px(800.), px(600.));
    let (small_cols, small_rows) = grid(area, small);
    let (large_cols, large_rows) = grid(area, large);
    assert!(small_cols > large_cols && small_rows > large_rows);
    std::fs::remove_dir_all(&d).ok();
}

/// OWE-658: 프로그램이 커서를 지정하지 않았을 때만 설정 기본 커서를 쓴다.
#[test]
fn effective_cursor_uses_setting_only_when_program_is_silent() {
    use krill_proto::screen::{CursorShape, CursorStyle};
    let setting = CursorStyle {
        shape: CursorShape::Bar,
        blink: true,
    };
    assert_eq!(
        effective_cursor(CursorStyle::default(), false, setting),
        setting
    );
    assert_eq!(
        effective_cursor(CursorStyle::default(), true, setting),
        CursorStyle::default()
    );
    let program = CursorStyle {
        shape: CursorShape::Underline,
        blink: false,
    };
    assert_eq!(effective_cursor(program, true, setting), program);
    assert_eq!(effective_cursor(program, false, setting), program);
    // 설정도 기본값이면 지금과 같은 깜박이지 않는 블록.
    assert_eq!(
        effective_cursor(CursorStyle::default(), false, CursorStyle::default()),
        CursorStyle::default()
    );
}

#[test]
fn url_at_and_sanitize_strip_delimiter_cjk_suffix_and_percent_encode_utf8() {
    use super::path_link::{UrlLink, sanitize_external_url, url_at};
    use krill_proto::screen::Cell;

    let row = |s: &str| -> Vec<Cell> {
        s.chars()
            .map(|ch| Cell {
                ch,
                ..Cell::default()
            })
            .collect()
    };

    assert_eq!(
        url_at(&row("(http://127.0.0.1:8787/)하면"), 5),
        Some(UrlLink {
            column: 1,
            cols: 22,
            uri: "http://127.0.0.1:8787/".into(),
        })
    );
    assert_eq!(
        url_at(&row("(http://127.0.0.1:8787/?a=1)를"), 5),
        Some(UrlLink {
            column: 1,
            cols: 26,
            uri: "http://127.0.0.1:8787/?a=1".into(),
        })
    );
    assert_eq!(
        url_at(&row("(http://127.0.0.1:8787/).하면"), 5),
        Some(UrlLink {
            column: 1,
            cols: 22,
            uri: "http://127.0.0.1:8787/".into(),
        })
    );
    assert_eq!(
        url_at(&row("http://localhost:3000/문서"), 5).map(|l| l.uri),
        Some("http://localhost:3000/문서".into())
    );

    assert_eq!(
        sanitize_external_url("http://127.0.0.1:8787/)하면").as_deref(),
        Some("http://127.0.0.1:8787/")
    );
    assert_eq!(
        sanitize_external_url("http://127.0.0.1:8787)하면").as_deref(),
        Some("http://127.0.0.1:8787")
    );
    assert_eq!(
        sanitize_external_url("http://localhost:3000/문서").as_deref(),
        Some("http://localhost:3000/%EB%AC%B8%EC%84%9C")
    );
    assert_eq!(
        sanitize_external_url("http://localhost:3000").as_deref(),
        Some("http://localhost:3000")
    );
    assert_eq!(
        sanitize_external_url("http://127.0.0.1:8787/?q={a}|b^c").as_deref(),
        Some("http://127.0.0.1:8787/?q=%7Ba%7D%7Cb%5Ec")
    );
    assert_eq!(
        sanitize_external_url("http://127.0.0.1:8787/a\"b<c>").as_deref(),
        Some("http://127.0.0.1:8787/a%22b%3Cc%3E")
    );
    assert_eq!(sanitize_external_url("javascript:alert(1)"), None);
}

#[test]
fn compute_cell_metrics_applies_tight_font_metrics_clamping_and_glyph_centering() {
    // Tight font metrics: ascent 13.0 + |descent -3.3| = 16.3 -> 16px at 1.0x
    let base = compute_cell_metrics(px(14.), px(8.4), px(13.0), px(-3.3), 1.0, 1.0);
    assert_eq!(base.size.height, px(16.));
    assert!((f32::from(base.size.width) - 8.4).abs() < 1e-4);
    assert!((f32::from(base.glyph_x)).abs() < 1e-4);

    // Wider cells center glyphs positively; narrower cells shift glyphs negatively.
    let wide = compute_cell_metrics(px(14.), px(8.0), px(13.0), px(-3.0), 1.25, 1.5);
    assert_eq!(wide.size.height, px(20.));
    assert_eq!(wide.size.width, px(12.));
    assert_eq!(wide.glyph_x, px(2.));

    let narrow = compute_cell_metrics(px(14.), px(10.0), px(13.0), px(-3.0), 0.8, 0.8);
    assert_eq!(narrow.size.height, px(13.));
    assert_eq!(narrow.size.width, px(8.));
    assert_eq!(narrow.glyph_x, px(-1.));

    // Out-of-range and NaN multipliers clamp cleanly to documented bounds / defaults.
    let clamped_hi = compute_cell_metrics(px(14.), px(10.0), px(10.0), px(2.0), 9.0, 9.0);
    assert_eq!(clamped_hi.size.height, px(24.));
    assert_eq!(clamped_hi.size.width, px(20.));
    let clamped_lo = compute_cell_metrics(px(14.), px(10.0), px(10.0), px(2.0), 0.1, 0.1);
    assert_eq!(clamped_lo.size.height, px(10.));
    assert_eq!(clamped_lo.size.width, px(8.));
    let nan = compute_cell_metrics(px(14.), px(10.0), px(10.0), px(2.0), f32::NAN, f32::NAN);
    assert_eq!(nan.size.height, px(12.));
    assert_eq!(nan.size.width, px(10.));
    assert_eq!(nan.glyph_x, px(0.));
}

#[test]
fn term_font_applies_configured_weights_and_opt_in_ligatures() {
    let family = SharedString::new_static("Menlo");
    let default_cfg = TerminalFontConfig {
        weight: 400,
        bold_weight: 700,
        ligatures: false,
    };
    let normal = term_font(&family, false, false, default_cfg);
    assert_eq!(normal.weight, FontWeight(400.0));
    assert_eq!(normal.features.is_calt_enabled(), Some(false));
    let bold = term_font(&family, true, false, default_cfg);
    assert_eq!(bold.weight, FontWeight(700.0));

    let custom_cfg = TerminalFontConfig {
        weight: 300,
        bold_weight: 800,
        ligatures: true,
    };
    let custom_normal = term_font(&family, false, false, custom_cfg);
    assert_eq!(custom_normal.weight, FontWeight(300.0));
    assert_eq!(custom_normal.features.is_calt_enabled(), Some(true));
    assert!(
        custom_normal
            .features
            .tag_value_list()
            .contains(&("liga".to_owned(), 1))
    );
    let custom_bold = term_font(&family, true, true, custom_cfg);
    assert_eq!(custom_bold.weight, FontWeight(800.0));
    assert_eq!(custom_bold.style, FontStyle::Italic);
}

#[gpui::test]
fn ligatures_split_shaping_at_cursor_and_selection_and_invalidate_shape_cache(
    cx: &mut TestAppContext,
) {
    let dir = std::env::temp_dir().join(format!("mk-terminal-lig-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::settings::init_at(Some(dir.clone()), cx);
    });
    let mut screen = Screen::blank(10, 1);
    screen.rows[0] = "a->b!==c  "
        .chars()
        .map(|ch| Cell {
            ch,
            ..Cell::default()
        })
        .collect();
    screen.cursor.line = 0;
    screen.cursor.column = 1; // '-' inside "->"
    screen.cursor.visible = true;
    let screen = Rc::new(screen);
    let (_, vcx) = cx.add_window_view(|_, _| Terminal::new(Screen::blank(1, 1), DEFAULT));

    SHAPE_CACHE.with(|cache| {
        *cache.borrow_mut() = ShapeCache::default();
    });

    // With ligatures off (default), row shapes as 1 contiguous segment.
    vcx.draw(point(px(0.), px(0.)), size(px(400.), px(100.)), |_, _| {
        TerminalElement::new(screen.clone(), DEFAULT)
    });
    let (misses_off, styles_off) = SHAPE_CACHE.with(|c| {
        let c = c.borrow();
        (c.misses, c.styles.len())
    });
    assert_eq!((misses_off, styles_off), (1, 1));

    // Enable ligatures + adjust weight: style cache registers a new style, and cursor at col 1
    // + selection at col 4..6 splits "a->b!==c" into 5 pieces ("a", "-", ">b", "!=", "=c").
    std::fs::write(
        dir.join("settings.toml"),
        "terminal_font_ligatures = true\nterminal_font_weight = 500\nterminal_line_height = 1.2\nterminal_cell_width = 1.1\n",
    )
    .unwrap();
    vcx.update(|_, cx| crate::settings::reload(cx));
    vcx.run_until_parked();
    let mut selection = Selection::new(krill_term::select::Point { line: 0, column: 4 });
    selection.head = krill_term::select::Point { line: 0, column: 5 };
    vcx.draw(point(px(0.), px(0.)), size(px(400.), px(100.)), |_, _| {
        let mut el = TerminalElement::new(screen.clone(), DEFAULT);
        el.selection = Some(selection);
        el
    });
    let (misses_on, styles_on) = SHAPE_CACHE.with(|c| {
        let c = c.borrow();
        (c.misses, c.styles.len())
    });
    assert_eq!(styles_on, 2);
    assert_eq!(misses_on, 1 + 5);
    std::fs::remove_dir_all(&dir).ok();
}

#[gpui::test]
fn preedit_scroll_aligns_wide_cjk_boundaries_and_paint_skips_out_of_bounds_origin(
    cx: &mut TestAppContext,
) {
    let at = CellPoint { line: 0, column: 0 };
    // Narrow 2-col pane with caret between two 2-col CJK chars: must snap to col 2 (not 1),
    // otherwise both chars are skipped and nothing paints.
    let narrow_caret = Preedit {
        origin: at,
        text: "あい".into(),
        columns: 4,
        selected: Some(2..2),
    };
    assert_eq!(narrow_caret.visible_scroll_columns(2), 2);

    // 4-col pane with 3 CJK chars and caret at col 4: snaps to 2 so both 'い' and 'う' fit.
    let four_col = Preedit {
        origin: at,
        text: "あいう".into(),
        columns: 6,
        selected: Some(4..4),
    };
    assert_eq!(four_col.visible_scroll_columns(4), 2);

    // Odd 5-col pane with 4 CJK chars at tail: snaps to 4 (not 3), avoiding a dead blank col 0.
    let odd_tail = Preedit {
        origin: at,
        text: "あいうえ".into(),
        columns: 8,
        selected: None,
    };
    assert_eq!(odd_tail.visible_scroll_columns(5), 4);

    // Active 2-col conversion clause starting at col 1 in a 2-col pane stays visible (snaps to 1).
    let active_clause = Preedit {
        origin: at,
        text: "aあいう".into(),
        columns: 7,
        selected: Some(1..3),
    };
    assert_eq!(active_clause.visible_scroll_columns(2), 1);

    // Painting with an out-of-bounds preedit/pending origin (e.g. after vertical shrink)
    // or a 0x0 screen must not panic or draw outside the grid.
    let (_, vcx) = cx.add_window_view(|_, _| Terminal::new(Screen::blank(1, 1), DEFAULT));
    let small = Rc::new(Screen::blank(4, 2));
    vcx.draw(point(px(0.), px(0.)), size(px(200.), px(100.)), |_, _| {
        let mut el = TerminalElement::new(small.clone(), DEFAULT);
        el.preedit = Some(Preedit {
            origin: CellPoint {
                line: 10,
                column: 0,
            },
            text: "한글".into(),
            columns: 4,
            selected: None,
        });
        el
    });
    let empty = Rc::new(Screen::blank(0, 0));
    vcx.draw(point(px(0.), px(0.)), size(px(200.), px(100.)), |_, _| {
        let mut el = TerminalElement::new(empty.clone(), DEFAULT);
        el.pending = Some(Preedit {
            origin: CellPoint { line: 0, column: 0 },
            text: "a".into(),
            columns: 1,
            selected: None,
        });
        el
    });
}

#[test]
fn osc8_links_reject_empty_mailto_and_accept_uppercase_schemes() {
    let painted: Painted = Rc::new(std::cell::Cell::new((
        Bounds::new(point(px(0.), px(0.)), size(px(40.), px(18.))),
        size(px(10.), px(18.)),
    )));
    let mut screen = Screen::blank(4, 1);
    screen.links[0].push(krill_proto::screen::Link {
        column: 0,
        cols: 4,
        uri: String::new(),
    });

    for empty_mailto in ["mailto:", "mailto:   ", "MAILTO:"] {
        screen.links[0][0].uri = empty_mailto.into();
        assert_eq!(
            link_target(&screen, &painted, point(px(5.), px(5.))),
            None,
            "{empty_mailto}"
        );
        assert_eq!(
            osc_link_highlight(&screen, &painted, point(px(5.), px(5.))),
            None,
            "{empty_mailto}"
        );
    }

    for upper in [
        "HTTPS://example.com/path",
        "HTTP://localhost:3000/",
        "CURSOR://vscode-remote/ssh-remote+dev/app",
        "VSCODE://file/tmp/a.rs",
        "MAILTO:user@example.com",
    ] {
        screen.links[0][0].uri = upper.into();
        assert_eq!(
            link_target(&screen, &painted, point(px(5.), px(5.))),
            Some(upper),
            "{upper}"
        );
    }

    #[cfg(unix)]
    {
        screen.links[0][0].uri = "FILE:///tmp/test%20file.txt".into();
        assert_eq!(
            file_link_target(&screen, &painted, point(px(5.), px(5.))),
            Some(std::path::PathBuf::from("/tmp/test file.txt"))
        );
    }
    #[cfg(windows)]
    {
        screen.links[0][0].uri = "FILE:///C:/Users/test%20file.txt".into();
        assert_eq!(
            file_link_target(&screen, &painted, point(px(5.), px(5.))),
            Some(std::path::PathBuf::from(r"C:\Users\test file.txt"))
        );
    }
}
