#!/bin/sh
# Makes the PNGs again from the drawings in this folder. Only needed when a
# drawing changes: the results are in Git.
set -eu

fail() {
    printf 'icon: %s\n' "$*" >&2
    exit 1
}

command -v sips >/dev/null || fail "this needs macOS: sips comes with it"
case $(sips --formats) in
    *public.svg-image*) ;;
    *) fail "sips on this macOS can't read an SVG" ;;
esac

cd "$(dirname "$0")"
mkdir -p png
for size in 16 24 32 48 64 128 256 512; do
    drawing=icon-$size.svg
    [ -f "$drawing" ] || drawing=icon.svg
    sips -s format png -z "$size" "$size" "$drawing" --out "png/$size.png" >/dev/null
done
