use krill_proto::theme::DEFAULT;

use super::*;

const RED: Rgb = Rgb { r: 255, g: 0, b: 0 };
const BLUE: Rgb = Rgb { r: 0, g: 0, b: 255 };

fn cell(ch: char) -> Cell {
    Cell {
        ch,
        ..Cell::default()
    }
}

fn styled(ch: char, fg: Color, bg: Color, flags: Flags) -> Cell {
    Cell {
        ch,
        zerowidth: Vec::new(),
        fg,
        bg,
        underline: Color::Default,
        flags,
    }
}

/// 2칸 글자 + 자리 칸.
fn wide(ch: char) -> [Cell; 2] {
    [
        styled(ch, Color::Default, Color::Default, Flags::WIDE),
        styled(' ', Color::Default, Color::Default, Flags::SPACER),
    ]
}

fn row(s: &str) -> Vec<Cell> {
    s.chars().map(cell).collect()
}

#[test]
fn plain_row_is_one_segment_one_run() {
    let plan = plan_row(&row("ls -la  x"), &DEFAULT);
    assert!(plan.bg.is_empty());
    assert_eq!(plan.segments.len(), 1);
    let s = &plan.segments[0];
    assert_eq!((s.column, s.wide, s.text.as_str()), (0, false, "ls -la  x"));
    assert_eq!(
        s.runs,
        [Run {
            len: 9,
            bold: false,
            italic: false
        }]
    );
}

#[test]
fn color_does_not_split_shaping_runs() {
    // truecolor: 칸마다 전경색이 달라도 셰이핑 run은 하나, 색은 칸마다 따로(MK-013 결정 1).
    let cells: Vec<Cell> = (0u8..4)
        .map(|i| {
            styled(
                'a',
                Color::Rgb(Rgb {
                    r: 200 + i,
                    g: 180,
                    b: 160,
                }),
                Color::Default,
                Flags::default(),
            )
        })
        .collect();
    let plan = plan_row(&cells, &DEFAULT);
    let s = &plan.segments[0];
    assert_eq!(s.runs.len(), 1);
    assert_eq!(s.colors.len(), 4);
    assert_eq!(
        s.color_at(2),
        Some(Rgb {
            r: 202,
            g: 180,
            b: 160
        })
    );
}

#[test]
fn bold_and_italic_split_runs_not_segments() {
    let cells = [
        cell('a'),
        styled('b', Color::Default, Color::Default, Flags::BOLD),
        styled(
            'c',
            Color::Default,
            Color::Default,
            Flags::BOLD | Flags::ITALIC,
        ),
        cell('d'),
    ];
    let plan = plan_row(&cells, &DEFAULT);
    assert_eq!(plan.segments.len(), 1);
    let flags: Vec<_> = plan.segments[0]
        .runs
        .iter()
        .map(|r| (r.len, r.bold, r.italic))
        .collect();
    assert_eq!(
        flags,
        [
            (1, false, false),
            (1, true, false),
            (1, true, true),
            (1, false, false)
        ]
    );
}

#[test]
fn background_spans_merge_same_color_neighbors() {
    let red = Color::Rgb(RED);
    let cells = [
        styled('a', Color::Default, red, Flags::default()),
        styled('b', Color::Default, red, Flags::default()),
        cell('c'),
        styled('d', Color::Default, red, Flags::default()),
        styled('e', Color::Default, Color::Rgb(BLUE), Flags::default()),
        styled('f', Color::Default, Color::Rgb(BLUE), Flags::default()),
    ];
    let plan = plan_row(&cells, &DEFAULT);
    assert_eq!(
        plan.bg,
        [
            Span {
                column: 0,
                cols: 2,
                color: RED
            },
            Span {
                column: 3,
                cols: 1,
                color: RED
            },
            Span {
                column: 4,
                cols: 2,
                color: BLUE
            },
        ]
    );
    // 배경색은 셰이핑을 나누지 않는다.
    assert_eq!(plan.segments.len(), 1);
}

#[test]
fn wide_chars_get_own_segment_and_two_column_background() {
    // "a한글b": 1칸 / 2칸 묶음(한글) / 1칸
    let mut cells = vec![cell('a')];
    cells.extend(wide('한'));
    cells.extend(wide('글'));
    cells.push(cell('b'));
    cells[1].bg = Color::Rgb(RED);
    cells[3].bg = Color::Rgb(RED);
    let plan = plan_row(&cells, &DEFAULT);
    let segs: Vec<_> = plan
        .segments
        .iter()
        .map(|s| (s.column, s.wide, s.text.as_str()))
        .collect();
    assert_eq!(segs, [(0, false, "a"), (1, true, "한글"), (5, false, "b")]);
    assert_eq!(
        plan.bg,
        [Span {
            column: 1,
            cols: 4,
            color: RED
        }]
    );
    // 2칸 묶음의 칸별 색 위치는 바이트 기준(한글은 3바이트)
    let expected_fg = ensure_contrast(DEFAULT.foreground, RED, DARK_BG_MIN_CONTRAST);
    assert_eq!(
        plan.segments[1].colors,
        [(0, expected_fg), (3, expected_fg)]
    );
}

#[test]
fn zerowidth_cell_is_shaped_alone() {
    let mut e = cell('e');
    e.zerowidth.push('\u{301}');
    let cells = [cell('a'), e, cell('b')];
    let plan = plan_row(&cells, &DEFAULT);
    let texts: Vec<_> = plan.segments.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(texts, ["a", "e\u{301}", "b"]);
}

#[test]
fn inverse_swaps_and_default_background_is_skipped() {
    let cells = [
        styled('a', Color::Default, Color::Default, Flags::INVERSE),
        cell(' '),
    ];
    let plan = plan_row(&cells, &DEFAULT);
    assert_eq!(
        plan.bg,
        [Span {
            column: 0,
            cols: 1,
            color: DEFAULT.foreground
        }]
    );
    assert_eq!(plan.segments[0].color_at(0), Some(DEFAULT.background));
}

#[test]
fn blank_rows_draw_nothing() {
    assert_eq!(plan_row(&row("      "), &DEFAULT), RowPlan::default());
    assert_eq!(plan_row(&[], &DEFAULT), RowPlan::default());
}

#[test]
fn resolve_palette() {
    assert_eq!(resolve(&DEFAULT, Color::Indexed(1), true), DEFAULT.ansi[1]);
    assert_eq!(
        resolve(&DEFAULT, Color::Indexed(16), true),
        Rgb { r: 0, g: 0, b: 0 }
    );
    assert_eq!(
        resolve(&DEFAULT, Color::Indexed(231), true),
        Rgb {
            r: 255,
            g: 255,
            b: 255
        }
    );
    assert_eq!(
        resolve(&DEFAULT, Color::Indexed(196), true),
        Rgb { r: 255, g: 0, b: 0 }
    );
    assert_eq!(
        resolve(&DEFAULT, Color::Indexed(232), true),
        Rgb { r: 8, g: 8, b: 8 }
    );
    assert_eq!(
        resolve(&DEFAULT, Color::Indexed(255), true),
        Rgb {
            r: 238,
            g: 238,
            b: 238
        }
    );
    assert_eq!(resolve(&DEFAULT, Color::Default, false), DEFAULT.background);
}

#[test]
fn cursor_width_follows_wide_cell() {
    let mut screen = Screen::blank(10, 2);
    screen.rows[0] = wide('한').to_vec();
    assert_eq!(screen.cursor_width(), 2);
    screen.cursor.column = 1;
    assert_eq!(screen.cursor_width(), 1);
}

#[test]
fn underline_and_strike_merge_like_background() {
    // 밑줄(SGR 4)·링크(OSC 8)는 같은 색이면 한 구간, 밑줄 색(SGR 58)이 다르면 나눈다. 셰이핑은 나누지 않는다.
    let u = Flags::UNDERLINE;
    let mut cells = vec![
        styled('a', Color::Default, Color::Default, u),
        styled('b', Color::Default, Color::Default, Flags::LINK),
        styled('c', Color::Default, Color::Default, u),
        styled('d', Color::Default, Color::Default, Flags::STRIKEOUT),
    ];
    cells[2].underline = Color::Rgb(RED);
    cells.extend(wide('한'));
    cells[4].flags = Flags::WIDE | u;
    let plan = plan_row(&cells, &DEFAULT);
    let fg = DEFAULT.foreground;
    assert_eq!(
        plan.underlines,
        [
            Span {
                column: 0,
                cols: 2,
                color: fg
            },
            Span {
                column: 2,
                cols: 1,
                color: RED
            },
            Span {
                column: 4,
                cols: 2,
                color: fg
            },
        ]
    );
    assert_eq!(
        plan.strikes,
        [Span {
            column: 3,
            cols: 1,
            color: fg
        }]
    );
    assert!(plan.bg.is_empty());
    let texts: Vec<_> = plan.segments.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(texts, ["abcd", "한"]);
}

#[test]
fn underline_follows_inverse_and_dim_glyph_color() {
    let cells = [
        styled(
            'a',
            Color::Rgb(RED),
            Color::Default,
            Flags::UNDERLINE | Flags::INVERSE,
        ),
        styled(
            'b',
            Color::Rgb(RED),
            Color::Default,
            Flags::UNDERLINE | Flags::DIM,
        ),
    ];
    let plan = plan_row(&cells, &DEFAULT);
    // 흐림: (2 × 글자 + 배경) / 3. 빨강 255·0·0, DEFAULT(Tokyo Night) 배경 26·27·38.
    let dim = Rgb {
        r: 178,
        g: 9,
        b: 12,
    };
    assert_eq!(plan.segments[0].color_at(0), Some(DEFAULT.background));
    assert_eq!(plan.segments[0].color_at(1), Some(dim));
    let colors: Vec<_> = plan.underlines.iter().map(|s| s.color).collect();
    assert_eq!(colors, [DEFAULT.background, dim]);
}

#[test]
fn hidden_draws_background_only() {
    let mut x = styled(
        'x',
        Color::Default,
        Color::Rgb(BLUE),
        Flags::HIDDEN | Flags::UNDERLINE | Flags::STRIKEOUT,
    );
    x.zerowidth.push('\u{301}');
    let cells = [cell('a'), x, cell('b')];
    let plan = plan_row(&cells, &DEFAULT);
    assert_eq!(
        plan.bg,
        [Span {
            column: 1,
            cols: 1,
            color: BLUE
        }]
    );
    assert!(plan.underlines.is_empty() && plan.strikes.is_empty());
    // 숨긴 칸은 공백이 되고 묶음을 끊지 않는다(폭 0 문자도 버린다).
    let texts: Vec<_> = plan.segments.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(texts, ["a b"]);
    let only_hidden = [styled('x', Color::Default, Color::Default, Flags::HIDDEN)];
    assert_eq!(plan_row(&only_hidden, &DEFAULT), RowPlan::default());
}

#[test]
fn minimum_contrast_rescues_light_theme_white_and_agy_body_text() {
    let paper = Theme {
        foreground: Rgb {
            r: 0x24,
            g: 0x21,
            b: 0x1d,
        },
        background: Rgb {
            r: 0xfb,
            g: 0xf9,
            b: 0xf4,
        },
        cursor: Rgb {
            r: 0xe5,
            g: 0x48,
            b: 0x2f,
        },
        ansi: [
            Rgb {
                r: 0x24,
                g: 0x21,
                b: 0x1d,
            },
            Rgb {
                r: 0xc6,
                g: 0x28,
                b: 0x28,
            },
            Rgb {
                r: 0x3f,
                g: 0x7d,
                b: 0x20,
            },
            Rgb {
                r: 0x9a,
                g: 0x6a,
                b: 0x00,
            },
            Rgb {
                r: 0x1f,
                g: 0x5f,
                b: 0xae,
            },
            Rgb {
                r: 0x7b,
                g: 0x3f,
                b: 0xa8,
            },
            Rgb {
                r: 0x0e,
                g: 0x7c,
                b: 0x86,
            },
            Rgb {
                r: 0xbf,
                g: 0xb8,
                b: 0xa8,
            },
            Rgb {
                r: 0x77,
                g: 0x71,
                b: 0x5f,
            },
            Rgb {
                r: 0xe5,
                g: 0x39,
                b: 0x35,
            },
            Rgb {
                r: 0x4e,
                g: 0x9a,
                b: 0x2a,
            },
            Rgb {
                r: 0xb0,
                g: 0x7d,
                b: 0x00,
            },
            Rgb {
                r: 0x2f,
                g: 0x74,
                b: 0xc9,
            },
            Rgb {
                r: 0x95,
                g: 0x50,
                b: 0xc2,
            },
            Rgb {
                r: 0x15,
                g: 0x97,
                b: 0xa0,
            },
            Rgb {
                r: 0xec,
                g: 0xe6,
                b: 0xda,
            },
        ],
    };
    assert!(is_light_background(paper.background));

    let agy_body = Rgb {
        r: 0xe8,
        g: 0xea,
        b: 0xed,
    };
    let agy_muted = Rgb {
        r: 0xbd,
        g: 0xc1,
        b: 0xc6,
    };
    let pure_white = Rgb {
        r: 0xff,
        g: 0xff,
        b: 0xff,
    };
    let badge_bg = Rgb {
        r: 0x30,
        g: 0x30,
        b: 0x30,
    };
    let cells = [
        styled('a', Color::Rgb(agy_body), Color::Default, Flags::default()),
        styled('b', Color::Rgb(agy_muted), Color::Default, Flags::default()),
        styled(
            'c',
            Color::Rgb(pure_white),
            Color::Default,
            Flags::default(),
        ),
        styled('d', Color::Indexed(15), Color::Default, Flags::default()),
        styled('─', Color::Rgb(agy_body), Color::Default, Flags::default()),
        styled(
            'e',
            Color::Rgb(agy_body),
            Color::Rgb(badge_bg),
            Flags::default(),
        ),
    ];
    let plan = plan_row(&cells, &paper);
    let s = &plan.segments[0];
    for &(byte_idx, fg) in &s.colors[..5] {
        let ratio = contrast_ratio(fg, paper.background);
        assert!(
            ratio >= LIGHT_BG_MIN_CONTRAST,
            "byte {byte_idx}: {fg:?} vs {:?} contrast {ratio} < {LIGHT_BG_MIN_CONTRAST}",
            paper.background
        );
    }
    // 어두운 인라인 코드 배지(#303030) 위의 밝은 글자(#e8eaed)는 이미 대비가 충분하므로 그대로 유지한다.
    assert_eq!(s.colors[5].1, agy_body);
}

#[test]
fn minimum_contrast_rescues_dark_bg_and_preserves_powerline_and_block_glyphs() {
    assert!(!is_light_background(DEFAULT.background));
    let near_dark = Rgb {
        r: 0x26,
        g: 0x2b,
        b: 0x30,
    };
    let vibrant_blue = Rgb {
        r: 0x24,
        g: 0x72,
        b: 0xc8,
    };
    let cells = [
        styled('a', Color::Rgb(near_dark), Color::Default, Flags::default()),
        styled(
            'b',
            Color::Rgb(vibrant_blue),
            Color::Default,
            Flags::default(),
        ),
        styled('█', Color::Rgb(near_dark), Color::Default, Flags::default()),
        styled(
            '\u{e0b0}',
            Color::Rgb(near_dark),
            Color::Default,
            Flags::default(),
        ),
    ];
    let plan = plan_row(&cells, &DEFAULT);
    let s = &plan.segments[0];
    assert!(contrast_ratio(s.colors[0].1, DEFAULT.background) >= DARK_BG_MIN_CONTRAST);
    assert_eq!(s.colors[1].1, vibrant_blue);
    assert_eq!(s.colors[2].1, near_dark);
    assert_eq!(s.colors[3].1, near_dark);
}

#[test]
fn standalone_wrap_spacer_preserves_background_and_underline_at_end_of_row() {
    let mut cells = vec![
        styled('a', Color::Default, Color::Rgb(RED), Flags::UNDERLINE),
        styled('b', Color::Default, Color::Rgb(RED), Flags::UNDERLINE),
    ];
    let expected_underline = plan_row(&cells, &DEFAULT).underlines[0].color;
    let mut leading_spacer = styled(' ', Color::Default, Color::Rgb(RED), Flags::UNDERLINE);
    leading_spacer.flags |= Flags::SPACER;
    cells.push(leading_spacer);
    let plan = plan_row(&cells, &DEFAULT);
    assert_eq!(
        plan.bg,
        [Span {
            column: 0,
            cols: 3,
            color: RED
        }]
    );
    assert_eq!(
        plan.underlines,
        [Span {
            column: 0,
            cols: 3,
            color: expected_underline,
        }]
    );
}

#[test]
fn ligatures_break_cleanly_at_cursor_selection_and_bg_boundaries() {
    // "a->b!==c": cursor on '-' (col 1, width 1) isolates '-' and breaks "->"
    let plan = plan_row(&row("a->b!==c"), &DEFAULT);
    let split = split_segments_for_ligatures(&plan, Some((1, 1)), None);
    let pieces: Vec<_> = split
        .iter()
        .map(|s| {
            (
                s.column,
                s.text.as_str(),
                s.runs.iter().map(|r| r.len).sum::<usize>(),
            )
        })
        .collect();
    assert_eq!(pieces, [(0, "a", 1), (1, "-", 1), (2, ">b!==c", 6)]);

    // Selection spanning col 4..6 ("!=") breaks "a->b!==c" cleanly at selection edges
    // so "!=" can ligate inside the selection without bridging across the boundary into "=".
    let split_sel = split_segments_for_ligatures(&plan, None, Some((4, 2)));
    let pieces_sel: Vec<_> = split_sel
        .iter()
        .map(|s| (s.column, s.text.as_str()))
        .collect();
    assert_eq!(pieces_sel, [(0, "a->b"), (4, "!="), (6, "=c")]);

    // Cursor + selection together split runs and preserve bold/italic and per-cell colors.
    let mut cells = vec![
        styled('=', Color::Rgb(RED), Color::Default, Flags::BOLD),
        styled('=', Color::Rgb(BLUE), Color::Default, Flags::BOLD),
        styled('>', Color::Rgb(RED), Color::Rgb(BLUE), Flags::ITALIC),
        styled('x', Color::Default, Color::Default, Flags::default()),
    ];
    let styled_plan = plan_row(&cells, &DEFAULT);
    // Cursor at col 1, bg span on col 2..3 -> breaks at [1, 2, 3].
    let split_styled = split_segments_for_ligatures(&styled_plan, Some((1, 1)), None);
    let summary: Vec<_> = split_styled
        .iter()
        .map(|s| (s.column, s.text.as_str(), s.runs.as_slice()))
        .collect();
    assert_eq!(
        summary,
        [
            (
                0,
                "=",
                [Run {
                    len: 1,
                    bold: true,
                    italic: false
                }]
                .as_slice()
            ),
            (
                1,
                "=",
                [Run {
                    len: 1,
                    bold: true,
                    italic: false
                }]
                .as_slice()
            ),
            (
                2,
                ">",
                [Run {
                    len: 1,
                    bold: false,
                    italic: true
                }]
                .as_slice()
            ),
            (
                3,
                "x",
                [Run {
                    len: 1,
                    bold: false,
                    italic: false
                }]
                .as_slice()
            ),
        ]
    );
    assert_eq!(
        split_styled[0].color_at(0),
        styled_plan.segments[0].color_at(0)
    );
    assert_eq!(
        split_styled[1].color_at(0),
        styled_plan.segments[0].color_at(1)
    );
    assert_eq!(
        split_styled[2].color_at(0),
        styled_plan.segments[0].color_at(2)
    );

    // Wide segments are never torn apart.
    cells.clear();
    cells.extend(wide('한'));
    cells.extend(wide('글'));
    let wide_plan = plan_row(&cells, &DEFAULT);
    let split_wide = split_segments_for_ligatures(&wide_plan, Some((1, 1)), Some((0, 2)));
    assert_eq!(split_wide, wide_plan.segments);
}

#[test]
fn plan_handles_column_65534_and_oversized_rows_without_overflow() {
    let total = usize::from(u16::MAX) + 2;
    let w = wide('한');
    let mut row = vec![cell(' '); total];
    row[65_532] = w[0].clone();
    row[65_533] = w[1].clone();
    row[65_534] = cell('x');
    let framed = plan_row(&row, &DEFAULT);
    assert!(framed.segments.iter().any(|s| s.column == 65_532));
    assert!(framed.segments.iter().any(|s| s.column == 65_534));

    let mut wide_row = vec![cell(' '); total];
    wide_row[65_533] = w[0].clone();
    wide_row[65_534] = w[1].clone();
    let framed_wide = plan_row(&wide_row, &DEFAULT);
    assert!(framed_wide.segments.iter().any(|s| s.column == 65_533));

    let mut tail_wide = vec![cell(' '); total];
    tail_wide[65_534] = w[0].clone();
    tail_wide[65_535] = w[1].clone();
    let _ = plan_row(&tail_wide, &DEFAULT);
}

#[test]
fn srgb_lut_matches_powf_within_1e5_for_all_256_values() {
    for v in 0u8..=255 {
        let n = f32::from(v) / 255.0;
        let expected = if n <= 0.03928 {
            n / 12.92
        } else {
            ((n + 0.055) / 1.055).powf(2.4)
        };
        let actual = channel_luminance(v);
        assert!(
            (actual - expected).abs() <= 1e-5,
            "channel {v}: lut={actual} expected={expected}"
        );
    }
}

#[test]
fn ascii_fast_path_matches_general_cluster_path_for_styled_rows() {
    // Compare a styled plain-ASCII row against the exact same row plus a trailing CJK cell
    // (which forces the non-ASCII path) to prove exact parity on spans, colors, and runs.
    let mut ascii_cells = vec![
        cell(' '),
        styled('a', Color::Rgb(RED), Color::Default, Flags::BOLD),
        styled(
            'b',
            Color::Rgb(RED),
            Color::Default,
            Flags::BOLD | Flags::ITALIC,
        ),
        styled(
            'c',
            Color::Default,
            Color::Rgb(BLUE),
            Flags::INVERSE | Flags::UNDERLINE,
        ),
        styled(
            'd',
            Color::Rgb(RED),
            Color::Default,
            Flags::DIM | Flags::STRIKEOUT,
        ),
        styled('e', Color::Default, Color::Rgb(BLUE), Flags::HIDDEN),
        cell(' '),
    ];
    ascii_cells[3].underline = Color::Rgb(RED);
    let fast_plan = plan_row(&ascii_cells, &DEFAULT);

    let mut mixed_cells = ascii_cells.clone();
    mixed_cells.extend(wide('한'));
    let general_plan = plan_row(&mixed_cells, &DEFAULT);

    assert_eq!(fast_plan.bg, general_plan.bg);
    assert_eq!(fast_plan.underlines, general_plan.underlines);
    assert_eq!(fast_plan.strikes, general_plan.strikes);
    assert_eq!(fast_plan.segments[0], general_plan.segments[0]);
}
