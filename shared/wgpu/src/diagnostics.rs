//! Export an allowlist of metrics. Never format a PlayerRequest, FFmpeg log,
//! hook error, title or path: all of them can contain credentials.
use crate::{PlaybackInfo, PlayerRequest};

/// Text report safe to attach to a bug report. URL authority, path, query,
/// header names/values and arbitrary FFmpeg options are deliberately omitted.
pub fn diagnostic_report(
    request: &PlayerRequest,
    info: &PlaybackInfo,
    device: Option<&str>,
) -> String {
    let transport = match request.source.to_str().and_then(|s| s.split_once("://")) {
        Some((scheme, _)) if scheme.eq_ignore_ascii_case("https") => "https",
        Some((scheme, _)) if scheme.eq_ignore_ascii_case("http") => "http",
        Some(_) => "other",
        None => "local",
    };
    let input = info.input;
    let frame = info.last_decoded_frame;
    let route = if device.is_some() { "named" } else { "default" };
    format!(
        "video-player diagnostics v1\ntransport={transport} headers={} options={}\nbytes={:?} bytes_per_second={:?} cache_bytes={}\ndecoder={:?} size={:?} decoded={} dropped={}\ndemux_us={} decode_us={} gpu_ns={:?}\naudio_enabled={} output={route} channels={:?} audio_latency_us={:?} status={:?}\n",
        request.media.headers.len(),
        request.media.options.len(),
        input.io_bytes_read,
        input.io_bytes_per_second,
        input.cached_bytes,
        frame.map(|f| f.path),
        frame.map(|f| (f.width, f.height)),
        info.decoded_video_frames,
        info.skipped_video_frames,
        input.demux_time.as_micros(),
        input.decode_time.as_micros(),
        info.gpu_conversion.map(|d| d.as_nanos()),
        request.options.audio,
        info.audio_channels,
        info.audio_latency.map(|d| d.as_micros()),
        info.status
    )
}
