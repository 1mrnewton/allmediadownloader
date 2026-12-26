//! Where one `amd get` saves its file, checked before anything is
//! downloaded, and the name of the database that remembers its progress.

use std::path::{Path, PathBuf};

use allmedia_core::Packing;

use crate::args::GetArgs;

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

impl Dest {
    /// Works out the destination and refuses one that can't work. `default`
    /// is the folder to use when the user named none. Writes nothing.
    pub(crate) fn new(args: &GetArgs, default: &Path) -> Result<Self, String> {
        let Some(output) = &args.output else {
            let dir = args.dir.as_deref().unwrap_or(default);
            let dir = absolute(dir)?;
            check_folder(&dir)?;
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

    /// The path as it is shown while downloading. `core` is where the core
    /// is putting the file.
    pub(crate) fn shown<'a>(&'a self, core: &'a Path) -> &'a Path {
        match self {
            Self::Folder(_) => core,
            Self::File { path, .. } => path,
        }
    }

    /// The name, without extension, of the database for this download: the
    /// same link and destination get the same one every time.
    pub(crate) fn key(&self, url: &str) -> String {
        let (kind, path) = match self {
            Self::Folder(dir) => ("folder", identity(dir)),
            Self::File { path, .. } => {
                let folder = identity(self.folder());
                ("file", folder.join(path.file_name().unwrap_or_default()))
            }
        };
        hash([url, kind, &path.to_string_lossy()])
    }
}

/// Stands for the options that decide which bytes arrive, and that the core
/// fixes when a download is added: the headers and the format. A download
/// can only be continued with the ones it was started with.
pub(crate) fn options_key(headers: &[(String, String)], format: &str) -> String {
    let headers = headers.iter().flat_map(|(k, v)| [k.as_str(), v.as_str()]);
    hash([format].into_iter().chain(headers))
}

fn hash<'a>(fields: impl IntoIterator<Item = &'a str>) -> String {
    let mut hash = Fnv::new();
    for field in fields {
        hash.field(field);
    }
    format!("{:016x}", hash.0)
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
            let key = |args: &GetArgs| dest(args).key("https://x.test/a");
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

            assert_ne!(here, dest(&folder(dir)).key("https://x.test/b"));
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
