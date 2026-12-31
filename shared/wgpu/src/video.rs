use std::sync::{Arc, Mutex, MutexGuard};

use ash::vk::{self, Handle};
use std::sync::atomic::{AtomicU64, Ordering};
use wgpu::hal::vulkan::Api;

use video_player_core::backend::VulkanFrame;
use video_player_core::{DecodeMethod, Decoder, Error, FrameInfo};

use crate::vulkan;

use video_player_core::VideoOutput;
const PARAMS_SIZE: u64 = 80;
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

    pub(crate) fn take(&self, size: wgpu::Extent3d, hardware: bool) -> Option<wgpu::Texture> {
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

// Only one timestamp readback is pending. Subsequent frames never wait
// for a measurement and the callback doesn't borrow the renderer.
struct Timer {
    query: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    read: wgpu::Buffer,
    pending: Arc<std::sync::atomic::AtomicBool>,
    ns: Arc<AtomicU64>,
    period: f32,
}
impl Timer {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Self> {
        if !device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
            return None;
        }
        let buffer = |usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("conversion timestamps"),
                size: 16,
                usage,
                mapped_at_creation: false,
            })
        };
        Some(Self {
            query: device.create_query_set(&wgpu::QuerySetDescriptor {
                label: None,
                ty: wgpu::QueryType::Timestamp,
                count: 2,
            }),
            resolve: buffer(wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC),
            read: buffer(wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST),
            pending: Default::default(),
            ns: Default::default(),
            period: queue.get_timestamp_period(),
        })
    }
    fn finish(&self, encoder: &mut wgpu::CommandEncoder) {
        encoder.resolve_query_set(&self.query, 0..2, &self.resolve, 0);
        encoder.copy_buffer_to_buffer(&self.resolve, 0, &self.read, 0, 16);
        let (read, pending, ns, period) = (
            self.read.clone(),
            self.pending.clone(),
            self.ns.clone(),
            self.period,
        );
        encoder.map_buffer_on_submit(&self.read, wgpu::MapMode::Read, .., move |result| {
            if result.is_ok() {
                let view = read.slice(..).get_mapped_range();
                #[cfg(wgpu_27)]
                let view = Some(view);
                #[cfg(wgpu_30)]
                let view = view.ok();
                if let Some(bytes) = view {
                    let begin = u64::from_ne_bytes(bytes[..8].try_into().unwrap());
                    let end = u64::from_ne_bytes(bytes[8..].try_into().unwrap());
                    ns.store(
                        (end.saturating_sub(begin) as f64 * period as f64) as u64,
                        Ordering::Relaxed,
                    );
                    drop(bytes);
                }
                read.unmap();
            }
            pending.store(false, Ordering::Release);
        });
    }
}

pub(crate) struct Renderer {
    #[cfg(test)]
    pub(crate) imported_format: Option<wgpu::TextureFormat>,
    timer: Option<Timer>,
    #[cfg(all(test, target_os = "linux"))]
    surfaces: Vec<(usize, Arc<std::sync::atomic::AtomicBool>)>,
    #[cfg(target_os = "linux")]
    pending:
        std::collections::VecDeque<(wgpu::SubmissionIndex, Arc<std::sync::atomic::AtomicBool>)>,
    output: VideoOutput,
    format: wgpu::TextureFormat,
    lut: wgpu::TextureView,
    calibrated: bool,
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: Option<wgpu::RenderPipeline>,
    recycler: Arc<Recycler>,
    pub(crate) overlays: Arc<Recycler>,
    rgba: Vec<u8>,
    planes: Option<(wgpu::Texture, wgpu::Texture)>,
    params: Option<wgpu::Buffer>,
    last_params: Vec<u8>,
}

impl Renderer {
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        buffered_frames: usize,
        output: VideoOutput,
        profile: Option<&video_player_core::DisplayProfile>,
    ) -> Self {
        let profile = profile.filter(|_| output != VideoOutput::Passthrough10);
        let n = if profile.is_some() { 33 } else { 1 };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("monitor LUT"),
            size: wgpu::Extent3d {
                width: n,
                height: n,
                depth_or_array_layers: n,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: wgpu::TextureFormat::Rgb10a2Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        if let Some(profile) = profile {
            let bytes: Vec<_> = profile.lut().iter().flat_map(|v| v.to_le_bytes()).collect();
            queue.write_texture(
                texture.as_image_copy(),
                &bytes,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(n * 4),
                    rows_per_image: Some(n),
                },
                texture.size(),
            );
        }
        Self {
            timer: Timer::new(device, queue),
            #[cfg(test)]
            imported_format: None,
            #[cfg(target_os = "linux")]
            pending: Default::default(),
            #[cfg(all(test, target_os = "linux"))]
            surfaces: vec![],
            output,
            format: if output == VideoOutput::Sdr8 {
                wgpu::TextureFormat::Rgba8Unorm
            } else {
                wgpu::TextureFormat::Rgb10a2Unorm
            },
            lut: texture.create_view(&Default::default()),
            calibrated: profile.is_some(),
            device: device.clone(),
            queue: queue.clone(),
            pipeline: None,
            // Frames waiting in the decoded queue plus the one the caller holds.
            recycler: Arc::new(Recycler {
                capacity: buffered_frames.saturating_add(2),
                entries: Mutex::new(Vec::new()),
            }),
            overlays: Arc::new(Recycler {
                capacity: 3,
                entries: Mutex::new(Vec::new()),
            }),
            rgba: Vec::new(),
            planes: None,
            params: None,
            last_params: Vec::new(),
        }
    }

    pub fn conversion_time(&self) -> Option<std::time::Duration> {
        let ns = self.timer.as_ref()?.ns.load(Ordering::Relaxed);
        (ns != 0).then(|| std::time::Duration::from_nanos(ns))
    }
    pub fn set_capacity(&mut self, frames: usize) {
        // Old frames keep the previous pool alive until their final draw.
        self.recycler = Arc::new(Recycler {
            capacity: frames.saturating_add(2),
            entries: Default::default(),
        });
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
                    // Keep a native reference independent of wgpu's view cache
                    // until the release barrier has actually executed.
                    let held = decoder.retain_frame()?;
                    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
                    #[cfg(test)]
                    {
                        self.surfaces
                            .retain(|(_, flag)| !flag.load(Ordering::Acquire));
                        assert!(
                            !self.surfaces.iter().any(|(id, _)| *id == frame.surface),
                            "VA surface reused before GPU completion"
                        );
                        self.surfaces.push((frame.surface, done.clone()));
                    }
                    let retired = done.clone();
                    let index = self.queue.submit([acquire, convert, release]);
                    self.queue.on_submitted_work_done(move || {
                        retired.store(true, Ordering::Release);
                        unsafe { Decoder::free_frame(held) };
                    });
                    self.pending.push_back((index, done));
                    self.pending
                        .retain(|(_, done)| !done.load(Ordering::Acquire));
                    if self.pending.len() >= 3 {
                        let (index, _) = self.pending.pop_front().unwrap();
                        self.device
                            .poll(wgpu::PollType::Wait {
                                submission_index: Some(index),
                                timeout: None,
                            })
                            .map_err(|e| Error::Graphics(e.to_string()))?;
                    }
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
        if info.width as u32 <= limit && info.height as u32 <= limit {
            let packing = decoder.upload_planes(&mut self.rgba, info.width, info.height)?;
            if packing != 0 {
                self.upload_yuv(info, packing, &target);
                return Ok((target, method));
            }
        }
        if self.output != VideoOutput::Sdr8 || self.calibrated {
            return Err(Error::Configuration(
                "10-bit or ICC output requires supported YUV planes",
            ));
        }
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
        if info.field != 0 && visible.height > 1 {
            let row = padded_stride as usize;
            for y in ((info.field % 2) as usize..visible.height as usize).step_by(2) {
                let a = if y == 0 { 1 } else { y - 1 };
                let b = if y + 1 == visible.height as usize {
                    y - 1
                } else {
                    y + 1
                };
                for x in 0..stride as usize {
                    self.rgba[y * row + x] =
                        self.rgba[a * row + x].midpoint(self.rgba[b * row + x]);
                }
            }
        }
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

    pub fn audio_placeholder(&self) -> wgpu::Texture {
        let target = self.create_target(extent(1, 1), false);
        self.queue.write_texture(
            target.as_image_copy(),
            if self.output == VideoOutput::Sdr8 {
                &[0, 0, 0, 255]
            } else {
                &[0, 0, 0, 192]
            },
            Default::default(),
            extent(1, 1),
        );
        target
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
            format: self.format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC
                | if hardware {
                    wgpu::TextureUsages::RENDER_ATTACHMENT
                } else {
                    wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::RENDER_ATTACHMENT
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
        let ten_bit = match vk::Format::from_raw(frame.format as i32) {
            vk::Format::G8_B8R8_2PLANE_420_UNORM => false,
            vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16 => true,
            _ => return Err(Error::Hardware("expected Vulkan NV12 or P010")),
        };
        let format = plane_format(&self.device, info, frame.width, frame.height, ten_bit).ok_or(
            Error::Hardware("unsupported Vulkan plane format or dimensions"),
        )?;
        if frame.image == 0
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
        // Same queue ordering makes an intermediate CPU fence unnecessary.
        let _acquire = vulkan::transition(&hal, frame, false)
            .inspect_err(|_| unsafe { Decoder::free_frame(retained) })?;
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
        #[cfg(test)]
        {
            self.imported_format = Some(texture.format());
        }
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
        let packing = if texture.format() == wgpu::TextureFormat::P010 {
            4
        } else {
            1
        };
        self.convert_views(info, y, uv, target, packing)
    }

    fn upload_yuv(&mut self, info: FrameInfo, packing: i32, target: &wgpu::Texture) {
        use wgpu::TextureFormat::*;
        let (w, h) = (info.width as u32, info.height as u32);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let (yf, uvf, bytes) = if packing == 1 {
            (R8Unorm, Rg8Unorm, 1)
        } else {
            (Rg8Unorm, Rgba8Unorm, 2)
        };
        if self
            .planes
            .as_ref()
            .is_none_or(|(y, _)| y.width() != w || y.height() != h || y.format() != yf)
        {
            let plane = |size, format| {
                self.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("video upload plane"),
                    size,
                    format,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    view_formats: &[],
                    usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
                })
            };
            self.planes = Some((plane(extent(w, h), yf), plane(extent(cw, ch), uvf)));
        }
        let (y, uv) = self.planes.as_ref().unwrap();
        let (luma, chroma) = self.rgba.split_at(w as usize * h as usize * bytes as usize);
        for (tex, data, stride) in [(y, luma, w * bytes), (uv, chroma, cw * 2 * bytes)] {
            self.queue.write_texture(
                tex.as_image_copy(),
                data,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: None,
                },
                tex.size(),
            );
        }
        let encoder = self.convert_views(
            info,
            y.create_view(&Default::default()),
            uv.create_view(&Default::default()),
            target,
            packing,
        );
        self.queue.submit([encoder.finish()]);
    }

    fn convert_views(
        &mut self,
        info: FrameInfo,
        y: wgpu::TextureView,
        uv: wgpu::TextureView,
        target: &wgpu::Texture,
        packing: i32,
    ) -> wgpu::CommandEncoder {
        let params = conversion_params(
            info,
            target.width(),
            target.height(),
            packing,
            self.output,
            self.calibrated,
        );
        let pipeline = self
            .pipeline
            .get_or_insert_with(|| create_pipeline(&self.device, self.format));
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
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(&self.lut),
                },
            ],
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let timer = self
            .timer
            .as_ref()
            .filter(|t| !t.pending.swap(true, Ordering::AcqRel));
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                timestamp_writes: timer.map(|t| wgpu::RenderPassTimestampWrites {
                    query_set: &t.query,
                    beginning_of_pass_write_index: Some(0),
                    end_of_pass_write_index: Some(1),
                }),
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
        if let Some(t) = timer {
            t.finish(&mut encoder);
        }
        encoder
    }
}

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

fn conversion_params(
    info: FrameInfo,
    width: u32,
    height: u32,
    packing: i32,
    output: VideoOutput,
    calibrated: bool,
) -> Vec<u8> {
    let (kr, kb) = match info.matrix {
        1 => (0.2126, 0.0722), // BT.709
        9 => (0.2627, 0.0593), // BT.2020 nonconstant luminance
        2 if height >= 720 => (0.2126, 0.0722),
        _ => (0.299, 0.114), // BT.601
    };
    let (sample_scale, max_code, code_scale) = if packing != 1 {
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
    let values: [f32; 20] = [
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
        packing as f32,
        info.primaries as f32,
        info.transfer as f32,
        (output == VideoOutput::Passthrough10) as u8 as f32,
        calibrated as u8 as f32,
        info.field as f32,
        0.,
        0.,
        0.,
    ];
    values.into_iter().flat_map(f32::to_ne_bytes).collect()
}

fn create_pipeline(device: &wgpu::Device, format: wgpu::TextureFormat) -> wgpu::RenderPipeline {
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
            targets: &[Some(format.into())],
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
