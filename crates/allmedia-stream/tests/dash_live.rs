//! Two public test streams of the DASH Industry Forum, asked for with a
//! handful of requests each:
//!
//! ```text
//! cargo test -p allmedia-stream --test dash_live -- --ignored --nocapture
//! ```

#![allow(clippy::unwrap_used)]

mod support;

use allmedia_stream::{
    Cancel, FetchOptions, Limits, ProgressFn, StreamError, StreamRequest, Url,
    dash::{self, TrackKind},
};

#[tokio::test]
#[ignore = "asks a public server"]
async fn public_test_streams() {
    for link in [
        // Numbered segments, and a file with an index.
        "https://dash.akamaized.net/akamai/bbb_30fps/bbb_30fps.mpd",
        "https://dash.akamaized.net/dash264/TestCases/10a/1/iis_forest_short_poem_multi_lang_480p_single_adapt_aaclc_sidx.mpd",
    ] {
        let net = support::net();
        let request = StreamRequest::new(Url::parse(link).unwrap());
        let plan = dash::plan(&net, &request, &Limits::default()).await;
        let plan = plan.unwrap();
        println!("{link}: {:?}, live {}", plan.duration, plan.live);
        for track in &plan.tracks {
            println!("  {track:?}");
        }
        assert!(
            plan.tracks
                .iter()
                .any(|track| track.kind == TrackKind::Video)
        );
        let sound = |track: &&dash::Track| track.kind == TrackKind::Audio;
        let small = plan.tracks.iter().filter(sound);
        let small = small.min_by_key(|track| track.bandwidth).unwrap();

        // The first pieces are enough to see that they arrive.
        let cancel = Cancel::new();
        let stop = cancel.clone();
        let options = FetchOptions {
            parallel: 1,
            cancel,
            progress: Some(ProgressFn::new(move |progress| {
                println!("  {progress:?}");
                if progress.pieces_done == 3 {
                    stop.cancel();
                }
            })),
            ..FetchOptions::default()
        };
        let folder = support::folder("dash-live-check");
        let stopped = dash::fetch(&net, &request, &small.id, &folder, &options).await;
        assert!(
            matches!(stopped, Err(StreamError::Cancelled)),
            "{stopped:?}"
        );
        let mut files = std::fs::read_dir(&folder)
            .unwrap()
            .map(|file| file.unwrap());
        let init = files.find(|file| file.file_name().to_string_lossy().starts_with("init."));
        let init = std::fs::read(init.unwrap().path()).unwrap();
        assert_eq!(&init[4..8], b"ftyp");
        std::fs::remove_dir_all(folder).unwrap();
    }
}
