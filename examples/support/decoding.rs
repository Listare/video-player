use super::SelectionOptions;
use video_player::HardwareBackend;

#[derive(Clone, Debug)]
struct BackendFilter(Option<HardwareBackend>);

fn parse_backend(name: &str) -> Result<BackendFilter, String> {
    if name.eq_ignore_ascii_case("auto") {
        Ok(BackendFilter(None))
    } else {
        name.parse().map(|b| BackendFilter(Some(b)))
    }
}

#[derive(clap::Args, Debug)]
pub struct SelectionArgs {
    /// Allow either hardware transfer mode, with no software fallback.
    #[arg(long, group = "acceleration")]
    require_hardware: bool,
    /// Only try hardware decoding with CPU readback.
    #[arg(long, group = "acceleration")]
    readback: bool,
    /// Only try hardware decoding with direct texture import.
    #[arg(long, group = "acceleration")]
    require_zero_copy: bool,
    /// Only try software decoding.
    #[arg(long, group = "acceleration")]
    software: bool,
    /// Restrict hardware attempts to an FFmpeg backend (default: auto).
    #[arg(long, conflicts_with = "software", value_parser = parse_backend)]
    hw_backend: Option<BackendFilter>,
    /// Monitor frame delivery and switch devices when performance drops.
    #[arg(long)]
    auto_decode: bool,
    /// Minimum delivered FPS for runtime fallback.
    #[arg(long, requires = "auto_decode")]
    auto_min_fps: Option<f32>,
}

impl From<SelectionArgs> for SelectionOptions {
    fn from(args: SelectionArgs) -> Self {
        Self {
            backend: args.hw_backend.and_then(|b| b.0),
            zero_copy: !args.software && !args.readback,
            readback: !args.software && !args.require_zero_copy,
            software: !(args.require_hardware || args.require_zero_copy || args.readback),
            runtime: args.auto_decode.then(|| {
                let mut policy = super::AutoDecodeOptions::default();
                if let Some(fps) = args.auto_min_fps {
                    policy.min_fps = fps;
                }
                policy
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use video_player::DecodeMethod;

    #[test]
    fn cli_filters_only_the_requested_paths() {
        let parse = |args: &[&str]| {
            super::super::Cli::try_parse_from(
                ["player", "video.mp4"]
                    .into_iter()
                    .chain(args.iter().copied()),
            )
            .map(|cli| SelectionOptions::from(cli.selection))
        };
        for (flag, expected) in [
            ("--software", [false, false, true]),
            ("--require-hardware", [true, true, false]),
            ("--require-zero-copy", [true, false, false]),
            ("--readback", [false, true, false]),
        ] {
            let selection = parse(&[flag]).unwrap();
            assert_eq!(
                [selection.zero_copy, selection.readback, selection.software],
                expected
            );
        }
        let cuda = parse(&["--hw-backend", "cuda", "--readback"]).unwrap();
        assert!(cuda.allows(DecodeMethod::Readback(HardwareBackend::Cuda)));
        assert!(!cuda.allows(DecodeMethod::Readback(HardwareBackend::Vaapi)));
        assert!(parse(&["--hw-backend", "auto"]).unwrap().backend.is_none());
        assert!(parse(&["--software", "--readback"]).is_err());
    }
}
