//! Background thumbnail extraction and chapter lookup for timeline hover preview.

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use video_player_core::{Chapter, Decoder, FrameEvent, InputOptions, VideoTarget};

const MAX_PREVIEW_WIDTH: u32 = 160;
const MAX_CACHE_ENTRIES: usize = 32;

/// A small RGBA8 thumbnail decoded for timeline hover preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewFrame {
    /// Thumbnail width in pixels.
    pub width: u32,
    /// Thumbnail height in pixels.
    pub height: u32,
    /// Tightly packed RGBA8 pixel data (`width * height * 4` bytes).
    pub rgba: Arc<[u8]>,
    /// Quantized timestamp bucket this frame represents.
    pub timestamp: Duration,
}

/// Find the title of the chapter containing `position`, if any.
pub fn chapter_at(chapters: &[Chapter], position: Duration) -> Option<&str> {
    chapters
        .iter()
        .find(|chapter| {
            position >= chapter.start && (position < chapter.end || chapter.end <= chapter.start)
        })
        .and_then(|chapter| chapter.title.as_deref())
        .filter(|title| !title.is_empty())
}

struct SharedState {
    pending: Option<Duration>,
    closed: bool,
    ready: VecDeque<(u64, PreviewFrame)>,
}

/// Asynchronous, bounded-cache thumbnail decoder for local seekable media.
pub struct PreviewProvider {
    bucket_ms: u64,
    cache: VecDeque<(u64, PreviewFrame)>,
    last_requested_bucket: Option<u64>,
    state: Arc<(Mutex<SharedState>, Condvar)>,
    cancelled: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl PreviewProvider {
    /// Start a background thumbnailer for a local file. Returns `None` for
    /// non-file inputs (such as network URLs) or media without a positive duration.
    pub fn new(source: &Path, options: &InputOptions, duration: Duration) -> Option<Self> {
        if duration.is_zero() || !source.is_file() {
            return None;
        }
        let bucket_ms = (duration.as_millis() as u64 / 200).clamp(500, 5_000);
        let state = Arc::new((
            Mutex::new(SharedState {
                pending: None,
                closed: false,
                ready: VecDeque::new(),
            }),
            Condvar::new(),
        ));
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_state = Arc::clone(&state);
        let worker_cancelled = Arc::clone(&cancelled);
        let source_path = source.to_path_buf();
        let mut preview_options = options.clone();
        preview_options.subtitle_file = None;
        preview_options.subtitle_stream = None;
        preview_options.audio_stream = None;

        let worker = thread::Builder::new()
            .name("video-player-preview".into())
            .spawn(move || {
                preview_worker(
                    source_path,
                    preview_options,
                    bucket_ms,
                    worker_state,
                    worker_cancelled,
                );
            })
            .ok()?;

        Some(Self {
            bucket_ms,
            cache: VecDeque::new(),
            last_requested_bucket: None,
            state,
            cancelled,
            worker: Some(worker),
        })
    }

    /// Drain newly decoded thumbnails from the background thread into the cache.
    /// Returns `true` if at least one new frame became available.
    pub fn poll(&mut self) -> bool {
        let ready: Vec<_> = {
            let (lock, _) = &*self.state;
            let Ok(mut guard) = lock.lock() else {
                return false;
            };
            guard.ready.drain(..).collect()
        };
        let updated = !ready.is_empty();
        for (bucket, frame) in ready {
            self.insert_cache(bucket, frame);
        }
        updated
    }

    /// Request a thumbnail near `position` and return the best cached frame
    /// currently available (exact bucket match preferred, otherwise closest cached).
    pub fn request(&mut self, position: Duration) -> Option<PreviewFrame> {
        self.poll();
        let bucket = self.bucket_for(position);
        if let Some(frame) = self.cached_exact(bucket) {
            return Some(frame);
        }
        if self.last_requested_bucket != Some(bucket) {
            self.last_requested_bucket = Some(bucket);
            let target = Duration::from_millis(bucket.saturating_mul(self.bucket_ms));
            let (lock, cvar) = &*self.state;
            if let Ok(mut guard) = lock.lock() {
                guard.pending = Some(target);
                cvar.notify_one();
            }
        }
        // Return the closest cached thumbnail while the requested bucket decodes.
        self.cache
            .iter()
            .min_by_key(|(cached, _)| cached.abs_diff(bucket))
            .map(|(_, frame)| frame.clone())
    }

    fn bucket_for(&self, position: Duration) -> u64 {
        (position.as_millis() as u64) / self.bucket_ms
    }

    fn cached_exact(&self, bucket: u64) -> Option<PreviewFrame> {
        self.cache
            .iter()
            .find(|(cached, _)| *cached == bucket)
            .map(|(_, frame)| frame.clone())
    }

    fn insert_cache(&mut self, bucket: u64, frame: PreviewFrame) {
        if let Some(index) = self.cache.iter().position(|(b, _)| *b == bucket) {
            self.cache.remove(index);
        }
        self.cache.push_front((bucket, frame));
        while self.cache.len() > MAX_CACHE_ENTRIES {
            self.cache.pop_back();
        }
    }
}

impl Drop for PreviewProvider {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        let (lock, cvar) = &*self.state;
        if let Ok(mut guard) = lock.lock() {
            guard.closed = true;
            guard.pending = None;
            cvar.notify_all();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn preview_worker(
    source: PathBuf,
    options: InputOptions,
    bucket_ms: u64,
    state: Arc<(Mutex<SharedState>, Condvar)>,
    cancelled: Arc<AtomicBool>,
) {
    let mut decoder: Option<Decoder> = None;
    let mut scratch = Vec::new();
    let (lock, cvar) = &*state;
    loop {
        let target = {
            let Ok(mut guard) = lock.lock() else {
                return;
            };
            while !guard.closed && guard.pending.is_none() {
                let Ok(next) = cvar.wait(guard) else {
                    return;
                };
                guard = next;
            }
            if guard.closed {
                return;
            }
            guard.pending.take()
        };
        let Some(target) = target else {
            continue;
        };
        if cancelled.load(Ordering::Relaxed) {
            return;
        }
        if decoder.is_none() {
            match Decoder::open(&source, &options) {
                Ok(mut opened) => {
                    if !opened.can_seek() || opened.start(false, None).is_err() {
                        return;
                    }
                    decoder = Some(opened);
                }
                Err(_) => return,
            }
        }
        let Some(dec) = decoder.as_mut() else {
            return;
        };
        if let Some(frame) = decode_thumbnail(dec, target, &mut scratch, &cancelled) {
            let bucket = (target.as_millis() as u64) / bucket_ms;
            if let Ok(mut guard) = lock.lock() {
                if guard.closed {
                    return;
                }
                guard.ready.push_back((bucket, frame));
            }
        }
    }
}

fn decode_thumbnail(
    decoder: &mut Decoder,
    target: Duration,
    scratch: &mut Vec<u8>,
    cancelled: &AtomicBool,
) -> Option<PreviewFrame> {
    if decoder.seek(target).is_err() {
        return None;
    }
    for _ in 0..120 {
        if cancelled.load(Ordering::Relaxed) {
            return None;
        }
        match decoder.next().ok()? {
            FrameEvent::Video(info) => {
                let src_w = u32::try_from(info.width).ok()?;
                let src_h = u32::try_from(info.height).ok()?;
                if src_w == 0 || src_h == 0 {
                    return None;
                }
                let stride = src_w.checked_mul(4)?;
                let len = (stride as usize).checked_mul(src_h as usize)?;
                scratch.resize(len, 0);
                decoder
                    .output(VideoTarget::Rgba {
                        pixels: scratch,
                        stride: i32::try_from(stride).ok()?,
                        width: info.width,
                        height: info.height,
                    })
                    .ok()?;
                let (dst_w, dst_h, rgba) =
                    downsample_rgba(scratch, src_w, src_h, MAX_PREVIEW_WIDTH);
                return Some(PreviewFrame {
                    width: dst_w,
                    height: dst_h,
                    rgba: Arc::from(rgba),
                    timestamp: target,
                });
            }
            FrameEvent::Audio(_) => continue,
            FrameEvent::EndOfStream => return None,
        }
    }
    None
}

fn downsample_rgba(src: &[u8], src_w: u32, src_h: u32, max_width: u32) -> (u32, u32, Vec<u8>) {
    if src_w <= max_width {
        return (src_w, src_h, src.to_vec());
    }
    let dst_w = max_width.max(1);
    let dst_h = ((src_h as u64 * dst_w as u64) / src_w as u64).max(1) as u32;
    let mut out = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
    for y in 0..dst_h {
        let sy = ((y as u64 * src_h as u64) / dst_h as u64) as usize;
        for x in 0..dst_w {
            let sx = ((x as u64 * src_w as u64) / dst_w as u64) as usize;
            let src_idx = (sy * src_w as usize + sx) * 4;
            let dst_idx = (y as usize * dst_w as usize + x as usize) * 4;
            out[dst_idx..dst_idx + 4].copy_from_slice(&src[src_idx..src_idx + 4]);
        }
    }
    (dst_w, dst_h, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_chapter_at_position() {
        let chapters = vec![
            Chapter {
                start: Duration::ZERO,
                end: Duration::from_secs(30),
                title: Some("Intro".into()),
            },
            Chapter {
                start: Duration::from_secs(30),
                end: Duration::from_secs(90),
                title: Some("Main".into()),
            },
        ];
        assert_eq!(
            chapter_at(&chapters, Duration::from_secs(10)),
            Some("Intro")
        );
        assert_eq!(chapter_at(&chapters, Duration::from_secs(30)), Some("Main"));
        assert_eq!(chapter_at(&chapters, Duration::from_secs(95)), None);
    }

    #[test]
    fn downsamples_rgba_preserving_aspect() {
        let src = vec![255u8; 320 * 180 * 4];
        let (w, h, dst) = downsample_rgba(&src, 320, 180, 160);
        assert_eq!((w, h), (160, 90));
        assert_eq!(dst.len(), 160 * 90 * 4);
        assert!(dst.iter().all(|&b| b == 255));
    }
}
