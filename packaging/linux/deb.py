#!/usr/bin/env python3
"""Puts a folder into a Debian package:

    SOURCE_DATE_EPOCH=<seconds> packaging/linux/deb.py <folder> <control> <result>

The folder is what lands in `/`, and `control` the text of the control file, in
which @SIZE@ stands for the size on disk. deb(5) has the format:
https://man7.org/linux/man-pages/man5/deb.5.html

Everything belongs to root, is dated SOURCE_DATE_EPOCH and lies in the order of
its name, so that the same folder gives the same bytes.
Needs Python 3.9 with lzma, nothing else.
"""

import hashlib
import io
import os
import stat
import sys
import tarfile


def entry(name, kind, mode, data=b""):
    """A file for `tar`. For a link `data` is where it goes."""
    info = tarfile.TarInfo(name)
    info.type, info.mode = kind, mode
    info.uname = info.gname = "root"
    if kind == tarfile.SYMTYPE:
        info.linkname, data = data, b""
    info.size = len(data)
    return info, data


def entries(folder, name="."):
    """What is in `folder`, itself first, each folder before what is in it."""
    path = os.path.join(folder, name)
    mode = os.lstat(path).st_mode
    if stat.S_ISLNK(mode):
        yield entry(name, tarfile.SYMTYPE, 0o777, os.readlink(path))
    elif stat.S_ISDIR(mode):
        yield entry(name, tarfile.DIRTYPE, 0o755)
        for inside in sorted(os.listdir(path)):
            yield from entries(folder, name + "/" + inside)
    elif stat.S_ISREG(mode):
        with open(path, "rb") as file:
            # The rest of its mode is only what the umask was.
            mode = 0o755 if mode & stat.S_IXUSR else 0o644
            yield entry(name, tarfile.REGTYPE, mode, file.read())
    else:
        sys.exit("deb: %s is no file, folder or link" % path)


def tar(files, date):
    result = io.BytesIO()
    # GNU, because dpkg does not know the headers that Python would write for
    # a long name by default.
    with tarfile.open(
        fileobj=result, mode="w:xz", preset=9, format=tarfile.GNU_FORMAT
    ) as archive:
        for info, data in files:
            info.mtime = date
            archive.addfile(info, io.BytesIO(data))
    return result.getvalue()


def ar(members, date):
    result = b"!<arch>\n"
    for name, data in members:
        result += b"%-16s%-12d%-6d%-6d%-8s%-10d`\n" % (
            name.encode(), date, 0, 0, b"100644", len(data),
        )  # fmt: skip
        result += data + b"\n" * (len(data) % 2)
    return result


def package(folder, control, date):
    files = list(entries(folder))
    # In KiB, each file rounded up and 1 for everything else, as section 5.6.20
    # of the Debian Policy has it.
    size = sum((info.size + 1023) // 1024 if info.isreg() else 1 for info, _ in files)
    sums = "".join(
        "%s  %s\n" % (hashlib.md5(data).hexdigest(), info.name[2:])
        for info, data in files
        if info.isreg()
    )
    control = control.replace("@SIZE@", str(size))
    about = [
        entry(".", tarfile.DIRTYPE, 0o755),
        entry("./control", tarfile.REGTYPE, 0o644, control.encode()),
        entry("./md5sums", tarfile.REGTYPE, 0o644, sums.encode()),
    ]
    members = [
        ("debian-binary", b"2.0\n"),
        ("control.tar.xz", tar(about, date)),
        ("data.tar.xz", tar(files, date)),
    ]
    return ar(members, date)


def main():
    if len(sys.argv) != 4:
        sys.exit(__doc__)
    folder, control, result = sys.argv[1:]
    with open(control, encoding="utf-8") as file:
        made = package(folder, file.read(), int(os.environ["SOURCE_DATE_EPOCH"]))
    with open(result, "wb") as file:
        file.write(made)


if __name__ == "__main__":
    main()
