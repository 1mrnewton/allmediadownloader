//! Files that a server sends packed although it was asked not to.
//!
//! Every request for a file says `Accept-Encoding: identity`, and a few
//! servers answer with `Content-Encoding: gzip` all the same. They store the
//! file packed and have no other. Its size, its ranges and its ETag are then
//! those of the packed bytes, so these are what a download fetches, resumes
//! and saves.
//!
//! What they are saved as depends on what the header means:
//!
//! - The file is a packed one by its own name or type (`backup.tar.gz`,
//!   `application/gzip`). The server only says so a second time. It is saved
//!   as it was sent, under its name.
//! - The file is something else (`table.csv`), and the server packed it. It
//!   is saved as it was sent too, and its name says so: `table.csv.gz`.
//!
//! The other way would be to unpack the finished file. That needs a second
//! file and the space for it, of a size nobody knows before; a limit, because
//! a small packed file can hold a disk full of zeros; a way to stop half-way
//! and to go on after a crash; and an answer for bytes that turn out not to be
//! packed, which happens. The name needs none of it, and what is saved is
//! never less or other than what the server has.
//!
//! There are servers that have the file as it is and pack every answer anew,
//! each range by itself, while they count the bytes of the file. No range of
//! theirs is what it says, and put together they are no file. The probe asks
//! for one byte and sees it by the length of the answer, whatever name the
//! packing has. The file is then downloaded without ranges.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};

use crate::{probe::shorten_to, sanitize_filename};

/// How a server has packed a file on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Packing {
    Gzip,
    Brotli,
    Zstd,
    /// The `deflate` of HTTP, which is the zlib format.
    Zlib,
    /// What the old Unix program `compress` makes.
    Compress,
}

/// What a `Content-Encoding` names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Encoding {
    Known(Packing),
    /// One that isn't known, or a text that is no packing: some servers put
    /// `utf-8` or `binary` there. Whether anything was done to the bytes can
    /// only be told from how many they are.
    Other(String),
}

impl Encoding {
    /// Of several, the last: it is around the others. `None` if the header
    /// says that nothing was done.
    pub(crate) fn named_by(header: &str) -> Option<Self> {
        let outermost = header
            .rsplit(',')
            .map(str::trim)
            .find(|name| !name.is_empty() && !name.eq_ignore_ascii_case("identity"))?
            .to_ascii_lowercase();
        Some(match outermost.as_str() {
            "gzip" | "x-gzip" => Self::Known(Packing::Gzip),
            "br" => Self::Known(Packing::Brotli),
            "zstd" => Self::Known(Packing::Zstd),
            "deflate" => Self::Known(Packing::Zlib),
            "compress" | "x-compress" => Self::Known(Packing::Compress),
            _ => Self::Other(outermost),
        })
    }

    pub(crate) fn packing(&self) -> Option<Packing> {
        match self {
            Self::Known(packing) => Some(*packing),
            Self::Other(_) => None,
        }
    }
}

impl Packing {
    /// What a packed file's name ends in, dot included.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Gzip => ".gz",
            Self::Brotli => ".br",
            Self::Zstd => ".zst",
            Self::Zlib => ".zz",
            Self::Compress => ".Z",
        }
    }

    /// Whether a file of this name is packed this way by itself.
    fn is_in_name(self, name: &str) -> bool {
        let extensions: &[&str] = match self {
            Self::Gzip => &[".gz", ".tgz", ".taz", ".svgz", ".gzip"],
            Self::Brotli => &[".br", ".tbr"],
            Self::Zstd => &[".zst", ".tzst", ".zstd"],
            Self::Zlib => &[".zz", ".zlib"],
            Self::Compress => &[".z", ".taz"],
        };
        let name = name.to_ascii_lowercase();
        extensions.iter().any(|ext| name.ends_with(ext))
    }

    /// Whether a file of this `Content-Type` is packed this way by itself.
    fn is_in_type(self, content_type: &str) -> bool {
        let types: &[&str] = match self {
            Self::Gzip => &[
                "application/gzip",
                "application/x-gzip",
                "application/x-tgz",
            ],
            Self::Brotli => &["application/x-brotli"],
            Self::Zstd => &["application/zstd", "application/x-zstd"],
            Self::Zlib => &["application/zlib"],
            Self::Compress => &["application/x-compress"],
        };
        let essence = content_type.split(';').next().unwrap_or_default().trim();
        types.iter().any(|t| t.eq_ignore_ascii_case(essence))
    }

    /// Whether the server that names this packing in its answer did it to the
    /// file called `name` on its own. If not, the file is packed by itself.
    pub(crate) fn is_the_servers(self, name: &str, content_type: Option<&str>) -> bool {
        !self.is_in_name(name) && !content_type.is_some_and(|t| self.is_in_type(t))
    }

    /// The name of the packing, to tell the user.
    pub fn name(self) -> &'static str {
        match self {
            Self::Gzip => "gzip",
            Self::Brotli => "brotli",
            Self::Zstd => "zstd",
            Self::Zlib => "zlib",
            Self::Compress => "compress",
        }
    }

    /// The packing for which a download that was to be saved as `asked` was
    /// saved under a longer name, `saved`. `None` if the file is what the name
    /// that was asked for says.
    ///
    /// For who moves the file on to a name of their own: see
    /// [`Packing::dest`].
    pub fn added(asked: &Path, saved: &Path) -> Option<Self> {
        let name = |path: &Path| path.file_name().map(|n| n.to_string_lossy().into_owned());
        let saved = name(saved)?;
        // A name that is made safe can lose what stood behind its extension.
        let asked = sanitize_filename(&name(asked)?);
        [
            Self::Gzip,
            Self::Brotli,
            Self::Zstd,
            Self::Zlib,
            Self::Compress,
        ]
        .into_iter()
        .find(|p| p.is_in_name(&saved) && !p.is_in_name(&asked))
    }

    /// Where a file packed this way is saved: `dest`, whose name gets the
    /// extension if it has none that says it. A name that is as long as a disk
    /// takes makes room for it at the end of its stem.
    pub fn dest(self, dest: &Path) -> PathBuf {
        let Some(name) = dest.file_name() else {
            return dest.to_owned();
        };
        if self.is_in_name(&name.to_string_lossy()) {
            return dest.to_owned();
        }
        let ext = self.extension();
        if length(name) + ext.len() <= LONGEST_NAME {
            let mut name = name.to_owned();
            name.push(ext);
            return dest.with_file_name(name);
        }
        dest.with_file_name(
            self.added_to(&name.to_string_lossy(), LONGEST_NAME, |name| {
                length(OsStr::new(name))
            }),
        )
    }

    /// `name` with the extension of the packing after its own, at most `max`
    /// long as `length` counts it. What is cut is the stem: `table.csv` stays
    /// one in `tab.csv.gz`.
    pub(crate) fn added_to(self, name: &str, max: usize, length: impl Fn(&str) -> usize) -> String {
        let ext = self.extension();
        format!("{}{ext}", shorten_to(name, max - ext.len(), length))
    }
}

/// The longest name of a file that disks take, by [`length`].
const LONGEST_NAME: usize = 255;

/// The length of a name as the systems count it: in bytes, or on macOS and
/// Windows in units of UTF-16.
fn length(name: &OsStr) -> usize {
    if cfg!(any(windows, target_os = "macos")) {
        name.to_string_lossy().encode_utf16().count()
    } else {
        name.len()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_packed_file_is_told_from_one_the_server_packed() {
        use Packing::*;
        for (name, content_type, encoding, packed) in [
            ("a.tar.gz", "application/x-tar", "gzip", None),
            ("A.TGZ", "application/octet-stream", "gzip", None),
            ("a", "application/gzip; x=1", "gzip", None),
            ("drawing.svgz", "image/svg+xml", "gzip", None),
            ("a.csv", "text/csv", "gzip", Some(Gzip)),
            ("a.csv", "text/csv", " X-GZIP ", Some(Gzip)),
            ("a.tar", "application/x-tar", "gzip", Some(Gzip)),
            // One around the other.
            ("a.tar.gz", "application/gzip", "br", Some(Brotli)),
            ("a.csv", "text/csv", "gzip, zstd", Some(Zstd)),
            ("a.csv", "text/csv", "deflate", Some(Zlib)),
            ("a.csv", "text/csv", "compress", Some(Compress)),
            ("a.csv", "text/csv", "X-Compress", Some(Compress)),
            ("a.tar.Z", "application/x-tar", "x-compress", None),
            // Nothing was done to it after that.
            ("a.csv", "text/csv", "gzip, identity", Some(Gzip)),
            ("a.csv", "text/csv", "br, Identity ,", Some(Brotli)),
            ("a.csv", "text/csv", "identity", None),
            ("a.csv", "text/csv", "utf-8", None),
            // What is around the rest isn't known, so no name can say it.
            ("a.csv", "text/csv", "gzip, lzma", None),
            ("a.csv", "text/csv", "", None),
        ] {
            let named = Encoding::named_by(encoding).and_then(|e| e.packing());
            assert_eq!(
                named.filter(|p| p.is_the_servers(name, Some(content_type))),
                packed,
                "{name} {content_type} {encoding}"
            );
        }
        assert!(Gzip.is_the_servers("a.csv", None));
    }

    #[test]
    fn an_unknown_encoding_is_not_none() {
        let other = |name: &str| Some(Encoding::Other(name.to_owned()));
        for (header, named) in [
            ("Weird", other("weird")),
            ("gzip, utf-8 ,", other("utf-8")),
            ("weird, gzip", Some(Encoding::Known(Packing::Gzip))),
            ("identity", None),
            (" , ", None),
            ("", None),
        ] {
            assert_eq!(Encoding::named_by(header), named, "{header:?}");
        }
    }

    #[test]
    fn the_name_says_it_once() {
        for (dest, saved) in [
            ("/d/a.csv", "/d/a.csv.gz"),
            ("/d/a.csv.gz", "/d/a.csv.gz"),
            ("/d/a.CSV.GZ", "/d/a.CSV.GZ"),
            ("/d/a.tgz", "/d/a.tgz"),
            ("/d/a", "/d/a.gz"),
        ] {
            assert_eq!(Packing::Gzip.dest(Path::new(dest)), Path::new(saved));
        }
    }

    #[test]
    fn the_longest_name_makes_room_for_the_extension() {
        for letter in ["a", "\u{00e9}"] {
            let count = |text: &str| length(OsStr::new(text));
            let name = |total: usize| {
                let stem = (total - ".csv".len()) / count(letter);
                format!("{}.csv", letter.repeat(stem))
            };
            for total in [252, 253, 254, 255] {
                let asked = Path::new("/d").join(name(total));
                let saved = Packing::Gzip.dest(&asked);
                assert_eq!(saved.parent(), Some(Path::new("/d")));
                let saved_name = saved.file_name().unwrap();
                let text = saved_name.to_str().unwrap();
                assert!(length(saved_name) <= 255, "{total}: {}", length(saved_name));
                assert!(length(saved_name) > 253, "cut more than needed");
                assert!(text.starts_with(&letter.repeat(100)), "{text}");
                assert!(text.ends_with(&format!("{letter}.csv.gz")), "{text}");
                assert_eq!(Packing::added(&asked, &saved), Some(Packing::Gzip));
            }
        }
    }

    #[test]
    fn a_name_that_got_longer_tells_why() {
        for (asked, saved, added) in [
            ("/d/a.csv", "/d/a.csv.gz", Some(Packing::Gzip)),
            // With names that were taken, and one that was made safe.
            ("/d/a.csv", "/d/a (1).csv.gz", Some(Packing::Gzip)),
            ("/d/a.csv", "/d/a.csv (1).gz", Some(Packing::Gzip)),
            ("/d/.a.csv", "/d/a.csv.Z", Some(Packing::Compress)),
            ("/d/a.csv", "/d/a (1).csv", None),
            ("/d/a.csv.gz", "/d/a.csv (1).gz", None),
            ("/d/a.tgz", "/d/a (1).tgz", None),
            ("/d/a.gz.", "/d/a.gz", None),
        ] {
            let found = Packing::added(Path::new(asked), Path::new(saved));
            assert_eq!(found, added, "{asked} {saved}");
        }
    }
}
