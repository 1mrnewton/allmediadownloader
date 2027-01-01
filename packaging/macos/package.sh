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
# between them. The user chooses which app opens a link or a file; this only
# puts the app on the list. With OPENS set to nothing it is not on it.
OPENS=${OPENS-magnet torrent allmedia}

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

for tool in awk codesign dwarfdump hdiutil lipo otool plutil python3 strings vtool \
    xcodebuild xcrun; do
    command -v "$tool" >/dev/null || fail "$tool is missing; it comes with macOS or with Xcode"
done
for tool in cargo rustc; do
    command -v "$tool" >/dev/null || fail "$tool is missing: install Rust from https://rustup.rs"
done

root=$(cd "$(dirname "$0")/../.." && pwd -P)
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

# gpui compiles its shaders, with a compiler that the command line tools alone
# don't have. Xcode 26 and later bring it separately.
xcodebuild -version >/dev/null ||
    fail "this needs Xcode: install it and select it with xcode-select, or name it in DEVELOPER_DIR"
xcrun metal --version >/dev/null 2>&1 ||
    fail "Xcode's Metal compiler is missing: xcodebuild -downloadComponent MetalToolchain"

for part in $OPENS; do
    [ -f "packaging/macos/opens/$part.plist" ] || fail "opens/$part.plist does not exist"
    plutil -lint -s "packaging/macos/opens/$part.plist" || fail "opens/$part.plist can't be read"
done

version=$(cargo pkgid --locked -p allmedia-desktop) || fail "cargo can't read the workspace"
version=${version##*[#@]}
# The app names itself in one place only.
identifier=$(sed -n 's/^pub(crate) const APP_ID: &str = "\(.*\)";$/\1/p' apps/allmedia-desktop/src/main.rs)
[ -n "$identifier" ] || fail "APP_ID is not in apps/allmedia-desktop/src/main.rs any more"

# test.sh gives it a folder of its own.
work=${PACKAGE_DIR:-$root/target/package}
out=$work/$version-$arch
new=$work/new
image=$file_name-$version-$arch.dmg
# Away from the app: when an image is let go, macOS looks through the folder it
# was in, and puts the apps it finds on its list of what can open things.
mount=$work/mount
# What the disk image shows.
shown=$new/shown
app="$shown/$name.app"

# Runs hdiutil, and shows what it said when it fails. With its own -quiet it
# would not say why.
#
# macOS 27 calls hdiutil deprecated and names `diskutil image` for the same.
# It still works, and older systems have it too.
disk_image() {
    if ! said=$(hdiutil "$@" 2>&1); then
        printf '%s\n' "$said" >&2
        return 1
    fi
}

# The devices of the images that this script has attached, now or in a run
# that was killed. An image keeps the path that it was attached by.
attached() {
    images=$(hdiutil info -plist) || return 1
    printf '%s\n' "$images" | python3 -c '
import plistlib, sys

new, mount = sys.argv[1:]
for image in plistlib.loads(sys.stdin.buffer.read())["images"]:
    parts = image.get("system-entities", [])
    mounts = [part.get("mount-point") for part in parts]
    if parts and (image["image-path"].startswith(new) or mount in mounts):
        print(min(part["dev-entry"] for part in parts))
' "$new/" "$mount"
}

# Lets go of them. By the device, because two images can be mounted on one
# folder, and then its path means the wrong one. That also leaves one of them
# mounted while macOS believes that it is not; only umount helps there.
let_go() {
    devices=$(attached) || return 1
    for device in $devices; do
        # Something may read it for a moment, a virus scanner for one.
        for _ in 1 2 3 4 5; do
            hdiutil detach "$device" >/dev/null 2>&1 && continue 2
            sleep 1
        done
        umount "$device"s* 2>/dev/null && hdiutil detach "$device" >/dev/null 2>&1 && continue
        printf 'package: something still reads the disk image; letting go of it by force\n' >&2
        disk_image detach -force "$device" || return 1
    done
}

let_go || fail "a disk image of an earlier run is still attached: see \`hdiutil info\`, and detach it"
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
# "Set up..." in the settings shows it to the user, who shows it to a browser.
python3 packaging/extension.py "$app/Contents/Resources/browser-extension"

plist=$app/Contents/Info.plist
cp -X packaging/macos/Info.plist "$plist"
# Apple wants numbers only: 1.0.0 for 1.0.0-beta.2.
plutil -replace CFBundleShortVersionString -string "${version%%[-+]*}" "$plist"
plutil -replace CFBundleVersion -string "${version%%[-+]*}" "$plist"
plutil -replace CFBundleIdentifier -string "$identifier" "$plist"
plutil -replace LSMinimumSystemVersion -string "$MIN_MACOS" "$plist"
for part in $OPENS; do
    file=packaging/macos/opens/$part.plist
    added=0
    for key in CFBundleURLTypes CFBundleDocumentTypes UTImportedTypeDeclarations; do
        # A part has some of these lists, and two parts can have the same one.
        plutil -type "$key" "$file" >/dev/null 2>&1 || continue
        count=$(plutil -extract "$key" raw -expect array -o - "$file") ||
            fail "$key in opens/$part.plist is not a list"
        plutil -type "$key" "$plist" >/dev/null 2>&1 || plutil -insert "$key" -array "$plist"
        while [ "$count" -gt 0 ]; do
            count=$((count - 1))
            entry=$(plutil -extract "$key.$count" xml1 -o - "$file")
            plutil -insert "$key" -xml "$entry" -append "$plist"
            added=$((added + 1))
        done
    done
    [ "$added" -gt 0 ] || fail "opens/$part.plist has nothing that macOS could hand to the app"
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
# Under these rules an app may ask another one for something only with this. It
# asks System Events to shut down the computer. codesign wants no comments in it.
sign --entitlements packaging/macos/app.entitlements "$app"

ln -s /Applications "$shown/Applications"

# The same dates in every run: those of the commit.
if stamp=$(TZ=UTC git log -1 --format=%cd --date=format-local:%Y%m%d%H%M.%S 2>/dev/null); then
    find "$shown" -exec env TZ=UTC touch -h -t "$stamp" {} +
fi

say "Checking the bundle"

# told <tool> <words>: what the tool says about a program. When it can't say,
# that is the end, and not a check that found nothing. It is kept before it is
# looked through, because only the last part of a pipeline can stop the script.
told() {
    "$@" || fail "$1 can't read $program"
}

plutil -lint "$plist"
codesign --verify --deep --strict "$app"
for program in $programs; do
    file=$app/Contents/MacOS/$program
    libraries=$(told otool -L "$file")
    foreign=$(printf '%s\n' "$libraries" |
        awk '/^\t/ && $1 !~ "^(/usr/lib|/System/Library)/" { print $1 }')
    [ -z "$foreign" ] || fail "$program needs libraries that other Macs don't have: $foreign"

    built=$(told vtool -show-build "$file")
    oldest=$(printf '%s\n' "$built" | awk '$1 == "minos" { print $2 }' | sort -u)
    [ "$oldest" = "$MIN_MACOS" ] || fail "$program was built for macOS $oldest, not $MIN_MACOS"

    ids=$(told dwarfdump --uuid "$file")
    ids=$(printf '%s\n' "$ids" | awk '{ print $2, $3 }' | sort)
    symbols=$(told dwarfdump --uuid "$new/$program.dSYM")
    symbols=$(printf '%s\n' "$symbols" | awk '{ print $2, $3 }' | sort)
    case $ids in
        *-*) [ "$ids" = "$symbols" ] || fail "$program.dSYM does not belong to $program" ;;
        *) fail "$program has no UUID, so nothing finds its .dSYM" ;;
    esac

    words=$(told strings -a "$file")
    # One kind is known: gpui's compiled shaders say how they were made.
    private=$(printf '%s\n' "$words" | awk -v home="$HOME/" \
        'index($0, home) && !/\/shaders\.(metal|air)/ && n++ < 3')
    [ -z "$private" ] || fail "$program has paths of this machine in it: $private"
done

say "Making the disk image"

disk_image create -ov -fs HFS+ -format ULMO -volname "$name" -srcfolder "$shown" "$new/$image" ||
    fail "the disk image could not be made"
if [ "$SIGN_IDENTITY" != - ]; then
    # NOT TRIED, as above.
    codesign --sign "$SIGN_IDENTITY" --timestamp "$new/$image"
fi

# As a user gets it, but out of sight.
trap 'let_go || :' EXIT
trap 'exit 1' HUP INT TERM
disk_image attach -readonly -nobrowse -noautoopen -mountpoint "$mount" "$new/$image" ||
    fail "the disk image was made and does not open"
diff -r "$app" "$mount/$name.app" || fail "the app in the image is not the one that was made"
codesign --verify --deep --strict "$mount/$name.app" ||
    fail "the signature of the app in the image is not valid"
[ "$(readlink "$mount/Applications")" = /Applications ] || fail "the image has no link to Applications"

# All is checked. It gets its place before the image is let go, so that an
# image which stays busy costs nobody the result.
mv "$app" "$new/"
rm -r "$shown"
rm -rf "$out"
mv "$new" "$out"
if let_go; then
    rmdir "$mount"
else
    printf 'package: the disk image is good, and still attached; the next run lets go of it\n' >&2
fi
trap - EXIT

say "Done: $out"
cd "$out"
du -sh -- *
