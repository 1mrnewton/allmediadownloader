//! Against the real site. Run with
//! `cargo test -p allmedia-extractors --test youtube_live -- --ignored`.
//! Two requests; don't run it in a loop.

use allmedia_extract::{ExtractCx, ExtractError, Extraction, Url};
use allmedia_net::{Net, NetConfig};

/// The first video on the site, by its short link.
const VIDEO: &str = "https://youtu.be/jNQXAC9IVRw";
/// An id in the right form that no video has.
const NO_SUCH_VIDEO: &str = "https://www.youtube.com/watch?v=DJztXj2GPfl";

#[tokio::test]
#[ignore = "talks to youtube.com"]
async fn a_public_video_and_an_id_that_does_not_exist() {
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"));
    let registry = allmedia_extractors::registry();
    let url = Url::parse(VIDEO).expect("url");
    assert_eq!(registry.find(&url).map(|e| e.id()), Some("youtube"));

    // Either the video with formats to fetch, or the plain statement that
    // none of its encodings has a link we can fetch yet. Never the
    // fallback's "no video or audio found".
    match registry.extract(&cx, &url).await {
        Ok(Extraction::Media(info)) => {
            println!("{} formats", info.formats.len());
            assert_eq!(info.id, "jNQXAC9IVRw");
            assert_eq!(info.title, "Me at the zoo");
            assert_eq!(info.duration_ms, Some(19_000));
            assert!(!info.formats.is_empty());
        }
        Err(ExtractError::NotSupported(what)) => {
            println!("no format with a link: {what}");
            assert_eq!(what, "YouTube videos");
        }
        other => panic!("unexpected answer: {other:?}"),
    }

    let missing = Url::parse(NO_SUCH_VIDEO).expect("url");
    let err = registry.extract(&cx, &missing).await.expect_err("no video");
    assert!(matches!(err, ExtractError::NotFound), "{err}");
}
