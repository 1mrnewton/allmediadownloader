#!/bin/sh
# Checks what can be checked of the code for Windows and Linux on another
# system, such as a Mac:
#
#     packaging/check-systems.sh              # all of it
#     packaging/check-systems.sh allmedia-ipc # these crates only
#
# For each crate and app: whether it compiles for them, with its tests, and
# without a warning of ours. Then whether the icon and the version are in a
# program for Windows. Nothing is started on Windows or Linux by this, so it
# says nothing about how they work there.
#
# It needs the standard library of Rust for both, and for Windows the GNU
# tools (mingw-w64). It says what is missing and goes on without. For Linux
# the C code of others is left out unless CC_x86_64_unknown_linux_gnu names a
# compiler: in its place an empty library is made, which is enough to check
# what is written in Rust.
#
# It takes a few minutes and 3 GB in target/check-systems, which it deletes in
# the end. KEEP=1 keeps the folder, and the next run is quick. The words of
# the compiler are in target/logs.
set -eu

cd "$(dirname "$0")/.."

windows=x86_64-pc-windows-gnu
linux=x86_64-unknown-linux-gnu
tools=x86_64-w64-mingw32
folder=$(pwd -P)/target/check-systems
logs=target/logs
# In GiB. Other work on the computer needs room as well.
least=12
failed=0

has() {
    command -v "$1" >/dev/null 2>&1
}

quiet_cargo() {
    # As in CI, a warning is an error. The crates of others are not asked.
    # Without what cargo keeps for the next build it takes less of the disk.
    RUSTFLAGS='-D warnings' CARGO_INCREMENTAL=0 \
        nice -n 10 cargo "$@" --locked --target-dir "$folder"
}

# Ends it if the disk gets full.
room() {
    free=$(df -Pk . | awk 'NR == 2 { print int($4 / 1048576) }')
    if [ "$free" -lt "$least" ]; then
        printf '\nstopped: %s GiB are free, and this wants to leave %s\n' "$free" "$least"
        exit 1
    fi
}

# knows <target>: whether Rust has its standard library.
knows() {
    [ -d "$(rustc --print target-libdir --target "$1")" ]
}

# The crates by others that have C code, of those that <crate> has on <target>.
c_code() {
    # Without any, cargo says that there is no "cc".
    cargo tree --locked --prefix none --target "$2" -p "$1" -i cc --depth 1 2>/dev/null |
        sed -n 's/^\([a-z0-9_-]*\) v.*/\1/p' | grep -vx cc | sort -u | tr '\n' ' ' | sed 's/ $//' || true
}

# check <crate> <target>: in a few words how it went.
check() {
    log=$logs/check-$1-$2.log
    if quiet_cargo check --tests --target "$2" -p "$1" >"$log" 2>&1; then
        printf checked
    else
        printf 'FAILED: %s' "$log"
    fi
}

on_windows() {
    if ! knows $windows; then
        printf 'not checkable: rustup target add %s' $windows
        return
    fi
    code=$(c_code "$1" $windows)
    if [ -n "$code" ] && ! has $tools-gcc; then
        printf 'not checkable: %s-gcc is missing, for %s' $tools "$code"
        return
    fi
    check "$1" $windows
}

on_linux() {
    if ! knows $linux; then
        printf 'not checkable: rustup target add %s' $linux
        return
    fi
    code=$(c_code "$1" $linux)
    check "$1" $linux
    if [ -n "$code" ] && [ -n "$left_out" ]; then
        printf ', without the C code of %s' "$code"
    fi
}

# Whether the native host for Windows has its icon and its version in it. The
# desktop app gets them in the same way, and takes much longer to build.
in_the_program() {
    if ! knows $windows || ! has $tools-gcc || ! has $tools-windres; then
        printf 'not checkable: %s-gcc and %s-windres are needed' $tools $tools
        return
    fi
    log=$logs/check-resource.log
    if ! quiet_cargo build --target $windows -p allmedia-native-host \
        --features cross-resource >"$log" 2>&1; then
        printf 'FAILED: %s' "$log"
        return
    fi
    version=$(cargo pkgid --locked -p allmedia-native-host | sed 's/.*[#@]//')
    if ! $tools-windres -O rc "$folder/$windows/debug/allmedia-native-host.exe" >"$log" 2>&1; then
        printf 'FAILED: %s' "$log"
    elif ! LC_ALL=C grep -aq 'Type: group icon' "$log"; then
        printf 'FAILED: there is no icon in it, see %s' "$log"
    elif ! LC_ALL=C grep -aqF "VALUE \"ProductVersion\", \"$version\"" "$log"; then
        printf 'FAILED: the version in it is not %s, see %s' "$version" "$log"
    else
        printf 'its icon and its version, %s, are in it' "$version"
    fi
}

mkdir -p "$folder" "$logs"
[ -n "${KEEP:-}" ] || trap 'rm -rf "$folder"' EXIT
trap 'exit 1' HUP INT TERM

left_out=
if [ -z "${CC_x86_64_unknown_linux_gnu:-}" ] && ! rustc -vV | grep -qx "host: $linux"; then
    left_out=yes
    cat >"$folder/cc" <<'END'
#!/bin/sh
# Stands in for a C compiler and for ar: it makes the files that they would,
# with nothing in them.
while [ $# -gt 0 ]; do
    case $1 in
        -o) shift && : >"$1" ;;
        -o*) : >"${1#-o}" ;;
        *.a) printf '!<arch>\n' >"$1" ;;
    esac
    shift
done
END
    chmod +x "$folder/cc"
    for tool in CC CXX AR RANLIB; do
        export "${tool}_x86_64_unknown_linux_gnu=$folder/cc"
    done
fi

printf '%-26s %-9s %s\n' '' Windows Linux
[ $# -gt 0 ] || set -- crates/* apps/*
for crate; do
    crate=${crate##*/}
    room
    printf '%-26s ' "$crate"
    said=$(on_windows "$crate")
    printf '%-9s ' "$said"
    also=$(on_linux "$crate")
    printf '%s\n' "$also"
    case $said$also in *FAILED*) failed=1 ;; esac
done

room
said=$(in_the_program)
printf '\nallmedia-native-host.exe: %s\n' "$said"
case $said in *FAILED*) failed=1 ;; esac
exit $failed
