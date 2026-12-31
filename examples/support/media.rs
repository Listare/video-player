use clap::Args;
use std::path::PathBuf;

fn parse_header(input: &str) -> Result<(String, String), String> {
    let (name, value) = input
        .split_once(':')
        .ok_or("expected a field in NAME: VALUE form")?;
    Ok((name.to_owned(), value.trim_matches([' ', '\t']).to_owned()))
}

fn parse_option(input: &str) -> Result<(String, String), String> {
    let (name, value) = input
        .split_once('=')
        .ok_or("expected an option in NAME=VALUE form")?;
    let name = name.trim();
    if name.is_empty() {
        return Err("expected an option in NAME=VALUE form".into());
    }
    Ok((name.to_owned(), value.to_owned()))
}

/// Shared media input arguments for the full-featured examples.
#[derive(Args, Debug)]
pub struct MediaArgs {
    /// Local media path or FFmpeg URL, such as https://example.com/video.mp4.
    pub source: PathBuf,
    /// UTF-8 SRT or ASS file.
    #[arg(long, conflicts_with = "subtitle_stream")]
    pub subtitle_file: Option<PathBuf>,
    /// Absolute embedded text subtitle stream index.
    #[arg(long)]
    pub subtitle_stream: Option<u32>,
    /// Absolute video stream index.
    #[arg(long)]
    pub video_stream: Option<u32>,
    /// Absolute audio stream index.
    #[arg(long)]
    pub audio_stream: Option<u32>,
    /// HTTP Referer field.
    #[arg(long, value_name = "URL")]
    pub referer: Option<String>,
    /// HTTP User-Agent field.
    #[arg(long, value_name = "AGENT")]
    pub user_agent: Option<String>,
    /// Additional HTTP header, repeat for each field.
    #[arg(long = "header", value_name = "NAME: VALUE", value_parser = parse_header)]
    pub headers: Vec<(String, String)>,
    /// Additional FFmpeg input option, repeat for each option, such as probesize=4194304.
    #[arg(long = "option", value_name = "NAME=VALUE", value_parser = parse_option)]
    pub ffmpeg_options: Vec<(String, String)>,
    /// Mute audio playback.
    #[arg(long)]
    pub mute: bool,
}
