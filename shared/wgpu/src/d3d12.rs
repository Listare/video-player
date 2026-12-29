use wgpu::hal::dx12::{Api, Device};
use windows::{
    Win32::{
        Foundation::HANDLE,
        Graphics::{
            Direct3D12 as dx,
            Dxgi::{self as dxgi_api, Common as dxgi},
        },
    },
    core::Interface,
};

use video_player_core::{Decoder, FrameInfo};

use crate::video;

pub(crate) fn native_device(device: &wgpu::Device) -> usize {
    unsafe { device.as_hal::<Api>() }.map_or(0, |hal| hal.raw_device().as_raw() as usize)
}

#[derive(Clone, Debug)]
pub(crate) struct DxgiAdapter {
    pub index: u32,
    pub name: String,
    pub vendor_id: u32,
    pub luid: (u32, i32),
}

pub(crate) fn device_luid(device: &wgpu::Device) -> Option<(u32, i32)> {
    let hal = unsafe { device.as_hal::<Api>() }?;
    let luid = unsafe { hal.raw_device().GetAdapterLuid() };
    Some((luid.LowPart, luid.HighPart))
}

pub(crate) fn enumerate_adapters(preferred_luid: Option<(u32, i32)>) -> Vec<DxgiAdapter> {
    let Ok(factory) = (unsafe { dxgi_api::CreateDXGIFactory1::<dxgi_api::IDXGIFactory1>() }) else {
        return Vec::new();
    };
    let mut adapters: Vec<(DxgiAdapter, (u32, u32, u32, u32))> = Vec::new();
    for index in 0.. {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(index) }) else {
            break;
        };
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        if (desc.Flags & dxgi_api::DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
            continue;
        }
        let len = desc
            .Description
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..len])
            .trim()
            .to_owned();
        if name.is_empty() {
            continue;
        }
        let luid = (desc.AdapterLuid.LowPart, desc.AdapterLuid.HighPart);
        // Indirect Display Drivers (e.g. virtual displays) expose proxy DXGI adapters
        // with distinct LUIDs that mirror the backing GPU's hardware IDs.
        let hw_id = (desc.VendorId, desc.DeviceId, desc.SubSysId, desc.Revision);
        let entry = DxgiAdapter {
            index,
            name,
            vendor_id: desc.VendorId,
            luid,
        };
        if let Some((existing, _)) = adapters
            .iter_mut()
            .find(|(a, id)| a.luid == luid || *id == hw_id)
        {
            if preferred_luid == Some(luid) && preferred_luid != Some(existing.luid) {
                *existing = entry;
            }
            continue;
        }
        adapters.push((entry, hw_id));
    }
    adapters.into_iter().map(|(adapter, _)| adapter).collect()
}

#[cfg(any(feature = "tracing", test))]
pub(crate) fn adapter_name(device: &wgpu::Device) -> Option<String> {
    let hal = unsafe { device.as_hal::<Api>() }?;
    let luid = unsafe { hal.raw_device().GetAdapterLuid() };
    let factory: dxgi_api::IDXGIFactory4 = unsafe { dxgi_api::CreateDXGIFactory1() }.ok()?;
    let adapter: dxgi_api::IDXGIAdapter1 = unsafe { factory.EnumAdapterByLuid(luid) }.ok()?;
    let desc = unsafe { adapter.GetDesc1() }.ok()?;
    let len = desc
        .Description
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(desc.Description.len());
    let name = String::from_utf16_lossy(&desc.Description[..len])
        .trim()
        .to_owned();
    (!name.is_empty()).then_some(name)
}

pub(crate) struct Frame {
    pub texture: wgpu::Texture,
    pub layer: u32,
}

impl Frame {
    pub(crate) fn import(
        device: &wgpu::Device,
        decoder: &mut Decoder,
        info: FrameInfo,
    ) -> Option<Self> {
        let hal = unsafe { device.as_hal::<Api>() }?;
        let frame = decoder.d3d12_frame(hal.raw_device().as_raw() as usize)?;

        // FFmpeg owns a COM reference for as long as this AVFrame is retained.
        let raw = frame.texture as *mut std::ffi::c_void;
        let resource = unsafe { dx::ID3D12Resource::from_raw_borrowed(&raw) }?;
        let props = unsafe { resource.GetDesc() };
        let ten_bit = match props.Format {
            dxgi::DXGI_FORMAT_NV12 => false,
            dxgi::DXGI_FORMAT_P010 => true,
            _ => return None,
        };
        let width = u32::try_from(props.Width).ok()?;
        let layers = u32::from(props.DepthOrArraySize);
        if props.Dimension != dx::D3D12_RESOURCE_DIMENSION_TEXTURE2D
            || props.MipLevels != 1
            || props.SampleDesc.Count != 1
            || props
                .Flags
                .contains(dx::D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
            || props
                .Flags
                .contains(dx::D3D12_RESOURCE_FLAG_VIDEO_DECODE_REFERENCE_ONLY)
            || frame.layer >= layers
            || layers > device.limits().max_texture_array_layers
        {
            return None;
        }
        let format = video::plane_format(device, info, width, props.Height, ten_bit)?;
        let size = wgpu::Extent3d {
            width,
            height: props.Height,
            depth_or_array_layers: layers,
        };
        let (_, desc) = video::input_descriptors(size, format);
        let texture = unsafe {
            Device::texture_from_raw(resource.clone(), format, desc.dimension, size, 1, 1)
        };
        drop(hal);
        // FFmpeg returns its decoded resource to COMMON. The DX12 HAL
        // represents COMMON as PRESENT in the texture state tracker.
        let texture = unsafe {
            #[cfg(wgpu_27)]
            {
                device.create_texture_from_hal::<Api>(texture, &desc)
            }
            #[cfg(wgpu_30)]
            {
                device.create_texture_from_hal::<Api>(texture, &desc, wgpu::TextureUses::PRESENT)
            }
        };
        Some(Self {
            texture,
            layer: frame.layer,
        })
    }

    pub(crate) fn import_d3d11(
        device: &wgpu::Device,
        decoder: &mut Decoder,
        info: FrameInfo,
    ) -> Option<Self> {
        let hal = unsafe { device.as_hal::<Api>() }?;
        let shared = decoder.d3d11_shared_frame()?;
        let format = video::plane_format(
            device,
            info,
            shared.width,
            shared.height,
            shared.ten_bit != 0,
        )?;
        let mut resource: Option<dx::ID3D12Resource> = None;
        unsafe {
            hal.raw_device()
                .OpenSharedHandle(HANDLE(shared.handle as *mut _), &mut resource)
                .ok()?;
        }
        let resource = resource?;
        let size = wgpu::Extent3d {
            width: shared.width,
            height: shared.height,
            depth_or_array_layers: 1,
        };
        let (_, desc) = video::input_descriptors(size, format);
        let texture =
            unsafe { Device::texture_from_raw(resource, format, desc.dimension, size, 1, 1) };
        drop(hal);
        let texture = unsafe {
            #[cfg(wgpu_27)]
            {
                device.create_texture_from_hal::<Api>(texture, &desc)
            }
            #[cfg(wgpu_30)]
            {
                device.create_texture_from_hal::<Api>(texture, &desc, wgpu::TextureUses::PRESENT)
            }
        };
        Some(Self { texture, layer: 0 })
    }
}
