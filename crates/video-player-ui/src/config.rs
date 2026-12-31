//! GUI-independent configuration shared by the egui and iced wrappers.

use std::{fmt, time::Duration};

use video_player_core::{HookError, PlaybackStatus};

/// Selects one of the built-in palettes. Controls use the fixed dark overlay
/// palette in both themes, matching the look of the reference application.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlayerTheme {
    #[default]
    /// Use dark surfaces and light text.
    Dark,
    /// Use light surfaces and dark text.
    Light,
}

/// An opaque RGB color stored as bytes so both GUI backends can convert it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb {
    /// Red channel, 0–255.
    pub r: u8,
    /// Green channel, 0–255.
    pub g: u8,
    /// Blue channel, 0–255.
    pub b: u8,
}

impl Rgb {
    /// Unpack the low 24 bits of a `0xRRGGBB` color.
    pub const fn from_hex(hex: u32) -> Self {
        Self {
            r: ((hex >> 16) & 0xff) as u8,
            g: ((hex >> 8) & 0xff) as u8,
            b: (hex & 0xff) as u8,
        }
    }
}

#[derive(Clone, Copy, Debug)]
/// Theme colors for player surfaces, text and interactive elements.
pub struct Palette {
    /// Background behind the main content.
    pub base: Rgb,
    /// Background of panels and grouped controls.
    pub surface: Rgb,
    /// Background of elevated elements such as menus.
    pub raised: Rgb,
    /// Borders and separators.
    pub line: Rgb,
    /// Background behind the video, including unused space around it.
    pub video: Rgb,
    /// Primary foreground color.
    pub text: Rgb,
    /// Secondary labels and less prominent text.
    pub dim: Rgb,
    /// Primary interactive controls and highlights.
    pub accent: Rgb,
    /// Accent color while the pointer hovers over a control.
    pub accent_hover: Rgb,
    /// Foreground for content drawn on the accent color.
    pub on_accent: Rgb,
    /// Highlight for live indicators.
    pub live: Rgb,
    /// Warm highlight for emphasized details.
    pub gold: Rgb,
    /// Background of the selected item.
    pub selected: Rgb,
}

const DARK: Palette = Palette {
    base: Rgb::from_hex(0x171819),
    surface: Rgb::from_hex(0x202122),
    raised: Rgb::from_hex(0x303234),
    line: Rgb::from_hex(0x383a3c),
    video: Rgb::from_hex(0x080909),
    text: Rgb::from_hex(0xf1f1ef),
    dim: Rgb::from_hex(0xb1b3b5),
    accent: Rgb::from_hex(0xb5cced),
    accent_hover: Rgb::from_hex(0xf1f1ef),
    on_accent: Rgb::from_hex(0x080909),
    live: Rgb::from_hex(0xf78b8e),
    gold: Rgb::from_hex(0xe6ba82),
    selected: Rgb::from_hex(0x2a323f),
};

const LIGHT: Palette = Palette {
    base: Rgb::from_hex(0xedeff2),
    surface: Rgb::from_hex(0xffffff),
    raised: Rgb::from_hex(0xe8eaee),
    line: Rgb::from_hex(0xd3d7dd),
    video: Rgb::from_hex(0xedeff2),
    text: Rgb::from_hex(0x1c1e21),
    dim: Rgb::from_hex(0x666c75),
    accent: Rgb::from_hex(0x3d6fa8),
    accent_hover: Rgb::from_hex(0x2f5c8f),
    on_accent: Rgb::from_hex(0xffffff),
    live: Rgb::from_hex(0xd94a4e),
    gold: Rgb::from_hex(0x9a6a1f),
    selected: Rgb::from_hex(0xe4edf9),
};

impl PlayerTheme {
    /// Look up the built-in palette for this theme.
    pub fn palette(self) -> &'static Palette {
        match self {
            Self::Dark => &DARK,
            Self::Light => &LIGHT,
        }
    }
}

const OVERLAY_BG: Rgb = Rgb::from_hex(0x141516);
const OVERLAY_BAR: Rgb = Rgb::from_hex(0x0a0d0f);
const OVERLAY_TEXT: Rgb = Rgb::from_hex(0xf1f1ef);
const OVERLAY_DIM: Rgb = Rgb::from_hex(0x8a8d92);
const OVERLAY_LINE: Rgb = Rgb::from_hex(0x383a3c);
const OVERLAY_HOVER: Rgb = Rgb::from_hex(0x3a3d42);
/// Opacity of the bottom control bar background, in the 0-255 range.
const OVERLAY_BAR_ALPHA: u8 = 158;

/// Overlay control colors. The control bar uses a fixed dark overlay by
/// default to match the reference application; applications may override it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverlayColors {
    /// Background of floating panels.
    pub bg: Rgb,
    /// Background of the control bar before applying opacity.
    pub bar: Rgb,
    /// Primary control labels and icons.
    pub text: Rgb,
    /// Secondary text and inactive indicators.
    pub dim: Rgb,
    /// Outlines and separators between controls.
    pub line: Rgb,
    /// Background of a hovered control.
    pub hover: Rgb,
    /// Opacity of the control bar background, in the 0-255 range.
    pub bar_alpha: u8,
}

const OVERLAY: OverlayColors = OverlayColors {
    bg: OVERLAY_BG,
    bar: OVERLAY_BAR,
    text: OVERLAY_TEXT,
    dim: OVERLAY_DIM,
    line: OVERLAY_LINE,
    hover: OVERLAY_HOVER,
    bar_alpha: OVERLAY_BAR_ALPHA,
};

impl Default for OverlayColors {
    fn default() -> Self {
        OVERLAY
    }
}

/// Where the default control bar is drawn over the video.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ControlPosition {
    #[default]
    /// Align the controls with the lower edge of the video.
    Bottom,
    /// Align the controls with the upper edge of the video.
    Top,
}

/// How the volume slider is presented when the volume control is enabled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VolumeStyle {
    #[default]
    /// Place the slider directly in the control bar.
    Inline,
    /// Open a separate slider panel from the volume button.
    Popup,
}

/// Configurable key used by the built-in shortcut map.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum KeyCode {
    /// Space bar.
    Space,
    /// Left arrow key.
    ArrowLeft,
    /// Right arrow key.
    ArrowRight,
    /// Up arrow key.
    ArrowUp,
    /// Down arrow key.
    ArrowDown,
    /// Home key.
    Home,
    /// Left square bracket key (`[`).
    OpenBracket,
    /// Right square bracket key (`]`).
    CloseBracket,
    /// Number-row zero key.
    Digit0,
    /// A logical character such as `f`.
    Character(char),
}

impl fmt::Display for KeyCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Space => write!(f, "Space"),
            Self::ArrowLeft => write!(f, "←"),
            Self::ArrowRight => write!(f, "→"),
            Self::ArrowUp => write!(f, "↑"),
            Self::ArrowDown => write!(f, "↓"),
            Self::Home => write!(f, "Home"),
            Self::OpenBracket => write!(f, "["),
            Self::CloseBracket => write!(f, "]"),
            Self::Digit0 => write!(f, "0"),
            Self::Character(ch) => write!(f, "{}", ch.to_ascii_uppercase()),
        }
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
/// A logical key and the Shift state required to trigger it.
pub struct KeyChord {
    /// Key to match against the keyboard event.
    pub key: KeyCode,
    /// True requires Shift to be held. False requires it to be released.
    pub shift: bool,
}

impl KeyChord {
    /// Match a key with Shift released.
    pub const fn new(key: KeyCode) -> Self {
        Self { key, shift: false }
    }

    /// Match a key while Shift is held.
    pub const fn with_shift(key: KeyCode) -> Self {
        Self { key, shift: true }
    }
}

impl fmt::Display for KeyChord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.shift {
            write!(f, "Shift+{}", self.key)
        } else {
            write!(f, "{}", self.key)
        }
    }
}

/// Identifies one rebindable entry in [`Keymap`].
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum ShortcutBinding {
    /// Pause, resume or replay the video.
    PlayPause,
    /// Jump back by [`SEEK_STEP`].
    SeekBackward,
    /// Jump ahead by [`SEEK_STEP`].
    SeekForward,
    /// Jump back by [`SEEK_STEP_LARGE`].
    SeekBackwardLarge,
    /// Jump ahead by [`SEEK_STEP_LARGE`].
    SeekForwardLarge,
    /// Raise the volume by [`VOLUME_STEP`].
    VolumeUp,
    /// Lower the volume by [`VOLUME_STEP`].
    VolumeDown,
    /// Select a slower playback rate.
    SpeedDown,
    /// Select a faster playback rate.
    SpeedUp,
    /// Restore normal 1× playback speed.
    ResetSpeed,
    /// Return to the beginning of the media.
    Restart,
    /// Toggle fullscreen mode.
    Fullscreen,
}

impl ShortcutBinding {
    /// All configurable shortcut bindings in display order.
    pub const ALL: [ShortcutBinding; 12] = [
        Self::PlayPause,
        Self::SeekBackward,
        Self::SeekForward,
        Self::SeekBackwardLarge,
        Self::SeekForwardLarge,
        Self::VolumeUp,
        Self::VolumeDown,
        Self::SpeedDown,
        Self::SpeedUp,
        Self::ResetSpeed,
        Self::Restart,
        Self::Fullscreen,
    ];

    /// Fluent localization key describing this shortcut action.
    pub const fn label_key(self) -> &'static str {
        match self {
            Self::PlayPause => "shortcut_play_pause",
            Self::SeekBackward => "shortcut_seek_backward",
            Self::SeekForward => "shortcut_seek_forward",
            Self::SeekBackwardLarge => "shortcut_seek_backward_large",
            Self::SeekForwardLarge => "shortcut_seek_forward_large",
            Self::VolumeUp => "shortcut_volume_up",
            Self::VolumeDown => "shortcut_volume_down",
            Self::SpeedDown => "shortcut_speed_down",
            Self::SpeedUp => "shortcut_speed_up",
            Self::ResetSpeed => "shortcut_reset_speed",
            Self::Restart => "shortcut_restart",
            Self::Fullscreen => "shortcut_fullscreen",
        }
    }
}

/// Keyboard bindings used when `Controls.shortcuts` is enabled.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct Keymap {
    /// Pause, resume or replay the video.
    pub play_pause: KeyChord,
    /// Jump back by [SEEK_STEP].
    pub seek_backward: KeyChord,
    /// Jump ahead by [SEEK_STEP].
    pub seek_forward: KeyChord,
    /// Jump back by [SEEK_STEP_LARGE].
    pub seek_backward_large: KeyChord,
    /// Jump ahead by [SEEK_STEP_LARGE].
    pub seek_forward_large: KeyChord,
    /// Raise the volume by [VOLUME_STEP].
    pub volume_up: KeyChord,
    /// Lower the volume by [VOLUME_STEP].
    pub volume_down: KeyChord,
    /// Select the previous playback rate.
    pub speed_down: KeyChord,
    /// Select the next playback rate.
    pub speed_up: KeyChord,
    /// Restore normal playback speed.
    pub reset_speed: KeyChord,
    /// Return to the beginning of the media.
    pub restart: KeyChord,
    /// Toggle fullscreen, or None to disable the binding.
    pub fullscreen: Option<KeyChord>,
}

impl Default for Keymap {
    fn default() -> Self {
        Self {
            play_pause: KeyChord::new(KeyCode::Space),
            seek_backward: KeyChord::new(KeyCode::ArrowLeft),
            seek_forward: KeyChord::new(KeyCode::ArrowRight),
            seek_backward_large: KeyChord::with_shift(KeyCode::ArrowLeft),
            seek_forward_large: KeyChord::with_shift(KeyCode::ArrowRight),
            volume_up: KeyChord::new(KeyCode::ArrowUp),
            volume_down: KeyChord::new(KeyCode::ArrowDown),
            speed_down: KeyChord::new(KeyCode::OpenBracket),
            speed_up: KeyChord::new(KeyCode::CloseBracket),
            reset_speed: KeyChord::new(KeyCode::Digit0),
            restart: KeyChord::new(KeyCode::Home),
            fullscreen: Some(KeyChord::new(KeyCode::Character('f'))),
        }
    }
}

/// High-level action produced by the shared shortcut map.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ShortcutAction {
    /// Pause or resume the player.
    TogglePlay,
    /// Move by a signed number of seconds.
    SeekRelative(i64),
    /// Add a signed delta to the normalized volume.
    AdjustVolume(f32),
    /// Choose a faster preset when true, a slower one when false.
    SpeedStep(bool),
    /// Apply a playback rate multiplier.
    SetSpeed(f32),
    /// Seek to the start of the media.
    Restart,
    /// Ask the application to change window mode.
    ToggleFullscreen,
}

impl Keymap {
    /// Read the key chord currently assigned to `binding`.
    pub fn get(&self, binding: ShortcutBinding) -> Option<KeyChord> {
        match binding {
            ShortcutBinding::PlayPause => Some(self.play_pause),
            ShortcutBinding::SeekBackward => Some(self.seek_backward),
            ShortcutBinding::SeekForward => Some(self.seek_forward),
            ShortcutBinding::SeekBackwardLarge => Some(self.seek_backward_large),
            ShortcutBinding::SeekForwardLarge => Some(self.seek_forward_large),
            ShortcutBinding::VolumeUp => Some(self.volume_up),
            ShortcutBinding::VolumeDown => Some(self.volume_down),
            ShortcutBinding::SpeedDown => Some(self.speed_down),
            ShortcutBinding::SpeedUp => Some(self.speed_up),
            ShortcutBinding::ResetSpeed => Some(self.reset_speed),
            ShortcutBinding::Restart => Some(self.restart),
            ShortcutBinding::Fullscreen => self.fullscreen,
        }
    }

    /// Update the key chord assigned to `binding`. Passing `None` unassigns
    /// optional bindings such as fullscreen.
    pub fn set(&mut self, binding: ShortcutBinding, chord: Option<KeyChord>) {
        match (binding, chord) {
            (ShortcutBinding::Fullscreen, value) => self.fullscreen = value,
            (ShortcutBinding::PlayPause, Some(c)) => self.play_pause = c,
            (ShortcutBinding::SeekBackward, Some(c)) => self.seek_backward = c,
            (ShortcutBinding::SeekForward, Some(c)) => self.seek_forward = c,
            (ShortcutBinding::SeekBackwardLarge, Some(c)) => self.seek_backward_large = c,
            (ShortcutBinding::SeekForwardLarge, Some(c)) => self.seek_forward_large = c,
            (ShortcutBinding::VolumeUp, Some(c)) => self.volume_up = c,
            (ShortcutBinding::VolumeDown, Some(c)) => self.volume_down = c,
            (ShortcutBinding::SpeedDown, Some(c)) => self.speed_down = c,
            (ShortcutBinding::SpeedUp, Some(c)) => self.speed_up = c,
            (ShortcutBinding::ResetSpeed, Some(c)) => self.reset_speed = c,
            (ShortcutBinding::Restart, Some(c)) => self.restart = c,
            (_, None) => {}
        }
    }

    /// Restore all bindings to [`Keymap::default`].
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Resolve a logical key and shift state to a playback action. Repeat
    /// events are ignored for toggle-like actions but allowed for seek,
    /// volume and speed changes.
    pub fn action(&self, key: KeyCode, shift: bool, repeat: bool) -> Option<ShortcutAction> {
        let matches = |chord: KeyChord| chord.key == key && chord.shift == shift;
        if self.fullscreen.is_some_and(matches) {
            return (!repeat).then_some(ShortcutAction::ToggleFullscreen);
        }
        if matches(self.play_pause) {
            return (!repeat).then_some(ShortcutAction::TogglePlay);
        }
        if matches(self.restart) {
            return (!repeat).then_some(ShortcutAction::Restart);
        }
        if matches(self.seek_backward_large) {
            return Some(ShortcutAction::SeekRelative(
                -(SEEK_STEP_LARGE.as_secs() as i64),
            ));
        }
        if matches(self.seek_forward_large) {
            return Some(ShortcutAction::SeekRelative(
                SEEK_STEP_LARGE.as_secs() as i64
            ));
        }
        if matches(self.seek_backward) {
            return Some(ShortcutAction::SeekRelative(-(SEEK_STEP.as_secs() as i64)));
        }
        if matches(self.seek_forward) {
            return Some(ShortcutAction::SeekRelative(SEEK_STEP.as_secs() as i64));
        }
        if matches(self.volume_up) {
            return Some(ShortcutAction::AdjustVolume(VOLUME_STEP));
        }
        if matches(self.volume_down) {
            return Some(ShortcutAction::AdjustVolume(-VOLUME_STEP));
        }
        if matches(self.speed_down) {
            return Some(ShortcutAction::SpeedStep(false));
        }
        if matches(self.speed_up) {
            return Some(ShortcutAction::SpeedStep(true));
        }
        if matches(self.reset_speed) {
            return Some(ShortcutAction::SetSpeed(1.0));
        }
        None
    }
}

/// A UI-independent snapshot of the current playback state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlaybackState {
    /// Current state of the player.
    pub status: PlaybackStatusKind,
    /// Elapsed media time.
    pub position: Duration,
    /// Total media length, if known.
    pub duration: Option<Duration>,
    /// Rate relative to normal playback.
    pub speed: f32,
    /// Linear playback volume.
    pub volume: f32,
    /// Whether the controls have muted the player.
    pub muted: bool,
    /// Media time covered by the decoded video buffer.
    pub video_buffered: Duration,
    /// Estimated queued audio duration, if audio is enabled.
    pub audio_buffered: Option<Duration>,
    /// Whether playback and buffered output have finished.
    pub finished: bool,
    /// Number of video frames delivered by the underlying player.
    pub delivered_video_frames: u64,
    /// Average delivered-frame rate since the player was opened.
    pub fps: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Playback state reported to controls and application event handlers.
pub enum PlaybackStatusKind {
    /// The playback clock is paused.
    Paused,
    /// Playback is waiting for more decoded data.
    Buffering,
    /// The playback clock is advancing.
    Playing,
    /// The player is moving to a new position.
    Seeking,
    /// The media has ended and buffered playback has drained.
    Finished,
    /// An error interrupted playback.
    Failed,
}

impl From<PlaybackStatus> for PlaybackStatusKind {
    fn from(status: PlaybackStatus) -> PlaybackStatusKind {
        match status {
            PlaybackStatus::Paused => PlaybackStatusKind::Paused,
            PlaybackStatus::Buffering => PlaybackStatusKind::Buffering,
            PlaybackStatus::Playing => PlaybackStatusKind::Playing,
            PlaybackStatus::Seeking => PlaybackStatusKind::Seeking,
            PlaybackStatus::Finished => PlaybackStatusKind::Finished,
            PlaybackStatus::Failed => PlaybackStatusKind::Failed,
            _ => PlaybackStatusKind::Paused,
        }
    }
}

/// Shared high-level playback actions that can be dispatched by built-in
/// controls or application hooks.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub enum PlayerAction {
    /// Pause or resume playback.
    TogglePlay,
    /// Mute or restore audio.
    ToggleMute,
    /// Return to the beginning of the media.
    Restart,
    /// Request a switch between fullscreen and windowed mode.
    ToggleFullscreen,
    /// Ask the host to open or close a picture-in-picture view.
    TogglePictureInPicture,
    /// Request the statistics display.
    OpenStats,
    /// Try opening the last source again.
    Retry,
    /// Ask the source provider for a new request.
    RefreshSource,
    /// Dispatch an application-defined action ID.
    Custom(u32),
}

/// Events emitted by a player component for applications and custom UIs.
#[derive(Clone, Debug, PartialEq)]
pub enum PlaybackEvent {
    /// The player entered the supplied state.
    StatusChanged(PlaybackStatusKind),
    /// Playback reached the end of the media.
    Finished,
    /// Playback stopped with the supplied diagnostic.
    Failed(HookError),
    /// A stream selection was accepted.
    TrackChanged(video_player_core::Track),
    /// The existing playback session rejected a stream change.
    TrackChangeFailed(HookError),
    /// A retry was requested for the current input.
    RetryRequested,
    /// The provider started resolving a new source.
    SourceRefreshStarted,
    /// The provider could not supply a fresh request.
    SourceRefreshFailed(HookError),
    /// A replacement source was opened.
    SourceChanged,
}

/// Default interval for a short keyboard seek.
pub const SEEK_STEP: Duration = Duration::from_secs(5);
/// Default interval for a large keyboard seek.
pub const SEEK_STEP_LARGE: Duration = Duration::from_secs(30);
/// Change in normalized volume for a single keyboard step.
pub const VOLUME_STEP: f32 = 0.05;

/// Minimum supported playback speed multiplier.
pub const MIN_SPEED: f32 = 0.25;
/// Maximum supported playback speed multiplier.
pub const MAX_SPEED: f32 = 4.0;
/// Step size used by continuous speed sliders.
pub const SPEED_STEP: f32 = 0.05;

/// Clamp a playback speed to `[MIN_SPEED, MAX_SPEED]`, rounding to two decimal
/// places. Non-finite values fall back to `1.0`.
pub fn clamp_speed(rate: f32) -> f32 {
    if !rate.is_finite() {
        return 1.0;
    }
    ((rate.clamp(MIN_SPEED, MAX_SPEED) * 100.0).round()) / 100.0
}

/// Playback rates offered by the built-in speed picker.
pub const SPEEDS: [f32; 9] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0, 4.0];

/// Returns the next or previous preset speed relative to `current`.
pub(crate) fn adjacent_speed(current: f32, faster: bool) -> Option<f32> {
    if faster {
        SPEEDS.into_iter().find(|&rate| rate > current + 1e-4)
    } else {
        SPEEDS.into_iter().rev().find(|&rate| rate < current - 1e-4)
    }
}

/// A playback rate formatted as `1×`, `1.25×` and so on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Speed(pub f32);

impl Speed {
    /// Preset rates in ascending order, wrapped for display in a picker.
    pub const ALL: [Speed; 9] = [
        Speed(0.25),
        Speed(0.5),
        Speed(0.75),
        Speed(1.0),
        Speed(1.25),
        Speed(1.5),
        Speed(2.0),
        Speed(3.0),
        Speed(4.0),
    ];

    /// Return the multiplier to pass to the player.
    pub const fn value(self) -> f32 {
        self.0
    }
}

impl fmt::Display for Speed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let rounded = (self.0 * 100.0).round() / 100.0;
        let formatted = format!("{rounded:.2}");
        let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
        write!(f, "{trimmed}×")
    }
}

/// Formats a media position as `MM:SS`, or `H:MM:SS` for an hour or more.
pub fn format_time(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    let hours = seconds / 3600;
    let minutes = seconds / 60 % 60;
    let seconds = seconds % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

/// Configures the optional built-in control bar. Every control can be hidden
/// individually; disabling `enabled` removes the whole bar.
#[derive(Clone, Debug, PartialEq)]
pub struct Controls {
    /// Show the built-in control bar. Keyboard shortcuts are configured separately.
    pub enabled: bool,
    /// Show the play and pause button.
    pub play_pause: bool,
    /// Show the button for returning to the start.
    pub restart: bool,
    /// Show the scrubber for changing playback position.
    pub seek: bool,
    /// Show elapsed time and the available media duration.
    pub time: bool,
    /// Show the mute button and volume slider.
    pub volume: bool,
    /// Show the playback rate selector.
    pub speed: bool,
    /// Offer the track menu when alternatives are available.
    pub tracks: bool,
    /// Offer chapter, playlist, repeat, frame and file actions.
    pub tools: bool,
    /// Show the playback status label.
    pub status: bool,
    /// Listen for keyboard actions defined by [Self::keymap].
    pub shortcuts: bool,
    /// Show the controls only while the pointer is over the video.
    pub auto_hide: bool,
    /// Show the fullscreen button.
    pub fullscreen: bool,
    /// Show the picture-in-picture button where supported by the host.
    pub picture_in_picture: bool,
    /// Show the statistics toggle.
    pub stats: bool,
    /// Show the settings panel button (continuous speed, options, shortcuts).
    pub settings: bool,
    /// Show timestamp, chapter, and thumbnail preview when hovering the seek bar.
    pub hover_preview: bool,
    /// Enable touch gestures (tap, double-tap seek, swipe seek/volume).
    pub touch_gestures: bool,
    /// Edge of the video used for the control bar.
    pub position: ControlPosition,
    /// Whether the volume slider is inline or in a popup.
    pub volume_style: VolumeStyle,
    /// Fade controls when supported by the backend.
    pub animate: bool,
    /// Width below which secondary controls collapse into the compact layout.
    pub compact_width: f32,
    /// Visual scale applied to the built-in control bar.
    pub scale: f32,
    /// Keyboard bindings used when shortcuts are enabled.
    pub keymap: Keymap,
}

impl Default for Controls {
    fn default() -> Self {
        Self {
            enabled: true,
            play_pause: true,
            restart: true,
            seek: true,
            time: true,
            volume: true,
            speed: true,
            tracks: true,
            tools: true,
            status: false,
            shortcuts: true,
            auto_hide: false,
            fullscreen: false,
            picture_in_picture: false,
            stats: false,
            settings: true,
            hover_preview: true,
            touch_gestures: true,
            position: ControlPosition::Bottom,
            volume_style: VolumeStyle::Inline,
            animate: false,
            compact_width: 460.0,
            scale: 1.0,
            keymap: Keymap::default(),
        }
    }
}

impl Controls {
    /// No control bar at all.
    pub fn hidden() -> Self {
        Self {
            enabled: false,
            shortcuts: false,
            ..Self::default()
        }
    }

    /// Show or hide the bar without changing shortcut settings.
    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Set visibility of the play and pause button.
    pub fn with_play_pause(mut self, visible: bool) -> Self {
        self.play_pause = visible;
        self
    }

    /// Set visibility of the restart button.
    pub fn with_restart(mut self, visible: bool) -> Self {
        self.restart = visible;
        self
    }

    /// Set visibility of the seek slider.
    pub fn with_seek(mut self, visible: bool) -> Self {
        self.seek = visible;
        self
    }

    /// Set visibility of the time display.
    pub fn with_time(mut self, visible: bool) -> Self {
        self.time = visible;
        self
    }

    /// Set visibility of the volume controls.
    pub fn with_volume(mut self, visible: bool) -> Self {
        self.volume = visible;
        self
    }

    /// Set visibility of the playback rate selector.
    pub fn with_speed(mut self, visible: bool) -> Self {
        self.speed = visible;
        self
    }

    /// Show or hide the audio, video and subtitle menu.
    pub fn with_tracks(mut self, visible: bool) -> Self {
        self.tracks = visible;
        self
    }

    /// Set visibility of the playback tools menu.
    pub fn with_tools(mut self, visible: bool) -> Self {
        self.tools = visible;
        self
    }

    /// Set visibility of the playback status.
    pub fn with_status(mut self, visible: bool) -> Self {
        self.status = visible;
        self
    }

    /// Enable or disable keyboard shortcuts independently of the bar.
    pub fn with_shortcuts(mut self, enabled: bool) -> Self {
        self.shortcuts = enabled;
        self
    }

    /// Hide controls when the pointer leaves the video.
    pub fn with_auto_hide(mut self, auto_hide: bool) -> Self {
        self.auto_hide = auto_hide;
        self
    }

    /// Set visibility of the fullscreen button.
    pub fn with_fullscreen(mut self, visible: bool) -> Self {
        self.fullscreen = visible;
        self
    }

    /// Set visibility of the statistics toggle.
    pub fn with_stats(mut self, visible: bool) -> Self {
        self.stats = visible;
        self
    }

    /// Set visibility of the picture-in-picture button.
    pub fn with_picture_in_picture(mut self, visible: bool) -> Self {
        self.picture_in_picture = visible;
        self
    }

    /// Set visibility of the settings panel button.
    pub fn with_settings(mut self, visible: bool) -> Self {
        self.settings = visible;
        self
    }

    /// Enable or disable timeline hover preview (timestamp, chapter, and thumbnail).
    pub fn with_hover_preview(mut self, enabled: bool) -> Self {
        self.hover_preview = enabled;
        self
    }

    /// Enable or disable touch gestures on the video surface.
    pub fn with_touch_gestures(mut self, enabled: bool) -> Self {
        self.touch_gestures = enabled;
        self
    }

    /// Place the control bar at the top or bottom of the video.
    pub fn with_position(mut self, position: ControlPosition) -> Self {
        self.position = position;
        self
    }

    /// Choose an inline or popup volume slider.
    pub fn with_volume_style(mut self, style: VolumeStyle) -> Self {
        self.volume_style = style;
        self
    }

    /// Enable control fades on backends that support them.
    pub fn with_animate(mut self, animate: bool) -> Self {
        self.animate = animate;
        self
    }

    /// Set the compact layout threshold in logical pixels, with a minimum of one.
    pub fn with_compact_width(mut self, width: f32) -> Self {
        self.compact_width = width.max(1.0);
        self
    }

    /// Clamp the control scale to 0.5–2.5. Non-finite values reset it to 1.0.
    pub fn with_scale(mut self, scale: f32) -> Self {
        self.scale = if scale.is_finite() {
            scale.clamp(0.5, 2.5)
        } else {
            1.0
        };
        self
    }

    /// Replace all keyboard bindings without changing whether shortcuts are enabled.
    pub fn with_keymap(mut self, keymap: Keymap) -> Self {
        self.keymap = keymap;
        self
    }
}

/// State applied when the wrapper is built. The default keeps the player's
/// own paused state, volume and rate.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InitialState {
    /// Start playback once the source is open.
    pub playing: bool,
    /// `None` keeps the volume configured on the player.
    pub volume: Option<f32>,
    /// Silence audio on startup while remembering the selected volume.
    pub muted: bool,
    /// `None` keeps the rate configured on the player.
    pub speed: Option<f32>,
    /// Optional seek target to apply when the source opens.
    pub position: Option<Duration>,
}

impl InitialState {
    /// A paused initial state with the player's configured volume and rate.
    pub fn paused() -> Self {
        Self::default()
    }

    /// Start playing as soon as the wrapper is built.
    pub fn playing() -> Self {
        Self {
            playing: true,
            ..Self::default()
        }
    }

    /// Choose whether playback starts automatically.
    pub fn with_playing(mut self, playing: bool) -> Self {
        self.playing = playing;
        self
    }

    /// Set initial volume in the inclusive range 0.0–1.0.
    pub fn with_volume(mut self, volume: f32) -> Self {
        self.volume = Some(volume);
        self
    }

    /// Choose whether to start muted.
    pub fn with_muted(mut self, muted: bool) -> Self {
        self.muted = muted;
        self
    }

    /// Set the initial playback multiplier in the inclusive range 0.25–4.0.
    pub fn with_speed(mut self, speed: f32) -> Self {
        self.speed = Some(speed);
        self
    }

    /// Set an initial position relative to the beginning of the media.
    pub fn with_position(mut self, position: Duration) -> Self {
        self.position = Some(position);
        self
    }

    /// Reject non-finite or out-of-range volume and speed settings.
    pub fn validate(&self) -> Result<(), &'static str> {
        if let Some(volume) = self.volume
            && (!volume.is_finite() || !(0.0..=1.0).contains(&volume))
        {
            return Err("initial volume must be finite and between 0 and 1");
        }
        if let Some(speed) = self.speed
            && (!speed.is_finite() || !(0.25..=4.0).contains(&speed))
        {
            return Err("initial speed must be within 0.25-4.0");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_times() {
        assert_eq!(format_time(Duration::from_secs(75)), "01:15");
        assert_eq!(format_time(Duration::from_secs(3_661)), "1:01:01");
    }

    #[test]
    fn steps_through_preset_speeds() {
        assert_eq!(adjacent_speed(1.0, true), Some(1.25));
        assert_eq!(adjacent_speed(1.0, false), Some(0.75));
        assert_eq!(adjacent_speed(4.0, true), None);
        assert_eq!(adjacent_speed(0.25, false), None);
        assert_eq!(Speed(1.0).to_string(), "1×");
        assert_eq!(Speed(1.25).to_string(), "1.25×");
        assert_eq!(Speed(1.1000001).to_string(), "1.1×");
        assert_eq!(Speed(1.35).to_string(), "1.35×");
        assert_eq!(clamp_speed(0.1), MIN_SPEED);
        assert_eq!(clamp_speed(8.0), MAX_SPEED);
        assert_eq!(clamp_speed(f32::NAN), 1.0);
        assert_eq!(clamp_speed(1.153), 1.15);
    }

    #[test]
    fn keymap_get_set_reset_and_display() {
        let mut keymap = Keymap::default();
        assert_eq!(
            keymap.get(ShortcutBinding::PlayPause).unwrap().to_string(),
            "Space"
        );
        assert_eq!(
            keymap
                .get(ShortcutBinding::SeekForwardLarge)
                .unwrap()
                .to_string(),
            "Shift+→"
        );
        keymap.set(
            ShortcutBinding::PlayPause,
            Some(KeyChord::new(KeyCode::Character('k'))),
        );
        assert_eq!(
            keymap.get(ShortcutBinding::PlayPause).unwrap().to_string(),
            "K"
        );
        keymap.set(ShortcutBinding::Fullscreen, None);
        assert_eq!(keymap.get(ShortcutBinding::Fullscreen), None);
        keymap.reset();
        assert_eq!(keymap, Keymap::default());
        assert_eq!(ShortcutBinding::ALL.len(), 12);
    }

    #[test]
    fn hidden_controls_disable_shortcuts() {
        let hidden = Controls::hidden();
        assert!(!hidden.enabled);
        assert!(!hidden.shortcuts);

        let default = Controls::default();
        assert!(default.enabled);
        assert!(default.play_pause && default.seek && default.volume && default.speed);
        assert!(!default.status);
        assert!(!default.auto_hide);
        assert_eq!(default.scale, 1.0);
        assert_eq!(Controls::default().with_scale(1.5).scale, 1.5);
    }

    #[test]
    fn customization_defaults_and_strings() {
        let controls = Controls::default();
        assert_eq!(controls.position, ControlPosition::Bottom);
        assert_eq!(controls.volume_style, VolumeStyle::Inline);
        assert!(!controls.fullscreen);
        assert!(!controls.stats);
        assert_eq!(controls.keymap.play_pause.key, KeyCode::Space);
        let chinese = crate::Localizer::new(Some("zh-CN".parse().unwrap()));
        assert_eq!(chinese.text("play"), "播放");
        let english = crate::Localizer::new(Some("en".parse().unwrap()));
        assert_eq!(english.text("play"), "Play");
        let overlay = OverlayColors::default();
        assert_eq!(overlay.text, OVERLAY_TEXT);
    }

    #[test]
    fn keymap_can_be_customized() {
        let keymap = Keymap {
            play_pause: KeyChord::new(KeyCode::Character('k')),
            ..Default::default()
        };
        let controls = Controls::default().with_keymap(keymap);
        assert_eq!(controls.keymap.play_pause.key, KeyCode::Character('k'));
        assert!(controls.keymap.seek_forward_large.shift);
        assert_eq!(
            controls
                .keymap
                .action(KeyCode::Character('k'), false, false),
            Some(ShortcutAction::TogglePlay)
        );
        assert_eq!(
            controls.keymap.action(KeyCode::ArrowRight, false, true),
            Some(ShortcutAction::SeekRelative(SEEK_STEP.as_secs() as i64))
        );
        assert_eq!(controls.keymap.action(KeyCode::Space, false, false), None);
    }

    #[test]
    fn initial_state_builders() {
        let state = InitialState::playing()
            .with_volume(0.5)
            .with_muted(true)
            .with_speed(2.0)
            .with_position(Duration::from_secs(5));
        assert!(state.playing);
        assert_eq!(state.volume, Some(0.5));
        assert!(state.muted);
        assert_eq!(state.speed, Some(2.0));
        assert_eq!(state.position, Some(Duration::from_secs(5)));
    }
}

#[cfg(test)]
mod hook_tests {
    use super::*;

    #[test]
    fn player_actions_are_comparable_and_cloneable() {
        let actions = [
            PlayerAction::TogglePlay,
            PlayerAction::ToggleMute,
            PlayerAction::Restart,
            PlayerAction::ToggleFullscreen,
            PlayerAction::TogglePictureInPicture,
            PlayerAction::OpenStats,
            PlayerAction::Retry,
            PlayerAction::RefreshSource,
            PlayerAction::Custom(7),
        ];
        assert!(actions.contains(&PlayerAction::Custom(7)));
        assert_eq!(actions[0].clone(), PlayerAction::TogglePlay);
    }

    #[test]
    fn source_events_exist() {
        let events = [
            PlaybackEvent::RetryRequested,
            PlaybackEvent::SourceRefreshStarted,
            PlaybackEvent::SourceRefreshFailed(HookError::expired("expired token")),
            PlaybackEvent::SourceChanged,
        ];
        assert_eq!(events.len(), 4);
    }
}
