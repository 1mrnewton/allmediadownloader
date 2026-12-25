//! Telling what kind of pieces a stream has from their first bytes.

/// What the pieces of a stream are.
///
/// Read from the first bytes of the initialization section, or of the first
/// segment when there is none. The playlist and the links' extensions are
/// not asked: neither is reliable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Container {
    /// MPEG transport stream segments: joined by putting them end to end.
    MpegTs,
    /// Fragmented MP4: an initialization section, then fragments.
    FragmentedMp4,
    /// WebM, or another kind of Matroska: a header, then clusters.
    WebM,
    /// None of these. Packed audio (AAC or MP3 with an ID3 header) and
    /// WebVTT subtitles end here.
    Unknown,
}

/// How many bytes [`sniff`] wants to see: enough for two transport stream
/// packets.
pub(crate) const HEAD_BYTES: usize = 2 * TS_PACKET;

const TS_PACKET: usize = 188;
const TS_SYNC: u8 = 0x47;

/// The box types an MP4 initialization section or fragment starts with.
const MP4_BOXES: [&[u8; 4]; 8] = [
    b"ftyp", b"styp", b"moov", b"moof", b"sidx", b"emsg", b"prft", b"free",
];

/// How every Matroska file starts, WebM among them.
const EBML: [u8; 4] = [0x1a, 0x45, 0xdf, 0xa3];

/// Names the container from the first bytes of a piece.
pub(crate) fn sniff(head: &[u8]) -> Container {
    // A transport stream is packets of 188 bytes, each starting with the
    // sync byte. One sync byte alone could be anything, so the second
    // packet is checked as well when the piece is long enough to have one.
    let second_packet = head.get(TS_PACKET).is_none_or(|byte| *byte == TS_SYNC);
    if head.len() >= TS_PACKET && head[0] == TS_SYNC && second_packet {
        return Container::MpegTs;
    }
    // An MP4 file is boxes: four bytes of size, then four of type.
    if let Some(kind) = head.get(4..8)
        && MP4_BOXES.iter().any(|known| kind == known.as_slice())
    {
        return Container::FragmentedMp4;
    }
    if head.starts_with(&EBML) {
        return Container::WebM;
    }
    Container::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(packets: usize) -> Vec<u8> {
        let mut data = vec![0xAAu8; packets * TS_PACKET];
        for packet in data.chunks_mut(TS_PACKET) {
            packet[0] = TS_SYNC;
        }
        data
    }

    #[test]
    fn transport_stream_packets_are_recognised() {
        assert_eq!(sniff(&ts(1)), Container::MpegTs);
        assert_eq!(sniff(&ts(2)), Container::MpegTs);
        assert_eq!(sniff(&ts(2)[..HEAD_BYTES.min(300)]), Container::MpegTs);
    }

    #[test]
    fn one_sync_byte_is_not_a_transport_stream() {
        let mut data = ts(2);
        data[TS_PACKET] = 0x00;
        assert_eq!(sniff(&data), Container::Unknown);
        assert_eq!(sniff(&[TS_SYNC; 10]), Container::Unknown);
    }

    #[test]
    fn mp4_boxes_are_recognised() {
        for kind in [b"ftyp", b"styp", b"moof", b"moov", b"sidx"] {
            let mut data = vec![0, 0, 0, 24];
            data.extend_from_slice(kind);
            data.extend_from_slice(&[0; 16]);
            assert_eq!(sniff(&data), Container::FragmentedMp4, "{kind:?}");
        }
    }

    #[test]
    fn a_webm_header_is_recognised() {
        assert_eq!(sniff(b"\x1a\x45\xdf\xa3\x9f\x42\x86\x81"), Container::WebM);
        assert_eq!(sniff(b"\x1a\x45\xdf"), Container::Unknown);
    }

    #[test]
    fn anything_else_is_unknown() {
        assert_eq!(sniff(b""), Container::Unknown);
        assert_eq!(
            sniff(b"ID3\x04\x00\x00\x00\x00\x00\x3f"),
            Container::Unknown
        );
        assert_eq!(
            sniff(b"WEBVTT\n\n00:00.000 --> 00:01.000\nhello\n"),
            Container::Unknown
        );
        assert_eq!(sniff(b"\x00\x00\x00\x18abcd"), Container::Unknown);
    }
}
