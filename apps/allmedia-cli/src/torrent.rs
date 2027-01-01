//! Torrents on the command line: one that the command names itself, as a
//! magnet link or a torrent file on the disk, and what is said of any while it
//! is downloaded. That a web link leads to one shows only when it is read.

use std::{
    fs::File,
    io::{ErrorKind, Read},
    path::Path,
    sync::Arc,
};

use allmedia_core::{
    JobProgress, TorrentEntry, TorrentFacts, TorrentInfo, TorrentStage, TorrentTrouble,
};
use allmedia_torrent::{Magnet, Metainfo, tracker::TrackerName};

use crate::{
    Result,
    dest::fingerprint,
    failure::plain,
    stop::Stop,
    ui::{self, Size},
};

/// The largest torrent file that is read, as in the core.
pub(crate) const MOST_BYTES: usize = 32 << 20;

/// A torrent file on the disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OnDisk {
    pub(crate) bytes: Arc<[u8]>,
    metainfo: Box<Metainfo>,
}

impl OnDisk {
    pub(crate) fn read(path: &Path) -> Result<Self> {
        let shown = path.display();
        let failed = |e: std::io::Error| {
            Stop::failed(format!("couldn't read {shown}: {}", plain(&e.to_string())))
        };
        // Before it is opened: a pipe that nobody writes to would wait for
        // ever.
        match path.metadata() {
            Ok(about) if about.is_file() => {}
            Ok(_) => return Err(Stop::usage(format!("{shown} is no file"))),
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Err(Stop::usage(format!("there is no file {shown}")));
            }
            Err(e) => return Err(failed(e)),
        }
        let mut bytes = Vec::new();
        let file = File::open(path).map_err(failed)?;
        (file.take(MOST_BYTES as u64).read_to_end(&mut bytes)).map_err(failed)?;
        let metainfo = Metainfo::from_bytes(&bytes)
            .map_err(|e| Stop::failed(format!("{shown} is no torrent file, or damaged: {e}")))?;
        Ok(Self {
            bytes: bytes.into(),
            metainfo: Box::new(metainfo),
        })
    }

    /// Stands for this torrent file in the name of its record, wherever it is
    /// and whatever it is called. Not the hash of the torrent: another file of
    /// the same torrent can name trackers that work where these don't.
    pub(crate) fn key(&self) -> String {
        format!("torrent file {}", fingerprint(&self.bytes))
    }

    pub(crate) fn info(&self) -> TorrentInfo {
        info(&self.metainfo)
    }
}

/// Whether the file behind a link is a torrent, by its name or its type, as
/// the core goes by them.
pub(crate) fn is_one(name: &str, kind: Option<&str>) -> bool {
    let end = Path::new(name).extension();
    end.is_some_and(|end| end.eq_ignore_ascii_case("torrent"))
        || kind.is_some_and(|kind| kind.eq_ignore_ascii_case("application/x-bittorrent"))
}

/// What a torrent file says, in the words of the core.
pub(crate) fn info(metainfo: &Metainfo) -> TorrentInfo {
    let info = metainfo.info();
    let mut told = TorrentInfo::default();
    told.name = info.name().to_owned();
    told.info_hash = info.info_hash().to_string();
    told.is_private = info.is_private();
    told.trackers = names(metainfo.tracker_tiers().into_iter().flatten());
    let files = info.files().iter().enumerate();
    // What only fills a piece up is no file.
    let files = files.filter(|(_, file)| !file.is_padding());
    told.files = files
        .map(|(index, file)| {
            let mut entry = TorrentEntry::default();
            entry.index = index;
            entry.path = match file.path() {
                [] => vec![info.name().to_owned()],
                path => path.to_vec(),
            };
            entry.length = file.length();
            entry
        })
        .collect();
    told.size = told.files.iter().map(|file| file.length).sum();
    told
}

/// Trackers by scheme and host, each once. The rest of a link can hold a key.
fn names<'a>(links: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut names = Vec::new();
    for link in links {
        let name = TrackerName::of(link).to_string();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// What `amd info` prints about a torrent of which all is known.
pub(crate) fn describe(torrent: &TorrentInfo) -> String {
    let mut lines = vec![
        format!("name:        {}", ui::one_line(&torrent.name)),
        format!("info hash:   {}", torrent.info_hash),
        format!(
            "size:        {} ({} bytes)",
            ui::bytes(torrent.size),
            torrent.size
        ),
        format!("trackers:    {}", list(&torrent.trackers)),
    ];
    if torrent.is_private {
        lines.push("private:     yes (only its trackers name others who have it)".into());
    }
    lines.push(format!("files:       {}\n", torrent.files.len()));
    let sizes: Vec<_> = torrent.files.iter().map(|f| ui::bytes(f.length)).collect();
    let width = sizes.iter().map(String::len).max().unwrap_or(0);
    for (size, file) in sizes.iter().zip(&torrent.files) {
        let path = ui::one_line(&file.path.join("/"));
        lines.push(format!("  {size:>width$}  {path}"));
    }
    lines.push(
        "\n`amd get` downloads all of them, and gives nothing to others afterwards.\n".into(),
    );
    lines.join("\n")
}

/// What a magnet link says itself. For more, others who have the torrent have
/// to be asked, and with that the download begins.
pub(crate) fn describe_magnet(magnet: &Magnet) -> String {
    let name = magnet.name().map_or("unknown".to_owned(), ui::one_line);
    let size = match magnet.length() {
        Some(size) => format!("{} ({size} bytes), as the link says", ui::bytes(size)),
        None => "unknown".to_owned(),
    };
    let trackers = names(magnet.trackers().iter().map(String::as_str));
    format!(
        "name:        {name}\ninfo hash:   {}\nsize:        {size}\ntrackers:    {}\n\
         files:       unknown\n\n\
         A magnet link doesn't say what is in the torrent. `amd get` asks others who have it.\n",
        magnet.info_hash(),
        list(&trackers)
    )
}

fn list(names: &[String]) -> String {
    match names {
        [] => "none".to_owned(),
        names => ui::one_line(&names.join(", ")),
    }
}

/// How many files there are and how large they are, as far as that is known.
pub(crate) fn amount(torrent: &TorrentFacts, size: Size) -> String {
    match torrent.files {
        Some((files, _)) if files > 1 => format!("{files} files, {size}"),
        _ => size.to_string(),
    }
}

/// Whether nothing of what the last run left can be used, once that is known:
/// the files are looked at first.
pub(crate) fn started_over(torrent: &TorrentFacts, p: &JobProgress) -> Option<bool> {
    let is_known = torrent.stage == TorrentStage::Downloading;
    is_known.then_some(p.downloaded == 0)
}

pub(crate) fn is_checking(torrent: Option<&TorrentFacts>) -> bool {
    torrent.is_some_and(|torrent| matches!(torrent.stage, TorrentStage::Checking { .. }))
}

/// Why nothing arrives, in place of the speed. `time` is for how long.
pub(crate) fn silence(torrent: &TorrentFacts, p: &JobProgress, time: &str) -> String {
    match (torrent.trouble, p.connections) {
        (Some(TorrentTrouble::TrackersRefused), _) => {
            "its trackers don't serve this torrent, still looking for others who have it".into()
        }
        (_, 0) => format!("nobody to download from for {time}, still looking"),
        (_, n) => format!("no data from {} for {time}, still trying", peers(n)),
    }
}

pub(crate) fn peers(count: u16) -> String {
    match count {
        1 => "1 peer".to_owned(),
        n => format!("{n} peers"),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_magnet_link_is_described_without_the_keys_of_its_trackers() {
        const HASH: &str = "a9993e364706816aba3e25717850c26c9cd0d89d";
        let link = format!(
            "magnet:?xt=urn:btih:{HASH}&dn=Some%0Afile.iso&xl=1536\
             &tr=https%3A%2F%2Ft.example%2Ftok3n%2Fannounce&tr=udp%3A%2F%2Fu.example%3A69%2Ftok3n\
             &tr=https%3A%2F%2Ft.example%2Fother"
        );
        let text = describe_magnet(&Magnet::parse(&link).unwrap());
        let begin = format!(
            "name:        Some file.iso\ninfo hash:   {HASH}\n\
             size:        1.50 KB (1536 bytes), as the link says\n\
             trackers:    https://t.example, udp://u.example:69\nfiles:       unknown\n"
        );
        assert!(text.starts_with(&begin), "{text}");

        let bare = format!("magnet:?xt=urn:btih:{HASH}");
        let text = describe_magnet(&Magnet::parse(&bare).unwrap());
        let begin = format!(
            "name:        unknown\ninfo hash:   {HASH}\nsize:        unknown\n\
             trackers:    none\nfiles:       unknown\n"
        );
        assert!(text.starts_with(&begin), "{text}");
    }

    #[test]
    fn what_keeps_a_torrent_waiting_is_said() {
        let mut torrent = TorrentFacts::default();
        let mut p = JobProgress {
            id: allmedia_core::JobId::new(),
            downloaded: 0,
            total: Some(1000),
            speed: 0,
            connections: 0,
            eta_secs: None,
            ranges: None,
        };
        let nobody = "nobody to download from for 12 s, still looking";
        assert_eq!(silence(&torrent, &p, "12 s"), nobody);
        p.connections = 1;
        let one = "no data from 1 peer for 12 s, still trying";
        assert_eq!(silence(&torrent, &p, "12 s"), one);
        torrent.trouble = Some(TorrentTrouble::TrackersRefused);
        assert!(silence(&torrent, &p, "12 s").starts_with("its trackers don't serve"));

        // While the files are looked at, nobody knows.
        torrent.stage = TorrentStage::Checking {
            percent: 0,
            checked: 0,
            pieces: 9,
        };
        assert_eq!(started_over(&torrent, &p), None);
        torrent.stage = TorrentStage::Downloading;
        assert_eq!(started_over(&torrent, &p), Some(true));
        p.downloaded = 1;
        assert_eq!(started_over(&torrent, &p), Some(false));
    }
}
