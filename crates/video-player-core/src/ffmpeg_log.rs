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
            ..=16 if is_network_log(message) => tracing::warn!(target: "ffmpeg", "{message}"),
            ..=16 => tracing::error!(target: "ffmpeg", "{message}"),
            17..=24 => tracing::warn!(target: "ffmpeg", "{message}"),
            25..=32 => tracing::info!(target: "ffmpeg", "{message}"),
            33..=48 => tracing::debug!(target: "ffmpeg", "{message}"),
            _ => tracing::trace!(target: "ffmpeg", "{message}"),
        }
    });
}

#[cfg(any(feature = "tracing", test))]
fn is_network_log(message: &str) -> bool {
    const NETWORK_PREFIXES: [&str; 10] = [
        "[tls @ ",
        "[tcp @ ",
        "[http @ ",
        "[https @ ",
        "[hls @ ",
        "[rtsp @ ",
        "[rtmp @ ",
        "[rtmps @ ",
        "[udp @ ",
        "[srt @ ",
    ];
    NETWORK_PREFIXES
        .iter()
        .any(|prefix| message.starts_with(prefix))
}

#[cfg(test)]
mod tests {
    use super::is_network_log;

    #[test]
    fn classifies_ffmpeg_network_logs() {
        assert!(is_network_log(
            "[tls @ 0000027bddebee40] Unable to read from socket"
        ));
        assert!(is_network_log("[https @ 0x1234] HTTP error 503"));
        assert!(is_network_log("[tcp @ 0x1234] Connection timed out"));
        assert!(!is_network_log("[h264 @ 0x1234] Invalid NAL unit"));
    }
}
