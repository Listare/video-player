//! Custom iced controls using the shared player state and actions.
//!
//! ```sh
//! cargo run --features "iced runner" --example custom_controls_iced -- video.mp4
//! ```

use clap::Parser;
use iced::{
    Element, Fill, Subscription, Task,
    widget::{button, column, container, row, slider, text},
    window,
};
use std::path::PathBuf;
use video_player::iced::{
    Controls, InitialState, PlaybackStatusKind, PlayerRequest, VideoMessage, VideoPlayer,
    format_time, runner,
};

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
            .title(|_: &App| "video-player — custom iced controls".into())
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
                .controls(Controls::hidden())
                .language("zh-CN".parse().expect("valid language identifier"))
                .build()
            {
                Ok(video) => self.video = Some(video),
                Err(error) => self.error = Some(error.to_string()),
            },
            Err(error) => self.error = Some(error),
        }
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Poll => self.poll(),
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
        let Some(video) = &self.video else {
            return container(text("Opening video…").size(18))
                .center(Fill)
                .into();
        };
        let state = video.state().expect("video is open");
        let play = if state.finished {
            "重播"
        } else if state.status == PlaybackStatusKind::Playing {
            "暂停"
        } else {
            "播放"
        };
        let duration = state
            .duration
            .map_or(1.0, |duration| duration.as_secs_f32().max(f32::EPSILON));
        let position = state.position.as_secs_f32().min(duration);
        let controls = row![
            button(text(play)).on_press(Message::Video(VideoMessage::PlayPause)),
            button(text("重开")).on_press(Message::Video(VideoMessage::Restart)),
            slider(0.0..=duration, position, |seconds| {
                Message::Video(VideoMessage::PreviewSeek(seconds))
            })
            .on_release(Message::Video(VideoMessage::SeekCommit))
            .width(Fill),
            text(format!(
                "{} / {}",
                format_time(state.position),
                format_time(state.duration.unwrap_or_default())
            )),
            slider(
                0.0..=1.0,
                if state.muted { 0.0 } else { state.volume },
                |volume| { Message::Video(VideoMessage::SetVolume(volume)) }
            )
            .width(100),
            button(text(if state.muted {
                "取消静音"
            } else {
                "静音"
            }))
            .on_press(Message::Video(VideoMessage::ToggleMute)),
            text(format!("{}×", state.speed)),
        ]
        .spacing(8)
        .align_y(iced::Center)
        .padding(8);
        column![controls, video.view(Fill, Fill).map(Message::Video)]
            .width(Fill)
            .height(Fill)
            .into()
    }
}
