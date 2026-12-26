use std::{error::Error, fmt};

use ring::{
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair},
};

use crate::{Kind, MAX_LEN, PublicKey, Refusal, envelope};

/// The secret half of a key: makes signed files.
///
/// `Debug` shows the public half only.
pub struct SigningKey(Ed25519KeyPair);

impl SigningKey {
    /// Makes a new key from the system's random numbers. Returns it as an
    /// unencrypted PKCS#8 document, which is what [`SigningKey::from_pkcs8`]
    /// reads. Whoever has these bytes can sign.
    pub fn generate() -> Result<Vec<u8>, NoRandomness> {
        match Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()) {
            Ok(document) => Ok(document.as_ref().to_vec()),
            Err(ring::error::Unspecified) => Err(NoRandomness),
        }
    }

    /// Reads a key from PKCS#8. The document has to hold the public half as
    /// well, and the two halves have to match.
    pub fn from_pkcs8(document: &[u8]) -> Result<Self, BadSigningKey> {
        match Ed25519KeyPair::from_pkcs8(document) {
            Ok(pair) => Ok(Self(pair)),
            Err(_) => Err(BadSigningKey),
        }
    }

    pub fn public(&self) -> PublicKey {
        let mut bytes = [0; 32];
        bytes.copy_from_slice(self.0.public_key().as_ref());
        PublicKey::from_bytes(bytes)
    }

    /// Makes the signed file. Fails only if that would be longer than
    /// [`MAX_LEN`].
    pub fn sign(&self, kind: Kind, serial: u64, payload: &[u8]) -> Result<Vec<u8>, Refusal> {
        self.seal(envelope::VERSION, kind.name(), serial, payload)
    }

    /// Any version and kind, so that the tests can make files of the future.
    pub(crate) fn seal(
        &self,
        version: u8,
        kind: &str,
        serial: u64,
        payload: &[u8],
    ) -> Result<Vec<u8>, Refusal> {
        let kind_len = u8::try_from(kind.len()).map_err(|_| Refusal::TooLarge)?;
        let payload_len = u32::try_from(payload.len()).map_err(|_| Refusal::TooLarge)?;
        let mut file = envelope::MAGIC.to_vec();
        file.extend([version, kind_len]);
        file.extend(kind.as_bytes());
        file.extend(serial.to_be_bytes());
        file.extend(self.public().id().0);
        file.extend(payload_len.to_be_bytes());
        file.extend(payload);
        let signature = self.0.sign(&file);
        file.extend(signature.as_ref());
        if file.len() > MAX_LEN {
            return Err(Refusal::TooLarge);
        }
        Ok(file)
    }
}

impl fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SigningKey")
            .field("public", &self.public())
            .finish_non_exhaustive()
    }
}

/// The document is not an ed25519 key in PKCS#8 with both its halves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadSigningKey;

impl fmt::Display for BadSigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not an ed25519 signing key (PKCS#8 with the public half in it)")
    }
}

impl Error for BadSigningKey {}

/// The system gave no random numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoRandomness;

impl fmt::Display for NoRandomness {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the system gave no random numbers to make a key from")
    }
}

impl Error for NoRandomness {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verify;

    fn test_key() -> SigningKey {
        SigningKey::from_pkcs8(&SigningKey::generate().unwrap()).unwrap()
    }

    const PAYLOAD: &[u8] = br#"{"a": 1}"#;

    #[test]
    fn what_was_signed_is_accepted() {
        let key = test_key();
        for payload in [PAYLOAD, b"", b"\0\xff not text"] {
            let file = key.sign(Kind::Patches, 7, payload).unwrap();
            for min in [0, 6, 7] {
                let checked = verify(&file, Kind::Patches, &[key.public()], min).unwrap();
                assert_eq!(checked.payload(), payload);
                assert_eq!(checked.serial(), 7);
                assert_eq!(checked.key(), key.public().id());
            }
        }
        let last = key.sign(Kind::Update, u64::MAX, PAYLOAD).unwrap();
        assert!(verify(&last, Kind::Update, &[key.public()], u64::MAX).is_ok());
    }

    /// The layout the README gives.
    #[test]
    fn the_bytes_are_as_written_down() {
        let key = test_key();
        let file = key.sign(Kind::Patches, 0x0102, b"xyz").unwrap();
        let (signed, signature) = file.split_at(file.len() - 64);
        let mut expected = b"allmedia-signed\0\x01\x07patches".to_vec();
        expected.extend(b"\0\0\0\0\0\0\x01\x02");
        expected.extend(key.public().id().0);
        expected.extend(b"\0\0\0\x03xyz");
        assert_eq!(signed, expected);
        assert!(key.public().signed(signed, signature));
    }

    #[test]
    fn a_file_with_any_bit_flipped_is_refused() {
        let key = test_key();
        let mut file = key.sign(Kind::Patches, 7, PAYLOAD).unwrap();
        for bit in 0..file.len() * 8 {
            file[bit / 8] ^= 1 << (bit % 8);
            let result = verify(&file, Kind::Patches, &[key.public()], 0);
            assert!(result.is_err(), "bit {bit}: {result:?}");
            file[bit / 8] ^= 1 << (bit % 8);
        }
        assert!(verify(&file, Kind::Patches, &[key.public()], 0).is_ok());
    }

    #[test]
    fn a_file_cut_anywhere_is_refused() {
        let key = test_key();
        let file = key.sign(Kind::Patches, 7, PAYLOAD).unwrap();
        for len in 0..file.len() {
            let expected = match len {
                0..16 => Refusal::NotSigned,
                _ => Refusal::CutShort,
            };
            let result = verify(&file[..len], Kind::Patches, &[key.public()], 0);
            assert_eq!(result, Err(expected), "{len} bytes");
        }
    }

    #[test]
    fn each_refusal_is_told_apart() {
        let (key, other) = (test_key(), test_key());
        let keys = [key.public()];
        let file = key.sign(Kind::Patches, 7, PAYLOAD).unwrap();
        let check = |file: &[u8], min| verify(file, Kind::Patches, &keys, min).unwrap_err();

        assert_eq!(
            verify(&file, Kind::Patches, &[], 0),
            Err(Refusal::NoKeys),
            "without a key nothing is accepted"
        );
        assert_eq!(check(b"<html>404</html>", 0), Refusal::NotSigned);
        assert_eq!(
            check(&file, 8),
            Refusal::OldSerial { serial: 7, min: 8 },
            "an old file"
        );

        let update = key.sign(Kind::Update, 7, PAYLOAD).unwrap();
        let found = "update".to_owned();
        assert_eq!(check(&update, 0), Refusal::WrongKind { found });
        let scripts = key.sign(Kind::Scripts, 7, PAYLOAD).unwrap();
        let found = "scripts".to_owned();
        assert_eq!(check(&scripts, 0), Refusal::WrongKind { found });
        // Longer than `patches`, and beginning with it.
        let future = key.seal(1, "patches2", 7, PAYLOAD).unwrap();
        let found = "patches2".to_owned();
        assert_eq!(check(&future, 0), Refusal::WrongKind { found });

        let foreign = other.sign(Kind::Patches, 7, PAYLOAD).unwrap();
        let id = other.public().id();
        assert_eq!(check(&foreign, 0), Refusal::UnknownKey(id));
        // The same, with the name of a known key put on it.
        let mut disguised = foreign;
        disguised[33..41].copy_from_slice(&key.public().id().0);
        assert_eq!(check(&disguised, 0), Refusal::BadSignature);

        let next = key.seal(2, "patches", 7, PAYLOAD).unwrap();
        assert_eq!(check(&next, 0), Refusal::UnknownVersion(2));

        let mut longer = file.clone();
        longer.push(b'\n');
        assert_eq!(check(&longer, 0), Refusal::TrailingBytes);
        let mut twice = file.clone();
        twice.extend(&file);
        assert_eq!(check(&twice, 0), Refusal::TrailingBytes);

        let mut changed = file.clone();
        changed[46] ^= 1;
        assert_eq!(check(&changed, 0), Refusal::BadSignature);
    }

    #[test]
    fn a_file_has_a_largest_size() {
        let key = test_key();
        let around = key.sign(Kind::Patches, 1, b"").unwrap().len();
        let most = vec![b'x'; MAX_LEN - around];
        let file = key.sign(Kind::Patches, 1, &most).unwrap();
        assert_eq!(file.len(), MAX_LEN);
        let check = |file: &[u8]| verify(file, Kind::Patches, &[key.public()], 0).map(|_| ());
        assert_eq!(check(&file), Ok(()));

        let one_more = [&most[..], b"x"].concat();
        assert_eq!(
            key.sign(Kind::Patches, 1, &one_more),
            Err(Refusal::TooLarge)
        );
        assert_eq!(check(&[&file[..], b"x"].concat()), Err(Refusal::TooLarge));
        // A length that says more than there can be.
        let mut lying = key.sign(Kind::Patches, 1, b"").unwrap();
        lying[41..45].copy_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(check(&lying), Err(Refusal::CutShort));
    }

    #[test]
    fn a_key_can_be_replaced() {
        let (old, new) = (test_key(), test_key());
        let file = |key: &SigningKey| key.sign(Kind::Patches, 7, PAYLOAD).unwrap();
        let both = [old.public(), new.public()];
        for key in [&old, &new] {
            let file = file(key);
            let checked = verify(&file, Kind::Patches, &both, 0).unwrap();
            assert_eq!(checked.key(), key.public().id());
        }
        let after = verify(&file(&old), Kind::Patches, &[new.public()], 0).map(|_| ());
        assert_eq!(after, Err(Refusal::UnknownKey(old.public().id())));
    }

    #[test]
    fn the_secret_is_never_shown() {
        let document = SigningKey::generate().unwrap();
        let key = SigningKey::from_pkcs8(&document).unwrap();
        assert_eq!(
            format!("{key:?}"),
            format!("SigningKey {{ public: PublicKey({}), .. }}", key.public())
        );
        for bad in [&document[1..], &document[..48], b"", b"hunter2"] {
            assert_eq!(SigningKey::from_pkcs8(bad).unwrap_err(), BadSigningKey);
        }
    }
}
