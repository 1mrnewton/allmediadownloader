#!/usr/bin/env python3
"""Draws the icon for Windows, one PNG for each size, and puts them into
AllMedia.ico. Only needed when the drawing changes: the results are in Git.

    python3 packaging/windows/icon/make.py

The drawing is the mark of DESIGN 6.5 on a full square: 62 % of the width, and
corners of 8 at 256 px. Every edge of the mark falls on a whole pixel, which
no single drawing does at all of these sizes, so each has numbers of its own.
Needs Python 3.9, nothing else.
"""

import os
import struct
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))

GROUND, TRACK, RANGE, HEAD = "#1C1B19", "#3A3835", "#35C2D6", "#EDEAE4"

# For each size of the icon: how thick the bar is, how tall the heads are, and
# the widths of the first range, the first head, the free track, the second
# range, the second head and the track behind it. 16, 24, 32, 48 and 256 are
# those that Windows asks for, 20, 40 and 64 the ones for screens at 125 % and
# more.
MARKS = {
    16: (2, 6, (4, 1, 1, 2, 1, 1)),
    20: (2, 8, (4, 2, 1, 2, 2, 1)),
    24: (2, 8, (5, 2, 2, 2, 2, 1)),
    32: (2, 12, (8, 2, 2, 4, 2, 2)),
    40: (4, 16, (9, 3, 3, 4, 3, 2)),
    48: (4, 18, (11, 4, 4, 5, 4, 2)),
    64: (4, 24, (15, 5, 5, 7, 5, 3)),
    256: (20, 100, (60, 20, 20, 30, 20, 10)),
}


def colour(name):
    return tuple(bytes.fromhex(name[1:]))


def covered(x, y, size):
    """How much of a pixel the ground has, from 0 to 1: all of it but for the
    corners."""
    radius = size / 32

    def beyond(at):
        """How far a point is past the middle of the corner it is in."""
        return max(0.0, radius - min(at, size - at))

    if any(max(beyond(at), beyond(at + 1)) == 0 for at in (x, y)):
        return 1.0
    points = [(i + 0.5) / 16 for i in range(16)]
    inside = [
        beyond(x + i) ** 2 + beyond(y + j) ** 2 <= radius**2
        for i in points
        for j in points
    ]
    return sum(inside) / len(inside)


def draw(size):
    """The rows of the icon, each a list of (red, green, blue, alpha)."""
    bar, head, widths = MARKS[size]
    rows = [
        [(*colour(GROUND), round(255 * covered(x, y, size))) for x in range(size)]
        for y in range(size)
    ]
    x = (size - sum(widths)) // 2
    for width, name in zip(widths, (RANGE, HEAD, TRACK, RANGE, HEAD, TRACK)):
        height = head if name == HEAD else bar
        for y in range((size - height) // 2, (size + height) // 2):
            rows[y][x : x + width] = [(*colour(name), 255)] * width
        x += width
    return rows


def png(rows):
    def chunk(kind, data):
        end = zlib.crc32(kind + data)
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", end)

    # 8 bits for each of red, green, blue and alpha. The 0 before each row says
    # that it is written as it is.
    head = struct.pack(">IIBBBBB", len(rows[0]), len(rows), 8, 6, 0, 0, 0)
    data = b"".join(b"\0" + bytes(sum(row, ())) for row in rows)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", head)
        + chunk(b"IDAT", zlib.compress(data, 9))
        + chunk(b"IEND", b"")
    )


def ico(pictures):
    """An icon file of (size, PNG) pairs: a header, a list that says where
    each picture is, and the pictures."""
    listed, offset = b"", 6 + 16 * len(pictures)
    for size, picture in pictures:
        # A byte is too small for 256, which is written as 0.
        side = size % 256
        listed += struct.pack(
            "<BBBBHHII", side, side, 0, 0, 1, 32, len(picture), offset
        )
        offset += len(picture)
    head = struct.pack("<HHH", 0, 1, len(pictures))
    return head + listed + b"".join(picture for _, picture in pictures)


def main():
    os.makedirs(os.path.join(HERE, "png"), exist_ok=True)
    pictures = []
    for size in sorted(MARKS):
        path = os.path.join(HERE, "png", "%d.png" % size)
        with open(path, "wb") as file:
            file.write(png(draw(size)))
        with open(path, "rb") as file:
            pictures.append((size, file.read()))
    with open(os.path.join(HERE, "AllMedia.ico"), "wb") as file:
        file.write(ico(pictures))


if __name__ == "__main__":
    main()
