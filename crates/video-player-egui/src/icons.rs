use std::{collections::HashMap, hash::Hash};

use egui::{Color32, ColorImage, Context, Painter, Pos2, Rect, TextureHandle, TextureOptions};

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
}

/// Reusable rasterized icon textures for egui UIs. Custom UIs can share this
/// cache to draw the bundled Lucide icons with the same scaling behavior as
/// the built-in control bar.
#[derive(Default)]
pub struct IconCache {
    textures: HashMap<(Icon, u32), TextureHandle>,
}

impl IconCache {
    /// Drop all cached icon textures (for example after changing egui context).
    pub fn clear(&mut self) {
        self.textures.clear();
    }

    pub fn paint(
        &mut self,
        ctx: &Context,
        painter: &Painter,
        rect: Rect,
        icon: Icon,
        color: Color32,
    ) {
        let density = ctx.pixels_per_point().clamp(1.0, 3.0);
        let pixels = ((rect.width().max(rect.height()) * density).ceil() as u32).clamp(8, 192);
        let key = (icon, pixels);
        let texture = self.textures.entry(key).or_insert_with(|| {
            let image = rasterize(icon.svg(), pixels)
                .unwrap_or_else(|| ColorImage::new([1, 1], vec![Color32::TRANSPARENT]));
            ctx.load_texture(
                format!("video-player-icon-{icon:?}-{pixels}"),
                image,
                TextureOptions::LINEAR,
            )
        });
        painter.image(
            texture.id(),
            rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            color,
        );
    }
}

fn rasterize(svg: &[u8], pixels: u32) -> Option<ColorImage> {
    let tree = resvg::usvg::Tree::from_data(svg, &resvg::usvg::Options::default()).ok()?;
    let size = tree.size();
    let scale = pixels as f32 / size.width().max(1.0);
    let mut pixmap = resvg::tiny_skia::Pixmap::new(pixels, pixels)?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let colors = pixmap
        .pixels()
        .iter()
        .map(|pixel| {
            let alpha = pixel.alpha();
            Color32::from_rgba_premultiplied(alpha, alpha, alpha, alpha)
        })
        .collect();
    Some(ColorImage::new([pixels as usize, pixels as usize], colors))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rasterizes_embedded_lucide_icons() {
        for icon in [
            Icon::Play,
            Icon::Pause,
            Icon::Square,
            Icon::RefreshCw,
            Icon::Volume2,
            Icon::VolumeX,
            Icon::Maximize,
            Icon::Minimize,
            Icon::Settings,
            Icon::PictureInPicture2,
            Icon::ListVideo,
            Icon::MoreVertical,
            Icon::BarChart3,
            Icon::ChevronLeft,
            Icon::ChevronRight,
            Icon::Captions,
            Icon::AudioLines,
        ] {
            let image = rasterize(icon.svg(), 32).expect("icon SVG parses");
            assert!(
                image.pixels().iter().any(|pixel| pixel.a() > 0),
                "{icon:?} rendered empty"
            );
        }
    }
}
