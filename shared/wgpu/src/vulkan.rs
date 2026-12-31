use std::{ffi::CStr, sync::Arc};

use ash::vk::{self, Handle};
use wgpu::hal::{self, vulkan::Api};

use video_player_core::Error;
use video_player_core::backend::{VulkanConfig, VulkanFrame};

/// A wgpu device with Vulkan Video queues configured for shared decode images.
pub struct VulkanDevice {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pub(crate) decode: Arc<DecodeConfig>,
}

pub(crate) struct DecodeConfig {
    instance: usize,
    physical: usize,
    device: usize,
    get_proc_addr: usize,
    // Vulkan extension names are NUL-terminated static strings.
    instance_extensions: Vec<usize>,
    device_extensions: Vec<usize>,
    graphics: u32,
    video: u32,
    graphics_flags: u32,
    video_flags: u32,
    video_codecs: u32,
}

impl DecodeConfig {
    pub(crate) fn native(&self) -> VulkanConfig {
        VulkanConfig {
            instance: self.instance,
            physical: self.physical,
            device: self.device,
            get_proc_addr: self.get_proc_addr,
            instance_extensions: self.instance_extensions.as_ptr().cast(),
            device_extensions: self.device_extensions.as_ptr().cast(),
            instance_count: self.instance_extensions.len() as i32,
            device_count: self.device_extensions.len() as i32,
            graphics: self.graphics,
            video: self.video,
            graphics_flags: self.graphics_flags,
            video_flags: self.video_flags,
            video_codecs: self.video_codecs,
        }
    }
}

impl VulkanDevice {
    /// Graphics device shared by the decoder and renderer.
    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    /// Graphics queue whose submissions must be serialized with decoding.
    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    /// Request a wgpu Vulkan device with FFmpeg-compatible Vulkan Video queues.
    /// Pass an adapter compatible with your surface when rendering to a window.
    pub fn request(
        adapter: &wgpu::Adapter,
        descriptor: &wgpu::DeviceDescriptor<'_>,
    ) -> Result<Self, Error> {
        Self::request_for_stream(adapter, descriptor, None)
    }

    pub(crate) fn request_for_stream(
        adapter: &wgpu::Adapter,
        descriptor: &wgpu::DeviceDescriptor<'_>,
        codec: Option<&str>,
    ) -> Result<Self, Error> {
        let required_codec = codec
            .map(|codec| {
                codec_capability(codec)
                    .map(|(_, operation)| operation)
                    .ok_or(Error::Hardware("no Vulkan Video support for this codec"))
            })
            .transpose()?;
        if usize::BITS != 64 {
            return Err(Error::Hardware("Vulkan Video requires a 64-bit build"));
        }
        let mut descriptor = descriptor.clone();
        let nv12 = wgpu::Features::TEXTURE_FORMAT_NV12;
        if !adapter.features().contains(nv12) {
            return Err(Error::Hardware("adapter has no NV12 texture support"));
        }
        descriptor.required_features |= nv12;
        #[cfg(any(target_os = "linux", windows))]
        {
            descriptor.required_features |= crate::video::planar_features(adapter);
        }
        if !adapter.features().contains(descriptor.required_features)
            || !descriptor.required_limits.check_limits(&adapter.limits())
        {
            return Err(Error::Hardware(
                "adapter does not support the device descriptor",
            ));
        }
        // The HAL adapter and its Vulkan instance remain alive through device creation.
        let raw = unsafe { adapter.as_hal::<Api>() }
            .ok_or(Error::Hardware("the adapter must use Vulkan"))?;
        let shared = raw.shared_instance();
        let instance = shared.raw_instance();
        let physical = raw.raw_physical_device();
        let properties = unsafe { instance.get_physical_device_properties(physical) };
        if properties.api_version < vk::API_VERSION_1_3
            || shared.instance_api_version() < vk::API_VERSION_1_3
        {
            return Err(Error::Hardware("Vulkan 1.3 is required"));
        }

        let available = unsafe { instance.enumerate_device_extension_properties(physical) }?;
        let has_extension = |name: &CStr| {
            available
                .iter()
                .any(|ext| ext.extension_name_as_c_str().ok() == Some(name))
        };
        let mut extensions = raw.required_device_extensions(descriptor.required_features);
        for required in [c"VK_KHR_video_queue", c"VK_KHR_video_decode_queue"] {
            if !has_extension(required) {
                return Err(Error::Hardware("Vulkan Video extensions are unavailable"));
            }
            if !extensions.contains(&required) {
                extensions.push(required);
            }
        }
        #[cfg(target_os = "linux")]
        enable_vaapi_extensions(&mut extensions, &available);
        let mut codec_flags = vk::VideoCodecOperationFlagsKHR::empty();
        for (name, flag) in [
            (
                c"VK_KHR_video_decode_h264",
                vk::VideoCodecOperationFlagsKHR::DECODE_H264,
            ),
            (
                c"VK_KHR_video_decode_h265",
                vk::VideoCodecOperationFlagsKHR::DECODE_H265,
            ),
            (
                c"VK_KHR_video_decode_av1",
                vk::VideoCodecOperationFlagsKHR::DECODE_AV1,
            ),
        ] {
            if has_extension(name) {
                extensions.push(name);
                codec_flags |= flag;
            }
        }

        let count = unsafe { instance.get_physical_device_queue_family_properties2_len(physical) };
        let mut video_properties = vec![vk::QueueFamilyVideoPropertiesKHR::default(); count];
        let mut queues: Vec<_> = video_properties
            .iter_mut()
            .map(|video| vk::QueueFamilyProperties2::default().push_next(video))
            .collect();
        unsafe { instance.get_physical_device_queue_family_properties2(physical, &mut queues) };
        let queues: Vec<_> = queues
            .iter()
            .map(|queue| queue.queue_family_properties)
            .collect();
        let graphics = queues
            .iter()
            .position(|family| {
                family.queue_count > 0
                    && family
                        .queue_flags
                        .contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE)
            })
            .ok_or(Error::Hardware("no Vulkan graphics/compute queue"))?;
        let video = queues
            .iter()
            .zip(&video_properties)
            .enumerate()
            .filter(|(_, (family, video))| {
                family.queue_count > 0
                    && family
                        .queue_flags
                        .contains(vk::QueueFlags::VIDEO_DECODE_KHR)
                    && video.video_codec_operations.intersects(codec_flags)
                    && required_codec.is_none_or(|required| {
                        video.video_codec_operations.contains(required)
                            && codec_flags.contains(required)
                    })
            })
            .max_by_key(|(_, (_, video))| {
                (video.video_codec_operations & codec_flags)
                    .as_raw()
                    .count_ones()
            })
            .map(|(index, _)| index)
            .ok_or(Error::Hardware("no Vulkan Video decode queue"))?;

        let priorities = [1.0];
        let mut queue_infos = vec![
            vk::DeviceQueueCreateInfo::default()
                .queue_family_index(graphics as u32)
                .queue_priorities(&priorities),
        ];
        if video != graphics {
            queue_infos.push(
                vk::DeviceQueueCreateInfo::default()
                    .queue_family_index(video as u32)
                    .queue_priorities(&priorities),
            );
        }
        let mut sync = vk::PhysicalDeviceSynchronization2Features::default();
        let mut timeline = vk::PhysicalDeviceTimelineSemaphoreFeatures::default();
        let mut query = vk::PhysicalDeviceFeatures2::default()
            .push_next(&mut sync)
            .push_next(&mut timeline);
        unsafe { instance.get_physical_device_features2(physical, &mut query) };
        if sync.synchronization2 == 0 || timeline.timeline_semaphore == 0 {
            return Err(Error::Hardware(
                "Vulkan synchronization2 and timeline semaphores are required",
            ));
        }
        // wgpu's feature chain enables timeline semaphores on Vulkan 1.2+.
        let mut features = raw.physical_device_features(&extensions, descriptor.required_features);
        let names: Vec<_> = extensions.iter().map(|name| name.as_ptr()).collect();
        let create = features.add_to_device_create(
            vk::DeviceCreateInfo::default()
                .queue_create_infos(&queue_infos)
                .enabled_extension_names(&names)
                .push_next(&mut sync),
        );
        let native_device = unsafe { instance.create_device(physical, &create, None) }?;
        let decode = Arc::new(DecodeConfig {
            instance: instance.handle().as_raw() as usize,
            physical: physical.as_raw() as usize,
            device: native_device.handle().as_raw() as usize,
            get_proc_addr: shared.entry().static_fn().get_instance_proc_addr as usize,
            instance_extensions: shared
                .extensions()
                .iter()
                .map(|name| name.as_ptr() as usize)
                .collect(),
            device_extensions: extensions
                .iter()
                .map(|name| name.as_ptr() as usize)
                .collect(),
            graphics: graphics as u32,
            video: video as u32,
            graphics_flags: queues[graphics].queue_flags.as_raw(),
            video_flags: queues[video].queue_flags.as_raw(),
            video_codecs: (video_properties[video].video_codec_operations & codec_flags).as_raw(),
        });
        let hal_device = unsafe {
            #[cfg(wgpu_27)]
            {
                raw.device_from_raw(
                    native_device,
                    None,
                    &extensions,
                    descriptor.required_features,
                    &descriptor.memory_hints,
                    graphics as u32,
                    0,
                )
            }
            #[cfg(wgpu_30)]
            {
                raw.device_from_raw(
                    native_device,
                    None,
                    &extensions,
                    descriptor.required_features,
                    &descriptor.required_limits,
                    &descriptor.memory_hints,
                    graphics as u32,
                    0,
                )
            }
        }
        .map_err(|err| Error::Graphics(err.to_string()))?;
        drop(raw);
        let (device, queue) =
            unsafe { adapter.create_device_from_hal::<Api>(hal_device, &descriptor) }
                .map_err(|err| Error::Graphics(err.to_string()))?;
        Ok(Self {
            device,
            queue,
            decode,
        })
    }
}

fn codec_capability(codec: &str) -> Option<(&'static CStr, vk::VideoCodecOperationFlagsKHR)> {
    Some(match codec {
        "h264" => (
            ash::khr::video_decode_h264::NAME,
            vk::VideoCodecOperationFlagsKHR::DECODE_H264,
        ),
        "hevc" => (
            ash::khr::video_decode_h265::NAME,
            vk::VideoCodecOperationFlagsKHR::DECODE_H265,
        ),
        "av1" => (
            ash::khr::video_decode_av1::NAME,
            vk::VideoCodecOperationFlagsKHR::DECODE_AV1,
        ),
        _ => return None,
    })
}

pub(crate) fn supports_codec(adapter: &wgpu::Adapter, codec: &str) -> bool {
    let Some((extension, operation)) = codec_capability(codec) else {
        return false;
    };
    if usize::BITS != 64
        || !adapter
            .features()
            .contains(wgpu::Features::TEXTURE_FORMAT_NV12)
    {
        return false;
    }
    let Some(raw) = (unsafe { adapter.as_hal::<Api>() }) else {
        return false;
    };
    let shared = raw.shared_instance();
    let instance = shared.raw_instance();
    let physical = raw.raw_physical_device();
    let properties = unsafe { instance.get_physical_device_properties(physical) };
    if properties.api_version < vk::API_VERSION_1_3
        || shared.instance_api_version() < vk::API_VERSION_1_3
    {
        return false;
    }
    let Ok(extensions) = (unsafe { instance.enumerate_device_extension_properties(physical) })
    else {
        return false;
    };
    if ![
        ash::khr::video_queue::NAME,
        ash::khr::video_decode_queue::NAME,
        extension,
    ]
    .into_iter()
    .all(|required| {
        extensions
            .iter()
            .any(|entry| entry.extension_name_as_c_str().ok() == Some(required))
    }) {
        return false;
    }
    let count = unsafe { instance.get_physical_device_queue_family_properties2_len(physical) };
    let mut video = vec![vk::QueueFamilyVideoPropertiesKHR::default(); count];
    let mut families: Vec<_> = video
        .iter_mut()
        .map(|video| vk::QueueFamilyProperties2::default().push_next(video))
        .collect();
    unsafe { instance.get_physical_device_queue_family_properties2(physical, &mut families) };
    let mut sync = vk::PhysicalDeviceSynchronization2Features::default();
    let mut timeline = vk::PhysicalDeviceTimelineSemaphoreFeatures::default();
    unsafe {
        instance.get_physical_device_features2(
            physical,
            &mut vk::PhysicalDeviceFeatures2::default()
                .push_next(&mut sync)
                .push_next(&mut timeline),
        );
    }
    if sync.synchronization2 == 0 || timeline.timeline_semaphore == 0 {
        return false;
    }
    let families: Vec<_> = families
        .iter()
        .map(|family| family.queue_family_properties)
        .collect();
    families.iter().any(|family| {
        family.queue_count > 0
            && family
                .queue_flags
                .contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE)
    }) && families.iter().zip(&video).any(|(family, video)| {
        family.queue_count > 0
            && family
                .queue_flags
                .contains(vk::QueueFlags::VIDEO_DECODE_KHR)
            && video.video_codec_operations.contains(operation)
    })
}

#[cfg(target_os = "linux")]
pub(crate) fn supports_vaapi(adapter: &wgpu::Adapter) -> bool {
    if crate::video::planar_features(adapter).is_empty() {
        return false;
    }
    let Some(raw) = (unsafe { adapter.as_hal::<Api>() }) else {
        return false;
    };
    let shared = raw.shared_instance();
    let instance = shared.raw_instance();
    let physical = raw.raw_physical_device();
    let properties = unsafe { instance.get_physical_device_properties(physical) };
    if properties.api_version < vk::API_VERSION_1_2
        || shared.instance_api_version() < vk::API_VERSION_1_2
    {
        return false;
    }
    let Ok(extensions) = (unsafe { instance.enumerate_device_extension_properties(physical) })
    else {
        return false;
    };
    enable_vaapi_extensions(&mut Vec::new(), &extensions)
}

#[cfg(target_os = "linux")]
fn enable_vaapi_extensions(
    extensions: &mut Vec<&'static CStr>,
    available: &[vk::ExtensionProperties],
) -> bool {
    let supported = crate::vaapi::EXTENSIONS.iter().all(|&name| {
        available
            .iter()
            .any(|ext| ext.extension_name_as_c_str().ok() == Some(name))
    });
    if supported {
        for name in crate::vaapi::EXTENSIONS {
            if !extensions.contains(&name) {
                extensions.push(name);
            }
        }
    }
    supported
}

#[cfg(target_os = "linux")]
pub(crate) fn request_vaapi(
    adapter: &wgpu::Adapter,
    descriptor: &wgpu::DeviceDescriptor<'_>,
) -> Result<(wgpu::Device, wgpu::Queue), Error> {
    let mut descriptor = descriptor.clone();
    let planar = crate::video::planar_features(adapter);
    if planar.is_empty() {
        return Err(Error::Hardware(
            "adapter has no planar video texture support",
        ));
    }
    descriptor.required_features |= planar;
    if !adapter.features().contains(descriptor.required_features)
        || !descriptor.required_limits.check_limits(&adapter.limits())
    {
        return Err(Error::Hardware(
            "adapter does not support the device descriptor",
        ));
    }
    let raw = unsafe { adapter.as_hal::<Api>() }
        .ok_or(Error::Hardware("VA-API GPU import needs a Vulkan adapter"))?;
    let shared = raw.shared_instance();
    let instance = shared.raw_instance();
    let physical = raw.raw_physical_device();
    let properties = unsafe { instance.get_physical_device_properties(physical) };
    if properties.api_version < vk::API_VERSION_1_2
        || shared.instance_api_version() < vk::API_VERSION_1_2
    {
        return Err(Error::Hardware("VA-API GPU import requires Vulkan 1.2"));
    }
    let available = unsafe { instance.enumerate_device_extension_properties(physical) }?;
    let mut extensions = raw.required_device_extensions(descriptor.required_features);
    if !enable_vaapi_extensions(&mut extensions, &available) {
        return Err(Error::Hardware(
            "Vulkan DMA-BUF import extensions are unavailable",
        ));
    }
    let queues = unsafe { instance.get_physical_device_queue_family_properties(physical) };
    let family = queues
        .iter()
        .position(|queue| {
            queue.queue_count > 0
                && queue
                    .queue_flags
                    .contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE)
        })
        .ok_or(Error::Hardware("no Vulkan graphics/compute queue"))? as u32;
    let priorities = [1.0];
    let queue_infos = [vk::DeviceQueueCreateInfo::default()
        .queue_family_index(family)
        .queue_priorities(&priorities)];
    let mut features = raw.physical_device_features(&extensions, descriptor.required_features);
    let names: Vec<_> = extensions.iter().map(|name| name.as_ptr()).collect();
    let create = features.add_to_device_create(
        vk::DeviceCreateInfo::default()
            .queue_create_infos(&queue_infos)
            .enabled_extension_names(&names),
    );
    let native_device = unsafe { instance.create_device(physical, &create, None) }?;
    let hal_device = unsafe {
        #[cfg(wgpu_27)]
        {
            raw.device_from_raw(
                native_device,
                None,
                &extensions,
                descriptor.required_features,
                &descriptor.memory_hints,
                family,
                0,
            )
        }
        #[cfg(wgpu_30)]
        {
            raw.device_from_raw(
                native_device,
                None,
                &extensions,
                descriptor.required_features,
                &descriptor.required_limits,
                &descriptor.memory_hints,
                family,
                0,
            )
        }
    }
    .map_err(|error| Error::Graphics(error.to_string()))?;
    drop(raw);
    unsafe { adapter.create_device_from_hal::<Api>(hal_device, &descriptor) }
        .map_err(|error| Error::Graphics(error.to_string()))
}

pub(crate) struct CommandResources {
    device: ash::Device,
    submitted: bool,
    pool: vk::CommandPool,
    fence: vk::Fence,
}

impl Drop for CommandResources {
    fn drop(&mut self) {
        unsafe {
            // Also drain on errors between acquire and release.
            if self.submitted {
                let _ = self.device.wait_for_fences(&[self.fence], true, u64::MAX);
            }
            self.device.destroy_fence(self.fence, None);
            self.device.destroy_command_pool(self.pool, None);
        }
    }
}

/// Uses the same graphics queue as wgpu. The player is called under the
/// queue-exclusivity contract of Player::open_vulkan.
pub(crate) fn transition(
    device: &hal::vulkan::Device,
    frame: &VulkanFrame,
    restore: bool,
) -> Result<CommandResources, Error> {
    let queue = device.raw_queue();
    let family = device.queue_family_index();
    if frame.family != vk::QUEUE_FAMILY_IGNORED && frame.family != family {
        return Err(Error::Hardware(
            "decode image is owned by a different queue family",
        ));
    }
    let original = vk::ImageLayout::from_raw(frame.layout as i32);
    let shader_read = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
    let semaphore = vk::Semaphore::from_raw(frame.semaphore);
    let (old, new, src_stage, dst_stage, src_access, dst_access) = if restore {
        (
            shader_read,
            original,
            vk::PipelineStageFlags2::FRAGMENT_SHADER,
            vk::PipelineStageFlags2::ALL_COMMANDS,
            vk::AccessFlags2::SHADER_SAMPLED_READ,
            vk::AccessFlags2::NONE,
        )
    } else {
        (
            original,
            shader_read,
            vk::PipelineStageFlags2::NONE,
            vk::PipelineStageFlags2::FRAGMENT_SHADER,
            vk::AccessFlags2::NONE,
            vk::AccessFlags2::SHADER_SAMPLED_READ,
        )
    };
    let image_barriers = [vk::ImageMemoryBarrier2::default()
        .src_stage_mask(src_stage)
        .dst_stage_mask(dst_stage)
        .src_access_mask(src_access)
        .dst_access_mask(dst_access)
        .old_layout(old)
        .new_layout(new)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(vk::Image::from_raw(frame.image))
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        })];
    let raw = device.raw_device();
    unsafe {
        let pool = raw.create_command_pool(
            &vk::CommandPoolCreateInfo::default().queue_family_index(family),
            None,
        )?;
        let mut resources = CommandResources {
            device: raw.clone(),
            submitted: false,
            pool,
            fence: vk::Fence::null(),
        };
        resources.fence = raw.create_fence(&vk::FenceCreateInfo::default(), None)?;
        let command = raw.allocate_command_buffers(
            &vk::CommandBufferAllocateInfo::default()
                .command_pool(pool)
                .level(vk::CommandBufferLevel::PRIMARY)
                .command_buffer_count(1),
        )?[0];
        raw.begin_command_buffer(
            command,
            &vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
        )?;
        raw.cmd_pipeline_barrier2(
            command,
            &vk::DependencyInfo::default().image_memory_barriers(&image_barriers),
        );
        raw.end_command_buffer(command)?;
        let commands = [vk::CommandBufferSubmitInfo::default().command_buffer(command)];
        let sync = [vk::SemaphoreSubmitInfo::default()
            .semaphore(semaphore)
            .value(if restore {
                frame.value + 1
            } else {
                frame.value
            })
            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
        let mut submit = vk::SubmitInfo2::default().command_buffer_infos(&commands);
        submit = if restore {
            submit.signal_semaphore_infos(&sync)
        } else {
            submit.wait_semaphore_infos(&sync)
        };
        raw.queue_submit2(queue, &[submit], resources.fence)?;
        resources.submitted = true;
        if restore {
            raw.wait_for_fences(&[resources.fence], true, u64::MAX)?;
            resources.submitted = false;
        }
        Ok(resources)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PhysicalDeviceInfo {
    pub index: u32,
    pub name: String,
    pub luid: Option<(u32, i32)>,
}

// Never load a Vulkan driver just to build the fallback list. Without an
// existing instance, leave device selection to FFmpeg when Vulkan is tried.
pub(crate) fn enumerate_physical_devices(
    device: &wgpu::Device,
    adapters: &[wgpu::Adapter],
) -> Vec<PhysicalDeviceInfo> {
    if let Some(hal) = unsafe { device.as_hal::<Api>() } {
        return physical_devices(hal.shared_instance().raw_instance());
    }
    for adapter in adapters {
        if let Some(hal) = unsafe { adapter.as_hal::<Api>() } {
            return physical_devices(hal.shared_instance().raw_instance());
        }
    }
    Vec::new()
}

fn physical_devices(instance: &ash::Instance) -> Vec<PhysicalDeviceInfo> {
    let mut devices = Vec::new();
    if let Ok(physicals) = unsafe { instance.enumerate_physical_devices() } {
        for (index, physical) in physicals.into_iter().enumerate() {
            let mut id_props = vk::PhysicalDeviceIDProperties::default();
            let mut props2 = vk::PhysicalDeviceProperties2::default().push_next(&mut id_props);
            unsafe { instance.get_physical_device_properties2(physical, &mut props2) };
            let props = props2.properties;
            if props.device_type == vk::PhysicalDeviceType::CPU {
                continue;
            }
            let Ok(name_cstr) = props.device_name_as_c_str() else {
                continue;
            };
            let name = name_cstr.to_string_lossy().trim().to_owned();
            if name.is_empty() {
                continue;
            }
            let luid = (id_props.device_luid_valid != 0).then(|| {
                let low = u32::from_le_bytes([
                    id_props.device_luid[0],
                    id_props.device_luid[1],
                    id_props.device_luid[2],
                    id_props.device_luid[3],
                ]);
                let high = i32::from_le_bytes([
                    id_props.device_luid[4],
                    id_props.device_luid[5],
                    id_props.device_luid[6],
                    id_props.device_luid[7],
                ]);
                (low, high)
            });
            if luid.is_some()
                && devices
                    .iter()
                    .any(|existing: &PhysicalDeviceInfo| existing.luid == luid)
            {
                continue;
            }
            devices.push(PhysicalDeviceInfo {
                index: index as u32,
                name,
                luid,
            });
        }
    }
    devices
}
