use std::{ffi::CString, path::Path, time::Duration};

use crate::{Decoder, Error, HardwareBackend};

/// Metadata for the video stream selected by FFmpeg during probing.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct VideoStreamInfo {
    /// FFmpeg's codec name, such as `h264`, `hevc`, or `av1`.
    pub codec: String,
    /// Codec profile name when reported by FFmpeg.
    pub profile: Option<String>,
    /// Probed width and height in pixels, if known.
    pub dimensions: Option<(u32, u32)>,
    /// Global video stream index, absent on audio-only inputs.
    pub index: Option<u32>,
    /// Container title.
    pub title: Option<String>,
    /// Estimated frame rate as a rational.
    pub frame_rate: Option<(u32, u32)>,
    /// Video bitrate in bits per second when declared.
    pub bit_rate: Option<u64>,
    /// Pixel width divided by pixel height.
    pub sample_aspect_ratio: Option<(u32, u32)>,
    /// Clockwise display rotation in degrees (quarter turns only).
    pub rotation: u16,
    /// Reflect horizontally after rotation.
    pub mirrored: bool,
    /// Color primaries name.
    pub primaries: Option<String>,
    /// Transfer function name.
    pub transfer: Option<String>,
    /// Matrix coefficients name.
    pub matrix: Option<String>,
    /// Color range name.
    pub range: Option<String>,
    /// All container streams, in index order.
    pub tracks: Vec<TrackInfo>,
    /// Chapter intervals relative to playback start.
    pub chapters: Vec<Chapter>,
}

/// Container stream metadata.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrackInfo {
    /// Absolute FFmpeg stream index.
    pub index: u32,
    /// FFmpeg media type, such as video, audio or subtitle.
    pub kind: String,
    /// Codec name.
    pub codec: String,
    /// Track title.
    pub title: Option<String>,
    /// Language tag.
    pub language: Option<String>,
    /// Audio channel count, zero for other streams.
    pub channels: u32,
    /// Audio sampling frequency in Hz.
    pub sample_rate: u32,
    /// Default stream disposition.
    pub preferred: bool,
    /// Eligible for selection by media type (excludes cover art and unsupported codecs).
    pub selectable: bool,
}

/// A track change using absolute container stream indices.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Track {
    /// Select a video stream.
    Video(u32),
    /// Select an audio stream.
    Audio(u32),
    /// Select an embedded subtitle.
    Subtitle(u32),
    /// Restore the external subtitle supplied when opening.
    ExternalSubtitle,
    /// Hide subtitles.
    SubtitlesOff,
}

/// The streams actually in use by an open decoder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ActiveTracks {
    /// Current video index, absent for audio-only sources.
    pub video: Option<u32>,
    /// Current audio index, absent when disabled.
    pub audio: Option<u32>,
    /// Embedded subtitle, external subtitle or subtitles off.
    pub subtitle: Track,
    /// An external file is available for reselection.
    pub has_external: bool,
    /// The current demuxer supports normal seeking.
    pub seekable: bool,
}

impl ActiveTracks {
    /// True if the given menu option is active.
    pub fn contains(self, track: Track) -> bool {
        match track {
            Track::Video(i) => self.video == Some(i),
            Track::Audio(i) => self.audio == Some(i),
            _ => self.subtitle == track,
        }
    }
}

/// Named chapter interval in playback time.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Chapter {
    /// Chapter title.
    pub title: Option<String>,
    /// Inclusive start.
    pub start: Duration,
    /// Exclusive end.
    pub end: Duration,
}

/// Decoder capabilities reported by the FFmpeg shim for one input.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DecodeCapabilities {
    /// Whether FFmpeg advertises a software decoder for this stream.
    pub software: bool,
    devices: u32,
}

impl DecodeCapabilities {
    fn from_bits(bits: u32) -> Self {
        Self {
            software: bits & 1 != 0,
            devices: bits & !1,
        }
    }

    /// Codec support only. Device creation and frame import can still fail.
    pub fn backends(self) -> impl Iterator<Item = HardwareBackend> {
        HardwareBackend::ALL
            .into_iter()
            .filter(move |&backend| self.devices & (1 << backend as i32) != 0)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
/// A single decode path. Opening this method never tries another backend or transfer mode.
pub enum DecodeMethod {
    /// Decode on the CPU and upload the converted pixels.
    Software,
    /// Import a hardware frame directly into the renderer.
    ZeroCopy(HardwareBackend),
    /// Transfer a hardware frame to system memory before uploading it.
    Readback(HardwareBackend),
}

impl DecodeMethod {
    /// Whether pixels stay on the GPU through conversion.
    pub fn is_zero_copy(self) -> bool {
        matches!(self, Self::ZeroCopy(_))
    }
    /// Whether the decoder uses a hardware device.
    pub fn is_hardware(self) -> bool {
        self != Self::Software
    }

    /// The concrete device type, or None for software decoding.
    pub fn backend(self) -> Option<HardwareBackend> {
        match self {
            Self::Software => None,
            Self::ZeroCopy(b) | Self::Readback(b) => Some(b),
        }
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
    /// Optional SDR monitor transform. Ignored for passthrough.
    pub display_profile: Option<crate::DisplayProfile>,
    /// Absolute index of an embedded subtitle stream.
    pub subtitle_stream: Option<u32>,
    /// Local UTF-8 SRT or ASS file, mutually exclusive with subtitle_stream.
    pub subtitle_file: Option<std::path::PathBuf>,
    /// Optional FFmpeg interrupt signal for opening and subsequent reads.
    pub cancellation: Option<CancellationToken>,
    /// Absolute video stream index. Defaults to FFmpeg selection.
    pub video_stream: Option<u32>,
    /// Absolute audio stream index. Defaults to FFmpeg selection.
    pub audio_stream: Option<u32>,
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
    /// Start with the default FFmpeg input settings.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add one FFmpeg input option, for example `probesize` or `analyzeduration`.
    pub fn with_option(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.options.push((name.into(), value.into()));
        self
    }

    /// Set the HTTP Referer header for this source.
    pub fn with_referer(mut self, referer: impl Into<String>) -> Self {
        self.referer = Some(referer.into());
        self
    }

    /// Set the HTTP User-Agent header for this source.
    pub fn with_user_agent(mut self, agent: impl Into<String>) -> Self {
        self.user_agent = Some(agent.into());
        self
    }

    /// Append a header name and value to the HTTP request.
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
}

pub(crate) fn option_pairs(options: &InputOptions) -> Result<Vec<(CString, CString)>, Error> {
    let mut pairs = Vec::with_capacity(options.options.len() + 1);
    // An explicit `headers` option wins over the header fields.
    if !options.options.iter().any(|(name, _)| name == "headers") {
        let headers = headers_block(options)?;
        if !headers.is_empty() {
            pairs.push((cstring("headers")?, cstring(&headers)?));
        }
    }
    for (name, value) in &options.options {
        if name.is_empty() {
            return Err(Error::Configuration("empty FFmpeg option name"));
        }
        pairs.push((cstring(name)?, cstring(value)?));
    }
    Ok(pairs)
}

fn headers_block(options: &InputOptions) -> Result<String, Error> {
    let mut lines = String::new();
    for (name, value) in &options.headers {
        append_header(&mut lines, name, value)?;
    }
    for (name, value) in [
        ("Referer", &options.referer),
        ("User-Agent", &options.user_agent),
    ] {
        if let Some(value) = value
            && !options
                .headers
                .iter()
                .any(|(field, _)| field.eq_ignore_ascii_case(name))
        {
            append_header(&mut lines, name, value)?;
        }
    }
    Ok(lines)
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

pub(crate) fn media_source(source: &Path) -> Result<CString, Error> {
    if let Some(url) = source.to_str()
        && let Some((scheme, _)) = url.split_once("://")
        && scheme.len() > 1
        && scheme.as_bytes()[0].is_ascii_alphabetic()
        && scheme
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
    {
        return CString::new(url).map_err(|_| Error::Configuration("URL contains NUL"));
    }

    let path = source.canonicalize()?;
    if !path.is_file() {
        return Err(Error::Configuration(
            "media input must be a regular local file",
        ));
    }
    let path = path
        .to_str()
        .ok_or(Error::Configuration("path must be UTF-8"))?;
    CString::new(path).map_err(|_| Error::Configuration("path contains NUL"))
}

pub(crate) struct StreamMetadata {
    pub video: VideoStreamInfo,
    pub methods: u32,
}

/// An open demuxer holding the probed stream metadata and decoder context.
pub struct MediaInput {
    decoder: Decoder,
    video: VideoStreamInfo,
    capabilities: DecodeCapabilities,
}

impl std::fmt::Debug for MediaInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MediaInput")
            .field("video", &self.video)
            .field("capabilities", &self.capabilities)
            .finish_non_exhaustive()
    }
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
        let decoder = Decoder::open(source.as_ref(), options)?;
        let metadata = decoder.metadata();
        Ok(Self {
            decoder,
            video: metadata.video,
            capabilities: DecodeCapabilities::from_bits(metadata.methods),
        })
    }

    /// Metadata for the video stream selected during probing.
    pub fn video(&self) -> &VideoStreamInfo {
        &self.video
    }

    /// Container duration, if the source reports one.
    pub fn duration(&self) -> Option<Duration> {
        self.decoder.duration()
    }

    /// Decoder support reported by the linked FFmpeg build.
    pub fn capabilities(&self) -> DecodeCapabilities {
        self.capabilities
    }

    /// Take ownership of the open decoder, stream metadata and decoder capabilities.
    pub fn into_parts(self) -> (Decoder, VideoStreamInfo, DecodeCapabilities) {
        (self.decoder, self.video, self.capabilities)
    }

    #[doc(hidden)]
    pub fn from_parts(
        decoder: Decoder,
        video: VideoStreamInfo,
        capabilities: DecodeCapabilities,
    ) -> Self {
        Self {
            decoder,
            video,
            capabilities,
        }
    }
}

/// Cloneable one-way signal for interruptible FFmpeg I/O.
#[derive(Clone, Debug, Default)]
pub struct CancellationToken(pub(crate) std::sync::Arc<CancelState>);

#[derive(Debug, Default)]
pub(crate) struct CancelState {
    flag: std::sync::atomic::AtomicBool,
    parent: Option<CancellationToken>,
}
impl CancelState {
    pub(crate) fn cancelled(&self) -> bool {
        let mut current = self;
        loop {
            if current.flag.load(std::sync::atomic::Ordering::Relaxed) {
                return true;
            }
            let Some(parent) = &current.parent else {
                return false;
            };
            current = &parent.0;
        }
    }
}

impl CancellationToken {
    /// Child cancellation leaves the parent and other playback sessions running.
    pub fn child(&self) -> Self {
        Self(std::sync::Arc::new(CancelState {
            parent: Some(self.clone()),
            ..Default::default()
        }))
    }

    /// Interrupt current and future reads using this token.
    pub fn cancel(&self) {
        self.0
            .flag
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
    /// Whether cancellation has been requested.
    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled()
    }
}

// Only the worker below can construct this wrapper. Ownership of an unopened
// decoder's demuxer moves once, before any GPU context or audio sink exists.
struct Probed(MediaInput);
unsafe impl Send for Probed {}

/// Background demuxer open and stream discovery. Dropping a pending probe cancels it.
pub struct MediaProbe {
    token: CancellationToken,
    task: Option<std::thread::JoinHandle<Result<Probed, Error>>>,
}

impl MediaProbe {
    /// Open on a worker. A supplied cancellation token also applies during playback.
    pub fn start(path: impl AsRef<Path>, mut options: InputOptions) -> Result<Self, Error> {
        let path = path.as_ref().to_owned();
        let token = options
            .cancellation
            .get_or_insert_with(Default::default)
            .clone();
        let task = std::thread::Builder::new()
            .name("media-probe".into())
            .spawn(move || MediaInput::open_with_options(path, &options).map(Probed))?;
        Ok(Self {
            token,
            task: Some(task),
        })
    }

    /// Request cancellation without waiting for FFmpeg to return.
    pub fn cancel(&self) {
        self.token.cancel();
    }

    /// Return the result once, without waiting for a pending probe.
    pub fn try_finish(&mut self) -> Option<Result<MediaInput, Error>> {
        if !self.task.as_ref()?.is_finished() {
            return None;
        }
        Some(
            self.task
                .take()?
                .join()
                .unwrap_or(Err(Error::Configuration("probe worker panicked")))
                .map(|p| p.0),
        )
    }
}

impl Drop for MediaProbe {
    fn drop(&mut self) {
        if self.task.is_some() {
            self.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(options: &InputOptions) -> Vec<(String, String)> {
        option_pairs(options)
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
    fn child_cancellation_is_isolated_but_inherits_shutdown() {
        let parent = CancellationToken::default();
        let old = parent.child();
        let next = parent.child();
        old.cancel();
        assert!(old.is_cancelled());
        assert!(!parent.is_cancelled() && !next.is_cancelled());
        parent.cancel();
        assert!(next.is_cancelled());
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
                option_pairs(&options),
                Err(Error::Configuration(_))
            ));
        }
    }
}
