//! MPEG transport streams into MP4: what comes out is what went in.

mod support;

use allmedia_media::{Container, MediaOp, Output, VideoCodec};
use support::{
    listing, read,
    ts::{Pieces, both, is_whole, origin},
};

/// The fixtures, and the codec of their picture.
const ALL: [(&str, VideoCodec); 3] = [
    ("h264", VideoCodec::H264),
    ("plain", VideoCodec::H264),
    ("hevc", VideoCodec::Hevc),
];

#[test]
fn the_pieces_of_a_stream_become_the_file_they_were_cut_from() {
    for (name, codec) in ALL {
        let dir = support::scratch(&format!("ts-join-{name}"));
        let out = dir.join("out.mp4");
        let op = MediaOp::JoinSegments {
            init: None,
            segments: Pieces::of(name).write(&dir),
            streams: both(codec),
            out: Output::new(&out, Container::Mp4),
        };
        let result = support::run(op).expect("joined");
        support::plain_layout(&out, b"isom").expect("a plain file");
        assert_eq!(listing(&dir).len(), 4);
        assert_eq!(result.streams.len(), 2);
        assert_eq!(result.streams[0].video_codec(), Some(codec));

        let got = read(&out).expect("read back");
        is_whole(&got, name);
        // The parameter sets are where the origin has them, and the same.
        let (video, want) = (got.video(), origin(name));
        assert_eq!(video.entry, want.video().entry, "{name}");
        let mut described = want.video().extradata.clone();
        if codec == VideoCodec::Hevc {
            // One list more, with the encoder's note. That stays with the
            // pictures here.
            described[22] -= 1;
            described.truncate(video.extradata.len());
        }
        assert_eq!(video.extradata, described, "{name}");
        // The frames of a transport stream say the first two bytes. What the
        // origin has after them is that nothing is hidden in the sound.
        let settings = &got.audio().extradata;
        assert_eq!(settings.len(), 2, "{name}");
        assert!(want.audio().extradata.starts_with(settings), "{name}");
    }
}
