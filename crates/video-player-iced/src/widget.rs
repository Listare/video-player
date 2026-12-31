use std::{
    fmt,
    sync::{Arc, OnceLock},
    time::Duration,
};

use iced_widget::{
    Shader,
    core::{Length, Rectangle, mouse},
    shader::{Pipeline, Primitive, Program, Viewport},
};

use video_player_ui::PreviewFrame;
use video_player_wgpu_27::{Error, Player, VideoFrame, VideoPassLayout, VideoRect, VideoRenderer};

/// A video widget tied to one iced wgpu renderer.
#[derive(Default)]
pub struct VideoWidget {
    gpu: Arc<OnceLock<(wgpu::Device, wgpu::Queue)>>,
    frame: Option<(wgpu::Device, Arc<VideoFrame>)>,
    overlay: Option<Arc<VideoFrame>>,
}

impl VideoWidget {
    /// The renderer's device and queue, available after the first render.
    /// Use these to open a player with [Player::open_on_device].
    pub fn gpu(&self) -> Option<(&wgpu::Device, &wgpu::Queue)> {
        self.gpu.get().map(|(device, queue)| (device, queue))
    }

    /// Bind an already opened player's GPU context so the widget can render
    /// frames without waiting for its first render pass.
    pub(crate) fn bind_device(&self, device: &wgpu::Device, queue: &wgpu::Queue) {
        let _ = self.gpu.set((device.clone(), queue.clone()));
    }

    /// Drop the displayed frame without touching the renderer's resources.
    pub(crate) fn clear_frame(&mut self) {
        self.frame = None;
    }

    pub(crate) fn frame(&self) -> Option<&VideoFrame> {
        self.frame.as_ref().map(|(_, f)| f.as_ref())
    }
    pub(crate) fn update_session(&mut self, player: &mut crate::Session) -> Result<(), Error> {
        if let Some(local) = player.player_mut() {
            return self.update(local).map(|_| ());
        }
        if let Some((device, _)) = self.gpu()
            && device != player.device()
        {
            return Err(Error::Configuration("player must use the iced wgpu device"));
        }
        if let Some(frame) = player.update()? {
            self.frame = Some((player.device().clone(), Arc::new(frame)));
        }
        self.overlay = player.subtitle_frame();
        Ok(())
    }

    /// Pump from an iced update message. Returns whether playback needs more ticks.
    /// The player must use the same wgpu device as the iced renderer.
    pub fn update(&mut self, player: &mut Player) -> Result<bool, Error> {
        if let Some((device, _)) = self.gpu()
            && device != player.device()
        {
            return Err(Error::Configuration("player must use the iced wgpu device"));
        }
        if let Some(frame) = player.update()? {
            self.frame = Some((player.device().clone(), Arc::new(frame)));
        }
        self.overlay = player.subtitle_frame();
        Ok(player.is_playing() && !player.is_finished())
    }

    /// A centered, aspect-fitted video. Mount this before opening the player
    /// so the primitive can obtain the renderer's device and queue.
    pub fn view<Message>(&self, width: Length, height: Length) -> Shader<Message, &Self> {
        let (frame_width, frame_height) = self
            .frame
            .as_ref()
            .map_or((1., 1.), |(_, frame)| frame.display_size());
        let natural_length = |length, pixels| match length {
            Length::Shrink => Length::Fixed(pixels),
            length => length,
        };
        Shader::new(self)
            .width(natural_length(width, frame_width))
            .height(natural_length(height, frame_height))
    }
}

impl<Message> Program<Message> for VideoWidget {
    type State = ();
    type Primitive = VideoPrimitive;

    fn draw(&self, _state: &(), _cursor: mouse::Cursor, bounds: Rectangle) -> VideoPrimitive {
        VideoPrimitive {
            gpu: Arc::clone(&self.gpu),
            frame: self.frame.clone(),
            overlay: self.overlay.clone(),
            viewport: VideoRect::new(0.0, 0.0, bounds.width, bounds.height),
        }
    }
}

#[doc(hidden)]
pub struct VideoPrimitive {
    gpu: Arc<OnceLock<(wgpu::Device, wgpu::Queue)>>,
    frame: Option<(wgpu::Device, Arc<VideoFrame>)>,
    overlay: Option<Arc<VideoFrame>>,
    viewport: VideoRect,
}

impl fmt::Debug for VideoPrimitive {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VideoPrimitive")
            .field("viewport", &self.viewport)
            .finish_non_exhaustive()
    }
}

#[doc(hidden)]
pub struct VideoPipeline {
    device: wgpu::Device,
    renderer: VideoRenderer,
}

impl Pipeline for VideoPipeline {
    fn new(device: &wgpu::Device, _queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let renderer = VideoRenderer::new(
            device,
            &VideoPassLayout {
                color_formats: &[Some(format)],
                color_attachment: 0,
                depth_stencil_format: None,
                sample_count: 1,
                multiview_mask: None,
            },
        )
        .expect("iced supplies the video color attachment");
        Self {
            device: device.clone(),
            renderer,
        }
    }
}

impl Primitive for VideoPrimitive {
    type Pipeline = VideoPipeline;

    fn prepare(
        &self,
        _pipeline: &mut VideoPipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _bounds: &Rectangle,
        _viewport: &Viewport,
    ) {
        self.gpu.get_or_init(|| (device.clone(), queue.clone()));
    }

    fn draw(&self, pipeline: &VideoPipeline, pass: &mut wgpu::RenderPass<'_>) -> bool {
        if let Some((device, frame)) = &self.frame
            && device == &pipeline.device
        {
            // iced sets a viewport for the entire widget and a scissor for
            // its visible portion. Fit in the viewport so clipping does not
            // stretch or reposition the picture.
            let rect = self.viewport.fit_frame(frame);
            if let Ok(draw) = pipeline.renderer.prepare(frame, rect, self.viewport) {
                draw.draw_last(pass);
            }
            if let Some(overlay) = &self.overlay
                && let Ok(draw) = pipeline.renderer.prepare(overlay, rect, self.viewport)
            {
                draw.draw_last(pass);
            }
        }
        true
    }
}

/// Lightweight wgpu shader program for displaying a timeline hover thumbnail
/// without requiring `iced_core::image::Renderer` on the host renderer.
pub(crate) struct PreviewThumbnail {
    frame: PreviewFrame,
}

impl PreviewThumbnail {
    pub(crate) fn new(frame: PreviewFrame) -> Self {
        Self { frame }
    }

    pub(crate) fn view<Message>(self, width: f32, height: f32) -> Shader<Message, Self> {
        Shader::new(self)
            .width(Length::Fixed(width))
            .height(Length::Fixed(height))
    }
}

impl<Message> Program<Message> for PreviewThumbnail {
    type State = ();
    type Primitive = PreviewPrimitive;

    fn draw(&self, _state: &(), _cursor: mouse::Cursor, bounds: Rectangle) -> PreviewPrimitive {
        PreviewPrimitive {
            frame: self.frame.clone(),
            viewport: VideoRect::new(0.0, 0.0, bounds.width, bounds.height),
        }
    }
}

#[doc(hidden)]
pub(crate) struct PreviewPrimitive {
    frame: PreviewFrame,
    viewport: VideoRect,
}

impl fmt::Debug for PreviewPrimitive {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreviewPrimitive")
            .field("width", &self.frame.width)
            .field("height", &self.frame.height)
            .finish()
    }
}

#[doc(hidden)]
pub(crate) struct PreviewPipeline {
    renderer: VideoRenderer,
    uploaded: Option<(Duration, u32, u32, VideoFrame)>,
}

impl Pipeline for PreviewPipeline {
    fn new(device: &wgpu::Device, _queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let renderer = VideoRenderer::new(
            device,
            &VideoPassLayout {
                color_formats: &[Some(format)],
                color_attachment: 0,
                depth_stencil_format: None,
                sample_count: 1,
                multiview_mask: None,
            },
        )
        .expect("iced supplies the preview color attachment");
        Self {
            renderer,
            uploaded: None,
        }
    }
}

impl Primitive for PreviewPrimitive {
    type Pipeline = PreviewPipeline;

    fn prepare(
        &self,
        pipeline: &mut PreviewPipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _bounds: &Rectangle,
        _viewport: &Viewport,
    ) {
        let w = self.frame.width;
        let h = self.frame.height;
        if w == 0 || h == 0 {
            return;
        }
        let same = pipeline
            .uploaded
            .as_ref()
            .is_some_and(|(ts, uw, uh, _)| *ts == self.frame.timestamp && *uw == w && *uh == h);
        if same {
            return;
        }
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("video-player-preview-thumbnail"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            texture.as_image_copy(),
            &self.frame.rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * 4),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        pipeline.uploaded = Some((
            self.frame.timestamp,
            w,
            h,
            VideoFrame::from_texture(texture),
        ));
    }

    fn draw(&self, pipeline: &PreviewPipeline, pass: &mut wgpu::RenderPass<'_>) -> bool {
        if let Some((_, _, _, frame)) = &pipeline.uploaded
            && let Ok(draw) = pipeline
                .renderer
                .prepare(frame, self.viewport, self.viewport)
        {
            draw.draw_last(pass);
        }
        true
    }
}
