#!/bin/sh
# Tests that package.sh stops, and says why, where it can't work, and that it
# lets go of its disk image:
#
#     packaging/macos/test.sh
#
# Each test runs it with a PATH of its own, in which one thing is wrong. The
# app is not built: where a test needs programs, it gets two that do nothing.
# All of it stays in target/package-tests.
#
# shellcheck disable=SC2016 # the made-up tools fill in their own variables
set -eu

cd "$(dirname "$0")/../.."
tests=$(pwd -P)/target/package-tests
bin=$tests/bin
PACKAGE_DIR=$tests/package
export PACKAGE_DIR
failed=0

ok() {
    printf 'ok      %s\n' "$what"
}

wrong() {
    printf 'FAILED  %s: %s\n' "$what" "$*"
    failed=1
}

# A PATH with all that package.sh looks for before it builds.
fresh() {
    rm -rf "$bin"
    mkdir -p "$bin"
    for real in awk cargo codesign dirname dwarfdump env hdiutil lipo mkdir otool plutil \
        python3 rm rustc sed strings uname vtool xcodebuild xcrun; do
        ln -s "$(command -v "$real")" "$bin/$real"
    done
    path=$bin
}

# fake <tool> <lines of sh>: puts a made-up tool in the place of the real one,
# which the lines can call as "$real".
fake() {
    rm -f "$bin/$1"
    printf '#!/bin/sh\nreal=%s\n%s\n' "$(command -v "$1")" "$2" >"$bin/$1"
    chmod +x "$bin/$1"
}

# A PATH with everything, and a cargo that "builds" two small programs.
small() {
    fresh
    path=$bin:$PATH
    echo 'int main(void) { return 0; }' >"$tests/small.c"
    fake cargo 'case $1 in
        pkgid) echo "path+file:///a#0.0.0-test" ;;
        build)
            while [ "$1" != --target ]; do shift; done
            mkdir -p "$CARGO_TARGET_DIR/$2/release"
            cd "$CARGO_TARGET_DIR/$2/release"
            for program in allmedia allmedia-native-host; do
                rm -rf "$program.dSYM"
                xcrun clang -g -o "$program" "'"$tests"'/small.c"
                strip -S "$program" 2>/dev/null
                symbols=$program.dSYM/Contents/Resources/DWARF
                [ "$program" = allmedia ] || mv "$symbols/$program" "$symbols/allmedia_native_host"
            done ;;
        *) exec "$real" "$@" ;;
    esac'
}

run() {
    PATH=$path /bin/sh packaging/macos/package.sh "$@" 2>&1 </dev/null
}

# stops <what is wrong> <the last it should say> [words for package.sh]
stops() {
    what=$1
    expected=$2
    shift 2
    if said=$(run "$@"); then
        wrong "it did not stop"
    elif [ "$(printf '%s\n' "$said" | tail -n "$(printf '%s\n' "$expected" | wc -l)")" != "$expected" ]; then
        wrong "it said
$said"
    elif images; then
        wrong "it left an image attached"
    else
        ok
    fi
}

# works <what is special> [a line it should say]
works() {
    what=$1
    expected=${2:-Done: $result}
    rm -rf "$result"
    if ! said=$(run); then
        wrong "it stopped, and said
$said"
    elif ! printf '%s\n' "$said" | grep -qxF "$expected"; then
        wrong "it did not say \"$expected\", but
$said"
    elif ! [ -f "$result/AllMediaDownloader-0.0.0-test-$(uname -m).dmg" ] ||
        ! [ -x "$result/All Media Downloader.app/Contents/MacOS/allmedia" ]; then
        wrong "there is no result"
    elif images; then
        wrong "it left an image attached"
    else
        ok
    fi
}
result=$PACKAGE_DIR/0.0.0-test-$(uname -m)

# Whether an image of these tests is attached.
images() {
    hdiutil info | grep -qF "$PACKAGE_DIR/"
}

fresh
fake uname 'echo Linux'
stops "another system" "package: this makes a macOS bundle and needs macOS, not Linux"

for tool in hdiutil codesign python3; do
    fresh
    rm "$bin/$tool"
    stops "no $tool" "package: $tool is missing; it comes with macOS or with Xcode"
done

for tool in cargo rustc; do
    fresh
    rm "$bin/$tool"
    stops "no $tool" "package: $tool is missing: install Rust from https://rustup.rs"
done

fresh
fake rustc 'exit 1'
stops "a toolchain that is not there" \
    "package: rustc does not start; the toolchain is the one in rust-toolchain.toml"

fresh
fake rustc 'echo "rustc 1.102.0-nightly (abc 2026-12-01)"'
stops "a toolchain that is no release" \
    "package: a release needs a stable toolchain, and this is rustc 1.102.0-nightly (abc 2026-12-01)"

fresh
stops "an unknown kind of Mac" "package: unknown kind of Mac 'ppc': arm64, x86_64 or universal" ppc

fresh
fake rustc 'case $1 in --version) echo "rustc 1.100.0" ;; *) echo /nowhere ;; esac'
stops "a kind of Mac that Rust can't build for" \
    "package: Rust can't build for x86_64-apple-darwin yet: rustup target add x86_64-apple-darwin" x86_64

fresh
# What Apple's own says when only the command line tools are selected.
fake xcodebuild 'echo "xcode-select: error: tool '"'xcodebuild'"' requires Xcode" >&2; exit 1'
stops "the command line tools without Xcode" "xcode-select: error: tool 'xcodebuild' requires Xcode
package: this needs Xcode: install it and select it with xcode-select, or name it in DEVELOPER_DIR"

fresh
fake xcrun 'exit 1'
stops "no Metal compiler" \
    "package: Xcode's Metal compiler is missing: xcodebuild -downloadComponent MetalToolchain"

fresh
fake python3 'case $1 in
    *licences.py) echo "licences: a 1.0.0 names no licence" >&2; exit 1 ;;
    *) exec "$real" "$@" ;;
esac'
# Should it go on after that, it must not get far.
fake cargo 'case $1 in pkgid) echo "path+file:///a#0.1.0" ;; *) echo "building"; exit 1 ;; esac'
stops "a crate without a licence" "licences: a 1.0.0 names no licence"

# What the made bundle says about itself.
says() {
    plutil -extract "$1" raw -o - "$result/All Media Downloader.app/Contents/Info.plist" 2>/dev/null
}

small
export OPENS=
works "no links and no files"
what="with nothing in OPENS the app claims none"
if says CFBundleURLTypes || says CFBundleDocumentTypes || says UTImportedTypeDeclarations; then
    wrong "it claims some"
else
    ok
fi
unset OPENS

small
works "small programs"
what="the links and files that the app can open, each once"
found="$(says CFBundleURLTypes) $(says CFBundleURLTypes.0.CFBundleURLSchemes.0)"
found="$found $(says CFBundleURLTypes.1.CFBundleURLSchemes.0) $(says CFBundleDocumentTypes)"
found="$found $(says CFBundleDocumentTypes.0.LSItemContentTypes.0)"
found="$found $(says UTImportedTypeDeclarations.0.UTTypeIdentifier)"
if [ "$found" = "2 magnet allmedia 1 org.bittorrent.torrent org.bittorrent.torrent" ]; then
    ok
else
    wrong "it has $found"
fi
what="it does not ask to be the one that opens them"
found="$(says CFBundleDocumentTypes.0.LSHandlerRank) $(says CFBundleDocumentTypes.0.CFBundleTypeRole)"
found="$found $(says CFBundleURLTypes.0.CFBundleTypeRole) $(says CFBundleURLTypes.1.CFBundleTypeRole)"
if [ "$found" = "Alternate Viewer Viewer Viewer" ]; then ok; else wrong "it has $found"; fi

# Without both of these macOS refuses what shuts down the computer.
what="the app may ask System Events, and says why"
may=$(codesign -d --entitlements - --xml "$result/All Media Downloader.app" 2>/dev/null |
    plutil -extract 'com\.apple\.security\.automation\.apple-events' raw -o - - 2>/dev/null)
if [ "$may" = true ] && [ -n "$(says NSAppleEventsUsageDescription)" ]; then
    ok
else
    wrong "it may not: '$may'"
fi

# "Set up..." in the settings starts the native host, and that one the app:
# each looks for the other in its own folder.
what="the native host beside the app"
beside="$result/All Media Downloader.app/Contents/MacOS"
if [ -x "$beside/allmedia-native-host" ]; then ok; else wrong "there is none"; fi

what="the extension for both kinds of browsers"
python3 packaging/extension.py "$tests/extension"
if said=$(diff -r "$tests/extension" \
    "$result/All Media Downloader.app/Contents/Resources/browser-extension" 2>&1); then
    ok
else
    wrong "$said"
fi

# Another file is read in the place of opens/magnet.plist.
other='for word; do
    shift
    case $word in *opens/magnet.plist) word="'$tests'/magnet.plist" ;; esac
    set -- "$@" "$word"
done
exec "$real" "$@"'
fresh
fake plutil "$other"
echo '<plist><dict>' >"$tests/magnet.plist"
stops "a part that can't be read" "$tests/magnet.plist: (Encountered unexpected EOF)
package: opens/magnet.plist can't be read"
small
fake plutil "$other"
echo '<plist><dict><key>CFBundleURLType</key><array/></dict></plist>' >"$tests/magnet.plist"
stops "a part that adds nothing" \
    "package: opens/magnet.plist has nothing that macOS could hand to the app"
echo '<plist><dict><key>CFBundleURLTypes</key><string>1</string></dict></plist>' >"$tests/magnet.plist"
stops "a part with something else than a list" \
    "package: CFBundleURLTypes in opens/magnet.plist is not a list"
fresh
export OPENS=none
stops "a part that is not there" "package: opens/none.plist does not exist"
unset OPENS

for tool in otool vtool dwarfdump strings; do
    small
    fake "$tool" 'echo "'$tool': out of order" >&2; exit 1'
    stops "$tool fails" "$tool: out of order
package: $tool can't read allmedia"
done
small
fake dwarfdump ''
stops "a program without a UUID" "package: allmedia has no UUID, so nothing finds its .dSYM"
small
fake otool '"$real" "$@"; printf "\t/opt/other/lib/libother.dylib (compatibility version 1.0.0)\n"'
stops "a library that other Macs don't have" \
    "package: allmedia needs libraries that other Macs don't have: /opt/other/lib/libother.dylib"
small
echo 'const char *from = "'"$HOME"'/a/b.rs"; int main(void) { return !from; }' >"$tests/small.c"
stops "a path of this machine" \
    "package: allmedia has paths of this machine in it: $HOME/a/b.rs"

for step in create attach; do
    small
    fake hdiutil 'case $1 in
        '$step') echo "hdiutil: '$step' failed - No space left on device" >&2; exit 1 ;;
        *) exec "$real" "$@" ;;
    esac'
    case $step in
        create) why="the disk image could not be made" ;;
        attach) why="the disk image was made and does not open" ;;
    esac
    stops "hdiutil $step fails" "hdiutil: $step failed - No space left on device
package: $why"
done

small
# The last thing that looks into the image: here something else goes on reading.
fake readlink 'sleep 600 <"${1%/*}/All Media Downloader.app/Contents/Info.plist" >/dev/null 2>&1 &
echo $! >"'"$tests"'/reader"
exec "$real" "$@"'
works "an image that something still reads" \
    "package: something still reads the disk image; letting go of it by force"
kill "$(cat "$tests/reader")" || wrong "nothing was reading it"

small
fake diff 'kill -9 $PPID'
{ run || :; } >/dev/null 2>&1
what="a run that is killed"
if images; then ok; else wrong "it left no image, so the next test shows nothing"; fi
small
works "an image that a killed run has left"

rm -rf "$tests"
exit "$failed"
