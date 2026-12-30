//! Site extractors for [`allmedia_extract`], each written from scratch.
//! How each site works is described in `docs/extractors/<site>.md`.
//!
//! One file per site. A site that is not built yet is a placeholder that
//! claims no link; building it means filling in its own file, nothing here.
//! `folder`, `streams` and `frame` are no sites: the first turns shared folders
//! into playlists for those that have them, the second turns a stream into the
//! qualities inside it, and the third tells how big the picture in a file is.
//! Nor is `names`: it lists the values that a patch file can change.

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
mod names;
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
pub use names::patch_names;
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
    use allmedia_extract::{ExtractCx, ExtractError, Url};
    use allmedia_net::{Net, NetConfig};

    use super::registry;

    fn refuses(link: &str) -> Option<bool> {
        let url = Url::parse(link).expect("url");
        registry().site_for(&url).map(|site| site.refuses(&url))
    }

    #[tokio::test]
    async fn what_a_site_refuses_it_answers_without_a_request() {
        // Nothing listens there: a request would end as a failure to connect.
        let nowhere = Url::parse("http://127.0.0.1:9").expect("url");
        let config = NetConfig {
            proxy: Some(nowhere),
            ..NetConfig::default()
        };
        let cx = ExtractCx::new(Net::new(&config).expect("net"));
        for link in [
            "https://www.netflix.com/title/1",
            "https://open.spotify.com/track/1",
            "https://bsky.app/profile/sample.example",
            "https://github.com/o/r",
            "https://gitlab.com/g/p",
            "https://www.instagram.com/some.user_1/",
            "https://www.instagram.com/stories/some.user_1/3000000000000000001/",
            "https://t-my.sharepoint.com/:f:/g/personal/ann_t_com/EToken_-1",
            "https://t.sharepoint.com/:x:/r/sites/a/Docs/b.xlsx",
            "https://www.pinterest.com/sample/a-board/",
            "https://www.pinterest.com/pin/e1_AbC-d--9_x/",
            "https://www.reddit.com/r/aww",
            "https://www.tiktok.com/@some.user",
            "https://www.twitch.tv/videos/1234567",
            "https://x.com/sample_user",
            "https://x.com/i/broadcasts/1AbCdEfGhIjKl",
            "https://www.youtube.com/playlist?list=PL0123456789",
        ] {
            assert_eq!(refuses(link), Some(true), "{link}");
            let url = Url::parse(link).expect("url");
            let site = registry();
            let answer = site.site_for(&url).expect(link).extract(&cx, &url).await;
            assert!(
                matches!(
                    answer,
                    Err(ExtractError::Drm
                        | ExtractError::NotSupported(_)
                        | ExtractError::LoginRequired)
                ),
                "{link}: {answer:?}"
            );
        }
    }

    #[test]
    fn no_site_refuses_what_it_may_find() {
        for link in [
            "https://bsky.app/profile/sample.example/post/3kabcdefghi2x",
            "https://www.dropbox.com/scl/fi/abc123/a.zip?rlkey=x&dl=0",
            "https://drive.google.com/file/d/1AbCdEfGhIjKlMnOpQrStUvWxYz012345/view",
            "https://github.com/o/r/releases/latest",
            "https://github.com/o/r/releases/download/v1/a.zip",
            "https://gitlab.com/g/p/-/releases/v1.0",
            "https://www.instagram.com/reel/CxAmPlE0002/",
            "https://www.mediafire.com/file/abc123def456ghi/a.zip/file",
            "https://1drv.ms/u/s!AbCdEf123?e=abc123",
            "https://www.pinterest.com/pin/1000000000000001/",
            "https://www.reddit.com/r/aww/comments/1abc23/a_slug/",
            "https://vm.tiktok.com/ZMabc123/",
            "https://x.com/sample_user/status/1700000000000000001",
            "https://youtu.be/jNQXAC9IVRw",
        ] {
            assert_eq!(refuses(link), Some(false), "{link}");
        }
        assert_eq!(refuses("https://example.com/a.zip"), None);
    }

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
