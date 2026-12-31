use super::*;
use crate::{DecodeMethod, PlayerOptions, SelectionOptions};
use std::{path::PathBuf, thread, time::Instant};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os("VIDEO_PLAYER_FIXTURES").unwrap()).join(name)
}
fn software(name: &str) -> PlayerRequest {
    let mut r = PlayerRequest::new(fixture(name));
    r.selection.zero_copy = false;
    r.selection.readback = false;
    r.options.audio = false;
    r
}
fn adapter() -> wgpu::Adapter {
    let instance = wgpu::Instance::default();
    pollster::block_on(instance.request_adapter(&Default::default())).unwrap()
}
fn graphics() -> (wgpu::Device, wgpu::Queue) {
    let adapter = adapter();
    pollster::block_on(SelectionOptions::default().request_render_device(
        &adapter,
        &wgpu::DeviceDescriptor {
            required_features: adapter.features() & wgpu::Features::TIMESTAMP_QUERY,
            ..Default::default()
        },
    ))
    .unwrap()
}
fn ready(worker: &PlaybackWorker, n: u64) -> WorkerUpdate {
    let begin = Instant::now();
    loop {
        let out = worker.poll();
        assert!(out.error.is_none(), "{:?}", out.error);
        if out.stage == WorkerStage::Ready && out.processed >= n {
            return out;
        }
        assert!(begin.elapsed() < Duration::from_secs(15), "{:?}", out.stage);
        thread::sleep(Duration::from_millis(10));
    }
}
#[test]
#[ignore = "scripts/test-p1.sh"]
fn p1_hls() {
    let (d, q) = graphics();
    let mut r = software("master.m3u8");
    r.worker.hls = Some(crate::HlsOptions {
        max_bitrate: Some(100000),
        ..Default::default()
    });
    let w = PlaybackWorker::start(r, &d, &q).unwrap();
    let initial = ready(&w, 0);
    assert_eq!(initial.video.unwrap().dimensions, Some((160, 120)));
    let h = initial.hls.unwrap();
    assert_eq!(h.bitrate, Some(100000));
    assert_eq!(h.window, Duration::from_secs(8));
    w.send(PlaybackCommand::HlsBitrate(None)).unwrap();
    let high = ready(&w, 1);
    assert_eq!(high.hls.unwrap().bitrate, Some(900000));
    assert_eq!(high.video.unwrap().dimensions, Some((320, 240)));
    let mut adaptive = software("master.m3u8");
    adaptive.worker.hls = Some(Default::default());
    let auto = PlaybackWorker::start(adaptive, &d, &q).unwrap();
    auto.send(PlaybackCommand::Play).unwrap();
    let begin = Instant::now();
    while ready(&auto, 1).hls.unwrap().bitrate != Some(900000) {
        assert!(begin.elapsed() < Duration::from_secs(6));
        thread::sleep(Duration::from_millis(50));
    }
    drop(auto);
    let mut r = software("live.m3u8");
    r.worker.hls = Some(Default::default());
    let live = PlaybackWorker::start(r, &d, &q).unwrap();
    assert_eq!(
        ready(&live, 0).hls.unwrap().live_delay,
        Some(Duration::from_secs(3))
    );
    live.send(PlaybackCommand::LiveDelay(Duration::from_secs(5)))
        .unwrap();
    assert_eq!(
        ready(&live, 1).hls.unwrap().live_delay,
        Some(Duration::from_secs(5))
    );
    live.send(PlaybackCommand::Seek(Duration::from_secs(1)))
        .unwrap();
    assert_eq!(
        ready(&live, 2).hls.unwrap().live_delay,
        Some(Duration::from_secs(7))
    );
}

#[test]
#[ignore = "scripts/test-p1.sh"]
fn p1_expired_and_hooks() {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::atomic::{AtomicBool, Ordering},
    };
    struct Refresh(bool);
    impl crate::SourceProvider for Refresh {
        fn resolve(&mut self, reason: crate::SourceResolveReason) -> crate::SourceState {
            assert_eq!(reason, crate::SourceResolveReason::Reconnect);
            if std::mem::replace(&mut self.0, true) {
                crate::SourceState::Ready(software("test.mp4"))
            } else {
                crate::SourceState::Pending
            }
        }
    }
    let instance = wgpu::Instance::default();
    #[cfg(wgpu_27)]
    let adapters = instance.enumerate_adapters(wgpu::Backends::all());
    #[cfg(wgpu_30)]
    let adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::all()));
    eprintln!("worker adapters={}", adapters.len());
    let target = adapters.last().unwrap().clone();
    struct Hooks(Arc<AtomicBool>, wgpu::Adapter);
    impl crate::SelectionHooks for Hooks {
        fn filter(&mut self, c: &crate::DecoderCandidate<'_>) -> bool {
            *c.adapter == self.1
        }
        fn on_selected(&mut self, c: &crate::DecoderCandidate<'_>, _: &crate::OpenedPlayer) {
            assert_eq!(c.method, DecodeMethod::Software);
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut r = software("test.mp4");
    r.source = format!("http://{}/expired", listener.local_addr().unwrap()).into();
    thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let _ = s.read(&mut [0; 4096]).unwrap();
        s.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .unwrap();
    });
    let selected = Arc::new(AtomicBool::default());
    let flag = selected.clone();
    let expected = target.clone();
    r.worker.hooks = Some(Arc::new(move || {
        Box::new(Hooks(flag.clone(), target.clone()))
    }));
    r.worker.retry.initial = Duration::ZERO;
    r.worker.retry.attempts = 1;
    r.worker.refresh = Some(Arc::new(|| Box::new(Refresh(false))));
    let w = PlaybackWorker::start_on_adapters(r, adapters).unwrap();
    let out = ready(&w, 0);
    assert!(out.graphics.is_some() && selected.load(Ordering::SeqCst));
    assert_eq!(out.graphics.unwrap().0, expected);
    assert_eq!(out.reconnects, 1);
}

#[test]
#[ignore = "scripts/test-p1.sh"]
fn p1_media() {
    let (d, q) = graphics();
    let open = |name| {
        Player::open_on_device(
            fixture(name),
            &d,
            &q,
            DecodeMethod::Software,
            software(name).options,
        )
        .unwrap()
    };
    let mut p = open("field.mkv");
    let png = p.update().unwrap().unwrap().screenshot_png(&d, &q).unwrap();
    let mut reader = png::Decoder::new(std::io::Cursor::new(png))
        .read_info()
        .unwrap();
    let mut data = vec![0; reader.output_buffer_size().unwrap()];
    reader.next_frame(&mut data).unwrap();
    assert!(data.as_chunks::<4>().0.iter().all(|px| px[0] < 5));
    if d.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
        assert!(p.playback_info().gpu_conversion.is_some());
    }
    let mut p = open("test.mp4");
    let mut b = p.buffer_policy();
    b.frames = 2.try_into().unwrap();
    b.cache_bytes = 64000;
    p.set_buffer_policy(b).unwrap();
    p.play();
    for _ in 0..32 {
        p.update().unwrap();
    }
    let info = p.playback_info();
    assert!(
        info.input.cached_bytes > 0
            && !info.input.demux_time.is_zero()
            && !info.input.decode_time.is_zero()
    );
    p.seek(Duration::from_secs(2)).unwrap();
    assert_eq!(p.playback_info().input.cached_bytes, 0);
    let mut r = software("test.mp4");
    r.source = "https://secret@example.test/a?token=secret".into();
    r.media
        .headers
        .push(("Authorization".into(), "Bearer secret".into()));
    r.media.options.push(("headers".into(), "secret".into()));
    let report = crate::diagnostic_report(&r, &info, Some("secret"));
    assert!(
        report.contains("https") && !report.contains("secret") && !report.contains("Authorization")
    );
}

#[test]
#[ignore = "requires a real VA-API device"]
fn p1_vaapi() {
    let (d, q) = graphics();
    let method = DecodeMethod::ZeroCopy(crate::HardwareBackend::Vaapi);
    let mut p = Player::open_on_device(
        fixture("test.mp4"),
        &d,
        &q,
        method,
        software("test.mp4").options,
    )
    .unwrap();
    let first = p.update().unwrap().unwrap();
    let before = first.screenshot_png(&d, &q).unwrap();
    for _ in 0..100 {
        p.step_forward().unwrap();
        let f = p.update().unwrap().unwrap();
        assert_eq!(f.path, method);
    }
    assert_eq!(before, first.screenshot_png(&d, &q).unwrap());
}

#[test]
#[ignore = "requires a real sound device"]
fn p1_audio() {
    let (d, q) = graphics();
    let mut p = Player::open_on_device(
        fixture("test.mp4"),
        &d,
        &q,
        DecodeMethod::Software,
        PlayerOptions {
            audio: true,
            volume: 0.,
            ..Default::default()
        },
    )
    .unwrap();
    p.play();
    let names = crate::audio_output_devices().unwrap();
    eprintln!("devices={names:?}");
    let named = names
        .iter()
        .find(|n| n.as_str() == "default")
        .or_else(|| names.iter().find(|n| n.as_str() == "pipewire"))
        .expect("requires a named default or pipewire output");
    for name in [None, Some(named.as_str()), None] {
        p.set_audio_device(name).unwrap();
        let start = p.position();
        let now = Instant::now();
        let mut pts = Duration::ZERO;
        while now.elapsed() < Duration::from_millis(1300) {
            if let Some(f) = p.update().unwrap() {
                pts = f.position;
            }
            thread::sleep(Duration::from_millis(3));
        }
        let info = p.playback_info();
        let audio = start
            + info
                .mixer_position
                .unwrap()
                .saturating_sub(info.audio_latency.unwrap());
        eprintln!(
            "output={name:?} video={pts:?} audio={audio:?} latency={:?}",
            info.audio_latency
        );
        assert!(
            pts > start + Duration::from_millis(800)
                && pts.abs_diff(audio) < Duration::from_millis(80)
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "scripts/test-p1.sh with VIDEO_PLAYER_TEST_HOTPLUG=1"]
fn p1_hotplug() {
    // Only replace an isolated fixture, never the process user's ALSA config.
    let path = fixture("hotplug.conf");
    assert_eq!(
        std::env::var_os("ALSA_CONFIG_PATH").unwrap(),
        path.as_os_str()
    );
    let (d, q) = graphics();
    let mut player = Player::open_on_device(
        fixture("test.mp4"),
        &d,
        &q,
        DecodeMethod::Software,
        PlayerOptions {
            audio: true,
            volume: 0.,
            ..Default::default()
        },
    )
    .unwrap();
    player.set_audio_device(Some("pulse")).unwrap();
    player.play();
    let start = Instant::now();
    while player.position() < Duration::from_millis(1200)
        || !player.audio_devices().iter().any(|d| d == "pulse")
    {
        assert!(start.elapsed() < Duration::from_secs(4));
        player.update().unwrap();
        thread::sleep(Duration::from_millis(5));
    }
    let before = player.position();
    std::fs::write(
        fixture("replacement.conf"),
        "pcm.!default { type pipewire }\n",
    )
    .unwrap();
    std::fs::rename(fixture("replacement.conf"), path).unwrap();
    while player.audio_device().is_some()
        || player.is_seeking()
        || player.playback_info().mixer_position.unwrap() < Duration::from_millis(250)
    {
        assert!(start.elapsed() < Duration::from_secs(6));
        player.update().unwrap();
        thread::sleep(Duration::from_millis(5));
    }
    assert!(player.is_playing() && player.position() > before);
    assert_eq!(player.volume(), 0.);
}
