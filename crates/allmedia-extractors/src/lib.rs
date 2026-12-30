//! Site extractors for [`allmedia_extract`], each written from scratch.
//! How each site works is described in `docs/extractors/<site>.md`.
//!
//! One file per site. A site that is not built yet is a placeholder that
//! claims no link; building it means filling in its own file, nothing here.
//! `folder`, `streams` and `frame` are no sites: the first turns shared folders
//! into playlists for those that have them, the second turns a stream into the
//! qualities inside it, and the third tells how big the picture in a file is.

mod bluesky;
mod dropbox;
mod folder;
mod frame;
mod gdrive;
mod github;
mod gitlab;
mod instagram;
mod items;
mod mediafire;
mod onedrive;
mod pinterest;
mod reddit;
mod streaming;
mod streams;
mod tiktok;
mod twitch;
mod x;
mod youtube;

use allmedia_extract::{Generic, Registry};

pub use bluesky::Bluesky;
pub use dropbox::Dropbox;
pub use gdrive::GoogleDrive;
pub use github::GitHub;
pub use gitlab::GitLab;
pub use instagram::Instagram;
pub use mediafire::MediaFire;
pub use onedrive::OneDrive;
pub use pinterest::Pinterest;
pub use reddit::Reddit;
pub use streaming::Streaming;
pub use tiktok::TikTok;
pub use twitch::Twitch;
pub use x::X;
pub use youtube::YouTube;

/// Every site extractor in this crate, with [`Generic`] as the fallback.
pub fn registry() -> Registry {
    let mut r = Registry::new();
    // First, so that no other extractor is ever asked about a service
    // whose video must not be downloaded.
    r.add(Streaming);
    r.add(Bluesky);
    r.add(Dropbox);
    r.add(GoogleDrive);
    r.add(GitHub);
    r.add(GitLab);
    r.add(Instagram);
    r.add(MediaFire);
    r.add(OneDrive);
    r.add(Pinterest);
    r.add(Reddit);
    r.add(TikTok);
    r.add(Twitch);
    r.add(X);
    r.add(YouTube);
    r.set_fallback(Generic);
    r
}

#[cfg(test)]
mod tests {
    use super::registry;

    #[test]
    fn every_site_has_its_own_id() {
        let ids = registry().ids();
        assert!(ids.len() > 1);
        for (i, id) in ids.iter().enumerate() {
            assert!(!id.is_empty());
            assert!(!ids[..i].contains(id), "{id} is registered twice");
        }
    }

    #[test]
    fn the_readme_lists_every_site() {
        let readme = include_str!("../README.md");
        for id in registry().ids().iter().filter(|id| **id != "generic") {
            assert!(readme.contains(&format!("| `{id}` |")), "{id}");
        }
    }
}
