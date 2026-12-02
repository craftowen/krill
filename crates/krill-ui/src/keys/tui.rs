//! MK-029. kitty 공식 keyboard-protocol 사양과 xterm SGR 1006 형식으로 독립 구현했다.

use gpui::{Keystroke, Modifiers};
use krill_proto::term_modes::Modes;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Press,
    Repeat,
    Release,
}

/// 셸 전역 단축키(`Cmd+*`, `Ctrl+Tab`, `Ctrl+Shift+Tab`, `Ctrl+PageUp/PageDown`, `Ctrl+1..9`)는
/// PTY로 바이트(Press·Repeat·Release 모두)를 보내지 않는다.
pub fn is_shell_shortcut(ks: &Keystroke) -> bool {
    let m = ks.modifiers;
    if m.platform {
        return true;
    }
    if m.shift && !m.control && !m.alt && matches!(ks.key.as_str(), "pageup" | "pagedown") {
        return true;
    }
    if !cfg!(target_os = "macos")
        && m.alt
        && !m.control
        && !m.shift
        && matches!(
            ks.key.as_str(),
            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9"
        )
    {
        return true;
    }
    if m.control && !m.alt {
        match ks.key.as_str() {
            "tab" => return true,
            "pageup" | "pagedown" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9"
                if !m.shift =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

// Shortcut behavior follows Orca terminal-shortcut-policy.ts and xterm-bypass-policy.ts.
// Copyright (c) 2026 Lovecast Inc., MIT License (.ref/orca/LICENSE).
/// 앱이 변환하는 편집 키는 kitty 협상과 무관하게 원시 바이트로 보낸다.
fn shortcut_bytes(ks: &Keystroke, modes: Modes) -> Option<&'static [u8]> {
    let m = ks.modifiers;
    if m.function {
        return None;
    }
    if m.platform && !m.control && !m.alt && !m.shift {
        return match ks.key.as_str() {
            "backspace" => Some(b"\x15"),
            "delete" => Some(b"\x0b"),
            "left" => Some(b"\x01"),
            "right" => Some(b"\x05"),
            _ => None,
        };
    }
    if m.platform {
        return None;
    }
    if m.control && !m.alt && !m.shift {
        return match ks.key.as_str() {
            "c" => Some(b"\x03"),
            "backspace" => Some(b"\x17"),
            "enter" if cfg!(target_os = "macos") || modes.kitty != 0 => Some(b"\x1b[13;5u"),
            "enter" => Some(b"\r"),
            _ => None,
        };
    }
    if !m.control {
        if modes.kitty & (1 | 8) == 0 && m.shift && !m.alt && ks.key == "enter" {
            return Some(b"\x1b\r");
        }
        if modes.kitty == 0 && m.alt && !m.shift {
            return match ks.key.as_str() {
                "left" => Some(b"\x1bb"),
                "right" => Some(b"\x1bf"),
                _ => None,
            };
        }
    }
    None
}

/// A Windows Pi pane keeps CSI-u Shift+Enter even if a tool reset Kitty mode.
pub fn key_with_policy(
    ks: &Keystroke,
    modes: Modes,
    event: Event,
    policy: krill_term::paste::InputPolicy,
) -> Option<Vec<u8>> {
    key_with_policy_and_meta(ks, modes, event, policy, true)
}

/// Like [`key_with_policy`], while also respecting `option_as_meta` in Kitty keyboard modes.
pub fn key_with_policy_and_meta(
    ks: &Keystroke,
    modes: Modes,
    event: Event,
    policy: krill_term::paste::InputPolicy,
    option_as_meta: bool,
) -> Option<Vec<u8>> {
    if policy == krill_term::paste::InputPolicy::WindowsPi
        && modes.kitty & (1 | 8) == 0
        && ks.key == "enter"
        && ks.modifiers.shift
        && !ks.modifiers.control
        && !ks.modifiers.alt
        && !ks.modifiers.platform
    {
        return (event != Event::Release).then(|| b"\x1b[13;2u".to_vec());
    }
    key_with_meta(ks, modes, event, option_as_meta)
}

/// 문자 입력은 IME로, 모호한 키·기능 키는 협상한 형식으로 보낸다.
pub fn key(ks: &Keystroke, modes: Modes, event: Event) -> Option<Vec<u8>> {
    key_with_meta(ks, modes, event, true)
}

/// Like [`key`], while letting Option-only printable keys fall through to platform text
/// composition in Kitty keyboard modes when `option_as_meta` is `false`.
pub fn key_with_meta(
    ks: &Keystroke,
    modes: Modes,
    event: Event,
    option_as_meta: bool,
) -> Option<Vec<u8>> {
    if let Some(bytes) = shortcut_bytes(ks, modes) {
        return (event != Event::Release).then(|| bytes.to_vec());
    }
    if is_shell_shortcut(ks) {
        return None;
    }
    let flags = modes.kitty;
    let all = flags & 8 != 0;
    let report_events = flags & 2 != 0;
    let released = event == Event::Release;
    if released && !report_events {
        return None;
    }
    let k = ks.key.as_str();
    let m = ks.modifiers;
    let modified = m.control || m.alt || m.shift;
    let recovery = matches!(k, "enter" | "tab" | "backspace");
    if recovery && !all && (released || !modified) {
        return (!released)
            .then(|| super::encode(k, m.control, m.shift))
            .flatten();
    }
    let modifier = 1 + u8::from(m.shift) + 2 * u8::from(m.alt) + 4 * u8::from(m.control);
    let event_suffix = match (report_events, event) {
        (true, Event::Repeat) => ":2",
        (true, Event::Release) => ":3",
        _ => "",
    };
    let suffix = match k {
        "up" => Some('A'),
        "down" => Some('B'),
        "right" => Some('C'),
        "left" => Some('D'),
        "home" => Some('H'),
        "end" => Some('F'),
        _ => None,
    };
    if let Some(suffix) = suffix {
        let s = if modifier == 1 && event_suffix.is_empty() {
            if modes.contains(Modes::APP_CURSOR) {
                format!("\x1bO{suffix}")
            } else {
                format!("\x1b[{suffix}")
            }
        } else {
            format!("\x1b[1;{modifier}{event_suffix}{suffix}")
        };
        return Some(s.into_bytes());
    }
    let tilde = match k {
        "insert" => Some(2),
        "delete" => Some(3),
        "pageup" => Some(5),
        "pagedown" => Some(6),
        "f5" => Some(15),
        "f6" => Some(17),
        "f7" => Some(18),
        "f8" => Some(19),
        "f9" => Some(20),
        "f10" => Some(21),
        "f11" => Some(23),
        "f12" => Some(24),
        _ => None,
    };
    if let Some(n) = tilde {
        let s = if modifier == 1 && event_suffix.is_empty() {
            format!("\x1b[{n}~")
        } else {
            format!("\x1b[{n};{modifier}{event_suffix}~")
        };
        return Some(s.into_bytes());
    }
    // AS-03: F1–F4는 레거시 SS3(`ESC O P..S`) 계열을 그대로 쓴다(kitty 협상 때도
    // 비표준 `CSI 5736xu`가 아니라 표준 계열). 수식키·이벤트 보고가 있으면 `CSI 1;m P..S`.
    if let Some(letter) = super::fkey_letter(k) {
        let s = if modifier == 1 && event_suffix.is_empty() {
            format!("\x1bO{letter}")
        } else {
            format!("\x1b[1;{modifier}{event_suffix}{letter}")
        };
        return Some(s.into_bytes());
    }
    let code = match k {
        "enter" => 13,
        "tab" => 9,
        "backspace" => 127,
        "escape" => 27,
        "space" => 32,
        _ => {
            let mut chars = k.chars();
            let c = chars.next()?;
            if chars.next().is_some() || !c.is_ascii() {
                return None;
            }
            u32::from(c)
        }
    };
    let printable = (32..127).contains(&code);
    // 문자 release도 report-all 없이 보내지 않는다. press는 IME 확정 경로가 맡는다.
    if printable && !m.control && !m.alt && (!released || !all) {
        return None;
    }
    // Option을 Meta로 쓰지 않을 때(`option_as_meta = false`), kitty 모드에서도 Option+출력문자는
    // 비미국 macOS 배열의 문자 조합(`@`, `{`, `}`, `[`, `]`, `|`, `\`)으로 넘긴다.
    // Ctrl+Alt+키와 비출력키(Alt+Left·Alt+Backspace 등)는 그대로 유지한다.
    if !option_as_meta
        && printable
        && m.alt
        && !m.control
        && !m.platform
        && !m.function
        && flags & (1 | 8) != 0
    {
        return None;
    }
    if flags & (1 | 8) == 0 {
        if released {
            return None;
        }
        let mut legacy = super::encode(k, m.control, m.shift)?;
        if m.alt {
            legacy.insert(0, 0x1b);
        }
        return Some(legacy);
    }
    // Kitty `REPORT_ALTERNATE_KEYS` (flag 4): `:shifted_key` must reflect Shift alone, never
    // macOS Option-composed glyphs (e.g. Option+Shift+a -> `"Å"`), and ASCII letters under
    // Ctrl/Alt+Shift (where GPUI omits or Option-modifies `key_char`) still report `A`..`Z`.
    let alternate = if flags & 4 != 0 && m.shift && printable {
        let shifted = if !m.alt && !m.control {
            ks.key_char.as_deref().and_then(|t| {
                let mut c = t.chars();
                let first = c.next()?;
                (c.next().is_none() && u32::from(first) != code).then_some(u32::from(first))
            })
        } else {
            None
        }
        .or_else(|| {
            u8::try_from(code)
                .ok()
                .filter(u8::is_ascii_lowercase)
                .map(|b| u32::from(b.to_ascii_uppercase()))
        });
        shifted.map(|cp| format!(":{cp}")).unwrap_or_default()
    } else {
        String::new()
    };
    let text = if all && flags & 16 != 0 && !released && !m.control && !m.alt && printable {
        ks.key_char
            .as_deref()
            .map(|t| format!(";{}", codepoints(t)))
            .unwrap_or_default()
    } else {
        String::new()
    };
    Some(format!("\x1b[{code}{alternate};{modifier}{event_suffix}{text}u").into_bytes())
}

/// Option을 Meta로(OWE-658): 켜져 있으면 Option+글자를 ESC+글자로 보낸다. [`key`]가 `None`을 돌려준 키에만 쓴다
/// (레거시 모드의 Option+글자. kitty 모드는 [`key`]가 이미 Alt를 CSI-u에 싣는다). 끄면 IME가 특수 문자를 넣는다.
// ponytail: Shift는 영문자만 대문자로 바꾼다(Option+Shift+1 → ESC 1). 기호까지 필요하면 자판 배열 조회를 붙인다.
pub fn meta(ks: &Keystroke, option_as_meta: bool) -> Option<Vec<u8>> {
    let m = ks.modifiers;
    if is_shell_shortcut(ks) || !m.alt || m.control || m.platform || m.function {
        return None;
    }
    let c = if ks.key == "space" {
        ' '
    } else {
        let mut chars = ks.key.chars();
        chars
            .next()
            .filter(|c| c.is_ascii_graphic() && chars.next().is_none())?
    };
    if !option_as_meta {
        return None;
    }
    let c = if m.shift { c.to_ascii_uppercase() } else { c };
    Some(vec![0x1b, u8::try_from(c).ok()?])
}

fn codepoints(text: &str) -> String {
    text.chars()
        .map(|c| u32::from(c).to_string())
        .collect::<Vec<_>>()
        .join(":")
}

/// IME 확정 텍스트. report-all일 때만 CSI-u로 바꾸며 preedit는 이 함수에 오지 않는다.
pub fn text(text: &[u8], modes: Modes) -> Vec<u8> {
    if modes.kitty & 8 == 0 {
        return text.to_vec();
    }
    let Ok(text) = std::str::from_utf8(text) else {
        return text.to_vec();
    };
    text.chars()
        .flat_map(|c| {
            let n = u32::from(c);
            let associated = if modes.kitty & 16 != 0 {
                format!(";{n}")
            } else {
                String::new()
            };
            format!("\x1b[{n};1{associated}u").into_bytes()
        })
        .collect()
}

#[derive(Debug, Clone, Copy)]
pub enum Mouse {
    Press(u8),
    Release(u8),
    Move(Option<u8>),
    Wheel(bool),
}

/// 스크롤백 없는 대체 화면에서는 DEC 1007 설정을 따라 휠을 방향키로 보낸다.
pub fn wheel_arrows(modes: Modes, up: bool) -> Option<&'static [u8]> {
    if modes.mouse() || !modes.contains(Modes::ALT_SCREEN | Modes::ALTERNATE_SCROLL) {
        return None;
    }
    Some(match (modes.contains(Modes::APP_CURSOR), up) {
        (true, true) => b"\x1bOA",
        (true, false) => b"\x1bOB",
        (false, true) => b"\x1b[A",
        (false, false) => b"\x1b[B",
    })
}

/// SGR 1006. 칸은 0부터 받아 1부터 출력한다. Shift는 로컬 상호작용을 위해 보고를 우회한다.
pub fn mouse(modes: Modes, event: Mouse, column: u16, line: u16, m: Modifiers) -> Option<Vec<u8>> {
    if !modes.mouse() || !modes.contains(Modes::SGR_MOUSE) || m.shift || m.alt || m.platform {
        return None;
    }
    let (button, release) = match event {
        Mouse::Press(b) => (b, false),
        Mouse::Release(b) => (b, true),
        Mouse::Wheel(up) => (if up { 64 } else { 65 }, false),
        Mouse::Move(b) => {
            if !(modes.contains(Modes::MOUSE_MOTION)
                || modes.contains(Modes::MOUSE_DRAG) && b.is_some())
            {
                return None;
            }
            (32 + b.unwrap_or(3), false)
        }
    };
    let button = button + 8 * u8::from(m.alt) + 16 * u8::from(m.control);
    Some(
        format!(
            "\x1b[<{button};{};{}{}",
            u32::from(column) + 1,
            u32::from(line) + 1,
            if release { 'm' } else { 'M' }
        )
        .into_bytes(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(k: &str, flags: u8, event: Event) -> Option<Vec<u8>> {
        key(
            &Keystroke::parse(k).unwrap(),
            Modes {
                kitty: flags,
                flags: 0,
            },
            event,
        )
    }

    #[test]
    fn native_windows_enter_and_pi_mode_reset_policy() {
        use krill_term::paste::InputPolicy;
        let ks = Keystroke::parse("ctrl-enter").unwrap();
        assert_eq!(
            key(&ks, Modes::default(), Event::Press).unwrap(),
            if cfg!(target_os = "macos") {
                b"\x1b[13;5u".as_slice()
            } else {
                b"\r"
            }
        );
        assert_eq!(key(&ks, Modes::default(), Event::Release), None);
        let ks = Keystroke::parse("shift-enter").unwrap();
        assert_eq!(
            key_with_policy(&ks, Modes::default(), Event::Press, InputPolicy::WindowsPi).unwrap(),
            b"\x1b[13;2u"
        );
        assert_eq!(
            key_with_policy(
                &ks,
                Modes::default(),
                Event::Release,
                InputPolicy::WindowsPi
            ),
            None
        );
        assert_eq!(
            key_with_policy(&ks, Modes::default(), Event::Press, InputPolicy::ByteStream).unwrap(),
            b"\x1b\r"
        );
        if !cfg!(target_os = "macos") {
            let ks = Keystroke::parse("alt-2").unwrap();
            for event in [Event::Press, Event::Repeat, Event::Release] {
                assert_eq!(
                    key(
                        &ks,
                        Modes {
                            kitty: 31,
                            flags: 0
                        },
                        event
                    ),
                    None
                );
            }
            assert_eq!(meta(&ks, true), None);
        }
    }

    #[test]
    fn alternate_wheel_respects_mouse_tracking_cursor_and_dec1007() {
        let mut modes = Modes {
            kitty: 0,
            flags: Modes::ALT_SCREEN | Modes::ALTERNATE_SCROLL,
        };
        assert_eq!(wheel_arrows(modes, true), Some(&b"\x1b[A"[..]));
        assert_eq!(wheel_arrows(modes, false), Some(&b"\x1b[B"[..]));
        modes.flags |= Modes::APP_CURSOR;
        assert_eq!(wheel_arrows(modes, true), Some(&b"\x1bOA"[..]));
        modes.flags |= Modes::MOUSE_CLICK;
        assert_eq!(wheel_arrows(modes, true), None);
        modes.flags &= !Modes::MOUSE_CLICK;
        modes.flags &= !Modes::ALTERNATE_SCROLL;
        assert_eq!(wheel_arrows(modes, true), None);
        assert_eq!(wheel_arrows(Modes::default(), true), None);
    }

    /// OWE-658: Option+b는 켜면 ESC b, 끄면 IME(특수 문자)로 간다.
    #[test]
    fn option_as_meta_sends_escape_prefix() {
        let ks = |k: &str| Keystroke::parse(k).unwrap();
        // 레거시 모드에서 `key`는 Option+글자를 보내지 않아 `meta`로 넘어간다.
        assert_eq!(encode("alt-b", 0, Event::Press), None);
        assert_eq!(meta(&ks("alt-b"), true).unwrap(), b"\x1bb");
        assert_eq!(meta(&ks("alt-b"), false), None);
        assert_eq!(meta(&ks("alt-f"), false), None);
        assert_eq!(meta(&ks("alt-d"), false), None);
        assert_eq!(meta(&ks("alt-a"), false), None);
        assert_eq!(meta(&ks("alt-shift-f"), true).unwrap(), b"\x1bF");
        assert_eq!(meta(&ks("alt-."), true).unwrap(), b"\x1b.");
        assert_eq!(meta(&ks("alt-space"), true).unwrap(), b"\x1b ");
        assert_eq!(meta(&ks("alt-shift-space"), true).unwrap(), b"\x1b ");
        assert_eq!(meta(&ks("alt-space"), false), None);
        // Option 없는 글자·Ctrl/Cmd 조합·이름 있는 키는 대상이 아니다.
        assert_eq!(meta(&ks("b"), true), None);
        assert_eq!(meta(&ks("ctrl-alt-b"), true), None);
        assert_eq!(meta(&ks("cmd-alt-b"), true), None);
        assert_eq!(meta(&ks("alt-left"), true), None);
    }

    /// AS-03: F1–F4는 레거시 SS3(`ESC O P..S`), 수식키·이벤트 보고는 `CSI 1;m` 계열.
    /// kitty 협상 때도 비표준 `CSI 5736xu`를 보내지 않는다.
    #[test]
    fn f1_to_f4_use_legacy_family_in_all_modes() {
        // 레거시(플래그 0): 기존에는 `None`이라 htop·mc·vim에서 동작하지 않았다.
        for (key, letter) in [("f1", "P"), ("f2", "Q"), ("f3", "R"), ("f4", "S")] {
            let want = format!("\x1bO{letter}").into_bytes();
            assert_eq!(encode(key, 0, Event::Press).unwrap(), want, "{key}");
            assert_eq!(encode(key, 0, Event::Release), None, "{key} release");
        }
        // 레거시 수식키.
        assert_eq!(encode("ctrl-f1", 0, Event::Press).unwrap(), b"\x1b[1;5P");
        assert_eq!(encode("shift-f3", 0, Event::Press).unwrap(), b"\x1b[1;2R");
        // kitty 협상 때도 SS3 계열(수식키 있으면 `CSI 1;m`).
        for flags in [1, 5, 7, 31] {
            assert_eq!(
                encode("f1", flags, Event::Press).unwrap(),
                b"\x1bOP",
                "flags={flags}"
            );
            assert_eq!(
                encode("shift-f2", flags, Event::Press).unwrap(),
                b"\x1b[1;2Q",
                "flags={flags}"
            );
        }
        // 이벤트 보고 모드의 Release.
        assert_eq!(encode("f4", 7, Event::Release).unwrap(), b"\x1b[1;1:3S");
    }

    #[test]
    fn agent_shift_enter_and_recovery_keys() {
        for flags in [5, 7] {
            assert_eq!(
                encode("shift-enter", flags, Event::Press).unwrap(),
                b"\x1b[13;2u"
            );
            assert_eq!(encode("enter", flags, Event::Press).unwrap(), b"\r");
            assert_eq!(encode("enter", flags, Event::Release), None);
            assert_eq!(encode("ctrl-c", flags, Event::Press).unwrap(), b"\x03");
            assert_eq!(encode("a", flags, Event::Press), None);
        }
        assert_eq!(encode("left", 7, Event::Release).unwrap(), b"\x1b[1;1:3D");
        assert_eq!(
            encode("shift-enter", 7, Event::Repeat).unwrap(),
            b"\x1b[13;2:2u"
        );
        assert_eq!(encode("left", 5, Event::Release), None);
        assert_eq!(encode("cmd-t", 31, Event::Press), None);
        // Cmd+Backspace = Ctrl+U(줄 시작까지 지움), 협상한 형식 그대로.
        assert_eq!(encode("cmd-backspace", 0, Event::Press).unwrap(), b"\x15");
        assert_eq!(encode("cmd-backspace", 1, Event::Press).unwrap(), b"\x15");
        assert_eq!(encode("cmd-backspace", 0, Event::Release), None);
        assert_eq!(encode("cmd-shift-backspace", 0, Event::Press), None);
        // Cmd+←/→ = Ctrl+A/E(줄 처음·끝).
        assert_eq!(encode("cmd-left", 0, Event::Press).unwrap(), b"\x01");
        assert_eq!(encode("cmd-right", 0, Event::Press).unwrap(), b"\x05");
        assert_eq!(encode("cmd-right", 1, Event::Press).unwrap(), b"\x05");
        assert_eq!(encode("cmd-shift-left", 0, Event::Press), None);
        for flags in [0, 5, 7, 31] {
            for ev in [Event::Press, Event::Repeat, Event::Release] {
                for shortcut in [
                    "ctrl-tab",
                    "ctrl-shift-tab",
                    "ctrl-pageup",
                    "ctrl-pagedown",
                    "shift-pageup",
                    "shift-pagedown",
                    "ctrl-1",
                    "ctrl-2",
                    "ctrl-9",
                ] {
                    assert_eq!(
                        encode(shortcut, flags, ev),
                        None,
                        "{shortcut} flags={flags}"
                    );
                }
            }
        }
    }

    #[test]
    fn orca_editing_shortcuts_do_not_submit_or_leak_release_events() {
        for (chord, bytes) in [
            ("shift-enter", b"\x1b\r".as_slice()),
            ("alt-left", b"\x1bb"),
            ("alt-right", b"\x1bf"),
            ("ctrl-backspace", b"\x17"),
            ("cmd-delete", b"\x0b"),
        ] {
            assert_eq!(
                encode(chord, 0, Event::Press).as_deref(),
                Some(bytes),
                "{chord}"
            );
            assert_eq!(encode(chord, 0, Event::Release), None, "{chord}");
        }
        for flags in [0, 1, 7, 31] {
            for chord in [
                "cmd-left",
                "cmd-right",
                "cmd-backspace",
                "cmd-delete",
                "ctrl-c",
                "ctrl-backspace",
            ] {
                assert_eq!(
                    encode(chord, flags, Event::Release),
                    None,
                    "{chord} flags={flags}"
                );
            }
        }
    }

    #[test]
    fn ime_commits_all_keys_and_associated_text() {
        assert_eq!(
            text("한글".as_bytes(), Modes { kitty: 7, flags: 0 }),
            "한글".as_bytes()
        );
        assert_eq!(
            text(
                "한".as_bytes(),
                Modes {
                    kitty: 24,
                    flags: 0
                }
            ),
            b"\x1b[54620;1;54620u"
        );
        assert_eq!(
            encode("enter", 11, Event::Release).unwrap(),
            b"\x1b[13;1:3u"
        );
    }

    #[test]
    fn sgr_mouse_click_release_drag_wheel_and_bypass() {
        let modes = Modes {
            kitty: 0,
            flags: Modes::MOUSE_DRAG | Modes::SGR_MOUSE,
        };
        let m = Modifiers::default();
        assert_eq!(
            mouse(modes, Mouse::Press(0), 299, 9, m).unwrap(),
            b"\x1b[<0;300;10M"
        );
        assert_eq!(
            mouse(modes, Mouse::Release(0), 299, 9, m).unwrap(),
            b"\x1b[<0;300;10m"
        );
        assert_eq!(
            mouse(modes, Mouse::Move(Some(0)), 2, 3, m).unwrap(),
            b"\x1b[<32;3;4M"
        );
        assert_eq!(
            mouse(modes, Mouse::Wheel(true), 2, 3, m).unwrap(),
            b"\x1b[<64;3;4M"
        );
        assert!(mouse(modes, Mouse::Move(None), 0, 0, m).is_none());
        assert!(mouse(modes, Mouse::Press(0), 0, 0, Modifiers { shift: true, ..m }).is_none());
        assert!(mouse(modes, Mouse::Press(0), 0, 0, Modifiers { alt: true, ..m }).is_none());
        assert!(mouse(Modes::default(), Mouse::Press(0), 0, 0, m).is_none());
    }

    #[test]
    fn kitty_mode_respects_option_as_meta_for_printable_keys_only() {
        let alt_l = Keystroke::parse("alt-l").unwrap();
        let alt_shift_7 = Keystroke::parse("alt-shift-7").unwrap();
        let alt_space = Keystroke::parse("alt-space").unwrap();
        let ctrl_alt_l = Keystroke::parse("ctrl-alt-l").unwrap();
        let alt_left = Keystroke::parse("alt-left").unwrap();
        let alt_backspace = Keystroke::parse("alt-backspace").unwrap();

        for kitty in [1, 3, 8, 11, 31] {
            let modes = Modes { kitty, flags: 0 };
            for ev in [Event::Press, Event::Repeat, Event::Release] {
                for ks in [&alt_l, &alt_shift_7, &alt_space] {
                    assert_eq!(
                        key_with_meta(ks, modes, ev, false),
                        None,
                        "option_as_meta=false must defer printable Alt key {:?} in kitty={kitty} ev={ev:?}",
                        ks.key
                    );
                }
            }
            // Ctrl+Alt+key and non-printable Alt+key remain active when option_as_meta=false.
            assert_eq!(
                key_with_meta(&ctrl_alt_l, modes, Event::Press, false).as_deref(),
                Some(b"\x1b[108;7u".as_slice())
            );
            assert_eq!(
                key_with_meta(&alt_left, modes, Event::Press, false).as_deref(),
                Some(b"\x1b[1;3D".as_slice())
            );
            assert_eq!(
                key_with_meta(&alt_backspace, modes, Event::Press, false).as_deref(),
                Some(b"\x1b[127;3u".as_slice())
            );
            // option_as_meta=true still sends Kitty CSI-u for Option+printable.
            assert_eq!(
                key_with_meta(&alt_l, modes, Event::Press, true).as_deref(),
                Some(b"\x1b[108;3u".as_slice())
            );
            if kitty & 2 != 0 {
                assert_eq!(
                    key_with_meta(&alt_l, modes, Event::Release, true).as_deref(),
                    Some(b"\x1b[108;3:3u".as_slice())
                );
            }
        }
    }

    #[test]
    fn kitty_alternate_key_reports_shift_letter_without_option_glyph_and_partial_kitty_shift_enter()
    {
        // macOS Option+Shift+a sets `key_char = Some("Å")` (U+00C5 = 197), not `'A'` (65).
        let mut alt_shift_a = Keystroke::parse("alt-shift-a").unwrap();
        alt_shift_a.key_char = Some("Å".to_owned());
        let mut alt_shift_7 = Keystroke::parse("alt-shift-7").unwrap();
        alt_shift_7.key_char = Some("‡".to_owned());
        let mut ctrl_shift_a = Keystroke::parse("ctrl-shift-a").unwrap();
        ctrl_shift_a.key_char = None;

        for kitty in [5, 7, 31] {
            let modes = Modes { kitty, flags: 0 };
            assert_eq!(
                key_with_meta(&alt_shift_a, modes, Event::Press, true).as_deref(),
                Some(b"\x1b[97:65;4u".as_slice()),
                "Option+Shift+a must report shifted `'A'` (65), not Option glyph `'Å'` (197)"
            );
            assert_eq!(
                key_with_meta(&alt_shift_7, modes, Event::Press, true).as_deref(),
                Some(b"\x1b[55;4u".as_slice()),
                "Option+Shift+7 must not report Option glyph `'‡'` as shifted key"
            );
            assert_eq!(
                key_with_meta(&ctrl_shift_a, modes, Event::Press, true).as_deref(),
                Some(b"\x1b[97:65;6u".as_slice()),
                "Ctrl+Shift+a must report shifted `'A'` (65) even when GPUI omits key_char"
            );
        }

        // Kitty modes without DISAMBIGUATE (1) or REPORT_ALL (8) must still treat Shift+Enter as newline, never `\r`.
        let shift_enter = Keystroke::parse("shift-enter").unwrap();
        for kitty in [2, 4, 6] {
            let modes = Modes { kitty, flags: 0 };
            assert_eq!(
                key_with_policy(
                    &shift_enter,
                    modes,
                    Event::Press,
                    krill_term::paste::InputPolicy::ByteStream,
                )
                .as_deref(),
                Some(b"\x1b\r".as_slice()),
                "kitty={kitty} must not submit Shift+Enter as bare CR"
            );
            assert_eq!(
                key_with_policy(
                    &shift_enter,
                    modes,
                    Event::Release,
                    krill_term::paste::InputPolicy::ByteStream,
                ),
                None,
                "kitty={kitty} must not leak Shift+Enter release"
            );
            assert_eq!(
                key_with_policy(
                    &shift_enter,
                    modes,
                    Event::Press,
                    krill_term::paste::InputPolicy::WindowsPi,
                )
                .as_deref(),
                Some(b"\x1b[13;2u".as_slice()),
                "WindowsPi with kitty={kitty} must keep CSI-u Shift+Enter"
            );
        }
    }
}
