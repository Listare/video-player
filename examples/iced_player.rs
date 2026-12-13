//! iced-driven player. The UI is built with iced widgets and the video is
//! displayed by the library's `video_player::iced::VideoWidget`.
//!
//! The compositor creates the iced renderer on the device selected for decoding.
//!
//! ```sh
//! cargo run --features "iced tracing" --example iced_player -- video.mp4
//! ```

#[path = "iced_player/compositor.rs"]
mod compositor;
mod support;

use clap::{
    Parser,
    builder::{PossibleValuesParser, TypedValueParser},
};
use iced::{
    Center, Element, Fill, Subscription, Task, Widget,
    keyboard::{self, Key, key::Named},
    widget::{button, column, container, row, slider, text},
    window,
};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tracing::{info, warn};
use video_player::iced::VideoWidget;
use video_player::{HardwareAcceleration, HardwareBackend, InputOptions, Player, PlayerOptions};

const SPEEDS: [f32; 9] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0, 4.0];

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
}

fn main() -> iced::Result {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();
    let args = Cli::parse();
    let source = args.source;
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
        ..Default::default()
    };
    let input = compositor::Input {
        source: source.clone(),
        media,
        options,
    };
    compositor::run(input, || {
        iced::application(
            move || App::new(&source, options.audio),
            App::update,
            App::view,
        )
        .title(App::title)
        .subscription(App::subscription)
        .theme(|_: &App| iced::Theme::Dark)
        .window(window::Settings {
            size: iced::Size::new(1100.0, 660.0),
            ..Default::default()
        })
        .run()
    })
}

struct App {
    video: VideoWidget,
    player: Option<Player>,
    error: Option<String>,
    done: bool,
    frames: u64,
    filename: String,
    audio_enabled: bool,
}

#[derive(Debug, Clone)]
enum Message {
    Tick,
    Key(keyboard::Event),
    TogglePlay,
    Restart,
    SeekTo(f32),
    SetVolume(f32),
    Slower,
    Faster,
    ResetSpeed,
    Quit,
}

impl App {
    fn new(source: &Path, audio_enabled: bool) -> Self {
        let filename = if source.to_str().is_some_and(|text| text.contains("://")) {
            "Network video".into()
        } else {
            source
                .file_name()
                .unwrap_or(source.as_os_str())
                .to_string_lossy()
                .into_owned()
        };
        Self {
            video: VideoWidget::default(),
            player: None,
            error: None,
            done: false,
            frames: 0,
            filename,
            audio_enabled,
        }
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Tick => self.tick(),
            Message::Key(event) => {
                if let keyboard::Event::KeyPressed {
                    key,
                    modifiers,
                    repeat,
                    ..
                } = event
                {
                    if key == Key::Named(Named::Escape) {
                        return iced::exit();
                    }
                    if let Err(error) = self.control(key, repeat, modifiers.shift()) {
                        warn!("Playback control failed: {error}");
                    }
                }
            }
            Message::TogglePlay => {
                if let Err(error) = self.toggle_play() {
                    warn!("Playback control failed: {error}");
                }
            }
            Message::Restart => {
                if let Err(error) = self.seek(Duration::ZERO) {
                    warn!("Seek failed: {error}");
                }
            }
            Message::SeekTo(seconds) => {
                if let Err(error) = self.seek(Duration::from_secs_f32(seconds)) {
                    warn!("Seek failed: {error}");
                }
            }
            Message::SetVolume(volume) => {
                if let Err(error) = self.player_mut(|player| player.set_volume(volume)) {
                    warn!("Volume change failed: {error}");
                }
            }
            Message::Slower => {
                if let Err(error) = self.change_speed(false) {
                    warn!("Speed change failed: {error}");
                }
            }
            Message::Faster => {
                if let Err(error) = self.change_speed(true) {
                    warn!("Speed change failed: {error}");
                }
            }
            Message::ResetSpeed => {
                if let Err(error) = self.player_mut(|player| player.set_speed(1.0)) {
                    warn!("Speed change failed: {error}");
                }
            }
            Message::Quit => return iced::exit(),
        }
        Task::none()
    }

    fn tick(&mut self) {
        if let Some(prepared) = compositor::take_player() {
            self.video = VideoWidget::default();
            match prepared {
                Ok(mut player) => {
                    self.error = None;
                    self.done = false;
                    self.frames = 0;
                    player.play();
                    self.player = Some(player);
                }
                Err(error) => {
                    self.player = None;
                    self.error = Some(error);
                }
            }
        }
        if self.error.is_some() {
            return;
        }
        let Some(player) = &mut self.player else {
            return;
        };

        if let Err(error) = self.video.update(player) {
            self.error = Some(error.to_string());
            player.pause();
            return;
        }
        if player.is_finished() {
            self.done = true;
            player.pause();
        }
        let info = player.playback_info();
        if info.delivered_video_frames != self.frames {
            self.frames = info.delivered_video_frames;
            if (self.frames == 1 || self.frames.is_multiple_of(60))
                && let Some(frame) = info.last_decoded_frame
            {
                info!(
                    "{:?} {}×{} {:?}",
                    frame.position, frame.width, frame.height, frame.path
                );
            }
        }
    }

    fn control(&mut self, key: Key, repeat: bool, shift: bool) -> Result<(), video_player::Error> {
        let step = Duration::from_secs(if shift { 30 } else { 5 });
        match key.as_ref() {
            Key::Named(Named::Space) if !repeat => self.toggle_play()?,
            Key::Named(Named::ArrowLeft) => {
                let position = self.player()?.position().saturating_sub(step);
                self.seek(position)?;
            }
            Key::Named(Named::ArrowRight) => {
                let position = self.player()?.position().saturating_add(step);
                self.seek(position)?;
            }
            Key::Named(Named::Home) => self.seek(Duration::ZERO)?,
            Key::Named(Named::ArrowUp) => {
                let volume = (self.player()?.volume() + 0.05).min(1.0);
                self.player_mut(|player| player.set_volume(volume))?;
            }
            Key::Named(Named::ArrowDown) => {
                let volume = (self.player()?.volume() - 0.05).max(0.0);
                self.player_mut(|player| player.set_volume(volume))?;
            }
            Key::Character("[") => self.change_speed(false)?,
            Key::Character("]") => self.change_speed(true)?,
            Key::Character("0") => self.player_mut(|player| player.set_speed(1.0))?,
            _ => {}
        }
        Ok(())
    }

    fn player(&self) -> Result<&Player, video_player::Error> {
        self.player
            .as_ref()
            .ok_or(video_player::Error::Configuration(
                "the player is not open yet",
            ))
    }

    fn player_mut(
        &mut self,
        f: impl FnOnce(&mut Player) -> Result<(), video_player::Error>,
    ) -> Result<(), video_player::Error> {
        f(self
            .player
            .as_mut()
            .ok_or(video_player::Error::Configuration(
                "the player is not open yet",
            ))?)
    }

    fn toggle_play(&mut self) -> Result<(), video_player::Error> {
        if self.done {
            self.seek(Duration::ZERO)?;
            self.player_mut(|player| {
                player.play();
                Ok(())
            })?;
        } else {
            self.player_mut(|player| {
                if player.is_playing() {
                    player.pause();
                } else {
                    player.play();
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    fn seek(&mut self, position: Duration) -> Result<(), video_player::Error> {
        self.player_mut(|player| player.seek(position))?;
        self.done = false;
        Ok(())
    }

    fn change_speed(&mut self, faster: bool) -> Result<(), video_player::Error> {
        let speed = self.player()?.speed();
        let next = if faster {
            SPEEDS.into_iter().find(|&rate| rate > speed)
        } else {
            SPEEDS.into_iter().rev().find(|&rate| rate < speed)
        };
        if let Some(next) = next {
            self.player_mut(|player| player.set_speed(next))?;
        }
        Ok(())
    }

    fn subscription(&self) -> Subscription<Message> {
        let keys = keyboard::listen().map(Message::Key);
        let frames = if self.error.is_none()
            && (self.player.is_none()
                || self
                    .player
                    .as_ref()
                    .is_some_and(|player| player.is_playing() || player.is_seeking()))
        {
            window::frames().map(|_| Message::Tick)
        } else {
            Subscription::none()
        };
        Subscription::batch([keys, frames])
    }

    fn title(&self) -> String {
        let player = self.player.as_ref();
        let position = player.map_or(Duration::ZERO, Player::position);
        let duration = player.and_then(Player::duration);
        let position = duration.map_or(position, |end| position.min(end));
        let status = if self.error.is_some() {
            "Failed"
        } else if self.done {
            "Ended"
        } else if player.is_some_and(Player::is_seeking) {
            "Seeking"
        } else if player.is_some_and(Player::is_playing) {
            "Playing"
        } else {
            "Paused"
        };
        let speed = player.map_or(1.0, Player::speed);
        let volume = if !self.audio_enabled {
            "Muted".to_owned()
        } else {
            format!("Vol {:.0}%", player.map_or(1.0, Player::volume) * 100.0)
        };
        format!(
            "{} — {status} · {} / {} · {volume} · {speed}×",
            self.filename,
            format_time(position),
            duration.map_or_else(|| "--:--:--".to_owned(), format_time)
        )
    }

    fn view(&self) -> Element<'_, Message, iced::Theme, compositor::Renderer> {
        if let Some(error) = &self.error {
            return container(
                column![
                    text("Unable to start playback").size(22),
                    text(error).size(14),
                    button("Quit").on_press(Message::Quit),
                ]
                .spacing(10)
                .align_x(Center),
            )
            .center(Fill)
            .padding(30)
            .boxed();
        }

        let player = self.player.as_ref();
        let duration = player
            .and_then(Player::duration)
            .map_or(1.0, |d| d.as_secs_f32().max(f32::EPSILON));
        let position = player
            .map_or(Duration::ZERO, Player::position)
            .as_secs_f32()
            .min(duration);
        let play = if self.done {
            "⟲ Restart"
        } else if player.is_some_and(Player::is_playing) {
            "⏸ Pause"
        } else {
            "▶ Play"
        };
        let speed = player.map_or(1.0, Player::speed);
        let volume = player.map_or(1.0, Player::volume);
        let status = if self.done {
            "Ended"
        } else if player.is_some_and(Player::is_seeking) {
            "Seeking"
        } else if player.is_some_and(Player::is_playing) {
            "Playing"
        } else if player.is_some() {
            "Paused"
        } else {
            "Opening"
        };

        let controls = row![
            button(text(play)).on_press(Message::TogglePlay),
            button(text("⏮")).on_press(Message::Restart),
            slider(0.0..=duration, position, Message::SeekTo).width(Fill),
            text(format!(
                "{} / {}",
                format_time(Duration::from_secs_f32(position)),
                format_time(Duration::from_secs_f32(duration))
            )),
            button(text("−")).on_press(Message::Slower),
            text(format!("{speed}×")),
            button(text("+")).on_press(Message::Faster),
            button(text("1×")).on_press(Message::ResetSpeed),
            {
                let audio: Element<'_, Message, iced::Theme, compositor::Renderer> =
                    if self.audio_enabled {
                        slider(0.0..=1.0, volume, Message::SetVolume)
                            .width(120)
                            .boxed()
                    } else {
                        text("Muted").boxed()
                    };
                audio
            },
            text(status.to_string()),
            button(text("Quit")).on_press(Message::Quit),
        ]
        .spacing(8)
        .align_y(Center)
        .padding(10);

        let video: Element<'_, Message, iced::Theme, compositor::Renderer> =
            self.video.view(Fill, Fill).boxed();
        column![video, container(controls).width(Fill)].boxed()
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if self.frames > 0 {
            info!("Presented {} frames", self.frames);
        }
    }
}

fn format_time(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}
