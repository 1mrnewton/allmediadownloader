//! What the two containers may hold, and how they call it.

use allmedia_media::{AudioCodec, Codec, Container, StreamKind, VideoCodec};
use cutlass_matroska::{
    ebml::{self, Children, put_uint},
    ids,
};

use crate::language;

// Elements of RFC 9559 that Cutlass has no name for.
pub(super) const MAX_BLOCK_ADDITION_ID: u32 = 0x55EE;
/// What a number stands for under which blocks have more to them.
pub(super) const BLOCK_ADDITION_MAPPING: u32 = 0x41E4;
const BLOCK_ADD_ID_VALUE: u32 = 0x41F0;
const BLOCK_ADD_ID_TYPE: u32 = 0x41E7;
pub(super) const DISPLAY_UNIT: u32 = 0x54B2;
pub(super) const PROJECTION: u32 = 0x7670;
pub(super) const PROJECTION_TYPE: u32 = 0x7671;
pub(super) const PROJECTION_POSE_YAW: u32 = 0x7673;
pub(super) const PROJECTION_POSE_PITCH: u32 = 0x7674;
pub(super) const PROJECTION_POSE_ROLL: u32 = 0x7675;

/// The number under which a block of VP9 in a WebM has what ITU-T T.35 wraps:
/// the light of HDR10+, picture by picture. It is the same in every such file,
/// so none says it. The type that Matroska has for this is also 4.
pub(super) const T35: u64 = 4;

/// The contents of the mapping that says so.
pub(super) fn t35() -> Vec<u8> {
    let mut mapping = Vec::new();
    put_uint(&mut mapping, BLOCK_ADD_ID_TYPE, T35);
    put_uint(&mut mapping, BLOCK_ADD_ID_VALUE, T35);
    mapping
}

/// Whether the contents of a mapping are about this number.
pub(super) fn maps(mapping: &[u8], number: u64) -> bool {
    let mut parts = Children::new(mapping).flatten();
    parts.any(|part| part.id == BLOCK_ADD_ID_VALUE && ebml::uint(part.id, part.data) == Ok(number))
}

/// Whether a file of this kind may hold the codec and Cutlass writes it there.
/// A video codec without a name is VP8. Into another kind of file goes Opus alone.
pub(super) fn may_hold(out: Container, codec: Codec) -> bool {
    if !matches!(out, Container::WebM | Container::Mkv) {
        return codec == Codec::Audio(Some(AudioCodec::Opus));
    }
    let in_webm = matches!(
        codec,
        Codec::Video(None | Some(VideoCodec::Vp9 | VideoCodec::Av1))
            | Codec::Audio(Some(AudioCodec::Opus | AudioCodec::Vorbis))
    );
    let in_mkv = matches!(
        codec,
        Codec::Video(Some(VideoCodec::H264 | VideoCodec::Hevc))
            | Codec::Audio(Some(AudioCodec::Aac))
    );
    in_webm || in_mkv && out == Container::Mkv
}

/// Why a track is not taken out of a file that [`may_hold`] says no to.
pub(super) fn refused(out: Container, codec: Codec) -> String {
    let kind = match codec {
        Codec::Video(_) => StreamKind::Video,
        Codec::Audio(_) => StreamKind::Audio,
        Codec::Subtitle(_) => StreamKind::Subtitle,
    };
    let (kind, what) = (self::kind(kind), self::codec(codec));
    match out {
        Container::WebM | Container::Mkv => format!("its {kind} is {what}, which {out} can't hold"),
        _ => format!("its {kind} is {what}, which can't be put into {out} yet"),
    }
}

/// What a kind of stream is called in a sentence.
pub(super) fn kind(kind: StreamKind) -> &'static str {
    match kind {
        StreamKind::Video => "video",
        StreamKind::Audio => "audio",
        StreamKind::Subtitle => "subtitles",
    }
}

/// The name of a codec that is copied.
pub(super) fn codec(codec: Codec) -> String {
    match codec {
        Codec::Video(None) => "VP8".into(),
        other => other.to_string(),
    }
}

/// The elements that state a language, given as a BCP 47 tag.
///
/// The older one has three letters, and is all that WebM has. The newer has
/// the whole tag. It is written where the first can't say it all.
pub(crate) fn language(tag: Option<&str>, out: Container) -> Vec<(u32, Vec<u8>)> {
    let code = tag.and_then(language::code);
    let mut elements = vec![(ids::LANGUAGE, code.unwrap_or(*b"und").to_vec())];
    if let Some(tag) = tag
        && out == Container::Mkv
        && code.and_then(language::tag).as_deref() != Some(tag)
    {
        elements.push((ids::LANGUAGE_BCP47, tag.as_bytes().to_vec()));
    }
    elements
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webm_holds_its_own_codecs_and_mkv_those_of_mp4_too() {
        let vp8 = Codec::Video(None);
        for codec in [vp8, VideoCodec::Vp9.into(), AudioCodec::Vorbis.into()] {
            assert!(may_hold(Container::WebM, codec) && may_hold(Container::Mkv, codec));
        }
        for codec in [VideoCodec::H264.into(), Codec::from(AudioCodec::Aac)] {
            assert!(!may_hold(Container::WebM, codec) && may_hold(Container::Mkv, codec));
        }
        for codec in [Codec::Audio(None), AudioCodec::Mp3.into()] {
            assert!(!may_hold(Container::Mkv, codec));
        }
        assert_eq!(super::codec(vp8), "VP8");
        assert_eq!(super::codec(VideoCodec::Av1.into()), "AV1");
    }

    #[test]
    fn a_language_is_stated_as_far_as_the_file_can() {
        let said = |tag, out| {
            let elements = language(tag, out).into_iter();
            let texts = elements.map(|(_, text)| String::from_utf8(text).expect("text"));
            texts.collect::<Vec<_>>()
        };
        assert_eq!(said(Some("fr"), Container::Mkv), ["fra"]);
        assert_eq!(said(Some("pt-BR"), Container::Mkv), ["por", "pt-BR"]);
        assert_eq!(said(Some("pt-BR"), Container::WebM), ["por"]);
        assert_eq!(said(Some("tlh"), Container::Mkv), ["tlh"]);
        assert_eq!(said(None, Container::Mkv), ["und"]);
    }
}
