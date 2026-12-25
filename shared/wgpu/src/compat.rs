//! Small API shims for the supported wgpu major versions.
//!
//! Each versioned crate sets either `wgpu_27` or `wgpu_30` from its build script.

use std::ffi::CStr;

/// Wrap a raw Vulkan device as a wgpu-hal device.
///
/// # Safety
///
/// The caller must uphold `Device::device_from_raw`'s preconditions.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn open_device_from_raw(
    adapter: &wgpu::hal::vulkan::Adapter,
    native_device: ash::Device,
    extensions: &[&'static CStr],
    features: wgpu::Features,
    limits: &wgpu::Limits,
    memory_hints: &wgpu::MemoryHints,
    family: u32,
    queue: u32,
) -> Result<wgpu::hal::OpenDevice<wgpu::hal::vulkan::Api>, wgpu::hal::DeviceError> {
    #[cfg(wgpu_27)]
    {
        let _ = limits;
        unsafe {
            adapter.device_from_raw(
                native_device,
                None,
                extensions,
                features,
                memory_hints,
                family,
                queue,
            )
        }
    }
    #[cfg(wgpu_30)]
    {
        unsafe {
            adapter.device_from_raw(
                native_device,
                None,
                extensions,
                features,
                limits,
                memory_hints,
                family,
                queue,
            )
        }
    }
}

/// Import a raw Vulkan texture into wgpu.
///
/// # Safety
///
/// The caller must uphold `Device::create_texture_from_hal`'s preconditions.
pub(crate) unsafe fn create_texture_from_hal<A: wgpu::hal::Api>(
    device: &wgpu::Device,
    texture: A::Texture,
    desc: &wgpu::TextureDescriptor<'_>,
    initial_state: wgpu::TextureUses,
) -> wgpu::Texture {
    #[cfg(wgpu_27)]
    {
        let _ = initial_state;
        unsafe { device.create_texture_from_hal::<A>(texture, desc) }
    }
    #[cfg(wgpu_30)]
    {
        unsafe { device.create_texture_from_hal::<A>(texture, desc, initial_state) }
    }
}
