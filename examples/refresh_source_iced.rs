//! Refresh an expired temporary URL through `SourceProvider` and the built-in
//! error/retry flow.
//!
//! ```sh
//! cargo run --features "iced runner" --example refresh_source_iced -- expired.mp4 fresh.mp4
//! ```

use clap::Parser;
use iced::{Element, Fill, Subscription, Task, window};
use std::path::PathBuf;
use video_player::iced::{
    InitialState, PlaybackEvent, PlayerRequest, SourceProvider, SourceResolveReason, SourceState,
    VideoMessage, VideoPlayer,
};

struct TemporaryUrlProvider {
    initial: PlayerRequest,
    fresh: PlayerRequest,
    retry_pending: bool,
}

impl SourceProvider for TemporaryUrlProvider {
    fn resolve(&mut self, reason: SourceResolveReason) -> SourceState {
        match reason {
            SourceResolveReason::Initial => SourceState::Ready(self.initial.clone()),
            SourceResolveReason::Retry | SourceResolveReason::Reconnect => {
                if self.retry_pending {
                    self.retry_pending = false;
                    SourceState::Ready(self.fresh.clone())
                } else {
                    // Simulate one polling turn while an async URL refresh runs.
                    self.retry_pending = true;
                    SourceState::Pending
                }
            }
        }
    }

    fn cancel(&mut self) {
        self.retry_pending = false;
    }
}

#[derive(Parser)]
struct Cli {
    /// Initial (possibly expired) media path or URL.
    #[arg(default_value = "missing.mp4")]
    expired: PathBuf,
    /// Fresh media path or URL used after a retry.
    #[arg(default_value = "NeverGonnaGiveYouUp.mp4")]
    fresh: PathBuf,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let expired = cli.expired;
    let fresh = cli.fresh;
    iced::application(
        move || App::new(expired.clone(), fresh.clone()),
        App::update,
        App::view,
    )
    .title(|_: &App| "video-player — refresh source".into())
    .subscription(App::subscription)
    .window(window::Settings {
        size: iced::Size::new(1100.0, 660.0),
        ..Default::default()
    })
    .run()?;
    Ok(())
}

struct App {
    video: Result<VideoPlayer, String>,
}

#[derive(Debug, Clone)]
enum Message {
    Video(VideoMessage),
}

impl App {
    fn new(expired: PathBuf, fresh: PathBuf) -> Self {
        let provider = TemporaryUrlProvider {
            initial: PlayerRequest::new(expired),
            fresh: PlayerRequest::new(fresh),
            retry_pending: false,
        };
        let video = VideoPlayer::builder()
            .source_provider(provider)
            .initial_state(InitialState::playing())
            .build()
            .map_err(|error| error.to_string());
        Self { video }
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Video(message) => {
                if let Ok(video) = &mut self.video {
                    if let Err(error) = video.update(message) {
                        eprintln!("Playback failed: {error}");
                    }
                    for event in video.take_events() {
                        if matches!(
                            event,
                            PlaybackEvent::RetryRequested
                                | PlaybackEvent::SourceRefreshStarted
                                | PlaybackEvent::SourceRefreshFailed(_)
                                | PlaybackEvent::SourceChanged
                        ) {
                            eprintln!("event: {event:?}");
                        }
                    }
                }
            }
        }
        Task::none()
    }

    fn subscription(&self) -> Subscription<Message> {
        match &self.video {
            Ok(video) => video.subscription().map(Message::Video),
            Err(_) => Subscription::none(),
        }
    }

    fn view(&self) -> Element<'_, Message, iced::Theme, iced::Renderer> {
        match &self.video {
            Ok(video) => iced::widget::container(video.view(Fill, Fill).map(Message::Video))
                .width(Fill)
                .height(Fill)
                .into(),
            Err(error) => iced::widget::text(error.clone()).into(),
        }
    }
}
