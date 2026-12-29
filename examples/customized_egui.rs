//! Configured default controls: top bar, popup volume, auto-hide with fade,
//! fullscreen/statistics buttons and a custom palette.
//!
//! ```sh
//! cargo run --features "egui runner" --example customized_egui -- video.mp4
//! ```

use anyhow::{Result, anyhow};
use clap::Parser;
use std::path::PathBuf;
use video_player::egui::{
    ControlPosition, Controls, OverlayColors, PlayerRequest, PlayerTheme, Rgb, VolumeStyle, runner,
};

#[derive(Parser)]
struct Cli {
    /// Local media path or FFmpeg URL.
    source: PathBuf,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let mut custom_palette = *PlayerTheme::Dark.palette();
    custom_palette.accent = Rgb::from_hex(0x9ecbff);
    let overlay = OverlayColors {
        bar: Rgb::from_hex(0x101820),
        bar_alpha: 190,
        ..Default::default()
    };
    let options = runner::RunnerOptions {
        title: "video-player — customized egui".into(),
        controls: Controls::default()
            .with_position(ControlPosition::Top)
            .with_volume_style(VolumeStyle::Popup)
            .with_fullscreen(true)
            .with_stats(true)
            .with_auto_hide(true)
            .with_animate(true)
            .with_scale(1.15),
        theme: PlayerTheme::Dark,
        palette: Some(custom_palette),
        overlay,
        ..Default::default()
    };
    let summary =
        runner::run(PlayerRequest::new(cli.source), options).map_err(|error| anyhow!("{error}"))?;
    println!("presented {} frames", summary.frames);
    Ok(())
}
