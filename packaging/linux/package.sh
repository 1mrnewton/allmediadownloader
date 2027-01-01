#!/bin/sh
# Makes the .deb and the AppImage from programs that are built already:
#
#     packaging/linux/package.sh <folder with the programs> <x86_64 | aarch64>
#
# It only puts files together, so it runs on any system; the programs come from
# Linux. Everything goes to target/package, nothing is installed and nothing
# downloaded. packaging/README.md says more.
set -eu
umask 022

##############################################################################
# WHAT A RELEASE SETS

# Who answers for the package, with an address, because Debian wants one. This
# one takes no mail.
MAINTAINER=${MAINTAINER:-1MrNewton <1mrnewton@users.noreply.github.com>}

# What the system may hand to the app, with spaces between them, the same as in
# macos/package.sh. The user chooses which app opens a link or a file; this
# only puts the app on the list. With OPENS set to nothing it is not on it.
OPENS=${OPENS-magnet torrent allmedia}

# The program that makes an AppImage of a folder.
APPIMAGETOOL=${APPIMAGETOOL:-$(command -v appimagetool || :)}
##############################################################################

name=allmediadownloader
file_name=AllMediaDownloader

say() {
    printf '\n%s\n' "$*"
}

fail() {
    printf 'package: %s\n' "$*" >&2
    exit 1
}

[ $# = 2 ] || fail "two words, please: the folder with the programs, and x86_64 or aarch64"
[ -d "$1" ] || fail "there is no folder $1"
programs=$(cd "$1" && pwd -P)
arch=$2
target=$arch-unknown-linux-gnu
case $arch in
    x86_64) deb_arch=amd64 ;;
    aarch64) deb_arch=arm64 ;;
    *) fail "unknown processor '$arch': x86_64 or aarch64" ;;
esac

types=
for part in $OPENS; do
    case $part in
        magnet) types="${types}x-scheme-handler/magnet;" ;;
        torrent) types="${types}application/x-bittorrent;" ;;
        allmedia) types="${types}x-scheme-handler/allmedia;" ;;
        *) fail "unknown word '$part' in OPENS: magnet, torrent or allmedia" ;;
    esac
done

if [ -n "$APPIMAGETOOL" ]; then
    # Debian's sh finds a file that nobody can run, too.
    { tool=$(command -v "$APPIMAGETOOL") && [ -f "$tool" ] && [ -x "$tool" ]; } ||
        fail "APPIMAGETOOL is $APPIMAGETOOL, and that is no program"
    APPIMAGETOOL=$(cd "$(dirname "$tool")" && pwd -P)/${tool##*/}
fi

command -v python3 >/dev/null || fail "python3 is missing"
for tool in cargo rustc; do
    command -v "$tool" >/dev/null || fail "$tool is missing: install Rust from https://rustup.rs"
done

root=$(cd "$(dirname "$0")/../.." && pwd -P)
cd "$root"
linux=packaging/linux

# The licences name the parts of the standard library that is in the programs.
[ -d "$(rustc --print target-libdir --target "$target")" ] ||
    fail "Rust's standard library for $target is missing: rustup target add $target"

version=$(cargo pkgid --locked -p allmedia-desktop) || fail "cargo can't read the workspace"
version=${version##*[#@]}
# The app names itself in one place only.
id=$(sed -n 's/^const LINUX_ID: &str = "\(.*\)";$/\1/p' apps/allmedia-desktop/src/main.rs)
[ -n "$id" ] || fail "LINUX_ID is not in apps/allmedia-desktop/src/main.rs any more"

# The date of every file: that of the commit. appimagetool uses it too.
SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct 2>/dev/null || :)}
[ -n "$SOURCE_DATE_EPOCH" ] ||
    fail "this is no Git checkout to take a date from: set SOURCE_DATE_EPOCH"
export SOURCE_DATE_EPOCH

# Before the licences, because it is quick and can say no.
depends=$(python3 $linux/programs.py depends "$arch" "$programs")

# The test gives it a folder of its own.
work=${PACKAGE_DIR:-$root/target/package}
out=$work/$version-linux-$arch
new=$work/new-linux
rm -rf "$new"

say "Putting the files together"

# As they lie in the system. Both programs are in one folder, because the host
# looks for the app beside itself. Only the app is a command for people.
files=$new/files
share=$files/usr/share
mkdir -p "$files/usr/bin" "$files/usr/lib/$name" "$share/applications" "$share/doc/$name"
for program in allmedia allmedia-native-host; do
    cp "$programs/$program" "$files/usr/lib/$name/$program"
    chmod 755 "$files/usr/lib/$name/$program"
done
ln -s "../lib/$name/allmedia" "$files/usr/bin/allmedia"
# "Set up..." in the settings shows it to the user, who shows it to a browser.
python3 packaging/extension.py "$files/usr/lib/$name/browser-extension"

python3 packaging/licences.py --target "$target" allmedia-desktop allmedia-native-host \
    >"$share/doc/$name/copyright"

desktop=$share/applications/$id.desktop
sed "s/@ID@/$id/" $linux/app.desktop >"$desktop"
[ -z "$types" ] || printf 'MimeType=%s\n' "$types" >>"$desktop"

for picture in "$linux"/icon/png/*.png; do
    size=$(basename "$picture" .png)
    mkdir -p "$share/icons/hicolor/${size}x$size/apps"
    cp "$picture" "$share/icons/hicolor/${size}x$size/apps/$id.png"
done
mkdir -p "$share/icons/hicolor/scalable/apps"
cp $linux/icon/icon.svg "$share/icons/hicolor/scalable/apps/$id.svg"

# The same files, and what an AppImage has at its top.
appdir=$new/$file_name-$version-$arch.AppDir
cp -R "$files" "$appdir"
cp $linux/AppRun "$appdir/AppRun"
cp "$desktop" "$appdir/$id.desktop"
cp $linux/icon/png/256.png "$appdir/$id.png"
ln -s "$id.png" "$appdir/.DirIcon"

say "Making the .deb"

mkdir -p "$files/usr/lib/mozilla/native-messaging-hosts"
cp $linux/firefox.json "$files/usr/lib/mozilla/native-messaging-hosts/app.allmedia.host.json"

# In Debian's order a "~" comes before everything, even the end, and so
# 1.0.0~beta.2 before 1.0.0. A "-" would begin a revision of the package.
deb_version=$(printf %s "$version" | tr - '~')
cat >"$new/control" <<END
Package: $name
Version: $deb_version
Architecture: $deb_arch
Maintainer: $MAINTAINER
Installed-Size: @SIZE@
Depends: $depends
Recommends: mesa-vulkan-drivers | vulkan-icd, xdg-desktop-portal, xdg-utils
Suggests: ffmpeg
Section: net
Priority: optional
Homepage: https://github.com/1mrnewton/allmediadownloader
Description: fast downloads of files, videos and music
 All Media Downloader fetches a file over several connections at once, and goes
 on where it stopped after an interruption.
 .
 It also takes links to posts and videos on many sites, and asks which quality
 to save.
END
python3 $linux/deb.py "$files" "$new/control" "$new/${name}_${deb_version}_$deb_arch.deb"
rm -r "$files" "$new/control"

# From here on there is something to keep. It gets its place, also when there
# can be no AppImage.
problem=
image=$file_name-$version-$arch.AppImage
if [ -z "$APPIMAGETOOL" ]; then
    problem="the AppImage needs appimagetool: get it from \
https://github.com/AppImage/appimagetool/releases and set APPIMAGETOOL to its path"
elif ! libraries=$(python3 $linux/programs.py bring "$arch" "$programs"); then
    # It has said why.
    problem="the AppImage was not made"
else
    for library in $libraries; do
        mkdir -p "$appdir/usr/lib/$name/lib"
        cp -L "$programs/lib/$library" "$appdir/usr/lib/$name/lib/$library"
        cp "$programs/lib/$library.copyright" "$appdir/usr/share/doc/$name/$library.copyright"
    done
fi
# appimagetool wants everybody to be able to read all of it, whatever the umask
# of this checkout was and the modes of the libraries. deb.py sets them itself.
chmod -R u+w,a+rX "$appdir"
if [ -z "$problem" ]; then
    say "Making the AppImage"
    # Without a page for software shops, which it would look for: there is none.
    ARCH=$arch "$APPIMAGETOOL" --no-appstream "$appdir" "$new/$image" || {
        problem="appimagetool could not make the AppImage"
        rm -f "$new/$image"
    }
fi
rm -rf "$out"
mv "$new" "$out"

say "Done: $out"
(cd "$out" && du -sh -- *)
[ -z "$problem" ] || fail "$problem"
