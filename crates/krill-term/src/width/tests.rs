use krill_proto::screen::{Cell, Color, Flags};

use super::*;

fn narrow(ch: char, zerowidth: &[char]) -> Cell {
    Cell {
        ch,
        zerowidth: zerowidth.to_vec(),
        fg: Color::Default,
        bg: Color::Default,
        underline: Color::Default,
        flags: Flags::default(),
    }
}

fn wide(ch: char, zerowidth: &[char]) -> (Cell, Cell) {
    let mut first = narrow(ch, zerowidth);
    first.flags = Flags::WIDE;
    (
        first,
        Cell {
            ch: ' ',
            zerowidth: Vec::new(),
            fg: Color::Default,
            bg: Color::Default,
            underline: Color::Default,
            flags: Flags::SPACER,
        },
    )
}

/// 행을 `clusters`에 넣고 (start, end, overflow)만 본다.
fn plan(cells: &[Cell]) -> Vec<(u16, u16, bool)> {
    clusters(cells)
        .iter()
        .map(|c| (c.start, c.end, c.overflow))
        .collect()
}

#[test]
fn zwj_family_is_one_cluster() {
    // 👨‍👩‍👧‍👦: 엔진 8칸(W S × 4), ZWJ는 앞 칸에 붙는다.
    let (a0, a1) = wide('👨', &['\u{200D}']);
    let (b0, b1) = wide('👩', &['\u{200D}']);
    let (c0, c1) = wide('👧', &['\u{200D}']);
    let (d0, d1) = wide('👦', &[]);
    let row = [a0, a1, b0, b1, c0, c1, d0, d1, narrow('x', &[])];
    assert_eq!(plan(&row), [(0, 8, false), (8, 9, false)]);
}

#[test]
fn skin_tone_joins_backwards_and_zwj_forwards() {
    // 👩🏽‍💻: 👩(W) + 🏽(W, 뒤에 붙는 꾸밈) + ZWJ가 🏽 칸에 붙어 💻와 잇는다.
    let (a0, a1) = wide('👩', &[]);
    let (b0, b1) = wide('\u{1F3FD}', &['\u{200D}']);
    let (c0, c1) = wide('💻', &[]);
    let row = [a0, a1, b0, b1, c0, c1];
    assert_eq!(plan(&row), [(0, 6, false)]);
}

#[test]
fn narrow_base_zwj_flag_is_one_cluster() {
    // 🏳️‍🌈: 🏳[FE0F, ZWJ](1칸) + 🌈(W).
    let (g0, g1) = wide('🌈', &[]);
    let row = [
        narrow('🏳', &['\u{FE0F}', '\u{200D}']),
        g0,
        g1,
        narrow('x', &[]),
    ];
    assert_eq!(plan(&row), [(0, 3, false), (3, 4, false)]);
}

#[test]
fn vs16_single_overflows_only_into_blank() {
    // 빈칸도 묶음 하나로 나온다(그리기 계획에서는 공백이라 버린다).
    let blank = (1, 2, false);
    // ❤️(1칸) + 빈칸: 넘쳐 그린다. ❤️ + 글자: 1칸에 맞춘다.
    let heart = || narrow('❤', &['\u{FE0F}']);
    assert_eq!(plan(&[heart(), Cell::default()]), [(0, 1, true), blank]);
    assert_eq!(
        plan(&[heart(), narrow('x', &[])]),
        [(0, 1, false), (1, 2, false)]
    );
    // 키캡 1️⃣(1칸) + 빈칸: 넘쳐 그린다.
    let key = narrow('1', &['\u{FE0F}', '\u{20E3}']);
    assert_eq!(plan(&[key, Cell::default()]), [(0, 1, true), blank]);
    // VS15(❤︎)는 넘치지 않는다.
    assert_eq!(
        plan(&[narrow('❤', &['\u{FE0E}']), Cell::default()]),
        [(0, 1, false), blank]
    );
    // ZWJ가 붙은 1칸(예: 'a' + 뒤이은 ZWJ)은 넘치지 않는다.
    assert_eq!(
        plan(&[narrow('a', &['\u{200D}']), Cell::default()]),
        [(0, 1, false), blank]
    );
}

#[test]
fn regional_indicator_flags_pair_pairwise_and_stop_at_plain_text() {
    // 🇰🇷 + 'a': Regional Indicators pair into one 2-cell flag cluster without swallowing 'a'.
    let kr_a = [narrow('🇰', &[]), narrow('🇷', &[]), narrow('a', &[])];
    assert_eq!(plan(&kr_a), [(0, 2, false), (2, 3, false)]);

    // 🇰🇷🇺🇸🇰🇿: adjacent flag pairs form separate 2-cell clusters, not one 6-cell cluster.
    let multi = [
        narrow('🇰', &[]),
        narrow('🇷', &[]),
        narrow('🇺', &[]),
        narrow('🇸', &[]),
        narrow('🇰', &[]),
        narrow('🇿', &[]),
    ];
    assert_eq!(plan(&multi), [(0, 2, false), (2, 4, false), (4, 6, false)]);

    // Unpaired trailing RI and space-separated RIs stay single cells.
    let odd = [narrow('🇰', &[]), narrow('🇷', &[]), narrow('🇺', &[])];
    assert_eq!(plan(&odd), [(0, 2, false), (2, 3, false)]);

    let spaced = [narrow('🇰', &[]), narrow(' ', &[]), narrow('🇷', &[])];
    assert_eq!(plan(&spaced), [(0, 1, false), (1, 2, false), (2, 3, false)]);
}

#[test]
fn zwj_joins_following_text_for_shaping() {
    // ZWJ 뒤에 오는 칸은 셰이핑을 함께 한다(아랍·히브리 잇기 의도와 같다).
    let (a0, a1) = wide('👨', &['\u{200D}']);
    let row = [a0, a1, narrow('x', &[]), narrow('y', &[])];
    assert_eq!(plan(&row), [(0, 3, false), (3, 4, false)]);
}

#[test]
fn huge_row_does_not_panic_and_stays_in_u16() {
    // AS-14: 규약을 어긴 65,535칸 초과 행도 panic 없이 자른다(정상 krilld는 2048칸).
    let row = vec![narrow('x', &[]); 70_000];
    let cs = clusters(&row);
    assert!(!cs.is_empty());
    assert!(cs.iter().all(|c| c.start < c.end));
    assert_eq!(cs.last().map(|c| c.end), Some(u16::MAX));
}

#[test]
fn vs16_single_at_row_end_may_overflow() {
    // AS-16: 잘린 행 끝의 VS16 1칸 묶음도 넘쳐 그릴 수 있다(오른쪽에 가릴 칸이 없음).
    let heart = || narrow('❤', &['\u{FE0F}']);
    assert_eq!(plan(&[heart()]), [(0, 1, true)]);
}

#[test]
fn leading_wide_wrap_spacer_keeps_column_while_trailing_spacer_is_skipped() {
    let (w0, w1) = wide('한', &[]);
    let mut leading_spacer = narrow(' ', &[]);
    leading_spacer.flags = Flags::SPACER;
    let row = [w0, w1, leading_spacer];
    assert_eq!(plan(&row), [(0, 2, false), (2, 3, false)]);
}

#[test]
fn standalone_skin_tone_and_keycap_enclosing_do_not_merge_with_invalid_bases() {
    let (m1a, m1b) = wide('\u{1F3FB}', &[]);
    let (m2a, m2b) = wide('\u{1F3FD}', &[]);
    let (m3a, m3b) = wide('\u{1F3FF}', &[]);

    // Leading space or ASCII punctuation must not swallow a standalone skin-tone modifier.
    let spaced = [narrow(' ', &[]), m2a.clone(), m2b.clone()];
    assert_eq!(plan(&spaced), [(0, 1, false), (1, 3, false)]);

    let bracketed = [narrow('[', &[]), m2a.clone(), m2b.clone(), narrow(']', &[])];
    assert_eq!(
        plan(&bracketed),
        [(0, 1, false), (1, 3, false), (3, 4, false)]
    );

    // Consecutive skin-tone swatches remain separate clusters.
    let swatches = [m1a, m1b, m2a.clone(), m2b.clone(), m3a, m3b];
    assert_eq!(
        plan(&swatches),
        [(0, 2, false), (2, 4, false), (4, 6, false)]
    );

    // A Regional Indicator flag or leading wrap spacer is not an Emoji_Modifier_Base.
    let flag_then_mod = [narrow('🇰', &[]), narrow('🇷', &[]), m2a.clone(), m2b.clone()];
    assert_eq!(plan(&flag_then_mod), [(0, 2, false), (2, 4, false)]);

    let mut leading_spacer = narrow(' ', &[]);
    leading_spacer.flags = Flags::SPACER;
    let spacer_then_mod = [leading_spacer.clone(), m2a, m2b];
    assert_eq!(plan(&spacer_then_mod), [(0, 1, false), (1, 3, false)]);

    // Separate-cell U+20E3 joins keycap bases (#, *, 0-9) but not space or non-keycap chars.
    let keycap_digit = [narrow('1', &[]), narrow('\u{20E3}', &[])];
    assert_eq!(plan(&keycap_digit), [(0, 2, false)]);

    let space_enclosing = [narrow(' ', &[]), narrow('\u{20E3}', &[])];
    assert_eq!(plan(&space_enclosing), [(0, 1, false), (1, 2, false)]);

    let letter_enclosing = [narrow('a', &[]), narrow('\u{20E3}', &[])];
    assert_eq!(plan(&letter_enclosing), [(0, 1, false), (1, 2, false)]);

    let spacer_enclosing = [leading_spacer, narrow('\u{20E3}', &[])];
    assert_eq!(plan(&spacer_enclosing), [(0, 1, false), (1, 2, false)]);
}

#[test]
fn plain_ascii_fast_path_matches_general_clustering_and_detects_non_ascii() {
    let ascii: Vec<Cell> = "hello, world! 0123456789#*"
        .chars()
        .map(|c| narrow(c, &[]))
        .collect();
    assert!(is_plain_ascii_row(&ascii));
    let expected: Vec<(u16, u16, bool)> = (0..ascii.len())
        .map(|i| {
            (
                u16::try_from(i).unwrap(),
                u16::try_from(i + 1).unwrap(),
                false,
            )
        })
        .collect();
    assert_eq!(plan(&ascii), expected);

    // Adding a combining mark or non-ASCII disables the plain-ASCII fast path.
    let mut with_zw = ascii.clone();
    with_zw[3].zerowidth.push(VS16);
    assert!(!is_plain_ascii_row(&with_zw));

    let mut with_wide = ascii;
    with_wide.push(wide('한', &[]).0);
    assert!(!is_plain_ascii_row(&with_wide));
}
