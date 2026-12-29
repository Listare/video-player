#[cfg(feature = "iced")]
use iced_widget::{core::Color, svg};

/// A small set of line icons from Lucide 0.468.0. The original SVG files and
/// their licenses are bundled in the repository under `crates/video-player-ui/assets/lucide`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Icon {
    /// Right-pointing play triangle.
    Play,
    /// Two vertical pause bars.
    Pause,
    /// Square stop symbol.
    Square,
    /// Circular arrow for retry or replay.
    RefreshCw,
    /// Speaker with sound waves.
    Volume2,
    /// Muted speaker.
    VolumeX,
    /// Expand to fullscreen.
    Maximize,
    /// Leave fullscreen.
    Minimize,
    /// Settings gear.
    Settings,
    /// Inset video window.
    PictureInPicture2,
    /// Playlist with a play symbol.
    ListVideo,
    /// Vertical menu dots.
    MoreVertical,
    /// Bar chart for playback statistics.
    BarChart3,
    /// Left-facing navigation arrow.
    ChevronLeft,
    /// Right-facing navigation arrow.
    ChevronRight,
    /// Closed captions symbol.
    Captions,
    /// Audio waveform.
    AudioLines,
}

impl Icon {
    /// The embedded Lucide SVG source.
    pub fn svg(self) -> &'static [u8] {
        match self {
            Self::Play => include_bytes!("../assets/lucide/play.svg"),
            Self::Pause => include_bytes!("../assets/lucide/pause.svg"),
            Self::Square => include_bytes!("../assets/lucide/square.svg"),
            Self::RefreshCw => include_bytes!("../assets/lucide/refresh-cw.svg"),
            Self::Volume2 => include_bytes!("../assets/lucide/volume-2.svg"),
            Self::VolumeX => include_bytes!("../assets/lucide/volume-x.svg"),
            Self::Maximize => include_bytes!("../assets/lucide/maximize.svg"),
            Self::Minimize => include_bytes!("../assets/lucide/minimize.svg"),
            Self::Settings => include_bytes!("../assets/lucide/settings.svg"),
            Self::PictureInPicture2 => include_bytes!("../assets/lucide/picture-in-picture-2.svg"),
            Self::ListVideo => include_bytes!("../assets/lucide/list-video.svg"),
            Self::MoreVertical => include_bytes!("../assets/lucide/more-vertical.svg"),
            Self::BarChart3 => include_bytes!("../assets/lucide/bar-chart-3.svg"),
            Self::ChevronLeft => include_bytes!("../assets/lucide/chevron-left.svg"),
            Self::ChevronRight => include_bytes!("../assets/lucide/chevron-right.svg"),
            Self::Captions => include_bytes!("../assets/lucide/captions.svg"),
            Self::AudioLines => include_bytes!("../assets/lucide/audio-lines.svg"),
        }
    }

    #[cfg(feature = "iced")]
    /// Render the icon as an iced SVG widget.
    pub fn view(self, size: u32, color: Color) -> svg::Svg<'static> {
        svg::Svg::new(svg::Handle::from_memory(self.svg()))
            .width(size)
            .height(size)
            .style(move |_, _| svg::Style { color: Some(color) })
    }
}
