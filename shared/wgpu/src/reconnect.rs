//! Worker selection, HLS changes and bounded HTTP recovery.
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

/// Backoff between automatic HTTP retries. Zero attempts disables recovery.
#[derive(Clone, Copy, Debug)]
pub struct RetryPolicy {
    /// Maximum retries for one worker lifetime.
    pub attempts: u8,
    /// First delay. Subsequent delays double up to the cap.
    pub initial: Duration,
    /// Maximum delay.
    pub maximum: Duration,
    /// Maximum wait for a pending source refresh.
    pub refresh_timeout: Duration,
}
impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            attempts: 3,
            initial: Duration::from_millis(200),
            maximum: Duration::from_secs(5),
            refresh_timeout: Duration::from_secs(15),
        }
    }
}

/// Worker-only settings. Factories create independent callbacks for each worker.
#[derive(Default, Clone)]
pub struct WorkerOptions {
    /// Adaptive HLS and DVR controls. Disabled by default.
    pub hls: Option<crate::HlsOptions>,
    /// HTTP backoff settings.
    pub retry: RetryPolicy,
    /// For an existing device, its presentation adapter first, then readback adapters.
    pub adapters: Vec<wgpu::Adapter>,
    /// Construct a selection observer. Requires a presentation adapter.
    pub hooks: Option<Arc<dyn Fn() -> Box<dyn crate::SelectionHooks> + Send + Sync>>,
    /// Construct a source resolver for expired URLs. Polled on the decoder thread.
    pub refresh: Option<Arc<dyn Fn() -> Box<dyn crate::SourceProvider> + Send + Sync>>,
}
impl std::fmt::Debug for WorkerOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerOptions")
            .field("retry", &self.retry)
            .field("adapters", &self.adapters.len())
            .finish_non_exhaustive()
    }
}

pub(super) struct Recovery<'a> {
    hls: Option<hls::Hls>,
    request: PlayerRequest,
    graphics: Option<(wgpu::Device, wgpu::Queue)>,
    hooks: Box<dyn crate::SelectionHooks>,
    provider: Option<Box<dyn crate::SourceProvider>>,
    state: &'a Mutex<WorkerUpdate>,
    token: &'a CancellationToken,
    attempts: u8,
}
fn expired(e: &Error) -> bool {
    matches!(
        e.ffmpeg_kind(),
        Some(FfmpegErrorKind::Http(
            HttpErrorKind::Unauthorized | HttpErrorKind::Forbidden
        ))
    ) || matches!(e,Error::Source(h) if matches!(h.kind,crate::HookErrorKind::Expired|crate::HookErrorKind::Unauthorized|crate::HookErrorKind::Forbidden))
}
impl<'a> Recovery<'a> {
    pub fn new(
        request: PlayerRequest,
        graphics: Option<(wgpu::Device, wgpu::Queue)>,
        state: &'a Mutex<WorkerUpdate>,
        token: &'a CancellationToken,
    ) -> Self {
        let hooks = request.worker.hooks.as_ref().map_or_else(
            || Box::new(crate::DefaultSelectionHooks) as Box<dyn crate::SelectionHooks>,
            |f| f(),
        );
        let provider = request.worker.refresh.as_ref().map(|f| f());
        Self {
            hls: None,
            request,
            graphics,
            hooks,
            provider,
            state,
            token,
            attempts: 0,
        }
    }
    fn check(&self) -> Result<(), Error> {
        if self.token.is_cancelled() {
            Err(crate::HookError::cancelled().into())
        } else {
            Ok(())
        }
    }
    fn retry(&mut self, error: Error) -> Result<(), Error> {
        let policy = self.request.worker.retry;
        let refresh = expired(&error) && self.provider.is_some();
        let http = self
            .request
            .source
            .to_str()
            .and_then(|s| s.split_once("://"))
            .is_some_and(|(s, _)| {
                s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https")
            });
        if self.attempts >= policy.attempts || !(refresh || http && transient(&error)) {
            return Err(error);
        }
        let delay = policy
            .initial
            .saturating_mul(1u32 << self.attempts.min(31))
            .min(policy.maximum);
        self.attempts += 1;
        {
            let mut out = self.state.lock().unwrap();
            out.stage = WorkerStage::Reconnecting;
            out.reconnects = self.attempts;
        }
        let start = std::time::Instant::now();
        while start.elapsed() < delay {
            self.check()?;
            std::thread::sleep(
                delay
                    .saturating_sub(start.elapsed())
                    .min(Duration::from_millis(20)),
            );
        }
        self.check()?;
        if refresh {
            let resolver = self.provider.as_mut().unwrap();
            let start = std::time::Instant::now();
            loop {
                if self.token.is_cancelled() || start.elapsed() >= policy.refresh_timeout {
                    resolver.cancel();
                    self.check()?;
                    return Err(Error::Configuration("source refresh timed out"));
                }
                match resolver.resolve(crate::SourceResolveReason::Reconnect) {
                    crate::SourceState::Ready(new) => {
                        self.hls = None;
                        self.request.source = new.source;
                        self.request.media = new.media;
                        self.request.media.cancellation = Some(self.token.clone());
                        break;
                    }
                    crate::SourceState::Failed(e) => return Err(e.into()),
                    crate::SourceState::Pending => std::thread::sleep(Duration::from_millis(20)),
                }
            }
        }
        Ok(())
    }

    fn prepare(&mut self, tracks: Option<ActiveTracks>) -> Result<Player, Error> {
        self.check()?;
        let req = &mut self.request;
        let mut media = req.media.clone();
        if let Some(t) = tracks {
            media.video_stream = t.video;
            media.audio_stream = t.audio;
        }
        if self.hls.is_none()
            && let Some(opts) = req.worker.hls
        {
            self.hls = Some(hls::Hls::open(req, opts)?);
        }
        let source = if let Some(hls) = &self.hls {
            hls.configure(&mut media);
            hls.source()
        } else {
            &req.source
        };
        let input = MediaInput::open_with_options(source, &media)?;
        if self.attempts == 0 && tracks.is_none() {
            let mut out = self.state.lock().unwrap();
            out.stage = WorkerStage::Preparing;
            out.video = Some(Arc::new(input.video().clone()));
        }
        let adapters = &mut req.worker.adapters;
        if let Some((device, queue)) = &self.graphics {
            let Some(adapter) = adapters.first() else {
                if req.worker.hooks.is_some() {
                    return Err(Error::Configuration(
                        "selection hooks require the presentation adapter",
                    ));
                }
                return req
                    .selection
                    .select_on_device(input, device, queue, req.options);
            };
            let prepared = req.selection.prepare_on_target(
                input,
                device,
                queue,
                adapters,
                req.options,
                Some((adapter, &mut *self.hooks)),
            )?;
            let method = prepared.first_frame().path;
            let opened =
                crate::OpenedPlayer::from_selected(prepared.into_player(), adapter.clone(), method);
            self.hooks.on_selected(
                &crate::DecoderCandidate {
                    method,
                    adapter,
                    info: adapter.get_info(),
                },
                &opened,
            );
            return Ok(opened.into_player());
        }
        #[cfg(feature = "worker-adapters")]
        {
            // A worker and GUI may submit independently. Shared Vulkan Video
            // requires exclusive queue ownership and is excluded here.
            let mut safe = ConcurrentHooks(&mut *self.hooks);
            let mut descriptor = wgpu::DeviceDescriptor::default();
            if adapters
                .iter()
                .all(|a| a.features().contains(wgpu::Features::TIMESTAMP_QUERY))
            {
                descriptor.required_features |= wgpu::Features::TIMESTAMP_QUERY;
            }
            let opened = pollster::block_on(req.selection.select_player_with_hooks(
                input,
                adapters,
                &descriptor,
                req.options,
                &mut safe,
            ))?;
            let adapter = opened.adapter().clone();
            let p = opened.into_player();
            let (device, queue) = (p.device().clone(), p.queue().clone());
            if let Some(i) = adapters.iter().position(|a| *a == adapter) {
                adapters.swap(0, i);
            }
            self.graphics = Some((device.clone(), queue.clone()));
            self.state.lock().unwrap().graphics = Some(Arc::new((adapter, device, queue)));
            Ok(p)
        }
        #[cfg(not(feature = "worker-adapters"))]
        Err(Error::Configuration("missing renderer device"))
    }

    pub fn open(&mut self) -> Result<Player, Error> {
        loop {
            match self.prepare(None) {
                Ok(p) => return Ok(p),
                Err(e) => self.retry(e)?,
            }
        }
    }
    pub fn status(&self, pos: Duration) -> Option<crate::HlsStatus> {
        self.hls.as_ref().map(|h| h.status(pos))
    }
    pub fn apply(&mut self, cmd: PlaybackCommand, player: &mut Player) -> Result<(), Error> {
        if self.hls.is_some()
            && (matches!(
                cmd,
                PlaybackCommand::LiveDelay(_) | PlaybackCommand::HlsBitrate(_)
            ) || matches!(cmd, PlaybackCommand::Seek(_))
                && self
                    .status(player.position())
                    .is_some_and(|s| s.live_delay.is_some()))
        {
            return self.tune(player, Some(&cmd));
        }
        cmd.apply(player)
    }
    fn tune(&mut self, player: &mut Player, cmd: Option<&PlaybackCommand>) -> Result<(), Error> {
        let Some(hls) = &mut self.hls else {
            return Ok(());
        };
        let info = player.playback_info();
        let mut next = hls.clone();
        if !next.change(&self.request, info, cmd)? {
            *hls = next;
            return Ok(());
        }
        let old = self.hls.replace(next);
        let result = self.replace(player, info.position, player.is_playing());
        if result.is_err() {
            self.hls = old;
        }
        result
    }
    fn replace(
        &mut self,
        player: &mut Player,
        position: Duration,
        playing: bool,
    ) -> Result<(), Error> {
        let tracks = player.active_tracks();
        let mut fresh = self.prepare(Some(tracks))?;
        if let Some(name) = player.audio_device() {
            fresh.set_audio_device(Some(name))?;
        }
        fresh.set_buffer_policy(player.buffer_policy())?;
        fresh.set_volume(player.volume())?;
        fresh.set_speed(player.speed())?;
        fresh.set_repeat(player.repeat())?;
        fresh.select_track(tracks.subtitle)?;
        if tracks.seekable && player.duration().is_some() {
            fresh.seek(position)?;
        }
        if playing {
            fresh.play();
        }
        let mut out = self.state.lock().unwrap();
        out.video = Some(Arc::new(fresh.video_info().clone()));
        let stale = out.frame.take();
        drop(out);
        drop(stale);
        *player = fresh;
        Ok(())
    }
    pub fn update(&mut self, player: &mut Player) -> Result<Option<VideoFrame>, Error> {
        // A failed speculative quality change leaves the old player usable.
        if self.hls.as_mut().is_some_and(|h| h.due()) {
            let _ = self.tune(player, None);
        }
        let playing = player.is_playing();
        let position = player.position();
        let mut error = match player.update() {
            Ok(frame) => return Ok(frame),
            Err(e) => e,
        };
        let tracks = player.active_tracks();
        let seekable = tracks.seekable && player.duration().is_some();
        if !expired(&error) && (!seekable || !player.interrupted_input(&error)) {
            return Err(error);
        }
        loop {
            self.retry(error)?;
            match self.replace(player, position, playing) {
                Ok(()) => match player.update() {
                    Ok(frame) => return Ok(frame),
                    Err(e) => error = e,
                },
                Err(e) => error = e,
            }
        }
    }
}

#[cfg(feature = "worker-adapters")]
struct ConcurrentHooks<'a>(&'a mut dyn crate::SelectionHooks);
#[cfg(feature = "worker-adapters")]
impl crate::SelectionHooks for ConcurrentHooks<'_> {
    fn filter(&mut self, c: &crate::DecoderCandidate<'_>) -> bool {
        c.method != crate::DecodeMethod::ZeroCopy(crate::HardwareBackend::Vulkan)
            && self.0.filter(c)
    }
    fn rank(&mut self, c: &crate::DecoderCandidate<'_>) -> i64 {
        self.0.rank(c)
    }
    fn on_attempt_failed(&mut self, c: &crate::DecoderCandidate<'_>, e: &Error) {
        self.0.on_attempt_failed(c, e)
    }
    fn on_selected(&mut self, c: &crate::DecoderCandidate<'_>, p: &crate::OpenedPlayer) {
        self.0.on_selected(c, p)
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
