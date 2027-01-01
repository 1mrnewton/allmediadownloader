//! The list of a complete stream's pieces, kept in the work folder.
//!
//! The finish needs the pieces in their order, and it may run long after the
//! fetch, after a pause or a restart. Fetching again would tell the order,
//! but it asks the server, whose link may have run out by then. So the list
//! is written when the fetch ends. It is not in the resume record, because a
//! long stream has many thousand pieces.

use std::{
    io,
    path::{Component, Path, PathBuf},
};

use allmedia_media::Container;
use allmedia_stream::Fetched;
use serde::{Deserialize, Serialize};

use crate::folder::{read_json, size_of, write_json};

/// The pieces of a complete stream.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Pieces {
    pub(crate) init: Option<PathBuf>,
    pub(crate) segments: Vec<PathBuf>,
    /// What the pieces turned out to be, when that could be told.
    pub(crate) container: Option<Container>,
    /// The periods of a DASH stream: see
    /// [`Fetched::periods`](allmedia_stream::Fetched::periods). Empty for
    /// every other stream.
    pub(crate) periods: Vec<Period>,
    pub(crate) bytes: u64,
}

/// One period; see [`PeriodTimes`](allmedia_stream::PeriodTimes).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub(crate) struct Period {
    pub(crate) first: usize,
    pub(crate) start: Option<f64>,
    pub(crate) shift: Option<f64>,
    /// Not in the lists of older versions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) end: Option<f64>,
}

/// The stored form: names inside the stream's folder, and sizes.
#[derive(Debug, Serialize, Deserialize)]
struct List {
    init: Option<(String, u64)>,
    segments: Vec<(String, u64)>,
    kind: Kind,
    /// Not in the lists of older versions, which knew no DASH.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    periods: Vec<Period>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Ts,
    Mp4,
    WebM,
    Aac,
    Mp3,
    Unknown,
}

/// Where the list of the stream in `folder` is: beside it, because what is
/// in the folder is the fetcher's affair.
fn list_path(folder: &Path) -> PathBuf {
    folder.with_extension("pieces")
}

/// Writes the list for a fetch that ended well. Blocks.
pub(crate) fn save(folder: &Path, fetched: &Fetched) -> io::Result<u64> {
    let named = |path: &PathBuf| -> io::Result<(String, u64)> {
        let name = path.strip_prefix(folder).ok().and_then(Path::to_str);
        let name = name.filter(|name| is_inside(name));
        let size = size_of(path);
        name.map(str::to_owned).zip(size).ok_or_else(|| {
            io::Error::other(format!("{} is no piece of the stream", path.display()))
        })
    };
    let list = List {
        init: fetched.init.as_ref().map(named).transpose()?,
        segments: fetched
            .segments
            .iter()
            .map(named)
            .collect::<Result<_, _>>()?,
        kind: match fetched.container {
            allmedia_stream::Container::MpegTs => Kind::Ts,
            allmedia_stream::Container::FragmentedMp4 => Kind::Mp4,
            allmedia_stream::Container::WebM => Kind::WebM,
            allmedia_stream::Container::Aac => Kind::Aac,
            allmedia_stream::Container::Mp3 => Kind::Mp3,
            _ => Kind::Unknown,
        },
        periods: (fetched.periods.iter())
            .map(|period| Period {
                first: period.first,
                start: period.start,
                shift: period.shift,
                end: period.end,
            })
            .collect(),
    };
    write_json(&list_path(folder), &list)?;
    let all = list.init.iter().chain(&list.segments);
    Ok(all.map(|(_, size)| size).sum())
}

/// The pieces, if the stream was fetched to its end and every one is still
/// there with its size. Blocks.
pub(crate) fn load(folder: &Path) -> Option<Pieces> {
    let list: List = read_json(&list_path(folder))?;
    let mut bytes = 0;
    let mut there = |(name, size): (String, u64)| {
        let path = folder.join(&name);
        let whole = is_inside(&name) && size_of(&path) == Some(size);
        bytes += size;
        whole.then_some(path)
    };
    let init = match list.init {
        Some(init) => Some(there(init)?),
        None => None,
    };
    let segments: Vec<PathBuf> = list
        .segments
        .into_iter()
        .map(there)
        .collect::<Option<_>>()?;
    if segments.is_empty() && init.is_none() {
        return None;
    }
    Some(Pieces {
        init,
        segments,
        container: match list.kind {
            Kind::Ts => Some(Container::Ts),
            Kind::Mp4 => Some(Container::Mp4),
            Kind::WebM => Some(Container::WebM),
            Kind::Aac => Some(Container::Aac),
            Kind::Mp3 => Some(Container::Mp3),
            Kind::Unknown => None,
        },
        periods: list.periods,
        bytes,
    })
}

/// Forgets that the stream was complete. Blocks.
pub(crate) fn forget(folder: &Path) -> io::Result<()> {
    match std::fs::remove_file(list_path(folder)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Whether a name stays inside the folder it is joined to.
fn is_inside(name: &str) -> bool {
    let mut steps = Path::new(name).components().peekable();
    steps.peek().is_some() && steps.all(|step| matches!(step, Component::Normal(_)))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn a_list_counts_only_while_every_piece_is_there() {
        let home = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/allmedia-assemble-tests")
            .join(format!("unit-pieces-{}", std::process::id()));
        let folder = home.join("part-0");
        fs::create_dir_all(&folder).expect("a folder");
        for (name, text) in [
            ("init.mp4", "init"),
            ("seg-0.m4s", "one"),
            ("seg-1.m4s", "two"),
        ] {
            fs::write(folder.join(name), text).expect("write");
        }
        assert_eq!(load(&folder), None);

        let period = |first, start| Period {
            first,
            start,
            shift: start.map(|start| start - 1.5),
            end: start.map(|start| start + 4.0),
        };
        let periods = [period(0, Some(0.0)), period(1, None)];
        let list = |last: &str| List {
            init: Some(("init.mp4".into(), 4)),
            segments: vec![("seg-0.m4s".into(), 3), (last.into(), 3)],
            kind: Kind::Mp4,
            periods: periods.to_vec(),
        };
        write_json(&list_path(&folder), &list("seg-1.m4s")).expect("written");
        let pieces = load(&folder).expect("complete");
        assert_eq!(pieces.bytes, 10);
        assert_eq!(pieces.container, Some(Container::Mp4));
        assert_eq!(pieces.segments[1], folder.join("seg-1.m4s"));
        assert_eq!(pieces.periods, periods);

        // As it was written before there were periods in it.
        let old =
            r#"{"init":["init.mp4",4],"segments":[["seg-0.m4s",3],["seg-1.m4s",3]],"kind":"mp4"}"#;
        fs::write(list_path(&folder), old).expect("write");
        let before = load(&folder).expect("complete");
        assert_eq!(before.segments, pieces.segments);
        assert_eq!(before.periods, []);

        // Cut short, gone, or not in the folder at all.
        fs::write(folder.join("seg-1.m4s"), "tw").expect("write");
        assert_eq!(load(&folder), None);
        fs::write(home.join("other"), "two").expect("write");
        write_json(&list_path(&folder), &list("../other")).expect("written");
        assert_eq!(load(&folder), None);

        forget(&folder).expect("removed");
        forget(&folder).expect("nothing to remove");
        assert!(!list_path(&folder).exists());
        fs::remove_dir_all(home).expect("clean up");
    }
}
