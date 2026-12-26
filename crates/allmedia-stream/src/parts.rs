//! The beginnings of pieces that a fetch keeps when it is stopped.
//!
//! A piece that was stopped in the middle stays under its temporary name, and
//! the next fetch asks for the rest of it alone. That works when the server
//! sends parts of files and says something by which a file can be known
//! again: a strong `ETag` or a `Last-Modified`. The next answer has to be for
//! exactly the bytes that are missing and must not contradict what is
//! known, otherwise the piece starts again.
//!
//! What is kept is what the server sent. A piece under AES-128 is decrypted
//! only when all of it is there, so its beginning is kept encrypted and goes
//! on like any other. The one moment that is lost is that of the decrypting:
//! a piece that is stopped there starts again, because its file may hold
//! either kind of bytes by then.
//!
//! A small text file lists them:
//!
//! ```text
//! allmedia-stream-parts 1
//! seg-000004.ts 9f3ac0d2e41b7a55 81920 220400 - tag "5e1f-1a2b"
//! ```
//!
//! The fields are the piece's file name, its identity, the bytes that are
//! there, the bytes it has, those of the file it is a part of (`-` when nobody
//! said), and what the server said the file is known by. The list is written
//! when a fetch ends without a result, and removed when the next one begins to
//! change the files. So after a crash there is no list, and pieces that were
//! under way start again: how much of them had reached the disk is not known.

use std::{
    collections::HashMap,
    fs::{self, File},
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
/// on loses a few seconds.
pub(crate) const WORTH_KEEPING: u64 = 512 * 1024;

/// What a file on a server can be known again by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Validator {
    /// A strong `ETag`.
    Tag(String),
    /// A `Last-Modified`.
    Date(String),
}

impl Validator {
    /// The better one of those in the answer.
    fn of(response: &NetResponse) -> Option<Self> {
        let text = |name: HeaderName| {
            let value = response.headers().get(name)?.to_str().ok()?.trim();
            (!value.is_empty()).then(|| value.to_owned())
        };
        // A weak one does not promise the same bytes.
        let tag = text(ETAG).filter(|tag| tag.starts_with('"'));
        tag.map(Self::Tag)
            .or_else(|| text(LAST_MODIFIED).map(Self::Date))
    }

    /// As it is sent in `If-Range`.
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Tag(text) | Self::Date(text) => text,
        }
    }

    /// Whether the answer is about another file. One that says nothing is
    /// not: it was asked for the rest on the condition that the file is the
    /// same.
    pub(crate) fn is_contradicted_by(&self, response: &NetResponse) -> bool {
        match (self, Self::of(response)) {
            (Self::Tag(ours), Some(Self::Tag(theirs))) => *ours != theirs,
            (Self::Date(ours), Some(Self::Date(theirs))) => *ours != theirs,
            _ => false,
        }
    }
}

/// The beginning of a piece.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Partial {
    pub(crate) identity: u64,
    /// Bytes that are on disk.
    pub(crate) bytes: u64,
    /// Bytes the piece has.
    pub(crate) total: u64,
    /// The size of the file it is a part of.
    pub(crate) file: Option<u64>,
    pub(crate) validator: Validator,
}

impl Partial {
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
        fs::metadata(folder.join(part_name(name)))
            .is_ok_and(|file| file.is_file() && file.len() == part.bytes)
    });
    Ok(parts)
}

fn parse(text: &str) -> HashMap<String, Partial> {
    let mut lines = text.split_inclusive('\n');
    if lines.next().map(str::trim_end) != Some(HEADER) {
        return HashMap::new();
    }
    // A last line without an end is not finished.
    lines
        .filter_map(|line| read_line(line.strip_suffix('\n')?))
        .collect()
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
            _ => return None,
        },
    };
    let is_beginning = part.bytes > 0 && part.bytes <= part.total;
    is_beginning.then(|| (name.to_owned(), part))
}

/// The list is only ever about files in its own folder.
fn is_plain_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['/', '\\'])
}

/// The name of a piece's file until the piece is complete.
pub(crate) fn part_name(piece: &str) -> String {
    format!("{piece}.part")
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
        let file = part
            .file
            .map_or_else(|| "-".to_owned(), |size| size.to_string());
        let kind = match part.validator {
            Validator::Tag(_) => "tag",
            Validator::Date(_) => "date",
        };
        text.push_str(&format!(
            "{name} {:016x} {} {} {file} {kind} {}\n",
            part.identity,
            part.bytes,
            part.total,
            part.validator.as_str()
        ));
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

/// Whether `folder` has a list. Blocks.
pub(crate) fn is_there(folder: &Path) -> bool {
    folder.join(FILE_NAME).exists()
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

        assert!(is_there(&folder));
        save(&folder, std::iter::empty()).unwrap();
        assert!(!is_there(&folder));
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_line_that_is_cut_or_makes_no_sense_does_not_count() {
        let whole = "allmedia-stream-parts 1\na.ts 0000000000009f3a 5 900 - tag \"x\"\n";
        assert_eq!(parse(whole).len(), 1);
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
