#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
fixtures=$(mktemp -d)
trap 'rm -rf -- "$fixtures"' EXIT
export VIDEO_PLAYER_FIXTURES="$fixtures"
generate_media() { ffmpeg -nostdin -hide_banner -loglevel error "$@"; }
generate_media -f lavfi -i 'testsrc2=size=320x240:rate=25:duration=8' \
    -f lavfi -i 'anullsrc=r=48000:cl=stereo:d=8' -c:v libx264 -g 25 -sc_threshold 0 \
    -c:a aac "$fixtures/test.mp4"
generate_media -f lavfi -i "nullsrc=s=64x48:d=1,geq=lum='if(mod(Y,2),235,16)':cb=128:cr=128,setfield=tff" \
    -c:v ffv1 "$fixtures/field.mkv"
generate_media -i "$fixtures/test.mp4" -c copy -hls_time 1 -hls_list_size 0 "$fixtures/high.m3u8"
generate_media -i "$fixtures/test.mp4" -vf scale=160:120 -c:v libx264 -g 25 -sc_threshold 0 -b:v 100k \
    -c:a copy -hls_time 1 -hls_list_size 0 "$fixtures/vod.m3u8"
grep -v ENDLIST "$fixtures/vod.m3u8" > "$fixtures/live.m3u8"
cat > "$fixtures/master.m3u8" <<'EOF'
#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=100000
vod.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=900000
high.m3u8
EOF
checks=(p1_media p1_hls p1_expired_and_hooks)
if [[ ${VIDEO_PLAYER_REAL_AUDIO:-0} == 1 ]]; then checks+=(p1_audio p1_output_loss); fi
if [[ ${VIDEO_PLAYER_VAAPI:-0} == 1 ]]; then checks+=(p1_vaapi); fi
cargo test --locked --all-features -p video-player-wgpu-27 -p video-player-wgpu-30 \
    -p video-player-core --no-fail-fast --lib -- --ignored --test-threads=1 --nocapture "${checks[@]}"
if [[ ${VIDEO_PLAYER_TEST_HOTPLUG:-0} == 1 ]]; then
    for version in 27 30; do
        printf 'pcm.!default { type pipewire }\npcm.!pulse { type pipewire }\n' > "$fixtures/hotplug.conf"
        ALSA_CONFIG_PATH="$fixtures/hotplug.conf" cargo test --locked --all-features \
            -p "video-player-wgpu-$version" --lib p1_hotplug -- --ignored --nocapture
    done
fi
