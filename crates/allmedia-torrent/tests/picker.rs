//! The rules of the piece picker, one by one, and then all of them against
//! random events.
//!
//! No test reads a clock: every time is written down.

mod common;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Duration;

use allmedia_torrent::Info;
use allmedia_torrent::bencode::Item;
use allmedia_torrent::peer::{BLOCK_SIZE, Bitfield, Block};
use allmedia_torrent::picker::{Failed, PeerKey, Picker, PickerError, Priority, Received};
use common::Random;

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

/// A picker with one piece of one block to go, and peers that have sent one
/// each.
fn before_the_last_block(peers: &[PeerKey]) -> Picker {
    let count = peers.len() as u32 + 5;
    let mut picker = past_the_start(&even(count, 1));
    for peer in peers {
        join(&mut picker, *peer, Bitfield::all(count));
        let block = picker.next(*peer, 1, NOW);
        deliver(&mut picker, *peer, &block);
        picker.verified(block[0].index);
    }
    picker
}

#[test]
fn a_block_is_asked_from_three_peers_at_most() {
    let peers: Vec<PeerKey> = (1..=5).map(PeerKey).collect();
    let mut picker = before_the_last_block(&peers);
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
fn the_third_place_for_a_block_is_for_a_peer_that_answers() {
    let mut picker = before_the_last_block(&[A, B]);
    let silent = [10, 11, 12].map(PeerKey);
    for peer in silent {
        join(&mut picker, peer, Bitfield::all(7));
    }
    let asked = silent.map(|peer| picker.next(peer, 9, NOW).len());
    assert_eq!(asked, [1, 1, 0]);
    let block = picker.next(A, 9, NOW)[0];
    assert_eq!(picker.next(B, 9, NOW), []);
    // A let us wait for too long, so it is like those that never sent any.
    assert!(picker.timed_out(A, block, NOW));
    assert_eq!(picker.next(A, 9, NOW + s(30)), []);
    assert_eq!(picker.next(B, 9, NOW + s(30)), [block]);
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

#[test]
fn a_piece_from_one_peer_that_fails_names_it() {
    let info = even(8, 2);
    let mut picker = past_the_start(&info);
    join(&mut picker, A, Bitfield::all(8));
    let blocks = picker.next(A, 4, NOW);
    deliver(&mut picker, A, &blocks[..2]);
    let failed = picker.failed(blocks[0].index);
    assert_eq!((failed.bad, failed.suspects), (Some(A), vec![]));
    // Nothing is asked of it or taken from it any more, and its requests are
    // free.
    assert_eq!(picker.next(A, 9, NOW), []);
    assert_eq!(picker.received(A, blocks[2], NOW), Received::Unwanted);
    assert!(!picker.is_interesting(A));
    join(&mut picker, B, Bitfield::all(8));
    assert_eq!(picker.next(B, 9, NOW).len(), 8);
    // A piece that is not complete cannot fail.
    assert_eq!(picker.failed(blocks[0].index), Failed::default());
}

/// Pieces 0 to `free` are open; A and B have sent half of piece `index` each,
/// and it is wrong.
fn failed_by_two(free: u32) -> (Picker, u32) {
    let info = even(free + 4, 2);
    let mut picker = past_the_start(&info);
    join(&mut picker, A, Bitfield::all(free + 4));
    join(&mut picker, B, Bitfield::all(free + 4));
    let first = picker.next(A, 1, NOW);
    let second = picker.next(B, 1, NOW);
    assert_eq!(first[0].index, second[0].index);
    deliver(&mut picker, A, &first);
    deliver(&mut picker, B, &second);
    let failed = picker.failed(first[0].index);
    assert_eq!((failed.bad, failed.suspects), (None, vec![A, B]));
    (picker, first[0].index)
}

#[test]
fn a_piece_that_several_spoiled_comes_from_one_peer_next() {
    let (mut picker, index) = failed_by_two(1);
    join(&mut picker, C, Bitfield::all(5));
    let half = picker.next(C, 1, NOW);
    assert_eq!(indexes(&half), [index]);
    // The other half is only for C, even in what would be the endgame.
    assert_eq!(picker.next(A, 9, NOW), []);
    assert_eq!(picker.next(B, 9, NOW), []);
    join(&mut picker, D, Bitfield::all(5));
    assert_eq!(picker.next(D, 9, NOW), []);
    let rest = picker.next(C, 9, NOW);
    assert_eq!(rest.len(), 1);
    assert_eq!(picker.next(D, 9, NOW), []);
    deliver(&mut picker, C, &[half[0], rest[0]]);
    assert_eq!(picker.failed(index).bad, Some(C));
}

#[test]
fn a_reserved_piece_does_not_keep_the_endgame_from_the_others() {
    let (mut picker, spoiled) = failed_by_two(2);
    // The spoiled piece is only for A, and half of it is free.
    let other = 1 - spoiled;
    join(&mut picker, C, some(6, [other]));
    let held = picker.next(C, 9, NOW);
    assert_eq!(indexes(&held), [other, other]);
    assert!(!picker.is_endgame());
    assert_eq!(indexes(&picker.next(A, 1, NOW)), [spoiled]);
    // D cannot help with that, but with what C has not sent yet.
    join(&mut picker, D, Bitfield::all(6));
    assert!(picker.is_endgame());
    assert_eq!(picker.next(D, 9, NOW), held);
}

#[test]
fn those_who_spoiled_a_piece_get_whole_pieces_until_they_send_a_good_one() {
    let (mut picker, _) = failed_by_two(5);
    let a = picker.next(A, 1, NOW);
    // Before, B would have been asked for the other half of that piece.
    let b = picker.next(B, 2, NOW);
    assert_ne!(a[0].index, b[0].index);
    assert_eq!(b[0].index, b[1].index);
    deliver(&mut picker, B, &b);
    picker.verified(b[0].index);
    // B is through with it. A is not, so what B begins is not for A.
    let shared = picker.next(B, 1, NOW);
    let a = picker.next(A, 3, NOW);
    assert!(a.iter().all(|block| block.index != shared[0].index));
}

#[test]
fn a_named_peer_clears_those_it_was_suspected_with() {
    let (mut picker, spoiled) = failed_by_two(5);
    let whole = picker.next(A, 2, NOW);
    assert_eq!(indexes(&whole), [spoiled, spoiled]);
    let kept = picker.next(B, 1, NOW)[0];
    deliver(&mut picker, A, &whole);
    assert_eq!(picker.failed(whole[0].index).bad, Some(A));

    // The spoiled piece is one like any other, and what B has begun is no
    // longer only for B: C is asked for the other half of both.
    join(&mut picker, D, some(9, [spoiled]));
    assert_eq!(indexes(&picker.next(D, 1, NOW)), [spoiled]);
    join(&mut picker, C, Bitfield::all(9));
    assert_eq!(indexes(&picker.next(C, 2, NOW)), [kept.index, spoiled]);
    // And B may add to what others have begun.
    let begun = picker.next(C, 1, NOW)[0].index;
    assert_eq!(indexes(&picker.next(B, 1, NOW)), [begun]);
}

#[test]
fn a_named_peer_does_not_clear_others_of_what_it_had_no_part_in() {
    let info = even(10, 2);
    let mut picker = past_the_start(&info);
    for peer in [A, B, C] {
        join(&mut picker, peer, Bitfield::all(10));
    }
    // One piece from A and B, and one from B and C.
    let blocks = [
        (A, picker.next(A, 1, NOW)),
        (B, picker.next(B, 2, NOW)),
        (C, picker.next(C, 1, NOW)),
    ];
    for (peer, blocks) in &blocks {
        deliver(&mut picker, *peer, blocks);
    }
    assert_eq!(picker.failed(blocks[0].1[0].index).suspects, [A, B]);
    assert_eq!(picker.failed(blocks[2].1[0].index).suspects, [B, C]);
    let whole = picker.next(A, 2, NOW);
    deliver(&mut picker, A, &whole);
    assert_eq!(picker.failed(whole[0].index).bad, Some(A));

    // B and C still work alone, and one good piece is enough for B now.
    let b = picker.next(B, 2, NOW);
    let c = picker.next(C, 1, NOW);
    assert_ne!(b[0].index, c[0].index);
    deliver(&mut picker, B, &b);
    picker.verified(b[0].index);
    let begun = picker.next(B, 1, NOW)[0].index;
    join(&mut picker, D, Bitfield::all(10));
    assert_eq!(indexes(&picker.next(D, 1, NOW)), [begun]);
}

#[test]
fn a_reserved_piece_goes_to_another_peer_if_its_own_cannot_go_on() {
    type Trouble = fn(&mut Picker, Block);
    let troubles: [Trouble; 4] = [
        |picker, _| picker.leave(C),
        |picker, open| picker.choked(C, &[open]),
        |picker, open| assert!(picker.timed_out(C, open, NOW)),
        |picker, open| picker.rejected(C, open, NOW),
    ];
    for (number, trouble) in troubles.into_iter().enumerate() {
        let (mut picker, index) = failed_by_two(1);
        join(&mut picker, C, Bitfield::all(5));
        let blocks = picker.next(C, 2, NOW);
        deliver(&mut picker, C, &blocks[..1]);
        join(&mut picker, D, Bitfield::all(5));
        assert_eq!(picker.next(D, 9, NOW), []);
        trouble(&mut picker, blocks[1]);
        // From the start, so that it is from one peer again.
        assert_eq!(picker.next(D, 9, NOW), blocks, "trouble {number}");
        assert_eq!(picker.received(C, blocks[1], NOW), Received::Unwanted);
        deliver(&mut picker, D, &blocks);
        assert_eq!(picker.failed(index).bad, Some(D));
    }
}

#[test]
fn a_reserved_piece_goes_to_an_idle_peer_if_its_own_is_slow() {
    let (mut picker, index) = failed_by_two(1);
    join(&mut picker, C, Bitfield::all(5));
    join(&mut picker, D, Bitfield::all(5));
    let blocks = picker.next(C, 2, NOW);
    deliver(&mut picker, C, &blocks[..1]);
    // C has ten seconds, and as many again if that is enough for the rest.
    assert_eq!(picker.next(D, 9, NOW + s(9)), []);
    assert_eq!(picker.to_cancel(), []);
    assert_eq!(picker.next(D, 9, NOW + s(10)), blocks);
    // What was still open at C is closed.
    assert_eq!(picker.to_cancel(), [(C, blocks[1])]);
    assert_eq!(picker.to_cancel(), []);
    assert_eq!(picker.requested(C).len(), 0);
    assert_eq!(
        picker.received(C, blocks[1], NOW + s(10)),
        Received::Unwanted
    );
    deliver(&mut picker, D, &blocks);
    assert_eq!(picker.failed(index).bad, Some(D));
}

#[test]
fn a_reserved_piece_that_is_almost_here_stays_with_its_own_peer() {
    let info = even(5, 4);
    let mut picker = past_the_start(&info);
    join(&mut picker, A, Bitfield::all(5));
    join(&mut picker, B, Bitfield::all(5));
    for peer in [A, B] {
        let blocks = picker.next(peer, 2, NOW);
        deliver(&mut picker, peer, &blocks);
    }
    picker.failed(0);
    join(&mut picker, C, Bitfield::all(5));
    join(&mut picker, D, Bitfield::all(5));
    let blocks = picker.next(C, 4, NOW);
    deliver(&mut picker, C, &blocks[..3]);
    // Three blocks in 12 seconds, so the last one takes four more.
    assert_eq!(picker.next(D, 9, NOW + s(12)), []);
    // It takes longer than that.
    assert_eq!(picker.next(D, 9, NOW + s(30)), blocks);
}

#[test]
fn a_peer_on_probation_starts_over_what_others_are_slow_with() {
    let (mut picker, spoiled) = failed_by_two(2);
    let other = 1 - spoiled;
    join(&mut picker, C, some(6, [other]));
    let held = picker.next(C, 2, NOW);
    let own = picker.next(A, 2, NOW);
    deliver(&mut picker, A, &own);
    // B may not add to the piece of C, but do it all by itself.
    assert_eq!(picker.next(B, 9, NOW + s(9)), []);
    assert_eq!(picker.next(B, 9, NOW + s(10)), held);
    assert_eq!(picker.to_cancel(), [(C, held[0]), (C, held[1])]);
    deliver(&mut picker, B, &held);
    assert_eq!(picker.failed(other).bad, Some(B));
}

#[test]
fn requests_closed_at_a_peer_that_has_left_need_no_cancel() {
    let (mut picker, _) = failed_by_two(1);
    join(&mut picker, C, Bitfield::all(5));
    join(&mut picker, D, Bitfield::all(5));
    let blocks = picker.next(C, 2, NOW);
    assert_eq!(picker.next(D, 9, NOW + s(10)), blocks);
    picker.leave(C);
    assert_eq!(picker.to_cancel(), []);
}

#[test]
fn a_piece_that_was_started_over_often_is_left_alone_for_longer() {
    let info = even(5, 4);
    let mut picker = past_the_start(&info);
    let known = [A, B, C, D];
    for peer in known {
        join(&mut picker, peer, Bitfield::all(5));
        let block = picker.next(peer, 1, NOW);
        deliver(&mut picker, peer, &block);
    }
    assert_eq!(picker.failed(0).suspects, known);
    let unknown = [10, 11, 12].map(PeerKey);
    for peer in unknown {
        join(&mut picker, peer, Bitfield::all(5));
    }
    let blocks = picker.next(unknown[0], 4, NOW);
    assert_eq!(blocks.len(), 4);

    // Nobody sends anything. One whose speed nobody knows gets one try.
    assert_eq!(picker.next(unknown[1], 4, NOW + s(9)), []);
    assert_eq!(picker.next(unknown[1], 4, NOW + s(10)), blocks);
    assert_eq!(picker.to_cancel().len(), 4);
    assert_eq!(picker.next(unknown[2], 4, NOW + s(30)), []);
    // Then the others follow, after 10, 10, 20 and 40 seconds.
    let mut since = NOW + s(10);
    for (peer, patience) in known.into_iter().zip([10, 10, 20, 40]) {
        assert_eq!(picker.next(peer, 4, since + s(patience - 1)), []);
        since += s(patience);
        assert_eq!(picker.next(peer, 4, since), blocks, "{peer}");
        assert_eq!(picker.to_cancel().len(), 4);
        // Whoever has lost it does not get it back.
        assert_eq!(picker.next(unknown[0], 4, since + s(1000)), []);
    }
    // However often that was, the piece comes from one peer.
    for block in &blocks {
        assert_ne!(picker.received(D, *block, since), Received::Unwanted);
    }
    assert_eq!(picker.failed(0).bad, Some(D));
}

#[test]
fn a_steady_peer_keeps_a_piece_however_many_others_come() {
    let info = even(5, 256);
    let mut picker = past_the_start(&info);
    join(&mut picker, A, Bitfield::all(5));
    join(&mut picker, B, Bitfield::all(5));
    for peer in [A, B] {
        let half = picker.next(peer, 128, NOW);
        deliver(&mut picker, peer, &half);
    }
    picker.failed(0);
    picker.leave(A);
    picker.leave(B);
    join(&mut picker, C, Bitfield::all(5));
    let blocks = picker.next(C, 256, NOW);
    // Two blocks a second, and every five seconds somebody new.
    for (second, pair) in (1..).zip(blocks.chunks(2)) {
        let now = NOW + s(second);
        for block in pair {
            assert_ne!(picker.received(C, *block, now), Received::Unwanted);
        }
        if second % 5 == 0 {
            let new = PeerKey(100 + second);
            join(&mut picker, new, Bitfield::all(5));
            assert_eq!(picker.next(new, 4, now), []);
        }
    }
    assert_eq!(picker.failed(0).bad, Some(C));
}

#[test]
fn a_peer_on_probation_starts_over_what_silent_peers_keep_among_them() {
    let info = even(6, 40);
    let mut picker = past_the_start(&info);
    join(&mut picker, A, some(6, [0]));
    join(&mut picker, B, some(6, [0]));
    for peer in [A, B] {
        let half = picker.next(peer, 20, NOW);
        deliver(&mut picker, peer, &half);
    }
    picker.failed(0);
    picker.verified(0);
    // C sends all of piece 1 but the last block.
    join(&mut picker, C, some(6, [1]));
    let blocks = picker.next(C, 40, NOW);
    deliver(&mut picker, C, &blocks[..39]);
    picker.have(A, 1);
    // By what has come so far, the last one should be here any moment.
    assert_eq!(picker.next(A, 40, NOW + s(59)), []);
    assert_eq!(picker.next(A, 40, NOW + s(60)), blocks);
    assert_eq!(picker.to_cancel(), [(C, blocks[39])]);
}

#[test]
fn a_piece_is_not_taken_by_a_peer_that_is_hardly_faster() {
    let info = even(6, 40);
    for (blocks_per_second, takes) in [(2, false), (3, false), (6, true)] {
        let mut picker = past_the_start(&info);
        join(&mut picker, A, some(6, [0]));
        join(&mut picker, B, some(6, [0]));
        join(&mut picker, C, Bitfield::all(6));
        for peer in [A, B] {
            let half = picker.next(peer, 20, NOW);
            deliver(&mut picker, peer, &half);
        }
        picker.failed(0);
        // C shows on piece 1 what it can do.
        let shown = picker.next(C, 1, NOW)[0].index;
        let mut now = NOW;
        let mut open = vec![picker.requested(C).collect::<Vec<_>>()[0]];
        open.extend(picker.next(C, 39, now));
        for second in open.chunks(blocks_per_second) {
            for block in second {
                picker.received(C, *block, now);
            }
            now += s(1);
        }
        picker.verified(shown);
        // The other piece is with D, which sends two blocks a second.
        join(&mut picker, D, Bitfield::all(6));
        let held = picker.next(D, 40, now);
        for block in &held[..20] {
            picker.received(D, *block, now + s(10));
        }
        assert_eq!(picker.next(C, 40, now + s(9)).len(), 0);
        let taken = picker.next(C, 40, now + s(10));
        assert_eq!(!taken.is_empty(), takes, "{blocks_per_second}");
    }
}

#[test]
fn a_piece_that_went_from_hand_to_hand_is_open_to_all_again() {
    let (mut picker, index) = failed_by_two(1);
    for number in 0..3 {
        let peer = PeerKey(10 + number);
        join(&mut picker, peer, Bitfield::all(5));
        let blocks = picker.next(peer, 2, NOW);
        assert_eq!(blocks.len(), 2);
        deliver(&mut picker, peer, &blocks[..1]);
        picker.leave(peer);
    }
    // A and B may share it, though they are on probation.
    let a = picker.next(A, 1, NOW);
    let b = picker.next(B, 1, NOW);
    assert_eq!((indexes(&a), indexes(&b)), (vec![index], vec![index]));
    deliver(&mut picker, A, &a);
    deliver(&mut picker, B, &b);
    assert_eq!(picker.failed(index).suspects, [A, B]);
}

/// Asks a source for `most` bytes in one go. The pieces have two blocks.
fn run(picker: &mut Picker, source: PeerKey, most: u32) -> Vec<Block> {
    let run = picker.next_run(source, u64::from(most), NOW);
    for two in run.windows(2) {
        let ends = two[0].begin + two[0].length == 2 * BLOCK_SIZE;
        let next = if ends {
            (two[0].index + 1, 0)
        } else {
            (two[0].index, two[0].begin + BLOCK_SIZE)
        };
        assert_eq!((two[1].index, two[1].begin), next, "a gap");
    }
    run
}

#[test]
fn a_source_gets_whole_pieces_in_a_row_that_nobody_has_begun() {
    let info = even(12, 2);
    let mut picker = past_the_start(&info);
    picker.set_sequential(true);
    join(&mut picker, A, Bitfield::all(12));
    // The first and the last piece of a file come first, and the last is here.
    assert_eq!(indexes(&picker.next(A, 1, NOW)), [0]);
    picker.join_source(B);
    let run = run(&mut picker, B, 7 * BLOCK_SIZE);
    assert_eq!(indexes(&run), [1, 1, 2, 2, 3, 3]);
    // The peer goes on beside it, and what it began is not for the source.
    let peer = picker.next(A, 3, NOW);
    assert_eq!(indexes(&peer), [0, 4, 4]);
    assert_eq!(picker.requested(B).collect::<Vec<_>>(), run);
}

#[test]
fn a_run_goes_back_as_well_if_the_rarest_piece_is_the_last_one_free() {
    let info = even(12, 2);
    let mut picker = past_the_start(&info);
    join(&mut picker, A, some(12, 0..7));
    picker.join_source(B);
    // Nobody else has piece 7.
    let run = run(&mut picker, B, 6 * BLOCK_SIZE);
    assert_eq!(indexes(&run), [5, 5, 6, 6, 7, 7]);
}

#[test]
fn a_run_ends_where_pieces_are_wanted_less() {
    let piece = u64::from(2 * BLOCK_SIZE);
    let info = info(piece, &[3 * piece, 2 * piece, 3 * piece]);
    let mut picker = picker(&info);
    let files = [Priority::Normal, Priority::High, Priority::Skip];
    picker.set_files(&files).expect("files");
    picker.join_source(A);
    let all = u32::MAX;
    assert_eq!(indexes(&run(&mut picker, A, all)), [3, 3, 4, 4]);
    assert_eq!(indexes(&run(&mut picker, A, all)), [0, 0, 1, 1, 2, 2]);
    assert_eq!(run(&mut picker, A, all), []);
}

#[test]
fn a_source_gets_one_piece_at_least_and_finishes_it_after_a_rest() {
    let info = even(8, 2);
    let mut picker = past_the_start(&info);
    picker.join_source(A);
    let whole = run(&mut picker, A, 1);
    assert_eq!(whole.len(), 2);
    deliver(&mut picker, A, &whole[..1]);
    picker.choked(A, &whole[1..]);
    assert_eq!(run(&mut picker, A, 1), []);
    picker.unchoked(A);
    assert_eq!(run(&mut picker, A, 1), whole[1..]);
}

#[test]
fn what_a_source_leaves_behind_is_started_over_by_a_peer() {
    let info = even(5, 2);
    let mut picker = past_the_start(&info);
    picker.join_source(A);
    let whole = run(&mut picker, A, 1);
    deliver(&mut picker, A, &whole[..1]);
    join(&mut picker, B, Bitfield::all(5));
    assert_eq!(picker.next(B, 9, NOW), []);
    // It rests.
    picker.choked(A, &whole[1..]);
    assert_eq!(picker.next(B, 9, NOW), whole);
    picker.unchoked(A);
    // All of it is asked for already, so this is the endgame.
    assert!(picker.is_endgame());
    assert_eq!(run(&mut picker, A, u32::MAX), whole);
}

#[test]
fn a_peer_with_nothing_to_do_gets_what_a_source_gives_back() {
    let info = even(5, 2);
    for is_slow in [false, true] {
        let mut picker = past_the_start(&info);
        picker.join_source(A);
        let whole = run(&mut picker, A, 1);
        deliver(&mut picker, A, &whole[..1]);
        for peer in [B, C] {
            join(&mut picker, peer, Bitfield::all(5));
        }
        // Nobody has looked yet whether there is something for them.
        assert!(!picker.keeps_from_peer(A));
        assert_eq!(picker.next(B, 9, NOW), []);
        assert!(picker.keeps_from_peer(A));
        // One that chokes us is no help, nor one without the piece.
        picker.choked(B, &[]);
        assert!(!picker.keeps_from_peer(A));
        picker.set_pieces(C, some(5, 1..5));
        assert_eq!(picker.next(C, 9, NOW), []);
        assert!(!picker.keeps_from_peer(A));
        picker.unchoked(B);
        assert!(picker.keeps_from_peer(A));

        if is_slow {
            picker.too_slow(A, NOW);
        } else {
            picker.give_back(A);
        }
        assert_eq!(picker.requested(A).len(), 0);
        assert_eq!(picker.next(B, 9, NOW), whole);
        assert!(!picker.keeps_from_peer(A));
        // It is still there, and can have a part in the endgame.
        assert_eq!(run(&mut picker, A, u32::MAX), whole);
        // B is busy now.
        assert!(!picker.keeps_from_peer(A));
    }
}

#[test]
fn a_piece_that_is_being_checked_is_not_given_back() {
    let info = even(5, 2);
    let mut picker = past_the_start(&info);
    picker.join_source(A);
    let whole = run(&mut picker, A, 1);
    deliver(&mut picker, A, &whole);
    join(&mut picker, B, Bitfield::all(5));
    assert_eq!(picker.next(B, 9, NOW), []);
    assert!(!picker.keeps_from_peer(A));
    picker.give_back(A);
    assert_eq!(picker.next(B, 9, NOW), []);
    picker.verified(whole[0].index);
    assert!(picker.is_complete());
}

#[test]
fn a_source_takes_part_in_the_endgame_only() {
    let info = even(6, 2);
    let mut picker = past_the_start(&info);
    join(&mut picker, B, Bitfield::all(6));
    let first = picker.next(B, 1, NOW);
    picker.join_source(A);
    let other = run(&mut picker, A, u32::MAX);
    assert_eq!(other.len(), 2);
    assert_ne!(first[0].index, other[0].index);
    // Half of a piece is free, but a peer has begun it and goes on.
    assert_eq!(run(&mut picker, A, u32::MAX), []);
    let rest = picker.next(B, 9, NOW);
    assert_eq!(rest.len(), 1);
    let again = run(&mut picker, A, u32::MAX);
    assert_eq!(again, [first[0], rest[0]]);
    // The peer hears that one of them is here.
    let received = picker.received(A, again[0], NOW);
    let cancel = vec![B];
    let complete = false;
    assert_eq!(received, Received::New { complete, cancel });
}

#[test]
fn a_bad_piece_names_the_source_alone() {
    let info = even(8, 2);
    let mut picker = past_the_start(&info);
    picker.join_source(A);
    let blocks = run(&mut picker, A, 4 * BLOCK_SIZE);
    deliver(&mut picker, A, &blocks);
    let failed = picker.failed(blocks[0].index);
    assert_eq!((failed.bad, failed.suspects), (Some(A), vec![]));
    assert_eq!(run(&mut picker, A, 1), []);
    // What else it sent is checked as well.
    picker.verified(blocks[2].index);
    assert_eq!(picker.missing(), 3);
}

/// The same, up to where A and B have shared the piece and it failed again.
fn failed_twice_by_two() -> (Picker, u32) {
    let (mut picker, index) = failed_by_two(1);
    for number in 0..3 {
        let peer = PeerKey(10 + number);
        join(&mut picker, peer, Bitfield::all(5));
        let blocks = picker.next(peer, 1, NOW);
        deliver(&mut picker, peer, &blocks);
        picker.leave(peer);
    }
    for (peer, blocks) in [A, B].map(|peer| (peer, picker.next(peer, 1, NOW))) {
        deliver(&mut picker, peer, &blocks);
    }
    assert_eq!(picker.failed(index).suspects, [A, B]);
    (picker, index)
}

#[test]
fn an_open_piece_that_failed_is_shared_only_by_others() {
    let (mut picker, index) = failed_twice_by_two();
    // A and B do whole pieces only.
    let a = picker.next(A, 1, NOW);
    assert_eq!(indexes(&a), [index]);
    assert_eq!(picker.next(B, 9, NOW), []);
    picker.choked(A, &a);

    // C and D are not under suspicion and send half of it each.
    join(&mut picker, C, Bitfield::all(5));
    join(&mut picker, D, Bitfield::all(5));
    let c = picker.next(C, 1, NOW);
    assert_eq!(indexes(&c), [index]);
    assert_eq!(picker.next(B, 9, NOW), []);
    deliver(&mut picker, C, &c);
    picker.leave(C);
    // What C has sent is not thrown away as soon as nobody is there.
    picker.choked(D, &[]);
    assert_eq!(picker.next(B, 9, NOW + s(9)), []);
    picker.unchoked(D);
    let d = picker.next(D, 9, NOW + s(9));
    assert_eq!(indexes(&d), [index]);
    deliver(&mut picker, D, &d);
    picker.verified(index);
    assert!(picker.is_complete());
}

#[test]
fn an_open_piece_waits_longer_and_longer_for_a_peer_that_chokes() {
    let (mut picker, _) = failed_twice_by_two();
    let blocks = picker.next(A, 1, NOW);
    deliver(&mut picker, A, &blocks);
    picker.choked(A, &[]);
    let mut now = NOW;
    // Whoever has lost it once waits for twice as long as the piece is safe,
    // which doubles from the third time on.
    let turns = [(A, B, 10), (B, A, 20), (A, B, 20), (B, A, 40), (A, B, 80)];
    for (has, wants, patience) in turns {
        picker.unchoked(wants);
        let before = now + s(patience - 1);
        assert_eq!(picker.next(wants, 1, before), [], "{has} for {patience}");
        now += s(patience);
        let block = picker.next(wants, 1, now);
        assert_eq!(block, blocks, "{wants} after {patience}");
        assert_ne!(picker.received(wants, block[0], now), Received::Unwanted);
        picker.choked(wants, &[]);
    }
}

#[test]
fn a_piece_that_came_from_elsewhere_ends_its_requests() {
    let info = even(8, 2);
    let mut picker = past_the_start(&info);
    join(&mut picker, A, some(8, [3]));
    let blocks = picker.next(A, 2, NOW);
    assert_eq!(picker.verified(3), [(A, blocks[0]), (A, blocks[1])]);
    assert_eq!(picker.verified(3), []);
    assert_eq!(picker.requested(A).len(), 0);
    assert!(!picker.is_interesting(A));
}

#[test]
fn unknown_peers_and_pieces_do_nothing() {
    let info = even(8, 1);
    let mut picker = past_the_start(&info);
    let block = Block {
        index: 99,
        begin: 0,
        length: BLOCK_SIZE,
    };
    picker.have(A, 0);
    picker.leave(A);
    picker.unchoked(A);
    picker.choked(A, &[block]);
    picker.set_pieces(A, Bitfield::all(8));
    picker.rejected(A, block, NOW);
    assert_eq!(picker.next(A, 5, NOW), []);
    assert_eq!(picker.received(A, block, NOW), Received::Unwanted);
    join(&mut picker, A, Bitfield::all(8));
    picker.have(A, 99);
    picker.allowed_fast(A, 99);
    picker.suggested(A, 99);
    assert_eq!(picker.verified(99), []);
    assert_eq!(picker.failed(99), Failed::default());
    assert_eq!(picker.holders(99), 0);
    assert_eq!(picker.next(A, 50, NOW).len(), 4);
}

#[test]
fn a_piece_too_long_for_the_protocol_is_refused() {
    let info = info(1 << 33, &[1 << 33]);
    let error = Picker::new(&info, &Bitfield::none(1), 1).expect_err("too long");
    assert!(matches!(error, PickerError::TooLarge { .. }));
    // A short torrent with such a piece length is fine.
    let info = self::info(1 << 33, &[5]);
    assert!(Picker::new(&info, &Bitfield::none(1), 1).is_ok());
}

/// What a swarm with one bad peer went through until that peer was named.
struct Hunt {
    /// Failed pieces, the last one included.
    failures: usize,
    /// Pieces that the bad peer had a part in when the first one failed,
    /// apart from that one.
    involved: usize,
}

/// Peer 0 sends nothing but bad blocks. All send one block after another, in
/// an order the seed decides.
fn hunt(seed: u64, good_peers: u64) -> Hunt {
    let mut random = Random::new(seed);
    let blocks_per_piece = 1 + random.below(8) as u32;
    let info = even(400, blocks_per_piece);
    let mut picker = Picker::new(&info, &Bitfield::none(400), seed).expect("a picker");
    let bad = PeerKey(0);
    for peer in 0..=good_peers {
        join(&mut picker, PeerKey(peer), Bitfield::all(400));
    }
    let pipeline = 1 + random.below(20);
    let mut spoiled = BTreeSet::new();
    let mut hunt = Hunt {
        failures: 0,
        involved: 0,
    };
    loop {
        let peer = PeerKey(random.below(good_peers as usize + 1) as u64);
        let room = pipeline.saturating_sub(picker.requested(peer).len());
        picker.next(peer, room, NOW);
        let open: Vec<Block> = picker.requested(peer).collect();
        let block = *random.pick(&open);
        let received = picker.received(peer, block, NOW);
        let Received::New { complete, .. } = received else {
            panic!("seed {seed}: {received:?}");
        };
        if peer == bad {
            spoiled.insert(block.index);
        }
        if !complete {
            continue;
        }
        if !spoiled.remove(&block.index) {
            picker.verified(block.index);
            assert!(!picker.is_complete(), "seed {seed}: never named");
            continue;
        }
        let failed = picker.failed(block.index);
        hunt.failures += 1;
        if hunt.failures == 1 {
            let mut involved = spoiled.clone();
            involved.extend(picker.requested(bad).map(|block| block.index));
            hunt.involved = involved.len();
        }
        if let Some(named) = failed.bad {
            assert_eq!(named, bad, "seed {seed}");
            return hunt;
        }
    }
}

#[test]
fn a_bad_peer_is_named_within_the_bound() {
    let mut worst = 0;
    for seed in 0..600 {
        let hunt = hunt(seed, 1 + seed % 30);
        assert!(hunt.failures <= 2 + hunt.involved, "seed {seed}");
        worst = worst.max(hunt.failures);
    }
    assert!(worst > 1, "no piece was spoiled by several");
}

/// Somebody in a [`Race`].
#[derive(Debug, Clone, Copy)]
struct Racer {
    /// In KiB a second.
    speed: u64,
    /// Every block it sends is wrong.
    is_bad: bool,
    turns: Turns,
}

/// When a [`Racer`] serves us.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Turns {
    Always,
    /// It chokes us for a time and serves us for a time, each of so many
    /// seconds, the last number not included.
    Choking(u64, u64),
    /// The same, but it leaves and comes back as somebody new.
    Leaving(u64, u64),
}

impl Racer {
    fn good(speed: u64) -> Self {
        Self {
            speed,
            is_bad: false,
            turns: Turns::Always,
        }
    }

    fn bad(speed: u64) -> Self {
        Self {
            is_bad: true,
            ..Self::good(speed)
        }
    }

    fn turns(self, turns: Turns) -> Self {
        Self { turns, ..self }
    }
}

/// What a peer tells us.
#[derive(Clone, Copy)]
enum Told {
    Block(Block),
    Choke,
    Unchoke,
}

/// One connection to a [`Racer`].
struct Link {
    racer: Racer,
    /// When its turn ends.
    until: Option<Duration>,
    is_choking: bool,
    /// The blocks it still has to send, and when it hears of each.
    queue: VecDeque<(Duration, Block)>,
    /// How many bytes it could have sent of the first.
    budget: u64,
    /// What is on its way to us, and when it arrives.
    wire: VecDeque<(Duration, Told)>,
}

/// What a bad peer has done.
#[derive(Debug, Default, Clone)]
struct Harm {
    /// The failed pieces it had a part in.
    failures: usize,
    /// The other pieces it had a part in when the first of them failed.
    involved: usize,
    /// Those of them that have not failed since.
    parts: BTreeSet<u32>,
    /// How many others it has completed by itself after that.
    alone: usize,
}

impl Harm {
    /// How many it has completed by itself while the first of these was being
    /// checked.
    fn meanwhile(&self) -> usize {
        self.alone.saturating_sub(1)
    }
}

/// Takes out who sent the blocks of a piece.
fn take_senders(senders: &mut BTreeMap<Block, PeerKey>, index: u32) -> BTreeSet<PeerKey> {
    let of_piece = |block: &&Block| block.index == index;
    let blocks: Vec<Block> = senders.keys().filter(of_piece).copied().collect();
    let taken = blocks.iter().filter_map(|block| senders.remove(block));
    taken.collect()
}

/// Peer 0 spoils what it shares, and sends good blocks where it would be
/// named. Returns how many pieces fail until the torrent is here, and the most
/// that the peer had a part in at one time.
fn hunt_cunning(seed: u64, good_peers: u64) -> (u32, u32) {
    let mut random = Random::new(seed);
    let info = even(400, 2 + random.below(7) as u32);
    let mut picker = Picker::new(&info, &Bitfield::none(400), seed).expect("a picker");
    for peer in 0..=good_peers {
        join(&mut picker, PeerKey(peer), Bitfield::all(400));
    }
    let bad = PeerKey(0);
    let mut senders: BTreeMap<Block, PeerKey> = BTreeMap::new();
    let (mut failures, mut involved) = (0, 0);
    while !picker.is_complete() {
        let peer = PeerKey(random.below(good_peers as usize + 1) as u64);
        let room = 8 - picker.requested(peer).len();
        picker.next(peer, room, NOW);
        let open: Vec<Block> = picker.requested(peer).collect();
        if open.is_empty() {
            continue;
        }
        let block = *random.pick(&open);
        let received = picker.received(peer, block, NOW);
        senders.insert(block, peer);
        if let Received::New { complete: true, .. } = received {
            let from = take_senders(&mut senders, block.index);
            if from.len() > 1 && from.contains(&bad) {
                assert_eq!(picker.failed(block.index).bad, None);
                failures += 1;
            } else {
                picker.verified(block.index);
            }
        }
        let sent = senders.iter().filter(|(_, sender)| **sender == bad);
        let mut parts: BTreeSet<u32> = sent.map(|(block, _)| block.index).collect();
        parts.extend(picker.requested(bad).map(|block| block.index));
        involved = involved.max(parts.len() as u32);
    }
    (failures, involved)
}

#[test]
fn a_peer_that_spoils_only_what_it_shares_has_to_send_more_and_more() {
    let mut worst = 0;
    for seed in 0..300 {
        let (failures, involved) = hunt_cunning(seed, 1 + seed % 30);
        // After `f` failures it sends `f` good pieces before it may share
        // again, and there are 400.
        let rounds = 1 + (2_f64 * 400.0).sqrt() as u32;
        let bound = rounds * (1 + involved) + 1;
        assert!(failures <= bound, "seed {seed}: {failures}, {bound}");
        worst = worst.max(failures);
    }
    println!("at most {worst} failed");
    assert!(worst > 3, "it was never let in again");
}

/// Peers with a speed each, and a torrent that comes in by a fake clock.
struct Race {
    seed: u64,
    picker: Picker,
    links: BTreeMap<PeerKey, Link>,
    next_key: u64,
    /// Those that have left, and when they are back.
    away: Vec<(Duration, Racer)>,
    /// When each request was made.
    asked: BTreeMap<(PeerKey, Block), Duration>,
    /// Who sent each block that is on the disk, of pieces we do not have.
    senders: BTreeMap<Block, PeerKey>,
    /// How long a message is on its way.
    latency: Duration,
    /// How long it takes to check a piece.
    check_takes: Duration,
    /// The pieces that are being checked, and when that is done.
    checking: VecDeque<(Duration, u32)>,
    /// Decides who is asked first and how long turns are. Without it, the
    /// peers are asked in the order in which they came.
    random: Option<Random>,
    now: Duration,
    /// When it should have ended.
    limit: Duration,
    /// All bytes that came, also those that were of no use.
    bytes: u64,
    /// How many pieces failed.
    failures: usize,
    harm: BTreeMap<PeerKey, Harm>,
    named: BTreeSet<PeerKey>,
}

/// Peers that join a [`Race`] one after another for as long as it lasts.
#[derive(Clone, Copy)]
struct Joiners {
    every: Duration,
    /// In KiB a second.
    speed: u64,
}

impl Race {
    const TICK: Duration = Duration::from_millis(100);

    fn new(info: &Info, seed: u64) -> Self {
        let count = info.piece_count() as u32;
        Self {
            seed,
            picker: Picker::new(info, &Bitfield::none(count), seed).expect("a picker"),
            links: BTreeMap::new(),
            next_key: 0,
            away: Vec::new(),
            asked: BTreeMap::new(),
            senders: BTreeMap::new(),
            latency: Duration::ZERO,
            check_takes: Duration::ZERO,
            checking: VecDeque::new(),
            random: None,
            now: Duration::ZERO,
            limit: s(20_000),
            bytes: 0,
            failures: 0,
            harm: BTreeMap::new(),
            named: BTreeSet::new(),
        }
    }

    /// How long until every piece is here. Each peer has all pieces and sends
    /// so many KiB a second. With `bad`, the first one spoils every block and
    /// is sent away once it is named.
    fn run(info: &Info, seed: u64, speeds: &[u64], bad: bool) -> Duration {
        Self::run_with(info, seed, speeds, bad, None).now
    }

    /// The same with others that join later.
    fn run_with(
        info: &Info,
        seed: u64,
        speeds: &[u64],
        bad: bool,
        joiners: Option<Joiners>,
    ) -> Self {
        let mut race = Self::new(info, seed);
        for (number, speed) in speeds.iter().enumerate() {
            race.join(Racer {
                is_bad: bad && number == 0,
                ..Racer::good(*speed)
            });
        }
        race.finish(joiners);
        race
    }

    /// In random order, with some latency.
    fn run_random(info: &Info, seed: u64, racers: &[Racer]) -> Self {
        let mut race = Self::new(info, seed);
        race.run_random_with(racers);
        race
    }

    fn run_random_with(&mut self, racers: &[Racer]) {
        self.latency = Duration::from_millis(100);
        self.random = Some(Random::new(self.seed));
        for racer in racers {
            self.join(*racer);
        }
        self.finish(None);
    }

    /// The most pieces that a bad peer had a part in when it was found out.
    fn most_involved(&self) -> usize {
        let involved = self.harm.values().map(|harm| harm.involved);
        involved.max().unwrap_or(0)
    }

    /// Goes on until every piece is here.
    fn finish(&mut self, joiners: Option<Joiners>) {
        let mut next_joins = joiners.map(|joiners| joiners.every);
        while !self.picker.is_complete() {
            assert!(self.now < self.limit, "stuck: {:?}", self.harm);
            if let Some(joiners) = joiners
                && next_joins.is_some_and(|at| at <= self.now)
            {
                self.join(Racer::good(joiners.speed));
                next_joins = Some(self.now + joiners.every);
            }
            self.take_turns();
            while let Some((done, index)) = self.checking.front().copied()
                && done <= self.now
            {
                self.checking.pop_front();
                self.check(index);
            }
            let mut peers: Vec<PeerKey> = self.links.keys().copied().collect();
            if let Some(random) = &mut self.random {
                for last in (1..peers.len()).rev() {
                    peers.swap(last, random.below(last + 1));
                }
            }
            for peer in peers {
                self.ask(peer);
                self.serve(peer);
                self.hear(peer);
            }
            self.now += Self::TICK;
        }
    }

    /// When a turn that begins now ends.
    fn turn_ends(&mut self, turns: Turns) -> Option<Duration> {
        let (Turns::Choking(from, to) | Turns::Leaving(from, to)) = turns else {
            return None;
        };
        let random = self.random.as_mut().expect("a random race");
        Some(self.now + s(from + random.below((to - from) as usize) as u64))
    }

    fn join(&mut self, racer: Racer) -> PeerKey {
        let peer = PeerKey(self.next_key);
        self.next_key += 1;
        let count = self.picker.pieces().pieces();
        // Half of those that choke begin with that.
        let is_choking = matches!(racer.turns, Turns::Choking(..))
            && self.random.as_mut().is_some_and(|random| random.one_in(2));
        self.picker.join(peer, Bitfield::all(count));
        if !is_choking {
            self.picker.unchoked(peer);
        }
        let link = Link {
            racer,
            until: self.turn_ends(racer.turns),
            is_choking,
            queue: VecDeque::new(),
            budget: 0,
            wire: VecDeque::new(),
        };
        self.links.insert(peer, link);
        peer
    }

    fn leave(&mut self, peer: PeerKey) {
        self.picker.leave(peer);
        self.links.remove(&peer);
        self.asked.retain(|(asked, _), _| *asked != peer);
    }

    /// Peers choke us, serve us, leave and come back.
    fn take_turns(&mut self) {
        let is_over = |link: &Link| link.until.is_some_and(|until| until <= self.now);
        let over = self.links.iter().filter(|(_, link)| is_over(link));
        for (peer, racer) in over
            .map(|(peer, link)| (*peer, link.racer))
            .collect::<Vec<_>>()
        {
            let until = self.turn_ends(racer.turns);
            if let Turns::Leaving(..) = racer.turns {
                self.leave(peer);
                self.away.extend(until.map(|until| (until, racer)));
            } else if let Some(link) = self.links.get_mut(&peer) {
                link.until = until;
                link.is_choking = !link.is_choking;
                link.queue.clear();
                let told = if link.is_choking {
                    Told::Choke
                } else {
                    Told::Unchoke
                };
                link.wire.push_back((self.now + self.latency, told));
            }
        }
        let now = self.now;
        let back: Vec<_> = self.away.extract_if(.., |(at, _)| *at <= now).collect();
        for (_, racer) in back {
            self.join(racer);
        }
    }

    fn cancel(&mut self, peer: PeerKey, block: Block) {
        self.asked.remove(&(peer, block));
        if let Some(link) = self.links.get_mut(&peer) {
            link.queue.retain(|(_, queued)| *queued != block);
        }
    }

    fn ask(&mut self, peer: PeerKey) {
        let first = Block {
            index: 0,
            begin: 0,
            length: 0,
        };
        let open = self.asked.range((peer, first)..);
        let late = open
            .take_while(|((asked, _), _)| *asked == peer)
            .filter(|(_, since)| self.now - **since >= s(60));
        for (peer, block) in late.map(|(request, _)| *request).collect::<Vec<_>>() {
            assert!(self.picker.timed_out(peer, block, self.now));
            self.cancel(peer, block);
        }
        let room = self.picker.wanted_requests(peer, self.now);
        let room = room.saturating_sub(self.picker.requested(peer).len());
        let blocks = self.picker.next(peer, room, self.now);
        let Some(link) = self.links.get_mut(&peer) else {
            return;
        };
        for block in blocks {
            // What it is asked while it chokes us is lost.
            if !link.is_choking {
                link.queue.push_back((self.now + self.latency, block));
            }
            self.asked.insert((peer, block), self.now);
        }
        for (other, block) in self.picker.to_cancel() {
            self.cancel(other, block);
        }
    }

    /// The peer sends what it gets done in this tick.
    fn serve(&mut self, peer: PeerKey) {
        let Some(link) = self.links.get_mut(&peer) else {
            return;
        };
        let speed = link.racer.speed * 1024;
        link.budget += speed * Self::TICK.as_millis() as u64 / 1000;
        while let Some((heard, block)) = link.queue.front().copied()
            && heard <= self.now
            && link.budget >= u64::from(block.length)
        {
            link.budget -= u64::from(block.length);
            link.queue.pop_front();
            let arrives = self.now + self.latency;
            link.wire.push_back((arrives, Told::Block(block)));
        }
        if link.queue.is_empty() {
            link.budget = 0;
        }
    }

    /// What the peer has told us arrives.
    fn hear(&mut self, peer: PeerKey) {
        while let Some(link) = self.links.get_mut(&peer)
            && let Some((arrives, told)) = link.wire.front().copied()
            && arrives <= self.now
        {
            link.wire.pop_front();
            match told {
                Told::Block(block) => self.receive(peer, block),
                Told::Unchoke => self.picker.unchoked(peer),
                Told::Choke => {
                    let dropped: Vec<Block> = self.picker.requested(peer).collect();
                    self.picker.choked(peer, &dropped);
                    self.asked.retain(|(asked, _), _| *asked != peer);
                }
            }
        }
    }

    fn receive(&mut self, peer: PeerKey, block: Block) {
        self.asked.remove(&(peer, block));
        self.bytes += u64::from(block.length);
        let received = self.picker.received(peer, block, self.now);
        let Received::New { complete, cancel } = received else {
            return;
        };
        for other in cancel {
            self.cancel(other, block);
        }
        if self.links[&peer].racer.is_bad {
            self.harm.entry(peer).or_default();
        }
        // A piece that is started over is written once more.
        self.senders.insert(block, peer);
        if !complete {
            return;
        }
        let of_piece = self.senders.iter().filter(|(b, _)| b.index == block.index);
        if of_piece.into_iter().all(|(_, sender)| *sender == peer)
            && let Some(harm) = self.harm.get_mut(&peer)
            && harm.failures > 0
            && !harm.parts.contains(&block.index)
        {
            harm.alone += 1;
        }
        if self.check_takes.is_zero() {
            self.check(block.index);
        } else {
            let done = self.now + self.check_takes;
            self.checking.push_back((done, block.index));
        }
    }

    /// The pieces that the peer has a part in, also those that are being
    /// checked.
    fn involved(&self, peer: PeerKey) -> BTreeSet<u32> {
        let sent = self.senders.iter().filter(|(_, sender)| **sender == peer);
        let sent = sent.map(|(block, _)| block.index);
        sent.chain(self.picker.requested(peer).map(|block| block.index))
            .collect()
    }

    fn check(&mut self, index: u32) {
        let senders = take_senders(&mut self.senders, index);
        let is_bad = |peer: &&PeerKey| self.harm.contains_key(peer);
        let bad: Vec<PeerKey> = senders.iter().filter(is_bad).copied().collect();
        if bad.is_empty() {
            self.picker.verified(index);
            return;
        }
        self.failures += 1;
        for peer in &bad {
            let involved = self.involved(*peer);
            let harm = self.harm.entry(*peer).or_default();
            harm.failures += 1;
            if harm.failures == 1 {
                harm.involved = involved.len();
                harm.parts = involved;
            }
            harm.parts.remove(&index);
        }
        if let Some(named) = self.picker.failed(index).bad {
            assert_eq!(bad, [named], "a good peer is named");
            self.named.insert(named);
            self.leave(named);
        }
    }
}

#[test]
fn slow_peers_do_not_hold_up_the_end_after_a_failure() {
    // KiB per second. The bad peer is the first one, and the slow ones ask
    // before the fast ones, so that they have a part in what fails.
    for (mib, speeds) in [
        (2, vec![100, 10, 5000, 3000, 3000]),
        (4, vec![100, 10, 5000, 3000, 3000]),
        (4, vec![100, 5, 5000, 3000, 3000]),
        (8, vec![100, 5, 5000, 3000, 3000]),
        (16, vec![100, 10, 20, 5000, 3000, 3000]),
        // Here the bad one is never named, because it is too slow to send a
        // whole piece.
        (16, vec![5, 10, 20, 5000, 3000, 3000]),
    ] {
        let info = info(mib << 20, &[400 << 20]);
        let worst = |speeds: &[u64], bad| {
            let runs = (0..4).map(|seed| Race::run(&info, seed, speeds, bad));
            runs.max().unwrap_or_default()
        };
        let good = worst(&speeds[1..], false);
        let mixed = worst(&speeds, true);
        println!("{mib} MiB, {speeds:?}: {good:?} without, {mixed:?} with a bad peer");
        // Up to 1650 seconds more if a slow peer could keep what it has.
        assert!(mixed < good + s(25), "{mib} MiB, {speeds:?}");
    }
}

#[test]
fn slow_peers_do_not_take_pieces_from_each_other_for_ever() {
    // More peers than pieces, so that some are always idle, and a piece of
    // 4 MiB takes the fastest of them over a minute.
    for pieces in 1..=4 {
        let info = info(4 << 20, &[pieces * (4 << 20)]);
        for speeds in [
            [30; 8],
            [60, 10, 20, 30, 40, 50, 60, 20],
            [15, 10, 20, 30, 40, 50, 60, 20],
        ] {
            let runs = |speeds: &[u64], bad| {
                (0..20)
                    .map(|seed| Race::run(&info, seed, speeds, bad))
                    .max()
                    .unwrap_or_default()
            };
            let good = runs(&speeds[1..], false);
            let mixed = runs(&speeds, true);
            println!("{pieces} pieces, {speeds:?}: {good:?} without, {mixed:?} with a bad peer");
            // What the fastest good one needs for two pieces.
            let fastest = speeds[1..].iter().max().copied().unwrap_or(1);
            assert!(mixed < good + s(2 * 4096 / fastest), "{pieces}, {speeds:?}");
        }
    }
}

#[test]
fn a_spoiled_last_piece_is_done_though_new_peers_keep_joining() {
    // How long one of the steady peers needs for the whole piece.
    for (mib, speed, alone) in [
        (2, 100, 21),
        (4, 100, 41),
        (8, 100, 82),
        (16, 100, 164),
        // So slow that somebody unknown is given a try.
        (4, 10, 410),
    ] {
        let info = info(mib << 20, &[mib << 20]);
        let speeds = [5, speed, speed, speed, speed, speed, speed];
        for joiner in [speed, 0, 1] {
            for every in [5, 15, 60, 150] {
                let joiners = Joiners {
                    every: s(every),
                    speed: joiner,
                };
                let race = Race::run_with(&info, 1, &speeds, true, Some(joiners));
                let (time, fetched) = (race.now, race.bytes >> 20);
                println!(
                    "{mib} MiB, {speed} KiB/s, {joiner} every {every} s: {time:?}, {fetched} MiB"
                );
                // Everything once until it fails, and then once more from
                // one peer. What is slow may be started over a few times.
                let tries = if speed > 32 { 2 } else { 4 };
                assert!(time <= s(alone * tries), "{time:?}");
                assert!(fetched <= mib * tries, "{fetched} MiB");
            }
        }
    }
}

#[test]
fn silent_peers_do_not_keep_a_piece_from_those_on_probation() {
    // A peer that never sends anything joins every 30 seconds, and all others
    // had a part in a failed piece.
    for (pieces, mib) in [(10, 16), (40, 4)] {
        let info = info(mib << 20, &[pieces * (mib << 20)]);
        for seed in 0..30 {
            let mut random = Random::new(seed);
            let mut speeds = vec![20];
            speeds.extend((0..8).map(|_| 50 + random.below(151) as u64));
            let joiners = Joiners {
                every: s(30),
                speed: 0,
            };
            let race = Race::run_with(&info, seed, &speeds, true, Some(joiners));
            // One good peer after another could do all of it in this time.
            assert!(race.now < s(600), "seed {seed}: {:?}", race.now);
        }
    }
}

/// Runs `race` for each seed, on all cores.
fn for_seeds<T: Send>(seeds: std::ops::Range<u64>, race: impl Fn(u64) -> T + Sync) -> Vec<T> {
    let next = std::sync::atomic::AtomicU64::new(seeds.start);
    let cores = std::thread::available_parallelism().map_or(1, |cores| cores.get());
    std::thread::scope(|scope| {
        let work = || {
            let mut done = Vec::new();
            loop {
                let seed = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if seed >= seeds.end {
                    return done;
                }
                done.push(race(seed));
            }
        };
        let threads: Vec<_> = (0..cores).map(|_| scope.spawn(work)).collect();
        let results = threads.into_iter().map(|thread| thread.join());
        results.flat_map(|done| done.expect("a race")).collect()
    })
}

/// Good peers with 50 to 200 KiB a second that take turns, beside `bad` ones.
fn crowd(seed: u64, good: usize, turns: Turns, bad: &[Racer]) -> Vec<Racer> {
    let mut random = Random::new(seed ^ 0xc0de);
    let mut speed = || 50 + random.below(151) as u64;
    let good = (0..good).map(|_| Racer::good(speed()).turns(turns));
    bad.iter().copied().chain(good).collect()
}

/// The middle one and the largest.
fn middle_and_most(races: &[Race], number: impl Fn(&Race) -> u64) -> (u64, u64) {
    let mut numbers: Vec<u64> = races.iter().map(number).collect();
    numbers.sort_unstable();
    (numbers[numbers.len() / 2], numbers[numbers.len() - 1])
}

/// The bound of the module's documentation, for each of `bad` peers.
fn check_bound(race: &Race, bad: usize) {
    for harm in race.harm.values() {
        let bound = if bad == 1 {
            3 + harm.involved + harm.meanwhile()
        } else {
            // The count starts anew for each other one that is named.
            let meanwhile = race.harm.values().map(Harm::meanwhile).max();
            (3 + race.most_involved() + meanwhile.unwrap_or(0)) * (1 + race.named.len())
        };
        assert!(harm.failures <= bound, "{harm:?}, {bound}");
        // A check that takes no time leaves none for other pieces.
        assert!(race.check_takes > s(0) || harm.meanwhile() == 0, "{harm:?}");
    }
}

/// Lets eight good peers and `bad` ones race for 160 MiB, and checks what the
/// bad ones can do. [`Race::check`] sees to it that no good one is named.
fn check_harm(seeds: std::ops::Range<u64>, turns: Turns, bad: &[Racer]) {
    const MIB: u64 = 1 << 20;
    let info = info(16 * MIB, &[160 * MIB]);
    let races = for_seeds(seeds, |seed| {
        Race::run_random(&info, seed, &crowd(seed, 8, turns, bad))
    });
    let time = middle_and_most(&races, |race| race.now.as_secs());
    let mib = middle_and_most(&races, |race| race.bytes / MIB);
    let failures = middle_and_most(&races, |race| race.failures as u64);
    let involved = middle_and_most(&races, |race| race.most_involved() as u64);
    println!(
        "{turns:?}, {} bad: {time:?} s, {mib:?} MiB, {failures:?} failed, {involved:?} involved",
        bad.len()
    );
    for race in &races {
        check_bound(race, bad.len());
    }
    // One good peer alone would need up to 6400 seconds.
    assert!(time.1 < 3000, "{time:?} s");
    assert!(mib.1 < 6 * 160, "{mib:?} MiB");
}

/// Longer than any good peer needs for a sixth of a piece, and shorter than
/// all but the fastest need for a whole one.
const SHORT: std::ops::Range<u64> = 20..80;

/// One that chokes us like the others, and one that never does.
fn two_kinds_of_bad() -> [Racer; 2] {
    let choking = Turns::Choking(SHORT.start, SHORT.end);
    [Racer::bad(40).turns(choking), Racer::bad(20)]
}

#[test]
fn a_bad_peer_among_peers_that_choke_does_limited_harm() {
    let [choking, steady] = two_kinds_of_bad();
    for bad in [&[choking][..], &[steady], &[choking, steady]] {
        check_harm(0..60, Turns::Choking(SHORT.start, SHORT.end), bad);
    }
}

#[test]
fn a_bad_peer_among_peers_that_come_and_go_does_limited_harm() {
    // Whoever comes back is somebody new, so nobody sends a whole piece.
    let [choking, steady] = two_kinds_of_bad();
    for bad in [&[choking][..], &[steady], &[choking, steady]] {
        check_harm(0..60, Turns::Leaving(SHORT.start, SHORT.end), bad);
    }
}

#[test]
fn several_bad_peers_do_limited_harm_and_no_good_one_is_named() {
    let [choking, steady] = two_kinds_of_bad();
    for third in [5, 100, 200] {
        let bad = [choking, steady, Racer::bad(third)];
        check_harm(0..20, Turns::Choking(SHORT.start, SHORT.end), &bad);
        check_harm(0..20, Turns::Leaving(SHORT.start, SHORT.end), &bad);
        check_harm(0..20, Turns::Always, &bad);
    }
}

#[test]
fn a_bad_peer_does_more_harm_while_a_piece_is_being_checked() {
    const PIECE: u64 = 256;
    let info = info(PIECE << 10, &[400 * (PIECE << 10)]);
    // How long a check takes, the KiB a second of the bad peer, and how many
    // more pieces than without that time fail in the worst case at least.
    for (millis, speed, more) in [(200, 1000, 0), (200, 4000, 1), (1000, 10_000, 9)] {
        let races = for_seeds(0..60, |seed| {
            let racers = crowd(seed, 4, Turns::Always, &[Racer::bad(speed)]);
            let mut race = Race::new(&info, seed);
            race.check_takes = Duration::from_millis(millis);
            race.run_random_with(&racers);
            race
        });
        // It is seen a tick later that the time is over.
        let sent = speed * (millis + Race::TICK.as_millis() as u64) / 1000;
        let (mut above, mut meanwhile) = (0, 0);
        for race in &races {
            check_bound(race, 1);
            assert_eq!(race.named.len(), 1, "seed {}", race.seed);
            for harm in race.harm.values() {
                above = above.max(harm.failures.saturating_sub(3 + harm.involved));
                meanwhile = meanwhile.max(harm.meanwhile() as u64);
            }
        }
        let failures = middle_and_most(&races, |race| race.failures as u64);
        println!("{millis} ms, {speed} KiB/s: {failures:?} failed, {meanwhile} meanwhile");
        assert!(
            above >= more && meanwhile <= sent.div_ceil(PIECE),
            "{above}, {meanwhile}"
        );
    }
}

#[test]
fn a_bad_peer_that_comes_back_counts_as_another_one() {
    let info = info(1 << 20, &[200 << 20]);
    let away = Turns::Leaving(5, 15);
    let races = for_seeds(0..60, |seed| {
        let racers = crowd(seed, 6, Turns::Always, &[Racer::bad(100).turns(away)]);
        Race::run_random(&info, seed, &racers)
    });
    for race in &races {
        check_bound(race, race.harm.len());
    }
    let came_back = races.iter().filter(|race| race.harm.len() > 1).count();
    assert!(came_back > 50, "{came_back}");
    // One that stays would be named by then.
    let above = races
        .iter()
        .filter(|race| race.failures > 3 + race.most_involved());
    let failures = middle_and_most(&races, |race| race.failures as u64);
    println!(
        "{failures:?} failed, in {} races more than one can spoil",
        above.clone().count()
    );
    assert!(above.count() > 0);
}

#[test]
#[ignore = "takes minutes"]
fn a_bad_peer_does_limited_harm_with_many_seeds() {
    let [choking, steady] = two_kinds_of_bad();
    for turns in [Turns::Choking, Turns::Leaving] {
        let turns = turns(SHORT.start, SHORT.end);
        for bad in [&[choking][..], &[steady], &[choking, steady]] {
            check_harm(0..1000, turns, bad);
        }
    }
}

/// A swarm of any kind that has at least one good peer.
fn any_racers(random: &mut Random) -> Vec<Racer> {
    let turns = |random: &mut Random| {
        let from = *random.pick(&[1, 5, 20, 100]);
        *random.pick(&[
            Turns::Always,
            Turns::Choking(from, 4 * from),
            Turns::Leaving(from, 4 * from),
        ])
    };
    let mut racers = Vec::new();
    for _ in 0..1 + random.below(8) {
        let speed = 30 + random.below(300) as u64;
        racers.push(Racer::good(speed).turns(turns(random)));
    }
    for _ in 0..1 + random.below(4) {
        let speed = *random.pick(&[0, 1, 5, 20, 100, 1000]);
        let turns = match turns(random) {
            // As somebody new it could begin anew.
            Turns::Leaving(from, to) => Turns::Choking(from, to),
            turns => turns,
        };
        racers.push(Racer::bad(speed).turns(turns));
    }
    racers
}

#[test]
fn any_mix_of_peers_comes_to_an_end_within_the_bound() {
    let races = for_seeds(0..600, |seed| {
        let mut random = Random::new(seed ^ 0xfeed);
        let piece = *random.pick(&[1, 4, 16]) << 20;
        let info = info(piece, &[piece * (1 + random.below(12) as u64)]);
        let racers = any_racers(&mut random);
        let mut race = Race::new(&info, seed);
        // A single good peer among several bad ones may need this long.
        race.limit = s(100_000);
        race.run_random_with(&racers);
        check_bound(&race, racers.iter().filter(|racer| racer.is_bad).count());
        race
    });
    let time = middle_and_most(&races, |race| race.now.as_secs());
    let failures = middle_and_most(&races, |race| race.failures as u64);
    println!("{time:?} s, {failures:?} failed");
}

#[test]
fn one_good_peer_that_comes_back_is_enough() {
    // It never stays for long enough to send a whole piece.
    let info = info(16 << 20, &[32 << 20]);
    for turns in [Turns::Choking, Turns::Leaving] {
        let turns = turns(SHORT.start, SHORT.end);
        let races = for_seeds(0..60, |seed| {
            Race::run_random(&info, seed, &crowd(seed, 1, turns, &[Racer::bad(20)]))
        });
        let time = middle_and_most(&races, |race| race.now.as_secs());
        println!("{turns:?}: {time:?} s");
        // Without the bad one, it takes up to 1300 seconds or so.
        assert!(time.1 < 4000, "{time:?}");
    }
}

#[test]
fn silent_peers_do_not_keep_a_later_one_out_of_the_endgame() {
    for blocks in [1, 4] {
        let info = info(blocks * 16_384, &[blocks * 16_384]);
        // Every one of the silent ones may let us wait once, three at a time.
        for (silent, limits) in [(2, 0), (4, 1), (6, 2), (9, 3)] {
            let mut speeds = vec![0; silent];
            speeds.push(100);
            let in_order = Race::run(&info, 1, &speeds, false);
            println!("{blocks} blocks, {silent} silent: {in_order:?}");
            assert!(in_order < s(limits * 60 + 5), "{in_order:?}");
            let racers: Vec<Racer> = speeds.iter().copied().map(Racer::good).collect();
            for seed in 0..60 {
                let race = Race::run_random(&info, seed, &racers);
                assert!(race.now < s(4 * 60), "{silent}, {seed}: {:?}", race.now);
            }
        }
    }
}

/// Lets 200 peers ask for a while in a torrent of `pieces` pieces. Returns
/// the most pieces that one call looked at and the mean.
fn cost(pieces: u32, sequential: bool, has: impl Fn(u64, u32) -> bool) -> (u64, u64) {
    const CALLS: u64 = 4000;
    let info = even(pieces, 2);
    let mut picker = past_the_start(&info);
    picker.set_sequential(sequential);
    for peer in 0..200 {
        let field = some(pieces, (0..pieces).filter(|index| has(peer, *index)));
        join(&mut picker, PeerKey(peer), field);
    }
    let mut random = Random::new(5);
    let (mut most, start) = (0, picker.looked_at());
    for call in 0..CALLS {
        let peer = PeerKey(call % 200);
        let before = picker.looked_at();
        let blocks = picker.next(peer, 1, NOW);
        most = most.max(picker.looked_at() - before);
        // As much happens in between as in a real swarm.
        picker.have(
            PeerKey(random.next() % 200),
            random.below(pieces as usize) as u32,
        );
        for block in blocks {
            if let Received::New { complete: true, .. } = picker.received(peer, block, NOW) {
                picker.verified(block.index);
            }
        }
    }
    (most, (picker.looked_at() - start) / CALLS)
}

/// A number that belongs to a peer and a piece.
fn chance(peer: u64, piece: u32) -> u64 {
    Random::new(peer << 32 | u64::from(piece)).next() % 100
}

#[test]
fn the_cost_of_a_call_does_not_grow_with_the_pieces() {
    // Ten seeds, and peers that have half of the pieces.
    let usual = |peer: u64, piece: u32| peer < 10 || chance(peer, piece) < 50;
    for sequential in [false, true] {
        for pieces in [5_000, 100_000] {
            let (most, mean) = cost(pieces, sequential, usual);
            println!("{pieces} pieces, sequential {sequential}: at most {most}, mean {mean}");
            assert!(most <= 64 && mean <= 8, "{pieces}: {most}, {mean}");
        }
    }
}

#[test]
fn rare_pieces_that_a_peer_lacks_are_passed_over_once() {
    // The worst case: one seed has everything, and the other 199 peers have
    // only the last tenth. Nine tenths of the pieces come before anything
    // that most peers can be asked for.
    let pieces = 100_000;
    let has = |peer: u64, piece: u32| peer == 0 || piece >= pieces / 10 * 9;
    let info = even(pieces, 1);
    let mut picker = past_the_start(&info);
    for peer in 0..200 {
        let field = some(pieces, (0..pieces).filter(|index| has(peer, *index)));
        join(&mut picker, PeerKey(peer), field);
    }
    let cost = |picker: &mut Picker, peer| {
        let before = picker.looked_at();
        let block = picker.next(PeerKey(peer), 1, NOW)[0];
        picker.received(PeerKey(peer), block, NOW);
        picker.verified(block.index);
        picker.looked_at() - before
    };
    for peer in 1..200 {
        assert!(cost(&mut picker, peer) > 80_000);
    }
    for peer in 1..200 {
        assert!(cost(&mut picker, peer) < 300);
    }
    for _ in 0..10 {
        for peer in 0..200 {
            assert!(cost(&mut picker, peer) <= 2);
        }
    }
}

// Random events.

/// What the test knows about a peer.
struct Known {
    is_source: bool,
    pieces: BTreeSet<u32>,
    choking: bool,
    allowed: BTreeSet<u32>,
    open: BTreeSet<Block>,
    /// Requests that were given up and may still be answered.
    late: Vec<Block>,
    avoid: BTreeMap<u32, Duration>,
}

/// A picker, and beside it a plain record of what has to be true.
struct Model {
    picker: Picker,
    info: Info,
    random: Random,
    now: Duration,
    peers: BTreeMap<PeerKey, Known>,
    next_key: u64,
    files: Vec<Priority>,
    sequential: bool,
    have: BTreeSet<u32>,
    /// Blocks that are here, of pieces we do not have.
    arrived: BTreeMap<Block, PeerKey>,
    unchecked: BTreeSet<u32>,
    /// There are sources beside the peers.
    sources: bool,
    /// Pieces fail in this run, or are reserved for sources.
    failures: bool,
    /// The next piece may fail.
    may_fail: bool,
    /// Pieces that may have been reserved for one peer.
    reserved: BTreeSet<u32>,
    suspects: BTreeSet<PeerKey>,
    named: BTreeSet<PeerKey>,
    seen: Seen,
}

/// How often the random events led to something worth testing.
#[derive(Debug, Default)]
struct Seen {
    rarest: u32,
    sequential: u32,
    endgame: u32,
    suspects: u32,
    named: u32,
    started_over: u32,
    taken_from_slow: u32,
}

impl Model {
    fn new(seed: u64, sources: bool) -> Self {
        let mut random = Random::new(seed);
        let piece_length = u64::from(BLOCK_SIZE) * (1 + random.below(4)) as u64
            - if random.one_in(3) { 1000 } else { 0 };
        let files: Vec<u64> = (0..1 + random.below(4))
            .map(|_| random.below(9 * piece_length as usize) as u64)
            .chain([1])
            .collect();
        let info = info(piece_length, &files);
        let count = info.piece_count() as u32;
        let kept = if random.one_in(2) { 0 } else { 5 };
        let have: BTreeSet<u32> = (0..kept.min(count))
            .map(|_| random.below(count as usize) as u32)
            .collect();
        let field = some(count, have.iter().copied());
        let failures = random.one_in(2);
        Self {
            picker: Picker::new(&info, &field, seed).expect("a picker"),
            files: vec![Priority::Normal; files.len()],
            info,
            now: s(random.below(1000) as u64),
            peers: BTreeMap::new(),
            next_key: 1,
            sequential: false,
            have,
            arrived: BTreeMap::new(),
            unchecked: BTreeSet::new(),
            sources,
            failures: failures || sources,
            may_fail: failures,
            reserved: BTreeSet::new(),
            suspects: BTreeSet::new(),
            named: BTreeSet::new(),
            seen: Seen::default(),
            random,
        }
    }

    fn count(&self) -> u32 {
        self.info.piece_count() as u32
    }

    fn blocks_of(&self, index: u32) -> Vec<Block> {
        let size = self.info.piece_size(index as usize).unwrap_or(0) as u32;
        let begins = (0..size).step_by(BLOCK_SIZE as usize);
        begins
            .map(|begin| Block {
                index,
                begin,
                length: (size - begin).min(BLOCK_SIZE),
            })
            .collect()
    }

    /// The priority of a piece, from the files that have a byte in it.
    fn priority(&self, index: u32) -> Priority {
        let start = u64::from(index) * self.info.piece_length();
        let end = start + self.info.piece_size(index as usize).unwrap_or(0);
        let files = self.info.files().iter().zip(&self.files);
        files
            .filter(|(file, _)| {
                file.length() > 0 && file.offset() < end && file.offset() + file.length() > start
            })
            .map(|(_, priority)| *priority)
            .max()
            .unwrap_or(Priority::Skip)
    }

    fn is_end(&self, index: u32) -> bool {
        let length = self.info.piece_length();
        self.info
            .files()
            .iter()
            .zip(&self.files)
            .any(|(file, priority)| {
                file.length() > 0
                    && *priority != Priority::Skip
                    && [file.offset(), file.offset() + file.length() - 1]
                        .iter()
                        .any(|byte| byte / length == u64::from(index))
            })
    }

    fn missing(&self) -> Vec<u32> {
        (0..self.count())
            .filter(|index| !self.have.contains(index) && self.priority(*index) != Priority::Skip)
            .collect()
    }

    fn asked(&self, block: &Block) -> usize {
        self.peers
            .values()
            .filter(|peer| peer.open.contains(block))
            .count()
    }

    fn is_free(&self, block: &Block) -> bool {
        !self.arrived.contains_key(block) && self.asked(block) == 0
    }

    fn is_untouched(&self, index: u32) -> bool {
        self.blocks_of(index)
            .iter()
            .all(|block| self.is_free(block))
    }

    fn some_peer(&mut self) -> Option<PeerKey> {
        let keys: Vec<PeerKey> = self.peers.keys().copied().collect();
        (!keys.is_empty()).then(|| *self.random.pick(&keys))
    }

    fn some_piece(&mut self) -> u32 {
        let count = self.count() as usize;
        self.random.below(count) as u32
    }

    fn join(&mut self, everything: bool) -> PeerKey {
        let key = PeerKey(self.next_key);
        self.next_key += 1;
        let part = self.random.below(101);
        let pieces: BTreeSet<u32> = (0..self.count())
            .filter(|_| everything || self.random.below(100) < part)
            .collect();
        let field = some(self.count(), pieces.iter().copied());
        if self.random.one_in(2) {
            self.picker.join(key, field);
        } else {
            self.picker.join(key, Bitfield::none(self.count()));
            self.picker.set_pieces(key, field);
        }
        let known = Known {
            is_source: false,
            pieces,
            choking: true,
            allowed: BTreeSet::new(),
            open: BTreeSet::new(),
            late: Vec::new(),
            avoid: BTreeMap::new(),
        };
        self.peers.insert(key, known);
        key
    }

    fn join_source(&mut self) -> PeerKey {
        let key = PeerKey(self.next_key);
        self.next_key += 1;
        self.picker.join_source(key);
        let known = Known {
            is_source: true,
            pieces: (0..self.count()).collect(),
            choking: false,
            allowed: BTreeSet::new(),
            open: BTreeSet::new(),
            late: Vec::new(),
            avoid: BTreeMap::new(),
        };
        self.peers.insert(key, known);
        // What it begins is for nobody else.
        self.suspects.insert(key);
        key
    }

    fn unchoke(&mut self, peer: PeerKey) {
        self.picker.unchoked(peer);
        if let Some(known) = self.peers.get_mut(&peer) {
            known.choking = false;
        }
    }

    fn leave(&mut self, peer: PeerKey) {
        self.picker.leave(peer);
        self.peers.remove(&peer);
    }

    /// Asks for blocks and checks every one of them.
    fn next(&mut self, peer: PeerKey, how_many: usize) {
        let blocks = if self.peers[&peer].is_source {
            self.next_run(peer, how_many)
        } else {
            self.picker.next(peer, how_many, self.now)
        };
        assert!(blocks.len() <= how_many || self.peers[&peer].is_source);
        for (other, block) in self.picker.to_cancel() {
            assert!(self.failures && other != peer);
            assert!(blocks.iter().any(|new| new.index == block.index));
            let known = self.known(other);
            assert!(known.open.remove(&block), "it was not open");
            known.late.push(block);
            self.seen.taken_from_slow += 1;
        }
        for block in blocks {
            self.check_request(peer, block);
            if let Some(known) = self.peers.get_mut(&peer) {
                assert!(known.open.insert(block), "asked twice: {block:?}");
            }
        }
    }

    /// Asks a source, and checks that one request is enough for all of it.
    fn next_run(&mut self, source: PeerKey, how_many: usize) -> Vec<Block> {
        let most = how_many as u64 * u64::from(BLOCK_SIZE);
        let run = self.picker.next_run(source, most, self.now);
        let start = |block: &Block| {
            u64::from(block.index) * self.info.piece_length() + u64::from(block.begin)
        };
        for two in run.windows(2) {
            let end = start(&two[0]) + u64::from(two[0].length);
            assert_eq!(end, start(&two[1]), "a gap");
        }
        let bytes: u64 = run.iter().map(|block| u64::from(block.length)).sum();
        assert!(bytes <= most.max(self.info.piece_length()));
        run
    }

    fn check_request(&mut self, peer: PeerKey, block: Block) {
        let index = block.index;
        let known = &self.peers[&peer];
        assert!(self.blocks_of(index).contains(&block), "no such block");
        assert!(known.pieces.contains(&index), "the peer lacks it");
        assert!(!known.choking || known.allowed.contains(&index), "choked");
        assert!(
            known
                .avoid
                .get(&index)
                .is_none_or(|until| *until <= self.now)
        );
        assert!(!self.have.contains(&index), "we have it");
        assert_ne!(self.priority(index), Priority::Skip, "not wanted");
        assert!(!self.unchecked.contains(&index), "it is being checked");
        assert!(!self.named.contains(&peer), "a bad peer is asked");

        // Whoever is on probation gets whole pieces, even of what others began.
        if self.suspects.contains(&peer) {
            self.reserved.insert(index);
        }
        if self.arrived.contains_key(&block) {
            // Only possible after failures, for a piece that was reserved
            // for one peer and is started over by another.
            assert!(
                self.failures && self.reserved.contains(&index),
                "asked for after it arrived"
            );
            // All its blocks are free again, and each comes by here in turn.
            self.arrived.remove(&block);
            self.seen.started_over += 1;
        }
        let asked = self.asked(&block);
        if asked > 0 {
            self.seen.endgame += 1;
            assert!(asked < 3, "asked from more than three");
            // What is reserved for one peer is not for anybody else.
            let mut missing = self.missing();
            missing.retain(|index| !self.reserved.contains(index));
            let mut open = missing.iter().flat_map(|index| self.blocks_of(*index));
            assert!(
                !open.any(|block| self.is_free(&block)),
                "not the endgame yet"
            );
        } else if !self.failures {
            self.check_choice(peer, block);
            self.seen.sequential += u32::from(self.sequential);
            self.seen.rarest += u32::from(!self.sequential && self.have.len() >= 4);
        }
    }

    /// Compares a request for a free block with what the rules say, looking
    /// at every piece.
    fn check_choice(&self, peer: PeerKey, block: Block) {
        let known = &self.peers[&peer];
        let mode_is_random = !self.sequential && self.have.len() < 4;
        let rank = |index: u32| {
            let rarity = if self.sequential {
                (u32::from(!self.is_end(index)), index)
            } else if mode_is_random {
                (0, 0)
            } else {
                (self.picker.holders(index), 0)
            };
            let priority = std::cmp::Reverse(self.priority(index));
            (self.is_untouched(index), priority, rarity)
        };
        let best = self
            .missing()
            .into_iter()
            .filter(|index| {
                known.pieces.contains(index)
                    && (!known.choking || known.allowed.contains(index))
                    && known
                        .avoid
                        .get(index)
                        .is_none_or(|until| *until <= self.now)
                    && self
                        .blocks_of(*index)
                        .iter()
                        .any(|block| self.is_free(block))
            })
            .map(rank)
            .min();
        assert_eq!(
            Some(rank(block.index)),
            best,
            "{block:?} is not the best choice"
        );
    }

    fn receive(&mut self, peer: PeerKey, block: Block) {
        let was_open = self
            .peers
            .get_mut(&peer)
            .is_some_and(|known| known.open.remove(&block));
        let received = self.picker.received(peer, block, self.now);
        let Received::New { complete, cancel } = received else {
            assert!(!was_open, "a block we asked for is unwanted");
            return;
        };
        assert!(!self.have.contains(&block.index));
        let mut others: Vec<PeerKey> = Vec::new();
        for (key, known) in &mut self.peers {
            if known.open.remove(&block) {
                known.late.push(block);
                others.push(*key);
            }
        }
        assert_eq!(BTreeSet::from_iter(cancel), BTreeSet::from_iter(others));
        let before = self.arrived.insert(block, peer);
        assert!(before.is_none() || self.failures, "taken twice");
        let all = self.blocks_of(block.index);
        let all_here = all.iter().all(|block| self.arrived.contains_key(block));
        assert!(all_here || !complete);
        assert!(complete || !all_here || self.failures);
        if complete {
            self.unchecked.insert(block.index);
        }
    }

    fn check(&mut self, index: u32) {
        self.unchecked.remove(&index);
        let senders: BTreeSet<PeerKey> = self
            .blocks_of(index)
            .iter()
            .filter_map(|block| self.arrived.remove(block))
            .collect();
        if self.may_fail && self.random.one_in(2) {
            let failed = self.picker.failed(index);
            if let Some(bad) = failed.bad {
                assert_eq!(senders, BTreeSet::from([bad]));
                self.named.insert(bad);
                self.seen.named += 1;
                if let Some(known) = self.peers.get_mut(&bad) {
                    known.open.clear();
                }
            } else {
                assert!(senders.len() > 1);
            }
            self.seen.suspects += u32::from(!failed.suspects.is_empty());
            self.suspects.extend(failed.suspects);
            self.reserved.insert(index);
        } else {
            assert_eq!(self.picker.verified(index), []);
            self.have.insert(index);
        }
    }

    fn event(&mut self) {
        self.now += Duration::from_millis(self.random.below(4000) as u64);
        let Some(peer) = self.some_peer() else {
            let everything = self.random.one_in(3);
            self.join(everything);
            return;
        };
        let piece = self.some_piece();
        let open: Vec<Block> = self.peers[&peer].open.iter().copied().collect();
        if self.sources && self.random.one_in(16) {
            self.join_source();
        }
        let what = self.random.below(32);
        if self.peers[&peer].is_source {
            // It says nothing, and when it rests nothing is asked of it.
            match what {
                3 => {
                    self.picker.choked(peer, &open);
                    let known = self.known(peer);
                    known.choking = true;
                    known.open.clear();
                    known.late.extend(open);
                    return self.compare();
                }
                2 => {
                    // It is there and could go on, but others have to.
                    if self.random.one_in(2) {
                        self.picker.give_back(peer);
                    } else {
                        self.picker.too_slow(peer, self.now);
                    }
                    let known = self.known(peer);
                    known.open.clear();
                    known.late.extend(open);
                    return self.compare();
                }
                7..=10 => return,
                _ => {}
            }
        }
        match what {
            0 if self.peers.len() < 8 => {
                let everything = self.random.one_in(3);
                let new = self.join(everything);
                if self.random.one_in(2) {
                    self.unchoke(new);
                }
            }
            1 if self.random.one_in(2) => self.leave(peer),
            2 => {
                self.picker.have(peer, piece);
                self.known(peer).pieces.insert(piece);
            }
            3 => {
                // Without the fast extension the requests are gone.
                let dropped = if self.random.one_in(2) { open } else { vec![] };
                self.picker.choked(peer, &dropped);
                let known = self.known(peer);
                known.choking = true;
                known.open.retain(|block| !dropped.contains(block));
                known.late.extend(dropped);
            }
            4..=6 => self.unchoke(peer),
            7 => {
                self.picker.allowed_fast(peer, piece);
                self.known(peer).allowed.insert(piece);
            }
            8 => self.picker.suggested(peer, piece),
            9 if !open.is_empty() => {
                let block = *self.random.pick(&open);
                self.picker.rejected(peer, block, self.now);
                let until = self.now + s(30);
                let known = self.known(peer);
                known.open.remove(&block);
                if known.choking {
                    known.allowed.remove(&block.index);
                } else {
                    known.avoid.insert(block.index, until);
                }
            }
            10 if !open.is_empty() => {
                let block = *self.random.pick(&open);
                assert!(self.picker.timed_out(peer, block, self.now));
                let until = self.now + s(30);
                let known = self.known(peer);
                known.open.remove(&block);
                known.late.push(block);
                known.avoid.insert(block.index, until);
            }
            11 if self.random.one_in(4) => {
                use Priority::{High, Low, Normal, Skip};
                for number in 0..self.files.len() {
                    self.files[number] = *self.random.pick(&[Skip, Low, Normal, High]);
                }
                let cancel = self.picker.set_files(&self.files).expect("files");
                for (peer, block) in cancel {
                    assert_eq!(self.priority(block.index), Priority::Skip);
                    assert!(self.known(peer).open.remove(&block));
                }
            }
            12 if self.random.one_in(4) => {
                self.sequential = !self.sequential;
                self.picker.set_sequential(self.sequential);
            }
            13 => {
                let late = std::mem::take(&mut self.known(peer).late);
                for block in late {
                    // It may have been asked for again.
                    if !self.known(peer).open.contains(&block) {
                        self.receive(peer, block);
                    }
                }
            }
            14 | 15 => {
                if let Some(index) = self.unchecked.first().copied() {
                    self.check(index);
                }
            }
            16..=22 if !open.is_empty() => {
                for block in open {
                    if self.random.one_in(2) && self.known(peer).open.contains(&block) {
                        self.receive(peer, block);
                    }
                }
            }
            _ => {
                let how_many = 1 + self.random.below(6);
                self.next(peer, how_many);
            }
        }
        self.compare();
    }

    fn known(&mut self, peer: PeerKey) -> &mut Known {
        self.peers.get_mut(&peer).expect("a peer")
    }

    /// Everything the picker says about itself against the record.
    fn compare(&self) {
        let missing = self.missing();
        assert_eq!(self.picker.is_complete(), missing.is_empty());
        for (key, known) in &self.peers {
            let open = known.open.iter().copied();
            assert!(self.picker.requested(*key).eq(open), "{key}");
            let interesting = missing.iter().any(|index| known.pieces.contains(index));
            let expected = interesting && !self.named.contains(key);
            assert_eq!(self.picker.is_interesting(*key), expected, "{key}");
        }
        for index in 0..self.count() {
            let holders = self
                .peers
                .values()
                .filter(|known| known.pieces.contains(&index));
            assert_eq!(self.picker.holders(index) as usize, holders.count());
        }
    }

    /// Brings the download to its end with a new peer that has everything.
    /// Half of the time all others leave without another word, and then it
    /// alone has to be enough, at once. The rest of the time they stay and
    /// answer what they are asked.
    fn finish(&mut self) {
        self.may_fail = false;
        let all_leave = self.random.one_in(2);
        for peer in self.peers.keys().copied().collect::<Vec<_>>() {
            if all_leave || self.named.contains(&peer) {
                self.leave(peer);
            }
        }
        if self.sources && self.random.one_in(2) {
            self.join_source();
        } else {
            let seed = self.join(true);
            self.unchoke(seed);
        }
        let mut idle = 0;
        while !self.picker.is_complete() {
            while let Some(index) = self.unchecked.first().copied() {
                self.check(index);
            }
            let mut busy = false;
            for peer in self.peers.keys().copied().collect::<Vec<_>>() {
                self.next(peer, 7);
                for block in self.known(peer).open.clone() {
                    busy = true;
                    if self.known(peer).open.contains(&block) {
                        self.receive(peer, block);
                    }
                }
            }
            if !busy && self.unchecked.is_empty() && !self.picker.is_complete() {
                // Whoever refused a block may be waited for.
                idle += 1;
                assert!(!all_leave && idle < 5, "stuck");
                self.now += s(10);
            }
        }
        self.compare();
    }
}

#[test]
fn random_events_never_break_a_rule() {
    let total = run_models(0..12_000, false);
    let counts = [
        total.rarest,
        total.sequential,
        total.endgame,
        total.suspects,
        total.named,
        total.started_over,
        total.taken_from_slow,
    ];
    assert!(counts.iter().all(|count| *count > 300), "{total:?}");
}

#[test]
fn random_events_with_sources_never_break_a_rule() {
    let total = run_models(0..6_000, true);
    let counts = [
        total.endgame,
        total.named,
        total.started_over,
        total.taken_from_slow,
    ];
    assert!(counts.iter().all(|count| *count > 300), "{total:?}");
}

fn run_models(seeds: std::ops::Range<u64>, sources: bool) -> Seen {
    let mut total = Seen::default();
    for seed in seeds {
        let run = std::panic::catch_unwind(|| {
            let mut model = Model::new(seed, sources);
            for _ in 0..80 {
                model.event();
            }
            model.finish();
            model.seen
        });
        let Ok(seen) = run else {
            panic!("seed {seed} breaks a rule, see above");
        };
        total.rarest += seen.rarest;
        total.sequential += seen.sequential;
        total.endgame += seen.endgame;
        total.suspects += seen.suspects;
        total.named += seen.named;
        total.started_over += seen.started_over;
        total.taken_from_slow += seen.taken_from_slow;
    }
    println!("{total:?}");
    total
}
