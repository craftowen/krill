use super::*;

fn screen(cols: u16, rows: &[&str], wrap: bool) -> Screen {
    let mut screen = Screen::blank(cols, u16::try_from(rows.len()).unwrap());
    for (i, text) in rows.iter().enumerate() {
        screen.rows[i] = text
            .chars()
            .map(|ch| Cell {
                ch,
                ..Cell::default()
            })
            .collect();
        if wrap && i + 1 < rows.len() {
            assert_eq!(screen.rows[i].len(), usize::from(cols));
            screen.rows[i].last_mut().unwrap().flags |= Flags::WRAPLINE;
        }
    }
    screen
}

#[test]
fn soft_wrapped_url_resolves_on_every_row_including_split_scheme() {
    let s = screen(
        16,
        &["go https://examp", "le.com/?a=1#pair", "=abc&key=def end"],
        true,
    );
    let expected = "https://example.com/?a=1#pair=abc&key=def";
    for (line, column, start, cols) in [(0, 6, 3, 13), (1, 4, 0, 16), (2, 5, 0, 12)] {
        let (h, uri) = at(&s, line, column).unwrap();
        assert_eq!(uri, expected);
        assert_eq!(
            h,
            Highlight {
                line,
                column: start,
                cols
            }
        );
    }
    assert!(at(&s, 0, 1).is_none());
    assert!(at(&s, 2, 13).is_none());
    let s = screen(5, &["https", "://ex", "ample", ".com/", "abc"], true);
    assert_eq!(at(&s, 1, 2).unwrap().1, "https://example.com/abc");
}

#[test]
fn claude_indented_hard_wraps_keep_pairing_fragment_and_key() {
    let s = screen(
        35,
        &[
            "  http://127.0.0.1:48900/#pair=abc",
            "  def0123456789&key=testtesttestte",
            "  st00",
            "",
            "  Open this link in your browser.",
        ],
        false,
    );
    let expected = "http://127.0.0.1:48900/#pair=abcdef0123456789&key=testtesttesttest00";
    for line in 0..3 {
        assert_eq!(at(&s, line, 3).unwrap().1, expected);
        assert!(at(&s, line, 1).is_none(), "들여쓰기는 링크가 아니다");
    }
    assert!(at(&s, 4, 3).is_none());
}

#[test]
fn hard_breaks_preserve_distinct_urls_prose_and_styles() {
    for tail in [
        "  https://other.example/",
        "  next paragraph here",
        "   different-indent",
        "",
    ] {
        let s = screen(26, &["  https://example.com/abc", tail], false);
        assert_eq!(at(&s, 0, 5).unwrap().1, "https://example.com/abc");
    }
    let s = screen(80, &["  https://example.com/abc", "  unrelated"], false);
    assert_eq!(at(&s, 0, 5).unwrap().1, "https://example.com/abc");
    let mut s = screen(26, &["  https://example.com/abc", "  unrelated"], false);
    s.rows[1][2].fg = krill_proto::screen::Color::Indexed(2);
    assert_eq!(at(&s, 0, 5).unwrap().1, "https://example.com/abc");
}

#[test]
fn soft_wrapped_url_trims_punctuation_and_rejects_bidi_across_rows() {
    let s = screen(16, &["(https://example", ".com/abc)."], true);
    assert_eq!(at(&s, 1, 2).unwrap().1, "https://example.com/abc");
    assert!(at(&s, 1, 8).is_none());
    let s = screen(16, &["(https://example", ".com/\u{202e}evil"], true);
    assert!(at(&s, 0, 3).is_none());
}

#[test]
fn soft_wrapped_korean_parenthesized_url_stops_before_closing_paren() {
    // '새'(0-1)'로'(2-3)'고'(4-5)'침'(6-7)'('(8)"http://127.0.0.1:"(9..26)
    let mut s = Screen::blank(26, 2);
    let mut r0 = Vec::new();
    for ch in "새로고침(http://127.0.0.1:".chars() {
        let wide = krill_proto::screen::url::is_cjk_or_hangul(ch);
        r0.push(Cell {
            ch,
            flags: if wide { Flags::WIDE } else { Flags::default() },
            ..Cell::default()
        });
        if wide {
            r0.push(Cell {
                flags: Flags::SPACER,
                ..Cell::default()
            });
        }
    }
    assert_eq!(r0.len(), 26);
    r0.last_mut().unwrap().flags |= Flags::WRAPLINE;
    s.rows[0] = r0;
    s.rows[1] = "8787/)하면"
        .chars()
        .flat_map(|ch| {
            let wide = krill_proto::screen::url::is_cjk_or_hangul(ch);
            if wide {
                vec![
                    Cell {
                        ch,
                        flags: Flags::WIDE,
                        ..Cell::default()
                    },
                    Cell {
                        flags: Flags::SPACER,
                        ..Cell::default()
                    },
                ]
            } else {
                vec![Cell {
                    ch,
                    ..Cell::default()
                }]
            }
        })
        .collect();

    let (h0, uri0) = at(&s, 0, 12).unwrap();
    assert_eq!(uri0, "http://127.0.0.1:8787/");
    assert_eq!(
        h0,
        Highlight {
            line: 0,
            column: 9,
            cols: 17,
        }
    );
    let (h1, uri1) = at(&s, 1, 2).unwrap();
    assert_eq!(uri1, "http://127.0.0.1:8787/");
    assert_eq!(
        h1,
        Highlight {
            line: 1,
            column: 0,
            cols: 5,
        }
    );
    assert!(at(&s, 1, 5).is_none());
}

#[test]
fn excessive_soft_wraps_are_rejected_instead_of_opening_a_prefix() {
    let mut s = Screen::blank(256, 128);
    for row in &mut s.rows {
        *row = vec![
            Cell {
                ch: 'a',
                ..Cell::default()
            };
            256
        ];
        row.last_mut().unwrap().flags |= Flags::WRAPLINE;
    }
    for (cell, ch) in s.rows[0].iter_mut().zip("https://example.com/".chars()) {
        cell.ch = ch;
    }
    assert!(at(&s, 0, 10).is_none());
}

#[test]
fn wrapped_cursor_and_vscode_remote_urls_resolve_across_rows() {
    let s = screen(
        24,
        &[
            "open cursor://vscode-rem",
            "ote/ssh-remote+dev/app/m",
            "ain.rs:12 now",
        ],
        true,
    );
    let expected = "cursor://vscode-remote/ssh-remote+dev/app/main.rs:12";
    assert_eq!(at(&s, 0, 10).unwrap().1, expected);
    assert_eq!(at(&s, 1, 5).unwrap().1, expected);
    assert_eq!(at(&s, 2, 4).unwrap().1, expected);

    let hard = screen(
        34,
        &["  vscode://vscode-remote/ssh-remot", "  e+prod/srv/krill"],
        false,
    );
    let expected_vscode = "vscode://vscode-remote/ssh-remote+prod/srv/krill";
    assert_eq!(at(&hard, 0, 4).unwrap().1, expected_vscode);
    assert_eq!(at(&hard, 1, 4).unwrap().1, expected_vscode);
}

proptest::proptest! {
    #[test]
    fn url_survives_arbitrary_soft_wrap_positions(
        token in "[A-Za-z0-9_-]{1,400}",
        cols in 8u16..80,
    ) {
        let expected = format!("https://example.com/#pair=abc&key={token}");
        let chars: Vec<char> = expected.chars().collect();
        let rows: Vec<String> = chars.chunks(usize::from(cols)).map(|c| c.iter().collect()).collect();
        let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
        let s = screen(cols, &refs, true);
        for line in 0..s.lines {
            let (h, uri) = at(&s, line, 0).unwrap();
            proptest::prop_assert_eq!(uri, expected.clone());
            proptest::prop_assert_eq!(h.line, line);
            proptest::prop_assert_eq!(h.column, 0);
            proptest::prop_assert!(h.cols > 0 && h.cols <= cols);
        }
    }
}

#[test]
fn soft_wrapped_url_resolves_when_bottom_viewport_row_wraps_or_paragraph_exceeds_max_rows() {
    // 1. Soft-wrapped paragraph whose bottom visible row still has WRAPLINE (e.g. scrolled up):
    // a complete URL before the clipped bottom edge must still resolve, whereas a URL running
    // off the clipped bottom edge is safely rejected instead of opening a truncated prefix.
    let mut s = screen(
        24,
        &[
            "see https://example.com/",
            "docs/guide and more text",
            "continuing off screen...",
        ],
        true,
    );
    s.rows[2].last_mut().unwrap().flags |= Flags::WRAPLINE;
    assert_eq!(at(&s, 0, 8).unwrap().1, "https://example.com/docs/guide");
    assert_eq!(at(&s, 1, 4).unwrap().1, "https://example.com/docs/guide");

    let mut truncated = screen(
        24,
        &["prefix https://example.c", "om/long/unterminatedpath"],
        true,
    );
    truncated.rows[1].last_mut().unwrap().flags |= Flags::WRAPLINE;
    assert!(
        at(&truncated, 0, 10).is_none(),
        "URL touching clipped bottom edge must not open a truncated prefix"
    );

    // 2. Paragraph spanning > MAX_ROWS (160 wrapped rows) with a complete URL in the middle:
    // symmetric bounded expansion still finds the URL cleanly.
    let total_rows = MAX_ROWS + 32;
    let mut big = Screen::blank(40, u16::try_from(total_rows).unwrap());
    for i in 0..total_rows {
        let text = if i == 80 {
            "mid https://example.com/ok/path tail    "
        } else {
            "word word word word word word word word "
        };
        big.rows[i] = text
            .chars()
            .map(|ch| Cell {
                ch,
                ..Cell::default()
            })
            .collect();
        if i + 1 < total_rows {
            big.rows[i].last_mut().unwrap().flags |= Flags::WRAPLINE;
        }
    }
    assert_eq!(at(&big, 80, 10).unwrap().1, "https://example.com/ok/path");

    // 3. Hard-wrapped standalone URL whose bottom viewport row carries WRAPLINE (continuing
    //    off-screen) must not resolve a truncated prefix via `hard_parts` (both alphanumeric
    //    and punctuation edge characters).
    for tail in ["continuing/off/the/edgex", "continuing/off/the/edge!"] {
        let mut hard_clipped = screen(24, &["https://example.com/part", tail], false);
        hard_clipped.rows[1].last_mut().unwrap().flags |= Flags::WRAPLINE;
        assert!(
            at(&hard_clipped, 1, 5).is_none(),
            "hard_parts must reject a URL whose bottom viewport row wraps off-screen ({tail})"
        );
    }
}
