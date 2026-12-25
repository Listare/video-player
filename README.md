# video-player

Rust 播放器库。动态链接 FFmpeg 9 的 `libavformat`、`libavcodec`、`libavutil`、`libswresample` 和 `libswscale`。视频输出为可供应用采样的 wgpu RGBA8 纹理，音频由 rodio 播放。

## 工作区结构

工程按职责拆为多个 crate，根 crate `video-player` 只负责用 feature 重导出子 crate：

| crate | 说明 |
| --- | --- |
| `video-player-core` | FFmpeg shim/解码操作、输入探测、音频输出和播放公用类型，不依赖 wgpu 或窗口系统 |
| `video-player-wgpu-27` | wgpu 27 的播放器、纹理导入和 `VideoRenderer` |
| `video-player-wgpu-30` | wgpu 30 的播放器、纹理导入和 `VideoRenderer` |
| `video-player-egui` | egui 0.38.1 / egui-wgpu 0.38.1 的组件封装，使用 wgpu 30 |
| `video-player-iced` | iced 0.14.0 的组件封装，使用 wgpu 27 |

根 `video-player` 的 feature 与子 crate 一一对应：

| feature | 启用的子 crate / 重导出模块 |
| --- | --- |
| `core` | `video-player-core`，重导出为 `video_player::core` |
| `wgpu-27` | `video-player-wgpu-27`，重导出为 `video_player::wgpu27` |
| `wgpu-30` | `video-player-wgpu-30`，重导出为 `video_player::wgpu30` |
| `egui` | `video-player-egui`（同时启用 `wgpu-30`），重导出为 `video_player::egui` |
| `iced` | `video-player-iced`（同时启用 `wgpu-27`），重导出为 `video_player::iced` |
| `tracing` | 将 FFmpeg 日志转发到应用安装的 `tracing` subscriber |

wgpu 版本 crate 只为当前 GUI 库需要的 wgpu 主版本提供实现：egui 0.38.1 对应 wgpu 30，iced 0.14.0 对应 wgpu 27。两个 GUI crate 都重导出对应 wgpu crate 的播放器 API，也可以直接使用 `video_player::wgpu30` 或 `video_player::wgpu27`。

## 硬解与零拷贝

默认使用 `HardwareAcceleration::Preferred` 和 `HardwareBackend::Auto`。播放器先尝试 Vulkan Video，再尝试当前系统的硬解后端。驱动缺少 Vulkan Video 扩展时，Linux 可以用 VA-API 解码并继续通过普通 Vulkan 渲染，Windows 可以用 D3D12 Video 解码并通过 wgpu DX12 或 Vulkan 渲染。

| 后端 | 适用平台 | 解码帧到 wgpu 的路径 |
| --- | --- | --- |
| `Vulkan` | Linux、Windows | Vulkan 1.3 上共享同一个 Vulkan 设备。支持的 NV12 解码图像由 wgpu 直接采样，GPU 渲染为 RGBA |
| `Vaapi` | Linux | 通过 DMA-BUF 将兼容的 NV12 或 P010 解码表面导入 Vulkan 1.2 设备，在 GPU 上转换为 RGBA |
| `D3d12` | Windows | 与 wgpu 的 DX12 后端共享 D3D12 设备，直接采样兼容的 NV12 或 P010 解码纹理，在 GPU 上转换为 RGBA |

| 硬解策略 | 行为 |
| --- | --- |
| `Preferred` | 优先尝试硬解，设备、解码器或格式协商不支持时允许软件解码 |
| `RequireHardware` | 必须使用硬解，允许回读和上传 |
| `Required` | 必须使用零拷贝硬解路径，平台或帧格式无法共享时返回错误 |
| `Disabled` | 使用软件解码 |

`VideoFrame::path` 会报告 `VulkanZeroCopy`、`VaapiZeroCopy`、`D3d12ZeroCopy`、`VaapiReadback`、`D3d12Readback` 或 `SoftwareUpload`。纹理导入不可用时，`Preferred` 和 `RequireHardware` 允许 VA-API 和 D3D12VA 回读。也可以用 `frame.path.is_zero_copy()` 判断解码后的像素是否始终留在 GPU。

`Player::open` 会申请适合所选后端的纹理功能。使用 `open_on_device` 时，VA-API 要求 Vulkan 设备已启用 DMA-BUF 导入、DRM modifier 和外部队列归属扩展，D3D12VA 零拷贝要求 DX12 设备。NV12 需要 `TEXTURE_FORMAT_NV12`，P010 需要 `TEXTURE_FORMAT_P010` 和 `TEXTURE_FORMAT_16BIT_NORM`。VA-API 当前导入单 DMA-BUF 对象的解码表面。

## 构建

- **Linux** 安装 Rust、C 编译器、pkg-config、Vulkan headers/loader、ALSA 开发包和 FFmpeg 9 动态库及开发头文件。若 FFmpeg 安装在自定义位置，设置 `PKG_CONFIG_PATH`，并确保运行时能找到对应的共享库。VA-API 还需要启用 VA-API 的 FFmpeg、对应的显卡 VA 驱动和可访问的 DRM 渲染设备。
- **Windows** 使用 MSVC Rust 工具链和 Vulkan SDK，设置 `FFMPEG_DIR` 为 FFmpeg 9 共享开发包目录，目录下应有 `include` 和含导入库的 `lib`。把含 FFmpeg DLL 的目录加入 `PATH`。D3D12 Video 需要启用 D3D12VA 的 FFmpeg 和支持相应视频格式的驱动。Vulkan SDK 提供编译所需的头文件，D3D12 Video 播放无需 Vulkan Video 扩展。

```sh
cargo check --all-targets
cargo run --features "wgpu-30 tracing" --example play -- video.mp4
cargo run --features "wgpu-30 tracing" --example play -- "https://example.com/video.mp4"
cargo run --features "egui tracing" --example egui_player -- video.mp4
cargo run --features "iced tracing" --example iced_player -- video.mp4
# Linux
cargo run --features "wgpu-30 tracing" --example play -- video.mp4 --hw-backend vaapi --require-zero-copy
# Windows
cargo run --features "wgpu-30 tracing" --example play -- video.mp4 --hw-backend d3d12 --require-zero-copy
```

播放示例会按候选顺序试解首帧，失败后用同一个输入尝试下一项。`--hw-backend auto` 会检查能向窗口显示的适配器，先跨适配器尝试 Vulkan Video 和平台零拷贝，再尝试可回读的硬解，最后尝试软件解码。`--hw-backend` 限定参与尝试的硬解后端。`--require-zero-copy` 只试零拷贝，`--require-hardware` 也允许硬解后回读，`--software` 只试软件解码。默认允许在硬解候选全部失败后尝试软件解码。

`play` 示例通过 `winit` 打开窗口，使用库的 `VideoRenderer` 按宽高比显示 `VideoFrame`。窗口标题显示播放状态、时间、音量和倍速。播放结束后保留窗口和末帧，按空格可重播。`egui_player` 和 `iced_player` 使用相同的命令行参数和播放范围，界面分别由 egui 0.38.1 和 iced 0.14.0 的控件构建，视频由对应 GUI crate 提供的 `VideoWidget` 绘制。三个示例共用下面的键盘快捷键。库本身无需窗口系统。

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
use video_player::core::{FfmpegErrorKind, HttpErrorKind};

match error.ffmpeg_kind() {
    Some(FfmpegErrorKind::Http(HttpErrorKind::NotFound)) => show_missing_video(),
    Some(FfmpegErrorKind::Io(ErrorKind::TimedOut)) => show_timeout(),
    Some(FfmpegErrorKind::InvalidData) => show_invalid_media(),
    _ => report(error),
}
```

本地文件路径错误和已识别的硬解错误仍分别通过 `Error::Io` 和 `Error::Hardware` 返回。

## FFmpeg 日志

默认关闭 FFmpeg 日志。启用 `video-player/tracing` 后，日志会以 `ffmpeg` 为 target、按 FFmpeg 级别发送到应用的 tracing subscriber。应用可在打开播放器前安装全局 subscriber，再按 target 和级别过滤。播放器首次打开媒体时会安装进程级 FFmpeg 日志回调。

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
use video_player::wgpu30::{Error, MediaInput, Player, PlayerOptions, wgpu};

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
        Player::open_input(input, adapter, &descriptor, method.apply(PlayerOptions::default()))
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
use video_player::wgpu30::{MediaInput, Player, PlayerOptions, wgpu};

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
use video_player::wgpu30::{HardwareAcceleration, Player, PlayerOptions, wgpu};

async fn open_file(adapter: &wgpu::Adapter) -> Result<Player, video_player::wgpu30::Error> {
    let options = PlayerOptions {
        hardware: HardwareAcceleration::Preferred,
        audio: true,
        volume: 0.8,
        ..Default::default()
    };
    // 播放器和所有 GPU 队列操作都由同一渲染线程管理。
    let mut player = unsafe {
        Player::open("video.mp4", adapter, &wgpu::DeviceDescriptor::default(), options).await?
    };
    player.play();
    Ok(player)
}
```

打开时处于暂停状态。每帧调用 `update()`，收到新纹理时更新显示，返回 `None` 时继续显示上一帧。输出纹理由播放器内部的纹理池提供：只要 `VideoFrame` 还活着，它的纹理内容就保持不变；一旦丢弃，纹理回到池中并可能被后续帧写入。所以显示中的那一帧必须一直持有，`examples/play.rs` 就是把当前 `VideoFrame` 存到下一帧到达时才替换，这样预读解码就不会写进屏幕上的纹理，稳态下也不再每帧分配新纹理。通过 `device()` 和 `queue()` 获取播放器使用的设备和队列。若已经有同设备的渲染资源，可使用 `VulkanDevice::request` 配合 `open_vulkan`，或用 `open_software` 接入普通 wgpu 设备。播放、暂停、音量、是否解码音频和预缓冲均可配置。静音且无需输出设备时设置 `audio: false`。

Vulkan 零拷贝入口要求调用方串行化播放器更新与同一 Vulkan 设备上的相关队列提交。典型接法是在同一渲染线程调用 `update`、提交应用渲染命令并销毁播放器。硬解互操作在归还解码表面前同步等待 GPU 转换完成。颜色转换提供 SDR 矩阵和范围处理，暂未实现 HDR tone mapping。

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

egui 和 iced 控件负责展示视频帧。应用可读取这些快照、比较状态变化，并据此生成自己的 UI 消息。

## egui 和 iced 控件

组件封装位于独立 crate，不再通过 feature 编译进核心库；根 crate 的 `egui`、`iced` feature 只负责重导出对应 crate。两个 feature 独立，默认均关闭。解码、播放控制和音频仍由 `Player` 管理。

### egui 0.38.1（wgpu 30）

启用 `video-player/egui`，对应 `video-player-egui` crate，UI 使用 `egui-wgpu` 0.38.1，wgpu 版本为 30。用 UI 渲染器现有的 device 和 queue 创建 `Player::open_on_device`，播放后在每次构建 UI 前调用 `VideoWidget::update`。控件直接注册解码输出的 wgpu 纹理，并复用纹理池中已有的注册。

```rust,ignore
let active = video.update(&mut player, egui_wgpu_renderer)?;
video.show(ui, egui::vec2(640.0, 360.0));
if active {
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(16));
}
```

创建控件用 `video_player::egui::VideoWidget::default()`。在长期存活的 egui 渲染器中移除控件时，调用 `video.clear(egui_wgpu_renderer)` 释放注册。请在当次绘制命令提交前保留控件和当前帧，下一次 UI 更新再替换帧。

### iced 0.14.0（wgpu 27）

启用 `video-player/iced`，对应 `video-player-iced` crate，使用最新稳定版 iced 0.14.0 及其对应的 wgpu 27。应用使用同一 iced 依赖并启用 `wgpu` 功能，让控件和播放器共享 wgpu 27 的设备和队列。

```toml
iced = { version = "0.14.0", features = ["wgpu"] }
```

创建 `video_player::iced::VideoWidget::default()`，先把控件放进窗口。首次渲染后，`video.gpu()` 提供 `Player::open_on_device` 所需的设备和队列。在定时消息中检查设备是否就绪，打开并启动播放器，再调用 `video.update(&mut player)`。返回 `true` 时继续调度，恢复播放时重新启动定时消息。

```rust,ignore
// 在应用的 view 函数中返回 iced::Element<'_, Message>
video.view(iced::Length::Fill, iced::Length::Fill).into()
```

控件通过 iced 的 `Primitive` 直接采样播放器纹理，在 iced 的渲染 pass 内居中绘制并保留宽高比。控件同时持有当前帧，避免纹理在绘制期间被播放器回收。

`VideoRenderer` 持有 presentation pipeline，并按裁剪坐标缓存矩形 uniform，按裁剪坐标和纹理缓存绑定组。缓存有固定上限。绘制在 pass 末尾时，`draw_last` 可省去恢复调用方绑定的命令。
