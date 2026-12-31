use std::ffi::{c_char, c_int, c_void};

// FFERRTAG values returned by the decoder shim.
pub(crate) const HARDWARE_UNAVAILABLE: c_int = -i32::from_le_bytes(*b"VPHW");
pub(crate) const VAAPI_AV1_UNAVAILABLE: c_int = -i32::from_le_bytes(*b"VPA1");
pub(crate) const FIRST_FRAME_LIMIT: c_int = -i32::from_le_bytes(*b"VPFL");

#[repr(C)]
/// Borrowed Vulkan handles and extensions supplied by the renderer.
pub struct VulkanConfig {
    /// Vulkan instance handle.
    pub instance: usize,
    /// Physical device used by both graphics and video queues.
    pub physical: usize,
    /// Logical device handle.
    pub device: usize,
    /// Address of vkGetInstanceProcAddr.
    pub get_proc_addr: usize,
    /// Array of enabled instance extension names.
    pub instance_extensions: *const *const c_char,
    /// Array of enabled device extension names.
    pub device_extensions: *const *const c_char,
    /// Number of instance extension names.
    pub instance_count: c_int,
    /// Number of device extension names.
    pub device_count: c_int,
    /// Graphics queue family index.
    pub graphics: u32,
    /// Video decode queue family index.
    pub video: u32,
    /// Queue capability flags for the graphics family.
    pub graphics_flags: u32,
    /// Queue capability flags for the decode family.
    pub video_flags: u32,
    /// Video codec operation flags for the decode family.
    pub video_codecs: u32,
}

#[derive(Default)]
#[repr(C)]
/// Borrowed image and synchronization state for the current Vulkan frame.
pub struct VulkanFrame {
    /// VkImage handle owned by FFmpeg.
    pub image: u64,
    /// Timeline semaphore shared with the decoder.
    pub semaphore: u64,
    /// Semaphore value to wait for before sampling.
    pub value: u64,
    /// Current VkImageLayout value.
    pub layout: u32,
    /// Current queue family owner.
    pub family: u32,
    /// Allocated image width in pixels.
    pub width: u32,
    /// Allocated image height in pixels.
    pub height: u32,
    /// VkFormat of the image.
    pub format: u32,
}

#[derive(Clone, Copy, Default)]
#[repr(C)]
/// Dimensions, color metadata and timing of the current decoded video frame.
pub struct FrameInfo {
    /// Decoded width in pixels before cropping.
    pub width: i32,
    /// Decoded height in pixels before cropping.
    pub height: i32,
    /// Pixels to discard from the left edge.
    pub crop_left: i32,
    /// Rows to discard from the top edge.
    pub crop_top: i32,
    /// Pixels to discard from the right edge.
    pub crop_right: i32,
    /// Rows to discard from the bottom edge.
    pub crop_bottom: i32,
    /// Nonzero for full-range color samples.
    pub full_range: i32,
    /// FFmpeg AVColorSpace value identifying the color conversion matrix.
    pub matrix: i32,
    /// Presentation timestamp in microseconds, or `i64::MIN` if unavailable.
    pub pts: i64,
    /// Frame duration in microseconds, or zero if unknown.
    pub duration: i64,
    /// Sample aspect ratio numerator, zero if unknown.
    pub sar_num: i32,
    /// Sample aspect ratio denominator.
    pub sar_den: i32,
    /// Clockwise display rotation in degrees (quarter turns only).
    pub rotation: i32,
    /// FFmpeg AVColorPrimaries.
    pub primaries: i32,
    /// FFmpeg AVColorTransferCharacteristic.
    pub transfer: i32,
    /// Horizontal reflection after rotation.
    pub mirrored: i32,
    /// Source mastering and content light levels.
    pub hdr: HdrMetadata,
    /// 0 progressive, 1 top field first, 2 bottom field first.
    pub field: i32,
}

/// HDR10 static metadata. Absent fields are zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct HdrMetadata {
    /// Red, green and blue xy pairs in units of 0.00002.
    pub primaries: [[u32; 2]; 3],
    /// White xy in units of 0.00002.
    pub white: [u32; 2],
    /// Minimum mastering luminance in 0.0001 cd/m².
    pub min_luma: u32,
    /// Maximum mastering luminance in 0.0001 cd/m².
    pub max_luma: u32,
    /// Maximum content light level in cd/m².
    pub max_cll: u32,
    /// Maximum frame average light level in cd/m².
    pub max_fall: u32,
}

#[cfg(target_os = "linux")]
#[derive(Default)]
#[repr(C)]
/// Linux DRM PRIME image backed by up to four exported objects.
pub struct DmaBufFrame {
    /// Allocation width in pixels.
    pub width: u32,
    /// Allocation height in pixels.
    pub height: u32,
    /// Nonzero for P010 samples.
    pub ten_bit: u32,
    /// Number of valid plane offsets and pitches.
    pub plane_count: u32,
    /// Borrowed file descriptor for the backing object.
    pub fds: [c_int; 4],
    /// Backing object size in bytes.
    pub sizes: [u64; 4],
    /// DRM format modifier for the image layout.
    pub modifier: u64,
    /// Byte offset of each plane in the object.
    pub offsets: [u64; 4],
    /// Row stride in bytes for each plane.
    pub pitches: [u64; 4],
    /// Object index for each memory plane.
    pub objects: [u32; 4],
    /// Valid entries in fds and sizes.
    pub object_count: u32,
    /// Original VA surface identifier for lifetime checks.
    pub surface: usize,
}

#[cfg(windows)]
#[derive(Default)]
#[repr(C)]
/// Borrowed D3D12 decode surface.
pub struct D3d12Frame {
    /// Pointer to the ID3D12Resource owned by FFmpeg.
    pub texture: usize,
    /// Array slice holding the decoded image.
    pub layer: u32,
}

#[cfg(windows)]
#[derive(Default)]
#[repr(C)]
/// D3D11 decode surface copied into a shared NT-handle texture for DX12 import.
pub struct D3d11SharedFrame {
    /// Shared NT HANDLE owned by the decoder until reset.
    pub handle: usize,
    /// Texture width in pixels.
    pub width: u32,
    /// Texture height in pixels.
    pub height: u32,
    /// Nonzero for P010 samples.
    pub ten_bit: u32,
}

#[derive(Default)]
#[repr(C)]
pub struct MediaInfo {
    pub codec: *const c_char,
    pub profile: *const c_char,
    pub width: c_int,
    pub height: c_int,
    pub methods: std::ffi::c_uint,
    pub index: i32,
    pub sar_num: i32,
    pub sar_den: i32,
    pub rotation: i32,
    pub mirrored: i32,
    pub fps_num: i32,
    pub fps_den: i32,
    pub bit_rate: i64,
    pub title: *const c_char,
    pub primaries: *const c_char,
    pub transfer: *const c_char,
    pub matrix: *const c_char,
    pub range: *const c_char,
    pub tracks: u32,
    pub chapters: u32,
}

#[derive(Default)]
#[repr(C)]
pub(crate) struct TrackInfo {
    pub kind: *const c_char,
    pub codec: *const c_char,
    pub title: *const c_char,
    pub language: *const c_char,
    pub channels: i32,
    pub sample_rate: i32,
    pub preferred: i32,
    pub selectable: i32,
}

#[derive(Clone, Copy, Default)]
#[repr(C)]
/// Raw input totals sampled by the playback meter.
pub struct InputCounters {
    /// Compressed bytes read from the video stream.
    pub video_packet_bytes: u64,
    /// Compressed bytes read from the selected audio stream.
    pub audio_packet_bytes: u64,
    /// Bytes read by the main I/O context, negative if unavailable.
    pub io_bytes_read: i64,
    /// Elapsed microseconds in av_read_frame.
    pub demux_us: u64,
    /// Elapsed microseconds sending packets and receiving frames.
    pub decode_us: u64,
    /// Compressed bytes queued.
    pub cached_bytes: u64,
}

unsafe extern "C" {
    pub fn vp_init(log_sink: Option<extern "C" fn(c_int, *const c_char)>) -> c_int;
    pub fn vp_manifest(
        source: *const c_char,
        names: *const *const c_char,
        values: *const *const c_char,
        count: usize,
        cancelled: Option<extern "C" fn(*mut c_void) -> c_int>,
        opaque: *mut c_void,
        dst: *mut u8,
        capacity: i32,
    ) -> i32;
    pub fn vp_probe(
        out: *mut *mut c_void,
        source: *const c_char,
        names: *const *const c_char,
        values: *const *const c_char,
        count: usize,
        video_index: i32,
        audio_index: i32,
        subtitle_index: i32,
        cancelled: Option<extern "C" fn(*mut c_void) -> c_int>,
        opaque: *mut c_void,
    ) -> c_int;
    pub fn vp_external_ass(decoder: *mut c_void, data: *mut u8, size: i32) -> i32;
    pub fn vp_has_overlay(decoder: *mut c_void, external: i32) -> i32;
    pub fn vp_overlay(
        decoder: *mut c_void,
        external: i32,
        pts: i64,
        w: i32,
        h: i32,
        pixels: *mut u8,
    ) -> i32;
    pub fn vp_subtitle(decoder: *const c_void, size: *mut i32, ass: *mut i32) -> *const u8;
    pub fn vp_audio_index(decoder: *const c_void) -> i32;
    pub fn vp_input_error(decoder: *const c_void) -> i32;
    pub fn vp_can_seek(decoder: *const c_void) -> i32;
    pub fn vp_select_track(decoder: *mut c_void, slot: i32, index: i32, position: i64) -> i32;
    pub fn vp_track(decoder: *const c_void, index: u32, info: *mut TrackInfo);
    pub fn vp_chapter(
        decoder: *const c_void,
        index: u32,
        start: *mut i64,
        end: *mut i64,
    ) -> *const c_char;
    pub fn vp_media_info(decoder: *const c_void, info: *mut MediaInfo);
    pub fn vp_device_create(
        out: *mut *mut c_void,
        backend: c_int,
        name: *const c_char,
        vulkan: *const VulkanConfig,
        d3d12: usize,
    ) -> c_int;
    pub fn vp_device_type(device: *const c_void) -> c_int;
    pub fn vp_device_ref(device: *const c_void) -> *mut c_void;
    pub fn vp_device_free(device: *mut *mut c_void);
    pub fn vp_start(
        decoder: *mut c_void,
        audio: c_int,
        device: *mut c_void,
        shared_vulkan: c_int,
    ) -> c_int;
    pub fn vp_close(decoder: *mut c_void);
    pub fn vp_reset(decoder: *mut c_void);
    pub fn vp_begin_first_frame(decoder: *mut c_void);
    pub fn vp_commit_first_frame(decoder: *mut c_void);
    pub fn vp_has_audio(decoder: *const c_void) -> c_int;
    pub fn vp_prefetch(decoder: *mut c_void, target: u64);
    pub fn vp_input_counters(decoder: *const c_void, counters: *mut InputCounters);
    pub fn vp_duration(decoder: *const c_void) -> i64;
    pub fn vp_seek(decoder: *mut c_void, position: i64) -> c_int;
    pub fn vp_next(decoder: *mut c_void, info: *mut FrameInfo) -> c_int;
    pub fn vp_vulkan_frame(decoder: *const c_void, frame: *mut VulkanFrame) -> c_int;
    pub fn vp_native_frame(decoder: *const c_void) -> *const c_void;
    pub fn vp_retain_frame(decoder: *const c_void) -> *mut c_void;
    pub fn vp_free_frame(frame: *mut c_void);
    pub fn vp_vulkan_release(decoder: *mut c_void, value: u64);
    #[cfg(target_os = "linux")]
    pub fn vp_dma_buf_export(decoder: *const c_void, frame: *mut DmaBufFrame) -> *mut c_void;
    #[cfg(windows)]
    pub fn vp_d3d12_frame(decoder: *const c_void, device: usize, frame: *mut D3d12Frame) -> c_int;
    #[cfg(windows)]
    pub fn vp_d3d11_shared_frame(decoder: *mut c_void, frame: *mut D3d11SharedFrame) -> c_int;
    pub fn vp_planes(
        decoder: *mut c_void,
        data: *mut u8,
        size: usize,
        width: i32,
        height: i32,
    ) -> c_int;
    pub fn vp_rgba(
        decoder: *mut c_void,
        destination: *mut u8,
        stride: c_int,
        width: c_int,
        height: c_int,
    ) -> c_int;
    pub fn vp_audio(
        decoder: *mut c_void,
        output: *mut f32,
        capacity: c_int,
        flush: c_int,
        output_rate: c_int,
        channels: c_int,
    ) -> c_int;
    pub fn vp_error(code: c_int, output: *mut c_char, size: usize);
}
