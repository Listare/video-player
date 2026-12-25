use std::io::ErrorKind;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("FFmpeg error {code}: {message}")]
    Ffmpeg { code: i32, message: String },
    #[error("hardware decoding unavailable: {0}")]
    Hardware(&'static str),
    #[error("Vulkan: {0}")]
    Vulkan(#[from] ash::vk::Result),
    #[error("wgpu: {0}")]
    Graphics(String),
    #[error("audio output: {0}")]
    Audio(String),
    #[error("invalid configuration: {0}")]
    Configuration(&'static str),
    #[error("media path: {0}")]
    Io(#[from] std::io::Error),
    #[error("end of input before the first video frame")]
    NoVideoFrame,
    #[error("first-frame inspection reached its input packet limit")]
    FirstFrameLimit,
    #[error("invalid video frame dimensions or crop")]
    InvalidFrame,
}

/// Machine-readable classifications for errors returned by FFmpeg.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum FfmpegErrorKind {
    InvalidData,
    DecoderNotFound,
    DemuxerNotFound,
    ProtocolNotFound,
    StreamNotFound,
    BitstreamFilterNotFound,
    EncoderNotFound,
    FilterNotFound,
    MuxerNotFound,
    OptionNotFound,
    EndOfFile,
    Cancelled,
    BufferTooSmall,
    Unsupported,
    NotSeekable,
    Experimental,
    InputChanged,
    OutputChanged,
    Internal,
    External,
    Http(HttpErrorKind),
    Io(ErrorKind),
    Unknown,
}

/// HTTP error categories reported by FFmpeg's network protocols.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum HttpErrorKind {
    BadRequest,
    Unauthorized,
    Forbidden,
    NotFound,
    TooManyRequests,
    OtherClientError,
    ServerError,
}

impl Error {
    /// Classify an FFmpeg error while retaining the raw code and message in
    /// [Self::Ffmpeg]. Unrecognized codes are [FfmpegErrorKind::Unknown].
    pub fn ffmpeg_kind(&self) -> Option<FfmpegErrorKind> {
        match self {
            Self::Ffmpeg { code, .. } => FfmpegErrorKind::from_code(*code),
            _ => None,
        }
    }
}

impl FfmpegErrorKind {
    /// Classify a raw FFmpeg return code. A nonnegative result is success.
    pub fn from_code(code: i32) -> Option<Self> {
        if code >= 0 {
            return None;
        }
        let Some(value) = code.checked_neg() else {
            return Some(Self::Unknown);
        };
        // FFERRTAG packs the bytes little-endian and negates the integer.
        let kind = match &value.to_le_bytes() {
            b"INDA" => Self::InvalidData,
            b"\xf8DEC" => Self::DecoderNotFound,
            b"\xf8DEM" => Self::DemuxerNotFound,
            b"\xf8PRO" => Self::ProtocolNotFound,
            b"\xf8STR" => Self::StreamNotFound,
            b"\xf8BSF" => Self::BitstreamFilterNotFound,
            b"\xf8ENC" => Self::EncoderNotFound,
            b"\xf8FIL" => Self::FilterNotFound,
            b"\xf8MUX" => Self::MuxerNotFound,
            b"\xf8OPT" => Self::OptionNotFound,
            b"EOF " => Self::EndOfFile,
            b"EXIT" => Self::Cancelled,
            b"BUFS" => Self::BufferTooSmall,
            b"PAWE" => Self::Unsupported,
            b"BUG!" | b"BUG " => Self::Internal,
            b"EXT " => Self::External,
            b"\xf8400" => Self::Http(HttpErrorKind::BadRequest),
            b"\xf8401" => Self::Http(HttpErrorKind::Unauthorized),
            b"\xf8403" => Self::Http(HttpErrorKind::Forbidden),
            b"\xf8404" => Self::Http(HttpErrorKind::NotFound),
            b"\xf8429" => Self::Http(HttpErrorKind::TooManyRequests),
            b"\xf84XX" => Self::Http(HttpErrorKind::OtherClientError),
            b"\xf85XX" => Self::Http(HttpErrorKind::ServerError),
            _ => match value {
                0x2bb2afa8 => Self::Experimental,
                0x636e6701 => Self::InputChanged,
                0x636e6702 => Self::OutputChanged,
                libc::ENOSYS => Self::Unsupported,
                libc::ESPIPE => Self::NotSeekable,
                libc::ECANCELED => Self::Cancelled,
                errno => classify_errno(errno).map_or(Self::Unknown, Self::Io),
            },
        };
        Some(kind)
    }
}

// These are C errno values on both Linux and Windows. The latter's raw
// std::io::Error codes use a different numbering scheme.
fn classify_errno(errno: i32) -> Option<ErrorKind> {
    use libc::*;

    let kind = match errno {
        ENOENT => ErrorKind::NotFound,
        EACCES | EPERM => ErrorKind::PermissionDenied,
        EINTR => ErrorKind::Interrupted,
        value if value == EAGAIN || value == EWOULDBLOCK => ErrorKind::WouldBlock,
        ENOMEM => ErrorKind::OutOfMemory,
        EEXIST => ErrorKind::AlreadyExists,
        EINVAL => ErrorKind::InvalidInput,
        EISDIR => ErrorKind::IsADirectory,
        ENOTDIR => ErrorKind::NotADirectory,
        EPIPE => ErrorKind::BrokenPipe,
        ENOSPC => ErrorKind::StorageFull,
        EROFS => ErrorKind::ReadOnlyFilesystem,
        EFBIG => ErrorKind::FileTooLarge,
        EBUSY => ErrorKind::ResourceBusy,
        value if value == ENOTSUP || value == EOPNOTSUPP => ErrorKind::Unsupported,
        ETIMEDOUT => ErrorKind::TimedOut,
        ECONNREFUSED => ErrorKind::ConnectionRefused,
        ECONNRESET => ErrorKind::ConnectionReset,
        ECONNABORTED => ErrorKind::ConnectionAborted,
        ENOTCONN => ErrorKind::NotConnected,
        EADDRINUSE => ErrorKind::AddrInUse,
        EADDRNOTAVAIL => ErrorKind::AddrNotAvailable,
        ENETDOWN => ErrorKind::NetworkDown,
        ENETUNREACH => ErrorKind::NetworkUnreachable,
        EHOSTUNREACH => ErrorKind::HostUnreachable,
        EIO => ErrorKind::Other,
        _ => return None,
    };
    Some(kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_ffmpeg_codes_and_preserves_details() {
        let error = Error::Ffmpeg {
            code: -i32::from_le_bytes(*b"\xf8404"),
            message: "Server returned 404 Not Found".into(),
        };
        assert_eq!(
            error.ffmpeg_kind(),
            Some(FfmpegErrorKind::Http(HttpErrorKind::NotFound))
        );
        assert!(error.to_string().contains("Server returned 404 Not Found"));
        assert_eq!(
            FfmpegErrorKind::from_code(-i32::from_le_bytes(*b"INDA")),
            Some(FfmpegErrorKind::InvalidData)
        );
        assert_eq!(
            FfmpegErrorKind::from_code(-libc::ETIMEDOUT),
            Some(FfmpegErrorKind::Io(ErrorKind::TimedOut))
        );
        assert_eq!(
            FfmpegErrorKind::from_code(-libc::ENOSYS),
            Some(FfmpegErrorKind::Unsupported)
        );
        assert_eq!(
            FfmpegErrorKind::from_code(i32::MIN),
            Some(FfmpegErrorKind::Unknown)
        );
        assert_eq!(FfmpegErrorKind::from_code(0), None);
        assert_eq!(Error::Hardware("unavailable").ffmpeg_kind(), None);
    }
}
