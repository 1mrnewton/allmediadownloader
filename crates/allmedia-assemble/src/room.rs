//! Whether the disk has room for what an assembly still needs.
//!
//! A stream is on disk twice at the end: as pieces and as the finished file.
//! One that is merged with another part is there a third time for a while,
//! joined to one file. No media backend can do with less, as none of them lets
//! go of an input before its output is complete. So the disk is asked for all
//! of that, before the first piece and again when the estimate grows.
//!
//! Sound without a container is joined as well when it is alone. Beside a
//! picture it is there once more: its pieces are put into one file, and that is
//! made an M4A for the merge. This counts if the names of the pieces or the
//! manifest say that it is such sound. Where only the pieces themselves do, it
//! is not known in time.

use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use allmedia_media::Container;
use allmedia_stream::{BoxFuture, NoRoom, Room};
use tokio::sync::watch;

use crate::{Assembly, Part, assembly::absolute, folder::blocking, packed, shared::Shared};

/// Left free on top of what is needed, as the engine does for a file.
const RESERVE: u64 = 8 * 1024 * 1024;

/// How much of a part there will be, and is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Size {
    pub(crate) total: u64,
    pub(crate) there: u64,
    /// How many files of its size are made of its pieces before the result is.
    pub(crate) copies: u64,
}

/// See [`Size::copies`]. `home` is that of sound without a container, and
/// `is_alone` says that there is no other part.
pub(crate) fn copies(is_stream: bool, home: Option<Container>, is_alone: bool) -> u64 {
    match (is_stream, home, is_alone) {
        (false, ..) | (true, None, true) => 0,
        // An MP3 is joined like any other stream.
        (true, Some(Container::M4a), false) => 2,
        (true, ..) => 1,
    }
}

/// What is still to be written for parts of these sizes: beside the finished
/// file, and that file.
pub(crate) fn to_write(parts: &[Size]) -> (u64, u64) {
    let sum = |bytes: &dyn Fn(&Size) -> u64| {
        let all = parts.iter().map(bytes);
        all.fold(0, u64::saturating_add)
    };
    let missing = sum(&|part| part.total.saturating_sub(part.there));
    let joined = sum(&|part| part.total.saturating_mul(part.copies));
    (missing.saturating_add(joined), sum(&|part| part.total))
}

/// What an assembly needs on its disks, as far as its parts have said.
#[derive(Debug)]
pub(crate) struct Space {
    work: PathBuf,
    dest: PathBuf,
    shared: Arc<Shared>,
    /// See [`Size::copies`], for each part.
    copies: Vec<u64>,
    /// Of each stream part, how large it said it is.
    said: Mutex<Vec<Option<u64>>>,
    /// See [`Space::expect`].
    unheard: watch::Sender<HashSet<usize>>,
    /// Says how much is free.
    free: fn(&Path) -> io::Result<u64>,
}

/// The view of one stream part on it.
#[derive(Debug)]
pub(crate) struct PartRoom {
    space: Arc<Space>,
    index: usize,
}

impl Space {
    pub(crate) fn new(assembly: &Assembly, shared: Arc<Shared>) -> Arc<Self> {
        let is_alone = assembly.parts.len() == 1;
        let of_part = |part: &Part| copies(part.is_stream(), packed::home(part.input()), is_alone);
        Arc::new(Self {
            work: absolute(&assembly.work),
            dest: absolute(&assembly.dest),
            shared,
            copies: assembly.parts.iter().map(of_part).collect(),
            said: Mutex::new(vec![None; assembly.parts.len()]),
            unheard: watch::Sender::default(),
            free: |path| allmedia_engine::free_space(path),
        })
    }

    pub(crate) fn of_part(self: &Arc<Self>, index: usize) -> PartRoom {
        PartRoom {
            space: Arc::clone(self),
            index,
        }
    }

    /// These streams are about to say how large they are, and the first check
    /// of each waits until all have. Without that the smaller one of two would
    /// begin while the larger one is still looking at its playlist.
    pub(crate) fn expect(&self, streams: impl IntoIterator<Item = usize>) {
        self.unheard.send_modify(|unheard| unheard.extend(streams));
    }

    /// The stream at `index` has said its size, or has ended.
    pub(crate) fn heard(&self, index: usize) {
        self.unheard
            .send_if_modified(|unheard| unheard.remove(&index));
    }

    async fn all_are_heard(&self) {
        let mut unheard = self.unheard.subscribe();
        tokio::select! {
            _ = unheard.wait_for(HashSet::is_empty) => {}
            // The fetch ends by itself then.
            () = self.shared.halted() => {}
        }
    }

    fn said(&self) -> MutexGuard<'_, Vec<Option<u64>>> {
        self.said.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn sizes(&self) -> Vec<Size> {
        let said = self.said();
        let known = |(index, said): (usize, &Option<u64>)| {
            let (total, there) = self.shared.size(index);
            Size {
                // A part that has said nothing yet asks when it knows.
                total: total.or(*said).unwrap_or(there).max(there),
                there,
                copies: self.copies[index],
            }
        };
        said.iter().enumerate().map(known).collect()
    }
}

impl Room for PartRoom {
    fn check(&self, total: u64, there: u64) -> BoxFuture<'_, Result<(), NoRoom>> {
        let space = Arc::clone(&self.space);
        space.said()[self.index] = Some(total.max(there));
        space.heard(self.index);
        Box::pin(async move {
            space.all_are_heard().await;
            let look = move || {
                let same = is_same_disk(&space.work, &space.dest);
                // The parts first: what arrives in between is then counted
                // twice and not never.
                let sizes = space.sizes();
                fits(&sizes, same, |at| {
                    let path = match at {
                        At::Work => &space.work,
                        At::Dest => &space.dest,
                    };
                    (space.free)(path).ok()
                })
            };
            // One that can't be asked may try.
            blocking(look).await.unwrap_or(Ok(()))
        })
    }
}

/// Where something is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum At {
    Work,
    Dest,
}

/// Whether what is missing of parts of these sizes fits, with all that is made
/// of them. `free` says how much is free, if the disk tells.
fn fits(parts: &[Size], same_disk: bool, free: impl Fn(At) -> Option<u64>) -> Result<(), NoRoom> {
    let (work, result) = to_write(parts);
    let enough = |needed: u64, at: At| {
        let needed = needed.saturating_add(RESERVE);
        match free(at) {
            Some(free) if free < needed => Err(NoRoom { needed, free }),
            _ => Ok(()),
        }
    };
    if same_disk {
        return enough(work.saturating_add(result), At::Work);
    }
    enough(work, At::Work)?;
    enough(result, At::Dest)
}

/// Whether two paths are on one disk, or would be. They count as that when
/// nobody says otherwise: the work folder is most often beside the result.
fn is_same_disk(one: &Path, other: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let disk = |path: &Path| {
            let mut above = path.ancestors();
            above
                .find_map(|path| std::fs::metadata(path).ok())
                .map(|found| found.dev())
        };
        match (disk(one), disk(other)) {
            (Some(one), Some(other)) => one == other,
            _ => true,
        }
    }
    // By the drive's letter.
    #[cfg(not(unix))]
    {
        one.components().next() == other.components().next()
    }
}

#[cfg(test)]
mod tests {
    use allmedia_media::{AudioCodec, StreamDesc, VideoCodec};
    use allmedia_net::{Net, NetConfig, Url};
    use allmedia_stream::StreamRequest;

    use super::*;
    use crate::{
        Finish, HlsStream,
        record::{PartRecord, Saved},
    };

    const MIB: u64 = 1024 * 1024;

    fn stream(total: u64, there: u64) -> Size {
        Size {
            total: total * MIB,
            there: there * MIB,
            copies: 0,
        }
    }

    fn joined(total: u64, there: u64) -> Size {
        Size {
            copies: 1,
            ..stream(total, there)
        }
    }

    fn needed(parts: &[Size], same_disk: bool, free: [u64; 2]) -> Option<(u64, u64)> {
        let free = |at| Some(free[usize::from(at == At::Dest)] * MIB);
        let none = fits(parts, same_disk, free).err()?;
        Some((none.needed / MIB, none.free / MIB))
    }

    #[test]
    fn a_stream_alone_needs_room_for_its_pieces_and_the_result() {
        assert_eq!(needed(&[stream(100, 0)], true, [208, 0]), None);
        assert_eq!(needed(&[stream(100, 0)], true, [207, 0]), Some((208, 207)));
        // What is there is there.
        assert_eq!(needed(&[stream(100, 60)], true, [148, 0]), None);
        assert_eq!(needed(&[stream(100, 60)], true, [147, 0]), Some((148, 147)));
    }

    #[test]
    fn a_stream_that_is_merged_is_there_once_more() {
        // Missing 105, joined 100, the result 110, and the reserve.
        let parts = [joined(100, 0), stream(10, 5)];
        assert_eq!(needed(&parts, true, [323, 0]), None);
        assert_eq!(needed(&parts, true, [322, 0]), Some((323, 322)));
        // On two disks each has its own.
        assert_eq!(needed(&parts, false, [213, 118]), None);
        assert_eq!(needed(&parts, false, [212, 118]), Some((213, 212)));
        assert_eq!(needed(&parts, false, [213, 117]), Some((118, 117)));
    }

    #[test]
    fn sound_without_a_container_is_joined_when_it_is_alone_too() {
        let home = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/no-such-folder");
        let request = StreamRequest::new(Url::parse("https://a.example/v.m3u8").expect("a url"));
        let net = Net::new(&NetConfig::default()).expect("a client");
        let stream = Arc::new(HlsStream::new(net, request));
        for (from, needed) in [(Container::Mp3, 308), (Container::Mp4, 208)] {
            let sound = StreamDesc::audio(AudioCodec::Mp3).in_container(from);
            let part = Part::stream(stream.clone(), vec![sound]);
            assert_eq!(
                packed::home_of_shape(&part.shape()).is_some(),
                needed == 308
            );
            let record = PartRecord {
                shape: part.shape(),
                saved: Saved::Nothing,
            };
            let finish = Finish::Remux {
                container: Container::Mp3,
            };
            let assembly = Assembly::new(vec![part], finish, home.join("a.mp3"), home.join("work"));
            let space = Space::new(&assembly, Arc::new(Shared::new(vec![(record, true)])));
            space.said()[0] = Some(100 * MIB);
            let (work, result) = to_write(&space.sizes());
            assert_eq!((work + result + RESERVE) / MIB, needed, "{from}");
        }
    }

    /// The pieces of both, the sound as one raw file, both as MP4, the result.
    #[test]
    fn sound_without_a_container_is_there_twice_more_beside_a_picture() {
        let home = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/no-such-folder");
        let request = StreamRequest::new(Url::parse("https://a.example/v.m3u8").expect("a url"));
        let net = Net::new(&NetConfig::default()).expect("a client");
        let stream = Arc::new(HlsStream::new(net, request));
        let picture = StreamDesc::video(VideoCodec::H264).in_container(Container::Ts);
        for (from, needed) in [(Container::Aac, 348), (Container::Mp4, 338)] {
            let sound = StreamDesc::audio(AudioCodec::Aac).in_container(from);
            let parts = vec![
                Part::stream(stream.clone(), vec![picture.clone()]),
                Part::stream(stream.clone(), vec![sound]),
            ];
            let sizes = [100, 10].map(|mib| mib * MIB);
            let records = parts.iter().map(|part| PartRecord {
                shape: part.shape(),
                saved: Saved::Nothing,
            });
            let records = records.map(|record| (record, true)).collect();
            let finish = Finish::Merge {
                container: Container::Mp4,
            };
            let assembly = Assembly::new(parts, finish, home.join("a.mp4"), home.join("work"));
            let space = Space::new(&assembly, Arc::new(Shared::new(records)));
            *space.said() = sizes.map(Some).to_vec();
            let (work, result) = to_write(&space.sizes());
            assert_eq!((work + result + RESERVE) / MIB, needed, "{from}");
        }
    }

    #[test]
    fn a_disk_that_does_not_say_is_tried() {
        assert_eq!(fits(&[stream(1000, 0)], true, |_| None), Ok(()));
        let here = Path::new(env!("CARGO_MANIFEST_DIR"));
        assert!(is_same_disk(here, &here.join("not/there/yet")));
    }
}
