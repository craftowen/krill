//! MK-045: bounded CLI screen capture. The client never builds a terminal engine.

use std::fmt::Write as _;
use std::io;

use krill_proto::control::{CaptureFormat, MAX_CAPTURE};
use krill_proto::screen::{Cell, Color, CursorShape, Flags, Screen};

pub(crate) fn capture(
    s: &Screen,
    modes: &str,
    format: CaptureFormat,
    active: &Cell,
) -> io::Result<Vec<u8>> {
    let mut out = String::new();
    if format == CaptureFormat::Ansi {
        out.push_str("\x1b[?6l\x1b[r\x1b[4l\x1b[?7l\x1b[0m\x1b[2J\x1b[H");
    }
    let mut previous: Option<&Cell> = None;
    for (line, row) in s.rows.iter().enumerate() {
        if format == CaptureFormat::Ansi {
            write!(out, "\x1b[{};1H", line + 1).ok();
        }
        for cell in row {
            if cell.flags.contains(Flags::SPACER) {
                continue;
            }
            if format == CaptureFormat::Ansi && previous.is_none_or(|p| !same_style(p, cell)) {
                style(&mut out, cell);
                previous = Some(cell);
            }
            // Engine cells are printable, but keep capture from emitting controls from malformed state.
            out.push(if cell.ch.is_control() { ' ' } else { cell.ch });
            out.extend(cell.zerowidth.iter().copied().filter(|c| !c.is_control()));
            bounded(&out)?;
        }
        if format == CaptureFormat::Plain {
            while out.ends_with(' ') {
                out.pop();
            }
            out.push('\n');
        }
    }
    match format {
        CaptureFormat::Plain => {
            while out.ends_with('\n') {
                out.pop();
            }
            out.push('\n');
        }
        CaptureFormat::Ansi => {
            style(&mut out, active);
            out.push_str(modes);
            let shape = if s.cursor_explicit {
                (match s.cursor_style.shape {
                    CursorShape::Block => 1,
                    CursorShape::Underline => 3,
                    CursorShape::Bar => 5,
                }) + u8::from(!s.cursor_style.blink)
            } else {
                0
            };
            write!(
                out,
                "\x1b[{shape} q\x1b[{};{}H",
                s.cursor.line + 1,
                s.cursor.column + 1
            )
            .ok();
        }
    }
    bounded(&out)?;
    Ok(out.into_bytes())
}

/// Join soft-wrapped terminal rows (`Flags::WRAPLINE`) across hot scrollback and the current
/// viewport into logical lines, bounded by `max_lines` (when `> 0`) and `MAX_CAPTURE`.
/// Returns `(bytes, truncated)`.
pub(crate) fn capture_unwrapped(
    history_rows: &[Vec<Cell>],
    screen: &Screen,
    max_lines: usize,
) -> (Vec<u8>, bool) {
    let mut logical: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_wrap = false;

    for row in history_rows.iter().chain(screen.rows.iter()) {
        let mut row_text = String::new();
        let mut wraps = false;
        for cell in row {
            if cell.flags.contains(Flags::WRAPLINE) {
                wraps = true;
            }
            if cell.flags.contains(Flags::SPACER) {
                continue;
            }
            row_text.push(if cell.ch.is_control() { ' ' } else { cell.ch });
            row_text.extend(cell.zerowidth.iter().copied().filter(|c| !c.is_control()));
        }
        if wraps {
            current.push_str(&row_text);
            in_wrap = true;
        } else {
            let trimmed = row_text.trim_end_matches(' ');
            current.push_str(trimmed);
            logical.push(std::mem::take(&mut current));
            in_wrap = false;
        }
    }
    if in_wrap && !current.is_empty() {
        let trimmed = current.trim_end_matches(' ').to_owned();
        logical.push(trimmed);
    }

    // Trim trailing empty viewport rows while keeping intentional inner blank lines.
    while logical.last().is_some_and(String::is_empty) {
        logical.pop();
    }

    let mut truncated = false;
    let slice = if max_lines > 0 && logical.len() > max_lines {
        truncated = true;
        logical
            .get(logical.len().saturating_sub(max_lines)..)
            .unwrap_or_default()
    } else {
        logical.as_slice()
    };

    // Keep the most recent lines within MAX_CAPTURE when output exceeds the byte cap.
    let mut kept_rev: Vec<&str> = Vec::with_capacity(slice.len());
    let mut total_bytes = 0usize;
    for line in slice.iter().rev() {
        let need = line.len().saturating_add(1);
        if total_bytes.saturating_add(need) > MAX_CAPTURE {
            truncated = true;
            break;
        }
        total_bytes = total_bytes.saturating_add(need);
        kept_rev.push(line.as_str());
    }
    kept_rev.reverse();
    let mut out = String::with_capacity(total_bytes.max(1));
    for line in kept_rev {
        out.push_str(line);
        out.push('\n');
    }
    if out.is_empty() {
        out.push('\n');
    }
    (out.into_bytes(), truncated)
}

fn bounded(out: &str) -> io::Result<()> {
    if out.len() > MAX_CAPTURE {
        Err(io::Error::other("screen capture exceeds byte limit"))
    } else {
        Ok(())
    }
}

fn same_style(a: &Cell, b: &Cell) -> bool {
    a.fg == b.fg && a.bg == b.bg && a.underline == b.underline && a.flags == b.flags
}

fn style(out: &mut String, cell: &Cell) {
    out.push_str("\x1b[0");
    for (flag, code) in [
        (Flags::BOLD, 1),
        (Flags::DIM, 2),
        (Flags::ITALIC, 3),
        (Flags::UNDERLINE, 4),
        (Flags::INVERSE, 7),
        (Flags::HIDDEN, 8),
        (Flags::STRIKEOUT, 9),
    ] {
        if cell.flags.contains(flag) {
            write!(out, ";{code}").ok();
        }
    }
    for (value, code) in [(cell.fg, 38), (cell.bg, 48), (cell.underline, 58)] {
        match value {
            Color::Default => {}
            Color::Indexed(i) => {
                write!(out, ";{code};5;{i}").ok();
            }
            Color::Rgb(c) => {
                write!(out, ";{code};2;{};{};{}", c.r, c.g, c.b).ok();
            }
        }
    }
    out.push('m');
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Appearance,
        term::{Engine, Feed},
    };
    use krill_proto::holder::WinSize;

    #[test]
    fn capture_restores_unicode_colors_cursor_and_input_modes() {
        let size = WinSize { cols: 80, rows: 24 };
        let mut original = Engine::new(size);
        let look = Appearance::load(std::path::PathBuf::new());
        original.feed(
            "\x1b[31m한글e\u{301}\x1b[0m\r\nnext\x1b[?1h\x1b[?2004h".as_bytes(),
            Feed::Live,
            &look,
        );
        let bytes = original.capture_cli(CaptureFormat::Ansi).unwrap();
        let mut restored = Engine::new(size);
        assert!(restored.feed(&bytes, Feed::Replay, &look).is_empty());
        let before = original.screen();
        let after = restored.screen();
        assert_eq!(before.rows, after.rows);
        assert_eq!(before.cursor, after.cursor);
        assert_eq!(
            original.capture_cli(CaptureFormat::Plain).unwrap(),
            "한글e\u{301}\nnext\n".as_bytes()
        );
        assert!(bytes.windows(5).any(|b| b == b"\x1b[?1h"));
    }

    #[test]
    fn tier1_capture_unwrapped_joins_soft_wraps() {
        let size = WinSize { cols: 10, rows: 4 };
        let mut engine = Engine::new(size);
        let look = Appearance::load(std::path::PathBuf::new());
        // 22-char URL wraps across 3 visual rows on a 10-col screen; next line is a hard newline.
        engine.feed(
            b"https://example.com/ab\r\nsecond line\r\n",
            Feed::Live,
            &look,
        );
        let (bytes, truncated) = engine.capture_unwrapped(0);
        assert!(!truncated);
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            "https://example.com/ab\nsecond line\n"
        );
        // Line cap returns only the tail logical line and marks truncated=true.
        let (limited, truncated) = engine.capture_unwrapped(1);
        assert!(truncated);
        assert_eq!(String::from_utf8(limited).unwrap(), "second line\n");
    }
    proptest::proptest! {
        #[test]
        fn arbitrary_boundary_input_does_not_panic(bytes in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..20000)) {
            let mut boundary = Boundary::default();
            for chunk in bytes.chunks(31) { boundary.advance(chunk); }
            proptest::prop_assert!(boundary.pending <= bytes.len());
        }
    }

    /// 알려진 차이로 대조에서 뺀다. DCS 안 8비트 ST 0x9c는 vte만 문자열을 끝낸다. 알파벳은 0x9c를 만들지 않는다.
    fn vte_is_ground_after(bytes: &[u8]) -> bool {
        let mut parser = alacritty_terminal::vte::Parser::new();
        parser.advance(&mut Sink, bytes);
        parser.mk_is_ground()
    }
    struct Sink;
    impl alacritty_terminal::vte::Perform for Sink {}

    #[test]
    fn escape_intermediate_does_not_swallow_following_text() {
        for input in [
            b"\x1b [".as_slice(),
            b"\xe9\x1b ]".as_slice(),
            b"\x80\x1b/X".as_slice(),
        ] {
            let mut boundary = Boundary::default();
            let mut tail = input.to_vec();
            tail.extend(b"plain\n".repeat(1000));
            boundary.advance(&tail);
            assert_eq!(boundary.pending, 0, "input={input:?}");
        }
    }

    #[test]
    fn invalid_utf8_lead_returns_to_ground_like_vte() {
        for input in [
            b"\xf0\x80".as_slice(),
            b"\xe0\x80",
            b"\xed\xa0",
            b"\xf4\x90",
        ] {
            let mut boundary = Boundary::default();
            boundary.advance(input);
            assert_eq!(boundary.pending, 0, "input={input:02x?}");
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(30000))]
        #[test]
        fn boundary_ground_matches_vte_bytewise(
            bytes in proptest::collection::vec(
                proptest::sample::select(vec![
                    0x1b_u8, 0x20, 0x2f, b']', b'P', b'X', b'^', b'_', b'[', b'\\', 0x07, 0x18, 0x1a,
                    b'A', b'0', b'~', 0x7f, b'\n', 0x80, 0xe9, 0x9f, 0x93, 0xf0, 0xe0, 0xed, 0xf4, 0x90, 0xa0, 0xbf, 0xc2, 0xc0, 0xf5,
                ]),
                1..40,
            )
        ) {
            let mut boundary = Boundary::default();
            for (i, &byte) in bytes.iter().enumerate() {
                boundary.advance(&[byte]);
                proptest::prop_assert_eq!(
                    boundary.pending == 0,
                    vte_is_ground_after(&bytes[..=i]),
                    "input={:02x?} at {}", bytes, i
                );
            }
        }
    }

    #[test]
    fn ascii_chunks_preserve_pending_escape_strings_and_utf8() {
        for prefix in [
            b"".as_slice(),
            b"\x1b",
            b"\x1b[31",
            b"\x1b]2;title",
            b"\x1bPpayload",
            b"\xe9\x9f",
        ] {
            let mut chunked = Boundary::default();
            let mut bytewise = Boundary::default();
            chunked.advance(prefix);
            bytewise.advance(prefix);
            for chunk in [b"plain ascii\r\n".as_slice(), b"m\x07\x1b\\", b"after"] {
                chunked.advance(chunk);
                for byte in chunk {
                    bytewise.advance(std::slice::from_ref(byte));
                }
                assert_eq!(chunked.pending, bytewise.pending, "prefix={prefix:?}");
                assert_eq!(
                    std::mem::discriminant(&chunked.state),
                    std::mem::discriminant(&bytewise.state),
                    "prefix={prefix:?}"
                );
            }
        }
    }

    #[test]
    fn capture_continues_pending_sequences_sync_and_active_sgr() {
        let size = WinSize { cols: 80, rows: 24 };
        let look = Appearance::load(std::path::PathBuf::new());
        let cases: &[(&[u8], &[u8])] = &[
            (b"before \x1b[31", b"mred"),
            (b"before \xe9\x9f", b"\x93"),
            (b"before \x1b]2;part", b"ial\x07after"),
            (b"before \x1b]2;cut\x1b[31mred", b"more"),
            (b"before \x1bXsos\x1b[31mred", b"more"),
            (b"before \x1b[?2026hbuffer", b"ed\x1b[?2026l"),
            (b"\x1b[31mred", b"more"),
        ];
        for &(prefix, suffix) in cases {
            let mut original = Engine::new(size);
            original.feed(prefix, Feed::Live, &look);
            let snapshot = original.capture_cli(CaptureFormat::Ansi).unwrap();
            let rewind = original.capture_rewind();
            let mut restored = Engine::new(size);
            restored.feed(&snapshot, Feed::Replay, &look);
            restored.feed(&prefix[prefix.len() - rewind..], Feed::Replay, &look);
            restored.feed(suffix, Feed::Replay, &look);
            original.feed(suffix, Feed::Live, &look);
            assert_eq!(
                original.screen().rows,
                restored.screen().rows,
                "prefix={prefix:?}"
            );
            assert_eq!(original.screen().cursor, restored.screen().cursor);
        }
    }

    #[test]
    fn unterminated_apc_osc_bounds_capture_rewind() {
        let size = WinSize { cols: 80, rows: 24 };
        let look = Appearance::load(std::path::PathBuf::new());

        for prefix in [
            b"\x1b_Ga=t,m=1;".as_slice(),
            b"\x1b]1337;File=inline=1:".as_slice(),
            b"\x1bP0;1q".as_slice(),
        ] {
            let mut boundary = Boundary::default();
            boundary.advance(prefix);
            let chunk = vec![b'A'; 64 * 1024];
            for _ in 0..32 {
                boundary.advance(&chunk);
                assert!(
                    boundary.pending <= MAX_BOUNDARY_PENDING,
                    "pending {} exceeded MAX_BOUNDARY_PENDING for prefix={prefix:?}",
                    boundary.pending
                );
            }
            assert_eq!(
                boundary.pending, 0,
                "runaway unterminated sequence must reset cleanly to Ground"
            );
            // Subsequent ST and plain text stay grounded.
            boundary.advance(b"\x1b\\hello");
            assert_eq!(boundary.pending, 0);
        }

        // Engine-level verification: runaway unterminated OSC 1337 does not wedge capture_rewind or cold_keyframe.
        let mut engine = Engine::new(size);
        engine.feed(b"\x1b]1337;File=inline=1:", Feed::Live, &look);
        let chunk = vec![b'A'; 64 * 1024];
        for _ in 0..20 {
            engine.feed(&chunk, Feed::Live, &look);
            assert!(engine.capture_rewind() <= MAX_BOUNDARY_PENDING);
        }
        assert_eq!(engine.capture_rewind(), 0);
        assert!(engine.cold_keyframe().unwrap().is_some());
    }
}

/// Maximum pending bytes tracked for an incomplete UTF-8 or escape control sequence.
/// Runaway unterminated APC/DCS/OSC/CSI payloads reset cleanly to `Ground` so
/// `capture_rewind()` and `cold_keyframe()` never wedge.
pub(crate) const MAX_BOUNDARY_PENDING: usize = 1024 * 1024;

/// Incomplete UTF-8/escape bytes have not affected the captured screen yet.
/// Rewind the raw subscription over them rather than sending a continuation to a fresh host parser.
#[derive(Default)]
pub(crate) struct Boundary {
    state: BoundaryState,
    pub pending: usize,
}
#[derive(Default)]
enum BoundaryState {
    #[default]
    Ground,
    Escape,
    EscapeIntermediate,
    Csi,
    String {
        osc: bool,
    },
    /// 남은 연속 바이트 수와 다음 바이트가 가질 수 있는 범위(선두 바이트별 잘못된 인코딩 거절).
    Utf8 {
        left: u8,
        lo: u8,
        hi: u8,
    },
}
const fn utf8(left: u8, lo: u8, hi: u8) -> BoundaryState {
    BoundaryState::Utf8 { left, lo, hi }
}
impl Boundary {
    pub fn advance(&mut self, bytes: &[u8]) {
        // ASCII without ESC cannot leave ground or start a partial UTF-8 sequence.
        // Keep pending control strings and codepoints on the bytewise path.
        if matches!(self.state, BoundaryState::Ground) && bytes.is_ascii() && !bytes.contains(&0x1b)
        {
            return;
        }
        for &byte in bytes {
            self.pending = self.pending.saturating_add(1);
            match self.state {
                BoundaryState::Ground => self.start(byte),
                BoundaryState::Utf8 { left, lo, hi } => {
                    if !(lo..=hi).contains(&byte) {
                        if byte & 0xc0 == 0x80 {
                            self.clear();
                        } else {
                            self.start(byte);
                        }
                    } else if left == 1 {
                        self.clear();
                    } else {
                        self.state = BoundaryState::Utf8 {
                            left: left - 1,
                            lo: 0x80,
                            hi: 0xbf,
                        };
                    }
                }
                BoundaryState::Escape => match byte {
                    b'[' => self.state = BoundaryState::Csi,
                    b']' | b'P' | b'X' | b'_' | b'^' => {
                        self.state = BoundaryState::String { osc: byte == b']' }
                    }
                    0x1b => self.start(byte),
                    0x20..=0x2f => self.state = BoundaryState::EscapeIntermediate,
                    0x30..=0x7e | 0x18 | 0x1a => self.clear(),
                    _ => {}
                },
                // vte처럼 중간 바이트 뒤에는 `[ ] P X ^ _`도 최종 바이트라 문자열을 열지 않는다.
                BoundaryState::EscapeIntermediate => match byte {
                    0x1b => self.start(byte),
                    0x30..=0x7e | 0x18 | 0x1a => self.clear(),
                    _ => {}
                },
                BoundaryState::Csi => match byte {
                    0x40..=0x7e | 0x18 | 0x1a => self.clear(),
                    0x1b => self.start(byte),
                    _ => {}
                },
                // vte처럼 ESC는 문자열을 끝내고 새 이스케이프를 연다. ST(ESC 0x5c)는 Escape 상태에서 끝난다.
                BoundaryState::String { osc } => match byte {
                    0x1b => self.start(byte),
                    0x18 | 0x1a => self.clear(),
                    7 if osc => self.clear(),
                    _ => {}
                },
            }
            if !matches!(self.state, BoundaryState::Ground) && self.pending > MAX_BOUNDARY_PENDING {
                self.clear();
            }
        }
    }
    fn clear(&mut self) {
        self.pending = 0;
        self.state = BoundaryState::Ground;
    }
    fn start(&mut self, byte: u8) {
        self.pending = 1;
        self.state = match byte {
            0x1b => BoundaryState::Escape,
            0xc2..=0xdf => utf8(1, 0x80, 0xbf),
            0xe0 => utf8(2, 0xa0, 0xbf),
            0xed => utf8(2, 0x80, 0x9f),
            0xe1..=0xef => utf8(2, 0x80, 0xbf),
            0xf0 => utf8(3, 0x90, 0xbf),
            0xf4 => utf8(3, 0x80, 0x8f),
            0xf1..=0xf3 => utf8(3, 0x80, 0xbf),
            _ => {
                self.clear();
                return;
            }
        };
    }
}
