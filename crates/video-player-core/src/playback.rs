use std::time::{Duration, Instant};

use crate::{DecodeMethod, InputCounters};

/// Minimal playback operations the shared controller needs from a player.
#[doc(hidden)]
pub trait PlaybackBackend {
    type Error;

    fn play(&mut self);
    fn pause(&mut self);
    fn is_playing(&self) -> bool;
    fn is_finished(&self) -> bool;
    fn is_seeking(&self) -> bool;
    fn position(&self) -> Duration;
    fn duration(&self) -> Option<Duration>;
    fn speed(&self) -> f32;
    fn set_speed(&mut self, speed: f32) -> Result<(), Self::Error>;
    fn volume(&self) -> f32;
    fn set_volume(&mut self, volume: f32) -> Result<(), Self::Error>;
    fn seek(&mut self, position: Duration) -> Result<(), Self::Error>;
    fn status(&self) -> PlaybackStatus;
    fn video_buffered(&self) -> Duration;
    fn audio_buffered(&self) -> Option<Duration>;
    fn delivered_video_frames(&self) -> u64;
}

/// State of the playback clock and decoder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum PlaybackStatus {
    /// Playback is paused.
    Paused,
    /// The playback clock is running and the decoded video buffer is empty.
    Buffering,
    /// The playback clock is advancing.
    Playing,
    /// The player is locating a frame for a new position.
    Seeking,
    /// The input ended and the buffered frames have drained.
    Finished,
    /// Playback stopped after an error.
    Failed,
}

/// Frame metadata that can be copied into UI messages without keeping its GPU texture alive.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VideoFrameInfo {
    /// Presentation time relative to the start of the media.
    pub position: Duration,
    /// Time the frame should remain visible at normal speed.
    pub duration: Duration,
    /// Visible width in pixels after cropping.
    pub width: u32,
    /// Visible height in pixels after cropping.
    pub height: u32,
    /// Pixel aspect ratio, with unknown ratios normalized to 1:1.
    pub sample_aspect_ratio: (u32, u32),
    /// Clockwise display rotation in degrees.
    pub rotation: u16,
    /// Reflect horizontally after rotation.
    pub mirrored: bool,
    /// Decode and transfer path that produced this frame.
    pub path: DecodeMethod,
}

/// Bytes received by the demuxer and recent playback input rates.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct InputStats {
    /// Cumulative wall time reading and demultiplexing packets.
    pub demux_time: Duration,
    /// Cumulative codec send/receive wall time.
    pub decode_time: Duration,
    /// Prefetched compressed payload in bytes.
    pub cached_bytes: u64,
    /// Compressed video packet payload read from the demuxer, excluding decoder retries.
    pub video_packet_bytes: u64,
    /// Compressed payload for the selected audio stream.
    pub audio_packet_bytes: u64,
    /// Recent compressed video payload rate. This can be bursty due to prefetching.
    pub video_bytes_per_second: u64,
    /// Bytes reported by FFmpeg's main I/O context, when available.
    /// Includes container data, probing, and reads made again after seeking.
    pub io_bytes_read: Option<u64>,
    /// Recent main I/O read rate. Some demuxers own separate I/O contexts and do
    /// not report an aggregate rate here. This is also available for local input.
    pub io_bytes_per_second: Option<u64>,
}

/// A snapshot of playback progress, buffering, and decoded output.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlaybackInfo {
    /// Last completed GPU conversion timestamp interval, if supported.
    pub gpu_conversion: Option<Duration>,
    /// Output time consumed by the mixer since the last sink reset.
    pub mixer_position: Option<Duration>,
    /// CPAL callback-to-playback latency, when supplied by the device.
    pub audio_latency: Option<Duration>,
    /// Negotiated output channel count.
    pub audio_channels: Option<usize>,
    /// Current state of the playback clock.
    pub status: PlaybackStatus,
    /// Elapsed media time at the time of the snapshot.
    pub position: Duration,
    /// Total media length, if known.
    pub duration: Option<Duration>,
    /// Playback rate relative to normal speed.
    pub speed: f32,
    /// Linear audio gain, with 1.0 representing unity gain.
    pub volume: f32,
    /// Remaining media time until the end of the most recently decoded video frame.
    pub video_buffered: Duration,
    /// Estimated remaining queued audio in media time, when audio is enabled.
    /// Hardware output latency is excluded.
    pub audio_buffered: Option<Duration>,
    /// Decoded frames still queued to be returned by the player.
    pub queued_video_frames: usize,
    /// Number of video frames decoded, including frames skipped before presentation.
    pub decoded_video_frames: u64,
    /// Number of video frames returned to the application.
    pub delivered_video_frames: u64,
    /// Frames skipped because pixel conversion missed their display interval.
    pub skipped_video_frames: u64,
    /// Runtime automatic decoder switches since playback started.
    pub auto_decode_switches: u32,
    /// Most recently prepared frame, which may be ahead of the playback clock.
    pub last_decoded_frame: Option<VideoFrameInfo>,
    /// Cumulative input counts and recent transfer rates.
    pub input: InputStats,
}

const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);

/// Tracks compressed input and I/O throughput over one-second intervals.
pub struct InputMeter {
    start: Instant,
    baseline: InputCounters,
    video_rate: u64,
    io_rate: Option<u64>,
}

impl InputMeter {
    /// Start measuring from the current demuxer counters.
    pub fn new(now: Instant, counters: InputCounters) -> Self {
        Self {
            start: now,
            baseline: counters,
            video_rate: 0,
            io_rate: u64::try_from(counters.io_bytes_read).ok().map(|_| 0),
        }
    }

    /// Commit a new rate sample once a full interval has elapsed.
    pub fn sample(&mut self, now: Instant, counters: InputCounters) {
        if now.duration_since(self.start) < SAMPLE_INTERVAL {
            return;
        }
        let stats = self.stats(now, counters);
        self.video_rate = stats.video_bytes_per_second;
        self.io_rate = stats.io_bytes_per_second;
        self.start = now;
        self.baseline = counters;
    }

    /// Read current counters and rates without changing the sampling baseline.
    pub fn stats(&self, now: Instant, counters: InputCounters) -> InputStats {
        let io_bytes_read = u64::try_from(counters.io_bytes_read).ok();
        let elapsed = now.duration_since(self.start);
        let video_bytes_per_second = if elapsed >= SAMPLE_INTERVAL {
            bytes_per_second(
                counters
                    .video_packet_bytes
                    .saturating_sub(self.baseline.video_packet_bytes),
                elapsed,
            )
        } else {
            self.video_rate
        };
        let io_bytes_per_second = if elapsed >= SAMPLE_INTERVAL {
            io_delta(counters, self.baseline).map(|bytes| bytes_per_second(bytes, elapsed))
        } else {
            io_bytes_read.and(self.io_rate)
        };
        InputStats {
            demux_time: Duration::from_micros(counters.demux_us),
            decode_time: Duration::from_micros(counters.decode_us),
            cached_bytes: counters.cached_bytes,
            video_packet_bytes: counters.video_packet_bytes,
            audio_packet_bytes: counters.audio_packet_bytes,
            video_bytes_per_second,
            io_bytes_read,
            io_bytes_per_second,
        }
    }
}

fn io_delta(current: InputCounters, baseline: InputCounters) -> Option<u64> {
    let current = u64::try_from(current.io_bytes_read).ok()?;
    let baseline = u64::try_from(baseline.io_bytes_read).ok()?;
    current.checked_sub(baseline)
}

fn bytes_per_second(bytes: u64, elapsed: Duration) -> u64 {
    (bytes as f64 / elapsed.as_secs_f64()).round() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_rates_are_measured_over_elapsed_time_and_expire_when_idle() {
        let start = Instant::now();
        let mut meter = InputMeter::new(
            start,
            InputCounters {
                io_bytes_read: 400,
                ..Default::default()
            },
        );
        let counters = InputCounters {
            video_packet_bytes: 1000,
            audio_packet_bytes: 200,
            io_bytes_read: 4400,
            ..Default::default()
        };
        meter.sample(start + Duration::from_secs(2), counters);
        let stats = meter.stats(start + Duration::from_millis(2200), counters);
        assert_eq!(stats.video_bytes_per_second, 500);
        assert_eq!(stats.io_bytes_per_second, Some(2000));
        assert_eq!(stats.audio_packet_bytes, 200);

        let idle = meter.stats(start + Duration::from_secs(3), counters);
        assert_eq!(idle.video_bytes_per_second, 0);
        assert_eq!(idle.io_bytes_per_second, Some(0));

        let restarted = InputCounters {
            io_bytes_read: 10,
            ..counters
        };
        meter.sample(start + Duration::from_secs(4), restarted);
        assert_eq!(
            meter
                .stats(start + Duration::from_secs(4), restarted)
                .io_bytes_per_second,
            None
        );
    }
}
