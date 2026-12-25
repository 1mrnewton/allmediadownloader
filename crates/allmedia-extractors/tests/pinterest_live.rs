//! Against the real site. Run with
//! `cargo test -p allmedia-extractors --test pinterest_live -- --ignored`.
//! A handful of requests; don't run it in a loop.

use allmedia_extract::{
    ExtractCx, ExtractError, Extraction, Selection, Selector, Url,
    types::{MediaInfo, Protocol},
};
use allmedia_net::{Net, NetConfig, StatusCode};

/// A video by a public institution's own account.
const VIDEO: &str = "https://www.pinterest.com/pin/142567144447870085/";
/// More pins and whether the size of their file can be told: a scaled file
/// named by its folder, and a kind of file that comes in any size.
const MORE_FILES: [(&str, bool); 2] = [
    ("https://www.pinterest.com/pin/2885187256207927/", true),
    ("https://www.pinterest.com/pin/664281013778109217/", false),
];
/// A code that leads nowhere: the redirects end on the front page.
const DEAD_SHORT_LINK: &str = "https://pin.it/zzzzzzzzz";

/// The frame size in an MP4's header: the last two fields of the first track
/// header (`tkhd`) that has a frame, as 16.16 fixed point numbers.
fn frame_in_header(file: &[u8]) -> Option<(u32, u32)> {
    let boxes = file.windows(4).enumerate().filter(|(_, w)| *w == b"tkhd");
    boxes
        .filter_map(|(at, _)| {
            // Version 1 has three 64-bit fields where version 0 has 32 bits.
            let sizes = at + 80 + if *file.get(at + 4)? == 1 { 12 } else { 0 };
            let field = |from: usize| {
                let bytes = file.get(from..from + 2)?;
                Some(u32::from(u16::from_be_bytes(bytes.try_into().ok()?)))
            };
            Some((field(sizes)?, field(sizes + 4)?))
        })
        .find(|(w, h)| *w > 0 && *h > 0)
}

/// Compares the size listed for the best file with the one in its header.
/// `told` is whether a size should be listed at all.
async fn check_size(cx: &ExtractCx, info: &MediaInfo, told: bool) {
    let Some(Selection::Single(best)) = Selector::parse("b")
        .expect("selector")
        .select(&info.formats, info.duration_ms)
    else {
        panic!("no single best format");
    };
    let response = cx
        .get(&best.url, &[("Range", "bytes=0-65535")])
        .await
        .expect("file");
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    let head = response.bytes().await.expect("first bytes");
    let (listed, real) = (best.width.zip(best.height), frame_in_header(&head));
    println!("{} {}: listed {listed:?}, is {real:?}", info.id, best.id);
    assert!(real.is_some(), "no size in the header");
    assert_eq!(
        listed,
        real.filter(|_| told),
        "the listed size is the file's"
    );
}

#[tokio::test]
#[ignore = "talks to pinterest.com"]
async fn public_video_and_its_file() {
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"));
    let registry = allmedia_extractors::registry();
    let url = Url::parse(VIDEO).expect("url");
    assert_eq!(registry.find(&url).map(|e| e.id()), Some("pinterest"));

    let Extraction::Media(info) = registry.extract(&cx, &url).await.expect("extract") else {
        panic!("expected media");
    };
    assert_eq!(info.id, "142567144447870085");
    assert!(!info.title.is_empty());
    assert!(info.duration_ms.is_some_and(|d| d > 0));

    check_size(&cx, &info, true).await;
    // The stream has smaller sizes than the file.
    let streams = info.formats.iter().filter(|f| f.protocol == Protocol::Hls);
    let smaller: Vec<_> = streams.filter(|f| f.kind.has_video()).collect();
    assert!(!smaller.is_empty(), "{:?}", info.formats);
    for quality in smaller {
        assert!(quality.width.is_some_and(|w| w < 720), "{quality:?}");
        assert!(quality.tbr_kbps.is_some(), "{quality:?}");
    }

    for (link, told) in MORE_FILES {
        let url = Url::parse(link).expect("url");
        let Extraction::Media(info) = registry.extract(&cx, &url).await.expect("extract") else {
            panic!("expected media: {link}");
        };
        check_size(&cx, &info, told).await;
    }

    let short = Url::parse(DEAD_SHORT_LINK).expect("url");
    let err = registry.extract(&cx, &short).await.expect_err("dead link");
    assert!(matches!(err, ExtractError::NotFound), "{err}");
}
