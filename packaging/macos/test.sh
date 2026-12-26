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
        python3 rm rustc sed strings uname vtool xcrun; do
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

small
works "small programs"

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
