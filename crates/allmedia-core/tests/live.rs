//! A real download through the core. Run with
//! `cargo test -p allmedia-core --test live -- --ignored`.

#![allow(clippy::unwrap_used)]

use std::time::Duration;

use allmedia_core::{AddRequest, Core, CoreConfig, JobState};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads a TikTok video (about 2 MB)"]
async fn tiktok_link_downloads_the_video() {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("core-live-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let core = Core::spawn(CoreConfig::new(&dir)).await.unwrap();
    let id = core
        .add(AddRequest::new(
            "https://www.tiktok.com/@scout2015/video/6718335390845095173",
        ))
        .await
        .unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let job = loop {
        let job = core
            .list()
            .await
            .unwrap()
            .into_iter()
            .find(|j| j.id == id)
            .unwrap();
        if job.state.is_terminal() {
            break job;
        }
        assert!(tokio::time::Instant::now() < deadline, "timed out: {job:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(job.state, JobState::Completed, "{job:?}");
    assert!(job.name.ends_with(".mp4"), "{}", job.name);
    let bytes = std::fs::read(job.dest.unwrap()).unwrap();
    // An MP4 starts with an `ftyp` box.
    assert_eq!(&bytes[4..8], b"ftyp");
    println!("{} ({} bytes)", job.name, bytes.len());
    core.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
