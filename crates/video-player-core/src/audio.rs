use std::{
    sync::{Arc, Mutex, Weak, mpsc},
    thread,
    time::Duration,
};

use rodio::{Sink, Source, buffer::SamplesBuffer, mixer::Mixer};

use crate::{AudioLayout, Error};
use rodio::cpal::{
    self,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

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
    pipewire_rate(&query_settings("pw-metadata", &["-n", "settings", "0"])?)
}

#[cfg(target_os = "linux")]
fn query_settings(program: &str, args: &[&str]) -> Option<String> {
    use std::{
        process::{Command, Stdio},
        time::Instant,
    };

    // Bound each query. A stalled or absent daemon must not
    // prevent playback on standalone ALSA or PulseAudio systems.
    let mut child = Command::new(program)
        .args(args)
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
                return Some(String::from_utf8_lossy(&output.stdout).trim().into());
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

#[cfg(target_os = "linux")]
fn silence_alsa_errors() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        unsafe extern "C" {
            fn vp_silence_alsa_errors();
        }
        unsafe { vp_silence_alsa_errors() };
    });
}

/// List distinct CPAL output names on the default host. Enumeration may block.
/// Pass a name to the player to select the first matching device.
pub fn audio_output_devices() -> Result<Vec<String>, Error> {
    #[cfg(target_os = "linux")]
    silence_alsa_errors();
    let mut names: Vec<_> = cpal::default_host()
        .output_devices()
        .map_err(|e| Error::Audio(e.to_string()))?
        .filter_map(|d| d.name().ok())
        .collect();
    names.sort();
    names.dedup();
    Ok(names)
}

fn default_route() -> Option<String> {
    #[cfg(target_os = "linux")]
    if let Some(name) = query_settings("pactl", &["get-default-sink"]) {
        return Some(name);
    }
    cpal::default_host().default_output_device()?.name().ok()
}

struct Output {
    _stream: cpal::Stream,
    mixer: Mixer,
    rate: u32,
    channels: u16,
    latency: Arc<AtomicU64>,
}

// Keep rodio's mixer and sinks, but retain CPAL's callback timestamps, which
// are otherwise lost when wrapping the stream in rodio::OutputStream.
fn stream_for<T: cpal::SizedSample + cpal::FromSample<f32>>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    lost: Arc<AtomicBool>,
) -> Result<Output, rodio::StreamError> {
    let rate = config.sample_rate.0;
    let channels = config.channels;
    let (mixer, mut source) = rodio::mixer::mixer(channels, rate);
    let latency = Arc::new(AtomicU64::new(u64::MAX));
    let measurement = latency.clone();
    let stream = device
        .build_output_stream(
            &config,
            move |data: &mut [T], info| {
                let ts = info.timestamp();
                if let Some(delay) = ts.playback.duration_since(&ts.callback) {
                    measurement.store(delay.as_nanos() as u64, Ordering::Relaxed);
                }
                for sample in data {
                    *sample = T::from_sample(source.next().unwrap_or(0.));
                }
            },
            move |_| lost.store(true, Ordering::Release),
            None,
        )
        .map_err(rodio::StreamError::BuildStreamError)?;
    stream.play().map_err(rodio::StreamError::PlayStreamError)?;
    Ok(Output {
        _stream: stream,
        mixer,
        rate,
        channels,
        latency,
    })
}

fn open_output_stream(
    name: Option<&str>,
    layout: AudioLayout,
    lost: Arc<AtomicBool>,
) -> Result<Output, rodio::StreamError> {
    #[cfg(target_os = "linux")]
    silence_alsa_errors();
    let host = cpal::default_host();
    #[cfg(target_os = "linux")]
    let rate = query_pipewire_rate().unwrap_or(48_000);
    #[cfg(not(target_os = "linux"))]
    let rate = 48_000;
    let open = |device: cpal::Device| {
        let default = device
            .default_output_config()
            .map_err(rodio::StreamError::DefaultStreamConfigError)?;
        let preferred: &[u16] = match layout {
            AudioLayout::Device => &[default.channels()],
            AudioLayout::Stereo => &[2],
            AudioLayout::Surround51 => &[6, 2],
            AudioLayout::Surround71 => &[8, 6, 2],
        };
        let mut choices = vec![];
        let ranges: Vec<_> = device
            .supported_output_configs()
            .into_iter()
            .flatten()
            .collect();
        for &count in preferred {
            if count == default.channels() {
                #[cfg(target_os = "linux")]
                choices.push((default.clone(), rate));
                choices.push((default.clone(), default.sample_rate().0));
            }
            for r in ranges.iter().filter(|r| r.channels() == count) {
                let hz = cpal::SampleRate(rate).clamp(r.min_sample_rate(), r.max_sample_rate());
                choices.push((r.with_sample_rate(hz), hz.0));
            }
        }
        if !preferred.contains(&default.channels()) {
            choices.push((default.clone(), default.sample_rate().0));
        }
        for r in ranges {
            choices.push((r.with_max_sample_rate(), r.max_sample_rate().0));
        }
        let mut last = rodio::StreamError::UnsupportedSampleFormat;
        for (choice, hz) in choices {
            use cpal::SampleFormat::*;
            let mut cfg = choice.config();
            cfg.sample_rate = cpal::SampleRate(hz);
            // Prefer a short period on ALSA/PipeWire. Retain the backend
            // default for devices that do not accept a fixed buffer.
            #[cfg(target_os = "linux")]
            let periods = [cpal::BufferSize::Fixed(512), cpal::BufferSize::Default];
            #[cfg(not(target_os = "linux"))]
            let periods = [cpal::BufferSize::Default];
            for period in periods {
                cfg.buffer_size = period;
                macro_rules! open_format {
                    ($($fmt:ident => $ty:ty),*) => {
                        match choice.sample_format() {
                            $($fmt => stream_for::<$ty>(&device, cfg.clone(), lost.clone()),)*
                            _ => continue,
                        }
                    };
                }
                match open_format!(
                    F32 => f32, F64 => f64,
                    I8 => i8, I16 => i16, I32 => i32, I64 => i64,
                    U8 => u8, U16 => u16, U32 => u32, U64 => u64
                ) {
                    Ok(output) => return Ok(output),
                    Err(error) => last = error,
                }
            }
        }
        Err(last)
    };
    if let Some(name) = name {
        let device = host
            .output_devices()
            .ok()
            .and_then(|mut devices| {
                devices.find(|device| device.name().ok().as_deref() == Some(name))
            })
            .ok_or(rodio::StreamError::NoDevice)?;
        return open(device);
    }
    let default = host
        .default_output_device()
        .ok_or(rodio::StreamError::NoDevice)
        .and_then(open);
    default.or_else(|original| {
        host.output_devices()
            .ok()
            .and_then(|mut devices| devices.find_map(|d| open(d).ok()))
            .ok_or(original)
    })
}

// Keep the native stream on its owner thread. Decoder workers only share
// the mixer and each uses a separate, independently paused sink.
struct SharedOutput {
    devices: Mutex<Arc<[String]>>,
    latency: Arc<AtomicU64>,
    layout: AudioLayout,
    name: Option<String>,
    lost: Arc<AtomicBool>,
    mixer: Mixer,
    channels: u16,
    sample_rate: u32,
    released: mpsc::Sender<()>,
}

static OUTPUTS: Mutex<Vec<Weak<SharedOutput>>> = Mutex::new(Vec::new());

impl SharedOutput {
    fn acquire(name: Option<&str>, layout: AudioLayout) -> Result<Arc<Self>, Error> {
        let mut cache = OUTPUTS.lock().unwrap();
        if let Some(output) = cache.iter().filter_map(Weak::upgrade).find(|output| {
            output.layout == layout
                && output.name.as_deref() == name
                && !output.lost.load(Ordering::Acquire)
        }) {
            return Ok(output);
        }
        let name = name.map(str::to_owned);
        let (tx, rx) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("video-audio".into())
            .spawn(move || {
                let lost = Arc::new(AtomicBool::new(false));
                let stream = match open_output_stream(name.as_deref(), layout, lost.clone()) {
                    Ok(stream) => stream,
                    Err(error) => {
                        let _ = tx.send(Err(Error::Audio(error.to_string())));
                        return;
                    }
                };
                let route = default_route();
                let (released, changes) = mpsc::channel();
                let output = Arc::new(Self {
                    layout,
                    name,
                    lost,
                    released,
                    latency: stream.latency.clone(),
                    devices: Mutex::default(),
                    mixer: stream.mixer.clone(),
                    channels: match stream.channels {
                        n @ (6 | 8) => n,
                        _ => 2,
                    },
                    sample_rate: stream.rate,
                });
                #[cfg(feature = "tracing")]
                tracing::debug!(
                    sample_rate = output.sample_rate,
                    "Opened shared audio output"
                );
                if tx.send(Ok(output.clone())).is_err() {
                    return;
                }
                let mut idle = None;
                loop {
                    if let Ok(devices) = audio_output_devices() {
                        let mut snapshot = output.devices.lock().unwrap();
                        let removed = output
                            .name
                            .as_ref()
                            .is_some_and(|n| snapshot.contains(n) && !devices.contains(n));
                        if removed {
                            output.lost.store(true, Ordering::Release);
                        }
                        if **snapshot != devices {
                            *snapshot = devices.into();
                        }
                    }
                    if output.name.is_none()
                        && let (Some(old), Some(now)) = (&route, default_route())
                        && *old != now
                    {
                        output.lost.store(true, Ordering::Release);
                    }
                    let _ = changes.recv_timeout(Duration::from_secs(1));
                    let mut cache = OUTPUTS.lock().unwrap();
                    if Arc::strong_count(&output) > 1 {
                        idle = None;
                        continue;
                    }
                    if idle.get_or_insert_with(std::time::Instant::now).elapsed()
                        >= Duration::from_secs(5)
                        || output.lost.load(Ordering::Acquire)
                    {
                        cache.retain(|w| !w.ptr_eq(&Arc::downgrade(&output)));
                        break;
                    }
                }
                drop(stream);
            })
            .map_err(|e| Error::Audio(e.to_string()))?;
        let output = rx.recv().map_err(|e| Error::Audio(e.to_string()))??;
        cache.push(Arc::downgrade(&output));
        Ok(output)
    }
}

/// An active audio output sink.
pub struct AudioOutput {
    played: Arc<AtomicU64>,
    queued: AtomicU64,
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
    /// Latest output enumeration from the stream owner thread.
    pub fn devices(&self) -> Arc<[String]> {
        self.output.devices.lock().unwrap().clone()
    }
    /// Last callback-to-playback delay reported by CPAL.
    pub fn latency(&self) -> Option<Duration> {
        let ns = self.output.latency.load(Ordering::Relaxed);
        (ns != u64::MAX).then(|| Duration::from_nanos(ns))
    }
    /// Open the default audio output device and create a paused sink.
    pub fn open(volume: f32) -> Result<Self, Error> {
        Self::open_device(None, volume)
    }

    /// Name used when opening the device, or None for system routing.
    pub fn name(&self) -> Option<&str> {
        self.output.name.as_deref()
    }

    /// True after the stream callback reported an output failure.
    pub fn lost(&self) -> bool {
        self.output.lost.load(Ordering::Acquire)
    }

    /// Open a named output or follow the default routing policy.
    pub fn open_device(name: Option<&str>, volume: f32) -> Result<Self, Error> {
        Self::with_layout(name, volume, AudioLayout::Device)
    }
    /// Try supported hardware configurations in speaker preference order.
    pub fn with_layout(
        name: Option<&str>,
        volume: f32,
        layout: AudioLayout,
    ) -> Result<Self, Error> {
        let output = SharedOutput::acquire(name, layout)?;
        let sink = Sink::connect_new(&output.mixer);
        sink.set_volume(volume);
        sink.pause();
        Ok(Self {
            sink,
            output,
            played: Default::default(),
            queued: Default::default(),
        })
    }

    /// Negotiated mixer channels.
    pub fn channels(&self) -> usize {
        self.output.channels.into()
    }
    /// Negotiated sample rate.
    pub fn sample_rate(&self) -> u32 {
        self.output.sample_rate
    }

    /// Convert a media timestamp to a frame offset.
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

    /// Number of queued rodio sources, including the active one.
    pub fn len(&self) -> usize {
        self.sink.len()
    }

    /// Whether the last queued source has drained.
    pub fn is_empty(&self) -> bool {
        self.sink.empty()
    }

    /// Samples pulled from this sink by the mixer, in output time.
    pub fn mixer_position(&self) -> Duration {
        Duration::from_secs_f64(
            self.played.load(Ordering::Relaxed) as f64 / self.sample_rate() as f64,
        )
    }
    fn append(&self, source: impl Source<Item = f32> + Send + 'static, count: usize) {
        let base = self
            .queued
            .fetch_add((count / self.channels()) as u64, Ordering::Relaxed);
        let played = self.played.clone();
        let rate = self.sample_rate() as u64;
        self.sink.append(source.track_position().periodic_access(
            Duration::from_millis(5),
            move |s| {
                played.store(
                    base + (s.get_pos().as_nanos() * rate as u128 / 1_000_000_000) as u64,
                    Ordering::Relaxed,
                );
            },
        ));
    }

    /// Append `count` silent samples to the output.
    pub fn append_silence(&self, count: usize) {
        self.append(
            rodio::source::Zero::new_samples(self.output.channels, self.sample_rate(), count),
            count,
        );
    }

    /// Append interleaved samples at the mixer rate.
    pub fn append_samples(&self, samples: Vec<f32>) {
        if !samples.is_empty() {
            let count = samples.len();
            self.append(
                SamplesBuffer::new(self.output.channels, self.sample_rate(), samples),
                count,
            );
        }
    }

    /// Prepare a paused replacement sink without touching the current one.
    pub fn prepare_sink(&self, volume: f32) -> Result<AudioSink, Error> {
        let sink = Sink::connect_new(&self.output.mixer);
        sink.pause();
        sink.set_volume(volume);
        Ok(AudioSink { sink })
    }

    /// Replace the current sink with one from [`Self::prepare_sink`].
    pub fn install_sink(&mut self, replacement: AudioSink) {
        self.sink.stop();
        self.sink = replacement.sink;
        self.queued = Default::default();
        self.played = Default::default();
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
    #[ignore = "requires a real output"]
    fn p1_output_loss() {
        let old = AudioOutput::open(0.).unwrap();
        old.append_silence(old.sample_rate() as usize * old.channels());
        old.play();
        thread::sleep(Duration::from_millis(400));
        assert!(old.mixer_position() > Duration::from_millis(100));
        old.output.lost.store(true, Ordering::Release);
        let new = AudioOutput::open(0.).unwrap();
        assert!(!Arc::ptr_eq(&old.output, &new.output));
        assert!(!new.lost());
        new.append_silence(new.sample_rate() as usize * new.channels());
        new.play();
        thread::sleep(Duration::from_millis(400));
        assert!(new.mixer_position() > Duration::from_millis(100));
    }

    #[test]
    #[ignore = "requires a virtual device accepting both surround layouts"]
    fn surround_negotiation() {
        for (layout, channels) in [(AudioLayout::Surround51, 6), (AudioLayout::Surround71, 8)] {
            let output = AudioOutput::with_layout(None, 0., layout).unwrap();
            assert_eq!(output.channels(), channels);
            output.append_samples(vec![0.; channels * 256]);
            output.play();
        }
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
