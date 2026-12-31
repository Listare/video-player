# Android、iOS 与 WASM 平台支持评估

本文档评估将 `video-player` 工作区扩展至 **Android**、**iOS** 与 **WASM (Web)** 平台的可行性、技术路线、架构调整点与工作量估算。评估基于当前工作区分层：

- `video-player-core`：FFmpeg 9 解复用/解码、音频输出与播放公共类型；
- `video-player-wgpu-27` / `video-player-wgpu-30`：GPU 零拷贝导入、平面转换与 `VideoRenderer`；
- `video-player-ui`：与 GUI 无关的配置、状态控制器、触屏手势、悬停预览与本地化；
- `video-player-egui` / `video-player-iced`：双前端集成与运行器。

核心原则：**保持 wgpu 高性能渲染层与 GUI 集成层职责分离；Web 平台如后续支持，应采用浏览器原生 WebCodecs / WebGPU / Web Audio 路径，而非将 FFmpeg 编译为 WASM。当前结论：Android、iOS 与 WASM (Web) 均暂时不做，本文档仅作技术评估存档。**

---

## 1. 总体对比

| 维度 | Android (aarch64 / x86_64) | iOS (aarch64) | WASM / Web (wasm32) |
| --- | --- | --- | --- |
| 推荐解码方案 | FFmpeg `mediacodec` 或直连 NDK `AMediaCodec` | `VideoToolbox`（与 macOS 共享） | **WebCodecs (`VideoDecoder` / `AudioDecoder`)**，回退 `<video>` |
| GPU 零拷贝路径 | `AHardwareBuffer` → Vulkan `VK_ANDROID_external_memory_android_hardware_buffer` → wgpu Vulkan | `CVPixelBuffer` (`IOSurface`) → `CVMetalTextureCache` → wgpu Metal | `VideoFrame` → `copy_external_image_to_texture`（或 `GPUExternalTexture`） |
| 音频输出 | Oboe (AAudio / OpenSL ES) 或 `cpal` Android 后端 | CoreAudio + `AVAudioSession` | Web Audio API (`AudioWorklet` / `AudioBufferSourceNode`) |
| 字幕与色彩 | libass 可交叉编译；HDR 依赖 `Surface` / Vulkan 扩展 | 需处理 App Store 许可与动态库打包 | Canvas 2D / WebGL / `SubtitlesOctopus` 或原生 WebVTT/文本渲染 |
| GUI 前端现状 | `egui` + `winit` (`android-activity`) 可用；`iced` 移动端仍属实验 | `egui` + `winit` iOS 可用；`iced` 移动端实验 | `egui` (`eframe` / `winit` web) 成熟；`iced` Web 支持有限 |
| 架构改造量 | 中（交叉编译 + Vulkan 外部内存导入 + 生命周期） | 中高（与 macOS 联动，需先完成 Metal/VideoToolbox） | 高（需拆分 `core` 纯 Rust 类型层并新增 `video-player-web`） |
| 当前结论 | **暂时不做** | **暂时不做** | **暂时不做** |

---

## 2. Android 评估

### 2.1 解码与零拷贝

- **硬解路径**：Android NDK 提供 `AMediaCodec`（API 21+）与 `AHardwareBuffer`（API 26+，结合 `AImageReader` 获取硬件缓冲）。
  - 方案 A（沿用 FFmpeg）：交叉编译 FFmpeg 9 并启用 `--enable-mediacodec --enable-jni`，复用现有 `video-player-core` 解复用、网络协议（HTTP/HLS/RTSP）、音轨/字幕与 `atempo` 倍速逻辑。通过 `AV_HWDEVICE_TYPE_MEDIACODEC` 解码，优先尝试 `AHardwareBuffer` 零拷贝，失败回退 CPU 回读或软解。
  - 方案 B（纯 NDK `AMediaExtractor` + `AMediaCodec`）：安装包体积小、无 FFmpeg 许可与交叉编译负担，但容器/网络协议/内嵌字幕/PGS/ASS 覆盖度远不如 FFmpeg。
- **wgpu 零拷贝**：wgpu 在 Android 上主推 Vulkan（API 28+ 稳定，GL ES 作为低端回退）。
  - 通过 `VK_ANDROID_external_memory_android_hardware_buffer` 与 `VK_KHR_sampler_ycbcr_conversion` 将 `AHardwareBuffer` 导入 `wgpu-hal` 的 Vulkan 纹理，再复用现有 `shared/wgpu` 的 NV12/P010 着色器管线渲染到 RGBA8 / RGB10A2。
  - 若设备不支持上述 Vulkan 扩展或使用 GL ES 后端，则回退到回读 YUV 平面上传。

### 2.2 音频、打包与生命周期

- **音频**：`rodio` / `cpal` 已支持 Oboe（AAudio / OpenSL ES），需在 `Cargo.toml` 为 Android 启用 `cpal` 对应特性并处理音频焦点（AudioFocus）与耳机拔出中断。
- **构建与分发**：需在 CI 中配置 Android NDK + `cargo-ndk` 及预编译的 `libav*` `.so`（至少 `arm64-v8a`，可选 `armeabi-v7a` / `x86_64` 模拟器）。
- **窗口与表面生命周期**：Android 退到后台会销毁 `ANativeWindow` / `wgpu::Surface`，运行器与播放器需支持在不重建解码器的前提下暂停呈现并在 `Resumed` 后重新配置 Surface。触屏手势已在 `video-player-ui::TouchGestureRecognizer` 提供基础能力。

### 2.3 主要风险与结论

- **风险**：不同厂商 SoC 的 `AMediaCodec` 对非对齐分辨率、颜色空间与 `AHardwareBuffer` 格式差异较大，必须在真机矩阵（高通、联发科、三星/谷歌）验证，且交叉编译与维护成本较高。
- **结论**：**暂时不做。** 未来如有明确移动端需求，再采用方案 A（FFmpeg `mediacodec` + `AHardwareBuffer` Vulkan 零拷贝）。

---

## 3. iOS 评估

### 3.1 解码与零拷贝

- **与 macOS 共享基础设施**：iOS 与 macOS 共用 `VideoToolbox`（`VTDecompressionSession`）和 `Metal`（`CVMetalTextureCacheCreateTextureFromImage`）。按当前 `TODO.md` 约定，应先在 macOS 实机完成 `VideoToolbox` + `Metal` 零拷贝，再自然扩展到 iOS。
- **零拷贝路径**：`VideoToolbox` 输出 `CVPixelBufferRef`（底层为 `IOSurface`，NV12 或 P010）→ `CVMetalTextureCache` 创建 Y/UV `MTLTexture` → 通过 `wgpu-hal` Metal 后端导入 → 复用现有 WGSL 色彩/HDR 转换管线。

### 3.2 许可、音频与平台集成

- **FFmpeg 许可与 App Store**：iOS 分发若使用 LGPL 版本的 FFmpeg，需以动态 `.xcframework` 形式打包，或遵循 LGPL 重新链接要求；若不启用 GPL 组件（`--disable-gpl`），合规成本可控。若希望完全避开 FFmpeg 打包，也可针对常见 MP4/HLS 场景提供可选的 `AVFoundation` / `VideoToolbox` 原生后端。
- **音频与后台行为**：需配置 `AVAudioSession` 类别（`.playback`），处理来电/闹钟中断及路由变化（蓝牙/AirPlay）。
- **画中画与手势**：iOS 系统级画中画需接入 `AVPictureInPictureController`（基于 `AVSampleBufferDisplayLayer`），与桌面端多窗口画中画机制不同，应由宿主应用层桥接。

### 3.3 结论

- **暂时不做。** 需先在具备 Apple 实机后完成 macOS `VideoToolbox` + `Metal` 互操作，未来如有明确 iOS 需求再评估 `.xcframework` 打包、`AVAudioSession` 与 `winit` iOS 生命周期适配。

---

## 4. WASM / Web 评估（基于 WebCodecs，不使用 FFmpeg）

### 4.1 为什么不在 Web 端使用 FFmpeg-WASM

1. **包体积过大**：完整 FFmpeg 编译到 WASM 通常在 10–30 MB（压缩后仍有数 MB），严重拖慢首屏加载。
2. **无硬件加速**：WASM 中只能执行 CPU 软解，4K / 60fps / HEVC / AV1 在浏览器中发热与掉帧严重。
3. **线程限制**：多线程 WASM 依赖 `SharedArrayBuffer`，强制要求服务端配置 `COOP` / `COEP` 响应头，容易与第三方 CDN / 嵌入式页面冲突。

### 4.2 推荐架构：`video-player-web`（WebCodecs + WebGPU/WebGL + Web Audio）

```text
媒体流 (Fetch / ReadableStream)
  ├── 纯 Rust 解复用器 (ISO-BMFF/fMP4, WebM/Matroska, HLS 清单)
  │     ├── 视频压缩包 ──► WebCodecs VideoDecoder ──► VideoFrame
  │     │                     └──► wgpu::Queue::copy_external_image_to_texture (或 GPUExternalTexture)
  │     │                            └──► 复用现有 VideoRenderer / WGSL 渲染与色彩管线
  │     ├── 音频压缩包 ──► WebCodecs AudioDecoder ──► AudioData
  │     │                     └──► Web Audio API (AudioWorklet 环形缓冲 + 倍速/音量控制)
  │     └── 字幕包 ──────► 复用纯 Rust SRT/ASS 文本解析器 (WebVTT / Canvas 叠层)
  └── 兼容回退路径 (不支持 WebCodecs 或 Safari 受限编码 / HLS 原生)
        └── HTMLVideoElement (<video>) ──► copy_external_image_to_texture ──► wgpu 纹理
```

### 4.3 工作区拆解与代码复用

当前 `video-player-core` 在 `build.rs` 中无条件链接 FFmpeg C 库，因此 `video-player-ui` 无法直接面向 `wasm32-unknown-unknown` 编译。推进 WASM 支持前需做一次轻量拆分：

1. **拆分纯 Rust 公共类型层（或将 FFmpeg 置于 `ffmpeg` feature 下）**：
   - 将 `PlaybackBackend`、`PlaybackStatus`、`PlaybackInfo`、`VideoStreamInfo`、`Track`、`Chapter`、`PlaylistSnapshot`、`Subtitles`（SRT/ASS 文本解析）、`HookError`、`HdrMetadata` 等纯 Rust 类型剥离出 FFmpeg FFI 依赖。
   - 拆分后，`video-player-ui`（配置、控制器、快捷键、触屏手势、本地化）无需任何 FFmpeg 依赖即可直接编译到 `wasm32-unknown-unknown`！
2. **新增 `crates/video-player-web`（可选 feature `web`）**：
   - 通过 `web-sys` 绑定 `VideoDecoder`、`AudioDecoder`、`VideoFrame`、`AudioData`、`AudioContext`、`AudioWorkletNode`。
   - **解复用**：选用纯 Rust 轻量解复用器（如 `mp4parse` / `symphonia` / 自研 fMP4 + WebM 解析），通过 `Fetch` + HTTP `Range` 请求支持点播定位与缓冲统计。
   - **纹理导入**：wgpu 的 WebGPU / WebGL2 后端提供 `Queue::copy_external_image_to_texture`（支持 `VideoFrame` 与 `HtmlVideoElement`），零拷贝 `importExternalTexture` 可随 wgpu 上游稳定后接入。
   - **音画同步**：以 `AudioContext::current_time()` 为主时钟（对应桌面端 `rodio` 时钟），通过 `VideoFrame::timestamp` 调度呈帧，并在每帧用完后立即调用 `VideoFrame::close()` 防止浏览器 GPU 内存泄漏。
   - **兼容回退**：当 `window.VideoDecoder` 不可用或编码不受支持（例如某些浏览器下的 HLS / DRM 流）时，自动回退到隐藏的 `HTMLVideoElement` 驱动并上传到同一个 wgpu 纹理接口。

### 4.4 浏览器兼容性与限制

| 能力 | Chrome / Edge | Firefox | Safari (macOS / iOS) |
| --- | --- | --- | --- |
| WebCodecs `VideoDecoder` | 94+ 完整支持 | 130+ 支持 | 16.4+ 支持（部分编码受限） |
| WebGPU (`wgpu` webgpu) | 113+ 默认开启 | 141+ 逐步开启 | 26+ 支持（旧版需回退 WebGL2） |
| `AudioWorklet` | 66+ | 76+ | 14.1+ |
| 本地文件访问 | `<input type="file">` / File System Access API | `<input type="file">` | `<input type="file">` |
| 自定义 HTTP Header / Referer | 受浏览器 CORS 与安全头限制（无法覆盖 `Referer`/`User-Agent`） | 同左 | 同左 |

- **功能差异声明**：Web 端受浏览器沙箱限制，不支持任意本地路径访问、无法任意伪造 `Referer`/`User-Agent` 请求头，且本地 MKV 片段导出需改用 WebCodecs `VideoEncoder` + 浏览器端封装（如 WebM/MP4 muxer）下载 `Blob`。

---

## 5. 结论与后续参考

- **Android、iOS 与 WASM (Web) 目前均暂时不做**，不纳入近期开发与维护计划；本文档保留作为后续跨平台扩展的技术参考。
- 若未来决定支持 Web 端，建议按两步推进：
  1. **架构解耦**：将 `video-player-core` 中的纯 Rust 公共类型与 FFmpeg FFI 解耦（或通过 `ffmpeg` feature 门控），使 `video-player-ui` 通过 `cargo check --target wasm32-unknown-unknown`。
  2. **Web 原型**：新增 `crates/video-player-web`，基于 WebCodecs `VideoDecoder` + `AudioDecoder` + `copy_external_image_to_texture` 实现原型，并补齐 `<video>` 回退路径。
