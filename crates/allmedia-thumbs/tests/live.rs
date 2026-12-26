//! Real pictures from a real site. Run with
//! `cargo test -p allmedia-thumbs --test live -- --ignored`.

// Test helpers (not only #[test] fns) may panic on setup failures.
#![allow(clippy::unwrap_used)]

mod common;

use allmedia_thumbs::{Format, Limits, ThumbRequest};

use common::*;

/// The pictures of "Big Buck Bunny", a film anybody may use.
#[tokio::test]
#[ignore = "needs network"]
async fn thumbnails_of_a_public_video() {
    let folder = TempFolder::new("live");
    let thumbs = folder.thumbs(Limits::default());
    for (link, format) in [
        (
            "https://i.ytimg.com/vi/aqz-KE-bpKQ/hqdefault.jpg",
            Format::Jpeg,
        ),
        (
            "https://i.ytimg.com/vi_webp/aqz-KE-bpKQ/hqdefault.webp",
            Format::WebP,
        ),
    ] {
        // As for a page on the internet, so the address is looked at.
        let thumb = soon(thumbs.get(ThumbRequest::new(url(link)))).await;
        let thumb = thumb.unwrap().unwrap();
        assert_eq!(thumb.format, format);
        assert_eq!((thumb.width, thumb.height), (480, 360));
        assert_eq!(thumbs.cached(&url(link)), Some(thumb));
    }
}
