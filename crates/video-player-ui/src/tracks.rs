//! Shared labels and filtering for the built-in stream selectors.
use crate::Localizer;
use video_player_core::{ActiveTracks, Track, TrackInfo};

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub track: Track,
    pub active: bool,
    label: String,
}

impl std::fmt::Display for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.active {
            f.write_str("✓ ")?;
        }
        f.write_str(&self.label)
    }
}

fn choices(tracks: &[TrackInfo], active: ActiveTracks) -> [bool; 3] {
    let mut video = 0;
    let mut audio = 0;
    let mut subtitles = active.has_external || active.subtitle != Track::SubtitlesOff;
    for track in tracks.iter().filter(|t| t.selectable) {
        match track.kind.as_str() {
            "video" => video += 1,
            "audio" => audio += 1,
            "subtitle" => subtitles = true,
            _ => {}
        }
    }
    [
        active.seekable && active.video.is_some() && video > 1,
        active.seekable && active.audio.is_some() && audio > 1,
        subtitles,
    ]
}

/// Check visibility without allocating localized menu entries on every frame.
pub fn available(tracks: &[TrackInfo], active: ActiveTracks) -> bool {
    choices(tracks, active).contains(&true)
}

pub fn menu(tracks: &[TrackInfo], active: ActiveTracks, localizer: &Localizer) -> Vec<Entry> {
    let [video, audio, subtitles] = choices(tracks, active);
    let mut entries = Vec::new();
    let mut add = |track, label| {
        entries.push(Entry {
            track,
            active: active.contains(track),
            label,
        })
    };
    for (kind, show) in [("video", video), ("audio", audio), ("subtitle", subtitles)] {
        if !show {
            continue;
        }
        if kind == "subtitle" {
            add(Track::SubtitlesOff, localizer.text("subtitles_off"));
            if active.has_external {
                add(
                    Track::ExternalSubtitle,
                    localizer.text("external_subtitles"),
                );
            }
        }
        let prefix = localizer.text(kind);
        for t in tracks.iter().filter(|t| t.selectable && t.kind == kind) {
            let track = match kind {
                "video" => Track::Video(t.index),
                "audio" => Track::Audio(t.index),
                _ => Track::Subtitle(t.index),
            };
            let mut parts = vec![format!("{prefix} #{}", t.index)];
            if let Some(lang) = &t.language
                && lang != "und"
            {
                parts.push(lang.clone());
            }
            if let Some(title) = &t.title
                && !title.is_empty()
            {
                parts.push(title.chars().filter(|c| !c.is_control()).take(40).collect());
            }
            parts.push(t.codec.clone());
            if t.channels > 0 {
                parts.push(format!("{} ch", t.channels));
            }
            add(track, parts.join(" · "));
        }
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(index: u32, kind: &str, selectable: bool) -> TrackInfo {
        TrackInfo {
            index,
            kind: kind.into(),
            codec: "test".into(),
            title: None,
            language: Some("und".into()),
            channels: 0,
            sample_rate: 0,
            preferred: false,
            selectable,
        }
    }

    fn playing() -> ActiveTracks {
        ActiveTracks {
            video: Some(0),
            audio: Some(1),
            subtitle: Track::SubtitlesOff,
            has_external: false,
            seekable: true,
        }
    }

    #[test]
    fn no_choices_for_single_streams_cover_art_or_disabled_audio() {
        let mut tracks = vec![
            track(0, "video", true),
            track(1, "audio", true),
            track(2, "video", false),
            track(3, "subtitle", false),
        ];
        assert!(!available(&tracks, playing()));
        tracks.push(track(4, "audio", true));
        assert!(available(&tracks, playing()));
        assert!(!available(
            &tracks,
            ActiveTracks {
                audio: None,
                ..playing()
            }
        ));
        assert!(!available(
            &tracks,
            ActiveTracks {
                seekable: false,
                ..playing()
            }
        ));
    }

    #[test]
    fn live_captions_can_be_reenabled_and_external_file_reselected() {
        let tracks = [
            track(0, "video", true),
            track(1, "audio", true),
            track(2, "audio", true),
            track(3, "subtitle", true),
        ];
        let active = ActiveTracks {
            seekable: false,
            has_external: true,
            ..playing()
        };
        let zh = Localizer::new(Some("zh-CN".parse().unwrap()));
        let en = Localizer::new(Some("en".parse().unwrap()));
        let entries = menu(&tracks, active, &zh);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].to_string(), "✓ 关闭字幕");
        assert_eq!(entries[1].track, Track::ExternalSubtitle);
        assert_eq!(entries[2].track, Track::Subtitle(3));
        let entries = menu(
            &tracks,
            ActiveTracks {
                subtitle: Track::ExternalSubtitle,
                ..active
            },
            &en,
        );
        assert_eq!(entries[1].to_string(), "✓ External subtitles");
        assert_eq!(entries[2].to_string(), "Subtitles #3 · test");
    }
}
