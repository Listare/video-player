use crate::Error;
use std::time::Duration;

/// Portable bookmarks for the same ordered list. Applications own item identity,
/// storage and migration. No URLs, headers or credentials are captured.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PlaylistSnapshot {
    /// Wire format revision. Unknown revisions are rejected.
    pub version: u32,
    /// Zero-based item to reopen.
    pub current: u64,
    /// Media time in microseconds, one value per item.
    pub positions_us: Vec<u64>,
}
impl PlaylistSnapshot {
    /// Capture positions at FFmpeg timestamp precision.
    pub fn capture(current: usize, positions: &[Duration]) -> Self {
        Self {
            version: 1,
            current: current as u64,
            positions_us: positions
                .iter()
                .map(|p| p.as_micros().min(i64::MAX as u128) as u64)
                .collect(),
        }
    }
    /// Validate before opening any input.
    pub fn restore(&self, len: usize) -> Result<(usize, Vec<Duration>), Error> {
        if self.version != 1
            || self.current >= len as u64
            || self.positions_us.len() != len
            || self.positions_us.iter().any(|&p| p > i64::MAX as u64)
        {
            return Err(Error::Configuration("incompatible playlist snapshot"));
        }
        Ok((
            self.current as usize,
            self.positions_us
                .iter()
                .copied()
                .map(Duration::from_micros)
                .collect(),
        ))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validate_bookmarks() {
        let times = [Duration::ZERO, Duration::from_micros(123456789)];
        let mut data = PlaylistSnapshot::capture(1, &times);
        assert_eq!(data.restore(2).unwrap(), (1, times.to_vec()));
        assert!(data.restore(1).is_err());
        data.version += 1;
        assert!(data.restore(2).is_err());
    }
}
