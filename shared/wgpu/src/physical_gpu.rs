//! Strict physical-device matrix. Invoked by scripts/test-gpu.py.
use super::*;
use crate::SelectionOptions;
use std::{env, io::Cursor, path::PathBuf};
use wgpu::TextureFormat;

fn setup(fmt: TextureFormat) -> (PathBuf, wgpu::Adapter, SelectionOptions, PlayerOptions) {
    let backend = env::var("VIDEO_PLAYER_GPU")
        .unwrap()
        .parse::<HardwareBackend>()
        .unwrap();
    let filter = env::var("VIDEO_PLAYER_ADAPTER")
        .unwrap_or_default()
        .to_lowercase();
    let selection = SelectionOptions {
        backend: Some(backend),
        ..Default::default()
    };
    let adapter = devices::enumerate_adapters_sync(selection)
        .into_iter()
        .find(|adapter| {
            let info = adapter.get_info();
            matches!(
                info.device_type,
                wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
            ) && info.name.to_lowercase().contains(&filter)
        })
        .expect("no matching physical GPU, check VIDEO_PLAYER_ADAPTER and graphics drivers");
    let info = adapter.get_info();
    eprintln!("{backend:?} {fmt:?} on {} ({:?})", info.name, info.backend);
    let path = PathBuf::from(env::var_os("VIDEO_PLAYER_FIXTURES").unwrap()).join(
        if fmt == TextureFormat::NV12 {
            "nv12.mp4"
        } else {
            "p010.mp4"
        },
    );
    (
        path,
        adapter,
        selection,
        PlayerOptions {
            audio: false,
            ..Default::default()
        },
    )
}

fn pixels(player: &Player, frame: &VideoFrame) -> Vec<u8> {
    let png = frame
        .screenshot_png(player.device(), player.queue())
        .unwrap();
    let mut reader = png::Decoder::new(Cursor::new(png)).read_info().unwrap();
    let mut bytes = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut bytes).unwrap();
    assert_eq!((info.width, info.height), (640, 360));
    assert_eq!(info.color_type, png::ColorType::Rgba);
    bytes
}

fn compare(reference: &[u8], actual: &[u8]) {
    assert_eq!(reference.len(), actual.len());
    let error: u64 = reference
        .iter()
        .zip(actual)
        .map(|(x, y)| u64::from(x.abs_diff(*y)))
        .sum();
    let mean = error as f64 / (640. * 360. * 3.);
    assert!(mean < 2., "mean absolute RGB error {mean}");
}

fn zero_copy(fmt: TextureFormat) {
    let (path, adapter, selection, options) = setup(fmt);
    let method = DecodeMethod::ZeroCopy(selection.backend.unwrap());
    let descriptor = Default::default();
    let mut hardware = if selection.backend == Some(HardwareBackend::D3d11va) {
        // Match the FFmpeg D3D11 adapter to the DX12 renderer's LUID on
        // hybrid systems. An implicit D3D11 device can pick another GPU.
        let strict = SelectionOptions {
            readback: false,
            software: false,
            ..selection
        };
        let (device, queue) =
            pollster::block_on(strict.request_render_device(&adapter, &descriptor)).unwrap();
        strict
            .select_on_device(MediaInput::open(&path).unwrap(), &device, &queue, options)
            .unwrap()
    } else {
        // SAFETY: only this thread owns the shared Vulkan Video queue.
        // Readbacks complete before the next update or player destruction.
        pollster::block_on(unsafe { Player::open(&path, &adapter, &descriptor, method, options) })
            .unwrap()
    };
    let mut reference = Player::open_on_device(
        &path,
        hardware.device(),
        hardware.queue(),
        DecodeMethod::Software,
        options,
    )
    .unwrap();
    let mut held = None;
    for second in [0, 1] {
        if second != 0 {
            hardware.seek(Duration::from_secs(second)).unwrap();
            reference.seek(Duration::from_secs(second)).unwrap();
        }
        let hw = next_frame(&mut hardware);
        let sw = next_frame(&mut reference);
        assert_eq!(hw.position, sw.position);
        assert_eq!(hw.path, method);
        assert_eq!(hardware.renderer.imported_format, Some(fmt));
        let bytes = pixels(&hardware, &hw);
        compare(&pixels(&reference, &sw), &bytes);
        if let Some((first, saved)) = &held {
            assert_eq!(&pixels(&hardware, first), saved);
            assert_ne!(&bytes, saved);
        } else {
            held = Some((hw, bytes));
        }
    }
}

fn next_frame(p: &mut Player) -> VideoFrame {
    for _ in 0..128 {
        if let Some(f) = p.update().unwrap() {
            return f;
        }
    }
    panic!("no frame after seek");
}

fn fallback(fmt: TextureFormat) {
    let (path, adapter, selection, options) = setup(fmt);
    // A plain device lacks the external import extensions / planar features
    // or shared Vulkan Video context. Keep zero-copy enabled in the policy.
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    let open = |readback| {
        let selection = SelectionOptions {
            readback,
            ..selection
        };
        selection
            .select_on_device(MediaInput::open(&path).unwrap(), &device, &queue, options)
            .unwrap()
    };
    let mut auto = open(true);
    let frame = next_frame(&mut auto);
    assert!(
        frame.path == DecodeMethod::Readback(selection.backend.unwrap())
            || frame.path == DecodeMethod::Software
    );
    eprintln!("fallback {:?}", frame.path);
    let mut sw = open(false);
    let reference = next_frame(&mut sw);
    assert_eq!(reference.path, DecodeMethod::Software);
    compare(&pixels(&sw, &reference), &pixels(&auto, &frame));
}

#[test]
#[ignore = "requires a physical GPU and scripts/test-gpu.py"]
fn zero_copy_nv12() {
    zero_copy(TextureFormat::NV12)
}
#[test]
#[ignore = "requires a physical GPU and scripts/test-gpu.py"]
fn zero_copy_p010() {
    zero_copy(TextureFormat::P010)
}
#[test]
#[ignore = "requires a physical GPU and scripts/test-gpu.py"]
fn fallback_nv12() {
    fallback(TextureFormat::NV12)
}
#[test]
#[ignore = "requires a physical GPU and scripts/test-gpu.py"]
fn fallback_p010() {
    fallback(TextureFormat::P010)
}
