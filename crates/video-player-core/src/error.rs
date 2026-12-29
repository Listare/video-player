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
    #[error("source error: {0}")]
    Source(#[from] HookError),
    #[error("media path: {0}")]
    Io(#[from] std::io::Error),
    #[error("end of input before the first video frame")]
    NoVideoFrame,
    #[error("first-frame inspection reached its input packet limit")]
    FirstFrameLimit,
    #[error("invalid video frame dimensions or crop")]
    InvalidFrame,
}

/// Coarse, machine-readable classification for hook/source errors.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
#[non_exhaustive]
pub enum HookErrorKind {
    Cancelled,
    Unauthorized,
    Forbidden,
    Expired,
    NotFound,
    RateLimited,
    Network,
    Decode,
    Unsupported,
    Application,
    Other,
}

/// Structured error returned by hooks and source providers. Applications
/// should match on `kind` (and optional `code`) instead of parsing `message`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookError {
    pub kind: HookErrorKind,
    pub message: String,
    /// Application/HTTP error code when available.
    pub code: Option<i32>,
    pub retriable: bool,
}

impl HookError {
    pub fn new(kind: HookErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            code: None,
            retriable: default_retriable(kind),
        }
    }

    pub fn with_code(mut self, code: i32) -> Self {
        self.code = Some(code);
        self
    }

    pub fn retriable(mut self, retriable: bool) -> Self {
        self.retriable = retriable;
        self
    }

    pub fn cancelled() -> Self {
        Self::new(HookErrorKind::Cancelled, "source request cancelled")
    }

    pub fn expired(message: impl Into<String>) -> Self {
        Self::new(HookErrorKind::Expired, message)
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(HookErrorKind::Unauthorized, message)
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(HookErrorKind::Forbidden, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(HookErrorKind::NotFound, message)
    }

    pub fn rate_limited(message: impl Into<String>) -> Self {
        Self::new(HookErrorKind::RateLimited, message)
    }

    pub fn network(message: impl Into<String>) -> Self {
        Self::new(HookErrorKind::Network, message)
    }

    pub fn application(code: i32, message: impl Into<String>) -> Self {
        Self::new(HookErrorKind::Application, message).with_code(code)
    }

    pub fn other(message: impl Into<String>) -> Self {
        Self::new(HookErrorKind::Other, message)
    }
}

fn default_retriable(kind: HookErrorKind) -> bool {
    matches!(
        kind,
        HookErrorKind::Expired | HookErrorKind::RateLimited | HookErrorKind::Network
    )
}

impl std::fmt::Display for HookError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)?;
        if let Some(code) = self.code {
            write!(f, " (code {code})")?;
        }
        Ok(())
    }
}

impl std::error::Error for HookError {}

impl From<String> for HookError {
    fn from(message: String) -> Self {
        Self::other(message)
    }
}

impl From<&str> for HookError {
    fn from(message: &str) -> Self {
        Self::other(message)
    }
}

impl From<&Error> for HookError {
    fn from(error: &Error) -> Self {
        match error {
            Error::Source(hook) => hook.clone(),
            Error::Ffmpeg { code, message } => {
                let kind = match FfmpegErrorKind::from_code(*code) {
                    Some(FfmpegErrorKind::Http(HttpErrorKind::Unauthorized)) => {
                        HookErrorKind::Unauthorized
                    }
                    Some(FfmpegErrorKind::Http(HttpErrorKind::Forbidden)) => {
                        HookErrorKind::Forbidden
                    }
                    Some(FfmpegErrorKind::Http(HttpErrorKind::NotFound)) => HookErrorKind::NotFound,
                    Some(FfmpegErrorKind::Http(HttpErrorKind::TooManyRequests)) => {
                        HookErrorKind::RateLimited
                    }
                    Some(FfmpegErrorKind::Http(_)) => HookErrorKind::Network,
                    Some(FfmpegErrorKind::External) => HookErrorKind::Network,
                    Some(FfmpegErrorKind::Unsupported | FfmpegErrorKind::DecoderNotFound) => {
                        HookErrorKind::Unsupported
                    }
                    _ => HookErrorKind::Decode,
                };
                HookError {
                    kind,
                    message: format!("FFmpeg error {code}: {message}"),
                    code: Some(*code),
                    retriable: default_retriable(kind),
                }
            }
            Error::Io(io) => {
                let kind = match io.kind() {
                    ErrorKind::NotFound => HookErrorKind::NotFound,
                    ErrorKind::PermissionDenied => HookErrorKind::Unauthorized,
                    ErrorKind::ConnectionRefused
                    | ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::TimedOut
                    | ErrorKind::HostUnreachable
                    | ErrorKind::NetworkUnreachable
                    | ErrorKind::NetworkDown => HookErrorKind::Network,
                    _ => HookErrorKind::Other,
                };
                HookError {
                    kind,
                    message: io.to_string(),
                    code: io.raw_os_error(),
                    retriable: default_retriable(kind),
                }
            }
            Error::Hardware(_) | Error::Vulkan(_) | Error::Graphics(_) => {
                HookError::new(HookErrorKind::Unsupported, error.to_string())
            }
            Error::NoVideoFrame | Error::FirstFrameLimit | Error::InvalidFrame => {
                HookError::new(HookErrorKind::Decode, error.to_string())
            }
            Error::Audio(_) | Error::Configuration(_) => {
                HookError::new(HookErrorKind::Other, error.to_string())
            }
        }
    }
}

impl From<Error> for HookError {
    fn from(error: Error) -> Self {
        match error {
            Error::Source(hook) => hook,
            other => HookError::from(&other),
        }
    }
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

    #[test]
    fn hook_errors_are_structured_and_classified() {
        let missing = Error::Io(std::io::Error::new(ErrorKind::NotFound, "missing"));
        let hook = HookError::from(&missing);
        assert_eq!(hook.kind, HookErrorKind::NotFound);
        assert!(!hook.retriable);

        let forbidden = Error::Ffmpeg {
            code: -i32::from_le_bytes(*b"\xf8404"),
            message: "Server returned 404 Not Found".into(),
        };
        let hook = HookError::from(&forbidden);
        assert_eq!(hook.kind, HookErrorKind::NotFound);
        assert_eq!(hook.code, Some(-i32::from_le_bytes(*b"\xf8404")));
        assert!(!hook.retriable);

        let expired = HookError::expired("temporary URL expired").with_code(401);
        assert_eq!(expired.kind, HookErrorKind::Expired);
        assert_eq!(expired.code, Some(401));
        assert!(expired.retriable);

        let application = HookError::application(-101, "not logged in");
        assert_eq!(application.kind, HookErrorKind::Application);
        assert_eq!(application.code, Some(-101));
        assert!(!application.retriable);
    }
}
