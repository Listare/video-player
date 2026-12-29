use wgpu::{Adapter, DownlevelFlags, Surface, SurfaceConfiguration, TextureFormat};

/// Choose an SDR surface configuration and a matching render target for egui.
///
/// Configure the surface with the first result. Use the second result for both
/// `egui_wgpu::Renderer::new` and `TextureViewDescriptor::format` on each frame.
/// They can differ when an sRGB surface supports a non-sRGB view. This lets
/// egui blend translucent layers in its expected gamma space.
///
/// Returns `None` if the adapter cannot present to this surface.
pub fn surface_config(
    surface: &Surface<'_>,
    adapter: &Adapter,
    width: u32,
    height: u32,
) -> Option<(SurfaceConfiguration, TextureFormat)> {
    let mut config = surface.get_default_config(adapter, width.max(1), height.max(1))?;
    let (format, target) = formats(
        &surface.get_capabilities(adapter).formats,
        adapter.get_downlevel_capabilities().flags,
    )?;
    config.format = format;
    if format != target {
        config.view_formats.push(target);
    }
    Some((config, target))
}

fn formats(
    formats: &[TextureFormat],
    flags: DownlevelFlags,
) -> Option<(TextureFormat, TextureFormat)> {
    let surface = egui_wgpu::preferred_framebuffer_format(formats).ok()?;
    let target = if flags.contains(DownlevelFlags::SURFACE_VIEW_FORMATS) {
        surface.remove_srgb_suffix()
    } else {
        surface
    };
    Some((surface, target))
}

#[cfg(test)]
mod tests {
    use super::*;
    use TextureFormat::*;

    #[test]
    fn prefers_native_unorm_even_when_srgb_is_first() {
        for format in [Bgra8Unorm, Rgba8Unorm] {
            assert_eq!(
                formats(&[Bgra8UnormSrgb, format], DownlevelFlags::empty()),
                Some((format, format))
            );
        }
    }

    #[test]
    fn srgb_only_surface_requires_view_support_for_unorm() {
        assert_eq!(
            formats(&[Bgra8UnormSrgb], DownlevelFlags::SURFACE_VIEW_FORMATS),
            Some((Bgra8UnormSrgb, Bgra8Unorm))
        );
        assert_eq!(
            formats(&[Bgra8UnormSrgb], DownlevelFlags::empty()),
            Some((Bgra8UnormSrgb, Bgra8UnormSrgb))
        );
        assert_eq!(formats(&[], DownlevelFlags::empty()), None);
    }
}
