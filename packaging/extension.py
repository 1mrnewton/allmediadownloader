#!/usr/bin/env python3
"""Puts the browser extension into a folder, as the packages bring it:

    python3 packaging/extension.py <folder>

`chromium` in there is for Chrome, Edge and Chromium, and `firefox` for
Firefox, which wants other keys in the manifest. The app shows the user one of
them in "Set up...", and `apps/allmedia-desktop/src/browsers/folder.rs` says
where it looks for them.
Needs Python 3.9, nothing else.
"""

import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
SOURCE = os.path.join(os.path.dirname(HERE), "extensions", "browser")

# What the extension consists of, beside its manifest. The same list is in
# extensions/browser/tools/firefox.js, and test_extension.py compares them.
PARTS = [
    "background.js",
    "content.js",
    "content",
    "icons",
    "lib",
    "popup.css",
    "popup.html",
    "popup.js",
    "theme.css",
]


def read(name):
    with open(os.path.join(SOURCE, *name.split("/")), "rb") as file:
        return file.read()


def inside(part):
    """The files of a part, which is one itself or a folder of them."""
    path = os.path.join(SOURCE, *part.split("/"))
    if not os.path.isdir(path):
        return [part]
    names = sorted(name for name in os.listdir(path) if not name.startswith("."))
    return [file for name in names for file in inside(part + "/" + name)]


def manifest_for_firefox():
    """manifest.json with manifest.firefox.json laid over it: a key replaces the
    one below it, and `null` removes it."""
    base, over = (
        json.loads(read(name)) for name in ("manifest.json", "manifest.firefox.json")
    )
    both = {key: value for key, value in {**base, **over}.items() if value is not None}
    return (json.dumps(both, indent=2, ensure_ascii=False) + "\n").encode()


def files():
    """What goes into the folder, by the path in it, with "/" on every system."""
    parts = {name: read(name) for part in PARTS for name in inside(part)}
    found = {}
    for kind, manifest in [
        ("chromium", read("manifest.json")),
        ("firefox", manifest_for_firefox()),
    ]:
        found[kind + "/manifest.json"] = manifest
        found.update((kind + "/" + name, data) for name, data in parts.items())
    return found


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    for name, data in files().items():
        path = os.path.join(sys.argv[1], *name.split("/"))
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "wb") as file:
            file.write(data)


if __name__ == "__main__":
    main()
