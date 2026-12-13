//! Native GPU texture widget for egui 0.37 and egui-wgpu.

use std::collections::VecDeque;

use crate::{Error, Player, VideoFrame};

/// Owns the displayed frame and caches registrations for recycled video textures.
///
/// Use the same egui-wgpu renderer for `update`, `set_frame`, and `clear`.
/// Call `clear` when removing the widget from a live renderer.
#[derive(Default)]
pub struct VideoWidget {
    frame: Option<VideoFrame>,
    textures: VecDeque<(wgpu::Texture, ::egui::TextureId)>,
}

impl VideoWidget {
    /// Pump playback before building the egui UI. Returns whether playback is active.
    pub fn update(
        &mut self,
        player: &mut Player,
        renderer: &mut egui_wgpu::Renderer,
    ) -> Result<bool, Error> {
        if let Some(frame) = player.update()? {
            self.set_frame(frame, player.device(), renderer);
        }
        Ok(player.is_playing() && !player.is_finished())
    }

    /// Install a frame produced on the renderer's wgpu device.
    pub fn set_frame(
        &mut self,
        frame: VideoFrame,
        device: &wgpu::Device,
        renderer: &mut egui_wgpu::Renderer,
    ) {
        let entry = if let Some(index) = self
            .textures
            .iter()
            .position(|(texture, _)| *texture == frame.texture)
        {
            self.textures
                .remove(index)
                .expect("texture index was found")
        } else {
            let view = frame.texture.create_view(&Default::default());
            let id = renderer.register_native_texture(device, &view, wgpu::FilterMode::Linear);
            (frame.texture.clone(), id)
        };
        self.textures.push_front(entry);
        if self.textures.len() > 16
            && let Some((_, id)) = self.textures.pop_back()
        {
            renderer.free_texture(&id);
        }
        self.frame = Some(frame);
    }

    /// Show a centered, aspect-correct video in the requested logical size.
    pub fn show(&self, ui: &mut ::egui::Ui, size: ::egui::Vec2) -> ::egui::Response {
        let (bounds, response) = ui.allocate_exact_size(size, ::egui::Sense::hover());
        if let (Some(frame), Some((_, id))) = (&self.frame, self.textures.front())
            && bounds.is_positive()
        {
            let rectangle =
                crate::VideoRect::new(bounds.min.x, bounds.min.y, bounds.width(), bounds.height())
                    .fit(frame.texture.width(), frame.texture.height());
            ui.painter().image(
                *id,
                ::egui::Rect::from_min_size(
                    ::egui::pos2(rectangle.x, rectangle.y),
                    ::egui::vec2(rectangle.width, rectangle.height),
                ),
                ::egui::Rect::from_min_max(::egui::Pos2::ZERO, ::egui::pos2(1.0, 1.0)),
                ::egui::Color32::WHITE,
            );
        }
        response
    }

    pub fn clear(&mut self, renderer: &mut egui_wgpu::Renderer) {
        for (_, id) in self.textures.drain(..) {
            renderer.free_texture(&id);
        }
        self.frame = None;
    }
}
