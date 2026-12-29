//! Optional ready-to-run winit + egui-wgpu integration. It creates the
//! window, surface, renderer and a [`VideoPlayer`](crate::VideoPlayer) using
//! the library's adapter/decoder selection.
//!
//! ```no_run
//! use video_player_egui::{PlayerRequest, runner};
//!
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     runner::run(
//!         PlayerRequest::new("video.mp4"),
//!         runner::RunnerOptions::default(),
//!     )?;
//!     Ok(())
//! }
//! ```

use std::{
    error::Error,
    future::Future,
    pin::pin,
    sync::Arc,
    task::{Context, Poll, Wake, Waker},
    thread,
    time::{Duration, Instant},
};

use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::{ElementState, KeyEvent, StartCause, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    keyboard::{Key, NamedKey},
    window::{Window, WindowId},
};

use crate::{
    Controls, DecodePath, HookError, InitialState, MediaInput, OverlayColors, Palette,
    PlaybackState, Player, PlayerRequest, PlayerTheme, SelectionHooks, SourceProvider, Strings,
    VideoPlayer, playback_backends, preferred_display_adapter, request_render_device,
    select_player, select_player_with_hooks, surface_adapters, wgpu,
};

/// Dynamic title provider for the built-in runner.
pub type TitleProvider = Box<dyn Fn(&PlaybackState) -> String>;

/// A custom UI callback used instead of the default [`VideoPlayer::ui`] call.
pub type CustomUi = Box<
    dyn FnMut(
        &mut egui::Ui,
        &mut VideoPlayer,
        &mut egui_wgpu::Renderer,
    ) -> Result<(), crate::Error>,
>;

/// Configuration for the built-in egui runner.
pub struct RunnerOptions {
    pub title: String,
    pub size: (u32, u32),
    pub initial: InitialState,
    pub controls: Controls,
    pub theme: PlayerTheme,
    pub palette: Option<Palette>,
    pub overlay: OverlayColors,
    pub strings: Strings,
    /// Optional custom layout/controls callback. When set, it replaces the
    /// default video + control-bar layout.
    pub custom_ui: Option<CustomUi>,
    /// Optional hooks for filtering/ranking decoder candidates.
    pub selection_hooks: Option<Box<dyn SelectionHooks>>,
    /// Optional dynamic window title provider.
    pub title_provider: Option<TitleProvider>,
    /// Optional source provider for initial opening and retry/refresh.
    pub source_provider: Option<Box<dyn SourceProvider>>,
}

impl Default for RunnerOptions {
    fn default() -> Self {
        Self {
            title: "video-player".into(),
            size: (1100, 660),
            initial: InitialState::playing(),
            controls: Controls::default(),
            theme: PlayerTheme::Dark,
            palette: None,
            overlay: OverlayColors::default(),
            strings: Strings::default(),
            custom_ui: None,
            selection_hooks: None,
            title_provider: None,
            source_provider: None,
        }
    }
}

/// Information captured when the runner exits.
#[derive(Clone, Debug, Default)]
pub struct RunSummary {
    pub frames: u64,
    pub decode_path: Option<DecodePath>,
    pub error: Option<HookError>,
}

/// Open a window and play `request` with the default [`VideoPlayer`] UI.
pub fn run(
    request: PlayerRequest,
    mut options: RunnerOptions,
) -> Result<RunSummary, Box<dyn Error>> {
    let custom_ui = options.custom_ui.take();
    let event_loop = EventLoop::new()?;
    let mut app = App {
        custom_ui,
        request,
        options,
        state: None,
        summary: None,
        error: None,
    };
    event_loop.run_app(&mut app)?;
    if let Some(error) = app.error {
        return Err(error);
    }
    let summary = app.summary.unwrap_or_default();
    if let Some(error) = summary.error {
        return Err(error.into());
    }
    if summary.frames == 0 {
        return Err("no video frames were presented".into());
    }
    Ok(summary)
}

struct App {
    request: PlayerRequest,
    options: RunnerOptions,
    custom_ui: Option<CustomUi>,
    state: Option<State>,
    summary: Option<RunSummary>,
    error: Option<Box<dyn Error>>,
}

impl ApplicationHandler for App {
    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        self.summary = self.state.take().map(|state| RunSummary {
            frames: state.frames,
            decode_path: state.video.info().and_then(|info| {
                info.last_decoded_frame
                    .map(|frame| frame.path)
                    .or(state.decode_path)
            }),
            error: state.video.error().cloned(),
        });
    }

    fn new_events(&mut self, _event_loop: &ActiveEventLoop, cause: StartCause) {
        if !matches!(cause, StartCause::ResumeTimeReached { .. }) {
            return;
        }
        let Some(state) = &mut self.state else {
            return;
        };
        if state
            .next_repaint
            .is_some_and(|deadline| deadline <= Instant::now())
        {
            state.next_repaint = None;
            state.window.request_redraw();
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let deadline = self.state.as_ref().and_then(|state| state.next_repaint);
        event_loop.set_control_flow(match deadline {
            Some(deadline) => ControlFlow::WaitUntil(deadline),
            None => ControlFlow::Wait,
        });
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.state.is_some() {
            return;
        }
        match start(
            &self.request,
            &mut self.options,
            self.custom_ui.take(),
            event_loop,
        ) {
            Ok(state) => {
                state.window.request_redraw();
                self.state = Some(state);
            }
            Err(error) => {
                self.error = Some(error);
                event_loop.exit();
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        let Some(state) = self.state.as_mut() else {
            return;
        };
        match &event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                state.resize(size.width, size.height);
                state.window.request_redraw();
            }
            WindowEvent::KeyboardInput {
                event:
                    KeyEvent {
                        logical_key: Key::Named(NamedKey::Escape),
                        state: ElementState::Pressed,
                        ..
                    },
                ..
            } => event_loop.exit(),
            WindowEvent::RedrawRequested => {
                if let Err(error) = state.redraw() {
                    self.error = Some(error);
                    event_loop.exit();
                }
            }
            _ => {
                let response = state.egui_state.on_window_event(&state.window, &event);
                if response.repaint {
                    state.window.request_redraw();
                }
            }
        }
    }
}

struct State {
    egui_state: egui_winit::State,
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    video: VideoPlayer,
    egui_ctx: egui::Context,
    renderer: egui_wgpu::Renderer,
    viewport_info: egui::ViewportInfo,
    device: wgpu::Device,
    queue: wgpu::Queue,
    frames: u64,
    decode_path: Option<DecodePath>,
    next_repaint: Option<Instant>,
    custom_ui: Option<CustomUi>,
    title_provider: Option<TitleProvider>,
    last_title: String,
}

fn start(
    request: &PlayerRequest,
    options: &mut RunnerOptions,
    custom_ui: Option<CustomUi>,
    event_loop: &ActiveEventLoop,
) -> Result<State, Box<dyn Error>> {
    let title_provider = options.title_provider.take();
    let mut selection_hooks = options.selection_hooks.take();
    let source_provider = options.source_provider.take();
    let window = Arc::new(
        event_loop.create_window(
            Window::default_attributes()
                .with_title(options.title.clone())
                .with_inner_size(LogicalSize::new(
                    options.size.0 as f64,
                    options.size.1 as f64,
                )),
        )?,
    );
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = playback_backends(request.options);
    let instance = wgpu::Instance::new(descriptor);
    let surface = instance.create_surface(window.clone())?;
    let adapters = block_on(surface_adapters(&instance, &surface, request.options))?;
    let (adapter, player, device, queue) = if source_provider.is_some() {
        let adapter = adapters
            .first()
            .cloned()
            .ok_or("no GPU adapter can present to this window")?;
        let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;
        (adapter, None, device, queue)
    } else {
        let input = MediaInput::open_with_options(&request.source, &request.media)?;
        #[cfg(feature = "tracing")]
        tracing::info!(video = ?input.video(), "Probed video stream");
        let descriptor = wgpu::DeviceDescriptor::default();
        if request.options.auto_decode.is_some() {
            let adapter = preferred_display_adapter(&adapters)
                .cloned()
                .ok_or("no GPU adapter can present to this window")?;
            let (device, queue) = block_on(request_render_device(
                &adapter,
                &descriptor,
                request.options,
            ))?;
            let player = Player::open_input_auto(
                input,
                &device,
                &queue,
                Some(&adapter),
                &adapters,
                request.options,
            )?;
            (adapter, Some(player), device, queue)
        } else {
            let opened = if let Some(hooks) = selection_hooks.as_mut() {
                block_on(select_player_with_hooks(
                    input,
                    &adapters,
                    &descriptor,
                    request.options,
                    hooks.as_mut(),
                ))?
            } else {
                block_on(select_player(
                    input,
                    &adapters,
                    &descriptor,
                    request.options,
                ))?
            };
            let adapter = opened.adapter().clone();
            let player = opened.into_player();
            let device = player.device().clone();
            let queue = player.queue().clone();
            (adapter, Some(player), device, queue)
        }
    };
    let decode_path = player.as_ref().and_then(|player| {
        player
            .playback_info()
            .last_decoded_frame
            .map(|frame| frame.path)
    });
    let size = window.inner_size();
    let config = surface
        .get_default_config(&adapter, size.width.max(1), size.height.max(1))
        .ok_or("the GPU cannot present to this window")?;
    surface.configure(&device, &config);

    let egui_ctx = egui::Context::default();
    crate::fonts::install_cjk_font_provider(&egui_ctx);
    egui_ctx.set_visuals(egui::Visuals::dark());
    let egui_state = egui_winit::State::new(
        egui_ctx.clone(),
        egui::ViewportId::ROOT,
        window.as_ref(),
        Some(window.scale_factor() as f32),
        window.theme(),
        None,
    );
    let mut viewport_info = egui::ViewportInfo::default();
    egui_winit::update_viewport_info(&mut viewport_info, &egui_ctx, window.as_ref(), true);
    let renderer = egui_wgpu::Renderer::new(
        &device,
        config.format,
        egui_wgpu::RendererOptions::default(),
    );

    let mut builder = VideoPlayer::builder().initial_state(options.initial.clone());
    if let Some(player) = player {
        builder = builder.player(player).retry_source(request.clone());
    } else if let Some(provider) = source_provider {
        builder = builder.device(&device, &queue).source_provider(provider);
    }
    let mut builder = builder
        .controls(options.controls.clone())
        .theme(options.theme)
        .overlay(options.overlay)
        .strings(options.strings.clone());
    if let Some(palette) = options.palette {
        builder = builder.palette(palette);
    }
    let video = builder.build()?;

    Ok(State {
        window,
        surface,
        config,
        video,
        egui_ctx,
        egui_state,
        renderer,
        viewport_info,
        device,
        queue,
        frames: 0,
        decode_path,
        next_repaint: None,
        custom_ui,
        title_provider,
        last_title: options.title.clone(),
    })
}

impl State {
    fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(
            self.video.player().expect("runner player is open").device(),
            &self.config,
        );
    }

    fn ui(&mut self, root: &mut egui::Ui) -> Result<(), crate::Error> {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(root, |ui| {
                let Self {
                    video,
                    renderer,
                    custom_ui,
                    ..
                } = self;
                if let Some(custom_ui) = custom_ui {
                    custom_ui(ui, video, renderer)
                } else {
                    video.ui(ui, renderer).map(|_| ())
                }
            })
            .inner
    }

    fn redraw(&mut self) -> Result<(), Box<dyn Error>> {
        self.next_repaint = None;
        let device = self.device.clone();
        let queue = self.queue.clone();
        egui_winit::update_viewport_info(
            &mut self.viewport_info,
            &self.egui_ctx,
            &self.window,
            false,
        );
        let mut raw_input = self.egui_state.take_egui_input(&self.window);
        raw_input
            .viewports
            .insert(egui::ViewportId::ROOT, self.viewport_info.clone());
        let ctx = self.egui_ctx.clone();
        let mut result = Ok(());
        let mut output = ctx.run_ui(raw_input, |ui| {
            result = self.ui(ui);
        });
        result?;
        let mut actions_requested = Vec::new();
        if let Some(viewport_output) = output.viewport_output.get_mut(&egui::ViewportId::ROOT) {
            let commands = std::mem::take(&mut viewport_output.commands);
            egui_winit::process_viewport_commands(
                &ctx,
                &mut self.viewport_info,
                commands,
                &self.window,
                &mut actions_requested,
            );
        }
        for action in actions_requested {
            #[cfg(feature = "tracing")]
            tracing::warn!(?action, "egui viewport action is not handled by the runner");
        }

        if let Some(provider) = &self.title_provider
            && let Some(state) = self.video.state()
        {
            let title = provider(&state);
            if title != self.last_title {
                self.window.set_title(&title);
                self.last_title = title;
            }
        }
        if let Some(info) = self.video.info()
            && info.delivered_video_frames != self.frames
        {
            self.frames = info.delivered_video_frames;
            #[cfg(feature = "tracing")]
            if (self.frames == 1 || self.frames.is_multiple_of(60))
                && let Some(frame) = info.last_decoded_frame
            {
                tracing::info!(
                    "{:?} {}×{} {:?}",
                    frame.position,
                    frame.width,
                    frame.height,
                    frame.path
                );
            }
        }

        self.egui_state
            .handle_platform_output(&self.window, output.platform_output);

        for (id, deltas) in output.textures_delta.set.drain() {
            for delta in deltas {
                self.renderer.update_texture(&device, &queue, id, &delta);
            }
        }
        let paint_jobs = ctx.tessellate(output.shapes, output.pixels_per_point);
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [self.config.width, self.config.height],
            pixels_per_point: output.pixels_per_point,
        };

        let texture = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(texture)
            | wgpu::CurrentSurfaceTexture::Suboptimal(texture) => texture,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&device, &self.config);
                self.window.request_redraw();
                return Ok(());
            }
            // Timeout, occlusion, and validation failures just skip this frame.
            _ => return Ok(()),
        };
        let view = texture
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("egui"),
        });
        let user_commands =
            self.renderer
                .update_buffers(&device, &queue, &mut encoder, &paint_jobs, &screen);
        {
            let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("egui"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            self.renderer
                .render(&mut pass.forget_lifetime(), &paint_jobs, &screen);
        }
        queue.submit(user_commands);
        queue.submit([encoder.finish()]);
        queue.present(texture);

        for id in output.textures_delta.free.drain() {
            self.renderer.free_texture(&id);
        }

        if let Some(viewport) = output.viewport_output.get(&egui::ViewportId::ROOT) {
            if viewport.repaint_delay.is_zero() {
                self.window.request_redraw();
            } else if viewport.repaint_delay != Duration::MAX {
                self.next_repaint = Instant::now().checked_add(viewport.repaint_delay);
            }
        }
        Ok(())
    }
}

fn block_on<T>(operation: impl Future<Output = T>) -> T {
    struct WakeThread(thread::Thread);

    impl Wake for WakeThread {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }

    let waker = Waker::from(Arc::new(WakeThread(thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut operation = pin!(operation);
    loop {
        match operation.as_mut().poll(&mut context) {
            Poll::Ready(output) => return output,
            Poll::Pending => thread::park(),
        }
    }
}
