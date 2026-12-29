use std::io::ErrorKind;

use thiserror::Error;

#[derive(Debug, Error)]
/// Errors reported while opening, decoding or presenting media.
pub enum Error {
    #[error("FFmpeg error {code}: {message}")]
    /// A native FFmpeg failure. Use [Error::ffmpeg_kind] to classify the code.
    Ffmpeg {
        /// Negative return value from FFmpeg.
        code: i32,
        /// Diagnostic text returned by FFmpeg for this code.
        message: String,
    },
    #[error("hardware decoding unavailable: {0}")]
    /// The requested hardware decoder or transfer path is unavailable.
    Hardware(&'static str),
    #[error("Vulkan: {0}")]
    /// A Vulkan operation returned an error result.
    Vulkan(#[from] ash::vk::Result),
    #[error("wgpu: {0}")]
    /// The renderer could not create or use a graphics resource.
    Graphics(String),
    #[error("audio output: {0}")]
    /// The audio device or playback sink failed.
    Audio(String),
    #[error("invalid configuration: {0}")]
    /// A playback option or combination of arguments is invalid.
    Configuration(&'static str),
    #[error("source error: {0}")]
    /// An application hook or source provider reported a failure.
    Source(#[from] HookError),
    #[error("media path: {0}")]
    /// The local media path could not be accessed.
    Io(#[from] std::io::Error),
    #[error("end of input before the first video frame")]
    /// The input ended before a video frame was decoded.
    NoVideoFrame,
    #[error("first-frame inspection reached its input packet limit")]
    /// First-frame probing exhausted the packet replay budget.
    FirstFrameLimit,
    #[error("invalid video frame dimensions or crop")]
    /// The frame size, crop or output buffer is invalid.
    InvalidFrame,
}

/// Coarse, machine-readable classification for hook/source errors.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
#[non_exhaustive]
pub enum HookErrorKind {
    /// The caller cancelled the request.
    Cancelled,
    /// Credentials are missing or invalid.
    Unauthorized,
    /// Access was denied for the current credentials.
    Forbidden,
    /// The source or authorization has expired.
    Expired,
    /// The requested media could not be found.
    NotFound,
    /// The service asked the caller to slow down.
    RateLimited,
    /// The request failed in transit.
    Network,
    /// The media could not be decoded.
    Decode,
    /// The source requires an unsupported feature.
    Unsupported,
    /// An application-defined error, optionally identified by a numeric code.
    Application,
    /// A failure outside the standard categories.
    Other,
}

/// Structured error returned by hooks and source providers. Applications
/// should match on `kind` (and optional `code`) instead of parsing `message`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookError {
    /// Category for programmatic error handling.
    pub kind: HookErrorKind,
    /// Human-readable diagnostic supplied by the hook.
    pub message: String,
    /// Application/HTTP error code when available.
    pub code: Option<i32>,
    /// Whether the provider considers a retry worthwhile.
    pub retriable: bool,
}

impl HookError {
    /// Create an error using the default retry policy for its category.
    pub fn new(kind: HookErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            code: None,
            retriable: default_retriable(kind),
        }
    }

    /// Attach an HTTP status or application-specific code.
    pub fn with_code(mut self, code: i32) -> Self {
        self.code = Some(code);
        self
    }

    /// Override the default retry recommendation.
    pub fn retriable(mut self, retriable: bool) -> Self {
        self.retriable = retriable;
        self
    }

    /// Report that source resolution was cancelled.
    pub fn cancelled() -> Self {
        Self::new(HookErrorKind::Cancelled, "source request cancelled")
    }

    /// Request a fresh source after the previous one expired.
    pub fn expired(message: impl Into<String>) -> Self {
        Self::new(HookErrorKind::Expired, message)
    }

    /// Report missing or invalid credentials.
    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(HookErrorKind::Unauthorized, message)
    }

    /// Report that the caller lacks permission.
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(HookErrorKind::Forbidden, message)
    }

    /// Report that the requested media does not exist.
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(HookErrorKind::NotFound, message)
    }

    /// Report a rate limit imposed by the provider.
    pub fn rate_limited(message: impl Into<String>) -> Self {
        Self::new(HookErrorKind::RateLimited, message)
    }

    /// Report a connection or transport failure.
    pub fn network(message: impl Into<String>) -> Self {
        Self::new(HookErrorKind::Network, message)
    }

    /// Attach a numeric application error code to a message.
    pub fn application(code: i32, message: impl Into<String>) -> Self {
        Self::new(HookErrorKind::Application, message).with_code(code)
    }

    /// Report an uncategorized hook failure.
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
    /// The input contains invalid or corrupt data.
    InvalidData,
    /// No decoder was found for the stream.
    DecoderNotFound,
    /// No demuxer was found for the container.
    DemuxerNotFound,
    /// The URL protocol is unavailable.
    ProtocolNotFound,
    /// The requested stream was not found.
    StreamNotFound,
    /// The requested bitstream filter is unavailable.
    BitstreamFilterNotFound,
    /// The requested encoder is unavailable.
    EncoderNotFound,
    /// The requested filter is unavailable.
    FilterNotFound,
    /// The requested muxer is unavailable.
    MuxerNotFound,
    /// FFmpeg did not recognize an option.
    OptionNotFound,
    /// The input has been exhausted.
    EndOfFile,
    /// An interrupt or exit request stopped the operation.
    Cancelled,
    /// The destination buffer was too small.
    BufferTooSmall,
    /// The operation is unavailable in this build or context.
    Unsupported,
    /// The source does not support seeking.
    NotSeekable,
    /// The operation requires an experimental feature.
    Experimental,
    /// Input parameters changed during processing.
    InputChanged,
    /// Output parameters changed during processing.
    OutputChanged,
    /// FFmpeg detected an internal inconsistency.
    Internal,
    /// An external library reported an error.
    External,
    /// An HTTP request failed with the given classification.
    Http(HttpErrorKind),
    /// A system I/O error mapped to a Rust error kind.
    Io(ErrorKind),
    /// The native error code has no known classification.
    Unknown,
}

/// HTTP error categories reported by FFmpeg's network protocols.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum HttpErrorKind {
    /// HTTP 400. The server rejected the request syntax.
    BadRequest,
    /// HTTP 401. Authentication is required or failed.
    Unauthorized,
    /// HTTP 403. The server denied access.
    Forbidden,
    /// HTTP 404. No resource exists at the requested URL.
    NotFound,
    /// HTTP 429. The client exceeded a rate limit.
    TooManyRequests,
    /// A different HTTP 4xx response.
    OtherClientError,
    /// An HTTP 5xx response.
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
