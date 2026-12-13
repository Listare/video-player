use wgpu::hal::dx12::{Api, Device};
use windows::{
    Win32::Graphics::{Direct3D12 as dx, Dxgi::Common as dxgi},
    core::Interface,
};

use crate::{Decoder, ffi, video};

pub(crate) fn native_device(device: &wgpu::Device) -> usize {
    unsafe { device.as_hal::<Api>() }.map_or(0, |hal| hal.raw_device().as_raw() as usize)
}

pub(crate) struct Frame {
    pub texture: wgpu::Texture,
    pub layer: u32,
}

impl Frame {
    pub(crate) fn import(
        device: &wgpu::Device,
        decoder: &Decoder,
        info: ffi::FrameInfo,
    ) -> Option<Self> {
        let hal = unsafe { device.as_hal::<Api>() }?;
        let mut frame = ffi::D3d12Frame::default();
        let same_device = unsafe {
            ffi::vp_d3d12_frame(
                decoder.pointer(),
                hal.raw_device().as_raw() as usize,
                &mut frame,
            )
        };
        if same_device == 0 {
            return None;
        }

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
            device.create_texture_from_hal::<Api>(texture, &desc, wgpu::TextureUses::PRESENT)
        };
        Some(Self {
            texture,
            layer: frame.layer,
        })
    }
}
