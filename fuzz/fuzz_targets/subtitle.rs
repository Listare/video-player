#![no_main]
use libfuzzer_sys::fuzz_target;
use std::time::Duration;
use video_player_core::Subtitles;

fuzz_target!(|data: &[u8]| {
    if data.len() > 65536 {
        return;
    }
    let text = String::from_utf8_lossy(data);
    if let Ok(track) = Subtitles::parse(&text) {
        // A backward seek must not change the active set, even with overlaps.
        let positions = [
            Duration::ZERO,
            Duration::from_millis(999),
            Duration::from_secs(1),
            Duration::from_secs(2),
            Duration::MAX,
        ];
        let visible = positions.map(|p| track.at(p));
        for (p, expected) in positions.into_iter().zip(visible).rev() {
            assert_eq!(track.at(p), expected);
            assert!(expected.is_none_or(|s| !s.trim().is_empty()));
        }
        assert_eq!(track.at(Duration::MAX), None);
    }
});
