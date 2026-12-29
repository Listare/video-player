//! Switch media sources and retry errors in an iced application.
//!
//! ```sh
//! cargo run --features "iced runner" --example switch_source_iced -- first.mp4 second.mp4
//! ```

use clap::Parser;
use std::path::PathBuf;

use iced::{
    Element, Fill, Subscription, Task,
    widget::{button, column, container, text},
    window,
};
use video_player::iced::{InitialState, PlayerRequest, VideoMessage, VideoPlayer, runner};

#[derive(Parser)]
struct Cli {
    /// Initial media path or FFmpeg URL.
    #[arg(default_value = "video.mp4")]
    first: PathBuf,
    /// Optional media source to switch to.
    next: Option<PathBuf>,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let request = PlayerRequest::new(cli.first);
    let next = cli.next;
    runner::run(request, move || {
        iced::application(move || App::new(next.clone()), App::update, App::view)
            .title(|_: &App| "video-player — switch source".into())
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
    next: Option<PathBuf>,
}

#[derive(Debug, Clone)]
enum Message {
    Poll,
    Video(VideoMessage),
    SwitchSource,
}

impl App {
    fn new(next: Option<PathBuf>) -> Self {
        Self {
            video: None,
            error: None,
            next,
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
            Message::SwitchSource => {
                if let (Some(video), Some(next)) = (&mut self.video, &self.next)
                    && let Err(error) = video.set_source(PlayerRequest::new(next))
                {
                    eprintln!("切换失败: {error}");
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
        let bar = iced::widget::row![
            button(text("换源")).on_press(Message::SwitchSource),
            button(text("重试")).on_press(Message::Video(VideoMessage::Retry)),
        ]
        .spacing(8)
        .padding(8);
        column![bar, video.view(Fill, Fill).map(Message::Video),]
            .width(Fill)
            .height(Fill)
            .into()
    }
}
