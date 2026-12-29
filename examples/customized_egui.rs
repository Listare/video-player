//! Configured default controls: top bar, popup volume, auto-hide with fade,
//! Chinese strings, fullscreen/statistics buttons and a custom palette.
//!
//! ```sh
//! cargo run --features egui-runner --example customized_egui -- video.mp4
//! ```

use video_player::egui::{
    ControlPosition, Controls, OverlayColors, PlayerRequest, PlayerTheme, Strings, VolumeStyle,
    palette, rgb, runner,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let source = std::env::args()
        .nth(1)
        .ok_or("usage: customized_egui <source>")?;
    let mut custom_palette = *palette(PlayerTheme::Dark);
    custom_palette.accent = rgb(0x9ecbff);
    let overlay = OverlayColors {
        bar: rgb(0x101820),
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
        strings: Strings::chinese(),
        ..Default::default()
    };
    let summary = runner::run(PlayerRequest::new(source), options)?;
    println!("presented {} frames", summary.frames);
    Ok(())
}
