#![allow(missing_docs)]
//! The renderer can share its playback code across builds. These types have
//! no inhabitants, so no output or tempo processing can occur without rodio.
use crate::Error;
use std::time::Duration;

pub enum AudioOutput {}
pub enum Tempo {}

pub fn audio_output_devices() -> Result<Vec<String>, Error> {
    Ok(Vec::new())
}
impl AudioOutput {
    pub fn mixer_position(&self) -> Duration {
        match *self {}
    }
    pub fn devices(&self) -> std::sync::Arc<[String]> {
        match *self {}
    }
    pub fn latency(&self) -> Option<Duration> {
        match *self {}
    }
    pub fn with_layout(_: Option<&str>, volume: f32, _: crate::AudioLayout) -> Result<Self, Error> {
        Self::open(volume)
    }
    pub fn open_device(_: Option<&str>, volume: f32) -> Result<Self, Error> {
        Self::open(volume)
    }
    pub fn name(&self) -> Option<&str> {
        match *self {}
    }
    pub fn lost(&self) -> bool {
        match *self {}
    }
    pub fn open(_: f32) -> Result<Self, Error> {
        Err(Error::Configuration(
            "audio output requires the audio feature",
        ))
    }
    pub fn play(&self) {
        match *self {}
    }
    pub fn pause(&self) {
        match *self {}
    }
    pub fn set_volume(&self, _: f32) {
        match *self {}
    }
    pub fn len(&self) -> usize {
        match *self {}
    }
    pub fn is_empty(&self) -> bool {
        match *self {}
    }
    pub fn channels(&self) -> usize {
        match *self {}
    }
    pub fn sample_rate(&self) -> u32 {
        match *self {}
    }
    pub fn frame_offset(&self, _: Duration) -> u64 {
        match *self {}
    }
    pub fn append_samples(&self, _: Vec<f32>) {
        match *self {}
    }
    pub fn append_silence(&self, _: usize) {
        match *self {}
    }
    pub fn prepare_sink(&self, _: f32) -> Result<(), Error> {
        match *self {}
    }
    pub fn install_sink(&mut self, _: ()) {
        match *self {}
    }
}

impl Tempo {
    pub fn with_channels(_: u32, _: f32, _: usize) -> Result<Self, Error> {
        Err(Error::Configuration("tempo requires the audio feature"))
    }
    pub fn process(&mut self, _: &[f32]) -> Result<Vec<f32>, Error> {
        match *self {}
    }
}
