//! By what a picture is known: a hash, so that no link is written to disk.
//!
//! Two links may lead to one file only if they name the same picture. A path
//! does not tell: `/photo.jpg?id=5` and `/render.jpg?src=/a.png` look like
//! names of files and are not, and `?width=640` is another picture than
//! `?width=80`. A wrong picture in the list is worse than one fetched twice.
//!
//! So the whole link is hashed, with one exception. If the query is a
//! signature of one of the kinds below *and nothing else*, the path alone
//! names the picture: these kinds only say who may read it and until when. The
//! same picture then keeps its file when a site signs the link anew. Names
//! that mean a signature on one site and something else on another (`s`,
//! `token`, `sig`, `expires` alone) are no reason to leave a query out.

use std::fmt;

use allmedia_net::Url;
use ring::digest::{SHA256, digest};

/// The kinds of signed links whose query says nothing about the file: the
/// names that have to be there, and those that may be. Taken from what Amazon
/// and Google document, on 2026-12-26.
///
/// The pictures of TikTok are signed with `x-expires` and `x-signature`, but
/// carry six more parameters that nobody explains, so they count in full.
const SIGNATURES: [(&[&str], &[&str]); 4] = [
    // Amazon S3 and everything that speaks its language.
    (
        &["x-amz-signature", "x-amz-credential"],
        &[
            "x-amz-algorithm",
            "x-amz-date",
            "x-amz-expires",
            "x-amz-region-set",
            "x-amz-security-token",
            "x-amz-signedheaders",
        ],
    ),
    // Google Cloud Storage.
    (
        &["x-goog-signature", "x-goog-credential"],
        &[
            "x-goog-algorithm",
            "x-goog-date",
            "x-goog-expires",
            "x-goog-signedheaders",
        ],
    ),
    // Amazon CloudFront, with an end or with a policy. Next to a policy,
    // `Expires` would be a parameter of the site's own.
    (
        &["signature", "key-pair-id", "expires"],
        &["hash-algorithm"],
    ),
    (&["signature", "key-pair-id", "policy"], &["hash-algorithm"]),
];

/// The name of a picture: the SHA-256 of its link.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Key([u8; 32]);

impl Key {
    /// What the file of the picture is called.
    pub(crate) fn of(url: &Url) -> Self {
        let mut link = url.clone();
        if is_only_signed(&link) {
            link.set_query(None);
        }
        Self::of_whole(&link)
    }

    /// With the signature, whatever its kind. For what is known about the link
    /// and not about the picture: a server refuses a signature that is too
    /// old, and sends the picture for a new one.
    pub(crate) fn of_whole(url: &Url) -> Self {
        let mut link = url.clone();
        // No server gets to see it.
        link.set_fragment(None);
        let mut key = [0; 32];
        key.copy_from_slice(digest(&SHA256, link.as_str().as_bytes()).as_ref());
        Self(key)
    }

    /// Reads what `Display` writes.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let digit = |c: u8| match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            _ => None,
        };
        let (pairs, rest) = text.as_bytes().as_chunks();
        if pairs.len() != 32 || !rest.is_empty() {
            return None;
        }
        let mut key = [0; 32];
        for (byte, [high, low]) in key.iter_mut().zip(pairs) {
            *byte = digit(*high)? << 4 | digit(*low)?;
        }
        Some(Self(key))
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// Whether the query of `url` is a signature and nothing else.
fn is_only_signed(url: &Url) -> bool {
    let names: Vec<String> = url
        .query_pairs()
        .map(|(name, _)| name.to_ascii_lowercase())
        .collect();
    SIGNATURES.iter().any(|(needed, others)| {
        needed.iter().all(|name| names.iter().any(|n| n == name))
            && names
                .iter()
                .all(|name| needed.contains(&name.as_str()) || others.contains(&name.as_str()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(link: &str) -> Key {
        Key::of(&Url::parse(link).unwrap())
    }

    #[test]
    fn is_the_sha256_of_the_link() {
        // printf https://i.example/a.jpg | shasum -a 256
        assert_eq!(
            key("https://i.example/a.jpg#top").to_string(),
            "5bafc698d7b0f8600f0ab5744642d5130dba2ad2e9887b5c837cdb4fa0dd7e3a"
        );
    }

    #[test]
    fn a_new_signature_is_no_new_picture() {
        let plain = key("https://i.example/a.jpg");
        for query in [
            "X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AK%2F1&X-Amz-Date=20261226T000000Z&X-Amz-Expires=300&X-Amz-SignedHeaders=host&X-Amz-Signature=ab",
            "X-Amz-Security-Token=t&X-Amz-Credential=other&X-Amz-Signature=cd",
            "X-Goog-Algorithm=GOOG4-RSA-SHA256&X-Goog-Credential=c&X-Goog-Date=1&X-Goog-Expires=2&X-Goog-SignedHeaders=host&X-Goog-Signature=ef",
            "X-Amz-Region-Set=*&X-Amz-Credential=c&X-Amz-Signature=01",
            "Expires=1&Signature=s&Key-Pair-Id=K",
            "Policy=p&Signature=s&Key-Pair-Id=K&Hash-Algorithm=SHA256",
        ] {
            assert_eq!(key(&format!("https://i.example/a.jpg?{query}")), plain);
            let other = key(&format!("https://i.example/b.jpg?{query}"));
            assert_ne!(other, plain, "{query}");

            let signed = Url::parse(&format!("https://i.example/a.jpg?{query}#top")).unwrap();
            let link = Key::of_whole(&signed);
            assert_ne!(link, plain, "{query}");
            let new = signed.as_str().replace("ignature=", "ignature=new");
            assert_ne!(link, Key::of_whole(&Url::parse(&new).unwrap()), "{query}");
        }
    }

    #[test]
    fn two_pictures_never_share_a_file() {
        let links = [
            "https://i.example/a.jpg",
            "http://i.example/a.jpg",
            "https://i.example:8443/a.jpg",
            "https://me:pass@i.example/a.jpg",
            "https://i.example/A.jpg",
            "https://i.example/a.jpg/",
            "https://i.example/a.jpg?id=5",
            "https://i.example/a.jpg?id=6",
            "https://i.example/a.jpg?ID=6",
            "https://i.example/a.jpg?src=/a/1.jpg",
            "https://i.example/a.jpg?width=640&s=1f",
            "https://i.example/a.jpg?width=80&s=1f",
            // These name a picture on some sites.
            "https://i.example/a.jpg?s=80",
            "https://i.example/a.jpg?token=1",
            "https://i.example/a.jpg?token=2",
            "https://i.example/a.jpg?expires=1",
            "https://i.example/a.jpg?signature=1",
            "https://i.example/a.jpg?x-expires=1",
            // Signed, and something else.
            "https://i.example/a.jpg?Expires=1&Signature=s&Key-Pair-Id=K&id=5",
            "https://i.example/a.jpg?Expires=1&Signature=s&Key-Pair-Id=K&id=6",
            "https://i.example/a.jpg?Expires=1&Policy=p&Signature=s&Key-Pair-Id=K",
            "https://i.example/a.jpg?X-Amz-Credential=c&X-Amz-Signature=s&versionId=1",
            "https://i.example/a.jpg?X-Amz-Credential=c&X-Amz-Signature=s&versionId=2",
            // Parts of two kinds make none.
            "https://i.example/a.jpg?X-Goog-Signature=2&X-Amz-Credential=1",
        ];
        for (n, link) in links.iter().enumerate() {
            for other in &links[..n] {
                assert_ne!(key(link), key(other), "{link} {other}");
            }
        }
    }

    #[test]
    fn is_read_as_it_is_written() {
        let one = key("https://i.example/a.jpg");
        let text = one.to_string();
        assert_eq!(Key::parse(&text), Some(one));
        for wrong in [
            "",
            &text[1..],
            &format!("{text}0"),
            &text.to_uppercase(),
            &format!("g{}", &text[1..]),
            &format!("é{}", &text[2..]),
        ] {
            assert_eq!(Key::parse(wrong), None, "{wrong}");
        }
    }
}
