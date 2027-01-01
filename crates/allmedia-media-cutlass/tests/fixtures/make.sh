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
# Made with ffmpeg 8.1.1 (libx264, libx265, libsvtav1, libvpx, libopus, the
# native AAC and Vorbis encoders). Set FFMPEG to use another binary.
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
# By Apple's encoder, which says in a note and in no edit what is played. Only
# a Mac has it; elsewhere the file stays as it is.
if command -v afconvert >/dev/null; then
    ff $TONE $PLAIN noted.wav
    afconvert -f m4af -d aac -b 32000 noted.wav noted.m4a
    rm noted.wav
fi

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

# The same as MPEG transport streams, the way many sites serve HLS. Each
# stream is encoded into an MP4 first and cut into pieces from there with
# nothing re-encoded, so that the MP4 says what has to come out again.
# Three seconds each, in pieces of one: H.264 with B-frames and without,
# and HEVC with them.
mkdir -p ts
THREE="-f lavfi -i testsrc=size=64x48:rate=25 -f lavfi -i sine=frequency=440:sample_rate=44100 -t 3"
SECOND="-g 25 -x264-params keyint=25:min-keyint=25:scenecut=0"
pieces() {
    ff -i "ts/$1.mp4" -c copy $PLAIN \
        -f hls -hls_segment_type mpegts -hls_time 1 -hls_playlist_type vod \
        -hls_segment_filename "ts/$1-%d.ts" "ts/$1.m3u8"
    rm "ts/$1.m3u8"
}
ff $THREE -c:v libx264 -preset veryslow -crf 40 -pix_fmt yuv420p -bf 2 $SECOND $AAC $PLAIN ts/h264.mp4
pieces h264
ff $THREE -c:v libx264 -preset veryslow -crf 40 -pix_fmt yuv420p -profile:v baseline $SECOND $AAC $PLAIN ts/plain.mp4
pieces plain
ff $THREE -c:v libx265 -preset medium -crf 40 -pix_fmt yuv420p -tag:v hvc1 \
    -x265-params keyint=25:min-keyint=25:log-level=error $AAC $PLAIN ts/hevc.mp4
pieces hevc

# A few pictures with parameter sets that differ from those of h264: under
# another number, and of a larger picture.
SHORT="-f lavfi -i testsrc=size=64x48:rate=25 -f lavfi -i sine=frequency=440:sample_rate=44100 -t 0.2"
WIDE="-f lavfi -i testsrc=size=96x64:rate=25 -f lavfi -i sine=frequency=440:sample_rate=44100 -t 0.2"
ff $SHORT -c:v libx264 -preset veryslow -crf 40 -pix_fmt yuv420p -x264-params sps-id=1 $AAC $PLAIN ts/numbered.ts
ff $WIDE -c:v libx264 -preset veryslow -crf 40 -pix_fmt yuv420p $AAC $PLAIN ts/wide.ts

# Sound a transport stream can have and this crate does not copy.
ff $PICTURE $TONE -t 0.2 $H264 -c:a libmp3lame -b:a 32k -ac 1 $PLAIN ts/mp3.ts
ff $PICTURE $TONE -t 0.2 $H264 -c:a ac3 -b:a 64k -ac 1 $PLAIN ts/ac3.ts
ff $TONE -t 0.2 -c:a eac3 -b:a 64k -ac 1 $PLAIN ts/eac3-alone.ts

# The files below are made from the ones above with nothing re-encoded.

# The picture marked as turned a quarter, the way a phone writes a video it
# held upright: only the track's display matrix differs.
ff -display_rotation 90 -i av.mp4 -c copy $PLAIN rotated.mp4

# The codecs of WebM. The VP9 is marked as HDR, with pixels of 3:2.
mkdir -p webm ogg
VP9="-c:v libvpx-vp9 -b:v 0 -crf 60 -g 12 -pix_fmt yuv420p -row-mt 0 -threads 1"
OPUS="-c:a libopus -b:a 16k -ac 1"
TONE48="-f lavfi -i sine=frequency=440:sample_rate=48000 -t 1"
HDR="setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc:range=tv"
ff $PICTURE -vf "setsar=3/2,$HDR" $VP9 $PLAIN webm/vp9.webm
ff $PICTURE -c:v libvpx -b:v 40k -g 12 -pix_fmt yuv420p $PLAIN webm/vp8.webm
ff -i av1.mp4 -c copy $PLAIN webm/av1.webm
ff $TONE48 $OPUS $PLAIN -metadata:s:a:0 language=fra webm/opus.webm
ff $TONE48 -c:a vorbis -strict -2 -ac 2 $PLAIN webm/vorbis.webm
# Both in one, in clusters of a third of a second.
ff $PICTURE $TONE48 $VP9 $OPUS $PLAIN -cluster_time_limit 320 webm/av.webm
ff -display_rotation 90 -i webm/vp9.webm -c copy $PLAIN webm/rotated.webm
# HDR10 with all that belongs to it: the screen it was graded on, how bright it
# gets and where its colours are sampled. x265 is the way to
# get the first two into ffmpeg, which hands them on to VP9. In clusters of a
# third of a second as well.
SCREEN="master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,50):max-cll=1000,400"
ff $PICTURE -vf "format=yuv420p10le,$HDR" -c:v libx265 -tag:v hvc1 \
    -x265-params "log-level=error:hdr10=1:$SCREEN" webm/graded.mp4
ff -i webm/graded.mp4 $VP9 -profile:v 2 -pix_fmt yuv420p10le $PLAIN -cluster_time_limit 320 webm/hdr10.webm
rm webm/graded.mp4
# See-through on the left.
ff $PICTURE -vf "format=yuva420p,geq=lum='lum(X,Y)':cb='cb(X,Y)':cr='cr(X,Y)':a='X*4'" \
    $VP9 -pix_fmt yuva420p -auto-alt-ref 0 $PLAIN webm/alpha.webm
# And of MP4, in Matroska.
ff -i av.mp4 -c copy $PLAIN webm/av.mkv

# Opus in Ogg, with a title, and with six channels in a WebM.
ff $TONE48 $OPUS $PLAIN -metadata title="Zoë 東京" -metadata artist=someone ogg/opus.ogg
ff $TONE48 -t 0.3 -c:a libopus -b:a 48k -ac 6 $PLAIN webm/surround.webm

# A second audio track, marked as French.
ff -i av.mp4 -i aac.m4a -map 0 -map 1 -c copy $PLAIN \
    -metadata:s:a:1 language=fra two-audio.mp4

# The samples encrypted (common encryption, AES-CTR), to test that
# protected media is recognised and refused. The key is made up for this
# file and protects a test pattern. Nothing in the crate decrypts.
ff -i av.mp4 -c copy $PLAIN -encryption_scheme cenc-aes-ctr \
    -encryption_key 00112233445566778899aabbccddeeff \
    -encryption_kid 0123456789abcdef0123456789abcdef protected.mp4

# A tone with a click, and a picture with a flash, both at 0.4 s: the click is
# sample 17640. The sound in the ways a file says where it starts: in an edit,
# not at all, in Apple's note, and by the times of a transport stream.
mkdir -p click
WAVE="0.05*sin(2*PI*440*t)+0.8*between(n,17625,17655)*(0.5+0.5*cos(PI*(n-17640)/16))"
CLICK="-c:a aac -b:a 64k"
ff -f lavfi -i "aevalsrc=exprs='$WAVE':s=44100:d=1" $PLAIN click/click.wav
ff -f lavfi -i "color=black:size=64x48:rate=25" -t 1 \
    -vf "drawbox=color=white:t=fill:enable='eq(n,10)'" $H264 $PLAIN click/flash.mp4
ff -i click/click.wav $CLICK $PLAIN click/edited.m4a
ff -i click/edited.m4a -c copy $PLAIN -movflags +empty_moov+default_base_moof \
    -frag_duration 250000 -f mp4 click/fragments.mp4
ff -i click/flash.mp4 -i click/edited.m4a -c copy $PLAIN click/both.ts
if command -v afconvert >/dev/null; then
    afconvert -f m4af -d aac -b 64000 click/click.wav click/noted.m4a
fi
rm click/click.wav

# Two small pictures for covers.
ff -f lavfi -i testsrc=size=32x32 -frames:v 1 -q:v 20 $PLAIN -f image2 cover.jpg
ff -f lavfi -i color=red:size=16x16 -frames:v 1 $PLAIN -f image2 cover.png

ls -l . segments ts webm ogg click
