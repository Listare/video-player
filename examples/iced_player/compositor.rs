use iced_widget::{
    core::{
        self, Background, Color, Font, Pixels, Point, Rectangle, Size, Transformation, renderer,
    },
    graphics::{self, Shell, Viewport, compositor},
    renderer::wgpu as iced_wgpu,
};
use std::{cell::RefCell, error::Error, path::PathBuf};
use tracing::info;
use video_player::wgpu27::{InputOptions, MediaInput, Player, PlayerOptions, wgpu};

use crate::support;

// iced creates the compositor on the event-loop thread. The player also
// stays on that thread because it owns the audio stream.
thread_local! {
    static INPUT: RefCell<Option<Input>> = const { RefCell::new(None) };
    static PREPARED: RefCell<Option<Result<Player, String>>> = const { RefCell::new(None) };
}

#[derive(Clone)]
pub struct Input {
    pub source: PathBuf,
    pub media: InputOptions,
    pub options: PlayerOptions,
}

pub fn run(input: Input, run: impl FnOnce() -> iced::Result) -> iced::Result {
    INPUT.set(Some(input));
    let result = run();
    PREPARED.set(None);
    INPUT.set(None);
    result
}

pub fn take_player() -> Option<Result<Player, String>> {
    PREPARED.take()
}

pub struct Compositor {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    engine: iced_wgpu::Engine,
    device: wgpu::Device,
    config: wgpu::SurfaceConfiguration,
    settings: iced_wgpu::settings::Settings,
}

impl Compositor {
    async fn request(
        settings: iced_wgpu::settings::Settings,
        window: impl compositor::Window,
        shell: Shell,
    ) -> Result<Self, Box<dyn Error>> {
        let input = INPUT
            .with_borrow(Clone::clone)
            .ok_or("missing playback input")?;
        let backends = support::backends(input.options);
        let descriptor = wgpu::InstanceDescriptor {
            backends,
            ..Default::default()
        };
        let instance = wgpu::Instance::new(&descriptor);
        let surface = instance.create_surface(wgpu::SurfaceTarget::Window(Box::new(window)))?;
        let adapters =
            support::surface_adapters(&instance, &surface, backends, input.options).await?;
        let descriptor = wgpu::DeviceDescriptor::default();
        let prepared = match MediaInput::open_with_options(&input.source, &input.media) {
            Ok(media) => {
                info!(video = ?media.video(), "Probed video stream");
                support::select_player(media, &adapters, &descriptor, input.options).await
            }
            Err(error) => Err(error),
        };
        let (player, adapter, device, queue) = match prepared {
            Ok((player, adapter)) => {
                let device = player.device().clone();
                let queue = player.queue().clone();
                (Ok(player), adapter, device, queue)
            }
            Err(error) => {
                // Keep the iced error screen available even if playback could not start.
                let adapter = &adapters[0];
                let (device, queue) = adapter.request_device(&descriptor).await?;
                (Err(error.to_string()), adapter, device, queue)
            }
        };

        let mut config = surface
            .get_default_config(adapter, 1, 1)
            .ok_or("the playback device cannot present to the iced window")?;
        let capabilities = surface.get_capabilities(adapter);
        if let Some(format) = capabilities.formats.into_iter().find(|format| {
            format.is_srgb() == graphics::color::GAMMA_CORRECTION
                && format.required_features().is_empty()
        }) {
            config.format = format;
        }
        if capabilities
            .alpha_modes
            .contains(&wgpu::CompositeAlphaMode::PreMultiplied)
        {
            config.alpha_mode = wgpu::CompositeAlphaMode::PreMultiplied;
        }
        config.present_mode =
            iced_wgpu::settings::present_mode_from_env().unwrap_or(settings.present_mode);
        config.desired_maximum_frame_latency = 1;

        let engine = iced_wgpu::Engine::new(
            adapter,
            device.clone(),
            queue,
            config.format,
            settings.antialiasing,
            shell,
        );
        PREPARED.set(Some(player));
        Ok(Self {
            instance,
            adapter: adapter.clone(),
            engine,
            device,
            config,
            settings,
        })
    }
}

impl compositor::Compositor for Compositor {
    type Renderer = Renderer;
    type Surface = wgpu::Surface<'static>;

    async fn with_backend(
        settings: graphics::Settings,
        _display: impl compositor::Display,
        compatible_window: impl compositor::Window,
        shell: Shell,
        backend: Option<&str>,
    ) -> Result<Self, graphics::Error> {
        match backend {
            None | Some("wgpu") => {
                let mut settings = iced_wgpu::settings::Settings::from(settings);
                if let Some(backends) = wgpu::Backends::from_env() {
                    settings.backends = backends;
                }
                if let Some(present_mode) = iced_wgpu::settings::present_mode_from_env() {
                    settings.present_mode = present_mode;
                }
                Self::request(settings, compatible_window, shell)
                    .await
                    .map_err(|error| graphics::Error::GraphicsAdapterNotFound {
                        backend: "video-player wgpu",
                        reason: graphics::error::Reason::RequestFailed(error.to_string()),
                    })
            }
            Some(backend) => Err(graphics::Error::GraphicsAdapterNotFound {
                backend: "wgpu",
                reason: graphics::error::Reason::DidNotMatch {
                    preferred_backend: backend.to_owned(),
                },
            }),
        }
    }

    fn create_renderer(&self) -> Renderer {
        Renderer(iced_wgpu::Renderer::new(
            self.engine.clone(),
            self.settings.default_font,
            self.settings.default_text_size,
        ))
    }

    fn create_surface<W: compositor::Window + Clone>(
        &mut self,
        window: W,
        width: u32,
        height: u32,
    ) -> Self::Surface {
        let mut surface = self
            .instance
            .create_surface(wgpu::SurfaceTarget::Window(Box::new(window)))
            .expect("create iced surface");
        if width > 0 && height > 0 {
            self.configure_surface(&mut surface, width, height);
        }
        surface
    }

    fn configure_surface(&mut self, surface: &mut Self::Surface, width: u32, height: u32) {
        surface.configure(
            &self.device,
            &wgpu::SurfaceConfiguration {
                width,
                height,
                ..self.config.clone()
            },
        );
    }

    fn information(&self) -> compositor::Information {
        let info = self.adapter.get_info();
        compositor::Information {
            adapter: info.name,
            backend: format!("{:?}", info.backend),
        }
    }

    fn present(
        &mut self,
        renderer: &mut Renderer,
        surface: &mut Self::Surface,
        viewport: &Viewport,
        background_color: Color,
        on_pre_present: impl FnOnce(),
    ) -> Result<(), compositor::SurfaceError> {
        iced_wgpu::window::compositor::present(
            &mut renderer.0,
            surface,
            viewport,
            background_color,
            on_pre_present,
        )
    }

    fn screenshot(
        &mut self,
        renderer: &mut Renderer,
        viewport: &Viewport,
        color: Color,
    ) -> Vec<u8> {
        renderer.0.screenshot(viewport, color)
    }
}

// Keep iced's renderer and video primitive, with a compositor that can
// construct the renderer using the player's device.
pub struct Renderer(iced_wgpu::Renderer);

impl compositor::Default for Renderer {
    type Compositor = Compositor;
}

impl core::Renderer for Renderer {
    fn start_layer(&mut self, bounds: Rectangle) {
        self.0.start_layer(bounds);
    }
    fn end_layer(&mut self) {
        self.0.end_layer();
    }
    fn start_transformation(&mut self, transformation: Transformation) {
        self.0.start_transformation(transformation);
    }
    fn end_transformation(&mut self) {
        self.0.end_transformation();
    }
    fn fill_quad(&mut self, quad: core::renderer::Quad, background: impl Into<Background>) {
        self.0.fill_quad(quad, background);
    }
    fn allocate_image(
        &mut self,
        handle: &core::image::Handle,
        callback: impl FnOnce(Result<core::image::Allocation, core::image::Error>) + Send + 'static,
    ) {
        self.0.allocate_image(handle, callback);
    }
    fn reset(&mut self, bounds: Rectangle) {
        self.0.reset(bounds);
    }
}

type WgpuRenderer = iced_wgpu::Renderer;

impl core::text::Renderer for Renderer {
    type Font = <WgpuRenderer as core::text::Renderer>::Font;
    type Paragraph = <WgpuRenderer as core::text::Renderer>::Paragraph;
    type Editor = <WgpuRenderer as core::text::Renderer>::Editor;

    const ICON_FONT: Self::Font = WgpuRenderer::ICON_FONT;
    const CHECKMARK_ICON: char = WgpuRenderer::CHECKMARK_ICON;
    const ARROW_DOWN_ICON: char = WgpuRenderer::ARROW_DOWN_ICON;
    const SCROLL_UP_ICON: char = WgpuRenderer::SCROLL_UP_ICON;
    const SCROLL_DOWN_ICON: char = WgpuRenderer::SCROLL_DOWN_ICON;
    const SCROLL_LEFT_ICON: char = WgpuRenderer::SCROLL_LEFT_ICON;
    const SCROLL_RIGHT_ICON: char = WgpuRenderer::SCROLL_RIGHT_ICON;
    const ICED_LOGO: char = WgpuRenderer::ICED_LOGO;

    fn default_font(&self) -> Self::Font {
        self.0.default_font()
    }

    fn default_size(&self) -> Pixels {
        self.0.default_size()
    }

    fn fill_paragraph(
        &mut self,
        text: &Self::Paragraph,
        position: Point,
        color: Color,
        clip: Rectangle,
    ) {
        self.0.fill_paragraph(text, position, color, clip);
    }

    fn fill_editor(
        &mut self,
        editor: &Self::Editor,
        position: Point,
        color: Color,
        clip: Rectangle,
    ) {
        self.0.fill_editor(editor, position, color, clip);
    }

    fn fill_text(&mut self, text: core::Text, position: Point, color: Color, clip: Rectangle) {
        self.0.fill_text(text, position, color, clip);
    }
}

impl graphics::text::Renderer for Renderer {
    fn fill_raw(&mut self, raw: graphics::text::Raw) {
        self.0.fill_raw(raw);
    }
}

impl iced_wgpu::primitive::Renderer for Renderer {
    fn draw_primitive(&mut self, bounds: Rectangle, primitive: impl iced_wgpu::Primitive) {
        self.0.draw_primitive(bounds, primitive);
    }
}

impl renderer::Headless for Renderer {
    async fn new(
        default_font: Font,
        default_text_size: Pixels,
        backend: Option<&str>,
    ) -> Option<Self> {
        <WgpuRenderer as renderer::Headless>::new(default_font, default_text_size, backend)
            .await
            .map(Self)
    }

    fn name(&self) -> String {
        renderer::Headless::name(&self.0)
    }

    fn screenshot(&mut self, size: Size<u32>, scale_factor: f32, color: Color) -> Vec<u8> {
        renderer::Headless::screenshot(&mut self.0, size, scale_factor, color)
    }
}
