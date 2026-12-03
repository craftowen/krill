//! 데스크톱 16kHz 모노 16-bit PCM WAV 녹음기(외부 오디오 크레이트 없음).
//!
//! - macOS: `AudioToolbox.framework` `AudioQueueNewInput` (16kHz, 1ch, s16le)
//! - Windows: `winmm` `waveIn*` (16kHz, 1ch, s16le, `CALLBACK_EVENT`)
//! - Linux: `pw-record` / `arecord` 자식 프로세스(오디오 하드웨어 없는 CI에서도 깨끗이 컴파일)

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

/// 실시간 마이크 입력 레벨(0.0..=1.0)을 락 없이 공유 읽기하는 핸들.
#[derive(Clone, Debug)]
pub struct AudioLevelHandle {
    bits: Arc<AtomicU32>,
}

impl Default for AudioLevelHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioLevelHandle {
    /// 초기값 0.0으로 새 공유 레벨 핸들을 만든다.
    #[must_use]
    pub fn new() -> Self {
        Self {
            bits: Arc::new(AtomicU32::new(0.0_f32.to_bits())),
        }
    }

    /// 최근 측정된 정규화 마이크 레벨(0.0..=1.0)을 읽는다.
    #[must_use]
    pub fn get(&self) -> f32 {
        let v = f32::from_bits(self.bits.load(Ordering::Relaxed));
        if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// 정규화 마이크 레벨(0.0..=1.0)을 기록한다.
    pub fn set(&self, level: f32) {
        let clamped = if level.is_finite() {
            level.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.bits.store(clamped.to_bits(), Ordering::Relaxed);
    }

    /// 내부 `Arc<AtomicU32>` 핸들을 반환한다.
    #[must_use]
    pub fn as_atomic(&self) -> &Arc<AtomicU32> {
        &self.bits
    }
}

/// Pipito 오버레이와 동일한 dB 스케일(`((20 * log10(rms) + 50) / 38).clamp(0, 1)`)로
/// 정규화 RMS(0.0..=1.0)를 미터 레벨로 변환한다.
#[must_use]
pub fn rms_to_pipito_level(rms: f32) -> f32 {
    if !rms.is_finite() || rms <= 1e-6 {
        return 0.0;
    }
    ((20.0 * rms.log10() + 50.0) / 38.0).clamp(0.0, 1.0)
}

/// s16le 바이트 버퍼의 실시간 마이크 레벨(0.0..=1.0)을 계산한다.
#[must_use]
pub fn pcm_s16le_level(pcm_bytes: &[u8]) -> f32 {
    let chunks = pcm_bytes.as_chunks::<2>().0;
    if chunks.is_empty() {
        return 0.0;
    }
    let mut sum_sq = 0.0_f64;
    for &[lo, hi] in chunks {
        let sample = f64::from(i16::from_le_bytes([lo, hi])) / 32_768.0;
        sum_sq += sample * sample;
    }
    let count = f64::from(u32::try_from(chunks.len()).unwrap_or(u32::MAX));
    #[expect(
        clippy::cast_possible_truncation,
        reason = "normalized RMS is bounded in 0.0..=1.0"
    )]
    let rms = (sum_sq / count).sqrt() as f32;
    rms_to_pipito_level(rms)
}

/// 16-bit PCM 샘플 슬라이스의 실시간 마이크 레벨(0.0..=1.0)을 계산한다.
#[must_use]
pub fn pcm_i16_level(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut sum_sq = 0.0_f64;
    for &sample in samples {
        let s = f64::from(sample) / 32_768.0;
        sum_sq += s * s;
    }
    let count = f64::from(u32::try_from(samples.len()).unwrap_or(u32::MAX));
    #[expect(
        clippy::cast_possible_truncation,
        reason = "normalized RMS is bounded in 0.0..=1.0"
    )]
    let rms = (sum_sq / count).sqrt() as f32;
    rms_to_pipito_level(rms)
}

/// 녹음 완료 후 원시 16kHz 모노 s16le PCM을 보유한다.
/// 스트리밍 마무리 시 마지막 꼬리만 잘라 보내고, 배치 폴백 시에만 WAV 헤더를 생성한다.
#[derive(Debug)]
pub struct StoppedAudio {
    pcm_s16le: Vec<u8>,
}

impl StoppedAudio {
    /// 이미 스트리밍으로 전송한 `byte_offset`(짝수 바이트) 이후의 남은 s16le 꼬리를 반환한다.
    #[must_use]
    pub fn tail_s16le(&self, byte_offset: usize) -> Vec<u8> {
        let start = (byte_offset & !1).min(self.pcm_s16le.len());
        let end = self.pcm_s16le.len() & !1;
        if start >= end {
            return Vec::new();
        }
        self.pcm_s16le.get(start..end).unwrap_or(&[]).to_vec()
    }

    /// 전체 녹음을 16kHz 모노 WAV 바이트로 감싼다(배치 폴백 전용).
    #[must_use]
    pub fn into_wav(self) -> Vec<u8> {
        wrap_s16le_wav_16k_mono(&self.pcm_s16le)
    }
}

/// 녹음 중 누적되는 16kHz 모노 s16le PCM을 백그라운드 스트리밍 스레드에서 읽기 위한 핸들.
#[derive(Clone, Debug)]
pub struct AudioPcmTap {
    inner: imp::PcmTapInner,
}

impl AudioPcmTap {
    /// `byte_offset`(누적 읽은 s16le 바이트 수) 이후 새로 녹음된 s16le 청크를 복사하고 오프셋을 전진시킨다.
    #[must_use]
    pub fn read_s16le_since(&self, byte_offset: &mut usize) -> Vec<u8> {
        self.inner.read_s16le_since(byte_offset)
    }
}

/// 16kHz 모노 16-bit PCM 샘플 슬라이스를 표준 44바이트 RIFF/WAVE 바이트로 감싼다.
#[must_use]
pub fn encode_wav_16k_mono(samples: &[i16]) -> Vec<u8> {
    let data_bytes = u32::try_from(samples.len().saturating_mul(2)).unwrap_or(u32::MAX - 36);
    let riff_size = data_bytes.saturating_add(36);
    let mut out = Vec::with_capacity(44_usize.saturating_add(samples.len().saturating_mul(2)));
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // AudioFormat = PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // NumChannels = 1
    out.extend_from_slice(&16_000u32.to_le_bytes()); // SampleRate = 16000
    out.extend_from_slice(&32_000u32.to_le_bytes()); // ByteRate = 16000 * 1 * 2
    out.extend_from_slice(&2u16.to_le_bytes()); // BlockAlign = 2
    out.extend_from_slice(&16u16.to_le_bytes()); // BitsPerSample = 16
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

/// 원시 s16le 바이트열을 16kHz 모노 WAV 바이트로 감싼다.
#[must_use]
pub fn wrap_s16le_wav_16k_mono(pcm_bytes: &[u8]) -> Vec<u8> {
    let even_len = pcm_bytes.len() & !1;
    let data_bytes = u32::try_from(even_len).unwrap_or(u32::MAX - 36);
    let riff_size = data_bytes.saturating_add(36);
    let mut out = Vec::with_capacity(44_usize.saturating_add(even_len));
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&16_000u32.to_le_bytes());
    out.extend_from_slice(&32_000u32.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    if let Some(slice) = pcm_bytes.get(..even_len) {
        out.extend_from_slice(slice);
    }
    out
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;

    use super::{
        AudioLevelHandle, AudioPcmTap, StoppedAudio, encode_wav_16k_mono, pcm_s16le_level,
    };

    /// 직전 녹음의 백그라운드 `AudioQueueDispose`가 끝나기 전에 새 녹음이 열릴 때 충돌을 막는다.
    static PENDING_DISPOSE: Mutex<Option<thread::JoinHandle<()>>> = Mutex::new(None);

    struct SendQueue(AudioQueueRef);

    // SAFETY: `AudioQueueStop(queue, 1)`이 완료된 뒤 단일 정리 스레드에서 `AudioQueueDispose`만 호출한다.
    unsafe impl Send for SendQueue {}

    #[derive(Clone, Debug)]
    pub(super) struct PcmTapInner {
        samples: Arc<CaptureState>,
    }

    impl PcmTapInner {
        pub(super) fn read_s16le_since(&self, byte_offset: &mut usize) -> Vec<u8> {
            let sample_offset = *byte_offset / 2;
            let guard = self
                .samples
                .samples
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if sample_offset >= guard.len() {
                return Vec::new();
            }
            let slice = guard.get(sample_offset..).unwrap_or(&[]);
            let mut out = Vec::with_capacity(slice.len().saturating_mul(2));
            for &s in slice {
                out.extend_from_slice(&s.to_le_bytes());
            }
            *byte_offset = guard.len().saturating_mul(2);
            out
        }
    }

    fn join_pending_dispose() {
        let handle = PENDING_DISPOSE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(h) = handle {
            h.join().ok();
        }
    }

    const K_AUDIO_FORMAT_LINEAR_PCM: u32 = u32::from_be_bytes(*b"lpcm");
    const K_AUDIO_FORMAT_FLAG_IS_SIGNED_INTEGER: u32 = 1 << 2;
    const K_AUDIO_FORMAT_FLAG_IS_PACKED: u32 = 1 << 3;
    const BUFFER_COUNT: usize = 6;
    /// 20ms @ 16kHz mono 16-bit = 640 bytes.
    const BUFFER_BYTES: u32 = 640;
    /// 최대 녹음 샘플 수(약 120초).
    const MAX_SAMPLES: usize = 16_000 * 120;

    type OSStatus = i32;
    type AudioQueueRef = *mut c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct AudioStreamBasicDescription {
        sample_rate: f64,
        format_id: u32,
        format_flags: u32,
        bytes_per_packet: u32,
        frames_per_packet: u32,
        bytes_per_frame: u32,
        channels_per_frame: u32,
        bits_per_channel: u32,
        reserved: u32,
    }

    #[repr(C)]
    struct AudioQueueBuffer {
        audio_data_bytes_capacity: u32,
        audio_data: *mut c_void,
        audio_data_byte_size: u32,
        user_data: *mut c_void,
        packet_description_capacity: u32,
        packet_descriptions: *const c_void,
        packet_description_count: u32,
    }

    type AudioQueueBufferRef = *mut AudioQueueBuffer;

    type AudioQueueInputCallback = extern "C" fn(
        user_data: *mut c_void,
        aq: AudioQueueRef,
        buffer: AudioQueueBufferRef,
        start_time: *const c_void,
        num_packets: u32,
        packet_descs: *const c_void,
    );

    #[link(name = "AudioToolbox", kind = "framework")]
    unsafe extern "C" {
        fn AudioQueueNewInput(
            in_format: *const AudioStreamBasicDescription,
            in_callback_proc: AudioQueueInputCallback,
            in_user_data: *mut c_void,
            in_callback_run_loop: *mut c_void,
            in_callback_run_loop_mode: *mut c_void,
            in_flags: u32,
            out_aq: *mut AudioQueueRef,
        ) -> OSStatus;
        fn AudioQueueAllocateBuffer(
            in_aq: AudioQueueRef,
            in_buffer_byte_size: u32,
            out_buffer: *mut AudioQueueBufferRef,
        ) -> OSStatus;
        fn AudioQueueEnqueueBuffer(
            in_aq: AudioQueueRef,
            in_buffer: AudioQueueBufferRef,
            in_num_packet_descs: u32,
            in_packet_descs: *const c_void,
        ) -> OSStatus;
        fn AudioQueueStart(in_aq: AudioQueueRef, in_start_time: *const c_void) -> OSStatus;
        fn AudioQueueStop(in_aq: AudioQueueRef, in_immediate: u8) -> OSStatus;
        fn AudioQueueDispose(in_aq: AudioQueueRef, in_immediate: u8) -> OSStatus;
    }

    #[derive(Debug)]
    struct CaptureState {
        samples: Mutex<Vec<i16>>,
        running: AtomicBool,
        level: AudioLevelHandle,
    }

    extern "C" fn input_callback(
        user_data: *mut c_void,
        aq: AudioQueueRef,
        buffer: AudioQueueBufferRef,
        _start_time: *const c_void,
        _num_packets: u32,
        _packet_descs: *const c_void,
    ) {
        std::panic::catch_unwind(|| {
            if user_data.is_null() || buffer.is_null() {
                return;
            }
            // SAFETY: `user_data`는 `AudioRecorder`가 `AudioQueueDispose` 전까지 유지하는 `CaptureState` 포인터다.
            let state = unsafe { &*(user_data as *const CaptureState) };
            // SAFETY: CoreAudio 콜백은 유효한 `AudioQueueBufferRef`를 전달한다.
            let buf = unsafe { &*buffer };
            if !buf.audio_data.is_null() && buf.audio_data_byte_size >= 2 {
                let sample_count = (buf.audio_data_byte_size as usize) / 2;
                // SAFETY: `audio_data`는 `audio_data_byte_size` 바이트의 s16le 버퍼를 가리킨다.
                let bytes = unsafe {
                    std::slice::from_raw_parts(buf.audio_data as *const u8, sample_count * 2)
                };
                state.level.set(pcm_s16le_level(bytes));
                let mut guard = state
                    .samples
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let remaining = MAX_SAMPLES.saturating_sub(guard.len());
                for &[lo, hi] in bytes.as_chunks::<2>().0.iter().take(remaining) {
                    guard.push(i16::from_le_bytes([lo, hi]));
                }
            }
            if state.running.load(Ordering::Acquire) {
                // SAFETY: 실행 중인 큐에 소유 버퍼를 다시 넣는다.
                let _ = unsafe { AudioQueueEnqueueBuffer(aq, buffer, 0, ptr::null()) };
            }
        })
        .ok();
    }

    pub struct AudioRecorder {
        queue: AudioQueueRef,
        state: *const CaptureState,
        // Drop 안전성을 위해 Arc로 소유권을 유지한다.
        owner: Arc<CaptureState>,
    }

    // SAFETY: `AudioQueueRef`는 CoreAudio 스레드 안전 API(`AudioQueueStop`/`AudioQueueDispose`)로만 닫는다.
    unsafe impl Send for AudioRecorder {}

    impl std::fmt::Debug for AudioRecorder {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("AudioRecorder").finish_non_exhaustive()
        }
    }

    impl AudioRecorder {
        pub fn start() -> Result<Self, String> {
            Self::start_with_level(AudioLevelHandle::new())
        }

        pub fn start_with_level(level: AudioLevelHandle) -> Result<Self, String> {
            join_pending_dispose();
            let fmt = AudioStreamBasicDescription {
                sample_rate: 16_000.0,
                format_id: K_AUDIO_FORMAT_LINEAR_PCM,
                format_flags: K_AUDIO_FORMAT_FLAG_IS_SIGNED_INTEGER | K_AUDIO_FORMAT_FLAG_IS_PACKED,
                bytes_per_packet: 2,
                frames_per_packet: 1,
                bytes_per_frame: 2,
                channels_per_frame: 1,
                bits_per_channel: 16,
                reserved: 0,
            };
            let state = Arc::new(CaptureState {
                samples: Mutex::new(Vec::with_capacity(16_000 * 4)),
                running: AtomicBool::new(true),
                level,
            });
            let state_ptr = Arc::as_ptr(&state);
            let mut queue: AudioQueueRef = ptr::null_mut();

            // SAFETY: 유효한 `fmt`, 콜백, `state_ptr`로 새 입력 AudioQueue를 생성한다.
            let status = unsafe {
                AudioQueueNewInput(
                    &raw const fmt,
                    input_callback,
                    state_ptr as *mut c_void,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    &raw mut queue,
                )
            };
            if status != 0 || queue.is_null() {
                return Err(format!(
                    "Microphone unavailable (AudioQueueNewInput {status})"
                ));
            }

            for _ in 0..BUFFER_COUNT {
                let mut buf: AudioQueueBufferRef = ptr::null_mut();
                // SAFETY: 생성된 `queue`에 `BUFFER_BYTES` 크기 버퍼를 할당한다.
                let alloc_status =
                    unsafe { AudioQueueAllocateBuffer(queue, BUFFER_BYTES, &raw mut buf) };
                if alloc_status != 0 || buf.is_null() {
                    // SAFETY: 실패 시 생성된 큐를 즉시 정리한다.
                    let _ = unsafe { AudioQueueDispose(queue, 1) };
                    return Err(format!(
                        "Microphone buffer allocation failed ({alloc_status})"
                    ));
                }
                // SAFETY: 방금 할당한 버퍼를 큐에 적재한다.
                let enq_status = unsafe { AudioQueueEnqueueBuffer(queue, buf, 0, ptr::null()) };
                if enq_status != 0 {
                    // SAFETY: 실패 시 큐를 즉시 정리한다.
                    let _ = unsafe { AudioQueueDispose(queue, 1) };
                    return Err(format!("Microphone buffer enqueue failed ({enq_status})"));
                }
            }

            // SAFETY: 버퍼 적재가 끝난 큐의 녹음을 시작한다.
            let start_status = unsafe { AudioQueueStart(queue, ptr::null()) };
            if start_status != 0 {
                // SAFETY: 시작 실패 시 큐를 즉시 정리한다.
                let _ = unsafe { AudioQueueDispose(queue, 1) };
                return Err(format!(
                    "Microphone start failed ({start_status}); check macOS Microphone permission"
                ));
            }

            Ok(Self {
                queue,
                state: state_ptr,
                owner: state,
            })
        }

        #[must_use]
        pub fn level(&self) -> f32 {
            self.owner.level.get()
        }

        #[must_use]
        pub fn level_handle(&self) -> AudioLevelHandle {
            self.owner.level.clone()
        }

        #[must_use]
        pub fn pcm_tap(&self) -> AudioPcmTap {
            AudioPcmTap {
                inner: PcmTapInner {
                    samples: Arc::clone(&self.owner),
                },
            }
        }

        fn teardown(&mut self) {
            if !self.queue.is_null() {
                self.owner.running.store(false, Ordering::Release);
                // SAFETY: 즉시 정지하여 진행 중 콜백을 드레인한다.
                let _ = unsafe { AudioQueueStop(self.queue, 1) };
                // SAFETY: 동기 해제로 모든 콜백 종료를 보장한다(`owner` 해제 전).
                let _ = unsafe { AudioQueueDispose(self.queue, 1) };
                self.queue = ptr::null_mut();
            }
            self.owner.level.set(0.0);
            let _ = self.state;
        }

        /// 녹음을 즉시 중지하고 누적 PCM을 회수한다. `AudioQueueDispose`는 백그라운드로 넘겨
        /// 정지→전사 크리티컬 패스에서 CoreAudio/블루투스 해제 지연을 제거한다.
        pub fn stop_raw(mut self) -> Result<StoppedAudio, String> {
            let queue = self.queue;
            self.queue = ptr::null_mut();
            if !queue.is_null() {
                self.owner.running.store(false, Ordering::Release);
                // SAFETY: 즉시 정지하여 진행 중 입력 콜백을 모두 드레인한다.
                let _ = unsafe { AudioQueueStop(queue, 1) };
            }
            self.owner.level.set(0.0);
            let samples = {
                let mut guard = self
                    .owner
                    .samples
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                std::mem::take(&mut *guard)
            };
            if !queue.is_null() {
                let send_q = SendQueue(queue);
                let owner_keepalive = Arc::clone(&self.owner);
                let spawned = thread::Builder::new()
                    .name("krill-audio-dispose".to_owned())
                    .stack_size(128 * 1024)
                    .spawn(move || {
                        let q = send_q;
                        // SAFETY: `AudioQueueStop` 완료 후 `owner_keepalive`가 살아 있는 동안 큐를 해제한다.
                        let _ = unsafe { AudioQueueDispose(q.0, 1) };
                        drop(owner_keepalive);
                    });
                match spawned {
                    Ok(handle) => {
                        let prev = PENDING_DISPOSE
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .replace(handle);
                        if let Some(old) = prev {
                            old.join().ok();
                        }
                    }
                    Err(_) => {
                        // SAFETY: 스레드 생성 실패 시 동기로 해제해 리소스 누수를 막는다.
                        let _ = unsafe { AudioQueueDispose(queue, 1) };
                    }
                }
            }
            if samples.is_empty() {
                return Err("No audio captured from microphone".to_owned());
            }
            let mut pcm_s16le = Vec::with_capacity(samples.len().saturating_mul(2));
            for s in samples {
                pcm_s16le.extend_from_slice(&s.to_le_bytes());
            }
            Ok(StoppedAudio { pcm_s16le })
        }

        pub fn stop(self) -> Result<Vec<u8>, String> {
            let stopped = self.stop_raw()?;
            let _ = encode_wav_16k_mono;
            Ok(stopped.into_wav())
        }

        pub fn cancel(mut self) {
            self.teardown();
        }
    }

    impl Drop for AudioRecorder {
        fn drop(&mut self) {
            self.teardown();
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;

    use super::{AudioLevelHandle, AudioPcmTap, StoppedAudio, wrap_s16le_wav_16k_mono};

    #[derive(Clone, Debug)]
    pub(super) struct PcmTapInner {
        pcm: Arc<Mutex<Vec<u8>>>,
    }

    impl PcmTapInner {
        pub(super) fn read_s16le_since(&self, byte_offset: &mut usize) -> Vec<u8> {
            let start = *byte_offset & !1;
            let guard = self
                .pcm
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let end = guard.len() & !1;
            if start >= end {
                return Vec::new();
            }
            let out = guard.get(start..end).unwrap_or(&[]).to_vec();
            *byte_offset = end;
            out
        }
    }

    const WAVE_MAPPER: u32 = u32::MAX;
    const WAVE_FORMAT_PCM: u16 = 1;
    const CALLBACK_EVENT: u32 = 0x0005_0000;
    const WHDR_DONE: u32 = 0x0000_0001;
    const BUFFER_COUNT: usize = 6;
    /// 20ms @ 16kHz mono 16-bit = 640 bytes.
    const BUFFER_BYTES: usize = 640;
    const MAX_PCM_BYTES: usize = 16_000 * 2 * 120;

    type HWaveIn = *mut c_void;
    type MmResult = u32;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct WaveFormatEx {
        w_format_tag: u16,
        n_channels: u16,
        n_samples_per_sec: u32,
        n_avg_bytes_per_sec: u32,
        n_block_align: u16,
        w_bits_per_sample: u16,
        cb_size: u16,
    }

    #[repr(C)]
    struct WaveHdr {
        lp_data: *mut u8,
        dw_buffer_length: u32,
        dw_bytes_recorded: u32,
        dw_user: usize,
        dw_flags: u32,
        dw_loops: u32,
        lp_next: *mut WaveHdr,
        reserved: usize,
    }

    #[link(name = "winmm")]
    unsafe extern "system" {
        fn waveInOpen(
            phwi: *mut HWaveIn,
            u_device_id: u32,
            pwfx: *const WaveFormatEx,
            dw_callback: usize,
            dw_instance: usize,
            fdw_open: u32,
        ) -> MmResult;
        fn waveInPrepareHeader(hwi: HWaveIn, pwh: *mut WaveHdr, cbwh: u32) -> MmResult;
        fn waveInUnprepareHeader(hwi: HWaveIn, pwh: *mut WaveHdr, cbwh: u32) -> MmResult;
        fn waveInAddBuffer(hwi: HWaveIn, pwh: *mut WaveHdr, cbwh: u32) -> MmResult;
        fn waveInStart(hwi: HWaveIn) -> MmResult;
        fn waveInStop(hwi: HWaveIn) -> MmResult;
        fn waveInReset(hwi: HWaveIn) -> MmResult;
        fn waveInClose(hwi: HWaveIn) -> MmResult;
    }

    pub struct AudioRecorder {
        stop_flag: Arc<AtomicBool>,
        pcm: Arc<Mutex<Vec<u8>>>,
        level: AudioLevelHandle,
        worker: Option<thread::JoinHandle<()>>,
    }

    impl std::fmt::Debug for AudioRecorder {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("AudioRecorder").finish_non_exhaustive()
        }
    }

    impl AudioRecorder {
        pub fn start() -> Result<Self, String> {
            Self::start_with_level(AudioLevelHandle::new())
        }

        pub fn start_with_level(level: AudioLevelHandle) -> Result<Self, String> {
            let stop_flag = Arc::new(AtomicBool::new(false));
            let pcm = Arc::new(Mutex::new(Vec::with_capacity(16_000 * 8)));
            let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
            let stop_bg = Arc::clone(&stop_flag);
            let pcm_bg = Arc::clone(&pcm);
            let level_bg = level.clone();

            let worker = thread::Builder::new()
                .name("krill-win-audio".to_owned())
                .spawn(move || {
                    run_winmm_capture(&stop_bg, &pcm_bg, &level_bg, &tx);
                })
                .map_err(|e| format!("Audio thread start failed: {e}"))?;

            match rx.recv() {
                Ok(Ok(())) => Ok(Self {
                    stop_flag,
                    pcm,
                    level,
                    worker: Some(worker),
                }),
                Ok(Err(msg)) => {
                    worker.join().ok();
                    Err(msg)
                }
                Err(_) => {
                    worker.join().ok();
                    Err("Audio capture initialization failed".to_owned())
                }
            }
        }

        #[must_use]
        pub fn level(&self) -> f32 {
            self.level.get()
        }

        #[must_use]
        pub fn level_handle(&self) -> AudioLevelHandle {
            self.level.clone()
        }

        #[must_use]
        pub fn pcm_tap(&self) -> AudioPcmTap {
            AudioPcmTap {
                inner: PcmTapInner {
                    pcm: Arc::clone(&self.pcm),
                },
            }
        }

        pub fn stop_raw(mut self) -> Result<StoppedAudio, String> {
            self.stop_flag.store(true, Ordering::Release);
            if let Some(handle) = self.worker.take() {
                handle.join().ok();
            }
            self.level.set(0.0);
            let mut guard = self
                .pcm
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.is_empty() {
                return Err("No audio captured from microphone".to_owned());
            }
            let pcm_s16le = std::mem::take(&mut *guard);
            Ok(StoppedAudio { pcm_s16le })
        }

        pub fn stop(self) -> Result<Vec<u8>, String> {
            let _ = wrap_s16le_wav_16k_mono;
            self.stop_raw().map(StoppedAudio::into_wav)
        }

        pub fn cancel(mut self) {
            self.stop_flag.store(true, Ordering::Release);
            if let Some(handle) = self.worker.take() {
                handle.join().ok();
            }
            self.level.set(0.0);
        }
    }

    impl Drop for AudioRecorder {
        fn drop(&mut self) {
            self.stop_flag.store(true, Ordering::Release);
            if let Some(handle) = self.worker.take() {
                handle.join().ok();
            }
            self.level.set(0.0);
        }
    }

    fn run_winmm_capture(
        stop_flag: &AtomicBool,
        pcm: &Mutex<Vec<u8>>,
        level: &AudioLevelHandle,
        ready: &std::sync::mpsc::Sender<Result<(), String>>,
    ) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

        // SAFETY: 자동 리셋 Win32 이벤트 핸들을 생성한다.
        let event = unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) };
        if event.is_null() {
            ready
                .send(Err("Failed to create audio event".to_owned()))
                .ok();
            return;
        }

        let fmt = WaveFormatEx {
            w_format_tag: WAVE_FORMAT_PCM,
            n_channels: 1,
            n_samples_per_sec: 16_000,
            n_avg_bytes_per_sec: 32_000,
            n_block_align: 2,
            w_bits_per_sample: 16,
            cb_size: 0,
        };
        let mut hwi: HWaveIn = ptr::null_mut();
        // SAFETY: 기본 마이크 장치를 16kHz 모노 16-bit PCM 이벤트 모드로 연다.
        let open_res = unsafe {
            waveInOpen(
                &raw mut hwi,
                WAVE_MAPPER,
                &raw const fmt,
                event as usize,
                0,
                CALLBACK_EVENT,
            )
        };
        if open_res != 0 || hwi.is_null() {
            // SAFETY: 실패 시 이벤트 핸들을 닫는다.
            let _ = unsafe { CloseHandle(event) };
            ready
                .send(Err(format!(
                    "Microphone unavailable (waveInOpen {open_res})"
                )))
                .ok();
            return;
        }

        let mut raw_bufs: Vec<Vec<u8>> =
            (0..BUFFER_COUNT).map(|_| vec![0u8; BUFFER_BYTES]).collect();
        let mut hdrs: Vec<WaveHdr> = raw_bufs
            .iter_mut()
            .map(|b| WaveHdr {
                lp_data: b.as_mut_ptr(),
                dw_buffer_length: u32::try_from(BUFFER_BYTES).unwrap_or(640),
                dw_bytes_recorded: 0,
                dw_user: 0,
                dw_flags: 0,
                dw_loops: 0,
                lp_next: ptr::null_mut(),
                reserved: 0,
            })
            .collect();
        let hdr_size = u32::try_from(std::mem::size_of::<WaveHdr>()).unwrap_or(0);

        for hdr in &mut hdrs {
            let hdr_ptr = &raw mut *hdr;
            // SAFETY: 버퍼를 waveIn 장치에 준비한다.
            let _ = unsafe { waveInPrepareHeader(hwi, hdr_ptr, hdr_size) };
            // SAFETY: 준비된 버퍼를 장치 큐에 추가한다.
            let _ = unsafe { waveInAddBuffer(hwi, hdr_ptr, hdr_size) };
        }
        // SAFETY: 버퍼 추가 후 녹음을 시작한다.
        let start_res = unsafe { waveInStart(hwi) };
        if start_res != 0 {
            // SAFETY: 실패 시 장치를 리셋한다.
            let _ = unsafe { waveInReset(hwi) };
            for hdr in &mut hdrs {
                let hdr_ptr = &raw mut *hdr;
                // SAFETY: 준비된 헤더를 해제한다.
                let _ = unsafe { waveInUnprepareHeader(hwi, hdr_ptr, hdr_size) };
            }
            // SAFETY: 장치를 닫는다.
            let _ = unsafe { waveInClose(hwi) };
            // SAFETY: 이벤트 핸들을 닫는다.
            let _ = unsafe { CloseHandle(event) };
            ready
                .send(Err(format!("Microphone start failed ({start_res})")))
                .ok();
            return;
        }
        ready.send(Ok(())).ok();

        while !stop_flag.load(Ordering::Acquire) {
            // SAFETY: 최대 20ms 대기하며 완료된 버퍼를 수거한다.
            let _ = unsafe { WaitForSingleObject(event, 20) };
            for (hdr, buf) in hdrs.iter_mut().zip(raw_bufs.iter()) {
                if hdr.dw_flags & WHDR_DONE != 0
                    && super::drain_winmm_buffer(
                        &mut hdr.dw_bytes_recorded,
                        buf,
                        pcm,
                        MAX_PCM_BYTES,
                        Some(level),
                        !stop_flag.load(Ordering::Acquire),
                    )
                {
                    let hdr_ptr = &raw mut *hdr;
                    // SAFETY: 완료된 버퍼를 다시 장치에 넣는다.
                    let _ = unsafe { waveInAddBuffer(hwi, hdr_ptr, hdr_size) };
                }
            }
        }

        // SAFETY: 녹음을 중지한다.
        let _ = unsafe { waveInStop(hwi) };
        // SAFETY: 대기 중 버퍼를 모두 반환시킨다.
        let _ = unsafe { waveInReset(hwi) };
        for (hdr, buf) in hdrs.iter_mut().zip(raw_bufs.iter()) {
            let _ = super::drain_winmm_buffer(
                &mut hdr.dw_bytes_recorded,
                buf,
                pcm,
                MAX_PCM_BYTES,
                None,
                false,
            );
            let hdr_ptr = &raw mut *hdr;
            // SAFETY: 헤더 준비를 해제한다.
            let _ = unsafe { waveInUnprepareHeader(hwi, hdr_ptr, hdr_size) };
        }
        // SAFETY: 입력 장치를 닫는다.
        let _ = unsafe { waveInClose(hwi) };
        // SAFETY: 이벤트 핸들을 닫는다.
        let _ = unsafe { CloseHandle(event) };
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod imp {
    use std::io::Read;
    use std::process::{Child, Command, Stdio};
    use std::sync::{Arc, Mutex};
    use std::thread;

    use super::{
        AudioLevelHandle, AudioPcmTap, StoppedAudio, pcm_s16le_level, wrap_s16le_wav_16k_mono,
    };

    #[derive(Clone, Debug)]
    pub(super) struct PcmTapInner {
        pcm: Arc<Mutex<Vec<u8>>>,
    }

    impl PcmTapInner {
        pub(super) fn read_s16le_since(&self, byte_offset: &mut usize) -> Vec<u8> {
            let start = *byte_offset & !1;
            let guard = self
                .pcm
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let end = guard.len() & !1;
            if start >= end {
                return Vec::new();
            }
            let out = guard.get(start..end).unwrap_or(&[]).to_vec();
            *byte_offset = end;
            out
        }
    }

    const MAX_PCM_BYTES: usize = 16_000 * 2 * 120;

    pub struct AudioRecorder {
        child: Option<Child>,
        pcm: Arc<Mutex<Vec<u8>>>,
        level: AudioLevelHandle,
        reader: Option<thread::JoinHandle<()>>,
    }

    impl std::fmt::Debug for AudioRecorder {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("AudioRecorder").finish_non_exhaustive()
        }
    }

    impl AudioRecorder {
        pub fn start() -> Result<Self, String> {
            Self::start_with_level(AudioLevelHandle::new())
        }

        pub fn start_with_level(level: AudioLevelHandle) -> Result<Self, String> {
            let mut child = spawn_linux_recorder()?;
            let stdout = child
                .stdout
                .take()
                .ok_or_else(|| "Audio capture stdout unavailable".to_owned())?;
            let pcm = Arc::new(Mutex::new(Vec::with_capacity(16_000 * 8)));
            let pcm_bg = Arc::clone(&pcm);
            let level_bg = level.clone();
            let reader = thread::Builder::new()
                .name("krill-linux-audio".to_owned())
                .spawn(move || {
                    let mut out = stdout;
                    let mut buf = [0u8; 640];
                    loop {
                        match out.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if let Some(slice) = buf.get(..n) {
                                    level_bg.set(pcm_s16le_level(slice));
                                }
                                let mut guard = pcm_bg
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                let room = MAX_PCM_BYTES.saturating_sub(guard.len());
                                if room == 0 {
                                    break;
                                }
                                if let Some(slice) = buf.get(..n.min(room)) {
                                    guard.extend_from_slice(slice);
                                }
                            }
                        }
                    }
                })
                .map_err(|e| format!("Audio reader thread failed: {e}"))?;
            Ok(Self {
                child: Some(child),
                pcm,
                level,
                reader: Some(reader),
            })
        }

        #[must_use]
        pub fn level(&self) -> f32 {
            self.level.get()
        }

        #[must_use]
        pub fn level_handle(&self) -> AudioLevelHandle {
            self.level.clone()
        }

        #[must_use]
        pub fn pcm_tap(&self) -> AudioPcmTap {
            AudioPcmTap {
                inner: PcmTapInner {
                    pcm: Arc::clone(&self.pcm),
                },
            }
        }

        pub fn stop_raw(mut self) -> Result<StoppedAudio, String> {
            self.terminate();
            let mut guard = self
                .pcm
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.is_empty() {
                return Err("No audio captured from microphone".to_owned());
            }
            let pcm_s16le = std::mem::take(&mut *guard);
            Ok(StoppedAudio { pcm_s16le })
        }

        pub fn stop(self) -> Result<Vec<u8>, String> {
            let _ = wrap_s16le_wav_16k_mono;
            self.stop_raw().map(StoppedAudio::into_wav)
        }

        pub fn cancel(mut self) {
            self.terminate();
        }

        fn terminate(&mut self) {
            if let Some(mut child) = self.child.take() {
                child.kill().ok();
                child.wait().ok();
            }
            if let Some(reader) = self.reader.take() {
                reader.join().ok();
            }
            self.level.set(0.0);
        }
    }

    impl Drop for AudioRecorder {
        fn drop(&mut self) {
            self.terminate();
        }
    }

    fn spawn_linux_recorder() -> Result<Child, String> {
        let candidates: &[(&str, &[&str])] = &[
            (
                "pw-record",
                &["--format=s16", "--rate=16000", "--channels=1", "-"],
            ),
            (
                "arecord",
                &[
                    "-q", "-f", "S16_LE", "-r", "16000", "-c", "1", "-t", "raw", "-",
                ],
            ),
        ];
        for (bin, args) in candidates {
            if let Ok(child) = Command::new(bin)
                .args(*args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
            {
                return Ok(child);
            }
        }
        Err("Microphone capture unavailable (pw-record/arecord not found)".to_owned())
    }
}

pub use imp::AudioRecorder;

/// Windows `winmm` 완료 버퍼의 녹음 바이트를 `pcm`으로 비우고 `dw_bytes_recorded`를 0으로 초기화한다.
/// `stop_flag`가 켜진 직후에도 무조건 0으로 비워 `waveInReset` 뒤의 최종 drain 패스에서
/// 같은 청크가 두 번 덧붙는 문제를 막는다. 버퍼 재등록 가능 여부를 반환한다.
#[cfg(any(target_os = "windows", test))]
fn drain_winmm_buffer(
    dw_bytes_recorded: &mut u32,
    buf: &[u8],
    pcm: &std::sync::Mutex<Vec<u8>>,
    max_pcm_bytes: usize,
    level: Option<&AudioLevelHandle>,
    requeue_allowed: bool,
) -> bool {
    let recorded = (*dw_bytes_recorded as usize).min(buf.len());
    if recorded > 0
        && let Some(slice) = buf.get(..recorded)
    {
        if let Some(level) = level {
            level.set(pcm_s16le_level(slice));
        }
        let mut guard = pcm
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let room = max_pcm_bytes.saturating_sub(guard.len());
        if let Some(capped) = slice.get(..recorded.min(room)) {
            guard.extend_from_slice(capped);
        }
    }
    *dw_bytes_recorded = 0;
    requeue_allowed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_wav_16k_mono_produces_valid_riff_header() {
        let wav = encode_wav_16k_mono(&[0, 1000, -1000, 32767]);
        assert_eq!(wav.len(), 44 + 8);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(u16::from_le_bytes([wav[20], wav[21]]), 1); // PCM
        assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 1); // mono
        assert_eq!(
            u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]),
            16_000
        );
        assert_eq!(u16::from_le_bytes([wav[34], wav[35]]), 16); // 16-bit
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]), 8);
    }

    #[test]
    fn wrap_s16le_truncates_odd_trailing_byte() {
        let wav = wrap_s16le_wav_16k_mono(&[1, 2, 3, 4, 5]);
        assert_eq!(wav.len(), 44 + 4);
        assert_eq!(u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]), 4);
    }

    #[test]
    fn pipito_level_scale_matches_db_curve_and_clamps() {
        assert!(rms_to_pipito_level(0.0).abs() < 1e-6);
        assert!(rms_to_pipito_level(f32::NAN).abs() < 1e-6);
        assert!(pcm_i16_level(&[]).abs() < 1e-6);
        assert!(pcm_i16_level(&[0; 320]).abs() < 1e-6);
        // rms = 0.1 -> -20 dB -> (-20 + 50) / 38 = 30 / 38
        let expected = ((20.0 * 0.1_f32.log10() + 50.0) / 38.0).clamp(0.0, 1.0);
        assert!((rms_to_pipito_level(0.1) - expected).abs() < 1e-5);
        // Full-scale square wave clamps at 1.0
        assert!((pcm_i16_level(&[i16::MAX; 16]) - 1.0).abs() < 1e-6);
        let bytes: Vec<u8> = [3_277_i16; 32]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect();
        assert!((pcm_s16le_level(&bytes) - expected).abs() < 0.01);
    }

    #[test]
    fn audio_level_handle_reads_writes_and_clamps() {
        let handle = AudioLevelHandle::new();
        assert!(handle.get().abs() < 1e-6);
        let shared = handle.clone();
        handle.set(0.65);
        assert!((shared.get() - 0.65).abs() < 1e-6);
        handle.set(2.5);
        assert!((shared.get() - 1.0).abs() < 1e-6);
        handle.set(-0.5);
        assert!(shared.get().abs() < 1e-6);
        handle.set(f32::NAN);
        assert!(shared.get().abs() < 1e-6);
    }

    #[test]
    fn winmm_drain_resets_bytes_recorded_when_stopping_to_avoid_duplicate_tail() {
        let pcm = std::sync::Mutex::new(Vec::new());
        let level = AudioLevelHandle::new();
        let chunk: Vec<u8> = [1_200_i16, -1_200, 2_400, -2_400]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect();
        let mut dw_bytes_recorded = u32::try_from(chunk.len()).unwrap();

        // Capture loop sees WHDR_DONE right after stop_flag becomes true (requeue_allowed = false).
        let should_requeue = drain_winmm_buffer(
            &mut dw_bytes_recorded,
            &chunk,
            &pcm,
            1024,
            Some(&level),
            false,
        );
        assert!(!should_requeue);
        assert_eq!(dw_bytes_recorded, 0);
        assert!(level.get() > 0.0);

        // Post-waveInReset final drain pass runs on the same header and must not append again.
        let post_requeue =
            drain_winmm_buffer(&mut dw_bytes_recorded, &chunk, &pcm, 1024, None, false);
        assert!(!post_requeue);
        assert_eq!(*pcm.lock().unwrap(), chunk);

        // While still recording (requeue_allowed = true), helper drains, resets, and signals requeue.
        let mut second_recorded = u32::try_from(chunk.len()).unwrap();
        assert!(drain_winmm_buffer(
            &mut second_recorded,
            &chunk,
            &pcm,
            1024,
            Some(&level),
            true,
        ));
        assert_eq!(second_recorded, 0);
        assert_eq!(pcm.lock().unwrap().len(), chunk.len() * 2);
    }
}
