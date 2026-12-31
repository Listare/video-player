use std::os::fd::{AsRawFd, BorrowedFd, IntoRawFd};

use ash::vk;
use wgpu::hal::{self, vulkan::Api};

use video_player_core::backend::DmaBufExport;
use video_player_core::{Decoder, Error, FrameInfo};

use crate::video;

pub(crate) const EXTENSIONS: [&std::ffi::CStr; 4] = [
    ash::khr::external_memory_fd::NAME,
    ash::ext::external_memory_dma_buf::NAME,
    ash::ext::image_drm_format_modifier::NAME,
    ash::ext::queue_family_foreign::NAME,
];

pub(crate) fn is_supported(device: &wgpu::Device) -> bool {
    let Some(hal) = (unsafe { device.as_hal::<Api>() }) else {
        return false;
    };
    EXTENSIONS
        .iter()
        .all(|ext| hal.enabled_device_extensions().contains(ext))
}

pub(crate) fn render_node(device: &wgpu::Device) -> Option<std::ffi::CString> {
    let hal = unsafe { device.as_hal::<Api>() }?;
    drm_render_node(
        hal.shared_instance().raw_instance(),
        hal.raw_physical_device(),
    )
}

pub(crate) fn render_nodes(device: &wgpu::Device) -> Vec<std::ffi::CString> {
    let Some(hal) = (unsafe { device.as_hal::<Api>() }) else {
        return Vec::new();
    };
    let instance = hal.shared_instance().raw_instance();
    unsafe { instance.enumerate_physical_devices() }
        .unwrap_or_default()
        .into_iter()
        .filter_map(|physical| drm_render_node(instance, physical))
        .collect()
}

pub(crate) fn adapter_render_node(adapter: &wgpu::Adapter) -> Option<std::ffi::CString> {
    let hal = unsafe { adapter.as_hal::<Api>() }?;
    drm_render_node(
        hal.shared_instance().raw_instance(),
        hal.raw_physical_device(),
    )
}

fn drm_render_node(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
) -> Option<std::ffi::CString> {
    let extensions = unsafe { instance.enumerate_device_extension_properties(physical) }.ok()?;
    if !extensions
        .iter()
        .any(|ext| ext.extension_name_as_c_str().ok() == Some(ash::ext::physical_device_drm::NAME))
    {
        return None;
    }
    let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default();
    unsafe {
        instance.get_physical_device_properties2(
            physical,
            &mut vk::PhysicalDeviceProperties2::default().push_next(&mut drm),
        );
    }
    (drm.has_render != 0)
        .then(|| std::ffi::CString::new(format!("/dev/dri/renderD{}", drm.render_minor)).ok())
        .flatten()
}

struct Allocation {
    device: ash::Device,
    image: vk::Image,
    memory: Vec<vk::DeviceMemory>,
    _export: Option<DmaBufExport>,
}

impl Drop for Allocation {
    fn drop(&mut self) {
        unsafe {
            self.device.destroy_image(self.image, None);
            for memory in self.memory.drain(..) {
                self.device.free_memory(memory, None);
            }
        }
    }
}

pub(crate) struct Frame {
    #[cfg(test)]
    pub surface: usize,
    pub texture: wgpu::Texture,
    image: vk::Image,
}

impl Frame {
    pub(crate) fn import(
        device: &wgpu::Device,
        decoder: &mut Decoder,
        info: FrameInfo,
    ) -> Result<Option<Self>, Error> {
        let Some(hal) = (unsafe { device.as_hal::<Api>() }) else {
            return Ok(None);
        };
        if !EXTENSIONS
            .iter()
            .all(|ext| hal.enabled_device_extensions().contains(ext))
        {
            return Ok(None);
        }
        let export = match decoder.dma_buf_export() {
            Some(export) => export,
            None => return Ok(None),
        };
        let Some(format) = video::plane_format(
            device,
            info,
            export.frame.width,
            export.frame.height,
            export.frame.ten_bit != 0,
        ) else {
            return Ok(None);
        };
        let native_format = match format {
            wgpu::TextureFormat::P010 => vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16,
            _ => vk::Format::G8_B8R8_2PLANE_420_UNORM,
        };
        let size = video::extent(export.frame.width, export.frame.height);
        let (hal_desc, desc) = video::input_descriptors(size, format);
        #[cfg(test)]
        let surface = export.frame.surface;
        let allocation = import_memory(&hal, export, native_format)?;
        let image = allocation.image;
        #[cfg(wgpu_27)]
        let texture = unsafe {
            hal.texture_from_raw(image, &hal_desc, Some(Box::new(move || drop(allocation))))
        };
        #[cfg(wgpu_30)]
        let texture = unsafe {
            hal.texture_from_raw(
                image,
                &hal_desc,
                Some(Box::new(move || drop(allocation))),
                hal::vulkan::TextureMemory::External,
            )
        };
        drop(hal);
        let texture = unsafe {
            #[cfg(wgpu_27)]
            {
                device.create_texture_from_hal::<Api>(texture, &desc)
            }
            #[cfg(wgpu_30)]
            {
                device.create_texture_from_hal::<Api>(texture, &desc, wgpu::TextureUses::RESOURCE)
            }
        };
        Ok(Some(Self {
            texture,
            image,
            #[cfg(test)]
            surface,
        }))
    }

    pub(crate) fn ownership_barrier(
        &self,
        device: &wgpu::Device,
        acquire: bool,
    ) -> Result<wgpu::CommandBuffer, Error> {
        let hal = unsafe { device.as_hal::<Api>() }
            .ok_or(Error::Hardware("VA-API import lost its Vulkan device"))?;
        let raw = hal.raw_device();
        let graphics = hal.queue_family_index();
        let foreign = vk::QUEUE_FAMILY_FOREIGN_EXT;
        let general = vk::ImageLayout::GENERAL;
        let sampled = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
        let (src_family, dst_family, old, new, src_stage, dst_stage, src_access, dst_access) =
            if acquire {
                (
                    foreign,
                    graphics,
                    general,
                    sampled,
                    vk::PipelineStageFlags::TOP_OF_PIPE,
                    vk::PipelineStageFlags::FRAGMENT_SHADER,
                    vk::AccessFlags::empty(),
                    vk::AccessFlags::SHADER_READ,
                )
            } else {
                (
                    graphics,
                    foreign,
                    sampled,
                    general,
                    vk::PipelineStageFlags::FRAGMENT_SHADER,
                    vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                    vk::AccessFlags::SHADER_READ,
                    vk::AccessFlags::empty(),
                )
            };
        let barriers = [vk::ImageMemoryBarrier::default()
            .src_queue_family_index(src_family)
            .dst_queue_family_index(dst_family)
            .old_layout(old)
            .new_layout(new)
            .src_access_mask(src_access)
            .dst_access_mask(dst_access)
            .image(self.image)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                level_count: 1,
                layer_count: 1,
                ..Default::default()
            })];
        let mut encoder = device.create_command_encoder(&Default::default());
        unsafe {
            encoder.as_hal_mut::<Api, _, _>(|encoder| {
                let encoder = encoder.ok_or(Error::Hardware("Vulkan encoder is unavailable"))?;
                raw.cmd_pipeline_barrier(
                    encoder.raw_handle(),
                    src_stage,
                    dst_stage,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &barriers,
                );
                Ok::<_, Error>(())
            })?;
        }
        Ok(encoder.finish())
    }
}

fn import_memory(
    hal: &hal::vulkan::Device,
    export: DmaBufExport,
    format: vk::Format,
) -> Result<Allocation, Error> {
    let frame = &export.frame;
    let instance = hal.shared_instance().raw_instance();
    let physical = hal.raw_physical_device();
    let raw = hal.raw_device();
    let handle_type = vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT;
    let usage = vk::ImageUsageFlags::SAMPLED;
    let disjoint = frame.object_count > 1;
    let mut flags = vk::ImageCreateFlags::MUTABLE_FORMAT;
    let mut required = vk::FormatFeatureFlags::SAMPLED_IMAGE;
    if disjoint {
        flags |= vk::ImageCreateFlags::DISJOINT;
        required |= vk::FormatFeatureFlags::DISJOINT;
    }
    let tiling = vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT;
    let view_formats = if frame.ten_bit != 0 {
        [vk::Format::R16_UNORM, vk::Format::R16G16_UNORM]
    } else {
        [vk::Format::R8_UNORM, vk::Format::R8G8_UNORM]
    };
    let mut view_list = vk::ImageFormatListCreateInfo::default().view_formats(&view_formats);
    let mut modifier_props = vk::DrmFormatModifierPropertiesListEXT::default();
    unsafe {
        instance.get_physical_device_format_properties2(
            physical,
            format,
            &mut vk::FormatProperties2::default().push_next(&mut modifier_props),
        );
    }
    if modifier_props.drm_format_modifier_count == 0 {
        return Err(Error::Hardware(
            "Vulkan exposes no DRM modifiers for this format",
        ));
    }
    let mut modifiers = vec![
        vk::DrmFormatModifierPropertiesEXT::default();
        modifier_props.drm_format_modifier_count as usize
    ];
    modifier_props = vk::DrmFormatModifierPropertiesListEXT::default()
        .drm_format_modifier_properties(&mut modifiers);
    unsafe {
        instance.get_physical_device_format_properties2(
            physical,
            format,
            &mut vk::FormatProperties2::default().push_next(&mut modifier_props),
        );
    }
    if !modifiers.iter().any(|modifier| {
        modifier.drm_format_modifier == frame.modifier
            && modifier.drm_format_modifier_plane_count == frame.plane_count
            && modifier
                .drm_format_modifier_tiling_features
                .contains(required)
    }) {
        return Err(Error::Hardware(
            "Vulkan cannot sample this VA-API DRM modifier",
        ));
    }

    let mut modifier_info = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT::default()
        .drm_format_modifier(frame.modifier)
        .sharing_mode(vk::SharingMode::EXCLUSIVE);
    let mut external_info =
        vk::PhysicalDeviceExternalImageFormatInfo::default().handle_type(handle_type);
    let mut external_props = vk::ExternalImageFormatProperties::default();
    let mut properties = vk::ImageFormatProperties2::default().push_next(&mut external_props);
    unsafe {
        instance.get_physical_device_image_format_properties2(
            physical,
            &vk::PhysicalDeviceImageFormatInfo2::default()
                .format(format)
                .ty(vk::ImageType::TYPE_2D)
                .tiling(tiling)
                .usage(usage)
                .flags(flags)
                .push_next(&mut view_list)
                .push_next(&mut modifier_info)
                .push_next(&mut external_info),
            &mut properties,
        )?;
    }
    let max = properties.image_format_properties.max_extent;
    if frame.width > max.width
        || frame.height > max.height
        || !external_props
            .external_memory_properties
            .external_memory_features
            .contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE)
    {
        return Err(Error::Hardware(
            "VA-API image cannot be imported as sampled Vulkan memory",
        ));
    }
    let planes: Vec<_> = frame
        .offsets
        .iter()
        .zip(&frame.pitches)
        .take(frame.plane_count as usize)
        .map(|(&offset, &pitch)| {
            vk::SubresourceLayout::default()
                .offset(offset)
                .row_pitch(pitch)
        })
        .collect();
    let mut explicit = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
        .drm_format_modifier(frame.modifier)
        .plane_layouts(&planes);
    let mut external_image = vk::ExternalMemoryImageCreateInfo::default().handle_types(handle_type);
    let image = unsafe {
        raw.create_image(
            &vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(format)
                .extent(vk::Extent3D {
                    width: frame.width,
                    height: frame.height,
                    depth: 1,
                })
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(tiling)
                .usage(usage)
                .flags(flags)
                .push_next(&mut view_list)
                .push_next(&mut explicit)
                .push_next(&mut external_image),
            None,
        )?
    };
    let mut allocation = Allocation {
        device: raw.clone(),
        image,
        memory: Vec::new(),
        _export: None,
    };
    let external_fd = ash::khr::external_memory_fd::Device::new(instance, raw);
    let aspects = [
        vk::ImageAspectFlags::MEMORY_PLANE_0_EXT,
        vk::ImageAspectFlags::MEMORY_PLANE_1_EXT,
        vk::ImageAspectFlags::MEMORY_PLANE_2_EXT,
        vk::ImageAspectFlags::MEMORY_PLANE_3_EXT,
    ];
    if disjoint
        && external_props
            .external_memory_properties
            .external_memory_features
            .contains(vk::ExternalMemoryFeatureFlags::DEDICATED_ONLY)
    {
        return Err(Error::Hardware(
            "disjoint DMA-BUF requires non-dedicated memory",
        ));
    }
    // A DRM modifier describes memory planes, not YUV components. Each
    // plane can refer to a different object, or share one with another plane.
    let count = if disjoint {
        frame.plane_count as usize
    } else {
        1
    };
    let mut plane_bindings = Vec::with_capacity(count);
    for (i, &aspect) in aspects.iter().take(count).enumerate() {
        let object = frame.objects[i] as usize;
        let mut plane = vk::ImagePlaneMemoryRequirementsInfo::default().plane_aspect(aspect);
        let mut request = vk::ImageMemoryRequirementsInfo2::default().image(image);
        if disjoint {
            request = request.push_next(&mut plane);
        }
        let mut result = vk::MemoryRequirements2::default();
        unsafe {
            raw.get_image_memory_requirements2(&request, &mut result);
        }
        let requirements = result.memory_requirements;
        let size = frame.sizes[object];
        if requirements.size > size {
            return Err(Error::Hardware(
                "VA-API DMA-BUF is smaller than its Vulkan plane",
            ));
        }
        let fd = unsafe { BorrowedFd::borrow_raw(frame.fds[object]) }.try_clone_to_owned()?;
        let mut props = vk::MemoryFdPropertiesKHR::default();
        unsafe { external_fd.get_memory_fd_properties(handle_type, fd.as_raw_fd(), &mut props) }?;
        let choices = requirements.memory_type_bits & props.memory_type_bits;
        if choices == 0 {
            return Err(Error::Hardware("no compatible DMA-BUF memory type"));
        }
        let mut import = vk::ImportMemoryFdInfoKHR::default()
            .handle_type(handle_type)
            .fd(fd.as_raw_fd());
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
        let mut alloc = vk::MemoryAllocateInfo::default()
            .allocation_size(size)
            .memory_type_index(choices.trailing_zeros())
            .push_next(&mut import);
        if !disjoint {
            alloc = alloc.push_next(&mut dedicated);
        }
        let memory = unsafe { raw.allocate_memory(&alloc, None) }?;
        let _ = fd.into_raw_fd();
        allocation.memory.push(memory);
        plane_bindings.push(vk::BindImagePlaneMemoryInfo::default().plane_aspect(aspect));
    }
    let bindings: Vec<_> = plane_bindings
        .iter_mut()
        .zip(&allocation.memory)
        .map(|(plane, &memory)| {
            let bind = vk::BindImageMemoryInfo::default()
                .image(image)
                .memory(memory);
            if disjoint {
                bind.push_next(plane)
            } else {
                bind
            }
        })
        .collect();
    unsafe { raw.bind_image_memory2(&bindings) }?;
    allocation._export = Some(export);
    Ok(allocation)
}
