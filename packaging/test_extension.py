#!/usr/bin/env python3
"""Tests of extension.py: python3 packaging/test_extension.py"""

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True
import extension  # noqa: E402

FIREFOX_JS = os.path.join(extension.SOURCE, "tools", "firefox.js")


def written(folder):
    """The files below a folder, by their paths in it."""
    found = {}
    for path, _, names in os.walk(folder):
        for name in names:
            full = os.path.join(path, name)
            with open(full, "rb") as file:
                found[os.path.relpath(full, folder).replace(os.sep, "/")] = file.read()
    return found


def of(kind, files):
    """What is in one of the two folders."""
    start = kind + "/"
    return {n[len(start) :]: d for n, d in files.items() if n.startswith(start)}


class Extension(unittest.TestCase):
    def folder(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        return folder.name

    def test_the_parts_are_those_of_the_add_on_for_firefox(self):
        with open(FIREFOX_JS, encoding="utf-8") as file:
            (parts,) = re.findall(r"(?m)^const PARTS = (\[.*?\]);$", file.read())
        self.assertEqual(json.loads(parts), extension.PARTS)

    def test_it_is_the_add_on_that_the_extension_makes_itself(self):
        bun = shutil.which("bun")
        if not bun:
            self.skipTest("bun is not here")
        made = os.path.join(self.folder(), "firefox")
        code = "const { build } = await import(process.env.TOOL); await build(process.env.TO);"
        subprocess.run(
            [bun, "-e", code], check=True, env={**os.environ, "TOOL": FIREFOX_JS, "TO": made}
        )
        self.assertEqual(written(made), of("firefox", extension.files()))

    def test_only_the_manifests_differ(self):
        files = extension.files()
        chromium, firefox = of("chromium", files), of("firefox", files)
        self.assertEqual(len(chromium) + len(firefox), len(files))
        differ = {n for n in {*chromium, *firefox} if chromium.get(n) != firefox.get(n)}
        self.assertEqual(differ, {"manifest.json"})
        self.assertEqual(chromium["manifest.json"], extension.read("manifest.json"))
        added = json.loads(firefox["manifest.json"])["browser_specific_settings"]
        self.assertEqual(added["gecko"]["id"], "allmedia@1mrnewton.github.io")

    def test_what_the_manifests_name_is_there(self):
        def named(value):
            if isinstance(value, dict):
                value = list(value.values())
            if isinstance(value, list):
                return [name for inside in value for name in named(inside)]
            is_file = isinstance(value, str) and re.search(r"\.(js|html|png)$", value)
            return [value] if is_file else []

        files = extension.files()
        for kind in ("chromium", "firefox"):
            names = named(json.loads(files[kind + "/manifest.json"]))
            self.assertGreater(len(names), 5)
            for name in names:
                self.assertIn(kind + "/" + name, files)

    def test_nothing_of_the_workshop_is_in_it(self):
        for name in extension.files():
            self.assertNotRegex(name, r"/(tests|tools|README|package\.json|\.)")

    def test_the_program_writes_them(self):
        folder = os.path.join(self.folder(), "new", "folder")
        script = os.path.join(extension.HERE, "extension.py")
        subprocess.run([sys.executable, script, folder], check=True)
        self.assertEqual(written(folder), extension.files())

    def test_the_app_looks_for_these_folders(self):
        path = "apps/allmedia-desktop/src/browsers/folder.rs"
        with open(os.path.join(extension.HERE, "..", path), encoding="utf-8") as file:
            code = file.read()
        for name in ('"chromium"', '"firefox"', '"browser-extension"'):
            self.assertIn(name, code)
        self.assertIn('"../Resources/browser-extension"', code)


if __name__ == "__main__":
    unittest.main()
