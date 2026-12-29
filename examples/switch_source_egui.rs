//! Switch media sources and retry errors with custom egui controls.
//!
//! ```sh
//! cargo run --features egui-runner --example switch_source_egui -- first.mp4 second.mp4
//! ```

use video_player::egui::{
    Controls, InitialState, PlayerRequest, Strings,
    runner::{self, RunnerOptions},
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let first = args
        .next()
        .ok_or("usage: switch_source_egui <first> [second]")?;
    let next = args.next();
    let mut options = RunnerOptions {
        title: "video-player — switch source".into(),
        controls: Controls::hidden(),
        initial: InitialState::playing(),
        strings: Strings::chinese(),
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
                if let Err(error) = video.set_source(PlayerRequest::new(next), &device, &queue) {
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
    let summary = runner::run(PlayerRequest::new(first), options)?;
    println!("presented {} frames", summary.frames);
    Ok(())
}
