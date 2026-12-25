//! MPEG-TS packets, as far as two questions need them: is this MPEG-TS, and
//! is it encrypted.

const PACKET: usize = 188;
const SYNC: u8 = 0x47;

/// Where the packets start, or `None` when this is not MPEG-TS. A few bytes
/// of something else may come first.
pub(super) fn start(head: &[u8]) -> Option<usize> {
    (0..head.len().min(PACKET)).find(|&at| {
        let packets = head[at..].chunks(PACKET);
        // One match proves nothing; a short piece may hold no more than two.
        let whole = packets.len().min(5);
        whole >= 2 && head[at..].chunks(PACKET).take(whole).all(|p| p[0] == SYNC)
    })
}

/// How the packets say they are encrypted, if they do.
///
/// Broadcast scrambling is marked in every packet. HLS sample encryption
/// leaves the packets alone and has stream types of its own.
pub(super) fn protection(head: &[u8]) -> Option<&'static str> {
    let (packets, _) = head.get(start(head)?..)?.as_chunks::<PACKET>();
    let mut tables = Vec::new();
    for packet in packets {
        if packet[0] != SYNC {
            continue;
        }
        let pid = u16::from_be_bytes([packet[1] & 0x1f, packet[2]]);
        if pid != 0x1fff && packet[3] & 0xc0 != 0 {
            return Some("scrambled");
        }
        let starts_here = packet[1] & 0x40 != 0;
        let Some(section) = section(packet).filter(|_| starts_here) else {
            continue;
        };
        if pid == 0 {
            tables.extend(programmes(section));
        } else if tables.contains(&pid) && stream_types(section).any(is_encrypted) {
            return Some("SAMPLE-AES");
        }
    }
    None
}

fn is_encrypted(stream_type: u8) -> bool {
    // H.264, AAC, AC-3 and E-AC-3 with encrypted samples.
    matches!(stream_type, 0xdb | 0xcf | 0xc1 | 0xc2)
}

/// The table a packet carries, without what comes before it.
fn section(packet: &[u8]) -> Option<&[u8]> {
    let payload = match packet[3] & 0x30 {
        0x10 => 4,
        0x30 => 5 + usize::from(packet[4]),
        _ => return None,
    };
    let pointer = usize::from(*packet.get(payload)?);
    packet.get(payload + 1 + pointer..)
}

/// A table's bytes after its fixed header and before its checksum, as far as
/// this packet has them.
fn body(section: &[u8], header: usize) -> &[u8] {
    let len = section.get(1..3).map_or(0, |bytes| {
        usize::from(u16::from_be_bytes([bytes[0] & 0x0f, bytes[1]]))
    });
    let end = (3 + len).saturating_sub(4).min(section.len());
    section.get(header..end).unwrap_or(&[])
}

/// Where the list of programmes says each programme's own table is.
fn programmes(section: &[u8]) -> impl Iterator<Item = u16> {
    let (entries, _) = body(section, 8).as_chunks::<4>();
    entries
        .iter()
        .filter(|entry| entry[..2] != [0, 0])
        .map(|entry| u16::from_be_bytes([entry[2] & 0x1f, entry[3]]))
}

/// The stream types in a programme's table.
fn stream_types(section: &[u8]) -> impl Iterator<Item = u8> {
    let entries = body(section, 10);
    let skip = section.get(10..12).map_or(0, |bytes| {
        usize::from(u16::from_be_bytes([bytes[0] & 0x0f, bytes[1]]))
    });
    let mut rest = entries.get(2 + skip..).unwrap_or(&[]);
    std::iter::from_fn(move || {
        let entry = rest.get(..5)?;
        let info = usize::from(u16::from_be_bytes([entry[3] & 0x0f, entry[4]]));
        rest = rest.get(5 + info..).unwrap_or(&[]);
        Some(entry[0])
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    fn packet(pid: u16, first: bool, payload: &[u8]) -> Vec<u8> {
        let [high, low] = pid.to_be_bytes();
        let mut out = vec![SYNC, high | if first { 0x40 } else { 0 }, low, 0x10];
        out.extend_from_slice(payload);
        out.resize(PACKET, 0xff);
        out
    }

    fn table(id: u8, header: &[u8], entries: &[u8]) -> Vec<u8> {
        let len = u16::try_from(header.len() + entries.len() + 4).expect("small");
        let [high, low] = len.to_be_bytes();
        let mut out = vec![0, id, 0xb0 | high, low];
        out.extend_from_slice(header);
        out.extend_from_slice(entries);
        out.extend([0; 4]);
        out
    }

    /// A stream with one programme of these stream types.
    pub(crate) fn stream(types: &[u8]) -> Vec<u8> {
        let mut out = packet(0, true, &table(0, &[0, 1, 0xc1, 0, 0], &[0, 1, 0xe1, 0]));
        let entries: Vec<u8> = types
            .iter()
            .flat_map(|t| [*t, 0xe1, 1, 0xf0, 2, 9, 9])
            .collect();
        let header = [0, 1, 0xc1, 0, 0, 0xe1, 1, 0xf0, 3, 7, 7, 7];
        out.extend(packet(0x100, true, &table(2, &header, &entries)));
        for _ in 0..6 {
            out.extend(packet(0x101, false, &[1; 184]));
        }
        out
    }

    #[test]
    fn packets_are_found() {
        let clear = stream(&[0x1b, 0x0f]);
        assert_eq!(start(&clear), Some(0));
        assert_eq!(start(&clear[..PACKET * 2]), Some(0));
        let mut late = b"junk".to_vec();
        late.extend(&clear);
        assert_eq!(start(&late), Some(4));
        assert_eq!(start(&[0; 1000]), None);
        assert_eq!(start(&[SYNC]), None);
        assert_eq!(start(b""), None);
        assert_eq!(start(b"GIF89a, which begins with the same letter"), None);
    }

    #[test]
    fn a_clear_stream_is_clear() {
        assert_eq!(protection(&stream(&[0x1b, 0x0f, 0x15])), None);
        assert_eq!(protection(&stream(&[])), None);
        assert_eq!(protection(b""), None);
    }

    #[test]
    fn encrypted_streams_are_noticed() {
        assert_eq!(protection(&stream(&[0x1b, 0xcf])), Some("SAMPLE-AES"));
        assert_eq!(protection(&stream(&[0xdb])), Some("SAMPLE-AES"));
        let mut scrambled = stream(&[0x1b]);
        scrambled[4 * PACKET + 3] |= 0x80;
        assert_eq!(protection(&scrambled), Some("scrambled"));
    }

    #[test]
    fn nonsense_does_no_harm() {
        let mut bytes = stream(&[0x1b, 0x0f]);
        for at in 0..2 * PACKET {
            let was = bytes[at];
            for value in [0, 0x30, 0x7f, 0xff] {
                bytes[at] = value;
                let _ = protection(&bytes);
            }
            bytes[at] = was;
        }
    }
}
