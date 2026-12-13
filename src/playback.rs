use std::time::{Duration, Instant};

use crate::{DecodePath, VideoFrame, ffi::InputCounters};

/// State of the playback clock and decoder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum PlaybackStatus {
    Paused,
    /// The playback clock is running and the decoded video buffer is empty.
    Buffering,
    Playing,
    Seeking,
    Finished,
    Failed,
}

/// Frame metadata that can be copied into UI messages without keeping its GPU texture alive.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VideoFrameInfo {
    pub position: Duration,
    pub duration: Duration,
    pub width: u32,
    pub height: u32,
    pub path: DecodePath,
}

impl VideoFrame {
    pub fn info(&self) -> VideoFrameInfo {
        VideoFrameInfo {
            position: self.position,
            duration: self.duration,
            width: self.texture.width(),
            height: self.texture.height(),
            path: self.path,
        }
    }
}

/// Bytes received by the demuxer and recent playback input rates.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InputStats {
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
    pub status: PlaybackStatus,
    pub position: Duration,
    pub duration: Option<Duration>,
    pub speed: f32,
    pub volume: f32,
    /// Remaining media time until the end of the most recently decoded video frame.
    pub video_buffered: Duration,
    /// Estimated remaining queued audio in media time, when audio is enabled.
    /// Hardware output latency is excluded.
    pub audio_buffered: Option<Duration>,
    /// Decoded frames still queued to be returned by the player.
    pub queued_video_frames: usize,
    pub decoded_video_frames: u64,
    pub delivered_video_frames: u64,
    pub last_decoded_frame: Option<VideoFrameInfo>,
    pub input: InputStats,
}

const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);

pub(crate) struct InputMeter {
    start: Instant,
    baseline: InputCounters,
    video_rate: u64,
    io_rate: Option<u64>,
}

impl InputMeter {
    pub(crate) fn new(now: Instant, counters: InputCounters) -> Self {
        Self {
            start: now,
            baseline: counters,
            video_rate: 0,
            io_rate: u64::try_from(counters.io_bytes_read).ok().map(|_| 0),
        }
    }

    pub(crate) fn sample(&mut self, now: Instant, counters: InputCounters) {
        if now.duration_since(self.start) < SAMPLE_INTERVAL {
            return;
        }
        let stats = self.stats(now, counters);
        self.video_rate = stats.video_bytes_per_second;
        self.io_rate = stats.io_bytes_per_second;
        self.start = now;
        self.baseline = counters;
    }

    pub(crate) fn stats(&self, now: Instant, counters: InputCounters) -> InputStats {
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
