#!/bin/sh
# Makes "All Media Downloader.app" and its disk image from a release build:
#
#     packaging/macos/package.sh [arm64 | x86_64 | universal]
#
# Without a word it builds for the kind of Mac it runs on. Everything goes to
# target/package, nothing is installed. packaging/README.md says more.
set -eu
umask 022

##############################################################################
# WHAT A RELEASE SETS

# THE OWNER'S IDENTITY GOES HERE, or into the environment: the name of a
# "Developer ID Application" certificate. "-" is an ad-hoc signature, which
# is only good for the Mac that made it.
SIGN_IDENTITY=${SIGN_IDENTITY:--}

# What macOS may hand to the app: the names of files in opens/, with spaces
# between them. Each one is a promise, so it is added when the app keeps it:
# "magnet torrent" with M6, "amd" with the app's own links.
OPENS=""

# The oldest macOS it starts on. Rust's own floor for Apple silicon; gpui
# 0.2.2 builds its shaders for 10.15.7. Not tried on a system that old.
MIN_MACOS=11.0
##############################################################################

name="All Media Downloader"
file_name=AllMediaDownloader
programs="allmedia allmedia-native-host"

say() {
    printf '\n%s\n' "$*"
}

fail() {
    printf 'package: %s\n' "$*" >&2
    exit 1
}

# The machine and its tools, before anything is built.

[ "$(uname -s)" = Darwin ] || fail "this makes a macOS bundle and needs macOS, not $(uname -s)"

for tool in awk codesign dwarfdump hdiutil lipo otool plutil python3 strings vtool xcrun; do
    command -v "$tool" >/dev/null || fail "$tool is missing; it comes with macOS or with Xcode"
done
for tool in cargo rustc; do
    command -v "$tool" >/dev/null || fail "$tool is missing: install Rust from https://rustup.rs"
done

root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root"

rust=$(rustc --version) || fail "rustc does not start; the toolchain is the one in rust-toolchain.toml"
case $rust in
    *-nightly* | *-beta* | *-dev*) fail "a release needs a stable toolchain, and this is $rust" ;;
esac

arch=${1:-$(uname -m)}
case $arch in
    arm64) targets=aarch64-apple-darwin ;;
    x86_64) targets=x86_64-apple-darwin ;;
    universal) targets="aarch64-apple-darwin x86_64-apple-darwin" ;;
    *) fail "unknown kind of Mac '$arch': arm64, x86_64 or universal" ;;
esac
for target in $targets; do
    [ -d "$(rustc --print target-libdir --target "$target")" ] ||
        fail "Rust can't build for $target yet: rustup target add $target"
done

# gpui compiles its shaders. Xcode 26 and later bring the compiler separately.
xcrun metal --version >/dev/null 2>&1 ||
    fail "Xcode's Metal compiler is missing: xcodebuild -downloadComponent MetalToolchain"

for part in $OPENS; do
    [ -f "packaging/macos/opens/$part.plist" ] || fail "opens/$part.plist does not exist"
done

version=$(cargo pkgid --locked -p allmedia-desktop) || fail "cargo can't read the workspace"
version=${version##*[#@]}
# The app names itself in one place only.
identifier=$(sed -n 's/^pub(crate) const APP_ID: &str = "\(.*\)";$/\1/p' apps/allmedia-desktop/src/main.rs)
[ -n "$identifier" ] || fail "APP_ID is not in apps/allmedia-desktop/src/main.rs any more"

work=$root/target/package
# macOS finds every app on the disk by itself and offers it for opening files
# and links. Not in folders with this ending, and these are not installed.
out=$work/$version-$arch.noindex
new=$work/new.noindex
image=$file_name-$version-$arch.dmg
mount=$new/mount
# What the disk image shows.
shown=$new/shown
app="$shown/$name.app"

rm -rf "$new"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$mount"

# Before the build, because it is quick and can say no.
say "Licences"
targets_of_licences=
for target in $targets; do
    targets_of_licences="$targets_of_licences --target $target"
done
# shellcheck disable=SC2086 # one word for each
python3 packaging/licences.py $targets_of_licences allmedia-desktop allmedia-native-host \
    >"$app/Contents/Resources/Licences.txt"

# The release profile strips the programs. Here they keep what turns the
# numbers of a crash report into lines of code, in a .dSYM of its own.
# Paths of this machine, with the name of its user in them, get other names.
separator=$(printf '\037')
paths="--remap-path-prefix=$root=/allmedia"
paths="$paths$separator--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
paths="$paths$separator--remap-path-prefix=$(rustc --print sysroot)=/rust"
for target in $targets; do
    say "Building $version for $target"
    CARGO_TARGET_DIR="$work/build" \
        MACOSX_DEPLOYMENT_TARGET="$MIN_MACOS" \
        CARGO_PROFILE_RELEASE_DEBUG=line-tables-only \
        CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO=packed \
        CARGO_ENCODED_RUSTFLAGS="$paths" \
        cargo build --release --locked --bins --target "$target" \
        -p allmedia-desktop -p allmedia-native-host
done

say "Putting the bundle together"

# joined <path in a release folder> <result>: that file for every kind of Mac
# asked for, in one.
joined() {
    path=$1
    result=$2
    set --
    for target in $targets; do
        set -- "$@" "$work/build/$target/release/$path"
    done
    if [ $# = 1 ]; then
        cp -X "$1" "$result"
    else
        lipo -create "$@" -output "$result"
    fi
}

for program in $programs; do
    joined "$program" "$app/Contents/MacOS/$program"
    # The first one's folder is a link to where cargo made it.
    cp -RLX "$work/build/${targets%% *}/release/$program.dSYM" "$new/$program.dSYM"
    symbols=$(printf %s "$program" | tr - _)
    joined "$program.dSYM/Contents/Resources/DWARF/$symbols" \
        "$new/$program.dSYM/Contents/Resources/DWARF/$symbols"
done
cp -X packaging/macos/icon/AllMedia.icns "$app/Contents/Resources/AllMedia.icns"

plist=$app/Contents/Info.plist
cp -X packaging/macos/Info.plist "$plist"
# Apple wants numbers only: 1.0.0 for 1.0.0-beta.2.
plutil -replace CFBundleShortVersionString -string "${version%%[-+]*}" "$plist"
plutil -replace CFBundleVersion -string "${version%%[-+]*}" "$plist"
plutil -replace CFBundleIdentifier -string "$identifier" "$plist"
plutil -replace LSMinimumSystemVersion -string "$MIN_MACOS" "$plist"
for part in $OPENS; do
    for key in CFBundleURLTypes CFBundleDocumentTypes UTImportedTypeDeclarations; do
        # Each list of a part has one entry, and two parts can share a list.
        entry=$(plutil -extract "$key.0" xml1 -o - "packaging/macos/opens/$part.plist" 2>/dev/null) || continue
        plutil -extract "$key" xml1 -o /dev/null "$plist" >/dev/null 2>&1 || plutil -insert "$key" -array "$plist"
        plutil -insert "$key" -xml "$entry" -append "$plist"
    done
done

# From the inside out. The hardened runtime is on for the ad-hoc signature
# too, so that what is tried here runs under the rules of a release.
sign() {
    if [ "$SIGN_IDENTITY" = - ]; then
        codesign --force --sign - --options runtime "$@"
    else
        # NOT TRIED: nobody but the owner has the certificate.
        codesign --force --sign "$SIGN_IDENTITY" --options runtime --timestamp "$@"
    fi
}
sign --identifier "$identifier.native-host" "$app/Contents/MacOS/allmedia-native-host"
sign "$app"

ln -s /Applications "$shown/Applications"

# The same dates in every run: those of the commit.
if stamp=$(TZ=UTC git log -1 --format=%cd --date=format-local:%Y%m%d%H%M.%S 2>/dev/null); then
    find "$shown" -exec env TZ=UTC touch -h -t "$stamp" {} +
fi

say "Checking the bundle"

plutil -lint "$plist"
codesign --verify --deep --strict "$app"
for program in $programs; do
    file=$app/Contents/MacOS/$program
    foreign=$(otool -L "$file" | awk '/^\t/ && $1 !~ "^(/usr/lib|/System/Library)/" { print $1 }')
    [ -z "$foreign" ] || fail "$program needs libraries that other Macs don't have: $foreign"
    oldest=$(vtool -show-build "$file" | awk '$1 == "minos" { print $2 }' | sort -u)
    [ "$oldest" = "$MIN_MACOS" ] || fail "$program was built for macOS $oldest, not $MIN_MACOS"
    ids=$(dwarfdump --uuid "$file" | awk '{ print $2, $3 }' | sort)
    [ "$ids" = "$(dwarfdump --uuid "$new/$program.dSYM" | awk '{ print $2, $3 }' | sort)" ] ||
        fail "$program.dSYM does not belong to $program"
    # One kind is known: gpui's compiled shaders say how they were made.
    private=$(strings -a "$file" | grep -F "$HOME/" | grep -v -F -e /shaders.metal -e /shaders.air | head -3) || :
    [ -z "$private" ] || fail "$program has paths of this machine in it: $private"
done

say "Making the disk image"

# macOS 27 calls hdiutil deprecated and names `diskutil image` for the same.
# It still works, and older systems have it too.
hdiutil create -quiet -ov -fs HFS+ -format ULMO -volname "$name" -srcfolder "$shown" "$new/$image"
if [ "$SIGN_IDENTITY" != - ]; then
    # NOT TRIED, as above.
    codesign --sign "$SIGN_IDENTITY" --timestamp "$new/$image"
fi

# As a user gets it, but out of sight.
trap 'hdiutil detach -quiet -force "$mount" || :' EXIT
trap 'exit 1' HUP INT TERM
hdiutil attach -quiet -readonly -nobrowse -noautoopen -mountpoint "$mount" "$new/$image"
diff -r "$app" "$mount/$name.app" || fail "the app in the image is not the one that was made"
codesign --verify --deep --strict "$mount/$name.app"
[ "$(readlink "$mount/Applications")" = /Applications ] || fail "the image has no link to Applications"
hdiutil detach -quiet "$mount"
trap - EXIT
rmdir "$mount"

mv "$app" "$new/"
rm -r "$shown"
rm -rf "$out"
mv "$new" "$out"

say "Done: $out"
cd "$out"
du -sh -- *
