#!/usr/bin/env python3
"""Writes the licences of a release: of the app, of its font and of every crate
that is built into the programs that ship.

    packaging/licences.py --target aarch64-apple-darwin \\
        allmedia-desktop allmedia-native-host > Licences.txt

`cargo tree` says which crates those are, and `cargo metadata` where they lie.
`cargo metadata` alone would not do: it joins the features of the whole
workspace, so it also names what only the tests use, libgit2 among them.

It stops when a crate has no licence, or one that nobody has looked at.
Needs Python 3.9 and cargo, nothing else.
"""

import argparse
import json
import os
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

# The licences that may be in the app, by their SPDX names. All of them allow
# it to be given away as it is, with their text. MPL-2.0 also wants people to
# find the source of its files, which the link to each crate is for.
KNOWN = {
    "0BSD",
    "Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "BSL-1.0",
    "CC0-1.0",
    "ISC",
    "LLVM-exception",
    "MIT",
    "MIT-0",
    "MPL-2.0",
    "Unicode-3.0",
    "Unlicense",
    "Zlib",
}

# What a crate brings along and its licence files don't mention.
CONTAINS = {
    "libsqlite3-sys": "Contains SQLite, which is in the public domain: "
    "https://sqlite.org/copyright.html",
}

# A file with a licence: LICENSE, LICENSE-MIT, LICENSE.txt, COPYING, NOTICE…
LICENCE_FILE = re.compile(
    r"(un)?licen[cs]e|copying|copyright|notice|patents", re.IGNORECASE
)
# Files of these kinds only talk about licences.
OTHER_KINDS = (".rs", ".toml", ".py", ".html")
# Folders of a crate that are not built into anything.
NOT_BUILT = {"benches", "examples", "fuzz", "scripts", "test", "tests"}

# For crates that name a licence and forget its text.
MIT = """\
Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE."""
CC0 = """\
CC0 1.0 Universal: the author has given up all rights to it, as far as the law
allows. https://creativecommons.org/publicdomain/zero/1.0/legalcode"""

RULE = "=" * 78


class Problem(Exception):
    """Something a release must not go out with."""


def read(path):
    with open(path, encoding="utf-8", errors="replace") as file:
        lines = file.read().replace("\f", "\n").splitlines()
    return "\n".join(line.rstrip() for line in lines).strip("\n")


def cargo(*args):
    done = subprocess.run(
        ["cargo", *args], cwd=ROOT, stdout=subprocess.PIPE, encoding="utf-8"
    )
    if done.returncode:
        raise Problem("`cargo %s` failed" % " ".join(args))
    return done.stdout


def shipped(packages, target):
    """The name and version of each crate in the programs of `packages`."""
    wanted = [arg for package in packages for arg in ("-p", package)]
    tree = cargo(
        "tree", "--locked", "--target", target, "--prefix", "none",
        # What runs while building is not in the program.
        "--edges", "normal,no-proc-macro", "--format", "{p}", *wanted,
    )  # fmt: skip
    crates = set()
    for line in filter(None, tree.splitlines()):
        name, version = line.split()[:2]
        crates.add((name, version.removeprefix("v")))
    return crates


def licence_files(folder):
    """The files with licences in the crate that lies in `folder`."""
    found = []
    for place, folders, files in os.walk(folder):
        folders[:] = sorted(set(folders) - NOT_BUILT)
        for name in sorted(files):
            if LICENCE_FILE.match(name) and not name.lower().endswith(OTHER_KINDS):
                found.append(os.path.join(place, name))
    return found


def files_of(crate):
    folder = os.path.dirname(crate["manifest_path"])
    named = crate.get("license_file")
    found = licence_files(folder)
    if named and os.path.isfile(os.path.join(folder, named)):
        named = os.path.normpath(os.path.join(folder, named))
        found += [named] if named not in found else []
    # A crate from a Git repository can have its licence at the top of that.
    if not found and (crate["source"] or "").startswith("git+"):
        while not found and os.path.basename(os.path.dirname(folder)) != "checkouts":
            above = os.path.dirname(folder)
            if above == folder:
                break
            folder = above
            found = [
                os.path.join(folder, name)
                for name in sorted(os.listdir(folder))
                if LICENCE_FILE.match(name)
                and not name.lower().endswith(OTHER_KINDS)
                and os.path.isfile(os.path.join(folder, name))
            ]
    return found


def names_in(expression):
    """The licences in an expression like `(MIT OR Apache-2.0) AND ISC`."""
    words = re.findall(r"[\w.+-]+", expression)
    return [word for word in words if word not in ("AND", "OR", "WITH")]


def standard_text(crate, apache):
    """The text of a licence that `crate` names but does not bring."""
    expression = crate["license"] or ""
    names = names_in(expression)
    if " AND " not in expression:
        if "MIT" in names:
            by = ", ".join(re.sub(r"\s*<.*?>", "", who) for who in crate["authors"])
            by = by or "the authors of %s" % crate["name"]
            return "MIT License\n\nCopyright (c) %s\n\n%s" % (by, MIT)
        if "Apache-2.0" in names:
            return apache
        if "CC0-1.0" in names:
            return CC0
    raise Problem(
        "%s %s has no licence text (it says: %s)"
        % (crate["name"], crate["version"], expression or "nothing")
    )


def texts_of(crate, apache):
    label = "%s %s" % (crate["name"], crate["version"])
    unknown = set(names_in(crate["license"] or "")) - KNOWN
    if unknown:
        raise Problem(
            "%s is under %s, which is not in KNOWN: read it, and add it there if"
            " the app may contain it" % (label, ", ".join(sorted(unknown)))
        )
    texts = [text for text in map(read, files_of(crate)) if text.strip()]
    return texts or [standard_text(crate, apache)]


def link_to(crate):
    if (crate["source"] or "").startswith("registry+"):
        return "https://crates.io/crates/%(name)s/%(version)s" % crate
    return crate["repository"] or (crate["source"] or "").removeprefix("git+")


def crates_part(crates, apache):
    """The list of the crates, and after it each text once."""
    problems, listed, texts, users = [], [], [], {}
    for crate in sorted(crates, key=lambda c: (c["name"].lower(), c["version"])):
        try:
            own = texts_of(crate, apache)
        except Problem as problem:
            problems.append(str(problem))
            continue
        numbers = []
        for text in own:
            # Many differ only in where their lines break.
            key = " ".join(text.split())
            if key not in users:
                texts.append(text)
                users[key] = (len(texts), [])
            number, names = users[key]
            if number not in numbers:
                numbers.append(number)
                names.append("%(name)s %(version)s" % crate)
        entry = "%s %s\n    %s\n    %s\n    Texts: %s" % (
            crate["name"],
            crate["version"],
            crate["license"] or "its own licence",
            link_to(crate),
            ", ".join(map(str, sorted(numbers))),
        )
        if crate["name"] in CONTAINS:
            entry += "\n    " + CONTAINS[crate["name"]]
        listed.append(entry)
    if problems:
        raise Problem("\n".join(problems))
    parts = [
        "%s\nText %d, of %s\n%s\n\n%s" % (RULE, n, ", ".join(names), RULE, texts[n - 1])
        for n, names in sorted(users.values())
    ]
    return "\n\n".join(listed), "\n\n\n".join(parts)


def rust_part(targets):
    """The standard library, which is in every Rust program."""
    version = subprocess.run(
        ["rustc", "--version"], cwd=ROOT, stdout=subprocess.PIPE, encoding="utf-8"
    ).stdout.split()[1]
    crates = set()
    for target in targets:
        folder = subprocess.run(
            ["rustc", "--print", "target-libdir", "--target", target],
            cwd=ROOT, stdout=subprocess.PIPE, encoding="utf-8",
        ).stdout.strip()  # fmt: skip
        for name in os.listdir(folder):
            found = re.fullmatch(r"lib(\w+)-[0-9a-f]+\.rlib", name)
            if found:
                crates.add(found.group(1))
    if "std" not in crates:
        raise Problem("the standard library of %s is not installed" % ", ".join(targets))
    return (
        "Rust's standard library %s: Apache-2.0 OR MIT\n\n"
        "Copyright (c) The Rust Project contributors. The texts are those of the\n"
        "app above. Its parts, some of them by others under the same or a similar\n"
        "licence:\n\n%s\n\n"
        "What applies to each is in COPYRIGHT-library.html, which comes with this\n"
        "version of Rust, and at https://github.com/rust-lang/rust/tree/%s"
    ) % (version, ", ".join(sorted(crates)), version)


def document(packages, targets):
    found = {}
    names = set().union(*(shipped(packages, target) for target in targets))
    for crate in json.loads(cargo("metadata", "--locked", "--format-version", "1"))[
        "packages"
    ]:
        key = (crate["name"], crate["version"])
        if key in names:
            found[key] = crate
    lost = names - found.keys()
    if lost:
        raise Problem("`cargo metadata` does not know %s" % sorted(lost))

    ours = sorted(name for (name, _), crate in found.items() if not crate["source"])
    others = [crate for crate in found.values() if crate["source"]]
    apache = read(os.path.join(ROOT, "LICENSE-APACHE"))
    listed, texts = crates_part(others, apache)
    version = next(version for name, version in names if name == packages[0])
    parts = [
        "All Media Downloader %s\n\n"
        "The licences of the app and of everything that is built into it: the app\n"
        "itself, its font, Rust's standard library, and %d crates by others."
        % (version, len(others)),
        "%s\nAll Media Downloader: MIT OR Apache-2.0, as you choose\n%s\n\n"
        "https://github.com/1mrnewton/allmediadownloader\nIts own crates: %s\n\n\n%s\n\n\n%s"
        % (RULE, RULE, ", ".join(ours), read(os.path.join(ROOT, "LICENSE-MIT")), apache),
        "%s\nInter, the font of the app: SIL Open Font License 1.1\n%s\n\n%s"
        % (RULE, RULE, read(os.path.join(ROOT, "apps/allmedia-desktop/assets/fonts/OFL.txt"))),
        "%s\nRust\n%s\n\n%s" % (RULE, RULE, rust_part(targets)),
        "%s\nCrates by others. The numbers are those of the texts below.\n%s\n\n%s"
        % (RULE, RULE, listed),
        texts,
    ]  # fmt: skip
    return "\n\n\n".join(parts) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--target", action="append", required=True)
    parser.add_argument("package", nargs="+", help="a package whose program ships")
    args = parser.parse_args()
    try:
        text = document(args.package, args.target)
    except Problem as problem:
        sys.exit("licences: %s" % problem)
    sys.stdout.buffer.write(text.encode("utf-8"))


if __name__ == "__main__":
    main()
