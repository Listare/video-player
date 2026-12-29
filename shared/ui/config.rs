//! GUI-independent configuration shared by the egui and iced wrappers.

use std::{fmt, time::Duration};

use crate::HookError;

/// Selects one of the built-in palettes. Controls use the fixed dark overlay
/// palette in both themes, matching the look of the reference application.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlayerTheme {
    #[default]
    Dark,
    Light,
}

/// An opaque RGB color stored as bytes so both GUI backends can convert it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

pub const fn rgb(hex: u32) -> Rgb {
    Rgb {
        r: ((hex >> 16) & 0xff) as u8,
        g: ((hex >> 8) & 0xff) as u8,
        b: (hex & 0xff) as u8,
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub base: Rgb,
    pub surface: Rgb,
    pub raised: Rgb,
    pub line: Rgb,
    pub video: Rgb,
    pub text: Rgb,
    pub dim: Rgb,
    pub accent: Rgb,
    pub accent_hover: Rgb,
    pub on_accent: Rgb,
    pub live: Rgb,
    pub gold: Rgb,
    pub selected: Rgb,
}

const DARK: Palette = Palette {
    base: rgb(0x171819),
    surface: rgb(0x202122),
    raised: rgb(0x303234),
    line: rgb(0x383a3c),
    video: rgb(0x080909),
    text: rgb(0xf1f1ef),
    dim: rgb(0xb1b3b5),
    accent: rgb(0xb5cced),
    accent_hover: rgb(0xf1f1ef),
    on_accent: rgb(0x080909),
    live: rgb(0xf78b8e),
    gold: rgb(0xe6ba82),
    selected: rgb(0x2a323f),
};

const LIGHT: Palette = Palette {
    base: rgb(0xedeff2),
    surface: rgb(0xffffff),
    raised: rgb(0xe8eaee),
    line: rgb(0xd3d7dd),
    video: rgb(0xedeff2),
    text: rgb(0x1c1e21),
    dim: rgb(0x666c75),
    accent: rgb(0x3d6fa8),
    accent_hover: rgb(0x2f5c8f),
    on_accent: rgb(0xffffff),
    live: rgb(0xd94a4e),
    gold: rgb(0x9a6a1f),
    selected: rgb(0xe4edf9),
};

pub fn palette(theme: PlayerTheme) -> &'static Palette {
    match theme {
        PlayerTheme::Dark => &DARK,
        PlayerTheme::Light => &LIGHT,
    }
}

pub const OVERLAY_BG: Rgb = rgb(0x141516);
pub const OVERLAY_BAR: Rgb = rgb(0x0a0d0f);
pub const OVERLAY_TEXT: Rgb = rgb(0xf1f1ef);
pub const OVERLAY_DIM: Rgb = rgb(0x8a8d92);
pub const OVERLAY_LINE: Rgb = rgb(0x383a3c);
pub const OVERLAY_HOVER: Rgb = rgb(0x3a3d42);
/// Opacity of the bottom control bar background, in the 0-255 range.
pub const OVERLAY_BAR_ALPHA: u8 = 158;

/// Overlay control colors. The control bar uses a fixed dark overlay by
/// default to match the reference application; applications may override it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverlayColors {
    pub bg: Rgb,
    pub bar: Rgb,
    pub text: Rgb,
    pub dim: Rgb,
    pub line: Rgb,
    pub hover: Rgb,
    /// Opacity of the control bar background, in the 0-255 range.
    pub bar_alpha: u8,
}

pub const OVERLAY: OverlayColors = OverlayColors {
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

/// Localizable UI text. Both GUI backends expose the same fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Strings {
    pub play: String,
    pub pause: String,
    pub replay: String,
    pub restart: String,
    pub mute: String,
    pub unmute: String,
    pub fullscreen: String,
    pub exit_fullscreen: String,
    pub picture_in_picture: String,
    pub stats: String,
    pub retry: String,
    pub volume: String,
    pub speed: String,
    pub opening: String,
    pub refreshing_source: String,
    pub error_title: String,
    pub buffering: String,
    pub status_paused: String,
    pub status_buffering: String,
    pub status_playing: String,
    pub status_seeking: String,
    pub status_finished: String,
    pub status_failed: String,
}

impl Strings {
    pub fn english() -> Self {
        Self {
            play: "Play".into(),
            pause: "Pause".into(),
            replay: "Replay".into(),
            restart: "Restart".into(),
            mute: "Mute".into(),
            unmute: "Unmute".into(),
            fullscreen: "Fullscreen".into(),
            exit_fullscreen: "Exit fullscreen".into(),
            picture_in_picture: "Picture in picture".into(),
            stats: "Playback info".into(),
            retry: "Retry".into(),
            volume: "Volume".into(),
            speed: "Speed".into(),
            opening: "Opening video…".into(),
            refreshing_source: "Refreshing video source…".into(),
            error_title: "Unable to play video".into(),
            buffering: "Buffering…".into(),
            status_paused: "Paused".into(),
            status_buffering: "Buffering".into(),
            status_playing: "Playing".into(),
            status_seeking: "Seeking".into(),
            status_finished: "Ended".into(),
            status_failed: "Failed".into(),
        }
    }

    pub fn chinese() -> Self {
        Self {
            play: "播放".into(),
            pause: "暂停".into(),
            replay: "重播".into(),
            restart: "重新播放".into(),
            mute: "静音".into(),
            unmute: "取消静音".into(),
            fullscreen: "全屏".into(),
            exit_fullscreen: "退出全屏".into(),
            picture_in_picture: "画中画".into(),
            stats: "播放信息".into(),
            retry: "重试".into(),
            volume: "音量".into(),
            speed: "倍速".into(),
            opening: "正在打开视频…".into(),
            refreshing_source: "正在刷新视频地址…".into(),
            error_title: "无法播放视频".into(),
            buffering: "缓冲中…".into(),
            status_paused: "已暂停".into(),
            status_buffering: "缓冲中".into(),
            status_playing: "播放中".into(),
            status_seeking: "定位中".into(),
            status_finished: "已结束".into(),
            status_failed: "播放失败".into(),
        }
    }
}

impl Default for Strings {
    fn default() -> Self {
        Self::english()
    }
}

/// Where the default control bar is drawn over the video.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ControlPosition {
    #[default]
    Bottom,
    Top,
}

/// How the volume slider is presented when the volume control is enabled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VolumeStyle {
    #[default]
    Inline,
    Popup,
}

/// Configurable key used by the built-in shortcut map.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum KeyCode {
    Space,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    ArrowDown,
    Home,
    OpenBracket,
    CloseBracket,
    Digit0,
    Character(char),
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub struct KeyChord {
    pub key: KeyCode,
    pub shift: bool,
}

impl KeyChord {
    pub const fn new(key: KeyCode) -> Self {
        Self { key, shift: false }
    }

    pub const fn with_shift(key: KeyCode) -> Self {
        Self { key, shift: true }
    }
}

/// Keyboard bindings used when `Controls.shortcuts` is enabled.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct Keymap {
    pub play_pause: KeyChord,
    pub seek_backward: KeyChord,
    pub seek_forward: KeyChord,
    pub seek_backward_large: KeyChord,
    pub seek_forward_large: KeyChord,
    pub volume_up: KeyChord,
    pub volume_down: KeyChord,
    pub speed_down: KeyChord,
    pub speed_up: KeyChord,
    pub reset_speed: KeyChord,
    pub restart: KeyChord,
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
    TogglePlay,
    SeekRelative(i64),
    AdjustVolume(f32),
    SpeedStep(bool),
    SetSpeed(f32),
    Restart,
    ToggleFullscreen,
}

impl Keymap {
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
    pub status: PlaybackStatusKind,
    pub position: Duration,
    pub duration: Option<Duration>,
    pub speed: f32,
    pub volume: f32,
    pub muted: bool,
    pub video_buffered: Duration,
    pub audio_buffered: Option<Duration>,
    pub finished: bool,
    pub delivered_video_frames: u64,
    /// Average delivered-frame rate since the player was opened.
    pub fps: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaybackStatusKind {
    Paused,
    Buffering,
    Playing,
    Seeking,
    Finished,
    Failed,
}

/// Shared high-level playback actions that can be dispatched by built-in
/// controls or application hooks.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub enum PlayerAction {
    TogglePlay,
    ToggleMute,
    Restart,
    ToggleFullscreen,
    TogglePictureInPicture,
    OpenStats,
    Retry,
    RefreshSource,
    Custom(u32),
}

/// Events emitted by a player component for applications and custom UIs.
#[derive(Clone, Debug, PartialEq)]
pub enum PlaybackEvent {
    StatusChanged(PlaybackStatusKind),
    Finished,
    Failed(HookError),
    RetryRequested,
    SourceRefreshStarted,
    SourceRefreshFailed(HookError),
    SourceChanged,
}

pub const SEEK_STEP: Duration = Duration::from_secs(5);
pub const SEEK_STEP_LARGE: Duration = Duration::from_secs(30);
pub const VOLUME_STEP: f32 = 0.05;

/// Playback rates offered by the built-in speed picker.
pub const SPEEDS: [f32; 9] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0, 4.0];

/// Returns the next or previous preset speed relative to `current`.
pub fn adjacent_speed(current: f32, faster: bool) -> Option<f32> {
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

    pub const fn value(self) -> f32 {
        self.0
    }
}

impl fmt::Display for Speed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}×", self.0)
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
    pub enabled: bool,
    pub play_pause: bool,
    pub restart: bool,
    pub seek: bool,
    pub time: bool,
    pub volume: bool,
    pub speed: bool,
    pub status: bool,
    pub shortcuts: bool,
    /// Show the controls only while the pointer is over the video.
    pub auto_hide: bool,
    pub fullscreen: bool,
    pub picture_in_picture: bool,
    pub stats: bool,
    pub position: ControlPosition,
    pub volume_style: VolumeStyle,
    /// Fade controls when supported by the backend.
    pub animate: bool,
    /// Width below which secondary controls collapse into the compact layout.
    pub compact_width: f32,
    /// Visual scale applied to the built-in control bar.
    pub scale: f32,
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
            status: false,
            shortcuts: true,
            auto_hide: false,
            fullscreen: false,
            picture_in_picture: false,
            stats: false,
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

    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn with_play_pause(mut self, visible: bool) -> Self {
        self.play_pause = visible;
        self
    }

    pub fn with_restart(mut self, visible: bool) -> Self {
        self.restart = visible;
        self
    }

    pub fn with_seek(mut self, visible: bool) -> Self {
        self.seek = visible;
        self
    }

    pub fn with_time(mut self, visible: bool) -> Self {
        self.time = visible;
        self
    }

    pub fn with_volume(mut self, visible: bool) -> Self {
        self.volume = visible;
        self
    }

    pub fn with_speed(mut self, visible: bool) -> Self {
        self.speed = visible;
        self
    }

    pub fn with_status(mut self, visible: bool) -> Self {
        self.status = visible;
        self
    }

    pub fn with_shortcuts(mut self, enabled: bool) -> Self {
        self.shortcuts = enabled;
        self
    }

    pub fn with_auto_hide(mut self, auto_hide: bool) -> Self {
        self.auto_hide = auto_hide;
        self
    }

    pub fn with_fullscreen(mut self, visible: bool) -> Self {
        self.fullscreen = visible;
        self
    }

    pub fn with_stats(mut self, visible: bool) -> Self {
        self.stats = visible;
        self
    }

    pub fn with_picture_in_picture(mut self, visible: bool) -> Self {
        self.picture_in_picture = visible;
        self
    }

    pub fn with_position(mut self, position: ControlPosition) -> Self {
        self.position = position;
        self
    }

    pub fn with_volume_style(mut self, style: VolumeStyle) -> Self {
        self.volume_style = style;
        self
    }

    pub fn with_animate(mut self, animate: bool) -> Self {
        self.animate = animate;
        self
    }

    pub fn with_compact_width(mut self, width: f32) -> Self {
        self.compact_width = width.max(1.0);
        self
    }

    pub fn with_scale(mut self, scale: f32) -> Self {
        self.scale = if scale.is_finite() {
            scale.clamp(0.5, 2.5)
        } else {
            1.0
        };
        self
    }

    pub fn with_keymap(mut self, keymap: Keymap) -> Self {
        self.keymap = keymap;
        self
    }
}

/// State applied when the wrapper is built. The default keeps the player's
/// own paused state, volume and rate.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InitialState {
    pub playing: bool,
    /// `None` keeps the volume configured on the player.
    pub volume: Option<f32>,
    pub muted: bool,
    /// `None` keeps the rate configured on the player.
    pub speed: Option<f32>,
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

    pub fn with_playing(mut self, playing: bool) -> Self {
        self.playing = playing;
        self
    }

    pub fn with_volume(mut self, volume: f32) -> Self {
        self.volume = Some(volume);
        self
    }

    pub fn with_muted(mut self, muted: bool) -> Self {
        self.muted = muted;
        self
    }

    pub fn with_speed(mut self, speed: f32) -> Self {
        self.speed = Some(speed);
        self
    }

    pub fn with_position(mut self, position: Duration) -> Self {
        self.position = Some(position);
        self
    }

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
        let strings = Strings::chinese();
        assert_eq!(strings.play, "播放");
        assert_eq!(Strings::default().play, "Play");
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
