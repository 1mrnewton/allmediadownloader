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
# In `beside/` are a picture and sound that go together: three seconds of black
# with a flash after exactly one, the second key picture, and of silence with a
# click at the same time, which makes the one large frame of AAC. The picture is
# there as MPEG-TS, once with a clock that starts anew on the way, and as MP4.
#
# In `vbr/` are 20 seconds of MP3 in pieces, first silence and then noise,
# so that the bitrate changes much. `stereo.mp3` goes on like `0.mp3` and has
# two channels.
#
# Made with ffmpeg 8.1.1 (its own AAC and E-AC-3 encoders, and libmp3lame). Set FFMPEG to
# use another binary.
set -eu

cd "$(dirname "$0")"
FFMPEG="${FFMPEG:-ffmpeg}"
rm -f ./*.aac ./*.mp3 ./*.mp4
rm -rf beside vbr
mkdir beside vbr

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

"$FFMPEG" -hide_banner -loglevel error -y \
    -f lavfi -i sine=frequency=440:sample_rate=44100 -t 1 -ac 2 \
    -c:a libmp3lame -b:a 32k stereo.mp3

# The pieces of three seconds of picture on a clock that starts at $1.
picture() {
    from="$1"
    shift
    "$FFMPEG" -hide_banner -loglevel error -y -f lavfi \
        -i "color=black:size=64x64:rate=25:duration=3,drawbox=color=white:t=fill:enable='eq(n\\,25)'" \
        -c:v libx264 -preset veryslow -crf 40 -pix_fmt yuv420p -bf 2 \
        -x264-params keyint=25:min-keyint=25:scenecut=0 \
        -map_metadata -1 -fflags +bitexact -flags:v +bitexact \
        -output_ts_offset "$from" -f hls -hls_time 1 -hls_list_size 0 "$@" beside/list.m3u8
}
picture 10 -hls_segment_filename beside/h264-%d.ts
# The clock has 33 bits at 90 kHz, which is 95443.7 seconds.
picture 95442 -hls_segment_filename beside/wraps-%d.ts
picture 10 -hls_segment_type fmp4 -hls_segment_options movflags=+frag_discont -hls_fmp4_init_filename init.mp4 \
    -hls_segment_filename beside/h264-%d.m4s
rm beside/list.m3u8
"$FFMPEG" -hide_banner -loglevel error -y -f lavfi \
    -i "aevalsrc=if(between(t\\,1\\,1.01)\\,0.8*sin(2*PI*1000*t)\\,0):s=48000:d=2.95" \
    -ac 1 -c:a aac -b:a 24k -flags:a +bitexact \
    -f segment -segment_time 1 -segment_format adts beside/%d.aac

"$FFMPEG" -hide_banner -loglevel error -y -f lavfi \
    -i "aevalsrc=if(lt(t\\,10)\\,0\\,0.3*(random(0)-0.5)):s=22050:d=20" \
    -ac 1 -c:a libmp3lame -q:a 9 \
    -f segment -segment_time 5 -segment_format mp3 vbr/%d.mp3

ls -l . beside vbr
