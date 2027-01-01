#!/usr/bin/env python3
"""Tests of extension.py: python3 packaging/test_extension.py"""

import hashlib
import io
import json
import os
import posixpath
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
import zipfile
from unittest import mock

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


def unpacked(data):
    """The files in an archive, by their names."""
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        return {name: archive.read(name) for name in archive.namelist()}


def digests(folder):
    return {n: hashlib.sha256(d).hexdigest() for n, d in written(folder).items()}


# A file that is named in a script, a page or a style sheet: text in quotes or
# brackets that ends like one.
NAMED = re.compile(
    r"""["'`(]([^"'`()\s]+\.(?:m?js|html?|css|json|wasm|woff2?|png|svg|webp|gif|jpe?g|avif|ico))["'`)]"""
)

# What a page names, whatever it ends like: with quotes or without. Not an
# address, nor a place in the page itself.
LINKED = re.compile(
    r"""(?i)[\s"'/](?:src|href)\s*=\s*(?:"\s*|'\s*)?(?!\w+:|//|\#)([^\s"'<>?\#]+)"""
)

# What no add-on may have: code from elsewhere, or text that becomes code.
FORBIDDEN = {
    "code from text": r"\beval\b|\bnew\s+Function\b|\bFunction\s*\("
    r"|\bset(?:Timeout|Interval)\s*\(\s*[\"'`]",
    "a script from elsewhere": r"""(?:\bfrom|\bimport\s*\(?|\bimportScripts\s*\([^)]*?|\bsrc\s*=)"""
    r"""\s*["'`]\s*(?:\w+:|//)""",
}

# The same in a page, where quotes, capitals and spaces are as one likes.
FORBIDDEN_IN_PAGES = {
    "a script from elsewhere": r"""(?i)(?:[\s"'/]src|<link\b[^>]*[\s"'/]href)\s*=\s*["']?\s*(?:\w+:|//)""",
    "a script in the page itself": r"""(?i)<script\b(?![^>]*[\s"'/]src\s*=)""",
    "a script in an attribute": r"""(?i)<[a-z](?:"[^"]*"|'[^']*'|[^"'>])*(?<=[\s"'/])on\w+\s*=""",
}

# The keys of a manifest with words for people, and not with files.
WORDS = {"name", "short_name", "description", "default_title", "author", "id"}
VERSION = r"\d+(?:\.\d+)*(?:[ab]\d+)?"


def of_manifest(value):
    """Every value in a manifest that names a file, whatever it ends like. An
    address, a pattern and a version are none."""
    if isinstance(value, dict):
        value = [inside for key, inside in value.items() if key not in WORDS]
    if isinstance(value, list):
        return [name for inside in value for name in of_manifest(inside)]
    if not isinstance(value, str) or re.fullmatch(VERSION, value):
        return []
    return [value] if re.fullmatch(r"[^*:]*[^*:/]\.\w+", value) else []


def faults(files):
    """What is wrong with the files of an add-on."""
    found = []
    manifest = json.loads(files["manifest.json"])
    named = [("manifest.json", name) for name in of_manifest(manifest)]
    if "content_security_policy" in manifest:
        found.append("manifest.json loosens what may run")
    for name, data in files.items():
        if name.startswith((".", "tests/", "tools/")) or "/." in name:
            found.append("%s is of the workshop" % name)
        if not re.search(r"\.(js|html|css|png|svg)$", name) and name != "manifest.json":
            found.append("%s is no part of an add-on" % name)
        if not name.endswith((".js", ".html", ".css", ".svg")):
            continue
        text = data.decode("utf-8")
        is_page = name.endswith((".html", ".svg"))
        rules = [*FORBIDDEN.items(), *(FORBIDDEN_IN_PAGES.items() if is_page else ())]
        for what, pattern in rules:
            if re.search(pattern, text):
                found.append("%s has %s" % (name, what))
        for other in {*NAMED.findall(text), *(LINKED.findall(text) if is_page else ())}:
            named.append((name, posixpath.normpath(posixpath.join(posixpath.dirname(name), other))))
    found += ["%s names %s" % (by, name) for by, name in named if name not in files]
    return found


# The kinds of data that an add-on for Firefox may say it has to hand on. From
# https://extensionworkshop.com/documentation/develop/firefox-builtin-data-consent/
# read on 2027-01-01. `technicalAndInteraction` can only be optional.
PERSONAL = {
    "authenticationInfo",
    "bookmarksInfo",
    "browsingActivity",
    "financialAndPaymentInfo",
    "healthInfo",
    "locationInfo",
    "personalCommunications",
    "personallyIdentifyingInfo",
    "searchTerms",
    "websiteActivity",
    "websiteContent",
}


def faults_for_firefox(manifest):
    """What Mozilla would not sign, or what it asks for and is not there."""
    found = []
    gecko = manifest.get("browser_specific_settings", {}).get("gecko", {})
    name = gecko.get("id", "")
    if len(name) > 80 or not re.fullmatch(r"[a-zA-Z0-9-._]*@[a-zA-Z0-9-._]+", name):
        found.append("id")
    # The first that asks the user about the data itself. For an older one the
    # add-on would need a page of its own for that.
    least = re.fullmatch(r"(\d+)\.\d+", gecko.get("strict_min_version", ""))
    if not least or int(least[1]) < 140:
        found.append("strict_min_version")
    data = gecko.get("data_collection_permissions", {})
    required, optional = data.get("required", []), data.get("optional", [])
    if not required or not (required == ["none"] or set(required) <= PERSONAL):
        found.append("required")
    if not set(optional) <= PERSONAL | {"technicalAndInteraction"}:
        found.append("optional")
    if not re.fullmatch(r"(0|[1-9]\d{0,8})(\.(0|[1-9]\d{0,8})){0,3}", manifest.get("version", "")):
        found.append("version")
    return found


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

    def test_nothing_is_wrong_with_what_is_signed(self):
        for name, data in extension.archives().items():
            files = unpacked(data)
            self.assertEqual((name, faults(files)), (name, []))
            # It did look: the manifest, the page and the scripts name many.
            self.assertGreater(len(of_manifest(json.loads(files["manifest.json"]))), 5)
            self.assertGreater(len(NAMED.findall(files["popup.html"].decode())), 4)
            self.assertGreater(len(NAMED.findall(files["lib/extension.js"].decode())), 4)

    def test_a_part_that_is_left_out_is_missed(self):
        for part, by in [
            ("background.js", "manifest.json"),
            ("content", "manifest.json"),
            ("icons", "manifest.json"),
            ("popup.html", "manifest.json"),
            ("popup.js", "popup.html"),
            ("theme.css", "popup.html"),
            ("lib", "background.js"),
        ]:
            parts = [one for one in extension.PARTS if one != part]
            with self.subTest(part), mock.patch.object(extension, "PARTS", parts):
                for data in extension.archives().values():
                    missed = "\n".join(faults(unpacked(data)))
                    self.assertIn("%s names %s" % (by, part), missed)

    def test_what_may_not_be_in_it_is_found(self):
        good = of("firefox", extension.files())
        for name, text in [
            ("README.md", ""),
            ("package.json", "{}"),
            ("lib/.hidden.js", ""),
            ("tests/login.test.js", ""),
            ("tools/theme.js", ""),
            ("lib/a.js", "eval(text)"),
            ("lib/a.js", "new Function(text)"),
            ("lib/a.js", "setTimeout('run()', 1)"),
            ("lib/a.js", 'import "https://cdn.test/a.js";'),
            ("lib/a.js", 'import { a } from "//cdn.test/a.js";'),
            ("lib/a.js", 'await import("https://cdn.test/a");'),
            ("lib/a.js", 'import { a } from "./not-there.js";'),
            ("a.html", '<script src="https://cdn.test/a"></script>'),
            ("a.html", "<script>run()</script>"),
            ("a.html", '<link rel="stylesheet" href="https://cdn.test/a" />'),
            ("a.css", "a { background: url(not-there.png); }"),
        ]:
            with self.subTest(name=name, text=text):
                self.assertNotEqual(faults({**good, name: text.encode()}), [])

    def test_it_is_found_however_it_is_written(self):
        good = of("firefox", extension.files())
        text_as_code = "code from text"
        elsewhere = "a script from elsewhere"
        inside = "a script in the page itself"
        attribute = "a script in an attribute"
        for name, text, fault in [
            ("lib/a.js", 'Function("run()")()', text_as_code),
            ("lib/a.js", 'window.Function ("run()")', text_as_code),
            ("lib/a.js", "new  Function(text)", text_as_code),
            ("lib/a.js", "new Function", text_as_code),
            ("lib/a.js", 'setTimeout ("run()", 1)', text_as_code),
            ("lib/a.js", "setInterval\n(\n`run()`, 1)", text_as_code),
            ("lib/a.js", 'importScripts("https://cdn.test/a.js")', elsewhere),
            ("lib/a.js", 'importScripts ( "//cdn.test/a")', elsewhere),
            ("lib/a.js", 'importScripts("../popup.js", "https://cdn.test/a")', elsewhere),
            ("lib/a.js", 'await import ("https://cdn.test/a")', elsewhere),
            ("lib/a.js", 'script.src = "https://cdn.test/a"', elsewhere),
            ("a.html", "<script src=https://cdn.test/a.js></script>", elsewhere),
            ("a.html", "<script src = //cdn.test/a></script>", elsewhere),
            ("a.html", "<SCRIPT SRC='https://cdn.test/a'></SCRIPT>", elsewhere),
            ("a.html", "<link rel=stylesheet href=https://cdn.test/a>", elsewhere),
            ("a.html", "<SCRIPT >run()</SCRIPT>", inside),
            ("a.html", "<script data-src=popup.js>run()</script>", inside),
            ("a.html", '<body onload="run()">', attribute),
            ("a.html", "<body onload=run()>", attribute),
            ("a.html", "<img src='popup.js'onerror = 'run()'>", attribute),
            ("a.html", '<a title="a > b"\n onClick="run()">', attribute),
            ("icons/a.svg", '<svg onload="run()"></svg>', attribute),
            ("a.html", "<script src=gone.js></script>", "a.html names gone.js"),
            ("a.html", '<img src="gone.webp">', "a.html names gone.webp"),
            ("a.html", "<img src=gone.webp>", "a.html names gone.webp"),
            ("a.html", "<a href='gone'>", "a.html names gone"),
            ("lib/a.js", 'image.src = "../gone.webp"', "lib/a.js names gone.webp"),
        ]:
            with self.subTest(name=name, text=text):
                found = faults({**good, name: text.encode()})
                expected = fault if " names " in fault else "%s has %s" % (name, fault)
                self.assertIn(expected, found)

    def test_what_only_looks_like_it_is_not_taken_for_it(self):
        good = of("firefox", extension.files())
        for name, text in [
            ("lib/a.js", "const isFunction = (one) => one; isFunction(1); function (a) {}"),
            ("lib/a.js", "setTimeout(run, 1); setTimeout (() => run(\"a\"), 1)"),
            ("lib/a.js", 'import { open } from "../popup.js"; // from https://a.test/'),
            ("lib/a.js", 'element.onclick = run; const only = "a"'),
            ("a.html", "<script src=popup.js defer></script>"),
            ("a.html", '<a title=" onclick=run() " href="#top">on = off</a>'),
            ("a.html", '<a href="popup.html?a=1#b" data-online="1">one</a>'),
        ]:
            with self.subTest(name=name, text=text):
                self.assertEqual(faults({**good, name: text.encode()}), [])

    def test_a_manifest_names_files_of_any_kind(self):
        good = of("firefox", extension.files())
        manifest = json.loads(good["manifest.json"])

        def found(**more):
            return faults({**good, "manifest.json": json.dumps({**manifest, **more}).encode()})

        for more in [
            {"options_ui": {"page": "gone/options.htm"}},
            {"web_accessible_resources": [{"resources": ["gone/a.webp"], "matches": ["<all_urls>"]}]},
            {"declarative_net_request": {"rule_resources": [{"id": "a.b", "path": "gone/x.json"}]}},
            {"devtools_page": "gone/with a space.xhtml"},
            {"storage": {"managed_schema": "gone/7.js"}},
        ]:
            with self.subTest(more=more):
                (name,) = of_manifest(more)
                self.assertTrue(name.startswith("gone/"))
                self.assertEqual(found(**more), ["manifest.json names %s" % name])
        for more in [
            {"version": "1.2.3.4", "version_name": "1.2b3", "minimum_chrome_version": "112.0"},
            {"browser_specific_settings": {"gecko": {"id": "a@b.test", "strict_min_version": "140.0a1"}}},
            {"web_accessible_resources": [{"resources": ["content/*.js"], "matches": ["*://*.a.test/*"]}]},
            {"homepage_url": "https://a.test/b.html", "description": "Made with Node.js"},
        ]:
            with self.subTest(more=more):
                self.assertEqual(found(**more), [])

    def test_firefox_gets_the_keys_it_asks_for(self):
        def manifest(**changes):
            made = json.loads(extension.manifest_for_firefox())
            gecko = made["browser_specific_settings"]["gecko"]
            gecko.update(changes)
            return made

        self.assertEqual(faults_for_firefox(manifest()), [])
        for key, value, fault in [
            ("id", "allmedia", "id"),
            ("strict_min_version", "128.0", "strict_min_version"),
            ("strict_min_version", "*", "strict_min_version"),
            ("data_collection_permissions", {}, "required"),
            ("data_collection_permissions", {"required": ["cookies"]}, "required"),
            ("data_collection_permissions", {"required": ["none", "searchTerms"]}, "required"),
            ("data_collection_permissions", {"required": ["technicalAndInteraction"]}, "required"),
            ("data_collection_permissions", {"required": ["none"], "optional": ["none"]}, "optional"),
        ]:
            with self.subTest(key=key, value=value):
                self.assertEqual(faults_for_firefox(manifest(**{key: value})), [fault])

    def test_two_runs_give_the_same_archives(self):
        script = os.path.join(extension.HERE, "extension.py")
        runs = []
        for zone in ("UTC", "Asia/Tokyo"):
            folder = os.path.join(self.folder(), "new", "folder")
            subprocess.run(
                [sys.executable, script, "--zip", folder], check=True, env={**os.environ, "TZ": zone}
            )
            runs.append(digests(folder))
        number = json.loads(extension.read("manifest.json"))["version"]
        names = {"allmedia-%s-%s.zip" % (kind, number) for kind in ("chromium", "firefox")}
        self.assertEqual(set(runs[0]), names)
        self.assertEqual(runs[0], runs[1])

    def test_an_archive_has_what_the_folder_has(self):
        for name, data in extension.archives().items():
            kind = name.split("-")[1]
            self.assertEqual(unpacked(data), of(kind, extension.files()))
            with zipfile.ZipFile(io.BytesIO(data)) as archive:
                self.assertIsNone(archive.testzip())
                entries = archive.infolist()
            names = [entry.filename for entry in entries]
            self.assertEqual(names, sorted(names))
            self.assertIn("manifest.json", names)
            for entry in entries:
                self.assertEqual(entry.date_time, (1980, 1, 1, 0, 0, 0))
                self.assertEqual((entry.create_system, entry.external_attr >> 16), (3, 0o100644))

    def test_the_version_is_that_of_the_app(self):
        cargo = os.path.join(self.folder(), "Cargo.toml")
        number = extension.version()
        for text in [
            '[workspace.package]\nversion = "%s.1"\n' % number,
            '[workspace.package]\n\n[other]\nversion = "%s"\n' % number,
        ]:
            with open(cargo, "w", encoding="utf-8") as file:
                file.write(text)
            with mock.patch.object(extension, "WORKSPACE", cargo), self.assertRaises(SystemExit):
                extension.archives()

    def test_the_program_writes_them(self):
        folder = os.path.join(self.folder(), "new", "folder")
        script = os.path.join(extension.HERE, "extension.py")
        subprocess.run([sys.executable, script, folder], check=True)
        self.assertEqual(written(folder), extension.files())

    def test_it_says_how_to_call_it(self):
        script = os.path.join(extension.HERE, "extension.py")
        for words in ([], ["--zip"], ["--zap", "a"], ["--zip", "a", "b"], ["--zap"]):
            run = subprocess.run([sys.executable, script, *words], capture_output=True, text=True)
            self.assertEqual((words, run.returncode), (words, 1))
            self.assertIn("--zip <folder>", run.stderr)

    def test_the_app_looks_for_these_folders(self):
        path = "apps/allmedia-desktop/src/browsers/folder.rs"
        with open(os.path.join(extension.HERE, "..", path), encoding="utf-8") as file:
            code = file.read()
        for name in ('"chromium"', '"firefox"', '"browser-extension"'):
            self.assertIn(name, code)
        self.assertIn('"../Resources/browser-extension"', code)


if __name__ == "__main__":
    unittest.main()
