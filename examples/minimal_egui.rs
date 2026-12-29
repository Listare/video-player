//! Minimal egui player built with the bundled runner.
//!
//! ```sh
//! cargo run --features egui-runner --example minimal_egui -- video.mp4
//! ```

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let source = std::env::args()
        .nth(1)
        .ok_or("usage: minimal_egui <source>")?;
    let summary = video_player::egui::runner::run(
        video_player::egui::PlayerRequest::new(source),
        video_player::egui::runner::RunnerOptions::default(),
    )?;
    println!("presented {} frames", summary.frames);
    Ok(())
}
