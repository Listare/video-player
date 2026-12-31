//! Run with scripts/bench.py. Report per-operation median times in nanoseconds.
use std::{
    env,
    fmt::Write,
    hint::black_box,
    path::Path,
    time::{Duration, Instant},
};
use video_player_core::{FrameEvent, MediaInput, Subtitles};

fn measure(name: &str, mut task: impl FnMut()) {
    task();
    // Batching keeps the timer overhead small even for sub-microsecond lookups.
    let mut samples = [0; 9];
    for sample in &mut samples {
        let start = Instant::now();
        let mut count = 0;
        loop {
            task();
            count += 1;
            if start.elapsed() >= Duration::from_millis(20) {
                break;
            }
        }
        *sample = start.elapsed().as_nanos() / count;
    }
    samples.sort_unstable();
    println!("{name} {}", samples[4]);
}

fn decode(path: &Path, frames: usize) {
    let (mut decoder, _, _) = MediaInput::open(path).unwrap().into_parts();
    decoder.start(false, None).unwrap();
    let mut planes = Vec::new();
    for _ in 0..frames {
        let FrameEvent::Video(frame) = decoder.next().unwrap() else {
            panic!("short video")
        };
        assert_eq!((frame.width, frame.height), (320, 180));
        assert_eq!(
            decoder
                .upload_planes(&mut planes, frame.width, frame.height)
                .unwrap(),
            1
        );
        black_box(&planes);
    }
}

fn main() {
    // cargo test --all-targets also launches harness-free benchmarks.
    let Some(file) = env::var_os("VIDEO_PLAYER_BENCH_FILE") else {
        return;
    };
    let path = Path::new(&file);
    let mut srt = String::new();
    for i in 0..1000 {
        let (m, s) = (i / 60, i % 60);
        writeln!(
            srt,
            "{i}\n00:{m:02}:{s:02},000 --> 00:{m:02}:{s:02},900\n<i>字幕 {i}</i>\n"
        )
        .unwrap();
    }
    measure("parse_1000_cues", || {
        black_box(Subtitles::parse(black_box(&srt)).unwrap());
    });
    let track = Subtitles::parse(&srt).unwrap();
    let mut index = 0;
    measure("lookup_cue", || {
        index = (index + 137) % 1000;
        black_box(track.at(Duration::from_secs(index)).unwrap());
    });
    measure("probe", || {
        black_box(MediaInput::open(path).unwrap());
    });
    measure("first_frame", || decode(path, 1));
    measure("decode_48_frames", || decode(path, 48));
}
