use std::ffi::{c_char, c_int};

pub(crate) const SINK: Option<extern "C" fn(c_int, *const c_char)> = {
    #[cfg(feature = "tracing")]
    {
        Some(log)
    }
    #[cfg(not(feature = "tracing"))]
    {
        None
    }
};

#[cfg(feature = "tracing")]
extern "C" fn log(level: c_int, message: *const c_char) {
    // A subscriber may panic. Keep unwinding on the Rust side of the callback.
    let _ = std::panic::catch_unwind(|| {
        // FFmpeg's shim keeps this NUL-terminated buffer alive for the call.
        let message = unsafe { std::ffi::CStr::from_ptr(message) }.to_string_lossy();
        let message = message.trim_end();
        if message.is_empty() {
            return;
        }
        // Cutoffs from libavutil/log.h. FFmpeg emits some intermediate levels.
        match level {
            ..=16 => tracing::error!(target: "ffmpeg", "{message}"),
            17..=24 => tracing::warn!(target: "ffmpeg", "{message}"),
            25..=32 => tracing::info!(target: "ffmpeg", "{message}"),
            33..=48 => tracing::debug!(target: "ffmpeg", "{message}"),
            _ => tracing::trace!(target: "ffmpeg", "{message}"),
        }
    });
}
