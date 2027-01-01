#!/usr/bin/env python3
"""Tests of licences.py, on made-up crates: python3 packaging/test_licences.py"""

import os
import sys
import tempfile
import unittest
from unittest import mock

sys.dont_write_bytecode = True
import licences  # noqa: E402

REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"


def text(*names, by=""):
    """What licences.py takes for the texts of these licences."""
    return "\n".join([by, *(word for name in names for word in licences.KNOWN[name])])


class Licences(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = folder.name

    def write(self, path, text):
        path = os.path.join(self.root, path)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8") as file:
            file.write(text)

    def crate(self, name, expression="MIT", files=None, **more):
        """A crate as `cargo metadata` tells of it, with `files` in it."""
        self.write("%s/Cargo.toml" % name, "")
        for path, text in (files or {}).items():
            self.write("%s/%s" % (name, path), text)
        return {
            "name": name,
            "version": "1.0.0",
            "license": expression,
            "license_file": None,
            "authors": ["Ama <ama@example.org>"],
            "repository": None,
            "source": REGISTRY,
            "manifest_path": os.path.join(self.root, name, "Cargo.toml"),
            **more,
        }

    def part(self, *crates):
        return licences.crates_part(crates, "THE APACHE TEXT")

    def refused(self, crate, why):
        """That `crate` stops it, by its name and for this reason."""
        good = self.crate("good")
        with self.assertRaises(licences.Problem) as raised:
            self.part(good, crate)
        said = str(raised.exception)
        self.assertIn("%(name)s %(version)s " % crate, said)
        self.assertIn(why, said)
        self.assertNotIn("good 1.0.0", said)

    def test_every_licence_file_of_a_crate_is_in_it(self):
        files = {
            "LICENSE-MIT": text("MIT", by="one"),
            "COPYING.txt": "two",
            "src/vendored/LICENCE.md": "three",
            "UNLICENSE": "four",
            "NOTICE": "five",
            # Not built, or not a licence.
            "tests/fonts/LICENSE": "no",
            "src/copying.rs": "no",
            "README.md": "no",
        }
        listed, texts = self.part(self.crate("a", files=files))
        for found in ("one", "two", "three", "four", "five"):
            self.assertIn("\n%s" % found, texts)
        self.assertNotIn("\nno", texts)
        self.assertIn("a 1.0.0\n    MIT\n    https://crates.io/crates/a/1.0.0\n", listed)
        self.assertIn("Texts: 1, 2, 3, 4, 5", listed)

    def test_a_text_that_two_crates_share_is_there_once(self):
        shared = text("MIT", by="the same words")
        listed, texts = self.part(
            self.crate("b", files={"LICENSE": shared}),
            self.crate("a", files={"LICENSE": shared.replace(" ", "\r\n")}),
        )
        self.assertIn("Text 1, of a 1.0.0, b 1.0.0\n", texts)
        self.assertEqual(texts.count("same"), 1)
        self.assertEqual(listed.count("Texts: 1"), 2)

    def test_a_forgotten_text_is_filled_in(self):
        _, texts = self.part(self.crate("a", "MIT/Apache-2.0"))
        self.assertIn("Copyright (c) Ama\n", texts)
        self.assertIn("Permission is hereby granted", texts)
        self.assertNotIn("example.org", texts)
        _, texts = self.part(self.crate("b", "MIT", authors=[]))
        self.assertIn("Copyright (c) the authors of b\n", texts)
        _, texts = self.part(self.crate("c", "Zlib OR Apache-2.0"))
        self.assertIn("THE APACHE TEXT", texts)

    def test_a_forgotten_text_is_filled_in_beside_a_notice(self):
        files = {"COPYRIGHT": "Ama and others"}
        listed, texts = self.part(self.crate("a", "MIT AND Apache-2.0", files=files))
        self.assertIn("Copyright (c) Ama\n", texts)
        self.assertIn("THE APACHE TEXT", texts)
        self.assertIn("Ama and others", texts)
        self.assertIn("Texts: 1, 2, 3", listed)

    def test_a_crate_that_names_no_licence_stops_it(self):
        why = "names no licence"
        self.refused(self.crate("nothing", None), why)
        self.refused(
            self.crate("notice", None, files={"COPYRIGHT": "All rights reserved"}), why
        )
        self.refused(
            self.crate("own", None, files={"LICENSE": "No use allowed"}), why
        )
        # Not even with a text that we know: nobody has said that it applies.
        self.refused(self.crate("known", None, files={"LICENSE": text("MIT")}), why)

    def test_a_crate_without_the_text_of_its_licence_stops_it(self):
        why = "has no licence text (it says: ISC)"
        self.refused(self.crate("nothing", "ISC"), why)
        self.refused(self.crate("empty", "ISC", files={"LICENSE": " \n"}), why)
        # A notice is not the text, and nor is the text of something inside.
        self.refused(self.crate("notice", "ISC", files={"NOTICE": text("ISC")}), why)
        self.refused(
            self.crate("inside", "ISC", files={"src/other/LICENSE": text("ISC")}), why
        )

    def test_a_text_that_is_not_the_one_named_stops_it(self):
        none = "its licence files have the text of none that we know"
        self.refused(
            self.crate("link", "MIT", files={"LICENSE": "../LICENSE-MIT"}), none
        )
        self.refused(
            self.crate("other", "MIT", files={"LICENSE": "No use allowed"}), none
        )
        half = {"LICENSE-MIT": text("MIT")}
        why = "is under MIT AND ISC, and its licence files have the text of MIT:"
        self.refused(self.crate("half", "MIT AND ISC", files=half), why)
        self.refused(self.crate("bare", "MIT AND ISC"), "has no licence text")
        # The first allows what the second does not.
        self.refused(
            self.crate("near", "0BSD", files={"LICENSE": text("ISC")}), "the text of ISC"
        )

    def test_one_of_the_licences_to_choose_from_is_enough(self):
        for expression, names in (
            ("MIT OR Apache-2.0", ["Apache-2.0"]),
            ("Unlicense/MIT", ["Unlicense"]),
            ("(MIT OR Apache-2.0) AND Unicode-3.0", ["Unicode-3.0", "Apache-2.0"]),
            ("Apache-2.0 WITH LLVM-exception OR ISC", ["ISC"]),
        ):
            files = {"LICENSE-%s" % name: text(name) for name in names}
            listed, _ = self.part(self.crate("a", expression, files=files))
            self.assertIn(expression, listed)
        self.refused(
            self.crate(
                "b", "Apache-2.0 WITH LLVM-exception", files={"LICENSE": text("Apache-2.0")}
            ),
            "the text of Apache-2.0:",
        )

    def test_the_sets_of_licences_that_will_do(self):
        for expression, enough in (
            ("MIT", ["MIT"]),
            ("MIT / Apache-2.0", ["MIT", "Apache-2.0"]),
            ("MIT OR ISC AND Zlib", ["MIT", "ISC Zlib"]),
            ("(MIT OR ISC) AND (0BSD OR Zlib)", ["MIT 0BSD", "MIT Zlib", "ISC 0BSD", "ISC Zlib"]),
        ):  # fmt: skip
            self.assertEqual(
                licences.choices(expression), [set(names.split()) for names in enough]
            )
        for expression in ("MIT ISC", "MIT OR", "(MIT", "MIT)", "AND ISC", "()"):
            self.refused(self.crate("a", expression), "is no licence expression")

    def test_the_texts_that_are_filled_in_are_known(self):
        self.assertEqual(licences.licences_in(licences.MIT), {"MIT"})
        apache = licences.read(os.path.join(licences.ROOT, "LICENSE-APACHE"))
        self.assertEqual(licences.licences_in(apache), {"Apache-2.0"})

    def test_an_unknown_licence_stops_it_and_all_are_named(self):
        with self.assertRaises(licences.Problem) as raised:
            self.part(
                self.crate("a", "GPL-3.0-only", files={"LICENSE": "copyleft"}),
                self.crate("b", "(MIT OR Apache-2.0) AND SSPL-1.0"),
                self.crate("c", None),
            )
        said = str(raised.exception)
        self.assertIn("a 1.0.0 is under GPL-3.0-only", said)
        self.assertIn("b 1.0.0 is under SSPL-1.0", said)
        self.assertIn("c 1.0.0 names no licence", said)

    def test_a_choice_that_the_app_may_not_take_is_left_out(self):
        for expression, name in (
            ("GPL-3.0 OR MIT", "MIT"),
            ("MIT/GPL-3.0", "MIT"),
            ("Apache-2.0 OR GPL-2.0-only", "Apache-2.0"),
            ("(GPL-3.0 OR MIT) AND (SSPL-1.0 OR MIT)", "MIT"),
        ):
            files = {"LICENSE": text(name), "LICENSE-GPL": "copyleft"}
            listed, _ = self.part(self.crate("a", expression, files=files))
            self.assertIn("    %s\n" % expression, listed)
            self.assertIn("\n    In the app under %s" % name, listed)
            # Also where the text has to be filled in.
            _, texts = self.part(self.crate("bare", expression))
            self.assertIn("Text 1, of bare 1.0.0", texts)
        listed, _ = self.part(self.crate("b", "MIT OR Apache-2.0"))
        self.assertNotIn("In the app under", listed)

    def test_only_a_choice_that_is_left_counts(self):
        for expression, unknown in (
            ("GPL-3.0-only", "GPL-3.0-only"),
            ("GPL-3.0 OR SSPL-1.0", "GPL-3.0, SSPL-1.0"),
            ("MIT AND GPL-2.0-only", "GPL-2.0-only"),
            ("GPL-2.0-only WITH Classpath-exception-2.0", "Classpath-exception-2.0, GPL-2.0-only"),
        ):  # fmt: skip
            self.refused(
                self.crate("a", expression, files={"LICENSE": text("MIT")}),
                "is under %s, which is not in KNOWN" % unknown,
            )
        # It offers MIT and brings another text than that.
        self.refused(
            self.crate("b", "GPL-3.0 OR MIT", files={"LICENSE": "copyleft"}),
            "the text of none that we know",
        )

    def test_a_licence_of_its_own_is_in_it_once_somebody_has_read_it(self):
        crate = self.crate(
            "a", None, files={"legal/terms": "own terms"}, license_file="legal/terms"
        )
        self.refused(crate, "names no licence")
        with mock.patch.object(licences, "READ", {("a", "1.0.0")}):
            listed, texts = self.part(crate)
            self.assertIn("its own licence", listed)
            self.assertIn("own terms", texts)
            # The next version can say something else.
            self.refused({**crate, "version": "1.0.1"}, "names no licence")
        with mock.patch.object(licences, "READ", {("b", "1.0.0")}):
            self.refused(self.crate("b", None), "has no licence file")

    def test_what_a_crate_brings_along_is_in_it_with_its_licence(self):
        inside = {"a": ("Contains Other, by Kofi", ("other/docs/TERMS",))}
        files = {"other/docs/TERMS": "terms of Other"}
        with mock.patch.object(licences, "CONTAINS", inside):
            listed, texts = self.part(self.crate("a", files=files), self.crate("b"))
            self.assertIn("Texts: 1, 2\n    Contains Other, by Kofi", listed)
            self.assertEqual(listed.count("Contains"), 1)
            self.assertIn("Text 2, of a 1.0.0\n", texts)
            self.assertIn("terms of Other", texts)
            os.remove(os.path.join(self.root, "a/other/docs/TERMS"))
            self.refused(self.crate("a"), "has no other/docs/TERMS any more")

    def test_freetype_is_in_it_as_its_licence_asks(self):
        # The words of the FTL, and the files that LICENSE.TXT of FreeType names.
        said, files = licences.CONTAINS["freetype-sys"]
        self.assertRegex(
            said,
            r"Portions of this software are copyright © \d{4} The FreeType Project"
            r" \(https://freetype\.org\)\. All rights reserved\.$",
        )
        self.assertIn("freetype2/docs/FTL.TXT", files)

    def test_a_crate_from_git_uses_the_licence_at_the_top(self):
        self.write("checkouts/all/rev/LICENSE-MIT", text("MIT", by="for all crates"))
        self.write("checkouts/all/LICENSE", "of something else")
        crate = self.crate(
            "checkouts/all/rev/crates/a", source="git+https://example.org/all#1"
        )
        listed, texts = self.part(crate)
        self.assertIn("for all crates", texts)
        self.assertNotIn("something else", texts)
        self.assertIn("https://example.org/all#1", listed)


if __name__ == "__main__":
    unittest.main()
