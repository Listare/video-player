use std::collections::VecDeque;

use video_player_wgpu_30::{Error, Player, VideoFrame, VideoRect};

/// Owns the displayed frame and caches registrations for recycled video textures.
///
/// Use the same egui-wgpu renderer for `update`, `set_frame`, and `clear`.
/// Call `clear` when removing the widget from a live renderer.
#[derive(Default)]
pub struct VideoWidget {
    frame: Option<VideoFrame>,
    overlay: Option<(std::sync::Arc<VideoFrame>, ::egui::TextureId)>,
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
        self.set_overlay(player.subtitle_frame(), player.device(), renderer);
        Ok(player.is_playing() && !player.is_finished())
    }

    pub(crate) fn frame(&self) -> Option<&VideoFrame> {
        self.frame.as_ref()
    }
    pub(crate) fn set_overlay(
        &mut self,
        overlay: Option<std::sync::Arc<VideoFrame>>,
        device: &wgpu::Device,
        renderer: &mut egui_wgpu::Renderer,
    ) {
        if self.overlay.as_ref().map(|v| &v.0.texture) == overlay.as_ref().map(|f| &f.texture) {
            return;
        }
        if let Some((_, id)) = self.overlay.take() {
            renderer.free_texture(&id);
        }
        if let Some(frame) = overlay {
            let view = frame.texture.create_view(&Default::default());
            self.overlay = Some((
                frame,
                renderer.register_native_texture(device, &view, wgpu::FilterMode::Linear),
            ));
        }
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
        self.paint(ui, bounds);
        response
    }

    /// Paint the current frame into an already allocated rectangle.
    pub(crate) fn paint(&self, ui: &::egui::Ui, bounds: ::egui::Rect) {
        if let (Some(frame), Some((_, id))) = (&self.frame, self.textures.front())
            && bounds.is_positive()
        {
            let rectangle =
                VideoRect::new(bounds.min.x, bounds.min.y, bounds.width(), bounds.height())
                    .fit_frame(frame);
            let mut mesh = ::egui::Mesh::with_texture(*id);
            mesh.add_rect_with_uv(
                ::egui::Rect::from_min_size(
                    ::egui::pos2(rectangle.x, rectangle.y),
                    ::egui::vec2(rectangle.width, rectangle.height),
                ),
                ::egui::Rect::from_min_max(::egui::Pos2::ZERO, ::egui::pos2(1.0, 1.0)),
                ::egui::Color32::WHITE,
            );
            for vertex in &mut mesh.vertices {
                let (u, v) = frame.texture_uv(vertex.uv.x, vertex.uv.y);
                vertex.uv = ::egui::pos2(u, v);
            }
            ui.painter().add(mesh);
            if let Some((_, id)) = &self.overlay {
                ui.painter().image(
                    *id,
                    ::egui::Rect::from_min_size(
                        ::egui::pos2(rectangle.x, rectangle.y),
                        ::egui::vec2(rectangle.width, rectangle.height),
                    ),
                    ::egui::Rect::from_min_max(::egui::Pos2::ZERO, ::egui::pos2(1., 1.)),
                    ::egui::Color32::WHITE,
                );
            }
        }
    }

    /// Release texture registrations on this renderer and drop the displayed frame.
    pub fn clear(&mut self, renderer: &mut egui_wgpu::Renderer) {
        self.clear_textures(renderer);
        self.frame = None;
    }

    /// Free native texture registrations in `renderer` while keeping the
    /// current frame.
    pub fn clear_textures(&mut self, renderer: &mut egui_wgpu::Renderer) {
        if let Some((_, id)) = self.overlay.take() {
            renderer.free_texture(&id);
        }
        for (_, id) in self.textures.drain(..) {
            renderer.free_texture(&id);
        }
    }

    /// Move the current frame's texture registration from `old` to `new`.
    /// Both renderers must use `device`. Used when the player view moves
    /// between windows.
    pub fn move_to_renderer(
        &mut self,
        device: Option<&wgpu::Device>,
        old: &mut egui_wgpu::Renderer,
        new: &mut egui_wgpu::Renderer,
    ) {
        self.clear_textures(old);
        if let (Some(frame), Some(device)) = (&self.frame, device) {
            let view = frame.texture.create_view(&Default::default());
            let id = new.register_native_texture(device, &view, wgpu::FilterMode::Linear);
            self.textures.push_front((frame.texture.clone(), id));
        }
    }

    /// Drop the displayed frame without touching egui renderer registrations.
    pub(crate) fn clear_frame(&mut self) {
        self.frame = None;
    }
}
