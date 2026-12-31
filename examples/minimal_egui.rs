//! Minimal egui player built with the bundled runner.
//!
//! ```sh
//! cargo run --features "egui runner" --example minimal_egui -- video.mp4
//! ```

use anyhow::{Result, anyhow};
use clap::Parser;
use std::path::PathBuf;

#[derive(Parser)]
struct Cli {
    /// Local media path or FFmpeg URL.
    source: PathBuf,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let summary = video_player::egui::runner::run(
        video_player::egui::PlayerRequest::new(cli.source),
        video_player::egui::runner::RunnerOptions {
            background: true,
            ..Default::default()
        },
    )
    .map_err(|error| anyhow!("{error}"))?;
    println!("presented {} frames", summary.frames);
    Ok(())
}
