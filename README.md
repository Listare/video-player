# video-player

Rust 播放器库。动态链接 FFmpeg 9 的 `libavformat`、`libavcodec`、`libavutil`、`libswresample` 和 `libswscale`。视频输出为可供应用采样的 wgpu RGBA8 或 RGB10A2 纹理，默认音频输出依赖 rodio 和包含 atempo 的 FFmpeg 9 `libavfilter`。

根 crate 声明 Rust 1.95 为最低版本，与 egui 依赖一致。目前支持 x86-64 Linux 和 Windows。macOS、ARM Linux 暂不支持，移动端（Android、iOS）与 Web（WASM）暂时不做。

选择同一输出名称和声道偏好的播放器和后台候选共享输出流，各自使用独立的音频队列。最后一个播放器关闭后保留输出流 5 秒，便于切换或重连。Linux 打开输出流时通过可选的 `pw-metadata` 查询 PipeWire 时钟，优先使用非零的 `clock.force-rate`，其次使用 `clock.rate`。查询失败时先尝试 48 kHz，设备不接受时回退到 CPAL 支持的配置。正常倍速下 FFmpeg 直接转换到 rodio 协商的输出采样率。独立使用 core 时可通过 `Decoder::audio_at_rate` 指定采样率，原有 `Decoder::audio` 仍输出 48 kHz。

## 工作区结构

工程按职责拆为多个 crate，根 crate `video-player` 只负责用 feature 重导出子 crate：

| crate | 说明 |
| --- | --- |
| `video-player-core` | FFmpeg shim/解码操作、输入探测、音频输出和播放公用类型，不依赖 wgpu 或窗口系统 |
| `video-player-wgpu-27` | wgpu 27 的播放器、纹理导入和 `VideoRenderer` |
| `video-player-wgpu-30` | wgpu 30 的播放器、纹理导入和 `VideoRenderer` |
| `video-player-ui` | 两个前端共用的配置、快捷键、播放控制器、事件与图标，默认只依赖 core |
| `video-player-egui` | egui 0.38.1 / egui-wgpu 0.38.1 的播放器组件、控制条与图标封装，使用 wgpu 30 |
| `video-player-iced` | iced 0.14.0 的播放器组件、控制条与图标封装，使用 wgpu 27 |

根 `video-player` 的 feature 与导出模块如下。启用任意 GUI 前端时都会提供 `video_player::ui`。

| feature | 启用的子 crate / 重导出模块 |
| --- | --- |
| `audio` | 默认启用。关闭后不链接 rodio 和 libavfilter，仍可在 core 中解码音频样本 |
| `ass` | 用 libass 渲染 ASS 字幕。需通过 pkg-config 找到 libass 开发包 |
| `icc` | 用 Little CMS 2 生成显示器校正表。需通过 pkg-config 找到 lcms2 开发包 |
| `serde` | 为续播快照实现 Serialize 和 Deserialize |
| `core` | `video-player-core`，重导出到 `video_player` 根模块 |
| `wgpu-27` | `video-player-wgpu-27`，重导出为 `video_player::wgpu27` |
| `wgpu-30` | `video-player-wgpu-30`，重导出为 `video_player::wgpu30` |
| `egui` | `video-player-egui`（同时启用 `wgpu-30`），重导出为 `video_player::egui` |
| `iced` | `video-player-iced`（同时启用 `wgpu-27`），重导出为 `video_player::iced` |
| `worker-adapters` | 为已启用的 wgpu 版本提供 `PlaybackWorker::start_on_adapters` |
| `runner` | 为已启用的 `egui` 或 `iced` 启用内置独立窗口运行器（egui 使用 winit/egui-wgpu，iced 使用设备共享 compositor） |
| `tracing` | 将 FFmpeg 和各 crate 日志转发到应用安装的 `tracing` subscriber |

wgpu 版本 crate 只为当前 GUI 库需要的 wgpu 主版本提供实现：egui 0.38.1 对应 wgpu 30，iced 0.14.0 对应 wgpu 27。两个 GUI crate 都重导出对应 wgpu crate 的播放器 API，也可以直接使用 `video_player::wgpu30` 或 `video_player::wgpu27`。库不重导出 `wgpu` / `ash` 等第三方依赖，使用相关类型时需在应用中自行添加对应版本的依赖。

## 硬解与零拷贝

`PlayerOptions` 控制输出编码、音频、音量和缓冲。手动打开时传入一个 `DecodeMethod`，失败直接返回错误。自动选择使用 `SelectionOptions::select_player` 或 `SelectionOptions::select_on_device`。选择层先尝试零拷贝，再尝试硬解回读，最后尝试软解。每次尝试都要成功渲染首帧。通过 `MediaInput::capabilities().backends()` 可枚举当前 FFmpeg 构建为该视频编码提供的 `HW_DEVICE_CTX` 后端，设备和驱动是否可用还需实际试解。

`HardwareBackend` 覆盖 FFmpeg 9 的 vdpau、cuda、vaapi、dxva2、qsv、videotoolbox、d3d11va、drm、opencl、mediacodec、vulkan、d3d12va、amf、ohcodec。部分设备类型仅用于滤镜或编码。回读依赖 FFmpeg 支持将对应硬件帧传到系统内存。wgpu 零拷贝需要下表中的互操作能力，Linux 也会尝试直接映射其他后端的 DRM PRIME 帧。没有兼容导入方式时，强制零拷贝会失败。

在 core 层用 `DecodeDevice::open(backend, name)` 创建指定设备，再调用 `decoder.start(audio, Some(&device))`。传入 `None` 使用软解。收到 `FrameEvent::Video` 后，调用 `decoder.output`，以 `VideoTarget::Native` 借用原始 AVFrame，或以 `VideoTarget::Rgba` 写入 CPU 缓冲区。应用自定义的原生导入器负责同步和帧生命周期。

| 后端 | 适用平台 | 解码帧到 wgpu 的路径 |
| --- | --- | --- |
| `Vulkan` | Linux、Windows | Vulkan 1.3 上共享同一个 Vulkan 设备。兼容的 NV12 和 P010 解码图像由 wgpu 直接采样，GPU 渲染为 RGBA |
| `Vaapi` | Linux | 通过 DMA-BUF 将兼容的 NV12 或 P010 解码表面导入 Vulkan 1.2 设备，在 GPU 上转换为 RGBA |
| `D3d11va` | Windows | 在同一适配器上将 D3D11 共享纹理导入 DX12 渲染设备 |
| `D3d12` | Windows | 与 wgpu 的 DX12 后端共享 D3D12 设备，直接采样兼容的 NV12 或 P010 解码纹理，在 GPU 上转换为 RGBA |

| 手动选择 | 行为 |
| --- | --- |
| `DecodeMethod::ZeroCopy(backend)` | 只尝试指定硬件后端的零拷贝 |
| `DecodeMethod::Readback(backend)` | 只尝试指定硬件后端的回读 |
| `DecodeMethod::Software` | 只使用软件解码 |

已有 FFmpeg 设备时可使用 `MediaInput::prepare_with_device`。自动选择的 `SelectionOptions` 分别通过 `zero_copy`、`readback`、`software` 控制允许尝试的路径，默认全部开启。`backend: Some(HardwareBackend::Vaapi)` 只过滤硬解候选，禁用软解回退还需设置 `software: false`。

`VideoFrame::path` 与 `DecodeMethod` 统一使用 `ZeroCopy(backend)`、`Readback(backend)` 和 `Software`。可用 `frame.path.is_zero_copy()` 判断像素是否始终留在 GPU。

`Player::open` 会申请适合所选后端的纹理功能。使用 `open_on_device` 时，VA-API 要求 Vulkan 设备已启用 DMA-BUF 导入、DRM modifier 和外部队列归属扩展，D3D12VA 零拷贝要求 DX12 设备。NV12 需要 `TEXTURE_FORMAT_NV12`，P010 需要 `TEXTURE_FORMAT_P010` 和 `TEXTURE_FORMAT_16BIT_NORM`。VA-API 可导入使用同一 DRM modifier 的 1 至 4 个 DMA-BUF 对象。多对象导入需要驱动支持 disjoint 绑定。提交后通过队列完成回调释放解码帧引用，同时最多保留两次未完成的转换，积压时等待最早一次提交。

### 可选的自动解码设备选择

设置 `SelectionOptions.runtime` 可在首帧选择之外启用运行时切换；`egui_player` / `iced_player` 可用 `--auto-decode` 开启，`--auto-min-fps` 调整最低帧率阈值。

- **渲染目标始终在 GUI 设备上**：输出 RGBA 纹理始终由 GUI 渲染器的 wgpu 设备/队列创建，视图迁移和上层绘制无需处理第二个纹理域。Linux 下运行器优先选择拥有已连接显示输出的 GPU 作为 GUI 设备（通过 `VK_EXT_physical_device_drm` 与 `/sys/class/drm/*/status` 判断），避免把无显示输出的独显当作渲染主设备；无法判断时回退到普通 surface adapter 顺序。
- **优先同设备零拷贝**：候选顺序是目标（GUI）GPU 零拷贝硬解 → 同 GPU 硬解回读/上传 → 其他 GPU 硬解回读/上传 → FFmpeg 软件解码/上传。目标 GPU 不支持该码流硬解时自动尝试其他显卡或软解。
- **动态性能回退**。按 `sample_window` 统计交付帧率和跳帧比例。连续三个有效窗口低于目标帧率或跳帧比例超过 10% 时，才尝试其他 GPU 或软解。暂停、空窗口或超过两倍窗口时长的采样会中断计数。每轮排名保留各路径的最佳有效成绩。
- **直播后台切换**。应用可在启用运行时切换后调用 `Player::defer_live_switches()`。当 `live_switch()` 返回计划时，在独立线程调用 `LiveSwitch::prepare`，传入重新打开直播流的函数和取消检查。原线程继续播放，若 `live_probe_kind()` 改变则取消计划。候选准备好后，暂停原播放器，在候选所在线程接管播放。若没有可用候选或准备失败，在原播放器调用 `finish_live_probe(plan_kind)`。实际解码错误仍走同步紧急回退。
- **临时负载恢复**。直播降级 30 秒后，应用通过同一接口静音复测先前较优的硬解，预热并通过完整窗口才切回。失败后按 60、120、240、300 秒退避。探测期间会额外消耗带宽和解码资源，两个直播连接的时间戳可能有偏差。此接口适用于可重复打开的直播源。
- **设备创建**：如果由应用自行创建 GUI 设备，可用 `selection.request_render_device(&adapter, &descriptor)` 申请带 VAAPI DMA-BUF / 平面视频导入能力的设备以启用同 GPU 零拷贝；已有普通 GUI 设备缺少这些特性时仍会自动回退到同 GPU 硬解回读或软解，不会报错。
- **观察状态**：`PlaybackInfo` 增加 `skipped_video_frames`、`auto_decode_switches`；`Player::decode_backend_name()` 返回当前后端描述，`Player::is_auto_decode()` 判断是否启用。

```rust,ignore
use video_player::wgpu30::{AutoDecodeOptions, PlayerRequest, SelectionOptions};

let request = PlayerRequest::new("video.mp4").selection(SelectionOptions {
    runtime: Some(AutoDecodeOptions::default()),
    ..Default::default()
});
```


## 文档

完整 API 文档统一在 `video_player` 下。默认仅启用 `audio`，生成本地文档时请启用全部 feature。

```sh
cargo doc -p video-player --all-features --no-deps --open
```

从旧版文档切换时，先执行一次 `cargo clean --doc` 清理旧的页面和搜索索引。使用 `--workspace --all-features --no-deps` 也只生成一个入口。docs.rs 已配置为启用全部 feature。

- `core` 集中展示 FFmpeg 接口、解码选项和共享类型。
- `wgpu27` 和 `wgpu30` 分别展示对应版本的播放器与渲染接口。
- `egui` 和 `iced` 展示各自的组件和运行器。它们仍然转导出对应的 wgpu 接口，文档中的类型链接会跳转到所属模块。

## 构建

- **Linux** 安装 Rust、C 编译器、pkg-config、Vulkan headers/loader、ALSA 开发包和 FFmpeg 9 动态库及开发头文件。若 FFmpeg 安装在自定义位置，设置 `PKG_CONFIG_PATH`，并确保运行时能找到对应的共享库。VA-API 还需要启用 VA-API 的 FFmpeg、对应的显卡 VA 驱动和可访问的 DRM 渲染设备。
- **Windows** 使用 MSVC Rust 工具链和 Vulkan SDK，设置 `FFMPEG_DIR` 为 FFmpeg 9 共享开发包目录，目录下应有 `include` 和含导入库的 `lib`。把含 FFmpeg DLL 的目录加入 `PATH`。D3D12 Video 需要启用 D3D12VA 的 FFmpeg 和支持相应视频格式的驱动。Vulkan SDK 提供编译所需的头文件，D3D12 Video 播放无需 Vulkan Video 扩展。

```sh
cargo check --all-targets --features "egui iced runner tracing"
cargo check --no-default-features --features "egui iced runner" --lib
cargo run --features "wgpu-30 tracing" --example play -- video.mp4
cargo run --features "wgpu-30 tracing" --example play -- "https://example.com/video.mp4"
# 开箱即用的最小运行器
cargo run --features "egui runner" --example minimal_egui -- video.mp4
cargo run --features "iced runner" --example minimal_iced -- video.mp4
# 完整示例：命令行参数、硬解策略、全屏、统计浮层等
cargo run --features "egui tracing" --example egui_player -- video.mp4
cargo run --features "iced runner tracing" --example iced_player -- video.mp4
# 自动选择解码设备/GPU，并在性能不足时回退
cargo run --features "egui tracing" --example egui_player -- --auto-decode video.mp4
cargo run --features "iced runner tracing" --example iced_player -- --auto-decode video.mp4
# 自定义控制条/自定义 UI/换源
cargo run --features "egui runner" --example customized_egui -- video.mp4
cargo run --features "iced runner" --example customized_iced -- video.mp4
cargo run --features "egui runner" --example custom_controls_egui -- video.mp4
cargo run --features "iced runner" --example custom_controls_iced -- video.mp4
cargo run --features "egui runner" --example switch_source_egui -- first.mp4 second.mp4
cargo run --features "iced runner" --example switch_source_iced -- first.mp4 second.mp4
cargo run --features "egui runner" --example refresh_source_egui -- expired.mp4 fresh.mp4
cargo run --features "iced runner" --example refresh_source_iced -- expired.mp4 fresh.mp4
# Linux
cargo run --features "wgpu-30 tracing" --example play -- video.mp4 --hw-backend vaapi --require-zero-copy
# Windows
cargo run --features "wgpu-30 tracing" --example play -- video.mp4 --hw-backend d3d12 --require-zero-copy
```

播放示例会按候选顺序试解首帧，失败后用同一个输入尝试下一项。`--hw-backend auto` 会检查能向窗口显示的适配器，先跨适配器尝试 Vulkan Video 和平台零拷贝，再尝试可回读的硬解，最后尝试软件解码。`--hw-backend` 限定参与尝试的硬解后端。`--readback` 只试硬解回读，`--require-zero-copy` 只试零拷贝，`--require-hardware` 也允许硬解后回读，`--software` 只试软件解码。默认允许在硬解候选全部失败后尝试软件解码。

`play` 示例通过 `winit` 打开窗口，使用库的 `VideoRenderer` 按宽高比显示 `VideoFrame`。`egui_player` 和 `iced_player` 使用相同的命令行参数和播放范围，并通过对应 GUI crate 的 `VideoPlayer` builder 构建：设备/解码选择、视频绘制、控制条、占位/错误/重试、初始状态、定时驱动、重绘调度和键盘快捷键都由库提供。完整示例同时启用状态/全屏/浏览器式画中画小窗（把视频视图移到新窗口，原窗口显示占位和“返回主窗口”按钮，niri 下通过 IPC 将新窗口设为浮动右下角）/统计浮层、选择 Hook、统计 Provider、自定义动作、事件日志、动态标题和自定义错误层（egui）。`minimal_egui` / `minimal_iced` 展示最短的可运行代码，其余示例展示自定义主题、文案、控件、自定义 UI 和换源/重试。三个底层/完整示例共用下面的键盘快捷键。库本身无需窗口系统。

| 按键 | 操作 |
| --- | --- |
| 空格 | 播放或暂停 |
| ↑ / ↓ | 音量增减 5% |
| `[` / `]` | 降低或提高倍速，范围 0.25×–4× |
| `0` | 恢复 1× |
| ← / → | 快退或快进 5 秒 |
| Shift + ← / → | 快退或快进 30 秒 |
| Home | 回到开头 |
| Esc | 退出 |

播放器也接受带协议的 URL。可用的协议取决于安装的 FFmpeg 构建，例如 HTTP、HTTPS 和 RTSP。网络流能否快进或快退取决于流和服务端是否支持定位。

### 输入选项与 HTTP 请求头

```sh
cargo run --features "wgpu-30 tracing" --example play -- \
  --referer 'https://example.com/watch' \
  --user-agent 'MyPlayer/1.0' \
  --header 'Authorization: Bearer TOKEN' \
  --header 'X-Client: desktop' \
  --option probesize=4194304 \
  --option reconnect=1 \
  'https://example.com/video.m3u8'
```

`--header` 可重复使用，格式为 `名称: 值`；`--option` 可重复使用，格式为 `名称=值`。通过 `--header` 显式设置的 Referer 或 User-Agent 优先于对应的独立参数。

`InputOptions::options` 里的键值对会原样传入 FFmpeg 的 `avformat_open_input`，由 FFmpeg 分发给声明该键的层：协议选项（`headers`、`user_agent`、`rw_timeout`、`reconnect`、`reconnect_streamed`、`reconnect_delay_max`）先到 URL/HTTP 层，解复用选项（`probesize`、`analyzeduration`、`fflags`、`max_delay`、`format_whitelist`）到 `AVFormatContext`。FFmpeg 会移除已消费的键，因此没有层声明的键被忽略而不会报错；同名键以最后设置的值为准。`movflags` 属于输出侧选项，本库只读，传入不会生效。解码器选项（`avcodec_open2`）和硬解设备选项（`av_hwdevice_ctx_create`）不属于这个字典，目前没有暴露。

```rust,ignore
use std::time::Duration;
use video_player::wgpu30::{InputOptions, MediaInput};

let options = InputOptions::new()
    .with_option("probesize", (4 << 20).to_string())
    .with_timeout(Duration::from_secs(10)) // rw_timeout，微秒
    .with_reconnect(true)
    .with_flag("discardcorrupt") // 追加到 fflags
    .with_user_agent("MyPlayer/1.0")
    .with_header("Authorization", "Bearer TOKEN");
let mut input = MediaInput::open_with_options("https://example.com/video.m3u8", &options)?;
```

| 封装方法 | 设置的选项 | 单位 |
| --- | --- | --- |
| `with_option` | 任意键值，其余需求都通过它传入 | 原样 |
| `with_timeout` | `rw_timeout` | 微秒，所有协议通用 |
| `with_reconnect` | `reconnect`、`reconnect_streamed` | `1` / `0` |
| `with_reconnect_delay_max` | `reconnect_delay_max` | 秒 |
| `with_probesize` | `probesize` | 字节 |
| `with_analyzeduration` | `analyzeduration` | 微秒 |
| `with_flag` | 追加 `+名称` 到 `fflags` | — |
| `with_protocol_whitelist` | `protocol_whitelist` | — |
| `with_referer`、`with_user_agent`、`with_header` | 折叠进 `headers` | — |

`referer`、`user_agent`、`headers` 三个字段折叠为一条 `headers` 选项，显式写在该字段列表里的 Referer 或 User-Agent 优先于独立参数；若 `options` 里已经有 `headers` 键，则这三个字段不再折叠，显式键生效。FFmpeg 从打开输入的第一条 HTTP 请求开始使用这些选项，重试和再次探测沿用同一个输入。

## 处理 FFmpeg 错误

`Error::Ffmpeg { code, message }` 保留 FFmpeg 原始错误码和诊断文本。`Error::ffmpeg_kind()` 提供可匹配的 Rust 枚举，涵盖无效媒体、缺少解码器或协议、HTTP 错误，以及超时、权限和连接等 I/O 错误。对于直接调用 FFmpeg 得到的返回值，也可使用 `FfmpegErrorKind::from_code`。

```rust,ignore
use std::io::ErrorKind;
use video_player::{FfmpegErrorKind, HttpErrorKind};

match error.ffmpeg_kind() {
    Some(FfmpegErrorKind::Http(HttpErrorKind::NotFound)) => show_missing_video(),
    Some(FfmpegErrorKind::Io(ErrorKind::TimedOut)) => show_timeout(),
    Some(FfmpegErrorKind::InvalidData) => show_invalid_media(),
    _ => report(error),
}
```

本地文件路径错误和已识别的硬解错误仍分别通过 `Error::Io` 和 `Error::Hardware` 返回。

## 选轨、字幕和显示

`MediaInput::video()` 和 `Player::video_info()` 提供容器标题、视频码率、帧率分数、色彩标签、像素宽高比、旋转、轨道列表和章节。轨道索引是容器内从零开始的全局索引，可用 `ffprobe -show_streams` 查看。打开时可指定 `InputOptions.video_stream`、`audio_stream`、`subtitle_stream` 或 `subtitle_file`。纯音频的 `video().index` 为 `None`，需开启音频输出，wgpu 使用一张黑色占位纹理。

```sh
cargo run --features "egui tracing" --example egui_player -- film.mkv --audio-stream 2 --subtitle-stream 3
cargo run --features "iced runner tracing" --example iced_player -- film.mp4 --subtitle-file film.srt
```

egui 在有可选项时显示「轨道」菜单，iced 将轨道列在「更多」里。菜单标记当前选择，并列出轨道索引、语言、标题、编码和音频声道数。可以切换内嵌文本和位图字幕、关闭字幕或恢复打开时加载的外挂字幕。用 `controls.with_tracks(false)` 隐藏选轨入口。

- 通过 `player.active_tracks()` 查询当前选择，调用 `player.select_track(Track::Audio(2))` 切换到全局索引 2。其他选项包括 `Track::Video(i)`、`Track::Subtitle(i)`、`Track::SubtitlesOff` 和 `Track::ExternalSubtitle`。后台线程接受 `PlaybackCommand::SelectTrack(track)`，从 `WorkerUpdate.tracks` 读取结果。
- 在可定位输入上，切换音视频轨或内嵌字幕会同步定位到当前播放位置，保留暂停状态、音量、倍速和循环设置。继续调用 `update()` 直到定位完成。切换视频轨沿用当前设备，实际解码仍取决于设备对新编码和格式的支持。未启用音频输出时不能切换音轨。
- 在不可定位的直播源上，只能切换字幕。选择内嵌字幕后从下一个匹配的字幕包开始显示。关闭字幕和恢复外挂字幕均不触发跳转。
- 切轨成功时核心发送 `PlayerEvent::TrackChanged`。GUI 通过 `PlaybackEvent::TrackChanged` 和 `PlaybackEvent::TrackChangeFailed` 报告结果。索引无效或新解码器打开失败时保留原选择。

两个高层 GUI 组件按播放时钟叠加字幕。支持 UTF-8 外挂 SRT、标准 ASS Dialogue，以及带时间戳和持续时间的内嵌 SubRip、ASS、WebVTT、MOV_TEXT 和文本包。一次选择一条字幕。启用 `ass` 后，libass 处理外挂和内嵌 ASS 的字体、样式、定位与动画，并读取容器中的 TTF 和 OTF 附件。未启用时回退为文本。FFmpeg 提供相应解码器时，可选择内嵌 PGS、DVD 和 DVB 位图字幕。可定位输入在启用内嵌字幕时从目标前 10 秒开始预读，切轨和跳转可恢复跨越目标的字幕。起点更早且未被解复用器重发的长字幕仍可能缺失。预读会增加定位耗时。

自绘界面用 `Player::subtitle_text()` 取当前文本，调用 `Player::subtitle_frame()` 获取预乘透明度的 RGBA 字幕图层，按视频显示矩形叠加。后台模式对应 `WorkerUpdate.subtitle` 和 `overlay`。底层 `play` 示例只绘制视频。

`VideoFrame.texture` 保留裁剪后的像素。自绘时使用 `VideoRect::fit_frame` 配合 `VideoRenderer::prepare`，或直接使用 `display_size()` 和 `texture_uv()`。支持非方形像素、90°、180°、270° 旋转及镜像组合。先旋转，再按 `mirrored` 水平翻转。视频显示和截图均不支持任意角度旋转。

常用的 YUV420P、YUV420P10LE、NV12 和 P010 可上传 Y、UV 平面，在 GPU 上和硬解导入帧共用转换着色器。其他软解格式回退到 swscale。着色器支持 BT.2020 原色转换、PQ 和 HLG 到 SDR 的固定曲线映射，HLG 使用 1000 nit 参考峰值。检测到隔行标记时，按首场的奇偶顺序保留对应扫描线，用相邻行插值补齐另一场，每个输入帧输出一帧。GPU 转换和 RGBA8 回退都支持此处理。通过 `PlayerOptions.output` 选择输出。10 位和 ICC 校正需要上述 GPU 平面转换路径，遇到只能通过 swscale 转 RGBA8 的输入会返回配置错误。

- `VideoOutput::Sdr8` 默认输出 RGBA8，`Sdr10` 输出 RGB10A2，两者都将 HDR 映射到 SDR。
- `VideoOutput::Passthrough10` 输出 RGB10A2，保留源原色和传递函数，跳过 SDR 映射和 ICC 校正。`VideoFrame.source_color` 提供 FFmpeg 原色和传递函数编号，`VideoFrame.hdr` 传递母版显示器原色、白点、亮度、MaxCLL 和 MaxFALL。逐帧数据优先，缺失时读取流级数据。仅支持静态元数据。应用需要选择匹配的非 sRGB HDR 显示面，并将元数据提交给平台。内置 GUI 窗口不会自动开启系统 HDR。直通模式的 PNG 截图保留源编码数值并量化到 8 位。
- 启用 `icc` 后，设置 `InputOptions.display_profile = Some(DisplayProfile::from_icc(&bytes)?)`。从可信 RGB 显示器配置生成 33³ 查找表，在 GPU 上对 SDR 色值做三线性插值。应用负责选择当前显示器对应的配置。

## 播放控制与后台集成

- `Player::set_speed` 支持 0.25× 到 4×。非原速音频用 FFmpeg 的 `atempo` 保持音高，超出 0.5× 到 2× 时串联两级。已排队的音频仍按原速消耗。`PlayerOptions.audio_layout` 默认跟随设备。可请求 `AudioLayout::Stereo`、`Surround51` 或 `Surround71`。按 7.1、5.1、立体声顺序从请求的规格向下尝试，最后回退到设备配置。`Player::audio_channels()` 返回混音器声道数。core 的 `audio_interleaved` 支持 2、6、8 声道，采用 FFmpeg 默认布局。
- 可定位的文件支持 `step_forward()`、`seek_chapter(index)` 和 `set_repeat()`，循环策略可选 `Repeat::Off`、`Repeat::All` 或 `Repeat::Segment(a, b)`。逐帧时播放器暂停，继续调用 `update()` 直到定位完成。区间循环由播放时钟触发，精度受更新频率和音频缓冲影响。
- `frame.screenshot_png(player.device(), player.queue())` 同步读回按显示方向和像素比例校正的 PNG 字节，不含界面或字幕。`video_player::export_clip(source, destination, start, end)` 调用系统 `ffmpeg`，将本地文件的音视频流复制到新的 `.mkv`，不会覆盖已有文件。起点可能提前到关键帧，导出会等待子进程完成。
- `Player::on_event` 在更新线程同步报告首帧、几何变化、状态、错误和交付帧所在更新的总耗时。该耗时包含解复用和渲染，不等同于独立 GPU 计时。
- 只需后台探测时调用 `video_player::MediaProbe::start(path, options)` 并轮询 `try_finish()`，再用对应 wgpu 模块的 `MediaInput::from_core` 接管结果。`InputOptions.cancellation` 可提供共享的 `CancellationToken`。FFmpeg 在检查中断回调时停止 I/O，取消不保证立刻打断驱动调用。

使用已有 wgpu 设备时，`PlaybackWorker` 可将打开、选择、解码、音频和纹理转换移到专用线程。句柄实现 `Send + Sync`，默认暂停。以下代码使用 wgpu 30，wgpu 27 的接口相同。

```rust,ignore
use video_player::wgpu30::{PlaybackCommand, PlaybackWorker, PlayerRequest};

let worker = PlaybackWorker::start(PlayerRequest::new("film.mkv"), &device, &queue)?;
worker.send(PlaybackCommand::Play)?;

// 在每次重绘时轮询，保留最近的纹理直到绘制命令提交。
let update = worker.poll();
if let Some(error) = update.error {
    return Err(error.into());
}
if let Some(frame) = update.frame {
    current_frame = Some(frame);
}
```

`poll()` 返回阶段、媒体元数据、播放快照和字幕，只保留最新未取走的帧。命令队列容量为 32，满时 `send` 返回原命令。丢弃句柄会请求取消。共享 Vulkan Video 专用设备仍走手动接口。后台切轨结果在 `track_result` 中返回，切换音频设备失败可读取 `audio_device_error`。

使用 `PlayerRequest::worker(WorkerOptions { .. })` 配置后台任务。

- 已有渲染设备时，`adapters` 首项传创建该设备的适配器，后续适配器用于硬解回读。`hooks` 接收一个线程安全的工厂，在工作线程创建独立的 `SelectionHooks`，调用过滤、排序、失败和选中回调。
- 需要由工作线程决定渲染设备时，启用 `worker-adapters`，传入能在目标窗口呈现的适配器列表，调用 `PlaybackWorker::start_on_adapters(request, adapters)`。从 `WorkerUpdate.graphics` 取得选中的适配器、设备和队列。重连沿用渲染设备。
- `Player::set_buffer_policy` 和 `PlaybackCommand::Buffer` 可设置预读时长、视频队列帧数和压缩包缓存字节目标。缓存默认关闭，每次播放更新至多额外读一个包，允许最后一个包超出目标。降低目标时按顺序消耗已有数据，定位时清空。帧数上限为 4096，缓存目标上限为 256 MiB。
- 手动解码遇到数据损坏或格式变化时，最多连续跳过三次错误。硬件或外部解码器首次故障时尝试重建同一路径。可通过 `Player::last_recovery()` 或 `WorkerUpdate.recovery` 区分跳过、重启、自动回退及需要重新打开输入的错误。

`Playlist::new(requests, &device, &queue)` 打开首项，发送 `PlaybackCommand::Play` 后持续调用 `poll()` 即可在自然结束后自动进入下一项。可调用 `play_next()`、`play_at(index, position)`，已知时长的内容在内存中记录续播位置。每次切换使用独立取消令牌。

`Playlist::snapshot()` 返回 `PlaylistSnapshot`。版本 1 包含 `version`、从零开始的 `current` 和按播放顺序排列的微秒数组 `positions_us`。启用 `serde` 后可序列化，例如 `{"version":1,"current":1,"positions_us":[0,1250000]}`。下次启动时用 `Playlist::from_snapshot(requests, &snapshot, &device, &queue)` 按原顺序恢复，初始暂停。版本、数量、索引或时间超出范围会返回错误。快照不包含路径、URL 或请求头。应用负责确认列表身份和顺序、存储位置与保存时机，库不自动读写续播记录。

### GUI 播放工具

egui 和 iced 的「更多」菜单提供章节、下一帧、单项循环、关闭循环和 PNG 截图。依次设置 A、B 后可循环区间或导出本地 MKV。截图同步完成，导出在后台进行，结果显示在菜单中。默认在工作目录创建带时间戳的新文件，可用 `VideoPlayer::set_output_directory` 指定已有目录。设置 `controls.tools = false` 可隐藏这些工具。

打开组件后调用 `video.set_playlist(requests, None)?` 开始播放列表。菜单列出可跳转的条目，播放结束自动进入下一项。通过 `video.playlist_snapshot()` 取快照，`video.set_playlist(requests, Some(&snapshot))?` 恢复并播放。自定义控件可调用 `video.media_action(MediaAction::Step)?` 等同一组操作。

### 双 GUI 后台模式

- egui 运行器设置 `RunnerOptions { background: true, ..Default::default() }`。参考 [minimal_egui](examples/minimal_egui.rs)。
- iced 使用 `runner::run_background`，通过 `runner::request()` 取得请求，使用 `VideoPlayer::builder().background(true).source(...)` 构建组件。首次渲染获得设备后再启动工作线程。参考 [minimal_iced](examples/minimal_iced.rs)。
- 嵌入已有渲染器时，两个前端均可使用 `.background(true).source(path).device(&device, &queue)`。后台线程负责媒体打开、试解、更新、定位和切轨。窗口和渲染设备初始化仍在前台进行。运行器选择首个可呈现的适配器，输出纹理始终在该设备上创建。
- `worker_stage()` 返回探测、准备、就绪、重连或停止阶段。用 `state()`、`video_info()` 和 `active_tracks()` 读取快照。后台模式的控制调用成功表示命令已排队，切轨完成或失败通过播放事件确认。继续驱动 GUI 更新以接收结果。
- 换源或重试会取消旧任务。也可以调用 `cancel_background()`，再用 `retry()` 重开。GUI 为每次打开创建独立的子令牌，取消父令牌会中断所有子任务。
- 默认同步模式保留直接传入 `.player(player)`、自定义选路钩子和需要借用原生播放器的回调。后台模式下 `player()`、`player_mut()` 返回 `None`。

### HTTP 点播重连

`PlaybackWorker` 和后台 GUI 在播放已知时长、可定位的 HTTP 或 HTTPS 输入时，会对临时输入错误尝试重连。默认每次打开一个播放项最多重试三次，分别等待 200、400 和 800 毫秒。通过 `WorkerStage::Reconnecting` 和 `WorkerUpdate.reconnects` 观察进度。重连复用原请求，恢复出错前的位置、播放或暂停状态、轨道、音量、输出设备、倍速和循环设置。

初次打开时的临时 HTTP 错误也使用该策略。`WorkerOptions.retry` 可设置总次数、初始等待、等待上限和刷新超时。次数设为 0 可关闭。使用 `request.worker.refresh = Some(std::sync::Arc::new(|| Box::new(MyProvider::default())))` 注册自己的 `SourceProvider`。遇到 HTTP 401、403 或过期授权错误时，工作线程以 `SourceResolveReason::Reconnect` 轮询，采用新请求的地址和输入选项，保留原有选路策略。退避和刷新均可取消。FFmpeg 网络读超时可用 `rw_timeout` 配置。

### HLS 码率和时移

将 `request.worker.hls` 设为 `Some(HlsOptions::default())` 启用管理，适用于本地或同源 HTTP(S) 的分片对齐、音视频复用播放列表。清单上限为 2 MiB。默认从最低码率开始，每两秒根据解复用读取耗时和已读压缩包大小估算吞吐量，预留 30% 余量。使用 `HlsOptions.max_bitrate` 或 `PlaybackCommand::HlsBitrate(Some(码率))` 设置偏好的上限，单位为 bit/s。没有满足上限的档位时使用最低档。切换档位要重新打开输入，可能短暂缓冲。

`WorkerUpdate.hls` 包含当前标称码率、可用窗口时长、首分片序号和估算的直播延迟。`target_latency` 默认 3 秒。`LiveDelay` 从最新已发布分片的末尾向前定位，`Seek` 从当前窗口开头定位。直播定位限制在可用窗口内，向前取整到分片起点。点播仍按媒体时间定位。

### 性能与诊断

`PlaybackInfo.input` 分别记录解复用和编解码器调用的累计墙钟耗时，以及当前预读字节数。启用 `TIMESTAMP_QUERY` 的设备可异步返回最近一次 GPU 转换耗时 `gpu_conversion`。`audio_latency` 使用 CPAL 的回调和预计播放时间差，`mixer_position` 从上一次音频队列重建开始计时。无法测量时对应值为 `None`。

`diagnostic_report(&request, &player.playback_info(), player.audio_device())` 返回可保存的文本。报告仅包含传输类型、请求头和选项数量、流量、解码路径、尺寸、计时、音频路由类型和声道等指标。地址、路径、请求头内容、设备名和原始错误日志均省略。

### 音频设备

`audio_output_devices()` 显式枚举系统默认音频后端的输出名称。枚举可能阻塞，建议在设置面板打开时从后台调用。同名设备取第一个匹配项。关闭音频功能时返回空列表。

- 已启用音频的 `Player` 和两个 GUI 组件支持 `set_audio_device(Some(name))`，传入 `None` 切回默认输出。用 `audio_device()` 查询请求的名称。新设备打开失败时保留原输出。
- 后台可发送 `PlaybackCommand::AudioDevice(Some(name.into()))`。GUI 使用 `take_audio_device_error()` 读取异步切换错误。
- 可定位输入切换时从当前位置重新缓冲。直播切换后从后续音频包继续，可能短暂静音。收到音频流错误回调后，播放器在下一次更新时尝试打开默认输出。egui 和 iced 的「更多」菜单列出可用设备。输出线程约每秒刷新列表，指定设备消失或跟随系统时默认设备发生变化，下一次更新会尝试重新打开默认输出。Linux 优先通过可选的 `pactl get-default-sink` 检查默认路由，其余情况按 CPAL 输出名称判断。默认输出也无法打开时需要重试。

## 媒体回归测试

`scripts/test-p1.sh` 需要带 libx264、AAC、FFV1 和 HLS 支持的 FFmpeg、可用的 wgpu 适配器和本机 TCP 回环。脚本为两个 wgpu 版本生成临时样本，验证选路钩子、403 刷新、码率切换、直播时移、去交错、缓存和诊断脱敏。Linux 可设置 `VIDEO_PLAYER_REAL_AUDIO=1` 在真实输出上用静音样本检查故障标志触发后的流重建及音画时钟，设置 `VIDEO_PLAYER_VAAPI=1` 检查 VA 表面生命周期。安装了 ALSA PipeWire 插件时，设置 `VIDEO_PLAYER_TEST_HOTPLUG=1` 可在进程私有的 ALSA 配置中移除一个正在使用的输出别名，验证自动切回默认输出。测试不会修改系统默认设备。

`scripts/test-media.sh` 通过 Python 3 和本地 FFmpeg 命令生成临时多轨、章节、字幕、10 位 PQ、旋转和纯音频样本，并用本机 TCP 临时端口模拟不可定位的直播源。设置 `VIDEO_PLAYER_TEST_GPU=1` 后还会在 wgpu 27 和 30 上验证切轨、首帧、PNG、后台播放、播放列表、逐帧和区间循环，并运行双 GUI 无窗口测试、本机 HTTP 慢打开取消和断流重连测试。检测到 libass 时还测试 ASS 动画，Linux 上检测到 lcms2 时会测试已知 PQ 灰阶、10 位直通和线性显示器 ICC 校正。设置 `VIDEO_PLAYER_TEST_AUDIO=1` 可验证带音频输出的切轨及设备切换。用 `VIDEO_PLAYER_TEST_OUTPUT` 指定测试输出名。CI 使用 ALSA 虚拟输出和 Mesa 软件 Vulkan 驱动，物理 GPU 的零拷贝兼容性需要额外实机验证。

### 物理 GPU 测试

在有物理显卡的机器运行 [test-gpu.py](scripts/test-gpu.py)。需要 Python 3、支持 libx264 和 10 位 libx265 的 FFmpeg 命令行工具，以及启用了目标硬件后端的 FFmpeg 9 开发库。脚本生成 640×360 的 H.264 和 HEVC Main 10 短片，不使用本地视频。默认对当前平台所有后端执行 wgpu 27 和 30 两组测试。可按显卡支持情况分别运行。

```sh
# Linux
python3 scripts/test-gpu.py --backend vaapi --adapter Intel
# Windows
python scripts/test-gpu.py --backend d3d11va --backend d3d12
# Linux 或 Windows
python3 scripts/test-gpu.py --backend vulkan
python3 scripts/test-gpu.py --backend vulkan --fallback-only
```

`--adapter` 按名称子串筛选物理适配器，省略时使用首个匹配设备。严格测试断言实际解码路径和导入纹理格式（NV12、P010），校验首帧和定位后的画面、时间戳及旧纹理内容。与同设备软解结果相比，每个 RGB 通道的平均绝对误差须小于 2 个 8 位码值。缺少目标扩展或解码能力会导致严格用例失败。回退用例使用未启用共享解码或平面导入功能的普通渲染设备，检查自动选路能回读或软解，并验证关闭回读后能软解。`--fallback-only` 单独执行这部分。

### 性能基准与模糊测试

```sh
python3 scripts/bench.py
python3 scripts/bench.py --save /tmp/playback-base.json
python3 scripts/bench.py --baseline /tmp/playback-base.json --tolerance 0.25
FUZZ_RUNS=10000 scripts/test-fuzz.sh
```

[基准](crates/video-player-core/benches/playback.rs) 使用优化构建，每项预热后测量 9 批，每批至少 20 毫秒，报告每次操作耗时的中位数。媒体为 320×180 的 FFV1 视频。首帧和连续解码都包含打开输入、软件解码和 YUV 平面打包。CI 使用 [脚本](scripts/bench.py) 中的固定上限。

| 操作 | 耗时上限 |
| --- | ---: |
| 解析 1000 条 SRT | 5 ms |
| 跳转查询一条字幕 | 2 µs |
| 探测媒体 | 5 ms |
| 取得首帧 | 20 ms |
| 解码 48 帧 | 200 ms |

`--save` 仅在通过时保存纳秒基线。建议在同一台空闲机器上测量前后版本。指定 `--baseline` 后，默认允许增加 25%，同时仍检查固定上限。缺失指标或任意一项超限均以非零状态退出。

[fuzz](fuzz/) 是独立的 Cargo 工作区。Linux CI 通过 [test-fuzz.sh](scripts/test-fuzz.sh) 为 Rust 代码开启覆盖率插桩，使用 libFuzzer 对两个目标各运行 1000 次。字幕目标检查 SRT、ASS 的重叠、时间边界和反向查询。媒体目标只通过临时文件接受本地 WAV、YUV4MPEG2，覆盖探测、解码、预读、定位和取消。单个输入上限为 64 KiB。初始样本放在 `fuzz/seeds`，新增语料和失败样本分别保存到 `fuzz/corpus` 和 `fuzz/artifacts`。

## FFmpeg 日志

默认关闭 FFmpeg 日志。启用 `video-player/tracing` 后，日志会以 `ffmpeg` 为 target、按 FFmpeg 级别发送到应用的 tracing subscriber。应用可在打开播放器前安装全局 subscriber，再按 target 和级别过滤。播放器首次打开媒体时会安装进程级 FFmpeg 日志回调。

自动选路只记录实际尝试、失败和选中的解码路径。构建候选列表时复用已有的 Vulkan 实例，不为日志创建额外实例或加载驱动。若只有 DX12 设备且没有可用的 Vulkan 适配器，尝试 Vulkan 回读时由 FFmpeg 选择默认设备。渲染初始化和实际试解仍可能加载对应驱动。

播放示例在启用该功能时会安装 subscriber，并将日志输出到 stderr。

```sh
cargo run --features "wgpu-30 tracing" --example play -- video.mp4
```

## 在已有 render pass 中画视频

为 pass 的颜色附件、深度模板格式、采样数和 multiview 设置创建一个可复用的 `VideoRenderer`。通过 `prepare` 指定目标矩形和当前 viewport，坐标以附件左上角为原点、单位为像素。可用 `VideoRect::fit` 保持宽高比。绘制沿用 pass 的 viewport 和 scissor，保留矩形以外的像素。

```rust,ignore
let draw = renderer.prepare(&frame, rectangle, viewport)?;
draw.draw(&mut pass, |pass| {
    pass.set_pipeline(&scene_pipeline);
    pass.set_bind_group(0, &scene_bind_group, &scene_dynamic_offsets);
});
```

在同一 pass 中继续画场景时，恢复闭包重新绑定之前的 pipeline、绑定组 0 和受 pipeline 切换影响的 immediate 数据。wgpu 没有读取或保存已有 pass 状态的接口。用 `draw_last` 在 pass 的末尾绘制时可以省去重绑。请至少持有 `VideoFrame` 到提交使用它的命令缓冲为止。

## 先探测视频，再选择解码方式

`MediaInput::open` 打开本地文件或网络流，并保留已打开的 demuxer 及探测时缓存的输入包。`video()` 返回编码、profile 和分辨率，`decode_methods(&adapter)` 返回按优先级排列的候选。选定方式后，把同一个输入移交给 `Player::open_input`。已经有 wgpu 设备的应用可使用 `Player::open_input_on_device`。

```rust,no_run
use video_player::wgpu30::{Error, MediaInput, Player, PlayerOptions};
use wgpu;

async fn select_decoder(adapter: &wgpu::Adapter) -> Result<Player, Error> {
    let input = MediaInput::open("video.mp4")?;
    println!("{:?}", input.video());

    let methods = input.decode_methods(adapter);
    println!("{methods:?}");
    // 也可以把 methods 放进 UI，等用户明确选择。
    let method = methods.first().copied()
        .ok_or(Error::Hardware("no decoder candidate for this video"))?;

    // 在同一渲染线程管理播放器和相关的 GPU 队列提交。
    let descriptor = wgpu::DeviceDescriptor::default();
    let mut player = unsafe {
        Player::open_input(input, adapter, &descriptor, method, PlayerOptions::default())
            .await?
    };
    player.play();
    Ok(player)
}
```

候选列表检查 FFmpeg 解码器、平台设备和适配器能力。驱动对特定码流 profile 的支持和帧纹理能否导入，仍可能到 `update()` 时才能确认。可以检查 `VideoFrame::path` 获取实际路径。

### 验证实际解码路径

如果要在播放前确认候选可行，可以调用 `MediaInput::prepare(method, adapter, descriptor, options)`。它会实际解码并生成首帧，成功时返回暂停的 `PreparedPlayer`。用 `first_frame().path` 查看该帧的实际路径，用 `into_player()` 进入正常播放。首帧保留在播放队列里。

失败时，`PrepareError` 同时返回错误和原来的 `MediaInput`。下次尝试会从缓存的压缩包开头重放，接着读原 demuxer。应用无需重新打开 URL，也无需 seek。

```rust,no_run
use video_player::wgpu30::{MediaInput, Player, PlayerOptions};
use wgpu;

async fn prepare(adapter: &wgpu::Adapter) -> Result<Player, video_player::wgpu30::Error> {
    let mut input = MediaInput::open("video.mp4")?;
    let descriptor = wgpu::DeviceDescriptor::default();

    for method in input.decode_methods(adapter) {
        // 用同一渲染线程管理播放器和相关 GPU 队列提交。
        match unsafe { input.prepare(method, adapter, &descriptor, PlayerOptions::default()).await } {
            Ok(prepared) => {
                println!("首帧使用 {:?}", prepared.first_frame().path);
                let mut player = prepared.into_player();
                player.play();
                return Ok(player);
            }
            Err(failed) => {
                eprintln!("{method:?} 探测失败，{}", failed.error);
                input = failed.input;
            }
        }
    }

    Err(video_player::Error::Hardware("no decoder could prepare the first frame"))
}
```

探测最多保留 4096 个包或约 64 MiB 的包数据，以先达到的阈值为准。它验证首帧，后续分辨率或格式变化仍可能触发回退或错误。

## 接入

```rust,no_run
use video_player::wgpu30::{DecodeMethod, Player, PlayerOptions};
use wgpu;

async fn open_file(adapter: &wgpu::Adapter) -> Result<Player, video_player::wgpu30::Error> {
    let options = PlayerOptions {
        audio: true,
        volume: 0.8,
        ..Default::default()
    };
    // 播放器和所有 GPU 队列操作都由同一渲染线程管理。
    let mut player = unsafe {
        Player::open("video.mp4", adapter, &wgpu::DeviceDescriptor::default(), DecodeMethod::Software, options).await?
    };
    player.play();
    Ok(player)
}
```

打开时处于暂停状态。每帧调用 `update()`，收到新纹理时更新显示，返回 `None` 时继续显示上一帧。输出纹理由播放器内部的纹理池提供：只要 `VideoFrame` 还活着，它的纹理内容就保持不变；一旦丢弃，纹理回到池中并可能被后续帧写入。所以显示中的那一帧必须一直持有，`examples/play.rs` 就是把当前 `VideoFrame` 存到下一帧到达时才替换，这样预读解码就不会写进屏幕上的纹理，稳态下也不再每帧分配新纹理。通过 `device()` 和 `queue()` 获取播放器使用的设备和队列。若已经有同设备的渲染资源，可使用 `VulkanDevice::request` 配合 `open_vulkan`，或用 `open_software` 接入普通 wgpu 设备。播放、暂停、音量、是否解码音频和预缓冲均可配置。静音且无需输出设备时设置 `audio: false`。

Vulkan 零拷贝入口要求调用方串行化播放器更新与同一 Vulkan 设备上的相关队列提交。典型接法是在同一渲染线程调用 `update`、提交应用渲染命令并销毁播放器。硬解互操作在归还解码表面前同步等待 GPU 转换完成。颜色映射范围见上文「选轨、字幕和显示」。

## 互操作参考

- [FFmpeg 9 AVVkFrame 图像与时间线信号量](https://ffmpeg.org/doxygen/9.0/structAVVkFrame.html)
- [wgpu 外部纹理导入接口](https://docs.rs/wgpu/30.0.2/wgpu/struct.Device.html#method.create_texture_from_hal)

## 播放状态与统计

应用可以在自己的定时更新中调用 `Player::playback_info()`，读取状态、播放时间、总时长、倍速、音量、缓存时长、队列帧数和解码路径。视频编码和 profile 可通过 `Player::video_info()` 读取。

```rust,ignore
let frame = player.update()?;
let info = player.playback_info();
let video_kib_per_sec = info.input.video_bytes_per_second as f64 / 1024.0;
let buffered_seconds = info.video_buffered.as_secs_f64();
let status = info.status;
```

`video_bytes_per_second` 统计解复用读出的压缩视频包，首帧试解时重放的包只计一次。`io_bytes_per_second` 是 FFmpeg 主 I/O 上下文报告的读取速率，包含容器数据；部分分段流没有可汇总的主 I/O 计数，因此该值可能是 `None`。音视频缓存时长用媒体时间估算。`Buffering` 表示播放时钟正在走且当前没有覆盖它的已解码视频数据，应用可据此更新界面。

两个 GUI crate 都提供底层 `VideoWidget`（只负责视频纹理展示）和更高层的 `VideoPlayer`（组合组件）。`VideoPlayer` 通过 builder 配置播放器来源、初始状态、控制条、主题/调色板、文案和自定义控件，并接管解码更新、定时驱动、重绘调度、错误/重试与键盘快捷键。两个前端分别使用对应版本的 wgpu 实现。通用配置、动作、事件与图标由 `video-player-ui` 定义一次。可以从 `video_player::ui` 或任一已启用的前端模块导入，同一份配置可以在两个前端之间复用。

## 快速开始

### 1. 独立窗口（开箱即用运行器）

`egui` + `runner` 启用 winit + egui-wgpu 运行器，自动选择 adapter/硬解路径并创建窗口和 `VideoPlayer`：

```rust,no_run
use video_player::egui::{PlayerRequest, runner};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let summary = runner::run(
        PlayerRequest::new("video.mp4"),
        runner::RunnerOptions::default(),
    )?;
    println!("presented {} frames", summary.frames);
    Ok(())
}
```

完整示例见 `examples/minimal_egui.rs`。`RunnerOptions` 可配置窗口标题/尺寸、`InitialState`、`Controls`、`PlayerTheme`、调色板、`OverlayColors` 和 `custom_ui` 回调（替换整个默认布局）。

`iced` + `runner` 启用内置 compositor：它先按播放配置选择解码设备和解码方法，再让 iced 渲染器使用同一个 wgpu 设备，避免应用自己复制 compositor。完整最小代码见 `examples/minimal_iced.rs`，与 runner 模块的 doctest 逻辑一致：

```rust,no_run
use iced::{Element, Fill, Subscription, Task, window};
use video_player::iced::{
    InitialState, PlayerRequest, VideoMessage, VideoPlayer, runner,
};

struct App {
    video: Option<VideoPlayer>,
}

#[derive(Debug, Clone)]
enum Message {
    Poll,
    Video(VideoMessage),
}

impl App {
    fn new() -> Self {
        Self { video: None }
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Poll => {
                if self.video.is_none()
                    && let Some(Ok(player)) = runner::take_player()
                {
                    self.video = VideoPlayer::builder()
                        .player(player)
                        .retry_source(runner::request().expect("request"))
                        .initial_state(InitialState::playing())
                        .build()
                        .ok();
                }
            }
            Message::Video(message) => {
                if let Some(video) = &mut self.video {
                    let _ = video.update(message);
                }
            }
        }
        Task::none()
    }

    fn subscription(&self) -> Subscription<Message> {
        if let Some(video) = &self.video {
            video.subscription().map(Message::Video)
        } else {
            window::frames().map(|_| Message::Poll)
        }
    }

    fn view(&self) -> Element<'_, Message, iced::Theme, runner::Renderer> {
        if let Some(video) = &self.video {
            iced::widget::container(video.view(Fill, Fill).map(Message::Video))
                .width(Fill)
                .height(Fill)
                .into()
        } else {
            iced::widget::text("Opening video…").into()
        }
    }
}

fn main() -> iced::Result {
    runner::run(PlayerRequest::new("video.mp4"), || {
        iced::application(App::new, App::update, App::view)
            .subscription(App::subscription)
            .window(window::Settings::default())
            .run()
    })
}
```

`App::view` 的渲染器类型使用 `runner::Renderer`，并返回 `video.view(...).map(Message::Video)`。

### 2. 嵌入已有 egui 应用

`video-player-egui` 的组件本身不要求运行器：应用已有 window/surface/egui-wgpu 时直接使用 `VideoPlayer`：

```rust,ignore
use video_player::egui::{Controls, InitialState, PlayerTheme, VideoPlayer};

let mut video = VideoPlayer::builder()
    .player(player) // 或 .source(path).media(...).options(...).device(device, queue)
    .initial_state(InitialState::playing().with_volume(0.8))
    .controls(Controls::default().with_status(true))
    .theme(PlayerTheme::Dark)
    .build()?;

// 每次构建 UI 时：
video.ui(ui, egui_wgpu_renderer)?;
```

`ui()` / `show()` 内部调用 `Player::update` 或轮询后台快照、注册纹理、绘制视频、占位/错误/重播层和控制条，并通过 `egui::Context::request_repaint_after` 安排下一次重绘；暂停且空闲时不会持续请求重绘。解码错误保存在组件内，`ui()` 渲染错误层和重试按钮，也可用 `error()` / `retry()` / `reopen()` / `set_source(...)` 查询和恢复。`clear(renderer)` 释放长期存活渲染器中的纹理注册。

egui 全屏通过 `ViewportCommand::Fullscreen` 实现。自带 runner 和 `egui_player` 示例会每帧用 `egui_winit::update_viewport_info` 填充 `RawInput.viewports`，并用 `egui_winit::process_viewport_commands` 处理 `output.viewport_output` 命令；自行集成 raw winit + egui-winit 时也需要做这两步（或使用 eframe），否则全屏等窗口命令不会生效。

### 3. 嵌入已有 iced 应用

```toml
iced = { version = "0.14.0", features = ["wgpu"] }
```

`VideoPlayer` 提供：

```rust,ignore
// update
Message::Video(message) => video.update(message)?,
// subscription：按需返回 window::frames() Tick 和快捷键订阅
video.subscription().map(Message::Video),
// view：包含视频、占位/错误/重播层和控制条
video.view(iced::Length::Fill, iced::Length::Fill).map(Message::Video)
```

- 使用 `runner` feature 时，用 `runner::run` + `runner::take_player()` 获得共享硬解设备的默认路径；
- 已有自己的 iced pipeline/compositor 时，用 `.player(player)` 传入已打开的 `Player`（必须与 iced 渲染器同一设备），`view` 的 Renderer 泛型兼容自定义 compositor；
- `.source(path)` 可延迟到首帧渲染拿到 iced 设备后通过 `SelectionOptions::select_on_device` 打开（不跨 adapter 选择；需要完整硬解选择时用 runner）；
- 全屏按钮发出 `VideoMessage::ToggleFullscreen`，使用 `video_player::iced::toggle_fullscreen(window_id)` 生成切换窗口模式的 `Task`；
- `set_source(...)`、`set_source_on_device(...)`、`retry()` / `reopen()` 支持换源和错误恢复；错误层在已配置 source 时显示重试按钮。

### 配置控制条

```rust,ignore
use video_player::egui::{ControlPosition, Controls, KeyChord, KeyCode, VolumeStyle};

let controls = Controls::default()
    .with_status(true)
    .with_fullscreen(true)
    .with_stats(true)
    .with_position(ControlPosition::Top)
    .with_volume_style(VolumeStyle::Popup)
    .with_auto_hide(true)
    .with_animate(true)
    .with_compact_width(520.0)
    .with_scale(1.0)
    .with_keymap(video_player::egui::Keymap {
        play_pause: KeyChord::new(KeyCode::Character('k')),
        ..Default::default()
    });
```

- 可开关：`play_pause`、`restart`、`seek`、`time`、`volume`、`speed`、`tracks`、`tools`、`settings`、`hover_preview`、`touch_gestures`、`status`、`fullscreen`、`stats`、`shortcuts`、`auto_hide`。`Controls::hidden()` 同时关闭控制条和快捷键。`scale` 控制条整体缩放，`compact_width` 控制紧凑布局阈值。
- 内置交互：点击视频播放/暂停、双击全屏（`fullscreen` 开启时）、进度条拖动显示目标时间并在松手后 seek、进度条悬停预览（时间戳、章节标题与本地文件后台缩略图）、缓冲区间显示、音量内联/悬停弹出切换、设置面板（连续倍速滑块 `0.25×–4×`、界面开关、快捷键在线改键与重置）、触屏手势（点击、左右双击快进退、水平滑动快进退、右侧垂直滑动调音量）、无障碍标签与键盘焦点环（`Esc` 关闭面板或取消改键）、错误/重试、结束/重播、缓冲/首帧占位、播放信息统计浮层。
- 界面文案使用 `fluent-rs` 按播放器翻译，内置 `en` / `zh-CN` 位于 `crates/video-player-ui/locales/`，默认跟随系统语言，可在 builder 上通过 `.language(language_id)` 指定；`PlayerTheme` + `.palette(...)` + `.overlay(...)` 覆盖颜色；egui 用 `.extra_controls(|ui, player| ...)` 追加控件或用 `Controls::hidden()` 自行布局；iced 用 `.custom_control(icon, label, command)` 追加按钮，通过 `VideoMessage::Custom(command)` 回传应用。画中画/小窗属于应用窗口管理：库只通过 `PlayerAction::TogglePictureInPicture` / `VideoMessage::Action(TogglePictureInPicture)` 通知动作，由应用决定移动当前窗口或创建新窗口。完整示例演示浏览器式小窗：视频视图移到新的置顶无边框窗口，原窗口显示占位与“返回主窗口”，niri 下用 IPC 设为浮动右下角；egui 可用 `VideoPlayer::move_to_renderer(old_renderer, new_renderer)` 在渲染器/窗口间迁移视图并重绑当前帧纹理。
- iced 的 `animate` 退化为即时显示/隐藏；egui 使用淡入淡出。
- 图标来自 Lucide 0.468.0（play、pause、square、refresh-cw、volume-2、volume-x、maximize、minimize、settings、picture-in-picture-2、list-video、more-vertical、bar-chart-3、chevron-left/right），SVG 与许可证位于 `crates/video-player-ui/assets/lucide/`。egui 导出 `Icon` 和可复用的 `IconCache`，iced 导出 `Icon::view(size, color)`。

### egui 中文字体

egui 默认字体只覆盖拉丁/西里尔字符。`video-player-egui` 会自动注册一个懒加载的系统 CJK 字体 Provider（`fonts::install_cjk_font_provider`）：首次遇到缺失的 CJK 字符时才通过 `fontdb` 查找系统字体，使用 `ttf-parser` 验证字形覆盖并保留字体集合中的字面索引，并作为最低优先级 fallback 注入，不覆盖应用已有字体。

- 内置 runner 和 `VideoPlayer::show` 会自动确保 Provider 已安装；
- 可用环境变量 `VIDEO_PLAYER_CJK_FONT=/path/font.ttf` 指定字体文件；
- 应用自带字体时可用 `install_fallback_font(ctx, "my-cjk", FontData::from_owned(bytes))` 添加最低优先级 fallback；
- `system_cjk_font_path()` 可查询当前系统发现的字体路径。

iced 使用内置的 `cosmic-text` / `fontdb` 系统字体栈进行中文字体回退；`video-player-iced::fonts` 提供 `install_cjk_font_override`（支持 `VIDEO_PLAYER_CJK_FONT`）、`system_cjk_font_path()` 与 `has_cjk_fallback(...)` 验证接口。

### 跨平台扩展评估

Android、iOS 与 WASM（基于 WebCodecs 而非 FFmpeg）的技术路线和架构拆解见 [平台支持评估](docs/platform-evaluation.md)。当前移动端（Android、iOS）与 Web（WASM）均暂时不做。

### 状态、动作与事件

默认控制条之外，两个 crate 都暴露一致的自定义 UI 接口：

- `state()` 返回 `PlaybackState` 快照（状态、位置、时长、音量、静音、缓冲、速度、结束标记等）；iced 在播放器尚未打开时返回 `Option`。
- 高层动作：`play()`、`pause()`、`toggle_play()`、`restart()`、`seek(...)`、`seek_by(seconds)`、`set_volume(...)`、`set_muted(...)`、`toggle_mute()`、`set_speed(...)`、`step_speed(...)`、`is_playing()`、`is_finished()`、`status()`。
- `take_events()` 读取状态变化、结束和失败事件，供自定义 UI 或业务逻辑使用。
- `muted` 记忆、拖动 scrub、错误/结束状态、快捷键 `Keymap` 解析共享在 `video-player-ui`；自定义 UI 示例见 `examples/custom_controls_egui.rs` 和 `examples/custom_controls_iced.rs`，换源/重试示例见 `examples/switch_source_egui.rs` 和 `examples/switch_source_iced.rs`。
- `player_mut()` 仍作为高级逃生口保留。

### Hook 扩展点

以下接口可用于刷新来源和定制界面。

- **源刷新 `SourceProvider`**：用于临时 URL 过期重试。实现同步轮询接口，异步请求由应用在后台线程/channel 完成后供 Provider 轮询：

```rust,ignore
use video_player::egui::{
    HookError, PlayerRequest, SourceProvider, SourceResolveReason, SourceState,
};

struct RefreshProvider { /* initial / fresh / channel */ }

impl SourceProvider for RefreshProvider {
    fn resolve(&mut self, reason: SourceResolveReason) -> SourceState {
        match reason {
            SourceResolveReason::Initial => SourceState::Ready(PlayerRequest::new("initial.mp4")),
            SourceResolveReason::Retry | SourceResolveReason::Reconnect => {
                // 失败时可返回结构化错误，按 kind/code 判定而不是匹配字符串
                SourceState::Failed(HookError::expired("temporary URL expired").with_code(401))
                // 或者返回 Pending，让库在重绘/Tick 中继续轮询
                // SourceState::Pending
            }
        }
    }
    fn cancel(&mut self) { /* 丢弃旧请求结果 */ }
}
```

egui/iced 的 `VideoPlayerBuilder::source_provider(...)`、egui `RunnerOptions.source_provider` 都支持该机制；`retry()`/`reopen()`/`refresh_source()` 和错误层重试会触发 `Retry`，`Pending` 显示刷新状态并持续重绘/Tick，`set_source` 会调用 `cancel` 解除旧 Provider。`SourceState::Failed`、`PlaybackEvent::Failed` / `SourceRefreshFailed`、`VideoPlayer::error()` 和 egui `error_ui` 都传递结构化 `HookError`（`kind: HookErrorKind`、`code: Option<i32>`、`message`、`retriable`），可直接匹配 `HookErrorKind::Expired` / `Unauthorized` / `NotFound` / `RateLimited` / `Network` / `Application` 等，无需解析字符串。也可以监听 `PlaybackEvent::{RetryRequested, SourceRefreshStarted, SourceRefreshFailed, SourceChanged}` 自己异步取新 URL 后调用 `set_source`。示例见 `examples/refresh_source_egui.rs` 和 `examples/refresh_source_iced.rs`。

- **动作 Hook**：共享 `PlayerAction`（播放/静音/重播/全屏/画中画/统计/重试/刷新源/`Custom`）。egui 用 `on_action(|ctx, action| bool)` 拦截并回退默认行为；iced 用 `custom_action(icon, label, action)` 和 `VideoMessage::Action(action)`，`Controls::picture_in_picture` 提供画中画按钮。
- **UI/事件 Hook**：egui `error_ui`（收到 `&HookError`，`ErrorUiContext::retry_button`/`request_retry`/`refresh_source`）、`stats_provider`、`extra_controls_with_state`、`on_event`；iced `stats_provider`、`custom_action`；错误/重试可通过 `VideoMessage::Retry`/`PlaybackEvent` 由应用异步处理。
- **解码器选择 Hook**：底层 `SelectionOptions::select_player_with_hooks` 配合 `SelectionHooks`（过滤/排序/失败回调/选中回调）；egui runner 用 `RunnerOptions.selection_hooks`，iced runner 用 `runner::run_with_hooks`。
- **Runner Hook**：egui `RunnerOptions.title_provider` 动态标题、`source_provider`、`selection_hooks`；`RunnerOptions.custom_ui` 替换布局；iced runner 用 `runner::request()`、`run_with_hooks`。

### 线程与平台说明

`Player` 持有非 `Send` 的原生解码上下文。内置运行器默认在事件循环线程同步打开和试解首帧，可显式开启后台模式。可跨线程集成的接口见上文「播放控制与后台集成」。Linux 需要 FFmpeg 9、Vulkan/VA-API 驱动和可访问的渲染节点；Windows 使用 FFMPEG_DIR 指向的 FFmpeg 9 共享开发包和 Vulkan SDK。自定义 compositor 可直接使用 `SelectionOptions::surface_adapters` / `SelectionOptions::select_player` 等库接口。

`VideoRenderer` 持有 presentation pipeline，并按裁剪坐标缓存矩形 uniform，按裁剪坐标和纹理缓存绑定组。缓存有固定上限。绘制在 pass 末尾时，`draw_last` 可省去恢复调用方绑定的命令。
