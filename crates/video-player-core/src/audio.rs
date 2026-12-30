use std::{
    sync::{Arc, Mutex, Weak, mpsc},
    thread,
    time::Duration,
};

use rodio::{OutputStreamBuilder, Sink, buffer::SamplesBuffer, mixer::Mixer};

use crate::Error;

// CPAL's ALSA backend prefers 44.1 kHz whenever the device accepts it.
// PipeWire's ALSA bridge accepts multiple rates even on a fixed-rate graph.
#[cfg(target_os = "linux")]
fn pipewire_rate(settings: &str) -> Option<u32> {
    let rate = |key| {
        settings.lines().find_map(|line| {
            let (_, rest) = line.split_once("key:'")?;
            let (name, rest) = rest.split_once('\'')?;
            if name != key {
                return None;
            }
            let value = rest.split_once("value:'")?.1.split_once('\'')?.0;
            value
                .parse::<u32>()
                .ok()
                .filter(|rate| (8_000..=384_000).contains(rate))
        })
    };
    rate("clock.force-rate").or_else(|| rate("clock.rate"))
}

#[cfg(target_os = "linux")]
fn query_pipewire_rate() -> Option<u32> {
    use std::{
        process::{Command, Stdio},
        time::Instant,
    };

    // Query once per shared stream. A stalled or absent daemon must not
    // prevent playback on standalone ALSA or PulseAudio systems.
    let mut child = Command::new("pw-metadata")
        .args(["-n", "settings", "0"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                let output = child.wait_with_output().ok()?;
                return pipewire_rate(&String::from_utf8_lossy(&output.stdout));
            }
            Ok(Some(_)) => return None,
            Ok(None) if start.elapsed() < Duration::from_millis(200) => {
                thread::sleep(Duration::from_millis(5));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn open_output_stream() -> Result<rodio::OutputStream, rodio::StreamError> {
    #[cfg(target_os = "linux")]
    {
        let rate = query_pipewire_rate().unwrap_or(48_000);
        match OutputStreamBuilder::from_default_device()
            .and_then(|builder| builder.with_sample_rate(rate).open_stream())
        {
            Ok(stream) => return Ok(stream),
            Err(_error) => {
                #[cfg(feature = "tracing")]
                tracing::warn!(rate, error = %_error, "Preferred audio rate unavailable, trying device defaults");
            }
        }
    }
    OutputStreamBuilder::open_default_stream()
}

// Keep the native stream on its owner thread. Decoder workers only share
// the mixer and each uses a separate, independently paused sink.
struct SharedOutput {
    mixer: Mixer,
    sample_rate: u32,
    released: mpsc::Sender<()>,
}

static OUTPUT: Mutex<Weak<SharedOutput>> = Mutex::new(Weak::new());

impl SharedOutput {
    fn acquire() -> Result<Arc<Self>, Error> {
        let mut cache = OUTPUT.lock().unwrap();
        if let Some(output) = cache.upgrade() {
            return Ok(output);
        }
        let (tx, rx) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("video-audio".into())
            .spawn(move || {
                let mut stream = match open_output_stream() {
                    Ok(stream) => stream,
                    Err(error) => {
                        let _ = tx.send(Err(Error::Audio(error.to_string())));
                        return;
                    }
                };
                stream.log_on_drop(false);
                let (released, changes) = mpsc::channel();
                let output = Arc::new(Self {
                    released,
                    mixer: stream.mixer().clone(),
                    sample_rate: stream.config().sample_rate(),
                });
                #[cfg(feature = "tracing")]
                tracing::debug!(
                    sample_rate = output.sample_rate,
                    "Opened shared audio output"
                );
                if tx.send(Ok(output.clone())).is_err() {
                    return;
                }
                // Wait for a player to close, then allow five seconds for
                // reconnects. Serialize shutdown with cache lookups.
                while changes.recv().is_ok() {
                    while changes.recv_timeout(Duration::from_secs(5)).is_ok() {}
                    let mut cache = OUTPUT.lock().unwrap();
                    if Arc::strong_count(&output) == 1 {
                        *cache = Weak::new();
                        break;
                    }
                }
            })
            .map_err(|e| Error::Audio(e.to_string()))?;
        let output = rx.recv().map_err(|e| Error::Audio(e.to_string()))??;
        *cache = Arc::downgrade(&output);
        Ok(output)
    }
}

/// An active audio output sink.
pub struct AudioOutput {
    sink: Sink,
    output: Arc<SharedOutput>,
}

impl Drop for AudioOutput {
    fn drop(&mut self) {
        let _ = self.output.released.send(());
    }
}

/// A replacement sink created before a seek commits.
pub struct AudioSink {
    sink: Sink,
}

impl AudioOutput {
    /// Open the default audio output device and create a paused sink.
    pub fn open(volume: f32) -> Result<Self, Error> {
        let output = SharedOutput::acquire()?;
        let sink = Sink::connect_new(&output.mixer);
        sink.set_volume(volume);
        sink.pause();
        Ok(Self { sink, output })
    }

    /// Negotiated mixer rate, including fallback device configurations.
    pub fn sample_rate(&self) -> u32 {
        self.output.sample_rate
    }

    /// Convert a media timestamp to a stereo frame offset.
    pub fn frame_offset(&self, position: Duration) -> u64 {
        let rate = u64::from(self.sample_rate());
        position
            .as_secs()
            .saturating_mul(rate)
            .saturating_add(u64::from(position.subsec_nanos()) * rate / 1_000_000_000)
    }

    /// Resume the output queue.
    pub fn play(&self) {
        self.sink.play();
    }

    /// Pause output without discarding queued samples.
    pub fn pause(&self) {
        self.sink.pause();
    }

    /// Set the linear gain of the current sink.
    pub fn set_volume(&self, volume: f32) {
        self.sink.set_volume(volume);
    }

    /// Set the playback rate and pitch multiplier.
    pub fn set_speed(&self, speed: f32) {
        self.sink.set_speed(speed);
    }

    /// Number of queued rodio sources, including the active one.
    pub fn len(&self) -> usize {
        self.sink.len()
    }

    /// Whether the last queued source has drained.
    pub fn is_empty(&self) -> bool {
        self.sink.empty()
    }

    /// Append `count` silent samples to the stereo output.
    pub fn append_silence(&self, count: usize) {
        self.sink.append(rodio::source::Zero::new_samples(
            2,
            self.sample_rate(),
            count,
        ));
    }

    /// Append interleaved stereo samples at the mixer rate.
    pub fn append_samples(&self, samples: Vec<f32>) {
        if !samples.is_empty() {
            self.sink
                .append(SamplesBuffer::new(2, self.sample_rate(), samples));
        }
    }

    /// Prepare a paused replacement sink without touching the current one.
    pub fn prepare_sink(&self, volume: f32, speed: f32) -> Result<AudioSink, Error> {
        let sink = Sink::connect_new(&self.output.mixer);
        sink.pause();
        sink.set_volume(volume);
        sink.set_speed(speed);
        Ok(AudioSink { sink })
    }

    /// Replace the current sink with one from [`Self::prepare_sink`].
    pub fn install_sink(&mut self, replacement: AudioSink) {
        self.sink.stop();
        self.sink = replacement.sink;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn pipewire_clock_honors_active_override_and_ignores_unrelated_metadata() {
        let settings = "update: id:0 key:'clock.allowed-rates' value:'[ 44100 48000 ]' type:''
update: id:0 key:'clock.rate' value:'48000' type:''
update: id:0 key:'clock.force-rate' value:'0' type:''";
        assert_eq!(pipewire_rate(settings), Some(48_000));
        assert_eq!(
            pipewire_rate(&settings.replace("value:'0'", "value:'96000'")),
            Some(96_000)
        );
        assert_eq!(
            pipewire_rate(&settings.replace("value:'48000'", "value:'44100'")),
            Some(44_100)
        );
        assert_eq!(pipewire_rate("key:'clock.rate' value:'0'"), None);
        assert_eq!(pipewire_rate(""), None);
    }

    #[test]
    #[ignore = "requires a default audio output device"]
    fn candidates_and_reconnects_share_one_stream_but_have_separate_sinks() {
        let active = AudioOutput::open(0.0).unwrap();
        let original = Arc::downgrade(&active.output);
        let candidate = thread::spawn(|| AudioOutput::open(0.0).unwrap())
            .join()
            .unwrap();
        assert!(Arc::ptr_eq(&active.output, &candidate.output));
        eprintln!("Negotiated sample rate: {}", active.sample_rate());
        assert_eq!(
            active.frame_offset(Duration::from_millis(1500)),
            u64::from(active.sample_rate()) * 3 / 2
        );
        active.play();
        assert!(candidate.sink.is_paused());
        candidate.append_silence(200);
        assert!(active.is_empty());
        assert!(!candidate.is_empty());
        drop(active);
        drop(candidate);
        let reopened = AudioOutput::open(0.0).unwrap();
        assert!(Weak::ptr_eq(&original, &Arc::downgrade(&reopened.output)));
        drop(reopened);
        thread::sleep(Duration::from_secs(6));
        assert!(original.upgrade().is_none());
    }
}
