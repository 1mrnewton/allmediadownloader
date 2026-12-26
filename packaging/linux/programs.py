#!/usr/bin/env python3
"""Reads what the Linux programs need from the system:

    packaging/linux/programs.py depends <x86_64 | aarch64> <folder>
    packaging/linux/programs.py bring <x86_64 | aarch64> <folder>

`depends` prints it as the Depends of a .deb. `bring` prints the libraries that
an AppImage has to have in it, because not every system has them; they are in
the folder `lib` beside the programs. Both stop where a program is not what a
package can hold. It only reads the files, so it works on any system.
Needs Python 3.9, nothing else.
"""

import os
import re
import struct
import sys

PROGRAMS = ("allmedia", "allmedia-native-host")
# The number of a processor in an ELF file, and how it is written for people.
MACHINES = {62: "x86_64", 183: "aarch64"}

# The libraries that a program may be linked to, and the Debian packages they
# are in (packages.debian.org, December 2026).
PACKAGES = {
    # Rust's standard library.
    "ld-linux-x86-64.so.2": "libc6",
    "ld-linux-aarch64.so.1": "libc6",
    "libc.so.6": "libc6",
    "libdl.so.2": "libc6",
    "libm.so.6": "libc6",
    "libpthread.so.0": "libc6",
    "librt.so.1": "libc6",
    "libgcc_s.so.1": "libgcc-s1",
    # gpui with its features `x11` and `wayland`: x11rb links to the first and
    # xkbcommon to the others. ci.yml installs the three for the same reason.
    "libxcb.so.1": "libxcb1",
    "libxkbcommon.so.0": "libxkbcommon0",
    "libxkbcommon-x11.so.0": "libxkbcommon-x11-0",
    # gpui's font-kit, through freetype-sys. That builds its own copy, as C++,
    # and only takes the system's where pkg-config finds 24.3.18 or later.
    "libfreetype.so.6": "libfreetype6",
    "libstdc++.so.6": "libstdc++6",
}

# What a program only looks for once it runs, so that its file does not say so.
OPENED = {
    "allmedia": (
        # gpui on Wayland: wayland-backend, with its feature `dlopen`.
        "libwayland-client0",
        # gpui draws with blade-graphics, which opens libvulkan.so.1 (ash).
        "libvulkan1",
        # reqwest checks a server against the system's certificates
        # (rustls-platform-verifier, rustls-native-certs).
        "ca-certificates",
    ),
    "allmedia-native-host": (),
}

# What an AppImage leaves to the system. All of it is on the list of what every
# desktop has, which the AppImage project keeps:
# https://github.com/AppImageCommunity/pkg2appimage/blob/master/excludelist
EVERYWHERE = set(PACKAGES) - {"libxkbcommon.so.0", "libxkbcommon-x11.so.0"}
# Where a program has to look for the others.
BESIDE = "$ORIGIN/lib"


class Problem(Exception):
    """Something that a package must not be made of."""


class Elf:
    """What a program or a library says about itself. elf(5) has the format:
    https://man7.org/linux/man-pages/man5/elf.5.html"""

    def __init__(self, path):
        self.name = os.path.basename(path)
        with open(path, "rb") as file:
            self.data = file.read()
        # 64 bit, the low byte first. All that we build is like that.
        if self.data[:6] != b"\x7fELF\x02\x01":
            raise Problem("%s is no 64 bit program for Linux" % self.name)
        try:
            self.read()
        except (struct.error, ValueError):
            raise Problem("%s is cut off or broken" % self.name) from None

    def read(self):
        (number,) = struct.unpack_from("<H", self.data, 18)
        self.machine = MACHINES.get(number, "another processor (%d)" % number)
        (at,) = struct.unpack_from("<Q", self.data, 32)
        size, count = struct.unpack_from("<HH", self.data, 54)
        self.loaded, dynamic = [], []
        for part in range(at, at + size * count, size):
            kind, _, offset, address, _, length = struct.unpack_from(
                "<IIQQQQ", self.data, part
            )
            if kind in (1, 2) and offset + length > len(self.data):
                raise ValueError
            if kind == 1:  # PT_LOAD
                self.loaded.append((address, offset, length))
            elif kind == 2:  # PT_DYNAMIC
                dynamic = list(struct.iter_unpack("<qQ", self.data[offset : offset + length]))
        if (0, 0) in dynamic:
            dynamic = dynamic[: dynamic.index((0, 0))]
        first = dict(reversed(dynamic))
        self.strings = self.offset(first[5]) if 5 in first else 0  # DT_STRTAB
        self.needed = [self.string(at) for tag, at in dynamic if tag == 1]
        # DT_RPATH. A newer DT_RUNPATH is not used for what a library needs.
        self.rpath = self.string(first[15]).split(":") if 15 in first else []
        self.versions = self.read_versions(first.get(0x6FFFFFFE), first.get(0x6FFFFFFF, 0))

    def offset(self, address):
        for start, offset, length in self.loaded:
            if start <= address < start + length:
                return address - start + offset
        raise ValueError

    def string(self, at):
        start = self.strings + at
        return self.data[start : self.data.index(b"\0", start)].decode()

    def read_versions(self, address, count):
        """The versions of the libraries' functions that it was linked to."""
        found = set()
        at = self.offset(address) if count else 0
        for _ in range(count):
            _, names, _, name, after = struct.unpack_from("<HHIII", self.data, at)
            here = at + name
            for _ in range(names):
                _, _, _, version, following = struct.unpack_from("<IHHII", self.data, here)
                found.add(self.string(version))
                here += following
            at += after
        return found

    def glibc(self):
        """The oldest glibc that it starts with, as (2, 35)."""
        found = [re.fullmatch(r"GLIBC_(\d+(?:\.\d+)+)", name) for name in self.versions]
        numbers = [tuple(map(int, name[1].split("."))) for name in found if name]
        return max(numbers, default=())


def read(folder, machine, name):
    path = os.path.join(folder, name)
    if not os.path.isfile(path):
        raise Problem("there is no %s in %s" % (name, folder))
    elf = Elf(path)
    if elf.machine != machine:
        raise Problem("%s is built for %s, not %s" % (name, elf.machine, machine))
    return elf


def programs(folder, machine):
    found = [read(folder, machine, name) for name in PROGRAMS]
    home = os.path.expanduser("~").rstrip("/").encode() + b"/"
    for elf in found:
        for library in elf.needed:
            if library not in PACKAGES:
                raise Problem(
                    "%s needs %s: find the package that has it, and add both to"
                    " PACKAGES in programs.py" % (elf.name, library)
                )
        at = elf.data.find(home) if home != b"/" else -1
        if at >= 0:
            path = re.match(rb"[^\0-\x20\x7f-\xff]*", elf.data[at:])[0].decode()
            raise Problem("%s has a path of this machine in it: %s" % (elf.name, path))
    return found


def depends(folder, machine):
    found = programs(folder, machine)
    names = {PACKAGES[library] for elf in found for library in elf.needed}
    names.update(name for elf in found for name in OPENED[elf.name])
    glibc = max(elf.glibc() for elf in found)
    if glibc and "libc6" in names:
        names.remove("libc6")
        names.add("libc6 (>= %s)" % ".".join(map(str, glibc)))
    return ", ".join(sorted(names))


def bring(folder, machine):
    lib = os.path.join(folder, "lib")
    wanted, brought, lacking = [], [], []
    for elf in programs(folder, machine):
        own = [library for library in elf.needed if library not in EVERYWHERE]
        if own and BESIDE not in elf.rpath:
            raise Problem(
                "%s does not look for its libraries in %s: build it with the"
                " flags in packaging/README.md" % (elf.name, BESIDE)
            )
        wanted += own
    for library in wanted:  # which grows while it runs
        if library in brought + lacking:
            continue
        if not os.path.isfile(os.path.join(lib, library)):
            lacking.append(library)
            continue
        brought.append(library)
        needed = read(lib, machine, library).needed
        wanted += [other for other in needed if other not in EVERYWHERE]
        if not os.path.isfile(os.path.join(lib, library + ".copyright")):
            raise Problem("there is no %s.copyright beside it in %s" % (library, lib))
    if lacking:
        raise Problem(
            "the AppImage has to bring %s: put them into %s, as"
            " packaging/README.md says" % (", ".join(lacking), lib)
        )
    return "\n".join(brought)


def main():
    commands = {"depends": depends, "bring": bring}
    if len(sys.argv) != 4 or sys.argv[1] not in commands:
        sys.exit(__doc__)
    command, machine, folder = sys.argv[1:]
    try:
        print(commands[command](folder, machine))
    except Problem as problem:
        sys.exit("package: %s" % problem)


if __name__ == "__main__":
    main()
