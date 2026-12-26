#!/usr/bin/env python3
"""Writes stand-ins for the Linux programs, to try package.sh without Linux:

    packaging/linux/stand_in.py <x86_64 | aarch64> <folder>

They are files that say of themselves what the real ones do: for which
processor they are, which libraries they need and in which version. There is no
code in them. The libraries that an AppImage brings are in the folder `lib`.
"""

import os
import struct
import sys

MACHINES = {"x86_64": 62, "aarch64": 183}
LINKED = ["libxcb.so.1", "libxkbcommon.so.0", "libxkbcommon-x11.so.0"]
RUST = ["libgcc_s.so.1", "libm.so.6", "libc.so.6"]
# What the linker writes the address of a part in memory as, so that a reader
# that takes it for a place in the file is found out.
BASE = 0x400000


def elf(arch, needed, rpath=None, glibc=("2.2.5", "2.34"), more=b""):
    """An ELF file for 64 bit with one loaded part, which is all of it."""
    strings = b"\0"

    def string(text):
        nonlocal strings
        at = len(strings)
        strings += text.encode() + b"\0"
        return at

    dynamic = [(1, string(name)) for name in needed]  # DT_NEEDED
    if rpath:
        dynamic.append((15, string(rpath)))  # DT_RPATH
    # One library with its versions: a header, then one entry for each.
    versions = b""
    if glibc:
        versions = struct.pack("<HHIII", 1, len(glibc), string("libc.so.6"), 16, 0)
        for left, number in zip(reversed(range(len(glibc))), glibc):
            name = string("GLIBC_" + number)
            versions += struct.pack("<IHHII", 0, 0, 2, name, 16 if left else 0)
    at_strings = 64 + 2 * 56
    at_versions = at_strings + len(strings)
    at_dynamic = at_versions + len(versions)
    dynamic += [(5, BASE + at_strings), (10, len(strings))]  # DT_STRTAB, DT_STRSZ
    if glibc:
        dynamic += [(0x6FFFFFFE, BASE + at_versions), (0x6FFFFFFF, 1)]  # DT_VERNEED
    table = b"".join(struct.pack("<qQ", *entry) for entry in [*dynamic, (0, 0)])
    size = at_dynamic + len(table) + len(more)

    def part(kind, at, length):
        return struct.pack("<IIQQQQQQ", kind, 4, at, BASE + at, 0, length, length, 8)

    header = b"\x7fELF\x02\x01\x01" + bytes(9)
    header += struct.pack("<HHIQQQ", 3, MACHINES[arch], 1, 0, 64, 0)
    header += struct.pack("<IHHHHHH", 0, 64, 56, 2, 64, 0, 0)
    parts = part(1, 0, size) + part(2, at_dynamic, len(table))
    return header + parts + strings + versions + table + more


def write(folder, arch):
    lib = os.path.join(folder, "lib")
    os.makedirs(lib, exist_ok=True)
    files = {
        "allmedia": elf(arch, LINKED + RUST, "$ORIGIN/lib"),
        "allmedia-native-host": elf(arch, RUST),
        "lib/libxkbcommon.so.0": elf(arch, ["libc.so.6"]),
        "lib/libxkbcommon-x11.so.0": elf(
            arch, ["libxkbcommon.so.0", "libxcb.so.1", "libxcb-xkb.so.1", "libc.so.6"]
        ),
        "lib/libxcb-xkb.so.1": elf(arch, ["libxcb.so.1", "libc.so.6"]),
    }
    for name, data in files.items():
        with open(os.path.join(folder, name), "wb") as file:
            file.write(data)
        if name.startswith("lib/"):
            with open(os.path.join(folder, name + ".copyright"), "w") as file:
                file.write("The licence of %s\n" % name[4:])


def main():
    if len(sys.argv) != 3 or sys.argv[1] not in MACHINES:
        sys.exit(__doc__)
    write(sys.argv[2], sys.argv[1])


if __name__ == "__main__":
    main()
