//! Switch media sources and retry errors with custom egui controls.
//!
//! ```sh
//! cargo run --features "egui runner" --example switch_source_egui -- first.mp4 second.mp4
//! ```

use anyhow::{Result, anyhow};
use clap::Parser;
use std::path::PathBuf;
use video_player::egui::{
    Controls, InitialState, PlayerRequest,
    runner::{self, RunnerOptions},
};

#[derive(Parser)]
struct Cli {
    /// Initial media path or FFmpeg URL.
    first: PathBuf,
    /// Optional media source to switch to.
    next: Option<PathBuf>,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let first = cli.first;
    let next = cli.next;
    let mut options = RunnerOptions {
        title: "video-player — switch source".into(),
        controls: Controls::hidden(),
        initial: InitialState::playing(),
        ..Default::default()
    };
    options.custom_ui = Some(Box::new(move |ui, video, renderer| {
        let state = video.state();
        ui.horizontal_wrapped(|ui| {
            if let Some(next) = &next
                && ui.button("换源").clicked()
            {
                let device = video.player().expect("player is open").device().clone();
                let queue = video.player().expect("player is open").queue().clone();
                if let Err(error) =
                    video.set_source(PlayerRequest::new(next.clone()), &device, &queue)
                {
                    eprintln!("切换失败: {error}");
                }
            }
            if video.error().is_some() && ui.button("重试").clicked() {
                let _ = video.reopen();
            }
            if let Some(error) = video.error() {
                ui.colored_label(egui::Color32::LIGHT_RED, error.to_string());
            }
            ui.label(format!("状态: {:?}", state.map(|s| s.status)));
        });
        let size = ui.available_size();
        video.show(ui, size, renderer)?;
        Ok(())
    }));
    let summary =
        runner::run(PlayerRequest::new(first), options).map_err(|error| anyhow!("{error}"))?;
    println!("presented {} frames", summary.frames);
    Ok(())
}
