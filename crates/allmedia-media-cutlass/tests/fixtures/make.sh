#!/bin/sh
# Makes the fixture media in this folder. Run it from anywhere:
#
#     sh crates/allmedia-media-cutlass/tests/fixtures/make.sh
#
# Every file is made from synthetic sources: ffmpeg's `testsrc` pattern at
# 64x48 and 25 frames a second, and a 440 Hz sine tone, one second of each.
# Nothing here comes from a site. The files are committed, so the tests
# need no ffmpeg; this script is how they were made and how to make them
# again. Encoders differ between ffmpeg builds, so a new run gives files
# that differ in their bytes, which the tests do not depend on.
#
# Made with ffmpeg 8.1.1 (libx264, libx265, libsvtav1, the native AAC
# encoder). Set FFMPEG to use another binary.
set -eu

cd "$(dirname "$0")"
FFMPEG="${FFMPEG:-ffmpeg}"

ff() {
    "$FFMPEG" -hide_banner -loglevel error -y "$@"
}

# One second of the test pattern, and one second of the tone.
PICTURE="-f lavfi -i testsrc=size=64x48:rate=25 -t 1"
TONE="-f lavfi -i sine=frequency=440:sample_rate=44100 -t 1"

# H.264 with B-frames, so presentation order differs from decode order and
# the file has composition offsets and an edit. A keyframe every 12 frames.
H264="-c:v libx264 -preset veryslow -crf 40 -pix_fmt yuv420p -bf 2 -g 12 -x264-params keyint=12:min-keyint=12:scenecut=0"
HEVC="-c:v libx265 -preset medium -crf 40 -pix_fmt yuv420p -tag:v hvc1 -x265-params keyint=12:min-keyint=12:log-level=error"
AV1="-c:v libsvtav1 -preset 8 -crf 55 -g 12 -pix_fmt yuv420p -svtav1-params lp=1"
AAC="-c:a aac -b:a 32k -ac 1"

# No encoder name, date or library version in the files.
PLAIN="-map_metadata -1 -fflags +bitexact -flags:v +bitexact -flags:a +bitexact"

# A fragmented file as a site serves one: an index-less `moov`, then a
# `moof` and `mdat` for each run of frames.
FRAGMENTED="-movflags +frag_keyframe+empty_moov+default_base_moof"

# Video only, plain and fragmented.
ff $PICTURE $H264 $PLAIN h264.mp4
ff $PICTURE $H264 $PLAIN $FRAGMENTED h264.frag.mp4
ff $PICTURE $HEVC $PLAIN hevc.mp4
ff $PICTURE $AV1 $PLAIN av1.mp4

# Audio only, plain and fragmented.
ff $TONE $AAC $PLAIN aac.m4a
ff $TONE $AAC $PLAIN -movflags +empty_moov+default_base_moof -frag_duration 250000 aac.frag.m4a

# Video and audio in one file, plain and fragmented.
ff $PICTURE $TONE $H264 $AAC $PLAIN av.mp4
ff $PICTURE $TONE $H264 $AAC $PLAIN $FRAGMENTED av.frag.mp4

# The pieces of an HLS stream with fragmented MP4 segments: `init.mp4`,
# then `seg0.m4s`, `seg1.m4s` and so on. The playlist is not kept.
mkdir -p segments
ff $PICTURE $TONE $H264 $AAC $PLAIN \
    -f hls -hls_segment_type fmp4 -hls_time 0.4 -hls_playlist_type vod \
    -hls_fmp4_init_filename init.mp4 -hls_segment_filename 'segments/seg%d.m4s' \
    segments/index.m3u8
rm segments/index.m3u8

ls -l . segments
