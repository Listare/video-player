#![cfg(feature = "core")]

#[cfg(feature = "serde")]
#[test]
fn resume_wire_format() {
    use video_player::PlaylistSnapshot;
    let json = r#"{"version":1,"current":1,"positions_us":[0,1250000]}"#;
    let snapshot: PlaylistSnapshot = serde_json::from_str(json).unwrap();
    assert_eq!(snapshot.restore(2).unwrap().1[1].as_millis(), 1250);
    assert_eq!(serde_json::to_string(&snapshot).unwrap(), json);
}

#[cfg(all(feature = "icc", feature = "wgpu-27", feature = "wgpu-30"))]
macro_rules! reference {
    ($name:ident,$api:ident,$gpu:ident)=>{
        #[test]
        #[ignore = "requires generated 10-bit gray and linear monitor profile"]
        fn $name() {
            use video_player::$api::{MediaInput, Player, SelectionOptions};
            use video_player::{DecodeMethod, DisplayProfile, InputOptions, PlayerOptions, VideoOutput};
            let fixtures = std::path::PathBuf::from(std::env::var_os("VIDEO_PLAYER_FIXTURES").unwrap());
            let bytes = std::fs::read(fixtures.join("linear.icc")).unwrap();
            assert!(DisplayProfile::from_icc(b"invalid").is_err());
            let profile = DisplayProfile::from_icc(&bytes).unwrap();
            let instance = $gpu::Instance::default();
            let adapter =
                pollster::block_on(instance.request_adapter(&$gpu::RequestAdapterOptions::default()))
                    .unwrap();
            let (device, queue) = pollster::block_on(
                SelectionOptions::default().request_render_device(&adapter, &Default::default()),
            )
            .unwrap();
            // Limited 10-bit Y=502 is 50% PQ, about 92.25 nits. The
            // shoulder maps this to 0.480 linear, or 0.722 sRGB.
            for (output, icc, expected) in [
                (VideoOutput::Sdr8, false, 184),
                (VideoOutput::Sdr10, false, 739),
                (VideoOutput::Sdr10, true, 491),
                (VideoOutput::Passthrough10, true, 512),
            ] {
                let opts = InputOptions {
                    display_profile: icc.then(|| profile.clone()),
                    ..Default::default()
                };
                let input = MediaInput::open_with_options(fixtures.join("gray.mkv"), &opts).unwrap();
                let mut player = Player::open_input_on_device(
                    input,
                    &device,
                    &queue,
                    DecodeMethod::Software,
                    PlayerOptions {
                        output,
                        audio: false,
                        ..Default::default()
                    },
                )
                .unwrap();
                let frame = player.update().unwrap().unwrap();
                assert_eq!(frame.source_color, (9, 16));
                let buffer = device.create_buffer(&$gpu::BufferDescriptor {
                    label: None,
                    size: 4,
                    usage: $gpu::BufferUsages::MAP_READ | $gpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                let mut encoder = device.create_command_encoder(&Default::default());
                encoder.copy_texture_to_buffer(
                    frame.texture.as_image_copy(),
                    $gpu::TexelCopyBufferInfo {
                        buffer: &buffer,
                        layout: Default::default(),
                    },
                    $gpu::Extent3d {
                        width: 1,
                        height: 1,
                        depth_or_array_layers: 1,
                    },
                );
                let index = queue.submit([encoder.finish()]);
                buffer
                    .slice(..)
                    .map_async($gpu::MapMode::Read, |r| r.unwrap());
                device
                    .poll($gpu::PollType::Wait {
                        submission_index: Some(index),
                        timeout: None,
                    })
                    .unwrap();
                let mapped = reference!(@map $gpu,buffer);
                let word = u32::from_le_bytes(mapped[..4].try_into().unwrap());
                let bits = if output == VideoOutput::Sdr8 { 8 } else { 10 };
                for i in 0..3 {
                    let code = (word >> (bits * i)) & ((1u32 << bits) - 1);
                    assert!(
                        code.abs_diff(expected) <= 2,
                        "{output:?} ICC={icc}: {code} vs {expected}"
                    );
                }
            }
        }
    };
    (@map wgpu,$buf:ident)=>{$buf.slice(..).get_mapped_range().unwrap()};
    (@map wgpu27,$buf:ident)=>{$buf.slice(..).get_mapped_range()};
}
#[cfg(all(feature = "icc", feature = "wgpu-27", feature = "wgpu-30"))]
reference!(color_27, wgpu27, wgpu27);
#[cfg(all(feature = "icc", feature = "wgpu-27", feature = "wgpu-30"))]
reference!(color_30, wgpu30, wgpu);
