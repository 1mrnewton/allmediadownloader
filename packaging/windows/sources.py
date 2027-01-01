#!/usr/bin/env python3
"""Writes what WiX makes the installer from into a folder, and prints the
version of the app:

    python packaging/windows/sources.py <folder> [magnet] [torrent] [allmedia]

allmedia.wxs says what the installer does. This fills in what the app says
about itself elsewhere: its version, address, name and id. The words after the
folder are the parts of opens/ that go in as well, the links and files that
Windows may offer the app for.
Needs Python 3.9, nothing else.
"""

import os
import re
import sys
from collections import defaultdict
from xml.etree import ElementTree
from xml.sax.saxutils import escape

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
sys.path.append(os.path.dirname(HERE))
sys.dont_write_bytecode = True
import extension  # noqa: E402


class Problem(Exception):
    """Something an installer can't be made with."""


def read(*path):
    with open(os.path.join(*path), encoding="utf-8") as file:
        return file.read()


def parts():
    """The names of the parts there are."""
    names = os.listdir(os.path.join(HERE, "opens"))
    return sorted(name[: -len(".wxs")] for name in names if name.endswith(".wxs"))


def one(pattern, text, what):
    found = re.findall(pattern, text, re.MULTILINE)
    if len(found) != 1:
        raise Problem("%s is not where it was" % what)
    return found[0]


def msi_version(version):
    """The three numbers that Windows Installer knows: 1.0.0 for 1.0.0-beta.2."""
    numbers = re.fullmatch(r"(\d+)\.(\d+)\.(\d+)([-+].+)?", version)
    if not numbers:
        raise Problem("%s is no version of three numbers" % version)
    numbers = [int(number) for number in numbers.groups()[:3]]
    if any(number > most for number, most in zip(numbers, (255, 255, 65535))):
        raise Problem(
            "%s is too high: Windows Installer goes up to 255.255.65535" % version
        )
    return "%d.%d.%d" % tuple(numbers)


def facts():
    """What the app says about itself, and the version as it writes it."""
    manifest = read(ROOT, "Cargo.toml")
    package = one(
        r"^\[workspace\.package\]\n((?:(?!\[).*\n)*)", manifest, "[workspace.package]"
    )
    version = one(r'^version = "(.+)"$', package, "the version")
    main = read(ROOT, "apps", "allmedia-desktop", "src", "main.rs")
    constant = r'^pub\(crate\) const %s: &str = "(.+)";$'
    return version, {
        "Version": msi_version(version),
        "Url": one(r'^repository = "(.+)"$', package, "the repository"),
        "Name": one(constant % "APP_NAME", main, "APP_NAME"),
        "AppId": one(constant % "APP_ID", main, "APP_ID"),
    }


def shown_files():
    """What extension.wxs has to say of the files that extension.py makes, by
    the component of their folder: ChromiumLib has those in chromium/lib."""
    lines = defaultdict(list)
    for name in sorted(extension.files()):
        folders = name.split("/")[:-1]
        lines["".join(folder.capitalize() for folder in folders)].append(
            '<File Id="%s" Source="browser-extension\\%s" />'
            % (re.sub(r"[^\w.]", "_", name.replace("/", ".")), name.replace("/", "\\"))
        )
    text = read(HERE, "extension.wxs")
    for component in lines:
        if "$(%s)" % component not in text:
            raise Problem(
                "the extension has files for %s, and extension.wxs has no such component"
                % component
            )
    return {name: "\n        ".join(files) for name, files in lines.items()}


def filled(text, facts):
    """`text` with a fact in the place of each $(name)."""

    def fact(name):
        if name[1] not in facts:
            raise Problem("nothing is known for %s" % name[0])
        return facts[name[1]]

    text = re.sub(r"\$\((\w+)\)", fact, text)
    ElementTree.fromstring(text)
    return text


def sources(opens):
    """The files for WiX, by their names, and the version of the app."""
    unknown = sorted(set(opens) - set(parts()))
    if unknown:
        raise Problem(
            "opens/ has no part %s, only %s" % (", ".join(unknown), ", ".join(parts()))
        )
    version, known = facts()
    known = {name: escape(value, {'"': "&quot;"}) for name, value in known.items()}
    known.update(shown_files())
    names = {name: name for name in ("allmedia.wxs", "extension.wxs")}
    groups = []
    if opens:
        names["capabilities.wxs"] = "capabilities.wxs"
        groups = ["Capabilities"]
    for part in sorted(set(opens)):
        # Not by its own name, because allmedia.wxs is the installer itself.
        names["opens-%s.wxs" % part] = os.path.join("opens", part + ".wxs")
        groups.append("Opens" + part.capitalize())
    known["Opens"] = "\n      ".join(
        '<ComponentGroupRef Id="%s" />' % group for group in groups
    )
    return version, {
        name: filled(read(HERE, path), known) for name, path in names.items()
    }


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    folder, opens = sys.argv[1], sys.argv[2:]
    try:
        version, files = sources(opens)
    except Problem as problem:
        sys.exit("sources: %s" % problem)
    os.makedirs(folder, exist_ok=True)
    for name, text in files.items():
        with open(os.path.join(folder, name), "w", encoding="utf-8") as file:
            file.write(text)
    print(version)


if __name__ == "__main__":
    main()
