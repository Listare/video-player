#![no_main]
use libfuzzer_sys::fuzz_target;
use std::{io::Write, time::Duration};
use video_player_core::{CancellationToken, FrameEvent, InputOptions, MediaInput};

fuzz_target!(|data: &[u8]| {
    // Only local, self-contained formats. No user-controlled paths or URLs.
    if data.len() > 65536 {
        return;
    }
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(data).unwrap();
    let token = CancellationToken::default();
    let mut options = InputOptions::new()
        .with_protocol_whitelist("file")
        .with_option("format_whitelist", "wav,yuv4mpegpipe")
        .with_option("codec_whitelist", "rawvideo,wrapped_avframe,pcm_s16le")
        .with_option("max_pixels", "262144")
        .with_probesize(65536)
        .with_analyzeduration(Duration::from_millis(100));
    options.cancellation = Some(token.clone());
    let valid_seed = data == include_bytes!("../seeds/media/tiny.y4m")
        || data == include_bytes!("../seeds/media/silence.wav");
    let Ok(media) = MediaInput::open_with_options(file.path(), &options) else {
        assert!(!valid_seed, "expected a probeable seed");
        return;
    };
    let (mut decoder, video, _) = media.into_parts();
    assert_eq!(video.index, decoder.video_info().index);
    if video
        .dimensions
        .is_some_and(|(w, h)| w.saturating_mul(h) > 262144)
    {
        return;
    }
    if decoder.start(true, None).is_err() {
        assert!(!valid_seed, "expected a decodable seed");
        return;
    }
    decoder.prefetch(4096);
    for index in 0..4 {
        match decoder.next() {
            Ok(FrameEvent::Video(frame)) => assert!(frame.width > 0 && frame.height > 0),
            Ok(FrameEvent::Audio(_)) => assert!(decoder.has_audio()),
            Ok(FrameEvent::EndOfStream) | Err(_) => {
                assert!(index > 0 || !valid_seed, "missing seed frame");
                break;
            }
        }
    }
    if decoder.can_seek() && decoder.seek(Duration::ZERO).is_ok() {
        assert_eq!(decoder.input_counters().cached_bytes, 0);
    }
    token.cancel();
    assert!(decoder.next().is_err());
});
