//! Fetching into the folder the process runs in.
//!
//! That folder is one for the whole process, so this is the only test here.

#![allow(clippy::unwrap_used)]

mod support;

use std::path::Path;

use allmedia_stream::{FetchOptions, Limits, StreamRequest, fetch};
use support::{Server, Vod};

#[tokio::test]
async fn an_empty_path_is_the_folder_the_process_runs_in() {
    let vod = Vod::ts(2);
    let server = Server::start(move |request| vod.reply(request)).await;
    let net = support::net();
    let request = StreamRequest::new(server.url("/v/index.m3u8"));
    let place = support::folder("current");
    std::env::set_current_dir(&place).unwrap();

    // What a caller gets who wants the pieces beside a file of this name.
    let empty = Path::new("show.m3u8").parent().unwrap();
    assert_eq!(empty, Path::new(""));

    // Nothing comes of it: what the fetch made is gone, the folder is not.
    let nothing = FetchOptions {
        limits: Limits {
            max_piece_bytes: 1,
            ..Limits::default()
        },
        ..FetchOptions::default()
    };
    let failed = fetch(&net, &request, empty, &nothing).await;
    let error = failed.unwrap_err();
    assert!(error.to_string().starts_with("segment "), "{error}");
    assert_eq!(std::fs::read_dir(&place).unwrap().count(), 0);

    for folder in [empty, Path::new("a/b")] {
        let fetched = fetch(&net, &request, folder, &FetchOptions::default()).await;
        let names = ["seg-000000.ts", "seg-000001.ts"];
        assert_eq!(
            fetched.unwrap().segments,
            names.map(|name| folder.join(name))
        );
        for name in names {
            assert!(place.join(folder).join(name).is_file(), "{folder:?} {name}");
        }
    }

    std::env::set_current_dir(env!("CARGO_MANIFEST_DIR")).unwrap();
    std::fs::remove_dir_all(&place).unwrap();
}
