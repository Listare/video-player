//! egui-driven player. The library's `VideoPlayer` owns playback, decoding
//! ticks, repaint scheduling and the optional control overlay.
//!
//! ```sh
//! cargo run --features "egui tracing" --example egui_player -- video.mp4
//! ```

#[path = "support/niri.rs"]
mod niri;

use backend::{
    Error as PlayerError, HardwareAcceleration, HardwareBackend, InputOptions, MediaInput,
    PlayerOptions, wgpu,
};
use clap::{
    Parser,
    builder::{PossibleValuesParser, TypedValueParser},
};
use std::{
    error::Error,
    future::Future,
    path::{Path, PathBuf},
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, Wake, Waker},
    thread,
    time::{Duration, Instant},
};
use tracing::{info, warn};
use video_player::egui::{
    AutoDecodeOptions, Controls, DecoderCandidate, InitialState, PlaybackEvent, PlaybackStatusKind,
    Player, PlayerAction, PlayerRequest, PlayerTheme, SelectionHooks, Strings, VideoPlayer,
    format_time,
};
use video_player::wgpu30 as backend;
use winit::{
    application::ApplicationHandler,
    dpi::{LogicalSize, PhysicalPosition},
    event::{ElementState, KeyEvent, StartCause, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    keyboard::{Key, NamedKey},
    raw_window_handle::{DisplayHandle, HandleError, HasDisplayHandle},
    window::{Window, WindowId, WindowLevel},
};

fn parse_hw_backend(s: &str) -> Result<HardwareBackend, String> {
    Ok(match s {
        "auto" => HardwareBackend::Auto,
        "vulkan" => HardwareBackend::Vulkan,
        "vaapi" => HardwareBackend::Vaapi,
        "d3d12" => HardwareBackend::D3d12,
        _ => return Err("--hw-backend expects auto, vulkan, vaapi or d3d12".into()),
    })
}

fn parse_header(input: &str) -> Result<(String, String), String> {
    let (name, value) = input
        .split_once(':')
        .ok_or("expected a field in NAME: VALUE form")?;
    Ok((name.to_owned(), value.trim_matches([' ', '\t']).to_owned()))
}

fn parse_option(input: &str) -> Result<(String, String), String> {
    let (name, value) = input
        .split_once('=')
        .ok_or("expected an option in NAME=VALUE form")?;
    let name = name.trim();
    if name.is_empty() {
        return Err("expected an option in NAME=VALUE form".into());
    }
    Ok((name.to_owned(), value.to_owned()))
}

struct LogSelection;

impl SelectionHooks for LogSelection {
    fn on_attempt_failed(&mut self, candidate: &DecoderCandidate<'_>, error: &PlayerError) {
        warn!(
            adapter = %candidate.info.name,
            method = ?candidate.method,
            %error,
            "selection hook: decoder attempt failed"
        );
    }

    fn on_selected(&mut self, candidate: &DecoderCandidate<'_>, opened: &backend::OpenedPlayer) {
        info!(
            adapter = %candidate.info.name,
            method = ?candidate.method,
            path = ?opened.decode_path(),
            "selection hook: decoder selected"
        );
    }
}

#[derive(Parser)]
#[command(
    after_help = "Controls: Space play/pause · ↑/↓ volume · [/] speed · 0 reset speed · ←/→ seek 5s · Shift+←/→ seek 30s · Home restart · Esc quit"
)]
struct Cli {
    /// Local media path or FFmpeg URL, such as https://example.com/video.mp4.
    source: PathBuf,
    /// HTTP Referer field.
    #[arg(long, value_name = "URL")]
    referer: Option<String>,
    /// HTTP User-Agent field.
    #[arg(long, value_name = "AGENT")]
    user_agent: Option<String>,
    /// Additional HTTP header, repeat for each field.
    #[arg(long = "header", value_name = "NAME: VALUE", value_parser = parse_header)]
    headers: Vec<(String, String)>,
    /// Additional FFmpeg input option, repeat for each option, such as probesize=4194304.
    #[arg(long = "option", value_name = "NAME=VALUE", value_parser = parse_option)]
    ffmpeg_options: Vec<(String, String)>,
    #[arg(long)]
    mute: bool,
    /// Try hardware decoders only, allowing GPU readback.
    #[arg(long, group = "acceleration")]
    require_hardware: bool,
    /// Try only hardware paths that can import the decoded frame directly.
    #[arg(long, group = "acceleration")]
    require_zero_copy: bool,
    /// Restrict hardware attempts to the selected backend.
    #[arg(long, default_value = "auto", value_parser = PossibleValuesParser::new(["auto", "vulkan", "vaapi", "d3d12"]).map(|s| parse_hw_backend(&s).unwrap()))]
    hw_backend: HardwareBackend,
    /// Try software decoding only.
    #[arg(long, group = "acceleration")]
    software: bool,
    /// Automatically choose the decode device/GPU and switch when performance drops.
    #[arg(long)]
    auto_decode: bool,
    /// Minimum delivered FPS for automatic decode mode.
    #[arg(long, requires = "auto_decode")]
    auto_min_fps: Option<f32>,
}

fn main() -> Result<(), Box<dyn Error>> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();
    let args = Cli::parse();
    let event_loop = EventLoop::new()?;
    let mut app = App {
        source: args.source,
        media: InputOptions {
            options: args.ffmpeg_options,
            referer: args.referer,
            user_agent: args.user_agent,
            headers: args.headers,
        },
        options: PlayerOptions {
            hardware: if args.require_hardware {
                HardwareAcceleration::RequireHardware
            } else if args.require_zero_copy {
                HardwareAcceleration::Required
            } else if args.software {
                HardwareAcceleration::Disabled
            } else {
                HardwareAcceleration::Preferred
            },
            hardware_backend: args.hw_backend,
            audio: !args.mute,
            auto_decode: args.auto_decode.then(|| {
                let mut auto = AutoDecodeOptions::default();
                if let Some(min_fps) = args.auto_min_fps {
                    auto.min_fps = min_fps;
                }
                auto
            }),
            ..Default::default()
        },
        state: None,
        frames: None,
        error: None,
    };
    event_loop.run_app(&mut app)?;
    let Some(frames) = app.frames else {
        return match app.error {
            Some(error) => Err(error),
            None => Err("no window was created".into()),
        };
    };
    info!("Presented {frames} frames");
    if let Some(error) = app.error {
        return Err(error);
    }
    if frames == 0 {
        return Err("no video frames were presented".into());
    }
    Ok(())
}

struct App {
    source: PathBuf,
    media: InputOptions,
    options: PlayerOptions,
    state: Option<State>,
    frames: Option<u64>,
    error: Option<Box<dyn Error>>,
}

impl ApplicationHandler for App {
    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        self.frames = self.state.take().map(|state| state.frames);
    }

    fn new_events(&mut self, _event_loop: &ActiveEventLoop, cause: StartCause) {
        if !matches!(cause, StartCause::ResumeTimeReached { .. }) {
            return;
        }
        let Some(state) = &mut self.state else {
            return;
        };
        let now = Instant::now();
        for view in std::iter::once(&mut state.main_view).chain(state.pip_view.as_mut()) {
            if view.next_repaint.is_some_and(|deadline| deadline <= now) {
                view.next_repaint = None;
                view.window.request_redraw();
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let deadline = self.state.as_ref().and_then(|state| {
            let main = state.main_view.next_repaint;
            let pip = state.pip_view.as_ref().and_then(|view| view.next_repaint);
            match (main, pip) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (Some(a), None) | (None, Some(a)) => Some(a),
                (None, None) => None,
            }
        });
        event_loop.set_control_flow(match deadline {
            Some(deadline) => ControlFlow::WaitUntil(deadline),
            None => ControlFlow::Wait,
        });
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.state.is_some() {
            return;
        }
        match start(&self.source, &self.media, self.options, event_loop) {
            Ok(mut state) => {
                state.refresh_title();
                state.main_view.window.request_redraw();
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
        window_id: WindowId,
        event: WindowEvent,
    ) {
        let Some(state) = self.state.as_mut() else {
            return;
        };
        let is_main = state.main_view.window.id() == window_id;
        let is_pip = state
            .pip_view
            .as_ref()
            .is_some_and(|view| view.window.id() == window_id);
        if !is_main && !is_pip {
            return;
        }
        let mut error = None;
        match &event {
            WindowEvent::CloseRequested => {
                if is_main {
                    event_loop.exit();
                } else {
                    state.close_pip();
                }
            }
            WindowEvent::Resized(size) => {
                state.resize(window_id, size.width, size.height);
                state.request_redraw(window_id);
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
            WindowEvent::RedrawRequested => match state.redraw(window_id) {
                Ok(()) => {
                    if state.take_pip_request()
                        && let Err(cause) = state.toggle_pip(event_loop)
                    {
                        error = Some(cause);
                    }
                }
                Err(cause) => error = Some(cause),
            },
            _ => {
                if let Some(repaint) = state.on_window_event(window_id, &event)
                    && repaint
                {
                    state.request_redraw(window_id);
                }
            }
        }
        if let Some(error) = error {
            self.error = Some(error);
            event_loop.exit();
        }
    }
}

struct WindowView {
    window: Arc<Window>,
    // The surface keeps the window handle alive, so it can outlive `window`.
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    egui_ctx: egui::Context,
    egui_state: egui_winit::State,
    renderer: egui_wgpu::Renderer,
    viewport_info: egui::ViewportInfo,
    next_repaint: Option<Instant>,
}

struct State {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    video: VideoPlayer,
    main_view: WindowView,
    pip_view: Option<WindowView>,
    pip_request: Arc<AtomicBool>,
    frames: u64,
    filename: String,
    audio_enabled: bool,
    title_second: u64,
    last_title: String,
}

/// `egui_winit::State::new` only uses the display handle to initialize the
/// smithay clipboard (a separate Wayland connection that also binds a pointer).
/// Additional windows should not create extra clipboard connections: they can
/// join after the pointer already entered another window of this client, and
/// the compositor does not send an initial enter to the new pointer, producing
/// "pointer event without an entered surface" warnings on every motion.
struct LocalClipboardDisplay;

impl HasDisplayHandle for LocalClipboardDisplay {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        Err(HandleError::Unavailable)
    }
}

fn create_window_view(
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    device: &wgpu::Device,
) -> Result<WindowView, Box<dyn Error>> {
    let egui_ctx = egui::Context::default();
    video_player::egui::install_cjk_font_provider(&egui_ctx);
    egui_ctx.set_visuals(egui::Visuals::dark());
    let egui_state = egui_winit::State::new(
        egui_ctx.clone(),
        egui::ViewportId::ROOT,
        &LocalClipboardDisplay,
        Some(window.scale_factor() as f32),
        window.theme(),
        None,
    );
    let mut viewport_info = egui::ViewportInfo::default();
    egui_winit::update_viewport_info(&mut viewport_info, &egui_ctx, window.as_ref(), true);
    let renderer =
        egui_wgpu::Renderer::new(device, config.format, egui_wgpu::RendererOptions::default());
    Ok(WindowView {
        window,
        surface,
        config,
        egui_ctx,
        egui_state,
        renderer,
        viewport_info,
        next_repaint: None,
    })
}

fn start(
    source: &Path,
    media: &InputOptions,
    options: PlayerOptions,
    event_loop: &ActiveEventLoop,
) -> Result<State, Box<dyn Error>> {
    let window = Arc::new(
        event_loop.create_window(
            Window::default_attributes()
                .with_title("video-player — egui")
                .with_inner_size(LogicalSize::new(1100.0, 660.0)),
        )?,
    );
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = backend::playback_backends(options);
    let instance = wgpu::Instance::new(descriptor);
    let surface = instance.create_surface(window.clone())?;
    let adapters = block_on(backend::surface_adapters(&instance, &surface, options))?;
    let input = MediaInput::open_with_options(source, media)?;
    info!(video = ?input.video(), "Probed video stream");
    let (adapter, player, device, queue) = if options.auto_decode.is_some() {
        let adapter = backend::preferred_display_adapter(&adapters)
            .cloned()
            .ok_or("the GPU cannot present to this window")?;
        let descriptor = wgpu::DeviceDescriptor::default();
        let (device, queue) = block_on(backend::request_render_device(
            &adapter,
            &descriptor,
            options,
        ))?;
        let player =
            Player::open_input_auto(input, &device, &queue, Some(&adapter), &adapters, options)?;
        info!(
            backend = player.decode_backend_name(),
            "Automatic decoder selected"
        );
        (adapter, player, device, queue)
    } else {
        let mut selection_hooks = LogSelection;
        let opened = block_on(backend::select_player_with_hooks(
            input,
            &adapters,
            &wgpu::DeviceDescriptor::default(),
            options,
            &mut selection_hooks,
        ))?;
        let adapter = opened.adapter().clone();
        let player = opened.into_player();
        let device = player.device().clone();
        let queue = player.queue().clone();
        (adapter, player, device, queue)
    };
    let size = window.inner_size();
    let config = surface
        .get_default_config(&adapter, size.width.max(1), size.height.max(1))
        .ok_or("the GPU cannot present to this window")?;
    surface.configure(&device, &config);
    let main_view = create_window_view(window, surface, config, &device)?;

    let pip_request = Arc::new(AtomicBool::new(false));
    let pip_flag = pip_request.clone();
    let video = VideoPlayer::builder()
        .player(player)
        .retry_source(
            PlayerRequest::new(source)
                .media(media.clone())
                .options(options),
        )
        .initial_state(InitialState::playing())
        .controls(
            Controls::default()
                .with_status(true)
                .with_fullscreen(true)
                .with_picture_in_picture(true)
                .with_stats(true),
        )
        .theme(PlayerTheme::Dark)
        .strings(Strings::chinese())
        .extra_controls_with_state(|ui, state, player| {
            ui.label(format!("{:.0} fps", state.fps));
            if ui.button("+10s").clicked() {
                let target = player.position().saturating_add(Duration::from_secs(10));
                let _ = player.seek(target);
            }
        })
        .on_action(move |_ctx, action| match action {
            PlayerAction::TogglePictureInPicture => {
                pip_flag.store(true, Ordering::Relaxed);
                true
            }
            _ => false,
        })
        .stats_provider(|state, _info, _video| vec![format!("hook fps {:.1}", state.fps)])
        .on_event(|event| match event {
            PlaybackEvent::Finished => info!("hook event: playback finished"),
            PlaybackEvent::Failed(error) => info!(?error, "hook event: playback failed"),
            PlaybackEvent::RetryRequested => info!("hook event: retry requested"),
            PlaybackEvent::SourceRefreshFailed(error) => {
                info!(?error, "hook event: source refresh failed");
            }
            _ => {}
        })
        .error_ui(|ui, error, ctx| {
            ui.label(egui::RichText::new("播放出错").size(18.0));
            ui.label(error.to_string());
            let _ = ctx.retry_button(ui);
            true
        })
        .build()?;

    let filename = if source.to_str().is_some_and(|text| text.contains("://")) {
        "Network video".into()
    } else {
        source
            .file_name()
            .unwrap_or(source.as_os_str())
            .to_string_lossy()
            .into_owned()
    };

    Ok(State {
        instance,
        adapter,
        device,
        queue,
        video,
        main_view,
        pip_view: None,
        pip_request,
        frames: 0,
        filename,
        audio_enabled: options.audio,
        title_second: 0,
        last_title: String::new(),
    })
}

impl State {
    fn view_mut(&mut self, window_id: WindowId) -> Option<&mut WindowView> {
        if self.main_view.window.id() == window_id {
            return Some(&mut self.main_view);
        }
        self.pip_view
            .as_mut()
            .filter(|view| view.window.id() == window_id)
    }

    fn request_redraw(&self, window_id: WindowId) {
        if self.main_view.window.id() == window_id {
            self.main_view.window.request_redraw();
        } else if let Some(view) = &self.pip_view
            && view.window.id() == window_id
        {
            view.window.request_redraw();
        }
    }

    fn on_window_event(&mut self, window_id: WindowId, event: &WindowEvent) -> Option<bool> {
        let view = self.view_mut(window_id)?;
        Some(view.egui_state.on_window_event(&view.window, event).repaint)
    }

    fn resize(&mut self, window_id: WindowId, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        let device = self.device.clone();
        if let Some(view) = self.view_mut(window_id) {
            view.config.width = width;
            view.config.height = height;
            view.surface.configure(&device, &view.config);
        }
    }

    fn take_pip_request(&mut self) -> bool {
        self.pip_request.swap(false, Ordering::Relaxed)
    }

    fn close_pip(&mut self) {
        if let Some(mut pip) = self.pip_view.take() {
            self.video
                .move_to_renderer(&mut pip.renderer, &mut self.main_view.renderer);
            drop(pip);
            self.main_view.window.request_redraw();
        }
    }

    fn toggle_pip(&mut self, event_loop: &ActiveEventLoop) -> Result<(), Box<dyn Error>> {
        if self.pip_view.is_some() {
            self.close_pip();
            return Ok(());
        }
        let width = 480.0_f64;
        let height = 270.0_f64;
        let mut attributes = Window::default_attributes()
            .with_title("video-player — PiP")
            .with_inner_size(LogicalSize::new(width, height))
            .with_decorations(false)
            .with_window_level(WindowLevel::AlwaysOnTop);
        if let Some(monitor) = self.main_view.window.current_monitor() {
            let scale = self.main_view.window.scale_factor();
            let width_px = (width * scale).round() as i32;
            let height_px = (height * scale).round() as i32;
            let margin = (24.0 * scale).round() as i32;
            let monitor_position = monitor.position();
            let monitor_size = monitor.size();
            let x = (monitor_position.x + monitor_size.width as i32 - width_px - margin)
                .max(monitor_position.x);
            let y = (monitor_position.y + monitor_size.height as i32 - height_px - margin)
                .max(monitor_position.y);
            attributes = attributes.with_position(PhysicalPosition::new(x, y));
        }
        let window = Arc::new(event_loop.create_window(attributes)?);
        let surface = self.instance.create_surface(window.clone())?;
        let size = window.inner_size();
        let config = surface
            .get_default_config(&self.adapter, size.width.max(1), size.height.max(1))
            .ok_or("the GPU cannot present to the picture-in-picture window")?;
        surface.configure(&self.device, &config);
        let mut pip = create_window_view(window, surface, config, &self.device)?;
        self.video
            .move_to_renderer(&mut self.main_view.renderer, &mut pip.renderer);
        self.pip_view = Some(pip);
        if niri::is_niri() {
            niri::compact_async(true, width, height, Some("PiP"));
        }
        self.main_view.window.request_redraw();
        if let Some(pip) = &self.pip_view {
            pip.window.request_redraw();
        }
        Ok(())
    }

    fn refresh_title(&mut self) {
        let Some(state) = self.video.state() else {
            return;
        };
        let status = status_text(state.status, self.video.strings());
        let total = state.duration.map_or_else(|| "--:--".into(), format_time);
        let volume = if !self.audio_enabled {
            "Muted".to_owned()
        } else if state.muted {
            "Vol 0%".to_owned()
        } else {
            format!("Vol {:.0}%", state.volume * 100.0)
        };
        let position = state
            .duration
            .map_or(state.position, |end| state.position.min(end));
        let title = format!(
            "{} — {status} · {} / {total} · {volume} · {}×",
            self.filename,
            format_time(position),
            state.speed
        );
        self.title_second = position.as_secs();
        if title != self.last_title {
            self.main_view.window.set_title(&title);
            self.last_title = title;
        }
    }

    fn redraw(&mut self, window_id: WindowId) -> Result<(), Box<dyn Error>> {
        let device = self.device.clone();
        let queue = self.queue.clone();
        let is_main = self.main_view.window.id() == window_id;
        if is_main {
            if self.pip_view.is_some() {
                let flag = self.pip_request.clone();
                render_window(&mut self.main_view, &device, &queue, |ui, _renderer| {
                    ui.centered_and_justified(|ui| {
                        ui.vertical_centered(|ui| {
                            ui.label(egui::RichText::new("视频正在画中画小窗播放").size(20.0));
                            if ui.button("返回主窗口").clicked() {
                                flag.store(true, Ordering::Relaxed);
                            }
                        });
                    });
                    Ok(())
                })?;
            } else {
                let video = &mut self.video;
                render_window(&mut self.main_view, &device, &queue, |ui, renderer| {
                    video.ui(ui, renderer).map(|_| ())
                })?;
            }
        } else if let Some(pip) = self.pip_view.as_mut() {
            let video = &mut self.video;
            render_window(pip, &device, &queue, |ui, renderer| {
                video.ui(ui, renderer).map(|_| ())
            })?;
        }

        if let Some(info) = self.video.info()
            && info.delivered_video_frames != self.frames
        {
            self.frames = info.delivered_video_frames;
            if (self.frames == 1 || self.frames.is_multiple_of(60))
                && let Some(frame) = info.last_decoded_frame
            {
                info!(
                    "{:?} {}×{} {:?}",
                    frame.position, frame.width, frame.height, frame.path
                );
            }
        }
        self.refresh_title();
        Ok(())
    }
}

fn render_window(
    view: &mut WindowView,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    draw: impl FnOnce(&mut egui::Ui, &mut egui_wgpu::Renderer) -> Result<(), PlayerError>,
) -> Result<(), Box<dyn Error>> {
    let WindowView {
        window,
        surface,
        config,
        egui_ctx,
        egui_state,
        renderer,
        viewport_info,
        next_repaint,
    } = view;
    *next_repaint = None;
    egui_winit::update_viewport_info(viewport_info, egui_ctx, window.as_ref(), false);
    let mut raw_input = egui_state.take_egui_input(window.as_ref());
    raw_input
        .viewports
        .insert(egui::ViewportId::ROOT, viewport_info.clone());
    let ctx = egui_ctx.clone();
    let mut result = Ok(());
    let mut draw = Some(draw);
    let mut output = ctx.run_ui(raw_input, |ui| {
        if let Some(draw) = draw.take() {
            result = draw(ui, renderer);
        }
    });
    result?;
    let mut actions_requested = Vec::new();
    if let Some(viewport_output) = output.viewport_output.get_mut(&egui::ViewportId::ROOT) {
        let commands = std::mem::take(&mut viewport_output.commands);
        egui_winit::process_viewport_commands(
            &ctx,
            viewport_info,
            commands,
            window.as_ref(),
            &mut actions_requested,
        );
    }
    for action in actions_requested {
        #[cfg(feature = "tracing")]
        tracing::warn!(
            ?action,
            "egui viewport action is not handled by the player runner"
        );
    }
    egui_state.handle_platform_output(window.as_ref(), output.platform_output);

    for (id, deltas) in output.textures_delta.set.drain() {
        for delta in deltas {
            renderer.update_texture(device, queue, id, &delta);
        }
    }
    let paint_jobs = ctx.tessellate(output.shapes, output.pixels_per_point);
    let screen = egui_wgpu::ScreenDescriptor {
        size_in_pixels: [config.width, config.height],
        pixels_per_point: output.pixels_per_point,
    };

    let texture = match surface.get_current_texture() {
        wgpu::CurrentSurfaceTexture::Success(texture)
        | wgpu::CurrentSurfaceTexture::Suboptimal(texture) => texture,
        wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
            surface.configure(device, config);
            window.request_redraw();
            return Ok(());
        }
        _ => return Ok(()),
    };
    let texture_view = texture
        .texture
        .create_view(&wgpu::TextureViewDescriptor::default());
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("egui"),
    });
    let user_commands = renderer.update_buffers(device, queue, &mut encoder, &paint_jobs, &screen);
    {
        let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("egui"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &texture_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        renderer.render(&mut pass.forget_lifetime(), &paint_jobs, &screen);
    }
    queue.submit(user_commands);
    queue.submit([encoder.finish()]);
    queue.present(texture);

    for id in output.textures_delta.free.drain() {
        renderer.free_texture(&id);
    }

    if let Some(viewport) = output.viewport_output.get(&egui::ViewportId::ROOT) {
        if viewport.repaint_delay.is_zero() {
            window.request_redraw();
        } else if viewport.repaint_delay != Duration::MAX {
            *next_repaint = Instant::now().checked_add(viewport.repaint_delay);
        }
    }
    Ok(())
}

fn status_text(status: PlaybackStatusKind, strings: &Strings) -> &str {
    match status {
        PlaybackStatusKind::Paused => &strings.status_paused,
        PlaybackStatusKind::Buffering => &strings.status_buffering,
        PlaybackStatusKind::Playing => &strings.status_playing,
        PlaybackStatusKind::Seeking => &strings.status_seeking,
        PlaybackStatusKind::Finished => &strings.status_finished,
        PlaybackStatusKind::Failed => &strings.status_failed,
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
