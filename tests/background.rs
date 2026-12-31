//! Exercise both GUI controllers without opening a window.
#![cfg(all(feature = "egui", feature = "iced"))]

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use video_player::{PlayerOptions, Track};

fn fixtures() -> PathBuf {
    PathBuf::from(std::env::var_os("VIDEO_PLAYER_FIXTURES").unwrap())
}

macro_rules! exercise {
    ($gui:ident, $gpu:ident, $tick:expr) => {{
        use video_player::$gui::{
            PlaybackEvent, PlayerRequest, SelectionOptions, VideoPlayer, WorkerStage,
        };
        let selection = SelectionOptions {
            zero_copy: false,
            readback: false,
            ..Default::default()
        };
        let instance = $gpu::Instance::default();
        let adapter =
            pollster::block_on(instance.request_adapter(&$gpu::RequestAdapterOptions::default()))
                .unwrap();
        let (device, queue) =
            pollster::block_on(selection.request_render_device(&adapter, &Default::default()))
                .unwrap();
        let options = PlayerOptions {
            audio: false,
            ..Default::default()
        };
        let mut video = VideoPlayer::builder()
            .background(true)
            .device(&device, &queue)
            .source(fixtures().join("nonexistent"))
            .selection(selection)
            .options(options)
            .build()
            .unwrap();
        let tick = &mut $tick(&device);
        for name in ["rotate.mp4", "switch.mkv"] {
            video
                .set_source_on_device(
                    PlayerRequest::new(fixtures().join(name))
                        .selection(selection)
                        .options(options),
                    &device,
                    &queue,
                )
                .unwrap();
        }
        assert!(video.player().is_none());
        video.pause();
        video.set_speed(1.25).unwrap();
        video.seek(Duration::from_millis(250)).unwrap();
        video.select_track(Track::Video(4)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            tick(&mut video);
            if video
                .take_events()
                .iter()
                .any(|event| matches!(event, PlaybackEvent::TrackChanged(Track::Video(4))))
            {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(video.worker_stage(), Some(WorkerStage::Ready));
        assert_eq!(video.active_tracks().unwrap().video, Some(4));
        assert_eq!(video.video_info().unwrap().dimensions, Some((80, 60)));
        assert_eq!(video.state().unwrap().position, Duration::from_millis(250));
        assert_eq!(video.state().unwrap().speed, 1.25);
        assert!(!video.is_playing());
        video.select_track(Track::Audio(4)).unwrap();
        loop {
            tick(&mut video);
            if video
                .take_events()
                .iter()
                .any(|event| matches!(event, PlaybackEvent::TrackChangeFailed(_)))
            {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(video.error().is_none());
        assert_eq!(video.active_tracks().unwrap().video, Some(4));
        use video_player::$gui::MediaAction;
        let directory = fixtures().join(stringify!($gui));
        std::fs::create_dir_all(&directory).unwrap();
        video.set_output_directory(&directory);
        video.media_action(MediaAction::Screenshot).unwrap();
        video.media_action(MediaAction::Chapter(0)).unwrap();
        video.media_action(MediaAction::MarkA).unwrap();
        video.seek(Duration::from_millis(500)).unwrap();
        video.media_action(MediaAction::MarkB).unwrap();
        video.media_action(MediaAction::LoopAB).unwrap();
        video.media_action(MediaAction::LoopOff).unwrap();
        video.media_action(MediaAction::Export).unwrap();
        while std::fs::read_dir(&directory)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.metadata().unwrap().len() > 0)
            .count()
            < 2
        {
            tick(&mut video);
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        let item = PlayerRequest::new(fixtures().join("bitmap.mkv"))
            .media(video_player::InputOptions {
                subtitle_stream: Some(1),
                ..Default::default()
            })
            .selection(selection)
            .options(options);
        let items = vec![item.clone(), item];
        video.set_playlist(items.clone(), None).unwrap();
        video.media_action(MediaAction::Item(1)).unwrap();
        let saved = video.playlist_snapshot().unwrap();
        assert_eq!(saved.current, 1);
        video.set_playlist(items, Some(&saved)).unwrap();
        video.pause();
        loop {
            tick(&mut video);
            if video.worker_stage() == Some(WorkerStage::Ready)
                && video.state().unwrap().duration.is_some()
            {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        video.media_action(MediaAction::Step).unwrap();
        loop {
            tick(&mut video);
            if !video.state().unwrap().position.is_zero() {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
    }};
}

#[test]
#[ignore = "requires generated fixtures and a GPU adapter"]
fn egui_background() {
    exercise!(egui, wgpu, |device: &wgpu::Device| {
        let mut renderer =
            egui_wgpu::Renderer::new(device, wgpu::TextureFormat::Bgra8Unorm, Default::default());
        move |video: &mut video_player::egui::VideoPlayer| {
            video.update(&mut renderer).unwrap();
        }
    });
}

#[test]
#[ignore = "requires generated fixtures and a GPU adapter"]
fn iced_background() {
    exercise!(iced, wgpu27, |_: &wgpu27::Device| {
        |video: &mut video_player::iced::VideoPlayer| {
            video
                .update(video_player::iced::VideoMessage::Tick)
                .unwrap()
        }
    });
}
