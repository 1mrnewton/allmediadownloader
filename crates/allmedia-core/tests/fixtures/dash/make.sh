#!/bin/sh
# Makes the DASH stream in this folder. Run it from anywhere:
#
#     sh crates/allmedia-core/tests/fixtures/dash/make.sh
#
# Two pictures (1280x720 and 320x180) and one sound, two seconds of each in
# four segments, as a site offers a video in several qualities. They are made
# from synthetic sources, ffmpeg's colour bars and a 440 Hz sine tone;
# nothing here comes from a site. The files are committed, so the tests need
# no ffmpeg. Encoders differ between ffmpeg builds, so a new run gives files
# that differ in their bytes, which the tests do not depend on.
#
# Made with ffmpeg 8.1.1 (libx264 and the native AAC encoder). Set FFMPEG to
# use another binary.
set -eu

cd "$(dirname "$0")"
FFMPEG="${FFMPEG:-ffmpeg}"
rm -f ./*.m4s ./*.mpd

# The sound begins at zero like the picture, and its segments do not end
# where those of the picture do. A keyframe opens each half second.
"$FFMPEG" -hide_banner -loglevel error -y \
    -f lavfi -i smptebars=size=1280x720:rate=24 \
    -f lavfi -i sine=frequency=440:sample_rate=48000 -t 2 \
    -filter_complex "[0:v]split[big][s];[s]scale=320:180[small]" \
    -map "[big]" -map "[small]" -map 1:a \
    -c:v libx264 -preset veryslow -crf 40 -pix_fmt yuv420p -bf 2 \
    -g 12 -keyint_min 12 -sc_threshold 0 \
    -c:a aac -b:a 32k -ac 1 \
    -map_metadata -1 -fflags +bitexact -flags:v +bitexact -flags:a +bitexact \
    -f dash -seg_duration 0.5 -use_template 1 -use_timeline 1 \
    -adaptation_sets "id=0,streams=v id=1,streams=a" \
    -init_seg_name 'init-$RepresentationID$.m4s' \
    -media_seg_name '$RepresentationID$-$Number$.m4s' \
    film.mpd

ls -l .
