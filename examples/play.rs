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
use tracing::{error, info, warn};
use video_player::{
    DecodeMethod, HardwareAcceleration, HardwareBackend, InputOptions, MediaInput, Player,
    PlayerOptions, VideoFrame, wgpu,
};
use video_player::{VideoPassLayout, VideoRect, VideoRenderer};
use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::{ElementState, KeyEvent, StartCause, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    keyboard::{Key, ModifiersState, NamedKey},
    window::{Window, WindowId},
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
        error: None,
    };
    event_loop.run_app(&mut app)?;
    let Some(state) = app.state else {
        return match app.error {
            Some(error) => Err(error),
            None => Err("no window was created".into()),
        };
    };
    let frames = state.frames;
    drop(state);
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
    error: Option<Box<dyn Error>>,
}

impl ApplicationHandler for App {
    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
        if matches!(cause, StartCause::ResumeTimeReached { .. })
            && let Some(state) = &mut self.state
            && state.needs_tick()
            && let Err(error) = state.pump()
        {
            self.error = Some(error);
            event_loop.exit();
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let control_flow = if self.state.as_ref().is_some_and(State::needs_tick) {
            let now = Instant::now();
            match event_loop.control_flow() {
                ControlFlow::WaitUntil(deadline) if deadline > now => {
                    ControlFlow::WaitUntil(deadline)
                }
                _ => ControlFlow::WaitUntil(now + Duration::from_millis(4)),
            }
        } else {
            ControlFlow::Wait
        };
        event_loop.set_control_flow(control_flow);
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
        let mut error = None;
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                state.resize(size.width, size.height);
                state.window.request_redraw();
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
                if logical_key == Key::Named(NamedKey::Escape) {
                    event_loop.exit();
                } else if let Err(error) = state.control(logical_key, repeat) {
                    error!("Playback control failed: {error}");
                }
            }
            WindowEvent::ModifiersChanged(modifiers) => state.modifiers = modifiers.state(),
            WindowEvent::RedrawRequested => match state.present() {
                Ok(()) => {}
                Err(cause) => {
                    error = Some(cause);
                    event_loop.exit();
                }
            },
            _ => {}
        }
        if let Some(error) = error {
            self.error = Some(error);
        }
    }
}

struct State {
    window: Arc<Window>,
    // The surface keeps the window handle alive, so it can outlive `window`.
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    player: Player,
    renderer: VideoRenderer,
    // Holding the frame keeps its texture out of the player's pool, so the
    // decoded-ahead frames cannot overwrite what is currently on screen.
    frame: Option<VideoFrame>,
    frame_size: (u32, u32),
    modifiers: ModifiersState,
    title_second: u64,
    filename: String,
    audio_enabled: bool,
    done: bool,
    frames: u64,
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

fn select_player<'a>(
    mut input: MediaInput,
    adapters: &'a [wgpu::Adapter],
    options: PlayerOptions,
) -> Result<(Player, &'a wgpu::Adapter), video_player::Error> {
    let descriptor = wgpu::DeviceDescriptor::default();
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
    // Across all adapters, try zero-copy before allowing readback. A stable
    // sort preserves the adapter preference within each group.
    candidates.sort_by_key(|(_, method)| match method {
        DecodeMethod::VulkanVideo => 0,
        method => match method.apply(options).hardware {
            HardwareAcceleration::Required => 1,
            HardwareAcceleration::Disabled => 3,
            _ => 2,
        },
    });

    let mut last_error = video_player::Error::Hardware("no decoder matches the requested options");
    for (adapter, method) in candidates {
        let name = adapter.get_info().name;
        info!(adapter = %name, ?method, "Trying decoder");
        // Initialization, playback and queue submissions run on the render thread.
        match block_on(unsafe { input.prepare(method, adapter, &descriptor, options) }) {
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

fn start(
    source: &Path,
    media: &InputOptions,
    options: PlayerOptions,
    event_loop: &ActiveEventLoop,
) -> Result<State, Box<dyn Error>> {
    let window = Arc::new(
        event_loop.create_window(
            Window::default_attributes()
                .with_title("video-player")
                .with_inner_size(LogicalSize::new(960.0, 540.0)),
        )?,
    );
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = match (cfg!(windows), options.hardware_backend) {
        (true, HardwareBackend::D3d12) => wgpu::Backends::DX12,
        (true, HardwareBackend::Auto) => wgpu::Backends::VULKAN | wgpu::Backends::DX12,
        _ => wgpu::Backends::VULKAN,
    };
    let backends = descriptor.backends;
    let instance = wgpu::Instance::new(descriptor);
    let surface = instance.create_surface(window.clone())?;
    let adapters = if options.hardware_backend == HardwareBackend::Auto
        && options.hardware != HardwareAcceleration::Disabled
    {
        let mut adapters = block_on(instance.enumerate_adapters(backends));
        adapters.retain(|adapter| adapter.is_surface_supported(&surface));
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
        adapters
    } else {
        vec![block_on(instance.request_adapter(
            &wgpu::RequestAdapterOptions {
                power_preference: if cfg!(target_os = "linux")
                    && options.hardware_backend == HardwareBackend::Vaapi
                {
                    wgpu::PowerPreference::LowPower
                } else {
                    wgpu::PowerPreference::HighPerformance
                },
                compatible_surface: Some(&surface),
                ..Default::default()
            },
        ))?]
    };
    let input = MediaInput::open_with_options(source, media)?;
    info!(video = ?input.video(), "Probed video stream");
    let (mut player, adapter) = select_player(input, &adapters, options)?;
    let size = window.inner_size();
    let config = surface
        .get_default_config(adapter, size.width.max(1), size.height.max(1))
        .ok_or("the GPU cannot present to this window")?;
    surface.configure(player.device(), &config);
    let renderer = VideoRenderer::new(
        player.device(),
        &VideoPassLayout {
            color_formats: &[Some(config.format)],
            color_attachment: 0,
            depth_stencil_format: None,
            sample_count: 1,
            multiview_mask: None,
        },
    )?;
    player.play();
    Ok(State {
        window,
        surface,
        config,
        player,
        renderer,
        frame: None,
        frame_size: (1, 1),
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
    })
}

impl State {
    fn needs_tick(&self) -> bool {
        self.player.is_seeking() || (self.player.is_playing() && !self.done)
    }

    fn control(&mut self, key: Key, repeat: bool) -> Result<(), video_player::Error> {
        let step = Duration::from_secs(if self.modifiers.shift_key() { 30 } else { 5 });
        match key.as_ref() {
            Key::Named(NamedKey::Space) if !repeat => {
                if self.done {
                    self.seek(Duration::ZERO)?;
                    self.player.play();
                } else if self.player.is_playing() {
                    self.player.pause();
                } else {
                    self.player.play();
                }
            }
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

    fn seek(&mut self, position: Duration) -> Result<(), video_player::Error> {
        self.player.seek(position)?;
        self.done = false;
        Ok(())
    }

    fn change_speed(&mut self, faster: bool) -> Result<(), video_player::Error> {
        const SPEEDS: [f32; 9] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0, 4.0];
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
        let time = |elapsed: Duration| {
            let seconds = elapsed.as_secs();
            format!(
                "{:02}:{:02}:{:02}",
                seconds / 3600,
                seconds / 60 % 60,
                seconds % 60
            )
        };
        let mut elapsed = time(position);
        if let Some(duration) = duration {
            elapsed.push_str(&format!(" / {}", time(duration)));
        }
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
            "{} — {status} · {elapsed} · {volume} · {}×",
            self.filename,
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

    fn pump(&mut self) -> Result<(), Box<dyn Error>> {
        let was_seeking = self.player.is_seeking();
        if let Some(frame) = self.player.update()? {
            let size = (frame.texture.width(), frame.texture.height());
            self.frame_size = size;
            // Replacing the frame returns the previous texture to the pool.
            self.frame = Some(frame);
            self.frames += 1;
            let frame = self.frame.as_ref().expect("a frame was just stored");
            if self.frames == 1 || self.frames.is_multiple_of(60) {
                info!(
                    "{:?} {}×{} {:?}",
                    frame.position, self.frame_size.0, self.frame_size.1, frame.path
                );
            }
            self.window.request_redraw();
        }
        if self.player.is_finished() {
            self.done = true;
            self.player.pause();
        }
        let position = self.player.position();
        let position = self
            .player
            .duration()
            .map_or(position, |end| position.min(end));
        if self.done
            || was_seeking != self.player.is_seeking()
            || position.as_secs() != self.title_second
        {
            self.refresh_title();
        }
        Ok(())
    }

    fn present(&mut self) -> Result<(), Box<dyn Error>> {
        let texture = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(texture)
            | wgpu::CurrentSurfaceTexture::Suboptimal(texture) => texture,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(self.player.device(), &self.config);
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
                    label: Some("present"),
                });
        let viewport = VideoRect::new(
            0.0,
            0.0,
            texture.texture.width() as f32,
            texture.texture.height() as f32,
        );
        let draw = self
            .frame
            .as_ref()
            .map(|frame| {
                let rectangle = viewport.fit(frame.texture.width(), frame.texture.height());
                self.renderer.prepare(frame, rectangle, viewport)
            })
            .transpose()?;
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("present"),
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
            if let Some(draw) = &draw {
                draw.draw_last(&mut pass);
            }
        }
        self.player.queue().submit([encoder.finish()]);
        self.player.queue().present(texture);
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
