//! Measures how fast segments are decrypted, on one thread.
//!
//! ```text
//! cargo run --release -p allmedia-hls --example aes-speed
//! ```

use std::hint::black_box;
use std::time::{Duration, Instant};

use allmedia_hls::{AesKey, Decrypter};

/// About a six-second segment of good video.
const SEGMENT: usize = 4 << 20;
/// What a file is read in.
const CHUNK: usize = 64 << 10;
const RUN: Duration = Duration::from_secs(1);

fn main() {
    // What the data decrypts to makes no difference to the work.
    let segment: Vec<u8> = (0..SEGMENT).map(|at| ((at * 31) >> 3) as u8).collect();
    let key = AesKey::from(*b"made-up-key-0001");
    let mut plain = Vec::with_capacity(CHUNK + 16);

    for run in 1..=5 {
        let mut bytes = 0;
        let start = Instant::now();
        while start.elapsed() < RUN {
            let mut decrypter = Decrypter::new(&key, [0; 16]);
            for chunk in black_box(&segment).chunks(CHUNK) {
                plain.clear();
                decrypter.update(chunk, &mut plain);
                black_box(&plain);
            }
            bytes += segment.len();
        }
        let speed = bytes as f64 / start.elapsed().as_secs_f64() / 1e6;
        println!("run {run}: {speed:.0} MB/s");
    }
}
