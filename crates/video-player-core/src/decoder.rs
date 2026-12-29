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
    EndOfStream,
    Video(crate::FrameInfo),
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

/// An open FFmpeg demuxer and decoder context.
pub struct Decoder(NonNull<c_void>);

impl Decoder {
    /// Open and probe a local file or FFmpeg URL.
    pub fn open(source: &Path, options: &InputOptions) -> Result<Self, Error> {
        let source = media_source(source)?;
        let pairs = option_pairs(options)?;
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
        Ok(Self(
            NonNull::new(native).expect("FFmpeg probe returned an open demuxer"),
        ))
    }

    fn pointer(&self) -> *mut c_void {
        self.0.as_ptr()
    }

    /// Stream metadata gathered while probing the input.
    pub(crate) fn metadata(&self) -> crate::media::StreamMetadata {
        let mut info = ffi::MediaInfo::default();
        unsafe { ffi::vp_media_info(self.pointer(), &mut info) };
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
        crate::media::StreamMetadata {
            methods: info.methods,
            video: crate::VideoStreamInfo {
                codec: string(info.codec).unwrap_or_else(|| "unknown".into()),
                profile: string(info.profile),
                dimensions,
            },
        }
    }

    pub fn duration(&self) -> Option<Duration> {
        let micros = unsafe { ffi::vp_duration(self.pointer()) };
        u64::try_from(micros).ok().map(Duration::from_micros)
    }

    pub fn input_counters(&self) -> InputCounters {
        let mut counters = InputCounters::default();
        unsafe { ffi::vp_input_counters(self.pointer(), &mut counters) };
        counters
    }

    pub fn has_audio(&self) -> bool {
        unsafe { ffi::vp_has_audio(self.pointer()) != 0 }
    }

    /// Start decoding with the selected hardware configuration.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        &mut self,
        audio: bool,
        strict: bool,
        vulkan: Option<&crate::VulkanConfig>,
        platform: i32,
        vaapi_device: Option<&CStr>,
        d3d12_device: usize,
    ) -> Result<(), Error> {
        ffmpeg(unsafe {
            ffi::vp_start(
                self.pointer(),
                audio.into(),
                strict.into(),
                vulkan.map_or(ptr::null(), ptr::from_ref),
                platform,
                vaapi_device.map_or(ptr::null(), |name| name.as_ptr()),
                d3d12_device,
            )
        })?;
        Ok(())
    }

    pub fn reset(&mut self) {
        unsafe { ffi::vp_reset(self.pointer()) };
    }

    pub fn begin_first_frame(&mut self) {
        unsafe { ffi::vp_begin_first_frame(self.pointer()) };
    }

    pub fn commit_first_frame(&mut self) {
        unsafe { ffi::vp_commit_first_frame(self.pointer()) };
    }

    pub fn seek(&mut self, position: Duration) -> Result<(), Error> {
        let micros = i64::try_from(position.as_micros())
            .map_err(|_| Error::Configuration("seek position exceeds timestamp range"))?;
        ffmpeg(unsafe { ffi::vp_seek(self.pointer(), micros) })?;
        Ok(())
    }

    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<FrameEvent, Error> {
        let mut info = crate::FrameInfo::default();
        Ok(
            match ffmpeg(unsafe { ffi::vp_next(self.pointer(), &mut info) })? {
                0 => FrameEvent::EndOfStream,
                1 => FrameEvent::Video(info),
                2 => FrameEvent::Audio(info.pts),
                _ => unreachable!("invalid event from FFmpeg shim"),
            },
        )
    }

    /// The Vulkan decode image for the current frame, if hardware Vulkan decoding is active.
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
    pub fn retain_frame(&mut self) -> Result<usize, Error> {
        let retained = unsafe { ffi::vp_retain_frame(self.pointer()) } as usize;
        if retained == 0 {
            Err(Error::Hardware("could not retain the decoded Vulkan frame"))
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
    pub unsafe fn free_frame(frame: usize) {
        unsafe { ffi::vp_free_frame(frame as *mut c_void) };
    }

    pub fn vulkan_release(&mut self, value: u64) {
        unsafe { ffi::vp_vulkan_release(self.pointer(), value) };
    }

    #[cfg(target_os = "linux")]
    pub fn vaapi_export(&mut self) -> Option<crate::VaapiExport> {
        let mut frame = crate::DmaBufFrame::default();
        let mapped = unsafe { ffi::vp_vaapi_export(self.pointer(), &mut frame) };
        if mapped.is_null() {
            None
        } else {
            Some(crate::VaapiExport {
                frame,
                mapping: mapped as usize,
            })
        }
    }

    #[cfg(windows)]
    pub fn d3d12_frame(&mut self, device: usize) -> Option<crate::D3d12Frame> {
        let mut frame = crate::D3d12Frame::default();
        let same_device = unsafe { ffi::vp_d3d12_frame(self.pointer(), device, &mut frame) };
        (same_device != 0).then_some(frame)
    }

    pub fn rgba(
        &mut self,
        destination: &mut [u8],
        stride: i32,
        width: i32,
        height: i32,
    ) -> Result<i32, Error> {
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

    /// Query how many interleaved stereo samples can be written, or pass a slice
    /// to receive them.
    pub fn audio(&mut self, output: &mut [f32], capacity: i32, flush: bool) -> Result<i32, Error> {
        let pointer = if capacity == 0 {
            ptr::null_mut()
        } else {
            output.as_mut_ptr()
        };
        ffmpeg(unsafe { ffi::vp_audio(self.pointer(), pointer, capacity, flush.into()) })
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { ffi::vp_close(self.pointer()) };
    }
}

/// Whether a hardware backend is available on this platform.
pub fn platform_available(platform: i32, device: Option<&CStr>) -> bool {
    #[cfg(any(target_os = "linux", windows))]
    {
        unsafe {
            ffi::vp_platform_available(platform, device.map_or(ptr::null(), |d| d.as_ptr())) != 0
        }
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = (platform, device);
        false
    }
}

#[cfg(target_os = "linux")]
pub struct VaapiExport {
    pub frame: crate::DmaBufFrame,
    mapping: usize,
}

#[cfg(target_os = "linux")]
impl Drop for VaapiExport {
    fn drop(&mut self) {
        unsafe { ffi::vp_free_frame(self.mapping as *mut c_void) };
    }
}
