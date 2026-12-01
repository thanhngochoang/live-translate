//! macOS system audio (what the browser, Teams or a player sends to the speakers), through the Core Audio process
//! tap in `macos_system_audio.m`. Never the microphone: the app translates what is playing on the machine.

use std::ffi::{c_char, c_void, CStr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use voicetrans_core::audio::Resampler;

extern "C" {
    fn vt_system_audio_start(
        cb: extern "C" fn(*mut c_void, *const f32, u32, u32, f64),
        ctx: *mut c_void,
        err: *mut c_char,
        err_len: i32,
    ) -> i32;
    fn vt_system_audio_stop();
}

/// The last capture failure, for the UI (read once by [`take_capture_error`]).
static CAPTURE_ERROR: Mutex<Option<String>> = Mutex::new(None);

pub fn take_capture_error() -> Option<String> {
    CAPTURE_ERROR.lock().ok().and_then(|mut e| e.take())
}

/// One block from the tap, as the pipeline wants it: mono, 16 kHz.
pub(crate) fn chunk_for_pipeline(samples: &[f32], channels: u32, sample_rate: f64) -> Vec<f32> {
    let mono = Resampler::downmix_to_mono(samples, (channels as usize).max(1));
    Resampler::resample_mono(&mono, sample_rate, 16_000.0)
}

/// What the user reads when system audio cannot be captured (`code` from `vt_system_audio_start`).
pub(crate) fn capture_error_message(code: i32, detail: &str) -> String {
    match code {
        1 => "Cần macOS 14.2 trở lên để nghe âm thanh hệ thống.".into(),
        2 => "Chưa có quyền ghi âm thanh hệ thống: mở Cài đặt hệ thống → Quyền riêng tư & Bảo mật → \
              Ghi màn hình & âm thanh hệ thống, bật VoiceTrans VI, rồi bấm Bắt đầu lại."
            .into(),
        _ => format!("Không nghe được âm thanh hệ thống: {detail}"),
    }
}

struct Sink {
    tx: mpsc::Sender<Vec<f32>>,
    running: Arc<AtomicBool>,
}

extern "C" fn on_audio(ctx: *mut c_void, samples: *const f32, frames: u32, channels: u32, rate: f64) {
    if ctx.is_null() || samples.is_null() || frames == 0 {
        return;
    }
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: `ctx` is the `Sink` boxed in `start_system_audio_capture`, alive until the tap is stopped;
        // `samples` holds `frames * channels` floats for the duration of this call.
        let sink = unsafe { &*(ctx as *const Sink) };
        if !sink.running.load(Ordering::Relaxed) {
            return;
        }
        let data = unsafe { std::slice::from_raw_parts(samples, (frames * channels.max(1)) as usize) };
        let chunk = chunk_for_pipeline(data, channels, rate);
        if !chunk.is_empty() {
            let _ = sink.tx.try_send(chunk);
        }
    });
}

/// Captures system audio until `running` turns false. On failure the reason is left for [`take_capture_error`].
pub fn start_system_audio_capture(
    running: Arc<AtomicBool>,
    tx: mpsc::Sender<Vec<f32>>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let sink = Box::into_raw(Box::new(Sink { tx, running: running.clone() }));
        let mut err = [0 as c_char; 256];
        // SAFETY: `on_audio` matches the C callback type; `sink` outlives the tap (freed after stop below).
        let code = unsafe { vt_system_audio_start(on_audio, sink as *mut c_void, err.as_mut_ptr(), err.len() as i32) };
        if code != 0 {
            let detail = unsafe { CStr::from_ptr(err.as_ptr()) }.to_string_lossy().into_owned();
            if let Ok(mut e) = CAPTURE_ERROR.lock() {
                *e = Some(capture_error_message(code, &detail));
            }
        } else {
            while running.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
        unsafe {
            vt_system_audio_stop();
            drop(Box::from_raw(sink));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tap_blocks_become_mono_16k() {
        // 100 ms of stereo at 48 kHz → 1600 mono samples at 16 kHz.
        let stereo = vec![0.25f32; 4800 * 2];
        let out = chunk_for_pipeline(&stereo, 2, 48_000.0);
        assert!((out.len() as i32 - 1600).abs() <= 2, "got {}", out.len());
        assert!(out.iter().all(|s| (s - 0.25).abs() < 1e-3));
    }

    #[test]
    fn permission_denied_tells_the_user_where_to_allow_it() {
        let m = capture_error_message(2, "System Audio Recording permission denied");
        assert!(m.contains("Ghi màn hình & âm thanh hệ thống") && m.contains("VoiceTrans VI"));
        assert!(capture_error_message(1, "").contains("14.2"));
        assert!(capture_error_message(3, "AudioDeviceStart failed (OSStatus -50)").contains("OSStatus -50"));
    }
}
