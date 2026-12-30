#!/usr/bin/env python3
"""Tests package.sh and its helpers with stand-ins for the programs, on any
system: python3 packaging/linux/test.py

package.sh gets a PATH of its own, with nothing but the tools it may use. All
of it stays in target/package-linux-tests.
"""

import hashlib
import json
import os
import platform
import re
import shutil
import struct
import subprocess
import sys
import unittest

sys.dont_write_bytecode = True
import programs  # noqa: E402
import stand_in  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.append(os.path.dirname(HERE))
import extension  # noqa: E402

ROOT = os.path.dirname(os.path.dirname(HERE))
TESTS = os.path.join(ROOT, "target/package-linux-tests")
MAIN = os.path.join(ROOT, "apps/allmedia-desktop/src/main.rs")
ID = "io.github._1mrnewton.allmediadownloader"
LIB = "usr/lib/allmediadownloader"
# For what Debian calls each processor.
DEBIAN = {"x86_64": "amd64", "aarch64": "arm64"}
# The sh of Debian, where there is one. It knows less than others.
SHELL = shutil.which("dash") or "/bin/sh"
TOOLS = (
    "basename cargo cat chmod cp dirname du git ln mkdir mv python3 rm rustc sed sh tr"
).split()

# The keys of a desktop entry, with the kind of their values:
# https://specifications.freedesktop.org/desktop-entry/latest/recognized-keys.html
KEYS = {
    "Type": "string", "Version": "string", "Name": "string",
    "GenericName": "string", "NoDisplay": "boolean", "Comment": "string",
    "Icon": "string", "Hidden": "boolean", "OnlyShowIn": "list",
    "NotShowIn": "list", "DBusActivatable": "boolean", "TryExec": "string",
    "Exec": "string", "Path": "string", "Terminal": "boolean",
    "Actions": "list", "MimeType": "list", "Categories": "list",
    "Implements": "list", "Keywords": "list", "StartupNotify": "boolean",
    "StartupWMClass": "string", "URL": "string",
    "PrefersNonDefaultGPU": "boolean", "SingleMainWindow": "boolean",
}  # fmt: skip


def read(*path):
    with open(os.path.join(*path), encoding="utf-8") as file:
        return file.read()


def output(*command, **more):
    return subprocess.run(command, check=True, stdout=subprocess.PIPE, **more).stdout


def version():
    """That of the workspace, which the app has."""
    package = read(ROOT, "Cargo.toml").split("\n[workspace.package]\n")[1]
    return re.search(r'(?m)^version = "(.+)"$', package).group(1)


def processor():
    """The kind of processor to test with. The licences name the parts of Rust's
    standard library, so it has to be one that this system has that for: its
    own on Linux, and what was added with rustup elsewhere."""
    for arch in sorted(stand_in.MACHINES, key=lambda arch: arch != platform.machine()):
        target = arch + "-unknown-linux-gnu"
        place = output("rustc", "--print", "target-libdir", "--target", target, cwd=ROOT)
        if os.path.isdir(place.decode().strip()):
            return arch
    return "x86_64"  # and package.sh says what to do


def folder(name):
    path = os.path.join(TESTS, name)
    shutil.rmtree(path, ignore_errors=True)
    os.makedirs(path)
    return path


def script(path, lines):
    if os.path.lexists(path):
        os.remove(path)
    with open(path, "w") as file:
        file.write("#!/bin/sh\n%s\n" % lines)
    os.chmod(path, 0o755)


def path_with(fakes):
    """A PATH with the tools that package.sh uses, and `fakes`, lines of sh, in
    the place of some. They can call the real tool as "$real"."""
    place = folder("bin")
    for tool in TOOLS:
        real = shutil.which(tool)
        os.symlink(real, os.path.join(place, tool))
        if tool in fakes:
            script(os.path.join(place, tool), "real='%s'\n%s" % (real, fakes[tool]))
    return place


VERSION = version()
ARCH = processor()
(OTHER,) = set(stand_in.MACHINES) - {ARCH}

# Licences without asking cargo, which takes a while.
QUICK = {
    "python3": 'case $1 in *licences.py) echo "Licences: $*" ;; *) exec "$real" "$@" ;; esac'
}


def package(arch=ARCH, given=None, fakes=QUICK, args=None, **env):
    """Runs package.sh. What it printed, and whether it worked."""
    given = given or os.path.join(TESTS, "programs-" + arch)
    clean = {
        key: value
        for key, value in os.environ.items()
        if key not in ("APPIMAGETOOL", "MAINTAINER", "OPENS", "SOURCE_DATE_EPOCH")
    }
    done = subprocess.run(
        [SHELL, os.path.join(HERE, "package.sh"), *(args or [given, arch])],
        cwd=TESTS,
        env={
            **clean,
            "PATH": path_with(fakes),
            "PACKAGE_DIR": os.path.join(TESTS, "package"),
            **env,
        },
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        encoding="utf-8",
    )
    return done.stdout, done.returncode == 0


def result(name, version=VERSION, arch=ARCH):
    return os.path.join(TESTS, "package", "%s-linux-%s" % (version, arch), name)


def deb(version=VERSION, arch=ARCH):
    name = "allmediadownloader_%s_%s.deb" % (version.replace("-", "~"), DEBIAN[arch])
    return result(name, version, arch)


def image(kind):
    """The AppImage, or with "AppDir" the folder it is made of."""
    return result("AllMediaDownloader-%s-%s.%s" % (VERSION, ARCH, kind))


def modes(appdir):
    """The files and folders in it that not everybody can read, or that have
    another mode than they should."""
    wrong = {}
    for path, folders, files in os.walk(appdir):
        for name in folders + files:
            mode = os.stat(os.path.join(path, name)).st_mode & 0o777
            runs = name in folders or name in ("AppRun", *programs.PROGRAMS)
            if mode != (0o755 if runs else 0o644):
                wrong[name] = oct(mode)
    return wrong


def unpacked(deb):
    """The control part and the data part of a .deb, unpacked by the system's
    own tools."""
    place = folder("unpacked")
    output("ar", "x", deb, cwd=place)
    for part in ("control", "data"):
        os.mkdir(os.path.join(place, part))
        archive = os.path.join(place, part + ".tar.xz")
        output("tar", "xf", archive, "-C", os.path.join(place, part))
    return place


def fields(control):
    """The fields of a control file; the lines of a long one are joined."""
    found = {}
    for line in control.splitlines():
        if line.startswith(" "):
            found[name] += "\n" + line
        else:
            name, value = line.split(": ", 1)
            assert name not in found, name
            found[name] = value
    return found


class Package(unittest.TestCase):
    """The whole of it, with the real licences."""

    @classmethod
    def setUpClass(cls):
        os.makedirs(TESTS, exist_ok=True)
        for arch in stand_in.MACHINES:
            stand_in.write(folder("programs-" + arch), arch)
        cls.said, _ = package(fakes={})
        cls.deb, cls.appdir = deb(), image("AppDir")
        assert os.path.exists(cls.deb), cls.said

    def test_the_members_of_the_deb(self):
        self.assertEqual(
            output("ar", "t", self.deb).split(),
            [b"debian-binary", b"control.tar.xz", b"data.tar.xz"],
        )
        self.assertEqual(output("ar", "p", self.deb, "debian-binary"), b"2.0\n")

    def listing(self, member):
        """Mode, owner and name of each file, as `tar tv` has them."""
        place = unpacked(self.deb)
        archive = os.path.join(place, member)
        names = output("tar", "tf", archive, encoding="utf-8").splitlines()
        lines = output("tar", "tvf", archive, encoding="utf-8").splitlines()
        self.assertEqual(len(names), len(lines))
        # bsdtar puts the number of links before the owner, and GNU tar writes
        # `root/root`.
        owners = [re.match(r"\S+\s+(?:\d+\s+)?root[\s/]+root\s", line) for line in lines]
        self.assertNotIn(None, owners)
        return {name: line.split()[0] for name, line in zip(names, lines)}, names

    def test_the_files_in_the_deb(self):
        found, names = self.listing("data.tar.xz")
        icons = {"./usr/share/icons/hicolor/scalable/apps/%s.svg" % ID}
        for size in (16, 24, 32, 48, 64, 128, 256, 512):
            icons.add("./usr/share/icons/hicolor/%dx%d/apps/%s.png" % (size, size, ID))
        files = icons | {
            "./usr/share/applications/%s.desktop" % ID,
            "./usr/share/doc/allmediadownloader/copyright",
            "./usr/lib/mozilla/native-messaging-hosts/app.allmedia.host.json",
        }
        shown = extension.files()
        files |= {"./%s/browser-extension/%s" % (LIB, name) for name in shown}
        runs = {"./%s/%s" % (LIB, name) for name in programs.PROGRAMS}
        links = {"./usr/bin/allmedia"}
        self.assertEqual({n for n in names if not n.endswith("/")}, files | runs | links)
        for name, mode in found.items():
            wanted = (
                "drwxr-xr-x" if name.endswith("/")
                else "lrwxrwxrwx" if name in links
                else "-rwxr-xr-x" if name in runs
                else "-rw-r--r--"
            )  # fmt: skip
            self.assertEqual(mode, wanted, name)
            # dpkg wants to see a folder before what is in it.
            above = os.path.dirname(name.rstrip("/"))
            if above:
                self.assertLess(names.index(above + "/"), names.index(name))
        place = os.path.join(unpacked(self.deb), "data")
        self.assertEqual(
            os.readlink(os.path.join(place, "usr/bin/allmedia")),
            "../lib/allmediadownloader/allmedia",
        )
        for name, data in shown.items():
            with open(os.path.join(place, LIB, "browser-extension", name), "rb") as file:
                self.assertEqual(file.read(), data, name)
        for name in programs.PROGRAMS:
            with open(os.path.join(place, LIB, name), "rb") as file:
                made = file.read()
            with open(os.path.join(TESTS, "programs-" + ARCH, name), "rb") as file:
                self.assertEqual(made, file.read())

    def test_the_control_part(self):
        found, names = self.listing("control.tar.xz")
        self.assertEqual(names, ["./", "./control", "./md5sums"])
        self.assertEqual(found["./control"], "-rw-r--r--")
        place = unpacked(self.deb)
        control = fields(read(place, "control/control"))
        text = control.pop("Description")
        self.assertRegex(text.splitlines()[0], r"^[a-z].{10,79}$")
        for line in text.splitlines()[1:]:
            self.assertRegex(line, r"^ (\.|\S.{0,78})$")
        size = 0
        sums = {}
        for path, folders, files in os.walk(os.path.join(place, "data")):
            size += 1  # the folder
            for name in files:
                full = os.path.join(path, name)
                if os.path.islink(full):
                    size += 1
                    continue
                size += -(-os.path.getsize(full) // 1024)
                with open(full, "rb") as file:
                    key = os.path.relpath(full, os.path.join(place, "data"))
                    sums[key] = hashlib.md5(file.read()).hexdigest()
        self.assertEqual(
            control,
            {
                "Package": "allmediadownloader",
                "Version": VERSION.replace("-", "~"),
                "Architecture": DEBIAN[ARCH],
                "Maintainer": "1MrNewton <1mrnewton@users.noreply.github.com>",
                "Installed-Size": str(size),
                "Depends": "ca-certificates, libc6 (>= 2.34), libgcc-s1, libvulkan1,"
                " libwayland-client0, libxcb1, libxkbcommon-x11-0, libxkbcommon0",
                "Recommends": "mesa-vulkan-drivers | vulkan-icd, xdg-desktop-portal,"
                " xdg-utils",
                "Suggests": "ffmpeg",
                "Section": "net",
                "Priority": "optional",
                "Homepage": "https://github.com/1mrnewton/allmediadownloader",
            },
        )
        lines = read(place, "control/md5sums").splitlines()
        self.assertEqual(dict(reversed(line.split("  ")) for line in lines), sums)

    def test_the_licences_are_in_both(self):
        path = "usr/share/doc/allmediadownloader/copyright"
        text = read(unpacked(self.deb), "data", path)
        self.assertTrue(text.startswith("All Media Downloader %s\n" % VERSION))
        # Only a Linux program has it.
        self.assertIn("\nwayland-client ", text)
        self.assertIn(" The FreeType Project LICENSE\n", text)
        self.assertEqual(text, read(self.appdir, path))

    def test_the_native_host_wrote_the_manifest_for_firefox(self):
        found = json.loads(
            read(
                unpacked(self.deb),
                "data/usr/lib/mozilla/native-messaging-hosts/app.allmedia.host.json",
            )
        )
        (add_on,) = found["allowed_extensions"]
        said = output(
            "cargo", "run", "--quiet", "--locked", "-p", "allmedia-native-host", "--",
            "manifest", "--browser", "firefox", "--id", add_on,
            "--host-path", "/%s/allmedia-native-host" % LIB,
            cwd=ROOT,
        )  # fmt: skip
        self.assertEqual(found, json.loads(said))
        extension = os.path.join(ROOT, "extensions/browser/manifest.firefox.json")
        if os.path.exists(extension):
            own = json.loads(read(extension))["browser_specific_settings"]["gecko"]["id"]
            self.assertEqual(add_on, own)

    def test_the_folder_has_what_appimagetool_asks_for(self):
        # From its source, December 2026:
        # https://github.com/AppImage/appimagetool/blob/main/src/appimagetool.c
        top = os.listdir(self.appdir)
        desktop = [name for name in top if name.endswith(".desktop")]
        self.assertEqual(desktop, [ID + ".desktop"])
        entry = desktop_entry(read(self.appdir, desktop[0]))
        for key in ("Name", "Icon", "Exec", "Comment", "Type", "Categories"):
            self.assertIn(key, entry)
        self.assertEqual(png_size(self.appdir, entry["Icon"] + ".png"), (256, 256))
        self.assertEqual(png_size(self.appdir, ".DirIcon"), (256, 256))
        self.assertEqual(os.stat(os.path.join(self.appdir, "AppRun")).st_mode & 0o777, 0o755)
        self.assertEqual(modes(self.appdir), {})
        # What the program is, for where it goes by the files.
        with open(os.path.join(self.appdir, LIB, "allmedia"), "rb") as file:
            machine = struct.unpack("<H", file.read()[18:20])
        self.assertEqual(machine, (stand_in.MACHINES[ARCH],))

    def test_the_folder_has_the_files_of_the_deb(self):
        def inside(place):
            return {
                os.path.relpath(os.path.join(path, name), place)
                for path, _, files in os.walk(place)
                for name in files
            }

        installed = inside(os.path.join(unpacked(self.deb), "data"))
        self.assertEqual(
            inside(self.appdir)
            - {"AppRun", ".DirIcon", ID + ".png", ID + ".desktop"},
            # A browser never looks for a manifest in there.
            installed - {"usr/lib/mozilla/native-messaging-hosts/app.allmedia.host.json"},
        )

    def test_it_says_what_is_missing_for_the_appimage(self):
        self.assertEqual(
            self.said.splitlines()[-1],
            "package: the AppImage needs appimagetool: get it from"
            " https://github.com/AppImage/appimagetool/releases and set APPIMAGETOOL"
            " to its path",
        )

    def test_the_icons_have_the_size_of_their_folder(self):
        hicolor = os.path.join(self.appdir, "usr/share/icons/hicolor")
        for size in (16, 24, 32, 48, 64, 128, 256, 512):
            path = "%dx%d/apps/%s.png" % (size, size, ID)
            self.assertEqual(png_size(hicolor, path), (size, size))

    def test_the_desktop_file(self):
        path = "usr/share/applications/%s.desktop" % ID
        entry = desktop_entry(read(unpacked(self.deb), "data", path))
        for key, value in entry.items():
            self.assertIn(key, KEYS)
            if KEYS[key] == "boolean":
                self.assertIn(value, ("true", "false"))
            if KEYS[key] == "list":
                self.assertRegex(value, r"^([^;]+;)+$")
        self.assertEqual(entry["Type"], "Application")
        self.assertEqual(entry["Name"], "All Media Downloader")
        self.assertEqual(entry["Exec"], "allmedia %U")
        self.assertEqual(entry["Icon"], ID)
        self.assertEqual(entry["StartupWMClass"], ID)
        # https://specifications.freedesktop.org/menu/latest/: the first is a
        # main category, and the others belong to it.
        self.assertEqual(entry["Categories"], "Network;FileTransfer;P2P;")
        self.assertEqual(
            entry["MimeType"],
            "x-scheme-handler/magnet;application/x-bittorrent;x-scheme-handler/allmedia;",
        )

    def test_nothing_makes_it_the_one_that_opens_them(self):
        # Only a list for all users or a script could do that, and there is
        # neither: test_the_control_part has all that dpkg would run.
        for path, _, files in os.walk(os.path.join(unpacked(self.deb), "data")):
            for name in files:
                self.assertNotRegex(name, r"mimeapps\.list|defaults\.list")

    def test_the_app_and_the_native_host_look_for_these_names(self):
        for path, name in (
            ("apps/allmedia-desktop/src/browsers/host.rs", "allmedia-native-host"),
            ("apps/allmedia-native-host/src/app.rs", "allmedia"),
        ):
            self.assertIn('\n    "%s"\n' % name, read(ROOT, path))
            self.assertIn(name, programs.PROGRAMS)


def desktop_entry(text):
    first, *lines = text.splitlines()
    assert first == "[Desktop Entry]", first
    pairs = [line.split("=", 1) for line in lines]
    assert len(dict(pairs)) == len(pairs), "a key is there twice"
    return dict(pairs)


def png_size(*path):
    with open(os.path.join(*path), "rb") as file:
        start = file.read(24)
    assert start[:8] == b"\x89PNG\r\n\x1a\n", path
    return struct.unpack(">II", start[16:])


class Runs(unittest.TestCase):
    """Other ways to run it. The licences are not the real ones."""

    @classmethod
    def setUpClass(cls):
        os.makedirs(TESTS, exist_ok=True)
        for arch in stand_in.MACHINES:
            stand_in.write(folder("programs-" + arch), arch)

    def stops(self, why, **how):
        said, worked = package(**how)
        self.assertFalse(worked, said)
        self.assertEqual(said.splitlines()[-1], "package: " + why)

    def with_program(self, name="allmedia", data=b"", **how):
        """Stand-ins of which one is another file."""
        place = folder("other")
        stand_in.write(place, ARCH)
        with open(os.path.join(place, name), "wb") as file:
            file.write(data)
        return {"given": place, **how}

    def test_two_runs_give_the_same_deb(self):
        made = []
        for umask in (0o022, 0o077):
            before = os.umask(umask)
            try:
                place = folder("programs-again")
                stand_in.write(place, ARCH)
                package(given=place)
            finally:
                os.umask(before)
            with open(deb(), "rb") as file:
                made.append(file.read())
        self.assertEqual(*made)

    def test_the_date_is_that_of_the_commit(self):
        own = int(output("git", "log", "-1", "--format=%ct", cwd=ROOT))
        for env, date in (({}, own), ({"SOURCE_DATE_EPOCH": "1700000000"}, 1700000000)):
            package(**env)
            found = os.stat(os.path.join(unpacked(deb()), "data/usr/bin")).st_mtime
            self.assertEqual(found, date)
        self.stops(
            "this is no Git checkout to take a date from: set SOURCE_DATE_EPOCH",
            fakes={**QUICK, "git": "exit 128"},
        )

    def test_a_package_for_the_other_processor(self):
        rustc = "mkdir -p '%s'; echo '%s'" % ((os.path.join(TESTS, "libdir"),) * 2)
        package(arch=OTHER, fakes={**QUICK, "rustc": rustc})
        place = unpacked(deb(arch=OTHER))
        control = fields(read(place, "control/control"))
        self.assertEqual(control["Architecture"], DEBIAN[OTHER])
        self.assertIn(
            "--target %s-unknown-linux-gnu" % OTHER,
            read(place, "data/usr/share/doc/allmediadownloader/copyright"),
        )

    def test_a_version_before_a_release_sorts_before_it(self):
        cargo = 'case $1 in pkgid) echo "path+file:///a#1.0.0-beta.2" ;; esac'
        package(fakes={**QUICK, "cargo": cargo}, MAINTAINER="Ama <ama@example.org>")
        control = fields(read(unpacked(deb("1.0.0-beta.2")), "control/control"))
        self.assertEqual(control["Version"], "1.0.0~beta.2")
        self.assertEqual(control["Maintainer"], "Ama <ama@example.org>")

    def test_links_and_files_are_those_asked_for(self):
        path = "usr/share/applications/%s.desktop" % ID
        magnet, torrent, own = (
            "x-scheme-handler/magnet;",
            "application/x-bittorrent;",
            "x-scheme-handler/allmedia;",
        )
        for more, types in (
            ({}, magnet + torrent + own),
            ({"OPENS": "allmedia torrent"}, own + torrent),
            ({"OPENS": ""}, None),
        ):
            with self.subTest(**more):
                package(**more)
                text = read(unpacked(deb()), "data", path)
                self.assertEqual(desktop_entry(text).get("MimeType"), types)
                self.assertEqual(text, read(image("AppDir"), path))
                self.assertEqual(text, read(image("AppDir"), ID + ".desktop"))
        self.stops(
            "unknown word 'mp3' in OPENS: magnet, torrent or allmedia", OPENS="magnet mp3"
        )

    def test_the_appimage(self):
        tool = os.path.join(folder("a tool"), "appimagetool.AppImage")
        script(
            tool,
            '[ "$1 $ARCH $#" = "--no-appstream %s 3" ] || exit 9\n'
            '[ -n "$SOURCE_DATE_EPOCH" ] || exit 9\n'
            '(cd "$2" && \'%s\' . ! -type d) >"$3"\n' % (ARCH, shutil.which("find")),
        )
        # What the libraries may be like where they come from.
        given = folder("programs-closed")
        stand_in.write(given, ARCH)
        for name in os.listdir(os.path.join(given, "lib")):
            os.chmod(os.path.join(given, "lib", name), 0o600)
        # Also by a path that is not a whole one.
        for name in (tool, os.path.relpath(tool, TESTS)):
            said, worked = package(given=given, APPIMAGETOOL=name)
            self.assertTrue(worked, said)
            self.assertEqual(modes(image("AppDir")), {})
        inside = read(image("AppImage"))
        for library in ("libxkbcommon.so.0", "libxkbcommon-x11.so.0", "libxcb-xkb.so.1"):
            self.assertIn("./%s/lib/%s\n" % (LIB, library), inside)
            doc = "./usr/share/doc/allmediadownloader/%s.copyright\n" % library
            self.assertIn(doc, inside)
        self.assertNotIn("libxcb.so.1", inside)

    def test_an_appimagetool_that_does_not_work(self):
        tool = os.path.join(folder("a tool"), "appimagetool")
        script(tool, 'echo half >"$3"; exit 1')
        self.stops("appimagetool could not make the AppImage", APPIMAGETOOL=tool)
        # What it could make is kept, and what is no AppImage is not.
        self.assertTrue(os.path.exists(deb()))
        self.assertFalse(os.path.exists(image("AppImage")))
        os.chmod(tool, 0o644)
        for path in (tool, "/nowhere/appimagetool"):
            self.stops(
                "APPIMAGETOOL is %s, and that is no program" % path, APPIMAGETOOL=path
            )

    def test_an_appimage_without_its_libraries_is_not_made(self):
        tool = os.path.join(folder("a tool"), "appimagetool")
        script(tool, "exit 0")
        given = folder("bare")
        stand_in.write(given, ARCH)
        shutil.rmtree(os.path.join(given, "lib"))
        said, worked = package(given=given, APPIMAGETOOL=tool)
        self.assertFalse(worked)
        self.assertEqual(
            said.splitlines()[-1], "package: the AppImage was not made", said
        )
        self.assertIn(
            "package: the AppImage has to bring libxkbcommon.so.0, libxkbcommon-x11.so.0:"
            " put them into %s/lib, as packaging/README.md says\n" % given,
            said,
        )
        self.assertTrue(os.path.exists(deb()))

    def test_it_stops_where_it_can_not_work(self):
        given = os.path.join(TESTS, "programs-" + ARCH)
        two = "two words, please: the folder with the programs, and x86_64 or aarch64"
        self.stops(two, args=[given])
        self.stops("there is no folder /nowhere", args=["/nowhere", ARCH])
        self.stops("unknown processor 'arm64': x86_64 or aarch64", args=[given, "arm64"])
        self.stops("cargo can't read the workspace", fakes={**QUICK, "cargo": "exit 1"})
        self.stops(
            "Rust's standard library for {0} is missing: rustup target add {0}".format(
                ARCH + "-unknown-linux-gnu"
            ),
            fakes={**QUICK, "rustc": "echo /nowhere"},
        )
        said, worked = package(
            fakes={"python3": 'case $1 in *licences.py) echo "licences: no"; exit 1 ;;'
                   ' *) exec "$real" "$@" ;; esac'}
        )  # fmt: skip
        self.assertFalse(worked, said)

    def test_a_program_that_can_not_be_in_a_package(self):
        self.stops(
            "allmedia is no 64 bit program for Linux",
            **self.with_program(data=b"\xcf\xfa\xed\xfe a program for a Mac"),
        )
        self.stops(
            "allmedia is built for %s, not %s" % (ARCH, OTHER),
            args=[os.path.join(TESTS, "programs-" + ARCH), OTHER],
            fakes={**QUICK, "rustc": "echo /"},
        )
        whole = stand_in.elf(ARCH, ["libc.so.6"])
        for length in (20, 100, 200, len(whole) - 60):
            self.stops(
                "allmedia is cut off or broken", **self.with_program(data=whole[:length])
            )
        self.stops(
            "allmedia-native-host needs libssl.so.3: find the package that has it, and"
            " add both to PACKAGES in programs.py",
            **self.with_program(
                "allmedia-native-host", stand_in.elf(ARCH, ["libssl.so.3"])
            ),
        )
        source = os.path.expanduser("~/code/a.rs").encode()
        self.stops(
            "allmedia has a path of this machine in it: %s" % source.decode(),
            **self.with_program(
                data=stand_in.elf(ARCH, ["libc.so.6"], more=b"at " + source + b"\0")
            ),
        )
        empty = folder("other")
        self.stops("there is no allmedia in %s" % empty, given=empty)


class Needs(unittest.TestCase):
    def setUp(self):
        self.folder = folder("needs")
        stand_in.write(self.folder, "x86_64")

    def write(self, name, *elf, **more):
        with open(os.path.join(self.folder, name), "wb") as file:
            file.write(stand_in.elf("x86_64", *elf, **more))

    def refused(self, why):
        with self.assertRaises(programs.Problem) as raised:
            programs.bring(self.folder, "x86_64")
        self.assertIn(why, str(raised.exception))

    def test_the_oldest_glibc_is_the_highest_that_is_named(self):
        for versions, oldest in (
            (("2.2.5", "2.9", "2.35", "2.4"), "libc6 (>= 2.35)"),
            (("2.3.4",), "libc6 (>= 2.34)"),  # the other program says so
        ):
            self.write("allmedia", ["libc.so.6"], glibc=versions)
            self.assertIn(oldest, programs.depends(self.folder, "x86_64").split(", "))
        self.write("allmedia", ["libc.so.6"], glibc=())
        self.write("allmedia-native-host", ["libc.so.6"], glibc=())
        self.assertIn("libc6", programs.depends(self.folder, "x86_64").split(", "))

    def test_the_libraries_of_a_library_come_too(self):
        self.assertEqual(
            programs.bring(self.folder, "x86_64").split(),
            ["libxkbcommon.so.0", "libxkbcommon-x11.so.0", "libxcb-xkb.so.1"],
        )
        os.remove(os.path.join(self.folder, "lib/libxcb-xkb.so.1"))
        self.refused("has to bring libxcb-xkb.so.1: ")

    def test_a_program_that_looks_elsewhere_for_them(self):
        why = "allmedia does not look for its libraries in $ORIGIN/lib"
        for rpath in (None, "/opt/lib", "$ORIGIN/library"):
            self.write("allmedia", stand_in.LINKED, rpath)
            self.refused(why)
        self.write("allmedia", stand_in.LINKED, "/opt/lib:$ORIGIN/lib")
        programs.bring(self.folder, "x86_64")
        # With nothing to bring there is nothing to look for.
        self.write("allmedia", ["libc.so.6", "libxcb.so.1"])
        self.assertEqual(programs.bring(self.folder, "x86_64"), "")

    def test_a_library_comes_with_its_licence_and_for_the_right_processor(self):
        os.remove(os.path.join(self.folder, "lib/libxkbcommon.so.0.copyright"))
        self.refused("there is no libxkbcommon.so.0.copyright beside it")
        with open(os.path.join(self.folder, "lib/libxkbcommon.so.0"), "wb") as file:
            file.write(stand_in.elf("aarch64", ["libc.so.6"]))
        self.refused("libxkbcommon.so.0 is built for aarch64, not x86_64")


class Start(unittest.TestCase):
    """AppRun, with programs that say how they were called."""

    def setUp(self):
        self.appdir = folder("an AppDir")
        shutil.copy(os.path.join(HERE, "AppRun"), self.appdir)
        os.makedirs(os.path.join(self.appdir, LIB))
        for name in programs.PROGRAMS:
            script(
                os.path.join(self.appdir, LIB, name),
                "printf '%%s\\n' %s \"${ALLMEDIA_APP-}\" \"$@\"" % name,
            )

    def start(self, *args, **env):
        clean = {k: v for k, v in os.environ.items() if k not in ("ARGV0", "APPIMAGE")}
        said = output(
            os.path.join(self.appdir, "AppRun"), *args, env={**clean, **env}, cwd="/",
            encoding="utf-8",
        )  # fmt: skip
        return said.splitlines()

    def test_it_is_the_app(self):
        link = "https://example.org/a b?c=$d"
        for env in (
            {},
            {"ARGV0": "./All.AppImage", "APPIMAGE": "/home/a/All.AppImage"},
            {"ARGV0": "/opt/allmedia-native-host/All.AppImage", "APPIMAGE": "/opt/a"},
        ):
            self.assertEqual(self.start(link, "", **env), ["allmedia", "", link, ""])

    def test_a_link_to_it_is_the_native_host(self):
        image = "/home/a b/All.AppImage"
        for name in ("allmedia-native-host", "/home/a b/bin/allmedia-native-host"):
            self.assertEqual(
                self.start("chrome-extension://abc/", ARGV0=name, APPIMAGE=image),
                ["allmedia-native-host", image, "chrome-extension://abc/"],
            )


class Id(unittest.TestCase):
    def test_the_id_is_a_name_for_d_bus_and_that_of_the_other_systems(self):
        ids = dict(re.findall(r'const (\w+_ID): &str = "(.*)";', read(MAIN)))
        self.assertEqual(ids["LINUX_ID"], ID)
        self.assertEqual(ids["APP_ID"], "io.github.1mrnewton.allmediadownloader")
        self.assertEqual(ID.replace("_", ""), ids["APP_ID"])
        # https://dbus.freedesktop.org/doc/dbus-specification.html, and stricter,
        # as the specification of the .desktop file has it.
        self.assertRegex(ID, r"^[A-Za-z_][A-Za-z0-9_]*(\.[A-Za-z_][A-Za-z0-9_]*)+$")
        self.assertLessEqual(len(ID), 255)


if __name__ == "__main__":
    try:
        unittest.main()
    finally:
        shutil.rmtree(TESTS, ignore_errors=True)
