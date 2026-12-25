use std::{error::Error, fmt, str::FromStr};

use ring::{
    digest::{SHA256, digest},
    signature::{ED25519, UnparsedPublicKey},
};

/// The public half of a signing key. Written as 64 hexadecimal digits.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct PublicKey([u8; 32]);

impl PublicKey {
    /// `const`, so that a key can be compiled in.
    ///
    /// Where there is no key yet, give [`verify`](crate::verify) no key. Do
    /// not make one up as a placeholder: for some numbers that are nobody's
    /// key, such as zero, anyone can make signatures that check out. Zero
    /// itself is never accepted as a signer.
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// The short name of this key, which a signed file carries.
    pub fn id(&self) -> KeyId {
        let hash = digest(&SHA256, &self.0);
        let mut id = [0; KeyId::LEN];
        id.copy_from_slice(&hash.as_ref()[..KeyId::LEN]);
        KeyId(id)
    }

    /// Whether `signature` is this key's for exactly `message`.
    pub(crate) fn signed(&self, message: &[u8], signature: &[u8]) -> bool {
        self.0 != [0; 32]
            && UnparsedPublicKey::new(&ED25519, &self.0)
                .verify(message, signature)
                .is_ok()
    }
}

impl fmt::Display for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        hex(&self.0, f)
    }
}

impl fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PublicKey({self})")
    }
}

impl FromStr for PublicKey {
    type Err = BadKey;

    fn from_str(text: &str) -> Result<Self, BadKey> {
        let mut key = [0; 32];
        if text.len() != 2 * key.len() {
            return Err(BadKey);
        }
        let (pairs, _) = text.as_bytes().as_chunks();
        for (byte, [high, low]) in key.iter_mut().zip(pairs) {
            *byte = digit(*high)? << 4 | digit(*low)?;
        }
        if key == [0; 32] {
            return Err(BadKey);
        }
        Ok(Self(key))
    }
}

fn digit(c: u8) -> Result<u8, BadKey> {
    let value = char::from(c).to_digit(16).ok_or(BadKey)?;
    Ok(value as u8)
}

fn hex(bytes: &[u8], f: &mut fmt::Formatter<'_>) -> fmt::Result {
    bytes.iter().try_for_each(|b| write!(f, "{b:02x}"))
}

/// The text is not a public key. It is not repeated in the message: what was
/// given by mistake may be a secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadKey;

impl fmt::Display for BadKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not a public key, which is 64 hexadecimal digits")
    }
}

impl Error for BadKey {}

/// The short name of a [`PublicKey`]: the first 8 bytes of its SHA-256. It
/// says which key to check a file with and proves nothing by itself.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct KeyId(pub(crate) [u8; KeyId::LEN]);

impl KeyId {
    pub(crate) const LEN: usize = 8;
}

impl fmt::Display for KeyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        hex(&self.0, f)
    }
}

impl fmt::Debug for KeyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "KeyId({self})")
    }
}

#[cfg(test)]
mod tests {
    use ring::signature::{Ed25519KeyPair, KeyPair};

    use super::*;

    fn bytes(hex: &str) -> Vec<u8> {
        let (pairs, _) = hex.as_bytes().as_chunks();
        pairs
            .iter()
            .map(|[high, low]| digit(*high).unwrap() << 4 | digit(*low).unwrap())
            .collect()
    }

    /// RFC 8032, section 7.1, tests 1 to 3: secret key, public key, message,
    /// signature.
    const RFC_8032: [[&str; 4]; 3] = [
        [
            "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
            "",
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155\
             5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        ],
        [
            "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb",
            "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
            "72",
            "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da\
             085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00",
        ],
        [
            "c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7",
            "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025",
            "af82",
            "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac\
             18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a",
        ],
    ];

    #[test]
    fn the_signatures_are_those_of_rfc_8032() {
        for [secret, public, message, signature] in RFC_8032 {
            let key: PublicKey = public.parse().unwrap();
            let (message, signature) = (bytes(message), bytes(signature));
            assert!(key.signed(&message, &signature), "{public}");

            let mut other = message.clone();
            other.push(0);
            assert!(!key.signed(&other, &signature));
            assert!(!key.signed(&message, &signature[..63]));

            let pair = Ed25519KeyPair::from_seed_unchecked(&bytes(secret)).unwrap();
            assert_eq!(pair.public_key().as_ref(), key.as_bytes());
            assert_eq!(pair.sign(&message).as_ref(), signature);
        }
    }

    #[test]
    fn a_key_is_read_as_it_is_written() {
        let text = RFC_8032[0][1];
        let key: PublicKey = text.parse().unwrap();
        assert_eq!(key.to_string(), text);
        assert_eq!(text.to_uppercase().parse(), Ok(key));
        assert_eq!(PublicKey::from_bytes(*key.as_bytes()), key);
        // The first 8 bytes of `xxd -r -p | shasum -a 256`.
        assert_eq!(key.id().to_string(), "21fe31dfa154a261");
    }

    #[test]
    fn what_is_not_a_key_is_refused_and_not_repeated() {
        let zero = "0".repeat(64);
        let long = format!("{}0", RFC_8032[0][1]);
        let sign = format!("+{}", &RFC_8032[0][1][1..]);
        let wide = "é".repeat(32);
        for text in ["", "hunter2", &zero, &long, &sign, &wide] {
            let error = text.parse::<PublicKey>().unwrap_err();
            assert_eq!(error, BadKey);
            assert!(!error.to_string().contains("hunter2"));
        }
    }

    /// Zero is a point of order 4, for which this signature checks out with
    /// one message in four, and no secret is needed to make it.
    #[test]
    fn nobody_signs_with_the_key_zero() {
        let zero = [0; 32];
        let mut signature = [0; 64];
        signature[0] = 1;
        let forged = (0..64u8).find(|&n| {
            UnparsedPublicKey::new(&ED25519, zero)
                .verify(&[n], &signature)
                .is_ok()
        });
        let message = [forged.expect("the forgery this guards against")];
        assert!(!PublicKey::from_bytes(zero).signed(&message, &signature));
    }
}
