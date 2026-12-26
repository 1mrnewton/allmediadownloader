#!/bin/sh
# Makes the PNGs and AllMedia.icns again from the two drawings in this folder.
# Only needed when a drawing changes: the results are in Git.
set -eu

fail() {
    printf 'icon: %s\n' "$*" >&2
    exit 1
}

[ "$(uname -s)" = Darwin ] || fail "this needs macOS: sips and iconutil come with it"
for tool in sips iconutil; do
    command -v "$tool" >/dev/null || fail "$tool is missing"
done
case $(sips --formats) in
    *public.svg-image*) ;;
    *) fail "sips on this macOS can't read an SVG" ;;
esac

cd "$(dirname "$0")"
set_folder=$(cd ../../.. && pwd)/target/package/AllMedia.iconset
rm -rf "$set_folder"
mkdir -p "$set_folder" png

for size in 16 32 64 128 256 512 1024; do
    drawing=icon.svg
    [ "$size" != 16 ] || drawing=icon-16.svg
    sips -s format png -z "$size" "$size" "$drawing" --out "png/$size.png" >/dev/null
done

# What iconutil wants each picture to be called. "@2x" is for sharp screens.
for size in 16 32 128 256 512; do
    cp "png/$size.png" "$set_folder/icon_${size}x${size}.png"
    cp "png/$((size * 2)).png" "$set_folder/icon_${size}x${size}@2x.png"
done
iconutil --convert icns --output AllMedia.icns "$set_folder"
rm -r "$set_folder"
