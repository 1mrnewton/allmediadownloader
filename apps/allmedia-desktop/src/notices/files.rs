//! What is done with a finished file, if the user wants it done (§5.13): it is
//! shown in its folder, or opened.
//!
//! What was downloaded comes from strangers. So nothing is opened that a system
//! runs, installs or follows: it is shown in its folder, whatever the setting
//! says.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use allmedia_core::settings::{Category, FileKind, WhenDone, standard};

/// More than this many together are not opened, nor shown each by itself.
const MOST: usize = 3;

/// The types of file that are never opened, besides those that a category of
/// programs has ([`programs`]). In lower case.
const NEVER: &[&str] = &[
    // Programs, installers and what installs an extension or a setting.
    "app",
    "appimage",
    "bin",
    "com",
    "cpl",
    "deb",
    "dll",
    "exe",
    "flatpak",
    "flatpakref",
    "flatpakrepo",
    "gadget",
    "ipa",
    "jar",
    "jnlp",
    "kext",
    "mobileconfig",
    "mpkg",
    "msi",
    "msix",
    "msixbundle",
    "msp",
    "mst",
    "pif",
    "pkg",
    "ppkg",
    "prefpane",
    "appinstaller",
    "appx",
    "appxbundle",
    "rpm",
    "run",
    "saver",
    "scr",
    "snap",
    // Scripts.
    "action",
    "applescript",
    "bash",
    "bat",
    "cmd",
    "command",
    "csh",
    "fish",
    "hta",
    "js",
    "jse",
    "ksh",
    "msc",
    "pl",
    "ps1",
    "ps1xml",
    "psc1",
    "psd1",
    "psm1",
    "py",
    "pyc",
    "pyw",
    "pyz",
    "pyzw",
    "rb",
    "rbw",
    "scpt",
    "scptd",
    "sh",
    "shortcut",
    "terminal",
    "tool",
    "vb",
    "vbe",
    "vbs",
    "workflow",
    "ws",
    "wsb",
    "wsf",
    "wsh",
    "zsh",
    // What leads somewhere else, or changes the system when it is opened.
    "afploc",
    "application",
    "appref-ms",
    "chm",
    "desktop",
    "diagcab",
    "fileloc",
    "ftploc",
    "inetloc",
    "inf",
    "library-ms",
    "lnk",
    "mailloc",
    "newsloc",
    "rdp",
    "reg",
    "scf",
    "search-ms",
    "searchconnector-ms",
    "settingcontent-ms",
    "url",
    "vncloc",
    "webloc",
    "website",
    "xbap",
    // Disks: what is in them is one click away from being run.
    "img",
    "iso",
    "sparsebundle",
    "sparseimage",
    "vhd",
    "vhdx",
];

/// The types of all categories of programs: of the one that comes with the app,
/// also when the user has changed it, and of those of the user.
pub(super) fn programs(categories: &[Category]) -> Vec<String> {
    let given = standard();
    let programs = given.iter().chain(categories);
    let programs = programs.filter(|category| category.kind == FileKind::App);
    programs
        .flat_map(|category| category.types.clone())
        .collect()
}

/// Whether a file may be opened, by its name. One whose name does not say what
/// it is may not.
fn may_be_opened(file: &Path, programs: &[String]) -> bool {
    let Some(name) = file.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    // Windows leaves out what is at the end of a name.
    let name = name.trim_end_matches(['.', ' ']).to_lowercase();
    match name.rsplit_once('.') {
        Some((rest, kind)) if !rest.is_empty() && !kind.contains(char::is_whitespace) => {
            !NEVER.contains(&kind) && !programs.iter().any(|program| program == kind)
        }
        _ => false,
    }
}

/// What is asked of the system.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Act {
    Open(PathBuf),
    /// Shows it in its folder.
    Reveal(PathBuf),
}

/// What to do with files that were finished together, each with what the user
/// wants done with it. A file that is gone is no news to anybody. Looks at the
/// disk.
pub(super) fn acts(files: Vec<(PathBuf, WhenDone)>, programs: &[String]) -> Vec<Act> {
    if files.len() > MOST {
        // One window that shows a folder is enough.
        let last = files.into_iter().map(|(file, _)| file);
        let last = last.rev().find(|file| file.exists());
        return last.map(Act::Reveal).into_iter().collect();
    }
    let mut shown = HashSet::new();
    let act = |(file, then): (PathBuf, WhenDone)| {
        // Of a torrent with several files it is their folder.
        let is_file = file.metadata().ok()?.is_file();
        if then == WhenDone::Open && is_file && may_be_opened(&file, programs) {
            return Some(Act::Open(file));
        }
        let folder = file.parent().map(Path::to_owned);
        shown.insert(folder).then_some(Act::Reveal(file))
    };
    files.into_iter().filter_map(act).collect()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::testing::Folders;

    #[test]
    fn a_program_is_never_opened() {
        let programs = programs(&[]);
        let may = |name: &str| may_be_opened(&Path::new("/nowhere").join(name), &programs);
        for name in [
            "a.pdf",
            "a.mkv",
            "a.MP3",
            "a.tar.gz",
            "a.b.jpg",
            "exe.txt",
            "\u{202e}x.txt",
        ] {
            assert!(may(name), "{name}");
        }
        for kind in [
            // Those the design names, and those of the category Programs.
            "app", "exe", "msi", "command", "sh", "bat", "cmd", "ps1", "jar", "pkg", "deb",
            "AppImage", "desktop", "lnk", "scr", "url", "webloc", "dmg", "rpm", "apk", "iso",
        ] {
            for name in [
                format!("a.{kind}"),
                format!("a.{}", kind.to_uppercase()),
                format!("a.pdf.{kind}"),
                format!("a.{kind}."),
                format!("a.{kind} . "),
            ] {
                assert!(!may(&name), "{name}");
            }
        }
        // Those that are close to one of these.
        for kind in [
            "action",
            "ps1xml",
            "psc1",
            "pyzw",
            "rbw",
            "afploc",
            "ftploc",
            "mailloc",
            "newsloc",
            "vncloc",
            "xbap",
            "website",
            "searchconnector-ms",
            "rdp",
            "ppkg",
            "wsb",
            "ipa",
        ] {
            assert!(!may(&format!("a.{kind}")), "{kind}");
        }
        // It does not say what it is.
        for name in ["a", ".pdf", "a.", "...", "a. pdf", "a.p df"] {
            assert!(!may(name), "{name}");
        }
        assert!(NEVER.iter().all(|kind| *kind == kind.to_lowercase()));
    }

    #[test]
    fn what_a_category_of_programs_has_is_a_program() {
        let of = |kind, types: &str| Category {
            name: "Mine".to_owned(),
            kind,
            types: types.split(' ').map(str::to_owned).collect(),
            ..Category::default()
        };
        // The standard one counts also where the user has taken it away.
        let mine = [of(FileKind::App, "nro xex"), of(FileKind::Video, "mkv")];
        let programs = programs(&mine);
        for name in ["a.nro", "a.xex", "a.dmg"] {
            assert!(!may_be_opened(Path::new(name), &programs), "{name}");
        }
        assert!(may_be_opened(Path::new("a.mkv"), &programs));
    }

    #[test]
    fn up_to_three_are_opened_or_shown_and_more_only_once() {
        let folders = Folders::new("notices-files");
        let at = |name: &str| folders.0.data.join(name);
        for name in ["a.pdf", "b.pdf", "c.exe", "d.pdf", "e.exe"] {
            fs::write(at(name), "").unwrap();
        }
        fs::create_dir_all(at("other")).unwrap();
        fs::write(at("other/f.exe"), "").unwrap();
        let programs = programs(&[]);
        let then = |what: WhenDone, names: &[&str]| {
            let files = names.iter().map(|name| (at(name), what)).collect();
            acts(files, &programs)
        };
        let open = |names: &[&str]| then(WhenDone::Open, names);
        let show = |names: &[&str]| then(WhenDone::Show, names);
        let opened = |name: &str| Act::Open(at(name));
        let shown = |name: &str| Act::Reveal(at(name));

        assert_eq!(open(&["a.pdf"]), [opened("a.pdf")]);
        assert_eq!(open(&["c.exe"]), [shown("c.exe")]);
        assert_eq!(open(&["other"]), [shown("other")], "a torrent's folder");
        assert_eq!(show(&["a.pdf"]), [shown("a.pdf")]);
        let three = open(&["a.pdf", "c.exe", "b.pdf"]);
        assert_eq!(three, [opened("a.pdf"), shown("c.exe"), opened("b.pdf")]);
        // One window for each folder.
        let three = open(&["c.exe", "e.exe", "other/f.exe"]);
        assert_eq!(three, [shown("c.exe"), shown("other/f.exe")]);
        let four = open(&["a.pdf", "b.pdf", "c.exe", "d.pdf"]);
        assert_eq!(four, [shown("d.pdf")]);
        // What the user has moved meanwhile.
        assert_eq!(open(&["gone.pdf"]), []);
        assert_eq!(show(&["a.pdf", "b.pdf", "d.pdf", "gone"]), [shown("d.pdf")]);
    }
}
