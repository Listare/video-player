# 更新日志

## 未发布

- egui 和 iced 新增设置面板、连续倍速滑块（`0.25×–4×`）、快捷键在线配置与重置、进度条悬停预览（时间戳、章节与本地文件后台缩略图）、触屏手势识别（点击、双击快进退、滑动快进退与调音量）以及无障碍标签和焦点指示。`Controls` 新增 `settings`、`hover_preview` 和 `touch_gestures` 字段。
- `video-player-iced` 新增 `fonts` 模块，提供 `VIDEO_PLAYER_CJK_FONT` 覆盖与 `cosmic-text` 中文字体回退验证测试。
- 新增 [Android、iOS 与 WASM (WebCodecs) 平台支持评估](docs/platform-evaluation.md)。
- 支持显示矩阵镜像、10 位输出、HDR 直通与静态元数据传递。可用 `icc` 启用显示器校正。
- 支持内嵌位图字幕、跳转字幕预读和可选的 `ass` 字体、样式、定位及动画渲染。
- 支持 5.1 和 7.1 输出协商。新增 `PlayerOptions.audio_layout`、`PlayerOptions.output`、`InputOptions.display_profile` 与 `Controls.tools`。
- 增加版本化播放列表快照和可选 `serde` 支持。两个 GUI 都提供章节、逐帧、循环、播放列表、截图和片段导出。

- egui 和 iced 支持可选后台模式。两个 minimal 示例采用后台打开、解码、定位和切轨，支持取消和换源。egui 事件回调只分发新增事件。
- 后台播放器支持可定位 HTTP 点播断流重连，新增 `WorkerStage::Reconnecting`、重连计数和命令完成状态。
- 新增音频输出枚举、运行时切换和输出流报错后尝试恢复默认设备的逻辑。
- `PlaybackCommand` 增加音频设备名称后改为仅支持 `Clone`，不再实现 `Copy`。使用 egui 的 `RunnerOptions` 结构体字面量时请补充 `background` 或使用 `..Default::default()`。
- egui 和 iced 新增中英文轨道菜单。播放器和后台线程支持播放中切换音视频轨和文本字幕，直播源支持按后续字幕包切换。使用结构体字面量创建 `Controls` 时需补充 `tracks` 字段。
- 增加旋转、像素宽高比、媒体与轨道信息、选轨、文本字幕、章节和纯音频播放。
- 新增保调倍速、向前逐帧、区间和整部循环、PNG 截图、本地 MKV 片段导出、播放列表和内存续播位置。
- wgpu 27 和 30 共用 YUV 平面上传、BT.2020 转换及 PQ、HLG 到 SDR 的映射。Vulkan 导入增加 P010 路径。解码日志不再逐设备输出候选表。
- 新增可取消的后台探测、专用播放线程以及同步播放事件。原有同步播放器接口仍然可用。
- 默认音频输出新增 FFmpeg 9 libavfilter 依赖。可关闭默认 feature 构建无音频输出版本。根 crate 最低 Rust 版本为 1.95。
- 使用结构体字面量构造 `InputOptions` 时请补充 `..Default::default()`。视频流和帧元数据也增加了字段。纯音频输入通过 `video().index.is_none()` 判断。
