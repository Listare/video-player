//! iced-driven player. The library's `VideoPlayer` owns playback, decoding
//! ticks, repaint scheduling and the optional control overlay, while the
//! bundled runner selects the decode device and shares it with iced.
//!
//! ```sh
//! cargo run --features "iced-runner tracing" --example iced_player -- video.mp4
//! ```

#[path = "support/niri.rs"]
mod niri;

use backend::{HardwareAcceleration, HardwareBackend, InputOptions, PlayerOptions};
use clap::{
    Parser,
    builder::{PossibleValuesParser, TypedValueParser},
};
use iced::{
    Center, Element, Fill, Subscription, Task,
    widget::{button, column, container, text},
    window,
};
use std::path::PathBuf;
use tracing::{info, warn};
use video_player::iced::{
    AutoDecodeOptions, Controls, DecoderCandidate, Error as PlayerError, Icon, InitialState,
    OpenedPlayer, PlaybackStatusKind, PlayerAction, PlayerRequest, PlayerTheme, SelectionHooks,
    Strings, VideoMessage, VideoPlayer, format_time, runner,
};
use video_player::wgpu27 as backend;

fn parse_hw_backend(s: &str) -> Result<HardwareBackend, String> {
    Ok(match s {
        "auto" => HardwareBackend::Auto,
        "vulkan" => HardwareBackend::Vulkan,
        "vaapi" => HardwareBackend::Vaapi,
        "d3d12" => HardwareBackend::D3d12,
        _ => return Err("--hw-backend expects auto, vulkan, vaapi or d3d12".into()),
    })
}

fn parse_header(input: &str) -> Result<(String, String), String> {
    let (name, value) = input
        .split_once(':')
        .ok_or("expected a field in NAME: VALUE form")?;
    Ok((name.to_owned(), value.trim_matches([' ', '\t']).to_owned()))
}

fn parse_option(input: &str) -> Result<(String, String), String> {
    let (name, value) = input
        .split_once('=')
        .ok_or("expected an option in NAME=VALUE form")?;
    let name = name.trim();
    if name.is_empty() {
        return Err("expected an option in NAME=VALUE form".into());
    }
    Ok((name.to_owned(), value.to_owned()))
}

struct LogSelection;

impl SelectionHooks for LogSelection {
    fn on_attempt_failed(&mut self, candidate: &DecoderCandidate<'_>, error: &PlayerError) {
        warn!(
            adapter = %candidate.info.name,
            method = ?candidate.method,
            %error,
            "selection hook: decoder attempt failed"
        );
    }

    fn on_selected(&mut self, candidate: &DecoderCandidate<'_>, opened: &OpenedPlayer) {
        info!(
            adapter = %candidate.info.name,
            method = ?candidate.method,
            path = ?opened.decode_path(),
            "selection hook: decoder selected"
        );
    }
}

#[derive(Parser)]
#[command(
    after_help = "Controls: Space play/pause · ↑/↓ volume · [/] speed · 0 reset speed · ←/→ seek 5s · Shift+←/→ seek 30s · Home restart · Esc quit"
)]
struct Cli {
    /// Local media path or FFmpeg URL, such as https://example.com/video.mp4.
    source: PathBuf,
    /// HTTP Referer field.
    #[arg(long, value_name = "URL")]
    referer: Option<String>,
    /// HTTP User-Agent field.
    #[arg(long, value_name = "AGENT")]
    user_agent: Option<String>,
    /// Additional HTTP header, repeat for each field.
    #[arg(long = "header", value_name = "NAME: VALUE", value_parser = parse_header)]
    headers: Vec<(String, String)>,
    /// Additional FFmpeg input option, repeat for each option, such as probesize=4194304.
    #[arg(long = "option", value_name = "NAME=VALUE", value_parser = parse_option)]
    ffmpeg_options: Vec<(String, String)>,
    #[arg(long)]
    mute: bool,
    /// Try hardware decoders only, allowing GPU readback.
    #[arg(long, group = "acceleration")]
    require_hardware: bool,
    /// Try only hardware paths that can import the decoded frame directly.
    #[arg(long, group = "acceleration")]
    require_zero_copy: bool,
    /// Restrict hardware attempts to the selected backend.
    #[arg(long, default_value = "auto", value_parser = PossibleValuesParser::new(["auto", "vulkan", "vaapi", "d3d12"]).map(|s| parse_hw_backend(&s).unwrap()))]
    hw_backend: HardwareBackend,
    /// Try software decoding only.
    #[arg(long, group = "acceleration")]
    software: bool,
    /// Automatically choose the decode device/GPU and switch when performance drops.
    #[arg(long)]
    auto_decode: bool,
    /// Minimum delivered FPS for automatic decode mode.
    #[arg(long, requires = "auto_decode")]
    auto_min_fps: Option<f32>,
}

fn main() -> iced::Result {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();
    let args = Cli::parse();
    let media = InputOptions {
        options: args.ffmpeg_options,
        referer: args.referer,
        user_agent: args.user_agent,
        headers: args.headers,
    };
    let options = PlayerOptions {
        hardware: if args.require_hardware {
            HardwareAcceleration::RequireHardware
        } else if args.require_zero_copy {
            HardwareAcceleration::Required
        } else if args.software {
            HardwareAcceleration::Disabled
        } else {
            HardwareAcceleration::Preferred
        },
        hardware_backend: args.hw_backend,
        audio: !args.mute,
        auto_decode: args.auto_decode.then(|| {
            let mut auto = AutoDecodeOptions::default();
            if let Some(min_fps) = args.auto_min_fps {
                auto.min_fps = min_fps;
            }
            auto
        }),
        ..Default::default()
    };
    let request = PlayerRequest::new(args.source)
        .media(media)
        .options(options);
    runner::run_with_hooks(request, LogSelection, || {
        iced::daemon(App::boot, App::update, App::view)
            .title(App::title)
            .subscription(App::subscription)
            .theme(|_: &App, _| iced::Theme::Dark)
            .run()
    })
}

struct App {
    video: Option<VideoPlayer>,
    error: Option<String>,
    frames: u64,
    main_window: Option<window::Id>,
    pip_window: Option<window::Id>,
}

#[derive(Debug, Clone)]
enum Message {
    Poll,
    Video(VideoMessage),
    Quit,
    Noop,
    PipOpened,
    ClosePip,
    WindowCloseRequested(window::Id),
}

impl App {
    fn boot() -> (Self, Task<Message>) {
        let (id, open) = window::open(window::Settings {
            size: iced::Size::new(1100.0, 660.0),
            ..Default::default()
        });
        (
            Self {
                video: None,
                error: None,
                frames: 0,
                main_window: Some(id),
                pip_window: None,
            },
            open.map(|_| Message::Noop),
        )
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Poll => self.poll(),
            Message::Video(message) => {
                let fullscreen = matches!(
                    message,
                    VideoMessage::ToggleFullscreen
                        | VideoMessage::Action(PlayerAction::ToggleFullscreen)
                );
                let mini_toggle = matches!(
                    message,
                    VideoMessage::Action(PlayerAction::TogglePictureInPicture)
                );
                let custom_refresh =
                    matches!(message, VideoMessage::Action(PlayerAction::Custom(1)));
                if let Some(video) = &mut self.video {
                    if let Err(error) = video.update(message) {
                        warn!("Playback failed: {error}");
                    }
                    if custom_refresh && let Err(error) = video.refresh_source() {
                        warn!("Refresh source failed: {error}");
                    }
                    for event in video.take_events() {
                        info!(?event, "Playback event");
                    }
                    if let Some(info) = video.info() {
                        self.frames = info.delivered_video_frames;
                    }
                }
                if fullscreen {
                    return window::latest().then(|window| match window {
                        Some(id) => video_player::iced::toggle_fullscreen(id),
                        None => Task::none(),
                    });
                }
                if mini_toggle {
                    return self.toggle_pip();
                }
            }
            Message::Quit => return iced::exit(),
            Message::Noop => {}
            Message::PipOpened => {
                if niri::is_niri() {
                    niri::compact_async(true, 480.0, 270.0, Some("PiP"));
                }
            }
            Message::ClosePip => {
                if let Some(id) = self.pip_window.take() {
                    return window::close::<Message>(id);
                }
            }
            Message::WindowCloseRequested(id) => {
                if Some(id) == self.pip_window {
                    self.pip_window = None;
                    warn!(%id, "Picture-in-picture window closed");
                } else if Some(id) == self.main_window {
                    return iced::exit();
                }
            }
        }
        Task::none()
    }

    fn toggle_pip(&mut self) -> Task<Message> {
        if let Some(id) = self.pip_window.take() {
            return window::close::<Message>(id);
        }
        let settings = window::Settings {
            size: iced::Size::new(480.0, 270.0),
            decorations: false,
            level: iced::window::Level::AlwaysOnTop,
            position: iced::window::Position::SpecificWith(|window, monitor| {
                iced::Point::new(
                    (monitor.width - window.width - 24.0).max(0.0),
                    (monitor.height - window.height - 24.0).max(0.0),
                )
            }),
            ..Default::default()
        };
        let (id, open) = window::open(settings);
        self.pip_window = Some(id);
        open.map(|_| Message::PipOpened)
    }

    fn poll(&mut self) {
        if self.video.is_some() || self.error.is_some() {
            return;
        }
        let Some(prepared) = runner::take_player() else {
            return;
        };
        match prepared {
            Ok(player) => match VideoPlayer::builder()
                .player(player)
                .retry_source(runner::request().expect("runner request"))
                .initial_state(InitialState::playing())
                .controls(
                    Controls::default()
                        .with_status(true)
                        .with_fullscreen(true)
                        .with_picture_in_picture(true)
                        .with_stats(true),
                )
                .theme(PlayerTheme::Dark)
                .strings(Strings::chinese())
                .custom_action(Icon::Settings, "重载源", PlayerAction::Custom(1))
                .stats_provider(|state, _info, _video| vec![format!("hook fps {:.1}", state.fps)])
                .build()
            {
                Ok(video) => self.video = Some(video),
                Err(error) => self.error = Some(error.to_string()),
            },
            Err(error) => self.error = Some(error),
        }
    }

    fn subscription(&self) -> Subscription<Message> {
        let close = window::close_requests().map(Message::WindowCloseRequested);
        let base = if let Some(video) = &self.video {
            video.subscription().map(Message::Video)
        } else if self.error.is_some() {
            Subscription::none()
        } else {
            window::frames().map(|_| Message::Poll)
        };
        Subscription::batch([base, close])
    }

    fn title(&self, window: window::Id) -> String {
        if Some(window) == self.pip_window {
            return "video-player — PiP".into();
        }
        let Some(video) = &self.video else {
            return "video-player — iced".into();
        };
        let Some(state) = video.state() else {
            return "video-player — iced".into();
        };
        let strings = video.strings();
        let status = match state.status {
            PlaybackStatusKind::Paused => &strings.status_paused,
            PlaybackStatusKind::Buffering => &strings.status_buffering,
            PlaybackStatusKind::Playing => &strings.status_playing,
            PlaybackStatusKind::Seeking => &strings.status_seeking,
            PlaybackStatusKind::Finished => &strings.status_finished,
            PlaybackStatusKind::Failed => &strings.status_failed,
        };
        let position = state
            .duration
            .map_or(state.position, |end| state.position.min(end));
        let total = state.duration.map_or_else(|| "--:--".into(), format_time);
        let volume = if state.muted {
            "Vol 0%".to_owned()
        } else {
            format!("Vol {:.0}%", state.volume * 100.0)
        };
        format!(
            "video-player — iced — {status} · {} / {total} · {volume} · {}×",
            format_time(position),
            state.speed
        )
    }

    fn view(&self, window: window::Id) -> Element<'_, Message, iced::Theme, runner::Renderer> {
        if let Some(error) = &self.error {
            return container(
                column![
                    text("Unable to start playback").size(22),
                    text(error.clone()).size(14),
                    button("Quit").on_press(Message::Quit),
                ]
                .spacing(10)
                .align_x(Center),
            )
            .center(Fill)
            .padding(30)
            .into();
        }
        if self.pip_window.is_some() {
            if Some(window) == self.pip_window {
                if let Some(video) = &self.video {
                    return container(video.view(Fill, Fill).map(Message::Video))
                        .width(Fill)
                        .height(Fill)
                        .into();
                }
                return container(text("Opening picture-in-picture…").size(16))
                    .center(Fill)
                    .into();
            }
            return container(
                column![
                    text("视频正在画中画小窗播放").size(20),
                    button("返回主窗口").on_press(Message::ClosePip),
                ]
                .spacing(12)
                .align_x(Center),
            )
            .center(Fill)
            .padding(30)
            .into();
        }
        if let Some(video) = &self.video {
            return container(video.view(Fill, Fill).map(Message::Video))
                .width(Fill)
                .height(Fill)
                .into();
        }
        container(text("Opening video…").size(18))
            .center(Fill)
            .into()
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if self.frames > 0 {
            info!("Presented {} frames", self.frames);
        }
    }
}
