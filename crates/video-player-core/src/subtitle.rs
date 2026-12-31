//! Plain-text subtitle cues for the GUI overlays.
use std::{path::Path, time::Duration};

#[derive(Debug)]
struct Cue {
    start: Duration,
    end: Duration,
    text: String,
}

/// Time-indexed UTF-8 subtitle cues. Styles and ASS drawing commands are not rendered.
#[derive(Default, Debug)]
pub struct Subtitles {
    cues: Vec<Cue>,
    ends: Vec<Duration>,
}

fn timestamp(s: &str) -> Option<Duration> {
    let mut parts = s.trim().split(':');
    let hours: u64 = parts.next()?.parse().ok()?;
    let minutes: u64 = parts.next()?.parse().ok()?;
    let (sec, frac) = parts.next()?.split_once([',', '.'])?;
    let sec: u64 = sec.parse().ok()?;
    if minutes >= 60
        || sec >= 60
        || parts.next().is_some()
        || frac.len() > 3
        || !frac.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let ms = frac.parse::<u64>().ok()? * 10_u64.pow(3 - frac.len() as u32);
    Duration::from_secs(hours.checked_mul(3600)?.checked_add(minutes * 60 + sec)?)
        .checked_add(Duration::from_millis(ms))
}

fn plain(s: &str, ass: bool) -> String {
    let mut result = String::new();
    let mut rest = s;
    while let Some((before, after)) = rest.split_once(if ass { '{' } else { '<' }) {
        result.push_str(before);
        if let Some((_, tail)) = after.split_once(if ass { '}' } else { '>' }) {
            rest = tail;
        } else {
            result.push(if ass { '{' } else { '<' });
            rest = after;
            break;
        }
    }
    result.push_str(rest);
    if ass {
        result = result
            .replace(r"\N", "\n")
            .replace(r"\n", "\n")
            .replace(r"\h", " ");
    }
    result.trim().to_owned()
}

impl Subtitles {
    /// Load a local UTF-8 SRT or ASS file.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, crate::Error> {
        Self::parse(&std::fs::read_to_string(path)?)
    }

    /// Parse SRT blocks or standard ASS Dialogue lines.
    pub fn parse(source: &str) -> Result<Self, crate::Error> {
        let source = source.trim_start_matches('\u{feff}').replace("\r\n", "\n");
        let mut track = Self::default();
        if source.lines().any(|line| line.trim() == "[Events]") {
            for line in source
                .lines()
                .filter_map(|line| line.trim().strip_prefix("Dialogue:"))
            {
                let fields: Vec<_> = line.splitn(10, ',').collect();
                if fields.len() == 10
                    && let (Some(start), Some(end)) = (timestamp(fields[1]), timestamp(fields[2]))
                {
                    track.push(start, end, plain(fields[9], true));
                }
            }
        } else {
            for block in source.split("\n\n") {
                let mut lines = block.lines();
                let Some((a, b)) = lines.find_map(|line| line.split_once("-->")) else {
                    continue;
                };
                if let (Some(start), Some(end)) = (
                    timestamp(a),
                    timestamp(b.split_whitespace().next().unwrap_or("")),
                ) {
                    track.push(
                        start,
                        end,
                        plain(&lines.collect::<Vec<_>>().join("\n"), false),
                    );
                }
            }
        }
        if track.cues.is_empty() {
            return Err(crate::Error::Configuration(
                "no valid SRT or ASS subtitle cues",
            ));
        }
        track.cues.sort_by_key(|cue| cue.start);
        track.reindex();
        Ok(track)
    }

    fn push(&mut self, start: Duration, end: Duration, text: String) {
        if end > start && !text.is_empty() {
            self.cues.push(Cue { start, end, text });
        }
    }

    fn reindex(&mut self) {
        self.ends.clear();
        let mut end = Duration::ZERO;
        for cue in &self.cues {
            end = end.max(cue.end);
            self.ends.push(end);
        }
    }

    pub(crate) fn packet(&mut self, start: i64, duration: i64, data: &[u8], ass: bool) {
        let s = String::from_utf8_lossy(data);
        let text = if ass {
            s.splitn(9, ',').nth(8).unwrap_or("")
        } else {
            &s
        };
        let end = start.saturating_add(duration);
        self.push(
            Duration::from_micros(start.max(0) as u64),
            Duration::from_micros(end.max(0) as u64),
            plain(text, ass),
        );
        if self.cues.len() > 256 {
            self.cues.remove(0);
        }
        self.cues.sort_by_key(|cue| cue.start);
        self.reindex();
    }

    /// Visible cues at a media position, with exclusive end times.
    pub fn at(&self, position: Duration) -> Option<String> {
        let first = self.ends.partition_point(|&end| end <= position);
        let last = self.cues.partition_point(|cue| cue.start <= position);
        if first >= last {
            return None;
        }
        Some(
            self.cues[first..last]
                .iter()
                .filter(|c| c.end > position)
                .map(|c| c.text.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn overlapping_cues_and_seek() {
        let s = Subtitles::parse("1\r\n00:00:01,000 --> 00:00:03,000\r\n<i>中文</i>\r\n\r\n2\n00:00:02,000 --> 00:00:04,000\nsecond").unwrap();
        assert_eq!(
            s.at(Duration::from_secs(2)).as_deref(),
            Some("中文\nsecond")
        );
        assert_eq!(s.at(Duration::from_secs(4)), None);
        assert_eq!(s.at(Duration::from_secs(1)).as_deref(), Some("中文"));
    }
    #[test]
    fn ass_text_preserves_commas() {
        let s = Subtitles::parse(
            "[Events]\nDialogue: 0,0:00:00.10,0:00:01.00,Default,,0,0,0,,{\\i1}one,two\\N三",
        )
        .unwrap();
        assert_eq!(
            s.at(Duration::from_millis(100)).as_deref(),
            Some("one,two\n三")
        );
    }
}
