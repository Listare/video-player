use std::error::Error;
use tracing::{info, warn};

use crate::backend::{
    self, DecodeMethod, Error as PlayerError, HardwareAcceleration, HardwareBackend, MediaInput,
    Player, PlayerOptions, wgpu,
};

pub fn backends(options: PlayerOptions) -> wgpu::Backends {
    match (cfg!(windows), options.hardware_backend) {
        (true, HardwareBackend::D3d12) => wgpu::Backends::DX12,
        (true, HardwareBackend::Auto) => wgpu::Backends::VULKAN | wgpu::Backends::DX12,
        _ => wgpu::Backends::VULKAN,
    }
}

pub async fn surface_adapters(
    instance: &wgpu::Instance,
    surface: &wgpu::Surface<'_>,
    backends: wgpu::Backends,
    options: PlayerOptions,
) -> Result<Vec<wgpu::Adapter>, Box<dyn Error>> {
    if options.hardware_backend == HardwareBackend::Auto
        && options.hardware != HardwareAcceleration::Disabled
    {
        let mut adapters = backend::enumerate_adapters(instance, backends).await;
        adapters.retain(|adapter| adapter.is_surface_supported(surface));
        adapters.sort_by_key(|adapter| match adapter.get_info().device_type {
            wgpu::DeviceType::DiscreteGpu => 0,
            wgpu::DeviceType::IntegratedGpu => 1,
            wgpu::DeviceType::VirtualGpu => 2,
            wgpu::DeviceType::Other => 3,
            wgpu::DeviceType::Cpu => 4,
        });
        if adapters.is_empty() {
            return Err("no GPU adapter can present to this window".into());
        }
        Ok(adapters)
    } else {
        Ok(vec![
            instance
                .request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: if cfg!(target_os = "linux")
                        && options.hardware_backend == HardwareBackend::Vaapi
                    {
                        wgpu::PowerPreference::LowPower
                    } else {
                        wgpu::PowerPreference::HighPerformance
                    },
                    compatible_surface: Some(surface),
                    ..Default::default()
                })
                .await?,
        ])
    }
}

fn method_matches(method: DecodeMethod, options: PlayerOptions) -> bool {
    let candidate = method.apply(options);
    if candidate.hardware == HardwareAcceleration::Disabled {
        return matches!(
            options.hardware,
            HardwareAcceleration::Disabled | HardwareAcceleration::Preferred
        );
    }
    if options.hardware_backend != HardwareBackend::Auto
        && options.hardware_backend != candidate.hardware_backend
    {
        return false;
    }
    match options.hardware {
        HardwareAcceleration::Disabled => false,
        HardwareAcceleration::Required => candidate.hardware == HardwareAcceleration::Required,
        HardwareAcceleration::Preferred | HardwareAcceleration::RequireHardware => true,
    }
}

pub async fn select_player<'a>(
    mut input: MediaInput,
    adapters: &'a [wgpu::Adapter],
    descriptor: &wgpu::DeviceDescriptor<'_>,
    options: PlayerOptions,
) -> Result<(Player, &'a wgpu::Adapter), PlayerError> {
    let mut candidates: Vec<_> = adapters
        .iter()
        .flat_map(|adapter| {
            input
                .decode_methods(adapter)
                .into_iter()
                .filter(|&method| method_matches(method, options))
                .map(move |method| (adapter, method))
        })
        .collect();
    candidates.sort_by_key(|(_, method)| match method {
        DecodeMethod::VulkanVideo => 0,
        method => match method.apply(options).hardware {
            HardwareAcceleration::Required => 1,
            HardwareAcceleration::Disabled => 3,
            _ => 2,
        },
    });

    let mut last_error = PlayerError::Hardware("no decoder matches the requested options");
    for (adapter, method) in candidates {
        let name = adapter.get_info().name;
        info!(adapter = %name, ?method, "Trying decoder");
        match unsafe { input.prepare(method, adapter, descriptor, options) }.await {
            Ok(prepared) => {
                info!(adapter = %name, ?method, path = ?prepared.first_frame().path, "Selected decoder");
                return Ok((prepared.into_player(), adapter));
            }
            Err(failed) => {
                warn!(adapter = %name, ?method, error = %failed.error, "Decoder attempt failed");
                last_error = failed.error;
                input = failed.input;
            }
        }
    }
    Err(last_error)
}
