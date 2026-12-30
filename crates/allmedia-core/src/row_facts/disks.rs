//! How much room is on the disks the downloads go to.
//!
//! A disk is asked in a thread of its own, one for each folder, and nobody
//! waits for it: one on the network that has gone away can take minutes, or
//! never answer. The threads are not the runtime's, which would wait for them
//! when it stops. A folder that has not answered is not asked again before it
//! has, and only a few may be without an answer at one time.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    ffi::OsStr,
    fmt, io,
    path::{Component, Path, PathBuf, Prefix},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use allmedia_engine::{allocated, free_space};
use tokio::sync::mpsc;
use tracing::debug;

/// How often the disks are looked at while somebody listens or a download
/// runs. Between two looks a fast download writes a gigabyte, which a
/// warning in time can bear.
pub(super) const LOOK_EVERY: Duration = Duration::from_secs(10);

/// Looks without an answer. As many disks may hang before the others are not
/// looked at any more, which is better than a thread more every few seconds.
const MOST_LOOKS: usize = 8;

/// Left free on top of what the downloads need, as the engine does it.
pub(crate) const SPARE: u64 = 8 << 20;

/// The room on one disk, as [`crate::Conditions`] tells it.
///
/// Built outside this crate only through [`Default`]: more can be known later.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct DiskSpace {
    /// What the system calls the disk, such as "Macintosh HD" or "C:".
    /// `None` where it has no name, as for most disks of a Linux system: then
    /// a folder on it says which one is meant.
    pub name: Option<String>,
    /// The folders on it that count at the moment: the one for new downloads,
    /// and those of the downloads that run, wait for a choice or have failed
    /// because the disk was full. At least one.
    pub folders: Vec<PathBuf>,
    /// The folder for new downloads is on this disk.
    pub is_for_new: bool,
    /// Bytes that can still be written.
    pub free: u64,
    /// How many bytes more the downloads that run need than there are. 0 if
    /// they fit. For one that is put together from parts, the parts count and
    /// the file that is made of them.
    pub missing: u64,
}

impl DiskSpace {
    /// The downloads that run do not all fit.
    pub fn is_low(&self) -> bool {
        self.missing > 0
    }
}

/// What a look at the disk of a folder finds ([`LookAtDisk`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskLook {
    /// The same for all folders on one disk, and for no other disk.
    pub id: String,
    /// As in [`DiskSpace::name`].
    pub name: Option<String>,
    /// As in [`DiskSpace::free`].
    pub free: u64,
}

/// Looks at the disk that a folder is on, or would be on if it were made. It
/// may take as long as it wants: nobody waits for it.
#[derive(Clone)]
pub struct LookAtDisk(Arc<Look>);

type Look = dyn Fn(&Path) -> io::Result<DiskLook> + Send + Sync;

impl LookAtDisk {
    /// Another way than to ask the system, for tests.
    pub fn new(look: impl Fn(&Path) -> io::Result<DiskLook> + Send + Sync + 'static) -> Self {
        Self(Arc::new(look))
    }
}

impl Default for LookAtDisk {
    fn default() -> Self {
        Self::new(look_at)
    }
}

impl fmt::Debug for LookAtDisk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LookAtDisk(..)")
    }
}

/// A folder to look at, and what the downloads that run write there.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Place {
    pub(crate) folder: PathBuf,
    pub(crate) files: Vec<Written>,
}

/// The partial file of a download, or the folder its parts are in.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Written {
    pub(crate) path: PathBuf,
    /// Look also into the folders in it, where the pieces of a stream are.
    /// There can be thousands of them, and what they take up is known: it is
    /// what was downloaded. So this is only for when they are being joined.
    pub(crate) with_pieces: bool,
}

/// What was found in one.
#[derive(Debug)]
pub(crate) struct Seen {
    pub(crate) disk: DiskLook,
    /// The room that its files take up by now. On some file systems a file
    /// has all of its room from the start, whatever was written to it.
    pub(crate) taken: HashMap<PathBuf, u64>,
}

/// The looks of one core, and what they have found.
#[derive(Debug)]
pub(crate) struct Disks {
    look: LookAtDisk,
    every: Duration,
    /// When the last looks began. `None`: there were none.
    last: Option<Instant>,
    /// There is a reason not to wait for the next one.
    is_soon: bool,
    /// The folders of the last looks.
    folders: HashSet<PathBuf>,
    to_ask: VecDeque<Place>,
    /// Folders without an answer yet, and whether it will be too old.
    asked: HashMap<PathBuf, bool>,
    seen: HashMap<PathBuf, Seen>,
    /// Something was found that nobody has thought about yet.
    is_new: bool,
    sender: mpsc::UnboundedSender<(Place, io::Result<Seen>)>,
    answers: mpsc::UnboundedReceiver<(Place, io::Result<Seen>)>,
}

impl Disks {
    pub(crate) fn new(look: LookAtDisk, every: Duration) -> Self {
        let (sender, answers) = mpsc::unbounded_channel();
        Self {
            look,
            every,
            last: None,
            is_soon: false,
            folders: HashSet::new(),
            to_ask: VecDeque::new(),
            asked: HashMap::new(),
            seen: HashMap::new(),
            is_new: false,
            sender,
            answers,
        }
    }

    /// Something has happened that changes the room, or where it counts.
    pub(crate) fn look_soon(&mut self) {
        self.is_soon = true;
    }

    pub(crate) fn is_due(&self, now: Instant) -> bool {
        // Small files can end by the dozen in a second.
        let pause = match self.is_soon {
            true => self.a_moment(),
            false => self.every,
        };
        self.last.is_none() || self.has_passed(pause, now)
    }

    fn a_moment(&self) -> Duration {
        self.every / 10
    }

    /// Whether the last looks began so long ago.
    fn has_passed(&self, pause: Duration, now: Instant) -> bool {
        self.last
            .is_some_and(|last| now.saturating_duration_since(last) >= pause)
    }

    /// Looks at these places, and forgets all others.
    pub(crate) fn look(&mut self, now: Instant, places: Vec<Place>) {
        self.last = Some(now);
        self.is_soon = false;
        self.folders = places.iter().map(|place| place.folder.clone()).collect();
        self.seen.retain(|folder, _| self.folders.contains(folder));
        self.to_ask.clear();
        for place in places {
            match self.asked.get_mut(&place.folder) {
                Some(is_old) => *is_old = true,
                None => self.to_ask.push_back(place),
            }
        }
        self.ask();
    }

    /// Takes what has been found. Returns whether it is time to think about
    /// it: when all disks have answered, or some are slow and others not.
    pub(crate) fn take(&mut self, now: Instant) -> bool {
        while let Ok((place, found)) = self.answers.try_recv() {
            let is_old = self.asked.remove(&place.folder);
            if !self.folders.contains(&place.folder) {
                continue;
            }
            self.is_new = true;
            match found {
                Ok(seen) => {
                    self.seen.insert(place.folder.clone(), seen);
                }
                Err(e) => {
                    debug!(folder = %place.folder.display(), "can't look at the disk: {e}");
                    self.seen.remove(&place.folder);
                }
            }
            if is_old == Some(true) {
                self.to_ask.push_back(place);
            }
        }
        self.ask();
        let is_all = self.to_ask.is_empty()
            && (self.folders.iter()).all(|folder| !self.asked.contains_key(folder));
        let is_time = is_all || self.has_passed(self.a_moment(), now);
        is_time && std::mem::take(&mut self.is_new)
    }

    /// Whether the last looks were at the disk of this folder too.
    pub(crate) fn looked_at(&self, folder: &Path) -> bool {
        self.folders.contains(folder)
    }

    /// The disk of a folder that was looked at.
    pub(crate) fn seen(&self, folder: &Path) -> Option<&Seen> {
        self.seen.get(folder)
    }

    fn ask(&mut self) {
        while self.asked.len() < MOST_LOOKS
            && let Some(place) = self.to_ask.pop_front()
        {
            let folder = place.folder.clone();
            let (look, sender) = (self.look.0.clone(), self.sender.clone());
            let thread = thread::Builder::new().name("allmedia-disk".into());
            let begun = thread.spawn(move || {
                let found = look(&place.folder).map(|disk| Seen {
                    disk,
                    taken: taken(&place.files),
                });
                // The core may be gone by now.
                let _ = sender.send((place, found));
            });
            match begun {
                Ok(_) => {
                    self.asked.insert(folder, false);
                }
                Err(e) => debug!("no thread to look at a disk: {e}"),
            }
        }
    }

    /// What the UIs are told: every disk once, in the order of `needs`. These
    /// are the folders that count, with the bytes that are still to be
    /// written there; the first is the one for new downloads.
    pub(crate) fn space(&self, needs: &[(PathBuf, u64)]) -> Vec<DiskSpace> {
        let mut disks: Vec<(&str, DiskSpace, u64)> = Vec::new();
        for (place, (folder, bytes)) in needs.iter().enumerate() {
            let Some(Seen { disk, .. }) = self.seen(folder) else {
                continue;
            };
            let known = disks.iter().position(|(id, ..)| *id == disk.id);
            let at = known.unwrap_or_else(|| {
                let space = DiskSpace {
                    name: disk.name.clone(),
                    free: disk.free,
                    is_for_new: place == 0,
                    ..DiskSpace::default()
                };
                disks.push((&disk.id, space, 0));
                disks.len() - 1
            });
            let (_, space, needed) = &mut disks[at];
            space.folders.push(folder.clone());
            // Of two looks at one disk, the more careful one.
            space.free = space.free.min(disk.free);
            *needed = needed.saturating_add(*bytes);
        }
        let told = disks.into_iter().map(|(_, mut space, needed)| {
            if needed > 0 {
                space.missing = needed.saturating_add(SPARE).saturating_sub(space.free);
            }
            space
        });
        told.collect()
    }
}

/// Whether the UIs are to be told `now` after they were told `before`.
///
/// The free space of a disk moves all the time. A thousandth more or less is
/// not seen in any number that is shown, and no news. Neither is a folder that
/// counts no more.
pub(crate) fn is_news(before: &[DiskSpace], now: &[DiskSpace]) -> bool {
    let differs = |a: u64, b: u64| a.abs_diff(b) > a / 1000;
    before.len() != now.len()
        || before.iter().zip(now).any(|(before, now)| {
            before.name != now.name
                || before.is_for_new != now.is_for_new
                || before.is_low() != now.is_low()
                || differs(before.free, now.free)
                || differs(before.missing, now.missing)
                || now.folders.iter().any(|f| !before.folders.contains(f))
        })
}

/// The bytes a download still has to find room for, when it has `downloaded`
/// so many of its `total` and takes up `taken` on the disk. One that is put
/// together `from_parts` is there twice at the end: its parts, and the file
/// made of them.
pub(crate) fn to_store(total: u64, downloaded: u64, taken: u64, from_parts: bool) -> u64 {
    let whole = total.saturating_mul(if from_parts { 2 } else { 1 });
    // Some file systems give a file all of its room at the start.
    whole.saturating_sub(downloaded.max(taken))
}

/// The room each of these takes up.
fn taken(files: &[Written]) -> HashMap<PathBuf, u64> {
    fn of(path: &Path, levels: usize) -> u64 {
        match std::fs::read_dir(path) {
            Ok(_) if levels == 0 => 0,
            Ok(inside) => inside.flatten().map(|e| of(&e.path(), levels - 1)).sum(),
            Err(_) => allocated(path),
        }
    }
    let files = files.iter().map(|file| {
        let levels = if file.with_pieces { 2 } else { 1 };
        (file.path.clone(), of(&file.path, levels))
    });
    files.collect()
}

/// Asks the system.
fn look_at(folder: &Path) -> io::Result<DiskLook> {
    // The last one of a relative path is empty: the current folder.
    let above = folder.ancestors().filter(|p| !p.as_os_str().is_empty());
    let there = above.chain([Path::new(".")]).find(|p| p.is_dir());
    let there = there.ok_or(io::ErrorKind::NotFound)?.canonicalize()?;
    let free = free_space(&there)?;
    let (id, name) = which(&there)?;
    Ok(DiskLook { id, name, free })
}

/// Which disk a folder is on, and its name.
#[cfg(unix)]
fn which(folder: &Path) -> io::Result<(String, Option<String>)> {
    use std::os::unix::fs::MetadataExt;
    let number = |path: &Path| std::fs::metadata(path).map(|about| about.dev());
    let own = number(folder)?;
    let is_on_it = |path: &Path| number(path).is_ok_and(|number| number == own);
    let top = folder.ancestors().take_while(|p| is_on_it(p)).last();
    // The system's own disk has no place among the others, but its name does
    // on a Mac. What the user writes there is on a second volume of it.
    let is_the_systems = ["/", "/System/Volumes/Data"];
    let is_the_systems = is_the_systems.iter().any(|p| is_on_it(Path::new(p)));
    let name = match top.and_then(name_of_mount) {
        None if cfg!(target_os = "macos") && is_the_systems => name_of_the_systems(),
        name => name,
    };
    Ok((own.to_string(), name))
}

/// macOS keeps a link to `/` where the other disks are, and names it as the
/// disk.
#[cfg(unix)]
fn name_of_the_systems() -> Option<String> {
    let volumes = std::fs::read_dir("/Volumes").ok()?;
    let is_root = |path: PathBuf| std::fs::read_link(path).is_ok_and(|to| to == Path::new("/"));
    let mut links = volumes.flatten().filter(|volume| is_root(volume.path()));
    links.next()?.file_name().into_string().ok()
}

#[cfg(windows)]
fn which(folder: &Path) -> io::Result<(String, Option<String>)> {
    let name = name_of_drive(folder);
    Ok((name.clone().unwrap_or_default(), name))
}

#[cfg(not(any(unix, windows)))]
fn which(_: &Path) -> io::Result<(String, Option<String>)> {
    Ok((String::new(), None))
}

/// The name of a disk by the folder it was put at, `top`, where the systems
/// make that folder themselves and name it after the disk.
#[cfg_attr(not(unix), allow(dead_code))]
fn name_of_mount(top: &Path) -> Option<String> {
    let above = |n: usize| top.ancestors().nth(n).map(Path::as_os_str);
    let is_in = |n, folder| above(n) == Some(OsStr::new(folder));
    // `/media/<user>/<disk>` on some Linux systems, `/run/media/...` on others.
    let is_named = is_in(1, "/Volumes")
        || is_in(1, "/media")
        || is_in(1, "/mnt")
        || is_in(2, "/media")
        || is_in(2, "/run/media");
    let name = top.file_name().filter(|_| is_named)?;
    Some(name.to_string_lossy().into_owned())
}

/// `C:`, or the server and the folder it shares.
#[cfg_attr(not(windows), allow(dead_code))]
fn name_of_drive(folder: &Path) -> Option<String> {
    let Some(Component::Prefix(prefix)) = folder.components().next() else {
        return None;
    };
    match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
            Some(format!("{}:", char::from(letter).to_ascii_uppercase()))
        }
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => Some(format!(
            r"\\{}\{}",
            server.to_string_lossy(),
            share.to_string_lossy()
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    fn seen(id: &str, free: u64) -> Seen {
        Seen {
            disk: DiskLook {
                id: id.into(),
                name: Some(format!("Disk {id}")),
                free,
            },
            taken: HashMap::new(),
        }
    }

    fn places(folders: &[&str]) -> Vec<Place> {
        let place = |folder: &&str| Place {
            folder: folder.into(),
            files: Vec::new(),
        };
        folders.iter().map(place).collect()
    }

    #[test]
    fn folders_on_one_disk_share_its_room() {
        let mut disks = Disks::new(LookAtDisk::default(), LOOK_EVERY);
        disks.seen.insert("/a/new".into(), seen("a", 100 * MIB));
        disks.seen.insert("/a/films".into(), seen("a", 99 * MIB));
        disks.seen.insert("/b".into(), seen("b", 100 * MIB));
        let need = |folder: &str, mib: u64| (PathBuf::from(folder), mib * MIB);
        let told = disks.space(&[
            need("/a/new", 50),
            need("/b", 92),
            need("/a/films", 50),
            need("/gone", 5),
        ]);
        let first = DiskSpace {
            name: Some("Disk a".into()),
            folders: vec!["/a/new".into(), "/a/films".into()],
            is_for_new: true,
            free: 99 * MIB,
            // 50 and 50, and 8 to spare.
            missing: 9 * MIB,
        };
        let second = DiskSpace {
            name: Some("Disk b".into()),
            folders: vec!["/b".into()],
            free: 100 * MIB,
            ..DiskSpace::default()
        };
        assert_eq!(told, [first, second]);
        assert_eq!((told[0].is_low(), told[1].is_low()), (true, false));

        // What nobody needs is not missing, however full the disk is.
        disks.seen.insert("/b".into(), seen("b", 0));
        let told = disks.space(&[need("/gone", 0), need("/b", 0)]);
        assert_eq!(told.len(), 1);
        assert_eq!((told[0].missing, told[0].is_for_new), (0, false));
        assert!(!told[0].is_low());
    }

    #[test]
    fn little_changes_are_no_news() {
        let disk = |free, missing, folders: &[&str]| DiskSpace {
            free,
            missing,
            folders: folders.iter().map(PathBuf::from).collect(),
            ..DiskSpace::default()
        };
        let before = [disk(100_000, 0, &["/a", "/b"])];
        let is_news = |now: DiskSpace| is_news(&before, &[now]);
        assert!(!is_news(disk(100_000, 0, &["/a", "/b"])));
        assert!(!is_news(disk(99_900, 0, &["/b"])));
        assert!(is_news(disk(99_899, 0, &["/a", "/b"])));
        assert!(is_news(disk(100_101, 0, &["/a", "/b"])));
        assert!(is_news(disk(100_000, 1, &["/a", "/b"])));
        assert!(is_news(disk(100_000, 0, &["/a", "/c"])));
        assert!(super::is_news(&before, &[]));
        assert!(super::is_news(&[disk(0, 0, &[])], &[disk(1, 0, &[])]));
        assert!(!super::is_news(&[], &[]));
    }

    #[test]
    fn what_is_still_to_be_written() {
        // Half of a file, where a file takes up what was written to it, and
        // where it has all of its room from the start.
        assert_eq!(to_store(100, 50, 50, false), 50);
        assert_eq!(to_store(100, 50, 100, false), 0);
        assert_eq!(to_store(100, 50, 0, false), 50, "nobody could look");
        // The same for parts. Then they are all there, and then half joined.
        assert_eq!(to_store(100, 50, 50, true), 150);
        assert_eq!(to_store(100, 50, 100, true), 100);
        assert_eq!(to_store(100, 100, 100, true), 100);
        assert_eq!(to_store(100, 100, 150, true), 50);
        assert_eq!(to_store(100, 100, 201, true), 0);
        assert_eq!(to_store(0, 70, 70, false), 0, "a size nobody knows");
    }

    #[test]
    fn a_folder_is_not_asked_again_before_it_has_answered() {
        // Each look waits for one word from here.
        let (go, wait) = std::sync::mpsc::channel::<u64>();
        let wait = std::sync::Mutex::new(wait);
        let mut disks = Disks::new(
            LookAtDisk::new(move |folder| {
                let free = wait.lock().unwrap().recv().map_err(io::Error::other)?;
                Ok(DiskLook {
                    id: folder.display().to_string(),
                    name: None,
                    free,
                })
            }),
            LOOK_EVERY,
        );
        let start = Instant::now();
        assert!(disks.is_due(start));
        let folders: Vec<String> = (0..=MOST_LOOKS).map(|n| format!("/{n}")).collect();
        let folders: Vec<&str> = folders.iter().map(String::as_str).collect();
        disks.look(start, places(&folders));
        assert_eq!((disks.asked.len(), disks.to_ask.len()), (MOST_LOOKS, 1));

        assert!(!disks.is_due(start + LOOK_EVERY - Duration::from_millis(1)));
        let later = start + LOOK_EVERY;
        assert!(disks.is_due(later));
        disks.look(later, places(&folders[..2]));
        assert_eq!((disks.asked.len(), disks.to_ask.len()), (MOST_LOOKS, 0));

        // Those two are asked once more, for their answers are old.
        let mut answered = 0;
        let soon = later + Duration::from_millis(1);
        for _ in 0..MOST_LOOKS + 2 {
            go.send(7).unwrap();
        }
        while !disks.asked.is_empty() {
            answered += usize::from(disks.take(soon));
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(answered, 1, "once, when both are there");
        assert!(go.send(0).is_ok(), "no look but these");
        assert_eq!(disks.seen(Path::new("/0")).unwrap().disk.free, 7);

        // For a reason they are looked at sooner, but not all the time.
        disks.look_soon();
        assert!(!disks.is_due(later));
        assert!(disks.is_due(later + LOOK_EVERY / 10));
        disks.look(later, places(&["/1"]));
        assert!(disks.seen(Path::new("/0")).is_none());
        assert!(disks.seen(Path::new("/1")).is_some());
    }

    #[test]
    fn the_system_tells_about_the_disk_of_a_folder() {
        let here = std::env::temp_dir();
        let disk = look_at(&here).unwrap();
        assert!(disk.free > 0 && !disk.id.is_empty());
        let inside = look_at(&here.join("not/there/yet")).unwrap();
        assert_eq!((inside.id, inside.name), (disk.id, disk.name.clone()));
        if cfg!(target_os = "macos") {
            assert!(disk.name.is_some());
        }
        // A relative folder is one in the current folder.
        assert!(look_at(Path::new("downloads")).is_ok());
    }

    #[test]
    fn the_name_of_a_disk_is_that_of_its_place() {
        let name = |path: &str| name_of_mount(Path::new(path));
        assert_eq!(name("/Volumes/Backup 2").as_deref(), Some("Backup 2"));
        assert_eq!(name("/media/kwame/USB").as_deref(), Some("USB"));
        assert_eq!(name("/run/media/kwame/USB").as_deref(), Some("USB"));
        assert_eq!(name("/mnt/films").as_deref(), Some("films"));
        for path in ["/", "/home", "/Volumes", "/mnt/a/b", "/System/Volumes/Data"] {
            assert_eq!(name(path), None, "{path}");
        }
    }

    #[test]
    fn the_room_of_the_pieces_counts_only_while_they_are_joined() {
        let name = format!("amd-disks-taken-{}", std::process::id());
        let work = std::env::temp_dir().join(name);
        std::fs::create_dir_all(work.join("part-1/deeper")).unwrap();
        let bytes = vec![7; 100_000];
        for file in ["part-0.media", "part-1/1", "part-1/deeper/2"] {
            std::fs::write(work.join(file), &bytes).unwrap();
        }
        let look = |path: &Path, with_pieces| {
            let path = path.to_owned();
            let found = taken(&[Written { path, with_pieces }]);
            found.into_values().next().unwrap()
        };
        let one = allocated(work.join("part-0.media"));
        let found = (look(&work, false), look(&work, true));
        let of_a_file = look(&work.join("part-0.media"), false);
        let of_none = look(&work.join("none"), false);
        std::fs::remove_dir_all(&work).unwrap();
        assert_eq!(found, (one, 2 * one));
        assert_eq!((of_a_file, of_none), (one, 0));
    }
}

/// Windows paths are read as such only there.
#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn a_drive_is_its_letter() {
        let name = |path: &str| name_of_drive(Path::new(path));
        assert_eq!(name(r"c:\Users").as_deref(), Some("C:"));
        assert_eq!(name(r"\\?\D:\films").as_deref(), Some("D:"));
        assert_eq!(name(r"\\nas\films\a").as_deref(), Some(r"\\nas\films"));
        assert_eq!(name("films"), None);
    }
}
