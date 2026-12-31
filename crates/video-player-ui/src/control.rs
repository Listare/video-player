//! Playback controller shared by the egui and iced wrappers. It owns the
//! backend-independent state that custom control UIs also need: muted/volume
//! memory, status transitions, events, and the common action semantics.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use video_player_core::{HookError, backend::PlaybackBackend};

use crate::config::{
    InitialState, PlaybackEvent, PlaybackState, PlaybackStatusKind, adjacent_speed,
};

#[derive(Debug)]
pub struct PlaybackController {
    muted: bool,
    volume: f32,
    events: VecDeque<PlaybackEvent>,
    dispatched: usize,
    last_status: Option<PlaybackStatusKind>,
    finished_sent: bool,
    error: Option<HookError>,
    track_error: Option<HookError>,
    scrub: Option<f32>,
    fps: f32,
    last_fps_tick: Option<Instant>,
    last_fps_status: Option<PlaybackStatusKind>,
    last_fps_frames: u64,
    fps_accum_time: f32,
    fps_accum_frames: u64,
}

impl Default for PlaybackController {
    fn default() -> Self {
        Self {
            muted: false,
            volume: 1.0,
            events: VecDeque::new(),
            dispatched: 0,
            last_status: None,
            finished_sent: false,
            error: None,
            track_error: None,
            scrub: None,
            fps: 0.0,
            last_fps_tick: None,
            last_fps_status: None,
            last_fps_frames: 0,
            fps_accum_time: 0.0,
            fps_accum_frames: 0,
        }
    }
}

impl PlaybackController {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn muted(&self) -> bool {
        self.muted
    }

    pub fn error(&self) -> Option<&HookError> {
        self.error.as_ref()
    }

    pub fn push_event(&mut self, event: PlaybackEvent) {
        self.events.push_back(event);
    }

    pub fn track_error(&self) -> Option<&HookError> {
        self.track_error.as_ref()
    }

    pub fn record_track_change(
        &mut self,
        track: video_player_core::Track,
        result: &Result<(), video_player_core::Error>,
    ) {
        self.track_error = result.as_ref().err().map(HookError::from);
        self.push_event(match &self.track_error {
            Some(error) => PlaybackEvent::TrackChangeFailed(error.clone()),
            None => PlaybackEvent::TrackChanged(track),
        });
    }

    pub fn clear_error_state(&mut self) {
        self.error = None;
        self.last_status = None;
        self.finished_sent = false;
    }

    pub fn scrub(&self) -> Option<f32> {
        self.scrub
    }

    pub fn set_scrub(&mut self, seconds: Option<f32>) {
        self.scrub = seconds
            .filter(|value| value.is_finite())
            .map(|value| value.max(0.0));
    }

    pub fn take_scrub(&mut self) -> Option<f32> {
        self.scrub.take()
    }

    /// Deliver new notifications once while retaining them for polling.
    pub fn dispatch_events(&mut self, callback: &mut dyn FnMut(&PlaybackEvent)) {
        for event in self.events.iter().skip(self.dispatched) {
            callback(event);
        }
        self.dispatched = self.events.len();
    }

    pub fn take_events(&mut self) -> Vec<PlaybackEvent> {
        self.dispatched = 0;
        self.events.drain(..).collect()
    }

    pub fn fail(&mut self, error: impl Into<HookError>) {
        let error = error.into();
        self.error = Some(error.clone());
        if self.last_status != Some(PlaybackStatusKind::Failed) {
            self.last_status = Some(PlaybackStatusKind::Failed);
            self.events
                .push_back(PlaybackEvent::StatusChanged(PlaybackStatusKind::Failed));
        }
        self.events.push_back(PlaybackEvent::Failed(error));
    }

    /// Record the backend's status after pumping. Emits status-change events
    /// and one `Finished` event per playback end. `delivered_frames` is also
    /// used to sample the actual frame rate over active playback time only.
    pub fn sync_events(
        &mut self,
        status: PlaybackStatusKind,
        finished: bool,
        delivered_frames: u64,
    ) {
        self.sync_events_at(status, finished, delivered_frames, Instant::now());
    }

    fn sync_events_at(
        &mut self,
        status: PlaybackStatusKind,
        finished: bool,
        delivered_frames: u64,
        now: Instant,
    ) {
        let active = status == PlaybackStatusKind::Playing;
        let was_active = self.last_fps_status == Some(PlaybackStatusKind::Playing);
        if let Some(last) = self.last_fps_tick {
            if active && was_active {
                let dt = now.duration_since(last).as_secs_f32();
                let frames = delivered_frames.saturating_sub(self.last_fps_frames);
                if dt > 0.0 {
                    self.fps_accum_time += dt;
                    self.fps_accum_frames += frames;
                    if self.fps_accum_time >= 0.5 {
                        self.fps = self.fps_accum_frames as f32 / self.fps_accum_time;
                        self.fps_accum_time = 0.0;
                        self.fps_accum_frames = 0;
                    }
                }
            } else if !active || !was_active {
                // Paused/seeking/buffering time must not dilute the frame rate.
                self.fps_accum_time = 0.0;
                self.fps_accum_frames = 0;
            }
        }
        self.last_fps_tick = Some(now);
        self.last_fps_status = Some(status);
        self.last_fps_frames = delivered_frames;
        if self.error.is_some() && status == PlaybackStatusKind::Failed {
            return;
        }
        if self.last_status != Some(status) {
            self.last_status = Some(status);
            self.events.push_back(PlaybackEvent::StatusChanged(status));
        }
        if finished {
            if !self.finished_sent {
                self.finished_sent = true;
                self.events.push_back(PlaybackEvent::Finished);
            }
        } else {
            self.finished_sent = false;
        }
    }

    pub fn apply_initial<P: PlaybackBackend>(
        &mut self,
        player: &mut P,
        state: &InitialState,
    ) -> Result<(), P::Error> {
        let memory_volume = state
            .volume
            .unwrap_or_else(|| player.volume())
            .clamp(0.0, 1.0);
        self.muted = state.muted;
        self.volume = memory_volume;
        self.fps = 0.0;
        self.last_fps_tick = None;
        self.last_fps_status = None;
        self.last_fps_frames = 0;
        self.fps_accum_time = 0.0;
        self.fps_accum_frames = 0;
        if state.muted {
            player.set_volume(0.0)?;
        } else if let Some(volume) = state.volume {
            player.set_volume(volume)?;
        }
        if let Some(speed) = state.speed
            && (speed - player.speed()).abs() > f32::EPSILON
        {
            player.set_speed(speed)?;
        }
        if let Some(position) = state.position {
            player.seek(position)?;
        }
        if state.playing {
            player.play();
        }
        Ok(())
    }

    pub fn needs_tick<P: PlaybackBackend>(&self, player: &P) -> bool {
        if self.error.is_some() {
            return false;
        }
        player.is_playing() || player.is_seeking() || player.delivered_video_frames() == 0
    }

    pub fn state<P: PlaybackBackend>(&self, player: &P) -> PlaybackState {
        let position = player.position();
        let duration = player.duration();
        let delivered = player.delivered_video_frames();
        PlaybackState {
            status: player.status().into(),
            position: duration.map_or(position, |end| position.min(end)),
            duration,
            speed: player.speed(),
            volume: player.volume(),
            muted: self.muted,
            video_buffered: player.video_buffered(),
            audio_buffered: player.audio_buffered(),
            finished: player.is_finished(),
            delivered_video_frames: delivered,
            fps: self.fps,
        }
    }

    pub fn play<P: PlaybackBackend>(&mut self, player: &mut P) {
        player.play();
    }

    pub fn pause<P: PlaybackBackend>(&mut self, player: &mut P) {
        player.pause();
    }

    pub fn toggle_play<P: PlaybackBackend>(&mut self, player: &mut P) -> Result<(), P::Error> {
        if player.is_finished() {
            player.seek(Duration::ZERO)?;
            player.play();
        } else if player.is_playing() {
            player.pause();
        } else {
            player.play();
        }
        Ok(())
    }

    pub fn restart<P: PlaybackBackend>(&mut self, player: &mut P) -> Result<(), P::Error> {
        self.scrub = None;
        player.seek(Duration::ZERO)
    }

    pub fn seek<P: PlaybackBackend>(
        &mut self,
        player: &mut P,
        position: Duration,
    ) -> Result<(), P::Error> {
        self.scrub = None;
        player.seek(position)
    }

    pub fn seek_relative<P: PlaybackBackend>(
        &mut self,
        player: &mut P,
        seconds: i64,
    ) -> Result<(), P::Error> {
        self.scrub = None;
        let current = player.position();
        let target = if seconds >= 0 {
            current.saturating_add(Duration::from_secs(seconds as u64))
        } else {
            current.saturating_sub(Duration::from_secs(seconds.unsigned_abs()))
        };
        player.seek(target)
    }

    pub fn set_volume<P: PlaybackBackend>(
        &mut self,
        player: &mut P,
        volume: f32,
    ) -> Result<(), P::Error> {
        if !volume.is_finite() {
            return Ok(());
        }
        let volume = volume.clamp(0.0, 1.0);
        self.muted = volume <= 0.0;
        self.volume = volume;
        player.set_volume(volume)
    }

    pub fn adjust_volume<P: PlaybackBackend>(
        &mut self,
        player: &mut P,
        delta: f32,
    ) -> Result<(), P::Error> {
        let current = if self.muted { 0.0 } else { player.volume() };
        self.set_volume(player, current + delta)
    }

    pub fn set_muted<P: PlaybackBackend>(
        &mut self,
        player: &mut P,
        muted: bool,
    ) -> Result<(), P::Error> {
        if muted == self.muted {
            return Ok(());
        }
        if muted {
            let volume = player.volume();
            if volume > 0.0 {
                self.volume = volume.clamp(0.0, 1.0);
            }
            self.muted = true;
            player.set_volume(0.0)
        } else {
            self.muted = false;
            player.set_volume(self.volume.clamp(0.0, 1.0))
        }
    }

    pub fn toggle_mute<P: PlaybackBackend>(&mut self, player: &mut P) -> Result<(), P::Error> {
        self.set_muted(player, !self.muted)
    }

    pub fn set_speed<P: PlaybackBackend>(
        &mut self,
        player: &mut P,
        speed: f32,
    ) -> Result<(), P::Error> {
        if !speed.is_finite() {
            return Ok(());
        }
        player.set_speed(crate::config::clamp_speed(speed))
    }

    pub fn step_speed<P: PlaybackBackend>(
        &mut self,
        player: &mut P,
        faster: bool,
    ) -> Result<(), P::Error> {
        if let Some(rate) = adjacent_speed(player.speed(), faster) {
            player.set_speed(rate)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::InitialState;

    use video_player_core::PlaybackStatus;
    struct FakePlayer {
        playing: bool,
        finished: bool,
        position: Duration,
        duration: Option<Duration>,
        speed: f32,
        volume: f32,
        status: PlaybackStatus,
    }

    impl Default for FakePlayer {
        fn default() -> Self {
            Self {
                playing: false,
                finished: false,
                position: Duration::ZERO,
                duration: Some(Duration::from_secs(100)),
                speed: 1.0,
                volume: 0.5,
                status: PlaybackStatus::Paused,
            }
        }
    }

    impl PlaybackBackend for FakePlayer {
        type Error = &'static str;

        fn play(&mut self) {
            self.playing = true;
            self.status = PlaybackStatus::Playing;
        }
        fn pause(&mut self) {
            self.playing = false;
            self.status = PlaybackStatus::Paused;
        }
        fn is_playing(&self) -> bool {
            self.playing
        }
        fn is_finished(&self) -> bool {
            self.finished
        }
        fn is_seeking(&self) -> bool {
            false
        }
        fn position(&self) -> Duration {
            self.position
        }
        fn duration(&self) -> Option<Duration> {
            self.duration
        }
        fn speed(&self) -> f32 {
            self.speed
        }
        fn set_speed(&mut self, speed: f32) -> Result<(), Self::Error> {
            self.speed = speed;
            Ok(())
        }
        fn volume(&self) -> f32 {
            self.volume
        }
        fn set_volume(&mut self, volume: f32) -> Result<(), Self::Error> {
            self.volume = volume;
            Ok(())
        }
        fn seek(&mut self, position: Duration) -> Result<(), Self::Error> {
            self.position = position;
            Ok(())
        }
        fn status(&self) -> PlaybackStatus {
            self.status
        }
        fn video_buffered(&self) -> Duration {
            Duration::ZERO
        }
        fn audio_buffered(&self) -> Option<Duration> {
            None
        }
        fn delivered_video_frames(&self) -> u64 {
            1
        }
    }

    #[test]
    fn dispatch_does_not_replay_events_waiting_for_poll() {
        let mut controller = PlaybackController::new();
        let mut delivered = Vec::new();
        controller.push_event(PlaybackEvent::RetryRequested);
        controller.dispatch_events(&mut |e| delivered.push(e.clone()));
        controller.dispatch_events(&mut |e| delivered.push(e.clone()));
        controller.push_event(PlaybackEvent::Finished);
        controller.dispatch_events(&mut |e| delivered.push(e.clone()));
        assert_eq!(delivered, controller.take_events());
        controller.push_event(PlaybackEvent::RetryRequested);
        controller.dispatch_events(&mut |e| delivered.push(e.clone()));
        assert_eq!(delivered.len(), 3);
    }

    #[test]
    fn mute_remembers_volume_and_events_fire_once() {
        let mut player = FakePlayer::default();
        let mut controller = PlaybackController::new();
        controller
            .apply_initial(&mut player, &InitialState::default())
            .unwrap();
        controller.toggle_mute(&mut player).unwrap();
        assert!(controller.muted());
        assert_eq!(player.volume, 0.0);
        controller.toggle_mute(&mut player).unwrap();
        assert!(!controller.muted());
        assert!((player.volume - 0.5).abs() < 1e-6);

        controller.sync_events(PlaybackStatusKind::Playing, false, 1);
        controller.sync_events(PlaybackStatusKind::Finished, true, 1);
        controller.sync_events(PlaybackStatusKind::Finished, true, 1);
        let events = controller.take_events();
        assert!(events.contains(&PlaybackEvent::Finished));
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, PlaybackEvent::Finished))
                .count(),
            1
        );
    }

    #[test]
    fn fps_excludes_paused_time() {
        let mut controller = PlaybackController::new();
        let base = Instant::now();
        controller.sync_events_at(PlaybackStatusKind::Playing, false, 0, base);
        controller.sync_events_at(
            PlaybackStatusKind::Playing,
            false,
            60,
            base + Duration::from_secs(1),
        );
        assert!((controller.fps - 60.0).abs() < 0.01);

        // Five seconds paused must not dilute the sampled frame rate.
        controller.sync_events_at(
            PlaybackStatusKind::Paused,
            false,
            60,
            base + Duration::from_secs(6),
        );
        assert!((controller.fps - 60.0).abs() < 0.01);

        // Resume and deliver another 60 frames over one active second.
        controller.sync_events_at(
            PlaybackStatusKind::Playing,
            false,
            60,
            base + Duration::from_secs(7),
        );
        controller.sync_events_at(
            PlaybackStatusKind::Playing,
            false,
            120,
            base + Duration::from_secs(8),
        );
        assert!((controller.fps - 60.0).abs() < 0.01);
    }

    #[test]
    fn scrub_is_shared_and_cleared_by_seek() {
        let mut player = FakePlayer::default();
        let mut controller = PlaybackController::new();
        controller.set_scrub(Some(12.5));
        assert_eq!(controller.scrub(), Some(12.5));
        controller
            .seek(&mut player, Duration::from_secs(5))
            .unwrap();
        assert_eq!(controller.scrub(), None);
        assert_eq!(player.position, Duration::from_secs(5));
    }

    #[test]
    fn events_can_be_pushed_and_error_state_cleared() {
        let mut controller = PlaybackController::new();
        controller.push_event(PlaybackEvent::SourceRefreshStarted);
        controller.push_event(PlaybackEvent::RetryRequested);
        let events = controller.take_events();
        assert!(events.contains(&PlaybackEvent::SourceRefreshStarted));
        assert!(events.contains(&PlaybackEvent::RetryRequested));

        controller.fail(HookError::expired("expired token"));
        assert_eq!(
            controller.error().map(|error| error.kind),
            Some(video_player_core::HookErrorKind::Expired)
        );
        controller.clear_error_state();
        assert_eq!(controller.error(), None);
        let events = controller.take_events();
        assert!(
            events
                .iter()
                .any(|event| matches!(event, PlaybackEvent::Failed(_)))
        );
    }

    #[test]
    fn actions_update_state() {
        let mut player = FakePlayer::default();
        let mut controller = PlaybackController::new();
        controller.toggle_play(&mut player).unwrap();
        assert!(player.is_playing());
        controller.pause(&mut player);
        assert!(!player.is_playing());
        controller.set_volume(&mut player, 0.8).unwrap();
        assert!((player.volume - 0.8).abs() < 1e-6);
        controller.step_speed(&mut player, true).unwrap();
        assert!((player.speed - 1.25).abs() < 1e-6);
        let state = controller.state(&player);
        assert_eq!(state.status, PlaybackStatusKind::Paused);
        assert!((state.volume - 0.8).abs() < 1e-6);
    }
}
