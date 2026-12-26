#!/bin/sh
# Tests that package.sh stops, and says why, where it can't work:
#
#     packaging/macos/test.sh
#
# Each test runs it with a PATH of its own, in which one thing is wrong.
# Nothing is built.
set -eu

cd "$(dirname "$0")/../.."
bin=$PWD/target/package-tests
failed=0

# A PATH with all that package.sh looks for before it builds.
fresh() {
    rm -rf "$bin"
    mkdir -p "$bin"
    for real in awk cargo codesign dirname dwarfdump env hdiutil lipo mkdir otool plutil \
        python3 rm rustc sed strings uname vtool xcrun; do
        ln -s "$(command -v "$real")" "$bin/$real"
    done
}

# fake <tool> <lines of sh>: puts a made-up tool in the place of the real one.
fake() {
    rm -f "$bin/$1"
    printf '#!/bin/sh\n%s\n' "$2" >"$bin/$1"
    chmod +x "$bin/$1"
}

# stops <what is wrong> <the last thing it should say> [words for package.sh]
stops() {
    what=$1
    expected=$2
    shift 2
    if said=$(PATH=$bin /bin/sh packaging/macos/package.sh "$@" 2>&1 </dev/null); then
        printf 'FAILED  %s: it did not stop\n' "$what"
        failed=1
    elif [ "$(printf '%s\n' "$said" | tail -n 1)" != "$expected" ]; then
        printf 'FAILED  %s: it said\n%s\n' "$what" "$said"
        failed=1
    else
        printf 'ok      %s\n' "$what"
    fi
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
fake python3 'echo "licences: a 1.0.0 has no licence text (it says: nothing)" >&2; exit 1'
# Should it go on after that, it must not get far.
fake cargo 'case $1 in pkgid) echo "path+file:///a#0.1.0" ;; *) echo "building"; exit 1 ;; esac'
stops "a crate without a licence" "licences: a 1.0.0 has no licence text (it says: nothing)"

rm -rf "$bin" target/package/new.noindex
exit "$failed"
