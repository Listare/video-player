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

/// FFmpeg input options passed through `avformat_open_input`.
///
/// Each entry of [`options`](Self::options) becomes one `AVDictionary` entry.
/// FFmpeg gives every key to the layer that declares it: protocol options such
/// as `headers`, `user_agent`, `timeout`, `rw_timeout`, `reconnect` or
/// `reconnect_delay_max` reach the URL and HTTP layer first, and demuxer
/// options such as `probesize`, `analyzeduration`, `fflags` or `max_delay`
/// reach the format context. FFmpeg removes the keys it consumed, so a key no
/// layer declares is ignored rather than rejected.
///
/// Entries apply in order, and the last value for a key wins. Output-side
/// options, including `movflags`, never apply here because this library only
/// reads media.
///
/// The `with_*` methods are thin wrappers for common options; every other
/// option is available through [`with_option`](Self::with_option).
#[derive(Clone, Debug, Default)]
pub struct InputOptions {
    /// Arbitrary FFmpeg input option in application order.
    pub options: Vec<(String, String)>,
    /// Referer request field, folded into the `headers` option.
    pub referer: Option<String>,
    /// User-Agent request field, folded into the `headers` option.
    pub user_agent: Option<String>,
    /// Extra HTTP header field and value pairs, in request order. An explicit
    /// Referer or User-Agent field takes precedence over its dedicated
    /// [`referer`](Self::referer) or [`user_agent`](Self::user_agent) field.
    pub headers: Vec<(String, String)>,
}

impl InputOptions {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add one FFmpeg input option, for example `probesize` or `analyzeduration`.
    pub fn with_option(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.options.push((name.into(), value.into()));
        self
    }

    pub fn with_referer(mut self, referer: impl Into<String>) -> Self {
        self.referer = Some(referer.into());
        self
    }

    pub fn with_user_agent(mut self, agent: impl Into<String>) -> Self {
        self.user_agent = Some(agent.into());
        self
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// Set `rw_timeout`, the socket I/O timeout in microseconds, which every
    /// protocol reads. HTTP has no separate connect timeout option.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.options
            .push(("rw_timeout".into(), micros(timeout).to_string()));
        self
    }

    /// Set `reconnect` and `reconnect_streamed` to reconnect a dropped HTTP
    /// connection, as for an interrupted live stream.
    pub fn with_reconnect(self, enabled: bool) -> Self {
        let value = flag_number(enabled);
        self.with_option("reconnect", value)
            .with_option("reconnect_streamed", value)
    }

    /// Set how long an HTTP reconnect attempt waits before retrying.
    pub fn with_reconnect_delay_max(self, delay: Duration) -> Self {
        self.with_option("reconnect_delay_max", delay.as_secs().max(1).to_string())
    }

    /// Set `probesize`, the number of bytes FFmpeg may read to identify the
    /// input.
    pub fn with_probesize(self, bytes: u64) -> Self {
        self.with_option("probesize", bytes.to_string())
    }

    /// Set `analyzeduration`, how long FFmpeg may probe the stream for
    /// missing information such as stream parameters.
    pub fn with_analyzeduration(self, duration: Duration) -> Self {
        self.with_option("analyzeduration", micros(duration).to_string())
    }

    /// Append `+flag` to `fflags`, keeping flags already set, for example
    /// `discardcorrupt` or `genpts`.
    pub fn with_flag(mut self, flag: &str) -> Self {
        let flag = flag.trim_start_matches('+');
        match self
            .options
            .iter_mut()
            .rev()
            .find(|(name, _)| name == "fflags")
        {
            Some((_, value)) => {
                if !value.split(['+', '-']).any(|item| item == flag) {
                    value.push('+');
                    value.push_str(flag);
                }
            }
            None => self.options.push(("fflags".into(), format!("+{flag}"))),
        }
        self
    }

    /// Restrict which protocols FFmpeg may open, for example `file,http,https,tcp,tls`.
    pub fn with_protocol_whitelist(self, protocols: impl Into<String>) -> Self {
        self.with_option("protocol_whitelist", protocols)
    }

    fn option_pairs(&self) -> Result<Vec<(CString, CString)>, Error> {
        let mut pairs = Vec::with_capacity(self.options.len() + 1);
        // An explicit `headers` option wins over the header fields.
        if !self.options.iter().any(|(name, _)| name == "headers") {
            let headers = self.headers_block()?;
            if !headers.is_empty() {
                pairs.push((cstring("headers")?, cstring(&headers)?));
            }
        }
        for (name, value) in &self.options {
            if name.is_empty() {
                return Err(Error::Configuration("empty FFmpeg option name"));
            }
            pairs.push((cstring(name)?, cstring(value)?));
        }
        Ok(pairs)
    }

    fn headers_block(&self) -> Result<String, Error> {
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
        Ok(lines)
    }
}

fn cstring(text: &str) -> Result<CString, Error> {
    CString::new(text).map_err(|_| Error::Configuration("FFmpeg option contains NUL"))
}

/// FFmpeg reads these durations as microseconds in a signed 64-bit field.
fn micros(duration: Duration) -> u128 {
    duration.as_micros().min(i64::MAX as u128)
}

fn flag_number(enabled: bool) -> &'static str {
    if enabled { "1" } else { "0" }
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
        Self::open_with_options(source, &InputOptions::default())
    }

    /// Open and probe an input with FFmpeg options passed to
    /// `avformat_open_input`, such as HTTP headers, timeouts or probe limits.
    /// Playback and retries continue using the same input.
    pub fn open_with_options(
        source: impl AsRef<Path>,
        options: &InputOptions,
    ) -> Result<Self, Error> {
        let source = media_source(source.as_ref())?;
        let pairs = options.option_pairs()?;
        let names: Vec<*const c_char> = pairs.iter().map(|(name, _)| name.as_ptr()).collect();
        let values: Vec<*const c_char> = pairs.iter().map(|(_, value)| value.as_ptr()).collect();
        static FFMPEG_INIT: OnceLock<i32> = OnceLock::new();
        ffmpeg(*FFMPEG_INIT.get_or_init(|| unsafe { ffi::vp_init(ffmpeg_log::SINK) }))?;

        let mut native: *mut c_void = ptr::null_mut();
        ffmpeg(unsafe {
            ffi::vp_probe(
                &mut native,
                source.as_ptr(),
                names.as_ptr(),
                values.as_ptr(),
                pairs.len(),
            )
        })?;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(options: &InputOptions) -> Vec<(String, String)> {
        options
            .option_pairs()
            .expect("valid options")
            .into_iter()
            .map(|(name, value)| {
                (
                    name.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                )
            })
            .collect()
    }

    #[test]
    fn header_fields_fold_into_the_headers_option() {
        let options = InputOptions::new()
            .with_header("X-Client", "desktop")
            .with_referer("https://example.com/watch")
            .with_user_agent("Player/1.0");
        assert_eq!(
            pairs(&options),
            [(
                "headers".to_owned(),
                "X-Client: desktop\r\nReferer: https://example.com/watch\r\nUser-Agent: Player/1.0\r\n"
                    .to_owned()
            )]
        );
    }

    #[test]
    fn explicit_header_field_wins_over_dedicated_option() {
        let options = InputOptions::new()
            .with_referer("https://example.com/a")
            .with_header("Referer", "https://example.com/b");
        assert_eq!(
            pairs(&options),
            [(
                "headers".to_owned(),
                "Referer: https://example.com/b\r\n".to_owned()
            )]
        );
    }

    #[test]
    fn explicit_headers_option_replaces_folded_header_fields() {
        let options = InputOptions::new()
            .with_user_agent("Player/1.0")
            .with_option("headers", "X-Only: 1\r\n");
        assert_eq!(
            pairs(&options),
            [("headers".to_owned(), "X-Only: 1\r\n".to_owned())]
        );
    }

    #[test]
    fn arbitrary_options_keep_their_order_after_headers() {
        let options = InputOptions::new()
            .with_user_agent("Player/1.0")
            .with_probesize(4 << 20)
            .with_analyzeduration(Duration::from_secs(2))
            .with_timeout(Duration::from_millis(1500))
            .with_protocol_whitelist("file,http,https,tcp,tls");
        assert_eq!(
            pairs(&options),
            [
                (
                    "headers".to_owned(),
                    "User-Agent: Player/1.0\r\n".to_owned()
                ),
                ("probesize".to_owned(), "4194304".to_owned()),
                ("analyzeduration".to_owned(), "2000000".to_owned()),
                ("rw_timeout".to_owned(), "1500000".to_owned()),
                (
                    "protocol_whitelist".to_owned(),
                    "file,http,https,tcp,tls".to_owned()
                ),
            ]
        );
    }

    #[test]
    fn flags_accumulate_without_duplicates() {
        let options = InputOptions::new()
            .with_flag("discardcorrupt")
            .with_flag("+genpts")
            .with_flag("discardcorrupt")
            .with_reconnect_delay_max(Duration::from_millis(250))
            .with_reconnect(true);
        assert_eq!(
            pairs(&options),
            [
                ("fflags".to_owned(), "+discardcorrupt+genpts".to_owned()),
                ("reconnect_delay_max".to_owned(), "1".to_owned()),
                ("reconnect".to_owned(), "1".to_owned()),
                ("reconnect_streamed".to_owned(), "1".to_owned()),
            ]
        );
    }

    #[test]
    fn invalid_option_text_is_rejected() {
        for options in [
            InputOptions::new().with_option("", "1"),
            InputOptions::new().with_option("probesize\0", "1"),
            InputOptions::new().with_option("probesize", "1\0"),
            InputOptions::new().with_header("bad name", "1"),
        ] {
            assert!(matches!(
                options.option_pairs(),
                Err(Error::Configuration(_))
            ));
        }
    }
}
