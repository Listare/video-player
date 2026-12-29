//! Minimal iced player built with the bundled runner/compositor.
//!
//! ```sh
//! cargo run --features "iced runner" --example minimal_iced -- video.mp4
//! ```

use clap::Parser;
use iced::{
    Element, Fill, Subscription, Task,
    widget::{container, text},
    window,
};
use std::path::PathBuf;
use video_player::iced::{InitialState, PlayerRequest, VideoMessage, VideoPlayer, runner};

#[derive(Parser)]
struct Cli {
    /// Local media path or FFmpeg URL.
    #[arg(default_value = "video.mp4")]
    source: PathBuf,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let request = PlayerRequest::new(cli.source);
    runner::run(request, || {
        iced::application(App::new, App::update, App::view)
            .title(|_: &App| "video-player — iced".into())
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
                            match VideoPlayer::builder()
                                .player(player)
                                .retry_source(runner::request().expect("runner request"))
                                .initial_state(InitialState::playing())
                                .build()
                            {
                                Ok(video) => self.video = Some(video),
                                Err(error) => self.error = Some(error.to_string()),
                            }
                        }
                        Err(error) => self.error = Some(error),
                    }
                }
            }
            Message::Video(message) => {
                if let Some(video) = &mut self.video
                    && let Err(error) = video.update(message)
                {
                    eprintln!("Playback failed: {error}");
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
