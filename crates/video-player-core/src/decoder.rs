use std::{
    ffi::{CStr, c_char, c_void},
    path::Path,
    ptr::{self, NonNull},
    sync::OnceLock,
    time::Duration,
};

use crate::{
    Error, InputCounters, InputOptions, ffi, ffmpeg_log,
    media::{media_source, option_pairs},
};

/// A decoded FFmpeg event returned by [`Decoder::next`].
pub enum FrameEvent {
    /// The demuxer and both decoders have drained.
    EndOfStream,
    /// A video frame is ready for [Decoder::output] until the next decode operation.
    Video(crate::FrameInfo),
    /// Audio is ready for [Decoder::audio]. The timestamp is in microseconds or `i64::MIN` if unknown.
    Audio(i64),
}

pub(crate) fn ffmpeg(result: i32) -> Result<i32, Error> {
    match result {
        ffi::FIRST_FRAME_LIMIT => return Err(Error::FirstFrameLimit),
        ffi::HARDWARE_UNAVAILABLE => {
            return Err(Error::Hardware(
                "no usable hardware decoder for this video stream",
            ));
        }
        ffi::VAAPI_AV1_UNAVAILABLE => {
            return Err(Error::Hardware(
                "VA-API cannot decode this AV1 stream on the current device",
            ));
        }
        _ => {}
    }
    if result >= 0 {
        return Ok(result);
    }
    let mut buffer = [0; 256];
    unsafe { ffi::vp_error(result, buffer.as_mut_ptr(), buffer.len()) };
    let message = unsafe { CStr::from_ptr(buffer.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    Err(Error::Ffmpeg {
        code: result,
        message,
    })
}

/// Output for a decoded video frame. Native consumers can import any FFmpeg
/// hardware surface directly, including formats unknown to the wgpu renderer.
pub enum VideoTarget<'a> {
    /// The callback borrows a const AVFrame for the duration of the call.
    /// Consumers submitting asynchronous work must retain their own reference.
    Native(&'a mut dyn FnMut(*const c_void) -> Result<(), Error>),
    /// CPU pixels, using av_hwframe_transfer_data for hardware frames.
    Rgba {
        /// Destination for packed RGBA8 rows, at least `stride * height` bytes.
        pixels: &'a mut [u8],
        /// Distance in bytes between rows, at least four times the width.
        stride: i32,
        /// Visible frame width in pixels after cropping.
        width: i32,
        /// Visible frame height in pixels after cropping.
        height: i32,
    },
}

/// An open FFmpeg demuxer and decoder context.
pub struct Decoder {
    profile: Option<crate::DisplayProfile>,
    native: NonNull<c_void>,
    token: Option<crate::CancellationToken>,
    subtitles: crate::Subtitles,
    external: Option<crate::Subtitles>,
    subtitle: crate::Track,
}

extern "C" fn cancelled(opaque: *mut c_void) -> i32 {
    // The Decoder owns the Arc until after avformat_close_input.
    let flag = unsafe { &*opaque.cast::<crate::media::CancelState>() };
    flag.cancelled() as i32
}

impl Decoder {
    /// Open and probe a local file or FFmpeg URL.
    pub fn open(source: &Path, options: &InputOptions) -> Result<Self, Error> {
        let token = options.cancellation.clone();
        if token
            .as_ref()
            .is_some_and(crate::CancellationToken::is_cancelled)
        {
            return Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into());
        }
        if options.subtitle_stream.is_some() && options.subtitle_file.is_some() {
            return Err(Error::Configuration(
                "choose either an embedded or an external subtitle",
            ));
        }
        let mut source_text = options
            .subtitle_file
            .as_ref()
            .map(std::fs::read_to_string)
            .transpose()?;
        let subtitles = source_text
            .as_deref()
            .map(crate::Subtitles::parse)
            .transpose()?;
        let source = media_source(source)?;
        let pairs = option_pairs(options)?;
        let names: Vec<*const c_char> = pairs.iter().map(|(name, _)| name.as_ptr()).collect();
        let values: Vec<*const c_char> = pairs.iter().map(|(_, value)| value.as_ptr()).collect();

        ffmpeg(*FFMPEG_INIT.get_or_init(|| unsafe { ffi::vp_init(ffmpeg_log::SINK) }))?;

        let index = |stream: Option<u32>| {
            stream
                .map(i32::try_from)
                .transpose()
                .map(|v| v.unwrap_or(-1))
                .map_err(|_| Error::Configuration("stream index exceeds i32"))
        };
        let mut native: *mut c_void = ptr::null_mut();
        ffmpeg(unsafe {
            ffi::vp_probe(
                &mut native,
                source.as_ptr(),
                names.as_ptr(),
                values.as_ptr(),
                pairs.len(),
                index(options.video_stream)?,
                index(options.audio_stream)?,
                index(options.subtitle_stream)?,
                token
                    .as_ref()
                    .map(|_| cancelled as extern "C" fn(*mut c_void) -> i32),
                token.as_ref().map_or(ptr::null_mut(), |t| {
                    std::sync::Arc::as_ptr(&t.0).cast_mut().cast()
                }),
            )
        })?;
        if let Some(text) = source_text.take().filter(|s| s.contains("[Events]")) {
            let mut bytes = text.into_bytes();
            if let Ok(n) = i32::try_from(bytes.len()) {
                unsafe {
                    ffi::vp_external_ass(native, bytes.as_mut_ptr(), n);
                }
            }
        }
        Ok(Self {
            profile: options.display_profile.clone(),
            native: NonNull::new(native).expect("FFmpeg probe returned an open demuxer"),
            token,
            subtitles: Default::default(),
            external: subtitles,
            subtitle: if options.subtitle_file.is_some() {
                crate::Track::ExternalSubtitle
            } else {
                options
                    .subtitle_stream
                    .map_or(crate::Track::SubtitlesOff, crate::Track::Subtitle)
            },
        })
    }

    #[doc(hidden)]
    pub fn display_profile(&self) -> Option<&crate::DisplayProfile> {
        self.profile.as_ref()
    }
    /// Whether the selected captions have a raster overlay.
    pub fn has_overlay(&self) -> bool {
        self.subtitle != crate::Track::SubtitlesOff
            && unsafe {
                ffi::vp_has_overlay(
                    self.pointer(),
                    (self.subtitle == crate::Track::ExternalSubtitle).into(),
                ) != 0
            }
    }
    /// Render premultiplied RGBA. Reuse the same pixel buffer between calls.
    /// Returns visibility and whether pixels changed.
    pub fn render_subtitles(
        &mut self,
        position: Duration,
        width: u32,
        height: u32,
        pixels: &mut Vec<u8>,
    ) -> (bool, bool) {
        if !self.has_overlay() || !(1..=4096).contains(&width) || !(1..=4096).contains(&height) {
            return (false, false);
        }
        pixels.resize(width as usize * height as usize * 4, 0);
        let status = unsafe {
            ffi::vp_overlay(
                self.pointer(),
                (self.subtitle == crate::Track::ExternalSubtitle).into(),
                position.as_micros().min(i64::MAX as u128) as i64,
                width as i32,
                height as i32,
                pixels.as_mut_ptr(),
            )
        };
        (status != 0, status == 1)
    }
    /// Selected subtitle cues. Embedded cues are populated as packets arrive.
    pub fn subtitles(&self) -> &crate::Subtitles {
        if self.subtitle == crate::Track::ExternalSubtitle
            && let Some(file) = &self.external
        {
            file
        } else {
            &self.subtitles
        }
    }

    fn pointer(&self) -> *mut c_void {
        self.native.as_ptr()
    }

    /// Stream metadata gathered while probing the input.
    pub(crate) fn metadata(&self) -> crate::media::StreamMetadata {
        let mut info = ffi::MediaInfo::default();
        unsafe { ffi::vp_media_info(self.pointer(), &mut info) };
        let string = |field: *const c_char| {
            if field.is_null() {
                None
            } else {
                // Copy borrowed tags before the demuxer is mutated.
                Some(
                    unsafe { CStr::from_ptr(field) }
                        .to_string_lossy()
                        .into_owned(),
                )
            }
        };
        let dimensions =
            (info.width > 0 && info.height > 0).then_some((info.width as u32, info.height as u32));
        let ratio = |n: i32, d: i32| (n > 0 && d > 0).then_some((n as u32, d as u32));
        let tracks = (0..info.tracks)
            .map(|index| {
                let mut t = ffi::TrackInfo::default();
                unsafe { ffi::vp_track(self.pointer(), index, &mut t) };
                crate::TrackInfo {
                    index,
                    kind: string(t.kind).unwrap_or_else(|| "unknown".into()),
                    codec: string(t.codec).unwrap_or_default(),
                    title: string(t.title),
                    language: string(t.language),
                    channels: t.channels.max(0) as u32,
                    sample_rate: t.sample_rate.max(0) as u32,
                    preferred: t.preferred != 0,
                    selectable: t.selectable != 0,
                }
            })
            .collect();
        let chapters = (0..info.chapters)
            .map(|index| {
                let (mut start, mut end) = (0, 0);
                let title = unsafe { ffi::vp_chapter(self.pointer(), index, &mut start, &mut end) };
                crate::Chapter {
                    title: string(title),
                    start: Duration::from_micros(start.max(0) as u64),
                    end: Duration::from_micros(end.max(start).max(0) as u64),
                }
            })
            .collect();
        crate::media::StreamMetadata {
            methods: info.methods,
            video: crate::VideoStreamInfo {
                codec: string(info.codec).unwrap_or_else(|| "unknown".into()),
                profile: string(info.profile),
                dimensions,
                tracks,
                chapters,
                index: u32::try_from(info.index).ok(),
                title: string(info.title),
                frame_rate: ratio(info.fps_num, info.fps_den),
                sample_aspect_ratio: ratio(info.sar_num, info.sar_den),
                rotation: info.rotation as u16,
                mirrored: info.mirrored != 0,
                bit_rate: (info.bit_rate > 0).then_some(info.bit_rate as u64),
                primaries: string(info.primaries),
                transfer: string(info.transfer),
                matrix: string(info.matrix),
                range: string(info.range),
            },
        }
    }

    /// Media duration when known, relative to the start of playback.
    pub fn duration(&self) -> Option<Duration> {
        let micros = unsafe { ffi::vp_duration(self.pointer()) };
        u64::try_from(micros).ok().map(Duration::from_micros)
    }

    #[doc(hidden)]
    pub fn input_counters(&self) -> InputCounters {
        let mut counters = InputCounters::default();
        unsafe { ffi::vp_input_counters(self.pointer(), &mut counters) };
        counters
    }

    /// Read one compressed packet toward the requested queue size. May block on I/O.
    pub fn prefetch(&mut self, target: u64) {
        unsafe { ffi::vp_prefetch(self.pointer(), target) }
    }
    /// Whether [Self::start] opened an audio decoder for this input.
    pub fn has_audio(&self) -> bool {
        unsafe { ffi::vp_has_audio(self.pointer()) != 0 }
    }

    /// Use the supplied device, or software decoding for None. FFmpeg retains a reference.
    pub fn start(&mut self, audio: bool, device: Option<&DecodeDevice>) -> Result<(), Error> {
        ffmpeg(unsafe {
            ffi::vp_start(
                self.pointer(),
                audio.into(),
                device.map_or(ptr::null_mut(), |d| d.raw),
                device.is_some_and(|d| d.shared_vulkan).into(),
            )
        })?;
        Ok(())
    }

    /// Actual audio stream chosen by FFmpeg, if audio is active.
    pub fn audio_index(&self) -> Option<u32> {
        u32::try_from(unsafe { ffi::vp_audio_index(self.pointer()) }).ok()
    }

    /// Current subtitle choice.
    pub fn subtitle_track(&self) -> crate::Track {
        self.subtitle
    }

    /// Whether the original external subtitles can be selected.
    pub fn has_external_subtitle(&self) -> bool {
        self.external.is_some()
    }

    /// Whether the failure came from the input I/O context. A hardware
    /// decoder can also signal EIO without any network failure.
    pub fn is_input_error(&self, error: &Error) -> bool {
        matches!(error, Error::Ffmpeg{code,..} if *code < 0 && *code==unsafe {ffi::vp_input_error(self.pointer())})
    }

    /// Whether FFmpeg reports a normally seekable input.
    pub fn can_seek(&self) -> bool {
        unsafe { ffi::vp_can_seek(self.pointer()) != 0 }
    }

    /// Switch an open codec and seek to the requested position. Hiding or
    /// restoring external subtitles leaves packet and clock state intact.
    pub fn select_track(&mut self, track: crate::Track, position: Duration) -> Result<(), Error> {
        use crate::Track;
        let index =
            |i: u32| i32::try_from(i).map_err(|_| Error::Configuration("invalid track index"));
        let (slot, index) = match track {
            Track::Video(i) => (0, index(i)?),
            Track::Audio(i) => (1, index(i)?),
            Track::Subtitle(i) => (2, index(i)?),
            Track::ExternalSubtitle if self.external.is_none() => {
                return Err(Error::Configuration("no external subtitle"));
            }
            Track::SubtitlesOff | Track::ExternalSubtitle => (2, -1),
        };
        let micros = i64::try_from(position.as_micros())
            .map_err(|_| Error::Configuration("track position exceeds timestamp range"))?;
        ffmpeg(unsafe { ffi::vp_select_track(self.pointer(), slot, index, micros) })?;
        if slot == 2 {
            self.subtitle = track;
        }
        self.subtitles = Default::default();
        Ok(())
    }

    /// Current video stream and container metadata after track selection.
    pub fn video_info(&self) -> crate::VideoStreamInfo {
        self.metadata().video
    }

    /// Release codec state while keeping the demuxer open for another start.
    pub fn reset(&mut self) {
        unsafe { ffi::vp_reset(self.pointer()) };
        self.subtitles = Default::default();
    }

    #[doc(hidden)]
    pub fn begin_first_frame(&mut self) {
        unsafe { ffi::vp_begin_first_frame(self.pointer()) };
    }

    #[doc(hidden)]
    pub fn commit_first_frame(&mut self) {
        unsafe { ffi::vp_commit_first_frame(self.pointer()) };
    }

    /// Seek to a keyframe at or before the requested media time and flush codec buffers.
    pub fn seek(&mut self, position: Duration) -> Result<(), Error> {
        let micros = i64::try_from(position.as_micros())
            .map_err(|_| Error::Configuration("seek position exceeds timestamp range"))?;
        ffmpeg(unsafe { ffi::vp_seek(self.pointer(), micros) })?;
        self.subtitles = Default::default();
        Ok(())
    }

    #[allow(clippy::should_implement_trait)]
    /// Decode the next event after [Self::start]. Consume the current frame before advancing.
    pub fn next(&mut self) -> Result<FrameEvent, Error> {
        if self
            .token
            .as_ref()
            .is_some_and(crate::CancellationToken::is_cancelled)
        {
            return Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into());
        }
        let mut info = crate::FrameInfo::default();
        loop {
            match ffmpeg(unsafe { ffi::vp_next(self.pointer(), &mut info) })? {
                0 => return Ok(FrameEvent::EndOfStream),
                1 => return Ok(FrameEvent::Video(info)),
                2 => return Ok(FrameEvent::Audio(info.pts)),
                3 => {
                    let (mut size, mut ass) = (0, 0);
                    let data = unsafe { ffi::vp_subtitle(self.pointer(), &mut size, &mut ass) };
                    if !data.is_null() && size > 0 {
                        let bytes = unsafe { std::slice::from_raw_parts(data, size as usize) };
                        self.subtitles
                            .packet(info.pts, info.duration, bytes, ass != 0);
                    }
                }
                _ => unreachable!("invalid event from FFmpeg shim"),
            }
        }
    }

    /// Pack Y and interleaved UV for GPU conversion. Values 1, 2 and 3 indicate
    /// 8-bit, little-endian 10-bit and P010 respectively.
    #[doc(hidden)]
    pub fn upload_planes(
        &mut self,
        dst: &mut Vec<u8>,
        width: i32,
        height: i32,
    ) -> Result<i32, Error> {
        let bytes =
            ffmpeg(unsafe { ffi::vp_planes(self.pointer(), ptr::null_mut(), 0, width, height) })?;
        if bytes == 0 {
            return Ok(0);
        }
        let (w, h) = (width as u64, height as u64);
        let size = (w * h + 2 * w.div_ceil(2) * h.div_ceil(2)) * bytes as u64;
        let size = usize::try_from(size).map_err(|_| Error::InvalidFrame)?;
        dst.try_reserve(size.saturating_sub(dst.len()))
            .map_err(|_| Error::InvalidFrame)?;
        dst.resize(size, 0);
        ffmpeg(unsafe {
            ffi::vp_planes(self.pointer(), dst.as_mut_ptr(), dst.len(), width, height)
        })
    }

    /// The Vulkan decode image for the current frame, if hardware Vulkan decoding is active.
    #[doc(hidden)]
    pub fn vulkan_frame(&mut self) -> Result<Option<crate::VulkanFrame>, Error> {
        let mut frame = crate::VulkanFrame::default();
        Ok(
            if ffmpeg(unsafe { ffi::vp_vulkan_frame(self.pointer(), &mut frame) })? != 0 {
                Some(frame)
            } else {
                None
            },
        )
    }

    /// Retain the current AVFrame as a raw handle until [`Decoder::free_frame`].
    #[doc(hidden)]
    pub fn retain_frame(&mut self) -> Result<usize, Error> {
        let retained = unsafe { ffi::vp_retain_frame(self.pointer()) } as usize;
        if retained == 0 {
            Err(Error::Hardware("could not retain the decoded frame"))
        } else {
            Ok(retained)
        }
    }

    /// Release a handle returned by [`Decoder::retain_frame`].
    ///
    /// # Safety
    ///
    /// `frame` must be a live handle returned by [`Decoder::retain_frame`] that
    /// has not been freed yet.
    #[doc(hidden)]
    pub unsafe fn free_frame(frame: usize) {
        unsafe { ffi::vp_free_frame(frame as *mut c_void) };
    }

    #[doc(hidden)]
    pub fn vulkan_release(&mut self, value: u64) {
        unsafe { ffi::vp_vulkan_release(self.pointer(), value) };
    }

    #[cfg(target_os = "linux")]
    #[doc(hidden)]
    pub fn dma_buf_export(&mut self) -> Option<crate::DmaBufExport> {
        let mut frame = crate::DmaBufFrame::default();
        let mapped = unsafe { ffi::vp_dma_buf_export(self.pointer(), &mut frame) };
        if mapped.is_null() {
            None
        } else {
            Some(crate::DmaBufExport {
                frame,
                mapping: mapped as usize,
            })
        }
    }

    #[cfg(windows)]
    #[doc(hidden)]
    pub fn d3d12_frame(&mut self, device: usize) -> Option<crate::D3d12Frame> {
        let mut frame = crate::D3d12Frame::default();
        let same_device = unsafe { ffi::vp_d3d12_frame(self.pointer(), device, &mut frame) };
        (same_device != 0).then_some(frame)
    }

    #[cfg(windows)]
    #[doc(hidden)]
    pub fn d3d11_shared_frame(&mut self) -> Option<crate::D3d11SharedFrame> {
        let mut frame = crate::D3d11SharedFrame::default();
        let ok = unsafe { ffi::vp_d3d11_shared_frame(self.pointer(), &mut frame) };
        (ok != 0).then_some(frame)
    }

    /// Write the current video event to a target without selecting a device.
    pub fn output(&mut self, target: VideoTarget<'_>) -> Result<(), Error> {
        match target {
            VideoTarget::Native(import) => {
                let frame = unsafe { ffi::vp_native_frame(self.pointer()) };
                if frame.is_null() {
                    return Err(Error::InvalidFrame);
                }
                import(frame)
            }
            VideoTarget::Rgba {
                pixels,
                stride,
                width,
                height,
            } => self.rgba(pixels, stride, width, height).map(|_| ()),
        }
    }

    fn rgba(
        &mut self,
        destination: &mut [u8],
        stride: i32,
        width: i32,
        height: i32,
    ) -> Result<i32, Error> {
        if width <= 0
            || height <= 0
            || stride / 4 < width
            || (stride as usize)
                .checked_mul(height as usize)
                .is_none_or(|size| size > destination.len())
        {
            return Err(Error::InvalidFrame);
        }
        ffmpeg(unsafe {
            ffi::vp_rgba(
                self.pointer(),
                destination.as_mut_ptr(),
                stride,
                width,
                height,
            )
        })
    }

    /// Convert the current audio event to interleaved 48 kHz stereo samples.
    /// Pass zero capacity to query an upper bound in stereo frames. Each frame
    /// needs two floats in `output`. Set `flush` at end of stream to drain the resampler.
    pub fn audio(&mut self, output: &mut [f32], capacity: i32, flush: bool) -> Result<i32, Error> {
        self.audio_at_rate(output, capacity, flush, 48_000)
    }

    /// Convert directly to the output device rate. Use the same rate for the
    /// capacity query, conversion and drain calls throughout a playback session.
    pub fn audio_at_rate(
        &mut self,
        output: &mut [f32],
        capacity: i32,
        flush: bool,
        rate: u32,
    ) -> Result<i32, Error> {
        self.audio_interleaved(output, capacity, flush, rate, 2)
    }

    /// Resample and remix into FFmpeg's standard stereo, 5.1 or 7.1 order.
    pub fn audio_interleaved(
        &mut self,
        output: &mut [f32],
        capacity: i32,
        flush: bool,
        rate: u32,
        channels: usize,
    ) -> Result<i32, Error> {
        if !matches!(channels, 2 | 6 | 8) {
            return Err(Error::Configuration("unsupported channel layout"));
        }
        if rate == 0 || rate > i32::MAX as u32 {
            return Err(Error::Configuration("invalid audio output rate"));
        }
        if capacity < 0 || capacity as usize > output.len() / channels {
            return Err(Error::Configuration(
                "audio capacity exceeds the output buffer",
            ));
        }
        let pointer = if capacity == 0 {
            ptr::null_mut()
        } else {
            output.as_mut_ptr()
        };
        ffmpeg(unsafe {
            ffi::vp_audio(
                self.pointer(),
                pointer,
                capacity,
                flush.into(),
                rate as i32,
                channels as i32,
            )
        })
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { ffi::vp_close(self.pointer()) };
    }
}

/// Owned reference to an FFmpeg AVHWDeviceContext.
pub struct DecodeDevice {
    raw: *mut c_void,
    shared_vulkan: bool,
}

impl DecodeDevice {
    /// The type of the underlying FFmpeg hardware context.
    pub fn backend(&self) -> Option<crate::HardwareBackend> {
        let kind = unsafe { ffi::vp_device_type(self.raw) };
        crate::HardwareBackend::ALL
            .into_iter()
            .find(|&backend| backend as i32 == kind)
    }

    /// Retain an application-provided FFmpeg device for any backend.
    ///
    /// # Safety
    /// Pass a live AVBufferRef to an initialized AVHWDeviceContext from the
    /// same FFmpeg library. Keep any externally owned resources alive and
    /// synchronized until the decoder and all retained frames are released.
    pub unsafe fn from_ffmpeg(device: NonNull<c_void>) -> Result<Self, Error> {
        let raw = unsafe { ffi::vp_device_ref(device.as_ptr()) };
        if raw.is_null() {
            return Err(Error::Hardware("could not retain FFmpeg device"));
        }
        Ok(Self {
            raw,
            shared_vulkan: false,
        })
    }

    /// Open one FFmpeg device. Pass a backend-specific device name or None for its default.
    pub fn open(backend: crate::HardwareBackend, name: Option<&CStr>) -> Result<Self, Error> {
        Self::create(backend, name, None, 0)
    }

    /// # Safety
    /// Keep the Vulkan objects and extension pointers alive and serialize queue access
    /// until all decoders and retained frames using this device are dropped.
    #[doc(hidden)]
    pub unsafe fn vulkan(config: &crate::VulkanConfig) -> Result<Self, Error> {
        Self::create(crate::HardwareBackend::Vulkan, None, Some(config), 0)
    }

    #[cfg(windows)]
    /// # Safety
    /// The handle must point to a live ID3D12Device.
    #[doc(hidden)]
    pub unsafe fn d3d12(handle: usize) -> Result<Self, Error> {
        Self::create(crate::HardwareBackend::D3d12, None, None, handle)
    }

    fn create(
        backend: crate::HardwareBackend,
        name: Option<&CStr>,
        vk: Option<&crate::VulkanConfig>,
        dx: usize,
    ) -> Result<Self, Error> {
        let mut raw = ptr::null_mut();
        ffmpeg(unsafe {
            ffi::vp_device_create(
                &mut raw,
                backend as i32,
                name.map_or(ptr::null(), CStr::as_ptr),
                vk.map_or(ptr::null(), ptr::from_ref),
                dx,
            )
        })?;
        Ok(Self {
            raw,
            shared_vulkan: vk.is_some(),
        })
    }
}

impl Drop for DecodeDevice {
    fn drop(&mut self) {
        unsafe { ffi::vp_device_free(&mut self.raw) }
    }
}

#[cfg(target_os = "linux")]
/// Retains a DMA-BUF mapping until the renderer releases it.
pub struct DmaBufExport {
    /// Plane layout and file descriptor borrowed from the mapping.
    pub frame: crate::DmaBufFrame,
    mapping: usize,
}

#[cfg(target_os = "linux")]
impl Drop for DmaBufExport {
    fn drop(&mut self) {
        unsafe { ffi::vp_free_frame(self.mapping as *mut c_void) };
    }
}

static FFMPEG_INIT: OnceLock<i32> = OnceLock::new();

/// Fetch a bounded UTF-8 HLS playlist using the same HTTP options and
/// cancellation token as the demuxer.
pub fn read_hls_manifest(source: &Path, options: &InputOptions) -> Result<String, Error> {
    let token = &options.cancellation;
    let source = media_source(source)?;
    let pairs = option_pairs(options)?;
    let names: Vec<*const c_char> = pairs.iter().map(|(name, _)| name.as_ptr()).collect();
    let values: Vec<*const c_char> = pairs.iter().map(|(_, value)| value.as_ptr()).collect();

    ffmpeg(*FFMPEG_INIT.get_or_init(|| unsafe { ffi::vp_init(ffmpeg_log::SINK) }))?;

    let mut data = vec![0; 2 * 1024 * 1024 + 1];
    // SAFETY: the synchronous read borrows all strings and the cancellation
    // flag until AVIO is closed. The output capacity fits in an i32.
    let n = ffmpeg(unsafe {
        ffi::vp_manifest(
            source.as_ptr(),
            names.as_ptr(),
            values.as_ptr(),
            pairs.len(),
            token
                .as_ref()
                .map(|_| cancelled as extern "C" fn(*mut c_void) -> i32),
            token.as_ref().map_or(ptr::null_mut(), |t| {
                std::sync::Arc::as_ptr(&t.0).cast_mut().cast()
            }),
            data.as_mut_ptr(),
            data.len() as i32,
        )
    })?;
    data.truncate(n as usize);
    String::from_utf8(data).map_err(|_| Error::Configuration("invalid HLS playlist encoding"))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "VIDEO_PLAYER_AUDIO_FILE must contain video and exactly one second of 44.1 kHz PCM"]
    fn resamples_directly_to_requested_output_rate() {
        let path = std::env::var("VIDEO_PLAYER_AUDIO_FILE").unwrap();
        for rate in [44_100, 48_000, 96_000] {
            let (mut decoder, _, _) = crate::MediaInput::open(&path).unwrap().into_parts();
            decoder.start(true, None).unwrap();
            let mut total = 0;
            loop {
                let flush = match decoder.next().unwrap() {
                    FrameEvent::Video(_) => continue,
                    FrameEvent::Audio(_) => false,
                    FrameEvent::EndOfStream => true,
                };
                let capacity = decoder.audio_at_rate(&mut [], 0, flush, rate).unwrap();
                let mut samples = vec![0.; capacity as usize * 2];
                total += decoder
                    .audio_at_rate(&mut samples, capacity, flush, rate)
                    .unwrap();
                if flush {
                    break;
                }
            }
            assert_eq!(total, rate as i32);
        }
    }

    #[test]
    fn software_frame_replays_into_native_and_rgba_targets() {
        let path = std::env::temp_dir().join(format!("video-player-{}.y4m", std::process::id()));
        let mut data = b"YUV4MPEG2 W32 H16 F25:1 Ip A1:1 C420jpeg\nFRAME\n".to_vec();
        data.extend([235; 32 * 16]);
        data.extend([128; 32 * 8]);
        std::fs::write(&path, data).unwrap();
        let input = crate::MediaInput::open(&path).unwrap();
        assert!(input.capabilities().software);
        let (mut decoder, _, _) = input.into_parts();
        assert!(matches!(
            decoder.audio(&mut [0.0; 1], 1, true),
            Err(Error::Configuration(_))
        ));
        assert!(matches!(
            decoder.audio(&mut [], -1, true),
            Err(Error::Configuration(_))
        ));
        for attempt in 0..2 {
            decoder.start(false, None).unwrap();
            decoder.begin_first_frame();
            assert!(matches!(decoder.next().unwrap(), FrameEvent::Video(_)));
            decoder
                .output(VideoTarget::Native(&mut |frame| {
                    assert!(!frame.is_null());
                    Ok(())
                }))
                .unwrap();
            let mut pixels = [0; 128 * 16 + 64];
            fn target(pixels: &mut [u8]) -> VideoTarget<'_> {
                VideoTarget::Rgba {
                    pixels,
                    stride: 128,
                    width: 32,
                    height: 16,
                }
            }
            assert!(decoder.output(target(&mut [0; 16])).is_err());
            decoder.output(target(&mut pixels)).unwrap();
            assert!(pixels[..4].iter().all(|&v| v >= 250));
            if attempt == 0 {
                decoder.reset();
            } else {
                decoder.commit_first_frame();
                assert!(matches!(decoder.next().unwrap(), FrameEvent::EndOfStream));
            }
        }
        drop(decoder);
        std::fs::remove_file(path).unwrap();
    }
}
