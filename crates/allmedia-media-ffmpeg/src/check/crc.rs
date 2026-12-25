//! The checksum in the tables of MPEG-TS and the pages of Ogg: 32 bits, the
//! highest first, by the polynomial of Ethernet. They differ in what it
//! starts with.

const POLYNOMIAL: u32 = 0x04c1_1db7;

/// What each value of the highest byte does to the rest.
const TABLE: [u32; 256] = {
    let mut table = [0; 256];
    let mut n = 0;
    while n < 256 {
        let mut value = (n as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            let carry = value >> 31;
            value = (value << 1) ^ (carry * POLYNOMIAL);
            bit += 1;
        }
        table[n] = value;
        n += 1;
    }
    table
};

/// Goes on from `so_far` with some more bytes.
pub(super) fn crc(so_far: u32, bytes: &[u8]) -> u32 {
    bytes.iter().fold(so_far, |so_far, byte| {
        let [highest, ..] = so_far.to_be_bytes();
        (so_far << 8) ^ TABLE[usize::from(highest ^ byte)]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_checksums() {
        // The published check values of CRC-32/MPEG-2, and of CRC-32/CKSUM,
        // which turns all bits over at the end.
        assert_eq!(crc(u32::MAX, b"123456789"), 0x0376_e6e7);
        assert_eq!(crc(0, b"123456789"), !0x765e_7680);
        assert_eq!(crc(0, b""), 0);
        assert_eq!(crc(crc(0, b"1234"), b"56789"), !0x765e_7680);
    }
}
