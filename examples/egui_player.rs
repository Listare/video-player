//! egui-driven player. The UI is built with egui widgets and the video is
//! displayed by the library's `video_player::egui::VideoWidget`.
//!
//! ```sh
//! cargo run --features "egui tracing" --example egui_player -- video.mp4
//! ```

mod support;

use backend::{
    Error as PlayerError, HardwareAcceleration, HardwareBackend, InputOptions, MediaInput, Player,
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
    sync::Arc,
    task::{Context, Poll, Wake, Waker},
    thread,
    time::{Duration, Instant},
};
use tracing::{info, warn};
use video_player::egui::VideoWidget;
use video_player::wgpu30 as backend;
use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::{ElementState, KeyEvent, StartCause, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    keyboard::{Key, ModifiersState, NamedKey},
    window::{Window, WindowId},
};

const SPEEDS: [f32; 9] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0, 4.0];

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
        // egui's Wayland clipboard borrows winit's display connection.
        // Join its worker before winit tears down the event loop.
        self.frames = self.state.take().map(|state| state.frames);
    }

    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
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
        if state.needs_tick()
            && let Err(error) = state.tick()
        {
            self.error = Some(error);
            event_loop.exit();
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        let deadline = self.state.as_ref().and_then(|state| {
            let tick = state.needs_tick().then_some(now + Duration::from_millis(4));
            [tick, state.next_repaint].into_iter().flatten().min()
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
            WindowEvent::ModifiersChanged(modifiers) => {
                state.modifiers = modifiers.state();
                let response = state.egui_state.on_window_event(&state.window, &event);
                if response.repaint {
                    state.window.request_redraw();
                }
            }
            WindowEvent::KeyboardInput {
                event:
                    KeyEvent {
                        logical_key,
                        state: ElementState::Pressed,
                        repeat,
                        ..
                    },
                ..
            } => {
                if *logical_key == Key::Named(NamedKey::Escape) {
                    event_loop.exit();
                } else if is_shortcut(logical_key) {
                    // Keep playback shortcuts from also activating focused egui widgets.
                    if let Err(error) = state.control(logical_key.clone(), *repeat) {
                        warn!("Playback control failed: {error}");
                    }
                    state.window.request_redraw();
                } else {
                    let response = state.egui_state.on_window_event(&state.window, &event);
                    if response.repaint {
                        state.window.request_redraw();
                    }
                }
            }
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

fn is_shortcut(key: &Key) -> bool {
    matches!(
        key.as_ref(),
        Key::Named(NamedKey::Space)
            | Key::Named(NamedKey::ArrowLeft)
            | Key::Named(NamedKey::ArrowRight)
            | Key::Named(NamedKey::ArrowUp)
            | Key::Named(NamedKey::ArrowDown)
            | Key::Named(NamedKey::Home)
            | Key::Character("[")
            | Key::Character("]")
            | Key::Character("0")
    )
}

struct State {
    egui_state: egui_winit::State,
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    player: Player,
    video: VideoWidget,
    egui_ctx: egui::Context,
    renderer: egui_wgpu::Renderer,
    modifiers: ModifiersState,
    title_second: u64,
    filename: String,
    audio_enabled: bool,
    done: bool,
    frames: u64,
    next_repaint: Option<Instant>,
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
    descriptor.backends = support::backends(options);
    let backends = descriptor.backends;
    let instance = wgpu::Instance::new(descriptor);
    let surface = instance.create_surface(window.clone())?;
    let adapters = block_on(support::surface_adapters(
        &instance, &surface, backends, options,
    ))?;
    let input = MediaInput::open_with_options(source, media)?;
    info!(video = ?input.video(), "Probed video stream");
    let (mut player, adapter) = block_on(support::select_player(
        input,
        &adapters,
        &wgpu::DeviceDescriptor::default(),
        options,
    ))?;
    let size = window.inner_size();
    let config = surface
        .get_default_config(adapter, size.width.max(1), size.height.max(1))
        .ok_or("the GPU cannot present to this window")?;
    surface.configure(player.device(), &config);

    let egui_ctx = egui::Context::default();
    egui_ctx.set_visuals(egui::Visuals::dark());
    let egui_state = egui_winit::State::new(
        egui_ctx.clone(),
        egui::ViewportId::ROOT,
        window.as_ref(),
        Some(window.scale_factor() as f32),
        window.theme(),
        None,
    );
    let renderer = egui_wgpu::Renderer::new(
        player.device(),
        config.format,
        egui_wgpu::RendererOptions::default(),
    );

    player.play();
    Ok(State {
        window,
        surface,
        config,
        player,
        video: VideoWidget::default(),
        egui_ctx,
        egui_state,
        renderer,
        modifiers: ModifiersState::empty(),
        title_second: 0,
        filename: if source.to_str().is_some_and(|text| text.contains("://")) {
            "Network video".into()
        } else {
            source
                .file_name()
                .unwrap_or(source.as_os_str())
                .to_string_lossy()
                .into_owned()
        },
        audio_enabled: options.audio,
        done: false,
        frames: 0,
        next_repaint: None,
    })
}

impl State {
    fn needs_tick(&self) -> bool {
        self.player.is_seeking() || (self.player.is_playing() && !self.done)
    }

    fn tick(&mut self) -> Result<(), Box<dyn Error>> {
        let was_seeking = self.player.is_seeking();
        self.video.update(&mut self.player, &mut self.renderer)?;
        if self.player.is_finished() {
            self.done = true;
            self.player.pause();
        }
        let info = self.player.playback_info();
        if info.delivered_video_frames != self.frames {
            self.frames = info.delivered_video_frames;
            if (self.frames == 1 || self.frames.is_multiple_of(60))
                && let Some(frame) = info.last_decoded_frame
            {
                info!(
                    "{:?} {}×{} {:?}",
                    frame.position, frame.width, frame.height, frame.path
                );
            }
            self.window.request_redraw();
        }
        let position = info
            .duration
            .map_or(info.position, |end| info.position.min(end));
        if self.done
            || was_seeking != self.player.is_seeking()
            || position.as_secs() != self.title_second
        {
            self.refresh_title();
            // Keep the egui status text in sync with the title.
            self.window.request_redraw();
        }
        Ok(())
    }

    fn control(&mut self, key: Key, repeat: bool) -> Result<(), PlayerError> {
        let step = Duration::from_secs(if self.modifiers.shift_key() { 30 } else { 5 });
        match key.as_ref() {
            Key::Named(NamedKey::Space) if !repeat => self.toggle_play()?,
            Key::Named(NamedKey::ArrowLeft) => {
                self.seek(self.player.position().saturating_sub(step))?
            }
            Key::Named(NamedKey::ArrowRight) => {
                self.seek(self.player.position().saturating_add(step))?
            }
            Key::Named(NamedKey::Home) => self.seek(Duration::ZERO)?,
            Key::Named(NamedKey::ArrowUp) => {
                self.player
                    .set_volume((self.player.volume() + 0.05).min(1.0))?;
            }
            Key::Named(NamedKey::ArrowDown) => {
                self.player
                    .set_volume((self.player.volume() - 0.05).max(0.0))?;
            }
            Key::Character("[") => self.change_speed(false)?,
            Key::Character("]") => self.change_speed(true)?,
            Key::Character("0") => self.player.set_speed(1.0)?,
            _ => return Ok(()),
        }
        self.refresh_title();
        Ok(())
    }

    fn toggle_play(&mut self) -> Result<(), PlayerError> {
        if self.done {
            self.seek(Duration::ZERO)?;
            self.player.play();
        } else if self.player.is_playing() {
            self.player.pause();
        } else {
            self.player.play();
        }
        self.refresh_title();
        Ok(())
    }

    fn seek(&mut self, position: Duration) -> Result<(), PlayerError> {
        self.player.seek(position)?;
        self.done = false;
        self.refresh_title();
        Ok(())
    }

    fn change_speed(&mut self, faster: bool) -> Result<(), PlayerError> {
        let speed = self.player.speed();
        let next = if faster {
            SPEEDS.into_iter().find(|&rate| rate > speed)
        } else {
            SPEEDS.into_iter().rev().find(|&rate| rate < speed)
        };
        if let Some(next) = next {
            self.player.set_speed(next)?;
        }
        Ok(())
    }

    fn refresh_title(&mut self) {
        let duration = self.player.duration();
        let position = self.player.position();
        let position = duration.map_or(position, |end| position.min(end));
        self.title_second = position.as_secs();
        let elapsed = format_time(position);
        let total = duration.map(|end| format!(" / {}", format_time(end)));
        let status = if self.done {
            "Ended"
        } else if self.player.is_seeking() {
            "Seeking"
        } else if self.player.is_playing() {
            "Playing"
        } else {
            "Paused"
        };
        let volume = if self.audio_enabled {
            format!("Vol {:.0}%", self.player.volume() * 100.0)
        } else {
            "Muted".into()
        };
        self.window.set_title(&format!(
            "{} — {status} · {elapsed}{} · {volume} · {}×",
            self.filename,
            total.unwrap_or_default(),
            self.player.speed()
        ));
    }

    fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(self.player.device(), &self.config);
    }

    fn redraw(&mut self) -> Result<(), Box<dyn Error>> {
        self.next_repaint = None;
        let raw_input = self.egui_state.take_egui_input(&self.window);
        let ctx = self.egui_ctx.clone();
        let mut output = ctx.run_ui(raw_input, |ui| self.ui(ui));

        self.egui_state
            .handle_platform_output(&self.window, output.platform_output);

        for (id, deltas) in output.textures_delta.set.drain() {
            for delta in deltas {
                self.renderer
                    .update_texture(self.player.device(), self.player.queue(), id, &delta);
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
                self.surface.configure(self.player.device(), &self.config);
                self.window.request_redraw();
                return Ok(());
            }
            // Timeout, occlusion, and validation failures just skip this frame.
            _ => return Ok(()),
        };
        let view = texture
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder =
            self.player
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("egui"),
                });
        let user_commands = self.renderer.update_buffers(
            self.player.device(),
            self.player.queue(),
            &mut encoder,
            &paint_jobs,
            &screen,
        );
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
        self.player.queue().submit(user_commands);
        self.player.queue().submit([encoder.finish()]);
        self.player.queue().present(texture);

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

    fn ui(&mut self, root: &mut egui::Ui) {
        egui::Panel::top("controls").show(root, |ui| {
            ui.horizontal_wrapped(|ui| {
                let play = if self.done {
                    "⟲ Restart"
                } else if self.player.is_playing() {
                    "⏸ Pause"
                } else {
                    "▶ Play"
                };
                if ui.button(play).on_hover_text("Space").clicked()
                    && let Err(error) = self.toggle_play()
                {
                    warn!("Playback control failed: {error}");
                }
                if ui.button("⏮").on_hover_text("Home").clicked()
                    && let Err(error) = self.seek(Duration::ZERO)
                {
                    warn!("Seek failed: {error}");
                }

                self.seek_slider(ui);
                self.volume_slider(ui);
                self.speed_picker(ui);

                let status = if self.done {
                    "Ended"
                } else if self.player.is_seeking() {
                    "Seeking"
                } else if self.player.is_playing() {
                    "Playing"
                } else {
                    "Paused"
                };
                ui.label(format!("{} · {}×", status, self.player.speed()));
            });
        });

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(root, |ui| {
                let size = ui.available_size();
                self.video.show(ui, size);
            });
    }

    fn seek_slider(&mut self, ui: &mut egui::Ui) {
        let Some(duration) = self.player.duration() else {
            ui.label(format_time(self.player.position()));
            return;
        };
        if duration.is_zero() {
            return;
        }
        let end = duration.as_secs_f64();
        let mut seconds = self.player.position().min(duration).as_secs_f64();
        let response = ui.add_sized(
            [ui.available_width().clamp(120.0, 320.0), 18.0],
            egui::Slider::new(&mut seconds, 0.0..=end).show_value(false),
        );
        let released = response.drag_stopped();
        if ((response.changed() && !response.dragged()) || released)
            && let Err(error) = self.seek(Duration::from_secs_f64(seconds))
        {
            warn!("Seek failed: {error}");
        }
        ui.label(format!(
            "{} / {}",
            format_time(Duration::from_secs_f64(seconds)),
            format_time(duration)
        ));
    }

    fn volume_slider(&mut self, ui: &mut egui::Ui) {
        let mut percent = self.player.volume() * 100.0;
        let response = ui.add_enabled(
            self.audio_enabled,
            egui::Slider::new(&mut percent, 0.0..=100.0)
                .suffix("%")
                .text("Vol"),
        );
        if response.changed() {
            match self.player.set_volume(percent / 100.0) {
                Ok(()) => self.refresh_title(),
                Err(error) => warn!("Volume change failed: {error}"),
            }
        }
    }

    fn speed_picker(&mut self, ui: &mut egui::Ui) {
        let speed = self.player.speed();
        egui::ComboBox::from_id_salt("speed")
            .selected_text(format!("{speed}×"))
            .show_ui(ui, |ui| {
                for value in SPEEDS {
                    if ui
                        .selectable_label((speed - value).abs() < f32::EPSILON, format!("{value}×"))
                        .clicked()
                    {
                        match self.player.set_speed(value) {
                            Ok(()) => self.refresh_title(),
                            Err(error) => warn!("Speed change failed: {error}"),
                        }
                    }
                }
            });
    }
}

fn format_time(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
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
