use std::{path::PathBuf, time::Duration};
#[path = "../../../shared/gui/tools.rs"]
mod tools;
pub use tools::MediaAction;

use iced_runtime::{
    Task,
    core::{
        Color, Element, Length, alignment, border,
        keyboard::{Event as KeyEvent, Key, key::Named},
        window::Mode,
    },
    futures::{Subscription, keyboard as keyboard_subscription},
    window,
};
use iced_widget::{
    Column, Row, button, container, hover, mouse_area, pick_list, progress_bar, slider, space,
    text, tooltip,
};
use video_player_wgpu_27::{
    Error, HookError, InputOptions, PlaybackInfo, Player, PlayerOptions, PlayerRequest, Session,
    SourceProvider, SourceResolveReason, SourceState, VideoStreamInfo, WorkerStage,
};

use unic_langid::LanguageIdentifier;

use crate::widget::VideoWidget;
use video_player_ui::{
    self as config, ControlPosition, Controls, Icon, InitialState, KeyCode, Keymap, Localizer,
    OverlayColors, Palette, PlaybackBackend, PlaybackEvent, PlaybackState, PlaybackStatusKind,
    PlayerAction, PlayerTheme, ShortcutAction, Speed, VolumeStyle, control::PlaybackController,
    format_time,
};

static SPEED_OPTIONS: [Speed; 9] = Speed::ALL;

type StatsProvider = Box<dyn Fn(&PlaybackState, &PlaybackInfo, &VideoStreamInfo) -> Vec<String>>;

/// Messages produced by the built-in player UI and its subscription.
#[derive(Clone, Debug, PartialEq)]
pub enum VideoMessage {
    /// Playback menu action.
    Media(MediaAction),
    /// Drive decoding and grab a freshly delivered frame.
    Tick,
    /// Toggle playback, or replay after reaching the end.
    PlayPause,
    /// Seek to the beginning.
    Restart,
    /// Seek to a position in seconds.
    Seek(f32),
    /// Preview a drag position in seconds without seeking yet.
    PreviewSeek(f32),
    /// Commit the drag position from [`PreviewSeek`](Self::PreviewSeek).
    SeekCommit,
    /// Seek relative to the current position by a number of seconds.
    SeekRelative(i64),
    /// Set the volume on the 0.0 through 1.0 scale.
    SetVolume(f32),
    /// Add a signed amount to the current volume.
    AdjustVolume(f32),
    /// Mute audio or restore the previous volume.
    ToggleMute,
    /// Set the playback rate relative to normal speed.
    SetSpeed(f32),
    /// Step to the next or previous preset speed.
    SpeedStep(bool),
    /// Ask the host application to toggle fullscreen for its window.
    ToggleFullscreen,
    /// Show or hide the track selector.
    ToggleTracks,
    /// Select a video, audio or subtitle track.
    SelectTrack(crate::Track),
    /// Toggle the playback statistics overlay.
    ToggleStats,
    /// Show or hide the popup volume panel.
    VolumePopup(bool),
    /// Retry the failed source.
    Retry,
    /// A high-level player action emitted by controls or custom actions.
    Action(PlayerAction),
    /// A custom control button emitted this application-defined command.
    Custom(u32),
}

/// A custom button rendered in the built-in control bar.
#[derive(Clone, Debug, PartialEq)]
struct CustomControl {
    icon: Icon,
    label: String,
    command: u32,
}

/// A custom button that emits a shared [`PlayerAction`].
#[derive(Clone, Debug, PartialEq)]
struct ActionControl {
    icon: Icon,
    label: String,
    action: PlayerAction,
}

#[derive(Clone)]
struct SourceConfig {
    request: PlayerRequest,
    device: Option<(wgpu::Device, wgpu::Queue)>,
}

/// Builder for [`VideoPlayer`].
pub struct VideoPlayerBuilder {
    background: bool,
    player: Option<Player>,
    source: Option<PathBuf>,
    media: InputOptions,
    options: PlayerOptions,
    selection: crate::SelectionOptions,
    device: Option<(wgpu::Device, wgpu::Queue)>,
    initial: InitialState,
    controls: Controls,
    theme: PlayerTheme,
    palette: Option<Palette>,
    overlay: OverlayColors,
    language: Option<LanguageIdentifier>,
    custom_controls: Vec<CustomControl>,
    custom_actions: Vec<ActionControl>,
    retry_source: Option<PlayerRequest>,
    source_provider: Option<Box<dyn SourceProvider>>,
    stats_provider: Option<StatsProvider>,
}

impl Default for VideoPlayerBuilder {
    fn default() -> Self {
        Self {
            background: false,
            player: None,
            source: None,
            media: InputOptions::default(),
            options: PlayerOptions::default(),
            selection: Default::default(),
            device: None,
            initial: InitialState::default(),
            controls: Controls::default(),
            theme: PlayerTheme::Dark,
            palette: None,
            overlay: OverlayColors::default(),
            language: None,
            custom_controls: Vec::new(),
            custom_actions: Vec::new(),
            retry_source: None,
            source_provider: None,
            stats_provider: None,
        }
    }
}

impl VideoPlayerBuilder {
    /// Open and decode sources on a worker bound to the renderer device.
    /// Direct player access and callbacks taking a native player require synchronous mode.
    pub fn background(mut self, enabled: bool) -> Self {
        self.background = enabled;
        self
    }

    /// Use an already opened player. It must live on the iced renderer device.
    pub fn player(mut self, player: Player) -> Self {
        self.player = Some(player);
        self
    }

    /// Open this media path or URL. Without [`device`](Self::device), opening
    /// is deferred until the widget learns the iced renderer's device.
    pub fn source(mut self, source: impl Into<PathBuf>) -> Self {
        self.source = Some(source.into());
        self
    }

    /// Use a configurable provider for initial opening and retry/refresh.
    pub fn source_provider(mut self, provider: impl SourceProvider + 'static) -> Self {
        self.source_provider = Some(Box::new(provider));
        self
    }

    /// Set FFmpeg options for opening the configured source.
    pub fn media(mut self, media: InputOptions) -> Self {
        self.media = media;
        self
    }

    /// Choose audio and buffering settings when opening a source.
    pub fn options(mut self, options: PlayerOptions) -> Self {
        self.options = options;
        self
    }

    /// Filter automatic decoder candidates when opening a source.
    pub fn selection(mut self, selection: crate::SelectionOptions) -> Self {
        self.selection = selection;
        self
    }

    /// Open [`source`](Self::source) immediately on this device and queue.
    /// The device must be the one used by the iced renderer.
    pub fn device(mut self, device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        self.device = Some((device.clone(), queue.clone()));
        self
    }

    /// Set startup playback, volume, speed and seek preferences.
    pub fn initial_state(mut self, state: InitialState) -> Self {
        self.initial = state;
        self
    }

    /// Choose whether playback starts as soon as the source opens.
    pub fn autoplay(mut self, autoplay: bool) -> Self {
        self.initial.playing = autoplay;
        self
    }

    /// Configure the built-in controls and shortcuts.
    pub fn controls(mut self, controls: Controls) -> Self {
        self.controls = controls;
        self
    }

    /// Choose a built-in theme for the player.
    pub fn theme(mut self, theme: PlayerTheme) -> Self {
        self.theme = theme;
        self
    }

    /// Override the colors supplied by the built-in theme.
    pub fn palette(mut self, palette: Palette) -> Self {
        self.palette = Some(palette);
        self
    }

    /// Customize the colors and opacity of the control bar.
    pub fn overlay(mut self, overlay: OverlayColors) -> Self {
        self.overlay = overlay;
        self
    }

    /// Use the given language for built-in UI text instead of the system language.
    pub fn language(mut self, language: LanguageIdentifier) -> Self {
        self.language = Some(language);
        self
    }

    /// Remember a source for [`retry`](VideoPlayer::retry) when building
    /// around an already opened player (for example from the runner).
    pub fn retry_source(mut self, request: PlayerRequest) -> Self {
        self.retry_source = Some(request);
        self
    }

    /// Add a button that sends [VideoMessage::Custom] with the supplied command ID.
    pub fn custom_control(mut self, icon: Icon, label: impl Into<String>, command: u32) -> Self {
        self.custom_controls.push(CustomControl {
            icon,
            label: label.into(),
            command,
        });
        self
    }

    /// Add a custom button that emits [`VideoMessage::Action`].
    pub fn custom_action(
        mut self,
        icon: Icon,
        label: impl Into<String>,
        action: PlayerAction,
    ) -> Self {
        self.custom_actions.push(ActionControl {
            icon,
            label: label.into(),
            action,
        });
        self
    }

    /// Append application-defined lines to the statistics overlay.
    pub fn stats_provider(
        mut self,
        provider: impl Fn(&PlaybackState, &PlaybackInfo, &VideoStreamInfo) -> Vec<String> + 'static,
    ) -> Self {
        self.stats_provider = Some(Box::new(provider));
        self
    }

    /// Validate the initial settings and create the player component.
    pub fn build(self) -> Result<VideoPlayer, Error> {
        self.initial.validate().map_err(Error::Configuration)?;
        let widget = VideoWidget::default();
        let mut player = None;
        let mut source = None;
        let mut controller = PlaybackController::new();

        if let Some(open) = self.player {
            widget.bind_device(open.device(), open.queue());
            if self.background {
                return Err(Error::Configuration(
                    "native players require synchronous mode",
                ));
            }
            player = Some(Session::local(open));
        } else if let Some(path) = self.source {
            let request = PlayerRequest::new(path)
                .media(self.media)
                .options(self.options)
                .selection(self.selection);
            let config = SourceConfig {
                request,
                device: self.device,
            };
            if let Some((device, queue)) = config.device.clone() {
                let opened = Session::open(&config.request, &device, &queue, self.background)?;
                widget.bind_device(opened.device(), opened.queue());
                player = Some(opened);
            }
            source = Some(config);
        } else if self.source_provider.is_none() {
            return Err(Error::Configuration(
                "a player, media source, or source provider is required",
            ));
        }

        if source.is_none()
            && let Some(request) = self.retry_source
        {
            let device = player
                .as_ref()
                .map(|player| (player.device().clone(), player.queue().clone()));
            source = Some(SourceConfig { request, device });
        }
        if let Some(player) = &mut player {
            controller.apply_initial(player, &self.initial)?;
        }
        let localizer = Localizer::new(self.language);

        Ok(VideoPlayer {
            tools: Default::default(),
            background: self.background,
            widget,
            player,
            source,
            controller,
            initial: self.initial,
            controls: self.controls,
            theme: self.theme,
            palette: self.palette.unwrap_or_else(|| *self.theme.palette()),
            overlay: self.overlay,
            localizer,
            custom_controls: self.custom_controls,
            custom_actions: self.custom_actions,
            stats_provider: self.stats_provider,
            source_provider: self.source_provider,
            provider_pending: false,
            provider_reason: SourceResolveReason::Initial,
            provider_initialized: false,
            show_stats: false,
            show_tracks: false,
            volume_popup: false,
            fullscreen: false,
        })
    }
}

/// A complete iced video player component. It owns the [`Player`], drives
/// decoding through [`subscription`](Self::subscription), schedules repaints
/// with the window frame stream and renders the optional control bar.
pub struct VideoPlayer {
    tools: tools::Tools,
    widget: VideoWidget,
    background: bool,
    player: Option<Session>,
    source: Option<SourceConfig>,
    controller: PlaybackController,
    initial: InitialState,
    controls: Controls,
    theme: PlayerTheme,
    palette: Palette,
    overlay: OverlayColors,
    localizer: Localizer,
    custom_controls: Vec<CustomControl>,
    custom_actions: Vec<ActionControl>,
    stats_provider: Option<StatsProvider>,
    source_provider: Option<Box<dyn SourceProvider>>,
    provider_pending: bool,
    provider_reason: SourceResolveReason,
    provider_initialized: bool,
    show_stats: bool,
    show_tracks: bool,
    volume_popup: bool,
    fullscreen: bool,
}

impl VideoPlayer {
    /// Start configuring a player with default controls.
    pub fn builder() -> VideoPlayerBuilder {
        VideoPlayerBuilder::default()
    }

    /// Create a player with default settings around an already opened player.
    pub fn new(player: Player) -> Result<Self, Error> {
        Self::builder().player(player).build()
    }

    /// Change one audio, video or subtitle track without reopening the source.
    /// A rejected selection leaves the current player in place.
    pub fn select_track(&mut self, track: crate::Track) -> Result<(), Error> {
        let player = self
            .player
            .as_mut()
            .ok_or(Error::Configuration("no player is open"))?;
        let result = player.select_track(track);
        if player.stage().is_none() {
            self.controller.record_track_change(track, &result);
        }
        result
    }

    /// Switch audio outputs. Background mode queues this operation.
    pub fn set_audio_device(&mut self, name: Option<&str>) -> Result<(), Error> {
        self.parts()?.1.set_audio_device(name)
    }

    /// Current output name, absent for default routing or disabled audio.
    pub fn audio_device(&self) -> Option<&str> {
        self.player.as_ref().and_then(Session::audio_device)
    }

    /// Consume a background device change failure without interrupting playback.
    pub fn take_audio_device_error(&mut self) -> Option<Error> {
        self.player
            .as_mut()
            .and_then(Session::take_audio_device_error)
    }

    /// Current metadata after the first worker snapshot or synchronous open.
    pub fn video_info(&self) -> Option<&VideoStreamInfo> {
        self.player
            .as_ref()
            .filter(|p| p.stage() != Some(WorkerStage::Probing))
            .map(Session::video_info)
    }

    /// Stream choices after initial preparation.
    pub fn active_tracks(&self) -> Option<crate::ActiveTracks> {
        self.player
            .as_ref()
            .filter(|p| {
                !matches!(
                    p.stage(),
                    Some(WorkerStage::Probing | WorkerStage::Preparing)
                )
            })
            .map(Session::active_tracks)
    }

    /// Current stage of background playback, absent in synchronous mode.
    pub fn worker_stage(&self) -> Option<WorkerStage> {
        self.player.as_ref().and_then(Session::stage)
    }

    /// Interrupt background opening or playback. Use retry to start again.
    pub fn cancel_background(&mut self) {
        if let Some(player) = &self.player {
            player.cancel();
        }
    }

    /// Borrow the underlying player in synchronous mode.
    pub fn player(&self) -> Option<&Player> {
        self.player.as_ref().and_then(Session::player)
    }

    /// Mutably borrow the underlying player when available.
    pub fn player_mut(&mut self) -> Option<&mut Player> {
        self.player.as_mut().and_then(Session::player_mut)
    }

    /// Borrow the control bar configuration.
    pub fn controls(&self) -> &Controls {
        &self.controls
    }

    /// Edit the control bar and keyboard bindings for subsequent draws.
    pub fn controls_mut(&mut self) -> &mut Controls {
        &mut self.controls
    }

    /// The selected built-in theme, independent of any custom palette.
    pub fn theme(&self) -> PlayerTheme {
        self.theme
    }

    /// Whether an open player has a running playback clock.
    pub fn is_playing(&self) -> bool {
        self.player.as_ref().is_some_and(Session::is_playing)
    }

    /// Whether the open player has reached the end and drained its buffers.
    pub fn is_finished(&self) -> bool {
        self.player.as_ref().is_some_and(Session::is_finished)
    }

    /// Read the UI playback state, or None before a player is available.
    pub fn status(&self) -> Option<PlaybackStatusKind> {
        self.player
            .as_ref()
            .map(|player| PlaybackStatusKind::from(player.status()))
    }

    /// Whether the control bar considers audio muted.
    pub fn muted(&self) -> bool {
        self.controller.muted()
    }

    /// True while a configured source provider is being polled.
    pub fn is_refreshing_source(&self) -> bool {
        self.provider_pending
    }

    /// Dispatch a high-level player action. Application-defined actions
    /// (PiP and custom commands) are still delivered via `VideoMessage::Action`
    /// and may also call this method directly.
    pub fn action(&mut self, action: PlayerAction) -> Result<(), Error> {
        match action {
            PlayerAction::TogglePlay => self.toggle_play(),
            PlayerAction::ToggleMute => self.toggle_mute(),
            PlayerAction::Restart => self.restart(),
            PlayerAction::ToggleFullscreen => {
                self.fullscreen = !self.fullscreen;
                Ok(())
            }
            PlayerAction::OpenStats => {
                self.show_stats = !self.show_stats;
                Ok(())
            }
            PlayerAction::Retry => self.retry(),
            PlayerAction::RefreshSource => self.refresh_source(),
            PlayerAction::TogglePictureInPicture | PlayerAction::Custom(_) => Ok(()),
        }
    }

    /// Borrow the current error, if any, without clearing it.
    pub fn error(&self) -> Option<&HookError> {
        self.controller.error()
    }

    /// Read playback and buffering statistics once the source is open.
    pub fn info(&self) -> Option<PlaybackInfo> {
        self.player.as_ref().map(Session::playback_info)
    }

    /// A UI-independent snapshot for custom control UIs.
    pub fn state(&self) -> Option<PlaybackState> {
        self.player
            .as_ref()
            .map(|player| self.controller.state(player))
    }

    /// Drain playback events since the last call.
    pub fn take_events(&mut self) -> Vec<PlaybackEvent> {
        self.controller.take_events()
    }

    /// The widget's device and queue once the iced renderer has supplied them.
    pub fn gpu(&self) -> Option<(&wgpu::Device, &wgpu::Queue)> {
        self.widget.gpu()
    }

    /// Start or resume an open player. Has no effect while the source is pending.
    pub fn play(&mut self) {
        if let Some(player) = &mut self.player {
            self.controller.play(player);
        }
    }

    /// Pause an open player without clearing its buffers.
    pub fn pause(&mut self) {
        if let Some(player) = &mut self.player {
            self.controller.pause(player);
        }
    }

    fn parts(&mut self) -> Result<(&mut PlaybackController, &mut Session), Error> {
        let Self {
            controller, player, ..
        } = self;
        let player = player
            .as_mut()
            .ok_or(Error::Configuration("the player is not open yet"))?;
        Ok((controller, player))
    }

    /// Pause or resume playback, restarting from zero if playback has ended.
    pub fn toggle_play(&mut self) -> Result<(), Error> {
        let (controller, player) = self.parts()?;
        controller.toggle_play(player)
    }

    /// Seek to the beginning while preserving the play or pause state.
    pub fn restart(&mut self) -> Result<(), Error> {
        let (controller, player) = self.parts()?;
        controller.restart(player)
    }

    /// Seek to an absolute position in media time.
    pub fn seek(&mut self, position: Duration) -> Result<(), Error> {
        let (controller, player) = self.parts()?;
        controller.seek(player, position)
    }

    /// Seek by a signed number of seconds, stopping at the start or end of the media.
    pub fn seek_by(&mut self, seconds: i64) -> Result<(), Error> {
        let (controller, player) = self.parts()?;
        controller.seek_relative(player, seconds)
    }

    /// Set the UI volume. Finite values are clamped to 0.0 through 1.0.
    pub fn set_volume(&mut self, volume: f32) -> Result<(), Error> {
        let (controller, player) = self.parts()?;
        controller.set_volume(player, volume)
    }

    /// Mute audio or restore the volume remembered before muting.
    pub fn set_muted(&mut self, muted: bool) -> Result<(), Error> {
        let (controller, player) = self.parts()?;
        controller.set_muted(player, muted)
    }

    /// Switch between muted and audible playback.
    pub fn toggle_mute(&mut self) -> Result<(), Error> {
        let (controller, player) = self.parts()?;
        controller.toggle_mute(player)
    }

    /// Set the playback multiplier from 0.25 through 4.0. Pitch is preserved.
    pub fn set_speed(&mut self, speed: f32) -> Result<(), Error> {
        let (controller, player) = self.parts()?;
        controller.set_speed(player, speed)
    }

    /// Select the next faster preset if true, or the next slower preset if false.
    pub fn step_speed(&mut self, faster: bool) -> Result<(), Error> {
        let (controller, player) = self.parts()?;
        controller.step_speed(player, faster)
    }

    fn retry_static(&mut self) -> Result<(), Error> {
        if self.source.is_none() {
            return Err(Error::Configuration("no media source is configured"));
        }
        self.player = None;
        self.widget.clear_frame();
        self.controller = PlaybackController::new();
        self.provider_pending = false;
        self.show_stats = false;
        self.show_tracks = false;
        self.volume_popup = false;
        self.try_open()
    }

    fn begin_provider_refresh(&mut self, reason: SourceResolveReason) -> Result<(), Error> {
        if self.provider_pending {
            return Ok(());
        }
        if self.source_provider.is_none() {
            return self.retry_static();
        }
        if self.controller.error().is_some() {
            self.controller.clear_error_state();
        }
        self.player = None;
        self.widget.clear_frame();
        self.controller.set_scrub(None);
        self.show_stats = false;
        self.show_tracks = false;
        self.volume_popup = false;
        self.provider_pending = true;
        self.provider_reason = reason;
        if matches!(
            reason,
            SourceResolveReason::Retry | SourceResolveReason::Reconnect
        ) {
            self.controller.push_event(PlaybackEvent::RetryRequested);
        }
        self.controller
            .push_event(PlaybackEvent::SourceRefreshStarted);
        self.try_open()
    }

    fn poll_provider(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) -> Result<(), Error> {
        if !self.provider_pending {
            return Ok(());
        }
        let state = match self.source_provider.as_mut() {
            Some(provider) => provider.resolve(self.provider_reason),
            None => SourceState::Failed("source provider is missing".into()),
        };
        match state {
            SourceState::Pending => Ok(()),
            SourceState::Ready(request) => {
                self.provider_pending = false;
                self.controller.push_event(PlaybackEvent::SourceChanged);
                let events = self.controller.take_events();
                let mut player = match Session::open(&request, device, queue, self.background) {
                    Ok(player) => player,
                    Err(error) => {
                        for event in events {
                            self.controller.push_event(event);
                        }
                        let hook_error = HookError::from(&error);
                        self.controller
                            .push_event(PlaybackEvent::SourceRefreshFailed(hook_error.clone()));
                        self.controller.fail(hook_error);
                        return Err(error);
                    }
                };
                let mut controller = PlaybackController::new();
                if let Err(error) = controller.apply_initial(&mut player, &self.initial) {
                    for event in events {
                        self.controller.push_event(event);
                    }
                    let hook_error = HookError::from(&error);
                    self.controller
                        .push_event(PlaybackEvent::SourceRefreshFailed(hook_error.clone()));
                    self.controller.fail(hook_error);
                    return Err(error);
                }
                for event in events {
                    controller.push_event(event);
                }
                self.controller = controller;
                self.widget.clear_frame();
                self.player = Some(player);
                self.provider_initialized = true;
                Ok(())
            }
            SourceState::Failed(message) => {
                self.provider_pending = false;
                self.controller
                    .push_event(PlaybackEvent::SourceRefreshFailed(message.clone()));
                self.controller.fail(message.clone());
                Err(Error::Source(message))
            }
        }
    }

    /// Retry opening the current source. When a [`SourceProvider`] is
    /// configured, this resolves a fresh request with `SourceResolveReason::Retry`.
    pub fn retry(&mut self) -> Result<(), Error> {
        if self.source_provider.is_some() {
            return self.begin_provider_refresh(SourceResolveReason::Retry);
        }
        self.retry_static()
    }

    /// Alias for [`retry`](Self::retry).
    pub fn reopen(&mut self) -> Result<(), Error> {
        self.retry()
    }

    /// Ask the configured source provider for a fresh request even outside an
    /// error flow. Falls back to retrying the static source.
    pub fn refresh_source(&mut self) -> Result<(), Error> {
        if self.source_provider.is_some() {
            return self.begin_provider_refresh(SourceResolveReason::Retry);
        }
        self.retry_static()
    }

    /// Replace the media source. Opening is deferred until the iced renderer
    /// device is known, or starts immediately if it is already known. Pending
    /// provider work is cancelled and the provider is detached from this source.
    pub fn set_source(&mut self, request: PlayerRequest) -> Result<(), Error> {
        if let Some(provider) = self.source_provider.as_mut() {
            provider.cancel();
        }
        self.tools.reset_source();
        self.source_provider = None;
        self.provider_pending = false;
        self.source = Some(SourceConfig {
            request,
            device: None,
        });
        self.player = None;
        self.widget.clear_frame();
        self.controller = PlaybackController::new();
        self.show_stats = false;
        self.show_tracks = false;
        self.volume_popup = false;
        self.try_open()
    }

    /// Replace the media source on a specific device and queue. The device
    /// must match the iced renderer. Pending provider work is cancelled.
    pub fn set_source_on_device(
        &mut self,
        request: PlayerRequest,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Result<(), Error> {
        if let Some(provider) = self.source_provider.as_mut() {
            provider.cancel();
        }
        self.tools.reset_source();
        self.source_provider = None;
        self.provider_pending = false;
        self.source = Some(SourceConfig {
            request,
            device: Some((device.clone(), queue.clone())),
        });
        self.player = None;
        self.widget.clear_frame();
        self.controller = PlaybackController::new();
        self.show_stats = false;
        self.show_tracks = false;
        self.volume_popup = false;
        self.try_open()
    }

    /// Handle a UI message. Application code forwards messages from
    /// [`subscription`](Self::subscription) and from [`view`](Self::view).
    pub fn update(&mut self, message: VideoMessage) -> Result<(), Error> {
        match message {
            VideoMessage::Media(action) => {
                self.run_tool(action);
                self.show_tracks = !self.tools.message.is_empty();
                return Ok(());
            }
            VideoMessage::Tick => {
                self.tools.poll();
                self.try_open()?;
                return self.pump();
            }
            VideoMessage::Retry => return self.retry(),
            VideoMessage::Action(action) => return self.action(action),
            VideoMessage::ToggleFullscreen => {
                self.fullscreen = !self.fullscreen;
                return Ok(());
            }
            VideoMessage::ToggleTracks => {
                self.show_tracks = !self.show_tracks;
                return Ok(());
            }
            VideoMessage::SelectTrack(track) => {
                self.show_tracks = self.select_track(track).is_err();
                return Ok(());
            }
            VideoMessage::ToggleStats => {
                self.show_stats = !self.show_stats;
                return Ok(());
            }
            VideoMessage::VolumePopup(open) => {
                self.volume_popup = open;
                return Ok(());
            }
            VideoMessage::Custom(_) => return Ok(()),
            _ => {}
        }

        let Some(player) = &mut self.player else {
            return Ok(());
        };
        match message {
            VideoMessage::Tick
            | VideoMessage::Media(_)
            | VideoMessage::Retry
            | VideoMessage::Action(_)
            | VideoMessage::ToggleFullscreen
            | VideoMessage::ToggleTracks
            | VideoMessage::SelectTrack(_)
            | VideoMessage::ToggleStats
            | VideoMessage::VolumePopup(_)
            | VideoMessage::Custom(_) => unreachable!(),
            VideoMessage::PlayPause => {
                let player = &mut *player;
                self.controller.toggle_play(player)?;
            }
            VideoMessage::Restart => {
                let player = &mut *player;
                self.controller.restart(player)?;
            }
            VideoMessage::Seek(seconds) => {
                if seconds.is_finite() {
                    let player = &mut *player;
                    self.controller
                        .seek(player, Duration::from_secs_f32(seconds.max(0.0)))?;
                }
            }
            VideoMessage::PreviewSeek(seconds) => {
                if seconds.is_finite() {
                    self.controller.set_scrub(Some(seconds));
                }
            }
            VideoMessage::SeekCommit => {
                if let Some(seconds) = self.controller.take_scrub() {
                    let player = &mut *player;
                    self.controller
                        .seek(player, Duration::from_secs_f32(seconds.max(0.0)))?;
                }
            }
            VideoMessage::SeekRelative(seconds) => {
                let player = &mut *player;
                self.controller.seek_relative(player, seconds)?;
            }
            VideoMessage::SetVolume(volume) => {
                let player = &mut *player;
                self.controller.set_volume(player, volume)?;
            }
            VideoMessage::AdjustVolume(delta) => {
                let player = &mut *player;
                self.controller.adjust_volume(player, delta)?;
            }
            VideoMessage::ToggleMute => {
                let player = &mut *player;
                self.controller.toggle_mute(player)?;
            }
            VideoMessage::SetSpeed(rate) => {
                let player = &mut *player;
                self.controller.set_speed(player, rate)?;
            }
            VideoMessage::SpeedStep(faster) => {
                let player = &mut *player;
                self.controller.step_speed(player, faster)?;
            }
        }
        Ok(())
    }

    /// The subscription that drives ticks and optional keyboard shortcuts.
    /// Map it into the application message type and include it in the app's
    /// subscription batch.
    pub fn subscription(&self) -> Subscription<VideoMessage> {
        let mut subscriptions = Vec::new();
        let waiting = self.player.is_none()
            && self.controller.error().is_none()
            && (self.source.is_some() || self.source_provider.is_some() || self.provider_pending);
        let active = self.controller.error().is_none()
            && (self.provider_pending
                || match &self.player {
                    Some(player) => self.controller.needs_tick(player),
                    None => waiting,
                });
        if active || self.tools.export.is_some() {
            subscriptions.push(window::frames().map(|_| VideoMessage::Tick));
        }
        if self.controls.shortcuts && self.controller.error().is_none() {
            let shortcuts = self.controls.shortcuts;
            let keymap = self.controls.keymap.clone();
            subscriptions.push(
                keyboard_subscription::listen()
                    .with((shortcuts, keymap))
                    .filter_map(shortcut_filter),
            );
        }
        Subscription::batch(subscriptions)
    }

    /// Render the video and the configured control overlay. The returned
    /// element is generic over the iced renderer, so custom compositors work.
    pub fn view<R>(
        &self,
        width: Length,
        height: Length,
    ) -> Element<'_, VideoMessage, iced_widget::Theme, R>
    where
        R: iced_widget::core::Renderer
            + iced_widget::core::text::Renderer
            + iced_widget::core::svg::Renderer
            + iced_widget::renderer::wgpu::primitive::Renderer
            + 'static,
    {
        let pal = self.palette;
        let overlay = self.overlay;
        let localizer = self.localizer.clone();
        let video: Element<'_, VideoMessage, iced_widget::Theme, R> =
            self.widget.view(width, height).into();
        let error = self.controller.error().cloned();
        let has_player = self.player.is_some();
        let mut base = if has_player && error.is_none() {
            let area = mouse_area(video).on_press(VideoMessage::PlayPause);
            let area = if self.controls.fullscreen {
                area.on_double_click(VideoMessage::ToggleFullscreen)
            } else {
                area
            };
            iced_widget::stack![area].width(width).height(height)
        } else {
            iced_widget::stack![video].width(width).height(height)
        };

        if let Some(cue) = self.player.as_ref().and_then(Session::subtitle_text) {
            let caption = container(
                text(cue)
                    .size(22)
                    .color(Color::WHITE)
                    .align_x(alignment::Horizontal::Center),
            )
            .padding(4)
            .style(|_| container::Style::default().background(Color::from_rgba(0., 0., 0., 0.7)));
            base = base.push(
                container(caption)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(alignment::Horizontal::Center)
                    .align_y(alignment::Vertical::Bottom)
                    .padding(iced_runtime::core::Padding::default().bottom(80)),
            );
        }

        if let Some(error) = error {
            let mut content: Column<'_, VideoMessage, iced_widget::Theme, R> = Column::new()
                .spacing(8)
                .align_x(alignment::Horizontal::Center);
            content = content
                .push(
                    text(localizer.text("error_title"))
                        .size(20)
                        .color(color(overlay.text)),
                )
                .push(text(error.to_string()).size(13).color(color(overlay.dim)));
            if self.source.is_some() || self.source_provider.is_some() {
                content = content.push(
                    button(
                        text(localizer.text("retry"))
                            .size(14)
                            .color(color(pal.on_accent)),
                    )
                    .padding([7, 12])
                    .style(move |theme, status| primary_button_style(theme, status, pal))
                    .on_press(VideoMessage::Retry),
                );
            }
            let content: Element<'_, VideoMessage, iced_widget::Theme, R> = content.into();
            base = base.push(
                container(content)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(alignment::Horizontal::Center)
                    .align_y(alignment::Vertical::Center)
                    .style(move |_| container::Style::default().background(color(pal.video))),
            );
        } else if self.provider_pending {
            base = base.push(centered_text(&localizer.text("refreshing_source"), overlay));
        } else if let Some(state) = self.state() {
            let info = self.player.as_ref().map(Session::playback_info);
            if info.is_some_and(|info| info.delivered_video_frames == 0) {
                let message = if state.status == PlaybackStatusKind::Buffering {
                    localizer.text(match self.worker_stage() {
                        Some(WorkerStage::Probing) => "opening",
                        Some(WorkerStage::Preparing) => "preparing",
                        Some(WorkerStage::Reconnecting) => "reconnecting",
                        _ => "buffering",
                    })
                } else {
                    localizer.text("opening")
                };
                base = base.push(centered_text(&message, overlay));
            } else if state.finished {
                let content: Element<'_, VideoMessage, iced_widget::Theme, R> =
                    iced_widget::column![
                        button(
                            text(localizer.text("replay"))
                                .size(14)
                                .color(color(pal.on_accent))
                        )
                        .padding([7, 12])
                        .style(move |theme, status| primary_button_style(theme, status, pal))
                        .on_press(VideoMessage::PlayPause)
                    ]
                    .align_x(alignment::Horizontal::Center)
                    .into();
                base = base.push(
                    container(content)
                        .width(Length::Fill)
                        .height(Length::Fill)
                        .align_x(alignment::Horizontal::Center)
                        .align_y(alignment::Vertical::Center),
                );
            } else if state.status == PlaybackStatusKind::Buffering {
                base = base.push(centered_text(
                    &localizer.text(match self.worker_stage() {
                        Some(WorkerStage::Probing) => "opening",
                        Some(WorkerStage::Preparing) => "preparing",
                        Some(WorkerStage::Reconnecting) => "reconnecting",
                        _ => "buffering",
                    }),
                    overlay,
                ));
            }
            if self.show_stats && self.controls.stats {
                base = base.push(self.stats_overlay(overlay, &localizer));
            }
        } else if error.is_none() {
            base = base.push(centered_text(&localizer.text("opening"), overlay));
        }

        if self.controls.enabled && self.player.is_some() && self.controller.error().is_none() {
            if (self.controls.tracks || self.controls.tools)
                && self.show_tracks
                && let Some(player) = &self.player
            {
                let mut column = Column::new().spacing(3);
                if let Some(error) = self.controller.track_error() {
                    column = column.push(
                        text(format!("{} · {error}", localizer.text("track_error")))
                            .size(13)
                            .color(color(overlay.text)),
                    );
                }
                if self.controls.tools {
                    if !self.tools.message.is_empty() {
                        column = column.push(
                            text(self.tools.message.clone())
                                .size(13)
                                .color(color(overlay.text)),
                        );
                    }
                    for (action, label) in self.tool_entries() {
                        column = column.push(
                            button(text(label).size(14).color(color(overlay.text)))
                                .width(Length::Fill)
                                .padding([6, 10])
                                .style(move |theme, status| {
                                    overlay_button_style(theme, status, overlay)
                                })
                                .on_press(VideoMessage::Media(action)),
                        );
                    }
                }
                if self.controls.tracks {
                    for entry in config::tracks::menu(
                        &player.video_info().tracks,
                        player.active_tracks(),
                        &localizer,
                    ) {
                        let label =
                            text(entry.to_string())
                                .size(14)
                                .color(color(if entry.active {
                                    pal.accent
                                } else {
                                    overlay.text
                                }));
                        column = column.push(
                            button(label)
                                .width(Length::Fill)
                                .padding([6, 10])
                                .style(move |theme, status| {
                                    overlay_button_style(theme, status, overlay)
                                })
                                .on_press(VideoMessage::SelectTrack(entry.track)),
                        );
                    }
                }
                let panel = container(iced_widget::scrollable(column))
                    .padding(6)
                    .max_width(380)
                    .max_height(300)
                    .style(move |_| {
                        container::Style::default()
                            .background(Color::from_rgba(0.05, 0.05, 0.06, 0.96))
                    });
                let position = match self.controls.position {
                    ControlPosition::Bottom => alignment::Vertical::Bottom,
                    ControlPosition::Top => alignment::Vertical::Top,
                };
                base = base.push(
                    container(panel)
                        .width(Length::Fill)
                        .height(Length::Fill)
                        .align_x(alignment::Horizontal::Right)
                        .align_y(position)
                        .padding([62. * self.controls.scale, 8.]),
                );
            }
            let controls = self.controls.clone();
            let compact_width = controls.compact_width;
            let controls_layer: Element<'_, VideoMessage, iced_widget::Theme, R> =
                iced_widget::responsive(move |size| {
                    let compact = size.width < compact_width;
                    let scale = self.controls.scale;
                    let bar = container(self.controls_bar(pal, overlay, &localizer, compact))
                        .padding([4.0 * scale, 6.0 * scale])
                        .width(Length::Fill)
                        .style(move |_| {
                            container::Style::default().background(Color::from_rgba8(
                                overlay.bar.r,
                                overlay.bar.g,
                                overlay.bar.b,
                                overlay.bar_alpha as f32 / 255.0,
                            ))
                        });
                    let layer = container(bar).width(Length::Fill).height(Length::Fill);
                    match controls.position {
                        ControlPosition::Bottom => {
                            layer.align_y(alignment::Vertical::Bottom).into()
                        }
                        ControlPosition::Top => layer.align_y(alignment::Vertical::Top).into(),
                    }
                })
                .into();

            if controls.auto_hide && !self.show_tracks {
                return hover(base, controls_layer);
            }
            return iced_widget::stack![base, controls_layer]
                .width(width)
                .height(height)
                .into();
        }

        base.into()
    }

    fn controls_bar<R>(
        &self,
        pal: Palette,
        overlay: OverlayColors,
        localizer: &Localizer,
        compact: bool,
    ) -> Element<'_, VideoMessage, iced_widget::Theme, R>
    where
        R: iced_widget::core::Renderer
            + iced_widget::core::text::Renderer
            + iced_widget::core::svg::Renderer
            + 'static,
    {
        let Some(player) = &self.player else {
            return space::horizontal().into();
        };
        let scale = self.controls.scale;
        let state = self.controller.state(player);
        let duration = state.duration;
        let position = self
            .controller
            .scrub()
            .map(|seconds| Duration::from_secs_f32(seconds.max(0.0)))
            .unwrap_or(state.position);
        let position = duration.map_or(position, |end| position.min(end));
        let show_seek = self.controls.seek && duration.is_some_and(|end| !end.is_zero());
        let time_in_bottom = self.controls.time && !show_seek;

        let mut rows: Column<'_, VideoMessage, iced_widget::Theme, R> =
            Column::new().spacing(4.0 * scale).width(Length::Fill);

        if show_seek {
            let duration = duration.expect("seek row needs a duration");
            let end = duration.as_secs_f32().max(f32::EPSILON);
            let current = position.as_secs_f32().min(end);
            let mut seek_row: Row<'_, VideoMessage, iced_widget::Theme, R> = Row::new()
                .spacing(8.0 * scale)
                .align_y(alignment::Vertical::Center)
                .width(Length::Fill);
            let mut timeline: Column<'_, VideoMessage, iced_widget::Theme, R> =
                Column::new().spacing(0).width(Length::Fill);
            timeline = timeline.push(
                slider(0.0..=end, current, VideoMessage::PreviewSeek)
                    .width(Length::Fill)
                    .height(14.0 * scale)
                    .style(move |theme, status| overlay_slider_style(theme, status, pal, overlay))
                    .on_release(VideoMessage::SeekCommit),
            );
            let buffered_end = state
                .position
                .saturating_add(state.video_buffered)
                .min(duration);
            let buffered = (buffered_end.as_secs_f32() / end).clamp(0.0, 1.0);
            if buffered > 0.0 {
                timeline = timeline.push(
                    progress_bar(0.0..=1.0, buffered)
                        .length(Length::Fill)
                        .girth(Length::Fixed(2.0 * scale))
                        .style(move |_| progress_bar::Style {
                            background: color(overlay.hover).into(),
                            bar: color(overlay.text).into(),
                            border: border::rounded(1),
                        }),
                );
            }
            seek_row = seek_row.push(timeline);
            if self.controls.time {
                seek_row = seek_row.push(
                    text(format!(
                        "{} / {}",
                        format_time(position),
                        format_time(duration)
                    ))
                    .size(12.0 * scale)
                    .color(color(overlay.text)),
                );
            }
            rows = rows.push(seek_row);
        }

        let mut bar: Row<'_, VideoMessage, iced_widget::Theme, R> = Row::new()
            .spacing(4.0 * scale)
            .align_y(alignment::Vertical::Center)
            .width(Length::Fill);

        if self.controls.play_pause {
            let (icon, label) = if state.finished {
                (Icon::Play, localizer.text("replay"))
            } else if player.is_playing() {
                (Icon::Pause, localizer.text("pause"))
            } else {
                (Icon::Play, localizer.text("play"))
            };
            bar = bar.push(overlay_control(
                icon,
                &label,
                Some(VideoMessage::PlayPause),
                overlay,
                scale,
            ));
        }
        if self.controls.restart && !compact {
            bar = bar.push(overlay_control(
                Icon::RefreshCw,
                &localizer.text("restart"),
                Some(VideoMessage::Restart),
                overlay,
                scale,
            ));
        }
        if self.controls.volume {
            let muted = self.muted() || player.volume() <= 0.0;
            let (icon, label) = if muted {
                (Icon::VolumeX, localizer.text("unmute"))
            } else {
                (Icon::Volume2, localizer.text("mute"))
            };
            let mut group: Row<'_, VideoMessage, iced_widget::Theme, R> =
                Row::new().spacing(4).align_y(alignment::Vertical::Center);
            group = group.push(overlay_control(
                icon,
                &label,
                Some(VideoMessage::ToggleMute),
                overlay,
                scale,
            ));
            if !compact && matches!(self.controls.volume_style, VolumeStyle::Inline) {
                let value = if self.muted() {
                    0.0
                } else {
                    player.volume().clamp(0.0, 1.0)
                };
                group = group.push(
                    slider(0.0..=1.0, value, VideoMessage::SetVolume)
                        .width(84.0 * scale)
                        .height(14.0 * scale)
                        .style(move |theme, status| {
                            overlay_slider_style(theme, status, pal, overlay)
                        }),
                );
            } else if matches!(self.controls.volume_style, VolumeStyle::Popup) && self.volume_popup
            {
                let value = if self.muted() {
                    0.0
                } else {
                    player.volume().clamp(0.0, 1.0)
                };
                group = group.push(
                    slider(0.0..=1.0, value, VideoMessage::SetVolume)
                        .width(96.0 * scale)
                        .height(14.0 * scale)
                        .style(move |theme, status| {
                            overlay_slider_style(theme, status, pal, overlay)
                        }),
                );
            }
            if matches!(self.controls.volume_style, VolumeStyle::Popup) && !compact {
                let element: Element<'_, VideoMessage, iced_widget::Theme, R> = group.into();
                bar = bar.push(
                    mouse_area(element)
                        .on_enter(VideoMessage::VolumePopup(true))
                        .on_exit(VideoMessage::VolumePopup(false)),
                );
            } else {
                bar = bar.push(group);
            }
        }
        if time_in_bottom {
            let text_value = match duration {
                Some(duration) => {
                    format!("{} / {}", format_time(position), format_time(duration))
                }
                None => format_time(position),
            };
            bar = bar.push(
                text(text_value)
                    .size(12.0 * scale)
                    .color(color(overlay.text)),
            );
        }
        for control in &self.custom_controls {
            bar = bar.push(overlay_control(
                control.icon,
                &control.label,
                Some(VideoMessage::Custom(control.command)),
                overlay,
                scale,
            ));
        }
        for control in &self.custom_actions {
            bar = bar.push(overlay_control(
                control.icon,
                &control.label,
                Some(VideoMessage::Action(control.action.clone())),
                overlay,
                scale,
            ));
        }
        if !compact {
            bar = bar.push(space::horizontal().width(Length::Fill));
        }
        if self.controls.picture_in_picture {
            bar = bar.push(overlay_control(
                Icon::PictureInPicture2,
                &localizer.text("picture_in_picture"),
                Some(VideoMessage::Action(PlayerAction::TogglePictureInPicture)),
                overlay,
                scale,
            ));
        }
        if self.controls.fullscreen {
            let (icon, label) = if self.fullscreen {
                (Icon::Minimize, localizer.text("exit_fullscreen"))
            } else {
                (Icon::Maximize, localizer.text("fullscreen"))
            };
            bar = bar.push(overlay_control(
                icon,
                &label,
                Some(VideoMessage::ToggleFullscreen),
                overlay,
                scale,
            ));
        }
        if self.controls.stats {
            bar = bar.push(overlay_control(
                Icon::BarChart3,
                &localizer.text("stats"),
                Some(VideoMessage::ToggleStats),
                overlay,
                scale,
            ));
        }
        if self.controls.tools
            || self.controls.tracks
                && config::tracks::available(&player.video_info().tracks, player.active_tracks())
        {
            bar = bar.push(
                button(
                    text(localizer.text(if self.controls.tools {
                        "more"
                    } else {
                        "tracks"
                    }))
                    .size(13. * scale)
                    .color(color(overlay.text)),
                )
                .padding([5. * scale, 8. * scale])
                .style(move |theme, status| overlay_button_style(theme, status, overlay))
                .on_press(VideoMessage::ToggleTracks),
            );
        }
        if self.controls.speed {
            let selected = Speed(player.speed());
            let overlay_style = overlay;
            bar = bar.push(
                pick_list(&SPEED_OPTIONS[..], Some(selected), |speed: Speed| {
                    VideoMessage::SetSpeed(speed.value())
                })
                .text_size(13.0 * scale)
                .width(Length::Fixed(if compact { 68.0 } else { 80.0 } * scale))
                .style(move |theme, status| overlay_pick_list_style(theme, status, overlay_style)),
            );
        }
        if self.controls.status && !compact {
            bar = bar.push(
                text(localizer.status_text(state.status))
                    .size(12.0 * scale)
                    .color(color(overlay.dim)),
            );
        }
        if compact {
            rows = rows.push(bar.wrap());
        } else {
            rows = rows.push(bar);
        }
        container(rows)
            .width(Length::Fill)
            .padding([2.0 * scale, 0.0])
            .into()
    }

    fn stats_overlay<'a, R>(
        &self,
        overlay: OverlayColors,
        localizer: &Localizer,
    ) -> Element<'a, VideoMessage, iced_widget::Theme, R>
    where
        R: iced_widget::core::Renderer + iced_widget::core::text::Renderer + 'static,
    {
        let Some(player) = &self.player else {
            return space::horizontal().into();
        };
        let scale = self.controls.scale;
        let state = self.controller.state(player);
        let info = player.playback_info();
        let video = player.video_info().clone();
        let mut lines = vec![format!(
            "{}  {}",
            localizer.text("stats"),
            localizer.status_text(state.status)
        )];
        let total = state
            .duration
            .map_or_else(|| "--:--".to_owned(), format_time);
        lines.push(format!("{} / {total}", format_time(state.position)));
        let mut codec = video.codec.clone();
        if let Some(profile) = &video.profile {
            codec.push_str(&format!(" ({profile})"));
        }
        if let Some((width, height)) = video.dimensions {
            codec.push_str(&format!("  {width}×{height}"));
        }
        lines.push(codec);
        lines.push(format!(
            "buffer video {} ms{}",
            state.video_buffered.as_millis(),
            state
                .audio_buffered
                .map(|buffer| format!(" / audio {} ms", buffer.as_millis()))
                .unwrap_or_default()
        ));
        lines.push(format!(
            "bitrate {:.0} kb/s  fps {:.1}  queued {}  delivered {}",
            info.input.video_bytes_per_second as f64 / 1024.0,
            state.fps,
            info.queued_video_frames,
            state.delivered_video_frames
        ));
        if let Some(frame) = info.last_decoded_frame {
            lines.push(format!("decode {:?}", frame.path));
        }
        if let Some(provider) = self.stats_provider.as_ref() {
            lines.extend(provider(&state, &info, &video));
        }
        let mut column: Column<'a, VideoMessage, iced_widget::Theme, R> =
            Column::new().spacing(2.0 * scale);
        for line in lines {
            column = column.push(text(line).size(11.0 * scale).color(color(overlay.text)));
        }
        container(
            container(column)
                .padding([6.0 * scale, 8.0 * scale])
                .style(move |_| overlay_tooltip_style(overlay)),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(alignment::Horizontal::Left)
        .align_y(alignment::Vertical::Top)
        .padding(8.0 * scale)
        .into()
    }

    fn try_open(&mut self) -> Result<(), Error> {
        if self.player.is_some() || self.controller.error().is_some() {
            return Ok(());
        }
        let device = self
            .source
            .as_ref()
            .and_then(|source| source.device.clone())
            .or_else(|| {
                self.widget
                    .gpu()
                    .map(|(device, queue)| (device.clone(), queue.clone()))
            });
        let Some((device, queue)) = device else {
            // Keep the request until the first render exposes the device.
            return Ok(());
        };
        if self.source_provider.is_some() {
            if !self.provider_pending {
                self.provider_reason = if self.provider_initialized {
                    SourceResolveReason::Retry
                } else {
                    SourceResolveReason::Initial
                };
                self.provider_pending = true;
                self.controller
                    .push_event(PlaybackEvent::SourceRefreshStarted);
            }
            return self.poll_provider(&device, &queue);
        }
        let Some(source) = self.source.clone() else {
            return Ok(());
        };
        match Session::open(&source.request, &device, &queue, self.background) {
            Ok(mut player) => {
                let events = self.controller.take_events();
                let mut controller = PlaybackController::new();
                if let Err(error) = controller.apply_initial(&mut player, &self.initial) {
                    self.controller.fail(HookError::from(&error));
                    return Err(error);
                }
                for event in events {
                    controller.push_event(event);
                }
                self.controller = controller;
                self.player = Some(player);
                self.provider_initialized = true;
                Ok(())
            }
            Err(error) => {
                self.controller.fail(HookError::from(&error));
                Err(error)
            }
        }
    }

    fn pump(&mut self) -> Result<(), Error> {
        if self.controller.error().is_some() {
            return Ok(());
        }
        let Some(player) = &mut self.player else {
            return Ok(());
        };
        if let Err(error) = self.widget.update_session(player) {
            self.controller.fail(HookError::from(&error));
            return Err(error);
        }
        if let Some((track, result)) = player.track_result() {
            self.controller.record_track_change(track, &result);
        }
        if player.is_finished() {
            player.pause();
        }
        let status = PlaybackStatusKind::from(player.status());
        let finished = player.is_finished();
        let delivered = player.playback_info().delivered_video_frames;
        self.controller.sync_events(status, finished, delivered);
        self.advance_playlist()?;
        Ok(())
    }
}

/// Toggle an iced window between windowed and fullscreen. Use this task when
/// handling [`VideoMessage::ToggleFullscreen`] from the built-in controls.
pub fn toggle_fullscreen<Message>(window_id: iced_runtime::core::window::Id) -> Task<Message>
where
    Message: 'static + Send + Sync,
{
    window::mode(window_id).then(move |mode| match mode {
        Mode::Fullscreen => window::set_mode(window_id, Mode::Windowed),
        _ => window::set_mode(window_id, Mode::Fullscreen),
    })
}

fn centered_text<'a, R>(
    message: &str,
    overlay: OverlayColors,
) -> Element<'a, VideoMessage, iced_widget::Theme, R>
where
    R: iced_widget::core::Renderer + iced_widget::core::text::Renderer + 'static,
{
    container(text(message.to_owned()).size(15).color(color(overlay.text)))
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(alignment::Horizontal::Center)
        .align_y(alignment::Vertical::Center)
        .into()
}

fn iced_key_code(key: &Key) -> Option<KeyCode> {
    match key.as_ref() {
        Key::Named(Named::Space) => Some(KeyCode::Space),
        Key::Named(Named::ArrowLeft) => Some(KeyCode::ArrowLeft),
        Key::Named(Named::ArrowRight) => Some(KeyCode::ArrowRight),
        Key::Named(Named::ArrowUp) => Some(KeyCode::ArrowUp),
        Key::Named(Named::ArrowDown) => Some(KeyCode::ArrowDown),
        Key::Named(Named::Home) => Some(KeyCode::Home),
        Key::Character("[") => Some(KeyCode::OpenBracket),
        Key::Character("]") => Some(KeyCode::CloseBracket),
        Key::Character("0") => Some(KeyCode::Digit0),
        Key::Character(text) => {
            let mut chars = text.chars();
            let character = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            Some(KeyCode::Character(character.to_ascii_lowercase()))
        }
        _ => None,
    }
}

fn shortcut_filter(
    ((shortcuts, keymap), event): ((bool, Keymap), KeyEvent),
) -> Option<VideoMessage> {
    shortcut_message(event, shortcuts, &keymap)
}

fn shortcut_message(event: KeyEvent, shortcuts: bool, keymap: &Keymap) -> Option<VideoMessage> {
    if !shortcuts {
        return None;
    }
    let KeyEvent::KeyPressed {
        key,
        modifiers,
        repeat,
        ..
    } = event
    else {
        return None;
    };
    let code = iced_key_code(&key)?;
    let action = keymap.action(code, modifiers.shift(), repeat)?;
    Some(match action {
        ShortcutAction::TogglePlay => VideoMessage::PlayPause,
        ShortcutAction::SeekRelative(seconds) => VideoMessage::SeekRelative(seconds),
        ShortcutAction::AdjustVolume(delta) => VideoMessage::AdjustVolume(delta),
        ShortcutAction::SpeedStep(faster) => VideoMessage::SpeedStep(faster),
        ShortcutAction::SetSpeed(rate) => VideoMessage::SetSpeed(rate),
        ShortcutAction::Restart => VideoMessage::Restart,
        ShortcutAction::ToggleFullscreen => VideoMessage::ToggleFullscreen,
    })
}

fn overlay_control<'a, R>(
    icon: Icon,
    label: &str,
    message: Option<VideoMessage>,
    overlay: OverlayColors,
    scale: f32,
) -> Element<'a, VideoMessage, iced_widget::Theme, R>
where
    R: iced_widget::core::Renderer
        + iced_widget::core::text::Renderer
        + iced_widget::core::svg::Renderer
        + 'static,
{
    let label = label.to_owned();
    tooltip(
        button(icon.view((18.0 * scale).round() as u32, color(overlay.text)))
            .padding(6.0 * scale)
            .style(move |theme, status| overlay_button_style(theme, status, overlay))
            .on_press_maybe(message),
        container(text(label).size(12.0 * scale))
            .padding([5.0 * scale, 8.0 * scale])
            .style(move |_| overlay_tooltip_style(overlay)),
        tooltip::Position::Top,
    )
    .gap(6)
    .into()
}

fn primary_button_style(
    _theme: &iced_widget::Theme,
    status: button::Status,
    pal: Palette,
) -> button::Style {
    let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: Some(
            if hovered {
                color(pal.accent_hover)
            } else {
                color(pal.accent)
            }
            .into(),
        ),
        text_color: color(pal.on_accent),
        border: border::rounded(7),
        ..Default::default()
    }
}

fn overlay_button_style(
    _theme: &iced_widget::Theme,
    status: button::Status,
    overlay: OverlayColors,
) -> button::Style {
    let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: hovered.then(|| color(overlay.hover).into()),
        text_color: color(overlay.text),
        border: border::rounded(6),
        ..Default::default()
    }
}

fn overlay_tooltip_style(overlay: OverlayColors) -> container::Style {
    container::Style::default()
        .background(color(overlay.bg))
        .border(border::Border {
            color: color(overlay.line),
            width: 1.0,
            radius: 6.0.into(),
        })
        .color(color(overlay.text))
}

fn overlay_slider_style(
    _theme: &iced_widget::Theme,
    status: slider::Status,
    pal: Palette,
    overlay: OverlayColors,
) -> slider::Style {
    let accent = match status {
        slider::Status::Active => pal.accent,
        slider::Status::Hovered | slider::Status::Dragged => overlay.text,
    };
    slider::Style {
        rail: slider::Rail {
            backgrounds: (color(overlay.hover).into(), color(accent).into()),
            width: 3.0,
            border: border::rounded(2),
        },
        handle: slider::Handle {
            shape: slider::HandleShape::Circle { radius: 5.0 },
            background: color(overlay.text).into(),
            border_width: 0.0,
            border_color: Color::TRANSPARENT,
        },
    }
}

fn overlay_pick_list_style(
    _theme: &iced_widget::Theme,
    status: pick_list::Status,
    overlay: OverlayColors,
) -> pick_list::Style {
    let hovered = !matches!(status, pick_list::Status::Active);
    pick_list::Style {
        text_color: color(overlay.text),
        placeholder_color: color(overlay.dim),
        handle_color: color(overlay.text),
        background: (if hovered {
            color(overlay.hover)
        } else {
            color(overlay.bar)
        })
        .into(),
        border: border::rounded(6),
    }
}

fn color(rgb: config::Rgb) -> Color {
    Color::from_rgb8(rgb.r, rgb.g, rgb.b)
}
