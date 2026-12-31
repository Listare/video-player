//! Bounded recovery for interrupted, seekable HTTP media.
use super::*;
use crate::{FfmpegErrorKind, HttpErrorKind};
use std::io::ErrorKind;

pub(crate) fn transient(error: &Error) -> bool {
    matches!(
        error.ffmpeg_kind(),
        Some(
            FfmpegErrorKind::Http(HttpErrorKind::TooManyRequests | HttpErrorKind::ServerError)
                | FfmpegErrorKind::Io(
                    ErrorKind::TimedOut
                        | ErrorKind::BrokenPipe
                        | ErrorKind::ConnectionReset
                        | ErrorKind::ConnectionAborted
                        | ErrorKind::ConnectionRefused
                        | ErrorKind::NotConnected
                        | ErrorKind::NetworkDown
                        | ErrorKind::NetworkUnreachable
                        | ErrorKind::HostUnreachable
                        | ErrorKind::UnexpectedEof
                        | ErrorKind::Other
                )
        )
    )
}

pub(super) struct Recovery<'a> {
    pub request: &'a PlayerRequest,
    pub device: &'a wgpu::Device,
    pub queue: &'a wgpu::Queue,
    pub state: &'a Mutex<WorkerUpdate>,
    pub token: &'a CancellationToken,
    pub attempts: u8,
}

impl Recovery<'_> {
    pub fn update(&mut self, player: &mut Player) -> Result<Option<VideoFrame>, Error> {
        let playing = player.is_playing();
        let position = player.position();
        let mut error = match player.update() {
            Ok(frame) => return Ok(frame),
            Err(error) => error,
        };
        let tracks = player.active_tracks();
        if !player.interrupted_input(&error)
            || !tracks.seekable
            || player.duration().is_none()
            || !self
                .request
                .source
                .to_str()
                .and_then(|s| s.split_once("://"))
                .is_some_and(|(scheme, _)| {
                    scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
                })
        {
            return Err(error);
        }
        let mut media = self.request.media.clone();
        media.video_stream = tracks.video;
        media.audio_stream = tracks.audio;
        let resume = || -> Result<Player, Error> {
            let input = MediaInput::open_with_options(&self.request.source, &media)?;
            let mut fresh = self.request.selection.select_on_device(
                input,
                self.device,
                self.queue,
                self.request.options,
            )?;
            if let Some(name) = player.audio_device() {
                fresh.set_audio_device(Some(name))?;
            }
            fresh.set_volume(player.volume())?;
            fresh.set_speed(player.speed())?;
            fresh.set_repeat(player.repeat())?;
            fresh.select_track(tracks.subtitle)?;
            fresh.seek(position)?;
            Ok(fresh)
        };
        while self.attempts < 3 && transient(&error) && !self.token.is_cancelled() {
            {
                let mut out = self.state.lock().unwrap();
                out.stage = WorkerStage::Reconnecting;
                out.reconnects += 1;
            }
            for _ in 0..(10 << self.attempts) {
                if self.token.is_cancelled() {
                    return Err(error);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            self.attempts += 1;
            if self.token.is_cancelled() {
                break;
            }
            match resume().and_then(|mut fresh| {
                if playing {
                    fresh.play();
                }
                let frame = fresh.update()?;
                Ok((fresh, frame))
            }) {
                Ok((fresh, frame)) => {
                    *player = fresh;
                    return Ok(frame);
                }
                Err(e) => error = e,
            }
        }
        Err(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retries_only_transient_http_failures() {
        let retry = |tag: &[u8; 4]| {
            transient(&Error::Ffmpeg {
                code: -i32::from_le_bytes(*tag),
                message: String::new(),
            })
        };
        for tag in [b"\xf8429", b"\xf85XX"] {
            assert!(retry(tag));
        }
        for tag in [
            b"\xf8401", b"\xf8403", b"\xf8404", b"EOF ", b"EXIT", b"INDA",
        ] {
            assert!(!retry(tag));
        }
    }
}
