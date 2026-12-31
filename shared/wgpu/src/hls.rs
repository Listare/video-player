//! Adaptive playback of segment-aligned HLS variants with muxed audio.
use super::*;
use std::{
    path::{Path, PathBuf},
    time::Instant,
};
use video_player_core::read_hls_manifest;

/// Opt into worker management of muxed HLS media playlists.
#[derive(Debug, Clone, Copy)]
pub struct HlsOptions {
    /// Highest preferred advertised bandwidth in bits/s, or no ceiling.
    pub max_bitrate: Option<u64>,
    /// Initial live delay, rounded up to a segment boundary.
    pub target_latency: Duration,
}
impl Default for HlsOptions {
    fn default() -> Self {
        Self {
            max_bitrate: None,
            target_latency: Duration::from_secs(3),
        }
    }
}
/// Snapshot of the most recently read HLS playlist.
#[derive(Debug, Clone, Copy)]
pub struct HlsStatus {
    /// Advertised bandwidth, absent on a direct media playlist.
    pub bitrate: Option<u64>,
    /// Duration of the available segments.
    pub window: Duration,
    /// Media sequence at the start of the window.
    pub first_sequence: u64,
    /// Estimated delay from the published edge. None for VOD.
    pub live_delay: Option<Duration>,
}
#[derive(Clone)]
struct Window {
    sequence: u64,
    duration: Duration,
    segments: Vec<Duration>,
    live: bool,
}
impl Window {
    fn parse(text: &str) -> Result<Self, Error> {
        let mut win = Self {
            sequence: 0,
            duration: Duration::ZERO,
            segments: vec![],
            live: true,
        };
        let invalid = Error::Configuration("invalid HLS media playlist");
        for line in text.lines().map(str::trim) {
            if let Some(v) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
                win.sequence = v
                    .parse()
                    .map_err(|_| Error::Configuration("invalid HLS sequence"))?;
            } else if let Some(v) = line.strip_prefix("#EXTINF:") {
                let Some(d) = v
                    .split(',')
                    .next()
                    .and_then(|v| v.parse().ok())
                    .and_then(|v| Duration::try_from_secs_f64(v).ok())
                    .filter(|d| !d.is_zero() && d.as_secs() < 86400)
                else {
                    return Err(invalid);
                };
                win.duration += d;
                win.segments.push(d);
            } else if line == "#EXT-X-ENDLIST" {
                win.live = false;
            }
        }
        if win.segments.is_empty() {
            return Err(invalid);
        }
        Ok(win)
    }
    fn duration(&self) -> Duration {
        self.duration
    }
    fn start(&self, target: Duration) -> (i32, Duration) {
        let mut delay = Duration::ZERO;
        let mut index = 0;
        for d in self.segments.iter().rev() {
            delay += *d;
            index -= 1;
            if delay >= target {
                break;
            }
        }
        (index, delay)
    }
    fn advance(&self, new: &Self) -> Duration {
        let old_end = self.sequence.saturating_add(self.segments.len() as u64);
        let overlap = old_end.saturating_sub(new.sequence);
        new.segments
            .iter()
            .skip(overlap.min(new.segments.len() as u64) as usize)
            .sum()
    }
}

fn resolve(base: &Path, uri: &str) -> Result<PathBuf, Error> {
    let invalid = Error::Configuration("expected same-origin HLS variant");
    if uri.starts_with("//") || uri.contains('\\') || uri.chars().any(char::is_control) {
        return Err(invalid);
    }
    let src = base
        .to_str()
        .ok_or(Error::Configuration("invalid playlist path"))?;
    if let Some((scheme, rest)) = src.split_once("://") {
        if !matches!(scheme, "http" | "https") {
            return Err(invalid);
        }
        let host = rest.split(['/', '?', '#']).next().unwrap();
        let origin = format!("{scheme}://{host}");
        if uri.starts_with(&format!("{origin}/")) {
            return Ok(uri.into());
        }
        if uri.starts_with('/') {
            return Ok(format!("{origin}{uri}").into());
        }
        if !uri.split(['/', '?', '#']).next().unwrap().contains(':') {
            let path = src[origin.len()..].split(['?', '#']).next().unwrap();
            let dir = path.rsplit_once('/').map_or("", |(d, _)| d);
            return Ok(format!("{origin}{dir}/{uri}").into());
        }
    } else if !uri.contains(':') {
        return Ok(base.with_file_name(uri));
    }
    Err(invalid)
}

#[derive(Clone)]
pub(super) struct Hls {
    variants: Arc<[(u64, PathBuf)]>,
    index: usize,
    window: Arc<Window>,
    edge: Duration,
    last: Instant,
    sample: crate::InputStats,
    limit: Option<u64>,
}
impl Hls {
    pub fn open(req: &PlayerRequest, opt: HlsOptions) -> Result<Self, Error> {
        let text = read_hls_manifest(&req.source, &req.media)?;
        let mut variants = vec![];
        let mut rate = None;
        for line in text.lines().map(str::trim) {
            if let Some(attrs) = line.strip_prefix("#EXT-X-STREAM-INF:") {
                rate = attrs
                    .split(',')
                    .find_map(|a| a.trim().strip_prefix("BANDWIDTH=")?.parse::<u64>().ok());
                if rate.is_none() {
                    return Err(Error::Configuration("missing HLS bandwidth"));
                }
            } else if !line.is_empty()
                && !line.starts_with('#')
                && let Some(r) = rate.take()
            {
                variants.push((r, resolve(&req.source, line)?));
            }
        }
        variants.sort_by_key(|v| v.0);
        let window = if let Some((_, path)) = variants.first() {
            Window::parse(&read_hls_manifest(path, &req.media)?)?
        } else {
            variants.push((0, req.source.clone()));
            Window::parse(&text)?
        };
        let edge = window.start(opt.target_latency).1;
        Ok(Self {
            variants: variants.into(),
            index: 0,
            window: Arc::new(window),
            edge,
            last: Instant::now(),
            sample: Default::default(),
            limit: opt.max_bitrate,
        })
    }
    pub fn source(&self) -> &Path {
        &self.variants[self.index].1
    }
    pub fn status(&self, pos: Duration) -> HlsStatus {
        let rate = self.variants[self.index].0;
        HlsStatus {
            bitrate: (rate != 0).then_some(rate),
            window: self.window.duration(),
            first_sequence: self.window.sequence,
            live_delay: self.window.live.then(|| self.edge.saturating_sub(pos)),
        }
    }
    pub fn configure(&self, media: &mut crate::InputOptions) {
        if self.window.live {
            media.options.push((
                "live_start_index".into(),
                self.window.start(self.edge).0.to_string(),
            ));
        }
    }
    fn choose(&self, budget: u64) -> usize {
        let cap = self.limit.unwrap_or(u64::MAX).min(budget);
        self.variants
            .iter()
            .rposition(|(rate, _)| *rate <= cap)
            .unwrap_or(0)
    }
    pub fn due(&mut self) -> bool {
        if self.last.elapsed() < Duration::from_secs(2) {
            return false;
        }
        self.last = Instant::now();
        true
    }
    pub fn change(
        &mut self,
        req: &PlayerRequest,
        info: PlaybackInfo,
        command: Option<&PlaybackCommand>,
    ) -> Result<bool, Error> {
        self.last = Instant::now();
        let mut index = self.index;
        let mut delay = None;
        match command {
            Some(PlaybackCommand::LiveDelay(d)) if self.window.live => delay = Some(*d),
            Some(PlaybackCommand::Seek(pos)) if self.window.live => {
                delay = Some(self.window.duration().saturating_sub(*pos))
            }
            Some(PlaybackCommand::HlsBitrate(limit)) => {
                self.limit = *limit;
                index = self.choose(u64::MAX);
            }
            Some(_) => return Err(Error::Configuration("live HLS playlist required")),
            None => {
                // Estimate effective throughput only while the demuxer is
                // reading. Leave 30% headroom for protocol and decode overhead.
                let delta = info.input.demux_time.saturating_sub(self.sample.demux_time);
                let bytes = info
                    .input
                    .video_packet_bytes
                    .saturating_sub(self.sample.video_packet_bytes)
                    .saturating_add(
                        info.input
                            .audio_packet_bytes
                            .saturating_sub(self.sample.audio_packet_bytes),
                    );
                self.sample = info.input;
                if !delta.is_zero() && bytes > 0 {
                    index = self.choose((bytes as f64 * 5.6 / delta.as_secs_f64()) as u64);
                }
            }
        }
        if index != self.index || self.window.live {
            let new = Window::parse(&read_hls_manifest(&self.variants[index].1, &req.media)?)?;
            self.edge = self.edge.saturating_add(self.window.advance(&new));
            self.window = Arc::new(new);
        }
        if index == self.index && delay.is_none() {
            return Ok(false);
        }
        self.index = index;
        self.edge = self
            .window
            .start(delay.unwrap_or_else(|| self.edge.saturating_sub(info.position)))
            .1;
        self.sample = Default::default();
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn relative_variants_and_dvr() {
        let base = Path::new("https://example.test/a/index.m3u8?signature=a/b");
        assert_eq!(
            resolve(base, "video.m3u8").unwrap(),
            Path::new("https://example.test/a/video.m3u8")
        );
        for uri in [
            "//other/x",
            "http://other/x",
            "file:/x",
            "https://example.test.evil/x",
        ] {
            assert!(resolve(base, uri).is_err());
        }
        let w = Window::parse("#EXT-X-MEDIA-SEQUENCE:4\n#EXTINF:2,\n#EXTINF:1.5,").unwrap();
        assert_eq!(
            w.start(Duration::from_secs(2)),
            (-2, Duration::from_millis(3500))
        );
        assert_eq!(
            w.advance(&Window {
                sequence: 5,
                ..w.clone()
            }),
            Duration::from_millis(1500)
        );
        assert!(Window::parse("#EXTINF:NaN").is_err());
    }
}
