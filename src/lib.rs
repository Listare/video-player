#![warn(missing_docs)]

//! Play local files and network streams with FFmpeg 9. Open a standalone window
//! or embed the player in an egui, iced, or wgpu application.
//!
//! # Quick start
//!
//! Install the FFmpeg 9 development libraries and Vulkan headers. From the
//! repository root, run the example with a local path or a URL supported by FFmpeg.
//!
//! ```sh
//! cargo run --features "egui runner" --example minimal_egui -- video.mp4
//! ```
//!
//! To use the player in your own project, add this entry under `[dependencies]`
//! in `Cargo.toml`. Adjust `path` to point to the root of this repository.
//!
//! ```toml
//! video-player = { path = "../video-player", features = ["egui", "runner"] }
//! ```
//!
//! Save this code as `src/main.rs`. The runner opens a window, selects a decoder,
//! starts playback, and displays the controls.
//!
//! ```no_run
//! # #[cfg(not(all(feature = "egui", feature = "runner")))]
//! # fn main() {}
//! # #[cfg(all(feature = "egui", feature = "runner"))]
//! use video_player::egui::{PlayerRequest, runner};
//!
//! # #[cfg(all(feature = "egui", feature = "runner"))]
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let request = PlayerRequest::new("video.mp4");
//!     runner::run(request, Default::default())?;
//!     Ok(())
//! }
//! ```
//!
//! # Choose a Cargo feature
//!
//! The default audio feature enables output when a backend is selected. Each UI feature enables the underlying
//! player and decoder modules it needs.
//!
//! | Use case | Feature | Entry point |
//! | --- | --- | --- |
//! | Open a standalone egui window | `egui` + `runner` | `egui::runner::run` |
//! | Embed a player in a UI | `egui` or `iced` | `egui::VideoPlayer` or `iced::VideoPlayer` |
//! | Open a standalone iced window / select a shared device | `iced` + `runner` | `iced::runner` |
//! | Render RGBA textures | `wgpu-27` or `wgpu-30` | `wgpu27::Player` or `wgpu30::Player` |
//! | Inspect media or decode frames | `core` | `MediaInput` or `Decoder` |
//!
//! # Playback options
//!
//! Use `PlayerOptions` for audio, volume and buffering. Set `audio: false` to
//! play video without an audio output device.
//!
//! # Decoder selection
//!
//! **Manual.** Pass one `DecodeMethod` to `Player::open_on_device`, for example
//! `DecodeMethod::Readback(HardwareBackend::Cuda)` or `DecodeMethod::Software`.
//! A failed attempt returns an error. If you already own an FFmpeg device,
//! pass it to `MediaInput::prepare_with_device`.
//!
//! **Automatic.** The GUI runners and `SelectionOptions::select_player` try zero-copy, readback,
//! then software. Use `SelectionOptions` to filter candidates. This example
//! allows direct import and software while skipping CPU readback.
//!
//! ```
//! # #[cfg(feature = "egui")]
//! # {
//! use video_player::egui::{PlayerOptions, PlayerRequest, SelectionOptions};
//!
//! let request = PlayerRequest::new("video.mp4")
//!     .options(PlayerOptions { audio: false, ..Default::default() })
//!     .selection(SelectionOptions { readback: false, ..Default::default() });
//! # assert!(!request.selection.readback && request.selection.software);
//! # }
//! ```
//!
//! Enable `tracing` to forward logs to your application's subscriber.
//! Run `cargo doc --all-features --no-deps --open` to browse all modules and examples.

#[cfg(feature = "core")]
#[doc(inline)]
pub use video_player_core::*;

#[cfg(any(feature = "egui", feature = "iced"))]
pub mod ui {
    //! Controls, shortcuts, icons and events shared by both frontends.
    //! The same types are also available under each enabled frontend's module.
    //!
    //! ```
    //! use video_player::ui::Controls;
    //!
    //! let controls = Controls::default().with_restart(false);
    //! # #[cfg(feature = "egui")]
    //! let egui_player = video_player::egui::VideoPlayer::builder().controls(controls.clone());
    //! # #[cfg(feature = "iced")]
    //! let iced_player = video_player::iced::VideoPlayer::builder().controls(controls);
    //! ```
    #[doc(inline)]
    pub use video_player_ui::control;
    #[doc(inline)]
    pub use video_player_ui::{
        ControlPosition, Controls, Icon, InitialState, KeyChord, KeyCode, Keymap, MAX_SPEED,
        MIN_SPEED, OverlayColors, Palette, PlaybackEvent, PlaybackState, PlaybackStatusKind,
        PlayerAction, PlayerTheme, PreviewFrame, Rgb, SEEK_STEP, SEEK_STEP_LARGE, SPEED_STEP,
        SPEEDS, ShortcutAction, ShortcutBinding, Speed, TouchAction, TouchFeedback,
        TouchGestureRecognizer, TouchPhase, VOLUME_STEP, VolumeStyle, clamp_speed, format_time,
    };
}

#[cfg(feature = "egui")]
pub mod egui {
    //! Play video in egui 0.38 using [crate::wgpu30]. See [crate::ui] for controls, events and icons.
    //!
    //! # Embed a player in an existing UI
    //!
    //! Enable `egui` and use the same device and queue as your `egui-wgpu` renderer.
    //! If you own the window, use [surface_config] to choose the render target.
    //! Pass its target format to both the egui renderer and the surface texture view
    //! so translucent overlays blend in the same color space as the built-in runner.
    //! Create the [VideoPlayer] once and store it in your application state.
    //!
    //! ```no_run
    //! use video_player::egui::{VideoPlayer, Error};
    //!
    //! fn open(device: &wgpu::Device, queue: &wgpu::Queue) -> Result<VideoPlayer, Error> {
    //!     VideoPlayer::builder()
    //!         .source("video.mp4")
    //!         .device(device, queue)
    //!         .autoplay(true)
    //!         .build()
    //! }
    //! ```
    //!
    //! Call [VideoPlayer::ui] on each UI pass. It advances playback, draws the
    //! controls, and requests repaints as needed.
    //!
    //! ```no_run
    //! # use video_player::egui::{VideoPlayer, Error};
    //! # fn draw(video: &mut VideoPlayer, ui: &mut egui::Ui, renderer: &mut egui_wgpu::Renderer) -> Result<(), Error> {
    //! video.ui(ui, renderer)?;
    //! # Ok(())
    //! # }
    //! ```
    //!
    //! For a standalone window, enable `egui` and `runner` and follow the [quick start](crate).

    #[doc(inline)]
    pub use video_player_egui::api::*;
    #[doc(hidden)]
    pub use video_player_egui::*;
}

#[cfg(feature = "iced")]
pub mod iced {
    //! Play video in iced 0.14 using [crate::wgpu27]. See [crate::ui] for controls, events and icons.
    //!
    //! # Embed a player in an existing application
    //!
    //! Enable `iced` and use iced's wgpu renderer. If you supply only a video
    //! source, the widget obtains the device when iced first draws it.
    //!
    //! ```no_run
    //! use iced::{Element, Fill, Subscription};
    //! use video_player::iced::{Error, VideoMessage, VideoPlayer};
    //!
    //! fn open() -> Result<VideoPlayer, Error> {
    //!     VideoPlayer::builder().source("video.mp4").autoplay(true).build()
    //! }
    //!
    //! fn update(video: &mut VideoPlayer, message: VideoMessage) {
    //!     if let Err(error) = video.update(message) {
    //!         eprintln!("{error}");
    //!     }
    //! }
    //!
    //! fn subscription(video: &VideoPlayer) -> Subscription<VideoMessage> {
    //!     video.subscription()
    //! }
    //!
    //! fn view(video: &VideoPlayer) -> Element<'_, VideoMessage> {
    //!     video.view(Fill, Fill)
    //! }
    //! ```
    //!
    //! Store the player returned by `open()` in your application state and register
    //! `subscription` with iced. If your application has its own message enum, call
    //! `.map(Message::Video)` on both the view and the subscription, then forward
    //! the video messages to [VideoPlayer::update].
    //!
    //! Run the standalone example to see how `iced` + `runner` shares the GPU device with iced.
    //!
    //! ```sh
    //! cargo run --features "iced runner" --example minimal_iced -- video.mp4
    //! ```

    #[doc(inline)]
    pub use video_player_iced::api::*;
    #[doc(hidden)]
    pub use video_player_iced::*;
}

#[cfg(feature = "wgpu-27")]
pub mod wgpu27 {
    //! Play video on an existing wgpu 27 device. See the crate root for shared playback options.
    //!
    //! # Render video textures
    //!
    //! Enable `wgpu-27` and pass your device and its queue to [Player::open_on_device].
    //! This example explicitly selects software. For automatic fallback on an
    //! existing renderer, use [SelectionOptions::select_on_device].
    //! The player starts paused. Call [Player::play] to start playback.
    //!
    //! ```no_run
    //! # use wgpu27 as wgpu;
    //! use video_player::wgpu27::{DecodeMethod, Error, Player, VideoFrame};
    //!
    //! fn open(device: &wgpu::Device, queue: &wgpu::Queue) -> Result<Player, Error> {
    //!     let mut player = Player::open_on_device(
    //!         "video.mp4", device, queue, DecodeMethod::Software, Default::default(),
    //!     )?;
    //!     player.play();
    //!     Ok(player)
    //! }
    //!
    //! fn redraw(player: &mut Player, current: &mut Option<VideoFrame>) -> Result<(), Error> {
    //!     if let Some(frame) = player.update()? {
    //!         *current = Some(frame);
    //!     }
    //!     Ok(())
    //! }
    //! ```
    //!
    //! Call `redraw` in your render loop and draw the [VideoFrame::texture] stored
    //! in `current`. When [Player::update] returns `None`, keep displaying the previous
    //! frame. Hold on to the entire [VideoFrame] while it is visible. The player
    //! can reuse the texture as soon as you drop the frame.

    #[doc(inline)]
    pub use video_player_wgpu_27::api::*;
    #[doc(hidden)]
    pub use video_player_wgpu_27::*;
}

#[cfg(feature = "wgpu-30")]
pub mod wgpu30 {
    //! Play video on an existing wgpu 30 device. See the crate root for shared playback options.
    //!
    //! # Render video textures
    //!
    //! Enable `wgpu-30` and pass your device and its queue to [Player::open_on_device].
    //! This example explicitly selects software. For automatic fallback on an
    //! existing renderer, use [SelectionOptions::select_on_device].
    //! The player starts paused. Call [Player::play] to start playback.
    //!
    //! ```no_run
    //! use video_player::wgpu30::{DecodeMethod, Error, Player, VideoFrame};
    //! use wgpu;
    //!
    //! fn open(device: &wgpu::Device, queue: &wgpu::Queue) -> Result<Player, Error> {
    //!     let mut player = Player::open_on_device(
    //!         "video.mp4", device, queue, DecodeMethod::Software, Default::default(),
    //!     )?;
    //!     player.play();
    //!     Ok(player)
    //! }
    //!
    //! fn redraw(player: &mut Player, current: &mut Option<VideoFrame>) -> Result<(), Error> {
    //!     if let Some(frame) = player.update()? {
    //!         *current = Some(frame);
    //!     }
    //!     Ok(())
    //! }
    //! ```
    //!
    //! Call `redraw` in your render loop and draw the [VideoFrame::texture] stored
    //! in `current`. When [Player::update] returns `None`, keep displaying the previous
    //! frame. Hold on to the entire [VideoFrame] while it is visible. The player
    //! can reuse the texture as soon as you drop the frame.

    #[doc(inline)]
    pub use video_player_wgpu_30::api::*;
    #[doc(hidden)]
    pub use video_player_wgpu_30::*;
}

// Preserve the historical root imports when exactly one backend is selected.
#[cfg(all(feature = "wgpu-27", not(feature = "wgpu-30")))]
#[doc(hidden)]
pub use video_player_wgpu_27::*;
#[cfg(all(feature = "wgpu-30", not(feature = "wgpu-27")))]
#[doc(hidden)]
pub use video_player_wgpu_30::*;
