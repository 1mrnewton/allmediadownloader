//! Builds a router over two toy backends and asks it which one would take
//! each of a few operations, before any file exists.
//!
//! Run it with `cargo run -p allmedia-media --example plan`.

use std::sync::Arc;

use allmedia_media::{
    AudioCodec, AudioTarget, BoxFuture, CancelToken, Codec, Container, MediaBackend, MediaError,
    MediaOp, MediaOutput, MediaRouter, OpKind, OpSpec, ProgressSink, StreamDesc, Support,
    VideoCodec,
};

/// Stands in for a library that writes MP4 and nothing else.
struct Native;

impl MediaBackend for Native {
    fn name(&self) -> &'static str {
        "native"
    }

    fn supports(&self, spec: &OpSpec) -> Support {
        if spec.convert.is_some() {
            return Support::no("Can't convert audio");
        }
        if !matches!(spec.out, Container::Mp4 | Container::M4a) {
            return Support::no(format!("Can't write {}", spec.out));
        }
        for stream in &spec.inputs {
            match stream.codec {
                Codec::Video(Some(VideoCodec::H264 | VideoCodec::Av1))
                | Codec::Audio(Some(AudioCodec::Aac)) => {}
                other => return Support::no(format!("Can't put {other} into MP4")),
            }
        }
        Support::Yes
    }

    fn run<'a>(
        &'a self,
        _op: MediaOp,
        _progress: &'a dyn ProgressSink,
        _cancel: CancelToken,
    ) -> BoxFuture<'a, Result<MediaOutput, MediaError>> {
        Box::pin(async { Err(MediaError::backend("native", "this example only plans")) })
    }
}

/// Stands in for a program on the user's machine that can do everything,
/// when it is installed.
struct Tool {
    installed: bool,
}

impl MediaBackend for Tool {
    fn name(&self) -> &'static str {
        "tool"
    }

    fn supports(&self, _spec: &OpSpec) -> Support {
        // Whether the program is there was found out when the backend was
        // built. Nothing is looked up here.
        if self.installed {
            Support::Yes
        } else {
            Support::no("Needs the tool installed")
        }
    }

    fn run<'a>(
        &'a self,
        _op: MediaOp,
        _progress: &'a dyn ProgressSink,
        _cancel: CancelToken,
    ) -> BoxFuture<'a, Result<MediaOutput, MediaError>> {
        Box::pin(async { Err(MediaError::backend("tool", "this example only plans")) })
    }
}

/// The questions a quality picker would ask while the user is choosing.
fn questions() -> Vec<OpSpec> {
    // Codecs as a site's manifest names them.
    let h264 = StreamDesc::video(VideoCodec::parse("avc1.64001F")).in_container(Container::Mp4);
    let vp9 = StreamDesc::video(VideoCodec::parse("vp09.00.40.08")).in_container(Container::WebM);
    let aac = StreamDesc::audio(AudioCodec::parse("mp4a.40.2")).in_container(Container::Mp4);
    let opus = StreamDesc::audio(AudioCodec::parse("opus")).in_container(Container::WebM);

    vec![
        OpSpec::new(
            OpKind::Merge,
            vec![h264.clone(), aac.clone()],
            Container::Mp4,
        ),
        OpSpec::new(OpKind::Merge, vec![vp9, opus], Container::WebM),
        OpSpec::new(
            OpKind::ExtractAudio,
            vec![h264.clone(), aac.clone()],
            Container::M4a,
        ),
        OpSpec::new(OpKind::ExtractAudio, vec![h264, aac], Container::Mp3)
            .converting_to(AudioTarget::new(AudioCodec::Mp3).at_kbps(192)),
    ]
}

fn ask(router: &MediaRouter) {
    for spec in questions() {
        match router.plan(&spec) {
            Ok(backend) => println!("  {spec}\n    -> {}", backend.name()),
            Err(unsupported) => {
                println!("  {spec}\n    -> nothing can:");
                for refusal in &unsupported.refusals {
                    println!("       {refusal}");
                }
            }
        }
    }
}

fn main() {
    // Preference order: the native backend first, the tool for the rest.
    println!("With the tool installed:");
    ask(&MediaRouter::new(vec![
        Arc::new(Native),
        Arc::new(Tool { installed: true }),
    ]));

    println!("\nWithout it:");
    let router = MediaRouter::new(vec![Arc::new(Native), Arc::new(Tool { installed: false })]);
    ask(&router);

    println!("\nForced onto the tool, which is not installed:");
    let question = &questions()[0];
    match router.plan_on("tool", question) {
        Ok(backend) => println!("  {question}\n    -> {}", backend.name()),
        Err(unsupported) => println!("  {unsupported}"),
    }
}
