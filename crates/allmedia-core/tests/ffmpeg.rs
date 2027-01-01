//! Another ffmpeg in the settings, with small programs that stand in for it.
//!
//! In a file of its own: Linux doesn't start a program as long as another
//! test's child process may still have it open for writing.

#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod support;

use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};

use allmedia_core::{
    AddRequest, Change, Core, CoreHandle, FailureKind, Ffmpeg, FfmpegProgram, JobId, JobState,
    JobView,
};
use allmedia_extract::types::Format;
use allmedia_testkit::{Server, ServerConfig, serve};
use support::{av::*, *};

/// Answers as an ffmpeg does, notes how it was started, and writes its own
/// path where the joined file is to be.
const PROGRAM: &str = r#"#!/bin/sh
echo "$*" >> "$0.starts"
case "$*" in
*-version*) echo 'ffmpeg version 7.1 Copyright (c) the FFmpeg developers' ;;
*-encoders*) echo 'Encoders:' ;;
*-progress*)
    for last; do :; done
    echo "$0" > "${last#file:}"
    ;;
*)
    cat >&2 <<'END'
[info] Input #0, mov,mp4,m4a,3gp,3g2,mj2, from 'video':
[info]   Duration: 00:00:01.00, start: 0.000000, bitrate: 100 kb/s
[info]   Stream #0:0[0x1](und): Video: h264 (High) (avc1 / 0x31637661), yuv420p, 64x64, 10 fps
[info] Input #1, mov,mp4,m4a,3gp,3g2,mj2, from 'sound':
[info]   Duration: 00:00:01.00, start: 0.000000, bitrate: 100 kb/s
[info]   Stream #1:0[0x1](und): Audio: mp3 (mp4a / 0x6134706D), 44100 Hz, stereo, fltp, 128 kb/s
[fatal] At least one output file must be specified
END
    exit 1
    ;;
esac
"#;

struct Program(PathBuf);

impl Program {
    fn new(dir: &TestDir, name: &str) -> Self {
        let program = dir.join(name);
        fs::write(&program, PROGRAM).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        Self(program)
    }

    /// How often it was started with this among its arguments.
    fn starts(&self, with: &str) -> usize {
        let notes = fs::read_to_string(format!("{}.starts", self.0.display()));
        let notes = notes.unwrap_or_default();
        notes.lines().filter(|line| line.contains(with)).count()
    }

    /// The setting becomes this one, and it is asked what it is.
    async fn is_set(&self, core: &CoreHandle) {
        assert_eq!(self.starts(""), 0);
        let change = Change::Ffmpeg(Some(self.0.clone()));
        core.change_setting(change).await.unwrap();
        wait_until("the question", || self.starts("-version") > 0).await;
    }

    /// It has made the file of this job.
    async fn has_made(&self, core: &CoreHandle, id: JobId) {
        let done = wait_for(core, id, "completion", is(JobState::Completed)).await;
        let made_by = fs::read_to_string(done.dest.unwrap()).unwrap();
        assert_eq!(made_by.trim(), self.0.to_str().unwrap());
    }
}

/// A site whose page has a video and its sound, which only ffmpeg can join.
fn site_with_pair(server: &Server) -> Site {
    server.add_body("/v.mp4", fixture("h264.mp4"), "\"v\"");
    server.add_body("/a.m4a", mp3_in_mp4(), "\"a\"");
    let pair = [
        h264("v", 720, server.url_for("/v.mp4")),
        Format {
            acodec: Some("mp3".into()),
            ..aac("a", server.url_for("/a.m4a"))
        },
    ];
    Site::new(move |url| page(url, "Pair", pair.to_vec()))
}

#[tokio::test(flavor = "multi_thread")]
async fn another_ffmpeg_counts_at_once_and_a_running_job_keeps_its_own() {
    let server = serve(ServerConfig::new(KIB)).await;
    let dir = temp_dir("ffmpeg-setting");
    let (first, second) = (Program::new(&dir, "first"), Program::new(&dir, "second"));
    let mut cfg = config(&dir);
    cfg.media = None;
    cfg.extractors = site_with_pair(&server).registry();
    let core = Core::spawn(cfg).await.unwrap();
    let page = AddRequest::new(format!("{}/watch/1", server.base));

    first.is_set(&core).await;
    let gates = ["/v.mp4", "/a.m4a"].map(|path| server.hold(path, 0));
    let running = core.add(page.clone()).await.unwrap();
    for gate in &gates {
        gate.holds(1).await;
    }
    second.is_set(&core).await;
    let next = core.add(page).await.unwrap();
    gates.iter().for_each(|gate| gate.open());
    first.has_made(&core, running).await;
    second.has_made(&core, next).await;
    let joined = [&first, &second].map(|program| program.starts("-progress"));
    assert_eq!(joined, [1, 1]);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_that_was_read_before_its_turn_is_made_with_the_ffmpeg_of_its_start() {
    let server = serve(ServerConfig::new(KIB)).await;
    let site = site_with_pair(&server);
    let dir = temp_dir("ffmpeg-waiting");
    let (first, second) = (Program::new(&dir, "first"), Program::new(&dir, "second"));
    let mut cfg = config(&dir);
    cfg.media = None;
    cfg.ffmpeg_folders = Some(vec![]);
    cfg.max_active = Some(1);
    cfg.extractors = site.registry();
    let core = Core::spawn(cfg).await.unwrap();
    first.is_set(&core).await;

    // One download has the only place.
    let gate = server.hold(server.url().path(), 0);
    let takes_it = core.add(AddRequest::new(server.url())).await.unwrap();
    wait_for(&core, takes_it, "its place", is(JobState::Downloading)).await;
    let read = async || {
        let page = AddRequest::new(format!("{}/watch/1", server.base));
        let id = core.add(page).await.unwrap();
        let was_read = |j: &JobView| j.state == JobState::Queued && j.details.title.is_some();
        wait_for(&core, id, "the page", was_read).await;
        id
    };
    let (one, other) = (read().await, read().await);

    second.is_set(&core).await;
    fs::remove_file(&first.0).unwrap();
    core.start_now(one).await.unwrap();
    second.has_made(&core, one).await;
    assert_eq!(first.starts("-progress"), 0);
    assert_eq!(site.extractions(), 2, "what was read is as good as before");

    // Without any there is no use in downloading it.
    core.change_setting(Change::Ffmpeg(None)).await.unwrap();
    let asked = server.state.requests_to("/v.mp4").len();
    core.start_now(other).await.unwrap();
    expect_failure(&core, other, FailureKind::NeedsFfmpeg).await;
    assert_eq!(server.state.requests_to("/v.mp4").len(), asked);
    gate.open();
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn it_is_told_which_ffmpeg_is_used() {
    let dir = temp_dir("ffmpeg-told");
    let usual = dir.join("usual");
    fs::create_dir_all(&usual).unwrap();
    let mut cfg = config(&dir);
    cfg.media = None;
    cfg.ffmpeg_folders = Some(vec![usual.clone()]);
    let core = Core::spawn(cfg).await.unwrap();
    assert_eq!(core.ffmpeg(false).await.unwrap(), Ffmpeg::default());

    // A file that is something else.
    let other = dir.join("notes.txt");
    fs::write(&other, "no program").unwrap();
    let set = |path: PathBuf| core.change_setting(Change::Ffmpeg(Some(path)));
    set(other.clone()).await.unwrap();
    let found = core.ffmpeg(false).await.unwrap();
    assert_eq!(found.used, None);
    assert_eq!(found.passed_over[0].program, other);

    // One that has been installed since is found by a look that is asked for.
    let is = |program: &Program| {
        Some(FfmpegProgram {
            path: program.0.clone(),
            version: "7.1".into(),
        })
    };
    let installed = Program::new(&dir, "usual/ffmpeg");
    assert_eq!(core.ffmpeg(false).await.unwrap().used, None);
    let found = core.ffmpeg(true).await.unwrap();
    assert_eq!(found.used, is(&installed));
    assert_eq!(found.passed_over[0].program, other);

    // The one that is set comes first, and one that is gone is not kept.
    let own = Program::new(&dir, "own");
    set(own.0.clone()).await.unwrap();
    let found = core.ffmpeg(false).await.unwrap();
    assert_eq!((found.used, found.passed_over.len()), (is(&own), 0));
    fs::remove_file(&own.0).unwrap();
    fs::remove_file(&installed.0).unwrap();
    assert_eq!(core.ffmpeg(true).await.unwrap().used, None);
    core.shutdown().await.unwrap();
}
