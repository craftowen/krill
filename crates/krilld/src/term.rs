//! 터미널 엔진 경계. `alacritty_terminal`(ARCHITECTURE §4, 0.26 버전 핀)은 이 모듈 밖으로 새지 않는다.
//!
//! 엔진을 바꾸거나 MK-006의 좁은 포크(잠정 결정)를 되돌리면 이 파일만 다시 쓴다.
//!
//! # 질의 응답 (MK-020, 응답 주체 표는 비공개 MK-008 스파이크 기록 §2)
//!
//! - alacritty가 내는 응답 이벤트를 질의 순서 그대로 모아 한 문자열로 돌려준다. 세 에이전트 모두 DA1을 질의 묶음의
//!   센티널로 쓰므로 순서가 바뀌면 안 된다(MK-008 결정 5).
//! - `PtyWrite`(DA1·DA2·DSR 5/6·kitty `CSI ?u`·DECRQM·`CSI 18t`)는 그대로, `ColorRequest`는 OSC 4 팔레트
//!   변경을 반영하되 기본 전경·배경·커서는 실제 화면의 [`Appearance`] 테마로 답한다.
//!   `TextAreaSizeRequest`(`CSI 14t`)는 셀 픽셀 크기를 받았을 때만 답한다.
//!   OSC 52 읽기는 답하지 않는다(보안). OSC 52 쓰기는 [`Feed::Live`]만 [`Engine::clipboard`]에 남겨 앱에 알린다(MK-033). 나머지(XTVERSION·XTGETTCAP·OSC 13~19·kitty 그래픽·OSC 99·1337·7501)는
//!   alacritty가 이벤트를 내지 않아 자연히 무응답이다.
//! - alacritty가 모르는 모드 2031(색 구성 알림)은 원본 바이트를 작은 vte 파서로 따로 훑어 추적한다.
//!   `CSI ?2031$p`에 alacritty가 내는 "미인식"(`0`) 응답을 그 질의 시점의 상태로 바꾸고, 테마가 바뀌면
//!   [`Engine::scheme_notice`]로 `CSI ?997;Nn`을 만든다(MK-008 결정 4). `CSI ?996n`(선택, 보낸 에이전트 없음)은 넣지 않았다.
//! - [`Feed::Replay`]로 넣은 바이트의 질의에는 아무것도 답하지 않는다.
//!
//! # 화면 부가 정보 (OWE-490)
//!
//! 창 제목(OSC 0·2, 제목 스택 포함)과 벨은 alacritty 이벤트로 받아 엔진이 들고, [`Engine::screen`]이 화면과 함께 뜬다.
//! 벨은 [`Feed::Live`]만 센다(재생한 바이트의 벨은 이미 울렸다). OSC 4로 바꾼 팔레트 0~255는 칸 색을 RGB로 풀어
//! 보낸다(앱은 테마로 색을 풀기 때문). OSC 10·11·12 변경은 지원하지 않으며 질의도 실제 화면 테마로 답한다.
//!
//! 셸이 알리는 현재 디렉터리(OSC 7 `file://host/path`, Windows Terminal식 OSC 9;9 `"C:\path"`)도 alacritty가
//! 버리므로 같은 곁 파서가 본다([`Engine::cwd`]). 프로세스 cwd를 읽지 못하는 Windows의 세션 cwd가 이것이다.

/// Printed text from a bounded native CLI output slice; ANSI control/OSC payloads are omitted.
/// This is command confirmation evidence, never a substitute for the current screen/cursor guards.
pub(crate) fn printed_text(bytes: &[u8]) -> String {
    struct Text(String);
    impl Perform for Text {
        fn print(&mut self, c: char) {
            self.0.push(c);
        }
        fn execute(&mut self, byte: u8) {
            if byte == b'\n' || byte == b'\r' {
                self.0.push(' ');
            }
        }
    }
    let mut text = Text(String::new());
    Parser::new().advance(&mut text, bytes);
    text.0
}

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Instant;

use alacritty_terminal::Term;
use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::{Charsets, Cursor as ACursor, Dimensions, Grid, Row};
use alacritty_terminal::index::Line;
use alacritty_terminal::term::cell::{Cell as ACell, Flags as AFlags};
use alacritty_terminal::term::color::{COUNT, Colors};
use alacritty_terminal::term::{Config, Osc52, TermMode};
use alacritty_terminal::vte::ansi::{
    self, CharsetIndex, CursorShape as AShape, NamedColor, Processor, StdSyncHandler,
};
use alacritty_terminal::vte::{Params, Parser, Perform};
use krill_proto::clipboard::MAX_CLIPBOARD;
use krill_proto::holder::WinSize;
use krill_proto::screen::{
    Cell, Color, Cursor, CursorShape, CursorStyle, Flags, Link, MAX_COLS, MAX_LINES, MAX_TITLE,
    MAX_URI, MAX_ZEROWIDTH, Screen,
};
use krill_proto::theme::{Rgb, Theme};

use crate::appearance::Appearance;

/// 핫 스크롤백 행 수의 고정 상한이자 기본값(ARCHITECTURE §4, AGENTS 메모리 예산). 넘는 행은 세그먼트(MK-024)가 맡는다.
/// [`Engine::with_history`]로 더 작게 둘 수는 있어도 이보다 크게 둘 수는 없다.
pub const HOT_LINES: usize = 1_000;
/// 출력 버스트가 멈춘 뒤 유휴 정리([`Engine::quiesce_post_burst`])를 돌릴 때까지의 슬라이딩 대기 시간.
/// 버스트 도중 매번 grid 캐시를 잘라 재할당하는 스래시를 막고, 활성·강등 세션 모두 버스트 뒤 메모리를 반납한다.
pub(crate) const POST_BURST_QUIESCE: std::time::Duration = std::time::Duration::from_secs(1);

/// Maximum OSC payload bytes passed to the main terminal parser (`1 MiB` comfortably
/// accommodates `MAX_CLIPBOARD` = 512 KiB base64 OSC 52 ≈ 699 KiB + framing while bounding
/// iTerm2 OSC 1337 inline images and runaway OSC 52).
const MAX_OSC_BYTES: usize = 1024 * 1024;
/// Maximum OSC payload bytes passed to the sideband `RawScan` parser (which only inspects
/// short OSC 7 / 9;9 / 7501 / 7577 markers).
const MAX_SCAN_OSC_BYTES: usize = 16 * 1024;
/// Any OSC larger than 4 KiB marks the parser for Ground-state recreation on quiesce/demote
/// so `vte::Parser.osc_raw` releases its peak Vec capacity back to 0 bytes.
const LARGE_OSC_RESET_THRESHOLD: usize = 4 * 1024;

/// No-op VTE handler/performer used to abort an overflowing OSC via `0x18` (CAN) without
/// dispatching truncated payload bytes to `Term` or `RawScan`.
struct DropOsc;

impl ansi::Handler for DropOsc {}
impl Perform for DropOsc {}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum OscGuardState {
    #[default]
    Ground,
    Escape,
    EscapeIntermediate,
    Osc {
        len: usize,
    },
    /// Overflowed OSC: discarding payload bytes until BEL / ST / C1 ST / CAN / SUB.
    OscDrop,
    /// Saw `ESC` inside `OscDrop`; a following `\` closes ST silently, anything else resumes `Escape`.
    OscDropEsc,
}

/// Zero-allocation streaming byte-state guard that bounds `vte::Parser.osc_raw` memory
/// without modifying `vendor/vte`.
#[derive(Clone, Copy)]
struct OscGuard {
    state: OscGuardState,
    cap: usize,
    oversized: bool,
}

impl OscGuard {
    const fn new(cap: usize) -> Self {
        Self {
            state: OscGuardState::Ground,
            cap,
            oversized: false,
        }
    }

    const fn is_ground(&self) -> bool {
        matches!(self.state, OscGuardState::Ground)
    }

    /// Streams `bytes` through `emit`: `Some(slice)` forwards bytes and returns how many
    /// were consumed; `None` aborts an OSC that exceeded `self.cap`. Stops early if `emit`
    /// consumes fewer bytes than offered (e.g. `RawScan` stop markers) and returns the exact
    /// number of input bytes consumed from `bytes`.
    fn filter(&mut self, bytes: &[u8], mut emit: impl FnMut(Option<&[u8]>) -> usize) -> usize {
        if self.is_ground() && !bytes.contains(&0x1b) {
            return emit(Some(bytes));
        }
        let mut i = 0;
        while i < bytes.len() {
            match self.state {
                OscGuardState::Ground => {
                    let rest = bytes.get(i..).unwrap_or_default();
                    let next_esc = rest.iter().position(|&b| b == 0x1b);
                    let end = next_esc.map_or(rest.len(), |pos| pos + 1);
                    let slice = rest.get(..end).unwrap_or_default();
                    let consumed = emit(Some(slice));
                    i += consumed;
                    if consumed < slice.len() {
                        return i;
                    }
                    if next_esc.is_some() {
                        self.state = OscGuardState::Escape;
                    }
                }
                OscGuardState::Escape => {
                    let Some(&byte) = bytes.get(i) else { break };
                    let consumed = emit(Some(std::slice::from_ref(&byte)));
                    i += consumed;
                    if consumed == 0 {
                        return i;
                    }
                    match byte {
                        0x5d => self.state = OscGuardState::Osc { len: 0 },
                        0x20..=0x2f => self.state = OscGuardState::EscapeIntermediate,
                        0x1b | 0x00..=0x17 | 0x19 | 0x1c..=0x1f | 0x7f..=0xff => {}
                        _ => self.state = OscGuardState::Ground,
                    }
                }
                OscGuardState::EscapeIntermediate => {
                    let Some(&byte) = bytes.get(i) else { break };
                    let consumed = emit(Some(std::slice::from_ref(&byte)));
                    i += consumed;
                    if consumed == 0 {
                        return i;
                    }
                    match byte {
                        0x1b => self.state = OscGuardState::Escape,
                        0x20..=0x2f | 0x00..=0x17 | 0x19 | 0x1c..=0x1f | 0x7f..=0xff => {}
                        _ => self.state = OscGuardState::Ground,
                    }
                }
                OscGuardState::Osc { mut len } => {
                    let start = i;
                    let mut hit_overflow = false;
                    let mut next_state = None;
                    while let Some(&byte) = bytes.get(i) {
                        match byte {
                            0x07 | 0x18 | 0x1a => {
                                if len > LARGE_OSC_RESET_THRESHOLD {
                                    self.oversized = true;
                                }
                                i += 1;
                                next_state = Some(OscGuardState::Ground);
                                break;
                            }
                            0x1b => {
                                if len > LARGE_OSC_RESET_THRESHOLD {
                                    self.oversized = true;
                                }
                                i += 1;
                                next_state = Some(OscGuardState::Escape);
                                break;
                            }
                            0x00..=0x06 | 0x08..=0x17 | 0x19 | 0x1c..=0x1f => {
                                i += 1;
                            }
                            _ => {
                                if len >= self.cap {
                                    hit_overflow = true;
                                    self.oversized = true;
                                    break;
                                }
                                len += 1;
                                i += 1;
                            }
                        }
                    }
                    if i > start {
                        let slice = bytes.get(start..i).unwrap_or_default();
                        let consumed = emit(Some(slice));
                        if consumed < slice.len() {
                            // Rare stop inside OSC; advance state conservatively and return.
                            self.state = OscGuardState::Osc { len };
                            return start + consumed;
                        }
                    }
                    if hit_overflow {
                        emit(None);
                        // Discard the overflowing byte and enter OscDrop.
                        i += 1;
                        self.state = OscGuardState::OscDrop;
                    } else if let Some(state) = next_state {
                        self.state = state;
                    } else {
                        if len > LARGE_OSC_RESET_THRESHOLD {
                            self.oversized = true;
                        }
                        self.state = OscGuardState::Osc { len };
                    }
                }
                OscGuardState::OscDrop => {
                    let rest = bytes.get(i..).unwrap_or_default();
                    let Some(pos) = rest
                        .iter()
                        .position(|&b| matches!(b, 0x07 | 0x18 | 0x1a | 0x1b | 0x9c))
                    else {
                        return bytes.len();
                    };
                    let term_byte = rest.get(pos).copied().unwrap_or(0x07);
                    i += pos + 1;
                    self.state = if term_byte == 0x1b {
                        OscGuardState::OscDropEsc
                    } else {
                        OscGuardState::Ground
                    };
                }
                OscGuardState::OscDropEsc => {
                    let Some(&byte) = bytes.get(i) else { break };
                    if byte == b'\\' {
                        // Consume ST (`ESC \`) silently and return to Ground.
                        i += 1;
                        self.state = OscGuardState::Ground;
                        continue;
                    }
                    // Not ST: forward the pending `ESC` to the parser and reprocess `byte` in Escape.
                    let esc_consumed = emit(Some(&[0x1b]));
                    if esc_consumed == 0 {
                        return i;
                    }
                    self.state = OscGuardState::Escape;
                }
            }
        }
        i
    }
}

/// 모드 2031(Contour 색 구성 알림).
const SCHEME_MODE: u16 = 2031;
/// alacritty 0.26이 `CSI ?2031$p`에 내는 응답(모르는 모드 = 0).
const SCHEME_RQM_UNKNOWN: &str = "\x1b[?2031;0$y";

/// 엔진에 넣는 바이트의 출처.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Feed {
    /// PTY에서 지금 읽은 바이트. 질의에 답한다.
    Live,
    /// 이미 처리했던 바이트를 다시 넣는다(키프레임 복원·세그먼트 재구성). 그때 응답은 이미 나갔으니 답하지 않는다.
    Replay,
}

/// alacritty 이벤트를 발생 순서대로 엔진에 넘긴다.
#[derive(Clone)]
struct Events(Sender<Event>);

impl EventListener for Events {
    fn send_event(&self, event: Event) {
        // 받는 쪽(Engine)이 Term보다 먼저 사라지지 않으므로 실패하지 않는다.
        self.0.send(event).ok();
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum StopReason {
    #[default]
    None,
    Before2J,
    BeforeClear,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum ClearTrack {
    #[default]
    None,
    After2J,
    Cleared,
    ClearedAfter2J,
}

impl ClearTrack {
    fn break_2j(&mut self) {
        if matches!(self, Self::After2J) {
            *self = Self::None;
        }
    }

    fn is_cleared(self) -> bool {
        matches!(self, Self::Cleared | Self::ClearedAfter2J)
    }

    fn is_after_2j(self) -> bool {
        matches!(self, Self::After2J | Self::ClearedAfter2J)
    }
}

/// Structured program status announced via OSC 7501; see [`parse_osc_7501`] for the forms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OscStatus {
    pub state: krill_proto::control::AgentState,
    pub detail: Option<String>,
}

enum OscStatusUpdate {
    Clear,
    Set(OscStatus),
}

/// alacritty가 버리는 것을 원본 바이트에서 따로 본다: 모드 2031 상태와 셸의 cwd 보고, OSC 7501·7577.
#[derive(Default)]
struct RawScan {
    on: bool,
    alt: bool,
    clear: ClearTrack,
    stop: StopReason,
    /// alacritty가 아직 답하지 않은 `CSI ?2031$p`마다 질의 시점의 상태. DEC 2026 sync 안의 질의는 alacritty가
    /// 구간이 끝날 때 답하므로 큐로 둔다.
    asked: VecDeque<bool>,
    /// 마지막으로 보고된 절대 경로 cwd.
    cwd: Option<PathBuf>,
    /// Last OSC 7501 program status update seen during the current `feed()` call.
    osc_status_update: Option<OscStatusUpdate>,
    /// Last OSC 7577 program resume argv update seen during the current `feed()` call.
    osc_resume_update: Option<krill_proto::agent::rules::OscResumeUpdate>,
}

impl Perform for RawScan {
    fn print(&mut self, _c: char) {
        self.clear.break_2j();
    }

    fn execute(&mut self, _byte: u8) {
        self.clear.break_2j();
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        if ignore {
            return;
        }
        let mut modes = params.iter().map(|p| p.first().copied());
        match (action, intermediates) {
            ('h' | 'l', [b'?']) => {
                for mode in modes.flatten() {
                    if mode == SCHEME_MODE {
                        self.on = action == 'h';
                    } else if mode == 1049 {
                        self.alt = action == 'h';
                        self.clear.break_2j();
                    } else if mode == 2026 && action == 'l' && self.clear.is_cleared() {
                        self.stop = StopReason::BeforeClear;
                    }
                }
            }
            // alacritty처럼 첫 번째 인자만 본다.
            ('p', [b'?', b'$']) if modes.next() == Some(Some(SCHEME_MODE)) => {
                self.asked.push_back(self.on);
            }
            ('J', []) if !self.alt => {
                match params
                    .iter()
                    .next()
                    .and_then(|p| p.first().copied())
                    .unwrap_or(0)
                {
                    3 => {
                        self.clear = if self.clear.is_after_2j() {
                            ClearTrack::ClearedAfter2J
                        } else {
                            ClearTrack::Cleared
                        };
                        self.stop = StopReason::BeforeClear;
                    }
                    2 => {
                        if self.clear == ClearTrack::None {
                            self.clear = ClearTrack::After2J;
                            self.stop = StopReason::Before2J;
                        }
                    }
                    _ => {
                        self.clear.break_2j();
                    }
                }
            }
            ('H' | 'f', []) => {}
            _ => {
                self.clear.break_2j();
            }
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], _ignore: bool, byte: u8) {
        if byte == b'c' && intermediates.is_empty() {
            self.on = false; // RIS
            self.alt = false;
            self.clear = if self.clear.is_after_2j() {
                ClearTrack::ClearedAfter2J
            } else {
                ClearTrack::Cleared
            };
            self.stop = StopReason::BeforeClear;
        } else {
            self.clear.break_2j();
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], _bell_terminated: bool) {
        match params {
            [b"7501", rest @ ..] => {
                if let Some(update) = parse_osc_7501(rest) {
                    self.osc_status_update = Some(update);
                }
                return;
            }
            [b"7577", rest @ ..] => {
                if let Some(update) = krill_proto::agent::rules::parse_osc_resume_payload(rest) {
                    self.osc_resume_update = Some(update);
                }
                return;
            }
            _ => {}
        }
        let cwd = match params {
            [b"7", rest @ ..] => file_url_path(&rest.join(&b';')),
            [b"9", b"9", rest @ ..] => {
                let raw = rest.join(&b';');
                let path = raw
                    .strip_prefix(b"\"")
                    .and_then(|p| p.strip_suffix(b"\""))
                    .unwrap_or(&raw);
                std::str::from_utf8(path).ok().map(PathBuf::from)
            }
            _ => None,
        };
        // 원격 셸(ssh)이 보낸 경로처럼 이 OS에서 절대 경로가 아니면 버린다.
        // ponytail: 호스트 이름은 대조하지 않는다. 원격 경로가 우연히 로컬 절대 경로 꼴이면(macOS·Linux 간) 받아들인다.
        if let Some(cwd) = cwd.filter(|p| p.is_absolute()) {
            self.cwd = Some(cwd);
        }
    }

    fn terminated(&self) -> bool {
        self.stop != StopReason::None
    }
}

/// `file://host/path`의 경로(퍼센트 디코딩). Windows는 `/C:/x`를 `C:/x`로 둔다.
fn file_url_path(url: &[u8]) -> Option<PathBuf> {
    let rest = url.strip_prefix(b"file://")?;
    let path = rest.get(rest.iter().position(|&b| b == b'/')?..)?;
    let mut out = Vec::with_capacity(path.len());
    let mut bytes = path.iter();
    while let Some(&b) = bytes.next() {
        if b == b'%' {
            let hex = [*bytes.next()?, *bytes.next()?];
            out.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            out.push(b);
        }
    }
    let path = String::from_utf8(out).ok()?;
    #[cfg(windows)]
    let path = match path.as_bytes() {
        [b'/', drive, b':', ..] if drive.is_ascii_alphabetic() => path.get(1..)?.to_owned(),
        _ => path,
    };
    Some(PathBuf::from(path))
}

/// 엔진이 실제로 쓰는 최소 열 수. 1열은 alacritty 0.26 `shrink_columns`가 끝나지 않는다:
/// 너비가 1이면 앞에 남은 wide 문자 하나가 매 반복에서 잘린 쪽 맨 앞으로 돌아가 같은 상태가
/// 반복된다(OWE-495). wide 문자는 2칸이 필요하므로 하한을 2로 둔다(포크 없이 우회).
/// [`Engine::new`]·[`Engine::resize`]가 모두 [`Dims`]를 거치므로 재생 경로도 함께 막힌다.
pub(crate) const MIN_COLS: u16 = 2;

/// 창 크기를 엔진·PTY가 감당하는 범위로 자른다(K-01). 상한은 와이어 상한
///([`MAX_COLS`]×[`MAX_LINES`], CLI·attach 검증과 같은 값)이다. 상한이 없으면
///세션 안 `stty`나 daemon `Create`의 거대 winsize가 재기동 때 그대로 Term에 들어가
///수백 MB를 할당하고 abort·jetsam 재기동 루프가 된다. 모든 엔진 진입은 [`Dims`]를
///거치고, PTY 크기(세션 생성·재기동·리사이즈)는 호출자가 이 함수로 자른다.
pub(crate) fn clamp_size(size: WinSize) -> WinSize {
    WinSize {
        cols: size.cols.clamp(MIN_COLS, MAX_COLS),
        rows: size.rows.clamp(1, MAX_LINES),
    }
}

struct Dims(WinSize);

impl Dimensions for Dims {
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }

    fn screen_lines(&self) -> usize {
        usize::from(clamp_size(self.0).rows)
    }

    fn columns(&self) -> usize {
        usize::from(clamp_size(self.0).cols)
    }
}

/// 세션 하나의 화면 상태: Term + vte 파서(DEC 2026 sync 버퍼 포함) + 질의 응답 상태.
pub(crate) struct Engine {
    term: Term<Events>,
    parser: Processor<StdSyncHandler>,
    events: Receiver<Event>,
    scan: Parser,
    scheme: RawScan,
    parser_osc: OscGuard,
    scan_osc: OscGuard,
    cli_boundary: crate::cli::Boundary,
    /// 강등이 풀렸을 때의 핫 스크롤백 행 수(≤ [`HOT_LINES`]).
    hot: usize,
    /// 강등 중인지 여부.
    demoted: bool,
    /// 출력 버스트가 잦아든 뒤 grid 캐시·sync 버퍼·과대 OSC 파서를 정리할 슬라이딩 시각.
    trim_at: Option<Instant>,
    /// 강등(`demote`)이나 자식이 보낸 `CSI 3 J`·`RIS` 직전의 핫 스크롤백(최신 행부터, 행별 RLE postcard).
    parked_hot: VecDeque<Box<[u8]>>,
    /// Grid history before CSI 2 J, kept through an immediately following clear.
    pre_2j_hot: Option<Vec<Vec<Cell>>>,
    /// Grid history pushed during CSI 2 J while demoted, deferred until either a following
    /// CSI 3 J / RIS discards it or non-clear output commits it to `parked_hot`.
    post_2j_hot: Option<Vec<Vec<Cell>>>,
    /// 창 제목(OSC 0·2). [`MAX_TITLE`]에서 자른다.
    title: String,
    /// 살아 있는 바이트([`Feed::Live`])로 울린 벨 수.
    bells: u64,
    /// 살아 있는 바이트로 받은 OSC 52 쓰기 수와 마지막 값(MK-033).
    clips: u64,
    clip: String,
    /// Live OSC 7501 program status signal and monotonic update sequence.
    osc_status: Option<OscStatus>,
    osc_status_seq: u64,
    /// Live OSC 7577 validated program resume argv and monotonic update sequence.
    osc_resume_argv: Option<Vec<String>>,
    osc_resume_seq: u64,
}

/// Parse OSC 7501 payload: the published form (`state=<state>:key=value:…`) or the
/// `;`-separated one (`<state>[;detail=<msg>]`).
/// Queries (`?`) and unrecognized tokens return `None` silently.
fn parse_osc_7501(params: &[&[u8]]) -> Option<OscStatusUpdate> {
    use krill_proto::control::MAX_TITLE_TEXT;
    match params {
        [] => return Some(OscStatusUpdate::Clear),
        [pairs] if pairs.contains(&b':') => return parse_program_status(pairs),
        _ => {}
    }
    let mut raw_state: Option<&str> = None;
    let mut detail: Option<String> = None;
    for (idx, part) in params.iter().enumerate() {
        let text = std::str::from_utf8(part).ok()?.trim();
        if idx == 0 && text == "?" {
            return None;
        }
        if let Some((k, v)) = text.split_once('=') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            match key.as_str() {
                "state" | "status" => raw_state = Some(val),
                "detail" | "message" | "msg" | "error" if !val.is_empty() => {
                    let clean = krill_proto::screen::sanitize_title_max(val, MAX_TITLE_TEXT);
                    if !clean.is_empty() {
                        detail = Some(clean);
                    }
                }
                _ => {}
            }
        } else if idx == 0 {
            raw_state = Some(text);
        } else if detail.is_none() && !text.is_empty() {
            let clean = krill_proto::screen::sanitize_title_max(text, MAX_TITLE_TEXT);
            if !clean.is_empty() {
                detail = Some(clean);
            }
        }
    }
    osc_status_update(raw_state?, detail)
}

/// One Program Status Protocol report, `key=value` pairs joined by `:`
/// (<https://www.superlogical.com/rex/docs/build/program-status>). A malformed pair is skipped;
/// a message that does not decode to plain text discards the report.
fn parse_program_status(pairs: &[u8]) -> Option<OscStatusUpdate> {
    /// The protocol's limit for an encoded `msg`.
    const MAX_MSG: usize = 2732;
    let (mut state, mut kind, mut msg) = (None, None, None);
    for pair in pairs.split(|b| *b == b':') {
        let Some((key, value)) = std::str::from_utf8(pair)
            .ok()
            .and_then(|pair| pair.split_once('='))
        else {
            continue;
        };
        let value = value.trim();
        if !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.,+/=-".contains(&b))
        {
            continue;
        }
        match key.trim() {
            "state" => state = Some(value),
            "kind" => kind = Some(value),
            "msg" => msg = Some(value),
            // A terminal holds one status here, so only the root record is kept.
            "id" => return None,
            _ => {}
        }
    }
    let msg = match msg {
        Some(msg) if msg.len() > MAX_MSG => return None,
        Some(msg) => {
            let text = String::from_utf8(crate::voice::bridge::base64_decode(msg).ok()?).ok()?;
            if text.chars().any(char::is_control) {
                return None;
            }
            let max = krill_proto::control::MAX_TITLE_TEXT;
            Some(krill_proto::screen::sanitize_title_max(&text, max)).filter(|t| !t.is_empty())
        }
        None => None,
    };
    match (state?, kind) {
        ("blocked", Some("question" | "auth")) => osc_status_update("waiting", msg),
        // The detail of a finished turn is shown as its error, so only a failure carries one.
        (state @ ("idle" | "done"), _) => osc_status_update(state, None),
        (state @ ("working" | "blocked" | "error" | "clear"), _) => osc_status_update(state, msg),
        _ => None,
    }
}

fn osc_status_update(state: &str, detail: Option<String>) -> Option<OscStatusUpdate> {
    use krill_proto::control::AgentState;
    match state.trim().to_ascii_lowercase().as_str() {
        "" | "clear" | "reset" | "none" => Some(OscStatusUpdate::Clear),
        "working" | "busy" | "running" => Some(OscStatusUpdate::Set(OscStatus {
            state: AgentState::Working,
            detail,
        })),
        "done" | "idle" | "ready" => Some(OscStatusUpdate::Set(OscStatus {
            state: AgentState::Done,
            detail,
        })),
        "blocked" | "permission" => Some(OscStatusUpdate::Set(OscStatus {
            state: AgentState::Blocked,
            detail,
        })),
        "waiting" | "question" | "input" => Some(OscStatusUpdate::Set(OscStatus {
            state: AgentState::Waiting,
            detail,
        })),
        "error" | "failed" => Some(OscStatusUpdate::Set(OscStatus {
            state: AgentState::Done,
            detail: Some(detail.unwrap_or_else(|| "Program reported error".to_owned())),
        })),
        _ => None,
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct PackedRun {
    fg: Color,
    bg: Color,
    underline: Color,
    flags: Flags,
    text: String,
    zw: Vec<(u16, Vec<char>)>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct PackedRow {
    len: u16,
    runs: Vec<PackedRun>,
}

fn pack_row(row: &[Cell]) -> Option<Box<[u8]>> {
    let len = u16::try_from(row.len()).ok()?;
    let end = row
        .iter()
        .rposition(|c| *c != Cell::default())
        .map_or(0, |i| i + 1);
    let slice = row.get(..end)?;
    let mut runs: Vec<PackedRun> = Vec::new();
    let mut offset_in_run: u16 = 0;
    let mut i = 0;
    while let Some(c) = slice.get(i) {
        let base_flags = Flags(c.flags.0 & !(Flags::WIDE.0 | Flags::SPACER.0));
        let paired_wide = c.ch != '\0'
            && c.flags.contains(Flags::WIDE)
            && !c.flags.contains(Flags::SPACER)
            && slice.get(i + 1).is_some_and(|next| {
                next.ch == ' '
                    && next.zerowidth.is_empty()
                    && next.fg == c.fg
                    && next.bg == c.bg
                    && next.underline == c.underline
                    && next.flags == Flags(base_flags.0 | Flags::SPACER.0)
            });
        let run_flags = if paired_wide { base_flags } else { c.flags };
        let same = runs.last().is_some_and(|r| {
            r.fg == c.fg && r.bg == c.bg && r.underline == c.underline && r.flags == run_flags
        });
        if !same {
            runs.push(PackedRun {
                fg: c.fg,
                bg: c.bg,
                underline: c.underline,
                flags: run_flags,
                text: String::new(),
                zw: Vec::new(),
            });
            offset_in_run = 0;
        }
        if let Some(run) = runs.last_mut() {
            run.text.push(c.ch);
            if !c.zerowidth.is_empty() {
                run.zw.push((offset_in_run, c.zerowidth.clone()));
            }
            offset_in_run = offset_in_run.saturating_add(1);
            if paired_wide {
                run.text.push('\0');
                offset_in_run = offset_in_run.saturating_add(1);
                i += 2;
                continue;
            }
        }
        i += 1;
    }
    postcard::to_stdvec(&PackedRow { len, runs })
        .ok()
        .map(Vec::into_boxed_slice)
}

fn unpack_row(bytes: &[u8]) -> Option<Vec<Cell>> {
    let packed = postcard::from_bytes::<PackedRow>(bytes).ok()?;
    let mut out = Vec::with_capacity(usize::from(packed.len));
    for run in packed.runs {
        let mut zw_iter = run.zw.into_iter().peekable();
        let mut chars = run.text.chars().enumerate().peekable();
        while let Some((idx, ch)) = chars.next() {
            let idx_u16 = u16::try_from(idx).unwrap_or(u16::MAX);
            let zerowidth = if zw_iter.peek().is_some_and(|(at, _)| *at == idx_u16) {
                zw_iter.next().map_or_else(Vec::new, |(_, zw)| zw)
            } else {
                Vec::new()
            };
            if !run.flags.contains(Flags::WIDE)
                && !run.flags.contains(Flags::SPACER)
                && chars.peek().is_some_and(|(_, next_ch)| *next_ch == '\0')
            {
                chars.next();
                out.push(Cell {
                    ch,
                    zerowidth,
                    fg: run.fg,
                    bg: run.bg,
                    underline: run.underline,
                    flags: Flags(run.flags.0 | Flags::WIDE.0),
                });
                out.push(Cell {
                    ch: ' ',
                    zerowidth: Vec::new(),
                    fg: run.fg,
                    bg: run.bg,
                    underline: run.underline,
                    flags: Flags(run.flags.0 | Flags::SPACER.0),
                });
            } else {
                out.push(Cell {
                    ch,
                    zerowidth,
                    fg: run.fg,
                    bg: run.bg,
                    underline: run.underline,
                    flags: run.flags,
                });
            }
        }
    }
    out.resize_with(usize::from(packed.len), Cell::default);
    Some(out)
}

impl Engine {
    pub(crate) fn new(size: WinSize) -> Self {
        Self::with_history(size, HOT_LINES)
    }

    /// 스크롤백 상한을 `history`행으로 둔 엔진. [`HOT_LINES`]를 넘으면 [`HOT_LINES`]로 자른다(메모리 예산).
    pub(crate) fn with_history(size: WinSize, history: usize) -> Self {
        let hot = history.min(HOT_LINES);
        let (tx, events) = mpsc::channel();
        let mut parser = Processor::new();
        // Release vte's eager 2 MiB DEC 2026 sync buffer until a session actually enters sync mode.
        parser.mk_trim_sync_buffer();
        Self {
            term: Term::new(config(hot), &Dims(size), Events(tx)),
            parser,
            events,
            scan: Parser::new(),
            scheme: RawScan::default(),
            parser_osc: OscGuard::new(MAX_OSC_BYTES),
            scan_osc: OscGuard::new(MAX_SCAN_OSC_BYTES),
            cli_boundary: crate::cli::Boundary::default(),
            hot,
            demoted: false,
            trim_at: None,
            parked_hot: VecDeque::new(),
            pre_2j_hot: None,
            post_2j_hot: None,
            title: String::new(),
            bells: 0,
            clips: 0,
            clip: String::new(),
            osc_status: None,
            osc_status_seq: 0,
            osc_resume_argv: None,
            osc_resume_seq: 0,
        }
    }

    fn advance_scan(&mut self, rest: &[u8]) -> usize {
        let scan = &mut self.scan;
        let scheme = &mut self.scheme;
        self.scan_osc.filter(rest, |event| {
            if let Some(slice) = event {
                scan.advance_until_terminated(scheme, slice)
            } else {
                scan.advance(&mut DropOsc, &[0x18]);
                0
            }
        })
    }

    fn advance_parser(&mut self, bytes: &[u8]) {
        let parser = &mut self.parser;
        let term = &mut self.term;
        self.parser_osc.filter(bytes, |event| {
            if let Some(slice) = event {
                parser.advance(term, slice);
                slice.len()
            } else {
                if parser.sync_timeout().sync_timeout().is_none() {
                    parser.advance(&mut DropOsc, &[0x18]);
                } else {
                    parser.advance(term, &[0x18]);
                }
                0
            }
        });
    }

    fn maybe_reset_oversized_parsers(&mut self) {
        if self.parser_osc.oversized && self.parser.mk_is_quiescent() {
            let preceding = self.parser.mk_preceding_char();
            let mut fresh = Processor::new();
            fresh.mk_trim_sync_buffer();
            if let Some(ch) = preceding {
                let mut buf = [0u8; 4];
                fresh.advance(&mut DropOsc, ch.encode_utf8(&mut buf).as_bytes());
            }
            self.parser = fresh;
            self.parser_osc.oversized = false;
        }
        if self.scan_osc.oversized && self.scan.mk_is_ground() {
            self.scan = Parser::new();
            self.scan_osc.oversized = false;
        }
    }

    /// 바이트를 처리하고, 그 안의 질의에 대한 응답(PTY에 쓸 바이트)을 질의 순서대로 돌려준다.
    pub(crate) fn feed(&mut self, bytes: &[u8], feed: Feed, look: &Appearance) -> String {
        self.cli_boundary.advance(bytes);
        let temp_hot = feed == Feed::Live && self.demoted && self.hot > 0 && !bytes.is_empty();
        if temp_hot {
            self.term.set_options(config(self.hot));
        }
        // RawScan only observes escape sequences; printable ASCII and C0 controls
        // have no side effects while its parser has no pending sequence/codepoint
        // and no deferred clear is waiting for DEC 2026 sync termination.
        if !self.scan.mk_is_ground()
            || !self.scan_osc.is_ground()
            || !self.parser_osc.is_ground()
            || self.scheme.clear.is_cleared()
            || !bytes.is_ascii()
            || bytes.contains(&0x1b)
        {
            let mut rest = bytes;
            while !rest.is_empty() {
                self.scheme.stop = StopReason::None;
                let n = self.advance_scan(rest);
                match self.scheme.stop {
                    StopReason::Before2J => {
                        self.scheme.stop = StopReason::None;
                        self.flush_post_2j();
                        if let Some(prefix) = rest.get(..n.saturating_sub(1))
                            && !prefix.is_empty()
                        {
                            self.advance_parser(prefix);
                        }
                        self.pre_2j_hot =
                            (self.hot > 0).then(|| self.primary_history_rows_newest());
                        if let Some(clear_byte) = rest.get(n.saturating_sub(1)..n) {
                            self.advance_parser(clear_byte);
                        }
                    }
                    StopReason::BeforeClear => {
                        let use_pre_2j = self.scheme.clear.is_after_2j();
                        self.scheme.stop = StopReason::None;
                        self.scheme.clear.break_2j();
                        if use_pre_2j {
                            self.post_2j_hot = None;
                        } else {
                            self.flush_post_2j();
                        }
                        if let Some(prefix) = rest.get(..n.saturating_sub(1))
                            && !prefix.is_empty()
                        {
                            self.advance_parser(prefix);
                        }
                        let pre_clear = if use_pre_2j && let Some(rows) = self.pre_2j_hot.take() {
                            Some(rows)
                        } else if self.hot > 0 {
                            let rows = self.primary_history_rows_newest();
                            (!rows.is_empty()).then_some(rows)
                        } else {
                            None
                        };
                        if let Some(clear_byte) = rest.get(n.saturating_sub(1)..n) {
                            self.advance_parser(clear_byte);
                        }
                        if self.sync_deadline().is_none() {
                            self.pre_2j_hot = None;
                            if let Some(rows) = pre_clear {
                                self.save_hot_rows(rows);
                            }
                            self.scheme.clear = ClearTrack::None;
                        } else {
                            self.pre_2j_hot = pre_clear;
                            self.scheme.clear = ClearTrack::ClearedAfter2J;
                        }
                    }
                    StopReason::None => {
                        if !self.scheme.clear.is_after_2j() {
                            self.pre_2j_hot = None;
                            if !self.scheme.clear.is_cleared() {
                                self.flush_post_2j();
                            }
                        }
                        let pre_clear = if self.scheme.clear.is_cleared() {
                            if self.scheme.clear.is_after_2j()
                                && let Some(rows) = self.pre_2j_hot.take()
                            {
                                Some(rows)
                            } else if self.hot > 0 {
                                let rows = self.primary_history_rows_newest();
                                (!rows.is_empty()).then_some(rows)
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        if let Some(chunk) = rest.get(..n) {
                            self.advance_parser(chunk);
                        }
                        if self.sync_deadline().is_none() {
                            if let Some(rows) = pre_clear {
                                self.save_hot_rows(rows);
                            }
                            if self.scheme.clear.is_cleared() {
                                self.scheme.clear = ClearTrack::None;
                            }
                        } else if self.scheme.clear.is_cleared() {
                            self.pre_2j_hot = pre_clear;
                            self.scheme.clear = ClearTrack::ClearedAfter2J;
                        }
                    }
                }
                rest = rest.get(n..).unwrap_or_default();
            }
        } else {
            if !bytes.is_empty() {
                self.scheme.clear.break_2j();
                if !self.scheme.clear.is_after_2j() {
                    self.pre_2j_hot = None;
                    self.flush_post_2j();
                }
            }
            self.advance_parser(bytes);
        }
        let osc_status_update = self.scheme.osc_status_update.take();
        let osc_resume_update = self.scheme.osc_resume_update.take();
        if feed == Feed::Live {
            if let Some(next_status) = osc_status_update {
                self.osc_status = match next_status {
                    OscStatusUpdate::Clear => None,
                    OscStatusUpdate::Set(s) => Some(s),
                };
                self.osc_status_seq = self.osc_status_seq.saturating_add(1);
            }
            if let Some(next_argv) = osc_resume_update {
                self.osc_resume_argv = match next_argv {
                    krill_proto::agent::rules::OscResumeUpdate::Clear => None,
                    krill_proto::agent::rules::OscResumeUpdate::Set(a) => Some(a),
                };
                self.osc_resume_seq = self.osc_resume_seq.saturating_add(1);
            }
        }
        let out = self.replies(feed, look);
        if temp_hot {
            if !self.term.mode().contains(TermMode::ALT_SCREEN) && self.history_len() > 0 {
                if self.scheme.clear.is_cleared() {
                    // pre_2j_hot already holds the pre-clear snapshot to save when sync ends.
                } else if self.scheme.clear == ClearTrack::After2J {
                    self.stash_post_2j();
                } else {
                    self.save_hot();
                }
            }
            self.set_history(0, look);
            self.schedule_quiesce();
        } else {
            if self.history_len() >= self.hot {
                if !self.parked_hot.is_empty() {
                    self.parked_hot.clear();
                    self.parked_hot.shrink_to_fit();
                }
                if !self.scheme.clear.is_after_2j() {
                    self.post_2j_hot = None;
                }
            }
            if feed == Feed::Live && !bytes.is_empty() {
                self.schedule_quiesce();
            }
        }
        out
    }

    /// 슬라이딩 post-burst 정리 타이머를 재설정한다. 버스트 중 새 청크가 올 때마다 뒤로 밀어
    /// 버스트 한복판에서 grid 캐시를 반복 재할당하는 스래시를 막고, 출력이 1초 멈춘 뒤 한 번 정리한다.
    fn schedule_quiesce(&mut self) {
        self.trim_at = Some(Instant::now() + POST_BURST_QUIESCE);
    }

    /// 예약된 post-burst 정리 시각. 없으면 `None`.
    pub(crate) fn quiesce_deadline(&self) -> Option<Instant> {
        self.trim_at
    }

    /// 예약된 grid 캐시 정리 시각([`Self::quiesce_deadline`] 별칭). 없으면 `None`.
    #[cfg(test)]
    pub(crate) fn trim_deadline(&self) -> Option<Instant> {
        self.quiesce_deadline()
    }

    /// 출력 버스트가 잦아든 뒤 활성·강등 세션 모두에서 불필요한 버퍼를 반납한다:
    /// - DEC 2026 sync가 닫혀 있으면 2 MiB `SyncState.buffer` 용량을 0으로 줄인다.
    /// - grid 캐시 행(`grid`·`inactive_grid`)을 자른다(강등 중이면 대체 화면 뒤 비활성 기본 grid도 비운다).
    /// - `parked_hot` 잉여 용량을 줄이고, 대형 OSC(>4 KiB)를 거친 파서를 바닥 상태에서 교체해 `osc_raw`를 반납한다.
    pub(crate) fn quiesce_post_burst(&mut self) {
        self.trim_at = None;
        self.term.grid_mut().truncate();
        self.term.inactive_grid.truncate();
        self.parser.mk_trim_sync_buffer();
        self.parked_hot.shrink_to_fit();
        self.maybe_reset_oversized_parsers();
        crate::alloc::purge();
    }

    /// 예약된 grid 캐시 정리를 지금 한다.
    pub(crate) fn trim(&mut self) {
        if self.trim_at.take().is_some() {
            self.quiesce_post_burst();
        }
    }

    /// 열린 sync(DEC 2026) 구간이 강제로 반영돼야 하는 시각. 없으면 `None`.
    pub(crate) fn sync_deadline(&self) -> Option<Instant> {
        self.parser.sync_timeout().sync_timeout()
    }

    /// 종료 신호(ESU) 없이 마감이 지난 sync 버퍼를 화면에 반영한다. 버퍼 안 질의의 응답을 돌려준다.
    pub(crate) fn end_sync(&mut self, feed: Feed, look: &Appearance) -> String {
        let temp_hot = feed == Feed::Live && self.demoted && self.hot > 0;
        if temp_hot {
            self.term.set_options(config(self.hot));
        }
        let pre_clear = if self.scheme.clear.is_cleared() {
            self.post_2j_hot = None;
            if self.scheme.clear.is_after_2j()
                && let Some(rows) = self.pre_2j_hot.take()
            {
                Some(rows)
            } else if self.hot > 0 {
                let rows = self.primary_history_rows_newest();
                (!rows.is_empty()).then_some(rows)
            } else {
                None
            }
        } else {
            self.flush_post_2j();
            None
        };
        self.parser.stop_sync(&mut self.term);
        if let Some(rows) = pre_clear {
            self.save_hot_rows(rows);
        }
        self.scheme.clear = ClearTrack::None;
        self.scheme.stop = StopReason::None;
        self.pre_2j_hot = None;
        let osc_status_update = self.scheme.osc_status_update.take();
        let osc_resume_update = self.scheme.osc_resume_update.take();
        if feed == Feed::Live {
            if let Some(next_status) = osc_status_update {
                self.osc_status = match next_status {
                    OscStatusUpdate::Clear => None,
                    OscStatusUpdate::Set(s) => Some(s),
                };
                self.osc_status_seq = self.osc_status_seq.saturating_add(1);
            }
            if let Some(next_argv) = osc_resume_update {
                self.osc_resume_argv = match next_argv {
                    krill_proto::agent::rules::OscResumeUpdate::Clear => None,
                    krill_proto::agent::rules::OscResumeUpdate::Set(a) => Some(a),
                };
                self.osc_resume_seq = self.osc_resume_seq.saturating_add(1);
            }
        }
        let out = self.replies(feed, look);
        if temp_hot {
            if !self.term.mode().contains(TermMode::ALT_SCREEN) && self.history_len() > 0 {
                self.save_hot();
            }
            self.set_history(0, look);
            self.schedule_quiesce();
        } else {
            if !self.parked_hot.is_empty() && self.history_len() >= self.hot {
                self.parked_hot.clear();
                self.parked_hot.shrink_to_fit();
            }
            if feed == Feed::Live {
                self.schedule_quiesce();
            }
        }
        out
    }

    /// 숨긴 세션 강등(MK-035): 핫 스크롤백을 비워 메모리를 돌려주고 새 행을 쌓지 않는다. 화면·모드·제목·파서 꼬리는
    /// 그대로다. 파서가 바닥 상태(sync 버퍼·미완성 제어열·UTF-8 꼬리 없음)일 때 빈 sync 버퍼와 과대 OSC 파서 용량을
    /// 돌려준다. REP 직전 문자를 포함한 파서 상태는 유지한다. 버린 행은 세그먼트(MK-024) 콜드 페이지에 있다.
    pub(crate) fn demote(&mut self, look: &Appearance) {
        if !self.demoted {
            if self.term.mode().contains(TermMode::ALT_SCREEN) {
                if self.term.inactive_grid.history_size() > 0 && !self.scheme.clear.is_cleared() {
                    let rows = self.primary_history_rows_newest();
                    self.save_hot_rows(rows);
                }
            } else if self.history_len() > 0 {
                if self.scheme.clear.is_cleared() {
                    // pre_2j_hot already holds the pre-clear snapshot to save when sync ends.
                } else if self.scheme.clear == ClearTrack::After2J {
                    self.stash_post_2j();
                } else {
                    self.save_hot();
                }
            }
            self.demoted = true;
        }
        self.set_history(0, look);
        self.trim_at = None;
        // `set_options`만으로는 alacritty가 캐시 1,000행을 남긴다(비공개 MK-009 스파이크 기록 원인 3).
        // 대체 화면 중에는 기본 화면이 `inactive_grid`에 있으므로 두 grid 모두 자른다.
        self.term.grid_mut().truncate();
        self.term.inactive_grid.truncate();
        self.parser.mk_trim_sync_buffer();
        self.parked_hot.shrink_to_fit();
        self.maybe_reset_oversized_parsers();
        crate::alloc::purge();
    }

    /// 강등을 푼다: 핫 스크롤백을 다시 만들 때의 상한(≤ [`HOT_LINES`])까지 쌓는다(이전 행은 콜드 페이지로).
    pub(crate) fn promote(&mut self, look: &Appearance) {
        self.demoted = false;
        self.trim_at = None;
        self.set_history(self.hot, look);
    }

    fn set_history(&mut self, history: usize, look: &Appearance) {
        self.term.set_options(config(history));
        // `set_options`가 제목 이벤트를 다시 낸다. 질의 응답은 아니니 재생처럼 비운다.
        self.replies(Feed::Replay, look);
    }

    /// 테마가 바뀌었을 때 PTY에 쓸 알림. 모드 2031이 꺼져 있으면 `None`.
    pub(crate) fn scheme_notice(&self, theme: &Theme) -> Option<String> {
        let n = if is_dark(theme.background) { 1 } else { 2 };
        self.scheme.on.then(|| format!("\x1b[?997;{n}n"))
    }

    fn replies(&mut self, feed: Feed, look: &Appearance) -> String {
        let mut out = String::new();
        while let Ok(event) = self.events.try_recv() {
            let reply = match event {
                Event::PtyWrite(text) if text == SCHEME_RQM_UNKNOWN => {
                    let on = self.scheme.asked.pop_front().unwrap_or(self.scheme.on);
                    format!("\x1b[?{SCHEME_MODE};{}$y", if on { 1 } else { 2 })
                }
                Event::PtyWrite(text) => text,
                Event::ColorRequest(index, fmt) => {
                    // Only OSC 4 palette overrides are rendered. Do not report OSC
                    // 10/11/12 mutations that the client cannot display.
                    let set = (index < 256).then(|| self.term.colors()[index]).flatten();
                    let Some(c) = set.map(from_ansi).or_else(|| color(&look.theme(), index)) else {
                        continue;
                    };
                    fmt(to_ansi(c))
                }
                Event::TextAreaSizeRequest(fmt) => {
                    let Some(cell) = look.cell_size() else {
                        continue;
                    };
                    let lines = u16::try_from(self.term.screen_lines()).unwrap_or(u16::MAX);
                    let cols = u16::try_from(self.term.columns()).unwrap_or(u16::MAX);
                    // alacritty 포매터는 u16 곱셈을 한다. 넘치면 panic(overflow-checks)이니 답하지 않는다.
                    if lines.checked_mul(cell.height).is_none()
                        || cols.checked_mul(cell.width).is_none()
                    {
                        continue;
                    }
                    fmt(WindowSize {
                        num_lines: lines,
                        num_cols: cols,
                        cell_width: cell.width,
                        cell_height: cell.height,
                    })
                }
                Event::Title(t) => {
                    self.title = clip(&t, MAX_TITLE);
                    continue;
                }
                Event::ResetTitle => {
                    self.title.clear();
                    continue;
                }
                Event::Bell => {
                    if feed == Feed::Live {
                        self.bells = self.bells.wrapping_add(1);
                    }
                    continue;
                }
                // OSC 52 쓰기: 재생한 바이트는 이미 한 번 썼다. 너무 크면 버린다(잘라 넣으면 다른 값).
                Event::ClipboardStore(_, text) => {
                    if feed == Feed::Live && text.len() <= MAX_CLIPBOARD {
                        self.clips = self.clips.saturating_add(1);
                        self.clip = text;
                    }
                    continue;
                }
                // OSC 52 읽기는 보안상 답하지 않는다(MK-008 19번, `Osc52::OnlyCopy`라 이벤트도 오지 않는다).
                _ => continue,
            };
            if feed == Feed::Live {
                out.push_str(&reply);
            }
        }
        // alacritty의 reset_state(RIS, ESC c)는 term.title을 비우면서 Event::ResetTitle을 내지 않는다.
        if self.term.title.is_none() && !self.title.is_empty() {
            self.title.clear();
        }
        out
    }

    /// 엔진 모드를 프레임워크·엔진 중립 입력 모드로 바꾼다(MK-029).
    pub(crate) fn input_modes(&self) -> krill_proto::term_modes::Modes {
        use krill_proto::term_modes::Modes;
        let mode = self.term.mode();
        let mut out = Modes::default();
        for (flag, bit) in [
            (TermMode::DISAMBIGUATE_ESC_CODES, 1),
            (TermMode::REPORT_EVENT_TYPES, 2),
            (TermMode::REPORT_ALTERNATE_KEYS, 4),
            (TermMode::REPORT_ALL_KEYS_AS_ESC, 8),
            (TermMode::REPORT_ASSOCIATED_TEXT, 16),
        ] {
            if mode.contains(flag) {
                out.kitty |= bit;
            }
        }
        for (flag, bit) in [
            (TermMode::APP_CURSOR, Modes::APP_CURSOR),
            (TermMode::MOUSE_REPORT_CLICK, Modes::MOUSE_CLICK),
            (TermMode::MOUSE_DRAG, Modes::MOUSE_DRAG),
            (TermMode::MOUSE_MOTION, Modes::MOUSE_MOTION),
            (TermMode::SGR_MOUSE, Modes::SGR_MOUSE),
            (TermMode::BRACKETED_PASTE, Modes::BRACKETED_PASTE),
            (TermMode::ALT_SCREEN, Modes::ALT_SCREEN),
            (TermMode::ALTERNATE_SCROLL, Modes::ALTERNATE_SCROLL),
        ] {
            if mode.contains(flag) {
                out.flags |= bit;
            }
        }
        out
    }

    pub(crate) fn title(&self) -> &str {
        &self.title
    }

    /// 셸이 마지막으로 알린 현재 디렉터리(OSC 7·OSC 9;9). 엔진을 새로 만들면 다음 보고까지 없다.
    pub(crate) fn cwd(&self) -> Option<&Path> {
        self.scheme.cwd.as_deref()
    }

    pub(crate) fn osc_status(&self) -> (u64, Option<OscStatus>) {
        (self.osc_status_seq, self.osc_status.clone())
    }

    pub(crate) fn osc_resume_argv(&self) -> (u64, Option<Vec<String>>) {
        (self.osc_resume_seq, self.osc_resume_argv.clone())
    }

    /// OSC 52 쓰기 수와 마지막 값.
    pub(crate) fn clipboard(&self) -> (u64, &str) {
        (self.clips, &self.clip)
    }

    pub(crate) fn resize(&mut self, size: WinSize) {
        let history = self.history_len();
        self.term.resize(Dims(size));
        // 리플로우는 화면 아래가 비어 있어도 늘어난 행만큼 위쪽을 스크롤백으로 밀어낸다. 곧 화면을 다시 그리는
        // 인라인 TUI에서는 그 행이 폭이 바뀔 때마다 헤더 조각으로 쌓이므로, 빈 행이 있는 만큼 화면으로 되돌린다.
        let grid = self.term.grid();
        let mut line = grid.bottommost_line();
        let mut blank = 0;
        while line > grid.cursor.point.line && grid[line].is_clear() {
            blank += 1;
            line -= 1;
        }
        let back = self.history_len().saturating_sub(history).min(blank);
        if back > 0 {
            // 행을 늘리면 스크롤백에서 끌어오고, 커서가 위에 있으니 줄이면 맨 아래 빈 행만 떨어진다.
            let rows = size
                .rows
                .saturating_add(u16::try_from(back).unwrap_or(u16::MAX));
            self.term.resize(Dims(WinSize { rows, ..size }));
            self.term.resize(Dims(size));
        }
    }

    /// Rebase the harvesting replay view onto the authoritative raw replay state.
    ///
    /// Both engines must have consumed identical bytes in identical feed boundaries
    /// since their last parser initialization. The VTE/RawScan/CLI parsers (including
    /// partial UTF-8, CSI and DEC 2026 buffers) stay in place: they depend on the raw
    /// stream, not on removed history. Only terminal state can diverge after harvest.
    /// Each grid is bounded by the ordinary screen and [`HOT_LINES`] limits.
    pub(crate) fn rebase_replay(&mut self, source: &Self) {
        // Resize first so Term's private damage bookkeeping matches the new dimensions.
        self.resize(WinSize {
            cols: u16::try_from(source.term.columns()).unwrap_or(u16::MAX),
            rows: u16::try_from(source.term.screen_lines()).unwrap_or(u16::MAX),
        });
        self.term.grid_mut().clone_from(source.term.grid());
        self.term
            .inactive_grid
            .clone_from(&source.term.inactive_grid);
        self.term.vi_mode_cursor = source.term.vi_mode_cursor;
        self.term.selection.clone_from(&source.term.selection);
        self.term.is_focused = source.term.is_focused;
        self.term.active_charset = source.term.active_charset;
        self.term.tabs.tabs.clone_from(&source.term.tabs.tabs);
        self.term.mode = source.term.mode;
        self.term
            .scroll_region
            .clone_from(&source.term.scroll_region);
        self.term.colors = source.term.colors;
        self.term.cursor_style = source.term.cursor_style;
        self.term.title.clone_from(&source.term.title);
        self.term.title_stack.clone_from(&source.term.title_stack);
        self.term
            .keyboard_mode_stack
            .clone_from(&source.term.keyboard_mode_stack);
        self.term
            .inactive_keyboard_mode_stack
            .clone_from(&source.term.inactive_keyboard_mode_stack);
        self.demoted = source.demoted;
        self.parked_hot.clone_from(&source.parked_hot);
        self.pre_2j_hot.clone_from(&source.pre_2j_hot);
        self.post_2j_hot.clone_from(&source.post_2j_hot);
        self.title.clone_from(&source.title);
        self.bells = source.bells;
        self.clips = source.clips;
        self.clip.clone_from(&source.clip);
        self.scheme.on = source.scheme.on;
        self.scheme.alt = source.scheme.alt;
        self.scheme.clear = source.scheme.clear;
        self.scheme.stop = source.scheme.stop;
        self.scheme.asked.clone_from(&source.scheme.asked);
        self.scheme.cwd.clone_from(&source.scheme.cwd);
    }

    /// 파서가 바닥 상태일 때(sync 미활성, [`Self::capture_rewind`] == 0, `scan` ground) 전체 엔진 상태를 복제한다.
    pub(crate) fn clone_ground(&self) -> Option<Self> {
        if !self.parser.mk_is_quiescent()
            || self.capture_rewind() != 0
            || !self.scan.mk_is_ground()
            || !self.parser_osc.is_ground()
            || !self.scan_osc.is_ground()
        {
            return None;
        }
        let mut copy = Self::with_history(
            WinSize {
                cols: u16::try_from(self.term.columns()).unwrap_or(u16::MAX),
                rows: u16::try_from(self.term.screen_lines()).unwrap_or(u16::MAX),
            },
            self.hot,
        );
        copy.rebase_replay(self);
        if let Some(ch) = self.parser.mk_preceding_char() {
            let mut buf = [0u8; 4];
            copy.parser
                .advance(&mut DropOsc, ch.encode_utf8(&mut buf).as_bytes());
        }
        copy.term.grid_mut().truncate();
        copy.term.inactive_grid.truncate();
        copy.parked_hot.shrink_to_fit();
        copy.parser.mk_trim_sync_buffer();
        Some(copy)
    }

    /// 스크롤백 행 수.
    pub(crate) fn history_len(&self) -> usize {
        self.term.grid().history_size()
    }

    pub(crate) fn has_history(&self) -> bool {
        self.history_len() > 0
            || self.post_2j_hot.as_ref().is_some_and(|r| !r.is_empty())
            || !self.parked_hot.is_empty()
    }

    /// 핫 스크롤백을 비운다. 보이는 화면·커서·모드는 그대로 둔다(OWE-873b).
    /// 할당한 행은 alacritty 캐시(최대 1,000행)로 남는다. 콜드 재생은 256바이트마다 이걸 불러서,
    /// 캐시까지 버리면 매번 1,000행을 다시 할당해 페이지 하나에 10초가 걸렸다.
    pub(crate) fn clear_history(&mut self) {
        self.parked_hot.clear();
        self.parked_hot.shrink_to_fit();
        self.pre_2j_hot = None;
        self.post_2j_hot = None;
        self.scheme.clear = ClearTrack::None;
        self.scheme.stop = StopReason::None;
        self.term.grid_mut().clear_history();
    }

    /// [`Self::clear_history`]에 더해 캐시 행 메모리도 돌려준다. 사용자가 라이브 세션을 지울 때 쓴다.
    pub(crate) fn release_history(&mut self) {
        self.clear_history();
        self.term.grid_mut().truncate();
    }

    /// Orca/xterm clear처럼 현재 커서 행만 맨 위에 남긴다. PTY나 모드에는 쓰지 않는다.
    pub(crate) fn clear_viewport(&mut self) {
        let row = self.term.grid()[self.term.grid().cursor.point.line].clone();
        ansi::Handler::clear_screen(&mut self.term, ansi::ClearMode::All);
        self.term.grid_mut()[Line(0)] = row;
        self.term.grid_mut().cursor.point.line = Line(0);
        self.release_history();
    }

    /// 스크롤백을 오래된 행부터 꺼내고 비운다. 콜드 페이지 재생이 메모리를 일정하게 두려고 쓴다.
    pub(crate) fn take_history(&mut self) -> Vec<Vec<Cell>> {
        let n = self.history_len();
        let (_, mut rows) = self.grid_history_rows(0, n);
        let has_post = self.post_2j_hot.as_ref().is_some_and(|r| !r.is_empty());
        if has_post || !self.parked_hot.is_empty() {
            let mut older = Vec::new();
            let mut rem = self.hot.saturating_sub(rows.len());
            if let Some(post) = &self.post_2j_hot {
                let take = post.len().min(rem);
                older.extend(post.iter().take(take).cloned());
                rem = rem.saturating_sub(take);
            }
            if rem > 0 && !self.parked_hot.is_empty() {
                older.extend(
                    self.parked_hot
                        .iter()
                        .take(rem)
                        .filter_map(|b| unpack_row(b)),
                );
            }
            older.reverse();
            older.append(&mut rows);
            rows = older;
        }
        self.clear_history();
        rows
    }

    /// 콜드 페이지 구간 `[start, end)`에 속하는 스크롤백 행만 추출하고 스크롤백을 비운다.
    pub(crate) fn take_history_window(
        &mut self,
        at: &mut usize,
        start: usize,
        end: usize,
        out: &mut Vec<Vec<Cell>>,
    ) {
        if !self.parked_hot.is_empty() || self.post_2j_hot.as_ref().is_some_and(|r| !r.is_empty()) {
            for row in self.take_history() {
                if (start..end).contains(at) {
                    out.push(row);
                }
                *at = at.saturating_add(1);
            }
            return;
        }
        let n = self.history_len();
        let batch_start = *at;
        let batch_end = batch_start.saturating_add(n);
        if start < end && start < batch_end && batch_start < end {
            let grid = self.term.grid();
            let from = start.saturating_sub(batch_start);
            let to = end.saturating_sub(batch_start).min(n);
            let (mut rows, mut links): (Vec<_>, Vec<_>) = (from..to)
                .filter_map(|i| i32::try_from(n - i).ok())
                .map(|k| capture_row(&grid[Line(-k)], self.term.colors()))
                .unzip();
            krill_proto::screen::normalize_screen_links(&mut rows, &mut links);
            out.extend(rows);
        }
        *at = batch_end;
        self.clear_history();
    }

    /// 핫 스크롤백 행 수와, 아래(화면 바로 위)에서 `skip`행 위부터 위로 최대 `count`행(오래된 행부터).
    pub(crate) fn history_rows(&self, skip: usize, count: usize) -> (usize, Vec<Vec<Cell>>) {
        if !self.demoted
            && (!self.parked_hot.is_empty()
                || self.post_2j_hot.as_ref().is_some_and(|r| !r.is_empty()))
        {
            let hot = self.snapshot_hot_rows();
            let total = hot.len();
            let top = skip.saturating_add(count).min(total);
            let rows = hot
                .get(skip..top)
                .unwrap_or_default()
                .iter()
                .rev()
                .cloned()
                .collect();
            return (total, rows);
        }
        self.grid_history_rows(skip, count)
    }

    fn history_rows_from(
        grid: &Grid<ACell>,
        colors: &Colors,
        skip: usize,
        count: usize,
    ) -> (usize, Vec<Vec<Cell>>) {
        let total = grid.history_size();
        let top = skip.saturating_add(count).min(total);
        let (mut rows, mut links): (Vec<_>, Vec<_>) = (skip.saturating_add(1)..=top)
            .rev()
            .filter_map(|k| i32::try_from(k).ok())
            .map(|k| capture_row(&grid[Line(-k)], colors))
            .unzip();
        krill_proto::screen::normalize_screen_links(&mut rows, &mut links);
        (total, rows)
    }

    fn grid_history_rows(&self, skip: usize, count: usize) -> (usize, Vec<Vec<Cell>>) {
        Self::history_rows_from(self.term.grid(), self.term.colors(), skip, count)
    }

    fn primary_history_rows_newest(&self) -> Vec<Vec<Cell>> {
        if self.hot == 0 {
            return Vec::new();
        }
        let grid = if self.term.mode().contains(TermMode::ALT_SCREEN) {
            &self.term.inactive_grid
        } else {
            self.term.grid()
        };
        let mut rows = Self::history_rows_from(grid, self.term.colors(), 0, self.hot).1;
        rows.reverse();
        rows
    }

    fn flush_post_2j(&mut self) {
        if let Some(rows) = self.post_2j_hot.take() {
            self.save_hot_rows(rows);
        }
    }

    fn stash_post_2j(&mut self) {
        if self.hot == 0 {
            self.post_2j_hot = None;
            return;
        }
        let mut rows = self.grid_history_rows(0, self.hot).1;
        if rows.is_empty() {
            return;
        }
        rows.reverse();
        if let Some(prev) = self.post_2j_hot.take() {
            let need = self.hot.saturating_sub(rows.len());
            rows.extend(prev.into_iter().take(need));
        }
        self.post_2j_hot = Some(rows);
    }

    fn save_hot_rows(&mut self, rows: Vec<Vec<Cell>>) {
        if self.hot == 0 || rows.is_empty() {
            return;
        }
        for row in rows.into_iter().take(self.hot).rev() {
            if let Some(packed) = pack_row(&row) {
                self.parked_hot.push_front(packed);
            }
        }
        while self.parked_hot.len() > self.hot {
            self.parked_hot.pop_back();
        }
    }

    fn save_hot(&mut self) {
        if self.hot == 0 {
            self.parked_hot.clear();
            self.parked_hot.shrink_to_fit();
            return;
        }
        let mut rows = self.grid_history_rows(0, self.hot).1;
        rows.reverse();
        self.save_hot_rows(rows);
    }

    /// 최신 행부터 정렬된 핫 스크롤백 스냅샷(강등·`CSI 3 J` 이전 보존 행 포함, 최대 `self.hot`행).
    pub(crate) fn snapshot_hot_rows(&self) -> Vec<Vec<Cell>> {
        if self.hot == 0 || self.term.mode().contains(TermMode::ALT_SCREEN) {
            return Vec::new();
        }
        let mut rows = self.grid_history_rows(0, self.hot).1;
        rows.reverse();
        if rows.is_empty()
            && self.scheme.clear.is_cleared()
            && let Some(pre) = &self.pre_2j_hot
        {
            rows.extend(pre.iter().take(self.hot).cloned());
        }
        if rows.len() < self.hot
            && let Some(post) = &self.post_2j_hot
        {
            let need = self.hot.saturating_sub(rows.len());
            rows.extend(post.iter().take(need).cloned());
        }
        if rows.len() < self.hot {
            let need = self.hot.saturating_sub(rows.len());
            rows.extend(
                self.parked_hot
                    .iter()
                    .take(need)
                    .filter_map(|b| unpack_row(b)),
            );
        }
        rows
    }

    /// 보이는 화면(화면 전송 키프레임, MK-023). [`MAX_COLS`]×[`MAX_LINES`]까지만 담는다.
    pub(crate) fn screen(&self) -> Screen {
        let grid = self.term.grid();
        let lines = u16::try_from(grid.screen_lines())
            .unwrap_or(u16::MAX)
            .min(MAX_LINES);
        let cols = u16::try_from(grid.columns())
            .unwrap_or(u16::MAX)
            .min(MAX_COLS);
        let point = grid.cursor.point;
        let line = u16::try_from(point.line.0).unwrap_or(0);
        let column = u16::try_from(point.column.0).unwrap_or(0);
        let (mut rows, mut links): (Vec<_>, Vec<_>) = (0..i32::from(lines))
            .map(|l| capture_row(&grid[Line(l)], self.term.colors()))
            .unzip();
        krill_proto::screen::normalize_screen_links(&mut rows, &mut links);
        let style = self.term.cursor_style();
        Screen {
            cols,
            lines,
            rows,
            cursor: Cursor {
                line: line.min(lines.saturating_sub(1)),
                column: column.min(cols.saturating_sub(1)),
                visible: self.term.mode().contains(TermMode::SHOW_CURSOR),
            },
            title: self.title.clone(),
            bells: self.bells,
            cursor_style: CursorStyle {
                shape: match style.shape {
                    AShape::Underline => CursorShape::Underline,
                    AShape::Beam => CursorShape::Bar,
                    AShape::Block | AShape::HollowBlock | AShape::Hidden => CursorShape::Block,
                },
                blink: style.blinking,
            },
            cursor_explicit: self.term.cursor_style.is_some(),
            links,
        }
    }

    /// CLI 화면 표현. 모드는 엔진 경계 안에서 ANSI로 바꿔 전달한다.
    pub(crate) fn capture_cli(
        &self,
        format: krill_proto::control::CaptureFormat,
    ) -> std::io::Result<Vec<u8>> {
        crate::cli::capture(
            &self.screen(),
            &host_modes(*self.term.mode()),
            format,
            &cell(&self.term.grid().cursor.template, self.term.colors()),
        )
    }

    /// Capture hot scrollback + visible screen joining `Flags::WRAPLINE` soft-wrapped rows.
    pub(crate) fn capture_unwrapped(&self, max_lines: usize) -> (Vec<u8>, bool) {
        let history = if self.term.mode().contains(TermMode::ALT_SCREEN) {
            Vec::new()
        } else {
            let len = self.history_len();
            if len > 0 {
                self.history_rows(0, len).1
            } else {
                Vec::new()
            }
        };
        let screen = self.screen();
        crate::cli::capture_unwrapped(&history, &screen, max_lines)
    }

    /// 화면에 아직 반영되지 않은 sync 버퍼 또는 미완성 제어·UTF-8 꼬리.
    pub(crate) fn capture_rewind(&self) -> usize {
        let sync = self.parser.sync_bytes_count();
        if sync > 0 {
            sync
        } else {
            self.cli_boundary.pending
        }
    }

    /// ANSI 캡처가 표현하지 못하는 엔진 상태가 있으면 콜드 키프레임을 생략한다.
    /// 생략한 세그먼트는 앞 세그먼트의 원본으로 워밍업한다.
    pub(crate) fn cold_keyframe(&self) -> std::io::Result<Option<Vec<u8>>> {
        let grid = self.term.grid();
        let captured_modes = TermMode::APP_CURSOR
            | TermMode::APP_KEYPAD
            | TermMode::SHOW_CURSOR
            | TermMode::LINE_WRAP
            | TermMode::MOUSE_MODE
            | TermMode::FOCUS_IN_OUT
            | TermMode::UTF8_MOUSE
            | TermMode::SGR_MOUSE
            | TermMode::BRACKETED_PASTE
            | TermMode::KITTY_KEYBOARD_PROTOCOL;
        let extra_modes = (*self.term.mode() ^ TermMode::default()) & !captured_modes;
        let rows = i32::try_from(grid.screen_lines()).unwrap_or(i32::MAX);
        let unsupported_cell = |cell: &ACell| {
            cell.hyperlink().is_some()
                || cell
                    .flags
                    .intersects(AFlags::WRAPLINE | (AFlags::ALL_UNDERLINES & !AFlags::UNDERLINE))
        };
        if !self.parser.mk_is_quiescent()
            || !self.scan.mk_is_ground()
            || self.capture_rewind() != 0
            || !extra_modes.is_empty()
            || self.term.scroll_region != (Line(0)..Line(rows))
            || grid.cursor.input_needs_wrap
            || grid.cursor.charsets != Charsets::default()
            || self.term.active_charset != CharsetIndex::default()
            || grid.saved_cursor != ACursor::default()
            || self.term.inactive_grid.saved_cursor != ACursor::default()
            || self.term.inactive_grid.cursor != ACursor::default()
            || self
                .term
                .inactive_grid
                .display_iter()
                .any(|cell| cell.cell != &ACell::default())
            || !self.term.keyboard_mode_stack.is_empty()
            || !self.term.inactive_keyboard_mode_stack.is_empty()
            || !self.term.title_stack.is_empty()
            || !self.title.is_empty()
            || self.scheme.on
            || self
                .term
                .tabs
                .tabs
                .iter()
                .enumerate()
                .any(|(i, tab)| *tab != (i % 8 == 0))
            || (0..COUNT).any(|i| self.term.colors()[i].is_some())
            || unsupported_cell(&grid.cursor.template)
            || grid.display_iter().any(|cell| unsupported_cell(cell.cell))
        {
            return Ok(None);
        }
        self.capture_cli(krill_proto::control::CaptureFormat::Ansi)
            .map(Some)
    }

    /// Plain non-empty tail lines, with bounded output and no Cell clones.
    pub(crate) fn screen_tail(&self, count: usize, chars: usize) -> Vec<String> {
        let grid = self.term.grid();
        let mut lines = Vec::new();
        for row in (0..grid.screen_lines()).rev() {
            let Ok(row) = i32::try_from(row) else {
                continue;
            };
            let cells = &grid[Line(row)];
            if !(0..grid.columns()).any(|col| {
                let cell = &cells[alacritty_terminal::index::Column(col)];
                !cell.flags.contains(AFlags::WIDE_CHAR_SPACER) && !cell.c.is_whitespace()
            }) {
                continue;
            }
            let text: String = (0..grid.columns())
                .map(|col| &cells[alacritty_terminal::index::Column(col)])
                .filter(|cell| !cell.flags.contains(AFlags::WIDE_CHAR_SPACER))
                .take(chars)
                .map(|cell| cell.c)
                .collect();
            lines.push(text);
            if lines.len() >= count {
                break;
            }
        }
        lines.reverse();
        lines
    }

    /// 보이는 화면을 줄마다 평문으로(진단·테스트용, 색·속성 없음).
    pub(crate) fn screen_text(&self) -> String {
        let grid = self.term.grid();
        let mut out = String::new();
        let mut line = Line(0);
        for cell in grid.display_iter() {
            if cell.point.line != line {
                out.push('\n');
                line = cell.point.line;
            }
            if !cell.flags.contains(AFlags::WIDE_CHAR_SPACER) {
                out.push(cell.c);
            }
        }
        out
    }
}

/// 엔진 설정. `history`만 바뀐다(kitty 설정이 바뀌면 alacritty가 키보드 모드 스택을 지우므로 고정).
fn config(history: usize) -> Config {
    Config {
        scrolling_history: history,
        // 에이전트 TUI가 쓴다(MK-029). MK-006도 이 설정으로 검증했다.
        kitty_keyboard: true,
        // 쓰기만 받고 읽기(질의)는 막는다(MK-033, MK-008 19번). alacritty 기본값과 같지만 보안 결정이라 적어 둔다.
        osc52: Osc52::OnlyCopy,
        ..Config::default()
    }
}

/// 터미널 입력 모드는 엔진 경계 안에서 호스트 ANSI로 바꾼다.
fn host_modes(mode: TermMode) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for (flag, number) in [
        (TermMode::APP_CURSOR, 1),
        (TermMode::LINE_WRAP, 7),
        (TermMode::SHOW_CURSOR, 25),
        (TermMode::MOUSE_REPORT_CLICK, 1000),
        (TermMode::MOUSE_DRAG, 1002),
        (TermMode::MOUSE_MOTION, 1003),
        (TermMode::FOCUS_IN_OUT, 1004),
        (TermMode::UTF8_MOUSE, 1005),
        (TermMode::SGR_MOUSE, 1006),
        (TermMode::BRACKETED_PASTE, 2004),
    ] {
        write!(
            out,
            "\x1b[?{number}{}",
            if mode.contains(flag) { 'h' } else { 'l' }
        )
        .ok();
    }
    out.push_str(if mode.contains(TermMode::APP_KEYPAD) {
        "\x1b="
    } else {
        "\x1b>"
    });
    let mut kitty = 0;
    for (flag, bit) in [
        (TermMode::DISAMBIGUATE_ESC_CODES, 1),
        (TermMode::REPORT_EVENT_TYPES, 2),
        (TermMode::REPORT_ALTERNATE_KEYS, 4),
        (TermMode::REPORT_ALL_KEYS_AS_ESC, 8),
        (TermMode::REPORT_ASSOCIATED_TEXT, 16),
    ] {
        if mode.contains(flag) {
            kitty |= bit;
        }
    }
    write!(out, "\x1b[={kitty}u").ok();
    out
}

/// alacritty 행 → 전송 행과 그 행의 OSC 8 링크 구간. 앞 [`MAX_COLS`]칸만, 끝의 기본 칸은 잘라 낸다.
/// `colors`는 프로그램이 OSC 4로 바꾼 팔레트(바뀐 번호는 RGB로 풀어 보낸다).
fn capture_row(row: &Row<ACell>, colors: &Colors) -> (Vec<Cell>, Vec<Link>) {
    let mut links: Vec<Link> = Vec::new();
    let mut out: Vec<Cell> = Vec::new();
    for (column, c) in (0..MAX_COLS).zip(row) {
        out.push(cell(c, colors));
        let Some(h) = c.hyperlink() else { continue };
        let uri = h.uri();
        if uri.len() > MAX_URI {
            continue;
        }
        match links.last_mut() {
            Some(l) if l.column.saturating_add(l.cols) == column && l.uri == uri => l.cols += 1,
            _ => links.push(Link {
                column,
                cols: 1,
                uri: uri.to_owned(),
            }),
        }
    }
    let end = out.iter().rposition(|c| !c.is_blank()).map_or(0, |i| i + 1);
    out.truncate(end);
    (out, links)
}

/// 제어 문자와 양방향 방향 전환 문자를 걸러 내고 `max`바이트 이하가 되게 글자 경계에서 자른다(MK-076).
fn clip(s: &str, max: usize) -> String {
    krill_proto::screen::sanitize_title_max(s, max)
}

fn cell(c: &ACell, colors: &Colors) -> Cell {
    let f = c.flags;
    let mut flags = Flags::default();
    for (from, to) in [
        (AFlags::BOLD, Flags::BOLD),
        (AFlags::ITALIC, Flags::ITALIC),
        (AFlags::INVERSE, Flags::INVERSE),
        (AFlags::WIDE_CHAR, Flags::WIDE),
        (AFlags::WIDE_CHAR_SPACER, Flags::SPACER),
        (AFlags::LEADING_WIDE_CHAR_SPACER, Flags::SPACER),
        (AFlags::STRIKEOUT, Flags::STRIKEOUT),
        (AFlags::DIM, Flags::DIM),
        (AFlags::HIDDEN, Flags::HIDDEN),
        (AFlags::WRAPLINE, Flags::WRAPLINE),
    ] {
        if f.contains(from) {
            flags |= to;
        }
    }
    if f.intersects(AFlags::ALL_UNDERLINES) {
        flags |= Flags::UNDERLINE;
    }
    if c.hyperlink().is_some() {
        flags |= Flags::LINK;
    }
    let zerowidth = c
        .zerowidth()
        .map(|z| z.iter().take(MAX_ZEROWIDTH).copied().collect())
        .unwrap_or_default();
    Cell {
        ch: c.c,
        zerowidth,
        fg: wire_color(c.fg, colors),
        bg: wire_color(c.bg, colors),
        underline: c
            .underline_color()
            .map_or(Color::Default, |u| wire_color(u, colors)),
        flags,
    }
}

/// alacritty 색 → 전송 색. 이름 색 0~15(흐린 변형 포함)는 팔레트 번호, 기본 전경·배경 등은 `Default`.
/// 프로그램이 OSC 4로 바꾼 번호는 그 RGB로 보낸다.
fn wire_color(c: ansi::Color, colors: &Colors) -> Color {
    let i = match c {
        ansi::Color::Spec(c) => return Color::Rgb(from_ansi(c)),
        ansi::Color::Indexed(i) => i,
        ansi::Color::Named(n) => {
            let n = n as usize;
            let dim = NamedColor::DimBlack as usize;
            let i = if (dim..dim + 8).contains(&n) {
                n - dim
            } else {
                n
            };
            match u8::try_from(i).ok().filter(|i| *i < 16) {
                Some(i) => i,
                None => return Color::Default,
            }
        }
    };
    colors[usize::from(i)].map_or(Color::Indexed(i), |rgb| Color::Rgb(from_ansi(rgb)))
}

/// alacritty 색 번호 → 테마 색. 0~15 ANSI, 16~231 6×6×6 큐브, 232~255 회색, 256 전경, 257 배경, 258 커서.
fn color(theme: &Theme, index: usize) -> Option<Rgb> {
    let level = |v: usize| u8::try_from(if v == 0 { 0 } else { 55 + v * 40 }).ok();
    match index {
        0..=15 => theme.ansi.get(index).copied(),
        16..=231 => {
            let i = index - 16;
            Some(Rgb {
                r: level(i / 36)?,
                g: level(i / 6 % 6)?,
                b: level(i % 6)?,
            })
        }
        232..=255 => {
            let v = u8::try_from(8 + (index - 232) * 10).ok()?;
            Some(Rgb { r: v, g: v, b: v })
        }
        256 => Some(theme.foreground),
        257 => Some(theme.background),
        258 => Some(theme.cursor),
        _ => None,
    }
}

/// 배경 밝기(ITU-R BT.601 가중치)로 어두운 테마인지 정한다.
fn is_dark(bg: Rgb) -> bool {
    u32::from(bg.r) * 299 + u32::from(bg.g) * 587 + u32::from(bg.b) * 114 < 128_000
}

fn to_ansi(c: Rgb) -> ansi::Rgb {
    ansi::Rgb {
        r: c.r,
        g: c.g,
        b: c.b,
    }
}

fn from_ansi(c: ansi::Rgb) -> Rgb {
    Rgb {
        r: c.r,
        g: c.g,
        b: c.b,
    }
}

#[cfg(test)]
mod tests;
