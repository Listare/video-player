use crate::{Error, decoder::ffmpeg};
use std::{ffi::c_void, ptr};

unsafe extern "C" {
    fn vp_tempo_open(out: *mut *mut c_void, rate: i32, speed: f64, channels: i32) -> i32;
    fn vp_tempo_free(tempo: *mut c_void);
    fn vp_tempo_push(tempo: *mut c_void, samples: *const f32, frames: i32) -> i32;
    fn vp_tempo_pull(tempo: *mut c_void, samples: *mut *const f32) -> i32;
}

/// Stateful interleaved time stretching, owned by one playback queue.
pub struct Tempo(*mut c_void, usize);

impl Tempo {
    /// Construct a filter at the negotiated output rate.
    pub fn new(rate: u32, speed: f32) -> Result<Self, Error> {
        Self::with_channels(rate, speed, 2)
    }
    /// Create a filter matching the output mixer.
    pub fn with_channels(rate: u32, speed: f32, channels: usize) -> Result<Self, Error> {
        if !matches!(channels, 2 | 6 | 8)
            || !(0.25..=4.).contains(&speed)
            || rate == 0
            || rate > i32::MAX as u32
        {
            return Err(Error::Configuration("invalid tempo or sample rate"));
        }
        let mut raw = ptr::null_mut();
        ffmpeg(unsafe { vp_tempo_open(&mut raw, rate as i32, speed.into(), channels as i32) })?;
        Ok(Self(raw, channels))
    }

    /// Supply interleaved samples, or an empty slice to drain the filter once.
    pub fn process(&mut self, input: &[f32]) -> Result<Vec<f32>, Error> {
        if !input.len().is_multiple_of(self.1) || input.len() / self.1 > i32::MAX as usize {
            return Err(Error::Configuration("invalid interleaved sample count"));
        }
        ffmpeg(unsafe { vp_tempo_push(self.0, input.as_ptr(), (input.len() / self.1) as i32) })?;
        let mut output = Vec::new();
        loop {
            let mut data = ptr::null();
            let frames = ffmpeg(unsafe { vp_tempo_pull(self.0, &mut data) })?;
            if frames == 0 {
                return Ok(output);
            }
            // The graph retains this packed interleaved frame until the next pull.
            output.extend_from_slice(unsafe {
                std::slice::from_raw_parts(data, frames as usize * self.1)
            });
        }
    }
}

impl Drop for Tempo {
    fn drop(&mut self) {
        unsafe { vp_tempo_free(self.0) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn surround_tempo_preserves_channels() {
        for channels in [6, 8] {
            let mut tempo = Tempo::with_channels(48000, 1.5, channels).unwrap();
            let mut input = vec![0.; 48000 * channels];
            for (i, frame) in input.chunks_exact_mut(channels).enumerate() {
                frame[channels - 1] = (i as f32 * 0.1).sin();
            }
            let mut samples = tempo.process(&input).unwrap();
            samples.extend(tempo.process(&[]).unwrap());
            assert!(samples.len().is_multiple_of(channels));
            assert!(samples.len() / channels > 30000);
            assert!(
                samples
                    .chunks_exact(channels)
                    .all(|f| f[..channels - 1].iter().all(|v| *v == 0.))
            );
            assert!(samples.iter().any(|s| s.abs() > 0.8));
        }
    }
    #[test]
    fn tempo_preserves_pitch() {
        let input: Vec<_> = (0..96000)
            .flat_map(|i| [(std::f32::consts::TAU * 440. * i as f32 / 48000.).sin(); 2])
            .collect();
        for speed in [0.25, 0.5, 1.5, 2., 4.] {
            let mut tempo = Tempo::new(48000, speed).unwrap();
            let mut output = Vec::new();
            for chunk in input.chunks(2048) {
                output.extend(tempo.process(chunk).unwrap());
            }
            output.extend(tempo.process(&[]).unwrap());
            let seconds = output.len() as f32 / 96000.;
            assert!((seconds - 2. / speed).abs() < 0.12, "{speed}: {seconds}");
            let crossings = output
                .windows(3)
                .step_by(2)
                .filter(|w| w[0] < 0. && w[2] >= 0.)
                .count();
            let hz = crossings as f32 / seconds;
            assert!((hz - 440.).abs() < 8., "{speed}: {hz}");
        }
    }
}
