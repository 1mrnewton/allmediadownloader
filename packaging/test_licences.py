#!/usr/bin/env python3
"""Tests of licences.py, on made-up crates: python3 packaging/test_licences.py"""

import os
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True
import licences  # noqa: E402

REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"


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

    def test_every_licence_file_of_a_crate_counts(self):
        files = {
            "LICENSE-MIT": "one",
            "COPYING.txt": "two",
            "src/vendored/LICENCE.md": "three",
            "UNLICENSE": "four",
            # Not built, or not a licence.
            "tests/fonts/LICENSE": "no",
            "src/copying.rs": "no",
            "README.md": "no",
        }
        listed, texts = self.part(self.crate("a", files=files))
        for text in ("one", "two", "three", "four"):
            self.assertIn("\n%s" % text, texts)
        self.assertNotIn("\nno", texts)
        self.assertIn("a 1.0.0\n    MIT\n    https://crates.io/crates/a/1.0.0\n", listed)
        self.assertIn("Texts: 1, 2, 3, 4", listed)

    def test_a_text_that_two_crates_share_is_there_once(self):
        listed, texts = self.part(
            self.crate("b", files={"LICENSE": "the same\nwords"}),
            self.crate("a", files={"LICENSE": "the  same words\r\n"}),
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

    def test_a_crate_without_a_licence_stops_it(self):
        good = self.crate("good", files={"LICENSE": "fine"})
        for bad in (
            self.crate("nothing", None),
            self.crate("empty", "ISC", files={"LICENSE": " \n"}),
            # The text of one of the two would not be enough.
            self.crate("half", "MIT AND ISC"),
        ):
            with self.assertRaisesRegex(licences.Problem, "%(name)s 1.0.0" % bad):
                self.part(good, bad)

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
        self.assertIn("c 1.0.0 has no licence text", said)

    def test_a_crate_can_name_its_own_licence_file(self):
        crate = self.crate(
            "a", None, files={"legal/terms": "own terms"}, license_file="legal/terms"
        )
        listed, texts = self.part(crate)
        self.assertIn("its own licence", listed)
        self.assertIn("own terms", texts)

    def test_a_crate_from_git_uses_the_licence_at_the_top(self):
        self.write("checkouts/all/rev/LICENSE-MIT", "for all crates")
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
