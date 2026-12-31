// Shared by both GUI adapters. Keep filesystem choices and labels out of wgpu.
use super::*;
use crate::{PlaylistSnapshot, Repeat};

/// Actions in the built-in playback menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaAction {
    /// Advance one frame and pause.
    Step,
    /// Choose an output by name or follow the system default.
    AudioDevice(Option<String>),
    /// Seek to a zero-based chapter.
    Chapter(usize),
    /// Select a playlist entry.
    Item(usize),
    /// Set the start marker at the current clock.
    MarkA,
    /// Set the end marker at the current clock.
    MarkB,
    /// Repeat the marked interval.
    LoopAB,
    /// Repeat this item.
    LoopAll,
    /// Disable repeat.
    LoopOff,
    /// Save a PNG to the configured output directory.
    Screenshot,
    /// Export the marked range to a new MKV.
    Export,
}

#[derive(Default)]
pub(super) struct Tools {
    items: Vec<PlayerRequest>,
    current: usize,
    positions: Vec<Duration>,
    a: Option<Duration>,
    b: Option<Duration>,
    repeat: Repeat,
    directory: PathBuf,
    pub(super) message: String,
    pub(super) export: Option<std::thread::JoinHandle<Result<PathBuf, Error>>>,
}
impl Tools {
    pub(super) fn reset_source(&mut self) {
        self.a = None;
        self.b = None;
        self.repeat = Repeat::Off;
        self.items.clear();
        self.positions.clear();
        self.current = 0;
        self.message.clear();
    }
    pub(super) fn poll(&mut self) {
        if self.export.as_ref().is_some_and(|t| t.is_finished()) {
            self.message = match self.export.take().unwrap().join() {
                Ok(Ok(path)) => path.display().to_string(),
                Ok(Err(e)) => e.to_string(),
                Err(_) => "FFmpeg export failed".into(),
            };
        }
    }
    fn range(&self) -> Result<(Duration, Duration), Error> {
        self.a
            .zip(self.b)
            .filter(|(a, b)| a < b)
            .ok_or(Error::Configuration("set A before B"))
    }
    fn destination(&self, ext: &str) -> PathBuf {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        self.directory.join(format!("video-{now}.{ext}"))
    }
}

impl VideoPlayer {
    /// Set the destination for explicit screenshot and export actions. Defaults to the working directory.
    pub fn set_output_directory(&mut self, directory: impl Into<PathBuf>) {
        self.tools.directory = directory.into();
    }
    /// Set the ordered playlist, optionally restoring a saved snapshot. Requires an open session.
    pub fn set_playlist(
        &mut self,
        items: Vec<PlayerRequest>,
        snapshot: Option<&PlaylistSnapshot>,
    ) -> Result<(), Error> {
        let (index, positions) = match snapshot {
            Some(s) => s.restore(items.len())?,
            None => (0, vec![Duration::ZERO; items.len()]),
        };
        self.open_item(items, index, positions)
    }
    /// Capture the GUI playlist in the same format as the worker playlist.
    pub fn playlist_snapshot(&self) -> Option<PlaylistSnapshot> {
        let mut positions = self.tools.positions.clone();
        let p = self.player.as_ref()?;
        let current = positions.get_mut(self.tools.current)?;
        if p.is_finished() {
            *current = Duration::ZERO;
        } else if p.duration().is_some() {
            *current = p.position();
        }
        Some(PlaylistSnapshot::capture(self.tools.current, &positions))
    }
    fn open_item(
        &mut self,
        items: Vec<PlayerRequest>,
        index: usize,
        positions: Vec<Duration>,
    ) -> Result<(), Error> {
        let request = items
            .get(index)
            .ok_or(Error::Configuration("invalid playlist index"))?
            .clone();
        let p = self
            .player
            .as_ref()
            .ok_or(Error::Configuration("player is not open"))?;
        let (device, queue) = (p.device().clone(), p.queue().clone());
        self.set_source_on_device(request, &device, &queue)?;
        self.tools.items = items;
        self.tools.current = index;
        self.tools.positions = positions;
        let pos = self.tools.positions[index];
        if !pos.is_zero() {
            self.seek(pos)?;
        }
        self.play();
        Ok(())
    }
    pub(super) fn advance_playlist(&mut self) -> Result<(), Error> {
        if self.is_finished() && self.tools.current + 1 < self.tools.items.len() {
            self.media_action(MediaAction::Item(self.tools.current + 1))?;
        }
        Ok(())
    }
    /// Execute a menu action in either synchronous or worker mode.
    pub fn media_action(&mut self, action: MediaAction) -> Result<(), Error> {
        use MediaAction::*;
        let p = self
            .player
            .as_mut()
            .ok_or(Error::Configuration("player is not open"))?;
        match action {
            Step => p.step_forward()?,
            AudioDevice(name) => p.set_audio_device(name.as_deref())?,
            Chapter(i) => {
                let time = p
                    .video_info()
                    .chapters
                    .get(i)
                    .ok_or(Error::Configuration("unknown chapter"))?
                    .start;
                self.seek(time)?;
            }
            Item(i) => {
                let snapshot = self
                    .playlist_snapshot()
                    .ok_or(Error::Configuration("empty playlist"))?;
                let (_, positions) = snapshot.restore(self.tools.items.len())?;
                self.open_item(self.tools.items.clone(), i, positions)?;
            }
            MarkA => {
                if matches!(self.tools.repeat, Repeat::Segment(..)) {
                    p.set_repeat(Repeat::Off)?;
                    self.tools.repeat = Repeat::Off;
                }
                self.tools.a = Some(p.position());
                self.tools.b = None;
            }
            MarkB => {
                let b = p.position();
                if self.tools.a.is_none_or(|a| a >= b) {
                    return Err(Error::Configuration("set A before B"));
                }
                self.tools.b = Some(b);
            }
            LoopAll | LoopOff | LoopAB => {
                let repeat = match action {
                    LoopAll => Repeat::All,
                    LoopAB => {
                        let (a, b) = self.tools.range()?;
                        Repeat::Segment(a, b)
                    }
                    _ => Repeat::Off,
                };
                p.set_repeat(repeat)?;
                self.tools.repeat = repeat;
            }
            Screenshot => {
                use std::io::Write;
                let frame = self
                    .widget
                    .frame()
                    .ok_or(Error::Configuration("no displayed frame"))?;
                let png = frame.screenshot_png(p.device(), p.queue())?;
                let path = self.tools.destination("png");
                std::fs::File::create_new(&path)?.write_all(&png)?;
                self.tools.message = path.display().to_string();
            }
            Export => {
                if self.tools.export.is_some() {
                    return Err(Error::Configuration("export in progress"));
                }
                let (a, b) = self.tools.range()?;
                let source = self
                    .source
                    .as_ref()
                    .ok_or(Error::Configuration("local file required"))?
                    .request
                    .source
                    .clone();
                let path = self.tools.destination("mkv");
                self.tools.export = Some(
                    std::thread::Builder::new()
                        .name("clip-export".into())
                        .spawn(move || {
                            config::export_clip(source, &path, a, b)?;
                            Ok(path)
                        })?,
                );
                self.tools.message = self.localizer.text("exporting");
            }
        }
        Ok(())
    }
    pub(super) fn run_tool(&mut self, action: MediaAction) {
        self.tools.message.clear();
        if let Err(error) = self.media_action(action) {
            self.tools.message = error.to_string();
        }
    }
    pub(super) fn tool_entries(&self) -> Vec<(MediaAction, String)> {
        use MediaAction::*;
        let Some(p) = &self.player else { return vec![] };
        let mut entries = Vec::new();
        let label = |key| self.localizer.text(key);
        let t = &self.tools;
        let active = p.active_tracks();
        if active.audio.is_some() {
            let prefix = label("audio_output");
            let selected = p.audio_device();
            entries.push((
                AudioDevice(None),
                format!(
                    "{}{} · {}",
                    if selected.is_none() { "✓ " } else { "" },
                    prefix,
                    label("system_default")
                ),
            ));
            for name in p.audio_devices().iter() {
                entries.push((
                    AudioDevice(Some(name.clone())),
                    format!(
                        "{}{} · {}",
                        if selected == Some(name.as_str()) {
                            "✓ "
                        } else {
                            ""
                        },
                        prefix,
                        name
                    ),
                ));
            }
        }
        if active.seekable {
            if active.video.is_some() && !p.is_seeking() {
                entries.push((Step, label("step_frame")));
            }
            for (action, key, selected) in [
                (LoopOff, "loop_off", t.repeat == Repeat::Off),
                (LoopAll, "loop_all", t.repeat == Repeat::All),
            ] {
                entries.push((
                    action,
                    format!("{}{}", if selected { "✓ " } else { "" }, label(key)),
                ));
            }
            for (action, key, value) in [(MarkA, "mark_a", t.a), (MarkB, "mark_b", t.b)] {
                entries.push((
                    action,
                    format!(
                        "{}  {}",
                        label(key),
                        value
                            .map(|v| format!("{}.{:03}", format_time(v), v.subsec_millis()))
                            .unwrap_or_default()
                    ),
                ));
            }
            if t.range().is_ok() {
                entries.push((
                    LoopAB,
                    format!(
                        "{}{}",
                        if matches!(t.repeat, Repeat::Segment(..)) {
                            "✓ "
                        } else {
                            ""
                        },
                        label("loop_ab")
                    ),
                ));
                if self
                    .source
                    .as_ref()
                    .is_some_and(|s| !s.request.source.to_string_lossy().contains("://"))
                    && t.export.is_none()
                {
                    entries.push((Export, label("export_clip")));
                }
            }
            for (i, c) in p.video_info().chapters.iter().enumerate() {
                entries.push((
                    Chapter(i),
                    format!(
                        "{} {} · {} {}",
                        label("chapter"),
                        i + 1,
                        format_time(c.start),
                        c.title.as_deref().unwrap_or_default()
                    ),
                ));
            }
        }
        if active.video.is_some() && self.widget.frame().is_some() {
            entries.push((Screenshot, label("screenshot")));
        }
        for (i, item) in t.items.iter().enumerate() {
            let name = item
                .source
                .file_name()
                .and_then(|v| v.to_str())
                .filter(|_| !item.source.to_string_lossy().contains("://"))
                .unwrap_or("");
            entries.push((
                Item(i),
                format!(
                    "{}{} {}  {name}",
                    if i == t.current { "✓ " } else { "" },
                    label("playlist"),
                    i + 1
                ),
            ));
        }
        entries
    }
}
