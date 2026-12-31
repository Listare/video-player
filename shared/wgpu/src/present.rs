//! Present decoded frames in an existing wgpu render pass.

use std::{collections::VecDeque, num::NonZeroU32, sync::Mutex};
use wgpu::util::DeviceExt;

use video_player_core::Error;

use crate::VideoFrame;

/// Rectangle in attachment pixels, measured from the top-left corner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VideoRect {
    /// Left edge in pixels.
    pub x: f32,
    /// Top edge in pixels.
    pub y: f32,
    /// Horizontal extent in pixels.
    pub width: f32,
    /// Vertical extent in pixels.
    pub height: f32,
}

fn display_size(width: u32, height: u32, sar: (u32, u32), rotation: u16) -> (f32, f32) {
    let width = width as f32 * sar.0.max(1) as f32 / sar.1.max(1) as f32;
    let height = height as f32;
    if matches!(rotation, 90 | 270) {
        (height, width)
    } else {
        (width, height)
    }
}

// Inverse rotation about the texture center, in top-left coordinates.
fn uv_matrix(rotation: u16, mirrored: bool) -> [f32; 4] {
    let mut m = match rotation {
        90 => [0., 1., -1., 0.],
        180 => [-1., 0., 0., -1.],
        270 => [0., -1., 1., 0.],
        _ => [1., 0., 0., 1.],
    };
    if mirrored {
        m[0] *= -1.;
        m[2] *= -1.;
    }
    m
}

impl VideoFrame {
    /// Size in square pixels after applying sample aspect ratio and rotation.
    pub fn display_size(&self) -> (f32, f32) {
        display_size(
            self.texture.width(),
            self.texture.height(),
            self.sample_aspect_ratio,
            self.rotation,
        )
    }

    /// Convert a normalized display coordinate to a texture coordinate.
    pub fn texture_uv(&self, x: f32, y: f32) -> (f32, f32) {
        let [a, b, c, d] = uv_matrix(self.rotation, self.mirrored);
        (
            0.5 + a * (x - 0.5) + b * (y - 0.5),
            0.5 + c * (x - 0.5) + d * (y - 0.5),
        )
    }
}

impl VideoFrame {
    /// Render an upright square-pixel PNG without UI overlays. The device and
    /// queue must own this frame. This call waits for the readback to finish.
    pub fn screenshot_png(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Result<Vec<u8>, Error> {
        let (w, h) = self.display_size();
        let (width, height) = (w.round().max(1.) as u32, h.round().max(1.) as u32);
        let limit = device.limits().max_texture_dimension_2d;
        if width > limit || height > limit {
            return Err(Error::InvalidFrame);
        }
        let stride = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let length = u64::from(stride) * u64::from(height);
        if length > device.limits().max_buffer_size {
            return Err(Error::InvalidFrame);
        }
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let size = crate::video::extent(width, height);
        let image = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("screenshot"),
            size,
            format,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            view_formats: &[],
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        });
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("screenshot readback"),
            size: length,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let renderer = VideoRenderer::new(
            device,
            &VideoPassLayout {
                color_formats: &[Some(format)],
                color_attachment: 0,
                depth_stencil_format: None,
                sample_count: 1,
                multiview_mask: None,
            },
        )?;
        let viewport = VideoRect::new(0., 0., width as f32, height as f32);
        let draw = renderer.prepare(self, viewport, viewport)?;
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let view = image.create_view(&Default::default());
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            draw.draw_last(&mut pass);
        }
        encoder.copy_texture_to_buffer(
            image.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: None,
                },
            },
            size,
        );
        let index = queue.submit([encoder.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(index),
                timeout: None,
            })
            .map_err(|e| Error::Graphics(e.to_string()))?;
        rx.recv()
            .map_err(|e| Error::Graphics(e.to_string()))?
            .map_err(|e| Error::Graphics(e.to_string()))?;
        let mapped = buffer.slice(..).get_mapped_range();
        #[cfg(wgpu_30)]
        let mapped = mapped.map_err(|e| Error::Graphics(e.to_string()))?;
        let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
        for row in mapped.chunks_exact(stride as usize) {
            pixels.extend_from_slice(&row[..width as usize * 4]);
        }
        drop(mapped);
        buffer.unmap();
        let mut output = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut output, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().map_err(|e| Error::Io(e.into()))?;
            writer
                .write_image_data(&pixels)
                .map_err(|e| Error::Io(e.into()))?;
            writer.finish().map_err(|e| Error::Io(e.into()))?;
        }
        Ok(output)
    }
}

impl VideoRect {
    /// Construct a rectangle in attachment coordinates. Use positive dimensions.
    pub fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Center a frame in this rectangle while retaining its aspect ratio.
    pub fn fit(self, frame_width: u32, frame_height: u32) -> Self {
        self.fit_size(frame_width as f32, frame_height as f32)
    }

    /// Fit the displayed frame, including sample aspect ratio and rotation.
    pub fn fit_frame(self, frame: &VideoFrame) -> Self {
        let (width, height) = frame.display_size();
        self.fit_size(width, height)
    }

    fn fit_size(self, frame_width: f32, frame_height: f32) -> Self {
        let scale = (self.width / frame_width).min(self.height / frame_height);
        let width = (frame_width * scale).min(self.width);
        let height = (frame_height * scale).min(self.height);
        Self::new(
            self.x + (self.width - width) / 2.0,
            self.y + (self.height - height) / 2.0,
            width,
            height,
        )
    }

    fn is_valid(self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.width > 0.0
            && self.height > 0.0
    }
}

/// Attachment layout of the render passes where this renderer will be used.
pub struct VideoPassLayout<'a> {
    /// Formats in render-pass slot order, including unused slots.
    pub color_formats: &'a [Option<wgpu::TextureFormat>],
    /// Index of the color attachment that receives the video.
    pub color_attachment: usize,
    /// Depth and stencil attachment format, if present.
    pub depth_stencil_format: Option<wgpu::TextureFormat>,
    /// Sample count shared by the render targets.
    pub sample_count: u32,
    /// Active view mask for a multiview pass, or None for a single view.
    pub multiview_mask: Option<NonZeroU32>,
}

/// A presentation pipeline reusable across frames and passes with matching layouts.
pub struct VideoRenderer {
    device: wgpu::Device,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    cache: Mutex<DrawCache>,
}

// Keep a bounded working set for the player's recycled textures. Cache keys
// use clip coordinates so changing a frame does not recreate its geometry.
#[derive(Default)]
struct DrawCache {
    geometry: VecDeque<Geometry>,
    views: VecDeque<(wgpu::Texture, wgpu::TextureView)>,
    bindings: VecDeque<CachedBinding>,
}

struct Geometry {
    clip: [f32; 8],
    uniform: wgpu::Buffer,
}

struct CachedBinding {
    texture: wgpu::Texture,
    clip: [f32; 8],
    group: wgpu::BindGroup,
}

const CACHE_ENTRIES: usize = 16;

impl VideoRenderer {
    /// Create a pipeline for the given pass layout on the device that owns the video frames.
    pub fn new(device: &wgpu::Device, pass: &VideoPassLayout<'_>) -> Result<Self, Error> {
        let format = pass
            .color_formats
            .get(pass.color_attachment)
            .copied()
            .flatten()
            .ok_or(Error::Configuration("video color attachment is missing"))?;
        let targets: Vec<_> = pass
            .color_formats
            .iter()
            .enumerate()
            .map(|(index, format)| {
                format.map(|format| wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: if index == pass.color_attachment {
                        wgpu::ColorWrites::ALL
                    } else {
                        wgpu::ColorWrites::empty()
                    },
                })
            })
            .collect();
        let source = include_str!("present.wgsl")
            .replace("VIDEO_OUTPUT_LOCATION", &pass.color_attachment.to_string())
            .replace(
                "VIDEO_SRGB_TARGET",
                if format.is_srgb() { "true" } else { "false" },
            );
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("video presentation shader"),
            source: wgpu::ShaderSource::Wgsl(source.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("video presentation"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vertex"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: pass
                .depth_stencil_format
                .map(|format| wgpu::DepthStencilState {
                    format,
                    depth_write_enabled: {
                        #[cfg(wgpu_27)]
                        {
                            false
                        }
                        #[cfg(wgpu_30)]
                        {
                            format.has_depth_aspect().then_some(false)
                        }
                    },
                    depth_compare: {
                        #[cfg(wgpu_27)]
                        {
                            wgpu::CompareFunction::Always
                        }
                        #[cfg(wgpu_30)]
                        {
                            format
                                .has_depth_aspect()
                                .then_some(wgpu::CompareFunction::Always)
                        }
                    },
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
            multisample: wgpu::MultisampleState {
                count: pass.sample_count,
                ..Default::default()
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fragment"),
                compilation_options: Default::default(),
                targets: &targets,
            }),
            #[cfg(wgpu_27)]
            multiview: pass.multiview_mask,
            #[cfg(wgpu_30)]
            multiview_mask: pass.multiview_mask,
            cache: None,
        });
        let layout = pipeline.get_bind_group_layout(0);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("video presentation sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Ok(Self {
            device: device.clone(),
            pipeline,
            layout,
            sampler,
            cache: Mutex::default(),
        })
    }

    /// Prepare an immutable draw. `viewport` is the pass's current viewport in
    /// pixels, typically the full attachment. The pass's active scissor applies.
    /// Retain the frame until the command buffer using it has been submitted.
    pub fn prepare<'a>(
        &'a self,
        frame: &'a VideoFrame,
        rectangle: VideoRect,
        viewport: VideoRect,
    ) -> Result<VideoDraw<'a>, Error> {
        if !rectangle.is_valid() || !viewport.is_valid() {
            return Err(Error::Configuration(
                "video rectangle and viewport must be finite with positive sizes",
            ));
        }
        let [a, b, c, d] = uv_matrix(frame.rotation, frame.mirrored);
        let values = [
            2.0 * ((rectangle.x - viewport.x) / viewport.width) - 1.0,
            1.0 - 2.0 * ((rectangle.y - viewport.y) / viewport.height),
            2.0 * (rectangle.width / viewport.width),
            -2.0 * (rectangle.height / viewport.height),
            a,
            b,
            c,
            d,
        ];
        if values.iter().any(|value| !value.is_finite()) {
            return Err(Error::Configuration(
                "video rectangle exceeds viewport coordinate range",
            ));
        }
        let mut cache = self
            .cache
            .lock()
            .expect("video presentation cache poisoned");
        if let Some(index) = cache
            .bindings
            .iter()
            .position(|binding| binding.texture == frame.texture && binding.clip == values)
        {
            let hit = cache.bindings.remove(index).expect("cache index was found");
            let bind_group = hit.group.clone();
            cache.bindings.push_front(hit);
            return Ok(VideoDraw {
                pipeline: &self.pipeline,
                bind_group,
                _frame: frame,
            });
        }
        let geometry =
            if let Some(index) = cache.geometry.iter().position(|entry| entry.clip == values) {
                cache
                    .geometry
                    .remove(index)
                    .expect("geometry index was found")
            } else {
                let mut bytes = [0u8; 32];
                for (chunk, value) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(values) {
                    *chunk = value.to_ne_bytes();
                }
                Geometry {
                    clip: values,
                    uniform: self
                        .device
                        .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: Some("video rectangle"),
                            contents: &bytes,
                            usage: wgpu::BufferUsages::UNIFORM,
                        }),
                }
            };
        let view_entry = if let Some(index) = cache
            .views
            .iter()
            .position(|(texture, _)| *texture == frame.texture)
        {
            cache.views.remove(index).expect("view index was found")
        } else {
            (
                frame.texture.clone(),
                frame.texture.create_view(&Default::default()),
            )
        };
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("video presentation resources"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view_entry.1),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: geometry.uniform.as_entire_binding(),
                },
            ],
        });
        cache.views.push_front(view_entry);
        cache.views.truncate(CACHE_ENTRIES);
        cache.geometry.push_front(geometry);
        cache.geometry.truncate(CACHE_ENTRIES);
        cache.bindings.push_front(CachedBinding {
            texture: frame.texture.clone(),
            clip: values,
            group: bind_group.clone(),
        });
        cache.bindings.truncate(CACHE_ENTRIES);
        Ok(VideoDraw {
            pipeline: &self.pipeline,
            bind_group,
            _frame: frame,
        })
    }
}

/// A draw prepared by [VideoRenderer::prepare]. It borrows the frame and pipeline for use in a compatible render pass.
pub struct VideoDraw<'a> {
    pipeline: &'a wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup,
    _frame: &'a VideoFrame,
}

impl VideoDraw<'_> {
    /// Draw inside the current pass and then rebind caller-owned state.
    ///
    /// wgpu exposes no state getters or state stack. The callback must restore
    /// the previous pipeline, bind group 0 (including dynamic offsets), and
    /// any immediate values affected by a pipeline change. Viewport, scissor,
    /// stencil reference, blend constant, and vertex/index buffers are untouched.
    pub fn draw<'pass>(
        &self,
        pass: &mut wgpu::RenderPass<'pass>,
        restore: impl FnOnce(&mut wgpu::RenderPass<'pass>),
    ) {
        self.draw_last(pass);
        restore(pass);
    }

    /// Draw when no caller draw state needs to be preserved, e.g. at pass end.
    pub fn draw_last(&self, pass: &mut wgpu::RenderPass<'_>) {
        pass.set_pipeline(self.pipeline);
        pass.set_bind_group(0, &self.bind_group, &[]);
        pass.draw(0..6, 0..1);
    }
}

#[cfg(test)]
mod tests {
    use super::VideoRect;

    #[test]
    fn anamorphic_portrait_applies_sar_before_rotation() {
        assert_eq!(super::display_size(720, 576, (16, 15), 90), (576., 768.));
        assert_eq!(super::display_size(720, 576, (16, 15), 180), (768., 576.));
        assert_eq!(super::uv_matrix(0, true), [-1., 0., 0., 1.]);
        assert_eq!(super::uv_matrix(90, true), [0., 1., 1., 0.]);
        assert_eq!(super::uv_matrix(180, true), [1., 0., 0., -1.]);
        assert_eq!(super::uv_matrix(270, true), [0., -1., -1., 0.]);
        assert_eq!(super::uv_matrix(90, false), [0., 1., -1., 0.]);
        assert_eq!(super::uv_matrix(270, false), [0., -1., 1., 0.]);
    }

    #[test]
    fn fit_centers_video_in_wide_and_tall_rectangles() {
        assert_eq!(
            VideoRect::new(10.0, 20.0, 960.0, 540.0).fit(640, 480),
            VideoRect::new(130.0, 20.0, 720.0, 540.0),
        );
        assert_eq!(
            VideoRect::new(10.0, 20.0, 800.0, 600.0).fit(1600, 900),
            VideoRect::new(10.0, 95.0, 800.0, 450.0),
        );
    }
}
