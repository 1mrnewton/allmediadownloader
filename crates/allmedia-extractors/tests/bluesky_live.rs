//! Against the real site. Run with
//! `cargo test -p allmedia-extractors --test bluesky_live -- --ignored`.
//! A handful of requests; don't run it in a loop.

use allmedia_extract::{ExtractCx, Extraction, Selection, Selector, Url, types::Protocol};
use allmedia_net::{Net, NetConfig};

/// A release video by the site's own account.
const VIDEO: &str = "https://bsky.app/profile/bsky.app/post/3n4dlnvtgi22g";

#[tokio::test]
#[ignore = "talks to bsky.app"]
async fn public_video_and_its_original_file() {
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"));
    let registry = allmedia_extractors::registry();
    let url = Url::parse(VIDEO).expect("url");
    assert_eq!(registry.find(&url).map(|e| e.id()), Some("bluesky"));

    let Extraction::Media(info) = registry.extract(&cx, &url).await.expect("extract") else {
        panic!("expected media");
    };
    assert_eq!(info.id, "3n4dlnvtgi22g");
    let streams = info.formats.iter().filter(|f| f.protocol == Protocol::Hls);
    let sizes: Vec<_> = streams.map(|f| (f.width, f.height)).collect();
    // Smaller than the upload, which is 1080 by 1620.
    assert_eq!(
        sizes,
        [(Some(360), Some(540)), (Some(720), Some(1080))],
        "{:?}",
        info.formats
    );

    let Some(Selection::Single(best)) = Selector::parse("b")
        .expect("selector")
        .select(&info.formats, info.duration_ms)
    else {
        panic!("no single best format");
    };
    assert_eq!(best.id, "source");
    // Some data servers ignore the range and send the whole file, so look
    // only at how it starts.
    let mut response = cx
        .get(&best.url, &[("Range", "bytes=0-99")])
        .await
        .expect("file");
    let start = response.chunk().await.expect("read").expect("bytes");
    assert_eq!(&start[4..8], b"ftyp", "not an MP4 file");
}
