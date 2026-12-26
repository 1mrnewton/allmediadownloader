#!/bin/sh
# Makes an app bundle of examples/notify.rs, because macOS shows notifications
# of apps only. Starts nothing: the last line says how.
set -eu

cd "$(dirname "$0")/../../.."
target=${CARGO_TARGET_DIR:-target}
app="$target/Notify Example.app"
plist="$app/Contents/Info.plist"

cargo build --package allmedia-notify --example notify

rm -rf "$app"
mkdir -p "$app/Contents/MacOS"
cp "$target/debug/examples/notify" "$app/Contents/MacOS/notify"
plutil -create xml1 "$plist"
# The id of `APP` in notify.rs.
plutil -insert CFBundleIdentifier -string \
	io.github.1mrnewton.allmediadownloader.notify-example "$plist"
plutil -insert CFBundleName -string "Notify Example" "$plist"
plutil -insert CFBundleExecutable -string notify "$plist"
plutil -insert CFBundlePackageType -string APPL "$plist"
# In the Dock it would only be in the way.
plutil -insert LSUIElement -bool true "$plist"
# The notification centre wants a signature. This one names nobody.
codesign --force --sign - "$app"

app=$(cd "$app" && pwd)
echo "Made it. To start it, and to see what it says:"
echo "  open -W --stdout \"\$(tty)\" \"$app\""
