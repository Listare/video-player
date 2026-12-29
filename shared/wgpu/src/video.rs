use std::sync::{Arc, Mutex, MutexGuard};

use ash::vk::{self, Handle};
use wgpu::hal::vulkan::Api;

use video_player_core::backend::VulkanFrame;
use video_player_core::{DecodeMethod, Decoder, Error, FrameInfo};

use crate::vulkan;

const OUTPUT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const PARAMS_SIZE: u64 = 48;
#[cfg(any(target_os = "linux", windows))]
const P010_FEATURES: wgpu::Features =
    wgpu::Features::TEXTURE_FORMAT_P010.union(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM);

#[cfg(any(target_os = "linux", windows))]
pub(crate) fn planar_features(adapter: &wgpu::Adapter) -> wgpu::Features {
    let available = adapter.features();
    let mut features = available & wgpu::Features::TEXTURE_FORMAT_NV12;
    if available.contains(P010_FEATURES) {
        features |= P010_FEATURES;
    }
    features
}

struct Entry {
    hardware: bool,
    texture: wgpu::Texture,
}

/// Recycles the RGBA output textures of dropped frames.
///
/// A texture is only handed out again once the caller drops the `VideoFrame`
/// that owns it, so the decoder never writes into a texture the caller still
/// holds.
#[derive(Default)]
pub(crate) struct Recycler {
    capacity: usize,
    entries: Mutex<Vec<Entry>>,
}

impl Recycler {
    fn lock(&self) -> MutexGuard<'_, Vec<Entry>> {
        // A panic while a texture was being recycled must not turn into an abort
        // during unwinding.
        self.entries
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn take(&self, size: wgpu::Extent3d, hardware: bool) -> Option<wgpu::Texture> {
        let mut entries = self.lock();
        let index = entries.iter().position(|entry| {
            entry.hardware == hardware
                && entry.texture.width() == size.width
                && entry.texture.height() == size.height
                && entry.texture.depth_or_array_layers() == size.depth_or_array_layers
        })?;
        Some(entries.swap_remove(index).texture)
    }

    pub fn recycle(&self, texture: wgpu::Texture, hardware: bool) {
        let mut entries = self.lock();
        if entries.len() < self.capacity {
            entries.push(Entry { hardware, texture });
        }
    }
}

pub(crate) struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: Option<wgpu::RenderPipeline>,
    recycler: Arc<Recycler>,
    rgba: Vec<u8>,
    params: Option<wgpu::Buffer>,
    last_params: Vec<u8>,
}

impl Renderer {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, buffered_frames: usize) -> Self {
        Self {
            device: device.clone(),
            queue: queue.clone(),
            pipeline: None,
            // Frames waiting in the decoded queue plus the one the caller holds.
            recycler: Arc::new(Recycler {
                capacity: buffered_frames.saturating_add(2),
                entries: Mutex::new(Vec::new()),
            }),
            rgba: Vec::new(),
            params: None,
            last_params: Vec::new(),
        }
    }

    pub fn recycler(&self) -> Arc<Recycler> {
        Arc::clone(&self.recycler)
    }

    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    pub fn render(
        &mut self,
        decoder: &mut Decoder,
        info: FrameInfo,
        decode_config: Option<&Arc<vulkan::DecodeConfig>>,
        method: DecodeMethod,
    ) -> Result<(wgpu::Texture, DecodeMethod), Error> {
        let visible = visible_extent(info)?;

        let limit = self.device.limits().max_texture_dimension_2d;
        if visible.width > limit || visible.height > limit {
            return Err(Error::InvalidFrame);
        }
        if method.is_zero_copy() {
            if let Some(config) = decode_config
                && let Some(frame) = decoder.vulkan_frame()?
            {
                let target = self.target(visible, true);
                self.render_vulkan(decoder, info, &frame, &target, config)?;
                return Ok((target, method));
            }

            #[cfg(target_os = "linux")]
            match crate::vaapi::Frame::import(&self.device, decoder, info) {
                Ok(Some(frame)) => {
                    let target = self.target(visible, true);
                    let acquire = frame.ownership_barrier(&self.device, true)?;
                    let convert = self
                        .encode_conversion(info, &frame.texture, 0, &target)
                        .finish();
                    let release = frame.ownership_barrier(&self.device, false)?;
                    self.submit_and_wait([acquire, convert, release])?;
                    return Ok((target, method));
                }
                Err(error) => return Err(error),
                Ok(None) => {}
            }

            #[cfg(windows)]
            if let Some(frame) = crate::d3d12::Frame::import(&self.device, decoder, info)
                .or_else(|| crate::d3d12::Frame::import_d3d11(&self.device, decoder, info))
            {
                let target = self.target(visible, true);
                let mut encoder =
                    self.encode_conversion(info, &frame.texture, frame.layer, &target);
                // Return the layer to COMMON before FFmpeg can use it again as a reference.
                encoder.transition_resources(
                    std::iter::empty(),
                    [wgpu::TextureTransition {
                        texture: &frame.texture,
                        selector: None,
                        state: wgpu::TextureUses::PRESENT,
                    }]
                    .into_iter(),
                );
                self.submit_and_wait([encoder.finish()])?;
                return Ok((target, method));
            }

            return Err(Error::Hardware(
                "the decoded frame cannot be sampled without readback",
            ));
        }
        let target = self.target(visible, false);
        let stride = visible.width.checked_mul(4).ok_or(Error::InvalidFrame)?;
        // libswscale may use SIMD past the row's nominal end.
        let padded_stride = stride.next_multiple_of(64);
        let size = (padded_stride as usize)
            .checked_mul(visible.height as usize)
            .and_then(|size| size.checked_add(64))
            .ok_or(Error::InvalidFrame)?;
        self.rgba.resize(size, 0);
        decoder.output(video_player_core::VideoTarget::Rgba {
            pixels: &mut self.rgba,
            stride: padded_stride as i32,
            width: visible.width as i32,
            height: visible.height as i32,
        })?;
        self.queue.write_texture(
            target.as_image_copy(),
            &self.rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded_stride),
                rows_per_image: Some(visible.height),
            },
            visible,
        );
        Ok((target, method))
    }

    fn target(&self, size: wgpu::Extent3d, hardware: bool) -> wgpu::Texture {
        self.recycler
            .take(size, hardware)
            .unwrap_or_else(|| self.create_target(size, hardware))
    }

    pub(crate) fn submit_and_wait(
        &self,
        commands: impl IntoIterator<Item = wgpu::CommandBuffer>,
    ) -> Result<(), Error> {
        let submission = self.queue.submit(commands);
        // FFmpeg can reuse this frame as a decode reference in the next call.
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: None,
            })
            .map_err(|error| Error::Graphics(error.to_string()))?;
        Ok(())
    }

    fn create_target(&self, size: wgpu::Extent3d, hardware: bool) -> wgpu::Texture {
        self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("video RGBA frame"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: OUTPUT_FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC
                | if hardware {
                    wgpu::TextureUsages::RENDER_ATTACHMENT
                } else {
                    wgpu::TextureUsages::COPY_DST
                },
            view_formats: &[],
        })
    }

    fn render_vulkan(
        &mut self,
        decoder: &mut Decoder,
        info: FrameInfo,
        frame: &VulkanFrame,
        target: &wgpu::Texture,
        config: &Arc<vulkan::DecodeConfig>,
    ) -> Result<(), Error> {
        if vk::Format::from_raw(frame.format as i32) != vk::Format::G8_B8R8_2PLANE_420_UNORM {
            return Err(Error::Hardware("Vulkan decoder did not produce NV12"));
        }
        let format = wgpu::TextureFormat::NV12;
        let limit = self.device.limits().max_texture_dimension_2d;
        if !self
            .device
            .features()
            .contains(wgpu::Features::TEXTURE_FORMAT_NV12)
            || !(2..=limit).contains(&frame.width)
            || !(2..=limit).contains(&frame.height)
            || !frame.width.is_multiple_of(2)
            || !frame.height.is_multiple_of(2)
            || info.width as u32 > frame.width
            || info.height as u32 > frame.height
            || frame.image == 0
            || frame.semaphore == 0
            || frame.value == u64::MAX
            || frame.layout == vk::ImageLayout::UNDEFINED.as_raw() as u32
        {
            return Err(Error::Hardware("Vulkan image is incompatible with wgpu"));
        }
        let size = extent(frame.width, frame.height);
        let (hal_desc, desc) = input_descriptors(size, format);
        let hal = unsafe { self.device.as_hal::<Api>() }
            .ok_or(Error::Hardware("wgpu Vulkan device is unavailable"))?;
        let config = Arc::clone(config);
        let retained = decoder.retain_frame()?;
        if let Err(error) = vulkan::transition(&hal, frame, false) {
            unsafe { Decoder::free_frame(retained) };
            return Err(error);
        }
        let retain = move || {
            unsafe { Decoder::free_frame(retained) };
            drop(config);
        };
        // FFmpeg still owns the VkImage. wgpu uses exactly the same image and
        // owns a reference to its AVFrame until all GPU uses are retired.
        #[cfg(wgpu_27)]
        let texture = unsafe {
            hal.texture_from_raw(
                vk::Image::from_raw(frame.image),
                &hal_desc,
                Some(Box::new(retain)),
            )
        };
        #[cfg(wgpu_30)]
        let texture = unsafe {
            hal.texture_from_raw(
                vk::Image::from_raw(frame.image),
                &hal_desc,
                Some(Box::new(retain)),
                wgpu::hal::vulkan::TextureMemory::External,
            )
        };
        drop(hal);
        let texture = unsafe {
            #[cfg(wgpu_27)]
            {
                self.device.create_texture_from_hal::<Api>(texture, &desc)
            }
            #[cfg(wgpu_30)]
            {
                self.device.create_texture_from_hal::<Api>(
                    texture,
                    &desc,
                    wgpu::TextureUses::RESOURCE,
                )
            }
        };
        let encoder = self.encode_conversion(info, &texture, 0, target);
        self.queue.submit([encoder.finish()]);
        // Return the layout and timeline value that FFmpeg's reference
        // pictures expect before permitting the next decode operation.
        let hal = unsafe { self.device.as_hal::<Api>() }
            .ok_or(Error::Hardware("wgpu Vulkan device is unavailable"))?;
        vulkan::transition(&hal, frame, true)?;
        decoder.vulkan_release(frame.value + 1);
        Ok(())
    }

    fn encode_conversion(
        &mut self,
        info: FrameInfo,
        texture: &wgpu::Texture,
        layer: u32,
        target: &wgpu::Texture,
    ) -> wgpu::CommandEncoder {
        let y = texture.create_view(&wgpu::TextureViewDescriptor {
            aspect: wgpu::TextureAspect::Plane0,
            dimension: Some(wgpu::TextureViewDimension::D2),
            base_array_layer: layer,
            array_layer_count: Some(1),
            ..Default::default()
        });
        let uv = texture.create_view(&wgpu::TextureViewDescriptor {
            aspect: wgpu::TextureAspect::Plane1,
            dimension: Some(wgpu::TextureViewDimension::D2),
            base_array_layer: layer,
            array_layer_count: Some(1),
            ..Default::default()
        });
        let params = conversion_params(
            info,
            target.width(),
            target.height(),
            texture.format() == wgpu::TextureFormat::P010,
        );
        let pipeline = self
            .pipeline
            .get_or_insert_with(|| create_pipeline(&self.device));
        if self.params.is_none() {
            self.params = Some(self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("video conversion parameters"),
                size: PARAMS_SIZE,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }
        let uniform = self
            .params
            .as_ref()
            .expect("conversion buffer is initialized");
        if self.last_params != params {
            self.queue.write_buffer(uniform, 0, &params);
            self.last_params = params;
        }
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&y),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&uv),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: uniform.as_entire_binding(),
                },
            ],
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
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
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
        encoder
    }
}

#[cfg(any(target_os = "linux", windows))]
pub(crate) fn plane_format(
    device: &wgpu::Device,
    info: FrameInfo,
    width: u32,
    height: u32,
    ten_bit: bool,
) -> Option<wgpu::TextureFormat> {
    let limit = device.limits().max_texture_dimension_2d;
    let (feature, format) = if ten_bit {
        (P010_FEATURES, wgpu::TextureFormat::P010)
    } else {
        (
            wgpu::Features::TEXTURE_FORMAT_NV12,
            wgpu::TextureFormat::NV12,
        )
    };
    (device.features().contains(feature)
        && (2..=limit).contains(&width)
        && (2..=limit).contains(&height)
        && width.is_multiple_of(2)
        && height.is_multiple_of(2)
        && info.width as u32 <= width
        && info.height as u32 <= height)
        .then_some(format)
}

pub(crate) fn input_descriptors(
    size: wgpu::Extent3d,
    format: wgpu::TextureFormat,
) -> (
    wgpu::hal::TextureDescriptor<'static>,
    wgpu::TextureDescriptor<'static>,
) {
    let hal = wgpu::hal::TextureDescriptor {
        label: Some("FFmpeg decode image"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUses::RESOURCE,
        memory_flags: wgpu::hal::MemoryFlags::empty(),
        view_formats: Vec::new(),
    };
    let api = wgpu::TextureDescriptor {
        label: hal.label,
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    };
    (hal, api)
}

fn visible_extent(info: FrameInfo) -> Result<wgpu::Extent3d, Error> {
    if [
        info.crop_left,
        info.crop_top,
        info.crop_right,
        info.crop_bottom,
    ]
    .iter()
    .any(|&value| value < 0)
    {
        return Err(Error::InvalidFrame);
    }
    let dimension = |size: i32, before: i32, after: i32| {
        size.checked_sub(before)
            .and_then(|size| size.checked_sub(after))
            .filter(|&size| size > 0)
            .map(|size| size as u32)
            .ok_or(Error::InvalidFrame)
    };
    Ok(extent(
        dimension(info.width, info.crop_left, info.crop_right)?,
        dimension(info.height, info.crop_top, info.crop_bottom)?,
    ))
}

pub(crate) fn extent(width: u32, height: u32) -> wgpu::Extent3d {
    wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    }
}

fn conversion_params(info: FrameInfo, width: u32, height: u32, ten_bit: bool) -> Vec<u8> {
    let (kr, kb) = match info.matrix {
        1 => (0.2126, 0.0722), // BT.709
        9 => (0.2627, 0.0593), // BT.2020 nonconstant luminance
        2 if height >= 720 => (0.2126, 0.0722),
        _ => (0.299, 0.114), // BT.601
    };
    let (sample_scale, max_code, code_scale) = if ten_bit {
        (65535.0 / 64.0, 1023.0, 4.0)
    } else {
        (255.0, 255.0, 1.0)
    };
    let levels = if info.full_range != 0 {
        [0.0, 1.0 / max_code, 128.0 * code_scale, 1.0 / max_code]
    } else {
        [
            16.0 * code_scale,
            1.0 / (219.0 * code_scale),
            128.0 * code_scale,
            1.0 / (224.0 * code_scale),
        ]
    };
    let values: [f32; 12] = [
        info.crop_left as f32,
        info.crop_top as f32,
        width as f32,
        height as f32,
        levels[0],
        levels[1],
        levels[2],
        levels[3],
        kr,
        kb,
        sample_scale,
        0.0,
    ];
    values.into_iter().flat_map(f32::to_ne_bytes).collect()
}

fn create_pipeline(device: &wgpu::Device) -> wgpu::RenderPipeline {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("video YUV conversion"),
        source: wgpu::ShaderSource::Wgsl(include_str!("convert.wgsl").into()),
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("video YUV conversion"),
        layout: None,
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vertex"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fragment"),
            compilation_options: Default::default(),
            targets: &[Some(OUTPUT_FORMAT.into())],
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        #[cfg(wgpu_27)]
        multiview: None,
        #[cfg(wgpu_30)]
        multiview_mask: None,
        cache: None,
    })
}
