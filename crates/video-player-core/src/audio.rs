use rodio::{OutputStream, OutputStreamHandle, Sink, buffer::SamplesBuffer};

use crate::Error;

/// An active audio output sink.
pub struct AudioOutput {
    sink: Sink,
    handle: OutputStreamHandle,
    _stream: OutputStream,
}

/// A replacement sink created before a seek commits.
pub struct AudioSink {
    sink: Sink,
}

impl AudioOutput {
    /// Open the default audio output device and create a paused sink.
    pub fn open(volume: f32) -> Result<Self, Error> {
        let (stream, handle) =
            OutputStream::try_default().map_err(|error| Error::Audio(error.to_string()))?;
        let sink = Sink::try_new(&handle).map_err(|error| Error::Audio(error.to_string()))?;
        sink.set_volume(volume);
        sink.pause();
        Ok(Self {
            sink,
            handle,
            _stream: stream,
        })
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
        self.sink
            .append(rodio::source::Zero::<f32>::new_samples(2, 48_000, count));
    }

    /// Append interleaved stereo samples at 48 kHz.
    pub fn append_samples(&self, samples: Vec<f32>) {
        if !samples.is_empty() {
            self.sink.append(SamplesBuffer::new(2, 48_000, samples));
        }
    }

    /// Prepare a paused replacement sink without touching the current one.
    pub fn prepare_sink(&self, volume: f32, speed: f32) -> Result<AudioSink, Error> {
        let sink = Sink::try_new(&self.handle).map_err(|error| Error::Audio(error.to_string()))?;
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
