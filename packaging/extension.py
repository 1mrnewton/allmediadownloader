#!/usr/bin/env python3
"""Puts the browser extension into a folder, as the packages bring it, or into
two archives, as the browsers' makers take it to sign it:

    python3 packaging/extension.py <folder>
    python3 packaging/extension.py --zip <folder>

`chromium` in there is for Chrome, Edge and Chromium, and `firefox` for
Firefox, which wants other keys in the manifest. The app shows the user one of
them in "Set up...", and `apps/allmedia-desktop/src/browsers/folder.rs` says
where it looks for them.

With `--zip` the same two are `allmedia-chromium-VERSION.zip` and
`allmedia-firefox-VERSION.zip`. The same files give the same bytes, whenever
and wherever it runs. Nothing is signed and nothing is uploaded here; the
README of the extension says who does that.
Needs Python 3.9, nothing else.
"""

import io
import json
import os
import re
import sys
import zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
SOURCE = os.path.join(os.path.dirname(HERE), "extensions", "browser")
WORKSPACE = os.path.join(os.path.dirname(HERE), "Cargo.toml")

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


def version():
    """The version in the manifest, which has to be that of the app."""
    own = json.loads(read("manifest.json"))["version"]
    with open(WORKSPACE, encoding="utf-8") as file:
        table = re.search(r"(?ms)^\[workspace\.package\]$(.*?)(?=^\[|\Z)", file.read())
    line = table and re.search(r'(?m)^version = "([^"]+)"', table[1])
    if not line:
        sys.exit("Cargo.toml names no version of the workspace")
    if own != line[1]:
        sys.exit(
            "extensions/browser/manifest.json has version %s and Cargo.toml %s"
            % (own, line[1])
        )
    return own


def zipped(parts):
    """An archive of these files. Only their names and what is in them decide
    its bytes: not the clock, the rights on this disk or the system. They are
    not compressed, because another zlib would compress them differently."""
    made = io.BytesIO()
    with zipfile.ZipFile(made, "w") as archive:
        for name in sorted(parts):
            entry = zipfile.ZipInfo(name, (1980, 1, 1, 0, 0, 0))
            entry.create_system = 3  # Unix, whose rights these are
            entry.external_attr = 0o100644 << 16
            archive.writestr(entry, parts[name])
    return made.getvalue()


def archives():
    """The two archives by their names. The manifest is at the top of each."""
    number, all_files = version(), files()
    return {
        "allmedia-%s-%s.zip" % (kind, number): zipped(
            {
                name[len(kind) + 1 :]: data
                for name, data in all_files.items()
                if name.startswith(kind + "/")
            }
        )
        for kind in ("chromium", "firefox")
    }


def main():
    words = sys.argv[1:]
    zips = words[:1] == ["--zip"]
    if zips:
        words = words[1:]
    if len(words) != 1 or words[0].startswith("-"):
        sys.exit(__doc__)
    for name, data in (archives() if zips else files()).items():
        path = os.path.join(words[0], *name.split("/"))
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "wb") as file:
            file.write(data)


if __name__ == "__main__":
    main()
