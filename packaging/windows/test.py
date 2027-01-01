#!/usr/bin/env python3
"""Checks what can be checked of the Windows installer without Windows:

    python3 packaging/windows/test.py

WiX and PowerShell are not here, so none of it runs. This reads the sources as
WiX will get them, the icon, and the script. It ends with a list of broken
copies, each of which has to be found out.
Needs Python 3.9, nothing else.
"""

import os
import re
import struct
import subprocess
import sys
import tempfile
import unittest
import uuid
import zlib
from unittest import mock
from xml.etree import ElementTree

sys.dont_write_bytecode = True
import sources  # noqa: E402

HERE = sources.HERE
ROOT = sources.ROOT
SPACE = "{http://wixtoolset.org/schemas/v4/wxs}"

# Windows knows the installed app by this. Another one, and a new version is
# installed beside the old one. It must never change.
UPGRADE_CODE = "50D7EFD5-4CA7-451B-B363-763BCB5D7BE3"

# And it knows each component by one of these. A new component gets a new one
# (uuid.uuid4()) and a line in here. From the first release on none of them
# changes, and none is used again for something else.
GUIDS = {
    "App": "9BC81260-F20B-4BFD-A78F-A2CC0BB7664A",
    "Capabilities": "A3BD910A-9D38-492D-B9D7-F6699853D695",
    "Chromium": "1FB7EEF1-73A4-43BC-84AE-2EFC6B5753D5",
    "ChromiumContent": "DA001F19-9546-46CA-9C6B-5822CCFDA662",
    "ChromiumIcons": "36A44021-1532-465B-BD36-B585726BC8C2",
    "ChromiumLib": "211661A6-4851-4661-83CE-FFA3BF643913",
    "Firefox": "04313B34-8B39-48CF-B0CB-9694190E8212",
    "FirefoxContent": "9A315056-4C58-4D75-96FA-8EC6A206B486",
    "FirefoxIcons": "FC150E64-ED7B-4121-90D6-32AF844B88AF",
    "FirefoxLib": "0DD41902-6043-4D3C-BB9D-C4E4139404CD",
    "Licences": "AFA0DB3A-52AD-4CBA-8772-AA157310B1E7",
    "NativeHost": "D81CAA13-F69D-44B1-B79D-2D4A7B556ABD",
    "OpensAllmedia": "62C3977D-E5CA-46B1-90A2-980502DF9978",
    "OpensMagnet": "4811AA91-502C-49D3-BE8C-42584208320D",
    "OpensTorrent": "791BDFB6-1D61-4EB9-8655-9FBEE13A9C30",
}

# The elements and attributes in use, as the pages of WiX's schema have them:
# https://docs.firegiant.com/wix/schema/wxs/ (read on 2026-12-26, and what
# starts the app on 2027-01-01). First those that have to be there, then the
# others.
SCHEMA = {
    "Wix": ("", ""),
    "Fragment": ("", ""),
    "Package": (
        "Name Manufacturer Version UpgradeCode",
        "Scope InstallerVersion Language Compressed",
    ),
    "MajorUpgrade": ("DowngradeErrorMessage", "Schedule AllowSameVersionUpgrades"),
    "MediaTemplate": ("", "EmbedCab"),
    "Icon": ("Id SourceFile", ""),
    "Property": ("Id", "Value Secure"),
    "RegistrySearch": ("Root Key Type", "Id Name"),
    "StandardDirectory": ("Id", ""),
    "Directory": ("Id Name", ""),
    "Feature": ("Id Level", "Title"),
    "ComponentRef": ("Id", ""),
    "ComponentGroup": ("Id", ""),
    "ComponentGroupRef": ("Id", ""),
    "Component": ("Id Directory Guid", ""),
    "File": ("Id Source", ""),
    "RegistryValue": ("Root Key Type Value", "Name KeyPath"),
    "RemoveFolder": ("Id Directory On", ""),
    "Shortcut": ("Id Directory Name Target WorkingDirectory", "Icon Description"),
    "ShortcutProperty": ("Key Value", ""),
    "SetProperty": ("Id Value Before Sequence", "Condition"),
    "CustomAction": (
        "Id Return",
        "BinaryRef DllEntry Execute Impersonate FileRef ExeCommand",
    ),
    "InstallExecuteSequence": ("", ""),
    "Custom": ("Action Condition", "Before After"),
}
CHOICES = {
    ("Package", "Scope"): "perUser",
    ("Package", "Compressed"): "yes",
    ("MajorUpgrade", "Schedule"): "afterInstallInitialize",
    ("MajorUpgrade", "AllowSameVersionUpgrades"): "yes",
    ("MediaTemplate", "EmbedCab"): "yes",
    ("StandardDirectory", "Id"): "LocalAppDataFolder ProgramMenuFolder",
    ("RegistryValue", "Root"): "HKCU",
    ("RegistryValue", "Type"): "string integer",
    ("RegistryValue", "KeyPath"): "yes",
    ("RemoveFolder", "On"): "uninstall",
    ("SetProperty", "Sequence"): "execute",
    ("CustomAction", "Execute"): "deferred",
    ("CustomAction", "Impersonate"): "yes",
    ("CustomAction", "Return"): "ignore asyncNoWait",
    ("Property", "Secure"): "yes",
    ("RegistrySearch", "Root"): "HKCU",
    ("RegistrySearch", "Type"): "raw",
}

# What Windows wants at least, and what it takes at 125 %, 250 % and 400 %.
ICON_SIZES = [16, 20, 24, 32, 40, 48, 64, 256]


class Wrong(Exception):
    """What is not right, in one sentence."""


def need(right, sentence, *words):
    if not right:
        raise Wrong(sentence % words)


def listed(name, script):
    """The names in one of the lists of package.ps1."""
    found = re.findall(r"^\$%s = @\((.*?)\)$" % name, script, re.M | re.S)
    need(len(found) == 1, "package.ps1 has no list $%s", name)
    return re.findall(r"'([^']+)'", found[0])


def installed():
    """The files that package.ps1 puts into the installer."""
    return listed("Installed", script())


def programs_of(package):
    """The programs that cargo builds from one of the apps."""
    manifest = sources.read(ROOT, "apps", package, "Cargo.toml")
    named = re.findall(r'^\[\[bin\]\]\nname = "(.+)"$', manifest, re.M)
    return named or re.findall(r'^\[package\]\nname = "(.+)"$', manifest, re.M)


def check_sources(files, names):
    """Everything about the sources that WiX gets, `files`, for an installer
    with the files `names`."""
    tree = []
    for file, text in sorted(files.items()):
        need("$(" not in text, "%s has a $(name) that nobody filled in", file)
        try:
            top = ElementTree.fromstring(text)
        except ElementTree.ParseError as error:
            raise Wrong("%s is not well-formed: %s" % (file, error))
        need(top.tag == SPACE + "Wix", "%s is not for WiX 4 and later", file)
        tree += top.iter()
    check_schema(tree)

    def all_of(kind):
        return [element for element in tree if element.tag == SPACE + kind]

    ids = {}
    for element in tree:
        kind = element.tag[len(SPACE) :]
        if "Id" in element.attrib and not kind.endswith("Ref"):
            same = ids.setdefault(kind, set())
            name = element.get("Id")
            need(name not in same, "two of %s have the Id %s", kind, name)
            need(
                re.fullmatch(r"[A-Za-z_][\w.]{0,54}", name), "%s is no Id for WiX", name
            )
            same.add(name)

    # Whatever is named is there.
    folders = ids["Directory"] | ids["StandardDirectory"]
    for kind, attribute, there in [
        ("ComponentRef", "Id", ids["Component"]),
        ("ComponentGroupRef", "Id", ids.get("ComponentGroup", set())),
        ("Component", "Directory", folders),
        ("RemoveFolder", "Directory", folders),
        ("Shortcut", "Directory", folders),
        ("Shortcut", "WorkingDirectory", folders),
        ("Shortcut", "Icon", ids["Icon"]),
        ("SetProperty", "Before", ids["CustomAction"]),
        ("Custom", "Action", ids["CustomAction"]),
        ("CustomAction", "FileRef", ids["File"]),
    ]:
        for element in all_of(kind):
            name = element.get(attribute)
            need(
                name is None or name in there,
                "%s names %s, which is not there",
                kind,
                name,
            )

    # And whatever is there is named: WiX leaves out the rest without a word.
    used = {e.get("Id") for e in all_of("ComponentRef")}
    for group in all_of("ComponentGroup"):
        if group.get("Id") in {e.get("Id") for e in all_of("ComponentGroupRef")}:
            used |= {e.get("Id") for e in group}
    left_out = ids["Component"] - used
    need(not left_out, "no feature has the component %s", sorted(left_out))

    check_guids(all_of("Package"), all_of("Component"))
    check_files(tree, names)
    check_registry(all_of("RegistryValue"))
    check_components(all_of("Component"), all_of("RemoveFolder"), ids["Directory"])
    actions, at = all_of("CustomAction"), all_of("Custom")
    check_browsers(
        all_of("SetProperty"),
        [action for action in actions if action.get("Id") != "StartApp"],
        [step for step in at if step.get("Action") != "StartApp"],
    )
    check_start(tree)

    version = all_of("Package")[0].get("Version")
    need(re.fullmatch(r"\d+\.\d+\.\d+", version), "%s is not three numbers", version)
    need(
        sources.facts()[0].startswith(version),
        "%s is not the version of the workspace",
        version,
    )
    return tree


def check_schema(tree):
    for element in tree:
        kind = element.tag[len(SPACE) :]
        need(kind in SCHEMA, "%s is not an element that was looked up", kind)
        must, may = (set(names.split()) for names in SCHEMA[kind])
        has = set(element.attrib)
        need(must <= has, "%s has no %s", kind, sorted(must - has))
        need(has <= must | may, "%s has the unknown %s", kind, sorted(has - must - may))
        need(not (element.text or "").strip(), "%s has text in it", kind)
        need(not (element.tail or "").strip(), "there is text after a %s", kind)
        for name, value in element.attrib.items():
            allowed = CHOICES.get((kind, name))
            need(
                allowed is None or value in allowed.split(),
                "%s of %s is %s, and not %s",
                name,
                kind,
                value,
                allowed,
            )


def check_guids(packages, components):
    need(len(packages) == 1, "there has to be one Package")
    guids = [packages[0].get("UpgradeCode")] + [c.get("Guid") for c in components]
    for guid in guids:
        need(
            re.fullmatch(r"[0-9A-F]{8}(-[0-9A-F]{4}){3}-[0-9A-F]{12}", guid),
            "%s is no GUID",
            guid,
        )
        need(uuid.UUID(guid).version == 4, "%s was not made as a random GUID", guid)
        need(guids.count(guid) == 1, "the GUID %s is there twice", guid)
    need(guids[0] == UPGRADE_CODE, "the UpgradeCode has changed")
    for component in components:
        name = component.get("Id")
        need(name in GUIDS, "the GUID of %s is not written down in test.py", name)
        need(component.get("Guid") == GUIDS[name], "the GUID of %s has changed", name)


def check_files(tree, names):
    """That the installer takes the files that package.ps1 makes, and only
    speaks of those."""
    taken = [
        element.get("Source") or element.get("SourceFile")
        for element in tree
        if element.tag in (SPACE + "File", SPACE + "Icon")
    ]
    # A folder counts as one, and what is in it is what extension.py makes.
    shown = [name for name in taken if name.startswith("browser-extension\\")]
    made = {name.replace("/", "\\") for name in sources.extension.files()}
    for name in taken:
        need(taken.count(name) == 1, "%s is taken twice", name)
        need(
            name.split("\\")[0] in names if name in shown else name in names,
            "package.ps1 does not make %s",
            name,
        )
    for name in names:
        need(
            name in taken or shown and name == "browser-extension",
            "package.ps1 makes %s, and nothing takes it",
            name,
        )
    for name in shown:
        need(name.split("\\", 1)[1] in made, "extension.py does not make %s", name)
    need(len(shown) == len(made), "%d files are left out", len(made) - len(shown))
    for element in tree:
        for value in element.attrib.values():
            for name in re.findall(r"\[AppFolder\]([\w.-]*)", value):
                need(name in taken, "%s is not in the folder of the app", name)


def check_registry(values):
    """That nothing is taken from another program: the app writes to keys of
    its own, that of its own links among them, and adds itself to the two lists
    that Windows has for that."""
    for value in values:
        key, name = value.get("Key"), value.get("Name")
        own = re.match(
            r"Software\\(AllMediaDownloader|Classes\\(AllMediaDownloader\.\w+|allmedia))(\\|$)",
            key,
        )
        listed = (key, name) in [
            (r"Software\RegisteredApplications", "All Media Downloader"),
            (r"Software\Classes\.torrent\OpenWithProgids", "AllMediaDownloader.torrent"),
        ]
        need(own or listed, "%s in %s may belong to another program", name, key)
    places = [(v.get("Key").lower(), (v.get("Name") or "").lower()) for v in values]
    for place in places:
        need(places.count(place) == 1, "%s is written twice", place)


def check_components(components, removed, folders):
    """The rules of Windows Installer for a user's own folders: ICE38, ICE64."""
    for component in components:
        keys = [part for part in component if part.get("KeyPath") == "yes"]
        need(
            len(keys) == 1 and keys[0].tag == SPACE + "RegistryValue",
            "the component %s needs one RegistryValue as its KeyPath",
            component.get("Id"),
        )
    gone = {folder.get("Directory") for folder in removed}
    need(folders <= gone, "%s would stay", sorted(folders - gone))


def check_browsers(lines, actions, steps):
    """That the native host is called for every browser it knows, when the app
    goes for good. Each call is a line to run, an action that runs it, and the
    step at which that happens."""
    host = sources.read(ROOT, "apps/allmedia-native-host/src/manifest.rs")
    browsers = re.findall(r'"(\w+)" => Self::', host)
    need(len(browsers) == 4, "the native host knows %d browsers, not 4", len(browsers))
    run = '"[AppFolder]allmedia-native-host.exe" uninstall --browser '
    expected = {"Forget" + name.capitalize(): run + name for name in browsers}
    for kind, names in [
        ("SetProperty", [line.get("Id") for line in lines]),
        ("CustomAction", [action.get("Id") for action in actions]),
        ("Custom", [step.get("Action") for step in steps]),
    ]:
        for name in expected:
            need(names.count(name) == 1, "there has to be one %s %s", kind, name)
        need(len(names) == len(expected), "a %s is for no browser", kind)
    for line in lines:
        name, value = line.get("Id"), line.get("Value")
        need(value == expected[name], "%s runs %s", name, value)
        need(line.get("Before") == name, "%s gets its line too late", name)
    end = 'REMOVE="ALL" AND NOT UPGRADINGPRODUCTCODE'
    for step in lines + steps:
        name = step.get("Id") or step.get("Action")
        need(step.get("Condition") == end, "%s runs at another time", name)
    for step in steps:
        # Later there is no program to ask.
        early = step.get("Before") == "RemoveFiles"
        need(early, "%s runs too late", step.get("Action"))


def check_start(tree):
    """That the new version starts after an update that the app has begun, and
    after nothing else."""

    def one(kind, attribute, value):
        found = [
            e for e in tree if e.tag == SPACE + kind and e.get(attribute) == value
        ]
        need(len(found) == 1, "there has to be one %s %s", kind, value)
        return found[0]

    action, step = one("CustomAction", "Id", "StartApp"), one("Custom", "Action", "StartApp")
    program = one("File", "Id", action.get("FileRef"))
    need(program.get("Source") == "allmedia.exe", "StartApp starts another program")
    need(action.get("ExeCommand") == "", "StartApp gives the app something to do")
    # A later one would be a part of the installation, which waits for its end.
    need(action.get("Return") == "asyncNoWait", "the installer waits for the app")
    need("Execute" not in action.attrib, "StartApp is a part of the installation")
    need(step.get("After") == "InstallFinalize", "StartApp runs before all is in place")
    asked = 'STARTAFTER AND NOT REMOVE="ALL"'
    need(step.get("Condition") == asked, "StartApp runs at another time")

    note = one("Property", "Id", "STARTAFTER")
    need("Value" not in note.attrib, "STARTAFTER is there without the app")
    need(note.get("Secure") == "yes", "STARTAFTER may not reach the installation")
    need([e.tag for e in note] == [SPACE + "RegistrySearch"], "nobody looks for STARTAFTER")
    exchange = sources.read(ROOT, "apps/allmedia-desktop/src/updates/exchange.rs")
    written = [
        re.findall(r'const %s: &str = r?"(.+)";' % name, exchange)
        for name in ("KEY", "VALUE")
    ]
    read = [[note[0].get(name)] for name in ("Key", "Name")]
    need(read == written, "the app writes %s, and the installer reads %s", written, read)


def pictures(icon):
    """The PNGs of an icon file by their sizes, as its list has them."""
    zero, kind, count = struct.unpack_from("<HHH", icon)
    need((zero, kind) == (0, 1), "this is not an icon file")
    found, end = {}, 6 + 16 * count
    for number in range(count):
        width, height, colours, zero, planes, bits, length, offset = struct.unpack_from(
            "<BBBBHHII", icon, 6 + 16 * number
        )
        width, height = width or 256, height or 256
        need(width == height, "an icon is not square")
        need((colours, zero, planes, bits) == (0, 0, 1, 32), "an icon has odd colours")
        need(offset == end, "there is a gap in the icon file, or an overlap")
        end = offset + length
        picture = icon[offset:end]
        need(len(picture) == length, "the icon file is cut off")
        need(picture[:8] == b"\x89PNG\r\n\x1a\n", "an icon is not a PNG")
        need(
            struct.unpack_from(">4sIIBBBBB", picture, 12)
            == (b"IHDR", width, height, 8, 6, 0, 0, 0),
            "the PNG listed with %d px is of another size or kind",
            width,
        )
        need(width not in found, "%d px is there twice", width)
        found[width] = picture
    need(end == len(icon), "there is something behind the pictures of the icon")
    return found


def check_icon(icon):
    found = pictures(icon)
    for size in ICON_SIZES:
        need(size in found, "the icon has no picture with %d px", size)
    need(sorted(found) == ICON_SIZES, "the icon has sizes that nobody asked for")
    return found


def pixels(picture):
    """The rows of one of our PNGs, each after its 0."""
    length = struct.unpack_from(">I", picture, 33)[0]
    return zlib.decompress(picture[41 : 41 + length])


def without_strings(script):
    """`script` without its comments and with nothing left in its strings but
    what it runs in them, so that its brackets can be counted."""
    code, at = [], 0

    def expression(start):
        """The end of a $( ... ) that begins at `start`."""
        depth, at = 0, start + 1
        while True:
            if script[at] == "'":
                at = script.index("'", at + 1)
            elif script[at] in "()":
                depth += 1 if script[at] == "(" else -1
                if not depth:
                    return at + 1
            at += 1

    while at < len(script):
        sign = script[at]
        if sign == "#" and (at == 0 or script[at - 1].isspace()):
            at = script.index("\n", at)
        elif sign == "'":
            at = script.index("'", at + 1) + 1
            code.append("''")
        elif sign == '"':
            line = script.count("\n", 0, at) + 1
            at += 1
            while script[at] != '"':
                need(script[at] != "\n", "a string in line %d has no end", line)
                if script.startswith("$(", at):
                    end = expression(at)
                    code.append(script[at:end])
                    at = end
                else:
                    at += 1
            at += 1
            code.append('""')
        else:
            code.append(sign)
            at += 1
    return "".join(code)


def check_script(script):
    for number, line in enumerate(script.split("\n"), 1):
        need("\t" not in line, "line %d has a tab", number)
        need(line.isascii(), "line %d has a sign that is not plain ASCII", number)
        need(line == line.rstrip(), "line %d ends with blanks", number)
        # "$name: " is not what it looks like. PowerShell takes the colon for
        # a part of the name.
        need(
            not re.search(r"\$(?!env:|global:)\w+:", line),
            'line %d has a ":" right behind a variable',
            number,
        )
    code = without_strings(script)
    open_ones = []
    for sign in code:
        if sign in "([{":
            open_ones.append(")]}"["([{".index(sign)])
        elif sign in ")]}":
            need(open_ones and open_ones.pop() == sign, "a %s closes nothing", sign)
    need(not open_ones, "%s is missing at the end", open_ones)

    # To PowerShell $Files and $files are one variable.
    names = set(re.findall(r"[$@](\w+)", code))
    lower = [name.lower() for name in names]
    for name in names:
        need(lower.count(name.lower()) == 1, "$%s is written in two ways", name)

    # The programs are those that the packages it builds are known to have, and
    # all of them go into the installer.
    programs = listed("Programs", script)
    packages = re.findall(r" -p ([\w-]+)", script)
    built = [name for package in packages for name in programs_of(package)]
    need(sorted(built) == sorted(programs), "cargo builds %s, not %s", built, programs)
    taken = [name for name in listed("Installed", script) if name.endswith(".exe")]
    need(
        sorted(taken) == sorted(name + ".exe" for name in programs),
        "the installer takes %s, and the programs are %s",
        taken,
        programs,
    )

    # What it names in the repository is there.
    paths = set(re.findall(r"packaging\\[\w.\\-]+\w", script))
    need(len(paths) > 3, "no paths were found in the script")
    for path in paths:
        there = os.path.join(ROOT, *path.split("\\"))
        need(os.path.isfile(there), "there is no %s", path)


def script():
    return sources.read(HERE, "package.ps1")


def steps():
    """The owner's steps in the README, by their numbers."""
    owner = sources.read(HERE, "README.md").split("\n## The owner's steps\n")[1]
    parts = re.split(r"(?m)^(\d+)\. ", owner.split("\n## ")[0])
    return dict(zip(map(int, parts[1::2]), parts[2::2]))


def icon():
    with open(os.path.join(HERE, "icon", "AllMedia.ico"), "rb") as file:
        return file.read()


class Sources(unittest.TestCase):
    """What WiX gets."""

    def setUp(self):
        self.parts = sources.parts()
        _, self.plain = sources.sources([])
        _, self.full = sources.sources(self.parts)

    def test_every_choice_of_parts_is_right(self):
        for count in range(2 ** len(self.parts)):
            opens = [p for n, p in enumerate(self.parts) if count >> n & 1]
            with self.subTest(opens=opens):
                _, files = sources.sources(opens)
                check_sources(files, installed())

    def test_both_programs_are_in_one_folder(self):
        tree = check_sources(self.plain, installed())
        folders = {
            file.get("Source"): component.get("Directory")
            for component in tree
            if component.tag == SPACE + "Component"
            for file in component
            if file.tag == SPACE + "File"
        }
        self.assertEqual(folders["allmedia.exe"], "AppFolder")
        self.assertEqual(folders["allmedia-native-host.exe"], "AppFolder")

    def test_the_extension_is_laid_out_as_extension_py_writes_it(self):
        tree = check_sources(self.plain, installed())
        above = {e: folder for folder in tree for e in folder}
        paths = {}
        for folder in tree:
            if folder.tag == SPACE + "Directory":
                path, at = [], folder
                while at.get("Id") != "AppFolder" and at.tag == SPACE + "Directory":
                    path.insert(0, at.get("Name"))
                    at = above[at]
                paths[folder.get("Id")] = "\\".join(path)
        files = [e for e in tree if e.tag == SPACE + "File"]
        shown = [e for e in files if above[e].get("Directory") != "AppFolder"]
        self.assertEqual(len(shown), len(sources.extension.files()))
        for file in shown:
            folder = paths[above[file].get("Directory")]
            self.assertEqual(file.get("Source").rpartition("\\")[0], folder)

    def test_a_new_folder_of_the_extension_stops_it(self):
        files = {**sources.extension.files(), "firefox/_locales/en.json": b""}
        with mock.patch.object(sources.extension, "files", lambda: files):
            with self.assertRaisesRegex(sources.Problem, "files for Firefox_locales, and"):
                sources.sources([])

    def test_notifications_get_the_id_of_the_app(self):
        tree = check_sources(self.plain, installed())
        (shortcut,) = [e for e in tree if e.tag == SPACE + "Shortcut"]
        self.assertEqual(shortcut.get("Directory"), "ProgramMenuFolder")
        (told,) = shortcut
        self.assertEqual(told.get("Key"), "System.AppUserModel.ID")
        main = sources.read(ROOT, "apps/allmedia-desktop/src/main.rs")
        self.assertIn('const APP_ID: &str = "%s";' % told.get("Value"), main)
        # Windows takes up to 128 letters without blanks.
        self.assertRegex(told.get("Value"), r"^\S{1,128}$")

    def test_the_users_data_is_not_touched(self):
        for text in self.full.values():
            self.assertNotRegex(text, r"\bAppDataFolder|RemoveFile\b|RemoveRegistry")

    def test_the_parts_are_on(self):
        (opens,) = re.findall(r"(?m)^\$Opens = '(.*)'$", script())
        self.assertCountEqual(opens.split(), self.parts)
        # The same on every system.
        for path in ("macos/package.sh", "linux/package.sh"):
            others = re.findall(
                r"(?m)^OPENS=\$\{OPENS-(.*)\}$", sources.read(ROOT, "packaging", path)
            )
            self.assertEqual(others, [opens], path)

    def test_without_them_nothing_of_them_is_left(self):
        # package.ps1 leaves out this word, so the parts are none.
        self.assertIn("$_ -ne 'none'", script())
        self.assertNotIn("none", self.parts)
        self.assertEqual(list(self.plain), ["allmedia.wxs", "extension.wxs"])
        for word in (
            "magnet", "OpenWith", "RegisteredApplications", "Capabilities", "Classes",
            "URL Protocol", ".torrent",
        ):  # fmt: skip
            self.assertNotIn(word, self.plain["allmedia.wxs"])

    def test_each_part_has_a_file_of_its_own(self):
        files = {"allmedia.wxs", "extension.wxs", "capabilities.wxs"}
        files |= {"opens-%s.wxs" % part for part in ("allmedia", "magnet", "torrent")}
        self.assertEqual(set(self.full), files)
        self.assertIn("<Package ", self.full["allmedia.wxs"])

    def test_a_part_that_is_on_is_in_the_installer(self):
        def values(opens):
            _, files = sources.sources(opens)
            return {
                (e.get("Key"), e.get("Name")): e.get("Value")
                for e in check_sources(files, installed())
                if e.tag == SPACE + "RegistryValue"
            }

        plain = values([])
        classes = "Software\\Classes\\"
        own = "Software\\AllMediaDownloader\\Capabilities"
        run = '"[AppFolder]allmedia.exe" "%1"'
        listed = {
            (own, "ApplicationName"): "All Media Downloader",
            (own, "ApplicationDescription"): "Downloads files, videos and torrents.",
            ("Software\\RegisteredApplications", "All Media Downloader"): own,
        }
        icon = classes + "AllMediaDownloader.torrent\\DefaultIcon"
        for part, kind, name, more in [
            ("magnet", "Magnet link", "magnet", {}),
            (
                "allmedia",
                "All Media Downloader link",
                "allmedia",
                # The scheme itself, which is ours.
                {
                    (classes + "allmedia", None): "All Media Downloader link",
                    (classes + "allmedia", "URL Protocol"): "",
                    (classes + "allmedia\\shell\\open\\command", None): run,
                },
            ),
            (
                "torrent",
                "Torrent file",
                ".torrent",
                {
                    (icon, None): '"[AppFolder]allmedia.exe",0',
                    (
                        classes + ".torrent\\OpenWithProgids",
                        "AllMediaDownloader.torrent",
                    ): "",
                },
            ),
        ]:
            with self.subTest(part=part):
                program = "AllMediaDownloader." + part
                command = classes + program + "\\shell\\open\\command"
                link = part != "torrent"
                expected = {
                    **listed,
                    **more,
                    (classes + program, None): kind,
                    (command, None): run,
                    (
                        own + ("\\UrlAssociations" if link else "\\FileAssociations"),
                        name,
                    ): program,
                }
                if link:
                    expected[(classes + program, "URL Protocol")] = ""
                changed = values([part])
                self.assertEqual(changed.items() - plain.items(), expected.items())
                self.assertLessEqual(plain.items(), changed.items())

    def test_the_program_writes_them(self):
        with tempfile.TemporaryDirectory() as folder:
            done = subprocess.run(
                [sys.executable, os.path.join(HERE, "sources.py"), folder, "magnet"],
                stdout=subprocess.PIPE, encoding="utf-8", check=True,
            )  # fmt: skip
            self.assertEqual(done.stdout.strip(), sources.facts()[0])
            _, files = sources.sources(["magnet"])
            self.assertCountEqual(os.listdir(folder), files)
            for name, text in files.items():
                self.assertEqual(sources.read(folder, name), text)

    def test_a_part_that_is_not_there_stops_it(self):
        with self.assertRaisesRegex(sources.Problem, "no part ftp, only allmedia, magnet"):
            sources.sources(["magnet", "ftp"])

    def test_versions(self):
        for version, short in [
            ("0.1.0", "0.1.0"),
            ("1.0.0-beta.2", "1.0.0"),
            ("255.255.65535+7", "255.255.65535"),
        ]:
            self.assertEqual(sources.msi_version(version), short)
        for version in ("1.0", "1.0.0.1", "v1.0.0", "256.0.0", "1.256.0", "1.0.65536"):
            with self.assertRaises(sources.Problem):
                sources.msi_version(version)


class Icon(unittest.TestCase):
    def test_it_is_made_of_the_pngs(self):
        for size, picture in check_icon(icon()).items():
            with open(os.path.join(HERE, "icon", "png", "%d.png" % size), "rb") as file:
                self.assertEqual(file.read(), picture)

    def test_it_is_what_the_script_draws(self):
        # Pixel by pixel: another zlib may pack them in another way.
        sys.path.insert(0, os.path.join(HERE, "icon"))
        import make

        self.assertEqual(sorted(make.MARKS), ICON_SIZES)
        for size, picture in check_icon(icon()).items():
            self.assertEqual(pixels(picture), pixels(make.png(make.draw(size))))


class Script(unittest.TestCase):
    def test_package_ps1(self):
        check_script(script())

    def test_the_readme_has_the_same_wix(self):
        (version,) = re.findall(r"(?m)^\$WixVersion = '(.+)'$", script())
        self.assertIn("wix --version %s\n" % version, steps()[2])
        self.assertIn("WixToolset.Util.wixext/%s\n" % version, steps()[2])

    def test_what_it_says_to_do_is_in_the_readme(self):
        # Without its licence accepted WiX does nothing, so the first question
        # to it is where that shows.
        before = script().split("Write-Step 'The sources of the installer'")[0]
        self.assertIn("-match 'WIX7015'", before)
        self.assertIn("wix eula accept", steps()[2])
        told = re.findall(r"step (\d+) of packaging\\windows\\README", script())
        self.assertEqual(set(told), {"1", "2"})
        self.assertIn(".NET", steps()[1])
        values = dict(re.findall(r"(?m)^(\$\w+) = '(.+)'$", script()))
        commands = re.findall(r"(?:wix extension add|dotnet tool install) [^\"]+", script())
        self.assertEqual(len(commands), 2)
        for command in commands:
            for name, value in values.items():
                command = command.replace(name, value)
            self.assertIn("   %s\n" % command, steps()[2])


class Programs(unittest.TestCase):
    def test_each_puts_its_own_name_into_itself(self):
        packages = re.findall(r" -p ([\w-]+)", script())
        self.assertTrue(packages)
        for package in packages:
            build = sources.read(ROOT, "apps/%s/build.rs" % package)
            self.assertIn('"../../packaging/windows/resource.rs"', build)
            named = re.findall(r'"([\w-]+)\.exe"', build)
            self.assertEqual(named, programs_of(package))


class Broken(unittest.TestCase):
    """That the checks above find something."""

    def refused(self, why, old, new):
        """That the sources are refused with `new` in the place of `old`."""
        _, files = sources.sources(sources.parts())
        found = [name for name, text in files.items() if old in text]
        self.assertTrue(found, old)
        files[found[0]] = files[found[0]].replace(old, new, 1)
        with self.assertRaisesRegex(Wrong, why):
            check_sources(files, installed())

    def test_guids(self):
        app = GUIDS["App"]
        self.refused("is no GUID", app, app[:-1])
        self.refused("is no GUID", app, "*")
        self.refused("is no GUID", app, app.replace("F20B", "G20B"))
        self.refused("is no GUID", UPGRADE_CODE, "{%s" % UPGRADE_CODE)
        self.refused("there twice", app, UPGRADE_CODE)
        self.refused("UpgradeCode has changed", UPGRADE_CODE, str(uuid.uuid4()).upper())
        for name, guid in GUIDS.items():
            other = str(uuid.uuid4()).upper()
            self.refused("the GUID of %s has changed" % name, guid, other)
        self.refused("not written down", 'Component Id="OpensMagnet"', 'Component Id="Magnet"')

    def test_names_of_files(self):
        source = 'Source="%s"'
        self.refused(
            "does not make allmedia2", source % "allmedia.exe", source % "allmedia2.exe"
        )
        self.refused("does not make mark", 'File="AllMedia.ico"', 'File="mark.ico"')
        self.refused(
            "is not in the folder", "[AppFolder]allmedia.exe", "[AppFolder]amd.exe"
        )
        words = "browser-extension\\chromium\\content\\words.js"
        self.refused("extension.py does not make", words, words.replace("words", "word"))
        self.refused("taken twice", words, words.replace("chromium", "firefox"))
        self.refused("does not make extension", words, words.replace("browser-", ""))
        whole = '<File Id="chromium.content.words.js" Source="%s" />' % words
        self.refused("1 files are left out", whole, "")
        _, files = sources.sources([])
        with self.assertRaisesRegex(Wrong, "makes amd.exe, and nothing takes it"):
            check_sources(files, installed() + ["amd.exe"])

    def test_the_rest_of_the_sources(self):
        self.refused("not well-formed", "</Package>", "")
        self.refused("nobody filled in", "Torrent file", "$(Torrent)")
        self.refused("two of Component have", 'Id="Licences" Dir', 'Id="App" Dir')
        self.refused("which is not there", 'Ref Id="Licences"', 'Ref Id="Licenses"')
        self.refused("no feature has", '<ComponentRef Id="Licences" />', "")
        self.refused("not an element", "<MediaTemplate", "<Media")
        self.refused("has the unknown", 'Level="1"', 'Level="1" Absent="allow"')
        self.refused("Scope of Package", "perUser", "perMachine")
        version = ' Version="%s"' % sources.facts()[1]["Version"]
        self.refused("three numbers", version, ' Version="0.1"')
        self.refused("not the version", version, ' Version="254.0.0"')
        self.refused("another program", r"Classes\AllMediaDownloader.magnet", r"Classes\magnet")
        self.refused("another program", r"\OpenWithProgids", "")
        self.refused("needs one RegistryValue", ' KeyPath="yes"', "")
        gone = 'Folder" Directory="%s"'
        self.refused("would stay", gone % "ProgramsFolder", gone % "AppFolder")

    def test_every_browser_is_left_at_the_end_and_not_for_a_new_version(self):
        _, plain = sources.sources([])
        for browser in ("Chrome", "Edge", "Chromium", "Firefox"):
            name = "Forget" + browser
            for kind in ("SetProperty", "CustomAction", "Custom"):
                (whole,) = re.findall(
                    r'<%s (?:Id|Action)="%s"[^>]*/>' % (kind, name),
                    plain["allmedia.wxs"],
                )
                with self.subTest(browser=browser, without=kind):
                    self.refused("%s, which is|one %s %s" % (name, kind, name), whole, "")
        step = '<Custom Action="ForgetEdge" Before="RemoveFiles"'
        self.refused("ForgetEdge runs too late", step, step.replace("Remove", "Install"))
        self.refused("runs at another time", " AND NOT UPGRADINGPRODUCTCODE", "")
        self.refused("ForgetEdge runs", "--browser edge", "--browser chrome")
        self.refused("ForgetEdge runs", "uninstall --browser edge", "install --browser edge")
        self.refused("too late", 'Before="ForgetEdge"', 'Before="ForgetChrome"')

    def test_only_an_update_of_the_app_starts_it(self):
        _, plain = sources.sources([])
        for start in (
            '<Custom Action="StartApp"',
            '<CustomAction Id="StartApp"',
            "<RegistrySearch",
        ):
            whole = re.findall("%s[^>]*/>" % start, plain["allmedia.wxs"])
            with self.subTest(without=start):
                self.assertEqual(len(whole), 1)
                self.refused("one Custom|is not there|nobody looks", whole[0], "")
        for why, old, new in [
            ("waits for the app", '"asyncNoWait"', '"ignore"'),
            ("another program", 'FileRef="AppProgram"', 'FileRef="NativeHostProgram"'),
            ("which is not there", 'FileRef="AppProgram"', 'FileRef="App"'),
            ("before all is in place", 'After="InstallFinalize"', 'After="InstallFiles"'),
            ("at another time", "STARTAFTER AND ", ""),
            ("at another time", 'STARTAFTER AND NOT REMOVE="ALL"', "STARTAFTER"),
            ("without the app", 'Secure="yes"', 'Secure="yes" Value="1"'),
            ("may not reach", ' Secure="yes"', ""),
            ("the app writes", r"AllMediaDownloader\Update", r"AllMediaDownloader\Updates"),
            ("the app writes", 'Name="StartAfter"', 'Name="Start"'),
            ("a part of the installation", 'ExeCommand=""', 'ExeCommand="" Execute="deferred"'),
            ("something to do", 'ExeCommand=""', 'ExeCommand="a.zip"'),
        ]:
            with self.subTest(new=new, old=old):
                self.refused(why, old, new)

    def test_icons(self):
        for size in ICON_SIZES:
            sys.path.insert(0, os.path.join(HERE, "icon"))
            import make

            kept = [(s, make.png(make.draw(s))) for s in ICON_SIZES if s != size]
            with self.assertRaisesRegex(Wrong, "no picture with %d px" % size):
                check_icon(make.ico(kept))
            wrong = make.ico(kept + [(size, kept[0][1])])
            with self.assertRaisesRegex(Wrong, "with %d px is of another" % size):
                check_icon(wrong)
        with self.assertRaisesRegex(Wrong, "cut off"):
            check_icon(icon()[:-1])

    def test_scripts(self):
        good = script()
        for why, old, new in [
            ("has a tab", "    exit 1", "\texit 1"),
            ("not plain ASCII", "'Stop'", "\u2018Stop\u2019"),
            ("not plain ASCII", "NOT TRIED. ", "NOT TRIED \u2013 "),
            ("there is no packaging", "icon\\AllMedia.ico", "icon\\Mark.ico"),
            ("behind a variable", "${wix}:", "$wix:"),
            ("cargo builds", "@('allmedia', ", "@('allmedia-desktop', "),
            ("cargo builds", " -p allmedia-native-host", ""),
            ("installer takes", "    'allmedia.exe'\n", ""),
            ("closes nothing", "exit 1\n}", "exit 1\n}}"),
            ("is missing at the end", "exit 1\n}", "exit 1\n"),
            ("has no end", 'Write-Step "Done: $out"', 'Write-Step "Done: $out'),
            ("written in two ways", "Move-Item $new", "Move-Item $New"),
        ]:
            with self.subTest(new=new):
                self.assertIn(old, good)
                with self.assertRaisesRegex(Wrong, why):
                    check_script(good.replace(old, new, 1))


if __name__ == "__main__":
    unittest.main()
