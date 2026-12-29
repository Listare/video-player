//! Configured default controls: top bar, popup volume, Chinese strings,
//! custom palette, fullscreen/statistics buttons and a custom control button.
//!
//! ```sh
//! cargo run --features "iced runner" --example customized_iced -- video.mp4
//! ```

use clap::Parser;
use iced::{
    Element, Fill, Subscription, Task,
    widget::{container, row, text},
    window,
};
use std::path::PathBuf;
use video_player::iced::{
    ControlPosition, Controls, Icon, InitialState, OverlayColors, PlayerAction, PlayerRequest,
    PlayerTheme, Rgb, VideoMessage, VideoPlayer, VolumeStyle, runner,
};

#[derive(Parser)]
struct Cli {
    /// Local media path or FFmpeg URL.
    #[arg(default_value = "video.mp4")]
    source: PathBuf,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    runner::run(PlayerRequest::new(cli.source), || {
        iced::application(App::new, App::update, App::view)
            .title(|_: &App| "video-player — customized iced".into())
            .subscription(App::subscription)
            .window(window::Settings {
                size: iced::Size::new(1100.0, 660.0),
                ..Default::default()
            })
            .run()
    })?;
    Ok(())
}

struct App {
    video: Option<VideoPlayer>,
    error: Option<String>,
    command: Option<u32>,
}

#[derive(Debug, Clone)]
enum Message {
    Poll,
    Video(VideoMessage),
}

impl App {
    fn new() -> Self {
        Self {
            video: None,
            error: None,
            command: None,
        }
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Poll => {
                if self.video.is_none()
                    && self.error.is_none()
                    && let Some(prepared) = runner::take_player()
                {
                    match prepared {
                        Ok(player) => {
                            let mut custom_palette = *PlayerTheme::Dark.palette();
                            custom_palette.accent = Rgb::from_hex(0x9ecbff);
                            let overlay = OverlayColors {
                                bar: Rgb::from_hex(0x101820),
                                bar_alpha: 190,
                                ..Default::default()
                            };
                            let result = VideoPlayer::builder()
                                .player(player)
                                .retry_source(runner::request().expect("runner request"))
                                .initial_state(InitialState::playing())
                                .controls(
                                    Controls::default()
                                        .with_position(ControlPosition::Top)
                                        .with_volume_style(VolumeStyle::Popup)
                                        .with_fullscreen(true)
                                        .with_picture_in_picture(true)
                                        .with_stats(true)
                                        .with_scale(1.1),
                                )
                                .theme(PlayerTheme::Dark)
                                .language("zh-CN".parse().expect("valid language identifier"))
                                .palette(custom_palette)
                                .overlay(overlay)
                                .custom_action(
                                    Icon::PictureInPicture2,
                                    "画中画",
                                    PlayerAction::TogglePictureInPicture,
                                )
                                .stats_provider(|state, _info, _video| {
                                    vec![format!("hook fps {:.1}", state.fps)]
                                })
                                .build();
                            match result {
                                Ok(video) => self.video = Some(video),
                                Err(error) => self.error = Some(error.to_string()),
                            }
                        }
                        Err(error) => self.error = Some(error),
                    }
                }
            }
            Message::Video(message) => {
                if let VideoMessage::Custom(command) = &message {
                    self.command = Some(*command);
                }
                if matches!(
                    message,
                    VideoMessage::Action(PlayerAction::TogglePictureInPicture)
                ) {
                    self.command = Some(7);
                }
                let fullscreen = matches!(
                    message,
                    VideoMessage::ToggleFullscreen
                        | VideoMessage::Action(PlayerAction::ToggleFullscreen)
                );
                if let Some(video) = &mut self.video
                    && let Err(error) = video.update(message)
                {
                    eprintln!("Playback failed: {error}");
                }
                if fullscreen {
                    return window::latest().then(|window| match window {
                        Some(id) => video_player::iced::toggle_fullscreen(id),
                        None => Task::none(),
                    });
                }
            }
        }
        Task::none()
    }

    fn subscription(&self) -> Subscription<Message> {
        if let Some(video) = &self.video {
            video.subscription().map(Message::Video)
        } else if self.error.is_some() {
            Subscription::none()
        } else {
            window::frames().map(|_| Message::Poll)
        }
    }

    fn view(&self) -> Element<'_, Message, iced::Theme, runner::Renderer> {
        if let Some(error) = &self.error {
            return container(text(error.clone()).size(16)).center(Fill).into();
        }
        let Some(video) = &self.video else {
            return container(text("Opening video…").size(18))
                .center(Fill)
                .into();
        };
        let video_element: Element<'_, Message, iced::Theme, runner::Renderer> =
            video.view(Fill, Fill).map(Message::Video);
        let mut layers = iced::widget::stack![video_element].width(Fill).height(Fill);
        if let Some(command) = self.command {
            layers = layers.push(
                container(
                    container(row![text(format!("自定义命令: {command}")).size(13)])
                        .padding(6)
                        .style(|_| iced::widget::container::Style {
                            background: Some(iced::Color::from_rgba8(0, 0, 0, 0.7).into()),
                            ..Default::default()
                        }),
                )
                .width(Fill)
                .height(Fill)
                .align_y(iced::alignment::Vertical::Bottom)
                .padding(64),
            );
        }
        layers.into()
    }
}
