use iced_widget::{
    core::{self, Background, Color, Point, Rectangle, Size, Transformation, backend, renderer},
    graphics::{self, Shell, Viewport, compositor},
    renderer::wgpu as iced_wgpu,
};
use std::{cell::RefCell, error::Error, path::PathBuf};
use tracing::info;
use video_player::{HttpOptions, MediaInput, Player, PlayerOptions, wgpu};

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
    pub http: HttpOptions,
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
}

impl Compositor {
    async fn request(
        settings: backend::Settings,
        display: impl compositor::Display,
        window: impl compositor::Window,
        shell: Shell,
    ) -> Result<Self, Box<dyn Error>> {
        let input = INPUT
            .with_borrow(Clone::clone)
            .ok_or("missing playback input")?;
        let backends = support::backends(input.options);
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends,
            ..wgpu::InstanceDescriptor::new_with_display_handle(Box::new(display))
        });
        let surface = instance.create_surface(wgpu::SurfaceTarget::Window(Box::new(window)))?;
        let adapters =
            support::surface_adapters(&instance, &surface, backends, input.options).await?;
        let descriptor = wgpu::DeviceDescriptor::default();
        let prepared = match MediaInput::open_with_http_options(&input.source, &input.http) {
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
        let settings = iced_wgpu::window::compositor::Settings::from(settings);
        config.present_mode =
            iced_wgpu::window::compositor::present_mode_from_env().unwrap_or(settings.present_mode);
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
        })
    }
}

impl compositor::Compositor for Compositor {
    type Renderer = Renderer;
    type Surface = wgpu::Surface<'static>;

    async fn new(
        settings: backend::Settings,
        display: impl compositor::Display + Clone,
        window: impl compositor::Window + Clone,
        shell: Shell,
    ) -> Result<Self, backend::Error> {
        Self::request(settings, display, window, shell)
            .await
            .map_err(|error| backend::Error::GraphicsAdapterNotFound {
                backend: "video-player wgpu",
                reason: backend::Reason::RequestFailed(error.to_string()),
            })
    }

    fn create_renderer(&self, settings: renderer::Settings) -> Renderer {
        Renderer(iced_wgpu::Renderer::new(self.engine.clone(), settings))
    }

    fn create_surface(
        &mut self,
        window: impl compositor::Window + Clone,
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
    fn fill_quad(&mut self, quad: renderer::Quad, background: impl Into<Background>) {
        self.0.fill_quad(quad, background);
    }
    fn allocate_image(
        &self,
        handle: &core::image::Handle,
        callback: impl FnOnce(Result<core::image::Allocation, core::image::Error>) + Send + 'static,
    ) {
        self.0.allocate_image(handle, callback);
    }
    fn hint(&mut self, scale: renderer::Scale) {
        self.0.hint(scale);
    }
    fn scale(&self) -> Option<renderer::Scale> {
        self.0.scale()
    }
    fn tick(&mut self) {
        self.0.tick();
    }
    fn reset(&mut self, bounds: Rectangle) {
        self.0.reset(bounds);
    }
    fn settings(&self) -> renderer::Settings {
        self.0.settings()
    }
}

type WgpuRenderer = iced_wgpu::Renderer;

impl core::text::Renderer for Renderer {
    type Paragraph = <WgpuRenderer as core::text::Renderer>::Paragraph;
    type Editor = <WgpuRenderer as core::text::Renderer>::Editor;

    const ICON_FONT: core::Font = WgpuRenderer::ICON_FONT;
    const CHECKMARK_ICON: char = WgpuRenderer::CHECKMARK_ICON;
    const ARROW_DOWN_ICON: char = WgpuRenderer::ARROW_DOWN_ICON;
    const SCROLL_UP_ICON: char = WgpuRenderer::SCROLL_UP_ICON;
    const SCROLL_DOWN_ICON: char = WgpuRenderer::SCROLL_DOWN_ICON;
    const SCROLL_LEFT_ICON: char = WgpuRenderer::SCROLL_LEFT_ICON;
    const SCROLL_RIGHT_ICON: char = WgpuRenderer::SCROLL_RIGHT_ICON;
    const ICED_LOGO: char = WgpuRenderer::ICED_LOGO;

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

impl iced_wgpu::primitive::Renderer for Renderer {
    fn draw_primitive(&mut self, bounds: Rectangle, primitive: impl iced_wgpu::Primitive) {
        self.0.draw_primitive(bounds, primitive);
    }
}

impl renderer::Headless for Renderer {
    async fn new(settings: renderer::Settings, backend: Option<&str>) -> Option<Self> {
        <WgpuRenderer as renderer::Headless>::new(settings, backend)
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
