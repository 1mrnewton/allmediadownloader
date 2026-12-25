//! Which pieces a new peer may download while it is choked (BEP 6).

use std::net::Ipv4Addr;

use crate::InfoHash;

/// How many pieces [`allowed_fast_set`] is usually asked for.
pub const ALLOWED_FAST_COUNT: u32 = 10;

/// The pieces to offer the peer at `ip` as "allowed fast": it may ask for
/// them even while it is choked, so that a client with nothing to trade gets
/// its first pieces quickly.
///
/// The set depends on nothing but the arguments, so every client offers a
/// peer the same pieces and it cannot collect a whole torrent this way.
/// `ip` is the address at the other end of the connection; its last byte
/// does not count, so neighbours share a set. There is no such set for IPv6.
///
/// `pieces` is how many pieces the torrent has and `count` how many to pick,
/// usually [`ALLOWED_FAST_COUNT`]. They come in the order they are drawn: a
/// larger `count` gives the same ones and more. All pieces are returned if
/// the torrent has no more than `count`.
///
/// ```
/// use std::net::Ipv4Addr;
/// use allmedia_torrent::{InfoHash, peer::allowed_fast_set};
///
/// // The example of BEP 6.
/// let hash = InfoHash::new([0xaa; 20]);
/// let set = allowed_fast_set(Ipv4Addr::new(80, 4, 4, 200), hash, 1313, 7);
/// assert_eq!(set, [1059, 431, 808, 1217, 287, 376, 1188]);
/// ```
pub fn allowed_fast_set(ip: Ipv4Addr, info_hash: InfoHash, pieces: u32, count: u32) -> Vec<u32> {
    if pieces <= count {
        return (0..pieces).collect();
    }
    let [a, b, c, _] = ip.octets();
    let mut seed = vec![a, b, c, 0];
    seed.extend_from_slice(info_hash.as_bytes());

    // Each hash is the seed of the next and gives five numbers.
    let mut set = Vec::new();
    let mut hash = InfoHash::of(&seed);
    loop {
        for number in hash.as_bytes().as_chunks::<4>().0 {
            if set.len() >= count as usize {
                return set;
            }
            let index = u32::from_be_bytes(*number) % pieces;
            if !set.contains(&index) {
                set.push(index);
            }
        }
        hash = InfoHash::of(hash.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: InfoHash = InfoHash::new([0xaa; 20]);

    #[test]
    fn both_examples_of_the_document() {
        let ip = Ipv4Addr::new(80, 4, 4, 200);
        let nine = [1059, 431, 808, 1217, 287, 376, 1188, 353, 508];
        assert_eq!(allowed_fast_set(ip, HASH, 1313, 7), nine[..7]);
        assert_eq!(allowed_fast_set(ip, HASH, 1313, 9), nine);
        // The last byte of the address does not count, the third does.
        let neighbour = Ipv4Addr::new(80, 4, 4, 1);
        assert_eq!(allowed_fast_set(neighbour, HASH, 1313, 9), nine);
        let stranger = Ipv4Addr::new(80, 4, 5, 200);
        assert_ne!(allowed_fast_set(stranger, HASH, 1313, 9), nine);
    }

    #[test]
    fn small_torrents_and_small_sets() {
        let ip = Ipv4Addr::LOCALHOST;
        assert!(allowed_fast_set(ip, HASH, 0, 10).is_empty());
        assert!(allowed_fast_set(ip, HASH, 100, 0).is_empty());
        assert_eq!(allowed_fast_set(ip, HASH, 3, 10), [0, 1, 2]);
        for pieces in 1..40 {
            let mut set = allowed_fast_set(ip, HASH, pieces, ALLOWED_FAST_COUNT);
            assert_eq!(set.len() as u32, pieces.min(ALLOWED_FAST_COUNT));
            assert!(set.iter().all(|index| *index < pieces));
            set.sort_unstable();
            set.dedup();
            assert_eq!(set.len() as u32, pieces.min(ALLOWED_FAST_COUNT));
        }
    }
}
