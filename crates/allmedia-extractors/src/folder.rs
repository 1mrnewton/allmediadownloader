//! Shared folders as playlists: one entry for each file, the files of the
//! folders inside included.
//!
//! An extractor says how to list one folder ([`Folders`]); opening the ones
//! inside, the limits, and saying what was left out is done here.

use std::{collections::HashSet, future::poll_fn, task::Poll};

use allmedia_extract::{
    BoxFuture, ExtractError, Extraction, Url,
    types::{Playlist, PlaylistEntry},
};
use tracing::{debug, warn};

/// The most entries a playlist gets.
pub(crate) const MAX_FILES: usize = 1000;
/// How far down folders are opened. The shared folder itself is level 0.
const MAX_DEPTH: usize = 5;
/// The most folders that are opened, the shared one not counted. Without it,
/// a tree of empty folders would mean requests without end.
const MAX_FOLDERS: usize = 200;
/// How many folders are asked for at the same time.
const AT_ONCE: usize = 4;

/// A service whose folders can be listed.
pub(crate) trait Folders: Sync {
    const ID: &'static str;
    /// What the service keeps in folders besides files and folders, in the
    /// plural, e.g. "Google documents".
    const OTHERS: &'static str;
    /// All it takes to open a folder.
    type Folder: Send + Sync;

    /// What tells one folder from another. The same for the same folder,
    /// however it was found.
    fn key(folder: &Self::Folder) -> &str;

    /// Lists one folder, without opening those in it. After `room` files,
    /// listing may stop.
    fn list<'a>(
        &'a self,
        folder: &'a Self::Folder,
        room: usize,
    ) -> BoxFuture<'a, Result<Contents<Self::Folder>, ExtractError>>;
}

/// What a folder holds itself.
#[derive(Debug)]
pub(crate) struct Contents<F> {
    /// The folder's name, where the list tells it.
    pub name: Option<String>,
    /// Each file: a link that the same extractor takes, and the file's name
    /// where the list tells it.
    pub files: Vec<PlaylistEntry>,
    pub folders: Vec<F>,
    /// How many things there are that are neither.
    pub others: usize,
    /// There are more files than those in `files`, or may be.
    pub cut: bool,
}

impl<F> Default for Contents<F> {
    fn default() -> Self {
        Self {
            name: None,
            files: Vec::new(),
            folders: Vec::new(),
            others: 0,
            cut: false,
        }
    }
}

/// The shared folder itself.
pub(crate) struct Root<'a, F> {
    /// The link the user gave.
    pub page: &'a Url,
    pub id: String,
    /// `None` where only the list tells it.
    pub name: Option<String>,
    pub folder: F,
}

/// What the walk through a folder found, and what it left out.
#[derive(Default)]
struct Found {
    files: Vec<PlaylistEntry>,
    /// Files past [`MAX_FILES`] were left out, or folders not opened because
    /// of it.
    full: bool,
    /// Folders below [`MAX_DEPTH`].
    too_deep: usize,
    /// Folders past [`MAX_FOLDERS`].
    too_many: usize,
    /// Folders the service didn't open, and its first reason.
    closed: usize,
    reason: Option<ExtractError>,
    others: usize,
}

/// Lists everything in `root` as a playlist.
pub(crate) async fn playlist<S: Folders>(
    service: &S,
    mut root: Root<'_, S::Folder>,
) -> Result<Extraction, ExtractError> {
    let mut found = Found::default();
    let mut seen = HashSet::from([S::key(&root.folder).to_owned()]);
    // What the shared folder answers is the answer to the link.
    let mut first = service.list(&root.folder, MAX_FILES).await?;
    root.name = root.name.or_else(|| first.name.take());
    let mut level = found.take::<S>(first, &mut seen);
    let mut opened = 0;
    for depth in 1.. {
        if level.is_empty() {
            break;
        }
        if depth > MAX_DEPTH {
            found.too_deep = level.len();
            break;
        }
        let mut next = Vec::new();
        let mut rest = level.as_slice();
        while !rest.is_empty() {
            let room = MAX_FILES - found.files.len();
            if room == 0 {
                found.full = true;
                break;
            }
            let count = AT_ONCE.min(rest.len()).min(MAX_FOLDERS - opened);
            if count == 0 {
                found.too_many = rest.len() + next.len();
                next.clear();
                break;
            }
            let (now, later) = rest.split_at(count);
            rest = later;
            opened += count;
            let lists = now.iter().map(|folder| service.list(folder, room));
            for list in side_by_side(lists.collect()).await {
                match list {
                    Ok(contents) => next.extend(found.take::<S>(contents, &mut seen)),
                    // Asking again later would not open it either.
                    Err(
                        why @ (ExtractError::LoginRequired
                        | ExtractError::NotFound
                        | ExtractError::Refused(_)
                        | ExtractError::NotSupported(_)),
                    ) => {
                        debug!(extractor = S::ID, %why, "a folder inside doesn't open");
                        found.closed += 1;
                        found.reason.get_or_insert(why);
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        if found.files.len() == MAX_FILES {
            found.full |= !next.is_empty();
            break;
        }
        level = next;
    }
    found.into_playlist::<S>(root)
}

impl Found {
    /// Adds what one folder holds. Returns the folders in it that were not
    /// seen before: a shortcut can lead back up.
    fn take<S: Folders>(
        &mut self,
        contents: Contents<S::Folder>,
        seen: &mut HashSet<String>,
    ) -> Vec<S::Folder> {
        self.others += contents.others;
        let room = MAX_FILES - self.files.len();
        self.full |= contents.cut || contents.files.len() > room;
        self.files.extend(contents.files.into_iter().take(room));
        let mut folders = contents.folders;
        folders.retain(|folder| seen.insert(S::key(folder).to_owned()));
        folders
    }

    fn into_playlist<S: Folders>(
        self,
        root: Root<'_, S::Folder>,
    ) -> Result<Extraction, ExtractError> {
        let left_out = self.left_out(S::OTHERS);
        if !left_out.is_empty() {
            warn!(
                extractor = S::ID,
                files = self.files.len(),
                left_out,
                "the list of a shared folder is not complete"
            );
        }
        if self.files.is_empty() {
            return Err(match self.reason {
                Some(why) => why,
                // There may be files in what was not looked at.
                None if self.full => ExtractError::NotSupported("folders this large"),
                None if self.others > 0 => ExtractError::NotSupported(S::OTHERS),
                None if self.too_deep + self.too_many > 0 => {
                    ExtractError::NotSupported("folders with this many folders in them")
                }
                None => ExtractError::NoMedia(root.page.clone()),
            });
        }
        let name = root.name.unwrap_or_else(|| root.id.clone());
        Ok(Extraction::Playlist(Playlist {
            extractor: S::ID.into(),
            id: root.id,
            title: Some(match left_out.as_str() {
                "" => name,
                _ => format!("{name} ({left_out})"),
            }),
            webpage_url: root.page.clone(),
            entries: self.files,
            left_out: vec![],
        }))
    }

    /// Says what is missing, in words for the title. Empty: nothing is.
    fn left_out(&self, others: &str) -> String {
        let folders = |n: usize| if n == 1 { "folder" } else { "folders" };
        let mut parts = Vec::new();
        if self.full {
            parts.push(format!("first {} files", self.files.len()));
        }
        if self.too_deep > 0 {
            let n = self.too_deep;
            parts.push(format!("without {n} {} deep inside", folders(n)));
        }
        if self.too_many > 0 {
            let n = self.too_many;
            parts.push(format!("without {n} more {}", folders(n)));
        }
        if self.closed > 0 {
            let n = self.closed;
            parts.push(format!("without {n} closed {}", folders(n)));
        }
        if self.others > 0 {
            parts.push(format!("without {}", others));
        }
        parts.join(", ")
    }
}

/// Runs the futures at the same time, in this task, and waits for all of
/// them. The results are in their order.
async fn side_by_side<T>(mut futures: Vec<BoxFuture<'_, T>>) -> Vec<T> {
    let mut results: Vec<Option<T>> = futures.iter().map(|_| None).collect();
    poll_fn(|cx| {
        let mut waiting = false;
        for (future, result) in futures.iter_mut().zip(&mut results) {
            if result.is_some() {
                continue;
            }
            match future.as_mut().poll(cx) {
                Poll::Ready(value) => *result = Some(value),
                Poll::Pending => waiting = true,
            }
        }
        if waiting {
            Poll::Pending
        } else {
            Poll::Ready(())
        }
    })
    .await;
    results.into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        future::ready,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use super::*;

    /// Folders by name. One that is not in here is gone.
    #[derive(Default)]
    struct Fake {
        folders: HashMap<String, Contents<String>>,
        asked: AtomicUsize,
        now: AtomicUsize,
        most_at_once: AtomicUsize,
        fails: Option<&'static str>,
    }

    impl Fake {
        /// `files` files and these folders, in the folder `name`.
        fn with(mut self, name: &str, files: usize, folders: &[&str]) -> Self {
            let contents = Contents {
                files: (0..files).map(|n| file(name, n)).collect(),
                folders: folders.iter().map(|f| (*f).to_owned()).collect(),
                ..Contents::default()
            };
            self.folders.insert(name.into(), contents);
            self
        }

        fn and(mut self, name: &str, change: impl Fn(&mut Contents<String>)) -> Self {
            change(self.folders.get_mut(name).expect("folder"));
            self
        }

        /// The playlist of the folder "top".
        async fn playlist(&self) -> Result<Playlist, ExtractError> {
            let page = Url::parse("https://files.example/top").expect("url");
            let root = Root {
                page: &page,
                id: "top".into(),
                name: Some("Top".into()),
                folder: "top".into(),
            };
            match playlist(self, root).await? {
                Extraction::Playlist(list) => {
                    assert_eq!(list.webpage_url, page);
                    Ok(list)
                }
                other => panic!("{other:?}"),
            }
        }

        async fn title(&self) -> String {
            let list = self.playlist().await.expect("list");
            list.title.expect("title")
        }
    }

    impl Folders for Fake {
        const ID: &'static str = "fake";
        const OTHERS: &'static str = "notebooks";
        type Folder = String;

        fn key(folder: &String) -> &str {
            folder
        }

        fn list<'a>(
            &'a self,
            folder: &'a String,
            _room: usize,
        ) -> BoxFuture<'a, Result<Contents<String>, ExtractError>> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            if self.fails == Some(folder) {
                return Box::pin(ready(Err(ExtractError::RateLimited)));
            }
            Box::pin(async move {
                let now = self.now.fetch_add(1, Ordering::SeqCst) + 1;
                self.most_at_once.fetch_max(now, Ordering::SeqCst);
                tokio::task::yield_now().await;
                self.now.fetch_sub(1, Ordering::SeqCst);
                let found = self.folders.get(folder).ok_or(ExtractError::NotFound)?;
                Ok(Contents {
                    name: None,
                    files: found.files.clone(),
                    folders: found.folders.clone(),
                    ..*found
                })
            })
        }
    }

    fn file(folder: &str, n: usize) -> PlaylistEntry {
        let link = Url::parse(&format!("https://files.example/{folder}/{n}"));
        PlaylistEntry::link(link.expect("url"))
    }

    fn links(list: &Playlist) -> Vec<&str> {
        list.entries
            .iter()
            .map(|entry| match entry {
                PlaylistEntry::Url { url, .. } => url.path(),
                PlaylistEntry::Media(_) => panic!("expected links"),
            })
            .collect()
    }

    #[tokio::test]
    async fn files_of_a_folder_come_before_those_further_down() {
        let list = Fake::default()
            .with("top", 2, &["a", "b"])
            .with("a", 1, &["c"])
            .with("b", 1, &[])
            .with("c", 1, &[])
            .playlist()
            .await
            .expect("list");
        assert_eq!(links(&list), ["/top/0", "/top/1", "/a/0", "/b/0", "/c/0"]);
        assert_eq!(list.title.as_deref(), Some("Top"));
        assert_eq!((list.extractor.as_str(), list.id.as_str()), ("fake", "top"));
    }

    #[tokio::test]
    async fn a_folder_is_opened_once() {
        let fake = Fake::default()
            .with("top", 1, &["a", "a", "top"])
            .with("a", 1, &["top", "a"]);
        assert_eq!(fake.playlist().await.expect("list").entries.len(), 2);
        assert_eq!(fake.asked.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn stops_at_the_limit_of_files_and_says_so() {
        let fake = Fake::default().with("top", MAX_FILES + 1, &["a"]);
        let list = fake.playlist().await.expect("list");
        assert_eq!(list.entries.len(), MAX_FILES);
        assert_eq!(list.title.as_deref(), Some("Top (first 1000 files)"));
        assert_eq!(fake.asked.load(Ordering::SeqCst), 1);

        // Reached in the folders inside.
        let fake = Fake::default()
            .with("top", MAX_FILES - 1, &["a", "b"])
            .with("a", 1, &[])
            .with("b", 1, &[]);
        let list = fake.playlist().await.expect("list");
        assert_eq!(list.entries.len(), MAX_FILES);
        assert_eq!(list.title.as_deref(), Some("Top (first 1000 files)"));

        // Reached, with a folder left that nobody looked into.
        let fake = Fake::default().with("top", MAX_FILES, &["a"]);
        assert_eq!(fake.title().await, "Top (first 1000 files)");
        // The service had more pages, or may have more files.
        let fake = Fake::default()
            .with("top", MAX_FILES, &[])
            .and("top", |c| c.cut = true);
        assert_eq!(fake.title().await, "Top (first 1000 files)");
        // Exactly as many as fit is everything.
        let fake = Fake::default().with("top", MAX_FILES, &[]);
        assert_eq!(fake.title().await, "Top");
    }

    #[tokio::test]
    async fn stops_at_the_limit_of_depth_and_says_so() {
        let mut fake = Fake::default().with("top", 1, &["1"]);
        for n in 1..=MAX_DEPTH + 1 {
            fake = fake.with(&n.to_string(), 1, &[&(n + 1).to_string()]);
        }
        let list = fake.playlist().await.expect("list");
        assert_eq!(links(&list).last(), Some(&"/5/0"));
        assert_eq!(
            list.title.as_deref(),
            Some("Top (without 1 folder deep inside)")
        );
    }

    #[tokio::test]
    async fn stops_at_the_limit_of_folders_and_says_so() {
        let names: Vec<String> = (0..MAX_FOLDERS + 3).map(|n| n.to_string()).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut fake = Fake::default().with("top", 1, &names);
        for name in &names {
            fake = fake.with(name, 0, &[]);
        }
        assert_eq!(fake.title().await, "Top (without 3 more folders)");
        assert_eq!(fake.asked.load(Ordering::SeqCst), MAX_FOLDERS + 1);
        assert_eq!(fake.most_at_once.load(Ordering::SeqCst), AT_ONCE);
    }

    #[tokio::test]
    async fn a_closed_folder_inside_does_not_cost_the_others() {
        let fake = Fake::default()
            .with("top", 1, &["gone", "a"])
            .with("a", 1, &[])
            .and("a", |c| c.others = 2);
        let list = fake.playlist().await.expect("list");
        assert_eq!(links(&list), ["/top/0", "/a/0"]);
        assert_eq!(
            list.title.as_deref(),
            Some("Top (without 1 closed folder, without notebooks)")
        );
        // Something that may pass: better no list than one with a hole.
        let fake = Fake {
            fails: Some("a"),
            ..fake
        };
        let err = fake.playlist().await.expect_err("rate limit");
        assert!(matches!(err, ExtractError::RateLimited), "{err:?}");
    }

    #[tokio::test]
    async fn nothing_to_download() {
        let err = async |fake: Fake| fake.playlist().await.expect_err("no files");
        let empty = || Fake::default().with("top", 0, &["a"]).with("a", 0, &[]);
        let got = err(empty()).await;
        assert!(matches!(got, ExtractError::NoMedia(_)), "{got:?}");

        let got = err(empty().and("a", |c| c.others = 1)).await;
        assert_eq!(got.to_string(), "notebooks aren't supported yet");

        // Not all of it was read: there may be more than notebooks.
        let cut = |c: &mut Contents<String>| c.cut = true;
        let got = err(empty().and("a", |c| c.others = 1).and("a", cut)).await;
        assert_eq!(got.to_string(), "folders this large aren't supported yet");

        let got = err(Fake::default().with("top", 0, &["gone"])).await;
        assert!(matches!(got, ExtractError::NotFound), "{got:?}");

        let got = err(Fake::default()).await;
        assert!(matches!(got, ExtractError::NotFound), "{got:?}");

        let mut deep = Fake::default().with("top", 0, &["1"]);
        for n in 1..=MAX_DEPTH + 1 {
            deep = deep.with(&n.to_string(), 0, &[&(n + 1).to_string()]);
        }
        let got = err(deep).await;
        assert!(matches!(got, ExtractError::NotSupported(_)), "{got:?}");
    }
}
