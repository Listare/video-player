//! Custom egui controls using the shared player state and actions.
//!
//! ```sh
//! cargo run --features "egui runner" --example custom_controls_egui -- video.mp4
//! ```

use anyhow::{Result, anyhow};
use clap::Parser;
use std::path::PathBuf;
use video_player::egui::{
    Controls, InitialState, PlaybackStatusKind, PlayerRequest, format_time,
    runner::{self, RunnerOptions},
};

#[derive(Parser)]
struct Cli {
    /// Local media path or FFmpeg URL.
    source: PathBuf,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let mut options = RunnerOptions {
        title: "video-player — custom egui controls".into(),
        controls: Controls::hidden(),
        initial: InitialState::playing(),
        ..Default::default()
    };
    options.custom_ui = Some(Box::new(|ui, video, renderer| {
        let Some(state) = video.state() else {
            let size = ui.available_size();
            video.show(ui, size, renderer)?;
            return Ok(());
        };
        ui.horizontal_wrapped(|ui| {
            let play = if state.finished {
                "重播"
            } else if state.status == PlaybackStatusKind::Playing {
                "暂停"
            } else {
                "播放"
            };
            if ui.button(play).clicked() {
                let _ = video.toggle_play();
            }
            if ui.button("重开").clicked() {
                let _ = video.restart();
            }
            if let Some(duration) = state.duration {
                let end = duration.as_secs_f64().max(f64::EPSILON);
                let mut position = state.position.as_secs_f64().min(end);
                if ui
                    .add_sized(
                        [ui.available_width().clamp(160.0, 360.0), 18.0],
                        egui::Slider::new(&mut position, 0.0..=end).show_value(false),
                    )
                    .changed()
                {
                    let _ = video.seek(std::time::Duration::from_secs_f64(position));
                }
                ui.label(format!(
                    "{} / {}",
                    format_time(state.position),
                    format_time(duration)
                ));
            }
            let mut volume = if state.muted { 0.0 } else { state.volume };
            if ui
                .add_sized(
                    [90.0, 16.0],
                    egui::Slider::new(&mut volume, 0.0..=1.0).show_value(false),
                )
                .changed()
            {
                let _ = video.set_volume(volume);
            }
            if ui
                .button(if state.muted {
                    "取消静音"
                } else {
                    "静音"
                })
                .clicked()
            {
                let _ = video.toggle_mute();
            }
            ui.label(format!("{}×", state.speed));
        });
        let size = ui.available_size();
        video.show(ui, size, renderer)?;
        Ok(())
    }));
    let summary =
        runner::run(PlayerRequest::new(cli.source), options).map_err(|error| anyhow!("{error}"))?;
    println!("presented {} frames", summary.frames);
    Ok(())
}
