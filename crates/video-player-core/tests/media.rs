//! Run with scripts/test-media.sh to generate local fixtures.
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use video_player_core::{CancellationToken, FrameEvent, InputOptions, MediaInput, MediaProbe};

fn file(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os("VIDEO_PLAYER_FIXTURES").unwrap()).join(name)
}

#[test]
#[ignore = "requires generated fixtures"]
fn probe_select_decode() {
    let path = file("tracks.mkv");
    let options = InputOptions {
        video_stream: Some(0),
        audio_stream: Some(2),
        subtitle_stream: Some(3),
        ..Default::default()
    };
    let mut probe = MediaProbe::start(&path, options).unwrap();
    let start = Instant::now();
    let input = loop {
        if let Some(done) = probe.try_finish() {
            break done.unwrap();
        }
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(1));
    };
    drop(probe);
    let (mut decoder, info, _) = input.into_parts();
    assert_eq!(info.title.as_deref(), Some("Fixture"));
    assert_eq!(info.frame_rate, Some((25, 1)));
    assert_eq!(info.sample_aspect_ratio, Some((4, 3)));
    assert_eq!(info.tracks[2].language.as_deref(), Some("fra"));
    assert_eq!(info.tracks[3].kind, "subtitle");
    assert_eq!(info.chapters[0].title.as_deref(), Some("Start"));
    decoder.start(true, None).unwrap();
    let mut audio = false;
    let mut video = false;
    loop {
        match decoder.next().unwrap() {
            FrameEvent::Audio(_) => {
                let n = decoder.audio(&mut [], 0, false).unwrap();
                let mut samples = vec![0.; n as usize * 2];
                decoder.audio(&mut samples, n, false).unwrap();
                assert!(samples.iter().all(|s| *s == 0.));
                audio = true;
            }
            FrameEvent::Video(frame) => {
                assert_eq!((frame.sar_num, frame.sar_den), (4, 3));
                let mut buf = Vec::new();
                assert_eq!(
                    decoder
                        .upload_planes(&mut buf, frame.width, frame.height)
                        .unwrap(),
                    2
                );
                assert_eq!(buf.len(), 64 * 48 * 3);
                assert_eq!(frame.transfer, 16);
                video = true;
            }
            FrameEvent::EndOfStream => break,
        }
    }
    assert!(audio && video);
    assert_eq!(
        decoder
            .subtitles()
            .at(Duration::from_millis(250))
            .as_deref(),
        Some("hello")
    );
    assert!(decoder.subtitles().at(Duration::from_millis(750)).is_none());
    decoder.seek(Duration::ZERO).unwrap();
    assert!(decoder.subtitles().at(Duration::from_millis(250)).is_none());
    for options in [
        InputOptions {
            audio_stream: Some(0),
            ..Default::default()
        },
        InputOptions {
            video_stream: Some(99),
            ..Default::default()
        },
        InputOptions {
            subtitle_stream: Some(1),
            ..Default::default()
        },
    ] {
        assert!(MediaInput::open_with_options(&path, &options).is_err());
    }
}

#[test]
#[ignore = "requires generated fixtures"]
fn audio_only_and_rotation() {
    let (mut audio, info, _) = MediaInput::open(file("audio.wav")).unwrap().into_parts();
    assert!(info.index.is_none());
    audio.start(true, None).unwrap();
    assert!(matches!(audio.next().unwrap(), FrameEvent::Audio(_)));
    audio.seek(Duration::from_millis(500)).unwrap();
    assert!(matches!(audio.next().unwrap(), FrameEvent::Audio(_)));
    let (mut video, info, _) = MediaInput::open(file("rotate.mp4")).unwrap().into_parts();
    assert_eq!(info.rotation, 270);
    video.start(false, None).unwrap();
    let FrameEvent::Video(frame) = video.next().unwrap() else {
        panic!()
    };
    assert_eq!(frame.rotation, 270);
}

#[test]
fn cancelled_before_open() {
    let token = CancellationToken::default();
    token.cancel();
    let options = InputOptions {
        cancellation: Some(token),
        ..Default::default()
    };
    assert!(
        matches!(MediaInput::open_with_options("never-open",&options),Err(video_player_core::Error::Io(e)) if e.kind()==std::io::ErrorKind::Interrupted)
    );
}

#[test]
#[ignore = "requires generated fixtures"]
fn export_keeps_tracks_and_refuses_overwrite() {
    let output = file("clip.mkv");
    let export = || {
        video_player_core::export_clip(
            file("tracks.mkv"),
            &output,
            Duration::ZERO,
            Duration::from_millis(500),
        )
    };
    export().unwrap();
    let clip = MediaInput::open(&output).unwrap();
    assert_eq!(clip.video().tracks.len(), 3);
    assert!(clip.duration().unwrap().as_millis().abs_diff(500) < 60);
    assert!(
        matches!(export(),Err(video_player_core::Error::Io(e)) if e.kind()==std::io::ErrorKind::AlreadyExists)
    );
}

#[test]
#[ignore = "requires generated fixtures"]
fn change_tracks_without_reopening() {
    use video_player_core::Track;
    let options = InputOptions {
        subtitle_file: Some(file("cue.srt")),
        audio_stream: Some(2),
        ..Default::default()
    };
    let (mut d, _, _) = MediaInput::open_with_options(file("switch.mkv"), &options)
        .unwrap()
        .into_parts();
    d.start(true, None).unwrap();
    let at = Duration::from_millis(250);
    assert!(d.can_seek());
    assert_eq!(d.audio_index(), Some(2));
    assert_eq!(d.subtitle_track(), Track::ExternalSubtitle);
    assert_eq!(d.subtitles().at(at).as_deref(), Some("hello"));
    assert!(d.select_track(Track::Audio(0), at).is_err());
    assert!(d.select_track(Track::Video(2), at).is_err());
    assert!(d.select_track(Track::Subtitle(1), at).is_err());
    assert!(d.select_track(Track::Video(u32::MAX), at).is_err());
    assert_eq!(d.audio_index(), Some(2));
    assert_eq!(d.video_info().index, Some(0));
    d.select_track(Track::SubtitlesOff, at).unwrap();
    assert!(d.subtitles().at(at).is_none());
    d.select_track(Track::Audio(1), at).unwrap();
    assert_eq!(d.audio_index(), Some(1));
    d.select_track(Track::Video(4), at).unwrap();
    assert_eq!(d.video_info().index, Some(4));
    assert_eq!(d.video_info().dimensions, Some((80, 60)));
    d.select_track(Track::Subtitle(3), at).unwrap();
    let mut audible = false;
    let mut video = false;
    loop {
        match d.next().unwrap() {
            FrameEvent::Audio(_) => {
                let n = d.audio(&mut [], 0, false).unwrap();
                let mut samples = vec![0.; n as usize * 2];
                d.audio(&mut samples, n, false).unwrap();
                audible |= samples.iter().any(|s| s.abs() > 0.01);
            }
            FrameEvent::Video(f) => {
                assert_eq!((f.width, f.height), (80, 60));
                video = true;
            }
            FrameEvent::EndOfStream => break,
        }
    }
    assert!(audible && video);
    assert_eq!(d.subtitles().at(at).as_deref(), Some("hello"));
    d.select_track(Track::ExternalSubtitle, at).unwrap();
    assert_eq!(d.subtitles().at(at).as_deref(), Some("hello"));
    d.select_track(Track::Video(0), at).unwrap();
    d.select_track(Track::Audio(2), at).unwrap();
    assert_eq!(d.video_info().dimensions, Some((64, 48)));
    assert_eq!(d.audio_index(), Some(2));
    d.reset();
    d.start(true, None).unwrap();
    assert_eq!(d.audio_index(), Some(2));
}

#[test]
#[ignore = "requires generated fixtures"]
fn live_text_switch_without_seeking() {
    use std::{io::Write, net::TcpListener};
    use video_player_core::Track;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("tcp://{}", listener.local_addr().unwrap());
    let bytes = std::fs::read(file("switch.mkv")).unwrap();
    let source = std::thread::spawn(move || listener.accept()?.0.write_all(&bytes));
    let (mut decoder, _, _) = MediaInput::open(url).unwrap().into_parts();
    decoder.start(true, None).unwrap();
    assert!(!decoder.can_seek());
    assert!(
        decoder
            .select_track(Track::Video(4), Duration::ZERO)
            .is_err()
    );
    assert!(
        decoder
            .select_track(Track::Audio(2), Duration::ZERO)
            .is_err()
    );
    for track in [Track::Subtitle(3), Track::SubtitlesOff, Track::Subtitle(3)] {
        decoder.select_track(track, Duration::ZERO).unwrap();
    }
    while !matches!(decoder.next().unwrap(), FrameEvent::EndOfStream) {}
    assert_eq!(
        decoder
            .subtitles()
            .at(Duration::from_millis(250))
            .as_deref(),
        Some("hello")
    );
    source.join().unwrap().unwrap();
}

#[test]
#[ignore = "requires generated fixtures"]
fn p0_audio_layouts() {
    let (mut d, _, _) = MediaInput::open(file("audio.wav")).unwrap().into_parts();
    d.start(true, None).unwrap();
    for channels in [6, 8, 2] {
        assert!(matches!(d.next().unwrap(), FrameEvent::Audio(_)));
        let n = d
            .audio_interleaved(&mut [], 0, false, 48000, channels)
            .unwrap();
        let mut data = vec![0.; n as usize * channels];
        assert!(
            d.audio_interleaved(&mut data[1..], n, false, 48000, channels)
                .is_err()
        );
        let frames = d
            .audio_interleaved(&mut data, n, false, 48000, channels)
            .unwrap();
        assert!(frames > 0 && data.iter().any(|s| s.abs() > 0.01));
    }
}

#[test]
#[ignore = "requires generated fixtures"]
fn p0_bitmap() {
    let options = InputOptions {
        subtitle_stream: Some(1),
        ..Default::default()
    };
    let (mut d, _, _) = MediaInput::open_with_options(file("bitmap.mkv"), &options)
        .unwrap()
        .into_parts();
    d.start(false, None).unwrap();
    while !matches!(d.next().unwrap(), FrameEvent::EndOfStream) {}
    let mut pixels = Vec::new();
    assert_eq!(
        d.render_subtitles(Duration::from_millis(200), 64, 48, &mut pixels),
        (true, true)
    );
    let offset = (12 * 64 + 10) * 4;
    assert_eq!(pixels[offset + 3], 255);
    assert!(pixels[offset] > 230);
    assert_eq!(pixels[offset - 1], 0);
}

#[test]
#[ignore = "requires FFmpeg display metadata flags"]
fn p0_metadata() {
    if file("mirror.mp4").exists() {
        let (mut d, v, _) = MediaInput::open(file("mirror.mp4")).unwrap().into_parts();
        assert!(v.mirrored);
        assert_eq!(v.rotation, 0);
        d.start(false, None).unwrap();
        let FrameEvent::Video(f) = d.next().unwrap() else {
            panic!()
        };
        assert_eq!(f.mirrored, 1);
    }
    if file("hdr.mkv").exists() {
        let (mut d, _, _) = MediaInput::open(file("hdr.mkv")).unwrap().into_parts();
        d.start(false, None).unwrap();
        let FrameEvent::Video(f) = d.next().unwrap() else {
            panic!()
        };
        assert_eq!((f.hdr.max_cll, f.hdr.max_fall), (1000, 400));
        assert_eq!(f.hdr.primaries[0], [34000, 16000]);
        assert_eq!(f.hdr.max_luma, 10000000);
    }
}

#[cfg(feature = "ass")]
#[test]
#[ignore = "requires generated fixtures"]
fn p0_styled() {
    for embedded in [false, true] {
        let options = InputOptions {
            subtitle_file: (!embedded).then(|| file("motion.ass")),
            ..Default::default()
        };
        let (mut d, _, _) = MediaInput::open_with_options(file("styled.mkv"), &options)
            .unwrap()
            .into_parts();
        d.start(false, None).unwrap();
        let at = Duration::from_millis(800);
        if embedded {
            d.select_track(video_player_core::Track::Subtitle(1), at)
                .unwrap();
        }
        for _ in 0..2 {
            while !matches!(d.next().unwrap(), FrameEvent::EndOfStream) {}
            let mut pixels = Vec::new();
            for (ms, side) in [(100, 0), (800, 1)] {
                assert_eq!(
                    d.render_subtitles(Duration::from_millis(ms), 320, 240, &mut pixels),
                    (true, true)
                );
                let x = pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .position(|c| c[0] > 180 && c[1] == 0)
                    .unwrap()
                    % 320;
                assert_eq!(x / 160, side);
            }
            d.seek(at).unwrap();
        }
    }
}
