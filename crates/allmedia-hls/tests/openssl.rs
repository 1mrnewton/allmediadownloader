//! Decryption checked against a second implementation: the installed
//! `openssl` command encrypts, this crate decrypts.
//!
//! ```text
//! cargo test -p allmedia-hls --test openssl -- --ignored
//! ```

#![allow(clippy::unwrap_used)]

use std::path::Path;
use std::process::Command;

use allmedia_hls::{AesKey, Decrypter, Padding, decrypt};

const KEY: [u8; 16] = *b"made-up-key-0001";
const IV: [u8; 16] = [
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0xf8, 0xf9, 0xfa, 0xfb, 0xfc, 0xfd, 0xfe, 0xff,
];

fn hex(bytes: [u8; 16]) -> String {
    format!("{:032x}", u128::from_be_bytes(bytes))
}

/// Encrypts `plain` with the `openssl` command, through files in the build
/// folder that are gone afterwards.
fn encrypt(name: &str, plain: &[u8], options: &[&str]) -> Vec<u8> {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
    // Cargo makes it when it builds the test, so it is missing where a build
    // folder was copied without it.
    std::fs::create_dir_all(folder).unwrap();
    let clear = folder.join(format!("{name}.clear"));
    let encrypted = folder.join(format!("{name}.encrypted"));
    std::fs::write(&clear, plain).unwrap();
    let status = Command::new("openssl")
        .args(["enc", "-aes-128-cbc", "-K", &hex(KEY), "-iv", &hex(IV)])
        .args(options)
        .arg("-in")
        .arg(&clear)
        .arg("-out")
        .arg(&encrypted)
        .status()
        .unwrap();
    assert!(status.success());
    let bytes = std::fs::read(&encrypted).unwrap();
    std::fs::remove_file(clear).unwrap();
    std::fs::remove_file(encrypted).unwrap();
    bytes
}

/// Bytes with no pattern to them, the same on every run.
fn noise(length: usize) -> Vec<u8> {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 32) as u8
    };
    std::iter::repeat_with(next).take(length).collect()
}

#[test]
#[ignore = "needs the openssl command"]
fn one_megabyte_encrypted_by_openssl() {
    let plain = noise(1 << 20);
    let encrypted = encrypt("padded", &plain, &[]);
    assert_eq!(encrypted.len(), plain.len() + 16);

    let key = AesKey::from(KEY);
    assert!(decrypt(&encrypted, &key, IV, Padding::Strict).unwrap() == plain);

    let mut decrypter = Decrypter::new(&key, IV);
    let mut decrypted = Vec::new();
    for chunk in encrypted.chunks(16_411) {
        decrypter.update(chunk, &mut decrypted);
    }
    decrypter.finish(&mut decrypted).unwrap();
    assert!(decrypted == plain);
}

#[test]
#[ignore = "needs the openssl command"]
fn one_megabyte_encrypted_by_openssl_without_padding() {
    let plain = noise(1 << 20);
    let encrypted = encrypt("unpadded", &plain, &["-nopad"]);
    assert_eq!(encrypted.len(), plain.len());

    let key = AesKey::from(KEY);
    assert!(decrypt(&encrypted, &key, IV, Padding::KeepInvalid).unwrap() == plain);
}
