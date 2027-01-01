#!/bin/sh
# Makes the sound in this folder. Run it from anywhere:
#
#     sh crates/allmedia-core/tests/fixtures/sound/make.sh
#
# Three seconds of sound in three pieces, once as AAC and once as MP3 without
# a container, as HLS has it for radio and podcasts. The source is a 440 Hz
# sine tone; nothing here comes from a site. Each MP3 piece has a tag and a
# frame with its own length in front, as many packagers leave them there. And
# half a second of E-AC-3, which no media backend knows, in an MP4. The files
# are committed, so the tests need no ffmpeg. Encoders differ between
# ffmpeg builds, so a new run gives files that differ in their bytes, which the
# tests do not depend on.
#
# Made with ffmpeg 8.1.1 (its own AAC and E-AC-3 encoders, and libmp3lame). Set FFMPEG to
# use another binary.
set -eu

cd "$(dirname "$0")"
FFMPEG="${FFMPEG:-ffmpeg}"
rm -f ./*.aac ./*.mp3 ./*.mp4

"$FFMPEG" -hide_banner -loglevel error -y \
    -f lavfi -i sine=frequency=440:sample_rate=44100 -t 2.9 -ac 1 \
    -c:a aac -b:a 24k -flags:a +bitexact \
    -f segment -segment_time 1 -segment_format adts %d.aac
"$FFMPEG" -hide_banner -loglevel error -y \
    -f lavfi -i sine=frequency=440:sample_rate=44100 -t 2.9 -ac 1 \
    -c:a libmp3lame -b:a 32k \
    -f segment -segment_time 1 -segment_format mp3 %d.mp3
"$FFMPEG" -hide_banner -loglevel error -y \
    -f lavfi -i sine=frequency=440:sample_rate=48000 -t 0.5 -ac 1 \
    -c:a eac3 -b:a 32k -map_metadata -1 -fflags +bitexact -flags:a +bitexact \
    -movflags +faststart eac3.mp4

ls -l .
