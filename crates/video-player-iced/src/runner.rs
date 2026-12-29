//! Optional iced integration that selects the decoder device before iced
//! creates its renderer, sharing the GPU device with the video player.
//!
//! Wrap the `iced::application(...).run()` call in [`run`] and retrieve the
//! prepared [`Player`](crate::Player) with [`take_player`] from the first
//! application message. Use [`Renderer`] as the application renderer type;
//! see `examples/minimal_iced.rs`.
//!
//! ```no_run
//! use iced::{Element, Fill, Subscription, Task, window};
//! use video_player_iced::{
//!     InitialState, PlayerRequest, VideoMessage, VideoPlayer, runner,
//! };
//!
//! struct App {
//!     video: Option<VideoPlayer>,
//! }
//!
//! #[derive(Debug, Clone)]
//! enum Message {
//!     Poll,
//!     Video(VideoMessage),
//! }
//!
//! impl App {
//!     fn new() -> Self {
//!         Self { video: None }
//!     }
//!
//!     fn update(&mut self, message: Message) -> Task<Message> {
//!         match message {
//!             Message::Poll => {
//!                 if self.video.is_none()
//!                     && let Some(Ok(player)) = runner::take_player()
//!                 {
//!                     self.video = VideoPlayer::builder()
//!                         .player(player)
//!                         .retry_source(runner::request().expect("request"))
//!                         .initial_state(InitialState::playing())
//!                         .build()
//!                         .ok();
//!                 }
//!             }
//!             Message::Video(message) => {
//!                 if let Some(video) = &mut self.video {
//!                     let _ = video.update(message);
//!                 }
//!             }
//!         }
//!         Task::none()
//!     }
//!
//!     fn subscription(&self) -> Subscription<Message> {
//!         if let Some(video) = &self.video {
//!             video.subscription().map(Message::Video)
//!         } else {
//!             window::frames().map(|_| Message::Poll)
//!         }
//!     }
//!
//!     fn view(&self) -> Element<'_, Message, iced::Theme, runner::Renderer> {
//!         if let Some(video) = &self.video {
//!             iced::widget::container(video.view(Fill, Fill).map(Message::Video))
//!                 .width(Fill)
//!                 .height(Fill)
//!                 .into()
//!         } else {
//!             iced::widget::text("Opening video…").into()
//!         }
//!     }
//! }
//!
//! fn main() -> iced::Result {
//!     runner::run(PlayerRequest::new("video.mp4"), || {
//!         iced::application(App::new, App::update, App::view)
//!             .subscription(App::subscription)
//!             .window(window::Settings::default())
//!             .run()
//!     })
//! }
//! ```

use std::{cell::RefCell, error::Error as StdError};

use iced_widget::{
    core::{
        self, Background, Color, Font, Pixels, Point, Rectangle, Size, Transformation, renderer,
    },
    graphics::{self, Shell, Viewport, compositor},
    renderer::wgpu as iced_wgpu,
};

use crate::{
    DefaultSelectionHooks, MediaInput, Player, PlayerRequest, SelectionHooks, playback_backends,
    preferred_display_adapter, request_render_device, select_player, select_player_with_hooks,
    surface_adapters, wgpu,
};

// iced creates the compositor on the event-loop thread. The player also
// stays on that thread because it owns the audio stream.
thread_local! {
    static REQUEST: RefCell<Option<PlayerRequest>> = const { RefCell::new(None) };
    static PREPARED: RefCell<Option<Result<Player, String>>> = const { RefCell::new(None) };
    static SELECTION_HOOKS: RefCell<Option<Box<dyn SelectionHooks>>> = const { RefCell::new(None) };
}

/// Run an iced application with `request` prepared on the compositor's
/// selected decode device. The application can retrieve the opened player
/// with [`take_player`].
pub fn run<R>(request: PlayerRequest, run: impl FnOnce() -> R) -> R {
    run_with_hooks(request, DefaultSelectionHooks, run)
}

/// Like [`run`], with application decoder-selection hooks.
pub fn run_with_hooks<R>(
    request: PlayerRequest,
    hooks: impl SelectionHooks + 'static,
    run: impl FnOnce() -> R,
) -> R {
    REQUEST.set(Some(request));
    SELECTION_HOOKS.set(Some(Box::new(hooks)));
    let result = run();
    PREPARED.set(None);
    REQUEST.set(None);
    SELECTION_HOOKS.set(None);
    result
}

/// Take the prepared player once the iced application has started.
pub fn take_player() -> Option<Result<Player, String>> {
    PREPARED.take()
}

/// The active playback request while [`run`] is executing.
pub fn request() -> Option<PlayerRequest> {
    REQUEST.with_borrow(Clone::clone)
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
    ) -> Result<Self, Box<dyn StdError>> {
        let input = REQUEST
            .with_borrow(Clone::clone)
            .ok_or("missing playback request")?;
        let backends = playback_backends(input.options);
        let descriptor = wgpu::InstanceDescriptor {
            backends,
            ..Default::default()
        };
        let instance = wgpu::Instance::new(&descriptor);
        let surface = instance.create_surface(wgpu::SurfaceTarget::Window(Box::new(window)))?;
        let adapters = surface_adapters(&instance, &surface, input.options).await?;
        let descriptor = wgpu::DeviceDescriptor::default();
        let (player, adapter, device, queue) = if input.options.auto_decode.is_some() {
            let Some(adapter) = preferred_display_adapter(&adapters).cloned() else {
                return Err("no GPU adapter can present to the iced window".into());
            };
            let (device, queue) =
                request_render_device(&adapter, &descriptor, input.options).await?;
            let opened = match MediaInput::open_with_options(&input.source, &input.media) {
                Ok(media) => {
                    #[cfg(feature = "tracing")]
                    tracing::info!(video = ?media.video(), "Probed video stream");
                    Player::open_input_auto(
                        media,
                        &device,
                        &queue,
                        Some(&adapter),
                        &adapters,
                        input.options,
                    )
                }
                Err(error) => Err(error),
            };
            match opened {
                Ok(player) => (Ok(player), adapter, device, queue),
                Err(error) => (Err(error.to_string()), adapter, device, queue),
            }
        } else {
            let mut hooks = SELECTION_HOOKS.with_borrow_mut(Option::take);
            let prepared = match MediaInput::open_with_options(&input.source, &input.media) {
                Ok(media) => {
                    #[cfg(feature = "tracing")]
                    tracing::info!(video = ?media.video(), "Probed video stream");
                    if let Some(hooks) = hooks.as_mut() {
                        select_player_with_hooks(
                            media,
                            &adapters,
                            &descriptor,
                            input.options,
                            hooks.as_mut(),
                        )
                        .await
                    } else {
                        select_player(media, &adapters, &descriptor, input.options).await
                    }
                }
                Err(error) => Err(error),
            };
            match prepared {
                Ok(opened) => {
                    let adapter = opened.adapter().clone();
                    let player = opened.into_player();
                    let device = player.device().clone();
                    let queue = player.queue().clone();
                    (Ok(player), adapter, device, queue)
                }
                Err(error) => {
                    // Keep the iced error screen available even if playback could not start.
                    let Some(adapter) = adapters.first() else {
                        return Err(error.to_string().into());
                    };
                    let adapter = adapter.clone();
                    let (device, queue) = adapter.request_device(&descriptor).await?;
                    (Err(error.to_string()), adapter, device, queue)
                }
            }
        };

        let mut config = surface
            .get_default_config(&adapter, 1, 1)
            .ok_or("the playback device cannot present to the iced window")?;
        let capabilities = surface.get_capabilities(&adapter);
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
            &adapter,
            device.clone(),
            queue,
            config.format,
            settings.antialiasing,
            shell,
        );
        PREPARED.set(Some(player));
        Ok(Self {
            instance,
            adapter,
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

/// Keep iced's renderer and video primitive, with a compositor that constructs
/// the renderer using the player's device.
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

impl core::svg::Renderer for Renderer {
    fn measure_svg(&self, handle: &core::svg::Handle) -> core::Size<u32> {
        <WgpuRenderer as core::svg::Renderer>::measure_svg(&self.0, handle)
    }

    fn draw_svg(&mut self, svg: core::Svg, bounds: Rectangle, clip_bounds: Rectangle) {
        <WgpuRenderer as core::svg::Renderer>::draw_svg(&mut self.0, svg, bounds, clip_bounds);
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
