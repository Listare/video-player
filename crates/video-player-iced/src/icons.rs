use iced_widget::{core::Color, svg};

use crate::icon_data;

/// A small set of line icons from Lucide 0.468.0. The original SVG files and
/// their licenses are bundled in the repository under `shared/assets/lucide`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Icon {
    Play,
    Pause,
    Square,
    RefreshCw,
    Volume2,
    VolumeX,
    Maximize,
    Minimize,
    Settings,
    PictureInPicture2,
    ListVideo,
    MoreVertical,
    BarChart3,
    ChevronLeft,
    ChevronRight,
    Captions,
    AudioLines,
}

impl Icon {
    /// The embedded Lucide SVG source.
    pub fn svg(self) -> &'static [u8] {
        match self {
            Self::Play => icon_data::PLAY,
            Self::Pause => icon_data::PAUSE,
            Self::Square => icon_data::SQUARE,
            Self::RefreshCw => icon_data::REFRESH_CW,
            Self::Volume2 => icon_data::VOLUME_2,
            Self::VolumeX => icon_data::VOLUME_X,
            Self::Maximize => icon_data::MAXIMIZE,
            Self::Minimize => icon_data::MINIMIZE,
            Self::Settings => icon_data::SETTINGS,
            Self::PictureInPicture2 => icon_data::PICTURE_IN_PICTURE_2,
            Self::ListVideo => icon_data::LIST_VIDEO,
            Self::MoreVertical => icon_data::MORE_VERTICAL,
            Self::BarChart3 => icon_data::BAR_CHART_3,
            Self::ChevronLeft => icon_data::CHEVRON_LEFT,
            Self::ChevronRight => icon_data::CHEVRON_RIGHT,
            Self::Captions => icon_data::CAPTIONS,
            Self::AudioLines => icon_data::AUDIO_LINES,
        }
    }

    /// Render the icon as an iced SVG widget.
    pub fn view(self, size: u32, color: Color) -> svg::Svg<'static> {
        svg::Svg::new(svg::Handle::from_memory(self.svg()))
            .width(size)
            .height(size)
            .style(move |_, _| svg::Style { color: Some(color) })
    }
}
