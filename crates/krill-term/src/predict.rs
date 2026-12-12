//! Remote predictive local echo engine (Mosh-style optimistic typing for high-latency SSH/iroh panes).
//!
//! Framework-neutral, `#![forbid(unsafe_code)]`, and zero `RowPlanCache` invalidation: predictions
//! render as a lightweight cursor overlay in the UI layer and reconcile automatically as remote
//! screen frames arrive.
//!
//! Safety invariants:
//! - Local panes never predict.
//! - Suppressed immediately when `ALT_SCREEN` or `APP_CURSOR` is active, when IME is composing, or
//!   on paste bursts / control keys / escape sequences.
//! - Password / no-echo prompts are detected both heuristically (prompt keywords) and dynamically
//!   (unconfirmed echo strikes), suppressing prediction until Enter (`\r` / `\n`) or confirmed echo.

use std::time::{Duration, Instant};

use krill_proto::screen::Screen;
use krill_proto::term_modes::Modes;

use crate::ime::CellPoint;

/// Minimum smoothed input RTT (ms) required before `PredictMode::Auto` activates.
pub const AUTO_RTT_THRESHOLD_MS: f32 = 35.0;
/// Maximum number of speculative characters kept ahead of confirmed remote echo.
pub const MAX_PREDICTED_CHARS: usize = 64;
/// Minimum confirmation wait before declaring a predicted character timed out / unconfirmed.
const MIN_CONFIRM_TIMEOUT_MS: f32 = 250.0;
/// Maximum confirmation wait before clearing stale predictions.
const MAX_CONFIRM_TIMEOUT_MS: f32 = 2000.0;
/// Duration to suppress predictions after detecting a silent (no-echo) password prompt.
const NO_ECHO_SUPPRESS_DURATION: Duration = Duration::from_secs(30);

/// When predictive local echo is enabled on remote panes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PredictMode {
    #[default]
    Off,
    Auto,
    Always,
}

/// Visual hint applied to speculative (unconfirmed) characters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PredictStyle {
    #[default]
    Underline,
    Dim,
    None,
}

/// Overlay drawn on top of the confirmed terminal grid without mutating `Screen` or `RowPlanCache`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PredictionOverlay {
    pub origin: CellPoint,
    pub text: String,
    pub columns: usize,
    pub style: PredictStyle,
}

#[derive(Debug, Clone, Copy)]
struct PredictedChar {
    ch: char,
    sent_at: Instant,
}

/// Per-pane predictive echo state machine.
#[derive(Debug, Default)]
pub struct PredictEngine {
    origin: Option<CellPoint>,
    entries: Vec<PredictedChar>,
    no_echo_strikes: u8,
    suppressed_until: Option<Instant>,
}

impl PredictEngine {
    /// Returns whether predictive echo is currently allowed for this pane and mode.
    #[must_use]
    pub fn is_eligible(
        remote: bool,
        mode: PredictMode,
        rtt_ewma_ms: Option<f32>,
        modes: Modes,
        ime_composing: bool,
    ) -> bool {
        if !remote || ime_composing {
            return false;
        }
        if modes.contains(Modes::ALT_SCREEN) || modes.contains(Modes::APP_CURSOR) {
            return false;
        }
        match mode {
            PredictMode::Off => false,
            PredictMode::Auto => rtt_ewma_ms.is_some_and(|ms| ms >= AUTO_RTT_THRESHOLD_MS),
            PredictMode::Always => true,
        }
    }

    /// Resets all speculative characters and suppression state (e.g. session closed / switched).
    pub fn reset(&mut self) {
        self.origin = None;
        self.entries.clear();
        self.no_echo_strikes = 0;
        self.suppressed_until = None;
    }

    /// Clears only pending speculative characters while preserving no-echo suppression.
    pub fn clear_pending(&mut self) {
        self.origin = None;
        self.entries.clear();
    }

    /// Returns whether no-echo suppression is currently active.
    #[must_use]
    pub fn is_suppressed(&self, now: Instant) -> bool {
        self.suppressed_until.is_some_and(|until| now < until)
    }

    /// Feed outbound keystrokes sent to the remote PTY.
    #[expect(
        clippy::too_many_arguments,
        reason = "pure state machine takes explicit snapshot inputs without owning pane/settings"
    )]
    pub fn on_input(
        &mut self,
        bytes: &[u8],
        screen: &Screen,
        modes: Modes,
        remote: bool,
        mode: PredictMode,
        rtt_ewma_ms: Option<f32>,
        ime_composing: bool,
        now: Instant,
    ) {
        if !Self::is_eligible(remote, mode, rtt_ewma_ms, modes, ime_composing) {
            self.clear_pending();
            return;
        }
        if !screen.cursor.visible {
            self.clear_pending();
            return;
        }
        if bytes.is_empty() {
            return;
        }
        if bytes.contains(&b'\r') || bytes.contains(&b'\n') {
            self.suppressed_until = None;
            self.no_echo_strikes = 0;
            self.clear_pending();
            return;
        }
        // Reject paste bursts or escape/control sequences.
        if bytes.len() > 8 {
            self.clear_pending();
            return;
        }
        if self.is_suppressed(now) {
            return;
        }
        if looks_like_secret_prompt(screen) {
            self.suppressed_until = Some(now + NO_ECHO_SUPPRESS_DURATION);
            self.clear_pending();
            return;
        }
        for &b in bytes {
            match b {
                0x20..=0x7e => {
                    let cols = usize::from(screen.cols);
                    let lines = usize::from(screen.lines);
                    if cols < 2 || lines == 0 {
                        self.clear_pending();
                        return;
                    }
                    let cursor = CellPoint {
                        line: usize::from(screen.cursor.line),
                        column: usize::from(screen.cursor.column),
                    };
                    if cursor.line >= lines || cursor.column >= cols {
                        self.clear_pending();
                        return;
                    }
                    let origin = *self.origin.get_or_insert(cursor);
                    if origin.line != cursor.line {
                        self.origin = Some(cursor);
                        self.entries.clear();
                    }
                    let origin = self.origin.unwrap_or(cursor);
                    // Avoid predicting across right-margin wrap or beyond our bounded buffer.
                    if self.entries.len() >= MAX_PREDICTED_CHARS
                        || origin
                            .column
                            .saturating_add(self.entries.len())
                            .saturating_add(1)
                            >= cols
                    {
                        return;
                    }
                    self.entries.push(PredictedChar {
                        ch: char::from(b),
                        sent_at: now,
                    });
                }
                0x7f | 0x08 => {
                    // Safely pop our own speculative character; never guess past confirmed screen text.
                    if self.entries.pop().is_none() {
                        self.clear_pending();
                    } else if self.entries.is_empty() {
                        self.origin = None;
                    }
                }
                _ => {
                    // Any other control byte (Esc, Tab, Ctrl-*, arrows) cancels speculation cleanly.
                    self.clear_pending();
                    return;
                }
            }
        }
    }

    /// Reconcile speculative characters against an incoming authoritative remote screen frame.
    pub fn on_screen(
        &mut self,
        screen: &Screen,
        modes: Modes,
        rtt_ewma_ms: Option<f32>,
        now: Instant,
    ) {
        if !screen.cursor.visible
            || modes.contains(Modes::ALT_SCREEN)
            || modes.contains(Modes::APP_CURSOR)
        {
            self.clear_pending();
            return;
        }
        let Some(mut origin) = self.origin else {
            return;
        };
        if self.entries.is_empty() {
            self.origin = None;
            return;
        }
        let cur_line = usize::from(screen.cursor.line);
        let cur_col = usize::from(screen.cursor.column);
        if cur_line != origin.line {
            self.clear_pending();
            return;
        }
        // Consume leading predicted characters confirmed on the authoritative screen.
        let mut confirmed_any = false;
        while let Some(front) = self.entries.first().copied() {
            if cur_col <= origin.column {
                break;
            }
            let Some(row) = screen.rows.get(origin.line) else {
                break;
            };
            // Krill screens omit trailing default blank cells, so a missing cell before `cur_col` is `' '`.
            let cell_ch = row.get(origin.column).map_or(' ', |c| c.ch);
            if cell_ch == front.ch {
                self.entries.remove(0);
                origin.column = origin.column.saturating_add(1);
                confirmed_any = true;
            } else {
                // Remote screen printed something different at this position -> drop speculation immediately.
                self.clear_pending();
                return;
            }
        }
        if confirmed_any {
            self.no_echo_strikes = 0;
            self.suppressed_until = None;
        }
        if self.entries.is_empty() {
            self.origin = None;
            return;
        }
        self.origin = Some(origin);
        // If cursor moved behind our predicted origin, authoritative line edit happened.
        if cur_col < origin.column {
            self.clear_pending();
            return;
        }
        // Expire stale unconfirmed entries and detect silent (no-echo) password prompts.
        let _ = self.expire_inner(rtt_ewma_ms, now, cur_col == origin.column);
    }

    /// Expire timed-out speculative characters on a UI timer even if no remote frame arrived.
    /// Returns `true` if the visible overlay changed.
    pub fn expire(&mut self, rtt_ewma_ms: Option<f32>, now: Instant) -> bool {
        self.expire_inner(rtt_ewma_ms, now, true)
    }

    fn expire_inner(&mut self, rtt_ewma_ms: Option<f32>, now: Instant, no_advance: bool) -> bool {
        let Some(front) = self.entries.first().copied() else {
            return false;
        };
        let timeout = confirm_timeout(rtt_ewma_ms);
        if now.saturating_duration_since(front.sent_at) < timeout {
            return false;
        }
        if no_advance {
            self.no_echo_strikes = self.no_echo_strikes.saturating_add(1);
            if self.no_echo_strikes >= 2 {
                self.suppressed_until = Some(now + NO_ECHO_SUPPRESS_DURATION);
            }
        }
        self.clear_pending();
        true
    }

    /// Next instant when the oldest speculative character will expire, for scheduling a single timer.
    #[must_use]
    pub fn next_expiry(&self, rtt_ewma_ms: Option<f32>) -> Option<Instant> {
        let front = self.entries.first()?;
        Some(front.sent_at + confirm_timeout(rtt_ewma_ms))
    }

    /// Build the overlay to paint above the terminal grid, or `None` when no prediction is pending.
    #[must_use]
    pub fn overlay(&self, style: PredictStyle) -> Option<PredictionOverlay> {
        let origin = self.origin?;
        if self.entries.is_empty() {
            return None;
        }
        let text: String = self.entries.iter().map(|e| e.ch).collect();
        let columns = self.entries.len();
        Some(PredictionOverlay {
            origin,
            text,
            columns,
            style,
        })
    }
}

fn confirm_timeout(rtt_ewma_ms: Option<f32>) -> Duration {
    let ms =
        (rtt_ewma_ms.unwrap_or(80.0) * 3.0).clamp(MIN_CONFIRM_TIMEOUT_MS, MAX_CONFIRM_TIMEOUT_MS);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to finite positive 250..=2000 ms"
    )]
    Duration::from_millis(ms.round() as u64)
}

fn looks_like_secret_prompt(screen: &Screen) -> bool {
    let line = usize::from(screen.cursor.line);
    let col = usize::from(screen.cursor.column);
    let Some(row) = screen.rows.get(line) else {
        return false;
    };
    let prefix: String = row.iter().take(col).map(|c| c.ch).collect();
    let lower = prefix.trim_end().to_ascii_lowercase();
    [
        "password:",
        "passphrase",
        "passcode:",
        "pin:",
        "otp:",
        "secret:",
        "token:",
        "verification code:",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;
    use krill_proto::screen::Cell;

    fn screen_with_line(cols: u16, text: &str, cursor_col: u16) -> Screen {
        let mut s = Screen::blank(cols, 4);
        if let Some(row) = s.rows.first_mut() {
            *row = text
                .chars()
                .map(|ch| Cell {
                    ch,
                    ..Cell::default()
                })
                .collect();
        }
        s.cursor.line = 0;
        s.cursor.column = cursor_col;
        s.cursor.visible = true;
        s
    }

    #[test]
    fn eligibility_respects_remote_mode_rtt_and_terminal_modes() {
        let normal = Modes::default();
        assert!(!PredictEngine::is_eligible(
            false,
            PredictMode::Always,
            Some(200.0),
            normal,
            false
        ));
        assert!(!PredictEngine::is_eligible(
            true,
            PredictMode::Off,
            Some(200.0),
            normal,
            false
        ));
        assert!(!PredictEngine::is_eligible(
            true,
            PredictMode::Auto,
            Some(12.0),
            normal,
            false
        ));
        assert!(PredictEngine::is_eligible(
            true,
            PredictMode::Auto,
            Some(45.0),
            normal,
            false
        ));
        assert!(PredictEngine::is_eligible(
            true,
            PredictMode::Always,
            None,
            normal,
            false
        ));
        assert!(!PredictEngine::is_eligible(
            true,
            PredictMode::Always,
            Some(80.0),
            Modes {
                flags: Modes::ALT_SCREEN,
                ..Modes::default()
            },
            false
        ));
        assert!(!PredictEngine::is_eligible(
            true,
            PredictMode::Always,
            Some(80.0),
            Modes {
                flags: Modes::APP_CURSOR,
                ..Modes::default()
            },
            false
        ));
        assert!(!PredictEngine::is_eligible(
            true,
            PredictMode::Always,
            Some(80.0),
            normal,
            true
        ));
    }

    #[test]
    fn predicts_ascii_backspace_and_reconciles_incrementally() {
        let mut eng = PredictEngine::default();
        let t0 = Instant::now();
        let prompt = screen_with_line(80, "$ ", 2);
        eng.on_input(
            b"h",
            &prompt,
            Modes::default(),
            true,
            PredictMode::Auto,
            Some(80.0),
            false,
            t0,
        );
        eng.on_input(
            b"i",
            &prompt,
            Modes::default(),
            true,
            PredictMode::Auto,
            Some(80.0),
            false,
            t0 + Duration::from_millis(5),
        );
        eng.on_input(
            b"x",
            &prompt,
            Modes::default(),
            true,
            PredictMode::Auto,
            Some(80.0),
            false,
            t0 + Duration::from_millis(10),
        );
        eng.on_input(
            b"\x7f",
            &prompt,
            Modes::default(),
            true,
            PredictMode::Auto,
            Some(80.0),
            false,
            t0 + Duration::from_millis(15),
        );
        let ov = eng.overlay(PredictStyle::Underline).unwrap();
        assert_eq!(ov.origin, CellPoint { line: 0, column: 2 });
        assert_eq!(ov.text, "hi");
        assert_eq!(ov.columns, 2);

        // Remote echoes 'h' first -> overlay advances to column 3 with "i".
        let after_h = screen_with_line(80, "$ h", 3);
        eng.on_screen(
            &after_h,
            Modes::default(),
            Some(80.0),
            t0 + Duration::from_millis(60),
        );
        let ov2 = eng.overlay(PredictStyle::Dim).unwrap();
        assert_eq!(ov2.origin, CellPoint { line: 0, column: 3 });
        assert_eq!(ov2.text, "i");
        assert_eq!(ov2.style, PredictStyle::Dim);

        // Remote echoes 'i' -> overlay clears completely.
        let after_hi = screen_with_line(80, "$ hi", 4);
        eng.on_screen(
            &after_hi,
            Modes::default(),
            Some(80.0),
            t0 + Duration::from_millis(90),
        );
        assert!(eng.overlay(PredictStyle::Underline).is_none());
    }

    #[test]
    fn suppresses_password_prompt_and_no_echo_until_enter() {
        let mut eng = PredictEngine::default();
        let t0 = Instant::now();
        let pw = screen_with_line(80, "Password: ", 10);
        eng.on_input(
            b"s",
            &pw,
            Modes::default(),
            true,
            PredictMode::Always,
            Some(60.0),
            false,
            t0,
        );
        assert!(eng.overlay(PredictStyle::Underline).is_none());
        assert!(eng.is_suppressed(t0));

        // Pressing Enter lifts suppression so the next shell prompt predicts again.
        eng.on_input(
            b"\r",
            &pw,
            Modes::default(),
            true,
            PredictMode::Always,
            Some(60.0),
            false,
            t0 + Duration::from_millis(50),
        );
        assert!(!eng.is_suppressed(t0 + Duration::from_millis(50)));

        // Dynamic no-echo strike detection on an unrecognized silent prompt.
        let silent = screen_with_line(80, "Enter key: ", 11);
        for strike in 0..2_u64 {
            let at = t0 + Duration::from_secs(strike.saturating_add(1));
            eng.on_input(
                b"a",
                &silent,
                Modes::default(),
                true,
                PredictMode::Always,
                Some(60.0),
                false,
                at,
            );
            assert!(eng.overlay(PredictStyle::Underline).is_some());
            assert!(eng.expire(Some(60.0), at + Duration::from_millis(300)));
        }
        assert!(eng.is_suppressed(t0 + Duration::from_secs(3)));
    }

    #[test]
    fn hidden_cursor_clears_and_suppresses_predictions_for_inline_tui() {
        let mut eng = PredictEngine::default();
        let t0 = Instant::now();
        let visible = screen_with_line(80, "$ ", 2);
        eng.on_input(
            b"ls",
            &visible,
            Modes::default(),
            true,
            PredictMode::Always,
            Some(80.0),
            false,
            t0,
        );
        assert!(eng.overlay(PredictStyle::Underline).is_some());

        // Inline TUI hides cursor via DECTCEM (`CSI ? 25 l`) without entering `ALT_SCREEN`:
        // `on_screen` must immediately clear pending predictions.
        let mut hidden = visible.clone();
        hidden.cursor.visible = false;
        eng.on_screen(
            &hidden,
            Modes::default(),
            Some(80.0),
            t0 + Duration::from_millis(10),
        );
        assert!(
            eng.overlay(PredictStyle::Underline).is_none(),
            "hidden-cursor screen update must clear pending predictive echo"
        );

        // Keystrokes while cursor is hidden must never populate speculative predictions.
        eng.on_input(
            b"claude",
            &hidden,
            Modes::default(),
            true,
            PredictMode::Always,
            Some(80.0),
            false,
            t0 + Duration::from_millis(20),
        );
        assert!(
            eng.overlay(PredictStyle::Underline).is_none(),
            "hidden-cursor TUI input must not create speculative overlay"
        );

        // Even if a prediction existed right before cursor turned hidden before `on_input`,
        // `on_input` clears it cleanly.
        eng.on_input(
            b"x",
            &visible,
            Modes::default(),
            true,
            PredictMode::Always,
            Some(80.0),
            false,
            t0 + Duration::from_millis(30),
        );
        assert!(eng.overlay(PredictStyle::Underline).is_some());
        eng.on_input(
            b"y",
            &hidden,
            Modes::default(),
            true,
            PredictMode::Always,
            Some(80.0),
            false,
            t0 + Duration::from_millis(35),
        );
        assert!(eng.overlay(PredictStyle::Underline).is_none());
    }
}
