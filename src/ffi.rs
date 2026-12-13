use std::ffi::{c_char, c_int, c_void};

// FFERRTAG values returned by the decoder shim.
pub(crate) const HARDWARE_UNAVAILABLE: c_int = -i32::from_le_bytes(*b"VPHW");
pub(crate) const VAAPI_AV1_UNAVAILABLE: c_int = -i32::from_le_bytes(*b"VPA1");
pub(crate) const FIRST_FRAME_LIMIT: c_int = -i32::from_le_bytes(*b"VPFL");

#[repr(C)]
pub(crate) struct VulkanConfig {
    pub instance: usize,
    pub physical: usize,
    pub device: usize,
    pub get_proc_addr: usize,
    pub instance_extensions: *const *const c_char,
    pub device_extensions: *const *const c_char,
    pub instance_count: c_int,
    pub device_count: c_int,
    pub graphics: u32,
    pub video: u32,
    pub graphics_flags: u32,
    pub video_flags: u32,
    pub video_codecs: u32,
}

#[derive(Default)]
#[repr(C)]
pub(crate) struct VulkanFrame {
    pub image: u64,
    pub semaphore: u64,
    pub value: u64,
    pub layout: u32,
    pub family: u32,
    pub width: u32,
    pub height: u32,
    pub format: u32,
}

#[derive(Clone, Copy, Default)]
#[repr(C)]
pub(crate) struct FrameInfo {
    pub width: i32,
    pub height: i32,
    pub crop_left: i32,
    pub crop_top: i32,
    pub crop_right: i32,
    pub crop_bottom: i32,
    pub full_range: i32,
    pub matrix: i32,
    pub pts: i64,
    pub duration: i64,
}

#[cfg(target_os = "linux")]
#[derive(Default)]
#[repr(C)]
pub(crate) struct DmaBufFrame {
    pub width: u32,
    pub height: u32,
    pub ten_bit: u32,
    pub plane_count: u32,
    pub fd: c_int,
    pub size: u64,
    pub modifier: u64,
    pub offsets: [u64; 4],
    pub pitches: [u64; 4],
}

#[cfg(windows)]
#[derive(Default)]
#[repr(C)]
pub(crate) struct D3d12Frame {
    pub texture: usize,
    pub layer: u32,
}

#[derive(Default)]
#[repr(C)]
pub(crate) struct MediaInfo {
    pub codec: *const c_char,
    pub profile: *const c_char,
    pub width: c_int,
    pub height: c_int,
    pub methods: std::ffi::c_uint,
}

#[derive(Clone, Copy, Default)]
#[repr(C)]
pub(crate) struct InputCounters {
    pub video_packet_bytes: u64,
    pub audio_packet_bytes: u64,
    pub io_bytes_read: i64,
}

unsafe extern "C" {
    pub fn vp_init(log_sink: Option<extern "C" fn(c_int, *const c_char)>) -> c_int;
    pub fn vp_probe(
        out: *mut *mut c_void,
        source: *const c_char,
        names: *const *const c_char,
        values: *const *const c_char,
        count: usize,
    ) -> c_int;
    pub fn vp_media_info(decoder: *const c_void, info: *mut MediaInfo);
    pub fn vp_platform_available(platform: c_int, device: *const c_char) -> c_int;
    pub fn vp_start(
        decoder: *mut c_void,
        audio: c_int,
        strict: c_int,
        vulkan: *const VulkanConfig,
        platform: c_int,
        vaapi_device: *const c_char,
        d3d12_device: usize,
    ) -> c_int;
    pub fn vp_close(decoder: *mut c_void);
    pub fn vp_reset(decoder: *mut c_void);
    pub fn vp_begin_first_frame(decoder: *mut c_void);
    pub fn vp_commit_first_frame(decoder: *mut c_void);
    pub fn vp_has_audio(decoder: *const c_void) -> c_int;
    pub fn vp_input_counters(decoder: *const c_void, counters: *mut InputCounters);
    pub fn vp_duration(decoder: *const c_void) -> i64;
    pub fn vp_seek(decoder: *mut c_void, position: i64) -> c_int;
    pub fn vp_next(decoder: *mut c_void, info: *mut FrameInfo) -> c_int;
    pub fn vp_vulkan_frame(decoder: *const c_void, frame: *mut VulkanFrame) -> c_int;
    pub fn vp_retain_frame(decoder: *const c_void) -> *mut c_void;
    pub fn vp_free_frame(frame: *mut c_void);
    pub fn vp_vulkan_release(decoder: *mut c_void, value: u64);
    #[cfg(target_os = "linux")]
    pub fn vp_vaapi_export(decoder: *const c_void, frame: *mut DmaBufFrame) -> *mut c_void;
    #[cfg(windows)]
    pub fn vp_d3d12_frame(decoder: *const c_void, device: usize, frame: *mut D3d12Frame) -> c_int;
    pub fn vp_rgba(
        decoder: *mut c_void,
        destination: *mut u8,
        stride: c_int,
        width: c_int,
        height: c_int,
    ) -> c_int;
    pub fn vp_audio(decoder: *mut c_void, output: *mut f32, capacity: c_int, flush: c_int)
    -> c_int;
    pub fn vp_error(code: c_int, output: *mut c_char, size: usize);
}
