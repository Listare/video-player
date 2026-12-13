use std::{
    ffi::{CStr, CString, c_char, c_void},
    path::Path,
    ptr::{self, NonNull},
    sync::OnceLock,
    time::Duration,
};

use crate::{
    Decoder, Error, HardwareAcceleration, HardwareBackend, Player, PlayerOptions, VideoFrame, ffi,
    ffmpeg, ffmpeg_log, media_source,
};

/// Metadata for the video stream selected by FFmpeg during probing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VideoStreamInfo {
    /// FFmpeg's codec name, such as `h264`, `hevc`, or `av1`.
    pub codec: String,
    pub profile: Option<String>,
    pub dimensions: Option<(u32, u32)>,
}

/// A playback policy for one decoder backend.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum DecodeMethod {
    Software,
    VulkanVideo,
    /// If readback is allowed, the player still prefers direct texture import.
    Vaapi {
        allow_readback: bool,
    },
    /// If readback is allowed, the player still prefers direct texture import.
    D3d12 {
        allow_readback: bool,
    },
}

impl DecodeMethod {
    /// Apply the selected decoder and readback policy to the playback options.
    pub fn apply(self, mut options: PlayerOptions) -> PlayerOptions {
        let hardware_policy = |allow_readback| {
            if allow_readback {
                HardwareAcceleration::RequireHardware
            } else {
                HardwareAcceleration::Required
            }
        };
        (options.hardware, options.hardware_backend) = match self {
            Self::Software => (HardwareAcceleration::Disabled, HardwareBackend::Auto),
            Self::VulkanVideo => (HardwareAcceleration::Required, HardwareBackend::Vulkan),
            Self::Vaapi { allow_readback } => {
                (hardware_policy(allow_readback), HardwareBackend::Vaapi)
            }
            Self::D3d12 { allow_readback } => {
                (hardware_policy(allow_readback), HardwareBackend::D3d12)
            }
        };
        options
    }
}

/// Request headers for HTTP-based FFmpeg inputs, including HLS.
#[derive(Clone, Default)]
pub struct HttpOptions {
    pub referer: Option<String>,
    pub user_agent: Option<String>,
    /// Extra field name and value pairs, in request order. An explicit
    /// Referer or User-Agent field takes precedence over its dedicated option.
    pub headers: Vec<(String, String)>,
}

impl HttpOptions {
    fn ffmpeg_headers(&self) -> Result<Option<CString>, Error> {
        let mut lines = String::new();
        for (name, value) in &self.headers {
            append_header(&mut lines, name, value)?;
        }
        for (name, value) in [("Referer", &self.referer), ("User-Agent", &self.user_agent)] {
            if let Some(value) = value
                && !self
                    .headers
                    .iter()
                    .any(|(field, _)| field.eq_ignore_ascii_case(name))
            {
                append_header(&mut lines, name, value)?;
            }
        }
        if lines.is_empty() {
            return Ok(None);
        }
        CString::new(lines)
            .map(Some)
            .map_err(|_| Error::Configuration("HTTP header contains NUL"))
    }
}

fn append_header(lines: &mut String, name: &str, value: &str) -> Result<(), Error> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
    {
        return Err(Error::Configuration("invalid HTTP header field name"));
    }
    if value
        .bytes()
        .any(|byte| byte.is_ascii_control() && byte != b'\t')
    {
        return Err(Error::Configuration("invalid HTTP header field value"));
    }
    lines.push_str(name);
    lines.push_str(": ");
    lines.push_str(value);
    lines.push_str("\r\n");
    Ok(())
}

/// An open demuxer that can be handed to the player after examining the stream.
#[derive(Debug)]
pub struct MediaInput {
    pub(crate) decoder: Decoder,
    pub(crate) video: VideoStreamInfo,
    methods: u32,
}

/// A paused player whose first video frame has already been decoded and rendered.
pub struct PreparedPlayer {
    player: Player,
}

impl PreparedPlayer {
    /// Access the paused player and its GPU device while displaying the preview.
    pub fn player(&self) -> &Player {
        &self.player
    }

    pub fn first_frame(&self) -> &VideoFrame {
        self.player
            .decoded
            .front()
            .expect("a prepared player has its first frame")
    }

    /// The prepared frame remains queued for normal playback.
    pub fn into_player(self) -> Player {
        self.player
    }
}

/// A failed preparation and the still-open input that can be tried again.
#[derive(Debug, thiserror::Error)]
#[error("could not prepare first video frame: {error}")]
pub struct PrepareError {
    #[source]
    pub error: Error,
    pub input: MediaInput,
}

impl MediaInput {
    /// Open and probe a local file or FFmpeg URL. The demuxer keeps packets read
    /// during probing, so playback can start without reopening the source.
    pub fn open(source: impl AsRef<Path>) -> Result<Self, Error> {
        Self::open_with_http_options(source, &HttpOptions::default())
    }

    /// Open and probe an input with HTTP headers used by FFmpeg from the
    /// first request. Playback and retries continue using the same input.
    pub fn open_with_http_options(
        source: impl AsRef<Path>,
        http: &HttpOptions,
    ) -> Result<Self, Error> {
        let source = media_source(source.as_ref())?;
        let headers = http.ffmpeg_headers()?;
        let headers = headers
            .as_ref()
            .map_or(ptr::null(), |headers| headers.as_ptr());
        static FFMPEG_INIT: OnceLock<i32> = OnceLock::new();
        ffmpeg(*FFMPEG_INIT.get_or_init(|| unsafe { ffi::vp_init(ffmpeg_log::SINK) }))?;

        let mut native: *mut c_void = ptr::null_mut();
        ffmpeg(unsafe { ffi::vp_probe(&mut native, source.as_ptr(), headers) })?;
        let decoder = Decoder(NonNull::new(native).expect("FFmpeg probe returned an open demuxer"));
        let mut info = ffi::MediaInfo::default();
        unsafe { ffi::vp_media_info(decoder.pointer(), &mut info) };
        let string = |field: *const c_char| {
            if field.is_null() {
                None
            } else {
                // FFmpeg returns a static name for the codec and profile.
                Some(
                    unsafe { CStr::from_ptr(field) }
                        .to_string_lossy()
                        .into_owned(),
                )
            }
        };
        let dimensions =
            (info.width > 0 && info.height > 0).then_some((info.width as u32, info.height as u32));
        Ok(Self {
            decoder,
            methods: info.methods,
            video: VideoStreamInfo {
                codec: string(info.codec).unwrap_or_else(|| "unknown".into()),
                profile: string(info.profile),
                dimensions,
            },
        })
    }

    pub fn video(&self) -> &VideoStreamInfo {
        &self.video
    }

    pub fn duration(&self) -> Option<Duration> {
        self.decoder.duration()
    }

    /// Create the selected decoder and try to render its first video frame.
    /// On failure the returned input can be used to try another method. The
    /// demuxer retains up to 4096 packets or 64 MiB of packet payload for
    /// replay, including the last packet read before the byte limit.
    ///
    /// Packet reads during first-frame preparation are synchronous, like
    /// [Player::update]. Success verifies the first frame's actual path.
    ///
    /// # Safety
    ///
    /// With Vulkan Video, serialize queue submissions with player updates and
    /// destruction as described by [Player::open_vulkan].
    pub async unsafe fn prepare(
        self,
        method: DecodeMethod,
        adapter: &wgpu::Adapter,
        descriptor: &wgpu::DeviceDescriptor<'_>,
        options: PlayerOptions,
    ) -> Result<PreparedPlayer, PrepareError> {
        let options = method.apply(options);
        let gpu = match Player::request_input_device(&self, adapter, descriptor, options).await {
            Ok(gpu) => gpu,
            Err(error) => return Err(PrepareError { error, input: self }),
        };
        let audio = match Player::start_decoder(
            &self.decoder,
            &gpu.device,
            options,
            gpu.decode_config.as_ref(),
            gpu.platform,
        ) {
            Ok(audio) => audio,
            Err(error) => {
                unsafe { ffi::vp_reset(self.decoder.pointer()) };
                return Err(PrepareError { error, input: self });
            }
        };
        let Self {
            decoder,
            video,
            methods,
        } = self;
        let mut player = Player::from_started(
            decoder,
            video,
            &gpu.device,
            &gpu.queue,
            options,
            gpu.decode_config,
            audio,
        );
        match player.prepare_first_frame() {
            Ok(()) => Ok(PreparedPlayer { player }),
            Err(error) => {
                // Close the failed decoder before its wgpu device is dropped.
                unsafe { ffi::vp_reset(player.decoder.pointer()) };
                let Player { decoder, video, .. } = player;
                Err(PrepareError {
                    error,
                    input: Self {
                        decoder,
                        video,
                        methods,
                    },
                })
            }
        }
    }

    /// Return decoder candidates for this stream and adapter, in order of
    /// preference. Final profile negotiation and texture import can fail
    /// during playback, even for a method listed here.
    pub fn decode_methods(&self, adapter: &wgpu::Adapter) -> Vec<DecodeMethod> {
        let mut methods = Vec::new();
        let software = self.methods & 1 != 0;
        let vulkan = self.methods & (1 << 1) != 0;
        if vulkan && crate::vulkan::supports_codec(adapter, &self.video.codec) {
            methods.push(DecodeMethod::VulkanVideo);
        }
        #[cfg(target_os = "linux")]
        if self.methods & (1 << 2) != 0 {
            let default_device = platform_available(1, ptr::null());
            if crate::vulkan::supports_vaapi(adapter) {
                let node = crate::vaapi::adapter_render_node(adapter);
                let available = node
                    .as_ref()
                    .map_or(default_device, |node| platform_available(1, node.as_ptr()));
                if available {
                    methods.push(DecodeMethod::Vaapi {
                        allow_readback: false,
                    });
                }
            }
            if default_device {
                methods.push(DecodeMethod::Vaapi {
                    allow_readback: true,
                });
            }
        }
        #[cfg(windows)]
        if self.methods & (1 << 3) != 0 && platform_available(2, ptr::null()) {
            if adapter.get_info().backend == wgpu::Backend::Dx12
                && !crate::video::planar_features(adapter).is_empty()
            {
                methods.push(DecodeMethod::D3d12 {
                    allow_readback: false,
                });
            }
            methods.push(DecodeMethod::D3d12 {
                allow_readback: true,
            });
        }
        if software {
            methods.push(DecodeMethod::Software);
        }
        methods
    }
}

#[cfg(any(target_os = "linux", windows))]
fn platform_available(platform: i32, device: *const c_char) -> bool {
    unsafe { ffi::vp_platform_available(platform, device) != 0 }
}
