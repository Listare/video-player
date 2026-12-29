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
        let frame_width = frame_width as f32;
        let frame_height = frame_height as f32;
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
    clip: [f32; 4],
    uniform: wgpu::Buffer,
}

struct CachedBinding {
    texture: wgpu::Texture,
    clip: [f32; 4],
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
                    blend: None,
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
        let values = [
            2.0 * ((rectangle.x - viewport.x) / viewport.width) - 1.0,
            1.0 - 2.0 * ((rectangle.y - viewport.y) / viewport.height),
            2.0 * (rectangle.width / viewport.width),
            -2.0 * (rectangle.height / viewport.height),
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
                let mut bytes = [0u8; 16];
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
