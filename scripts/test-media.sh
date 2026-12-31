#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
fixtures=$(mktemp -d)
trap 'rm -rf -- "$fixtures"' EXIT
export VIDEO_PLAYER_FIXTURES="$fixtures"
generate_media() { ffmpeg -nostdin -hide_banner -loglevel error "$@"; }
printf '1\n00:00:00,100 --> 00:00:00,600\nhello\n' > "$fixtures/cue.srt"
printf ';FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=1000\ntitle=Start\n' > "$fixtures/chapters.txt"
generate_media -f lavfi -i 'testsrc2=size=64x48:rate=25:duration=1,setsar=4/3,format=yuv420p10le,setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc' \
    -f lavfi -i 'sine=frequency=440:duration=1' -f lavfi -i 'anullsrc=r=48000:cl=stereo:d=1' \
    -i "$fixtures/cue.srt" -i "$fixtures/chapters.txt" -map 0 -map 1 -map 2 -map 3 -map_chapters 4 \
    -metadata title=Fixture -metadata:s:a:1 language=fra -c:v ffv1 -color_trc smpte2084 -colorspace bt2020nc \
    -color_primaries bt2020 -c:a pcm_s16le -c:s srt "$fixtures/tracks.mkv"
generate_media -i "$fixtures/tracks.mkv" -f lavfi -i 'color=red:size=80x60:rate=25:duration=1' \
    -map 0 -map 1:v -c copy -c:v:1 ffv1 -metadata:s:v:1 title=Alternative "$fixtures/switch.mkv"
generate_media -i "$fixtures/tracks.mkv" -map 0:a:0 "$fixtures/audio.wav"
generate_media -i "$fixtures/tracks.mkv" -map 0:v -c:v mpeg4 -pix_fmt yuv420p "$fixtures/plain.mp4"
generate_media -display_rotation 90 -i "$fixtures/plain.mp4" -c copy "$fixtures/rotate.mp4"
generate_media -f lavfi -i 'nullsrc=s=64x48:d=1,format=yuv420p10le,geq=lum=502:cb=512:cr=512,setparams=range=limited:color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc' -c:v ffv1 -color_range tv -colorspace bt2020nc -color_primaries bt2020 -color_trc smpte2084 "$fixtures/gray.mkv"
if ffmpeg -hide_banner -h full 2>&1 | grep -- '-mastering_display' >/dev/null; then
    generate_media -mastering_display 'G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,50)' -content_light 1000,400 -i "$fixtures/gray.mkv" -c copy "$fixtures/hdr.mkv"
fi
generate_media -display_hflip -i "$fixtures/plain.mp4" -c copy "$fixtures/mirror.mp4"
features=()
icc=()
if pkg-config --exists libass; then features=(--features ass); fi
if pkg-config --exists lcms2; then icc=(--icc); fi
python3 scripts/fixtures.py "$fixtures" "${icc[@]}"
generate_media -i "$fixtures/gray.mkv" -f sup -i "$fixtures/bitmap.sup" -map 0:v -map 1:s -c copy "$fixtures/bitmap.mkv"
cat >"$fixtures/motion.ass" <<'ASS'
[Script Info]
ScriptType: v4.00+
PlayResX: 320
PlayResY: 240
[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,DejaVu Sans,26,&H000000FF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,0,0,5,0,0,0,1
[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
Dialogue: 0,0:00:00.00,0:00:00.95,Default,,0,0,0,,{\move(40,120,280,120)\b1}Hi
ASS
generate_media -i "$fixtures/gray.mkv" -i "$fixtures/motion.ass" -map 0:v -map 1:s -c copy "$fixtures/styled.mkv"
cargo test -p video-player-core "${features[@]}" --test media -- --include-ignored
if [[ ${VIDEO_PLAYER_TEST_GPU:-0} == 1 ]]; then
    if [[ ${#icc[@]} != 0 ]]; then
        cargo test --locked -p video-player --features 'icc serde wgpu-27 wgpu-30' --test p0 -- --include-ignored
    fi
    generate_media -f lavfi -i 'testsrc2=size=320x240:rate=25:duration=5' -c:v ffv1 -cues_to_front 1 "$fixtures/vod.mkv"
    cargo test -p video-player-wgpu-27 -p video-player-wgpu-30 --lib background_network_playback -- --ignored
    cargo test -p video-player-wgpu-27 -p video-player-wgpu-30 --lib switching_tracks_preserves_playback -- --ignored
    cargo test --locked -p video-player --features "egui iced runner" --test background -- --ignored
    for name in tracks.mkv rotate.mp4; do
        VIDEO_PLAYER_TEST_FILE="$fixtures/$name" cargo test -p video-player-wgpu-27 -p video-player-wgpu-30 --lib headless_first_frame -- --ignored
    done
fi
