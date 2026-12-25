//! The AES-128 block cipher (FIPS-197), for decryption.
//!
//! **Not for secrets.** The tables are looked up by the data and the key, so
//! how long a block takes depends on both, and someone who can time it can
//! learn about them. That is of no matter here: the key of an ordinary HLS
//! stream is handed to everyone who asks for it. Do not use this code where
//! a key has to stay unknown.
//!
//! The state is four 32-bit words, one for each column, with the first byte
//! of a column in the highest bits. Every table is computed at compile time
//! from the arithmetic the standard defines it by; none is typed in.

const ROUNDS: usize = 10;

/// One round key: a word for each column.
type RoundKey = [u32; 4];

/// The key schedule, one round key for each round and one before the first.
type Schedule = [RoundKey; ROUNDS + 1];

/// Multiplies by x in the field of FIPS-197, section 4.2: shift left, and
/// reduce by the polynomial x^8 + x^4 + x^3 + x + 1.
const fn times_x(value: u8) -> u8 {
    let reduce = if value & 0x80 == 0 { 0 } else { 0x1b };
    (value << 1) ^ reduce
}

/// Multiplies two elements of the field.
const fn multiply(mut a: u8, mut b: u8) -> u8 {
    let mut product = 0;
    while b != 0 {
        if b & 1 != 0 {
            product ^= a;
        }
        a = times_x(a);
        b >>= 1;
    }
    product
}

/// The substitution table (FIPS-197, section 5.1.1): the inverse of a byte
/// in the field, put through a fixed affine map. Zero has no inverse and
/// counts as its own.
const SBOX: [u8; 256] = {
    let mut table = [0; 256];
    // Zero through the affine map is its constant.
    table[0] = 0x63;
    // 3 generates every non-zero element, and 0xf6 is its inverse. So the
    // powers of the two run through all elements and their inverses in step.
    let mut element = 1_u8;
    let mut inverse = 1_u8;
    let mut step = 0;
    while step < 255 {
        table[element as usize] = inverse
            ^ inverse.rotate_left(1)
            ^ inverse.rotate_left(2)
            ^ inverse.rotate_left(3)
            ^ inverse.rotate_left(4)
            ^ 0x63;
        element = multiply(element, 3);
        inverse = multiply(inverse, 0xf6);
        step += 1;
    }
    table
};

/// [`SBOX`] read backwards.
static INVERSE_SBOX: [u8; 256] = {
    let mut table = [0; 256];
    let mut byte = 0;
    while byte < 256 {
        table[SBOX[byte] as usize] = byte as u8;
        byte += 1;
    }
    table
};

/// `InvSubBytes` and `InvMixColumns` in one lookup: what a byte of the state
/// adds to its new column. One table for each of the four rows; each is the
/// one before, turned by a byte.
static INVERSE_ROUND: [[u32; 256]; 4] = {
    let mut tables = [[0; 256]; 4];
    let mut byte = 0;
    while byte < 256 {
        let value = INVERSE_SBOX[byte];
        // The first column of the InvMixColumns matrix (section 5.3.3).
        let column = u32::from_be_bytes([
            multiply(value, 0x0e),
            multiply(value, 0x09),
            multiply(value, 0x0d),
            multiply(value, 0x0b),
        ]);
        let mut row = 0;
        while row < 4 {
            tables[row][byte] = column.rotate_right(8 * row as u32);
            row += 1;
        }
        byte += 1;
    }
    tables
};

/// `KeyExpansion` (FIPS-197, section 5.2).
fn expand(key: [u8; 16]) -> Schedule {
    let mut schedule = [columns(key); ROUNDS + 1];
    let mut constant = 1;
    for round in 1..=ROUNDS {
        let before = schedule[round - 1];
        let mut word = before[3]
            .rotate_left(8)
            .to_be_bytes()
            .map(|byte| SBOX[usize::from(byte)]);
        word[0] ^= constant;
        constant = times_x(constant);

        let mut last = u32::from_be_bytes(word);
        for (new, old) in schedule[round].iter_mut().zip(before) {
            last ^= old;
            *new = last;
        }
    }
    schedule
}

/// A block as four columns.
#[inline]
fn columns(block: [u8; 16]) -> [u32; 4] {
    let block = u128::from_be_bytes(block);
    [96, 64, 32, 0].map(|shift| (block >> shift) as u32)
}

/// Four columns as a block.
#[inline]
fn block(columns: [u32; 4]) -> [u8; 16] {
    let block = columns
        .iter()
        .fold(0, |block, column| (block << 32) | u128::from(*column));
    block.to_be_bytes()
}

/// `InvMixColumns` of one column. The round tables undo the substitution as
/// well, so it is done once first to cancel that out.
fn inverse_mix(column: u32) -> u32 {
    let bytes = column.to_be_bytes();
    INVERSE_ROUND
        .iter()
        .zip(bytes)
        .fold(0, |mixed, (table, byte)| {
            mixed ^ table[usize::from(SBOX[usize::from(byte)])]
        })
}

/// A key made ready to decrypt blocks.
///
/// It has no `Debug` on purpose: the schedule starts with the key itself.
#[derive(Clone)]
pub(crate) struct BlockDecrypter {
    /// The round keys in the order decryption uses them, prepared for the
    /// equivalent inverse cipher (FIPS-197, section 5.3.5).
    schedule: Schedule,
}

impl BlockDecrypter {
    pub(crate) fn new(key: [u8; 16]) -> Self {
        let mut schedule = expand(key);
        schedule.reverse();
        for round_key in &mut schedule[1..ROUNDS] {
            *round_key = round_key.map(inverse_mix);
        }
        Self { schedule }
    }

    /// `InvCipher`: decrypts one block.
    #[inline]
    pub(crate) fn decrypt(&self, input: [u8; 16]) -> [u8; 16] {
        let [first, middle @ .., last] = &self.schedule;

        let mut state = add(columns(input), first);
        for round_key in middle {
            // InvShiftRows moves row n of a column n columns to the right,
            // so each byte comes from that many columns to the left.
            let mixed = |a: usize, b: usize, c: usize, d: usize| {
                INVERSE_ROUND[0][byte(state[a], 0)]
                    ^ INVERSE_ROUND[1][byte(state[b], 1)]
                    ^ INVERSE_ROUND[2][byte(state[c], 2)]
                    ^ INVERSE_ROUND[3][byte(state[d], 3)]
            };
            state = add(
                [
                    mixed(0, 3, 2, 1),
                    mixed(1, 0, 3, 2),
                    mixed(2, 1, 0, 3),
                    mixed(3, 2, 1, 0),
                ],
                round_key,
            );
        }

        // The last round mixes no columns.
        let plain = |a: usize, b: usize, c: usize, d: usize| {
            u32::from_be_bytes([
                INVERSE_SBOX[byte(state[a], 0)],
                INVERSE_SBOX[byte(state[b], 1)],
                INVERSE_SBOX[byte(state[c], 2)],
                INVERSE_SBOX[byte(state[d], 3)],
            ])
        };
        let state = [
            plain(0, 3, 2, 1),
            plain(1, 0, 3, 2),
            plain(2, 1, 0, 3),
            plain(3, 2, 1, 0),
        ];
        block(add(state, last))
    }
}

/// `AddRoundKey`.
#[inline]
fn add(state: [u32; 4], round_key: &RoundKey) -> [u32; 4] {
    std::array::from_fn(|column| state[column] ^ round_key[column])
}

/// The byte of a column in one row, as a table index. Row 0 is the highest.
#[inline]
fn byte(column: u32, row: usize) -> usize {
    usize::from((column >> (24 - 8 * row)) as u8)
}

/// `Cipher` (FIPS-197, section 5.1): encrypts one block.
///
/// Nothing in this crate encrypts outside its tests. This follows the
/// standard step by step, byte by byte, and shares only [`SBOX`] and the key
/// expansion with decryption, so that each checks the other.
#[cfg(test)]
pub(crate) fn encrypt(key: [u8; 16], input: [u8; 16]) -> [u8; 16] {
    let schedule = expand(key).map(block);
    let add = |state: [u8; 16], round_key: [u8; 16]| -> [u8; 16] {
        std::array::from_fn(|index| state[index] ^ round_key[index])
    };

    let mut state = add(input, schedule[0]);
    for (round, round_key) in schedule.iter().enumerate().skip(1) {
        // SubBytes and ShiftRows: row n moves n columns to the left.
        state = std::array::from_fn(|index| {
            let (column, row) = (index / 4, index % 4);
            SBOX[usize::from(state[(column + row) % 4 * 4 + row])]
        });
        if round < ROUNDS {
            // MixColumns (section 5.1.3).
            state = std::array::from_fn(|index| {
                let (column, row) = (index / 4 * 4, index % 4);
                let at = |offset: usize| state[column + (row + offset) % 4];
                multiply(at(0), 2) ^ multiply(at(1), 3) ^ at(2) ^ at(3)
            });
        }
        state = add(state, *round_key);
    }
    state
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> [u8; 16] {
        u128::from_str_radix(text, 16).unwrap().to_be_bytes()
    }

    #[track_caller]
    fn both_directions(key: &str, plain: &str, encrypted: &str) {
        let (key, plain, encrypted) = (hex(key), hex(plain), hex(encrypted));
        assert_eq!(encrypt(key, plain), encrypted);
        assert_eq!(BlockDecrypter::new(key).decrypt(encrypted), plain);
    }

    #[test]
    fn fips_197_appendix_b() {
        both_directions(
            "2b7e151628aed2a6abf7158809cf4f3c",
            "3243f6a8885a308d313198a2e0370734",
            "3925841d02dc09fbdc118597196a0b32",
        );
    }

    #[test]
    fn fips_197_appendix_c_1() {
        both_directions(
            "000102030405060708090a0b0c0d0e0f",
            "00112233445566778899aabbccddeeff",
            "69c4e0d86a7b0430d8cdb78070b4c55a",
        );
    }

    #[test]
    fn fips_197_appendix_a_1_key_expansion() {
        let schedule = expand(hex("2b7e151628aed2a6abf7158809cf4f3c"));
        assert_eq!(
            schedule[1],
            [0xa0fa_fe17, 0x8854_2cb1, 0x23a3_3939, 0x2a6c_7605]
        );
        assert_eq!(
            schedule[10],
            [0xd014_f9a8, 0xc9ee_2589, 0xe13f_0cc8, 0xb663_0ca6]
        );
    }

    #[test]
    fn the_substitution_table_is_the_standards() {
        // The example of section 5.1.1, and the corners of figure 7.
        assert_eq!(SBOX[0x53], 0xed);
        assert_eq!(SBOX[0x00], 0x63);
        assert_eq!(SBOX[0x0f], 0x76);
        assert_eq!(SBOX[0xf0], 0x8c);
        assert_eq!(SBOX[0xff], 0x16);
        for byte in 0..=255_u8 {
            assert_eq!(INVERSE_SBOX[usize::from(SBOX[usize::from(byte)])], byte);
        }
    }

    #[test]
    fn field_products_from_the_standard() {
        // Sections 4.2 and 4.2.1.
        assert_eq!(multiply(0x57, 0x83), 0xc1);
        assert_eq!(multiply(0x57, 0x13), 0xfe);
        assert_eq!(multiply(0x03, 0xf6), 1);
    }

    #[test]
    fn decryption_undoes_encryption() {
        // Each round feeds the next, so the keys and blocks are all over.
        let mut key = [0; 16];
        let mut plain = [0xff; 16];
        for _ in 0..1000 {
            let encrypted = encrypt(key, plain);
            assert_eq!(BlockDecrypter::new(key).decrypt(encrypted), plain);
            key = plain;
            plain = encrypted;
        }
    }
}
