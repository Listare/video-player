//! Local clip export is independent of the playing demuxer.
use std::{path::Path, process::Command, time::Duration};

use crate::Error;

/// Copy audio and video from a local file into a new Matroska file with
/// the system FFmpeg executable. Stream copy can start at an earlier keyframe.
/// This function waits for FFmpeg. Use a worker thread for long exports.
pub fn export_clip(
    source: impl AsRef<Path>,
    destination: impl AsRef<Path>,
    start: Duration,
    end: Duration,
) -> Result<(), Error> {
    let destination = destination.as_ref();
    if start >= end
        || destination
            .extension()
            .is_none_or(|ext| !ext.eq_ignore_ascii_case("mkv"))
    {
        return Err(Error::Configuration(
            "expected a positive clip interval and an .mkv destination",
        ));
    }
    let input = source.as_ref().canonicalize()?;
    if !input.is_file() {
        return Err(Error::Configuration("clip input must be a regular file"));
    }
    let output = std::path::absolute(destination)?;
    if output.try_exists()? {
        return Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists).into());
    }
    let timestamp = |time: Duration| format!("{}.{:06}", time.as_secs(), time.subsec_micros());
    let result = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-n",
            "-protocol_whitelist",
            "file",
            "-ss",
        ])
        .arg(timestamp(start))
        .arg("-i")
        .arg(input)
        .arg("-t")
        .arg(timestamp(end - start))
        .args([
            "-map", "0:V?", "-map", "0:a?", "-c", "copy", "-f", "matroska",
        ])
        .arg(output)
        .output()?;
    if !result.status.success() {
        return Err(std::io::Error::other(format!(
            "FFmpeg clip export failed ({}): {}",
            result.status,
            String::from_utf8_lossy(&result.stderr).trim()
        ))
        .into());
    }
    Ok(())
}
