//! 데스크톱 Krill ↔ krilld Pipito 음성 받아쓰기 클라이언트 및 단축키 매처.

use std::io::{self, Write as _};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use krill_proto::control::{FEAT_CONTROL, Failure, Reply, Request};
use krill_proto::daemon::{self, Connection};
use krill_proto::ipc::{self, ClientRole};
use krill_proto::screen::Msg as _;
use krill_proto::voice::{
    DEFAULT_DESKTOP_SHORTCUT, MAX_VOICE_AUDIO_CHUNK_BYTES, VoiceConfig, VoiceConfigPatch,
    VoiceFeedbackResult, VoiceReply, VoiceRequest, VoiceStatusInfo, VoiceTargetKind,
    VoiceTranscribeResult,
};

use crate::hosts::HostTarget;

/// 단일 프레임 WAV 전송 상한(384 KiB ≒ 16kHz 16-bit 모노 약 12초).
pub const SINGLE_FRAME_WAV_MAX: usize = 384 * 1024;
/// 멀티 청크 업로드 조각 크기(256 KiB).
pub const CHUNK_WAV_BYTES: usize = 256 * 1024;

pub type VoiceCall = Arc<dyn Fn(&VoiceRequest) -> io::Result<VoiceReply> + Send + Sync>;

/// 단일 녹음 동안 `krilld` 제어 소켓 하나를 재사용하는 실시간 음성 스트리밍 클라이언트.
pub struct VoiceStreamClient {
    conn: Connection,
    stream_id: String,
    live: bool,
}

impl std::fmt::Debug for VoiceStreamClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VoiceStreamClient")
            .field("stream_id", &self.stream_id)
            .field("live", &self.live)
            .finish_non_exhaustive()
    }
}

impl VoiceStreamClient {
    /// 새 `krilld` 연결을 열고 `VoiceRequest::StreamStart`를 전송한다.
    pub fn start(
        target: Option<&HostTarget>,
        target_kind: Option<VoiceTargetKind>,
        target_id: Option<String>,
        refine: Option<bool>,
        sample_rate: u32,
    ) -> io::Result<Self> {
        if target.is_none()
            && (cfg!(test)
                || (krill_log::is_test_process() && !krill_proto::daemon::state_dir_isolated()))
        {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "daemon disabled in unit tests",
            ));
        }
        let resolved = match target {
            Some(t) => t.clone(),
            None => HostTarget::local_dev()?,
        };
        let hello = daemon::client_hello(ClientRole::App, "krill-app-voice-stream");
        let mut conn = resolved.connect(&hello).map_err(io::Error::other)?;
        if conn.negotiated.features & FEAT_CONTROL == 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "krilld does not support FEAT_CONTROL",
            ));
        }
        let reply = send_voice_on_conn(
            &mut conn,
            &VoiceRequest::StreamStart {
                target_kind,
                target_id,
                refine,
                sample_rate,
            },
            Duration::from_secs(5),
        )?;
        match reply {
            VoiceReply::StreamStarted { stream_id, live } => Ok(Self {
                conn,
                stream_id,
                live,
            }),
            VoiceReply::Error(msg) => Err(io::Error::other(msg)),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected reply for VoiceRequest::StreamStart",
            )),
        }
    }

    #[must_use]
    pub fn is_live(&self) -> bool {
        self.live
    }

    /// 16kHz 모노 s16le PCM 청크를 진행 중인 스트림에 공급한다.
    pub fn feed(&mut self, pcm_s16le: &[u8]) -> io::Result<()> {
        if pcm_s16le.is_empty() {
            return Ok(());
        }
        for chunk in pcm_s16le.chunks(MAX_VOICE_AUDIO_CHUNK_BYTES) {
            let reply = send_voice_on_conn(
                &mut self.conn,
                &VoiceRequest::StreamFeed {
                    stream_id: self.stream_id.clone(),
                    pcm_s16le: chunk.to_vec(),
                },
                Duration::from_secs(5),
            )?;
            match reply {
                VoiceReply::StreamFed => {}
                VoiceReply::Error(msg) => return Err(io::Error::other(msg)),
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "unexpected reply for VoiceRequest::StreamFeed",
                    ));
                }
            }
        }
        Ok(())
    }

    /// 마지막 꼬리 PCM을 보내고 스트리밍 전사 결과를 받는다.
    pub fn finish(mut self, tail_pcm_s16le: &[u8]) -> io::Result<VoiceTranscribeResult> {
        // 꼬리가 단일 프레임 상한을 넘으면 앞부분을 먼저 feed로 흘려 보낸다.
        let (prefix, last_tail) = if tail_pcm_s16le.len() > MAX_VOICE_AUDIO_CHUNK_BYTES {
            let split = tail_pcm_s16le
                .len()
                .saturating_sub(MAX_VOICE_AUDIO_CHUNK_BYTES)
                & !1;
            tail_pcm_s16le.split_at(split)
        } else {
            (&[][..], tail_pcm_s16le)
        };
        if !prefix.is_empty() {
            self.feed(prefix)?;
        }
        let reply = send_voice_on_conn(
            &mut self.conn,
            &VoiceRequest::StreamFinish {
                stream_id: self.stream_id.clone(),
                pcm_s16le: last_tail.to_vec(),
            },
            Duration::from_secs(25),
        )?;
        match reply {
            VoiceReply::Transcribed(res) => Ok(res),
            VoiceReply::Error(msg) => Err(io::Error::other(msg)),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected reply for VoiceRequest::StreamFinish",
            )),
        }
    }

    /// 진행 중인 스트림을 취소한다.
    pub fn cancel(mut self) {
        send_voice_on_conn(
            &mut self.conn,
            &VoiceRequest::StreamCancel {
                stream_id: self.stream_id.clone(),
            },
            Duration::from_secs(2),
        )
        .ok();
    }
}

fn send_voice_on_conn(
    conn: &mut Connection,
    req: &VoiceRequest,
    read_timeout: Duration,
) -> io::Result<VoiceReply> {
    conn.stream.set_read_timeout(Some(read_timeout)).ok();
    conn.stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .ok();
    let frame = Request::Voice(req.clone()).encode()?;
    conn.stream.write_all(&frame)?;
    let (kind, body) = ipc::read_frame(&mut conn.stream)?.ok_or(io::ErrorKind::UnexpectedEof)?;
    match Reply::decode(kind, &body)? {
        Reply::Voice(reply) => Ok(reply),
        Reply::Failed(Failure::BadRequest) => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "krilld does not support voice RPC (restart daemon to update)",
        )),
        Reply::Failed(failure) => Err(io::Error::other(failure.to_string())),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected reply for VoiceRequest",
        )),
    }
}

/// 오류 메시지가 Pipito 미실행·미설치 등 로컬 음성 브리지 불가 상태를 뜻하는지 판정한다.
#[must_use]
pub fn is_pipito_unavailable_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("pipito is not running")
        || lower.contains("pipito is not installed")
        || lower.contains("not_running")
        || lower.contains("not_installed")
        || lower.contains("connection refused")
        || msg.contains(crate::i18n::catalog::daemon_notice::VOICE_PIPITO_NOT_RUNNING.get())
        || msg.contains(crate::i18n::catalog::daemon_notice::VOICE_PIPITO_NOT_INSTALLED.get())
}

/// `krilld`에 `Request::Voice`를 보내는 라이브 IPC 호출기.
#[must_use]
pub fn daemon_voice_call(target: Option<HostTarget>) -> VoiceCall {
    if target.is_none()
        && (cfg!(test)
            || (krill_log::is_test_process() && !krill_proto::daemon::state_dir_isolated()))
    {
        return Arc::new(|_| {
            Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "daemon disabled in unit tests",
            ))
        });
    }
    Arc::new(move |req| {
        let resolved = match &target {
            Some(t) => t.clone(),
            None => HostTarget::local_dev()?,
        };
        let hello = daemon::client_hello(ClientRole::App, "krill-app-voice");
        let mut conn = resolved.connect(&hello).map_err(io::Error::other)?;
        if conn.negotiated.features & FEAT_CONTROL == 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "krilld does not support FEAT_CONTROL",
            ));
        }
        let read_timeout = match req {
            VoiceRequest::Transcribe { .. } | VoiceRequest::StreamFinish { .. } => {
                Duration::from_secs(25)
            }
            _ => Duration::from_secs(5),
        };
        send_voice_on_conn(&mut conn, req, read_timeout)
    })
}

pub fn fetch_status(call: &VoiceCall) -> io::Result<VoiceStatusInfo> {
    match call(&VoiceRequest::Status)? {
        VoiceReply::Status(info) => Ok(info),
        VoiceReply::Error(msg) => Err(io::Error::other(msg)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected voice status reply",
        )),
    }
}

pub fn send_warm(
    call: &VoiceCall,
    target_kind: Option<VoiceTargetKind>,
    target_id: Option<String>,
) -> io::Result<bool> {
    match call(&VoiceRequest::Warm {
        target_kind,
        target_id,
    })? {
        VoiceReply::Warmed { ok } => Ok(ok),
        VoiceReply::Error(msg) => Err(io::Error::other(msg)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected voice warm reply",
        )),
    }
}

pub fn fetch_config(call: &VoiceCall) -> io::Result<VoiceConfig> {
    match call(&VoiceRequest::ConfigGet)? {
        VoiceReply::Config(cfg) => Ok(cfg),
        VoiceReply::Error(msg) => Err(io::Error::other(msg)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected voice config reply",
        )),
    }
}

pub fn update_config(call: &VoiceCall, patch: VoiceConfigPatch) -> io::Result<VoiceConfig> {
    match call(&VoiceRequest::ConfigSet(patch))? {
        VoiceReply::Config(cfg) => Ok(cfg),
        VoiceReply::Error(msg) => Err(io::Error::other(msg)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected voice config update reply",
        )),
    }
}

pub fn send_feedback(
    call: &VoiceCall,
    before: String,
    after: String,
    target_kind: Option<VoiceTargetKind>,
    target_id: Option<String>,
) -> io::Result<VoiceFeedbackResult> {
    match call(&VoiceRequest::Feedback {
        before,
        after,
        target_kind,
        target_id,
    })? {
        VoiceReply::FeedbackRecorded(res) => Ok(res),
        VoiceReply::Error(msg) => Err(io::Error::other(msg)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected voice feedback reply",
        )),
    }
}

/// WAV 바이트를 단일 프레임(<= 384 KiB) 또는 256 KiB 멀티 청크로 `krilld`에 전달해 전사한다.
pub fn transcribe_wav(
    call: &VoiceCall,
    wav_bytes: &[u8],
    target_kind: Option<VoiceTargetKind>,
    target_id: Option<String>,
    refine: Option<bool>,
) -> io::Result<VoiceTranscribeResult> {
    if wav_bytes.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "empty audio recording",
        ));
    }
    if wav_bytes.len() <= SINGLE_FRAME_WAV_MAX {
        return match call(&VoiceRequest::Transcribe {
            audio_wav: wav_bytes.to_vec(),
            target_kind,
            target_id,
            refine,
            upload_id: None,
            chunk_index: 0,
            total_chunks: 1,
        })? {
            VoiceReply::Transcribed(res) => Ok(res),
            VoiceReply::Error(msg) => Err(io::Error::other(msg)),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected voice transcribe reply",
            )),
        };
    }

    let chunks: Vec<&[u8]> = wav_bytes.chunks(CHUNK_WAV_BYTES).collect();
    let total_chunks = u16::try_from(chunks.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "recording too long"))?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let upload_id = format!("desk-{}-{stamp:x}", std::process::id());

    for (idx, chunk) in chunks.into_iter().enumerate() {
        let chunk_index = u16::try_from(idx).unwrap_or(u16::MAX);
        let reply = call(&VoiceRequest::Transcribe {
            audio_wav: chunk.to_vec(),
            target_kind,
            target_id: target_id.clone(),
            refine,
            upload_id: Some(upload_id.clone()),
            chunk_index,
            total_chunks,
        })?;
        let is_last = idx + 1 == usize::from(total_chunks);
        match reply {
            VoiceReply::ChunkAccepted { .. } if !is_last => {}
            VoiceReply::Transcribed(res) if is_last => return Ok(res),
            VoiceReply::Error(msg) => return Err(io::Error::other(msg)),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unexpected chunked transcribe reply",
                ));
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "chunked transcription finished without result",
    ))
}

fn is_function_key(key: &str) -> bool {
    key.strip_prefix(['f', 'F']).is_some_and(|n| {
        !n.is_empty()
            && !n.starts_with('0')
            && n.bytes().all(|b| b.is_ascii_digit())
            && matches!(n.parse::<u8>(), Ok(1..=20))
    })
}

/// gpui `Keystroke`를 저장용 정규 단축키 문자열(예: `"Alt+Shift+Space"`)로 변환한다.
/// 단독 수식키·`Escape`·Shift 단독 일반 키는 거부해 `None`을 반환한다.
#[must_use]
pub fn format_keystroke(ks: &gpui::Keystroke) -> Option<String> {
    let raw_key = ks.key.trim().to_ascii_lowercase();
    if raw_key.is_empty()
        || matches!(
            raw_key.as_str(),
            "escape"
                | "shift"
                | "control"
                | "alt"
                | "platform"
                | "meta"
                | "super"
                | "command"
                | "cmd"
                | "option"
        )
    {
        return None;
    }
    // 기능키(F1~F20)는 단독/수식 조합을 허용하지만, 그 외 키는 Ctrl/Alt/Cmd 중 하나 이상을 요구해
    // Shift+A 같은 대문자 타이핑을 가로채지 않는다.
    if !is_function_key(&raw_key)
        && !ks.modifiers.control
        && !ks.modifiers.alt
        && !ks.modifiers.platform
    {
        return None;
    }
    let mut parts = Vec::new();
    if ks.modifiers.control {
        parts.push("Ctrl");
    }
    if ks.modifiers.alt {
        parts.push("Alt");
    }
    if ks.modifiers.shift {
        parts.push("Shift");
    }
    if ks.modifiers.platform {
        parts.push("Cmd");
    }
    let key_label = canonical_key_label(&raw_key);
    parts.push(key_label.as_str());
    Some(parts.join("+"))
}

/// 현재 눌린 `Keystroke`가 설정된 단축키 문자열(예: `"Alt+Shift+Space"`)과 일치하는지 판정한다.
#[must_use]
pub fn matches_shortcut(ks: &gpui::Keystroke, shortcut: &str) -> bool {
    let effective = if shortcut.trim().is_empty() {
        DEFAULT_DESKTOP_SHORTCUT
    } else {
        shortcut.trim()
    };
    let mut want_ctrl = false;
    let mut want_alt = false;
    let mut want_shift = false;
    let mut want_cmd = false;
    let mut want_key: Option<String> = None;

    for token in effective.split('+') {
        let norm = token.trim().to_ascii_lowercase();
        match norm.as_str() {
            "ctrl" | "control" => want_ctrl = true,
            "alt" | "opt" | "option" => want_alt = true,
            "shift" => want_shift = true,
            "cmd" | "command" | "meta" | "super" | "platform" => want_cmd = true,
            "" => {}
            other => want_key = Some(normalize_key_name(other)),
        }
    }
    let Some(expected_key) = want_key else {
        return false;
    };
    ks.modifiers.control == want_ctrl
        && ks.modifiers.alt == want_alt
        && ks.modifiers.shift == want_shift
        && ks.modifiers.platform == want_cmd
        && normalize_key_name(&ks.key) == expected_key
}

/// UI 키캡 표시용 문자열(macOS 기호 또는 Windows/Linux 텍스트).
#[must_use]
pub fn display_shortcut(shortcut: &str) -> String {
    let effective = if shortcut.trim().is_empty() {
        DEFAULT_DESKTOP_SHORTCUT
    } else {
        shortcut.trim()
    };
    #[cfg(target_os = "macos")]
    {
        let mut out = String::new();
        for token in effective.split('+') {
            match token.trim().to_ascii_lowercase().as_str() {
                "ctrl" | "control" => out.push('⌃'),
                "alt" | "opt" | "option" => out.push('⌥'),
                "shift" => out.push('⇧'),
                "cmd" | "command" | "meta" | "super" | "platform" => out.push('⌘'),
                "space" => out.push_str("Space"),
                other => out.push_str(&canonical_key_label(other)),
            }
        }
        out
    }
    #[cfg(not(target_os = "macos"))]
    {
        let platform_label = if cfg!(windows) { "Win" } else { "Super" };
        effective
            .split('+')
            .filter_map(|token| {
                let norm = token.trim().to_ascii_lowercase();
                if norm.is_empty() {
                    return None;
                }
                Some(match norm.as_str() {
                    "ctrl" | "control" => "Ctrl".to_owned(),
                    "alt" | "opt" | "option" => "Alt".to_owned(),
                    "shift" => "Shift".to_owned(),
                    "cmd" | "command" | "meta" | "super" | "platform" => platform_label.to_owned(),
                    other => canonical_key_label(other),
                })
            })
            .collect::<Vec<_>>()
            .join("+")
    }
}

fn normalize_key_name(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        " " | "space" | "spacebar" => "space".to_owned(),
        "return" | "enter" => "enter".to_owned(),
        other => other.to_owned(),
    }
}

fn canonical_key_label(raw: &str) -> String {
    match normalize_key_name(raw).as_str() {
        "space" => "Space".to_owned(),
        "enter" => "Enter".to_owned(),
        "tab" => "Tab".to_owned(),
        "backspace" => "Backspace".to_owned(),
        other if other.len() == 1 => other.to_ascii_uppercase(),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                None => String::new(),
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn shortcut_format_and_match_roundtrip() {
        let ks = gpui::Keystroke {
            modifiers: gpui::Modifiers {
                alt: true,
                shift: true,
                ..gpui::Modifiers::default()
            },
            key: "space".to_owned(),
            key_char: None,
        };
        assert_eq!(format_keystroke(&ks).as_deref(), Some("Alt+Shift+Space"));
        assert!(matches_shortcut(&ks, "Alt+Shift+Space"));
        assert!(matches_shortcut(&ks, "Option+Shift+Space"));
        assert!(!matches_shortcut(&ks, "Cmd+Shift+Space"));

        // Bare key without modifiers is rejected
        let bare = gpui::Keystroke {
            modifiers: gpui::Modifiers::default(),
            key: "v".to_owned(),
            key_char: Some("v".to_owned()),
        };
        assert_eq!(format_keystroke(&bare), None);

        // Shift-only printable key is rejected so uppercase typing is never hijacked
        let shift_a = gpui::Keystroke {
            modifiers: gpui::Modifiers {
                shift: true,
                ..gpui::Modifiers::default()
            },
            key: "a".to_owned(),
            key_char: Some("A".to_owned()),
        };
        assert_eq!(format_keystroke(&shift_a), None);

        // Function keys F1..=F20 are allowed bare or with Shift
        let f8 = gpui::Keystroke {
            modifiers: gpui::Modifiers::default(),
            key: "f8".to_owned(),
            key_char: None,
        };
        assert_eq!(format_keystroke(&f8).as_deref(), Some("F8"));
        assert!(matches_shortcut(&f8, "F8"));

        let shift_f8 = gpui::Keystroke {
            modifiers: gpui::Modifiers {
                shift: true,
                ..gpui::Modifiers::default()
            },
            key: "f8".to_owned(),
            key_char: None,
        };
        assert_eq!(format_keystroke(&shift_f8).as_deref(), Some("Shift+F8"));
        assert!(matches_shortcut(&shift_f8, "Shift+F8"));

        let f1 = gpui::Keystroke {
            modifiers: gpui::Modifiers::default(),
            key: "f1".to_owned(),
            key_char: None,
        };
        assert_eq!(format_keystroke(&f1).as_deref(), Some("F1"));

        let f20 = gpui::Keystroke {
            modifiers: gpui::Modifiers::default(),
            key: "f20".to_owned(),
            key_char: None,
        };
        assert_eq!(format_keystroke(&f20).as_deref(), Some("F20"));

        // Out-of-range function-key names (F0, F21, F99) must be rejected when bare or Shift-only
        for invalid in ["f0", "f01", "f21", "f99"] {
            let bare_bad = gpui::Keystroke {
                modifiers: gpui::Modifiers::default(),
                key: invalid.to_owned(),
                key_char: None,
            };
            assert_eq!(
                format_keystroke(&bare_bad),
                None,
                "{invalid} must be rejected"
            );
            let shift_bad = gpui::Keystroke {
                modifiers: gpui::Modifiers {
                    shift: true,
                    ..gpui::Modifiers::default()
                },
                key: invalid.to_owned(),
                key_char: None,
            };
            assert_eq!(
                format_keystroke(&shift_bad),
                None,
                "Shift+{invalid} must be rejected"
            );
        }
    }

    #[test]
    fn transcribe_wav_chunks_large_audio_and_single_frames_small_audio() {
        let seen: Arc<Mutex<Vec<(u16, u16, usize)>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_clone = Arc::clone(&seen);
        let call: VoiceCall = Arc::new(move |req| match req {
            VoiceRequest::Transcribe {
                audio_wav,
                upload_id,
                chunk_index,
                total_chunks,
                ..
            } => {
                seen_clone
                    .lock()
                    .unwrap()
                    .push((*chunk_index, *total_chunks, audio_wav.len()));
                if chunk_index + 1 < *total_chunks {
                    Ok(VoiceReply::ChunkAccepted {
                        upload_id: upload_id.clone().unwrap_or_default(),
                        received: chunk_index + 1,
                        total: *total_chunks,
                    })
                } else {
                    Ok(VoiceReply::Transcribed(VoiceTranscribeResult {
                        silence: false,
                        raw: "ok".to_owned(),
                        text: "OK.".to_owned(),
                        refined: true,
                        refine_error: None,
                        asr_ms: 50,
                        refine_ms: 20,
                    }))
                }
            }
            _ => unreachable!(),
        });

        // Small -> single frame
        let small = vec![1u8; 1024];
        let res = transcribe_wav(
            &call,
            &small,
            Some(VoiceTargetKind::Session),
            Some("1".into()),
            None,
        )
        .unwrap();
        assert_eq!(res.text, "OK.");
        assert_eq!(*seen.lock().unwrap(), vec![(0, 1, 1024)]);

        // Large (600 KiB) -> 3 chunks of 256, 256, 88 KiB
        seen.lock().unwrap().clear();
        let large = vec![2u8; 600 * 1024];
        let res = transcribe_wav(
            &call,
            &large,
            Some(VoiceTargetKind::GroupChat),
            Some("g1".into()),
            Some(false),
        )
        .unwrap();
        assert_eq!(res.text, "OK.");
        assert_eq!(
            *seen.lock().unwrap(),
            vec![(0, 3, 256 * 1024), (1, 3, 256 * 1024), (2, 3, 88 * 1024)]
        );
    }

    #[test]
    fn pipito_unavailable_error_classifier_matches_expected_messages() {
        assert!(is_pipito_unavailable_error("Pipito is not running"));
        assert!(is_pipito_unavailable_error("Pipito is not installed"));
        assert!(is_pipito_unavailable_error("status: not_running"));
        assert!(is_pipito_unavailable_error(
            "Connection refused (os error 61)"
        ));
        assert!(is_pipito_unavailable_error(
            crate::i18n::catalog::daemon_notice::VOICE_PIPITO_NOT_RUNNING.get()
        ));
        assert!(is_pipito_unavailable_error(
            crate::i18n::catalog::daemon_notice::VOICE_PIPITO_NOT_INSTALLED.get()
        ));
        assert!(!is_pipito_unavailable_error("Microphone permission denied"));
        assert!(!is_pipito_unavailable_error("empty audio recording"));
    }
}
