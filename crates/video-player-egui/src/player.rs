use std::{path::PathBuf, time::Duration};
#[path = "../../../shared/gui/tools.rs"]
mod tools;
pub use tools::MediaAction;

use video_player_wgpu_30::{
    Error, HookError, InputOptions, PlaybackInfo, Player, PlayerOptions, PlayerRequest, Session,
    SourceProvider, SourceResolveReason, SourceState, VideoStreamInfo, WorkerStage,
};

use unic_langid::LanguageIdentifier;

use crate::{icons::IconCache, widget::VideoWidget};
use video_player_ui::{
    self as config, ControlPosition, Controls, Icon, InitialState, KeyChord, KeyCode, Localizer,
    MAX_SPEED, MIN_SPEED, OverlayColors, Palette, PlaybackBackend, PlaybackEvent, PlaybackState,
    PlaybackStatusKind, PlayerAction, PlayerTheme, PreviewProvider, SEEK_STEP, SPEED_STEP,
    ShortcutAction, ShortcutBinding, Speed, TouchAction, TouchFeedback, TouchGestureRecognizer,
    TouchPhase, VolumeStyle, chapter_at, control::PlaybackController, format_time,
};

type ExtraControls = Box<dyn FnMut(&mut egui::Ui, &mut Player)>;
type ExtraControlsWithState = Box<dyn FnMut(&mut egui::Ui, PlaybackState, &mut Player)>;
type ActionHook = Box<dyn FnMut(&egui::Context, PlayerAction) -> bool>;
type ErrorUiHook = Box<dyn FnMut(&mut egui::Ui, &HookError, &mut ErrorUiContext) -> bool>;
type StatsProvider = Box<dyn Fn(&PlaybackState, &PlaybackInfo, &VideoStreamInfo) -> Vec<String>>;
type EventHook = Box<dyn FnMut(&PlaybackEvent)>;

/// Context passed to a custom error overlay hook.
pub struct ErrorUiContext {
    localizer: Localizer,
    retry: bool,
    refresh: bool,
}

impl ErrorUiContext {
    fn new(localizer: Localizer) -> Self {
        Self {
            localizer,
            retry: false,
            refresh: false,
        }
    }

    /// Draw the localized retry button and remember the request if clicked.
    pub fn retry_button(&mut self, ui: &mut egui::Ui) -> bool {
        let clicked = ui
            .button(
                egui::RichText::new(self.localizer.text("retry"))
                    .size(14.0)
                    .color(egui::Color32::WHITE),
            )
            .clicked();
        if clicked {
            self.retry = true;
        }
        clicked
    }

    /// Request a retry after the custom error UI returns.
    pub fn request_retry(&mut self) {
        self.retry = true;
    }

    /// Ask the source provider for a fresh playback request.
    pub fn refresh_source(&mut self) {
        self.refresh = true;
    }

    fn retry_requested(&self) -> bool {
        self.retry
    }

    fn refresh_requested(&self) -> bool {
        self.refresh
    }
}

#[derive(Clone)]
struct SourceConfig {
    request: PlayerRequest,
    device: wgpu::Device,
    queue: wgpu::Queue,
}

/// Builder for [`VideoPlayer`]. Configure the player source (or an already
/// opened [`Player`]), the initial playback state, the optional control bar,
/// palette before calling [`build`](Self::build).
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
    extra_controls: Option<ExtraControls>,
    extra_controls_with_state: Option<ExtraControlsWithState>,
    retry_source: Option<PlayerRequest>,
    source_provider: Option<Box<dyn SourceProvider>>,
    action_hook: Option<ActionHook>,
    error_ui: Option<ErrorUiHook>,
    stats_provider: Option<StatsProvider>,
    on_event: Option<EventHook>,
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
            extra_controls: None,
            extra_controls_with_state: None,
            retry_source: None,
            source_provider: None,
            action_hook: None,
            error_ui: None,
            stats_provider: None,
            on_event: None,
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

    /// Use an already opened player.
    pub fn player(mut self, player: Player) -> Self {
        self.player = Some(player);
        self
    }

    /// Open this media path or URL on the configured device when built.
    pub fn source(mut self, source: impl Into<PathBuf>) -> Self {
        self.source = Some(source.into());
        self
    }

    /// Use a configurable provider for initial opening and retry/refresh.
    pub fn source_provider(mut self, provider: impl SourceProvider + 'static) -> Self {
        self.source_provider = Some(Box::new(provider));
        self
    }

    /// FFmpeg input options used together with [`source`](Self::source).
    pub fn media(mut self, media: InputOptions) -> Self {
        self.media = media;
        self
    }

    /// Decoder and audio options used together with [`source`](Self::source).
    pub fn options(mut self, options: PlayerOptions) -> Self {
        self.options = options;
        self
    }

    /// Filter automatic decoder candidates when opening a source.
    pub fn selection(mut self, selection: crate::SelectionOptions) -> Self {
        self.selection = selection;
        self
    }

    /// The wgpu device and queue used to open [`source`](Self::source) or a
    /// [`source_provider`](Self::source_provider). It must be the same device
    /// as the egui-wgpu renderer.
    pub fn device(mut self, device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        self.device = Some((device.clone(), queue.clone()));
        self
    }

    /// Set startup playback, volume, speed and seek preferences.
    pub fn initial_state(mut self, state: InitialState) -> Self {
        self.initial = state;
        self
    }

    /// Shorthand for [`InitialState::with_playing`].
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

    /// Override the palette derived from [`theme`](Self::theme).
    pub fn palette(mut self, palette: Palette) -> Self {
        self.palette = Some(palette);
        self
    }

    /// Override the colors used by the control overlay.
    pub fn overlay(mut self, overlay: OverlayColors) -> Self {
        self.overlay = overlay;
        self
    }

    /// Use the given language for built-in UI text instead of the system language.
    pub fn language(mut self, language: LanguageIdentifier) -> Self {
        self.language = Some(language);
        self
    }

    /// Remember a static source for [`retry`](VideoPlayer::retry) /
    /// [`set_source`](VideoPlayer::set_source) when building around an
    /// already opened player.
    pub fn retry_source(mut self, request: PlayerRequest) -> Self {
        self.retry_source = Some(request);
        self
    }

    /// Add application-specific controls to the control bar.
    pub fn extra_controls(
        mut self,
        controls: impl FnMut(&mut egui::Ui, &mut Player) + 'static,
    ) -> Self {
        self.extra_controls = Some(Box::new(controls));
        self
    }

    /// Add application-specific controls that also receive the playback state.
    pub fn extra_controls_with_state(
        mut self,
        controls: impl FnMut(&mut egui::Ui, PlaybackState, &mut Player) + 'static,
    ) -> Self {
        self.extra_controls_with_state = Some(Box::new(controls));
        self
    }

    /// Intercept high-level actions (fullscreen, PiP, custom actions). Return
    /// true if the hook handled the action; false falls back to the built-in
    /// behavior.
    pub fn on_action(
        mut self,
        hook: impl FnMut(&egui::Context, PlayerAction) -> bool + 'static,
    ) -> Self {
        self.action_hook = Some(Box::new(hook));
        self
    }

    /// Replace the default error layer contents. Return true if the hook
    /// rendered the error UI itself.
    pub fn error_ui(
        mut self,
        hook: impl FnMut(&mut egui::Ui, &HookError, &mut ErrorUiContext) -> bool + 'static,
    ) -> Self {
        self.error_ui = Some(Box::new(hook));
        self
    }

    /// Append application-defined lines to the built-in statistics overlay.
    pub fn stats_provider(
        mut self,
        provider: impl Fn(&PlaybackState, &PlaybackInfo, &VideoStreamInfo) -> Vec<String> + 'static,
    ) -> Self {
        self.stats_provider = Some(Box::new(provider));
        self
    }

    /// Receive playback events synchronously in addition to `take_events()`.
    pub fn on_event(mut self, callback: impl FnMut(&PlaybackEvent) + 'static) -> Self {
        self.on_event = Some(Box::new(callback));
        self
    }

    /// Validate the initial settings and create the player component.
    pub fn build(self) -> Result<VideoPlayer, Error> {
        self.initial.validate().map_err(Error::Configuration)?;
        if self.background
            && (self.player.is_some()
                || self.extra_controls.is_some()
                || self.extra_controls_with_state.is_some())
        {
            return Err(Error::Configuration(
                "native players and direct player callbacks require synchronous mode",
            ));
        }
        let Self {
            background,
            player,
            source,
            media,
            options,
            selection,
            device,
            initial,
            controls,
            theme,
            palette,
            overlay,
            language,
            extra_controls,
            extra_controls_with_state,
            retry_source,
            source_provider,
            action_hook,
            error_ui,
            stats_provider,
            on_event,
        } = self;
        let provider_device = device.clone().or_else(|| {
            player
                .as_ref()
                .map(|player| (player.device().clone(), player.queue().clone()))
        });
        let mut source_config = None;
        let mut player = match (player, source) {
            (Some(player), _) => Some(Session::local(player)),
            (None, Some(source)) => {
                let (device, queue) = device.ok_or(Error::Configuration(
                    "opening a source requires a wgpu device and queue",
                ))?;
                let config = SourceConfig {
                    request: PlayerRequest::new(source)
                        .media(media)
                        .options(options)
                        .selection(selection),
                    device,
                    queue,
                };
                let player = open_source(&config, background)?;
                source_config = Some(config);
                Some(player)
            }
            (None, None) => {
                if source_provider.is_some() {
                    if provider_device.is_none() {
                        return Err(Error::Configuration(
                            "a source provider requires a wgpu device and queue",
                        ));
                    }
                    None
                } else {
                    return Err(Error::Configuration(
                        "a player, media source, or source provider is required",
                    ));
                }
            }
        };
        if let Some(player) = &mut player
            && source_config.is_none()
            && let Some(request) = retry_source
        {
            source_config = Some(SourceConfig {
                request,
                device: player.device().clone(),
                queue: player.queue().clone(),
            });
        }
        let mut controller = PlaybackController::new();
        if let Some(player) = &mut player {
            controller.apply_initial(player, &initial)?;
        }
        Ok(VideoPlayer {
            tools: Default::default(),
            background,
            player,
            widget: VideoWidget::default(),
            controller,
            controls,
            theme,
            palette: palette.unwrap_or_else(|| *theme.palette()),
            overlay,
            localizer: Localizer::new(language),
            icons: IconCache::default(),
            show_stats: false,
            show_settings: false,
            rebinding: None,
            preview: None,
            preview_texture: None,
            touch: TouchGestureRecognizer::new(),
            touch_controls_visible: false,
            a11y_status: None,
            extra_controls,
            extra_controls_with_state,
            action_hook,
            error_ui,
            stats_provider,
            on_event,
            source: source_config,
            source_provider,
            provider_device,
            provider_pending: false,
            provider_reason: SourceResolveReason::Initial,
            provider_initialized: false,
            initial,
        })
    }
}

/// A complete egui video player: it owns the [`Player`], pumps decoding,
/// schedules repaints, presents frames and renders the optional control bar.
pub struct VideoPlayer {
    tools: tools::Tools,
    background: bool,
    player: Option<Session>,
    widget: VideoWidget,
    controller: PlaybackController,
    controls: Controls,
    theme: PlayerTheme,
    palette: Palette,
    overlay: OverlayColors,
    localizer: Localizer,
    icons: IconCache,
    show_stats: bool,
    show_settings: bool,
    rebinding: Option<ShortcutBinding>,
    preview: Option<PreviewProvider>,
    preview_texture: Option<(Duration, egui::TextureHandle)>,
    touch: TouchGestureRecognizer,
    touch_controls_visible: bool,
    a11y_status: Option<String>,
    extra_controls: Option<ExtraControls>,
    extra_controls_with_state: Option<ExtraControlsWithState>,
    action_hook: Option<ActionHook>,
    error_ui: Option<ErrorUiHook>,
    stats_provider: Option<StatsProvider>,
    on_event: Option<EventHook>,
    source: Option<SourceConfig>,
    source_provider: Option<Box<dyn SourceProvider>>,
    provider_device: Option<(wgpu::Device, wgpu::Queue)>,
    provider_pending: bool,
    provider_reason: SourceResolveReason,
    provider_initialized: bool,
    initial: InitialState,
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

    /// Access the underlying player for application-specific controls.
    pub fn player_mut(&mut self) -> Option<&mut Player> {
        self.player.as_mut().and_then(Session::player_mut)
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

    /// Borrow the control bar configuration.
    pub fn controls(&self) -> &Controls {
        &self.controls
    }

    /// Edit the control bar and keyboard bindings for subsequent draws.
    pub fn controls_mut(&mut self) -> &mut Controls {
        &mut self.controls
    }

    /// Whether the built-in settings panel is currently open.
    pub fn settings_open(&self) -> bool {
        self.show_settings
    }

    /// Open or close the built-in settings panel.
    pub fn set_settings_open(&mut self, open: bool) {
        self.show_settings = open;
        if !open {
            self.rebinding = None;
        }
    }

    /// Latest accessible status announcement for screen readers or host UIs.
    pub fn accessibility_status(&self) -> Option<&str> {
        self.a11y_status.as_deref()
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

    /// True while a configured source provider is being polled.
    pub fn is_refreshing_source(&self) -> bool {
        self.provider_pending
    }

    /// Drain playback events since the last call.
    pub fn take_events(&mut self) -> Vec<PlaybackEvent> {
        self.controller.take_events()
    }

    /// Borrow the current error, if any, without clearing it.
    pub fn error(&self) -> Option<&HookError> {
        self.controller.error()
    }

    /// Release the registered egui textures. Call this when removing a
    /// long-lived player from a renderer that stays alive.
    pub fn clear(&mut self, renderer: &mut egui_wgpu::Renderer) {
        self.icons.clear();
        self.widget.clear(renderer);
    }

    /// Move the video view to another egui-wgpu renderer (for example when
    /// moving the player to a picture-in-picture window). Frees old texture
    /// registrations and re-registers the current frame in `new`.
    pub fn move_to_renderer(
        &mut self,
        old: &mut egui_wgpu::Renderer,
        new: &mut egui_wgpu::Renderer,
    ) {
        self.icons.clear();
        let device = self.player.as_ref().map(Session::device);
        self.widget.move_to_renderer(device, old, new);
    }

    /// Whether the control bar considers audio muted.
    pub fn muted(&self) -> bool {
        self.controller.muted()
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

    fn flush_events(&mut self) {
        if let Some(callback) = self.on_event.as_mut() {
            self.controller.dispatch_events(callback);
        }
    }

    /// Intercept or dispatch a high-level action. Configured `on_action`
    /// hooks run first; false falls back to built-in behavior.
    pub fn action(&mut self, ctx: &egui::Context, action: PlayerAction) -> bool {
        if let Some(hook) = self.action_hook.as_mut()
            && hook(ctx, action.clone())
        {
            return true;
        }
        match action {
            PlayerAction::TogglePlay => {
                let _ = self.toggle_play();
                true
            }
            PlayerAction::ToggleMute => {
                let _ = self.toggle_mute();
                true
            }
            PlayerAction::Restart => {
                let _ = self.restart();
                true
            }
            PlayerAction::ToggleFullscreen => {
                toggle_fullscreen(ctx);
                true
            }
            PlayerAction::OpenStats => {
                self.show_stats = !self.show_stats;
                true
            }
            PlayerAction::Retry => {
                let _ = self.retry();
                true
            }
            PlayerAction::RefreshSource => {
                let _ = self.refresh_source();
                true
            }
            PlayerAction::TogglePictureInPicture | PlayerAction::Custom(_) => false,
        }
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
        self.flush_events();
        self.poll_provider()
    }

    fn poll_provider(&mut self) -> Result<(), Error> {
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
                self.flush_events();
                if let Err(error) = self.open_provider_request(request) {
                    let hook_error = HookError::from(&error);
                    self.controller
                        .push_event(PlaybackEvent::SourceRefreshFailed(hook_error.clone()));
                    self.controller.fail(hook_error);
                    self.flush_events();
                    return Err(error);
                }
                Ok(())
            }
            SourceState::Failed(message) => {
                self.provider_pending = false;
                self.controller
                    .push_event(PlaybackEvent::SourceRefreshFailed(message.clone()));
                self.controller.fail(message.clone());
                self.flush_events();
                Err(Error::Source(message))
            }
        }
    }

    fn open_provider_request(&mut self, request: PlayerRequest) -> Result<(), Error> {
        let (device, queue) = self
            .provider_device
            .clone()
            .or_else(|| {
                self.source
                    .as_ref()
                    .map(|source| (source.device.clone(), source.queue.clone()))
            })
            .or_else(|| {
                self.player
                    .as_ref()
                    .map(|player| (player.device().clone(), player.queue().clone()))
            })
            .ok_or(Error::Configuration(
                "a source provider requires a wgpu device and queue",
            ))?;
        let mut player = Session::open(&request, &device, &queue, self.background)?;
        let mut controller = PlaybackController::new();
        controller.apply_initial(&mut player, &self.initial)?;
        self.player = Some(player);
        self.controller = controller;
        self.widget.clear_frame();
        self.show_stats = false;
        self.provider_initialized = true;
        Ok(())
    }

    fn retry_static(&mut self) -> Result<(), Error> {
        let Some(source) = self.source.clone() else {
            return Err(Error::Configuration("no media source is configured"));
        };
        let mut player = open_source(&source, self.background)?;
        let mut controller = PlaybackController::new();
        controller.apply_initial(&mut player, &self.initial)?;
        self.player = Some(player);
        self.controller = controller;
        self.widget.clear_frame();
        self.show_stats = false;
        self.preview = None;
        self.preview_texture = None;
        self.touch.reset();
        Ok(())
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

    /// Same as [Self::set_source], with the same name as the iced component.
    pub fn set_source_on_device(
        &mut self,
        request: PlayerRequest,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Result<(), Error> {
        self.set_source(request, device, queue)
    }

    /// Replace the media source. The device and queue must match the
    /// egui-wgpu renderer. Pending provider work is cancelled.
    pub fn set_source(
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
        let source = SourceConfig {
            request,
            device: device.clone(),
            queue: queue.clone(),
        };
        let mut player = open_source(&source, self.background)?;
        let mut controller = PlaybackController::new();
        controller.apply_initial(&mut player, &self.initial)?;
        self.source = Some(source);
        self.player = Some(player);
        self.controller = controller;
        self.widget.clear_frame();
        self.show_stats = false;
        self.preview = None;
        self.preview_texture = None;
        self.touch.reset();
        Ok(())
    }

    /// Pump the decoder and upload a newly delivered frame. Returns whether
    /// more ticks are needed.
    pub fn update(&mut self, renderer: &mut egui_wgpu::Renderer) -> Result<bool, Error> {
        self.tools.poll();
        if self.controller.error().is_some() {
            return Ok(false);
        }
        if self.player.is_none() && self.source_provider.is_some() && !self.provider_pending {
            let reason = if self.provider_initialized {
                SourceResolveReason::Retry
            } else {
                SourceResolveReason::Initial
            };
            self.begin_provider_refresh(reason)?;
        }
        if self.provider_pending {
            self.poll_provider()?;
            if self.player.is_none() {
                return Ok(self.needs_tick());
            }
        }
        let Some(player) = self.player.as_mut() else {
            return Ok(self.needs_tick());
        };
        let device = player.device().clone();
        match player.update() {
            Ok(Some(frame)) => {
                self.widget.set_frame(frame, &device, renderer);
            }
            Ok(None) => {}
            Err(error) => {
                self.controller.fail(HookError::from(&error));
                self.flush_events();
                return Err(error);
            }
        }
        self.widget
            .set_overlay(player.subtitle_frame(), &device, renderer);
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
        self.flush_events();
        Ok(self.needs_tick())
    }

    /// Whether playback needs continuous library-driven repaints.
    pub fn needs_tick(&self) -> bool {
        if self.controller.error().is_some() {
            return false;
        }
        let waiting_provider = self.player.is_none() && self.source_provider.is_some();
        self.tools.export.is_some()
            || self.provider_pending
            || waiting_provider
            || self
                .player
                .as_ref()
                .is_some_and(|player| self.controller.needs_tick(player))
    }

    /// Show the player filling the available UI space. The widget pumps
    /// decoding, schedules repaints while active, and draws the configured
    /// controls over the video.
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        renderer: &mut egui_wgpu::Renderer,
    ) -> Result<egui::Response, Error> {
        let size = ui.available_size();
        self.show(ui, size, renderer)
    }

    /// Show the player in an exact logical size.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        size: egui::Vec2,
        renderer: &mut egui_wgpu::Renderer,
    ) -> Result<egui::Response, Error> {
        crate::fonts::ensure_cjk_font_provider(ui.ctx());
        // Store errors in the controller and render an in-place error overlay.
        let _ = self.update(renderer);
        let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
        let pal = self.palette;
        let overlay = self.overlay;
        let localizer = self.localizer.clone();
        ui.painter().rect_filled(rect, 0.0, color32(pal.video));

        if self.controls.shortcuts || self.rebinding.is_some() || self.show_settings {
            self.handle_shortcuts(ui);
        }
        self.widget.paint(ui, rect);
        if let Some(text) = self.player.as_ref().and_then(Session::subtitle_text) {
            let painter = ui.painter().with_clip_rect(rect);
            let size = (rect.height() * 0.045).clamp(14., 36.);
            let galley = painter.layout(
                text,
                egui::FontId::proportional(size),
                egui::Color32::WHITE,
                rect.width() * 0.9,
            );
            let anchor = rect.center_bottom() - egui::vec2(0., rect.height() * 0.15);
            let area = egui::Align2::CENTER_BOTTOM.anchor_size(anchor, galley.size());
            painter.rect_filled(area.expand(4.), 3., egui::Color32::from_black_alpha(175));
            painter.galley(area.min, galley, egui::Color32::WHITE);
        }

        let mut bar_rect = None;
        if let Some(error) = self.controller.error().cloned() {
            let mut child = centered_child(ui, rect);
            child.add_space((rect.height() * 0.5 - 60.0).max(0.0));
            let mut handled = false;
            let mut ctx = ErrorUiContext::new(localizer.clone());
            if let Some(hook) = self.error_ui.as_mut() {
                handled = hook(&mut child, &error, &mut ctx);
            }
            if !handled {
                child.label(
                    egui::RichText::new(localizer.text("error_title"))
                        .size(18.0)
                        .color(color32(overlay.text)),
                );
                child.label(
                    egui::RichText::new(error.to_string())
                        .size(13.0)
                        .color(color32(overlay.dim)),
                );
                let can_retry = self.source.is_some() || self.source_provider.is_some();
                if can_retry
                    && child
                        .button(
                            egui::RichText::new(localizer.text("retry"))
                                .color(color32(pal.on_accent)),
                        )
                        .clicked()
                {
                    ctx.request_retry();
                }
            }
            if ctx.refresh_requested() {
                let _ = self.refresh_source();
            } else if ctx.retry_requested() {
                let _ = self.retry();
            }
        } else if self.provider_pending {
            let mut child = centered_child(ui, rect);
            child.add_space((rect.height() * 0.5 - 34.0).max(0.0));
            child.add(egui::Spinner::new().size(22.0).color(color32(overlay.text)));
            let refreshing_text = if self.provider_reason == SourceResolveReason::Initial {
                localizer.text("opening")
            } else {
                localizer.text("refreshing_source")
            };
            child.label(
                egui::RichText::new(refreshing_text)
                    .size(13.0)
                    .color(color32(overlay.text)),
            );
        } else if let Some(state) = self.state() {
            if state.delivered_video_frames == 0 {
                let mut child = centered_child(ui, rect);
                child.add_space((rect.height() * 0.5 - 30.0).max(0.0));
                if state.status == PlaybackStatusKind::Buffering {
                    child.add(egui::Spinner::new().size(22.0).color(color32(overlay.text)));
                    child.label(
                        egui::RichText::new(localizer.text(match self.worker_stage() {
                            Some(WorkerStage::Probing) => "opening",
                            Some(WorkerStage::Preparing) => "preparing",
                            Some(WorkerStage::Reconnecting) => "reconnecting",
                            _ => "buffering",
                        }))
                        .size(13.0)
                        .color(color32(overlay.text)),
                    );
                } else {
                    child.label(
                        egui::RichText::new(localizer.text("opening"))
                            .size(14.0)
                            .color(color32(overlay.text)),
                    );
                }
            } else if state.finished {
                let mut child = centered_child(ui, rect);
                child.add_space((rect.height() * 0.5 - 28.0).max(0.0));
                if child
                    .button(
                        egui::RichText::new(localizer.text("replay"))
                            .size(14.0)
                            .color(color32(pal.on_accent)),
                    )
                    .clicked()
                {
                    let _ = self.toggle_play();
                }
            } else if state.status == PlaybackStatusKind::Buffering {
                let mut child = centered_child(ui, rect);
                child.add_space((rect.height() * 0.5 - 34.0).max(0.0));
                child.add(egui::Spinner::new().size(22.0).color(color32(overlay.text)));
                child.label(
                    egui::RichText::new(localizer.text(match self.worker_stage() {
                        Some(WorkerStage::Probing) => "opening",
                        Some(WorkerStage::Preparing) => "preparing",
                        Some(WorkerStage::Reconnecting) => "reconnecting",
                        _ => "buffering",
                    }))
                    .size(13.0)
                    .color(color32(overlay.text)),
                );
            }

            if self.show_stats && self.controls.stats {
                self.stats_overlay(ui, rect);
            }

            let mut settings_rect = None;
            if self.controls.enabled
                && self.player.is_some()
                && rect.width() > 0.0
                && rect.height() > 0.0
            {
                let pointer_down = ui.ctx().input(|input| input.pointer.any_down());
                let pointer_inside = ui
                    .ctx()
                    .pointer_hover_pos()
                    .is_some_and(|position| rect.contains(position));
                let visible = !self.controls.auto_hide
                    || self.show_settings
                    || self.touch_controls_visible
                    || response.hovered()
                    || pointer_inside
                    || pointer_down
                    || self.controller.scrub().is_some();
                let alpha = if self.controls.animate {
                    ui.ctx().animate_bool_with_time(
                        ui.scope_id().with("video-player-controls"),
                        visible,
                        0.15,
                    )
                } else if visible {
                    1.0
                } else {
                    0.0
                };
                if alpha > 0.001 {
                    bar_rect = self.controls_ui(ui, rect, alpha);
                }
                if self.show_settings && self.controls.settings {
                    settings_rect = Some(self.settings_panel(ui, rect, bar_rect));
                }
            }

            if self.controls.touch_gestures && self.player.is_some() {
                self.handle_touch(ui, rect, bar_rect, settings_rect);
                self.paint_touch_feedback(ui, rect);
            }
        } else {
            let mut child = centered_child(ui, rect);
            child.add_space((rect.height() * 0.5 - 30.0).max(0.0));
            child.label(
                egui::RichText::new(localizer.text("opening"))
                    .size(14.0)
                    .color(color32(overlay.text)),
            );
        }

        if self.controller.error().is_none() && !self.provider_pending {
            let click_pos = response.interact_pointer_pos();
            let in_bar = bar_rect
                .zip(click_pos)
                .is_some_and(|(bar, position)| bar.contains(position));
            if response.double_clicked()
                && self.controls.fullscreen
                && !in_bar
                && !self.show_settings
            {
                let handled = self.action(ui.ctx(), PlayerAction::ToggleFullscreen);
                let _ = handled;
            } else if response.clicked() && !in_bar && !self.show_settings {
                let _ = self.toggle_play();
            }
        }

        let preview_updated = self.preview.as_mut().is_some_and(PreviewProvider::poll);
        if preview_updated {
            ui.ctx().request_repaint();
        }

        if self.needs_tick() {
            let delay = if self.player.as_ref().is_some_and(Session::is_seeking) {
                Duration::from_millis(4)
            } else {
                Duration::from_millis(8)
            };
            ui.ctx().request_repaint_after(delay);
        } else if self.controller.scrub().is_some()
            || (self.controls.animate && self.controls.auto_hide)
        {
            ui.ctx().request_repaint_after(Duration::from_millis(16));
        }
        Ok(response)
    }

    fn controls_ui(
        &mut self,
        ui: &mut egui::Ui,
        rect: egui::Rect,
        alpha: f32,
    ) -> Option<egui::Rect> {
        let controls = self.controls.clone();
        let scale = controls.scale;
        let duration = self.player.as_ref().and_then(Session::duration);
        let show_seek = controls.seek && duration.is_some_and(|d| !d.is_zero());
        let compact = rect.width() < controls.compact_width;
        let time_in_bottom = controls.time && !show_seek;
        let has_bottom = controls.tools
            || controls.play_pause
            || (controls.restart && !compact)
            || controls.volume
            || controls.speed
            || (controls.tracks
                && self.player.as_ref().is_some_and(|p| {
                    config::tracks::available(&p.video_info().tracks, p.active_tracks())
                }))
            || (controls.status && !compact)
            || controls.fullscreen
            || controls.picture_in_picture
            || controls.stats
            || controls.settings
            || self.extra_controls.is_some()
            || self.extra_controls_with_state.is_some()
            || time_in_bottom;

        let mut height: f32 = 10.0 * scale;
        if show_seek {
            height += 18.0 * scale;
        }
        if has_bottom {
            height += 30.0 * scale;
        }
        if show_seek && has_bottom {
            height += 4.0 * scale;
        }
        let height = height.min(rect.height());
        if height <= 0.0 {
            return None;
        }
        let bar_rect = match controls.position {
            ControlPosition::Bottom => {
                egui::Rect::from_min_max(egui::pos2(rect.left(), rect.bottom() - height), rect.max)
            }
            ControlPosition::Top => {
                egui::Rect::from_min_max(rect.min, egui::pos2(rect.right(), rect.top() + height))
            }
        };
        let overlay = self.overlay;
        ui.painter().rect_filled(
            bar_rect,
            0.0,
            egui::Color32::from_rgba_unmultiplied(
                overlay.bar.r,
                overlay.bar.g,
                overlay.bar.b,
                ((overlay.bar_alpha as f32) * alpha).round() as u8,
            ),
        );

        let inner = bar_rect.shrink2(egui::vec2(8.0 * scale, 5.0 * scale));
        let mut bar = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(inner)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        let pal = self.palette;
        let mut visuals = egui::Visuals::dark();
        visuals.override_text_color = Some(color32(overlay.text));
        visuals.selection.bg_fill = color32(pal.accent);
        visuals.selection.stroke = egui::Stroke::new(1.0, color32(pal.on_accent));
        visuals.slider_trailing_fill = true;
        visuals.widgets.inactive.bg_fill = color32(overlay.hover);
        visuals.widgets.hovered.bg_fill = color32(overlay.hover);
        visuals.widgets.active.bg_fill = color32(overlay.hover);
        visuals.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, color32(overlay.text));
        visuals.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, color32(overlay.text));
        visuals.widgets.active.fg_stroke = egui::Stroke::new(1.0, color32(overlay.text));
        bar.style_mut().visuals = visuals;
        bar.spacing_mut().item_spacing = egui::vec2(6.0 * scale, 4.0 * scale);
        bar.multiply_opacity(alpha);

        if show_seek {
            self.seek_row(
                &mut bar,
                rect,
                duration.expect("seek row needs a duration"),
                &controls,
            );
        }
        if has_bottom {
            self.bottom_row(&mut bar, &controls, compact, time_in_bottom);
        }
        Some(bar_rect)
    }

    fn seek_row(
        &mut self,
        ui: &mut egui::Ui,
        video_rect: egui::Rect,
        duration: Duration,
        controls: &Controls,
    ) {
        let Some(state) = self.state() else {
            return;
        };
        let overlay = self.overlay;
        let localizer = self.localizer.clone();
        let scale = controls.scale;
        ui.horizontal(|ui| {
            let position = self
                .controller
                .scrub()
                .map(Duration::from_secs_f32)
                .unwrap_or(state.position)
                .min(duration);
            let mut seconds = position.as_secs_f64().min(duration.as_secs_f64());
            let time = controls
                .time
                .then(|| format!("{} / {}", format_time(position), format_time(duration)));
            let reserve = time.as_ref().map_or(0.0, |text| {
                text.chars().count() as f32 * 7.0 * scale + 10.0 * scale
            });
            let width = (ui.available_width() - reserve).max(60.0);
            let response = sized_slider(
                ui,
                egui::vec2(width, 18.0 * scale),
                egui::Slider::new(&mut seconds, 0.0..=duration.as_secs_f64()).show_value(false),
            );
            response.widget_info(|| {
                egui::WidgetInfo::slider(
                    true,
                    seconds,
                    format!(
                        "{}: {} / {}",
                        localizer.text("seek"),
                        format_time(position),
                        format_time(duration)
                    ),
                )
            });
            // Buffered range indicator along the bottom of the timeline.
            let buffered_end = position.saturating_add(state.video_buffered).min(duration);
            let fraction = if duration.as_secs_f64() > 0.0 {
                (buffered_end.as_secs_f64() / duration.as_secs_f64()).clamp(0.0, 1.0) as f32
            } else {
                0.0
            };
            if fraction > 0.0 {
                let buffered_rect = egui::Rect::from_min_size(
                    response.rect.left_bottom() - egui::vec2(0.0, 5.0 * scale),
                    egui::vec2(response.rect.width() * fraction, 2.0 * scale),
                );
                ui.painter().rect_filled(
                    buffered_rect,
                    1.0,
                    egui::Color32::from_rgba_unmultiplied(
                        overlay.text.r,
                        overlay.text.g,
                        overlay.text.b,
                        96,
                    ),
                );
            }
            if controls.hover_preview
                && (response.hovered() || response.dragged())
                && response.rect.width() > 1.0
                && let Some(pointer) = ui.ctx().pointer_hover_pos()
            {
                let frac = ((pointer.x - response.rect.left()) / response.rect.width())
                    .clamp(0.0, 1.0) as f64;
                let hover_time = Duration::from_secs_f64(frac * duration.as_secs_f64());
                self.paint_seek_preview(
                    ui,
                    video_rect,
                    response.rect,
                    pointer.x,
                    hover_time,
                    duration,
                    scale,
                );
            }
            if response.dragged() {
                self.controller.set_scrub(Some(seconds as f32));
            }
            if (response.changed() && !response.dragged()) || response.drag_stopped() {
                let _ = self.controller.take_scrub();
                let target = Duration::from_secs_f64(seconds.min(duration.as_secs_f64()));
                let _ = self.seek(target);
                self.a11y_status = Some(format!(
                    "{}: {}",
                    localizer.text("seek"),
                    format_time(target)
                ));
            }
            if let Some(time) = time {
                ui.label(
                    egui::RichText::new(time)
                        .size(12.0 * scale)
                        .color(color32(overlay.text)),
                );
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_seek_preview(
        &mut self,
        ui: &egui::Ui,
        video_rect: egui::Rect,
        slider_rect: egui::Rect,
        hover_x: f32,
        hover_time: Duration,
        duration: Duration,
        scale: f32,
    ) {
        let overlay = self.overlay;
        if self.preview.is_none()
            && let Some(source) = self.source.as_ref()
        {
            self.preview =
                PreviewProvider::new(&source.request.source, &source.request.media, duration);
        }
        let thumb_tex = if let Some(provider) = self.preview.as_mut()
            && let Some(frame) = provider.request(hover_time)
        {
            let needs_upload = self
                .preview_texture
                .as_ref()
                .is_none_or(|(ts, _)| *ts != frame.timestamp);
            if needs_upload {
                let image = egui::ColorImage::from_rgba_unmultiplied(
                    [frame.width as usize, frame.height as usize],
                    &frame.rgba,
                );
                let handle = ui.ctx().load_texture(
                    "video-player-seek-preview",
                    image,
                    egui::TextureOptions::LINEAR,
                );
                self.preview_texture = Some((frame.timestamp, handle));
            }
            self.preview_texture
                .as_ref()
                .map(|(_, h)| (h.id(), egui::vec2(frame.width as f32, frame.height as f32)))
        } else {
            None
        };

        let chapter = self
            .player
            .as_ref()
            .and_then(|p| chapter_at(&p.video_info().chapters, hover_time))
            .map(str::to_owned);
        let time_label = format_time(hover_time);

        let pad = 6.0 * scale;
        let thumb_size = thumb_tex.map(|(_, s)| {
            let max_w = 160.0 * scale;
            let ratio = (max_w / s.x.max(1.0)).min(1.0);
            egui::vec2(s.x * ratio, s.y * ratio)
        });
        let text_w = time_label
            .chars()
            .count()
            .max(chapter.as_ref().map_or(0, |c| c.chars().count().min(28)))
            as f32
            * 7.0
            * scale;
        let card_w = thumb_size.map_or(0.0, |s| s.x).max(text_w) + pad * 2.0;
        let mut card_h = pad * 2.0 + 16.0 * scale;
        if let Some(s) = thumb_size {
            card_h += s.y + 4.0 * scale;
        }
        if chapter.is_some() {
            card_h += 15.0 * scale;
        }

        let center_x = hover_x.clamp(
            video_rect.left() + card_w * 0.5 + 4.0,
            (video_rect.right() - card_w * 0.5 - 4.0).max(video_rect.left() + card_w * 0.5),
        );
        let y_top = if slider_rect.top() - card_h - 8.0 * scale >= video_rect.top() {
            slider_rect.top() - card_h - 8.0 * scale
        } else {
            slider_rect.bottom() + 8.0 * scale
        };
        let card = egui::Rect::from_min_size(
            egui::pos2(center_x - card_w * 0.5, y_top),
            egui::vec2(card_w, card_h),
        );
        let painter = ui.ctx().layer_painter(egui::LayerId::new(
            egui::Order::Tooltip,
            ui.scope_id().with("seek-preview"),
        ));
        painter.rect_filled(card, egui::CornerRadius::same(6), color32(overlay.bg));
        painter.rect_stroke(
            card,
            egui::CornerRadius::same(6),
            egui::Stroke::new(1.0, color32(overlay.line)),
            egui::StrokeKind::Inside,
        );
        let mut cursor_y = card.top() + pad;
        if let (Some((tex_id, _)), Some(size)) = (thumb_tex, thumb_size) {
            let img_rect = egui::Rect::from_min_size(
                egui::pos2(card.center().x - size.x * 0.5, cursor_y),
                size,
            );
            painter.image(
                tex_id,
                img_rect,
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
            cursor_y += size.y + 4.0 * scale;
        }
        painter.text(
            egui::pos2(card.center().x, cursor_y + 7.0 * scale),
            egui::Align2::CENTER_CENTER,
            time_label,
            egui::FontId::proportional(12.0 * scale),
            color32(overlay.text),
        );
        if let Some(title) = chapter {
            cursor_y += 16.0 * scale;
            painter.text(
                egui::pos2(card.center().x, cursor_y + 6.0 * scale),
                egui::Align2::CENTER_CENTER,
                title,
                egui::FontId::proportional(11.0 * scale),
                color32(overlay.dim),
            );
        }
    }

    fn bottom_row(
        &mut self,
        ui: &mut egui::Ui,
        controls: &Controls,
        compact: bool,
        time_in_bottom: bool,
    ) {
        let overlay = self.overlay;
        let localizer = self.localizer.clone();
        let scale = controls.scale;
        let state_snapshot = self.state();
        let finished = self.player.as_ref().is_some_and(Session::is_finished);
        let playing = self.player.as_ref().is_some_and(Session::is_playing) && !finished;
        ui.horizontal(|ui| {
            if controls.play_pause {
                let (icon, label) = if playing {
                    (Icon::Pause, localizer.text("pause"))
                } else if finished {
                    (Icon::Play, localizer.text("replay"))
                } else {
                    (Icon::Play, localizer.text("play"))
                };
                if icon_button(ui, &mut self.icons, icon, Some(&label), &overlay, scale) {
                    let _ = self.toggle_play();
                }
            }
            if controls.restart
                && !compact
                && icon_button(
                    ui,
                    &mut self.icons,
                    Icon::RefreshCw,
                    Some(&localizer.text("restart")),
                    &overlay,
                    scale,
                )
            {
                let _ = self.restart();
            }
            if controls.volume {
                let muted = self.muted() || self.player.as_ref().is_none_or(|p| p.volume() <= 0.0);
                let (icon, label) = if muted {
                    (Icon::VolumeX, localizer.text("unmute"))
                } else {
                    (Icon::Volume2, localizer.text("mute"))
                };
                let popup = matches!(controls.volume_style, VolumeStyle::Popup);
                let response = icon_button_response(
                    ui,
                    &mut self.icons,
                    icon,
                    if popup { None } else { Some(&label) },
                    &overlay,
                    scale,
                );
                if response.clicked() {
                    let _ = self.toggle_mute();
                }
                match controls.volume_style {
                    VolumeStyle::Inline if !compact => {
                        let mut volume = if self.muted() {
                            0.0
                        } else {
                            self.player
                                .as_ref()
                                .map_or(0.0, |p| p.volume().clamp(0.0, 1.0))
                        };
                        let response = sized_slider(
                            ui,
                            egui::vec2(84.0 * scale, 16.0 * scale),
                            egui::Slider::new(&mut volume, 0.0..=1.0).show_value(false),
                        );
                        response.widget_info(|| {
                            egui::WidgetInfo::slider(
                                true,
                                (volume * 100.0) as f64,
                                format!(
                                    "{} {}%",
                                    localizer.text("volume"),
                                    (volume * 100.0).round()
                                ),
                            )
                        });
                        if response.changed() {
                            let _ = self.set_volume(volume);
                        }
                    }
                    VolumeStyle::Popup => {
                        response.on_hover_ui(|ui| {
                            ui.visuals_mut().override_text_color = Some(color32(overlay.text));
                            ui.label(
                                egui::RichText::new(localizer.text("volume"))
                                    .size(12.0 * scale)
                                    .color(color32(overlay.text)),
                            );
                            let mut volume = if self.muted() {
                                0.0
                            } else {
                                self.player
                                    .as_ref()
                                    .map_or(0.0, |p| p.volume().clamp(0.0, 1.0))
                            };
                            if sized_slider(
                                ui,
                                egui::vec2(120.0 * scale, 16.0 * scale),
                                egui::Slider::new(&mut volume, 0.0..=1.0).show_value(false),
                            )
                            .changed()
                            {
                                let _ = self.set_volume(volume);
                            }
                        });
                    }
                    VolumeStyle::Inline => {}
                }
            }
            if time_in_bottom && let Some(state) = state_snapshot {
                let position = self
                    .controller
                    .scrub()
                    .map(Duration::from_secs_f32)
                    .unwrap_or(state.position);
                let text = match state.duration {
                    Some(duration) => format!(
                        "{} / {}",
                        format_time(position.min(duration)),
                        format_time(duration)
                    ),
                    None => format_time(position),
                };
                ui.label(
                    egui::RichText::new(text)
                        .size(12.0 * scale)
                        .color(color32(overlay.text)),
                );
            }
            if let (Some(extra), Some(player)) = (
                self.extra_controls.as_mut(),
                self.player.as_mut().and_then(Session::player_mut),
            ) {
                extra(ui, player);
            }
            if let (Some(extra), Some(player), Some(state)) = (
                self.extra_controls_with_state.as_mut(),
                self.player.as_mut().and_then(Session::player_mut),
                state_snapshot,
            ) {
                extra(ui, state, player);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if controls.fullscreen {
                    let fullscreen = ui
                        .ctx()
                        .input(|input| input.viewport().fullscreen.unwrap_or(false));
                    let (icon, label) = if fullscreen {
                        (Icon::Minimize, localizer.text("exit_fullscreen"))
                    } else {
                        (Icon::Maximize, localizer.text("fullscreen"))
                    };
                    if icon_button(ui, &mut self.icons, icon, Some(&label), &overlay, scale) {
                        let ctx = ui.ctx().clone();
                        let _ = self.action(&ctx, PlayerAction::ToggleFullscreen);
                    }
                }
                if controls.picture_in_picture
                    && icon_button(
                        ui,
                        &mut self.icons,
                        Icon::PictureInPicture2,
                        Some(&localizer.text("picture_in_picture")),
                        &overlay,
                        scale,
                    )
                {
                    let ctx = ui.ctx().clone();
                    let _ = self.action(&ctx, PlayerAction::TogglePictureInPicture);
                }
                if controls.settings
                    && icon_button(
                        ui,
                        &mut self.icons,
                        Icon::Settings,
                        Some(&localizer.text("settings")),
                        &overlay,
                        scale,
                    )
                {
                    self.show_settings = !self.show_settings;
                    if !self.show_settings {
                        self.rebinding = None;
                    }
                }
                if controls.stats
                    && icon_button(
                        ui,
                        &mut self.icons,
                        Icon::BarChart3,
                        Some(&localizer.text("stats")),
                        &overlay,
                        scale,
                    )
                {
                    self.show_stats = !self.show_stats;
                }
                if controls.tools {
                    egui::ComboBox::from_id_salt(ui.scope_id().with("media-tools"))
                        .selected_text(localizer.text("more"))
                        .width(62. * scale)
                        .show_ui(ui, |ui| {
                            if !self.tools.message.is_empty() {
                                ui.label(&self.tools.message);
                            }
                            for (action, label) in self.tool_entries() {
                                if ui.selectable_label(false, label).clicked() {
                                    self.run_tool(action);
                                    if self.tools.message.is_empty() {
                                        ui.close();
                                    }
                                }
                            }
                        });
                }
                if controls.tracks
                    && let Some(player) = &self.player
                    && config::tracks::available(
                        &player.video_info().tracks,
                        player.active_tracks(),
                    )
                {
                    let title = if self.controller.track_error().is_some() {
                        format!("⚠ {}", localizer.text("tracks"))
                    } else {
                        localizer.text("tracks")
                    };
                    egui::ComboBox::from_id_salt(ui.scope_id().with("video-tracks"))
                        .selected_text(title)
                        .width(68.0 * scale)
                        .show_ui(ui, |ui| {
                            if let Some(error) = self.controller.track_error() {
                                ui.colored_label(
                                    egui::Color32::LIGHT_RED,
                                    format!("{} · {error}", localizer.text("track_error")),
                                );
                            }
                            let Some(player) = &self.player else { return };
                            let entries = config::tracks::menu(
                                &player.video_info().tracks,
                                player.active_tracks(),
                                &localizer,
                            );
                            for entry in entries {
                                if ui
                                    .selectable_label(entry.active, entry.to_string())
                                    .clicked()
                                {
                                    let _ = self.select_track(entry.track);
                                    ui.close();
                                }
                            }
                        });
                }
                if controls.speed {
                    let mut speed = self.player.as_ref().map_or(1.0, Session::speed);
                    egui::ComboBox::from_id_salt(ui.scope_id().with("video-player-speed"))
                        .selected_text(Speed(speed).to_string())
                        .width(68.0 * scale)
                        .show_ui(ui, |ui| {
                            let slider_resp = ui.add(
                                egui::Slider::new(&mut speed, MIN_SPEED..=MAX_SPEED)
                                    .step_by(SPEED_STEP as f64)
                                    .suffix("×"),
                            );
                            slider_resp.widget_info(|| {
                                egui::WidgetInfo::slider(
                                    true,
                                    speed as f64,
                                    format!(
                                        "{}: {}",
                                        localizer.text("playback_speed"),
                                        Speed(speed)
                                    ),
                                )
                            });
                            if slider_resp.changed() {
                                let _ = self.set_speed(speed);
                            }
                            ui.separator();
                            for option in Speed::ALL {
                                if ui
                                    .selectable_label(
                                        (option.value() - speed).abs() < 1e-3,
                                        option.to_string(),
                                    )
                                    .clicked()
                                {
                                    let _ = self.set_speed(option.value());
                                }
                            }
                        });
                }
                if controls.status && !compact {
                    ui.label(
                        egui::RichText::new(
                            localizer.status_text(
                                self.player
                                    .as_ref()
                                    .map_or(PlaybackStatusKind::Paused, |p| {
                                        PlaybackStatusKind::from(p.status())
                                    }),
                            ),
                        )
                        .size(12.0 * scale)
                        .color(color32(overlay.dim)),
                    );
                }
            });
        });
    }

    fn stats_overlay(&mut self, ui: &mut egui::Ui, rect: egui::Rect) {
        let overlay = self.overlay;
        let localizer = self.localizer.clone();
        let scale = self.controls.scale;
        let Some(state) = self.state() else {
            return;
        };
        let Some(player) = self.player.as_ref() else {
            return;
        };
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
        let text_width = lines
            .iter()
            .map(|line| line.chars().count())
            .max()
            .unwrap_or(20) as f32
            * 6.5
            * scale;
        let card = egui::Rect::from_min_size(
            rect.min + egui::vec2(8.0 * scale, 8.0 * scale),
            egui::vec2(
                (text_width + 20.0 * scale).min(rect.width() - 16.0 * scale),
                (10.0 + lines.len() as f32 * 16.0) * scale,
            ),
        );
        ui.painter()
            .rect_filled(card, egui::CornerRadius::same(6), color32(overlay.bg));
        ui.painter().rect_stroke(
            card,
            egui::CornerRadius::same(6),
            egui::Stroke::new(1.0, color32(overlay.line)),
            egui::StrokeKind::Inside,
        );
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(card.shrink2(egui::vec2(8.0 * scale, 5.0 * scale)))
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        for line in lines {
            child.label(
                egui::RichText::new(line)
                    .size(11.0 * scale)
                    .color(color32(overlay.text)),
            );
        }
    }

    fn settings_panel(
        &mut self,
        ui: &mut egui::Ui,
        rect: egui::Rect,
        bar_rect: Option<egui::Rect>,
    ) -> egui::Rect {
        let overlay = self.overlay;
        let pal = self.palette;
        let localizer = self.localizer.clone();
        let scale = self.controls.scale;
        let panel_w = (320.0 * scale).min((rect.width() - 16.0).max(200.0));
        let max_h = (rect.height() - bar_rect.map_or(0.0, |b| b.height()) - 24.0).max(160.0);
        let panel_h = (360.0 * scale).min(max_h);
        let right = rect.right() - 8.0 * scale;
        let top = match self.controls.position {
            ControlPosition::Bottom => {
                let bottom = bar_rect.map_or(rect.bottom(), |b| b.top()) - 8.0 * scale;
                (bottom - panel_h).max(rect.top() + 8.0)
            }
            ControlPosition::Top => bar_rect.map_or(rect.top(), |b| b.bottom()) + 8.0 * scale,
        };
        let panel_rect = egui::Rect::from_min_size(
            egui::pos2((right - panel_w).max(rect.left() + 8.0), top),
            egui::vec2(panel_w, panel_h),
        );
        ui.painter()
            .rect_filled(panel_rect, egui::CornerRadius::same(8), color32(overlay.bg));
        ui.painter().rect_stroke(
            panel_rect,
            egui::CornerRadius::same(8),
            egui::Stroke::new(1.0, color32(overlay.line)),
            egui::StrokeKind::Inside,
        );

        let inner = panel_rect.shrink(10.0 * scale);
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(inner)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        let mut visuals = egui::Visuals::dark();
        visuals.override_text_color = Some(color32(overlay.text));
        visuals.selection.bg_fill = color32(pal.accent);
        visuals.selection.stroke = egui::Stroke::new(1.0, color32(pal.on_accent));
        child.style_mut().visuals = visuals;

        child.horizontal(|ui| {
            ui.label(
                egui::RichText::new(localizer.text("settings"))
                    .size(14.0 * scale)
                    .strong(),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let close = ui.button(localizer.text("close"));
                close.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, localizer.text("close"))
                });
                if close.clicked() {
                    self.show_settings = false;
                    self.rebinding = None;
                }
            });
        });
        child.separator();

        egui::ScrollArea::vertical()
            .id_salt(ui.scope_id().with("settings-scroll"))
            .show(&mut child, |ui| {
                // Continuous playback speed section.
                let mut speed = self.player.as_ref().map_or(1.0, Session::speed);
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!(
                            "{}: {}",
                            localizer.text("playback_speed"),
                            Speed(speed)
                        ))
                        .size(12.0 * scale),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button(localizer.text("reset_speed")).clicked() {
                            let _ = self.set_speed(1.0);
                            speed = 1.0;
                        }
                    });
                });
                let speed_slider = sized_slider(
                    ui,
                    egui::vec2((ui.available_width() - 4.0).max(120.0), 18.0 * scale),
                    egui::Slider::new(&mut speed, MIN_SPEED..=MAX_SPEED)
                        .step_by(SPEED_STEP as f64)
                        .show_value(false),
                );
                speed_slider.widget_info(|| {
                    egui::WidgetInfo::slider(
                        true,
                        speed as f64,
                        format!("{}: {}", localizer.text("playback_speed"), Speed(speed)),
                    )
                });
                if speed_slider.changed() {
                    let _ = self.set_speed(speed);
                }
                ui.horizontal_wrapped(|ui| {
                    for preset in [0.5, 0.75, 1.0, 1.25, 1.5, 2.0] {
                        let active = (speed - preset).abs() < 1e-3;
                        if ui
                            .selectable_label(active, Speed(preset).to_string())
                            .clicked()
                        {
                            let _ = self.set_speed(preset);
                        }
                    }
                });

                ui.add_space(6.0 * scale);
                ui.separator();

                // Interface options.
                ui.checkbox(
                    &mut self.controls.auto_hide,
                    localizer.text("auto_hide_controls"),
                );
                ui.checkbox(
                    &mut self.controls.hover_preview,
                    localizer.text("hover_preview"),
                );
                ui.checkbox(
                    &mut self.controls.touch_gestures,
                    localizer.text("touch_gestures"),
                );
                ui.checkbox(
                    &mut self.controls.shortcuts,
                    localizer.text("shortcuts_enabled"),
                );
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!(
                            "{}: {:.0}%",
                            localizer.text("control_scale"),
                            self.controls.scale * 100.0
                        ))
                        .size(12.0 * scale),
                    );
                    let mut next_scale = self.controls.scale;
                    if sized_slider(
                        ui,
                        egui::vec2(100.0 * scale, 16.0 * scale),
                        egui::Slider::new(&mut next_scale, 0.75..=1.5)
                            .step_by(0.05)
                            .show_value(false),
                    )
                    .changed()
                    {
                        self.controls.scale = next_scale.clamp(0.5, 2.5);
                    }
                });

                ui.add_space(6.0 * scale);
                ui.separator();

                // Keyboard shortcut configuration.
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(localizer.text("shortcuts"))
                            .size(13.0 * scale)
                            .strong(),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button(localizer.text("reset_shortcuts")).clicked() {
                            self.controls.keymap.reset();
                            self.rebinding = None;
                        }
                    });
                });
                for binding in ShortcutBinding::ALL {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(localizer.text(binding.label_key()))
                                .size(12.0 * scale),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let capturing = self.rebinding == Some(binding);
                            let label = if capturing {
                                localizer.text("press_key")
                            } else {
                                self.controls.keymap.get(binding).map_or_else(
                                    || localizer.text("shortcut_unassigned"),
                                    |chord| chord.to_string(),
                                )
                            };
                            let btn = ui.selectable_label(capturing, label);
                            if btn.clicked() {
                                self.rebinding = if capturing { None } else { Some(binding) };
                            }
                        });
                    });
                }
            });

        panel_rect
    }

    fn handle_touch(
        &mut self,
        ui: &egui::Ui,
        rect: egui::Rect,
        bar_rect: Option<egui::Rect>,
        settings_rect: Option<egui::Rect>,
    ) {
        let events = ui.ctx().input(|input| input.events.clone());
        let volume = if self.muted() {
            0.0
        } else {
            self.player.as_ref().map_or(1.0, Session::volume)
        };
        let size = (rect.width(), rect.height());
        for event in events {
            let egui::Event::Touch { id, phase, pos, .. } = event else {
                continue;
            };
            if matches!(phase, egui::TouchPhase::Start)
                && (!rect.contains(pos)
                    || bar_rect.is_some_and(|b| b.contains(pos))
                    || settings_rect.is_some_and(|s| s.contains(pos)))
            {
                continue;
            }
            let mapped_phase = match phase {
                egui::TouchPhase::Start => TouchPhase::Start,
                egui::TouchPhase::Move => TouchPhase::Move,
                egui::TouchPhase::End => TouchPhase::End,
                egui::TouchPhase::Cancel => TouchPhase::Cancel,
            };
            let rel = (pos.x - rect.left(), pos.y - rect.top());
            if let Some(action) = self.touch.on_touch(id.0, mapped_phase, rel, size, volume) {
                match action {
                    TouchAction::Tap => {
                        if self.controls.auto_hide {
                            self.touch_controls_visible = !self.touch_controls_visible;
                        } else {
                            let _ = self.toggle_play();
                        }
                    }
                    TouchAction::DoubleTapLeft => {
                        let _ = self.seek_by(-(SEEK_STEP.as_secs() as i64));
                    }
                    TouchAction::DoubleTapRight => {
                        let _ = self.seek_by(SEEK_STEP.as_secs() as i64);
                    }
                    TouchAction::DoubleTapCenter => {
                        let _ = self.toggle_play();
                    }
                    TouchAction::SeekDelta(seconds) => {
                        let _ = self.seek_by(seconds);
                    }
                    TouchAction::SetVolume(vol) => {
                        let _ = self.set_volume(vol);
                    }
                }
            }
        }
    }

    fn paint_touch_feedback(&self, ui: &egui::Ui, rect: egui::Rect) {
        let Some(feedback) = self.touch.feedback() else {
            return;
        };
        let label = match feedback {
            TouchFeedback::SeekDelta(seconds) => {
                if seconds >= 0 {
                    format!("+{seconds}s")
                } else {
                    format!("{seconds}s")
                }
            }
            TouchFeedback::Volume(volume) => {
                format!(
                    "{}: {:.0}%",
                    self.localizer.text("volume"),
                    volume.clamp(0.0, 1.0) * 100.0
                )
            }
        };
        let scale = self.controls.scale;
        let pill = egui::Rect::from_center_size(
            rect.center(),
            egui::vec2(
                (label.chars().count() as f32 * 9.0 + 28.0) * scale,
                34.0 * scale,
            ),
        );
        ui.painter()
            .rect_filled(pill, egui::CornerRadius::same(8), color32(self.overlay.bg));
        ui.painter().text(
            pill.center(),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(14.0 * scale),
            color32(self.overlay.text),
        );
    }

    fn handle_shortcuts(&mut self, ui: &egui::Ui) {
        if self.rebinding.is_none() && ui.ctx().egui_wants_keyboard_input() {
            return;
        }
        let events = ui.ctx().input(|input| input.events.clone());
        for event in events {
            let egui::Event::Key {
                key,
                pressed: true,
                repeat,
                modifiers,
                ..
            } = event
            else {
                continue;
            };
            if key == egui::Key::Escape {
                if self.rebinding.is_some() {
                    self.rebinding = None;
                } else if self.show_settings {
                    self.show_settings = false;
                }
                continue;
            }
            if let Some(binding) = self.rebinding {
                if let Some(code) = egui_key_code(key) {
                    self.controls.keymap.set(
                        binding,
                        Some(KeyChord {
                            key: code,
                            shift: modifiers.shift,
                        }),
                    );
                    self.rebinding = None;
                }
                continue;
            }
            if !self.controls.shortcuts {
                continue;
            }
            let Some(code) = egui_key_code(key) else {
                continue;
            };
            let Some(action) = self.controls.keymap.action(code, modifiers.shift, repeat) else {
                continue;
            };
            match action {
                ShortcutAction::TogglePlay => {
                    let _ = self.toggle_play();
                }
                ShortcutAction::SeekRelative(seconds) => {
                    let _ = self.seek_by(seconds);
                }
                ShortcutAction::AdjustVolume(delta) => {
                    if let Some(player) = self.player.as_mut() {
                        let _ = self.controller.adjust_volume(player, delta);
                    }
                }
                ShortcutAction::SpeedStep(faster) => {
                    let _ = self.step_speed(faster);
                }
                ShortcutAction::SetSpeed(rate) => {
                    let _ = self.set_speed(rate);
                }
                ShortcutAction::Restart => {
                    let _ = self.restart();
                }
                ShortcutAction::ToggleFullscreen => {
                    let _ = self.action(ui.ctx(), PlayerAction::ToggleFullscreen);
                }
            }
        }
    }
}

fn open_source(config: &SourceConfig, background: bool) -> Result<Session, Error> {
    Session::open(&config.request, &config.device, &config.queue, background)
}

fn egui_key_code(key: egui::Key) -> Option<KeyCode> {
    Some(match key {
        egui::Key::Space => KeyCode::Space,
        egui::Key::ArrowLeft => KeyCode::ArrowLeft,
        egui::Key::ArrowRight => KeyCode::ArrowRight,
        egui::Key::ArrowUp => KeyCode::ArrowUp,
        egui::Key::ArrowDown => KeyCode::ArrowDown,
        egui::Key::Home => KeyCode::Home,
        egui::Key::OpenBracket => KeyCode::OpenBracket,
        egui::Key::CloseBracket => KeyCode::CloseBracket,
        egui::Key::Num0 => KeyCode::Digit0,
        other => {
            let name = other.name();
            let mut chars = name.chars();
            let character = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            KeyCode::Character(character.to_ascii_lowercase())
        }
    })
}

fn toggle_fullscreen(ctx: &egui::Context) {
    let fullscreen = ctx.input(|input| input.viewport().fullscreen.unwrap_or(false));
    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fullscreen));
}

fn sized_slider(ui: &mut egui::Ui, size: egui::Vec2, slider: egui::Slider<'_>) -> egui::Response {
    // Slider ignores add_sized width and uses Spacing::slider_width instead.
    let previous = ui.spacing().slider_width;
    ui.spacing_mut().slider_width = size.x;
    let response = ui.add_sized([size.x, size.y], slider);
    ui.spacing_mut().slider_width = previous;
    response
}

fn centered_child(ui: &mut egui::Ui, rect: egui::Rect) -> egui::Ui {
    ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::top_down(egui::Align::Center)),
    )
}

fn icon_button(
    ui: &mut egui::Ui,
    icons: &mut IconCache,
    icon: Icon,
    label: Option<&str>,
    overlay: &OverlayColors,
    scale: f32,
) -> bool {
    icon_button_response(ui, icons, icon, label, overlay, scale).clicked()
}

fn icon_button_response(
    ui: &mut egui::Ui,
    icons: &mut IconCache,
    icon: Icon,
    label: Option<&str>,
    overlay: &OverlayColors,
    scale: f32,
) -> egui::Response {
    let size = 30.0 * scale;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::click());
    if let Some(label) = label {
        let accessible = label.to_owned();
        response.widget_info(move || {
            egui::WidgetInfo::labeled(egui::Role::Button, true, accessible.clone())
        });
    }
    let radius = egui::CornerRadius::same((6.0 * scale).round().clamp(1.0, 255.0) as u8);
    if response.hovered() || response.is_pointer_button_down_on() {
        ui.painter()
            .rect_filled(rect, radius, color32(overlay.hover));
    }
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect,
            radius,
            egui::Stroke::new(2.0, ui.visuals().selection.bg_fill),
            egui::StrokeKind::Inside,
        );
    }
    let icon_rect =
        egui::Rect::from_center_size(rect.center(), egui::vec2(18.0 * scale, 18.0 * scale));
    icons.paint(
        ui.ctx(),
        ui.painter(),
        icon_rect,
        icon,
        color32(overlay.text),
    );
    if let Some(label) = label {
        let label = label.to_owned();
        let overlay = *overlay;
        response.on_hover_ui(move |ui| {
            ui.visuals_mut().window_fill = color32(overlay.bg);
            ui.visuals_mut().window_stroke = egui::Stroke::new(1.0, color32(overlay.line));
            ui.visuals_mut().override_text_color = Some(color32(overlay.text));
            ui.label(egui::RichText::new(label).size(12.0 * scale));
        })
    } else {
        response
    }
}

fn color32(color: config::Rgb) -> egui::Color32 {
    egui::Color32::from_rgb(color.r, color.g, color.b)
}
