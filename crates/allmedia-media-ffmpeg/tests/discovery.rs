//! Finding ffmpeg, with programs that stand in for it. No ffmpeg needed.

mod support;

use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use allmedia_media::{
    AudioCodec, AudioTarget, CancelToken, Container, Input, MediaBackend, MediaError, MediaOp,
    MediaRouter, NoProgress, OpKind, OpSpec, Output, StreamDesc, Support, VideoCodec,
};
use allmedia_media_ffmpeg::{Discovery, FfmpegBackend, Status};
use support::{StandIn, block_on, nowhere, scratch};

fn h264() -> StreamDesc {
    StreamDesc::video(VideoCodec::H264).in_container(Container::Mp4)
}

fn aac() -> StreamDesc {
    StreamDesc::audio(AudioCodec::Aac).in_container(Container::Mp4)
}

/// One operation of every kind, all of which a full ffmpeg takes.
fn every_kind() -> Vec<OpSpec> {
    let streams = || vec![h264(), aac()];
    vec![
        OpSpec::new(OpKind::Merge, streams(), Container::Mp4),
        OpSpec::new(OpKind::Remux, streams(), Container::Mkv),
        OpSpec::new(OpKind::JoinSegments, streams(), Container::Mp4),
        OpSpec::new(OpKind::ExtractAudio, streams(), Container::M4a),
        OpSpec::new(OpKind::ExtractAudio, streams(), Container::Mp3)
            .converting_to(AudioTarget::new(AudioCodec::Mp3)),
        OpSpec::new(OpKind::Tag, streams(), Container::Mp4),
        OpSpec::new(OpKind::Tag, streams(), Container::Mp4).with_cover(),
    ]
}

fn program(backend: &FfmpegBackend) -> Option<&Path> {
    match backend.status() {
        Status::Ready(tool) => Some(&tool.program),
        _ => None,
    }
}

#[test]
fn without_ffmpeg_everything_needs_it() {
    let empty = scratch("nothing-here");
    let backend = Discovery::new()
        .with_search_path(Some(empty.clone().into()))
        .with_folders(vec![empty.clone()])
        .run();
    assert_eq!(backend.status(), &Status::Missing);
    assert_eq!(backend.passed_over(), []);
    for spec in every_kind() {
        assert_eq!(
            backend.supports(&spec),
            Support::no("Needs ffmpeg"),
            "{spec}"
        );
    }
    // A search with an empty PATH comes to the same.
    let backend = nowhere().with_search_path(Some("".into())).run();
    assert_eq!(backend.status(), &Status::Missing);
}

#[test]
fn a_router_passes_the_reason_on() {
    let router = MediaRouter::new(vec![Arc::new(nowhere().run())]);
    for spec in every_kind() {
        let unsupported = router.plan(&spec).err().expect("there is no ffmpeg");
        let reasons: Vec<&str> = unsupported
            .refusals
            .iter()
            .map(|refusal| refusal.reason.as_str())
            .collect();
        assert_eq!(reasons, ["Needs ffmpeg"], "{spec}");
    }
}

#[test]
fn run_without_ffmpeg_is_refused_and_touches_nothing() {
    let folder = scratch("run-without");
    let op = MediaOp::Remux {
        input: Input::new(folder.join("in.mp4"), vec![h264()]),
        out: Output::new(folder.join("out.mkv"), Container::Mkv),
    };
    let backend = nowhere().run();
    let error = block_on(backend.run(op, &NoProgress, CancelToken::new())).expect_err("no ffmpeg");
    assert!(matches!(error, MediaError::Unsupported(_)), "{error}");
    assert!(error.to_string().ends_with("Needs ffmpeg"), "{error}");
    assert!(support::names(&folder).is_empty());
}

#[test]
fn the_places_are_tried_in_order() {
    let root = scratch("order");
    let make = |name: &str| StandIn::new(root.join(name), "");
    let (chosen, on_path, usual) = (make("chosen"), make("on path"), make("usual"));
    let empty = root.join("empty");
    fs::create_dir(&empty).expect("a folder");
    let path = env::join_paths([&empty, &on_path.folder]).expect("a PATH");

    let search = Discovery::new()
        .with_search_path(Some(path))
        .with_folders(vec![usual.folder.clone()]);
    let backend = search.clone().with_program(chosen.program()).run();
    assert_eq!(program(&backend), Some(chosen.program().as_path()));
    // The folder will do as well.
    let backend = search.clone().with_program(&chosen.folder).run();
    assert_eq!(program(&backend), Some(chosen.program().as_path()));

    assert_eq!(
        program(&search.clone().run()),
        Some(on_path.program().as_path())
    );
    let backend = search.clone().with_search_path(None).run();
    assert_eq!(program(&backend), Some(usual.program().as_path()));

    // A choice that is of no use is not the end of the search.
    let wrong = root.join("not there");
    let backend = search.with_program(&wrong).run();
    assert_eq!(program(&backend), Some(on_path.program().as_path()));
    assert_eq!(backend.passed_over()[0].program, wrong);
}

#[test]
fn the_current_folder_is_not_searched() {
    // An empty or a relative entry in PATH stands for the current folder,
    // or one in it.
    let backend = nowhere()
        .with_search_path(Some(env::join_paths(["", ".", "bin"]).expect("a PATH")))
        .with_folders(vec![PathBuf::new(), PathBuf::from(".")])
        .run();
    assert_eq!(backend.status(), &Status::Missing);
    assert_eq!(backend.passed_over(), []);
}

#[test]
fn an_old_ffmpeg_is_not_enough() {
    let root = scratch("old");
    let old = StandIn::new(root.join("old"), "version=4.2.7-0ubuntu0.1");
    let backend = old.backend();
    assert!(matches!(backend.status(), Status::TooOld(_)));
    for spec in every_kind() {
        assert_eq!(backend.supports(&spec), Support::no("Needs a newer ffmpeg"));
    }
    assert_eq!(
        backend.passed_over()[0].reason,
        "ffmpeg 4.2.7-0ubuntu0.1 is too old"
    );

    // A newer one further on is.
    let new = StandIn::new(root.join("new"), "version=n7.1");
    let backend = old.discovery().with_folders(vec![new.folder.clone()]).run();
    assert_eq!(program(&backend), Some(new.program().as_path()));
}

#[test]
fn a_development_build_will_do() {
    let git = StandIn::new(scratch("git"), "version=N-12345-g0123456");
    let backend = git.backend();
    let Status::Ready(tool) = backend.status() else {
        panic!("{}", backend.status());
    };
    assert!(tool.version.is_development());
    assert!(backend.supports(&every_kind()[0]).is_yes());
}

#[test]
fn programs_that_are_no_use() {
    let root = scratch("no-use");
    for (behaviour, reason) in [
        ("version=foreign", "this program is not ffmpeg"),
        (
            "version=fail",
            "dyld: Library not loaded: libx264.164.dylib",
        ),
    ] {
        let program = StandIn::new(root.join(behaviour), behaviour);
        let backend = program.backend();
        assert_eq!(backend.status(), &Status::Missing);
        assert_eq!(backend.passed_over().len(), 1);
        assert_eq!(backend.passed_over()[0].reason, reason);
    }
}

#[test]
fn a_program_that_does_not_answer_is_ended() {
    let stuck = StandIn::new(scratch("stuck"), "version=hang");
    let asked = Instant::now();
    let backend = stuck
        .discovery()
        .with_time_limit(Duration::from_millis(300))
        .run();
    assert!(asked.elapsed() < Duration::from_secs(10));
    assert_eq!(backend.status(), &Status::Missing);
    assert_eq!(backend.passed_over()[0].reason, "it did not answer");
    assert!(!stuck.is_alive());
}

#[test]
fn a_conversion_needs_an_encoder() {
    let bare = StandIn::new(scratch("bare"), "encoders=aac");
    let backend = bare.backend();
    let convert = |codec: AudioCodec, out| {
        let spec = OpSpec::new(OpKind::ExtractAudio, vec![aac()], out)
            .converting_to(AudioTarget::new(codec));
        backend.supports(&spec)
    };
    assert_eq!(convert(AudioCodec::Aac, Container::M4a), Support::Yes);
    assert_eq!(
        convert(AudioCodec::Mp3, Container::Mp3),
        Support::no("This ffmpeg can't make MP3 audio")
    );
}

#[test]
fn asking_what_is_supported_starts_nothing_and_opens_nothing() {
    let stand_in = StandIn::new(scratch("asking"), "");
    let backend = stand_in.backend();
    let starts = stand_in.starts().len();
    assert_eq!(starts, 2, "one for the version, one for the encoders");
    for _ in 0..1000 {
        for spec in every_kind() {
            assert!(backend.supports(&spec).is_yes(), "{spec}");
        }
    }
    assert_eq!(stand_in.starts().len(), starts);
    // The answers are the same with the program and its folder gone.
    fs::remove_dir_all(&stand_in.folder).expect("remove the stand-in");
    for spec in every_kind() {
        assert!(backend.supports(&spec).is_yes(), "{spec}");
    }
}
