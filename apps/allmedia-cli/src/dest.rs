//! Where one `amd get` saves its file, checked before anything is
//! downloaded, and the name of the database that remembers its progress.

use std::{
    ffi::OsStr,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use allmedia_core::Packing;

use crate::{
    args::GetArgs,
    items::Items,
    kind::{self, Disguise},
};

/// The place the user asked for. Paths are absolute.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Dest {
    /// Into this folder, under a name the core chooses.
    Folder(PathBuf),
    /// Exactly here.
    File { path: PathBuf, force: bool },
}

/// Where a finished download is.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Placed {
    pub(crate) path: PathBuf,
    /// Set if that is not the exact path the user asked for, because the
    /// server sent the file packed.
    pub(crate) packed: Option<Packing>,
}

impl Placed {
    /// Why the name isn't the one the user asked for.
    pub(crate) fn note(&self) -> Option<String> {
        let packing = self.packed?;
        let (how, ext) = (packing.name(), packing.extension());
        Some(format!(
            "The server sent the file packed with {how}, so its name ends in {ext}."
        ))
    }
}

impl Dest {
    /// Works out the destination and refuses one that can't work. `default`
    /// is the folder to use when the user named none. Writes nothing.
    pub(crate) fn new(args: &GetArgs, default: &Path) -> Result<Self, String> {
        let Some(output) = &args.output else {
            let dir = args.dir.as_deref().unwrap_or(default);
            let dir = absolute(dir)?;
            check_folder(&dir)?;
            check_names(&dir)?;
            return Ok(Self::Folder(dir));
        };
        let path = absolute(output)?;
        let names_folder = output.to_string_lossy().ends_with(std::path::is_separator);
        if names_folder || path.is_dir() || path.file_name().is_none() {
            return Err(format!(
                "{} is a folder; use --dir to save into it",
                output.display()
            ));
        }
        if let Some(parent) = path.parent() {
            check_folder(parent)?;
        }
        check_names(&path)?;
        Ok(Self::File {
            path,
            force: args.force,
        })
    }

    /// The folder to save into.
    pub(crate) fn folder(&self) -> &Path {
        match self {
            Self::Folder(dir) => dir,
            Self::File { path, .. } => path.parent().unwrap_or(path),
        }
    }

    /// The filename, when the user chose it.
    pub(crate) fn filename(&self) -> Option<String> {
        match self {
            Self::Folder(_) => None,
            Self::File { path, .. } => path.file_name().map(|n| n.to_string_lossy().into_owned()),
        }
    }

    /// Refuses an `--output` that exists already, unless `--force` was given.
    pub(crate) fn check_free(&self) -> Result<(), String> {
        match self {
            Self::File { path, force: false } if occupied(path) => Err(format!(
                "{} exists already; use --force to replace it",
                path.display()
            )),
            _ => Ok(()),
        }
    }

    /// Moves a finished download from where the core saved it to the exact
    /// path the user asked for, and says where it is now.
    ///
    /// If the server packed the file on its own, the core has added `.gz` or
    /// the like to the name, and so does this: under the name that was asked
    /// for, nobody could open it. `--force` is not about that name. If it is
    /// taken, the file stays under the free one the core found.
    ///
    /// The two differ when that path was taken (the core never overwrites a
    /// file, so with `--force` the old one stays whole until the new one is
    /// complete) or when the core had to change the name to one that is safe
    /// on every system.
    pub(crate) fn place(&self, saved: &Path) -> Result<Placed, String> {
        // It can be long ago that it was complete.
        if is_gone(saved) {
            return Err(format!(
                "{} was saved, and isn't there any more",
                self.shown(saved).display()
            ));
        }
        let stays = |packed| {
            Ok(Placed {
                path: saved.to_owned(),
                packed,
            })
        };
        let Self::File { path, .. } = self else {
            return stays(None);
        };
        if path == saved {
            return stays(None);
        }
        let packed = Packing::added(path, saved);
        let path = &match packed {
            Some(packed) => packed.dest(path),
            None => path.clone(),
        };
        if packed.is_some() {
            if occupied(path) {
                return stays(packed);
            }
        } else {
            self.check_free()
                .map_err(|e| format!("{e} (the download is complete, at {})", saved.display()))?;
        }
        std::fs::rename(saved, path).map_err(|e| {
            format!(
                "couldn't move the finished download to {}: {e} (it is at {})",
                path.display(),
                saved.display()
            )
        })?;
        Ok(Placed {
            path: path.clone(),
            packed,
        })
    }

    /// What the user should know about the finished `file`: that it isn't
    /// what its name says.
    pub(crate) fn remark(&self, file: &Path) -> Option<String> {
        let name = file.file_name()?.to_string_lossy();
        if let Some(disguise) = kind::disguise(file) {
            let (is, why) = match disguise {
                Disguise::Page => ("a web page", "The site may want a login first"),
                Disguise::Text => ("text", "The site may have sent a message in its place"),
            };
            return Some(format!(
                "Warning: {name} is {is} and not what its name says. \
                 {why}; the link in a browser shows it."
            ));
        }
        // The core gives a file the extension of its kind. Another one is of
        // the user's choice.
        let Self::File { .. } = self else {
            return None;
        };
        let (kind, ext) = kind::misnamed_media(file)?;
        let better = Path::new(&*name).with_extension(ext);
        Some(format!(
            "Note: {name} is {kind}, whatever its name says. \
             A program that goes by the name may refuse it; {} would be right.",
            better.display()
        ))
    }

    /// The path as it is shown while downloading. `core` is where the core
    /// is putting the file.
    pub(crate) fn shown<'a>(&'a self, core: &'a Path) -> &'a Path {
        match self {
            Self::Folder(_) => core,
            Self::File { path, .. } => path,
        }
    }

    /// The name, without extension, of the database for this download: the
    /// same link, items and destination get the same one every time.
    pub(crate) fn key(&self, url: &str, items: Option<&Items>) -> String {
        let (kind, path) = match self {
            Self::Folder(dir) => ("folder", identity(dir)),
            Self::File { path, .. } => {
                let folder = identity(self.folder());
                ("file", folder.join(path.file_name().unwrap_or_default()))
            }
        };
        let path = path.to_string_lossy();
        let items = items.map(|items| format!("items {items}"));
        hash([url, kind, &path].into_iter().chain(items.as_deref()))
    }
}

/// Stands for the options that decide which bytes arrive, and that the core
/// fixes when a download is added: the headers and the format. A download
/// can only be continued with the ones it was started with.
pub(crate) fn options_key(headers: &[(String, String)], format: &str) -> String {
    let headers = headers.iter().flat_map(|(k, v)| [k.as_str(), v.as_str()]);
    hash([format].into_iter().chain(headers))
}

/// Stands for these bytes. Not for whoever wants others to pass for them.
pub(crate) fn fingerprint(bytes: &[u8]) -> String {
    let mut hash = Fnv::new();
    hash.bytes(bytes);
    format!("{} {:016x}", bytes.len(), hash.0)
}

fn hash<'a>(fields: impl IntoIterator<Item = &'a str>) -> String {
    let mut hash = Fnv::new();
    for field in fields {
        hash.field(field);
    }
    format!("{:016x}", hash.0)
}

/// A file that can't be looked at just now is not gone.
pub(crate) fn is_gone(file: &Path) -> bool {
    let found = file.symlink_metadata();
    found.is_err_and(|e| e.kind() == ErrorKind::NotFound)
}

/// Something is at `path`, even if only a broken link.
fn occupied(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn absolute(path: &Path) -> Result<PathBuf, String> {
    std::path::absolute(path).map_err(|e| format!("{}: {e}", path.display()))
}

/// The folder need not exist yet, but then it must be possible to create it:
/// the nearest thing that does exist above it has to be a folder.
fn check_folder(dir: &Path) -> Result<(), String> {
    for path in dir.ancestors() {
        if let Ok(found) = std::fs::metadata(path) {
            return if found.is_dir() {
                Ok(())
            } else {
                Err(format!("{} is a file, not a folder", path.display()))
            };
        }
    }
    Ok(())
}

/// The longest name a file or a folder can have, in [`length`], on the disks
/// of every system this runs on. A few kinds of disk take less.
const LONGEST: usize = 255;

/// Refuses names that are too long for the disk, which would only show when
/// the download is complete: until then the core uses a shorter one. The disk
/// is asked, as it knows best. That needs a folder on it, so the names of
/// folders that don't exist yet are looked for in the one that does.
///
/// Windows says nothing about a `:`. It would write to a hidden part of the
/// file whose name is before it, which can't become a file in the end.
fn check_names(path: &Path) -> Result<(), String> {
    let Some(there) = path.ancestors().find(|p| p.is_dir()) else {
        return Ok(());
    };
    for name in path.strip_prefix(there).unwrap_or(Path::new("")) {
        match there.join(name).symlink_metadata() {
            Err(e) if e.kind() == ErrorKind::InvalidFilename => {}
            _ if cfg!(windows) && name.as_encoded_bytes().contains(&b':') => {}
            _ => continue,
        }
        let (n, unit) = length(name);
        let shown = shortened(&name.to_string_lossy());
        return Err(if n > LONGEST {
            format!("the name `{shown}` is too long: {n} {unit}, and {LONGEST} is the most")
        } else {
            format!("the disk doesn't take the name `{shown}`")
        });
    }
    Ok(())
}

/// The length of a name as the system counts it.
fn length(name: &OsStr) -> (usize, &'static str) {
    if cfg!(any(windows, target_os = "macos")) {
        (name.to_string_lossy().encode_utf16().count(), "characters")
    } else {
        (name.len(), "bytes")
    }
}

/// The start of a long name, and an ellipsis.
fn shortened(name: &str) -> String {
    match name.char_indices().nth(40) {
        Some((end, _)) => format!("{}…", &name[..end]),
        None => name.to_owned(),
    }
}

/// One spelling for one folder, whichever way the user wrote it (`..`,
/// symbolic links) and whether or not it exists yet: the part that exists is
/// resolved, the rest is kept.
fn identity(dir: &Path) -> PathBuf {
    for existing in dir.ancestors() {
        if let Ok(real) = existing.canonicalize() {
            return match dir.strip_prefix(existing) {
                Ok(rest) if !rest.as_os_str().is_empty() => real.join(rest),
                _ => real,
            };
        }
    }
    dir.to_owned()
}

/// 64-bit FNV-1a: small, and the same on every system and in every version
/// (the standard library's hasher promises neither).
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn bytes(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = (self.0 ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    /// Ends each field with a byte UTF-8 never contains, so that `ab` + `c`
    /// and `a` + `bc` differ.
    fn field(&mut self, text: &str) {
        self.bytes(text.as_bytes());
        self.bytes(&[0xff]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of this test's own inside the build's output, removed at the
    /// end.
    fn with_dir(name: &str, test: impl FnOnce(&Path)) {
        let exe = std::env::current_exe().unwrap();
        let dir = exe
            .parent()
            .unwrap()
            .join(format!("amd-dest-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        test(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn output(path: impl Into<PathBuf>, force: bool) -> GetArgs {
        GetArgs {
            output: Some(path.into()),
            force,
            ..GetArgs::default()
        }
    }

    fn folder(path: impl Into<PathBuf>) -> GetArgs {
        GetArgs {
            dir: Some(path.into()),
            ..GetArgs::default()
        }
    }

    #[test]
    fn fnv_matches_the_published_values() {
        let hash = |s: &str| {
            let mut h = Fnv::new();
            h.bytes(s.as_bytes());
            h.0
        };
        assert_eq!(hash(""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(hash("a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(hash("foobar"), 0x8594_4171_f739_67e8);
    }

    #[test]
    fn places_that_cannot_work_are_refused() {
        with_dir("refused", |dir| {
            std::fs::write(dir.join("file"), b"x").unwrap();
            let new = |args: &GetArgs| Dest::new(args, dir);
            assert!(new(&output("", false)).is_err());
            assert!(new(&output(dir, true)).is_err());
            assert!(new(&output(format!("{}/new/", dir.display()), false)).is_err());
            assert!(new(&output(dir.join("file/sub"), false)).is_err());
            assert!(new(&folder("")).is_err());
            assert!(new(&folder(dir.join("file"))).is_err());
            assert!(new(&folder(dir.join("file/sub"))).is_err());
            assert!(Dest::new(&GetArgs::default(), &dir.join("file")).is_err());

            assert_eq!(
                new(&GetArgs::default()),
                Ok(Dest::Folder(dir.to_owned())),
                "the default folder"
            );
            assert!(new(&folder(dir.join("a/b"))).is_ok(), "created later");
            assert!(new(&output(dir.join("a/b.bin"), false)).is_ok());
            assert!(!dir.join("a").exists(), "checking writes nothing");
        });
    }

    #[test]
    fn a_name_that_is_too_long_is_refused_with_the_limit() {
        with_dir("long", |dir| {
            let check = |path: PathBuf| Dest::new(&output(path, false), dir).map(|_| ());
            let name = |n: usize| "n".repeat(n - 4) + ".mp4";
            assert_eq!(check(dir.join(name(255))), Ok(()));
            let shown = format!("the name `{}…` is too long: ", "n".repeat(40));
            let too_long = |n| format!("{n} {}, and 255 is the most", length(OsStr::new("")).1);
            for n in [256, 264, 5000] {
                let want = Err(shown.clone() + &too_long(n));
                assert_eq!(check(dir.join(name(n))), want);
                // In a folder that is made later, and as the name of one.
                assert_eq!(check(dir.join("new/er").join(name(n))), want);
                assert_eq!(check(dir.join(name(n)).join("a.mp4")), want);
                let folder = folder(dir.join(name(n)));
                assert_eq!(Dest::new(&folder, dir).map(|_| ()), want);
            }
            // What the system counts, and not letters.
            let (n, _) = length(OsStr::new("é"));
            assert!(check(dir.join("é".repeat(255 / n))).is_ok());
            assert!(check(dir.join("é".repeat(255 / n + 1))).is_err());
        });
    }

    #[cfg(windows)]
    #[test]
    fn a_name_that_windows_does_not_take_is_refused() {
        with_dir("signs", |dir| {
            // One letter before the colon would be a disk, and `join` would
            // leave `dir` for it.
            for name in ["Part 1: b.mp4", "a?.mp4"] {
                for path in [dir.join(name), dir.join(name).join("c.mp4")] {
                    let refused = Dest::new(&output(path, false), dir).map(|_| ());
                    assert!(refused.unwrap_err().contains(name));
                }
            }
        });
    }

    #[test]
    fn an_existing_output_needs_force() {
        with_dir("force", |dir| {
            let (old, new) = (dir.join("a.bin"), dir.join("a (1).bin"));
            std::fs::write(&old, b"old").unwrap();
            std::fs::write(&new, b"new").unwrap();

            let dest = Dest::new(&output(&old, false), dir).unwrap();
            assert!(dest.check_free().is_err());
            assert!(dest.place(&new).unwrap_err().contains("a (1).bin"));
            assert_eq!(std::fs::read(&old).unwrap(), b"old");

            let dest = Dest::new(&output(&old, true), dir).unwrap();
            assert_eq!(dest.check_free(), Ok(()));
            let placed = Placed {
                path: old.clone(),
                packed: None,
            };
            assert_eq!(dest.place(&new), Ok(placed));
            assert_eq!(std::fs::read(&old).unwrap(), b"new");
            assert!(!new.exists());

            // Nor is it said to be where it isn't.
            let gone = format!("{} was saved, and isn't there any more", old.display());
            assert_eq!(dest.place(&new), Err(gone));
            let gone = format!("{} was saved, and isn't there any more", new.display());
            let dest = Dest::new(&folder(dir), dir).unwrap();
            assert_eq!(dest.place(&new), Err(gone));
        });
    }

    #[test]
    fn a_file_the_server_packed_never_gets_a_name_that_hides_it() {
        with_dir("packed", |dir| {
            let packed = |path: &Path| {
                Ok(Placed {
                    path: path.to_owned(),
                    packed: Some(Packing::Gzip),
                })
            };
            // The core made the name safe, or found it taken.
            let saved = dir.join("a (1).csv.gz");
            for (name, force) in [(".a.csv", false), ("a.csv", true)] {
                let asked = dir.join(name);
                std::fs::write(&saved, b"packed").unwrap();
                if force {
                    std::fs::write(&asked, b"old").unwrap();
                }
                let dest = Dest::new(&output(&asked, force), dir).unwrap();
                let there = dir.join(format!("{name}.gz"));
                assert_eq!(dest.place(&saved), packed(&there));
                assert_eq!(std::fs::read(&there).unwrap(), b"packed");
                assert_eq!(asked.exists(), force, "it is left alone");

                // That name is taken now, also with `--force`.
                std::fs::write(&saved, b"another").unwrap();
                assert_eq!(dest.place(&saved), packed(&saved));
                assert_eq!(std::fs::read(&there).unwrap(), b"packed");
            }
        });
    }

    #[test]
    fn the_key_names_one_command() {
        with_dir("key", |dir| {
            let dest = |args: &GetArgs| Dest::new(args, dir).unwrap();
            let key = |args: &GetArgs| dest(args).key("https://x.test/a", None);
            let here = key(&folder(dir));
            assert_eq!(here.len(), 16);
            assert_eq!(here, key(&GetArgs::default()), "the same folder");
            std::fs::create_dir(dir.join("real")).unwrap();
            assert_eq!(here, key(&folder(dir.join("real").join(".."))));
            assert_ne!(here, key(&folder(dir.join("sub"))));
            assert_ne!(here, key(&output(dir.join("sub"), false)));
            assert_eq!(
                key(&output(dir.join("a"), false)),
                key(&output(dir.join("a"), true)),
                "--force continues the same download"
            );

            // The same before and after the folder is created.
            let before = key(&folder(dir.join("new")));
            std::fs::create_dir(dir.join("new")).unwrap();
            assert_eq!(before, key(&folder(dir.join("new"))));

            assert_ne!(here, dest(&folder(dir)).key("https://x.test/b", None));

            let items = |text| {
                let items = Items::parse(text).unwrap();
                dest(&folder(dir)).key("https://x.test/a", Some(&items))
            };
            assert_ne!(here, items("all"));
            assert_ne!(items("1-3"), items("1-4"));
            assert_eq!(items("3,1-2"), items("1-3"), "the same items");
        });
    }

    #[test]
    fn the_options_key_covers_headers_and_format() {
        let header = |k: &str, v: &str| (k.to_owned(), v.to_owned());
        let plain = options_key(&[], "b/ba");
        assert_eq!(plain, options_key(&[], "b/ba"));
        assert_ne!(plain, options_key(&[], "ba"));
        let old = options_key(&[header("Cookie", "s=old")], "b/ba");
        assert_ne!(plain, old);
        assert_ne!(old, options_key(&[header("Cookie", "s=new")], "b/ba"));
        assert_ne!(
            options_key(&[header("ab", "c")], "b"),
            options_key(&[header("a", "bc")], "b")
        );
    }
}
