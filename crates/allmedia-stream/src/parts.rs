//! The beginnings of pieces that a fetch keeps when it is stopped.
//!
//! A piece that was stopped in the middle stays under its temporary name, and
//! the next fetch asks for the rest of it alone. That works when the server
//! sends parts of files and says something by which a file can be known
//! again: a strong `ETag` or a `Last-Modified`. The next answer has to be for
//! exactly the bytes that are missing, of a file of the same size, and has to
//! bear out what is known; otherwise the piece starts again. `If-Range` alone
//! is no promise: there are servers that do not know it, and send the end of
//! whatever is there now.
//!
//! What is kept is what the server sent. A piece under AES-128 is decrypted
//! only when all of it is there, so its beginning is kept encrypted and goes
//! on like any other. All of it is kept too when its key does not come, and
//! then nobody has to know the file again. The one moment that is lost is that
//! of the decrypting: a piece that is stopped there starts again, because its
//! file may hold either kind of bytes by then.
//!
//! A small text file lists them:
//!
//! ```text
//! allmedia-stream-parts 1
//! seg-000004.ts 9f3ac0d2e41b7a55 81920 220400 - tag "5e1f-1a2b"
//! ```
//!
//! The fields are the piece's file name, its identity, the bytes that are
//! there, the bytes it has, those of the file it is in (`-` when nobody
//! said), and what the server said the file is known by: `tag`, `date`, or
//! `none` for a piece that is all there. The list is written
//! when a fetch ends without a result. While one runs, a line is added now and
//! then for every piece that takes long, after the bytes it speaks of were
//! synced: that is what a process that is killed leaves. The last line about a
//! piece counts, and one with no bytes takes back those before it. It is there
//! before the first bytes of a file change, so a line never speaks of bytes
//! that are others by now.

use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::Path,
};

use allmedia_net::{
    NetResponse,
    header::{ACCEPT_RANGES, CONTENT_ENCODING, ETAG, HeaderName, LAST_MODIFIED},
};

/// The list's name inside the folder.
pub(crate) const FILE_NAME: &str = "stream.parts";

const HEADER: &str = "allmedia-stream-parts 1";

/// Without one complete piece, a folder with less than this is not kept: a
/// user who gives up in the first moment gets a clean folder, and one who goes
/// on loses a moment.
pub(crate) const WORTH_KEEPING: u64 = 64 * 1024;

/// What a file on a server can be known again by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Validator {
    /// A strong `ETag`.
    Tag(String),
    /// A `Last-Modified`.
    Date(String),
    /// Nothing. Only a piece that is all there can do without.
    None,
}

impl Validator {
    /// The better one of those in the answer.
    fn of(response: &NetResponse) -> Option<Self> {
        let tag = strong_tag(response).map(|tag| Self::Tag(tag.to_owned()));
        tag.or_else(|| text(response, LAST_MODIFIED).map(|date| Self::Date(date.to_owned())))
    }

    /// As it is sent in `If-Range`.
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Tag(text) | Self::Date(text) => text,
            Self::None => "-",
        }
    }

    /// Whether an answer with the rest of a file is about the same file.
    /// `is_same_size`: it says that the file has the size that is known.
    ///
    /// A server that sends an `ETag` with the file has to repeat it with a
    /// part, so one that does not is not believed. It may leave out the
    /// `Last-Modified` when it was asked with `If-Range` (RFC 9110, 15.3.7);
    /// then the size has to do.
    pub(crate) fn is_borne_out_by(&self, response: &NetResponse, is_same_size: bool) -> bool {
        match self {
            Self::Tag(ours) => strong_tag(response) == Some(ours),
            Self::Date(ours) => {
                text(response, LAST_MODIFIED).map_or(is_same_size, |theirs| theirs == ours)
            }
            Self::None => false,
        }
    }
}

fn text(response: &NetResponse, name: HeaderName) -> Option<&str> {
    let value = response.headers().get(name)?.to_str().ok()?.trim();
    (!value.is_empty()).then_some(value)
}

/// A weak one does not promise the same bytes.
fn strong_tag(response: &NetResponse) -> Option<&str> {
    text(response, ETAG).filter(|tag| tag.starts_with('"'))
}

/// The beginning of a piece.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Partial {
    pub(crate) identity: u64,
    /// Bytes that are on disk.
    pub(crate) bytes: u64,
    /// Bytes the piece has.
    pub(crate) total: u64,
    /// The size of the file it is in, which can be all of that.
    pub(crate) file: Option<u64>,
    pub(crate) validator: Validator,
}

impl Partial {
    /// For a line that says that nothing of a piece is there.
    pub(crate) fn none(identity: u64) -> Self {
        Self {
            identity,
            bytes: 0,
            total: 0,
            file: None,
            // As older versions know it, which skip a line they can't read and
            // would go by the one before.
            validator: Validator::Tag("-".to_owned()),
        }
    }

    /// For a piece of which all `bytes` are there.
    pub(crate) fn whole(identity: u64, bytes: u64) -> Self {
        Self {
            bytes,
            total: bytes,
            validator: Validator::None,
            ..Self::none(identity)
        }
    }

    pub(crate) fn is_whole(&self) -> bool {
        self.bytes == self.total
    }

    /// What to note about a piece whose answer has just begun, if its
    /// beginning can be of use later. `total` is what the piece has.
    pub(crate) fn begin(
        identity: u64,
        total: Option<u64>,
        file: Option<u64>,
        response: &NetResponse,
    ) -> Option<Self> {
        let says = |name: HeaderName, what: &str| {
            let value = response.headers().get(name);
            let value = value.and_then(|value| value.to_str().ok());
            value.is_some_and(|value| value.trim().eq_ignore_ascii_case(what))
        };
        let in_parts = response.status().as_u16() == 206 || says(ACCEPT_RANGES, "bytes");
        let is_plain = !response.headers().contains_key(CONTENT_ENCODING)
            || says(CONTENT_ENCODING, "identity");
        (in_parts && is_plain).then_some(())?;
        Some(Self {
            identity,
            bytes: 0,
            total: total?,
            file,
            validator: Validator::of(response)?,
        })
    }
}

/// Reads the list in `folder`: file name to what is there of the piece. Only
/// what its file bears out is in it.
///
/// Blocks.
pub(crate) fn load(folder: &Path) -> io::Result<HashMap<String, Partial>> {
    let text = match fs::read(folder.join(FILE_NAME)) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(HashMap::new()),
        Err(error) => return Err(error),
    };
    let mut parts = parse(&text);
    parts.retain(|name, part| {
        // More of it may have come after the last line.
        fs::metadata(folder.join(part_name(name)))
            .is_ok_and(|file| file.is_file() && file.len() >= part.bytes)
    });
    Ok(parts)
}

fn parse(text: &str) -> HashMap<String, Partial> {
    let mut parts = HashMap::new();
    let mut lines = text.split_inclusive('\n');
    if lines.next().map(str::trim_end) != Some(HEADER) {
        return parts;
    }
    // A last line without an end is not finished.
    for (name, part) in lines.filter_map(|line| read_line(line.strip_suffix('\n')?)) {
        if part.bytes == 0 {
            parts.remove(&name);
        } else {
            parts.insert(name, part);
        }
    }
    parts
}

fn read_line(line: &str) -> Option<(String, Partial)> {
    let mut fields = line.splitn(7, ' ');
    let name = fields.next().filter(|name| is_plain_name(name))?;
    let identity = fields.next().filter(|text| text.len() == 16)?;
    let part = Partial {
        identity: u64::from_str_radix(identity, 16).ok()?,
        bytes: fields.next()?.parse().ok()?,
        total: fields.next()?.parse().ok()?,
        file: match fields.next()? {
            "-" => None,
            size => Some(size.parse().ok()?),
        },
        validator: match (fields.next()?, fields.next()?) {
            ("tag", text) => Validator::Tag(text.to_owned()),
            ("date", text) => Validator::Date(text.to_owned()),
            ("none", _) => Validator::None,
            _ => return None,
        },
    };
    let is_known = part.validator != Validator::None || part.is_whole();
    (part.bytes <= part.total && is_known).then(|| (name.to_owned(), part))
}

/// The list is only ever about files in its own folder.
fn is_plain_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['/', '\\'])
}

/// The name of a piece's file until the piece is complete.
pub(crate) fn part_name(piece: &str) -> String {
    format!("{piece}.part")
}

fn line(name: &str, part: &Partial) -> String {
    let file = part
        .file
        .map_or_else(|| "-".to_owned(), |size| size.to_string());
    let kind = match part.validator {
        Validator::Tag(_) => "tag",
        Validator::Date(_) => "date",
        Validator::None => "none",
    };
    format!(
        "{name} {:016x} {} {} {file} {kind} {}\n",
        part.identity,
        part.bytes,
        part.total,
        part.validator.as_str()
    )
}

/// Adds what is there of a piece to the list. One caller at a time.
///
/// Blocks.
pub(crate) fn add(folder: &Path, name: &str, part: &Partial) -> io::Result<()> {
    let path = folder.join(FILE_NAME);
    // Not kept open: that would keep the folder from being removed on some
    // systems, and it is a few times a minute.
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    let mut text = String::new();
    if file.metadata()?.len() == 0 {
        text = format!("{HEADER}\n");
    }
    // One write: a line is either there or not.
    text.push_str(&line(name, part));
    file.write_all(text.as_bytes())?;
    if part.bytes == 0 {
        // What it takes back must be gone before the file changes.
        file.sync_data()?;
    }
    Ok(())
}

/// Writes the list, or removes it when there is nothing to list.
///
/// Blocks.
pub(crate) fn save<'a>(
    folder: &Path,
    parts: impl Iterator<Item = (&'a str, &'a Partial)>,
) -> io::Result<()> {
    let mut text = format!("{HEADER}\n");
    let empty = text.len();
    for (name, part) in parts {
        text.push_str(&line(name, part));
    }
    if text.len() == empty {
        return remove(folder);
    }
    let fresh = folder.join(format!("{FILE_NAME}.part"));
    let written = File::create(&fresh)
        .and_then(|mut file| {
            file.write_all(text.as_bytes())?;
            file.sync_data()
        })
        .and_then(|()| fs::rename(&fresh, folder.join(FILE_NAME)));
    if written.is_err() {
        let _ = fs::remove_file(&fresh);
    }
    written
}

/// Blocks.
pub(crate) fn remove(folder: &Path) -> io::Result<()> {
    match fs::remove_file(folder.join(FILE_NAME)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Removes the list of `folder` if nothing on it is there. True when the
/// folder is without one now. Blocks.
pub(crate) fn remove_if_empty(folder: &Path) -> bool {
    load(folder).is_ok_and(|parts| parts.is_empty()) && remove(folder).is_ok()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn part(bytes: u64, validator: Validator) -> Partial {
        Partial {
            identity: 0x9f3a,
            bytes,
            total: 900,
            file: None,
            validator,
        }
    }

    #[test]
    fn what_is_listed_is_read_back_if_the_file_bears_it_out() {
        let folder: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/allmedia-stream-tests")
            .join(format!("parts-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        assert!(load(&folder).unwrap().is_empty());

        let tag = part(5, Validator::Tag("\"a b\"".to_owned()));
        let date = "Wed, 21 Oct 2015 07:28:00 GMT".to_owned();
        let mut dated = part(7, Validator::Date(date));
        dated.file = Some(4000);
        save(&folder, [("a.ts", &tag), ("b.ts", &dated)].into_iter()).unwrap();
        fs::write(folder.join("a.ts.part"), "12345").unwrap();
        // Shorter than the list says.
        fs::write(folder.join("b.ts.part"), "123456").unwrap();
        let read = load(&folder).unwrap();
        assert_eq!(read.len(), 1);
        assert_eq!(read["a.ts"], tag);
        fs::write(folder.join("b.ts.part"), "1234567").unwrap();
        assert_eq!(load(&folder).unwrap()["b.ts"], dated);
        assert!(!remove_if_empty(&folder));

        save(&folder, std::iter::empty()).unwrap();
        assert!(!folder.join(FILE_NAME).exists());
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn the_last_line_about_a_piece_counts() {
        let folder: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/allmedia-stream-tests")
            .join(format!("parts-added-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("a.ts.part"), "123456789").unwrap();
        let tag = |bytes| part(bytes, Validator::Tag("\"a\"".to_owned()));
        add(&folder, "a.ts", &tag(5)).unwrap();
        add(&folder, "a.ts", &tag(8)).unwrap();
        // The file has a byte more by now, which nobody vouches for.
        assert_eq!(load(&folder).unwrap()["a.ts"], tag(8));
        add(&folder, "a.ts", &tag(0)).unwrap();
        assert!(load(&folder).unwrap().is_empty());
        add(&folder, "a.ts", &tag(2)).unwrap();
        assert_eq!(load(&folder).unwrap()["a.ts"], tag(2));
        fs::remove_file(folder.join("a.ts.part")).unwrap();
        assert!(remove_if_empty(&folder));
        assert!(!folder.join(FILE_NAME).exists());
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_line_that_is_cut_or_makes_no_sense_does_not_count() {
        let whole = "allmedia-stream-parts 1\na.ts 0000000000009f3a 5 900 - tag \"x\"\n";
        assert_eq!(parse(whole).len(), 1);
        // Nobody could go on with it, unless there is nothing left to ask for.
        let unnamed = whole.replace("tag \"x\"", "none -");
        assert!(parse(&unnamed).is_empty());
        assert_eq!(parse(&unnamed.replace(" 5 ", " 900 ")).len(), 1);
        for cut in "allmedia-stream-parts 1\n".len()..whole.len() {
            assert!(parse(&whole[..cut]).is_empty(), "cut at {cut}");
        }
        for (from, to) in [
            ("a.ts", "../a.ts"),
            (" 5 ", " 0 "),
            (" 5 ", " 901 "),
            ("tag", "etag"),
            ("parts 1", "parts 2"),
        ] {
            assert!(parse(&whole.replace(from, to)).is_empty(), "{from} -> {to}");
        }
    }
}
