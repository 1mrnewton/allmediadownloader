#!/usr/bin/env python3
"""Writes the licences of a release: of the app, of its font and of every crate
that is built into the programs that ship.

    packaging/licences.py --target aarch64-apple-darwin \\
        allmedia-desktop allmedia-native-host > Licences.txt

`cargo tree` says which crates those are, and `cargo metadata` where they lie.
`cargo metadata` alone would not do: it joins the features of the whole
workspace, so it also names what only the tests use, libgit2 among them.

It stops when a crate names no licence, or one that nobody has looked at, and
when the files it brings are not the texts of what it names.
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
#
# After each name, words that only its text has. A licence file that has them
# all is taken for that text. Case, punctuation and line breaks don't count.
MIT_GRANT = (
    "permission is hereby granted free of charge to any person obtaining a copy"
    " of this software and associated documentation files"
)
KNOWN = {
    "0BSD": ["with or without fee is hereby granted the software is provided as is"],
    "Apache-2.0": [
        "apache license version 2 0 january 2004",
        "accepting warranty or additional liability",
    ],
    "BSD-2-Clause": [
        "redistributions of source code must retain",
        "materials provided with the distribution this software is provided",
    ],
    "BSD-3-Clause": [
        "redistributions of source code must retain",
        "may be used to endorse or promote products derived from",
    ],
    "BSL-1.0": [
        "boost software license version 1 0",
        "any person or organization obtaining a copy",
    ],
    "CC0-1.0": [
        "cc0 1 0 universal",
        "affirmer hereby overtly fully permanently irrevocably and unconditionally waives",
    ],
    "ISC": [
        "with or without fee is hereby granted provided that the above copyright"
        " notice and this permission notice appear in all copies"
    ],
    "LLVM-exception": [
        "llvm exceptions to the apache 2 0 license",
        "you may redistribute such embedded portions",
    ],
    "MIT": [MIT_GRANT, "the above copyright notice and this permission notice"],
    "MIT-0": [MIT_GRANT, "is furnished to do so the software is provided as is"],
    "MPL-2.0": [
        "mozilla public license version 2 0",
        "covered software is provided under this license on an as is basis",
    ],
    "Unicode-3.0": [
        "unicode license v3",
        "any person obtaining a copy of data files and any associated documentation",
    ],
    "Unlicense": [
        "this is free and unencumbered software released into the public domain"
    ],
    "Zlib": ["altered source versions must be plainly marked as such"],
}

# Crates, as (name, version), that name no licence, or bring a text that is not
# the one they name. Somebody has read the licence files of each, and the app
# may contain it with them. A new version is read again.
READ = set()

# What a crate brings along and its licence files don't mention, and the files
# of the crate that have the licence of that.
CONTAINS = {
    # Built in where the system that builds has no FreeType that is new enough.
    # Its LICENSE.TXT only names the files with the texts. We take it under the
    # FTL, which asks for these words with the year of the version. The parts
    # with a licence of their own that are built are the drivers for BDF and
    # PCF; zlib's wants no text in a program, and the code of HarfBuzz is off.
    "freetype-sys": (
        "Contains FreeType. Portions of this software are copyright © 2023 The"
        " FreeType Project (https://freetype.org). All rights reserved.",
        (
            "freetype2/docs/FTL.TXT",
            "freetype2/src/bdf/README",
            "freetype2/src/pcf/README",
        ),
    ),
    "libsqlite3-sys": (
        "Contains SQLite, which is in the public domain:"
        " https://sqlite.org/copyright.html",
        (),
    ),
}

# A file with a licence: LICENSE, LICENSE-MIT, LICENSE.txt, COPYING, UNLICENSE…
LICENCE_FILE = re.compile(r"(un)?licen[cs]e|copying", re.IGNORECASE)
# What goes beside it, and is not a licence by itself.
NOTICE_FILE = re.compile(r"copyright|notice|patents", re.IGNORECASE)
# Files of these kinds only talk about licences.
OTHER_KINDS = (".rs", ".toml", ".py", ".html")
# Folders of a crate that are not built into anything.
NOT_BUILT = {"benches", "examples", "fuzz", "scripts", "test", "tests"}

# For crates that name a licence and forget its text.
MIT = """\
MIT License

Copyright (c) %s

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


def files_in(folder, pattern):
    return [
        os.path.join(folder, name)
        for name in sorted(os.listdir(folder))
        if pattern.match(name)
        and not name.lower().endswith(OTHER_KINDS)
        and os.path.isfile(os.path.join(folder, name))
    ]


def files_of(crate):
    """The licence files of `crate` itself, and what goes beside them: its
    notices, and the licences of what it has copied into folders of its own."""
    folder = os.path.dirname(crate["manifest_path"])
    own = files_in(folder, LICENCE_FILE)
    beside = files_in(folder, NOTICE_FILE)
    for place, folders, _ in os.walk(folder):
        folders[:] = sorted(set(folders) - NOT_BUILT)
        if place != folder:
            beside += files_in(place, LICENCE_FILE) + files_in(place, NOTICE_FILE)
    if crate.get("license_file"):
        named = os.path.normpath(os.path.join(folder, crate["license_file"]))
        if os.path.isfile(named) and named not in own:
            own.append(named)
        beside = [path for path in beside if path != named]
    # A crate from a Git repository can have its licence at the top of that.
    if not own and (crate["source"] or "").startswith("git+"):
        while not own and os.path.basename(os.path.dirname(folder)) != "checkouts":
            above = os.path.dirname(folder)
            if above == folder:
                break
            folder = above
            own = files_in(folder, LICENCE_FILE)
            beside += files_in(folder, NOTICE_FILE)
    return own, beside


def choices(expression):
    """Every set of licences that will do for an expression. For
    `(MIT OR Apache-2.0) AND ISC` that is MIT with ISC, and Apache-2.0 with
    ISC. Older crates write `/` for OR."""
    words = re.findall(r"[\w.+-]+|\S", expression)

    def next_is(*wanted):
        return bool(words) and words[0] in wanted and bool(words.pop(0))

    def either():
        found = both()
        while next_is("OR", "/"):
            found += both()
        return found

    def both():
        found = one()
        while next_is("AND", "WITH"):
            more = one()
            found = [a | b for a in found for b in more]
        return found

    def one():
        if next_is("("):
            found = either()
            if next_is(")"):
                return found
        elif words and words[0] not in ("AND", "OR", "WITH", "/", ")"):
            return [{words.pop(0)}]
        raise Problem("`%s` is no licence expression" % expression)

    found = either()
    if words:
        raise Problem("`%s` is no licence expression" % expression)
    return found


def licences_in(text):
    """The licences whose text is in `text`."""
    text = " ".join(re.findall(r"\w+", text.lower()))
    return {name for name, words in KNOWN.items() if all(w in text for w in words)}


def standard_texts(crate, apache, enough):
    """The texts of the licences that `crate` names, when it brings none."""
    by = ", ".join(re.sub(r"\s*<.*?>", "", who) for who in crate["authors"])
    standard = {
        "MIT": MIT % (by or "the authors of %s" % crate["name"]),
        "Apache-2.0": apache,
        "CC0-1.0": CC0,
    }
    # The one of the MIT licence first, because it can name the authors.
    for names in sorted(enough, key=lambda names: "MIT" not in names):
        if names <= standard.keys():
            return [text for name, text in standard.items() if name in names]
    raise Problem("has no licence text (it says: %s)" % crate["license"])


def allowed(expression):
    """The sets of `choices` that the app may take: those that lie wholly in
    KNOWN. `Apache-2.0 OR GPL-2.0-only` is Apache-2.0 for us."""
    found = choices(expression)
    good = [names for names in found if names <= KNOWN.keys()]
    if not good:
        unknown = set().union(*found) - KNOWN.keys()
        raise Problem(
            "is under %s, which is not in KNOWN: read it, and add it there if"
            " the app may contain it" % ", ".join(sorted(unknown))
        )
    return good, len(good) < len(found)


def brought_along(crate):
    """The licences of what CONTAINS says that `crate` has in it."""
    folder = os.path.dirname(crate["manifest_path"])
    texts = []
    for name in CONTAINS.get(crate["name"], ("", ()))[1]:
        path = os.path.join(folder, name)
        if not os.path.isfile(path):
            raise Problem(
                "has no %s any more: read what it contains now, and write that into"
                " CONTAINS" % name
            )
        texts.append(read(path))
    return texts


def texts_of(crate, apache):
    own, beside = (
        [text for text in map(read, files) if text.strip()] for files in files_of(crate)
    )
    if (crate["name"], crate["version"]) in READ:
        if not own:
            raise Problem("is in READ, and has no licence file")
        return own + beside
    if not crate["license"]:
        raise Problem(
            "names no licence: read its files, and add it to READ if the app may"
            " contain it"
        )
    enough, _ = allowed(crate["license"])
    if not own:
        return standard_texts(crate, apache, enough) + beside
    brought = set().union(*map(licences_in, own))
    if not any(names <= brought for names in enough):
        raise Problem(
            "is under %s, and its licence files have the text of %s: read them, and"
            " add it to READ if the app may contain it"
            % (crate["license"], " and ".join(sorted(brought)) or "none that we know")
        )
    return own + beside


def taken_under(crate):
    """What the app takes `crate` under, where that is not all it offers."""
    if not crate["license"] or (crate["name"], crate["version"]) in READ:
        return None
    good, some_left_out = allowed(crate["license"])
    if not some_left_out:
        return None
    return " or ".join(" with ".join(sorted(names)) for names in good)


def link_to(crate):
    if (crate["source"] or "").startswith("registry+"):
        return "https://crates.io/crates/%(name)s/%(version)s" % crate
    return crate["repository"] or (crate["source"] or "").removeprefix("git+")


def crates_part(crates, apache):
    """The list of the crates, and after it each text once."""
    problems, listed, texts, users = [], [], [], {}
    for crate in sorted(crates, key=lambda c: (c["name"].lower(), c["version"])):
        try:
            own = texts_of(crate, apache) + brought_along(crate)
        except Problem as problem:
            problems.append("%s %s %s" % (crate["name"], crate["version"], problem))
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
        taken = taken_under(crate)
        if taken:
            entry += "\n    In the app under %s" % taken
        if crate["name"] in CONTAINS:
            entry += "\n    " + CONTAINS[crate["name"]][0]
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
        for name in os.listdir(folder) if os.path.isdir(folder) else ():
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
