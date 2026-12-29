//! Refresh an expired temporary URL through `SourceProvider` and the built-in
//! error/retry flow.
//!
//! ```sh
//! cargo run --features egui-runner --example refresh_source_egui -- expired.mp4 fresh.mp4
//! ```

use video_player::egui::{PlayerRequest, SourceProvider, SourceReason, SourceState, runner};

struct TemporaryUrlProvider {
    initial: PlayerRequest,
    fresh: PlayerRequest,
    retry_pending: bool,
}

impl SourceProvider for TemporaryUrlProvider {
    fn resolve(&mut self, reason: SourceReason) -> SourceState {
        match reason {
            SourceReason::Initial => SourceState::Ready(self.initial.clone()),
            SourceReason::Retry | SourceReason::Reconnect => {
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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let expired = args.next().unwrap_or_else(|| "missing.mp4".into());
    let fresh = args
        .next()
        .unwrap_or_else(|| "NeverGonnaGiveYouUp.mp4".into());
    let provider = TemporaryUrlProvider {
        initial: PlayerRequest::new(expired.clone()),
        fresh: PlayerRequest::new(fresh),
        retry_pending: false,
    };
    let options = runner::RunnerOptions {
        source_provider: Some(Box::new(provider)),
        ..Default::default()
    };
    let summary = runner::run(PlayerRequest::new(expired), options)?;
    println!("presented {} frames", summary.frames);
    Ok(())
}
