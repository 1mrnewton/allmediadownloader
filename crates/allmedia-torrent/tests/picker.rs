//! The rules of the piece picker, one by one.
//!
//! No test reads a clock: every time is written down.

use std::collections::BTreeSet;
use std::time::Duration;

use allmedia_torrent::Info;
use allmedia_torrent::bencode::Item;
use allmedia_torrent::peer::{BLOCK_SIZE, Bitfield, Block};
use allmedia_torrent::picker::{PeerKey, Picker, PickerError, Priority, Received};

const NOW: Duration = Duration::from_secs(100);

const A: PeerKey = PeerKey(1);
const B: PeerKey = PeerKey(2);
const C: PeerKey = PeerKey(3);
const D: PeerKey = PeerKey(4);

fn s(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

/// A torrent of files with these lengths.
fn info(piece_length: u64, files: &[u64]) -> Info {
    let total: u64 = files.iter().sum();
    let list = files.iter().enumerate().map(|(number, length)| {
        Item::dict([
            ("length", Item::from(*length as i64)),
            ("path", Item::list([Item::from(format!("{number}"))])),
        ])
    });
    let hashes = vec![0; total.div_ceil(piece_length) as usize * 20];
    let dict = Item::dict([
        ("files", Item::list(list)),
        ("name", Item::from("test")),
        ("piece length", Item::from(piece_length as i64)),
        ("pieces", Item::from(hashes)),
    ]);
    Info::from_bytes(&dict.encode()).expect("a torrent")
}

/// A torrent of `pieces` pieces of `blocks` blocks each.
fn even(pieces: u32, blocks: u32) -> Info {
    let piece = u64::from(blocks * BLOCK_SIZE);
    info(piece, &[u64::from(pieces) * piece])
}

fn some(count: u32, pieces: impl IntoIterator<Item = u32>) -> Bitfield {
    let mut field = Bitfield::none(count);
    for index in pieces {
        field.set(index);
    }
    field
}

fn picker(info: &Info) -> Picker {
    let count = info.piece_count() as u32;
    Picker::new(info, &Bitfield::none(count), 1).expect("a picker")
}

/// A picker that has its first four pieces, the last four of the torrent.
fn past_the_start(info: &Info) -> Picker {
    let count = info.piece_count() as u32;
    Picker::new(info, &some(count, count - 4..count), 1).expect("a picker")
}

fn join(picker: &mut Picker, peer: PeerKey, pieces: Bitfield) {
    picker.join(peer, pieces);
    picker.unchoked(peer);
}

fn indexes(blocks: &[Block]) -> Vec<u32> {
    blocks.iter().map(|block| block.index).collect()
}

fn deliver(picker: &mut Picker, peer: PeerKey, blocks: &[Block]) {
    for block in blocks {
        let received = picker.received(peer, *block, NOW);
        assert_ne!(received, Received::Unwanted, "{block:?}");
    }
}

#[test]
fn a_piece_is_cut_into_blocks_of_16_kib() {
    let info = info(40_000, &[50_000]);
    let mut picker = picker(&info);
    join(&mut picker, A, Bitfield::all(2));
    let mut blocks = picker.next(A, 10, NOW);
    blocks.sort();
    let block = |index, begin, length| Block {
        index,
        begin,
        length,
    };
    assert_eq!(
        blocks,
        [
            block(0, 0, 16_384),
            block(0, 16_384, 16_384),
            block(0, 32_768, 7_232),
            block(1, 0, 10_000),
        ]
    );
    assert_eq!(picker.requested(A).collect::<Vec<_>>(), blocks);
}

#[test]
fn the_rarest_wanted_piece_comes_first() {
    let info = even(24, 1);
    let mut picker = past_the_start(&info);
    // Piece 0 has one holder, piece 1 two, and so on up to piece 9.
    for peer in 0..10 {
        join(&mut picker, PeerKey(10 + peer), some(24, peer as u32..10));
    }
    join(&mut picker, A, Bitfield::all(24));
    assert_eq!((picker.holders(0), picker.holders(9)), (2, 11));
    assert_eq!(picker.holders(15), 1);
    // 10 to 19 are only at A.
    let mut first = indexes(&picker.next(A, 10, NOW));
    first.sort_unstable();
    assert_eq!(first, (10..20).collect::<Vec<_>>());
    assert_eq!(
        indexes(&picker.next(A, 10, NOW)),
        (0..10).collect::<Vec<_>>()
    );
}

#[test]
fn rarity_follows_what_peers_say_and_who_leaves() {
    let info = even(8, 1);
    let mut picker = past_the_start(&info);
    join(&mut picker, A, Bitfield::all(8));
    join(&mut picker, B, some(8, [0, 1, 2]));
    join(&mut picker, C, some(8, [0, 1, 3]));
    join(&mut picker, D, Bitfield::none(8));
    // 0 and 1 have three holders, 2 and 3 have two.
    picker.have(D, 2);
    picker.have(D, 2);
    assert_eq!(picker.holders(2), 3);
    assert_eq!(indexes(&picker.next(A, 1, NOW)), [3]);
    picker.leave(C);
    let mut next = indexes(&picker.next(A, 2, NOW));
    next.sort_unstable();
    assert_eq!(next, [0, 1]);
}

#[test]
fn the_first_four_pieces_are_not_chosen_by_rarity() {
    let info = even(100, 1);
    let mut firsts = BTreeSet::new();
    for seed in 0..50 {
        let mut picker = Picker::new(&info, &Bitfield::none(100), seed).expect("a picker");
        join(&mut picker, A, Bitfield::all(100));
        // Pieces 0 to 9 are rare, all others are at eleven peers.
        for peer in 0..10 {
            join(&mut picker, PeerKey(10 + peer), some(100, 10..100));
        }
        for number in 0..4 {
            let block = picker.next(A, 1, NOW)[0];
            if number == 0 {
                firsts.insert(block.index);
            }
            deliver(&mut picker, A, &[block]);
            picker.verified(block.index);
        }
        let rare = picker.pieces().iter().filter(|index| *index < 10).count();
        // The fifth is one of the rare ones, if those are not here already.
        assert!(rare < 4, "seed {seed}");
        assert!(picker.next(A, 1, NOW)[0].index < 10, "seed {seed}");
    }
    assert!(firsts.len() > 25, "{firsts:?}");
    assert!(firsts.iter().filter(|index| **index < 10).count() < 10);
}

#[test]
fn a_begun_piece_is_finished_first() {
    let info = even(20, 4);
    let mut picker = past_the_start(&info);
    join(&mut picker, A, Bitfield::all(20));
    join(&mut picker, B, Bitfield::all(20));
    let begun = picker.next(A, 1, NOW)[0].index;
    // Also by somebody else, and before another piece is begun.
    assert_eq!(indexes(&picker.next(B, 3, NOW)), [begun; 3]);
    let other = picker.next(A, 5, NOW);
    assert!(other.iter().all(|block| block.index != begun));
    assert_eq!(indexes(&other[..4]), [other[0].index; 4]);
}

#[test]
fn no_piece_is_asked_from_a_peer_that_lacks_it() {
    let info = even(30, 2);
    let mut picker = past_the_start(&info);
    join(&mut picker, A, some(30, [3, 7, 11, 29]));
    let mut asked = indexes(&picker.next(A, 100, NOW));
    asked.sort_unstable();
    // It has 29, and so do we.
    assert_eq!(asked, [3, 3, 7, 7, 11, 11]);
    picker.have(A, 12);
    assert_eq!(indexes(&picker.next(A, 100, NOW)), [12, 12]);
}

#[test]
fn nothing_unselected_is_asked_for() {
    // Pieces: file 0 has 0 to 2, file 1 has 2 to 5, file 2 is empty and
    // file 3 has 5 to 7.
    let block = u64::from(BLOCK_SIZE);
    let info = info(block, &[2 * block + 5, 3 * block, 0, 2 * block + 7]);
    let mut picker = picker(&info);
    join(&mut picker, A, Bitfield::all(8));
    use Priority::{Normal, Skip};
    assert_eq!(picker.set_files(&[Skip, Normal, Normal, Skip]), Ok(vec![]));
    let mut asked = indexes(&picker.next(A, 100, NOW));
    asked.sort_unstable();
    assert_eq!(asked, [2, 3, 4, 5]);

    // What is not wanted any more is taken back.
    let cancelled = picker
        .set_files(&[Normal, Skip, Skip, Skip])
        .expect("files");
    let mut cancelled: Vec<_> = cancelled.iter().map(|(peer, b)| (*peer, b.index)).collect();
    cancelled.sort_unstable();
    assert_eq!(cancelled, [(A, 3), (A, 4), (A, 5)]);
    let mut asked = indexes(&picker.next(A, 100, NOW));
    asked.sort_unstable();
    assert_eq!(asked, [0, 1]);

    assert!(!picker.is_complete());
    for index in 0..3 {
        picker.verified(index);
    }
    assert!(picker.is_complete() && !picker.is_interesting(A));
    let wrong = PickerError::FileCount {
        expected: 4,
        actual: 1,
    };
    assert_eq!(picker.set_files(&[Normal]), Err(wrong));
}

#[test]
fn a_higher_priority_comes_first_at_every_step() {
    use Priority::{High, Low, Normal};
    let piece = u64::from(2 * BLOCK_SIZE);
    let info = info(piece, &[4 * piece, 4 * piece, 4 * piece, 4 * piece]);
    for (have, sequential) in [(0, false), (4, false), (0, true)] {
        let mut picker = Picker::new(&info, &some(16, 0..have), 1).expect("a picker");
        picker.set_sequential(sequential);
        picker
            .set_files(&[Low, Normal, High, Normal])
            .expect("files");
        join(&mut picker, A, Bitfield::all(16));
        // The high ones are the most common.
        join(&mut picker, B, some(16, 8..12));
        let files: Vec<u32> = indexes(&picker.next(A, 16, NOW))
            .iter()
            .map(|i| i / 4)
            .collect();
        assert_eq!(files[..8], [2; 8]);
        assert!(files[8..].iter().all(|file| *file != 0));
        // Begun pieces are finished first, and among those too the priority
        // decides.
        picker.leave(A);
        join(&mut picker, C, Bitfield::all(16));
        assert_eq!(picker.next(C, 1, NOW)[0].index / 4, 2);
    }
}

#[test]
fn begun_pieces_go_by_priority_too() {
    use Priority::{High, Low};
    let piece = u64::from(3 * BLOCK_SIZE);
    let info = info(piece, &[piece, piece]);
    let mut picker = picker(&info);
    picker.set_files(&[Low, High]).expect("files");
    join(&mut picker, A, some(2, [0]));
    join(&mut picker, B, some(2, [1]));
    join(&mut picker, C, Bitfield::all(2));
    picker.next(A, 1, NOW);
    picker.next(B, 1, NOW);
    assert_eq!(indexes(&picker.next(C, 4, NOW)), [1, 1, 0, 0]);
}

#[test]
fn sequential_mode_goes_in_order_after_the_ends_of_the_files() {
    let block = u64::from(BLOCK_SIZE);
    // Pieces 0 to 9 and 10 to 19.
    let info = info(block, &[10 * block, 10 * block]);
    let mut picker = picker(&info);
    picker.set_sequential(true);
    // Rarity does not matter.
    join(&mut picker, A, Bitfield::all(20));
    join(&mut picker, B, some(20, 0..5));
    // Nor does a suggestion.
    picker.suggested(A, 7);
    let asked = indexes(&picker.next(A, 8, NOW));
    assert_eq!(asked, [0, 9, 10, 19, 1, 2, 3, 4]);

    // Without the first file its ends are of no interest.
    picker.leave(A);
    picker
        .set_files(&[Priority::Skip, Priority::Normal])
        .expect("files");
    join(&mut picker, C, Bitfield::all(20));
    assert_eq!(indexes(&picker.next(C, 4, NOW)), [10, 19, 11, 12]);

    // And back to rarest first.
    picker.set_sequential(false);
    for index in 0..4 {
        picker.verified(index);
    }
    join(&mut picker, D, some(20, 10..18));
    assert_eq!(indexes(&picker.next(C, 1, NOW)), [18]);
}

#[test]
fn a_choking_peer_is_asked_for_what_it_allows_only() {
    let info = even(20, 1);
    let mut picker = past_the_start(&info);
    picker.join(A, some(20, 0..10));
    assert_eq!(picker.next(A, 10, NOW), []);
    // It allows two pieces, of which it has one.
    picker.allowed_fast(A, 4);
    picker.allowed_fast(A, 14);
    assert!(picker.is_interesting(A));
    let allowed = picker.next(A, 10, NOW);
    assert_eq!(indexes(&allowed), [4]);
    // It may still say no.
    picker.rejected(A, allowed[0], NOW);
    assert_eq!(picker.next(A, 10, NOW), []);
    picker.unchoked(A);
    assert_eq!(picker.next(A, 100, NOW).len(), 10);
}

#[test]
fn a_choke_frees_what_the_peer_has_dropped() {
    let info = even(8, 2);
    let mut picker = past_the_start(&info);
    join(&mut picker, A, Bitfield::all(8));
    join(&mut picker, B, Bitfield::all(8));
    let asked = picker.next(A, 4, NOW);
    picker.choked(A, &asked);
    assert_eq!(picker.requested(A).len(), 0);
    let again: BTreeSet<Block> = picker.next(B, 8, NOW).into_iter().collect();
    assert!(asked.iter().all(|block| again.contains(block)));
}

#[test]
fn a_suggestion_decides_between_equals_only() {
    let info = even(50, 1);
    for suggested in [3, 17, 42] {
        let mut picker = past_the_start(&info);
        join(&mut picker, A, Bitfield::all(50));
        join(&mut picker, B, some(50, [8]));
        // We have 49, and 8 is more common than the others.
        for index in [49, 8, suggested] {
            picker.suggested(A, index);
        }
        let asked = indexes(&picker.next(A, 2, NOW));
        assert_eq!(asked[0], suggested);
        assert_ne!(asked[1], 8);
    }
}

#[test]
fn the_pipeline_follows_the_speed() {
    let info = even(1000, 1);
    let mut picker = picker(&info);
    assert_eq!(picker.wanted_requests(A, NOW), 0);
    join(&mut picker, A, Bitfield::all(1000));
    assert_eq!(picker.wanted_requests(A, NOW), 4);

    // 20 blocks in every second for ten seconds.
    let mut now = NOW;
    for _ in 0..200 {
        now += Duration::from_millis(50);
        let block = picker.next(A, 1, now)[0];
        picker.received(A, block, now);
    }
    let wanted = picker.wanted_requests(A, now);
    assert!((38..=42).contains(&wanted), "{wanted}");

    // Never more than the peer takes, nor less than four if it takes those.
    for (limit, wanted) in [(10, 10), (3, 3), (0, 1)] {
        picker.set_queue_limit(A, limit);
        assert_eq!(picker.wanted_requests(A, now), wanted);
    }
    picker.set_queue_limit(A, 100_000);
    for _ in 0..700 {
        let block = picker.next(A, 1, now)[0];
        picker.received(A, block, now);
    }
    assert_eq!(picker.wanted_requests(A, now), 250);
    assert_eq!(picker.wanted_requests(A, now + s(60)), 4);
}

#[test]
fn a_block_that_did_not_come_is_asked_elsewhere() {
    let info = even(8, 1);
    let mut picker = past_the_start(&info);
    join(&mut picker, A, some(8, [2]));
    let block = picker.next(A, 1, NOW)[0];
    assert!(picker.timed_out(A, block, NOW));
    assert!(!picker.timed_out(A, block, NOW));
    // Not from the same peer at once,
    assert_eq!(picker.next(A, 1, NOW + s(29)), []);
    join(&mut picker, B, some(8, [2]));
    assert_eq!(picker.next(B, 1, NOW), [block]);
    picker.leave(B);
    // but later, if nobody else has it.
    assert_eq!(picker.next(A, 1, NOW + s(30)), [block]);
    // A peer that refuses is treated alike.
    picker.rejected(A, block, NOW + s(30));
    assert_eq!(picker.next(A, 1, NOW + s(59)), []);
    assert_eq!(picker.next(A, 1, NOW + s(60)), [block]);
}

#[test]
fn a_late_block_is_taken_if_it_is_of_use() {
    let info = even(8, 1);
    let mut picker = past_the_start(&info);
    join(&mut picker, A, some(8, [2]));
    let block = picker.next(A, 1, NOW)[0];
    picker.timed_out(A, block, NOW);
    let new = Received::New {
        complete: true,
        cancel: vec![],
    };
    assert_eq!(picker.received(A, block, NOW), new);
    assert_eq!(picker.received(A, block, NOW), Received::Unwanted);
    picker.verified(2);
    assert_eq!(picker.received(A, block, NOW), Received::Unwanted);
    // Blocks the torrent does not have.
    for (index, begin, length) in [(0, 1, BLOCK_SIZE), (0, 0, 5), (0, BLOCK_SIZE, 1), (8, 0, 1)] {
        let wrong = Block {
            index,
            begin,
            length,
        };
        assert_eq!(picker.received(A, wrong, NOW), Received::Unwanted);
    }
}

#[test]
fn the_last_block_is_asked_from_a_second_peer_and_the_first_is_cancelled() {
    let info = even(8, 2);
    let mut picker = past_the_start(&info);
    let (slow, fast) = (A, B);
    join(&mut picker, slow, Bitfield::all(8));
    join(&mut picker, fast, Bitfield::all(8));
    let last = picker.next(slow, 1, NOW)[0];
    let others = picker.next(fast, 7, NOW);
    assert_eq!(others.len(), 7);
    assert!(!others.contains(&last));
    for block in others {
        assert!(picker.is_endgame());
        if let Received::New { complete, cancel } = picker.received(fast, block, NOW) {
            assert_eq!(cancel, []);
            if complete {
                picker.verified(block.index);
            }
        }
    }
    // The slow one holds the last block. The other is asked too, but nobody
    // twice.
    assert_eq!(picker.next(fast, 5, NOW), [last]);
    assert_eq!(picker.next(fast, 5, NOW), []);
    assert_eq!(picker.next(slow, 5, NOW), []);
    let expected = Received::New {
        complete: true,
        cancel: vec![slow],
    };
    assert_eq!(picker.received(fast, last, NOW), expected);
    assert_eq!(picker.requested(slow).len(), 0);
    // It crossed our cancel.
    assert_eq!(picker.received(slow, last, NOW), Received::Unwanted);
    picker.verified(last.index);
    assert!(picker.is_complete() && !picker.is_endgame());
}

#[test]
fn a_block_is_asked_from_three_peers_at_most() {
    let info = even(5, 1);
    let mut picker = past_the_start(&info);
    let peers: Vec<PeerKey> = (1..=5).map(PeerKey).collect();
    for peer in &peers {
        join(&mut picker, *peer, Bitfield::all(5));
    }
    let asked: Vec<usize> = peers
        .iter()
        .map(|p| picker.next(*p, 9, NOW).len())
        .collect();
    assert_eq!(asked, [1, 1, 1, 0, 0]);
    // When one of the three leaves there is room for another.
    picker.leave(peers[0]);
    assert_eq!(picker.next(peers[4], 9, NOW).len(), 1);
    // And no endgame begins while a block is free.
    picker.leave(peers[1]);
    picker.leave(peers[2]);
    picker.leave(peers[4]);
    assert!(!picker.is_endgame());
}

#[test]
fn what_a_peer_leaves_behind_is_asked_from_the_next() {
    let info = even(6, 3);
    let mut picker = past_the_start(&info);
    join(&mut picker, A, Bitfield::all(6));
    let asked = picker.next(A, 6, NOW);
    deliver(&mut picker, A, &asked[..2]);
    picker.leave(A);
    assert_eq!(picker.holders(0), 0);
    join(&mut picker, B, Bitfield::all(6));
    // The two that came are here for good.
    let rest = picker.next(B, 9, NOW);
    assert_eq!(rest, asked[2..]);
}
