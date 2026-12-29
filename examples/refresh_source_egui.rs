//! Refresh an expired temporary URL through `SourceProvider` and the built-in
//! error/retry flow.
//!
//! ```sh
//! cargo run --features "egui runner" --example refresh_source_egui -- expired.mp4 fresh.mp4
//! ```

use anyhow::{Result, anyhow};
use clap::Parser;
use std::path::PathBuf;
use video_player::egui::{PlayerRequest, SourceProvider, SourceResolveReason, SourceState, runner};

#[derive(Parser)]
struct Cli {
    /// Initial (possibly expired) media path or URL.
    #[arg(default_value = "missing.mp4")]
    expired: PathBuf,
    /// Fresh media path or URL used after a retry.
    #[arg(default_value = "NeverGonnaGiveYouUp.mp4")]
    fresh: PathBuf,
}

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

fn main() -> Result<()> {
    let cli = Cli::parse();
    let provider = TemporaryUrlProvider {
        initial: PlayerRequest::new(cli.expired.clone()),
        fresh: PlayerRequest::new(cli.fresh),
        retry_pending: false,
    };
    let options = runner::RunnerOptions {
        source_provider: Some(Box::new(provider)),
        ..Default::default()
    };
    let summary = runner::run(PlayerRequest::new(cli.expired), options)
        .map_err(|error| anyhow!("{error}"))?;
    println!("presented {} frames", summary.frames);
    Ok(())
}
