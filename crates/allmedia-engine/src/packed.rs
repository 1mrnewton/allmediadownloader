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
//! for one byte and sees it by the length of the answer. The file is then
//! downloaded without ranges.

use std::path::{Path, PathBuf};

use tracing::warn;

use crate::sanitize_filename;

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

    /// The packing a `Content-Encoding` names. Of several, the last: it is
    /// around the others. `None` also for one that isn't known, and for texts
    /// some servers put there that are no packing (`utf-8`, `binary`). The log
    /// tells of those: the file is saved under a name that says nothing of it.
    pub(crate) fn named_by(encoding: &str) -> Option<Self> {
        let outermost = encoding
            .rsplit(',')
            .map(str::trim)
            // `identity` says that nothing was done.
            .find(|name| !name.is_empty() && !name.eq_ignore_ascii_case("identity"))?;
        match outermost.to_ascii_lowercase().as_str() {
            "gzip" | "x-gzip" => Some(Self::Gzip),
            "br" => Some(Self::Brotli),
            "zstd" => Some(Self::Zstd),
            "deflate" => Some(Self::Zlib),
            "compress" | "x-compress" => Some(Self::Compress),
            unknown => {
                warn!(encoding = ?unknown, "the server names an encoding that isn't known; the file is saved as it is sent");
                None
            }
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
    /// extension if it has none that says it.
    pub fn dest(self, dest: &Path) -> PathBuf {
        let Some(name) = dest.file_name() else {
            return dest.to_owned();
        };
        if self.is_in_name(&name.to_string_lossy()) {
            return dest.to_owned();
        }
        let mut name = name.to_owned();
        name.push(self.extension());
        dest.with_file_name(name)
    }
}

#[cfg(test)]
mod tests {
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
            let named = Packing::named_by(encoding);
            assert_eq!(
                named.filter(|p| p.is_the_servers(name, Some(content_type))),
                packed,
                "{name} {content_type} {encoding}"
            );
        }
        assert!(Gzip.is_the_servers("a.csv", None));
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
